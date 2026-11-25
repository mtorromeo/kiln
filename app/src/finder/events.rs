//! The events that the worker sends to the UI and to the image and game
//! facts thread. The UI drains them with `WorkerHandle::drain`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use kiln_slintui::Waker;

use crate::finder::index::Index;
use crate::finder::install::patches;
use crate::finder::model::jobs::JobView;
use crate::systems::folders::RomFolder;

#[derive(Debug)]
pub enum Event {
    /// `Ok(None)`: no cached catalogue (with [`IndexMode::CachedOnly`]).
    /// An `Ok` index may still have [`Index::errors`] of some sources.
    Index {
        system: &'static RomFolder,
        result: Result<Option<Arc<Index>>, String>,
    },
    /// The catalogue of a [`Command::LoadFolder`].
    FolderIndex {
        folder: String,
        result: Result<Option<Arc<Index>>, String>,
    },
    Queue(Vec<JobView>),
    /// A game is installed in `system`'s ROM folder.
    Installed {
        system: &'static RomFolder,
        name: String,
    },
    /// A file is installed in a content folder that is not a ROM folder.
    FileInstalled {
        folder: String,
        name: String,
    },
    /// Progress of a [`Command::FetchArt`] batch.
    Art {
        system: &'static RomFolder,
        done: usize,
        total: usize,
        found: usize,
        /// Set when the batch stopped early.
        error: Option<String>,
    },
    /// The record of a game the panel asked for is saved (or the lookup
    /// failed).
    Info {
        system: &'static RomFolder,
        stem: String,
        /// For a game asked again from its menu
        /// ([`InfoMsg::One`] with `force`): whether ScreenScraper knows it,
        /// or the error.
        found: Option<Result<bool, String>>,
    },
    /// Progress of a batch of [`InfoMsg::Batch`].
    InfoBatch {
        system: &'static RomFolder,
        done: usize,
        total: usize,
        found: usize,
        /// Set when the batch stopped early.
        error: Option<String>,
    },
    /// Result of a [`Command::FetchSbi`]: how many files it saved.
    Sbi {
        result: Result<usize, String>,
    },
    /// The images thread starts fetching the images of a game, for a
    /// [`Command::FetchRemoteArt`], a [`Command::FetchArt`] or an install.
    /// `key` is the game's box art file (`thumbs::image_path`, or
    /// `thumbs::remote_image_path` for a game to download), which names its
    /// other images too.
    ArtStarted {
        key: PathBuf,
    },
    /// The images thread is done with the images of the game of `key`.
    /// `failed` is set when no image was saved because of an error.
    ArtFinished {
        key: PathBuf,
        failed: bool,
    },
    /// Bytes received for a [`Command::InspectPatch`].
    PatchProgress {
        key: String,
        done: u64,
        total: u64,
    },
    /// Result of a [`Command::InspectPatch`]: the ways to install the patch.
    PatchFiles {
        key: String,
        result: Result<Vec<patches::Choice>, String>,
    },
    Stopped,
}

#[derive(Debug)]
pub(crate) struct Events {
    tx: mpsc::Sender<Event>,
    waker: Arc<Waker>,
}

impl Events {
    /// The sending side, and the receiver that the UI drains.
    pub(crate) fn channel(waker: Arc<Waker>) -> (Events, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        (Events { tx, waker }, rx)
    }

    pub(crate) fn send(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            self.waker.notify();
        }
    }
}
