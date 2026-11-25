//! Catalogue of ROM hacks and translations, and reading the patch files
//! out of a downloaded patch archive.
//!
//! Each `[[patches]]` table of a ROM folder's `.kiln.toml` names a
//! resource of patches and, in `catalogue`, a TSV file of the folder
//! (`.kiln-patches.tsv`, from `tools/gen-patches.py`) that maps each patch
//! to its base game and to its entry in the resource. Its columns are
//! those of the old global `patches.tsv` without the system column.
//!
//! Each entry names its base ROM by its No-Intro name, which is also the
//! stem of the game's file in the sources' sets. A disc game is named by its
//! Redump name, or for a multi-disc game by that name without "(Disc N)"
//! (its `.m3u`), and lists its discs.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context, bail};

use crate::finder::install::patch::Format;
use crate::finder::model::jobs::DiscFile;
use crate::finder::model::paths::Paths;
use crate::finder::model::sources::PatchSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PatchKind {
    Hack,
    Translation,
}

/// Format of the archive a patch is distributed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    SevenZip,
    Rar,
    /// A bare patch file.
    Raw,
}

impl ArchiveKind {
    /// From the patch's extension (without the dot).
    fn of_ext(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            "zip" => Self::Zip,
            "7z" => Self::SevenZip,
            "rar" => Self::Rar,
            _ => Self::Raw,
        }
    }
}

/// A disc of the game a disc patch is for, from Redump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disc {
    /// Redump name of the disc ("Game (USA) (Disc 1)").
    pub name: &'static str,
    /// File of its data track, the one patches change.
    pub track: &'static str,
    pub crc32: Option<u32>,
    pub size: u64,
}

#[derive(Debug)]
pub struct Patch {
    pub kind: PatchKind,
    /// romhacking.net id (unique per kind).
    pub id: u32,
    /// [`RomFolder::id`](crate::systems::folders::RomFolder::id).
    pub system: &'static str,
    /// [`Source::id`](crate::finder::model::sources::Source::id) of the folder's
    /// `[[patches]]` table that has the patch.
    pub source: &'static str,
    /// Hack title, or the game's title for translations.
    pub title: &'static str,
    pub version: &'static str,
    /// Hack category ("Improvement") or translation status ("Fully Playable").
    pub info: &'static str,
    /// Translation language.
    pub lang: &'static str,
    /// No-Intro name of the base ROM.
    pub base: &'static str,
    /// CRC32 of the base ROM (whole file or without its header).
    pub crc32: Option<u32>,
    /// The patch file's extension, without the dot ("bps", "zip").
    pub ext: &'static str,
    /// CRC-32 of the patch's entry in the dump's zip (see
    /// [`crate::finder::install::rhdn`]): how the app finds the entry in the zip's
    /// central directory.
    pub entry_crc: u32,
    pub archive: ArchiveKind,
    /// The discs of the game, for a disc system; empty for a cartridge.
    pub discs: Vec<Disc>,
    /// For a patch of a `[[patches]]` table without a catalogue: its file
    /// in the resource, relative to the table's `path`. It is downloaded as
    /// it is, not read out of a zip.
    pub file: Option<&'static str>,
}

impl Patch {
    /// The name the patch file has inside its archive, when it is not one
    /// (a raw patch). The catalogue keeps no name, so the key stands in.
    pub fn file_name(&self) -> String {
        format!("{}.{}", self.key(), self.ext)
    }

    /// Stable key, used in jobs and file names.
    pub fn key(&self) -> String {
        let k = match self.kind {
            _ if self.file.is_some() => 'f',
            PatchKind::Hack => 'h',
            PatchKind::Translation => 't',
        };
        format!("{k}{}", self.id)
    }

    /// One-line description: "Translation (English) · Fully Playable · v1.0".
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        match self.kind {
            PatchKind::Hack => parts.push(tr!("Hack").to_owned()),
            PatchKind::Translation if self.lang.is_empty() => {
                parts.push(tr!("Translation").to_owned())
            }
            PatchKind::Translation => {
                parts.push(tr!("Translation ({language})", language = self.lang))
            }
        }
        if !self.info.is_empty() {
            parts.push(self.info.to_owned());
        }
        if !self.version.is_empty() {
            parts.push(format!("v{}", self.version.trim_start_matches(['v', 'V'])));
        }
        parts.join(" - ")
    }

    /// Name of the patched game's file stem: "<base> [<hack> v1.0]".
    pub fn output_stem(&self) -> String {
        self.output_stem_for(None)
    }

    /// [`Patch::output_stem`] for one of several sets of patch files of a
    /// disc game: "<base> [<hack> v1.0 - <label>]".
    pub fn output_stem_tagged(&self, label: &str) -> String {
        self.stem_with(Some(label))
    }

    /// [`Patch::output_stem`] for one of several patch files in the archive:
    /// "<base> [<hack> v1.0 - <file>]", so each variant gets its own file.
    pub fn output_stem_for(&self, variant: Option<&str>) -> String {
        let tag = variant.map(|file| {
            let name = file.rsplit('/').next().unwrap_or(file);
            name.rsplit_once('.').map_or(name, |(s, _)| s)
        });
        self.stem_with(tag)
    }

    fn stem_with(&self, variant: Option<&str>) -> String {
        let what = match self.kind {
            PatchKind::Hack => self.title.to_owned(),
            PatchKind::Translation if self.lang.is_empty() => "Translation".to_owned(),
            PatchKind::Translation => format!("{} translation", self.lang),
        };
        let version = self.version.trim_start_matches(['v', 'V']);
        let mut tag = if version.is_empty() {
            what
        } else {
            format!("{what} v{version}")
        };
        if let Some(variant) = variant {
            tag = format!("{tag} - {variant}");
        }
        let mut stem: String = format!("{} [{tag}]", self.base)
            .chars()
            .map(|c| if "\\/:*?\"<>|".contains(c) { '-' } else { c })
            .collect();
        // vfat names are limited to 255 bytes; leave room for the extension.
        while stem.len() > 240 {
            stem.pop();
        }
        stem
    }
}

/// The catalogues read so far, by system. A catalogue is read once per
/// run, the first time a page or a job of its system needs it, and its
/// text is kept for the rest of the run, so a [`Patch`] can stay
/// `&'static`.
static CATALOGUES: Mutex<Vec<(&'static str, &'static [Patch])>> = Mutex::new(Vec::new());

/// Keeps a string for the rest of the run.
fn keep(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// The catalogued patches of `system`: the catalogues of its ROM folder's
/// `[[patches]]` tables. Empty when the folder has none.
pub fn of_system(system: &crate::systems::folders::RomFolder) -> &'static [Patch] {
    let mut catalogues = CATALOGUES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, patches)) = catalogues.iter().find(|(id, _)| *id == system.id) {
        return patches;
    }
    let folder = crate::finder::model::sources::rom_folder(system);
    let mut all = Vec::new();
    for table in &folder.patches {
        all.extend(read_catalogue(system.id, table));
    }
    let patches: &'static [Patch] = Box::leak(all.into_boxed_slice());
    catalogues.push((system.id, patches));
    patches
}

/// The patches of one `[[patches]]` table.
fn read_catalogue(system: &'static str, table: &PatchSource) -> Vec<Patch> {
    let source = keep(table.source.id.clone());
    let Some(path) = table.catalogue_path() else {
        // Without a catalogue, the worker lists the resource and the
        // patches match games by stem ([`load_stem_patches`]).
        if let Some(url) = &table.catalogue {
            tracing::warn!("{system}: a catalogue at a URL ({url}) is not read yet");
        }
        return Vec::new();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => catalogue(keep(text), system, source),
        Err(e) => {
            tracing::warn!("{}: {e}", path.display());
            Vec::new()
        }
    }
}

/// The patches of a catalogue text (`.kiln-patches.tsv`), one per line,
/// for `system` and the patch source `source`.
pub fn catalogue(text: &'static str, system: &'static str, source: &'static str) -> Vec<Patch> {
    text.lines()
        .filter_map(|line| parse(line, system, source))
        .collect()
}

fn parse(line: &'static str, system: &'static str, source: &'static str) -> Option<Patch> {
    let mut f = line.split('\t');
    let _src = f.next()?;
    let kind = match f.next()? {
        "h" => PatchKind::Hack,
        "t" => PatchKind::Translation,
        _ => return None,
    };
    let id = f.next()?.parse().ok()?;
    let (title, version, info, lang, base, crc, ext, entry_crc) = (
        f.next()?,
        f.next()?,
        f.next()?,
        f.next()?,
        f.next()?,
        f.next()?,
        f.next()?,
        u32::from_str_radix(f.next()?, 16).ok()?,
    );
    let discs = f
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|d| !d.is_empty())
        .map(|d| {
            let mut p = d.split('|');
            Some(Disc {
                name: p.next()?,
                track: p.next()?,
                crc32: u32::from_str_radix(p.next()?, 16).ok(),
                size: p.next()?.parse().ok()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Patch {
        kind,
        id,
        system,
        source,
        title,
        version,
        info,
        lang,
        base,
        crc32: u32::from_str_radix(crc, 16).ok(),
        ext,
        entry_crc,
        archive: ArchiveKind::of_ext(ext),
        discs,
        file: None,
    })
}

/// The patches of `system`'s ROM folder: those of its catalogues, then
/// those matched by stem ([`stem_patches`]).
fn all(system: &crate::systems::folders::RomFolder) -> impl Iterator<Item = &'static Patch> {
    of_system(system).iter().chain(stem_patches(system.id))
}

/// Finds a patch of `system` by [`Patch::key`].
pub fn by_key(system: &crate::systems::folders::RomFolder, key: &str) -> Option<&'static Patch> {
    all(system).find(|p| p.key() == key)
}

/// Patches of a system, grouped by lowercase base name.
pub fn by_base(
    system: &crate::systems::folders::RomFolder,
) -> HashMap<String, Vec<&'static Patch>> {
    let mut map: HashMap<String, Vec<&'static Patch>> = HashMap::new();
    for p in all(system) {
        map.entry(p.base.to_lowercase()).or_default().push(p);
    }
    map
}

/// The `[[patches]]` table that has `patch`.
pub fn source_of(patch: &Patch) -> anyhow::Result<PatchSource> {
    let system =
        crate::systems::folders::RomFolder::by_id(patch.system).context("unknown system")?;
    crate::finder::model::sources::rom_folder(system)
        .patch_source(patch.source)
        .cloned()
        .with_context(|| format!("the patches of {} are not there any more", patch.system))
}

/// A patch file of a resource without a catalogue, and the game it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemPatch {
    /// The patch file, as the transport lists it.
    pub file: String,
    /// The stem of the game, the same as the patch file's.
    pub game: String,
}

/// The patch files among `files` whose stem is the stem of one of `games`
/// (case-insensitive): how a `[[patches]]` table without `catalogue` finds
/// its patches, for example a WebDAV folder of `.ips` files named after
/// their games.
pub fn match_by_stem(files: &[String], games: &[String]) -> Vec<StemPatch> {
    let games: HashMap<String, &String> = games.iter().map(|g| (g.to_lowercase(), g)).collect();
    files
        .iter()
        .filter(|f| Format::is_patch_name(f))
        .filter_map(|f| {
            let name = f.rsplit('/').next().unwrap_or(f);
            let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
            let game = games.get(&stem.to_lowercase())?;
            Some(StemPatch {
                file: f.clone(),
                game: (*game).clone(),
            })
        })
        .collect()
}

/// The patches matched by stem, by system, as [`load_stem_patches`] last
/// found them. Each list is kept for the rest of the run, so a [`Patch`]
/// can stay `&'static`; a new list is made only when the files changed.
static STEM_PATCHES: Mutex<Vec<(&'static str, &'static [Patch])>> = Mutex::new(Vec::new());

/// The patches of `system` that [`load_stem_patches`] found.
fn stem_patches(system: &str) -> &'static [Patch] {
    let lists = STEM_PATCHES.lock().unwrap_or_else(|e| e.into_inner());
    lists
        .iter()
        .find(|(id, _)| *id == system)
        .map_or(&[], |(_, p)| *p)
}

/// The patch of the file `m.file`, of the `[[patches]]` table `source`,
/// for the game `m.game`.
fn stem_patch(system: &'static str, source: &'static str, m: &StemPatch) -> Patch {
    let file = keep(m.file.clone());
    let name = file.rsplit('/').next().unwrap_or(file);
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    // The patch's folder names it ("Translations/Game.ips"); a bare
    // file is named by its format.
    let title = match file.rsplit_once('/') {
        Some((dir, _)) => keep(dir.rsplit('/').next().unwrap_or(dir).to_owned()),
        None => keep(format!("{} patch", ext.to_uppercase())),
    };
    Patch {
        kind: PatchKind::Hack,
        id: crate::finder::model::sources::fnv1a(format!("{source}\0{file}").as_bytes()) as u32,
        system,
        source,
        title,
        version: "",
        info: "",
        lang: "",
        base: keep(m.game.clone()),
        crc32: None,
        ext,
        entry_crc: 0,
        archive: ArchiveKind::of_ext(ext),
        discs: Vec::new(),
        file: Some(file),
    }
}

/// Lists the resource of each `[[patches]]` table of `system`'s ROM folder
/// that has no catalogue, and keeps the patch files whose stem is a game's:
/// one of `games`, the stems of the folder's catalogue, or a game on a
/// card ([`match_by_stem`]). The listing is cached like a source's
/// catalogue, and read again with `refresh` or when it is not cached.
pub async fn load_stem_patches(
    ctx: &crate::finder::transport::Context,
    archives: &crate::finder::torrentzip::Archives,
    system: &'static crate::systems::folders::RomFolder,
    games: &[String],
    refresh: bool,
) {
    use crate::finder::index;
    let folder = crate::finder::model::sources::rom_folder(system);
    let tables: Vec<&PatchSource> = folder
        .patches
        .iter()
        .filter(|t| t.catalogue.is_none())
        .collect();
    if tables.is_empty() {
        return;
    }
    let mut games = games.to_vec();
    for dir in ctx.paths.rom_dirs(system) {
        games.extend(
            crate::finder::install::library::games_in(&dir, None, true)
                .into_iter()
                .map(|(stem, _)| stem),
        );
    }
    let mut found = Vec::new();
    for table in tables {
        let path = index::catalogue_path(&ctx.paths.cache, &table.source);
        if refresh || index::catalogue_head(&path).is_none() {
            let fetched =
                index::fetch_catalogue(ctx, archives, &table.source, &path, refresh).await;
            if let Err(e) = fetched {
                tracing::warn!("the patches of {}: {e:#}", system.id);
                continue;
            }
        }
        let read = index::read_catalogue(&path, &table.source, 0, crate::os::CAPS.catalogue_rows);
        let files: Vec<String> = match read {
            Ok(rows) => rows
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.name.into_string())
                .collect(),
            Err(e) => {
                tracing::warn!("the patches of {}: {e:#}", system.id);
                continue;
            }
        };
        let source = table.source.id.as_str();
        found.extend(
            match_by_stem(&files, &games)
                .into_iter()
                .map(|m| (source.to_owned(), m)),
        );
    }
    set_stem_patches(system.id, found);
}

/// Keeps the patches matched by stem of `system`: pairs of the
/// `[[patches]]` table's id and the match.
fn set_stem_patches(system: &'static str, found: Vec<(String, StemPatch)>) {
    let mut lists = STEM_PATCHES.lock().unwrap_or_else(|e| e.into_inner());
    let same = lists
        .iter()
        .find(|(id, _)| *id == system)
        .is_some_and(|(_, old)| {
            old.len() == found.len()
                && old.iter().zip(&found).all(|(p, (s, m))| {
                    p.source == s && p.file == Some(m.file.as_str()) && p.base == m.game
                })
        });
    if same {
        return;
    }
    let patches: Vec<Patch> = found
        .iter()
        .map(|(source, m)| stem_patch(system, keep(source.clone()), m))
        .collect();
    let patches: &'static [Patch] = Box::leak(patches.into_boxed_slice());
    lists.retain(|(id, _)| *id != system);
    lists.push((system, patches));
}

/// One way to install a patch from its archive: a patch file, or for a
/// disc game a set of them, one per disc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The patch file, or the name the files of a set share.
    pub label: String,
    /// Disc games only.
    pub discs: Vec<DiscFile>,
}

/// The choices the patch files of a disc game's archive make: files whose
/// names differ only by a disc number ("Disc 1", "CD2", "_D3") are one set;
/// any other file is a choice of its own.
pub fn disc_choices(patch: &Patch, files: &[String]) -> Vec<Choice> {
    let n = patch.discs.len();
    let mut groups: Vec<(String, Vec<(usize, &String)>)> = Vec::new();
    let mut singles = Vec::new();
    for f in files {
        let name = f.rsplit('/').next().unwrap_or(f);
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        let dir = f.strip_suffix(name).unwrap_or("");
        match disc_number(stem) {
            Some((num, rest)) if n > 1 && (1..=n).contains(&num) => {
                let key = format!("{dir}{}", rest.to_lowercase());
                match groups.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, members)) => members.push((num, f)),
                    None => groups.push((key, vec![(num, f)])),
                }
            }
            _ => singles.push(f),
        }
    }
    let mut out = Vec::new();
    for (_, mut members) in groups {
        members.sort();
        members.dedup_by_key(|(num, _)| *num);
        let first = members[0].1;
        let name = first.rsplit('/').next().unwrap_or(first);
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        let sep = |c: char| matches!(c, ' ' | '_' | '-' | '(' | ')' | '[' | ']');
        let label = disc_number(stem).map_or(stem.to_owned(), |(_, rest)| {
            let (left, right) = rest.split_once('#').unwrap_or((&rest, ""));
            let (left, right) = (left.trim_end_matches(sep), right.trim_start_matches(sep));
            match (left.is_empty(), right.is_empty()) {
                (false, false) => format!("{left} {right}"),
                _ => format!("{left}{right}"),
            }
        });
        out.push(Choice {
            label: if label.is_empty() {
                stem.to_owned()
            } else {
                label
            },
            discs: members
                .into_iter()
                .map(|(num, f)| DiscFile {
                    file: f.clone(),
                    disc: patch.discs[num - 1].name.to_owned(),
                })
                .collect(),
        });
    }
    for f in singles {
        let disc = match patch.discs.as_slice() {
            [only] => only.name.to_owned(),
            _ => String::new(),
        };
        out.push(Choice {
            label: f.rsplit('/').next().unwrap_or(f).to_owned(),
            discs: vec![DiscFile {
                file: f.clone(),
                disc,
            }],
        });
    }
    out
}

/// The disc number a patch file's name gives ("FF9 Disc 2", "CD3",
/// "PE_D1", "game_(disc_4)"), with the name where it was replaced by "#".
fn disc_number(stem: &str) -> Option<(usize, String)> {
    let lower = stem.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut best = None;
    for marker in ["disc", "disk", "cd", "d"] {
        let mut from = 0;
        while let Some(i) = lower[from..].find(marker).map(|i| i + from) {
            from = i + 1;
            if i > 0 && b[i - 1].is_ascii_alphabetic() {
                continue;
            }
            let mut j = i + marker.len();
            while j < b.len() && matches!(b[j], b' ' | b'_' | b'-' | b'.') {
                j += 1;
            }
            let start = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            // One or two digits, not part of a longer number or word.
            if j == start || j - start > 2 || (j < b.len() && b[j].is_ascii_alphanumeric()) {
                continue;
            }
            let Ok(num) = lower[start..j].parse() else {
                continue;
            };
            if best.is_none_or(|(at, _, _)| i > at) {
                best = Some((i, j, num));
            }
        }
        if best.is_some() {
            break;
        }
    }
    let (i, j, num) = best?;
    Some((num, format!("{}#{}", &stem[..i], &stem[j..])))
}

/// Opens the RAR archives with Onion's `7z` (7-Zip 22.01, which has the
/// RAR 1 to 5 codecs): Kiln has no RAR decoder of its own.
#[derive(Debug, Clone)]
pub struct Unpacker {
    seven_zip: PathBuf,
}

impl Unpacker {
    /// Onion's `.tmp_update/bin/7z`, or the `7z` of `PATH` when the SD card
    /// has none (tests on a computer).
    pub fn new(paths: &Paths) -> Self {
        let seven_zip = if paths.seven_zip.is_file() {
            paths.seven_zip.clone()
        } else {
            PathBuf::from("7z")
        };
        Self { seven_zip }
    }

    fn command(&self) -> Command {
        let mut c = Command::new(&self.seven_zip);
        c.stdin(Stdio::null());
        c
    }

    /// The files of a RAR archive (`7z l -slt -ba`): its `Path = ` lines,
    /// leaving out folders.
    fn list(&self, archive: &Path) -> anyhow::Result<Vec<String>> {
        let out = self
            .command()
            .args(["l", "-slt", "-ba", "--"])
            .arg(archive)
            .output()
            .with_context(|| format!("running {}", self.seven_zip.display()))?;
        check_status(&out.status, &out.stderr)?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut names = Vec::new();
        for entry in text.split("\n\n") {
            let field = |key: &str| {
                entry
                    .lines()
                    .find_map(|l| l.strip_prefix(key).map(str::trim_end))
            };
            if let Some(path) = field("Path = ")
                && field("Folder = ") != Some("+")
                && !path.is_empty()
            {
                names.push(path.to_owned());
            }
        }
        Ok(names)
    }

    /// Extracts file `name` of a RAR archive to `dest` (`7z e -so -spd`,
    /// which takes the name as it is, not as a pattern).
    fn extract(&self, archive: &Path, name: &str, dest: &File) -> anyhow::Result<()> {
        // 7z succeeds without output for a name the archive doesn't have.
        if !self.list(archive)?.iter().any(|n| n == name) {
            bail!("{name} not in the archive");
        }
        let out = self
            .command()
            .args(["e", "-so", "-spd", "-bd", "--"])
            .arg(archive)
            .arg(name)
            .stdout(dest.try_clone()?)
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("running {}", self.seven_zip.display()))?;
        check_status(&out.status, &out.stderr)
    }
}

/// An error with the last lines 7z wrote when it failed.
fn check_status(status: &std::process::ExitStatus, stderr: &[u8]) -> anyhow::Result<()> {
    if status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(2)..].join(" ");
    bail!("7z could not read the RAR archive ({status}): {tail}")
}

/// Names of the patch files (IPS, UPS, BPS, PPF, xdelta) inside the
/// downloaded archive at `archive`.
pub fn list_patch_files(
    unpacker: &Unpacker,
    kind: ArchiveKind,
    archive: &Path,
    name: &str,
) -> anyhow::Result<Vec<String>> {
    let mut names = archive_files(unpacker, kind, archive, name)?;
    names.retain(|n| Format::is_patch_name(n));
    names.sort();
    Ok(names)
}

/// The `.cue` that describes the image patch file `file` makes when it is
/// for a disc's tracks merged in one file: in the archive, in the same
/// folder, with the same name if there are several.
pub fn cue_beside(
    unpacker: &Unpacker,
    kind: ArchiveKind,
    archive: &Path,
    patch_name: &str,
    file: &str,
) -> anyhow::Result<Option<String>> {
    let (dir, name) = file.rsplit_once('/').map_or(("", file), |(d, n)| (d, n));
    let stem = name
        .rsplit_once('.')
        .map_or(name, |(s, _)| s)
        .to_lowercase();
    let cues: Vec<String> = archive_files(unpacker, kind, archive, patch_name)?
        .into_iter()
        .filter(|n| {
            let (d, f) = n.rsplit_once('/').map_or(("", n.as_str()), |(d, f)| (d, f));
            d == dir && f.to_lowercase().ends_with(".cue")
        })
        .collect();
    Ok(match cues.as_slice() {
        [one] => Some(one.clone()),
        _ => cues.into_iter().find(|c| {
            let f = c.rsplit('/').next().unwrap_or(c).to_lowercase();
            f.strip_suffix(".cue") == Some(stem.as_str())
        }),
    })
}

/// Names of every file inside the downloaded archive at `archive`.
fn archive_files(
    unpacker: &Unpacker,
    kind: ArchiveKind,
    archive: &Path,
    name: &str,
) -> anyhow::Result<Vec<String>> {
    Ok(match kind {
        ArchiveKind::Raw => vec![name.to_owned()],
        ArchiveKind::Zip => zip::ZipArchive::new(open(archive)?)
            .context("reading the patch archive")?
            .file_names()
            .map(|n| n.map(std::borrow::Cow::into_owned))
            .collect::<Result<_, _>>()?,
        ArchiveKind::SevenZip => seven_zip(archive)?
            .archive()
            .files
            .iter()
            .filter(|f| !f.is_directory())
            .map(|f| f.name().to_owned())
            .collect(),
        ArchiveKind::Rar => unpacker.list(archive)?,
    })
}

/// Extracts patch file `name` of the downloaded archive at `archive` to `dest`.
pub fn extract_patch_file(
    unpacker: &Unpacker,
    kind: ArchiveKind,
    archive: &Path,
    name: &str,
    dest: &Path,
) -> anyhow::Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let result = (|| {
        let mut out = BufWriter::new(
            File::create(dest).with_context(|| format!("creating {}", dest.display()))?,
        );
        match kind {
            ArchiveKind::Raw => {
                std::io::copy(&mut open(archive)?, &mut out)?;
            }
            ArchiveKind::Zip => {
                let mut z =
                    zip::ZipArchive::new(open(archive)?).context("reading the patch archive")?;
                let mut f = z
                    .by_name(name)
                    .with_context(|| format!("{name} not in the archive"))?;
                std::io::copy(&mut f, &mut out)?;
            }
            ArchiveKind::SevenZip => {
                let mut found = false;
                seven_zip(archive)?
                    .for_each_entries_with_decision(|entry, reader| {
                        if entry.name() != name {
                            return Ok(sevenz_rust2::EntryDecision::Continue);
                        }
                        std::io::copy(reader, &mut out)?;
                        found = true;
                        Ok(sevenz_rust2::EntryDecision::Stop)
                    })
                    .with_context(|| format!("extracting {name}"))?;
                if !found {
                    bail!("{name} not in the archive");
                }
            }
            ArchiveKind::Rar => {
                out.flush()?;
                unpacker.extract(archive, name, out.get_ref())?;
            }
        }
        out.flush()?;
        anyhow::Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

/// Reads patch file `name` of the downloaded archive at `archive`.
#[cfg(test)]
pub fn read_patch_file(
    unpacker: &Unpacker,
    kind: ArchiveKind,
    archive: &Path,
    name: &str,
) -> anyhow::Result<Vec<u8>> {
    let tmp = archive.with_extension(format!("{}.tmp", std::process::id()));
    extract_patch_file(unpacker, kind, archive, name, &tmp)?;
    let data = std::fs::read(&tmp);
    let _ = std::fs::remove_file(&tmp);
    Ok(data?)
}

fn open(path: &Path) -> anyhow::Result<BufReader<File>> {
    Ok(BufReader::new(
        File::open(path).with_context(|| format!("opening {}", path.display()))?,
    ))
}

/// LZMA dictionaries a 7z archive may use: the device has ~40 MB free.
const SEVEN_ZIP_MEMORY_KB: usize = 24 * 1024;

fn seven_zip(path: &Path) -> anyhow::Result<sevenz_rust2::ArchiveReader<BufReader<File>>> {
    sevenz_rust2::ArchiveReader::new_with_memory_limit(
        open(path)?,
        sevenz_rust2::Password::empty(),
        SEVEN_ZIP_MEMORY_KB,
    )
    .context(
        "reading the 7z patch archive (or its compression needs more memory than the console has)",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real catalogue of `system`, from the tree of source files that
    /// `KILN_SOURCES_DIR` names. The sources are not in this repository.
    fn real_catalogue(system: &'static str) -> Vec<Patch> {
        let system = crate::systems::folders::RomFolder::by_id(system).expect("mapped");
        let folder =
            crate::finder::model::sources::test_folder(system).expect("KILN_SOURCES_DIR is set");
        folder
            .patches
            .iter()
            .flat_map(|t| read_catalogue(system.id, t))
            .collect()
    }

    #[test]
    fn catalogue_rows_parse() {
        let text = "x\th\t6380\tPac-Man Collection+\t1.0\tImprovement\t\t\
            Pac-Man Collection (USA)\t6e5c16f4\tzip\t70e73d67\n\
            x\tt\t5\tG\t\tFully Playable\tEnglish\tG (USA)\t\tppf\t1\t\
            G (USA) (Disc 1)|G (USA) (Disc 1) (Track 1).bin|0000000a|100;\
            G (USA) (Disc 2)|G (USA) (Disc 2) (Track 1).bin||200\n\
            not a row\n";
        let all = catalogue(text, "PSX", "rhdn");
        assert_eq!(all.len(), 2);
        let (h, t) = (&all[0], &all[1]);
        assert_eq!(
            (h.key(), h.system, h.source),
            ("h6380".into(), "PSX", "rhdn")
        );
        assert_eq!(h.base, "Pac-Man Collection (USA)");
        assert_eq!(h.crc32, Some(0x6E5C_16F4));
        assert_eq!(h.entry_crc, 0x70E7_3D67);
        assert_eq!(h.archive, ArchiveKind::Zip);
        assert!(h.discs.is_empty());
        assert_eq!(
            (t.kind, t.lang, t.crc32),
            (PatchKind::Translation, "English", None)
        );
        assert_eq!(t.discs.len(), 2);
        assert_eq!(t.discs[0].crc32, Some(10));
        assert_eq!(t.discs[1].size, 200);
    }

    #[test]
    fn patches_match_games_by_stem() {
        let files = files(&[
            "a/Tetris (World).ips",
            "Zelda (USA).BPS",
            "readme.txt",
            "Other.ips",
        ]);
        let games = files_of(&["Tetris (World)", "zelda (usa)"]);
        let found = match_by_stem(&files, &games);
        assert_eq!(
            found,
            [
                StemPatch {
                    file: "a/Tetris (World).ips".into(),
                    game: "Tetris (World)".into()
                },
                StemPatch {
                    file: "Zelda (USA).BPS".into(),
                    game: "zelda (usa)".into()
                },
            ]
        );
    }

    fn files_of(names: &[&str]) -> Vec<String> {
        files(names)
    }

    #[test]
    #[ignore = "needs the source files of KILN_SOURCES_DIR"]
    fn catalogue_parses() {
        let all = real_catalogue("GBA");
        assert!(all.len() > 500, "{} patches", all.len());
        let p = all
            .iter()
            .find(|p| p.key() == "h6380")
            .expect("Pac-Man Collection+ is catalogued");
        assert_eq!(p.system, "GBA");
        assert_eq!(p.base, "Pac-Man Collection (USA)");
        assert_eq!(p.crc32, Some(0x6E5C_16F4));
        assert_eq!(p.archive, ArchiveKind::Zip);
        assert_eq!(
            p.output_stem(),
            "Pac-Man Collection (USA) [Pac-Man Collection+ v1.0]"
        );
        assert_eq!(
            p.output_stem_for(Some("dir/(Alt.) Pac-Man Collection+.bps")),
            "Pac-Man Collection (USA) [Pac-Man Collection+ v1.0 - (Alt.) Pac-Man Collection+]"
        );
        assert!(
            all.iter()
                .any(|q| q.system == "GBA" && q.base.to_lowercase() == "pac-man collection (usa)")
        );
        assert_eq!(p.ext, "zip");
        assert_eq!(p.entry_crc, 0x70E7_3D67);
    }

    fn disc_patch(n: usize) -> Patch {
        let names = [
            "G (USA) (Disc 1)",
            "G (USA) (Disc 2)",
            "G (USA) (Disc 3)",
            "G (USA) (Disc 4)",
        ];
        Patch {
            kind: PatchKind::Hack,
            id: 1,
            system: "PSX",
            source: "rhdn",
            title: "x",
            version: "",
            info: "",
            lang: "",
            base: "G (USA)",
            crc32: None,
            ext: "zip",
            entry_crc: 0,
            archive: ArchiveKind::Zip,
            discs: names[..n]
                .iter()
                .map(|&name| Disc {
                    name,
                    track: "t.bin",
                    crc32: None,
                    size: 1,
                })
                .collect(),
            file: None,
        }
    }

    fn files(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn disc_numbers_in_file_names() {
        for (name, num) in [
            ("Final Fantasy VII Platinum - Disc 1", 1),
            ("ffix cd3", 3),
            ("FFIXUv2.0.9D4", 4),
            ("PE_GER100B_D2", 2),
            ("final_fantasy_viii_(disc_2)", 2),
            ("NoEncounter_Disc4", 4),
            ("Lod_d4", 4),
            ("FearEffect2ESP-CD1", 1),
        ] {
            assert_eq!(disc_number(name).map(|d| d.0), Some(num), "{name}");
        }
        for name in [
            "SOTNnoxp",
            "Rapid1",
            "LoM_Patch_simple",
            "Tobal2 - 669,541,488",
            "tr1 2019",
        ] {
            assert_eq!(disc_number(name), None, "{name}");
        }
    }

    #[test]
    fn disc_sets_and_variants() {
        let p = disc_patch(4);
        let c = disc_choices(
            &p,
            &files(&[
                "FFIXUv2.0.9D1.ppf",
                "FFIXUv2.0.9D2.ppf",
                "FFIXUv2.0.9D3.ppf",
                "FFIXUv2.0.9D4.ppf",
            ]),
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].label, "FFIXUv2.0.9");
        assert_eq!(c[0].discs.len(), 4);
        assert_eq!(c[0].discs[3].disc, "G (USA) (Disc 4)");

        let p = disc_patch(3);
        let c = disc_choices(
            &p,
            &files(&[
                "Gil_Plus_Fix_Disc1_NTSC_U_C.xdelta",
                "Gil_Plus_Fix_Disc2_NTSC_U_C.xdelta",
                "Gil_Plus_Fix_Disc3_NTSC_U_C.xdelta",
                "Gil_Up_Fix_Disc1_NTSC_J_INT.xdelta",
                "Gil_Up_Fix_Disc2_NTSC_J_INT.xdelta",
                "Gil_Up_Fix_Disc3_NTSC_J_INT.xdelta",
                "readme fix.xdelta",
            ]),
        );
        let labels: Vec<&str> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Gil_Plus_Fix NTSC_U_C",
                "Gil_Up_Fix NTSC_J_INT",
                "readme fix.xdelta"
            ]
        );
        assert_eq!(
            c[2].discs[0].disc, "",
            "an unnumbered file of a multi-disc game"
        );

        // Single-disc game: every file is a variant, numbers or not.
        let p = disc_patch(1);
        let c = disc_choices(&p, &files(&["a/Hack D1.ppf", "a/Hack D2.ppf"]));
        assert_eq!(c.len(), 2);
        assert!(c.iter().all(|c| c.discs[0].disc == "G (USA) (Disc 1)"));
    }

    #[test]
    #[ignore = "needs the source files of KILN_SOURCES_DIR"]
    fn disc_rows_parse() {
        let all = real_catalogue("PSX");
        let p = all
            .iter()
            .find(|p| p.system == "PSX" && p.discs.len() == 4)
            .expect("a 4-disc PSX patch");
        assert!(
            p.discs
                .iter()
                .all(|d| d.track.ends_with(".bin") && d.size > 0)
        );
        assert!(p.discs[0].name.contains("(Disc 1)"));
        assert!(!p.base.contains("(Disc"));
    }

    /// A RAR 4 archive that stores `files` uncompressed.
    fn stored_rar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let crc16 = |b: &[u8]| (crc32fast::hash(b) & 0xFFFF) as u16;
        let mut out = b"Rar!\x1a\x07\x00".to_vec();
        // Archive header: type 0x73, no flags, 13 bytes.
        let mut head = vec![0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
        out.extend_from_slice(&crc16(&head).to_le_bytes());
        out.append(&mut head);
        for (name, data) in files {
            let mut h = vec![0x74, 0x00, 0x80]; // file header, LONG_BLOCK
            let size = (32 + name.len()) as u16;
            h.extend_from_slice(&size.to_le_bytes());
            h.extend_from_slice(&(data.len() as u32).to_le_bytes()); // packed
            h.extend_from_slice(&(data.len() as u32).to_le_bytes()); // unpacked
            h.push(3); // Unix
            h.extend_from_slice(&crc32fast::hash(data).to_le_bytes());
            h.extend_from_slice(&0x5A21_0000u32.to_le_bytes()); // DOS time
            h.push(20); // version to extract
            h.push(0x30); // stored
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0o100644u32.to_le_bytes());
            h.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&crc16(&h).to_le_bytes());
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
        }
        out
    }

    /// Whether the `7z` of `PATH` reads RAR archives (not every build does).
    fn seven_zip_reads_rar() -> bool {
        Command::new("7z")
            .arg("i")
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(" Rar "))
    }

    #[test]
    #[ignore = "needs a 7z with RAR support in PATH"]
    fn rar_archives_open_with_7z() {
        assert!(seven_zip_reads_rar(), "the 7z of PATH reads RAR archives");
        let dir = std::env::temp_dir().join(format!("kiln-rar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("p.rar");
        std::fs::write(
            &archive,
            stored_rar(&[
                ("readme.txt", b"hello"),
                ("patch/Game [v1.0] (*).ips", b"PATCH\0\0\0\0\0\x01AEOF"),
                ("patch/Game.cue", b"FILE"),
            ]),
        )
        .unwrap();
        let paths = Paths::new(&dir);
        let unpacker = Unpacker::new(&paths);
        assert_eq!(
            list_patch_files(&unpacker, ArchiveKind::Rar, &archive, "x.rar").unwrap(),
            ["patch/Game [v1.0] (*).ips"]
        );
        assert_eq!(
            cue_beside(
                &unpacker,
                ArchiveKind::Rar,
                &archive,
                "x.rar",
                "patch/Game [v1.0] (*).ips"
            )
            .unwrap()
            .as_deref(),
            Some("patch/Game.cue")
        );
        let data = read_patch_file(
            &unpacker,
            ArchiveKind::Rar,
            &archive,
            "patch/Game [v1.0] (*).ips",
        )
        .unwrap();
        assert_eq!(
            data, b"PATCH\0\0\0\0\0\x01AEOF",
            "brackets and * are not wildcards"
        );
        let dest = dir.join("missing.ips");
        assert!(
            extract_patch_file(&unpacker, ArchiveKind::Rar, &archive, "nope.ips", &dest).is_err()
        );
        assert!(!dest.exists(), "a failed extraction leaves no file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_names_are_safe_on_vfat() {
        let p = Patch {
            kind: PatchKind::Translation,
            id: 1,
            system: "SFC",
            source: "rhdn",
            title: "x",
            version: "v1.2",
            info: "",
            lang: "Italian",
            base: "A: B/C (USA)",
            crc32: None,
            ext: "rar",
            entry_crc: 0,
            archive: ArchiveKind::Rar,
            discs: Vec::new(),
            file: None,
        };
        assert_eq!(p.output_stem(), "A- B-C (USA) [Italian translation v1.2]");
    }
}
