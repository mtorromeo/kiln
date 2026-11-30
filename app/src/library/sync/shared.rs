//! Games whose Saves are one file on this console.
//!
//! RetroArch names a game's files after the game's file name alone. Where
//! a folder of Saves serves more than one system, as the stock Miyoo
//! firmware's single folder does for every core, two games of different
//! systems with the same name read and write the same Save: RetroArch
//! itself mixes them up. That file belongs to neither game, so Kiln
//! synchronises the files of neither (see [`super::layout::game_files`]).
//!
//! Two games share a file only when their names match, so Kiln keeps the
//! games of the console by name in [`Stems`], and places the files of a
//! game's namesakes only. The list is read again when a ROM folder, or a
//! folder in one, changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::library::emulators;
use crate::library::games::{self, Emulator, Rom, Root};
use crate::paths::Paths;

/// The games of the console by the name RetroArch gives their files.
#[derive(Debug, Default)]
pub struct Stems {
    games: HashMap<String, Vec<Rom>>,
    /// The folders the games were found in, with their times when read:
    /// a game added or removed changes its folder's time.
    folders: Vec<(PathBuf, Option<SystemTime>)>,
}

impl Stems {
    /// The games of `emulators`.
    pub fn of(emulators: &[Emulator]) -> Stems {
        let mut stems = Stems::default();
        let mut folders: Vec<PathBuf> = Vec::new();
        for emu in emulators {
            folders.extend(emu.roots.iter().map(|r| r.rompath.clone()));
            for rom in games::all(emu) {
                if let Some(dir) = rom.rompath.parent() {
                    folders.extend(watched(&emu.roots, dir));
                }
                stems.games.entry(stem(&rom.rompath)).or_default().push(rom);
            }
        }
        folders.sort_unstable();
        folders.dedup();
        stems.folders = folders
            .into_iter()
            .map(|dir| {
                let time = mtime(&dir);
                (dir, time)
            })
            .collect();
        stems
    }

    /// Whether no folder changed since the games were read.
    fn current(&self) -> bool {
        self.folders.iter().all(|(dir, time)| mtime(dir) == *time)
    }

    /// The other games named as `rom`.
    pub fn namesakes<'a>(&'a self, rom: &'a Rom) -> impl Iterator<Item = &'a Rom> {
        let same = |other: &Rom| same_path(&other.rompath, &rom.rompath);
        self.games
            .get(&stem(&rom.rompath))
            .into_iter()
            .flatten()
            .filter(move |other| !same(other))
    }
}

/// The other games of the console named as `rom`. The games are read
/// once and kept while no ROM folder changes.
pub fn namesakes(paths: &Paths, rom: &Rom) -> Vec<Rom> {
    type Kept = (Vec<PathBuf>, Stems);
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    // A card put in or taken out changes the folders.
    #[cfg(feature = "miyoo")]
    let cards = vec![paths.sdcard.clone()];
    #[cfg(feature = "rg35xxsp")]
    let cards = paths.cards();
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fresh = kept
        .as_ref()
        .is_some_and(|(c, stems)| *c == cards && stems.current());
    if !fresh {
        let started = std::time::Instant::now();
        let folders = emulators::folders(paths, &crate::os::emulator_defs(paths));
        let emus: Vec<Emulator> = folders.into_iter().map(|(emu, _)| emu).collect();
        let stems = Stems::of(&emus);
        tracing::info!(
            "games by name: {} names in {} folders, in {:?}",
            stems.games.len(),
            stems.folders.len(),
            started.elapsed()
        );
        *kept = Some((cards, stems));
    }
    kept.as_ref()
        .map(|(_, stems)| stems.namesakes(rom).cloned().collect())
        .unwrap_or_default()
}

/// The folders whose time shows a game added in `dir`: `dir` and its
/// parents up to the ROM folders `roots`. [`games::all`] lists the folders
/// inside a folder too, so a game in a new folder changes the time of its
/// parent, which is watched as well.
fn watched(roots: &[Root], dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .take_while(|folder| roots.iter().any(|r| folder.starts_with(&r.rompath)))
        .map(Path::to_path_buf)
        .collect()
}

/// The name RetroArch gives the files of the game at `rompath`.
fn stem(rompath: &Path) -> String {
    games::stem(&rompath.file_name().unwrap_or_default().to_string_lossy()).to_owned()
}

fn mtime(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|m| m.modified()).ok()
}

/// Whether two paths name the same file, MainUI's `Emu/<id>/../../Roms`
/// form or not.
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_the_folders_up_to_the_rom_folder() {
        let root = |path: &str| Root {
            rompath: PathBuf::from(path),
            imgpath: PathBuf::new(),
        };
        let roots = [root("Emu/GB/../../Roms/GB")];
        let watched = watched(&roots, Path::new("Emu/GB/../../Roms/GB/Hacks/Deep"));
        assert_eq!(
            watched,
            [
                PathBuf::from("Emu/GB/../../Roms/GB/Hacks/Deep"),
                PathBuf::from("Emu/GB/../../Roms/GB/Hacks"),
                PathBuf::from("Emu/GB/../../Roms/GB"),
            ]
        );
    }
}
