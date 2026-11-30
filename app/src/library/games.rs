//! Installed emulators, their ROM folders, and starting a game the way
//! the console's own menu does.
//!
//! On Onion the emulators are the `Emu/<id>/config.json` packages (see
//! [`emulators`]). On the RG35XXSP they come from a table compiled into
//! Kiln (`crate::os::rg35xxsp::systems`), and a system's ROM folder can be
//! on either SD card: an [`Emulator`] has one [`Root`] per folder.
//!
//! In MainUI's place, Kiln hands the command to the boot loop the way
//! MainUI does, through `/tmp/cmd_to_run.sh` (see [`hand_over`]). As an app
//! on Onion, Kiln runs from runtime.sh's `cmd_to_run.sh`, so it does what
//! the GameSwitcher does instead: it writes `.tmp_update/cmd_to_run.sh`,
//! touches `/tmp/quick_switch` and exits. runtime.sh keeps the command and
//! runs it. As an app on the stock Miyoo firmware, Kiln writes
//! `/tmp/kiln_next.sh`, which its `launch.sh` runs once Kiln exits.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::paths::Paths;

/// Files hidden from folders with `hidebios`: MainUI's list, then the BIOS
/// sets that Kiln's MAME downloads add.
const BIOS_FILES: &[&str] = &[
    "neogeo.zip",
    "gngeo_data.zip",
    "COPYING",
    "LICENSE",
    // NAOMI and Atomiswave: Flycast reads them next to the games.
    "naomi.zip",
    "naomi2.zip",
    "naomigd.zip",
    "awbios.zip",
    "hod2bios.zip",
    "f355bios.zip",
    "f355dlx.zip",
    "airlbios.zip",
];

/// A ROM folder on the Games page and the emulator that starts its games
/// ([`crate::library::emulators::folders`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emulator {
    /// The folder's name under `Roms/`.
    pub id: String,
    pub label: String,
    /// The [`crate::library::emulators::EmulatorDef::id`] of its emulator, empty
    /// when no emulator runs its systems.
    pub emulator: String,
    /// `Emu/<id>/<launch>` on Onion. On the RG35XXSP the same form names
    /// the system and no file exists: [`crate::os::command`] builds the
    /// command from Kiln's table. Recent and favourite entries keep it, so
    /// [`emu_id`] works on both.
    pub launch: PathBuf,
    /// The system's ROM folders, one per SD card that has it.
    pub roots: Vec<Root>,
    /// Lowercase extensions from `extlist`.
    pub extlist: Vec<String>,
    /// File names are arcade shortnames, shown with their full name.
    pub shortname: bool,
    /// Hide BIOS files.
    pub hidebios: bool,
}

/// One ROM folder of an emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// `Emu/<id>/<rompath>` on Onion, not canonicalized: MainUI's commands
    /// keep the `Emu/GB/../../Roms/GB` form, and runtime.sh looks for
    /// `/../../Roms/`. An absolute `/mnt/<card>/Roms/<dir>` on the RG35XXSP.
    pub rompath: PathBuf,
    pub imgpath: PathBuf,
}

impl Emulator {
    pub fn is_game(&self, name: &str) -> bool {
        name.rsplit_once('.')
            .is_some_and(|(_, ext)| self.extlist.iter().any(|e| ext.eq_ignore_ascii_case(e)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Folder(String),
    Game {
        file: String,
        /// The file name without its extension, or the full arcade name.
        title: String,
        /// The index in [`Emulator::roots`] of the folder with the file.
        root: usize,
    },
}

impl Entry {
    /// The name shown in the list.
    pub fn title(&self) -> &str {
        match self {
            Entry::Folder(name) => name,
            Entry::Game { title, .. } => title,
        }
    }
}

pub fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// The stem of the file that starts an EasyRPG game, in the game's own
/// folder (`<Game>/RPG_RT.ldb`). The folder is the game.
const FOLDER_GAME: &str = "RPG_RT";

/// The game file in `dir` when the folder is a game: `RPG_RT` with the
/// first extension of `extlist` that is there.
fn folder_game(emu: &Emulator, dir: &Path) -> Option<String> {
    emu.extlist
        .iter()
        .map(|ext| format!("{FOLDER_GAME}.{ext}"))
        .find(|name| dir.join(name).is_file())
}

/// The folder that is the game when `rom` is the `RPG_RT` file of an
/// EasyRPG game. An `RPG_RT` file right in `Roms/<X>/` has none: that
/// folder is the system's.
pub fn game_folder(rom: &Path) -> Option<&Path> {
    let name = rom.file_name()?.to_string_lossy();
    if !stem(&name).eq_ignore_ascii_case(FOLDER_GAME) {
        return None;
    }
    if rom_folder_of(rom).is_some_and(|(_, rest)| rest.components().count() < 2) {
        return None;
    }
    rom.parent().filter(|d| d.file_name().is_some())
}

/// The folder under `Roms/` of `path` and what follows it:
/// `Emu/PORTS/../../Roms/PORTS/Shortcuts` gives `PORTS` and `Shortcuts`.
pub fn rom_folder_of(path: &Path) -> Option<(String, PathBuf)> {
    let parts: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let i = parts.iter().rposition(|p| p == "Roms")?;
    let name = parts.get(i + 1)?.clone();
    let rest: PathBuf = parts[i + 2..].iter().collect();
    Some((name, rest))
}

/// The name of the game at `rom`, which image files, game facts and saves
/// are named after: the file's stem, or the folder's name for a folder
/// that is the game.
pub fn game_stem(rom: &Path) -> String {
    match game_folder(rom).and_then(Path::file_name) {
        Some(dir) => dir.to_string_lossy().into_owned(),
        None => stem(&rom.file_name().unwrap_or_default().to_string_lossy()).to_owned(),
    }
}

/// The folders and games in `folder` (relative to the ROM folder): folders
/// first, each group in name order. Hidden entries (`.game_config`, the
/// `.<Base>/` disc folders of multi-disc games), `Imgs`, the `.bin` tracks
/// of a `.cue` beside them and files outside `extlist` are left out, and
/// with `hidebios` the BIOS files too. The stock firmware's PS `extlist`
/// has `bin`, so without that a game with its `.cue` shows once per file.
///
/// For a `shortname` emulator, games are named from `arcade_names` like
/// MainUI does (`libgamename.so` reads the same file), then from Kiln's
/// FBNeo list for the shortnames missing from it. Shortnames missing from
/// both keep the file name.
///
/// With more than one ROM folder, the folders of the same name are shown
/// once, and each game keeps the folder it is in.
///
/// A folder with an `RPG_RT` file that `extlist` takes is an EasyRPG game,
/// shown as a game named after the folder: its `file` is
/// `<folder>/RPG_RT.<ext>`.
pub fn list(emu: &Emulator, folder: &Path, arcade_names: Option<&Path>) -> Vec<Entry> {
    let mut folders: Vec<Entry> = Vec::new();
    let mut files = Vec::new();
    for (root, r) in emu.roots.iter().enumerate() {
        let dir: Vec<_> = fs::read_dir(r.rompath.join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        let cues = crate::finder::install::library::cue_stems(dir.iter().map(|e| e.file_name()));
        for e in dir {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || name == "Imgs"
                || crate::finder::install::library::is_cue_track(&name, &cues)
            {
                continue;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if let Some(file) = folder_game(emu, &e.path()) {
                    files.push((format!("{name}/{file}"), root));
                    continue;
                }
                let entry = Entry::Folder(name);
                if !folders.contains(&entry) {
                    folders.push(entry);
                }
            } else if emu.is_game(&name) && !(emu.hidebios && BIOS_FILES.contains(&name.as_str())) {
                files.push((name, root));
            }
        }
    }
    let titles = match arcade_names {
        Some(path) if emu.shortname => {
            let wanted: HashSet<&str> = files.iter().map(|(f, _)| stem(f)).collect();
            crate::finder::arcade_names::titles(path, &wanted)
        }
        _ => HashMap::new(),
    };
    // A folder named like a game beside it is that game's data, such as
    // the CHD folder of a MAME set, not a folder of games.
    folders.retain(|f| match f {
        Entry::Folder(name) => !files
            .iter()
            .any(|(file, _)| game_stem(Path::new(file)) == *name),
        _ => true,
    });
    let mut entries = folders;
    entries.extend(files.into_iter().filter_map(|(file, root)| {
        let name = game_stem(Path::new(&file));
        let title = titles.get(&name).cloned().unwrap_or(name);
        (!(emu.hidebios && title.starts_with("[BIOS]"))).then_some(Entry::Game {
            file,
            title,
            root,
        })
    }));
    entries.sort_by_cached_key(|e| (matches!(e, Entry::Game { .. }), e.title().to_lowercase()));
    entries
}

/// Every game of `emu`, in its ROM folders and the folders below them, as
/// [`list`] names them without the arcade names.
pub fn all(emu: &Emulator) -> Vec<Rom> {
    let mut roms = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        for entry in list(emu, &folder, None) {
            match entry {
                Entry::Folder(name) => folders.push(folder.join(name)),
                Entry::Game { file, title, root } => {
                    roms.push(Rom::new(emu, root, &folder, &file, &title));
                }
            }
        }
    }
    roms
}

/// A game as MainUI's recent and favourite lists store it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rom {
    pub label: String,
    /// The emulator's launch script.
    pub launch: PathBuf,
    /// In MainUI's `Emu/<id>/../../Roms/<dir>/<file>` form.
    pub rompath: PathBuf,
    pub imgpath: PathBuf,
    /// The script that runtime.sh runs in place of `launch`, written in
    /// the lists as `<script>:<rom>` in `rompath`: Kiln's script for the
    /// core of the game's folder (`os::miyoo::cores`).
    pub script: Option<PathBuf>,
}

impl Rom {
    /// The game `file` in `folder` of `emu`'s ROM folder number `root`,
    /// shown as `title`.
    pub fn new(emu: &Emulator, root: usize, folder: &Path, file: &str, title: &str) -> Self {
        let (rompath, imgpath) = emu
            .roots
            .get(root)
            .map(|r| (r.rompath.as_path(), r.imgpath.as_path()))
            .unwrap_or((Path::new(""), Path::new("")));
        Self {
            label: title.to_owned(),
            launch: emu.launch.clone(),
            rompath: rompath.join(folder).join(file),
            imgpath: imgpath.join(format!("{}.png", game_stem(Path::new(file)))),
            script: None,
        }
    }

    /// `rompath` as MainUI's lists and runtime.sh take it: after the
    /// [`Rom::script`] and a colon when there is one.
    pub fn list_rompath(&self) -> String {
        match &self.script {
            Some(s) => format!("{}:{}", s.display(), self.rompath.display()),
            None => self.rompath.display().to_string(),
        }
    }

    /// The command that starts the game (see [`crate::os::command`]).
    pub fn command(&self) -> String {
        crate::os::command(self)
    }
}

/// The emulator id (`Emu/<id>`) of a game from MainUI's lists: the folder
/// of its launch script. `None` for a game an app or RetroArch starts.
/// The RG35XXSP's entries use the same form (see [`Emulator::launch`]).
pub fn emu_id(rom: &Rom) -> Option<String> {
    let mut parts = rom.launch.components().rev();
    parts.next()?;
    let id = parts.next()?.as_os_str().to_string_lossy().into_owned();
    (parts.next()?.as_os_str() == "Emu").then_some(id)
}

/// The ROM folder of a game from MainUI's lists: the folder under `Roms/`
/// in its `rompath`, when it has a system.
pub fn folder_of(rom: &Rom) -> Option<&'static crate::systems::folders::RomFolder> {
    let (name, _) = rom_folder_of(&rom.rompath)?;
    crate::systems::folders::RomFolder::by_id(&name)
}

/// The recent list in use: runtime.sh moves `recentlist.json` to
/// `recentlist-hidden.json` while Tweaks hides the recents, and back.
pub fn recent_file(paths: &Paths) -> &Path {
    if paths.show_recents_flag.exists() {
        &paths.recent
    } else {
        &paths.recent_hidden
    }
}

/// Gives the console the command to run once Kiln exits: runtime.sh on
/// Onion, `dmenu_ln` on the RG35XXSP.
pub fn hand_over(paths: &Paths, command: &str) -> io::Result<()> {
    let line = format!("{command}\n");
    if paths.main_interface() {
        // runtime.sh moves the file to cmd_to_run.sh after MainUI exits.
        // dmenu_ln runs /tmp/.next with sh after the frontend exits.
        return write_replace(&paths.next_cmd, line.as_bytes());
    }
    // The shell that runs cmd_to_run.sh (and started Kiln) keeps reading the
    // file after Kiln exits. A new file keeps that shell on the old one.
    write_replace(&paths.cmd_to_run, line.as_bytes())?;
    if let Some(flag) = &paths.quick_switch {
        fs::File::create(flag)?;
    }
    Ok(())
}

/// Hands the game to runtime.sh. Kiln must exit right after.
pub fn launch(paths: &Paths, rom: &Rom) -> io::Result<()> {
    let rom = &Rom {
        script: crate::os::game_script(paths, rom),
        ..rom.clone()
    };
    crate::os::prepare_game(rom);
    hand_over(paths, &rom.command())?;
    let recent = recent_file(paths);
    let entry = json!({
        "label": rom.label,
        "rompath": rom.list_rompath(),
        "imgpath": rom.imgpath.to_string_lossy(),
        "launch": rom.launch.to_string_lossy(),
        "type": 5,
    });
    // An entry of the same game may have a script before it, or none.
    let game = rom.rompath.to_string_lossy();
    let same = |o: &Map<String, Value>| {
        o.get("rompath")
            .and_then(Value::as_str)
            .is_some_and(|r| r.split_once(':').map_or(r, |(_, r)| r) == game)
    };
    if let Err(e) = add_recent(recent, &entry, same) {
        tracing::warn!("{}: {e}", recent.display());
    }
    Ok(())
}

/// Puts `entry` at the top of the recent list (one JSON object per line),
/// dropping the older lines that `same` matches.
pub fn add_recent(
    file: &Path,
    entry: &Value,
    same: impl Fn(&Map<String, Value>) -> bool,
) -> io::Result<()> {
    // MainUI writes uninitialised bytes in the `rompath` of app entries, so
    // the file is not always UTF-8. Lines are kept byte for byte.
    let old = match fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let mut out = format!("{entry}\n").into_bytes();
    for line in old.split(|&b| b == b'\n') {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let same = serde_json::from_slice::<Map<String, Value>>(line).is_ok_and(|o| same(&o));
        if !same {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    write_replace(file, &out)
}

pub fn write_replace(file: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".new");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, file)
}

// These tests list Onion's `Emu/*/config.json`.
#[cfg(all(test, feature = "miyoo"))]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kiln-test-games-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, b"").expect("file");
    }

    fn emu_config(root: &Path, id: &str, label: &str, rom: &str, ext: &str) {
        let dir = root.join("Emu").join(id);
        touch(&dir.join("launch.sh"));
        let config = format!(
            "{{\"label\":\"{label}\",\"launch\":\"launch.sh\",\"rompath\":\"../../Roms/{rom}\",\
             \"imgpath\":\"../../Roms/{rom}/Imgs\",\"extlist\":\"{ext}\"}}"
        );
        fs::write(dir.join("config.json"), config).expect("config");
    }

    fn paths(root: &Path) -> Paths {
        let mut p = crate::os::miyoo::onion::paths();
        p.cmd_to_run = root.join("cmd_to_run.sh");
        p.quick_switch = Some(root.join("quick_switch"));
        p.next_cmd = root.join("tmp_cmd_to_run.sh");
        p.home = false;
        p.recent = root.join("recentlist.json");
        p.recent_hidden = root.join("recentlist-hidden.json");
        p.show_recents_flag = root.join(".showRecents");
        p
    }

    #[test]
    fn lists_emulators_with_games() {
        let t = TempDir::new("emus");
        let root = &t.0;
        emu_config(root, "GB", " GB ", "GB", "gb|zip");
        emu_config(root, "SFC", "SNES", "SFC", "sfc");
        emu_config(root, "MD", "Genesis", "MD", "md");
        emu_config(root, "SEARCH", "Search", "GB", "gb");
        emu_config(root, "NEWEMU", " New ", "NEWEMU", "bin");
        touch(&root.join("Roms/NEWEMU/x.bin"));
        fs::create_dir_all(root.join("Emu/BROKEN")).expect("dir");
        fs::write(root.join("Emu/BROKEN/config.json"), "{").expect("broken");
        touch(&root.join("Roms/GB/Tetris.gb"));
        touch(&root.join("Roms/GB/notes.txt"));
        touch(&root.join("Roms/SFC/Mario.sfc"));
        touch(&root.join("Roms/SFC/Zelda.SFC"));
        // MD has only images: listed with no games.
        touch(&root.join("Roms/MD/Imgs/Sonic.png"));

        let emus = crate::os::miyoo::folders(&root.join("Emu"));
        let names: Vec<_> = emus.iter().map(|(e, n)| (e.label.as_str(), *n)).collect();
        assert_eq!(
            names,
            [
                ("New", 1),
                ("Nintendo - Game Boy", 1),
                ("Nintendo - SNES / Super Famicom", 2),
                ("Sega - Mega Drive / Genesis", 0)
            ]
        );
        assert_eq!(
            emus[1].0.roots[0].rompath,
            root.join("Emu/GB/../../Roms/GB")
        );
        assert_eq!(emus[1].0.extlist, ["gb", "zip"]);
    }

    #[test]
    fn a_folder_named_like_a_game_is_its_data() {
        let t = TempDir::new("chd-folder");
        let root = &t.0;
        emu_config(root, "NAOMI", "NAOMI", "NAOMI", "zip");
        let roms = root.join("Roms/NAOMI");
        for f in ["azumanga.zip", "azumanga/gdl-0018.chd", "Other/mvsc2.zip"] {
            touch(&roms.join(f));
        }
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let titles: Vec<_> = list(&emu, Path::new(""), None)
            .iter()
            .map(|e| match e {
                Entry::Folder(n) => format!("[{n}]"),
                Entry::Game { .. } => e.title().to_owned(),
            })
            .collect();
        assert_eq!(titles, ["[Other]", "azumanga"]);
        let mut all: Vec<_> = all(&emu)
            .into_iter()
            .map(|rom| {
                rom.rompath
                    .strip_prefix(&emu.roots[0].rompath)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        all.sort();
        assert_eq!(
            all,
            [Path::new("Other/mvsc2.zip"), Path::new("azumanga.zip")]
        );
    }

    #[test]
    fn an_easyrpg_folder_is_a_game() {
        let t = TempDir::new("easyrpg");
        let root = &t.0;
        emu_config(root, "EASYRPG", "EasyRPG", "EASYRPG", "ldb|zip");
        let roms = root.join("Roms/EASYRPG");
        for f in [
            "FF72DR/RPG_RT.exe",
            "FF72DR/RPG_RT.ini",
            "FF72DR/RPG_RT.ldb",
            "FF72DR/Music/a.mid",
            "Other/Inner/RPG_RT.ldb",
            "Packed.zip",
        ] {
            touch(&roms.join(f));
        }
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let entries = list(&emu, Path::new(""), None);
        assert_eq!(
            entries,
            [
                Entry::Folder("Other".into()),
                Entry::Game {
                    file: "FF72DR/RPG_RT.ldb".into(),
                    title: "FF72DR".into(),
                    root: 0,
                },
                Entry::Game {
                    file: "Packed.zip".into(),
                    title: "Packed".into(),
                    root: 0,
                },
            ]
        );
        let rom = Rom::new(&emu, 0, Path::new(""), "FF72DR/RPG_RT.ldb", "FF72DR");
        assert!(rom.rompath.ends_with("Roms/EASYRPG/FF72DR/RPG_RT.ldb"));
        assert!(rom.imgpath.ends_with("Roms/EASYRPG/Imgs/FF72DR.png"));
        assert_eq!(game_stem(&rom.rompath), "FF72DR");
        assert_eq!(game_stem(Path::new("RPG_RT.ldb")), "RPG_RT");
        assert_eq!(game_folder(&roms.join("RPG_RT.ldb")), None);
        assert_eq!(game_stem(Path::new("a/Game.gb")), "Game");
        assert_eq!(
            list(&emu, Path::new("Other"), None),
            [Entry::Game {
                file: "Inner/RPG_RT.ldb".into(),
                title: "Inner".into(),
                root: 0,
            }]
        );
    }

    #[test]
    fn lists_folders_then_games() {
        let t = TempDir::new("list");
        let root = &t.0;
        emu_config(root, "PS", "PSX", "PS", "cue|m3u|pbp");
        let roms = root.join("Roms/PS");
        for f in [
            "b game.cue",
            "b game (Track 1).bin",
            "A game.PBP",
            "Multi.m3u",
            ".Multi/Multi (Disc 1).cue",
            ".game_config/A game.cfg",
            "Imgs/A game.png",
            "Zeta/Inner.cue",
            "alpha/x.txt",
        ] {
            touch(&roms.join(f));
        }
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let titles: Vec<_> = list(&emu, Path::new(""), None)
            .iter()
            .map(|e| match e {
                Entry::Folder(n) => format!("[{n}]"),
                Entry::Game { .. } => e.title().to_owned(),
            })
            .collect();
        assert_eq!(titles, ["[alpha]", "[Zeta]", "A game", "b game", "Multi"]);
        assert_eq!(
            list(&emu, Path::new("Zeta"), None),
            [Entry::Game {
                file: "Inner.cue".into(),
                title: "Inner".into(),
                root: 0,
            }]
        );
    }

    #[test]
    fn cue_tracks_are_not_games() {
        let t = TempDir::new("cue-tracks");
        let root = &t.0;
        emu_config(root, "PS", "PSX", "PS", "bin|cue|m3u|pbp");
        let roms = root.join("Roms/PS");
        for f in [
            "Solo (Italy).cue",
            "Solo (Italy).bin",
            "Tracks (Europe).cue",
            "Tracks (Europe) (Track 1).bin",
            "Tracks (Europe) (Track 2).bin",
            "Lone.bin",
        ] {
            touch(&roms.join(f));
        }
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let files: Vec<_> = list(&emu, Path::new(""), None)
            .into_iter()
            .map(|e| match e {
                Entry::Game { file, .. } => file,
                Entry::Folder(n) => n,
            })
            .collect();
        assert_eq!(
            files,
            ["Lone.bin", "Solo (Italy).cue", "Tracks (Europe).cue"]
        );
    }

    #[test]
    fn arcade_full_names_and_hidden_bios() {
        let t = TempDir::new("arcade");
        let root = &t.0;
        let dir = root.join("Emu/CPS3");
        touch(&dir.join("launch.sh"));
        let config = r#"{"label":"CPS3","launch":"launch.sh","rompath":"../../Roms/CPS3",
            "shortname":1,"hidebios":1,"extlist":"zip|7z"}"#;
        fs::write(dir.join("config.json"), config).expect("config");
        for f in [
            "jojo.zip",
            "redearth.zip",
            "zzunknown.zip",
            "neogeo.zip",
            "biosx.zip",
            "1944.zip",
            "pgm.zip",
        ] {
            touch(&root.join("Roms/CPS3").join(f));
        }
        let names = root.join("arcade-rom-names.txt");
        fs::write(
            &names,
            "005\t\"005\"\n\
             jojo\t\"JoJo's Venture (Japan, 990108)\"\n\
             biosx\t\"[BIOS] Some board\"\n\
             redearth\t\"Red Earth (Euro, 961121)\"\r\n",
        )
        .expect("names");
        let (emu, n) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        // Counting skips the names file, so the [BIOS] entries are still in.
        assert_eq!(n, 6);
        let titles = |names: Option<&Path>| -> Vec<String> {
            list(&emu, Path::new(""), names)
                .iter()
                .map(|e| e.title().to_owned())
                .collect()
        };
        // 1944 and the pgm BIOS are not in the file. Their names come from
        // Kiln's FBNeo list.
        assert_eq!(
            titles(Some(&names)),
            [
                "1944: The Loop Master (Europe 000620)",
                "JoJo's Venture (Japan, 990108)",
                "Red Earth (Euro, 961121)",
                "zzunknown"
            ]
        );
        // With no file, as on the stock firmware, every name is Kiln's.
        assert_eq!(
            titles(Some(&root.join("missing.txt"))),
            [
                "1944: The Loop Master (Europe 000620)",
                "biosx",
                "JoJo's Venture (Europe 990128)",
                "Red Earth (Europe 961121)",
                "zzunknown"
            ]
        );
        assert_eq!(
            titles(None),
            ["1944", "biosx", "jojo", "pgm", "redearth", "zzunknown"]
        );
        // Without shortname the names file is not used.
        let plain = Emulator {
            shortname: false,
            ..emu.clone()
        };
        let plain: Vec<_> = list(&plain, Path::new(""), Some(&names))
            .iter()
            .map(|e| e.title().to_owned())
            .collect();
        assert_eq!(
            plain,
            ["1944", "biosx", "jojo", "pgm", "redearth", "zzunknown"]
        );
    }

    #[test]
    fn home_hands_over_like_mainui() {
        let t = TempDir::new("handover");
        let mut p = paths(&t.0);
        p.home = true;
        hand_over(&p, "cd /x; ./launch.sh").expect("hand over");
        assert_eq!(
            fs::read_to_string(&p.next_cmd).expect("cmd"),
            "cd /x; ./launch.sh\n"
        );
        assert!(!p.cmd_to_run.exists());
        assert!(!p.quick_switch.as_ref().unwrap().exists());
    }

    // The command is Onion's.
    #[test]
    fn launch_writes_command_and_recent() {
        let t = TempDir::new("launch");
        let root = &t.0;
        emu_config(root, "GB", "GB", "GB", "gb");
        touch(&root.join("Roms/GB/Sub/Tetris.gb"));
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let p = paths(root);
        let other = r#"{"label":"X","rompath":"/x.gb","imgpath":"","launch":"/l.sh","type":5}"#;
        let rom = root.join("Emu/GB/../../Roms/GB/Sub/Tetris.gb");
        let stale = json!({"label": "Tetris", "rompath": rom.to_string_lossy(), "type": 5});
        let app = b"{\"label\":\"Kiln\",\"rompath\":\"\x80\xff'\",\"type\":3}";
        let mut old = format!("{stale}\n{other}\n").into_bytes();
        old.extend_from_slice(app);
        old.push(b'\n');
        fs::write(&p.recent_hidden, old).expect("recent");

        launch(
            &p,
            &Rom::new(&emu, 0, Path::new("Sub"), "Tetris.gb", "Tetris"),
        )
        .expect("launch");

        let cmd = fs::read_to_string(&p.cmd_to_run).expect("cmd");
        assert_eq!(
            cmd,
            format!(
                "LD_PRELOAD=/mnt/SDCARD/miyoo/app/../lib/libpadsp.so \"{}\" \"{}\"\n",
                root.join("Emu/GB/launch.sh").display(),
                rom.display()
            )
        );
        assert!(p.quick_switch.as_ref().unwrap().exists());
        assert!(!p.recent.exists());
        let recent = fs::read(&p.recent_hidden).expect("recent");
        let lines: Vec<_> = recent.split(|&b| b == b'\n').collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[2], app);
        assert!(lines[3].is_empty());
        let lines: Vec<_> = lines[..2]
            .iter()
            .map(|l| std::str::from_utf8(l).expect("utf-8"))
            .collect();
        let first: Value = serde_json::from_str(lines[0]).expect("json");
        assert_eq!(first["label"], "Tetris");
        assert_eq!(first["rompath"], rom.to_string_lossy().as_ref());
        assert_eq!(
            first["launch"],
            root.join("Emu/GB/launch.sh").to_string_lossy().as_ref()
        );
        assert_eq!(first["type"], 5);
        assert_eq!(lines[1], other);

        touch(&p.show_recents_flag);
        launch(
            &p,
            &Rom::new(&emu, 0, Path::new("Sub"), "Tetris.gb", "Tetris"),
        )
        .expect("launch");
        assert_eq!(
            fs::read_to_string(&p.recent)
                .expect("recent")
                .lines()
                .count(),
            1
        );
    }
}
