//! The Sync thread: it runs every Sync, one at a time, on its own tokio
//! runtime, so a Sync never waits for a download and the UI never waits
//! for a Sync.
//!
//! The UI sends a [`Command`] and the thread answers with [`Event`]s,
//! waking the UI loop through the [`Waker`] it shares with the other
//! threads. The thread alone opens and writes the record, and it saves
//! the record after each file, so a Sync that stops keeps what it did.
//! [`SyncHandle::stop`] stops the running Sync and the ones sent before
//! it, within a file. After each command but [`Command::Status`] the
//! thread sends the games in Conflict, read from the record without the
//! network.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result};
use kiln_slintui::Waker;

use super::compat;
use super::file::{self, Keep, Load, LocalFile as _, Outcome, Pair, Save, State};
use super::layout::{self, Folder, Game, GameFiles, Unsynced};
use super::listings::Listings;
use super::record::Record;
use super::scan;
use super::status::{self, GameStatus};
use super::writers::{self, CoreTag, Writer, Writers};
use crate::finder::model::credentials::Credentials;
use crate::finder::transport::share::Share;
use crate::finder::transport::{self, USER_AGENT};
use crate::library::emulators;
use crate::library::favourites;
use crate::library::games::{self, Emulator};
use crate::library::saves::Kind;
use crate::library::savestates;
use crate::library::savestates::StateFile;
use crate::paths::Paths;

/// What every Sync needs to know of the settings.
#[derive(Debug, Clone)]
pub struct Options {
    /// The Sync storage.
    pub url: String,
    /// This console's Console name.
    pub console: String,
    /// Whether Savestates are synchronised too.
    pub states: bool,
}

pub enum Command {
    /// Finds the games whose Saves or Savestates changed since their last
    /// Sync, without the network.
    Scan(Options),
    /// The Sync status of each of `games`, without the network.
    Status { options: Options, games: Vec<Game> },
    /// A Game sync of each of `games`, with `clock` after setting the
    /// clock from the network.
    Sync {
        options: Options,
        games: Vec<Game>,
        clock: bool,
        seq: u64,
    },
    /// A Bulk sync: a Game sync of every game of `folder`, or of every
    /// Games entry with `None`.
    Bulk {
        options: Options,
        folder: Option<Emulator>,
        seq: u64,
    },
    /// Ends the Conflicts of each game with the copy chosen for it.
    Resolve {
        options: Options,
        choices: Vec<(Game, Keep)>,
        seq: u64,
    },
    /// Deletes the Savestates of `game` for this console's core, and with
    /// `remote` also this console's copies of them on the storage.
    DeleteStates {
        options: Options,
        game: Game,
        remote: bool,
        seq: u64,
    },
}

#[derive(Debug)]
pub enum Event {
    /// The answer to [`Command::Scan`].
    Changed(Vec<Game>),
    /// The answer to [`Command::Status`]: each game by its path in
    /// MainUI's form, with no status when Kiln does not synchronise it.
    Status(Vec<(PathBuf, Option<GameStatus>)>),
    /// A game of a Status batch whose files cannot be read, as `label:
    /// message`. Its status is `None` in the batch.
    Failed(String),
    /// The Sync `seq` started the game `label`, the game number `done + 1`
    /// of `total`.
    Progress {
        seq: u64,
        label: String,
        done: usize,
        total: usize,
    },
    /// The Sync `seq` is over.
    Finished { seq: u64, report: Report },
    /// The games in Conflict, after each command.
    Conflicts(Vec<Conflict>),
}

/// A game with files in Conflict, as the dialogs show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub game: Game,
    /// Its files in Conflict: the Saves, then the Savestates.
    pub files: Vec<ConflictFile>,
}

/// One file of a game in Conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFile {
    pub file: GameFile,
    /// This console's copy, `None` when it is missing.
    pub here: Option<FileCopy>,
    /// The storage's copy, as the last Sync saw it. Its time is the
    /// server's.
    pub there: FileCopy,
    /// Who wrote the storage's copy, when the writer file says.
    pub writer: Option<Writer>,
    /// This console cannot load the storage's copy: a Savestate of
    /// another core, or of a writer Kiln does not know.
    pub unusable: bool,
}

/// One copy of a file: when it changed, in seconds since 1970, and its
/// size, each when known. A Save's size is that of its bytes on the
/// storage, uncompressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileCopy {
    pub time: Option<u64>,
    pub size: Option<u64>,
}

/// Which file of a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameFile {
    Save(Kind),
    State(StateFile),
}

impl Conflict {
    /// When the newest of this console's copies was written.
    pub fn here(&self) -> Option<u64> {
        self.files.iter().filter_map(|f| f.here?.time).max()
    }

    /// Who wrote the storage's copy of the Save, else of a Savestate.
    pub fn writer(&self) -> Option<&Writer> {
        self.files.iter().find_map(|f| f.writer.as_ref())
    }

    /// Whether this console cannot load a copy on the storage.
    pub fn unusable(&self) -> bool {
        self.files.iter().any(|f| f.unusable)
    }
}

/// A game whose auto state a Sync set aside, because it was older than a
/// Save that came from another console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAside {
    pub label: String,
    /// The Console name of the console that wrote the Save, when the
    /// storage says.
    pub console: Option<String>,
}

/// What a Sync did.
#[derive(Debug, Default)]
pub struct Report {
    /// The games of the Sync with a Save or a Savestate in Conflict.
    pub conflicts: Vec<Conflict>,
    /// One line for each file that failed, and for a storage that could
    /// not be reached.
    pub errors: Vec<String>,
    /// [`SyncHandle::stop`] stopped it.
    pub stopped: bool,
    pub set_aside: Vec<SetAside>,
}

pub struct SyncHandle {
    tx: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    /// Syncs with a lower number than this one stop.
    cancel_below: Arc<AtomicU64>,
    next_seq: u64,
}

impl SyncHandle {
    /// Starts the thread. It wakes the UI loop through `waker`.
    pub fn spawn(paths: Paths, waker: Arc<Waker>) -> Result<SyncHandle> {
        let (tx, rx) = mpsc::channel();
        let (ev_tx, events) = mpsc::channel();
        let cancel_below = Arc::new(AtomicU64::new(0));
        let cancel = cancel_below.clone();
        std::thread::Builder::new()
            .name("sync".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let runtime = match runtime {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!("sync thread: {e}");
                        return;
                    }
                };
                let worker = Worker {
                    paths,
                    tx: ev_tx,
                    waker,
                    cancel,
                };
                for command in rx {
                    runtime.block_on(worker.run(command));
                }
            })?;
        Ok(SyncHandle {
            tx,
            events,
            cancel_below,
            next_seq: 1,
        })
    }

    pub fn scan(&self, options: &Options) {
        let _ = self.tx.send(Command::Scan(options.clone()));
    }

    /// Asks for the Sync status of `games`, after the Syncs sent before.
    pub fn status(&self, options: &Options, games: Vec<Game>) {
        let options = options.clone();
        let _ = self.tx.send(Command::Status { options, games });
    }

    fn seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    /// Starts a Game sync of `games`, after the Syncs sent before it, and
    /// returns its number: its events carry it.
    /// With `clock` it sets the clock from the network first, and fails
    /// when it cannot.
    pub fn sync(&mut self, options: &Options, games: Vec<Game>, clock: bool) -> u64 {
        let seq = self.seq();
        let options = options.clone();
        let _ = self.tx.send(Command::Sync {
            options,
            games,
            clock,
            seq,
        });
        seq
    }

    /// Starts a Bulk sync of the games of `folder`, or of every Games entry
    /// with `None`. The Syncs sent before it stop first: its window replaces
    /// theirs, and their events carry an older number.
    pub fn bulk(&mut self, options: &Options, folder: Option<Emulator>) -> u64 {
        self.stop();
        let seq = self.seq();
        let options = options.clone();
        let _ = self.tx.send(Command::Bulk {
            options,
            folder,
            seq,
        });
        seq
    }

    /// Ends the Conflicts of the games of `choices`, after the Syncs sent
    /// before.
    pub fn resolve(&mut self, options: &Options, choices: Vec<(Game, Keep)>) -> u64 {
        let seq = self.seq();
        let options = options.clone();
        let _ = self.tx.send(Command::Resolve {
            options,
            choices,
            seq,
        });
        seq
    }

    /// Deletes the Savestates of `game`, after the Syncs sent before it.
    pub fn delete_states(&mut self, options: &Options, game: Game, remote: bool) -> u64 {
        let seq = self.seq();
        let options = options.clone();
        let _ = self.tx.send(Command::DeleteStates {
            options,
            game,
            remote,
            seq,
        });
        seq
    }

    /// Stops every Sync sent so far.
    pub fn stop(&self) {
        self.cancel_below.store(self.next_seq, Ordering::Relaxed);
    }

    pub fn drain(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

struct Worker {
    paths: Paths,
    tx: mpsc::Sender<Event>,
    waker: Arc<Waker>,
    cancel: Arc<AtomicU64>,
}

impl Worker {
    fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        self.waker.notify();
    }

    /// Save sync's folder in Kiln's folder: the records, and `tmp/` for
    /// the files being downloaded.
    fn record_dir(&self) -> PathBuf {
        self.paths.app_dir.join("sync")
    }

    async fn run(&self, command: Command) {
        let options = match command {
            Command::Scan(options) => {
                let record = Record::open(&self.record_dir(), &options.url);
                let recent = favourites::load(games::recent_file(&self.paths));
                let changed = scan::changed(&self.paths, &record, &recent, options.states);
                tracing::info!("scan: {} games to synchronise", changed.len());
                self.send(Event::Changed(changed));
                options
            }
            Command::Status { options, games } => {
                let record = Record::open(&self.record_dir(), &options.url);
                let started = std::time::Instant::now();
                let found: Vec<_> = games
                    .into_iter()
                    .map(|game| {
                        let status = match layout::game_files(&self.paths, &game.rom()) {
                            Ok(files) => Some(status::of(&record, &files, options.states)),
                            Err(Unsynced::SharedWith(other)) => Some(GameStatus::shared(other)),
                            Err(Unsynced::Unknown) => None,
                            Err(Unsynced::Failed(e)) => {
                                self.send(Event::Failed(format!("{}: {e}", game.label)));
                                None
                            }
                        };
                        (game.rompath, status)
                    })
                    .collect();
                tracing::info!("status of {} games in {:?}", found.len(), started.elapsed());
                self.send(Event::Status(found));
                return;
            }
            Command::Sync {
                options,
                games,
                clock,
                seq,
            } => {
                let report = match clock.then(crate::console::clock::sync) {
                    Some(Err(e)) => {
                        Self::failed(&anyhow::Error::new(e).context("setting the clock"))
                    }
                    _ => {
                        let games = games.into_iter().map(|g| (g, None)).collect();
                        self.sync(&options, games, seq, Skip::None).await
                    }
                };
                self.send(Event::Finished { seq, report });
                options
            }
            Command::Bulk {
                options,
                folder,
                seq,
            } => {
                // The Games entries are listed here, because the UI lists
                // them only when the Games page opens.
                let emulators = match folder {
                    Some(emu) => vec![emu],
                    None => emulators::folders(&self.paths, &emulators::all())
                        .into_iter()
                        .map(|(emu, _)| emu)
                        .collect(),
                };
                let games = emulators
                    .iter()
                    .flat_map(games::all)
                    .map(|rom| (Game::of(&rom), None))
                    .collect();
                let report = self.sync(&options, games, seq, Skip::Untouched).await;
                self.send(Event::Finished { seq, report });
                options
            }
            Command::Resolve {
                options,
                choices,
                seq,
            } => {
                let games = choices.into_iter().map(|(g, k)| (g, Some(k))).collect();
                let report = self.sync(&options, games, seq, Skip::None).await;
                self.send(Event::Finished { seq, report });
                options
            }
            Command::DeleteStates {
                options,
                game,
                remote,
                seq,
            } => {
                let report = self.delete_states(&options, &game, remote, seq).await;
                self.send(Event::Finished { seq, report });
                options
            }
        };
        let record = Record::open(&self.record_dir(), &options.url);
        self.send(Event::Conflicts(conflicts(&self.paths, &record)));
    }

    fn stop(&self, seq: u64) -> Stop<'_> {
        Stop {
            cancel: &self.cancel,
            seq,
        }
    }

    /// A [`Run`] on `share`, with the record of the storage at
    /// `options.url`.
    fn start<'a>(&'a self, share: &'a dyn Share, options: &'a Options, seq: u64) -> Run<'a> {
        Run {
            stop: self.stop(seq),
            share,
            record: Record::open(&self.record_dir(), &options.url),
            tmp: self.record_dir().join("tmp"),
            options,
            report: Report::default(),
        }
    }

    /// A report of the error `e` alone.
    fn failed(e: &anyhow::Error) -> Report {
        Report {
            errors: vec![format!("{e:#}")],
            ..Report::default()
        }
    }

    /// A Game sync of each game that Kiln synchronises, or with a [`Keep`]
    /// the end of its Conflicts. The record keeps the games it has files
    /// of, for the scan at start: a Bulk sync would add every game.
    async fn sync(
        &self,
        options: &Options,
        games: Vec<(Game, Option<Keep>)>,
        seq: u64,
        skip: Skip,
    ) -> Report {
        let stop = self.stop(seq);
        let mut found = Vec::new();
        // The games whose files cannot be read are left out of the Sync,
        // and named in its errors.
        let mut skipped = Vec::new();
        for (game, keep) in games {
            if stop.cancelled() {
                return Report {
                    stopped: true,
                    ..Report::default()
                };
            }
            match layout::game_files(&self.paths, &game.rom()) {
                Ok(files) => found.push((game, keep, files)),
                Err(Unsynced::Failed(e)) => skipped.push(format!("{}: {e}", game.label)),
                Err(Unsynced::Unknown | Unsynced::SharedWith(_)) => {}
            }
        }
        let share = match self.open(&options.url) {
            Ok(share) => share,
            Err(e) => return Self::failed(&e),
        };
        let mut run = self.start(share.as_ref(), options, seq);
        let mut listings = Listings::new(share.as_ref());
        for (done, (game, keep, files)) in found.iter().enumerate() {
            if run.stop.cancelled() {
                run.report.stopped = true;
                break;
            }
            self.send(Event::Progress {
                seq,
                label: game.label.clone(),
                done,
                total: found.len(),
            });
            if skip == Skip::Untouched
                && !recorded(&run.record, files)
                && !listings.any_file(files).await
            {
                continue;
            }
            // A game with a file here is kept before its Sync, so a first
            // upload that fails is tried again by the scan at connect.
            if on_console(files) {
                run.record.add_game(game);
            }
            run.game(game, files, *keep).await;
            if recorded(&run.record, files) {
                run.record.add_game(game);
            }
            if run.report.stopped {
                break;
            }
        }
        run.save_record();
        let mut report = run.report;
        report.errors.extend(skipped);
        report
    }

    /// Deletes the Savestates of `game` on this console, and with
    /// `remote` on the storage too ([`Run::delete_states`]).
    async fn delete_states(
        &self,
        options: &Options,
        game: &Game,
        remote: bool,
        seq: u64,
    ) -> Report {
        let files = match layout::game_files(&self.paths, &game.rom()) {
            Ok(files) => files,
            Err(Unsynced::Failed(e)) => {
                return Self::failed(&anyhow::anyhow!("{}: {e}", game.label));
            }
            Err(Unsynced::Unknown | Unsynced::SharedWith(_)) => {
                return delete_unsynced(&self.paths, game);
            }
        };
        if !remote {
            let mut record = Record::open(&self.record_dir(), &options.url);
            let result =
                delete_local(&mut record, &game.label, &files).and_then(|()| record.save());
            return result
                .err()
                .map_or_else(Report::default, |e| Self::failed(&e));
        }
        let share = match self.open(&options.url) {
            Ok(share) => share,
            Err(e) => return Self::failed(&e),
        };
        let mut run = self.start(share.as_ref(), options, seq);
        run.delete_states(&game.label, &files).await;
        run.save_record();
        run.report
    }

    /// The share at `url`, with the logins of `credentials.toml` as they
    /// are now.
    fn open(&self, url: &str) -> Result<Box<dyn transport::share::Share>> {
        let finder = crate::finder::model::paths::Paths::new(&self.paths.app_dir);
        let credentials = Arc::new(Credentials::load(&finder.credentials));
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .build()
            .context("building the HTTP client")?;
        let ctx = transport::Context {
            paths: finder,
            http,
            session: None,
            credentials,
        };
        crate::finder::opener::open_share(url, &ctx)
    }
}

/// The games a Sync passes over.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Skip {
    /// None: each game was asked for.
    None,
    /// The games with no file on either side and none in the record. A
    /// Bulk sync has thousands of them, and each would cost requests.
    Untouched,
}

/// Whether the Sync `seq` was stopped.
struct Stop<'a> {
    cancel: &'a AtomicU64,
    seq: u64,
}

impl Stop<'_> {
    fn cancelled(&self) -> bool {
        self.seq < self.cancel.load(Ordering::Relaxed)
    }

    /// Resolves once the Sync is stopped.
    async fn stopped(&self) {
        while !self.cancelled() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Whether the game has a Save or a Savestate on this console.
fn on_console(files: &GameFiles) -> bool {
    files
        .files
        .iter()
        .any(|p| files.saves.path(p.kind).exists())
        || files.states.names().is_ok_and(|names| !names.is_empty())
}

/// Whether the record has a file of the game, in step or in Conflict.
fn recorded(record: &Record, files: &GameFiles) -> bool {
    let dir = &files.states_folder.dir;
    let saves = files
        .files
        .iter()
        .any(|p| record.get(&p.remote).is_some() || record.in_conflict(&p.remote));
    saves
        || record
            .paths_under(dir)
            .chain(record.conflicts_under(dir))
            .any(|p| files.states.owns(&p[dir.len()..]))
}

/// The games of the record with files in Conflict.
fn conflicts(paths: &Paths, record: &Record) -> Vec<Conflict> {
    if !record.has_conflicts() {
        return Vec::new();
    }
    record
        .games()
        .filter_map(|game| {
            let files = layout::game_files(paths, &game.rom()).ok()?;
            conflict_of(record, game, &files)
        })
        .collect()
}

/// The Conflict of `game`, when it has files in Conflict.
fn conflict_of(record: &Record, game: &Game, files: &GameFiles) -> Option<Conflict> {
    let saves = files
        .files
        .iter()
        .filter(|placed| record.in_conflict(&placed.remote))
        .map(|placed| {
            let save = Save {
                saves: &files.saves,
                kind: placed.kind,
            };
            let here = save.stamp().ok().flatten().map(|stamp| FileCopy {
                time: Some(stamp.mtime / 1_000_000_000),
                size: save.read().ok().map(|data| data.len() as u64),
            });
            (placed.remote.as_str(), GameFile::Save(placed.kind), here)
        });
    let folder = &files.states_folder;
    let states = record.conflicts_under(&folder.dir).filter_map(|path| {
        let name = &path[folder.dir.len()..];
        let part = GameFile::State(files.states.file(name)?);
        let state = State {
            states: &files.states,
            name,
        };
        let here = state.stamp().ok().flatten().map(|stamp| FileCopy {
            time: Some(stamp.mtime / 1_000_000_000),
            size: Some(stamp.size),
        });
        Some((path, part, here))
    });
    let found: Vec<ConflictFile> = saves
        .chain(states)
        .filter_map(|(path, part, here)| {
            let theirs = record.conflict(path)?;
            Some(ConflictFile {
                file: part,
                here,
                there: FileCopy {
                    time: theirs.time,
                    size: theirs.size,
                },
                writer: theirs.writer.clone(),
                unusable: theirs.unusable,
            })
        })
        .collect();
    if found.is_empty() {
        return None;
    }
    Some(Conflict {
        game: game.clone(),
        files: found,
    })
}

/// Deletes the game's Savestates on the card, and gives the paths on the
/// storage that the record has of them.
fn delete_here(record: &mut Record, label: &str, files: &GameFiles) -> Result<Vec<String>> {
    files
        .states
        .delete_all()
        .with_context(|| format!("{label}: deleting the savestates"))?;
    let dir = &files.states_folder.dir;
    Ok(record
        .paths_under(dir)
        .filter(|p| files.states.owns(&p[dir.len()..]))
        .map(str::to_owned)
        .collect())
}

/// Deletes the game's Savestates on this console only. The record declines
/// the versions it had, so no Sync downloads them again.
fn delete_local(record: &mut Record, label: &str, files: &GameFiles) -> Result<()> {
    for path in delete_here(record, label, files)? {
        record.decline(&path);
    }
    Ok(())
}

/// Deletes the Savestates of a game whose files Kiln does not synchronise.
/// The record has none of them, so only this console's copies go.
fn delete_unsynced(paths: &Paths, game: &Game) -> Report {
    match savestates::of(paths, &game.rom()).map(|states| states.delete_all()) {
        Some(Err(e)) => Worker::failed(
            &anyhow::Error::new(e).context(format!("{}: deleting the savestates", game.label)),
        ),
        _ => Report::default(),
    }
}

/// What a Sync does with the auto state of a game and its thumbnail. The
/// auto state holds a copy of the cartridge RAM, so it goes with the
/// game's Save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Auto {
    /// It is synchronised as any Savestate.
    Sync,
    /// The Save is in Conflict, and the auto state waits for the choice.
    Hold,
    /// The user kept this copy of the Save, and the auto state follows it.
    Follow(Keep),
}

/// One Sync with a storage: what every file of it needs.
struct Run<'a> {
    stop: Stop<'a>,
    share: &'a dyn Share,
    record: Record,
    tmp: PathBuf,
    options: &'a Options,
    report: Report,
}

impl Run<'_> {
    fn save_record(&mut self) {
        if let Err(e) = self.record.save() {
            self.report.errors.push(format!("{e:#}"));
        }
    }

    fn error(&mut self, label: &str, e: &anyhow::Error) {
        tracing::warn!("{label}: {e:#}");
        self.report.errors.push(format!("{label}: {e:#}"));
    }

    /// The Sync of one file of the game `label`, or with a [`Keep`] the
    /// end of its Conflict. `None` when an error or a stop ended it.
    async fn file(&mut self, label: &str, pair: &Pair<'_>, keep: Option<Keep>) -> Option<Outcome> {
        let (share, record, tmp) = (self.share, &mut self.record, &self.tmp);
        let work = async move {
            match keep {
                Some(keep) => file::resolve(share, pair, record, tmp, keep).await,
                None => file::sync(share, pair, record, tmp).await,
            }
        };
        let result = tokio::select! {
            r = work => r,
            () = self.stop.stopped() => {
                self.report.stopped = true;
                return None;
            }
        };
        self.save_record();
        match result {
            Ok(outcome) => {
                tracing::info!("{}: {outcome:?}", pair.remote);
                Some(outcome)
            }
            Err(e) => {
                self.error(label, &e.context(pair.remote.to_owned()));
                None
            }
        }
    }

    /// The Game sync of `game`: its Saves, then its Savestates, then the
    /// auto state set aside when a Save came that is newer than it. With a
    /// [`Keep`], only the files in Conflict, each ending with that copy.
    async fn game(&mut self, game: &Game, files: &GameFiles, keep: Option<Keep>) {
        let label = game.label.as_str();
        let srm_path = files.files.iter().find(|p| p.kind == Kind::Srm);
        let srm_in_conflict =
            |record: &Record| srm_path.is_some_and(|p| record.in_conflict(&p.remote));
        let srm_was_in_conflict = srm_in_conflict(&self.record);
        let mut srm = None;
        let mut uploaded = Vec::new();
        let mut downloaded = Vec::new();
        for placed in &files.files {
            if keep.is_some() && !self.record.in_conflict(&placed.remote) {
                continue;
            }
            let save = Save {
                saves: &files.saves,
                kind: placed.kind,
            };
            let pair = Pair {
                remote: &placed.remote,
                local: &save,
                usable: &file::any_version,
            };
            let outcome = self.file(label, &pair, keep).await;
            if self.report.stopped {
                return;
            }
            if placed.kind == Kind::Srm {
                srm = outcome;
            }
            match outcome {
                Some(Outcome::Uploaded) => uploaded.push(files.saves.file_name(placed.kind)),
                Some(Outcome::Downloaded) => downloaded.push(files.saves.file_name(placed.kind)),
                _ => {}
            }
        }
        self.write_writers(label, &files.saves_folder, &uploaded, None)
            .await;
        self.describe_saves(label, files, &downloaded).await;
        let auto_rule = match keep {
            _ if srm_in_conflict(&self.record) => Auto::Hold,
            Some(keep) if srm_was_in_conflict => Auto::Follow(keep),
            _ => Auto::Sync,
        };
        let auto = if self.options.states {
            self.states(label, files, keep, auto_rule).await
        } else {
            None
        };
        if self.report.stopped {
            return;
        }
        // An auto state that did not change here and did not come with
        // the Save is older than the Save: RetroArch would load it, with
        // its old copy of the cartridge RAM, and write that over the Save.
        let auto_kept = matches!(
            auto,
            Some(Outcome::Downloaded | Outcome::Uploaded | Outcome::Conflict)
        );
        if srm == Some(Outcome::Downloaded) && !auto_kept {
            self.set_aside_auto(label, files).await;
        }
        if let Some(conflict) = conflict_of(&self.record, game, files) {
            self.report.conflicts.push(conflict);
        }
    }

    /// Keeps in the record the writers of the game's Saves in Conflict,
    /// and of those `downloaded`.
    async fn describe_saves(&mut self, label: &str, files: &GameFiles, downloaded: &[String]) {
        let mut names: Vec<String> = files
            .files
            .iter()
            .filter(|placed| self.record.in_conflict(&placed.remote))
            .map(|placed| files.saves.file_name(placed.kind))
            .collect();
        names.extend(downloaded.iter().cloned());
        if names.is_empty() {
            return;
        }
        let folder = &files.saves_folder;
        // The writers only name the consoles in the status and the conflict
        // dialog. A file that came in step is not an error without them.
        match writers::read(self.share, &folder.writers, &self.tmp).await {
            Ok((theirs, _)) => self.describe(folder, &names, &theirs),
            Err(e) => tracing::warn!("{label}: writers: {e:#}"),
        }
    }

    /// Keeps in the record the writer of each file `names` of `folder`:
    /// of the storage's copy of a file in Conflict, and of the copy in
    /// step of a file that is not, unless this console wrote it.
    fn describe(&mut self, folder: &Folder, names: &[String], theirs: &Writers) {
        for name in names {
            let path = folder.file(name);
            if let Some(seen) = self.record.conflict(&path) {
                let hash = self.record.remote_hash(&path, &seen.version);
                let writer = theirs.of(name, &seen.version, hash).cloned();
                self.record.describe_conflict(&path, writer);
            } else if let Some(entry) = self.record.get(&path)
                && entry.writer.is_none()
                && let Some(writer) = theirs.of(name, &entry.version, Some(&entry.hash))
            {
                let console = writer.console.clone();
                self.record.set_writer(&path, &console);
            }
        }
    }

    /// The Sync of the game's Savestates of this console's core, or with a
    /// [`Keep`] of those in Conflict. `auto_rule` says what happens to the
    /// auto state. Gives what it did with the auto state.
    async fn states(
        &mut self,
        label: &str,
        files: &GameFiles,
        keep: Option<Keep>,
        auto_rule: Auto,
    ) -> Option<Outcome> {
        let states = &files.states;
        let folder = &files.states_folder;
        let core = &files.core;
        let auto_name = states.auto_name();
        let auto_names = [auto_name.clone(), format!("{auto_name}.png")];
        // The files here, the files of the last Sync, and the files on
        // the storage that this core wrote; or those in Conflict.
        let mut names: BTreeSet<String> = if keep.is_some() {
            let mut names: BTreeSet<String> = self
                .record
                .conflicts_under(&folder.dir)
                .map(|p| &p[folder.dir.len()..])
                .filter(|n| states.owns(n))
                .map(str::to_owned)
                .collect();
            if let Auto::Follow(_) = auto_rule {
                names.extend(auto_names.iter().cloned());
            }
            if names.is_empty() {
                return None;
            }
            names
        } else {
            match states.names() {
                Ok(names) => names.into_iter().collect(),
                Err(e) => {
                    self.error(label, &e.into());
                    return None;
                }
            }
        };
        let id = match core.identity() {
            Ok(id) => id,
            Err(e) => {
                let e = anyhow::Error::new(e).context(format!("reading {}", core.so.display()));
                self.error(label, &e);
                return None;
            }
        };
        let tag = CoreTag {
            name: core.library_name.clone(),
            hash: id.hash,
            version: core.display_version.clone(),
            library_version: id.version,
        };
        let theirs = match writers::read(self.share, &folder.writers, &self.tmp).await {
            Ok((w, _)) => w,
            Err(e) => {
                self.error(label, &e);
                return None;
            }
        };
        if keep.is_none() {
            names.extend(
                self.record
                    .paths_under(&folder.dir)
                    .map(|p| &p[folder.dir.len()..])
                    .filter(|n| states.owns(n))
                    .map(str::to_owned),
            );
            names.extend(theirs.names().filter(|n| states.owns(n)).map(str::to_owned));
        }
        if auto_rule == Auto::Hold {
            for name in &auto_names {
                names.remove(name);
            }
        }
        let mut auto = None;
        let mut uploaded = Vec::new();
        for name in &names {
            let remote = folder.file(name);
            let local = State { states, name };
            let usable = |version: &str| match theirs.entry(name) {
                Some(w) if !w.core.as_ref().is_some_and(|c| compat::loads(&tag, c)) => Load::No,
                Some(w) if w.version == version => Load::Yes,
                Some(w) => w.hash.clone().map_or(Load::No, Load::IfHash),
                None => Load::No,
            };
            let pair = Pair {
                remote: &remote,
                local: &local,
                usable: &usable,
            };
            if let Auto::Follow(kept) = auto_rule
                && auto_names.contains(name)
                && !self.record.in_conflict(&remote)
            {
                match self.follow(&remote, kept, &usable).await {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        self.error(label, &e.context(remote.clone()));
                        continue;
                    }
                }
            }
            let outcome = self.file(label, &pair, keep).await;
            if self.report.stopped {
                break;
            }
            if *name == auto_name {
                auto = outcome;
            }
            if outcome == Some(Outcome::Uploaded) {
                uploaded.push(name.clone());
            }
        }
        self.write_writers(label, folder, &uploaded, Some(tag))
            .await;
        let names: Vec<String> = names.into_iter().collect();
        self.describe(folder, &names, &theirs);
        auto
    }

    /// Makes the file at `remote`, the auto state or its thumbnail, follow
    /// the copy of the Save the user kept. Gives whether it gets its Sync.
    ///
    /// A storage's copy that changed since the last Sync goes with the
    /// storage's Save. Keeping that Save, the copy becomes a Conflict that
    /// ends with it. Keeping this console's Save, the record declines it,
    /// and the copy here replaces it. A storage's copy that did not change
    /// is the old one of both consoles. Keeping the storage's Save, the
    /// copy here gets no Sync, and is set aside with the old one.
    async fn follow(
        &mut self,
        remote: &str,
        kept: Keep,
        usable: &dyn Fn(&str) -> Load,
    ) -> Result<bool> {
        let version = self.share.version(remote).await?;
        let known = self.record.get(remote).map(|e| e.version.as_str());
        let Some(version) = version.filter(|v| Some(v.as_str()) != known) else {
            return Ok(kept == Keep::Here);
        };
        match kept {
            Keep::Here => self.record.decline_version(remote, &version),
            Keep::There => {
                let (yes, _) = file::loads(
                    self.share,
                    remote,
                    usable,
                    &mut self.record,
                    &self.tmp,
                    &version,
                )
                .await?;
                self.record.mark_conflict(remote, &version, !yes);
            }
        }
        Ok(true)
    }

    /// Writes this console as the writer of the files `names` of `folder`,
    /// at the versions the record has now.
    async fn write_writers(
        &mut self,
        label: &str,
        folder: &layout::Folder,
        names: &[String],
        core: Option<CoreTag>,
    ) {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs());
        let entries: Vec<(&str, Writer)> = names
            .iter()
            .filter_map(|name| {
                let entry = self.record.get(&folder.file(name))?;
                let writer = Writer {
                    version: entry.version.clone(),
                    hash: Some(entry.hash.clone()),
                    console: self.options.console.clone(),
                    core: core.clone(),
                    time,
                };
                Some((name.as_str(), writer))
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        for (name, _) in &entries {
            self.record
                .set_writer(&folder.file(name), &self.options.console);
        }
        let update = writers::update(self.share, &folder.writers, &self.tmp, |w| {
            for (name, writer) in &entries {
                w.set(name, writer.clone());
            }
        });
        if let Err(e) = update.await {
            self.error(label, &e);
        }
    }

    /// Deletes the game's Savestates on this console. The record declines
    /// the versions it had, so no Sync brings them back. The storage's
    /// copies that are still the ones this console had are deleted too.
    /// A newer copy from another console stays, and comes down at the
    /// next Sync.
    async fn delete_states(&mut self, label: &str, files: &GameFiles) {
        let paths = match delete_here(&mut self.record, label, files) {
            Ok(paths) => paths,
            Err(e) => {
                self.error(label, &e);
                return;
            }
        };
        let folder = &files.states_folder;
        let mut deleted = Vec::new();
        for path in &paths {
            let known = self.record.get(path).map(|e| e.version.clone());
            let share = self.share;
            let result = async {
                if self.stop.cancelled() || share.version(path).await? != known {
                    return anyhow::Ok(false);
                }
                share.delete(path).await?;
                Ok(true)
            };
            match result.await {
                Ok(true) => {
                    self.record.forget(path);
                    deleted.push(path[folder.dir.len()..].to_owned());
                }
                Ok(false) => self.record.decline(path),
                Err(e) => {
                    self.record.decline(path);
                    self.error(label, &e.context(path.clone()));
                }
            }
        }
        self.report.stopped = self.stop.cancelled();
        if deleted.is_empty() {
            return;
        }
        let update = writers::update(self.share, &folder.writers, &self.tmp, |w| {
            for name in &deleted {
                w.remove(name);
            }
        });
        if let Err(e) = update.await {
            self.error(label, &e);
        }
    }

    /// Renames the auto state of the game to `.bak`, and declines its
    /// copy on the storage, which is the same old state.
    async fn set_aside_auto(&mut self, label: &str, files: &GameFiles) {
        match files.states.set_aside_auto() {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                self.error(label, &e.into());
                return;
            }
        }
        self.record
            .decline(&files.states_folder.file(&files.states.auto_name()));
        self.save_record();
        let console = self.save_writer(files);
        tracing::info!("{label}: the auto state is older than the Save of {console:?}");
        self.report.set_aside.push(SetAside {
            label: label.to_owned(),
            console,
        });
    }

    /// The Console name of the console that wrote the game's Save that
    /// this Sync downloaded, as the record keeps it.
    fn save_writer(&self, files: &GameFiles) -> Option<String> {
        let name = files.saves.file_name(Kind::Srm);
        let entry = self.record.get(&files.saves_folder.file(&name))?;
        entry.writer.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::transport::test::memory::Memory;
    use crate::library::retroarch::{Core, GameFiles as Files};

    /// A console with one GBA game and its core, in a folder of its own.
    struct Console {
        dir: PathBuf,
        files: GameFiles,
        options: Options,
        cancel: AtomicU64,
        record: Option<Record>,
    }

    const SRM: &str = "Saves/gba/Game.srm";
    const STATE1: &str = "Savestates/gba/gpSP/Game.state1";
    const AUTO: &str = "Savestates/gba/gpSP/Game.state.auto";

    impl Console {
        fn new(name: &str, core: &[u8]) -> Console {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-thread-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir");
            let so = dir.join("gpsp_libretro.so");
            std::fs::write(&so, core).expect("core");
            let core = Core {
                library_name: "gpSP".into(),
                so,
                display_version: Some("1.2".into()),
            };
            let files = layout::placed(
                12,
                Files {
                    core,
                    saves: dir.join("saves/gpSP"),
                    states: Some(dir.join("states/gpSP")),
                    stem: "Game".into(),
                    save: crate::library::retroarch::SaveAdapter::Srm,
                },
            )
            .expect("files");
            let options = Options {
                url: "memory://".into(),
                console: format!("Console {name}"),
                states: true,
            };
            let record = Some(Record::open(&dir.join("sync"), &options.url));
            Console {
                dir,
                files,
                options,
                cancel: AtomicU64::new(0),
                record,
            }
        }

        fn run<'a>(&'a mut self, share: &'a Memory) -> Run<'a> {
            Run {
                stop: Stop {
                    cancel: &self.cancel,
                    seq: 1,
                },
                share,
                record: self.record.take().expect("record"),
                tmp: self.dir.join("tmp"),
                options: &self.options,
                report: Report::default(),
            }
        }

        fn sync(&mut self, share: &Memory) -> Report {
            self.game(share, None)
        }

        fn resolve(&mut self, share: &Memory, keep: Keep) -> Report {
            self.game(share, Some(keep))
        }

        fn game(&mut self, share: &Memory, keep: Option<Keep>) -> Report {
            let files = self.files.clone();
            let game = Game {
                label: "Game".into(),
                launch: PathBuf::from("launch.sh"),
                rompath: PathBuf::from("Roms/GBA/Game.gba"),
            };
            let (record, report) = block_on(async {
                let mut run = self.run(share);
                run.game(&game, &files, keep).await;
                (run.record, run.report)
            });
            self.record = Some(record);
            report
        }

        fn save(&self) -> Option<Vec<u8>> {
            self.files.saves.read(Kind::Srm).expect("read")
        }

        fn delete_states(&mut self, share: &Memory) -> Report {
            let files = self.files.clone();
            let (record, report) = block_on(async {
                let mut run = self.run(share);
                run.delete_states("Game", &files).await;
                (run.record, run.report)
            });
            self.record = Some(record);
            report
        }

        fn state(&self, name: &str) -> Option<Vec<u8>> {
            std::fs::read(self.files.states.path(name)).ok()
        }

        fn put_state(&self, name: &str, data: &[u8]) {
            self.files.states.write(name, data).expect("write");
        }

        fn put_save(&self, data: &[u8]) {
            self.files.saves.write(Kind::Srm, data).expect("write");
        }

        fn writers(&self, share: &Memory, folder: &str) -> writers::Writers {
            let tmp = self.dir.join("tmp");
            block_on(writers::read(share, folder, &tmp))
                .expect("read")
                .0
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn savestates_go_to_consoles_with_the_same_core() {
        let share = Memory::default();
        let mut a = Console::new("a", b"gpSP build 1");
        a.put_save(b"sram");
        a.put_state("Game.state1", b"slot 1");
        a.put_state("Game.state1.png", b"thumbnail");
        a.put_state("Other.state1", b"another game");
        let report = a.sync(&share);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(share.data(STATE1).as_deref(), Some(&b"slot 1"[..]));
        assert!(share.data("Savestates/gba/gpSP/Other.state1").is_none());
        let w = a.writers(&share, ".kiln/Savestates/gba/gpSP/Game.json");
        let v = share.version_now(STATE1).expect("version");
        let writer = w.of("Game.state1", &v, None).expect("writer");
        assert_eq!(writer.console, "Console a");
        let core = writer.core.as_ref().expect("core");
        assert_eq!(
            (core.name.as_str(), core.version.as_deref()),
            ("gpSP", Some("1.2"))
        );
        let w = a.writers(&share, ".kiln/Saves/gba/Game.json");
        assert!(
            w.of("Game.srm", &share.version_now(SRM).expect("v"), None)
                .is_some()
        );

        // The same core gets them, another build of it does not.
        let mut b = Console::new("b", b"gpSP build 1");
        assert!(b.sync(&share).errors.is_empty());
        assert_eq!(b.state("Game.state1").as_deref(), Some(&b"slot 1"[..]));
        assert_eq!(
            b.state("Game.state1.png").as_deref(),
            Some(&b"thumbnail"[..])
        );
        let mut c = Console::new("c", b"gpSP build 2");
        assert!(c.sync(&share).errors.is_empty());
        assert_eq!(c.state("Game.state1"), None);
        assert!(
            c.dir.join("saves/gpSP/Game.srm").is_file(),
            "the Save comes"
        );
        // A state of its own over the other build's is a Conflict.
        c.put_state("Game.state1", b"build 2 slot 1");
        let report = c.sync(&share);
        let labels: Vec<_> = report
            .conflicts
            .iter()
            .map(|c| c.game.label.as_str())
            .collect();
        assert_eq!(labels, ["Game"]);
        assert!(report.conflicts[0].unusable());
        assert_eq!(share.data(STATE1).as_deref(), Some(&b"slot 1"[..]));
    }

    /// Another protocol gives the same bytes another version, as when one
    /// console reaches the storage over WebDAV and another over FTP.
    #[test]
    fn a_savestate_read_over_another_protocol_keeps_its_writer() {
        let share = Memory::default();
        let mut a = Console::new("pa", b"core");
        a.put_save(b"sram");
        a.put_state("Game.state1", b"slot 1");
        a.put_state("Game.state.auto", b"auto");
        a.sync(&share);
        for path in [SRM, STATE1, AUTO] {
            let data = share.data(path).expect("data");
            share.add(path, &data);
        }
        // A console with no copy gets it.
        let mut b = Console::new("pb", b"core");
        assert!(b.sync(&share).errors.is_empty());
        assert_eq!(b.state("Game.state1").as_deref(), Some(&b"slot 1"[..]));
        // A console with the same bytes is in step.
        let mut c = Console::new("pc", b"core");
        c.put_state("Game.state.auto", b"auto");
        let report = c.sync(&share);
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        // A console with other bytes is in Conflict, and the dialog
        // names the writer of each copy.
        let mut d = Console::new("pd", b"core");
        d.put_save(b"other sram");
        d.put_state("Game.state1", b"other slot 1");
        let report = d.sync(&share);
        let conflict = &report.conflicts[0];
        let files: Vec<_> = conflict
            .files
            .iter()
            .map(|f| (f.file, f.writer.as_ref().map(|w| w.console.as_str())))
            .collect();
        let slot1 = crate::library::savestates::StateFile {
            slot: crate::library::savestates::Slot::Number(1),
            thumbnail: false,
        };
        assert_eq!(
            files,
            [
                (GameFile::Save(Kind::Srm), Some("Console pa")),
                (GameFile::State(slot1), Some("Console pa"))
            ]
        );
        assert!(!conflict.unusable());
    }

    #[test]
    fn an_auto_state_older_than_a_new_save_is_set_aside() {
        let share = Memory::default();
        let mut a = Console::new("aa", b"core");
        let mut b = Console::new("ab", b"core");
        a.put_save(b"day 1");
        a.put_state("Game.state.auto", b"auto day 1");
        a.sync(&share);
        b.sync(&share);
        assert_eq!(
            b.state("Game.state.auto").as_deref(),
            Some(&b"auto day 1"[..])
        );
        // Console a plays on a firmware that writes no auto state.
        a.put_save(b"day 2");
        a.sync(&share);
        let report = b.sync(&share);
        assert_eq!(
            report.set_aside,
            [SetAside {
                label: "Game".into(),
                console: Some("Console aa".into()),
            }]
        );
        assert_eq!(b.state("Game.state.auto"), None);
        assert_eq!(
            b.state("Game.state.auto.bak").as_deref(),
            Some(&b"auto day 1"[..])
        );
        // The old auto state does not come back, and the next one goes up.
        assert!(b.sync(&share).set_aside.is_empty());
        assert_eq!(b.state("Game.state.auto"), None);
        b.put_state("Game.state.auto", b"auto day 3");
        b.sync(&share);
        assert_eq!(share.data(AUTO).as_deref(), Some(&b"auto day 3"[..]));
        // An auto state that came with the Save stays.
        a.sync(&share);
        assert_eq!(
            a.state("Game.state.auto").as_deref(),
            Some(&b"auto day 3"[..])
        );
    }

    #[test]
    fn a_bulk_stops_the_syncs_sent_before_it() {
        let waker = Arc::new(Waker::new().expect("waker"));
        let mut handle = SyncHandle::spawn(crate::os::paths(), waker).expect("sync thread");
        let options = Options {
            url: String::new(),
            console: "console".into(),
            states: false,
        };
        let running = handle.sync(&options, Vec::new(), false);
        let bulk = handle.bulk(&options, None);
        assert!(bulk > running, "the Bulk takes a newer number");
        let stopped = |seq| {
            Stop {
                cancel: &handle.cancel_below,
                seq,
            }
            .cancelled()
        };
        assert!(stopped(running), "the Sync before the Bulk is stopped");
        assert!(!stopped(bulk), "the Bulk itself is not stopped");
    }

    #[test]
    fn the_record_keeps_only_games_with_files() {
        let share = Memory::default();
        let mut a = Console::new("ra", b"core");
        let mut b = Console::new("rb", b"core");
        let mut c = Console::new("rc", b"other core");
        a.sync(&share);
        assert!(!recorded(a.record.as_ref().expect("record"), &a.files));
        a.put_state("Game.state1", b"slot 1");
        a.sync(&share);
        assert!(recorded(a.record.as_ref().expect("record"), &a.files));
        // A Savestate of another core does not come down.
        c.sync(&share);
        assert!(!recorded(c.record.as_ref().expect("record"), &c.files));
        b.put_save(b"sram");
        b.sync(&share);
        assert!(recorded(b.record.as_ref().expect("record"), &b.files));
    }

    #[test]
    fn the_record_keeps_who_wrote_each_copy_in_step() {
        let share = Memory::default();
        let mut a = Console::new("wa", b"core");
        let mut b = Console::new("wb", b"core");
        a.put_save(b"sram");
        a.put_state("Game.state1", b"slot 1");
        a.sync(&share);
        b.sync(&share);
        for (console, how) in [(&a, "uploaded"), (&b, "downloaded")] {
            let record = console.record.as_ref().expect("record");
            for path in [SRM, STATE1] {
                let entry = record.get(path).expect("entry");
                assert_eq!(entry.writer.as_deref(), Some("Console wa"), "{how} {path}");
                assert!(entry.synced.is_some(), "{how} {path}");
            }
        }
        // b plays: its copy goes up, and b is its writer.
        b.put_save(b"sram of b");
        b.sync(&share);
        let record = b.record.as_ref().expect("record");
        let entry = record.get(SRM).expect("entry");
        assert_eq!(entry.writer.as_deref(), Some("Console wb"));
    }

    #[test]
    fn the_record_times_a_file_by_the_sync_that_brought_it_in_step() {
        let share = Memory::default();
        let mut a = Console::new("ta", b"core");
        a.put_save(b"sram");
        let seconds = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_secs()
        };
        let before = seconds();
        a.sync(&share);
        let after = seconds();
        let record = a.record.as_ref().expect("record");
        let synced = record.get(SRM).and_then(|e| e.synced).expect("synced");
        assert!(
            before <= synced && synced <= after,
            "{synced} is not between {before} and {after}"
        );
    }

    /// Two consoles whose Save of the game changed on both since their
    /// last Sync: the storage has a's, b found the Conflict.
    fn save_in_conflict(name: &str) -> (Memory, Console, Console) {
        let share = Memory::default();
        let mut a = Console::new(&format!("{name}a"), b"core");
        let mut b = Console::new(&format!("{name}b"), b"core");
        a.put_save(b"day 1");
        a.put_state("Game.state.auto", b"auto day 1");
        a.sync(&share);
        b.sync(&share);
        a.put_save(b"day 2 on a");
        a.sync(&share);
        b.put_save(b"day 2 on b");
        let report = b.sync(&share);
        assert_eq!(report.conflicts.len(), 1);
        let conflict = &report.conflicts[0];
        let console = conflict.writer().map(|w| w.console.clone());
        assert_eq!(console, Some(format!("Console {name}a")));
        assert!(conflict.here().is_some() && !conflict.unusable());
        (share, a, b)
    }

    #[test]
    fn the_copy_kept_here_reaches_the_other_console() {
        let (share, mut a, mut b) = save_in_conflict("kh");
        let report = b.resolve(&share, Keep::Here);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.conflicts.is_empty());
        assert!(report.set_aside.is_empty());
        a.sync(&share);
        assert_eq!(a.save().as_deref(), Some(&b"day 2 on b"[..]));
        assert!(b.sync(&share).conflicts.is_empty());
    }

    #[test]
    fn keeping_the_storage_save_sets_the_old_auto_state_aside() {
        let (share, _a, mut b) = save_in_conflict("kt");
        let report = b.resolve(&share, Keep::There);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.conflicts.is_empty());
        assert_eq!(b.save().as_deref(), Some(&b"day 2 on a"[..]));
        assert_eq!(report.set_aside.len(), 1);
        assert_eq!(b.state("Game.state.auto"), None);
    }

    #[test]
    fn a_copy_written_after_the_dialog_keeps_the_conflict() {
        let (share, mut a, mut b) = save_in_conflict("kn");
        a.put_save(b"day 3 on a");
        a.sync(&share);
        let report = b.resolve(&share, Keep::Here);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(share.data(SRM).as_deref(), Some(&b"day 3 on a"[..]));
        assert_eq!(b.save().as_deref(), Some(&b"day 2 on b"[..]));
    }

    /// Like [`save_in_conflict`], but `a` writes an auto state with its
    /// Save, and `b`, whose game stopped without one, only its Save.
    fn save_and_auto_in_conflict(name: &str) -> (Memory, Console, Console) {
        let share = Memory::default();
        let mut a = Console::new(&format!("{name}a"), b"core");
        let mut b = Console::new(&format!("{name}b"), b"core");
        a.put_save(b"day 1");
        a.put_state("Game.state.auto", b"auto day 1");
        a.sync(&share);
        b.sync(&share);
        a.put_save(b"day 2 on a");
        a.put_state("Game.state.auto", b"auto day 2 on a");
        a.sync(&share);
        b.put_save(b"day 2 on b");
        assert_eq!(b.sync(&share).conflicts.len(), 1);
        assert_eq!(
            b.state("Game.state.auto").as_deref(),
            Some(&b"auto day 1"[..]),
            "the auto state waits for the choice of the Save"
        );
        (share, a, b)
    }

    #[test]
    fn the_auto_state_comes_with_the_storage_save_kept() {
        let (share, _a, mut b) = save_and_auto_in_conflict("at");
        let report = b.resolve(&share, Keep::There);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(b.save().as_deref(), Some(&b"day 2 on a"[..]));
        assert_eq!(
            b.state("Game.state.auto").as_deref(),
            Some(&b"auto day 2 on a"[..])
        );
        assert!(report.set_aside.is_empty());
    }

    #[test]
    fn the_storage_auto_state_goes_with_the_storage_save_discarded() {
        let (share, mut a, mut b) = save_and_auto_in_conflict("ah");
        let report = b.resolve(&share, Keep::Here);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            b.state("Game.state.auto").as_deref(),
            Some(&b"auto day 1"[..])
        );
        assert!(b.sync(&share).conflicts.is_empty());
        assert_eq!(
            b.state("Game.state.auto").as_deref(),
            Some(&b"auto day 1"[..]),
            "a's auto state does not come later"
        );
        a.sync(&share);
        assert_eq!(a.save().as_deref(), Some(&b"day 2 on b"[..]));
        assert_ne!(
            a.state("Game.state.auto").as_deref(),
            Some(&b"auto day 2 on a"[..]),
            "a does not load its auto state over b's Save"
        );
    }

    #[test]
    fn an_auto_state_written_with_the_save_discarded_is_set_aside() {
        let share = Memory::default();
        let mut a = Console::new("asa", b"core");
        let mut b = Console::new("asb", b"core");
        a.put_save(b"day 1");
        a.put_state("Game.state.auto", b"auto day 1");
        a.sync(&share);
        b.sync(&share);
        a.put_save(b"day 2 on a");
        a.sync(&share);
        b.put_save(b"day 2 on b");
        b.put_state("Game.state.auto", b"auto day 2 on b");
        b.sync(&share);
        assert_eq!(share.data(AUTO).as_deref(), Some(&b"auto day 1"[..]));
        let report = b.resolve(&share, Keep::There);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.set_aside.len(), 1);
        assert_eq!(b.state("Game.state.auto"), None);
        assert_eq!(share.data(AUTO).as_deref(), Some(&b"auto day 1"[..]));
    }

    #[test]
    fn keep_there_after_a_first_sync() {
        let share = Memory::default();
        let mut a = Console::new("fa", b"core");
        a.put_save(b"sram of a");
        a.put_state("Game.state1", b"slot 1 of a");
        a.sync(&share);
        let mut b = Console::new("fb", b"core");
        b.put_save(b"sram of b");
        b.put_state("Game.state1", b"slot 1 of b");
        b.put_state("Game.state2", b"slot 2 of b");
        let report = b.sync(&share);
        assert_eq!(report.conflicts.len(), 1, "one game");
        assert_eq!(
            share.data("Savestates/gba/gpSP/Game.state2").as_deref(),
            Some(&b"slot 2 of b"[..]),
            "a file on one side is copied"
        );
        let report = b.resolve(&share, Keep::There);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.conflicts.is_empty());
        assert_eq!(b.save().as_deref(), Some(&b"sram of a"[..]));
        assert_eq!(b.state("Game.state1").as_deref(), Some(&b"slot 1 of a"[..]));
        let record = b.record.as_ref().expect("record");
        assert!(!record.has_conflicts());
    }

    #[test]
    fn deleting_savestates_keeps_a_newer_copy_of_another_console() {
        let share = Memory::default();
        let mut a = Console::new("da", b"core");
        let mut b = Console::new("db", b"core");
        a.put_state("Game.state1", b"slot 1");
        a.put_state("Game.state2", b"slot 2");
        a.sync(&share);
        b.sync(&share);
        b.put_state("Game.state2", b"slot 2 of b");
        b.sync(&share);
        let report = a.delete_states(&share);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(a.state("Game.state1"), None);
        assert!(share.data(STATE1).is_none(), "a's copy is gone");
        let state2 = "Savestates/gba/gpSP/Game.state2";
        assert_eq!(share.data(state2).as_deref(), Some(&b"slot 2 of b"[..]));
        let w = a.writers(&share, ".kiln/Savestates/gba/gpSP/Game.json");
        assert_eq!(w.names().collect::<Vec<_>>(), ["Game.state2"]);
        // b's newer copy comes back to a; the deleted one is gone for b.
        a.sync(&share);
        assert_eq!(a.state("Game.state2").as_deref(), Some(&b"slot 2 of b"[..]));
        b.sync(&share);
        assert_eq!(
            b.state("Game.state1").as_deref(),
            Some(&b"slot 1"[..]),
            "b keeps its own"
        );
    }

    #[test]
    fn savestates_deleted_here_only_do_not_come_back() {
        let share = Memory::default();
        let mut a = Console::new("la", b"core");
        a.put_state("Game.state1", b"slot 1");
        a.sync(&share);
        let mut record = a.record.take().expect("record");
        delete_local(&mut record, "Game", &a.files).expect("delete");
        assert!(record.declined(STATE1).is_some(), "declined, not forgotten");
        a.record = Some(record);
        assert_eq!(a.state("Game.state1"), None);
        a.sync(&share);
        assert_eq!(a.state("Game.state1"), None);
        assert_eq!(share.data(STATE1).as_deref(), Some(&b"slot 1"[..]));
    }
}
