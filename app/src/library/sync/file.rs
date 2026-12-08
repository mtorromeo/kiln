//! The Sync of one file between this console and a share.
//!
//! [`sync`] reads the two sides, takes the [`Plan`] of [`decide::plan`]
//! and carries it out. Both sides are written to a temporary name and
//! renamed: on the share by [`Share::put`], on the console by the
//! [`LocalFile`]. A write to the share expects the version it read just
//! before. When another console wrote in between, the share refuses the
//! write, and Kiln reads both sides and decides again, once.
//!
//! The caller says which remote versions this console can load ([`Load`]):
//! a Savestate of another core is [`Remote::Unusable`]. A copy that the
//! writer file names by its bytes only is read and hashed first
//! ([`loads`]). A version that the record declined is
//! [`Remote::Declined`].
//!
//! [`resolve`] ends a Conflict with the copy the user chose to keep.

use std::io;
use std::path::Path;

use anyhow::{Context as _, Result};

use super::decide::{self, Plan, Remote, Side};
use super::record::{self, Entry, Record, Stamp};
use crate::finder::transport::share::{Changed, Expect, Share, fetch};
use crate::fsutil::sha256;
use crate::library::saves::{GameSaves, Kind};
use crate::library::savestates::GameStates;

/// A file on this console, as a Sync sees it.
pub trait LocalFile {
    /// The file's size and time, `None` when it does not exist.
    fn stamp(&self) -> io::Result<Option<Stamp>>;
    /// The bytes that the Sync storage keeps.
    fn read(&self) -> io::Result<Vec<u8>>;
    /// Writes `data` in place of the file.
    fn write(&self, data: &[u8]) -> io::Result<()>;
    /// Deletes the file. A missing file is no error.
    fn remove(&self) -> io::Result<()>;
}

/// Deletes `path`, unless it is already missing.
fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// One kind of Save of a game.
pub struct Save<'a> {
    pub saves: &'a GameSaves,
    pub kind: Kind,
}

impl LocalFile for Save<'_> {
    fn stamp(&self) -> io::Result<Option<Stamp>> {
        match std::fs::metadata(self.saves.path(self.kind)) {
            Ok(meta) => Ok(Some(Stamp::of(&meta))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        self.saves
            .read(self.kind)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        self.saves.write(self.kind, data)
    }

    fn remove(&self) -> io::Result<()> {
        remove_file(&self.saves.path(self.kind))
    }
}

/// A Savestate of a game, or its thumbnail, kept as RetroArch wrote it.
pub struct State<'a> {
    pub states: &'a GameStates,
    pub name: &'a str,
}

impl LocalFile for State<'_> {
    fn stamp(&self) -> io::Result<Option<Stamp>> {
        match std::fs::metadata(self.states.path(self.name)) {
            Ok(meta) => Ok(Some(Stamp::of(&meta))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        self.states.read(self.name)
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        self.states.write(self.name, data)
    }

    fn remove(&self) -> io::Result<()> {
        remove_file(&self.states.path(self.name))
    }
}

/// Whether this console loads a storage's copy, as the writer file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    Yes,
    /// It does not, or nothing says who wrote the copy.
    No,
    /// It does when the copy's bytes have this SHA-256. The writer file
    /// names the file at another version, as another protocol gives it.
    IfHash(String),
}

/// Every remote version is one this console can load, as for Saves.
pub fn any_version(_: &str) -> Load {
    Load::Yes
}

/// The bytes and the version of a storage's copy that a Sync read.
type Fetched = (Vec<u8>, String);

/// Whether this console loads the storage's copy of `remote` at
/// `version`, by `usable`. A copy that the writer file names by its hash
/// only is read and hashed, unless the record has its hash already. The
/// bytes read come back with the answer, so that the Sync does not read
/// them again.
pub async fn loads(
    share: &dyn Share,
    remote: &str,
    usable: &dyn Fn(&str) -> Load,
    record: &mut Record,
    tmp: &Path,
    version: &str,
) -> Result<(bool, Option<Fetched>)> {
    let hash = match usable(version) {
        Load::Yes => return Ok((true, None)),
        Load::No => return Ok((false, None)),
        Load::IfHash(hash) => hash,
    };
    if let Some(known) = record.remote_hash(remote, version) {
        return Ok((known == hash, None));
    }
    let (data, read) = fetch(share, remote, tmp).await?;
    if read != version {
        return Err(Changed.into());
    }
    let got = sha256(&data);
    let yes = got == hash;
    record.keep_remote_hash(remote, version, got);
    Ok((yes, Some((data, read))))
}

/// The storage's copy of `remote`: the one [`loads`] read, or a new read.
async fn remote_copy(
    share: &dyn Share,
    remote: &str,
    tmp: &Path,
    read: Option<Fetched>,
) -> Result<Fetched> {
    match read {
        Some(read) => Ok(read),
        None => fetch(share, remote, tmp).await,
    }
}

/// What a Sync did with a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The two sides were in step, or are now without a copy.
    InStep,
    Uploaded,
    Downloaded,
    /// Both sides changed since the last Sync. Neither was written.
    Conflict,
    /// The file is on neither side.
    Gone,
    /// The user kept the storage's copy, which this console cannot load,
    /// and the copy here was deleted.
    Removed,
}

/// The copy of a file in Conflict that the user keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// This console's.
    Here,
    /// The Sync storage's.
    There,
}

/// A file of a Sync: its path on the storage, the file on this console,
/// and whether this console can load a remote version.
pub struct Pair<'a> {
    pub remote: &'a str,
    pub local: &'a dyn LocalFile,
    pub usable: &'a dyn Fn(&str) -> Load,
}

/// Brings the two sides of `pair` in step, on `share`, and keeps the
/// result in `record`. Downloads go through a file in `tmp`.
pub async fn sync(
    share: &dyn Share,
    pair: &Pair<'_>,
    record: &mut Record,
    tmp: &Path,
) -> Result<Outcome> {
    match attempt(share, pair, record, tmp).await {
        Err(e) if e.is::<Changed>() => {
            tracing::info!("{} changed during the Sync: reading it again", pair.remote);
            attempt(share, pair, record, tmp).await
        }
        other => other,
    }
}

/// One pass of [`sync`].
async fn attempt(
    share: &dyn Share,
    pair: &Pair<'_>,
    record: &mut Record,
    tmp: &Path,
) -> Result<Outcome> {
    let Pair {
        remote,
        local,
        usable,
    } = *pair;
    let now = record::now();
    let known = record.get(remote).cloned();
    let stamp = local.stamp()?;
    // The local bytes, once read.
    let mut bytes = None;
    let local_side = match (stamp, &known) {
        (None, _) => Side::Missing,
        (Some(s), Some(e)) if s == e.stamp && !e.racy => Side::Same,
        (Some(s), Some(e)) => {
            // A stamp that is racy may hide a rewrite in the same time step.
            let data = local.read()?;
            let same = sha256(&data) == e.hash;
            bytes = Some(data);
            if same {
                record.restamp(remote, s);
                Side::Same
            } else {
                Side::Changed
            }
        }
        (Some(_), None) => Side::Changed,
    };
    let version = share.version(remote).await?;
    let mut read = None;
    let remote_side = match (&version, &known) {
        (None, _) => Remote::Missing,
        (Some(v), Some(e)) if *v == e.version => Remote::Same,
        (Some(v), _) if record.declined(remote) == Some(v.as_str()) => Remote::Declined,
        (Some(v), _) => {
            let (yes, got) = loads(share, remote, usable, record, tmp, v).await?;
            read = got;
            if yes {
                Remote::Changed
            } else {
                Remote::Unusable
            }
        }
    };
    let plan = decide::plan(local_side, remote_side, record.in_conflict(remote));
    let local_bytes = |bytes: Option<Vec<u8>>| match bytes {
        Some(data) => Ok(data),
        None => local.read(),
    };
    match plan {
        Plan::Nothing => Ok(Outcome::InStep),
        Plan::Forget => {
            record.forget(remote);
            Ok(Outcome::Gone)
        }
        Plan::Upload => {
            let stamp = stamp.context("no local file to upload")?;
            let data = local_bytes(bytes)?;
            let expect = version.map_or(Expect::Absent, Expect::Version);
            let version = share.put(remote, &data, expect).await?;
            let entry = entry(stamp, sha256(&data), version, now);
            record.set(remote, entry);
            Ok(Outcome::Uploaded)
        }
        Plan::Download => {
            let (data, version) = remote_copy(share, remote, tmp, read).await?;
            local.write(&data)?;
            let stamp = local.stamp()?.context("the file just written is missing")?;
            let entry = entry(stamp, sha256(&data), version, now);
            record.set(remote, entry);
            // The record follows the file at once: a stop before the save
            // at the end of the Sync would leave the record behind the Save.
            record.save()?;
            Ok(Outcome::Downloaded)
        }
        Plan::Conflict => {
            let version = version.context("no remote file in conflict")?;
            mark_conflict(share, record, remote, &version, true).await;
            Ok(Outcome::Conflict)
        }
        Plan::Compare => {
            let stamp = stamp.context("no local file to compare")?;
            let mine = local_bytes(bytes)?;
            let (theirs, version) = remote_copy(share, remote, tmp, read).await?;
            let hash = sha256(&mine);
            let their_hash = sha256(&theirs);
            if hash == their_hash {
                record.set(remote, entry(stamp, hash, version, now));
                Ok(Outcome::InStep)
            } else {
                let unusable = remote_side == Remote::Unusable;
                mark_conflict(share, record, remote, &version, unusable).await;
                record.keep_remote_hash(remote, &version, their_hash);
                Ok(Outcome::Conflict)
            }
        }
    }
}

/// The entry of a file that is in step at `now`, with its stamp and hash.
fn entry(stamp: Stamp, hash: String, version: String, now: u64) -> Entry {
    Entry {
        racy: record::is_racy(stamp, now),
        ..Entry::now(stamp, hash, version)
    }
}

/// Marks the file at `remote` in Conflict with the storage's copy at
/// `version`, with the copy's size and time for the dialog. A server that
/// does not give them leaves the dialog without them.
async fn mark_conflict(
    share: &dyn Share,
    record: &mut Record,
    remote: &str,
    version: &str,
    unusable: bool,
) {
    record.mark_conflict(remote, version, unusable);
    match share.stat(remote).await {
        Ok(Some(stat)) => record.describe_copy(remote, &stat.version, stat.size, stat.time),
        Ok(None) => {}
        Err(e) => tracing::debug!("{remote}: {e:#}"),
    }
}

/// Ends the Conflict of `pair` with the copy `keep`, which takes the
/// other's place. The storage's copy must still be the version that the
/// Sync found in Conflict, the one the user chose from: a newer one is the
/// error [`Changed`], and the file stays in Conflict until the next Sync
/// shows it. When this console cannot load the storage's copy, keeping it
/// deletes the copy here. A file no longer in Conflict, or missing on one
/// side, gets a plain [`sync`], except that keeping this console's copy
/// without one is an error: nothing is written and the Conflict stays.
pub async fn resolve(
    share: &dyn Share,
    pair: &Pair<'_>,
    record: &mut Record,
    tmp: &Path,
    keep: Keep,
) -> Result<Outcome> {
    let Pair {
        remote,
        local,
        usable,
    } = *pair;
    let Some(seen) = record.conflict(remote).map(|t| t.version.clone()) else {
        return sync(share, pair, record, tmp).await;
    };
    // Nothing here to keep: the storage's copy and the Conflict stay as they are.
    if keep == Keep::Here && local.stamp()?.is_none() {
        return Err(anyhow::anyhow!(tr!(
            "There is no copy on this console to keep. Choose the copy on the Sync storage."
        )));
    }
    let (Some(stamp), Some(version)) = (local.stamp()?, share.version(remote).await?) else {
        record.forget(remote);
        return sync(share, pair, record, tmp).await;
    };
    if version != seen {
        return Err(Changed.into());
    }
    match keep {
        Keep::Here => {
            let data = local.read()?;
            let version = share.put(remote, &data, Expect::Version(version)).await?;
            let entry = entry(stamp, sha256(&data), version, record::now());
            record.set(remote, entry);
            Ok(Outcome::Uploaded)
        }
        Keep::There => {
            let (yes, read) = loads(share, remote, usable, record, tmp, &version).await?;
            if !yes {
                local.remove()?;
                record.forget(remote);
                return Ok(Outcome::Removed);
            }
            let (data, version) = remote_copy(share, remote, tmp, read).await?;
            if version != seen {
                return Err(Changed.into());
            }
            local.write(&data)?;
            let stamp = local.stamp()?.context("the file just written is missing")?;
            let entry = entry(stamp, sha256(&data), version, record::now());
            record.set(remote, entry);
            Ok(Outcome::Downloaded)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use super::*;
    use crate::finder::transport::test::memory::Memory;

    /// A local file in memory. Each write gives it a new time.
    #[derive(Default)]
    struct Mem {
        file: RefCell<Option<(Vec<u8>, Stamp)>>,
        writes: RefCell<u64>,
    }

    impl Mem {
        fn set(&self, data: &[u8]) {
            let mut n = self.writes.borrow_mut();
            *n += 1;
            let stamp = Stamp {
                size: data.len() as u64,
                mtime: *n,
            };
            *self.file.borrow_mut() = Some((data.to_vec(), stamp));
        }

        /// Writes `data` with the time `mtime`, as a write in that time step.
        fn set_at(&self, data: &[u8], mtime: u64) {
            let stamp = Stamp {
                size: data.len() as u64,
                mtime,
            };
            *self.file.borrow_mut() = Some((data.to_vec(), stamp));
        }

        fn data(&self) -> Option<Vec<u8>> {
            self.file.borrow().as_ref().map(|f| f.0.clone())
        }
    }

    impl LocalFile for Mem {
        fn stamp(&self) -> io::Result<Option<Stamp>> {
            Ok(self.file.borrow().as_ref().map(|f| f.1))
        }

        fn read(&self) -> io::Result<Vec<u8>> {
            self.data().ok_or_else(|| io::ErrorKind::NotFound.into())
        }

        fn write(&self, data: &[u8]) -> io::Result<()> {
            self.set(data);
            Ok(())
        }

        fn remove(&self) -> io::Result<()> {
            *self.file.borrow_mut() = None;
            Ok(())
        }
    }

    const PATH: &str = "Saves/gba/Game.srm";

    fn pair<'a>(local: &'a dyn LocalFile, usable: &'a dyn Fn(&str) -> Load) -> Pair<'a> {
        Pair {
            remote: PATH,
            local,
            usable,
        }
    }

    struct Setup {
        dir: PathBuf,
        share: Memory,
        record: Record,
    }

    impl Setup {
        fn new(name: &str) -> Setup {
            let dir =
                std::env::temp_dir().join(format!("kiln-test-sync-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let record = Record::open(&dir, "memory://");
            Setup {
                dir,
                share: Memory::default(),
                record,
            }
        }

        fn sync(&mut self, local: &Mem) -> Outcome {
            self.sync_with(local, &any_version)
        }

        fn resolve(&mut self, local: &Mem, keep: Keep) -> Result<Outcome> {
            self.resolve_with(local, &any_version, keep)
        }

        fn resolve_with(
            &mut self,
            local: &Mem,
            usable: &dyn Fn(&str) -> Load,
            keep: Keep,
        ) -> Result<Outcome> {
            let tmp = self.dir.join("tmp");
            let pair = pair(local, usable);
            run(resolve(&self.share, &pair, &mut self.record, &tmp, keep))
        }

        fn sync_with(&mut self, local: &Mem, usable: &dyn Fn(&str) -> Load) -> Outcome {
            let tmp = self.dir.join("tmp");
            run(sync(
                &self.share,
                &pair(local, usable),
                &mut self.record,
                &tmp,
            ))
            .expect("sync")
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn a_save_on_one_side_is_copied_to_the_other() {
        let mut s = Setup::new("copy");
        let here = Mem::default();
        here.set(b"mine");
        assert_eq!(s.sync(&here), Outcome::Uploaded);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"mine"[..]));
        assert_eq!(s.sync(&here), Outcome::InStep);

        // Another console with no copy gets it.
        let mut other = Record::open(&s.dir.join("other"), "memory://");
        let there = Mem::default();
        let tmp = s.dir.join("tmp");
        let got = run(sync(
            &s.share,
            &pair(&there, &any_version),
            &mut other,
            &tmp,
        ))
        .expect("sync");
        assert_eq!(got, Outcome::Downloaded);
        assert_eq!(there.data().as_deref(), Some(&b"mine"[..]));
        let left: Vec<_> = std::fs::read_dir(&tmp).expect("tmp").collect();
        assert!(left.is_empty(), "the download's file is gone");
    }

    #[test]
    fn the_side_that_changed_wins() {
        let mut s = Setup::new("changed");
        let here = Mem::default();
        here.set(b"one");
        s.sync(&here);
        here.set(b"two");
        assert_eq!(s.sync(&here), Outcome::Uploaded);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"two"[..]));
        s.share.add(PATH, b"three");
        assert_eq!(s.sync(&here), Outcome::Downloaded);
        assert_eq!(here.data().as_deref(), Some(&b"three"[..]));
        // A new time with the same bytes is no change.
        here.set(b"three");
        assert_eq!(s.sync(&here), Outcome::InStep);
        assert_eq!(s.sync(&here), Outcome::InStep);
    }

    #[test]
    fn a_rewrite_in_the_same_time_step_is_found() {
        let mut s = Setup::new("racy");
        let here = Mem::default();
        // A FAT card keeps two-second steps: this write and the next, of
        // the same size, have the same stamp.
        let step = record::now();
        here.set_at(b"one!", step);
        assert_eq!(s.sync(&here), Outcome::Uploaded);
        here.set_at(b"two!", step);
        assert_eq!(s.sync(&here), Outcome::Uploaded);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"two!"[..]));
    }

    #[test]
    fn both_sides_changed_is_a_conflict_until_they_match() {
        let mut s = Setup::new("conflict");
        let here = Mem::default();
        here.set(b"base");
        s.sync(&here);
        here.set(b"mine");
        s.share.add(PATH, b"theirs");
        assert_eq!(s.sync(&here), Outcome::Conflict);
        assert!(s.record.in_conflict(PATH));
        let theirs = s.record.conflict(PATH).expect("conflict");
        assert_eq!(
            (theirs.size, theirs.time),
            (Some(6), None),
            "the storage's copy"
        );
        assert_eq!(here.data().as_deref(), Some(&b"mine"[..]));
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"theirs"[..]));
        // A later change on one side does not end it.
        here.set(b"mine again");
        assert_eq!(s.sync(&here), Outcome::Conflict);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"theirs"[..]));
        // The same bytes on both sides do.
        here.set(b"theirs");
        assert_eq!(s.sync(&here), Outcome::InStep);
        assert!(!s.record.in_conflict(PATH));
        assert_eq!(s.sync(&here), Outcome::InStep);
    }

    /// A Setup with the file in Conflict: "mine" here, "theirs" there.
    fn in_conflict(name: &str) -> (Setup, Mem) {
        let mut s = Setup::new(name);
        let here = Mem::default();
        here.set(b"base");
        s.sync(&here);
        here.set(b"mine");
        s.share.add(PATH, b"theirs");
        assert_eq!(s.sync(&here), Outcome::Conflict);
        (s, here)
    }

    #[test]
    fn keeping_one_copy_overwrites_the_other() {
        let (mut s, here) = in_conflict("keep-here");
        assert_eq!(
            s.resolve(&here, Keep::Here).expect("resolve"),
            Outcome::Uploaded
        );
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"mine"[..]));
        assert!(!s.record.in_conflict(PATH));
        assert_eq!(s.sync(&here), Outcome::InStep);

        let (mut s, here) = in_conflict("keep-there");
        assert_eq!(
            s.resolve(&here, Keep::There).expect("resolve"),
            Outcome::Downloaded
        );
        assert_eq!(here.data().as_deref(), Some(&b"theirs"[..]));
        assert!(!s.record.in_conflict(PATH));
        assert_eq!(s.sync(&here), Outcome::InStep);
    }

    #[test]
    fn a_copy_newer_than_the_one_chosen_from_is_not_overwritten() {
        let (mut s, here) = in_conflict("newer");
        s.share.add(PATH, b"third console");
        let e = s.resolve(&here, Keep::Here).expect_err("changed");
        assert!(e.is::<Changed>());
        assert!(s.record.in_conflict(PATH));
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"third console"[..]));
        assert!(s.resolve(&here, Keep::There).is_err());
        assert_eq!(here.data().as_deref(), Some(&b"mine"[..]));
        // The next Sync shows the newer copy, which can be chosen.
        assert_eq!(s.sync(&here), Outcome::Conflict);
        assert_eq!(
            s.resolve(&here, Keep::There).expect("resolve"),
            Outcome::Downloaded
        );
        assert_eq!(here.data().as_deref(), Some(&b"third console"[..]));
    }

    #[test]
    fn keeping_a_copy_this_console_cannot_load_deletes_the_one_here() {
        let mut s = Setup::new("keep-unusable");
        s.share.add(PATH, b"another core");
        let v1 = s.share.version_now(PATH).expect("version");
        let not_v1 = |v: &str| if v == v1 { Load::No } else { Load::Yes };
        let here = Mem::default();
        here.set(b"mine");
        assert_eq!(s.sync_with(&here, &not_v1), Outcome::Conflict);
        assert!(s.record.conflict(PATH).is_some_and(|t| t.unusable));
        let got = s
            .resolve_with(&here, &not_v1, Keep::There)
            .expect("resolve");
        assert_eq!(got, Outcome::Removed);
        assert_eq!(here.data(), None);
        assert_eq!(s.sync_with(&here, &not_v1), Outcome::InStep);
        assert_eq!(here.data(), None, "still not downloaded");
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"another core"[..]));
    }

    #[test]
    fn a_file_out_of_conflict_gets_a_plain_sync() {
        let mut s = Setup::new("resolve-plain");
        let here = Mem::default();
        here.set(b"mine");
        assert_eq!(
            s.resolve(&here, Keep::There).expect("resolve"),
            Outcome::Uploaded
        );
    }

    #[test]
    fn keeping_this_console_without_a_local_copy_is_an_error() {
        let (mut s, here) = in_conflict("keep-here-missing");
        here.remove().expect("remove");
        let e = s.resolve(&here, Keep::Here).expect_err("no copy to keep");
        assert!(e.to_string().contains("no copy on this console"), "{e}");
        assert!(s.record.in_conflict(PATH));
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"theirs"[..]));
        assert_eq!(here.data(), None, "nothing is created here");
    }

    #[test]
    fn keeping_the_storage_copy_without_a_local_one_downloads_it() {
        let (mut s, here) = in_conflict("keep-there-missing");
        here.remove().expect("remove");
        assert_eq!(
            s.resolve(&here, Keep::There).expect("resolve"),
            Outcome::Downloaded
        );
        assert_eq!(here.data().as_deref(), Some(&b"theirs"[..]));
        assert!(!s.record.in_conflict(PATH));
    }

    #[test]
    fn a_first_sync_records_a_file_that_is_the_same_on_both_sides() {
        let mut s = Setup::new("first");
        let here = Mem::default();
        here.set(b"same");
        s.share.add(PATH, b"same");
        assert_eq!(s.sync(&here), Outcome::InStep);
        assert!(s.record.get(PATH).is_some());
        let other = Mem::default();
        other.set(b"other");
        let mut s = Setup::new("first-differs");
        s.share.add(PATH, b"same");
        assert_eq!(s.sync(&other), Outcome::Conflict);
    }

    #[test]
    fn a_deleted_save_comes_back() {
        let mut s = Setup::new("deleted");
        let here = Mem::default();
        here.set(b"sram");
        s.sync(&here);
        *here.file.borrow_mut() = None;
        assert_eq!(s.sync(&here), Outcome::Downloaded);
        assert_eq!(here.data().as_deref(), Some(&b"sram"[..]));
        s.share.remove(PATH);
        assert_eq!(s.sync(&here), Outcome::Uploaded);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"sram"[..]));
        *here.file.borrow_mut() = None;
        s.share.remove(PATH);
        assert_eq!(s.sync(&here), Outcome::Gone);
        assert!(s.record.get(PATH).is_none());
    }

    #[test]
    fn a_new_file_from_another_console_during_the_sync_is_not_overwritten() {
        let mut s = Setup::new("race");
        let here = Mem::default();
        here.set(b"mine");
        // Another console writes the file between Kiln's read of the
        // storage and its rename: the rename refuses, and the second pass
        // finds a file on both sides.
        *s.share.race.lock().unwrap() = Some((PATH.into(), b"theirs".to_vec()));
        assert_eq!(s.sync(&here), Outcome::Conflict);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"theirs"[..]));
        assert_eq!(here.data().as_deref(), Some(&b"mine"[..]));
    }

    #[test]
    fn a_file_this_console_cannot_load_stays_on_the_storage() {
        let mut s = Setup::new("unusable");
        let here = Mem::default();
        s.share.add(PATH, b"another core");
        let v1 = s.share.version_now(PATH).expect("version");
        let not_v1 = |v: &str| if v == v1 { Load::No } else { Load::Yes };
        assert_eq!(s.sync_with(&here, &not_v1), Outcome::InStep);
        assert_eq!(here.data(), None, "not downloaded");
        here.set(b"mine");
        assert_eq!(s.sync_with(&here, &not_v1), Outcome::Conflict);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"another core"[..]));
        // A file of this console's core comes down.
        let mut s = Setup::new("usable");
        s.share.add(PATH, b"same core");
        let there = Mem::default();
        assert_eq!(s.sync(&there), Outcome::Downloaded);
    }

    fn reads(s: &Setup) -> u32 {
        s.share.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn a_copy_that_the_writer_names_by_its_bytes_comes_down() {
        let mut s = Setup::new("by-hash");
        s.share.add(PATH, b"state");
        let hash = sha256(b"state");
        let by_hash = |_: &str| Load::IfHash(hash.clone());
        let here = Mem::default();
        assert_eq!(s.sync_with(&here, &by_hash), Outcome::Downloaded);
        assert_eq!(here.data().as_deref(), Some(&b"state"[..]));
        assert_eq!(reads(&s), 1, "read once, to check it and to write it");
    }

    #[test]
    fn keeping_a_copy_that_the_writer_names_by_its_bytes_downloads_it() {
        let (mut s, here) = in_conflict("keep-by-hash");
        let hash = sha256(b"theirs");
        let by_hash = |_: &str| Load::IfHash(hash.clone());
        let got = s
            .resolve_with(&here, &by_hash, Keep::There)
            .expect("resolve");
        assert_eq!(got, Outcome::Downloaded);
        assert_eq!(here.data().as_deref(), Some(&b"theirs"[..]));
        assert!(!s.record.in_conflict(PATH));
    }

    #[test]
    fn a_copy_with_other_bytes_is_read_once_and_stays_on_the_storage() {
        let mut s = Setup::new("other-hash");
        s.share.add(PATH, b"overwritten by a computer");
        let by_hash = |_: &str| Load::IfHash(sha256(b"state"));
        let here = Mem::default();
        assert_eq!(s.sync_with(&here, &by_hash), Outcome::InStep);
        assert_eq!(here.data(), None);
        assert_eq!(s.sync_with(&here, &by_hash), Outcome::InStep);
        assert_eq!(reads(&s), 1, "the record keeps the copy's hash");
    }

    #[test]
    fn the_same_bytes_of_another_core_are_in_step() {
        let mut s = Setup::new("unusable-same");
        s.share.add(PATH, b"same");
        let never = |_: &str| Load::No;
        let here = Mem::default();
        here.set(b"same");
        assert_eq!(s.sync_with(&here, &never), Outcome::InStep);
        assert!(s.record.get(PATH).is_some());
        // Other bytes are a Conflict, compared once.
        let mut s = Setup::new("unusable-other");
        s.share.add(PATH, b"theirs");
        here.set(b"mine");
        assert_eq!(s.sync_with(&here, &never), Outcome::Conflict);
        assert!(s.record.conflict(PATH).is_some_and(|t| t.unusable));
        assert_eq!(s.sync_with(&here, &never), Outcome::Conflict);
        assert_eq!(reads(&s), 1);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"theirs"[..]));
    }

    #[test]
    fn a_declined_file_is_not_downloaded_again() {
        let mut s = Setup::new("declined");
        let here = Mem::default();
        here.set(b"state");
        s.sync(&here);
        *here.file.borrow_mut() = None;
        s.record.decline(PATH);
        assert_eq!(s.sync(&here), Outcome::InStep);
        assert_eq!(here.data(), None);
        // A new file of this console replaces it.
        here.set(b"new state");
        assert_eq!(s.sync(&here), Outcome::Uploaded);
        assert_eq!(s.share.data(PATH).as_deref(), Some(&b"new state"[..]));
        assert_eq!(s.record.declined(PATH), None);
        // Another console's newer file comes down as usual.
        s.record.decline(PATH);
        *here.file.borrow_mut() = None;
        s.share.add(PATH, b"from another console");
        assert_eq!(s.sync(&here), Outcome::Downloaded);
    }

    #[test]
    fn the_record_keeps_what_the_sync_did() {
        let mut s = Setup::new("saved");
        let here = Mem::default();
        here.set(b"sram");
        s.sync(&here);
        s.record.save().expect("save");
        let mut again = Record::open(&s.dir, "memory://");
        let tmp = s.dir.join("tmp");
        let got = run(sync(&s.share, &pair(&here, &any_version), &mut again, &tmp)).expect("sync");
        assert_eq!(got, Outcome::InStep);
    }

    #[test]
    fn syncs_a_save_on_the_card() {
        let mut s = Setup::new("card");
        let saves = GameSaves::new(crate::library::retroarch::GameFiles {
            core: crate::library::retroarch::Core::named("gpSP"),
            saves: s.dir.join("saves/gpSP"),
            states: Some(s.dir.join("states/gpSP")),
            stem: "Game".into(),
            save: crate::library::retroarch::SaveAdapter::Srm,
        });
        let save = Save {
            saves: &saves,
            kind: Kind::Srm,
        };
        let tmp = s.dir.join("tmp");
        let got = run(sync(
            &s.share,
            &pair(&save, &any_version),
            &mut s.record,
            &tmp,
        ))
        .expect("sync");
        assert_eq!(got, Outcome::Gone, "no Save on either side");
        s.share.add(PATH, b"from another console");
        let got = run(sync(
            &s.share,
            &pair(&save, &any_version),
            &mut s.record,
            &tmp,
        ))
        .expect("sync");
        assert_eq!(got, Outcome::Downloaded);
        let file = s.dir.join("saves/gpSP/Game.srm");
        assert_eq!(std::fs::read(&file).expect("save"), b"from another console");
        let got = run(sync(
            &s.share,
            &pair(&save, &any_version),
            &mut s.record,
            &tmp,
        ))
        .expect("sync");
        assert_eq!(got, Outcome::InStep, "the stamp of the written file");
    }
}
