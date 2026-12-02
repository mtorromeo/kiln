//! Emulators that are not RetroArch cores, whose Saves Kiln synchronises
//! through a [`SaveAdapter`] of their own. Kiln does not synchronise their
//! Savestates.
//!
//! DraStic, the Nintendo DS emulator, keeps a game's backup memory as
//! `<stem>.dsv` in the folder of its Saves: `backup/` in DraStic's own
//! folder, or the folder that Onion's settings name. Onion and the RG35XXSP
//! ship the same build of it, so a Save goes from one to the other
//! unchanged.
//!
//! `sms.elf`, the Master System emulator of the stock Miyoo firmware, runs
//! with `HOME` set to the game's folder and keeps the cartridge's RAM as
//! `.smsplus/sram/<stem>.sav` there: 32 KiB, the same bytes as PicoDrive's
//! `.srm` of the same game.

use std::path::{Path, PathBuf};

use crate::library::retroarch::{Core, GameFiles, SaveAdapter, stem};

/// The files of `content` when DraStic runs it: `program` is DraStic's
/// binary, which stands for the core, and `backup` the folder where it
/// keeps the Saves.
pub fn drastic(program: PathBuf, backup: PathBuf, content: &Path) -> GameFiles {
    GameFiles {
        core: Core {
            library_name: "DraStic".to_owned(),
            so: program,
            display_version: None,
        },
        saves: backup,
        states: None,
        stem: stem(content),
        save: SaveAdapter::DraStic,
    }
}

/// The files of `content` when `sms.elf` runs it: `program` is the
/// emulator's binary, which stands for the core.
#[cfg(feature = "miyoo")]
pub fn sms_plus(program: PathBuf, content: &Path) -> GameFiles {
    let dir = content.parent().unwrap_or(Path::new("/"));
    GameFiles {
        core: Core {
            library_name: "SMS Plus".to_owned(),
            so: program,
            display_version: None,
        },
        saves: dir.join(".smsplus/sram"),
        states: None,
        stem: stem(content),
        save: SaveAdapter::SmsPlus,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::saves::{GameSaves, Kind};
    use crate::library::savestates::GameStates;

    #[test]
    fn a_drastic_save_is_the_dsv_file() {
        let files = drastic(
            PathBuf::from("/emu/drastic"),
            PathBuf::from("/emu/backup"),
            Path::new("/roms/NDS/Mario Kart DS (USA).zip"),
        );
        let states = GameStates::new(&files);
        let saves = GameSaves::new(files);
        assert_eq!(
            saves.path(Kind::Srm),
            Path::new("/emu/backup/Mario Kart DS (USA).dsv")
        );
        assert_eq!(saves.file_name(Kind::Srm), "Mario Kart DS (USA).srm");
        assert!(!states.owns("Mario Kart DS (USA).state1"));
        assert_eq!(states.names().expect("names"), Vec::<String>::new());
        assert!(!states.set_aside_auto().expect("set aside"));
    }

    #[test]
    #[cfg(feature = "miyoo")]
    fn an_sms_plus_save_is_beside_the_game() {
        let files = sms_plus(
            PathBuf::from("/sd/Emu/MS/sms.elf"),
            Path::new("/sd/Roms/MS/Phantasy Star (USA, Europe) (Rev 3).sms"),
        );
        assert_eq!(files.states, None);
        let saves = GameSaves::new(files);
        assert_eq!(
            saves.path(Kind::Srm),
            Path::new("/sd/Roms/MS/.smsplus/sram/Phantasy Star (USA, Europe) (Rev 3).sav")
        );
    }
}
