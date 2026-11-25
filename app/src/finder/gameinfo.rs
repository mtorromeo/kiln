//! The task for game facts, on the worker's images thread: reads each game's CRC32 and asks
//! ScreenScraper, one game at a time, then saves the answer as the game's
//! [`Record`].
//!
//! The game the info panel shows goes before the games of a batch ("Fetch
//! game info" in a system's menu), so the panel never waits for a batch.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedReceiver;
use tracing::warn;

use crate::finder::events::{Event, Events};
use crate::finder::model::paths::Paths;
use crate::finder::screenscraper::{self, Account, Error, Query};
use crate::meta::crc;
use crate::meta::record::{self, Record};
use crate::systems::SystemId;
use crate::systems::folders::RomFolder;

/// A game to look up.
#[derive(Debug, Clone)]
pub struct InfoGame {
    pub stem: String,
    /// The game's file.
    pub file: PathBuf,
    /// The systems of the game's folder, the main one first
    /// ([`crate::library::emulators::systems_of_path`]).
    pub systems: Vec<SystemId>,
}

#[derive(Debug)]
pub enum InfoMsg {
    /// The user's account and the description language.
    Setup { account: Account, lang: String },
    /// The game the panel shows, or the one of a game's SELECT menu
    /// (`force`): that one is asked again even with an up-to-date record,
    /// and its result comes back in [`Event::Info`].
    One {
        system: &'static RomFolder,
        game: InfoGame,
        force: bool,
    },
    /// The games of a system's batch.
    Batch {
        system: &'static RomFolder,
        games: Vec<InfoGame>,
    },
}

struct Batch {
    system: &'static RomFolder,
    total: usize,
    done: usize,
    found: usize,
}

struct Task {
    system: &'static RomFolder,
    game: InfoGame,
    batch: bool,
    force: bool,
}

pub async fn info_loop(
    http: reqwest::Client,
    paths: Paths,
    events: Arc<Events>,
    mut rx: UnboundedReceiver<InfoMsg>,
) {
    let mut account = Account::default();
    let mut lang = String::from("en");
    let mut queue: VecDeque<Task> = VecDeque::new();
    let mut batch: Option<Batch> = None;
    loop {
        let msg = if queue.is_empty() {
            match rx.recv().await {
                Some(m) => Some(m),
                None => return,
            }
        } else {
            rx.try_recv().ok()
        };
        if let Some(msg) = msg {
            match msg {
                InfoMsg::Setup {
                    account: a,
                    lang: l,
                } => {
                    account = a;
                    lang = l;
                }
                InfoMsg::One {
                    system,
                    game,
                    force,
                } => queue.push_front(Task {
                    system,
                    game,
                    batch: false,
                    force,
                }),
                InfoMsg::Batch { system, games } => {
                    // A new batch replaces the one running.
                    queue.retain(|t| !t.batch);
                    batch = Some(Batch {
                        system,
                        total: games.len(),
                        done: 0,
                        found: 0,
                    });
                    queue.extend(games.into_iter().map(|game| Task {
                        system,
                        game,
                        batch: true,
                        force: false,
                    }));
                }
            }
            continue;
        }
        let Some(task) = queue.pop_front() else {
            continue;
        };
        let result = look_up(&http, &paths, &account, &lang, &task).await;
        if !task.batch {
            events.send(Event::Info {
                system: task.system,
                stem: task.game.stem.clone(),
                found: task
                    .force
                    .then(|| result.as_ref().copied().map_err(|e| e.to_string())),
            });
        }
        if let Err(e) = &result {
            warn!("info for {}: {e}", task.game.stem);
        }
        if task.batch
            && let Some(b) = &mut batch
        {
            b.done += 1;
            if matches!(result, Ok(true)) {
                b.found += 1;
            }
            let error = match &result {
                Err(Error::Quota(s)) => Some(s.clone()),
                _ => None,
            };
            if error.is_some() {
                queue.retain(|t| !t.batch);
            }
            if error.is_some() || b.done == b.total || b.done % 5 == 0 {
                events.send(Event::InfoBatch {
                    system: b.system,
                    done: b.done,
                    total: b.total,
                    found: b.found,
                    error,
                });
            }
            if b.done == b.total {
                batch = None;
            }
        }
    }
}

/// Looks one game up and saves its record. True when ScreenScraper knows
/// the game (or knew it already).
async fn look_up(
    http: &reqwest::Client,
    paths: &Paths,
    account: &Account,
    lang: &str,
    task: &Task,
) -> Result<bool, Error> {
    let main = task.game.systems.first().copied().unwrap_or(0);
    let path = Record::path(&paths.cache, main, &task.game.stem);
    let mut rec = Record::load(&path).unwrap_or_default();
    let have_dev = screenscraper::dev_credentials().is_some();
    let file = task.game.file.clone();
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let inner = {
        let f = file.clone();
        tokio::task::spawn_blocking(move || crc::zip_inner_name(&f))
            .await
            .ok()
            .flatten()
    };
    let systems = crate::library::emulators::lookup_order(
        &task.game.systems,
        inner.as_deref().unwrap_or(&name),
    );
    let current = rec.checked != 0 && !rec.stale(lang) && !rec.asked_other(&systems);
    if !task.force && current {
        return Ok(rec.info.is_some());
    }
    if rec.crcs.is_empty() {
        let f = file.clone();
        rec.crcs = tokio::task::spawn_blocking(move || crc::crcs(&f))
            .await
            .unwrap_or_default();
    }
    if systems.is_empty() || !have_dev {
        // No ScreenScraper: the CRC32 values still help the shipped facts.
        rec.save(&path)?;
        return Ok(false);
    }
    let rom = {
        let f = file.clone();
        tokio::task::spawn_blocking(move || crc::zip_rom(&f))
            .await
            .ok()
            .flatten()
    }
    .or_else(|| {
        let size = file.metadata().ok()?.len();
        Some(crc::RomHash {
            crc: *rec.crcs.first()?,
            size,
        })
    });
    // A CRC32 finds a game from its system's parent or child: each system
    // of the folder is asked until one knows the game.
    let mut answer = None;
    for &system in &systems {
        let q = Query {
            system,
            file: &name,
            rom,
            lang,
        };
        if let Some(a) = screenscraper::lookup(http, account, &q).await? {
            answer = Some((a, system));
            break;
        }
    }
    rec.systems = systems;
    rec.checked = record::now();
    rec.asked_lang = lang.to_string();
    let found = answer.is_some();
    // Asked again from the menu, a game ScreenScraper no longer finds keeps
    // the facts it had.
    if found || !task.force {
        rec.lang = answer
            .as_ref()
            .map(|((_, l), _)| l.to_string())
            .unwrap_or_default();
        rec.system = answer.as_ref().map(|(_, s)| *s);
        rec.info = answer.map(|((info, _), _)| info);
    }
    rec.save(&path)?;
    Ok(found)
}
