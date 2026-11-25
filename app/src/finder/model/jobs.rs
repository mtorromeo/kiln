//! The download jobs: what the queue holds, its state and the ids that
//! keep a job unique across restarts. Below the worker and the catalogue
//! lists, which both show or change jobs.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::finder::model::sources::{self, Source};

use crate::systems::folders::RomFolder;

pub type JobId = u64;

/// A patch file and the disc it applies to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscFile {
    /// Patch file inside the archive.
    pub file: String,
    /// [`Disc::name`], or empty when the file's name doesn't tell: the disc
    /// is then found from the patch when it is applied.
    #[serde(default)]
    pub disc: String,
}

/// A queued download, persisted in `queue.json`. A `queue.json` of the
/// format before the download sources were per folder does not parse, and
/// the queue starts empty ([`load_queue`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: JobId,
    /// The destination folder, relative to the card's root (`Roms/GB`,
    /// [`sources::rom_rel`]).
    pub folder: String,
    /// The [`Source::id`] of the folder's source that has the file, or of
    /// its `[[patches]]` table for a patch job.
    pub source: String,
    /// The file's name in its source, also the installed name.
    pub name: String,
    pub size: u64,
    /// The file's own URL in `source`, from an index row, so that the job
    /// needs no new read of the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The CRC-32 that `source` gives for the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crc32: Option<u32>,
    /// The folder's other sources that have the file, in their order in
    /// the folder's file. A failed download goes on with the first one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<Fallback>,
    /// The file is downloaded and waits for its install.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub downloaded: bool,
    /// Set for a patch job: applies a patch to the installed base game
    /// instead of downloading a ROM. `name` is then the patched game's stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<PatchJob>,
    /// Set for a PICO-8 cart: its id on the Lexaloffle BBS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cart: Option<String>,
    /// The SD card the file goes to, chosen when the console has more than
    /// one. `None`: the boot card. Patch jobs use the card of their base
    /// game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<PathBuf>,
}

/// Another source of a [`Job`]'s file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    /// [`Source::id`].
    pub source: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crc32: Option<u32>,
}

impl Job {
    /// The system whose ROM folder the job goes to.
    pub fn system(&self) -> Option<&'static RomFolder> {
        sources::system_of(&self.folder)
    }

    /// Whether the job goes to `system`'s ROM folder.
    pub fn is_in(&self, system: &RomFolder) -> bool {
        self.folder == sources::rom_rel(system)
    }

    /// The job's source, from its folder's sources.
    pub fn source(&self) -> anyhow::Result<Source> {
        sources::folder(&self.folder)
            .source(&self.source)
            .cloned()
            .with_context(|| format!("{} has no source {} any more", self.folder, self.source))
    }

    /// The system of the job, or an error that names its folder.
    pub(crate) fn system_or_err(&self) -> anyhow::Result<&'static RomFolder> {
        self.system()
            .with_context(|| format!("{} is not a ROM folder Kiln knows", self.folder))
    }

    /// The card the job's file goes to.
    pub fn card_or<'a>(&'a self, boot: &'a Path) -> &'a Path {
        self.card.as_deref().unwrap_or(boot)
    }

    /// Switches to the next source of [`Job::fallbacks`]. False when there
    /// is none left.
    pub fn take_fallback(&mut self) -> bool {
        if self.fallbacks.is_empty() {
            return false;
        }
        let next = self.fallbacks.remove(0);
        self.source = next.source;
        self.size = next.size;
        self.url = next.url;
        self.crc32 = next.crc32;
        self.downloaded = false;
        true
    }
}

/// The patch of a patch [`Job`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchJob {
    /// [`patches::Patch::key`].
    pub key: String,
    /// Patch file inside the patch's archive; for a disc game, the
    /// [`patches::Choice::label`] of `discs`.
    pub file: String,
    /// Disc games: the patch files and their discs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discs: Vec<DiscFile>,
    /// Delete the original game once the patched copy is installed.
    #[serde(default)]
    pub remove_base: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JobState {
    Queued,
    Starting,
    /// Hash-checking data already on disk (resumed download).
    Checking,
    Downloading {
        done: u64,
        mib_per_sec: f64,
        peers: u32,
    },
    WaitingForPeers {
        done: u64,
    },
    /// The file is downloaded and waits for its turn to install.
    Downloaded,
    /// The job's SD card is not in the console.
    WaitingForCard,
    Installing,
    /// Applying a patch: work done of `total` (bytes written).
    Patching {
        done: u64,
        total: u64,
    },
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct JobView {
    pub job: Job,
    pub state: JobState,
}

/// A job id that stays unique across restarts (the queue is saved) without
/// keeping a counter.
pub fn new_job_id() -> JobId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64);
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(v) => last = v,
        }
    }
}
