//! The core that a ROM folder's sources name, for every game of the folder.
//!
//! Onion starts every game of a folder with the core of its emulator's
//! `launch.sh`, unless the game has its own `.game_config/<game>.cfg`.
//! Kiln writes that file only for the games it installs, so the other
//! games of a folder whose `.kiln.toml` names a `core` start with the
//! emulator's core, which may not run the set: `Emu/ARCADE` runs MAME
//! 2003-Plus, which has no driver for Demon Front of an FBNeo set.
//!
//! Kiln starts those games through a script of its own that runs the
//! folder's core, `App/Kiln/cores/<core>.sh`. The command keeps the
//! emulator's `launch.sh` and gives the game as `<script>:<rom>`, the form
//! of Onion's Search: runtime.sh splits it and runs the script, so it
//! still counts play time, reads a `.game_config/<game>.cfg` and saves
//! the command in the recent list, from which the GameSwitcher starts the
//! game again with the same script.

use std::fs;
use std::path::{Path, PathBuf};

use crate::finder::model::sources;
use crate::library::emulators;
use crate::library::games::Rom;
use crate::paths::Paths;

/// The script that starts `rom` with the core its folder's sources name,
/// written under `App/Kiln/cores/` when it is missing or old. `None` when
/// the emulator's own core is right for the game.
pub fn script(paths: &Paths, rom: &Rom) -> Option<PathBuf> {
    // runtime.sh splits the game at the first colon.
    if rom.rompath.to_string_lossy().contains(':') {
        return None;
    }
    let launch = fs::read_to_string(&rom.launch).ok()?;
    let own = emulators::core_of_script(&launch)?;
    let core = folder_core(&rom.rompath)?;
    if core.strip_suffix("_libretro") == Some(own) {
        return None;
    }
    let retroarch = paths.sdcard.join("RetroArch");
    if !retroarch
        .join(format!(".retroarch/cores/{core}.so"))
        .exists()
    {
        tracing::warn!("core {core} is not installed");
        return None;
    }
    let file = paths.app_dir.join("cores").join(format!("{core}.sh"));
    let text = script_text(&retroarch, &core);
    // runtime.sh adds `--appendconfig` to the script to reset a game or
    // load its state, and leaves it there. Writing the script again at
    // every start takes it out.
    if fs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
        let written = fs::create_dir_all(paths.app_dir.join("cores"))
            .and_then(|()| crate::library::games::write_replace(&file, text.as_bytes()));
        if let Err(e) = written {
            tracing::warn!("{}: {e}", file.display());
            return None;
        }
    }
    Some(file)
}

/// The text of the script that runs `core` from `retroarch`, as the
/// emulators' `launch.sh` do. runtime.sh looks for `.retroarch/cores` in
/// it before it reads a `.game_config/<game>.cfg`.
fn script_text(retroarch: &Path, core: &str) -> String {
    let dir = retroarch.display();
    format!(
        "#!/bin/sh\n\
         # Written by Kiln: starts a game with the {core} core.\n\
         cd {dir}/\n\
         HOME={dir}/ ./retroarch -v -L .retroarch/cores/{core}.so \"$1\"\n"
    )
}

/// The core that the sources name for the game at `rompath`: those of its
/// folder, then of each folder above it up to `Roms/<X>`. A folder whose
/// `.kiln.toml` picks an emulator keeps that emulator's core.
fn folder_core(rompath: &Path) -> Option<String> {
    let (name, rest) = crate::library::games::rom_folder_of(rompath)?;
    let mut dir = Path::new("Roms").join(name);
    if let Some(sub) = rest.parent().filter(|p| !p.as_os_str().is_empty()) {
        dir.push(sub);
    }
    loop {
        let folder = sources::folder(&dir.to_string_lossy());
        if folder.emulator.is_some() {
            return None;
        }
        if let Some(core) = folder.sources.iter().find_map(|s| s.core.clone()) {
            return Some(core);
        }
        if dir.components().count() <= 2 || !dir.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use sources::Folder;

    #[test]
    fn subfolder_takes_the_core_of_the_folder_above() {
        sources::set_test_folder(
            "Roms/CORETEST",
            Folder::from_toml(
                "format = 1\n[[source]]\nurl = \"https://example.com/\"\ncore = \"fbneo_libretro\"\n",
            ),
        );
        sources::set_test_folder("Roms/CORETEST/IGS", Folder::default());
        let rom = Path::new("/mnt/SDCARD/Emu/ARCADE/../../Roms/CORETEST/IGS/dmnfrnt.zip");
        assert_eq!(folder_core(rom).as_deref(), Some("fbneo_libretro"));

        sources::set_test_folder(
            "Roms/CORETEST/OWN",
            Folder::from_toml("format = 1\nemulator = \"Emu/ARCADE\"\n"),
        );
        let rom = Path::new("/mnt/SDCARD/Emu/ARCADE/../../Roms/CORETEST/OWN/x.zip");
        assert_eq!(folder_core(rom), None);
    }

    #[test]
    fn script_runs_the_core_from_retroarch() {
        let text = script_text(Path::new("/mnt/SDCARD/RetroArch"), "fbneo_libretro");
        assert!(text.contains(
            "HOME=/mnt/SDCARD/RetroArch/ ./retroarch -v -L .retroarch/cores/fbneo_libretro.so \"$1\""
        ));
    }
}
