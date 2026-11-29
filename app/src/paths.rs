//! The files that Kiln reads or writes. [`crate::os`] fills them in for the
//! console Kiln is built for.

use std::path::{Path, PathBuf};

use crate::console::system::SystemPaths;

#[derive(Debug, Clone)]
pub struct Paths {
    pub sdcard: PathBuf,
    /// `App/Kiln/`, where the binary is: download cache, queue and settings.
    pub app_dir: PathBuf,
    pub system: SystemPaths,
    /// Font for the scripts that the bundled Latin font lacks (CJK covers
    /// Japanese).
    pub fallback_font: PathBuf,
    /// The main font, unless `settings.json` names another one.
    pub font: PathBuf,
    pub onion_version: PathBuf,
    pub network_script: PathBuf,
    /// `.tmp_update/config/`: Onion's flag files.
    pub config_dir: PathBuf,
    /// Samba's shares, edited by Tweaks.
    pub smb_conf: PathBuf,
    pub vncserver: PathBuf,
    /// Present while the hotspot is on.
    pub hotspot_flag: PathBuf,
    /// keymon reads mute from this flag, not from system.json.
    pub mute_flag: PathBuf,
    /// Onion's TZ string, chosen in Tweaks. Elsewhere Kiln keeps the zone
    /// in `settings.json` (`os::timezone`).
    pub tz: PathBuf,
    /// Battery percentage written by Onion's batmon.
    pub battery: PathBuf,
    /// Prints `{"battery":100, "voltage":4207, "charging":3}`. Onion only.
    pub axp_test: PathBuf,
    /// A sysfs file that reads `Charging` while the battery charges. When
    /// set, it is used in place of [`Paths::axp_test`].
    pub charge_status: Option<PathBuf>,
    /// `App/`: one folder per app. Onion only.
    #[cfg_attr(not(feature = "miyoo"), allow(dead_code))]
    pub apps: PathBuf,
    /// `Emu/`: one folder per emulator package.
    pub emu: PathBuf,
    /// Kiln runs in MainUI's place (see [`crate::app::home`]). Onion only.
    pub home: bool,
    /// Kiln is the console's frontend, the only interface on screen: it
    /// starts games through [`Paths::next_cmd`] and never exits to another
    /// menu. The RG35XXSP's stock firmware runs Kiln this way.
    pub frontend: bool,
    /// The SD card slots that may hold a `Roms/` folder, in slot order. Only
    /// the mounted ones count (see [`Paths::cards`]). The Miyoo has one
    /// card.
    #[cfg(feature = "rg35xxsp")]
    pub card_slots: Vec<PathBuf>,
    /// The command to run next when Kiln runs as an app: Onion's
    /// runtime.sh runs it, and on the stock Miyoo firmware Kiln's
    /// `launch.sh` does.
    pub cmd_to_run: PathBuf,
    /// Makes Onion's runtime.sh keep `cmd_to_run` after the current command
    /// exits. The stock Miyoo firmware has no such flag: Kiln's `launch.sh`
    /// runs `cmd_to_run` there.
    pub quick_switch: Option<PathBuf>,
    /// Where the main interface leaves the next command: on Onion,
    /// runtime.sh moves it to `cmd_to_run` once MainUI exits; on the
    /// RG35XXSP, `dmenu_ln` runs it once the frontend exits.
    pub next_cmd: PathBuf,
    /// runtime.sh opens the GameSwitcher while this flag exists.
    pub game_switcher_flag: PathBuf,
    /// `.tmp_update/startup/kiln-home.sh`: present while Kiln is the main
    /// interface at boot.
    pub home_startup: PathBuf,
    /// The pages open when Kiln last started a game or an app.
    pub resume_state: PathBuf,
    /// Recent games, used while this flag exists.
    pub recent: PathBuf,
    pub show_recents_flag: PathBuf,
    /// Recent games while the list is hidden.
    pub recent_hidden: PathBuf,
    /// `shortname<TAB>"Full name"` lines that MainUI uses (through
    /// `libgamename.so`) to name arcade games.
    pub arcade_names: PathBuf,
    /// MainUI's favourites, one JSON object per line.
    pub favourites: PathBuf,
    /// Profiles with RetroArch saves, states and GameSwitcher screenshots.
    pub saves: PathBuf,
    /// Screenshots taken with Onion's shortcut, `<stem>_NNN.png`.
    pub screenshots: PathBuf,
    /// The Package Manager's emulator packages, one folder each.
    pub packages_emu: PathBuf,
    /// Copies a package to the SD card: `pacman_install.sh <data dir> <package>`.
    pub pacman_install: PathBuf,
    /// Holds the path of the icon pack in use.
    pub active_icon_pack: PathBuf,
    pub default_icon_pack: PathBuf,
}

impl Paths {
    /// Kiln is the interface the console comes back to after a game: it
    /// keeps its pages for the next start and has no way out to another
    /// menu.
    pub fn main_interface(&self) -> bool {
        self.home || self.frontend
    }

    /// `settings.json`, the user's settings (`crate::settings`).
    pub fn settings(&self) -> PathBuf {
        self.app_dir.join("settings.json")
    }

    /// The card slots with a card in them. The first slot is always
    /// listed: the system boots from it.
    #[cfg(feature = "rg35xxsp")]
    pub fn cards(&self) -> Vec<PathBuf> {
        mounted_cards(&self.card_slots)
    }
}

/// The `slots` with a card in them, from `/proc/mounts`. The first slot is
/// always listed.
pub fn mounted_cards(slots: &[PathBuf]) -> Vec<PathBuf> {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    mounted(slots, &mounts)
}

/// The `slots` that `mounts` (in `/proc/mounts` format) lists as mount
/// points, and the first slot in any case.
fn mounted(slots: &[PathBuf], mounts: &str) -> Vec<PathBuf> {
    slots
        .iter()
        .enumerate()
        .filter(|(i, slot)| {
            *i == 0
                || mounts
                    .lines()
                    .filter_map(|l| l.split_whitespace().nth(1))
                    .any(|m| Path::new(m) == slot.as_path())
        })
        .map(|(_, slot)| slot.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_skip_empty_slots() {
        let slots = [PathBuf::from("/mnt/mmc"), PathBuf::from("/mnt/sdcard")];
        let one = "/dev/mmcblk0p1 /mnt/mmc vfat rw 0 0\n";
        assert_eq!(mounted(&slots, one), [PathBuf::from("/mnt/mmc")]);
        let two = "/dev/mmcblk0p1 /mnt/mmc vfat rw 0 0\n/dev/mmcblk1p1 /mnt/sdcard exfat rw 0 0\n";
        assert_eq!(mounted(&slots, two), slots);
        assert_eq!(mounted(&slots, ""), [PathBuf::from("/mnt/mmc")]);
    }
}
