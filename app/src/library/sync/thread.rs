//! The Sync thread: it runs every Sync, one at a time, on its own tokio
//! runtime, so a Sync never waits for a download and the UI never waits
//! for a Sync.
//!
//! The UI sends a [`Command`] and the thread answers with [`Event`]s,
//! waking the UI loop through the [`Waker`] it shares with the other
//! threads. The thread alone opens and writes the record, and it saves
//! the record after each file, so a Sync that stops keeps what it did.
//! [`SyncHandle::stop`] stops the running Sync and the ones sent before
//! it, within a file.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result};
use kiln_slintui::Waker;

use super::file::{self, Outcome, Pair, Save, State};
use super::layout::{self, Game, GameFiles};
use super::record::Record;
use super::scan;
use super::writers::{self, CoreTag, Writer};
use crate::finder::model::credentials::Credentials;
use crate::finder::transport::share::Share;
use crate::finder::transport::{self, USER_AGENT};
use crate::library::saves::Kind;
use crate::library::savestates;
use crate::library::{favourites, games};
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
    /// A Game sync of each of `games`.
    Sync {
        options: Options,
        games: Vec<Game>,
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
    /// The games with a Save or a Savestate in Conflict.
    pub conflicts: Vec<String>,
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

    fn seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    /// Starts a Game sync of `games`, after the Syncs sent before it, and
    /// returns its number: its events carry it.
    pub fn sync(&mut self, options: &Options, games: Vec<Game>) -> u64 {
        let seq = self.seq();
        let options = options.clone();
        let _ = self.tx.send(Command::Sync {
            options,
            games,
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
        match command {
            Command::Scan(options) => {
                let record = Record::open(&self.record_dir(), &options.url);
                let recent = favourites::load(games::recent_file(&self.paths));
                let changed = scan::changed(&self.paths, &record, &recent, options.states);
                tracing::info!("scan: {} games to synchronise", changed.len());
                self.send(Event::Changed(changed));
            }
            Command::Sync {
                options,
                games,
                seq,
            } => {
                let report = self.sync(&options, &games, seq).await;
                self.send(Event::Finished { seq, report });
            }
            Command::DeleteStates {
                options,
                game,
                remote,
                seq,
            } => {
                let report = self.delete_states(&options, &game, remote, seq).await;
                self.send(Event::Finished { seq, report });
            }
        }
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

    async fn sync(&self, options: &Options, games: &[Game], seq: u64) -> Report {
        let share = match self.open(&options.url) {
            Ok(share) => share,
            Err(e) => return Self::failed(&e),
        };
        let mut run = self.start(share.as_ref(), options, seq);
        for (done, game) in games.iter().enumerate() {
            if run.stop.cancelled() {
                run.report.stopped = true;
                break;
            }
            self.send(Event::Progress {
                seq,
                label: game.label.clone(),
                done,
                total: games.len(),
            });
            let Some(files) = layout::game_files(&self.paths, &game.rom()) else {
                continue;
            };
            run.record.add_game(game);
            run.game(&game.label, &files).await;
            if run.report.stopped {
                break;
            }
        }
        run.save_record();
        run.report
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
        let Some(files) = layout::game_files(&self.paths, &game.rom()) else {
            return delete_unsynced(&self.paths, game);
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

    /// The Sync of one file of the game `label`. `None` when an error or
    /// a stop ended it.
    async fn file(&mut self, label: &str, pair: &Pair<'_>) -> Option<Outcome> {
        let result = tokio::select! {
            r = file::sync(self.share, pair, &mut self.record, &self.tmp) => r,
            () = self.stop.stopped() => {
                self.report.stopped = true;
                return None;
            }
        };
        self.save_record();
        match result {
            Ok(outcome) => {
                tracing::info!("{}: {outcome:?}", pair.remote);
                if outcome == Outcome::Conflict && !self.report.conflicts.iter().any(|c| c == label)
                {
                    self.report.conflicts.push(label.to_owned());
                }
                Some(outcome)
            }
            Err(e) => {
                self.error(label, &e.context(pair.remote.to_owned()));
                None
            }
        }
    }

    /// The Game sync of the game `label`: its Saves, then its Savestates,
    /// then the auto state set aside when a Save came that is newer than
    /// it.
    async fn game(&mut self, label: &str, files: &GameFiles) {
        let mut srm = None;
        let mut uploaded = Vec::new();
        for placed in &files.files {
            let save = Save {
                saves: &files.saves,
                kind: placed.kind,
            };
            let pair = Pair {
                remote: &placed.remote,
                local: &save,
                usable: &file::any_version,
            };
            let outcome = self.file(label, &pair).await;
            if self.report.stopped {
                return;
            }
            if placed.kind == Kind::Srm {
                srm = outcome;
            }
            if outcome == Some(Outcome::Uploaded) {
                uploaded.push(files.saves.file_name(placed.kind));
            }
        }
        self.write_writers(label, &files.saves_folder, &uploaded, None)
            .await;
        let auto = if self.options.states {
            self.states(label, files).await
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
    }

    /// The Sync of the game's Savestates of this console's core. Gives
    /// what it did with the auto state.
    async fn states(&mut self, label: &str, files: &GameFiles) -> Option<Outcome> {
        let states = &files.states;
        let folder = &files.states_folder;
        let core = &files.core;
        let hash = match core.build() {
            Ok(hash) => hash,
            Err(e) => {
                let e = anyhow::Error::new(e).context(format!("reading {}", core.so.display()));
                self.error(label, &e);
                return None;
            }
        };
        let theirs = match writers::read(self.share, &folder.writers, &self.tmp).await {
            Ok((w, _)) => w,
            Err(e) => {
                self.error(label, &e);
                return None;
            }
        };
        // The files here, the files of the last Sync, and the files on
        // the storage that this core wrote.
        let mut names: BTreeSet<String> = match states.names() {
            Ok(names) => names.into_iter().collect(),
            Err(e) => {
                self.error(label, &e.into());
                return None;
            }
        };
        names.extend(
            self.record
                .paths_under(&folder.dir)
                .map(|p| &p[folder.dir.len()..])
                .filter(|n| states.owns(n))
                .map(str::to_owned),
        );
        names.extend(theirs.names().filter(|n| states.owns(n)).map(str::to_owned));
        let auto_name = states.auto_name();
        let mut auto = None;
        let mut uploaded = Vec::new();
        for name in &names {
            let remote = folder.file(name);
            let local = State { states, name };
            let usable = |version: &str| {
                theirs
                    .of(name, version)
                    .and_then(|w| w.core.as_ref())
                    .is_some_and(|c| c.hash == hash)
            };
            let pair = Pair {
                remote: &remote,
                local: &local,
                usable: &usable,
            };
            let outcome = self.file(label, &pair).await;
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
        let tag = CoreTag {
            name: core.library_name.clone(),
            hash,
            version: core.display_version.clone(),
        };
        self.write_writers(label, folder, &uploaded, Some(tag))
            .await;
        auto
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
        let entries: Vec<(&str, Writer)> = names
            .iter()
            .filter_map(|name| {
                let entry = self.record.get(&folder.file(name))?;
                let writer = Writer {
                    version: entry.version.clone(),
                    console: self.options.console.clone(),
                    core: core.clone(),
                };
                Some((name.as_str(), writer))
            })
            .collect();
        if entries.is_empty() {
            return;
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
        let console = self.save_writer(files).await;
        tracing::info!("{label}: the auto state is older than the Save of {console:?}");
        self.report.set_aside.push(SetAside {
            label: label.to_owned(),
            console,
        });
    }

    /// The Console name of the console that wrote the game's Save that
    /// this Sync downloaded.
    async fn save_writer(&self, files: &GameFiles) -> Option<String> {
        let folder = &files.saves_folder;
        let name = files.saves.file_name(Kind::Srm);
        let version = self.record.get(&folder.file(&name))?.version.clone();
        let (theirs, _) = writers::read(self.share, &folder.writers, &self.tmp)
            .await
            .ok()?;
        theirs.of(&name, &version).map(|w| w.console.clone())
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
                    states: dir.join("states/gpSP"),
                    stem: "Game".into(),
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
            let files = self.files.clone();
            let (record, report) = block_on(async {
                let mut run = self.run(share);
                run.game("Game", &files).await;
                (run.record, run.report)
            });
            self.record = Some(record);
            report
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
        let writer = w.of("Game.state1", &v).expect("writer");
        assert_eq!(writer.console, "Console a");
        let core = writer.core.as_ref().expect("core");
        assert_eq!(
            (core.name.as_str(), core.version.as_deref()),
            ("gpSP", Some("1.2"))
        );
        let w = a.writers(&share, ".kiln/Saves/gba/Game.json");
        assert!(
            w.of("Game.srm", &share.version_now(SRM).expect("v"))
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
        assert_eq!(report.conflicts, ["Game"]);
        assert_eq!(share.data(STATE1).as_deref(), Some(&b"slot 1"[..]));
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
