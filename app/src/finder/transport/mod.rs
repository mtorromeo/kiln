//! The transports of the download sources: one per URL scheme, behind one
//! trait, [`Transport`].
//!
//! A transport is opened on a source's URL, its root ([`open`]). Its three
//! operations name files by their path relative to that root:
//! - [`Transport::list`] lists one folder.
//! - [`Transport::read_range`] reads bytes of a file. The reader of zips by
//!   byte ranges (`finder::torrentzip`) and the cache of byte ranges
//!   (`finder::rangefetch`) are built on it.
//! - [`Transport::download`] writes a file, continuing from a byte offset.
//!
//! A root may be one file, as for `as = "file"` and a zip source without
//! `archive`. The empty path then names that file: [`Transport::list`] of
//! `""` gives it alone, with its size and version, and the other
//! operations on a [`RemoteFile`] with an empty path act on the root.
//! [`root_file`] reads it. A [`RemoteFile`] with its own
//! [`RemoteFile::url`], such as a row of an index file, is fetched from
//! that URL.
//!
//! [`Transport::support`] tells whether a file can be read by ranges and
//! resumed. It is a request of its own for some servers (an HTTP server's
//! `Accept-Ranges`, an FTP server's `REST`), so it is async and can fail.
//!
//! The trait is async, with boxed futures that are `Send`. The worker runs
//! a tokio runtime and spawns its downloads with `tokio::spawn`, and
//! librqbit and reqwest are async already; a blocking trait would need a
//! thread per download, which the Miyoo's RAM does not allow. The futures
//! are boxed so that [`open`] can return `Box<dyn Transport>` for any
//! scheme.
//!
//! A provider scheme (`lexaloffle-bbs:`) is no transport, but it is opened
//! the same way: it lists its files and downloads them, and reads no
//! ranges.
//!
//! WebDAV and SMB also write, through [`share::Share`].
//!
//! BitTorrent ([`crate::finder::torrent::transport`]) and the provider ([`bbs`]) are always built.
//! The others are behind cargo features: `http`, `webdav`, `ftp`, `sftp`
//! and `smb`. A scheme whose feature is off opens with an error, which the
//! folder's download section shows.

pub mod bbs;
pub mod bbs_lister;
#[cfg(feature = "ftp")]
pub mod ftp;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "sftp")]
pub mod sftp;
#[cfg(any(feature = "webdav", feature = "smb"))]
#[cfg_attr(not(test), expect(dead_code, reason = "nothing writes to a share yet"))]
pub mod share;
#[cfg(feature = "smb")]
pub mod smb;
#[cfg(test)]
pub mod test;
#[cfg(any(feature = "http", feature = "webdav", feature = "ftp"))]
pub mod tls;

/// The `User-Agent` of Kiln's requests.
pub const USER_AGENT: &str = concat!("kiln/", env!("CARGO_PKG_VERSION"));
#[cfg(feature = "webdav")]
pub mod webdav;

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context as _, Result};
use librqbit::Session;

use crate::finder::model::credentials::Credentials;
use crate::finder::model::paths::Paths;

/// The future of a transport's operation.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A file or folder that [`Transport::list`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteFile {
    /// The path from the transport's root, with `/` between its parts. A
    /// folder's path has no trailing `/`.
    pub path: String,
    /// The size in bytes, when the listing gives it.
    pub size: Option<u64>,
    pub dir: bool,
    /// What tells this version of the file from another: an ETag, a
    /// modification time, or a torrent's info-hash. A download that
    /// resumes checks it.
    pub version: Option<String>,
    /// The file's own URL, when it is not the root followed by `path`:
    /// a row of an index file, or a provider's file.
    pub url: Option<String>,
    /// The CRC-32 that an index file or a zip gives.
    pub crc32: Option<u32>,
    /// A label for this file only, which overrides the source's.
    pub label: Option<String>,
}

impl RemoteFile {
    /// The file at `path`, with nothing else known about it.
    pub fn at(path: impl Into<String>) -> RemoteFile {
        RemoteFile {
            path: path.into(),
            ..RemoteFile::default()
        }
    }
}

/// What a transport can do with a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Support {
    /// [`Transport::read_range`] works. Without it, a zip source gives an
    /// error: Kiln never downloads the whole zip instead.
    pub ranges: bool,
    /// [`Transport::download`] can continue a partial file.
    pub resume: bool,
}

/// Where a download continues.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resume {
    /// The bytes of the destination already written.
    pub from: u64,
    /// [`RemoteFile::version`] when those bytes were written. When the
    /// file has another version now, the download starts again from zero.
    pub version: Option<String>,
}

/// The result of a [`Transport::download`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    /// The size of the destination file.
    pub bytes: u64,
    /// The download wrote the file from its first byte, either because
    /// [`Resume::from`] was 0, or because the server could not continue or
    /// the file had changed.
    pub restarted: bool,
    /// The version of the file downloaded.
    pub version: Option<String>,
}

/// The stop flag and the progress of a download.
#[derive(Clone, Copy)]
pub struct Control<'a> {
    /// Bytes written, of `total` (0 until known).
    pub progress: &'a Progress,
    /// Set by the worker to stop the download. The transport returns
    /// [`Stopped`] soon after, and leaves the partial file to resume.
    pub stop: &'a AtomicBool,
}

impl Control<'_> {
    /// [`Stopped`] once the stop flag is set.
    pub fn check(&self) -> Result<()> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(Stopped.into());
        }
        Ok(())
    }
}

/// Every operation of a scheme.
pub trait Transport: Send + Sync {
    /// Whether `file` can be read by ranges and resumed.
    fn support<'a>(&'a self, file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>>;

    /// The files and folders right inside the folder `dir` (empty for the
    /// root, else ending with `/`).
    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteFile>>>;

    /// `len` bytes of `file` from `offset`.
    fn read_range<'a>(
        &'a self,
        file: &'a RemoteFile,
        offset: u64,
        len: u64,
        progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Vec<u8>>>;

    /// Writes `file` to `dest`, continuing after the `resume.from` bytes
    /// already there when the transport and the file allow it.
    fn download<'a>(
        &'a self,
        file: &'a RemoteFile,
        dest: &'a Path,
        resume: Resume,
        ctl: Control<'a>,
    ) -> BoxFuture<'a, Result<Downloaded>>;
}

/// What a transport needs from the worker.
#[derive(Clone)]
pub struct Context {
    pub paths: Paths,
    pub http: reqwest::Client,
    /// The worker's BitTorrent session; the torrent transport needs one.
    pub session: Option<Arc<Session>>,
    pub credentials: Arc<Credentials>,
}

/// The patch was stopped through [`Control::stop`].
#[derive(Debug, thiserror::Error)]
#[error("stopped")]
pub struct Stopped;

/// Received bytes of a running fetch, for progress reports.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    /// Bytes of the pieces being downloaded (0 until known).
    pub total: AtomicU64,
    pub peers: AtomicU64,
}

/// Whether a file or page changed since a version that Kiln keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Validated {
    Unchanged,
    /// It changed, or the server cannot tell. `version` is the new one.
    Changed {
        version: Option<String>,
    },
}

/// The file at the root of a transport whose root is one file: the entry
/// with an empty path that [`Transport::list`] of `""` gives.
pub async fn root_file(transport: &dyn Transport) -> Result<RemoteFile> {
    transport
        .list("")
        .await?
        .into_iter()
        .find(|f| f.path.is_empty() && !f.dir)
        .context("the URL is not a file")
}

/// `path`, relative and with `/` between its parts, below the folder URL
/// `base`, each part percent-encoded. A `base` that does not end with `/`
/// is a file, and `path` replaces its last part.
pub fn join_url(base: &str, path: &str) -> Result<String> {
    let mut url = url::Url::parse(base).with_context(|| format!("reading {base:?}"))?;
    let folder = url.path().ends_with('/');
    {
        let mut segs = url
            .path_segments_mut()
            .ok()
            .with_context(|| format!("{base:?} has no path"))?;
        if folder {
            segs.pop_if_empty();
        } else {
            segs.pop();
        }
        segs.extend(path.split('/'));
    }
    Ok(url.to_string())
}

/// `s` with its `%xx` escapes decoded; invalid UTF-8 becomes U+FFFD.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The entries right inside `dir` of a flat list of file paths: the files
/// of `dir`, and one folder entry for each subfolder. For the transports
/// that list a whole tree at once, as a torrent does.
pub fn entries_in<'a>(
    dir: &str,
    files: impl IntoIterator<Item = (&'a str, u64)>,
) -> Vec<RemoteFile> {
    let mut out: Vec<RemoteFile> = Vec::new();
    for (path, size) in files {
        let Some(rest) = path.strip_prefix(dir) else {
            continue;
        };
        match rest.split_once('/') {
            None if !rest.is_empty() => out.push(RemoteFile {
                path: path.to_owned(),
                size: Some(size),
                ..RemoteFile::default()
            }),
            Some((sub, _)) => {
                let sub = format!("{dir}{sub}");
                if !out.iter().any(|f| f.dir && f.path == sub) {
                    out.push(RemoteFile {
                        path: sub,
                        dir: true,
                        ..RemoteFile::default()
                    });
                }
            }
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::opener::open;

    #[test]
    fn lists_one_folder_of_a_tree() {
        let files = [
            ("a.zip", 1),
            ("sub/b.zip", 2),
            ("sub/deeper/c.zip", 3),
            ("sub/d.zip", 4),
            ("other/e.zip", 5),
        ];
        let root = entries_in("", files);
        let names: Vec<(&str, bool)> = root.iter().map(|f| (f.path.as_str(), f.dir)).collect();
        assert_eq!(names, [("a.zip", false), ("sub", true), ("other", true)]);
        let sub = entries_in("sub/", files);
        let names: Vec<(&str, bool)> = sub.iter().map(|f| (f.path.as_str(), f.dir)).collect();
        assert_eq!(
            names,
            [
                ("sub/b.zip", false),
                ("sub/deeper", true),
                ("sub/d.zip", false)
            ]
        );
        assert_eq!(sub[0].size, Some(2));
    }

    #[test]
    fn joins_paths_below_a_url() {
        assert_eq!(
            join_url("https://h/roms/", "a b/c #1.zip").unwrap(),
            "https://h/roms/a%20b/c%20%231.zip"
        );
        assert_eq!(
            join_url("webdavs://u@nas/share/index.tsv", "x.zip").unwrap(),
            "webdavs://u@nas/share/x.zip"
        );
    }

    #[test]
    fn a_stopped_control_says_so() {
        let progress = Progress::default();
        let stop = AtomicBool::new(false);
        let ctl = Control {
            progress: &progress,
            stop: &stop,
        };
        assert!(ctl.check().is_ok());
        stop.store(true, Ordering::Relaxed);
        assert!(ctl.check().unwrap_err().is::<Stopped>());
    }

    #[test]
    fn schemes_without_their_feature_do_not_open() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let dir = std::env::temp_dir();
        let ctx = Context {
            paths: Paths::new(&dir),
            http: reqwest::Client::new(),
            session: None,
            credentials: Arc::new(Credentials::default()),
        };
        // Each scheme whose feature this build leaves out.
        let off: &[&str] = &[
            #[cfg(not(feature = "http"))]
            "https://example.invalid/roms/",
            #[cfg(not(feature = "webdav"))]
            "webdavs://nas.local/roms/",
            #[cfg(not(feature = "ftp"))]
            "ftp://nas.local/roms/",
            #[cfg(not(feature = "sftp"))]
            "sftp://nas.local/roms/",
            #[cfg(not(feature = "smb"))]
            "smb://nas.local/roms/",
        ];
        for url in off {
            let err = open(url, &ctx).err().expect("no transport");
            assert!(format!("{err}").contains("has no"), "{url}: {err}");
        }
        assert!(open("gopher://x/", &ctx).is_err());
        assert!(open("torrent://x.invalid/a.torrent", &ctx).is_ok());
        assert!(open("lexaloffle-bbs:featured", &ctx).is_ok());
    }
}
