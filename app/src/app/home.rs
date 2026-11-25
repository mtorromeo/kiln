//! Kiln as the main interface, in MainUI's place.
//!
//! The scripts in `App/Kiln/home/` do the work, and pick the firmware
//! themselves. On Onion, `enable.sh` installs `startup.sh` in
//! `.tmp_update/startup/`, which mounts a wrapper over Onion's MainUI
//! binaries at every boot, and `disable.sh` removes it. The wrapper runs
//! `run.sh`, which starts Kiln with `KILN_HOME=1`. On the stock Miyoo
//! firmware, `enable.sh` puts `MainUI-stock` at `<CUSTOMER_DIR>/app/MainUI`,
//! which the boot loop runs before the MainUI in flash, and `disable.sh`
//! puts the SD card's MainUI back.

use std::io;
use std::os::fd::RawFd;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::paths::Paths;

/// Whether this Kiln runs in MainUI's place, as set by `run.sh`.
#[cfg(feature = "miyoo")]
pub fn from_env() -> bool {
    std::env::var_os("KILN_HOME").is_some_and(|v| v == "1")
}

/// Whether Kiln is set to be the main interface at boot: Onion's
/// `kiln-home.sh`, or the stock wrapper's `kiln-home` marker.
pub fn enabled(paths: &Paths) -> bool {
    paths.home_startup.exists()
}

/// Runs `enable.sh` or `disable.sh`. Both only copy a file and mount or
/// unmount the wrappers, so they end at once.
pub fn set_enabled(paths: &Paths, on: bool) -> io::Result<()> {
    let script = if on { "enable.sh" } else { "disable.sh" };
    run_script(&paths.app_dir.join("home").join(script))
}

fn run_script(script: &Path) -> io::Result<()> {
    let status = Command::new("sh")
        .arg(script)
        .env_remove("LD_PRELOAD")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{}: {status}", script.display())))
    }
}

static TERMINATED: AtomicBool = AtomicBool::new(false);
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_sigterm(_: libc::c_int) {
    TERMINATED.store(true, Ordering::SeqCst);
    let fd = WAKE_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        let one: u64 = 1;
        // SAFETY: write(2) is async-signal-safe; it writes 8 bytes from a
        // valid u64 to the eventfd.
        unsafe { libc::write(fd, (&raw const one).cast(), 8) };
    }
}

/// Catches SIGTERM, which keymon sends to every app when the console turns
/// off, and SIGUSR1, which the RG35XXSP's firmware sends to its frontend
/// (`killall -USR1 dmenu.bin`, forwarded by Kiln's wrapper). The handler
/// wakes the main loop through `wake_fd`, an eventfd, and [`terminated`]
/// then tells Kiln to stop the downloads and exit with status 0.
pub fn catch_sigterm(wake_fd: RawFd) {
    WAKE_FD.store(wake_fd, Ordering::SeqCst);
    // SAFETY: the sigaction struct is zeroed and then filled in; the handler
    // only touches atomics and calls write(2).
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_sigterm as *const () as libc::sighandler_t;
        libc::sigemptyset(&raw mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESTART;
        for (signal, name) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGUSR1, "SIGUSR1")] {
            if libc::sigaction(signal, &raw const sa, std::ptr::null_mut()) != 0 {
                tracing::warn!("{name} handler: {}", io::Error::last_os_error());
            }
        }
    }
}

/// Whether SIGTERM or SIGUSR1 arrived.
pub fn terminated() -> bool {
    TERMINATED.load(Ordering::SeqCst)
}
