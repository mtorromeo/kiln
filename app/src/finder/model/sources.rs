//! The settings and download sources of a folder: its `.kiln.toml` files.
//!
//! A content folder is any folder of an SD card with a `.kiln.toml` file.
//! Its `[[source]]` tables name what Kiln can download into it, and its
//! `[[patches]]` tables the hacks and translations of its games. In a ROM
//! folder, `systems` and `emulator` replace the folder's default systems
//! and emulator ([`crate::systems::folders`], [`crate::library::emulators`]).
//! The file in the folder is the only definition: Kiln has no central
//! package.
//!
//! A ROM folder (`Roms/<X>/`) is a content folder with the behaviour Kiln
//! has for games. When two cards have the same folder, [`Folder::load`]
//! merges the sources of both files and drops the duplicates, two sources
//! with the same `url`, `path` and `archive`.
//!
//! A file that does not parse gives no source. Its error is kept in
//! [`Folder::errors`], for the folder's download section.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::finder::model::glob::{self, Glob};
use crate::finder::model::systems::SetList;
use crate::systems::folders::RomFolder;

/// The name of the file in each content folder.
pub const FILE: &str = ".kiln.toml";

/// The format this build reads: a file with another number is refused.
pub const FORMAT: u32 = 1;

/// 64-bit FNV-1a: stable across builds, unlike `DefaultHasher`.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// File name of a torrent's cached `.torrent`: a hash of its locator
/// ([`Source::locator`]), since the locator itself is not a usable name.
pub fn torrent_cache_name(locator: &str) -> String {
    format!("{:016x}.torrent", fnv1a(locator.as_bytes()))
}

/// The scheme of a source's URL, which picks its transport (see
/// `finder::transport`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// `torrent://`: the `https://` URL of a `.torrent` file, then
    /// BitTorrent.
    Torrent,
    /// `magnet:` with a BitTorrent v1 info-hash.
    Magnet,
    Http,
    Https,
    /// WebDAV over HTTP.
    Webdav,
    /// WebDAV over HTTPS.
    Webdavs,
    Ftp,
    /// FTP over TLS.
    Ftps,
    Sftp,
    /// SMB 2 or 3.
    Smb,
    /// `lexaloffle-bbs:`, a provider: the featured carts of the Lexaloffle
    /// BBS (`finder::bbs`).
    LexaloffleBbs,
}

impl Scheme {
    /// The scheme of `url`. An unknown scheme is an error.
    pub fn of(url: &str) -> Result<Scheme> {
        let (scheme, _) = url
            .split_once(':')
            .with_context(|| format!("{url:?} has no scheme"))?;
        Ok(match scheme.to_ascii_lowercase().as_str() {
            "torrent" => Scheme::Torrent,
            "magnet" => Scheme::Magnet,
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            "webdav" => Scheme::Webdav,
            "webdavs" => Scheme::Webdavs,
            "ftp" => Scheme::Ftp,
            "ftps" => Scheme::Ftps,
            "sftp" => Scheme::Sftp,
            "smb" => Scheme::Smb,
            "lexaloffle-bbs" => Scheme::LexaloffleBbs,
            other => bail!("unknown scheme {other:?} in {url:?}"),
        })
    }

    /// The scheme as written in a URL, without the colon.
    pub fn name(self) -> &'static str {
        match self {
            Scheme::Torrent => "torrent",
            Scheme::Magnet => "magnet",
            Scheme::Http => "http",
            Scheme::Https => "https",
            Scheme::Webdav => "webdav",
            Scheme::Webdavs => "webdavs",
            Scheme::Ftp => "ftp",
            Scheme::Ftps => "ftps",
            Scheme::Sftp => "sftp",
            Scheme::Smb => "smb",
            Scheme::LexaloffleBbs => "lexaloffle-bbs",
        }
    }

    /// BitTorrent: a torrent file or a magnet link.
    pub fn is_torrent(self) -> bool {
        matches!(self, Scheme::Torrent | Scheme::Magnet)
    }

    /// A catalogue that Kiln reads with logic of its own, not a transport.
    pub fn is_provider(self) -> bool {
        self == Scheme::LexaloffleBbs
    }
}

/// What a source's URL points to, its `as` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// One file, downloaded as it is.
    File,
    /// An index file (`finder::indexfile`) whose rows are the catalogue.
    Index,
    /// A container whose files under `path` are the catalogue.
    Listing,
    /// A zip, or a container that holds the zip `archive`. The zip's
    /// entries under `path` are the catalogue.
    Archive,
}

/// How a downloaded file goes into the folder, a source's `install` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Install {
    /// The file is installed as it is.
    #[default]
    Keep,
    /// The zip is extracted into the folder, as Redump discs are.
    Extract,
}

/// One `[[source]]` table, or the transport fields of a `[[patches]]`
/// table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The `id` field, or a hash of `url`, `path` and `archive`. Queued
    /// jobs refer to the source by it.
    pub id: String,
    /// The URL as written.
    pub url: String,
    pub scheme: Scheme,
    /// The `as` field, or its default for the URL.
    pub kind: SourceKind,
    /// The folder inside the resource, empty or ending with `/`.
    pub path: String,
    /// How many levels of subfolders below `path` a listing reads.
    pub depth: u32,
    /// The zip inside the container, from its root.
    pub archive: Option<String>,
    pub include: Vec<Glob>,
    pub exclude: Vec<Glob>,
    /// Shown next to the files of this source ("Aftermarket").
    pub label: Option<String>,
    pub install: Install,
    /// A core override for every game of this source (ROM folders only).
    pub core: Option<String>,
    /// The set list that gives titles and dependencies (ROM folders only).
    pub sets: Option<SetList>,
}

impl Source {
    /// What BitTorrent and the caches take for a torrent source: the
    /// `https://` URL of its `.torrent` file, or the magnet link. Other
    /// sources give their URL as written.
    pub fn locator(&self) -> String {
        match self.scheme {
            Scheme::Torrent => format!("https:{}", &self.url["torrent:".len()..]),
            _ => self.url.clone(),
        }
    }

    /// Whether the locator is a magnet link (its metadata must be resolved
    /// through BitTorrent, not downloaded).
    pub fn is_magnet(&self) -> bool {
        self.scheme == Scheme::Magnet
    }

    /// Whether the file at `rel`, a path relative to [`Source::path`], is
    /// in the catalogue: within `depth`, matching `include` (when it has
    /// patterns) and none of `exclude`. A folder, such as a zip's directory
    /// entry `sub/`, is never in it.
    pub fn wants(&self, rel: &str) -> bool {
        if rel.is_empty() || rel.ends_with('/') || rel.matches('/').count() > self.depth as usize {
            return false;
        }
        (self.include.is_empty() || glob::any(&self.include, rel)) && !glob::any(&self.exclude, rel)
    }

    /// The key that tells two sources apart when cards are merged.
    fn dedup_key(&self) -> (&str, &str, Option<&str>) {
        (&self.url, &self.path, self.archive.as_deref())
    }
}

/// One `[[patches]]` table: a resource of patches for the folder's games.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSource {
    pub source: Source,
    /// The `catalogue` field: a TSV file relative to [`PatchSource::dir`],
    /// or a URL. Without it the patches match games by stem
    /// (`finder::patches::match_by_stem`).
    pub catalogue: Option<String>,
    /// The folder of the file that has this table, which a relative
    /// catalogue is read from.
    pub dir: PathBuf,
}

impl PatchSource {
    /// The catalogue file on the SD card, when `catalogue` is a relative
    /// path. `None` for a URL or without a catalogue.
    pub fn catalogue_path(&self) -> Option<PathBuf> {
        let c = self.catalogue.as_deref()?;
        (Scheme::of(c).is_err() && !c.contains("://")).then(|| self.dir.join(c))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: u32,
    systems: Option<Vec<u32>>,
    emulator: Option<String>,
    #[serde(default)]
    source: Vec<SourceDoc>,
    #[serde(default)]
    patches: Vec<PatchesDoc>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceDoc {
    url: String,
    #[serde(rename = "as")]
    kind: Option<SourceKind>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    depth: u32,
    archive: Option<String>,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    label: Option<String>,
    #[serde(default)]
    install: Install,
    core: Option<String>,
    sets: Option<SetName>,
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchesDoc {
    url: String,
    #[serde(rename = "as")]
    kind: Option<SourceKind>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    depth: u32,
    archive: Option<String>,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    label: Option<String>,
    id: Option<String>,
    catalogue: Option<String>,
}

/// The names of the set lists that Kiln ships.
#[derive(Deserialize)]
enum SetName {
    #[serde(rename = "fbneo-arcade")]
    FbneoArcade,
    #[serde(rename = "fbneo-vertical")]
    FbneoVertical,
    #[serde(rename = "fbneo-spectrum")]
    FbneoSpectrum,
    #[serde(rename = "mame-naomi")]
    MameNaomi,
    #[serde(rename = "mame-atomiswave")]
    MameAtomiswave,
    #[serde(rename = "mame-pgm2")]
    MamePgm2,
    #[serde(rename = "hbmame")]
    Hbmame,
}

impl From<SetName> for SetList {
    fn from(name: SetName) -> SetList {
        match name {
            SetName::FbneoArcade => SetList::Arcade,
            SetName::FbneoVertical => SetList::Vertical,
            SetName::FbneoSpectrum => SetList::Spectrum,
            SetName::MameNaomi => SetList::Naomi,
            SetName::MameAtomiswave => SetList::Atomiswave,
            SetName::MamePgm2 => SetList::Pgm2,
            SetName::Hbmame => SetList::Hbmame,
        }
    }
}

/// A parsed `.kiln.toml`.
#[derive(Debug, Default)]
pub struct SourceFile {
    /// The folder's systems, the main one first.
    pub systems: Option<Vec<u32>>,
    /// The id of the emulator that starts the folder's games.
    pub emulator: Option<String>,
    pub sources: Vec<Source>,
    /// The `[[patches]]` tables, with [`PatchSource::dir`] still empty.
    pub patches: Vec<PatchSource>,
}

/// The transport fields that `[[source]]` and `[[patches]]` share.
struct TransportFields {
    url: String,
    kind: Option<SourceKind>,
    path: String,
    depth: u32,
    archive: Option<String>,
    include: Vec<String>,
    exclude: Vec<String>,
    label: Option<String>,
    id: Option<String>,
}

/// Checks a magnet link: it must name a BitTorrent v1 info-hash
/// (`xt=urn:btih:`).
fn check_magnet(url: &str) -> Result<()> {
    let query = url
        .split_once('?')
        .map(|(_, q)| q)
        .context("magnet link without a query")?;
    ensure!(
        query.split('&').any(|part| part
            .strip_prefix("xt=urn:btih:")
            .is_some_and(|hash| !hash.is_empty())),
        "magnet link without a BitTorrent info-hash"
    );
    Ok(())
}

/// Checks the transport fields and fills in their defaults. The fields
/// that only a `[[source]]` has stay at their defaults.
fn transport(t: TransportFields) -> Result<Source> {
    let scheme = Scheme::of(&t.url)?;
    let container = scheme.is_torrent() || t.url.ends_with('/');
    let kind = match (t.kind, scheme) {
        (Some(kind), _) => kind,
        (None, _) if container || scheme.is_provider() => SourceKind::Listing,
        (None, _) => SourceKind::File,
    };
    match scheme {
        Scheme::Magnet => check_magnet(&t.url)?,
        Scheme::Torrent => ensure!(
            t.url.starts_with("torrent://") && t.url.len() > "torrent://".len(),
            "{:?} is not a torrent:// URL",
            t.url
        ),
        Scheme::LexaloffleBbs => {
            ensure!(
                t.url == "lexaloffle-bbs:featured",
                "the Lexaloffle BBS has only the list lexaloffle-bbs:featured"
            );
            ensure!(
                kind == SourceKind::Listing
                    && t.path.is_empty()
                    && t.archive.is_none()
                    && t.depth == 0,
                "lexaloffle-bbs: takes no as, path, depth or archive"
            );
        }
        _ => {}
    }
    ensure!(
        t.path.is_empty() || (t.path.ends_with('/') && !t.path.starts_with('/')),
        "path {:?} must be empty or a relative folder that ends with '/'",
        t.path
    );
    if scheme.is_torrent() {
        ensure!(
            matches!(kind, SourceKind::Listing | SourceKind::Archive),
            "a torrent is a container: as must be listing or archive"
        );
    }
    match kind {
        SourceKind::Archive if container => ensure!(
            t.archive.is_some(),
            "as = \"archive\" on a container needs archive, the zip's path in it"
        ),
        SourceKind::Archive => ensure!(
            t.archive.is_none(),
            "archive names a zip inside a container, and {:?} is a file",
            t.url
        ),
        _ => ensure!(
            t.archive.is_none(),
            "archive works only with as = \"archive\""
        ),
    }
    if let Some(archive) = &t.archive {
        ensure!(
            !archive.starts_with('/') && archive.to_ascii_lowercase().ends_with(".zip"),
            "archive {archive:?} must be a path from the container's root to a .zip"
        );
    }
    ensure!(
        t.depth == 0 || matches!(kind, SourceKind::Listing | SourceKind::Archive),
        "depth works only with a listing or an archive"
    );
    let globs = |patterns: Vec<String>| {
        patterns
            .iter()
            .map(|p| Glob::new(p))
            .collect::<Result<Vec<_>>>()
    };
    let id = match t.id {
        Some(id) => {
            ensure!(!id.is_empty(), "id must not be empty");
            id
        }
        None => format!(
            "{:016x}",
            fnv1a(
                format!(
                    "{}\0{}\0{}",
                    t.url,
                    t.path,
                    t.archive.as_deref().unwrap_or("")
                )
                .as_bytes()
            )
        ),
    };
    Ok(Source {
        id,
        url: t.url,
        scheme,
        kind,
        path: t.path,
        depth: t.depth,
        archive: t.archive,
        include: globs(t.include)?,
        exclude: globs(t.exclude)?,
        label: t.label,
        install: Install::Keep,
        core: None,
        sets: None,
    })
}

/// Parses the text of a `.kiln.toml`.
pub fn parse(text: &str) -> Result<SourceFile> {
    let doc: Document = toml::from_str(text).context("reading the TOML")?;
    ensure!(
        doc.format == FORMAT,
        "format {} is not {FORMAT}, the one this Kiln reads",
        doc.format
    );
    let mut file = SourceFile::default();
    if let Some(systems) = &doc.systems {
        for &id in systems {
            ensure!(
                crate::systems::entry(id).is_some(),
                "systems: {id} is not a ScreenScraper or Kiln system"
            );
        }
    }
    file.systems = doc.systems.filter(|s| !s.is_empty());
    file.emulator = doc.emulator.filter(|e| !e.is_empty());
    for (i, s) in doc.source.into_iter().enumerate() {
        let n = i + 1;
        let mut source = transport(TransportFields {
            url: s.url,
            kind: s.kind,
            path: s.path,
            depth: s.depth,
            archive: s.archive,
            include: s.include,
            exclude: s.exclude,
            label: s.label,
            id: s.id,
        })
        .with_context(|| format!("source {n}"))?;
        source.install = s.install;
        source.core = s.core;
        source.sets = s.sets.map(SetList::from);
        if source.scheme.is_provider() {
            ensure!(
                source.install == Install::Keep && source.sets.is_none(),
                "source {n}: lexaloffle-bbs: takes no install or sets"
            );
        }
        file.sources.push(source);
    }
    for (i, p) in doc.patches.into_iter().enumerate() {
        let source = transport(TransportFields {
            url: p.url,
            kind: p.kind,
            path: p.path,
            depth: p.depth,
            archive: p.archive,
            include: p.include,
            exclude: p.exclude,
            label: p.label,
            id: p.id,
        })
        .with_context(|| format!("patches {}", i + 1))?;
        ensure!(
            !source.scheme.is_provider(),
            "patches {}: a provider has no patches",
            i + 1
        );
        file.patches.push(PatchSource {
            source,
            catalogue: p.catalogue.filter(|c| !c.is_empty()),
            dir: PathBuf::new(),
        });
    }
    let mut ids: Vec<&str> = file
        .sources
        .iter()
        .chain(file.patches.iter().map(|p| &p.source))
        .map(|s| s.id.as_str())
        .collect();
    ids.sort_unstable();
    if let Some(w) = ids.windows(2).find(|w| w[0] == w[1]) {
        bail!("two sources have the id {:?}", w[0]);
    }
    Ok(file)
}

/// The sources of one content folder, merged from its files on every card.
#[derive(Debug, Default)]
pub struct Folder {
    /// The systems of the first file that names them.
    pub systems: Option<Vec<u32>>,
    /// The emulator of the first file that names one.
    pub emulator: Option<String>,
    pub sources: Vec<Source>,
    pub patches: Vec<PatchSource>,
    /// One line per file that could not be read: its path and the error.
    pub errors: Vec<String>,
}

impl Folder {
    /// Reads `.kiln.toml` in each of `dirs`, in card order. A
    /// missing file is no error. `rom` says whether the folder is a ROM
    /// folder: only those take `core` and `sets`.
    pub fn load(dirs: &[PathBuf], rom: bool) -> Folder {
        let mut folder = Folder::default();
        for dir in dirs {
            let path = dir.join(FILE);
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    folder.errors.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            match parse(&text).and_then(|f| {
                if !rom {
                    ensure!(
                        f.sources
                            .iter()
                            .all(|s| s.core.is_none() && s.sets.is_none()),
                        "core and sets work only in a ROM folder"
                    );
                }
                Ok(f)
            }) {
                Ok(file) => folder.add(file, dir),
                Err(e) => {
                    tracing::warn!("{}: {e:#}", path.display());
                    folder.errors.push(format!("{}: {e:#}", path.display()));
                }
            }
        }
        folder
    }

    /// Adds the tables of `file`, read in `dir`, leaving out the sources
    /// the folder already has.
    pub fn add(&mut self, file: SourceFile, dir: &Path) {
        if self.systems.is_none() {
            self.systems = file.systems;
        }
        if self.emulator.is_none() {
            self.emulator = file.emulator;
        }
        for s in file.sources {
            if !self.sources.iter().any(|o| o.dedup_key() == s.dedup_key()) {
                self.sources.push(s);
            }
        }
        for mut p in file.patches {
            if !self
                .patches
                .iter()
                .any(|o| o.source.dedup_key() == p.source.dedup_key())
            {
                p.dir = dir.to_path_buf();
                self.patches.push(p);
            }
        }
    }

    /// A folder from the text of one file, for the tests.
    #[cfg(test)]
    pub fn from_toml(text: &str) -> Folder {
        let mut folder = Folder::default();
        folder.add(parse(text).expect("test sources parse"), Path::new(""));
        folder
    }

    /// The source with this [`Source::id`].
    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    /// The `[[patches]]` table with this id.
    pub fn patch_source(&self, id: &str) -> Option<&PatchSource> {
        self.patches.iter().find(|p| p.source.id == id)
    }

    /// The set list of the folder's first source that has one: the titles
    /// of its games.
    pub fn sets(&self) -> Option<SetList> {
        self.sources.iter().find_map(|s| s.sets)
    }

    /// Whether the folder has something to download.
    pub fn has_sources(&self) -> bool {
        !self.sources.is_empty()
    }
}

/// The folder of `system` relative to a card's root: `Roms/<X>`.
pub fn rom_rel(system: &RomFolder) -> String {
    format!("Roms/{}", crate::os::rom_folder(system))
}

/// The ROM folder `rel` (see [`rom_rel`]), when it has a system.
pub fn system_of(rel: &str) -> Option<&'static RomFolder> {
    let name = rel.strip_prefix("Roms/")?;
    (!name.contains('/')).then(|| RomFolder::by_id(name))?
}

/// `text`, the text of a `.kiln.toml`, with its top-level `systems` and
/// `emulator` keys set to `systems` and `emulator`, or left out for
/// `None`. The rest of the text stays as it is: only the lines before the
/// first table change, and the new keys go after `format`.
pub fn with_settings(text: &str, systems: Option<&[u32]>, emulator: Option<&str>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let first_table = lines
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .unwrap_or(lines.len());
    let key = |line: &str| {
        let line = line.trim_start();
        line.split_once('=')
            .map(|(k, _)| k.trim().to_owned())
            .filter(|k| !k.starts_with('#'))
    };
    let mut head: Vec<String> = Vec::new();
    let mut in_array = false;
    for line in &lines[..first_table] {
        if in_array {
            in_array = !line.contains(']');
            continue;
        }
        match key(line).as_deref() {
            Some("systems") => in_array = line.contains('[') && !line.contains(']'),
            Some("emulator") => {}
            _ => head.push((*line).to_owned()),
        }
    }
    let mut keys = Vec::new();
    if let Some(systems) = systems.filter(|s| !s.is_empty()) {
        let ids: Vec<String> = systems.iter().map(u32::to_string).collect();
        keys.push(format!("systems = [{}]", ids.join(", ")));
    }
    if let Some(emulator) = emulator.filter(|e| !e.is_empty()) {
        let quoted = emulator.replace('\\', "\\\\").replace('"', "\\\"");
        keys.push(format!("emulator = \"{quoted}\""));
    }
    let at = match head
        .iter()
        .position(|l| key(l).as_deref() == Some("format"))
    {
        Some(i) => i + 1,
        None => {
            head.insert(0, format!("format = {FORMAT}"));
            1
        }
    };
    head.splice(at..at, keys);
    let mut out = head.join("\n");
    out.push('\n');
    for line in &lines[first_table..] {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Writes `systems` and `emulator` in the `.kiln.toml` of `dir`, a folder
/// on a card, keeping the rest of the file. The new text must parse, and
/// it replaces the old file at once.
pub fn write_settings(dir: &Path, systems: Option<&[u32]>, emulator: Option<&str>) -> Result<()> {
    let path = dir.join(FILE);
    let old = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let text = with_settings(&old, systems, emulator);
    parse(&text).context("the new settings do not parse")?;
    std::fs::create_dir_all(dir)?;
    crate::fsutil::write_atomic(&path, text.as_bytes())
}

/// The folders read so far, by their path relative to a card's root. The
/// pages ask for a folder's sources at every render, and the cards are read
/// only once per folder, until [`reload`].
static FOLDERS: Mutex<Option<HashMap<String, Arc<Folder>>>> = Mutex::new(None);

/// The sources of the content folder `rel` on the cards in the console.
pub fn folder(rel: &str) -> Arc<Folder> {
    let mut folders = FOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    let folders = folders.get_or_insert_with(HashMap::new);
    if let Some(f) = folders.get(rel) {
        return f.clone();
    }
    let cards = crate::paths::mounted_cards(&crate::os::card_slots());
    // The network tests read the real sources, from the tree that
    // `KILN_SOURCES_DIR` names.
    #[cfg(test)]
    let cards = std::env::var_os("KILN_SOURCES_DIR").map_or(cards, |d| vec![PathBuf::from(d)]);
    let dirs: Vec<PathBuf> = cards.iter().map(|c| c.join(rel)).collect();
    let f = Arc::new(Folder::load(&dirs, rel.starts_with("Roms/")));
    folders.insert(rel.to_owned(), f.clone());
    f
}

/// Makes [`folder`] give `f` for `rel`, for the tests that run the worker
/// without a card.
#[cfg(test)]
pub fn set_test_folder(rel: &str, f: Folder) {
    let mut folders = FOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    folders
        .get_or_insert_with(HashMap::new)
        .insert(rel.to_owned(), Arc::new(f));
}

/// The sources of `system`'s ROM folder.
pub fn rom_folder(system: &RomFolder) -> Arc<Folder> {
    folder(&rom_rel(system))
}

/// Forgets what was read for `rel`: the next [`folder`] reads its files
/// again ("Refresh download list").
pub fn reload(rel: &str) {
    if let Some(folders) = FOLDERS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        folders.remove(rel);
    }
}

/// The sources of `system`'s ROM folder in the tree of source files that
/// `KILN_SOURCES_DIR` names, laid out like an SD card, for the tests that
/// use the real sources. `None` when that is not set.
#[cfg(test)]
pub fn test_folder(system: &RomFolder) -> Option<Folder> {
    let tree = PathBuf::from(std::env::var_os("KILN_SOURCES_DIR")?);
    Some(Folder::load(&[tree.join(rom_rel(system))], true))
}

/// A content folder that is not a ROM folder (`BIOS/`, `Media/Music/`),
/// found by [`content_folders`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentFolder {
    /// The path relative to a card's root, with `/` between its parts.
    pub rel: String,
    /// The folder on each card that has its `.kiln.toml`, in card
    /// order.
    pub dirs: Vec<PathBuf>,
}

impl ContentFolder {
    /// The folder's sources, as [`folder`] reads them.
    pub fn sources(&self) -> Arc<Folder> {
        folder(&self.rel)
    }
}

/// The content folders of `cards` other than the ROM folders: the folders
/// right under a card's root, and one level below them, that have a
/// `.kiln.toml`. `Roms/` and hidden folders are left out. A folder
/// on several cards is one [`ContentFolder`]. Sorted by path.
pub fn content_folders(cards: &[PathBuf]) -> Vec<ContentFolder> {
    let mut found: Vec<ContentFolder> = Vec::new();
    let mut add = |rel: String, dir: PathBuf| {
        if !dir.join(FILE).is_file() {
            return;
        }
        match found.iter_mut().find(|f| f.rel == rel) {
            Some(f) => f.dirs.push(dir),
            None => found.push(ContentFolder {
                rel,
                dirs: vec![dir],
            }),
        }
    };
    let subdirs = |dir: &Path| -> Vec<(String, PathBuf)> {
        let mut dirs: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                (!name.starts_with('.')).then(|| (name, e.path()))
            })
            .collect();
        dirs.sort();
        dirs
    };
    for card in cards {
        for (name, dir) in subdirs(card) {
            if name.eq_ignore_ascii_case("Roms") {
                continue;
            }
            for (sub, subdir) in subdirs(&dir) {
                add(format!("{name}/{sub}"), subdir);
            }
            add(name, dir);
        }
    }
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_keep_the_sources() {
        let text = "# My folder\nformat = 1\nsystems = [\n  21,\n]\n\n[[source]]\n\
                    # a comment\nurl = \"https://x.test/a.zip\"\nas = \"file\"\n";
        let new = with_settings(text, Some(&[21, 2]), Some("Emu/GG"));
        assert_eq!(
            new,
            "# My folder\nformat = 1\nsystems = [21, 2]\nemulator = \"Emu/GG\"\n\n[[source]]\n\
             # a comment\nurl = \"https://x.test/a.zip\"\nas = \"file\"\n"
        );
        let file = parse(&new).expect("parses");
        assert_eq!(file.systems, Some(vec![21, 2]));
        assert_eq!(file.emulator.as_deref(), Some("Emu/GG"));
        assert_eq!(file.sources.len(), 1);
        let back = with_settings(&new, None, None);
        assert_eq!(parse(&back).expect("parses").systems, None);
        assert!(back.contains("[[source]]") && back.contains("# a comment"));
        assert_eq!(
            with_settings("", Some(&[9]), None),
            "format = 1\nsystems = [9]\n"
        );
        assert!(parse("format = 1\nsystems = [999999]\n").is_err());
    }

    const HASH: &str = "0123456789abcdef0123";

    fn one(source: &str) -> Result<Source> {
        let file = parse(&format!("format = 1\n[[source]]\n{source}"))?;
        Ok(file.sources.into_iter().next().expect("one source"))
    }

    #[test]
    fn parses_every_field() {
        let s = one(r#"
            url = "torrent://x.invalid/a%20b.torrent"
            as = "archive"
            path = "roms/"
            depth = 2
            archive = "Set/set.zip"
            include = ["*.zip", "*.7z"]
            exclude = ["*(Beta)*"]
            label = "Aftermarket"
            install = "extract"
            core = "fbneo_libretro"
            sets = "mame-naomi"
            id = "naomi"
        "#)
        .expect("parses");
        assert_eq!(s.id, "naomi");
        assert_eq!(s.scheme, Scheme::Torrent);
        assert_eq!(s.kind, SourceKind::Archive);
        assert_eq!(s.path, "roms/");
        assert_eq!(s.depth, 2);
        assert_eq!(s.archive.as_deref(), Some("Set/set.zip"));
        assert_eq!(s.include.len(), 2);
        assert_eq!(s.exclude[0].as_str(), "*(Beta)*");
        assert_eq!(s.label.as_deref(), Some("Aftermarket"));
        assert_eq!(s.install, Install::Extract);
        assert_eq!(s.core.as_deref(), Some("fbneo_libretro"));
        assert_eq!(s.sets, Some(SetList::Naomi));
        assert_eq!(s.locator(), "https://x.invalid/a%20b.torrent");
    }

    #[test]
    fn fills_in_the_defaults() {
        let s = one(r#"url = "torrent://x.invalid/a.torrent""#).expect("parses");
        assert_eq!(s.kind, SourceKind::Listing);
        assert_eq!(s.path, "");
        assert_eq!(s.depth, 0);
        assert_eq!(s.archive, None);
        assert!(s.include.is_empty() && s.exclude.is_empty());
        assert_eq!(s.label, None);
        assert_eq!(s.install, Install::Keep);
        assert_eq!(s.core, None);
        assert_eq!(s.sets, None);
        assert_eq!(s.id.len(), 16);
    }

    #[test]
    fn as_defaults_to_the_shape_of_the_url() {
        let kind = |url: &str| one(&format!("url = {url:?}")).expect("parses").kind;
        assert_eq!(kind("https://x.invalid/roms/"), SourceKind::Listing);
        assert_eq!(kind("https://x.invalid/bios.zip"), SourceKind::File);
        assert_eq!(kind("webdavs://nas.local/roms/"), SourceKind::Listing);
        assert_eq!(kind("sftp://nas.local/a.bin"), SourceKind::File);
        assert_eq!(
            kind(&format!("magnet:?xt=urn:btih:{HASH}")),
            SourceKind::Listing
        );
        assert_eq!(kind("lexaloffle-bbs:featured"), SourceKind::Listing);
        let index = one(r#"url = "https://x.invalid/index.tsv"
            as = "index""#)
        .expect("parses");
        assert_eq!(index.kind, SourceKind::Index);
    }

    #[test]
    fn knows_every_scheme() {
        for (url, scheme) in [
            ("torrent://h/a.torrent", Scheme::Torrent),
            ("magnet:?xt=urn:btih:00", Scheme::Magnet),
            ("http://h/", Scheme::Http),
            ("https://h/", Scheme::Https),
            ("webdav://h/", Scheme::Webdav),
            ("webdavs://h/", Scheme::Webdavs),
            ("ftp://h/", Scheme::Ftp),
            ("ftps://h/", Scheme::Ftps),
            ("sftp://h/", Scheme::Sftp),
            ("smb://h/", Scheme::Smb),
            ("lexaloffle-bbs:featured", Scheme::LexaloffleBbs),
        ] {
            assert_eq!(Scheme::of(url).unwrap(), scheme);
            assert!(url.starts_with(scheme.name()));
        }
        assert!(Scheme::of("gopher://h/").is_err());
        assert!(Scheme::of("no scheme").is_err());
    }

    #[test]
    fn ids_hash_url_path_and_archive() {
        let a = one(r#"url = "torrent://x/a.torrent""#).unwrap();
        let b = one(r#"url = "torrent://x/a.torrent"
            path = "b/""#)
        .unwrap();
        let c = one(r#"url = "torrent://x/a.torrent"
            label = "Other""#)
        .unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(a.id, c.id, "the label is not part of the id");
        assert_eq!(a.id, one(r#"url = "torrent://x/a.torrent""#).unwrap().id);
    }

    #[test]
    fn cache_names_follow_the_locator() {
        let a = one(r#"url = "torrent://x/a.torrent""#).unwrap();
        let b = one(r#"url = "torrent://x/b.torrent""#).unwrap();
        let name = |s: &Source| torrent_cache_name(&s.locator());
        assert_ne!(name(&a), name(&b));
        // The same hash as the https URL had in the old package.
        assert_eq!(
            name(&a),
            format!("{:016x}.torrent", fnv1a(b"https://x/a.torrent"))
        );
    }

    #[test]
    fn refuses_bad_sources() {
        for bad in [
            // Unknown scheme and field.
            r#"url = "gopher://x/""#,
            r#"url = "torrent://x/a.torrent"
               colour = "red""#,
            // Missing url.
            r#"path = "a/""#,
            // Paths.
            r#"url = "torrent://x/a.torrent"
               path = "no-slash""#,
            r#"url = "torrent://x/a.torrent"
               path = "/abs/""#,
            // Archives.
            r#"url = "torrent://x/a.torrent"
               archive = "a.zip""#,
            r#"url = "torrent://x/a.torrent"
               as = "archive""#,
            r#"url = "torrent://x/a.torrent"
               as = "archive"
               archive = "a.7z""#,
            r#"url = "torrent://x/a.torrent"
               as = "archive"
               archive = "/a.zip""#,
            r#"url = "https://x/a.zip"
               as = "archive"
               archive = "b.zip""#,
            // A torrent is a container.
            r#"url = "torrent://x/a.torrent"
               as = "file""#,
            r#"url = "torrent://x/a.torrent"
               as = "index""#,
            r#"url = "torrent://""#,
            // Magnets.
            r#"url = "magnet:?dn=no-hash""#,
            r#"url = "magnet:?xt=urn:btih:""#,
            // Depth on a file.
            r#"url = "https://x/a.zip"
               depth = 1"#,
            // Bad values.
            r#"url = "torrent://x/a.torrent"
               as = "folder""#,
            r#"url = "torrent://x/a.torrent"
               install = "unzip""#,
            r#"url = "torrent://x/a.torrent"
               sets = "mame""#,
            r#"url = "torrent://x/a.torrent"
               include = ["[a"]"#,
            r#"url = "torrent://x/a.torrent"
               id = """#,
            // The provider.
            r#"url = "lexaloffle-bbs:new""#,
            r#"url = "lexaloffle-bbs:featured"
               path = "a/""#,
            r#"url = "lexaloffle-bbs:featured"
               install = "extract""#,
        ] {
            assert!(one(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn refuses_other_formats_and_duplicate_ids() {
        assert!(parse("format = 2").is_err());
        assert!(parse("").is_err());
        assert!(parse("format = 1").is_ok_and(|f| f.sources.is_empty()));
        let dup = r#"format = 1
            [[source]]
            url = "torrent://x/a.torrent"
            id = "a"
            [[patches]]
            url = "torrent://x/b.torrent"
            id = "a""#;
        assert!(parse(dup).is_err());
    }

    #[test]
    fn parses_patches() {
        let file = parse(
            r#"format = 1
            [[patches]]
            url = "torrent://x/rhdn.torrent"
            as = "archive"
            archive = "Internet Archive/rhdn.zip"
            catalogue = ".kiln-patches.tsv"
            [[patches]]
            url = "webdavs://nas.local/patches/"
            "#,
        )
        .expect("parses");
        let p = &file.patches[0];
        assert_eq!(p.source.kind, SourceKind::Archive);
        assert_eq!(p.catalogue.as_deref(), Some(".kiln-patches.tsv"));
        assert_eq!(file.patches[1].catalogue, None);
        assert_eq!(file.patches[1].source.kind, SourceKind::Listing);
        let bad = r#"format = 1
            [[patches]]
            url = "torrent://x/rhdn.torrent"
            core = "x""#;
        assert!(parse(bad).is_err(), "patches take no core");
    }

    #[test]
    fn catalogues_are_relative_to_their_file() {
        let mut p = parse(
            r#"format = 1
            [[patches]]
            url = "torrent://x/rhdn.torrent"
            catalogue = ".kiln-patches.tsv""#,
        )
        .unwrap()
        .patches
        .remove(0);
        p.dir = PathBuf::from("/card/Roms/GB");
        assert_eq!(
            p.catalogue_path(),
            Some(PathBuf::from("/card/Roms/GB/.kiln-patches.tsv"))
        );
        p.catalogue = Some("https://x/patches.tsv".into());
        assert_eq!(p.catalogue_path(), None);
    }

    #[test]
    fn filters_by_depth_and_globs() {
        let s = one(r#"url = "torrent://x/a.torrent"
            include = ["*.zip"]
            exclude = ["*(Beta)*"]"#)
        .unwrap();
        assert!(s.wants("Game (USA).zip"));
        assert!(s.wants("GAME (USA).ZIP"));
        assert!(!s.wants("Game (USA) (Beta).zip"));
        assert!(!s.wants("Game (USA).txt"));
        assert!(!s.wants("sub/Game (USA).zip"), "depth 0 reads one folder");
        assert!(!s.wants(""));
        let deep = one(r#"url = "torrent://x/a.torrent"
            depth = 1"#)
        .unwrap();
        assert!(deep.wants("sub/a.bin"));
        assert!(!deep.wants("sub/sub/a.bin"));
        assert!(!deep.wants("sub/"), "a zip's folder entry is no file");
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-sources-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn merges_the_cards_and_drops_duplicates() {
        let root = temp("merge");
        let (a, b) = (root.join("a/Roms/GB"), root.join("b/Roms/GB"));
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            a.join(FILE),
            r#"format = 1
            [[source]]
            url = "torrent://x/set.torrent"
            path = "GB/"
            [[patches]]
            url = "torrent://x/rhdn.torrent"
            catalogue = ".kiln-patches.tsv""#,
        )
        .unwrap();
        std::fs::write(
            b.join(FILE),
            r#"format = 1
            [[source]]
            url = "torrent://x/set.torrent"
            path = "GB/"
            label = "Same source"
            [[source]]
            url = "torrent://x/set.torrent"
            path = "GB (Aftermarket)/"
            [[patches]]
            url = "torrent://x/rhdn.torrent"
            catalogue = "other.tsv""#,
        )
        .unwrap();
        let f = Folder::load(&[a.clone(), b.clone(), root.join("missing")], true);
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        assert_eq!(f.sources.len(), 2);
        assert_eq!(f.sources[0].label, None, "the first card's copy stays");
        assert_eq!(f.sources[1].path, "GB (Aftermarket)/");
        assert_eq!(f.patches.len(), 1);
        assert_eq!(f.patches[0].dir, a);
        assert!(f.source(&f.sources[1].id).is_some());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_bad_file_is_an_error_of_its_folder() {
        let root = temp("bad");
        std::fs::write(root.join(FILE), "format = 2").unwrap();
        let f = Folder::load(std::slice::from_ref(&root), true);
        assert!(f.sources.is_empty());
        assert_eq!(f.errors.len(), 1);
        assert!(f.errors[0].contains("format 2"), "{}", f.errors[0]);
        // Only ROM folders take core and sets.
        std::fs::write(
            root.join(FILE),
            r#"format = 1
            [[source]]
            url = "https://x/bios.zip"
            core = "x""#,
        )
        .unwrap();
        assert_eq!(
            Folder::load(std::slice::from_ref(&root), false)
                .errors
                .len(),
            1
        );
        assert!(
            Folder::load(std::slice::from_ref(&root), true)
                .errors
                .is_empty()
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn finds_the_content_folders() {
        let root = temp("content");
        let card = root.join("card");
        let card2 = root.join("card2");
        let with_file = |rel: &str, card: &Path| {
            let dir = card.join(rel);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(FILE), "format = 1").unwrap();
        };
        with_file("BIOS", &card);
        with_file("BIOS", &card2);
        with_file("Media/Music", &card);
        with_file("Roms/GB", &card);
        with_file(".hidden", &card);
        with_file("A/B/C", &card);
        std::fs::create_dir_all(card.join("Empty")).unwrap();
        let found = content_folders(&[card.clone(), card2.clone()]);
        let rels: Vec<&str> = found.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["BIOS", "Media/Music"]);
        assert_eq!(found[0].dirs, [card.join("BIOS"), card2.join("BIOS")]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Every `.kiln.toml` of the tree that `KILN_SOURCES_DIR` names
    /// parses, with no error.
    #[test]
    #[ignore = "needs the source files of KILN_SOURCES_DIR"]
    fn real_sources_parse() {
        let tree = std::env::var_os("KILN_SOURCES_DIR").expect("KILN_SOURCES_DIR is set");
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = e.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if e.file_name() == FILE {
                    found.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(Path::new(&tree), &mut files);
        assert!(!files.is_empty(), "no {FILE} in the tree");
        for file in &files {
            let dir = file.parent().unwrap();
            let rom = dir.parent().is_some_and(|p| p.ends_with("Roms"));
            let f = Folder::load(&[dir.to_path_buf()], rom);
            assert!(f.errors.is_empty(), "{:?}", f.errors);
            for p in &f.patches {
                if let Some(c) = p.catalogue_path() {
                    assert!(c.is_file(), "{} is missing", c.display());
                }
            }
        }
        eprintln!("{} files parse", files.len());
    }

    #[test]
    fn rom_folders_map_to_systems() {
        let gb = RomFolder::by_id("GB").unwrap();
        assert_eq!(rom_rel(gb), format!("Roms/{}", crate::os::rom_folder(gb)));
        assert_eq!(system_of(&rom_rel(gb)).map(|s| s.id), Some("GB"));
        assert!(system_of("BIOS").is_none());
    }
}
