//! The set lists of the arcade sources, and the ROM folder of an emulator.
//!
//! What Kiln knows about a system is in [`crate::systems`], keyed by
//! ScreenScraper's system id, and a ROM folder is a
//! [`crate::systems::folders::RomFolder`]. Where the games come from is
//! not here: each ROM folder's `.kiln.toml` names its sources
//! ([`crate::finder::model::sources`]), with their install mode, core override
//! and set list.

use crate::systems::folders::RomFolder;

/// A list of shortname sets: `data/fbneo-<set>.tsv` for FBNeo,
/// `data/mame-<set>.tsv` for MAME, `data/hbmame.tsv` for HBMAME.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetList {
    /// FBNeo's arcade set.
    Arcade,
    /// The arcade set's games with a vertical screen, and the parent and
    /// BIOS sets they need.
    Vertical,
    /// FBNeo's ZX Spectrum set.
    Spectrum,
    /// MAME's NAOMI, NAOMI 2 and NAOMI GD-ROM games that Flycast runs.
    Naomi,
    /// MAME's Atomiswave games that Flycast runs.
    Atomiswave,
    /// MAME's PGM2 games.
    Pgm2,
    /// HBMAME's merged zips of the games that NebulARM knows.
    Hbmame,
}

impl SetList {
    /// A game also needs the zips of its parent and BIOS sets.
    pub fn has_dependencies(self) -> bool {
        self != SetList::Spectrum
    }
}

/// Emulator folders under `Emu/` whose ROM folder has another name:
/// (emulator, folder under `Roms/`). Onion's PlayStation package is
/// `Emu/PSX` with `Roms/PS`; the stock firmware's DS emulator is
/// `Emu/drastic`.
const EMULATOR_FOLDERS: &[(&str, &str)] = &[("PSX", "PS"), ("drastic", "NDS")];

/// The ROM folder of the emulator folder `Emu/<emu_id>`, when it has a
/// system.
pub fn for_emulator(emu_id: &str) -> Option<&'static RomFolder> {
    let name = EMULATOR_FOLDERS
        .iter()
        .find(|(emu, _)| *emu == emu_id)
        .map_or(emu_id, |(_, folder)| *folder);
    RomFolder::by_id(name)
}

/// The name of the card of the emulator folder `Emu/<emu_id>`.
pub fn emulator_name(emu_id: &str) -> Option<&'static str> {
    for_emulator(emu_id).map(|f| f.name())
}

/// The folders under `Emu/` that can hold the emulator of `folder`: its
/// own name first, then the other names of [`EMULATOR_FOLDERS`].
pub fn emulator_ids(folder: &RomFolder) -> impl Iterator<Item = &'static str> {
    let id = folder.id;
    std::iter::once(id).chain(
        EMULATOR_FOLDERS
            .iter()
            .filter(move |(_, f)| f.eq_ignore_ascii_case(id))
            .map(|(emu, _)| *emu),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulator_folders() {
        assert_eq!(for_emulator("PSX").map(|f| f.id), Some("PS"));
        assert_eq!(for_emulator("PS").map(|f| f.main()), Some(Some(57)));
        assert_eq!(for_emulator("drastic").map(|f| f.main()), Some(Some(15)));
        assert_eq!(for_emulator("WSC").map(|f| f.main()), Some(Some(45)));
        assert!(for_emulator("ffplay").is_none());
        assert_eq!(emulator_name("PSX"), Some("Sony - PlayStation"));
        assert_eq!(
            emulator_name("MAME2003PLUS"),
            Some("Arcade - MAME 2003-Plus")
        );
        let ps = RomFolder::get("PS");
        assert_eq!(emulator_ids(ps).collect::<Vec<_>>(), ["PS", "PSX"]);
    }
}
