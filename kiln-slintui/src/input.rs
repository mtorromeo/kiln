//! Reads the console buttons from their evdev device.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

#[cfg(all(feature = "miyoo", feature = "rg35xxsp"))]
compile_error!("enable one device feature: miyoo or rg35xxsp");
#[cfg(not(any(feature = "miyoo", feature = "rg35xxsp")))]
compile_error!("enable a device feature: miyoo or rg35xxsp");

/// Linux key codes emitted by the Miyoo Mini (Flip) gpio-keys device.
#[cfg(feature = "miyoo")]
pub mod keys {
    pub const MENU: u16 = 1; // KEY_ESC
    pub const R2: u16 = 14; // KEY_BACKSPACE
    pub const L2: u16 = 15; // KEY_TAB
    pub const L1: u16 = 18; // KEY_E
    pub const R1: u16 = 20; // KEY_T
    pub const START: u16 = 28; // KEY_ENTER
    pub const B: u16 = 29; // KEY_LEFTCTRL
    pub const X: u16 = 42; // KEY_LEFTSHIFT
    pub const Y: u16 = 56; // KEY_LEFTALT
    pub const A: u16 = 57; // KEY_SPACE
    pub const SELECT: u16 = 97; // KEY_RIGHTCTRL
    pub const UP: u16 = 103;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const DOWN: u16 = 108;
}

/// Linux key codes emitted by the RG35XXSP's ANBERNIC-keys device. The
/// kernel names do not match the labels on the case: SELECT sends BTN_TL
/// and L2 sends BTN_SELECT. The d-pad sends ABS_HAT0X and ABS_HAT0Y, which
/// [`Input::poll`] turns into these arrow codes. MENU sends BTN_TL2 and
/// KEY_GOTO together, and only BTN_TL2 is used.
#[cfg(feature = "rg35xxsp")]
pub mod keys {
    pub const A: u16 = 304; // BTN_SOUTH
    pub const B: u16 = 305; // BTN_EAST
    pub const Y: u16 = 306; // BTN_C
    pub const X: u16 = 307; // BTN_NORTH
    pub const L1: u16 = 308; // BTN_WEST
    pub const R1: u16 = 309; // BTN_Z
    pub const SELECT: u16 = 310; // BTN_TL
    pub const START: u16 = 311; // BTN_TR
    pub const MENU: u16 = 312; // BTN_TL2
    pub const L2: u16 = 314; // BTN_SELECT
    pub const R2: u16 = 315; // BTN_START
    pub const UP: u16 = 103;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const DOWN: u16 = 108;
}

/// The evdev device with the buttons.
#[cfg(feature = "miyoo")]
pub const DEVICE: &str = "/dev/input/event0";
#[cfg(feature = "rg35xxsp")]
pub const DEVICE: &str = "/dev/input/event1";

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_REP: u16 = 0x14;
/// EVIOCGBIT(0, 4): the event types the device sends, as a bit mask.
const EVIOCGBIT_TYPES: libc::c_ulong = 0x8004_4520;
/// The first repeat of a held key, and the time between two repeats: the
/// kernel's defaults, which the Miyoo's gpio-keys use.
const REPEAT_DELAY: Duration = Duration::from_millis(250);
const REPEAT_PERIOD: Duration = Duration::from_millis(33);
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    Released,
    Pressed,
    Repeat,
}

pub struct Input {
    file: File,
    /// Last value of ABS_HAT0X and ABS_HAT0Y, to know which arrow a 0
    /// releases.
    hat: Hat,
    /// Repeats a held key when the driver does not (see [`SoftRepeat`]).
    repeat: Option<SoftRepeat>,
}

impl Input {
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let repeat = (!sends_repeats(file.as_raw_fd())).then(SoftRepeat::default);
        Ok(Self {
            file,
            hat: Hat::default(),
            repeat,
        })
    }

    /// Waits up to `timeout` for input or for `wake_fd` to become readable,
    /// then returns all pending key events. A repeat that falls due ends
    /// the wait early.
    pub fn poll(&mut self, timeout: Duration, wake_fd: RawFd) -> Vec<(u16, KeyState)> {
        let timeout = match self.repeat.as_ref().and_then(|r| r.due()) {
            Some(due) => timeout.min(due.saturating_duration_since(Instant::now())),
            None => timeout,
        };
        let fd = self.file.as_raw_fd();
        let mut pfds = [
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: valid array of pollfds, length passed alongside.
        unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) };

        let mut out = Vec::new();
        // SAFETY: input_event is plain data; all-zero is a valid value.
        let mut evs: [libc::input_event; 16] = unsafe { std::mem::zeroed() };
        loop {
            let size = std::mem::size_of_val(&evs);
            // SAFETY: reading whole input_event structs into a buffer of that type.
            let n = unsafe { libc::read(fd, evs.as_mut_ptr() as *mut libc::c_void, size) };
            if n <= 0 {
                break;
            }
            let count = n as usize / std::mem::size_of::<libc::input_event>();
            for ev in &evs[..count] {
                if ev.type_ == EV_KEY {
                    let state = match ev.value {
                        0 => KeyState::Released,
                        1 => KeyState::Pressed,
                        _ => KeyState::Repeat,
                    };
                    out.push((ev.code, state));
                } else if ev.type_ == EV_ABS {
                    self.hat.event(ev.code, ev.value, &mut out);
                }
            }
        }
        if let Some(r) = &mut self.repeat {
            r.update(&mut out, Instant::now());
        }
        out
    }
}

/// Whether the device's driver repeats held keys by itself (EV_REP).
fn sends_repeats(fd: RawFd) -> bool {
    let mut types: u32 = 0;
    // SAFETY: EVIOCGBIT writes at most 4 bytes into the u32 we own.
    let n = unsafe { libc::ioctl(fd, EVIOCGBIT_TYPES as _, &raw mut types) };
    n >= 0 && types & (1 << EV_REP) != 0
}

/// Key repeat for a device whose driver sends none: the RG35XXSP's buttons,
/// and its d-pad, which reports axes. Like the kernel, only the key pressed
/// last repeats, and it stops when it is released.
#[derive(Debug, Default)]
struct SoftRepeat {
    /// The held key and when it repeats next.
    held: Option<(u16, Instant)>,
}

impl SoftRepeat {
    fn due(&self) -> Option<Instant> {
        self.held.map(|(_, at)| at)
    }

    /// Follows the presses and releases in `out`, then adds a repeat of the
    /// held key when one is due at `now`.
    fn update(&mut self, out: &mut Vec<(u16, KeyState)>, now: Instant) {
        for &(code, state) in out.iter() {
            match state {
                KeyState::Pressed => self.held = Some((code, now + REPEAT_DELAY)),
                KeyState::Released if self.held.is_some_and(|(c, _)| c == code) => {
                    self.held = None;
                }
                _ => {}
            }
        }
        if let Some((code, at)) = &mut self.held
            && *at <= now
        {
            out.push((*code, KeyState::Repeat));
            // After a long wait, one repeat, not a burst to catch up.
            *at = (*at + REPEAT_PERIOD).max(now);
        }
    }
}

/// The d-pad of a device that reports it as two axes. The Miyoo sends
/// arrow keys and no axis events, so this never runs there.
#[derive(Debug, Default)]
struct Hat([i32; 2]);

impl Hat {
    /// Turns a change of ABS_HAT0X or ABS_HAT0Y into a release of the old
    /// arrow and a press of the new one.
    fn event(&mut self, code: u16, value: i32, out: &mut Vec<(u16, KeyState)>) {
        let (axis, neg, pos) = match code {
            ABS_HAT0X => (0, keys::LEFT, keys::RIGHT),
            ABS_HAT0Y => (1, keys::UP, keys::DOWN),
            _ => return,
        };
        let key = |v: i32| if v < 0 { neg } else { pos };
        let old = self.0[axis];
        if old == value {
            return;
        }
        if old != 0 {
            out.push((key(old), KeyState::Released));
        }
        if value != 0 {
            out.push((key(value), KeyState::Pressed));
        }
        self.0[axis] = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(steps: &[(u16, i32)]) -> Vec<(u16, KeyState)> {
        let mut hat = Hat::default();
        let mut out = Vec::new();
        for &(code, value) in steps {
            hat.event(code, value, &mut out);
        }
        out
    }

    #[test]
    fn soft_repeat_follows_the_last_key() {
        let t0 = Instant::now();
        let mut r = SoftRepeat::default();
        let mut out = vec![(keys::DOWN, KeyState::Pressed)];
        r.update(&mut out, t0);
        assert_eq!(out, [(keys::DOWN, KeyState::Pressed)]);

        let mut out = Vec::new();
        r.update(&mut out, t0 + REPEAT_DELAY - Duration::from_millis(1));
        assert!(out.is_empty());
        r.update(&mut out, t0 + REPEAT_DELAY);
        assert_eq!(out, [(keys::DOWN, KeyState::Repeat)]);
        assert_eq!(r.due(), Some(t0 + REPEAT_DELAY + REPEAT_PERIOD));

        // A second key takes over; releasing the first does not stop it.
        let t1 = t0 + Duration::from_millis(400);
        let mut out = vec![
            (keys::R1, KeyState::Pressed),
            (keys::DOWN, KeyState::Released),
        ];
        r.update(&mut out, t1);
        assert_eq!(r.due(), Some(t1 + REPEAT_DELAY));
        let mut out = vec![(keys::R1, KeyState::Released)];
        r.update(&mut out, t1 + Duration::from_secs(1));
        assert_eq!(out, [(keys::R1, KeyState::Released)]);
        assert_eq!(r.due(), None);
    }

    #[test]
    fn hat_press_and_release() {
        assert_eq!(
            events(&[(ABS_HAT0X, 1), (ABS_HAT0X, 0)]),
            [
                (keys::RIGHT, KeyState::Pressed),
                (keys::RIGHT, KeyState::Released)
            ]
        );
    }

    #[test]
    fn hat_reversal_releases_the_old_arrow() {
        assert_eq!(
            events(&[(ABS_HAT0Y, -1), (ABS_HAT0Y, 1)]),
            [
                (keys::UP, KeyState::Pressed),
                (keys::UP, KeyState::Released),
                (keys::DOWN, KeyState::Pressed),
            ]
        );
    }

    #[test]
    fn hat_ignores_repeats_and_other_axes() {
        assert_eq!(
            events(&[(ABS_HAT0X, -1), (ABS_HAT0X, -1), (0x00, 5)]),
            [(keys::LEFT, KeyState::Pressed)]
        );
    }
}
