//! User settings, persisted in `settings.json` next to the binary: the
//! download settings and the interface settings.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::finder::install::thumbs::ArtKind;
use crate::finder::model::names::{Category, Flags};
use crate::fsutil::write_atomic;

/// The image type that one place of the game lists shows, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageChoice {
    None,
    Boxart,
    Snap,
    Title,
}

impl ImageChoice {
    const ALL: [ImageChoice; 4] = [
        ImageChoice::None,
        ImageChoice::Boxart,
        ImageChoice::Snap,
        ImageChoice::Title,
    ];

    pub fn kind(self) -> Option<ArtKind> {
        match self {
            ImageChoice::None => None,
            ImageChoice::Boxart => Some(ArtKind::Boxart),
            ImageChoice::Snap => Some(ArtKind::Snap),
            ImageChoice::Title => Some(ArtKind::Title),
        }
    }

    pub fn label(self) -> &'static str {
        match self.kind() {
            None => tr!("None"),
            Some(kind) => kind.label(),
        }
    }

    /// The next choice, or the previous one, wrapping around.
    pub fn step(self, forward: bool) -> ImageChoice {
        let n = Self::ALL.len();
        let i = Self::ALL.iter().position(|&c| c == self).unwrap_or(0);
        Self::ALL[if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        }]
    }
}

/// How the title bar shows the battery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatteryStyle {
    /// The icon alone.
    Icon,
    /// The percentage, then the icon.
    #[default]
    PercentAndIcon,
    /// The percentage written inside a larger icon.
    PercentInIcon,
}

impl BatteryStyle {
    pub const ALL: [BatteryStyle; 3] = [
        BatteryStyle::Icon,
        BatteryStyle::PercentAndIcon,
        BatteryStyle::PercentInIcon,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BatteryStyle::Icon => tr!("Icon"),
            BatteryStyle::PercentAndIcon => tr!("Percentage and icon"),
            BatteryStyle::PercentInIcon => tr!("Percentage in icon"),
        }
    }

    /// The next style in [`BatteryStyle::ALL`], or the previous one, wrapping
    /// around.
    pub fn step(self, forward: bool) -> BatteryStyle {
        let all = BatteryStyle::ALL;
        let i = all.iter().position(|&b| b == self).unwrap_or(0);
        let n = all.len();
        all[if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        }]
    }
}

/// The colours of the interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Theme::Dark => tr!("Dark"),
            Theme::Light => tr!("Light"),
        }
    }

    /// The other theme.
    pub fn toggled(self) -> Theme {
        match self {
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::Dark,
        }
    }
}

/// The colour of the selection, the pills and the icons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Accent {
    #[default]
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
    Red,
}

impl Accent {
    pub const ALL: [Accent; 8] = [
        Accent::Orange,
        Accent::Yellow,
        Accent::Green,
        Accent::Teal,
        Accent::Blue,
        Accent::Purple,
        Accent::Pink,
        Accent::Red,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Orange => tr!("Orange"),
            Accent::Yellow => tr!("Yellow"),
            Accent::Green => tr!("Green"),
            Accent::Teal => tr!("Teal"),
            Accent::Blue => tr!("Blue"),
            Accent::Purple => tr!("Purple"),
            Accent::Pink => tr!("Pink"),
            Accent::Red => tr!("Red"),
        }
    }

    /// The colour as `0xRRGGBB`.
    pub fn rgb(self) -> u32 {
        match self {
            Accent::Orange => 0xf08a4b,
            Accent::Yellow => 0xe6b422,
            Accent::Green => 0x4cc38a,
            Accent::Teal => 0x2bb5b0,
            Accent::Blue => 0x4a90e2,
            Accent::Purple => 0xa970ff,
            Accent::Pink => 0xec6fa9,
            Accent::Red => 0xe5534b,
        }
    }

    /// The next colour in [`Accent::ALL`], or the previous one, wrapping
    /// around.
    pub fn step(self, forward: bool) -> Accent {
        let all = Accent::ALL;
        let i = all.iter().position(|&a| a == self).unwrap_or(0);
        let n = all.len();
        all[if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        }]
    }
}

/// The size of the text and of the rows that hold it, on top of the
/// console's own density (`crate::ui_scale::device_scale`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FontSize {
    /// Slightly smaller than Normal, to fit more rows on a small panel.
    Small,
    /// The size of the console: the sizes of the first versions on the
    /// 3.5-inch panels, larger on the 2.8-inch Flip.
    #[default]
    Normal,
    /// Normal, plus 12 %.
    Large,
}

impl FontSize {
    pub const ALL: [FontSize; 3] = [FontSize::Small, FontSize::Normal, FontSize::Large];

    pub fn label(self) -> &'static str {
        match self {
            FontSize::Small => tr!("Small"),
            FontSize::Normal => tr!("Normal"),
            FontSize::Large => tr!("Large"),
        }
    }

    /// The factor on the sizes Kiln is written with, for a console whose
    /// density factor is `device`. Small never goes below 0.85, so the
    /// smallest text of a 3.5-inch panel stays readable.
    pub fn scale(self, device: f32) -> f32 {
        match self {
            FontSize::Small => (device * 0.8).max(0.85),
            FontSize::Normal => device,
            FontSize::Large => device * 1.12,
        }
    }

    /// The next size in [`FontSize::ALL`], or the previous one, wrapping
    /// around.
    pub fn step(self, forward: bool) -> FontSize {
        let all = FontSize::ALL;
        let i = all.iter().position(|&f| f == self).unwrap_or(0);
        let n = all.len();
        all[if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        }]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Games to download in the lists, the queue and the hacks. Off, the
    /// queue is paused; fetching images of the games on the SD card still runs.
    #[serde(default = "yes")]
    downloads: bool,
    /// One row per game in the ROM lists, its versions behind A.
    #[serde(default = "yes")]
    group_variants: bool,
    /// ROM categories the lists leave out until X shows everything.
    #[serde(default = "all_categories")]
    hidden: Vec<Category>,
    /// The image of the selected game in the half of the list away from
    /// the selected row.
    #[serde(default = "boxart")]
    image_beside: ImageChoice,
    /// The image of the selected game that fills the window behind the
    /// list, darkened.
    #[serde(default = "snap")]
    image_background: ImageChoice,
    /// The connected network's name in the title bar.
    #[serde(default = "yes")]
    show_network: bool,
    /// Games lists the systems with games on the SD card before those
    /// without, each part sorted by name.
    #[serde(default = "yes")]
    games_first: bool,
    #[serde(default)]
    battery: BatteryStyle,
    #[serde(default)]
    theme: Theme,
    #[serde(default)]
    accent: Accent,
    #[serde(default)]
    font_size: FontSize,
    /// Kiln looks for a new release by itself, once a day while Wi-Fi is
    /// connected.
    #[serde(default = "yes")]
    update_check: bool,
    /// The main font, in place of `fonts/NotoSans-UI.ttf`: a `.ttf`,
    /// `.otf` or `.ttc`, absolute or relative to `App/Kiln/`. There is no
    /// Settings row for it; main.rs reads it with [`main_font`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    font: Option<PathBuf>,
    /// The selected game to download gets its image from
    /// thumbnails.libretro.com, kept in the cache until it is installed.
    #[serde(default = "yes")]
    remote_art: bool,
    /// The info panel beside the game lists is open (START).
    #[serde(default)]
    info_panel: bool,
    /// The user's ScreenScraper account, for game facts. Empty: the one
    /// set in Onion's Scraper app, if any.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    screenscraper_user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    screenscraper_password: String,
    /// The interface language as a MainUI language file name (`it.lang`).
    /// Empty: English.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    language: String,
    /// The time zone that Settings sets (`crate::os::timezone`), such as
    /// `Europe/Rome`. Empty: not set yet. main.rs reads it with
    /// [`time_zone`] before the rest of Kiln starts.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    time_zone: String,
    /// The volume, display, sleep timer and Wi-Fi values on the Miyoo
    /// (`crate::console::system`). `None` until Kiln first starts there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system: Option<crate::console::system::Values>,
    /// The volume and brightness levels on the RG35XXSP
    /// (`crate::os::rg35xxsp::levels`).
    #[cfg(feature = "rg35xxsp")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    levels: Option<crate::os::rg35xxsp::levels::Levels>,
    /// How many downloads run at once, as the user set it. Read it with
    /// [`Settings::max_downloads`], which applies the console's limit.
    #[serde(default = "default_max_downloads")]
    max_downloads: u32,
    /// The folder of the Sync storage, a WebDAV, SMB, FTP or SFTP URL
    /// ending with `/` and without a password. Empty: no Sync storage.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    sync_url: String,
    /// Whether save sync is on. Off keeps the Sync storage's URL.
    #[serde(default = "yes")]
    save_sync: bool,
    /// The name this console goes by on the Sync storage. Empty until
    /// Kiln makes one ([`Settings::console_name`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    console_name: String,
    /// Whether save sync synchronises Savestates too.
    #[serde(default = "yes")]
    sync_states: bool,
}

/// The number of downloads at once when the user has not chosen one.
const DEFAULT_MAX_DOWNLOADS: u32 = 2;

fn default_max_downloads() -> u32 {
    DEFAULT_MAX_DOWNLOADS
}

fn yes() -> bool {
    true
}

fn boxart() -> ImageChoice {
    ImageChoice::Boxart
}

fn snap() -> ImageChoice {
    ImageChoice::Snap
}

fn all_categories() -> Vec<Category> {
    Category::ALL.to_vec()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            downloads: true,
            group_variants: true,
            hidden: all_categories(),
            image_beside: ImageChoice::Boxart,
            image_background: ImageChoice::Snap,
            show_network: true,
            games_first: true,
            battery: BatteryStyle::default(),
            theme: Theme::default(),
            accent: Accent::default(),
            font_size: FontSize::default(),
            update_check: true,
            font: None,
            remote_art: true,
            info_panel: false,
            screenscraper_user: String::new(),
            screenscraper_password: String::new(),
            language: String::new(),
            time_zone: String::new(),
            system: None,
            #[cfg(feature = "rg35xxsp")]
            levels: None,
            max_downloads: DEFAULT_MAX_DOWNLOADS,
            sync_url: String::new(),
            save_sync: true,
            console_name: String::new(),
            sync_states: true,
        }
    }
}

/// The `font` key of the settings file at `path`, made absolute against
/// `app_dir`. main.rs reads it before the rest of Kiln starts, because the
/// fonts must be registered before the window draws.
pub fn main_font(path: &Path, app_dir: &Path) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct OnlyFont {
        font: Option<PathBuf>,
    }
    let data = fs::read(path).ok()?;
    let font = serde_json::from_slice::<OnlyFont>(&data).ok()?.font?;
    Some(app_dir.join(font))
}

/// The `time_zone` key of the settings file at `path`, empty when it has
/// none.
pub fn time_zone(path: &Path) -> String {
    #[derive(Deserialize)]
    struct OnlyZone {
        #[serde(default)]
        time_zone: String,
    }
    fs::read(path)
        .ok()
        .and_then(|d| serde_json::from_slice::<OnlyZone>(&d).ok())
        .map(|z| z.time_zone)
        .unwrap_or_default()
}

/// `n` within 1 and the most downloads the console runs at once.
pub fn clamp_downloads(n: usize) -> usize {
    n.clamp(1, crate::os::CAPS.max_downloads.max(1))
}

/// Whether Settings shows the number of downloads at once: only while
/// downloads are on, and on a console that runs more than one (`most`,
/// [`crate::os::Caps::max_downloads`]).
pub fn max_downloads_shown(downloads: bool, most: usize) -> bool {
    downloads && most > 1
}

/// A change to a setting. [`Settings::apply`] makes it; the app decides
/// what else the change means (the worker, the language, the clock).
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Downloads(bool),
    MaxDownloads(usize),
    GroupVariants,
    RemoteArt,
    HideCategory(Category),
    BesideImage {
        forward: bool,
    },
    BackgroundImage {
        forward: bool,
    },
    ShowNetwork,
    GamesFirst,
    Battery {
        forward: bool,
    },
    Theme,
    Accent {
        forward: bool,
    },
    FontSize {
        forward: bool,
    },
    UpdateCheck(bool),
    InfoPanel(bool),
    ScreenScraper {
        user: String,
        password: String,
    },
    Language(String),
    TimeZone(String),
    /// Takes the values that `system.json` had at Kiln's first start.
    ImportSystem(crate::console::system::Values),
    /// Sets one `system.json` key, as [`crate::console::system::Values::set`] does.
    SystemValue {
        key: &'static str,
        value: i64,
    },
    ResetSystem,
    #[cfg(feature = "rg35xxsp")]
    Levels(Option<crate::os::rg35xxsp::levels::Levels>),
    /// The Sync storage's URL, empty to turn save sync off.
    SyncStorage(String),
    ConsoleName(String),
    /// Savestates synchronised, or not.
    SyncStates(bool),
    /// Save sync on, or off.
    SaveSync(bool),
}

impl Settings {
    /// Applies `change`. Nothing is saved here.
    pub fn apply(&mut self, change: Change) {
        match change {
            Change::Downloads(on) => self.downloads = on,
            Change::MaxDownloads(n) => self.max_downloads = clamp_downloads(n) as u32,
            Change::GroupVariants => self.group_variants = !self.group_variants,
            Change::RemoteArt => self.remote_art = !self.remote_art,
            Change::HideCategory(c) => self.toggle_hidden(c),
            Change::BesideImage { forward } => {
                self.image_beside = self.image_beside.step(forward);
            }
            Change::BackgroundImage { forward } => {
                self.image_background = self.image_background.step(forward);
            }
            Change::ShowNetwork => self.show_network = !self.show_network,
            Change::GamesFirst => self.games_first = !self.games_first,
            Change::Battery { forward } => self.battery = self.battery.step(forward),
            Change::Theme => self.theme = self.theme.toggled(),
            Change::Accent { forward } => self.accent = self.accent.step(forward),
            Change::FontSize { forward } => self.font_size = self.font_size.step(forward),
            Change::UpdateCheck(on) => self.update_check = on,
            Change::InfoPanel(open) => self.info_panel = open,
            Change::ScreenScraper { user, password } => {
                self.screenscraper_user = user;
                self.screenscraper_password = password;
            }
            Change::Language(file) => self.language = file,
            Change::TimeZone(zone) => self.time_zone = zone,
            Change::ImportSystem(values) => self.system = Some(values),
            Change::SystemValue { key, value } => {
                self.system.get_or_insert_default().set(key, value);
            }
            Change::ResetSystem => self.system.get_or_insert_default().reset(),
            #[cfg(feature = "rg35xxsp")]
            Change::Levels(levels) => self.levels = levels,
            Change::SyncStorage(url) => self.sync_url = url,
            Change::ConsoleName(name) => self.console_name = name,
            Change::SyncStates(on) => self.sync_states = on,
            Change::SaveSync(on) => self.save_sync = on,
        }
    }

    /// Whether games to download are offered: the lists, the queue and
    /// the Search page.
    pub fn downloads_offered(&self) -> bool {
        self.downloads
    }

    /// Whether the selected game to download gets its image.
    pub fn remote_art_wanted(&self) -> bool {
        self.remote_art
    }

    /// Whether the lists show each game's versions as one row.
    pub fn variants_grouped(&self) -> bool {
        self.group_variants
    }

    /// Whether the lists put the systems with games on the SD card first.
    pub fn lists_games_first(&self) -> bool {
        self.games_first
    }

    /// The image type that the place beside the list shows.
    pub fn beside_image(&self) -> ImageChoice {
        self.image_beside
    }

    /// The image type that fills the window behind the list.
    pub fn background_image(&self) -> ImageChoice {
        self.image_background
    }

    /// Whether the title bar shows the connected network's name.
    pub fn shows_network_name(&self) -> bool {
        self.show_network
    }

    pub fn battery_style(&self) -> BatteryStyle {
        self.battery
    }

    /// The colour theme.
    pub fn current_theme(&self) -> Theme {
        self.theme
    }

    /// The accent colour.
    pub fn current_accent(&self) -> Accent {
        self.accent
    }

    /// The text size the user chose.
    pub fn current_font_size(&self) -> FontSize {
        self.font_size
    }

    /// Whether the light theme is on rather than the dark one.
    pub fn light_theme(&self) -> bool {
        self.theme == Theme::Light
    }

    /// The accent colour as 0xRRGGBB.
    pub fn accent_rgb(&self) -> u32 {
        self.accent.rgb()
    }

    pub fn info_panel_open(&self) -> bool {
        self.info_panel
    }

    /// Whether Kiln looks for a new release once a day.
    pub fn update_check_on(&self) -> bool {
        self.update_check
    }

    /// The ScreenScraper user and password set here. An empty user means
    /// that the account of Onion's Scraper app is used, see
    /// [`crate::finder::screenscraper::account`].
    pub fn screenscraper_set(&self) -> (&str, &str) {
        (&self.screenscraper_user, &self.screenscraper_password)
    }

    /// The language's file name, such as `it.lang`. It is empty for English.
    pub fn language_file(&self) -> &str {
        &self.language
    }

    /// The time zone that Settings set. It is empty until Settings sets one.
    pub fn time_zone_name(&self) -> &str {
        &self.time_zone
    }

    /// Whether the Miyoo's system values were taken from `system.json`.
    pub fn system_imported(&self) -> bool {
        self.system.is_some()
    }

    /// The Miyoo's system values, the defaults until they are taken.
    pub fn system_values(&self) -> crate::console::system::Values {
        self.system.unwrap_or_default()
    }

    #[cfg(feature = "rg35xxsp")]
    pub fn saved_levels(&self) -> Option<crate::os::rg35xxsp::levels::Levels> {
        self.levels
    }

    /// How many downloads run at once: the user's number, from 1 to the
    /// most the console allows ([`crate::os::Caps::max_downloads`]).
    pub fn download_slots(&self) -> usize {
        clamp_downloads(self.max_downloads as usize)
    }

    /// The Sync storage's URL, `None` while save sync is off or no Sync
    /// storage is set.
    pub fn sync_storage(&self) -> Option<&str> {
        if !self.save_sync {
            return None;
        }
        Some(self.sync_url.as_str()).filter(|u| !u.is_empty())
    }

    /// Whether save sync is on.
    pub fn save_sync_on(&self) -> bool {
        self.save_sync
    }

    /// The Console name, empty until one is made.
    pub fn console_name(&self) -> &str {
        &self.console_name
    }

    /// Whether save sync synchronises Savestates too.
    pub fn sync_states_on(&self) -> bool {
        self.sync_states
    }

    /// Reads `path`, or gives the defaults without one.
    pub fn load(path: &Path) -> Settings {
        let mut s = match fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|e| {
                warn!("ignoring unreadable {}: {e}", path.display());
                Settings::default()
            }),
            Err(_) => Settings::default(),
        };
        s.normalize();
        s
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }

    /// The image types that the two choices show, each once: the types
    /// the worker fetches.
    pub fn art_kinds(&self) -> Vec<ArtKind> {
        let mut kinds: Vec<ArtKind> = [self.image_beside, self.image_background]
            .into_iter()
            .filter_map(ImageChoice::kind)
            .collect();
        kinds.dedup();
        kinds
    }

    /// Whether the lists leave out `c`.
    pub fn leaves_out(&self, c: Category) -> bool {
        self.hidden.contains(&c)
    }

    /// How many categories the lists leave out.
    pub fn left_out_count(&self) -> usize {
        self.hidden.len()
    }

    /// The flags of the categories that the lists leave out.
    pub fn left_out_flags(&self) -> Flags {
        self.hidden
            .iter()
            .fold(Flags::default(), |f, c| f | c.flag())
    }

    fn toggle_hidden(&mut self, c: Category) {
        if self.leaves_out(c) {
            self.hidden.retain(|&h| h != c);
        } else {
            self.hidden.push(c);
        }
        self.normalize();
    }

    /// Hidden categories once, in [`Category::ALL`] order.
    fn normalize(&mut self) {
        self.hidden = Category::ALL
            .into_iter()
            .filter(|c| self.hidden.contains(c))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("kiln-finder-settings-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("temp dir");
        d
    }

    #[test]
    fn battery_styles_wrap_around() {
        assert_eq!(BatteryStyle::Icon.step(false), BatteryStyle::PercentInIcon);
        assert_eq!(BatteryStyle::PercentInIcon.step(true), BatteryStyle::Icon);
        assert_eq!(BatteryStyle::Icon.step(true), BatteryStyle::PercentAndIcon);
        assert_eq!(Accent::Orange.step(false), Accent::Red);
        assert_eq!(Accent::Red.step(true), Accent::Orange);
    }

    #[test]
    fn font_sizes_wrap_around_and_scale_with_the_console() {
        assert_eq!(FontSize::Small.step(false), FontSize::Large);
        assert_eq!(FontSize::Large.step(true), FontSize::Small);
        assert_eq!(FontSize::Normal.step(true), FontSize::Large);
        // A 3.5-inch panel at 640×480: Normal keeps the sizes Kiln had.
        assert_eq!(FontSize::Normal.scale(1.0), 1.0);
        assert!((FontSize::Small.scale(1.0) - 0.85).abs() < 1e-6);
        assert!((FontSize::Large.scale(1.0) - 1.12).abs() < 1e-6);
        // The Flip's density: Small keeps the old sizes, Large is the largest.
        assert!((FontSize::Small.scale(1.25) - 1.0).abs() < 1e-6);
        assert!((FontSize::Large.scale(1.25) - 1.4).abs() < 1e-6);
        assert!(FontSize::Small.scale(1.0) < FontSize::Normal.scale(1.0));
        assert!(FontSize::Normal.scale(1.0) < FontSize::Large.scale(1.0));
    }

    #[test]
    fn image_choices_wrap_around_and_name_the_types_to_fetch() {
        assert_eq!(ImageChoice::None.step(false), ImageChoice::Title);
        assert_eq!(ImageChoice::Title.step(true), ImageChoice::None);
        assert_eq!(ImageChoice::Boxart.step(true), ImageChoice::Snap);
        let mut s = Settings::default();
        assert_eq!(s.art_kinds(), [ArtKind::Boxart, ArtKind::Snap]);
        s.image_background = ImageChoice::Boxart;
        assert_eq!(s.art_kinds(), [ArtKind::Boxart], "the same type once");
        s.image_beside = ImageChoice::None;
        s.image_background = ImageChoice::None;
        assert!(s.art_kinds().is_empty());
    }

    #[test]
    fn main_font_is_absolute_and_kept_by_saving() {
        let d = temp("font");
        let path = d.join("settings.json");
        let app = Path::new("/mnt/SDCARD/App/Kiln");
        assert_eq!(main_font(&path, app), None, "no settings file");
        fs::write(&path, r#"{"art":[]}"#).expect("write");
        assert_eq!(main_font(&path, app), None, "no font key");

        fs::write(&path, r#"{"art":[],"font":"fonts/Other.ttf"}"#).expect("write");
        assert_eq!(
            main_font(&path, app),
            Some(PathBuf::from("/mnt/SDCARD/App/Kiln/fonts/Other.ttf"))
        );
        // Saving the other settings keeps the key.
        Settings::load(&path).save(&path).expect("saves");
        assert_eq!(
            main_font(&path, app),
            Some(PathBuf::from("/mnt/SDCARD/App/Kiln/fonts/Other.ttf"))
        );

        let theme = "/mnt/SDCARD/Themes/T/Poppins-Regular.ttf";
        fs::write(&path, format!(r#"{{"font":"{theme}"}}"#)).expect("write");
        assert_eq!(main_font(&path, app), Some(PathBuf::from(theme)));
    }

    #[test]
    fn save_sync_off_keeps_the_storage() {
        let mut s = Settings::default();
        s.apply(Change::SyncStorage("webdav://nas/".into()));
        assert_eq!(s.sync_storage(), Some("webdav://nas/"));
        s.apply(Change::SaveSync(false));
        assert_eq!(s.sync_storage(), None);
        assert!(!s.save_sync_on());
        s.apply(Change::SaveSync(true));
        assert_eq!(s.sync_storage(), Some("webdav://nas/"));
    }

    #[test]
    fn max_downloads_stays_within_the_console_limit() {
        let d = temp("downloads");
        let path = d.join("settings.json");
        fs::write(&path, r#"{"art":[]}"#).unwrap();
        let mut s = Settings::load(&path);
        let most = crate::os::CAPS.max_downloads;
        assert_eq!(s.download_slots(), 2.min(most), "the default");
        s.apply(Change::MaxDownloads(99));
        assert_eq!(s.download_slots(), most);
        s.apply(Change::MaxDownloads(0));
        assert_eq!(s.download_slots(), 1);
        s.apply(Change::MaxDownloads(most));
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).download_slots(), most);
        fs::write(&path, r#"{"art":[],"max_downloads":40}"#).unwrap();
        assert_eq!(Settings::load(&path).download_slots(), most);
    }

    #[test]
    fn downloads_at_once_follow_the_console() {
        #[cfg(feature = "rg35xxsp")]
        assert_eq!(
            (clamp_downloads(0), clamp_downloads(3), clamp_downloads(9)),
            (1, 3, 4)
        );
        #[cfg(not(feature = "rg35xxsp"))]
        assert_eq!((clamp_downloads(0), clamp_downloads(3)), (1, 1));
        assert!(max_downloads_shown(true, 4));
        assert!(
            !max_downloads_shown(false, 4),
            "hidden while downloads are off"
        );
        assert!(
            !max_downloads_shown(true, 1),
            "hidden on a console with one"
        );
    }

    #[test]
    fn saved_settings_round_trip_and_are_normalized() {
        let d = temp("save");
        let path = d.join("settings.json");
        let mut s = Settings {
            group_variants: false,
            image_beside: ImageChoice::None,
            image_background: ImageChoice::Title,
            downloads: false,
            show_network: false,
            games_first: false,
            battery: BatteryStyle::PercentInIcon,
            accent: Accent::Teal,
            font_size: FontSize::Large,
            theme: Theme::Light,
            ..Default::default()
        };
        s.apply(Change::HideCategory(Category::Beta));
        s.apply(Change::HideCategory(Category::Unlicensed));
        s.apply(Change::HideCategory(Category::Unlicensed));
        assert!(!s.leaves_out(Category::Beta));
        let others: Vec<_> = Category::ALL
            .into_iter()
            .filter(|&c| c != Category::Beta)
            .collect();
        assert_eq!(s.hidden, others, "kept in Category::ALL order");
        assert!(!s.left_out_flags().intersects(Category::Beta.flag()));
        assert!(s.left_out_flags().intersects(Category::Unlicensed.flag()));
        s.save(&path).expect("saves");
        assert_eq!(Settings::load(&path), s);
        assert_eq!(s.art_kinds(), [ArtKind::Title]);

        // The image settings before the two choices are left out.
        fs::write(
            &path,
            r#"{"art":[{"kind":"Logo","enabled":true}],"art_background":true}"#,
        )
        .expect("write");
        let s = Settings::load(&path);
        assert!(s.group_variants, "grouping is on when the file predates it");
        assert_eq!(
            (s.image_beside, s.image_background),
            (ImageChoice::Boxart, ImageChoice::Snap),
            "box art beside the list and a screenshot behind it when the file predates them"
        );
        assert!(
            s.show_network,
            "the network shows when the file predates it"
        );
        assert!(
            s.games_first,
            "systems with games come first when the file predates it"
        );
        assert_eq!(s.battery, BatteryStyle::PercentAndIcon);
        assert_eq!(s.accent, Accent::Orange, "orange when the file predates it");
        assert_eq!(
            s.font_size,
            FontSize::Normal,
            "normal size when the file predates it"
        );
        assert_eq!(s.theme, Theme::Dark, "dark when the file predates it");
        assert!(s.downloads, "downloads are on when the file predates it");
        assert_eq!(
            s.hidden,
            Category::ALL,
            "every category hidden when the file predates it"
        );
        let _ = fs::remove_dir_all(&d);
    }
}
