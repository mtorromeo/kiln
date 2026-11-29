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

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result};
use kiln_slintui::Waker;

use super::file::{self, Outcome, Save};
use super::layout::{self, Game};
use super::record::Record;
use super::scan;
use crate::finder::model::credentials::Credentials;
use crate::finder::transport::{self, USER_AGENT};
use crate::library::{favourites, games};
use crate::paths::Paths;

pub enum Command {
    /// Finds the games whose Saves changed since their last Sync with the
    /// storage at `url`, without the network.
    Scan { url: String },
    /// A Game sync of each of `games` with the storage at `url`.
    Sync {
        url: String,
        games: Vec<Game>,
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

/// What a Sync did.
#[derive(Debug, Default)]
pub struct Report {
    /// The games with a Save in Conflict.
    pub conflicts: Vec<String>,
    /// One line for each file that failed, and for a storage that could
    /// not be reached.
    pub errors: Vec<String>,
    /// [`SyncHandle::stop`] stopped it.
    pub stopped: bool,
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

    pub fn scan(&self, url: &str) {
        let _ = self.tx.send(Command::Scan {
            url: url.to_owned(),
        });
    }

    /// Starts a Game sync of `games`, after the Syncs sent before it, and
    /// returns its number: its events carry it.
    pub fn sync(&mut self, url: &str, games: Vec<Game>) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        let url = url.to_owned();
        let _ = self.tx.send(Command::Sync { url, games, seq });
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
            Command::Scan { url } => {
                let record = Record::open(&self.record_dir(), &url);
                let recent = favourites::load(games::recent_file(&self.paths));
                let changed = scan::changed(&self.paths, &record, &recent);
                tracing::info!("scan: {} games to synchronise", changed.len());
                self.send(Event::Changed(changed));
            }
            Command::Sync { url, games, seq } => {
                let report = self.sync(&url, &games, seq).await;
                self.send(Event::Finished { seq, report });
            }
        }
    }

    fn cancelled(&self, seq: u64) -> bool {
        seq < self.cancel.load(Ordering::Relaxed)
    }

    /// Resolves once the Sync `seq` is stopped.
    async fn stopped(&self, seq: u64) {
        while !self.cancelled(seq) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn sync(&self, url: &str, games: &[Game], seq: u64) -> Report {
        let mut report = Report::default();
        let share = match self.open(url) {
            Ok(share) => share,
            Err(e) => {
                report.errors.push(format!("{e:#}"));
                return report;
            }
        };
        let tmp = self.record_dir().join("tmp");
        let mut record = Record::open(&self.record_dir(), url);
        for (done, game) in games.iter().enumerate() {
            if self.cancelled(seq) {
                report.stopped = true;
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
            record.add_game(game);
            for placed in &files.files {
                let save = Save {
                    saves: &files.saves,
                    kind: placed.kind,
                };
                let result = tokio::select! {
                    r = file::sync(share.as_ref(), &placed.remote, &save, &mut record, &tmp) => r,
                    () = self.stopped(seq) => {
                        report.stopped = true;
                        break;
                    }
                };
                match result {
                    Ok(Outcome::Conflict) => {
                        tracing::info!("{}: Conflict", placed.remote);
                        if !report.conflicts.contains(&game.label) {
                            report.conflicts.push(game.label.clone());
                        }
                    }
                    Ok(outcome) => tracing::info!("{}: {outcome:?}", placed.remote),
                    Err(e) => {
                        tracing::warn!("{}: {e:#}", placed.remote);
                        report.errors.push(format!("{}: {e:#}", game.label));
                    }
                }
                if let Err(e) = record.save() {
                    report.errors.push(format!("{e:#}"));
                }
            }
            if report.stopped {
                break;
            }
        }
        if let Err(e) = record.save() {
            report.errors.push(format!("{e:#}"));
        }
        report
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
