//! Support of the transports' tests: the transports run against real
//! servers.

#[cfg(any(feature = "webdav", feature = "smb", feature = "ftp", feature = "sftp"))]
pub mod memory;
pub mod server;
