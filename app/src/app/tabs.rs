//! The tabs of a page. L1 and R1 go to the previous and the next tab; the
//! strip under the title bar shows them all.
//!
//! Settings has a tab per section. A tab that would have no rows on this
//! console is left out. A ROM folder has a tab for its games on the SD
//! card, one for the games to download when it has sources, and one for
//! its settings.

use crate::finder::lists;
use crate::finder::model::names::Query;
use crate::os::{CAPS, SystemSettings, WifiControl};

use super::{Action, App, Frame, Item, Kind, Level, Page};

/// A tab of a ROM folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FolderTab {
    /// Its games on the SD card.
    OnSd,
    /// The games to download.
    ToDownload,
    /// Its systems and emulator.
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    /// Audio, display and network, each under its own header.
    Device,
    Interface,
    /// The network services, on Onion only.
    Services,
    System,
    Downloads,
    Sync,
}

impl Tab {
    const ALL: [Tab; 6] = [
        Tab::Device,
        Tab::Interface,
        Tab::Services,
        Tab::System,
        Tab::Downloads,
        Tab::Sync,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Tab::Device => tr!("Device"),
            Tab::Interface => tr!("Interface"),
            Tab::Services => tr!("Services"),
            Tab::System => tr!("System"),
            Tab::Downloads => tr!("Downloads"),
            Tab::Sync => tr!("Save sync"),
        }
    }

    /// Whether the tab has rows on this console.
    fn shown(self) -> bool {
        match self {
            Tab::Device => {
                CAPS.system_settings != SystemSettings::None
                    || levels()
                    || CAPS.wifi != WifiControl::None
            }
            Tab::Services => CAPS.services,
            Tab::Interface | Tab::System | Tab::Downloads => true,
            Tab::Sync => CAPS.save_sync,
        }
    }
}

/// The RG35XXSP's own volume and brightness.
fn levels() -> bool {
    #[cfg(feature = "rg35xxsp")]
    return CAPS.levels;
    #[cfg(not(feature = "rg35xxsp"))]
    false
}

/// The tabs of Settings on this console, in order.
pub(super) fn tabs() -> Vec<Tab> {
    Tab::ALL.into_iter().filter(|t| t.shown()).collect()
}

/// The tab after `current` of `count` tabs, or the one before it, going
/// round at both ends.
pub(super) fn step(current: usize, count: usize, forward: bool) -> usize {
    match count {
        0 => 0,
        n if forward => (current + 1) % n,
        n => (current + n - 1) % n,
    }
}

impl App {
    /// The tabs of a ROM folder's frame: none on any other page. The games
    /// to download have a tab when the folder has sources.
    pub(super) fn folder_tabs(&self, frame: &Frame) -> Vec<FolderTab> {
        if !matches!(frame.page, Page::Folder { .. }) {
            return Vec::new();
        }
        let mut tabs = vec![FolderTab::OnSd];
        if self.frame_system(frame).is_some() {
            tabs.push(FolderTab::ToDownload);
        }
        tabs.push(FolderTab::Settings);
        tabs
    }

    /// The open tab of a ROM folder. `None` on any other page.
    pub(super) fn folder_tab(&self, frame: &Frame) -> Option<FolderTab> {
        let tabs = self.folder_tabs(frame);
        tabs.get(frame.tab.min(tabs.len().saturating_sub(1)))
            .copied()
    }

    /// The games to download shown as rows after the page's items: only on
    /// a folder's tab of the games to download, and on the pages without
    /// tabs.
    pub(super) fn remote_rows(&self, frame: &Frame) -> usize {
        match self.folder_tab(frame) {
            None | Some(FolderTab::ToDownload) => frame.remote.len(),
            Some(_) => 0,
        }
    }

    /// The labels of the top page's tabs and the open one. No labels on a
    /// page without tabs.
    pub(super) fn page_tabs(&self) -> (Vec<String>, usize) {
        let Some(frame) = self.stack.last() else {
            return (Vec::new(), 0);
        };
        if frame.page == Page::Settings {
            let tabs = tabs().iter().map(|t| t.label().to_owned()).collect();
            return (tabs, frame.tab);
        }
        let tabs = self.folder_tabs(frame);
        if tabs.is_empty() {
            return (Vec::new(), 0);
        }
        let query = Query::new(&frame.query);
        let mut norm = String::new();
        let on_sd = frame
            .entries
            .iter()
            .filter(|e| lists::matches(&query, e.title(), &mut norm))
            .count();
        // The count of games to download is known once the index is read.
        let to_download = if self.frame_index_loaded(frame) {
            format!("{} ({})", tr!("To download"), frame.remote.len())
        } else {
            tr!("To download").to_owned()
        };
        let labels = tabs
            .iter()
            .map(|t| match t {
                FolderTab::OnSd => format!("{} ({on_sd})", tr!("On SD")),
                FolderTab::ToDownload => to_download.clone(),
                FolderTab::Settings => tr!("Settings").to_owned(),
            })
            .collect();
        (labels, frame.tab.min(tabs.len() - 1))
    }

    /// Opens a system's folder on the games to download when it has no
    /// game on the SD card.
    pub(super) fn open_folder_tab(&mut self) {
        let Some(frame) = self.stack.last() else {
            return;
        };
        let empty = !frame
            .entries
            .iter()
            .any(|e| matches!(e, crate::library::games::Entry::Game { .. }));
        if let Some(i) = self
            .folder_tabs(frame)
            .iter()
            .position(|t| *t == FolderTab::ToDownload)
            && empty
            && let Some(frame) = self.stack.last_mut()
        {
            frame.tab = i;
        }
    }

    /// The tab of the Settings frame on top.
    pub(super) fn settings_tab(&self) -> Tab {
        let tabs = tabs();
        let i = self.stack.last().map_or(0, |f| f.tab);
        tabs.get(i).or(tabs.first()).copied().unwrap_or(Tab::System)
    }

    /// L1 and R1 on a page with tabs: the first row of the previous or
    /// next tab.
    pub(super) fn switch_tab(&mut self, forward: bool) {
        let (tabs, current) = self.page_tabs();
        if let Some(frame) = self.stack.last_mut() {
            frame.tab = step(current, tabs.len(), forward);
            frame.selected = 0;
            frame.scroll = 0;
        }
        // The rows are another tab's: nothing to follow.
        self.built_for = None;
        self.rebuild();
    }

    /// Opens Settings on the System tab when an update waits there, so the
    /// badge of Home leads to it.
    pub(super) fn open_settings_tab(&mut self) {
        if self.updates.available().is_none() {
            return;
        }
        if let Some(i) = tabs().iter().position(|t| *t == Tab::System)
            && let Some(frame) = self.stack.last_mut()
        {
            frame.tab = i;
        }
    }

    pub(super) fn settings_items(&self) -> Vec<Item> {
        let mut items = match self.settings_tab() {
            Tab::Device => return self.device_items(),
            Tab::Services => self.service_items(self.wifi_on()),
            Tab::Interface => self.interface_items(),
            Tab::System => self.system_items(),
            Tab::Downloads => self.download_settings_items(),
            Tab::Sync => self.sync_items(),
        };
        // The strip already names the tab.
        if items.first().is_some_and(|it| it.kind == Kind::Header) {
            items.remove(0);
        }
        items
    }

    /// Audio, display and network. Each section has a header, and only the
    /// sections with rows on this console.
    fn device_items(&self) -> Vec<Item> {
        let mut items = self.audio_items();
        items.extend(self.display_items());
        items.extend(self.network_items());
        items
    }

    fn audio_items(&self) -> Vec<Item> {
        let mut items = vec![
            Item::header(tr!("Audio")),
            self.slider(tr!("Volume"), Level::Volume),
        ];
        if !levels() {
            items.push(Item::toggle(
                tr!("Audio fix"),
                self.value("audiofix") != 0,
                Action::AudioFix,
            ));
        }
        items
    }

    fn display_items(&self) -> Vec<Item> {
        let mut items = vec![
            Item::header(tr!("Display")),
            self.slider(tr!("Brightness"), Level::Brightness),
        ];
        if !levels() {
            items.extend([
                self.slider(tr!("Luminance"), Level::Lumination),
                self.slider(tr!("Hue"), Level::Hue),
                self.slider(tr!("Saturation"), Level::Saturation),
                self.slider(tr!("Contrast"), Level::Contrast),
            ]);
        }
        items
    }

    fn interface_items(&self) -> Vec<Item> {
        let s = self.settings();
        let mut items = vec![
            Item::new(
                Kind::Choice,
                tr!("Image beside the list"),
                Action::ImageBeside,
            )
            .value(s.beside_image().label()),
            Item::new(
                Kind::Choice,
                tr!("Background image"),
                Action::ImageBackground,
            )
            .value(s.background_image().label()),
            Item::toggle(
                tr!("Network name in title bar"),
                s.shows_network_name(),
                Action::ShowNetwork,
            ),
            Item::toggle(
                tr!("Systems with games first"),
                s.lists_games_first(),
                Action::GamesFirst,
            ),
            Item::new(Kind::Choice, tr!("Battery"), Action::BatteryStyle)
                .value(s.battery_style().label()),
            Item::new(Kind::Choice, tr!("Theme"), Action::Theme).value(s.current_theme().label()),
            Item::new(Kind::Choice, tr!("Accent colour"), Action::Accent)
                .value(s.current_accent().label()),
            Item::new(Kind::Choice, tr!("Font size"), Action::FontSize)
                .value(s.current_font_size().label()),
        ];
        if CAPS.home_toggle {
            items.push(Item::toggle(
                tr!("Kiln as main interface"),
                crate::app::home::enabled(&self.paths),
                Action::MainInterface,
            ));
        }
        items
    }

    fn network_items(&self) -> Vec<Item> {
        let wifi_on = self.wifi_on();
        let mut items = Vec::new();
        if CAPS.wifi != WifiControl::None {
            let network = if !wifi_on {
                tr!("Off").to_owned()
            } else if self.status.wifi.connected() {
                self.status.wifi.ssid.clone()
            } else {
                tr!("Not connected").to_owned()
            };
            items.push(Item::header(tr!("Network")));
            items.push(Item::link(tr!("Wi-Fi"), Action::Open(Page::Wifi)).value(network));
        }
        if CAPS.wifi == WifiControl::Onion {
            items.push(
                Item::toggle(tr!("Hotspot"), self.status.hotspot, Action::Hotspot).dim(!wifi_on),
            );
        }
        items
    }

    fn system_items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        if CAPS.system_settings != SystemSettings::None {
            let sleep = match self.value("hibernate") {
                0 => tr!("Off").to_owned(),
                n => trn!("{n} min", "{n} min", n),
            };
            items
                .push(Item::new(Kind::Choice, tr!("Sleep timer"), Action::SleepTimer).value(sleep));
        }
        let language = self.settings().language_file();
        let language = self
            .languages
            .iter()
            .find(|l| l.file == *language || (language.is_empty() && l.file == "en.lang"))
            .map_or(language.trim_end_matches(".lang").to_owned(), |l| {
                l.name.clone()
            });
        items.push(Item::link(tr!("Language"), Action::Open(Page::Language)).value(language));
        if CAPS.time_zone {
            items.push(self.time_zone_item());
        }
        if CAPS.system_settings != SystemSettings::None {
            items.push(Item::link(tr!("Reset settings"), Action::Reset));
        }
        items.push(Item::link(tr!("About device"), Action::Open(Page::About)));
        items.extend(self.update_items());
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_goes_round() {
        assert_eq!(step(0, 6, true), 1);
        assert_eq!(step(5, 6, true), 0);
        assert_eq!(step(0, 6, false), 5);
        assert_eq!(step(3, 6, false), 2);
        assert_eq!(step(0, 1, true), 0);
        assert_eq!(step(0, 0, false), 0);
    }

    #[test]
    fn tabs_keep_their_order() {
        let tabs = tabs();
        assert!(tabs.contains(&Tab::System));
        let order: Vec<usize> = tabs
            .iter()
            .map(|t| Tab::ALL.iter().position(|a| a == t).unwrap_or(usize::MAX))
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]));
    }
}
