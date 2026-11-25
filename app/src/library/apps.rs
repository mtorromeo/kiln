//! The apps and starting one the way the system's menu does.
//!
//! On Onion, MainUI's Apps menu lists every `App/<name>/config.json` with a
//! `launch` script ([`list`]); on the RG35XXSP the apps are the scripts of
//! `Roms/APPS/` (`crate::os::rg35xxsp::apps`). Starting one hands the
//! system's command over as Kiln does for games (see
//! [`crate::library::games::hand_over`]) and puts a type 3 line in the recent list.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::library::games;
use crate::paths::Paths;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// `App/<name>`, or the folder of the script or program.
    pub dir: PathBuf,
    pub label: String,
    /// The script's or program's file name in `dir`, usually `launch.sh`.
    pub launch: String,
    pub program: Program,
}

/// What an app is, which decides how it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    /// A script that the system's menu lists: Onion's `App/<name>/`, or a
    /// script of the RG35XXSP's `Roms/APPS/`.
    Script,
    /// A program of the RG35XXSP's firmware.
    #[cfg(feature = "rg35xxsp")]
    Builtin(crate::os::rg35xxsp::apps::Builtin),
}

impl App {
    pub fn load(dir: &Path) -> Option<Self> {
        let data = fs::read(dir.join("config.json")).ok()?;
        let config: Value = serde_json::from_slice(&data).ok()?;
        let get = |key: &str| {
            config
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let launch = get("launch")?.to_owned();
        if !dir.join(&launch).is_file() {
            return None;
        }
        let name = dir.file_name()?.to_string_lossy().into_owned();
        Some(Self {
            dir: dir.to_owned(),
            label: get("label").map_or(name, str::to_owned),
            launch,
            program: Program::Script,
        })
    }

    /// The command that starts the app (see [`crate::os::app_command`]).
    pub fn command(&self) -> String {
        crate::os::app_command(self)
    }

    /// The `launch` of the app's line in the recent list.
    fn script(&self) -> PathBuf {
        self.dir.join(&self.launch)
    }
}

/// Onion's apps in `app_root`, sorted by label without regard to case. `own`,
/// Kiln's folder, is left out: starting Kiln from Kiln would only restart
/// it.
#[cfg_attr(not(feature = "miyoo"), allow(dead_code))]
pub fn list(app_root: &Path, own: &Path) -> Vec<App> {
    let own = fs::canonicalize(own).unwrap_or_else(|_| own.to_owned());
    let mut apps: Vec<App> = fs::read_dir(app_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| fs::canonicalize(e.path()).map_or(true, |p| p != own))
        .filter_map(|e| App::load(&e.path()))
        .collect();
    apps.sort_by_cached_key(|a| a.label.to_lowercase());
    apps
}

/// Hands the app to runtime.sh, or to `dmenu_ln` on the RG35XXSP. Kiln
/// must exit right after. A script gets a line in the recent list; the
/// stock frontend's programs do not.
pub fn launch(paths: &Paths, app: &App) -> io::Result<()> {
    #[cfg(feature = "rg35xxsp")]
    if let Program::Builtin(_) = app.program {
        return crate::os::rg35xxsp::apps::hand_over(paths, app);
    }
    games::hand_over(paths, &app.command())?;
    let recent = games::recent_file(paths);
    let script = app.script().to_string_lossy().into_owned();
    let entry = json!({"label": app.label, "launch": script, "type": 3});
    let same = |o: &Map<String, Value>| {
        o.get("type").and_then(Value::as_i64) == Some(3)
            && o.get("launch").and_then(Value::as_str) == Some(script.as_str())
    };
    if let Err(e) = games::add_recent(recent, &entry, same) {
        tracing::warn!("{}: {e}", recent.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kiln-test-apps-{name}-{}", std::process::id()));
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

    fn app(root: &Path, name: &str, config: &str, script: Option<&str>) {
        let dir = root.join("App").join(name);
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("config.json"), config).expect("config");
        if let Some(s) = script {
            fs::write(dir.join(s), b"").expect("script");
        }
    }

    #[test]
    fn lists_apps_by_label() {
        let t = TempDir::new("list");
        let root = &t.0;
        app(
            root,
            "Tweaks",
            r#"{"label":"Tweaks","launch":"launch.sh"}"#,
            Some("launch.sh"),
        );
        app(
            root,
            "Kiln",
            r#"{"label":"Kiln","launch":"launch.sh"}"#,
            Some("launch.sh"),
        );
        app(
            root,
            "act",
            r#"{"label":" activity ","launch":"run.sh"}"#,
            Some("run.sh"),
        );
        app(
            root,
            "NoLabel",
            r#"{"launch":"launch.sh"}"#,
            Some("launch.sh"),
        );
        app(
            root,
            "NoScript",
            r#"{"label":"X","launch":"launch.sh"}"#,
            None,
        );
        app(root, "Broken", "{", Some("launch.sh"));
        fs::create_dir_all(root.join("App/romscripts")).expect("dir");

        let apps = list(&root.join("App"), &root.join("App/Kiln"));
        let labels: Vec<_> = apps.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(labels, ["activity", "NoLabel", "Tweaks"]);
        assert_eq!(apps[0].launch, "run.sh");
        assert_eq!(apps[0].dir, root.join("App/act"));
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn launch_writes_command_and_recent() {
        let t = TempDir::new("launch");
        let root = &t.0;
        app(
            root,
            "Tweaks",
            r#"{"label":"Tweaks","launch":"launch.sh"}"#,
            Some("launch.sh"),
        );
        let tweaks = list(&root.join("App"), Path::new("/nonexistent")).remove(0);
        let mut p = crate::os::miyoo::onion::paths();
        p.home = false;
        p.cmd_to_run = root.join("cmd_to_run.sh");
        p.quick_switch = Some(root.join("quick_switch"));
        p.recent = root.join("recentlist.json");
        p.recent_hidden = root.join("recentlist-hidden.json");
        p.show_recents_flag = root.join(".showRecents");
        let script = root.join("App/Tweaks/launch.sh");
        let stale = json!({"label": "Tweaks", "launch": script.to_string_lossy(), "type": 3});
        let game = r#"{"label":"X","rompath":"/x.gb","imgpath":"","launch":"/l.sh","type":5}"#;
        let other = r#"{"label":"Search","launch":"/mnt/SDCARD/App/Search/launch.sh","type":3}"#;
        fs::write(&p.recent_hidden, format!("{stale}\n{game}\n{other}\n")).expect("recent");

        launch(&p, &tweaks).expect("launch");

        let dir = root.join("App/Tweaks");
        assert_eq!(
            fs::read_to_string(&p.cmd_to_run).expect("cmd"),
            format!(
                "cd {}; chmod a+x ./launch.sh; \
                 LD_PRELOAD=/mnt/SDCARD/miyoo/app/../lib/libpadsp.so ./launch.sh\n",
                dir.display()
            )
        );
        assert!(p.quick_switch.as_ref().unwrap().exists());
        let recent = fs::read_to_string(&p.recent_hidden).expect("recent");
        let lines: Vec<_> = recent.lines().collect();
        assert_eq!(lines.len(), 3);
        let first: Value = serde_json::from_str(lines[0]).expect("json");
        assert_eq!(first, stale);
        assert_eq!(lines[1..], [game, other]);
    }
}
