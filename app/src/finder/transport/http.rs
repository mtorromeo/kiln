//! HTTP and HTTPS. A listing reads the autoindex page of the server
//! (Apache, nginx, lighttpd); ranges and resume use `Range` when the server
//! answers with `Accept-Ranges`, and the ETag or `Last-Modified` is the
//! version of a file.
//!
//! The root is the source's URL. A URL that ends with `/` is a folder, and
//! a file's URL is the root followed by the file's path. Any other URL is
//! one file, and the empty path names it: [`Transport::list`] of `""` gives
//! that file alone, with its size and version from a `HEAD`.
//!
//! A login from the URL or `credentials.toml` goes out as Basic auth, and
//! only to the root's host. For `https://`, `insecure` turns the
//! certificate check off and `fingerprint` pins the certificate
//! (`transport::tls`).
//!
//! Sizes in a listing are what the page shows. Apache and lighttpd round
//! them (`12K`, `1.2M`), so a download checks its length against the
//! server's `Content-Length`, not against the listing.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use reqwest::header::{self, HeaderMap};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use tokio::io::AsyncWriteExt;
use url::Url;

use super::{
    BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport, Validated,
    percent_decode, tls,
};
use crate::finder::model::sources::Scheme;
use crate::finder::transport::Progress;

/// A download or range read fails after this long without data.
const STALL_AFTER: Duration = Duration::from_secs(90);
/// How often a transfer checks its stop flag while it waits for data.
const POLL: Duration = Duration::from_secs(1);
/// The buffer between the network and the SD card.
const WRITE_BUFFER: usize = 256 * 1024;

/// An HTTP server, with the source's URL as root.
pub struct HttpTransport {
    /// The source's URL without its user and password.
    root: Url,
    user: Option<(String, Option<String>)>,
    client: reqwest::Client,
}

/// Opens the transport on `url`, its root.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    Ok(Box::new(build(url, ctx)?))
}

/// Asks the server whether the page or file at `url` changed since the
/// version `known` ([`RemoteFile::version`]): a `HEAD` with
/// `If-None-Match` or `If-Modified-Since`. A server that answers 304, or
/// with the same ETag or date, has not changed it. A server that gives
/// neither, as nginx does for its autoindex pages, has changed it every
/// time.
pub async fn validate(url: &str, ctx: &Context, known: Option<&str>) -> Result<Validated> {
    let t = build(url, ctx)?;
    let url = t.root.clone();
    let mut req = t.request(Method::HEAD, &url);
    if let Some(v) = known {
        req = if v.starts_with('"') || v.starts_with("W/") {
            req.header(header::IF_NONE_MATCH, v)
        } else {
            req.header(header::IF_MODIFIED_SINCE, v)
        };
    }
    let resp = t.send(req, &url).await?;
    if resp.status() == StatusCode::NOT_MODIFIED {
        return Ok(Validated::Unchanged);
    }
    let resp = resp
        .error_for_status()
        .with_context(|| format!("requesting {url}"))?;
    let version = version_of(resp.headers());
    Ok(match (version, known) {
        (Some(new), Some(old)) if new == old => Validated::Unchanged,
        (version, _) => Validated::Changed { version },
    })
}

/// The transport on `url`, its root.
fn build(url: &str, ctx: &Context) -> Result<HttpTransport> {
    let scheme = Scheme::of(url)?;
    ensure!(
        matches!(scheme, Scheme::Http | Scheme::Https),
        "{} is not an HTTP URL",
        redact(url)
    );
    let mut root = Url::parse(url).with_context(|| format!("reading {}", redact(url)))?;
    let login = ctx.credentials.login(url)?;
    let _ = root.set_username("");
    let _ = root.set_password(None);
    let client = if scheme == Scheme::Https {
        tls::reqwest_client(&login, &ctx.http, crate::finder::transport::USER_AGENT)?
    } else {
        ctx.http.clone()
    };
    Ok(HttpTransport {
        root,
        user: login.user.map(|u| (u, login.password)),
        client,
    })
}

/// `url` with its password replaced, for messages and logs.
fn redact(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut u) if u.password().is_some() => {
            let _ = u.set_password(Some("***"));
            u.to_string()
        }
        Ok(u) => u.to_string(),
        Err(_) => "the URL".into(),
    }
}

impl HttpTransport {
    /// The URL of `path` below the root, each part percent-encoded. A
    /// `path` ending with `/` gives a folder's URL.
    fn url_of(&self, path: &str) -> Result<Url> {
        let mut url = self.root.clone();
        if path.is_empty() {
            return Ok(url);
        }
        let folder = self.root.path().ends_with('/');
        {
            let mut segs = url
                .path_segments_mut()
                .ok()
                .context("the URL has no path")?;
            if folder {
                segs.pop_if_empty();
            } else {
                segs.pop();
            }
            segs.extend(path.split('/'));
        }
        url.set_query(None);
        Ok(url)
    }

    fn file_url(&self, file: &RemoteFile) -> Result<Url> {
        match &file.url {
            Some(u) => Url::parse(u).with_context(|| format!("reading {}", redact(u))),
            None => self.url_of(&file.path),
        }
    }

    /// A request, with the login when it goes to the root's server.
    fn request(&self, method: Method, url: &Url) -> RequestBuilder {
        let req = self.client.request(method, url.clone());
        match &self.user {
            Some((user, password)) if url.origin() == self.root.origin() => {
                req.basic_auth(user, password.as_deref())
            }
            _ => req,
        }
    }

    async fn send(&self, req: RequestBuilder, url: &Url) -> Result<Response> {
        let resp = req
            .send()
            .await
            .with_context(|| format!("requesting {url}"))?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            bail!("{url}: the server wants a login (401)");
        }
        Ok(resp)
    }

    /// The file at the root, from a `HEAD`, or a one-byte `GET` when the
    /// server refuses `HEAD`.
    async fn stat(&self, url: &Url) -> Result<(RemoteFile, Support)> {
        let head = self.send(self.request(Method::HEAD, url), url).await?;
        let (headers, ranges) = if head.status().is_success() {
            let ranges = accepts_ranges(head.headers());
            (head.headers().clone(), ranges)
        } else {
            let resp = self
                .send(
                    self.request(Method::GET, url)
                        .header(header::RANGE, "bytes=0-0"),
                    url,
                )
                .await?
                .error_for_status()
                .with_context(|| format!("requesting {url}"))?;
            (
                resp.headers().clone(),
                resp.status() == StatusCode::PARTIAL_CONTENT,
            )
        };
        let size = content_range_total(&headers).or_else(|| content_length(&headers));
        let file = RemoteFile {
            size,
            version: version_of(&headers),
            ..RemoteFile::default()
        };
        Ok((
            file,
            Support {
                ranges,
                resume: ranges,
            },
        ))
    }

    async fn run_support(&self, file: &RemoteFile) -> Result<Support> {
        let url = self.file_url(file)?;
        let head = self.send(self.request(Method::HEAD, &url), &url).await?;
        if head.status().is_success() && accepts_ranges(head.headers()) {
            return Ok(Support {
                ranges: true,
                resume: true,
            });
        }
        // Some servers answer ranges without saying so, or refuse HEAD.
        let resp = self
            .send(
                self.request(Method::GET, &url)
                    .header(header::RANGE, "bytes=0-0"),
                &url,
            )
            .await?
            .error_for_status()
            .with_context(|| format!("requesting {url}"))?;
        let ranges = resp.status() == StatusCode::PARTIAL_CONTENT;
        Ok(Support {
            ranges,
            resume: ranges,
        })
    }

    async fn run_list(&self, dir: &str) -> Result<Vec<RemoteFile>> {
        if dir.is_empty() && !self.root.path().ends_with('/') {
            let (file, _) = self.stat(&self.root).await?;
            return Ok(vec![file]);
        }
        let url = self.url_of(dir)?;
        let resp = self
            .send(self.request(Method::GET, &url), &url)
            .await?
            .error_for_status()
            .with_context(|| format!("listing {url}"))?;
        let page = resp
            .text()
            .await
            .with_context(|| format!("reading {url}"))?;
        Ok(parse_autoindex(&page, &url)
            .into_iter()
            .map(|e| RemoteFile {
                path: format!("{dir}{}", e.name),
                size: e.size,
                dir: e.dir,
                ..RemoteFile::default()
            })
            .collect())
    }

    async fn run_read_range(
        &self,
        file: &RemoteFile,
        offset: u64,
        len: u64,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let url = self.file_url(file)?;
        let range = format!("bytes={offset}-{}", offset + len - 1);
        let mut resp = self
            .send(
                self.request(Method::GET, &url).header(header::RANGE, range),
                &url,
            )
            .await?
            .error_for_status()
            .with_context(|| format!("reading {url}"))?;
        if resp.status() != StatusCode::PARTIAL_CONTENT {
            bail!("{url}: the server does not read byte ranges");
        }
        ensure!(
            content_range_start(resp.headers()) == Some(offset),
            "{url}: the server sent another range"
        );
        progress.total.store(len, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);
        let mut out = Vec::with_capacity(usize::try_from(len)?);
        let never = std::sync::atomic::AtomicBool::new(false);
        while let Some(chunk) = next_chunk(&mut resp, &never, &url).await? {
            out.extend_from_slice(&chunk);
            progress.done.store(out.len() as u64, Ordering::Relaxed);
            if out.len() as u64 >= len {
                break;
            }
        }
        ensure!(
            out.len() as u64 == len,
            "{url}: got {} of {len} bytes",
            out.len()
        );
        Ok(out)
    }

    async fn run_download(
        &self,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        let url = self.file_url(file)?;
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        let have = tokio::fs::metadata(dest).await.map_or(0, |m| m.len());
        let from = resume.from.min(have);
        if from > 0 {
            let mut req = self
                .request(Method::GET, &url)
                .header(header::RANGE, format!("bytes={from}-"));
            if let Some(v) = resume.version.as_deref().filter(|v| usable_if_range(v)) {
                req = req.header(header::IF_RANGE, v);
            }
            let resp = self.send(req, &url).await?;
            let status = resp.status();
            let version = version_of(resp.headers());
            let same = resume.version.is_none() || version == resume.version;
            if status == StatusCode::RANGE_NOT_SATISFIABLE
                && same
                && content_range_total(resp.headers()) == Some(from)
            {
                // The part file is already complete.
                return Ok(Downloaded {
                    bytes: from,
                    restarted: false,
                    version,
                });
            }
            if status == StatusCode::PARTIAL_CONTENT
                && same
                && content_range_start(resp.headers()) == Some(from)
            {
                let total = content_range_total(resp.headers());
                return self
                    .write_body(resp, &url, dest, from, total, false, version, ctl)
                    .await;
            }
            if status == StatusCode::OK {
                let total = content_length(resp.headers());
                return self
                    .write_body(resp, &url, dest, 0, total, true, version, ctl)
                    .await;
            }
            if !status.is_success() && status != StatusCode::RANGE_NOT_SATISFIABLE {
                resp.error_for_status()
                    .with_context(|| format!("downloading {url}"))?;
            }
            tracing::info!("{url} changed or cannot resume: downloading it again");
        }
        let resp = self
            .send(self.request(Method::GET, &url), &url)
            .await?
            .error_for_status()
            .with_context(|| format!("downloading {url}"))?;
        let version = version_of(resp.headers());
        let total = content_length(resp.headers());
        self.write_body(resp, &url, dest, 0, total, true, version, ctl)
            .await
    }

    /// Writes the body of `resp` to `dest` after its first `from` bytes.
    #[allow(clippy::too_many_arguments)]
    async fn write_body(
        &self,
        mut resp: Response,
        url: &Url,
        dest: &Path,
        from: u64,
        total: Option<u64>,
        restarted: bool,
        version: Option<String>,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        let f = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dest)
            .await
            .with_context(|| format!("opening {}", dest.display()))?;
        f.set_len(from).await?;
        let mut f = tokio::io::BufWriter::with_capacity(WRITE_BUFFER, f);
        {
            use tokio::io::AsyncSeekExt;
            f.seek(std::io::SeekFrom::Start(from)).await?;
        }
        let mut done = from;
        ctl.progress
            .total
            .store(total.unwrap_or(0), Ordering::Relaxed);
        ctl.progress.done.store(done, Ordering::Relaxed);
        let result = async {
            while let Some(chunk) = next_chunk(&mut resp, ctl.stop, url).await? {
                f.write_all(&chunk)
                    .await
                    .with_context(|| format!("writing {}", dest.display()))?;
                done += chunk.len() as u64;
                ctl.progress.done.store(done, Ordering::Relaxed);
            }
            anyhow::Ok(())
        }
        .await;
        f.flush()
            .await
            .with_context(|| format!("writing {}", dest.display()))?;
        result?;
        if let Some(total) = total {
            ensure!(
                done == total,
                "{url}: the server sent {done} of {total} bytes"
            );
        }
        Ok(Downloaded {
            bytes: done,
            restarted,
            version,
        })
    }
}

/// The next piece of the body, or `None` at its end. It returns
/// [`super::Stopped`] soon after `stop` is set, and fails after
/// [`STALL_AFTER`] without data.
async fn next_chunk(
    resp: &mut Response,
    stop: &std::sync::atomic::AtomicBool,
    url: &Url,
) -> Result<Option<bytes::Bytes>> {
    let started = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(crate::finder::transport::Stopped.into());
        }
        match tokio::time::timeout(POLL, resp.chunk()).await {
            Ok(chunk) => return chunk.with_context(|| format!("reading {url}")),
            Err(_) if started.elapsed() > STALL_AFTER => {
                bail!("{url}: no data for {}s", STALL_AFTER.as_secs())
            }
            Err(_) => {}
        }
    }
}

fn accepts_ranges(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|u| u.trim().eq_ignore_ascii_case("bytes")))
}

fn content_length(h: &HeaderMap) -> Option<u64> {
    h.get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// `Content-Range: bytes <start>-<end>/<total>`, or `bytes */<total>`.
fn content_range(h: &HeaderMap) -> Option<(Option<u64>, Option<u64>)> {
    let v = h.get(header::CONTENT_RANGE)?.to_str().ok()?;
    let v = v.trim().strip_prefix("bytes")?.trim();
    let (range, total) = v.split_once('/')?;
    let start = range
        .split_once('-')
        .and_then(|(s, _)| s.trim().parse().ok());
    Some((start, total.trim().parse().ok()))
}

fn content_range_start(h: &HeaderMap) -> Option<u64> {
    content_range(h)?.0
}

fn content_range_total(h: &HeaderMap) -> Option<u64> {
    content_range(h)?.1
}

/// The file's version: a strong ETag, else `Last-Modified`.
fn version_of(h: &HeaderMap) -> Option<String> {
    let get = |name| {
        h.get(name)
            .and_then(|v: &header::HeaderValue| v.to_str().ok())
            .map(str::to_owned)
    };
    get(header::ETAG)
        .filter(|e| !e.starts_with("W/"))
        .or_else(|| get(header::LAST_MODIFIED))
}

/// Whether `version` can go in `If-Range`: a strong ETag or a date.
fn usable_if_range(version: &str) -> bool {
    !version.starts_with("W/")
}

/// One entry of an autoindex page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub name: String,
    pub dir: bool,
    pub size: Option<u64>,
}

/// The files and folders of an autoindex page of Apache, nginx or
/// lighttpd at `page`: every link to a name right inside the page's
/// folder, with the size shown after it when there is one. Links to the
/// parent, to other hosts and the column sort links are left out.
pub fn parse_autoindex(html: &str, page: &Url) -> Vec<IndexEntry> {
    let mut base = page.clone();
    base.set_query(None);
    base.set_fragment(None);
    let base_str = base.as_str().to_owned();
    let lower = html.to_ascii_lowercase();
    let mut out: Vec<IndexEntry> = Vec::new();
    let mut at = 0;
    while let Some(found) = lower[at..].find("<a ") {
        let tag_start = at + found;
        let Some(tag_len) = lower[tag_start..].find('>') else {
            break;
        };
        let tag = &html[tag_start..tag_start + tag_len];
        let after = tag_start + tag_len + 1;
        // The rest of the entry's line or row: its date, size and
        // description.
        let close = lower[after..].find("</a>").map_or(after, |i| after + i + 4);
        let next = ["<a ", "</tr>", "\n"]
            .iter()
            .filter_map(|m| lower[close..].find(m))
            .min()
            .map_or(html.len(), |i| close + i);
        at = close.max(after);
        let Some(href) = attribute(tag, "href") else {
            continue;
        };
        let href = decode_entities(&href);
        if href.is_empty() || href.starts_with('?') || href.starts_with('#') {
            continue;
        }
        let Ok(target) = base.join(&href) else {
            continue;
        };
        let target = target.as_str();
        let Some(rest) = target.strip_prefix(base_str.as_str()) else {
            continue;
        };
        if rest.contains(['?', '#']) {
            continue;
        }
        let (rest, dir) = match rest.strip_suffix('/') {
            Some(r) => (r, true),
            None => (rest, false),
        };
        if rest.is_empty() || rest.contains('/') {
            continue;
        }
        let name = percent_decode(rest);
        if name == "." || name == ".." || out.iter().any(|e| e.name == name) {
            continue;
        }
        let size = if dir {
            None
        } else {
            size_in(&html[close..next])
        };
        out.push(IndexEntry { name, dir, size });
    }
    out
}

/// The value of the attribute `name` of the tag text `tag`.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut at = 0;
    while let Some(i) = lower[at..].find(name) {
        let start = at + i;
        at = start + name.len();
        let before_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let rest = lower[at..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let value_at = tag.len() - rest.len() + 1;
        let value = tag[value_at..].trim_start();
        return Some(match value.chars().next()? {
            q @ ('"' | '\'') => value[1..].split(q).next()?.to_owned(),
            _ => value
                .split(|c: char| c.is_whitespace() || c == '>')
                .next()?
                .to_owned(),
        });
    }
    None
}

/// The last size in `text`, a piece of a listing after a link: bytes
/// (`123456`), or a rounded size (`12K`, `1.2M`, `3.4 GiB`).
fn size_in(text: &str) -> Option<u64> {
    let plain = strip_tags(text);
    let tokens: Vec<&str> = plain.split_whitespace().collect();
    let mut found = None;
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        // A unit may follow the number as its own word ("1.2 MiB").
        let unit = tokens
            .get(i + 1)
            .copied()
            .filter(|u| unit_factor(u).is_some());
        if let Some(n) = parse_size(t, unit) {
            found = Some(n);
            if unit.is_some() {
                i += 1;
            }
        }
        i += 1;
    }
    found
}

fn unit_factor(unit: &str) -> Option<u64> {
    let u = unit.to_ascii_lowercase();
    let u = u.trim_end_matches("ib").trim_end_matches('b');
    Some(match u {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return None,
    })
}

fn parse_size(token: &str, unit: Option<&str>) -> Option<u64> {
    let digits = token
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(token.len());
    let (num, suffix) = token.split_at(digits);
    if num.is_empty() || num.starts_with('.') || num.matches('.').count() > 1 {
        return None;
    }
    let factor = match (suffix, unit) {
        ("", Some(u)) => unit_factor(u)?,
        ("", None) => 1,
        (s, _) => unit_factor(s).filter(|_| !s.is_empty())?,
    };
    if factor == 1 && num.contains('.') {
        return None;
    }
    let value: f64 = num.parse().ok()?;
    Some((value * factor as f64) as u64)
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out)
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let c = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

impl Transport for HttpTransport {
    fn support<'a>(&'a self, file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(self.run_support(file))
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteFile>>> {
        Box::pin(self.run_list(dir))
    }

    fn read_range<'a>(
        &'a self,
        file: &'a RemoteFile,
        offset: u64,
        len: u64,
        progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(self.run_read_range(file, offset, len, progress))
    }

    fn download<'a>(
        &'a self,
        file: &'a RemoteFile,
        dest: &'a Path,
        resume: Resume,
        ctl: Control<'a>,
    ) -> BoxFuture<'a, Result<Downloaded>> {
        Box::pin(self.run_download(file, dest, resume, ctl))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::finder::model::credentials::Credentials;
    use crate::finder::model::paths::Paths;
    use crate::finder::testserver::{Resource, Server};

    const APACHE: &str = r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 3.2 Final//EN">
<html><head><title>Index of /roms/gb</title></head><body>
<h1>Index of /roms/gb</h1>
<table>
<tr><th valign="top"><img src="/icons/blank.gif" alt="[ICO]"></th><th><a href="?C=N;O=D">Name</a></th><th><a href="?C=M;O=A">Last modified</a></th><th><a href="?C=S;O=A">Size</a></th><th><a href="?C=D;O=A">Description</a></th></tr>
<tr><th colspan="5"><hr></th></tr>
<tr><td valign="top"><img src="/icons/back.gif" alt="[PARENTDIR]"></td><td><a href="/roms/">Parent Directory</a></td><td>&nbsp;</td><td align="right">  - </td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/folder.gif" alt="[DIR]"></td><td><a href="Homebrew/">Homebrew/</a></td><td align="right">2024-03-15 10:00  </td><td align="right">  - </td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/compressed.gif" alt="[   ]"></td><td><a href="Tetris%20(World).zip">Tetris (World).zip</a></td><td align="right">2024-03-15 10:00  </td><td align="right"> 32K</td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/compressed.gif" alt="[   ]"></td><td><a href="Zelda%20%231%20%26%20Co%20%5b!%5d.zip">Zelda #1 &amp; Co [!].zip</a></td><td align="right">2024-03-15 10:00  </td><td align="right">1.2M</td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/text.gif" alt="[TXT]"></td><td><a href="tiny.txt">tiny.txt</a></td><td align="right">2024-03-15 10:00  </td><td align="right">7 </td><td>&nbsp;</td></tr>
<tr><th colspan="5"><hr></th></tr>
</table>
<address>Apache/2.4.62 (Debian) Server at example.org Port 80</address>
</body></html>
"#;

    const NGINX: &str = r#"<html>
<head><title>Index of /roms/gb/</title></head>
<body>
<h1>Index of /roms/gb/</h1><hr><pre><a href="../">../</a>
<a href="Homebrew/">Homebrew/</a>                                          15-Mar-2024 10:00                   -
<a href="Tetris%20(World).zip">Tetris (World).zip</a>                                 15-Mar-2024 10:00               32768
<a href="Zelda%20%231%20%26%20Co%20%5B!%5D.zip">Zelda #1 &amp; Co [!].zip</a>                           15-Mar-2024 10:00             1258291
<a href="tiny.txt">tiny.txt</a>                                           15-Mar-2024 10:00                   7
</pre><hr></body>
</html>
"#;

    const LIGHTTPD: &str = r#"<!DOCTYPE html>
<html><head><title>Index of /roms/gb/</title></head><body>
<h2>Index of /roms/gb/</h2>
<div class="list">
<table summary="Directory Listing" cellpadding="0" cellspacing="0">
<thead><tr><th class="n">Name</th><th class="m">Last Modified</th><th class="s">Size</th><th class="t">Type</th></tr></thead>
<tbody>
<tr class="d"><td class="n"><a href="../">Parent Directory</a>/</td><td class="m">&nbsp;</td><td class="s">- &nbsp;</td><td class="t">Directory</td></tr>
<tr class="d"><td class="n"><a href="Homebrew/">Homebrew</a>/</td><td class="m">2024-Mar-15 10:00:00</td><td class="s">- &nbsp;</td><td class="t">Directory</td></tr>
<tr><td class="n"><a href="Tetris%20%28World%29.zip">Tetris (World).zip</a></td><td class="m">2024-Mar-15 10:00:00</td><td class="s">32.0K</td><td class="t">application/zip</td></tr>
<tr><td class="n"><a href="Zelda%20%231%20%26%20Co%20%5B%21%5D.zip">Zelda #1 &amp; Co [!].zip</a></td><td class="m">2024-Mar-15 10:00:00</td><td class="s">1.2M</td><td class="t">application/zip</td></tr>
<tr><td class="n"><a href="tiny.txt">tiny.txt</a></td><td class="m">2024-Mar-15 10:00:00</td><td class="s">0.1K</td><td class="t">text/plain</td></tr>
</tbody>
</table>
</div>
<div class="foot">lighttpd/1.4.76</div>
</body></html>
"#;

    fn names(entries: &[IndexEntry]) -> Vec<(&str, bool)> {
        entries.iter().map(|e| (e.name.as_str(), e.dir)).collect()
    }

    #[test]
    fn reads_the_autoindex_of_apache_nginx_and_lighttpd() {
        let page = Url::parse("http://example.org/roms/gb/").unwrap();
        let want = [
            ("Homebrew", true),
            ("Tetris (World).zip", false),
            ("Zelda #1 & Co [!].zip", false),
            ("tiny.txt", false),
        ];
        for (server, html, sizes) in [
            ("apache", APACHE, [32 << 10, 1_258_291, 7]),
            ("nginx", NGINX, [32768, 1_258_291, 7]),
            ("lighttpd", LIGHTTPD, [32 << 10, 1_258_291, 102]),
        ] {
            let entries = parse_autoindex(html, &page);
            assert_eq!(names(&entries), want, "{server}");
            assert_eq!(entries[0].size, None, "{server}");
            let got: Vec<u64> = entries[1..].iter().map(|e| e.size.unwrap()).collect();
            assert_eq!(got, sizes, "{server}");
        }
    }

    #[test]
    fn reads_sizes_and_attributes() {
        assert_eq!(
            size_in("<td>2024-03-15 10:00</td><td> 12K</td>"),
            Some(12 << 10)
        );
        assert_eq!(size_in("15-Mar-2024 10:00  -"), None);
        assert_eq!(size_in(" 1.5 GiB "), Some(3 << 29));
        assert_eq!(size_in("3.5"), None);
        assert_eq!(
            attribute("<a class=x HREF='a b.zip'", "href").as_deref(),
            Some("a b.zip")
        );
        assert_eq!(
            attribute("<a data-href=\"x\" href=y.zip", "href").as_deref(),
            Some("y.zip")
        );
        assert_eq!(decode_entities("a&amp;b&#39;c&#x21;&bogus"), "a&b'c!&bogus");
    }

    fn ctx(dir: &str) -> Context {
        Context {
            paths: Paths::new(&std::env::temp_dir().join(dir)),
            http: reqwest::Client::new(),
            session: None,
            credentials: Arc::new(Credentials::default()),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-http-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn body(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    #[test]
    fn lists_folders_and_a_file_root() {
        let server = Server::start();
        server.put("/roms/gb/", Resource::html(NGINX));
        server.put(
            "/roms/gb/Homebrew/",
            Resource::html("<pre><a href=\"../\">../</a>\n<a href=\"a.gb\">a.gb</a>  1-Jan-2024 00:00  10\n</pre>"),
        );
        let file = Resource {
            etag: Some("\"v1\"".into()),
            ..Resource::file(body(5000, 1))
        };
        server.put("/one/Game (USA).zip", file);
        let ctx = ctx("kiln-http-list");
        runtime().block_on(async {
            let t = open(&server.url("/roms/gb/"), &ctx).unwrap();
            let root = t.list("").await.unwrap();
            assert_eq!(root.len(), 4);
            assert!(root[0].dir && root[0].path == "Homebrew");
            assert_eq!(root[1].path, "Tetris (World).zip");
            let sub = t.list("Homebrew/").await.unwrap();
            assert_eq!(
                sub,
                vec![RemoteFile {
                    path: "Homebrew/a.gb".into(),
                    size: Some(10),
                    ..RemoteFile::default()
                }]
            );

            let t = open(&server.url("/one/Game%20(USA).zip"), &ctx).unwrap();
            let root = t.list("").await.unwrap();
            assert_eq!(root.len(), 1);
            assert_eq!(root[0].path, "");
            assert_eq!(root[0].size, Some(5000));
            assert_eq!(root[0].version.as_deref(), Some("\"v1\""));
        });
    }

    #[test]
    fn reads_ranges_and_tells_when_it_cannot() {
        let server = Server::start();
        let data = body(10_000, 3);
        server.put("/z/a #1.zip", Resource::file(data.clone()));
        server.put(
            "/z/plain.zip",
            Resource {
                ranges: false,
                ..Resource::file(data.clone())
            },
        );
        let ctx = ctx("kiln-http-range");
        runtime().block_on(async {
            let t = open(&server.url("/z/"), &ctx).unwrap();
            let f = RemoteFile::at("a #1.zip");
            let s = t.support(&f).await.unwrap();
            assert!(s.ranges && s.resume);
            let p = Progress::default();
            assert_eq!(t.read_range(&f, 100, 50, &p).await.unwrap(), data[100..150]);
            let plain = RemoteFile::at("plain.zip");
            assert_eq!(t.support(&plain).await.unwrap(), Support::default());
            assert!(t.read_range(&plain, 0, 10, &p).await.is_err());
        });
    }

    #[test]
    fn resumes_restarts_and_checks_the_length() {
        let server = Server::start();
        let dir = temp("resume");
        let dest = dir.join("game.zip.part");
        let v1 = body(100_000, 5);
        let res = |data: &[u8], etag: &str| Resource {
            etag: Some(etag.into()),
            ..Resource::file(data.to_vec())
        };
        server.put("/g.zip", res(&v1, "\"one\""));
        let ctx = ctx("kiln-http-dl");
        let t = open(&server.url("/g.zip"), &ctx).unwrap();
        let progress = Progress::default();
        let stop = AtomicBool::new(false);
        let ctl = Control {
            progress: &progress,
            stop: &stop,
        };
        let f = RemoteFile::at("");
        runtime().block_on(async {
            // A part file with the first 40,000 bytes continues.
            std::fs::write(&dest, &v1[..40_000]).unwrap();
            let resume = Resume {
                from: 40_000,
                version: Some("\"one\"".into()),
            };
            let d = t.download(&f, &dest, resume.clone(), ctl).await.unwrap();
            assert_eq!(d.bytes, 100_000);
            assert!(!d.restarted);
            assert_eq!(d.version.as_deref(), Some("\"one\""));
            assert_eq!(std::fs::read(&dest).unwrap(), v1);
            let last = server.requests().pop().unwrap();
            assert_eq!(
                last.headers.get("range").map(String::as_str),
                Some("bytes=40000-")
            );
            assert_eq!(
                last.headers.get("if-range").map(String::as_str),
                Some("\"one\"")
            );

            // A complete part file needs nothing more.
            let d = t
                .download(
                    &f,
                    &dest,
                    Resume {
                        from: 100_000,
                        ..resume.clone()
                    },
                    ctl,
                )
                .await
                .unwrap();
            assert_eq!((d.bytes, d.restarted), (100_000, false));

            // The file changed on the server: it starts again from zero.
            let v2 = body(90_000, 9);
            server.put("/g.zip", res(&v2, "\"two\""));
            std::fs::write(&dest, &v1[..40_000]).unwrap();
            let d = t.download(&f, &dest, resume.clone(), ctl).await.unwrap();
            assert!(d.restarted);
            assert_eq!(d.version.as_deref(), Some("\"two\""));
            assert_eq!(std::fs::read(&dest).unwrap(), v2);

            // A server that ignores ranges sends it all again.
            server.put(
                "/g.zip",
                Resource {
                    ranges: false,
                    ..res(&v2, "\"two\"")
                },
            );
            std::fs::write(&dest, &v2[..1000]).unwrap();
            let d = t
                .download(
                    &f,
                    &dest,
                    Resume {
                        from: 1000,
                        version: Some("\"two\"".into()),
                    },
                    ctl,
                )
                .await
                .unwrap();
            assert!(d.restarted);
            assert_eq!(std::fs::read(&dest).unwrap(), v2);

            // A connection cut short fails and leaves the bytes it got.
            server.put(
                "/g.zip",
                Resource {
                    cut_after: Some(30_000),
                    ..res(&v2, "\"two\"")
                },
            );
            let _ = std::fs::remove_file(&dest);
            assert!(t.download(&f, &dest, Resume::default(), ctl).await.is_err());
            assert_eq!(std::fs::metadata(&dest).unwrap().len(), 30_000);

            // A stopped download returns Stopped.
            stop.store(true, Ordering::Relaxed);
            let err = t
                .download(&f, &dest, Resume::default(), ctl)
                .await
                .unwrap_err();
            assert!(err.is::<crate::finder::transport::Stopped>(), "{err:#}");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sends_the_login_only_to_its_server() {
        let server = Server::start();
        server.put(
            "/private/a.bin",
            Resource {
                auth: Some("games:s3cret".into()),
                ..Resource::file(b"hello".to_vec())
            },
        );
        let dir = temp("auth");
        let ctx = ctx("kiln-http-auth");
        let progress = Progress::default();
        let stop = AtomicBool::new(false);
        let ctl = Control {
            progress: &progress,
            stop: &stop,
        };
        runtime().block_on(async {
            let anon = open(&server.url("/private/"), &ctx).unwrap();
            let err = anon
                .download(
                    &RemoteFile::at("a.bin"),
                    &dir.join("x"),
                    Resume::default(),
                    ctl,
                )
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains("401"), "{err:#}");
            let url = server
                .url("/private/")
                .replace("http://", "http://games:s3cret@");
            let t = open(&url, &ctx).unwrap();
            t.download(
                &RemoteFile::at("a.bin"),
                &dir.join("x"),
                Resume::default(),
                ctl,
            )
            .await
            .unwrap();
            assert_eq!(std::fs::read(dir.join("x")).unwrap(), b"hello");
        });
        assert!(!redact("http://games:s3cret@h/").contains("s3cret"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn https_pins_the_certificate_of_its_fingerprint() {
        use crate::finder::transport::tls::tests::{FINGERPRINT, https_server};
        let port = https_server(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
        );
        let host = format!("[\"https://127.0.0.1:{port}\"]\n");
        let lists = |table: String| {
            let ctx = Context {
                credentials: Arc::new(Credentials::parse(&table).unwrap()),
                ..ctx("kiln-https-pin")
            };
            let url = format!("https://127.0.0.1:{port}/a.zip");
            runtime().block_on(async move {
                let t = open(&url, &ctx)?;
                crate::finder::transport::root_file(t.as_ref()).await
            })
        };
        let file = lists(format!("{host}fingerprint = \"{FINGERPRINT}\"\n")).unwrap();
        assert_eq!(
            (file.size, file.version.as_deref()),
            (Some(5), Some("\"v1\""))
        );
        assert!(lists(format!("{host}insecure = true\n")).is_ok());
        let other = format!("{host}fingerprint = \"sha256:{}\"\n", "00".repeat(32));
        assert!(lists(other).is_err(), "another pin fails");
        assert!(
            lists(String::new()).is_err(),
            "a self-signed certificate fails"
        );
    }
}
