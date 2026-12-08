//! The Miyoo Mini Flip and Mini Plus, with Onion OS or the stock firmware.
//!
//! One build runs on both firmwares. The SD card decides which one the
//! console started: Onion lives in `.tmp_update/`, and the stock
//! `/customer/main` runs Onion's `runtime.sh` from there when it exists.
//! [`firmware`] reads the answer once. [`onion`] and [`stock`] have each
//! firmware's paths and the checks that turn its features on.
//!
//! The emulator packages, `Emu/<id>/config.json`, and the command lines
//! that start games and apps are the same on both firmwares.

pub mod cores;
pub mod keymon;
pub mod models;
pub mod onion;
pub mod power;
pub mod procdata;
pub mod stock;
pub mod timezone;

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use serde_json::Value;

use super::{Caps, SystemSettings, WifiControl};

use crate::library::emulators::{self, EmulatorDef, Kind};
use crate::library::games::Rom;
use crate::paths::Paths;
use crate::systems::folders::RomFolder;

/// The name of this system's release zip (see [`crate::net::update`]).
pub const SYSTEM: &str = "miyoo";

/// Kiln's folder in the release zip (see [`crate::update`]).
pub const APP_IN_ZIP: &str = "App/Kiln";

/// The SD card (see [`super::sdcard`]).
pub const SDCARD: &str = "/mnt/SDCARD";

/// Neither firmware has a CA store: `launch.sh` and the home scripts set
/// `SSL_CERT_FILE` to the `cacert.pem` that Kiln ships.
pub const CA_FILE: Option<&str> = None;

/// The libraries RetroArch's cores load: the firmware's, and Onion's on
/// Onion. A folder that does not exist is skipped.
pub const CORE_LIBRARY_PATH: &str =
    "/lib:/config/lib:/customer/lib:/mnt/SDCARD/miyoo/lib:/mnt/SDCARD/.tmp_update/lib";

/// The stock boot loop. It is in flash, so Onion keeps it too.
pub const CUSTOMER_MAIN: &str = "/customer/main";

/// The system the console started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firmware {
    Onion,
    /// The stock Miyoo firmware, with no other system on the SD card.
    Stock,
    /// Another system in `.tmp_update/`, or a console without the stock
    /// boot loop. Kiln runs as an app with the stock paths and none of the
    /// firmware's features.
    Other,
}

static FIRMWARE: LazyLock<Firmware> = LazyLock::new(|| {
    let found = detect(&super::sdcard(), Path::new(CUSTOMER_MAIN));
    tracing::info!(firmware = ?found);
    if found == Firmware::Other {
        tracing::warn!(
            "neither Onion (.tmp_update/onionVersion/version.txt) nor the stock firmware \
             ({CUSTOMER_MAIN} without .tmp_update/): Kiln runs without the firmware's features"
        );
    }
    found
});

/// The system the console started, read once. Unit tests run as Onion.
pub fn firmware() -> Firmware {
    if cfg!(test) {
        return Firmware::Onion;
    }
    *FIRMWARE
}

/// Onion has `.tmp_update/onionVersion/version.txt`. `.tmp_update/runtime.sh`
/// alone is not enough: it is the stock loop's own hook, open to any
/// system. Without `.tmp_update/`, the stock loop runs MainUI.
pub fn detect(sdcard: &Path, customer_main: &Path) -> Firmware {
    let sysdir = sdcard.join(".tmp_update");
    if sysdir.join("onionVersion/version.txt").is_file() {
        Firmware::Onion
    } else if !sysdir.exists() && customer_main.is_file() {
        Firmware::Stock
    } else {
        Firmware::Other
    }
}

/// What every firmware has: Apps and the downloads. The firmware's own
/// checks add the rest.
pub const BASE: Caps = Caps {
    packages: false,
    services: false,
    system_settings: SystemSettings::None,
    wifi: WifiControl::None,
    game_switcher: false,
    home_toggle: false,
    apps: true,
    game_core_override: false,
    // About 40 MB are free while Kiln runs, and Kiln takes 12 to 13 MB
    // with a system's list. A row costs about 200 bytes while the list is
    // built (the torrent's file entry and the index entry), so 20,000 rows
    // are 4 MB. That covers Redump's PlayStation set (about 11,000 discs)
    // and FBNeo's arcade games (8,500 sets).
    catalogue_rows: 20_000,
    max_downloads: 1,
    time_zone: false,
    save_sync: false,
};

pub fn caps() -> Caps {
    let paths = paths();
    let caps = match firmware() {
        Firmware::Onion => onion::caps(&paths),
        Firmware::Stock => stock::caps(&paths),
        Firmware::Other => BASE,
    };
    tracing::info!(?caps);
    caps
}

pub fn paths() -> Paths {
    match firmware() {
        Firmware::Onion => onion::paths(),
        Firmware::Stock | Firmware::Other => stock::paths(),
    }
}

/// The model of this console, read once (see [`models::detect`]).
pub fn model() -> models::Model {
    static MODEL: LazyLock<models::Model> = LazyLock::new(|| {
        let folder = stock::customer_dir()
            .and_then(|dir| dir.file_name().map(|f| f.to_string_lossy().into_owned()));
        let devices = fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
        models::detect(folder.as_deref(), &devices)
    });
    *MODEL
}

/// The panel of this console.
pub fn panel() -> crate::ui_scale::Panel {
    model().panel()
}

/// MainUI starts every game and app with this preload. Onion's MainUI
/// runs from `miyoo/app`. The stock one has `libpadsp.so` in flash.
pub fn preload() -> &'static str {
    match firmware() {
        Firmware::Onion => onion::PRELOAD,
        Firmware::Stock | Firmware::Other => stock::PRELOAD,
    }
}

/// The line MainUI writes to `cmd_to_run.sh` to start `app`. Onion's
/// runtime.sh takes the second word, the folder followed by `;`, to look
/// for the app's `full_resolution` file.
pub fn app_command(app: &crate::library::apps::App) -> String {
    format!(
        "cd {dir}; chmod a+x ./{launch}; {preload} ./{launch}",
        dir = app.dir.display(),
        launch = app.launch,
        preload = preload(),
    )
}

/// The line MainUI writes to `cmd_to_run.sh`. A game with a
/// [`Rom::script`] has it before the game, as Onion's Search writes it.
pub fn command(rom: &crate::library::games::Rom) -> String {
    format!(
        "{} \"{}\" \"{}\"",
        preload(),
        rom.launch.display(),
        rom.list_rompath()
    )
}

/// The script that starts `rom` in place of its emulator's `launch.sh`
/// (see [`cores`]). Only Onion's runtime.sh runs one.
pub fn game_script(paths: &Paths, rom: &Rom) -> Option<std::path::PathBuf> {
    if firmware() != Firmware::Onion {
        return None;
    }
    cores::script(paths, rom)
}

/// Where the RetroArch core that starts `rom` keeps its files. `Err` when
/// Onion's DraStic settings file exists but cannot be read.
pub fn game_files(
    paths: &Paths,
    rom: &Rom,
) -> anyhow::Result<Option<crate::library::retroarch::GameFiles>> {
    match firmware() {
        Firmware::Onion => onion::game_files(paths, rom),
        Firmware::Stock => Ok(stock::game_files(paths, rom)),
        Firmware::Other => Ok(None),
    }
}

/// RetroArch as the emulators' `launch.sh` run it on both firmwares:
/// `RetroArch/retroarch` (`ra32.ss` on the stock firmware) with `HOME` set
/// to that folder and no `-c`, so it reads
/// `RetroArch/.retroarch/retroarch.cfg`, and the core from
/// `RetroArch/.retroarch/cores`.
fn retroarch(paths: &Paths) -> crate::library::retroarch::Install {
    let dir = paths.sdcard.join("RetroArch");
    crate::library::retroarch::Install {
        config: dir.join(".retroarch/retroarch.cfg"),
        home: dir.clone(),
        cores: dir.join(".retroarch/cores"),
        app: dir,
        content_dir: crate::library::retroarch::ContentDir::Beside,
    }
}

/// Does what the stock MainUI does before it starts `rom`: its emulators
/// read the game from `/proc/data` (see [`procdata`]). Kiln starts the
/// game anyway when that fails.
pub fn prepare_game(rom: &Rom) {
    if firmware() != Firmware::Stock || !Path::new(procdata::PROC_DATA).exists() {
        return;
    }
    if let Err(e) = procdata::write(&rom.rompath) {
        tracing::warn!("{}: {e}", procdata::PROC_DATA);
    }
}

/// Emulator folders that start no games: Onion's search and the stock
/// firmware's video and PDF players.
const SKIPPED: &[&str] = &["SEARCH", "ffplay", "green"];

/// The emulators of `Emu/` and of `RApp/` beside it, `Emu/` first, each in
/// name order.
pub fn emulator_defs(emu_dir: &Path) -> Vec<EmulatorDef> {
    let rapp = emu_dir.parent().map(|sd| sd.join("RApp"));
    let mut defs = Vec::new();
    for (dir, kind) in [
        (Some(emu_dir.to_path_buf()), Kind::Main),
        (rapp, Kind::RApp),
    ] {
        let Some(dir) = dir else { continue };
        let mut found: Vec<EmulatorDef> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                !name.starts_with('.') && !SKIPPED.contains(&name.as_ref())
            })
            .filter_map(|e| load(&e.path(), kind))
            .filter(|emu| emu.launch.is_file())
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        defs.extend(found);
    }
    defs
}

/// The ROM folders of the card that holds `emu_dir`, with their
/// emulators, as [`crate::os::emulators`] gives them.
#[cfg(test)]
pub fn folders(emu_dir: &Path) -> Vec<(crate::library::games::Emulator, usize)> {
    let card = emu_dir.parent().unwrap_or(emu_dir).to_path_buf();
    emulators::folders_on(&[card], false, &emulator_defs(emu_dir))
}

/// Reads `Emu/<id>/config.json` or `RApp/<id>/config.json`.
fn load(dir: &Path, kind: Kind) -> Option<EmulatorDef> {
    let data = fs::read(dir.join("config.json")).ok()?;
    let config: Value = serde_json::from_slice(&data).ok()?;
    let get = |key: &str| config.get(key).and_then(Value::as_str).map(str::trim);
    let launch = dir.join(get("launch").filter(|s| !s.is_empty())?);
    let rompath = get("rompath")
        .filter(|s| !s.is_empty())
        .map(|p| dir.join(p));
    let imgpath = get("imgpath")
        .filter(|s| !s.is_empty())
        .map(|p| dir.join(p));
    let name = dir.file_name()?.to_string_lossy().into_owned();
    let prefix = match kind {
        Kind::Main => "Emu",
        Kind::RApp => "RApp",
    };
    let label = get("label")
        .filter(|s| !s.is_empty())
        .map_or_else(|| name.clone(), str::to_owned);
    let extlist = get("extlist")
        .unwrap_or("")
        .split('|')
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    let flag = |key: &str| {
        config
            .get(key)
            .and_then(Value::as_i64)
            .is_some_and(|v| v != 0)
    };
    let core = fs::read_to_string(&launch)
        .ok()
        .and_then(|script| emulators::core_of_script(&script).map(str::to_owned));
    let mut systems = match kind {
        Kind::Main => emulators::systems_by_name(&name),
        Kind::RApp => Vec::new(),
    };
    // The core says what else the emulator runs: Onion's `Emu/FC` runs
    // FDS games with FCEUmm.
    if let Some(core) = &core {
        for &s in emulators::core_systems(core) {
            if !systems.contains(&s) {
                systems.push(s);
            }
        }
    }
    if systems.is_empty() {
        systems = emulators::systems_by_name(&name);
    }
    if systems.is_empty()
        && let Some(folder) = rompath
            .as_deref()
            .and_then(crate::library::games::rom_folder_of)
            .and_then(|(n, _)| RomFolder::by_id(&n))
    {
        systems = folder.systems().to_vec();
    }
    Some(EmulatorDef {
        id: format!("{prefix}/{name}"),
        label,
        kind,
        launch,
        rompath,
        imgpath,
        extlist,
        shortname: flag("shortname"),
        hidebios: flag("hidebios"),
        systems,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_firmware() {
        let root = std::env::temp_dir().join(format!("kiln-test-firmware-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sd = root.join("sd");
        let main = root.join("main");
        fs::create_dir_all(&sd).unwrap();
        assert_eq!(detect(&sd, &main), Firmware::Other);
        fs::write(&main, "#!/bin/sh\n").unwrap();
        assert_eq!(detect(&sd, &main), Firmware::Stock);
        // runtime.sh alone is the hook of any system.
        fs::create_dir_all(sd.join(".tmp_update")).unwrap();
        fs::write(sd.join(".tmp_update/runtime.sh"), "").unwrap();
        assert_eq!(detect(&sd, &main), Firmware::Other);
        fs::create_dir_all(sd.join(".tmp_update/onionVersion")).unwrap();
        fs::write(sd.join(".tmp_update/onionVersion/version.txt"), "v4.3.1").unwrap();
        assert_eq!(detect(&sd, &main), Firmware::Onion);
        fs::remove_dir_all(&root).unwrap();
    }
}
