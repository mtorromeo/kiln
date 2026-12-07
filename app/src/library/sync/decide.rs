//! What a Sync does with one file, from the record and the two sides.
//!
//! Kiln compares each side with the record, never one side's clock with
//! the other's. A side is [`Side::Same`] as at the last Sync,
//! [`Side::Changed`], or [`Side::Missing`]. A file that has no record yet
//! is changed on each side where it exists, so the first Sync with a
//! storage follows the same table: a file on one side only is copied, and
//! a file on both sides is compared.

/// One side of a file, against the record of its last Sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Missing,
    /// The file the record has.
    Same,
    /// Another file than the record's, or a file the record does not have.
    Changed,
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
}

/// The plan for a file whose sides are `local` and `remote`. A file in
/// Conflict is compared while it is on both sides, so a Sync never
/// overwrites either copy. A side that is missing takes the other side's
/// file, because Kiln deletes Saves on neither side.
pub fn plan(local: Side, remote: Side, conflict: bool) -> Plan {
    use Side::{Changed, Missing, Same};
    match (local, remote) {
        (Missing, Missing) => Plan::Forget,
        (Missing, _) => Plan::Download,
        (_, Missing) => Plan::Upload,
        _ if conflict => Plan::Compare,
        (Same, Same) => Plan::Nothing,
        (Changed, Same) => Plan::Upload,
        (Same, Changed) => Plan::Download,
        (Changed, Changed) => Plan::Compare,
    }
}

#[cfg(test)]
mod tests {
    use super::Side::{Changed, Missing, Same};
    use super::*;

    #[test]
    fn copies_the_side_that_changed() {
        assert_eq!(plan(Same, Same, false), Plan::Nothing);
        assert_eq!(plan(Changed, Same, false), Plan::Upload);
        assert_eq!(plan(Same, Changed, false), Plan::Download);
        assert_eq!(plan(Changed, Changed, false), Plan::Compare);
    }

    #[test]
    fn a_missing_side_gets_the_file_back() {
        assert_eq!(plan(Missing, Same, false), Plan::Download);
        assert_eq!(plan(Missing, Changed, false), Plan::Download);
        assert_eq!(plan(Same, Missing, false), Plan::Upload);
        assert_eq!(plan(Changed, Missing, false), Plan::Upload);
        assert_eq!(plan(Missing, Missing, false), Plan::Forget);
    }

    #[test]
    fn a_conflict_leaves_both_copies_alone() {
        for local in [Same, Changed] {
            for remote in [Same, Changed] {
                assert_eq!(plan(local, remote, true), Plan::Compare);
            }
        }
    }
}
