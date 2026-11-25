//! Zone names that both the firmware modules and the dispatcher use, kept
//! apart from either so that neither imports the other.

/// The zone with no offset, listed before the regions.
pub const UTC: &str = "Etc/UTC";
