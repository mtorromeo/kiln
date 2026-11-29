//! The logins of the download sources: `App/Kiln/credentials.toml`.
//!
//! A source's URL may carry a user and a password, but a source file with a
//! password in it can't be shared. The other way is this file, which keeps
//! one table per server:
//!
//! ```toml
//! ["sftp://nas.local"]
//! user = "games"
//! key = "keys/nas"
//!
//! ["webdavs://alice@cloud.example.org"]
//! password = "..."
//! ```
//!
//! A table is named `scheme://[user@]host[:port]`. [`Credentials::login`]
//! takes the URL's own user and password first, then the table that names
//! the user, then the table without a user. Settings sets only the
//! password of the Sync storage ([`set_password`]); Kiln writes nothing
//! else here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use url::Url;

/// The file's name in Kiln's app folder.
pub const FILE: &str = "credentials.toml";

/// Where Kiln keeps the SFTP host keys it has accepted. Kiln accepts a
/// host's key the first time it connects and saves it here; a different key
/// later is an error.
pub fn known_hosts(app_dir: &Path) -> PathBuf {
    app_dir.join("known_hosts")
}

/// What Kiln knows to log in to one server. Every field may be missing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub user: Option<String>,
    pub password: Option<String>,
    /// An SSH private key, relative to `App/Kiln/` (see [`Login::key_path`]).
    pub key: Option<PathBuf>,
    /// The pinned certificate of a server with a self-signed one
    /// (`sha256:<hex>`), or its SSH host key.
    pub fingerprint: Option<String>,
    /// Turns the TLS certificate check off.
    #[serde(default)]
    pub insecure: bool,
}

impl Login {
    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }

    /// The SSH key's file: a relative `key` is under `app_dir`.
    #[cfg_attr(not(feature = "sftp"), allow(dead_code))]
    pub fn key_path(&self, app_dir: &Path) -> Option<PathBuf> {
        self.key.as_ref().map(|k| app_dir.join(k))
    }

    /// Fills the fields this login lacks from `other`.
    fn fill(&mut self, other: &Login) {
        fn take<T: Clone>(mine: &mut Option<T>, theirs: &Option<T>) {
            if mine.is_none() {
                mine.clone_from(theirs);
            }
        }
        take(&mut self.user, &other.user);
        take(&mut self.password, &other.password);
        take(&mut self.key, &other.key);
        take(&mut self.fingerprint, &other.fingerprint);
        self.insecure |= other.insecure;
    }
}

/// The server a table or a URL names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Server {
    scheme: String,
    user: Option<String>,
    host: String,
    port: Option<u16>,
}

impl Server {
    fn of(url: &Url) -> Result<Server> {
        let host = url
            .host_str()
            .with_context(|| format!("{url} names no host"))?;
        let user = url.username();
        Ok(Server {
            scheme: url.scheme().to_owned(),
            user: (!user.is_empty()).then(|| decode(user)),
            host: host.to_ascii_lowercase(),
            port: url.port(),
        })
    }

    /// The same server, for the table `user` names (or none).
    fn same(&self, other: &Server, user: Option<&str>) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.port == other.port
            && other.user.as_deref() == user
    }
}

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
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sets the password of the server of `url` in the file `path`, or takes
/// it out when `password` is empty. The table of that server keeps its
/// other keys. The rest of the file stays as it is, byte for byte.
pub fn set_password(path: &Path, url: &str, password: &str) -> Result<()> {
    let url = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
    let server = Server::of(&url)?;
    let mut name = format!("{}://", server.scheme);
    if !url.username().is_empty() {
        name.push_str(url.username());
        name.push('@');
    }
    name.push_str(&server.host);
    if let Some(port) = server.port {
        name.push_str(&format!(":{port}"));
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let header = format!("[{}]", quote(&name));
    let mut kept = String::new();
    let mut table = String::new();
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            inside = trimmed == header;
        }
        if inside {
            table.push_str(line);
        } else {
            kept.push_str(line);
        }
    }
    let old: toml::Table = toml::from_str(&table).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    if let Some(toml::Value::Table(fields)) = old.get(&name) {
        for (key, value) in fields {
            let value = match value {
                toml::Value::String(v) => quote(v),
                toml::Value::Boolean(v) => v.to_string(),
                toml::Value::Integer(v) => v.to_string(),
                _ => continue,
            };
            if key != "password" {
                lines.push(format!("{key} = {value}"));
            }
        }
    }
    if !password.is_empty() {
        lines.push(format!("password = {}", quote(password)));
    }
    if !lines.is_empty() {
        if !kept.is_empty() && !kept.ends_with('\n') {
            kept.push('\n');
        }
        kept.push_str(&format!("{header}\n{}\n", lines.join("\n")));
    }
    Credentials::parse(&kept).context("the new credentials.toml does not read back")?;
    crate::fsutil::write_atomic(path, kept.as_bytes())
}

/// `s` as a TOML basic string.
fn quote(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The parsed file.
#[derive(Debug, Default)]
pub struct Credentials {
    tables: Vec<(Server, Login)>,
}

impl Credentials {
    /// Parses the text of `credentials.toml`.
    pub fn parse(text: &str) -> Result<Credentials> {
        let doc: toml::Table = toml::from_str(text).context("reading the TOML")?;
        let mut tables = Vec::new();
        for (name, value) in doc {
            let url = Url::parse(&name).with_context(|| format!("table {name:?}"))?;
            if !matches!(url.path(), "" | "/") || url.query().is_some() || url.password().is_some()
            {
                bail!("table {name:?} must be scheme://[user@]host[:port]");
            }
            let login: Login = value
                .try_into()
                .with_context(|| format!("table {name:?}"))?;
            tables.push((Server::of(&url)?, login));
        }
        Ok(Credentials { tables })
    }

    /// Reads `path`. A missing file has no logins; a file that does not
    /// parse is logged and has none either.
    pub fn load(path: &Path) -> Credentials {
        match std::fs::read_to_string(path) {
            Ok(text) => Credentials::parse(&text).unwrap_or_else(|e| {
                tracing::warn!("{}: {e:#}", path.display());
                Credentials::default()
            }),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("{}: {e}", path.display());
                }
                Credentials::default()
            }
        }
    }

    /// The login for `url`: its own user and password, then the table that
    /// names the user, then the table without a user. A user that only
    /// the table without a user gives also picks the table with that user.
    pub fn login(&self, url: &str) -> Result<Login> {
        let url = Url::parse(url).with_context(|| format!("reading {url:?}"))?;
        let server = Server::of(&url)?;
        let mut login = Login {
            user: server.user.clone(),
            password: url.password().map(decode),
            ..Login::default()
        };
        let table = |user: Option<&str>| {
            self.tables
                .iter()
                .find(|(s, _)| server.same(s, user))
                .map(|(_, l)| l)
        };
        if let Some(user) = login.user.clone()
            && let Some(t) = table(Some(&user))
        {
            login.fill(t);
        }
        if let Some(t) = table(None) {
            let had_user = login.user.is_some();
            login.fill(t);
            if !had_user
                && let Some(user) = login.user.clone()
                && let Some(t) = table(Some(&user))
            {
                login.fill(t);
            }
        }
        Ok(login)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE_TEXT: &str = r#"
        ["sftp://nas.local"]
        user = "games"
        key = "keys/nas"

        ["sftp://games@nas.local"]
        fingerprint = "SHA256:abc"

        ["webdavs://alice@cloud.example.org"]
        password = "secret"

        ["webdavs://cloud.example.org"]
        user = "bob"
        password = "bobs"

        ["ftps://nas.local:2121"]
        user = "games"
        password = "pw"
        fingerprint = "sha256:3f0a"
        insecure = true
    "#;

    fn creds() -> Credentials {
        Credentials::parse(FILE_TEXT).expect("parses")
    }

    #[test]
    fn the_url_comes_first() {
        let l = creds()
            .login("webdavs://alice:own%20pw@cloud.example.org/roms/")
            .unwrap();
        assert_eq!(l.user.as_deref(), Some("alice"));
        assert_eq!(l.password.as_deref(), Some("own pw"));
    }

    #[test]
    fn then_the_table_with_the_user_then_without() {
        let c = creds();
        let alice = c.login("webdavs://alice@cloud.example.org/roms/").unwrap();
        assert_eq!(alice.password.as_deref(), Some("secret"));
        // No user in the URL: the table without a user names bob.
        let anon = c.login("webdavs://cloud.example.org/roms/").unwrap();
        assert_eq!(anon.user.as_deref(), Some("bob"));
        assert_eq!(anon.password.as_deref(), Some("bobs"));
        // Another user gets the password of the table without a user.
        let carol = c.login("webdavs://carol@cloud.example.org/").unwrap();
        assert_eq!(carol.user.as_deref(), Some("carol"));
        assert_eq!(carol.password.as_deref(), Some("bobs"));
    }

    #[test]
    fn a_user_from_the_table_picks_its_own_table() {
        let l = creds().login("sftp://nas.local/games/").unwrap();
        assert_eq!(l.user.as_deref(), Some("games"));
        assert_eq!(l.key.as_deref(), Some(Path::new("keys/nas")));
        assert_eq!(l.fingerprint.as_deref(), Some("SHA256:abc"));
        assert_eq!(
            l.key_path(Path::new("/mnt/SDCARD/App/Kiln")),
            Some(PathBuf::from("/mnt/SDCARD/App/Kiln/keys/nas"))
        );
    }

    #[test]
    fn ports_and_schemes_must_match() {
        let c = creds();
        let l = c.login("ftps://NAS.local:2121/roms/").unwrap();
        assert_eq!(l.user.as_deref(), Some("games"));
        assert!(l.insecure);
        assert_eq!(c.login("ftps://nas.local/roms/").unwrap(), Login::default());
        assert_eq!(c.login("ftp://nas.local:2121/").unwrap(), Login::default());
    }

    #[test]
    fn refuses_bad_tables() {
        for bad in [
            "[\"sftp://nas.local/path\"]\nuser = \"x\"",
            "[\"sftp://u:p@nas.local\"]\nuser = \"x\"",
            "[\"sftp://nas.local\"]\ncolour = \"red\"",
            "[\"not a url\"]\nuser = \"x\"",
            "[\"sftp://nas.local\"]\ninsecure = \"yes\"",
        ] {
            assert!(Credentials::parse(bad).is_err(), "{bad} must be refused");
        }
        assert!(Credentials::parse("").is_ok_and(|c| c.tables.is_empty()));
    }

    #[test]
    fn a_missing_file_has_no_logins() {
        let c = Credentials::load(Path::new("/no/such/credentials.toml"));
        assert!(c.tables.is_empty());
        assert_eq!(
            known_hosts(Path::new("/k")),
            PathBuf::from("/k/known_hosts")
        );
    }

    #[test]
    fn sets_the_password_of_one_server() {
        let dir = std::env::temp_dir().join(format!("kiln-test-cred-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let other = "# my servers\n[\"sftp://nas.local\"]\nuser = \"games\"\n";
        let mine =
            "[\"webdav://kiln@nas.local:8080\"]\nfingerprint = \"sha256:00\"\npassword = \"old\"\n";
        std::fs::write(&file, format!("{other}{mine}")).unwrap();
        let url = "webdav://kiln@nas.local:8080/saves/";
        set_password(&file, url, "new \"pass\"\\").unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with(other), "{text}");
        let login = Credentials::parse(&text).unwrap().login(url).unwrap();
        assert_eq!(login.password.as_deref(), Some("new \"pass\"\\"));
        assert_eq!(login.fingerprint.as_deref(), Some("sha256:00"));
        set_password(&file, url, "").unwrap();
        let login = Credentials::load(&file).login(url).unwrap();
        assert_eq!(login.password, None);
        assert_eq!(login.fingerprint.as_deref(), Some("sha256:00"));
        set_password(&file, "smb://box/share/", "pw").unwrap();
        let login = Credentials::load(&file).login("smb://box/share/").unwrap();
        assert_eq!(login.password.as_deref(), Some("pw"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
