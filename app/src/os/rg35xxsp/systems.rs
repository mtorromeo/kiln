//! The systems of the RG35XXSP's stock frontend and the commands that start
//! their games.
//!
//! The firmware has no file that lists its systems: `dmenu.bin` has two
//! tables compiled in, one for its own emulators and one for RetroArch.
//! [`SYSTEMS`] is the RetroArch table at 0x56260 of the `dmenu.bin` with
//! build ID edd86d4d6036c8982503b05c909eb2a37474f38a: the folder under
//! `Roms/`, the extensions and the default core of each of its 54 entries,
//! in the same order. The folder is the key: `crate::systems::folders`
//! gives its systems. [`command`] makes the same choice as
//! `set_retro_emulib` (0x23000) in that binary.

/// A system of the stock frontend's RetroArch table.
#[derive(Debug, PartialEq, Eq)]
pub struct System {
    /// The folder under `Roms/`, on either SD card. Kiln's
    /// `crate::systems::folders` gives its systems.
    pub dir: &'static str,
    /// Lowercase extensions of the games.
    pub extensions: &'static [&'static str],
    /// The default core, or `None` for the systems that have their own
    /// command.
    pub core: Option<&'static str>,
    /// The table's arcade flag (offset 0x28): the folder holds BIOS zips,
    /// which the list hides.
    pub arcade: bool,
}

const fn s(
    dir: &'static str,
    extensions: &'static [&'static str],
    core: Option<&'static str>,
    arcade: bool,
) -> System {
    System {
        dir,
        extensions,
        core,
        arcade,
    }
}

const DISC_DC: &[&str] = &["chd", "cdi", "gdi", "cue", "iso", "bin", "zip", "m3u"];

pub static SYSTEMS: &[System] = &[
    s("PSP", &["iso", "cso", "prx", "pbp", "chd"], None, false),
    s(
        "PS",
        &[
            "bin", "img", "chd", "pbp", "mdf", "m3u", "cbn", "iso", "toc",
        ],
        Some("pcsx_rearmed_libretro.so"),
        false,
    ),
    s("NDS", &["nds", "zip"], None, false),
    s(
        "N64",
        &["n64", "v64", "z64", "bin", "zip", "rom"],
        Some("parallel_n64_libretro.so"),
        false,
    ),
    s("OPENBOR", &["pak"], None, false),
    s("DREAMCAST", DISC_DC, Some("flycast_libretro.so"), false),
    s(
        "A800",
        &["zip", "atr", "rom"],
        Some("atari800_libretro.so"),
        false,
    ),
    s(
        "A2600",
        &["zip", "a26", "bin"],
        Some("stella2014_libretro.so"),
        false,
    ),
    s("A5200", &["zip", "a52"], Some("a5200_libretro.so"), false),
    s(
        "A7800",
        &["zip", "a78", "bin"],
        Some("prosystem_libretro.so"),
        false,
    ),
    s(
        "AMIGA",
        &[
            "zip", "adf", "uae", "ipf", "dms", "adz", "lha", "m3u", "hdf", "hdz", "iso", "cue",
            "chd",
        ],
        Some("puae_libretro.so"),
        false,
    ),
    s(
        "ATARIST",
        &["zip", "st", "msa", "stx", "dim", "ipf", "m3u"],
        Some("hatari_libretro.so"),
        false,
    ),
    s("ATOMISWAVE", DISC_DC, Some("flycast_libretro.so"), true),
    s(
        "C64",
        &[
            "zip", "d64", "d71", "d80", "d81", "d82", "g64", "g41", "x64", "t64", "tap", "prg",
            "p00", "crt", "bin", "d6z", "d7z", "d8z", "g6z", "g4z", "x6z", "cmd", "m3u", "vsf",
            "nib", "nbz",
        ],
        Some("vice_x64_libretro.so"),
        false,
    ),
    s("CPS1", &["zip"], Some("fbalpha_libretro.so"), true),
    s("CPS2", &["zip"], Some("fbalpha_libretro.so"), true),
    s("CPS3", &["zip"], Some("fbalpha_libretro.so"), true),
    s(
        "DOS",
        &["dosz", "com", "bat", "exe", "zip"],
        Some("dosbox_pure_libretro.so"),
        false,
    ),
    s(
        "EASYRPG",
        &["ldb", "sh"],
        Some("easyrpg_libretro.so"),
        false,
    ),
    s(
        "FBNEO",
        &["zip", "7z", "cue", "ccd"],
        Some("fbneo_libretro.so"),
        true,
    ),
    s("FC", &["zip", "nes"], Some("fceumm_libretro.so"), false),
    s("FDS", &["zip", "fds"], Some("nestopia_libretro.so"), false),
    s("GB", &["zip", "gb"], Some("gambatte_libretro.so"), false),
    s("GBA", &["gba", "zip"], Some("mgba_libretro.so"), false),
    s("GBC", &["gbc", "zip"], Some("gambatte_libretro.so"), false),
    s(
        "GG",
        &["zip", "gg"],
        Some("genesis_plus_gx_libretro.so"),
        false,
    ),
    s("GW", &["mgw"], Some("gw_libretro.so"), false),
    s(
        "HBMAME",
        &["zip"],
        Some("nebularm_legacy_libretro.so"),
        true,
    ),
    s("LYNX", &["zip", "lnx"], Some("handy_libretro.so"), false),
    s("JAVA", &["jar"], None, false),
    s(
        "MAME",
        &["zip", "chd"],
        Some("mame2003_plus_libretro.so"),
        true,
    ),
    s(
        "MD",
        &["zip", "md", "smd", "gen", "bin"],
        Some("genesis_plus_gx_libretro.so"),
        false,
    ),
    s(
        "MDCD",
        &["zip", "cue", "iso", "chd", "m3u", "sg"],
        Some("genesis_plus_gx_libretro.so"),
        false,
    ),
    s(
        "MSX",
        &[
            "zip", "rom", "ri", "mx1", "mx2", "col", "dsk", "cas", "sg", "sc", "m3u",
        ],
        Some("bluemsx_libretro.so"),
        false,
    ),
    s("NAOMI", DISC_DC, Some("flycast_libretro.so"), true),
    s(
        "NEOGEO",
        &["zip"],
        Some("fbalpha2012_neogeo_libretro.so"),
        true,
    ),
    s(
        "NEOCD",
        &["zip", "cue", "chd", "iso"],
        Some("neocd_libretro.so"),
        false,
    ),
    s(
        "NGP",
        &["zip", "ngp", "ngc"],
        Some("mednafen_ngp_libretro.so"),
        false,
    ),
    s(
        "ONS",
        &["zip", "dat", "txt", "nt", "nt2", "nt3", "ons"],
        Some("onscripter_libretro.so"),
        false,
    ),
    s(
        "PCE",
        &["zip", "pce", "chd", "img", "cue", "ccd", "iso", "bin"],
        Some("mednafen_pce_fast_libretro.so"),
        false,
    ),
    s(
        "PCECD",
        &["cue", "ccd", "chd", "toc", "m3u"],
        Some("mednafen_pce_fast_libretro.so"),
        false,
    ),
    s("PGM2", &["zip"], Some("mame2022xtreme_libretro.so"), true),
    s("PICO", &["p8", "png"], Some("fake08_libretro.so"), false),
    s("POKE", &["min", "zip"], Some("pokemini_libretro.so"), false),
    s(
        "SATURN",
        &["bin", "cue", "iso", "mds", "ccd", "chd", "rar"],
        Some("yabasanshiro_HLE"),
        false,
    ),
    s(
        "SCUMMVM",
        &["zip", "scummvm"],
        Some("scummvm_libretro.so"),
        false,
    ),
    s(
        "SEGA32X",
        &["zip", "bin", "32x", "md", "smd"],
        Some("picodrive_libretro.so"),
        false,
    ),
    s(
        "SFC",
        &["zip", "smc", "sfc"],
        Some("snes9x_libretro.so"),
        false,
    ),
    s(
        "SMS",
        &["zip", "sms"],
        Some("genesis_plus_gx_libretro.so"),
        false,
    ),
    s("VARCADE", &["zip"], Some("fbneo_libretro.so"), true),
    s("VB", &["zip", "vb"], Some("mednafen_vb_libretro.so"), false),
    s(
        "VIC20",
        &[
            "zip", "a0", "20", "b0", "d6", "d7", "d8", "g4", "g6", "gz", "x6", "t64", "tap", "prg",
            "p00", "crt", "bin", "cmd", "m3u", "vsf", "nib", "nbz",
        ],
        Some("vice_xvic_libretro.so"),
        false,
    ),
    s(
        "WS",
        &["ws", "wsc", "zip"],
        Some("mednafen_wswan_libretro.so"),
        false,
    ),
    s("PORTS", &["sh"], None, false),
];

/// The system of the folder `Roms/<dir>`, compared without case.
pub fn by_dir(dir: &str) -> Option<&'static System> {
    SYSTEMS.iter().find(|s| s.dir.eq_ignore_ascii_case(dir))
}

pub const RETROARCH_DIR: &str = "/mnt/vendor/deep/retro";
pub const RA_LAUNCH: &str = "/mnt/mod/ctrl/RA_launch.sh";
/// RetroArch's main configuration. `RA_launch.sh` copies it from
/// [`RETROARCH_FIRMWARE_CFG`] when it is missing.
const RETROARCH_CFG: &str = "/.config/retroarch/retroarch.cfg";
const RETROARCH_FIRMWARE_CFG: &str = "/mnt/vendor/deep/retro/retroarch.cfg";
/// The `key=value` settings that `RA_launch.sh` reads, `ra.cfg` among them.
pub const LAUNCH_SETTINGS: &str = "/mnt/mod/ctrl/configs/system.cfg";
pub const OPENBOR_SCRIPT: &str = "/mnt/vendor/deep/openBOR/scripts/openbor.sh";

/// The files [`command`] looks for, read once per game start.
#[derive(Debug, Clone, Copy)]
pub struct Installed {
    /// `/mnt/mod/ctrl/RA_launch.sh`, which sets bezels, shaders, hotkeys
    /// and the arcade core before it starts RetroArch.
    pub ra_launch: bool,
    /// `/mnt/vendor/deep/openBOR/scripts/openbor.sh`, which writes a
    /// game's first configuration.
    pub openbor_script: bool,
}

impl Installed {
    pub fn read() -> Self {
        let exists = |p: &str| std::path::Path::new(p).exists();
        Self {
            ra_launch: exists(RA_LAUNCH),
            openbor_script: exists(OPENBOR_SCRIPT),
        }
    }
}

/// `s` as one shell word.
pub(super) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The shell script that `dmenu_ln` runs from `/tmp/.next` to start `rom`
/// (an absolute path) with `core`. The choice follows `set_retro_emulib`:
/// a system without a core has its own program, a few core names are
/// standalone emulators, and every other core goes to RetroArch.
pub fn command(system: &System, core: Option<&str>, rom: &str, installed: Installed) -> String {
    let rom = quote(rom);
    match (system.dir, core) {
        ("PSP", None) => format!("cd /mnt/vendor/deep/ppsspp\n./PPSSPPSDL {rom}"),
        // dmenu.bin runs `setNDS.sh savedir` itself before it exits, and
        // writes only the `run` line; Kiln writes both.
        ("NDS", None) => format!(
            "cd /mnt/vendor/deep/drastic\n/mnt/vendor/ctrl/setNDS.sh savedir {rom}\n\
             /mnt/vendor/ctrl/setNDS.sh run {rom}"
        ),
        ("OPENBOR", None) => {
            let setup = if installed.openbor_script {
                format!("{OPENBOR_SCRIPT} {rom}\n")
            } else {
                String::new()
            };
            format!("{setup}cd /mnt/vendor/deep/openBOR\n./OpenBOR.dge {rom}")
        }
        ("JAVA", None) => format!("/mnt/vendor/deep/emuJava/launch.sh {rom}"),
        ("PORTS", None) => format!("cd {RETROARCH_DIR}\n{RA_LAUNCH} ports {rom}"),
        ("DREAMCAST" | "ATOMISWAVE" | "NAOMI", Some("flycast-sa")) => {
            format!("cd /emuelec/flycast\n/mnt/vendor/ctrl/setFlycast.sh {rom}")
        }
        ("SATURN", Some(c @ ("yabasanshiro_BIOS" | "yabasanshiro_HLE"))) => {
            let mode = c.trim_start_matches("yabasanshiro_");
            format!("cd /emuelec/saturn\n/mnt/vendor/ctrl/setSaturn.sh {mode} {rom}")
        }
        (_, Some(core)) if installed.ra_launch => {
            format!("cd {RETROARCH_DIR}\n{RA_LAUNCH} {} {rom}", quote(core))
        }
        (_, Some(core)) => format!(
            "cd {RETROARCH_DIR}\n./retroarch -c {RETROARCH_CFG} -L {} {rom}",
            quote(&format!("{RETROARCH_DIR}/cores/{core}"))
        ),
        // A system without a core and without its own program: none in the
        // table, but RetroArch's menu is better than nothing.
        (_, None) => format!("cd {RETROARCH_DIR}\n./retroarch {rom}"),
    }
}

/// The configuration file that RetroArch reads for the game at `rom` when
/// [`command`] starts it. `settings` is the text of [`LAUNCH_SETTINGS`],
/// and `exists` tells whether a file exists.
///
/// `RA_launch.sh` gives RetroArch `retroarch_<system>.cfg`, `<system>`
/// being the fifth field of the ROM's path (`GBA` for
/// `/mnt/mmc/Roms/GBA/x.gba`), and makes it from `retroarch.cfg` at the
/// system's first game. It gives `retroarch.cfg` itself when `ra.cfg=1`
/// is set, or for the `OEM_GAME` folder. Without `RA_launch.sh`,
/// [`command`] passes `retroarch.cfg`.
pub fn retroarch_config(
    rom: &std::path::Path,
    installed: Installed,
    settings: &str,
    exists: impl Fn(&std::path::Path) -> bool,
) -> std::path::PathBuf {
    let main = std::path::Path::new(RETROARCH_CFG);
    if !installed.ra_launch {
        return main.to_path_buf();
    }
    let rom = rom.to_string_lossy();
    let system = rom.split('/').nth(4).unwrap_or_default();
    // `grep -q 'ra.cfg=1'`, as the script reads it.
    if !settings.contains("ra.cfg=1") && system != "OEM_GAME" {
        let own = main.with_file_name(format!("retroarch_{system}.cfg"));
        if exists(&own) {
            return own;
        }
    }
    if exists(main) {
        main.to_path_buf()
    } else {
        std::path::PathBuf::from(RETROARCH_FIRMWARE_CFG)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Installed = Installed {
        ra_launch: true,
        openbor_script: true,
    };

    fn cmd(id: &str, rom: &str) -> String {
        let system = by_dir(id).expect("system");
        command(system, system.core, rom, ALL)
    }

    #[test]
    fn retroarch_reads_the_configuration_of_the_system() {
        use std::path::{Path, PathBuf};
        let files = [
            "/.config/retroarch/retroarch.cfg",
            "/.config/retroarch/retroarch_GBA.cfg",
            "/.config/retroarch/retroarch_OEM_GAME.cfg",
        ];
        let exists = |p: &Path| files.iter().any(|f| Path::new(f) == p);
        let config = |rom: &str, settings: &str, installed: Installed| {
            retroarch_config(Path::new(rom), installed, settings, exists)
        };
        let own = PathBuf::from("/.config/retroarch/retroarch_GBA.cfg");
        let main = PathBuf::from("/.config/retroarch/retroarch.cfg");
        assert_eq!(config("/mnt/mmc/Roms/GBA/Game.gba", "ra.cfg=0\n", ALL), own);
        assert_eq!(config("/mnt/sdcard/Roms/GBA/RPG/Game.gba", "", ALL), own);
        assert_eq!(
            config("/mnt/mmc/Roms/GBA/Game.gba", "ra.cfg=1\n", ALL),
            main
        );
        assert_eq!(config("/mnt/mmc/Roms/OEM_GAME/Game.gba", "", ALL), main);
        // RA_launch.sh makes the system's file at its first game, from
        // retroarch.cfg.
        assert_eq!(config("/mnt/mmc/Roms/GB/Game.gb", "", ALL), main);
        let none = Installed {
            ra_launch: false,
            openbor_script: false,
        };
        assert_eq!(config("/mnt/mmc/Roms/GBA/Game.gba", "", none), main);
        let bare = retroarch_config(Path::new("/mnt/mmc/Roms/GB/Game.gb"), ALL, "", |_| false);
        assert_eq!(bare, Path::new("/mnt/vendor/deep/retro/retroarch.cfg"));
    }

    #[test]
    fn table_has_the_54_entries_once() {
        assert_eq!(SYSTEMS.len(), 54);
        for (i, a) in SYSTEMS.iter().enumerate() {
            assert!(SYSTEMS[i + 1..].iter().all(|b| a.dir != b.dir));
            assert!(!a.extensions.is_empty(), "{}", a.dir);
            assert!(a.extensions.iter().all(|e| *e == e.to_lowercase()));
        }
    }

    #[test]
    fn every_folder_has_a_system() {
        for s in SYSTEMS {
            assert!(
                crate::systems::folders::RomFolder::by_id(s.dir).is_some(),
                "{} has no system",
                s.dir
            );
        }
    }

    #[test]
    fn retroarch_through_ra_launch() {
        assert_eq!(
            cmd("GBA", "/mnt/mmc/Roms/GBA/Pokémon 'Ruby'.gba"),
            "cd /mnt/vendor/deep/retro\n/mnt/mod/ctrl/RA_launch.sh 'mgba_libretro.so' \
             '/mnt/mmc/Roms/GBA/Pokémon '\\''Ruby'\\''.gba'"
        );
    }

    #[test]
    fn retroarch_without_ra_launch() {
        let gb = by_dir("GB").expect("GB");
        let none = Installed {
            ra_launch: false,
            openbor_script: false,
        };
        assert_eq!(
            command(gb, gb.core, "/mnt/sdcard/Roms/GB/T.gb", none),
            "cd /mnt/vendor/deep/retro\n./retroarch -c /.config/retroarch/retroarch.cfg \
             -L '/mnt/vendor/deep/retro/cores/gambatte_libretro.so' '/mnt/sdcard/Roms/GB/T.gb'"
        );
    }

    #[test]
    fn own_programs() {
        assert_eq!(
            cmd("PSP", "/mnt/mmc/Roms/PSP/G.iso"),
            "cd /mnt/vendor/deep/ppsspp\n./PPSSPPSDL '/mnt/mmc/Roms/PSP/G.iso'"
        );
        assert_eq!(
            cmd("NDS", "/r/G.nds"),
            "cd /mnt/vendor/deep/drastic\n/mnt/vendor/ctrl/setNDS.sh savedir '/r/G.nds'\n\
             /mnt/vendor/ctrl/setNDS.sh run '/r/G.nds'"
        );
        assert_eq!(
            cmd("OPENBOR", "/r/G.pak"),
            "/mnt/vendor/deep/openBOR/scripts/openbor.sh '/r/G.pak'\n\
             cd /mnt/vendor/deep/openBOR\n./OpenBOR.dge '/r/G.pak'"
        );
        assert_eq!(
            cmd("JAVA", "/r/G.jar"),
            "/mnt/vendor/deep/emuJava/launch.sh '/r/G.jar'"
        );
        assert_eq!(
            cmd("PORTS", "/r/G.sh"),
            "cd /mnt/vendor/deep/retro\n/mnt/mod/ctrl/RA_launch.sh ports '/r/G.sh'"
        );
    }

    #[test]
    fn standalone_cores() {
        assert_eq!(
            cmd("SATURN", "/r/G.cue"),
            "cd /emuelec/saturn\n/mnt/vendor/ctrl/setSaturn.sh HLE '/r/G.cue'"
        );
        let dc = by_dir("DREAMCAST").expect("DC");
        assert_eq!(
            command(dc, Some("flycast-sa"), "/r/G.chd", ALL),
            "cd /emuelec/flycast\n/mnt/vendor/ctrl/setFlycast.sh '/r/G.chd'"
        );
        // Outside its systems the name is passed on to RetroArch, as
        // set_retro_emulib does.
        let gb = by_dir("GB").expect("GB");
        assert!(
            command(gb, Some("flycast-sa"), "/r/G.gb", ALL).contains("RA_launch.sh 'flycast-sa'")
        );
    }
}
