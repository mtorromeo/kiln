//! Background worker: catalogues and the download queue.
//!
//! Runs a tokio runtime (and the librqbit session) on its own thread. The UI
//! thread sends [`Command`]s and receives [`Event`]s; each event also signals
//! the UI's [`Waker`] so the UI loop's `poll` wakes up.
//!
//! Game images ([`thumbs`](crate::finder::install::thumbs)) and game facts
//! ([`gameinfo`](crate::finder::gameinfo)) have their own queues, one task
//! each, on a second thread with its own runtime and HTTP client. Their
//! commands go straight to that thread, so a download that is starting,
//! installing or keeping the downloads' runtime busy never holds them up.
//!
//! The queue keeps the order of `queue.json`. At most
//! [`Worker::max_downloads`] downloads run at once ([`pick`]): the user's
//! setting within [`crate::os::Caps::max_downloads`]. A torrent has one
//! active job at a time: each torrent is removed from the librqbit session
//! as soon as its job stops, because many jobs share a torrent and
//! re-adding a managed torrent would reuse the old file selection. A
//! download that waits for peers for more than 90 s gives its turn to the
//! next job that can run. Resume is ours: the queue is persisted and a
//! restarted job re-adds the torrent with the same part files, which the
//! initial check re-hashes.
//!
//! A job of any other transport runs on a task of its own
//! ([`run_transport_job`]) through [`transport::Transport::download`], or
//! for a zip source through [`Archives::fetch_entry`]. `<part>.version`
//! keeps the version of the file it was downloaded from, so a resumed
//! download starts again from zero when the file changed on the server.
//!
//! Every file of a job is in its destination folder, on its card, so that
//! installing it is a rename: `.kiln-<job id>.part` and its side files
//! while it downloads, `.kiln-<job id>/` while a zip is extracted or a
//! patched copy is built ([`part_path`], [`stage_path`]). Opening a folder
//! deletes the ones no queued job has ([`clean_partials`]).
//!
//! A downloaded file waits for its install, and a patch job for its turn:
//! one install or patch runs at a time ([`Step`]), on a task, and it does
//! not count against the downloads. A job whose card is not in the
//! console moves to the end of the queue and waits for it.
//!
//! A job keeps the other sources that have its file ([`Job::fallbacks`]):
//! when its download fails, it goes on with the next one.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use librqbit::api::TorrentIdOrHash;
use librqbit::storage::StorageFactoryExt;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent, Session};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{info, warn};

use kiln_slintui::Waker;

use crate::finder::events::{Event, Events};
use crate::finder::gameinfo::{self, InfoMsg};
pub use crate::finder::index::IndexMode;
use crate::finder::index::{self, Index};
use crate::finder::install::library;
use crate::finder::install::patches;
use crate::finder::install::thumbs::ArtKind;
use crate::finder::install::thumbs::{self, Fetcher};
use crate::finder::install::{rhdn, sbi};
use crate::finder::model::credentials::Credentials;
use crate::finder::model::jobs::{Fallback, Job, JobId, JobState, JobView};
use crate::finder::model::paths::Paths;
use crate::finder::model::sources::{self, Folder, Install, Source, SourceKind};
use crate::finder::opener;
use crate::finder::torrent::storage::{PartFiles, SingleFileStorageFactory};
use crate::finder::torrent::{self, fetch_torrent, session_options};
use crate::finder::torrentzip::Archives;
use crate::finder::transport::Progress;
use crate::finder::transport::USER_AGENT;
use crate::finder::transport::{self, Control, RemoteFile, Resume};
use crate::fsutil::write_atomic;

mod outcome;
mod patching;

use crate::systems::folders::RomFolder;
use outcome::{Installed, StepResult};
use patching::{PatchCtx, apply_patch};

/// A download stalls into [`JobState::WaitingForPeers`] after this long
/// without progress and without peers, and then gives its turn.
const STALL_AFTER: Duration = Duration::from_secs(90);
/// How long the downloads and the install or patch that Shutdown stops may
/// take to return, together: the UI waits 8 s.
const STOP_WITHIN: Duration = Duration::from_secs(6);
/// How often the active downloads' stats are polled.
const TICK: Duration = Duration::from_secs(1);
/// Blocking threads for librqbit disk I/O; tokio's default (512) would spawn
/// dozens of threads on a 100 MB device.
const MAX_BLOCKING_THREADS: usize = 4;
/// Blocking threads of the images thread (DNS lookups, file writes).
const MEDIA_BLOCKING_THREADS: usize = 2;
/// A batch of image fetches stops after this many errors in a row (offline).
const ART_MAX_ERRORS: usize = 5;
/// Catalogues loaded at once. Each holds a whole `.torrent` (up to 5 MB)
/// and its parse tree in memory: loading all 43 at once runs the device out
/// of RAM.
const CONCURRENT_INDEX_LOADS: usize = 2;

/// The job that downloads `e`, an entry of the catalogue of the folder
/// `rel` with the sources of `folder`, with its fallbacks. `None` when the
/// folder has lost the entry's source since the catalogue was read.
pub fn job_for(rel: &str, folder: &Folder, e: &index::Entry) -> Option<Job> {
    let id_of = |i: u8| folder.sources.get(usize::from(i)).map(|s| s.id.clone());
    Some(Job {
        id: crate::finder::model::jobs::new_job_id(),
        folder: rel.to_owned(),
        source: id_of(e.source)?,
        name: e.name.to_string(),
        size: e.size,
        url: e.url.as_deref().map(str::to_owned),
        crc32: e.crc32,
        fallbacks: e
            .alts
            .iter()
            .filter_map(|a| {
                Some(Fallback {
                    source: id_of(a.source)?,
                    size: a.size,
                    url: a.url.as_deref().map(str::to_owned),
                    crc32: a.crc32,
                })
            })
            .collect(),
        cart: e.cart.as_ref().map(|c| c.lid.to_string()),
        ..Job::default()
    })
}

#[derive(Debug)]
pub enum Command {
    /// Loads the catalogue of `system`'s ROM folder ([`Event::Index`]).
    LoadIndex {
        system: &'static RomFolder,
        mode: IndexMode,
    },
    /// Loads the catalogue of the content folder `folder`, a path relative
    /// to a card's root such as `BIOS` ([`Event::FolderIndex`]).
    LoadFolder {
        folder: String,
        mode: IndexMode,
    },
    Enqueue(Box<Job>),
    /// Stops the job and deletes its files.
    Cancel(JobId),
    MoveToEnd(JobId),
    /// How many downloads run at once
    /// ([`Settings::max_downloads`](crate::settings::Settings::max_downloads)).
    /// Lowering it stops the downloads over the number, which stay queued.
    SetMaxDownloads(usize),
    /// Image types to fetch, each into its own file (empty: none).
    SetArtKinds(Vec<ArtKind>),
    /// Fetches the image of a game to download into the cache
    /// ([`thumbs::remote_image_path`](crate::finder::install::thumbs::remote_image_path)).
    FetchRemoteArt {
        system: &'static RomFolder,
        stem: String,
    },
    /// Fetches images for these games (stems as listed by Onion).
    FetchArt {
        system: &'static RomFolder,
        stems: Vec<String>,
    },
    /// Looks up game facts ([`crate::finder::gameinfo`]).
    Info(InfoMsg),
    /// Downloads the missing LibCrypt files of the game file `game`
    /// ([`crate::finder::install::sbi`]).
    FetchSbi {
        game: PathBuf,
    },
    /// Downloads a patch's archive and lists its patch files
    /// ([`Event::PatchFiles`]).
    InspectPatch {
        system: &'static RomFolder,
        key: String,
    },
    /// Pauses the queue: the active downloads stop, keeping their data, and
    /// no job starts until the queue is resumed. Images are still fetched.
    SetPaused(bool),
    /// Stops the active downloads (keeping their data) and saves the queue.
    Shutdown,
}

/// The UI side of the worker.
#[derive(Debug)]
pub struct WorkerHandle {
    tx: UnboundedSender<Command>,
    art: UnboundedSender<ArtMsg>,
    info: UnboundedSender<InfoMsg>,
    events: mpsc::Receiver<Event>,
    waker: Arc<Waker>,
}

impl WorkerHandle {
    /// Sends `c` to the downloads, or to the images thread for images and
    /// game facts.
    pub fn send(&self, c: Command) {
        // Each send fails only once its thread has stopped, when nothing is
        // left to do.
        match c {
            Command::SetArtKinds(kinds) => {
                let _ = self.art.send(ArtMsg::Kinds(kinds));
            }
            Command::FetchRemoteArt { system, stem } => {
                let _ = self.art.send(ArtMsg::Remote { system, stem });
            }
            Command::FetchArt { system, stems } => {
                let _ = self.art.send(ArtMsg::Fetch {
                    system,
                    stems,
                    batch: true,
                });
            }
            Command::Info(msg) => {
                let _ = self.info.send(msg);
            }
            Command::FetchSbi { game } => {
                let _ = self.art.send(ArtMsg::Sbi { game });
            }
            c => {
                let _ = self.tx.send(c);
            }
        }
    }

    /// Takes all pending events.
    pub fn drain(&self) -> Vec<Event> {
        self.waker.reset();
        self.events.try_iter().collect()
    }
}

/// Starts the worker thread. It signals `waker` when events are pending; the
/// UI shares that waker with its other threads. With `paused` it starts no
/// job of the saved queue until [`Command::SetPaused`] resumes it, and it
/// runs at most `max_downloads` downloads at once until
/// [`Command::SetMaxDownloads`]. Both are arguments, not commands, because
/// the first tick of the loop may come before a command.
pub fn spawn(
    paths: Paths,
    waker: Arc<Waker>,
    paused: bool,
    max_downloads: usize,
) -> anyhow::Result<WorkerHandle> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (events, ev_rx) = Events::channel(waker.clone());
    let events = Arc::new(events);
    let (art, art_rx) = tokio::sync::mpsc::unbounded_channel();
    let (info, info_rx) = tokio::sync::mpsc::unbounded_channel();
    spawn_media(paths.clone(), events.clone(), art_rx, info_rx)?;
    let worker_art = art.clone();
    std::thread::Builder::new()
        .name("worker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .max_blocking_threads(MAX_BLOCKING_THREADS)
                .build()
                .expect("tokio runtime builds");
            rt.block_on(async {
                let (step_tx, step_rx) = tokio::sync::mpsc::unbounded_channel();
                match Worker::new(paths, events, worker_art, paused, max_downloads, step_tx) {
                    Ok(w) => w.run(rx, step_rx).await,
                    Err(e) => warn!("worker failed to start: {e:#}"),
                }
            });
        })?;
    Ok(WorkerHandle {
        tx,
        art,
        info,
        events: ev_rx,
        waker,
    })
}

/// Starts the images thread: the image and game facts tasks, with their own
/// runtime and HTTP client. It ends when the last sender of each queue is
/// dropped.
fn spawn_media(
    paths: Paths,
    events: Arc<Events>,
    art_rx: UnboundedReceiver<ArtMsg>,
    info_rx: UnboundedReceiver<InfoMsg>,
) -> anyhow::Result<()> {
    std::thread::Builder::new()
        .name("images".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .max_blocking_threads(MEDIA_BLOCKING_THREADS)
                .build()
                .expect("tokio runtime builds");
            rt.block_on(async {
                let http = match http_client() {
                    Ok(http) => http,
                    Err(e) => {
                        warn!("images thread failed to start: {e:#}");
                        return;
                    }
                };
                let art = art_loop(
                    Fetcher::new(http.clone(), paths.clone()),
                    http.clone(),
                    paths.clone(),
                    events.clone(),
                    art_rx,
                );
                let info = gameinfo::info_loop(http, paths, events, info_rx);
                tokio::join!(art, info);
            });
        })?;
    Ok(())
}

fn http_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .context("building HTTP client (is SSL_CERT_FILE set?)")
}

/// A job in the queue, with its download while it is active.
struct Slot {
    job: Job,
    state: JobState,
    active: Option<ActiveDownload>,
    /// The job gave its turn while it waited for peers: the next jobs go
    /// first.
    yielded: bool,
}

impl Slot {
    fn new(job: Job) -> Slot {
        let state = if job.downloaded {
            JobState::Downloaded
        } else {
            JobState::Queued
        };
        Slot {
            job,
            state,
            active: None,
            yielded: false,
        }
    }

    /// The state of a job that waits for its turn.
    fn waiting(&mut self) {
        self.state = if self.job.downloaded {
            JobState::Downloaded
        } else {
            JobState::Queued
        };
    }
}

enum ActiveDownload {
    Torrent(TorrentDownload),
    Task(TaskDownload),
}

/// A download of a transport other than BitTorrent, on its own task.
struct TaskDownload {
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    progress: Arc<Progress>,
    stop: Arc<AtomicBool>,
    /// Bytes done at the last tick, and when, for the speed.
    last_done: u64,
    last_tick: Instant,
}

struct TorrentDownload {
    handle: Arc<ManagedTorrent>,
    /// Verified bytes when the transfer went live (resumed data).
    resumed: Option<u64>,
    /// Bytes received, for stall detection.
    last_fetched: u64,
    last_change: Instant,
}

/// The one install or patch that runs, on its own task.
struct Step {
    id: JobId,
    stop: Arc<AtomicBool>,
    /// Work done and total, from [`patch_io::Control::progress`].
    progress: Arc<[AtomicU64; 2]>,
    /// What happens to the job once the stopped step returns.
    then: AfterStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterStop {
    /// Shutdown: the job stays queued and starts again next time.
    Requeue,
    Cancel,
    MoveToEnd,
}

pub(crate) enum ArtMsg {
    Kinds(Vec<ArtKind>),
    /// The image of a game to download, for the selected row.
    Remote {
        system: &'static RomFolder,
        stem: String,
    },
    Fetch {
        system: &'static RomFolder,
        stems: Vec<String>,
        /// A user-requested batch: reports progress, resolves names from listings.
        batch: bool,
    },
    /// See [`Command::FetchSbi`].
    Sbi {
        game: PathBuf,
    },
}

/// Where a job stands, for [`pick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting to download, or for a patch job, to be applied.
    Queued,
    Downloading {
        stalled: bool,
    },
    /// Downloaded, waiting for its install.
    Downloaded,
    /// Its install or patch runs.
    Step,
    /// Failed, or its card is out: it does not run.
    Idle,
}

/// What [`pick`] knows of a job.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    phase: Phase,
    /// The torrent the job downloads from or reads.
    torrent: Option<String>,
    /// A patch job: a step, not a download.
    patch: bool,
    /// A patch job that waits for a job ahead of it in its folder, such as
    /// the download of its base game.
    blocked: bool,
    yielded: bool,
}

/// What the worker does next, from [`pick`].
#[derive(Debug, Default, PartialEq, Eq)]
struct Picks {
    /// Queued jobs to start, in queue order.
    start: Vec<usize>,
    /// The job whose install or patch starts.
    step: Option<usize>,
    /// Downloads over the limit, which stop and stay queued.
    stop: Vec<usize>,
    /// A download that waits for peers and gives its turn.
    give_way: Option<usize>,
}

/// Chooses what runs: at most `limit` downloads, never two of one torrent,
/// and one install or patch when `step_busy` is false. Jobs run in queue
/// order, those that gave their turn after the others.
fn pick(plans: &[Plan], limit: usize, step_busy: bool) -> Picks {
    let mut picks = Picks::default();
    let mut busy: HashSet<&str> = plans
        .iter()
        .filter(|p| matches!(p.phase, Phase::Downloading { .. } | Phase::Step))
        .filter_map(|p| p.torrent.as_deref())
        .collect();
    let active: Vec<usize> = (0..plans.len())
        .filter(|&i| matches!(plans[i].phase, Phase::Downloading { .. }))
        .collect();
    if active.len() > limit {
        picks.stop = active[limit..].to_vec();
    }
    let mut free = limit.saturating_sub(active.len());
    let torrent_free =
        |p: &Plan, busy: &HashSet<&str>| p.torrent.as_deref().is_none_or(|t| !busy.contains(t));
    if !step_busy {
        picks.step = plans.iter().position(|p| {
            !p.blocked
                && (p.phase == Phase::Downloaded
                    || (p.phase == Phase::Queued && p.patch && torrent_free(p, &busy)))
        });
        if let Some(t) = picks.step.and_then(|i| plans[i].torrent.as_deref()) {
            busy.insert(t);
        }
    }
    let queued = |yielded: bool| {
        (0..plans.len()).filter(move |&i| {
            let p = &plans[i];
            p.phase == Phase::Queued && !p.patch && p.yielded == yielded
        })
    };
    let mut waiting = false;
    for i in queued(false).chain(queued(true)) {
        if !torrent_free(&plans[i], &busy) {
            continue;
        }
        if free == 0 {
            waiting |= !plans[i].yielded;
            continue;
        }
        if let Some(t) = plans[i].torrent.as_deref() {
            busy.insert(t);
        }
        picks.start.push(i);
        free -= 1;
    }
    if waiting && picks.stop.is_empty() {
        picks.give_way = active
            .iter()
            .copied()
            .find(|&i| plans[i].phase == Phase::Downloading { stalled: true });
    }
    picks
}

struct Worker {
    paths: Paths,
    events: Arc<Events>,
    http: reqwest::Client,
    session: Option<Arc<Session>>,
    slots: VecDeque<Slot>,
    index_loads: Arc<tokio::sync::Semaphore>,
    /// The images thread's queue, for the image of a game just installed.
    art: UnboundedSender<ArtMsg>,
    rhdn: Arc<rhdn::Store>,
    /// The zips of the sources: the romhacking.net dump and zip sources.
    archives: Arc<Archives>,
    /// The logins of `credentials.toml`, read once at start.
    credentials: Arc<Credentials>,
    /// No job starts while the queue is paused.
    paused: bool,
    /// The most downloads at once.
    max_downloads: usize,
    /// The install or patch that runs.
    step: Option<Step>,
    step_done: UnboundedSender<(JobId, StepResult)>,
}

impl Worker {
    fn new(
        paths: Paths,
        events: Arc<Events>,
        art: UnboundedSender<ArtMsg>,
        paused: bool,
        max_downloads: usize,
        step_done: UnboundedSender<(JobId, StepResult)>,
    ) -> anyhow::Result<Self> {
        for dir in [&paths.cache, &paths.tmp] {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let http = http_client()?;
        let boot = paths.card_slots[0].clone();
        let slots = load_queue(&paths.queue)
            .into_iter()
            .map(|mut job| {
                // A part file lost since the download ended: download again.
                if job.downloaded
                    && !part_path(&job.card_or(&boot).join(&job.folder), job.id).exists()
                {
                    job.downloaded = false;
                }
                Slot::new(job)
            })
            .collect();
        let credentials = Arc::new(Credentials::load(&paths.credentials));
        let archives = Arc::new(Archives::new(
            paths.clone(),
            http.clone(),
            credentials.clone(),
        ));
        Ok(Self {
            credentials,
            rhdn: Arc::new(rhdn::Store::new(paths.clone(), archives.clone())),
            archives,
            paths,
            events,
            art,
            http,
            session: None,
            slots,
            index_loads: Arc::new(tokio::sync::Semaphore::new(CONCURRENT_INDEX_LOADS)),
            paused,
            max_downloads: crate::settings::clamp_downloads(max_downloads),
            step: None,
            step_done,
        })
    }

    async fn run(
        mut self,
        mut rx: UnboundedReceiver<Command>,
        mut step_done: UnboundedReceiver<(JobId, StepResult)>,
    ) {
        self.publish();
        let mut tick = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(Command::Shutdown) => break,
                    None => {
                        warn!("command channel closed");
                        break;
                    }
                    Some(cmd) => self.handle(cmd).await,
                },
                Some((id, result)) = step_done.recv() => self.step_finished(id, result),
                _ = tick.tick() => {
                    self.poll_active().await;
                    self.poll_step();
                }
            }
            self.schedule().await;
        }
        self.shutdown(&mut step_done).await;
    }

    async fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::LoadIndex { system, mode } => {
                let events = self.events.clone();
                self.load_catalogue(sources::rom_rel(system), mode, move |result| {
                    events.send(Event::Index { system, result });
                })
                .await;
            }
            Command::LoadFolder { folder, mode } => {
                let events = self.events.clone();
                let rel = folder.clone();
                self.load_catalogue(rel, mode, move |result| {
                    events.send(Event::FolderIndex { folder, result });
                })
                .await;
            }
            Command::Enqueue(job) => {
                if !self
                    .slots
                    .iter()
                    .any(|s| s.job.folder == job.folder && s.job.name == job.name)
                {
                    self.slots.push_back(Slot::new(*job));
                    self.changed();
                }
            }
            Command::Cancel(id) | Command::MoveToEnd(id)
                if self.step.as_ref().is_some_and(|p| p.id == id) =>
            {
                let p = self.step.as_mut().expect("checked");
                p.then = if matches!(cmd, Command::Cancel(_)) {
                    AfterStop::Cancel
                } else {
                    AfterStop::MoveToEnd
                };
                p.stop.store(true, Ordering::Relaxed);
            }
            Command::Cancel(id) => {
                if let Some(pos) = self.slots.iter().position(|s| s.job.id == id) {
                    let mut slot = self.slots.remove(pos).expect("position is in range");
                    self.stop_downloads(std::slice::from_mut(&mut slot)).await;
                    self.remove_job_files(&slot.job);
                    self.changed();
                }
            }
            Command::MoveToEnd(id) => {
                if let Some(pos) = self.slots.iter().position(|s| s.job.id == id) {
                    let mut slot = self.slots.remove(pos).expect("position is in range");
                    self.stop_downloads(std::slice::from_mut(&mut slot)).await;
                    slot.waiting();
                    slot.yielded = false;
                    self.slots.push_back(slot);
                    self.changed();
                }
            }
            Command::SetMaxDownloads(n) => {
                self.max_downloads = crate::settings::clamp_downloads(n);
            }
            Command::SetPaused(paused) => {
                self.paused = paused;
                if paused {
                    let mut slots: Vec<Slot> = std::mem::take(&mut self.slots).into();
                    self.stop_downloads(&mut slots).await;
                    for slot in &mut slots {
                        if matches!(slot.state, JobState::Failed(_)) {
                            continue;
                        }
                        if self.step.as_ref().is_none_or(|s| s.id != slot.job.id) {
                            slot.waiting();
                        }
                    }
                    self.slots = slots.into();
                    self.changed();
                }
            }
            Command::SetArtKinds(_)
            | Command::FetchRemoteArt { .. }
            | Command::FetchArt { .. }
            | Command::FetchSbi { .. }
            | Command::Info(_) => unreachable!("sent to the images thread"),
            Command::InspectPatch { system, key } => self.inspect_patch(system, key).await,
            Command::Shutdown => unreachable!("handled by run()"),
        }
    }

    /// Loads the catalogue of the folder `rel` on a task of its own, and
    /// gives the result to `done`.
    async fn load_catalogue(
        &mut self,
        rel: String,
        mode: IndexMode,
        done: impl FnOnce(Result<Option<Arc<Index>>, String>) + Send + 'static,
    ) {
        let permits = self.index_loads.clone();
        let archives = self.archives.clone();
        let folder = sources::folder(&rel);
        // Only a magnet link and a zip in a torrent need BitTorrent to list
        // their files.
        let needs_session = folder
            .sources
            .iter()
            .any(|s| s.is_magnet() || (s.scheme.is_torrent() && s.kind == SourceKind::Archive));
        let session = if needs_session {
            match self.session().await {
                Ok(session) => Some(session),
                Err(e) => {
                    done(Err(format!("{e:#}")));
                    return;
                }
            }
        } else {
            None
        };
        let ctx = transport::Context {
            session,
            ..self.transport_ctx()
        };
        tokio::spawn(async move {
            let _permit = permits
                .acquire_owned()
                .await
                .expect("semaphore is never closed");
            let limit = crate::os::CAPS.catalogue_rows;
            let result = index::load(&ctx, &archives, &rel, &folder, mode, limit)
                .await
                .map(|i| i.map(Arc::new));
            // The patches of the folder without a catalogue match its games
            // by stem.
            if let Some(system) = sources::system_of(&rel)
                && mode != IndexMode::CachedOnly
            {
                let games: Vec<String> = match &result {
                    Ok(Some(index)) => index
                        .entries
                        .iter()
                        .map(|e| library::installed_stem(system, &e.name))
                        .collect(),
                    _ => Vec::new(),
                };
                let refresh = mode == IndexMode::Refresh;
                patches::load_stem_patches(&ctx, &archives, system, &games, refresh).await;
            }
            if let Err(e) = &result {
                warn!("catalogue of {rel}: {e:#}");
            }
            done(result.map_err(|e| format!("{e:#}")));
        });
    }

    /// Downloads a patch's archive and lists its patch files, on a task.
    async fn inspect_patch(&mut self, system: &'static RomFolder, key: String) {
        let torrent = patches::by_key(system, &key)
            .and_then(|p| patches::source_of(p).ok())
            .is_some_and(|s| s.source.scheme.is_torrent());
        let session = if torrent {
            self.session().await.map(Some)
        } else {
            Ok(None)
        };
        let (store, events) = (self.rhdn.clone(), self.events.clone());
        let unpacker = patches::Unpacker::new(&self.paths);
        let ctx = self.transport_ctx();
        tokio::spawn(async move {
            let progress = Progress::default();
            let work = async {
                let patch = patches::by_key(system, &key).context("unknown patch")?;
                let session = session?;
                let ctx = transport::Context { session, ..ctx };
                let archive = store.archive(&ctx, patch, &progress).await?;
                let disc = system.discs();
                let files = tokio::task::spawn_blocking(move || {
                    patches::list_patch_files(
                        &unpacker,
                        patch.archive,
                        &archive,
                        &patch.file_name(),
                    )
                })
                .await??;
                anyhow::Ok(if disc {
                    patches::disc_choices(patch, &files)
                } else {
                    files
                        .into_iter()
                        .map(|f| patches::Choice {
                            label: f,
                            discs: Vec::new(),
                        })
                        .collect()
                })
            };
            tokio::pin!(work);
            let mut tick = tokio::time::interval(TICK);
            let result: anyhow::Result<Vec<patches::Choice>> = loop {
                tokio::select! {
                    r = &mut work => break r,
                    _ = tick.tick() => {
                        let total = progress.total.load(Ordering::Relaxed);
                        if total > 0 {
                            events.send(Event::PatchProgress {
                                key: key.clone(),
                                done: progress.done.load(Ordering::Relaxed).min(total),
                                total,
                            });
                        }
                    }
                }
            };
            if let Err(e) = &result {
                warn!("patch {key}: {e:#}");
            }
            events.send(Event::PatchFiles {
                key: key.clone(),
                result: result.map_err(|e| format!("{e:#}")),
            });
        });
    }

    /// The folder that the job's files are written in: its destination
    /// folder, or for a patch job the folder of its base game.
    fn job_dir(&self, job: &Job) -> PathBuf {
        if let Some(pj) = &job.patch
            && let Some(system) = job.system()
            && let Some(patch) = patches::by_key(system, &pj.key)
        {
            return self.paths.game_dir(system, patch.base);
        }
        job.card_or(&self.paths.card_slots[0]).join(&job.folder)
    }

    /// Whether the job's card is in the console, given the `mounted`
    /// cards. A folder missing on a card that is in is created when the job
    /// starts.
    fn has_card(&self, job: &Job, mounted: &[PathBuf]) -> bool {
        let boot = &self.paths.card_slots[0];
        let card = job.card_or(boot);
        job.patch.is_some()
            || card == boot
            || card.join(&job.folder).is_dir()
            || mounted.iter().any(|c| c == card)
    }

    /// The torrent a job downloads from, or for a patch job reads.
    fn torrent_of(&self, job: &Job) -> Option<String> {
        if job.cart.is_some() {
            return None;
        }
        let source = match &job.patch {
            Some(pj) => {
                let system = job.system()?;
                patches::source_of(patches::by_key(system, &pj.key)?)
                    .ok()?
                    .source
            }
            None => job.source().ok()?,
        };
        source.scheme.is_torrent().then(|| source.locator())
    }

    /// Starts what [`pick`] chooses. A queued job whose card is out moves
    /// to the end of the queue once, and waits there.
    async fn schedule(&mut self) {
        if self.paused {
            return;
        }
        let mounted = self.paths.cards();
        let cards: Vec<bool> = self
            .slots
            .iter()
            .map(|s| self.has_card(&s.job, &mounted))
            .collect();
        let mut out = Vec::new();
        let mut back = Vec::new();
        for (pos, slot) in self.slots.iter_mut().enumerate() {
            let idle =
                slot.active.is_none() && self.step.as_ref().is_none_or(|s| s.id != slot.job.id);
            if !idle {
                continue;
            }
            match (&slot.state, cards[pos]) {
                (JobState::WaitingForCard, true) => slot.waiting(),
                (JobState::Queued | JobState::Downloaded, false) => {
                    info!("the card of {} is not in the console", slot.job.name);
                    slot.state = JobState::WaitingForCard;
                    out.push(pos);
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            for &pos in out.iter().rev() {
                back.push(self.slots.remove(pos).expect("position is in range"));
            }
            self.slots.extend(back.into_iter().rev());
            self.changed();
        }
        let plans: Vec<Plan> = self.slots.iter().map(|s| self.plan(s)).collect();
        let picks = pick(&plans, self.max_downloads, self.step.is_some());
        if picks == Picks::default() {
            return;
        }
        let ids =
            |list: &[usize]| -> Vec<JobId> { list.iter().map(|&i| self.slots[i].job.id).collect() };
        let (stop, start) = (ids(&picks.stop), ids(&picks.start));
        let give_way = picks.give_way.map(|i| self.slots[i].job.id);
        let step = picks.step.map(|i| self.slots[i].job.id);
        for id in stop.iter().chain(&give_way) {
            if let Some(pos) = self.position(*id) {
                let mut slot = self.slots.remove(pos).expect("position is in range");
                self.stop_downloads(std::slice::from_mut(&mut slot)).await;
                slot.waiting();
                slot.yielded = give_way == Some(*id);
                if slot.yielded {
                    info!("{} gives its turn while it waits for peers", slot.job.name);
                }
                self.slots.insert(pos, slot);
            }
        }
        if let Some(id) = step {
            self.start_step(id).await;
        }
        for id in start {
            self.start_download(id).await;
        }
        self.publish();
    }

    /// What [`pick`] needs of `slot`.
    fn plan(&self, slot: &Slot) -> Plan {
        let stepping = self.step.as_ref().is_some_and(|s| s.id == slot.job.id);
        let phase = if stepping {
            Phase::Step
        } else if slot.active.is_some() {
            Phase::Downloading {
                stalled: matches!(slot.state, JobState::WaitingForPeers { .. }),
            }
        } else {
            match slot.state {
                JobState::Failed(_) | JobState::WaitingForCard => Phase::Idle,
                _ if slot.job.downloaded => Phase::Downloaded,
                _ => Phase::Queued,
            }
        };
        // A patch waits for every download of its base game in the queue,
        // also one that moved behind it because its card was out.
        let base = slot.job.patch.as_ref().and_then(|pj| {
            let system = slot.job.system()?;
            Some((system, patches::by_key(system, &pj.key)?.base))
        });
        let blocked = base.is_some_and(|(system, base)| {
            self.slots.iter().any(|s| {
                s.job.folder == slot.job.folder
                    && s.job.patch.is_none()
                    && !matches!(s.state, JobState::Failed(_))
                    && library::installed_stem(system, &s.job.name).eq_ignore_ascii_case(base)
            })
        });
        Plan {
            phase,
            torrent: self.torrent_of(&slot.job),
            patch: slot.job.patch.is_some(),
            blocked,
            yielded: slot.yielded,
        }
    }

    fn position(&self, id: JobId) -> Option<usize> {
        self.slots.iter().position(|s| s.job.id == id)
    }

    /// Starts the download of the queued job `id`.
    async fn start_download(&mut self, id: JobId) {
        let Some(pos) = self.position(id) else {
            return;
        };
        self.slots[pos].yielded = false;
        self.slots[pos].state = JobState::Starting;
        self.publish();
        let job = self.slots[pos].job.clone();
        let result = self.begin(&job).await;
        let Some(pos) = self.position(id) else {
            return;
        };
        match result {
            Ok(active) => {
                info!("started {}", job.name);
                let slot = &mut self.slots[pos];
                if let ActiveDownload::Task(t) = &active {
                    let have = t.last_done;
                    slot.state = JobState::Downloading {
                        done: have.min(job.size),
                        mib_per_sec: 0.0,
                        peers: 0,
                    };
                }
                slot.active = Some(active);
            }
            Err(e) => self.failed(pos, e),
        }
    }

    /// Starts the job's download: a torrent in the session, or a task.
    async fn begin(&mut self, job: &Job) -> anyhow::Result<ActiveDownload> {
        let source = job.source()?;
        let dir = self.job_dir(job);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let part = part_path(&dir, job.id);
        let have = fs::metadata(&part).map_or(0, |m| m.len());
        self.check_space(&source, job, have)?;
        if source.scheme.is_torrent() && source.kind == SourceKind::Listing {
            let handle = self
                .start_torrent(job, &source, PartFiles::new(part))
                .await?;
            return Ok(ActiveDownload::Torrent(TorrentDownload {
                handle,
                resumed: None,
                last_fetched: 0,
                last_change: Instant::now(),
            }));
        }
        let session = if source.scheme.is_torrent() {
            Some(self.session().await?)
        } else {
            None
        };
        let progress = Arc::new(Progress::default());
        progress.done.store(have, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = transport::Context {
            session,
            ..self.transport_ctx()
        };
        let task = tokio::spawn(run_transport_job(
            ctx,
            self.archives.clone(),
            source,
            job.clone(),
            part,
            progress.clone(),
            stop.clone(),
        ));
        Ok(ActiveDownload::Task(TaskDownload {
            task,
            progress,
            stop,
            last_done: have,
            last_tick: Instant::now(),
        }))
    }

    async fn start_torrent(
        &mut self,
        job: &Job,
        source: &Source,
        files: PartFiles,
    ) -> anyhow::Result<Arc<ManagedTorrent>> {
        let session = self.session().await?;
        let torrent = fetch_torrent(&self.paths, &self.http, Some(&session), source, false).await?;
        // The cached catalogue may predate a refreshed torrent: find the
        // file by name.
        let file_idx = {
            let wanted = format!("{}{}", source.path, job.name);
            torrent::torrent_file_index(&torrent, &wanted)?
                .context("file no longer in the torrent")? as usize
        };
        let opts = AddTorrentOptions {
            only_files: Some(vec![file_idx]),
            overwrite: true,
            output_folder: Some(self.paths.tmp.to_string_lossy().into_owned()),
            storage_factory: Some(SingleFileStorageFactory::new(file_idx, files).boxed()),
            ..Default::default()
        };
        match session
            .add_torrent(AddTorrent::from_bytes(torrent), Some(opts))
            .await?
        {
            AddTorrentResponse::Added(_, handle) => Ok(handle),
            AddTorrentResponse::AlreadyManaged(id, _) => {
                // Left over from a failed stop, or a zip of the torrent
                // being read: drop it, the next schedule retries.
                session.delete(TorrentIdOrHash::Id(id), false).await?;
                bail!("torrent was still active, retrying")
            }
            AddTorrentResponse::ListOnly(_) => bail!("torrent added in list-only mode"),
        }
    }

    /// Fails unless the SD card has room for the job's file, less the
    /// `have` bytes already downloaded.
    fn check_space(&self, source: &Source, job: &Job, have: u64) -> anyhow::Result<()> {
        let card = job.card_or(&self.paths.card_slots[0]);
        let free = library::free_bytes(card).context("checking free space")?;
        let needed = library::space_needed(source.install, job.size).saturating_sub(have);
        if free < needed {
            return Err(NoSpace { needed, free }.into());
        }
        Ok(())
    }

    async fn session(&mut self) -> anyhow::Result<Arc<Session>> {
        if let Some(s) = &self.session {
            return Ok(s.clone());
        }
        let opts = session_options();
        let session = Session::new_with_opts(self.paths.tmp.clone(), opts)
            .await
            .context("starting BitTorrent")?;
        self.session = Some(session.clone());
        Ok(session)
    }

    /// Follows every active download.
    async fn poll_active(&mut self) {
        let ids: Vec<JobId> = self
            .slots
            .iter()
            .filter(|s| s.active.is_some())
            .map(|s| s.job.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        for id in ids {
            if let Some(pos) = self.position(id) {
                self.poll_download(pos).await;
            }
        }
        self.publish();
    }

    async fn poll_download(&mut self, pos: usize) {
        let slot = &mut self.slots[pos];
        let size = slot.job.size;
        match slot.active.as_mut() {
            None => {}
            Some(ActiveDownload::Task(t)) => {
                if t.task.is_finished() {
                    let Some(ActiveDownload::Task(t)) = slot.active.take() else {
                        unreachable!("checked above");
                    };
                    let result = t
                        .task
                        .await
                        .context("the download task panicked")
                        .and_then(|r| r);
                    match result {
                        Ok(()) => self.downloaded(pos),
                        Err(e) => self.failed(pos, e),
                    }
                    return;
                }
                let done = t.progress.done.load(Ordering::Relaxed);
                let secs = t.last_tick.elapsed().as_secs_f64();
                let mib_per_sec = if secs > 0.0 {
                    done.saturating_sub(t.last_done) as f64 / secs / f64::from(1 << 20)
                } else {
                    0.0
                };
                t.last_done = done;
                t.last_tick = Instant::now();
                slot.state = JobState::Downloading {
                    done: done.min(size),
                    mib_per_sec,
                    peers: 0,
                };
            }
            Some(ActiveDownload::Torrent(active)) => {
                let stats = active.handle.stats();
                if let Some(err) = stats.error {
                    let mut slot = self.slots.remove(pos).expect("position is in range");
                    self.stop_downloads(std::slice::from_mut(&mut slot)).await;
                    self.slots.insert(pos, slot);
                    self.failed(pos, anyhow::anyhow!(err));
                    return;
                }
                if stats.finished {
                    let mut slot = self.slots.remove(pos).expect("position is in range");
                    self.stop_downloads(std::slice::from_mut(&mut slot)).await;
                    PartFiles::new(part_path(&self.job_dir(&slot.job), slot.job.id))
                        .remove_side_files();
                    self.slots.insert(pos, slot);
                    self.downloaded(pos);
                    return;
                }
                let Some(live) = stats.live.as_ref() else {
                    // No live state yet: librqbit is checking the existing
                    // part files.
                    slot.state = JobState::Checking;
                    active.last_change = Instant::now();
                    return;
                };
                let peers = live.snapshot.peer_stats.live;
                let mib_per_sec = live.download_speed.mbps;
                let fetched = live.snapshot.fetched_bytes;
                let resumed = *active.resumed.get_or_insert(stats.progress_bytes);
                // Verified progress moves a whole piece at a time (up to 16
                // MB, more than many ROMs): show the received bytes too.
                // They include the neighbouring files' share of the edge
                // pieces, hence the cap.
                let done = stats
                    .progress_bytes
                    .max(resumed.saturating_add(fetched))
                    .min(size);
                if fetched != active.last_fetched {
                    active.last_fetched = fetched;
                    active.last_change = Instant::now();
                }
                slot.state = if peers == 0 && active.last_change.elapsed() > STALL_AFTER {
                    JobState::WaitingForPeers { done }
                } else {
                    JobState::Downloading {
                        done,
                        mib_per_sec,
                        peers,
                    }
                };
            }
        }
    }

    /// The job at `pos` has its whole file: it waits for its install.
    fn downloaded(&mut self, pos: usize) {
        let slot = &mut self.slots[pos];
        info!("downloaded {}", slot.job.name);
        slot.active = None;
        slot.job.downloaded = true;
        slot.state = JobState::Downloaded;
        self.changed();
    }

    /// The download of the job at `pos` failed with `e`. It goes on with
    /// the job's next source, from zero, unless the card is full
    /// ([`NoSpace`]), where any source would fail.
    fn failed(&mut self, pos: usize, e: anyhow::Error) {
        let fallback = !e.is::<NoSpace>() && !e.is::<transport::Stopped>();
        let dir = self.job_dir(&self.slots[pos].job);
        let slot = &mut self.slots[pos];
        slot.active = None;
        warn!("download of {} failed: {e:#}", slot.job.name);
        if fallback && slot.job.take_fallback() {
            info!("{}: trying the source {}", slot.job.name, slot.job.source);
            remove_job_files(&dir, slot.job.id);
            slot.state = JobState::Queued;
            self.changed();
            return;
        }
        slot.state = JobState::Failed(format!("{e:#}"));
        self.publish();
    }

    /// What the transports need from the worker; the session only once
    /// BitTorrent has started.
    fn transport_ctx(&self) -> transport::Context {
        transport::Context {
            paths: self.paths.clone(),
            http: self.http.clone(),
            session: self.session.clone(),
            credentials: self.credentials.clone(),
        }
    }

    /// Starts the install or patch of the job `id` on a task of its own.
    async fn start_step(&mut self, id: JobId) {
        let Some(pos) = self.position(id) else {
            return;
        };
        self.slots[pos].state = JobState::Installing;
        self.publish();
        let job = self.slots[pos].job.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let progress = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let dir = self.job_dir(&job);
        let stage = stage_path(&dir, job.id);
        let done = self.step_done.clone();
        let torrent = self.torrent_of(&job);
        if job.patch.is_some() {
            let session = if torrent.is_some() {
                match self.session().await {
                    Ok(s) => Some(s),
                    Err(e) => {
                        self.slots[pos].state = JobState::Failed(format!("{e:#}"));
                        return;
                    }
                }
            } else {
                None
            };
            let patch_of = |job: &Job| {
                let system = job.system()?;
                patches::by_key(system, &job.patch.as_ref()?.key)
            };
            let base_needed = patch_of(&job).is_some_and(|patch| {
                // Another queued patch of the same game still needs the
                // original.
                self.slots.iter().any(|s| {
                    s.job.id != job.id
                        && patch_of(&s.job)
                            .is_some_and(|p| p.system == patch.system && p.base == patch.base)
                })
            });
            let ctx = PatchCtx {
                paths: self.paths.clone(),
                rhdn: self.rhdn.clone(),
                archives: self.archives.clone(),
                transport: transport::Context {
                    session,
                    ..self.transport_ctx()
                },
                job,
                stage,
                base_needed,
                stop: stop.clone(),
                progress: progress.clone(),
            };
            tokio::spawn(async move {
                let id = ctx.job.id;
                let result = apply_patch(ctx).await;
                let _ = done.send((id, result));
            });
        } else {
            let http = self.http.clone();
            tokio::spawn(async move {
                let result = install_download(&http, &job, &dir, &stage).await;
                let _ = done.send((job.id, result));
            });
        }
        self.step = Some(Step {
            id,
            stop,
            progress,
            then: AfterStop::Requeue,
        });
    }

    /// Shows the running patch's progress.
    fn poll_step(&mut self) {
        let Some(p) = &self.step else {
            return;
        };
        let state = JobState::Patching {
            done: p.progress[0].load(Ordering::Relaxed),
            total: p.progress[1].load(Ordering::Relaxed),
        };
        if let Some(slot) = self.slots.iter_mut().find(|s| s.job.id == p.id)
            && slot.state != state
            && matches!(state, JobState::Patching { total, .. } if total > 0)
        {
            slot.state = state;
            self.publish();
        }
    }

    fn step_finished(&mut self, id: JobId, result: StepResult) {
        let then = match self.step.take() {
            Some(p) if p.id == id => p.then,
            other => {
                self.step = other;
                return;
            }
        };
        let Some(pos) = self.position(id) else {
            return;
        };
        match result {
            Ok(installed) => {
                info!(
                    "installed {} ({:?})",
                    installed.path.display(),
                    installed.verified
                );
                let slot = self.slots.remove(pos).expect("position is in range");
                match installed.system {
                    Some(system) => {
                        if slot.job.patch.is_none() {
                            let _ = self.art.send(ArtMsg::Fetch {
                                system,
                                stems: vec![library::installed_stem(system, &slot.job.name)],
                                batch: false,
                            });
                        }
                        self.events.send(Event::Installed {
                            system,
                            name: slot.job.name,
                        });
                    }
                    None => self.events.send(Event::FileInstalled {
                        folder: slot.job.folder,
                        name: slot.job.name,
                    }),
                }
                self.changed();
            }
            Err(e) if e.is::<transport::Stopped>() || then != AfterStop::Requeue => {
                info!("{} stopped", self.slots[pos].job.name);
                match then {
                    AfterStop::Cancel => {
                        let slot = self.slots.remove(pos).expect("position is in range");
                        self.remove_job_files(&slot.job);
                    }
                    AfterStop::MoveToEnd => {
                        let mut slot = self.slots.remove(pos).expect("position is in range");
                        slot.waiting();
                        self.slots.push_back(slot);
                    }
                    AfterStop::Requeue => self.slots[pos].waiting(),
                }
                self.changed();
            }
            Err(e) => {
                warn!("install of {} failed: {e:#}", self.slots[pos].job.name);
                self.slots[pos].state = JobState::Failed(format!("install failed: {e:#}"));
                self.publish();
            }
        }
    }

    /// Stops the downloads of `slots`, keeping their data: every task gets
    /// its stop flag and every torrent leaves the session at once, then
    /// the tasks have [`STOP_WITHIN`] together to return.
    async fn stop_downloads(&self, slots: &mut [Slot]) {
        let mut tasks = Vec::new();
        for slot in slots.iter_mut() {
            match slot.active.take() {
                None => {}
                Some(ActiveDownload::Task(t)) => {
                    t.stop.store(true, Ordering::Relaxed);
                    tasks.push((slot.job.name.clone(), t.task));
                }
                Some(ActiveDownload::Torrent(active)) => {
                    if let Some(session) = &self.session
                        && let Err(e) = session
                            .delete(TorrentIdOrHash::Id(active.handle.id()), false)
                            .await
                    {
                        warn!("removing torrent of {}: {e:#}", slot.job.name);
                    }
                }
            }
        }
        let deadline = tokio::time::Instant::now() + STOP_WITHIN;
        for (name, mut task) in tasks {
            match tokio::time::timeout_at(deadline, &mut task).await {
                Ok(Ok(Err(e))) if !e.is::<transport::Stopped>() => info!("{name} ended: {e:#}"),
                Ok(_) => {}
                Err(_) => {
                    warn!("the download of {name} did not stop in time");
                    task.abort();
                }
            }
        }
    }

    /// Deletes the hidden files of `job` in its folder.
    fn remove_job_files(&self, job: &Job) {
        remove_job_files(&self.job_dir(job), job.id);
    }

    /// Saves the queue, stops the downloads and the step together, and
    /// tells the UI.
    async fn shutdown(&mut self, step_done: &mut UnboundedReceiver<(JobId, StepResult)>) {
        info!("worker shutting down");
        self.save_queue();
        if let Some(p) = &mut self.step {
            p.then = AfterStop::Requeue;
            p.stop.store(true, Ordering::Relaxed);
        }
        let mut slots: Vec<Slot> = std::mem::take(&mut self.slots).into();
        let step = async {
            if self.step.is_some() {
                tokio::time::timeout(STOP_WITHIN, step_done.recv())
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            }
        };
        let ((), stepped) = tokio::join!(self.stop_downloads(&mut slots), step);
        self.slots = slots.into();
        match stepped {
            Some((id, result)) => self.step_finished(id, result),
            None if self.step.is_some() => warn!("the install did not stop in time"),
            None => {}
        }
        self.save_queue();
        self.events.send(Event::Stopped);
    }

    /// The queue changed: persist it and tell the UI.
    fn changed(&self) {
        self.save_queue();
        self.publish();
    }

    fn publish(&self) {
        let views = self
            .slots
            .iter()
            .map(|s| JobView {
                job: s.job.clone(),
                state: s.state.clone(),
            })
            .collect();
        self.events.send(Event::Queue(views));
    }

    fn save_queue(&self) {
        let jobs: Vec<&Job> = self.slots.iter().map(|s| &s.job).collect();
        let result = serde_json::to_vec_pretty(&jobs)
            .map_err(anyhow::Error::from)
            .and_then(|data| write_atomic(&self.paths.queue, &data));
        if let Err(e) = result {
            warn!("saving queue: {e:#}");
        }
    }
}

/// The error of a card without room for a job's file. Another source of
/// the file would fail the same way, so the job tries none.
#[derive(Debug)]
struct NoSpace {
    needed: u64,
    free: u64,
}

impl std::fmt::Display for NoSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "not enough free space: {} MB needed, {} MB free",
            self.needed >> 20,
            self.free >> 20
        )
    }
}

impl std::error::Error for NoSpace {}

/// Installs the downloaded file of `job`, which is in `dir`, then fetches
/// its SBI files. Here and not on the images thread: a patch job queued
/// after this game starts next, and copies the base disc's SBI file to the
/// patched game.
async fn install_download(
    http: &reqwest::Client,
    job: &Job,
    dir: &Path,
    stage: &Path,
) -> StepResult {
    let system = job.system();
    let source = job.source()?;
    let files = PartFiles::new(part_path(dir, job.id));
    let (dir, stage, name) = (dir.to_path_buf(), stage.to_path_buf(), job.name.clone());
    let (install, core) = if job.cart.is_some() {
        (Install::Keep, None)
    } else {
        (source.install, source.core.clone())
    };
    let path = tokio::task::spawn_blocking(move || {
        let installed = library::install(
            system,
            &dir,
            &files.part,
            &stage,
            &name,
            install,
            core.as_deref(),
        );
        files.remove_side_files();
        let _ = fs::remove_file(version_file(&files.part));
        installed
    })
    .await
    .context("install task panicked")??;
    if let Some(system) = system
        && sbi::applies(system)
        && let Err(e) = sbi::fetch(http, &path).await
    {
        warn!("SBI files of {}: {e:#}", path.display());
    }
    Ok(Installed {
        system,
        path,
        verified: None,
    })
}

/// The part file of job `id` in its folder `dir`: the download in
/// progress, with its `.head`, `.tail` and `.version` files beside it.
pub fn part_path(dir: &Path, id: JobId) -> PathBuf {
    dir.join(format!(".kiln-{id}.part"))
}

/// The folder where job `id` extracts a zip or builds a patched copy, in
/// its folder `dir`.
pub fn stage_path(dir: &Path, id: JobId) -> PathBuf {
    dir.join(format!(".kiln-{id}"))
}

/// The job id of a hidden file or folder of a job: `.kiln-<id>`, alone or
/// followed by a dot (`.part`, `.part.head`). The folder's own
/// `.kiln.toml` and `.kiln-patches.tsv` have none.
fn job_file_id(name: &str) -> Option<JobId> {
    let rest = name.strip_prefix(".kiln-")?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 || !(rest[end..].is_empty() || rest[end..].starts_with('.')) {
        return None;
    }
    rest[..end].parse().ok()
}

/// Deletes the hidden files and folders of job `id` in `dir`.
fn remove_job_files(dir: &Path, id: JobId) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if job_file_id(&e.file_name().to_string_lossy()) == Some(id) {
            let path = e.path();
            let _ = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
        }
    }
}

/// Deletes the hidden files of jobs in `dir` that no job of the queue
/// saved in `queue` has, nor any of `also`, the jobs the UI knows of.
/// Returns how many it deleted. The UI calls it when it opens a folder.
pub fn clean_partials(queue: &Path, dir: &Path, also: &[JobId]) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut live: HashSet<JobId> = load_queue(queue).iter().map(|j| j.id).collect();
    live.extend(also);
    let mut removed = 0;
    for e in entries.flatten() {
        let Some(id) = job_file_id(&e.file_name().to_string_lossy()) else {
            continue;
        };
        if live.contains(&id) {
            continue;
        }
        let path = e.path();
        let gone = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match gone {
            Ok(()) => removed += 1,
            Err(e) => warn!("removing {}: {e}", path.display()),
        }
    }
    if removed > 0 {
        info!(
            "removed {removed} files of old downloads in {}",
            dir.display()
        );
    }
    removed
}

/// The saved queue. A file that does not parse, such as one of the format
/// before per-folder sources, is left out with a log line.
pub fn load_queue(path: &Path) -> Vec<Job> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|e| {
            warn!("ignoring unreadable {}: {e}", path.display());
            Vec::new()
        }),
        Err(_) => Vec::new(),
    }
}

/// Runs image fetches in order. Image errors are logged and never affect
/// the download queue.
async fn art_loop(
    mut fetcher: Fetcher,
    http: reqwest::Client,
    paths: Paths,
    events: Arc<Events>,
    mut rx: UnboundedReceiver<ArtMsg>,
) {
    let mut kinds: Vec<ArtKind> = Vec::new();
    while let Some(msg) = rx.recv().await {
        let (system, stems, batch) = match msg {
            ArtMsg::Kinds(k) => {
                kinds = k;
                continue;
            }
            ArtMsg::Remote { system, stem } => {
                let key = thumbs::remote_image_path(&paths, system, &stem, ArtKind::Boxart);
                events.send(Event::ArtStarted { key: key.clone() });
                let failed = match fetcher.fetch_remote(system, &stem, &kinds).await {
                    Ok(_) => false,
                    Err(e) => {
                        warn!("image for {stem}: {e:#}");
                        true
                    }
                };
                events.send(Event::ArtFinished { key, failed });
                if rx.is_empty() {
                    fetcher.forget_lists();
                }
                continue;
            }
            ArtMsg::Sbi { game } => {
                let result = sbi::fetch(&http, &game).await.map_err(|e| {
                    warn!("SBI files of {}: {e:#}", game.display());
                    format!("{e:#}")
                });
                events.send(Event::Sbi { result });
                continue;
            }
            ArtMsg::Fetch {
                system,
                stems,
                batch,
            } => (system, stems, batch),
        };
        let total = stems.len();
        let (mut found, mut errors) = (0, 0);
        let mut error = None;
        for (i, stem) in stems.iter().enumerate() {
            if kinds.is_empty() {
                break;
            }
            let key = thumbs::image_path(&paths.game_dir(system, stem), stem);
            events.send(Event::ArtStarted { key: key.clone() });
            let result = fetcher.fetch(system, stem, &kinds, batch).await;
            events.send(Event::ArtFinished {
                key,
                failed: result.is_err(),
            });
            match result {
                Ok(saved) => {
                    errors = 0;
                    if !saved.is_empty() {
                        found += 1;
                    }
                    // Onion caches each game's box art path with the list.
                    if saved.contains(&ArtKind::Boxart) {
                        library::invalidate_list_cache(system, &paths.game_dir(system, stem));
                    }
                }
                Err(e) => {
                    warn!("image for {stem}: {e:#}");
                    errors += 1;
                    if errors >= ART_MAX_ERRORS {
                        error = Some(format!("{e:#}"));
                    }
                }
            }
            if batch && (error.is_some() || i + 1 == total || i % 5 == 4) {
                events.send(Event::Art {
                    system,
                    done: i + 1,
                    total,
                    found,
                    error: error.clone(),
                });
            }
            if error.is_some() {
                break;
            }
        }
        if rx.is_empty() {
            fetcher.forget_lists();
        }
    }
}

/// The file that keeps the version of the file a part file is downloaded
/// from ([`RemoteFile::version`]).
fn version_file(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_owned();
    name.push(".version");
    PathBuf::from(name)
}

/// Downloads the job's file from `source`, a source of a transport other
/// than a BitTorrent listing, to `part`. A zip source's entry is read by
/// ranges, through BitTorrent for a zip in a torrent; a cart comes from
/// the BBS; any other file is downloaded with
/// [`transport::Transport::download`], continuing the part file unless the
/// file changed. The file is checked against the size and CRC-32 of its
/// index row, which the job keeps.
async fn run_transport_job(
    ctx: transport::Context,
    archives: Arc<Archives>,
    source: Source,
    job: Job,
    part: PathBuf,
    progress: Arc<Progress>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    if let Some(dir) = part.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    if source.kind == SourceKind::Archive {
        let session = ctx.session.as_ref();
        let entries = archives
            .directory(session, &source, &Progress::default(), false)
            .await?;
        let wanted = format!("{}{}", source.path, job.name);
        let entry = entries
            .iter()
            .find(|e| e.name == wanted)
            .cloned()
            .context("file no longer in the zip")?;
        // Left from a failed attempt: the entry is fetched again, not resumed.
        let _ = tokio::fs::remove_file(&part).await;
        return archives
            .fetch_entry(session, &source, &entry, &part, &progress, &stop)
            .await;
    }
    let ctl = Control {
        progress: &progress,
        stop: &stop,
    };
    if let Some(lid) = &job.cart {
        let t = opener::open(&source.url, &ctx)?;
        let file = RemoteFile {
            path: job.name.clone(),
            version: Some(lid.clone()),
            ..RemoteFile::default()
        };
        t.download(&file, &part, Resume::default(), ctl).await?;
        return Ok(());
    }
    let (url, size, crc32) = match (source.kind, &job.url) {
        (SourceKind::Index, Some(url)) => (url.clone(), Some(job.size), job.crc32),
        // A job queued before its row's URL was kept.
        (SourceKind::Index, None) => {
            let name = job.name.clone();
            let row = index::index_rows(&ctx, &source, 1, move |r| r.name == name)
                .await?
                .pop()
                .context("file no longer in the index")?;
            (row.url, Some(row.size), row.crc32)
        }
        (SourceKind::File, _) => (source.url.clone(), None, job.crc32),
        _ => (
            transport::join_url(&source.url, &format!("{}{}", source.path, job.name))?,
            None,
            job.crc32,
        ),
    };
    let t = opener::open(&url, &ctx)?;
    // The file's version, to tell whether the part file is of the same one.
    let file = match transport::root_file(t.as_ref()).await {
        Ok(f) => f,
        Err(e) => {
            info!("no version for {}: {e:#}", job.name);
            RemoteFile::at("")
        }
    };
    let version_path = version_file(&part);
    let have = tokio::fs::metadata(&part).await.map_or(0, |m| m.len());
    let saved = tokio::fs::read_to_string(&version_path).await.ok();
    let resume = match (&saved, &file.version) {
        (Some(old), Some(new)) if have > 0 && old != new => {
            info!("{} changed on the server: downloading it again", job.name);
            Resume::default()
        }
        _ => Resume {
            from: have,
            version: saved,
        },
    };
    if let Some(v) = &file.version {
        tokio::fs::write(&version_path, v)
            .await
            .with_context(|| format!("writing {}", version_path.display()))?;
    }
    let done = t.download(&file, &part, resume, ctl).await?;
    let checked = check_download(&part, done.bytes, size, crc32).await;
    if checked.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    let _ = tokio::fs::remove_file(&version_path).await;
    checked
}

/// Checks a downloaded file of `bytes` bytes against the size and CRC-32
/// that its source gives.
async fn check_download(
    part: &Path,
    bytes: u64,
    size: Option<u64>,
    crc32: Option<u32>,
) -> anyhow::Result<()> {
    if let Some(size) = size {
        anyhow::ensure!(bytes == size, "got {bytes} bytes of {size}");
    }
    if let Some(want) = crc32 {
        let path = part.to_path_buf();
        let got = tokio::task::spawn_blocking(move || -> anyhow::Result<u32> {
            let mut f = fs::File::open(&path)?;
            let mut h = crc32fast::Hasher::new();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = std::io::Read::read(&mut f, &mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            Ok(h.finalize())
        })
        .await??;
        anyhow::ensure!(
            got == want,
            "the file failed its CRC-32 check: {got:08X}, not {want:08X}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
