//! Whether a wpa_supplicant link can carry requests. wpa_supplicant reports
//! COMPLETED once the association is done, before DHCP has given the
//! console an address and resolv.conf a name server. So the link is ready
//! when it has an address and a name resolves over it.
//!
//! NetworkManager needs none of this: it reports the device activated only
//! after its IP configuration, DNS included (`os/rg35xxsp/nm.rs`).

use std::net::ToSocketAddrs;
use std::time::{Duration, Instant};

use super::Wifi;

/// The name that is resolved. The clock and the update check both need
/// DNS, so this is the clock's server.
const DNS_HOST: &str = "pool.ntp.org";
/// Time between two probes after one failed.
const DNS_RETRY: Duration = Duration::from_secs(10);

/// The probe of one wpa_supplicant link, kept between polls.
#[derive(Debug, Default)]
pub struct Probe {
    /// The link name and address for which a probe succeeded. Kept until
    /// the link or its address changes, so the probe runs once per
    /// connection.
    ok_for: Option<(String, String)>,
    /// When the last probe failed.
    failed_at: Option<Instant>,
}

impl Probe {
    /// Sets `wifi.ready`. Without a link and an address there is nothing to
    /// resolve, so the probe is skipped and forgotten.
    pub fn check(&mut self, wifi: &mut Wifi) {
        if !wifi.connected() || wifi.ip.is_empty() {
            *self = Self::default();
            return;
        }
        let key = (wifi.ssid.clone(), wifi.ip.clone());
        if self.ok_for.as_ref() == Some(&key) {
            wifi.ready = true;
            return;
        }
        if self.failed_at.is_some_and(|t| t.elapsed() < DNS_RETRY) {
            return;
        }
        let resolves = (DNS_HOST, 123)
            .to_socket_addrs()
            .is_ok_and(|mut a| a.next().is_some());
        if resolves {
            tracing::info!("network ready: address {} and DNS", wifi.ip);
            self.ok_for = Some(key);
            self.failed_at = None;
            wifi.ready = true;
        } else {
            tracing::debug!("DNS probe of {DNS_HOST} failed");
            self.failed_at = Some(Instant::now());
        }
    }
}
