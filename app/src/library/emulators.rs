//! The emulators installed on the console, the systems each one runs, and
//! the emulator that starts the games of each ROM folder.
//!
//! An emulator does not own a folder. Onion's `Emu/*/launch.sh` and
//! `RApp/*/launch.sh` start the ROM they get as their first argument, and
//! Kiln builds the RG35XXSP's command for any ROM, so any folder can use
//! any emulator. A folder's emulator is the one its `.kiln.toml` names,
//! else the best one for its main system ([`default_for`]).
//!
//! The systems of an emulator come from its name first: the folder names
//! of [`crate::systems::folders`] for `Emu/<X>`, the libretro core of its
//! `launch.sh` ([`crate::systems::cores`]) for the others. The `rompath`
//! of its `config.json` counts only when the name tells nothing.

use std::fs;
use std::path::{Path, PathBuf};

use crate::library::games::{self, Emulator, Root};
use crate::paths::Paths;
use crate::systems::folders::{NOT_SYSTEMS, RomFolder};
use crate::systems::{self, SystemId};

/// Where an emulator comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The RG35XXSP's own table, or Onion's and the stock firmware's
    /// `Emu/<X>`.
    Main,
    /// `RApp/<X>`: Onion's other cores, the stock firmware's RetroArch
    /// cores.
    #[cfg(feature = "miyoo")]
    RApp,
}

/// An emulator that Kiln can start a game with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulatorDef {
    /// `Emu/<X>` or `RApp/<X>` on the Miyoo, the folder of the table's row
    /// on the RG35XXSP.
    pub id: String,
    pub label: String,
    pub kind: Kind,
    /// The launch script; on the RG35XXSP the `Emu/<dir>/launch` form of
    /// [`Emulator::launch`].
    pub launch: PathBuf,
    /// The `rompath` of its `config.json`, joined to its folder.
    pub rompath: Option<PathBuf>,
    /// The `imgpath` of its `config.json`, joined to its folder.
    pub imgpath: Option<PathBuf>,
    pub extlist: Vec<String>,
    pub shortname: bool,
    pub hidebios: bool,
    /// The systems it runs, the main one first.
    pub systems: Vec<SystemId>,
}

impl EmulatorDef {
    /// The name of the folder under `Roms/` that its `rompath` names.
    pub fn rom_folder(&self) -> Option<String> {
        games::rom_folder_of(self.rompath.as_deref()?).map(|(name, _)| name)
    }
}

/// The libretro core that `launch.sh` starts with `-L …/<core>_libretro.so`.
/// A variable in place of the core, as in Onion's `Emu/GBA` (`-L
/// .retroarch/cores/${default_core}_libretro.so`), gives the value of the
/// script's first line that sets it.
#[cfg(feature = "miyoo")]
pub fn core_of_script(script: &str) -> Option<&str> {
    let end = script.find("_libretro.so")?;
    let start = script[..end]
        .rfind(['/', ' ', '"', '\''])
        .map_or(0, |i| i + 1);
    let core = &script[start..end];
    let core = match core.strip_prefix('$') {
        Some(var) => {
            let var = var
                .strip_prefix('{')
                .and_then(|v| v.strip_suffix('}'))
                .unwrap_or(var);
            script.lines().find_map(|line| {
                let value = line.trim().strip_prefix(var)?.strip_prefix('=')?;
                Some(value.trim().trim_matches(['"', '\'']))
            })?
        }
        None => core,
    };
    Some(core).filter(|c| !c.is_empty() && !c.contains(['$', ' ']))
}

/// The systems of the libretro core `core`.
pub fn core_systems(core: &str) -> &'static [SystemId] {
    let cores = systems::cores::CORES;
    cores
        .binary_search_by(|(c, _)| (*c).cmp(core))
        .map_or(&[], |i| cores[i].1)
}

/// The systems of the emulator folder `Emu/<name>` or `RApp/<name>` by its
/// name: a ROM folder's name of [`crate::systems::folders`], an Onion
/// emulator's other name, or a core's name.
#[cfg(feature = "miyoo")]
pub fn systems_by_name(name: &str) -> Vec<SystemId> {
    if let Some(folder) = crate::finder::model::systems::for_emulator(name) {
        return folder.systems().to_vec();
    }
    core_systems(&name.to_ascii_lowercase()).to_vec()
}

/// The systems of the file or folder `path` on a card, which has
/// `Roms/<folder>` in it: those of its innermost folder that has any
/// ([`crate::systems::folders::resolve`]), with the `systems` of each
/// folder's `.kiln.toml`.
pub fn systems_of_path(path: &Path) -> Vec<SystemId> {
    let Some((name, rest)) = games::rom_folder_of(path) else {
        return Vec::new();
    };
    let mut parts = vec![name];
    let rest: Vec<String> = rest
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // A file's own name is no folder.
    let dirs = if path.is_dir() {
        rest.len()
    } else {
        rest.len().saturating_sub(1)
    };
    parts.extend(rest.into_iter().take(dirs));
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    crate::systems::folders::resolve(&refs, |depth| {
        let rel = format!("Roms/{}", refs[..depth].join("/"));
        crate::finder::model::sources::folder(&rel).systems.clone()
    })
    .map(|(s, _)| s)
    .unwrap_or_default()
}

/// The ScreenScraper systems of `systems` in the order to ask them for the
/// file named `name`: first those whose extensions have the file's, then
/// the others, each group in the folder's order. The extensions only order
/// the systems, because ScreenScraper's lists are loose: its NES lists
/// `fds`.
pub fn lookup_order(systems: &[SystemId], name: &str) -> Vec<SystemId> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    let ss: Vec<SystemId> = systems
        .iter()
        .copied()
        .filter(|&s| crate::systems::on_screenscraper(s))
        .collect();
    let has = |s: SystemId| {
        ext.as_deref()
            .is_some_and(|e| crate::systems::extensions(s).contains(&e))
    };
    let (mut first, rest): (Vec<_>, Vec<_>) = ss.into_iter().partition(|&s| has(s));
    first.extend(rest);
    first
}

/// Whether a libretro core lists `id` among its systems: then a core that
/// runs its parent does not run it for sure. Sufami Turbo has a core of
/// its own (snes9x lists it, Beetle Supafaust does not); Super Game Boy has
/// none, and a Game Boy core runs its games.
fn listed_by_a_core(id: SystemId) -> bool {
    static LISTED: std::sync::LazyLock<std::collections::HashSet<SystemId>> =
        std::sync::LazyLock::new(|| {
            systems::cores::CORES
                .iter()
                .flat_map(|(_, ids)| ids.iter().copied())
                .collect()
        });
    LISTED.contains(&id)
}

/// How well `emu` runs a folder whose main system is `main`, lower is
/// better: its main system, one of its systems, then a child of one of its
/// systems that no core lists apart, or a parent of one. `None` when it
/// runs nothing of the family.
fn rank(emu: &EmulatorDef, main: SystemId) -> Option<(u8, Kind)> {
    Some((fit(&emu.systems, main)?, emu.kind))
}

/// The fit of [`rank`] for an emulator with the systems `runs`.
fn fit(runs: &[SystemId], main: SystemId) -> Option<u8> {
    let family = |s: SystemId| {
        (systems::is_ancestor_or_self(s, main) && !listed_by_a_core(main))
            || systems::is_ancestor_or_self(main, s)
    };
    if runs.first() == Some(&main) {
        Some(0)
    } else if runs.contains(&main) {
        Some(1)
    } else if runs.iter().any(|&s| family(s)) {
        Some(2)
    } else {
        None
    }
}

/// Whether an emulator with the systems `runs` runs one of `systems`, as
/// [`default_for`] counts it.
#[cfg(feature = "miyoo")]
pub fn runs_any(runs: &[SystemId], systems: &[SystemId]) -> bool {
    systems.iter().any(|&main| fit(runs, main).is_some())
}

/// The emulator that starts the games of a folder with the systems
/// `systems`: the one that best runs the first system it fits, an `Emu/`
/// before an `RApp/`, then by id.
pub fn default_for<'a>(emus: &'a [EmulatorDef], systems: &[SystemId]) -> Option<&'a EmulatorDef> {
    systems.iter().find_map(|&main| {
        emus.iter()
            .filter_map(|e| Some((rank(e, main)?, e)))
            .min_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.id.cmp(&y.id)))
            .map(|(_, e)| e)
    })
}

/// The emulators that run one of `systems`, best first, then the others.
pub fn ordered_for<'a>(emus: &'a [EmulatorDef], systems: &[SystemId]) -> Vec<&'a EmulatorDef> {
    let key = |e: &EmulatorDef| {
        let best = systems
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| Some((i, rank(e, s)?)))
            .min();
        (best.is_none(), best, e.label.to_lowercase())
    };
    let mut all: Vec<_> = emus.iter().collect();
    all.sort_by_cached_key(|e| key(e));
    all
}

/// The ROM folders of the cards, each as a Games entry with the emulator
/// that starts its games, and its number of entries, sorted by name.
///
/// The folders are those under `Roms/` on each card that have a system,
/// and the ROM folders of the `Emu/` emulators even when the card lacks
/// them, so an installed emulator always shows. A folder with no emulator
/// still shows, with ScreenScraper's extensions of its systems. A folder
/// with no system shows only when an `Emu/` emulator whose systems Kiln
/// does not know names it in its `rompath`.
pub fn folders(paths: &Paths, emus: &[EmulatorDef]) -> Vec<(Emulator, usize)> {
    #[cfg(feature = "miyoo")]
    let cards = vec![paths.sdcard.clone()];
    #[cfg(feature = "rg35xxsp")]
    let cards = paths.cards();
    folders_on(&cards, paths.frontend, emus)
}

/// [`folders`] on `cards`. `frontend` is [`Paths::frontend`]: Kiln is the
/// RG35XXSP's frontend, whose commands take a ROM's plain path.
pub fn folders_on(
    cards: &[PathBuf],
    frontend: bool,
    emus: &[EmulatorDef],
) -> Vec<(Emulator, usize)> {
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: String| {
        let skip =
            name.starts_with('.') || NOT_SYSTEMS.iter().any(|n| n.eq_ignore_ascii_case(&name));
        if !skip && !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    };
    for card in cards {
        for e in fs::read_dir(card.join("Roms"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                add(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    for emu in emus.iter().filter(|e| e.kind == Kind::Main) {
        if let Some(name) = emu.rom_folder() {
            add(name);
        }
    }
    let mut found: Vec<(Emulator, usize)> = names
        .into_iter()
        .filter_map(|name| {
            let folder = RomFolder::get(&name);
            let emu = for_folder(emus, folder);
            if folder.systems().is_empty() && emu.is_none() {
                return None;
            }
            let entry = entry(folder, emu, cards, frontend);
            if entry.roots.is_empty() {
                return None;
            }
            // Counting needs no full names, and the names file is large.
            let n = games::list(&entry, Path::new(""), None).len();
            Some((entry, n))
        })
        .collect();
    found.sort_by_cached_key(|(e, _)| e.label.to_lowercase());
    found
}

/// The emulator that starts the games of `folder`: the one its settings
/// name, else [`default_for`] its systems. A folder with no system gets the
/// `Emu/` emulator whose systems Kiln does not know and whose `rompath`
/// names the folder, else nothing would start its games. The systems of
/// the folder's settings replace its own.
pub fn for_folder<'a>(emus: &'a [EmulatorDef], folder: &RomFolder) -> Option<&'a EmulatorDef> {
    let settings = crate::finder::model::sources::rom_folder(folder);
    folder.set_systems(settings.systems.as_deref().unwrap_or_default());
    let chosen = settings
        .emulator
        .as_deref()
        .and_then(|id| emus.iter().find(|e| e.id == id));
    let systems = folder.systems();
    let unknown = || {
        emus.iter().find(|e| {
            e.kind == Kind::Main
                && e.systems.is_empty()
                && e.rom_folder()
                    .is_some_and(|f| f.eq_ignore_ascii_case(folder.id))
        })
    };
    chosen
        .or_else(|| default_for(emus, &systems))
        .or_else(|| systems.is_empty().then(unknown).flatten())
}

/// The emulators of [`crate::os::emulator_defs`], read once; [`forget`]
/// reads them again.
pub fn all() -> std::sync::Arc<Vec<EmulatorDef>> {
    let mut cache = ALL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache
        .get_or_insert_with(|| std::sync::Arc::new(crate::os::emulator_defs(&crate::os::paths())))
        .clone()
}

/// Makes [`all`] and [`crate::finder::model::paths::emulator_of`] read the
/// emulator folders again.
pub fn forget() {
    *ALL.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    crate::finder::model::paths::forget_emulators();
}

static ALL: std::sync::Mutex<Option<std::sync::Arc<Vec<EmulatorDef>>>> =
    std::sync::Mutex::new(None);

/// The Games entry of `folder` with `emu`.
fn entry(
    folder: &RomFolder,
    emu: Option<&EmulatorDef>,
    cards: &[PathBuf],
    frontend: bool,
) -> Emulator {
    let own = emu.filter(|e| {
        e.rom_folder()
            .is_some_and(|name| name.eq_ignore_ascii_case(folder.id))
    });
    let mut roots = Vec::new();
    for (i, card) in cards.iter().enumerate() {
        let dir = card.join("Roms").join(folder.id);
        // The boot card's folder is kept for an emulator's own folder,
        // which MainUI lists even when it is missing.
        if !dir.is_dir() && !(i == 0 && own.is_some()) {
            continue;
        }
        // The images are where MainUI looks for them: the `imgpath` of
        // the emulator folder that holds the ROM folder, whichever
        // emulator starts its games.
        let imgpath = crate::finder::install::thumbs::image_dir(&dir);
        let rompath = match (emu, own) {
            // MainUI's form, `Emu/<X>/../../Roms/<dir>`, which runtime.sh
            // looks for.
            (_, Some(e)) if i == 0 && !frontend => e.rompath.clone().unwrap_or(dir),
            (Some(e), _) if i == 0 && !frontend => match e.launch.parent() {
                Some(emu_dir) => emu_dir.join("../../Roms").join(folder.id),
                None => dir,
            },
            _ => dir,
        };
        let root = Root { rompath, imgpath };
        roots.push(root);
    }
    let extlist = match emu {
        Some(e) => e.extlist.clone(),
        None => {
            let mut ext: Vec<String> = folder
                .systems()
                .iter()
                .flat_map(|&s| systems::extensions(s))
                .map(|e| (*e).to_owned())
                .chain(["zip".to_owned(), "7z".to_owned()])
                .collect();
            ext.sort();
            ext.dedup();
            ext
        }
    };
    Emulator {
        id: folder.id.to_owned(),
        label: match (folder.main(), emu) {
            (None, Some(e)) => e.label.clone(),
            _ => folder.name().to_owned(),
        },
        emulator: emu.map(|e| e.id.clone()).unwrap_or_default(),
        launch: emu.map(|e| e.launch.clone()).unwrap_or_default(),
        roots,
        extlist,
        shortname: emu.is_some_and(|e| e.shortname),
        hidebios: emu.is_some_and(|e| e.hidebios),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "miyoo")]
    fn def(id: &str, kind: Kind, systems: &[SystemId]) -> EmulatorDef {
        EmulatorDef {
            id: id.to_owned(),
            label: id.to_owned(),
            kind,
            launch: PathBuf::from(format!("/sd/{id}/launch.sh")),
            rompath: None,
            imgpath: None,
            extlist: vec![],
            shortname: false,
            hidebios: false,
            systems: systems.to_vec(),
        }
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn reads_the_core_of_a_script() {
        let script = "HOME=/x $progdir/../../RetroArch/retroarch -v -L \
                      $progdir/../../RetroArch/.retroarch/cores/tgbdual_libretro.so \"$1\"";
        assert_eq!(core_of_script(script), Some("tgbdual"));
        assert_eq!(core_of_script("./drastic \"$1\""), None);
        let gba = "default_core=gpsp\n./retroarch -v -L .retroarch/cores/${default_core}_libretro.so \"$1\"";
        assert_eq!(core_of_script(gba), Some("gpsp"));
        assert_eq!(core_of_script("-L cores/$core_libretro.so"), None);
        assert_eq!(core_systems("gambatte"), [9, 10]);
        assert_eq!(core_systems("fbalpha2012_neogeo"), [142]);
        assert!(core_systems("nothing").is_empty());
        assert_eq!(systems_by_name("PSX"), [57]);
        assert_eq!(systems_by_name("drastic"), [15]);
        assert_eq!(systems_by_name("mednafen_supergrafx"), [105, 31, 114]);
    }

    #[test]
    fn asks_the_systems_with_the_file_extension_first() {
        assert_eq!(lookup_order(&[1, 2], "Sonic.sms"), [2, 1]);
        assert_eq!(lookup_order(&[1, 2], "Sonic.md"), [1, 2]);
        // ScreenScraper lists sms for the Game Gear too.
        assert_eq!(lookup_order(&[21, 2], "Sonic.sms"), [21, 2]);
        assert_eq!(lookup_order(&[21, 2], "Sonic.zip"), [21, 2]);
        assert_eq!(lookup_order(&[100_001, 9], "a.gb"), [9]);
        let none: &[SystemId] = &[];
        assert_eq!(lookup_order(&[100_002], "a.sh"), none);
    }

    #[test]
    fn systems_of_a_rom_path() {
        let p = Path::new("/sd/Emu/MD/../../Roms/MD/MDCD/Sonic CD.chd");
        assert_eq!(systems_of_path(p), [20]);
        assert_eq!(systems_of_path(Path::new("/sd/Roms/MD/Hacks/x.md")), [1]);
        assert_eq!(systems_of_path(Path::new("/sd/Roms/GG/x.gg")), [21]);
        assert!(systems_of_path(Path::new("/sd/Videos/x.mp4")).is_empty());
    }

    #[test]
    fn rompath_folder() {
        let p = Path::new("/sd/Emu/PORTS/../../Roms/PORTS/Shortcuts");
        assert_eq!(
            games::rom_folder_of(p),
            Some(("PORTS".to_owned(), PathBuf::from("Shortcuts")))
        );
        assert_eq!(games::rom_folder_of(Path::new("/sd/Videos")), None);
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn picks_the_default_emulator() {
        let emus = [
            // Gambatte, the core of Onion's Emu/GB, also runs GBC games.
            def("Emu/GB", Kind::Main, &[9, 10]),
            def("Emu/GBC", Kind::Main, &[10]),
            def("RApp/TGB_Dual", Kind::RApp, &[9, 10]),
            def("Emu/ARCADE", Kind::Main, &[75]),
            def("Emu/CPS1", Kind::Main, &[6]),
            def("RApp/FBNEO", Kind::RApp, &[75]),
        ];
        let id = |s: &[SystemId]| default_for(&emus, s).map(|e| e.id.as_str());
        assert_eq!(id(&[9]), Some("Emu/GB"));
        assert_eq!(id(&[10]), Some("Emu/GBC"));
        assert_eq!(id(&[75]), Some("Emu/ARCADE"));
        assert_eq!(id(&[7]), None, "a core of its own lists CPS2");
        assert_eq!(id(&[176]), Some("Emu/ARCADE"), "a parent runs IGS");
        let snes = [def("Emu/SFC", Kind::Main, &[4])];
        assert!(
            default_for(&snes, &[108]).is_none(),
            "Sufami Turbo needs snes9x"
        );
        assert_eq!(id(&[127]), Some("Emu/GB"), "Super Game Boy is a child of 9");
        assert_eq!(id(&[29]), None);
        assert_eq!(id(&[29, 10]), Some("Emu/GBC"), "the next system");
        let order: Vec<_> = ordered_for(&emus, &[10])
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(&order[..3], ["Emu/GBC", "Emu/GB", "RApp/TGB_Dual"]);
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn packages_that_run_a_folder() {
        // The PSX package's name gives PlayStation, the system of Roms/PS.
        let psx = systems_by_name("PSX");
        assert!(runs_any(&psx, &systems_by_name("PS")));
        assert!(!runs_any(&psx, &[9]));
        assert!(runs_any(&[9, 10], &[29, 10]));
    }
}
