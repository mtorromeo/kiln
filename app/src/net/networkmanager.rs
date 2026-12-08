//! The `net` thread's NetworkManager requests on the RG35XXSP
//! ([`crate::os::rg35xxsp::nm`]), built with the `rg35xxsp` feature only.

use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use super::{
    Available, Command, Event, Pending, SCAN_TIME, Saved, Status, Wifi, Worker, merge_scan,
};
use crate::os::rg35xxsp::nm;

/// NetworkManager gives up on a network by itself, with a failed state
/// and a reason. Kiln stops an attempt that has not ended after this long.
const NM_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// The `net` thread's state for NetworkManager.
#[derive(Default)]
pub(super) struct State {
    /// The connection to NetworkManager, opened again after a failure.
    conn: Option<nm::Nm>,
    /// The scan results due are the second reading after a rescan (see
    /// [`Worker::nm_read_scan`]).
    rescan_read: bool,
    /// A scan asked for while Wi-Fi was still starting: it runs once
    /// NetworkManager has the device available.
    scan_waiting: bool,
}

impl Worker {
    pub(super) fn nm_read_scan(&mut self) {
        // After a long time without a scan, NetworkManager can still
        // list only the current network when SCAN_TIME has passed, so
        // the list is read a second time.
        if !self.nm.rescan_read {
            self.nm.rescan_read = true;
            self.scan_due = Some(Instant::now() + SCAN_TIME);
        }
        let results = self
            .nm()
            .map(nm::Nm::networks)
            .unwrap_or_default()
            .into_iter()
            .map(|n| Available {
                ssid: n.ssid,
                signal: n.signal,
                security: n.security,
            })
            .collect();
        self.send(Event::Scan(merge_scan(results)));
    }

    /// The connection to NetworkManager, opened when there is none.
    fn nm(&mut self) -> Option<&mut nm::Nm> {
        if self.nm.conn.is_none() {
            self.nm.conn = nm::Nm::open()
                .inspect_err(|e| tracing::warn!("NetworkManager: {e}"))
                .ok();
        }
        self.nm.conn.as_mut()
    }

    pub(super) fn handle_nm(&mut self, cmd: Command) {
        match cmd {
            Command::Scan => {
                if self.status.as_ref().is_some_and(|s| s.wifi.up) {
                    self.nm_rescan();
                } else {
                    self.nm.scan_waiting = true;
                }
            }
            Command::Connect { ssid, psk, hidden } => {
                self.nm_abandon();
                let attempt = match self.nm() {
                    Some(nm) => nm.connect_new(&ssid, psk.as_deref(), hidden),
                    None => Err(zbus::Error::Failure("no NetworkManager".into())),
                };
                self.nm_start(String::new(), ssid, true, attempt);
            }
            Command::ConnectSaved(id) => {
                self.nm_abandon();
                let ssid = self.saved_ssid(&id);
                let attempt = match self.nm() {
                    Some(nm) => nm.connect_saved(&id),
                    None => Err(zbus::Error::Failure("no NetworkManager".into())),
                };
                self.nm_start(id, ssid, false, attempt);
            }
            Command::Forget(id) => {
                let ssid = self.saved_ssid(&id);
                match self.nm().map(|nm| nm.delete(&id)) {
                    Some(Ok(())) => self.notice(tr!("Forgot {ssid}", ssid)),
                    r => {
                        tracing::warn!("Delete: {r:?}");
                        self.notice(tr!("Could not forget {ssid}", ssid));
                    }
                }
                self.nm_refresh_saved();
            }
            Command::Prefer(id) => {
                let ssid = self.saved_ssid(&id);
                let others: Vec<(String, i32)> = self
                    .saved
                    .iter()
                    .flatten()
                    .map(|s| (s.id.clone(), s.priority))
                    .collect();
                let done = self.nm().map(|nm| {
                    others.iter().try_for_each(|(n, priority)| {
                        let p = i32::from(*n == id);
                        if p == *priority {
                            Ok(())
                        } else {
                            nm.set_priority(n, p)
                        }
                    })
                });
                match done {
                    Some(Ok(())) => self.notice(tr!("{ssid} is now preferred", ssid)),
                    r => {
                        tracing::warn!("Update: {r:?}");
                        self.notice(tr!("Could not save the network list"));
                    }
                }
                self.nm_refresh_saved();
            }
            Command::SetWifi(on) => {
                self.nm_abandon();
                match self.nm().map(|nm| nm.set_enabled(on)) {
                    Some(Ok(())) => {}
                    r => {
                        tracing::warn!("Enable: {r:?}");
                        self.notice(tr!("Could not change Wi-Fi"));
                    }
                }
                if !on && std::mem::take(&mut self.nm.scan_waiting) {
                    self.send(Event::Scan(Vec::new()));
                }
                // The UI cleared its lists and status: send them again.
                self.saved = None;
                self.status = None;
            }
            Command::SetHotspot(_)
            | Command::SetService(..)
            | Command::SetAuth(..)
            | Command::SetVnc { .. } => {}
        }
    }

    fn nm_rescan(&mut self) {
        if let Some(nm) = self.nm() {
            nm.rescan();
        }
        self.scan_due = Some(Instant::now() + SCAN_TIME);
        self.nm.rescan_read = false;
    }

    /// Ends the connection in progress, if any, without a notice.
    fn nm_abandon(&mut self) {
        let Some(attempt) = self.pending.take().and_then(|p| p.attempt) else {
            return;
        };
        if let Some(nm) = self.nm() {
            nm.abandon(attempt);
        }
    }

    /// Keeps the connection NetworkManager started, or reports that it
    /// did not start.
    fn nm_start(
        &mut self,
        id: String,
        ssid: String,
        new: bool,
        attempt: zbus::Result<nm::Attempt>,
    ) {
        match attempt {
            Ok(attempt) => {
                self.pending = Some(Pending {
                    id,
                    ssid,
                    new,
                    previous: None,
                    since: Instant::now(),
                    attempt: Some(attempt),
                });
            }
            Err(e) => {
                tracing::warn!("activate: {e}");
                self.notice(tr!("Could not connect to {ssid}", ssid));
            }
        }
    }

    pub(super) fn poll_nm(&mut self, status: &mut Status) {
        let (enabled, device) = match self.nm() {
            Some(nm) => (nm.enabled(), nm.device()),
            None => (false, None),
        };
        status.wifi_enabled = enabled;
        if let Some(d) = device.filter(|d| enabled && d.available()) {
            let link = system_link();
            status.wifi = Wifi {
                up: true,
                state: d.wpa_state().to_owned(),
                ssid: link.ssid,
                ip: d.ip.clone(),
                rssi: link.rssi,
                ready: d.ready(),
            };
        }
        if status.wifi.up && std::mem::take(&mut self.nm.scan_waiting) {
            self.nm_rescan();
        }
        self.nm_check_pending();
        self.nm_refresh_saved();
    }

    /// Reports a connection that ended. A new network that did not
    /// connect loses the profile NetworkManager saved for it. A connection
    /// that takes longer than [`NM_CONNECT_TIMEOUT`] is stopped.
    fn nm_check_pending(&mut self) {
        let Some(p) = &self.pending else { return };
        let Some(attempt) = &p.attempt else { return };
        let late = p.since.elapsed() > NM_CONNECT_TIMEOUT;
        let outcome = match self.nm.conn.as_mut() {
            Some(nm) => nm.outcome(attempt),
            None => Some(nm::Outcome::Failed(0)),
        };
        let outcome = match outcome {
            Some(o) => o,
            None if late => nm::Outcome::Failed(0),
            None => return,
        };
        let Some(p) = self.pending.take() else { return };
        tracing::info!(?outcome, "connection");
        if outcome != nm::Outcome::Connected
            && let (Some(attempt), Some(nm)) = (p.attempt, self.nm.conn.as_ref())
        {
            nm.abandon(attempt);
        }
        let ssid = p.ssid;
        match outcome {
            nm::Outcome::Connected => self.notice(tr!("Connected to {ssid}", ssid)),
            nm::Outcome::BadPassword => {
                self.notice(tr!("Could not connect to {ssid}: check the password", ssid));
            }
            nm::Outcome::Failed(_) => self.notice(tr!("Could not connect to {ssid}", ssid)),
        }
    }

    fn nm_refresh_saved(&mut self) {
        let profiles = match self.nm().map(nm::Nm::profiles) {
            Some(Ok(p)) => p,
            r => {
                tracing::debug!("ListConnections: {r:?}");
                Vec::new()
            }
        };
        let mut saved: Vec<Saved> = profiles
            .into_iter()
            .map(|p| Saved {
                ssid: p.ssid,
                id: p.uuid,
                current: p.active,
                temp_disabled: false,
                priority: p.priority,
            })
            .collect();
        saved.sort_by_cached_key(|s| s.ssid.to_lowercase());
        if self.saved.as_ref() != Some(&saved) {
            self.saved = Some(saved.clone());
            self.send(Event::Saved(saved));
        }
    }
}

/// The Wi-Fi link where the system manages Wi-Fi by itself (NetworkManager
/// on the RG35XXSP), from `iw dev wlan0 link`.
fn system_link() -> Wifi {
    let out = Process::new("iw")
        .args(["dev", "wlan0", "link"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    out.map(|o| parse_iw_link(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// Reads `iw dev <dev> link`: "Connected to …" with `SSID:` and `signal:`
/// lines, or "Not connected.".
fn parse_iw_link(text: &str) -> Wifi {
    if !text.starts_with("Connected to") {
        return Wifi::default();
    }
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .map(str::trim)
    };
    Wifi {
        up: true,
        state: "COMPLETED".to_owned(),
        ssid: field("SSID:").unwrap_or_default().to_owned(),
        ip: String::new(),
        rssi: field("signal:")
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse().ok()),
        ready: false,
    }
}

#[cfg(test)]
mod iw_tests {
    use super::*;

    #[test]
    fn iw_link() {
        let w = parse_iw_link(
            "Connected to 60:b5:8d:b2:0d:b4 (on wlan0)\n\tSSID: Home net\n\tfreq: 2412\n\
             \tsignal: -54 dBm\n\ttx bitrate: 87.0 MBit/s\n",
        );
        assert!(w.connected());
        assert_eq!(w.ssid, "Home net");
        assert_eq!(w.rssi, Some(-54));
        assert!(!parse_iw_link("Not connected.\n").connected());
    }
}
