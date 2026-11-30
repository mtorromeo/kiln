//! The folders of the Sync storage that a Bulk sync reads, each listed
//! once, so that a game with no file on either side costs no request.

use std::collections::{BTreeSet, HashMap};

use super::layout::GameFiles;
use crate::finder::transport::share::Share;

/// The names in each folder of the storage listed so far.
pub struct Listings<'a> {
    share: &'a dyn Share,
    /// The names of the files and folders right inside each folder, by
    /// its path ending with `/`: empty for a folder that is not there,
    /// `None` for one that could not be listed.
    folders: HashMap<String, Option<BTreeSet<String>>>,
}

impl<'a> Listings<'a> {
    pub fn new(share: &'a dyn Share) -> Self {
        Listings {
            share,
            folders: HashMap::new(),
        }
    }

    /// Whether `files` has a Save or a Savestate on this console or on the
    /// storage. A folder that cannot be read counts as having one.
    pub async fn any_file(&mut self, files: &GameFiles) -> bool {
        let saves: Vec<String> = files
            .files
            .iter()
            .map(|placed| files.saves.file_name(placed.kind))
            .collect();
        if files
            .files
            .iter()
            .any(|placed| files.saves.path(placed.kind).exists())
        {
            return true;
        }
        if !files.states.names().is_ok_and(|names| names.is_empty()) {
            return true;
        }
        self.load(&files.saves_folder.dir).await;
        self.load(&files.states_folder.dir).await;
        self.any(&files.saves_folder.dir, |n| saves.iter().any(|s| s == n)) != Some(false)
            || self.any(&files.states_folder.dir, |n| files.states.owns(n)) != Some(false)
    }

    /// Whether a name in `dir` is `wanted`, `None` when it is not known.
    fn any(&self, dir: &str, wanted: impl Fn(&str) -> bool) -> Option<bool> {
        let names = self.folders.get(dir)?.as_ref()?;
        Some(names.iter().any(|n| wanted(n)))
    }

    /// Lists `dir` and the folders above it that are not listed yet. A
    /// folder that its parent's listing lacks is not there, and costs no
    /// request.
    async fn load(&mut self, dir: &str) {
        let mut parent: Option<&str> = None;
        for folder in std::iter::once("").chain(dir.match_indices('/').map(|(i, _)| &dir[..=i])) {
            if !self.folders.contains_key(folder) {
                let absent = parent
                    .and_then(|p| self.folders.get(p))
                    .and_then(Option::as_ref)
                    .is_some_and(|names| !names.contains(last(folder)));
                let names = if absent {
                    Some(BTreeSet::new())
                } else {
                    self.share.list(folder).await.ok().map(|files| {
                        files
                            .into_iter()
                            .map(|f| last(&f.path).to_owned())
                            .collect()
                    })
                };
                self.folders.insert(folder.to_owned(), names);
            }
            parent = Some(folder);
        }
    }
}

/// The last part of `path`, without a trailing `/`.
fn last(path: &str) -> &str {
    let path = path.strip_suffix('/').unwrap_or(path);
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::transport::test::memory::Memory;

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn a_folder_missing_from_its_parent_is_empty() {
        let share = Memory::default();
        share.add("Saves/gba/Game.srm", b"x");
        let mut listings = Listings::new(&share);
        run(async {
            listings.load("Saves/gba/").await;
            listings.load("Saves/gb/Gambatte/").await;
        });
        assert_eq!(listings.any("Saves/gba/", |n| n == "Game.srm"), Some(true));
        assert_eq!(
            listings.any("Saves/gba/", |n| n == "Other.srm"),
            Some(false)
        );
        assert_eq!(listings.any("Saves/gb/Gambatte/", |_| true), Some(false));
        assert_eq!(listings.any("Savestates/gba/", |_| true), None);
        assert_eq!(last("Saves/gb/"), "gb");
        assert_eq!(last("Saves/gb/Game.srm"), "Game.srm");
    }
}
