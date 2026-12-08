//! What differs between the consoles Kiln runs on.
//!
//! `miyoo` is the Miyoo Mini Flip and Mini Plus, with Onion OS or the stock
//! firmware, which Kiln tells apart when it starts. `rg35xxsp` is the
//! Anbernic RG35XXSP with its stock firmware. The device feature (`miyoo`
//! or `rg35xxsp`) compiles one of them, and the rest of Kiln uses it
//! through this module. Code outside `os/` that only one console has is
//! compiled with that console's feature.

#[cfg(feature = "miyoo")]
pub mod miyoo;
#[cfg(feature = "rg35xxsp")]
pub mod rg35xxsp;
pub mod timezone;
pub mod zone;

use std::path::PathBuf;
use std::sync::LazyLock;

use crate::library::apps::App;
use crate::library::games::Rom;
use crate::paths::Paths;

#[cfg(feature = "miyoo")]
use miyoo as active;
#[cfg(feature = "rg35xxsp")]
use rg35xxsp as active;

/// The parts of Kiln that work only with what one system has.
#[derive(Debug, Clone, Copy)]
pub struct Caps {
    /// Onion's Package Manager: the "Not installed" systems.
    pub packages: bool,
    /// Onion's network services (Samba, SSH, VNC and the others).
    pub services: bool,
    /// The firmware program that Kiln pushes its system values to
    /// (`crate::console::system`): volume, brightness, colours, sleep timer and
    /// Wi-Fi. Kiln keeps the values in `settings.json` on every system.
    pub system_settings: SystemSettings,
    /// What runs Wi-Fi, and so how Settings manages its networks.
    pub wifi: WifiControl,
    /// Onion's GameSwitcher on MENU.
    pub game_switcher: bool,
    /// The setting that puts Kiln in MainUI's place.
    pub home_toggle: bool,
    /// The Apps page: MainUI's `App/` folders, or the stock frontend's
    /// `Roms/APPS/` scripts.
    pub apps: bool,
    /// Onion's per-game core (`.game_config/<game>.cfg`).
    pub game_core_override: bool,
    /// The most rows Kiln reads from one source's catalogue: the files
    /// under its `path` that its filters keep. A listing stops there, so a
    /// torrent of tens of thousands of files does not exhaust the RAM.
    pub catalogue_rows: usize,
    /// The most downloads that run at once. The user's `max_downloads`
    /// setting goes up to it; with 1 Settings has no row for it.
    pub max_downloads: usize,
    /// The time zone in Settings (`os::timezone`). Onion's is set in
    /// Tweaks.
    pub time_zone: bool,
    /// Save sync: Kiln knows where RetroArch keeps the Saves
    /// ([`game_files`]). Only Onion so far.
    pub save_sync: bool,
    /// Volume and brightness in Settings and on the keys, which Kiln
    /// handles itself (`rg35xxsp::levels`). On the Miyoo they are part of
    /// `system_settings`, and keymon handles the keys.
    #[cfg(feature = "rg35xxsp")]
    pub levels: bool,
}

/// The firmware program that keeps its own copy of the system values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemSettings {
    /// None. Kiln shows no system values but its own levels.
    None,
    /// Onion's keymon, which reads `system.json` again when
    /// `/tmp/settings_changed` appears.
    Onion,
    /// The stock keymon, which reads `system.json` at boot only and keeps
    /// the values in its shared memory (`miyoo::keymon`). Kiln writes both
    /// and applies the values with the stock MainUI's curves.
    #[cfg(feature = "miyoo")]
    Stock,
}

/// The program that runs Wi-Fi on a system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiControl {
    /// wpa_supplicant's control socket and Onion's network script, which
    /// also runs the hotspot. The `wifi` key of `system.json` says whether
    /// Wi-Fi is on.
    Onion,
    /// wpa_supplicant's control socket, with the driver, wpa_supplicant and
    /// udhcpc started by Kiln as the stock MainUI does (`miyoo::stock`).
    /// The `wifi` key of `system.json` says whether Wi-Fi is on. There is
    /// no hotspot.
    #[cfg(feature = "miyoo")]
    Stock,
    /// Nothing Kiln knows runs Wi-Fi. Settings has no Wi-Fi rows, and the
    /// status bar shows what wpa_supplicant's socket reports, if anything.
    None,
    /// NetworkManager through its D-Bus API (`rg35xxsp::nm`), which keeps
    /// the on and off state itself. There is no hotspot.
    #[cfg(feature = "rg35xxsp")]
    NetworkManager,
}

/// What the system can do, read once when Kiln first asks. On the Miyoo
/// it depends on the firmware and on the files each feature runs.
pub static CAPS: LazyLock<Caps> = LazyLock::new(active::caps);

/// The name of this system's release zip (see [`crate::net::update`]).
pub const SYSTEM: &str = active::SYSTEM;

/// Kiln's folder in the release zip, which has the folders of the SD card.
pub const APP_IN_ZIP: &str = active::APP_IN_ZIP;

/// The console's screen: its native resolution and panel size, read once
/// when Kiln first asks. The framebuffer's size can be less than the native
/// one, so it does not give the density (see [`crate::ui_scale`]).
pub static PANEL: LazyLock<crate::ui_scale::Panel> = LazyLock::new(active::panel);

/// The console's model, the start of its default Console name.
pub fn model() -> &'static str {
    #[cfg(feature = "miyoo")]
    return miyoo::model().name();
    #[cfg(feature = "rg35xxsp")]
    return "Anbernic RG35XXSP";
}

/// The CA store to give `SSL_CERT_FILE` when it is not set.
pub const CA_FILE: Option<&str> = active::CA_FILE;

/// The `LD_LIBRARY_PATH` that RetroArch's cores need to load.
pub const CORE_LIBRARY_PATH: &str = active::CORE_LIBRARY_PATH;

/// The boot SD card. In tests, `KILN_SDCARD` can name another folder.
pub fn sdcard() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = std::env::var_os("KILN_SDCARD") {
        return PathBuf::from(dir);
    }
    PathBuf::from(active::SDCARD)
}

pub fn paths() -> Paths {
    active::paths()
}

/// The SD card slots, the boot card first (see [`sdcard`]).
pub fn card_slots() -> Vec<PathBuf> {
    #[cfg(feature = "miyoo")]
    return vec![sdcard()];
    #[cfg(feature = "rg35xxsp")]
    return vec![sdcard(), PathBuf::from(rg35xxsp::SDCARD2)];
}

/// The name under `Roms/` of a ROM folder.
pub fn rom_folder(system: &crate::systems::folders::RomFolder) -> &'static str {
    system.id
}

/// The game extensions of `system_id` when Kiln has them compiled in.
/// `None` on Onion, where they are in `Emu/<id>/config.json`.
pub fn extensions(system_id: &str) -> Option<Vec<String>> {
    #[cfg(feature = "rg35xxsp")]
    return rg35xxsp::systems::by_dir(system_id)
        .map(|s| s.extensions.iter().map(|e| (*e).to_owned()).collect());
    #[cfg(feature = "miyoo")]
    {
        let _ = system_id;
        None
    }
}

/// The emulators that can start games.
pub fn emulator_defs(paths: &Paths) -> Vec<crate::library::emulators::EmulatorDef> {
    #[cfg(feature = "miyoo")]
    return miyoo::emulator_defs(&paths.emu);
    #[cfg(feature = "rg35xxsp")]
    return rg35xxsp::emulator_defs(paths);
}

/// The command that starts `rom`.
pub fn command(rom: &Rom) -> String {
    #[cfg(feature = "miyoo")]
    return miyoo::command(rom);
    #[cfg(feature = "rg35xxsp")]
    return rg35xxsp::command(rom);
}

/// The script that starts `rom` in place of its emulator's `launch.sh`,
/// with the core that the sources of its folder name.
pub fn game_script(paths: &Paths, rom: &Rom) -> Option<std::path::PathBuf> {
    #[cfg(feature = "miyoo")]
    return miyoo::game_script(paths, rom);
    #[cfg(feature = "rg35xxsp")]
    {
        let _ = (paths, rom);
        None
    }
}

/// Where the RetroArch core that starts `rom` keeps its Saves and
/// Savestates. `None` for a game that RetroArch does not start, and on a
/// firmware whose layout Kiln does not know. `Err` when a file that the
/// emulator's settings name cannot be read (see [`miyoo::game_files`]).
pub fn game_files(
    paths: &Paths,
    rom: &Rom,
) -> anyhow::Result<Option<crate::library::retroarch::GameFiles>> {
    #[cfg(feature = "miyoo")]
    return miyoo::game_files(paths, rom);
    #[cfg(feature = "rg35xxsp")]
    {
        let _ = paths;
        Ok(rg35xxsp::game_files(rom))
    }
}

/// Does what the system's own menu does before it starts `rom`.
pub fn prepare_game(rom: &Rom) {
    #[cfg(feature = "miyoo")]
    miyoo::prepare_game(rom);
    #[cfg(feature = "rg35xxsp")]
    let _ = rom;
}

/// The apps, sorted by label.
pub fn apps(paths: &Paths) -> Vec<App> {
    #[cfg(feature = "miyoo")]
    return crate::library::apps::list(&paths.apps, &paths.app_dir);
    #[cfg(feature = "rg35xxsp")]
    return rg35xxsp::apps::list(&paths.cards());
}

/// The command that starts `app`.
pub fn app_command(app: &App) -> String {
    #[cfg(feature = "miyoo")]
    return miyoo::app_command(app);
    #[cfg(feature = "rg35xxsp")]
    return rg35xxsp::apps::command(app);
}

/// Starts what handles the power key when the system leaves it to the
/// frontend. On Onion keymon handles it.
pub fn spawn_power_key() {
    #[cfg(feature = "rg35xxsp")]
    rg35xxsp::power::spawn();
    // The stock MainUI handles the power key itself, and Kiln in its place
    // has to as well. As an app, Kiln runs from cmd_to_run.sh, and keymon
    // handles the key.
    #[cfg(feature = "miyoo")]
    if miyoo::firmware() == miyoo::Firmware::Stock && crate::app::home::from_env() {
        miyoo::power::spawn();
    }
}
