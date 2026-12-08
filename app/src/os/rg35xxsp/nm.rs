//! Wi-Fi through NetworkManager's D-Bus API, with the same operations as
//! the stock frontend.
//!
//! The stock `dmenu.bin` turns Wi-Fi on and off with `nmcli networking`,
//! connects with `nmcli dev wifi connect` and forgets a network with
//! `nmcli connection delete`. Kiln calls the D-Bus methods behind those
//! commands on the system bus. NetworkManager keeps the saved networks as
//! profiles in `/etc/NetworkManager/system-connections/` and runs DHCP by
//! itself. Kiln names a saved network by its profile's UUID.
//!
//! The result of a connection comes from the device's `StateChanged`
//! signal: a wrong password ends in state 120 (failed) with reason 7
//! (no secrets). The active connection ends in state 4 with reason 3 in
//! that case, which does not tell the failures apart. A thread reads the
//! device signals and passes them on through a channel.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Type, Value};
use zbus::{MatchRule, message};

use crate::console::wpa::Security;

/// The Wi-Fi interface. `wlan1` is a second interface that the firmware
/// does not use for networks.
pub const DEVICE: &str = "wlan0";

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
const IP4_IFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
const SETTINGS_IFACE: &str = "org.freedesktop.NetworkManager.Settings";
const CONNECTION_IFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const ACTIVE_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
/// The profile type of a Wi-Fi network.
const WIFI_TYPE: &str = "802-11-wireless";
/// A method call that gets no answer in this time fails.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// NetworkManager's device states.
const STATE_DISCONNECTED: u32 = 30;
const STATE_ACTIVATED: u32 = 100;
const STATE_FAILED: u32 = 120;
/// NetworkManager's device state reason for "Secrets were required, but
/// not provided".
const REASON_NO_SECRETS: u32 = 7;
/// The active connection's state once it is up.
const ACTIVE_ACTIVATED: u32 = 2;

/// Access point flags. A network with the privacy flag and no WPA flag
/// uses WEP.
const AP_PRIVACY: u32 = 0x1;
const KEY_MGMT_PSK: u32 = 0x100;
const KEY_MGMT_802_1X: u32 = 0x200;
const KEY_MGMT_SAE: u32 = 0x400;
const KEY_MGMT_OWE: u32 = 0x800;
const KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;

/// Settings of a profile, by setting and key, as `GetSettings` returns
/// them.
type Settings = HashMap<String, HashMap<String, OwnedValue>>;

/// A change of a device's state, from its `StateChanged` signal.
struct StateChange {
    device: String,
    state: u32,
    reason: u32,
}

/// The state of [`DEVICE`] and its IPv4 address.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// NetworkManager's device state: 20 is unavailable, 30 disconnected,
    /// 40 to 90 the steps of a connection, 100 connected.
    pub state: u32,
    /// The first address, empty when the device has none.
    pub ip: String,
}

impl Device {
    /// The name the Wi-Fi page knows from wpa_supplicant's `wpa_state`.
    pub fn wpa_state(&self) -> &'static str {
        match self.state {
            STATE_ACTIVATED => "COMPLETED",
            40..=90 => "ASSOCIATING",
            _ => "DISCONNECTED",
        }
    }

    /// The device can join a network: Wi-Fi is on and NetworkManager
    /// manages it.
    pub fn available(&self) -> bool {
        self.state >= STATE_DISCONNECTED
    }

    /// The network can carry requests. NetworkManager reports the device
    /// activated only after its IP configuration, and it sets the DNS with
    /// that configuration, so nothing else needs checking.
    pub fn ready(&self) -> bool {
        self.state == STATE_ACTIVATED
    }
}

/// A saved Wi-Fi network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub uuid: String,
    /// The network's SSID, or the profile name when the SSID is not text.
    pub ssid: String,
    pub priority: i32,
    /// The profile is active on [`DEVICE`].
    pub active: bool,
}

/// A network the last scan found. `signal` is NetworkManager's quality,
/// from 0 to 100.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    pub signal: i32,
    pub security: Security,
}

/// A connection that NetworkManager is bringing up.
#[derive(Debug)]
pub struct Attempt {
    /// The active connection object.
    active: OwnedObjectPath,
    /// The profile that this attempt added, deleted again on a failure.
    added: Option<OwnedObjectPath>,
}

/// How a connection ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Connected,
    /// The network asked for a password the device did not have.
    BadPassword,
    /// The device's state reason, or 0 when the attempt disappeared.
    Failed(u32),
}

/// A connection to NetworkManager on the system bus.
pub struct Nm {
    conn: Connection,
    /// The device's object path, looked up again when a call fails.
    device: Option<OwnedObjectPath>,
    changes: mpsc::Receiver<StateChange>,
}

impl Nm {
    /// Connects to the system bus and starts the thread that reads the
    /// devices' state changes.
    pub fn open() -> zbus::Result<Self> {
        let conn = zbus::blocking::connection::Builder::system()?
            .method_timeout(CALL_TIMEOUT)
            .build()?;
        let rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .sender(NM)?
            .interface(DEVICE_IFACE)?
            .member("StateChanged")?
            .build();
        let signals = MessageIterator::for_match_rule(rule, &conn, None)?;
        let (tx, changes) = mpsc::channel();
        std::thread::Builder::new()
            .name("nm-signals".into())
            .spawn(move || forward_changes(signals, &tx))
            .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        Ok(Self {
            conn,
            device: None,
            changes,
        })
    }

    fn call<B, R>(&self, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<R>
    where
        B: serde::Serialize + Type,
        R: serde::de::DeserializeOwned + Type,
    {
        let reply = self
            .conn
            .call_method(Some(NM), path, Some(iface), method, body)?;
        reply.body().deserialize()
    }

    fn get<T>(&self, path: &str, iface: &str, name: &str) -> zbus::Result<T>
    where
        T: TryFrom<OwnedValue>,
        T::Error: Into<zbus::zvariant::Error>,
    {
        let v: OwnedValue = self.call(path, PROPERTIES, "Get", &(iface, name))?;
        T::try_from(v).map_err(|e| zbus::Error::Variant(e.into()))
    }

    fn set(&self, path: &str, iface: &str, name: &str, value: Value<'_>) -> zbus::Result<()> {
        self.call(path, PROPERTIES, "Set", &(iface, name, value))
    }

    /// The object path of [`DEVICE`].
    fn device_path(&mut self) -> zbus::Result<OwnedObjectPath> {
        if let Some(p) = &self.device {
            return Ok(p.clone());
        }
        let p: OwnedObjectPath = self.call(NM_PATH, NM, "GetDeviceByIpIface", &(DEVICE,))?;
        self.device = Some(p.clone());
        Ok(p)
    }

    /// Whether networking and the Wi-Fi radio are both on.
    pub fn enabled(&self) -> bool {
        let on = |name| self.get::<bool>(NM_PATH, NM, name).unwrap_or(false);
        on("NetworkingEnabled") && on("WirelessEnabled")
    }

    /// Turns Wi-Fi on or off. The stock frontend runs `nmcli networking`,
    /// which is NetworkManager's `Enable`, and NetworkManager keeps the
    /// state across reboots.
    pub fn set_enabled(&self, on: bool) -> zbus::Result<()> {
        if on {
            self.set(NM_PATH, NM, "WirelessEnabled", Value::from(true))?;
        }
        self.call(NM_PATH, NM, "Enable", &(on,))
    }

    /// The state and address of [`DEVICE`].
    pub fn device(&mut self) -> Option<Device> {
        let path = self.device_path().ok()?;
        let state = match self.get::<u32>(&path, DEVICE_IFACE, "State") {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!("{path}: {e}");
                self.device = None;
                return None;
            }
        };
        let ip = self
            .get::<OwnedObjectPath>(&path, DEVICE_IFACE, "Ip4Config")
            .ok()
            .filter(|p| p.as_str() != "/")
            .and_then(|p| {
                self.get::<Vec<HashMap<String, OwnedValue>>>(&p, IP4_IFACE, "AddressData")
                    .ok()
            })
            .and_then(|data| {
                data.into_iter()
                    .find_map(|a| a.get("address")?.downcast_ref::<String>().ok())
            })
            .unwrap_or_default();
        Some(Device { state, ip })
    }

    /// The profile that is active on [`DEVICE`].
    fn active_profile(&mut self) -> Option<OwnedObjectPath> {
        let path = self.device_path().ok()?;
        let active: OwnedObjectPath = self.get(&path, DEVICE_IFACE, "ActiveConnection").ok()?;
        if active.as_str() == "/" {
            return None;
        }
        self.get(&active, ACTIVE_IFACE, "Connection").ok()
    }

    /// The saved Wi-Fi networks.
    pub fn profiles(&mut self) -> zbus::Result<Vec<Profile>> {
        let active = self.active_profile();
        let paths: Vec<OwnedObjectPath> =
            self.call(SETTINGS_PATH, SETTINGS_IFACE, "ListConnections", &())?;
        let mut out = Vec::new();
        for path in paths {
            // A profile deleted since the list was read fails here.
            let Ok(settings) =
                self.call::<_, Settings>(&path, CONNECTION_IFACE, "GetSettings", &())
            else {
                continue;
            };
            if let Some(mut p) = profile(&settings) {
                p.active = active.as_ref() == Some(&path);
                out.push(p);
            }
        }
        Ok(out)
    }

    /// The object path of the profile with `uuid`.
    fn profile_path(&self, uuid: &str) -> zbus::Result<OwnedObjectPath> {
        self.call(
            SETTINGS_PATH,
            SETTINGS_IFACE,
            "GetConnectionByUuid",
            &(uuid,),
        )
    }

    /// Asks the device for a new scan. NetworkManager refuses one right
    /// after another, and then the last results are still there.
    pub fn rescan(&mut self) {
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let r = self
            .device_path()
            .and_then(|p| self.call::<_, ()>(&p, WIRELESS_IFACE, "RequestScan", &(empty,)));
        if let Err(e) = r {
            tracing::debug!("RequestScan: {e}");
        }
    }

    /// The access points of the last scan, with their object paths.
    fn access_points(&mut self) -> Vec<(OwnedObjectPath, Network)> {
        let Ok(path) = self.device_path() else {
            return Vec::new();
        };
        let aps: Vec<OwnedObjectPath> =
            match self.call(&path, WIRELESS_IFACE, "GetAllAccessPoints", &()) {
                Ok(a) => a,
                Err(e) => {
                    tracing::debug!("GetAllAccessPoints: {e}");
                    return Vec::new();
                }
            };
        aps.into_iter()
            .filter_map(|ap| {
                let ssid: Vec<u8> = self.get(&ap, AP_IFACE, "Ssid").ok()?;
                let strength: u8 = self.get(&ap, AP_IFACE, "Strength").ok()?;
                let flag = |name| self.get::<u32>(&ap, AP_IFACE, name).unwrap_or(0);
                let security = security_of(flag("Flags"), flag("WpaFlags"), flag("RsnFlags"));
                let network = Network {
                    ssid: String::from_utf8_lossy(&ssid).into_owned(),
                    signal: i32::from(strength),
                    security,
                };
                Some((ap, network))
            })
            .collect()
    }

    pub fn networks(&mut self) -> Vec<Network> {
        self.access_points().into_iter().map(|(_, n)| n).collect()
    }

    /// Starts a connection to a new network and saves its profile.
    ///
    /// For a network of the last scan, the access point goes with the
    /// request, and NetworkManager fills in the key management from it as
    /// for `nmcli dev wifi connect`. A hidden network gets WPA-PSK.
    pub fn connect_new(
        &mut self,
        ssid: &str,
        psk: Option<&str>,
        hidden: bool,
    ) -> zbus::Result<Attempt> {
        let device = self.device_path()?;
        let ap = if hidden {
            None
        } else {
            self.access_points()
                .into_iter()
                .filter(|(_, n)| n.ssid == ssid)
                .max_by_key(|(_, n)| n.signal)
                .map(|(p, _)| p)
        };
        let settings = new_settings(ssid, psk, hidden, ap.is_some());
        let ap = ap.unwrap_or_else(|| root_path().into());
        self.drop_changes();
        let (added, active): (OwnedObjectPath, OwnedObjectPath) = self.call(
            NM_PATH,
            NM,
            "AddAndActivateConnection",
            &(settings, &device, &ap),
        )?;
        Ok(Attempt {
            active,
            added: Some(added),
        })
    }

    /// Starts a connection to a saved network.
    pub fn connect_saved(&mut self, uuid: &str) -> zbus::Result<Attempt> {
        let device = self.device_path()?;
        let profile = self.profile_path(uuid)?;
        self.drop_changes();
        let active: OwnedObjectPath = self.call(
            NM_PATH,
            NM,
            "ActivateConnection",
            &(&profile, &device, root_path()),
        )?;
        Ok(Attempt {
            active,
            added: None,
        })
    }

    /// Forgets the state changes from before an attempt.
    fn drop_changes(&self) {
        while self.changes.try_recv().is_ok() {}
    }

    /// How `attempt` ended, or `None` while it goes on.
    pub fn outcome(&mut self, attempt: &Attempt) -> Option<Outcome> {
        let device = self.device_path().ok()?;
        while let Ok(c) = self.changes.try_recv() {
            if c.device == device.as_str() && c.state == STATE_FAILED {
                return Some(if c.reason == REASON_NO_SECRETS {
                    Outcome::BadPassword
                } else {
                    Outcome::Failed(c.reason)
                });
            }
        }
        // The device also reaches 100 for the connection before this one,
        // so the attempt's own state decides.
        match self.get::<u32>(&attempt.active, ACTIVE_IFACE, "State") {
            Ok(ACTIVE_ACTIVATED) => Some(Outcome::Connected),
            Ok(_) => None,
            // NetworkManager removes the object of a connection that ended.
            Err(_) => Some(Outcome::Failed(0)),
        }
    }

    /// Ends an attempt that failed or took too long. A profile that the
    /// attempt added is deleted.
    pub fn abandon(&self, attempt: Attempt) {
        let _ = self.call::<_, ()>(NM_PATH, NM, "DeactivateConnection", &(&attempt.active,));
        if let Some(p) = attempt.added
            && let Err(e) = self.call::<_, ()>(&p, CONNECTION_IFACE, "Delete", &())
        {
            tracing::warn!("{p}: {e}");
        }
    }

    pub fn delete(&self, uuid: &str) -> zbus::Result<()> {
        let path = self.profile_path(uuid)?;
        self.call(&path, CONNECTION_IFACE, "Delete", &())
    }

    /// Sets the profile's autoconnect priority: NetworkManager joins the
    /// network with the highest one among those in range. `Update` keeps
    /// the profile's secrets when the new settings have none.
    pub fn set_priority(&self, uuid: &str, priority: i32) -> zbus::Result<()> {
        let path = self.profile_path(uuid)?;
        let mut settings: Settings = self.call(&path, CONNECTION_IFACE, "GetSettings", &())?;
        settings
            .entry("connection".into())
            .or_default()
            .insert("autoconnect-priority".into(), OwnedValue::from(priority));
        self.call(&path, CONNECTION_IFACE, "Update", &(settings,))
    }
}

fn root_path() -> ObjectPath<'static> {
    ObjectPath::from_static_str_unchecked("/")
}

/// Passes the devices' `StateChanged` signals to `tx` until the bus
/// connection or the receiver closes.
fn forward_changes(signals: MessageIterator, tx: &mpsc::Sender<StateChange>) {
    for msg in signals {
        let Ok(msg) = msg else { break };
        let header = msg.header();
        let Some(path) = header.path() else { continue };
        let Ok((state, _old, reason)) = msg.body().deserialize::<(u32, u32, u32)>() else {
            continue;
        };
        let change = StateChange {
            device: path.to_string(),
            state,
            reason,
        };
        if tx.send(change).is_err() {
            break;
        }
    }
}

/// The Wi-Fi network of a profile's settings, `None` for another type.
fn profile(settings: &Settings) -> Option<Profile> {
    let connection = settings.get("connection")?;
    let text = |key: &str| {
        connection
            .get(key)
            .and_then(|v| v.downcast_ref::<String>().ok())
    };
    if text("type").as_deref() != Some(WIFI_TYPE) {
        return None;
    }
    let ssid = settings
        .get(WIFI_TYPE)
        .and_then(|w| w.get("ssid"))
        .and_then(|v| Vec::<u8>::try_from(v.try_clone().ok()?).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| !s.is_empty());
    Some(Profile {
        uuid: text("uuid")?,
        ssid: ssid.or_else(|| text("id"))?,
        priority: connection
            .get("autoconnect-priority")
            .and_then(|v| v.downcast_ref::<i32>().ok())
            .unwrap_or(0),
        active: false,
    })
}

/// The settings for `AddAndActivateConnection`. With an access point
/// NetworkManager fills in the rest, as for `nmcli dev wifi connect`.
fn new_settings<'a>(
    ssid: &'a str,
    psk: Option<&'a str>,
    hidden: bool,
    with_ap: bool,
) -> HashMap<&'static str, HashMap<&'static str, Value<'a>>> {
    let mut settings = HashMap::new();
    let mut wifi = HashMap::from([("ssid", Value::from(ssid.as_bytes()))]);
    if hidden {
        wifi.insert("hidden", Value::from(true));
    }
    settings.insert(WIFI_TYPE, wifi);
    if !with_ap {
        settings.insert(
            "connection",
            HashMap::from([("type", Value::from(WIFI_TYPE)), ("id", Value::from(ssid))]),
        );
    }
    if let Some(psk) = psk {
        let mut security = HashMap::from([("psk", Value::from(psk))]);
        if !with_ap {
            security.insert("key-mgmt", Value::from("wpa-psk"));
        }
        settings.insert("802-11-wireless-security", security);
    }
    settings
}

/// Maps an access point's flags. NetworkManager picks the key management
/// by itself, so a password is enough for WPA3 too.
pub fn security_of(flags: u32, wpa: u32, rsn: u32) -> Security {
    let keys = wpa | rsn;
    if keys & (KEY_MGMT_802_1X | KEY_MGMT_EAP_SUITE_B_192) != 0 {
        Security::Other
    } else if keys & (KEY_MGMT_PSK | KEY_MGMT_SAE) != 0 {
        Security::Psk
    } else if keys & KEY_MGMT_OWE != 0 || flags & AP_PRIVACY != 0 {
        Security::Other
    } else {
        Security::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(state: u32) -> Device {
        Device {
            state,
            ip: String::new(),
        }
    }

    #[test]
    fn only_an_activated_device_is_ready() {
        assert!(device(100).ready());
        assert!(!device(90).ready(), "still configuring");
        assert!(!device(120).ready(), "failed");
    }

    #[test]
    fn device_state() {
        assert_eq!(device(100).wpa_state(), "COMPLETED");
        assert_eq!(device(50).wpa_state(), "ASSOCIATING");
        assert_eq!(device(30).wpa_state(), "DISCONNECTED");
        assert!(device(30).available());
        assert!(!device(20).available());
    }

    fn value(v: Value<'_>) -> OwnedValue {
        OwnedValue::try_from(v).expect("owned value")
    }

    fn settings(kind: &str, id: &str, ssid: &[u8], priority: Option<i32>) -> Settings {
        let mut connection = HashMap::from([
            ("type".to_owned(), value(Value::from(kind))),
            ("id".to_owned(), value(Value::from(id))),
            ("uuid".to_owned(), value(Value::from("u-1"))),
        ]);
        if let Some(p) = priority {
            connection.insert("autoconnect-priority".into(), OwnedValue::from(p));
        }
        let wifi = HashMap::from([("ssid".to_owned(), value(Value::from(ssid)))]);
        HashMap::from([
            ("connection".to_owned(), connection),
            (WIFI_TYPE.to_owned(), wifi),
        ])
    }

    #[test]
    fn wifi_profiles() {
        let p = profile(&settings(WIFI_TYPE, "Home", b"Home: 2", Some(5))).expect("wifi");
        assert_eq!(
            p,
            Profile {
                uuid: "u-1".into(),
                ssid: "Home: 2".into(),
                priority: 5,
                active: false,
            }
        );
        let p = profile(&settings(WIFI_TYPE, "Named", b"\xff\xfe", None)).expect("wifi");
        assert_eq!(p.ssid, "Named");
        assert_eq!(p.priority, 0);
        assert!(profile(&settings("802-3-ethernet", "Wired", b"", None)).is_none());
    }

    #[test]
    fn access_point_security() {
        assert_eq!(security_of(0, 0, 0), Security::Open);
        assert_eq!(security_of(1, 0, 0), Security::Other);
        assert_eq!(security_of(1, KEY_MGMT_PSK, KEY_MGMT_PSK), Security::Psk);
        assert_eq!(security_of(1, 0, KEY_MGMT_SAE), Security::Psk);
        assert_eq!(
            security_of(1, 0, KEY_MGMT_PSK | KEY_MGMT_802_1X),
            Security::Other
        );
        assert_eq!(security_of(0, 0, KEY_MGMT_OWE), Security::Other);
    }

    #[test]
    fn settings_for_a_new_network() {
        let s = new_settings("Café", Some("secret12"), false, true);
        assert_eq!(s[WIFI_TYPE]["ssid"], Value::from("Café".as_bytes()));
        assert!(!s.contains_key("connection"));
        assert!(!s["802-11-wireless-security"].contains_key("key-mgmt"));
        let s = new_settings("Hidden", Some("secret12"), true, false);
        assert_eq!(s[WIFI_TYPE]["hidden"], Value::from(true));
        assert_eq!(s["connection"]["id"], Value::from("Hidden"));
        assert_eq!(
            s["802-11-wireless-security"]["key-mgmt"],
            Value::from("wpa-psk")
        );
        assert!(!new_settings("Open", None, false, true).contains_key("802-11-wireless-security"));
    }
}
