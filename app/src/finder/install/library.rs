//! The ROM folders on the SD cards: what is already there, and installing a
//! finished download where the console's menu expects it.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

use crate::finder::install::patch_io::{Control, Verified, copy_file};
use crate::finder::install::thumbs::ArtKind;
use crate::finder::model::sources::Install;
use crate::systems::folders::RomFolder;

/// Names (lowercase, without extension) of the games in a ROM folder.
#[derive(Debug, Default)]
pub struct Presence {
    names: HashSet<String>,
}

impl Presence {
    /// [`Presence::scan`] of each folder, merged: the ROM folders of one
    /// system on every SD card.
    pub fn scan_all(dirs: &[PathBuf]) -> Presence {
        let mut all = Presence::default();
        for dir in dirs {
            all.names.extend(Presence::scan(dir).names);
        }
        all
    }

    /// Scans `dir`. Multi-disc games keep their discs in a hidden `.<Base>/`
    /// folder (Onion's `m3u_gen.sh -md` layout): those discs count as present.
    pub fn scan(dir: &Path) -> Presence {
        let mut p = Presence::default();
        let Ok(entries) = fs::read_dir(dir) else {
            return p;
        };
        let entries: Vec<_> = entries.flatten().collect();
        let cues = cue_stems(entries.iter().map(|e| e.file_name()));
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if let Some(hidden) = name.strip_prefix('.') {
                if is_dir && !hidden.is_empty() {
                    p.add_dir_contents(&entry.path());
                }
                continue;
            }
            if is_dir {
                if name != "Imgs" && !p.add_disks(&entry.path(), &name) {
                    p.names.insert(name.to_lowercase());
                }
            } else if !name.ends_with(".db") && !is_cue_track(&name, &cues) {
                p.names.insert(stem(&name).to_lowercase());
            }
        }
        p
    }

    /// A folder that holds only CHDs is the disk folder of a MAME set: its
    /// CHDs count as present by path (`mvsc2/gdt-0010.chd`), and the folder
    /// is not a game. Returns whether `dir` is one.
    fn add_disks(&mut self, dir: &Path, name: &str) -> bool {
        let files: Vec<String> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        if files.is_empty() || !files.iter().all(|f| f.to_lowercase().ends_with(".chd")) {
            return false;
        }
        for f in files {
            self.names.insert(format!("{name}/{f}").to_lowercase());
        }
        true
    }

    fn add_dir_contents(&mut self, dir: &Path) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            self.names
                .insert(stem(&entry.file_name().to_string_lossy()).to_lowercase());
        }
    }

    /// Whether a game with this file stem (or extracted folder name) exists.
    pub fn contains(&self, stem: &str) -> bool {
        self.names.contains(&stem.to_lowercase())
    }

    /// Whether a game's name starts with `prefix` (case-insensitive).
    pub fn contains_prefix(&self, prefix: &str) -> bool {
        let prefix = prefix.to_lowercase();
        self.names.iter().any(|n| n.starts_with(&prefix))
    }
}

pub(crate) use crate::finder::model::roms::stem;

/// Lowercase stems of the `.cue` files among `names`.
pub(crate) fn cue_stems(names: impl Iterator<Item = std::ffi::OsString>) -> HashSet<String> {
    names
        .filter_map(|n| {
            let n = n.to_string_lossy().to_lowercase();
            n.strip_suffix(".cue").map(str::to_owned)
        })
        .collect()
}

/// Whether `name` is a `.bin` track of a disc whose `.cue` (stem in `cues`)
/// sits next to it: `Game.bin` or `Game (Track 2).bin` for `Game.cue`. The
/// disc's LibCrypt file `Game.sbi` counts as part of it too.
pub(crate) fn is_cue_track(name: &str, cues: &HashSet<String>) -> bool {
    let lower = name.to_lowercase();
    if let Some(stem) = lower.strip_suffix(".sbi") {
        return cues.contains(stem);
    }
    let Some(stem) = lower.strip_suffix(".bin") else {
        return false;
    };
    let base = match stem.rfind(" (track ") {
        Some(i) if stem.ends_with(')') => &stem[..i],
        _ => stem,
    };
    cues.contains(stem) || cues.contains(base)
}

/// `Game (USA) (Disc 2)` → `Game (USA)`; `None` for single-disc games.
pub fn multi_disc_base(stem: &str) -> Option<String> {
    let start = stem.find(" (Disc ")?;
    let end = start + stem[start..].find(')')? + 1;
    Some(format!("{}{}", &stem[..start], &stem[end..]))
}

/// The name Onion shows (and looks up `Imgs/<stem>.png` by) for the
/// installed download `name`: the zip stem, the extracted `.cue`, or the
/// `.m3u` of a multi-disc game, or the name of a PICO-8 cart without `.png`.
pub fn installed_stem(system: &RomFolder, name: &str) -> String {
    let stem = crate::finder::model::names::strip_ext(name);
    if system.discs() {
        multi_disc_base(stem).unwrap_or_else(|| stem.to_owned())
    } else {
        stem.to_owned()
    }
}

/// Names of the games in a ROM folder that lack an image of one
/// of `kinds` ([`thumbs::kind_path`](crate::finder::install::thumbs::kind_path)), in
/// name order. See [`games_in`].
pub fn games_without_image(
    dir: &Path,
    extensions: Option<&[String]>,
    folders: bool,
    kinds: &[ArtKind],
) -> Vec<String> {
    let mut stems: Vec<String> = games_in(dir, extensions, folders)
        .into_iter()
        .map(|(stem, _)| stem)
        .filter(|stem| {
            kinds
                .iter()
                .any(|&kind| !crate::finder::install::thumbs::kind_path(dir, stem, kind).exists())
        })
        .collect();
    stems.dedup();
    stems
}

/// The games in a ROM folder, with their file, in name order: files without
/// their extension and, with `folders`, extracted disc folders. With
/// `extensions` (the emulator's `extlist`) only those files count;
/// otherwise hidden entries, `Imgs`, Onion's list cache and per-game configs
/// are skipped.
pub fn games_in(
    dir: &Path,
    extensions: Option<&[String]>,
    folders: bool,
) -> Vec<(String, PathBuf)> {
    let entries: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    let cues = cue_stems(entries.iter().map(|e| e.file_name()));
    let mut games: Vec<(String, PathBuf)> = entries
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "Imgs" || is_cue_track(&name, &cues) {
                return None;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                return folders.then(|| (name, entry.path()));
            }
            let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
            let game = match extensions {
                Some(list) => list.iter().any(|e| ext.eq_ignore_ascii_case(e)),
                None => !["db", "cfg", "xml", "miyoocmd", "txt"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e)),
            };
            game.then(|| (stem(&name).to_owned(), entry.path()))
        })
        .collect();
    games.sort();
    games.dedup_by(|a, b| a.0 == b.0);
    games
}

/// Deletes Onion's game-list cache of the folder; Onion rebuilds it (with
/// new games and images) when missing.
pub fn invalidate_list_cache(system: &RomFolder, roms_dir: &Path) {
    let _ = fs::remove_file(roms_dir.join(format!("{}_cache6.db", system.id)));
}

/// Space needed to install a download of `size` bytes (zip + extracted copy).
pub fn space_needed(install: Install, size: u64) -> u64 {
    match install {
        Install::Keep => size,
        // Extracted images are a bit larger than the zip; the zip stays until done.
        Install::Extract => size.saturating_mul(3),
    }
}

/// Free bytes on the filesystem holding `path`.
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: statvfs is plain data; zeroed is a valid value to be overwritten.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path, `st` a valid out-pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.f_bavail as u64 * st.f_frsize as u64)
}

/// Installs the finished download `part` of file `name` into `dir`, the
/// folder it was downloaded in: a rename, or with [`Install::Extract`] an
/// extraction into the job's folder `stage` and then renames. In a ROM
/// folder of `system` it sets the source's `core` for the game and
/// invalidates Onion's game-list cache. Returns what was created.
pub fn install(
    system: Option<&RomFolder>,
    dir: &Path,
    part: &Path,
    stage: &Path,
    name: &str,
    install: Install,
    core: Option<&str>,
) -> anyhow::Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let installed = match install {
        Install::Keep => {
            // A MAME CHD goes to the folder of its set (`mvsc2/gdt-0010.chd`).
            let dest = dir.join(name);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            fs::rename(part, &dest).with_context(|| format!("moving to {}", dest.display()))?;
            dest
        }
        Install::Extract => {
            let _ = fs::remove_dir_all(stage);
            let stem = name.strip_suffix(".zip").unwrap_or(name);
            let installed = match system {
                Some(_) => install_disc(dir, part, stage, stem),
                None => extract(part, stage).and_then(|files| {
                    for f in &files {
                        let to = dir.join(f.file_name().unwrap_or_default());
                        fs::rename(f, &to)
                            .with_context(|| format!("moving to {}", to.display()))?;
                    }
                    Ok(dir.to_path_buf())
                }),
            };
            let _ = fs::remove_dir_all(stage);
            let installed = installed?;
            fs::remove_file(part).with_context(|| format!("removing {}", part.display()))?;
            installed
        }
    };
    if let Some(system) = system {
        // Onion reads a per-game core; the RG35XXSP's RA_launch.sh picks the
        // arcade core by itself.
        if let Some(core) = core.filter(|_| crate::os::CAPS.game_core_override) {
            let stem = name.strip_suffix(".zip").unwrap_or(name);
            set_game_core(dir, stem, core)?;
        }
        invalidate_list_cache(system, dir);
    }
    Ok(installed)
}

/// Installs a patched copy of `base` (a ROM, or a zip holding one) as
/// `<out_stem>.<rom extension>` in `roms_dir`. `apply` patches the ROM file
/// it is given into the output path. The base game's image is copied over.
/// When this replaces an earlier install, its auto save states in
/// `states_dir` are retired ([`retire_auto_states`]).
pub fn install_patched<T>(
    system: &RomFolder,
    roms_dir: &Path,
    base: &Path,
    tmp: &Path,
    states_dir: &Path,
    out_stem: &str,
    apply: impl FnOnce(&Path, &Path) -> anyhow::Result<T>,
) -> anyhow::Result<(PathBuf, T)> {
    fs::create_dir_all(tmp).with_context(|| format!("creating {}", tmp.display()))?;
    let is_zip = base
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    let (rom, extracted) = if is_zip {
        (extract_largest(base, tmp)?, true)
    } else {
        (base.to_owned(), false)
    };
    let ext = rom
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bin".to_owned());
    let dest = roms_dir.join(format!("{out_stem}.{ext}"));
    let part = tmp.join(format!("{out_stem}.{ext}.part"));
    let result = apply(&rom, &part);
    if extracted {
        let _ = fs::remove_file(&rom);
    }
    let value = result.inspect_err(|_| {
        let _ = fs::remove_file(&part);
    })?;
    if dest.exists() {
        // RetroArch would restore the old game's state on every launch.
        retire_auto_states(states_dir, out_stem);
    }
    fs::rename(&part, &dest).with_context(|| format!("moving to {}", dest.display()))?;
    let base_stem = base.file_stem().map(|s| s.to_string_lossy().into_owned());
    if let Some(base_stem) = base_stem {
        copy_images(roms_dir, &base_stem, out_stem);
    }
    invalidate_list_cache(system, roms_dir);
    Ok((dest, value))
}

/// Where a patch file goes: a disc, and whether the patch is for the
/// disc's data track or for all its tracks merged in one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub disc: usize,
    pub merged: bool,
}

/// Which of the discs `cues` the patch file `patch` is for. It is `named`,
/// the disc the file's name gives, unless
/// [`crate::finder::install::patch::fits_image`] shows that the patch is for
/// another disc. On each disc the data track comes first, then the tracks
/// merged in one file, as many PC Engine CD translations want them.
pub fn choose_disc(patch: &Path, cues: &[PathBuf], named: Option<usize>) -> anyhow::Result<Target> {
    // Some((merged, certain)) when the patch may be for disc i.
    let fits = |i: usize| -> anyhow::Result<Option<(bool, bool)>> {
        let tracks = crate::library::removal::cue_files(&cues[i]);
        let Some(data) = tracks.get(data_track(&cues[i])) else {
            return Ok(None);
        };
        match crate::finder::install::patch::fits_image(patch, std::slice::from_ref(data))? {
            Some(true) => return Ok(Some((false, true))),
            None => return Ok(Some((false, false))),
            Some(false) if tracks.len() == 1 => return Ok(None),
            Some(false) => {}
        }
        Ok(
            match crate::finder::install::patch::fits_image(patch, &tracks)? {
                Some(true) => Some((true, true)),
                None => Some((true, false)),
                Some(false) => None,
            },
        )
    };
    let only = match named {
        Some(i) => Some(i),
        None if cues.len() == 1 => Some(0),
        None => None,
    };
    if let Some(i) = only
        && let Some((merged, _)) = fits(i)?
    {
        return Ok(Target { disc: i, merged });
    }
    let mut found = Vec::new();
    for i in 0..cues.len() {
        if Some(i) != only
            && let Some((merged, true)) = fits(i)?
        {
            found.push(Target { disc: i, merged });
        }
    }
    match (found.as_slice(), only) {
        ([t], _) => Ok(*t),
        (_, Some(i)) => bail!("this patch is for a different version of disc {}", i + 1),
        _ => bail!("cannot tell which disc this patch is for"),
    }
}

/// One disc of a patched disc game: its `.cue`, and the patch to apply to
/// its data track ([`data_track`]), if any. Discs without a patch are
/// copied as they are. A `merged` patch is applied to all the tracks read
/// as one file and gives one `.bin`, described by `merged_cue` (from the
/// patch's archive) or else by the original cue with its tracks merged.
#[derive(Debug, Clone, Default)]
pub struct DiscPatch {
    pub cue: PathBuf,
    pub patch: Option<PathBuf>,
    pub merged: bool,
    pub merged_cue: Option<PathBuf>,
}

/// Index among the `FILE`s of `cue` of the first one that holds a data
/// track (`MODE1` or `MODE2`), the track patches change: track 1 on a
/// PlayStation or Mega CD disc, track 2 on a PC Engine CD, whose first
/// track is audio. 0 when the cue names none.
pub fn data_track(cue: &Path) -> usize {
    let text = fs::read(cue).unwrap_or_default();
    let mut file = None::<usize>;
    for line in String::from_utf8_lossy(&text).lines() {
        let line = line.trim();
        if line.starts_with("FILE ") {
            file = Some(file.map_or(0, |f| f + 1));
        } else if let Some(kind) = line.strip_prefix("TRACK ")
            && kind.to_ascii_uppercase().contains("MODE")
            && let Some(f) = file
        {
            return f;
        }
    }
    0
}

/// Size of every track of the discs.
pub fn discs_size(discs: &[DiscPatch]) -> u64 {
    discs
        .iter()
        .flat_map(|d| crate::library::removal::cue_files(&d.cue))
        .filter_map(|t| fs::metadata(t).ok())
        .map(|m| m.len())
        .sum()
}

/// Installs a patched copy of a disc game as `<out_stem>.cue` with its
/// tracks, or for several discs as `.<out_stem>/<out_stem> (Disc N).cue` and
/// `<out_stem>.m3u`. `base_file` is the original game's `.cue` or `.m3u`,
/// whose image is copied. Every track is a copy, so the original stays whole
/// and deleting either game leaves the other. `apply` patches the data track
/// with the arguments patch, track and output. `ctl` stops the copies and
/// reports progress over all the bytes written.
#[allow(clippy::too_many_arguments)]
pub fn install_patched_disc(
    system: &RomFolder,
    roms_dir: &Path,
    base_file: &Path,
    discs: &[DiscPatch],
    tmp: &Path,
    states_dir: &Path,
    out_stem: &str,
    ctl: &Control,
    mut apply: impl FnMut(&Path, &[PathBuf], &Path, &Control) -> anyhow::Result<Verified>,
) -> anyhow::Result<(PathBuf, Verified)> {
    let total = discs_size(discs);
    let free = free_bytes(roms_dir).unwrap_or(u64::MAX);
    if free < total + (16 << 20) {
        bail!(
            "not enough space on the SD card: the patched game needs {} MB, {} MB are free",
            total >> 20,
            free >> 20
        );
    }
    let stage = tmp.join(format!("{out_stem}.disc"));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).with_context(|| format!("creating {}", stage.display()))?;
    let multi = discs.len() > 1;
    let result = (|| {
        let mut verified = Verified::Yes;
        let mut done = 0u64;
        for (i, disc) in discs.iter().enumerate() {
            let disc_stem = if multi {
                format!("{out_stem} (Disc {})", i + 1)
            } else {
                out_stem.to_owned()
            };
            let cue_stem = disc
                .cue
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned());
            let tracks = crate::library::removal::cue_files(&disc.cue);
            let data = data_track(&disc.cue);
            ensure!(!tracks.is_empty(), "{} lists no track", disc.cue.display());
            if let (Some(patch), true) = (&disc.patch, disc.merged) {
                let name = format!("{disc_stem}.bin");
                let out = stage.join(&name);
                let size = crate::finder::install::patch_io::images_len(&tracks)?;
                let base = done;
                let progress = |d: u64, all: u64| {
                    let d = (d.min(all) * size).checked_div(all).unwrap_or(0);
                    ctl.progress(base + d, total);
                };
                let sub = Control {
                    stop: ctl.stop,
                    progress: Some(&progress),
                };
                if apply(patch, &tracks, &out, &sub)? == Verified::No {
                    verified = Verified::No;
                }
                let cue = stage.join(format!("{disc_stem}.cue"));
                match &disc.merged_cue {
                    Some(given) => write_cue(given, &cue, std::slice::from_ref(&name))?,
                    None => {
                        ensure!(
                            fs::metadata(&out)?.len() == size,
                            "the patch changes the image's size and its archive has no .cue"
                        );
                        write_merged_cue(&disc.cue, &cue, &name, &tracks)?;
                    }
                }
                done += size;
                continue;
            }
            let mut names = Vec::new();
            for (t, track) in tracks.iter().enumerate() {
                let size = fs::metadata(track)
                    .with_context(|| format!("missing track {}", track.display()))?
                    .len();
                let name = track_name(&disc_stem, cue_stem.as_deref(), track, t, tracks.len());
                let out = stage.join(&name);
                let base = done;
                let progress = |d: u64, all: u64| {
                    let d = (d.min(all) * size).checked_div(all).unwrap_or(0);
                    ctl.progress(base + d, total);
                };
                let sub = Control {
                    stop: ctl.stop,
                    progress: Some(&progress),
                };
                match &disc.patch {
                    Some(patch) if t == data => {
                        if apply(patch, std::slice::from_ref(track), &out, &sub)? == Verified::No {
                            verified = Verified::No;
                        }
                    }
                    _ => copy_file(track, &out, &sub)?,
                }
                done += size;
                names.push(name);
            }
            write_cue(&disc.cue, &stage.join(format!("{disc_stem}.cue")), &names)?;
            // The patch changes the data track, not the LibCrypt subchannel.
            let sbi = disc.cue.with_extension("sbi");
            if sbi.is_file() {
                let out = stage.join(format!("{disc_stem}.sbi"));
                fs::copy(&sbi, &out).with_context(|| format!("copying {}", sbi.display()))?;
            }
        }
        anyhow::Ok(verified)
    })();
    let verified = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
    };
    // Into place: `tmp` is in the destination folder, so these are renames.
    let dest = if multi {
        roms_dir.join(format!("{out_stem}.m3u"))
    } else {
        roms_dir.join(format!("{out_stem}.cue"))
    };
    if dest.exists() {
        remove_files(&dest);
        // RetroArch would restore the old game's state on every launch.
        retire_auto_states(states_dir, out_stem);
    }
    let moved = (|| {
        if multi {
            let hidden = roms_dir.join(format!(".{out_stem}"));
            let _ = fs::remove_dir_all(&hidden);
            fs::rename(&stage, &hidden)
                .with_context(|| format!("moving to {}", hidden.display()))?;
            write_m3u(&dest, &hidden, out_stem)?;
        } else {
            for e in fs::read_dir(&stage)?.flatten() {
                let to = roms_dir.join(e.file_name());
                fs::rename(e.path(), &to).with_context(|| format!("moving to {}", to.display()))?;
            }
            let _ = fs::remove_dir(&stage);
        }
        anyhow::Ok(())
    })();
    if let Err(e) = moved {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }
    if let Some(base_stem) = base_file.file_stem() {
        copy_images(roms_dir, &base_stem.to_string_lossy(), out_stem);
    }
    invalidate_list_cache(system, roms_dir);
    Ok((dest, verified))
}

/// The patched copy's name for track `index` of `count`. The disc's stem
/// takes the place of the original cue's, so "Game (Track 2).bin" becomes
/// "<stem> (Track 2).bin". A track named otherwise becomes "<stem> (Track N)".
fn track_name(
    stem: &str,
    cue_stem: Option<&str>,
    track: &Path,
    index: usize,
    count: usize,
) -> String {
    let file = track
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = track
        .extension()
        .map_or_else(|| "bin".to_owned(), |e| e.to_string_lossy().into_owned());
    if count == 1 {
        return format!("{stem}.{ext}");
    }
    match cue_stem.and_then(|c| file.strip_prefix(c)) {
        Some(rest) if rest.starts_with(' ') || rest.starts_with('.') => format!("{stem}{rest}"),
        _ => format!("{stem} (Track {}).{ext}", index + 1),
    }
}

/// Writes `cue` for its tracks merged in the one file `bin`: a single
/// `FILE` line, and each `INDEX` moved by the size of the tracks before its
/// own (2352-byte sectors, 75 per second).
fn write_merged_cue(cue: &Path, out: &Path, bin: &str, tracks: &[PathBuf]) -> anyhow::Result<()> {
    let text = fs::read(cue).with_context(|| format!("reading {}", cue.display()))?;
    let text = String::from_utf8_lossy(&text);
    let mut starts = Vec::with_capacity(tracks.len());
    let mut at = 0u64;
    for t in tracks {
        ensure!(
            at.is_multiple_of(2352),
            "{} is not made of 2352-byte sectors",
            t.display()
        );
        starts.push(at / 2352);
        at += fs::metadata(t)?.len();
    }
    let mut file = None::<usize>;
    let mut body = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if trimmed.starts_with("FILE ") {
            file = Some(file.map_or(0, |f| f + 1));
            if file == Some(0) {
                body.push_str(&format!("FILE \"{bin}\" BINARY\r\n"));
            }
        } else if let Some(rest) = trimmed.strip_prefix("INDEX ") {
            let (num, time) = rest.split_once(' ').context("bad INDEX line")?;
            let parts: Vec<u64> = time
                .trim()
                .split(':')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .context("bad INDEX time")?;
            let [m, sec, f] = parts[..] else {
                bail!("bad INDEX time")
            };
            let start = file
                .and_then(|i| starts.get(i))
                .context("INDEX before FILE")?;
            let frames = start + (m * 60 + sec) * 75 + f;
            body.push_str(&format!(
                "{indent}INDEX {num} {:02}:{:02}:{:02}\r\n",
                frames / 75 / 60,
                frames / 75 % 60,
                frames % 75
            ));
        } else {
            body.push_str(line);
            body.push_str("\r\n");
        }
    }
    fs::write(out, body).with_context(|| format!("writing {}", out.display()))
}

/// Writes a copy of `cue` whose `FILE` lines name `names`, in order.
fn write_cue(cue: &Path, out: &Path, names: &[String]) -> anyhow::Result<()> {
    let text = fs::read(cue).with_context(|| format!("reading {}", cue.display()))?;
    let text = String::from_utf8_lossy(&text);
    let mut names = names.iter();
    let mut body = String::with_capacity(text.len() + 64);
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("FILE ") {
            let indent = &line[..line.len() - trimmed.len()];
            let kind = match rest.strip_prefix('"') {
                Some(r) => r.split_once('"').map_or("", |(_, k)| k),
                None => rest.split_once(char::is_whitespace).map_or("", |(_, k)| k),
            };
            let name = names
                .next()
                .context("cue lists more files than it has tracks")?;
            let kind = kind.trim_end_matches(['\r', '\n']).trim();
            let eol = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            body.push_str(&format!("{indent}FILE \"{name}\" {kind}{eol}"));
        } else {
            body.push_str(line);
        }
    }
    fs::write(out, body).with_context(|| format!("writing {}", out.display()))
}

/// Deletes a game file and the files it pulls in: the tracks of a `.cue`,
/// the discs of an `.m3u` and their hidden folder.
fn remove_files(game: &Path) {
    let plan = crate::library::removal::delete_plan(game);
    for f in &plan.files {
        if let Err(e) = fs::remove_file(f) {
            tracing::warn!("removing {}: {e}", f.display());
        }
    }
    for d in &plan.dirs {
        let _ = fs::remove_dir(d);
    }
}

/// Copies every image of game `from` in `roms_dir` to game `to`.
fn copy_images(roms_dir: &Path, from: &str, to: &str) {
    let images = crate::finder::install::thumbs::all_images(roms_dir, from);
    for (img, dest) in images
        .iter()
        .zip(crate::finder::install::thumbs::all_images(roms_dir, to))
    {
        if img.is_file() {
            if let Some(dir) = dest.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::copy(img, dest);
        }
    }
}

/// Deletes every image of game `stem` in `roms_dir`.
fn remove_images(roms_dir: &Path, stem: &str) {
    for img in crate::finder::install::thumbs::all_images(roms_dir, stem) {
        let _ = fs::remove_file(img);
    }
}

/// Deletes the disc game whose `.cue` or `.m3u` is `game`, with its tracks
/// and images. Its saves and save states are kept.
pub fn remove_disc_game(system: &RomFolder, roms_dir: &Path, game: &Path) {
    remove_files(game);
    if let Some(stem) = game.file_stem() {
        remove_images(roms_dir, &stem.to_string_lossy());
    }
    invalidate_list_cache(system, roms_dir);
}

/// Renames the auto save states of game `stem` (`<core>/<stem>.state.auto`
/// and its `.png`) to `.state.auto.bak`, so RetroArch starts the game fresh.
/// Numbered save slots and `.srm` saves are left alone.
pub fn retire_auto_states(states_dir: &Path, stem: &str) {
    let Ok(cores) = fs::read_dir(states_dir) else {
        return;
    };
    for core in cores
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
    {
        for (from, to) in [
            (
                format!("{stem}.state.auto"),
                format!("{stem}.state.auto.bak"),
            ),
            (
                format!("{stem}.state.auto.png"),
                format!("{stem}.state.auto.bak.png"),
            ),
        ] {
            let from = core.path().join(from);
            if from.is_file()
                && let Err(e) = fs::rename(&from, core.path().join(to))
            {
                tracing::warn!("retiring {}: {e}", from.display());
            }
        }
    }
}

/// Deletes game file `rom` and its images from `roms_dir`. Its saves and save
/// states are kept.
pub fn remove_game(system: &RomFolder, roms_dir: &Path, rom: &Path) -> anyhow::Result<()> {
    fs::remove_file(rom).with_context(|| format!("removing {}", rom.display()))?;
    if let Some(stem) = rom.file_stem() {
        remove_images(roms_dir, &stem.to_string_lossy());
    }
    invalidate_list_cache(system, roms_dir);
    Ok(())
}

/// Extracts the largest file of a zip (the ROM) into `dir`.
fn extract_largest(zip_path: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let file = File::open(zip_path).with_context(|| format!("opening {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("reading zip")?;
    let mut best: Option<(u64, usize)> = None;
    for i in 0..archive.len() {
        let e = archive.by_index_raw(i)?;
        if !e.is_dir() && best.is_none_or(|(size, _)| e.size() > size) {
            best = Some((e.size(), i));
        }
    }
    let (_, i) = best.context("empty zip")?;
    let mut entry = archive.by_index(i)?;
    let name = entry
        .enclosed_name()
        .and_then(|p| p.file_name().map(ToOwned::to_owned))
        .context("unsafe path in zip")?;
    let dest = dir.join(name);
    let mut out = File::create(&dest).with_context(|| format!("creating {}", dest.display()))?;
    io::copy(&mut entry, &mut out).with_context(|| format!("extracting {}", dest.display()))?;
    Ok(dest)
}

/// Writes Onion's per-game core override, unless the user already chose one.
fn set_game_core(roms_dir: &Path, stem: &str, core: &str) -> anyhow::Result<()> {
    let dir = roms_dir.join(".game_config");
    let cfg = dir.join(format!("{stem}.cfg"));
    if cfg.exists() {
        return Ok(());
    }
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::write(&cfg, format!("core = \"{core}\"\n"))
        .with_context(|| format!("writing {}", cfg.display()))
}

/// Extracts the disc zip `zip_path` into `stage`, then renames its files
/// into place: the ROM folder, or `.<Base>/` for a disc of a multi-disc
/// game, where other discs may be already.
fn install_disc(
    roms_dir: &Path,
    zip_path: &Path,
    stage: &Path,
    stem: &str,
) -> anyhow::Result<PathBuf> {
    let written = extract(zip_path, stage)?;
    let base = multi_disc_base(stem);
    let into = match &base {
        Some(base) => roms_dir.join(format!(".{base}")),
        None => roms_dir.to_path_buf(),
    };
    fs::create_dir_all(&into).with_context(|| format!("creating {}", into.display()))?;
    let mut moved = Vec::new();
    for f in &written {
        let to = into.join(f.file_name().unwrap_or_default());
        fs::rename(f, &to).with_context(|| format!("moving to {}", to.display()))?;
        moved.push(to);
    }
    match base {
        // Straight into the ROM folder: the `.cue` is the game Onion lists
        // and the `.bin` tracks next to it are not in the PS `extlist`.
        None => {
            let cue = moved
                .iter()
                .find(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue")));
            Ok(cue
                .or(moved.first())
                .cloned()
                .unwrap_or_else(|| roms_dir.to_owned()))
        }
        Some(base) => {
            let m3u = roms_dir.join(format!("{base}.m3u"));
            write_m3u(&m3u, &into, &base)?;
            Ok(m3u)
        }
    }
}

/// Lists every disc (`.cue`) found in `.<base>/`, in name order.
fn write_m3u(m3u: &Path, discs_dir: &Path, base: &str) -> anyhow::Result<()> {
    let mut cues: Vec<String> = fs::read_dir(discs_dir)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_lowercase().ends_with(".cue"))
        .collect();
    if cues.is_empty() {
        bail!("no .cue file in {}", discs_dir.display());
    }
    cues.sort();
    let body: String = cues.iter().map(|c| format!(".{base}/{c}\n")).collect();
    fs::write(m3u, body).with_context(|| format!("writing {}", m3u.display()))
}

/// Extracts the zip into `dir` and returns the files written; on failure
/// removes them.
fn extract(zip_path: &Path, dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let file = File::open(zip_path).with_context(|| format!("opening {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("reading zip")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut written = Vec::new();
    let result = (|| -> anyhow::Result<()> {
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let Some(rel) = entry.enclosed_name() else {
                bail!("unsafe path in zip entry {i}")
            };
            let Some(file_name) = rel.file_name() else {
                continue;
            };
            let dest = dir.join(file_name);
            written.push(dest.clone());
            let mut out =
                File::create(&dest).with_context(|| format!("creating {}", dest.display()))?;
            io::copy(&mut entry, &mut out)
                .with_context(|| format!("extracting {}", dest.display()))?;
        }
        Ok(())
    })();
    if result.is_err() {
        for f in &written {
            let _ = fs::remove_file(f);
        }
        let _ = fs::remove_dir(dir); // only succeeds if empty
    }
    result.map(|()| written)
}

#[cfg(test)]
mod tests {
    use crate::finder::model::roms::{find_disc_game, find_game_file};
    use std::io::Write;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        /// A new empty folder. The counter keeps two tests with the same
        /// tag apart, because the tests of one run share the process id.
        fn new(tag: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p =
                std::env::temp_dir().join(format!("kiln-finder-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).expect("temp dir");
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn patched_copy_is_installed_next_to_the_base() {
        let t = TempDir::new("patched");
        let roms = t.0.join("Roms/GBA");
        fs::create_dir_all(roms.join("Imgs")).unwrap();
        let base = roms.join("Game (USA).zip");
        make_zip(
            &base,
            &[("Game (USA).gba", b"ROMDATA"), ("readme.txt", b"x")],
        );
        fs::write(roms.join("Imgs/Game (USA).png"), b"png").unwrap();
        let system = RomFolder::by_id("GBA").unwrap();
        assert_eq!(find_game_file(&roms, "game (usa)"), Some(base.clone()));
        let (dest, ()) = install_patched(
            system,
            &roms,
            &base,
            &t.0.join("tmp"),
            &t.0.join("states"),
            "Game (USA) [Hack v1]",
            |rom, out| {
                let mut data = fs::read(rom)?;
                data[0] = b'H';
                fs::write(out, data)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(dest, roms.join("Game (USA) [Hack v1].gba"));
        assert_eq!(fs::read(&dest).unwrap(), b"HOMDATA");
        assert!(roms.join("Imgs/Game (USA) [Hack v1].png").is_file());
        assert_eq!(
            fs::read_dir(t.0.join("tmp")).unwrap().count(),
            0,
            "tmp is cleaned up"
        );
    }

    /// A PPF 3 that writes `data` at `offset`, without checks.
    fn ppf(offset: u64, data: &[u8]) -> Vec<u8> {
        let mut p = b"PPF30\x02".to_vec();
        p.extend_from_slice(&[b' '; 50]);
        p.extend_from_slice(&[0, 0, 0, 0]);
        p.extend_from_slice(&offset.to_le_bytes());
        p.push(data.len() as u8);
        p.extend_from_slice(data);
        p
    }

    #[test]
    fn patched_disc_copies_every_track() {
        let t = TempDir::new("disc-patch");
        let roms = t.0.join("Roms/PS");
        fs::create_dir_all(roms.join("Imgs")).unwrap();
        fs::write(
            roms.join("G (USA).cue"),
            "FILE \"G (USA) (Track 1).bin\" BINARY\r\n  TRACK 01 MODE2/2352\r\n\
             FILE \"G (USA) (Track 2).bin\" BINARY\r\n  TRACK 02 AUDIO\r\n",
        )
        .unwrap();
        fs::write(roms.join("G (USA) (Track 1).bin"), b"DATA TRACK").unwrap();
        fs::write(roms.join("G (USA) (Track 2).bin"), b"audio").unwrap();
        fs::write(roms.join("Imgs/G (USA).png"), b"png").unwrap();
        let (file, cues) = find_disc_game(&roms, "g (usa)").unwrap();
        assert_eq!(file, roms.join("G (USA).cue"));
        let patch = t.0.join("p.ppf");
        fs::write(&patch, ppf(0, b"HACK")).unwrap();
        assert_eq!(choose_disc(&patch, &cues, None).unwrap().disc, 0);
        let discs = [DiscPatch {
            cue: cues[0].clone(),
            patch: Some(patch),
            ..DiscPatch::default()
        }];
        let psx = RomFolder::by_id("PS").unwrap();
        let (dest, verified) = install_patched_disc(
            psx,
            &roms,
            &file,
            &discs,
            &t.0.join("tmp"),
            &t.0.join("states"),
            "G (USA) [Hack]",
            &Control::default(),
            crate::finder::install::patch::apply_to_image,
        )
        .unwrap();
        assert_eq!(verified, Verified::No);
        assert_eq!(dest, roms.join("G (USA) [Hack].cue"));
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            "FILE \"G (USA) [Hack] (Track 1).bin\" BINARY\r\n  TRACK 01 MODE2/2352\r\n\
             FILE \"G (USA) [Hack] (Track 2).bin\" BINARY\r\n  TRACK 02 AUDIO\r\n"
        );
        assert_eq!(
            fs::read(roms.join("G (USA) [Hack] (Track 1).bin")).unwrap(),
            b"HACK TRACK"
        );
        assert_eq!(
            fs::read(roms.join("G (USA) [Hack] (Track 2).bin")).unwrap(),
            b"audio"
        );
        assert_eq!(
            fs::read(roms.join("G (USA) (Track 1).bin")).unwrap(),
            b"DATA TRACK"
        );
        assert!(roms.join("Imgs/G (USA) [Hack].png").is_file());
        assert_eq!(
            fs::read_dir(t.0.join("tmp")).unwrap().count(),
            0,
            "tmp is cleaned up"
        );
        let p = Presence::scan(&roms);
        assert!(p.contains("G (USA) [Hack]") && !p.contains("G (USA) [Hack] (Track 2)"));

        // Deleting the hack leaves the original whole.
        remove_disc_game(psx, &roms, &dest);
        assert!(!roms.join("G (USA) [Hack] (Track 2).bin").exists());
        assert!(roms.join("G (USA) (Track 2).bin").is_file());
        assert!(roms.join("Imgs/G (USA).png").is_file());
    }

    #[test]
    fn patched_multi_disc_game_gets_its_m3u() {
        let t = TempDir::new("multi-patch");
        let roms = t.0.join("Roms/PS");
        let hidden = roms.join(".G (USA)");
        fs::create_dir_all(&hidden).unwrap();
        for d in 1..=2 {
            fs::write(
                hidden.join(format!("G (USA) (Disc {d}).cue")),
                format!("FILE \"G (USA) (Disc {d}).bin\" BINARY\n  TRACK 01 MODE2/2352\n"),
            )
            .unwrap();
            fs::write(
                hidden.join(format!("G (USA) (Disc {d}).bin")),
                format!("disc{d}"),
            )
            .unwrap();
        }
        fs::write(hidden.join("G (USA) (Disc 2).sbi"), b"SBI\0").unwrap();
        fs::write(
            roms.join("G (USA).m3u"),
            ".G (USA)/G (USA) (Disc 1).cue\n.G (USA)/G (USA) (Disc 2).cue\n",
        )
        .unwrap();
        let (file, cues) = find_disc_game(&roms, "G (USA)").unwrap();
        assert_eq!(file, roms.join("G (USA).m3u"));
        assert_eq!(cues.len(), 2);
        let patch = t.0.join("p.ppf");
        fs::write(&patch, ppf(0, b"D")).unwrap();
        // Only disc 2 is patched; disc 1 is copied.
        let discs = [
            DiscPatch {
                cue: cues[0].clone(),
                patch: None,
                ..DiscPatch::default()
            },
            DiscPatch {
                cue: cues[1].clone(),
                patch: Some(patch),
                ..DiscPatch::default()
            },
        ];
        let psx = RomFolder::by_id("PS").unwrap();
        let (dest, _) = install_patched_disc(
            psx,
            &roms,
            &file,
            &discs,
            &t.0.join("tmp"),
            &t.0.join("states"),
            "G (USA) [T]",
            &Control::default(),
            crate::finder::install::patch::apply_to_image,
        )
        .unwrap();
        assert_eq!(dest, roms.join("G (USA) [T].m3u"));
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            ".G (USA) [T]/G (USA) [T] (Disc 1).cue\n.G (USA) [T]/G (USA) [T] (Disc 2).cue\n"
        );
        let out = roms.join(".G (USA) [T]");
        assert_eq!(
            fs::read(out.join("G (USA) [T] (Disc 1).bin")).unwrap(),
            b"disc1"
        );
        assert_eq!(
            fs::read(out.join("G (USA) [T] (Disc 2).bin")).unwrap(),
            b"Disc2"
        );
        assert_eq!(
            fs::read_to_string(out.join("G (USA) [T] (Disc 2).cue")).unwrap(),
            "FILE \"G (USA) [T] (Disc 2).bin\" BINARY\n  TRACK 01 MODE2/2352\n"
        );
        assert_eq!(
            fs::read(out.join("G (USA) [T] (Disc 2).sbi")).unwrap(),
            b"SBI\0",
            "the LibCrypt file follows its disc"
        );
        assert!(!out.join("G (USA) [T] (Disc 1).sbi").exists());
    }

    #[test]
    fn a_stopped_disc_patch_leaves_nothing() {
        let t = TempDir::new("disc-stop");
        let roms = t.0.join("Roms/PS");
        fs::create_dir_all(&roms).unwrap();
        fs::write(roms.join("G.cue"), "FILE \"G.bin\" BINARY\n").unwrap();
        fs::write(roms.join("G.bin"), vec![1u8; 3 << 20]).unwrap();
        let (file, cues) = find_disc_game(&roms, "G").unwrap();
        let stop = std::sync::atomic::AtomicBool::new(true);
        let ctl = Control {
            stop: Some(&stop),
            progress: None,
        };
        let discs = [DiscPatch {
            cue: cues[0].clone(),
            patch: None,
            ..DiscPatch::default()
        }];
        let err = install_patched_disc(
            RomFolder::by_id("PS").unwrap(),
            &roms,
            &file,
            &discs,
            &t.0.join("tmp"),
            &t.0.join("states"),
            "G [H]",
            &ctl,
            crate::finder::install::patch::apply_to_image,
        )
        .unwrap_err();
        assert!(err.is::<crate::finder::transport::Stopped>());
        assert!(!roms.join("G [H].cue").exists() && !roms.join("G [H].bin").exists());
        assert_eq!(fs::read_dir(t.0.join("tmp")).unwrap().count(), 0);
    }

    #[test]
    fn a_checked_patch_finds_its_disc() {
        let t = TempDir::new("choose");
        let image = |d: u8| -> Vec<u8> { (0..0xA000u32).map(|i| (i as u8) ^ d).collect() };
        let mut cues = Vec::new();
        for d in 1..=2u8 {
            let cue = t.0.join(format!("G (Disc {d}).cue"));
            fs::write(&cue, format!("FILE \"G (Disc {d}).bin\" BINARY\n")).unwrap();
            fs::write(t.0.join(format!("G (Disc {d}).bin")), image(d)).unwrap();
            cues.push(cue);
        }
        // PPF 2: image size and the 1024 bytes at 0x9320 of disc 2.
        let mut p = b"PPF20\x01".to_vec();
        p.extend_from_slice(&[b' '; 50]);
        p.extend_from_slice(&0xA000u32.to_le_bytes());
        p.extend_from_slice(&image(2)[0x9320..0x9720]);
        let patch = t.0.join("p.ppf");
        fs::write(&patch, p).unwrap();
        assert_eq!(choose_disc(&patch, &cues, None).unwrap().disc, 1);
        assert_eq!(
            choose_disc(&patch, &cues, Some(0)).unwrap().disc,
            1,
            "the patch knows better"
        );
        assert_eq!(choose_disc(&patch, &cues, Some(1)).unwrap().disc, 1);

        let unchecked = t.0.join("u.ppf");
        fs::write(&unchecked, ppf(0, b"x")).unwrap();
        assert_eq!(choose_disc(&unchecked, &cues, Some(0)).unwrap().disc, 0);
        assert!(
            choose_disc(&unchecked, &cues, None).is_err(),
            "nothing tells"
        );
    }

    #[test]
    fn pc_engine_cd_data_track_is_the_second() {
        let t = TempDir::new("pcecd");
        let roms = t.0.join("Roms/PCECD");
        fs::create_dir_all(&roms).unwrap();
        fs::write(
            roms.join("G (Japan).cue"),
            "FILE \"G (Japan) (Track 01).bin\" BINARY\n  TRACK 01 AUDIO\n\
             FILE \"G (Japan) (Track 02).bin\" BINARY\n  TRACK 02 MODE1/2352\n\
             FILE \"G (Japan) (Track 03).bin\" BINARY\n  TRACK 03 AUDIO\n",
        )
        .unwrap();
        for (n, data) in [(1, "audio1"), (2, "DATA"), (3, "audio3")] {
            fs::write(roms.join(format!("G (Japan) (Track 0{n}).bin")), data).unwrap();
        }
        let (file, cues) = find_disc_game(&roms, "G (Japan)").unwrap();
        assert_eq!(data_track(&cues[0]), 1);
        let patch = t.0.join("p.ppf");
        fs::write(&patch, ppf(0, b"HACK")).unwrap();
        let discs = [DiscPatch {
            cue: cues[0].clone(),
            patch: Some(patch),
            ..DiscPatch::default()
        }];
        install_patched_disc(
            RomFolder::by_id("PCECD").unwrap(),
            &roms,
            &file,
            &discs,
            &t.0.join("tmp"),
            &t.0.join("states"),
            "G (Japan) [T]",
            &Control::default(),
            crate::finder::install::patch::apply_to_image,
        )
        .unwrap();
        assert_eq!(
            fs::read(roms.join("G (Japan) [T] (Track 01).bin")).unwrap(),
            b"audio1"
        );
        assert_eq!(
            fs::read(roms.join("G (Japan) [T] (Track 02).bin")).unwrap(),
            b"HACK"
        );
    }

    #[test]
    fn a_patch_for_the_merged_image_gives_one_bin() {
        let t = TempDir::new("merged");
        let roms = t.0.join("Roms/PCECD");
        fs::create_dir_all(&roms).unwrap();
        fs::write(
            roms.join("G (Japan).cue"),
            "FILE \"G (Japan) (Track 01).bin\" BINARY\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n\
             FILE \"G (Japan) (Track 02).bin\" BINARY\r\n  TRACK 02 MODE1/2352\r\n    INDEX 00 00:00:00\r\n    INDEX 01 00:02:00\r\n",
        )
        .unwrap();
        // 76 sectors of audio (1 s 1 frame), then a data track.
        fs::write(roms.join("G (Japan) (Track 01).bin"), vec![1u8; 76 * 2352]).unwrap();
        fs::write(roms.join("G (Japan) (Track 02).bin"), vec![2u8; 4 * 2352]).unwrap();
        let (file, cues) = find_disc_game(&roms, "G (Japan)").unwrap();
        // A PPF that writes past track 2's size: made for the merged image.
        let patch = t.0.join("p.ppf");
        fs::write(&patch, ppf(76 * 2352 + 3 * 2352, b"HACK")).unwrap();
        let target = choose_disc(&patch, &cues, None).unwrap();
        assert_eq!(
            target,
            Target {
                disc: 0,
                merged: true
            }
        );
        let psx = RomFolder::by_id("PCECD").unwrap();
        let install = |stem: &str, merged_cue: Option<PathBuf>| {
            let discs = [DiscPatch {
                cue: cues[0].clone(),
                patch: Some(patch.clone()),
                merged: true,
                merged_cue,
            }];
            install_patched_disc(
                psx,
                &roms,
                &file,
                &discs,
                &t.0.join("tmp"),
                &t.0.join("states"),
                stem,
                &Control::default(),
                crate::finder::install::patch::apply_to_image,
            )
            .unwrap()
        };
        let (dest, _) = install("G (Japan) [T]", None);
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            "FILE \"G (Japan) [T].bin\" BINARY\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n\
             \x20 TRACK 02 MODE1/2352\r\n    INDEX 00 00:01:01\r\n    INDEX 01 00:03:01\r\n"
        );
        let bin = fs::read(roms.join("G (Japan) [T].bin")).unwrap();
        assert_eq!(bin.len(), 80 * 2352);
        assert_eq!(&bin[79 * 2352..79 * 2352 + 4], b"HACK");
        assert!(!roms.join("G (Japan) [T] (Track 01).bin").exists());

        let given = t.0.join("given.cue");
        fs::write(&given, "FILE \"Whatever.bin\" BINARY\n  TRACK 01 AUDIO\n").unwrap();
        let (dest, _) = install("G (Japan) [U]", Some(given));
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            "FILE \"G (Japan) [U].bin\" BINARY\n  TRACK 01 AUDIO\n"
        );
    }

    #[test]
    fn chd_copies_cannot_be_patched() {
        let t = TempDir::new("chd");
        fs::write(t.0.join("G (USA).chd"), b"").unwrap();
        let err = find_disc_game(&t.0, "G (USA)").unwrap_err();
        assert!(err.to_string().contains(".bin/.cue"), "{err}");
        assert!(find_disc_game(&t.0, "Other").is_err());
    }

    #[test]
    fn replacing_retires_only_auto_states() {
        let t = TempDir::new("states");
        let core = t.0.join("states/Supafaust");
        fs::create_dir_all(&core).unwrap();
        for f in [
            "G [H].state.auto",
            "G [H].state.auto.png",
            "G [H].state1",
            "G [H].srm",
            "Other.state.auto",
        ] {
            fs::write(core.join(f), b"x").unwrap();
        }
        retire_auto_states(&t.0.join("states"), "G [H]");
        let mut names: Vec<String> = fs::read_dir(&core)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "G [H].srm",
                "G [H].state.auto.bak",
                "G [H].state.auto.bak.png",
                "G [H].state1",
                "Other.state.auto"
            ]
        );
    }

    #[test]
    fn removing_a_game_keeps_other_files() {
        let t = TempDir::new("remove");
        let roms = t.0.join("Roms/GBA");
        fs::create_dir_all(roms.join("Imgs")).unwrap();
        fs::write(roms.join("Game (USA).zip"), b"z").unwrap();
        fs::write(roms.join("Imgs/Game (USA).png"), b"p").unwrap();
        fs::write(roms.join("Game (USA) [Hack].gba"), b"g").unwrap();
        fs::write(roms.join("Imgs/Game (USA) [Hack].png"), b"p").unwrap();
        let system = RomFolder::by_id("GBA").unwrap();
        remove_game(system, &roms, &roms.join("Game (USA).zip")).unwrap();
        assert!(!roms.join("Game (USA).zip").exists());
        assert!(!roms.join("Imgs/Game (USA).png").exists());
        assert!(roms.join("Game (USA) [Hack].gba").exists());
        assert!(roms.join("Imgs/Game (USA) [Hack].png").exists());
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).expect("zip file"));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            w.start_file(*name, opts).expect("zip entry");
            w.write_all(data).expect("zip data");
        }
        w.finish().expect("zip finish");
    }

    #[test]
    fn multi_disc_base_drops_the_disc_tag_only() {
        assert_eq!(
            multi_disc_base("Final Fantasy VII (USA) (Disc 2)").as_deref(),
            Some("Final Fantasy VII (USA)")
        );
        assert_eq!(
            multi_disc_base("Metal Gear Solid (USA) (Disc 1) (Rev 1)").as_deref(),
            Some("Metal Gear Solid (USA) (Rev 1)")
        );
        assert_eq!(multi_disc_base("Crash Bandicoot (USA)"), None);
    }

    #[test]
    fn a_chd_goes_to_its_set_folder_and_counts_by_path() {
        let t = TempDir::new("chd-set");
        let naomi = RomFolder::by_id("NAOMI").expect("NAOMI");
        let part = t.0.join("part");
        fs::write(&part, b"disk").expect("part");
        let roms = t.0.join("Roms/NAOMI");
        let dest = install(
            Some(naomi),
            &roms,
            &part,
            &roms.join(".kiln-1"),
            "azumanga/gdl-0018.chd",
            Install::Keep,
            None,
        )
        .expect("installs");
        assert_eq!(dest, roms.join("azumanga/gdl-0018.chd"));
        let p = Presence::scan(&roms);
        assert!(p.contains("azumanga/gdl-0018.chd"));
        assert!(!p.contains("azumanga"), "the zip is not there yet");
        fs::write(roms.join("azumanga.zip"), b"").expect("zip");
        fs::create_dir(roms.join("Games")).expect("folder");
        fs::write(roms.join("Games/x.zip"), b"").expect("zip");
        let p = Presence::scan(&roms);
        assert!(p.contains("azumanga") && p.contains("Games"));
    }

    #[test]
    fn presence_sees_files_folders_and_hidden_discs() {
        let t = TempDir::new("presence");
        fs::write(t.0.join("Tetris (World).gb"), b"").expect("rom");
        fs::write(t.0.join("GB_cache6.db"), b"").expect("cache");
        fs::create_dir(t.0.join("Imgs")).expect("imgs");
        fs::create_dir(t.0.join("Crash (USA)")).expect("disc dir");
        fs::write(t.0.join("Tekken (USA).cue"), b"").expect("cue");
        fs::write(t.0.join("Tekken (USA) (Track 1).bin"), b"").expect("track");
        fs::write(t.0.join("Tekken (USA) (Track 2).bin"), b"").expect("track");
        fs::write(t.0.join("MediEvil (Europe).cue"), b"").expect("cue");
        fs::write(t.0.join("MediEvil (Europe).sbi"), b"").expect("sbi");
        fs::write(t.0.join("Stray (Europe).sbi"), b"").expect("sbi");
        fs::create_dir(t.0.join(".FF7 (USA)")).expect("hidden dir");
        fs::write(t.0.join(".FF7 (USA)/FF7 (USA) (Disc 1).cue"), b"").expect("cue");
        let p = Presence::scan(&t.0);
        assert!(
            p.contains("tetris (world)"),
            "zip stem matches an unzipped ROM"
        );
        assert!(p.contains("Crash (USA)"));
        assert!(p.contains("FF7 (USA) (Disc 1)"));
        assert!(!p.contains("FF7 (USA) (Disc 2)"));
        assert!(p.contains("Tekken (USA)"));
        assert!(!p.contains("Imgs") && !p.contains("GB_cache6"));
        assert!(
            !p.contains("Tekken (USA) (Track 1)"),
            "a cue's tracks are not games"
        );
        assert!(p.contains("MediEvil (Europe)"));
        assert!(
            p.contains("Stray (Europe)"),
            "an .sbi with no .cue is a file like any other"
        );
        let games: Vec<String> = games_in(&t.0, None, false)
            .into_iter()
            .map(|(stem, path)| format!("{stem}|{}", path.file_name().unwrap().to_string_lossy()))
            .collect();
        assert!(games.contains(&"MediEvil (Europe)|MediEvil (Europe).cue".to_owned()));
        assert!(!games.iter().any(|g| g.ends_with("MediEvil (Europe).sbi")));
    }

    #[test]
    fn cartridge_install_moves_the_zip_and_drops_the_list_cache() {
        let t = TempDir::new("cart");
        let roms = t.0.join("GB");
        fs::create_dir_all(&roms).expect("roms");
        fs::write(roms.join("GB_cache6.db"), b"").expect("cache");
        let part = t.0.join("x.part");
        fs::write(&part, b"zip").expect("part");
        let gb = RomFolder::by_id("GB").expect("GB");
        let dest = install(
            Some(gb),
            &roms,
            &part,
            &roms.join(".kiln-1"),
            "Tetris (World).zip",
            Install::Keep,
            None,
        )
        .expect("installs");
        assert_eq!(dest, roms.join("Tetris (World).zip"));
        assert!(dest.is_file() && !part.exists());
        assert!(!roms.join("GB_cache6.db").exists());
    }

    #[test]
    fn disc_install_extracts_and_builds_m3u_for_multi_disc_games() {
        let t = TempDir::new("disc");
        let roms = t.0.join("PS");
        let psx = RomFolder::by_id("PS").expect("PSX");
        for disc in 1..=2 {
            let part = t.0.join(format!("d{disc}.part"));
            let stem = format!("Game (USA) (Disc {disc})");
            let cue = format!("{stem}.cue");
            let bin = format!("{stem}.bin");
            make_zip(&part, &[(&cue, b"FILE"), (&bin, b"data")]);
            install(
                Some(psx),
                &roms,
                &part,
                &roms.join(".kiln-1"),
                &format!("{stem}.zip"),
                Install::Extract,
                None,
            )
            .expect("installs");
            assert!(!part.exists());
        }
        let m3u = fs::read_to_string(roms.join("Game (USA).m3u")).expect("m3u");
        assert_eq!(
            m3u,
            ".Game (USA)/Game (USA) (Disc 1).cue\n.Game (USA)/Game (USA) (Disc 2).cue\n"
        );
        assert!(roms.join(".Game (USA)/Game (USA) (Disc 2).bin").is_file());
        assert!(!roms.join(".kiln-1").exists(), "the stage is gone");

        let part = t.0.join("single.part");
        make_zip(
            &part,
            &[("Solo (Japan).cue", b"FILE"), ("Solo (Japan).bin", b"data")],
        );
        let cue = install(
            Some(psx),
            &roms,
            &part,
            &roms.join(".kiln-1"),
            "Solo (Japan).zip",
            Install::Extract,
            None,
        )
        .expect("installs");
        assert_eq!(
            cue,
            roms.join("Solo (Japan).cue"),
            "single discs need no folder"
        );
        assert!(roms.join("Solo (Japan).bin").is_file());
    }

    #[test]
    fn a_zip_extracts_into_a_folder_that_is_not_a_rom_folder() {
        let t = TempDir::new("plain");
        let dir = t.0.join("BIOS");
        let part = dir.join(".kiln-7.part");
        fs::create_dir_all(&dir).unwrap();
        make_zip(&part, &[("scph1001.bin", b"bios"), ("sub/notes.txt", b"x")]);
        let stage = dir.join(".kiln-7");
        let at = install(
            None,
            &dir,
            &part,
            &stage,
            "bios.zip",
            Install::Extract,
            None,
        )
        .unwrap();
        assert_eq!(at, dir);
        assert_eq!(fs::read(dir.join("scph1001.bin")).unwrap(), b"bios");
        assert!(dir.join("notes.txt").is_file());
        assert!(!part.exists() && !stage.exists());
    }

    // Onion only: the RG35XXSP sets no per-game core.
    #[cfg(feature = "miyoo")]
    #[test]
    fn arcade_install_sets_the_fbneo_core_once() {
        const FBNEO: Option<&str> = Some("fbneo_libretro");
        let t = TempDir::new("arcade");
        let roms = t.0.join("ARCADE");
        let arcade = RomFolder::by_id("ARCADE").expect("ARCADE");
        let part = t.0.join("a.part");
        fs::write(&part, b"zip").expect("part");
        install(
            Some(arcade),
            &roms,
            &part,
            &roms.join(".kiln-1"),
            "mslug.zip",
            Install::Keep,
            FBNEO,
        )
        .expect("installs");
        let cfg = roms.join(".game_config/mslug.cfg");
        assert_eq!(
            fs::read_to_string(&cfg).expect("cfg"),
            "core = \"fbneo_libretro\"\n"
        );

        fs::write(&cfg, "core = \"mame2003_plus_libretro\"\n").expect("user choice");
        fs::write(&part, b"zip").expect("part");
        install(
            Some(arcade),
            &roms,
            &part,
            &roms.join(".kiln-1"),
            "mslug.zip",
            Install::Keep,
            FBNEO,
        )
        .expect("reinstalls");
        assert!(
            fs::read_to_string(&cfg).expect("cfg").contains("mame2003"),
            "a user's choice is kept"
        );
    }

    #[test]
    fn installed_stem_is_what_onion_lists() {
        let gb = RomFolder::by_id("GB").expect("GB");
        let psx = RomFolder::by_id("PS").expect("PSX");
        assert_eq!(
            installed_stem(gb, "Dr. Mario (World).zip"),
            "Dr. Mario (World)"
        );
        assert_eq!(installed_stem(psx, "Solo (Japan).zip"), "Solo (Japan)");
        assert_eq!(
            installed_stem(psx, "Game (USA) (Disc 2).zip"),
            "Game (USA)",
            "multi-disc games are listed by their .m3u"
        );
    }

    #[test]
    fn games_without_image_skips_pictured_and_non_games() {
        let t = TempDir::new("noimg");
        for f in [
            "A (USA).zip",
            "B (USA).zip",
            "GB_cache6.db",
            "Game (USA).m3u",
            "Solo (Japan).cue",
            "Solo (Japan) (Track 1).bin",
            "Solo (Japan) (Track 2).bin",
        ] {
            fs::write(t.0.join(f), b"").expect("file");
        }
        fs::create_dir_all(t.0.join("Imgs")).expect("imgs");
        fs::write(t.0.join("Imgs/B (USA).png"), b"").expect("png");
        fs::create_dir_all(t.0.join(".Game (USA)")).expect("hidden");
        fs::create_dir_all(t.0.join("Dr. Disc (Japan)")).expect("disc dir");
        fs::create_dir_all(t.0.join(".game_config")).expect("cfg dir");
        assert_eq!(
            games_without_image(&t.0, None, true, &[ArtKind::Boxart]),
            ["A (USA)", "Dr. Disc (Japan)", "Game (USA)", "Solo (Japan)"],
            "a cue's tracks are not games"
        );
        assert_eq!(
            games_without_image(&t.0, None, false, &[ArtKind::Boxart]),
            ["A (USA)", "Game (USA)", "Solo (Japan)"],
            "folders are not games on cartridge systems"
        );
        let both = [ArtKind::Boxart, ArtKind::Snap];
        assert!(
            games_without_image(&t.0, None, false, &both).contains(&"B (USA)".to_owned()),
            "a game with box art but no screenshot lacks an image"
        );
        fs::create_dir_all(t.0.join("Imgs/Snaps")).expect("snaps");
        fs::write(t.0.join("Imgs/Snaps/B (USA).png"), b"").expect("png");
        assert!(!games_without_image(&t.0, None, false, &both).contains(&"B (USA)".to_owned()));
    }

    #[test]
    fn games_without_image_follows_the_emulator_extensions() {
        let t = TempDir::new("extlist");
        for f in [
            "Loose (USA).cue",
            "Loose (USA) (Track 1).bin",
            "Loose (USA) (Track 2).bin",
            "Loose (USA).ccd",
            "readme.txt",
        ] {
            fs::write(t.0.join(f), b"").expect("file");
        }
        let psx: Vec<String> = ["iso", "cue", "pbp", "m3u", "ccd", "chd"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            games_without_image(&t.0, Some(&psx), true, &[ArtKind::Boxart]),
            ["Loose (USA)"]
        );
    }

    #[test]
    fn free_bytes_reports_something_for_tmp() {
        assert!(free_bytes(&std::env::temp_dir()).expect("statvfs") > 0);
    }
}
