//! Locations on the SD cards.

use std::path::{Path, PathBuf};

use crate::systems::folders::RomFolder;

#[derive(Debug, Clone)]
pub struct Paths {
    /// Downloaded `.torrent` files and parsed indexes.
    pub cache: PathBuf,
    /// Downloads in progress (same filesystem as `roms`, so moves are renames).
    pub tmp: PathBuf,
    /// Persisted download queue.
    pub queue: PathBuf,
    /// The SD card slots, the boot card first. Each card's `Roms/` has one
    /// folder per system (see [`Paths::rom_dirs`]).
    pub card_slots: Vec<PathBuf>,
    /// `Emu/`: Onion's installed emulators.
    pub emu: PathBuf,
    /// App settings (image types and their order).
    pub settings: PathBuf,
    /// Onion's Scraper settings, read for the default image type.
    pub onion_scraper: PathBuf,
    /// The firmware's full names of arcade sets
    /// ([`crate::finder::arcade_names`]).
    pub arcade_names: PathBuf,
    /// Onion's 7-Zip, which opens the RAR patch archives.
    pub seven_zip: PathBuf,
    /// RetroArch save states, one folder per core (`Supafaust/<game>.state.auto`).
    pub states: PathBuf,
    /// Kiln's app folder (`App/Kiln/`): SSH keys of `credentials.toml` are
    /// relative to it.
    #[cfg_attr(not(feature = "sftp"), allow(dead_code))]
    pub app_dir: PathBuf,
    /// The logins of the download sources (`finder::credentials`).
    pub credentials: PathBuf,
    /// The SFTP host keys Kiln has accepted.
    #[cfg_attr(not(feature = "sftp"), allow(dead_code))]
    pub known_hosts: PathBuf,
}

impl Paths {
    /// Download data lives next to the binary (`App/Kiln/`); ROM and emulator
    /// folders on the console's SD cards (see [`crate::os::card_slots`]).
    pub fn new(app_dir: &Path) -> Self {
        let card_slots = crate::os::card_slots();
        let sd = card_slots[0].clone();
        Self {
            cache: app_dir.join("cache"),
            tmp: app_dir.join("tmp"),
            queue: app_dir.join("queue.json"),
            emu: sd.join("Emu"),
            settings: app_dir.join("settings.json"),
            onion_scraper: sd.join(".tmp_update/config/scraper.json"),
            arcade_names: crate::os::paths().arcade_names,
            seven_zip: sd.join(".tmp_update/bin/7z"),
            states: sd.join("Saves/CurrentProfile/states"),
            app_dir: app_dir.to_path_buf(),
            credentials: app_dir.join(crate::finder::model::credentials::FILE),
            known_hosts: crate::finder::model::credentials::known_hosts(app_dir),
            card_slots,
        }
    }

    /// The card slots with a card in them, the boot card first.
    pub fn cards(&self) -> Vec<PathBuf> {
        crate::paths::mounted_cards(&self.card_slots)
    }

    /// The ROM folder of `system` on each card in the console, whether it
    /// exists or not.
    pub fn rom_dirs(&self, system: &RomFolder) -> Vec<PathBuf> {
        let dir = crate::os::rom_folder(system);
        self.cards()
            .into_iter()
            .map(|c| c.join("Roms").join(dir))
            .collect()
    }

    /// The ROM folder of `system` that downloads go to: the one on `card`,
    /// or on the boot card.
    pub fn install_dir(&self, system: &RomFolder, card: Option<&Path>) -> PathBuf {
        let card = card.unwrap_or(self.card_slots[0].as_path());
        card.join("Roms").join(crate::os::rom_folder(system))
    }

    /// The ROM folder that holds the game `stem` of `system` (a file, or a
    /// disc game's `.m3u` or `.cue`), or the boot card's folder when no card
    /// has it.
    pub fn game_dir(&self, system: &RomFolder, stem: &str) -> PathBuf {
        self.rom_dirs(system)
            .into_iter()
            .find(|d| {
                crate::finder::model::roms::find_game_file(d, stem).is_some()
                    || crate::finder::model::roms::find_disc_game(d, stem).is_ok()
            })
            .unwrap_or_else(|| self.install_dir(system, None))
    }

    /// Cached libretro thumbnail folder listings.
    pub fn thumbs_cache(&self) -> PathBuf {
        self.cache.join("thumbs")
    }

    /// File extensions the emulator lists: `extlist` in Onion's
    /// `config.json`, or the extensions of the RG35XXSP's table.
    pub fn emulator_extensions(&self, system_id: &str) -> Option<Vec<String>> {
        if let Some(ext) = crate::os::extensions(system_id) {
            return Some(ext);
        }
        let config = match RomFolder::by_id(system_id) {
            Some(system) => emulator_config(&self.emu, system)?,
            None => read_config(&self.emu.join(system_id))?,
        };
        let list: Vec<String> = config
            .get("extlist")?
            .as_str()?
            .split('|')
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        (!list.is_empty()).then_some(list)
    }
}

/// The `config.json` of the emulator folder in `emu` (`Emu/`) that holds
/// `system`: `Emu/<id>/` or the stock firmware's name for it, else the
/// folder whose `rompath` is `Roms/<id>` ([`emulator_of`]).
pub fn emulator_config(emu: &Path, system: &RomFolder) -> Option<serde_json::Value> {
    crate::finder::model::systems::emulator_ids(system)
        .find_map(|id| read_config(&emu.join(id)))
        .or_else(|| emulator_of(&emu.parent()?.join("Roms").join(system.id)).map(|(_, c)| c))
}

/// The emulator folder whose `rompath` is `roms_dir` (`<card>/Roms/<X>`),
/// with its `config.json`: the first of `<card>/Emu/`, then of
/// `<card>/RApp/`, in name order, as MainUI lists them. Its name can differ
/// from the ROM folder's: the stock Miyoo firmware's `Emu/WSC` has
/// `Roms/WS`, and `RApp/fbahack` has `Roms/FBAHACK`.
///
/// The folders of each card are read once; [`forget_emulators`] reads them
/// again.
pub fn emulator_of(roms_dir: &Path) -> Option<(PathBuf, serde_json::Value)> {
    let card = roms_dir.parent()?.parent()?;
    let dir = {
        let mut cards = OWNERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let owners = cards
            .entry(card.to_owned())
            .or_insert_with(|| rompath_owners(card));
        owners.get(&dir_key(roms_dir))?.clone()
    };
    let config = read_config(&dir)?;
    Some((dir, config))
}

/// Makes [`emulator_of`] read the emulator folders again.
pub fn forget_emulators() {
    OWNERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// Per card, the emulator folder of each `rompath` ([`dir_key`]).
static OWNERS: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<PathBuf, std::collections::HashMap<String, PathBuf>>,
    >,
> = std::sync::LazyLock::new(Default::default);

/// The emulator folders of `card` by the [`dir_key`] of their `rompath`,
/// the first one for each.
fn rompath_owners(card: &Path) -> std::collections::HashMap<String, PathBuf> {
    let mut owners = std::collections::HashMap::new();
    for parent in ["Emu", "RApp"] {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(card.join(parent))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(config) = read_config(&dir) else {
                continue;
            };
            if let Some(rompath) = config.get("rompath").and_then(|v| v.as_str()) {
                owners
                    .entry(dir_key(&dir.join(rompath.trim())))
                    .or_insert(dir);
            }
        }
    }
    owners
}

/// `path` resolved and in lower case, without a trailing separator: the
/// SD card is vfat, where `Roms/MAME2003Plus` and `Roms/MAME2003PLUS` are
/// one folder.
fn dir_key(path: &Path) -> String {
    lexical(path).to_string_lossy().to_lowercase()
}

/// `path` with `.` and `..` resolved without asking the filesystem.
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The `config.json` of the emulator folder `dir`.
pub fn read_config(dir: &Path) -> Option<serde_json::Value> {
    let data = std::fs::read(dir.join("config.json")).ok()?;
    serde_json::from_slice(&data).ok()
}
