//! The programs of the stock frontend's multimedia room and the scripts
//! of its Apps room.
//!
//! The firmware's programs are in `/mnt/vendor/bin/`. Music, Video,
//! E-book, File Manager and Wiliwili show when their program is there.
//! Kiln starts them the way the stock frontend does: a `cd` to
//! the program's folder, then the program, in `/tmp/.next`. Video is the
//! exception: `dmenu_ln` runs `vp.dge` in place of the frontend while
//! `/tmp/vpRun.ini` exists, and `vp.dge` deletes that file when it exits.
//!
//! Each `.sh` file right under `Roms/APPS/` on either card is an app,
//! named after the file without `.sh`. The stock frontend shows that name
//! as it is; Kiln shows each `_` as a space. The folders next to the
//! scripts hold their programs and data, and `Imgs/<name>.png` their
//! icons. Starting one writes the script's path to `/tmp/.next`, as the
//! stock frontend does, which adds no line to its `.history`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::systems::quote;
use crate::library::apps::{App, Program};
use crate::library::games;
use crate::paths::Paths;

/// The folder of the firmware's programs.
const PROGRAMS: &str = "/mnt/vendor/bin";

/// While this file exists, `dmenu_ln` runs the video player in place of
/// the frontend.
const VIDEO_FLAG: &str = "/tmp/vpRun.ini";

/// A program of the stock frontend's multimedia room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Music,
    Video,
    Ebook,
    FileManager,
    Wiliwili,
}

struct Entry {
    builtin: Builtin,
    /// The English label, translated when the list is read.
    label: &'static str,
    /// The program's folder under [`PROGRAMS`].
    dir: &'static str,
    program: &'static str,
}

/// The programs in the order of the stock frontend's grid.
const BUILTINS: [Entry; 5] = [
    Entry {
        builtin: Builtin::Music,
        label: tr_noop!("Music"),
        dir: "music",
        program: "ap.dge",
    },
    Entry {
        builtin: Builtin::Video,
        label: tr_noop!("Video"),
        dir: "video",
        program: "vp.dge",
    },
    // The reader of the first card; `card_choices` gives the other one.
    Entry {
        builtin: Builtin::Ebook,
        label: tr_noop!("E-book"),
        dir: "ebook",
        program: EBOOK_READERS[0],
    },
    // The Chinese one is `dinguxCommand_zh.dge` (see `file_manager`).
    Entry {
        builtin: Builtin::FileManager,
        label: tr_noop!("File Manager"),
        dir: "fileM",
        program: "dinguxCommand_en.dge",
    },
    Entry {
        builtin: Builtin::Wiliwili,
        label: "Wiliwili",
        dir: "wiliwili",
        program: "launch.sh",
    },
];

/// The E-book reader of each card slot. Each one shows its own card.
const EBOOK_READERS: [&str; 2] = ["reader_mmc.dge", "reader_sdcard.dge"];

/// The folder of the apps on `card`.
pub fn dir(card: &Path) -> PathBuf {
    card.join("Roms/APPS")
}

/// The firmware's programs in the stock frontend's order, then the
/// scripts on `cards`, sorted by label without regard to case.
pub fn list(cards: &[PathBuf]) -> Vec<App> {
    let mut apps = builtins(Path::new(PROGRAMS), crate::i18n::code());
    apps.extend(scripts(cards));
    apps
}

/// The programs of [`BUILTINS`] that are in `root`, labelled in the
/// language `lang` (a catalogue code, see [`crate::i18n::code`]).
fn builtins(root: &Path, lang: &str) -> Vec<App> {
    BUILTINS
        .iter()
        .filter_map(|e| {
            let dir = root.join(e.dir);
            let program = match e.builtin {
                Builtin::FileManager => file_manager(lang),
                _ => e.program,
            };
            dir.join(program).is_file().then(|| App {
                dir,
                label: crate::i18n::lookup(e.label).to_owned(),
                launch: program.to_owned(),
                program: Program::Builtin(e.builtin),
            })
        })
        .collect()
}

/// The file manager in Chinese for the Chinese catalogues, in English
/// otherwise.
fn file_manager(lang: &str) -> &'static str {
    if matches!(lang, "ch" | "cht") {
        "dinguxCommand_zh.dge"
    } else {
        "dinguxCommand_en.dge"
    }
}

fn scripts(cards: &[PathBuf]) -> Vec<App> {
    let mut apps: Vec<App> = cards
        .iter()
        .map(|c| dir(c))
        .flat_map(|dir| {
            fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(move |e| script(&dir, &e.file_name().to_string_lossy()))
        })
        .collect();
    apps.sort_by_cached_key(|a| a.label.to_lowercase());
    apps
}

fn script(dir: &Path, name: &str) -> Option<App> {
    if name.starts_with('.') {
        return None;
    }
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || !ext.eq_ignore_ascii_case("sh") || !dir.join(name).is_file() {
        return None;
    }
    Some(App {
        dir: dir.to_owned(),
        label: stem.replace('_', " "),
        launch: name.to_owned(),
        program: Program::Script,
    })
}

/// The cards to choose from before `app` starts, each with the app that
/// shows it. Empty when the app needs no choice: the E-book reader needs
/// one only with two cards in the console. `cards` is
/// [`Paths::cards`], the first slot first.
pub fn card_choices(app: &App, cards: &[PathBuf]) -> Vec<(PathBuf, App)> {
    if app.program != Program::Builtin(Builtin::Ebook) || cards.len() < 2 {
        return Vec::new();
    }
    cards
        .iter()
        .zip(EBOOK_READERS)
        .map(|(card, reader)| {
            let app = App {
                launch: reader.to_owned(),
                ..app.clone()
            };
            (card.clone(), app)
        })
        .collect()
}

/// The script for `/tmp/.next`. The stock frontend writes a script's path
/// in double quotes and runs nothing else, because the scripts find their
/// own folder. For a program it writes a `cd` to the program's folder
/// first.
pub fn command(app: &App) -> String {
    let path = quote(&app.dir.join(&app.launch).to_string_lossy());
    match app.program {
        Program::Script => path,
        Program::Builtin(_) => format!("cd {}\n{path}", quote(&app.dir.to_string_lossy())),
    }
}

/// Gives `dmenu_ln` what starts `app` once Kiln exits.
pub fn hand_over(paths: &Paths, app: &App) -> io::Result<()> {
    hand_over_to(paths, app, Path::new(VIDEO_FLAG))
}

fn hand_over_to(paths: &Paths, app: &App, video_flag: &Path) -> io::Result<()> {
    if app.program != Program::Builtin(Builtin::Video) {
        return games::hand_over(paths, &command(app));
    }
    // With no /tmp/.next, dmenu_ln runs nothing after Kiln and starts
    // again, and then runs vp.dge because the flag exists.
    match fs::remove_file(&paths.next_cmd) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::File::create(video_flag)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-rg-apps-{name}-{}", std::process::id()));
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

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, b"").expect("file");
    }

    #[test]
    fn scripts_on_both_cards() {
        let t = TempDir::new("list");
        let (one, two) = (t.0.join("mmc"), t.0.join("sdcard"));
        touch(&one.join("Roms/APPS/Clock.sh"));
        touch(&one.join("Roms/APPS/Tiny_Scraper.sh"));
        touch(&one.join("Roms/APPS/Imgs/Clock.png"));
        touch(&one.join("Roms/APPS/clock/main.py"));
        touch(&one.join("Roms/APPS/clock/run.sh"));
        touch(&one.join("Roms/APPS/readme.txt"));
        touch(&one.join("Roms/APPS/._Clock.sh"));
        touch(&one.join("Roms/APPS/.sh"));
        fs::create_dir_all(one.join("Roms/APPS/folder.sh")).expect("dir");
        touch(&two.join("Roms/APPS/backup.SH"));

        let apps = scripts(&[one.clone(), two.clone(), t.0.join("none")]);
        let labels: Vec<_> = apps.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(labels, ["backup", "Clock", "Tiny Scraper"]);
        assert_eq!(apps[0].dir, two.join("Roms/APPS"));
        assert_eq!(apps[0].launch, "backup.SH");
        assert_eq!(apps[1].dir, one.join("Roms/APPS"));
    }

    #[cfg(feature = "rg35xxsp")]
    #[test]
    fn launch_writes_next_and_recent() {
        let t = TempDir::new("launch");
        let card = t.0.join("mmc");
        touch(&card.join("Roms/APPS/Clock.sh"));
        let clock = scripts(std::slice::from_ref(&card)).remove(0);
        let mut p = super::super::paths();
        p.next_cmd = t.0.join(".next");
        p.recent = t.0.join("recentlist.json");
        p.show_recents_flag = t.0.clone();

        crate::library::apps::launch(&p, &clock).expect("launch");

        let script = card.join("Roms/APPS/Clock.sh");
        assert_eq!(
            fs::read_to_string(&p.next_cmd).expect("next"),
            format!("'{}'\n", script.display())
        );
        let recent: serde_json::Value =
            serde_json::from_str(fs::read_to_string(&p.recent).expect("recent").trim())
                .expect("json");
        assert_eq!(
            recent,
            serde_json::json!({"label": "Clock", "launch": script.to_string_lossy(), "type": 3})
        );
    }

    fn programs(root: &Path) {
        for file in [
            "music/ap.dge",
            "ebook/reader_mmc.dge",
            "ebook/reader_sdcard.dge",
            "fileM/dinguxCommand_en.dge",
            "fileM/dinguxCommand_zh.dge",
            "wiliwili/launch.sh",
        ] {
            touch(&root.join(file));
        }
    }

    #[test]
    fn builtins_that_are_there() {
        let t = TempDir::new("builtins");
        programs(&t.0);
        let apps = builtins(&t.0, "en");
        let labels: Vec<_> = apps.iter().map(|a| a.label.as_str()).collect();
        // No video/vp.dge.
        assert_eq!(labels, ["Music", "E-book", "File Manager", "Wiliwili"]);
        assert_eq!(apps[0].dir, t.0.join("music"));
        assert_eq!(apps[0].launch, "ap.dge");
        assert_eq!(apps[0].program, Program::Builtin(Builtin::Music));
        assert_eq!(apps[1].launch, "reader_mmc.dge");
        assert_eq!(apps[2].launch, "dinguxCommand_en.dge");
        assert_eq!(builtins(&t.0, "ch")[2].launch, "dinguxCommand_zh.dge");
        assert_eq!(builtins(&t.0, "cht")[2].launch, "dinguxCommand_zh.dge");
        assert_eq!(builtins(&t.0, "it")[2].launch, "dinguxCommand_en.dge");
    }

    #[test]
    fn ebook_asks_for_the_card() {
        let t = TempDir::new("ebook");
        programs(&t.0);
        let apps = builtins(&t.0, "en");
        let cards = [PathBuf::from("/mnt/mmc"), PathBuf::from("/mnt/sdcard")];
        assert!(card_choices(&apps[1], &cards[..1]).is_empty());
        assert!(card_choices(&apps[0], &cards).is_empty());
        let choices = card_choices(&apps[1], &cards);
        let readers: Vec<_> = choices
            .iter()
            .map(|(c, a)| (c.to_str().expect("utf-8"), a.launch.as_str()))
            .collect();
        assert_eq!(
            readers,
            [
                ("/mnt/mmc", "reader_mmc.dge"),
                ("/mnt/sdcard", "reader_sdcard.dge")
            ]
        );
    }

    #[test]
    fn builtin_command_changes_folder() {
        let app = App {
            dir: PathBuf::from("/mnt/vendor/bin/music"),
            label: "Music".into(),
            launch: "ap.dge".into(),
            program: Program::Builtin(Builtin::Music),
        };
        assert_eq!(
            command(&app),
            "cd '/mnt/vendor/bin/music'\n'/mnt/vendor/bin/music/ap.dge'"
        );
    }

    #[test]
    fn video_starts_through_its_flag() {
        let t = TempDir::new("video");
        let mut p = super::super::paths();
        p.next_cmd = t.0.join(".next");
        p.recent = t.0.join("recentlist.json");
        p.show_recents_flag = t.0.clone();
        fs::write(&p.next_cmd, "old\n").expect("next");
        let flag = t.0.join("vpRun.ini");
        let video = App {
            dir: PathBuf::from("/mnt/vendor/bin/video"),
            label: "Video".into(),
            launch: "vp.dge".into(),
            program: Program::Builtin(Builtin::Video),
        };
        hand_over_to(&p, &video, &flag).expect("video");
        assert!(flag.exists());
        assert!(!p.next_cmd.exists());

        let music = App {
            dir: PathBuf::from("/mnt/vendor/bin/music"),
            launch: "ap.dge".into(),
            program: Program::Builtin(Builtin::Music),
            ..video
        };
        fs::remove_file(&flag).expect("flag");
        hand_over_to(&p, &music, &flag).expect("music");
        assert!(!flag.exists());
        assert_eq!(
            fs::read_to_string(&p.next_cmd).expect("next"),
            format!("{}\n", command(&music))
        );
        assert!(!p.recent.exists());
    }

    #[test]
    fn command_is_the_quoted_path() {
        let app = App {
            dir: PathBuf::from("/mnt/mmc/Roms/APPS"),
            label: "Clock".into(),
            launch: "Clock.sh".into(),
            program: Program::Script,
        };
        assert_eq!(command(&app), "'/mnt/mmc/Roms/APPS/Clock.sh'");
        let app = App {
            launch: "Bob's tool.sh".into(),
            ..app
        };
        assert_eq!(command(&app), r"'/mnt/mmc/Roms/APPS/Bob'\''s tool.sh'");
    }
}
