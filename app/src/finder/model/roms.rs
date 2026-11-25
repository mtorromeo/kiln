//! Finding a game's files in a ROM folder, by name without case: the file of
//! a game, and the discs of a disc game. The layers below the install step
//! use these too, so they live apart from [`crate::finder::install::library`].

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

/// File name without its last extension.
pub(crate) fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// The file of game `stem` in `roms_dir` (case-insensitive), if any.
pub fn find_game_file(roms_dir: &Path, stem_wanted: &str) -> Option<PathBuf> {
    fs::read_dir(roms_dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .find(|e| stem(&e.file_name().to_string_lossy()).eq_ignore_ascii_case(stem_wanted))
        .map(|e| e.path())
}

/// The disc game `base` in `roms_dir`: its `<base>.m3u` or `<base>.cue`,
/// and the `.cue` of each disc, in order. Patching needs the tracks, so a
/// CHD, PBP or ISO copy of the game is an error.
pub fn find_disc_game(roms_dir: &Path, base: &str) -> anyhow::Result<(PathBuf, Vec<PathBuf>)> {
    let with_ext = |ext: &str| {
        fs::read_dir(roms_dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.is_file()
                    && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
                    && p.file_stem()
                        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(base))
            })
    };
    let needs_bin = || anyhow::anyhow!("{base} is not a .bin/.cue copy: patches need one");
    if let Some(m3u) = with_ext("m3u") {
        let dir = m3u.parent().unwrap_or(roms_dir);
        let text =
            fs::read_to_string(&m3u).with_context(|| format!("reading {}", m3u.display()))?;
        let mut cues = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let disc = dir.join(line);
            if !disc
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
            {
                return Err(needs_bin());
            }
            cues.push(disc);
        }
        if cues.is_empty() {
            bail!("{} lists no disc", m3u.display());
        }
        return Ok((m3u, cues));
    }
    if let Some(cue) = with_ext("cue") {
        return Ok((cue.clone(), vec![cue]));
    }
    if find_game_file(roms_dir, base).is_some() {
        return Err(needs_bin());
    }
    bail!("{base} is not installed")
}
