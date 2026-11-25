//! Deleting a game, with or without what belongs to it.
//!
//! Delete removes the game's own files: the ROM, the tracks a `.cue` lists,
//! the discs an `.m3u` lists, and the hidden `.<Base>/` folder of a
//! multi-disc game once it is empty. For a MAME zip, it also removes the
//! CHDs of the folder named after the game, when that folder holds only
//! CHDs, and the folder. For an EasyRPG game, which is its folder
//! ([`crate::library::games::game_folder`]), it removes the folder and everything in
//! it. Its lines in the favourites and the
//! recent lists go too, since they would point to a missing file.
//!
//! Purge also removes, when present:
//! - the images, `Imgs/<stem>.png` and the same name in `Imgs/Snaps/` and
//!   `Imgs/Titles/`;
//! - the per-game config, `.game_config/<stem>.cfg`;
//! - RetroArch saves, states and play-time logs in each profile
//!   (`Saves/<profile>/{saves,states,lists/playlists/logs}/<core>/<stem>.*`)
//!   and per-game core overrides (`config/<core>/<stem>.{cfg,opt,rmp}`);
//! - the GameSwitcher screenshot, `Saves/<profile>/romScreens/<hash>.png`,
//!   named by Onion's FNV1A_Pippip hash of the ROM's path;
//! - screenshots, `Screenshots/<stem>_NNN.png`.
//!
//! Every removal also deletes MainUI's list cache of the ROM folder, so that
//! MainUI scans it again.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::library::games::{Emulator, Rom, write_replace};
use crate::paths::Paths;

const PROFILES: &[&str] = &["CurrentProfile", "GuestProfile"];

/// What a removal deletes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub files: Vec<PathBuf>,
    /// Removed if empty once the files are gone.
    pub dirs: Vec<PathBuf>,
    /// `rompath` whose favourite and recent lines go too.
    pub list_entries: Option<PathBuf>,
}

/// A relative path that stays inside its folder.
fn inside(rel: &str) -> Option<&Path> {
    let p = Path::new(rel);
    p.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(p)
}

/// The files a `.cue` names (`FILE "name" TYPE`), relative to it.
pub(crate) fn cue_files(cue: &Path) -> Vec<PathBuf> {
    let Ok(data) = fs::read(cue) else {
        return Vec::new();
    };
    let dir = cue.parent().unwrap_or(Path::new(""));
    String::from_utf8_lossy(&data)
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("FILE ")?;
            let name = match rest.strip_prefix('"') {
                Some(r) => r.split('"').next()?,
                None => rest.split_whitespace().next()?,
            };
            Some(dir.join(inside(name)?))
        })
        .collect()
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Adds `file` to `plan` if it exists, with the tracks of a `.cue` and the
/// disc's LibCrypt file (`<stem>.sbi`) next to it.
fn add_game_file(plan: &mut Plan, file: PathBuf) {
    if file.is_file() && !plan.files.contains(&file) {
        if has_ext(&file, "cue") {
            for track in cue_files(&file) {
                if track.is_file() && !plan.files.contains(&track) {
                    plan.files.push(track);
                }
            }
        }
        if !has_ext(&file, "sbi") {
            let sbi = file.with_extension("sbi");
            if sbi.is_file() && !plan.files.contains(&sbi) {
                plan.files.push(sbi);
            }
        }
        plan.files.push(file);
    }
}

/// The discs an `.m3u` lists, relative to it. Lines that leave its folder
/// are skipped.
pub(crate) fn m3u_discs(m3u: &Path) -> Vec<PathBuf> {
    let dir = m3u.parent().unwrap_or(Path::new(""));
    let data = fs::read(m3u).unwrap_or_default();
    String::from_utf8_lossy(&data)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| Some(dir.join(inside(l)?)))
        .collect()
}

/// The ROM at `rom` and the files it pulls in.
pub fn delete_plan(rom: &Path) -> Plan {
    let mut plan = Plan::default();
    if let Some(dir) = crate::library::games::game_folder(rom) {
        add_tree(&mut plan, dir);
        plan.list_entries = Some(rom.to_owned());
        return plan;
    }
    if has_ext(rom, "m3u") {
        let dir = rom.parent().unwrap_or(Path::new(""));
        for disc in m3u_discs(rom) {
            if let Some(parent) = disc.parent()
                && parent != dir
                && !plan.dirs.iter().any(|d| d == parent)
            {
                plan.dirs.push(parent.to_owned());
            }
            add_game_file(&mut plan, disc);
        }
    }
    if has_ext(rom, "zip") {
        add_disks(&mut plan, &rom.with_extension(""));
    }
    add_game_file(&mut plan, rom.to_owned());
    plan.list_entries = Some(rom.to_owned());
    plan
}

/// Every file under `dir`, and its folders with the deepest first, so
/// that each is empty when its turn comes.
fn add_tree(plan: &mut Plan, dir: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            add_tree(plan, &path);
        } else {
            plan.files.push(path);
        }
    }
    plan.dirs.push(dir.to_owned());
}

/// The CHDs in `dir`, the disk folder of a MAME set, and `dir` itself.
/// Nothing when `dir` holds anything else.
fn add_disks(plan: &mut Plan, dir: &Path) {
    let files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    if files.is_empty() || !files.iter().all(|f| f.is_file() && has_ext(f, "chd")) {
        return;
    }
    plan.files.extend(files);
    plan.dirs.push(dir.to_owned());
}

/// The files in `dir`/`<core>`/ whose name is `stem` plus an extension,
/// skipping those of `others` (stems of the other games in the folder) that
/// start the same way, such as "Game.v2" for "Game".
fn per_core(dir: &Path, stem: &str, others: &[&str], out: &mut Vec<PathBuf>) {
    let prefix = format!("{stem}.");
    let longer: Vec<String> = others
        .iter()
        .filter(|o| o.len() > stem.len() && o.starts_with(&prefix))
        .map(|o| format!("{o}."))
        .collect();
    for core in fs::read_dir(dir).into_iter().flatten().flatten() {
        for f in fs::read_dir(core.path()).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && !longer.iter().any(|l| name.starts_with(l.as_str())) {
                out.push(f.path());
            }
        }
    }
}

/// [`delete_plan`] plus everything that belongs to the game. `others` are
/// the stems of the other games in the same folder.
pub fn purge_plan(paths: &Paths, rom: &Rom, others: &[&str]) -> Plan {
    let mut plan = delete_plan(&rom.rompath);
    let stem = crate::library::games::game_stem(&rom.rompath);
    // The folder with the game, which has the per-game configs. An EasyRPG
    // game is its own folder.
    let game = crate::library::games::game_folder(&rom.rompath).unwrap_or(&rom.rompath);
    let dir = game.parent().unwrap_or(Path::new("")).to_owned();
    let mut extra: Vec<PathBuf> = crate::finder::install::thumbs::ArtKind::ALL
        .into_iter()
        .map(|kind| crate::finder::install::thumbs::in_kind_dir(&rom.imgpath, kind))
        .collect();
    extra.push(dir.join(".game_config").join(format!("{stem}.cfg")));
    for profile in PROFILES {
        let base = paths.saves.join(profile);
        per_core(&base.join("saves"), &stem, others, &mut extra);
        per_core(&base.join("states"), &stem, others, &mut extra);
        for ext in ["lrtl"] {
            let logs = base.join("lists/playlists/logs");
            for core in fs::read_dir(&logs).into_iter().flatten().flatten() {
                extra.push(core.path().join(format!("{stem}.{ext}")));
            }
        }
        for core in fs::read_dir(base.join("config"))
            .into_iter()
            .flatten()
            .flatten()
        {
            for ext in ["cfg", "opt", "rmp"] {
                extra.push(core.path().join(format!("{stem}.{ext}")));
            }
        }
        let rompath = rom.rompath.to_string_lossy();
        extra.push(
            base.join("romScreens")
                .join(format!("{}.png", pippip(rompath.as_bytes()))),
        );
    }
    let shot = format!("{stem}_");
    for f in fs::read_dir(&paths.screenshots)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = f.file_name().to_string_lossy().into_owned();
        let numbered = name
            .strip_prefix(&shot)
            .and_then(|r| r.strip_suffix(".png"))
            .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()));
        if numbered {
            extra.push(f.path());
        }
    }
    for f in extra {
        if f.is_file() && !plan.files.contains(&f) {
            plan.files.push(f);
        }
    }
    plan
}

/// Carries out `plan`, then deletes MainUI's list cache of `emu`'s ROM
/// folder. Returns how many files were deleted.
pub fn apply(paths: &Paths, emu: &Emulator, plan: &Plan) -> io::Result<usize> {
    let mut deleted = 0;
    let mut first_error = None;
    for f in &plan.files {
        match fs::remove_file(f) {
            Ok(()) => deleted += 1,
            Err(e) => {
                tracing::warn!("{}: {e}", f.display());
                first_error.get_or_insert(e);
            }
        }
    }
    for d in &plan.dirs {
        let _ = fs::remove_dir(d);
    }
    if let Some(rompath) = &plan.list_entries {
        for list in [&paths.favourites, &paths.recent, &paths.recent_hidden] {
            if let Err(e) = drop_lines(list, rompath) {
                tracing::warn!("{}: {e}", list.display());
            }
        }
    }
    for root in &emu.roots {
        if let Some(dir) = root.rompath.file_name() {
            let cache = root
                .rompath
                .join(format!("{}_cache6.db", dir.to_string_lossy()));
            let _ = fs::remove_file(cache);
        }
    }
    match first_error {
        Some(e) if deleted == 0 => Err(e),
        _ => Ok(deleted),
    }
}

/// Drops the lines of a MainUI list (favourites, recents) for `rompath`,
/// keeping the others byte for byte.
fn drop_lines(file: &Path, rompath: &Path) -> io::Result<()> {
    let data = match fs::read(file) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::with_capacity(data.len());
    let mut changed = false;
    for line in data
        .split(|&b| b == b'\n')
        .filter(|l| !l.trim_ascii().is_empty())
    {
        if crate::library::favourites::same_rom(line, rompath) {
            changed = true;
        } else {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    if changed {
        write_replace(file, &out)
    } else {
        Ok(())
    }
}

/// Onion's `FNV1A_Pippip_Yurii` (`utils/hash.h`), which names the
/// GameSwitcher screenshots. It reads the string 8 bytes at a time, little
/// endian.
pub fn pippip(s: &[u8]) -> u32 {
    const PRIME: u64 = 591_798_841;
    let read = |o: usize| {
        let mut b = [0u8; 8];
        let end = (o + 8).min(s.len());
        b[..end - o].copy_from_slice(&s[o..end]);
        u64::from_le_bytes(b)
    };
    let mut h: u64 = 14_695_981_039_346_656_037;
    let n = s.len();
    if n > 8 {
        let cycles = ((n - 1) >> 4) + 1;
        let nd_head = n - (cycles << 3);
        for c in 0..cycles {
            let o = c * 8;
            h = (h ^ read(o)).wrapping_mul(PRIME);
            h = (h ^ read(o + nd_head)).wrapping_mul(PRIME);
        }
    } else if n > 0 {
        // Only the string's bytes count, as `_PADr_KAZE` masks the rest.
        h = (h ^ read(0)).wrapping_mul(PRIME);
    }
    let h32 = (h ^ (h >> 32)) as u32;
    h32 ^ (h32 >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-removal-{name}-{}", std::process::id()));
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

    fn write(path: &Path, data: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, data).expect("file");
    }

    #[test]
    fn delete_takes_the_chds_of_a_mame_game() {
        let t = TempDir::new("chd");
        let roms = t.0.join("Roms/NAOMI");
        write(&roms.join("azumanga.zip"), "");
        write(&roms.join("azumanga/gdl-0018.chd"), "");
        write(&roms.join("mvsc2.zip"), "");
        write(&roms.join("mvsc2/notes.txt"), "");
        let plan = delete_plan(&roms.join("azumanga.zip"));
        assert_eq!(
            plan.files,
            [
                roms.join("azumanga/gdl-0018.chd"),
                roms.join("azumanga.zip")
            ]
        );
        assert_eq!(plan.dirs, [roms.join("azumanga")]);
        let plan = delete_plan(&roms.join("mvsc2.zip"));
        assert_eq!(plan.files, [roms.join("mvsc2.zip")], "not a disk folder");
    }

    #[test]
    fn hash_matches_onion() {
        // A GameSwitcher screenshot on the device.
        let p = "/mnt/SDCARD/Emu/SFC/../../Roms/SFC/Bahamut Lagoon (Japan) \
                 [English translation v1.3 - ble_snes].sfc";
        assert_eq!(pippip(p.as_bytes()), 2_685_018_001);
    }

    #[test]
    fn delete_takes_tracks_and_discs() {
        let t = TempDir::new("delete");
        let roms = t.0.join("Roms/PS");
        write(
            &roms.join("Game.cue"),
            "FILE \"Game (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\nFILE \"Game (Track 2).bin\" BINARY\n",
        );
        write(&roms.join("Game (Track 1).bin"), "");
        write(&roms.join("Game (Track 2).bin"), "");
        write(&roms.join("Other.cue"), "FILE \"../escape.bin\" BINARY\n");
        let plan = delete_plan(&roms.join("Game.cue"));
        assert_eq!(
            plan.files,
            [
                roms.join("Game (Track 1).bin"),
                roms.join("Game (Track 2).bin"),
                roms.join("Game.cue")
            ]
        );
        assert_eq!(
            delete_plan(&roms.join("Other.cue")).files,
            [roms.join("Other.cue")]
        );

        write(
            &roms.join("Multi.m3u"),
            "#EXTM3U\n.Multi/Multi (Disc 1).chd\n.Multi/Multi (Disc 2).cue\n",
        );
        write(&roms.join(".Multi/Multi (Disc 1).chd"), "");
        write(
            &roms.join(".Multi/Multi (Disc 2).cue"),
            "FILE \"Multi (Disc 2).bin\" BINARY\n",
        );
        write(&roms.join(".Multi/Multi (Disc 2).bin"), "");
        write(&roms.join(".Multi/Multi (Disc 2).sbi"), "");
        let plan = delete_plan(&roms.join("Multi.m3u"));
        assert_eq!(plan.files.len(), 5);
        assert!(plan.files.contains(&roms.join(".Multi/Multi (Disc 2).sbi")));
        assert_eq!(plan.dirs, [roms.join(".Multi")]);
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn an_easyrpg_game_goes_with_its_folder() {
        let t = TempDir::new("easyrpg");
        let root = &t.0;
        let mut paths = crate::os::miyoo::onion::paths();
        paths.saves = root.join("Saves");
        paths.screenshots = root.join("Screenshots");
        paths.favourites = root.join("favourite.json");
        paths.recent = root.join("recentlist.json");
        paths.recent_hidden = root.join("recentlist-hidden.json");
        let emu_dir = root.join("Emu/EASYRPG");
        write(&emu_dir.join("launch.sh"), "");
        write(
            &emu_dir.join("config.json"),
            r#"{"label":"EasyRPG","launch":"launch.sh","rompath":"../../Roms/EASYRPG","imgpath":"../../Roms/EASYRPG/Imgs","extlist":"ldb"}"#,
        );
        let roms = root.join("Roms/EASYRPG");
        for f in [
            "FF72DR/RPG_RT.ldb",
            "FF72DR/RPG_RT.ini",
            "FF72DR/Music/a.mid",
            "Other/RPG_RT.ldb",
            "Imgs/FF72DR.png",
            "Imgs/Other.png",
            ".game_config/RPG_RT.cfg",
            ".game_config/FF72DR.cfg",
        ] {
            write(&roms.join(f), "");
        }
        let saves = paths.saves.join("CurrentProfile");
        write(&saves.join("states/EasyRPG/RPG_RT.state"), "");
        write(&saves.join("states/EasyRPG/FF72DR.state"), "");
        write(&paths.screenshots.join("RPG_RT_000.png"), "");
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let rom = Rom::new(&emu, 0, Path::new(""), "FF72DR/RPG_RT.ldb", "FF72DR");
        let game = rom.rompath.parent().expect("folder").to_owned();

        let plan = delete_plan(&rom.rompath);
        let mut files = plan.files.clone();
        files.sort();
        assert_eq!(
            files,
            [
                game.join("Music/a.mid"),
                game.join("RPG_RT.ini"),
                game.join("RPG_RT.ldb"),
            ]
        );
        assert_eq!(plan.dirs, [game.join("Music"), game.clone()]);
        assert_eq!(plan.list_entries, Some(rom.rompath.clone()));

        let plan = purge_plan(&paths, &rom, &["Other"]);
        let mut got: Vec<String> = plan
            .files
            .iter()
            .filter(|f| !f.starts_with(&game))
            .map(|f| {
                f.strip_prefix(root)
                    .expect("under root")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                "Emu/EASYRPG/../../Roms/EASYRPG/.game_config/FF72DR.cfg",
                "Roms/EASYRPG/Imgs/FF72DR.png",
                "Saves/CurrentProfile/states/EasyRPG/FF72DR.state",
            ]
        );

        apply(&paths, &emu, &delete_plan(&rom.rompath)).expect("apply");
        assert!(!game.exists());
        assert!(roms.join("Other/RPG_RT.ldb").exists());
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn purge_finds_metadata_and_cleans_lists() {
        let t = TempDir::new("purge");
        let root = &t.0;
        let mut paths = crate::os::miyoo::onion::paths();
        paths.saves = root.join("Saves");
        paths.screenshots = root.join("Screenshots");
        paths.favourites = root.join("favourite.json");
        paths.recent = root.join("recentlist.json");
        paths.recent_hidden = root.join("recentlist-hidden.json");
        let emu_dir = root.join("Emu/GB");
        write(&emu_dir.join("launch.sh"), "");
        write(
            &emu_dir.join("config.json"),
            r#"{"label":"GB","launch":"launch.sh","rompath":"../../Roms/GB","imgpath":"../../Roms/GB/Imgs","extlist":"gb"}"#,
        );
        let roms = root.join("Roms/GB");
        for f in [
            "Game.gb",
            "Game.v2.gb",
            "Imgs/Game.png",
            ".game_config/Game.cfg",
            "GB_cache6.db",
        ] {
            write(&roms.join(f), "");
        }
        let saves = paths.saves.join("CurrentProfile");
        for f in [
            "saves/Gambatte/Game.srm",
            "saves/Gambatte/Game.v2.srm",
            "states/Gambatte/Game.state.auto",
            "states/Gambatte/Game.state.auto.png",
            "states/mGBA/Game.state1",
            "states/Gambatte/Game 2.state",
            "lists/playlists/logs/Gambatte/Game.lrtl",
            "config/Gambatte/Game.opt",
            "config/Gambatte/Gambatte.cfg",
        ] {
            write(&saves.join(f), "");
        }
        write(&paths.screenshots.join("Game_000.png"), "");
        write(&paths.screenshots.join("Game_001.png"), "");
        write(&paths.screenshots.join("Game 2_000.png"), "");
        let (emu, _) = crate::os::miyoo::folders(&root.join("Emu")).remove(0);
        let rom = Rom::new(&emu, 0, Path::new(""), "Game.gb", "Game");
        let hash = pippip(rom.rompath.to_string_lossy().as_bytes());
        write(&saves.join(format!("romScreens/{hash}.png")), "");
        let line = format!(
            "{{\"label\":\"Game\",\"rompath\":{:?},\"type\":5}}\n",
            rom.rompath.to_string_lossy()
        );
        let other = "{\"label\":\"Other\",\"rompath\":\"/x.gb\",\"type\":5}\n";
        fs::write(&paths.favourites, format!("{line}{other}")).expect("fav");
        fs::write(&paths.recent, format!("{other}{line}")).expect("recent");

        let plan = purge_plan(&paths, &rom, &["Game.v2"]);
        let mut got: Vec<String> = plan
            .files
            .iter()
            .map(|f| {
                f.strip_prefix(root)
                    .expect("under root")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        got.sort();
        let mut want = vec![
            "Emu/GB/../../Roms/GB/Game.gb".to_owned(),
            "Roms/GB/Imgs/Game.png".into(),
            "Emu/GB/../../Roms/GB/.game_config/Game.cfg".into(),
            "Saves/CurrentProfile/saves/Gambatte/Game.srm".into(),
            "Saves/CurrentProfile/states/Gambatte/Game.state.auto".into(),
            "Saves/CurrentProfile/states/Gambatte/Game.state.auto.png".into(),
            "Saves/CurrentProfile/states/mGBA/Game.state1".into(),
            "Saves/CurrentProfile/lists/playlists/logs/Gambatte/Game.lrtl".into(),
            "Saves/CurrentProfile/config/Gambatte/Game.opt".into(),
            format!("Saves/CurrentProfile/romScreens/{hash}.png"),
            "Screenshots/Game_000.png".into(),
            "Screenshots/Game_001.png".into(),
        ];
        want.sort();
        assert_eq!(got, want);

        let n = apply(&paths, &emu, &plan).expect("apply");
        assert_eq!(n, 12);
        assert!(roms.join("Game.v2.gb").exists());
        assert!(saves.join("saves/Gambatte/Game.v2.srm").exists());
        assert!(!roms.join("GB_cache6.db").exists());
        assert_eq!(fs::read_to_string(&paths.favourites).expect("fav"), other);
        assert_eq!(fs::read_to_string(&paths.recent).expect("recent"), other);

        // Delete leaves the metadata alone but drops the list entries.
        write(&roms.join("Game.gb"), "");
        write(&roms.join("Imgs/Game.png"), "");
        fs::write(&paths.favourites, format!("{line}{other}")).expect("fav");
        fs::write(&paths.recent_hidden, format!("{other}{line}")).expect("recent");
        let plan = delete_plan(&rom.rompath);
        assert_eq!(apply(&paths, &emu, &plan).expect("apply"), 1);
        assert!(roms.join("Imgs/Game.png").exists());
        assert_eq!(fs::read_to_string(&paths.favourites).expect("fav"), other);
        assert_eq!(
            fs::read_to_string(&paths.recent_hidden).expect("recent"),
            other
        );
    }
}
