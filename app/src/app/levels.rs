//! Volume and brightness on a console without `system.json`
//! (`CAPS.levels`). Settings has a slider for each, and the keys change
//! them as in the stock frontend. VOL+ and VOL- change the volume, and
//! the same keys with MENU held change the brightness. The hardware side
//! is in [`crate::os::rg35xxsp::levels`]. Kiln saves the levels in
//! `settings.json`.

use kiln_slintui::{KeyState, keys};

use super::{App, Level};
use crate::os::rg35xxsp::levels::{self, Levels};
use crate::settings::Change;

const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;

impl App {
    /// Applies the saved levels after a boot and keeps what the hardware
    /// is at.
    pub(super) fn init_levels(&mut self) {
        let saved = self.finder.prefs().saved_levels();
        let now = levels::start(saved);
        if now != saved {
            self.finder.apply_setting(Change::Levels(now));
        }
    }

    /// Reads the levels again when Settings opens, because
    /// `portsCtrl.dge` may have changed them with the keys.
    pub(super) fn refresh_levels(&mut self) {
        match levels::current() {
            Ok(now) => {
                if self.finder.prefs().saved_levels() != Some(now) {
                    self.finder.stage_setting(Change::Levels(Some(now)));
                    self.changed();
                }
            }
            Err(e) => tracing::warn!("reading volume and brightness: {e}"),
        }
    }

    /// The level of a slider, or `None` for one this console lacks.
    pub(super) fn firmware_level(&self, level: Level) -> Option<i64> {
        let l = self.finder.prefs().saved_levels()?;
        match level {
            Level::Volume => Some(l.volume),
            Level::Brightness => Some(l.brightness),
            _ => None,
        }
    }

    /// Moves the volume or the brightness by `delta` levels and applies
    /// it. Returns the new level, `None` when it did not change.
    pub(super) fn step_level(&mut self, level: Level, delta: i64) -> Option<i64> {
        let mut l = self.finder.prefs().saved_levels().unwrap_or(Levels {
            volume: 0,
            brightness: 0,
        });
        let (value, max) = match level {
            Level::Volume => (&mut l.volume, levels::MAX_VOLUME),
            Level::Brightness => (&mut l.brightness, levels::MAX_BRIGHTNESS),
            _ => return None,
        };
        let v = (*value + delta).clamp(0, max);
        if v == *value && self.finder.prefs().saved_levels().is_some() {
            return None;
        }
        *value = v;
        let r = match level {
            Level::Volume => levels::set_volume(v),
            _ => levels::set_brightness(v),
        };
        if let Err(e) = r {
            tracing::warn!("{level:?}: {e}");
        }
        self.finder.stage_setting(Change::Levels(Some(l)));
        self.changed();
        Some(v)
    }

    /// Handles VOL+ and VOL-, and MENU held with them. Returns true when
    /// the key was one of these.
    pub(super) fn level_key(&mut self, code: u16, state: KeyState) -> bool {
        if code == keys::MENU {
            self.menu_held = state != KeyState::Released;
            return false;
        }
        let delta = match code {
            KEY_VOLUMEUP => 1,
            KEY_VOLUMEDOWN => -1,
            _ => return false,
        };
        if state == KeyState::Released || levels::keys_taken() {
            return true;
        }
        let level = if self.menu_held {
            Level::Brightness
        } else {
            Level::Volume
        };
        if let Some(v) = self.step_level(level, delta) {
            let max = level.max();
            self.toast(match level {
                Level::Volume => tr!("Volume {v}/{max}", v, max),
                _ => tr!("Brightness {v}/{max}", v, max),
            });
            self.rebuild();
        }
        true
    }
}
