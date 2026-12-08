//! The Savestates of a game on this console: the files that RetroArch
//! writes for its slots, `<stem>.state` for slot 0, `<stem>.state<n>` for
//! slot `n` and `<stem>.state.auto` for the auto state, each with its
//! thumbnail, the same name with `.png` added.
//!
//! A Savestate is kept as RetroArch wrote it, compressed or not. Only the
//! core that wrote it, at the same version, can load it
//! ([`crate::library::retroarch::Core::build`]). An emulator that is not a
//! RetroArch core has no Savestates here: it names its own files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::fsutil;
use crate::library::games::Rom;
use crate::library::retroarch::GameFiles;
use crate::paths::Paths;

/// The slot of a Savestate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Slot {
    /// The auto state, which RetroArch loads when the game starts.
    Auto,
    /// A numbered slot. `<stem>.state` is slot 0.
    Number(u32),
}

/// A file of a game's Savestates: the Savestate of a slot, or its
/// thumbnail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateFile {
    pub slot: Slot,
    pub thumbnail: bool,
}

/// Where the Savestates of one game are on this console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameStates {
    /// `None` for an emulator whose Savestates Kiln does not synchronise.
    dir: Option<PathBuf>,
    stem: String,
}

impl GameStates {
    pub fn new(files: &GameFiles) -> Self {
        Self {
            dir: files.states.clone(),
            stem: files.stem.clone(),
        }
    }

    /// The file called `name` in the game's folder of Savestates. Only for
    /// a name that [`GameStates::owns`].
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.as_deref().unwrap_or(Path::new("")).join(name)
    }

    /// Whether `name` is the name of a Savestate of this game or of its
    /// thumbnail.
    pub fn owns(&self, name: &str) -> bool {
        self.file(name).is_some()
    }

    /// Which Savestate of this game the file `name` is, or `None` for a
    /// file that is not one.
    pub fn file(&self, name: &str) -> Option<StateFile> {
        self.dir.as_ref()?;
        let rest = name
            .strip_prefix(self.stem.as_str())?
            .strip_prefix(".state")?;
        let (slot, thumbnail) = match rest.strip_suffix(".png") {
            Some(slot) => (slot, true),
            None => (rest, false),
        };
        let slot = match slot {
            "" => Slot::Number(0),
            ".auto" => Slot::Auto,
            n if n.bytes().all(|b| b.is_ascii_digit()) => Slot::Number(n.parse().ok()?),
            _ => return None,
        };
        Some(StateFile { slot, thumbnail })
    }

    /// The names of the game's Savestates and thumbnails on the card, in
    /// name order.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let Some(dir) = &self.dir else {
            return Ok(Vec::new());
        };
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if self.owns(&name) && entry.file_type()?.is_file() {
                names.push(name);
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// The name of the auto state, which RetroArch loads when the game
    /// starts.
    pub fn auto_name(&self) -> String {
        format!("{}.state.auto", self.stem)
    }

    /// Renames the auto state to `<name>.bak`, so RetroArch does not load
    /// it. False when there is none.
    pub fn set_aside_auto(&self) -> io::Result<bool> {
        let auto = self.path(&self.auto_name());
        let bak = self.path(&format!("{}.bak", self.auto_name()));
        self.rename_if_there(&auto, &bak)
    }

    /// Renames `<name>.bak` back to the auto state, the inverse of
    /// [`GameStates::set_aside_auto`]. False when there is none.
    pub fn restore_auto(&self) -> io::Result<bool> {
        let auto = self.path(&self.auto_name());
        let bak = self.path(&format!("{}.bak", self.auto_name()));
        self.rename_if_there(&bak, &auto)
    }

    fn rename_if_there(&self, from: &Path, to: &Path) -> io::Result<bool> {
        if self.dir.is_none() {
            return Ok(false);
        }
        match fs::rename(from, to) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Deletes every Savestate of the game and their thumbnails, and gives
    /// their names.
    pub fn delete_all(&self) -> io::Result<Vec<String>> {
        let names = self.names()?;
        for name in &names {
            match fs::remove_file(self.path(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(names)
    }

    /// The bytes of the file `name`, as RetroArch wrote them.
    pub fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        fs::read(self.path(name))
    }

    /// Writes the file `name`, as [`fsutil::replace`] does.
    pub fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        fsutil::replace(&self.path(name), data)
    }
}

/// The Savestates of `rom` on this console. `None` when a RetroArch core
/// does not start it, or Kiln does not know where this console keeps them.
/// An emulator whose settings file cannot be read gives `None` too: the
/// Saves of the same game report that error (see [`crate::os::game_files`]).
pub fn of(paths: &Paths, rom: &Rom) -> Option<GameStates> {
    crate::os::game_files(paths, rom)
        .ok()
        .flatten()
        .map(|files| GameStates::new(&files))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::library::retroarch::Core;

    fn states(dir: &Path) -> GameStates {
        GameStates::new(&GameFiles {
            core: Core::named("gpSP"),
            saves: dir.join("saves"),
            states: Some(dir.join("states")),
            stem: "Game".into(),
            save: crate::library::retroarch::SaveAdapter::Srm,
        })
    }

    #[test]
    fn knows_the_names_of_its_files() {
        let s = states(Path::new("/sd"));
        for name in [
            "Game.state",
            "Game.state1",
            "Game.state12",
            "Game.state.auto",
            "Game.state1.png",
            "Game.state.auto.png",
            "Game.state.png",
        ] {
            assert!(s.owns(name), "{name}");
        }
        for name in [
            "Game 2.state",
            "Game.srm",
            "Game.state.auto.bak",
            ".kiln-Game.state1",
            "Game.state1a",
            "Game.statex",
        ] {
            assert!(!s.owns(name), "{name}");
        }
        let file = |slot, thumbnail| Some(StateFile { slot, thumbnail });
        assert_eq!(s.file("Game.state"), file(Slot::Number(0), false));
        assert_eq!(s.file("Game.state12"), file(Slot::Number(12), false));
        assert_eq!(s.file("Game.state.auto"), file(Slot::Auto, false));
        assert_eq!(s.file("Game.state3.png"), file(Slot::Number(3), true));
    }

    #[test]
    fn lists_deletes_and_sets_aside() {
        let dir = std::env::temp_dir().join(format!("kiln-test-states-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let s = states(&dir);
        assert!(s.names().expect("names").is_empty(), "no folder yet");
        for name in ["Game.state1", "Game.state.auto", "Other.state1"] {
            s.write(name, name.as_bytes()).expect("write");
        }
        assert_eq!(
            s.names().expect("names"),
            ["Game.state.auto", "Game.state1"]
        );
        assert_eq!(s.read("Game.state1").expect("read"), b"Game.state1");
        assert!(s.set_aside_auto().expect("set aside"));
        assert!(!s.set_aside_auto().expect("set aside"), "already done");
        assert!(dir.join("states/Game.state.auto.bak").is_file());
        assert_eq!(s.delete_all().expect("delete"), ["Game.state1"]);
        assert!(s.names().expect("names").is_empty());
        assert!(dir.join("states/Other.state1").is_file(), "another game's");
        fs::remove_dir_all(&dir).expect("clean up");
    }

    #[test]
    fn a_set_aside_auto_state_is_restored() {
        let dir = std::env::temp_dir().join(format!("kiln-test-restore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let s = states(&dir);
        assert!(!s.restore_auto().expect("restore"), "nothing set aside yet");
        s.write("Game.state.auto", b"old ram").expect("write");
        assert!(s.set_aside_auto().expect("set aside"));
        assert!(
            !s.names()
                .expect("names")
                .contains(&"Game.state.auto".to_owned())
        );
        assert!(s.restore_auto().expect("restore"));
        assert_eq!(s.read("Game.state.auto").expect("read"), b"old ram");
        assert!(!s.restore_auto().expect("restore"), "already done");
        fs::remove_dir_all(&dir).expect("clean up");
    }
}
