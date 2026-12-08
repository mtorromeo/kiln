//! Save sync in the app: the Sync tab of Settings, the scan at start and
//! when Wi-Fi connects, the Game sync before a game starts, the Bulk sync,
//! the Sync window, the dialogs of the Conflicts, and "Delete savestates"
//! in a game's SELECT menu. The work is in [`crate::library::sync`].
//!
//! A Sync runs only with Wi-Fi connected, and never turns Wi-Fi on. The
//! games the scan at start finds wait for the first status of the network:
//! connected, they get a Game sync; not connected, Kiln scans again when
//! Wi-Fi connects. They also wait while a dialog or the keyboard is open.
//! A Sync has no time limit. Its window shows which game it is at, and
//! stops it on request.
//!
//! Before a game starts, a clock that reads a year before 2026 gets a
//! dialog: the Sync thread sets it from the network before the Game sync,
//! or the game starts without one.
//!
//! "Run full sync" in Settings and "Sync saves" in a system's SELECT menu start
//! a Bulk sync. It shows no dialog of a Conflict: its Conflicts go to the
//! list in Settings and to the games' rows.
//!
//! A game in Conflict after a Game sync, at launch or at start, gets a
//! dialog that asks which copy to keep, one game at a time. B leaves the
//! Conflict open, and at launch starts the game with this console's copy.
//! Once every game has an answer, one Sync ends the Conflicts chosen.
//! Settings lists the games in Conflict, with the same dialog for each,
//! and keeps all the copies of one side.
//!
//! Each game row on screen shows the game's Sync status, and the info
//! panel tells it in words. The Sync thread reads it, because finding a
//! game's files is too slow for the UI thread. The statuses are kept until
//! a Sync ends, and asked again for the rows on screen then; until the
//! answer comes, a row keeps the status it had.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use super::osk::Osk;
use super::{Action, App, Confirm, Dialog, Item, Typing, opts};
use crate::finder::model::credentials::{self, Credentials};
use crate::library::games::Rom;
use crate::library::saves::Kind;
use crate::library::savestates;
use crate::library::savestates::Slot;
use crate::library::sync::file::Keep;
use crate::library::sync::layout::Game;
use crate::library::sync::status::{GameStatus, Part, Status};
use crate::library::sync::thread::{
    Conflict, ConflictFile, Event, FileCopy, GameFile, Options, Report, SetAside, SyncHandle,
};
use crate::os::CAPS;
use crate::settings::Change;

/// The Sync on screen.
enum Window {
    /// The Game sync of the games the scan at start found.
    Start,
    /// The Game sync before `Rom` starts.
    Launch(Rom),
    /// A Bulk sync.
    Bulk,
    /// "Delete savestates" of the game `String`, on the storage too.
    DeleteStates(String),
    /// The dialog of a Conflict, while no Sync runs.
    Ask(Ask),
    /// The Sync that ends the Conflicts chosen, and the game to start after
    /// it.
    Resolve(Option<Launch>),
}

/// A game to start once its Conflicts have an answer.
struct Launch {
    rom: Rom,
    /// What the Game sync at launch set aside.
    set_aside: Vec<SetAside>,
}

/// The Conflicts to ask about, one dialog at a time.
struct Ask {
    queue: VecDeque<Conflict>,
    choices: Vec<(Game, Keep)>,
    launch: Option<Launch>,
}

/// What comes after an answer in the dialogs of the Conflicts.
enum Step {
    /// The dialog of the Conflict at the front of the queue.
    Dialog(Ask),
    /// Without Wi-Fi nothing is synchronised: the Conflicts stay open and
    /// the game of the launch starts.
    Offline(Option<Launch>),
    /// The Sync that ends the Conflicts chosen.
    Resolve(Vec<(Game, Keep)>, Option<Launch>),
    /// Nothing is left to ask: the game of the launch starts.
    Done(Option<Launch>),
}

impl Ask {
    fn new(queue: Vec<Conflict>, launch: Option<Launch>) -> Ask {
        Ask {
            queue: queue.into(),
            choices: Vec::new(),
            launch,
        }
    }

    /// The Conflict in the dialog.
    fn front(&self) -> Option<&Conflict> {
        self.queue.front()
    }

    /// The answer for the Conflict in the dialog: `Some` keeps that copy,
    /// `None` leaves the Conflict open.
    fn answer(&mut self, keep: Option<Keep>) {
        if let Some(conflict) = self.queue.pop_front()
            && let Some(keep) = keep
        {
            self.choices.push((conflict.game, keep));
        }
    }

    /// What comes next, with Wi-Fi connected or not.
    fn step(self, wifi: bool) -> Step {
        let pending = !self.queue.is_empty() || !self.choices.is_empty();
        if !wifi && pending {
            return Step::Offline(self.launch);
        }
        if !self.queue.is_empty() {
            return Step::Dialog(self);
        }
        if self.choices.is_empty() {
            Step::Done(self.launch)
        } else {
            Step::Resolve(self.choices, self.launch)
        }
    }
}

/// The choice of `keep` for each game in Conflict.
fn keep_all_choices(conflicts: &[Conflict], keep: Keep) -> Vec<(Game, Keep)> {
    conflicts.iter().map(|c| (c.game.clone(), keep)).collect()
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
    /// Wi-Fi was connected at the network's last status.
    connected: bool,
    window: Option<Window>,
    /// The number of the Sync on screen. Events of any other Sync are
    /// left over from one that was stopped, and are ignored.
    seq: u64,
    /// The games in Conflict, as the Sync thread last sent them.
    conflicts: Vec<Conflict>,
    /// The Sync status of each game by its path in MainUI's form, as the
    /// Sync thread last sent it. `None` for a game Kiln does not
    /// synchronise.
    statuses: HashMap<PathBuf, Option<GameStatus>>,
    /// The games whose status was asked since the last Sync ended.
    asked: HashSet<PathBuf>,
    /// The Syncs sent that have not ended.
    running: usize,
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

    /// The network sent a status. The first one starts the Game sync of
    /// the games of the scan at start, and Wi-Fi that connects later a new
    /// scan.
    pub(super) fn on_sync_status(&mut self) {
        let connected = self.status.wifi.connected();
        let connects = connected && !self.sync.connected;
        self.sync.connected = connected;
        if !self.sync.status_seen {
            self.sync.status_seen = true;
            let games = std::mem::take(&mut self.sync.pending);
            self.sync_found(games);
        } else if connects && let Some(options) = self.sync_options() {
            self.sync_handle().inspect(|h| h.scan(&options));
        }
    }

    /// The scan's games get their Game sync if Wi-Fi is connected. While a
    /// dialog or the keyboard is open, they wait.
    fn sync_found(&mut self, games: Vec<Game>) {
        if games.is_empty() || !self.status.wifi.connected() {
            return;
        }
        if self.sync.window.is_some() || self.dialog.is_some() || self.osk.is_some() {
            self.sync.pending = games;
            return;
        }
        let Some(options) = self.sync_options() else {
            return;
        };
        let Some(seq) = self.sync_handle().map(|h| h.sync(&options, games, false)) else {
            return;
        };
        self.sync.seq = seq;
        self.sync.running += 1;
        self.sync.window = Some(Window::Start);
        self.show_sync_window(tr!("Connecting to the Sync storage…"));
    }

    /// The Game sync of `rom` before it starts, or the dialog that offers
    /// to set a wrong clock first. False when there is none to do, and the
    /// game can start now.
    pub(super) fn sync_before_launch(&mut self, rom: &Rom) -> bool {
        if !self.status.wifi.connected() || self.sync_options().is_none() {
            return false;
        }
        if crate::console::clock::wrong() {
            self.dialog = Some(Dialog {
                title: tr!("The clock is wrong").into(),
                text: tr!(
                    "This console's clock reads a year before 2026. Set it from the network \
                     before synchronising the saves of this game?"
                )
                .into(),
                options: opts(vec![
                    (tr!("Sync the clock"), Some(Confirm::SyncClock(rom.clone()))),
                    (
                        tr!("Start without sync"),
                        Some(Confirm::PlayUnsynced(rom.clone())),
                    ),
                ]),
                selected: 0,
            });
            return true;
        }
        self.launch_sync(rom, false)
    }

    /// Starts the Game sync of `rom` before it starts, with `clock` after
    /// setting the clock. False when it cannot, and the game can start
    /// now.
    pub(super) fn launch_sync(&mut self, rom: &Rom, clock: bool) -> bool {
        let Some(options) = self.sync_options() else {
            return false;
        };
        let Some(h) = self.sync_handle() else {
            return false;
        };
        // Every other Sync stops. The record keeps what they did.
        h.stop();
        let seq = h.sync(&options, vec![Game::of(rom)], clock);
        self.sync.seq = seq;
        self.sync.running += 1;
        self.sync.window = Some(Window::Launch(rom.clone()));
        self.show_sync_window(if clock {
            tr!("Setting the clock…")
        } else {
            tr!("Connecting to the Sync storage…")
        });
        true
    }

    /// "Run full sync" in Settings: a Bulk sync of every game.
    pub(super) fn sync_all(&mut self) {
        self.bulk_sync(None);
    }

    /// "Sync saves" in the SELECT menu of the Games entry at `emu`: a Bulk
    /// sync of its games.
    pub(super) fn sync_folder(&mut self, emu: usize) {
        if let Some((e, _)) = self.emulators.get(emu) {
            self.bulk_sync(Some(e.clone()));
        }
    }

    /// "Sync saves" for the SELECT menu of the Games entry at `emu`, while
    /// a Sync storage is set.
    pub(super) fn sync_saves_option(
        &self,
        emu: usize,
    ) -> Option<(Cow<'static, str>, Option<Confirm>)> {
        self.sync_options()?;
        Some((tr!("Sync saves").into(), Some(Confirm::SyncSaves(emu))))
    }

    fn bulk_sync(&mut self, folder: Option<crate::library::games::Emulator>) {
        if !self.status.wifi.connected() {
            self.toast(tr!("Connect to Wi-Fi first"));
            return;
        }
        let Some(options) = self.sync_options() else {
            return;
        };
        let Some(h) = self.sync_handle() else {
            return;
        };
        self.sync.seq = h.bulk(&options, folder);
        self.sync.running += 1;
        self.sync.window = Some(Window::Bulk);
        self.show_sync_window(tr!("Looking for the games…"));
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
            Some(Window::Start | Window::Bulk | Window::DeleteStates(_) | Window::Resolve(_)) => {
                vec![(tr!("Stop").into(), Some(Confirm::StopSync))]
            }
            Some(Window::Ask(_)) | None => return,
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
        let mut start = None;
        // B closed the dialog of a Conflict: it stays open. B closed the
        // window of a Sync: the Sync stops, and the game does not start.
        if self.sync.window.is_some() && self.dialog.is_none() {
            if matches!(self.sync.window, Some(Window::Ask(_))) {
                start = self.answer_conflict(None);
            } else {
                self.stop_sync();
            }
        }
        if self.sync.status_seen && self.dialog.is_none() && self.osk.is_none() {
            let games = std::mem::take(&mut self.sync.pending);
            self.sync_found(games);
        }
        let events = self.sync.handle.as_ref().map(SyncHandle::drain);
        let events = events.unwrap_or_default();
        let changed = !events.is_empty() || start.is_some();
        for e in events {
            match e {
                Event::Conflicts(list) => self.sync.conflicts = list,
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
                Event::Status(found) => self.sync.statuses.extend(found),
                Event::Failed(error) => self.toast(tr!("Save sync failed: {error}", error)),
                Event::Finished { seq, .. } if seq != self.sync.seq => {
                    self.sync.running = self.sync.running.saturating_sub(1);
                }
                Event::Finished { report, .. } => {
                    self.sync.running = self.sync.running.saturating_sub(1);
                    // The Sync changed the record: the rows on screen ask
                    // again.
                    self.sync.asked.clear();
                    if let Some(rom) = self.sync_finished(report) {
                        start = Some(rom);
                    }
                }
            }
        }
        (changed, start)
    }

    /// Asks which copy to keep for each of `queue`, then ends the
    /// Conflicts chosen, then starts the game of `launch`. Gives the game
    /// to start now.
    fn ask_conflicts(&mut self, queue: Vec<Conflict>, launch: Option<Launch>) -> Option<Rom> {
        self.sync.window = Some(Window::Ask(Ask::new(queue, launch)));
        self.next_conflict()
    }

    /// The copy `keep` for the Conflict in the dialog. Gives the game to
    /// start now.
    pub(super) fn keep_copy(&mut self, keep: Keep) -> Option<Rom> {
        self.answer_conflict(Some(keep))
    }

    /// The answer for the Conflict in the dialog, then the next step.
    /// Gives the game to start now.
    fn answer_conflict(&mut self, keep: Option<Keep>) -> Option<Rom> {
        if let Some(Window::Ask(ask)) = &mut self.sync.window {
            ask.answer(keep);
        }
        self.next_conflict()
    }

    /// The dialog of the next Conflict, or the Sync of the copies chosen
    /// once there is none. Without Wi-Fi no dialog opens. Gives the game
    /// to start now.
    fn next_conflict(&mut self) -> Option<Rom> {
        let Some(Window::Ask(ask)) = self.sync.window.take() else {
            return None;
        };
        match ask.step(self.status.wifi.connected()) {
            Step::Dialog(ask) => {
                if let Some(conflict) = ask.front() {
                    self.dialog = Some(conflict_dialog(conflict, ask.launch.is_some()));
                }
                self.sync.window = Some(Window::Ask(ask));
                None
            }
            Step::Offline(launch) => {
                self.toast(tr!("Connect to Wi-Fi first"));
                launch.and_then(|l| self.play_after_sync(l))
            }
            Step::Resolve(choices, launch) => self.resolve(choices, launch),
            Step::Done(launch) => launch.and_then(|l| self.play_after_sync(l)),
        }
    }

    /// Ends the Conflicts of `choices` with the copies chosen, then starts
    /// the game of `launch`. Without Wi-Fi the Conflicts stay. Gives the
    /// game to start now.
    fn resolve(&mut self, choices: Vec<(Game, Keep)>, launch: Option<Launch>) -> Option<Rom> {
        let options = self.sync_options();
        let Some(options) = options.filter(|_| self.status.wifi.connected()) else {
            self.toast(tr!("Connect to Wi-Fi first"));
            return launch.and_then(|l| self.play_after_sync(l));
        };
        let Some(h) = self.sync_handle() else {
            return launch.and_then(|l| self.play_after_sync(l));
        };
        self.sync.seq = h.resolve(&options, choices);
        self.sync.running += 1;
        self.sync.window = Some(Window::Resolve(launch));
        self.show_sync_window(tr!("Connecting to the Sync storage…"));
        None
    }

    /// The game of `launch`, or the dialog that tells first that its auto
    /// state was set aside, and lets the user load it anyway.
    fn play_after_sync(&mut self, launch: Launch) -> Option<Rom> {
        let Some(aside) = launch.set_aside.first() else {
            return Some(launch.rom);
        };
        let play = Some(Confirm::PlayUnsynced(launch.rom.clone()));
        let load = Some(Confirm::PlayWithState(launch.rom.clone()));
        self.dialog = Some(Dialog {
            title: launch.rom.label.clone(),
            text: set_aside_text(aside),
            options: vec![
                (tr!("Play from the save").into(), play),
                (tr!("Load the savestate anyway").into(), load),
                (tr!("Cancel").into(), None),
            ],
            selected: 0,
        });
        None
    }

    /// Puts back the auto state that a Sync set aside for `rom`. False, with
    /// a toast, when it could not be: the game then does not start.
    pub(super) fn restore_auto_state(&mut self, rom: &Rom) -> bool {
        let Some(states) = savestates::of(&self.paths, rom) else {
            return true;
        };
        match states.restore_auto() {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!("{}: restoring the auto state: {e}", rom.label);
                self.toast(tr!("Could not restore the savestate"));
                false
            }
        }
    }

    /// The dialog after a failed Sync before `rom` starts.
    fn sync_failed(&mut self, rom: Rom, error: String) {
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

    /// What B does in a dialog: in the dialog of a Conflict it leaves the
    /// Conflict open, and at launch starts the game.
    pub(super) fn conflict_b_hint(&self) -> &'static str {
        match &self.sync.window {
            Some(Window::Ask(ask)) if ask.launch.is_some() => tr!("Play"),
            Some(Window::Ask(_)) => tr!("Later"),
            _ => tr!("Cancel"),
        }
    }

    /// Opens the dialog of the Conflict at `i` in Settings.
    pub(super) fn ask_conflict(&mut self, i: usize) {
        if let Some(conflict) = self.sync.conflicts.get(i).cloned() {
            self.ask_conflicts(vec![conflict], None);
        }
    }

    /// Asks before keeping every copy of one side.
    pub(super) fn ask_keep_all(&mut self, keep: Keep) {
        if !self.status.wifi.connected() {
            self.toast(tr!("Connect to Wi-Fi first"));
            return;
        }
        let n = self.sync.conflicts.len();
        let (title, text) = match keep {
            Keep::Here => (
                tr!("Keep all from this console?"),
                trn!(
                    "The copy on the Sync storage of the game in conflict is lost.",
                    "The copies on the Sync storage of the {n} games in conflict are lost.",
                    n
                ),
            ),
            Keep::There => (
                tr!("Keep all from the Sync storage?"),
                trn!(
                    "This console's copy of the game in conflict is lost.",
                    "This console's copies of the {n} games in conflict are lost.",
                    n
                ),
            ),
        };
        self.dialog = Some(Dialog {
            title: title.into(),
            text,
            options: opts(vec![
                (tr!("Cancel"), None),
                (tr!("Keep all"), Some(Confirm::KeepAll(keep))),
            ]),
            selected: 0,
        });
    }

    /// Keeps the copies of one side for every game in Conflict.
    pub(super) fn keep_all(&mut self, keep: Keep) {
        let choices = keep_all_choices(&self.sync.conflicts, keep);
        self.resolve(choices, None);
    }

    /// Closes the Sync window. Gives the game to start, after a Game sync
    /// at launch that went well.
    fn sync_finished(&mut self, report: Report) -> Option<Rom> {
        for e in &report.errors {
            tracing::warn!("save sync: {e}");
        }
        let window = match self.sync.window.take() {
            Some(Window::Ask(ask)) => {
                self.sync.window = Some(Window::Ask(ask));
                return None;
            }
            Some(window) => window,
            None => {
                // The delete of unsynced Savestates runs without a window,
                // and its error is said here.
                if let (false, Some(error)) = (report.stopped, report.errors.first()) {
                    self.toast(tr!("Save sync failed: {error}", error));
                }
                return None;
            }
        };
        self.dialog = None;
        if report.stopped {
            return None;
        }
        let failed = report.errors.first().cloned();
        match window {
            Window::Launch(rom) => match failed {
                Some(error) => self.sync_failed(rom, error),
                None => {
                    let launch = Launch {
                        rom,
                        set_aside: report.set_aside,
                    };
                    if report.conflicts.is_empty() {
                        return self.play_after_sync(launch);
                    }
                    return self.ask_conflicts(report.conflicts, Some(launch));
                }
            },
            Window::Resolve(launch) => match (failed, launch) {
                (Some(error), Some(launch)) => self.sync_failed(launch.rom, error),
                (Some(error), None) => self.toast(tr!("Save sync failed: {error}", error)),
                (None, Some(mut launch)) => {
                    launch.set_aside.extend(report.set_aside);
                    return self.play_after_sync(launch);
                }
                (None, None) => match report.set_aside.first() {
                    Some(aside) => self.toast(set_aside_text(aside)),
                    None => self.toast(tr!("Conflicts resolved")),
                },
            },
            Window::Ask(_) => {}
            Window::DeleteStates(label) => match failed {
                None => self.toast(tr!("Savestates of {label} deleted", label)),
                Some(error) => self.toast(tr!("Save sync failed: {error}", error)),
            },
            Window::Bulk => {
                if let Some(error) = failed {
                    self.toast(tr!("Save sync failed: {error}", error));
                } else if !report.conflicts.is_empty() {
                    let n = report.conflicts.len();
                    self.toast(trn!(
                        "Saves synchronised. A game is in conflict: see Settings.",
                        "Saves synchronised. {n} games are in conflict: see Settings.",
                        n
                    ));
                } else if let Some(aside) = report.set_aside.first() {
                    self.toast(set_aside_text(aside));
                } else {
                    self.toast(tr!("Saves synchronised"));
                }
            }
            Window::Start => {
                if let Some(error) = failed {
                    self.toast(tr!("Save sync failed: {error}", error));
                } else if let Some(aside) = report.set_aside.first() {
                    self.toast(set_aside_text(aside));
                } else if report.conflicts.is_empty() {
                    self.toast(tr!("Saves synchronised"));
                }
                // Another console may have synchronised since the game
                // was played, so the user chooses now.
                if !report.conflicts.is_empty() {
                    return self.ask_conflicts(report.conflicts, None);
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
        if url.is_some() {
            items.push(Item::link(tr!("Run full sync"), Action::SyncAll));
        }
        if url.is_some() && !self.sync.conflicts.is_empty() {
            items.push(Item::header(tr!("Conflicts")));
            for (i, c) in self.sync.conflicts.iter().enumerate() {
                let there = c.writer().map_or("", |w| w.console.as_str());
                items.push(Item::link(&c.game.label, Action::SyncConflict(i)).value(there));
            }
            items.push(Item::link(
                tr!("Keep all from this console"),
                Action::KeepAll(Keep::Here),
            ));
            items.push(Item::link(
                tr!("Keep all from the Sync storage"),
                Action::KeepAll(Keep::There),
            ));
        }
        items
    }

    pub(super) fn toggle_save_sync(&mut self) {
        let on = !self.settings().save_sync_on();
        if !self.change_setting(Change::SaveSync(on)) {
            self.toast(tr!("Could not save the settings"));
        }
        self.forget_sync_statuses();
        if on {
            self.scan_storage();
        }
    }

    pub(super) fn toggle_sync_states(&mut self) {
        let on = !self.settings().sync_states_on();
        if !self.change_setting(Change::SyncStates(on)) {
            self.toast(tr!("Could not save the settings"));
        }
        self.forget_sync_statuses();
    }

    /// Forgets the statuses, which were of another storage or of another
    /// choice of files.
    fn forget_sync_statuses(&mut self) {
        self.sync.statuses.clear();
        self.sync.asked.clear();
    }

    /// Whether a Sync is running, for the icon of the title bar.
    pub(super) fn sync_running(&self) -> bool {
        self.sync.running > 0
    }

    /// The Sync status of the game of a row with `action`, as the list
    /// draws it: 0 none, 1 synced, 2 not synced, 3 Conflict.
    pub(super) fn sync_glyph(&self, action: &Action) -> i32 {
        match self.row_sync_status(action).and_then(GameStatus::worse) {
            None => 0,
            Some(Status::Synced) => 1,
            Some(Status::NotSynced) => 2,
            Some(Status::Conflict) => 3,
        }
    }

    /// The status of the game of a row with `action`, when save sync is
    /// on and the Sync thread told it.
    fn row_sync_status(&self, action: &Action) -> Option<&GameStatus> {
        self.settings().sync_storage()?;
        let rom = self.action_rom(action)?;
        self.sync.statuses.get(&rom.rompath)?.as_ref()
    }

    /// Asks the Sync thread for the status of the games of `rows` that it
    /// did not tell since the last Sync.
    pub(super) fn ask_sync_status(&mut self, rows: &[Item]) {
        let Some(options) = self.sync_options() else {
            return;
        };
        let games: Vec<Game> = rows
            .iter()
            .filter_map(|it| self.action_rom(&it.action))
            .filter(|rom| !self.sync.asked.contains(&rom.rompath))
            .map(|rom| Game::of(&rom))
            .collect();
        if games.is_empty() {
            return;
        }
        self.sync
            .asked
            .extend(games.iter().map(|g| g.rompath.clone()));
        if let Some(h) = self.sync_handle() {
            h.status(&options, games);
        }
    }

    /// The Sync status of the game of a row with `action` in words, a line
    /// for its Saves and one for its Savestates, for the info panel.
    pub(super) fn sync_info(&self, action: &Action) -> Option<String> {
        let status = self.row_sync_status(action)?;
        if let Some(other) = &status.shared_with {
            return Some(shared_line(other));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let lines: Vec<String> = [
            status.saves.as_ref().map(|p| saves_line(p, now)),
            status.states.as_ref().map(|p| states_line(p, now)),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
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
        // The settings file of the game's emulator is read here, on the UI
        // thread, as the other lookups of the dialogs are.
        let core = match crate::os::game_files(&self.paths, rom) {
            Ok(files) => files.map(|f| f.core.library_name).unwrap_or_default(),
            Err(e) => {
                let error = format!("{e:#}");
                self.toast(tr!("Save sync failed: {error}", error));
                return;
            }
        };
        // A game whose files Kiln does not synchronise has none on the
        // storage. The Sync thread told the status of the rows on screen.
        let unsynced = match self.sync.statuses.get(&rom.rompath) {
            Some(status) => status.as_ref().is_none_or(|s| s.shared_with.is_some()),
            None => false,
        };
        let synced = !unsynced && self.sync_options().is_some_and(|o| o.states);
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
        self.sync.running += 1;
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
                tr!("Folder on a file server, such as webdav://nas.local/saves/").to_owned(),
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
            self.forget_sync_statuses();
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
        // The Conflicts of the old storage stay in its record.
        self.sync.conflicts.clear();
        self.forget_sync_statuses();
        let prompt = tr!("Password for {url}, empty for none", url = url.as_str());
        self.osk = Some((Osk::new(prompt, ""), Typing::SyncPassword { url }));
    }
}

/// How many files of a game in Conflict the dialog lists.
const CONFLICT_LINES: usize = 3;

/// The dialog that asks which copy of the files of `conflict` to keep. B
/// leaves the Conflict open, and with `launch` starts the game.
fn conflict_dialog(conflict: &Conflict, launch: bool) -> Dialog {
    let date = |secs: Option<u64>| secs.map(date_time);
    let here = match date(conflict.here()) {
        Some(date) => tr!("This console ({date})", date),
        None => tr!("This console").to_owned(),
    };
    let writer = conflict.writer();
    let console = writer.map_or(tr!("Sync storage"), |w| w.console.as_str());
    let there = match date(writer.and_then(|w| w.time)) {
        Some(date) => tr!("{console} ({date})", console, date),
        None => console.to_owned(),
    };
    let save = |f: &&ConflictFile| matches!(f.file, GameFile::Save(_));
    let saves = conflict.files.iter().any(|f| save(&f));
    let states = conflict.files.iter().any(|f| !save(&f));
    let mut text = match (saves, states) {
        (true, true) => tr!(
            "The save and the savestates of this game changed on this console and on the \
             Sync storage since the last Sync:"
        ),
        (true, false) => tr!(
            "The save of this game changed on this console and on the Sync storage since \
             the last Sync:"
        ),
        _ => tr!(
            "The savestates of this game changed on this console and on the Sync storage \
             since the last Sync:"
        ),
    }
    .to_owned();
    let lines = conflict_lines(conflict);
    for line in lines.iter().take(CONFLICT_LINES) {
        text.push('\n');
        text.push_str(line);
    }
    if lines.len() > CONFLICT_LINES {
        let n = lines.len() - CONFLICT_LINES;
        text.push('\n');
        text.push_str(&trn!("and {n} more file", "and {n} more files", n as i64));
    }
    text.push('\n');
    text.push_str(tr!("Keep one copy. The other one is lost."));
    if conflict.unusable() {
        text.push(' ');
        text.push_str(tr!(
            "This console cannot load some savestates on the Sync storage. Keeping them \
             deletes this console's."
        ));
    }
    text.push(' ');
    text.push_str(if launch {
        tr!("B plays with this console's copy and keeps the conflict.")
    } else {
        tr!("B keeps the conflict for later.")
    });
    Dialog {
        title: conflict.game.label.clone(),
        text,
        options: vec![
            (here.into(), Some(Confirm::KeepCopy(Keep::Here))),
            (there.into(), Some(Confirm::KeepCopy(Keep::There))),
        ],
        selected: 0,
    }
}

/// One line for each file of `conflict`, with the time of this console's
/// copy and the writer of the storage's. A thumbnail whose Savestate is
/// in Conflict too has no line of its own.
fn conflict_lines(conflict: &Conflict) -> Vec<String> {
    let has_state = |slot: Slot| {
        conflict
            .files
            .iter()
            .any(|f| matches!(f.file, GameFile::State(s) if s.slot == slot && !s.thumbnail))
    };
    conflict
        .files
        .iter()
        .filter(|f| !matches!(f.file, GameFile::State(s) if s.thumbnail && has_state(s.slot)))
        .map(|f| {
            let here = match f.here {
                Some(copy) => copy_text(tr!("this console"), copy),
                None => tr!("not on this console").to_owned(),
            };
            // The writer's clock gives the time of the upload. Without a
            // writer, the server's clock gives the time of the file.
            let mut there = match &f.writer {
                Some(w) => copy_text(
                    &w.console,
                    FileCopy {
                        time: w.time.or(f.there.time),
                        size: f.there.size,
                    },
                ),
                None => copy_text(tr!("unknown writer"), f.there),
            };
            if f.unusable {
                there.push_str(", ");
                there.push_str(tr!("not loadable here"));
            }
            tr!(
                "{file}: {here}; {there}",
                file = file_label(f.file),
                here,
                there
            )
        })
        .collect()
}

/// `who`, then the time and the size of the copy that are known.
fn copy_text(who: &str, copy: FileCopy) -> String {
    let mut text = who.to_owned();
    if let Some(secs) = copy.time {
        text.push(' ');
        text.push_str(&date_time(secs));
    }
    if let Some(size) = copy.size {
        text.push_str(", ");
        text.push_str(&crate::finder::lists::human_size(size));
    }
    text
}

/// The name of a file of a game, as the conflict dialog shows it.
fn file_label(file: GameFile) -> String {
    match file {
        GameFile::Save(Kind::Srm) => tr!("Save").to_owned(),
        GameFile::Save(Kind::Rtc) => tr!("Clock of the save").to_owned(),
        GameFile::State(s) => match (s.slot, s.thumbnail) {
            (Slot::Auto, false) => tr!("Automatic savestate").to_owned(),
            (Slot::Auto, true) => tr!("Image of the automatic savestate").to_owned(),
            (Slot::Number(n), false) => tr!("Savestate {n}", n),
            (Slot::Number(n), true) => tr!("Image of savestate {n}", n),
        },
    }
}

/// The local date and time of `secs` seconds since 1970, as
/// `YYYY-MM-DD HH:MM`.
fn date_time(secs: u64) -> String {
    let Ok(t) = secs.try_into() else {
        return String::new();
    };
    // SAFETY: localtime_r reads the time_t we own and writes into the
    // zeroed tm we own.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        tm
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// The line of the info panel about the Saves of a game.
fn saves_line(part: &Part, now: u64) -> String {
    match (part.status, age(part.synced, now), part.writer.as_deref()) {
        (Status::Conflict, ..) => tr!("Save: in conflict").to_owned(),
        (Status::NotSynced, ..) => tr!("Save: not synced").to_owned(),
        (Status::Synced, Some(age), Some(console)) => {
            tr!("Save: synced {age} ({console})", age, console)
        }
        (Status::Synced, Some(age), None) => tr!("Save: synced {age}", age),
        (Status::Synced, None, Some(console)) => tr!("Save: synced ({console})", console),
        (Status::Synced, None, None) => tr!("Save: synced").to_owned(),
    }
}

/// The line of the info panel about a game whose files are also those of
/// `other`, a game of another system.
fn shared_line(other: &Game) -> String {
    let system = crate::library::emulators::systems_of_path(&other.rompath)
        .first()
        .map_or("", |&id| crate::systems::name(id));
    tr!(
        "Saves: cannot be synchronised. {game} ({system}) has the same name, and RetroArch \
         keeps the saves of both in the same files.",
        game = other.label.as_str(),
        system
    )
}

/// The line of the info panel about the Savestates of a game.
fn states_line(part: &Part, now: u64) -> String {
    match (part.status, age(part.synced, now), part.writer.as_deref()) {
        (Status::Conflict, ..) => tr!("Savestates: in conflict").to_owned(),
        (Status::NotSynced, ..) => tr!("Savestates: not synced").to_owned(),
        (Status::Synced, Some(age), Some(console)) => {
            tr!("Savestates: synced {age} ({console})", age, console)
        }
        (Status::Synced, Some(age), None) => tr!("Savestates: synced {age}", age),
        (Status::Synced, None, Some(console)) => {
            tr!("Savestates: synced ({console})", console)
        }
        (Status::Synced, None, None) => tr!("Savestates: synced").to_owned(),
    }
}

/// How long ago `then` was, both in seconds since 1970, as "2 days ago".
/// `None` without a time, or when it is after `now`: one of the two
/// clocks was wrong.
fn age(then: Option<u64>, now: u64) -> Option<String> {
    let secs = now.checked_sub(then?)?;
    let (minutes, hours, days) = (secs / 60, secs / 3600, secs / 86400);
    Some(if minutes == 0 {
        tr!("just now").to_owned()
    } else if hours == 0 {
        trn!("{n} minute ago", "{n} minutes ago", minutes)
    } else if days == 0 {
        trn!("{n} hour ago", "{n} hours ago", hours)
    } else {
        trn!("{n} day ago", "{n} days ago", days)
    })
}

/// What the user reads when a Sync set the auto state of a game aside.
fn set_aside_text(aside: &SetAside) -> String {
    match &aside.console {
        Some(console) => tr!(
            "The save from {console} is newer than this console's automatic savestate, \
             which was set aside. Loading the savestate overwrites that save with the \
             older game state.",
            console = console.as_str()
        ),
        None => tr!(
            "The save from another console is newer than this console's automatic \
             savestate, which was set aside. Loading the savestate overwrites that save \
             with the older game state."
        )
        .to_owned(),
    }
}

/// `text` as the URL of a Sync storage: a folder of a server that this
/// build writes to, ending with `/`. A URL with a password is refused,
/// because the password goes to `credentials.toml`.
fn storage_url(text: &str) -> Result<String, String> {
    let mut url = url::Url::parse(text).map_err(|_| tr!("This is not a URL").to_owned())?;
    let sftp = cfg!(feature = "sftp") && url.scheme() == "sftp";
    if !matches!(url.scheme(), "webdav" | "webdavs" | "smb" | "ftp" | "ftps") && !sftp {
        return Err(if cfg!(feature = "sftp") {
            tr!("The Sync storage must be a webdav://, webdavs://, smb://, ftp://, ftps:// or sftp:// URL")
        } else {
            tr!("The Sync storage must be a webdav://, webdavs://, smb://, ftp:// or ftps:// URL")
        }
        .into());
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
    fn the_age_of_a_sync_reads_in_the_largest_unit() {
        let now = 1_800_000_000;
        assert_eq!(age(Some(now - 30), now).as_deref(), Some("just now"));
        assert_eq!(age(Some(now - 60), now).as_deref(), Some("1 minute ago"));
        assert_eq!(age(Some(now - 7200), now).as_deref(), Some("2 hours ago"));
        assert_eq!(
            age(Some(now - 3 * 86400), now).as_deref(),
            Some("3 days ago")
        );
        assert_eq!(age(Some(now + 5), now), None, "a clock went back");
        assert_eq!(age(None, now), None);
        let part = Part {
            status: Status::Synced,
            differs: false,
            synced: Some(now - 2 * 86400),
            writer: Some("Miyoo Mini Flip 3fa2".into()),
        };
        assert_eq!(
            saves_line(&part, now),
            "Save: synced 2 days ago (Miyoo Mini Flip 3fa2)"
        );
        let part = Part {
            status: Status::NotSynced,
            ..part
        };
        assert_eq!(states_line(&part, now), "Savestates: not synced");
    }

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
        assert_eq!(
            storage_url("ftp://kiln@nas/saves").as_deref(),
            Ok("ftp://kiln@nas/saves/")
        );
        assert_eq!(
            storage_url("sftp://kiln@nas/saves/").is_ok(),
            cfg!(feature = "sftp")
        );
        assert!(storage_url("https://nas/saves/").is_err());
        assert!(storage_url("nas/saves").is_err());
    }

    fn rom(label: &str) -> Rom {
        Rom {
            label: label.into(),
            launch: "launch.sh".into(),
            rompath: format!("Roms/GBA/{label}.gba").into(),
            imgpath: std::path::PathBuf::new(),
            script: None,
        }
    }

    fn conflict(label: &str) -> Conflict {
        Conflict {
            game: Game::of(&rom(label)),
            files: Vec::new(),
        }
    }

    fn launch(label: &str) -> Launch {
        Launch {
            rom: rom(label),
            set_aside: Vec::new(),
        }
    }

    fn asks_about(step: Step, label: &str) -> bool {
        matches!(step, Step::Dialog(ask) if ask.front().is_some_and(|c| c.game.label == label))
    }

    #[test]
    fn a_copy_chosen_for_the_last_conflict_is_resolved() {
        let mut ask = Ask::new(vec![conflict("A")], None);
        ask.answer(Some(Keep::There));
        match ask.step(true) {
            Step::Resolve(choices, None) => {
                assert_eq!(choices, [(Game::of(&rom("A")), Keep::There)]);
            }
            _ => panic!("the Sync that ends the Conflict"),
        }
    }

    #[test]
    fn later_leaves_the_conflict_open_and_the_game_starts() {
        let mut ask = Ask::new(vec![conflict("A")], Some(launch("A")));
        ask.answer(None);
        match ask.step(true) {
            Step::Done(Some(l)) => assert_eq!(l.rom.label, "A"),
            _ => panic!("the game starts after its Conflict is left open"),
        }
    }

    #[test]
    fn a_choice_asks_about_the_next_conflict() {
        let mut ask = Ask::new(vec![conflict("A"), conflict("B")], None);
        ask.answer(Some(Keep::Here));
        assert!(asks_about(ask.step(true), "B"));
    }

    #[test]
    fn later_on_one_conflict_keeps_only_the_choice_of_the_other() {
        let mut ask = Ask::new(vec![conflict("A"), conflict("B")], None);
        ask.answer(Some(Keep::Here));
        ask.answer(None);
        match ask.step(true) {
            Step::Resolve(choices, None) => {
                assert_eq!(choices, [(Game::of(&rom("A")), Keep::Here)]);
            }
            _ => panic!("only the choice of A is carried out"),
        }
    }

    #[test]
    fn later_on_the_first_conflict_asks_about_the_next() {
        let mut ask = Ask::new(vec![conflict("A"), conflict("B")], None);
        ask.answer(None);
        assert!(asks_about(ask.step(true), "B"));
    }

    #[test]
    fn without_wi_fi_no_dialog_opens_and_the_choices_are_dropped() {
        let mut ask = Ask::new(vec![conflict("A"), conflict("B")], Some(launch("A")));
        ask.answer(Some(Keep::Here));
        match ask.step(false) {
            Step::Offline(Some(l)) => assert_eq!(l.rom.label, "A"),
            _ => panic!("the Conflicts stay open and the game starts"),
        }
    }

    #[test]
    fn without_wi_fi_a_finished_queue_plays_the_game() {
        let ask = Ask::new(Vec::new(), Some(launch("A")));
        assert!(matches!(ask.step(false), Step::Done(Some(_))));
    }

    #[test]
    fn keep_all_chooses_the_same_copy_for_every_game() {
        let conflicts = [conflict("A"), conflict("B")];
        assert_eq!(
            keep_all_choices(&conflicts, Keep::There),
            [
                (Game::of(&rom("A")), Keep::There),
                (Game::of(&rom("B")), Keep::There),
            ]
        );
    }
}
