//! Background thread for slow or blocking work: battery and Wi-Fi status,
//! wpa_supplicant requests and Onion's network script, or NetworkManager
//! requests on the RG35XXSP (`net/networkmanager.rs`).
//!
//! The UI thread sends [`Command`]s. The thread answers with [`Event`]s and
//! signals a [`Waker`] so that the UI loop wakes up.
//!
//! Saved networks change only through wpa_supplicant (`SAVE_CONFIG`), never
//! by editing `wpa_supplicant.conf`. That needs Wi-Fi on, and it keeps every
//! network block that is already in the file.

use std::path::Path;
use std::process::{Command as Process, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use kiln_slintui::Waker;

use crate::console::services::{self, Service, Services};
use crate::console::wpa::{self, Ctrl, Security};
use crate::os::{CAPS, WifiControl};
use crate::paths::Paths;

#[cfg(feature = "rg35xxsp")]
mod networkmanager;
pub mod update;
#[cfg(feature = "miyoo")]
mod wpa_ready;

const POLL_EVERY: Duration = Duration::from_secs(5);
/// Status polling while a connection attempt is in progress.
const POLL_CONNECTING: Duration = Duration::from_secs(1);
/// On the stock Miyoo firmware, how long wpa_supplicant may stay
/// unreachable while Wi-Fi is on before Kiln starts it again.
#[cfg(feature = "miyoo")]
const WPA_RESTART_AFTER: Duration = Duration::from_secs(15);
/// A connection attempt fails after this long without reaching COMPLETED.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Time between SCAN and reading SCAN_RESULTS.
const SCAN_TIME: Duration = Duration::from_secs(4);
const DHCP_SCRIPT: &str = "/etc/init.d/udhcpc.script";
/// How long a VNC restart waits for the old server to exit.
const VNC_EXIT_WAIT: Duration = Duration::from_secs(1);

pub enum Command {
    Scan,
    /// Adds a network and connects to it. The network is saved only once
    /// the connection works.
    Connect {
        ssid: String,
        psk: Option<String>,
        hidden: bool,
    },
    /// Connects to a saved network, named by [`Saved::id`].
    ConnectSaved(String),
    Forget(String),
    Prefer(String),
    /// Turns Wi-Fi on or off. On Onion it runs the network check after the
    /// `wifi` key changed.
    SetWifi(bool),
    SetHotspot(bool),
    /// Turns a service on or off through Onion's network script.
    SetService(Service, bool),
    /// Turns a service's login on or off.
    SetAuth(Service, bool),
    /// Starts or stops the VNC server. `restart` stops a running server
    /// first, to apply a new framerate.
    SetVnc {
        on: bool,
        fps: u8,
        restart: bool,
    },
}

/// Leaves the passphrase out of the logs.
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::Scan => write!(f, "Scan"),
            Command::Connect { ssid, psk, hidden } => f
                .debug_struct("Connect")
                .field("ssid", ssid)
                .field("psk", &psk.as_ref().map(|_| "<hidden>"))
                .field("hidden", hidden)
                .finish(),
            Command::ConnectSaved(id) => write!(f, "ConnectSaved({id})"),
            Command::Forget(id) => write!(f, "Forget({id})"),
            Command::Prefer(id) => write!(f, "Prefer({id})"),
            Command::SetWifi(on) => write!(f, "SetWifi({on})"),
            Command::SetHotspot(on) => write!(f, "SetHotspot({on})"),
            Command::SetService(s, on) => write!(f, "SetService({s:?}, {on})"),
            Command::SetAuth(s, on) => write!(f, "SetAuth({s:?}, {on})"),
            Command::SetVnc { on, fps, restart } => {
                write!(f, "SetVnc(on: {on}, fps: {fps}, restart: {restart})")
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub battery: Option<u8>,
    pub charging: bool,
    pub wifi: Wifi,
    /// Wi-Fi is on, where the system keeps that state (NetworkManager).
    /// On Onion it is the `wifi` key of `system.json`, and this stays false.
    pub wifi_enabled: bool,
    pub hotspot: bool,
    pub services: Services,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wifi {
    /// wpa_supplicant answers on its control socket, or NetworkManager
    /// manages the device with Wi-Fi on.
    pub up: bool,
    pub state: String,
    pub ssid: String,
    pub ip: String,
    pub rssi: Option<i32>,
    /// The network can carry requests. The backend sets it: NetworkManager
    /// when the device is activated, wpa_supplicant once the console has an
    /// address and names resolve (`wpa_ready`, in the Miyoo build). The
    /// automatic tasks wait for this, not for [`Wifi::connected`], which is
    /// true before DHCP has finished.
    pub ready: bool,
}

impl Wifi {
    /// The link is up (wpa_supplicant reports COMPLETED or NetworkManager
    /// reports the device connected). It can still lack an address.
    pub fn connected(&self) -> bool {
        self.up && self.state == "COMPLETED"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// wpa_supplicant's network id, or NetworkManager's profile UUID.
    pub id: String,
    pub ssid: String,
    pub current: bool,
    pub temp_disabled: bool,
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub ssid: String,
    /// dBm from wpa_supplicant, a quality from 0 to 100 from
    /// NetworkManager.
    pub signal: i32,
    pub security: Security,
}

#[derive(Debug)]
pub enum Event {
    Status(Status),
    Saved(Vec<Saved>),
    Scan(Vec<Available>),
    Notice(String),
}

pub struct NetHandle {
    tx: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    waker: Arc<Waker>,
}

impl NetHandle {
    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }

    /// Lets other threads wake the UI loop.
    pub fn waker(&self) -> Arc<Waker> {
        self.waker.clone()
    }

    pub fn wake_fd(&self) -> std::os::fd::RawFd {
        self.waker.fd()
    }

    pub fn drain(&self) -> Vec<Event> {
        self.waker.reset();
        self.events.try_iter().collect()
    }
}

pub fn spawn(paths: Paths) -> anyhow::Result<NetHandle> {
    wpa::remove_stale_sockets();
    let waker = Arc::new(Waker::new()?);
    let (tx, rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let thread_waker = waker.clone();
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            Worker {
                paths,
                tx: ev_tx,
                waker: thread_waker,
                ctrl: None,
                status: None,
                saved: None,
                pending: None,
                #[cfg(feature = "rg35xxsp")]
                nm: networkmanager::State::default(),
                scan_due: None,
                clock_tried: false,
                #[cfg(feature = "miyoo")]
                wpa_ready: wpa_ready::Probe::default(),
                #[cfg(feature = "miyoo")]
                wifi_wanted: false,
                #[cfg(feature = "miyoo")]
                wpa_down_since: None,
            }
            .run(rx)
        })?;
    Ok(NetHandle {
        tx,
        events: ev_rx,
        waker,
    })
}

struct Pending {
    /// The network's id, empty for a new network on NetworkManager.
    id: String,
    ssid: String,
    /// This attempt added the network, so a failure removes it again.
    new: bool,
    /// Network connected before the attempt.
    previous: Option<String>,
    since: Instant,
    /// The connection that NetworkManager brings up.
    #[cfg(feature = "rg35xxsp")]
    attempt: Option<crate::os::rg35xxsp::nm::Attempt>,
}

struct Worker {
    paths: Paths,
    tx: mpsc::Sender<Event>,
    waker: Arc<Waker>,
    ctrl: Option<Ctrl>,
    status: Option<Status>,
    saved: Option<Vec<Saved>>,
    pending: Option<Pending>,
    /// The connection to NetworkManager and what goes with it.
    #[cfg(feature = "rg35xxsp")]
    nm: networkmanager::State,
    scan_due: Option<Instant>,
    /// The clock was checked against NTP once Wi-Fi connected.
    clock_tried: bool,
    /// Readiness of the wpa_supplicant link (see `wpa_ready`).
    #[cfg(feature = "miyoo")]
    wpa_ready: wpa_ready::Probe,
    /// Wi-Fi should be on: the last [`Command::SetWifi`]. Kiln sends one at
    /// start when the stock firmware's `wifi` key is on.
    #[cfg(feature = "miyoo")]
    wifi_wanted: bool,
    /// Since when wpa_supplicant does not answer while Wi-Fi should be on.
    #[cfg(feature = "miyoo")]
    wpa_down_since: Option<Instant>,
}

impl Worker {
    fn run(mut self, rx: mpsc::Receiver<Command>) {
        let mut next_poll = Instant::now();
        loop {
            let mut due = next_poll;
            if let Some(scan) = self.scan_due {
                due = due.min(scan);
            }
            match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(cmd) => {
                    self.handle(cmd);
                    // Show the effect of the command right away.
                    next_poll = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if self.scan_due.is_some_and(|d| d <= Instant::now()) {
                self.scan_due = None;
                self.read_scan();
            }
            if next_poll <= Instant::now() {
                self.poll();
                let every = if self.pending.is_some() {
                    POLL_CONNECTING
                } else {
                    POLL_EVERY
                };
                next_poll = Instant::now() + every;
            }
        }
    }

    fn send(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            self.waker.notify();
        }
    }

    fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        tracing::info!("notice: {text}");
        self.send(Event::Notice(text));
    }

    /// The control socket, reopened when wpa_supplicant restarted.
    fn ctrl(&mut self) -> Option<&Ctrl> {
        if self.ctrl.is_none() {
            self.ctrl = Ctrl::open(Path::new(wpa::SOCKET))
                .inspect_err(|e| tracing::debug!("{}: {e}", wpa::SOCKET))
                .ok();
        }
        self.ctrl.as_ref()
    }

    /// Runs `f` on the control socket; drops the socket if a request fails.
    fn with_ctrl<T>(&mut self, f: impl FnOnce(&Ctrl) -> std::io::Result<T>) -> Option<T> {
        let ctrl = self.ctrl()?;
        match f(ctrl) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("wpa_supplicant: {e}");
                self.ctrl = None;
                None
            }
        }
    }

    fn handle(&mut self, cmd: Command) {
        tracing::info!(?cmd, "net");
        if CAPS.wifi == WifiControl::None {
            // Settings has no Wi-Fi rows. A scan still gets its answer.
            if matches!(cmd, Command::Scan) {
                self.send(Event::Scan(Vec::new()));
            }
            return;
        }
        #[cfg(feature = "rg35xxsp")]
        if CAPS.wifi == WifiControl::NetworkManager {
            self.handle_nm(cmd);
            return;
        }
        match cmd {
            Command::Scan => {
                if self.with_ctrl(|c| c.request("SCAN")).is_some() {
                    self.scan_due = Some(Instant::now() + SCAN_TIME);
                } else {
                    self.send(Event::Scan(Vec::new()));
                }
            }
            Command::Connect { ssid, psk, hidden } => self.connect_new(ssid, psk, hidden),
            Command::ConnectSaved(id) => {
                let ssid = self.saved_ssid(&id);
                let previous = self.connected_id();
                if previous.as_ref() == Some(&id) {
                    self.notice(tr!("Already connected to {ssid}", ssid));
                } else if self
                    .with_ctrl(|c| c.ok(&format!("SELECT_NETWORK {id}")))
                    .is_some()
                {
                    self.pending = Some(Pending {
                        id,
                        ssid,
                        new: false,
                        previous,
                        since: Instant::now(),
                        #[cfg(feature = "rg35xxsp")]
                        attempt: None,
                    });
                } else {
                    self.notice(tr!("Could not reach wpa_supplicant"));
                }
            }
            Command::Forget(id) => {
                let ssid = self.saved_ssid(&id);
                let done = self.with_ctrl(|c| {
                    c.ok(&format!("REMOVE_NETWORK {id}"))?;
                    c.ok("SAVE_CONFIG")
                });
                match done {
                    Some(()) => self.notice(tr!("Forgot {ssid}", ssid)),
                    None => self.notice(tr!("Could not forget {ssid}", ssid)),
                }
                self.refresh_saved();
            }
            Command::Prefer(id) => {
                let ids: Vec<String> = self.saved.iter().flatten().map(|s| s.id.clone()).collect();
                let ssid = self.saved_ssid(&id);
                let done = self.with_ctrl(|c| {
                    for n in &ids {
                        let p = i32::from(*n == id);
                        c.ok(&format!("SET_NETWORK {n} priority {p}"))?;
                    }
                    c.ok("SAVE_CONFIG")
                });
                match done {
                    Some(()) => self.notice(tr!("{ssid} is now preferred", ssid)),
                    None => self.notice(tr!("Could not save the network list")),
                }
                self.refresh_saved();
            }
            Command::SetWifi(on) => {
                self.ctrl = None;
                self.pending = None;
                #[cfg(feature = "miyoo")]
                if CAPS.wifi == WifiControl::Stock {
                    self.wifi_wanted = on;
                    self.wpa_down_since = None;
                    crate::os::miyoo::stock::set_wifi(on);
                    return;
                }
                let _ = on;
                self.run_script(&["check"]);
                self.ctrl = None;
            }
            Command::SetHotspot(on) => {
                self.set_flag(".hotspotState", on);
                self.run_script(&["hotspot", "toggle"]);
                self.ctrl = None;
            }
            Command::SetService(service, on) => {
                self.set_flag(service.flag(), on);
                self.run_script(&[service.script_name(), "toggle"]);
            }
            Command::SetAuth(service, on) => {
                if let Some(flag) = service.auth_flag() {
                    self.set_flag(flag, on);
                    self.run_script(&[service.script_name(), "authed"]);
                }
            }
            Command::SetVnc { on, fps, restart } => {
                self.set_flag(services::VNC_FLAG, on);
                if !on || restart {
                    stop_vnc();
                }
                if on && !is_running("vncserver") {
                    self.start_vnc(fps);
                }
            }
        }
    }

    fn saved_ssid(&self, id: &str) -> String {
        self.saved
            .iter()
            .flatten()
            .find(|s| s.id == id)
            .map(|s| s.ssid.clone())
            .unwrap_or_else(|| tr!("network {id}", id))
    }

    /// The network wpa_supplicant is connected to.
    fn connected_id(&mut self) -> Option<String> {
        let s = self.with_ctrl(|c| Ok(wpa::parse_kv(&c.request("STATUS")?)))?;
        if s.get("wpa_state").map(String::as_str) == Some("COMPLETED") {
            s.get("id").cloned()
        } else {
            None
        }
    }

    fn connect_new(&mut self, ssid: String, psk: Option<String>, hidden: bool) {
        let previous = self.connected_id();
        let Some(id) = self.with_ctrl(|c| {
            c.request("ADD_NETWORK")?
                .trim()
                .parse::<u32>()
                .map_err(|_| std::io::Error::other("ADD_NETWORK failed"))
        }) else {
            self.notice(tr!("Could not reach wpa_supplicant"));
            return;
        };
        let configured = self.with_ctrl(|c| {
            c.ok(&format!("SET_NETWORK {id} ssid {}", wpa::hex(&ssid)))?;
            match &psk {
                // wpa_supplicant reads a quoted value up to the last quote,
                // so quotes inside the passphrase need no escaping.
                Some(p) => c.ok(&format!("SET_NETWORK {id} psk \"{p}\""))?,
                None => c.ok(&format!("SET_NETWORK {id} key_mgmt NONE"))?,
            }
            if hidden {
                c.ok(&format!("SET_NETWORK {id} scan_ssid 1"))?;
            }
            c.ok(&format!("SELECT_NETWORK {id}"))
        });
        tracing::info!(id, ok = configured.is_some(), "network added");
        if configured.is_some() {
            self.pending = Some(Pending {
                id: id.to_string(),
                ssid,
                new: true,
                previous,
                since: Instant::now(),
                #[cfg(feature = "rg35xxsp")]
                attempt: None,
            });
        } else {
            self.with_ctrl(|c| {
                c.ok(&format!("REMOVE_NETWORK {id}"))?;
                c.ok("ENABLE_NETWORK all")
            });
            self.notice(tr!("Could not set up {ssid}", ssid));
        }
    }

    fn poll(&mut self) {
        let (battery, charging) = self.power();
        let mut status = Status {
            battery,
            charging,
            hotspot: CAPS.wifi == WifiControl::Onion && self.paths.hotspot_flag.exists(),
            services: Services::read(&self.paths.config_dir),
            wifi: Wifi::default(),
            wifi_enabled: false,
        };
        #[cfg(feature = "rg35xxsp")]
        if CAPS.wifi == WifiControl::NetworkManager {
            self.poll_nm(&mut status);
            self.check_clock(&status.wifi);
            if self.status.as_ref() != Some(&status) {
                self.status = Some(status.clone());
                self.send(Event::Status(status.clone()));
            }
            return;
        }
        let wpa_status = self.with_ctrl(|c| {
            let s = wpa::parse_kv(&c.request("STATUS")?);
            let rssi = c
                .request("SIGNAL_POLL")
                .ok()
                .and_then(|r| wpa::parse_kv(&r).get("RSSI")?.parse().ok());
            Ok((s, rssi))
        });
        #[cfg(feature = "miyoo")]
        self.watch_wpa(wpa_status.is_some());
        if let Some((s, rssi)) = wpa_status {
            let get = |k: &str| s.get(k).cloned().unwrap_or_default();
            status.wifi = Wifi {
                up: true,
                state: get("wpa_state"),
                ssid: wpa::decode(&get("ssid")),
                ip: get("ip_address"),
                rssi,
                ready: false,
            };
            self.refresh_saved();
            self.check_pending(&status.wifi, s.get("id").cloned());
        } else {
            self.refresh_saved();
            if let Some(p) = self.pending.take() {
                self.notice(tr!("Could not connect to {ssid}", ssid = p.ssid));
            }
        }
        // Before the status: the Game sync that a connection starts must
        // not upload with a clock that still reads a year before 2026. The
        // query costs at most a few seconds, once per boot.
        #[cfg(feature = "miyoo")]
        self.wpa_ready.check(&mut status.wifi);
        self.check_clock(&status.wifi);
        if self.status.as_ref() != Some(&status) {
            self.status = Some(status.clone());
            self.send(Event::Status(status.clone()));
        }
    }

    fn check_pending(&mut self, wifi: &Wifi, current_id: Option<String>) {
        let Some(p) = &self.pending else { return };
        if wifi.state == "COMPLETED" && current_id.as_ref() == Some(&p.id) {
            let ssid = p.ssid.clone();
            let changed = p.previous.as_ref() != Some(&p.id);
            self.pending = None;
            // SELECT_NETWORK disabled every other network. Enable them again
            // before saving, or SAVE_CONFIG writes them as disabled.
            let saved = self.with_ctrl(|c| {
                c.ok("ENABLE_NETWORK all")?;
                c.ok("SAVE_CONFIG")
            });
            if changed {
                self.restart_dhcp();
            }
            self.refresh_saved();
            match saved {
                Some(()) => self.notice(tr!("Connected to {ssid}", ssid)),
                None => self.notice(tr!("Connected to {ssid}, but could not save it", ssid)),
            }
            return;
        }
        // wpa_supplicant marks the network TEMP-DISABLED after failed
        // handshakes, so there is no need to wait for the timeout.
        let rejected = self
            .saved
            .iter()
            .flatten()
            .any(|s| s.id == p.id && s.temp_disabled);
        if rejected || p.since.elapsed() > CONNECT_TIMEOUT {
            let (id, new, ssid) = (p.id.clone(), p.new, p.ssid.clone());
            self.pending = None;
            self.with_ctrl(|c| {
                if new {
                    c.ok(&format!("REMOVE_NETWORK {id}"))?;
                }
                c.ok("ENABLE_NETWORK all")
            });
            self.refresh_saved();
            if rejected {
                self.notice(tr!("Could not connect to {ssid}: check the password", ssid));
            } else {
                self.notice(tr!("Could not connect to {ssid}", ssid));
            }
        }
    }

    fn refresh_saved(&mut self) {
        let saved = self.with_ctrl(|c| {
            let listed = wpa::parse_list_networks(&c.request("LIST_NETWORKS")?);
            Ok(listed
                .into_iter()
                .map(|n| Saved {
                    priority: c
                        .request(&format!("GET_NETWORK {} priority", n.id))
                        .ok()
                        .and_then(|p| p.trim().parse().ok())
                        .unwrap_or(0),
                    id: n.id.to_string(),
                    ssid: n.ssid,
                    current: n.current,
                    temp_disabled: n.temp_disabled,
                })
                .collect::<Vec<_>>())
        });
        let saved = saved.unwrap_or_default();
        if self.saved.as_ref() != Some(&saved) {
            self.saved = Some(saved.clone());
            self.send(Event::Saved(saved));
        }
    }

    fn read_scan(&mut self) {
        #[cfg(feature = "rg35xxsp")]
        if CAPS.wifi == WifiControl::NetworkManager {
            self.nm_read_scan();
            return;
        }
        let results = self
            .with_ctrl(|c| c.request("SCAN_RESULTS"))
            .map(|r| wpa::parse_scan_results(&r))
            .unwrap_or_default()
            .into_iter()
            .map(|r| Available {
                security: wpa::security(&r.flags),
                ssid: r.ssid,
                signal: r.signal,
            })
            .collect();
        self.send(Event::Scan(merge_scan(results)));
    }

    /// On the stock Miyoo firmware nothing else restarts wpa_supplicant when
    /// it stops, or loads the driver again. While Wi-Fi should be on and
    /// wpa_supplicant does not answer for [`WPA_RESTART_AFTER`], Kiln runs
    /// the steps that turn Wi-Fi on, which start only what is missing.
    #[cfg(feature = "miyoo")]
    fn watch_wpa(&mut self, answers: bool) {
        if CAPS.wifi != WifiControl::Stock || !self.wifi_wanted || answers {
            self.wpa_down_since = None;
            return;
        }
        let since = *self.wpa_down_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= WPA_RESTART_AFTER {
            tracing::warn!("wpa_supplicant does not answer: starting Wi-Fi again");
            self.ctrl = None;
            crate::os::miyoo::stock::set_wifi(true);
            self.wpa_down_since = Some(Instant::now());
        }
    }

    /// Sets the clock from NTP the first time the network is ready after
    /// the console booted (see [`crate::console::clock`]).
    fn check_clock(&mut self, wifi: &Wifi) {
        if !wifi.ready || self.clock_tried || crate::console::clock::set_this_boot() {
            return;
        }
        self.clock_tried = true;
        match crate::console::clock::sync() {
            Ok(t) => tracing::info!("clock set from NTP: {t}"),
            Err(e) => tracing::warn!("clock: {e}"),
        }
    }

    /// The battery level and whether it charges. The level comes from
    /// [`Paths::battery`], which Onion's batmon and the RG35XXSP's driver
    /// write, else from `axp_test` on the Miyoo: the stock firmware has no
    /// batmon, and Onion's has not written its file yet at boot.
    fn power(&self) -> (Option<u8>, bool) {
        let battery = std::fs::read_to_string(&self.paths.battery)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        if let Some(file) = &self.paths.charge_status {
            let charging = std::fs::read_to_string(file).is_ok_and(|s| s.trim() == "Charging");
            return (battery, charging);
        }
        let axp = Process::new(&self.paths.axp_test)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok());
        let get = |key: &str| axp.as_ref().and_then(|v| v.get(key)?.as_i64());
        let battery = battery.or_else(|| get("battery").and_then(|b| u8::try_from(b).ok()));
        (battery, get("charging") == Some(3))
    }

    fn set_flag(&self, key: &str, on: bool) {
        if let Err(e) = services::set_flag(&self.paths.config_dir, key, on) {
            tracing::warn!("{key}: {e}");
        }
    }

    /// Starts the VNC server the way Tweaks does, through a shell that puts
    /// it in the background. Kiln waits for that shell, so the server is
    /// not its child and does not hold Kiln's open files.
    fn start_vnc(&self, fps: u8) {
        let cmd = format!(
            "{} -k /dev/input/event0 -F {fps} -r 180 > /dev/null 2>&1 &",
            self.paths.vncserver.display()
        );
        let r = Process::new("/bin/sh")
            .args(["-c", &cmd])
            .env_remove("LD_PRELOAD")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(e) = r {
            tracing::warn!("vncserver: {e}");
        }
    }

    /// Runs Onion's network script and waits for it. wpa_supplicant and
    /// udhcpc started from here must not inherit MainUI's LD_PRELOAD.
    fn run_script(&self, args: &[&str]) {
        let r = Process::new("/bin/sh")
            .arg(&self.paths.network_script)
            .args(args)
            .env_remove("LD_PRELOAD")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(e) = r {
            tracing::warn!("{}: {e}", self.paths.network_script.display());
        }
    }

    /// Asks for an address on the network just joined, because the running
    /// udhcpc may still hold the lease of the previous one.
    fn restart_dhcp(&self) {
        let _ = Process::new("killall")
            .args(["-9", "udhcpc"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // A shell puts udhcpc in the background and exits, so udhcpc is not
        // Kiln's child and does not stay a zombie when it exits.
        let r = Process::new("/bin/sh")
            .args([
                "-c",
                &format!("udhcpc -i wlan0 -s {DHCP_SCRIPT} > /dev/null 2>&1 &"),
            ])
            .env_remove("LD_PRELOAD")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(e) = r {
            tracing::warn!("udhcpc: {e}");
        }
    }
}

fn is_running(name: &str) -> bool {
    Process::new("pgrep")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Stops the VNC server and waits for it to exit, so that a restart does
/// not find the old process still running.
fn stop_vnc() {
    if !is_running("vncserver") {
        return;
    }
    let _ = Process::new("killall")
        .args(["-9", "vncserver"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let since = Instant::now();
    while is_running("vncserver") && since.elapsed() < VNC_EXIT_WAIT {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One entry per SSID with its strongest signal, strongest first. Hidden
/// networks (empty SSID) are left out.
pub fn merge_scan(results: Vec<Available>) -> Vec<Available> {
    let mut out: Vec<Available> = Vec::new();
    for r in results {
        if r.ssid.is_empty() {
            continue;
        }
        match out.iter_mut().find(|a| a.ssid == r.ssid) {
            Some(a) if a.signal >= r.signal => {}
            Some(a) => *a = r,
            None => out.push(r),
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.signal));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_strongest() {
        let r = |ssid: &str, signal, flags: &str| Available {
            signal,
            security: wpa::security(flags),
            ssid: ssid.into(),
        };
        let v = merge_scan(vec![
            r("A", -80, "[ESS]"),
            r("", -40, "[ESS]"),
            r("B", -60, "[WPA2-PSK-CCMP]"),
            r("A", -50, "[WPA2-PSK-CCMP]"),
        ]);
        assert_eq!(
            v,
            vec![
                Available {
                    ssid: "A".into(),
                    signal: -50,
                    security: Security::Psk
                },
                Available {
                    ssid: "B".into(),
                    signal: -60,
                    security: Security::Psk
                },
            ]
        );
    }
}
