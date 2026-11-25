//! Updates of Kiln from the releases of its GitHub repository.
//!
//! A release has one zip per system, named by [`asset_name`]. Its folders
//! are those of the SD card (`tools/package.sh`): the user installs Kiln by
//! extracting it at the root of the card. Kiln's files are in
//! [`os::APP_IN_ZIP`](crate::os::APP_IN_ZIP). A release may lack the zip of a
//! system whose build it did not change; that system skips the release. The
//! thread asks GitHub's API for the recent releases, downloads the zip of the
//! newest one that has this system's zip into Kiln's folder and writes each
//! file as `<name>.new` before it renames them all over the old ones. The
//! binary keeps running from the old file until Kiln exits.
//!
//! A zip may have [`PRE_UPDATE_SCRIPT`] at its root, for a release that
//! needs more than new files, such as one whose zip has other folders than
//! this updater expects. The name and place stay the same in every release,
//! so that any updater finds it. No release has one yet. After the download
//! Kiln extracts the whole zip into `update.d/` of its folder and runs the
//! script before it puts any file in place ([`install_zip`]). The exit
//! status says what happens next:
//! - 0: Kiln puts the files of the zip in place as usual.
//! - 3: the script has installed the update itself. Kiln puts no file in
//!   place and starts again.
//! - any other status: the update fails, and Kiln changes no file.
//!
//! The script runs with `sh` in Kiln's folder, with its output in Kiln's
//! log and these variables: `KILN_VERSION` (the running version),
//! `KILN_UPDATE_VERSION` (the new one), `KILN_SYSTEM`, `KILN_APP_DIR`,
//! `KILN_CARD` (the root of the SD card, empty when Kiln's folder is not
//! where the zip puts it), `KILN_UPDATE_ZIP`, `KILN_UPDATE_DIR` (the
//! extracted zip) and `LANG=en_US.UTF-8`, because the RG35XXSP's programs
//! write Chinese without it. Kiln kills the script and the programs it
//! started after [`PRE_UPDATE_TIMEOUT`], and the update fails. A user who
//! extracts the zip by hand runs no script.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use kiln_slintui::Waker;
use serde::{Deserialize, Serialize};

/// The newest releases, so that a release without this system's zip does
/// not hide an older one that has it.
const RELEASES: &str = "https://api.github.com/repos/mtorromeo/kiln/releases?per_page=30";
const USER_AGENT: &str = concat!("kiln/", env!("CARGO_PKG_VERSION"));
/// The system this build runs on. Each release has one zip per system.
pub const SYSTEM: &str = crate::os::SYSTEM;
/// The binary, which every release has in Kiln's folder of its zip.
const BINARY: &str = "kiln";
/// The script at the root of a release zip that Kiln runs before it puts
/// the files in place.
const PRE_UPDATE_SCRIPT: &str = "kiln-update.sh";
/// The folder of Kiln's folder where the zip is extracted for the script.
const PRE_UPDATE_DIR: &str = "update.d";
/// Exit status of a script that has installed the update itself.
const PRE_UPDATE_INSTALLED: i32 = 3;
/// Time for the script, after which Kiln kills it.
const PRE_UPDATE_TIMEOUT: Duration = Duration::from_secs(300);
/// Kiln checks by itself at most this often.
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Time for the whole answer of GitHub's API.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// Progress events while downloading come at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Free space kept on the SD card beyond the zip and its files.
const SPARE: u64 = 16 * 1024 * 1024;

/// A version as `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// Reads `1.2.3` or `v1.2.3`. A missing minor or patch number is 0.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.');
        let mut next = || -> Option<u32> {
            match parts.next() {
                Some(p) => p.parse().ok(),
                None => Some(0),
            }
        };
        let v = Version(next()?, next()?, next()?);
        parts.next().is_none().then_some(v)
    }

    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the package version is x.y.z")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A release newer than the running Kiln.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub url: String,
    /// The size of the zip in bytes.
    pub size: u64,
}

/// The zip of `tag` for this system.
fn asset_name(tag: &str) -> String {
    format!("kiln-{SYSTEM}-{tag}.zip")
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// The newest release in an answer of `releases`, if it is newer than
/// `current` and has this system's zip. A release without that zip, or
/// with a tag that is not a version, is skipped.
fn newer_release(json: &[u8], current: Version) -> anyhow::Result<Option<Release>> {
    let releases: Vec<GithubRelease> =
        serde_json::from_slice(json).context("reading the releases")?;
    Ok(releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let version = Version::parse(&r.tag_name)?;
            if version <= current {
                return None;
            }
            let name = asset_name(&r.tag_name);
            let asset = r.assets.into_iter().find(|a| a.name == name)?;
            Some(Release {
                version,
                url: asset.browser_download_url,
                size: asset.size,
            })
        })
        .max_by_key(|r| r.version))
}

/// `update.json`: the last check that reached GitHub, and the newer
/// release it found.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    /// Seconds since the Unix epoch.
    last_check: u64,
    #[serde(default)]
    release: Option<SavedRelease>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedRelease {
    version: String,
    url: String,
    size: u64,
}

fn load_state(state_file: &Path) -> Option<State> {
    let data = fs::read(state_file).ok()?;
    serde_json::from_slice(&data).ok()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether a check by itself is due. A last check in the future means that
/// the clock went back, so a check is due then too.
fn due_at(last: Option<u64>, now: u64) -> bool {
    match last {
        None => true,
        Some(last) => now < last || now - last >= CHECK_EVERY.as_secs(),
    }
}

/// Whether a check by itself is due, from the time in `state_file`.
pub fn due(state_file: &Path) -> bool {
    due_at(load_state(state_file).map(|s| s.last_check), now_secs())
}

/// The release that the last check found, if it is still newer than
/// `current`. Kiln starts again after every game, and this keeps the
/// update on show until it is installed.
pub fn saved_release(state_file: &Path, current: Version) -> Option<Release> {
    let saved = load_state(state_file)?.release?;
    let version = Version::parse(&saved.version)?;
    (version > current).then_some(Release {
        version,
        url: saved.url,
        size: saved.size,
    })
}

fn save_checked(state_file: &Path, found: Option<&Release>) {
    let state = State {
        last_check: now_secs(),
        release: found.map(|r| SavedRelease {
            version: r.version.to_string(),
            url: r.url.clone(),
            size: r.size,
        }),
    };
    let result = serde_json::to_vec(&state)
        .map_err(anyhow::Error::from)
        .and_then(|data| crate::fsutil::write_atomic(state_file, &data));
    if let Err(e) = result {
        tracing::warn!("{}: {e:#}", state_file.display());
    }
}

pub enum Command {
    Check,
    Install(Release),
}

#[derive(Debug)]
pub enum Event {
    /// The answer to [`Command::Check`]: a newer release, or none.
    Checked(Result<Option<Release>, String>),
    /// Bytes of the zip downloaded, out of its size.
    Progress(u64, u64),
    /// The new files are in place. `true` when a file of `home/` changed,
    /// so the wrappers have to be mounted again.
    Installed(Result<bool, String>),
}

pub struct Updater {
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Event>,
}

impl Updater {
    /// Starts the thread. `app_dir` is `App/Kiln/`.
    pub fn spawn(app_dir: PathBuf, waker: Arc<Waker>) -> io::Result<Self> {
        let (tx, commands) = mpsc::channel::<Command>();
        let (events, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        tracing::warn!("update thread: {e}");
                        return;
                    }
                };
                let http = reqwest::Client::builder()
                    .user_agent(USER_AGENT)
                    .connect_timeout(Duration::from_secs(15))
                    .build();
                let send = |e: Event| {
                    let ok = events.send(e).is_ok();
                    waker.notify();
                    ok
                };
                while let Ok(command) = commands.recv() {
                    let http = match &http {
                        Ok(h) => h,
                        Err(e) => {
                            let e = format!("HTTP client: {e}");
                            let event = match command {
                                Command::Check => Event::Checked(Err(e)),
                                Command::Install(_) => Event::Installed(Err(e)),
                            };
                            send(event);
                            continue;
                        }
                    };
                    let event = match command {
                        Command::Check => {
                            let result = rt.block_on(check(http, &releases_url(&app_dir)));
                            if let Ok(found) = &result {
                                save_checked(&app_dir.join("update.json"), found.as_ref());
                            }
                            Event::Checked(result.map_err(|e| format!("{e:#}")))
                        }
                        Command::Install(release) => {
                            let progress = |done, total| {
                                send(Event::Progress(done, total));
                            };
                            let result = install(&rt, http, &release, &app_dir, progress);
                            Event::Installed(result.map_err(|e| format!("{e:#}")))
                        }
                    };
                    if !send(event) {
                        break;
                    }
                }
            })?;
        Ok(Self { tx, rx })
    }

    pub fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }

    pub fn drain(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }
}

/// The address of the release list. A `debug-state` build reads it from
/// the file `update-url` in `app_dir` when that file exists, to test an
/// update against a server on the local network.
#[cfg_attr(not(feature = "debug-state"), allow(unused_variables))]
fn releases_url(app_dir: &Path) -> String {
    #[cfg(feature = "debug-state")]
    if let Ok(url) = fs::read_to_string(app_dir.join("update-url")) {
        let url = url.trim();
        if !url.is_empty() {
            tracing::info!("releases from {url}");
            return url.to_owned();
        }
    }
    RELEASES.to_owned()
}

async fn check(http: &reqwest::Client, url: &str) -> anyhow::Result<Option<Release>> {
    let resp = http
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(CHECK_TIMEOUT)
        .send()
        .await?;
    // A repository without releases answers 404.
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let resp = resp.error_for_status()?;
    let body = resp.bytes().await?;
    newer_release(&body, Version::current())
}

/// Downloads the zip of `release` into `app_dir` and puts its files in
/// place. Returns whether a file of `home/` changed.
fn install(
    rt: &tokio::runtime::Runtime,
    http: &reqwest::Client,
    release: &Release,
    app_dir: &Path,
    mut progress: impl FnMut(u64, u64),
) -> anyhow::Result<bool> {
    // The zip, the files taken out of it and, for a zip with a script, its
    // extraction are on the SD card together.
    let free = free_space(app_dir).unwrap_or(u64::MAX);
    let needed = release.size.saturating_mul(8).saturating_add(SPARE);
    if free < needed {
        bail!(
            "{} free on the SD card, {} needed",
            crate::console::device::format_size(free),
            crate::console::device::format_size(needed)
        );
    }
    let zip = app_dir.join("update.zip");
    let result = rt
        .block_on(download(http, release, &zip, &mut progress))
        .and_then(|()| {
            install_zip(
                &zip,
                app_dir,
                crate::os::APP_IN_ZIP,
                release.version,
                PRE_UPDATE_TIMEOUT,
            )
        });
    let _ = fs::remove_file(&zip);
    result
}

/// Installs a downloaded zip: runs its [`PRE_UPDATE_SCRIPT`], if it has
/// one, then [`apply`] unless the script installed the update itself.
/// Returns whether a file of `home/` changed, which is true after a script
/// that installed the update, because Kiln cannot tell.
fn install_zip(
    zip: &Path,
    app_dir: &Path,
    prefix: &str,
    new: Version,
    timeout: Duration,
) -> anyhow::Result<bool> {
    if run_pre_update(zip, app_dir, prefix, new, timeout)? {
        return Ok(true);
    }
    apply(zip, app_dir, prefix)
}

/// Runs the zip's [`PRE_UPDATE_SCRIPT`] (see the module's documentation).
/// Returns whether the script installed the update itself. A zip without
/// the script returns false.
fn run_pre_update(
    zip: &Path,
    app_dir: &Path,
    prefix: &str,
    new: Version,
    timeout: Duration,
) -> anyhow::Result<bool> {
    let mut archive = zip::ZipArchive::new(File::open(zip)?).context("reading the zip")?;
    if archive.index_for_name(PRE_UPDATE_SCRIPT).is_none() {
        return Ok(false);
    }
    let dir = app_dir.join(PRE_UPDATE_DIR);
    let _ = fs::remove_dir_all(&dir);
    let result = extract_all(&mut archive, &dir).and_then(|()| {
        let card = card_root(app_dir, Path::new(prefix));
        run_script(
            std::process::Command::new("sh")
                .arg(dir.join(PRE_UPDATE_SCRIPT))
                .current_dir(app_dir)
                .env("KILN_VERSION", env!("CARGO_PKG_VERSION"))
                .env("KILN_UPDATE_VERSION", new.to_string())
                .env("KILN_SYSTEM", SYSTEM)
                .env("KILN_APP_DIR", app_dir)
                .env("KILN_CARD", card.unwrap_or(Path::new("")))
                .env("KILN_UPDATE_ZIP", zip)
                .env("KILN_UPDATE_DIR", &dir)
                .env("LANG", "en_US.UTF-8"),
            timeout,
        )
    });
    let _ = fs::remove_dir_all(&dir);
    sync();
    match result? {
        0 => Ok(false),
        PRE_UPDATE_INSTALLED => {
            tracing::info!("{PRE_UPDATE_SCRIPT} installed the update");
            Ok(true)
        }
        status => bail!("{PRE_UPDATE_SCRIPT} exited with status {status}"),
    }
}

/// Extracts every file of the zip into `dir`.
fn extract_all(archive: &mut zip::ZipArchive<File>, dir: &Path) -> anyhow::Result<()> {
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.enclosed_name().with_context(|| {
            format!(
                "unsafe path in the zip: {}",
                String::from_utf8_lossy(entry.name_raw())
            )
        })?;
        let dest = dir.join(&name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&dest).with_context(|| dest.display().to_string())?;
        io::copy(&mut entry, &mut out).with_context(|| name.display().to_string())?;
    }
    Ok(())
}

/// Runs the script in its own process group, with its output in Kiln's log,
/// and returns its exit status. After `timeout` it kills the group, so that
/// the programs the script started stop too, and fails.
fn run_script(cmd: &mut std::process::Command, timeout: Duration) -> anyhow::Result<i32> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    tracing::info!("running {PRE_UPDATE_SCRIPT}");
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .stderr(io::stderr())
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting {PRE_UPDATE_SCRIPT}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            // A script killed by a signal has no code.
            return Ok(status.code().unwrap_or(-1));
        }
        if start.elapsed() >= timeout {
            if let Ok(pid) = i32::try_from(child.id()) {
                // SAFETY: kill(2) takes plain integers.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = child.wait();
            bail!("{PRE_UPDATE_SCRIPT} still running after {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The root of the SD card, when Kiln's folder is where the zip puts it.
fn card_root<'a>(app_dir: &'a Path, prefix: &Path) -> Option<&'a Path> {
    app_dir
        .ends_with(prefix)
        .then(|| app_dir.ancestors().nth(prefix.components().count()))
        .flatten()
}

async fn download(
    http: &reqwest::Client,
    release: &Release,
    out: &Path,
    progress: &mut impl FnMut(u64, u64),
) -> anyhow::Result<()> {
    let mut resp = http.get(&release.url).send().await?.error_for_status()?;
    let mut file = File::create(out).with_context(|| out.display().to_string())?;
    let mut done = 0u64;
    let mut reported = Instant::now();
    progress(0, release.size);
    while let Some(chunk) = resp.chunk().await? {
        file.write_all(&chunk)?;
        done += chunk.len() as u64;
        if done > release.size {
            bail!("the download is larger than {} bytes", release.size);
        }
        if reported.elapsed() >= PROGRESS_EVERY {
            reported = Instant::now();
            progress(done, release.size);
        }
    }
    if done != release.size {
        bail!("downloaded {done} of {} bytes", release.size);
    }
    file.sync_all()?;
    progress(done, release.size);
    Ok(())
}

fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct we own from a valid C string.
    let st = unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        st
    };
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// Puts the files of the zip in `app_dir`. The files under `prefix`, Kiln's
/// folder in the zip, go to `app_dir`. A file at the root of the zip, such
/// as the RG35XXSP's `dmenu.bin`, replaces the file of the same name at the
/// root of the SD card only when that file exists: deleting it is how the
/// user turns it off. [`PRE_UPDATE_SCRIPT`] and other entries are skipped.
///
/// Each file goes to `<name>.new` first; once all of them are written, each
/// one is renamed over the old file, the binary last. A file whose contents
/// did not change stays as it is, because a bind mount keeps pointing at the
/// file it was made from. Returns whether a file of `home/` changed.
pub fn apply(zip: &Path, app_dir: &Path, prefix: &str) -> anyhow::Result<bool> {
    let prefix = Path::new(prefix);
    let card = card_root(app_dir, prefix);
    let binary = app_dir.join(BINARY);
    let home = app_dir.join("home");
    let mut archive = zip::ZipArchive::new(File::open(zip)?).context("reading the zip")?;
    let mut changed: Vec<PathBuf> = Vec::new();
    let mut written: Vec<PathBuf> = Vec::new();
    let result = (|| -> anyhow::Result<()> {
        let mut has_binary = false;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.enclosed_name().with_context(|| {
                format!(
                    "unsafe path in the zip: {}",
                    String::from_utf8_lossy(entry.name_raw())
                )
            })?;
            let dest = if name == Path::new(PRE_UPDATE_SCRIPT) {
                continue;
            } else if let Ok(rel) = name.strip_prefix(prefix) {
                app_dir.join(rel)
            } else if name.components().count() == 1
                && let Some(card) = card
                && card.join(&name).is_file()
            {
                card.join(&name)
            } else {
                continue;
            };
            has_binary |= dest == binary;
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir)?;
            }
            let new = new_name(&dest);
            written.push(new.clone());
            let mut out = File::create(&new).with_context(|| new.display().to_string())?;
            // The zip reader checks the CRC32 when the entry ends.
            io::copy(&mut entry, &mut out).with_context(|| name.display().to_string())?;
            out.sync_all()?;
            if same_contents(&new, &dest)? {
                fs::remove_file(&new)?;
                written.pop();
            } else {
                changed.push(dest);
            }
        }
        if !has_binary {
            bail!("the zip has no {}", prefix.join(BINARY).display());
        }
        Ok(())
    })();
    if let Err(e) = result {
        for f in &written {
            let _ = fs::remove_file(f);
        }
        return Err(e);
    }
    changed.sort_by_key(|d| *d == binary);
    for dest in &changed {
        fs::rename(new_name(dest), dest).with_context(|| dest.display().to_string())?;
    }
    sync();
    Ok(changed.iter().any(|d| d.starts_with(&home)))
}

fn new_name(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".new");
    PathBuf::from(s)
}

/// Whether the two files have the same bytes. A missing `b` differs.
fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (Ok(fa), Ok(fb)) = (File::open(a), File::open(b)) else {
        return Ok(false);
    };
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (io::BufReader::new(fa), io::BufReader::new(fb));
    let (mut ba, mut bb) = ([0u8; 8192], [0u8; 8192]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

fn sync() {
    // SAFETY: sync(2) takes no arguments and cannot fail.
    unsafe { libc::sync() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(Version::parse("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(Version::parse("0.10"), Some(Version(0, 10, 0)));
        assert_eq!(Version::parse("1.2.3.4"), None);
        assert_eq!(Version::parse("v1.2.x"), None);
        assert!(Version(0, 10, 0) > Version(0, 9, 9));
        assert!(Version(1, 0, 0) > Version(0, 99, 0));
        assert_eq!(Version(0, 2, 0).to_string(), "0.2.0");
        assert!(Version::parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    /// One release of the API with the zips `assets` (names only).
    fn release_json(tag: &str, assets: &[&str], draft: bool) -> String {
        let assets: Vec<String> = assets
            .iter()
            .map(|name| {
                format!(
                    r#"{{"name": "{name}", "browser_download_url": "https://x/{name}", "size": 4567}}"#
                )
            })
            .collect();
        format!(
            r#"{{"tag_name": "{tag}", "draft": {draft}, "prerelease": false,
                "assets": [{}]}}"#,
            assets.join(",")
        )
    }

    fn list(releases: &[String]) -> String {
        format!("[{}]", releases.join(","))
    }

    #[test]
    fn newer_release_needs_a_higher_tag_and_this_systems_zip() {
        let current = Version(0, 1, 0);
        let mine = asset_name("v0.2.0");
        let json = list(&[release_json("v0.2.0", &[&mine, "other.txt"], false)]);
        let r = newer_release(json.as_bytes(), current)
            .expect("parses")
            .expect("newer");
        assert_eq!(r.version, Version(0, 2, 0));
        assert_eq!(r.url, format!("https://x/{mine}"));
        assert_eq!(r.size, 4567);

        let same = list(&[release_json("v0.1.0", &[&mine], false)]);
        assert_eq!(
            newer_release(same.as_bytes(), current).expect("parses"),
            None
        );
    }

    #[test]
    fn releases_without_this_systems_zip_are_skipped() {
        let current = Version(0, 1, 0);
        let v2 = asset_name("v0.2.0");
        let v3_other = list(&[
            release_json("v0.3.0", &["kiln-other-system-v0.3.0.zip"], false),
            release_json("v0.2.0", &[&v2], false),
        ]);
        let r = newer_release(v3_other.as_bytes(), current)
            .expect("parses")
            .expect("v0.2.0 has this system's zip");
        assert_eq!(r.version, Version(0, 2, 0));

        let only_other = list(&[release_json(
            "v0.2.0",
            &["kiln-other-system-v0.2.0.zip"],
            false,
        )]);
        assert_eq!(
            newer_release(only_other.as_bytes(), current).expect("parses"),
            None
        );
    }

    #[test]
    fn the_highest_release_with_this_systems_zip_wins() {
        let current = Version(0, 1, 0);
        let json = list(&[
            release_json("v0.2.0", &[&asset_name("v0.2.0")], false),
            release_json("v0.4.0", &[&asset_name("v0.4.0")], false),
            release_json("v0.3.0", &[&asset_name("v0.3.0")], false),
        ]);
        let r = newer_release(json.as_bytes(), current)
            .expect("parses")
            .expect("newer");
        assert_eq!(r.version, Version(0, 4, 0));
        assert_eq!(r.url, format!("https://x/{}", asset_name("v0.4.0")));
    }

    #[test]
    fn drafts_and_tags_that_are_not_versions_are_skipped() {
        let current = Version(0, 1, 0);
        let v2 = asset_name("v0.2.0");
        let json = list(&[
            release_json("nightly", &[&asset_name("nightly")], false),
            release_json("v0.5.0", &[&asset_name("v0.5.0")], true),
            release_json("v0.2.0", &[&v2], false),
        ]);
        let r = newer_release(json.as_bytes(), current)
            .expect("parses")
            .expect("newer");
        assert_eq!(r.version, Version(0, 2, 0));
        assert_eq!(newer_release(b"[]", current).expect("parses"), None);
    }

    #[test]
    fn check_is_due_once_a_day_or_when_the_clock_went_back() {
        let day = CHECK_EVERY.as_secs();
        assert!(due_at(None, 1000));
        assert!(!due_at(Some(1000), 1000 + day - 1));
        assert!(due_at(Some(1000), 1000 + day));
        assert!(due_at(Some(1000), 999));
    }

    #[test]
    fn saved_release_shows_only_while_newer() {
        let tmp = TempDir::new("saved");
        let file = tmp.0.join("update.json");
        assert_eq!(saved_release(&file, Version(0, 1, 0)), None);
        let release = Release {
            version: Version(0, 2, 0),
            url: format!("https://x/{}", asset_name("v0.2.0")),
            size: 10,
        };
        save_checked(&file, Some(&release));
        assert!(!due(&file));
        assert_eq!(saved_release(&file, Version(0, 1, 0)), Some(release));
        assert_eq!(saved_release(&file, Version(0, 2, 0)), None);
        save_checked(&file, None);
        assert_eq!(saved_release(&file, Version(0, 1, 0)), None);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-update-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).expect("zip file"));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            w.start_file(*name, opts).expect("entry");
            w.write_all(data).expect("data");
        }
        w.finish().expect("finish");
    }

    #[test]
    fn apply_replaces_changed_files_and_keeps_the_same_ones() {
        let tmp = TempDir::new("apply");
        let app = tmp.0.join("App/Kiln");
        fs::create_dir_all(app.join("home")).expect("home");
        fs::write(app.join(BINARY), b"old binary").expect("binary");
        fs::write(app.join("home/MainUI-354-clean"), b"wrapper").expect("wrapper");
        fs::write(app.join("settings.json"), b"{}").expect("settings");
        let zip = tmp.0.join("update.zip");
        make_zip(
            &zip,
            &[
                ("App/Kiln/kiln", b"new binary"),
                ("App/Kiln/launch.sh", b"#!/bin/sh\n"),
                ("App/Kiln/home/MainUI-354-clean", b"wrapper"),
            ],
        );

        let home_changed = apply(&zip, &app, "App/Kiln").expect("applies");
        assert!(!home_changed);
        assert_eq!(fs::read(app.join(BINARY)).expect("binary"), b"new binary");
        assert_eq!(
            fs::read(app.join("launch.sh")).expect("launch"),
            b"#!/bin/sh\n"
        );
        assert_eq!(fs::read(app.join("settings.json")).expect("kept"), b"{}");
        let left: Vec<_> = walk(&app)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "new"))
            .collect();
        assert!(left.is_empty(), "{left:?}");

        make_zip(
            &zip,
            &[
                ("App/Kiln/kiln", b"new binary"),
                ("App/Kiln/home/run.sh", b"run"),
            ],
        );
        assert!(apply(&zip, &app, "App/Kiln").expect("applies"));
    }

    #[test]
    fn apply_refuses_a_zip_without_the_binary_and_changes_nothing() {
        let tmp = TempDir::new("nobinary");
        let app = tmp.0.join("Kiln");
        fs::create_dir_all(&app).expect("app");
        fs::write(app.join("launch.sh"), b"old").expect("launch");
        let zip = tmp.0.join("update.zip");
        // The layout of the releases before the zip had the card's folders.
        make_zip(&zip, &[(BINARY, b"new"), ("launch.sh", b"new")]);
        assert!(apply(&zip, &app, "Kiln").is_err());
        assert_eq!(fs::read(app.join("launch.sh")).expect("launch"), b"old");
        assert!(!app.join("launch.sh.new").exists());
        assert!(!app.join(BINARY).exists());
    }

    #[test]
    fn apply_replaces_a_root_file_only_when_the_card_has_it() {
        let tmp = TempDir::new("root");
        let app = tmp.0.join("Kiln");
        fs::create_dir_all(&app).expect("app");
        let zip = tmp.0.join("update.zip");
        let files: &[(&str, &[u8])] = &[
            ("Kiln/kiln", b"new binary"),
            ("dmenu.bin", b"new wrapper"),
            ("Roms/APPS/other.sh", b"skipped"),
        ];
        make_zip(&zip, files);

        apply(&zip, &app, "Kiln").expect("applies");
        assert_eq!(fs::read(app.join(BINARY)).expect("binary"), b"new binary");
        assert!(!tmp.0.join("dmenu.bin").exists());
        assert!(!tmp.0.join("Roms").exists());

        fs::write(tmp.0.join("dmenu.bin"), b"old wrapper").expect("wrapper");
        apply(&zip, &app, "Kiln").expect("applies");
        assert_eq!(
            fs::read(tmp.0.join("dmenu.bin")).expect("wrapper"),
            b"new wrapper"
        );
        assert!(!tmp.0.join("Roms").exists());
    }

    /// A zip in the layout of `apply`'s tests, with `script` as its
    /// [`PRE_UPDATE_SCRIPT`].
    fn zip_with_script(tmp: &TempDir, script: &str) -> (PathBuf, PathBuf) {
        let app = tmp.0.join("Kiln");
        fs::create_dir_all(&app).expect("app");
        fs::write(app.join(BINARY), b"old binary").expect("binary");
        let zip = tmp.0.join("update.zip");
        make_zip(
            &zip,
            &[
                ("Kiln/kiln", b"new binary"),
                (PRE_UPDATE_SCRIPT, script.as_bytes()),
            ],
        );
        (zip, app)
    }

    fn v(s: &str) -> Version {
        Version::parse(s).expect("version")
    }

    #[test]
    fn pre_update_script_runs_before_the_files_go_in_place() {
        let tmp = TempDir::new("pre");
        let (zip, app) = zip_with_script(
            &tmp,
            "cat \"$KILN_UPDATE_DIR/Kiln/kiln\" > seen; cat kiln >> seen\n\
             echo \"$KILN_UPDATE_VERSION $KILN_SYSTEM $KILN_CARD\" >> seen\n",
        );
        assert!(!install_zip(&zip, &app, "Kiln", v("9.0.0"), Duration::from_secs(10)).unwrap());
        assert_eq!(
            fs::read_to_string(app.join("seen")).expect("seen"),
            format!("new binaryold binary9.0.0 {SYSTEM} {}\n", tmp.0.display())
        );
        assert_eq!(fs::read(app.join(BINARY)).expect("binary"), b"new binary");
        assert!(!app.join(PRE_UPDATE_DIR).exists());
        assert!(!app.join(PRE_UPDATE_SCRIPT).exists());
        assert!(!tmp.0.join(PRE_UPDATE_SCRIPT).exists());
    }

    #[test]
    fn pre_update_script_can_install_the_update_itself() {
        let tmp = TempDir::new("installed");
        let (zip, app) = zip_with_script(&tmp, "echo moved > kiln; exit 3\n");
        assert!(install_zip(&zip, &app, "Kiln", v("9.0.0"), Duration::from_secs(10)).unwrap());
        assert_eq!(fs::read(app.join(BINARY)).expect("binary"), b"moved\n");
        assert!(!app.join(PRE_UPDATE_DIR).exists());
    }

    #[test]
    fn pre_update_script_that_fails_stops_the_update() {
        let tmp = TempDir::new("fails");
        let (zip, app) = zip_with_script(&tmp, "exit 1\n");
        assert!(install_zip(&zip, &app, "Kiln", v("9.0.0"), Duration::from_secs(10)).is_err());
        assert_eq!(fs::read(app.join(BINARY)).expect("binary"), b"old binary");
        assert!(!app.join(PRE_UPDATE_DIR).exists());
    }

    #[test]
    fn pre_update_script_that_hangs_is_killed() {
        let tmp = TempDir::new("hangs");
        let (zip, app) = zip_with_script(&tmp, "sleep 30\n");
        let start = Instant::now();
        let result = install_zip(&zip, &app, "Kiln", v("9.0.0"), Duration::from_millis(200));
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(fs::read(app.join(BINARY)).expect("binary"), b"old binary");
        assert!(!app.join(PRE_UPDATE_DIR).exists());
    }

    #[test]
    fn apply_never_copies_the_pre_update_script() {
        let tmp = TempDir::new("noscript");
        let (zip, app) = zip_with_script(&tmp, "exit 0\n");
        // A script that a user extracted by hand to the root of the card.
        fs::write(tmp.0.join(PRE_UPDATE_SCRIPT), b"old").expect("script");
        apply(&zip, &app, "Kiln").expect("applies");
        assert_eq!(
            fs::read(tmp.0.join(PRE_UPDATE_SCRIPT)).expect("script"),
            b"old"
        );
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).expect("dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }
}
