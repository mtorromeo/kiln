//! The record of one Sync storage: what Kiln knew of each file at the last
//! Sync that brought it in step.
//!
//! An entry has the local file's size and modification time, the SHA-256
//! of its bytes (uncompressed, for a Save), and the remote file's version.
//! The size and time tell cheaply whether the local file may have changed.
//! The hash tells whether it did. An entry whose time is too close to the
//! Sync that wrote it is racy (see [`is_racy`]) and is checked by its
//! hash. The record also has the files in Conflict, each with a
//! [`Theirs`]: the version of the storage's copy that a Sync saw, which
//! the user's choice of a copy is about, and its writer, which the dialog
//! names.
//!
//! Each Sync storage has its own file, `sync/<key>.json` in Kiln's folder,
//! where `<key>` comes from the storage's URL. Going back to a storage
//! finds its record again. A record that cannot be read is empty, and the
//! next Sync follows the rules of a first Sync, which copy nothing over a
//! file that differs.
//!
//! The record also keeps the SHA-256 of each storage's copy that a Sync
//! read without bringing it in step, by its version: a copy that a
//! Savestate's writer entry names by its bytes only, or the copy of a
//! file in Conflict. A later Sync then knows the copy's bytes without
//! reading it again.
//!
//! A Savestate that the user deleted from this console only, and left on
//! the storage, is declined: the record keeps the version deleted, and no
//! Sync downloads that version again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::layout::Game;
use super::writers::Writer;

/// The time step of a FAT card, the storage of the consoles' Saves: a file
/// written within one step keeps the same modification time.
const TIME_STEP_NS: u64 = 2_000_000_000;

/// The current time, in nanoseconds since 1970.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Whether a file with `stamp`, taken at `now`, may keep its stamp after
/// another write in the same time step. Such an entry is checked by its
/// hash at the next Sync, so a Save rewritten within the step is found.
pub fn is_racy(stamp: Stamp, now: u64) -> bool {
    now.saturating_sub(stamp.mtime) < TIME_STEP_NS
}

/// The size and modification time of a local file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub size: u64,
    /// Nanoseconds since 1970.
    pub mtime: u64,
}

impl Stamp {
    pub fn of(meta: &std::fs::Metadata) -> Stamp {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        Stamp {
            size: meta.len(),
            mtime,
        }
    }
}

/// A file at its last Sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub stamp: Stamp,
    pub hash: String,
    /// The remote file's version.
    pub version: String,
    /// The stamp is racy: see [`is_racy`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub racy: bool,
    /// When a Sync brought the two sides in step, in seconds since 1970 by
    /// this console's clock. Only shown to the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced: Option<u64>,
    /// The Console name of the console that wrote the copy in step, when
    /// the storage said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
}

impl Entry {
    /// A file in step now, with a writer still unknown.
    pub fn now(stamp: Stamp, hash: String, version: String) -> Entry {
        let synced = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs());
        Entry {
            stamp,
            hash,
            version,
            racy: false,
            synced,
            writer: None,
        }
    }
}

/// The storage's copy of a file in Conflict, as the last Sync saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theirs {
    pub version: String,
    /// This console cannot load it: a Savestate of another core.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unusable: bool,
    /// Who wrote it, when the writer file says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<Writer>,
    /// Its size, when the server gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// When it changed on the storage, in seconds since 1970 by the
    /// server's clock, when the server gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<u64>,
}

/// The bytes of one version of a storage's copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Hashed {
    version: String,
    hash: String,
}

/// What the record file holds.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    /// The files by their path on the Sync storage.
    files: BTreeMap<String, Entry>,
    /// The files in Conflict, by path.
    #[serde(default)]
    conflicts: BTreeMap<String, Theirs>,
    /// The versions this console declined, by path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    declined: BTreeMap<String, String>,
    /// The SHA-256 of storage's copies read and not in step, by path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hashes: BTreeMap<String, Hashed>,
    /// The games with a Game sync on this console, by their path in
    /// MainUI's form. The scan at start looks at their Saves.
    #[serde(default)]
    games: BTreeMap<PathBuf, Game>,
}

/// The record of one Sync storage.
#[derive(Debug)]
pub struct Record {
    file: PathBuf,
    data: Data,
}

impl Record {
    /// The record of the storage at `url`, in `dir`. It is empty when the
    /// file is missing or cannot be read.
    pub fn open(dir: &Path, url: &str) -> Record {
        let key = &crate::fsutil::sha256(url.as_bytes())[..16];
        let file = dir.join(format!("{key}.json"));
        let data = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("{}: {e}", file.display());
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        Record { file, data }
    }

    /// Writes the record to its file. The data is flushed to the card before
    /// the rename, and the folder after it, so a power cut leaves either the
    /// old record or the new one, never a rename that was lost.
    pub fn save(&self) -> anyhow::Result<()> {
        use std::io::Write as _;
        let json = serde_json::to_vec_pretty(&self.data)?;
        let dir = self.file.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let tmp = self.file.with_extension("json.tmp");
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &self.file)?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub fn get(&self, path: &str) -> Option<&Entry> {
        self.data.files.get(path)
    }

    /// Records the file at `path` as in step, out of Conflict.
    pub fn set(&mut self, path: &str, entry: Entry) {
        self.data.conflicts.remove(path);
        self.data.declined.remove(path);
        self.data.hashes.remove(path);
        self.data.files.insert(path.to_owned(), entry);
    }

    /// The paths of the record's files that start with `prefix`.
    pub fn paths_under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.data
            .files
            .range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            ))
            .map(|(p, _)| p.as_str())
            .take_while(move |p| p.starts_with(prefix))
    }

    /// Forgets the file at `path`, whose copy on this console the user
    /// deleted, and declines the version the record had of it.
    pub fn decline(&mut self, path: &str) {
        if let Some(e) = self.data.files.remove(path) {
            self.data.declined.insert(path.to_owned(), e.version);
        }
        self.data.conflicts.remove(path);
    }

    /// Declines `version` of the storage's copy of the file at `path`,
    /// which goes with a Save the user did not keep. The entry stays, so
    /// the copy here counts as in step and replaces the declined one.
    pub fn decline_version(&mut self, path: &str, version: &str) {
        self.data.conflicts.remove(path);
        self.data
            .declined
            .insert(path.to_owned(), version.to_owned());
    }

    /// The SHA-256 of the storage's copy of the file at `path` at
    /// `version`, when a Sync read that copy.
    pub fn remote_hash(&self, path: &str, version: &str) -> Option<&str> {
        let in_step = self.data.files.get(path).filter(|e| e.version == version);
        let read = self.data.hashes.get(path).filter(|h| h.version == version);
        in_step
            .map(|e| e.hash.as_str())
            .or(read.map(|h| h.hash.as_str()))
    }

    /// Keeps the SHA-256 of the storage's copy of the file at `path` at
    /// `version`, which a Sync read.
    pub fn keep_remote_hash(&mut self, path: &str, version: &str, hash: String) {
        let hashed = Hashed {
            version: version.to_owned(),
            hash,
        };
        self.data.hashes.insert(path.to_owned(), hashed);
    }

    /// The version of the file at `path` that this console declined.
    pub fn declined(&self, path: &str) -> Option<&str> {
        self.data.declined.get(path).map(String::as_str)
    }

    /// Keeps `console` as the writer of the copy of the file at `path`
    /// that is in step.
    pub fn set_writer(&mut self, path: &str, console: &str) {
        if let Some(e) = self.data.files.get_mut(path) {
            e.writer = Some(console.to_owned());
        }
    }

    /// Keeps a new stamp of a local file whose bytes did not change. The
    /// entry is racy again when the new stamp is within a time step of now.
    pub fn restamp(&mut self, path: &str, stamp: Stamp) {
        if let Some(e) = self.data.files.get_mut(path) {
            e.stamp = stamp;
            e.racy = is_racy(stamp, now());
        }
    }

    pub fn forget(&mut self, path: &str) {
        self.data.files.remove(path);
        self.data.conflicts.remove(path);
        self.data.declined.remove(path);
        self.data.hashes.remove(path);
    }

    pub fn in_conflict(&self, path: &str) -> bool {
        self.data.conflicts.contains_key(path)
    }

    /// The storage's copy of the file at `path`, when it is in Conflict.
    pub fn conflict(&self, path: &str) -> Option<&Theirs> {
        self.data.conflicts.get(path)
    }

    /// Marks the file at `path` in Conflict with the storage's copy at
    /// `version`. The writer of a version seen before stays.
    pub fn mark_conflict(&mut self, path: &str, version: &str, unusable: bool) {
        let theirs = self
            .data
            .conflicts
            .entry(path.to_owned())
            .or_insert_with(|| Theirs {
                version: version.to_owned(),
                unusable,
                writer: None,
                size: None,
                time: None,
            });
        if theirs.version != version {
            *theirs = Theirs {
                version: version.to_owned(),
                unusable,
                writer: None,
                size: None,
                time: None,
            };
        }
        theirs.unusable = unusable;
    }

    /// Keeps the size and time of the storage's copy of a file in
    /// Conflict, at `version`.
    pub fn describe_copy(
        &mut self,
        path: &str,
        version: &str,
        size: Option<u64>,
        time: Option<u64>,
    ) {
        if let Some(theirs) = self.data.conflicts.get_mut(path)
            && theirs.version == version
        {
            theirs.size = size;
            theirs.time = time;
        }
    }

    /// Keeps the writer of the storage's copy of a file in Conflict.
    pub fn describe_conflict(&mut self, path: &str, writer: Option<Writer>) {
        if let Some(theirs) = self.data.conflicts.get_mut(path) {
            theirs.writer = writer;
        }
    }

    pub fn has_conflicts(&self) -> bool {
        !self.data.conflicts.is_empty()
    }

    /// The paths in Conflict that start with `prefix`. A file of a first
    /// Sync may be in Conflict and have no entry.
    pub fn conflicts_under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.data
            .conflicts
            .range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            ))
            .map(|(p, _)| p.as_str())
            .take_while(move |p| p.starts_with(prefix))
    }

    /// Keeps `game` among the games whose Saves the scan at start reads.
    pub fn add_game(&mut self, game: &Game) {
        self.data.games.insert(game.rompath.clone(), game.clone());
    }

    pub fn games(&self) -> impl Iterator<Item = &Game> {
        self.data.games.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::sha256 as hash;

    #[test]
    fn a_record_comes_back_from_its_file() {
        let dir = std::env::temp_dir().join(format!("kiln-test-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = "webdav://nas/saves/";
        let mut r = Record::open(&dir, url);
        assert!(r.get("Saves/gba/Game.srm").is_none());
        let stamp = Stamp {
            size: 512,
            mtime: 1_700_000_000_000_000_000,
        };
        let mut entry = Entry::now(stamp, hash(b"sram"), "\"abc\"".into());
        entry.racy = true;
        entry.writer = Some("Miyoo Mini Flip 3fa2".into());
        r.set("Saves/gba/Game.srm", entry.clone());
        r.mark_conflict("Saves/gb/Other.srm", "v1", false);
        r.save().expect("save");
        let r = Record::open(&dir, url);
        assert_eq!(r.get("Saves/gba/Game.srm"), Some(&entry));
        assert!(r.in_conflict("Saves/gb/Other.srm"));
        assert_eq!(
            r.conflicts_under("Saves/gb/").collect::<Vec<_>>(),
            ["Saves/gb/Other.srm"]
        );
        // Another storage has its own record.
        assert!(
            Record::open(&dir, "smb://nas/saves/")
                .get("Saves/gba/Game.srm")
                .is_none()
        );
        std::fs::write(&r.file, "{").expect("damage");
        assert!(Record::open(&dir, url).get("Saves/gba/Game.srm").is_none());
        std::fs::remove_dir_all(&dir).expect("clean up");
    }

    #[test]
    fn a_stamp_of_the_time_step_of_its_sync_is_racy() {
        let t = 1_700_000_000_000_000_000;
        let stamp = Stamp { size: 1, mtime: t };
        assert!(is_racy(stamp, t));
        assert!(is_racy(stamp, t + TIME_STEP_NS - 1));
        assert!(!is_racy(stamp, t + TIME_STEP_NS));
    }

    #[test]
    fn a_conflict_keeps_the_writer_of_the_version_it_saw() {
        let dir = std::env::temp_dir().join(format!("kiln-test-theirs-{}", std::process::id()));
        let mut r = Record::open(&dir, "memory://");
        let path = "Saves/gba/Game.srm";
        let writer = Writer {
            version: "v1".into(),
            hash: None,
            console: "Miyoo Mini Flip 3fa2".into(),
            core: None,
            time: Some(1),
        };
        r.mark_conflict(path, "v1", false);
        r.describe_conflict(path, Some(writer.clone()));
        r.mark_conflict(path, "v1", false);
        assert_eq!(
            r.conflict(path).and_then(|t| t.writer.as_ref()),
            Some(&writer)
        );
        // A newer copy on the storage has a writer still unknown.
        r.mark_conflict(path, "v2", false);
        let theirs = r.conflict(path).expect("conflict");
        assert_eq!((theirs.version.as_str(), &theirs.writer), ("v2", &None));
        let entry = Entry::now(Stamp { size: 1, mtime: 1 }, hash(b"x"), "v2".into());
        r.set(path, entry);
        assert!(!r.has_conflicts());
    }

    #[test]
    fn declines_a_deleted_file_and_lists_paths_by_prefix() {
        let dir = std::env::temp_dir().join(format!("kiln-test-decline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = Record::open(&dir, "memory://");
        let entry =
            |version: &str| Entry::now(Stamp { size: 1, mtime: 1 }, hash(b"x"), version.into());
        r.set("Savestates/gba/gpSP/Game.state1", entry("v1"));
        r.set("Savestates/gba/gpSP/Game.state1.png", entry("v2"));
        r.set("Savestates/gba/mGBA/Game.state1", entry("v3"));
        let under: Vec<_> = r.paths_under("Savestates/gba/gpSP/").collect();
        assert_eq!(
            under,
            [
                "Savestates/gba/gpSP/Game.state1",
                "Savestates/gba/gpSP/Game.state1.png"
            ]
        );
        r.decline("Savestates/gba/gpSP/Game.state1");
        assert!(r.get("Savestates/gba/gpSP/Game.state1").is_none());
        assert_eq!(r.declined("Savestates/gba/gpSP/Game.state1"), Some("v1"));
        r.save().expect("save");
        let mut r = Record::open(&dir, "memory://");
        assert_eq!(r.declined("Savestates/gba/gpSP/Game.state1"), Some("v1"));
        r.set("Savestates/gba/gpSP/Game.state1", entry("v4"));
        assert_eq!(r.declined("Savestates/gba/gpSP/Game.state1"), None);
        std::fs::remove_dir_all(&dir).expect("clean up");
    }

    #[test]
    fn a_record_written_before_the_time_of_each_sync_still_reads() {
        let dir = std::env::temp_dir().join(format!("kiln-test-old-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = "webdav://nas/saves/";
        let r = Record::open(&dir, url);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let old = r#"{
          "files": {"Saves/gba/Game.srm": {"size": 512, "mtime": 7, "hash": "h", "version": "v1"}},
          "conflicts": {"Saves/gb/Other.srm": {"version": "v2"}},
          "games": {}
        }"#;
        std::fs::write(&r.file, old).expect("write");
        let r = Record::open(&dir, url);
        let entry = r.get("Saves/gba/Game.srm").expect("entry");
        assert_eq!((entry.version.as_str(), entry.synced), ("v1", None));
        assert!(r.in_conflict("Saves/gb/Other.srm"));
        std::fs::remove_dir_all(&dir).expect("clean up");
    }
}
