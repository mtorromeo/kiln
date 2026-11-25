//! Onion OS on the Miyoo Mini Flip and Mini Plus.

use std::path::{Path, PathBuf};

use super::{BASE, Caps, WifiControl};
use crate::console::system::SystemPaths;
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
        ..BASE
    }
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
