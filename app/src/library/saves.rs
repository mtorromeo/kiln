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
//!
//! A core may keep the battery RAM in a file of its own. Its
//! [`SaveAdapter`](crate::library::retroarch::SaveAdapter) names that
//! file and turns the Save into its bytes.

use std::fs;
use std::io;
use std::path::PathBuf;

use crate::fsutil;
use crate::library::retroarch::{GameFiles, rzip};

/// The kinds of a game's Saves.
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

impl GameSaves {
    pub fn new(files: GameFiles) -> Self {
        Self { files }
    }

    /// The `library_name` of the core that writes the Saves.
    #[cfg(all(test, feature = "miyoo"))]
    pub fn core(&self) -> &str {
        &self.files.core.library_name
    }

    /// The name of one kind of Save's file on the Sync storage: the
    /// game's stem and the kind's extension.
    pub fn file_name(&self, kind: Kind) -> String {
        format!("{}.{}", self.files.stem, kind.extension())
    }

    /// The file of one kind of Save on this console, whether it exists or
    /// not.
    pub fn path(&self, kind: Kind) -> PathBuf {
        let name = match kind {
            Kind::Srm => self.files.save.file_name(&self.files.stem),
            Kind::Rtc => self.file_name(kind),
        };
        self.files.saves.join(name)
    }

    /// The uncompressed bytes of one kind of Save, `None` when it does not
    /// exist.
    pub fn read(&self, kind: Kind) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.path(kind)) {
            Ok(data) => {
                let data = rzip::decode(data)?;
                Ok(Some(match kind {
                    Kind::Srm => {
                        let here = fs::metadata(self.path(kind)).ok().map(|m| m.len());
                        self.files.save.to_storage(&data, here).to_vec()
                    }
                    Kind::Rtc => data,
                }))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes one kind of Save, uncompressed, in place of the one there,
    /// as [`fsutil::replace`] does. The battery RAM's file gets the bytes
    /// that the core's
    /// [`SaveAdapter`](crate::library::retroarch::SaveAdapter) gives.
    pub fn write(&self, kind: Kind, data: &[u8]) -> io::Result<()> {
        let path = self.path(kind);
        let data = match kind {
            Kind::Srm => {
                let here = fs::metadata(&path).ok().map(|m| m.len());
                self.files.save.to_card(data, here).into_owned()
            }
            Kind::Rtc => data.to_vec(),
        };
        fsutil::replace(&path, &data)
    }
}

/// The Saves of `rom` on this console. `None` when a RetroArch core does
/// not start it, or Kiln does not know where this console keeps them.
#[cfg(all(test, feature = "miyoo"))]
pub fn of(paths: &crate::paths::Paths, rom: &crate::library::games::Rom) -> Option<GameSaves> {
    crate::os::game_files(paths, rom)
        .expect("the game's files")
        .map(GameSaves::new)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn saves(dir: &Path) -> GameSaves {
        GameSaves::new(GameFiles {
            core: crate::library::retroarch::Core::named("Gambatte"),
            saves: dir.join("Gambatte"),
            states: Some(dir.join("states")),
            stem: "Pokemon - Gold Version (USA, Europe)".into(),
            save: crate::library::retroarch::SaveAdapter::Srm,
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
            app: ra.clone(),
            cores: ra.join(".retroarch/cores"),
            content_dir: crate::library::retroarch::ContentDir::Beside,
        };
        let core = crate::library::retroarch::Core::named("Gambatte");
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

    #[test]
    fn gpsp_writes_its_own_file_cut_to_the_cartridge_size() {
        let dir = std::env::temp_dir().join(format!("kiln-test-saves-gpsp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("saves")).expect("mkdir");
        // The 32 KiB file on the card tells the chip's size.
        fs::write(dir.join("saves/Game.sav"), vec![0x55; 0x8000]).expect("sav");
        let s = GameSaves::new(GameFiles {
            core: crate::library::retroarch::Core::named("gpSP"),
            saves: dir.join("saves"),
            states: Some(dir.join("states")),
            stem: "Game".into(),
            save: crate::library::retroarch::SaveAdapter::GpspSav {
                content: dir.join("Game.gba"),
            },
        });
        assert_eq!(s.path(Kind::Srm), dir.join("saves/Game.sav"));
        // A Save of gpSP's whole 128 KiB buffer, 0x73a0 bytes of it used.
        let mut data = vec![0xFF; 0x20000];
        data[..0x73a0].fill(7);
        s.write(Kind::Srm, &data).expect("write");
        assert_eq!(
            fs::read(dir.join("saves/Game.sav")).expect("read"),
            data[..0x8000].to_vec()
        );
        assert_eq!(
            s.read(Kind::Srm).expect("read").as_deref(),
            Some(&data[..0x8000])
        );
        fs::remove_dir_all(&dir).expect("clean up");
    }
}
