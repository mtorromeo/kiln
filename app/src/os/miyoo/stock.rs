//! The stock Miyoo firmware on the Mini Flip and Mini Plus.
//!
//! The firmware's boot loop, `/customer/main`, runs MainUI and then
//! `/tmp/cmd_to_run.sh`, over and over. Kiln runs from MainUI's Apps, or in
//! MainUI's place: `App/Kiln/home/enable.sh` puts a wrapper at
//! `<CUSTOMER_DIR>/app/MainUI`, the SD card's copy of MainUI that the loop
//! runs before the one in flash.
//!
//! The firmware has none of Onion's files. Their paths point into a folder
//! that does not exist, so that Kiln never writes into `.tmp_update/`: the
//! loop runs `.tmp_update/updater` and deletes the folder when it has no
//! `runtime.sh`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use super::{BASE, CUSTOMER_MAIN, Caps, SystemSettings, WifiControl};
use crate::console::system::SystemPaths;
use crate::library::games::Rom;
use crate::library::retroarch::GameFiles;
use crate::paths::Paths;

/// The stock MainUI starts games and apps with this preload.
pub const PRELOAD: &str = "LD_PRELOAD=/customer/lib/libpadsp.so";

/// Where Kiln as an app leaves the command to run next. The loop deletes
/// `/tmp/cmd_to_run.sh` once the app exits, so Kiln's `launch.sh` runs
/// this file instead and then starts Kiln again.
pub const NEXT: &str = "/tmp/kiln_next.sh";

/// The Wi-Fi driver. The firmware has no other copy, so without the SD
/// card there is no Wi-Fi.
const WIFI_DRIVER: &str = "/mnt/SDCARD/8188fu.ko";
const WPA_SUPPLICANT: &str = "/customer/app/wpa_supplicant";
/// Powers the Wi-Fi chip on and off (`wifion`, `wifioff`), as MainUI does.
const AXP_TEST: &str = "/customer/app/axp_test";
const WPA_CONFIG: &str = "/appconfigs/wpa_supplicant.conf";
const DHCP_SCRIPT: &str = "/etc/init.d/udhcpc.script";
/// The libraries of the firmware's programs, as the boot loop sets them.
const LIBRARY_PATH: &str = "/lib:/config/lib:/customer/lib";
/// How long the chip and `insmod` may take to bring up wlan0.
const DRIVER_WAIT: Duration = Duration::from_secs(5);

/// The firmware's features that Kiln can run, each on when its files
/// exist.
pub fn caps(paths: &Paths) -> Caps {
    let wifi = Path::new(WIFI_DRIVER).is_file() && Path::new(WPA_SUPPLICANT).is_file();
    Caps {
        wifi: if wifi {
            WifiControl::Stock
        } else {
            WifiControl::None
        },
        home_toggle: customer_dir().is_some() && super::onion::home_scripts(&paths.app_dir),
        system_settings: SystemSettings::Stock,
        time_zone: true,
        save_sync: true,
        ..BASE
    }
}

/// Where the RetroArch core that starts `rom` keeps its Saves and
/// Savestates (see [`crate::library::retroarch`]). The emulator's
/// `launch.sh` names the core; the firmware has no other way to pick one.
/// The firmware's `retroarch.cfg` sorts neither by core nor by folder, so
/// every game's files share `RetroArch/.retroarch/saves` and `states`.
pub fn game_files(paths: &Paths, rom: &Rom) -> Option<GameFiles> {
    let launch = std::fs::read_to_string(&rom.launch).ok()?;
    if let Some(program) = sms_plus(rom, &launch) {
        let content = std::fs::canonicalize(&rom.rompath).ok()?;
        return Some(crate::library::native::sms_plus(program, &content));
    }
    if !launch.contains(".retroarch/cores") {
        return None;
    }
    let file = rom.rompath.file_name()?.to_string_lossy();
    let core = launch_core(&launch, &file)?;
    let install = super::retroarch(paths);
    let core = install.core(&format!("{core}_libretro"))?;
    let content = std::fs::canonicalize(&rom.rompath).ok()?;
    Some(install.game_files(core, &content))
}

/// The `sms.elf` that the stock `launch.sh` `script` of `rom` runs, the
/// Master System emulator: `HOME=$homedir $progdir/sms.elf "$1"`, with
/// `homedir` the game's folder.
fn sms_plus(rom: &Rom, script: &str) -> Option<std::path::PathBuf> {
    let runs = script.lines().any(|l| {
        let l = l.trim_start();
        !l.starts_with('#') && l.contains("HOME=$homedir") && l.contains("/sms.elf ")
    });
    let program = rom.launch.parent()?.join("sms.elf");
    (runs && program.is_file()).then_some(program)
}

/// The core, without `_libretro`, that the stock `launch.sh` `script` runs
/// for the game file `file`: the one its RetroArch line loads with `-L`.
/// The FC script loads `$EMU`, which picks one of two cores by a second
/// extension of the game: with `if [[ "${TMP1#*.}" == "pia" ]]`,
/// `Game.pia.nes` runs the first core the script sets and every other
/// game the second. The MD script sets `EMU` the same way but loads
/// PicoDrive by name.
fn launch_core<'a>(script: &'a str, file: &str) -> Option<&'a str> {
    let loaded = script
        .lines()
        .find_map(|l| l.split_once(" -L ").map(|(_, rest)| rest))?
        .split_whitespace()
        .next()?
        .trim_matches(['"', '\'']);
    let name = loaded.rsplit('/').next()?;
    let Some(var) = name.strip_prefix('$') else {
        return crate::library::emulators::core_of_script(name);
    };
    let var = var.trim_matches(['{', '}']);
    let set: Vec<&str> = script
        .lines()
        .filter_map(|l| l.trim().strip_prefix(var)?.strip_prefix('='))
        .map(|value| value.trim().trim_matches(['"', '\'']))
        .filter_map(|value| value.strip_suffix("_libretro.so"))
        .collect();
    let tag = script
        .lines()
        .find(|l| l.contains("#*.}"))
        .and_then(|l| l.split("== \"").nth(1))
        .and_then(|rest| rest.split('"').next());
    match (tag, set.as_slice()) {
        (_, [only]) => Some(only),
        (Some(tag), [first, second]) => {
            // `TMP1=${filename%.*}`, then `${TMP1#*.}`: what follows the
            // first dot of the name without its last extension, or all of
            // it.
            let base = file.rsplit_once('.').map_or(file, |(base, _)| base);
            let second_ext = base.split_once('.').map_or(base, |(_, rest)| rest);
            Some(if second_ext == tag { first } else { second })
        }
        _ => None,
    }
}

/// `CUSTOMER_DIR` of `/customer/main`: the SD card's copy of MainUI, such
/// as `/mnt/SDCARD/miyoo354` on the Mini Plus and `/mnt/SDCARD/miyoo285`
/// on the Flip.
pub fn customer_dir() -> Option<PathBuf> {
    std::fs::read_to_string(CUSTOMER_MAIN)
        .ok()
        .and_then(|s| parse_customer_dir(&s))
}

fn parse_customer_dir(main: &str) -> Option<PathBuf> {
    main.lines()
        .find_map(|l| l.trim().strip_prefix("CUSTOMER_DIR="))
        .map(|v| v.trim().trim_matches(['"', '\'']).trim_end_matches('/'))
        .filter(|v| v.starts_with('/'))
        .map(PathBuf::from)
}

pub fn paths() -> Paths {
    let sdcard = crate::os::sdcard();
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
        .unwrap_or_else(|| sdcard.join("App/Kiln"));
    // Onion's files. Nothing reads or writes them while the matching CAPS
    // entry is off, and the folder does not exist.
    let none = app_dir.join(".onion");
    // A console that ran Onion keeps /appconfigs/system.json as a link to
    // the SD card's file. Writing the target keeps the link.
    // The Flip's MainUI takes the SD card's file when it exists, and its
    // keymon reads only that one.
    let system = if KEYMON.sd_settings && sdcard.join("system.json").is_file() {
        sdcard.join("system.json")
    } else {
        std::fs::canonicalize("/appconfigs/system.json")
            .unwrap_or_else(|_| PathBuf::from("/appconfigs/system.json"))
    };
    let home_startup =
        customer_dir().map_or_else(|| none.join("kiln-home"), |d| d.join("app/kiln-home"));
    Paths {
        system: SystemPaths {
            file: system,
            device_copy: None,
            changed_flag: PathBuf::from("/tmp/settings_changed"),
        },
        fallback_font: PathBuf::from("/customer/app/wqy-microhei.ttc"),
        font: app_dir.join("fonts/NotoSans-UI.ttf"),
        onion_version: none.join("version.txt"),
        network_script: none.join("update_networking.sh"),
        config_dir: none.clone(),
        smb_conf: none.join("smb.conf"),
        vncserver: none.join("vncserver"),
        hotspot_flag: none.join(".hotspotState"),
        mute_flag: none.join(".muteVolume"),
        tz: none.join(".tz"),
        battery: none.join("percBat"),
        axp_test: PathBuf::from("/customer/app/axp_test"),
        charge_status: None,
        apps: sdcard.join("App"),
        emu: sdcard.join("Emu"),
        home: crate::app::home::from_env(),
        frontend: false,
        cmd_to_run: PathBuf::from(NEXT),
        quick_switch: None,
        next_cmd: PathBuf::from("/tmp/cmd_to_run.sh"),
        game_switcher_flag: none.join(".runGameSwitcher"),
        home_startup,
        resume_state: PathBuf::from("/tmp/kiln_state.json"),
        recent: sdcard.join("Roms/recentlist.json"),
        // Always present, so the recent list is always `recent`: the stock
        // MainUI has no way to hide it.
        show_recents_flag: app_dir.clone(),
        recent_hidden: sdcard.join("Roms/recentlist.json"),
        // The stock MainUI keeps its arcade names inside libgamename.so, not
        // in a file. Kiln's FBNeo list names the games.
        arcade_names: none.join("arcade-rom-names.txt"),
        favourites: sdcard.join("Roms/favourite.json"),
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

const TINYMIX: &str = "/customer/app/tinymix";
const PWM_DUTY: &str = "/sys/class/pwm/pwmchip0/pwm0/duty_cycle";
const MI_DISP: &str = "/proc/mi_modules/mi_disp/mi_disp0";
/// The stock audioserver stays out of the way while this file exists.
/// MainUI creates it when Audio fix is off.
const NO_AUDIOSERVER: &str = "/tmp/no_audioserver";

/// The value the stock MainUI and keymon give `tinymix set 6` for a
/// volume from 0 to 20. tinymix subtracts 100, so 40 to 103 are -60 to
/// 3 dB.
pub fn mixer_value(volume: i64) -> i64 {
    volume.clamp(0, 20) * 63 / 20 + 40
}

/// Sets the volume with tinymix, as the stock MainUI does.
pub fn set_volume(volume: i64) {
    run(TINYMIX, &["set", "6", &mixer_value(volume).to_string()]);
}

/// What the firmware's keymon reads, found in its binary. The Mini Plus's
/// keymon reads `/appconfigs/system.json` and has a fixed table of duty
/// cycles. The Flip's firmware is newer: its keymon reads the SD card's
/// `system.json`, and the duty cycles of `lcd_param.json` when the SD
/// card has one.
struct Keymon {
    sd_settings: bool,
    lcd_params: bool,
}

static KEYMON: LazyLock<Keymon> = LazyLock::new(|| {
    let file = customer_dir()
        .map(|d| d.join("app/keymon"))
        .filter(|f| f.is_file())
        .unwrap_or_else(|| PathBuf::from("/customer/app/keymon"));
    let data = std::fs::read(&file).unwrap_or_default();
    let has = |s: &[u8]| data.windows(s.len()).any(|w| w == s);
    let keymon = Keymon {
        sd_settings: has(b"/mnt/SDCARD/system.json"),
        lcd_params: has(b"lcd_param.json"),
    };
    tracing::info!(
        keymon = %file.display(),
        sd_settings = keymon.sd_settings,
        lcd_params = keymon.lcd_params
    );
    keymon
});

/// The Flip's keymon reads its duty cycles from here when the file
/// exists: `{"frequency": 800, "dutys": [...]}` with 11 values.
const LCD_PARAM: &str = "/mnt/SDCARD/lcd_param.json";

/// The duty cycles of brightness 0 to 10 that the stock keymon uses.
fn duty_table() -> [u32; 11] {
    const PLUS: [u32; 11] = [6, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
    const FLIP: [u32; 11] = [4, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
    if !KEYMON.lcd_params {
        return PLUS;
    }
    std::fs::read(LCD_PARAM)
        .ok()
        .and_then(|d| parse_dutys(&d))
        .unwrap_or(FLIP)
}

/// The `dutys` list of `lcd_param.json`, when it has 11 numbers.
fn parse_dutys(data: &[u8]) -> Option<[u32; 11]> {
    let v: serde_json::Value = serde_json::from_slice(data).ok()?;
    let list = v.get("dutys")?.as_array()?;
    let mut out = [0; 11];
    if list.len() != out.len() {
        return None;
    }
    for (o, d) in out.iter_mut().zip(list) {
        *o = u32::try_from(d.as_u64()?).ok()?;
    }
    Some(out)
}

/// The PWM duty cycle for a brightness level from 0 to 10.
pub fn brightness_duty(table: &[u32; 11], level: i64) -> u32 {
    table[level.clamp(0, 10) as usize]
}

/// The duty cycle of a brightness level with this firmware's table.
pub fn duty(level: i64) -> u32 {
    brightness_duty(&duty_table(), level)
}

pub fn set_brightness(level: i64) -> std::io::Result<()> {
    std::fs::write(PWM_DUTY, duty(level).to_string())
}

/// The `csc` command of mi_disp with the stock MainUI's scaling. MainUI
/// calls `MI_DISP_SetLcdParam` with luma `lumination + 35`, contrast
/// `(contrast + 15) * 2`, hue and saturation times 5. The values are
/// from 0 to 20, and one out of range takes the default, as on Onion.
pub fn csc_command(c: crate::console::hw::Colors) -> String {
    let clamp = |v: i64, def: i64| if (0..=20).contains(&v) { v } else { def };
    let luma = clamp(c.lumination, 7) + 35;
    let hue = clamp(c.hue, 10) * 5;
    let sat = clamp(c.saturation, 10) * 5;
    let contrast = (clamp(c.contrast, 10) + 15) * 2;
    format!("csc 0 3 {contrast} {hue} {luma} {sat} 0 0")
}

pub fn set_colors(c: crate::console::hw::Colors) -> std::io::Result<()> {
    std::fs::write(MI_DISP, csc_command(c))
}

/// Audio fix on lets the stock audioserver run, as MainUI does it.
pub fn set_audio_fix(on: bool) -> std::io::Result<()> {
    if on {
        match std::fs::remove_file(NO_AUDIOSERVER) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    } else {
        std::fs::File::create(NO_AUDIOSERVER).map(drop)
    }
}

/// Turns Wi-Fi on or off the way the stock MainUI does. Turning it on
/// starts only what is not running yet, so it also brings Wi-Fi up when
/// Kiln runs in MainUI's place and nothing started it at boot.
///
/// The PMIC powers the Wi-Fi chip, and MainUI turns it on with
/// `axp_test wifion` before it loads the driver. The boot loop loads the
/// driver at boot, but without the chip there is no wlan0.
pub fn set_wifi(on: bool) {
    if on {
        if !Path::new("/sys/class/net/wlan0").exists() {
            run(AXP_TEST, &["wifion"]);
            if !Path::new("/sys/module/8188fu").exists() {
                run("insmod", &[WIFI_DRIVER]);
            }
            let since = Instant::now();
            while !Path::new("/sys/class/net/wlan0").exists() && since.elapsed() < DRIVER_WAIT {
                std::thread::sleep(Duration::from_millis(100));
            }
            tracing::info!(
                up = Path::new("/sys/class/net/wlan0").exists(),
                "Wi-Fi chip on"
            );
        }
        run("ifconfig", &["wlan0", "up"]);
        if !running("wpa_supplicant") {
            run(
                WPA_SUPPLICANT,
                &["-B", "-D", "nl80211", "-iwlan0", "-c", WPA_CONFIG],
            );
        }
        if !running("udhcpc") {
            start_dhcp();
        }
    } else {
        run("killall", &["-15", "udhcpc"]);
        run("killall", &["-15", "wpa_supplicant"]);
        run("ifconfig", &["wlan0", "down"]);
        run(AXP_TEST, &["wifioff"]);
    }
}

/// Starts udhcpc on wlan0. It keeps running after Kiln exits, as the one
/// MainUI starts does. A shell puts it in the background and exits, so
/// udhcpc is not Kiln's child and does not stay a zombie when it exits.
fn start_dhcp() {
    run(
        "/bin/sh",
        &[
            "-c",
            &format!("udhcpc -i wlan0 -s {DHCP_SCRIPT} > /dev/null 2>&1 &"),
        ],
    );
}

/// A command with the environment of the firmware's programs, without the
/// audio preload of MainUI's apps.
fn firmware_command(program: &str) -> Command {
    let mut c = Command::new(program);
    c.env_remove("LD_PRELOAD")
        .env("LD_LIBRARY_PATH", LIBRARY_PATH)
        .stdin(Stdio::null());
    c
}

fn run(program: &str, args: &[&str]) {
    let r = firmware_command(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match r {
        Ok(s) if !s.success() => tracing::info!("{program} {args:?}: {s}"),
        Ok(_) => {}
        Err(e) => tracing::warn!("{program}: {e}"),
    }
}

fn running(name: &str) -> bool {
    Command::new("pidof")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FC `launch.sh` of a Miyoo Mini Plus with the stock firmware. Its
    /// MD script is the same with `pic`, PicoDrive and Genesis Plus GX, but
    /// loads PicoDrive by name.
    const FC: &str = "#!/bin/sh\n\
        echo $0 $*\n\
        progdir=`dirname \"$0\"`\n\
        filename=${1##*/}\n\
        TMP1=${filename%.*}\n\
        if [[ \"${TMP1#*.}\" == \"pia\" ]]\n\
        then\n EMU=\"nestopia_libretro.so\"\n\
        else\n EMU=\"fceumm_libretro.so\"\nfi\n\n\
        RA_DIR=/mnt/SDCARD/RetroArch\n\
        cd $RA_DIR/\n\
        HOME=$RA_DIR/ $RA_DIR/ra32.ss -v -L $RA_DIR/.retroarch/cores/$EMU \"$1\"";

    #[test]
    fn picks_the_core_of_the_launch_script() {
        assert_eq!(launch_core(FC, "Zelda.nes"), Some("fceumm"));
        assert_eq!(launch_core(FC, "Zelda.pia.nes"), Some("nestopia"));
        assert_eq!(launch_core(FC, "Super Mario Bros. 3.nes"), Some("fceumm"));
        assert_eq!(launch_core(FC, "pia.nes"), Some("nestopia"), "as the shell");
        let gba = "RA_DIR=/mnt/SDCARD/RetroArch\ncd $RA_DIR/\n\
            HOME=$RA_DIR/ $RA_DIR/retroarch -v -L $RA_DIR/.retroarch/cores/gpsp_libretro.so \"$1\"\n";
        assert_eq!(launch_core(gba, "Game.pia.gba"), Some("gpsp"));
        let md = FC
            .replace("pia", "pic")
            .replace("nestopia", "picodrive")
            .replace("fceumm", "genesis_plus_gx")
            .replace("cores/$EMU", "cores/picodrive_libretro.so");
        assert_eq!(launch_core(&md, "Sonic.md"), Some("picodrive"));
        assert_eq!(launch_core(&md, "Sonic.pic.md"), Some("picodrive"));
    }

    /// An SD card of the stock firmware with the GB and GBA emulators, their
    /// cores and `retroarch.cfg` from `testdata/saves/miyoo-stock/`. The
    /// cores' names come from `testdata/coreinfo`.
    fn card(name: &str) -> (PathBuf, Paths) {
        use std::fs;
        let root =
            std::env::temp_dir().join(format!("kiln-test-stock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |path: &str, data: &[u8]| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, data).expect("write");
        };
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/saves/miyoo-stock");
        for file in [
            "RetroArch/.retroarch/retroarch.cfg",
            "RetroArch/.retroarch/saves/Star Ocean - Blue Sphere.srm",
        ] {
            write(file, &fs::read(fixture.join(file)).expect("fixture"));
        }
        for (emu, core, name, ext) in [
            ("GB", "gambatte", "Gambatte", "gb|gbc"),
            ("GBA", "gpsp", "gpSP", "gba"),
        ] {
            write(
                &format!("Emu/{emu}/config.json"),
                format!(
                    "{{\"label\":\"{emu}\",\"launch\":\"launch.sh\",\
                     \"rompath\":\"../../Roms/{emu}\",\"extlist\":\"{ext}\"}}"
                )
                .as_bytes(),
            );
            write(
                &format!("Emu/{emu}/launch.sh"),
                format!(
                    "RA_DIR=/mnt/SDCARD/RetroArch\ncd $RA_DIR/\nHOME=$RA_DIR/ $RA_DIR/retroarch \
                     -v -L $RA_DIR/.retroarch/cores/{core}_libretro.so \"$1\"\n"
                )
                .as_bytes(),
            );
            let cores = "RetroArch/.retroarch";
            write(&format!("{cores}/cores/{core}_libretro.so"), b"\x7fELF");
            write(
                &format!("{cores}/core_info/{core}_libretro.info"),
                format!("corename = \"{name}\"\n").as_bytes(),
            );
        }
        let mut paths = paths();
        paths.sdcard = root.clone();
        paths.emu = root.join("Emu");
        paths.app_dir = root.clone();
        (root, paths)
    }

    /// `file` of `Roms/<emu>` as MainUI gives it to `Emu/<emu>`.
    fn rom(paths: &Paths, emu: &str, file: &str) -> Rom {
        let dir = paths.emu.join(emu);
        let rom = Rom {
            label: file.to_owned(),
            launch: dir.join("launch.sh"),
            rompath: dir.join("../../Roms").join(emu).join(file),
            imgpath: PathBuf::new(),
            script: None,
        };
        let real = paths.sdcard.join("Roms").join(emu).join(file);
        std::fs::create_dir_all(real.parent().expect("parent")).expect("mkdir");
        std::fs::write(real, b"").expect("rom");
        rom
    }

    #[test]
    fn every_core_keeps_its_saves_in_one_folder() {
        use crate::library::saves::Kind;
        use crate::library::sync::layout;
        let (root, paths) = card("saves");
        let star_ocean = rom(&paths, "GB", "Star Ocean - Blue Sphere.gbc");
        let files = layout::game_files(&paths, &star_ocean).expect("files");
        assert_eq!(files.core.library_name, "Gambatte");
        assert_eq!(
            files.saves.path(Kind::Srm),
            root.join("RetroArch/.retroarch/saves/Star Ocean - Blue Sphere.srm")
        );
        let data = files.saves.read(Kind::Srm).expect("read").expect("a Save");
        assert_eq!(data.len(), 32 * 1024);
        assert_eq!(
            files.files[0].remote,
            "Saves/gb/Star Ocean - Blue Sphere.srm"
        );
        assert_eq!(
            files.states.path("Star Ocean - Blue Sphere.state1"),
            root.join("RetroArch/.retroarch/states/Star Ocean - Blue Sphere.state1")
        );
        let gba = rom(&paths, "GBA", "Golden Sun.gba");
        let files = layout::game_files(&paths, &gba).expect("files");
        assert_eq!(files.core.library_name, "gpSP");
        assert_eq!(
            files.saves.path(Kind::Srm),
            root.join("RetroArch/.retroarch/saves/Golden Sun.srm")
        );
        // The Mini Plus's gpSP keeps its own file, with its option at
        // "gpSP" in config/gpSP/gpSP.opt.
        let ra = root.join("RetroArch/.retroarch");
        std::fs::write(
            ra.join("cores/gpsp_libretro.so"),
            b"\x7fELF\0gpSP\0gpsp_save_method\0gpSP|libretro\0",
        )
        .expect("so");
        std::fs::create_dir_all(ra.join("config/gpSP")).expect("mkdir");
        std::fs::write(
            ra.join("config/gpSP/gpSP.opt"),
            b"gpsp_save_method = \"gpSP\"\n",
        )
        .expect("opt");
        let files = layout::game_files(&paths, &gba).expect("files");
        let sav = ra.join("saves/Golden Sun.sav");
        assert_eq!(files.saves.path(Kind::Srm), sav);
        assert_eq!(files.files[0].remote, "Saves/gba/Golden Sun.srm");
        // A Save of gpSP through RetroArch on another console.
        let mut data = vec![0xFF; 0x20000];
        data[..0x73a0].fill(7);
        files.saves.write(Kind::Srm, &data).expect("write");
        assert_eq!(std::fs::metadata(&sav).expect("sav").len(), 0x8000);
        assert_eq!(
            files.saves.read(Kind::Srm).expect("read").as_deref(),
            Some(&data[..0x8000])
        );
        std::fs::remove_dir_all(&root).expect("clean up");
    }

    #[test]
    fn sms_elf_keeps_its_saves_beside_the_game() {
        use crate::library::saves::{GameSaves, Kind};
        use std::fs;
        let (root, paths) = card("sms");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/saves/miyoo-stock");
        let sav = "Roms/MS/.smsplus/sram/Phantasy Star.sav";
        for file in ["Emu/MS/launch.sh", sav] {
            fs::create_dir_all(root.join(file).parent().expect("parent")).expect("mkdir");
            fs::copy(fixture.join(file), root.join(file)).expect("fixture");
        }
        fs::write(root.join("Emu/MS/sms.elf"), b"\x7fELF").expect("sms.elf");
        let game = rom(&paths, "MS", "Phantasy Star.sms");
        let files = game_files(&paths, &game).expect("files");
        assert_eq!(files.core.library_name, "SMS Plus");
        assert_eq!(files.states, None);
        let saves = GameSaves::new(files);
        assert_eq!(saves.path(Kind::Srm), root.join(sav));
        let data = saves.read(Kind::Srm).expect("read").expect("a Save");
        assert_eq!(
            (data.len(), crc32fast::hash(&data)),
            (32 * 1024, 0x550b_9a3a)
        );
        assert!(data.starts_with(b"PHANTASY STAR"));
        fs::remove_file(root.join("Emu/MS/sms.elf")).expect("rm");
        assert!(game_files(&paths, &game).is_none(), "no sms.elf");
        fs::remove_dir_all(&root).expect("clean up");
    }

    #[test]
    fn games_of_two_systems_with_one_name_are_not_synchronised() {
        use crate::library::sync::layout::{self, Unsynced};
        let (root, paths) = card("shared");
        let gb = rom(&paths, "GB", "Tetris.gb");
        let gba = rom(&paths, "GBA", "Tetris.gba");
        let shared_with = |rom: &Rom| match layout::game_files(&paths, rom) {
            Err(Unsynced::SharedWith(other)) => Some(other.rompath),
            Ok(_) => None,
            Err(e) => panic!("{e:?}"),
        };
        let other = shared_with(&gb).expect("shared");
        assert!(
            other.ends_with("Roms/GBA/Tetris.gba"),
            "{}",
            other.display()
        );
        let other = shared_with(&gba).expect("shared");
        assert!(other.ends_with("Roms/GB/Tetris.gb"), "{}", other.display());
        // Two games of one system share their files on the storage too.
        let a = rom(&paths, "GB", "Hacks/Pokemon.gb");
        rom(&paths, "GB", "Favourites/Pokemon.gb");
        assert_eq!(shared_with(&a), None);
        // The other game deleted, the files are this one's.
        std::fs::remove_file(root.join("Roms/GBA/Tetris.gba")).expect("rm");
        assert_eq!(shared_with(&gb), None);
        std::fs::remove_dir_all(&root).expect("clean up");
    }

    #[test]
    fn reads_customer_dir() {
        let plus = "UPDATE_LOG=/mnt/SDCARD/update.log\nCUSTOMER_DIR=/mnt/SDCARD/miyoo354/\n";
        assert_eq!(
            parse_customer_dir(plus),
            Some(PathBuf::from("/mnt/SDCARD/miyoo354"))
        );
        let flip = "CUSTOMER_DIR=/mnt/SDCARD/miyoo285/\nkillprocess(){\n";
        assert_eq!(
            parse_customer_dir(flip),
            Some(PathBuf::from("/mnt/SDCARD/miyoo285"))
        );
        assert_eq!(parse_customer_dir("echo ${CUSTOMER_DIR}\n"), None);
    }

    #[test]
    fn curves_match_mainui() {
        assert_eq!(mixer_value(0), 40);
        assert_eq!(mixer_value(13), 80);
        assert_eq!(mixer_value(20), 103);
        let table =
            parse_dutys(br#"{"frequency": 800, "dutys": [4,10,20,30,40,50,60,70,80,90,100]}"#)
                .unwrap();
        assert_eq!(brightness_duty(&table, -1), 4);
        assert_eq!(brightness_duty(&table, 7), 70);
        assert_eq!(brightness_duty(&table, 12), 100);
        assert_eq!(parse_dutys(br#"{"dutys": [1, 2]}"#), None);
        let c = crate::console::hw::Colors {
            lumination: 7,
            hue: 10,
            saturation: 10,
            contrast: 99,
        };
        assert_eq!(csc_command(c), "csc 0 3 50 50 42 50 0 0");
    }
}
