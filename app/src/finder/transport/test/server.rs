//! The transports against real servers, which `app/tools/test-servers.sh`
//! starts in containers: Samba, Apache's WebDAV, rclone's WebDAV and FTP,
//! nginx, vsftpd, ProFTPD and OpenSSH. The tests of each transport's own
//! module talk to servers written for the test, which answer as the
//! client expects; these find what real servers do otherwise.
//!
//! Every test is ignored, and fails when the variables of the script are
//! missing. From `kiln/`:
//!
//! ```sh
//! app/tools/test-servers.sh cargo test -p kiln --target x86_64-unknown-linux-gnu \
//!     --no-default-features --features rg35xxsp -- --ignored test::server::
//! ```
//!
//! The servers serve `testdata/servers/files/`, plus `sub/big.bin`, under
//! `$KILN_TEST_DIR/files/`. The login is `kiln`, password `kilnpw`. The
//! FTP servers write as `rw`, with the same password.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::finder::model::credentials::Credentials;
use crate::finder::model::paths::Paths;
use crate::finder::opener;
use crate::finder::transport::{Context, Control, Progress, RemoteFile, Resume, Transport};

/// A variable that the script sets.
fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} is not set: run this test through app/tools/test-servers.sh")
    })
}

/// The tree that every server serves.
fn files() -> PathBuf {
    PathBuf::from(var("KILN_TEST_DIR")).join("files")
}

/// A new name for the files of one test, so that tests and runs on the same
/// servers never meet.
fn unique(what: &str) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "kiln-{what}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// A context with its own empty app folder, which the script removes, and
/// `credentials` as the content of `credentials.toml`.
fn context(credentials: &str) -> Context {
    let dir = PathBuf::from(var("KILN_TEST_DIR"))
        .join("clients")
        .join(unique("client"));
    std::fs::create_dir_all(&dir).unwrap();
    Context {
        paths: Paths::new(&dir),
        http: reqwest::Client::new(),
        session: None,
        credentials: Arc::new(Credentials::parse(credentials).unwrap()),
    }
}

/// The servers' login for the URLs under `base`, with `extra` lines.
fn login(base: &str, extra: &str) -> String {
    format!("[\"{base}\"]\nuser = \"kiln\"\npassword = \"kilnpw\"\n{extra}\n")
}

fn run<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

fn open(url: &str, ctx: &Context) -> Box<dyn Transport> {
    opener::open(url, ctx).unwrap_or_else(|e| panic!("opening {url}: {e:#}"))
}

/// The listing of `dir`, sorted by path.
async fn list(t: &dyn Transport, dir: &str) -> Vec<RemoteFile> {
    let mut files = t
        .list(dir)
        .await
        .unwrap_or_else(|e| panic!("listing {dir:?}: {e:#}"));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// The paths, sizes and kinds of `files`.
fn summary(files: &[RemoteFile]) -> Vec<(&str, Option<u64>, bool)> {
    files
        .iter()
        .map(|f| (f.path.as_str(), if f.dir { None } else { f.size }, f.dir))
        .collect()
}

/// The root, a folder with names to escape, and `sub/`. With `versions`,
/// every file has a version in the listing.
async fn lists_the_tree(t: &dyn Transport, versions: bool) {
    let root = list(t, "").await;
    assert_eq!(
        summary(&root),
        [
            ("Odd Names", None, true),
            ("a.txt", Some(6), false),
            ("sub", None, true)
        ]
    );
    let odd = list(t, "Odd Names/").await;
    assert_eq!(
        summary(&odd),
        [
            ("Odd Names/100% done.gb", Some(5), false),
            ("Odd Names/Tom & Jerry #50.gb", Some(4), false),
            ("Odd Names/Ünïcode ゲーム.gb", Some(8), false),
        ]
    );
    let sub = list(t, "sub/").await;
    assert_eq!(
        summary(&sub),
        [
            ("sub/big.bin", Some(3_000_000), false),
            ("sub/inner.txt", Some(6), false)
        ]
    );
    if versions {
        for f in root.iter().chain(&odd).chain(&sub).filter(|f| !f.dir) {
            assert!(f.version.is_some(), "{} has no version", f.path);
        }
    }
}

/// A range in the middle of a large file, a whole file with a name to
/// escape, and a range past the end, which is an error.
async fn reads_ranges(t: &dyn Transport) {
    let progress = Progress::default();
    let sub = list(t, "sub/").await;
    let big = std::fs::read(files().join("sub/big.bin")).unwrap();
    let range = t
        .read_range(&sub[0], 1_500_000, 1_200_000, &progress)
        .await
        .unwrap_or_else(|e| panic!("reading a range: {e:#}"));
    assert!(
        range == big[1_500_000..2_700_000],
        "the range has other bytes"
    );
    let odd = list(t, "Odd Names/").await;
    let all = t.read_range(&odd[1], 0, 4, &progress).await.unwrap();
    assert_eq!(all, b"tom\n");
    let past = t.read_range(&sub[0], 2_999_999, 2, &progress).await;
    assert!(
        past.is_err(),
        "a range past the end gave {:?}",
        past.map(|b| b.len())
    );
}

/// A whole download, one that continues a cut file, and one that starts
/// again because the file has another version than the partial one.
async fn downloads_and_resumes(t: &dyn Transport, ctx: &Context) {
    let sub = list(t, "sub/").await;
    let file = &sub[0];
    let big = std::fs::read(files().join("sub/big.bin")).unwrap();
    std::fs::create_dir_all(&ctx.paths.tmp).unwrap();
    let dest = ctx.paths.tmp.join("big.bin");
    let progress = Progress::default();
    let stop = AtomicBool::new(false);
    let ctl = Control {
        progress: &progress,
        stop: &stop,
    };
    let first = t
        .download(file, &dest, Resume::default(), ctl)
        .await
        .unwrap_or_else(|e| panic!("downloading: {e:#}"));
    assert!(first.restarted);
    assert_eq!(first.bytes, 3_000_000);
    assert!(
        first.version.is_some(),
        "a download gives the file's version"
    );
    if file.version.is_some() {
        assert_eq!(first.version, file.version);
    }
    assert!(
        std::fs::read(&dest).unwrap() == big,
        "the download has other bytes"
    );

    std::fs::write(&dest, &big[..1_000_000]).unwrap();
    let resume = Resume {
        from: 1_000_000,
        version: first.version.clone(),
    };
    let second = t
        .download(file, &dest, resume, ctl)
        .await
        .unwrap_or_else(|e| panic!("resuming: {e:#}"));
    assert!(!second.restarted, "the download continues the cut file");
    assert_eq!(second.bytes, 3_000_000);
    assert!(
        std::fs::read(&dest).unwrap() == big,
        "the resumed download has other bytes"
    );

    std::fs::write(&dest, b"stale").unwrap();
    let resume = Resume {
        from: 5,
        version: Some("another version".into()),
    };
    let third = t.download(file, &dest, resume, ctl).await.unwrap();
    assert!(third.restarted, "another version starts again from zero");
    assert!(std::fs::read(&dest).unwrap() == big);
}

/// A root URL that names `a.txt` lists that one file with an empty path.
async fn a_file_root_lists_itself(t: &dyn Transport) {
    let files = list(t, "").await;
    assert_eq!(summary(&files), [("", Some(6), false)]);
    let progress = Progress::default();
    let all = t.read_range(&files[0], 0, 6, &progress).await.unwrap();
    assert_eq!(all, b"hello\n");
}

/// The error of listing the root, which must fail.
async fn refused(t: &dyn Transport) -> String {
    match t.list("").await {
        Ok(files) => panic!("the server listed {files:?}"),
        Err(e) => format!("{e:#}"),
    }
}

/// Every check that reads, on the folder `url` of a server that gives
/// versions in its listings when `versions`.
fn reads_the_tree(url: &str, credentials: &str, versions: bool) {
    let ctx = context(credentials);
    let t = open(url, &ctx);
    run(async {
        lists_the_tree(&*t, versions).await;
        reads_ranges(&*t).await;
        downloads_and_resumes(&*t, &ctx).await;
    });
}

/// Writes a new file in folders that do not exist yet on the share `url`,
/// replaces it at its version, refuses a write at an old version or over a
/// file expected to be absent, and deletes the file twice.
#[cfg(any(feature = "webdav", feature = "smb", feature = "ftp", feature = "sftp"))]
fn writes_renames_and_deletes(url: &str, credentials: &str) {
    use crate::finder::transport::share::{Changed, Expect};

    let ctx = context(credentials);
    let share = opener::open_share(url, &ctx).unwrap_or_else(|e| panic!("opening {url}: {e:#}"));
    let dir = format!("{}/Saves/gba/", unique("share"));
    let path = format!("{dir}Game #1.srm");
    run(async {
        assert_eq!(share.version(&path).await.unwrap(), None);
        let first = share.put(&path, b"one", Expect::Absent).await.unwrap();
        assert_eq!(share.version(&path).await.unwrap().as_ref(), Some(&first));
        let listed = share.list(&dir).await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        // vsftpd's listing has no versions.
        if listed[0].version.is_some() {
            assert_eq!(listed[0].version.as_ref(), Some(&first));
        }

        let err = share.put(&path, b"two", Expect::Absent).await.unwrap_err();
        assert!(err.is::<Changed>(), "{err:#}");
        let second = share
            .put(&path, b"two", Expect::Version(first.clone()))
            .await
            .unwrap();
        // A file of the same size has a version of its own, also in the
        // same second.
        assert_ne!(second, first);
        let err = share
            .put(&path, b"third", Expect::Version(first))
            .await
            .unwrap_err();
        assert!(err.is::<Changed>(), "{err:#}");
        let stat = share.stat(&path).await.unwrap().expect("stat");
        assert_eq!(
            (stat.version.as_str(), stat.size),
            (second.as_str(), Some(3))
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let time = stat.time.expect("time");
        assert!(
            time.abs_diff(now) < 600,
            "the file's time {time}, now {now}"
        );
        let listed = share.list(&dir).await.unwrap();
        assert_eq!(listed.len(), 1, "a temporary file is left: {listed:?}");
        assert_eq!(share.version(&path).await.unwrap().as_ref(), Some(&second));
        let progress = Progress::default();
        let data = share.read_range(&listed[0], 0, 3, &progress).await.unwrap();
        assert_eq!(data, b"two");

        share.delete(&path).await.unwrap();
        assert_eq!(share.version(&path).await.unwrap(), None);
        share.delete(&path).await.unwrap();
    });
}

/// A pin that no certificate or host key has.
#[cfg(any(feature = "http", feature = "webdav", feature = "ftp"))]
const WRONG_PIN: &str = "sha256:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF";

/// The pin of `testdata/servers/tls/cert.pem`.
#[cfg(any(feature = "http", feature = "webdav", feature = "ftp"))]
use crate::finder::transport::tls::tests::FINGERPRINT;

/// With the pin of the test certificate the TLS URL `url` reads; without
/// one, or with another, it is refused.
#[cfg(any(feature = "http", feature = "webdav", feature = "ftp"))]
fn pins_the_certificate(base: &str, url: &str, versions: bool) {
    reads_the_tree(
        url,
        &login(base, &format!("fingerprint = \"{FINGERPRINT}\"")),
        versions,
    );
    for extra in ["", &format!("fingerprint = \"{WRONG_PIN}\"")] {
        let ctx = context(&login(base, extra));
        let t = open(url, &ctx);
        run(refused(&*t));
    }
}

#[cfg(feature = "smb")]
mod samba {
    use super::*;

    fn base() -> String {
        var("KILN_TEST_SMB")
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_a_guest_share() {
        reads_the_tree(&format!("{}/pub/", base()), "", true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_a_share_with_a_login() {
        reads_the_tree(&format!("{}/priv/", base()), &login(&base(), ""), true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn a_file_root_lists_itself() {
        let ctx = context("");
        let t = open(&format!("{}/pub/a.txt", base()), &ctx);
        run(super::a_file_root_lists_itself(&*t));
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn an_unknown_user_is_no_guest_session() {
        // Samba's "map to guest = Bad User" answers an unknown user with a
        // guest session.
        let ctx = context("");
        let url = base().replace("smb://", "smb://nobody-here:x@") + "/pub/";
        let err = run(refused(&*open(&url, &ctx)));
        assert!(err.contains("refused"), "{err}");
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn a_guest_has_no_private_share() {
        let ctx = context("");
        run(refused(&*open(&format!("{}/priv/", base()), &ctx)));
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn a_wrong_password_is_no_guest_session() {
        let ctx = context(&format!(
            "[\"{}\"]\nuser = \"kiln\"\npassword = \"wrong\"\n",
            base()
        ));
        let err = run(refused(&*open(&format!("{}/pub/", base()), &ctx)));
        assert!(err.contains("refused"), "{err}");
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes() {
        super::writes_renames_and_deletes(&format!("{}/rw/", base()), &login(&base(), ""));
    }
}

#[cfg(feature = "webdav")]
mod apache {
    use super::*;

    fn base() -> String {
        var("KILN_TEST_WEBDAV")
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_a_folder() {
        reads_the_tree(&format!("{}/dav/", base()), "", true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn a_file_root_lists_itself() {
        let ctx = context("");
        let t = open(&format!("{}/dav/a.txt", base()), &ctx);
        run(super::a_file_root_lists_itself(&*t));
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_a_folder_with_a_login() {
        reads_the_tree(&format!("{}/auth/", base()), &login(&base(), ""), true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn refuses_no_login_and_a_wrong_password() {
        let url = format!("{}/auth/", base());
        run(refused(&*open(&url, &context(""))));
        let wrong = format!("[\"{}\"]\nuser = \"kiln\"\npassword = \"wrong\"\n", base());
        run(refused(&*open(&url, &context(&wrong))));
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn pins_the_certificate() {
        let base = var("KILN_TEST_WEBDAVS");
        super::pins_the_certificate(&base, &format!("{base}/auth/"), true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes() {
        super::writes_renames_and_deletes(&format!("{}/rw/", base()), "");
    }
}

/// `rclone serve webdav` ignores If-Match and writes a PUT in place.
#[cfg(feature = "webdav")]
mod rclone {
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes() {
        super::writes_renames_and_deletes(&format!("{}/", super::var("KILN_TEST_RCLONE")), "");
    }
}

#[cfg(feature = "http")]
mod nginx {
    use super::*;

    fn base() -> String {
        var("KILN_TEST_HTTP")
    }

    /// nginx's autoindex pages give no versions; a download gets the ETag.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_an_autoindex() {
        reads_the_tree(&format!("{}/", base()), "", false);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn a_file_root_lists_itself() {
        let ctx = context("");
        let t = open(&format!("{}/a.txt", base()), &ctx);
        run(super::a_file_root_lists_itself(&*t));
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn pins_the_certificate() {
        let base = var("KILN_TEST_HTTPS");
        let ctx = context(&login(&base, &format!("fingerprint = \"{FINGERPRINT}\"")));
        let t = open(&format!("{base}/"), &ctx);
        run(async {
            lists_the_tree(&*t, false).await;
            reads_ranges(&*t).await;
        });
        for extra in ["", &format!("fingerprint = \"{WRONG_PIN}\"")] {
            let ctx = context(&login(&base, extra));
            run(refused(&*open(&format!("{base}/"), &ctx)));
        }
    }
}

#[cfg(feature = "ftp")]
mod ftp {
    use super::*;

    fn vsftpd() -> String {
        var("KILN_TEST_VSFTPD")
    }

    fn proftpd() -> String {
        var("KILN_TEST_PROFTPD")
    }

    /// vsftpd has no `MLSD`: Kiln lists with `LIST`, whose times it does
    /// not read, and a download gets the version from `MDTM`.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_vsftpd() {
        reads_the_tree(&format!("{}/", vsftpd()), &login(&vsftpd(), ""), false);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn a_file_root_lists_itself_on_vsftpd() {
        let ctx = context(&login(&vsftpd(), ""));
        let t = open(&format!("{}/a.txt", vsftpd()), &ctx);
        run(super::a_file_root_lists_itself(&*t));
    }

    /// ProFTPD lists with `MLSD`, which gives the versions.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_proftpd() {
        reads_the_tree(&format!("{}/", proftpd()), &login(&proftpd(), ""), true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn refuses_a_wrong_password() {
        for base in [vsftpd(), proftpd()] {
            let wrong = format!("[\"{base}\"]\nuser = \"kiln\"\npassword = \"wrong\"\n");
            run(refused(&*open(&format!("{base}/"), &context(&wrong))));
        }
    }

    /// The login of the user that writes, in its home.
    fn writer(base: &str) -> String {
        format!("[\"{base}\"]\nuser = \"rw\"\npassword = \"kilnpw\"\n")
    }

    /// vsftpd's `RNTO` replaces a file, and `MDTM` sets a time.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes_on_vsftpd() {
        super::writes_renames_and_deletes(&format!("{}/", vsftpd()), &writer(&vsftpd()));
    }

    /// ProFTPD's `RNTO` does not replace a file, and `MFMT` sets a time.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes_on_proftpd() {
        super::writes_renames_and_deletes(&format!("{}/", proftpd()), &writer(&proftpd()));
    }

    /// rclone's server answers 450 to `MDTM` for a file that is not there.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes_on_rclone() {
        let base = var("KILN_TEST_RCLONEFTP");
        super::writes_renames_and_deletes(&format!("{base}/"), &writer(&base));
    }

    /// ProFTPD takes `AUTH TLS` on the same port.
    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn pins_the_certificate() {
        let base = proftpd().replace("ftp://", "ftps://");
        super::pins_the_certificate(&base, &format!("{base}/"), true);
    }
}

#[cfg(feature = "sftp")]
mod openssh {
    use super::*;

    /// `testdata/servers/ssh/host_ed25519`, as `ssh-keygen -l` prints it.
    const HOST_KEY: &str = "SHA256:iIdK9NkaiVhlLRu8IU+3y4c0c+yHk++qGMshM/R67MM";

    fn base() -> String {
        var("KILN_TEST_SFTP")
    }

    fn url() -> String {
        format!("{}/srv/files/", base())
    }

    fn testdata(file: &str) -> PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata/servers/ssh")
            .join(file)
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_with_a_password_and_saves_the_host_key() {
        let credentials = login(&base(), "");
        reads_the_tree(&url(), &credentials, true);
        let ctx = context(&credentials);
        run(lists_the_tree(&*open(&url(), &ctx), true));
        let saved = std::fs::read_to_string(ctx.paths.app_dir.join("known_hosts")).unwrap();
        let public = std::fs::read_to_string(testdata("host_ed25519.pub")).unwrap();
        let key = public.split_whitespace().nth(1).unwrap();
        assert!(saved.contains(key), "known_hosts has {saved:?}");
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn reads_with_a_key() {
        let ctx = context("");
        // OpenSSH's own client refuses a key file that others can read;
        // Kiln reads it as it is.
        let key = ctx.paths.app_dir.join("id_ed25519");
        std::fs::copy(testdata("client_ed25519"), &key).unwrap();
        let credentials = format!(
            "[\"{}\"]\nuser = \"kiln\"\nkey = \"{}\"\nfingerprint = \"{HOST_KEY}\"\n",
            base(),
            key.display()
        );
        reads_the_tree(&url(), &credentials, true);
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn writes_renames_and_deletes() {
        super::writes_renames_and_deletes(&format!("{}/srv/rw/", base()), &login(&base(), ""));
    }

    #[test]
    #[ignore = "needs the servers of app/tools/test-servers.sh"]
    fn refuses_a_wrong_password_and_another_host_key() {
        let wrong = format!("[\"{}\"]\nuser = \"kiln\"\npassword = \"wrong\"\n", base());
        run(refused(&*open(&url(), &context(&wrong))));
        let other = login(
            &base(),
            "fingerprint = \"SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"",
        );
        run(refused(&*open(&url(), &context(&other))));
    }
}
