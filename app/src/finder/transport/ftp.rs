//! FTP (`ftp://`) and explicit FTP over TLS (`ftps://`, `AUTH TLS`).
//!
//! The client is suppaftp's tokio client, with rustls and aws-lc-rs for
//! TLS. Both schemes use the same stream type: an `ftp://` connection
//! never calls `into_secure`, so its control and data connections stay
//! plain TCP.
//!
//! Paths follow curl. The URL's path is relative to the folder the server
//! puts the user in after login, so `ftp://games@nas/roms/` is `roms` in
//! the home of `games`, and `ftp://nas/%2Fsrv/roms/` is `/srv/roms`. A
//! root URL that does not end with `/` is one file.
//!
//! The kernel of the Miyoo has no IPv6, so Kiln connects to the host's
//! first IPv4 address. Data connections are passive: `EPSV` when the
//! server lists it in `FEAT`, else `PASV`, whose address Kiln replaces
//! with the control connection's, because a NAS behind a router often
//! sends its private address.
//!
//! A listing uses `MLSD` when `FEAT` lists `MLST`, else `LIST` in the Unix
//! or the Windows format. `LIST` runs with no argument after a `CWD` into
//! the folder, because some servers read a folder name with spaces as
//! several paths. A file's version is its modification time,
//! `YYYYMMDDHHMMSS`, from the `modify` fact of `MLSD` or from `MDTM`.
//! Times from `LIST` are not used, because their format changes after six
//! months and a resume would start again for nothing.
//!
//! Ranges and resume need `REST`: `FEAT` listing `REST STREAM`, or a
//! `REST 0` that the server accepts. On the Miyoo `usize` has 32 bits, so
//! suppaftp's `REST` can't go past 4 GiB there; a range beyond that is an
//! error.
//!
//! One idle connection is kept for the next operation, because a zip read
//! by ranges makes several requests in a row. A connection goes back to it
//! only after a transfer that ended cleanly: a range read that stops
//! before the end of the file drops its connection, because servers handle
//! `ABOR` in different ways.

use std::fmt::Display;
use std::io::SeekFrom;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use percent_encoding::percent_decode_str;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use suppaftp::list::ListParser;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsStream, ImplAsyncFtpStream};
use suppaftp::tokio_rustls::TlsConnector;
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use url::Url;

use super::share::{Changed, FileOps, MissingFolder, Share, Stat};
use super::{BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport, tls};
use crate::finder::model::credentials::Login;
use crate::finder::model::sources::Scheme;
use crate::finder::transport::Progress;

/// The longest wait for a connection, a login or a control reply.
const CONTROL: Duration = Duration::from_secs(30);
/// How often a transfer checks the stop flag while no data arrives.
const TICK: Duration = Duration::from_secs(1);
/// A transfer that receives nothing for this long fails.
const IDLE: Duration = Duration::from_secs(60);
/// The size of each read from a data connection.
const CHUNK: usize = 64 * 1024;

type Ftp = ImplAsyncFtpStream<AsyncRustlsStream>;

/// What the server can do, from its `FEAT` reply and a `REST` probe.
#[derive(Debug, Clone, Copy, Default)]
struct Features {
    rest: bool,
    mlsd: bool,
    epsv: bool,
    utf8: bool,
}

/// An FTP server, with a folder or a file as the root.
pub struct FtpTransport {
    scheme: Scheme,
    host: String,
    port: u16,
    /// The root folder from the login folder, decoded: empty, or ending
    /// with `/`.
    root: String,
    /// The root's file name, when the root URL is one file.
    file: Option<String>,
    login: Login,
    features: Mutex<Option<Features>>,
    tls: Mutex<Option<Arc<ClientConfig>>>,
    idle: tokio::sync::Mutex<Option<Ftp>>,
}

/// Opens the transport on `url`, its root. Nothing connects until the
/// first operation.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    Ok(Box::new(FtpTransport::new(url, ctx)?))
}

/// Opens a share on the folder `url`, which ends with `/`.
pub fn open_share(url: &str, ctx: &Context) -> Result<Box<dyn Share>> {
    Ok(Box::new(FtpTransport::new(url, ctx)?))
}

impl FtpTransport {
    fn new(url: &str, ctx: &Context) -> Result<FtpTransport> {
        let scheme = Scheme::of(url)?;
        if !matches!(scheme, Scheme::Ftp | Scheme::Ftps) {
            bail!("{url:?} is not an FTP URL");
        }
        let parsed = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
        let host = parsed
            .host_str()
            .with_context(|| format!("{url:?} names no host"))?
            .to_owned();
        let path = url_path(&parsed);
        let (root, file) = if path.is_empty() || path.ends_with('/') {
            (path, None)
        } else {
            match path.rsplit_once('/') {
                Some((dir, name)) => (format!("{dir}/"), Some(name.to_owned())),
                None => (String::new(), Some(path)),
            }
        };
        Ok(FtpTransport {
            scheme,
            host,
            port: parsed.port().unwrap_or(21),
            root,
            file,
            login: ctx.credentials.login(url)?,
            features: Mutex::new(None),
            tls: Mutex::new(None),
            idle: tokio::sync::Mutex::new(None),
        })
    }
}

/// The decoded path of `url` from the login folder: its path without the
/// first `/`.
fn url_path(url: &Url) -> String {
    let path = url.path();
    let path = path.strip_prefix('/').unwrap_or(path);
    percent_decode_str(path).decode_utf8_lossy().into_owned()
}

/// The text of the server's reply in `e`, or `e` itself.
fn reply(e: &FtpError) -> String {
    match e {
        FtpError::UnexpectedResponse(r) => String::from_utf8_lossy(&r.body).trim().to_owned(),
        e => e.to_string(),
    }
}

/// Waits at most [`CONTROL`] for a control command.
async fn control<T>(
    what: impl Display,
    fut: impl Future<Output = Result<T, FtpError>>,
) -> Result<T> {
    match tokio::time::timeout(CONTROL, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(anyhow!("{what}: {}", reply(&e))),
        Err(_) => Err(anyhow!("{what}: no reply from the server")),
    }
}

/// The 14 digits `YYYYMMDDHHMMSS` at the start of an `MDTM` value or a
/// `modify` fact, without the fraction of a second.
fn version_of(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_digit())
        .find(|run| run.len() >= 14)
        .map(|run| run[..14].to_owned())
}

/// The seconds since 1970 of a version `YYYYMMDDHHMMSS`, a time in UTC.
fn seconds_of(version: &str) -> Option<u64> {
    let digits = version
        .get(..14)
        .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    let n = |at: usize, len: usize| digits[at..at + len].parse::<libc::c_int>().ok();
    // SAFETY: timegm reads and normalises the zeroed tm we own.
    let secs = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = n(0, 4)? - 1900;
        tm.tm_mon = n(4, 2)? - 1;
        tm.tm_mday = n(6, 2)?;
        tm.tm_hour = n(8, 2)?;
        tm.tm_min = n(10, 2)?;
        tm.tm_sec = n(12, 2)?;
        libc::timegm(&mut tm)
    };
    u64::try_from(secs).ok()
}

/// The last word of a reply, as a number: the size of a `SIZE` reply.
fn number_of(text: &str) -> Option<u64> {
    text.split_whitespace().last()?.parse().ok()
}

/// One line of an `MLSD` reply as an entry of `dir`, or `None` for the
/// folder itself, its parent and a line Kiln can't read.
fn parse_mlsd(dir: &str, line: &str) -> Option<RemoteFile> {
    let (facts, name) = match line.strip_prefix(' ') {
        Some(name) => ("", name),
        None => line.split_once("; ")?,
    };
    let name = name.rsplit('/').next().unwrap_or(name);
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let mut file = RemoteFile::at(format!("{dir}{name}"));
    for fact in facts.split(';') {
        let Some((key, value)) = fact.split_once('=') else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "type" => match value.to_ascii_lowercase().as_str() {
                "dir" => file.dir = true,
                "cdir" | "pdir" => return None,
                _ => {}
            },
            "size" => file.size = value.parse().ok(),
            "modify" => file.version = version_of(value),
            _ => {}
        }
    }
    if file.dir {
        file.size = None;
        file.version = None;
    }
    Some(file)
}

/// One line of a `LIST` reply, in the Unix or the Windows format, as an
/// entry of `dir`. A symbolic link is a file of unknown size. The `total`
/// line and lines Kiln can't read give `None`.
fn parse_list(dir: &str, line: &str) -> Option<RemoteFile> {
    let entry = ListParser::parse_posix(line)
        .or_else(|_| ListParser::parse_dos(line))
        .ok()?;
    let name = entry.name();
    let name = name.rsplit('/').next().unwrap_or(name);
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(RemoteFile {
        path: format!("{dir}{name}"),
        size: (entry.is_file() && !entry.is_symlink()).then(|| entry.size() as u64),
        dir: entry.is_directory(),
        ..RemoteFile::default()
    })
}

/// The certificate check of `ftps://`: the pinned certificate when the
/// login has a fingerprint, nothing when it is `insecure`, else the CA
/// store of `SSL_CERT_FILE`. The handshake's signature is always checked,
/// so a copy of the certificate without its key does not pass.
#[derive(Debug)]
struct CertCheck {
    pin: Option<[u8; 32]>,
    insecure: bool,
    store: Option<rustls_platform_verifier::Verifier>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for CertCheck {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Some(pin) = self.pin {
            if tls::matches_pin(end_entity, &pin) {
                return Ok(ServerCertVerified::assertion());
            }
            return Err(rustls::Error::General(
                "the certificate does not match the pinned fingerprint".into(),
            ));
        }
        match &self.store {
            Some(store) => {
                store.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            }
            None if self.insecure => Ok(ServerCertVerified::assertion()),
            None => Err(rustls::Error::General("no CA store".into())),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// The TLS configuration for `login`.
fn tls_config(login: &Login) -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let pin = login
        .fingerprint
        .as_deref()
        .map(tls::parse_fingerprint)
        .transpose()?;
    let store = if pin.is_none() && !login.insecure {
        Some(
            rustls_platform_verifier::Verifier::new(provider.clone())
                .context("reading the CA store")?,
        )
    } else {
        None
    };
    let check = CertCheck {
        pin,
        insecure: login.insecure,
        store,
        algorithms: provider.signature_verification_algorithms,
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(check))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

impl FtpTransport {
    fn what(&self) -> String {
        format!("{}://{}:{}", self.scheme.name(), self.host, self.port)
    }

    fn tls(&self) -> Result<Arc<ClientConfig>> {
        let mut slot = self.tls.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(config) = slot.as_ref() {
            return Ok(config.clone());
        }
        let config = tls_config(&self.login)?;
        *slot = Some(config.clone());
        Ok(config)
    }

    /// A new connection, logged in, in binary mode.
    async fn connect(&self) -> Result<Ftp> {
        let what = self.what();
        let addr = tokio::time::timeout(
            CONTROL,
            tokio::net::lookup_host((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| anyhow!("{what}: no reply from the name server"))?
        .with_context(|| format!("looking up {}", self.host))?
        .find(|a| a.is_ipv4())
        .with_context(|| format!("{} has no IPv4 address", self.host))?;
        let mut ftp = control(
            format!("connecting to {what}"),
            Ftp::connect_timeout(addr, CONTROL),
        )
        .await?;
        if self.scheme == Scheme::Ftps {
            let connector = AsyncRustlsConnector::from(TlsConnector::from(self.tls()?));
            ftp = control(
                format!("starting TLS with {what}"),
                ftp.into_secure(connector, &self.host),
            )
            .await?;
        }
        let user = self.login.user.as_deref().unwrap_or("anonymous");
        let password = match (&self.login.password, user) {
            (Some(p), _) => p.as_str(),
            (None, "anonymous" | "ftp") => "anonymous@",
            (None, _) => "",
        };
        control(
            format!("logging in to {what} as {user}"),
            ftp.login(user, password),
        )
        .await?;
        let features = self.features_of(&mut ftp).await?;
        if features.epsv {
            ftp.set_mode(Mode::ExtendedPassive);
        } else {
            ftp.set_mode(Mode::Passive);
            ftp.set_passive_nat_workaround(true);
        }
        if features.utf8 {
            // A refusal is ignored: servers that list UTF8 mostly have it
            // on already.
            let _ = control("OPTS UTF8", ftp.opts("UTF8", Some("ON"))).await;
        }
        control("TYPE I", ftp.transfer_type(FileType::Binary)).await?;
        Ok(ftp)
    }

    /// The server's features, read on the first connection.
    async fn features_of(&self, ftp: &mut Ftp) -> Result<Features> {
        if let Some(f) = *self.features.lock().unwrap_or_else(|e| e.into_inner()) {
            return Ok(f);
        }
        let feat = control("FEAT", ftp.feat()).await.unwrap_or_default();
        let has = |name: &str| feat.iter().find(|(k, _)| k.eq_ignore_ascii_case(name));
        let mut f = Features {
            rest: has("REST").is_some_and(|(_, v)| {
                v.as_deref()
                    .is_some_and(|v| v.to_ascii_uppercase().contains("STREAM"))
            }),
            mlsd: has("MLST").is_some(),
            epsv: has("EPSV").is_some(),
            utf8: has("UTF8").is_some(),
        };
        if !f.rest {
            f.rest = control(
                "REST 0",
                ftp.custom_command("REST 0", &[Status::RequestFilePending]),
            )
            .await
            .is_ok();
        }
        *self.features.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
        Ok(f)
    }

    /// The idle connection when it still answers, else a new one.
    async fn take(&self) -> Result<Ftp> {
        let idle = self.idle.lock().await.take();
        if let Some(mut ftp) = idle
            && control("NOOP", ftp.noop()).await.is_ok()
        {
            return Ok(ftp);
        }
        self.connect().await
    }

    /// Keeps `ftp` for the next operation.
    async fn keep(&self, ftp: Ftp) {
        let mut idle = self.idle.lock().await;
        if idle.is_none() {
            *idle = Some(ftp);
        }
    }

    async fn features(&self) -> Result<Features> {
        if let Some(f) = *self.features.lock().unwrap_or_else(|e| e.into_inner()) {
            return Ok(f);
        }
        let mut ftp = self.take().await?;
        let f = self.features_of(&mut ftp).await?;
        self.keep(ftp).await;
        Ok(f)
    }

    /// The path of `file` on the server, from the login folder.
    fn remote_path(&self, file: &RemoteFile) -> Result<String> {
        if let Some(url) = &file.url {
            let parsed = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
            let same = Scheme::of(url).ok() == Some(self.scheme)
                && parsed
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&self.host))
                && parsed.port().unwrap_or(21) == self.port;
            if !same {
                bail!("{url} is not on {}", self.what());
            }
            return Ok(url_path(&parsed));
        }
        if file.path.is_empty() {
            let name = self
                .file
                .as_ref()
                .context("the root of this source is a folder")?;
            return Ok(format!("{}{name}", self.root));
        }
        Ok(format!("{}{}", self.root, file.path))
    }

    /// The file's modification time, or `None` when the server has no
    /// `MDTM`.
    async fn mdtm(ftp: &mut Ftp, path: &str) -> Option<String> {
        let r = control(
            "MDTM",
            ftp.custom_command(format!("MDTM {path}"), &[Status::File]),
        )
        .await
        .ok()?;
        version_of(String::from_utf8_lossy(&r.body).get(4..)?)
    }

    /// The file's size, or `None` when the server has no `SIZE`.
    async fn size(ftp: &mut Ftp, path: &str) -> Option<u64> {
        let r = control(
            "SIZE",
            ftp.custom_command(format!("SIZE {path}"), &[Status::File]),
        )
        .await
        .ok()?;
        number_of(&String::from_utf8_lossy(&r.body))
    }

    async fn run_list(&self, dir: &str) -> Result<Vec<RemoteFile>> {
        if let Some(name) = &self.file {
            if !dir.is_empty() {
                bail!("the root of this source is one file");
            }
            let path = format!("{}{name}", self.root);
            let mut ftp = self.take().await?;
            let size = Self::size(&mut ftp, &path).await;
            let version = Self::mdtm(&mut ftp, &path).await;
            self.keep(ftp).await;
            return Ok(vec![RemoteFile {
                size,
                version,
                ..RemoteFile::default()
            }]);
        }
        let full = format!("{}{dir}", self.root);
        let arg = full.trim_end_matches('/');
        let arg = (!arg.is_empty()).then_some(arg);
        let mut ftp = self.take().await?;
        let features = self.features_of(&mut ftp).await?;
        let what = format!("listing {}/{full}", self.what());
        let mut home = true;
        let files: Vec<RemoteFile> = if features.mlsd {
            let lines = control(&what, ftp.mlsd(arg)).await?;
            lines.iter().filter_map(|l| parse_mlsd(dir, l)).collect()
        } else {
            let lines = match arg {
                None => control(&what, ftp.list(None)).await?,
                Some(folder) => {
                    let (lines, back) = Self::list_inside(&mut ftp, folder, &what).await?;
                    home = back;
                    lines
                }
            };
            lines.iter().filter_map(|l| parse_list(dir, l)).collect()
        };
        // The other commands use paths from the login folder, so a
        // connection left in another folder is dropped.
        if home {
            self.keep(ftp).await;
        }
        Ok(files)
    }

    /// The `LIST` lines of `folder`, read with a `LIST` with no argument
    /// after a `CWD` into it, and whether the connection is back in the
    /// folder it started in. Some servers, such as Pure-FTPd, read the
    /// words of a `LIST` argument as several paths, so `LIST Odd Names`
    /// lists nothing there.
    async fn list_inside(ftp: &mut Ftp, folder: &str, what: &str) -> Result<(Vec<String>, bool)> {
        let start = control("PWD", ftp.pwd()).await.ok();
        control(what, ftp.cwd(folder)).await?;
        let lines = control(what, ftp.list(None)).await?;
        let back = match start {
            // `PWD` doubles each `"` in the folder's name.
            Some(dir) => control("CWD", ftp.cwd(dir.replace("\"\"", "\"")))
                .await
                .is_ok(),
            None => false,
        };
        Ok((lines, back))
    }

    async fn run_read_range(
        &self,
        file: &RemoteFile,
        offset: u64,
        len: u64,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        let path = self.remote_path(file)?;
        let want = usize::try_from(len).context("the range is too long for this console")?;
        let mut ftp = self.take().await?;
        if offset > 0 {
            if !self.features_of(&mut ftp).await?.rest {
                bail!("{} has no REST: it can't read ranges", self.what());
            }
            let at = usize::try_from(offset)
                .context("this console can't read an FTP file past 4 GiB")?;
            control("REST", ftp.resume_transfer(at)).await?;
        }
        progress.total.store(len, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);
        let mut stream = control(
            format!("reading {path} from {}", self.what()),
            ftp.retr_as_stream(&path),
        )
        .await?;
        let mut buf = vec![0u8; want];
        let mut have = 0;
        let mut idle = Duration::ZERO;
        while have < want {
            match tokio::time::timeout(TICK, stream.read(&mut buf[have..])).await {
                Err(_) => {
                    idle += TICK;
                    if idle >= IDLE {
                        bail!("reading {path}: no data for {} s", IDLE.as_secs());
                    }
                }
                Ok(Err(e)) => return Err(e).with_context(|| format!("reading {path}")),
                Ok(Ok(0)) => bail!("{path} ends at {} bytes", offset + have as u64),
                Ok(Ok(n)) => {
                    idle = Duration::ZERO;
                    have += n;
                    progress.done.store(have as u64, Ordering::Relaxed);
                }
            }
        }
        // At the end of the file the transfer finishes on its own and the
        // connection stays usable; anywhere else it is dropped.
        if file.size == Some(offset + len) && control("RETR", stream.finish()).await.is_ok() {
            self.keep(ftp).await;
        }
        Ok(buf)
    }

    async fn run_download(
        &self,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        let path = self.remote_path(file)?;
        let dir = dest.parent().context("the destination has no folder")?;
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("creating {}", dir.display()))?;
        let mut ftp = self.take().await?;
        let rest = self.features_of(&mut ftp).await?.rest;
        let size = Self::size(&mut ftp, &path).await.or(file.size);
        let version = Self::mdtm(&mut ftp, &path)
            .await
            .or_else(|| file.version.clone());
        let have = tokio::fs::metadata(dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let same = match (&resume.version, &version) {
            (Some(old), Some(new)) => old == new,
            _ => true,
        };
        let mut from = resume.from;
        if from > 0 && !(rest && same && have >= from && size.is_none_or(|s| from <= s)) {
            from = 0;
        }
        if usize::try_from(from).is_err() {
            from = 0;
        }
        ctl.progress
            .total
            .store(size.unwrap_or(0), Ordering::Relaxed);
        ctl.check()?;
        let mut out = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dest)
            .await
            .with_context(|| format!("opening {}", dest.display()))?;
        if size == Some(from) && from > 0 {
            out.set_len(from).await?;
            self.keep(ftp).await;
            return Ok(Downloaded {
                bytes: from,
                restarted: false,
                version,
            });
        }
        let mut stream = loop {
            if from > 0 {
                control("REST", ftp.resume_transfer(from as usize)).await?;
            }
            match control(
                format!("downloading {path} from {}", self.what()),
                ftp.retr_as_stream(&path),
            )
            .await
            {
                Ok(stream) => break stream,
                // The server refused the offset: start again from zero.
                Err(_) if from > 0 => from = 0,
                Err(e) => return Err(e),
            }
        };
        out.set_len(from).await?;
        out.seek(SeekFrom::Start(from)).await?;
        ctl.progress.done.store(from, Ordering::Relaxed);
        let mut written = from;
        let mut buf = vec![0u8; CHUNK];
        let mut idle = Duration::ZERO;
        loop {
            if let Err(e) = ctl.check() {
                out.flush().await?;
                return Err(e);
            }
            match tokio::time::timeout(TICK, stream.read(&mut buf)).await {
                Err(_) => {
                    idle += TICK;
                    if idle >= IDLE {
                        out.flush().await?;
                        bail!("downloading {path}: no data for {} s", IDLE.as_secs());
                    }
                }
                Ok(Err(e)) => {
                    out.flush().await?;
                    return Err(e).with_context(|| format!("downloading {path}"));
                }
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => {
                    idle = Duration::ZERO;
                    out.write_all(&buf[..n])
                        .await
                        .with_context(|| format!("writing {}", dest.display()))?;
                    written += n as u64;
                    ctl.progress.done.store(written, Ordering::Relaxed);
                }
            }
        }
        out.flush().await?;
        drop(out);
        control(format!("downloading {path}"), stream.finish()).await?;
        self.keep(ftp).await;
        if let Some(s) = size
            && s != written
        {
            bail!("{path} has {written} bytes, the server said {s}");
        }
        Ok(Downloaded {
            bytes: written,
            restarted: from == 0,
            version,
        })
    }
}

impl Transport for FtpTransport {
    fn support<'a>(&'a self, _file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(async move {
            let rest = self.features().await?.rest;
            Ok(Support {
                ranges: rest,
                resume: rest,
            })
        })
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

/// A command that the server refused: its reply code and text.
#[derive(Debug)]
struct Refused {
    status: Status,
    text: String,
}

/// Waits at most [`CONTROL`] for a command, as [`control`] does, and gives
/// the server's refusal back for the caller to read.
async fn answer<T>(
    what: impl Display,
    fut: impl Future<Output = Result<T, FtpError>>,
) -> Result<Result<T, Refused>> {
    match tokio::time::timeout(CONTROL, fut).await {
        Ok(Ok(v)) => Ok(Ok(v)),
        Ok(Err(FtpError::UnexpectedResponse(r))) => Ok(Err(Refused {
            status: r.status,
            text: String::from_utf8_lossy(&r.body).trim().to_owned(),
        })),
        Ok(Err(e)) => Err(anyhow!("{what}: {e}")),
        Err(_) => Err(anyhow!("{what}: no reply from the server")),
    }
}

/// The error of a `STOR` that the server refused. A server refuses a file
/// in a folder that does not exist with 550 or 553 when the transfer
/// starts, and rclone's with 450 when it ends. Each of them is
/// [`MissingFolder`], so the write makes the folders and tries once more,
/// and a second refusal is the error.
fn refused_write(what: &str, r: Refused) -> anyhow::Error {
    let missing = matches!(
        r.status,
        Status::FileUnavailable | Status::BadFilename | Status::RequestFileActionIgnored
    );
    tracing::debug!("{what}: {}", r.text);
    if missing {
        MissingFolder.into()
    } else {
        anyhow!("{what}: {}", r.text)
    }
}

/// The writes of a share, on one connection each, kept for the next
/// operation when it ends without an error. Paths are relative to the
/// root, a folder.
///
/// FTP answers 550 for a file or folder that is not there, and also for a
/// refusal such as a missing permission. A 550 that may mean "not there"
/// is checked with another command before Kiln takes it so.
impl FtpTransport {
    /// Runs `op` on a connection.
    async fn with<T>(&self, op: impl AsyncFnOnce(&mut Ftp) -> Result<T>) -> Result<T> {
        let mut ftp = self.take().await?;
        let result = op(&mut ftp).await;
        if result.is_ok() {
            self.keep(ftp).await;
        }
        result
    }

    /// The version of the file at `path`, from `MDTM`, or `None` when the
    /// server answers that there is no such file. A server without `MDTM`
    /// is an error, because every file would look absent.
    async fn version_on(ftp: &mut Ftp, path: &str) -> Result<Option<String>> {
        let what = format!("MDTM {path}");
        match answer(&what, ftp.custom_command(&what, &[Status::File])).await? {
            Ok(r) => {
                let body = String::from_utf8_lossy(&r.body);
                let version = body.get(4..).and_then(version_of);
                version
                    .map(Some)
                    .with_context(|| format!("{what}: the reply has no time: {}", body.trim()))
            }
            Err(r) if r.status == Status::FileUnavailable => Ok(None),
            // rclone's server answers 450 for a file that is not there.
            // RFC 959 gives 450 for a file that is busy, so the folder's
            // listing tells which.
            Err(r) if r.status == Status::RequestFileActionIgnored => {
                if Self::listed(ftp, path).await? {
                    bail!("{what}: {}", r.text);
                }
                Ok(None)
            }
            Err(r) => bail!("{what}: {}", r.text),
        }
    }

    /// Whether the folder of `path` lists a file with `path`'s name. A
    /// folder that is not there lists nothing.
    async fn listed(ftp: &mut Ftp, path: &str) -> Result<bool> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let what = format!("listing {dir}/");
        let lines = if dir.is_empty() {
            control(&what, ftp.list(None)).await?
        } else {
            if !Self::is_folder(ftp, dir).await? {
                return Ok(false);
            }
            let (lines, back) = Self::list_inside(ftp, dir, &what).await?;
            ensure!(back, "{what}: the connection did not go back to its folder");
            lines
        };
        Ok(lines
            .iter()
            .filter_map(|l| parse_list("", l))
            .any(|f| f.path == name))
    }

    /// Whether `path` is a folder: a `CWD` into it, and back to the folder
    /// the connection was in. A connection that cannot go back is an error,
    /// so it is not kept.
    async fn is_folder(ftp: &mut Ftp, path: &str) -> Result<bool> {
        let start = control("PWD", ftp.pwd()).await?;
        if answer("CWD", ftp.cwd(path)).await?.is_err() {
            return Ok(false);
        }
        // `PWD` doubles each `"` in the folder's name.
        control("CWD", ftp.cwd(start.replace("\"\"", "\""))).await?;
        Ok(true)
    }

    async fn rename_on(ftp: &mut Ftp, from: &str, to: &str) -> Result<Result<(), Refused>> {
        answer(format!("renaming {from} to {to}"), ftp.rename(from, to)).await
    }
}

impl FileOps for FtpTransport {
    async fn stat(&self, path: &str) -> Result<Option<Stat>> {
        let path = format!("{}{path}", self.root);
        self.with(async |ftp| {
            let Some(version) = Self::version_on(ftp, &path).await? else {
                return Ok(None);
            };
            let size = Self::size(ftp, &path).await;
            let time = seconds_of(&version);
            Ok(Some(Stat {
                version,
                size,
                time,
            }))
        })
        .await
    }

    /// `MDTM` alone, without the `SIZE` of [`FtpTransport::stat`].
    async fn version(&self, path: &str) -> Result<Option<String>> {
        let path = format!("{}{path}", self.root);
        self.with(async |ftp| Self::version_on(ftp, &path).await)
            .await
    }

    async fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let path = format!("{}{path}", self.root);
        let what = format!("writing {path} to {}", self.what());
        self.with(async |ftp| {
            let mut stream = match answer(&what, ftp.put_with_stream(&path)).await? {
                Ok(stream) => stream,
                Err(r) => return Err(refused_write(&what, r)),
            };
            for chunk in data.chunks(CHUNK) {
                tokio::time::timeout(IDLE, stream.write_all(chunk))
                    .await
                    .map_err(|_| anyhow!("{what}: no progress for {} s", IDLE.as_secs()))?
                    .with_context(|| what.clone())?;
            }
            match answer(&what, stream.finish()).await? {
                Ok(()) => Ok(()),
                Err(r) => Err(refused_write(&what, r)),
            }
        })
        .await
    }

    async fn make_folder(&self, path: &str) -> Result<()> {
        let path = format!("{}{path}", self.root);
        self.with(async |ftp| {
            match answer("MKD", ftp.mkdir(&path)).await? {
                Ok(()) => Ok(()),
                // The folder may be there already.
                Err(_) if Self::is_folder(ftp, &path).await? => Ok(()),
                Err(r) => bail!("making the folder {path}: {}", r.text),
            }
        })
        .await
    }

    /// `RNTO` replaces a file on most servers, so a rename that must not
    /// replace one looks for it first. A server that refuses to rename
    /// over a file, as ProFTPD does without `AllowOverwrite`, gets the file
    /// deleted first. For a moment there is then no file at `to`.
    async fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        let (from, to) = (format!("{}{from}", self.root), format!("{}{to}", self.root));
        self.with(async |ftp| {
            if !replace && Self::version_on(ftp, &to).await?.is_some() {
                return Err(Changed.into());
            }
            let refused = match Self::rename_on(ftp, &from, &to).await? {
                Ok(()) => return Ok(()),
                Err(r) => r,
            };
            if Self::version_on(ftp, &to).await?.is_none() {
                bail!("renaming {from} to {to}: {}", refused.text);
            }
            if !replace {
                return Err(Changed.into());
            }
            control(format!("deleting {to}"), ftp.rm(&to)).await?;
            match Self::rename_on(ftp, &from, &to).await? {
                Ok(()) => Ok(()),
                Err(r) => bail!("renaming {from} to {to}: {}", r.text),
            }
        })
        .await
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let path = format!("{}{path}", self.root);
        self.with(async |ftp| match answer("DELE", ftp.rm(&path)).await? {
            Ok(()) => Ok(()),
            Err(_) if Self::version_on(ftp, &path).await?.is_none() => Ok(()),
            Err(r) => bail!("deleting {path}: {}", r.text),
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use rustls::pki_types::PrivateKeyDer;
    use rustls::pki_types::pem::PemObject;
    use suppaftp::tokio_rustls::TlsAcceptor;
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::finder::model::credentials::Credentials;
    use crate::finder::model::paths::Paths;
    use crate::finder::transport::Stopped;

    use crate::finder::transport::tls::tests::{CERT, FINGERPRINT, KEY};

    trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
    impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

    /// What the test server has and does.
    #[derive(Clone)]
    struct Options {
        mlsd: bool,
        rest: bool,
        epsv: bool,
        windows: bool,
        /// Splits a `LIST` argument on spaces and lists each word as a
        /// folder, as Pure-FTPd does.
        split_list: bool,
        /// The password every user needs; any password works without it.
        password: Option<&'static str>,
        tls: Option<TlsAcceptor>,
    }

    impl Default for Options {
        fn default() -> Options {
            Options {
                mlsd: true,
                rest: true,
                epsv: true,
                windows: false,
                split_list: false,
                password: None,
                tls: None,
            }
        }
    }

    /// A scripted FTP server on 127.0.0.1 over files in memory, keyed by
    /// their path from the login folder, with their `MDTM` time.
    struct Server {
        opts: Options,
        files: Mutex<BTreeMap<String, (Vec<u8>, String)>>,
        connections: AtomicUsize,
        users: Mutex<Vec<String>>,
        /// The offsets of the `REST` commands, in order.
        rests: Mutex<Vec<u64>>,
    }

    impl Server {
        async fn start(opts: Options, files: &[(&str, Vec<u8>)]) -> (Arc<Server>, u16) {
            let files = files
                .iter()
                .map(|(p, d)| ((*p).to_owned(), (d.clone(), "20261118103000".to_owned())))
                .collect();
            let server = Arc::new(Server {
                opts,
                files: Mutex::new(files),
                connections: AtomicUsize::new(0),
                users: Mutex::new(Vec::new()),
                rests: Mutex::new(Vec::new()),
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let s = server.clone();
            tokio::spawn(async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    s.connections.fetch_add(1, Ordering::Relaxed);
                    let s = s.clone();
                    tokio::spawn(async move {
                        let _ = s.session(tcp).await;
                    });
                }
            });
            (server, port)
        }

        fn touch(&self, path: &str, data: Vec<u8>, mtime: &str) {
            self.files
                .lock()
                .unwrap()
                .insert(path.to_owned(), (data, mtime.to_owned()));
        }

        /// The files and folders right inside `dir` ("" for the root).
        fn children(&self, dir: &str) -> Option<Vec<(String, Option<usize>, String)>> {
            let files = self.files.lock().unwrap();
            let prefix = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            let mut out: Vec<(String, Option<usize>, String)> = Vec::new();
            for (path, (data, mtime)) in files.iter() {
                let Some(rest) = path.strip_prefix(&prefix) else {
                    continue;
                };
                match rest.split_once('/') {
                    None => out.push((rest.to_owned(), Some(data.len()), mtime.clone())),
                    Some((sub, _)) => {
                        if !out.iter().any(|(n, s, _)| n == sub && s.is_none()) {
                            out.push((sub.to_owned(), None, mtime.clone()));
                        }
                    }
                }
            }
            (dir.is_empty() || !out.is_empty()).then_some(out)
        }

        fn file(&self, path: &str) -> Option<(Vec<u8>, String)> {
            self.files.lock().unwrap().get(path).cloned()
        }

        async fn session(&self, tcp: TcpStream) -> std::io::Result<()> {
            let mut ctl: BufReader<Box<dyn Io>> = BufReader::new(Box::new(tcp));
            let mut passive: Option<TcpListener> = None;
            let mut rest = 0u64;
            let mut user = String::new();
            let mut logged_in = false;
            let mut private = false;
            // The working folder from the login folder: empty, or a path
            // without a `/` at either end.
            let mut cwd = String::new();
            send(&mut ctl, "220 test server").await?;
            loop {
                let mut line = String::new();
                if ctl.read_line(&mut line).await? == 0 {
                    return Ok(());
                }
                let line = line.trim_end();
                let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
                let cmd = cmd.to_ascii_uppercase();
                let path = resolve(&cwd, arg);
                if !logged_in
                    && !matches!(
                        cmd.as_str(),
                        "USER" | "PASS" | "AUTH" | "PBSZ" | "PROT" | "FEAT"
                    )
                {
                    send(&mut ctl, "530 Please login with USER and PASS.").await?;
                    continue;
                }
                match cmd.as_str() {
                    "AUTH" => {
                        let Some(tls) = self.opts.tls.clone() else {
                            send(&mut ctl, "502 no TLS").await?;
                            continue;
                        };
                        send(&mut ctl, "234 AUTH TLS ok").await?;
                        let inner = ctl.into_inner();
                        let secure = tls.accept(inner).await?;
                        ctl = BufReader::new(Box::new(secure));
                    }
                    "PBSZ" => send(&mut ctl, "200 PBSZ=0").await?,
                    "PROT" => {
                        private = arg.eq_ignore_ascii_case("P");
                        send(&mut ctl, "200 PROT ok").await?;
                    }
                    "USER" => {
                        user = arg.to_owned();
                        send(&mut ctl, "331 Password please").await?;
                    }
                    "PASS" => {
                        if self.opts.password.is_none_or(|p| p == arg) {
                            logged_in = true;
                            self.users.lock().unwrap().push(user.clone());
                            send(&mut ctl, "230 Logged in").await?;
                        } else {
                            send(&mut ctl, "530 Login incorrect.").await?;
                        }
                    }
                    "FEAT" => {
                        let mut text = String::from("211-Features:\r\n MDTM\r\n SIZE\r\n UTF8\r\n");
                        if self.opts.epsv {
                            text.push_str(" EPSV\r\n");
                        }
                        if self.opts.rest {
                            text.push_str(" REST STREAM\r\n");
                        }
                        if self.opts.mlsd {
                            text.push_str(" MLST type*;size*;modify*;\r\n");
                        }
                        if self.opts.tls.is_some() {
                            text.push_str(" AUTH TLS\r\n PBSZ\r\n PROT\r\n");
                        }
                        text.push_str("211 End");
                        send(&mut ctl, &text).await?;
                    }
                    "OPTS" | "TYPE" | "NOOP" => send(&mut ctl, "200 ok").await?,
                    "PWD" => {
                        let quoted = cwd.replace('"', "\"\"");
                        send(&mut ctl, &format!("257 \"/{quoted}\" is the folder")).await?;
                    }
                    "CWD" => {
                        if self.file(&path).is_none() && self.children(&path).is_some() {
                            cwd = path;
                            send(&mut ctl, "250 ok").await?;
                        } else {
                            send(&mut ctl, "550 No such folder").await?;
                        }
                    }
                    "EPSV" if self.opts.epsv => {
                        let l = TcpListener::bind("127.0.0.1:0").await?;
                        let port = l.local_addr()?.port();
                        passive = Some(l);
                        send(
                            &mut ctl,
                            &format!("229 Entering Extended Passive Mode (|||{port}|)"),
                        )
                        .await?;
                    }
                    "PASV" => {
                        let l = TcpListener::bind("127.0.0.1:0").await?;
                        let port = l.local_addr()?.port();
                        passive = Some(l);
                        // An address the client must ignore, as a NAS behind
                        // a router sends.
                        let reply = format!(
                            "227 Entering Passive Mode (10,9,8,7,{},{})",
                            port / 256,
                            port % 256
                        );
                        send(&mut ctl, &reply).await?;
                    }
                    "REST" if self.opts.rest => {
                        rest = arg.parse().unwrap_or(0);
                        self.rests.lock().unwrap().push(rest);
                        send(&mut ctl, &format!("350 Restarting at {rest}")).await?;
                    }
                    "SIZE" => match self.file(&path) {
                        Some((data, _)) => send(&mut ctl, &format!("213 {}", data.len())).await?,
                        None => send(&mut ctl, "550 No such file").await?,
                    },
                    "MDTM" => match self.file(&path) {
                        Some((_, mtime)) => send(&mut ctl, &format!("213 {mtime}")).await?,
                        None => send(&mut ctl, "550 No such file").await?,
                    },
                    "MLSD" | "LIST" => {
                        if cmd == "MLSD" && !self.opts.mlsd {
                            send(&mut ctl, "500 Unknown command").await?;
                            continue;
                        }
                        let children = if cmd == "LIST" && self.opts.split_list {
                            // Words that are not folders list nothing.
                            Some(
                                arg.split(' ')
                                    .filter_map(|w| self.children(&resolve(&cwd, w)))
                                    .flatten()
                                    .collect(),
                            )
                        } else {
                            self.children(&path)
                        };
                        let Some(children) = children else {
                            send(&mut ctl, "550 No such folder").await?;
                            continue;
                        };
                        let mut text = String::new();
                        if cmd == "MLSD" {
                            text.push_str("type=cdir;modify=20260101000000; .\r\n");
                            text.push_str("type=pdir;modify=20260101000000; ..\r\n");
                        } else if !self.opts.windows {
                            text.push_str("total 3\r\n");
                        }
                        for (name, size, mtime) in children {
                            let line = match (cmd.as_str(), size, self.opts.windows) {
                                ("MLSD", Some(n), _) => {
                                    format!("type=file;size={n};modify={mtime}.250; {name}")
                                }
                                ("MLSD", None, _) => format!("type=dir;modify={mtime}; {name}"),
                                (_, Some(n), false) => {
                                    format!(
                                        "-rw-r--r--    1 ftp      ftp      {n:>8} Nov 18 10:30 {name}"
                                    )
                                }
                                (_, None, false) => {
                                    format!(
                                        "drwxr-xr-x    2 ftp      ftp          4096 Nov 18 10:30 {name}"
                                    )
                                }
                                (_, Some(n), true) => format!("11-18-26  10:30AM {n:>20} {name}"),
                                (_, None, true) => {
                                    format!("11-18-26  10:30AM       <DIR>          {name}")
                                }
                            };
                            text.push_str(&line);
                            text.push_str("\r\n");
                        }
                        self.transfer(&mut ctl, passive.take(), private, text.as_bytes())
                            .await?;
                    }
                    "RETR" => {
                        let Some((data, _)) = self.file(&path) else {
                            send(&mut ctl, "550 No such file").await?;
                            continue;
                        };
                        let from = usize::try_from(rest).unwrap().min(data.len());
                        rest = 0;
                        self.transfer(&mut ctl, passive.take(), private, &data[from..])
                            .await?;
                    }
                    "ABOR" => send(&mut ctl, "226 Aborted").await?,
                    "QUIT" => {
                        send(&mut ctl, "221 Bye").await?;
                        return Ok(());
                    }
                    _ => send(&mut ctl, "502 Command not implemented").await?,
                }
            }
        }

        /// Sends `data` on the passive data connection.
        async fn transfer(
            &self,
            ctl: &mut BufReader<Box<dyn Io>>,
            passive: Option<TcpListener>,
            private: bool,
            data: &[u8],
        ) -> std::io::Result<()> {
            let Some(listener) = passive else {
                return send(ctl, "425 Use PASV or EPSV first").await;
            };
            send(ctl, "150 Opening data connection").await?;
            let (tcp, _) = listener.accept().await?;
            let mut conn: Box<dyn Io> = Box::new(tcp);
            if private && let Some(tls) = &self.opts.tls {
                conn = Box::new(tls.accept(conn).await?);
            }
            if conn.write_all(data).await.is_ok() {
                let _ = conn.shutdown().await;
                drop(conn);
                send(ctl, "226 Transfer complete").await
            } else {
                send(ctl, "426 Connection closed").await
            }
        }
    }

    /// The path of a command's argument from the login folder, without a
    /// `/` at either end: an argument starting with `/` is from the login
    /// folder, any other from `cwd`.
    fn resolve(cwd: &str, arg: &str) -> String {
        let path = arg.trim_matches('/');
        if arg.starts_with('/') || cwd.is_empty() {
            path.to_owned()
        } else if path.is_empty() {
            cwd.to_owned()
        } else {
            format!("{cwd}/{path}")
        }
    }

    async fn send(ctl: &mut BufReader<Box<dyn Io>>, text: &str) -> std::io::Result<()> {
        let w = ctl.get_mut();
        w.write_all(text.as_bytes()).await?;
        w.write_all(b"\r\n").await?;
        w.flush().await
    }

    fn acceptor() -> TlsAcceptor {
        let cert = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    /// A game, a folder with another and a folder below that.
    fn tree() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("roms/Game A (World).zip", data(200_000)),
            ("roms/sub/Game B (Europe).zip", data(10)),
            ("roms/sub/deeper/Game C (Japan).zip", data(3)),
        ]
    }

    struct Fixture {
        dir: std::path::PathBuf,
        ctx: Context,
    }

    impl Fixture {
        fn new(name: &str, credentials: &str) -> Fixture {
            let dir = std::env::temp_dir().join(format!("kiln-ftp-{name}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            let ctx = Context {
                paths: Paths::new(&dir),
                http: reqwest::Client::new(),
                session: None,
                credentials: Arc::new(Credentials::parse(credentials).unwrap()),
            };
            Fixture { dir, ctx }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    fn names(files: &[RemoteFile]) -> Vec<(&str, bool, Option<u64>)> {
        files
            .iter()
            .map(|f| (f.path.as_str(), f.dir, f.size))
            .collect()
    }

    async fn download(
        t: &dyn Transport,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
    ) -> Result<Downloaded> {
        let progress = Progress::default();
        let stop = AtomicBool::new(false);
        t.download(
            file,
            dest,
            resume,
            Control {
                progress: &progress,
                stop: &stop,
            },
        )
        .await
    }

    async fn check_listing(opts: Options, name: &str, versions: bool) {
        let (server, port) = Server::start(opts, &tree()).await;
        let fx = Fixture::new(name, "");
        let t = open(&format!("ftp://127.0.0.1:{port}/roms/"), &fx.ctx).unwrap();
        let root = t.list("").await.unwrap();
        assert_eq!(
            names(&root),
            [
                ("Game A (World).zip", false, Some(200_000)),
                ("sub", true, None)
            ]
        );
        let version = versions.then(|| "20261118103000".to_owned());
        assert_eq!(root[0].version, version);
        let sub = t.list("sub/").await.unwrap();
        assert_eq!(
            names(&sub),
            [
                ("sub/Game B (Europe).zip", false, Some(10)),
                ("sub/deeper", true, None)
            ]
        );
        let deeper = t.list("sub/deeper/").await.unwrap();
        assert_eq!(
            names(&deeper),
            [("sub/deeper/Game C (Japan).zip", false, Some(3))]
        );
        assert!(t.list("missing/").await.is_err());
        // One login for every listing that succeeded.
        assert_eq!(
            server.users.lock().unwrap().first().map(String::as_str),
            Some("anonymous")
        );
        assert!(server.connections.load(Ordering::Relaxed) <= 2);
    }

    #[tokio::test]
    async fn lists_with_mlsd() {
        check_listing(Options::default(), "mlsd", true).await;
    }

    #[tokio::test]
    async fn lists_with_unix_list_and_pasv() {
        let opts = Options {
            mlsd: false,
            epsv: false,
            ..Options::default()
        };
        check_listing(opts, "unix", false).await;
    }

    #[tokio::test]
    async fn lists_with_windows_list() {
        let opts = Options {
            mlsd: false,
            windows: true,
            ..Options::default()
        };
        check_listing(opts, "windows", false).await;
    }

    /// A server that reads the words of a `LIST` argument as several
    /// folders still lists folders with spaces in their names, and the
    /// connection goes back to the login folder after each listing.
    #[tokio::test]
    async fn lists_folders_with_spaces_without_mlsd() {
        let opts = Options {
            mlsd: false,
            split_list: true,
            ..Options::default()
        };
        let files = [
            ("My Roms/Game A (World).zip", data(5)),
            ("My Roms/Odd Names/100% done.gb", data(7)),
        ];
        let (server, port) = Server::start(opts, &files).await;
        let fx = Fixture::new("spaces", "");
        let t = open(&format!("ftp://127.0.0.1:{port}/My%20Roms/"), &fx.ctx).unwrap();
        assert_eq!(
            names(&t.list("").await.unwrap()),
            [
                ("Game A (World).zip", false, Some(5)),
                ("Odd Names", true, None)
            ]
        );
        let odd = t.list("Odd Names/").await.unwrap();
        assert_eq!(names(&odd), [("Odd Names/100% done.gb", false, Some(7))]);
        let dest = fx.dir.join("done.gb");
        download(t.as_ref(), &odd[0], &dest, Resume::default())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data(7));
        assert_eq!(server.connections.load(Ordering::Relaxed), 1);
        assert!(t.list("missing/").await.is_err());
    }

    #[test]
    fn reads_listing_lines() {
        let f = parse_mlsd(
            "d/",
            "type=OS.unix=slink:/x;size=5;modify=20250101000000; a;b c",
        )
        .unwrap();
        assert_eq!(
            (f.path.as_str(), f.dir, f.size),
            ("d/a;b c", false, Some(5))
        );
        assert_eq!(f.version.as_deref(), Some("20250101000000"));
        assert!(parse_mlsd("", "type=cdir; .").is_none());
        assert!(parse_mlsd("", " ..").is_none());
        assert!(parse_list("", "total 12").is_none());
        let link = parse_list("", "lrwxrwxrwx 1 ftp ftp 9 Nov 18 2025 latest -> v2/a.zip").unwrap();
        assert_eq!(
            (link.path.as_str(), link.dir, link.size),
            ("latest", false, None)
        );
        assert_eq!(version_of("213 2026111810300").as_deref(), None);
        assert_eq!(
            version_of("20261118103000.123").as_deref(),
            Some("20261118103000")
        );
        assert_eq!(number_of("213 4294967296"), Some(4_294_967_296));
        assert_eq!(seconds_of("20261203160718"), Some(1_796_314_038));
        assert_eq!(seconds_of("2026"), None);
    }

    #[tokio::test]
    async fn reads_ranges_with_rest() {
        let (server, port) = Server::start(Options::default(), &tree()).await;
        let fx = Fixture::new("range", "");
        let t = open(&format!("ftp://127.0.0.1:{port}/roms/"), &fx.ctx).unwrap();
        let files = t.list("").await.unwrap();
        let game = &files[0];
        let support = t.support(game).await.unwrap();
        assert!(support.ranges && support.resume);
        let progress = Progress::default();
        let mid = t.read_range(game, 1000, 5000, &progress).await.unwrap();
        assert_eq!(mid, data(200_000)[1000..6000]);
        assert_eq!(progress.done.load(Ordering::Relaxed), 5000);
        // The end of the file, as a zip's central directory is read.
        let end = t.read_range(game, 199_990, 10, &progress).await.unwrap();
        assert_eq!(end, data(200_000)[199_990..]);
        let start = t.read_range(game, 0, 4, &progress).await.unwrap();
        assert_eq!(start, data(4));
        assert!(t.read_range(game, 199_995, 10, &progress).await.is_err());
        assert_eq!(*server.rests.lock().unwrap(), [1000, 199_990, 199_995]);
    }

    #[tokio::test]
    async fn without_rest_reads_no_ranges() {
        let opts = Options {
            rest: false,
            ..Options::default()
        };
        let (_server, port) = Server::start(opts, &tree()).await;
        let fx = Fixture::new("norest", "");
        let t = open(&format!("ftp://127.0.0.1:{port}/roms/"), &fx.ctx).unwrap();
        let game = RemoteFile::at("Game A (World).zip");
        assert_eq!(t.support(&game).await.unwrap(), Support::default());
        let progress = Progress::default();
        let err = t.read_range(&game, 10, 10, &progress).await.unwrap_err();
        assert!(format!("{err}").contains("REST"), "{err}");
        // A part file starts again from zero.
        let dest = fx.dir.join(".kiln-1.part");
        std::fs::write(&dest, b"XXXX").unwrap();
        let resume = Resume {
            from: 4,
            version: Some("20261118103000".into()),
        };
        let done = download(t.as_ref(), &game, &dest, resume).await.unwrap();
        assert!(done.restarted);
        assert_eq!(std::fs::read(&dest).unwrap(), data(200_000));
    }

    #[tokio::test]
    async fn downloads_and_resumes() {
        let (server, port) = Server::start(Options::default(), &tree()).await;
        let fx = Fixture::new("resume", "");
        let t = open(&format!("ftp://127.0.0.1:{port}/roms/"), &fx.ctx).unwrap();
        let game = RemoteFile::at("sub/Game B (Europe).zip");
        let dest = fx.dir.join("Roms/X/.kiln-2.part");
        let done = download(t.as_ref(), &game, &dest, Resume::default())
            .await
            .unwrap();
        assert!(done.restarted);
        assert_eq!(done.bytes, 10);
        assert_eq!(done.version.as_deref(), Some("20261118103000"));
        assert_eq!(std::fs::read(&dest).unwrap(), data(10));
        // Marked bytes show that the first four were kept.
        std::fs::write(&dest, b"XXXX").unwrap();
        let resume = Resume {
            from: 4,
            version: done.version.clone(),
        };
        let again = download(t.as_ref(), &game, &dest, resume).await.unwrap();
        assert!(!again.restarted);
        let mut want = b"XXXX".to_vec();
        want.extend_from_slice(&data(10)[4..]);
        assert_eq!(std::fs::read(&dest).unwrap(), want);
        assert_eq!(*server.rests.lock().unwrap(), [4]);
    }

    #[tokio::test]
    async fn starts_again_when_the_file_changed() {
        let (server, port) = Server::start(Options::default(), &tree()).await;
        let fx = Fixture::new("changed", "");
        let t = open(&format!("ftp://127.0.0.1:{port}/roms/"), &fx.ctx).unwrap();
        let game = RemoteFile::at("sub/Game B (Europe).zip");
        let dest = fx.dir.join(".kiln-3.part");
        std::fs::write(&dest, b"XXXXXXXXXXXXXXXX").unwrap();
        server.touch("roms/sub/Game B (Europe).zip", data(12), "20261119080000");
        let resume = Resume {
            from: 4,
            version: Some("20261118103000".into()),
        };
        let done = download(t.as_ref(), &game, &dest, resume).await.unwrap();
        assert!(done.restarted);
        assert_eq!(done.version.as_deref(), Some("20261119080000"));
        assert_eq!(std::fs::read(&dest).unwrap(), data(12));
        assert!(server.rests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stops_when_asked() {
        let (_server, port) = Server::start(Options::default(), &tree()).await;
        let fx = Fixture::new("stop", "");
        let t = open(&format!("ftp://127.0.0.1:{port}/roms/"), &fx.ctx).unwrap();
        let progress = Progress::default();
        let stop = AtomicBool::new(true);
        let ctl = Control {
            progress: &progress,
            stop: &stop,
        };
        let game = RemoteFile::at("Game A (World).zip");
        let err = t
            .download(&game, &fx.dir.join(".kiln-4.part"), Resume::default(), ctl)
            .await
            .unwrap_err();
        assert!(err.is::<Stopped>(), "{err}");
    }

    #[tokio::test]
    async fn a_file_root_and_index_urls() {
        let (_server, port) = Server::start(Options::default(), &tree()).await;
        let fx = Fixture::new("fileroot", "");
        let base = format!("ftp://127.0.0.1:{port}");
        let t = open(&format!("{base}/roms/sub/Game%20B%20(Europe).zip"), &fx.ctx).unwrap();
        let root = t.list("").await.unwrap();
        assert_eq!(names(&root), [("", false, Some(10))]);
        assert_eq!(root[0].version.as_deref(), Some("20261118103000"));
        assert!(t.list("sub/").await.is_err());
        let dest = fx.dir.join(".kiln-5.part");
        let done = download(t.as_ref(), &root[0], &dest, Resume::default())
            .await
            .unwrap();
        assert_eq!(done.bytes, 10);
        // An index row names its own URL on the same server.
        let row = RemoteFile {
            url: Some(format!("{base}/roms/sub/deeper/Game%20C%20(Japan).zip")),
            ..RemoteFile::at("Game C (Japan).zip")
        };
        let progress = Progress::default();
        assert_eq!(t.read_range(&row, 0, 3, &progress).await.unwrap(), data(3));
        let elsewhere = RemoteFile {
            url: Some("ftp://other.invalid/a.zip".into()),
            ..RemoteFile::at("a.zip")
        };
        assert!(t.read_range(&elsewhere, 0, 1, &progress).await.is_err());
        // A folder root has no file at "".
        let dir = open(&format!("{base}/roms/"), &fx.ctx).unwrap();
        assert!(
            dir.read_range(&RemoteFile::default(), 0, 1, &progress)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn logs_in_with_the_credentials() {
        let opts = Options {
            password: Some("right"),
            ..Options::default()
        };
        let (server, port) = Server::start(opts, &tree()).await;
        let wrong = Fixture::new("auth-wrong", "");
        let url = format!("ftp://games:wrong@127.0.0.1:{port}/roms/");
        let err = open(&url, &wrong.ctx).unwrap().list("").await.unwrap_err();
        let text = format!("{err}");
        assert!(
            text.contains("logging in") && text.contains("530"),
            "{text}"
        );
        let table =
            format!("[\"ftp://127.0.0.1:{port}\"]\nuser = \"games\"\npassword = \"right\"\n");
        let right = Fixture::new("auth-right", &table);
        let url = format!("ftp://127.0.0.1:{port}/roms/");
        assert_eq!(
            open(&url, &right.ctx)
                .unwrap()
                .list("")
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(*server.users.lock().unwrap(), ["games"]);
    }

    async fn ftps_lists(port: u16, table: &str, name: &str) -> Result<Vec<RemoteFile>> {
        let fx = Fixture::new(name, table);
        let t = open(&format!("ftps://127.0.0.1:{port}/roms/"), &fx.ctx)?;
        let files = t.list("sub/").await?;
        let progress = Progress::default();
        let bytes = t.read_range(&files[0], 2, 5, &progress).await?;
        assert_eq!(bytes, data(10)[2..7]);
        Ok(files)
    }

    #[tokio::test]
    async fn ftps_checks_the_certificate() {
        let opts = Options {
            tls: Some(acceptor()),
            ..Options::default()
        };
        let (_server, port) = Server::start(opts, &tree()).await;
        let host = format!("[\"ftps://127.0.0.1:{port}\"]\n");
        let pinned = format!("{host}fingerprint = \"{FINGERPRINT}\"\n");
        assert_eq!(ftps_lists(port, &pinned, "tls-pin").await.unwrap().len(), 2);
        let insecure = format!("{host}insecure = true\n");
        assert_eq!(
            ftps_lists(port, &insecure, "tls-insecure")
                .await
                .unwrap()
                .len(),
            2
        );
        let other = format!("{host}fingerprint = \"sha256:{}\"\n", "00".repeat(32));
        let err = ftps_lists(port, &other, "tls-other").await.unwrap_err();
        assert!(format!("{err}").contains("TLS"), "{err}");
        // Not in the CA store.
        assert!(ftps_lists(port, "", "tls-store").await.is_err());
    }
}
