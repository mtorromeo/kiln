//! What Kiln knows about a system that ScreenScraper does not: its name as
//! Kiln shows it, its folders on thumbnails.libretro.com, whether its games
//! are disc images and the icon of its card. Also the systems that
//! ScreenScraper lacks, with ids from [`super::KILN_FIRST`] on.

use super::catalog_entry::{CatalogEntry, e};

pub const ONS: u32 = 100_001;
pub const PORTS: u32 = 100_002;
pub const CHAILOVE: u32 = 100_003;
pub const MICROW8: u32 = 100_004;
pub const PUZZLESCRIPT: u32 = 100_005;
pub const VMU: u32 = 100_006;
pub const TI83: u32 = 100_007;

/// The systems that ScreenScraper does not have.
#[rustfmt::skip]
pub static KILN_SYSTEMS: &[CatalogEntry] = &[
    e(ONS, 0, "Machine Virtuelle", "", "ONScripter", &["ons"], &["ONScripter"], &["ons", "nt", "nt2", "nt3", "dat"]),
    e(PORTS, 0, "", "", "Ports", &["ports"], &["Ports"], &["sh", "port"]),
    e(CHAILOVE, 0, "Machine Virtuelle", "", "ChaiLove", &["chailove"], &["ChaiLove"], &["chai", "chailove"]),
    e(MICROW8, 0, "Machine Virtuelle", "", "MicroW8", &["microw8"], &["MicroW8"], &["uw8", "wasm"]),
    e(PUZZLESCRIPT, 0, "Machine Virtuelle", "", "PuzzleScript", &["puzzlescript"], &["PuzzleScript"], &["pz"]),
    e(VMU, 0, "Console Portable", "SEGA", "Visual Memory Unit", &["vmu"], &["Sega VMU", "Visual Memory Unit"], &["vms", "dci", "bin"]),
    e(TI83, 0, "Ordinateur", "Texas Instruments", "TI-83", &["ti83"], &["TI-83"], &["8xp", "8xk", "8xg"]),
];

/// Kiln's attributes of one system.
#[derive(Debug)]
pub struct Attrs {
    pub id: u32,
    /// The name shown in Kiln, in place of ScreenScraper's.
    pub name: Option<&'static str>,
    /// Folders on thumbnails.libretro.com with the system's artwork, in the
    /// order to search them.
    pub thumbs: &'static [&'static str],
    /// The games are disc images: a `.cue` with its tracks, or the
    /// `.<Game>/` and `<Game>.m3u` layout of a multi-disc game.
    pub discs: bool,
    /// The icon of the system's card (`ui/app.slint`), 0 for the one of its
    /// family or kind.
    pub icon: i32,
}

const fn a(id: u32, name: &'static str, thumbs: &'static [&'static str], icon: i32) -> Attrs {
    Attrs {
        id,
        name: Some(name),
        thumbs,
        discs: false,
        icon,
    }
}

const fn disc(id: u32, name: &'static str, thumbs: &'static [&'static str], icon: i32) -> Attrs {
    Attrs {
        discs: true,
        ..a(id, name, thumbs, icon)
    }
}

/// The attributes of the systems that Kiln shows today. A system missing
/// here has ScreenScraper's name and the icon of its family or kind.
pub static ATTRS: &[Attrs] = &[
    a(
        1,
        "Sega - Mega Drive / Genesis",
        &["Sega - Mega Drive - Genesis"],
        13,
    ),
    a(
        2,
        "Sega - Master System",
        &["Sega - Master System - Mark III"],
        14,
    ),
    a(
        3,
        "Nintendo - NES / Famicom",
        &["Nintendo - Nintendo Entertainment System"],
        10,
    ),
    a(
        4,
        "Nintendo - SNES / Super Famicom",
        &["Nintendo - Super Nintendo Entertainment System"],
        11,
    ),
    a(6, "Capcom - CPS1", &["FBNeo - Arcade Games", "MAME"], 19),
    a(7, "Capcom - CPS2", &["FBNeo - Arcade Games", "MAME"], 19),
    a(8, "Capcom - CPS3", &["FBNeo - Arcade Games", "MAME"], 19),
    a(9, "Nintendo - Game Boy", &["Nintendo - Game Boy"], 24),
    a(
        10,
        "Nintendo - Game Boy Color",
        &["Nintendo - Game Boy Color"],
        24,
    ),
    a(
        11,
        "Nintendo - Virtual Boy",
        &["Nintendo - Virtual Boy"],
        23,
    ),
    a(
        12,
        "Nintendo - Game Boy Advance",
        &["Nintendo - Game Boy Advance"],
        25,
    ),
    a(14, "Nintendo - 64", &["Nintendo - Nintendo 64"], 12),
    a(15, "Nintendo - DS", &["Nintendo - Nintendo DS"], 26),
    a(19, "Sega - 32X", &["Sega - 32X"], 13),
    disc(
        20,
        "Sega - Mega CD / Sega CD",
        &["Sega - Mega-CD - Sega CD"],
        13,
    ),
    a(21, "Sega - Game Gear", &["Sega - Game Gear"], 27),
    disc(22, "Sega - Saturn", &["Sega - Saturn"], 15),
    disc(23, "Sega - Dreamcast", &["Sega - Dreamcast"], 16),
    a(26, "Atari - 2600", &["Atari - 2600"], 20),
    a(28, "Atari - Lynx", &["Atari - Lynx"], 27),
    a(
        31,
        "NEC - PC Engine / TurboGrafx-16",
        &["NEC - PC Engine - TurboGrafx 16"],
        18,
    ),
    a(40, "Atari - 5200", &["Atari - 5200"], 21),
    a(41, "Atari - 7800", &["Atari - 7800"], 20),
    a(42, "Atari - ST", &["Atari - ST"], 29),
    a(43, "Atari - 800", &["Atari - 8-bit"], 29),
    a(
        45,
        "Bandai - WonderSwan (Color)",
        &["Bandai - WonderSwan Color", "Bandai - WonderSwan"],
        27,
    ),
    a(48, "Coleco - ColecoVision", &["Coleco - ColecoVision"], 21),
    a(52, "Nintendo - Game & Watch", &[], 27),
    a(53, "Arcade - Atomiswave", &["Atomiswave"], 19),
    a(56, "Sega - NAOMI", &["Sega - Naomi", "Sega - Naomi 2"], 19),
    disc(57, "Sony - PlayStation", &["Sony - PlayStation"], 17),
    disc(
        61,
        "Sony - PlayStation Portable",
        &["Sony - PlayStation Portable"],
        28,
    ),
    a(64, "Commodore - Amiga", &["Commodore - Amiga"], 29),
    a(65, "Amstrad - CPC", &["Amstrad - CPC"], 29),
    a(66, "Commodore - 64", &["Commodore - 64"], 29),
    disc(70, "SNK - Neo Geo CD", &["SNK - Neo Geo CD"], 19),
    a(73, "Commodore - VIC-20", &["Commodore - VIC-20"], 29),
    a(75, "Arcade", &["FBNeo - Arcade Games", "MAME"], 19),
    a(
        76,
        "Sinclair - ZX Spectrum",
        &["Sinclair - ZX Spectrum"],
        29,
    ),
    a(80, "Fairchild - Channel F", &["Fairchild - Channel F"], 20),
    a(
        82,
        "SNK - Neo Geo Pocket (Color)",
        &["SNK - Neo Geo Pocket Color", "SNK - Neo Geo Pocket"],
        27,
    ),
    a(90, "Welback - Mega Duck", &[], 24),
    a(102, "GCE - Vectrex", &["GCE - Vectrex"], 22),
    a(
        104,
        "Magnavox - Odyssey 2 / Videopac",
        &["Magnavox - Odyssey2", "Philips - Videopac+"],
        20,
    ),
    a(
        105,
        "NEC - PC Engine SuperGrafx",
        &["NEC - PC Engine SuperGrafx"],
        18,
    ),
    a(
        106,
        "Nintendo - Famicom Disk System",
        &["Nintendo - Family Computer Disk System"],
        10,
    ),
    a(
        107,
        "Nintendo - Satellaview",
        &["Nintendo - Satellaview"],
        11,
    ),
    a(
        108,
        "Bandai - Sufami Turbo",
        &["Nintendo - Sufami Turbo"],
        11,
    ),
    a(109, "Sega - SG-1000", &["Sega - SG-1000"], 14),
    a(
        113,
        "Microsoft - MSX / MSX2",
        &["Microsoft - MSX", "Microsoft - MSX2"],
        29,
    ),
    disc(
        114,
        "NEC - PC Engine CD",
        &["NEC - PC Engine CD - TurboGrafx-CD"],
        18,
    ),
    a(
        115,
        "Mattel - Intellivision",
        &["Mattel - Intellivision"],
        21,
    ),
    a(123, "ScummVM", &[], 33),
    a(
        127,
        "Nintendo - Super Game Boy",
        &["Nintendo - Game Boy", "Nintendo - Game Boy Color"],
        11,
    ),
    a(135, "Microsoft - DOS", &["DOS"], 30),
    a(142, "SNK - Neo Geo", &["FBNeo - Arcade Games", "MAME"], 19),
    a(176, "Arcade - IGS", &["MAME", "FBNeo - Arcade Games"], 19),
    a(207, "Watara - Supervision", &["Watara - Supervision"], 24),
    a(
        211,
        "Nintendo - Pokemon Mini",
        &["Nintendo - Pokemon Mini"],
        24,
    ),
    a(214, "OpenBOR", &[], 19),
    a(222, "TIC-80", &[], 32),
    a(231, "EasyRPG", &[], 33),
    // A cart is its own image.
    a(234, "PICO-8", &[], 32),
    a(302, "J2ME (Java)", &[], 31),
    a(ONS, "ONScripter", &[], 33),
    a(PORTS, "Ports", &[], 0),
];
