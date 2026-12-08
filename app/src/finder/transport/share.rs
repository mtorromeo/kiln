//! Writes to a file share: the transports that can change files on their
//! server, beside the read-only [`Transport`].
//!
//! A [`Share`] is a transport whose root is a folder it can write to. It
//! reads a file's version, writes a whole file, and deletes a file. Paths
//! are relative to the root, as for [`Transport`].
//!
//! [`Share::put`] never leaves a partial file under the file's own name.
//! It writes the data to a temporary file in the same folder, then renames
//! that file over the old one. A server that writes a request's body in
//! place, as `rclone serve webdav` does, would otherwise keep the first
//! bytes of a cut upload, with a new version, as the file itself. The
//! folders missing on the way to the file are made first.
//!
//! The write is conditional on what the caller last saw at the path, an
//! [`Expect`]:
//! - [`Expect::Absent`] renames without replacing, so the server refuses
//!   the rename when a file has come in the meantime. WebDAV sends
//!   `Overwrite: F`, SMB leaves out `ReplaceIfExists`, and OpenSSH's SFTP
//!   server refuses a plain rename over a file. FTP has no such rename.
//!   `RNTO` replaces the file on most servers, so the FTP share reads the
//!   version just before the rename, with the gap of [`Expect::Version`].
//! - [`Expect::Version`] reads the file's version again just before the
//!   rename, and renames over the file only when the version is the one
//!   expected. A write by another client between that read and the rename
//!   goes unnoticed. WebDAV's `If-Match` does not close that gap. On a
//!   `PUT` it would apply to the final name, where some servers write the
//!   body in place, and on a `MOVE` it applies to the source.
//!   `rclone serve webdav` ignores `If-Match` and `If-None-Match` on a
//!   `PUT`, and answers 412 to an `If` header with an ETag even when the
//!   ETag matches.
//!
//! A failed condition is the error [`Changed`]. A version is a string that
//! compares equal for the same file, as [`RemoteFile::version`] in a
//! listing gives it.
//!
//! FTP and SFTP count a file's version in whole seconds: FTP's is the
//! modification time, SFTP's the size and the modification time. Two
//! writes of a file of the same size in one second would have the same
//! version, and a Save keeps its size. So when a write gets the version
//! it replaces, [`Share::put`] waits a second and writes the temporary
//! file again. Not every server can set a file's time: rclone's FTP
//! server cannot. Two clients that each write a file in the same second
//! without reading the other's can still end up with the same version.
//!
//! WebDAV, SMB, FTP and SFTP are shares. Each implements [`FileOps`], the
//! few operations on its server, and [`Share::put`] is built on them.
//!
//! [`RemoteFile::version`]: super::RemoteFile::version

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};

use super::{BoxFuture, Control, Progress, RemoteFile, Resume, Transport};

/// What a write expects to find at its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    /// No file.
    Absent,
    /// The file with this version.
    Version(String),
}

/// The file at the path of a write was not the one the write expected.
#[derive(Debug, thiserror::Error)]
#[error("the file changed on the server")]
pub struct Changed;

/// The error of a write whose folder does not exist. [`Share::put`] makes
/// the folders and writes again.
#[derive(Debug, thiserror::Error)]
#[error("the folder does not exist")]
pub struct MissingFolder;

/// A file on a share: its version, and its size and modification time
/// when the server gives them. The time is the server's, which may be
/// another clock than the console's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub version: String,
    pub size: Option<u64>,
    /// Seconds since 1970.
    pub time: Option<u64>,
}

/// A transport that writes to its root folder.
pub trait Share: Transport {
    /// The version of the file at `path`, or `None` when there is none.
    fn version<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<String>>>;

    /// The file at `path`, or `None` when there is none.
    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Stat>>>;

    /// Writes `data` as the file at `path`, when the file there is the one
    /// `expect` names, and gives the new file's version. Another file
    /// there is the error [`Changed`], and leaves it as it was.
    fn put<'a>(
        &'a self,
        path: &'a str,
        data: &'a [u8],
        expect: Expect,
    ) -> BoxFuture<'a, Result<String>>;

    /// Deletes the file at `path`. A file that is not there is no error.
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
}

/// The bytes and version of the file at `path` on `share`, read through a
/// temporary file in `tmp`.
pub async fn fetch(share: &dyn Share, path: &str, tmp: &Path) -> Result<(Vec<u8>, String)> {
    std::fs::create_dir_all(tmp).with_context(|| format!("making {}", tmp.display()))?;
    let dest = temp_file(tmp);
    let progress = Progress::default();
    let stop = AtomicBool::new(false);
    let ctl = Control {
        progress: &progress,
        stop: &stop,
    };
    let read = async {
        let got = share
            .download(&RemoteFile::at(path), &dest, Resume::default(), ctl)
            .await?;
        let version = got
            .version
            .with_context(|| format!("{path}: the server gives no version of the file"))?;
        let data = std::fs::read(&dest).with_context(|| format!("reading {}", dest.display()))?;
        Ok((data, version))
    }
    .await;
    let _ = std::fs::remove_file(&dest);
    read
}

/// A file name in `tmp` that no other download of this process uses.
fn temp_file(tmp: &Path) -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    tmp.join(format!("sync-{}-{n}", std::process::id()))
}

/// The operations on a share's server that [`Share`] is made of. Paths
/// are relative to the root.
pub trait FileOps: Send + Sync {
    /// The file at `path`, or `None` when there is none.
    fn stat(&self, path: &str) -> impl Future<Output = Result<Option<Stat>>> + Send;

    /// The version of the file at `path`, or `None` when there is none. A
    /// server that reads the version with less than the whole [`Stat`]
    /// overrides it.
    fn version(&self, path: &str) -> impl Future<Output = Result<Option<String>>> + Send {
        async move { Ok(self.stat(path).await?.map(|s| s.version)) }
    }

    /// Writes `data` as the file at `path`, replacing any file there. A
    /// folder of the path that does not exist is the error
    /// [`MissingFolder`].
    fn write(&self, path: &str, data: &[u8]) -> impl Future<Output = Result<()>> + Send;

    /// Makes the folder `path`, whose parent exists. A folder already
    /// there is no error.
    fn make_folder(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Renames the file `from` to `to`, in the same folder. With `replace`
    /// a file at `to` is replaced, else it is the error [`Changed`].
    fn rename(
        &self,
        from: &str,
        to: &str,
        replace: bool,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Deletes the file at `path`. A file that is not there is no error.
    fn delete(&self, path: &str) -> impl Future<Output = Result<()>> + Send;
}

impl<T: FileOps + Transport> Share for T {
    fn version<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(FileOps::version(self, path))
    }

    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Stat>>> {
        Box::pin(FileOps::stat(self, path))
    }

    fn put<'a>(
        &'a self,
        path: &'a str,
        data: &'a [u8],
        expect: Expect,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(put(self, path, data, expect))
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(FileOps::delete(self, path))
    }
}

/// The prefix of the temporary files. The downloads name their partial
/// files the same way.
const TEMP_PREFIX: &str = ".kiln-";

/// A name for the temporary file of a write to `path`, in its folder. The
/// time in nanoseconds, the process and a counter make it differ from the
/// name of any other write, also one from another console.
fn temp_path(path: &str) -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let (dir, name) = split(path);
    format!(
        "{dir}{TEMP_PREFIX}{nanos:x}-{:x}-{n}-{name}",
        std::process::id()
    )
}

/// The folder of `path`, with its trailing `/` or empty, and the name.
fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => path.split_at(i + 1),
        None => ("", path),
    }
}

/// The folders of `path` below the root, the outermost first.
fn folders(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i])
}

/// The version of the file that a write has just made at `path`.
async fn written_version(ops: &impl FileOps, path: &str) -> Result<String> {
    ops.version(path)
        .await?
        .with_context(|| format!("{path}: the server gives no version of the file"))
}

/// Writes `data` to `path` through a temporary file, as [`Share::put`]
/// says.
async fn put(ops: &impl FileOps, path: &str, data: &[u8], expect: Expect) -> Result<String> {
    let temp = temp_path(path);
    let written = async {
        match ops.write(&temp, data).await {
            Err(e) if e.is::<MissingFolder>() => {
                for dir in folders(path) {
                    ops.make_folder(dir)
                        .await
                        .with_context(|| format!("making the folder {dir}"))?;
                }
                ops.write(&temp, data).await?;
            }
            other => other?,
        }
        let mut version = written_version(ops, &temp).await?;
        if let Expect::Version(old) = &expect
            && *old == version
        {
            // ProFTPD without AllowOverwrite refuses to write over a file.
            tokio::time::sleep(Duration::from_secs(1)).await;
            ops.delete(&temp).await?;
            ops.write(&temp, data).await?;
            version = written_version(ops, &temp).await?;
            if *old == version {
                anyhow::bail!("{temp}: the server keeps the version {version}");
            }
        }
        match &expect {
            Expect::Absent => ops.rename(&temp, path, false).await?,
            Expect::Version(v) => {
                if ops.version(path).await?.as_ref() != Some(v) {
                    return Err(Changed.into());
                }
                ops.rename(&temp, path, true).await?;
            }
        }
        // Only this write wrote the temporary file, while a read of `path`
        // after the rename could find a later write by another client.
        // Samba and `rclone serve webdav` keep the version through the
        // rename. A server that gives the renamed file a new ETag makes the
        // next read of the file find a change.
        Ok(version)
    }
    .await;
    // A write cut halfway may have left part of the temporary file.
    if written.is_err()
        && let Err(e) = ops.delete(&temp).await
    {
        tracing::debug!("deleting {temp}: {e:#}");
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::transport::test::memory::Memory;

    fn with(files: &[&str]) -> Memory {
        let m = Memory::default();
        for f in files {
            m.add(f, b"old");
        }
        m
    }

    fn folders_of(path: &str) -> Vec<&str> {
        folders(path).collect()
    }

    fn run<F: Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn a_temporary_name_is_in_the_folder_and_differs_each_time() {
        let a = temp_path("Saves/gba/Game.srm");
        let b = temp_path("Saves/gba/Game.srm");
        assert_ne!(a, b);
        assert!(a.starts_with("Saves/gba/.kiln-"), "{a}");
        assert!(a.ends_with("-Game.srm"), "{a}");
        assert!(!a["Saves/gba/".len()..].contains('/'));
        assert!(temp_path("x.srm").starts_with(".kiln-"));
    }

    #[test]
    fn the_folders_of_a_path_start_at_the_root() {
        assert_eq!(folders_of("Saves/gba/Game.srm"), ["Saves", "Saves/gba"]);
        assert!(folders_of("Game.srm").is_empty());
    }

    #[test]
    fn writes_a_new_file_and_makes_its_folders() {
        let m = Memory::default();
        let v = run(put(&m, "Saves/gba/Game.srm", b"new", Expect::Absent)).unwrap();
        assert_eq!(m.names(), ["Saves/gba/Game.srm"]);
        assert_eq!(m.data("Saves/gba/Game.srm").unwrap(), b"new");
        assert_eq!(m.version_now("Saves/gba/Game.srm"), Some(v));
    }

    #[test]
    fn a_new_file_does_not_replace_one_already_there() {
        let m = with(&["Saves/Game.srm"]);
        let err = run(put(&m, "Saves/Game.srm", b"new", Expect::Absent)).unwrap_err();
        assert!(err.is::<Changed>(), "{err:#}");
        assert_eq!(m.names(), ["Saves/Game.srm"]);
        assert_eq!(m.data("Saves/Game.srm").unwrap(), b"old");
    }

    #[test]
    fn replaces_the_version_expected() {
        let m = with(&["Saves/Game.srm"]);
        let old = m.version_now("Saves/Game.srm").unwrap();
        let new = run(put(
            &m,
            "Saves/Game.srm",
            b"new",
            Expect::Version(old.clone()),
        ))
        .unwrap();
        assert_ne!(new, old);
        assert_eq!(m.names(), ["Saves/Game.srm"]);
        assert_eq!(m.data("Saves/Game.srm").unwrap(), b"new");
        assert_eq!(m.version_now("Saves/Game.srm"), Some(new));
    }

    #[test]
    fn a_write_that_gets_the_old_version_gets_a_newer_one() {
        let m = with(&["Saves/Game.srm"]);
        m.coarse.store(true, std::sync::atomic::Ordering::Relaxed);
        let old = m.version_now("Saves/Game.srm").unwrap();
        let new = run(put(
            &m,
            "Saves/Game.srm",
            b"new",
            Expect::Version(old.clone()),
        ))
        .unwrap();
        assert_ne!(new, old);
        assert_eq!(m.data("Saves/Game.srm").unwrap(), b"new");
        assert_eq!(m.version_now("Saves/Game.srm"), Some(new));
    }

    #[test]
    fn another_version_is_a_change_and_stays() {
        let m = with(&["Saves/Game.srm"]);
        let err = run(put(
            &m,
            "Saves/Game.srm",
            b"new",
            Expect::Version("v99".into()),
        ))
        .unwrap_err();
        assert!(err.is::<Changed>(), "{err:#}");
        assert_eq!(m.names(), ["Saves/Game.srm"]);
        assert_eq!(m.data("Saves/Game.srm").unwrap(), b"old");
    }

    #[test]
    fn a_file_gone_is_a_change() {
        let m = with(&["Saves/Other.srm"]);
        let err = run(put(
            &m,
            "Saves/Game.srm",
            b"new",
            Expect::Version("v0".into()),
        ))
        .unwrap_err();
        assert!(err.is::<Changed>(), "{err:#}");
        assert_eq!(m.names(), ["Saves/Other.srm"]);
    }

    #[test]
    fn a_file_that_comes_before_the_rename_stops_a_new_file() {
        let m = Memory::default();
        *m.race.lock().unwrap() = Some(("Game.srm".into(), b"theirs".to_vec()));
        let err = run(put(&m, "Game.srm", b"new", Expect::Absent)).unwrap_err();
        assert!(err.is::<Changed>(), "{err:#}");
        assert_eq!(m.names(), ["Game.srm"]);
        assert_eq!(m.data("Game.srm").unwrap(), b"theirs");
    }
}
