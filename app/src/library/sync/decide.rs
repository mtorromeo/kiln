//! What a Sync does with one file, from the record and the two sides.
//!
//! Kiln compares each side with the record, never one side's clock with
//! the other's. A side is [`Side::Same`] as at the last Sync,
//! [`Side::Changed`], or [`Side::Missing`]. A file that has no record yet
//! is changed on each side where it exists, so the first Sync with a
//! storage follows the same table: a file on one side only is copied, and
//! a file on both sides is compared.
//!
//! The remote side ([`Remote`]) has two more states. [`Remote::Unusable`]
//! is a file this console cannot load: a Savestate of another core, or of
//! a writer Kiln does not know. It is never written to this console, and
//! never overwritten. When this console's copy changed too, the two are
//! compared once: the same bytes are in step, and other bytes a Conflict
//! that later Syncs keep without reading the file again. [`Remote::Declined`] is the version the user deleted from
//! this console and left on the storage. It is not downloaded again, and a new file of
//! this console replaces it, as it would replace its own old copy.

/// The local side of a file, against the record of its last Sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Missing,
    /// The file the record has.
    Same,
    /// Another file than the record's, or a file the record does not have.
    Changed,
}

/// The remote side of a file, against the record of its last Sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    Missing,
    Same,
    Changed,
    /// A changed file that this console cannot load.
    Unusable,
    /// The version this console declined.
    Declined,
}

/// What to do with a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Both sides are as at the last Sync.
    Nothing,
    /// Copy this console's file to the Sync storage.
    Upload,
    /// Copy the Sync storage's file to this console.
    Download,
    /// Read both files: the same bytes are in step, other bytes a Conflict.
    Compare,
    /// The file is on neither side: the record forgets it.
    Forget,
    /// Both sides changed, the remote file cannot be loaded here, and a
    /// Sync compared the two already: a Conflict without comparing again.
    Conflict,
}

/// The plan for a file whose sides are `local` and `remote`. A file in
/// Conflict is compared while it is on both sides, so a Sync never
/// overwrites either copy. A side that is missing takes the other side's
/// file, because Kiln deletes Saves on neither side.
pub fn plan(local: Side, remote: Remote, conflict: bool) -> Plan {
    use Side::{Changed, Missing, Same};
    match (local, remote) {
        (Missing, Remote::Missing) => Plan::Forget,
        (Missing | Same, Remote::Unusable) | (Missing, Remote::Declined) => Plan::Nothing,
        (Changed, Remote::Unusable) if conflict => Plan::Conflict,
        (Changed, Remote::Unusable) => Plan::Compare,
        (Missing, _) => Plan::Download,
        (_, Remote::Missing | Remote::Declined) => Plan::Upload,
        _ if conflict => Plan::Compare,
        (Same, Remote::Same) => Plan::Nothing,
        (Changed, Remote::Same) => Plan::Upload,
        (Same, Remote::Changed) => Plan::Download,
        (Changed, Remote::Changed) => Plan::Compare,
    }
}

#[cfg(test)]
mod tests {
    use super::Side::{Changed, Missing, Same};
    use super::*;

    #[test]
    fn copies_the_side_that_changed() {
        assert_eq!(plan(Same, Remote::Same, false), Plan::Nothing);
        assert_eq!(plan(Changed, Remote::Same, false), Plan::Upload);
        assert_eq!(plan(Same, Remote::Changed, false), Plan::Download);
        assert_eq!(plan(Changed, Remote::Changed, false), Plan::Compare);
    }

    #[test]
    fn a_missing_side_gets_the_file_back() {
        assert_eq!(plan(Missing, Remote::Same, false), Plan::Download);
        assert_eq!(plan(Missing, Remote::Changed, false), Plan::Download);
        assert_eq!(plan(Same, Remote::Missing, false), Plan::Upload);
        assert_eq!(plan(Changed, Remote::Missing, false), Plan::Upload);
        assert_eq!(plan(Missing, Remote::Missing, false), Plan::Forget);
    }

    #[test]
    fn an_unusable_file_is_compared_once_and_never_overwritten() {
        assert_eq!(plan(Missing, Remote::Unusable, false), Plan::Nothing);
        assert_eq!(plan(Same, Remote::Unusable, false), Plan::Nothing);
        assert_eq!(plan(Changed, Remote::Unusable, false), Plan::Compare);
        assert_eq!(plan(Changed, Remote::Unusable, true), Plan::Conflict);
    }

    #[test]
    fn a_declined_file_stays_until_this_console_has_a_new_one() {
        assert_eq!(plan(Missing, Remote::Declined, false), Plan::Nothing);
        assert_eq!(plan(Changed, Remote::Declined, false), Plan::Upload);
    }

    #[test]
    fn a_conflict_leaves_both_copies_alone() {
        for local in [Same, Changed] {
            for remote in [Remote::Same, Remote::Changed] {
                assert_eq!(plan(local, remote, true), Plan::Compare);
            }
        }
    }
}
