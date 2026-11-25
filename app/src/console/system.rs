//! The system values on the Miyoo: volume, mute, background music, audio
//! fix, brightness, display colours, sleep timer and Wi-Fi.
//!
//! Kiln keeps them in its own `settings.json` ([`Values`]) and reads them
//! only from there. The firmware's keymon and MainUI keep their own copy in
//! `system.json`, and keymon changes the volume and the brightness with
//! its keys. Kiln pushes each change to that copy ([`push`]) so the keys
//! and the firmware start from Kiln's value, but never reads the copy back.
//! The only read is [`Values::import`], once, when `settings.json` has no
//! values yet.
//!
//! On Onion, keymon, the network script and MainUI read `system.json`, so
//! a push keeps their keys and format. Keys Kiln does not know survive a
//! push. After a push the file is copied to the per-device copy that
//! `runtime.sh` restores at boot, and `/tmp/settings_changed` tells keymon
//! to reload it. The stock keymon reads the file only at boot, and Kiln
//! also writes its shared memory (`os::miyoo::keymon`).

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The keys of `system.json` that [`Values`] holds.
pub const KEYS: &[&str] = &[
    "vol",
    "mute",
    "bgmvol",
    "audiofix",
    "brightness",
    "lumination",
    "hue",
    "saturation",
    "contrast",
    "hibernate",
    "wifi",
];

/// Kiln's system values, under `system` in `settings.json`. Each field
/// has the scale of its `system.json` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Values {
    /// 0 to 20.
    pub volume: i64,
    pub mute: bool,
    /// MainUI's background music, 0 to 20.
    pub bgm_volume: i64,
    pub audio_fix: bool,
    /// 0 to 10.
    pub brightness: i64,
    /// The display colours, 0 to 20.
    pub lumination: i64,
    pub hue: i64,
    pub saturation: i64,
    pub contrast: i64,
    /// Minutes before the console sleeps, 0 for never.
    pub sleep: i64,
    pub wifi: bool,
}

/// MainUI's defaults, from Onion's `src/common/system/settings.h`. Wi-Fi
/// starts off.
impl Default for Values {
    fn default() -> Self {
        Self {
            volume: 20,
            mute: false,
            bgm_volume: 20,
            audio_fix: true,
            brightness: 7,
            lumination: 7,
            hue: 10,
            saturation: 10,
            contrast: 10,
            sleep: 5,
            wifi: false,
        }
    }
}

impl Values {
    /// The value of a `system.json` key, 0 or 1 for a switch. A key that
    /// [`KEYS`] lacks reads 0.
    pub fn get(&self, key: &str) -> i64 {
        match key {
            "vol" => self.volume,
            "mute" => i64::from(self.mute),
            "bgmvol" => self.bgm_volume,
            "audiofix" => i64::from(self.audio_fix),
            "brightness" => self.brightness,
            "lumination" => self.lumination,
            "hue" => self.hue,
            "saturation" => self.saturation,
            "contrast" => self.contrast,
            "hibernate" => self.sleep,
            "wifi" => i64::from(self.wifi),
            _ => 0,
        }
    }

    /// Sets the value of a `system.json` key. Returns whether it changed.
    pub fn set(&mut self, key: &str, value: i64) -> bool {
        let field = match key {
            "vol" => &mut self.volume,
            "bgmvol" => &mut self.bgm_volume,
            "brightness" => &mut self.brightness,
            "lumination" => &mut self.lumination,
            "hue" => &mut self.hue,
            "saturation" => &mut self.saturation,
            "contrast" => &mut self.contrast,
            "hibernate" => &mut self.sleep,
            _ => {
                let flag = match key {
                    "mute" => &mut self.mute,
                    "audiofix" => &mut self.audio_fix,
                    "wifi" => &mut self.wifi,
                    _ => return false,
                };
                let on = value != 0;
                let changed = *flag != on;
                *flag = on;
                return changed;
            }
        };
        let changed = *field != value;
        *field = value;
        changed
    }

    /// Back to the defaults, except Wi-Fi.
    pub fn reset(&mut self) {
        *self = Self {
            wifi: self.wifi,
            ..Self::default()
        };
    }

    /// The values and the language that `system.json` has now, for a
    /// `settings.json` that has none yet. A missing or broken file gives
    /// the defaults and no language. On Onion keymon ignores the `mute`
    /// key and follows its flag file, so `mute_flag` decides there.
    pub fn import(paths: &SystemPaths, mute_flag: Option<&Path>) -> (Self, Option<String>) {
        let mut values = Self::default();
        if let Some(flag) = mute_flag {
            values.mute = flag.exists();
        }
        let Some(map) = read(paths) else {
            return (values, None);
        };
        for key in KEYS {
            if *key == "mute" && mute_flag.is_some() {
                continue;
            }
            if let Some(v) = map.get(*key).and_then(Value::as_i64) {
                values.set(key, v);
            }
        }
        let language = map
            .get("language")
            .and_then(Value::as_str)
            .map(str::to_owned);
        (values, language)
    }
}

#[derive(Debug, Clone)]
pub struct SystemPaths {
    pub file: PathBuf,
    /// `.tmp_update/config/system/<serial>.json`, if the serial is known.
    pub device_copy: Option<PathBuf>,
    /// Touched after a push, for keymon.
    pub changed_flag: PathBuf,
}

fn read(paths: &SystemPaths) -> Option<Map<String, Value>> {
    let text = fs::read_to_string(&paths.file).ok()?;
    match first_value(&text)? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Writes these keys of `values` over `system.json` as it is now, through
/// a temporary file and a rename, then updates the per-device copy and the
/// keymon flag. A missing or broken file starts empty.
pub fn push(paths: &SystemPaths, values: &Values, keys: &[&str]) -> io::Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let mut map = read(paths).unwrap_or_default();
    for key in keys {
        map.insert((*key).to_owned(), Value::from(values.get(key)));
    }
    let text = to_mainui_json(&map);
    let file = &paths.file;
    let tmp = file.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, file)?;
    if let Some(copy) = &paths.device_copy {
        if let Some(dir) = copy.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut f = fs::File::create(copy)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    fs::File::create(&paths.changed_flag)?;
    Ok(())
}

/// The first JSON value of the text, as cJSON reads it: whatever follows
/// it is ignored. The stock firmware sometimes leaves the end of a longer
/// old file after the closing brace, and its programs still read the
/// file.
fn first_value(text: &str) -> Option<Value> {
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .next()?
        .ok()
}

/// Formats a flat object the way Onion's cJSON code writes system.json: one
/// key per line, a tab before the key and another after the colon.
/// `runtime.sh` edits the `vol` line with sed and relies on this layout.
pub fn to_mainui_json(map: &Map<String, Value>) -> String {
    let mut out = String::from("{\n");
    let mut first = true;
    for (k, v) in map {
        if !first {
            out.push_str(",\n");
        }
        first = false;
        let key = Value::from(k.as_str()).to_string();
        let _ = write!(out, "\t{key}:\t{v}");
    }
    out.push_str("\n}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(dir: &std::path::Path) -> SystemPaths {
        SystemPaths {
            file: dir.join("system.json"),
            device_copy: Some(dir.join("config/system/ABC.json")),
            changed_flag: dir.join("settings_changed"),
        }
    }

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SAMPLE: &str = "{\n\t\"vol\":\t2,\n\t\"keymap\":\t\"L2,L,R2,R,X,A,B,Y\",\n\t\"mute\":\t0,\n\t\"theme\":\t\"/mnt/SDCARD/Themes/NanoSwitch Dark by Amdy/\",\n\t\"custom\":\t[1, 2],\n\t\"wifi\":\t1\n}";

    #[test]
    fn push_keeps_order_and_unknown_keys() {
        let dir = tempdir("order");
        let p = paths(&dir);
        fs::write(&p.file, SAMPLE).unwrap();
        let values = Values {
            volume: 5,
            wifi: false,
            ..Values::default()
        };
        push(&p, &values, &["vol"]).unwrap();
        let text = fs::read_to_string(&p.file).unwrap();
        assert_eq!(
            text,
            "{\n\t\"vol\":\t5,\n\t\"keymap\":\t\"L2,L,R2,R,X,A,B,Y\",\n\t\"mute\":\t0,\n\t\"theme\":\t\"/mnt/SDCARD/Themes/NanoSwitch Dark by Amdy/\",\n\t\"custom\":\t[1,2],\n\t\"wifi\":\t1\n}"
        );
        assert_eq!(fs::read_to_string(p.device_copy.unwrap()).unwrap(), text);
        assert!(p.changed_flag.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn push_writes_over_what_keymon_wrote() {
        let dir = tempdir("keymon");
        let p = paths(&dir);
        // keymon changed the volume and left the end of an old file.
        fs::write(&p.file, "{\n\t\"vol\":\t9\n}\t\"wifi\":\t1\n}").unwrap();
        let values = Values {
            brightness: 3,
            ..Values::default()
        };
        push(&p, &values, &["brightness"]).unwrap();
        assert_eq!(
            fs::read_to_string(&p.file).unwrap(),
            "{\n\t\"vol\":\t9,\n\t\"brightness\":\t3\n}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imports_the_file_once() {
        let dir = tempdir("import");
        let p = paths(&dir);
        assert_eq!(Values::import(&p, None), (Values::default(), None));
        fs::write(
            &p.file,
            "{\n\t\"vol\":\t13,\n\t\"hibernate\":\t0,\n\t\"wifi\":\t1,\n\t\"language\":\t\"it.lang\"\n}\t\"x\":\t1\n}",
        )
        .unwrap();
        let (values, language) = Values::import(&p, None);
        assert_eq!(values.volume, 13);
        assert_eq!(values.sleep, 0);
        assert!(values.wifi);
        assert_eq!(values.brightness, 7);
        assert_eq!(language.as_deref(), Some("it.lang"));
        // On Onion the flag file decides, not the key.
        fs::write(&p.file, "{\n\t\"mute\":\t1\n}").unwrap();
        let flag = dir.join(".muteVolume");
        assert!(!Values::import(&p, Some(&flag)).0.mute);
        assert!(Values::import(&p, None).0.mute);
        fs::write(&flag, "").unwrap();
        fs::write(&p.file, "{\n\t\"mute\":\t0\n}").unwrap();
        assert!(Values::import(&p, Some(&flag)).0.mute);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keys_round_trip() {
        let mut v = Values::default();
        for (i, key) in KEYS.iter().enumerate() {
            let n = if v.get(key) == 0 { 1 } else { 0 };
            assert!(v.set(key, n), "{key}");
            assert_eq!(v.get(key), n, "{key} {i}");
            assert!(!v.set(key, n));
        }
        assert!(!v.set("theme", 1));
    }

    #[test]
    fn reset_keeps_wifi() {
        let mut v = Values {
            brightness: 3,
            wifi: true,
            ..Values::default()
        };
        v.reset();
        assert_eq!(v.brightness, 7);
        assert!(v.wifi);
    }
}
