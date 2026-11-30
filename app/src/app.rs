//! App state and button navigation. The Slint view only shows what
//! [`App::render`] pushes.

#[cfg(feature = "debug-state")]
mod debug;
mod finder;
mod folder_settings;
mod folders;
pub mod home;
mod info;
mod interface;
#[cfg(feature = "rg35xxsp")]
mod levels;
pub mod osk;
mod sync;
mod tabs;
mod timezone;
pub mod update;
mod values;

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kiln_slintui::{Driver, KeyState, keys};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::osk::{Osk, Outcome};
use crate::console::device::{self, Language};
use crate::console::hw;
use crate::console::services::{self, Service, Services, Share};
use crate::console::wpa::{self, Security};
use crate::finder::install::patches::Patch;
use crate::finder::install::thumbs;
use crate::finder::install::thumbs::ArtKind;
use crate::finder::lists;
use crate::finder::model::jobs::{Job as DownloadJob, JobId};
use crate::finder::model::names::{Category, Query};
use crate::i18n;
use crate::library::apps;
use crate::library::art;
use crate::library::favourites;
use crate::library::games::{self, Emulator, Entry, Rom};
use crate::library::packages::{self, Package};
use crate::library::removal;
use crate::net::{self, Available, Command, Event, NetHandle, Saved, Status};
use crate::os::{CAPS, SystemSettings, WifiControl};
use crate::paths::Paths;
use crate::settings::{BatteryStyle, Change, ImageChoice, Settings};
use crate::systems::folders::RomFolder;
use crate::{AppWindow, Hint, Key, Row};

use info::InfoPanel;

use finder::{Finder, Remote, WorkerSettings};

/// A decoded image file of a game; `None` when it does not decode.
type DecodedArt = (PathBuf, Option<slint::Image>);

/// What the place of a game image shows while the image is not there, as
/// `art-state` in ui/app.slint numbers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtState {
    /// The image, or nothing while the selection moves or the image decodes.
    None = 0,
    Missing = 1,
    /// The file does not decode, or its download failed.
    Error = 2,
    /// The download waits in the worker's images queue.
    Queued = 3,
    Fetching = 4,
}

/// Kiln writes the settings this long after the last change.
const SAVE_DELAY: Duration = Duration::from_millis(600);
const TOAST_FOR: Duration = Duration::from_secs(3);
/// A game's image is loaded once the selection stays on it this long, so
/// that scrolling through a list does not decode every image on the way.
/// A held key repeats every 33 ms after 250 ms (`EVIOCGREP` on the device's
/// gpio-keys); 100 ms leaves room for late events and rendering.
const ART_DELAY: Duration = Duration::from_millis(100);
/// The image of a game to download is fetched once the selection stays on
/// it this long: each fetch is a request to thumbnails.libretro.com, so
/// passing over a row must not start one.
const REMOTE_ART_DELAY: Duration = Duration::from_millis(500);
/// keymon turns a SELECT release into a MENU press while it believes MainUI
/// is in front. A MENU this soon after SELECT does not come from the user.
const MENU_AFTER_SELECT: Duration = Duration::from_millis(150);
/// Sleep timer choices in minutes; 0 turns it off.
const SLEEP_CHOICES: &[i64] = &[0, 1, 3, 5, 10, 15, 30, 60];
/// The stock MainUI's sleep timer goes round these minutes only.
#[cfg(feature = "miyoo")]
const STOCK_SLEEP_CHOICES: &[i64] = &[0, 5, 15, 30];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Home,
    Games,
    Recent,
    Favourites,
    Apps,
    /// A folder of an emulator's ROMs, relative to its ROM folder.
    Folder {
        emu: usize,
        path: PathBuf,
    },
    Settings,
    Language,
    /// UTC and the regions of the time zones.
    TimeZones,
    /// The time zones of a region, such as `Europe`.
    TimeZone(String),
    Wifi,
    About,
    /// The download queue, then the content folders that are not ROM
    /// folders.
    Downloads,
    /// A content folder that is not a ROM folder, by its path relative to
    /// a card's root (`BIOS`, `Media/Music`).
    Content(String),
    /// Games on the SD card and to download, in every installed system.
    Search,
    /// The versions of one game to download.
    Versions {
        system: &'static str,
        /// [`crate::finder::model::names::game_key`] of the game.
        key: String,
        title: String,
    },
    /// The hacks and translations of a game.
    Patches {
        system: &'static str,
        /// The stem of the original game's file.
        base: String,
        /// The original game in the system's index, to download it first
        /// when it is not on the SD card.
        entry: Option<u32>,
    },
    HiddenRoms,
    /// The systems of a ROM folder, `path` inside the Games entry `emu`.
    FolderSystems {
        emu: usize,
        path: PathBuf,
    },
    /// The emulator of the Games entry `emu`.
    FolderEmulator {
        emu: usize,
    },
}

/// An integer setting in system.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Volume,
    Brightness,
    BgmVolume,
    Lumination,
    Hue,
    Saturation,
    Contrast,
}

impl Level {
    fn key(self) -> &'static str {
        match self {
            Level::Volume => "vol",
            Level::Brightness => "brightness",
            Level::BgmVolume => "bgmvol",
            Level::Lumination => "lumination",
            Level::Hue => "hue",
            Level::Saturation => "saturation",
            Level::Contrast => "contrast",
        }
    }

    fn max(self) -> i64 {
        #[cfg(feature = "rg35xxsp")]
        if CAPS.levels {
            match self {
                Level::Volume => return crate::os::rg35xxsp::levels::MAX_VOLUME,
                Level::Brightness => return crate::os::rg35xxsp::levels::MAX_BRIGHTNESS,
                _ => {}
            }
        }
        match self {
            Level::Volume | Level::BgmVolume => hw::MAX_VOLUME,
            Level::Brightness => hw::MAX_BRIGHTNESS,
            _ => hw::MAX_COLOR,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Open(Page),
    Level(Level),
    Mute,
    AudioFix,
    SleepTimer,
    Wifi,
    Hotspot,
    SetLanguage(String),
    /// A time zone, such as `Europe/Rome`.
    SetTimeZone(String),
    Reset,
    /// A game in the current folder's entries.
    Launch(usize),
    /// Starts the app at this index of the Apps page.
    RunApp(usize),
    /// An emulator package that is not installed, in `App::packages`.
    Enable(usize),
    /// A game in `App::listed`.
    PlayListed(usize),
    Saved(String),
    /// An SSID from the last scan.
    Available(String),
    Scan,
    AddHidden,
    /// A row of the frame's [`Remote`] list: a game to download.
    Remote(usize),
    /// A game on the SD card found by the search, in `Frame::found`.
    PlayFound(usize),
    /// A patch in `Frame::patches`.
    Patch(usize),
    /// A file in the content folder of a [`Page::Content`], by its place in
    /// the folder's files.
    LocalFile(usize),
    Job(JobId),
    /// Downloads the lists of the systems that have none yet (search).
    FetchLists,
    GroupVariants,
    HideCategory(Category),
    /// The image type beside the list, or none.
    ImageBeside,
    /// The image type behind the list, or none.
    ImageBackground,
    /// The network's name in the title bar.
    ShowNetwork,
    GamesFirst,
    /// How the title bar shows the battery.
    BatteryStyle,
    /// Dark or light colours.
    Theme,
    /// The colour of the selection, the pills and the icons.
    Accent,
    /// Games to download, on or off.
    Downloads,
    /// A network service, on or off.
    Service(Service),
    /// A network service's authentication, on or off.
    ServiceAuth(Service),
    Vnc,
    VncFps,
    /// "Disable services in games", the opposite of Onion's
    /// `.keepServicesAlive` flag.
    StopServicesInGames,
    /// A Samba share, by its section name in `smb.conf`.
    SambaShare(String),
    /// Kiln in MainUI's place, on or off.
    MainInterface,
    /// Checks for an update, or installs the one found.
    Update,
    /// The check for updates once a day, on or off.
    UpdateCheck,
    /// The user's ScreenScraper account, for game information.
    ScreenScraper,
    /// Images of the selected games to download, on or off.
    RemoteArt,
    /// How many downloads run at once.
    MaxDownloads,
    /// Adds a system to the folder of a [`Page::FolderSystems`], or takes
    /// it out.
    FolderSystem(u32),
    /// The default systems for the folder of a [`Page::FolderSystems`].
    FolderSystemsAuto,
    /// The emulator of the folder of a [`Page::FolderEmulator`], or the
    /// default one.
    FolderEmulator(Option<String>),
    /// The URL of the Sync storage.
    SyncStorage,
    /// The password of the Sync storage, in `credentials.toml`.
    SyncPassword,
    ConsoleName,
    /// Savestates synchronised, or not.
    SyncStates,
    /// Save sync on, or off.
    SaveSync,
    /// The game in Conflict at this index of the list in Settings.
    SyncConflict(usize),
    /// Keeps the copies of one side for every game in Conflict.
    KeepAll(crate::library::sync::file::Keep),
    /// A Bulk sync of every game.
    SyncAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Link,
    Slider,
    Toggle,
    Choice,
    Info,
    Header,
    /// A list entry chosen with A: a language, a network.
    Plain,
}

#[derive(Debug, Clone)]
pub struct Item {
    title: String,
    value: String,
    kind: Kind,
    level: f32,
    on: bool,
    badge: String,
    badge_kind: i32,
    dim: bool,
    /// Share of a download done, or -1 for no progress bar.
    progress: f32,
    pub action: Action,
}

impl Item {
    fn new(kind: Kind, title: impl Into<String>, action: Action) -> Self {
        Self {
            title: title.into(),
            value: String::new(),
            kind,
            level: 0.0,
            on: false,
            badge: String::new(),
            badge_kind: 0,
            dim: false,
            progress: -1.0,
            action,
        }
    }

    fn header(title: &str) -> Self {
        Self::new(Kind::Header, title, Action::None)
    }

    fn info(title: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            ..Self::new(Kind::Info, title, Action::None)
        }
    }

    fn link(title: impl Into<String>, action: Action) -> Self {
        Self::new(Kind::Link, title, action)
    }

    fn toggle(title: &str, on: bool, action: Action) -> Self {
        Self {
            on,
            ..Self::new(Kind::Toggle, title, action)
        }
    }

    fn value(mut self, v: impl Into<String>) -> Self {
        self.value = v.into();
        self
    }

    fn badge(mut self, text: impl Into<String>, kind: i32) -> Self {
        self.badge = text.into();
        self.badge_kind = kind;
        self
    }

    fn progress(mut self, share: f32) -> Self {
        self.progress = share;
        self
    }

    fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    fn selectable(&self) -> bool {
        !matches!(self.kind, Kind::Header | Kind::Info)
    }
}

/// What the on-screen keyboard is for.
#[derive(Debug, Clone)]
enum Typing {
    Password {
        ssid: String,
    },
    HiddenSsid,
    HiddenPassword {
        ssid: String,
    },
    /// Filters the current list as the query is typed; cancelling goes
    /// back to the `original` query.
    Search {
        original: String,
    },
    /// The ScreenScraper user name, then its password.
    ScreenScraperUser,
    ScreenScraperPassword {
        user: String,
    },
    /// The URL of the Sync storage, then its password.
    SyncUrl,
    SyncPassword {
        url: String,
    },
    ConsoleName,
}

#[derive(Debug, Clone)]
enum Confirm {
    Reset,
    /// Opens a page: a context menu's "Open".
    Open(Page),
    /// Asks before enabling the package at this index of `packages`.
    AskEnable(usize),
    /// Asks before disabling the emulator at this index of `emulators`.
    AskDisable(usize),
    Enable(Package),
    Disable(Package),
    /// Starts the game at this index of the current folder.
    Play(usize),
    PlayListed(usize),
    AddFavourite(Rom),
    RemoveFavourite(PathBuf),
    RemoveRecent(PathBuf),
    /// Asks before deleting the game at this index of the current folder;
    /// `true` purges.
    AskRemove(usize, bool),
    /// Deletes what the plan lists, for the game titled so.
    Remove(String, removal::Plan, bool),
    Forget(String),
    /// Asks before downloading this entry of the system's index.
    AskDownload(&'static RomFolder, u32),
    /// Queues the jobs: dependencies first, the chosen game last.
    Download(Vec<DownloadJob>),
    MoveToEnd(JobId),
    CancelJob(JobId),
    AskFetchArt(&'static RomFolder),
    AskFetchInfo(&'static RomFolder),
    FetchInfo(&'static RomFolder),
    /// Fetches one game's missing images, its information, or both
    /// ([`App::game_media_option`]).
    FetchGame {
        system: &'static RomFolder,
        game: crate::finder::gameinfo::InfoGame,
        images: bool,
        info: bool,
    },
    /// Downloads the missing LibCrypt files of this game file.
    FetchSbi(PathBuf),
    /// The games, each with its box art file.
    FetchArt(&'static RomFolder, Vec<(String, PathBuf)>),
    RefreshIndex(&'static RomFolder),
    /// Asks before downloading this entry of a content folder's list.
    AskFile(String, u32),
    /// "Refresh download list" of a content folder.
    RefreshFolder(String),
    /// A patch key and the patch file (or set of files) chosen from its archive.
    ChoosePatchFile(String, crate::finder::install::patches::Choice),
    /// Starts the game once the user agreed to pause the downloads.
    StartGame(Rom),
    StartApp(apps::App),
    /// Starts the app, after the card was chosen.
    ChooseApp(apps::App),
    Exit,
    /// Makes Kiln the main interface, or MainUI again.
    SetMainInterface(bool),
    /// Turns downloads off, pausing the queue.
    DisableDownloads,
    /// Downloads and installs this release, then starts Kiln again.
    InstallUpdate(crate::net::update::Release),
    /// Stops the Sync on screen.
    StopSync,
    /// Stops the Game sync of this game and starts it.
    PlayUnsynced(Rom),
    /// Asks before deleting the Savestates of this game.
    AskDeleteStates(Rom),
    /// Deletes the Savestates of this game; `true` on the Sync storage
    /// too.
    DeleteStates(Rom, bool),
    /// Keeps this copy of the files of the game in the Conflict dialog.
    KeepCopy(crate::library::sync::file::Keep),
    /// Keeps the copies of one side for every game in Conflict.
    KeepAll(crate::library::sync::file::Keep),
    /// A Bulk sync of the games of the Games entry at this index.
    SyncSaves(usize),
    /// Sets the clock from the network, then synchronises this game and
    /// starts it.
    SyncClock(Rom),
}

/// A confirmation or a context menu. Each option runs its [`Confirm`], or
/// only closes the dialog.
struct Dialog {
    title: String,
    text: String,
    options: Vec<(Cow<'static, str>, Option<Confirm>)>,
    selected: usize,
}

/// Dialog options from plain labels.
fn opts(
    options: Vec<(&'static str, Option<Confirm>)>,
) -> Vec<(Cow<'static, str>, Option<Confirm>)> {
    options.into_iter().map(|(l, c)| (l.into(), c)).collect()
}

struct Frame {
    page: Page,
    selected: usize,
    scroll: usize,
    /// The folder's contents on a [`Page::Folder`], read once when it opens.
    entries: Vec<Entry>,
    /// The search query of a folder, the search or the patches.
    query: String,
    /// Shows the ROM categories the settings hide (X).
    show_all: bool,
    /// Games to download, as rows after the page's items.
    remote: Remote,
    /// The search's games on the SD card: all of them, and those matching.
    found_all: Vec<Rom>,
    found: Vec<Rom>,
    /// The hacks and translations of a [`Page::Patches`].
    patches: Vec<&'static Patch>,
    /// The open tab: on [`Page::Settings`] its place in [`tabs::tabs`], on
    /// a ROM folder its place in [`App::folder_tabs`].
    tab: usize,
}

impl Frame {
    fn new(page: Page, entries: Vec<Entry>) -> Self {
        Self {
            page,
            selected: 0,
            scroll: 0,
            entries,
            query: String::new(),
            show_all: false,
            remote: Remote::default(),
            found_all: Vec::new(),
            found: Vec::new(),
            patches: Vec::new(),
            tab: 0,
        }
    }
}

/// A package being enabled or disabled on a thread.
struct Job {
    package: Package,
    enable: bool,
    rx: mpsc::Receiver<std::io::Result<()>>,
}

impl Job {
    /// "Enabling X…" or "Disabling X…".
    fn started(&self) -> String {
        let label = &self.package.label;
        if self.enable {
            tr!("Enabling {label}…", label)
        } else {
            tr!("Disabling {label}…", label)
        }
    }

    /// "X enabled" or "X disabled".
    fn done(&self) -> String {
        let label = &self.package.label;
        if self.enable {
            tr!("{label} enabled", label)
        } else {
            tr!("{label} disabled", label)
        }
    }

    /// "Could not enable X" or "Could not disable X".
    fn failed(&self) -> String {
        let label = &self.package.label;
        if self.enable {
            tr!("Could not enable {label}", label)
        } else {
            tr!("Could not disable {label}", label)
        }
    }
}

pub struct App {
    ui: AppWindow,
    paths: Paths,
    /// The `system.json` keys changed since the last save, which the next
    /// save pushes to the firmware's copy (`crate::console::system::push`).
    pushed: Vec<&'static str>,
    net: NetHandle,
    stack: Vec<Frame>,
    items: Vec<Item>,
    /// Page that `items` belongs to.
    built_for: Option<Page>,
    save_at: Option<Instant>,
    status: Status,
    saved: Vec<Saved>,
    available: Vec<Available>,
    scanning: bool,
    /// Samba's shares, read when Settings opens and when Samba turns on.
    shares: Vec<Share>,
    languages: Vec<Language>,
    /// The time zones, read when their page opens.
    time_zones: Vec<String>,
    /// Emulators with games and their number of entries, read when Games
    /// opens.
    emulators: Vec<(Emulator, usize)>,
    /// The emulators installed, read with [`App::emulators`].
    emulator_defs: Vec<crate::library::emulators::EmulatorDef>,
    /// The apps, read when Apps opens.
    apps: Vec<apps::App>,
    /// The games of the Recent or Favourites page, read when it opens.
    listed: Vec<Rom>,
    /// Decodes game images; `None` if its thread could not start.
    art: Option<art::Loader>,
    /// The selected game's box art file, which names the game's images
    /// (`thumbs::in_kind_dir`), and since when it is selected.
    art_wanted: Option<(PathBuf, Instant)>,
    /// The selected game's file when it may be its own image (a PICO-8
    /// `.p8` file, see `art::cart_candidate`).
    art_cart: Option<PathBuf>,
    /// The selected game to download, when its image is in the cache or may
    /// be fetched there.
    art_remote: Option<(&'static RomFolder, String)>,
    /// Images of games to download already asked of the worker, by their
    /// box art file.
    art_remote_asked: std::collections::HashSet<PathBuf>,
    /// The box art file of the game whose images were last asked of `art`.
    art_requested: Option<PathBuf>,
    /// The images decoded for a game, by its box art file, each with its
    /// own file; `None` for a file that does not decode.
    art_shown: Option<(PathBuf, Vec<DecodedArt>)>,
    /// The image files asked of `art` and not decoded yet.
    art_pending: Vec<PathBuf>,
    /// Games whose images wait in the worker's images queue, by box art
    /// file, with their system's id.
    art_queued: std::collections::HashMap<PathBuf, &'static str>,
    /// The game whose images the worker fetches now, by box art file.
    art_fetching: Option<PathBuf>,
    /// Games whose last image fetch failed, by box art file.
    art_failed: std::collections::HashSet<PathBuf>,
    /// The info panel beside the game lists.
    info: InfoPanel,
    /// Emulator packages that are not installed, read when Games opens.
    packages: Vec<Package>,
    /// The package being enabled or disabled.
    job: Option<Job>,
    /// An install finished while a system's folder was open: Games reads
    /// the lists again when it is back on top.
    games_stale: bool,
    /// The user's settings, from `settings.json`. Read through
    /// [`App::settings`], changed through [`App::change_setting`].
    settings: Settings,
    /// Games to download and their queue.
    finder: Finder,
    /// The content folders that are not ROM folders, and their pages.
    folders: folders::Folders,
    /// Kiln's own updates.
    updates: update::Updates,
    /// Save sync: its thread and its window.
    sync: sync::SaveSync,
    osk: Option<(Osk, Typing)>,
    dialog: Option<Dialog>,
    toast: Option<(String, Instant)>,
    clock: String,
    last_select: Option<Instant>,
    /// MENU is down: VOL+ and VOL- change the brightness (`CAPS.levels`).
    #[cfg(feature = "rg35xxsp")]
    menu_held: bool,
    done: bool,
    rows: Rc<VecModel<Row>>,
    hints: Rc<VecModel<Hint>>,
    osk_keys: Rc<VecModel<Key>>,
}

impl App {
    pub fn new(ui: AppWindow, paths: Paths, net: NetHandle) -> Self {
        let rows = Rc::new(VecModel::default());
        let hints = Rc::new(VecModel::default());
        let osk_keys = Rc::new(VecModel::default());
        ui.set_rows(ModelRc::from(rows.clone()));
        ui.set_hints(ModelRc::from(hints.clone()));
        ui.set_osk_keys(ModelRc::from(osk_keys.clone()));
        let art = art::Loader::spawn(net.waker())
            .inspect_err(|e| tracing::warn!("image thread: {e}"))
            .ok();
        let status = Status {
            services: Services::read(&paths.config_dir),
            ..Status::default()
        };
        let settings = Settings::load(&paths.settings());
        let mut app = Self {
            ui,
            languages: device::builtin_languages(),
            time_zones: Vec::new(),
            emulators: Vec::new(),
            emulator_defs: Vec::new(),
            apps: Vec::new(),
            packages: Vec::new(),
            listed: Vec::new(),
            art,
            art_wanted: None,
            art_cart: None,
            art_remote: None,
            art_remote_asked: std::collections::HashSet::new(),
            art_requested: None,
            art_shown: None,
            art_pending: Vec::new(),
            art_queued: std::collections::HashMap::new(),
            art_fetching: None,
            art_failed: std::collections::HashSet::new(),
            info: InfoPanel::new(),
            job: None,
            games_stale: false,
            updates: update::Updates::new(&paths.app_dir),
            sync: sync::SaveSync::default(),
            finder: Finder::new(
                crate::finder::model::paths::Paths::new(&paths.app_dir),
                net.waker(),
                WorkerSettings::of(&settings),
            ),
            settings,
            folders: folders::Folders::default(),
            paths,
            pushed: Vec::new(),
            net,
            stack: vec![Frame::new(Page::Home, Vec::new())],
            items: Vec::new(),
            built_for: None,
            save_at: None,
            status,
            saved: Vec::new(),
            shares: Vec::new(),
            available: Vec::new(),
            scanning: false,
            osk: None,
            dialog: None,
            toast: None,
            clock: device::clock(),
            last_select: None,
            #[cfg(feature = "rg35xxsp")]
            menu_held: false,
            done: false,
            rows,
            hints,
            osk_keys,
        };
        app.init_system();
        app.init_time_zone();
        app.init_sync();
        i18n::set_language(app.settings().language_file());
        #[cfg(feature = "rg35xxsp")]
        if CAPS.levels {
            app.init_levels();
        }
        // In MainUI's place on the stock firmware nothing else starts Wi-Fi.
        // As an app, MainUI started it, and this finds it running.
        #[cfg(feature = "miyoo")]
        if CAPS.wifi == WifiControl::Stock && app.wifi_on() {
            app.net.send(Command::SetWifi(true));
        }
        app.rebuild();
        if app.paths.main_interface() {
            app.restore_pages();
        }
        app
    }

    fn page(&self) -> Page {
        self.stack.last().map_or(Page::Home, |l| l.page.clone())
    }

    fn title(&self, frame: &Frame) -> String {
        let title = match &frame.page {
            Page::Home => "Kiln".into(),
            Page::Games => tr!("Games").into(),
            Page::Recent => tr!("Recent").into(),
            Page::Favourites => tr!("Favourites").into(),
            Page::Apps => tr!("Apps").into(),
            Page::Folder { emu, path } => match path.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => self
                    .emulators
                    .get(*emu)
                    .map_or_else(String::new, |(e, _)| e.label.clone()),
            },
            Page::Settings => tr!("Settings").into(),
            Page::Language => tr!("Language").into(),
            Page::TimeZones => tr!("Time zone").into(),
            Page::TimeZone(region) => region.clone(),
            Page::Wifi => tr!("Wi-Fi").into(),
            Page::About => tr!("About device").into(),
            Page::Downloads => tr!("Downloads").into(),
            Page::Content(rel) => rel.clone(),
            Page::Search => tr!("Search").into(),
            Page::Versions { title, .. } => title.clone(),
            Page::Patches { .. } => tr!("Hacks & translations").into(),
            Page::HiddenRoms => tr!("Hidden ROMs").into(),
            Page::FolderSystems { .. } => tr!("Systems").into(),
            Page::FolderEmulator { .. } => tr!("Emulator").into(),
        };
        if frame.query.is_empty() {
            title
        } else {
            tr!("{title} \"{query}\"", title, query = frame.query)
        }
    }

    fn current(&self) -> Option<Cow<'_, Item>> {
        self.row(self.stack.last()?.selected)
    }

    /// Row `i` of the current page: one of its items, or after them a game
    /// to download. A download row has only its action; [`App::render`]
    /// fills in the rest for the rows on screen.
    fn row(&self, i: usize) -> Option<Cow<'_, Item>> {
        if let Some(item) = self.items.get(i) {
            return Some(Cow::Borrowed(item));
        }
        let n = i - self.items.len();
        let frame = self.stack.last()?;
        (n < self.remote_rows(frame))
            .then(|| Cow::Owned(Item::new(Kind::Plain, "", Action::Remote(n))))
    }

    /// The current page's items and games to download.
    fn row_count(&self) -> usize {
        self.items.len() + self.stack.last().map_or(0, |f| self.remote_rows(f))
    }

    fn selectable_row(&self, i: usize) -> bool {
        match self.items.get(i) {
            Some(item) => item.selectable(),
            None => i < self.row_count(),
        }
    }

    /// The title of row `i`, for jumping by initial letter.
    fn row_title(&self, i: usize) -> &str {
        match self.items.get(i) {
            Some(item) => &item.title,
            None => self
                .stack
                .last()
                .map_or("", |f| self.remote_label(f, i - self.items.len())),
        }
    }

    /// The settings of `settings.json`.
    fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Applies a change to the settings and saves them. False when the file
    /// could not be written.
    fn change_setting(&mut self, change: Change) -> bool {
        self.settings.apply(change);
        self.save_settings()
    }

    /// Applies a change without saving it. The next save writes it.
    fn stage_setting(&mut self, change: Change) {
        self.settings.apply(change);
    }

    /// Writes the settings, and hands the download worker the ones it
    /// follows. False when the file could not be written.
    fn save_settings(&mut self) -> bool {
        self.finder.follow(WorkerSettings::of(&self.settings));
        match self.settings.save(&self.paths.settings()) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("saving the settings: {e:#}");
                false
            }
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    // Pages

    fn build(&self, page: &Page) -> Vec<Item> {
        match page {
            Page::Home => {
                let mut items = vec![
                    Item::link(tr!("Recent"), Action::Open(Page::Recent)),
                    Item::link(tr!("Favourites"), Action::Open(Page::Favourites)),
                    Item::link(tr!("Games"), Action::Open(Page::Games)),
                ];
                if CAPS.apps {
                    items.push(Item::link(tr!("Apps"), Action::Open(Page::Apps)));
                }
                if self.settings().downloads_offered() {
                    items.push(
                        Item::link(tr!("Downloads"), Action::Open(Page::Downloads))
                            .value(self.queue_summary()),
                    );
                }
                let mut settings = Item::link(tr!("Settings"), Action::Open(Page::Settings));
                if self.updates.available().is_some() {
                    settings = settings.badge(tr!("Update"), 2);
                }
                items.push(settings);
                items
            }
            Page::Games => {
                let mut items: Vec<Item> = self
                    .emulators
                    .iter()
                    .enumerate()
                    .map(|(i, (e, n))| {
                        let page = Page::Folder {
                            emu: i,
                            path: PathBuf::new(),
                        };
                        let item = Item::link(&e.label, Action::Open(page))
                            .value(n.to_string())
                            .dim(*n == 0);
                        match &self.job {
                            Some(j)
                                if !j.enable && e.emulator == format!("Emu/{}", j.package.id) =>
                            {
                                item.badge(tr!("Disabling"), 3)
                            }
                            Some(j) if j.enable && j.package.has_rom_folder(&e.id) => {
                                item.badge(tr!("Enabling"), 3)
                            }
                            _ => match self.system_badge(&e.id) {
                                Some((badge, kind, share)) => {
                                    item.badge(badge, kind).progress(share)
                                }
                                None => item,
                            },
                        }
                    })
                    .collect();
                // A package whose ROM folder is already a Games entry is
                // enabled from that entry, not listed a second time.
                let packages: Vec<_> = self
                    .packages
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| !self.emulators.iter().any(|(e, _)| p.has_rom_folder(&e.id)))
                    .collect();
                if !packages.is_empty() {
                    items.push(Item::header(tr!("Not installed")));
                }
                items.extend(packages.into_iter().map(|(i, p)| {
                    let item = Item::new(Kind::Plain, &p.label, Action::Enable(i)).dim(true);
                    match &self.job {
                        Some(j) if j.enable && j.package.dir == p.dir => {
                            item.badge(tr!("Enabling"), 3)
                        }
                        _ => item,
                    }
                }));
                items
            }
            Page::Apps => self
                .apps
                .iter()
                .enumerate()
                .map(|(i, a)| Item::new(Kind::Plain, &a.label, Action::RunApp(i)))
                .collect(),
            Page::Recent | Page::Favourites => self
                .listed
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    Item::new(Kind::Plain, &r.label, Action::PlayListed(i)).value(system_name(r))
                })
                .collect(),
            Page::Folder { emu, path } => {
                let Some(frame) = self.stack.last() else {
                    return Vec::new();
                };
                let tab = self.folder_tab(frame);
                let query = Query::new(&frame.query);
                let mut norm = String::new();
                let mut items: Vec<Item> = frame
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|_| tab == Some(tabs::FolderTab::OnSd))
                    .filter(|(_, entry)| lists::matches(&query, entry.title(), &mut norm))
                    .map(|(i, entry)| match entry {
                        Entry::Folder(name) => {
                            let page = Page::Folder {
                                emu: *emu,
                                path: path.join(name),
                            };
                            Item::link(name, Action::Open(page))
                        }
                        Entry::Game { .. } => {
                            Item::new(Kind::Plain, entry.title(), Action::Launch(i))
                        }
                    })
                    .collect();
                if tab == Some(tabs::FolderTab::Settings) {
                    return self.folder_settings_items(*emu, path);
                }
                if tab == Some(tabs::FolderTab::ToDownload) {
                    let mut remote = self.remote_section(frame);
                    // The strip already names the tab.
                    if tab.is_some() && remote.first().is_some_and(|it| it.kind == Kind::Header) {
                        remote.remove(0);
                    }
                    items.extend(remote);
                }
                items
            }
            Page::Settings => self.settings_items(),
            Page::Language => {
                let current = self.language_file();
                self.languages
                    .iter()
                    .map(|l| {
                        let item =
                            Item::new(Kind::Plain, &l.name, Action::SetLanguage(l.file.clone()));
                        if l.file == current {
                            item.badge(tr!("Current"), 1)
                        } else {
                            item
                        }
                    })
                    .collect()
            }
            Page::TimeZones => self.time_zone_items(None),
            Page::TimeZone(region) => self.time_zone_items(Some(region)),
            Page::Wifi => self.wifi_items(),
            Page::About => {
                let storage = device::storage(&self.paths.sdcard)
                    .map(|(used, total)| {
                        format!(
                            "{} / {}",
                            device::format_size(used),
                            device::format_size(total)
                        )
                    })
                    .unwrap_or_else(|| tr!("unknown").into());
                let mut items = Vec::new();
                if CAPS.system_settings == SystemSettings::Onion {
                    items.push(Item::info(
                        tr!("Onion version"),
                        device::onion_version(&self.paths.onion_version),
                    ));
                }
                items.push(Item::info(tr!("Kiln version"), env!("KILN_VERSION")));
                items.push(Item::info(tr!("Used / total storage"), storage));
                items
            }
            Page::Downloads => self.downloads_page_items(),
            Page::Content(_) => self
                .stack
                .last()
                .map_or_else(Vec::new, |f| self.content_items(f)),
            Page::Search => self
                .stack
                .last()
                .map_or_else(Vec::new, |f| self.search_items(f)),
            Page::Patches { .. } => self
                .stack
                .last()
                .map_or_else(Vec::new, |f| self.patch_items(f)),
            Page::Versions { .. } => Vec::new(),
            Page::HiddenRoms => self.hidden_rom_items(),
            Page::FolderSystems { emu, path } => self.folder_systems_items(*emu, path),
            Page::FolderEmulator { emu } => self.folder_emulator_items(*emu),
        }
    }

    fn slider(&self, title: &str, level: Level) -> Item {
        #[cfg(feature = "rg35xxsp")]
        let v = self
            .firmware_level(level)
            .unwrap_or_else(|| self.value(level.key()));
        #[cfg(feature = "miyoo")]
        let v = self.value(level.key());
        Item {
            level: v as f32 / level.max() as f32,
            ..Item::new(Kind::Slider, title, Action::Level(level)).value(v.to_string())
        }
    }

    /// The network services of Tweaks. A service's own options show only
    /// while it is on.
    fn service_items(&self, wifi_on: bool) -> Vec<Item> {
        let s = &self.status.services;
        let mut items = Vec::new();
        for service in Service::ALL {
            let on = s.is_on(service);
            items.push(Item::toggle(service.label(), on, Action::Service(service)).dim(!wifi_on));
            if !on {
                continue;
            }
            if service == Service::Smbd {
                for share in &self.shares {
                    let title = tr!("Share: {name}", name = share.name);
                    items.push(
                        Item::toggle(
                            &title,
                            share.available,
                            Action::SambaShare(share.section.clone()),
                        )
                        .dim(!wifi_on),
                    );
                }
            }
            if service.auth_flag().is_some() {
                let title = tr!("{service} authentication", service = service.label());
                items.push(
                    Item::toggle(&title, s.has_auth(service), Action::ServiceAuth(service))
                        .dim(!wifi_on),
                );
            }
        }
        items.push(Item::toggle("VNC", s.vnc, Action::Vnc).dim(!wifi_on));
        if s.vnc {
            let fps = services::vnc_fps(&self.paths.config_dir);
            items.push(
                Item::new(Kind::Choice, tr!("VNC framerate"), Action::VncFps)
                    .value(trn!("{n} fps", "{n} fps", i64::from(fps)))
                    .dim(!wifi_on),
            );
        }
        items.push(Item::toggle(
            tr!("Disable services in games"),
            !s.keep_alive,
            Action::StopServicesInGames,
        ));
        items
    }

    fn load_shares(&mut self) {
        self.shares = std::fs::read_to_string(&self.paths.smb_conf)
            .map(|c| services::parse_shares(&c))
            .unwrap_or_default();
    }

    fn set_share(&mut self, section: &str) {
        let Some(on) = self
            .shares
            .iter()
            .find(|s| s.section == section)
            .map(|s| !s.available)
        else {
            return;
        };
        let path = &self.paths.smb_conf;
        let written = std::fs::read_to_string(path).and_then(|c| {
            let c = services::set_available(&c, section, on)
                .ok_or_else(|| std::io::Error::other("share not found"))?;
            services::write_conf(path, &c)
        });
        match written {
            Ok(()) => self.load_shares(),
            Err(e) => {
                tracing::warn!("{}: {e}", path.display());
                self.toast(tr!("Could not save the settings"));
            }
        }
    }

    fn set_vnc_fps(&mut self, delta: i64) {
        let dir = &self.paths.config_dir;
        let old = services::vnc_fps(dir);
        let fps = (i64::from(old) + delta.signum())
            .clamp(services::VNC_FPS_MIN.into(), services::VNC_FPS_MAX.into())
            as u8;
        if fps == old {
            return;
        }
        if let Err(e) = services::set_vnc_fps(dir, fps) {
            tracing::warn!("{}: {e}", services::VNC_FPS_FILE);
            self.toast(tr!("Could not save the settings"));
            return;
        }
        if self.status.services.vnc {
            self.net.send(Command::SetVnc {
                on: true,
                fps,
                restart: true,
            });
        }
    }

    /// Shows the toast for a service turned on or off.
    fn service_toast(&mut self, name: &str, on: bool) {
        self.toast(if on {
            tr!("{service} on", service = name)
        } else {
            tr!("{service} off", service = name)
        });
    }

    fn wifi_items(&self) -> Vec<Item> {
        let on = self.wifi_on();
        let mut items = vec![Item::toggle(tr!("Wi-Fi"), on, Action::Wifi)];
        if !on {
            items.push(Item::info(tr!("Turn on Wi-Fi to manage networks"), ""));
            return items;
        }
        let w = &self.status.wifi;
        if !w.up {
            items.push(Item::info(tr!("Starting Wi-Fi…"), ""));
            return items;
        }
        let state = if w.connected() {
            let ip = if w.ip.is_empty() {
                tr!("no address yet")
            } else {
                &w.ip
            };
            tr!("Connected to {ssid} ({ip})", ssid = w.ssid, ip)
        } else {
            match w.state.as_str() {
                "SCANNING" => tr!("Searching…").to_owned(),
                "ASSOCIATING" | "ASSOCIATED" | "AUTHENTICATING" | "4WAY_HANDSHAKE"
                | "GROUP_HANDSHAKE" => tr!("Connecting…").to_owned(),
                _ => tr!("Not connected").to_owned(),
            }
        };
        items.push(Item::info(state, ""));

        items.push(Item::header(tr!("Saved networks")));
        if self.saved.is_empty() {
            items.push(Item::info(tr!("No saved networks"), ""));
        }
        let top = self.saved.iter().map(|s| s.priority).max().unwrap_or(0);
        for s in &self.saved {
            let item = Item::new(Kind::Plain, &s.ssid, Action::Saved(s.id.clone()));
            let item = if s.current && w.connected() {
                item.badge(tr!("Connected"), 1)
            } else if top > 0 && s.priority == top {
                item.badge(tr!("Preferred"), 2)
            } else {
                item
            };
            items.push(item);
        }

        items.push(Item::header(tr!("Available networks")));
        for a in &self.available {
            let security = match a.security {
                Security::Open => trc!("network security", "Open"),
                Security::Psk => "WPA",
                Security::Other => tr!("Unsupported"),
            };
            let mut item = Item::new(Kind::Plain, &a.ssid, Action::Available(a.ssid.clone()))
                .value(match CAPS.wifi {
                    #[cfg(feature = "rg35xxsp")]
                    WifiControl::NetworkManager => format!("{security}  {}%", a.signal),
                    _ => format!("{security}  {} dBm", a.signal),
                })
                .dim(a.security == Security::Other);
            if self.saved.iter().any(|s| s.ssid == a.ssid) {
                item = item.badge(tr!("Saved"), 0);
            }
            items.push(item);
        }
        let scan = if self.scanning {
            tr!("Scanning…")
        } else {
            tr!("Scan again")
        };
        items.push(Item::link(scan, Action::Scan));
        items.push(Item::link(tr!("Add hidden network"), Action::AddHidden));
        items
    }

    /// Rebuilds the current page's items and keeps the selection on a
    /// selectable row.
    /// Wi-Fi is turned on: the `wifi` key of system.json on the Miyoo, the
    /// state NetworkManager reports on the RG35XXSP.
    fn wifi_on(&self) -> bool {
        match CAPS.wifi {
            WifiControl::Onion => self.value("wifi") != 0,
            #[cfg(feature = "miyoo")]
            WifiControl::Stock => self.value("wifi") != 0,
            WifiControl::None => self.status.wifi.up,
            #[cfg(feature = "rg35xxsp")]
            WifiControl::NetworkManager => self.status.wifi_enabled,
        }
    }

    fn rebuild(&mut self) {
        let page = self.page();
        // Follow the selected entry when rows come and go (networks).
        let previous = (self.built_for.as_ref() == Some(&page))
            .then(|| self.current().map(|i| i.action.clone()))
            .flatten()
            .filter(|a| *a != Action::None);
        self.items = self.build(&page);
        self.built_for = Some(page);
        let found = match previous {
            // Games to download follow the page's items.
            Some(Action::Remote(n)) => Some(self.items.len() + n),
            Some(action) => self.items.iter().position(|it| it.action == action),
            None => None,
        };
        if let Some(i) = found
            && let Some(level) = self.stack.last_mut()
        {
            level.selected = i;
        }
        let len = self.row_count();
        let selected = self.stack.last().map_or(0, |l| l.selected);
        if selected >= len || !self.selectable_row(selected) {
            // Nearest selectable row above, else the first one.
            let next = (0..selected.min(len))
                .rev()
                .find(|&i| self.selectable_row(i))
                .or_else(|| (0..len).find(|&i| self.selectable_row(i)))
                .unwrap_or(0);
            if let Some(level) = self.stack.last_mut() {
                level.selected = next;
            }
        }
    }

    /// Reads the installed emulators and the packages that are not.
    fn refresh_games(&mut self) {
        // The order can change with the counts, so the selected system is
        // found again by its id.
        let selected = (self.page() == Page::Games)
            .then(|| self.stack.last().map(|f| f.selected))
            .flatten()
            .and_then(|i| self.emulators.get(i))
            .map(|(e, _)| e.id.clone());
        let open: Vec<Option<String>> = self
            .stack
            .iter()
            .map(|f| {
                frame_emu(&f.page)
                    .and_then(|i| self.emulators.get(i))
                    .map(|(e, _)| e.id.clone())
            })
            .collect();
        crate::library::emulators::forget();
        self.emulator_defs = crate::library::emulators::all().to_vec();
        self.emulators = crate::library::emulators::folders(&self.paths, &self.emulator_defs);
        if self.settings().lists_games_first() {
            games_first(&mut self.emulators);
        }
        // The pages of a folder name it by its place, which a new order
        // changes; a folder that is gone takes its pages with it.
        for (i, id) in open.into_iter().enumerate() {
            let Some(id) = id else { continue };
            let Some(new) = self.emulators.iter().position(|(e, _)| e.id == id) else {
                self.stack.truncate(i);
                break;
            };
            let frame = &mut self.stack[i];
            match &mut frame.page {
                Page::Folder { emu, path } => {
                    *emu = new;
                    let path = path.clone();
                    frame.entries = games::list(
                        &self.emulators[new].0,
                        &path,
                        Some(&self.paths.arcade_names),
                    );
                }
                Page::FolderSystems { emu, .. } | Page::FolderEmulator { emu } => *emu = new,
                _ => {}
            }
        }
        if let Some(i) = selected.and_then(|id| self.emulators.iter().position(|(e, _)| e.id == id))
            && let Some(frame) = self.stack.last_mut()
        {
            frame.selected = i;
        }
        self.packages = if CAPS.packages {
            packages::available(&self.paths.packages_emu, &self.paths.emu)
        } else {
            Vec::new()
        };
        self.games_stale = false;
    }

    fn open(&mut self, page: Page) {
        if page == Page::Games {
            self.refresh_games();
        }
        if matches!(page, Page::Recent | Page::Favourites) {
            self.listed = self.load_listed(&page);
        }
        if page == Page::Apps {
            self.apps = crate::os::apps(&self.paths);
        }
        if page == Page::TimeZones {
            self.load_time_zones();
        }
        let entries = match &page {
            Page::Folder { emu, path } => {
                self.emulators.get(*emu).map_or_else(Vec::new, |(e, _)| {
                    games::list(e, path, Some(&self.paths.arcade_names))
                })
            }
            _ => Vec::new(),
        };
        self.stack.push(Frame::new(page.clone(), entries));
        self.open_finder_page();
        if page == Page::Wifi && self.wifi_on() {
            self.scan();
        }
        if page == Page::Settings {
            self.open_settings_tab();
        }
        if matches!(page, Page::Folder { .. }) {
            self.open_folder_tab();
        }
        if page == Page::Settings && CAPS.services {
            self.load_shares();
        }
        #[cfg(feature = "rg35xxsp")]
        if page == Page::Settings && CAPS.levels {
            self.refresh_levels();
        }
        if matches!(page, Page::TimeZones | Page::TimeZone(_)) {
            self.rebuild();
            self.select_time_zone();
        }
        if page == Page::Language {
            let current = self.language_file();
            self.rebuild();
            if let Some(i) = self
                .items
                .iter()
                .position(|it| it.action == Action::SetLanguage(current.clone()))
                && let Some(l) = self.stack.last_mut()
            {
                l.selected = i;
            }
        }
        self.rebuild();
    }

    /// Filters the current page by `query` as it is typed.
    fn set_query(&mut self, query: String) {
        if let Some(frame) = self.stack.last_mut() {
            if frame.query == query {
                return;
            }
            frame.query = query;
            frame.selected = 0;
            frame.scroll = 0;
        }
        self.refilter();
    }

    /// Whether the current page can be searched with Y.
    fn searchable(&self) -> bool {
        matches!(
            self.page(),
            Page::Folder { .. }
                | Page::Search
                | Page::Patches { .. }
                | Page::Content(_)
                | Page::FolderSystems { .. }
        )
    }

    /// Whether X on the current page shows the hidden ROM categories.
    fn filterable(&self) -> bool {
        (self.page() == Page::Search && self.settings().downloads_offered())
            || self
                .stack
                .last()
                .and_then(|f| self.folder_tab(f))
                .is_some_and(|tab| tab == tabs::FolderTab::ToDownload)
    }

    fn start_search(&mut self) {
        let original = self
            .stack
            .last()
            .map_or_else(String::new, |f| f.query.clone());
        self.osk = Some((
            Osk::new(tr!("Search"), original.clone()),
            Typing::Search { original },
        ));
    }

    fn back(&mut self) {
        // B first clears a search.
        if self.searchable()
            && let Some(frame) = self.stack.last()
            && !frame.query.is_empty()
            && self.page() != Page::Search
        {
            self.set_query(String::new());
            self.rebuild();
            return;
        }
        if self.stack.len() > 1 {
            self.stack.pop();
            self.release_indexes();
            if self.games_stale && self.page() == Page::Games {
                self.refresh_games();
            }
            self.refilter();
            self.rebuild();
        } else if !self.paths.main_interface() {
            // In MainUI's place, runtime.sh would only start Kiln again. As
            // the stock frontend's replacement, there is no menu to go to.
            self.quit();
        }
    }

    fn scan(&mut self) {
        self.scanning = true;
        self.net.send(Command::Scan);
    }

    // Settings

    fn changed(&mut self) {
        self.save_at = Some(Instant::now() + SAVE_DELAY);
    }

    fn save_now(&mut self) {
        self.save_at = None;
        if !self.save_settings() {
            self.toast(tr!("Could not save the settings"));
        }
        self.push_system();
    }

    fn apply_volume(&self) {
        #[cfg(feature = "miyoo")]
        if CAPS.system_settings == SystemSettings::Stock {
            crate::os::miyoo::stock::set_volume(self.value("vol"));
            return;
        }
        let r = hw::set_volume(self.value("vol"), self.muted());
        if let Err(e) = r {
            tracing::warn!("volume: {e}");
        }
    }

    fn apply_colors(&self) {
        let c = hw::Colors {
            lumination: self.value("lumination"),
            hue: self.value("hue"),
            saturation: self.value("saturation"),
            contrast: self.value("contrast"),
        };
        #[cfg(feature = "miyoo")]
        let r = if CAPS.system_settings == SystemSettings::Stock {
            crate::os::miyoo::stock::set_colors(c)
        } else {
            hw::set_colors(c)
        };
        #[cfg(not(feature = "miyoo"))]
        let r = hw::set_colors(c);
        if let Err(e) = r {
            tracing::warn!("display colours: {e}");
        }
    }

    fn apply_level(&self, level: Level) {
        match level {
            Level::Volume => self.apply_volume(),
            Level::Brightness => {
                let level = self.value("brightness");
                #[cfg(feature = "miyoo")]
                let r = if CAPS.system_settings == SystemSettings::Stock {
                    crate::os::miyoo::stock::set_brightness(level)
                } else {
                    hw::set_brightness(level)
                };
                #[cfg(not(feature = "miyoo"))]
                let r = hw::set_brightness(level);
                if let Err(e) = r {
                    tracing::warn!("brightness: {e}");
                }
            }
            // MainUI plays the background music, so there is nothing to apply.
            Level::BgmVolume => {}
            Level::Lumination | Level::Hue | Level::Saturation | Level::Contrast => {
                self.apply_colors()
            }
        }
    }

    fn adjust(&mut self, delta: i64) {
        let Some(action) = self.current().map(|i| i.action.clone()) else {
            return;
        };
        match action {
            #[cfg(feature = "rg35xxsp")]
            Action::Level(level) if CAPS.levels => {
                self.step_level(level, delta);
            }
            Action::Level(level) => {
                let v = (self.value(level.key()) + delta).clamp(0, level.max());
                if self.set_value(level.key(), v) {
                    self.apply_level(level);
                    // The stock MainUI unmutes when the volume changes.
                    #[cfg(feature = "miyoo")]
                    if level == Level::Volume && CAPS.system_settings == SystemSettings::Stock {
                        self.set_value("mute", 0);
                    }
                    self.changed();
                }
            }
            Action::SleepTimer => {
                #[cfg(feature = "miyoo")]
                let choices = if CAPS.system_settings == SystemSettings::Stock {
                    STOCK_SLEEP_CHOICES
                } else {
                    SLEEP_CHOICES
                };
                #[cfg(not(feature = "miyoo"))]
                let choices = SLEEP_CHOICES;
                let v = next_sleep(choices, self.value("hibernate"), delta > 0);
                if self.set_value("hibernate", v) {
                    self.changed();
                }
            }
            Action::Mute
            | Action::AudioFix
            | Action::Wifi
            | Action::Hotspot
            | Action::GroupVariants
            | Action::ShowNetwork
            | Action::GamesFirst
            | Action::Downloads
            | Action::SaveSync
            | Action::Service(_)
            | Action::ServiceAuth(_)
            | Action::Vnc
            | Action::StopServicesInGames
            | Action::SambaShare(_)
            | Action::MainInterface
            | Action::RemoteArt
            | Action::HideCategory(_) => {
                let on = self.current().is_some_and(|i| i.on);
                if (delta > 0) != on {
                    self.activate();
                }
            }
            Action::MaxDownloads => self.change_download_setting(&action, delta),
            Action::ImageBeside
            | Action::ImageBackground
            | Action::BatteryStyle
            | Action::Theme
            | Action::Accent => self.change_interface_setting(&action, delta > 0),
            Action::VncFps => {
                if self.value("wifi") == 0 {
                    self.toast(tr!("Turn on Wi-Fi first"));
                } else {
                    self.set_vnc_fps(delta);
                }
            }
            _ => {}
        }
    }

    fn muted(&self) -> bool {
        self.value("mute") != 0
    }

    /// Onion's keymon reads mute from its flag file and ignores the `mute`
    /// key of system.json, so Kiln sets both.
    fn set_mute(&mut self, mute: bool) {
        self.set_value("mute", i64::from(mute));
        self.set_mute_flag(mute);
        self.apply_volume();
        self.changed();
    }

    fn set_mute_flag(&self, mute: bool) {
        if CAPS.system_settings != SystemSettings::Onion {
            return;
        }
        let flag = &self.paths.mute_flag;
        let r = if mute {
            std::fs::File::create(flag).map(drop)
        } else {
            std::fs::remove_file(flag).or_else(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(e)
                }
            })
        };
        if let Err(e) = r {
            tracing::warn!("{}: {e}", flag.display());
        }
    }

    fn activate(&mut self) {
        let Some(action) = self.current().map(|i| i.action.clone()) else {
            return;
        };
        match action {
            Action::None | Action::Level(_) | Action::SleepTimer => {}
            Action::Open(page) => self.open(page),
            Action::Mute => self.set_mute(!self.muted()),
            Action::AudioFix => {
                let v = i64::from(self.value("audiofix") == 0);
                self.set_value("audiofix", v);
                self.apply_audio_fix();
                self.changed();
            }
            Action::Wifi => {
                let on = !self.wifi_on();
                match CAPS.wifi {
                    WifiControl::None => return,
                    WifiControl::Onion => {
                        self.set_value("wifi", i64::from(on));
                        // Onion's network script reads the key from the file.
                        self.save_now();
                    }
                    // Kiln starts Wi-Fi again at its next start when the value
                    // is on. The save also pushes it to system.json, where
                    // the stock MainUI reads it.
                    #[cfg(feature = "miyoo")]
                    WifiControl::Stock => {
                        self.set_value("wifi", i64::from(on));
                        self.save_now();
                    }
                    #[cfg(feature = "rg35xxsp")]
                    WifiControl::NetworkManager => self.status.wifi_enabled = on,
                }
                self.status.wifi = net::Wifi::default();
                self.saved.clear();
                self.available.clear();
                self.net.send(Command::SetWifi(on));
                if on {
                    self.toast(tr!("Turning on Wi-Fi…"));
                    self.scan();
                } else {
                    self.toast(tr!("Wi-Fi off"));
                }
            }
            Action::Hotspot => {
                if self.value("wifi") == 0 {
                    self.toast(tr!("Turn on Wi-Fi first"));
                } else {
                    let on = !self.status.hotspot;
                    self.status.hotspot = on;
                    self.net.send(Command::SetHotspot(on));
                    self.toast(if on {
                        tr!("Starting hotspot…")
                    } else {
                        tr!("Hotspot off")
                    });
                }
            }
            Action::Service(_) | Action::ServiceAuth(_) | Action::Vnc | Action::SambaShare(_)
                if self.value("wifi") == 0 =>
            {
                self.toast(tr!("Turn on Wi-Fi first"));
            }
            Action::Service(service) => {
                let on = !self.status.services.is_on(service);
                self.status.services.set_on(service, on);
                self.net.send(Command::SetService(service, on));
                if on && service == Service::Smbd {
                    self.load_shares();
                }
                self.service_toast(service.label(), on);
            }
            Action::ServiceAuth(service) => {
                let on = !self.status.services.has_auth(service);
                self.status.services.set_auth(service, on);
                self.net.send(Command::SetAuth(service, on));
                self.toast(if on {
                    tr!("{service} authentication on", service = service.label())
                } else {
                    tr!("{service} authentication off", service = service.label())
                });
            }
            Action::Vnc => {
                let on = !self.status.services.vnc;
                self.status.services.vnc = on;
                self.net.send(Command::SetVnc {
                    on,
                    fps: services::vnc_fps(&self.paths.config_dir),
                    restart: false,
                });
                self.service_toast("VNC", on);
            }
            Action::VncFps => {}
            Action::SambaShare(section) => self.set_share(&section),
            Action::StopServicesInGames => {
                let keep = !self.status.services.keep_alive;
                match services::set_flag(&self.paths.config_dir, services::KEEP_ALIVE_FLAG, keep) {
                    Ok(()) => self.status.services.keep_alive = keep,
                    Err(e) => {
                        tracing::warn!("{}: {e}", services::KEEP_ALIVE_FLAG);
                        self.toast(tr!("Could not save the settings"));
                    }
                }
            }
            Action::SetTimeZone(zone) => self.set_time_zone(&zone),
            Action::SetLanguage(file) => {
                if self.settings().language_file() != file {
                    self.change_setting(Change::Language(file.clone()));
                    i18n::set_language(&file);
                    self.rebuild();
                }
            }
            Action::Reset => {
                self.dialog = Some(Dialog {
                    title: tr!("Reset settings?").into(),
                    text: tr!(
                        "Volume, display, sleep timer and language go back to their defaults. \
                         Wi-Fi networks and the SD card stay as they are."
                    )
                    .into(),
                    options: opts(vec![
                        (tr!("Cancel"), None),
                        (tr!("Reset"), Some(Confirm::Reset)),
                    ]),
                    selected: 0,
                });
            }
            Action::Launch(i) => self.launch(i),
            Action::FolderSystem(id) => self.toggle_folder_system(id),
            Action::FolderSystemsAuto => self.auto_folder_systems(),
            Action::FolderEmulator(id) => self.set_folder_emulator(id),
            Action::RunApp(i) => {
                if let Some(app) = self.apps.get(i).cloned() {
                    self.open_app(app);
                }
            }
            Action::PlayListed(i) => self.play_listed(i),
            Action::Enable(i) => self.ask_enable(i),
            Action::Saved(id) => self.connect_saved(id),
            Action::Available(ssid) => {
                let Some(a) = self.available.iter().find(|a| a.ssid == ssid).cloned() else {
                    return;
                };
                if let Some(s) = self.saved.iter().find(|s| s.ssid == a.ssid) {
                    self.connect_saved(s.id.clone());
                    return;
                }
                match a.security {
                    Security::Open => self.connect(a.ssid, None, false),
                    Security::Psk => {
                        let prompt = tr!("Password for {ssid}", ssid = a.ssid);
                        self.osk = Some((Osk::new(prompt, ""), Typing::Password { ssid: a.ssid }));
                    }
                    Security::Other => self.toast(tr!("This network's security is not supported")),
                }
            }
            Action::Scan => {
                if !self.scanning {
                    self.scan();
                }
            }
            Action::AddHidden => {
                self.osk = Some((Osk::new(tr!("Network name (SSID)"), ""), Typing::HiddenSsid));
            }
            Action::Remote(n) => self.activate_remote(n),
            Action::PlayFound(i) => {
                if let Some(rom) = self.stack.last().and_then(|f| f.found.get(i)).cloned() {
                    self.start_game(&rom);
                }
            }
            Action::Patch(i) => self.inspect_patch(i),
            Action::LocalFile(i) => self.local_file_menu(i),
            Action::Job(id) => self.job_menu(id),
            Action::FetchLists => self.fetch_lists(),
            Action::Downloads => self.set_downloads(!self.settings().downloads_offered()),
            Action::MainInterface => self.ask_main_interface(),
            Action::Update => self.activate_update(),
            Action::UpdateCheck => self.toggle_update_check(),
            Action::ScreenScraper => self.ask_screenscraper_user(),
            Action::SyncStorage | Action::SyncPassword | Action::ConsoleName => {
                self.on_sync_action(&action);
            }
            Action::SyncStates => self.toggle_sync_states(),
            Action::SaveSync => self.toggle_save_sync(),
            Action::SyncConflict(i) => self.ask_conflict(i),
            Action::KeepAll(keep) => self.ask_keep_all(keep),
            Action::SyncAll => self.sync_all(),
            Action::ImageBeside
            | Action::ImageBackground
            | Action::ShowNetwork
            | Action::GamesFirst
            | Action::BatteryStyle
            | Action::Theme
            | Action::Accent => self.change_interface_setting(&action, true),
            Action::GroupVariants
            | Action::HideCategory(_)
            | Action::RemoteArt
            | Action::MaxDownloads => {
                self.change_download_setting(&action, 0);
            }
        }
    }

    /// False, with a toast, while a package is being enabled or disabled.
    fn job_idle(&mut self) -> bool {
        let Some(job) = &self.job else {
            return true;
        };
        let label = &job.package.label;
        let text = if job.enable {
            tr!("Wait until {label} is enabled", label)
        } else {
            tr!("Wait until {label} is disabled", label)
        };
        self.toast(text);
        false
    }

    fn ask_enable(&mut self, index: usize) {
        let Some(p) = self.packages.get(index).cloned() else {
            return;
        };
        if !self.job_idle() {
            return;
        }
        self.dialog = Some(Dialog {
            title: tr!("Enable {label}?", label = p.label),
            text: tr!(
                "Package Manager's \"{package}\" package is copied to the SD card. \
                 MainUI shows it from its next start.",
                package = p.dir
            ),
            options: opts(vec![
                (tr!("Cancel"), None),
                (tr!("Enable"), Some(Confirm::Enable(p))),
            ]),
            selected: 0,
        });
    }

    fn ask_disable(&mut self, index: usize) {
        let Some((emu, _)) = self.emulators.get(index) else {
            return;
        };
        let id = emu.emulator.strip_prefix("Emu/").unwrap_or(&emu.emulator);
        let Some(p) = packages::find(&self.paths.packages_emu, id) else {
            self.toast(tr!(
                "{system} was not installed by Package Manager",
                system = emu.label
            ));
            return;
        };
        if !self.job_idle() {
            return;
        }
        self.dialog = Some(Dialog {
            title: tr!("Disable {label}?", label = p.label),
            text: tr!(
                "Package Manager's files for this system are removed from the SD card. \
                 ROMs, saves and images stay."
            )
            .into(),
            options: opts(vec![
                (tr!("Cancel"), None),
                (tr!("Disable"), Some(Confirm::Disable(p))),
            ]),
            selected: 0,
        });
    }

    /// The game at `index` of the current folder.
    fn folder_rom(&self, index: usize) -> Option<Rom> {
        let frame = self.stack.last()?;
        let Page::Folder { emu, path } = &frame.page else {
            return None;
        };
        let (emu, _) = self.emulators.get(*emu)?;
        match frame.entries.get(index)? {
            Entry::Game { file, title, root } => Some(Rom::new(emu, *root, path, file, title)),
            Entry::Folder(_) => None,
        }
    }

    /// A or LEFT/RIGHT on an Interface setting. `forward` picks the next
    /// image type, battery style or accent colour, or the previous one.
    fn change_interface_setting(&mut self, action: &Action, forward: bool) {
        let saved = match action {
            Action::ImageBeside | Action::ImageBackground => {
                // The images decoded so far are of the old types.
                self.art_requested = None;
                self.art_shown = None;
                if matches!(action, Action::ImageBeside) {
                    self.change_setting(Change::BesideImage { forward })
                } else {
                    self.change_setting(Change::BackgroundImage { forward })
                }
            }
            Action::ShowNetwork => self.change_setting(Change::ShowNetwork),
            Action::GamesFirst => {
                self.games_stale = true;
                self.change_setting(Change::GamesFirst)
            }
            Action::BatteryStyle => self.change_setting(Change::Battery { forward }),
            Action::Theme => self.change_setting(Change::Theme),
            Action::Accent => self.change_setting(Change::Accent { forward }),
            _ => return,
        };
        if !saved {
            self.toast(tr!("Could not save the settings"));
        }
    }

    /// The game on the SD card of a row with `action`.
    fn action_rom(&self, action: &Action) -> Option<Rom> {
        match *action {
            Action::Launch(i) => self.folder_rom(i),
            Action::PlayListed(i) => self.listed.get(i).cloned(),
            Action::PlayFound(i) => self.stack.last()?.found.get(i).cloned(),
            _ => None,
        }
    }

    /// The image file of the selected game, if it has one, and the game file
    /// to show in its place when the image file is missing.
    fn current_art(&self) -> Option<(PathBuf, Option<PathBuf>)> {
        let action = self.current()?.action.clone();
        if let Some(rom) = self.action_rom(&action) {
            return Some((rom.imgpath.clone(), art::cart_candidate(&rom.rompath)));
        }
        match action {
            Action::Remote(n) => {
                let (system, stem) = self.remote_art_game(n)?;
                Some((
                    thumbs::remote_image_path(&self.finder.paths, system, &stem, ArtKind::Boxart),
                    None,
                ))
            }
            _ => None,
        }
    }

    /// Notes the selected game and shows its images that are already
    /// decoded: the one of the beside choice in the half of the list away
    /// from the selected row, the one of the background choice behind the
    /// list. Loading waits for [`ART_DELAY`] in [`App::request_art`].
    fn render_art(&mut self, visible: usize) {
        let (wanted, cart) = self.current_art().unzip();
        // The worker names a game by its box art file without `..`.
        let wanted = wanted.map(|p| crate::finder::model::paths::lexical(&p));
        if wanted.as_ref() != self.art_wanted.as_ref().map(|(p, _)| p) {
            self.art_wanted = wanted.map(|p| (p, Instant::now()));
            self.art_cart = cart.flatten();
            self.art_remote = match self.current().map(|i| i.action.clone()) {
                Some(Action::Remote(n)) => self.remote_art_game(n),
                _ => None,
            };
        }
        let shown = self
            .art_shown
            .as_ref()
            .filter(|(key, _)| self.art_wanted.as_ref().is_some_and(|(w, _)| w == key));
        let image = |choice: ImageChoice| {
            let (key, images) = shown?;
            let path = thumbs::in_kind_dir(key, choice.kind()?);
            images
                .iter()
                .find(|(p, _)| *p == path)
                .and_then(|(_, image)| image.clone())
        };
        let settings = self.settings();
        let beside = image(settings.beside_image());
        let back = image(settings.background_image());
        // The placeholder stands for the image of the beside choice, or of
        // the background one in the info panel when beside is None.
        let placeholder = if settings.beside_image() == ImageChoice::None {
            settings.background_image()
        } else {
            settings.beside_image()
        };
        self.ui
            .set_art_beside(settings.beside_image() != ImageChoice::None);
        let state = self.art_state(placeholder);
        self.ui.set_art_state(state as i32);
        // An image that is on its way: the selection still moves, the file
        // decodes, or the download waits or runs. The info panel keeps its
        // place, so that the text does not move when it arrives.
        let coming = beside.is_none()
            && back.is_none()
            && match state {
                ArtState::Queued | ArtState::Fetching => true,
                ArtState::None => self.art_wanted.is_some() && placeholder.kind().is_some(),
                ArtState::Missing | ArtState::Error => false,
            };
        self.ui.set_art_coming(coming);
        match &back {
            Some(image) => {
                self.ui.set_art_back(image.clone());
                self.ui.set_art_back_visible(true);
            }
            None => self.ui.set_art_back_visible(false),
        }
        // The info panel shows the image beside the list, or the background
        // one when there is none.
        let row = self.ui.get_selected_row().max(0) as usize;
        self.ui.set_art_top(row * 2 >= visible);
        match beside.or(back) {
            Some(image) => {
                self.ui.set_art(image);
                self.ui.set_art_visible(true);
            }
            None => self.ui.set_art_visible(false),
        }
    }

    /// What the place of the selected game's image of `choice` shows when
    /// the image is not decoded.
    fn art_state(&self, choice: ImageChoice) -> ArtState {
        let (Some((key, _)), Some(kind)) = (&self.art_wanted, choice.kind()) else {
            return ArtState::None;
        };
        // While the selection moves, the place stays empty.
        if self.art_requested.as_ref() != Some(key) {
            return ArtState::None;
        }
        let path = thumbs::in_kind_dir(key, kind);
        let decoded = self
            .art_shown
            .as_ref()
            .filter(|(k, _)| k == key)
            .and_then(|(_, images)| images.iter().find(|(p, _)| *p == path));
        match decoded {
            Some((_, Some(_))) => return ArtState::None,
            Some((_, None)) => return ArtState::Error,
            None => {}
        }
        if self.art_fetching.as_ref() == Some(key) {
            ArtState::Fetching
        } else if self.art_queued.contains_key(key) {
            ArtState::Queued
        } else if self.art_pending.contains(&path) {
            ArtState::None
        } else if self.art_failed.contains(key) {
            ArtState::Error
        } else {
            ArtState::Missing
        }
    }

    /// Asks the loader for the selected game's images once the selection
    /// has stayed on it for [`ART_DELAY`].
    fn request_art(&mut self) {
        let Some((path, since)) = &self.art_wanted else {
            return;
        };
        if since.elapsed() < ART_DELAY || self.art_requested.as_ref() == Some(path) {
            return;
        }
        let path = path.clone();
        if self.remote_art_fetch(&path) {
            if self
                .art_wanted
                .as_ref()
                .is_some_and(|(_, since)| since.elapsed() < REMOTE_ART_DELAY)
            {
                return;
            }
            self.art_requested = Some(path.clone());
            self.art_remote_asked.insert(path.clone());
            if let Some((system, stem)) = self.art_remote.clone() {
                self.finder
                    .send_command(crate::finder::worker::Command::FetchRemoteArt { system, stem });
                self.art_queued.insert(path, system.id);
            }
            return;
        }
        let images: Vec<art::Request> = self
            .settings()
            .art_kinds()
            .into_iter()
            .map(|kind| {
                // A PICO-8 cart stands in for the box art only.
                let cart = self.art_cart.clone().filter(|_| kind == ArtKind::Boxart);
                (thumbs::in_kind_dir(&path, kind), cart)
            })
            .filter(|(file, cart)| cart.is_some() || file.is_file())
            .collect();
        self.art_requested = Some(path);
        self.art_pending = images.iter().map(|(file, _)| file.clone()).collect();
        if let Some(loader) = &self.art
            && !images.is_empty()
        {
            loader.request(images);
        }
    }

    /// Whether the selected game, whose box art file is `path`, has images
    /// to fetch: a game to download with an image of the chosen types not in
    /// the cache yet.
    fn remote_art_fetch(&self, path: &std::path::Path) -> bool {
        self.art_remote.is_some()
            && self.settings().remote_art_wanted()
            && !self.art_remote_asked.contains(path)
            && self.online()
            && self
                .settings()
                .art_kinds()
                .into_iter()
                .any(|kind| !thumbs::in_kind_dir(path, kind).is_file())
    }

    /// The worker starts fetching the images of the game of `key`.
    fn on_art_started(&mut self, key: PathBuf) {
        self.art_queued.remove(&key);
        self.art_failed.remove(&key);
        self.art_fetching = Some(key);
    }

    /// The worker is done with the images of the game of `key`: they are
    /// loaded again if the game is selected.
    fn on_art_finished(&mut self, key: PathBuf, failed: bool) {
        self.art_queued.remove(&key);
        if self.art_fetching.as_ref() == Some(&key) {
            self.art_fetching = None;
        }
        if self.art_wanted.as_ref().is_some_and(|(w, _)| *w == key) {
            self.art_requested = None;
        }
        if failed {
            self.art_failed.insert(key);
        }
    }

    /// When [`App::request_art`] has to look again.
    fn art_due(&self) -> Option<Instant> {
        let (path, since) = self.art_wanted.as_ref()?;
        if self.art_requested.as_ref() == Some(path) {
            return None;
        }
        Some(if self.remote_art_fetch(path) {
            *since + REMOTE_ART_DELAY
        } else {
            *since + ART_DELAY
        })
    }

    /// Takes the images the loader finished. True if one is now shown.
    fn check_art(&mut self) -> bool {
        let Some(loader) = &self.art else {
            return false;
        };
        let mut changed = false;
        for (path, loaded) in loader.finished() {
            let Some(key) = &self.art_requested else {
                continue;
            };
            self.art_pending.retain(|p| *p != path);
            if !ArtKind::ALL
                .into_iter()
                .any(|kind| thumbs::in_kind_dir(key, kind) == path)
            {
                continue;
            }
            if self.art_shown.as_ref().is_none_or(|(k, _)| k != key) {
                self.art_shown = Some((key.clone(), Vec::new()));
            }
            if let Some((_, images)) = &mut self.art_shown {
                images.retain(|(p, _)| *p != path);
                match loaded {
                    art::Loaded::Image(d) => images.push((path, Some(d.to_slint()))),
                    art::Loaded::Broken => images.push((path, None)),
                    art::Loaded::Missing => {}
                }
            }
            changed = true;
        }
        changed
    }

    /// Stems of the games in the current folder other than `index`.
    fn other_stems(&self, index: usize) -> Vec<String> {
        let Some(frame) = self.stack.last() else {
            return Vec::new();
        };
        frame
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .filter_map(|(_, e)| match e {
                Entry::Game { file, .. } => {
                    Some(crate::library::games::game_stem(std::path::Path::new(file)))
                }
                Entry::Folder(_) => None,
            })
            .collect()
    }

    fn ask_remove(&mut self, index: usize, purge: bool) {
        let Some(rom) = self.folder_rom(index) else {
            return;
        };
        let plan = if purge {
            let others = self.other_stems(index);
            let others: Vec<&str> = others.iter().map(String::as_str).collect();
            removal::purge_plan(&self.paths, &rom, &others)
        } else {
            removal::delete_plan(&rom.rompath)
        };
        let n = plan.files.len();
        let files = trn!("{n} file", "{n} files", n);
        let (title, text, button) = if purge {
            (
                tr!("Purge {label}?", label = rom.label),
                tr!(
                    "Deletes {files}: the game and what belongs to it, such as saves, states, \
                     its image, screenshots and per-game settings. It also leaves the \
                     favourites and the recent games.",
                    files
                ),
                tr!("Purge"),
            )
        } else {
            (
                tr!("Delete {label}?", label = rom.label),
                tr!(
                    "Deletes {files}: only the game, with its tracks or discs if it has \
                     them, and it leaves the favourites and the recent games. Saves, \
                     states, its image and screenshots stay.",
                    files
                ),
                tr!("Delete"),
            )
        };
        self.dialog = Some(Dialog {
            title,
            text,
            options: opts(vec![
                (tr!("Cancel"), None),
                (button, Some(Confirm::Remove(rom.label, plan, purge))),
            ]),
            selected: 0,
        });
    }

    /// Carries out a removal confirmed in [`App::ask_remove`] and reads the
    /// folder again.
    fn remove(&mut self, label: &str, plan: &removal::Plan, purge: bool) {
        let Some(Page::Folder { emu, path }) = self.stack.last().map(|f| f.page.clone()) else {
            return;
        };
        let Some((e, _)) = self.emulators.get(emu) else {
            return;
        };
        let result = removal::apply(&self.paths, e, plan);
        let entries = games::list(e, &path, Some(&self.paths.arcade_names));
        match result {
            Ok(_) if purge => self.toast(tr!("{label} purged", label)),
            Ok(_) => self.toast(tr!("{label} deleted", label)),
            Err(err) => {
                tracing::warn!("removing {label}: {err}");
                self.toast(tr!("Could not delete {label}", label));
            }
        }
        if let Some(frame) = self.stack.last_mut() {
            frame.entries = entries;
        }
        // The counts on Games change.
        self.games_stale = true;
    }

    /// SELECT on a system in Games, a game or a favourite: a menu with what
    /// can be done to it.
    fn context_menu(&mut self) {
        let action = self.current().map(|i| i.action.clone());
        match action {
            Some(Action::Launch(i)) => {
                let Some(rom) = self.folder_rom(i) else {
                    return;
                };
                let favourite = if favourites::contains(&self.paths.favourites, &rom.rompath) {
                    (
                        tr!("Remove from favourites"),
                        Confirm::RemoveFavourite(rom.rompath.clone()),
                    )
                } else {
                    (tr!("Add to favourites"), Confirm::AddFavourite(rom.clone()))
                };
                let file = match self.stack.last().and_then(|f| f.entries.get(i)) {
                    Some(Entry::Game { file, .. }) => file.clone(),
                    _ => return,
                };
                let mut options = opts(vec![
                    (tr!("Play"), Some(Confirm::Play(i))),
                    (favourite.0, Some(favourite.1)),
                ]);
                options.extend(self.game_patches_option(&file));
                options.extend(self.game_sbi_option(&rom.rompath));
                options.extend(self.game_media_option());
                options.extend(self.delete_states_option(&rom));
                options.extend(opts(vec![
                    (tr!("Delete"), Some(Confirm::AskRemove(i, false))),
                    (tr!("Purge"), Some(Confirm::AskRemove(i, true))),
                ]));
                self.dialog = Some(Dialog {
                    title: rom.label,
                    text: String::new(),
                    options,
                    selected: 0,
                });
                return;
            }
            Some(Action::Remote(n)) => {
                self.remote_menu(n);
                return;
            }
            Some(Action::Job(id)) => {
                self.job_menu(id);
                return;
            }
            Some(Action::LocalFile(i)) => {
                self.local_file_menu(i);
                return;
            }
            Some(Action::Open(Page::Content(rel))) => {
                self.folder_menu(rel);
                return;
            }
            Some(Action::PlayFound(i)) => {
                let Some(rom) = self.stack.last().and_then(|f| f.found.get(i)) else {
                    return;
                };
                let favourite = if favourites::contains(&self.paths.favourites, &rom.rompath) {
                    (
                        tr!("Remove from favourites"),
                        Confirm::RemoveFavourite(rom.rompath.clone()),
                    )
                } else {
                    (tr!("Add to favourites"), Confirm::AddFavourite(rom.clone()))
                };
                let mut options = opts(vec![
                    (tr!("Play"), Some(Confirm::StartGame(rom.clone()))),
                    (favourite.0, Some(favourite.1)),
                ]);
                let title = rom.label.clone();
                options.extend(self.game_media_option());
                self.dialog = Some(Dialog {
                    title,
                    text: String::new(),
                    options,
                    selected: 0,
                });
                return;
            }
            Some(Action::PlayListed(i)) => {
                let Some(rom) = self.listed.get(i) else {
                    return;
                };
                let mut options = opts(vec![(tr!("Play"), Some(Confirm::PlayListed(i)))]);
                let favourite = self.page() == Page::Favourites
                    || favourites::contains(&self.paths.favourites, &rom.rompath);
                options.push(if favourite {
                    (
                        tr!("Remove from favourites").into(),
                        Some(Confirm::RemoveFavourite(rom.rompath.clone())),
                    )
                } else {
                    (
                        tr!("Add to favourites").into(),
                        Some(Confirm::AddFavourite(rom.clone())),
                    )
                });
                if self.page() == Page::Recent {
                    options.push((
                        tr!("Remove from recent").into(),
                        Some(Confirm::RemoveRecent(rom.rompath.clone())),
                    ));
                }
                let title = rom.label.clone();
                options.extend(self.game_media_option());
                self.dialog = Some(Dialog {
                    title,
                    text: String::new(),
                    options,
                    selected: 0,
                });
                return;
            }
            _ => {}
        }
        if self.page() != Page::Games {
            return;
        }
        match action {
            Some(Action::Open(page @ Page::Folder { emu, .. })) => {
                let Some((e, _)) = self.emulators.get(emu) else {
                    return;
                };
                let mut options = opts(vec![(tr!("Open"), Some(Confirm::Open(page)))]);
                if let Some(system) = RomFolder::by_id(&e.id) {
                    options.extend(opts(vec![
                        (
                            tr!("Fetch missing images"),
                            Some(Confirm::AskFetchArt(system)),
                        ),
                        (
                            tr!("Fetch game information"),
                            Some(Confirm::AskFetchInfo(system)),
                        ),
                    ]));
                    if self.settings().downloads_offered() {
                        options.extend(opts(vec![(
                            tr!("Refresh download list"),
                            Some(Confirm::RefreshIndex(system)),
                        )]));
                    }
                }
                // The package of the folder's emulator, else the one not
                // installed that makes the folder.
                let installed = e
                    .emulator
                    .strip_prefix("Emu/")
                    .and_then(|id| packages::find(&self.paths.packages_emu, id));
                let missing = self.packages.iter().position(|p| p.has_rom_folder(&e.id));
                if installed.is_some() {
                    options.push((tr!("Disable").into(), Some(Confirm::AskDisable(emu))));
                } else if let Some(i) = missing {
                    options.push((tr!("Enable").into(), Some(Confirm::AskEnable(i))));
                }
                options.extend(self.sync_saves_option(emu));
                self.dialog = Some(Dialog {
                    title: e.label.clone(),
                    text: if installed.is_some() || missing.is_some() {
                        String::new()
                    } else {
                        tr!("Not installed by Package Manager").into()
                    },
                    options,
                    selected: 0,
                });
            }
            Some(Action::Enable(i)) => {
                let Some(p) = self.packages.get(i) else {
                    return;
                };
                self.dialog = Some(Dialog {
                    title: p.label.clone(),
                    text: String::new(),
                    options: opts(vec![(tr!("Enable"), Some(Confirm::AskEnable(i)))]),
                    selected: 0,
                });
            }
            _ => {}
        }
    }

    /// Enables or disables `package` on a thread, because copying a large
    /// package (the DS emulator is 46 MB) takes a while.
    fn start_job(&mut self, package: Package, enable: bool) {
        let (tx, rx) = mpsc::channel();
        let paths = self.paths.clone();
        let waker = self.net.waker();
        let p = package.clone();
        let spawned = std::thread::Builder::new()
            .name("package".into())
            .spawn(move || {
                let r = if enable {
                    packages::install(&paths, &p)
                } else {
                    packages::uninstall(&paths, &p)
                };
                let _ = tx.send(r);
                waker.notify();
            });
        let job = Job {
            package,
            enable,
            rx,
        };
        match spawned {
            Ok(_) => {
                self.toast(job.started());
                self.job = Some(job);
            }
            Err(e) => {
                tracing::warn!("package thread: {e}");
                self.toast(job.failed());
            }
        }
    }

    /// Handles the end of a job started by [`App::start_job`].
    fn check_job(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };
        let result = match job.rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(std::io::Error::other("package thread stopped"))
            }
        };
        let Some(job) = self.job.take() else {
            return false;
        };
        let label = &job.package.label;
        match result {
            Ok(()) => self.toast(job.done()),
            Err(e) => {
                let verb = if job.enable { "enabling" } else { "disabling" };
                tracing::warn!("{verb} {label}: {e}");
                self.toast(job.failed());
            }
        }
        // The settings of a folder show its emulator, so they are read
        // again too. `refresh_games` moves the folder pages to the new
        // order of `emulators`.
        if matches!(self.page(), Page::Games | Page::FolderEmulator { .. }) {
            self.refresh_games();
            self.built_for = None;
        } else {
            self.games_stale = true;
        }
        true
    }

    /// Starts the game at `index` of the current folder and exits.
    fn launch(&mut self, index: usize) {
        let Some(frame) = self.stack.last() else {
            return;
        };
        let Page::Folder { emu, path } = &frame.page else {
            return;
        };
        let (Some((emu, _)), Some(Entry::Game { file, title, root })) =
            (self.emulators.get(*emu), frame.entries.get(index))
        else {
            return;
        };
        if emu.emulator.is_empty() {
            let settings = self.folder_tabs(frame).len().saturating_sub(1);
            self.toast(tr!(
                "No emulator runs this folder: choose one in its settings"
            ));
            if let Some(frame) = self.stack.last_mut() {
                frame.tab = settings;
                frame.selected = 0;
                frame.scroll = 0;
            }
            self.built_for = None;
            self.rebuild();
            return;
        }
        let rom = Rom::new(emu, *root, path, file, title);
        self.start_game(&rom);
    }

    /// The games of a Recent or Favourites page. The recent list may name a
    /// game more than once; only its latest line counts.
    fn load_listed(&self, page: &Page) -> Vec<Rom> {
        match page {
            Page::Recent => {
                let mut seen = std::collections::HashSet::new();
                favourites::load(games::recent_file(&self.paths))
                    .into_iter()
                    .filter(|r| seen.insert(r.rompath.clone()))
                    .collect()
            }
            Page::Favourites => favourites::load(&self.paths.favourites),
            _ => Vec::new(),
        }
    }

    fn reload_listed(&mut self) {
        let page = self.page();
        if matches!(page, Page::Recent | Page::Favourites) {
            self.listed = self.load_listed(&page);
        }
    }

    fn play_listed(&mut self, index: usize) {
        let Some(rom) = self.listed.get(index).cloned() else {
            return;
        };
        if !rom.rompath.exists() {
            self.toast(tr!("The game is not on the SD card any more"));
            return;
        }
        self.start_game(&rom);
    }

    fn connect_saved(&mut self, id: String) {
        let connected =
            self.status.wifi.connected() && self.saved.iter().any(|s| s.id == id && s.current);
        if connected {
            self.toast(tr!("Already connected"));
        } else {
            self.net.send(Command::ConnectSaved(id));
            self.toast(tr!("Connecting…"));
        }
    }

    fn connect(&mut self, ssid: String, psk: Option<String>, hidden: bool) {
        self.toast(tr!("Connecting to {ssid}…", ssid));
        self.net.send(Command::Connect { ssid, psk, hidden });
    }

    fn on_typed(&mut self, typing: Typing, text: String) {
        match typing {
            Typing::HiddenSsid => {
                if !text.is_empty() {
                    let prompt = tr!(
                        "Password for {ssid}, empty for an open network",
                        ssid = text
                    );
                    self.osk = Some((Osk::new(prompt, ""), Typing::HiddenPassword { ssid: text }));
                }
            }
            // An empty password means an open hidden network.
            Typing::HiddenPassword { ssid } if text.is_empty() => self.connect(ssid, None, true),
            Typing::Password { ssid } if text.is_empty() => {
                let prompt = tr!("Password for {ssid}", ssid);
                self.osk = Some((Osk::new(prompt, ""), Typing::Password { ssid }));
            }
            Typing::Search { .. } => self.set_query(text),
            Typing::ScreenScraperUser => self.ask_screenscraper_password(text),
            Typing::ScreenScraperPassword { user } => self.set_screenscraper_account(user, text),
            Typing::SyncUrl | Typing::SyncPassword { .. } | Typing::ConsoleName => {
                self.on_sync_typed(typing, text);
            }
            Typing::Password { ref ssid } | Typing::HiddenPassword { ref ssid } => {
                let hidden = matches!(typing, Typing::HiddenPassword { .. });
                if wpa::valid_passphrase(&text) {
                    self.connect(ssid.clone(), Some(text), hidden);
                } else {
                    self.toast(tr!("The password must be 8 to 63 characters"));
                    let prompt = tr!("Password for {ssid}", ssid);
                    self.osk = Some((Osk::new(prompt, text), typing));
                }
            }
        }
    }

    fn confirm(&mut self, confirm: Confirm) {
        match confirm {
            Confirm::Reset => {
                self.reset_system();
                self.stage_setting(Change::Language(String::new()));
                i18n::set_language("");
                self.save_now();
                self.toast(tr!("Settings reset"));
            }
            Confirm::Forget(id) => self.net.send(Command::Forget(id)),
            Confirm::Open(page) => self.open(page),
            Confirm::Play(i) => self.launch(i),
            Confirm::AskRemove(i, purge) => self.ask_remove(i, purge),
            Confirm::Remove(label, plan, purge) => self.remove(&label, &plan, purge),
            Confirm::AskDeleteStates(rom) => self.ask_delete_states(&rom),
            Confirm::DeleteStates(rom, remote) => self.delete_states(&rom, remote),
            Confirm::KeepCopy(keep) => {
                if let Some(rom) = self.keep_copy(keep) {
                    self.hand_over_game(&rom);
                }
            }
            Confirm::KeepAll(keep) => self.keep_all(keep),
            Confirm::SyncSaves(emu) => self.sync_folder(emu),
            Confirm::SyncClock(rom) => {
                if !self.launch_sync(&rom, true) {
                    self.hand_over_game(&rom);
                }
            }
            Confirm::PlayListed(i) => self.play_listed(i),
            Confirm::AddFavourite(rom) => match favourites::add(&self.paths.favourites, &rom) {
                Ok(()) => self.toast(tr!("Added to favourites")),
                Err(e) => {
                    tracing::warn!("favourites: {e}");
                    self.toast(tr!("Could not change the favourites"));
                }
            },
            Confirm::RemoveFavourite(rompath) => {
                match favourites::remove(&self.paths.favourites, &rompath) {
                    Ok(()) => self.toast(tr!("Removed from favourites")),
                    Err(e) => {
                        tracing::warn!("favourites: {e}");
                        self.toast(tr!("Could not change the favourites"));
                    }
                }
                self.reload_listed();
            }
            Confirm::RemoveRecent(rompath) => {
                let file = games::recent_file(&self.paths).to_owned();
                match favourites::remove(&file, &rompath) {
                    Ok(()) => self.toast(tr!("Removed from recent")),
                    Err(e) => {
                        tracing::warn!("{}: {e}", file.display());
                        self.toast(tr!("Could not change the recent games"));
                    }
                }
                self.reload_listed();
            }
            Confirm::AskEnable(i) => self.ask_enable(i),
            Confirm::AskDisable(i) => self.ask_disable(i),
            Confirm::Enable(p) => {
                if self.job_idle() {
                    self.start_job(p, true);
                }
            }
            Confirm::Disable(p) => {
                if self.job_idle() {
                    self.start_job(p, false);
                }
            }
            Confirm::SetMainInterface(on) => self.set_main_interface(on),
            Confirm::InstallUpdate(release) => self.install_update(release),
            other => {
                self.confirm_download_action(other);
            }
        }
    }

    // Input

    fn move_selection(&mut self, down: bool, page_jump: bool) {
        let step = if page_jump {
            self.ui.get_visible_rows().max(1) as usize
        } else {
            1
        };
        let len = self.row_count();
        let selected = self.stack.last().map_or(0, |l| l.selected);
        if let Some(next) = next_row(len, selected, down, step, |i| self.selectable_row(i))
            && let Some(level) = self.stack.last_mut()
        {
            level.selected = next;
        }
    }

    /// L2/R2: the first row of the previous or next initial letter.
    fn jump_letter(&mut self, forward: bool) {
        let len = self.row_count();
        let selected = self.stack.last().map_or(0, |l| l.selected);
        let next = jump_letter(
            len,
            selected,
            forward,
            |i| self.selectable_row(i),
            |i| initial_of(self.row_title(i)),
        );
        if let Some(level) = self.stack.last_mut() {
            level.selected = next;
        }
    }

    /// Home and Games show their rows as a grid of cards, two per line.
    fn grid_page(&self) -> bool {
        matches!(self.page(), Page::Home | Page::Games)
    }

    /// The lines of cards a grid page shows at once. Home has few cards and
    /// makes them taller.
    fn grid_lines(&self) -> usize {
        if self.page() == Page::Home { 3 } else { 4 }
    }

    /// The line and column of each row of a grid page.
    fn grid_cells(&self) -> Vec<(usize, usize)> {
        grid_layout(
            (0..self.row_count())
                .map(|i| self.items.get(i).is_some_and(|it| it.kind == Kind::Header)),
        )
    }

    /// The icon that `ui/app.slint` draws on the card of a row.
    fn row_icon(&self, action: &Action) -> i32 {
        match action {
            Action::Open(Page::Folder { emu, .. }) => self
                .emulators
                .get(*emu)
                .map_or(GENERIC_ICON, |(e, _)| folder_icon(&e.id)),
            Action::Enable(i) => self
                .packages
                .get(*i)
                .map_or(GENERIC_ICON, |p| system_icon(&p.id)),
            _ => home_icon(action),
        }
    }

    /// Moves the selection on a grid page by `dx` cards along the line or
    /// `dy` lines.
    fn move_grid(&mut self, dx: i32, dy: i32) {
        let cells = self.grid_cells();
        let selected = self.stack.last().map_or(0, |l| l.selected);
        let next = grid_move(&cells, selected, dx, dy, |i| self.selectable_row(i));
        if let Some(level) = self.stack.last_mut() {
            level.selected = next;
        }
    }

    fn on_list_key(&mut self, code: u16, repeat: bool) {
        if self.grid_page() {
            match code {
                keys::UP => return self.move_grid(0, -1),
                keys::DOWN => return self.move_grid(0, 1),
                keys::LEFT => return self.move_grid(-1, 0),
                keys::RIGHT => return self.move_grid(1, 0),
                _ => {}
            }
        }
        match code {
            keys::UP => self.move_selection(false, false),
            keys::DOWN => self.move_selection(true, false),
            // A held shoulder button does not run through the tabs.
            keys::L1 | keys::R1 if !self.page_tabs().0.is_empty() => {
                if !repeat {
                    self.switch_tab(code == keys::R1);
                }
            }
            keys::L1 => self.move_selection(false, true),
            keys::R1 => self.move_selection(true, true),
            keys::L2 => self.jump_letter(false),
            keys::R2 => self.jump_letter(true),
            keys::LEFT if self.info_open() && self.on_game_row() => self.scroll_info(-1),
            keys::RIGHT if self.info_open() && self.on_game_row() => self.scroll_info(1),
            keys::LEFT => self.adjust(-1),
            keys::RIGHT => self.adjust(1),
            _ if repeat => {}
            keys::START if self.on_game_row() => self.toggle_info(),
            keys::A => self.activate(),
            keys::B => self.back(),
            keys::X => {
                if let Some(Action::Saved(id)) = self.current().map(|i| i.action.clone()) {
                    let ssid = self
                        .saved
                        .iter()
                        .find(|s| s.id == id)
                        .map_or_else(String::new, |s| s.ssid.clone());
                    self.dialog = Some(Dialog {
                        title: tr!("Forget {ssid}?", ssid),
                        text: tr!("This deletes its password from the device.").into(),
                        options: opts(vec![
                            (tr!("Cancel"), None),
                            (tr!("Forget"), Some(Confirm::Forget(id))),
                        ]),
                        selected: 0,
                    });
                } else if self.filterable() {
                    if let Some(frame) = self.stack.last_mut() {
                        frame.show_all = !frame.show_all;
                    }
                    self.refilter();
                }
            }
            keys::Y => {
                if let Some(Action::Saved(id)) = self.current().map(|i| i.action.clone()) {
                    self.net.send(Command::Prefer(id));
                } else if self.page() == Page::Games {
                    self.open(Page::Search);
                    self.start_search();
                } else if self.searchable() {
                    self.start_search();
                }
            }
            keys::SELECT => self.context_menu(),
            // In MainUI's place MENU opens the GameSwitcher, when there is one.
            keys::MENU
                if self.stack.len() == 1
                    && !self.paths.frontend
                    && (!self.paths.home || CAPS.game_switcher) =>
            {
                self.quit()
            }
            _ => {}
        }
    }

    fn on_dialog_key(&mut self, code: u16) {
        let Some(d) = &mut self.dialog else { return };
        match code {
            keys::UP | keys::LEFT => d.selected = d.selected.saturating_sub(1),
            keys::DOWN | keys::RIGHT => {
                d.selected = (d.selected + 1).min(d.options.len().saturating_sub(1));
            }
            keys::A => {
                let confirm = d.options.get(d.selected).and_then(|(_, c)| c.clone());
                self.dialog = None;
                if let Some(confirm) = confirm {
                    self.confirm(confirm);
                }
            }
            keys::B | keys::MENU | keys::SELECT => self.dialog = None,
            _ => {}
        }
    }

    // Rendering

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.osk.is_some() {
            return vec![
                ("A", tr!("Type")),
                ("B", tr!("Delete")),
                ("X", tr!("Space")),
                ("Y", tr!("Shift")),
                ("L1", tr!("Symbols")),
                ("START", tr!("Done")),
                ("MENU", tr!("Cancel")),
            ];
        }
        if self.dialog.is_some() {
            return vec![("A", tr!("Choose")), ("B", self.conflict_b_hint())];
        }
        let mut h = Vec::new();
        match self.current().map(|i| (i.action.clone(), i.kind)) {
            Some((Action::Saved(_), _)) => {
                h.extend([
                    ("A", tr!("Connect")),
                    ("X", tr!("Forget")),
                    ("Y", tr!("Prefer")),
                ]);
            }
            Some((Action::Available(_), _)) => h.push(("A", tr!("Connect"))),
            Some((Action::RunApp(_), _)) => h.push(("A", tr!("Open"))),
            Some((Action::Launch(_) | Action::PlayListed(_) | Action::PlayFound(_), _)) => {
                h.extend([("A", tr!("Play")), ("SELECT", tr!("Menu"))]);
                h.push(self.info_hint());
            }
            Some((Action::Remote(n), _)) => {
                let group = self.remote_row(n).is_some_and(|(_, e)| e.len() > 1);
                h.extend([
                    (
                        "A",
                        if group {
                            tr!("Versions")
                        } else {
                            tr!("Download")
                        },
                    ),
                    ("SELECT", tr!("Menu")),
                ]);
                if !matches!(self.page(), Page::Content(_)) {
                    h.push(self.info_hint());
                }
            }
            Some((Action::Patch(_), _)) => h.push(("A", tr!("Install"))),
            Some((Action::LocalFile(_), _)) => h.push(("SELECT", tr!("Menu"))),
            Some((Action::Open(Page::Content(_)), _)) => {
                h.extend([("A", tr!("Open")), ("SELECT", tr!("Menu"))]);
            }
            Some((Action::Job(_), _)) => h.push(("A", tr!("Options"))),
            Some((Action::Enable(_), _)) => {
                h.push(("A", tr!("Enable")));
                if self.page() == Page::Games {
                    h.push(("SELECT", tr!("Menu")));
                }
            }
            Some((Action::Open(Page::Folder { .. }), _)) if self.page() == Page::Games => {
                h.extend([("A", tr!("Open")), ("SELECT", tr!("Menu"))]);
            }
            Some((_, Kind::Slider | Kind::Choice)) => h.push(("←→", tr!("Change"))),
            Some((_, Kind::Toggle)) => h.push(("A", tr!("Toggle"))),
            Some((_, Kind::Link)) => h.push(("A", tr!("Open"))),
            Some((_, Kind::Plain)) => h.push(("A", tr!("Select"))),
            _ => {}
        }
        if self.searchable() || self.page() == Page::Games {
            h.push(("Y", tr!("Search")));
        }
        if self.filterable() {
            let show_all = self.stack.last().is_some_and(|f| f.show_all);
            h.push((
                "X",
                if show_all {
                    tr!("Filter")
                } else {
                    tr!("Show all")
                },
            ));
        }
        if self.stack.len() > 1 {
            h.push(("B", tr!("Back")));
        } else if self.paths.home && CAPS.game_switcher {
            h.push(("MENU", tr!("GameSwitcher")));
        } else if !self.paths.main_interface() {
            h.push(("B", tr!("Exit")));
        }
        h
    }

    pub fn render(&mut self) {
        let ui = &self.ui;
        let title = self
            .stack
            .iter()
            .skip(1)
            .map(|l| self.title(l))
            .collect::<Vec<_>>();
        let title = if title.is_empty() {
            "Kiln".to_owned()
        } else {
            title.join(" › ")
        };
        ui.set_heading(title.into());
        let (tabs, tab) = self.page_tabs();
        let tabs: Vec<SharedString> = tabs.into_iter().map(Into::into).collect();
        ui.set_tabs(ModelRc::new(VecModel::from(tabs)));
        ui.set_tab_selected(tab as i32);
        ui.set_clock(self.clock.clone().into());

        // Visible slice of the list. A grid page scrolls by lines of cards,
        // and its level's scroll counts lines.
        let visible = ui.get_visible_rows().max(1) as usize;
        let len = self.row_count();
        let grid = self.grid_page();
        let cells = if grid { self.grid_cells() } else { Vec::new() };
        let lines = self.grid_lines();
        let total_lines = cells.last().map_or(0, |c| c.0 + 1);
        if grid {
            let selected = self.stack.last().map_or(0, |l| l.selected);
            let line = cells.get(selected).map_or(0, |c| c.0);
            // Keep the section header above the first line in view.
            let header_above = line > 0
                && cells.iter().enumerate().any(|(i, c)| {
                    c.0 == line - 1 && self.items.get(i).is_some_and(|it| it.kind == Kind::Header)
                });
            if let Some(level) = self.stack.last_mut() {
                if line < level.scroll {
                    level.scroll = if header_above { line - 1 } else { line };
                } else if line >= level.scroll + lines {
                    level.scroll = line + 1 - lines;
                }
                level.scroll = level.scroll.min(total_lines.saturating_sub(lines));
            }
        } else if let Some(level) = self.stack.last_mut() {
            if level.selected < level.scroll {
                level.scroll = level.selected;
                // Keep the section header above the first row in view.
                if level.scroll > 0
                    && self
                        .items
                        .get(level.scroll - 1)
                        .is_some_and(|it| it.kind == Kind::Header)
                {
                    level.scroll -= 1;
                }
            } else if level.selected >= level.scroll + visible {
                level.scroll = level.selected + 1 - visible;
            }
            level.scroll = level.scroll.min(len.saturating_sub(visible));
        }
        let (scroll, selected) = self.stack.last().map_or((0, 0), |l| (l.scroll, l.selected));
        let indices: Vec<usize> = if grid {
            (0..len)
                .filter(|&i| (scroll..scroll + lines).contains(&cells[i].0))
                .collect()
        } else {
            (scroll..(scroll + visible).min(len)).collect()
        };
        let shown: Vec<Item> = indices
            .iter()
            .map(|&i| match self.items.get(i) {
                Some(item) => item.clone(),
                None => self.stack.last().map_or_else(
                    || Item::new(Kind::Plain, "", Action::None),
                    |f| self.remote_item(f, i - self.items.len()),
                ),
            })
            .collect();
        // The info panel shows the system and size of the game rows.
        let panel = self.info_open() && self.on_game_row();
        let rows: Vec<Row> = shown
            .iter()
            .zip(&indices)
            .map(|(it, &i)| {
                // A card shows "Nintendo - Game Boy" as "Nintendo" above
                // "Game Boy".
                let (subtitle, title) = match it.title.split_once(" - ") {
                    Some((maker, name)) if grid => (maker, name),
                    _ => ("", it.title.as_str()),
                };
                let (line, col) = cells.get(i).copied().unwrap_or_default();
                Row {
                    title: title.into(),
                    subtitle: subtitle.into(),
                    line: line.saturating_sub(scroll) as i32,
                    col: col as i32,
                    value: if panel && info::is_game(&it.action) {
                        "".into()
                    } else {
                        it.value.as_str().into()
                    },
                    kind: match it.kind {
                        Kind::Link => 0,
                        Kind::Slider => 1,
                        Kind::Toggle => 2,
                        Kind::Choice => 3,
                        Kind::Info => 4,
                        Kind::Header => 5,
                        Kind::Plain => 6,
                    },
                    level: it.level,
                    on: it.on,
                    badge: it.badge.as_str().into(),
                    badge_kind: it.badge_kind,
                    dim: it.dim,
                    progress: it.progress,
                    icon: if grid { self.row_icon(&it.action) } else { 0 },
                    sync: self.sync_glyph(&it.action),
                }
            })
            .collect();
        self.rows.set_vec(rows);
        ui.set_grid(grid);
        ui.set_grid_lines(lines as i32);
        let has_selection = self.selectable_row(selected);
        let shown_selected = indices.iter().position(|&i| i == selected);
        ui.set_selected_index(if has_selection { selected as i32 } else { -1 });
        ui.set_selected_row(match shown_selected {
            Some(row) if has_selection => row as i32,
            _ => -1,
        });
        if grid && total_lines > lines {
            ui.set_scroll_start(scroll as f32 / total_lines as f32);
            ui.set_scroll_size(lines as f32 / total_lines as f32);
        } else if !grid && len > visible {
            ui.set_scroll_start(scroll as f32 / len as f32);
            ui.set_scroll_size(visible as f32 / len as f32);
        } else {
            ui.set_scroll_start(0.0);
            ui.set_scroll_size(1.0);
        }
        ui.set_empty_text(SharedString::from(tr!("Nothing here")));
        self.render_art(visible);
        self.ask_sync_status(&shown);
        self.render_info();
        let ui = &self.ui;

        let hints: Vec<Hint> = self
            .hints()
            .into_iter()
            .map(|(key, label)| Hint {
                key: key.into(),
                label: label.into(),
            })
            .collect();
        self.hints.set_vec(hints);

        let s = &self.status;
        ui.set_battery(s.battery.map_or(-1, i32::from));
        ui.set_battery_style(match self.settings().battery_style() {
            BatteryStyle::Icon => 0,
            BatteryStyle::PercentAndIcon => 1,
            BatteryStyle::PercentInIcon => 2,
        });
        let palette = ui.global::<crate::Palette>();
        palette.set_light(self.settings().light_theme());
        palette.set_accent(slint::Color::from_argb_encoded(
            0xff00_0000 | self.settings().accent_rgb(),
        ));
        ui.set_charging(s.charging);
        ui.set_sync_running(self.sync_running());
        let wifi_on = self.wifi_on();
        ui.set_wifi_bars(if !wifi_on || !s.wifi.connected() {
            -1
        } else {
            s.wifi.rssi.map_or(3, wpa::bars)
        });
        let network = if !self.settings().shows_network_name() {
            String::new()
        } else if s.hotspot {
            tr!("Hotspot").to_owned()
        } else if wifi_on && s.wifi.connected() {
            s.wifi.ssid.clone()
        } else {
            String::new()
        };
        ui.set_network(network.into());
        ui.set_toast(
            self.toast
                .as_ref()
                .map_or_else(SharedString::new, |(t, _)| t.as_str().into()),
        );

        match &self.osk {
            Some((osk, _)) => {
                ui.set_osk_visible(true);
                ui.set_osk_prompt(osk.prompt.as_str().into());
                ui.set_osk_text(osk.text.as_str().into());
                ui.set_osk_selected(osk.selected as i32);
                let keys: Vec<Key> = osk
                    .keys
                    .iter()
                    .map(|k| Key {
                        label: k.label.as_str().into(),
                        x: k.x,
                        y: k.y,
                        w: k.w,
                    })
                    .collect();
                self.osk_keys.set_vec(keys);
            }
            None => ui.set_osk_visible(false),
        }
        match &self.dialog {
            Some(d) => {
                ui.set_dialog_visible(true);
                ui.set_dialog_title(d.title.as_str().into());
                ui.set_dialog_text(d.text.as_str().into());
                let options: Vec<SharedString> =
                    d.options.iter().map(|(o, _)| o.as_ref().into()).collect();
                ui.set_dialog_options(ModelRc::from(Rc::new(VecModel::from(options))));
                ui.set_dialog_selected(d.selected as i32);
            }
            None => ui.set_dialog_visible(false),
        }
        #[cfg(feature = "debug-state")]
        self.dump_state(&shown, scroll, selected, len);
    }

    fn on_event(&mut self, e: Event) {
        match e {
            Event::Status(s) => {
                self.status = s;
                self.on_sync_status();
            }
            Event::Saved(v) => self.saved = v,
            Event::Scan(v) => {
                self.scanning = false;
                self.available = v;
            }
            Event::Notice(text) => self.toast(text),
        }
    }

    /// Writes pending settings. Call it before exiting.
    pub fn flush(&mut self) {
        if self.save_at.is_some() {
            self.save_now();
        }
    }
}

/// The Games entry that `page` is about.
fn frame_emu(page: &Page) -> Option<usize> {
    match page {
        Page::Folder { emu, .. }
        | Page::FolderSystems { emu, .. }
        | Page::FolderEmulator { emu } => Some(*emu),
        _ => None,
    }
}

/// The display name of the folder of a game from MainUI's lists: the
/// folder under `Roms/` of its `rompath`, else the one of its emulator.
fn system_name(rom: &games::Rom) -> String {
    if let Some(folder) = games::folder_of(rom) {
        return folder.name().to_owned();
    }
    let id = games::emu_id(rom).unwrap_or_default();
    crate::finder::model::systems::emulator_name(&id).map_or(id, str::to_owned)
}

/// The icon that `ui/app.slint` draws on a Home card, 0 for a row that has
/// none.
fn home_icon(action: &Action) -> i32 {
    match action {
        Action::Open(Page::Recent) => 1,
        Action::Open(Page::Favourites) => 2,
        Action::Open(Page::Games) => 3,
        Action::Open(Page::Apps) => 4,
        Action::Open(Page::Downloads) => 5,
        Action::Open(Page::Settings) => 6,
        _ => 0,
    }
}

/// The icon of a system that `ui/app.slint` has no drawing for: the Games
/// gamepad of Home.
const GENERIC_ICON: i32 = crate::systems::GENERIC_ICON;

/// The icon that `ui/app.slint` draws on the card of the ROM folder
/// `Roms/<name>`: the one of its main system ([`crate::systems::icon`]).
fn folder_icon(name: &str) -> i32 {
    RomFolder::get(name)
        .main()
        .map_or(GENERIC_ICON, crate::systems::icon)
}

/// The icon of the card of the emulator folder `Emu/<id>` of a package.
fn system_icon(id: &str) -> i32 {
    crate::finder::model::systems::for_emulator(id)
        .and_then(|f| f.main())
        .map_or(GENERIC_ICON, crate::systems::icon)
}

/// The line and column of each row on a grid of two cards per line, given
/// whether each row is a section header. A header takes a line of its own.
fn grid_layout(headers: impl Iterator<Item = bool>) -> Vec<(usize, usize)> {
    let mut cells = Vec::new();
    let (mut line, mut col) = (0, 0);
    for header in headers {
        if header {
            if col > 0 {
                line += 1;
                col = 0;
            }
            cells.push((line, 0));
            line += 1;
        } else {
            cells.push((line, col));
            col += 1;
            if col == 2 {
                col = 0;
                line += 1;
            }
        }
    }
    cells
}

/// The row `dx` cards along the line or `dy` lines away from `selected`, on
/// a grid laid out by `grid_layout`. A move along the line steps through
/// every selectable row and wraps around. A move across goes to the next
/// line with a selectable row, also wrapping around, and takes the card in
/// the same column, or the last card of a shorter line.
fn grid_move(
    cells: &[(usize, usize)],
    selected: usize,
    dx: i32,
    dy: i32,
    selectable: impl Fn(usize) -> bool,
) -> usize {
    let len = cells.len();
    if len == 0 {
        return 0;
    }
    let selected = selected.min(len - 1);
    if dx != 0 {
        return next_row(len, selected, dx > 0, 1, &selectable).unwrap_or(selected);
    }
    let (line, col) = cells[selected];
    let lines = cells[len - 1].0 + 1;
    for step in 1..lines {
        let target = if dy > 0 {
            (line + step) % lines
        } else {
            (line + lines - step) % lines
        };
        let in_line: Vec<usize> = (0..len)
            .filter(|&i| cells[i].0 == target && selectable(i))
            .collect();
        if let Some(&last) = in_line.last() {
            return in_line
                .iter()
                .copied()
                .find(|&i| cells[i].1 == col)
                .unwrap_or(last);
        }
    }
    selected
}

/// The selectable row after (or before) `selected` among `len` rows.
/// Single steps wrap around the list; longer jumps stop at its ends.
fn next_row(
    len: usize,
    selected: usize,
    down: bool,
    step: usize,
    selectable: impl Fn(usize) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let selected = selected.min(len - 1);
    match (step > 1, down) {
        (true, true) => {
            let target = (selected + step).min(len - 1);
            (selected + 1..=target)
                .rev()
                .find(|&i| selectable(i))
                .or_else(|| (target + 1..len).find(|&i| selectable(i)))
        }
        (true, false) => {
            let target = selected.saturating_sub(step);
            (target..selected)
                .find(|&i| selectable(i))
                .or_else(|| (0..target).rev().find(|&i| selectable(i)))
        }
        (false, true) => (selected + 1..len)
            .chain(0..=selected)
            .find(|&i| selectable(i)),
        (false, false) => (0..selected)
            .rev()
            .chain((selected..len).rev())
            .find(|&i| selectable(i)),
    }
}

/// The row to jump to from `selected` with L2/R2: forward, the first
/// selectable row with another initial; back, the start of the current
/// initial's run, or of the previous one when already there.
fn jump_letter(
    len: usize,
    selected: usize,
    forward: bool,
    selectable: impl Fn(usize) -> bool,
    initial: impl Fn(usize) -> char,
) -> usize {
    if len == 0 || selected >= len {
        return selected;
    }
    let current = initial(selected);
    if forward {
        return (selected + 1..len)
            .find(|&i| selectable(i) && initial(i) != current)
            .unwrap_or(selected);
    }
    let previous = |i: usize| (0..i).rev().find(|&j| selectable(j));
    // Start of the current run, then of the previous one.
    let mut i = selected;
    while let Some(j) = previous(i).filter(|&j| initial(j) == current) {
        i = j;
    }
    if i == selected
        && let Some(j) = previous(i)
    {
        let letter = initial(j);
        i = j;
        while let Some(k) = previous(i).filter(|&k| initial(k) == letter) {
            i = k;
        }
    }
    i
}

/// The first letter or digit of `label`, in lower case.
fn initial_of(label: &str) -> char {
    label
        .chars()
        .find(|c| c.is_alphanumeric())
        .map_or(' ', |c| c.to_ascii_lowercase())
}

/// The next sleep timer choice up or down from `current`, wrapping around.
/// A value that is not one of the choices moves to its neighbour.
fn next_sleep(choices: &[i64], current: i64, up: bool) -> i64 {
    let first = choices[0];
    let last = choices[choices.len() - 1];
    if up {
        choices
            .iter()
            .copied()
            .find(|&c| c > current)
            .unwrap_or(first)
    } else {
        choices
            .iter()
            .copied()
            .rev()
            .find(|&c| c < current)
            .unwrap_or(last)
    }
}

impl Driver for App {
    fn wake_fd(&self) -> Option<std::os::fd::RawFd> {
        Some(self.net.wake_fd())
    }

    fn on_key(&mut self, code: u16, state: KeyState) {
        #[cfg(feature = "rg35xxsp")]
        if CAPS.levels && self.level_key(code, state) {
            return;
        }
        if state == KeyState::Released {
            if code == keys::SELECT {
                self.last_select = Some(Instant::now());
            }
            return;
        }
        if code == keys::MENU
            && self
                .last_select
                .is_some_and(|t| t.elapsed() < MENU_AFTER_SELECT)
        {
            return;
        }
        // Kiln is exiting once the downloads are paused.
        if self.finder.quitting.is_some() || self.updates.busy() {
            return;
        }
        let repeat = state == KeyState::Repeat;
        if let Some((osk, typing)) = &mut self.osk {
            if repeat
                && !matches!(
                    code,
                    keys::UP | keys::DOWN | keys::LEFT | keys::RIGHT | keys::B
                )
            {
                return;
            }
            match osk.on_key(code) {
                // The search filters the list as it is typed.
                Outcome::Editing => {
                    if matches!(typing, Typing::Search { .. }) {
                        let text = osk.text.clone();
                        self.set_query(text);
                    }
                }
                Outcome::Cancelled => {
                    if let Some((_, Typing::Search { original })) = self.osk.take() {
                        self.set_query(original);
                    }
                }
                Outcome::Done(text) => {
                    if let Some((_, typing)) = self.osk.take() {
                        self.on_typed(typing, text);
                    }
                }
            }
        } else if self.dialog.is_some() {
            if !repeat {
                self.on_dialog_key(code);
            }
        } else {
            self.on_list_key(code, repeat);
        }
        self.rebuild();
    }

    fn update(&mut self) -> bool {
        let mut changed = false;
        for e in self.net.drain() {
            self.on_event(e);
            changed = true;
        }
        for e in self.finder.drain() {
            self.on_finder_event(e);
            changed = true;
        }
        if crate::app::home::terminated() && self.finder.quitting.is_none() && !self.done {
            tracing::info!("SIGTERM");
            self.flush();
            self.stop();
        }
        self.check_quit();
        changed |= self.check_job();
        changed |= self.check_updates();
        let (synced, start) = self.check_sync();
        changed |= synced;
        if let Some(rom) = start {
            self.hand_over_game(&rom);
        }
        self.auto_check_update();
        self.request_art();
        changed |= self.check_art();
        changed |= self.update_info();
        if self.save_at.is_some_and(|t| t <= Instant::now()) {
            self.save_now();
        }
        // The "Enabling…" and "Pausing downloads…" toasts stay until the
        // work ends.
        if self.job.is_none()
            && self.finder.quitting.is_none()
            && self
                .toast
                .as_ref()
                .is_some_and(|(_, at)| at.elapsed() > TOAST_FOR)
        {
            self.toast = None;
            changed = true;
        }
        let clock = device::clock();
        if clock != self.clock {
            self.clock = clock;
            changed = true;
        }
        if changed {
            self.rebuild();
        }
        changed
    }

    fn next_update(&self) -> Duration {
        let now = Instant::now();
        let mut d = Duration::from_secs(1);
        if let Some(t) = self.save_at {
            d = d.min(t.saturating_duration_since(now));
        }
        if let Some(t) = self.art_due() {
            d = d.min(t.saturating_duration_since(now));
        }
        if let Some(t) = self.info_due() {
            d = d.min(t.saturating_duration_since(now));
        }
        if let Some((_, at)) = &self.toast {
            d = d.min(TOAST_FOR.saturating_sub(at.elapsed()));
        }
        d
    }

    fn render(&mut self) {
        App::render(self);
    }

    fn done(&self) -> bool {
        self.done
    }
}

/// Moves the systems without games after those with games, keeping the
/// order of each part.
fn games_first<T>(systems: &mut [(T, usize)]) {
    systems.sort_by_key(|(_, n)| *n == 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_with_games_come_first() {
        let mut systems = vec![("A", 0), ("B", 3), ("C", 0), ("D", 1)];
        games_first(&mut systems);
        assert_eq!(systems, [("B", 3), ("D", 1), ("A", 0), ("C", 0)]);
    }

    #[test]
    fn grid_moves_and_wraps() {
        let all = |_: usize| true;
        // Six cards in three lines.
        let six = grid_layout([false; 6].into_iter());
        assert_eq!(six[5], (2, 1));
        assert_eq!(grid_move(&six, 0, 1, 0, all), 1);
        assert_eq!(grid_move(&six, 1, 1, 0, all), 2);
        assert_eq!(grid_move(&six, 0, -1, 0, all), 5);
        assert_eq!(grid_move(&six, 1, 0, 1, all), 3);
        assert_eq!(grid_move(&six, 4, 0, 1, all), 0);
        assert_eq!(grid_move(&six, 1, 0, -1, all), 5);
        // Five cards: the last line has one.
        let five = grid_layout([false; 5].into_iter());
        assert_eq!(grid_move(&five, 3, 0, 1, all), 4);
        assert_eq!(grid_move(&five, 1, 0, -1, all), 4);
        assert_eq!(grid_move(&five, 4, 0, 1, all), 0);
        assert_eq!(grid_move(&[], 3, 0, 1, all), 0);
    }

    #[test]
    fn grid_header_takes_a_line() {
        // Three systems, the "Not installed" header, two packages.
        let headers = [false, false, false, true, false, false];
        let cells = grid_layout(headers.into_iter());
        assert_eq!(cells, vec![(0, 0), (0, 1), (1, 0), (2, 0), (3, 0), (3, 1)]);
        let sel = |i: usize| !headers[i];
        // Down from the short line skips the header.
        assert_eq!(grid_move(&cells, 2, 0, 1, sel), 4);
        assert_eq!(grid_move(&cells, 5, 0, -1, sel), 2);
        assert_eq!(grid_move(&cells, 2, 1, 0, sel), 4);
    }

    #[test]
    fn system_icons() {
        assert_eq!(folder_icon("GB"), folder_icon("GBC"));
        assert_eq!(system_icon("PSX"), folder_icon("PS"));
        assert_eq!(system_icon("NOPE"), GENERIC_ICON);
        // The folders of the consoles that Kiln has drawn no icon for.
        let generic: Vec<_> = crate::systems::folders::FOLDERS
            .iter()
            .filter(|f| crate::systems::icon(f.systems[0]) == GENERIC_ICON)
            .map(|f| f.name)
            .collect();
        assert_eq!(
            generic,
            ["JAGUAR", "AMIGACD", "PCFX", "PORTS", "PANASONIC", "UZEBOX"]
        );
    }

    #[test]
    fn selection_skips_and_wraps() {
        // Rows 0 and 3 are headers.
        let sel = |i: usize| i != 0 && i != 3;
        assert_eq!(next_row(6, 2, true, 1, sel), Some(4));
        assert_eq!(next_row(6, 5, true, 1, sel), Some(1));
        assert_eq!(next_row(6, 1, false, 1, sel), Some(5));
        assert_eq!(next_row(6, 1, true, 10, sel), Some(5));
        assert_eq!(next_row(6, 4, false, 10, sel), Some(1));
        assert_eq!(
            next_row(6, 1, true, 2, sel),
            Some(2),
            "a page stops before a header"
        );
        assert_eq!(next_row(0, 0, true, 1, sel), None);
    }

    #[test]
    fn letter_jumps_move_between_runs() {
        // Row 2 is a header between the games on the SD card and the
        // games to download.
        let labels = ["alpha", "apple", "", "beta", "bravo", "charlie"];
        let sel = |i: usize| i != 2;
        let initial = |i: usize| initial_of(labels[i]);
        let jump = |from, forward| jump_letter(labels.len(), from, forward, sel, initial);
        assert_eq!(jump(0, true), 3);
        assert_eq!(jump(3, true), 5);
        assert_eq!(jump(5, true), 5, "no later letter");
        assert_eq!(jump(4, false), 3, "back to the start of the run first");
        assert_eq!(
            jump(3, false),
            0,
            "then to the previous run, over the header"
        );
    }

    #[test]
    fn sleep_choices() {
        assert_eq!(next_sleep(SLEEP_CHOICES, 5, true), 10);
        assert_eq!(next_sleep(SLEEP_CHOICES, 5, false), 3);
        assert_eq!(next_sleep(SLEEP_CHOICES, 60, true), 0);
        assert_eq!(next_sleep(SLEEP_CHOICES, 0, false), 60);
        assert_eq!(next_sleep(SLEEP_CHOICES, 7, true), 10);
        assert_eq!(next_sleep(SLEEP_CHOICES, 7, false), 5);
        assert_eq!(next_sleep(SLEEP_CHOICES, 90, false), 60);
    }
}
