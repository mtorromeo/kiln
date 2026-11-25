//! The power key while Kiln is in the stock MainUI's place.
//!
//! On the stock Miyoo firmware MainUI handles the power key itself while it
//! is in front, and the stock keymon handles it only while a game or an app
//! runs from `/tmp/cmd_to_run.sh`. With Kiln in MainUI's place nobody else
//! does, so this thread does what MainUI does:
//!
//! - A press shorter than [`HOLD`] turns the screen off, and the next one
//!   turns it on again. While the screen is off the thread grabs the input
//!   device (`EVIOCGRAB`), so Kiln and keymon get no keys.
//! - A press of [`HOLD`] or longer powers the console off. The thread
//!   creates [`POWEROFF_FLAG`] and sends SIGTERM to Kiln, which saves its
//!   state and exits with 0. The wrapper, `home/MainUI-stock`, then runs
//!   `sync` and `axp_test poweroff`, so that nothing is left half written
//!   on the SD card.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

const DEVICE: &str = "/dev/input/event0";
const EV_KEY: u16 = 0x01;
const KEY_POWER: u16 = 116;
/// How long the key must stay down to power off.
const HOLD: Duration = Duration::from_millis(2000);
/// The backlight's PWM. MainUI exports it at start. Without MainUI it does
/// not exist, and the backlight stays as the boot left it.
const PWM_CHIP: &str = "/sys/class/pwm/pwmchip0";
/// The backlight's duty cycle. 0 turns the backlight off.
const PWM_DUTY: &str = "/sys/class/pwm/pwmchip0/pwm0/duty_cycle";
/// The period that MainUI sets.
const PWM_PERIOD: &str = "800";
/// Tells the wrapper to power the console off once Kiln has exited.
pub const POWEROFF_FLAG: &str = "/tmp/kiln_poweroff";
/// `EVIOCGRAB`: `_IOW('E', 0x90, int)`.
const EVIOCGRAB: u32 = (1 << 30) | (4 << 16) | ((b'E' as u32) << 8) | 0x90;

/// Starts the thread that handles the power key.
pub fn spawn() {
    init_backlight();
    let file = match File::open(DEVICE) {
        Ok(file) => file,
        Err(e) => {
            tracing::warn!("power key: {DEVICE}: {e}");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("power".into())
        .spawn(move || {
            if let Err(e) = run(file) {
                tracing::warn!("power key: {e}");
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("power key: {e}");
    }
}

fn run(mut file: File) -> io::Result<()> {
    // When the key went down, while it is down.
    let mut pressed: Option<Instant> = None;
    // The backlight's duty cycle before the screen went off.
    let mut off: Option<String> = None;
    loop {
        let timeout = pressed.map_or(Duration::from_secs(3600), |since| {
            HOLD.saturating_sub(since.elapsed())
        });
        let event = readable(&file, timeout)?;
        if pressed.is_some_and(|since| since.elapsed() >= HOLD) {
            if let Some(duty) = off.take() {
                screen_on(&file, &duty);
            }
            power_off();
            return Ok(());
        }
        if !event {
            continue;
        }
        match read_power_key(&mut file)? {
            Some(1) => pressed = Some(Instant::now()),
            Some(0) if pressed.take().is_some() => match off.take() {
                Some(duty) => screen_on(&file, &duty),
                None => off = screen_off(&file),
            },
            _ => {}
        }
    }
}

/// Exports the backlight's PWM and sets it the way MainUI does, when
/// nothing did yet, at the default brightness 7. That happens at boot
/// only, and Kiln's first start after a boot then applies its own
/// brightness (`app::values`).
fn init_backlight() {
    if std::path::Path::new(PWM_DUTY).exists() {
        return;
    }
    let duty = super::stock::duty(7).to_string();
    let steps = [
        ("export", "0"),
        ("pwm0/period", PWM_PERIOD),
        ("pwm0/duty_cycle", duty.as_str()),
        ("pwm0/enable", "1"),
    ];
    for (file, value) in steps {
        if let Err(e) = std::fs::write(format!("{PWM_CHIP}/{file}"), value) {
            tracing::warn!("backlight: {file}: {e}");
            return;
        }
    }
    tracing::info!(duty, "backlight: PWM exported");
}

/// Turns the backlight off and grabs the input device. Returns the duty
/// cycle to restore.
fn screen_off(file: &File) -> Option<String> {
    let duty = std::fs::read_to_string(PWM_DUTY).ok()?.trim().to_owned();
    tracing::info!("power key: screen off");
    grab(file, true);
    if let Err(e) = std::fs::write(PWM_DUTY, "0") {
        tracing::warn!("power key: {PWM_DUTY}: {e}");
    }
    Some(duty)
}

fn screen_on(file: &File, duty: &str) {
    tracing::info!("power key: screen on");
    if let Err(e) = std::fs::write(PWM_DUTY, duty) {
        tracing::warn!("power key: {PWM_DUTY}: {e}");
    }
    grab(file, false);
}

fn grab(file: &File, on: bool) {
    // SAFETY: EVIOCGRAB takes an int by value on an open evdev fd.
    let r = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB as _, libc::c_int::from(on)) };
    if r != 0 {
        tracing::warn!("power key: EVIOCGRAB {on}: {}", io::Error::last_os_error());
    }
}

/// Asks Kiln to exit with the flag that makes the wrapper power off.
fn power_off() {
    tracing::info!("power key held: powering off");
    if let Err(e) = File::create(POWEROFF_FLAG) {
        tracing::warn!("power key: {POWEROFF_FLAG}: {e}");
    }
    // SAFETY: kill(2) with our own pid and a signal number.
    unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
}

/// Waits up to `timeout` for an event. Returns whether one arrived.
fn readable(file: &File, timeout: Duration) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    loop {
        // SAFETY: pfd is one valid pollfd that we own.
        let n = unsafe { libc::poll(&raw mut pfd, 1, ms) };
        if n >= 0 {
            return Ok(n > 0);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Reads one event and returns its value when it is about the power key.
fn read_power_key(file: &mut File) -> io::Result<Option<i32>> {
    let mut buf = [0u8; std::mem::size_of::<libc::input_event>()];
    file.read_exact(&mut buf)?;
    // SAFETY: buf holds one whole input_event, which is plain data.
    let ev: libc::input_event = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
    Ok((ev.type_ == EV_KEY && ev.code == KEY_POWER).then_some(ev.value))
}
