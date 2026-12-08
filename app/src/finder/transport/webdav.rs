//! WebDAV over HTTP (`webdav://`) or HTTPS (`webdavs://`).
//!
//! The transport sends its requests through reqwest, the HTTP client of
//! the worker. A listing is a `PROPFIND` request with `Depth: 1`, and its
//! multistatus answer gives each entry's name, size, ETag and whether it
//! is a folder. The ETag is a file's version, or the modification time
//! when the server gives no ETag. A byte range is a `GET` with `Range`. A
//! download that resumes sends `Range` with `If-Range`, so a server whose
//! file changed answers with the whole file, and the download starts again
//! from zero.
//!
//! The login comes from [`Credentials::login`], and goes in an
//! `Authorization: Basic` header. The URLs of the requests carry no user
//! or password, so no error message shows them. For `webdavs://` the
//! login's `insecure` turns the certificate check off, and `fingerprint`
//! replaces it with a pin (`transport::tls`). A server with neither uses
//! the worker's client.
//!
//! A folder root is also a [`Share`]. A write is a `PUT` of a temporary
//! file and a `MOVE` to the file's name, with `Overwrite: F` for a file
//! that must not exist yet. A missing folder is made with `MKCOL`. A
//! version read before a write is a `PROPFIND` with `Depth: 0`, so it has
//! the form of a listing's version.
//!
//! A root whose URL does not end with `/` is a single file. Its listing is
//! that one file, with an empty path, and an empty path names it in the
//! other operations.
//!
//! [`Credentials::login`]: crate::finder::model::credentials::Credentials::login

use std::io::SeekFrom;
use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use reqwest::header::{self, HeaderMap};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use url::Url;

use super::share::{Changed, FileOps, MissingFolder, Share, Stat};
use super::{BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport, tls};
use crate::finder::model::credentials::Login;
use crate::finder::model::sources::Scheme;
use crate::finder::transport::Progress;

/// The same user agent as the worker's client.
const USER_AGENT: &str = concat!("kiln/", env!("CARGO_PKG_VERSION"));

/// The buffer between the network and the destination file.
const WRITE_BUFFER: usize = 64 * 1024;

/// The properties a listing asks for.
const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:getcontentlength/><D:getetag/><D:getlastmodified/></D:prop></D:propfind>"#;

/// A WebDAV folder or file, the root of the paths of the operations.
pub struct WebdavTransport {
    /// The root as an `http://` or `https://` URL, without user or
    /// password.
    root: Url,
    http: reqwest::Client,
    user: Option<String>,
    password: Option<String>,
}

/// Opens the transport on `url`, its root. It sends no request.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    Ok(Box::new(WebdavTransport::new(url, ctx)?))
}

/// Opens a [`Share`] on the folder `url`, its root, which ends with `/`.
/// It sends no request.
pub fn open_share(url: &str, ctx: &Context) -> Result<Box<dyn Share>> {
    Ok(Box::new(WebdavTransport::new(url, ctx)?))
}

/// `url` with `http` or `https` in place of `webdav` or `webdavs`, and with
/// no user or password.
fn http_url(url: &str, scheme: Scheme) -> Result<Url> {
    let http = match scheme {
        Scheme::Webdav => "http",
        Scheme::Webdavs => "https",
        _ => bail!("{url:?} is not a WebDAV URL"),
    };
    // The url crate does not change a scheme such as webdav into http, so
    // the URL is parsed again with the new scheme.
    let rest = &url[scheme.name().len()..];
    let mut parsed =
        Url::parse(&format!("{http}{rest}")).with_context(|| format!("reading {url:?}"))?;
    ensure!(parsed.host_str().is_some(), "{url:?} names no host");
    // These two only fail on a URL without a host.
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    Ok(parsed)
}

/// The reqwest client for a server with `login`: the worker's own, unless
/// a `webdavs://` login pins the certificate or turns the check off
/// ([`tls::reqwest_client`]).
fn client(scheme: Scheme, login: &Login, shared: &reqwest::Client) -> Result<reqwest::Client> {
    if scheme != Scheme::Webdavs {
        return Ok(shared.clone());
    }
    tls::reqwest_client(login, shared, USER_AGENT)
}

/// The error of a request that the server answered with `status`.
fn refused(status: StatusCode, what: &str) -> anyhow::Error {
    match status {
        StatusCode::UNAUTHORIZED => {
            anyhow!("{what}: the server wants a login, or refused the one given (401)")
        }
        StatusCode::FORBIDDEN => anyhow!("{what}: the server denied access (403)"),
        StatusCode::NOT_FOUND => anyhow!("{what}: not on the server (404)"),
        s => anyhow!("{what}: the server answered {s}"),
    }
}

/// A path as error messages show it.
fn shown(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}

/// The start and the total of a `Content-Range` header (`bytes a-b/n`, or
/// `bytes */n` on a 416).
fn content_range(headers: &HeaderMap) -> (Option<u64>, Option<u64>) {
    let Some(value) = headers
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    else {
        return (None, None);
    };
    let Some(spec) = value.trim().strip_prefix("bytes ") else {
        return (None, None);
    };
    let (range, total) = spec.split_once('/').unwrap_or((spec, "*"));
    let start = range
        .split_once('-')
        .and_then(|(a, _)| a.trim().parse().ok());
    (start, total.trim().parse().ok())
}

/// The value of header `name`, when it is text.
fn header_text(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Whether a version is an ETag. The other kind is a modification time.
fn is_etag(version: &str) -> bool {
    version.starts_with('"') || version.starts_with("W/")
}

/// An ETag with its quotes. Some servers leave them out in a `PROPFIND`
/// answer, and the version must look the same as the `ETag` header.
fn quoted_etag(etag: &str) -> String {
    if is_etag(etag) {
        etag.to_owned()
    } else {
        format!("\"{etag}\"")
    }
}

/// The version of a response: its ETag, else its `Last-Modified`.
fn version_of(headers: &HeaderMap) -> Option<String> {
    header_text(headers, header::ETAG).or_else(|| header_text(headers, header::LAST_MODIFIED))
}

/// Whether two versions name the same file. ETags compare without their
/// weak `W/` mark.
fn same_version(a: &str, b: &str) -> bool {
    let strip = |v: &str| v.strip_prefix("W/").unwrap_or(v).to_owned();
    if is_etag(a) && is_etag(b) {
        strip(a) == strip(b)
    } else {
        a == b
    }
}

/// Whether the response is of the file with `version`. A response without
/// that kind of header could be of either, and counts as the same.
fn response_has_version(version: &str, headers: &HeaderMap) -> bool {
    let theirs = if is_etag(version) {
        header_text(headers, header::ETAG)
    } else {
        header_text(headers, header::LAST_MODIFIED)
    };
    theirs.is_none_or(|t| same_version(version, &t))
}

/// The `If-Range` value for `version`. A server ignores `If-Range` with a
/// weak ETag and always sends the whole file, so a weak ETag sends none.
fn if_range(version: &str) -> Option<&str> {
    (!version.starts_with("W/")).then_some(version)
}

/// Percent-decodes a URL path. Bytes that are not UTF-8 become U+FFFD.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(Some(hi)), Some(Some(lo))) = (
                bytes.get(i + 1).map(|&b| hex(b)),
                bytes.get(i + 2).map(|&b| hex(b)),
            )
        {
            // Two hex digits are below 256.
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One `response` of a multistatus answer.
#[derive(Debug, Default, PartialEq, Eq)]
struct Entry {
    /// As the server wrote it: a path or a URL, percent-encoded.
    href: String,
    collection: bool,
    size: Option<u64>,
    etag: Option<String>,
    modified: Option<String>,
}

/// The properties of one `propstat`.
#[derive(Default)]
struct Props {
    collection: bool,
    size: Option<u64>,
    etag: Option<String>,
    modified: Option<String>,
}

/// Whether a `status` line (`HTTP/1.1 200 OK`) is a success.
fn status_ok(line: &str) -> bool {
    line.split_whitespace()
        .nth(1)
        .is_some_and(|code| code.starts_with('2'))
}

/// The responses of a multistatus answer. Elements match by their local
/// name, whatever their prefix. Only a `propstat` whose status is 2xx
/// gives properties: servers put the properties they lack in a 404 one.
fn parse_multistatus(body: &[u8]) -> Result<Vec<Entry>> {
    use quick_xml::events::Event;

    let mut reader = quick_xml::Reader::from_reader(body);
    let mut out = Vec::new();
    // The local names of the open elements.
    let mut open: Vec<Vec<u8>> = Vec::new();
    let mut text = String::new();
    let mut entry = Entry::default();
    let mut entry_ok = true;
    let mut props = Props::default();
    let mut props_status: Option<String> = None;
    let parent = |open: &[Vec<u8>]| open.last().cloned().unwrap_or_default();
    loop {
        let event = reader
            .read_event()
            .context("reading the server's PROPFIND answer")?;
        match event {
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_vec();
                match name.as_slice() {
                    b"response" => {
                        entry = Entry::default();
                        entry_ok = true;
                    }
                    b"propstat" => {
                        props = Props::default();
                        props_status = None;
                    }
                    b"collection" if parent(&open) == b"resourcetype" => props.collection = true,
                    _ => {}
                }
                open.push(name);
                text.clear();
            }
            Event::Empty(e) => {
                if e.local_name().as_ref() == b"collection" && parent(&open) == b"resourcetype" {
                    props.collection = true;
                }
            }
            Event::Text(e) => text.push_str(&e.decode()?),
            Event::CData(e) => text.push_str(&e.decode()?),
            Event::GeneralRef(e) => {
                if let Some(c) = e.resolve_char_ref()? {
                    text.push(c);
                } else {
                    let name = e.decode()?;
                    let value = quick_xml::escape::resolve_xml_entity(&name)
                        .with_context(|| format!("unknown entity &{name}; in the answer"))?;
                    text.push_str(value);
                }
            }
            Event::End(e) => {
                open.pop();
                let value = text.trim();
                let up = parent(&open);
                match e.local_name().as_ref() {
                    b"href" if up == b"response" => entry.href = value.to_owned(),
                    b"getcontentlength" => props.size = value.parse().ok(),
                    b"getetag" if !value.is_empty() => props.etag = Some(quoted_etag(value)),
                    b"getlastmodified" if !value.is_empty() => {
                        props.modified = Some(value.to_owned());
                    }
                    b"status" if up == b"propstat" => props_status = Some(value.to_owned()),
                    // A whole response with a status of its own is an
                    // entry the server could not read.
                    b"status" if up == b"response" => entry_ok = status_ok(value),
                    b"propstat" => {
                        if props_status.as_deref().is_none_or(status_ok) {
                            let p = std::mem::take(&mut props);
                            entry.collection |= p.collection;
                            entry.size = entry.size.or(p.size);
                            entry.etag = entry.etag.take().or(p.etag);
                            entry.modified = entry.modified.take().or(p.modified);
                        }
                    }
                    b"response" => {
                        let done = std::mem::take(&mut entry);
                        if entry_ok && !done.href.is_empty() {
                            out.push(done);
                        }
                    }
                    _ => {}
                }
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

/// A decoded path without its trailing `/`.
fn trimmed(path: &str) -> &str {
    path.trim_end_matches('/')
}

impl WebdavTransport {
    fn new(url: &str, ctx: &Context) -> Result<WebdavTransport> {
        let scheme = Scheme::of(url)?;
        let login = ctx.credentials.login(url)?;
        let root = http_url(url, scheme)?;
        let http = client(scheme, &login, &ctx.http)?;
        Ok(WebdavTransport {
            root,
            http,
            user: login.user,
            password: login.password,
        })
    }

    /// Whether the root is a single file.
    fn file_root(&self) -> bool {
        !self.root.path().ends_with('/')
    }

    /// The URL of `path` under the root. Each part of the path is
    /// percent-encoded, so a name may hold spaces, `#`, `?` or `%`. An
    /// empty path is the root itself.
    fn url_of(&self, path: &str) -> Result<Url> {
        let mut url = self.root.clone();
        if path.is_empty() {
            return Ok(url);
        }
        ensure!(
            !self.file_root(),
            "{path}: the source is a single file, with no files inside"
        );
        url.path_segments_mut()
            .map_err(|()| anyhow!("{} has no path", self.root))?
            .pop_if_empty()
            .extend(path.split('/'));
        Ok(url)
    }

    /// The URL of `file`: its own, or the root followed by its path. Its
    /// own URL must be on the root's server, because the request carries
    /// the root's login.
    fn file_url(&self, file: &RemoteFile) -> Result<Url> {
        let Some(own) = &file.url else {
            return self.url_of(&file.path);
        };
        let url = match Scheme::of(own) {
            Ok(s @ (Scheme::Webdav | Scheme::Webdavs)) => http_url(own, s)?,
            _ => self
                .root
                .join(own)
                .with_context(|| format!("reading {own:?}"))?,
        };
        ensure!(
            url.scheme() == self.root.scheme()
                && url.host_str() == self.root.host_str()
                && url.port_or_known_default() == self.root.port_or_known_default(),
            "{}: {own:?} is not on the source's server",
            shown(&file.path)
        );
        Ok(url)
    }

    /// A request with the login.
    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let req = self.http.request(method, url);
        if self.user.is_none() && self.password.is_none() {
            return req;
        }
        req.basic_auth(self.user.as_deref().unwrap_or(""), self.password.as_ref())
    }

    async fn propfind(&self, url: Url, depth: &str, what: &str) -> Result<Vec<Entry>> {
        self.propfind_found(url, depth, what)
            .await?
            .ok_or_else(|| refused(StatusCode::NOT_FOUND, what))
    }

    /// The entries of a `PROPFIND`, or `None` when the server has nothing
    /// at `url`.
    async fn propfind_found(
        &self,
        url: Url,
        depth: &str,
        what: &str,
    ) -> Result<Option<Vec<Entry>>> {
        let resp = self
            .request(Method::from_bytes(b"PROPFIND")?, url)
            .header("Depth", depth)
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPFIND_BODY)
            .send()
            .await
            .with_context(|| format!("listing {what}"))?;
        match resp.status() {
            StatusCode::MULTI_STATUS => {}
            StatusCode::NOT_FOUND => return Ok(None),
            s => return Err(refused(s, what)),
        }
        let body = resp
            .bytes()
            .await
            .with_context(|| format!("listing {what}"))?;
        parse_multistatus(&body)
            .map(Some)
            .with_context(|| format!("listing {what}"))
    }

    async fn list_dir(&self, dir: &str) -> Result<Vec<RemoteFile>> {
        let what = shown(dir);
        if self.file_root() {
            if !dir.is_empty() {
                return Ok(Vec::new());
            }
            let url = self.root.clone();
            let entries = self.propfind(url, "0", what).await?;
            let e = entries
                .into_iter()
                .next()
                .with_context(|| format!("listing {what}: the server sent no entry"))?;
            ensure!(!e.collection, "{}: a folder URL must end with /", self.root);
            return Ok(vec![RemoteFile {
                size: e.size,
                version: e.etag.or(e.modified),
                ..RemoteFile::default()
            }]);
        }
        let url = self.url_of(dir)?;
        let entries = self.propfind(url.clone(), "1", what).await?;
        let base = percent_decode(trimmed(url.path()));
        let mut out = Vec::new();
        for (i, e) in entries.into_iter().enumerate() {
            let href = url
                .join(&e.href)
                .with_context(|| format!("listing {what}: bad href {:?}", e.href))?;
            let decoded = percent_decode(href.path());
            let name = match decoded.strip_prefix(&base) {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                    let rest = rest.trim_matches('/');
                    if rest.is_empty() || rest.contains('/') {
                        continue;
                    }
                    rest.to_owned()
                }
                // A server behind a proxy that changes the prefix: the
                // name is the last part, and the first entry is the folder
                // itself, as every server sends it.
                _ => {
                    if i == 0 && e.collection {
                        continue;
                    }
                    match trimmed(&decoded).rsplit('/').next() {
                        Some(n) if !n.is_empty() => n.to_owned(),
                        _ => continue,
                    }
                }
            };
            out.push(RemoteFile {
                path: format!("{dir}{name}"),
                size: if e.collection { None } else { e.size },
                dir: e.collection,
                version: e.etag.or(e.modified),
                ..RemoteFile::default()
            });
        }
        Ok(out)
    }

    async fn probe(&self, file: &RemoteFile) -> Result<Support> {
        let what = shown(&file.path);
        let url = self.file_url(file)?;
        let resp = self
            .request(Method::HEAD, url.clone())
            .send()
            .await
            .with_context(|| format!("asking about {what}"))?;
        if !resp.status().is_success() {
            return Err(refused(resp.status(), what));
        }
        let accept = header_text(resp.headers(), header::ACCEPT_RANGES);
        let ranges = match accept.as_deref() {
            Some(v) => v.split(',').any(|u| u.trim().eq_ignore_ascii_case("bytes")),
            // A server may serve ranges without saying so: ask for one byte.
            None => {
                let resp = self
                    .request(Method::GET, url)
                    .header(header::RANGE, "bytes=0-0")
                    .send()
                    .await
                    .with_context(|| format!("asking about {what}"))?;
                resp.status() == StatusCode::PARTIAL_CONTENT
            }
        };
        Ok(Support {
            ranges,
            resume: ranges,
        })
    }

    async fn range(
        &self,
        file: &RemoteFile,
        offset: u64,
        len: u64,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let what = shown(&file.path);
        let last = offset
            .checked_add(len - 1)
            .context("the range is past the largest offset")?;
        let mut resp = self
            .request(Method::GET, self.file_url(file)?)
            .header(header::RANGE, format!("bytes={offset}-{last}"))
            .send()
            .await
            .with_context(|| format!("reading {what}"))?;
        match resp.status() {
            StatusCode::PARTIAL_CONTENT => {}
            StatusCode::OK => bail!("{what}: the server does not read byte ranges"),
            s => return Err(refused(s, what)),
        }
        let (start, _) = content_range(resp.headers());
        ensure!(
            start == Some(offset),
            "{what}: the server sent another range than the one asked for"
        );
        let cap = usize::try_from(len).context("the range does not fit in memory")?;
        progress.total.store(len, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);
        let mut buf = Vec::with_capacity(cap);
        while let Some(chunk) = resp
            .chunk()
            .await
            .with_context(|| format!("reading {what}"))?
        {
            ensure!(
                buf.len() + chunk.len() <= cap,
                "{what}: the server sent more than the range"
            );
            buf.extend_from_slice(&chunk);
            progress.done.store(buf.len() as u64, Ordering::Relaxed);
        }
        ensure!(
            buf.len() == cap,
            "{what}: the server sent {} of {len} bytes",
            buf.len()
        );
        Ok(buf)
    }

    /// Asks for `url` from byte `from` of the version `version`. The answer
    /// is the response and the byte it starts at, or, when the file has no
    /// bytes after `from`, `Ok(None)`.
    async fn resume_request(
        &self,
        url: &Url,
        from: u64,
        version: Option<&str>,
        what: &str,
    ) -> Result<Option<(Response, u64)>> {
        let mut req = self
            .request(Method::GET, url.clone())
            .header(header::RANGE, format!("bytes={from}-"));
        if let Some(v) = version.and_then(if_range) {
            req = req.header(header::IF_RANGE, v);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("downloading {what}"))?;
        let same = |h: &HeaderMap| version.is_none_or(|v| response_has_version(v, h));
        match resp.status() {
            StatusCode::PARTIAL_CONTENT => {
                let (start, _) = content_range(resp.headers());
                if start == Some(from) && same(resp.headers()) {
                    return Ok(Some((resp, from)));
                }
                // Another range, or another file: start again.
                Ok(Some((self.whole(url, what).await?, 0)))
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                let (_, total) = content_range(resp.headers());
                if total == Some(from) && same(resp.headers()) {
                    return Ok(None);
                }
                Ok(Some((self.whole(url, what).await?, 0)))
            }
            s if s.is_success() => Ok(Some((resp, 0))),
            s => Err(refused(s, what)),
        }
    }

    /// Asks for the whole file at `url`.
    async fn whole(&self, url: &Url, what: &str) -> Result<Response> {
        let resp = self
            .request(Method::GET, url.clone())
            .send()
            .await
            .with_context(|| format!("downloading {what}"))?;
        if !resp.status().is_success() {
            return Err(refused(resp.status(), what));
        }
        Ok(resp)
    }

    async fn fetch(
        &self,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        ctl.check()?;
        let what = shown(&file.path);
        let url = self.file_url(file)?;
        let mut from = resume.from;
        if from > 0 {
            let have = tokio::fs::metadata(dest).await.map_or(0, |m| m.len());
            from = from.min(have);
            // The listing already shows another version: no need to ask.
            if let (Some(old), Some(now)) = (&resume.version, &file.version)
                && !same_version(old, now)
            {
                from = 0;
            }
        }
        let (mut resp, start) = if from > 0 {
            match self
                .resume_request(&url, from, resume.version.as_deref(), what)
                .await?
            {
                Some(r) => r,
                None => {
                    ctl.progress.total.store(from, Ordering::Relaxed);
                    ctl.progress.done.store(from, Ordering::Relaxed);
                    return Ok(Downloaded {
                        bytes: from,
                        restarted: false,
                        version: resume.version,
                    });
                }
            }
        } else {
            (self.whole(&url, what).await?, 0)
        };
        let version = version_of(resp.headers());
        let total = if start > 0 {
            content_range(resp.headers()).1
        } else {
            resp.content_length()
        };

        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut f = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(start == 0)
            .open(dest)
            .await
            .with_context(|| format!("opening {}", dest.display()))?;
        if start > 0 {
            f.set_len(start).await?;
            f.seek(SeekFrom::Start(start)).await?;
        }
        let mut out = BufWriter::with_capacity(WRITE_BUFFER, f);
        let mut written = start;
        ctl.progress
            .total
            .store(total.unwrap_or(0), Ordering::Relaxed);
        ctl.progress.done.store(written, Ordering::Relaxed);
        let copied: Result<()> = async {
            loop {
                ctl.check()?;
                let Some(chunk) = resp
                    .chunk()
                    .await
                    .with_context(|| format!("downloading {what}"))?
                else {
                    return Ok(());
                };
                out.write_all(&chunk)
                    .await
                    .with_context(|| format!("writing {}", dest.display()))?;
                written += chunk.len() as u64;
                ctl.progress.done.store(written, Ordering::Relaxed);
            }
        }
        .await;
        // The bytes written so far stay in the file, for the next resume.
        let flushed = out
            .flush()
            .await
            .with_context(|| format!("writing {}", dest.display()));
        copied?;
        flushed?;
        if let Some(t) = total {
            ensure!(
                written == t,
                "{what}: the server sent {written} of {t} bytes"
            );
        }
        // The listing's size holds only for the listing's version.
        let listed = match (&file.version, &version) {
            (Some(a), Some(b)) => same_version(a, b),
            _ => true,
        };
        if listed && let Some(size) = file.size {
            ensure!(
                written == size,
                "{what}: downloaded {written} bytes, the listing says {size}"
            );
        }
        Ok(Downloaded {
            bytes: written,
            restarted: start == 0,
            version,
        })
    }
}

impl Transport for WebdavTransport {
    fn support<'a>(&'a self, file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(self.probe(file))
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteFile>>> {
        Box::pin(self.list_dir(dir))
    }

    fn read_range<'a>(
        &'a self,
        file: &'a RemoteFile,
        offset: u64,
        len: u64,
        progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(self.range(file, offset, len, progress))
    }

    fn download<'a>(
        &'a self,
        file: &'a RemoteFile,
        dest: &'a Path,
        resume: Resume,
        ctl: Control<'a>,
    ) -> BoxFuture<'a, Result<Downloaded>> {
        Box::pin(self.fetch(file, dest, resume, ctl))
    }
}

/// The writes of a share. A request that the server answers with 409
/// names a folder that does not exist, and a `MOVE` answered with 412
/// found a file at its destination.
impl FileOps for WebdavTransport {
    async fn stat(&self, path: &str) -> Result<Option<Stat>> {
        let entries = self.propfind_found(self.url_of(path)?, "0", path).await?;
        let Some(entry) = entries.and_then(|e| e.into_iter().next()) else {
            return Ok(None);
        };
        let time = entry
            .modified
            .as_deref()
            .and_then(|m| httpdate::parse_http_date(m).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let Some(version) = entry.etag.or(entry.modified) else {
            return Ok(None);
        };
        Ok(Some(Stat {
            version,
            size: entry.size,
            time,
        }))
    }

    async fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let resp = self
            .request(Method::PUT, self.url_of(path)?)
            .body(bytes::Bytes::copy_from_slice(data))
            .send()
            .await
            .with_context(|| format!("writing {path}"))?;
        match resp.status() {
            s if s.is_success() => Ok(()),
            StatusCode::CONFLICT => Err(MissingFolder.into()),
            s => Err(refused(s, path)),
        }
    }

    async fn make_folder(&self, path: &str) -> Result<()> {
        // nginx answers 409 to a MKCOL whose URL does not end with `/`.
        let mut url = self.url_of(path)?;
        url.path_segments_mut()
            .map_err(|()| anyhow!("{path} has no URL path"))?
            .push("");
        let resp = self
            .request(Method::from_bytes(b"MKCOL")?, url)
            .send()
            .await
            .with_context(|| format!("making the folder {path}"))?;
        match resp.status() {
            // 405 is the answer for a folder already there.
            s if s.is_success() || s == StatusCode::METHOD_NOT_ALLOWED => Ok(()),
            s => Err(refused(s, path)),
        }
    }

    async fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        let resp = self
            .request(Method::from_bytes(b"MOVE")?, self.url_of(from)?)
            .header("Destination", self.url_of(to)?.as_str())
            .header("Overwrite", if replace { "T" } else { "F" })
            .send()
            .await
            .with_context(|| format!("renaming {from} to {to}"))?;
        match resp.status() {
            s if s.is_success() => Ok(()),
            StatusCode::PRECONDITION_FAILED => Err(Changed.into()),
            s => Err(refused(s, from)),
        }
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, self.url_of(path)?)
            .send()
            .await
            .with_context(|| format!("deleting {path}"))?;
        match resp.status() {
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            s => Err(refused(s, path)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::finder::model::credentials::Credentials;
    use crate::finder::model::paths::Paths;
    use crate::finder::transport::Stopped;
    use crate::finder::transport::share::Expect;

    /// A request the test server got.
    #[derive(Debug, Clone)]
    struct Request {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Request {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    struct Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    fn reply(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Reply {
        Reply {
            status,
            headers: headers
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.into(),
        }
    }

    type Handler = dyn Fn(&Request) -> Reply + Send + Sync;

    /// An HTTP/1.1 server on 127.0.0.1 that answers each request with
    /// `handler` and closes the connection. It records every request.
    struct Server {
        port: u16,
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl Server {
        fn start(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = requests.clone();
            let handler: Box<Handler> = Box::new(handler);
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut conn) = conn else { continue };
                    let Some(req) = read_request(&mut conn) else {
                        continue;
                    };
                    let r = handler(&req);
                    seen.lock().unwrap().push(req.clone());
                    let mut head = format!("HTTP/1.1 {} X\r\n", r.status);
                    for (n, v) in &r.headers {
                        head.push_str(&format!("{n}: {v}\r\n"));
                    }
                    head.push_str(&format!(
                        "Content-Length: {}\r\nConnection: close\r\n\r\n",
                        r.body.len()
                    ));
                    let _ = conn.write_all(head.as_bytes());
                    if req.method != "HEAD" {
                        let _ = conn.write_all(&r.body);
                    }
                }
            });
            Server { port, requests }
        }

        fn requests(&self) -> Vec<Request> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn read_request(conn: &mut std::net::TcpStream) -> Option<Request> {
        let mut reader = BufReader::new(conn);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let mut parts = line.split_whitespace();
        let method = parts.next()?.to_owned();
        let target = parts.next()?.to_owned();
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).ok()?;
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            let (n, v) = h.split_once(':')?;
            headers.push((n.trim().to_owned(), v.trim().to_owned()));
        }
        let len = headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).ok()?;
        Some(Request {
            method,
            target,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }

    /// Serves `content` with ETag `etag`, with ranges and `If-Range`.
    fn serve_file(req: &Request, content: &[u8], etag: &str) -> Reply {
        let len = content.len();
        let fresh = req.header("if-range").is_none_or(|v| v == etag);
        if let (Some(range), true) = (req.header("range"), fresh) {
            let spec = range.strip_prefix("bytes=").unwrap();
            let (a, b) = spec.split_once('-').unwrap();
            let a: usize = a.parse().unwrap();
            if a >= len {
                return reply(416, &[("Content-Range", &format!("bytes */{len}"))], "");
            }
            let b = if b.is_empty() {
                len - 1
            } else {
                b.parse::<usize>().unwrap().min(len - 1)
            };
            let cr = format!("bytes {a}-{b}/{len}");
            return reply(
                206,
                &[
                    ("ETag", etag),
                    ("Content-Range", &cr),
                    ("Accept-Ranges", "bytes"),
                ],
                &content[a..=b],
            );
        }
        reply(200, &[("ETag", etag), ("Accept-Ranges", "bytes")], content)
    }

    fn ctx(credentials: Credentials) -> (Context, std::path::PathBuf) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kiln-webdav-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Context {
                paths: Paths::new(&dir),
                http: reqwest::Client::new(),
                session: None,
                credentials: Arc::new(credentials),
            },
            dir,
        )
    }

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn listing(port: u16) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:lp1="DAV:">
  <D:response>
    <D:href>/dav/roms/</D:href>
    <D:propstat><D:prop><lp1:resourcetype><D:collection/></lp1:resourcetype></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/roms/Game%20One%20(USA).zip</D:href>
    <D:propstat><D:prop>
      <lp1:resourcetype/>
      <lp1:getcontentlength>1234</lp1:getcontentlength>
      <lp1:getetag>"abc-1"</lp1:getetag>
    </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/roms/Tom%20&amp;%20Jerry%20%2350.zip</D:href>
    <D:propstat><D:prop>
      <D:getcontentlength>10</D:getcontentlength>
      <D:getlastmodified>Mon, 12 Jan 2026 10:00:00 GMT</D:getlastmodified>
    </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
    <D:propstat><D:prop><D:getetag/></D:prop>
      <D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>
  </D:response>
  <response xmlns="DAV:">
    <href>http://127.0.0.1:{port}/dav/roms/Sub%20Dir/</href>
    <propstat><prop><resourcetype><collection/></resourcetype><getetag>W/"d1"</getetag></prop>
      <status>HTTP/1.1 200 OK</status></propstat>
  </response>
  <D:response>
    <D:href>/dav/roms/100%25%20done.zip</D:href>
    <D:propstat><D:prop><D:getcontentlength>5</D:getcontentlength><D:getetag>plain</D:getetag></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#
        )
    }

    const NESTED: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/dav/roms/Sub%20Dir/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop>
    <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/roms/Sub%20Dir/Inner%20Game.zip</d:href>
    <d:propstat><d:prop><d:getcontentlength>7</d:getcontentlength><d:getetag>"in"</d:getetag></d:prop>
    <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;

    #[test]
    fn lists_a_folder_and_a_subfolder() {
        let server = Server::start(|req| {
            if req.header("authorization") != Some("Basic YWxpY2U6cHc=") {
                return reply(401, &[("WWW-Authenticate", "Basic realm=\"x\"")], "");
            }
            match (req.method.as_str(), req.target.as_str()) {
                ("PROPFIND", "/dav/roms/") => {
                    let port = req
                        .header("host")
                        .and_then(|h| h.rsplit(':').next())
                        .and_then(|p| p.parse().ok())
                        .unwrap();
                    reply(207, &[("Content-Type", "application/xml")], listing(port))
                }
                ("PROPFIND", "/dav/roms/Sub%20Dir/") => reply(207, &[], NESTED),
                _ => reply(404, &[], ""),
            }
        });
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://alice:pw@127.0.0.1:{}/dav/roms/", server.port);
        run(async {
            let t = open(&url, &ctx).unwrap();
            let files = t.list("").await.unwrap();
            let got: Vec<(&str, bool, Option<u64>, Option<&str>)> = files
                .iter()
                .map(|f| (f.path.as_str(), f.dir, f.size, f.version.as_deref()))
                .collect();
            assert_eq!(
                got,
                [
                    ("Game One (USA).zip", false, Some(1234), Some("\"abc-1\"")),
                    (
                        "Tom & Jerry #50.zip",
                        false,
                        Some(10),
                        Some("Mon, 12 Jan 2026 10:00:00 GMT")
                    ),
                    ("Sub Dir", true, None, Some("W/\"d1\"")),
                    ("100% done.zip", false, Some(5), Some("\"plain\"")),
                ]
            );
            let inner = t.list("Sub Dir/").await.unwrap();
            assert_eq!(inner.len(), 1);
            assert_eq!(inner[0].path, "Sub Dir/Inner Game.zip");
            assert_eq!(inner[0].size, Some(7));
        });
        let reqs = server.requests();
        assert_eq!(reqs[0].method, "PROPFIND");
        assert_eq!(reqs[0].header("depth"), Some("1"));
        assert!(reqs[0].body.contains("getetag"));
        assert_eq!(reqs[1].target, "/dav/roms/Sub%20Dir/");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_root_lists_itself() {
        let server = Server::start(|req| match (req.method.as_str(), req.target.as_str()) {
            ("PROPFIND", "/dav/one%20file.zip") => {
                assert_eq!(req.header("depth"), Some("0"));
                reply(
                    207,
                    &[],
                    r#"<multistatus xmlns="DAV:"><response><href>/dav/one%20file.zip</href>
                    <propstat><prop><getcontentlength>6</getcontentlength><getetag>"f1"</getetag></prop>
                    <status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#,
                )
            }
            ("GET", "/dav/one%20file.zip") => serve_file(req, b"abcdef", "\"f1\""),
            _ => reply(404, &[], ""),
        });
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/dav/one%20file.zip", server.port);
        run(async {
            let t = open(&url, &ctx).unwrap();
            let files = t.list("").await.unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path, "");
            assert_eq!(files[0].size, Some(6));
            assert_eq!(files[0].version.as_deref(), Some("\"f1\""));
            let progress = Progress::default();
            let bytes = t.read_range(&files[0], 1, 3, &progress).await.unwrap();
            assert_eq!(bytes, b"bcd");
            assert!(t.list("sub/").await.unwrap().is_empty());
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reads_a_range_with_the_login_of_the_credentials_file() {
        let server = Server::start(|req| {
            if req.header("authorization") != Some("Basic Ym9iOnNlY3JldA==") {
                return reply(401, &[], "");
            }
            match req.target.as_str() {
                "/roms/Hash%23Tag%20x.bin" => serve_file(req, b"0123456789", "\"h\""),
                "/roms/plain.bin" => serve_file(req, b"0123456789", "\"p\""),
                _ => reply(404, &[], ""),
            }
        });
        let creds = Credentials::parse(&format!(
            "[\"webdav://127.0.0.1:{}\"]\nuser = \"bob\"\npassword = \"secret\"\n",
            server.port
        ))
        .unwrap();
        let (ctx, dir) = ctx(creds);
        let url = format!("webdav://127.0.0.1:{}/roms/", server.port);
        run(async {
            let t = open(&url, &ctx).unwrap();
            let progress = Progress::default();
            let file = RemoteFile::at("Hash#Tag x.bin");
            let bytes = t.read_range(&file, 2, 4, &progress).await.unwrap();
            assert_eq!(bytes, b"2345");
            assert_eq!(progress.done.load(Ordering::Relaxed), 4);
            assert!(
                t.read_range(&file, 0, 0, &progress)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let support = t.support(&file).await.unwrap();
            assert!(support.ranges && support.resume);
            // An index row's own URL, relative to the root.
            let row = RemoteFile {
                url: Some("plain.bin".into()),
                ..RemoteFile::at("Renamed.bin")
            };
            assert_eq!(t.read_range(&row, 8, 2, &progress).await.unwrap(), b"89");
            // A URL on another server would get the login: refused.
            let away = RemoteFile {
                url: Some("https://elsewhere.invalid/x.bin".into()),
                ..RemoteFile::at("x.bin")
            };
            assert!(t.read_range(&away, 0, 1, &progress).await.is_err());
        });
        assert_eq!(server.requests()[0].header("range"), Some("bytes=2-5"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn support_asks_for_one_byte_when_the_server_does_not_say() {
        let server = Server::start(|req| match (req.method.as_str(), req.target.as_str()) {
            ("HEAD", _) => reply(200, &[], "abc"),
            ("GET", "/r/ranges.bin") if req.header("range").is_some() => {
                reply(206, &[("Content-Range", "bytes 0-0/3")], "a")
            }
            ("GET", _) => reply(200, &[], "abc"),
            _ => reply(404, &[], ""),
        });
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/r/", server.port);
        run(async {
            let t = open(&url, &ctx).unwrap();
            let yes = t.support(&RemoteFile::at("ranges.bin")).await.unwrap();
            assert!(yes.ranges && yes.resume);
            let no = t.support(&RemoteFile::at("whole.bin")).await.unwrap();
            assert_eq!(no, Support::default());
            let progress = Progress::default();
            let err = t
                .read_range(&RemoteFile::at("whole.bin"), 1, 1, &progress)
                .await
                .unwrap_err();
            assert!(format!("{err}").contains("byte ranges"), "{err}");
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    const CONTENT: &[u8] = b"The whole file, version two.";

    fn download_server(etag: &'static str) -> Server {
        Server::start(move |req| match req.target.as_str() {
            "/d/game.bin" => serve_file(req, CONTENT, etag),
            "/d/locked.bin" => reply(401, &[], ""),
            _ => reply(404, &[], ""),
        })
    }

    async fn download(
        t: &dyn Transport,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
    ) -> Result<Downloaded> {
        let progress = Progress::default();
        let stop = AtomicBool::new(false);
        let ctl = Control {
            progress: &progress,
            stop: &stop,
        };
        t.download(file, dest, resume, ctl).await
    }

    #[test]
    fn resumes_with_range_and_if_range() {
        let server = download_server("\"v2\"");
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/d/", server.port);
        let dest = dir.join(".kiln-1.part");
        std::fs::write(&dest, &CONTENT[..9]).unwrap();
        run(async {
            let t = open(&url, &ctx).unwrap();
            let file = RemoteFile {
                size: Some(CONTENT.len() as u64),
                version: Some("\"v2\"".into()),
                ..RemoteFile::at("game.bin")
            };
            let resume = Resume {
                from: 9,
                version: Some("\"v2\"".into()),
            };
            let d = download(t.as_ref(), &file, &dest, resume).await.unwrap();
            assert_eq!(d.bytes, CONTENT.len() as u64);
            assert!(!d.restarted);
            assert_eq!(d.version.as_deref(), Some("\"v2\""));
            // A finished file asks once and finds nothing left.
            let resume = Resume {
                from: CONTENT.len() as u64,
                version: Some("\"v2\"".into()),
            };
            let d = download(t.as_ref(), &file, &dest, resume).await.unwrap();
            assert!(!d.restarted);
        });
        assert_eq!(std::fs::read(&dest).unwrap(), CONTENT);
        let reqs = server.requests();
        assert_eq!(reqs[0].header("range"), Some("bytes=9-"));
        assert_eq!(reqs[0].header("if-range"), Some("\"v2\""));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn starts_again_when_the_file_changed() {
        let server = download_server("\"v2\"");
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/d/", server.port);
        let dest = dir.join(".kiln-2.part");
        run(async {
            let t = open(&url, &ctx).unwrap();
            // The listing still shows v1, the server has v2: If-Range
            // does not match and the server sends the whole file.
            std::fs::write(&dest, b"OLD BYTES").unwrap();
            let stale = RemoteFile {
                version: Some("\"v1\"".into()),
                ..RemoteFile::at("game.bin")
            };
            let resume = Resume {
                from: 9,
                version: Some("\"v1\"".into()),
            };
            let d = download(t.as_ref(), &stale, &dest, resume).await.unwrap();
            assert!(d.restarted);
            assert_eq!(std::fs::read(&dest).unwrap(), CONTENT);
            // The listing shows v2 and the part file is of v1: Kiln does not
            // ask for a range at all.
            std::fs::write(&dest, b"OLD BYTES").unwrap();
            let fresh = RemoteFile {
                version: Some("\"v2\"".into()),
                ..RemoteFile::at("game.bin")
            };
            let resume = Resume {
                from: 9,
                version: Some("\"v1\"".into()),
            };
            let d = download(t.as_ref(), &fresh, &dest, resume).await.unwrap();
            assert!(d.restarted);
            assert_eq!(std::fs::read(&dest).unwrap(), CONTENT);
        });
        let reqs = server.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].header("if-range"), Some("\"v1\""));
        assert_eq!(reqs[1].header("range"), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn errors_name_the_status_and_not_the_password() {
        let server = download_server("\"v2\"");
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://carol:hunter2@127.0.0.1:{}/d/", server.port);
        let dest = dir.join(".kiln-3.part");
        run(async {
            let t = open(&url, &ctx).unwrap();
            let e = download(
                t.as_ref(),
                &RemoteFile::at("locked.bin"),
                &dest,
                Resume::default(),
            )
            .await
            .unwrap_err();
            let e = format!("{e:#}");
            assert!(e.contains("401") && !e.contains("hunter2"), "{e}");
            let e = download(
                t.as_ref(),
                &RemoteFile::at("missing.bin"),
                &dest,
                Resume::default(),
            )
            .await
            .unwrap_err();
            assert!(format!("{e:#}").contains("404"), "{e:#}");
            let e = t.list("nothing/").await.unwrap_err();
            let e = format!("{e:#}");
            assert!(e.contains("404") && !e.contains("hunter2"), "{e}");
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_stopped_download_writes_nothing() {
        let server = download_server("\"v2\"");
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/d/", server.port);
        run(async {
            let t = open(&url, &ctx).unwrap();
            let progress = Progress::default();
            let stop = AtomicBool::new(true);
            let ctl = Control {
                progress: &progress,
                stop: &stop,
            };
            let file = RemoteFile::at("game.bin");
            let e = t
                .download(&file, &dir.join("x.part"), Resume::default(), ctl)
                .await
                .unwrap_err();
            assert!(e.is::<Stopped>());
        });
        assert!(server.requests().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_pinned_or_insecure_server_gets_a_client_of_its_own() {
        let creds = Credentials::parse(&format!(
            "[\"webdavs://pinned.local\"]\nfingerprint = \"sha256:{}\"\n\
             [\"webdavs://self.local\"]\ninsecure = true\n\
             [\"webdavs://bad.local\"]\nfingerprint = \"sha1:00\"\n",
            "00".repeat(32)
        ))
        .unwrap();
        let (ctx, dir) = ctx(creds);
        run(async {
            // reqwest takes the rustls configuration as `Any`: a rustls
            // version other than its own fails only here.
            assert!(open("webdavs://pinned.local/roms/", &ctx).is_ok());
            assert!(open("webdavs://self.local/roms/", &ctx).is_ok());
            assert!(open("webdavs://bad.local/roms/", &ctx).is_err());
            assert!(open("webdavs://other.local/roms/", &ctx).is_ok());
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn urls_lose_the_login_and_get_their_http_scheme() {
        let u = http_url("webdavs://a:b@nas.local:8443/x%20y/", Scheme::Webdavs).unwrap();
        assert_eq!(u.as_str(), "https://nas.local:8443/x%20y/");
        let u = http_url("WebDAV://nas.local/", Scheme::Webdav).unwrap();
        assert_eq!(u.as_str(), "http://nas.local/");
        assert!(http_url("webdav://", Scheme::Webdav).is_err());
    }

    /// The files and folders of a WebDAV server below `/dav/`, by their
    /// percent-encoded paths, with an ETag that grows at each write.
    #[derive(Default)]
    struct Dav {
        files: std::collections::BTreeMap<String, (String, u32)>,
        folders: std::collections::BTreeSet<String>,
        next: u32,
    }

    impl Dav {
        fn parent_exists(&self, path: &str) -> bool {
            let parent = &path[..path.trim_end_matches('/').rfind('/').unwrap()];
            parent == "/dav" || self.folders.contains(parent)
        }

        fn answer(&mut self, req: &Request) -> Reply {
            let path = req.target.trim_end_matches('/').to_owned();
            match req.method.as_str() {
                "PROPFIND" => match self.files.get(&path) {
                    Some((_, tag)) => reply(
                        207,
                        &[],
                        format!(
                            r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>{path}</D:href>
<D:propstat><D:prop><D:getetag>"e{tag}"</D:getetag></D:prop>
<D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#
                        ),
                    ),
                    None => reply(404, &[], ""),
                },
                "PUT" if !self.parent_exists(&path) => reply(409, &[], ""),
                "PUT" => {
                    self.next += 1;
                    self.files.insert(path, (req.body.clone(), self.next));
                    reply(201, &[], "")
                }
                "MKCOL" if self.folders.contains(&path) => reply(405, &[], ""),
                "MKCOL" if !self.parent_exists(&path) => reply(409, &[], ""),
                "MKCOL" => {
                    self.folders.insert(path);
                    reply(201, &[], "")
                }
                "MOVE" => {
                    let dest = req.header("destination").unwrap();
                    let dest = Url::parse(dest).unwrap().path().to_owned();
                    if req.header("overwrite") == Some("F") && self.files.contains_key(&dest) {
                        return reply(412, &[], "");
                    }
                    match self.files.remove(&path) {
                        Some(file) => {
                            self.files.insert(dest, file);
                            reply(201, &[], "")
                        }
                        None => reply(404, &[], ""),
                    }
                }
                "DELETE" => match self.files.remove(&path) {
                    Some(_) => reply(204, &[], ""),
                    None => reply(404, &[], ""),
                },
                _ => reply(405, &[], ""),
            }
        }
    }

    fn dav_server() -> (Server, Arc<Mutex<Dav>>) {
        let dav = Arc::new(Mutex::new(Dav::default()));
        let state = dav.clone();
        let server = Server::start(move |req| state.lock().unwrap().answer(req));
        (server, dav)
    }

    fn methods(server: &Server) -> Vec<String> {
        server.requests().into_iter().map(|r| r.method).collect()
    }

    #[test]
    fn puts_a_new_file_in_folders_it_makes() {
        let (server, dav) = dav_server();
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://dora:pw@127.0.0.1:{}/dav", server.port);
        let path = "Saves/gba/Game One.srm";
        run(async {
            let share = crate::finder::opener::open_share(&url, &ctx).unwrap();
            assert_eq!(share.version(path).await.unwrap(), None);
            let version = share.put(path, b"save", Expect::Absent).await.unwrap();
            assert_eq!(share.version(path).await.unwrap(), Some(version));
        });
        let dav = dav.lock().unwrap();
        let names: Vec<&str> = dav.files.keys().map(String::as_str).collect();
        assert_eq!(names, ["/dav/Saves/gba/Game%20One.srm"]);
        assert_eq!(dav.files["/dav/Saves/gba/Game%20One.srm"].0, "save");
        assert_eq!(
            methods(&server),
            [
                "PROPFIND", "PUT", "MKCOL", "MKCOL", "PUT", "PROPFIND", "MOVE", "PROPFIND"
            ]
        );
        let requests = server.requests();
        assert_eq!(requests[2].target, "/dav/Saves/");
        assert_eq!(requests[3].target, "/dav/Saves/gba/");
        let temp = &requests[1].target;
        assert!(temp.starts_with("/dav/Saves/gba/.kiln-"), "{temp}");
        let mv = &requests[6];
        assert_eq!(&mv.target, temp);
        assert_eq!(mv.header("overwrite"), Some("F"));
        assert_eq!(
            mv.header("destination"),
            Some(
                format!(
                    "http://127.0.0.1:{}/dav/Saves/gba/Game%20One.srm",
                    server.port
                )
                .as_str()
            )
        );
        for r in &requests {
            assert_eq!(r.header("authorization"), Some("Basic ZG9yYTpwdw=="));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn replaces_a_file_only_at_the_version_expected() {
        let (server, dav) = dav_server();
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/dav/", server.port);
        run(async {
            let share = crate::finder::opener::open_share(&url, &ctx).unwrap();
            let first = share.put("a.srm", b"one", Expect::Absent).await.unwrap();
            let err = share
                .put("a.srm", b"two", Expect::Absent)
                .await
                .unwrap_err();
            assert!(err.is::<Changed>(), "{err:#}");
            let err = share
                .put("a.srm", b"two", Expect::Version("\"e0\"".into()))
                .await
                .unwrap_err();
            assert!(err.is::<Changed>(), "{err:#}");
            let second = share
                .put("a.srm", b"two", Expect::Version(first.clone()))
                .await
                .unwrap();
            assert_ne!(first, second);
            let err = share
                .put("gone.srm", b"x", Expect::Version(second))
                .await
                .unwrap_err();
            assert!(err.is::<Changed>(), "{err:#}");
        });
        // Each write that found another file deleted its temporary file.
        let dav = dav.lock().unwrap();
        let files: Vec<(&str, &str)> = dav
            .files
            .iter()
            .map(|(k, v)| (k.as_str(), v.0.as_str()))
            .collect();
        assert_eq!(files, [("/dav/a.srm", "two")]);
        let overwrite: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|r| r.method == "MOVE")
            .map(|r| r.header("overwrite").map(str::to_owned))
            .collect();
        assert_eq!(
            overwrite,
            [Some("F".into()), Some("F".into()), Some("T".into())]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deletes_a_file_also_when_it_is_not_there() {
        let (server, dav) = dav_server();
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/dav/", server.port);
        run(async {
            let share = crate::finder::opener::open_share(&url, &ctx).unwrap();
            share.put("a.state1", b"s", Expect::Absent).await.unwrap();
            share.delete("a.state1").await.unwrap();
            share.delete("a.state1").await.unwrap();
        });
        assert!(dav.lock().unwrap().files.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_refused_write_is_an_error_and_no_change() {
        // A server that answers every write with 409, also after MKCOL:
        // the folder it says is missing never comes.
        let server = Server::start(|req| match req.method.as_str() {
            "MKCOL" => reply(201, &[], ""),
            "PUT" => reply(409, &[], ""),
            "MOVE" | "DELETE" => reply(403, &[], ""),
            _ => reply(404, &[], ""),
        });
        let (ctx, dir) = ctx(Credentials::default());
        let url = format!("webdav://127.0.0.1:{}/dav/", server.port);
        run(async {
            let share = crate::finder::opener::open_share(&url, &ctx).unwrap();
            let err = share
                .put("S/a.srm", b"x", Expect::Absent)
                .await
                .unwrap_err();
            assert!(!err.is::<Changed>(), "{err:#}");
            let err = share.delete("a.srm").await.unwrap_err();
            assert!(format!("{err:#}").contains("403"), "{err:#}");
        });
        // The last write's temporary file is deleted too.
        assert_eq!(
            methods(&server),
            ["PUT", "MKCOL", "PUT", "DELETE", "DELETE"]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opens_a_webdav_url_without_a_slash_and_refuses_https() {
        let (ctx, dir) = ctx(Credentials::default());
        let opened = crate::finder::opener::open_share("webdav://nas.local/dav/index.tsv", &ctx);
        // A URL without a final `/` is a folder.
        assert!(opened.is_ok());
        let err = crate::finder::opener::open_share("https://nas.local/saves/", &ctx).err();
        assert!(format!("{:#}", err.unwrap()).contains("does not write to https"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
