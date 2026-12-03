//! RetroArch's files, as RetroArch reads them: its configuration, the
//! `.info` files of its cores, and where a game's Saves and Savestates go.
//!
//! Kiln cannot ask RetroArch where a game's files are. It reads the keys
//! that place them from the configuration RetroArch will use, with the
//! overrides of the core, of the content folder and of the game on top,
//! and follows the rules of `runloop_path_set_redirect` in RetroArch
//! 1.22's `runloop.c`. The user can change these keys in RetroArch's menu,
//! so no path is fixed here.
//!
//! [`rzip`] reads RetroArch's compressed files. [`adapter`] knows the
//! cores that keep the battery RAM in a file of their own.

pub mod adapter;
mod gpsp;
pub mod rzip;

pub use adapter::SaveAdapter;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The keys of RetroArch's configuration files: `key = "value"` lines,
/// with `#` comments. A key read later replaces the one read before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    keys: HashMap<String, String>,
}

/// How deep `#include` lines are followed. RetroArch sets no limit; the
/// limit only stops a file that includes itself.
const MAX_INCLUDE_DEPTH: u8 = 8;

impl Config {
    /// The keys of `text`, with the includes resolved from the working
    /// folder.
    #[cfg(test)]
    pub fn parse(text: &str) -> Self {
        let mut config = Self::default();
        config.add(text, Path::new(""), 0);
        config
    }

    /// Adds the keys of `text`, which replace those already read. A
    /// relative `#include` is resolved from `dir`, the folder of its file.
    fn add(&mut self, text: &str, dir: &Path, depth: u8) {
        for raw in text.lines() {
            // RetroArch takes an include only at the start of the line.
            if let Some(rest) = raw.strip_prefix("#include") {
                if rest.starts_with(char::is_whitespace) && depth < MAX_INCLUDE_DEPTH {
                    let included = include_path(rest);
                    self.add_file(&dir.join(included), depth + 1);
                }
                continue;
            }
            let line = raw.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            // A plain value ends at a space or a `#`, as in RetroArch.
            let value = match value.strip_prefix('"') {
                Some(rest) => rest.split('"').next().unwrap_or(""),
                None => value
                    .split(|c: char| c.is_whitespace() || c == '#')
                    .next()
                    .unwrap_or(""),
            };
            if !key.is_empty() {
                self.keys.insert(key.to_owned(), value.to_owned());
            }
        }
    }

    /// The keys of the file `path`, or none when it cannot be read. The
    /// last files read are kept for their size and time: a Bulk sync
    /// reads the same 100 KB `retroarch.cfg` for each of thousands of
    /// games.
    pub fn read(path: &Path) -> Self {
        type Key = (PathBuf, u64, Option<std::time::SystemTime>);
        const KEPT: usize = 8;
        static READ: std::sync::Mutex<Vec<(Key, Config)>> = std::sync::Mutex::new(Vec::new());
        let Ok(meta) = fs::metadata(path) else {
            return Self::default();
        };
        let key: Key = (path.to_path_buf(), meta.len(), meta.modified().ok());
        let mut read = READ
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, config)) = read.iter().find(|(k, _)| *k == key) {
            return config.clone();
        }
        let mut config = Self::default();
        config.add_file(path, 0);
        if read.len() == KEPT {
            read.remove(0);
        }
        read.push((key, config.clone()));
        config
    }

    /// Adds the keys of the file `path`, when it can be read.
    fn add_file(&mut self, path: &Path, depth: u8) {
        if let Ok(data) = fs::read(path) {
            let dir = path.parent().unwrap_or(Path::new(""));
            self.add(&String::from_utf8_lossy(&data), dir, depth);
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.keys.get(key).map(String::as_str)
    }

    /// The boolean `key`, `default` when it is missing. RetroArch takes
    /// "true" and "1" as true.
    fn flag(&self, key: &str, default: bool) -> bool {
        self.get(key).map_or(default, |v| v == "true" || v == "1")
    }
}

/// The file named by what follows `#include`: quoted, or the first word.
fn include_path(rest: &str) -> &str {
    let rest = rest.trim_start();
    match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next().unwrap_or(""),
        None => rest.split_whitespace().next().unwrap_or(""),
    }
}

/// The files RetroArch uses on a console.
#[derive(Debug, Clone)]
pub struct Install {
    /// The main configuration file, the one RetroArch loads first.
    pub config: PathBuf,
    /// The `HOME` that RetroArch runs with, which `~` stands for.
    pub home: PathBuf,
    /// The folder of the RetroArch binary, which a leading `:` stands for.
    pub app: PathBuf,
    /// The folder the console's launch command loads the cores from, with
    /// `-L`. RetroArch's own `libretro_directory` plays no part then.
    pub cores: PathBuf,
    /// Where this build puts the files that go in the content's folder.
    pub content_dir: ContentDir,
}

/// Where a build of RetroArch puts the Saves and Savestates that its
/// configuration places in the content's folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentDir {
    /// The content's own folder, as RetroArch's source does.
    Beside,
    /// The same path under a folder of the card, which the RG35XXSP's
    /// RetroArch uses in place of the content's folder: the Saves of
    /// `/mnt/mmc/Roms/GBA/Game.gba` go to `/mnt/mmc/saves_RA/Roms/GBA`,
    /// its Savestates to `/mnt/mmc/states_RA/Roms/GBA`. The firmware's
    /// `allen_set_saves_and_states` looks for `/mnt/sdcard`, then for
    /// `/mnt/mmc`, anywhere in the content's path, and takes the folder
    /// itself for content on neither card.
    #[cfg_attr(not(feature = "rg35xxsp"), allow(dead_code))]
    CardMirror,
}

impl ContentDir {
    /// The folder of one kind of file for `content`.
    fn of(self, kind: Placed, content: &Path) -> PathBuf {
        let parent = || content.parent().map(Path::to_path_buf).unwrap_or_default();
        if self == ContentDir::Beside {
            return parent();
        }
        let folder = match kind {
            Placed::Saves => "saves_RA",
            Placed::States => "states_RA",
        };
        let path = content.to_string_lossy();
        let found = ["/mnt/sdcard", "/mnt/mmc"]
            .into_iter()
            .find_map(|card| path.find(card).map(|i| (card, i + card.len() + 1)));
        let Some((card, rest)) = found else {
            return PathBuf::from(format!("/mnt/mmc/{folder}"));
        };
        let mut dir = format!("{card}/{folder}/{}", path.get(rest..).unwrap_or(""));
        // The file's name goes, as the firmware cuts at the last slash.
        if let Some(slash) = dir.rfind('/') {
            dir.truncate(slash);
        }
        PathBuf::from(dir)
    }
}

/// A libretro core of this console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Core {
    /// The core's `library_name`, the folder RetroArch sorts the files by.
    /// For an emulator that is not a core, its name.
    pub library_name: String,
    /// The core's `.so` file, or the emulator's program.
    pub so: PathBuf,
    /// The `display_version` of the core's `.info` file, which is not
    /// always the core's version: only to show.
    pub display_version: Option<String>,
}

/// What tells one build of a core from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The SHA-256 of the core's `.so` file, in hex.
    pub hash: String,
    /// The `library_version` that the core gives, `None` when
    /// `kiln-coreinfo` could not read it.
    pub version: Option<String>,
}

impl Core {
    /// The hash of the core's `.so` file and its `library_version`, which
    /// [`coreinfo`] gives. A core is a few MB and the program loads it, so
    /// both are kept for each file, its size and its time.
    pub fn identity(&self) -> std::io::Result<Identity> {
        type Key = (PathBuf, u64, Option<std::time::SystemTime>);
        static KNOWN: std::sync::Mutex<Vec<(Key, Identity)>> = std::sync::Mutex::new(Vec::new());
        let meta = fs::metadata(&self.so)?;
        let key: Key = (self.so.clone(), meta.len(), meta.modified().ok());
        if let Some((_, id)) = KNOWN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(k, _)| *k == key)
        {
            return Ok(id.clone());
        }
        let id = Identity {
            hash: crate::fsutil::sha256(&fs::read(&self.so)?),
            version: coreinfo(&self.so).and_then(|info| info.library_version),
        };
        KNOWN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((key, id.clone()));
        Ok(id)
    }
}

#[cfg(test)]
impl Core {
    /// A core of this name, for the tests that need no `.so` file.
    pub fn named(library_name: &str) -> Core {
        Core {
            library_name: library_name.to_owned(),
            so: PathBuf::from(format!("/cores/{library_name}.so")),
            display_version: None,
        }
    }
}

/// The files of one game as its emulator places them: a RetroArch core,
/// or a program of its own (see [`crate::library::native`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameFiles {
    /// The core that writes them.
    pub core: Core,
    /// The folder of the Saves.
    pub saves: PathBuf,
    /// The folder of the Savestates. `None` for an emulator whose
    /// Savestates Kiln does not synchronise.
    pub states: Option<PathBuf>,
    /// The name of the files before their extension: the content file's
    /// name without its last extension.
    pub stem: String,
    /// How the core keeps the cartridge's battery RAM.
    pub save: SaveAdapter,
}

/// The two kinds of files RetroArch places with the same rules.
#[derive(Debug, Clone, Copy)]
enum Placed {
    Saves,
    States,
}

impl Placed {
    /// The keys of RetroArch's configuration for this kind: the folder,
    /// "in the content folder", "sort by core" and "sort by content folder".
    fn keys(self) -> [&'static str; 4] {
        match self {
            Placed::Saves => [
                "savefile_directory",
                "savefiles_in_content_dir",
                "sort_savefiles_enable",
                "sort_savefiles_by_content_enable",
            ],
            Placed::States => [
                "savestate_directory",
                "savestates_in_content_dir",
                "sort_savestates_enable",
                "sort_savestates_by_content_enable",
            ],
        }
    }
}

impl Install {
    /// `value` with a leading `~` or `:` replaced by the folder it stands
    /// for, as RetroArch's `fill_pathname_expand_special` does.
    fn expand(&self, value: &str) -> PathBuf {
        if let Some(rest) = value.strip_prefix('~') {
            return self.home.join(rest.trim_start_matches('/'));
        }
        if let Some(rest) = value.strip_prefix(':') {
            return self.app.join(rest.trim_start_matches('/'));
        }
        PathBuf::from(value)
    }

    /// The folder `key` names, `None` when it is empty or "default".
    fn dir(&self, config: &Config, key: &str) -> Option<PathBuf> {
        config
            .get(key)
            .filter(|v| !v.is_empty() && *v != "default")
            .map(|v| self.expand(v))
    }

    /// The libretro core `core` (the file name of its `.so` without the
    /// extension, such as `gambatte_libretro`) in [`Install::cores`].
    ///
    /// Its `library_name` is the one `kiln-coreinfo` prints for the `.so`
    /// (see [`coreinfo`]), and its `display_version` the one of the core's
    /// `.info` file in `libretro_info_path`. `None` when the core is not
    /// installed or the program fails: files in a folder of the wrong name
    /// would be files RetroArch never reads.
    pub fn core(&self, core: &str) -> Option<Core> {
        let config = Config::read(&self.config);
        let so = self.cores.join(format!("{core}.so"));
        let info = self
            .dir(&config, "libretro_info_path")
            .map(|dir| Config::read(&dir.join(format!("{core}.info"))))
            .unwrap_or_default();
        let library_name = coreinfo(&so)?.library_name;
        Some(Core {
            library_name,
            display_version: info
                .get("display_version")
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            so,
        })
    }

    /// The configuration RetroArch uses to run `content` with the core
    /// named `library_name`: the main file, then, when
    /// `auto_overrides_enable` is on, the overrides of the core, of the
    /// content's folder and of the game, in the folder that
    /// `rgui_config_directory` names (else the main file's folder).
    fn game_config(&self, library_name: &str, content: &Path) -> Config {
        let mut config = Config::read(&self.config);
        if !config.flag("auto_overrides_enable", true) {
            return config;
        }
        let dir = self
            .dir(&config, "rgui_config_directory")
            .or_else(|| self.config.parent().map(Path::to_path_buf))
            .unwrap_or_default()
            .join(library_name);
        let mut names = vec![library_name.to_owned()];
        names.extend(parent_name(content));
        names.push(stem(content));
        for name in names {
            config.add_file(&dir.join(format!("{name}.cfg")), 0);
        }
        config
    }

    /// Where RetroArch puts the Saves and Savestates of `content` when
    /// `core` runs it. `content` is the path RetroArch gets, after the
    /// links in it are resolved.
    pub fn game_files(&self, core: Core, content: &Path) -> GameFiles {
        let name = &core.library_name;
        let config = self.game_config(name, content);
        GameFiles {
            saves: self.placed(&config, Placed::Saves, name, content),
            states: Some(self.placed(&config, Placed::States, name, content)),
            stem: stem(content),
            save: SaveAdapter::of(&core, || self.core_options(&config, name, content), content),
            core,
        }
    }

    /// The core options file RetroArch reads for `content` with the core
    /// named `library_name`. It reads one file: with
    /// `game_specific_options` on, the game's `<stem>.opt` or the content
    /// folder's `<folder>.opt` when one exists, else the core's
    /// `<core>.opt`, all in the core's folder of `rgui_config_directory`.
    /// With `global_core_options` on, `core_options_path` or
    /// `retroarch-core-options.cfg` beside the main file takes the core's
    /// place.
    fn core_options(&self, config: &Config, library_name: &str, content: &Path) -> Config {
        let dir = self
            .dir(config, "rgui_config_directory")
            .or_else(|| self.config.parent().map(Path::to_path_buf))
            .unwrap_or_default()
            .join(library_name);
        let mut files = Vec::new();
        if config.flag("game_specific_options", true) {
            files.push(dir.join(format!("{}.opt", stem(content))));
            files.extend(parent_name(content).map(|f| dir.join(format!("{f}.opt"))));
        }
        if config.flag("global_core_options", false) {
            files.push(
                self.dir(config, "core_options_path")
                    .unwrap_or_else(|| self.config.with_file_name("retroarch-core-options.cfg")),
            );
        } else {
            files.push(dir.join(format!("{library_name}.opt")));
        }
        files
            .iter()
            .find(|f| f.is_file())
            .map(|f| Config::read(f))
            .unwrap_or_default()
    }

    /// The folder of one kind of file. A missing folder, or "in the
    /// content folder", gives the content's folder. Sorting adds the
    /// content folder's name, then the core's name.
    fn placed(&self, config: &Config, kind: Placed, library_name: &str, content: &Path) -> PathBuf {
        let [dir_key, in_content, by_core, by_content] = kind.keys();
        let mut dir = match self.dir(config, dir_key) {
            Some(dir) if !config.flag(in_content, false) => dir,
            _ => self.content_dir.of(kind, content),
        };
        if config.flag(by_content, false)
            && let Some(name) = parent_name(content)
        {
            dir.push(name);
        }
        if config.flag(by_core, false) {
            dir.push(library_name);
        }
        dir
    }
}

/// The program next to Kiln's binary that prints a core's name and version
/// (`coreinfo/coreinfo.c`). The tests name a stand-in in `testdata/` instead,
/// which answers from the file name of the core.
#[cfg(not(test))]
pub const COREINFO: &str = "kiln-coreinfo";
#[cfg(test)]
pub const COREINFO: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/testdata/coreinfo/kiln-coreinfo"
);
/// How long `kiln-coreinfo` may take.
const COREINFO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// What `kiln-coreinfo` prints for a core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreInfo {
    /// The core's `library_name`.
    pub library_name: String,
    /// The core's `library_version`, `None` when it gives none.
    pub library_version: Option<String>,
}

/// What `kiln-coreinfo` prints for the core `so`. A core is a few MB and the
/// program loads it, so the answer is kept for each file, its size and its
/// time: a Bulk sync asks about each game's core.
fn coreinfo(so: &Path) -> Option<CoreInfo> {
    type Key = (PathBuf, u64, Option<std::time::SystemTime>);
    static KNOWN: std::sync::Mutex<Vec<(Key, Option<CoreInfo>)>> =
        std::sync::Mutex::new(Vec::new());
    let meta = fs::metadata(so).ok()?;
    let key: Key = (so.to_path_buf(), meta.len(), meta.modified().ok());
    let lock = || {
        KNOWN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some((_, info)) = lock().iter().find(|(k, _)| *k == key) {
        return info.clone();
    }
    let info = run_coreinfo(so);
    lock().push((key, info.clone()));
    info
}

/// Runs `kiln-coreinfo`, next to Kiln's binary, on the core `so`. `None` when
/// the binary has no known path, the program fails, takes longer than
/// [`COREINFO_TIMEOUT`] or prints no name.
fn run_coreinfo(so: &Path) -> Option<CoreInfo> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        tracing::warn!("no folder for {COREINFO}: Kiln's binary has no known path");
        return None;
    };
    let program = dir.join(COREINFO);
    let mut child = Command::new(&program)
        .arg(so)
        .env_remove("LD_PRELOAD")
        .env("LD_LIBRARY_PATH", crate::os::CORE_LIBRARY_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| tracing::warn!("{}: {e}", program.display()))
        .ok()?;
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < COREINFO_TIMEOUT => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                tracing::warn!("{}: no answer about {}", program.display(), so.display());
                return None;
            }
        }
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let mut lines = out.lines();
    let name = lines.next().unwrap_or_default();
    let version = lines.next().unwrap_or_default().trim();
    if !status.success() || name.is_empty() {
        tracing::warn!(
            "{}: {status}, {out:?} for {}",
            program.display(),
            so.display()
        );
        return None;
    }
    Some(CoreInfo {
        library_name: name.to_owned(),
        library_version: (!version.is_empty()).then(|| version.to_owned()),
    })
}

/// The first of `names` that the core `so` holds as a whole string. A
/// core is about 1 MB, so the answer is kept for each file, its size and
/// its time.
fn checked_name(so: &Path, names: &[&str]) -> Option<String> {
    type Key = (PathBuf, u64, Option<std::time::SystemTime>, String);
    static CHECKED: std::sync::Mutex<Vec<(Key, Option<String>)>> =
        std::sync::Mutex::new(Vec::new());
    let meta = fs::metadata(so).ok()?;
    let key: Key = (
        so.to_path_buf(),
        meta.len(),
        meta.modified().ok(),
        names.join("\0"),
    );
    let mut checked = CHECKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, name)) = checked.iter().find(|(k, _)| *k == key) {
        return name.clone();
    }
    let binary = fs::read(so).ok()?;
    let name = names
        .iter()
        .find(|name| !name.is_empty() && has_string(&binary, name))
        .map(|n| (*n).to_owned());
    checked.push((key, name.clone()));
    name
}

/// Whether `binary` holds `text` as a whole C string, between two NULs.
fn has_string(binary: &[u8], text: &str) -> bool {
    let mut needle = Vec::with_capacity(text.len() + 2);
    needle.push(0);
    needle.extend_from_slice(text.as_bytes());
    needle.push(0);
    binary.windows(needle.len()).any(|w| w == needle)
}

/// The name of the folder that holds `content`.
fn parent_name(content: &Path) -> Option<String> {
    content
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
}

/// `content`'s file name without its last extension, as RetroArch names
/// a game's files.
pub(crate) fn stem(content: &Path) -> String {
    let name = content.file_name().unwrap_or_default().to_string_lossy();
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
        _ => name.into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-retroarch-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn install(root: &Path, cfg: &str) -> Install {
        let ra = root.join("RetroArch");
        fs::create_dir_all(ra.join(".retroarch")).expect("mkdir");
        fs::write(ra.join(".retroarch/retroarch.cfg"), cfg).expect("cfg");
        Install {
            config: ra.join(".retroarch/retroarch.cfg"),
            home: ra.clone(),
            cores: ra.join(".retroarch/cores"),
            app: ra,
            content_dir: ContentDir::Beside,
        }
    }

    #[test]
    fn a_plain_value_ends_at_a_space_or_a_hash() {
        let config = Config::parse("a = one two\nb = c#d\nc = \"e # f\"\n");
        assert_eq!(config.get("a"), Some("one"));
        assert_eq!(config.get("b"), Some("c"));
        assert_eq!(config.get("c"), Some("e # f"));
    }

    #[test]
    fn follows_an_include_from_the_folder_of_its_file() {
        let dir = TempDir::new("include");
        fs::create_dir_all(dir.0.join("sub")).unwrap();
        fs::write(
            dir.0.join("sub/main.cfg"),
            "a = 1\n#include \"more.cfg\"\nb = 2\n",
        )
        .unwrap();
        fs::write(dir.0.join("sub/more.cfg"), "a = 3\nc = 4\n").unwrap();
        let config = Config::read(&dir.0.join("sub/main.cfg"));
        assert_eq!(
            config.get("a"),
            Some("3"),
            "the included file is read in place"
        );
        assert_eq!(config.get("b"), Some("2"));
        assert_eq!(config.get("c"), Some("4"));
    }

    #[test]
    fn an_include_that_names_itself_stops() {
        let dir = TempDir::new("include-loop");
        fs::write(dir.0.join("loop.cfg"), "#include loop.cfg\nk = v\n").unwrap();
        let config = Config::read(&dir.0.join("loop.cfg"));
        assert_eq!(config.get("k"), Some("v"));
    }

    #[test]
    fn parses_quoted_and_plain_values() {
        let config = Config::parse(
            "# comment\n\
             savefile_directory = \"/mnt/SDCARD/Saves/CurrentProfile/saves\"\n\
             sort_savefiles_enable = true\n\
             #include \"other.cfg\"\n\
             empty = \"\"\n\
             sort_savefiles_enable = \"false\"\n",
        );
        assert_eq!(
            config.get("savefile_directory"),
            Some("/mnt/SDCARD/Saves/CurrentProfile/saves")
        );
        assert!(!config.flag("sort_savefiles_enable", true), "the last one");
        assert_eq!(config.get("empty"), Some(""));
        assert!(config.flag("missing", true));
    }

    #[test]
    fn places_files_by_core() {
        let t = TempDir::new("core");
        let ra = install(
            &t.0,
            "savefile_directory = \"/sd/Saves/CurrentProfile/saves\"\n\
             savestate_directory = \"~/states\"\n\
             sort_savefiles_enable = \"true\"\n\
             sort_savestates_enable = \"true\"\n",
        );
        let files = ra.game_files(
            Core::named("Gambatte"),
            Path::new("/sd/Roms/GB/Tetris (World).gb"),
        );
        assert_eq!(
            files.saves,
            Path::new("/sd/Saves/CurrentProfile/saves/Gambatte")
        );
        assert_eq!(files.states, Some(t.0.join("RetroArch/states/Gambatte")));
        assert_eq!(files.stem, "Tetris (World)");
        assert_eq!(files.save, SaveAdapter::Srm);
    }

    #[test]
    fn places_files_in_the_content_folder() {
        let t = TempDir::new("content");
        let rom = Path::new("/mnt/sdcard/Roms/GBA/Game.v2.gba");
        // The RG35XXSP's way: in the ROM folder, sorted by core.
        let ra = install(
            &t.0,
            "savefile_directory = \"/root/saves\"\n\
             savefiles_in_content_dir = \"true\"\n\
             sort_savefiles_enable = \"true\"\n",
        );
        let files = ra.game_files(Core::named("mGBA"), rom);
        assert_eq!(files.saves, Path::new("/mnt/sdcard/Roms/GBA/mGBA"));
        assert_eq!(files.stem, "Game.v2");
        // "default" and an empty folder are the content folder too, and
        // sorting by content adds the folder's name.
        let ra = install(
            &t.0,
            "savefile_directory = \"default\"\n\
             savestate_directory = \"\"\n\
             sort_savefiles_by_content_enable = \"true\"\n",
        );
        let files = ra.game_files(Core::named("mGBA"), rom);
        assert_eq!(files.saves, Path::new("/mnt/sdcard/Roms/GBA/GBA"));
        assert_eq!(
            files.states.as_deref(),
            Some(Path::new("/mnt/sdcard/Roms/GBA"))
        );
    }

    #[test]
    fn overrides_of_the_core_folder_and_game_apply_in_order() {
        let t = TempDir::new("overrides");
        let ra = install(
            &t.0,
            "rgui_config_directory = \":/config\"\n\
             savefile_directory = \"/sd/saves\"\n\
             sort_savefiles_enable = \"true\"\n",
        );
        let dir = t.0.join("RetroArch/config/gpSP");
        fs::create_dir_all(&dir).expect("mkdir");
        let rom = Path::new("/sd/Roms/GBA/Game.gba");
        fs::write(dir.join("gpSP.cfg"), "savefile_directory = \"/sd/core\"\n").expect("cfg");
        assert_eq!(
            ra.game_files(Core::named("gpSP"), rom).saves,
            Path::new("/sd/core/gpSP")
        );
        fs::write(dir.join("GBA.cfg"), "sort_savefiles_enable = \"false\"\n").expect("cfg");
        assert_eq!(
            ra.game_files(Core::named("gpSP"), rom).saves,
            Path::new("/sd/core")
        );
        fs::write(dir.join("Game.cfg"), "savefile_directory = \"/sd/game\"\n").expect("cfg");
        assert_eq!(
            ra.game_files(Core::named("gpSP"), rom).saves,
            Path::new("/sd/game")
        );
        // Another core has none of them.
        assert_eq!(
            ra.game_files(Core::named("mGBA"), rom).saves,
            Path::new("/sd/saves/mGBA")
        );
        // Without auto_overrides_enable RetroArch reads none.
        fs::write(
            &ra.config,
            "rgui_config_directory = \":/config\"\n\
             savefile_directory = \"/sd/saves\"\n\
             auto_overrides_enable = \"false\"\n",
        )
        .expect("cfg");
        assert_eq!(
            ra.game_files(Core::named("gpSP"), rom).saves,
            Path::new("/sd/saves")
        );
    }

    #[test]
    fn the_rg35xxsp_build_mirrors_the_content_folder_on_its_card() {
        let dir = |path: &str, kind| ContentDir::CardMirror.of(kind, Path::new(path));
        assert_eq!(
            dir("/mnt/mmc/Roms/GBA/Game.zip", Placed::Saves),
            Path::new("/mnt/mmc/saves_RA/Roms/GBA")
        );
        assert_eq!(
            dir("/mnt/sdcard/Roms/GBA/RPG/Game.gba", Placed::States),
            Path::new("/mnt/sdcard/states_RA/Roms/GBA/RPG")
        );
        assert_eq!(
            dir("/tmp/Game.gba", Placed::Saves),
            Path::new("/mnt/mmc/saves_RA")
        );
        assert_eq!(
            ContentDir::Beside.of(Placed::Saves, Path::new("/mnt/mmc/Roms/GBA/Game.gba")),
            Path::new("/mnt/mmc/Roms/GBA")
        );
    }

    #[test]
    fn older_gpsp_cores_keep_their_own_save_file() {
        let t = TempDir::new("gpsp");
        let ra = install(&t.0, "rgui_config_directory = \":/config\"\n");
        let mut core = Core::named("gpSP");
        core.so = t.0.join("gpsp_libretro.so");
        let rom = Path::new("/sd/Roms/GBA/Game.gba");
        let gpsp = SaveAdapter::GpspSav {
            content: rom.to_path_buf(),
        };
        fs::write(&core.so, b"\x7fELF\0gpSP\0").expect("so");
        assert_eq!(
            ra.game_files(core.clone(), rom).save,
            SaveAdapter::GpspSrm {
                content: rom.to_path_buf()
            },
            "no option: the whole buffer in the .srm"
        );
        // A core of the same size and time would be taken as the same one.
        fs::write(&core.so, b"\x7fELF\0gpSP\0gpsp_save_method\0").expect("so");
        assert_eq!(ra.game_files(core.clone(), rom).save, gpsp, "the default");
        let dir = t.0.join("RetroArch/config/gpSP");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("gpSP.opt"), "gpsp_save_method = \"libretro\"\n").expect("opt");
        assert_eq!(ra.game_files(core.clone(), rom).save, SaveAdapter::Srm);
        // The game's own file is the one RetroArch reads.
        fs::write(dir.join("Game.opt"), "gpsp_save_method = \"gpSP\"\n").expect("opt");
        assert_eq!(ra.game_files(core.clone(), rom).save, gpsp);
        assert_eq!(
            ra.game_files(core, Path::new("/sd/Roms/GBA/Other.gba"))
                .save,
            SaveAdapter::Srm
        );
    }

    #[test]
    fn identifies_a_core_build() {
        let t = TempDir::new("build");
        let mut core = Core::named("gpSP");
        core.so = t.0.join("gpsp_versioned_libretro.so");
        fs::write(&core.so, b"").expect("so");
        let id = core.identity().expect("identity");
        assert_eq!(id.hash, crate::fsutil::sha256(b""));
        assert_eq!(id.version.as_deref(), Some("v1.1.0-74db5e5"));
        fs::write(&core.so, b"another build").expect("so");
        assert_eq!(
            core.identity().expect("identity").hash,
            crate::fsutil::sha256(b"another build")
        );
    }

    #[test]
    fn has_no_version_when_coreinfo_fails() {
        let t = TempDir::new("coreinfo");
        let mut core = Core::named("gpSP");
        // The stand-in fails for a core it does not know.
        core.so = t.0.join("unknown_libretro.so");
        fs::write(&core.so, b"\x7fELF").expect("so");
        assert_eq!(core.identity().expect("identity").version, None);
    }

    #[test]
    fn takes_the_library_name_that_coreinfo_prints() {
        let t = TempDir::new("info");
        // The cores are read from the folder of the launch script, whatever
        // RetroArch's own `libretro_directory` says.
        let ra = install(
            &t.0,
            "libretro_directory = \"/nowhere\"\n\
             libretro_info_path = \":/.retroarch/cores\"\n",
        );
        let cores = t.0.join("RetroArch/.retroarch/cores");
        fs::create_dir_all(&cores).expect("mkdir");
        // Beetle Supafaust's `.info` file has another name: the core's own
        // name is the one that counts.
        fs::write(
            cores.join("mednafen_supafaust_libretro.info"),
            "corename = \"Beetle Supafaust\"\n",
        )
        .expect("info");
        fs::write(cores.join("mednafen_supafaust_libretro.so"), b"\x7fELF").expect("so");
        assert_eq!(
            ra.core("mednafen_supafaust_libretro")
                .map(|c| c.library_name)
                .as_deref(),
            Some("Supafaust")
        );
    }

    #[test]
    fn no_core_when_coreinfo_fails_or_the_core_is_missing() {
        let t = TempDir::new("info-fails");
        let ra = install(&t.0, "");
        let cores = t.0.join("RetroArch/.retroarch/cores");
        fs::create_dir_all(&cores).expect("mkdir");
        // The stand-in fails for a core it does not know, and prints no name
        // for `silent_libretro`.
        fs::write(cores.join("unknown_libretro.so"), b"\x7fELF").expect("so");
        assert_eq!(ra.core("unknown_libretro"), None, "the program fails");
        fs::write(cores.join("silent_libretro.so"), b"\x7fELF").expect("so");
        assert_eq!(ra.core("silent_libretro"), None, "no name");
        assert_eq!(ra.core("mgba_libretro"), None, "not installed");
    }
}
