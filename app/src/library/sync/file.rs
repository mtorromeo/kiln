//! The Sync of one file between this console and a share.
//!
//! [`sync`] reads the two sides, takes the [`Plan`] of [`decide::plan`]
//! and carries it out. Both sides are written to a temporary name and
//! renamed: on the share by [`Share::put`], on the console by the
//! [`LocalFile`]. A write to the share expects the version it read just
//! before. When another console wrote in between, the share refuses the
//! write, and Kiln reads both sides and decides again, once.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use anyhow::{Context as _, Result};

use super::decide::{self, Plan, Side};
use super::record::{self, Entry, Record, Stamp};
use crate::finder::transport::share::{Changed, Expect, Share};
use crate::finder::transport::{Control, Progress, RemoteFile, Resume};
use crate::library::saves::{GameSaves, Kind};

/// A file on this console, as a Sync sees it.
pub trait LocalFile {
    /// The file's size and time, `None` when it does not exist.
    fn stamp(&self) -> io::Result<Option<Stamp>>;
    /// The bytes that the Sync storage keeps.
    fn read(&self) -> io::Result<Vec<u8>>;
    /// Writes `data` in place of the file.
    fn write(&self, data: &[u8]) -> io::Result<()>;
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
}

/// Brings `local` in step with the file at `remote` on `share`, and keeps
/// the result in `record`. Downloads go through a file in `tmp`.
pub async fn sync(
    share: &dyn Share,
    remote: &str,
    local: &dyn LocalFile,
    record: &mut Record,
    tmp: &Path,
) -> Result<Outcome> {
    match attempt(share, remote, local, record, tmp).await {
        Err(e) if e.is::<Changed>() => {
            tracing::info!("{remote} changed during the Sync: reading it again");
            attempt(share, remote, local, record, tmp).await
        }
        other => other,
    }
}

/// One pass of [`sync`].
async fn attempt(
    share: &dyn Share,
    remote: &str,
    local: &dyn LocalFile,
    record: &mut Record,
    tmp: &Path,
) -> Result<Outcome> {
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
            let same = record::hash(&data) == e.hash;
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
    let remote_side = match (&version, &known) {
        (None, _) => Side::Missing,
        (Some(v), Some(e)) if *v == e.version => Side::Same,
        (Some(_), _) => Side::Changed,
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
            let entry = entry(stamp, record::hash(&data), version, now);
            record.set(remote, entry);
            Ok(Outcome::Uploaded)
        }
        Plan::Download => {
            let (data, version) = fetch(share, remote, tmp).await?;
            local.write(&data)?;
            let stamp = local.stamp()?.context("the file just written is missing")?;
            let entry = entry(stamp, record::hash(&data), version, now);
            record.set(remote, entry);
            // The record follows the file at once: a stop before the save
            // at the end of the Sync would leave the record behind the Save.
            record.save()?;
            Ok(Outcome::Downloaded)
        }
        Plan::Compare => {
            let stamp = stamp.context("no local file to compare")?;
            let mine = local_bytes(bytes)?;
            let (theirs, version) = fetch(share, remote, tmp).await?;
            let hash = record::hash(&mine);
            if hash == record::hash(&theirs) {
                record.set(remote, entry(stamp, hash, version, now));
                Ok(Outcome::InStep)
            } else {
                record.mark_conflict(remote);
                Ok(Outcome::Conflict)
            }
        }
    }
}

/// The entry of a file that is in step at `now`, with its stamp and hash.
fn entry(stamp: Stamp, hash: String, version: String, now: u64) -> Entry {
    Entry {
        racy: record::is_racy(stamp, now),
        stamp,
        hash,
        version,
    }
}

/// The bytes and version of the file at `path` on `share`, read through a
/// temporary file in `tmp`.
async fn fetch(share: &dyn Share, path: &str, tmp: &Path) -> Result<(Vec<u8>, String)> {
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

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
    }

    const PATH: &str = "Saves/gba/Game.srm";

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
            let tmp = self.dir.join("tmp");
            run(sync(&self.share, PATH, local, &mut self.record, &tmp)).expect("sync")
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
        let got = run(sync(&s.share, PATH, &there, &mut other, &tmp)).expect("sync");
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
    fn the_record_keeps_what_the_sync_did() {
        let mut s = Setup::new("saved");
        let here = Mem::default();
        here.set(b"sram");
        s.sync(&here);
        s.record.save().expect("save");
        let mut again = Record::open(&s.dir, "memory://");
        let tmp = s.dir.join("tmp");
        let got = run(sync(&s.share, PATH, &here, &mut again, &tmp)).expect("sync");
        assert_eq!(got, Outcome::InStep);
    }

    #[test]
    fn syncs_a_save_on_the_card() {
        let mut s = Setup::new("card");
        let saves = GameSaves::new(crate::library::retroarch::GameFiles {
            library_name: "gpSP".into(),
            saves: s.dir.join("saves/gpSP"),
            states: s.dir.join("states/gpSP"),
            stem: "Game".into(),
        });
        let save = Save {
            saves: &saves,
            kind: Kind::Srm,
        };
        let tmp = s.dir.join("tmp");
        let got = run(sync(&s.share, PATH, &save, &mut s.record, &tmp)).expect("sync");
        assert_eq!(got, Outcome::Gone, "no Save on either side");
        s.share.add(PATH, b"from another console");
        let got = run(sync(&s.share, PATH, &save, &mut s.record, &tmp)).expect("sync");
        assert_eq!(got, Outcome::Downloaded);
        let file = s.dir.join("saves/gpSP/Game.srm");
        assert_eq!(std::fs::read(&file).expect("save"), b"from another console");
        let got = run(sync(&s.share, PATH, &save, &mut s.record, &tmp)).expect("sync");
        assert_eq!(got, Outcome::InStep, "the stamp of the written file");
    }
}
