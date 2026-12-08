//! The updates of Kiln in Settings: the check by hand, the check once a day
//! while Wi-Fi is connected, and the install, after which Kiln starts again.
//! The work is in [`crate::net::update`].

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Action, App, Confirm, Dialog, Item, opts};
use crate::net::update::{Command, Event, Release, Updater, Version};
use crate::settings::Change;
use crate::{app::home, console::device, library::apps, library::games};

/// How long a check by itself waits before it tries again after a failure.
const AUTO_RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub(super) enum State {
    #[default]
    Idle,
    /// `manual` when the user asked: the answer then shows.
    Checking {
        manual: bool,
    },
    UpToDate,
    Available(Release),
    /// Bytes of the zip downloaded, out of its size.
    Downloading(Release, u64, u64),
}

pub(super) struct Updates {
    /// Started at the first check.
    updater: Option<Updater>,
    pub(super) state: State,
    /// The check by itself is done once it has reached GitHub, or once it
    /// found it was not due.
    auto_done: bool,
    /// After a check by itself failed, the next try is not before this.
    /// On the first connection the link can be up before it has an
    /// address or the clock is set, so the check fails and tries again.
    auto_retry_at: Option<Instant>,
    /// `update.json`: the time of the last check.
    state_file: PathBuf,
}

impl Updates {
    pub(super) fn new(app_dir: &std::path::Path) -> Self {
        let state_file = app_dir.join("update.json");
        let state = match crate::net::update::saved_release(&state_file, Version::current()) {
            Some(r) => State::Available(r),
            None => State::Idle,
        };
        Self {
            updater: None,
            state,
            auto_done: false,
            auto_retry_at: None,
            state_file,
        }
    }

    pub(super) fn available(&self) -> Option<&Release> {
        match &self.state {
            State::Available(r) => Some(r),
            _ => None,
        }
    }

    /// Kiln takes no keys while it downloads and installs an update, so
    /// that nothing makes it exit halfway.
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Downloading(..))
    }
}

impl App {
    /// The rows of the Updates section of Settings.
    pub(super) fn update_items(&self) -> Vec<Item> {
        let current = Version::current();
        let row = match &self.updates.state {
            State::Idle => Item::link(tr!("Check for updates"), Action::Update)
                .value(tr!("Kiln {version}", version = current)),
            State::Checking { .. } => {
                Item::link(tr!("Check for updates"), Action::Update).value(tr!("Checking…"))
            }
            State::UpToDate => {
                Item::link(tr!("Check for updates"), Action::Update).value(tr!("Up to date"))
            }
            State::Available(r) => Item::link(tr!("Update Kiln"), Action::Update)
                .value(tr!("{version} available", version = r.version)),
            State::Downloading(_, done, total) => {
                let share = if *total == 0 {
                    0.0
                } else {
                    *done as f32 / *total as f32
                };
                let value = if done >= total {
                    tr!("Installing…").to_owned()
                } else {
                    tr!("Downloading {percent}%", percent = (share * 100.0) as u32)
                };
                Item::link(tr!("Update Kiln"), Action::Update)
                    .value(value)
                    .progress(share)
            }
        };
        vec![
            Item::header(tr!("Updates")),
            row,
            Item::toggle(
                tr!("Check for updates automatically"),
                self.settings().update_check_on(),
                Action::UpdateCheck,
            ),
        ]
    }

    /// The "Check for updates" row: checks, or asks to install the update
    /// found.
    pub(super) fn activate_update(&mut self) {
        match self.updates.state.clone() {
            State::Checking { .. } | State::Downloading(..) => {}
            State::Available(r) => self.ask_update(r),
            State::Idle | State::UpToDate => {
                if !self.status.wifi.connected() {
                    self.toast(tr!("Connect to Wi-Fi first"));
                    return;
                }
                self.check_update(true);
            }
        }
    }

    pub(super) fn toggle_update_check(&mut self) {
        let on = !self.settings().update_check_on();
        if !self.change_setting(Change::UpdateCheck(on)) {
            self.toast(tr!("Could not save the settings"));
        }
    }

    /// Starts the update thread if it is not running. False if it cannot.
    fn start_updater(&mut self) -> bool {
        if self.updates.updater.is_some() {
            return true;
        }
        match Updater::spawn(self.paths.app_dir.clone(), self.net.waker()) {
            Ok(u) => {
                self.updates.updater = Some(u);
                true
            }
            Err(e) => {
                tracing::warn!("update thread: {e}");
                false
            }
        }
    }

    fn check_update(&mut self, manual: bool) {
        if !self.start_updater() {
            if manual {
                self.toast(tr!("Could not check for updates"));
            }
            return;
        }
        if let Some(u) = &self.updates.updater {
            u.send(Command::Check);
            self.updates.state = State::Checking { manual };
        }
    }

    /// The check by itself: once per start of Kiln with Wi-Fi connected, a
    /// day after the last one. A failed try is repeated every
    /// [`AUTO_RETRY`] until one reaches GitHub.
    pub(super) fn auto_check_update(&mut self) {
        let on = self.settings().update_check_on();
        let u = &mut self.updates;
        if u.auto_done || !on || !self.status.wifi.connected() || !matches!(u.state, State::Idle) {
            return;
        }
        if u.auto_retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        u.auto_retry_at = None;
        if crate::net::update::due(&u.state_file) {
            self.check_update(false);
        } else {
            u.auto_done = true;
        }
    }

    fn ask_update(&mut self, release: Release) {
        let size = device::format_size(release.size);
        self.dialog = Some(Dialog {
            title: tr!("Update Kiln to {version}?", version = release.version),
            text: tr!("Kiln downloads the update ({size}) and starts again.", size),
            options: opts(vec![
                (tr!("Later"), None),
                (tr!("Update"), Some(Confirm::InstallUpdate(release))),
            ]),
            selected: 0,
        });
    }

    pub(super) fn install_update(&mut self, release: Release) {
        if !self.status.wifi.connected() {
            self.toast(tr!("Connect to Wi-Fi first"));
            return;
        }
        if !self.start_updater() {
            self.toast(tr!("Could not install the update"));
            return;
        }
        let Some(u) = &self.updates.updater else {
            return;
        };
        u.send(Command::Install(release.clone()));
        let size = release.size;
        self.updates.state = State::Downloading(release, 0, size);
    }

    /// Handles the events of the update thread. Returns whether one came.
    pub(super) fn check_updates(&mut self) -> bool {
        let events = match &self.updates.updater {
            Some(u) => u.drain(),
            None => return false,
        };
        let any = !events.is_empty();
        for e in events {
            self.on_update_event(e);
        }
        any
    }

    fn on_update_event(&mut self, e: Event) {
        let manual = matches!(self.updates.state, State::Checking { manual: true });
        if let Event::Checked(Ok(_)) = e {
            self.updates.auto_done = true;
        }
        match e {
            Event::Checked(Ok(Some(release))) => {
                tracing::info!("Kiln {} is available", release.version);
                self.updates.state = State::Available(release.clone());
                if manual {
                    self.ask_update(release);
                } else {
                    self.toast(tr!(
                        "Kiln {version} is available in Settings",
                        version = release.version
                    ));
                }
            }
            Event::Checked(Ok(None)) => {
                self.updates.state = State::UpToDate;
                if manual {
                    self.toast(tr!("Kiln is up to date"));
                }
            }
            Event::Checked(Err(e)) => {
                tracing::warn!("update check: {e}");
                self.updates.state = State::Idle;
                if !manual {
                    self.updates.auto_retry_at = Some(Instant::now() + AUTO_RETRY);
                }
                if manual {
                    self.toast(tr!("Could not check for updates"));
                }
            }
            Event::Progress(done, total) => {
                if let State::Downloading(r, ..) = &self.updates.state {
                    self.updates.state = State::Downloading(r.clone(), done, total);
                }
            }
            Event::Installed(Ok(home_changed)) => {
                tracing::info!("update installed");
                if home_changed && home::enabled(&self.paths) {
                    self.remount_home();
                }
                self.restart();
            }
            Event::Installed(Err(e)) => {
                tracing::warn!("update: {e}");
                if let State::Downloading(r, ..) = &self.updates.state {
                    self.updates.state = State::Available(r.clone());
                }
                self.toast(tr!("Could not install the update"));
            }
        }
    }

    /// Mounts the new wrappers of `home/` in place of the old ones, and
    /// copies the new `startup.sh`.
    fn remount_home(&mut self) {
        let result = home::set_enabled(&self.paths, false)
            .and_then(|()| home::set_enabled(&self.paths, true));
        if let Err(e) = result {
            tracing::warn!("mounting the new wrappers: {e}");
        }
    }

    /// Exits with status 0, so that the new binary starts. In MainUI's
    /// place runtime.sh starts Kiln again by itself, and as the RG35XXSP's
    /// frontend dmenu_ln does. As an app, Kiln hands
    /// its own command to runtime.sh, as MainUI would.
    fn restart(&mut self) {
        self.toast(tr!("Kiln updated, starting again…"));
        if self.paths.main_interface() {
            self.save_pages();
        } else {
            let result = apps::App::load(&self.paths.app_dir)
                .ok_or_else(|| std::io::Error::other("no config.json"))
                .and_then(|app| games::hand_over(&self.paths, &app.command()));
            if let Err(e) = result {
                tracing::warn!("starting Kiln again: {e}");
            }
        }
        self.stop();
    }
}
