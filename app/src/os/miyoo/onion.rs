//! Onion OS on the Miyoo Mini Flip and Mini Plus.

use std::path::{Path, PathBuf};

use super::{BASE, Caps, WifiControl};
use crate::console::system::SystemPaths;
use crate::library::games::Rom;
use crate::library::retroarch::{GameFiles, Install};
use crate::os::SystemSettings;
use crate::paths::Paths;

/// Onion's MainUI runs from `miyoo/app`, and starts games and apps with
/// this preload.
pub const PRELOAD: &str = "LD_PRELOAD=/mnt/SDCARD/miyoo/app/../lib/libpadsp.so";

/// Onion's features, each on when the files it runs exist: a user can
/// remove an app from Onion, and another version can move a file.
pub fn caps(paths: &Paths) -> Caps {
    let sysdir = paths.sdcard.join(".tmp_update");
    let network = paths.network_script.is_file();
    Caps {
        packages: paths.packages_emu.is_dir() && paths.pacman_install.is_file(),
        services: network,
        system_settings: SystemSettings::Onion,
        wifi: if network {
            WifiControl::Onion
        } else {
            WifiControl::None
        },
        game_switcher: sysdir.join("bin/gameSwitcher").is_file(),
        home_toggle: sysdir.join("runtime.sh").is_file() && home_scripts(&paths.app_dir),
        game_core_override: true,
        save_sync: true,
        ..BASE
    }
}

/// Where the RetroArch core that starts `rom` keeps its Saves and
/// Savestates (see [`crate::library::retroarch`]). The emulators'
/// `launch.sh` run `RetroArch/retroarch` with `HOME` set to that folder
/// and no `-c`, so RetroArch reads `RetroArch/.retroarch/retroarch.cfg`.
/// runtime.sh hands it the game's path with its links resolved.
///
/// `None` while Onion's Guest Mode is on. The Guest Mode app renames
/// `Saves/CurrentProfile` to `Saves/MainProfile` and the guest's
/// `Saves/GuestProfile` to `Saves/CurrentProfile`, so `CurrentProfile` is
/// then the guest's.
pub fn game_files(paths: &Paths, rom: &Rom) -> Option<GameFiles> {
    if paths.saves.join("MainProfile").is_dir() {
        return None;
    }
    let content = std::fs::canonicalize(&rom.rompath).ok()?;
    let core = super::cores::game_core(paths, rom, &content)?;
    let dir = paths.sdcard.join("RetroArch");
    let install = Install {
        config: dir.join(".retroarch/retroarch.cfg"),
        home: dir.clone(),
        cores: dir.join(".retroarch/cores"),
        app: dir,
    };
    let core = install.core(&core)?;
    Some(install.game_files(core, &content))
}

/// Kiln's scripts that put it in MainUI's place, on both firmwares.
pub fn home_scripts(app_dir: &Path) -> bool {
    app_dir.join("home/enable.sh").is_file() && app_dir.join("home/disable.sh").is_file()
}

pub fn paths() -> Paths {
    let sdcard = crate::os::sdcard();
    let sysdir = sdcard.join(".tmp_update");
    let config = sysdir.join("config");
    let serial = std::fs::read_to_string("/tmp/deviceSN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    // /appconfigs/system.json is a symlink to the file on the SD card.
    // Writing the target keeps the link.
    let file = std::fs::canonicalize("/appconfigs/system.json")
        .unwrap_or_else(|_| sdcard.join("system.json"));
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
        .unwrap_or_else(|| sdcard.join("App/Kiln"));
    let font = app_dir.join("fonts/NotoSans-UI.ttf");
    Paths {
        app_dir,
        system: SystemPaths {
            file,
            device_copy: serial.map(|s| config.join("system").join(format!("{s}.json"))),
            changed_flag: PathBuf::from("/tmp/settings_changed"),
        },
        fallback_font: sdcard.join("miyoo/app/wqy-microhei.ttc"),
        font,
        onion_version: sysdir.join("onionVersion/version.txt"),
        network_script: sysdir.join("script/network/update_networking.sh"),
        config_dir: config.clone(),
        smb_conf: config.join("smb.conf"),
        vncserver: sysdir.join("bin/vncserver"),
        hotspot_flag: config.join(".hotspotState"),
        mute_flag: config.join(".muteVolume"),
        tz: config.join(".tz"),
        battery: PathBuf::from("/tmp/percBat"),
        axp_test: PathBuf::from("/customer/app/axp_test"),
        charge_status: None,
        apps: sdcard.join("App"),
        emu: sdcard.join("Emu"),
        home: crate::app::home::from_env(),
        frontend: false,
        cmd_to_run: sysdir.join("cmd_to_run.sh"),
        quick_switch: Some(PathBuf::from("/tmp/quick_switch")),
        next_cmd: PathBuf::from("/tmp/cmd_to_run.sh"),
        game_switcher_flag: sysdir.join(".runGameSwitcher"),
        home_startup: sysdir.join("startup/kiln-home.sh"),
        resume_state: PathBuf::from("/tmp/kiln_state.json"),
        recent: sdcard.join("Roms/recentlist.json"),
        show_recents_flag: config.join(".showRecents"),
        recent_hidden: sdcard.join("Roms/recentlist-hidden.json"),
        arcade_names: sdcard.join("BIOS/arcade_lists/arcade-rom-names.txt"),
        favourites: sdcard.join("Roms/favourite.json"),
        saves: sdcard.join("Saves"),
        screenshots: sdcard.join("Screenshots"),
        packages_emu: sdcard.join("App/PackageManager/data/Emu"),
        pacman_install: sysdir.join("script/pacman_install.sh"),
        active_icon_pack: config.join("active_icon_pack"),
        default_icon_pack: sdcard.join("Icons/Default"),
        sdcard,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::library::saves::{self, Kind};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, data: &[u8]) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, data).expect("write");
    }

    /// Copies the files of `from` into `to`, with `/mnt/SDCARD` in the
    /// text files replaced by `card`.
    fn copy_tree(from: &Path, to: &Path, card: &str) {
        for e in fs::read_dir(from).expect("fixture dir").flatten() {
            let dest = to.join(e.file_name());
            if e.file_type().expect("type").is_dir() {
                copy_tree(&e.path(), &dest, card);
                continue;
            }
            let data = fs::read(e.path()).expect("fixture");
            let data = match String::from_utf8(data) {
                Ok(text) => text.replace("/mnt/SDCARD", card).into_bytes(),
                Err(e) => e.into_bytes(),
            };
            write(&dest, &data);
        }
    }

    /// An SD card with the files copied from a Miyoo Mini Flip with Onion
    /// 4.4 (`testdata/saves/onion/`), the games of the Saves there, stand-ins
    /// for the cores' `.so` files, which `testdata/coreinfo` names.
    fn card(name: &str) -> (TempDir, Paths) {
        let root =
            std::env::temp_dir().join(format!("kiln-test-onion-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/saves/onion");
        copy_tree(&fixture, &root, &root.to_string_lossy());
        let cores = root.join("RetroArch/.retroarch/cores");
        for core in ["gambatte", "gpsp", "mgba", "mednafen_supafaust"] {
            write(&cores.join(format!("{core}_libretro.so")), b"\x7fELF");
        }
        for rom in [
            "GB/Kirby's Block Ball (USA, Europe).gb",
            "GBA/Crash Nitro Kart (USA).gba",
            "SFC/ActRaiser (USA).sfc",
        ] {
            write(&root.join("Roms").join(rom), b"");
        }
        let mut paths = paths();
        paths.saves = root.join("Saves");
        paths.sdcard = root.clone();
        (TempDir(root), paths)
    }

    /// `file` of `Roms/<emu>` as MainUI gives it to `Emu/<emu>`.
    fn rom(paths: &Paths, emu: &str, file: &str) -> Rom {
        let dir = paths.sdcard.join("Emu").join(emu);
        Rom {
            label: file.to_owned(),
            launch: dir.join("launch.sh"),
            rompath: dir.join("../../Roms").join(emu).join(file),
            imgpath: PathBuf::new(),
            script: None,
        }
    }

    #[test]
    fn reads_the_saves_of_onion() {
        let (_t, paths) = card("read");
        for (emu, file, core, size, crc) in [
            (
                "GB",
                "Kirby's Block Ball (USA, Europe).gb",
                "Gambatte",
                8192,
                0xeb5c_532f,
            ),
            (
                "GBA",
                "Crash Nitro Kart (USA).gba",
                "gpSP",
                512,
                0xc6c4_551d,
            ),
            ("SFC", "ActRaiser (USA).sfc", "Supafaust", 8192, 0x0b99_eb85),
        ] {
            let found = saves::of(&paths, &rom(&paths, emu, file)).expect(file);
            assert_eq!(found.core(), core);
            // RetroArch compressed them: the bytes are the uncompressed ones.
            let data = found.read(Kind::Srm).expect("read").expect(file);
            assert_eq!((data.len(), crc32fast::hash(&data)), (size, crc), "{file}");
            assert_eq!(found.read(Kind::Rtc).expect("read"), None);
        }
    }

    #[test]
    fn a_save_goes_to_the_folder_of_the_core_that_starts_the_game() {
        let (t, paths) = card("write");
        let game = rom(&paths, "GBA", "Crash Nitro Kart (USA).gba");
        let saves_dir = t.0.join("Saves/CurrentProfile/saves");
        // A game's own core comes first, when it is installed.
        write(
            &t.0.join("Roms/GBA/.game_config/Crash Nitro Kart (USA).cfg"),
            b"core = \"mgba_libretro\"\n",
        );
        let found = saves::of(&paths, &game).expect("game");
        assert_eq!(found.core(), "mGBA");
        assert!(!saves_dir.join("mGBA").exists(), "RetroArch makes it later");
        let missing = saves::of(&paths, &rom(&paths, "GBA", "Missing.gba"));
        assert!(missing.is_none(), "no such game");
        let plain = vec![0xa5; 512];
        found.write(Kind::Srm, &plain).expect("write");
        assert_eq!(
            fs::read(saves_dir.join("mGBA/Crash Nitro Kart (USA).srm")).expect("save"),
            plain
        );
        assert_eq!(found.read(Kind::Srm).expect("read"), Some(plain));
        write(
            &t.0.join("Roms/GBA/.game_config/Crash Nitro Kart (USA).cfg"),
            b"core = \"vba_next_libretro\"\n",
        );
        let found = saves::of(&paths, &game).expect("game");
        assert_eq!(found.core(), "gpSP", "VBA Next is not installed");
    }

    #[test]
    fn no_saves_without_retroarch_or_in_guest_mode() {
        let (t, paths) = card("none");
        write(
            &t.0.join("Emu/NATIVE/launch.sh"),
            b"#!/bin/sh\n./native \"$1\"\n",
        );
        write(&t.0.join("Roms/NATIVE/Game.bin"), b"");
        assert!(saves::of(&paths, &rom(&paths, "NATIVE", "Game.bin")).is_none());
        let kirby = rom(&paths, "GB", "Kirby's Block Ball (USA, Europe).gb");
        assert!(saves::of(&paths, &kirby).is_some());
        fs::create_dir_all(t.0.join("Saves/MainProfile")).expect("mkdir");
        assert!(saves::of(&paths, &kirby).is_none());
    }

    #[test]
    fn the_scan_finds_the_games_whose_saves_changed() {
        use crate::library::sync::{layout, record, scan};
        let (t, paths) = card("scan");
        let kirby = rom(&paths, "GB", "Kirby's Block Ball (USA, Europe).gb");
        let other = rom(&paths, "GB", "Missing.gb");
        let mut record = record::Record::open(&t.0.join("sync"), "webdav://nas/saves/");
        let found = scan::changed(&paths, &record, &[kirby.clone(), other], false);
        assert_eq!(found, [layout::Game::of(&kirby)], "a Save the record lacks");
        // The record has the Save as it is on the card.
        let files = layout::game_files(&paths, &kirby).expect("files");
        let srm = &files.files[0];
        assert_eq!(srm.remote, "Saves/gb/Kirby's Block Ball (USA, Europe).srm");
        let meta = fs::metadata(files.saves.path(srm.kind)).expect("save");
        record.set(
            &srm.remote,
            record::Entry {
                stamp: record::Stamp::of(&meta),
                hash: String::new(),
                version: "v1".into(),
                racy: false,
            },
        );
        record.add_game(&layout::Game::of(&kirby));
        assert!(scan::changed(&paths, &record, &[], false).is_empty());
        // A new write changes the stamp.
        files.saves.write(srm.kind, b"new").expect("write");
        assert_eq!(
            scan::changed(&paths, &record, &[], false),
            [layout::Game::of(&kirby)]
        );
        // A new Savestate counts only with Savestates on.
        let meta = fs::metadata(files.saves.path(srm.kind)).expect("save");
        record.restamp(&srm.remote, record::Stamp::of(&meta));
        let name = "Kirby's Block Ball (USA, Europe).state1";
        files.states.write(name, b"state").expect("write");
        assert!(
            t.0.join("Saves/CurrentProfile/states/Gambatte")
                .join(name)
                .is_file()
        );
        assert!(scan::changed(&paths, &record, &[], false).is_empty());
        assert_eq!(
            scan::changed(&paths, &record, &[], true),
            [layout::Game::of(&kirby)]
        );
    }
}
