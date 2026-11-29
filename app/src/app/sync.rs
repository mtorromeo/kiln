//! Save sync in the app: the Sync tab of Settings, the scan at start, the
//! Game sync before a game starts, the Sync window, and "Delete
//! savestates" in a game's SELECT menu. The work is in
//! [`crate::library::sync`].
//!
//! A Sync runs only with Wi-Fi connected, and never turns Wi-Fi on. The
//! games the scan at start finds wait for the first status of the network:
//! connected, they get a Game sync; not connected, they wait for the next
//! start. A Sync has no time limit. Its window shows which game it is at,
//! and stops it on request.

use std::borrow::Cow;

use super::osk::Osk;
use super::{Action, App, Confirm, Dialog, Item, Typing, opts};
use crate::finder::model::credentials::{self, Credentials};
use crate::library::games::Rom;
use crate::library::savestates;
use crate::library::sync::layout::{self, Game};
use crate::library::sync::thread::{Event, Options, Report, SetAside, SyncHandle};
use crate::os::CAPS;
use crate::settings::Change;

/// The Sync on screen.
enum Window {
    /// The Game sync of the games the scan at start found.
    Start,
    /// The Game sync before `Rom` starts.
    Launch(Rom),
    /// "Delete savestates" of the game `String`, on the storage too.
    DeleteStates(String),
}

#[derive(Default)]
pub(super) struct SaveSync {
    /// Started at the first Sync.
    handle: Option<SyncHandle>,
    /// The games the scan found, while the network's first status has not
    /// come.
    pending: Vec<Game>,
    /// The network's first status came.
    status_seen: bool,
    window: Option<Window>,
    /// The number of the Sync on screen. Events of any other Sync are
    /// left over from one that was stopped, and are ignored.
    seq: u64,
}

impl App {
    /// Names the console once, and starts the scan when a Sync storage is
    /// set.
    pub(super) fn init_sync(&mut self) {
        if !CAPS.save_sync {
            return;
        }
        if self.settings().console_name().is_empty() {
            let name = format!("{} {:04x}", crate::os::model(), random_u16());
            self.change_setting(Change::ConsoleName(name));
        }
        self.scan_storage();
    }

    /// Starts the scan of the Sync storage, when save sync has one.
    fn scan_storage(&mut self) {
        if let Some(options) = self.sync_options() {
            self.sync_handle().inspect(|h| h.scan(&options));
        }
    }

    /// The settings of a Sync, `None` while save sync is off.
    fn sync_options(&self) -> Option<Options> {
        if !CAPS.save_sync {
            return None;
        }
        let prefs = self.settings();
        Some(Options {
            url: prefs.sync_storage()?.to_owned(),
            console: prefs.console_name().to_owned(),
            states: prefs.sync_states_on(),
        })
    }

    fn sync_handle(&mut self) -> Option<&mut SyncHandle> {
        if self.sync.handle.is_none() {
            match SyncHandle::spawn(self.paths.clone(), self.net.waker()) {
                Ok(h) => self.sync.handle = Some(h),
                Err(e) => tracing::warn!("sync thread: {e}"),
            }
        }
        self.sync.handle.as_mut()
    }

    /// The network sent a status.
    pub(super) fn on_sync_status(&mut self) {
        if !self.sync.status_seen {
            self.sync.status_seen = true;
            let games = std::mem::take(&mut self.sync.pending);
            self.sync_found(games);
        }
    }

    /// The scan's games get their Game sync if Wi-Fi is connected.
    fn sync_found(&mut self, games: Vec<Game>) {
        if games.is_empty() || self.sync.window.is_some() || !self.status.wifi.connected() {
            return;
        }
        let Some(options) = self.sync_options() else {
            return;
        };
        let Some(seq) = self.sync_handle().map(|h| h.sync(&options, games)) else {
            return;
        };
        self.sync.seq = seq;
        self.sync.window = Some(Window::Start);
        self.show_sync_window(tr!("Connecting to the Sync storage…"));
    }

    /// The Game sync of `rom` before it starts. False when there is none
    /// to do, and the game can start now.
    pub(super) fn sync_before_launch(&mut self, rom: &Rom) -> bool {
        if !self.status.wifi.connected() {
            return false;
        }
        let Some(options) = self.sync_options() else {
            return false;
        };
        let Some(h) = self.sync_handle() else {
            return false;
        };
        // Every other Sync stops. The record keeps what they did.
        h.stop();
        let seq = h.sync(&options, vec![Game::of(rom)]);
        self.sync.seq = seq;
        self.sync.window = Some(Window::Launch(rom.clone()));
        self.show_sync_window(tr!("Connecting to the Sync storage…"));
        true
    }

    fn show_sync_window(&mut self, text: impl Into<String>) {
        let options = match &self.sync.window {
            Some(Window::Launch(rom)) => vec![
                (
                    tr!("Start without sync").into(),
                    Some(Confirm::PlayUnsynced(rom.clone())),
                ),
                (tr!("Cancel").into(), Some(Confirm::StopSync)),
            ],
            Some(Window::Start | Window::DeleteStates(_)) => {
                vec![(tr!("Stop").into(), Some(Confirm::StopSync))]
            }
            None => return,
        };
        let selected = self.dialog.as_ref().map_or(0, |d| d.selected);
        self.dialog = Some(Dialog {
            title: tr!("Save sync").into(),
            text: text.into(),
            options,
            selected,
        });
    }

    /// Stops the Sync on screen.
    pub(super) fn stop_sync(&mut self) {
        self.sync.window = None;
        if let Some(h) = &self.sync.handle {
            h.stop();
        }
    }

    /// Reads the Sync thread's events: whether the screen changes, and the
    /// game to start now that its Game sync is over.
    pub(super) fn check_sync(&mut self) -> (bool, Option<Rom>) {
        // B closed the window: the Sync stops, and the game does not start.
        if self.sync.window.is_some() && self.dialog.is_none() {
            self.stop_sync();
        }
        let events = self.sync.handle.as_ref().map(SyncHandle::drain);
        let events = events.unwrap_or_default();
        let changed = !events.is_empty();
        let mut start = None;
        for e in events {
            match e {
                Event::Changed(games) if self.sync.status_seen => self.sync_found(games),
                Event::Changed(games) => self.sync.pending = games,
                Event::Progress { seq, .. } if seq != self.sync.seq => {}
                Event::Progress { .. }
                    if matches!(self.sync.window, Some(Window::DeleteStates(_))) => {}
                Event::Progress {
                    label, done, total, ..
                } => {
                    let text = if total == 1 {
                        tr!("Synchronising the saves of {game}…", game = label)
                    } else {
                        tr!(
                            "Synchronising the saves of {game} ({n} of {total})…",
                            game = label,
                            n = done + 1,
                            total
                        )
                    };
                    self.show_sync_window(text);
                }
                Event::Finished { seq, .. } if seq != self.sync.seq => {}
                Event::Finished { report, .. } => start = self.sync_finished(report),
            }
        }
        (changed, start)
    }

    /// Closes the Sync window. Gives the game to start, after a Game sync
    /// at launch that went well.
    fn sync_finished(&mut self, report: Report) -> Option<Rom> {
        for e in &report.errors {
            tracing::warn!("save sync: {e}");
        }
        let Some(window) = self.sync.window.take() else {
            // The delete of unsynced Savestates runs without a window, and
            // its error is said here.
            if let (false, Some(error)) = (report.stopped, report.errors.first()) {
                self.toast(tr!("Save sync failed: {error}", error));
            }
            return None;
        };
        self.dialog = None;
        if report.stopped {
            return None;
        }
        let failed = report.errors.first().cloned();
        match window {
            Window::Launch(rom) => match failed {
                None if report.set_aside.is_empty() => return Some(rom),
                // The game starts once the user has read why it starts
                // from its Save.
                None => {
                    self.dialog = Some(Dialog {
                        title: rom.label.clone(),
                        text: set_aside_text(&report.set_aside[0]),
                        options: vec![(tr!("Play").into(), Some(Confirm::PlayUnsynced(rom)))],
                        selected: 0,
                    });
                }
                Some(error) => {
                    self.dialog = Some(Dialog {
                        title: tr!("Save sync failed").into(),
                        text: error,
                        options: vec![
                            (tr!("Play").into(), Some(Confirm::PlayUnsynced(rom))),
                            (tr!("Cancel").into(), None),
                        ],
                        selected: 0,
                    });
                }
            },
            Window::DeleteStates(label) => match failed {
                None => self.toast(tr!("Savestates of {label} deleted", label)),
                Some(error) => self.toast(tr!("Save sync failed: {error}", error)),
            },
            Window::Start => {
                let n = report.conflicts.len();
                if let Some(error) = failed {
                    self.toast(tr!("Save sync failed: {error}", error));
                } else if let Some(aside) = report.set_aside.first() {
                    self.toast(set_aside_text(aside));
                } else if n > 0 {
                    self.toast(trn!(
                        "A game has a save in conflict: both copies are kept",
                        "{n} games have a save in conflict: both copies are kept",
                        n
                    ));
                } else {
                    self.toast(tr!("Saves synchronised"));
                }
            }
        }
        None
    }

    /// The rows of the Sync tab of Settings.
    pub(super) fn sync_items(&self) -> Vec<Item> {
        let prefs = self.settings();
        let url = prefs.sync_storage();
        let mut items = vec![
            Item::header(tr!("Save sync")),
            Item::toggle(
                tr!("Sync game saves"),
                prefs.save_sync_on(),
                Action::SaveSync,
            ),
        ];
        if !prefs.save_sync_on() {
            return items;
        }
        items.push(
            Item::link(tr!("Sync storage"), Action::SyncStorage).value(url.unwrap_or(tr!("Off"))),
        );
        if let Some(url) = url {
            let finder = crate::finder::model::paths::Paths::new(&self.paths.app_dir);
            let set = Credentials::load(&finder.credentials)
                .login(url)
                .is_ok_and(|l| l.has_password());
            items.push(
                Item::link(tr!("Password"), Action::SyncPassword).value(if set {
                    tr!("Set")
                } else {
                    tr!("None")
                }),
            );
        }
        items
            .push(Item::link(tr!("Console name"), Action::ConsoleName).value(prefs.console_name()));
        items.push(Item::toggle(
            tr!("Sync emulator savestates"),
            prefs.sync_states_on(),
            Action::SyncStates,
        ));
        items
    }

    pub(super) fn toggle_save_sync(&mut self) {
        let on = !self.settings().save_sync_on();
        if !self.change_setting(Change::SaveSync(on)) {
            self.toast(tr!("Could not save the settings"));
        }
        if on {
            self.scan_storage();
        }
    }

    pub(super) fn toggle_sync_states(&mut self) {
        let on = !self.settings().sync_states_on();
        if !self.change_setting(Change::SyncStates(on)) {
            self.toast(tr!("Could not save the settings"));
        }
    }

    /// "Delete savestates" for the context menu of `rom`, when the game
    /// has Savestates on this console.
    pub(super) fn delete_states_option(
        &self,
        rom: &Rom,
    ) -> Option<(Cow<'static, str>, Option<Confirm>)> {
        let states = savestates::of(&self.paths, rom)?;
        if states.names().ok()?.is_empty() {
            return None;
        }
        Some((
            tr!("Delete savestates").into(),
            Some(Confirm::AskDeleteStates(rom.clone())),
        ))
    }

    /// Asks before deleting the Savestates of `rom`, and whether to delete
    /// them from the Sync storage too.
    pub(super) fn ask_delete_states(&mut self, rom: &Rom) {
        let core = crate::os::game_files(&self.paths, rom)
            .map(|f| f.core.library_name)
            .unwrap_or_default();
        // A game whose files Kiln does not synchronise has none on the storage.
        let on_storage = layout::game_files(&self.paths, rom).is_some();
        let synced = on_storage && self.sync_options().is_some_and(|o| o.states);
        let mut options = opts(vec![(tr!("Cancel"), None)]);
        let text = if synced {
            options.extend(opts(vec![
                (
                    tr!("Delete on this console only"),
                    Some(Confirm::DeleteStates(rom.clone(), false)),
                ),
                (
                    tr!("Delete here and on the Sync storage"),
                    Some(Confirm::DeleteStates(rom.clone(), true)),
                ),
            ]));
            tr!(
                "Deletes the savestates of {core} for this game. Those left on the Sync \
                 storage do not come back to this console.",
                core = core.as_str()
            )
        } else {
            options.extend(opts(vec![(
                tr!("Delete"),
                Some(Confirm::DeleteStates(rom.clone(), false)),
            )]));
            tr!(
                "Deletes the savestates of {core} for this game.",
                core = core.as_str()
            )
        };
        self.dialog = Some(Dialog {
            title: tr!("Delete the savestates of {game}?", game = rom.label),
            text,
            options,
            selected: 0,
        });
    }

    /// Deletes the Savestates of `rom`, and with `remote` this console's
    /// copies of them on the Sync storage. With a Sync storage the Sync
    /// thread does it, because it keeps the record.
    pub(super) fn delete_states(&mut self, rom: &Rom, remote: bool) {
        let Some(options) = self.sync_options() else {
            let deleted = savestates::of(&self.paths, rom).map(|s| s.delete_all());
            match deleted {
                Some(Ok(_)) => self.toast(tr!("Savestates of {label} deleted", label = rom.label)),
                _ => self.toast(tr!("Could not delete the savestates")),
            }
            return;
        };
        if remote && !self.status.wifi.connected() {
            self.toast(tr!("Connect to Wi-Fi first"));
            return;
        }
        let Some(h) = self.sync_handle() else {
            return;
        };
        self.sync.seq = h.delete_states(&options, Game::of(rom), remote);
        if remote {
            self.sync.window = Some(Window::DeleteStates(rom.label.clone()));
            self.show_sync_window(tr!("Deleting the savestates from the Sync storage…"));
        } else {
            self.toast(tr!("Savestates of {label} deleted", label = rom.label));
        }
    }

    /// Opens the keyboard for a row of the Sync tab.
    pub(super) fn on_sync_action(&mut self, action: &Action) {
        let prefs = self.settings();
        let (prompt, text, typing) = match action {
            Action::SyncStorage => (
                tr!("WebDAV or SMB folder, such as webdav://nas.local/saves/").to_owned(),
                prefs.sync_storage().unwrap_or("").to_owned(),
                Typing::SyncUrl,
            ),
            Action::SyncPassword => {
                let Some(url) = prefs.sync_storage() else {
                    return;
                };
                (
                    tr!("Password for {url}, empty for none", url),
                    String::new(),
                    Typing::SyncPassword {
                        url: url.to_owned(),
                    },
                )
            }
            Action::ConsoleName => (
                tr!("The name of this console on the Sync storage").to_owned(),
                prefs.console_name().to_owned(),
                Typing::ConsoleName,
            ),
            _ => return,
        };
        self.osk = Some((Osk::new(prompt, &text), typing));
    }

    /// The text typed for a row of the Sync tab.
    pub(super) fn on_sync_typed(&mut self, typing: Typing, text: String) {
        match typing {
            Typing::SyncUrl => self.set_sync_url(text.trim()),
            Typing::SyncPassword { url } => {
                let finder = crate::finder::model::paths::Paths::new(&self.paths.app_dir);
                match credentials::set_password(&finder.credentials, &url, &text) {
                    Ok(()) => self.toast(tr!("Password saved")),
                    Err(e) => {
                        tracing::warn!("credentials.toml: {e:#}");
                        self.toast(tr!("Could not save the password"));
                    }
                }
            }
            Typing::ConsoleName => {
                let name = text.trim();
                if !name.is_empty() {
                    self.change_setting(Change::ConsoleName(name.to_owned()));
                }
            }
            _ => {}
        }
    }

    fn set_sync_url(&mut self, text: &str) {
        if text.is_empty() {
            self.change_setting(Change::SyncStorage(String::new()));
            self.toast(tr!("Save sync is off"));
            return;
        }
        let url = match storage_url(text) {
            Ok(url) => url,
            Err(message) => {
                self.toast(message);
                return;
            }
        };
        self.change_setting(Change::SyncStorage(url.clone()));
        let prompt = tr!("Password for {url}, empty for none", url = url.as_str());
        self.osk = Some((Osk::new(prompt, ""), Typing::SyncPassword { url }));
    }
}

/// What the user reads when a Sync set the auto state of a game aside.
fn set_aside_text(aside: &SetAside) -> String {
    match &aside.console {
        Some(console) => tr!(
            "This console's automatic savestate is older than the save from {console}: \
             starting from the save",
            console = console.as_str()
        ),
        None => tr!(
            "This console's automatic savestate is older than the save from another \
             console: starting from the save"
        )
        .to_owned(),
    }
}

/// `text` as the URL of a Sync storage: a WebDAV or SMB folder, ending with
/// `/`. A URL with a password is refused, because the password goes to
/// `credentials.toml`.
fn storage_url(text: &str) -> Result<String, String> {
    let mut url = url::Url::parse(text).map_err(|_| tr!("This is not a URL").to_owned())?;
    if !matches!(url.scheme(), "webdav" | "webdavs" | "smb") {
        return Err(tr!("The Sync storage must be a webdav://, webdavs:// or smb:// URL").into());
    }
    if url.password().is_some() {
        return Err(tr!("Type the password in its own row, not in the URL").into());
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url.to_string())
}

/// 16 random bits, for the Console name.
fn random_u16() -> u16 {
    use std::io::Read as _;
    let mut bytes = [0u8; 2];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_ok() {
        return u16::from_le_bytes(bytes);
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    (nanos ^ (nanos >> 16)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_storage_url_names_a_folder_without_a_password() {
        assert_eq!(
            storage_url("webdav://nas.local:8080/saves").as_deref(),
            Ok("webdav://nas.local:8080/saves/")
        );
        assert_eq!(
            storage_url("smb://kiln@box/share/").as_deref(),
            Ok("smb://kiln@box/share/")
        );
        assert!(storage_url("webdav://kiln:secret@nas/saves/").is_err());
        assert!(storage_url("ftp://nas/saves/").is_err());
        assert!(storage_url("nas/saves").is_err());
    }
}
