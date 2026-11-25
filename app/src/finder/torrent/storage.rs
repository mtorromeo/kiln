//! librqbit storage that writes a single file of a multi-file torrent.
//!
//! The default filesystem storage opens every file of the torrent (thousands for
//! a full set, beyond the fd limit) and creates them all on disk. Here only the
//! selected file is a real file (`<part>`); the bytes of neighbouring files that
//! share its first and last piece go to two small side files (`<part>.head`,
//! `<part>.tail`) so those pieces can be hash-checked and resumed. Anything else
//! is never requested, because only the selected file's pieces are downloaded.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};

/// Paths of the files a [`SingleFileStorage`] writes for one download.
#[derive(Debug, Clone)]
pub struct PartFiles {
    /// The selected file's content, renamed to its final name when complete.
    pub part: PathBuf,
    /// Bytes of the previous file(s) inside the first piece.
    pub head: PathBuf,
    /// Bytes of the next file(s) inside the last piece.
    pub tail: PathBuf,
}

impl PartFiles {
    pub fn new(part: PathBuf) -> Self {
        let side = |ext: &str| {
            let mut name = part.clone().into_os_string();
            name.push(ext);
            PathBuf::from(name)
        };
        Self {
            head: side(".head"),
            tail: side(".tail"),
            part,
        }
    }

    /// Removes the side files, ignoring missing ones.
    pub fn remove_side_files(&self) {
        for p in [&self.head, &self.tail] {
            let _ = fs::remove_file(p);
        }
    }
}

/// Creates a [`SingleFileStorage`] for torrent file `file_id`.
#[derive(Debug, Clone)]
pub struct SingleFileStorageFactory {
    file_id: usize,
    files: PartFiles,
}

impl SingleFileStorageFactory {
    pub fn new(file_id: usize, files: PartFiles) -> Self {
        Self { file_id, files }
    }
}

impl StorageFactory for SingleFileStorageFactory {
    type Storage = SingleFileStorage;

    fn create(
        &self,
        _shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<SingleFileStorage> {
        let fi = metadata
            .file_infos
            .get(self.file_id)
            .with_context(|| format!("torrent has no file #{}", self.file_id))?;
        let lengths = metadata.lengths();
        let piece_len = u64::from(lengths.default_piece_length());
        let start = fi.offset_in_torrent;
        let end = start + fi.len;
        let span_start = start / piece_len * piece_len;
        let span_end = end
            .div_ceil(piece_len)
            .saturating_mul(piece_len)
            .min(lengths.total_length());
        Ok(SingleFileStorage {
            file_id: self.file_id,
            offsets: metadata
                .file_infos
                .iter()
                .map(|f| f.offset_in_torrent)
                .collect::<Vec<_>>()
                .into(),
            start,
            end,
            span_start,
            span_end,
            paths: self.files.clone(),
            handles: None,
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

#[derive(Clone)]
struct Handles {
    part: Arc<File>,
    head: Arc<File>,
    tail: Arc<File>,
}

/// Where a byte range of the torrent lives on disk.
enum Location<'a> {
    Part(&'a File, u64),
    Side(&'a File, u64),
}

/// See the [module docs](self).
#[derive(Clone)]
pub struct SingleFileStorage {
    file_id: usize,
    /// Offset in the torrent of every file, indexed by file id.
    offsets: Arc<[u64]>,
    /// Absolute range of the selected file.
    start: u64,
    end: u64,
    /// Absolute range covered by the selected file's pieces.
    span_start: u64,
    span_end: u64,
    paths: PartFiles,
    handles: Option<Handles>,
}

impl SingleFileStorage {
    fn handles(&self) -> anyhow::Result<&Handles> {
        self.handles.as_ref().context("storage not initialized")
    }

    /// Maps `len` bytes at `offset` of file `file_id` to a file and offset.
    fn locate(&self, file_id: usize, offset: u64, len: usize) -> anyhow::Result<Location<'_>> {
        let h = self.handles()?;
        if file_id == self.file_id {
            return Ok(Location::Part(&h.part, offset));
        }
        let abs = self.offsets.get(file_id).context("no such file")? + offset;
        let abs_end = abs + len as u64;
        if abs >= self.span_start && abs_end <= self.start {
            Ok(Location::Side(&h.head, abs - self.span_start))
        } else if abs >= self.end && abs_end <= self.span_end {
            Ok(Location::Side(&h.tail, abs - self.end))
        } else {
            bail!("file #{file_id} range {abs}..{abs_end} is outside the selected file's pieces")
        }
    }
}

fn open_rw(path: &Path) -> anyhow::Result<Arc<File>> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    Ok(Arc::new(f))
}

impl TorrentStorage for SingleFileStorage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> anyhow::Result<()> {
        if let Some(dir) = self.paths.part.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        self.handles = Some(Handles {
            part: open_rw(&self.paths.part)?,
            head: open_rw(&self.paths.head)?,
            tail: open_rw(&self.paths.tail)?,
        });
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let (Location::Part(f, at) | Location::Side(f, at)) =
            self.locate(file_id, offset, buf.len())?;
        // Short reads (data not downloaded yet) are errors: the piece is then re-fetched.
        Ok(f.read_exact_at(buf, at)?)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let (Location::Part(f, at) | Location::Side(f, at)) =
            self.locate(file_id, offset, buf.len())?;
        Ok(f.write_all_at(buf, at)?)
    }

    fn remove_file(&self, file_id: usize, _filename: &Path) -> anyhow::Result<()> {
        if file_id == self.file_id {
            fs::remove_file(&self.paths.part)?;
            self.paths.remove_side_files();
        }
        Ok(())
    }

    fn remove_directory_if_empty(&self, _path: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        if file_id == self.file_id {
            self.handles()?.part.set_len(length)?;
        }
        Ok(())
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(self.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_file_names_extend_the_part_name() {
        let f = PartFiles::new(PathBuf::from("/tmp/x/Game (USA).zip.part"));
        assert_eq!(f.head, Path::new("/tmp/x/Game (USA).zip.part.head"));
        assert_eq!(f.tail, Path::new("/tmp/x/Game (USA).zip.part.tail"));
    }
}
