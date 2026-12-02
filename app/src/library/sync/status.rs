//! The Sync status of a game: what Kiln knows of its Saves and Savestates
//! without asking the Sync storage, from the record and the files on the
//! card.
//!
//! A file is in Conflict while the record says so. It is not synced when
//! its size or time differs from the record, when the record does not
//! have it, or when the record has it and the card does not: the next
//! Sync has something to do with it. The time may go back, so any
//! difference counts. A file the record has, unchanged, is synced: this
//! console's copy is on the storage, though another console may have put
//! a newer one there since.
//!
//! The scan at start gives a Game sync to the games with a file whose stamp
//! differs from the record, whether the file is in Conflict or not, so the
//! games it finds are the same as before the status. A file in Conflict
//! whose stamp matches the record shows as a Conflict and gives none.

use super::file::{LocalFile as _, Save, State};
use super::layout::{Game, GameFiles};
use super::record::{Entry, Record, Stamp};

/// The status of one kind of file of a game, the worse of its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Synced,
    NotSynced,
    Conflict,
}

/// The status of the Saves or of the Savestates of a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub status: Status,
    /// Whether a file's stamp differs from the record, in Conflict or not.
    /// The scan at start gives a Game sync to such a game.
    pub differs: bool,
    /// When the newest file in step was synchronised, in seconds since
    /// 1970 by this console's clock.
    pub synced: Option<u64>,
    /// Who wrote that file's copy, when the storage said.
    pub writer: Option<String>,
}

/// The Sync status of a game. A kind of file that the game has neither
/// here nor in the record has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameStatus {
    pub saves: Option<Part>,
    pub states: Option<Part>,
    /// Another game of another system that reads and writes the same
    /// files on this console. Kiln synchronises the files of neither, and
    /// the game has no other status.
    pub shared_with: Option<Game>,
}

impl GameStatus {
    /// The status of a game whose files are also `other`'s.
    pub fn shared(other: Game) -> GameStatus {
        GameStatus {
            shared_with: Some(other),
            ..GameStatus::default()
        }
    }

    /// The worse status of the two kinds, which the list shows.
    pub fn worse(&self) -> Option<Status> {
        let saves = self.saves.as_ref().map(|p| p.status);
        let states = self.states.as_ref().map(|p| p.status);
        saves.max(states)
    }

    /// Whether the scan at start gives the game a Game sync. It is not the
    /// worse status: a game in Conflict with a file that differs still needs
    /// one, and a game in Conflict whose files match does not.
    pub fn needs_sync(&self) -> bool {
        [&self.saves, &self.states]
            .into_iter()
            .flatten()
            .any(|p| p.differs)
    }
}

/// The status of the game of `files`. With `states` off, its Savestates
/// have none.
pub fn of(record: &Record, files: &GameFiles, states: bool) -> GameStatus {
    GameStatus {
        saves: saves(record, files),
        states: if states {
            savestates(record, files)
        } else {
            None
        },
        shared_with: None,
    }
}

/// One file as the status sees it: its path on the storage and its stamp
/// on the card.
struct Seen<'a> {
    remote: &'a str,
    stamp: Option<Stamp>,
}

fn saves(record: &Record, files: &GameFiles) -> Option<Part> {
    let seen: Vec<Seen<'_>> = files
        .files
        .iter()
        .map(|placed| {
            let save = Save {
                saves: &files.saves,
                kind: placed.kind,
            };
            Seen {
                remote: &placed.remote,
                stamp: save.stamp().ok().flatten(),
            }
        })
        .collect();
    part(record, &seen)
}

fn savestates(record: &Record, files: &GameFiles) -> Option<Part> {
    let folder = &files.states_folder;
    let mut names = files.states.names().unwrap_or_default();
    let known = record
        .paths_under(&folder.dir)
        .chain(record.conflicts_under(&folder.dir))
        .map(|p| &p[folder.dir.len()..])
        .filter(|name| files.states.owns(name));
    names.extend(known.map(str::to_owned));
    names.sort_unstable();
    names.dedup();
    let paths: Vec<String> = names.iter().map(|n| folder.file(n)).collect();
    let seen: Vec<Seen<'_>> = names
        .iter()
        .zip(&paths)
        .map(|(name, remote)| {
            let state = State {
                states: &files.states,
                name,
            };
            Seen {
                remote,
                stamp: state.stamp().ok().flatten(),
            }
        })
        .collect();
    part(record, &seen)
}

/// The status of a set of files, `None` when none is here or in the
/// record.
fn part(record: &Record, seen: &[Seen<'_>]) -> Option<Part> {
    let mut status = None;
    let mut differs = false;
    let mut newest: Option<&Entry> = None;
    for file in seen {
        let entry = record.get(file.remote);
        let stale = entry.map(|e| e.stamp) != file.stamp;
        differs |= stale;
        let this = if record.in_conflict(file.remote) {
            Status::Conflict
        } else if stale {
            Status::NotSynced
        } else if entry.is_some() {
            Status::Synced
        } else {
            // On neither side.
            continue;
        };
        status = status.max(Some(this));
        if let Some(e) = entry
            && newest.is_none_or(|n| e.synced > n.synced)
        {
            newest = Some(e);
        }
    }
    Some(Part {
        status: status?,
        differs,
        synced: newest.and_then(|e| e.synced),
        writer: newest.and_then(|e| e.writer.clone()),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::fsutil::sha256;
    use crate::library::retroarch::{Core, GameFiles as Files};
    use crate::library::saves::Kind;

    struct Console {
        dir: PathBuf,
        files: GameFiles,
        record: Record,
    }

    impl Console {
        fn new(name: &str) -> Console {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-status-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let files = super::super::layout::placed(
                12,
                Files {
                    core: Core::named("gpSP"),
                    saves: dir.join("saves/gpSP"),
                    states: Some(dir.join("states/gpSP")),
                    stem: "Game".into(),
                    save: crate::library::retroarch::SaveAdapter::Srm,
                },
            )
            .expect("files");
            let record = Record::open(&dir.join("sync"), "memory://");
            Console { dir, files, record }
        }

        /// Records the file at `remote` as in step with its `local` file.
        fn in_step(&mut self, remote: &str, local: &dyn crate::library::sync::file::LocalFile) {
            let stamp = local.stamp().expect("stat").expect("file");
            let mut entry = Entry::now(stamp, sha256(b""), "v1".into());
            entry.synced = Some(100);
            self.record.set(remote, entry);
            self.record.set_writer(remote, "Miyoo Mini Flip 3fa2");
        }

        fn status(&self) -> GameStatus {
            of(&self.record, &self.files, true)
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const SRM: &str = "Saves/gba/Game.srm";
    const STATE1: &str = "Savestates/gba/gpSP/Game.state1";

    #[test]
    fn a_game_without_files_has_no_status() {
        let c = Console::new("none");
        assert_eq!(c.status(), GameStatus::default());
        assert!(!c.status().needs_sync());
    }

    #[test]
    fn a_save_is_synced_until_it_changes() {
        let mut c = Console::new("save");
        c.files.saves.write(Kind::Srm, b"sram").expect("write");
        let saves = c.status().saves.expect("saves");
        assert_eq!(saves.status, Status::NotSynced, "never synchronised");
        let files = c.files.clone();
        let save = Save {
            saves: &files.saves,
            kind: Kind::Srm,
        };
        c.in_step(SRM, &save);
        let status = c.status();
        let saves = status.saves.clone().expect("saves");
        assert_eq!(
            (saves.status, saves.synced, saves.writer.as_deref()),
            (Status::Synced, Some(100), Some("Miyoo Mini Flip 3fa2"))
        );
        assert_eq!(status.states, None);
        assert!(!status.needs_sync());
        c.files
            .saves
            .write(Kind::Srm, b"played again")
            .expect("write");
        assert_eq!(c.status().worse(), Some(Status::NotSynced));
        std::fs::remove_file(c.files.saves.path(Kind::Srm)).expect("rm");
        assert_eq!(c.status().worse(), Some(Status::NotSynced), "deleted here");
        c.record.mark_conflict(SRM, "v2", false);
        assert_eq!(c.status().worse(), Some(Status::Conflict));
    }

    #[test]
    fn a_conflict_with_unchanged_files_gives_the_scan_no_game_sync() {
        let mut c = Console::new("conflict");
        c.files.saves.write(Kind::Srm, b"sram").expect("write");
        let files = c.files.clone();
        let save = Save {
            saves: &files.saves,
            kind: Kind::Srm,
        };
        c.in_step(SRM, &save);
        c.record.mark_conflict(SRM, "v2", false);
        let status = c.status();
        assert_eq!(status.worse(), Some(Status::Conflict));
        assert!(!status.needs_sync(), "the files match the record");
        c.files
            .saves
            .write(Kind::Srm, b"played again")
            .expect("write");
        assert!(c.status().needs_sync(), "a changed file in Conflict");
    }

    #[test]
    fn savestates_have_their_own_status() {
        let mut c = Console::new("states");
        c.files.saves.write(Kind::Srm, b"sram").expect("write");
        c.files.states.write("Game.state1", b"slot").expect("write");
        c.files
            .states
            .write("Other.state1", b"other")
            .expect("write");
        let files = c.files.clone();
        let save = Save {
            saves: &files.saves,
            kind: Kind::Srm,
        };
        c.in_step(SRM, &save);
        let state = State {
            states: &files.states,
            name: "Game.state1",
        };
        let status = c.status();
        assert_eq!(status.saves.map(|p| p.status), Some(Status::Synced));
        assert_eq!(status.states.map(|p| p.status), Some(Status::NotSynced));
        c.in_step(STATE1, &state);
        assert_eq!(c.status().worse(), Some(Status::Synced));
        assert_eq!(of(&c.record, &c.files, false).states, None, "switch off");
        // A Savestate deleted here waits for the next Sync.
        std::fs::remove_file(c.files.states.path("Game.state1")).expect("rm");
        let states = c.status().states.expect("states");
        assert_eq!(states.status, Status::NotSynced);
        // A Savestate in Conflict that only the storage has.
        c.record.forget(STATE1);
        c.record
            .mark_conflict("Savestates/gba/gpSP/Game.state2", "v9", true);
        assert_eq!(c.status().worse(), Some(Status::Conflict));
    }
}
