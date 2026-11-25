//! SMB 2 and 3 (`smb://`), with the `smb2` crate: a client in Rust with no
//! C library, built only with the `smb` cargo feature.
//!
//! A URL is `smb://[domain;][user[:password]@]host[:port]/share/path`. The
//! port is 445 unless the URL names one. A root that ends with `/` is a
//! folder of the share, and one that does not is a single file. The login
//! comes from [`Credentials::login`]: with no user, Kiln logs in
//! anonymously, and a server grants that login on shares open to guests. A
//! user named in the URL or in `credentials.toml` never falls
//! back to a guest session, because Samba's `map to guest = bad user`
//! answers a wrong password with one.
//!
//! The transport connects on its first operation and keeps the connection
//! and the share's tree connect for the next ones. `smb2` reconnects by
//! itself when the session dies. Reads go through a file handle
//! ([`smb2::FileReader`]) in chunks of [`CHUNK`] bytes, so a download holds
//! one chunk in memory at a time.
//!
//! [`Credentials::login`]: crate::finder::model::credentials::Credentials::login

use std::io::SeekFrom;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use smb2::pack::FileTime;
use smb2::{ClientConfig, DirectoryEntry, ErrorKind, FileInfo, FileReader, SmbClient, Tree};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;
use url::Url;

use super::{BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport};
use crate::finder::transport::Progress;

/// The bytes of one read. A read larger than the server's `MaxReadSize`
/// becomes several READ requests, which `smb2` sends one after the other.
const CHUNK: u64 = 1024 * 1024;

/// The time to connect, name resolution included.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The port of SMB over TCP.
const DEFAULT_PORT: u16 = 445;

/// Where a URL points: a server, a share and a path inside the share.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
    share: String,
    /// The path inside the share, with `/` between its parts and no `/` at
    /// the start. A folder's path ends with `/`, and the share's root is
    /// empty.
    path: String,
}

impl Target {
    fn parse(url: &str) -> Result<Target> {
        let parsed = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
        if parsed.scheme() != "smb" {
            bail!("{url:?} is not an smb:// URL");
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .with_context(|| format!("{url:?} has no server"))?
            .to_owned();
        let port = parsed.port().unwrap_or(DEFAULT_PORT);
        let raw = parsed.path().trim_start_matches('/');
        let (share, path) = raw.split_once('/').unwrap_or((raw, ""));
        let share = decode(share);
        if share.is_empty() {
            bail!("{url:?} names no share");
        }
        Ok(Target {
            host,
            port,
            share,
            path: decode(path),
        })
    }

    /// The server's address for `smb2`: `host:port`. An IPv6 host is
    /// already in brackets.
    fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// The URL points to a file, not to a folder.
    fn is_file(&self) -> bool {
        !self.path.is_empty() && !self.path.ends_with('/')
    }
}

/// The user and the domain of a login: `domain;user` or `domain\user`.
fn split_domain(user: &str) -> (&str, &str) {
    user.split_once([';', '\\'])
        .map_or(("", user), |(domain, user)| (domain, user))
}

/// Decodes the `%XX` escapes of a URL part.
fn decode(s: &str) -> String {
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
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The version of a file: its size and its last-write time, in the
/// 100-nanosecond ticks of SMB. A listing and an open must give the same
/// string for the same file, or every download would start again.
fn version(size: u64, modified: FileTime) -> String {
    format!("{size}-{}", modified.0)
}

fn entry_version(entry: &DirectoryEntry) -> String {
    version(entry.size, entry.modified)
}

fn info_version(info: &FileInfo) -> String {
    version(info.size, info.modified)
}

/// The connection and the share's tree connect.
struct Session {
    client: SmbClient,
    tree: Tree,
}

/// A folder or a file of an SMB share, the root of its files.
pub struct SmbTransport {
    target: Target,
    config: ClientConfig,
    session: Mutex<Option<Session>>,
}

/// Opens the transport on `url`, its root. It connects on the first
/// operation.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    let target = Target::parse(url)?;
    let login = ctx.credentials.login(url)?;
    let user = login.user.unwrap_or_default();
    let (domain, user) = split_domain(&user);
    let config = ClientConfig {
        addr: target.addr(),
        timeout: CONNECT_TIMEOUT,
        username: user.to_owned(),
        password: login.password.unwrap_or_default(),
        domain: domain.to_owned(),
        auto_reconnect: true,
        ..ClientConfig::default()
    };
    Ok(Box::new(SmbTransport {
        target,
        config,
        session: Mutex::new(None),
    }))
}

impl SmbTransport {
    /// Runs `op` on the session, connecting first when there is none. A
    /// failed operation drops the session, so the next one connects again.
    async fn with_session<T>(
        &self,
        op: impl AsyncFnOnce(&mut Session) -> Result<T, smb2::Error>,
    ) -> Result<T> {
        let mut guard = self.session.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let session = guard.as_mut().expect("connected above");
        match op(session).await {
            Ok(value) => Ok(value),
            Err(e) => {
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionLost | ErrorKind::SessionExpired
                ) {
                    *guard = None;
                }
                Err(e.into())
            }
        }
    }

    async fn connect(&self) -> Result<Session> {
        let server = &self.target.host;
        let mut client = match SmbClient::connect(self.config.clone()).await {
            Ok(client) => client,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::GuestSessionRefused | ErrorKind::AuthRequired
                ) =>
            {
                if self.config.username.is_empty() {
                    bail!("{server} refused the guest login: it needs a user and a password");
                }
                bail!(
                    "{server} refused the login of {}: wrong user or password",
                    self.config.username
                )
            }
            Err(e) => return Err(e).with_context(|| format!("connecting to {server}")),
        };
        let tree = client
            .connect_share(&self.target.share)
            .await
            .with_context(|| format!("opening the share {} of {server}", self.target.share))?;
        Ok(Session { client, tree })
    }

    /// The path inside the share of `file`: the root followed by its path,
    /// or the path of its own URL.
    fn share_path(&self, file: &RemoteFile) -> Result<String> {
        if let Some(url) = &file.url {
            let other = Target::parse(url)?;
            if other.host != self.target.host
                || other.port != self.target.port
                || other.share != self.target.share
            {
                bail!("{url:?} is not on the share of this source");
            }
            return Ok(other.path);
        }
        Ok(self.join(&file.path))
    }

    /// The path inside the share of `path`, relative to the root.
    fn join(&self, path: &str) -> String {
        if self.target.is_file() && path.is_empty() {
            return self.target.path.clone();
        }
        format!("{}{path}", self.target.path)
    }

    async fn open_reader(&self, file: &RemoteFile) -> Result<FileReader> {
        let path = self.share_path(file)?;
        self.with_session(async |s| s.client.open_file_reader(&s.tree, &path).await)
            .await
            .with_context(|| format!("opening {path}"))
    }

    async fn run_list(&self, dir: &str) -> Result<Vec<RemoteFile>> {
        if self.target.is_file() {
            if !dir.is_empty() {
                bail!("the source is a single file, with no folder {dir:?}");
            }
            let path = self.target.path.clone();
            let info = self
                .with_session(async |s| s.client.stat(&mut s.tree, &path).await)
                .await
                .with_context(|| format!("reading {path}"))?;
            return Ok(vec![RemoteFile {
                size: Some(info.size),
                version: Some(info_version(&info)),
                ..RemoteFile::at("")
            }]);
        }
        let path = self.join(dir);
        let entries = self
            .with_session(async |s| s.client.list_directory(&mut s.tree, &path).await)
            .await
            .with_context(|| format!("listing {path:?}"))?;
        Ok(entries
            .iter()
            .filter(|e| e.name != "." && e.name != "..")
            .map(|e| {
                let path = format!("{dir}{}", e.name);
                if e.is_directory {
                    RemoteFile {
                        dir: true,
                        ..RemoteFile::at(path)
                    }
                } else {
                    RemoteFile {
                        size: Some(e.size),
                        version: Some(entry_version(e)),
                        ..RemoteFile::at(path)
                    }
                }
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
        use std::sync::atomic::Ordering;
        let reader = self.open_reader(file).await?;
        let size = reader.size();
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= size)
            .with_context(|| format!("{} has {size} bytes, not {offset} + {len}", file.path))?;
        progress.total.store(len, Ordering::Relaxed);
        let mut out = Vec::with_capacity(len as usize);
        let mut pos = offset;
        while pos < end {
            let chunk = reader.read_at(pos, CHUNK.min(end - pos)).await?;
            if chunk.is_empty() {
                break;
            }
            pos += chunk.len() as u64;
            out.extend_from_slice(&chunk);
            progress.done.store(pos - offset, Ordering::Relaxed);
        }
        if let Err(e) = reader.close().await {
            tracing::debug!("closing {}: {e}", file.path);
        }
        if pos < end {
            bail!("{} ended at byte {pos}, before byte {end}", file.path);
        }
        Ok(out)
    }

    async fn run_download(
        &self,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        use std::sync::atomic::Ordering;
        ctl.check()?;
        let reader = self.open_reader(file).await?;
        let size = reader.size();
        let current = info_version(reader.info());
        let from = if resume.from > 0
            && resume.from <= size
            && resume.version.as_deref() == Some(current.as_str())
        {
            resume.from
        } else {
            0
        };
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut out = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(from == 0)
            .open(dest)
            .await
            .with_context(|| format!("opening {}", dest.display()))?;
        if from > 0 {
            out.set_len(from).await?;
            out.seek(SeekFrom::Start(from)).await?;
        }
        ctl.progress.total.store(size, Ordering::Relaxed);
        ctl.progress.done.store(from, Ordering::Relaxed);
        let mut pos = from;
        let result = async {
            while pos < size {
                ctl.check()?;
                let chunk = reader.read_at(pos, CHUNK.min(size - pos)).await?;
                if chunk.is_empty() {
                    bail!("{} ended at byte {pos} of {size}", file.path);
                }
                out.write_all(&chunk)
                    .await
                    .with_context(|| format!("writing {}", dest.display()))?;
                pos += chunk.len() as u64;
                ctl.progress.done.store(pos, Ordering::Relaxed);
            }
            Ok(())
        }
        .await;
        // The bytes written so far stay on disk for a resume, also when the
        // download stopped or failed.
        let flushed = out.flush().await;
        if let Err(e) = reader.close().await {
            tracing::debug!("closing {}: {e}", file.path);
        }
        result?;
        flushed.with_context(|| format!("writing {}", dest.display()))?;
        Ok(Downloaded {
            bytes: pos,
            restarted: from == 0,
            version: Some(current),
        })
    }
}

impl Transport for SmbTransport {
    fn support<'a>(&'a self, _file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        // Every SMB 2 server reads at an offset.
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::finder::model::credentials::Credentials;
    use crate::finder::model::paths::Paths;

    fn target(url: &str) -> Target {
        Target::parse(url).expect("parses")
    }

    #[test]
    fn parses_a_folder_url() {
        let t = target("smb://nas.local/games/Roms/GB/");
        assert_eq!(t.host, "nas.local");
        assert_eq!(t.port, 445);
        assert_eq!(t.share, "games");
        assert_eq!(t.path, "Roms/GB/");
        assert!(!t.is_file());
        assert_eq!(t.addr(), "nas.local:445");
    }

    #[test]
    fn parses_a_port_a_login_and_escapes() {
        let t = target("smb://WORK;alice:pw@10.0.0.2:4455/My%20Share/Game%20Boy/Tetris%20(W).zip");
        assert_eq!(t.addr(), "10.0.0.2:4455");
        assert_eq!(t.share, "My Share");
        assert_eq!(t.path, "Game Boy/Tetris (W).zip");
        assert!(t.is_file());
    }

    #[test]
    fn a_share_alone_is_its_root_folder() {
        for url in ["smb://nas/games", "smb://nas/games/"] {
            let t = target(url);
            assert_eq!(t.share, "games");
            assert_eq!(t.path, "");
            assert!(!t.is_file());
        }
    }

    #[test]
    fn refuses_a_url_with_no_share_or_another_scheme() {
        assert!(Target::parse("smb://nas/").is_err());
        assert!(Target::parse("smb://nas").is_err());
        assert!(Target::parse("ftp://nas/games/").is_err());
    }

    #[test]
    fn an_ipv6_host_keeps_its_brackets() {
        assert_eq!(target("smb://[::1]:4455/s/").addr(), "[::1]:4455");
    }

    #[test]
    fn splits_the_domain_from_the_user() {
        assert_eq!(split_domain("alice"), ("", "alice"));
        assert_eq!(split_domain("WORK;alice"), ("WORK", "alice"));
        assert_eq!(split_domain("WORK\\alice"), ("WORK", "alice"));
    }

    #[test]
    fn takes_the_domain_and_the_password_of_the_url() {
        let url = "smb://WORK%3Balice:p%40ss@nas/games/";
        let login = context("").credentials.login(url).unwrap();
        let user = login.user.unwrap();
        assert_eq!(split_domain(&user), ("WORK", "alice"));
        assert_eq!(login.password.as_deref(), Some("p@ss"));
    }

    #[test]
    fn joins_paths_under_the_root() {
        let dir = SmbTransport {
            target: target("smb://nas/games/GB/"),
            config: ClientConfig::default(),
            session: Mutex::new(None),
        };
        assert_eq!(dir.join(""), "GB/");
        assert_eq!(dir.join("Tetris.zip"), "GB/Tetris.zip");
        let file = RemoteFile {
            url: Some("smb://nas/games/Other/x.zip".into()),
            ..RemoteFile::at("x.zip")
        };
        assert_eq!(dir.share_path(&file).unwrap(), "Other/x.zip");
        let elsewhere = RemoteFile {
            url: Some("smb://other/games/x.zip".into()),
            ..RemoteFile::at("x.zip")
        };
        assert!(dir.share_path(&elsewhere).is_err());
        let one = SmbTransport {
            target: target("smb://nas/games/GB/Tetris.zip"),
            config: ClientConfig::default(),
            session: Mutex::new(None),
        };
        assert_eq!(one.join(""), "GB/Tetris.zip");
    }

    #[test]
    fn a_version_is_the_size_and_the_write_time() {
        let time = FileTime(133_000_000_000_000_000);
        assert_eq!(version(42, time), "42-133000000000000000");
        assert_ne!(version(42, time), version(43, time));
        assert_ne!(version(42, time), version(42, FileTime(time.0 + 1)));
    }

    fn context(credentials: &str) -> Context {
        let dir = std::env::temp_dir().join(format!("kiln-smb-{}", std::process::id()));
        Context {
            paths: Paths::new(&dir),
            http: reqwest::Client::new(),
            session: None,
            credentials: Arc::new(Credentials::parse(credentials).unwrap()),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// The tests below need a Samba server. Without root:
    ///
    /// ```sh
    /// D=/tmp/ksmb   # short: smbd's sockets live under it
    /// mkdir -p $D/share/sub $D/{private,lock,state,cache,pid,rpc}
    /// echo hello > $D/share/a.txt
    /// head -c 3000000 /dev/urandom > $D/share/sub/big.bin
    /// cat > $D/smb.conf <<EOF
    /// [global]
    /// smb ports = 4455
    /// disable netbios = yes
    /// server role = standalone server
    /// interfaces = lo
    /// bind interfaces only = yes
    /// pid directory = $D/pid
    /// lock directory = $D/lock
    /// state directory = $D/state
    /// cache directory = $D/cache
    /// private dir = $D/private
    /// ncalrpc dir = $D/rpc
    /// log file = $D/log.%m
    /// passdb backend = tdbsam:$D/private/passdb.tdb
    /// map to guest = Bad User
    /// guest account = $USER
    /// [pub]
    /// path = $D/share
    /// guest ok = yes
    /// read only = yes
    /// [priv]
    /// path = $D/share
    /// read only = yes
    /// valid users = $USER
    /// EOF
    /// printf 'kilnpw\nkilnpw\n' | pdbedit -s $D/smb.conf -a -u $USER -t
    /// smbd --foreground --no-process-group -s $D/smb.conf &
    /// KILN_SMB_DIR=$D/share cargo test --target x86_64-unknown-linux-gnu \
    ///     -p kiln --features smb smb::tests -- --ignored
    /// ```
    fn share_dir() -> std::path::PathBuf {
        std::env::var_os("KILN_SMB_DIR")
            .expect("KILN_SMB_DIR names the share's folder")
            .into()
    }

    fn user_login() -> String {
        let user = std::env::var("USER").unwrap();
        format!("[\"smb://127.0.0.1:4455\"]\nuser = \"{user}\"\npassword = \"kilnpw\"\n")
    }

    #[test]
    #[ignore = "needs the Samba server of the comment above"]
    fn lists_and_reads_a_guest_share() {
        let dir = share_dir();
        let ctx = context("");
        runtime().block_on(async {
            let t = open("smb://127.0.0.1:4455/pub/", &ctx).unwrap();
            let mut root = t.list("").await.expect("lists");
            root.sort_by(|a, b| a.path.cmp(&b.path));
            assert_eq!(root.len(), 2);
            assert_eq!(root[0].path, "a.txt");
            assert_eq!(root[0].size, Some(6));
            assert!(root[0].version.is_some());
            assert!(root[1].dir && root[1].path == "sub");
            let sub = t.list("sub/").await.expect("lists");
            assert_eq!(sub.len(), 1);
            assert_eq!(sub[0].path, "sub/big.bin");
            let big = std::fs::read(dir.join("sub/big.bin")).unwrap();
            let progress = Progress::default();
            let range = t
                .read_range(&sub[0], 1_500_000, 1_200_000, &progress)
                .await
                .expect("reads");
            assert_eq!(range, big[1_500_000..2_700_000]);
            assert!(
                t.read_range(&sub[0], 2_999_999, 2, &progress)
                    .await
                    .is_err()
            );
        });
    }

    #[test]
    #[ignore = "needs the Samba server of the comment above"]
    fn downloads_and_resumes_with_a_login() {
        let dir = share_dir();
        let big = std::fs::read(dir.join("sub/big.bin")).unwrap();
        let ctx = context(&user_login());
        let dest = ctx.paths.tmp.join("big.bin");
        runtime().block_on(async {
            let t = open("smb://127.0.0.1:4455/priv/sub/", &ctx).unwrap();
            let files = t.list("").await.expect("lists");
            let file = &files[0];
            let progress = Progress::default();
            let stop = AtomicBool::new(false);
            let ctl = Control {
                progress: &progress,
                stop: &stop,
            };
            let first = t
                .download(file, &dest, Resume::default(), ctl)
                .await
                .expect("downloads");
            assert!(first.restarted);
            assert_eq!(first.version, file.version);
            assert_eq!(std::fs::read(&dest).unwrap(), big);

            // Cut the file and continue it.
            std::fs::write(&dest, &big[..1_000_000]).unwrap();
            let resume = Resume {
                from: 1_000_000,
                version: file.version.clone(),
            };
            let second = t.download(file, &dest, resume, ctl).await.unwrap();
            assert!(!second.restarted);
            assert_eq!(second.bytes, 3_000_000);
            assert_eq!(std::fs::read(&dest).unwrap(), big);

            // Another version starts again from zero.
            std::fs::write(&dest, b"stale").unwrap();
            let resume = Resume {
                from: 5,
                version: Some("0-0".into()),
            };
            let third = t.download(file, &dest, resume, ctl).await.unwrap();
            assert!(third.restarted);
            assert_eq!(std::fs::read(&dest).unwrap(), big);
        });
        std::fs::remove_file(&dest).ok();
    }

    #[test]
    #[ignore = "needs the Samba server of the comment above"]
    fn a_file_root_lists_itself() {
        let ctx = context("");
        runtime().block_on(async {
            let t = open("smb://127.0.0.1:4455/pub/a.txt", &ctx).unwrap();
            let files = t.list("").await.expect("lists");
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path, "");
            assert_eq!(files[0].size, Some(6));
            let progress = Progress::default();
            let all = t.read_range(&files[0], 0, 6, &progress).await.unwrap();
            assert_eq!(all, b"hello\n");
        });
    }

    #[test]
    #[ignore = "needs the Samba server of the comment above"]
    fn an_unknown_user_is_no_guest_session() {
        // Samba's "map to guest = Bad User" answers an unknown user with a
        // guest session.
        let ctx = context("");
        runtime().block_on(async {
            let t = open("smb://nobody-here:x@127.0.0.1:4455/pub/", &ctx).unwrap();
            let err = t.list("").await.unwrap_err();
            assert!(format!("{err:#}").contains("refused"), "{err:#}");
        });
    }

    #[test]
    #[ignore = "needs the Samba server of the comment above"]
    fn a_guest_has_no_private_share() {
        let ctx = context("");
        runtime().block_on(async {
            let t = open("smb://127.0.0.1:4455/priv/", &ctx).unwrap();
            assert!(t.list("").await.is_err());
        });
    }

    #[test]
    #[ignore = "needs the Samba server of the comment above"]
    fn a_wrong_password_is_no_guest_session() {
        let user = std::env::var("USER").unwrap();
        let ctx = context(&format!(
            "[\"smb://127.0.0.1:4455\"]\nuser = \"{user}\"\npassword = \"wrong\"\n"
        ));
        runtime().block_on(async {
            let t = open("smb://127.0.0.1:4455/pub/", &ctx).unwrap();
            let err = t.list("").await.unwrap_err();
            assert!(format!("{err:#}").contains("refused"), "{err:#}");
        });
    }
}
