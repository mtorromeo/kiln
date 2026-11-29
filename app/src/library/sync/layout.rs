//! Where a game's Saves go on a Sync storage.
//!
//! A Save is `Saves/<system>/<stem>.srm`, with its `.rtc` beside it.
//! `<system>` is the slug of the game's system in [`SYSTEMS`], a fixed
//! name that a user can read on a computer. A system whose Saves are tied
//! to the core that wrote them has the core's `library_name` in the path
//! too, `Saves/<system>/<core>/<stem>.srm`, so a core never gets a Save
//! that another core wrote. A game whose system is not in [`SYSTEMS`] has
//! no Saves on the storage.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::library::games::Rom;
use crate::library::saves::{self, GameSaves, Kind};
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

/// A game's Saves on this console and on the Sync storage.
#[derive(Debug, Clone)]
pub struct GameFiles {
    pub saves: GameSaves,
    pub files: Vec<Placed>,
}

/// The Saves of `rom`, here and on the storage. `None` when Kiln does not
/// synchronise them: a game that RetroArch does not start, or whose
/// system has no slug.
pub fn game_files(paths: &Paths, rom: &Rom) -> Option<GameFiles> {
    let system = *crate::library::emulators::systems_of_path(&rom.rompath).first()?;
    let saves = saves::of(paths, rom)?;
    let files = remote_paths(system, &saves)?;
    Some(GameFiles { saves, files })
}

/// The paths on the storage of the Saves in `saves` of a game of `system`.
fn remote_paths(system: SystemId, saves: &GameSaves) -> Option<Vec<Placed>> {
    let &(_, slug, shared) = SYSTEMS.iter().find(|(id, _, _)| *id == system)?;
    let dir = if shared {
        format!("Saves/{slug}")
    } else {
        format!("Saves/{slug}/{}", saves.core())
    };
    Some(
        [Kind::Srm, Kind::Rtc]
            .into_iter()
            .map(|kind| Placed {
                kind,
                remote: format!("{dir}/{}", saves.file_name(kind)),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::retroarch::GameFiles as Files;

    fn saves(core: &str, stem: &str) -> GameSaves {
        GameSaves::new(Files {
            library_name: core.into(),
            saves: PathBuf::from("/sd/Saves/CurrentProfile/saves").join(core),
            states: PathBuf::new(),
            stem: stem.into(),
        })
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
        let gba = remote_paths(12, &saves("gpSP", "Pokemon Ruby")).expect("gba");
        assert_eq!(gba[0].remote, "Saves/gba/Pokemon Ruby.srm");
        assert_eq!(gba[1].remote, "Saves/gba/Pokemon Ruby.rtc");
        let snes = remote_paths(4, &saves("Supafaust", "Bahamut Lagoon")).expect("snes");
        assert_eq!(snes[0].remote, "Saves/snes/Supafaust/Bahamut Lagoon.srm");
        assert!(
            remote_paths(75, &saves("FinalBurn Neo", "mslug")).is_none(),
            "arcade"
        );
    }
}
