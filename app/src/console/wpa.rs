//! Client for wpa_supplicant's control socket, plus parsers for its replies.
//!
//! Requests go over a Unix datagram socket, as with `wpa_cli`. The client
//! binds its own socket path and sends one command per datagram. This
//! client never sends ATTACH, so every datagram it receives is a reply.

use std::collections::HashMap;
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

pub const SOCKET: &str = "/var/run/wpa_supplicant/wlan0";
const TIMEOUT: Duration = Duration::from_secs(5);
/// SCAN_RESULTS with many networks can reach a few KB.
const REPLY_MAX: usize = 32 * 1024;

/// Client sockets are named after the process. Sockets of killed processes
/// stay in /tmp.
const LOCAL_PREFIX: &str = "kiln-wpa-";

/// Removes the client sockets of earlier runs. Call it before opening any.
pub fn remove_stale_sockets() {
    let Ok(dir) = std::fs::read_dir("/tmp") else {
        return;
    };
    for e in dir.flatten() {
        if e.file_name().to_string_lossy().starts_with(LOCAL_PREFIX) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub struct Ctrl {
    sock: UnixDatagram,
    local: PathBuf,
}

impl Ctrl {
    pub fn open(server: &Path) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let local = PathBuf::from(format!("/tmp/{LOCAL_PREFIX}{}-{n}", std::process::id()));
        let _ = std::fs::remove_file(&local);
        let sock = UnixDatagram::bind(&local)?;
        let ctrl = Self { sock, local };
        ctrl.sock.connect(server)?;
        ctrl.sock.set_read_timeout(Some(TIMEOUT))?;
        Ok(ctrl)
    }

    pub fn request(&self, cmd: &str) -> io::Result<String> {
        // A reply that arrived after an earlier timeout would be read as the
        // answer to this command, so drop it first.
        let mut buf = vec![0u8; REPLY_MAX];
        self.sock.set_nonblocking(true)?;
        while self.sock.recv(&mut buf).is_ok() {}
        self.sock.set_nonblocking(false)?;

        self.sock.send(cmd.as_bytes())?;
        let n = self.sock.recv(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    /// Sends a command that answers "OK".
    pub fn ok(&self, cmd: &str) -> io::Result<()> {
        let reply = self.request(cmd)?;
        if reply.trim_end() == "OK" {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "{}: {}",
                cmd.split(' ').next().unwrap_or(cmd),
                reply.trim_end()
            )))
        }
    }
}

impl Drop for Ctrl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local);
    }
}

/// `key=value` lines, as in STATUS and SIGNAL_POLL.
pub fn parse_kv(reply: &str) -> HashMap<String, String> {
    reply
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanResult {
    pub bssid: String,
    pub signal: i32,
    pub flags: String,
    pub ssid: String,
}

/// SCAN_RESULTS: a header line, then `bssid\tfreq\tsignal\tflags\tssid`.
pub fn parse_scan_results(reply: &str) -> Vec<ScanResult> {
    reply
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.splitn(5, '\t');
            let bssid = f.next()?.to_owned();
            let _freq = f.next()?;
            let signal = f.next()?.parse().ok()?;
            let flags = f.next()?.to_owned();
            let ssid = decode(f.next().unwrap_or(""));
            Some(ScanResult {
                bssid,
                signal,
                flags,
                ssid,
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedNetwork {
    pub id: u32,
    pub ssid: String,
    pub current: bool,
    pub disabled: bool,
    /// Failed to authenticate, usually because of a wrong password.
    /// wpa_supplicant retries it later.
    pub temp_disabled: bool,
}

/// LIST_NETWORKS: a header line, then `id\tssid\tbssid\tflags`.
pub fn parse_list_networks(reply: &str) -> Vec<ListedNetwork> {
    reply
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.split('\t');
            let id = f.next()?.parse().ok()?;
            let ssid = decode(f.next()?);
            let _bssid = f.next();
            let flags = f.next().unwrap_or("");
            Some(ListedNetwork {
                id,
                ssid,
                current: flags.contains("[CURRENT]"),
                disabled: flags.contains("[DISABLED]"),
                temp_disabled: flags.contains("[TEMP-DISABLED]"),
            })
        })
        .collect()
}

/// Reverses wpa_supplicant's `printf_encode`, used for SSIDs in replies.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1;
            match b[i] {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'e' => out.push(0x1b),
                b'x' if i + 2 < b.len() => {
                    let byte = std::str::from_utf8(&b[i + 1..i + 3])
                        .ok()
                        .and_then(|h| u8::from_str_radix(h, 16).ok());
                    match byte {
                        Some(v) => {
                            out.push(v);
                            i += 2;
                        }
                        None => out.extend_from_slice(b"\\x"),
                    }
                }
                c => out.push(c),
            }
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// SET_NETWORK reads an unquoted value as hex bytes, which works for any SSID.
pub fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A WPA passphrase is 8 to 63 printable ASCII characters.
pub fn valid_passphrase(p: &str) -> bool {
    (8..=63).contains(&p.len()) && p.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Open,
    Psk,
    /// WEP, enterprise or SAE-only: not supported here.
    Other,
}

pub fn security(flags: &str) -> Security {
    if flags.contains("PSK") {
        Security::Psk
    } else if ["WPA", "RSN", "WEP", "EAP", "SAE"]
        .iter()
        .any(|f| flags.contains(f))
    {
        Security::Other
    } else {
        Security::Open
    }
}

/// Signal bars from 0 to 3 for an RSSI in dBm.
pub fn bars(rssi: i32) -> i32 {
    match rssi {
        r if r >= -55 => 3,
        r if r >= -67 => 2,
        r if r >= -80 => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_results() {
        let r = "bssid / frequency / signal level / flags / ssid\n\
                 aa:bb:cc:dd:ee:ff\t2437\t-60\t[WPA2-PSK-CCMP][ESS]\tFRITZ!Box 7530 EU\n\
                 11:22:33:44:55:66\t2412\t-80\t[ESS]\tCaf\\xc3\\xa9 \\\"free\\\"\n\
                 11:22:33:44:55:67\t2412\t-70\t[WPA2-EAP-CCMP][ESS]\t\n";
        let v = parse_scan_results(r);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].ssid, "FRITZ!Box 7530 EU");
        assert_eq!(v[0].signal, -60);
        assert_eq!(security(&v[0].flags), Security::Psk);
        assert_eq!(v[1].ssid, "Café \"free\"");
        assert_eq!(security(&v[1].flags), Security::Open);
        assert_eq!(v[2].ssid, "");
        assert_eq!(security(&v[2].flags), Security::Other);
    }

    #[test]
    fn list_networks() {
        let r = "network id / ssid / bssid / flags\n0\tHome\tany\t[CURRENT]\n3\tWork\\ttab\tany\t[DISABLED]\n4\tCafe\tany\t[TEMP-DISABLED]\n";
        let v = parse_list_networks(r);
        assert_eq!(
            v,
            vec![
                ListedNetwork {
                    id: 0,
                    ssid: "Home".into(),
                    current: true,
                    disabled: false,
                    temp_disabled: false
                },
                ListedNetwork {
                    id: 3,
                    ssid: "Work\ttab".into(),
                    current: false,
                    disabled: true,
                    temp_disabled: false
                },
                ListedNetwork {
                    id: 4,
                    ssid: "Cafe".into(),
                    current: false,
                    disabled: false,
                    temp_disabled: true
                },
            ]
        );
    }

    #[test]
    fn status_kv() {
        let s = parse_kv("wpa_state=COMPLETED\nssid=Home\nip_address=10.0.0.131\nid=0\n");
        assert_eq!(s["wpa_state"], "COMPLETED");
        assert_eq!(s["ip_address"], "10.0.0.131");
    }

    #[test]
    fn encoding() {
        assert_eq!(hex("Ab "), "416220");
        assert_eq!(decode("a\\\\b\\xzz"), "a\\b\\xzz");
        assert!(valid_passphrase("12345678"));
        assert!(!valid_passphrase("1234567"));
        assert!(!valid_passphrase("pässword"));
    }

    #[test]
    fn signal_bars() {
        assert_eq!(bars(-50), 3);
        assert_eq!(bars(-75), 1);
        assert_eq!(bars(-90), 0);
    }
}
