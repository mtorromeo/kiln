//! Who wrote each file of a game on a Sync storage: the Console name, and
//! for a Savestate the core.
//!
//! Each folder of a game's files has one JSON file in `.kiln/`, under the
//! same path ([`super::layout::Folder::writers`]). It maps each file's
//! name to its [`Writer`]. An entry holds the version of the file it is
//! about and the SHA-256 of its bytes, and counts only while the file
//! still has that version or those bytes: a file that a computer or a
//! console without Kiln overwrote has no writer. A version depends on the
//! protocol that reads the file, so a console that reaches the storage
//! over another protocol than the writer's finds the entry by the hash,
//! after it read the file. A Savestate without a writer, or written by a
//! core that this console's core cannot load (see [`super::compat`]), is
//! never written to this console.
//!
//! The console that uploads a file updates the entry after the upload,
//! with a write that expects the version it read. When another console
//! wrote in between, Kiln reads the file again and retries once. An entry
//! that is still missing only makes the file unknown to other consoles.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::finder::transport::share::{Changed, Expect, Share, fetch};

/// The core that wrote a Savestate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreTag {
    /// The core's `library_name`.
    pub name: String,
    /// The SHA-256 of the core's `.so` file: the build.
    pub hash: String,
    /// The version the core's `.info` file shows, which is not always the
    /// core's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The `library_version` the core gives. An entry that an older Kiln
    /// wrote has none, and its Savestate loads only in the same build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_version: Option<String>,
}

/// Who wrote one version of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writer {
    /// The version of the file that this entry is about.
    pub version: String,
    /// The SHA-256 of the file's bytes. An entry that an older Kiln wrote
    /// has none, and counts only for its version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The Console name of the console that wrote it.
    pub console: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreTag>,
    /// When it was written, in seconds since 1970, by the writer's clock.
    /// Only shown to the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<u64>,
}

/// The writers of the files of one folder of a game.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writers {
    #[serde(default)]
    files: BTreeMap<String, Writer>,
}

impl Writers {
    /// The writer of the file `name` at `version`, or of the copy of it
    /// whose bytes have the SHA-256 `hash`.
    pub fn of(&self, name: &str, version: &str, hash: Option<&str>) -> Option<&Writer> {
        self.files
            .get(name)
            .filter(|w| w.version == version || (hash.is_some() && w.hash.as_deref() == hash))
    }

    /// The entry of the file `name`, whatever version it is about.
    pub fn entry(&self, name: &str) -> Option<&Writer> {
        self.files.get(name)
    }

    /// The names of the files that have a writer.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    pub fn set(&mut self, name: &str, writer: Writer) {
        self.files.insert(name.to_owned(), writer);
    }

    pub fn remove(&mut self, name: &str) {
        self.files.remove(name);
    }
}

/// The writers in the file at `path` on `share`, and the file's version.
/// A missing file has no writers, and so has one that cannot be parsed.
pub async fn read(share: &dyn Share, path: &str, tmp: &Path) -> Result<(Writers, Option<String>)> {
    if share.version(path).await?.is_none() {
        return Ok((Writers::default(), None));
    }
    let (data, version) = fetch(share, path, tmp).await?;
    let writers = serde_json::from_slice(&data).unwrap_or_else(|e| {
        tracing::warn!("{path}: {e}");
        Writers::default()
    });
    Ok((writers, Some(version)))
}

/// Applies `change` to the writers in the file at `path` on `share`.
pub async fn update(
    share: &dyn Share,
    path: &str,
    tmp: &Path,
    change: impl Fn(&mut Writers),
) -> Result<()> {
    let mut tries = 0;
    loop {
        tries += 1;
        let (mut writers, version) = read(share, path, tmp).await?;
        let before = writers.clone();
        change(&mut writers);
        if writers == before {
            return Ok(());
        }
        let json = serde_json::to_vec_pretty(&writers)?;
        let expect = version.map_or(Expect::Absent, Expect::Version);
        match share.put(path, &json, expect).await {
            Ok(_) => return Ok(()),
            Err(e) if e.is::<Changed>() && tries < 2 => {
                tracing::info!("{path} changed during the update: reading it again");
            }
            Err(e) => return Err(e).with_context(|| format!("writing {path}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::transport::test::memory::Memory;

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn writer(version: &str) -> Writer {
        Writer {
            version: version.into(),
            hash: Some(format!("hash-{version}")),
            console: "Miyoo Mini Flip 3fa2".into(),
            core: Some(CoreTag {
                name: "gpSP".into(),
                hash: "abc".into(),
                version: None,
                library_version: Some("v1.1.0-74db5e5".into()),
            }),
            time: Some(1_764_500_000),
        }
    }

    #[test]
    fn an_entry_counts_for_its_version_or_its_bytes() {
        let mut w = Writers::default();
        w.set("Game.state1", writer("v1"));
        assert!(w.of("Game.state1", "v1", None).is_some());
        assert!(w.of("Game.state1", "v2", None).is_none());
        assert!(w.of("Game.state2", "v1", None).is_none());
        // Another protocol gives the same bytes another version.
        assert!(w.of("Game.state1", "v2", Some("hash-v1")).is_some());
        assert!(w.of("Game.state1", "v2", Some("other")).is_none());
    }

    #[test]
    fn updates_the_file_on_the_storage() {
        let dir = std::env::temp_dir().join(format!("kiln-test-writers-{}", std::process::id()));
        let tmp = dir.join("tmp");
        let share = Memory::default();
        let path = ".kiln/Savestates/gba/gpSP/Game.json";
        let (w, version) = run(read(&share, path, &tmp)).expect("read");
        assert_eq!((w, version), (Writers::default(), None));
        run(update(&share, path, &tmp, |w| {
            w.set("Game.state1", writer("v1"))
        }))
        .expect("update");
        run(update(&share, path, &tmp, |w| {
            w.set("Game.state2", writer("v2"))
        }))
        .expect("update");
        let (w, version) = run(read(&share, path, &tmp)).expect("read");
        assert!(version.is_some());
        assert_eq!(
            w.names().collect::<Vec<_>>(),
            ["Game.state1", "Game.state2"]
        );
        // Another console makes the file during the update: it is read
        // again, and both entries stay.
        let other = ".kiln/Savestates/gba/gpSP/Other.json";
        let mut theirs = Writers::default();
        theirs.set("Other.state3", writer("v3"));
        let json = serde_json::to_vec(&theirs).expect("json");
        *share.race.lock().unwrap() = Some((other.into(), json));
        run(update(&share, other, &tmp, |w| {
            w.set("Other.state1", writer("v1"))
        }))
        .expect("update");
        let (w, _) = run(read(&share, other, &tmp)).expect("read");
        assert_eq!(
            w.names().collect::<Vec<_>>(),
            ["Other.state1", "Other.state3"]
        );
        // A damaged file has no writers.
        share.add(path, b"{");
        let (w, _) = run(read(&share, path, &tmp)).expect("read");
        assert_eq!(w, Writers::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
