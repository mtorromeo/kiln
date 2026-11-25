//! Reads a byte range of one file of a torrent, without downloading the file.
//!
//! The ROM hack patches live inside a single 12.5 GB zip of the romhacking.net
//! dump. The SD card is vfat (no sparse files, 4 GB cap), so the file can never
//! exist on disk. Instead each piece the range touches is kept in its own file
//! under a cache directory, and librqbit fetches just those pieces: the torrent
//! is added with no file selected and the range is read through a stream,
//! whose pieces librqbit prioritizes even for unselected files.
//!
//! Pieces whose data was read through the stream are verified (librqbit only
//! serves verified pieces), so they become cache entries that later reads use
//! without starting the torrent. librqbit's own initial check cannot find them:
//! the first missing piece marks the whole file as broken.
//!
//! The other transports read ranges with [`Transport::read_range`], and
//! [`RangeCache`] keeps the blocks they read in the same way, one file per
//! block, in a folder named by a hash of the file's URL, size and version.

use std::fs::{self, File, OpenOptions};
use std::io::SeekFrom;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail, ensure};
use librqbit::api::TorrentIdOrHash;
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrentShared, Session,
    TorrentMetadata,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tracing::{debug, info};

use crate::finder::model::paths::Paths;
use crate::finder::model::sources::{Source, fnv1a};
use crate::finder::torrent;
use crate::finder::transport::{Progress, RemoteFile, Transport};

/// Pieces kept in the cache directory; older ones are removed first.
const CACHE_PIECES: usize = 8;
/// A fetch fails after this long without receiving data.
const STALL_AFTER: Duration = Duration::from_secs(120);
/// Bytes read from the stream at a time (progress granularity).
const READ_CHUNK: usize = 256 * 1024;

/// Layout of a torrent's pieces and files.
#[derive(Debug, Clone)]
pub struct Layout {
    pub piece_len: u64,
    /// Offset in the torrent of every file, indexed by file id.
    pub offsets: Arc<[u64]>,
    pub total_len: u64,
}

impl Layout {
    pub fn of(torrent: &[u8]) -> anyhow::Result<Self> {
        let piece_len = torrent::torrent_piece_length(torrent)?;
        let files = torrent::torrent_files(torrent)?;
        let mut offsets = Vec::with_capacity(files.len());
        let mut at = 0u64;
        for f in &files {
            offsets.push(at);
            at += f.len;
        }
        Ok(Self {
            piece_len,
            offsets: offsets.into(),
            total_len: at,
        })
    }

    /// Pieces covering `len` bytes at `offset` of file `file_id`.
    fn pieces(&self, file_id: usize, offset: u64, len: u64) -> anyhow::Result<(u64, u64)> {
        let start = self.offsets.get(file_id).context("no such file")? + offset;
        let end = start + len.max(1);
        if end > self.total_len {
            bail!("range past the end of the torrent");
        }
        Ok((start / self.piece_len, (end - 1) / self.piece_len))
    }
}

/// Verified pieces of one torrent, one file each (`<dir>/<index>`).
#[derive(Debug, Clone)]
pub struct PieceCache {
    dir: PathBuf,
}

impl PieceCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, piece: u64) -> PathBuf {
        self.dir.join(piece.to_string())
    }

    /// Where a piece is written while it downloads.
    fn part_path(&self, piece: u64) -> PathBuf {
        self.dir.join(format!("{piece}.part"))
    }

    fn has(&self, piece: u64, len: u64) -> bool {
        fs::metadata(self.path(piece)).is_ok_and(|m| m.len() == len)
    }

    /// Reads `buf.len()` bytes at absolute torrent offset `abs` from cached pieces.
    fn read(&self, layout: &Layout, abs: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let at = abs + done as u64;
            let piece = at / layout.piece_len;
            let within = at % layout.piece_len;
            let n = (buf.len() - done).min(usize::try_from(layout.piece_len - within)?);
            let path = self.path(piece);
            let f = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
            f.read_exact_at(&mut buf[done..done + n], within)?;
            done += n;
        }
        // Touch the pieces so eviction keeps recently used ones.
        let (first, last) = (
            abs / layout.piece_len,
            (abs + buf.len() as u64 - 1) / layout.piece_len,
        );
        for p in first..=last {
            if let Ok(f) = File::options().append(true).open(self.path(p)) {
                let _ = f.set_modified(SystemTime::now());
            }
        }
        Ok(())
    }

    /// Removes partial pieces left by a failed fetch.
    fn discard_parts(&self) {
        for e in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|x| x == "part") {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// Promotes downloaded pieces `first..=last` (verified by librqbit, since
    /// the stream served them) and drops every other partial piece.
    fn commit(&self, first: u64, last: u64) {
        for p in first..=last {
            let _ = fs::rename(self.part_path(p), self.path(p));
        }
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut done = Vec::new();
        for e in dir.flatten() {
            let path = e.path();
            if path.extension().is_some_and(|x| x == "part") {
                let _ = fs::remove_file(&path);
            } else if let Ok(m) = e.metadata() {
                done.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
            }
        }
        if done.len() > CACHE_PIECES {
            done.sort();
            for (_, path) in &done[..done.len() - CACHE_PIECES] {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Reads `len` bytes at `offset` of file `file_id` of `torrent`.
///
/// Uses the cached pieces when they cover the range; otherwise adds the
/// torrent to `session`, reads through a stream and removes it again.
pub async fn fetch(
    session: &Arc<Session>,
    torrent: &[u8],
    file_id: usize,
    offset: u64,
    len: u64,
    cache: &PieceCache,
    progress: &Progress,
) -> anyhow::Result<Vec<u8>> {
    ensure_cached(session, torrent, file_id, offset, len, cache, progress).await?;
    let layout = Layout::of(torrent)?;
    let mut buf = vec![0u8; usize::try_from(len)?];
    cache.read(&layout, layout.offsets[file_id] + offset, &mut buf)?;
    Ok(buf)
}

/// Reads cached pieces in order: a range made available by [`ensure_cached`],
/// read without holding it in memory.
pub struct CacheReader {
    cache: PieceCache,
    layout: Layout,
    abs: u64,
    end: u64,
}

impl CacheReader {
    pub fn new(
        torrent: &[u8],
        file_id: usize,
        offset: u64,
        len: u64,
        cache: &PieceCache,
    ) -> anyhow::Result<Self> {
        let layout = Layout::of(torrent)?;
        let abs = layout.offsets.get(file_id).context("no such file")? + offset;
        Ok(Self {
            cache: cache.clone(),
            end: (abs + len).min(layout.total_len),
            layout,
            abs,
        })
    }
}

impl std::io::Read for CacheReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = usize::try_from((self.end - self.abs).min(buf.len() as u64))
            .map_err(std::io::Error::other)?
            .min(READ_CHUNK);
        if n == 0 {
            return Ok(0);
        }
        self.cache
            .read(&self.layout, self.abs, &mut buf[..n])
            .map_err(std::io::Error::other)?;
        self.abs += n as u64;
        Ok(n)
    }
}

/// Makes the pieces holding `len` bytes at `offset` of file `file_id` of
/// `torrent` available in `cache`. It adds the torrent to `session`, reads
/// the range through a stream and removes the torrent again. The read data
/// is dropped, since the storage writes the pieces to the cache.
pub async fn ensure_cached(
    session: &Arc<Session>,
    torrent: &[u8],
    file_id: usize,
    offset: u64,
    len: u64,
    cache: &PieceCache,
    progress: &Progress,
) -> anyhow::Result<()> {
    let layout = Layout::of(torrent)?;
    let (first, last) = layout.pieces(file_id, offset, len)?;
    // More would evict pieces of the range itself.
    ensure!(
        last - first < CACHE_PIECES as u64,
        "range of {len} bytes is too large to fetch"
    );
    let abs = layout.offsets[file_id] + offset;
    let cached = (first..=last).all(|p| {
        let plen = layout
            .piece_len
            .min(layout.total_len - p * layout.piece_len);
        cache.has(p, plen)
    });
    if cached {
        debug!("range {abs}+{len} from cached pieces {first}..={last}");
        progress.done.store(len, Ordering::Relaxed);
        return Ok(());
    }

    fs::create_dir_all(&cache.dir).with_context(|| format!("creating {}", cache.dir.display()))?;
    let span_end = ((last + 1) * layout.piece_len).min(layout.total_len);
    progress
        .total
        .store(span_end - first * layout.piece_len, Ordering::Relaxed);
    info!("fetching pieces {first}..={last} for range {abs}+{len}");
    let opts = AddTorrentOptions {
        only_files: Some(Vec::new()),
        overwrite: true,
        storage_factory: Some(
            PieceStorageFactory {
                cache: cache.clone(),
                layout: layout.clone(),
            }
            .boxed(),
        ),
        ..Default::default()
    };
    let handle = match session
        .add_torrent(AddTorrent::from_bytes(torrent.to_vec()), Some(opts))
        .await?
    {
        AddTorrentResponse::Added(_, handle) => handle,
        AddTorrentResponse::AlreadyManaged(id, _) => {
            session.delete(TorrentIdOrHash::Id(id), false).await?;
            bail!("torrent was still active, retrying")
        }
        AddTorrentResponse::ListOnly(_) => bail!("torrent added in list-only mode"),
    };
    let id = handle.id();
    let result = async {
        let mut stream = handle.clone().stream(file_id).await?;
        stream.seek(SeekFrom::Start(offset)).await?;
        let len = usize::try_from(len)?;
        let mut buf = vec![0u8; READ_CHUNK];
        let mut done = 0;
        // The stream only returns verified pieces (8 MiB, minutes on the
        // console's Wi-Fi): progress is the bytes received from peers.
        let mut last_change = Instant::now();
        let mut last_fetched = 0;
        while done < len {
            let n = (len - done).min(READ_CHUNK);
            let read = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf[..n]));
            match read.await {
                Ok(Ok(0)) => bail!("unexpected end of file"),
                Ok(Ok(n)) => {
                    done += n;
                    last_change = Instant::now();
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => {
                    let stats = handle.stats();
                    if let Some(e) = stats.error {
                        bail!("{e}");
                    }
                    let (peers, fetched) = stats.live.as_ref().map_or((0, 0), |l| {
                        (l.snapshot.peer_stats.live, l.snapshot.fetched_bytes)
                    });
                    progress.peers.store(peers as u64, Ordering::Relaxed);
                    progress.done.store(fetched, Ordering::Relaxed);
                    if fetched != last_fetched {
                        last_fetched = fetched;
                        last_change = Instant::now();
                    }
                    if last_change.elapsed() > STALL_AFTER {
                        bail!("no data for {}s ({peers} peers)", STALL_AFTER.as_secs());
                    }
                }
            }
        }
        anyhow::Ok(())
    }
    .await;
    session.delete(TorrentIdOrHash::Id(id), false).await?;
    if let Err(e) = result {
        cache.discard_parts();
        return Err(e);
    }
    progress
        .done
        .store(progress.total.load(Ordering::Relaxed), Ordering::Relaxed);
    cache.commit(first, last);
    Ok(())
}

/// Creates a [`PieceStorage`].
#[derive(Clone)]
struct PieceStorageFactory {
    cache: PieceCache,
    layout: Layout,
}

impl StorageFactory for PieceStorageFactory {
    type Storage = PieceStorage;

    fn create(
        &self,
        _: &ManagedTorrentShared,
        _: &TorrentMetadata,
    ) -> anyhow::Result<PieceStorage> {
        Ok(PieceStorage {
            cache: self.cache.clone(),
            layout: self.layout.clone(),
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

/// librqbit storage writing each piece to `<cache>/<index>.part`.
#[derive(Clone)]
struct PieceStorage {
    cache: PieceCache,
    layout: Layout,
}

impl PieceStorage {
    /// Splits `len` bytes at `offset` of `file_id` into (piece, offset in piece, len).
    fn spans(
        &self,
        file_id: usize,
        offset: u64,
        len: usize,
    ) -> anyhow::Result<impl Iterator<Item = (u64, u64, usize)> + use<>> {
        let abs = self.layout.offsets.get(file_id).context("no such file")? + offset;
        let piece_len = self.layout.piece_len;
        let mut done = 0usize;
        Ok(std::iter::from_fn(move || {
            if done >= len {
                return None;
            }
            let at = abs + done as u64;
            let within = at % piece_len;
            let n = (len - done).min(usize::try_from(piece_len - within).unwrap_or(usize::MAX));
            done += n;
            Some((at / piece_len, within, n))
        }))
    }
}

impl TorrentStorage for PieceStorage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> anyhow::Result<()> {
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let mut done = 0;
        for (piece, within, n) in self.spans(file_id, offset, buf.len())? {
            let f = File::open(self.cache.part_path(piece))?;
            // Short reads (data not downloaded yet) are errors: the piece is then re-fetched.
            f.read_exact_at(&mut buf[done..done + n], within)?;
            done += n;
        }
        Ok(())
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let mut done = 0;
        for (piece, within, n) in self.spans(file_id, offset, buf.len())? {
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(self.cache.part_path(piece))?;
            f.write_all_at(&buf[done..done + n], within)?;
            done += n;
        }
        Ok(())
    }

    fn remove_file(&self, _: usize, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn remove_directory_if_empty(&self, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn ensure_file_length(&self, _: usize, _: u64) -> anyhow::Result<()> {
        Ok(())
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(self.clone()))
    }
}

/// The size of a block of [`RangeCache`].
pub const BLOCK: u64 = 1 << 20;
/// Blocks kept in one [`RangeCache`]; older ones are removed first. A read
/// of more blocks bypasses the cache.
pub const CACHE_BLOCKS: u64 = 16;

/// Blocks of one remote file read through [`Transport::read_range`], one
/// file each (`<dir>/<block>`). A different URL, size or version of the
/// file is another folder, so a changed file is never read from old
/// blocks.
#[derive(Debug, Clone)]
pub struct RangeCache {
    dir: PathBuf,
    /// The file's size.
    len: u64,
}

impl RangeCache {
    /// The cache of the file at `url` under `tmp/ranges/`.
    pub fn new(tmp: &Path, url: &str, len: u64, version: Option<&str>) -> Self {
        let key = format!("{url}\0{len}\0{}", version.unwrap_or(""));
        Self {
            dir: tmp.join("ranges").join(format!(
                "{:016x}",
                crate::finder::model::sources::fnv1a(key.as_bytes())
            )),
            len,
        }
    }

    /// `len` bytes of `file` at `offset`, from cached blocks where there
    /// are some. A read of more than [`CACHE_BLOCKS`] blocks goes straight
    /// to the transport.
    pub async fn read(
        &self,
        transport: &dyn Transport,
        file: &RemoteFile,
        offset: u64,
        len: u64,
        progress: &Progress,
    ) -> anyhow::Result<Vec<u8>> {
        ensure!(
            offset.checked_add(len).is_some_and(|end| end <= self.len),
            "range past the end of the file"
        );
        if len == 0 {
            return Ok(Vec::new());
        }
        let (first, last) = (offset / BLOCK, (offset + len - 1) / BLOCK);
        if last - first >= CACHE_BLOCKS {
            return transport.read_range(file, offset, len, progress).await;
        }
        tokio::fs::create_dir_all(&self.dir)
            .await
            .with_context(|| format!("creating {}", self.dir.display()))?;
        progress.total.store(len, Ordering::Relaxed);
        let mut out = Vec::with_capacity(usize::try_from(len)?);
        for block in first..=last {
            let start = block * BLOCK;
            let size = BLOCK.min(self.len - start);
            let path = self.dir.join(block.to_string());
            let data = match tokio::fs::read(&path).await {
                Ok(d) if d.len() as u64 == size => {
                    let now = std::fs::FileTimes::new().set_modified(SystemTime::now());
                    let _ = File::options()
                        .append(true)
                        .open(&path)
                        .and_then(|f| f.set_times(now));
                    d
                }
                _ => {
                    let sub = Progress::default();
                    let d = transport.read_range(file, start, size, &sub).await?;
                    ensure!(d.len() as u64 == size, "short read of block {block}");
                    let part = self.dir.join(format!("{block}.part"));
                    tokio::fs::write(&part, &d).await?;
                    tokio::fs::rename(&part, &path).await?;
                    d
                }
            };
            let from = usize::try_from(offset.max(start) - start)?;
            let to = usize::try_from((offset + len).min(start + size) - start)?;
            out.extend_from_slice(&data[from..to]);
            progress.done.store(out.len() as u64, Ordering::Relaxed);
        }
        self.evict();
        Ok(out)
    }

    /// Keeps the [`CACHE_BLOCKS`] blocks used last.
    fn evict(&self) {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut blocks: Vec<(SystemTime, PathBuf)> = dir
            .flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if blocks.len() > CACHE_BLOCKS as usize {
            blocks.sort();
            for (_, path) in &blocks[..blocks.len() - CACHE_BLOCKS as usize] {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Folder of the pieces of the source's torrent, kept per torrent: they are
/// the same whichever zip of it is read.
pub fn piece_dir(paths: &Paths, source: &Source) -> PathBuf {
    paths
        .tmp
        .join("pieces")
        .join(format!("{:016x}", fnv1a(source.locator().as_bytes())))
}

/// The pieces of the source's torrent, see [`piece_dir`].
pub fn piece_cache(paths: &Paths, source: &Source) -> PieceCache {
    PieceCache::new(piece_dir(paths, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            piece_len: 10,
            offsets: vec![0, 25, 25, 40].into(),
            total_len: 47,
        }
    }

    #[test]
    fn ranges_map_to_the_pieces_they_touch() {
        let l = layout();
        assert_eq!(l.pieces(0, 0, 10).unwrap(), (0, 0));
        assert_eq!(l.pieces(0, 5, 10).unwrap(), (0, 1));
        assert_eq!(l.pieces(1, 0, 15).unwrap(), (2, 3));
        assert_eq!(l.pieces(3, 0, 7).unwrap(), (4, 4));
        assert!(l.pieces(3, 0, 8).is_err());
    }

    #[test]
    fn writes_split_across_piece_files() {
        let dir = std::env::temp_dir().join(format!("rangefetch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let s = PieceStorage {
            cache: PieceCache::new(dir.clone()),
            layout: layout(),
        };
        let data: Vec<u8> = (0..20).collect();
        s.pwrite_all(1, 2, &data).unwrap(); // absolute 27..47: pieces 2, 3, 4
        let mut back = vec![0u8; 20];
        s.pread_exact(1, 2, &mut back).unwrap();
        assert_eq!(back, data);
        assert_eq!(
            fs::read(dir.join("3.part")).unwrap(),
            (3..13).collect::<Vec<u8>>()
        );

        let cache = PieceCache::new(dir.clone());
        cache.commit(2, 4);
        let mut out = vec![0u8; 12];
        cache.read(&layout(), 30, &mut out).unwrap();
        assert_eq!(out, (3..15).collect::<Vec<u8>>());
        let _ = fs::remove_dir_all(&dir);
    }
    /// Downloads the romhacking.net dump's central directory and one patch.
    /// Network: `cargo test --target x86_64-unknown-linux-gnu rangefetch -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads ~16 MB over BitTorrent"]
    async fn fetches_a_patch_from_the_rhdn_dump() {
        use crate::finder::{install::rhdn, torrentzip};
        let _ = tracing_subscriber::fmt().try_init();
        let dir = std::env::temp_dir().join("rangefetch-net");
        let paths = crate::finder::model::paths::Paths::new(&dir);
        fs::create_dir_all(&paths.cache).unwrap();
        let http = reqwest::Client::new();
        let torrent =
            crate::finder::torrent::fetch_torrent(&paths, &http, None, &rhdn::test_source(), false)
                .await
                .unwrap();
        let files = torrent::torrent_files(&torrent).unwrap();
        let file_id = files
            .iter()
            .position(|f| f.path == rhdn::test_source().archive.expect("the dump is a zip"))
            .unwrap();
        let len = files[file_id].len;
        let session =
            Session::new_with_opts(paths.tmp.clone(), crate::finder::torrent::session_options())
                .await
                .unwrap();
        let cache = crate::finder::torrent::rangefetch::piece_cache(&paths, &rhdn::test_source());
        let progress = Progress::default();

        let t = Instant::now();
        let tail = fetch(
            &session,
            &torrent,
            file_id,
            len - torrentzip::TAIL_LEN,
            torrentzip::TAIL_LEN,
            &cache,
            &progress,
        )
        .await
        .unwrap();
        let (cd_off, cd_len) = torrentzip::central_directory(&tail).unwrap();
        eprintln!("tail in {:?}: cd at {cd_off}+{cd_len}", t.elapsed());

        let t = Instant::now();
        let cd = fetch(
            &session, &torrent, file_id, cd_off, cd_len, &cache, &progress,
        )
        .await
        .unwrap();
        // Kept for tools/gen-patches.py (--cd).
        fs::write(dir.join("rhdn-cd.bin"), &cd).unwrap();
        let entries = torrentzip::parse_central_directory(&cd, rhdn::is_patch_entry).unwrap();
        eprintln!("cd in {:?}: {} patch entries", t.elapsed(), entries.len());

        let e = entries
            .iter()
            .find(|e| e.name == "hacks/gba/patches/[6380]Pac-Man Collection+.zip")
            .expect("known patch is listed");
        let t = Instant::now();
        let local = fetch(
            &session,
            &torrent,
            file_id,
            e.header_offset,
            torrentzip::local_read_len(e),
            &cache,
            &progress,
        )
        .await
        .unwrap();
        let data = torrentzip::extract_local(e, &local).unwrap();
        eprintln!("patch in {:?}: {} bytes", t.elapsed(), data.len());
        let names: Vec<String> = zip::ZipArchive::new(std::io::Cursor::new(&data))
            .unwrap()
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        eprintln!("archive: {names:?}");
        let pieces = fs::read_dir(crate::finder::torrent::rangefetch::piece_dir(
            &paths,
            &rhdn::test_source(),
        ))
        .unwrap()
        .count();
        eprintln!("cached pieces: {pieces}");
    }
    /// Downloads the dump's `romhacking.sql.zip` (for tools/gen-patches.py)
    /// and the patch archives under 3 MB of the disc systems, into
    /// `$TMPDIR/rangefetch-net/` and its `<console>/` folders.
    /// Needs `rhdn-cd.bin` from [`fetches_a_patch_from_the_rhdn_dump`].
    /// Network: `cargo test --target x86_64-unknown-linux-gnu fetches_the_sql_and_disc_samples -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads ~700 MB over BitTorrent"]
    async fn fetches_the_sql_and_disc_samples() {
        use crate::finder::{install::rhdn, torrentzip};
        let _ = tracing_subscriber::fmt().try_init();
        let dir = std::env::temp_dir().join("rangefetch-net");
        let paths = crate::finder::model::paths::Paths::new(&dir);
        fs::create_dir_all(&paths.cache).unwrap();
        let http = reqwest::Client::new();
        let torrent =
            crate::finder::torrent::fetch_torrent(&paths, &http, None, &rhdn::test_source(), false)
                .await
                .unwrap();
        let files = torrent::torrent_files(&torrent).unwrap();
        let session =
            Session::new_with_opts(paths.tmp.clone(), crate::finder::torrent::session_options())
                .await
                .unwrap();
        let progress = Progress::default();

        let sql = files
            .iter()
            .position(|f| f.path.ends_with("romhacking.sql.zip"))
            .expect("the SQL export is in the torrent");
        let out = dir.join("romhacking.sql.zip");
        if !out.exists() {
            let cache = PieceCache::new(paths.tmp.join("sql"));
            let data = fetch(
                &session,
                &torrent,
                sql,
                0,
                files[sql].len,
                &cache,
                &progress,
            )
            .await
            .unwrap();
            fs::write(&out, &data).unwrap();
            let _ = fs::remove_dir_all(paths.tmp.join("sql"));
        }
        eprintln!("sql: {} bytes", fs::metadata(&out).unwrap().len());

        let file_id = files
            .iter()
            .position(|f| f.path == rhdn::test_source().archive.expect("the dump is a zip"))
            .unwrap();
        let cd = fs::read(dir.join("rhdn-cd.bin")).expect("rhdn-cd.bin");
        let consoles = ["psx", "segacd", "tgcd", "ngcd"];
        let console_of = |n: &str| {
            let l = n.to_ascii_lowercase();
            consoles
                .into_iter()
                .find(|c| l.contains(&format!("/{c}/patches/")))
                .filter(|_| l.ends_with(".zip") || l.ends_with(".7z"))
        };
        let sample = |e: &torrentzip::CdEntry| {
            let c = console_of(&e.name).expect("filtered");
            dir.join(c).join(e.name.rsplit('/').next().unwrap())
        };
        let mut entries =
            torrentzip::parse_central_directory(&cd, |n| console_of(n).is_some()).unwrap();
        entries.retain(|e| e.compressed_size < 3_000_000 && !sample(e).exists());
        entries.sort_by_key(|e| e.header_offset);
        let cache = crate::finder::torrent::rangefetch::piece_cache(&paths, &rhdn::test_source());
        // Neighbouring entries in one read: one torrent add per span.
        let mut i = 0;
        while i < entries.len() {
            let start = entries[i].header_offset;
            let mut j = i;
            while j + 1 < entries.len()
                && entries[j + 1].header_offset + torrentzip::local_read_len(&entries[j + 1])
                    < start + (48 << 20)
            {
                j += 1;
            }
            let end = (entries[j].header_offset + torrentzip::local_read_len(&entries[j]))
                .min(files[file_id].len);
            let span = fetch(
                &session,
                &torrent,
                file_id,
                start,
                end - start,
                &cache,
                &progress,
            )
            .await
            .unwrap();
            for e in &entries[i..=j] {
                let at = usize::try_from(e.header_offset - start).unwrap();
                match torrentzip::extract_local(e, &span[at..]) {
                    Ok(data) => {
                        let path = sample(e);
                        fs::create_dir_all(path.parent().unwrap()).unwrap();
                        fs::write(path, data).unwrap();
                    }
                    Err(err) => eprintln!("{}: {err:#}", e.name),
                }
            }
            eprintln!("{}/{} archives", j + 1, entries.len());
            i = j + 1;
        }
        let _ = fs::remove_dir_all(paths.tmp.join("rhdn"));
    }

    /// Downloads GBA ROMs and their romhacking.net patches (a BPS in a zip,
    /// an IPS/BPS in a 7z), then installs the patched games.
    /// Network: `cargo test --target x86_64-unknown-linux-gnu patches_a_real_rom -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads ROMs and patches over BitTorrent"]
    async fn patches_a_real_rom() {
        use crate::finder::install::{library, patch, patches, rhdn};
        use crate::systems::folders::RomFolder;
        let dir = std::env::temp_dir().join("rangefetch-net");
        let paths = crate::finder::model::paths::Paths::new(&dir);
        fs::create_dir_all(&paths.cache).unwrap();
        let http = reqwest::Client::new();
        let session =
            Session::new_with_opts(paths.tmp.clone(), crate::finder::torrent::session_options())
                .await
                .unwrap();
        let system = RomFolder::by_id("GBA").unwrap();
        let folder =
            crate::finder::model::sources::test_folder(system).expect("KILN_SOURCES_DIR is set");
        let source = &folder.sources[0];
        let torrent = crate::finder::torrent::fetch_torrent(&paths, &http, None, source, false)
            .await
            .unwrap();
        let files = torrent::torrent_files(&torrent).unwrap();
        let archives = Arc::new(crate::finder::torrentzip::Archives::new(
            paths.clone(),
            http.clone(),
            Arc::new(crate::finder::model::credentials::Credentials::default()),
        ));
        let store = rhdn::Store::new(paths.clone(), archives);
        let tctx = crate::finder::transport::Context {
            paths: paths.clone(),
            http: http.clone(),
            session: Some(session.clone()),
            credentials: Arc::default(),
        };
        let roms = dir.join("Roms/GBA");
        fs::create_dir_all(&roms).unwrap();

        for key in ["h6380", "h6470"] {
            let p = patches::by_key(system, key).unwrap();
            // The base ROM, read out of the No-Intro torrent like a patch.
            let want = format!("{}{}.zip", source.path, p.base);
            let id = files
                .iter()
                .position(|f| f.path == want)
                .expect("base ROM in the set");
            let cache = PieceCache::new(paths.tmp.join("gba-pieces"));
            let zip = fetch(
                &session,
                &torrent,
                id,
                0,
                files[id].len,
                &cache,
                &Progress::default(),
            )
            .await
            .unwrap();
            let base = roms.join(format!("{}.zip", p.base));
            fs::write(&base, &zip).unwrap();

            let data = store.archive(&tctx, p, &Progress::default()).await.unwrap();
            let unpacker = patches::Unpacker::new(&paths);
            let names =
                patches::list_patch_files(&unpacker, p.archive, &data, &p.file_name()).unwrap();
            eprintln!("{key} ({:?}) patch files: {names:?}", p.archive);
            let file = names.last().expect("a patch file");
            let bytes = patches::read_patch_file(&unpacker, p.archive, &data, file).unwrap();
            let (dest, verified) = library::install_patched(
                system,
                &roms,
                &base,
                &paths.tmp.join("patches"),
                &paths.states,
                &p.output_stem(),
                |rom, out| patch::apply_to_rom(&bytes, rom, out, p.crc32),
            )
            .unwrap();
            eprintln!("installed {} ({verified:?})", dest.display());
            assert_eq!(verified, crate::finder::install::patch_io::Verified::Yes);
        }
    }
}
