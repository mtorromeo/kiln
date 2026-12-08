//! The Anbernic RG35XXSP with its stock firmware.
//!
//! Kiln replaces the stock frontend `dmenu.bin` through the firmware's own
//! hook (see `rg35xxsp/dmenu.bin`): `dmenu_ln` runs the wrapper, the
//! wrapper runs Kiln, and Kiln starts a game by writing the command to
//! `/tmp/.next` and exiting with 0. The systems and their commands are
//! the stock frontend's, compiled in ([`systems`]). The games can be on
//! either SD card.

pub mod apps;
pub mod levels;
pub mod nm;
pub mod power;
pub mod systems;
pub mod timezone;

use std::path::{Path, PathBuf};

use super::Caps;
use crate::console::system::SystemPaths;
use crate::library::emulators::{self, EmulatorDef, Kind};
use crate::library::games::{self, Rom};
use crate::library::retroarch::{ContentDir, GameFiles, Install};
use crate::paths::Paths;
use crate::systems::folders::RomFolder;

/// The stock firmware has none of Onion's packages, services or settings
/// files, and Kiln is its only menu. NetworkManager runs Wi-Fi ([`nm`]). Its apps are the scripts of
/// `Roms/APPS/` ([`apps`]).
pub const CAPS: Caps = Caps {
    packages: false,
    services: false,
    system_settings: super::SystemSettings::None,
    wifi: super::WifiControl::NetworkManager,
    game_switcher: false,
    home_toggle: false,
    apps: true,
    game_core_override: false,
    // 1 GB of RAM: 200,000 rows are about 40 MB, more than any torrent
    // of the sources lists (MAME's split set has 43,000 files).
    catalogue_rows: 200_000,
    max_downloads: 4,
    time_zone: true,
    levels: true,
    save_sync: true,
};

/// The RG35XXSP's panel is 3.5 inches.
pub fn panel() -> crate::ui_scale::Panel {
    crate::ui_scale::Panel {
        width: 640,
        height: 480,
        inches: 3.5,
    }
}

pub fn caps() -> Caps {
    CAPS
}

/// The name of this system's release zip (see [`crate::net::update`]).
pub const SYSTEM: &str = "rg35xxsp";

/// Kiln's folder in the release zip (see [`crate::update`]). The zip also
/// has the frontend wrapper `dmenu.bin` at its root.
pub const APP_IN_ZIP: &str = "Kiln";

/// The card in the first slot, which the system boots from.
pub const SDCARD: &str = "/mnt/mmc";
/// The card in the second slot, when there is one.
pub const SDCARD2: &str = "/mnt/sdcard";

/// Ubuntu's CA store.
pub const CA_FILE: Option<&str> = Some("/etc/ssl/certs/ca-certificates.crt");

/// The libraries of the 32-bit RetroArch and its cores.
pub const CORE_LIBRARY_PATH: &str = "/usr/lib32:/usr/lib:/mnt/vendor/lib";

const BATTERY: &str = "/sys/class/power_supply/axp2202-battery";

pub fn paths() -> Paths {
    let sdcard = super::sdcard();
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
        .unwrap_or_else(|| sdcard.join("Kiln"));
    // Onion's files that this firmware lacks. Nothing reads or writes them
    // while the matching CAPS entry is off; the folder does not exist.
    let none = app_dir.join(".onion");
    Paths {
        system: SystemPaths {
            file: none.join("system.json"),
            device_copy: None,
            changed_flag: none.join("settings_changed"),
        },
        // A multilingual font of the firmware with Chinese, Arabic and
        // Bengali (fc-scan lists "zh-cn", "ar" and "bn").
        fallback_font: PathBuf::from("/mnt/mod/ctrl/configs/default.ttf"),
        font: app_dir.join("fonts/NotoSans-UI.ttf"),
        onion_version: none.join("version.txt"),
        network_script: none.join("update_networking.sh"),
        config_dir: none.clone(),
        smb_conf: none.join("smb.conf"),
        vncserver: none.join("vncserver"),
        hotspot_flag: none.join(".hotspotState"),
        // The zone's name, such as `Europe/Rome`: musl reads its file from
        // /usr/share/zoneinfo (see `timezone`).
        tz: PathBuf::from("/etc/timezone"),
        battery: PathBuf::from(format!("{BATTERY}/capacity")),
        axp_test: none.join("axp_test"),
        charge_status: Some(PathBuf::from(format!("{BATTERY}/status"))),
        // The apps are on both cards (see `apps::list`).
        apps: none.join("App"),
        // No such folder: it only gives recent and favourite entries the
        // `Emu/<id>/launch` form that names their system (see
        // `games::Emulator::launch`).
        emu: app_dir.join("Emu"),
        home: false,
        frontend: true,
        card_slots: vec![sdcard.clone(), PathBuf::from(SDCARD2)],
        cmd_to_run: none.join("cmd_to_run.sh"),
        quick_switch: None,
        next_cmd: PathBuf::from("/tmp/.next"),
        game_switcher_flag: none.join(".runGameSwitcher"),
        home_startup: none.join("kiln-home.sh"),
        resume_state: PathBuf::from("/tmp/kiln_state.json"),
        recent: app_dir.join("recentlist.json"),
        // Always present, so the recent list is always `recent`.
        show_recents_flag: app_dir.clone(),
        recent_hidden: app_dir.join("recentlist-hidden.json"),
        // shortname,"Chinese name","Full name" for 21,000 arcade games.
        arcade_names: PathBuf::from("/mnt/vendor/bin/arcade-plus.csv"),
        favourites: app_dir.join("favourite.json"),
        saves: none.join("Saves"),
        screenshots: none.join("Screenshots"),
        packages_emu: none.join("PackageManager"),
        pacman_install: none.join("pacman_install.sh"),
        active_icon_pack: none.join("active_icon_pack"),
        default_icon_pack: none.join("Icons"),
        app_dir,
        sdcard,
    }
}

/// The emulators of the stock frontend's table: one per row, which starts
/// a game with the row's core or program.
pub fn emulator_defs(paths: &Paths) -> Vec<EmulatorDef> {
    systems::SYSTEMS
        .iter()
        .map(|row| {
            let mut systems = RomFolder::get(row.dir).systems().to_vec();
            if let Some(core) = row.core {
                for &s in emulators::core_systems(core.trim_end_matches("_libretro.so")) {
                    if !systems.contains(&s) {
                        systems.push(s);
                    }
                }
            }
            let program = match row.dir {
                "PSP" => "PPSSPP",
                "NDS" => "DraStic",
                "OPENBOR" => "OpenBOR",
                "JAVA" => "J2ME",
                "PORTS" => "Ports",
                _ => row
                    .core
                    .map_or(row.dir, |c| c.trim_end_matches("_libretro.so")),
            };
            EmulatorDef {
                id: row.dir.to_owned(),
                label: format!("{program} ({})", row.dir),
                kind: Kind::Main,
                launch: paths.emu.join(row.dir).join("launch"),
                rompath: None,
                imgpath: None,
                extlist: row.extensions.iter().map(|e| (*e).to_owned()).collect(),
                shortname: row.arcade,
                hidebios: row.arcade,
                systems,
            }
        })
        .collect()
}

/// Where the RetroArch core that starts `rom` keeps its Saves and
/// Savestates (see [`crate::library::retroarch`]): the core of the
/// system's row, which [`command`] starts with `-L` from RetroArch's
/// `cores/`, and the configuration that [`systems::retroarch_config`]
/// picks. The firmware's configuration keeps the files "in the content's
/// folder", which its RetroArch takes as `saves_RA` and `states_RA` on the
/// game's card, sorted by core (see [`ContentDir::CardMirror`]). `None`
/// for a system that a program of its own starts.
pub fn game_files(rom: &Rom) -> Option<GameFiles> {
    let system = games::emu_id(rom).and_then(|id| systems::by_dir(&id))?;
    if (system.dir, system.core) == ("NDS", None) {
        return Some(drastic(&rom.rompath));
    }
    let core = system.core?.strip_suffix(".so")?;
    if !core.ends_with("_libretro") {
        return None;
    }
    let settings = std::fs::read_to_string(systems::LAUNCH_SETTINGS).unwrap_or_default();
    let config = systems::retroarch_config(
        &rom.rompath,
        systems::Installed::read(),
        &settings,
        std::path::Path::exists,
    );
    let install = retroarch(config);
    let core = install.core(core)?;
    Some(install.game_files(core, &rom.rompath))
}

/// The files of the Nintendo DS game `content`, which [`command`] starts
/// with the firmware's DraStic through `setNDS.sh`. The script links
/// DraStic's `backup/` to `save_nds/backup` on the game's card, the card
/// in slot 2 when the path starts with [`SDCARD2`], else the card in slot 1.
fn drastic(content: &Path) -> GameFiles {
    let card = if content.starts_with(SDCARD2) {
        SDCARD2
    } else {
        SDCARD
    };
    crate::library::native::drastic(
        PathBuf::from("/mnt/vendor/deep/drastic/drastic"),
        Path::new(card).join("save_nds/backup"),
        content,
    )
}

/// RetroArch as [`command`] starts it, reading `config`. `dmenu_ln` runs
/// it without `HOME`; the firmware's configuration names no folder with
/// `~` that the Saves or Savestates use.
fn retroarch(config: PathBuf) -> Install {
    let dir = PathBuf::from(systems::RETROARCH_DIR);
    Install {
        config,
        home: PathBuf::from("/"),
        cores: dir.join("cores"),
        app: dir,
        content_dir: ContentDir::CardMirror,
    }
}

/// The script for `/tmp/.next` that starts `rom`. Empty for a game whose
/// system Kiln does not know.
pub fn command(rom: &Rom) -> String {
    let Some(system) = games::emu_id(rom).and_then(|id| systems::by_dir(&id)) else {
        tracing::warn!("{}: unknown system", rom.launch.display());
        return String::new();
    };
    systems::command(
        system,
        system.core,
        &rom.rompath.to_string_lossy(),
        systems::Installed::read(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kiln-test-rg-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, b"").expect("file");
    }

    #[test]
    fn saves_go_to_the_folders_of_the_card() {
        use crate::library::retroarch::Core;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/saves/rg35xxsp");
        for cfg in ["retroarch.cfg", "retroarch_GBA.cfg"] {
            let install = retroarch(fixture.join(cfg));
            for (card, folder) in [("sdcard", "/mnt/sdcard"), ("mmc", "/mnt/mmc")] {
                let rom = PathBuf::from(format!("{folder}/Roms/GBA/RPG/Golden Sun (USA).gba"));
                let files = install.game_files(Core::named("mGBA"), &rom);
                assert_eq!(
                    files.saves,
                    Path::new(&format!("{folder}/saves_RA/Roms/GBA/RPG/mGBA")),
                    "{cfg} on {card}"
                );
                assert_eq!(
                    files.states.as_deref(),
                    Some(Path::new(&format!("{folder}/states_RA/Roms/GBA/RPG/mGBA"))),
                    "{cfg} on {card}"
                );
                assert_eq!(files.stem, "Golden Sun (USA)");
            }
        }
    }

    #[test]
    fn drastic_keeps_the_saves_on_the_games_card() {
        let mmc = drastic(Path::new("/mnt/mmc/Roms/NDS/Game.zip"));
        assert_eq!(mmc.core.library_name, "DraStic");
        assert_eq!(mmc.saves, Path::new("/mnt/mmc/save_nds/backup"));
        assert_eq!(mmc.states, None);
        let sd = drastic(Path::new("/mnt/sdcard/Roms/NDS/Game.zip"));
        assert_eq!(sd.saves, Path::new("/mnt/sdcard/save_nds/backup"));
        // A Save that DraStic wrote on the console is read whole.
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/saves/rg35xxsp");
        let rom = "1528 - Fullmetal Alchemist - Trading Card Game (U)(Xenophobia).zip";
        let mut files = drastic(&Path::new("/mnt/mmc/Roms/NDS").join(rom));
        files.saves = fixture.join("save_nds/backup");
        let saves = crate::library::saves::GameSaves::new(files);
        let data = saves
            .read(crate::library::saves::Kind::Srm)
            .expect("read")
            .expect("a Save");
        assert_eq!((data.len(), crc32fast::hash(&data)), (8314, 0xe04d_3218));
        assert!(data.ends_with(b"|-DESMUME SAVE-|"));
    }

    #[test]
    fn games_from_both_cards() {
        let t = TempDir::new("cards");
        let (one, two) = (t.0.join("mmc"), t.0.join("sdcard"));
        touch(&one.join("Roms/GB/Tetris.gb"));
        touch(&one.join("Roms/GB/RPG/Zelda.gb"));
        touch(&two.join("Roms/GB/Alleyway.zip"));
        touch(&two.join("Roms/GB/RPG/Mana.gb"));
        touch(&two.join("Roms/GB/notes.txt"));
        touch(&two.join("Roms/MDCD/Sonic CD.chd"));
        let paths = paths();
        let defs = emulator_defs(&paths);
        let found = emulators::folders_on(&[one.clone(), two.clone()], true, &defs);
        let get = |id: &str| {
            found
                .iter()
                .find(|(e, _)| e.id == id)
                .map(|(e, _)| e.clone())
        };
        let emu = get("GB").expect("GB");
        assert_eq!(emu.roots.len(), 2);
        let entries = games::list(&emu, Path::new(""), None);
        let titles: Vec<_> = entries.iter().map(|e| e.title()).collect();
        assert_eq!(titles, ["RPG", "Alleyway", "Tetris"]);
        let games::Entry::Game { file, title, root } = &entries[1] else {
            panic!("not a game");
        };
        let rom = Rom::new(&emu, *root, Path::new(""), file, title);
        assert_eq!(rom.rompath, two.join("Roms/GB/Alleyway.zip"));
        assert_eq!(rom.imgpath, two.join("Roms/GB/Imgs/Alleyway.png"));
        assert_eq!(games::emu_id(&rom).as_deref(), Some("GB"));
        assert!(command(&rom).ends_with(&format!("'{}'", rom.rompath.display())));
        let inner: Vec<_> = games::list(&emu, Path::new("RPG"), None)
            .iter()
            .map(|e| e.title().to_owned())
            .collect();
        assert_eq!(inner, ["Mana", "Zelda"]);

        // Sega CD's folder on the RG35XXSP is MDCD.
        let emu = get("MDCD").expect("SEGACD");
        assert_eq!(emu.roots.len(), 1);
        assert_eq!(emu.label, "Sega - Mega CD / Sega CD");
        assert_eq!(emu.emulator, "MDCD");
        assert!(get("PSP").is_none());
    }
}
