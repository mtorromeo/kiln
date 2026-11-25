//! The catalogue of a folder, built from the catalogues of its sources.
//!
//! Each source's catalogue is cached as `cache/<key>.tsv`
//! ([`catalogue_path`]). The key names what Kiln reads from the resource,
//! not the source's filters: the whole file list of a torrent, a listing's
//! folder and depth, an index file, a zip. So two folders over the same
//! torrent, such as the FinalBurn Neo systems, share one file. The cache
//! keeps every file it read, and [`read_catalogue`] applies the source's
//! `path`, `depth`, `include` and `exclude` ([`catalogue_name`]) line by
//! line, so the RAM holds only the rows kept, at most
//! [`crate::os::Caps::catalogue_rows`] of them. The files that a source's
//! `sets` adds to a game come from the whole resource.
//!
//! A torrent's file list is read from its `.torrent`, and the file index is
//! what the downloader selects. Every other transport gives its files
//! through [`fetch_catalogue`]: the folders of a listing
//! ([`transport::Transport::list`]), the rows of an index file, the entries
//! of a zip, the one file of `as = "file"`, or the carts of the Lexaloffle
//! BBS.
//!
//! A folder's catalogue ([`load`]) is the union of its sources'. A file
//! that two sources have under the same name and label is one entry, and
//! the later sources are its fallbacks ([`Entry::alts`]), in the order of
//! the sources in the file. A source that fails gives an error in
//! [`Index::errors`] and the others still give their rows.
//!
//! For an index file and an HTTP listing, [`load`] with
//! [`IndexMode::Revalidate`] asks the server once a day whether the
//! resource changed ([`transport::validate`]), and reads it again when it
//! did. The cache file's modification time is when it was last checked.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};

use crate::finder::model::glob;
use crate::finder::model::indexfile;
use crate::finder::model::names::{self, Category, Flags};
use crate::finder::model::sources::{Folder, Scheme, Source, SourceKind, fnv1a};
use crate::finder::model::systems::SetList;
use crate::finder::opener;
#[cfg(test)]
use crate::finder::torrent::TorrentFile;
use crate::finder::torrent::walk_files;
use crate::finder::torrentzip::Archives;
use crate::finder::transport::Progress;
use crate::finder::transport::bbs_lister;
use crate::finder::transport::{self, RemoteFile, Validated};

/// The first column of a cached catalogue's first line: the format.
const CATALOGUE_VERSION: &str = "kiln-catalogue 1";

/// How long a cached index or HTTP listing is used before [`load`] asks
/// the server whether it changed.
pub const REVALIDATE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Where a folder's catalogue may come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexMode {
    /// Only the local caches (global search).
    CachedOnly,
    /// The caches, and the sources not cached yet.
    FetchIfMissing,
    /// As [`IndexMode::FetchIfMissing`], and an index file or HTTP listing
    /// cached more than a day ago is checked with the server. The UI asks
    /// for it when a folder opens with Wi-Fi up.
    Revalidate,
    /// Every source read again ("Refresh download list").
    Refresh,
}

/// A downloadable file.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Index into the folder's sources
    /// ([`crate::finder::model::sources::Folder::sources`]).
    pub source: u8,
    pub size: u64,
    /// File name in the source (`Tetris (World) (Rev 1).zip`).
    pub name: Box<str>,
    /// Display label when it differs from the file name (FBNeo titles).
    title: Option<Box<str>>,
    pub flags: Flags,
    /// Game this entry is a version of: entries whose labels share a title
    /// share it. Ids follow the first appearance in the sorted list.
    pub group: u32,
    /// Set for a PICO-8 cart from the BBS, which has no torrent.
    pub cart: Option<Box<CartInfo>>,
    /// The file's own URL, from an index row.
    pub url: Option<Box<str>>,
    /// The CRC-32 the download is checked against, from an index row.
    pub crc32: Option<u32>,
    /// The index row's label, which overrides the source's.
    pub tag: Option<Box<str>>,
    /// The same file in the folder's later sources, in their order: where
    /// a failed download goes on.
    pub alts: Vec<Alt>,
}

/// The same file as an [`Entry`] in another source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alt {
    pub source: u8,
    pub size: u64,
    pub url: Option<Box<str>>,
    pub crc32: Option<u32>,
}

/// The BBS side of a PICO-8 [`Entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CartInfo {
    /// Cart id on the BBS (`bbs_lister::cart_url`).
    pub lid: Box<str>,
    pub author: Box<str>,
}

impl Entry {
    /// Display label: the title with its tags, without extension.
    pub fn label(&self) -> &str {
        self.title
            .as_deref()
            .unwrap_or_else(|| names::strip_ext(&self.name))
    }

    /// Name without extension: the file or folder name on the SD card.
    pub fn stem(&self) -> &str {
        names::strip_ext(&self.name)
    }

    /// The label shown next to the file ("Aftermarket"): its index row's,
    /// else its source's.
    pub fn source_label<'a>(&'a self, sources: &'a [Source]) -> Option<&'a str> {
        self.tag.as_deref().or_else(|| {
            sources
                .get(usize::from(self.source))
                .and_then(|s| s.label.as_deref())
        })
    }
}

/// The downloadable files of a folder, sorted by label.
#[derive(Debug, Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    /// One line per source that could not be read, and per source file
    /// that did not parse. The entries of the other sources are there.
    pub errors: Vec<String>,
}

/// One file of a source's cached catalogue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueFile {
    /// The file's index in the torrent; 0 elsewhere.
    pub idx: u32,
    /// The path from the container's root: [`catalogue_name`] takes the
    /// source's `path` off it.
    pub path: String,
    pub size: u64,
    pub url: Option<String>,
    pub crc32: Option<u32>,
    pub label: Option<String>,
    /// The cart id and author of a PICO-8 cart.
    pub cart: Option<(String, String)>,
}

/// The name a file at `path` (from the container's root) has in the
/// source's catalogue, its path relative to [`Source::path`], or `None`
/// when the source does not list it. A file passes the source's filters
/// ([`Source::wants`]), or is a set, BIOS or CHD of the source's `sets`,
/// which come from the whole resource.
pub fn catalogue_name<'a>(source: &Source, path: &'a str) -> Option<&'a str> {
    let rel = path.strip_prefix(source.path.as_str())?;
    // An index file and the BBS name their rows themselves, subfolders
    // included: only the globs apply.
    if source.kind == SourceKind::Index || source.scheme.is_provider() {
        let wanted = !rel.is_empty()
            && (source.include.is_empty() || glob::any(&source.include, rel))
            && !glob::any(&source.exclude, rel);
        return wanted.then_some(rel);
    }
    if source.wants(rel) {
        return Some(rel);
    }
    let set = source.sets?;
    let stem = names::strip_ext(rel);
    let member = match set_members(set) {
        Some(members) => members.contains(stem) || members.contains(rel),
        None => !rel.contains('/') && set_titles(set).contains_key(stem),
    };
    member.then_some(rel)
}

/// What a source reads from its resource, which names its cache: two
/// sources that read the same files share it.
fn catalogue_key(source: &Source) -> u64 {
    let read = match (source.kind, source.scheme.is_torrent()) {
        // A torrent's whole file list, or a zip's whole directory.
        (SourceKind::Listing, true) | (SourceKind::Archive, _) => format!(
            "{}\0{:?}\0{}",
            source.url,
            source.kind,
            source.archive.as_deref().unwrap_or("")
        ),
        (SourceKind::Listing, false) => format!(
            "{}\0listing\0{}\0{}",
            source.url,
            source.path,
            listing_depth(source)
        ),
        (kind, _) => format!("{}\0{kind:?}", source.url),
    };
    fnv1a(read.as_bytes())
}

/// The cache file of `source`'s catalogue.
pub fn catalogue_path(cache_dir: &Path, source: &Source) -> PathBuf {
    cache_dir.join(format!("{:016x}.tsv", catalogue_key(source)))
}

/// How many levels below `path` a listing reads: its `depth`, and one more
/// with `sets`, where a set's CHDs are.
fn listing_depth(source: &Source) -> u32 {
    if source.sets.is_some() {
        source.depth.max(1)
    } else {
        source.depth
    }
}

/// Writes a catalogue cache file line by line, under a temporary name that
/// [`CatalogueWriter::finish`] renames.
pub struct CatalogueWriter {
    out: BufWriter<fs::File>,
    tmp: PathBuf,
    path: PathBuf,
}

impl CatalogueWriter {
    /// Starts the cache file at `path`, for the resource's `version`
    /// ([`RemoteFile::version`]) when it has one.
    pub fn create(path: &Path, version: Option<&str>) -> anyhow::Result<Self> {
        let tmp = path.with_extension("tsv.tmp");
        let file = fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        let mut out = BufWriter::new(file);
        writeln!(out, "{CATALOGUE_VERSION}\t{}", clean(version.unwrap_or("")))?;
        Ok(Self {
            out,
            tmp,
            path: path.to_path_buf(),
        })
    }

    pub fn push(&mut self, f: &CatalogueFile) -> anyhow::Result<()> {
        let (lid, author) = f
            .cart
            .as_ref()
            .map_or(("", ""), |(l, a)| (l.as_str(), a.as_str()));
        writeln!(
            self.out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            f.idx,
            f.size,
            clean(&f.path),
            clean(f.url.as_deref().unwrap_or("")),
            f.crc32.map(|c| format!("{c:08x}")).unwrap_or_default(),
            clean(f.label.as_deref().unwrap_or("")),
            clean(lid),
            clean(author),
        )?;
        Ok(())
    }

    pub fn finish(mut self) -> anyhow::Result<()> {
        self.out.flush()?;
        drop(self.out);
        fs::rename(&self.tmp, &self.path)
            .with_context(|| format!("renaming to {}", self.path.display()))
    }
}

/// `text` without tabs and line breaks, which would break a cache line.
fn clean(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(['\t', '\n', '\r']) {
        text.replace(['\t', '\n', '\r'], " ").into()
    } else {
        text.into()
    }
}

/// What a cache file says about the resource it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueHead {
    /// The resource's version when it was read.
    pub version: Option<String>,
    /// When the catalogue was read or last checked with the server.
    pub checked: SystemTime,
}

/// The first line of the cache file at `path`. `None` when there is none,
/// or it has another format.
pub fn catalogue_head(path: &Path) -> Option<CatalogueHead> {
    let file = fs::File::open(path).ok()?;
    let checked = file.metadata().and_then(|m| m.modified()).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    let (format, version) = line.trim_end_matches(['\n', '\r']).split_once('\t')?;
    (format == CATALOGUE_VERSION).then(|| CatalogueHead {
        version: (!version.is_empty()).then(|| version.to_owned()),
        checked,
    })
}

/// Marks the cache file at `path` as checked now.
fn touch(path: &Path) -> std::io::Result<()> {
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::now())
}

/// The rows of `source`, the folder's source number `source_idx`, from its
/// cache file at `path`: the files that [`catalogue_name`] keeps, at most
/// `limit`. `Ok(None)` when there is no cache file of this format.
pub fn read_catalogue(
    path: &Path,
    source: &Source,
    source_idx: u8,
    limit: usize,
) -> anyhow::Result<Option<Vec<Row>>> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut lines = std::io::BufReader::new(file).lines();
    match lines.next() {
        Some(Ok(head)) if head.split('\t').next() == Some(CATALOGUE_VERSION) => {}
        _ => return Ok(None),
    }
    let mut rows = Vec::new();
    for line in lines {
        let line = line.with_context(|| format!("reading {}", path.display()))?;
        let Some(row) = parse_line(&line, source, source_idx) else {
            continue;
        };
        if rows.len() == limit {
            tracing::warn!("the catalogue stops at {limit} files, the most this console reads");
            break;
        }
        rows.push(row);
    }
    Ok(Some(rows))
}

/// A cache line, when the source lists its file.
fn parse_line(line: &str, source: &Source, source_idx: u8) -> Option<Row> {
    let mut f = line.split('\t');
    // The file's index in its torrent: a download finds its file by name.
    let _idx = f.next()?;
    let size = f.next()?.parse().ok()?;
    let name = catalogue_name(source, f.next()?)?;
    let some = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(Box::from);
    let url = some(f.next());
    let crc32 = f.next().and_then(|c| u32::from_str_radix(c, 16).ok());
    let tag = some(f.next());
    let cart = match (some(f.next()), f.next()) {
        (Some(lid), author) => Some(Box::new(CartInfo {
            lid,
            author: author.unwrap_or("").into(),
        })),
        (None, _) => None,
    };
    Some(Row {
        source: source_idx,
        size,
        name: name.into(),
        url,
        crc32,
        tag,
        cart,
    })
}

/// A source as the folder's download section names it: its label, else
/// its URL without a password.
pub fn source_name(source: &Source) -> String {
    if let Some(label) = &source.label {
        return label.clone();
    }
    match url::Url::parse(&source.url) {
        Ok(mut u) if u.password().is_some() => {
            let _ = u.set_password(None);
            u.to_string()
        }
        _ => source.url.clone(),
    }
}

/// Whether [`IndexMode::Revalidate`] checks `source` with its server: an
/// index file, or an HTTP listing.
fn revalidates(source: &Source) -> bool {
    source.kind == SourceKind::Index
        || (source.kind == SourceKind::Listing
            && matches!(source.scheme, Scheme::Http | Scheme::Https))
}

/// The URL whose version tells whether `source`'s catalogue changed.
fn validated_url(source: &Source) -> anyhow::Result<String> {
    match source.kind {
        SourceKind::Listing if !source.path.is_empty() => {
            transport::join_url(&source.url, &source.path)
        }
        _ => Ok(source.url.clone()),
    }
}

/// The catalogue of the folder `rel` with the sources of `folder`: each
/// source's cached catalogue, read from its resource when `mode` says so,
/// then [`Index::from_rows`]. `Ok(None)` with [`IndexMode::CachedOnly`]
/// when no source is cached. At most `limit` rows come from each source.
pub async fn load(
    ctx: &transport::Context,
    archives: &Archives,
    rel: &str,
    folder: &Folder,
    mode: IndexMode,
    limit: usize,
) -> anyhow::Result<Option<Index>> {
    if !folder.has_sources() {
        match folder.errors.first() {
            Some(e) => bail!("{e}"),
            None => bail!("{rel} has no download sources"),
        }
    }
    let mut errors = folder.errors.clone();
    let mut rows = Vec::new();
    let mut read_any = false;
    // Sources that share a cache file read their resource once.
    let mut fetched: HashSet<PathBuf> = HashSet::new();
    for (i, source) in folder.sources.iter().enumerate() {
        let path = catalogue_path(&ctx.paths.cache, source);
        let head = catalogue_head(&path);
        let mut fetch = match mode {
            IndexMode::CachedOnly => false,
            IndexMode::Refresh => !fetched.contains(&path),
            IndexMode::FetchIfMissing | IndexMode::Revalidate => head.is_none(),
        };
        if let (IndexMode::Revalidate, Some(head)) = (mode, &head)
            && !fetched.contains(&path)
            && revalidates(source)
            && head.checked.elapsed().unwrap_or(Duration::MAX) > REVALIDATE_AFTER
        {
            let checked = async {
                opener::validate(&validated_url(source)?, ctx, head.version.as_deref()).await
            };
            match checked.await {
                Ok(Validated::Unchanged) => {
                    if let Err(e) = touch(&path) {
                        tracing::warn!("{}: {e}", path.display());
                    }
                }
                Ok(Validated::Changed { .. }) => fetch = true,
                // Offline or the server is down: the cached rows stay.
                Err(e) => tracing::warn!("checking {}: {e:#}", source_name(source)),
            }
        }
        if fetch {
            let refresh = mode == IndexMode::Refresh;
            match fetch_catalogue(ctx, archives, source, &path, refresh).await {
                Ok(()) => {
                    fetched.insert(path.clone());
                }
                Err(e) => {
                    tracing::warn!("{rel}: {}: {e:#}", source_name(source));
                    errors.push(format!("{}: {e:#}", source_name(source)));
                    continue;
                }
            }
        }
        let (p, s) = (path.clone(), source.clone());
        let read = tokio::task::spawn_blocking(move || read_catalogue(&p, &s, i as u8, limit))
            .await
            .context("the catalogue reader panicked")
            .and_then(|r| r);
        match read {
            Ok(Some(r)) => {
                read_any = true;
                rows.extend(r);
            }
            Ok(None) => {}
            Err(e) => errors.push(format!("{}: {e:#}", source_name(source))),
        }
    }
    if mode == IndexMode::CachedOnly && !read_any {
        return Ok(None);
    }
    if rows.is_empty() {
        if errors.is_empty() {
            bail!("no files found in the sources of {rel}");
        }
        bail!("{}", errors.join("; "));
    }
    let sources = folder.sources.clone();
    let mut index = tokio::task::spawn_blocking(move || Index::from_rows(&sources, rows))
        .await
        .context("the catalogue builder panicked")?;
    index.errors = errors;
    Ok(Some(index))
}

/// Reads the catalogue of `source` from its resource into the cache file
/// at `path`. `refresh` also downloads a cached `.torrent` and zip
/// directory again.
pub async fn fetch_catalogue(
    ctx: &transport::Context,
    archives: &Archives,
    source: &Source,
    path: &Path,
    refresh: bool,
) -> anyhow::Result<()> {
    if source.scheme.is_provider() {
        let carts = bbs_lister::fetch_list(&ctx.http).await?;
        let path = path.to_path_buf();
        return tokio::task::spawn_blocking(move || {
            let mut w = CatalogueWriter::create(&path, None)?;
            for c in carts {
                w.push(&CatalogueFile {
                    path: c.name,
                    cart: Some((c.lid, c.author)),
                    ..CatalogueFile::default()
                })?;
            }
            w.finish()
        })
        .await?;
    }
    match source.kind {
        SourceKind::Listing if source.scheme.is_torrent() => {
            let torrent = crate::finder::torrent::fetch_torrent(
                &ctx.paths,
                &ctx.http,
                ctx.session.as_ref(),
                source,
                refresh,
            )
            .await?;
            let (path, locator) = (path.to_path_buf(), source.locator());
            tokio::task::spawn_blocking(move || {
                let mut w = CatalogueWriter::create(&path, None)?;
                let mut failed = None;
                walk_files(&torrent, |idx, p, len| {
                    let f = CatalogueFile {
                        idx,
                        path: p,
                        size: len,
                        ..CatalogueFile::default()
                    };
                    match w.push(&f) {
                        Ok(()) => true,
                        Err(e) => {
                            failed = Some(e);
                            false
                        }
                    }
                })
                .with_context(|| format!("parsing {locator}"))?;
                if let Some(e) = failed {
                    return Err(e);
                }
                w.finish()
            })
            .await?
        }
        SourceKind::Archive => {
            let entries = archives
                .directory(ctx.session.as_ref(), source, &Progress::default(), refresh)
                .await?;
            let path = path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let mut w = CatalogueWriter::create(&path, None)?;
                for e in entries.iter().filter(|e| !e.name.ends_with('/')) {
                    w.push(&CatalogueFile {
                        path: e.name.clone(),
                        size: e.size,
                        crc32: e.crc32,
                        ..CatalogueFile::default()
                    })?;
                }
                w.finish()
            })
            .await?
        }
        SourceKind::Index => {
            let version = current_version(ctx, source).await;
            let tmp = path.with_extension("tsv.new");
            let mut w = CatalogueWriter::create(&tmp, version.as_deref())?;
            let prefix = source.path.clone();
            let mut failed = None;
            index_rows(ctx, source, usize::MAX, |row| {
                let f = CatalogueFile {
                    path: format!("{prefix}{}", row.name),
                    size: row.size,
                    url: Some(row.url.clone()),
                    crc32: row.crc32,
                    label: row.label.clone(),
                    ..CatalogueFile::default()
                };
                if let Err(e) = w.push(&f) {
                    failed.get_or_insert(e);
                }
                false
            })
            .await?;
            if let Some(e) = failed {
                return Err(e);
            }
            w.finish()?;
            fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))
        }
        SourceKind::File => {
            let t = opener::open(&source.url, ctx)?;
            let file = transport::root_file(t.as_ref()).await?;
            let name = file_name(&source.url)?;
            let mut w = CatalogueWriter::create(path, file.version.as_deref())?;
            w.push(&CatalogueFile {
                path: format!("{}{name}", source.path),
                size: file.size.unwrap_or(0),
                ..CatalogueFile::default()
            })?;
            w.finish()
        }
        SourceKind::Listing => {
            let version = if revalidates(source) {
                current_version(ctx, source).await
            } else {
                None
            };
            let t = opener::open(&source.url, ctx)?;
            let files = list_tree(t.as_ref(), &source.path, listing_depth(source)).await?;
            let mut w = CatalogueWriter::create(path, version.as_deref())?;
            for (p, size) in files {
                w.push(&CatalogueFile {
                    path: p,
                    size,
                    ..CatalogueFile::default()
                })?;
            }
            w.finish()
        }
    }
}

/// The version of the resource of `source` now, for the cache file: what
/// a later [`IndexMode::Revalidate`] compares with. `None` when the server
/// gives none or cannot be asked.
async fn current_version(ctx: &transport::Context, source: &Source) -> Option<String> {
    let url = validated_url(source).ok()?;
    match opener::validate(&url, ctx, None).await {
        Ok(Validated::Changed { version }) => version,
        Ok(Validated::Unchanged) => None,
        Err(e) => {
            tracing::info!("no version for {}: {e:#}", source_name(source));
            None
        }
    }
}

/// The files of a listing: the folder `dir`, and its subfolders down to
/// `depth` levels, with their sizes.
async fn list_tree(
    t: &dyn transport::Transport,
    dir: &str,
    depth: u32,
) -> anyhow::Result<Vec<(String, u64)>> {
    let mut out = Vec::new();
    let mut level = vec![dir.to_owned()];
    for d in 0..=depth {
        let mut next = Vec::new();
        for dir in &level {
            for f in t.list(dir).await? {
                if f.dir {
                    if d < depth {
                        next.push(format!("{}/", f.path));
                    }
                } else {
                    out.push((f.path, f.size.unwrap_or(0)));
                }
            }
        }
        level = next;
    }
    Ok(out)
}

impl Index {
    /// Builds the index from the files of each of the folder's sources, in
    /// the order of `sources`: a torrent's files, or a zip's entries. Files
    /// the source does not list ([`catalogue_name`]) are left out.
    #[cfg(test)]
    pub fn build<F: AsRef<[TorrentFile]>>(sources: &[Source], files: &[F]) -> Index {
        let mut rows = Vec::new();
        for (source_idx, (source, files)) in sources.iter().zip(files).enumerate() {
            for file in files.as_ref() {
                if let Some(name) = catalogue_name(source, &file.path) {
                    rows.push(Row {
                        source: source_idx as u8,
                        size: file.len,
                        name: name.into(),
                        ..Row::default()
                    });
                }
            }
        }
        Self::from_rows(sources, rows)
    }

    /// An index from rows of source, file index, size and name, for tests.
    #[cfg(test)]
    pub fn from_lines(sources: &[Source], lines: &str) -> Index {
        let rows = lines
            .lines()
            .filter_map(|line| {
                let mut f = line.split('\t');
                Some(Row {
                    source: f.next()?.parse().ok()?,
                    size: {
                        let _idx = f.next()?;
                        f.next()?.parse().ok()?
                    },
                    name: f.next()?.into(),
                    ..Row::default()
                })
            })
            .collect();
        Self::from_rows(sources, rows)
    }

    /// The entries of `rows`, in label order. Rows of a set source that
    /// are not its members are left out. A row with the name and label of
    /// an earlier one is that entry's [`Entry::alts`].
    pub fn from_rows(sources: &[Source], rows: Vec<Row>) -> Index {
        let mut entries: Vec<Entry> = Vec::with_capacity(rows.len());
        let mut seen: HashMap<(Box<str>, Option<Box<str>>), usize> = HashMap::new();
        for r in rows {
            let source = sources.get(usize::from(r.source));
            let set = source.and_then(|s| s.sets);
            let titles = set.map(set_titles);
            let members = set.and_then(set_members);
            if !members
                .is_none_or(|m| m.contains(names::strip_ext(&r.name)) || m.contains(&*r.name))
            {
                continue;
            }
            let label = r
                .tag
                .clone()
                .or_else(|| source.and_then(|s| s.label.as_deref()).map(Box::from));
            let key = (r.name.clone(), label);
            if let Some(&at) = seen.get(&key) {
                entries[at].alts.push(Alt {
                    source: r.source,
                    size: r.size,
                    url: r.url,
                    crc32: r.crc32,
                });
                continue;
            }
            let (title, mut flags) = match titles.and_then(|t| t.get(names::strip_ext(&r.name))) {
                Some(t) => (
                    Some(Box::from(t.title)),
                    if t.bios {
                        Category::Bios.flag()
                    } else {
                        Flags::default()
                    },
                ),
                // A game's CHD is a download of its own, hidden with
                // the BIOS sets: the game queues it.
                None if set.is_some() && r.name.contains('/') => (None, Category::Bios.flag()),
                None => (None, Flags::default()),
            };
            let mut e = Entry {
                source: r.source,
                size: r.size,
                name: r.name,
                title,
                flags,
                group: 0,
                cart: r.cart,
                url: r.url,
                crc32: r.crc32,
                tag: r.tag,
                alts: Vec::new(),
            };
            flags |= names::flags(e.label());
            e.flags = flags;
            seen.insert(key, entries.len());
            entries.push(e);
        }
        drop(seen);
        entries.sort_by_cached_key(|e| e.label().to_lowercase());
        let mut groups: HashMap<String, u32> = HashMap::new();
        let mut key = String::new();
        for e in &mut entries {
            names::game_key(e.label(), &mut key);
            let next = groups.len() as u32;
            e.group = match groups.get(&key) {
                Some(&g) => g,
                None => {
                    groups.insert(key.clone(), next);
                    next
                }
            };
        }
        Index {
            entries,
            errors: Vec::new(),
        }
    }
}

/// One file of a source's catalogue, as [`read_catalogue`] gives it.
#[derive(Debug, Default)]
pub struct Row {
    pub source: u8,
    pub size: u64,
    /// The name relative to the source's `path`.
    pub name: Box<str>,
    pub url: Option<Box<str>>,
    pub crc32: Option<u32>,
    pub tag: Option<Box<str>>,
    pub cart: Option<Box<CartInfo>>,
}

/// Numbers the temporary files of [`index_rows`], so that two reads of one
/// index at once do not write the same file.
static INDEX_DOWNLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The rows of the index file of `source` whose names `keep` accepts, at
/// most `limit`. The index is downloaded through the source's own
/// transport to a temporary file and read line by line.
pub async fn index_rows(
    ctx: &transport::Context,
    source: &Source,
    limit: usize,
    keep: impl FnMut(&indexfile::Row) -> bool + Send,
) -> anyhow::Result<Vec<indexfile::Row>> {
    let t = opener::open(&source.url, ctx)?;
    let tmp = ctx.paths.tmp.join(format!(
        "index-{:016x}-{}.tsv",
        fnv1a(source.url.as_bytes()),
        INDEX_DOWNLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = tokio::fs::remove_file(&tmp).await;
    let progress = Progress::default();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let ctl = transport::Control {
        progress: &progress,
        stop: &stop,
    };
    let fetched = t
        .download(&RemoteFile::at(""), &tmp, transport::Resume::default(), ctl)
        .await
        .with_context(|| format!("downloading the index {}", source.url));
    // Read on this task: `keep` may borrow the caller's state, and the
    // reader holds one line at a time.
    let rows = fetched.and_then(|_| {
        let f = fs::File::open(&tmp)?;
        indexfile::read(std::io::BufReader::new(f), &source.url, limit, keep)
    });
    let _ = tokio::fs::remove_file(&tmp).await;
    rows.with_context(|| format!("reading the index {}", source.url))
}

/// The last part of `url`'s path, decoded: the name of an `as = "file"`
/// source's file.
pub fn file_name(url: &str) -> anyhow::Result<String> {
    let parsed = url::Url::parse(url).with_context(|| format!("reading {url:?}"))?;
    let last = parsed
        .path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .with_context(|| format!("{url:?} names no file"))?;
    Ok(transport::percent_decode(last))
}

/// A set of a shortname list, from `data/fbneo-*.tsv`
/// (`tools/gen-fbneo-titles.py`) or `data/mame-*.tsv`
/// (`tools/gen-mame-sets.py`).
pub struct SetTitle {
    pub title: &'static str,
    /// Set whose zip this one needs (parent of a clone, or a BIOS).
    pub romof: Option<&'static str>,
    pub bios: bool,
    /// The game's screen is vertical.
    pub vertical: bool,
    /// The game's CHDs, as paths in the CHD source, separated by commas.
    disks: &'static str,
}

impl SetTitle {
    pub fn disks(&self) -> impl Iterator<Item = &'static str> {
        self.disks.split(',').filter(|d| !d.is_empty())
    }
}

/// What set `name` needs to run, nearest first: the zips of its parent and
/// BIOS by shortname (`mslugx` → `mslug`, `neogeo`), then its CHDs by path
/// (`mvsc2/gdt-0010.chd`). The FBNeo and MAME sets of the sources are split:
/// clones lack their parent's ROMs and many games need a BIOS zip.
pub fn set_dependencies(set: SetList, name: &str) -> Vec<&'static str> {
    let titles = set_titles(set);
    let mut deps: Vec<&'static str> = Vec::new();
    let mut current = titles.get(name).and_then(|t| t.romof);
    while let Some(dep) = current {
        if dep == name || deps.contains(&dep) {
            break;
        }
        deps.push(dep);
        current = titles.get(dep).and_then(|t| t.romof);
    }
    if let Some(t) = titles.get(name) {
        deps.extend(t.disks());
    }
    deps
}

/// The list entry of set `name`.
pub fn set_title(set: SetList, name: &str) -> Option<&'static SetTitle> {
    set_titles(set).get(name)
}

/// The files that a system with a share of a romset offers: its games,
/// the parent and BIOS sets they need, and their CHDs. `None` when the
/// system has the whole romset.
fn set_members(set: SetList) -> Option<&'static HashSet<&'static str>> {
    static VERTICAL: OnceLock<HashSet<&str>> = OnceLock::new();
    static NAOMI: OnceLock<HashSet<&str>> = OnceLock::new();
    static ATOMISWAVE: OnceLock<HashSet<&str>> = OnceLock::new();
    static PGM2: OnceLock<HashSet<&str>> = OnceLock::new();
    static HBMAME: OnceLock<HashSet<&str>> = OnceLock::new();
    let cell = match set {
        SetList::Arcade | SetList::Spectrum => return None,
        // The vertical games and the sets they need, which may be
        // horizontal.
        SetList::Vertical => {
            return Some(VERTICAL.get_or_init(|| {
                let titles = set_titles(SetList::Arcade);
                let mut sets = HashSet::new();
                for (&name, t) in titles {
                    if t.vertical {
                        sets.insert(name);
                        sets.extend(set_dependencies(SetList::Arcade, name));
                    }
                }
                sets
            }));
        }
        SetList::Naomi => &NAOMI,
        SetList::Atomiswave => &ATOMISWAVE,
        SetList::Pgm2 => &PGM2,
        SetList::Hbmame => &HBMAME,
    };
    // The list already holds the parent and BIOS sets.
    Some(cell.get_or_init(|| {
        let mut sets = HashSet::new();
        for (&name, t) in set_titles(set) {
            sets.insert(name);
            sets.extend(t.disks());
        }
        sets
    }))
}

fn set_titles(set: SetList) -> &'static HashMap<&'static str, SetTitle> {
    static ARCADE: OnceLock<HashMap<&str, SetTitle>> = OnceLock::new();
    static SPECTRUM: OnceLock<HashMap<&str, SetTitle>> = OnceLock::new();
    static NAOMI: OnceLock<HashMap<&str, SetTitle>> = OnceLock::new();
    static ATOMISWAVE: OnceLock<HashMap<&str, SetTitle>> = OnceLock::new();
    static PGM2: OnceLock<HashMap<&str, SetTitle>> = OnceLock::new();
    static HBMAME: OnceLock<HashMap<&str, SetTitle>> = OnceLock::new();
    let (cell, data) = match set {
        SetList::Arcade | SetList::Vertical => {
            (&ARCADE, include_str!("../../data/fbneo-arcade.tsv"))
        }
        SetList::Spectrum => (&SPECTRUM, include_str!("../../data/fbneo-spectrum.tsv")),
        SetList::Naomi => (&NAOMI, include_str!("../../data/mame-naomi.tsv")),
        SetList::Atomiswave => (&ATOMISWAVE, include_str!("../../data/mame-atomiswave.tsv")),
        SetList::Pgm2 => (&PGM2, include_str!("../../data/mame-pgm2.tsv")),
        SetList::Hbmame => (&HBMAME, include_str!("../../data/hbmame.tsv")),
    };
    cell.get_or_init(|| {
        data.lines()
            .filter_map(|l| {
                let mut f = l.split('\t');
                let name = f.next()?;
                let title = f.next()?;
                let romof = f.next().filter(|r| !r.is_empty());
                let flags = f.next().unwrap_or("");
                let flag = |want| flags.split(',').any(|f| f == want);
                Some((
                    name,
                    SetTitle {
                        title,
                        romof,
                        bios: flag("bios"),
                        vertical: flag("vertical"),
                        disks: f.next().unwrap_or(""),
                    },
                ))
            })
            .collect()
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::finder::torrent::{
        TorrentFile, torrent_file_index, torrent_files, torrent_files_where,
    };

    use crate::finder::model::sources::Folder;

    const PREFIX: &str = "Fixture set 1/";

    /// The sources of a made-up MEGADUCK folder: one torrent, and an
    /// Aftermarket one that the fixture torrent does not have.
    fn duck_sources() -> Vec<Source> {
        Folder::from_toml(
            r#"format = 1
            [[source]]
            url = "torrent://fixture.invalid/Fixture%20set%201.torrent"
            path = "Fixture set 1/"
            include = ["*.zip"]
            [[source]]
            url = "torrent://fixture.invalid/Fixture%20set%202.torrent"
            path = "Fixture set 2/"
            label = "Aftermarket"
            "#,
        )
        .sources
    }

    /// A multi-file torrent of 26 made-up ROMs under [`PREFIX`], and a text
    /// file, built here so no real torrent is needed.
    pub(crate) fn megaduck_torrent() -> Vec<u8> {
        fn bstr(out: &mut Vec<u8>, s: &[u8]) {
            out.extend_from_slice(format!("{}:", s.len()).as_bytes());
            out.extend_from_slice(s);
        }
        let mut out = b"d4:infod5:filesl".to_vec();
        for i in 0..27 {
            let name = match i {
                26 => "readme.txt".to_owned(),
                i => format!("Game {i:02} (World).zip"),
            };
            out.extend_from_slice(format!("d6:lengthi{}e4:pathl", 1000 + i).as_bytes());
            for part in PREFIX
                .split('/')
                .filter(|p| !p.is_empty())
                .chain([name.as_str()])
            {
                bstr(&mut out, part.as_bytes());
            }
            out.extend_from_slice(b"ee");
        }
        out.extend_from_slice(b"e4:name");
        bstr(&mut out, b"fixture");
        out.extend_from_slice(b"12:piece lengthi16384e6:pieces0:e");
        out.extend_from_slice(b"e");
        out
    }

    #[test]
    fn lists_torrent_files_in_order() {
        let files = torrent_files(&megaduck_torrent()).expect("fixture parses");
        assert_eq!(files.len(), 27);
        assert_eq!(files[0].path, format!("{PREFIX}Game 00 (World).zip"));
        assert!(files.iter().all(|f| f.len > 0));
        assert!(files.iter().enumerate().all(|(i, f)| f.idx as usize == i));
    }

    #[test]
    fn a_listing_keeps_the_wanted_files_up_to_the_limit() {
        let torrent = megaduck_torrent();
        let zips = torrent_files_where(&torrent, usize::MAX, |p| p.ends_with(".zip")).unwrap();
        assert_eq!(zips.len(), 26);
        let few = torrent_files_where(&torrent, 3, |p| p.contains("Game 1")).unwrap();
        let names: Vec<_> = few.iter().map(|f| (f.idx, f.path.as_str())).collect();
        assert_eq!(names.len(), 3);
        assert_eq!(names[0], (10, "Fixture set 1/Game 10 (World).zip"));
        assert_eq!(
            torrent_file_index(&torrent, "Fixture set 1/Game 05 (World).zip").unwrap(),
            Some(5)
        );
        assert_eq!(torrent_file_index(&torrent, "nope").unwrap(), None);
    }

    #[test]
    fn rejects_truncated_torrents() {
        let torrent = megaduck_torrent();
        assert!(torrent_files(&torrent[..torrent.len() / 2]).is_err());
        assert!(torrent_files(b"d4:spam4:eggse").is_err());
    }

    /// A NAOMI folder: the split set and the CHD set, both filtered to
    /// `*.zip` as the converted sources are. The CHDs, one folder down,
    /// still come in because `sets` names them.
    fn naomi_sources() -> Vec<Source> {
        Folder::from_toml(
            r#"format = 1
            [[source]]
            url = "torrent://fixture.invalid/mame.torrent"
            path = "Fixture set 70/"
            include = ["*.zip"]
            sets = "mame-naomi"
            [[source]]
            url = "torrent://fixture.invalid/chds.torrent"
            path = "Fixture set 71/"
            include = ["*.zip"]
            sets = "mame-naomi"
            "#,
        )
        .sources
    }

    #[test]
    fn a_mame_share_keeps_its_sets_and_hides_their_chds() {
        let file = |idx: u32, path: &str| TorrentFile {
            idx,
            path: path.into(),
            len: 1,
        };
        let roms = ["azumanga", "naomigd", "naomi", "pacman"]
            .iter()
            .enumerate()
            .map(|(i, n)| file(i as u32, &format!("Fixture set 70/{n}.zip")))
            .collect::<Vec<_>>();
        let disks = [
            file(0, "Fixture set 71/azumanga/gdl-0018.chd"),
            file(1, "Fixture set 71/pacman/x.chd"),
            file(2, "Fixture set 71/azumanga/notes.txt"),
        ];
        let index = Index::build(&naomi_sources(), &[&roms[..], &disks[..]]);
        let names: Vec<_> = index.entries.iter().map(|e| &*e.name).collect();
        assert_eq!(names.len(), 4, "{names:?}");
        assert!(!names.contains(&"pacman.zip") && !names.contains(&"pacman/x.chd"));
        let entry = |n: &str| index.entries.iter().find(|e| &*e.name == n).expect(n);
        assert!(
            !entry("azumanga.zip")
                .flags
                .intersects(Category::Bios.flag())
        );
        assert!(entry("naomigd.zip").flags.intersects(Category::Bios.flag()));
        let disk = entry("azumanga/gdl-0018.chd");
        assert!(
            disk.flags.intersects(Category::Bios.flag()),
            "a CHD is not a game row"
        );
        assert_eq!(disk.stem(), "azumanga/gdl-0018.chd");
    }

    #[test]
    fn catalogue_names_follow_path_depth_and_sets() {
        let sources = Folder::from_toml(
            r#"format = 1
            [[source]]
            url = "torrent://x/a.torrent"
            [[source]]
            url = "torrent://x/a.torrent"
            path = "deep/"
            depth = 1
            exclude = ["*.txt"]
            [[source]]
            url = "torrent://x/a.torrent"
            path = "arcade/"
            include = ["*.7z"]
            sets = "fbneo-arcade"
            "#,
        )
        .sources;
        let (root, deep, arcade) = (&sources[0], &sources[1], &sources[2]);
        assert_eq!(catalogue_name(root, "Game (A).zip"), Some("Game (A).zip"));
        assert_eq!(catalogue_name(root, "folder/Game (A).zip"), None);
        assert_eq!(catalogue_name(deep, "deep/a/b.bin"), Some("a/b.bin"));
        assert_eq!(catalogue_name(deep, "deep/a/b/c.bin"), None);
        assert_eq!(catalogue_name(deep, "deep/a/b.txt"), None);
        assert_eq!(catalogue_name(deep, "other/b.bin"), None);
        // Sets of the list pass whatever include says; other files do not.
        assert_eq!(
            catalogue_name(arcade, "arcade/neogeo.zip"),
            Some("neogeo.zip")
        );
        assert_eq!(catalogue_name(arcade, "arcade/notaset.zip"), None);
        assert_eq!(catalogue_name(arcade, "arcade/x.7z"), Some("x.7z"));
    }

    #[test]
    fn builds_sorted_entries_keeping_file_indices() {
        // Only the first source's torrent: the Aftermarket one is not in the fixture.
        let index = Index::build(
            &duck_sources(),
            &[torrent_files(&megaduck_torrent()).expect("fixture parses")],
        );
        assert_eq!(index.entries.len(), 26, "readme.txt is not a zip");
        let labels: Vec<_> = index
            .entries
            .iter()
            .map(|e| e.label().to_lowercase())
            .collect();
        assert!(labels.is_sorted(), "entries are sorted by label");
        let first = index
            .entries
            .iter()
            .find(|e| e.size == 1000)
            .expect("file 0 listed");
        assert_eq!(&*first.name, "Game 00 (World).zip");
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-index-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Writes the fixture torrent's catalogue as [`fetch_catalogue`] does.
    fn write_torrent_catalogue(path: &Path) {
        let mut w = CatalogueWriter::create(path, None).unwrap();
        walk_files(&megaduck_torrent(), |idx, path, size| {
            w.push(&CatalogueFile {
                idx,
                path,
                size,
                ..CatalogueFile::default()
            })
            .unwrap();
            true
        })
        .unwrap();
        w.finish().unwrap();
    }

    #[test]
    fn a_catalogue_is_shared_and_filtered_when_read() {
        let dir = temp("shared");
        let sources = Folder::from_toml(
            r#"format = 1
            [[source]]
            url = "torrent://fixture.invalid/Fixture%20set%201.torrent"
            path = "Fixture set 1/"
            include = ["*.zip"]
            [[source]]
            url = "torrent://fixture.invalid/Fixture%20set%201.torrent"
            depth = 1
            include = ["*/Game 1*"]
            label = "Tens"
            id = "tens"
            [[source]]
            url = "torrent://fixture.invalid/Fixture%20set%202.torrent"
            "#,
        )
        .sources;
        let path = catalogue_path(&dir, &sources[0]);
        assert_eq!(
            path,
            catalogue_path(&dir, &sources[1]),
            "one file per torrent"
        );
        assert_ne!(path, catalogue_path(&dir, &sources[2]));
        write_torrent_catalogue(&path);
        let all = read_catalogue(&path, &sources[0], 0, usize::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(all.len(), 26, "readme.txt is not a zip");
        assert_eq!((&*all[5].name, all[5].size), ("Game 05 (World).zip", 1005));
        let tens = read_catalogue(&path, &sources[1], 1, usize::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(tens.len(), 10);
        assert!(tens.iter().all(|r| r.source == 1));
        let few = read_catalogue(&path, &sources[0], 0, 3).unwrap().unwrap();
        assert_eq!(few.len(), 3, "the row limit stops the read");
        assert!(
            read_catalogue(&dir.join("none.tsv"), &sources[0], 0, 9)
                .unwrap()
                .is_none()
        );
        fs::write(&path, "kiln-finder-index v3 0\n0\t0\t1\tA.zip\n").unwrap();
        assert!(read_catalogue(&path, &sources[0], 0, 9).unwrap().is_none());
        assert!(catalogue_head(&path).is_none());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn pico8_carts_survive_the_cache() {
        let dir = temp("pico");
        let sources =
            Folder::from_toml("format = 1\n[[source]]\nurl = \"lexaloffle-bbs:featured\"").sources;
        let path = catalogue_path(&dir, &sources[0]);
        let mut w = CatalogueWriter::create(&path, None).unwrap();
        w.push(&CatalogueFile {
            path: "Mole Mole.png".into(),
            cart: Some(("molemole-1".into(), "Adam Atomic".into())),
            ..CatalogueFile::default()
        })
        .unwrap();
        w.finish().unwrap();
        let rows = read_catalogue(&path, &sources[0], 0, 10).unwrap().unwrap();
        let index = Index::from_rows(&sources, rows);
        let _ = fs::remove_dir_all(&dir);
        let e = &index.entries[0];
        assert_eq!((e.label(), e.stem()), ("Mole Mole", "Mole Mole"));
        assert_eq!(
            e.cart.as_deref(),
            Some(&CartInfo {
                lid: "molemole-1".into(),
                author: "Adam Atomic".into(),
            })
        );
    }

    #[test]
    fn a_file_of_several_sources_is_one_entry_with_fallbacks() {
        let sources = Folder::from_toml(
            r#"format = 1
            [[source]]
            url = "https://a.invalid/roms/"
            [[source]]
            url = "https://b.invalid/index.tsv"
            as = "index"
            [[source]]
            url = "https://c.invalid/roms/"
            label = "Homebrew"
            "#,
        )
        .sources;
        let row = |source: u8, name: &str, tag: Option<&str>| Row {
            source,
            size: 10 + u64::from(source),
            name: name.into(),
            url: Some(format!("https://{source}.invalid/{name}").into()),
            crc32: Some(u32::from(source)),
            tag: tag.map(Box::from),
            ..Row::default()
        };
        let index = Index::from_rows(
            &sources,
            vec![
                row(0, "A.zip", None),
                row(1, "A.zip", None),
                row(2, "A.zip", None),
                row(1, "B.zip", Some("Homebrew")),
                row(2, "B.zip", None),
            ],
        );
        let names: Vec<(&str, Option<&str>)> = index
            .entries
            .iter()
            .map(|e| (&*e.name, e.source_label(&sources)))
            .collect();
        assert_eq!(
            names,
            [
                ("A.zip", None),
                ("A.zip", Some("Homebrew")),
                ("B.zip", Some("Homebrew"))
            ]
        );
        let a = &index.entries[0];
        assert_eq!((a.source, a.crc32), (0, Some(0)));
        assert_eq!(a.alts.len(), 1, "the same name and label from source 1");
        assert_eq!((a.alts[0].source, a.alts[0].size), (1, 11));
        assert_eq!(a.alts[0].url.as_deref(), Some("https://1.invalid/A.zip"));
        // The index row's label is the source label of the third source.
        let b = &index.entries[2];
        assert_eq!((b.source, b.alts.len()), (1, 1));
        assert_eq!(b.alts[0].source, 2);
    }

    #[test]
    fn versions_of_a_game_share_a_group() {
        let rows = [
            "Tetris (Japan).zip",
            "Tetris & Dr. Mario (USA).zip",
            "Tetris (World) (Rev 1).zip",
            "Tetris 2 (USA).zip",
        ]
        .iter()
        .map(|n| Row {
            source: 0,
            size: 1,
            name: (*n).into(),
            ..Row::default()
        })
        .collect();
        let index = Index::from_rows(&duck_sources(), rows);
        let group = |label: &str| {
            index
                .entries
                .iter()
                .find(|e| e.label() == label)
                .map(|e| e.group)
                .expect("entry listed")
        };
        assert_eq!(group("Tetris (Japan)"), group("Tetris (World) (Rev 1)"));
        assert_ne!(group("Tetris (Japan)"), group("Tetris & Dr. Mario (USA)"));
        assert_ne!(group("Tetris (Japan)"), group("Tetris 2 (USA)"));
        assert_eq!(group("Tetris & Dr. Mario (USA)"), 0, "ids in list order");
    }

    #[test]
    fn set_entries_get_titles_and_bios_flags() {
        let titles = set_titles(SetList::Arcade);
        assert_eq!(
            titles.get("10yard").map(|t| t.title),
            Some("10-Yard Fight (World, set 1)")
        );
        assert!(
            titles.get("neogeo").is_some_and(|t| t.bios),
            "neogeo is a BIOS set"
        );
    }

    #[test]
    fn the_vertical_set_keeps_vertical_games_and_their_dependencies() {
        let v = set_members(SetList::Vertical).expect("a share of the arcade set");
        assert!(v.contains("1942"), "1942 is vertical");
        assert!(!v.contains("mslug"), "Metal Slug is horizontal");
        assert!(v.contains("neogeo"), "vertical Neo Geo games need the BIOS");
        for (&name, t) in set_titles(SetList::Arcade) {
            if t.vertical {
                for dep in set_dependencies(SetList::Arcade, name) {
                    assert!(v.contains(dep), "{name} needs {dep}");
                }
            }
        }
    }

    #[test]
    fn fbneo_dependencies_follow_parents_and_bios() {
        assert_eq!(set_dependencies(SetList::Arcade, "10yard85"), ["10yard"]);
        assert_eq!(set_dependencies(SetList::Arcade, "mslug"), ["neogeo"]);
        assert_eq!(
            set_dependencies(SetList::Arcade, "mslugfs"),
            ["mslug", "neogeo"]
        );
        assert!(set_dependencies(SetList::Arcade, "10yard").is_empty());
    }

    #[test]
    fn mame_games_need_their_bios_and_chd() {
        assert_eq!(set_dependencies(SetList::Naomi, "mvsc2"), ["naomi"]);
        let deps = set_dependencies(SetList::Naomi, "azumanga");
        assert!(deps.contains(&"naomigd"), "{deps:?}");
        assert_eq!(deps.last(), Some(&"azumanga/gdl-0018.chd"));
        assert_eq!(set_dependencies(SetList::Atomiswave, "ggx15"), ["awbios"]);
        let naomi = set_members(SetList::Naomi).expect("a share of MAME");
        assert!(naomi.contains("azumanga/gdl-0018.chd"));
        assert!(!naomi.contains("pacman"), "not a NAOMI game");
        assert!(set_members(SetList::Arcade).is_none());
        assert_eq!(set_dependencies(SetList::Hbmame, "mslug"), ["neogeo"]);
        assert!(set_dependencies(SetList::Hbmame, "1944").is_empty());
        assert!(set_title(SetList::Hbmame, "neogeo").is_some_and(|t| t.bios));
    }

    #[test]
    fn a_single_file_torrent_is_one_file_named_by_info() {
        // d4:info{ length, name, piece length, pieces }e
        let torrent = b"d4:infod6:lengthi5e4:name12:Game (A).zip12:piece lengthi16384e6:pieces0:ee";
        let files = torrent_files(torrent).expect("parses");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "Game (A).zip");
        assert_eq!(files[0].len, 5);
    }
}
