//! The Saves of a game on this console: the files that a RetroArch core
//! writes for it, `<stem>.srm` and, for a game with a clock, `<stem>.rtc`.
//!
//! [`of`] finds the folder where the core that starts the game reads and
//! writes them, from RetroArch's configuration (see [`crate::library::retroarch`]).
//! The files may not exist yet. [`GameSaves::read`] gives a Save's
//! uncompressed bytes, which are what Kiln hashes and keeps on the Sync
//! storage, so a Save compressed on one console and plain on another is
//! the same Save. [`GameSaves::write`] writes a Save uncompressed:
//! RetroArch reads both forms, and compresses it again at its next write
//! when its setting is on.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::library::games::Rom;
use crate::library::retroarch::{GameFiles, rzip};
use crate::paths::Paths;

/// The kinds of a game's Saves.
#[cfg_attr(not(test), expect(dead_code, reason = "nothing synchronises yet"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The battery RAM.
    Srm,
    /// The clock of the cartridge, which gambatte writes for MBC3 games.
    Rtc,
}

impl Kind {
    fn extension(self) -> &'static str {
        match self {
            Kind::Srm => "srm",
            Kind::Rtc => "rtc",
        }
    }
}

/// Where the Saves of one game are on this console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameSaves {
    files: GameFiles,
}

#[cfg_attr(
    any(not(test), feature = "rg35xxsp"),
    expect(dead_code, reason = "nothing synchronises yet")
)]
impl GameSaves {
    pub fn new(files: GameFiles) -> Self {
        Self { files }
    }

    /// The `library_name` of the core that writes the Saves. Two cores
    /// read each other's Saves only for some pairs.
    pub fn core(&self) -> &str {
        &self.files.library_name
    }

    /// The file of one kind of Save, whether it exists or not.
    pub fn path(&self, kind: Kind) -> PathBuf {
        self.files
            .saves
            .join(format!("{}.{}", self.files.stem, kind.extension()))
    }

    /// The uncompressed bytes of one kind of Save, `None` when it does not
    /// exist.
    pub fn read(&self, kind: Kind) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.path(kind)) {
            Ok(data) => rzip::decode(data).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes one kind of Save, uncompressed, in place of the one there.
    /// The data goes to a temporary file in the same folder, which is
    /// flushed to the card and renamed over the Save, so a cut write
    /// leaves the old Save. The core's folder is made when it is missing,
    /// because RetroArch makes it only when the game starts.
    pub fn write(&self, kind: Kind, data: &[u8]) -> io::Result<()> {
        let path = self.path(kind);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = temporary(&path);
        let written = fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(data)?;
            f.sync_all()
        });
        if let Err(e) = written.and_then(|()| fs::rename(&tmp, &path)) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        // The rename is a change to the folder, so the folder is flushed too;
        // otherwise a power cut can bring back the old Save.
        if let Some(dir) = path.parent() {
            fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    }
}

/// The temporary file of a write to `path`: `.kiln-<name>` beside it.
fn temporary(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".kiln-{name}"))
}

/// The Saves of `rom` on this console. `None` when a RetroArch core does
/// not start it, or Kiln does not know where this console keeps them.
#[cfg_attr(
    any(not(test), feature = "rg35xxsp"),
    expect(dead_code, reason = "nothing synchronises yet")
)]
pub fn of(paths: &Paths, rom: &Rom) -> Option<GameSaves> {
    crate::os::game_files(paths, rom).map(GameSaves::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saves(dir: &Path) -> GameSaves {
        GameSaves::new(GameFiles {
            library_name: "Gambatte".into(),
            saves: dir.join("Gambatte"),
            states: dir.join("states"),
            stem: "Pokemon - Gold Version (USA, Europe)".into(),
        })
    }

    /// Files of a Miyoo Mini Plus with the stock firmware.
    fn stock_card() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/saves/miyoo-stock")
    }

    #[test]
    fn finds_and_reads_a_real_save() {
        let ra = stock_card().join("RetroArch");
        let install = crate::library::retroarch::Install {
            config: ra.join(".retroarch/retroarch.cfg"),
            home: ra.clone(),
            cores: ra.join(".retroarch/cores"),
            app: ra.clone(),
        };
        let core = "Gambatte";
        let rom = Path::new("/mnt/SDCARD/Roms/GB/Star Ocean - Blue Sphere.gbc");
        let saves = GameSaves::new(install.game_files(core, rom));
        // The stock firmware keeps every core's Saves in one folder.
        assert_eq!(
            saves.path(Kind::Srm),
            ra.join(".retroarch/saves/Star Ocean - Blue Sphere.srm")
        );
        let data = saves.read(Kind::Srm).expect("read").expect("a Save");
        assert_eq!(data.len(), 32 * 1024);
        assert_eq!(crc32fast::hash(&data), 0x1935_67cb);
        assert_eq!(saves.read(Kind::Rtc).expect("read"), None);
    }

    #[test]
    fn writes_and_reads_a_save() {
        let dir = std::env::temp_dir().join(format!("kiln-test-saves-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let s = saves(&dir);
        assert_eq!(
            s.path(Kind::Rtc),
            dir.join("Gambatte/Pokemon - Gold Version (USA, Europe).rtc")
        );
        assert_eq!(s.read(Kind::Srm).expect("read"), None);
        s.write(Kind::Srm, b"first").expect("write");
        s.write(Kind::Srm, b"second").expect("write");
        assert_eq!(
            s.read(Kind::Srm).expect("read").as_deref(),
            Some(&b"second"[..])
        );
        let names: Vec<_> = fs::read_dir(dir.join("Gambatte"))
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names, ["Pokemon - Gold Version (USA, Europe).srm"]);
        fs::remove_dir_all(&dir).expect("clean up");
    }
}
