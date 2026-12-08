//! SFTP over SSH (`sftp://`), with russh and russh-sftp.
//!
//! The URL names the server and the root, an absolute path on it. A path
//! that starts with `/~/` is relative to the user's home. The port is the
//! URL's, else 22. The login comes from the URL and `credentials.toml`, as
//! `finder::credentials` reads them. Kiln tries the private key file of
//! `key` first, then the password. The key is in OpenSSH format, with no
//! passphrase.
//!
//! A `fingerprint` in the login pins the server's host key. It is
//! `SHA256:<base64>`, as `ssh-keygen -l` prints it. Without one, Kiln
//! accepts the key the first time it connects and saves it in
//! `App/Kiln/known_hosts`, in OpenSSH's format. Another key for the same
//! host and port later is an error, whatever its algorithm.
//!
//! One SSH connection serves every operation of a transport. It is made
//! when the first operation needs it, and again when the server or the
//! idle timeout has closed it.
//!
//! A root that is a file lists as one entry with an empty path, and that
//! path names the root itself. A file with its own URL, such as an index
//! row, is read from that URL, which must name the same server.
//!
//! The version of a file is its size and modification time. A download
//! continues from the bytes already in the destination, unless the file
//! has another version now or is shorter than those bytes.
//!
//! The writes of a share use SFTP's own rename, which OpenSSH's server
//! refuses over a file that exists, and `posix-rename@openssh.com` to
//! replace one. russh-sftp's session has no call for that extension, so
//! it goes through a session of its own on a second channel of the
//! connection, opened at the first rename that replaces a file. A server
//! without the extension gets the file deleted before the rename, and for
//! a moment there is no file.

use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use percent_encoding::percent_decode_str;
use russh::client;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::Metadata;
use russh_sftp::client::{RawSftpSession, SftpSession};
use russh_sftp::protocol::{Packet, StatusCode};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use url::Url;

use super::share::{Changed, FileOps, MissingFolder, Share, Stat};
use super::{BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport};
use crate::finder::model::credentials::Login;
use crate::finder::transport::Progress;

/// The longest wait for the TCP connection, the key exchange and the login.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// An idle connection closes after this long, and frees its buffers.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// The SSH channel's window. russh's default is 2 MiB, and the Miyoo
/// has too little RAM to keep that much in flight.
const WINDOW: u32 = 1024 * 1024;
/// The largest SFTP packet, and how many reads are in flight at a time.
/// At most 512 KiB of a file waits in memory.
const SFTP_PACKET: u32 = 64 * 1024;
const SFTP_READS: usize = 8;
/// The bytes copied to the destination at a time.
const CHUNK: usize = 64 * 1024;

/// The server and root of an `sftp://` URL.
pub struct SftpTransport {
    host: String,
    port: u16,
    /// The root's path on the server, decoded.
    root: String,
    login: Login,
    app_dir: PathBuf,
    known_hosts: PathBuf,
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
}

/// The OpenSSH extension that renames over a file, as POSIX `rename`.
const POSIX_RENAME: &str = "posix-rename@openssh.com";

/// An open connection. The handle keeps the SSH session alive.
struct Conn {
    handle: client::Handle<HostCheck>,
    sftp: SftpSession,
    /// The session of the renames that replace a file.
    raw: tokio::sync::OnceCell<Raw>,
}

/// An SFTP session that sends extended requests, and whether the server
/// has `posix-rename@openssh.com`.
struct Raw {
    session: RawSftpSession,
    posix_rename: bool,
}

impl Conn {
    /// The session for extended requests, started on a second channel the
    /// first time.
    async fn raw(&self) -> Result<&Raw> {
        self.raw
            .get_or_try_init(|| async {
                let channel = self.handle.channel_open_session().await?;
                channel
                    .request_subsystem(true, "sftp")
                    .await
                    .context("starting SFTP")?;
                let session = RawSftpSession::new(channel.into_stream());
                session.set_timeout(30);
                let version = session.init().await.context("starting SFTP")?;
                let posix_rename = version
                    .extensions
                    .get(POSIX_RENAME)
                    .is_some_and(|v| v == "1");
                Ok(Raw {
                    session,
                    posix_rename,
                })
            })
            .await
    }
}

/// Opens the transport on `url`, its root. It connects at its first
/// operation.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    Ok(Box::new(SftpTransport::new(url, ctx)?))
}

/// Opens a share on the folder `url`.
pub fn open_share(url: &str, ctx: &Context) -> Result<Box<dyn Share>> {
    Ok(Box::new(SftpTransport::new(url, ctx)?))
}

impl SftpTransport {
    fn new(url: &str, ctx: &Context) -> Result<SftpTransport> {
        let parsed = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
        if parsed.scheme() != "sftp" {
            bail!("{url:?} is not an sftp:// URL");
        }
        let host = parsed
            .host_str()
            .with_context(|| format!("{url} names no host"))?
            .to_ascii_lowercase();
        Ok(SftpTransport {
            host,
            port: parsed.port().unwrap_or(22),
            root: server_path(&parsed)?,
            login: ctx.credentials.login(url)?,
            app_dir: ctx.paths.app_dir.clone(),
            known_hosts: ctx.paths.known_hosts.clone(),
            conn: tokio::sync::Mutex::new(None),
        })
    }
}

/// The decoded path of `url` on the server. A path that starts with
/// `/~/` becomes a path relative to the home folder.
fn server_path(url: &Url) -> Result<String> {
    let path = percent_decode_str(url.path())
        .decode_utf8()
        .with_context(|| format!("the path of {url} is not UTF-8"))?;
    Ok(match path.strip_prefix("/~/") {
        Some(rel) => rel.to_owned(),
        None if path == "/~" => String::new(),
        None if path.is_empty() => "/".to_owned(),
        None => path.into_owned(),
    })
}

/// The version of a file, made of its size and modification time.
fn version(meta: &Metadata) -> Option<String> {
    Some(format!("{}-{}", meta.size?, meta.mtime?))
}

/// Whether `e` is the server's answer that there is no such file.
fn no_such_file(e: &SftpError) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == StatusCode::NoSuchFile)
}

/// `s` as a string of the SSH protocol: its length, then its bytes.
fn ssh_string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

impl SftpTransport {
    /// The path on the server of `rel`, relative to the root. An empty
    /// `rel` is the root itself.
    fn remote(&self, rel: &str) -> String {
        if rel.is_empty() {
            return self.root.clone();
        }
        let mut path = self.root.clone();
        if !path.is_empty() && !path.ends_with('/') {
            path.push('/');
        }
        path.push_str(rel);
        path
    }

    /// The path on the server of `file`. It is the path of the file's own
    /// URL when it has one, else the root followed by the file's path.
    fn file_path(&self, file: &RemoteFile) -> Result<String> {
        let Some(url) = &file.url else {
            return Ok(self.remote(&file.path));
        };
        let parsed = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
        let same = parsed.scheme() == "sftp"
            && parsed
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case(&self.host))
            && parsed.port().unwrap_or(22) == self.port;
        if !same {
            bail!(
                "{url} is not on sftp://{}:{}, the server of this source",
                self.host,
                self.port
            );
        }
        server_path(&parsed)
    }

    /// The open connection, made again when it has closed.
    async fn session(&self) -> Result<Arc<Conn>> {
        let mut conn = self.conn.lock().await;
        if let Some(c) = conn.as_ref()
            && !c.handle.is_closed()
        {
            return Ok(c.clone());
        }
        *conn = None;
        let c = Arc::new(
            tokio::time::timeout(CONNECT_TIMEOUT, self.connect())
                .await
                .with_context(|| {
                    format!("connecting to {}:{}: timed out", self.host, self.port)
                })??,
        );
        *conn = Some(c.clone());
        Ok(c)
    }

    async fn connect(&self) -> Result<Conn> {
        let config = Arc::new(client::Config {
            window_size: WINDOW,
            inactivity_timeout: Some(IDLE_TIMEOUT),
            ..client::Config::default()
        });
        let check = HostCheck {
            host: self.host.clone(),
            port: self.port,
            known_hosts: self.known_hosts.clone(),
            fingerprint: self.login.fingerprint.clone(),
        };
        let mut handle = client::connect(config, (self.host.as_str(), self.port), check)
            .await
            .with_context(|| format!("connecting to {}:{}", self.host, self.port))?;
        self.authenticate(&mut handle).await?;
        let channel = handle.channel_open_session().await?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .context("starting SFTP")?;
        let sftp_config = russh_sftp::client::Config {
            max_packet_len: SFTP_PACKET,
            max_concurrent_reads: SFTP_READS,
            request_timeout_secs: 30,
            ..russh_sftp::client::Config::default()
        };
        let sftp = SftpSession::new_with_config(channel.into_stream(), sftp_config)
            .await
            .context("starting SFTP")?;
        Ok(Conn {
            handle,
            sftp,
            raw: tokio::sync::OnceCell::new(),
        })
    }

    /// Logs in with the key, then with the password.
    async fn authenticate(&self, handle: &mut client::Handle<HostCheck>) -> Result<()> {
        let server = format!("sftp://{}:{}", self.host, self.port);
        let user = self
            .login
            .user
            .as_deref()
            .with_context(|| format!("no user for {server}"))?;
        let key = self.login.key_path(&self.app_dir);
        if key.is_none() && self.login.password.is_none() {
            bail!("no password or key for {user} on {server}");
        }
        if let Some(path) = key {
            let key = russh::keys::load_secret_key(&path, None)
                .with_context(|| format!("reading the SSH key {}", path.display()))?;
            let hash = if key.algorithm().is_rsa() {
                handle.best_supported_rsa_hash().await?.flatten()
            } else {
                None
            };
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            if handle.authenticate_publickey(user, key).await?.success() {
                return Ok(());
            }
        }
        if let Some(password) = &self.login.password
            && handle
                .authenticate_password(user, password)
                .await?
                .success()
        {
            return Ok(());
        }
        bail!("{server} refused the login of {user}")
    }

    async fn run_list(&self, dir: &str) -> Result<Vec<RemoteFile>> {
        let conn = self.session().await?;
        let path = self.remote(dir);
        if dir.is_empty() {
            let meta = conn
                .sftp
                .metadata(path.as_str())
                .await
                .with_context(|| format!("reading {path}"))?;
            if !meta.is_dir() {
                return Ok(vec![RemoteFile {
                    path: String::new(),
                    size: meta.size,
                    version: version(&meta),
                    ..RemoteFile::default()
                }]);
            }
        }
        let entries = conn
            .sftp
            .read_dir(path.as_str())
            .await
            .with_context(|| format!("listing {path}"))?;
        let mut out = Vec::new();
        for entry in entries {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let mut meta = entry.metadata();
            if meta.is_symlink() {
                // A listing gives the link's own attributes, and the target
                // tells a folder from a file.
                match conn
                    .sftp
                    .metadata(self.remote(&format!("{dir}{name}")))
                    .await
                {
                    Ok(target) => meta = target,
                    Err(e) => {
                        tracing::debug!("{path}{name}: {e}");
                        continue;
                    }
                }
            }
            let is_dir = meta.is_dir();
            out.push(RemoteFile {
                path: format!("{dir}{name}"),
                size: if is_dir { None } else { meta.size },
                dir: is_dir,
                version: if is_dir { None } else { version(&meta) },
                ..RemoteFile::default()
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    async fn run_read_range(
        &self,
        file: &RemoteFile,
        offset: u64,
        len: u64,
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        let path = self.file_path(file)?;
        let len_usize = usize::try_from(len).context("range too long")?;
        let conn = self.session().await?;
        let mut remote = conn
            .sftp
            .open(path.as_str())
            .await
            .with_context(|| format!("opening {path}"))?;
        progress.total.store(len, Ordering::Relaxed);
        remote.seek(SeekFrom::Start(offset)).await?;
        let mut buf = vec![0; len_usize];
        remote
            .read_exact(&mut buf)
            .await
            .with_context(|| format!("reading {len} bytes of {path} at {offset}"))?;
        progress.done.store(len, Ordering::Relaxed);
        remote.close().await.ok();
        Ok(buf)
    }

    async fn run_download(
        &self,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        let path = self.file_path(file)?;
        let conn = self.session().await?;
        let meta = conn
            .sftp
            .metadata(path.as_str())
            .await
            .with_context(|| format!("reading {path}"))?;
        let size = meta.size;
        let current = version(&meta);
        let have = tokio::fs::metadata(dest).await.map_or(0, |m| m.len());
        let mut from = resume.from.min(have);
        let changed = resume.version.is_some() && resume.version != current;
        if changed || size.is_some_and(|s| from > s) {
            from = 0;
        }
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut out = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dest)
            .await
            .with_context(|| format!("opening {}", dest.display()))?;
        out.set_len(from).await?;
        out.seek(SeekFrom::Start(from)).await?;
        let mut remote = conn
            .sftp
            .open(path.as_str())
            .await
            .with_context(|| format!("opening {path}"))?;
        remote.seek(SeekFrom::Start(from)).await?;
        ctl.progress
            .total
            .store(size.unwrap_or(0), Ordering::Relaxed);
        ctl.progress.done.store(from, Ordering::Relaxed);
        let mut done = from;
        let copied: Result<()> = async {
            let mut buf = vec![0; CHUNK];
            loop {
                ctl.check()?;
                let n = remote
                    .read(&mut buf)
                    .await
                    .with_context(|| format!("reading {path}"))?;
                if n == 0 {
                    return Ok(());
                }
                out.write_all(&buf[..n])
                    .await
                    .with_context(|| format!("writing {}", dest.display()))?;
                done += n as u64;
                ctl.progress.done.store(done, Ordering::Relaxed);
            }
        }
        .await;
        // The flush runs after a stop or an error too, because a resume
        // continues from the bytes written.
        let flushed = out.flush().await;
        remote.close().await.ok();
        copied?;
        flushed.with_context(|| format!("writing {}", dest.display()))?;
        if let Some(size) = size
            && done != size
        {
            bail!("{path} has {size} bytes, but {done} arrived");
        }
        Ok(Downloaded {
            bytes: done,
            restarted: from == 0,
            version: current,
        })
    }
}

/// The writes of a share. Paths are relative to the root, a folder.
impl FileOps for SftpTransport {
    async fn stat(&self, path: &str) -> Result<Option<Stat>> {
        let path = self.remote(path);
        let conn = self.session().await?;
        match conn.sftp.metadata(path.as_str()).await {
            Ok(meta) => {
                let version = version(&meta)
                    .with_context(|| format!("{path}: the server gives no size or time"))?;
                Ok(Some(Stat {
                    version,
                    size: meta.size,
                    time: meta.mtime.map(u64::from),
                }))
            }
            Err(e) if no_such_file(&e) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {path}")),
        }
    }

    async fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let path = self.remote(path);
        let conn = self.session().await?;
        let mut file = match conn.sftp.create(path.as_str()).await {
            Ok(file) => file,
            Err(e) if no_such_file(&e) => return Err(MissingFolder.into()),
            Err(e) => return Err(e).with_context(|| format!("writing {path}")),
        };
        let written = file.write_all(data).await;
        let closed = file.close().await;
        written
            .and(closed)
            .with_context(|| format!("writing {path}"))
    }

    async fn make_folder(&self, path: &str) -> Result<()> {
        let path = self.remote(path);
        let conn = self.session().await?;
        match conn.sftp.create_dir(path.as_str()).await {
            Ok(()) => Ok(()),
            // The folder may be there already.
            Err(_)
                if conn
                    .sftp
                    .metadata(path.as_str())
                    .await
                    .is_ok_and(|m| m.is_dir()) =>
            {
                Ok(())
            }
            Err(e) => Err(e).with_context(|| format!("making the folder {path}")),
        }
    }

    async fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        let (from, to) = (self.remote(from), self.remote(to));
        let what = || format!("renaming {from} to {to}");
        let conn = self.session().await?;
        let exists = async || match conn.sftp.metadata(to.as_str()).await {
            Ok(_) => Ok(true),
            Err(e) if no_such_file(&e) => Ok(false),
            Err(e) => Err(e).with_context(|| format!("reading {to}")),
        };
        if !replace {
            // A server other than OpenSSH may rename over the file.
            if exists().await? {
                return Err(Changed.into());
            }
            return match conn.sftp.rename(from.as_str(), to.as_str()).await {
                Ok(()) => Ok(()),
                Err(_) if exists().await? => Err(Changed.into()),
                Err(e) => Err(e).with_context(what),
            };
        }
        let raw = conn.raw().await?;
        if !raw.posix_rename {
            match conn.sftp.remove_file(to.as_str()).await {
                Err(e) if !no_such_file(&e) => {
                    return Err(e).with_context(|| format!("deleting {to}"));
                }
                _ => {}
            }
            return conn
                .sftp
                .rename(from.as_str(), to.as_str())
                .await
                .with_context(what);
        }
        let mut data = Vec::new();
        ssh_string(&mut data, &from);
        ssh_string(&mut data, &to);
        match raw.session.extended(POSIX_RENAME, data).await {
            Ok(Packet::Status(s)) if s.status_code == StatusCode::Ok => Ok(()),
            Ok(Packet::Status(s)) => bail!("{}: {}", what(), s.error_message),
            Ok(_) => bail!("{}: an unexpected reply", what()),
            Err(e) => Err(e).with_context(what),
        }
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let path = self.remote(path);
        let conn = self.session().await?;
        match conn.sftp.remove_file(path.as_str()).await {
            Err(e) if !no_such_file(&e) => Err(e).with_context(|| format!("deleting {path}")),
            _ => Ok(()),
        }
    }
}

impl Transport for SftpTransport {
    fn support<'a>(&'a self, _file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(async {
            Ok(Support {
                ranges: true,
                resume: true,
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

/// Checks the server's host key during the key exchange.
struct HostCheck {
    host: String,
    port: u16,
    known_hosts: PathBuf,
    fingerprint: Option<String>,
}

impl client::Handler for HostCheck {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            bail!(
                "{}:{} offers an SSH certificate, which Kiln does not check",
                self.host,
                self.port
            );
        };
        match &self.fingerprint {
            Some(pinned) => check_fingerprint(&self.host, self.port, key, pinned)?,
            None => trust_on_first_use(&self.known_hosts, &self.host, self.port, key)?,
        }
        Ok(true)
    }
}

/// The SHA-256 fingerprint of `key`, as `ssh-keygen -l` prints it.
fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Refuses `key` unless its fingerprint is `pinned`. The `SHA256:` prefix
/// and the base64 padding are optional. The base64 is case-sensitive.
fn check_fingerprint(host: &str, port: u16, key: &PublicKey, pinned: &str) -> Result<()> {
    let got = fingerprint(key);
    let bare = |s: &str| {
        let s = s.trim();
        let s = match s.get(..7) {
            Some(p) if p.eq_ignore_ascii_case("sha256:") => &s[7..],
            _ => s,
        };
        s.trim_end_matches('=').to_owned()
    };
    if bare(&got) != bare(pinned) {
        bail!(
            "the host key of {host}:{port} is {got}, not the {pinned} that \
             credentials.toml pins"
        );
    }
    Ok(())
}

/// Accepts `key` when `known_hosts` has it for this host and port, or has
/// no key for them at all, and saves it in the second case. Refuses it when the file has
/// another key for them.
fn trust_on_first_use(known_hosts: &Path, host: &str, port: u16, key: &PublicKey) -> Result<()> {
    // Downloads that connect for the first time at once would each append
    // the key.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let known = russh::keys::known_hosts::known_host_keys_path(host, port, known_hosts)
        .with_context(|| format!("reading {}", known_hosts.display()))?;
    if known.is_empty() {
        save_host_key(known_hosts, host, port, key)
            .with_context(|| format!("writing {}", known_hosts.display()))?;
        tracing::info!(
            "accepted the host key {} of {host}:{port}",
            fingerprint(key)
        );
        return Ok(());
    }
    if known.iter().any(|(_, k)| k.key_data() == key.key_data()) {
        return Ok(());
    }
    let line = known[0].0;
    bail!(
        "the host key of {host}:{port} has changed: it is now {}, and line {line} of {} \
         has another one. If the server's key did change, delete that line",
        fingerprint(key),
        known_hosts.display()
    )
}

/// Appends the OpenSSH line of `key` to `known_hosts`. russh's own
/// `learn_known_hosts_path` starts a new file with an empty line.
fn save_host_key(known_hosts: &Path, host: &str, port: u16, key: &PublicKey) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = known_hosts.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = std::fs::read(known_hosts).or_else(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Ok(Vec::new()),
        _ => Err(e),
    })?;
    let mut line = String::new();
    if text.last().is_some_and(|&b| b != b'\n') {
        line.push('\n');
    }
    if port == 22 {
        line.push_str(host);
    } else {
        line.push_str(&format!("[{host}]:{port}"));
    }
    line.push(' ');
    line.push_str(&key.to_openssh()?);
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(known_hosts)?
        .write_all(line.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! An SSH and SFTP server on 127.0.0.1, in the same process, serves a
    //! temporary folder.

    use std::collections::HashMap;
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::AtomicBool;
    use std::time::SystemTime;

    use russh::keys::{PrivateKey, decode_secret_key};
    use russh::server::{self, Auth, Msg, Session, VerifiedPublicKey};
    use russh::{Channel, ChannelId};
    use russh_sftp::protocol::{
        Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, Status, StatusCode,
        Version,
    };

    use super::*;
    use crate::finder::model::credentials::Credentials;
    use crate::finder::model::paths::Paths;
    use crate::finder::transport::Stopped;

    const USER: &str = "games";
    const PASSWORD: &str = "secret";

    // The keys are files of testdata/servers/ssh/, made with
    // `ssh-keygen -N '' -C ''` for these tests. The OpenSSH server of
    // `tools/test-servers.sh` accepts client_ed25519 and presents
    // host_ed25519; the other keys serve these tests only.
    const CLIENT_ED25519: &str = include_str!("../../../testdata/servers/ssh/client_ed25519");
    const CLIENT_RSA: &str = include_str!("../../../testdata/servers/ssh/client_rsa");
    const HOST_A: &str = include_str!("../../../testdata/servers/ssh/host_ed25519");
    const HOST_B: &str = include_str!("../../../testdata/servers/ssh/other_host_ed25519");
    const HOST_RSA: &str = include_str!("../../../testdata/servers/ssh/host_rsa");

    fn key(text: &str) -> PrivateKey {
        decode_secret_key(text, None).expect("test key")
    }

    /// The SSH server, with one account that has a password and two keys.
    struct Ssh {
        root: PathBuf,
        channels: HashMap<ChannelId, Channel<Msg>>,
    }

    impl server::Handler for Ssh {
        type Error = anyhow::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth> {
            Ok(if user == USER && password == PASSWORD {
                Auth::Accept
            } else {
                Auth::reject()
            })
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            offered: VerifiedPublicKey<'_>,
        ) -> Result<Auth> {
            let allowed = [CLIENT_ED25519, CLIENT_RSA]
                .iter()
                .any(|k| key(k).public_key().key_data() == offered.public_key.key_data());
            Ok(if user == USER && allowed {
                Auth::Accept
            } else {
                Auth::reject()
            })
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<Msg>,
            reply: server::ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<()> {
            self.channels.insert(channel.id(), channel);
            reply.accept().await;
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            id: ChannelId,
            name: &str,
            session: &mut Session,
        ) -> Result<()> {
            match self.channels.remove(&id) {
                Some(channel) if name == "sftp" => {
                    session.channel_success(id)?;
                    let fs = Fs {
                        root: self.root.clone(),
                        handles: HashMap::new(),
                        next: 0,
                    };
                    tokio::spawn(russh_sftp::server::run(channel.into_stream(), fs));
                }
                _ => session.channel_failure(id)?,
            }
            Ok(())
        }
    }

    enum Open {
        File(std::fs::File),
        Dir(Option<Vec<File>>),
    }

    /// The SFTP server, on the files of `root`.
    struct Fs {
        root: PathBuf,
        handles: HashMap<Vec<u8>, Open>,
        next: u32,
    }

    fn io(e: std::io::Error) -> StatusCode {
        match e.kind() {
            std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
            _ => StatusCode::Failure,
        }
    }

    impl Fs {
        fn local(&self, path: &str) -> PathBuf {
            self.root.join(path.trim_start_matches('/'))
        }

        fn handle(&mut self, id: u32, open: Open) -> Handle {
            self.next += 1;
            let handle = self.next.to_string().into_bytes();
            self.handles.insert(handle.clone(), open);
            Handle {
                id,
                handle: handle.into(),
            }
        }

        fn attrs(&self, id: u32, path: &Path, follow: bool) -> Result<Attrs, StatusCode> {
            let meta = if follow {
                std::fs::metadata(path)
            } else {
                std::fs::symlink_metadata(path)
            };
            let meta = meta.map_err(io)?;
            let mut attrs = FileAttributes::from(&meta);
            if meta.is_symlink() {
                attrs.remove_type(russh_sftp::protocol::FileMode::REG);
                attrs.set_symlink(true);
            }
            Ok(Attrs { id, attrs })
        }
    }

    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        }
    }

    impl russh_sftp::server::Handler for Fs {
        type Error = StatusCode;

        fn unimplemented(&self) -> StatusCode {
            StatusCode::OpUnsupported
        }

        async fn init(
            &mut self,
            _version: u32,
            _extensions: HashMap<String, String>,
        ) -> Result<Version, StatusCode> {
            Ok(Version::new())
        }

        async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
            Ok(Name {
                id,
                files: vec![File::dummy(path)],
            })
        }

        async fn open(
            &mut self,
            id: u32,
            filename: String,
            _pflags: OpenFlags,
            _attrs: FileAttributes,
        ) -> Result<Handle, StatusCode> {
            let file = std::fs::File::open(self.local(&filename)).map_err(io)?;
            Ok(self.handle(id, Open::File(file)))
        }

        async fn read(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            len: u32,
        ) -> Result<Data, StatusCode> {
            let Some(Open::File(file)) = self.handles.get(handle.as_bytes()) else {
                return Err(StatusCode::Failure);
            };
            let mut data = vec![0; len as usize];
            let n = file.read_at(&mut data, offset).map_err(io)?;
            if n == 0 {
                return Err(StatusCode::Eof);
            }
            data.truncate(n);
            Ok(Data { id, data })
        }

        async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, StatusCode> {
            self.handles.remove(handle.as_bytes());
            Ok(ok(id))
        }

        async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
            let dir = self.local(&path);
            let mut files = vec![File::dummy("."), File::dummy("..")];
            for entry in std::fs::read_dir(&dir).map_err(io)? {
                let entry = entry.map_err(io)?;
                let attrs = self.attrs(id, &entry.path(), false)?.attrs;
                files.push(File::new(entry.file_name().to_string_lossy(), attrs));
            }
            Ok(self.handle(id, Open::Dir(Some(files))))
        }

        async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusCode> {
            let Some(Open::Dir(files)) = self.handles.get_mut(handle.as_bytes()) else {
                return Err(StatusCode::Failure);
            };
            match files.take() {
                Some(files) => Ok(Name { id, files }),
                None => Err(StatusCode::Eof),
            }
        }

        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.attrs(id, &self.local(&path), true)
        }

        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.attrs(id, &self.local(&path), false)
        }
    }

    /// Serves `root` with `host_key` on a free port of 127.0.0.1.
    async fn serve(host_key: &str, root: &Path) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = Arc::new(server::Config {
            keys: vec![key(host_key)],
            auth_rejection_time: Duration::from_millis(1),
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..server::Config::default()
        });
        let root = root.to_path_buf();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let ssh = Ssh {
                    root: root.clone(),
                    channels: HashMap::new(),
                };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = server::run_stream(config, stream, ssh).await {
                        let _ = session.await;
                    }
                });
            }
        });
        port
    }

    /// A temporary folder with Kiln's app folder and the served files.
    struct Fixture {
        dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let dir = std::env::temp_dir().join(format!("kiln-sftp-{name}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            let served = dir.join("served");
            std::fs::create_dir_all(served.join("roms/sub/deeper")).unwrap();
            std::fs::create_dir_all(dir.join("app")).unwrap();
            std::fs::write(served.join("roms/a.zip"), data(100)).unwrap();
            std::fs::write(served.join("roms/sub/b.zip"), data(5000)).unwrap();
            std::fs::write(served.join("roms/sub/deeper/c.zip"), data(7)).unwrap();
            std::fs::write(served.join("roms/big.bin"), data(300_000)).unwrap();
            std::os::unix::fs::symlink("sub", served.join("roms/linked")).unwrap();
            Fixture { dir }
        }

        fn served(&self) -> PathBuf {
            self.dir.join("served")
        }

        fn app(&self) -> PathBuf {
            self.dir.join("app")
        }

        fn context(&self, credentials: &str) -> Context {
            Context {
                paths: Paths::new(&self.app()),
                http: reqwest::Client::new(),
                session: None,
                credentials: Arc::new(Credentials::parse(credentials).unwrap()),
            }
        }

        fn known_hosts(&self) -> String {
            std::fs::read_to_string(self.app().join("known_hosts")).unwrap_or_default()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    fn url(port: u16, path: &str) -> String {
        format!("sftp://{USER}:{PASSWORD}@127.0.0.1:{port}{path}")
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

    fn names(files: &[RemoteFile]) -> Vec<(&str, bool)> {
        files.iter().map(|f| (f.path.as_str(), f.dir)).collect()
    }

    #[test]
    fn lists_nested_folders() {
        let fx = Fixture::new("list");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
            let root = t.list("").await.expect("lists");
            assert_eq!(
                names(&root),
                [
                    ("a.zip", false),
                    ("big.bin", false),
                    ("linked", true),
                    ("sub", true)
                ]
            );
            assert_eq!(root[0].size, Some(100));
            let mtime = std::fs::metadata(fx.served().join("roms/a.zip"))
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            assert_eq!(root[0].version, Some(format!("100-{mtime}")));
            assert_eq!(root[2].version, None);
            let sub = t.list("sub/").await.expect("lists");
            assert_eq!(names(&sub), [("sub/b.zip", false), ("sub/deeper", true)]);
            assert_eq!(sub[0].size, Some(5000));
            let deeper = t.list("sub/deeper/").await.expect("lists");
            assert_eq!(names(&deeper), [("sub/deeper/c.zip", false)]);
            assert!(t.list("missing/").await.is_err());
            let support = t.support(&root[0]).await.unwrap();
            assert!(support.ranges && support.resume);
        });
    }

    #[test]
    fn a_file_root_lists_as_itself() {
        let fx = Fixture::new("fileroot");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/sub/b.zip"), &fx.context("")).unwrap();
            let root = t.list("").await.expect("lists");
            assert_eq!(root.len(), 1);
            assert_eq!(root[0].path, "");
            assert_eq!(root[0].size, Some(5000));
            assert!(root[0].version.is_some());
            let progress = Progress::default();
            let bytes = t.read_range(&root[0], 10, 5, &progress).await.unwrap();
            assert_eq!(bytes, data(5000)[10..15]);
            let dest = fx.dir.join("out/b.zip");
            let done = download(&*t, &root[0], &dest, Resume::default())
                .await
                .unwrap();
            assert_eq!(done.bytes, 5000);
            assert_eq!(std::fs::read(&dest).unwrap(), data(5000));
        });
    }

    #[test]
    fn a_file_with_its_own_url_is_read_from_it() {
        let fx = Fixture::new("ownurl");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
            let progress = Progress::default();
            let row = RemoteFile {
                path: "c.zip".into(),
                url: Some(format!("sftp://127.0.0.1:{port}/roms/sub/deeper/c.zip")),
                ..RemoteFile::default()
            };
            let bytes = t.read_range(&row, 0, 7, &progress).await.unwrap();
            assert_eq!(bytes, data(7));
            let elsewhere = RemoteFile {
                url: Some("sftp://other.invalid/roms/c.zip".into()),
                ..row.clone()
            };
            let err = t.read_range(&elsewhere, 0, 7, &progress).await.unwrap_err();
            assert!(format!("{err:#}").contains("not on"), "{err:#}");
            let http = RemoteFile {
                url: Some(format!("https://127.0.0.1:{port}/roms/c.zip")),
                ..row
            };
            assert!(t.read_range(&http, 0, 7, &progress).await.is_err());
        });
    }

    #[test]
    fn reads_ranges() {
        let fx = Fixture::new("range");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
            let file = RemoteFile::at("big.bin");
            let progress = Progress::default();
            let all = data(300_000);
            let bytes = t.read_range(&file, 10, 20, &progress).await.unwrap();
            assert_eq!(bytes, all[10..30]);
            // Across several SFTP packets.
            let bytes = t.read_range(&file, 1000, 200_000, &progress).await.unwrap();
            assert_eq!(bytes, all[1000..201_000]);
            assert_eq!(progress.done.load(Ordering::Relaxed), 200_000);
            assert!(t.read_range(&file, 299_990, 20, &progress).await.is_err());
        });
    }

    #[test]
    fn resumes_a_download() {
        let fx = Fixture::new("resume");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
            let file = t
                .list("")
                .await
                .unwrap()
                .into_iter()
                .find(|f| f.path == "big.bin")
                .unwrap();
            let all = data(300_000);
            let dest = fx.dir.join("dl/.kiln-1.part");
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            // 1000 good bytes, then some that a resume from 1000 drops.
            let mut partial = all[..1000].to_vec();
            partial.extend_from_slice(&[0xee; 500]);
            std::fs::write(&dest, &partial).unwrap();
            let resume = Resume {
                from: 1000,
                version: file.version.clone(),
            };
            let done = download(&*t, &file, &dest, resume).await.unwrap();
            assert!(!done.restarted);
            assert_eq!(done.bytes, 300_000);
            assert_eq!(done.version, file.version);
            assert_eq!(std::fs::read(&dest).unwrap(), all);
            // An offset past the bytes on disk continues from those.
            std::fs::write(&dest, &all[..50]).unwrap();
            let resume = Resume {
                from: 9000,
                version: file.version.clone(),
            };
            let done = download(&*t, &file, &dest, resume).await.unwrap();
            assert!(!done.restarted);
            assert_eq!(std::fs::read(&dest).unwrap(), all);
        });
    }

    #[test]
    fn restarts_when_the_file_changes() {
        let fx = Fixture::new("restart");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
            let old = t.list("sub/").await.unwrap().remove(0);
            let served = fx.served().join("roms/sub/b.zip");
            let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            std::fs::File::options()
                .write(true)
                .open(&served)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
            let dest = fx.dir.join("dl/b.zip");
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, [0xee; 2000]).unwrap();
            let resume = Resume {
                from: 2000,
                version: old.version.clone(),
            };
            let done = download(&*t, &old, &dest, resume).await.unwrap();
            assert!(done.restarted);
            assert_eq!(done.version.as_deref(), Some("5000-1700000000"));
            assert_ne!(done.version, old.version);
            assert_eq!(std::fs::read(&dest).unwrap(), data(5000));
        });
    }

    #[test]
    fn a_stopped_download_keeps_its_bytes() {
        let fx = Fixture::new("stop");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
            let dest = fx.dir.join("dl/big.bin");
            let progress = Progress::default();
            let stop = AtomicBool::new(true);
            let ctl = Control {
                progress: &progress,
                stop: &stop,
            };
            let err = t
                .download(&RemoteFile::at("big.bin"), &dest, Resume::default(), ctl)
                .await
                .unwrap_err();
            assert!(err.is::<Stopped>());
            assert!(dest.exists());
        });
    }

    #[test]
    fn logs_in_with_keys() {
        let fx = Fixture::new("keys");
        std::fs::create_dir_all(fx.app().join("keys")).unwrap();
        std::fs::write(fx.app().join("keys/ed"), CLIENT_ED25519).unwrap();
        std::fs::write(fx.app().join("keys/rsa"), CLIENT_RSA).unwrap();
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            for file in ["keys/ed", "keys/rsa"] {
                let creds =
                    format!("[\"sftp://127.0.0.1:{port}\"]\nuser = \"{USER}\"\nkey = \"{file}\"\n");
                let t = open(
                    &format!("sftp://127.0.0.1:{port}/roms/"),
                    &fx.context(&creds),
                )
                .unwrap();
                let root = t.list("").await.unwrap_or_else(|e| panic!("{file}: {e:#}"));
                assert_eq!(root.len(), 4);
            }
            // The password when the key is refused.
            std::fs::write(fx.app().join("keys/other"), HOST_B).unwrap();
            let creds = format!(
                "[\"sftp://127.0.0.1:{port}\"]\nuser = \"{USER}\"\nkey = \"keys/other\"\n\
                 password = \"{PASSWORD}\"\n"
            );
            let t = open(
                &format!("sftp://127.0.0.1:{port}/roms/"),
                &fx.context(&creds),
            )
            .unwrap();
            assert!(t.list("").await.is_ok());
        });
    }

    #[test]
    fn refuses_a_wrong_login() {
        let fx = Fixture::new("login");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let bad = format!("sftp://{USER}:nope@127.0.0.1:{port}/roms/");
            let err = open(&bad, &fx.context(""))
                .unwrap()
                .list("")
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains("refused the login"), "{err:#}");
            let nobody = format!("sftp://127.0.0.1:{port}/roms/");
            let err = open(&nobody, &fx.context(""))
                .unwrap()
                .list("")
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains("no user"), "{err:#}");
        });
    }

    #[test]
    fn trusts_the_first_host_key_and_refuses_another() {
        let fx = Fixture::new("tofu");
        runtime().block_on(async {
            let a = serve(HOST_A, &fx.served()).await;
            let t = open(&url(a, "/roms/"), &fx.context("")).unwrap();
            t.list("").await.expect("first connection");
            let saved = fx.known_hosts();
            let host_a = key(HOST_A).public_key().to_openssh().unwrap();
            assert_eq!(saved, format!("[127.0.0.1]:{a} {host_a}\n"));
            // The same key again is accepted and saved only once.
            let t = open(&url(a, "/roms/"), &fx.context("")).unwrap();
            t.list("").await.expect("second connection");
            assert_eq!(fx.known_hosts(), saved);

            // Another key on a port whose saved key is host A's.
            for other in [HOST_B, HOST_RSA] {
                let port = serve(other, &fx.served()).await;
                std::fs::write(
                    fx.app().join("known_hosts"),
                    format!("{saved}[127.0.0.1]:{port} {host_a}\n"),
                )
                .unwrap();
                let t = open(&url(port, "/roms/"), &fx.context("")).unwrap();
                let err = t.list("").await.unwrap_err();
                let msg = format!("{err:#}");
                assert!(
                    msg.contains("has changed") && msg.contains("line 2"),
                    "{msg}"
                );
            }
        });
    }

    #[test]
    fn a_pinned_fingerprint_replaces_known_hosts() {
        let fx = Fixture::new("pin");
        runtime().block_on(async {
            let port = serve(HOST_A, &fx.served()).await;
            let pin = fingerprint(key(HOST_A).public_key());
            assert!(pin.starts_with("SHA256:"));
            let creds = format!("[\"sftp://127.0.0.1:{port}\"]\nfingerprint = \"{pin}\"\n");
            let t = open(&url(port, "/roms/"), &fx.context(&creds)).unwrap();
            t.list("").await.expect("pinned key");
            assert_eq!(fx.known_hosts(), "");
            let other = fingerprint(key(HOST_B).public_key());
            let creds = format!("[\"sftp://127.0.0.1:{port}\"]\nfingerprint = \"{other}\"\n");
            let t = open(&url(port, "/roms/"), &fx.context(&creds)).unwrap();
            let err = t.list("").await.unwrap_err();
            assert!(format!("{err:#}").contains("pins"), "{err:#}");
        });
    }

    #[test]
    fn reads_the_root_of_the_url() {
        let url = |s: &str| Url::parse(s).unwrap();
        assert_eq!(
            server_path(&url("sftp://h/roms/a%20b/")).unwrap(),
            "/roms/a b/"
        );
        assert_eq!(server_path(&url("sftp://h/~/roms/")).unwrap(), "roms/");
        assert_eq!(server_path(&url("sftp://h")).unwrap(), "/");
        let pk = key(HOST_A);
        let fp = fingerprint(pk.public_key());
        let bare = fp.trim_start_matches("SHA256:");
        assert!(check_fingerprint("h", 22, pk.public_key(), &fp).is_ok());
        assert!(check_fingerprint("h", 22, pk.public_key(), bare).is_ok());
        assert!(check_fingerprint("h", 22, pk.public_key(), &format!("sha256:{bare}=")).is_ok());
        assert!(check_fingerprint("h", 22, pk.public_key(), &bare.to_lowercase()).is_err());
    }
}
