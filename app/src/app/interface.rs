//! Kiln in MainUI's place: the Settings entry that turns it on and off, the
//! GameSwitcher on MENU, and the pages that open again after a game or an
//! app.
//!
//! runtime.sh starts Kiln again whenever a game or an app ends. Before Kiln
//! exits to start one, it writes the open pages and their selection to
//! `/tmp/kiln_state.json`, and the next start opens them again.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{App, Confirm, Dialog, Frame, Page, opts};
use crate::app::home;

/// A page that can be opened again from its description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "page")]
enum SavedPage {
    Home,
    Games,
    Recent,
    Favourites,
    Apps,
    /// The emulator by its folder name under `Emu/`, because the index in
    /// the list changes when emulators come and go.
    Folder {
        emu: String,
        path: PathBuf,
    },
    Settings,
    Downloads,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedFrame {
    #[serde(flatten)]
    page: SavedPage,
    selected: usize,
    scroll: usize,
    #[serde(default)]
    query: String,
    #[serde(default)]
    show_all: bool,
    /// The open tab of Settings.
    #[serde(default)]
    tab: usize,
}

/// The frames from the bottom of the stack up to the first one that cannot
/// be opened again: the search, a game's versions, the Wi-Fi page.
/// `emu_id` gives the folder name of an emulator by its index.
fn saved_frames<'a>(stack: &[Frame], emu_id: impl Fn(usize) -> Option<&'a str>) -> Vec<SavedFrame> {
    let mut out = Vec::new();
    for frame in stack {
        let page = match &frame.page {
            Page::Home => SavedPage::Home,
            Page::Games => SavedPage::Games,
            Page::Recent => SavedPage::Recent,
            Page::Favourites => SavedPage::Favourites,
            Page::Apps => SavedPage::Apps,
            Page::Folder { emu, path } => match emu_id(*emu) {
                Some(id) => SavedPage::Folder {
                    emu: id.to_owned(),
                    path: path.clone(),
                },
                None => break,
            },
            Page::Settings => SavedPage::Settings,
            Page::Downloads => SavedPage::Downloads,
            _ => break,
        };
        out.push(SavedFrame {
            page,
            selected: frame.selected,
            scroll: frame.scroll,
            query: frame.query.clone(),
            show_all: frame.show_all,
            tab: frame.tab,
        });
    }
    out
}

impl App {
    /// The "Kiln as main interface" entry of Settings: asks first, because
    /// Kiln exits.
    pub(super) fn ask_main_interface(&mut self) {
        let on = !home::enabled(&self.paths);
        let (title, text, option) = if on {
            (
                tr!("Use Kiln as the main interface?"),
                tr!(
                    "Kiln opens at boot and after every game and app. Hold SELECT at boot to start MainUI instead."
                ),
                tr!("Use Kiln"),
            )
        } else {
            (
                tr!("Go back to MainUI?"),
                tr!("MainUI opens at boot again. Kiln stays in Apps."),
                tr!("Use MainUI"),
            )
        };
        self.dialog = Some(Dialog {
            title: title.into(),
            text: text.into(),
            options: opts(vec![
                (tr!("Cancel"), None),
                (option, Some(Confirm::SetMainInterface(on))),
            ]),
            selected: 0,
        });
    }

    /// Runs the script that turns the main interface on or off. Kiln exits
    /// when the interface in front changes: runtime.sh then starts the
    /// other one.
    pub(super) fn set_main_interface(&mut self, on: bool) {
        if let Err(e) = home::set_enabled(&self.paths, on) {
            tracing::warn!("main interface: {e}");
            self.toast(tr!("Could not change the main interface"));
            return;
        }
        if on != self.paths.home {
            self.stop();
        } else if on {
            self.toast(tr!("Kiln is the main interface"));
        } else {
            self.toast(tr!("MainUI opens at the next boot"));
        }
    }

    /// Asks runtime.sh for the GameSwitcher, which it opens once Kiln exits.
    pub(super) fn open_game_switcher(&mut self) {
        if let Err(e) = fs::File::create(&self.paths.game_switcher_flag) {
            tracing::warn!("{}: {e}", self.paths.game_switcher_flag.display());
            self.toast(tr!("Could not open the GameSwitcher"));
            return;
        }
        self.save_pages();
        self.stop();
    }

    /// Writes the open pages for the next start. Only Kiln as the main
    /// interface comes back by itself after a game or an app.
    pub(super) fn save_pages(&self) {
        if !self.paths.main_interface() {
            return;
        }
        let frames = saved_frames(&self.stack, |i| {
            self.emulators.get(i).map(|(e, _)| e.id.as_str())
        });
        let result = serde_json::to_vec(&frames)
            .map_err(std::io::Error::other)
            .and_then(|data| fs::write(&self.paths.resume_state, data));
        if let Err(e) = result {
            tracing::warn!("{}: {e}", self.paths.resume_state.display());
        }
    }

    /// Opens the pages that [`App::save_pages`] wrote, and deletes the file.
    pub(super) fn restore_pages(&mut self) {
        let file = &self.paths.resume_state;
        let Ok(data) = fs::read(file) else {
            return;
        };
        let _ = fs::remove_file(file);
        let frames: Vec<SavedFrame> = match serde_json::from_slice(&data) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("{}: {e}", file.display());
                return;
            }
        };
        let mut frames = frames.into_iter();
        match frames.next() {
            Some(f) if f.page == SavedPage::Home => self.restore_frame(&f),
            _ => return,
        }
        for f in frames {
            let page = match &f.page {
                SavedPage::Home => break,
                SavedPage::Games => Page::Games,
                SavedPage::Recent => Page::Recent,
                SavedPage::Favourites => Page::Favourites,
                SavedPage::Apps => Page::Apps,
                SavedPage::Folder { emu, path } => {
                    match self.emulators.iter().position(|(e, _)| e.id == *emu) {
                        Some(emu) => Page::Folder {
                            emu,
                            path: path.clone(),
                        },
                        None => break,
                    }
                }
                SavedPage::Settings => Page::Settings,
                SavedPage::Downloads if self.finder.prefs().downloads_offered() => Page::Downloads,
                SavedPage::Downloads => break,
            };
            self.open(page);
            self.restore_frame(&f);
        }
    }

    /// Puts back the query, the filter and the selection of the top frame.
    fn restore_frame(&mut self, saved: &SavedFrame) {
        if let Some(frame) = self.stack.last_mut() {
            frame.query = saved.query.clone();
            frame.show_all = saved.show_all;
            frame.tab = saved.tab;
        }
        if !saved.query.is_empty() || saved.show_all {
            self.refilter();
            self.rebuild();
        }
        if let Some(frame) = self.stack.last_mut() {
            frame.selected = saved.selected;
            frame.scroll = saved.scroll;
        }
        // Moves a selection past the end of a shorter list back onto it.
        // The rows may be another tab's than those built at open.
        self.built_for = None;
        self.rebuild();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(page: Page, selected: usize) -> Frame {
        let mut f = Frame::new(page, Vec::new());
        f.selected = selected;
        f.scroll = selected / 2;
        f
    }

    #[test]
    fn saves_pages_up_to_one_that_cannot_open_again() {
        let stack = vec![
            frame(Page::Home, 2),
            frame(Page::Games, 5),
            frame(
                Page::Folder {
                    emu: 1,
                    path: PathBuf::from("Sub"),
                },
                7,
            ),
            frame(Page::Search, 0),
            frame(Page::Settings, 3),
        ];
        let ids = ["GB", "GBA"];
        let saved = saved_frames(&stack, |i| ids.get(i).copied());
        assert_eq!(saved.len(), 3);
        assert_eq!(
            saved[2].page,
            SavedPage::Folder {
                emu: "GBA".into(),
                path: PathBuf::from("Sub"),
            }
        );
        assert_eq!((saved[2].selected, saved[2].scroll), (7, 3));

        let json = serde_json::to_string(&saved).expect("json");
        let back: Vec<SavedFrame> = serde_json::from_str(&json).expect("parse");
        assert_eq!(back, saved);
    }

    #[test]
    fn unknown_emulator_ends_the_saved_pages() {
        let stack = vec![
            frame(Page::Home, 0),
            frame(
                Page::Folder {
                    emu: 9,
                    path: PathBuf::new(),
                },
                1,
            ),
        ];
        let saved = saved_frames(&stack, |_| None);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].page, SavedPage::Home);
    }
}
