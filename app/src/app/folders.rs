//! The pages of the content folders that are not ROM folders, such as
//! `BIOS/` and `Media/Music/`. Downloads lists them after the queue. A
//! folder's page shows the files in the folder, then the files its sources
//! offer, as a ROM folder does for games, with no images, versions or
//! patches.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use super::{Action, App, Confirm, Dialog, Frame, Item, Kind, Page, opts};
use crate::finder::index::{Entry as IndexEntry, Index};
use crate::finder::lists::{self, Matches, human_size};
use crate::finder::model::jobs::JobView;
use crate::finder::model::names::{Flags, Query};
use crate::finder::model::sources::{self, ContentFolder, Folder};
use crate::finder::worker::{self, Command, IndexMode};

/// The files of a content folder on the cards: the rows at the top of its
/// page, and what counts as present among the files to download.
#[derive(Debug, Default)]
pub(super) struct Files {
    /// Name and size of each file, sorted by name, once per name.
    pub list: Vec<(String, u64)>,
    names: HashSet<String>,
    dirs: Vec<PathBuf>,
}

impl Files {
    /// Reads `dirs`, the folder on each card. Folders and hidden files,
    /// such as `.kiln.toml` and the partial downloads, are left out.
    pub fn scan(dirs: &[PathBuf]) -> Files {
        let mut list = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                let Ok(name) = e.file_name().into_string() else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = e.metadata()
                    && meta.is_file()
                {
                    list.push((name, meta.len()));
                }
            }
        }
        list.sort_by(|a, b| a.0.cmp(&b.0));
        list.dedup_by(|a, b| a.0 == b.0);
        let names = list.iter().map(|(n, _)| n.clone()).collect();
        Files {
            list,
            names,
            dirs: dirs.to_vec(),
        }
    }

    /// Whether the file `name` of a source is in the folder on a card,
    /// with that exact name. A name with a folder in it (`sub/file.bin`)
    /// is looked up on the cards.
    pub fn contains(&self, name: &str) -> bool {
        if name.contains('/') {
            self.dirs.iter().any(|d| d.join(name).is_file())
        } else {
            self.names.contains(name)
        }
    }
}

/// The entries of `index` to download: those matching `query` that are not
/// `present`, one row each. The hidden ROM categories do not apply, because
/// they would hide every file of a BIOS folder.
pub(super) fn available(
    index: &Index,
    query: &Query,
    present: impl Fn(&str) -> bool,
    norm: &mut String,
) -> Matches<u32> {
    lists::available(
        index,
        query,
        Flags::default(),
        false,
        |e| present(&e.name),
        norm,
    )
}

/// The state of the content folders' pages, by folder path relative to a
/// card's root.
#[derive(Debug, Default)]
pub(super) struct Folders {
    /// The content folders found when Downloads opened.
    pub found: Vec<ContentFolder>,
    /// Lists of the folders the open pages show.
    indexes: HashMap<String, Arc<Index>>,
    errors: HashMap<String, String>,
    loading: HashSet<String>,
    /// Lists refreshed from a menu, announced when they arrive.
    refreshing: HashSet<String>,
    /// Files of the folders the open pages show.
    files: HashMap<String, Files>,
}

impl App {
    /// The content folder whose files a page shows. None while downloads
    /// are off.
    pub(super) fn frame_folder<'a>(&self, frame: &'a Frame) -> Option<&'a str> {
        match &frame.page {
            Page::Content(rel) if self.finder.prefs().downloads_offered() => Some(rel),
            _ => None,
        }
    }

    fn current_folder(&self) -> Option<String> {
        self.stack
            .last()
            .and_then(|f| self.frame_folder(f))
            .map(str::to_owned)
    }

    /// The sources of the content folder `rel`.
    fn folder_sources(&self, rel: &str) -> Arc<Folder> {
        self.folders
            .found
            .iter()
            .find(|f| f.rel == rel)
            .map_or_else(|| sources::folder(rel), ContentFolder::sources)
    }

    /// The folder `rel` on each card in the console, whether it exists or
    /// not.
    fn folder_dirs(&self, rel: &str) -> Vec<PathBuf> {
        self.finder
            .paths
            .cards()
            .into_iter()
            .map(|c| c.join(rel))
            .collect()
    }

    /// The cards a download into `rel` can go to: those whose folder has
    /// the sources file, else every card in the console.
    pub(super) fn folder_cards(&self, rel: &str) -> Vec<PathBuf> {
        let cards = self.finder.paths.cards();
        let with: Vec<PathBuf> = match self.folders.found.iter().find(|f| f.rel == rel) {
            Some(f) => cards
                .iter()
                .filter(|c| f.dirs.contains(&c.join(rel)))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        if with.is_empty() { cards } else { with }
    }

    /// Looks for the content folders of the cards, when Downloads opens.
    pub(super) fn find_content_folders(&mut self) {
        self.folders.found = sources::content_folders(&self.finder.paths.cards());
    }

    /// Reads what the page of the folder `rel` needs: its files and the
    /// list of files to download.
    pub(super) fn prepare_folder(&mut self, rel: &str) {
        let dirs = self.folder_dirs(rel);
        self.clean_partials(&dirs);
        self.folders
            .files
            .insert(rel.to_owned(), Files::scan(&dirs));
        if !self.folders.indexes.contains_key(rel) {
            // Wi-Fi up: an index or HTTP listing read a day ago or more is
            // checked with its server.
            let mode = if self.online() {
                IndexMode::Revalidate
            } else {
                IndexMode::FetchIfMissing
            };
            self.load_folder(rel, mode);
        }
    }

    fn load_folder(&mut self, rel: &str, mode: IndexMode) {
        if !self.folders.loading.insert(rel.to_owned()) {
            return;
        }
        self.folders.errors.remove(rel);
        let command = Command::LoadFolder {
            folder: rel.to_owned(),
            mode,
        };
        if !self.finder.send_command(command) {
            self.folders.loading.remove(rel);
            self.folders.errors.insert(
                rel.to_owned(),
                tr!("the download thread did not start").into(),
            );
        }
    }

    /// Frees the lists and the files of the folders no open page shows.
    pub(super) fn release_folders(&mut self) {
        let open: HashSet<String> = self
            .stack
            .iter()
            .filter_map(|f| self.frame_folder(f))
            .map(str::to_owned)
            .collect();
        self.folders.indexes.retain(|rel, _| open.contains(rel));
        self.folders.files.retain(|rel, _| open.contains(rel));
    }

    /// The files to download of a content folder's page.
    pub(super) fn filter_files(&self, frame: &Frame, norm: &mut String) -> Matches<u32> {
        let Some(rel) = self.frame_folder(frame) else {
            return Matches::default();
        };
        let (Some(index), Some(files)) =
            (self.folders.indexes.get(rel), self.folders.files.get(rel))
        else {
            return Matches::default();
        };
        available(
            index,
            &Query::new(&frame.query),
            |n| files.contains(n),
            norm,
        )
    }

    /// The rows of Downloads: the queue, then the content folders when the
    /// cards have some.
    pub(super) fn downloads_page_items(&self) -> Vec<Item> {
        let jobs = self.download_items();
        if self.folders.found.is_empty() {
            return jobs;
        }
        let mut items = vec![Item::header(tr!("Queue")).value(jobs.len().to_string())];
        if jobs.is_empty() {
            items.push(Item::info(tr!("No download in the queue"), ""));
        }
        items.extend(jobs);
        items.push(Item::header(tr!("Folders")));
        items.extend(self.folders.found.iter().map(|f| {
            let item = Item::link(&f.rel, Action::Open(Page::Content(f.rel.clone())));
            match self.queue_badge(|j| j.folder == f.rel) {
                Some((badge, kind, share)) => item.badge(badge, kind).progress(share),
                None => item,
            }
        }));
        items
    }

    /// The rows of a content folder's page: its files, then the header of
    /// the files to download and the line that says why there are none
    /// yet.
    pub(super) fn content_items(&self, frame: &Frame) -> Vec<Item> {
        let Some(rel) = self.frame_folder(frame) else {
            return Vec::new();
        };
        let query = Query::new(&frame.query);
        let mut norm = String::new();
        let mut items: Vec<Item> = self
            .folders
            .files
            .get(rel)
            .map(|f| {
                f.list
                    .iter()
                    .enumerate()
                    .filter(|(_, (name, _))| lists::matches(&query, name, &mut norm))
                    .map(|(i, (name, size))| {
                        Item::new(Kind::Plain, name, Action::LocalFile(i)).value(human_size(*size))
                    })
                    .collect()
            })
            .unwrap_or_default();
        items.extend(self.files_section(rel, frame));
        items
    }

    fn files_section(&self, rel: &str, frame: &Frame) -> Vec<Item> {
        let f = &self.folders;
        let header = Item::header(tr!("Available to download"));
        let mut items = Vec::new();
        if f.indexes.contains_key(rel) {
            items.push(header.value(frame.remote.len().to_string()));
            if let Some(err) = f.errors.get(rel) {
                items.push(Item::info(
                    tr!("Some download sources could not be read: {err}", err),
                    "",
                ));
            }
            if frame.remote.is_empty() {
                items.push(Item::info(
                    if frame.query.is_empty() {
                        tr!("Every file of the list is in the folder")
                    } else {
                        tr!("No file to download matches")
                    },
                    "",
                ));
            }
            return items;
        }
        items.push(header);
        let sources = self.folder_sources(rel);
        let text = if let Some(err) = (!sources.has_sources())
            .then(|| sources.errors.first())
            .flatten()
        {
            tr!("Could not read the download sources: {err}", err)
        } else if f.loading.contains(rel) {
            tr!("Loading the list…").to_owned()
        } else if !self.online() {
            tr!("Turn on Wi-Fi to see the files to download").to_owned()
        } else if let Some(err) = f.errors.get(rel) {
            tr!("Could not load the list: {err}", err)
        } else {
            tr!("No list yet").to_owned()
        };
        items.push(Item::info(text, ""));
        items
    }

    /// The job downloading the file `name` into the folder `rel`.
    fn folder_job(&self, rel: &str, name: &str) -> Option<&JobView> {
        self.finder
            .queue
            .iter()
            .find(|j| j.job.folder == rel && j.job.name == name && j.job.patch.is_none())
    }

    /// The folder of `frame`, and the index and entry of its file row `n`.
    fn file_entry<'a>(
        &'a self,
        frame: &'a Frame,
        n: usize,
    ) -> Option<(&'a str, u32, &'a IndexEntry)> {
        let rel = self.frame_folder(frame)?;
        let &i = frame.remote.files.item(n).first()?;
        let e = self.folders.indexes.get(rel)?.entries.get(i as usize)?;
        Some((rel, i, e))
    }

    /// The name of file row `n`, for jumping by letter.
    pub(super) fn file_label<'a>(&'a self, frame: &'a Frame, n: usize) -> &'a str {
        self.file_entry(frame, n).map_or("", |(_, _, e)| &e.name)
    }

    /// File row `n` of a content folder's page.
    pub(super) fn file_item(&self, frame: &Frame, n: usize) -> Item {
        let Some((rel, _, e)) = self.file_entry(frame, n) else {
            return Item::new(Kind::Plain, "", Action::Remote(n));
        };
        // A listing without sizes, such as Python's http.server, gives 0:
        // the row then shows no size.
        let mut value = if e.size == 0 {
            String::new()
        } else {
            human_size(e.size)
        };
        let sources = self.folder_sources(rel);
        if let Some(label) = e.source_label(&sources.sources) {
            value = if value.is_empty() {
                label.to_owned()
            } else {
                tr!("{label} · {value}", label, value)
            };
        }
        let item = Item::new(Kind::Plain, &*e.name, Action::Remote(n))
            .value(value)
            .dim(true);
        match self.folder_job(rel, &e.name) {
            Some(j) => {
                let (badge, kind, share) = lists::job_badge(&j.state, j.job.size);
                item.badge(badge, kind).progress(share)
            }
            None => item,
        }
    }

    /// A on a file to download: its download dialog.
    pub(super) fn activate_file(&mut self, n: usize) {
        let Some(frame) = self.stack.last() else {
            return;
        };
        let Some((rel, i, _)) = self.file_entry(frame, n) else {
            return;
        };
        let rel = rel.to_owned();
        self.confirm_file_download(&rel, i);
    }

    /// The download dialog of entry `entry` of the folder `rel`.
    pub(super) fn confirm_file_download(&mut self, rel: &str, entry: u32) {
        let Some(e) = self
            .folders
            .indexes
            .get(rel)
            .and_then(|i| i.entries.get(entry as usize))
        else {
            return;
        };
        let sources = self.folder_sources(rel);
        // None when the folder has lost the entry's source since the list
        // was read.
        let Some(mut job) = worker::job_for(rel, &sources, e) else {
            return;
        };
        // With the folder on one card only, the file goes there without a
        // question.
        if let [card] = self.folder_cards(rel).as_slice() {
            job.card = Some(card.clone());
        }
        let text = if e.size == 0 {
            tr!("Saved to {dir}/", dir = rel)
        } else {
            tr!(
                "{size} · saved to {dir}/",
                size = human_size(e.size),
                dir = rel
            )
        };
        let title = e.name.to_string();
        self.dialog = Some(Dialog {
            title,
            text,
            options: opts(vec![
                (tr!("Download"), Some(Confirm::Download(vec![job]))),
                (tr!("Cancel"), None),
            ]),
            selected: 0,
        });
    }

    /// SELECT on a file to download.
    pub(super) fn file_menu(&mut self, n: usize) {
        let Some(frame) = self.stack.last() else {
            return;
        };
        let Some((rel, i, e)) = self.file_entry(frame, n) else {
            return;
        };
        let rel = rel.to_owned();
        let title = e.name.to_string();
        let job = self.folder_job(&rel, &e.name).map(|j| j.job.id);
        let mut options = opts(vec![(
            tr!("Download"),
            Some(Confirm::AskFile(rel.clone(), i)),
        )]);
        if let Some(id) = job {
            options.extend(opts(vec![
                (tr!("Move to end of queue"), Some(Confirm::MoveToEnd(id))),
                (tr!("Cancel download"), Some(Confirm::CancelJob(id))),
            ]));
        }
        options.extend(opts(vec![(
            tr!("Refresh download list"),
            Some(Confirm::RefreshFolder(rel)),
        )]));
        self.dialog = Some(Dialog {
            title,
            text: String::new(),
            options,
            selected: 0,
        });
    }

    /// A or SELECT on a file in the folder.
    pub(super) fn local_file_menu(&mut self, i: usize) {
        let Some(rel) = self.current_folder() else {
            return;
        };
        let Some((name, size)) = self
            .folders
            .files
            .get(&rel)
            .and_then(|f| f.list.get(i))
            .cloned()
        else {
            return;
        };
        self.dialog = Some(Dialog {
            title: name,
            text: human_size(size),
            options: opts(vec![
                (
                    tr!("Refresh download list"),
                    Some(Confirm::RefreshFolder(rel)),
                ),
                (tr!("Back"), None),
            ]),
            selected: 0,
        });
    }

    /// SELECT on a content folder in Downloads.
    pub(super) fn folder_menu(&mut self, rel: String) {
        self.dialog = Some(Dialog {
            title: rel.clone(),
            text: String::new(),
            options: opts(vec![
                (tr!("Open"), Some(Confirm::Open(Page::Content(rel.clone())))),
                (
                    tr!("Refresh download list"),
                    Some(Confirm::RefreshFolder(rel)),
                ),
                (tr!("Cancel"), None),
            ]),
            selected: 0,
        });
    }

    /// "Refresh download list" of a content folder: reads its sources files
    /// and its sources again.
    pub(super) fn refresh_folder(&mut self, rel: &str) {
        self.toast(tr!("Downloading the list of {system}…", system = rel));
        self.folders.refreshing.insert(rel.to_owned());
        self.folders.loading.remove(rel);
        sources::reload(rel);
        self.load_folder(rel, IndexMode::Refresh);
    }

    /// The list of a content folder has arrived.
    pub(super) fn on_folder_index(
        &mut self,
        folder: String,
        result: Result<Option<Arc<Index>>, String>,
    ) {
        self.folders.loading.remove(&folder);
        let refreshed = self.folders.refreshing.remove(&folder);
        let open = self
            .stack
            .iter()
            .any(|f| self.frame_folder(f) == Some(folder.as_str()));
        match result {
            Ok(Some(index)) => {
                // Sources that failed while the others gave rows.
                if index.errors.is_empty() {
                    self.folders.errors.remove(&folder);
                } else {
                    self.folders
                        .errors
                        .insert(folder.clone(), index.errors.join("; "));
                }
                if refreshed {
                    self.toast(tr!("List of {system} updated", system = folder));
                }
                if open {
                    self.folders.indexes.insert(folder, index);
                    self.refilter();
                }
            }
            Ok(None) => {}
            Err(err) => {
                if refreshed || self.current_folder().as_deref() == Some(folder.as_str()) {
                    self.toast(tr!("Could not load the list of {system}", system = folder));
                }
                tracing::warn!("list of {folder}: {err}");
                self.folders.errors.insert(folder, err);
            }
        }
    }

    /// A file is installed in a content folder: its page reads the folder
    /// again, so the file moves from the bottom section to the top one.
    pub(super) fn on_file_installed(&mut self, folder: &str, name: &str) {
        if self.folders.files.contains_key(folder) {
            let files = Files::scan(&self.folder_dirs(folder));
            self.folders.files.insert(folder.to_owned(), files);
            self.refilter();
        }
        self.toast(tr!("Installed {game}", game = name));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-folders-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn files_are_present_by_their_exact_name() {
        let d = temp("presence");
        let (a, b) = (d.join("a/BIOS"), d.join("b/BIOS"));
        fs::create_dir_all(a.join("sub")).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("scph1001.bin"), b"12345").unwrap();
        fs::write(a.join(".kiln.toml"), b"").unwrap();
        fs::write(a.join(".kiln-7.part"), b"").unwrap();
        fs::write(a.join("sub/disk.chd"), b"").unwrap();
        fs::write(b.join("gba_bios.bin"), b"").unwrap();
        fs::write(b.join("scph1001.bin"), b"").unwrap();
        let files = Files::scan(&[a, b, d.join("c/BIOS")]);
        let names: Vec<&str> = files.list.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["gba_bios.bin", "scph1001.bin"],
            "both cards, once per name, without hidden files and folders"
        );
        assert_eq!(files.list[1].1, 5, "the size on the first card");
        assert!(files.contains("scph1001.bin"));
        assert!(!files.contains("scph1001.zip"), "not by stem");
        assert!(!files.contains("SCPH1001.BIN"));
        assert!(files.contains("sub/disk.chd"));
        assert!(!files.contains("sub/other.chd"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn every_file_to_download_shows_one_row() {
        let sources =
            Folder::from_toml("format = 1\n[[source]]\nurl = \"torrent://x/bios.torrent\"").sources;
        let index = Index::from_lines(
            &sources,
            "0\t0\t10\t[BIOS] PS1 (USA).bin\n\
             0\t1\t20\tgba_bios.bin\n\
             0\t2\t30\tscph1001.bin\n\
             0\t3\t40\tscph1001.zip\n",
        );
        let present = |name: &str| name == "scph1001.bin";
        let mut norm = String::new();
        let all = available(&index, &Query::new(""), present, &mut norm);
        assert!((0..all.len()).all(|i| all.item(i).len() == 1));
        let mut names: Vec<&str> = (0..all.len())
            .map(|i| &*index.entries[all.item(i)[0] as usize].name)
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["[BIOS] PS1 (USA).bin", "gba_bios.bin", "scph1001.zip"],
            "no category is hidden and no file grouped with another"
        );
        let found = available(&index, &Query::new("gba"), present, &mut norm);
        assert_eq!(found.len(), 1);
    }
}
