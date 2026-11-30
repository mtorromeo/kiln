//! Sets the clock from the network once per boot of the console.
//!
//! The RG35XXSP's firmware keeps time only through its own menu
//! (`date -s` in `dmenu.bin`): it has no NTP client, and
//! systemd-timesyncd is disabled. The stock Miyoo firmware has no time
//! sync either, and the Mini Plus starts in 1970. A console whose clock
//! reads a year in the past fails every TLS handshake ("certificate not
//! valid yet"), and a clock that drifts gives wrong dates to save sync. So
//! Kiln asks an NTP server when Wi-Fi is first up after a boot, sets the
//! clock and writes it to the RTC. A marker in `/tmp` holds the boot's id,
//! so Kiln's restarts between games do not ask again.

use std::io;
use std::net::{ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 2026-01-01: a clock before this is wrong, since Kiln did not exist.
const PLAUSIBLE_SINCE: u64 = 1_767_225_600;
const SERVER: &str = "pool.ntp.org:123";
/// Seconds from 1900-01-01 (NTP) to 1970-01-01 (Unix).
const NTP_TO_UNIX: u64 = 2_208_988_800;
/// Holds the id of the boot whose clock Kiln set.
const MARKER: &str = "/tmp/kiln-clock-set";
/// The kernel's random id of this boot.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// Whether the clock reads a time before Kiln existed.
pub fn wrong() -> bool {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(true, |d| d.as_secs() < PLAUSIBLE_SINCE)
}

/// Whether Kiln asked NTP since the console booted.
pub fn set_this_boot() -> bool {
    marked(Path::new(MARKER), &boot_id())
}

fn boot_id() -> String {
    std::fs::read_to_string(BOOT_ID)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// Whether `marker` holds the boot id `boot`.
fn marked(marker: &Path, boot: &str) -> bool {
    std::fs::read_to_string(marker).is_ok_and(|s| s.trim() == boot)
}

/// Marks the boot, asks the NTP server for the time, sets the clock and
/// saves it to the RTC in UTC with `hwclock -w -u`. Returns the Unix time
/// it set. The kernel reads the RTC as UTC at boot, and Kiln runs with
/// the time zone in `TZ`, which busybox's `hwclock` would otherwise
/// apply.
/// The mark comes first, so a network that never answers costs one query
/// per boot, not one at every start of Kiln.
pub fn sync() -> io::Result<u64> {
    if let Err(e) = std::fs::write(MARKER, boot_id()) {
        tracing::warn!("{MARKER}: {e}");
    }
    let now = query()?;
    let ts = libc::timespec {
        tv_sec: now
            .try_into()
            .map_err(|_| io::Error::other("time out of range"))?,
        tv_nsec: 0,
    };
    // SAFETY: clock_settime reads the timespec we own.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = Command::new("hwclock")
        .args(["-w", "-u"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(now)
}

fn query() -> io::Result<u64> {
    let mut last = io::Error::other("no address for the NTP server");
    for addr in SERVER.to_socket_addrs()? {
        let bind = if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let result = (|| {
            let socket = UdpSocket::bind(bind)?;
            socket.set_read_timeout(Some(Duration::from_secs(3)))?;
            socket.send_to(&request(), addr)?;
            let mut reply = [0u8; 48];
            let n = socket.recv(&mut reply)?;
            parse(&reply[..n])
        })();
        match result {
            Ok(t) => return Ok(t),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// An SNTP client request: version 4, mode 3.
fn request() -> [u8; 48] {
    let mut packet = [0u8; 48];
    packet[0] = 0x23;
    packet
}

/// The Unix time of the transmit timestamp of a server reply.
fn parse(reply: &[u8]) -> io::Result<u64> {
    let bad = || io::Error::other("bad NTP reply");
    if reply.len() < 48 || reply[0] & 0x07 != 4 {
        return Err(bad());
    }
    let secs = u64::from(u32::from_be_bytes(
        reply[40..44].try_into().map_err(|_| bad())?,
    ));
    let unix = secs.checked_sub(NTP_TO_UNIX).ok_or_else(bad)?;
    if unix < PLAUSIBLE_SINCE {
        return Err(bad());
    }
    Ok(unix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_transmit_time() {
        let mut reply = [0u8; 48];
        reply[0] = 0x24;
        let unix = 1_794_960_000u64;
        reply[40..44].copy_from_slice(&((unix + NTP_TO_UNIX) as u32).to_be_bytes());
        assert_eq!(parse(&reply).expect("time"), unix);
        reply[0] = 0x23;
        assert!(parse(&reply).is_err());
        assert!(parse(&reply[..20]).is_err());
    }

    #[test]
    fn the_marker_is_of_one_boot() {
        let marker = std::env::temp_dir().join(format!("kiln-clock-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        assert!(!marked(&marker, "boot a"));
        std::fs::write(&marker, "boot a\n").expect("write");
        assert!(marked(&marker, "boot a"));
        assert!(!marked(&marker, "boot b"));
        let _ = std::fs::remove_file(&marker);
    }
}
