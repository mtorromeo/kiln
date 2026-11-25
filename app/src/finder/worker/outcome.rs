//! What a finished download or patch step reports to the worker.

use std::path::PathBuf;

use crate::finder::install::patch_io;
use crate::systems::folders::RomFolder;

/// What an install or patch step made.
pub(super) struct Installed {
    pub(super) system: Option<&'static RomFolder>,
    pub(super) path: PathBuf,
    pub(super) verified: Option<patch_io::Verified>,
}

pub(super) type StepResult = anyhow::Result<Installed>;
