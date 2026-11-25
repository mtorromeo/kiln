//! Applies display and sound settings to the hardware, the way Onion does
//! (`src/common/system/display.h`, `volume.h`, `script/disp_csc_reset.sh`).

use std::fs;
use std::io;
use std::os::fd::AsRawFd;

const PWM_DUTY: &str = "/sys/class/pwm/pwmchip0/pwm0/duty_cycle";
const MI_AO: &str = "/dev/mi_ao";
const MI_DISP: &str = "/proc/mi_modules/mi_disp/mi_disp0";

const MI_AO_SETVOLUME: u32 = 0x4008_690b;
const MI_AO_GETVOLUME: u32 = 0xc008_690c;
const MI_AO_SETMUTE: u32 = 0x4008_690d;
const MIN_RAW_VOLUME: i32 = -60;
const MAX_RAW_VOLUME: i32 = 30;

pub const MAX_BRIGHTNESS: i64 = 10;
pub const MAX_VOLUME: i64 = 20;
pub const MAX_COLOR: i64 = 20;

/// PWM duty cycle for a brightness level from 0 to 10.
pub fn brightness_duty(level: i64) -> u32 {
    let level = level.clamp(0, MAX_BRIGHTNESS) as f64;
    (3.0 * (0.350656 * level).exp()).round() as u32
}

pub fn set_brightness(level: i64) -> io::Result<()> {
    fs::write(PWM_DUTY, brightness_duty(level).to_string())
}

/// Raw mixer value for a volume from 0 to 20 (logarithmic, as in Onion).
pub fn volume_raw(volume: i64) -> i32 {
    let v = volume.clamp(0, MAX_VOLUME) as f64;
    let raw = if v == 0.0 {
        0
    } else {
        (48.0 * (1.0 + v).log10()).round() as i32
    };
    (raw + MIN_RAW_VOLUME).clamp(MIN_RAW_VOLUME, MAX_RAW_VOLUME)
}

pub fn set_volume(volume: i64, mute: bool) -> io::Result<()> {
    let value = volume_raw(if mute { 0 } else { volume });
    let f = fs::OpenOptions::new().read(true).write(true).open(MI_AO)?;
    let fd = f.as_raw_fd();
    let mut arg = [0i32; 2];
    // The driver reads and writes `arg` through this pointer, so all accesses
    // below go through it too.
    let p = arg.as_mut_ptr();
    let req = [size_of_val(&arg) as u64, p as usize as u64];
    // SAFETY: the mi_ao driver reads the size and address of `arg` from
    // `req` and accesses two ints there; `arg` and `req` outlive the calls,
    // and `p` points to the two ints of `arg`.
    unsafe {
        libc::ioctl(fd, MI_AO_GETVOLUME as _, req.as_ptr());
        let prev = p.add(1).read();
        tracing::debug!(prev, value, "raw volume");
        if prev == value {
            return Ok(());
        }
        p.add(1).write(value);
        libc::ioctl(fd, MI_AO_SETVOLUME as _, req.as_ptr());
        let mute = match (prev <= MIN_RAW_VOLUME, value <= MIN_RAW_VOLUME) {
            (true, false) => Some(0),
            (false, true) => Some(1),
            _ => None,
        };
        if let Some(m) = mute {
            p.add(1).write(m);
            libc::ioctl(fd, MI_AO_SETMUTE as _, req.as_ptr());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub lumination: i64,
    pub hue: i64,
    pub saturation: i64,
    pub contrast: i64,
}

/// The `csc` command that mi_disp takes, with Onion's scaling.
pub fn csc_command(c: Colors) -> String {
    let clamp = |v: i64, def: i64| if (0..=MAX_COLOR).contains(&v) { v } else { def };
    let luma = clamp(c.lumination, 7) + 34;
    let hue = clamp(c.hue, 10) * 5;
    let sat = clamp(c.saturation, 10) * 5;
    let contrast = clamp(c.contrast, 10) + 40;
    format!("csc 0 3 {contrast} {hue} {luma} {sat} 0 0")
}

pub fn set_colors(c: Colors) -> io::Result<()> {
    fs::write(MI_DISP, csc_command(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_matches_onion() {
        // Level 8 reads 50 on the device.
        assert_eq!(brightness_duty(8), 50);
        assert_eq!(brightness_duty(0), 3);
        assert_eq!(brightness_duty(10), 100);
    }

    #[test]
    fn volume_curve() {
        assert_eq!(volume_raw(0), -60);
        assert_eq!(volume_raw(20), 3);
        assert_eq!(volume_raw(2), -37);
    }

    #[test]
    fn csc_defaults_out_of_range() {
        let c = Colors {
            lumination: 10,
            hue: 10,
            saturation: 10,
            contrast: 99,
        };
        assert_eq!(csc_command(c), "csc 0 3 50 50 44 50 0 0");
    }
}
