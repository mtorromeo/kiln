//! The system values of Settings on the Miyoo: volume, display, sleep
//! timer and Wi-Fi. Kiln reads them only from `settings.json`
//! ([`crate::console::system::Values`]) and pushes each change to the firmware's
//! keymon: its shared memory on the stock firmware, right away, and
//! `system.json` at the next save.

use super::{App, Level, SystemSettings};
use crate::console::system::{self, KEYS, Values};
use crate::os::CAPS;
use crate::settings::Change;

/// Exists once Kiln has applied its values after a boot. The firmware
/// applies its own `system.json` at boot, and the keys may change the
/// volume or the brightness later, so Kiln applies its values only at its
/// first start.
const APPLIED: &str = "/tmp/kiln_system_applied";

impl App {
    /// The value of a `system.json` key, from `settings.json`.
    pub(super) fn value(&self, key: &str) -> i64 {
        self.finder.prefs().system_values().get(key)
    }

    /// Sets the value of a `system.json` key. A change goes to the stock
    /// keymon at once and to `system.json` at the next save. Returns
    /// whether the value changed.
    pub(super) fn set_value(&mut self, key: &'static str, value: i64) -> bool {
        if self.finder.prefs().system_values().get(key) == value {
            return false;
        }
        self.finder
            .stage_setting(Change::SystemValue { key, value });
        if !self.pushed.contains(&key) {
            self.pushed.push(key);
        }
        self.tell_keymon(key);
        true
    }

    /// The language's file name, `en.lang` for English.
    pub(super) fn language_file(&self) -> String {
        if self.finder.prefs().language_file().is_empty() {
            "en.lang".to_owned()
        } else {
            self.finder.prefs().language_file().to_owned()
        }
    }

    /// Takes the values of `system.json` at Kiln's first start on a
    /// console, and applies Kiln's values at its first start after a
    /// boot.
    pub(super) fn init_system(&mut self) {
        if CAPS.system_settings == SystemSettings::None {
            return;
        }
        if !self.finder.prefs().system_imported() {
            let mute_flag = (CAPS.system_settings == SystemSettings::Onion)
                .then_some(self.paths.mute_flag.as_path());
            let (values, language) = Values::import(&self.paths.system, mute_flag);
            tracing::info!(?values, "system values taken from system.json");
            // Onion's language was Kiln's until Kiln kept its own.
            let keep_language = CAPS.system_settings == SystemSettings::Onion
                && self.finder.prefs().language_file().is_empty();
            self.finder.stage_setting(Change::ImportSystem(values));
            if let Some(language) = language.filter(|_| keep_language) {
                self.finder.stage_setting(Change::Language(language));
            }
            self.finder.save_settings();
        } else if !std::path::Path::new(APPLIED).exists() {
            self.apply_system();
        }
        if let Err(e) = std::fs::File::create(APPLIED) {
            tracing::warn!("{APPLIED}: {e}");
        }
    }

    /// Applies every value to the hardware and pushes it to the firmware,
    /// except Wi-Fi, which the `net` thread starts.
    fn apply_system(&mut self) {
        let keys: Vec<&'static str> = KEYS.iter().copied().filter(|k| *k != "wifi").collect();
        for key in &keys {
            self.tell_keymon(key);
        }
        for key in keys {
            if !self.pushed.contains(&key) {
                self.pushed.push(key);
            }
        }
        let mute = self.muted();
        self.set_mute_flag(mute);
        self.apply_volume();
        self.apply_level(Level::Brightness);
        self.apply_colors();
        self.apply_audio_fix();
        self.push_system();
    }

    /// Puts the values back to their defaults, except Wi-Fi, and applies
    /// them.
    pub(super) fn reset_system(&mut self) {
        self.finder.stage_setting(Change::ResetSystem);
        self.apply_system();
    }

    /// Writes the keys changed since the last push to `system.json`.
    pub(super) fn push_system(&mut self) {
        if CAPS.system_settings == SystemSettings::None || self.pushed.is_empty() {
            return;
        }
        let values = self.finder.prefs().system_values();
        match system::push(&self.paths.system, &values, &self.pushed) {
            Ok(()) => self.pushed.clear(),
            Err(e) => tracing::warn!("{}: {e}", self.paths.system.file.display()),
        }
    }

    /// Copies a value to the stock keymon's shared memory, which its keys
    /// work from (`os::miyoo::keymon`). Onion's keymon reads `system.json`
    /// again after a push.
    fn tell_keymon(&self, key: &str) {
        #[cfg(feature = "miyoo")]
        if CAPS.system_settings == SystemSettings::Stock
            && let Err(e) = crate::os::miyoo::keymon::set(key, self.value(key))
        {
            tracing::warn!("keymon's {key}: {e}");
        }
        #[cfg(not(feature = "miyoo"))]
        let _ = key;
    }

    /// Audio fix on the stock firmware lets its audioserver run, as
    /// MainUI does it. Onion reads the key from `system.json`.
    pub(super) fn apply_audio_fix(&self) {
        #[cfg(feature = "miyoo")]
        if CAPS.system_settings == SystemSettings::Stock
            && let Err(e) = crate::os::miyoo::stock::set_audio_fix(self.value("audiofix") != 0)
        {
            tracing::warn!("audio fix: {e}");
        }
    }
}
