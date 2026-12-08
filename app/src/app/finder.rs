//! The download side of the pages: the games to download under the ones on
//! the SD card, their versions, hacks and translations, the queue and the
//! download settings.
//!
//! The worker thread (`crate::finder::worker`) starts only when a page needs
//! it, or at start-up when the saved queue has jobs, so that opening Kiln
//! just to play costs no BitTorrent session.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kiln_slintui::Waker;

use super::{Action, App, Confirm, Dialog, Frame, Item, Kind, Page, opts};
use crate::finder::events::Event;
use crate::finder::index::{self, Entry as IndexEntry, Index};
use crate::finder::install::library::{self, Presence};
use crate::finder::install::patches::{self, Patch, PatchKind};
use crate::finder::install::{sbi, thumbs};
use crate::finder::lists::{self, Matches, human_size, patch_title};
use crate::finder::model::jobs::{Job, JobId, JobState, JobView, PatchJob};
use crate::finder::model::names::{self, Category, Flags, Query};
use crate::finder::model::paths::Paths as FinderPaths;
use crate::finder::model::roms;
use crate::finder::model::sources::{self, Folder};
use crate::finder::worker::{self, Command, IndexMode, WorkerHandle};
use crate::library::apps;
use crate::library::games::{self, Entry, Rom};
use crate::settings::{self, Change, Settings};
use crate::systems::folders::RomFolder;

/// Kiln waits this long for the worker to stop the downloads and save the
/// queue before it exits anyway.
const QUIT_TIMEOUT: Duration = Duration::from_secs(8);
/// Patch files offered at once in the choice dialog.
const MAX_PATCH_CHOICES: usize = 6;
fn no_patch_file() -> &'static str {
    tr!("No supported patch in this archive (IPS, UPS, BPS, PPF or xdelta)")
}

/// Games or files to download, shown as rows after a page's items.
#[derive(Debug, Default)]
pub(super) struct Remote {
    /// The games of a ROM folder, its versions or the search.
    pub matches: Matches<(&'static RomFolder, u32)>,
    /// The files of a content folder's list ([`Page::Content`]).
    pub files: Matches<u32>,
}

impl Remote {
    pub fn len(&self) -> usize {
        self.matches.len() + self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.matches.is_empty() && self.files.is_empty()
    }
}

/// What the download worker follows of the settings: given to it when it
/// starts, and again at each save.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct WorkerSettings {
    /// Downloads are off: the queue waits.
    paused: bool,
    /// How many downloads run at once.
    slots: usize,
    /// The image types to fetch.
    art_kinds: Vec<thumbs::ArtKind>,
}

impl WorkerSettings {
    pub fn of(settings: &Settings) -> Self {
        Self {
            paused: !settings.downloads_offered(),
            slots: settings.download_slots(),
            art_kinds: settings.art_kinds(),
        }
    }
}

/// The download state shared by the pages.
pub(super) struct Finder {
    pub paths: FinderPaths,
    /// What the worker is told of the settings.
    wanted: WorkerSettings,
    waker: Arc<Waker>,
    worker: Option<WorkerHandle>,
    /// Indexes of the systems the open pages show.
    indexes: HashMap<&'static str, Arc<Index>>,
    index_errors: HashMap<&'static str, String>,
    loading: HashSet<&'static str>,
    /// Systems with no cached list, found by the search.
    uncached: HashSet<&'static str>,
    /// Lists refreshed from a system's menu, announced when they arrive.
    refreshing: HashSet<&'static str>,
    presence: HashMap<&'static str, Presence>,
    pub queue: Vec<JobView>,
    /// Catalogued patches by system, then by lowercase base name. Read for
    /// a system when it is first needed: the catalogue is large.
    patches: HashMap<&'static str, HashMap<String, Vec<&'static Patch>>>,
    /// Key of the patch whose archive is being fetched for the choice dialog.
    inspecting: Option<String>,
    /// Patches found to have no supported patch file (e.g. xdelta only).
    unsupported: HashSet<String>,
    /// Since when Kiln waits for the worker to stop.
    pub quitting: Option<Instant>,
}

impl Finder {
    pub fn new(paths: FinderPaths, waker: Arc<Waker>, wanted: WorkerSettings) -> Self {
        let resume = !wanted.paused && !worker::load_queue(&paths.queue).is_empty();
        let mut f = Self {
            paths,
            wanted,
            waker,
            worker: None,
            indexes: HashMap::new(),
            index_errors: HashMap::new(),
            loading: HashSet::new(),
            uncached: HashSet::new(),
            refreshing: HashSet::new(),
            presence: HashMap::new(),
            queue: Vec::new(),
            patches: HashMap::new(),
            inspecting: None,
            unsupported: HashSet::new(),
            quitting: None,
        };
        if resume {
            f.start();
        }
        f
    }

    /// Starts the worker unless it runs. False if it could not start.
    fn start(&mut self) -> bool {
        if self.worker.is_none() && self.quitting.is_none() {
            let WorkerSettings { paused, slots, .. } = self.wanted;
            match worker::spawn(self.paths.clone(), self.waker.clone(), paused, slots) {
                Ok(w) => {
                    w.send(Command::SetArtKinds(self.wanted.art_kinds.clone()));
                    self.worker = Some(w);
                }
                Err(e) => tracing::warn!("download worker: {e:#}"),
            }
        }
        self.worker.is_some()
    }

    fn send(&mut self, c: Command) -> bool {
        if !self.start() {
            return false;
        }
        if let Some(w) = &self.worker {
            w.send(c);
        }
        true
    }

    /// Sends `c`, starting the worker if needed.
    pub fn send_command(&mut self, c: Command) -> bool {
        self.send(c)
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn drain(&self) -> Vec<Event> {
        self.worker
            .as_ref()
            .map_or_else(Vec::new, WorkerHandle::drain)
    }

    fn load_index(&mut self, system: &'static RomFolder, mode: IndexMode) {
        if !self.loading.insert(system.id) {
            return;
        }
        self.index_errors.remove(system.id);
        if !self.send(Command::LoadIndex { system, mode }) {
            self.loading.remove(system.id);
            self.index_errors
                .insert(system.id, tr!("the download thread did not start").into());
        }
    }

    fn presence(&mut self, system: &'static RomFolder) -> &Presence {
        let dirs = self.paths.rom_dirs(system);
        self.presence
            .entry(system.id)
            .or_insert_with(|| Presence::scan_all(&dirs))
    }

    fn rescan(&mut self, system: &'static RomFolder) {
        let p = Presence::scan_all(&self.paths.rom_dirs(system));
        self.presence.insert(system.id, p);
    }

    fn is_present(&self, system: &RomFolder, stem: &str) -> bool {
        self.presence
            .get(system.id)
            .is_some_and(|p| p.contains(stem))
    }

    fn entry(&self, system: &RomFolder, i: u32) -> Option<&IndexEntry> {
        self.indexes.get(system.id)?.entries.get(i as usize)
    }

    /// The job downloading this file of the system.
    fn job(&self, system: &RomFolder, name: &str) -> Option<&JobView> {
        self.queue
            .iter()
            .find(|j| j.job.is_in(system) && *j.job.name == *name && j.job.patch.is_none())
    }

    fn load_patches(&mut self, system: &'static RomFolder) {
        self.patches
            .entry(system.id)
            .or_insert_with(|| patches::by_base(system));
    }

    /// Catalogued patches whose original game has this stem. Empty until
    /// [`Finder::load_patches`] ran for the system.
    fn patches_of(&self, system: &str, stem: &str) -> &[&'static Patch] {
        self.patches
            .get(system)
            .and_then(|m| m.get(&stem.to_lowercase()))
            .map_or(&[], Vec::as_slice)
    }

    /// Gives the worker the settings it follows. Each save of the settings
    /// calls this. Turning downloads off pauses the queue. Turning them on
    /// resumes it, and starts the worker when the saved queue has jobs.
    pub(super) fn follow(&mut self, wanted: WorkerSettings) {
        let resumed = self.wanted.paused && !wanted.paused;
        let paused_changed = self.wanted.paused != wanted.paused;
        self.wanted = wanted;
        if let Some(w) = &self.worker {
            w.send(Command::SetArtKinds(self.wanted.art_kinds.clone()));
            w.send(Command::SetMaxDownloads(self.wanted.slots));
            if paused_changed {
                w.send(Command::SetPaused(self.wanted.paused));
            }
        } else if resumed && !worker::load_queue(&self.paths.queue).is_empty() {
            self.start();
        }
    }
}

/// Jobs for the parent and BIOS zips and the CHDs that `e` needs and that
/// are neither on the SD card nor queued, and the names of those not in
/// `index`. A CHD goes by its path (`mvsc2/gdt-0010.chd`), as an entry's
/// stem does.
fn dependencies(
    finder: &Finder,
    system: &'static RomFolder,
    index: &Index,
    e: &IndexEntry,
) -> (Vec<Job>, Vec<&'static str>) {
    let folder = sources::rom_folder(system);
    let Some(set) = folder
        .sources
        .get(usize::from(e.source))
        .and_then(|s| s.sets)
        .filter(|s| s.has_dependencies())
    else {
        return (Vec::new(), Vec::new());
    };
    let (mut jobs, mut missing) = (Vec::new(), Vec::new());
    // BIOS first: the queue runs in order.
    for dep in index::set_dependencies(set, e.stem()).into_iter().rev() {
        let queued = finder
            .queue
            .iter()
            .any(|j| j.job.is_in(system) && names::strip_ext(&j.job.name) == dep);
        if queued || finder.is_present(system, dep) {
            continue;
        }
        match index.entries.iter().find(|d| d.stem() == dep) {
            Some(d) => jobs.extend(job_for(system, &folder, d)),
            None => missing.push(dep),
        }
    }
    (jobs, missing)
}

/// The job that downloads entry `e` of `system`'s list. `None` when the
/// folder has lost the entry's source since the list was read.
fn job_for(system: &RomFolder, folder: &Folder, e: &IndexEntry) -> Option<Job> {
    worker::job_for(&sources::rom_rel(system), folder, e)
}

/// What a game to download shows beside its title: the size, or the author
/// of a PICO-8 cart, whose size the BBS list does not give.
fn entry_detail(e: &IndexEntry) -> String {
    match &e.cart {
        Some(c) => tr!("by {author}", author = c.author),
        None => human_size(e.size),
    }
}

impl App {
    /// Downloads are offered when they are on.
    fn downloads_offered(&self) -> bool {
        self.settings().downloads_offered()
    }

    /// Whether `system`'s ROM folder has download sources, or a source
    /// file with an error to show.
    fn has_sources(system: &RomFolder) -> bool {
        let folder = sources::rom_folder(system);
        folder.has_sources() || !folder.errors.is_empty()
    }

    /// The system whose games to download a page shows: a system's ROM
    /// folder (not its subfolders), its versions or its patches.
    /// None while downloads are off.
    pub(super) fn frame_system(&self, frame: &Frame) -> Option<&'static RomFolder> {
        if !self.downloads_offered() {
            return None;
        }
        let system = match &frame.page {
            Page::Folder { emu, path } if path.as_os_str().is_empty() => {
                RomFolder::by_id(&self.emulators.get(*emu)?.0.id)
            }
            Page::Versions { system, .. } | Page::Patches { system, .. } => {
                RomFolder::by_id(system)
            }
            _ => None,
        }?;
        Self::has_sources(system).then_some(system)
    }

    /// Whether the index of the frame's system is read, so its games to
    /// download are all known.
    pub(super) fn frame_index_loaded(&self, frame: &Frame) -> bool {
        self.frame_system(frame)
            .is_some_and(|s| self.finder.indexes.contains_key(s.id))
    }

    /// The installed systems that have games to download. None while
    /// downloads are off.
    fn installed_systems(&self) -> Vec<&'static RomFolder> {
        if !self.downloads_offered() {
            return Vec::new();
        }
        self.emulators
            .iter()
            .filter_map(|(e, _)| RomFolder::by_id(&e.id))
            .filter(|s| sources::rom_folder(s).has_sources())
            .collect()
    }

    /// The systems whose index the open pages need.
    fn wanted_systems(&self) -> HashSet<&'static str> {
        let mut wanted = HashSet::new();
        for frame in &self.stack {
            if frame.page == Page::Search {
                wanted.extend(self.installed_systems().into_iter().map(|s| s.id));
            } else if let Some(s) = self.frame_system(frame) {
                wanted.insert(s.id);
            }
        }
        wanted
    }

    /// Frees the indexes no open page needs.
    pub(super) fn release_indexes(&mut self) {
        let wanted = self.wanted_systems();
        self.finder.indexes.retain(|id, _| wanted.contains(id));
        self.release_folders();
    }

    /// Reads what a page of `system` needs: the games on the SD card, the
    /// patch catalogue and the list of games to download.
    fn prepare_system(&mut self, system: &'static RomFolder) {
        self.clean_partials(&self.finder.paths.rom_dirs(system));
        self.finder.presence(system);
        self.finder.load_patches(system);
        if !self.finder.indexes.contains_key(system.id) {
            // Wi-Fi up: an index or HTTP listing read a day ago or more is
            // checked with its server.
            let mode = if self.online() {
                IndexMode::Revalidate
            } else {
                IndexMode::FetchIfMissing
            };
            self.finder.load_index(system, mode);
        }
    }

    /// Deletes the files of old downloads in `dirs`, the folder on each
    /// card: those that no job of `queue.json` or of the queue the UI shows
    /// has.
    pub(super) fn clean_partials(&self, dirs: &[PathBuf]) {
        let live: Vec<JobId> = self.finder.queue.iter().map(|j| j.job.id).collect();
        for dir in dirs {
            worker::clean_partials(&self.finder.paths.queue, dir, &live);
        }
    }

    /// Fills a page that was just pushed.
    pub(super) fn open_finder_page(&mut self) {
        let Some(frame) = self.stack.last() else {
            return;
        };
        match frame.page.clone() {
            Page::Search => {
                let mut found = Vec::new();
                for (e, _) in &self.emulators {
                    for entry in games::list(e, Path::new(""), Some(&self.paths.arcade_names)) {
                        if let Entry::Game { file, title, root } = entry {
                            found.push(Rom::new(e, root, Path::new(""), &file, &title));
                        }
                    }
                }
                if let Some(frame) = self.stack.last_mut() {
                    frame.found_all = found;
                }
                for system in self.installed_systems() {
                    self.finder.presence(system);
                    self.finder.load_patches(system);
                    if !self.finder.indexes.contains_key(system.id) {
                        self.finder.load_index(system, IndexMode::CachedOnly);
                    }
                }
            }
            Page::Downloads => self.find_content_folders(),
            Page::Content(_) => {
                if let Some(rel) = self.frame_folder(frame).map(str::to_owned) {
                    self.prepare_folder(&rel);
                }
            }
            Page::Patches { system, base, .. } => {
                if let Some(s) = RomFolder::by_id(system) {
                    self.finder.load_patches(s);
                }
                let mut all = self.finder.patches_of(system, &base).to_vec();
                all.sort_by_key(|p| {
                    (
                        p.kind == PatchKind::Translation,
                        patch_title(p).to_lowercase(),
                    )
                });
                if let Some(s) = RomFolder::by_id(system) {
                    self.finder.presence(s);
                }
                if let Some(frame) = self.stack.last_mut() {
                    frame.patches = all;
                }
            }
            _ => {
                if let Some(system) = self.frame_system(frame) {
                    self.prepare_system(system);
                }
            }
        }
        self.refilter();
    }

    /// Recomputes the games to download (and the search's games on the SD
    /// card) of every open page.
    pub(super) fn refilter(&mut self) {
        let mut norm = String::new();
        for i in 0..self.stack.len() {
            let (remote, found) = self.filter_frame(&self.stack[i], &mut norm);
            let frame = &mut self.stack[i];
            frame.remote = remote;
            if let Some(found) = found {
                frame.found = found;
            }
        }
    }

    fn filter_frame(&self, frame: &Frame, norm: &mut String) -> (Remote, Option<Vec<Rom>>) {
        let f = &self.finder;
        let grouped = self.settings().variants_grouped();
        let hidden = if frame.show_all {
            Flags::default()
        } else {
            self.settings().left_out_flags()
        };
        let query = Query::new(&frame.query);
        let present =
            |system: &'static RomFolder| move |e: &IndexEntry| f.is_present(system, e.stem());
        let mut matches = Matches::default();
        match &frame.page {
            Page::Search => {
                if query.is_empty() {
                    return (Remote::default(), Some(Vec::new()));
                }
                let found = frame
                    .found_all
                    .iter()
                    .filter(|r| lists::matches(&query, &r.label, norm))
                    .cloned()
                    .collect();
                for system in self.installed_systems() {
                    if let Some(index) = f.indexes.get(system.id) {
                        let m =
                            lists::available(index, &query, hidden, grouped, present(system), norm);
                        matches.extend(m, |e| (system, e));
                    }
                }
                return (
                    Remote {
                        matches,
                        ..Remote::default()
                    },
                    Some(found),
                );
            }
            Page::Versions { system, key, .. } => {
                if let Some(system) = RomFolder::by_id(system)
                    && let Some(index) = f.indexes.get(system.id)
                {
                    let mut found = Vec::new();
                    for (i, e) in index.entries.iter().enumerate() {
                        names::game_key(e.label(), norm);
                        if norm == key {
                            found.push(i as u32);
                        }
                    }
                    matches.extend(lists::group(found, false, |e| e), |e| (system, e));
                }
            }
            Page::Folder { .. } => {
                if let Some(system) = self.frame_system(frame)
                    && let Some(index) = f.indexes.get(system.id)
                {
                    let m = lists::available(index, &query, hidden, grouped, present(system), norm);
                    matches.extend(m, |e| (system, e));
                }
            }
            Page::Content(_) => {
                let files = self.filter_files(frame, norm);
                return (
                    Remote {
                        files,
                        ..Remote::default()
                    },
                    None,
                );
            }
            _ => {}
        }
        (
            Remote {
                matches,
                ..Remote::default()
            },
            None,
        )
    }

    /// The entries of the current page's download row `n`.
    pub(super) fn remote_row(&self, n: usize) -> Option<(&'static RomFolder, Vec<u32>)> {
        let item = self.stack.last()?.remote.matches.item(n);
        let system = item.first()?.0;
        Some((system, item.iter().map(|&(_, e)| e).collect()))
    }

    /// The system of download row `n` and the stem its first version gets
    /// once installed, which names its image. `None` when the system has no
    /// image source.
    pub(super) fn remote_art_game(&self, n: usize) -> Option<(&'static RomFolder, String)> {
        let (system, entries) = self.remote_row(n)?;
        if system.thumbs().is_empty() {
            return None;
        }
        let name = self.finder_entry_name(system, *entries.first()?)?;
        Some((system, library::installed_stem(system, &name)))
    }

    /// The file name of entry `i` of `system`'s list.
    pub(super) fn finder_entry_name(&self, system: &RomFolder, i: u32) -> Option<String> {
        Some(self.finder.entry(system, i)?.name.to_string())
    }

    /// The label of download row `n` of `frame`, for jumping by letter.
    pub(super) fn remote_label<'a>(&'a self, frame: &'a Frame, n: usize) -> &'a str {
        if matches!(frame.page, Page::Content(_)) {
            return self.file_label(frame, n);
        }
        frame
            .remote
            .matches
            .item(n)
            .first()
            .and_then(|&(s, e)| self.finder.entry(s, e))
            .map_or("", IndexEntry::label)
    }

    /// The row of the games to download at `n`.
    pub(super) fn remote_item(&self, frame: &Frame, n: usize) -> Item {
        if matches!(frame.page, Page::Content(_)) {
            return self.file_item(frame, n);
        }
        self.remote_item_in(frame, n, frame.page == Page::Search)
    }

    /// The size, versions and patches of download row `n`, for the info
    /// panel: the row's value without the system.
    pub(super) fn remote_detail(&self, frame: &Frame, n: usize) -> String {
        self.remote_item_in(frame, n, false).value
    }

    /// [`App::remote_item`]; `with_system` puts the system id in front of
    /// the value, as on the search page.
    fn remote_item_in(&self, frame: &Frame, n: usize, with_system: bool) -> Item {
        let item = frame.remote.matches.item(n);
        let entries: Vec<(&'static RomFolder, &IndexEntry)> = item
            .iter()
            .filter_map(|&(s, e)| Some((s, self.finder.entry(s, e)?)))
            .collect();
        let Some(&(system, first)) = entries.first() else {
            return Item::new(Kind::Plain, "", Action::Remote(n));
        };
        let versions = matches!(frame.page, Page::Versions { .. });
        let (title, mut value) = if entries.len() == 1 {
            let mut value = entry_detail(first);
            // Games of a secondary set, such as "Aftermarket".
            let folder = sources::rom_folder(system);
            if let Some(label) = first.source_label(&folder.sources)
                && !first.label().contains(label)
            {
                value = tr!("{label} · {value}", label, value);
            }
            (first.label().to_owned(), value)
        } else {
            let min = entries.iter().map(|(_, e)| e.size).min().unwrap_or(0);
            let max = entries.iter().map(|(_, e)| e.size).max().unwrap_or(0);
            let (min, max) = (human_size(min), human_size(max));
            let size = if first.cart.is_some() {
                entry_detail(first)
            } else if min == max {
                max
            } else {
                tr!("{min} – {max}", min, max)
            };
            (
                names::split_title(first.label()).0.to_owned(),
                trn!(
                    "{n} version · {size}",
                    "{n} versions · {size}",
                    entries.len(),
                    size
                ),
            )
        };
        let patches: usize = entries
            .iter()
            .map(|(s, e)| {
                self.finder
                    .patches_of(s.id, &library::installed_stem(s, &e.name))
                    .len()
            })
            .sum();
        if patches > 0 {
            value = trn!(
                "{value} · {n} patch",
                "{value} · {n} patches",
                patches,
                value
            );
        }
        if with_system {
            value = tr!("{system} · {value}", system = system.id, value);
        }
        let hidden = self.settings().left_out_flags();
        let all_hidden = entries.iter().all(|(_, e)| e.flags.intersects(hidden));
        let item = Item::new(Kind::Plain, title, Action::Remote(n))
            .value(value)
            .dim(!versions || all_hidden);
        let job = entries
            .iter()
            .find_map(|(s, e)| self.finder.job(s, &e.name));
        match job {
            Some(j) => {
                let (badge, kind, share) = lists::job_badge(&j.state, j.job.size);
                item.badge(badge, kind).progress(share)
            }
            None if versions && self.finder.is_present(system, first.stem()) => {
                item.badge(tr!("On SD"), 1)
            }
            None => item,
        }
    }

    /// The header of a system folder's games to download, and the line
    /// that says why there are none yet.
    pub(super) fn remote_section(&self, frame: &Frame) -> Vec<Item> {
        let Some(system) = self.frame_system(frame) else {
            return Vec::new();
        };
        if !matches!(frame.page, Page::Folder { .. }) {
            return Vec::new();
        }
        let f = &self.finder;
        let mut items = Vec::new();
        let header = Item::header(tr!("Available to download"));
        if f.indexes.contains_key(system.id) {
            items.push(header.value(frame.remote.len().to_string()));
            if let Some(err) = f.index_errors.get(system.id) {
                items.push(Item::info(
                    tr!("Some download sources could not be read: {err}", err),
                    "",
                ));
            }
            if frame.remote.is_empty() {
                items.push(Item::info(
                    if frame.query.is_empty() {
                        tr!("Every game of the list is on the SD card")
                    } else {
                        tr!("No game to download matches")
                    },
                    "",
                ));
            }
            return items;
        }
        items.push(header);
        let folder = sources::rom_folder(system);
        let bbs = folder.sources.iter().any(|s| s.scheme.is_provider());
        let text = if let Some(err) = (!folder.has_sources())
            .then(|| folder.errors.first())
            .flatten()
        {
            tr!("Could not read the download sources: {err}", err)
        } else if f.loading.contains(system.id) && bbs {
            tr!("Loading the list from the Lexaloffle BBS…").to_owned()
        } else if f.loading.contains(system.id) {
            tr!("Loading the list…").to_owned()
        } else if !self.online() {
            tr!("Turn on Wi-Fi to see the games to download").to_owned()
        } else if let Some(err) = f.index_errors.get(system.id) {
            tr!("Could not load the list: {err}", err)
        } else {
            tr!("No list yet").to_owned()
        };
        items.push(Item::info(text, ""));
        items
    }

    pub(super) fn online(&self) -> bool {
        self.wifi_on() && self.status.wifi.connected()
    }

    /// The search's games on the SD card, then the header of the games to
    /// download.
    pub(super) fn search_items(&self, frame: &Frame) -> Vec<Item> {
        if frame.query.is_empty() {
            return vec![Item::info(tr!("Press Y to type what to look for"), "")];
        }
        let mut items: Vec<Item> = frame
            .found
            .iter()
            .enumerate()
            .map(|(i, r)| {
                Item::new(Kind::Plain, &r.label, Action::PlayFound(i)).value(super::system_name(r))
            })
            .collect();
        if items.is_empty() {
            items.push(Item::info(tr!("No game on the SD card matches"), ""));
        }
        if !self.settings().downloads_offered() {
            return items;
        }
        items
            .push(Item::header(tr!("Available to download")).value(frame.remote.len().to_string()));
        let systems = self.installed_systems();
        let loading = systems
            .iter()
            .filter(|s| self.finder.loading.contains(s.id))
            .count();
        let missing = systems
            .iter()
            .filter(|s| self.finder.uncached.contains(s.id) && !self.finder.loading.contains(s.id))
            .count();
        if loading > 0 {
            items.push(Item::info(
                trn!(
                    "Loading the list of {n} system…",
                    "Loading the lists of {n} systems…",
                    loading
                ),
                "",
            ));
        }
        if missing > 0 {
            items.push(Item::link(
                trn!(
                    "Download the list of {n} more system",
                    "Download the lists of {n} more systems",
                    missing
                ),
                Action::FetchLists,
            ));
        }
        items
    }

    /// The rows of a game's hacks and translations.
    pub(super) fn patch_items(&self, frame: &Frame) -> Vec<Item> {
        let Page::Patches { system, .. } = &frame.page else {
            return Vec::new();
        };
        let query = Query::new(&frame.query);
        let mut norm = String::new();
        frame
            .patches
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                query.is_empty() || {
                    names::normalize_into(&lists::patch_search_text(p), &mut norm);
                    query.matches_normalized(&norm)
                }
            })
            .map(|(i, p)| self.patch_item(system, p, i))
            .collect()
    }

    fn patch_item(&self, system: &str, p: &Patch, i: usize) -> Item {
        let key = p.key();
        let queued = self
            .finder
            .queue
            .iter()
            .find(|j| j.job.patch.as_ref().is_some_and(|pj| pj.key == key));
        let stem = p.output_stem();
        // Variants of a multi-file patch are "<stem minus ']'> - <file>]".
        let variants = format!("{} - ", stem.strip_suffix(']').unwrap_or(&stem));
        let present = self
            .finder
            .presence
            .get(system)
            .is_some_and(|pr| pr.contains(&stem) || pr.contains_prefix(&variants));
        let unsupported = self.finder.unsupported.contains(&key);
        let kind = match p.kind {
            PatchKind::Hack => tr!("Hack"),
            PatchKind::Translation => tr!("Translation"),
        };
        let value = match p.version.trim_start_matches(['v', 'V']) {
            "" => kind.to_owned(),
            v => tr!("{kind} · v{version}", kind, version = v),
        };
        let item = Item::new(Kind::Plain, patch_title(p), Action::Patch(i))
            .value(value)
            .dim(unsupported);
        if let Some(j) = queued {
            let (badge, kind, share) = lists::job_badge(&j.state, j.job.size);
            item.badge(badge, kind).progress(share)
        } else if present {
            item.badge(tr!("On SD"), 1)
        } else if unsupported {
            item.badge(tr!("Unsupported"), 3)
        } else {
            item
        }
    }

    pub(super) fn download_items(&self) -> Vec<Item> {
        self.finder
            .queue
            .iter()
            .map(|v| {
                let (badge, kind, share) = lists::job_badge(&v.state, v.job.size);
                let title = names::strip_ext(&v.job.name);
                Item::new(Kind::Plain, title, Action::Job(v.job.id))
                    .value(tr!(
                        "{system} · {state}",
                        system = v.job.system().map_or(v.job.folder.as_str(), |s| s.id),
                        state = lists::state_text(&v.state, v.job.size)
                    ))
                    .badge(badge, kind)
                    .progress(share)
            })
            .collect()
    }

    /// "3 in queue" for Home.
    pub(super) fn queue_summary(&self) -> String {
        match self.finder.queue.len() {
            0 => String::new(),
            n => trn!("{n} in queue", "{n} in queue", n),
        }
    }

    /// The badge of a system in Games: its active download, or how many
    /// are queued.
    pub(super) fn system_badge(&self, id: &str) -> Option<(String, i32, f32)> {
        // The queue is paused and out of sight while downloads are off.
        if !self.settings().downloads_offered() {
            return None;
        }
        self.queue_badge(|j| j.system().is_some_and(|s| s.id.eq_ignore_ascii_case(id)))
    }

    /// The badge of the jobs that `of` picks: the active download, or how
    /// many are queued.
    pub(super) fn queue_badge(&self, of: impl Fn(&Job) -> bool) -> Option<(String, i32, f32)> {
        let jobs: Vec<&JobView> = self.finder.queue.iter().filter(|j| of(&j.job)).collect();
        let active = jobs
            .iter()
            .find(|j| !matches!(j.state, JobState::Queued | JobState::Failed(_)));
        match active {
            Some(j) => Some(lists::job_badge(&j.state, j.job.size)),
            None if jobs.is_empty() => None,
            None => Some((trn!("{n} queued", "{n} queued", jobs.len()), 2, -1.0)),
        }
    }

    /// The "Downloads" rows of Settings.
    pub(super) fn download_settings_items(&self) -> Vec<Item> {
        let s = self.settings();
        let hidden = match s.left_out_count() {
            0 => tr!("None").to_owned(),
            n => tr!("{n} of {total}", n, total = Category::ALL.len()),
        };
        let downloads = s.downloads_offered();
        let mut items = vec![
            Item::header(tr!("Downloads")),
            Item::toggle(tr!("Download games"), downloads, Action::Downloads),
        ];
        if settings::max_downloads_shown(downloads, crate::os::CAPS.max_downloads) {
            items.push(
                Item::new(
                    Kind::Choice,
                    tr!("Simultaneous downloads"),
                    Action::MaxDownloads,
                )
                .value(s.download_slots().to_string()),
            );
        }
        if downloads {
            items.extend([
                Item::toggle(
                    tr!("Group ROM versions"),
                    s.variants_grouped(),
                    Action::GroupVariants,
                ),
                Item::link(tr!("Hidden ROMs"), Action::Open(Page::HiddenRoms)).value(hidden),
            ]);
        }
        if downloads {
            items.push(Item::toggle(
                tr!("Images of games to download"),
                s.remote_art_wanted(),
                Action::RemoteArt,
            ));
        }
        items.push(self.screenscraper_item());
        items
    }

    pub(super) fn hidden_rom_items(&self) -> Vec<Item> {
        let mut items = vec![Item::info(
            tr!("Left out of the games to download; X shows them"),
            "",
        )];
        items.extend(Category::ALL.map(|c| {
            Item::toggle(
                &tr!("Hide {category}", category = c.label()),
                self.settings().leaves_out(c),
                Action::HideCategory(c),
            )
        }));
        items
    }

    /// A or LEFT/RIGHT on a download setting. `delta` changes a number; 0
    /// switches the setting, or takes the next number and goes back to 1
    /// after the last.
    pub(super) fn change_download_setting(&mut self, action: &Action, delta: i64) {
        let saved = match *action {
            Action::MaxDownloads => {
                let n = self.settings().download_slots();
                let next = match delta {
                    0 if n >= crate::os::CAPS.max_downloads => 1,
                    0 => n + 1,
                    d => n.saturating_add_signed(d as isize),
                };
                if settings::clamp_downloads(next) == n {
                    return;
                }
                self.change_setting(Change::MaxDownloads(next))
            }
            Action::GroupVariants => self.change_setting(Change::GroupVariants),
            Action::RemoteArt => self.change_setting(Change::RemoteArt),
            Action::HideCategory(c) => self.change_setting(Change::HideCategory(c)),
            _ => return,
        };
        if !saved {
            self.toast(tr!("Could not save the settings"));
        }
        self.refilter();
    }

    /// A on a game to download: its download dialog, or its versions.
    pub(super) fn activate_remote(&mut self, n: usize) {
        if matches!(self.page(), Page::Content(_)) {
            self.activate_file(n);
            return;
        }
        let Some((system, entries)) = self.remote_row(n) else {
            return;
        };
        match entries.as_slice() {
            [] => {}
            [e] => self.confirm_download(system, *e),
            [first, ..] => {
                let Some(label) = self.finder.entry(system, *first).map(IndexEntry::label) else {
                    return;
                };
                let mut key = String::new();
                names::game_key(label, &mut key);
                let title = names::split_title(label).0.to_owned();
                self.open(Page::Versions {
                    system: system.id,
                    key,
                    title,
                });
            }
        }
    }

    pub(super) fn confirm_download(&mut self, system: &'static RomFolder, entry: u32) {
        let Some(index) = self.finder.indexes.get(system.id).cloned() else {
            return;
        };
        let Some(e) = index.entries.get(entry as usize) else {
            return;
        };
        let (mut jobs, missing) = dependencies(&self.finder, system, &index, e);
        let mut text = tr!(
            "{size} · saved to Roms/{dir}/",
            size = entry_detail(e),
            dir = crate::os::rom_folder(system)
        );
        if !jobs.is_empty() {
            let names: Vec<&str> = jobs.iter().map(|j| names::strip_ext(&j.name)).collect();
            let size: u64 = jobs.iter().map(|j| j.size).sum();
            text.push('\n');
            text.push_str(&tr!(
                "Also downloads {games} ({size})",
                games = names.join(", "),
                size = human_size(size)
            ));
        }
        if !missing.is_empty() {
            text.push('\n');
            text.push_str(&tr!(
                "Needs {games}, which no source has",
                games = missing.join(", ")
            ));
        }
        let folder = sources::rom_folder(system);
        jobs.extend(job_for(system, &folder, e));
        if self.finder.is_present(system, e.stem()) {
            text.push('\n');
            text.push_str(tr!("Already on the SD card: it will be replaced."));
        }
        if let Some(note) = system.note() {
            text.push('\n');
            text.push_str(crate::i18n::lookup(note));
        }
        let mut options: Vec<(Cow<'static, str>, Option<Confirm>)> =
            vec![(tr!("Download").into(), Some(Confirm::Download(jobs)))];
        let base = library::installed_stem(system, &e.name);
        let n = self.finder.patches_of(system.id, &base).len();
        if n > 0 {
            options.push((
                tr!("Hacks & translations ({n})", n).into(),
                Some(Confirm::Open(Page::Patches {
                    system: system.id,
                    base,
                    entry: Some(entry),
                })),
            ));
        }
        options.push((tr!("Cancel").into(), None));
        self.dialog = Some(Dialog {
            title: e.label().to_owned(),
            text,
            options,
            selected: 0,
        });
    }

    /// SELECT on a game to download.
    pub(super) fn remote_menu(&mut self, n: usize) {
        if matches!(self.page(), Page::Content(_)) {
            self.file_menu(n);
            return;
        }
        let Some((system, entries)) = self.remote_row(n) else {
            return;
        };
        let Some(first) = entries.first().and_then(|&e| self.finder.entry(system, e)) else {
            return;
        };
        let single = entries.len() == 1;
        let title = if single {
            first.label().to_owned()
        } else {
            names::split_title(first.label()).0.to_owned()
        };
        let mut options: Vec<(Cow<'static, str>, Option<Confirm>)> = Vec::new();
        if single {
            options.push((
                tr!("Download").into(),
                Some(Confirm::AskDownload(system, entries[0])),
            ));
            let base = library::installed_stem(system, &first.name);
            let n = self.finder.patches_of(system.id, &base).len();
            if n > 0 {
                options.push((
                    tr!("Hacks & translations ({n})", n).into(),
                    Some(Confirm::Open(Page::Patches {
                        system: system.id,
                        base,
                        entry: Some(entries[0]),
                    })),
                ));
            }
        } else {
            let mut key = String::new();
            names::game_key(first.label(), &mut key);
            options.push((
                tr!("Versions").into(),
                Some(Confirm::Open(Page::Versions {
                    system: system.id,
                    key,
                    title: title.clone(),
                })),
            ));
        }
        let job = entries
            .iter()
            .filter_map(|&e| self.finder.entry(system, e))
            .find_map(|e| self.finder.job(system, &e.name))
            .map(|j| j.job.id);
        if let Some(id) = job {
            options.push((
                tr!("Move to end of queue").into(),
                Some(Confirm::MoveToEnd(id)),
            ));
            options.push((tr!("Cancel download").into(), Some(Confirm::CancelJob(id))));
        }
        self.dialog = Some(Dialog {
            title,
            text: String::new(),
            options,
            selected: 0,
        });
    }

    /// The "Hacks & translations" option of a game on the SD card, when the
    /// catalogue has some for it. Only for games at the top of the system's
    /// folder, where patched copies go.
    pub(super) fn game_patches_option(
        &mut self,
        file: &str,
    ) -> Option<(Cow<'static, str>, Option<Confirm>)> {
        let frame = self.stack.last()?;
        let system = self.frame_system(frame)?;
        self.finder.load_patches(system);
        // The catalogue names a game without its extension, whatever it is
        // (.zip, .gba, .cue, .m3u...): a disc game's file is its .cue or .m3u.
        let stem = games::game_stem(Path::new(file));
        let n = self.finder.patches_of(system.id, &stem).len();
        (n > 0).then(|| {
            (
                tr!("Hacks & translations ({n})", n).into(),
                Some(Confirm::Open(Page::Patches {
                    system: system.id,
                    base: stem,
                    entry: None,
                })),
            )
        })
    }

    /// "Download SBI file" for a PlayStation game in a ROM folder whose
    /// discs lack their LibCrypt file. The system comes from the page's
    /// emulator, so the option stays when downloads are off.
    pub(super) fn game_sbi_option(
        &self,
        rompath: &Path,
    ) -> Option<(Cow<'static, str>, Option<Confirm>)> {
        let Page::Folder { emu, .. } = &self.stack.last()?.page else {
            return None;
        };
        let system = RomFolder::by_id(&self.emulators.get(*emu)?.0.id)?;
        (sbi::applies(system) && !sbi::missing(rompath).is_empty()).then(|| {
            (
                tr!("Download SBI file").into(),
                Some(Confirm::FetchSbi(rompath.to_owned())),
            )
        })
    }

    /// A on a patch: fetches its archive to see which patch files it has;
    /// [`Event::PatchFiles`] goes on in [`App::confirm_patch`].
    pub(super) fn inspect_patch(&mut self, i: usize) {
        let Some(p) = self.stack.last().and_then(|f| f.patches.get(i).copied()) else {
            return;
        };
        let key = p.key();
        if self.finder.unsupported.contains(&key) {
            self.toast(no_patch_file());
            return;
        }
        let Some(system) = RomFolder::by_id(p.system) else {
            return;
        };
        if !self.finder.send(Command::InspectPatch {
            system,
            key: key.clone(),
        }) {
            self.toast(tr!("The download thread did not start"));
            return;
        }
        self.finder.inspecting = Some(key);
        self.toast(tr!("Fetching the patch from the romhacking.net archive…"));
    }

    /// The patch `key` of the open Hacks & translations page.
    fn page_patch(&self, key: &str) -> Option<&'static Patch> {
        self.stack
            .last()?
            .patches
            .iter()
            .copied()
            .find(|p| p.key() == key)
    }

    /// Offers to install patch `key`: straight away with a single choice
    /// (a patch file, or a disc game's set of files), otherwise after
    /// choosing one of `choices`.
    fn confirm_patch(&mut self, key: &str, choices: Vec<patches::Choice>) {
        let Some(p) = self.page_patch(key) else {
            return;
        };
        match choices.as_slice() {
            [] => {
                self.finder.unsupported.insert(key.to_owned());
                self.toast(no_patch_file());
            }
            [choice] => self.confirm_patch_file(key, choice, false),
            _ => {
                let mut text = p.describe();
                text.push('\n');
                text.push_str(&if choices.len() > MAX_PATCH_CHOICES {
                    tr!(
                        "{n} patch files: choose one (first {shown} shown)",
                        n = choices.len(),
                        shown = MAX_PATCH_CHOICES
                    )
                } else {
                    tr!("{n} patch files: choose one", n = choices.len())
                });
                let options = choices
                    .iter()
                    .take(MAX_PATCH_CHOICES)
                    .map(|c| {
                        let label = match c.discs.len() {
                            0 | 1 => c.label.rsplit('/').next().unwrap_or(&c.label).to_owned(),
                            n => trn!("{name} ({n} disc)", "{name} ({n} discs)", n, name = c.label),
                        };
                        (
                            label.into(),
                            Some(Confirm::ChoosePatchFile(key.to_owned(), c.clone())),
                        )
                    })
                    .chain(std::iter::once((tr!("Cancel").into(), None)))
                    .collect();
                self.dialog = Some(Dialog {
                    title: patch_title(p),
                    text,
                    options,
                    selected: 0,
                });
            }
        }
    }

    /// Asks to install patch file (or set) `choice` of patch `key`, keeping
    /// or removing the original game. `several`: the archive has other
    /// choices, so the output name includes this one's.
    pub(super) fn confirm_patch_file(
        &mut self,
        key: &str,
        choice: &patches::Choice,
        several: bool,
    ) {
        let Some(Page::Patches {
            system,
            base,
            entry,
        }) = self.stack.last().map(|f| f.page.clone())
        else {
            return;
        };
        let Some(system) = RomFolder::by_id(system) else {
            return;
        };
        let Some(p) = patches::by_key(system, key) else {
            return;
        };
        let stem = match (several, choice.discs.len()) {
            (false, _) => p.output_stem(),
            (true, 0 | 1) => p.output_stem_for(Some(&choice.label)),
            (true, _) => p.output_stem_tagged(&choice.label),
        };
        let mut text = p.describe();
        text.push('\n');
        text.push_str(&tr!(
            "Saved to Roms/{dir}/ as\n{stem}",
            dir = crate::os::rom_folder(system),
            stem
        ));
        let mut base_jobs = Vec::new();
        let base_entry = entry.and_then(|e| self.finder.entry(system, e));
        let roms = self.finder.paths.game_dir(system, &base);
        let installed_discs = system
            .discs()
            .then(|| roms::find_disc_game(&roms, &base).ok())
            .flatten()
            .map_or(0, |(_, cues)| cues.len());
        if p.discs.len() > 1 && installed_discs < p.discs.len() {
            // Every missing disc of the original game, as the download list
            // has them. The .m3u is there as soon as the first disc is.
            let discs = self.missing_discs(system, &base);
            if discs.is_empty() && installed_discs == 0 {
                self.toast(tr!("The original game is not on the SD card any more"));
                return;
            }
            let size: u64 = discs.iter().map(|j| j.size).sum();
            text.push('\n');
            text.push_str(&trn!(
                "Also downloads the original game ({n} disc, {size})",
                "Also downloads the original game ({n} discs, {size})",
                discs.len(),
                size = human_size(size)
            ));
            base_jobs = discs;
        } else if !self.finder.is_present(system, &base) {
            match base_entry {
                Some(e) if self.finder.job(system, &e.name).is_none() => {
                    text.push('\n');
                    text.push_str(&tr!(
                        "Also downloads the original game ({size})",
                        size = human_size(e.size)
                    ));
                    base_jobs.extend(job_for(system, &sources::rom_folder(system), e));
                }
                Some(_) => {}
                None => {
                    self.toast(tr!("The original game is not on the SD card any more"));
                    return;
                }
            }
        }
        if system.discs() {
            // The tracks on the SD card. For an original still to download,
            // its zips or the data tracks the catalogue knows, if larger.
            let size = roms::find_disc_game(&roms, &base)
                .map(|(_, cues)| {
                    let discs: Vec<library::DiscPatch> = cues
                        .into_iter()
                        .map(|cue| library::DiscPatch {
                            cue,
                            ..library::DiscPatch::default()
                        })
                        .collect();
                    library::discs_size(&discs)
                })
                .unwrap_or_else(|_| {
                    let data: u64 = p.discs.iter().map(|d| d.size).sum();
                    data.max(base_jobs.iter().map(|j| j.size).sum())
                });
            text.push('\n');
            text.push_str(&tr!(
                "Needs about {size} free: the patched copy has all the tracks",
                size = human_size(size)
            ));
        }
        if self.finder.is_present(system, &stem) {
            text.push('\n');
            text.push_str(tr!("Already on the SD card: it will be replaced."));
        }
        let jobs = |remove_base: bool| {
            let mut jobs = base_jobs.clone();
            jobs.push(Job {
                id: crate::finder::model::jobs::new_job_id(),
                folder: sources::rom_rel(system),
                source: p.source.to_owned(),
                name: stem.clone(),
                patch: Some(PatchJob {
                    key: key.to_owned(),
                    file: choice.label.clone(),
                    discs: choice.discs.clone(),
                    remove_base,
                }),
                ..Job::default()
            });
            jobs
        };
        let options = vec![
            (tr!("Install").into(), Some(Confirm::Download(jobs(false)))),
            (
                tr!("Install, remove original").into(),
                Some(Confirm::Download(jobs(true))),
            ),
            (tr!("Cancel").into(), None),
        ];
        self.dialog = Some(Dialog {
            title: patch_title(p),
            text,
            options,
            selected: 0,
        });
    }

    /// Download jobs for the discs of the multi-disc game `base` that are
    /// neither on the SD card nor queued, from the system's index.
    fn missing_discs(&self, system: &'static RomFolder, base: &str) -> Vec<Job> {
        let Some(index) = self.finder.indexes.get(system.id) else {
            return Vec::new();
        };
        let folder = sources::rom_folder(system);
        let mut discs: Vec<&IndexEntry> = index
            .entries
            .iter()
            .filter(|e| library::installed_stem(system, &e.name).eq_ignore_ascii_case(base))
            .collect();
        discs.sort_by(|a, b| a.name.cmp(&b.name));
        discs
            .into_iter()
            .filter(|e| {
                !self.finder.is_present(system, e.stem())
                    && self.finder.job(system, &e.name).is_none()
            })
            .filter_map(|e| job_for(system, &folder, e))
            .collect()
    }

    /// Asks to fetch images for the games of `system` that have none.
    pub(super) fn confirm_fetch_art(&mut self, system: &'static RomFolder) {
        if system.thumbs().is_empty() {
            self.toast(tr!("No image source for {system}", system = system.name()));
            return;
        }
        let kinds = self.settings().art_kinds();
        if kinds.is_empty() {
            self.toast(tr!("Both game images are set to None in Settings"));
            return;
        }
        let extensions = self.finder.paths.emulator_extensions(system.id);
        let sets = crate::finder::model::sources::rom_folder(system).sets();
        let paths = &self.finder.paths;
        // Each game with its box art file, which the images thread reports.
        // A BIOS gets no image.
        let mut stems: Vec<(String, PathBuf)> = paths
            .rom_dirs(system)
            .iter()
            .flat_map(|dir| {
                let imgs = thumbs::image_dir(dir);
                let games = library::games_without_image(
                    dir,
                    extensions.as_deref(),
                    system.discs(),
                    &kinds,
                );
                let titles = thumbs::arcade_titles(paths, system, games.iter().map(String::as_str));
                games
                    .into_iter()
                    .filter(|stem| {
                        let title = titles.get(stem).map(String::as_str);
                        !thumbs::candidates_in(sets, title, stem).is_empty()
                    })
                    .map(|stem| {
                        let key =
                            crate::finder::model::paths::lexical(&imgs.join(format!("{stem}.png")));
                        (stem, key)
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        stems.sort();
        stems.dedup_by(|a, b| a.0 == b.0);
        if stems.is_empty() {
            self.toast(tr!(
                "Every game in Roms/{dir} has an image",
                dir = crate::os::rom_folder(system)
            ));
            return;
        }
        let order: Vec<&str> = kinds.iter().map(|k| k.label()).collect();
        self.dialog = Some(Dialog {
            title: tr!("Images for {system}", system = system.name()),
            text: trn!(
                "{n} game in Roms/{dir} lacks an image. From thumbnails.libretro.com: {types}.",
                "{n} games in Roms/{dir} lack an image. From thumbnails.libretro.com: {types}.",
                stems.len(),
                dir = crate::os::rom_folder(system),
                types = order.join(", ")
            ),
            options: opts(vec![
                (tr!("Fetch images"), Some(Confirm::FetchArt(system, stems))),
                (tr!("Cancel"), None),
            ]),
            selected: 0,
        });
    }

    /// A on a job in Downloads.
    pub(super) fn job_menu(&mut self, id: JobId) {
        let Some(view) = self.finder.queue.iter().find(|j| j.job.id == id) else {
            return;
        };
        self.dialog = Some(Dialog {
            title: names::strip_ext(&view.job.name).to_owned(),
            text: lists::state_text(&view.state, view.job.size),
            options: opts(vec![
                (tr!("Move to end of queue"), Some(Confirm::MoveToEnd(id))),
                (tr!("Cancel download"), Some(Confirm::CancelJob(id))),
                (tr!("Back"), None),
            ]),
            selected: 0,
        });
    }

    /// Downloads the lists of the installed systems that have none.
    pub(super) fn fetch_lists(&mut self) {
        let missing: Vec<&'static RomFolder> = self
            .installed_systems()
            .into_iter()
            .filter(|s| self.finder.uncached.contains(s.id))
            .collect();
        self.toast(trn!(
            "Downloading the list of {n} system…",
            "Downloading the lists of {n} systems…",
            missing.len()
        ));
        for system in missing {
            self.finder.uncached.remove(system.id);
            self.finder.load_index(system, IndexMode::FetchIfMissing);
        }
    }

    /// Asks which SD card the games of `jobs` go to, when the console has
    /// more than one in it. The choice is asked each time, because a card
    /// can be taken out between two downloads.
    fn ask_card(&mut self, jobs: Vec<Job>, cards: Vec<PathBuf>) {
        let text = match jobs.last() {
            Some(j) if j.system().is_none() => tr!(
                "The file is saved to {dir}/ on the card you choose.",
                dir = j.folder
            ),
            last => tr!(
                "The game is saved to Roms/{dir}/ on the card you choose.",
                dir = last.and_then(Job::system).map_or("", crate::os::rom_folder)
            ),
        };
        let mut options: Vec<(Cow<'static, str>, Option<Confirm>)> = cards
            .into_iter()
            .enumerate()
            .map(|(i, card)| {
                let free = library::free_bytes(&card)
                    .map_or_else(|_| tr!("unknown").to_owned(), human_size);
                let label = tr!(
                    "Card {n} ({path}): {free} free",
                    n = i + 1,
                    path = card.display(),
                    free
                );
                let jobs = jobs
                    .iter()
                    .cloned()
                    .map(|j| Job {
                        card: Some(card.clone()),
                        ..j
                    })
                    .collect();
                (label.into(), Some(Confirm::Download(jobs)))
            })
            .collect();
        options.push((tr!("Cancel").into(), None));
        self.dialog = Some(Dialog {
            title: tr!("Which SD card?").into(),
            text,
            options,
            selected: 0,
        });
    }

    /// Runs the download parts of a confirmed dialog option. False if
    /// `confirm` is not one of them.
    pub(super) fn confirm_download_action(&mut self, confirm: Confirm) -> bool {
        match confirm {
            Confirm::AskDownload(system, e) => self.confirm_download(system, e),
            Confirm::Download(jobs) => {
                // A file of a content folder goes to a card that has the
                // folder's sources.
                let cards = match jobs.last().filter(|j| j.system().is_none()) {
                    Some(j) => self.folder_cards(&j.folder),
                    None => self.finder.paths.cards(),
                };
                if cards.len() > 1
                    && jobs.iter().all(|j| j.card.is_none())
                    && jobs.iter().any(|j| j.patch.is_none())
                {
                    self.ask_card(jobs, cards);
                    return true;
                }
                let Some(last) = jobs.last() else {
                    return true;
                };
                let text = tr!("Queued {game}", game = names::strip_ext(&last.name));
                if jobs
                    .into_iter()
                    .all(|j| self.finder.send(Command::Enqueue(Box::new(j))))
                {
                    self.toast(text);
                } else {
                    self.toast(tr!("The download thread did not start"));
                }
            }
            Confirm::MoveToEnd(id) => {
                self.finder.send(Command::MoveToEnd(id));
            }
            Confirm::CancelJob(id) => {
                self.finder.send(Command::Cancel(id));
            }
            Confirm::AskFetchArt(system) => self.confirm_fetch_art(system),
            Confirm::AskFetchInfo(system) => self.confirm_fetch_info(system),
            Confirm::FetchInfo(system) => self.fetch_info(system),
            Confirm::FetchGame {
                system,
                game,
                images,
                info,
            } => self.fetch_game(system, game, images, info),
            Confirm::FetchSbi(game) => {
                if self.finder.send(Command::FetchSbi { game }) {
                    self.toast(tr!("Downloading the SBI file…"));
                } else {
                    self.toast(tr!("The download thread did not start"));
                }
            }
            Confirm::FetchArt(system, games) => {
                self.toast(trn!(
                    "Fetching {n} image for {system}",
                    "Fetching {n} images for {system}",
                    games.len(),
                    system = system.name()
                ));
                let (stems, keys): (Vec<String>, Vec<PathBuf>) = games.into_iter().unzip();
                if self.finder.send(Command::FetchArt { system, stems }) {
                    self.art_queued
                        .extend(keys.into_iter().map(|key| (key, system.id)));
                }
            }
            Confirm::RefreshIndex(system) => {
                self.toast(tr!(
                    "Downloading the list of {system}…",
                    system = system.name()
                ));
                self.finder.refreshing.insert(system.id);
                self.finder.loading.remove(system.id);
                // "Refresh download list" reads the source files again too.
                sources::reload(&sources::rom_rel(system));
                self.finder.load_index(system, IndexMode::Refresh);
            }
            Confirm::AskFile(rel, e) => self.confirm_file_download(&rel, e),
            Confirm::RefreshFolder(rel) => self.refresh_folder(&rel),
            Confirm::ChoosePatchFile(key, choice) => self.confirm_patch_file(&key, &choice, true),
            Confirm::StartGame(rom) => self.launch_game(&rom),
            Confirm::StopSync => self.stop_sync(),
            Confirm::PlayUnsynced(rom) => {
                self.stop_sync();
                self.hand_over_game(&rom);
            }
            Confirm::PlayWithState(rom) => {
                self.stop_sync();
                if self.restore_auto_state(&rom) {
                    self.hand_over_game(&rom);
                }
            }
            Confirm::StartApp(app) => self.launch_app(&app),
            Confirm::ChooseApp(app) => self.start_app(app),
            Confirm::Exit => self.exit(),
            Confirm::DisableDownloads => self.apply_downloads(false),
            _ => return false,
        }
        true
    }

    /// Handles a worker event.
    pub(super) fn on_finder_event(&mut self, e: Event) {
        match e {
            Event::Index { system, result } => {
                self.finder.loading.remove(system.id);
                // The load also listed the patches that match games by
                // stem, whatever became of the catalogue.
                self.finder.patches.remove(system.id);
                self.finder.load_patches(system);
                let refreshed = self.finder.refreshing.remove(system.id);
                match result {
                    Ok(Some(index)) => {
                        // Sources that failed while the others gave rows.
                        if index.errors.is_empty() {
                            self.finder.index_errors.remove(system.id);
                        } else {
                            self.finder
                                .index_errors
                                .insert(system.id, index.errors.join("; "));
                        }
                        self.finder.uncached.remove(system.id);
                        if self.wanted_systems().contains(system.id) {
                            self.finder.indexes.insert(system.id, index);
                            self.refilter();
                        }
                        if refreshed {
                            self.toast(tr!("List of {system} updated", system = system.name()));
                        }
                    }
                    Ok(None) => {
                        self.finder.uncached.insert(system.id);
                    }
                    Err(err) => {
                        if refreshed
                            || self
                                .stack
                                .last()
                                .and_then(|f| self.frame_system(f))
                                .is_some_and(|s| s.id == system.id)
                        {
                            self.toast(tr!(
                                "Could not load the list of {system}",
                                system = system.name()
                            ));
                        }
                        tracing::warn!("list of {}: {err}", system.id);
                        self.finder.index_errors.insert(system.id, err);
                        // The rows show the patches found by stem.
                        self.refilter();
                    }
                }
            }
            Event::Queue(queue) => self.finder.queue = queue,
            Event::PatchProgress { key, done, total } => {
                if self.finder.inspecting.as_deref() == Some(key.as_str()) {
                    self.toast(tr!(
                        "Fetching the patch from the romhacking.net archive… {done} of {total}",
                        done = human_size(done),
                        total = human_size(total)
                    ));
                }
            }
            Event::PatchFiles { key, result } => {
                if self.finder.inspecting.as_deref() == Some(key.as_str()) {
                    self.finder.inspecting = None;
                    self.toast = None;
                    match result {
                        Ok(choices) => self.confirm_patch(&key, choices),
                        Err(e) => self.toast(tr!("Patch not available: {e}", e)),
                    }
                }
            }
            Event::FolderIndex { folder, result } => self.on_folder_index(folder, result),
            Event::FileInstalled { folder, name } => {
                tracing::info!("installed {name} in {folder}");
                self.on_file_installed(&folder, &name);
            }
            Event::Installed { system, name } => {
                self.finder.rescan(system);
                self.reread_folders(system);
                self.refilter();
                self.toast(tr!("Installed {game}", game = names::strip_ext(&name)));
            }
            Event::Art {
                system,
                done,
                total,
                found,
                error,
            } => {
                // The games of a batch that stopped early are not queued any
                // more.
                if error.is_some() || done == total {
                    self.art_queued.retain(|_, id| *id != system.id);
                }
                let text = match error {
                    Some(err) => {
                        tr!(
                            "Images for {system} stopped: {err}",
                            system = system.name(),
                            err
                        )
                    }
                    None if done == total => tr!(
                        "Images for {system}: {found} of {total} found",
                        system = system.name(),
                        found,
                        total
                    ),
                    None => tr!(
                        "Images for {system}: {done} of {total}, {found} found",
                        system = system.name(),
                        done,
                        total,
                        found
                    ),
                };
                self.toast(text);
            }
            Event::Info {
                system,
                stem,
                found,
            } => {
                self.on_info_saved(system.id, &stem);
                if let Some(found) = found {
                    self.on_game_info(&stem, found);
                }
            }
            Event::Sbi { result } => match result {
                Ok(n) if n > 0 => self.toast(trn!("{n} SBI file saved", "{n} SBI files saved", n)),
                Ok(_) => self.toast(tr!("No SBI file to download")),
                Err(_) => self.toast(tr!("Could not download the SBI file")),
            },
            Event::ArtStarted { key } => self.on_art_started(key),
            Event::ArtFinished { key, failed } => self.on_art_finished(key, failed),
            Event::InfoBatch {
                system,
                done,
                total,
                found,
                error,
            } => self.on_info_batch(system, done, total, found, error),
            Event::Stopped => {
                tracing::info!("download worker stopped");
                self.art_queued.clear();
                self.art_fetching = None;
                self.done = true;
            }
        }
    }

    /// Reads again the open folders of `system`, after an install.
    fn reread_folders(&mut self, system: &RomFolder) {
        for i in 0..self.stack.len() {
            let Page::Folder { emu, path } = &self.stack[i].page else {
                continue;
            };
            let Some((e, _)) = self.emulators.get(*emu) else {
                continue;
            };
            if RomFolder::by_id(&e.id).is_some_and(|s| s == system) {
                let entries = games::list(e, path, Some(&self.paths.arcade_names));
                self.stack[i].entries = entries;
            }
        }
        self.games_stale = true;
    }

    /// The queued downloads that exiting would pause. None while downloads
    /// are off, because the queue is paused already.
    fn paused_on_exit(&self) -> usize {
        if self.settings().downloads_offered() {
            self.finder.queue.len()
        } else {
            0
        }
    }

    /// A or LEFT/RIGHT on "Download games". Turning downloads off asks
    /// first when the queue has jobs.
    pub(super) fn set_downloads(&mut self, on: bool) {
        if on == self.settings().downloads_offered() {
            return;
        }
        let n = self.finder.queue.len();
        if !on && n > 0 {
            let text = trn!(
                "The queued download stays paused until downloads are turned back on.",
                "{n} queued downloads stay paused until downloads are turned back on.",
                n
            );
            self.dialog = Some(Dialog {
                title: tr!("Turn off downloads?").into(),
                text,
                options: opts(vec![
                    (tr!("Cancel"), None),
                    (tr!("Turn off"), Some(Confirm::DisableDownloads)),
                ]),
                selected: 0,
            });
            return;
        }
        self.apply_downloads(on);
    }

    /// Turns downloads on or off: pauses or resumes the queue, and frees or
    /// loads what the pages show.
    pub(super) fn apply_downloads(&mut self, on: bool) {
        if !self.change_setting(Change::Downloads(on)) {
            self.toast(tr!("Could not save the settings"));
        }
        self.release_indexes();
        self.refilter();
    }

    /// B or MENU on Home: exits, after asking when downloads are queued.
    /// In MainUI's place, only MENU does, to the GameSwitcher.
    pub(super) fn quit(&mut self) {
        let n = self.paused_on_exit();
        if n == 0 {
            self.exit();
            return;
        }
        let (title, option) = if self.paths.home {
            (tr!("Open the GameSwitcher?"), tr!("Open"))
        } else {
            (tr!("Exit Kiln?"), tr!("Exit"))
        };
        self.dialog = Some(Dialog {
            title: title.into(),
            text: trn!(
                "The download pauses and goes on the next time Kiln opens.",
                "{n} downloads pause and go on the next time Kiln opens.",
                n
            ),
            options: opts(vec![(tr!("Stay"), None), (option, Some(Confirm::Exit))]),
            selected: 0,
        });
    }

    /// Exits, to the GameSwitcher in MainUI's place.
    fn exit(&mut self) {
        if self.paths.home {
            self.open_game_switcher();
        } else {
            self.stop();
        }
    }

    /// Starts `rom`, after asking when downloads are queued: Kiln exits to
    /// run the game, which pauses them.
    pub(super) fn start_game(&mut self, rom: &Rom) {
        let n = self.paused_on_exit();
        if n == 0 {
            self.launch_game(rom);
            return;
        }
        self.dialog = Some(Dialog {
            title: tr!("Play {game}?", game = rom.label),
            text: trn!(
                "The download pauses while you play and goes on the next time Kiln opens.",
                "{n} downloads pause while you play and go on the next time Kiln opens.",
                n
            ),
            options: opts(vec![
                (tr!("Cancel"), None),
                (tr!("Play"), Some(Confirm::StartGame(rom.clone()))),
            ]),
            selected: 0,
        });
    }

    /// Starts `rom` after its Game sync, when it has one.
    fn launch_game(&mut self, rom: &Rom) {
        if !self.sync_before_launch(rom) {
            self.hand_over_game(rom);
        }
    }

    /// Hands `rom` to runtime.sh and exits.
    pub(super) fn hand_over_game(&mut self, rom: &Rom) {
        match games::launch(&self.paths, rom) {
            Ok(()) => {
                self.save_pages();
                self.stop();
            }
            Err(e) => {
                tracing::warn!("starting {}: {e}", rom.label);
                self.toast(tr!("Could not start the game"));
            }
        }
    }

    /// Starts `app`, first asking for the card when the app shows one card
    /// at a time (the RG35XXSP's E-book reader).
    pub(super) fn open_app(&mut self, app: apps::App) {
        #[cfg(feature = "rg35xxsp")]
        let choices = crate::os::rg35xxsp::apps::card_choices(&app, &self.paths.cards());
        #[cfg(feature = "miyoo")]
        let choices: Vec<(std::path::PathBuf, apps::App)> = Vec::new();
        if choices.is_empty() {
            self.start_app(app);
            return;
        }
        let mut options: Vec<(Cow<'static, str>, Option<Confirm>)> = choices
            .into_iter()
            .enumerate()
            .map(|(i, (card, app))| {
                let label = tr!("Card {n} ({path})", n = i + 1, path = card.display());
                (label.into(), Some(Confirm::ChooseApp(app)))
            })
            .collect();
        options.push((tr!("Cancel").into(), None));
        self.dialog = Some(Dialog {
            title: tr!("Which SD card?").into(),
            text: String::new(),
            options,
            selected: 0,
        });
    }

    /// Starts `app`, after asking when downloads are queued, as
    /// [`App::start_game`] does.
    pub(super) fn start_app(&mut self, app: apps::App) {
        let n = self.paused_on_exit();
        if n == 0 {
            self.launch_app(&app);
            return;
        }
        self.dialog = Some(Dialog {
            title: tr!("Open {app}?", app = app.label),
            text: trn!(
                "The download pauses while the app runs and goes on the next time Kiln opens.",
                "{n} downloads pause while the app runs and go on the next time Kiln opens.",
                n
            ),
            options: opts(vec![
                (tr!("Cancel"), None),
                (tr!("Open"), Some(Confirm::StartApp(app))),
            ]),
            selected: 0,
        });
    }

    /// Hands `app` to runtime.sh and exits.
    fn launch_app(&mut self, app: &apps::App) {
        match apps::launch(&self.paths, app) {
            Ok(()) => {
                self.save_pages();
                self.stop();
            }
            Err(e) => {
                tracing::warn!("starting {}: {e}", app.label);
                self.toast(tr!("Could not start the app"));
            }
        }
    }

    /// Exits once the worker has stopped the downloads and saved the queue.
    pub(super) fn stop(&mut self) {
        if !self.finder.running() {
            self.done = true;
            return;
        }
        if self.finder.quitting.is_some() {
            return;
        }
        self.finder.send(Command::Shutdown);
        self.finder.quitting = Some(Instant::now());
        if !self.finder.queue.is_empty() {
            self.toast(tr!("Pausing downloads…"));
        }
    }

    /// Exits anyway when the worker takes too long to stop.
    pub(super) fn check_quit(&mut self) {
        if self
            .finder
            .quitting
            .is_some_and(|t| t.elapsed() > QUIT_TIMEOUT)
        {
            tracing::warn!("the download worker did not stop in time");
            self.done = true;
        }
    }
}
