//! What the download lists show: the index entries that pass the filters,
//! grouped by game, and the text of their rows.

use crate::finder::index::{Entry, Index};
use crate::finder::install::patches::{Patch, PatchKind};
use crate::finder::model::jobs::JobState;
use crate::finder::model::names::{Flags, Query, normalize_into};

/// A filtered list whose items are groups of entries: the versions of one
/// game, or a single entry each when versions are not grouped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matches<T> {
    items: Vec<T>,
    /// Start of each list item in `items`.
    starts: Vec<u32>,
}

impl<T> Default for Matches<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            starts: Vec::new(),
        }
    }
}

impl<T> Matches<T> {
    /// Number of list items.
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// The entries of item `i`.
    pub fn item(&self, i: usize) -> &[T] {
        let Some(&start) = self.starts.get(i) else {
            return &[];
        };
        let end = self
            .starts
            .get(i + 1)
            .map_or(self.items.len(), |&e| e as usize);
        &self.items[start as usize..end]
    }

    /// Appends the items of `other`, mapping its entries with `f`.
    pub fn extend<U>(&mut self, other: Matches<U>, f: impl Fn(U) -> T) {
        let offset = self.items.len() as u32;
        self.starts
            .extend(other.starts.into_iter().map(|s| s + offset));
        self.items.extend(other.items.into_iter().map(f));
    }
}

/// Turns filtered entries (in list order) into list items: one per entry, or
/// with `grouped` one per game, ordered by the game's first entry.
pub fn group(mut entries: Vec<u32>, grouped: bool, group_of: impl Fn(u32) -> u32) -> Matches<u32> {
    if !grouped {
        let starts = (0..entries.len() as u32).collect();
        return Matches {
            items: entries,
            starts,
        };
    }
    // Group ids follow the list order, so a stable sort keeps both the games
    // and their versions in order.
    entries.sort_by_key(|&e| group_of(e));
    let mut starts = Vec::new();
    let mut last = None;
    for (i, &e) in entries.iter().enumerate() {
        let g = group_of(e);
        if last != Some(g) {
            starts.push(i as u32);
            last = Some(g);
        }
    }
    Matches {
        items: entries,
        starts,
    }
}

/// The entries matching `query`, without those flagged in `hidden`.
pub fn filter(index: &Index, query: &Query, hidden: Flags, norm: &mut String) -> Vec<u32> {
    index
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.flags.intersects(hidden))
        .filter(|(_, e)| matches(query, e.label(), norm))
        .map(|(i, _)| i as u32)
        .collect()
}

/// Whether `label` matches `query` (every word as a word prefix, ignoring
/// case and accents). An empty query matches everything.
pub fn matches(query: &Query, label: &str, norm: &mut String) -> bool {
    query.is_empty() || {
        normalize_into(label, norm);
        query.matches_normalized(norm)
    }
}

/// The games of `index` that can be downloaded: those matching `query` and
/// not flagged in `hidden`, without the ones `present` on the SD card, as
/// list items (one per game with `grouped`).
pub fn available(
    index: &Index,
    query: &Query,
    hidden: Flags,
    grouped: bool,
    present: impl Fn(&Entry) -> bool,
    norm: &mut String,
) -> Matches<u32> {
    let mut found = filter(index, query, hidden, norm);
    found.retain(|&e| !present(&index.entries[e as usize]));
    group(found, grouped, |e| index.entries[e as usize].group)
}

/// What a patch is called in lists: the hack's title, or the translation's
/// language.
pub fn patch_title(p: &Patch) -> String {
    match p.kind {
        PatchKind::Hack => p.title.to_owned(),
        PatchKind::Translation if p.lang.is_empty() => tr!("Translation").to_owned(),
        PatchKind::Translation => tr!("{language} translation", language = p.lang),
    }
}

/// Text a patch search matches against.
pub fn patch_search_text(p: &Patch) -> String {
    format!("{} {}", patch_title(p), p.describe())
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// A job's state in words, such as "42% · 1.2 MiB/s · 5 peers".
pub fn state_text(state: &JobState, size: u64) -> String {
    let pct = |done: u64| (done * 100).checked_div(size).unwrap_or(0);
    match state {
        JobState::Queued => tr!("queued").into(),
        JobState::Starting => tr!("starting…").into(),
        JobState::Checking => tr!("checking downloaded data…").into(),
        JobState::Downloading {
            done,
            mib_per_sec,
            peers,
        } => {
            trn!(
                "{percent}% · {speed} MiB/s · {n} peer",
                "{percent}% · {speed} MiB/s · {n} peers",
                *peers,
                percent = pct(*done),
                speed = format!("{mib_per_sec:.1}")
            )
        }
        JobState::WaitingForPeers { done } => {
            tr!("{percent}% · waiting for peers", percent = pct(*done))
        }
        JobState::Downloaded => tr!("waiting to install").into(),
        JobState::WaitingForCard => tr!("waiting for its SD card").into(),
        JobState::Installing => tr!("installing…").into(),
        JobState::Patching { done, total } => tr!(
            "patching… {percent}%",
            percent = (done * 100).checked_div(*total).unwrap_or(0)
        ),
        JobState::Failed(e) => tr!("failed: {e}", e),
    }
}

/// The badge of a job's row, its kind (see `Row` in `ui/app.slint`) and the
/// share downloaded, or -1 for no progress bar.
pub fn job_badge(state: &JobState, size: u64) -> (String, i32, f32) {
    let share = |done: u64| {
        if size > 0 {
            (done as f32 / size as f32).clamp(0.0, 1.0)
        } else {
            -1.0
        }
    };
    match state {
        JobState::Queued => (tr!("Queued").into(), 2, -1.0),
        JobState::Starting | JobState::Checking => (tr!("Starting").into(), 2, -1.0),
        JobState::Downloading { done, .. } => {
            let p = share(*done);
            let text = if p >= 0.0 {
                // The file can be complete while the rest of its last piece
                // (FBNeo's are 16 MB) is still on the way.
                format!("{}%", ((p * 100.0) as u32).min(99))
            } else {
                tr!("Downloading").into()
            };
            (text, 2, p)
        }
        JobState::WaitingForPeers { done } => (tr!("Waiting").into(), 3, share(*done)),
        JobState::Downloaded => (tr!("Waiting to install").into(), 2, 1.0),
        JobState::WaitingForCard => (tr!("Waiting for its SD card").into(), 3, -1.0),
        JobState::Installing => (tr!("Installing").into(), 2, 1.0),
        JobState::Patching { done, total } => {
            let p = if *total > 0 {
                (*done as f32 / *total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (format!("{}%", (p * 100.0) as u32), 2, p)
        }
        JobState::Failed(_) => (tr!("Failed").into(), 3, -1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::model::jobs::new_job_id;
    use crate::finder::model::sources::Folder;

    #[test]
    fn grouping_collects_versions_in_list_order() {
        // Entry i belongs to game GROUPS[i]; game 0 is split by entry 1.
        const GROUPS: [u32; 5] = [0, 1, 0, 2, 2];
        let m = group(vec![0, 1, 2, 3, 4], true, |e| GROUPS[e as usize]);
        assert_eq!(m.len(), 3);
        assert_eq!(m.item(0), [0, 2]);
        assert_eq!(m.item(1), [1]);
        assert_eq!(m.item(2), [3, 4]);
        assert!(m.item(3).is_empty());

        let flat = group(vec![0, 1, 2], false, |e| GROUPS[e as usize]);
        assert_eq!(flat.len(), 3);
        assert_eq!(flat.item(1), [1]);
    }

    #[test]
    fn matches_extend_offsets_items() {
        let mut m: Matches<(u8, u32)> = Matches::default();
        m.extend(group(vec![5, 6], true, |_| 0), |e| (1, e));
        m.extend(group(vec![7], true, |_| 0), |e| (2, e));
        assert_eq!(m.len(), 2);
        assert_eq!(m.item(0), [(1, 5), (1, 6)]);
        assert_eq!(m.item(1), [(2, 7)]);
    }

    fn index() -> Index {
        let sources =
            Folder::from_toml("format = 1\n[[source]]\nurl = \"torrent://x/gb.torrent\"").sources;
        let names = [
            "Tetris (World) (Rev 1).zip",
            "Tetris (Japan).zip",
            "Tetris (World) (Beta).zip",
            "Wario Land (USA).zip",
            "Zelda (USA).zip",
        ];
        let lines: String = names
            .iter()
            .enumerate()
            .map(|(i, n)| format!("0\t{i}\t100\t{n}\n"))
            .collect();
        Index::from_lines(&sources, &lines)
    }

    #[test]
    fn available_leaves_out_present_and_hidden_games() {
        let index = index();
        let mut norm = String::new();
        let hidden = crate::finder::model::names::Category::Beta.flag();
        let present = |e: &Entry| e.stem() == "Zelda (USA)";
        let label = |m: &Matches<u32>, i: usize| -> Vec<&str> {
            m.item(i)
                .iter()
                .map(|&e| index.entries[e as usize].label())
                .collect()
        };

        let all = Query::new("");
        let m = available(&index, &all, hidden, true, present, &mut norm);
        assert_eq!(m.len(), 2, "Tetris and Wario Land; Zelda is on the SD card");
        assert_eq!(label(&m, 0), ["Tetris (Japan)", "Tetris (World) (Rev 1)"]);
        assert_eq!(label(&m, 1), ["Wario Land (USA)"]);

        let m = available(&index, &all, Flags::default(), false, present, &mut norm);
        assert_eq!(
            m.len(),
            4,
            "the beta shows without the filter, one row each"
        );

        let m = available(&index, &Query::new("war"), hidden, true, present, &mut norm);
        assert_eq!(m.len(), 1);
        assert_eq!(label(&m, 0), ["Wario Land (USA)"]);

        let m = available(&index, &Query::new("zel"), hidden, true, present, &mut norm);
        assert!(m.is_empty());
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(73283), "72 KB");
        assert_eq!(human_size(279_813_391), "267 MB");
        assert_eq!(human_size(1536 * 1024 * 1024), "1.5 GB");
    }

    #[test]
    fn job_badges_show_progress() {
        let d = JobState::Downloading {
            done: 50,
            mib_per_sec: 1.0,
            peers: 3,
        };
        assert_eq!(job_badge(&d, 200), ("25%".to_owned(), 2, 0.25));
        assert_eq!(job_badge(&JobState::Queued, 200).2, -1.0);
        let w = job_badge(&JobState::WaitingForPeers { done: 100 }, 200);
        assert_eq!((w.0.as_str(), w.2), ("Waiting", 0.5));
        let installing = job_badge(&JobState::Downloaded, 200);
        assert_eq!(
            (installing.0.as_str(), installing.2),
            ("Waiting to install", 1.0)
        );
        let card = job_badge(&JobState::WaitingForCard, 200);
        assert_eq!((card.0.as_str(), card.1), ("Waiting for its SD card", 3));
    }

    #[test]
    fn job_ids_are_unique() {
        assert_ne!(new_job_id(), new_job_id());
    }
}
