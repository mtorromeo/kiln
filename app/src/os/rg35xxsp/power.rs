//! The power key and the lid.
//!
//! On the stock firmware the frontend handles the power key itself. The
//! stock `dmenu.bin` reads KEY_POWER from `/dev/input/event0`
//! ("axp2202-pek"). RetroArch does the same in a game. systemd-logind
//! ignores the key (`HandlePowerKey=ignore`), so Kiln has to handle it in
//! the same way as `dmenu.bin`:
//!
//! - A press starts a timer of 2 seconds. When it runs out with the key
//!   still down, `dmenu.bin` runs `sync` and `poweroff`, whatever
//!   `system.cfg` says.
//! - A release before that runs `/mnt/vendor/ctrl/pwr_new.sh`. The script
//!   reads `power.key` in `/mnt/mod/ctrl/configs/system.cfg` and suspends
//!   or powers off. With `power.key=2` it powers off when MENU is held and
//!   suspends otherwise.
//! - When the lid closes, `dmenu.bin` runs `pwr_new.sh auto`. The lid
//!   sends no event when it closes, so `dmenu.bin` reads the hall sensor
//!   every 500 ms. With `power.lock=0` the script suspends, with
//!   `power.lock=1` it powers off. With HDMI connected and `power.hdmi=1`
//!   it does nothing.
//!
//! `poweroff` makes systemd send SIGTERM to Kiln, which then exits like on
//! any other SIGTERM.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEVICE: &str = "/dev/input/event0";
const SCRIPT: &str = "/mnt/vendor/ctrl/pwr_new.sh";
const MOTOR: &str = "/sys/class/power_supply/axp2202-battery/moto";
const HALL: &str = "/sys/class/power_supply/axp2202-battery/hallkey";
/// How often Kiln reads the hall sensor. `dmenu.bin` reads it every
/// 500 ms in its main loop.
const LID_PERIOD: Duration = Duration::from_millis(500);
const EV_KEY: u16 = 0x01;
const KEY_POWER: u16 = 116;
/// How long the key must stay down to power off. `dmenu.bin` uses an
/// SDL timer of 2000 ms.
const HOLD: Duration = Duration::from_millis(2000);
/// The time after the script returns in which Kiln ignores the key. The
/// press that wakes the console from a suspend arrives after the script
/// returns, and it must not suspend the console again.
const QUIET: Duration = Duration::from_millis(1000);

/// Starts the thread that handles the power key and the lid.
pub fn spawn() {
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
    let mut quiet_until = Instant::now();
    // When the key went down, while it is down and the press counts.
    let mut pressed: Option<Instant> = None;
    let mut lid = Lid::default();
    loop {
        let mut timeout = lid.next_check.saturating_duration_since(Instant::now());
        if let Some(since) = pressed {
            timeout = timeout.min(HOLD.saturating_sub(since.elapsed()));
        }
        let event = readable(&file, timeout)?;
        if let Some(since) = pressed
            && since.elapsed() >= HOLD
        {
            power_off();
            pressed = None;
            // poweroff stops Kiln. Until then the key and the lid do nothing.
            quiet_until = Instant::now() + Duration::from_secs(3600);
        }
        if Instant::now() >= lid.next_check {
            lid.next_check = Instant::now() + LID_PERIOD;
            let closed = lid_closed();
            if !closed {
                lid.slept = false;
            } else if !lid.slept && pressed.is_none() && Instant::now() >= quiet_until {
                lid.slept = true;
                run_script(&["auto"]);
                quiet_until = Instant::now() + QUIET;
            }
        }
        if !event {
            continue;
        }
        let Some(value) = read_power_key(&mut file)? else {
            continue;
        };
        if Instant::now() < quiet_until {
            pressed = None;
            continue;
        }
        match value {
            1 => pressed = Some(Instant::now()),
            0 if pressed.is_some() => {
                pressed = None;
                run_script(&[]);
                quiet_until = Instant::now() + QUIET;
            }
            _ => {}
        }
    }
}

/// The lid's state as the power thread checks it.
struct Lid {
    next_check: Instant,
    /// Whether Kiln ran the script for the lid closing. It runs it again
    /// only after the lid has been open, so a console woken with the lid
    /// closed stays awake.
    slept: bool,
}

impl Default for Lid {
    fn default() -> Self {
        Self {
            next_check: Instant::now() + LID_PERIOD,
            slept: false,
        }
    }
}

/// Whether the lid is closed. The hall sensor reads 0 then. When the file
/// cannot be read, the lid counts as open.
fn lid_closed() -> bool {
    std::fs::read_to_string(HALL).is_ok_and(|s| s.trim() == "0")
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

fn run_script(args: &[&str]) {
    tracing::info!("power key: running {SCRIPT} {}", args.join(" "));
    let status = Command::new(SCRIPT)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(e) = status {
        tracing::warn!("power key: {SCRIPT}: {e}");
    }
}

/// Buzzes the motor the way `pwr_new.sh` does before it powers off, then
/// runs `sync` and `poweroff`.
fn power_off() {
    tracing::info!("power key held: powering off");
    let _ = std::fs::write(MOTOR, "1");
    std::thread::sleep(Duration::from_millis(300));
    let _ = std::fs::write(MOTOR, "0");
    // SAFETY: sync takes no arguments and cannot fail.
    unsafe { libc::sync() };
    if let Err(e) = Command::new("poweroff").stdin(Stdio::null()).status() {
        tracing::warn!("power key: poweroff: {e}");
    }
}
