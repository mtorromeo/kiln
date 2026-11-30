//! The info panel beside the game lists. START opens and closes it on a game
//! row. It shows the game's image, its system, the facts of `crate::meta`
//! and the description, which LEFT and RIGHT scroll.
//!
//! The facts are read once the selection rests for `ART_DELAY`, like the
//! image. When the game has no record yet and Wi-Fi is connected, the worker
//! looks it up on ScreenScraper and the panel updates when the record is
//! saved ([`Event::Info`](crate::finder::events::Event)).

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use super::{ART_DELAY, Action, App, Confirm, Dialog, Item, Page, Typing, opts};
use crate::app::osk::Osk;
use crate::finder::gameinfo::{InfoGame, InfoMsg};
use crate::finder::install::library;
use crate::finder::install::thumbs;
use crate::finder::model::names;
use crate::finder::screenscraper::{self, account as screenscraper_account};
use crate::finder::worker::Command;
use crate::i18n;
use crate::library::games;
use crate::meta::Info;
use crate::meta::crc;
use crate::meta::offline::Table;
use crate::meta::record::Record;
use crate::settings::Change;
use crate::systems::SystemId;
use crate::systems::folders::RomFolder;

/// The game the panel is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Selected {
    /// The ROM folder's name under `Roms/`.
    system: String,
    /// The systems of the game's folder, the main one first.
    systems: Vec<SystemId>,
    /// The game's file name without extension.
    stem: String,
    /// The game's file on the SD card; `None` for a game to download.
    file: Option<PathBuf>,
}

pub(super) struct InfoPanel {
    /// The shipped facts of the last system shown: one system at a time,
    /// because the largest table is 3.5 MB.
    table: Option<(SystemId, Vec<Table>)>,
    wanted: Option<(Selected, Instant)>,
    shown: Option<(Selected, Info)>,
    /// Games already sent to the worker in this session.
    asked: HashSet<(String, String)>,
    /// Steps of the description scrolled.
    scroll: i32,
}

impl InfoPanel {
    pub fn new() -> Self {
        Self {
            table: None,
            wanted: None,
            shown: None,
            asked: HashSet::new(),
            scroll: 0,
        }
    }
}

/// The shipped facts of `system`: `meta/<id>.tsv`, then the files
/// `meta/<id>-<part>.tsv` that other sets of the same system add (the
/// HBMAME and PGM2 sets of arcade, for one), in name order.
fn tables(app_dir: &std::path::Path, system: SystemId) -> Vec<Table> {
    let dir = app_dir.join("meta");
    let main = format!("{system}.tsv");
    let prefix = format!("{system}-");
    let mut parts: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&prefix) && n.ends_with(".tsv"))
        .collect();
    parts.sort();
    std::iter::once(main)
        .chain(parts)
        .filter_map(|n| Table::load(&dir.join(n)))
        .collect()
}

/// ScreenScraper's rating out of 20, shown out of 10 next to a star.
fn rating(r: u8) -> String {
    if r.is_multiple_of(2) {
        format!("{}", r / 2)
    } else {
        format!("{}.5", r / 2)
    }
}

/// Who made the game and when, on one line: "Capcom · 1996", with the
/// publisher after a slash when it is another company. Names and dates are
/// not translated, so neither is the punctuation between them.
fn credit(info: &Info) -> String {
    let mut makers = info.developer.clone();
    if !info.publisher.is_empty() && info.publisher != info.developer {
        if !makers.is_empty() {
            makers.push_str(" / ");
        }
        makers.push_str(&info.publisher);
    }
    match (makers.is_empty(), info.year.is_empty()) {
        (false, false) => format!("{makers} · {}", info.year),
        (false, true) => makers,
        _ => info.year.clone(),
    }
}

/// Whether a row with `action` is a game, on the SD card or to download.
pub(super) fn is_game(action: &Action) -> bool {
    matches!(
        action,
        Action::Launch(_) | Action::PlayListed(_) | Action::PlayFound(_) | Action::Remote(_)
    )
}

impl App {
    /// The game of the selected row, if it is one.
    fn selected_game(&self) -> Option<Selected> {
        let from_rom = |rom: &games::Rom, emu: String| {
            rom.rompath.file_name()?;
            // The folder is the one in the game's path; Onion's `Emu/PSX`
            // has the folder `Roms/PS`.
            let folder =
                games::folder_of(rom).or_else(|| crate::finder::model::systems::for_emulator(&emu));
            let mut systems = crate::library::emulators::systems_of_path(&rom.rompath);
            if systems.is_empty() {
                systems = folder.map(|f| f.systems().to_vec()).unwrap_or_default();
            }
            Some(Selected {
                system: folder.map_or(emu, |f| f.id.to_owned()),
                systems,
                stem: games::game_stem(&rom.rompath),
                file: Some(rom.rompath.clone()),
            })
        };
        match self.current()?.action {
            Action::Launch(i) => {
                let rom = self.folder_rom(i)?;
                let super::Page::Folder { emu, .. } = &self.stack.last()?.page else {
                    return None;
                };
                let id = self.emulators.get(*emu)?.0.id.clone();
                from_rom(&rom, id)
            }
            Action::PlayListed(i) => {
                let rom = self.listed.get(i)?;
                from_rom(rom, games::emu_id(rom)?)
            }
            Action::PlayFound(i) => {
                let rom = self.stack.last()?.found.get(i)?;
                from_rom(rom, games::emu_id(rom)?)
            }
            Action::Remote(n) => {
                let (system, entries) = self.remote_row(n)?;
                let name = self.finder_entry_name(system, *entries.first()?)?;
                Some(Selected {
                    system: system.id.to_owned(),
                    systems: system.systems().to_vec(),
                    stem: names::strip_ext(&name).to_owned(),
                    file: None,
                })
            }
            _ => None,
        }
    }

    /// Forgets which games the panel asked ScreenScraper about in this
    /// session, so a game whose folder has new systems is asked again.
    pub(super) fn forget_info_asked(&mut self) {
        self.info.asked.clear();
    }

    /// Whether START opens the panel on the selected row.
    pub(super) fn on_game_row(&self) -> bool {
        // The files of a content folder have no game information.
        self.current().is_some_and(|i| is_game(&i.action))
            && !matches!(self.page(), Page::Content(_))
    }

    /// START on a game row.
    pub(super) fn toggle_info(&mut self) {
        let open = !self.settings().info_panel_open();
        self.info.scroll = 0;
        if !self.change_setting(Change::InfoPanel(open)) {
            self.toast(tr!("Could not save the settings"));
        }
    }

    /// START's hint on a game row.
    pub(super) fn info_hint(&self) -> (&'static str, &'static str) {
        if self.info_open() {
            ("START", tr!("Hide info"))
        } else {
            ("START", tr!("Info"))
        }
    }

    pub(super) fn info_open(&self) -> bool {
        self.settings().info_panel_open()
    }

    /// LEFT or RIGHT with the panel open: scrolls all of it.
    pub(super) fn scroll_info(&mut self, delta: i32) {
        let max = self.ui.get_info_scroll_max().max(0);
        self.info.scroll = (self.info.scroll + delta).clamp(0, max);
    }

    /// Pushes the panel to the view. The facts of a newly selected game wait
    /// for [`ART_DELAY`] in [`App::update_info`].
    pub(super) fn render_info(&mut self) {
        let open = self.info_open() && self.on_game_row();
        self.ui.set_info_open(open);
        if !open {
            return;
        }
        let selected = self.selected_game();
        if selected.as_ref() != self.info.wanted.as_ref().map(|(s, _)| s) {
            self.info.wanted = selected.map(|s| (s, Instant::now()));
            self.info.scroll = 0;
        }
        let Some((sel, _)) = &self.info.wanted else {
            return;
        };
        let system = RomFolder::get(&sel.system).name();
        let info = self
            .info
            .shown
            .as_ref()
            .filter(|(s, _)| s == sel)
            .map(|(_, i)| i.clone());
        // A game to download: its size, versions and patches, which the
        // row shows while the panel is closed.
        let size = match self.current().map(|i| i.action.clone()) {
            Some(Action::Remote(n)) => self
                .stack
                .last()
                .map(|frame| self.remote_detail(frame, n))
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.ui.set_info_size(size.into());
        let found = info.is_some();
        let info = info.unwrap_or_default();
        self.ui.set_info_credit(credit(&info).into());
        self.ui.set_info_genre(info.genre.as_str().into());
        self.ui.set_info_players(info.players.as_str().into());
        self.ui
            .set_info_rating(info.rating.map(rating).unwrap_or_default().into());
        let mut description = info.description.clone();
        if found && info.is_empty() {
            description = tr!("No information about this game").to_owned();
        }
        // A system's folder already names the system in the title bar;
        // Recent, Favourites and the search mix systems.
        let system = if matches!(self.page(), Page::Folder { .. }) {
            ""
        } else {
            system
        };
        self.ui.set_info_system(system.into());
        self.ui.set_info_description(description.into());
        let sync = self.current().and_then(|i| self.sync_info(&i.action));
        self.ui.set_info_sync(sync.unwrap_or_default().into());
        self.ui.set_info_scroll(self.info.scroll);
        let sources = if screenscraper::dev_credentials().is_some() {
            "libretro-database, ScreenScraper"
        } else {
            "libretro-database"
        };
        self.ui
            .set_info_sources(tr!("Data: {sources}", sources).into());
    }

    /// When [`App::update_info`] has to look again.
    pub(super) fn info_due(&self) -> Option<Instant> {
        let (sel, since) = self.info.wanted.as_ref()?;
        let pending = self.info_open() && self.info.shown.as_ref().is_none_or(|(s, _)| s != sel);
        pending.then(|| *since + ART_DELAY)
    }

    /// Reads the selected game's facts once the selection has rested. True
    /// when the panel changed.
    pub(super) fn update_info(&mut self) -> bool {
        let Some(due) = self.info_due() else {
            return false;
        };
        if Instant::now() < due {
            return false;
        }
        let Some((sel, _)) = self.info.wanted.clone() else {
            return false;
        };
        let info = self.read_info(&sel);
        self.info.shown = Some((sel, info));
        true
    }

    /// The facts of `sel`: ScreenScraper's record first, then the shipped
    /// table. Asks the worker for a record that is missing or stale.
    fn read_info(&mut self, sel: &Selected) -> Info {
        let lang = screenscraper::lang_for(i18n::code());
        let main = sel.systems.first().copied().unwrap_or(0);
        let asked = crate::library::emulators::lookup_order(&sel.systems, "");
        let record = Record::load(&Record::path(&self.finder.paths.cache, main, &sel.stem));
        let mut crcs = record.as_ref().map(|r| r.crcs.clone()).unwrap_or_default();
        if crcs.is_empty()
            && let Some(f) = &sel.file
            && let Some(rom) = crc::zip_rom(f)
        {
            crcs.push(rom.crc);
        }
        let mut info = record
            .as_ref()
            .and_then(|r| r.info.clone())
            .unwrap_or_default();
        if self.info.table.as_ref().is_none_or(|(s, _)| *s != main) {
            self.info.table = Some((main, tables(&self.paths.app_dir, main)));
        }
        if let Some((_, tables)) = &self.info.table
            && let Some(offline) = tables.iter().find_map(|t| t.find(&sel.stem, &crcs))
        {
            info.fill_from(&offline);
        }
        let wanted = match &record {
            None => true,
            Some(r) => {
                screenscraper::dev_credentials().is_some()
                    && (r.stale(lang) || r.asked_other(&asked))
            }
        };
        if wanted
            && let Some(file) = &sel.file
            && let Some(system) = RomFolder::by_id(&sel.system)
            && self.online()
            && self
                .info
                .asked
                .insert((sel.system.clone(), sel.stem.clone()))
        {
            self.send_info(InfoMsg::One {
                system,
                game: InfoGame {
                    stem: sel.stem.clone(),
                    file: file.clone(),
                    systems: sel.systems.clone(),
                },
                force: false,
            });
        }
        info
    }

    /// Sends `msg` to the worker after the account and language it needs.
    fn send_info(&mut self, msg: InfoMsg) {
        let (user, password) = self.settings().screenscraper_set();
        let account = screenscraper_account(user, password, &self.finder.paths.onion_scraper);
        let lang = screenscraper::lang_for(i18n::code()).to_owned();
        self.finder
            .send_command(Command::Info(InfoMsg::Setup { account, lang }));
        self.finder.send_command(Command::Info(msg));
    }

    /// The Settings row of the ScreenScraper account.
    pub(super) fn screenscraper_item(&self) -> Item {
        let (user, password) = self.settings().screenscraper_set();
        let value = if !user.is_empty() {
            user.to_owned()
        } else {
            let onion = screenscraper_account(user, password, &self.finder.paths.onion_scraper);
            if onion.user.is_empty() {
                tr!("None").to_owned()
            } else {
                tr!("{user} (Onion's Scraper)", user = onion.user)
            }
        };
        Item::link(tr!("ScreenScraper account"), Action::ScreenScraper).value(value)
    }

    pub(super) fn ask_screenscraper_user(&mut self) {
        let user = self.settings().screenscraper_set().0.to_owned();
        self.osk = Some((
            Osk::new(
                tr!("ScreenScraper user name, empty to use Onion's Scraper account"),
                user,
            ),
            Typing::ScreenScraperUser,
        ));
    }

    pub(super) fn ask_screenscraper_password(&mut self, user: String) {
        if user.is_empty() {
            self.set_screenscraper_account(String::new(), String::new());
            return;
        }
        self.osk = Some((
            Osk::new(
                tr!("ScreenScraper password for {user}", user = user.as_str()),
                "",
            ),
            Typing::ScreenScraperPassword { user },
        ));
    }

    pub(super) fn set_screenscraper_account(&mut self, user: String, password: String) {
        // Games ScreenScraper did not find may be found with the account's quota.
        self.info.asked.clear();
        if !self.change_setting(Change::ScreenScraper { user, password }) {
            self.toast(tr!("Could not save the settings"));
        }
    }

    /// The worker saved the record of a game.
    pub(super) fn on_info_saved(&mut self, system: &str, stem: &str) {
        if self
            .info
            .shown
            .as_ref()
            .is_some_and(|(s, _)| s.system == system && s.stem == stem)
        {
            self.info.shown = None;
        }
    }

    /// The option of a game's SELECT menu that fetches the game's missing
    /// images of the two Interface choices and asks ScreenScraper for its
    /// information again. Each half needs its source; the label names the
    /// halves that have one. Downloads off do not hide it.
    pub(super) fn game_media_option(&self) -> Option<(Cow<'static, str>, Option<Confirm>)> {
        let sel = self.selected_game()?;
        let file = sel.file?;
        let system = RomFolder::by_id(&sel.system)?;
        let kinds = self.settings().art_kinds();
        let images = !system.thumbs().is_empty()
            && !kinds.is_empty()
            && kinds.iter().any(|&kind| {
                let dir = self.finder.paths.game_dir(system, &sel.stem);
                !thumbs::kind_path(&dir, &sel.stem, kind).exists()
            });
        let info = screenscraper::dev_credentials().is_some()
            && !crate::library::emulators::lookup_order(&sel.systems, "").is_empty();
        let label = match (images, info) {
            (true, true) => tr!("Fetch images and information"),
            (true, false) => tr!("Fetch missing images"),
            (false, true) => tr!("Fetch game information"),
            (false, false) => return None,
        };
        Some((
            label.into(),
            Some(Confirm::FetchGame {
                system,
                game: InfoGame {
                    stem: sel.stem,
                    file,
                    systems: sel.systems,
                },
                images,
                info,
            }),
        ))
    }

    /// The user chose the option of [`App::game_media_option`].
    pub(super) fn fetch_game(
        &mut self,
        system: &'static RomFolder,
        game: InfoGame,
        images: bool,
        info: bool,
    ) {
        if !self.online() {
            self.toast(tr!("Connect to Wi-Fi first"));
            return;
        }
        let name = game.stem.clone();
        if images {
            let dir = self.finder.paths.game_dir(system, &game.stem);
            let key = crate::finder::model::paths::lexical(&thumbs::image_path(&dir, &game.stem));
            let stems = vec![game.stem.clone()];
            if !self
                .finder
                .send_command(Command::FetchArt { system, stems })
            {
                self.toast(tr!("The download thread did not start"));
                return;
            }
            self.art_queued.insert(key, system.id);
        }
        if info {
            self.info
                .asked
                .insert((system.id.to_owned(), game.stem.clone()));
            self.send_info(InfoMsg::One {
                system,
                game,
                force: true,
            });
        }
        self.toast(tr!("Fetching {game}…", game = name));
    }

    /// The result of [`App::fetch_game`]'s lookup.
    pub(super) fn on_game_info(&mut self, stem: &str, found: Result<bool, String>) {
        let text = match found {
            Ok(true) => tr!("Information saved for {game}", game = stem),
            Ok(false) => tr!("ScreenScraper does not know {game}", game = stem),
            Err(err) => tr!("Could not get the information: {err}", err),
        };
        self.toast(text);
    }

    /// "Fetch game info" in a system's menu.
    pub(super) fn confirm_fetch_info(&mut self, system: &'static RomFolder) {
        if screenscraper::dev_credentials().is_none() || system.screenscraper_ids().is_empty() {
            self.toast(tr!(
                "No information source for {system}",
                system = system.name()
            ));
            return;
        }
        let games = self.info_games(system);
        if games.is_empty() {
            self.toast(tr!(
                "Every game in Roms/{dir} has its information",
                dir = crate::os::rom_folder(system)
            ));
            return;
        }
        self.dialog = Some(Dialog {
            title: tr!("Information for {system}", system = system.name()),
            text: trn!(
                "{n} game in Roms/{dir} has no information yet. From ScreenScraper, one game at a time.",
                "{n} games in Roms/{dir} have no information yet. From ScreenScraper, one game at a time.",
                games.len(),
                dir = crate::os::rom_folder(system)
            ),
            options: opts(vec![
                (tr!("Fetch information"), Some(Confirm::FetchInfo(system))),
                (tr!("Cancel"), None),
            ]),
            selected: 0,
        });
    }

    /// The games of `system` without an up-to-date record.
    fn info_games(&self, system: &'static RomFolder) -> Vec<InfoGame> {
        let lang = screenscraper::lang_for(i18n::code());
        let extensions = self.finder.paths.emulator_extensions(system.id);
        self.finder
            .paths
            .rom_dirs(system)
            .iter()
            .flat_map(|dir| library::games_in(dir, extensions.as_deref(), system.discs()))
            .map(|(stem, file)| {
                let mut systems = crate::library::emulators::systems_of_path(&file);
                if systems.is_empty() {
                    systems = system.systems().to_vec();
                }
                InfoGame {
                    stem,
                    file,
                    systems,
                }
            })
            .filter(|g| {
                let main = g.systems.first().copied().unwrap_or(0);
                let asked = crate::library::emulators::lookup_order(&g.systems, "");
                Record::load(&Record::path(&self.finder.paths.cache, main, &g.stem))
                    .is_none_or(|r| r.checked == 0 || r.stale(lang) || r.asked_other(&asked))
            })
            .collect()
    }

    /// The user confirmed "Fetch information".
    pub(super) fn fetch_info(&mut self, system: &'static RomFolder) {
        let games = self.info_games(system);
        self.toast(trn!(
            "Fetching information for {n} game of {system}",
            "Fetching information for {n} games of {system}",
            games.len(),
            system = system.name()
        ));
        self.send_info(InfoMsg::Batch { system, games });
    }

    /// Progress of a batch.
    pub(super) fn on_info_batch(
        &mut self,
        system: &'static RomFolder,
        done: usize,
        total: usize,
        found: usize,
        error: Option<String>,
    ) {
        let text = match error {
            Some(err) => tr!(
                "Information for {system} stopped: {err}",
                system = system.name(),
                err
            ),
            None if done == total => tr!(
                "Information for {system}: {found} of {total} found",
                system = system.name(),
                found,
                total
            ),
            None => tr!(
                "Information for {system}: {done} of {total}, {found} found",
                system = system.name(),
                done,
                total,
                found
            ),
        };
        self.toast(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratings_out_of_ten() {
        assert_eq!(rating(18), "9");
        assert_eq!(rating(17), "8.5");
        assert_eq!(rating(0), "0");
    }

    #[test]
    fn credit_line() {
        let info = |developer: &str, publisher: &str, year: &str| Info {
            developer: developer.into(),
            publisher: publisher.into(),
            year: year.into(),
            ..Info::default()
        };
        assert_eq!(credit(&info("Capcom", "Capcom", "1996")), "Capcom · 1996");
        assert_eq!(
            credit(&info("Raizing", "Banpresto", "1996")),
            "Raizing / Banpresto · 1996"
        );
        assert_eq!(credit(&info("", "Banpresto", "")), "Banpresto");
        assert_eq!(credit(&info("Capcom", "", "1994-04")), "Capcom · 1994-04");
        assert_eq!(credit(&info("", "", "1996")), "1996");
        assert_eq!(credit(&info("", "", "")), "");
    }
}
