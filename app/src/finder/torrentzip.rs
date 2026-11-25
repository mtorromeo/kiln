//! Zips read by byte ranges: the entries of a zip that a source holds, and
//! single entries downloaded from it, without downloading the whole zip.
//!
//! A source with `as = "archive"` names a zip: its URL itself, or with
//! [`Source::archive`] a zip inside its container. The zip's central
//! directory is read once and cached as `cache/<hash>.zipdir.tsv`; each
//! entry then costs only the bytes that hold it. Patches of the
//! romhacking.net dump and the files of a zip source both go through
//! [`Archives`].
//!
//! The bytes come from one of two places:
//! - A zip inside a torrent is read through the torrent's pieces
//!   ([`rangefetch::fetch`]), as before the other transports existed.
//! - On any other transport the zip is a file of its own, read with
//!   [`Transport::read_range`]. Its central directory goes through the
//!   block cache ([`RangeCache`]), and an entry is streamed in blocks
//!   straight into its file, so a disc image never has to fit in RAM. A
//!   transport that cannot read ranges gives an error: Kiln never
//!   downloads the whole zip instead.
//!
//! [`rangefetch`]: crate::finder::torrent::rangefetch

use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail, ensure};
use librqbit::Session;
use tracing::{info, warn};

use crate::finder::model::credentials::Credentials;
use crate::finder::model::paths::Paths;
use crate::finder::model::sources::fnv1a;
use crate::finder::model::sources::{Source, SourceKind};
use crate::finder::opener;
use crate::finder::torrent;
use crate::finder::torrent::fetch_torrent;
use crate::finder::torrent::rangefetch::{self, BLOCK, CACHE_BLOCKS, RangeCache};
use crate::finder::transport::{self, RemoteFile, Transport};
use crate::finder::transport::{Progress, Stopped};
use crate::fsutil::write_atomic;

/// Bytes read from the end of the archive to find its end records.
pub const TAIL_LEN: u64 = 64 * 1024;

/// First line of a cached directory: the format, the archive's key and its size.
const FORMAT: &str = "kiln-torrentzip v1";

/// One file of an archive, from its central directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdEntry {
    pub name: String,
    /// Offset of the local file header.
    pub header_offset: u64,
    pub compressed_size: u64,
    pub size: u64,
    /// 0 stored, 8 deflate.
    pub method: u16,
    /// CRC-32 of the entry's uncompressed contents.
    pub crc32: Option<u32>,
}

/// The entries of the zips of the sources, read once per run and cached on
/// disk. One torrent can be in the session only once, so every fetch from a
/// torrent takes the same lock.
pub struct Archives {
    paths: Paths,
    http: reqwest::Client,
    credentials: Arc<Credentials>,
    state: tokio::sync::Mutex<State>,
}

#[derive(Default)]
struct State {
    /// By [`archive_key`].
    directories: HashMap<u64, Arc<[CdEntry]>>,
}

/// Where a zip's bytes come from.
enum Zip {
    /// A file of a torrent.
    Torrent {
        torrent: Vec<u8>,
        file_id: usize,
        len: u64,
    },
    /// A file read with [`Transport::read_range`]; the transport's root is
    /// the zip, named by the empty path.
    Ranges {
        transport: Box<dyn Transport>,
        file: RemoteFile,
        len: u64,
        cache: RangeCache,
    },
}

impl Zip {
    fn len(&self) -> u64 {
        match self {
            Zip::Torrent { len, .. } | Zip::Ranges { len, .. } => *len,
        }
    }
}

impl Archives {
    pub fn new(paths: Paths, http: reqwest::Client, credentials: Arc<Credentials>) -> Self {
        Self {
            paths,
            http,
            credentials,
            state: tokio::sync::Mutex::new(State::default()),
        }
    }

    /// Every entry of the source's zip. Read from the cache when it matches the
    /// zip's key and size; otherwise the zip's tail and central directory are
    /// read, and cached. A zip in a torrent needs the worker's `session`.
    pub async fn directory(
        &self,
        session: Option<&Arc<Session>>,
        source: &Source,
        progress: &Progress,
        refresh: bool,
    ) -> anyhow::Result<Arc<[CdEntry]>> {
        let key = archive_key(source);
        let mut state = self.state.lock().await;
        if !refresh && let Some(entries) = state.directories.get(&key) {
            return Ok(entries.clone());
        }
        let zip = self.locate(session, source, refresh).await?;
        let header = header(key, zip.len());
        let path = self.paths.cache.join(format!("{key:016x}.zipdir.tsv"));
        let cached = if refresh {
            None
        } else {
            let (p, h) = (path.clone(), header.clone());
            tokio::task::spawn_blocking(move || load_directory(&p, &h)).await?
        };
        let entries = match cached {
            Some(entries) => {
                info!(
                    "the directory of {} from the cache: {} files",
                    archive_name(source),
                    entries.len()
                );
                entries
            }
            None => {
                let entries = read_directory(&self.paths, session, &zip, source, progress).await?;
                let (p, h, e) = (path, header, entries.clone());
                let saved = tokio::task::spawn_blocking(move || save_directory(&p, &h, &e)).await?;
                if let Err(e) = saved {
                    warn!(
                        "could not cache the directory of {}: {e:#}",
                        archive_name(source)
                    );
                }
                entries
            }
        };
        let entries: Arc<[CdEntry]> = entries.into();
        state.directories.insert(key, entries.clone());
        Ok(entries)
    }

    /// Downloads one entry of the source's zip to `dest`, checked against its
    /// CRC-32. The data is written under a temporary name and renamed when
    /// complete, so `dest` is either the whole file or absent. Once `stop`
    /// is set the download ends with [`Stopped`] within a block.
    pub async fn fetch_entry(
        &self,
        session: Option<&Arc<Session>>,
        source: &Source,
        entry: &CdEntry,
        dest: &Path,
        progress: &Progress,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
        if !source.scheme.is_torrent() {
            let zip = self.locate(session, source, false).await?;
            let Zip::Ranges {
                transport,
                file,
                len,
                cache,
            } = &zip
            else {
                unreachable!("only a torrent source is a torrent zip")
            };
            return stream_entry(
                transport.as_ref(),
                file,
                *len,
                cache,
                entry,
                dest,
                progress,
                stop,
            )
            .await;
        }
        // One torrent at a time in the session, and no other fetch evicts
        // the pieces while the entry is written.
        let _lock = self.state.lock().await;
        let zip = self.locate(session, source, false).await?;
        let Zip::Torrent {
            torrent, file_id, ..
        } = &zip
        else {
            unreachable!("a torrent source is a torrent zip")
        };
        let session = session.context("no BitTorrent session to read the zip")?;
        let cache = rangefetch::piece_cache(&self.paths, source);
        let len = local_read_len(entry);
        rangefetch::ensure_cached(
            session,
            torrent,
            *file_id,
            entry.header_offset,
            len,
            &cache,
            progress,
        )
        .await?;
        let reader =
            rangefetch::CacheReader::new(torrent, *file_id, entry.header_offset, len, &cache)?;
        let (e, dest) = (entry.clone(), dest.to_path_buf());
        tokio::task::spawn_blocking(move || write_entry(&e, reader, &dest)).await?
    }

    /// Where the source's zip is, and its size.
    async fn locate(
        &self,
        session: Option<&Arc<Session>>,
        source: &Source,
        refresh: bool,
    ) -> anyhow::Result<Zip> {
        if source.scheme.is_torrent() {
            let wanted = source
                .archive
                .as_deref()
                .context("a zip in a torrent needs archive, its path in the torrent")?;
            let torrent = fetch_torrent(&self.paths, &self.http, session, source, refresh).await?;
            let file = torrent::torrent_files_where(&torrent, 1, |p| p == wanted)?
                .pop()
                .with_context(|| format!("{wanted} is not in {}", source.locator()))?;
            return Ok(Zip::Torrent {
                torrent,
                file_id: file.idx as usize,
                len: file.len,
            });
        }
        let url = zip_url(source)?;
        let ctx = transport::Context {
            paths: self.paths.clone(),
            http: self.http.clone(),
            session: session.cloned(),
            credentials: self.credentials.clone(),
        };
        let transport = opener::open(&url, &ctx)?;
        let file = transport::root_file(transport.as_ref()).await?;
        let len = file.size.with_context(|| {
            format!(
                "{}: the server does not give the zip's size",
                archive_name(source)
            )
        })?;
        let support = transport.support(&file).await?;
        if !support.ranges {
            bail!(no_ranges(source));
        }
        let cache = RangeCache::new(&self.paths.tmp, &url, len, file.version.as_deref());
        Ok(Zip::Ranges {
            transport,
            file,
            len,
            cache,
        })
    }
}

/// The error of an `as = "archive"` source whose transport cannot read
/// byte ranges.
pub fn no_ranges(source: &Source) -> String {
    format!(
        "{}: the server cannot send parts of a file, so Kiln cannot read the zip",
        archive_name(source)
    )
}

/// The URL of the source's zip: the source's URL, or with `archive` the
/// zip's path below it.
fn zip_url(source: &Source) -> anyhow::Result<String> {
    ensure!(
        source.kind == SourceKind::Archive,
        "{} is not a zip source",
        source.url
    );
    match &source.archive {
        Some(path) => transport::join_url(&source.url, path),
        None => Ok(source.url.clone()),
    }
}

/// Reads the zip's central directory: its last [`TAIL_LEN`] bytes, then
/// the directory they point to.
async fn read_directory(
    paths: &Paths,
    session: Option<&Arc<Session>>,
    zip: &Zip,
    source: &Source,
    progress: &Progress,
) -> anyhow::Result<Vec<CdEntry>> {
    info!("reading the directory of {}", archive_name(source));
    let len = zip.len();
    let start = len.saturating_sub(TAIL_LEN);
    match zip {
        Zip::Torrent {
            torrent, file_id, ..
        } => {
            let session = session.context("no BitTorrent session to read the zip")?;
            let cache = rangefetch::piece_cache(paths, source);
            let tail = rangefetch::fetch(
                session,
                torrent,
                *file_id,
                start,
                len - start,
                &cache,
                progress,
            )
            .await?;
            let (cd_at, cd_len) = central_directory(&tail)?;
            let cd = rangefetch::fetch(session, torrent, *file_id, cd_at, cd_len, &cache, progress)
                .await?;
            parse_central_directory(&cd, |_| true)
        }
        Zip::Ranges {
            transport,
            file,
            cache,
            ..
        } => {
            let t = transport.as_ref();
            let tail = cache.read(t, file, start, len - start, progress).await?;
            let (cd_at, cd_len) = central_directory(&tail)?;
            ensure!(
                cd_at.checked_add(cd_len).is_some_and(|end| end <= len),
                "the zip's directory is past its end"
            );
            let cd = cache.read(t, file, cd_at, cd_len, progress).await?;
            parse_central_directory(&cd, |_| true)
        }
    }
}

/// Downloads `entry` of the zip `file` by blocks, and writes it to `dest`
/// on a blocking thread while the next block arrives. An entry of at most
/// [`CACHE_BLOCKS`] blocks goes through the block cache, as a patch
/// archive read twice does.
#[allow(clippy::too_many_arguments)]
async fn stream_entry(
    transport: &dyn Transport,
    file: &RemoteFile,
    zip_len: u64,
    cache: &RangeCache,
    entry: &CdEntry,
    dest: &Path,
    progress: &Progress,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let start = entry.header_offset;
    ensure!(start < zip_len, "{} starts past the zip's end", entry.name);
    let end = (start + local_read_len(entry)).min(zip_len);
    let cached = end - start <= CACHE_BLOCKS * BLOCK;
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
    let (e, d) = (entry.clone(), dest.to_path_buf());
    let writer = tokio::task::spawn_blocking(move || {
        write_entry(
            &e,
            ChannelReader {
                rx,
                buf: Vec::new(),
                at: 0,
            },
            &d,
        )
    });
    progress.total.store(end - start, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    let mut at = start;
    let mut stopped = false;
    let mut read_err = None;
    while at < end {
        if stop.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
        // Blocks aligned to the cache's, so a second read finds them.
        let n = (BLOCK - at % BLOCK).min(end - at);
        let sub = Progress::default();
        let data = if cached {
            cache.read(transport, file, at, n, &sub).await
        } else {
            transport.read_range(file, at, n, &sub).await
        };
        let data = match data {
            Ok(d) => d,
            Err(e) => {
                read_err = Some(e);
                break;
            }
        };
        at += n;
        progress.done.store(at - start, Ordering::Relaxed);
        // The writer stops reading after the entry's data.
        if tx.send(data).await.is_err() {
            break;
        }
    }
    drop(tx);
    let written = writer.await.context("the entry writer panicked")?;
    if stopped {
        return Err(Stopped.into());
    }
    if let Some(e) = read_err {
        return Err(e);
    }
    written
}

/// Reads the blocks [`stream_entry`] sends, on a blocking thread.
struct ChannelReader {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    at: usize,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.buf.len() {
            match self.rx.blocking_recv() {
                Some(b) => {
                    self.buf = b;
                    self.at = 0;
                }
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// The zip's name for messages: its path in the container, or the URL.
fn archive_name(source: &Source) -> &str {
    source.archive.as_deref().unwrap_or(&source.url)
}

/// Identifies the archive of a source: its container and its path in it.
fn archive_key(source: &Source) -> u64 {
    fnv1a(
        format!(
            "{}\0{}",
            source.locator(),
            source.archive.as_deref().unwrap_or("")
        )
        .as_bytes(),
    )
}

fn header(key: u64, zip_len: u64) -> String {
    format!("{FORMAT} {key:016x} {zip_len}")
}

/// Writes the entries, one per line after the header. The name comes last, so
/// it may contain tabs; a name with a line break cannot be cached.
fn save_directory(path: &Path, header: &str, entries: &[CdEntry]) -> anyhow::Result<()> {
    let mut out = String::with_capacity(entries.len() * 80 + header.len() + 1);
    out.push_str(header);
    out.push('\n');
    for e in entries {
        ensure!(
            !e.name.contains(['\n', '\r']),
            "{:?} has a line break in its name",
            e.name
        );
        let crc = match e.crc32 {
            Some(crc) => format!("{crc:08X}"),
            None => "-".into(),
        };
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{crc}\t{}\n",
            e.header_offset, e.compressed_size, e.size, e.method, e.name
        ));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    write_atomic(path, out.as_bytes())
}

/// The entries saved by [`save_directory`], or `None` when the file is
/// missing, is from another archive or size, or does not parse.
fn load_directory(path: &Path, header: &str) -> Option<Vec<CdEntry>> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    if lines.next()? != header {
        return None;
    }
    lines
        .map(|line| {
            let mut f = line.splitn(6, '\t');
            let header_offset = f.next()?.parse().ok()?;
            let compressed_size = f.next()?.parse().ok()?;
            let size = f.next()?.parse().ok()?;
            let method = f.next()?.parse().ok()?;
            let crc32 = match f.next()? {
                "-" => None,
                hex => Some(u32::from_str_radix(hex, 16).ok()?),
            };
            let name = f.next()?.to_string();
            Some(CdEntry {
                name,
                header_offset,
                compressed_size,
                size,
                method,
                crc32,
            })
        })
        .collect()
}

fn u16_at(b: &[u8], at: usize) -> anyhow::Result<u16> {
    Ok(u16::from_le_bytes(
        b.get(at..at + 2)
            .context("truncated zip record")?
            .try_into()?,
    ))
}

fn u32_at(b: &[u8], at: usize) -> anyhow::Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(at..at + 4)
            .context("truncated zip record")?
            .try_into()?,
    ))
}

fn u64_at(b: &[u8], at: usize) -> anyhow::Result<u64> {
    Ok(u64::from_le_bytes(
        b.get(at..at + 8)
            .context("truncated zip record")?
            .try_into()?,
    ))
}

/// Finds the central directory (offset, size) from the last bytes of a zip.
pub fn central_directory(tail: &[u8]) -> anyhow::Result<(u64, u64)> {
    let eocd = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .context("no end of central directory record")?;
    let size = u64::from(u32_at(tail, eocd + 12)?);
    let offset = u64::from(u32_at(tail, eocd + 16)?);
    if offset != u64::from(u32::MAX) && size != u64::from(u32::MAX) {
        return Ok((offset, size));
    }
    let z64 = tail[..eocd]
        .windows(4)
        .rposition(|w| w == b"PK\x06\x06")
        .context("no zip64 end of central directory record")?;
    Ok((u64_at(tail, z64 + 48)?, u64_at(tail, z64 + 40)?))
}

/// Parses central directory records, keeping the entries `keep` accepts.
pub fn parse_central_directory(
    cd: &[u8],
    mut keep: impl FnMut(&str) -> bool,
) -> anyhow::Result<Vec<CdEntry>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 46 <= cd.len() {
        if cd[at..at + 4] != *b"PK\x01\x02" {
            bail!("bad central directory record at {at}");
        }
        let method = u16_at(cd, at + 10)?;
        let mut compressed_size = u64::from(u32_at(cd, at + 20)?);
        let mut size = u64::from(u32_at(cd, at + 24)?);
        let name_len = usize::from(u16_at(cd, at + 28)?);
        let extra_len = usize::from(u16_at(cd, at + 30)?);
        let comment_len = usize::from(u16_at(cd, at + 32)?);
        let mut header_offset = u64::from(u32_at(cd, at + 42)?);
        let crc32 = u32_at(cd, at + 16)?;
        let name_start = at + 46;
        let extra_start = name_start + name_len;
        let next = extra_start + extra_len + comment_len;
        let name = cd.get(name_start..extra_start).context("truncated name")?;
        let name = String::from_utf8_lossy(name);
        if keep(&name) {
            // Zip64 extra field: the 64-bit values, in order, of the fields set to all ones.
            let mut extra = cd
                .get(extra_start..extra_start + extra_len)
                .context("truncated extra")?;
            while extra.len() >= 4 {
                let id = u16_at(extra, 0)?;
                let len = usize::from(u16_at(extra, 2)?);
                let data = extra.get(4..4 + len).context("truncated extra field")?;
                if id == 1 {
                    let mut pos = 0;
                    for field in [&mut size, &mut compressed_size, &mut header_offset] {
                        if *field == u64::from(u32::MAX) {
                            *field = u64_at(data, pos)?;
                            pos += 8;
                        }
                    }
                }
                extra = &extra[4 + len..];
            }
            out.push(CdEntry {
                name: name.into_owned(),
                header_offset,
                compressed_size,
                size,
                method,
                crc32: Some(crc32),
            });
        }
        at = next;
    }
    Ok(out)
}

/// Bytes to read at [`CdEntry::header_offset`] to get the local header and
/// data (the local header's name and extra fields may differ from the
/// central directory's, so this leaves room for them).
pub fn local_read_len(e: &CdEntry) -> u64 {
    30 + 1024 + e.compressed_size
}

/// Extracts an entry's data from bytes read at its local header.
#[cfg(test)]
pub fn extract_local(e: &CdEntry, local: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    extract_local_into(e, local, &mut out)?;
    Ok(out)
}

/// Extracts an entry's data, read from its local header on, into `out`.
pub fn extract_local_into(
    e: &CdEntry,
    mut local: impl Read,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let mut header = [0u8; 30];
    local
        .read_exact(&mut header)
        .with_context(|| format!("reading the local header of {}", e.name))?;
    if header[..4] != *b"PK\x03\x04" {
        bail!("bad local file header for {}", e.name);
    }
    let skip = u64::from(u16_at(&header, 26)?) + u64::from(u16_at(&header, 28)?);
    std::io::copy(&mut (&mut local).take(skip), &mut std::io::sink())?;
    let mut data = local.take(e.compressed_size);
    let written = match e.method {
        0 => std::io::copy(&mut data, out)?,
        8 => std::io::copy(&mut flate2::read::DeflateDecoder::new(data), out)
            .with_context(|| format!("inflating {}", e.name))?,
        m => bail!("unsupported compression method {m} for {}", e.name),
    };
    ensure!(written == e.size, "{} is truncated", e.name);
    Ok(())
}

/// Writes one entry to `dest`, through a temporary name, checked against the
/// entry's CRC-32.
fn write_entry(e: &CdEntry, reader: impl Read, dest: &Path) -> anyhow::Result<()> {
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = dest.as_os_str().to_owned();
    tmp.push(".download");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut out = Crc32Writer::new(BufWriter::new(fs::File::create(&tmp)?));
        extract_local_into(e, reader, &mut out)?;
        let crc = out.crc32();
        out.flush()?;
        if let Some(want) = e.crc32 {
            ensure!(crc == want, "{} failed its CRC-32 check", e.name);
        }
        fs::rename(&tmp, dest)?;
        anyhow::Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Counts the CRC-32 of the bytes written through it.
struct Crc32Writer<W: Write> {
    inner: W,
    hasher: crc32fast::Hasher,
}

impl<W: Write> Crc32Writer<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: crc32fast::Hasher::new(),
        }
    }

    fn crc32(&self) -> u32 {
        self.hasher.clone().finalize()
    }
}

impl<W: Write> Write for Crc32Writer<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;
    use crate::finder::model::sources::Folder;
    use crate::finder::testserver::{Resource, Server};

    /// A zip of `files`, deflated and stored in turn.
    pub(crate) fn zip_with(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        for (i, (name, data)) in files.iter().enumerate() {
            let method = if i % 2 == 0 {
                zip::CompressionMethod::Deflated
            } else {
                zip::CompressionMethod::Stored
            };
            z.start_file(
                *name,
                zip::write::SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
        buf.into_inner()
    }

    #[test]
    fn directory_cache_round_trips_and_checks_its_header() {
        let dir = std::env::temp_dir().join(format!("kiln-zipdir-cache-{}", std::process::id()));
        let path = dir.join("zipdir.tsv");
        let entries = vec![
            CdEntry {
                name: "hacks/nes/patches/[1] a\tb.zip".into(),
                header_offset: 1_712_505_143,
                compressed_size: 49_403,
                size: 50_457,
                method: 8,
                crc32: Some(0x70E7_3D67),
            },
            CdEntry {
                name: "translations/gba/patches/[2].ips".into(),
                header_offset: 7,
                compressed_size: 8,
                size: 8,
                method: 0,
                crc32: None,
            },
        ];
        let want = header(0xABCD, 1234);
        save_directory(&path, &want, &entries).expect("saves");

        let loaded = load_directory(&path, &want).expect("loads with the same header");
        assert_eq!(loaded, entries);
        // Another archive size, or another archive, rebuilds the cache.
        assert!(load_directory(&path, &header(0xABCD, 1235)).is_none());
        assert!(load_directory(&path, &header(0xABCE, 1234)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_entries_through_the_central_directory() {
        let a: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
        let zip = zip_with(&[
            ("hacks/nes/patches/[1]a.zip", &a),
            ("hacks/nes/images/1.png", b"png"),
            ("translations/gba/patches/[2]b.ips", b"PATCHEOF"),
        ]);
        let tail_start = zip.len().saturating_sub(TAIL_LEN as usize);
        let (off, size) = central_directory(&zip[tail_start..]).unwrap();
        let cd = &zip[off as usize..(off + size) as usize];
        let entries = parse_central_directory(cd, |_| true).unwrap();
        assert_eq!(entries.len(), 3);
        for (e, want) in entries.iter().zip([&a[..], b"png", b"PATCHEOF"]) {
            let start = e.header_offset as usize;
            let end = (start + local_read_len(e) as usize).min(zip.len());
            assert_eq!(extract_local(e, &zip[start..end]).unwrap(), want);
            assert_eq!(e.crc32, Some(crc32fast::hash(want)));
        }
    }

    #[test]
    fn writes_an_entry_and_refuses_a_bad_crc() {
        let data = b"a patch, a patch, a patch".repeat(40);
        let zip = zip_with(&[("hacks/nes/patches/[1] a.ips", &data)]);
        let tail_start = zip.len().saturating_sub(TAIL_LEN as usize);
        let (off, size) = central_directory(&zip[tail_start..]).unwrap();
        let entry = parse_central_directory(&zip[off as usize..(off + size) as usize], |_| true)
            .unwrap()
            .remove(0);
        let local = &zip[entry.header_offset as usize..];

        let dir = std::env::temp_dir().join(format!("kiln-write-entry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let good = dir.join("good.ips");
        write_entry(&entry, local, &good).expect("writes the entry");
        assert_eq!(fs::read(&good).unwrap(), data);
        assert!(!dir.join("good.ips.download").exists());

        let bad = CdEntry {
            crc32: Some(entry.crc32.unwrap() ^ 1),
            ..entry
        };
        let refused = dir.join("bad.ips");
        assert!(write_entry(&bad, local, &refused).is_err());
        assert!(!refused.exists());
        assert!(!dir.join("bad.ips.download").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip64_end_record_gives_the_directory() {
        // Classic EOCD with the 32-bit fields saturated, preceded by a zip64 record.
        let mut tail = vec![0u8; 10];
        tail.extend_from_slice(b"PK\x06\x06");
        tail.extend_from_slice(&44u64.to_le_bytes());
        tail.extend_from_slice(&[0; 4]); // versions
        tail.extend_from_slice(&[0; 8]); // disk numbers
        tail.extend_from_slice(&[0; 16]); // entry counts
        tail.extend_from_slice(&11_035_029u64.to_le_bytes());
        tail.extend_from_slice(&12_562_414_888u64.to_le_bytes());
        tail.extend_from_slice(b"PK\x06\x07");
        tail.extend_from_slice(&[0; 16]);
        tail.extend_from_slice(b"PK\x05\x06");
        tail.extend_from_slice(&[0; 8]);
        tail.extend_from_slice(&u32::MAX.to_le_bytes());
        tail.extend_from_slice(&u32::MAX.to_le_bytes());
        tail.extend_from_slice(&[0; 2]);
        assert_eq!(
            central_directory(&tail).unwrap(),
            (12_562_414_888, 11_035_029)
        );
    }

    fn new_archives(name: &str) -> (Archives, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kiln-rangezip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let paths = Paths::new(&dir);
        fs::create_dir_all(&paths.cache).unwrap();
        let a = Archives::new(paths, reqwest::Client::new(), Arc::default());
        (a, dir)
    }

    fn source(toml: &str) -> Source {
        Folder::from_toml(&format!("format = 1\n[[source]]\n{toml}"))
            .sources
            .remove(0)
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn reads_a_zip_over_http_ranges() {
        // Stored, so the entry spans several blocks of the range cache.
        let big: Vec<u8> = (0..(3 * BLOCK as usize + 123))
            .map(|i| (i * 7 % 251) as u8)
            .collect();
        let small = b"a small deflated file ".repeat(100);
        let zip = zip_with(&[("roms/a.gb", &small), ("roms/big.bin", &big)]);
        let server = Server::start();
        server.put("/sets/Game Boy.zip", Resource::file(zip.clone()));
        server.put("/folder/inner/set.zip", Resource::file(zip));
        let (archives, dir) = new_archives("http");
        let stop = AtomicBool::new(false);
        runtime().block_on(async {
            for toml in [
                format!(
                    "url = \"{}\"\nas = \"archive\"",
                    server.url("/sets/Game%20Boy.zip")
                ),
                format!(
                    "url = \"{}\"\nas = \"archive\"\narchive = \"inner/set.zip\"",
                    server.url("/folder/")
                ),
            ] {
                let src = source(&toml);
                let p = Progress::default();
                let entries = archives.directory(None, &src, &p, false).await.unwrap();
                let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(names, ["roms/a.gb", "roms/big.bin"], "{toml}");
                for (e, want) in entries.iter().zip([&small[..], &big[..]]) {
                    let dest = dir.join("out").join(&e.name);
                    archives
                        .fetch_entry(None, &src, e, &dest, &p, &stop)
                        .await
                        .unwrap();
                    assert_eq!(fs::read(&dest).unwrap(), want, "{}", e.name);
                }
            }
            // The directory comes from the cache file the second time.
            let src = source(&format!(
                "url = \"{}\"\nas = \"archive\"",
                server.url("/sets/Game%20Boy.zip")
            ));
            let before = server.requests().len();
            let p = Progress::default();
            let again = Archives::new(
                archives.paths.clone(),
                reqwest::Client::new(),
                Arc::default(),
            );
            assert_eq!(
                again.directory(None, &src, &p, false).await.unwrap().len(),
                2
            );
            let gets = server.requests()[before..]
                .iter()
                .filter(|r| r.headers.contains_key("range") && r.method == "GET")
                .count();
            assert_eq!(gets, 0, "no ranges read for a cached directory");

            // A stopped fetch returns Stopped and leaves no file.
            let entries = again.directory(None, &src, &p, false).await.unwrap();
            stop.store(true, Ordering::Relaxed);
            let dest = dir.join("stopped.bin");
            let err = again
                .fetch_entry(None, &src, &entries[1], &dest, &p, &stop)
                .await
                .unwrap_err();
            assert!(err.is::<Stopped>(), "{err:#}");
            assert!(!dest.exists());
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_server_without_ranges_cannot_give_a_zip() {
        let server = Server::start();
        server.put(
            "/z.zip",
            Resource {
                ranges: false,
                ..Resource::file(zip_with(&[("a.gb", b"x")]))
            },
        );
        let (archives, dir) = new_archives("noranges");
        let src = source(&format!(
            "url = \"{}\"\nas = \"archive\"",
            server.url("/z.zip")
        ));
        runtime().block_on(async {
            let err = archives
                .directory(None, &src, &Progress::default(), false)
                .await
                .unwrap_err();
            assert_eq!(format!("{err}"), no_ranges(&src));
        });
        let _ = fs::remove_dir_all(&dir);
    }
}
