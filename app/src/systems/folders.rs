//! The systems of a ROM folder.
//!
//! A folder is known by its name, compared without case: the folders of
//! Onion's packages (`Emu/` and `RApp/`), of the stock Miyoo firmware and
//! of the RG35XXSP, and the folders that sit inside another on the stock
//! Mini Plus (`GB/GBC`, `GG/SMS`, `MD/MDCD`, `MD/MD32X`, `PCE/PCECD`,
//! `ARCADE/IGS`). A folder's own `.kiln.toml` can name other systems.
//!
//! The first system of a folder is its main one: the folder's name, icon,
//! images and shipped facts come from it.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use super::SystemId;
use super::kiln::{CHAILOVE, MICROW8, ONS, PORTS, PUZZLESCRIPT, TI83, VMU};

/// A ROM folder that Kiln knows by name.
#[derive(Debug)]
pub struct FolderDef {
    /// The folder's name, compared without case.
    pub name: &'static str,
    /// Its systems, the main one first.
    pub systems: &'static [SystemId],
    /// The name of its card when the main system's name does not tell it
    /// from another folder of the same system.
    pub label: Option<&'static str>,
    /// Shown in the folder's header.
    /// A msgid: shown translated with `i18n::lookup`.
    pub note: Option<&'static str>,
}

const fn f(name: &'static str, systems: &'static [SystemId]) -> FolderDef {
    FolderDef {
        name,
        systems,
        label: None,
        note: None,
    }
}

const fn labelled(
    name: &'static str,
    systems: &'static [SystemId],
    label: &'static str,
) -> FolderDef {
    FolderDef {
        label: Some(label),
        ..f(name, systems)
    }
}

const MAME_NOTE: &str = tr_noop!(
    "MAME romset: games also get their parent and BIOS zips, and their CHD when they have one"
);

/// The folder names that are not systems: nothing inherits through them.
pub const NOT_SYSTEMS: &[&str] = &["APPS", "GME", "Imgs", "BIOS"];

#[rustfmt::skip]
pub static FOLDERS: &[FolderDef] = &[
    // Onion's Emu packages, with the RG35XXSP's and the stock firmware's
    // names of the same folders.
    labelled("CPC", &[65], "Amstrad - CPC (TOSEC)"),
    FolderDef {
        note: Some(tr_noop!("FBNeo romset: games get the FBNeo core, clones and BIOS-based games their parent/BIOS zips")),
        ..labelled("ARCADE", &[75], "Arcade (FBNeo)")
    },
    labelled("FBNEO", &[75], "Arcade (FBNeo)"),
    FolderDef {
        note: Some(tr_noop!("FBNeo romset, vertical games only: clones and BIOS-based games get their parent/BIOS zips")),
        ..labelled("VARCADE", &[75], "Arcade - Vertical (FBNeo)")
    },
    FolderDef {
        note: Some(tr_noop!("HBMAME merged romset: a zip holds the original game, which NebulARM starts, and its HBMAME hacks, which it does not")),
        ..labelled("HBMAME", &[75], "Arcade - HBMAME (homebrew)")
    },
    labelled("MAME", &[75], "Arcade - MAME 2003-Plus"),
    labelled("MAME2003PLUS", &[75], "Arcade - MAME 2003-Plus"),
    FolderDef { note: Some(MAME_NOTE), ..labelled("PGM2", &[75], "Arcade - PGM2") },
    FolderDef { note: Some(MAME_NOTE), ..f("ATOMISWAVE", &[53]) },
    FolderDef { note: Some(MAME_NOTE), ..f("NAOMI", &[56]) },
    labelled("Shoot", &[75], "Arcade - Shoot'em up (FBNeo)"),
    labelled("FBAHACK", &[75], "Arcade - Hacks (FBNeo)"),
    labelled("ADVMAME", &[75], "Arcade (AdvanceMAME)"),
    labelled("FBA2012", &[75], "Arcade (FB Alpha 2012)"),
    labelled("MBA", &[75], "Arcade (M.B.A-mini)"),
    labelled("MAME2000", &[75], "Arcade (MAME 2000)"),
    f("IGS", &[176]),
    f("CPS1", &[6]),
    f("CPS2", &[7]),
    f("CPS3", &[8]),
    f("NEOGEO", &[142]),
    f("GNGEO", &[142]),
    f("DAPHNE", &[49]),
    f("ATARI", &[26]),
    f("A2600", &[26]),
    f("FIFTYTWOHUNDRED", &[40]),
    f("A5200", &[40]),
    // No plain A78 set exists: BIN (headerless) is the main set.
    f("SEVENTYEIGHTHUNDRED", &[41]),
    f("A7800", &[41]),
    f("A800", &[43]),
    f("EIGHTHUNDRED", &[43]),
    f("LYNX", &[28]),
    f("ATARIST", &[42]),
    f("JAGUAR", &[27]),
    f("SUFAMI", &[108]),
    f("WS", &[45]),
    f("WSC", &[45]),
    f("COLECO", &[48]),
    f("COMMODORE", &[66]),
    f("C64", &[66]),
    f("AMIGA", &[64, 130]),
    f("AMIGACD", &[130, 134]),
    f("VIC20", &[73]),
    f("FAIRCHILD", &[80]),
    f("VECTREX", &[102]),
    labelled("ODYSSEY", &[104], "Magnavox - Odyssey 2"),
    labelled("VIDEOPAC", &[104], "Philips - Videopac+"),
    f("INTELLIVISION", &[115]),
    f("MEGADUCK", &[90]),
    f("DOS", &[135]),
    f("MSX", &[113]),
    f("PCE", &[31]),
    f("PCECD", &[114]),
    f("SGFX", &[105]),
    f("PCFX", &[72]),
    f("NDS", &[15]),
    f("FDS", &[106]),
    f("GB", &[9]),
    f("GBC", &[10]),
    f("SGB", &[127]),
    f("GBA", &[12]),
    f("GW", &[52]),
    f("FC", &[3]),
    f("POKE", &[211]),
    f("SFC", &[4]),
    f("SATELLAVIEW", &[107]),
    f("VB", &[11]),
    f("N64", &[14]),
    FolderDef { note: Some(tr_noop!("Featured carts from the Lexaloffle BBS")), ..f("PICO", &[234]) },
    f("TIC", &[222]),
    f("PORTS", &[PORTS]),
    f("PRBOOM", &[290]),
    f("SCUMMVM", &[123]),
    f("EASYRPG", &[231]),
    f("OPENBOR", &[214]),
    f("ONS", &[ONS]),
    f("JAVA", &[302]),
    f("NEOCD", &[70]),
    f("NGP", &[82]),
    f("THIRTYTWOX", &[19]),
    f("SEGA32X", &[19]),
    f("MD32X", &[19]),
    f("SEGACD", &[20]),
    f("MDCD", &[20]),
    f("DREAMCAST", &[23]),
    f("SATURN", &[22]),
    f("GG", &[21]),
    f("GameGear", &[21]),
    f("MD", &[1]),
    f("MDHACKS", &[1]),
    f("MS", &[2]),
    f("SMS", &[2]),
    f("SEGASGONE", &[109]),
    labelled("ZXS", &[76], "Sinclair - ZX Spectrum (FBNeo)"),
    f("ZXEIGHTYONE", &[77]),
    f("PS", &[57]),
    f("PSX", &[57]),
    f("PSP", &[61]),
    f("SUPERVISION", &[207]),
    // Onion's RApp packages.
    f("PANASONIC", &[29]),
    f("ARDUBOY", &[263]),
    f("EBK", &[93]),
    f("XONE", &[220]),
    f("X68000", &[79]),
    f("PCEIGHTYEIGHT", &[221]),
    f("PCNINETYEIGHT", &[208]),
    f("PALM", &[219]),
    f("THOMSON", &[141]),
    f("UZEBOX", &[216]),
    f("LOWRESNX", &[244]),
    f("LUTRO", &[206]),
    f("CHAI", &[CHAILOVE]),
    f("MICROW8", &[MICROW8]),
    f("PUZZLE", &[PUZZLESCRIPT]),
    f("VMU", &[VMU]),
    f("TI83", &[TI83]),
];

/// The folder named `name`, compared without case.
pub fn by_name(name: &str) -> Option<&'static FolderDef> {
    FOLDERS.iter().find(|d| d.name.eq_ignore_ascii_case(name))
}

/// Where the systems of a folder come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The folder's `.kiln.toml`.
    Settings,
    /// Kiln's table of folders.
    Table,
    /// A name of the system on ScreenScraper.
    Alias,
    /// The folder that holds it.
    Parent,
}

/// The systems of the folder whose path under `Roms/` has `components`,
/// and where they come from. `own` gives the systems that a folder's
/// `.kiln.toml` names, by the number of components of its path. Each
/// folder, from the innermost out, gives its own systems, else those of
/// its name in [`FOLDERS`], else those of a ScreenScraper alias; a folder
/// with none of them takes the systems of the folder that holds it.
pub fn resolve(
    components: &[&str],
    own: impl Fn(usize) -> Option<Vec<SystemId>>,
) -> Option<(Vec<SystemId>, Origin)> {
    for depth in (1..=components.len()).rev() {
        let name = components[depth - 1];
        let inner = depth == components.len();
        let origin = |o| if inner { o } else { Origin::Parent };
        if let Some(systems) = own(depth).filter(|s| !s.is_empty()) {
            return Some((systems, origin(Origin::Settings)));
        }
        if NOT_SYSTEMS.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return None;
        }
        if let Some(def) = by_name(name) {
            return Some((def.systems.to_vec(), origin(Origin::Table)));
        }
        if let Some(id) = super::by_alias(name) {
            return Some((vec![id], origin(Origin::Alias)));
        }
    }
    None
}

/// A ROM folder: `Roms/<id>` on each SD card, and its systems.
///
/// There is one value per folder name, compared without case, made the
/// first time a name is asked for and kept for the whole run, so pages
/// and download jobs can hold a `&'static RomFolder`.
#[derive(Debug)]
pub struct RomFolder {
    /// The folder's name under `Roms/`, as first asked for.
    pub id: &'static str,
    def: Option<&'static FolderDef>,
    systems: RwLock<(Arc<[SystemId]>, Option<Origin>)>,
}

impl RomFolder {
    /// The folder `Roms/<name>`.
    pub fn get(name: &str) -> &'static RomFolder {
        static ALL: LazyLock<Mutex<HashMap<String, &'static RomFolder>>> =
            LazyLock::new(Mutex::default);
        let key = name.to_ascii_lowercase();
        let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
        all.entry(key).or_insert_with(|| {
            let (systems, origin) = match resolve(&[name], |_| None) {
                Some((s, o)) => (s.into(), Some(o)),
                None => (Arc::from([]), None),
            };
            Box::leak(Box::new(RomFolder {
                id: Box::leak(name.to_owned().into_boxed_str()),
                def: by_name(name),
                systems: RwLock::new((systems, origin)),
            }))
        })
    }

    /// The folder `Roms/<name>` when it has a system.
    pub fn by_id(name: &str) -> Option<&'static RomFolder> {
        let folder = Self::get(name);
        folder.main().is_some().then_some(folder)
    }

    /// The folder's systems, the main one first.
    pub fn systems(&self) -> Arc<[SystemId]> {
        self.systems
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    /// Gives the folder `systems`, read from its `.kiln.toml`, or the
    /// default ones when `systems` is empty.
    pub fn set_systems(&self, systems: &[SystemId]) {
        let value = if systems.is_empty() {
            match resolve(&[self.id], |_| None) {
                Some((s, o)) => (s.into(), Some(o)),
                None => (Arc::from([]), None),
            }
        } else {
            (Arc::from(systems), Some(Origin::Settings))
        };
        *self.systems.write().unwrap_or_else(|e| e.into_inner()) = value;
    }

    /// The main system.
    pub fn main(&self) -> Option<SystemId> {
        self.systems().first().copied()
    }

    /// The name of the folder's card: its label, else its main system's
    /// name, else the folder's own name.
    pub fn name(&self) -> &'static str {
        if let Some(label) = self.def.and_then(|d| d.label) {
            return label;
        }
        match self.main() {
            Some(id) => super::name(id),
            None => self.id,
        }
    }

    /// Shown in the folder's header. A msgid.
    pub fn note(&self) -> Option<&'static str> {
        self.def.and_then(|d| d.note)
    }

    /// The games are disc images.
    pub fn discs(&self) -> bool {
        self.main().is_some_and(super::discs)
    }

    /// The thumbnail folders of the first system that has any.
    pub fn thumbs(&self) -> &'static [&'static str] {
        self.systems()
            .iter()
            .map(|&id| super::thumbs(id))
            .find(|t| !t.is_empty())
            .unwrap_or(&[])
    }

    /// The systems that ScreenScraper has, in order.
    pub fn screenscraper_ids(&self) -> Vec<SystemId> {
        self.systems()
            .iter()
            .copied()
            .filter(|&id| super::on_screenscraper(id))
            .collect()
    }

    /// The folder's main system is `id` or one of its children.
    pub fn is_system(&self, id: SystemId) -> bool {
        self.main()
            .is_some_and(|m| super::is_ancestor_or_self(id, m))
    }
}

impl PartialEq for RomFolder {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for RomFolder {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_systems_known() {
        for (i, d) in FOLDERS.iter().enumerate() {
            assert!(
                FOLDERS[..i]
                    .iter()
                    .all(|o| !o.name.eq_ignore_ascii_case(d.name)),
                "{} twice",
                d.name
            );
            assert!(!d.systems.is_empty(), "{}", d.name);
            for &s in d.systems {
                assert!(super::super::entry(s).is_some(), "{}: {s}", d.name);
            }
            // A parent finds its children's games: listing both is a
            // wasted request.
            for &a in d.systems {
                for &b in d.systems {
                    assert!(
                        a == b || !super::super::is_ancestor_or_self(a, b),
                        "{}: {a} is an ancestor of {b}",
                        d.name
                    );
                }
            }
        }
    }

    /// Every ROM folder of the three consoles, with Onion's packages.
    #[test]
    fn device_folders_have_systems() {
        let onion = [
            "CPC",
            "ARCADE",
            "ATARI",
            "FIFTYTWOHUNDRED",
            "SEVENTYEIGHTHUNDRED",
            "LYNX",
            "SUFAMI",
            "WS",
            "CPS1",
            "CPS2",
            "CPS3",
            "COLECO",
            "AMIGA",
            "COMMODORE",
            "VIC20",
            "FAIRCHILD",
            "VECTREX",
            "ODYSSEY",
            "INTELLIVISION",
            "MEGADUCK",
            "DOS",
            "MSX",
            "SGFX",
            "PCECD",
            "PCE",
            "NDS",
            "FDS",
            "GBA",
            "GW",
            "GB",
            "GBC",
            "FC",
            "POKE",
            "SFC",
            "SATELLAVIEW",
            "SGB",
            "VB",
            "PICO",
            "VIDEOPAC",
            "PORTS",
            "SCUMMVM",
            "NEOGEO",
            "NEOCD",
            "NGP",
            "THIRTYTWOX",
            "SEGACD",
            "GG",
            "MD",
            "MS",
            "SEGASGONE",
            "ZXS",
            "PS",
            "TIC",
            "SUPERVISION",
            "PANASONIC",
            "ADVMAME",
            "FBA2012",
            "FBNEO",
            "MBA",
            "MAME2000",
            "DAPHNE",
            "ARDUBOY",
            "EIGHTHUNDRED",
            "JAGUAR",
            "ATARIST",
            "EBK",
            "XONE",
            "CHAI",
            "EASYRPG",
            "LOWRESNX",
            "LUTRO",
            "MICROW8",
            "OPENBOR",
            "PUZZLE",
            "PCEIGHTYEIGHT",
            "PCNINETYEIGHT",
            "PCFX",
            "PALM",
            "GNGEO",
            "MDHACKS",
            "VMU",
            "X68000",
            "ZXEIGHTYONE",
            "TI83",
            "THOMSON",
            "UZEBOX",
            "AMIGACD",
        ];
        let rg35xxsp = [
            "A2600",
            "A5200",
            "A7800",
            "A800",
            "AMIGA",
            "ATARIST",
            "ATOMISWAVE",
            "C64",
            "CPS1",
            "CPS2",
            "CPS3",
            "DOS",
            "DREAMCAST",
            "EASYRPG",
            "FBNEO",
            "FC",
            "FDS",
            "GB",
            "GBA",
            "GBC",
            "GG",
            "GW",
            "HBMAME",
            "JAVA",
            "LYNX",
            "MAME",
            "MD",
            "MDCD",
            "MSX",
            "N64",
            "NAOMI",
            "NDS",
            "NEOCD",
            "NEOGEO",
            "NGP",
            "ONS",
            "OPENBOR",
            "PCE",
            "PCECD",
            "PGM2",
            "PICO",
            "POKE",
            "PORTS",
            "PS",
            "PSP",
            "SATURN",
            "SCUMMVM",
            "SEGA32X",
            "SFC",
            "SMS",
            "VARCADE",
            "VB",
            "VIC20",
            "WS",
        ];
        let stock = [
            "ARCADE",
            "DOS",
            "EASYRPG",
            "FBAHACK",
            "FBNEO",
            "FC",
            "GB",
            "GBA",
            "GBC",
            "GG",
            "GameGear",
            "GW",
            "LYNX",
            "MAME2003PLUS",
            "MAME2003Plus",
            "MD",
            "MS",
            "MSX",
            "NDS",
            "NEOCD",
            "NEOGEO",
            "NGP",
            "OpenBOR",
            "PCE",
            "PICO",
            "POKE",
            "PRBOOM",
            "PS",
            "SCUMMVM",
            "SFC",
            "Shoot",
            "TIC",
            "WS",
            "WSC",
            "arduboy",
            "CPS1",
            "CPS2",
            "CPS3",
            // Inside another folder on the stock Mini Plus.
            "SMS",
            "MDCD",
            "MD32X",
            "IGS",
        ];
        for name in onion.iter().chain(&rg35xxsp).chain(&stock) {
            assert!(by_name(name).is_some(), "{name} has no systems");
        }
        #[cfg(feature = "rg35xxsp")]
        for s in crate::os::rg35xxsp::systems::SYSTEMS {
            assert!(rg35xxsp.contains(&s.dir), "{} is missing here", s.dir);
        }
    }

    #[test]
    fn folders_are_kept_once() {
        let a = RomFolder::get("PS");
        assert!(std::ptr::eq(a, RomFolder::get("ps")));
        assert_eq!(a.main(), Some(57));
        assert!(a.discs());
        assert_eq!(a.name(), "Sony - PlayStation");
        assert_eq!(
            RomFolder::get("VARCADE").name(),
            "Arcade - Vertical (FBNeo)"
        );
        assert!(RomFolder::by_id("Nothing at all").is_none());
    }

    #[test]
    fn nested_and_inherited() {
        let none = |_| None;
        assert_eq!(
            resolve(&["MD", "MDCD"], none),
            Some((vec![20], Origin::Table))
        );
        assert_eq!(
            resolve(&["GG", "SMS"], none),
            Some((vec![2], Origin::Table))
        );
        assert_eq!(
            resolve(&["MD", "Hacks"], none),
            Some((vec![1], Origin::Parent))
        );
        assert_eq!(
            resolve(&["NEOCD", "Puzzle Bobble (Japan)"], none),
            Some((vec![70], Origin::Parent))
        );
        assert_eq!(
            resolve(&["megadrive"], none),
            Some((vec![1], Origin::Alias))
        );
        assert_eq!(resolve(&["Nothing here"], none), None);
        assert_eq!(resolve(&["APPS", "clock"], none), None);
        let own = |d| (d == 1).then(|| vec![21, 2]);
        assert_eq!(resolve(&["GG"], own), Some((vec![21, 2], Origin::Settings)));
        assert_eq!(
            resolve(&["GG", "Hacks"], own),
            Some((vec![21, 2], Origin::Parent))
        );
    }
}
