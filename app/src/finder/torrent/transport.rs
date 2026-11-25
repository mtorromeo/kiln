//! BitTorrent as a [`Transport`]: `torrent://` (the `https://` URL of a
//! `.torrent` file) and `magnet:` links.
//!
//! This wraps the librqbit code the worker already has: the cached
//! `.torrent` ([`torrent::fetch_torrent_at`]), the piece cache of
//! [`rangefetch`] for byte ranges, and the single-file storage of
//! [`storage`] for downloads. Each download adds the torrent to the
//! session and removes it when the download stops, because a torrent added
//! again would keep its old file selection. Resume is librqbit's check of
//! the pieces already in the part file. The worker's own download path
//! still drives librqbit directly; this is the same code behind the trait
//! that the other transports implement.
//!
//! [`torrent::fetch_torrent_at`]: crate::finder::torrent::fetch_torrent_at
//! [`rangefetch`]: crate::finder::torrent::rangefetch
//! [`storage`]: crate::finder::torrent::storage

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use librqbit::api::TorrentIdOrHash;
use librqbit::storage::StorageFactoryExt;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, Session};

use crate::finder::model::paths::Paths;
use crate::finder::model::sources::{Scheme, fnv1a};
use crate::finder::torrent;
use crate::finder::torrent::fetch_torrent_at;
use crate::finder::torrent::rangefetch::{self, PieceCache};
use crate::finder::torrent::storage::{PartFiles, SingleFileStorageFactory};
use crate::finder::transport::Progress;
use crate::finder::transport::{
    BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport,
};

/// How often a download's progress is read.
const TICK: Duration = Duration::from_secs(1);

/// A torrent, the root of its files.
pub struct TorrentTransport {
    /// The `https://` URL of the `.torrent`, or the magnet link.
    locator: String,
    paths: Paths,
    http: reqwest::Client,
    session: Option<Arc<Session>>,
}

/// Opens the torrent of `url`. Listing a torrent already cached works
/// without a session; a magnet link that is not cached, a range and a
/// download need the worker's session.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    let locator = match Scheme::of(url)? {
        Scheme::Torrent => format!(
            "https:{}",
            url.strip_prefix("torrent:")
                .context("not a torrent:// URL")?
        ),
        Scheme::Magnet => url.to_owned(),
        _ => bail!("{url:?} is not a torrent"),
    };
    Ok(Box::new(TorrentTransport {
        locator,
        paths: ctx.paths.clone(),
        http: ctx.http.clone(),
        session: ctx.session.clone(),
    }))
}

impl TorrentTransport {
    async fn torrent(&self) -> Result<Vec<u8>> {
        fetch_torrent_at(
            &self.paths,
            &self.http,
            self.session.as_ref(),
            &self.locator,
            false,
        )
        .await
    }

    fn session(&self) -> Result<&Arc<Session>> {
        self.session
            .as_ref()
            .context("no BitTorrent session for this torrent")
    }

    /// The pieces of this torrent, shared with `finder::torrentzip`.
    fn piece_cache(&self) -> PieceCache {
        PieceCache::new(
            self.paths
                .tmp
                .join("pieces")
                .join(format!("{:016x}", fnv1a(self.locator.as_bytes()))),
        )
    }

    fn file_index(torrent: &[u8], file: &RemoteFile) -> Result<usize> {
        let idx = torrent::torrent_file_index(torrent, &file.path)?
            .with_context(|| format!("{} is not in the torrent", file.path))?;
        Ok(idx as usize)
    }

    async fn run_download(
        &self,
        file: &RemoteFile,
        dest: &Path,
        resume: Resume,
        ctl: Control<'_>,
    ) -> Result<Downloaded> {
        let session = self.session()?;
        let torrent = self.torrent().await?;
        let idx = Self::file_index(&torrent, file)?;
        let dir = dest.parent().context("the destination has no folder")?;
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("creating {}", dir.display()))?;
        let opts = AddTorrentOptions {
            only_files: Some(vec![idx]),
            overwrite: true,
            output_folder: Some(dir.to_string_lossy().into_owned()),
            storage_factory: Some(
                SingleFileStorageFactory::new(idx, PartFiles::new(dest.to_path_buf())).boxed(),
            ),
            ..Default::default()
        };
        let handle = match session
            .add_torrent(AddTorrent::from_bytes(torrent), Some(opts))
            .await?
        {
            AddTorrentResponse::Added(_, handle) => handle,
            AddTorrentResponse::AlreadyManaged(id, _) => {
                session.delete(TorrentIdOrHash::Id(id), false).await?;
                bail!("the torrent was still active, retrying")
            }
            AddTorrentResponse::ListOnly(_) => bail!("torrent added in list-only mode"),
        };
        let result = loop {
            if let Err(e) = ctl.check() {
                break Err(e);
            }
            let stats = handle.stats();
            if let Some(err) = stats.error {
                break Err(anyhow::anyhow!(err));
            }
            ctl.progress
                .done
                .store(stats.progress_bytes, Ordering::Relaxed);
            ctl.progress
                .total
                .store(stats.total_bytes, Ordering::Relaxed);
            if stats.finished {
                break Ok(stats.total_bytes);
            }
            tokio::time::sleep(TICK).await;
        };
        if let Err(e) = session
            .delete(TorrentIdOrHash::Id(handle.id()), false)
            .await
        {
            tracing::warn!("removing the torrent of {}: {e:#}", file.path);
        }
        Ok(Downloaded {
            bytes: result?,
            restarted: resume.from == 0,
            version: None,
        })
    }
}

impl Transport for TorrentTransport {
    fn support<'a>(&'a self, _file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(async {
            Ok(Support {
                ranges: true,
                resume: true,
            })
        })
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteFile>>> {
        Box::pin(async move {
            let torrent = self.torrent().await?;
            let files = torrent::torrent_files_where(&torrent, usize::MAX, |p| p.starts_with(dir))?;
            Ok(crate::finder::transport::entries_in(
                dir,
                files.iter().map(|f| (f.path.as_str(), f.len)),
            ))
        })
    }

    fn read_range<'a>(
        &'a self,
        file: &'a RemoteFile,
        offset: u64,
        len: u64,
        progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let session = self.session()?;
            let torrent = self.torrent().await?;
            let idx = Self::file_index(&torrent, file)?;
            rangefetch::fetch(
                session,
                &torrent,
                idx,
                offset,
                len,
                &self.piece_cache(),
                progress,
            )
            .await
        })
    }

    fn download<'a>(
        &'a self,
        file: &'a RemoteFile,
        dest: &'a Path,
        resume: Resume,
        ctl: Control<'a>,
    ) -> BoxFuture<'a, Result<Downloaded>> {
        Box::pin(self.run_download(file, dest, resume, ctl))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::index::tests::megaduck_torrent;
    use crate::finder::model::credentials::Credentials;

    #[test]
    fn lists_a_cached_torrent() {
        let dir = std::env::temp_dir().join(format!("kiln-torrent-list-{}", std::process::id()));
        let paths = Paths::new(&dir);
        std::fs::create_dir_all(&paths.cache).unwrap();
        let url = "torrent://fixture.invalid/duck.torrent";
        let cache = paths
            .cache
            .join(crate::finder::model::sources::torrent_cache_name(
                "https://fixture.invalid/duck.torrent",
            ));
        std::fs::write(&cache, megaduck_torrent()).unwrap();
        let ctx = Context {
            paths,
            http: reqwest::Client::new(),
            session: None,
            credentials: Arc::new(Credentials::default()),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let t = open(url, &ctx).expect("opens");
            let root = t.list("").await.expect("lists");
            assert_eq!(root.len(), 1);
            assert!(root[0].dir && root[0].path == "Fixture set 1");
            let files = t.list("Fixture set 1/").await.expect("lists");
            assert_eq!(files.len(), 27);
            assert_eq!(files[0].path, "Fixture set 1/Game 00 (World).zip");
            assert_eq!(files[0].size, Some(1000));
            let support = t.support(&files[0]).await.unwrap();
            assert!(support.ranges && support.resume);
            // Ranges need the worker's session.
            let progress = Progress::default();
            assert!(t.read_range(&files[0], 0, 1, &progress).await.is_err());
        });
        std::fs::remove_dir_all(&dir).ok();
    }
}
