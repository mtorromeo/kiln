//! Volume and brightness.
//!
//! The firmware has 11 volume levels and 8 brightness levels. A level is
//! an index into a table of hardware values, the same tables as in the
//! firmware's `portsCtrl.dge` and `dmenu.bin`. The volume goes to the
//! mixer control `lineout volume` (0 to 31), and the brightness goes to
//! the display driver through the `/dev/disp` ioctl. Both programs also write
//! the level to `openbor_volume` and `brightness` of the battery driver,
//! and read it from there, so Kiln writes them too.
//!
//! Nothing else restores the levels at boot. The stock frontend does it
//! from its own binary file, which Kiln does not read. After a boot the mixer
//! has ALSA's saved value, the backlight the driver's default, and the
//! two files values that match neither. So Kiln keeps the levels in
//! `settings.json` and applies them at its first start after a boot
//! ([`start`]).
//!
//! The stock frontend changes the volume with VOL+ and VOL-, and the
//! brightness with MENU held and VOL+ or VOL-. Kiln does the same
//! ([`crate::app`]), unless `portsCtrl.dge` runs ([`keys_taken`]), which
//! `setFlycast.sh` and `setSaturn.sh` start for their games and leave
//! running.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

/// The mixer value of each volume level.
pub const VOLUME: [u32; 11] = [0, 5, 10, 16, 19, 21, 23, 25, 27, 29, 31];
/// The backlight value of each brightness level.
pub const BRIGHTNESS: [u32; 8] = [5, 10, 20, 50, 70, 140, 200, 255];
pub const MAX_VOLUME: i64 = VOLUME.len() as i64 - 1;
pub const MAX_BRIGHTNESS: i64 = BRIGHTNESS.len() as i64 - 1;

const MIXER_CONTROL: &str = "name='lineout volume'";
const DISP: &str = "/dev/disp";
const DISP_LCD_SET_BRIGHTNESS: libc::c_ulong = 0x102;
const DISP_LCD_GET_BRIGHTNESS: libc::c_ulong = 0x103;
const VOLUME_FILE: &str = "/sys/class/power_supply/axp2202-battery/openbor_volume";
const BRIGHTNESS_FILE: &str = "/sys/class/power_supply/axp2202-battery/brightness";
/// In `/run`, a tmpfs, so it is gone after a reboot.
const APPLIED: &str = "/run/kiln_levels";
const KEYS_PROGRAM: &str = "portsCtrl.dge";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Levels {
    pub volume: i64,
    pub brightness: i64,
}

/// The level of a hardware value: the highest level whose value is not
/// above it.
pub fn level_of(table: &[u32], raw: u32) -> i64 {
    table.iter().rposition(|&v| v <= raw).unwrap_or(0) as i64
}

fn value_of(table: &[u32], level: i64) -> u32 {
    table[level.clamp(0, table.len() as i64 - 1) as usize]
}

/// The levels the hardware is at now.
pub fn current() -> io::Result<Levels> {
    Ok(Levels {
        volume: level_of(&VOLUME, mixer_value()?),
        brightness: level_of(&BRIGHTNESS, backlight()?),
    })
}

/// Applies the saved levels at the first start after a boot, and returns
/// the levels to keep: the saved ones then, else the hardware's, which
/// the keys may have changed while a game ran.
pub fn start(saved: Option<Levels>) -> Option<Levels> {
    let first = !Path::new(APPLIED).exists();
    if first && let Some(levels) = saved {
        if let Err(e) = set_volume(levels.volume) {
            tracing::warn!("volume: {e}");
        }
        if let Err(e) = set_brightness(levels.brightness) {
            tracing::warn!("brightness: {e}");
        }
    }
    let levels = match current() {
        Ok(levels) => levels,
        Err(e) => {
            tracing::warn!("reading volume and brightness: {e}");
            return saved;
        }
    };
    if first {
        // Without saved levels, this makes the two files match the
        // hardware for portsCtrl.dge.
        if saved.is_none() {
            let _ = write_level(VOLUME_FILE, levels.volume);
            let _ = write_level(BRIGHTNESS_FILE, levels.brightness);
        }
        if let Err(e) = fs::write(APPLIED, "") {
            tracing::warn!("{APPLIED}: {e}");
        }
    }
    Some(levels)
}

pub fn set_volume(level: i64) -> io::Result<()> {
    let value = value_of(&VOLUME, level);
    let out = amixer()
        .args(["-q", "cset", MIXER_CONTROL, &value.to_string()])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "amixer: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    write_level(VOLUME_FILE, level)
}

pub fn set_brightness(level: i64) -> io::Result<()> {
    let value = value_of(&BRIGHTNESS, level);
    let disp = fs::OpenOptions::new().read(true).write(true).open(DISP)?;
    let arg: [libc::c_ulong; 4] = [0, value.into(), 0, 0];
    // SAFETY: the sunxi display driver reads four unsigned longs (screen,
    // value and two unused) from `arg`, which outlives the call.
    let r = unsafe { libc::ioctl(disp.as_raw_fd(), DISP_LCD_SET_BRIGHTNESS as _, arg.as_ptr()) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    write_level(BRIGHTNESS_FILE, level)
}

/// True while `portsCtrl.dge` runs. It changes the volume and the
/// brightness with the keys, so Kiln leaves them to it.
pub fn keys_taken() -> bool {
    running(Path::new("/proc"), KEYS_PROGRAM)
}

fn running(proc: &Path, name: &str) -> bool {
    let Ok(dir) = fs::read_dir(proc) else {
        return false;
    };
    dir.flatten()
        .any(|e| fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == name))
}

fn amixer() -> Command {
    let mut c = Command::new("amixer");
    c.env("LANG", "en_US.UTF-8");
    c
}

fn mixer_value() -> io::Result<u32> {
    let out = amixer().args(["cget", MIXER_CONTROL]).output()?;
    parse_cget(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| io::Error::other("amixer cget: no value"))
}

/// The number on the `: values=16` line of `amixer cget`.
fn parse_cget(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|l| l.trim_start().strip_prefix(": values="))
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse().ok())
}

fn backlight() -> io::Result<u32> {
    let disp = fs::OpenOptions::new().read(true).write(true).open(DISP)?;
    let arg: [libc::c_ulong; 4] = [0; 4];
    // SAFETY: as in set_brightness. The driver returns the value.
    let r = unsafe { libc::ioctl(disp.as_raw_fd(), DISP_LCD_GET_BRIGHTNESS as _, arg.as_ptr()) };
    u32::try_from(r).map_err(|_| io::Error::last_os_error())
}

fn write_level(file: &str, level: i64) -> io::Result<()> {
    fs::write(file, level.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_from_hardware_values() {
        assert_eq!(level_of(&VOLUME, 16), 3);
        assert_eq!(level_of(&VOLUME, 17), 3);
        assert_eq!(level_of(&VOLUME, 0), 0);
        assert_eq!(level_of(&VOLUME, 63), MAX_VOLUME);
        assert_eq!(level_of(&BRIGHTNESS, 140), 5);
        assert_eq!(level_of(&BRIGHTNESS, 0), 0);
        assert_eq!(level_of(&BRIGHTNESS, 255), MAX_BRIGHTNESS);
    }

    #[test]
    fn values_clamp_the_level() {
        assert_eq!(value_of(&VOLUME, -1), 0);
        assert_eq!(value_of(&VOLUME, 99), 31);
        assert_eq!(value_of(&BRIGHTNESS, 5), 140);
    }

    #[test]
    fn amixer_cget_output() {
        let text = "numid=3,iface=MIXER,name='lineout volume'\n  \
                    ; type=INTEGER,access=rw---R--,values=1,min=0,max=31,step=0\n  \
                    : values=16\n";
        assert_eq!(parse_cget(text), Some(16));
        assert_eq!(parse_cget(""), None);
    }

    #[test]
    fn finds_a_process_by_name() {
        let dir = std::env::temp_dir().join(format!("kiln-test-levels-{}", std::process::id()));
        let p = dir.join("8866");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("comm"), "portsCtrl.dge\n").unwrap();
        fs::create_dir_all(dir.join("self")).unwrap();
        let found = running(&dir, KEYS_PROGRAM);
        let other = running(&dir, "other");
        let _ = fs::remove_dir_all(&dir);
        assert!(found);
        assert!(!other);
    }
}
