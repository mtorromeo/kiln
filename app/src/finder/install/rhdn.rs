//! The romhacking.net dump, published as a torrent: one torrent holding the site's SQL
//! export and `rhdn_20240801.zip`, a 12.5 GB zip64 with every patch at
//! `<hacks|translations>/<platform>/patches/<file>`.
//!
//! The dump is a zip like any other (see [`torrentzip`]), named by a ROM
//! folder's `[[patches]]` table, inside a torrent or on any transport that
//! reads byte ranges: this module only says which of its entries are
//! patches, and finds a patch's entry by its CRC-32. A patch of a
//! `[[patches]]` table without a catalogue is a file of its own, downloaded
//! through the table's transport.
//!
//! [`torrentzip`]: crate::finder::torrentzip

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::Context;

use crate::finder::install::patches::{self, Patch};
use crate::finder::model::paths::Paths;
use crate::finder::model::sources::Source;
use crate::finder::opener;
use crate::finder::torrentzip::{Archives, CdEntry};
use crate::finder::transport;
use crate::finder::transport::Progress;

/// The dump's source for `patch`: the `[[patches]]` table of its folder,
/// whose `archive` is the dump's zip.
pub fn source(patch: &Patch) -> anyhow::Result<Source> {
    Ok(patches::source_of(patch)?.source)
}

/// The dump's source in the real sources (`KILN_SOURCES_DIR`), for the
/// network tests: the first `[[patches]]` table of the GBA folder.
#[cfg(test)]
pub fn test_source() -> Source {
    let gba = crate::systems::folders::RomFolder::by_id("GBA").expect("GBA is mapped");
    crate::finder::model::sources::test_folder(gba)
        .and_then(|f| f.patches.into_iter().next())
        .expect("KILN_SOURCES_DIR has the GBA folder with its patches")
        .source
}

/// Downloads the patch file `file`, a path relative to the `path` of the
/// `[[patches]]` table `source`, through the table's transport to `dest`.
async fn fetch_file(
    ctx: &transport::Context,
    source: &Source,
    file: &str,
    dest: &std::path::Path,
    progress: &Progress,
) -> anyhow::Result<()> {
    let url = transport::join_url(&source.url, &format!("{}{file}", source.path))?;
    let t = opener::open(&url, ctx)?;
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let stop = AtomicBool::new(false);
    let ctl = transport::Control {
        progress,
        stop: &stop,
    };
    t.download(
        &transport::RemoteFile::at(""),
        &part,
        transport::Resume::default(),
        ctl,
    )
    .await
    .with_context(|| format!("downloading the patch {file}"))?;
    tokio::fs::rename(&part, dest)
        .await
        .with_context(|| format!("renaming to {}", dest.display()))
}

/// Patch archives: the entries the catalogue can point to.
pub fn is_patch_entry(name: &str) -> bool {
    (name.starts_with("hacks/") || name.starts_with("translations/")) && name.contains("/patches/")
}

/// Downloads patch archives out of the dump.
pub struct Store {
    paths: Paths,
    archives: Arc<Archives>,
}

impl Store {
    pub fn new(paths: Paths, archives: Arc<Archives>) -> Self {
        Self { paths, archives }
    }

    /// A patch's entry in the dump's zip, found by its CRC-32.
    pub async fn entry(
        &self,
        ctx: &transport::Context,
        patch: &Patch,
        progress: &Progress,
    ) -> anyhow::Result<CdEntry> {
        let entries = self
            .archives
            .directory(ctx.session.as_ref(), &source(patch)?, progress, false)
            .await?;
        entries
            .iter()
            .find(|e| is_patch_entry(&e.name) && e.crc32 == Some(patch.entry_crc))
            .cloned()
            .with_context(|| format!("{} is not in the dump", patch.key()))
    }

    /// Where a patch's archive is kept once downloaded.
    pub fn archive_path(&self, patch: &Patch) -> PathBuf {
        let ext = patch.ext;
        self.paths
            .tmp
            .join("patches")
            .join(format!("{}.{ext}", patch.key()))
    }

    /// The patch's archive, downloaded unless already on disk. The archive
    /// is extracted from the cached pieces straight to its file: a disc
    /// translation can take tens of MB.
    pub async fn archive(
        &self,
        ctx: &transport::Context,
        patch: &Patch,
        progress: &Progress,
    ) -> anyhow::Result<PathBuf> {
        let path = self.archive_path(patch);
        if path.is_file() {
            return Ok(path);
        }
        if let Some(file) = patch.file {
            fetch_file(ctx, &source(patch)?, file, &path, progress).await?;
            return Ok(path);
        }
        let e = self.entry(ctx, patch, progress).await?;
        self.archives
            .fetch_entry(
                ctx.session.as_ref(),
                &source(patch)?,
                &e,
                &path,
                progress,
                &AtomicBool::new(false),
            )
            .await?;
        Ok(path)
    }
}
