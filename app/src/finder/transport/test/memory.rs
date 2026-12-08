//! A share in memory, for the tests of writes and of save sync.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use anyhow::{Context as _, Result};

use crate::finder::transport::share::{Changed, FileOps, MissingFolder, Stat};
use crate::finder::transport::{
    BoxFuture, Control, Downloaded, Progress, RemoteFile, Resume, Support, Transport,
};

/// Files and folders in memory, with a version that grows at each write.
#[derive(Default)]
pub struct Memory {
    files: Mutex<BTreeMap<String, (Vec<u8>, u32)>>,
    folders: Mutex<BTreeSet<String>>,
    next: AtomicU32,
    /// A file another client writes when the next rename comes.
    pub race: Mutex<Option<(String, Vec<u8>)>>,
    /// Versions in whole seconds: the next write is in the same second as
    /// the write before it, and gets its version.
    pub coarse: AtomicBool,
    /// How many downloads ran.
    pub reads: AtomicU32,
}

impl Memory {
    /// Writes `data` at `path` as another client would, with its folders.
    pub fn add(&self, path: &str, data: &[u8]) {
        let v = self.next.fetch_add(1, Ordering::Relaxed);
        let mut folders = self.folders.lock().unwrap();
        for dir in parents(path) {
            folders.insert(dir.to_owned());
        }
        self.files
            .lock()
            .unwrap()
            .insert(path.to_owned(), (data.to_vec(), v));
    }

    pub fn names(&self) -> Vec<String> {
        self.files.lock().unwrap().keys().cloned().collect()
    }

    pub fn data(&self, path: &str) -> Option<Vec<u8>> {
        self.files.lock().unwrap().get(path).map(|f| f.0.clone())
    }

    pub fn version_now(&self, path: &str) -> Option<String> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|f| format!("v{}", f.1))
    }

    pub fn remove(&self, path: &str) {
        self.files.lock().unwrap().remove(path);
    }
}

/// The folders of `path` below the root, the outermost first.
fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i])
}

/// The folder of `path` without its trailing `/`, empty for the root.
fn folder(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

impl FileOps for Memory {
    async fn stat(&self, path: &str) -> Result<Option<Stat>> {
        let files = self.files.lock().unwrap();
        Ok(files.get(path).map(|(data, v)| Stat {
            version: format!("v{v}"),
            size: Some(data.len() as u64),
            time: None,
        }))
    }

    async fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let dir = folder(path);
        if !dir.is_empty() && !self.folders.lock().unwrap().contains(dir) {
            return Err(MissingFolder.into());
        }
        if self.coarse.swap(false, Ordering::Relaxed) {
            let v = self.next.load(Ordering::Relaxed).saturating_sub(1);
            self.files
                .lock()
                .unwrap()
                .insert(path.to_owned(), (data.to_vec(), v));
        } else {
            self.add(path, data);
        }
        Ok(())
    }

    async fn make_folder(&self, path: &str) -> Result<()> {
        let parent = folder(path);
        let mut folders = self.folders.lock().unwrap();
        anyhow::ensure!(parent.is_empty() || folders.contains(parent), "no parent");
        folders.insert(path.to_owned());
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        if let Some((other, data)) = self.race.lock().unwrap().take() {
            self.add(&other, &data);
        }
        let mut files = self.files.lock().unwrap();
        if !replace && files.contains_key(to) {
            return Err(Changed.into());
        }
        let file = files.remove(from).context("no file")?;
        files.insert(to.to_owned(), file);
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<()> {
        self.remove(path);
        Ok(())
    }
}

impl Transport for Memory {
    fn support<'a>(&'a self, _: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(async {
            Ok(Support {
                ranges: true,
                resume: false,
            })
        })
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteFile>>> {
        Box::pin(async move {
            let inside =
                |p: &str| format!("{}/", folder(p)) == dir || (dir.is_empty() && !p.contains('/'));
            let files = self.files.lock().unwrap();
            let folders = self.folders.lock().unwrap();
            let files = files
                .iter()
                .filter(|(p, _)| inside(p))
                .map(|(p, (data, v))| RemoteFile {
                    path: p.clone(),
                    size: Some(data.len() as u64),
                    version: Some(format!("v{v}")),
                    ..RemoteFile::default()
                });
            let folders = folders.iter().filter(|p| inside(p)).map(|p| RemoteFile {
                path: p.clone(),
                dir: true,
                ..RemoteFile::default()
            });
            Ok(files.chain(folders).collect())
        })
    }

    fn read_range<'a>(
        &'a self,
        file: &'a RemoteFile,
        offset: u64,
        len: u64,
        _: &'a Progress,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let data = self.data(&file.path).context("no file")?;
            let start = (offset as usize).min(data.len());
            let end = (start + len as usize).min(data.len());
            Ok(data[start..end].to_vec())
        })
    }

    fn download<'a>(
        &'a self,
        file: &'a RemoteFile,
        dest: &'a Path,
        _: Resume,
        _: Control<'a>,
    ) -> BoxFuture<'a, Result<Downloaded>> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let (data, version) = {
                let files = self.files.lock().unwrap();
                let (data, v) = files.get(&file.path).context("no file")?;
                (data.clone(), format!("v{v}"))
            };
            std::fs::write(dest, &data)?;
            Ok(Downloaded {
                bytes: data.len() as u64,
                restarted: true,
                version: Some(version),
            })
        })
    }
}
