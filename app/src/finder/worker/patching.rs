//! Applying a patch in a patch job: a cartridge game is patched whole, a disc
//! game once per disc, and the patched copy is installed beside its base.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, bail};
use tracing::{info, warn};

use crate::finder::install::{library, patch, patch_io, patches, rhdn};
use crate::finder::model::jobs::{Job, PatchJob};
use crate::finder::model::paths::Paths;
use crate::finder::model::roms;
use crate::finder::torrentzip::Archives;
use crate::finder::transport::{self, Progress};
use crate::systems::folders::RomFolder;

use super::outcome::{Installed, StepResult};

/// What a patch job's task needs from the worker.
pub(super) struct PatchCtx {
    pub(super) paths: Paths,
    pub(super) rhdn: Arc<rhdn::Store>,
    pub(super) archives: Arc<Archives>,
    /// The transports of the patch source, with the session when it is a
    /// torrent.
    pub(super) transport: transport::Context,
    pub(super) job: Job,
    /// Where the patched copy is built: `.kiln-<job id>/` beside the base
    /// game.
    pub(super) stage: PathBuf,
    /// Another queued patch needs the original game: keep it.
    pub(super) base_needed: bool,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) progress: Arc<[AtomicU64; 2]>,
}

/// Applies the patch of a patch job and installs the patched game.
pub(super) async fn apply_patch(ctx: PatchCtx) -> StepResult {
    let pj = ctx.job.patch.clone().context("not a patch job")?;
    let system = ctx.job.system_or_err()?;
    let patch = match patches::by_key(system, &pj.key) {
        Some(p) => p,
        // A patch matched by stem, queued before Kiln restarted: its
        // folder's patch files are listed again.
        None => {
            patches::load_stem_patches(&ctx.transport, &ctx.archives, system, &[], false).await;
            patches::by_key(system, &pj.key).context("unknown patch")?
        }
    };
    let archive = ctx
        .rhdn
        .archive(&ctx.transport, patch, &Progress::default())
        .await?;
    let remove_base = pj.remove_base && !ctx.base_needed;
    if pj.remove_base && ctx.base_needed {
        info!("keeping {} for another queued patch", patch.base);
    }
    let (path, verified) = tokio::task::spawn_blocking(move || {
        // Next to the original game, on its card.
        let roms = ctx.paths.game_dir(system, patch.base);
        let work = ctx.paths.tmp.join("patches");
        let stem = ctx.job.name.clone();
        let progress = |done: u64, total: u64| {
            ctx.progress[0].store(done, Ordering::Relaxed);
            ctx.progress[1].store(total, Ordering::Relaxed);
        };
        let ctl = patch_io::Control {
            stop: Some(&ctx.stop),
            progress: Some(&progress),
        };
        let apply = if system.discs() {
            apply_disc_patch
        } else {
            apply_cart_patch
        };
        apply(
            system,
            patch,
            &pj,
            &archive,
            &patches::Unpacker::new(&ctx.paths),
            &roms,
            &work,
            &ctx.stage,
            &ctx.paths.states,
            &stem,
            remove_base,
            &ctl,
        )
    })
    .await??;
    Ok(Installed {
        system: Some(system),
        path,
        verified: Some(verified),
    })
}

/// [`apply_patch`] for a cartridge game. PPF and xdelta are read from their
/// file; IPS, UPS and BPS from memory, with the header handling of
/// [`patch::apply_to_rom`].
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_cart_patch(
    system: &'static RomFolder,
    patch: &'static patches::Patch,
    pj: &PatchJob,
    archive: &Path,
    unpacker: &patches::Unpacker,
    roms: &Path,
    work: &Path,
    stage: &Path,
    states: &Path,
    stem: &str,
    remove_base: bool,
    ctl: &patch_io::Control,
) -> anyhow::Result<(PathBuf, patch_io::Verified)> {
    let base = roms::find_game_file(roms, patch.base)
        .with_context(|| format!("{} is not installed", patch.base))?;
    let ext = pj.file.rsplit_once('.').map_or("bin", |(_, e)| e);
    let file = work.join(patch.key()).join(format!("patch.{ext}"));
    patches::extract_patch_file(unpacker, patch.archive, archive, &pj.file, &file)?;
    let result = (|| match patch::Format::of_file(&file)? {
        Some(patch::Format::Ppf | patch::Format::Vcdiff) => {
            library::install_patched(system, roms, &base, stage, states, stem, |rom, out| {
                patch::apply_to_track(&file, rom, out, ctl)
            })
        }
        _ => {
            let bytes = fs::read(&file)?;
            library::install_patched(system, roms, &base, stage, states, stem, |rom, out| {
                patch::apply_to_rom(&bytes, rom, out, patch.crc32)
            })
        }
    })();
    let _ = fs::remove_dir_all(work.join(patch.key()));
    let _ = fs::remove_dir_all(stage);
    let installed = result?;
    if remove_base {
        match library::remove_game(system, roms, &base) {
            Ok(()) => info!("removed the original {}", base.display()),
            Err(e) => warn!("removing the original: {e:#}"),
        }
    }
    Ok(installed)
}

/// [`apply_patch`] for a disc game: each patch file of the job goes to its
/// disc's data track.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_disc_patch(
    system: &'static RomFolder,
    patch: &'static patches::Patch,
    pj: &PatchJob,
    archive: &Path,
    unpacker: &patches::Unpacker,
    roms: &Path,
    work: &Path,
    stage: &Path,
    states: &Path,
    stem: &str,
    remove_base: bool,
    ctl: &patch_io::Control,
) -> anyhow::Result<(PathBuf, patch_io::Verified)> {
    let (base_file, cues) = roms::find_disc_game(roms, patch.base)?;
    let dir = work.join(patch.key());
    let files = if pj.discs.is_empty() {
        vec![crate::finder::model::jobs::DiscFile {
            file: pj.file.clone(),
            disc: String::new(),
        }]
    } else {
        pj.discs.clone()
    };
    let result = (|| {
        let mut discs: Vec<library::DiscPatch> = cues
            .iter()
            .map(|cue| library::DiscPatch {
                cue: cue.clone(),
                ..library::DiscPatch::default()
            })
            .collect();
        for (i, df) in files.iter().enumerate() {
            let ext = df.file.rsplit_once('.').map_or("bin", |(_, e)| e);
            let path = dir.join(format!("{i}.{ext}"));
            patches::extract_patch_file(unpacker, patch.archive, archive, &df.file, &path)?;
            let named = disc_index(patch, &cues, &df.disc);
            let target = library::choose_disc(&path, &cues, named)
                .with_context(|| df.file.rsplit('/').next().unwrap_or(&df.file).to_owned())?;
            let disc = &mut discs[target.disc];
            if disc.patch.is_some() {
                bail!("two patch files are for disc {}", target.disc + 1);
            }
            disc.patch = Some(path);
            disc.merged = target.merged;
            if target.merged
                && let Some(cue) = patches::cue_beside(
                    unpacker,
                    patch.archive,
                    archive,
                    &patch.file_name(),
                    &df.file,
                )?
            {
                let cue_path = dir.join(format!("{i}.cue"));
                patches::extract_patch_file(unpacker, patch.archive, archive, &cue, &cue_path)?;
                disc.merged_cue = Some(cue_path);
            }
        }
        library::install_patched_disc(
            system,
            roms,
            &base_file,
            &discs,
            stage,
            states,
            stem,
            ctl,
            patch::apply_to_image,
        )
    })();
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(stage);
    let installed = result?;
    if remove_base {
        library::remove_disc_game(system, roms, &base_file);
        info!("removed the original {}", base_file.display());
    }
    Ok(installed)
}

/// Index among the installed discs `cues` of the disc named `disc` (a
/// [`patches::Disc::name`]): by the `.cue`'s name, else by its place in the
/// catalogue. `None` for an empty name or a disc not found.
pub(super) fn disc_index(patch: &patches::Patch, cues: &[PathBuf], disc: &str) -> Option<usize> {
    if disc.is_empty() {
        return None;
    }
    let stem = |c: &PathBuf| c.file_stem().map(|s| s.to_string_lossy().to_lowercase());
    cues.iter()
        .position(|c| stem(c).as_deref() == Some(&disc.to_lowercase()))
        .or_else(|| {
            patch
                .discs
                .iter()
                .position(|d| d.name == disc)
                .filter(|&i| i < cues.len())
        })
}
