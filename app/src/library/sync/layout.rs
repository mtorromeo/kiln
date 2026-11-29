//! Where a game's Saves and Savestates go on a Sync storage.
//!
//! A Save is `Saves/<system>/<stem>.srm`, with its `.rtc` beside it.
//! `<system>` is the slug of the game's system in [`SYSTEMS`], a fixed
//! name that a user can read on a computer. A system whose Saves are tied
//! to the core that wrote them has the core's `library_name` in the path
//! too, `Saves/<system>/<core>/<stem>.srm`, so a core never gets a Save
//! that another core wrote. A game whose system is not in [`SYSTEMS`] has
//! no Saves on the storage.
//!
//! A Savestate is always tied to its core:
//! `Savestates/<system>/<core>/<stem>.state1`, with its thumbnail beside
//! it. Each folder of a game's files has the game's [`Writers`] file in
//! `.kiln/`, under the same path: `.kiln/Saves/<system>/<stem>.json`.
//!
//! [`Writers`]: super::writers::Writers

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::library::games::Rom;
use crate::library::retroarch::Core;
use crate::library::saves::{GameSaves, Kind};
use crate::library::savestates::GameStates;
use crate::paths::Paths;
use crate::systems::SystemId;

/// The systems whose Saves Kiln synchronises: the slug of each, and
/// whether every core of the system reads the Saves of the others. The
/// slugs are the folder names of Recalbox, written here once, so that a
/// new list from ScreenScraper never moves a Save. They never change.
const SYSTEMS: &[(SystemId, &str, bool)] = &[
    (1, "megadrive", false),
    (2, "mastersystem", false),
    (3, "nes", true),
    (4, "snes", false),
    (9, "gb", true),
    (10, "gbc", true),
    (12, "gba", true),
    (20, "segacd", false),
    (21, "gamegear", false),
    (25, "ngp", true),
    (31, "pcengine", true),
    (45, "wonderswan", true),
    (46, "wonderswancolor", true),
    (57, "psx", true),
    (82, "ngpc", true),
    (114, "pcenginecd", false),
];

/// A game as the record keeps it: enough to find its Saves again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Game {
    pub label: String,
    /// The emulator's launch script.
    pub launch: PathBuf,
    /// The game in MainUI's form, as [`Rom::rompath`].
    pub rompath: PathBuf,
}

impl Game {
    pub fn of(rom: &Rom) -> Game {
        Game {
            label: rom.label.clone(),
            launch: rom.launch.clone(),
            rompath: rom.rompath.clone(),
        }
    }

    pub fn rom(&self) -> Rom {
        Rom {
            label: self.label.clone(),
            launch: self.launch.clone(),
            rompath: self.rompath.clone(),
            imgpath: PathBuf::new(),
            script: None,
        }
    }
}

/// One Save of a game: its kind and its path on the Sync storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub kind: Kind,
    pub remote: String,
}

/// A folder of a game's files on the Sync storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// The folder, ending with `/`.
    pub dir: String,
    /// The game's [`Writers`](super::writers::Writers) file.
    pub writers: String,
}

impl Folder {
    fn new(dir: String, stem: &str) -> Folder {
        let writers = format!(".kiln/{dir}{stem}.json");
        Folder { dir, writers }
    }

    /// The path of the file `name` in the folder.
    pub fn file(&self, name: &str) -> String {
        format!("{}{name}", self.dir)
    }
}

/// A game's Saves and Savestates on this console and on the Sync storage.
#[derive(Debug, Clone)]
pub struct GameFiles {
    pub saves: GameSaves,
    pub files: Vec<Placed>,
    /// The folder of the Saves.
    pub saves_folder: Folder,
    pub states: GameStates,
    /// The folder of the Savestates.
    pub states_folder: Folder,
    /// The core that writes them all.
    pub core: Core,
}

/// The Saves and Savestates of `rom`, here and on the storage. `None`
/// when Kiln does not synchronise them: a game that RetroArch does not
/// start, or whose system has no slug.
pub fn game_files(paths: &Paths, rom: &Rom) -> Option<GameFiles> {
    let system = *crate::library::emulators::systems_of_path(&rom.rompath).first()?;
    let files = crate::os::game_files(paths, rom)?;
    placed(system, files)
}

/// Places the files of a game of `system` on the storage.
pub(super) fn placed(
    system: SystemId,
    files: crate::library::retroarch::GameFiles,
) -> Option<GameFiles> {
    let &(_, slug, shared) = SYSTEMS.iter().find(|(id, _, _)| *id == system)?;
    let stem = files.stem.clone();
    let core = files.core.clone();
    let states = GameStates::new(&files);
    let saves = GameSaves::new(files);
    let name = &core.library_name;
    let dir = if shared {
        format!("Saves/{slug}/")
    } else {
        format!("Saves/{slug}/{name}/")
    };
    let saves_folder = Folder::new(dir, &stem);
    let states_folder = Folder::new(format!("Savestates/{slug}/{name}/"), &stem);
    let placed = [Kind::Srm, Kind::Rtc]
        .into_iter()
        .map(|kind| Placed {
            kind,
            remote: saves_folder.file(&saves.file_name(kind)),
        })
        .collect();
    Some(GameFiles {
        saves,
        files: placed,
        saves_folder,
        states,
        states_folder,
        core,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::retroarch::GameFiles as Files;

    fn files(core: &str, stem: &str) -> Files {
        Files {
            core: crate::library::retroarch::Core::named(core),
            saves: PathBuf::from("/sd/Saves/CurrentProfile/saves").join(core),
            states: PathBuf::from("/sd/Saves/CurrentProfile/states").join(core),
            stem: stem.into(),
        }
    }

    #[test]
    fn the_slugs_never_change() {
        let slugs: Vec<_> = SYSTEMS.iter().map(|(id, slug, _)| (*id, *slug)).collect();
        assert_eq!(
            slugs[..4],
            [
                (1, "megadrive"),
                (2, "mastersystem"),
                (3, "nes"),
                (4, "snes")
            ]
        );
        assert!(SYSTEMS.contains(&(12, "gba", true)));
        assert!(SYSTEMS.contains(&(57, "psx", true)));
        let mut unique: Vec<_> = SYSTEMS.iter().map(|s| s.1).collect();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), SYSTEMS.len());
    }

    #[test]
    fn a_save_tied_to_its_core_has_the_core_in_its_path() {
        let gba = placed(12, files("gpSP", "Pokemon Ruby")).expect("gba");
        assert_eq!(gba.files[0].remote, "Saves/gba/Pokemon Ruby.srm");
        assert_eq!(gba.files[1].remote, "Saves/gba/Pokemon Ruby.rtc");
        assert_eq!(
            gba.saves_folder.writers,
            ".kiln/Saves/gba/Pokemon Ruby.json"
        );
        let snes = placed(4, files("Supafaust", "Bahamut Lagoon")).expect("snes");
        assert_eq!(
            snes.files[0].remote,
            "Saves/snes/Supafaust/Bahamut Lagoon.srm"
        );
        assert!(
            placed(75, files("FinalBurn Neo", "mslug")).is_none(),
            "arcade"
        );
    }

    #[test]
    fn a_savestate_always_has_its_core_in_its_path() {
        let gba = placed(12, files("gpSP", "Pokemon Ruby")).expect("gba");
        assert_eq!(
            gba.states_folder.file("Pokemon Ruby.state1"),
            "Savestates/gba/gpSP/Pokemon Ruby.state1"
        );
        assert_eq!(
            gba.states_folder.writers,
            ".kiln/Savestates/gba/gpSP/Pokemon Ruby.json"
        );
    }
}
