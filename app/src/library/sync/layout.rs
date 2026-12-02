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
    (14, "n64", false),
    (15, "nds", false),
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

/// Cores whose Saves of one system have the same bytes as those of
/// another core, checked on the consoles, and that core. A system whose
/// Saves are tied to their core keeps them in the other core's folder,
/// so both cores share them.
///
/// - `sms.elf` ("SMS Plus") and PicoDrive both keep the 32 KiB of a
///   Master System cartridge's RAM as it is.
/// - Genesis Plus GX and PicoDrive keep a Mega Drive cartridge's RAM one
///   byte per address. They differ only in the bytes that the game never
///   wrote, 0xFF or 0x00, and in where the file ends, and each loads a
///   shorter file over its own fill.
const SAME_SAVES: &[(SystemId, &str, &str)] = &[
    (2, "SMS Plus", "PicoDrive"),
    (1, "Genesis Plus GX", "PicoDrive"),
];

/// The folder of the Saves that `core` writes for `system`, a system
/// whose Saves are tied to their core.
fn saves_core(system: SystemId, core: &str) -> &str {
    SAME_SAVES
        .iter()
        .find(|(s, c, _)| *s == system && *c == core)
        .map_or(core, |(_, _, other)| other)
}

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

/// Why Kiln does not synchronise the files of a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsynced {
    /// RetroArch does not start the game, or its system has no slug.
    Unknown,
    /// This other game, of another system, reads and writes the same Save
    /// or Savestates on this console (see [`super::shared`]).
    SharedWith(Game),
    /// The emulator's settings file names the folder of the Saves and
    /// cannot be read; the message says which file and why.
    Failed(String),
}

/// The Saves and Savestates of `rom`, here and on the storage.
pub fn game_files(paths: &Paths, rom: &Rom) -> Result<GameFiles, Unsynced> {
    let files = crate::os::game_files(paths, rom)
        .map_err(|e| Unsynced::Failed(format!("{e:#}")))?
        .ok_or(Unsynced::Unknown)?;
    let mine = place(rom, files.clone()).ok_or(Unsynced::Unknown)?;
    let shared = super::shared::namesakes(paths, rom)
        .into_iter()
        .find(|other| {
            // A namesake whose settings cannot be read reports its own error
            // when its game is asked for.
            let Some(theirs) = crate::os::game_files(paths, other).ok().flatten() else {
                return false;
            };
            // An emulator without Savestates has `None` there, and two of
            // them are not the same file.
            let same_file = theirs.saves == files.saves
                || (files.states.is_some() && theirs.states == files.states);
            same_file
                && place(other, theirs).is_none_or(|t| {
                    t.saves_folder != mine.saves_folder || t.states_folder != mine.states_folder
                })
        });
    match shared {
        Some(other) => Err(Unsynced::SharedWith(Game::of(&other))),
        None => Ok(mine),
    }
}

/// Places the files of `rom` on the storage, by its folder's main system.
fn place(rom: &Rom, files: crate::library::retroarch::GameFiles) -> Option<GameFiles> {
    let system = *crate::library::emulators::systems_of_path(&rom.rompath).first()?;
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
        format!("Saves/{slug}/{}/", saves_core(system, name))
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
            states: Some(PathBuf::from("/sd/Saves/CurrentProfile/states").join(core)),
            stem: stem.into(),
            save: crate::library::retroarch::SaveAdapter::Srm,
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
        assert!(SYSTEMS.contains(&(14, "n64", false)));
        assert!(SYSTEMS.contains(&(15, "nds", false)));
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
    #[cfg(feature = "miyoo")]
    fn sms_plus_shares_picodrives_saves() {
        let pico = placed(2, files("PicoDrive", "Phantasy Star")).expect("sms");
        let mut sms = files("SMS Plus", "Phantasy Star");
        sms.save = crate::library::retroarch::SaveAdapter::SmsPlus;
        let sms = placed(2, sms).expect("sms");
        assert_eq!(
            sms.files[0].remote,
            "Saves/mastersystem/PicoDrive/Phantasy Star.srm"
        );
        assert_eq!(sms.saves_folder, pico.saves_folder);
        assert_eq!(sms.states_folder.dir, "Savestates/mastersystem/SMS Plus/");
    }

    #[test]
    #[cfg(feature = "miyoo")]
    fn sms_plus_shares_picodrives_saves_only_for_the_master_system() {
        let gg = placed(21, files("SMS Plus", "Shinobi")).expect("gg");
        assert_eq!(gg.saves_folder.dir, "Saves/gamegear/SMS Plus/");
    }

    #[test]
    fn genesis_plus_gx_shares_picodrives_mega_drive_saves() {
        let pico = placed(1, files("PicoDrive", "Shining Force")).expect("md");
        let gpgx = placed(1, files("Genesis Plus GX", "Shining Force")).expect("md");
        assert_eq!(
            gpgx.files[0].remote,
            "Saves/megadrive/PicoDrive/Shining Force.srm"
        );
        assert_eq!(gpgx.saves_folder, pico.saves_folder);
        assert_eq!(
            gpgx.states_folder.dir,
            "Savestates/megadrive/Genesis Plus GX/"
        );
        let gg = placed(21, files("Genesis Plus GX", "Shining Force")).expect("gg");
        assert_eq!(gg.saves_folder.dir, "Saves/gamegear/Genesis Plus GX/");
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
