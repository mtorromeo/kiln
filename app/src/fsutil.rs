//! File helpers shared by the download side and the settings.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;

/// Writes `data` to `path` through a `.tmp` file renamed over it, so a
/// reader sees the old file or the new one, never half of each.
pub fn write_atomic(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))
}
