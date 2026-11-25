//! Game images from thumbnails.libretro.com. The box art is saved as
//! `Roms/<X>/Imgs/<game>.png`, where Onion's game list shows it (`Imgs/<X>/`
//! on the stock Miyoo firmware, see [`image_dir`]), and the screenshot and
//! the title screen in the `Snaps/` and `Titles/` folders inside it (see
//! [`kind_path`]). When thumbnails.libretro.com lacks a folder, the listing
//! and the images come from libretro's GitHub repositories.
//!
//! libretro names its images after the No-Intro / Redump / FBNeo titles, so
//! the ROM name is usually an exact hit. When it is not (another revision or
//! region), the folder listing is downloaded once, cached, and searched by
//! title. Images are resized to the size Onion's `pngScale` gives them (`finder::scale`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::finder::index;
use crate::finder::install::scale;
use crate::finder::model::names;
use crate::finder::model::paths::Paths;
use crate::finder::model::systems::SetList;
use crate::systems::folders::RomFolder;

/// A kind of game image on thumbnails.libretro.com.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArtKind {
    Boxart,
    Snap,
    Title,
}

impl ArtKind {
    pub const ALL: [ArtKind; 3] = [ArtKind::Boxart, ArtKind::Snap, ArtKind::Title];

    /// Folder name on thumbnails.libretro.com. Onion's `RetroarchMediaType`
    /// uses the same name.
    pub fn dir(self) -> &'static str {
        match self {
            ArtKind::Boxart => "Named_Boxarts",
            ArtKind::Snap => "Named_Snaps",
            ArtKind::Title => "Named_Titles",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ArtKind::Boxart => tr!("Box art"),
            ArtKind::Snap => tr!("Screenshot"),
            ArtKind::Title => tr!("Title screen"),
        }
    }

    /// The folder inside a system's image folder for this type: none for
    /// box art, which is `Imgs/<stem>.png`, the image Onion's game list
    /// shows.
    pub fn subdir(self) -> Option<&'static str> {
        match self {
            ArtKind::Boxart => None,
            ArtKind::Snap => Some("Snaps"),
            ArtKind::Title => Some("Titles"),
        }
    }
}

const BASE: &str = "https://thumbnails.libretro.com";
/// The same images in one GitHub repository per libretro folder, used when
/// thumbnails.libretro.com does not have a folder.
const MIRROR_RAW: &str = "https://raw.githubusercontent.com/libretro-thumbnails";
const MIRROR_API: &str = "https://api.github.com/repos/libretro-thumbnails";
/// Largest GitHub tree listing read (FBNeo's snaps are about 4 MB).
const MAX_TREE: usize = 16 << 20;
/// Largest image Onion's game list shows (and its Scraper writes).
const MAX_W: u32 = 250;
const MAX_H: u32 = 360;
/// Bigger downloads are not images we want.
const MAX_PNG: usize = 8 << 20;
const LISTING_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// An empty listing is asked again sooner: the folder may have been missing
/// only for a while.
const EMPTY_LISTING_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const IMAGE_TIMEOUT: Duration = Duration::from_secs(60);
const LISTING_TIMEOUT: Duration = Duration::from_secs(180);
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// libretro's file name for a title: characters invalid on some filesystems
/// become `_` (`Mortal Kombat I & II` → `Mortal Kombat I _ II`).
pub fn libretro_name(title: &str) -> String {
    title
        .chars()
        .map(|c| match c {
            '&' | '*' | '/' | ':' | '`' | '<' | '>' | '?' | '\\' | '|' | '"' => '_',
            c => c,
        })
        .collect()
}

/// Percent-encodes `s` for a URL path segment.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3 / 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~()',!".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).replace("&amp;", "&")
}

fn image_url(dir: &str, kind: ArtKind, name: &str) -> String {
    format!("{BASE}/{}/{}/{}.png", encode(dir), kind.dir(), encode(name))
}

/// The GitHub repository of libretro folder `dir`: spaces become `_`.
fn mirror_repo(dir: &str) -> String {
    dir.replace(' ', "_")
}

fn mirror_image_url(dir: &str, kind: ArtKind, name: &str) -> String {
    format!(
        "{MIRROR_RAW}/{}/master/{}/{}.png",
        encode(&mirror_repo(dir)),
        kind.dir(),
        encode(name)
    )
}

fn mirror_tree_url(dir: &str, kind: ArtKind) -> String {
    format!(
        "{MIRROR_API}/{}/git/trees/master:{}",
        encode(&mirror_repo(dir)),
        kind.dir()
    )
}

/// The `.png` names of a GitHub tree listing, without symbolic links
/// (mode `120000`), whose raw content is the link target.
fn mirror_entries(json: &[u8]) -> anyhow::Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Tree {
        tree: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        path: String,
        mode: String,
    }
    let tree: Tree = serde_json::from_slice(json).context("reading the GitHub listing")?;
    Ok(tree
        .tree
        .into_iter()
        .filter(|e| e.mode != "120000")
        .filter_map(|e| e.path.strip_suffix(".png").map(str::to_owned))
        .collect())
}

/// Titles to look up for game `stem` of `system`, best first. Empty for
/// games that get no image (BIOS sets).
pub fn candidates(paths: &Paths, system: &RomFolder, stem: &str) -> Vec<String> {
    let titles = arcade_titles(paths, system, [stem]);
    candidates_in(
        crate::finder::model::sources::rom_folder(system).sets(),
        titles.get(stem).map(String::as_str),
        stem,
    )
}

/// [`candidates`] with the set list of the folder's sources and the
/// game's full name from [`arcade_titles`]: the set list's title, the full
/// name, then `stem` itself.
pub fn candidates_in(sets: Option<SetList>, arcade: Option<&str>, stem: &str) -> Vec<String> {
    let set = sets.and_then(|s| index::set_title(s, stem));
    if set.is_some_and(|t| t.bios) || arcade.is_some_and(|t| t.starts_with("[BIOS]")) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for title in set.map(|t| t.title).into_iter().chain(arcade).chain([stem]) {
        if !out.iter().any(|o| o == title) {
            out.push(title.to_owned());
        }
    }
    out
}

/// The full names of the arcade sets `stems` of `system`, the ones the
/// game list shows ([`crate::finder::arcade_names::titles`]), when the
/// emulator that starts the folder's games
/// ([`crate::library::emulators::for_folder`]) names them by shortname;
/// empty otherwise.
pub fn arcade_titles<'a>(
    paths: &Paths,
    system: &RomFolder,
    stems: impl IntoIterator<Item = &'a str>,
) -> HashMap<String, String> {
    let emus = crate::library::emulators::all();
    if !crate::library::emulators::for_folder(&emus, system).is_some_and(|e| e.shortname) {
        return HashMap::new();
    }
    let wanted: std::collections::HashSet<&str> = stems.into_iter().collect();
    crate::finder::arcade_names::titles(&paths.arcade_names, &wanted)
}

/// Where the game list looks for the image of game `stem` of `system` in
/// `roms_dir`. See [`image_dir`].
pub fn image_path(roms_dir: &Path, stem: &str) -> PathBuf {
    image_dir(roms_dir).join(format!("{stem}.png"))
}

/// Where the image of type `kind` of game `stem` in `roms_dir` is: the box
/// art at [`image_path`], the other types in a folder of the image folder.
pub fn kind_path(roms_dir: &Path, stem: &str, kind: ArtKind) -> PathBuf {
    in_kind_dir(&image_path(roms_dir, stem), kind)
}

/// The image of type `kind` for the box art at `boxart`, which is
/// `<image folder>/<stem>.png`.
pub fn in_kind_dir(boxart: &Path, kind: ArtKind) -> PathBuf {
    match (kind.subdir(), boxart.parent(), boxart.file_name()) {
        (Some(sub), Some(dir), Some(name)) => dir.join(sub).join(name),
        _ => boxart.to_owned(),
    }
}

/// Every image of game `stem` in `roms_dir`, one per type, the box art
/// first.
pub fn all_images(roms_dir: &Path, stem: &str) -> Vec<PathBuf> {
    ArtKind::ALL
        .into_iter()
        .map(|kind| kind_path(roms_dir, stem, kind))
        .collect()
}

/// The folder with the images of the games in `roms_dir`
/// (`<card>/Roms/<X>`): the `imgpath` of the emulator in `<card>/Emu/` or
/// `<card>/RApp/` whose `rompath` is `roms_dir` (`Imgs/<X>` on the stock
/// Miyoo firmware), else `Roms/<X>/Imgs` (Onion, the RG35XXSP).
pub fn image_dir(roms_dir: &Path) -> PathBuf {
    crate::finder::model::paths::emulator_of(roms_dir)
        .and_then(|(dir, config)| {
            Some(crate::finder::model::paths::lexical(
                &dir.join(config.get("imgpath")?.as_str()?.trim()),
            ))
        })
        .unwrap_or_else(|| roms_dir.join("Imgs"))
}

/// Images of games to download kept in the cache, at most this many per
/// system: the oldest go first.
const REMOTE_IMAGES_KEPT: usize = 300;

/// Where the image of type `kind` of a game to download goes:
/// `cache/art/<system>/`, or a folder in it for the types other than box
/// art, not the ROM folder, so that games never installed leave nothing
/// there. [`Fetcher::fetch`] moves it to the image folder when the game is
/// installed.
pub fn remote_image_path(paths: &Paths, system: &RomFolder, stem: &str, kind: ArtKind) -> PathBuf {
    in_kind_dir(
        &paths
            .cache
            .join("art")
            .join(system.id)
            .join(format!("{stem}.png")),
        kind,
    )
}

/// Deletes the oldest images of `dir` beyond [`REMOTE_IMAGES_KEPT`].
fn prune_remote_images(dir: &Path) {
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            // The folders of the other image types are pruned on their own.
            meta.is_file().then_some(())?;
            Some((meta.modified().ok()?, e.path()))
        })
        .collect();
    if files.len() <= REMOTE_IMAGES_KEPT {
        return;
    }
    files.sort();
    for (_, path) in &files[..files.len() - REMOTE_IMAGES_KEPT] {
        let _ = fs::remove_file(path);
    }
}

/// Lowercase tags of a name: `Game (USA, Europe) (Rev 1)[!]` →
/// `["usa, europe", "rev 1", "!"]`.
fn tags(tag_part: &str) -> Vec<String> {
    tag_part
        .split(['(', ')', '[', ']'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The disc number of a `disc N` tag.
fn disc_number(tag: &str) -> Option<&str> {
    tag.strip_prefix("disc ")
}

/// File names of one libretro folder (one system, one image type).
#[derive(Debug, Default)]
pub struct ThumbList {
    /// Without `.png`, sorted.
    names: Vec<String>,
    /// Normalized title → indices into `names`.
    by_title: HashMap<String, Vec<u32>>,
}

impl ThumbList {
    pub fn new(mut names: Vec<String>) -> Self {
        names.sort();
        names.dedup();
        let mut by_title: HashMap<String, Vec<u32>> = HashMap::new();
        for (i, name) in names.iter().enumerate() {
            by_title.entry(title_key(name)).or_default().push(i as u32);
        }
        Self { names, by_title }
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The image for `wanted`: its exact name, or else the image with the
    /// same title whose tags (region first) are closest.
    pub fn best_match(&self, wanted: &str) -> Option<&str> {
        let exact = libretro_name(wanted);
        if let Ok(i) = self.names.binary_search(&exact) {
            return Some(&self.names[i]);
        }
        let ids = self.by_title.get(&title_key(&exact))?;
        let mut want = tags(names::split_title(&exact).1);
        want.retain(|t| disc_number(t).is_none());
        let region: Vec<&str> = want.first().map_or(Vec::new(), |r| r.split(", ").collect());
        ids.iter()
            .filter_map(|&i| {
                let name = &self.names[i as usize];
                let mut have = tags(names::split_title(name).1);
                // A multi-disc game is shown by the first disc's image.
                if have
                    .iter()
                    .any(|t| disc_number(t).is_some_and(|n| n != "1"))
                {
                    return None;
                }
                have.retain(|t| disc_number(t).is_none());
                let mut score: i32 = 0;
                if let Some(first) = have.first() {
                    if want.first() == Some(first) {
                        score += 100;
                    } else if first.split(", ").any(|r| region.contains(&r)) {
                        score += 50;
                    } else {
                        // No region in common: the most widely released.
                        score += first
                            .split(", ")
                            .map(|r| match r {
                                "world" => 30,
                                "usa" => 20,
                                "europe" => 10,
                                _ => 0,
                            })
                            .max()
                            .unwrap_or(0);
                    }
                }
                let common = have.iter().filter(|t| want.contains(t)).count() as i32;
                score += 10 * common - (have.len() as i32 - common);
                Some((score, name.as_str()))
            })
            // Ties go to the first name in sort order.
            .rev()
            .max_by_key(|&(score, _)| score)
            .map(|(_, name)| name)
    }
}

/// Title without tags, normalized for comparison.
fn title_key(name: &str) -> String {
    let mut key = String::new();
    names::normalize_into(names::split_title(name).0, &mut key);
    key.trim().to_owned()
}

/// The `.png` file named by an Apache index line, if any.
fn listing_entry(line: &str) -> Option<String> {
    let start = line.find("href=\"")? + 6;
    let end = start + line[start..].find('"')?;
    let href = &line[start..end];
    let name = href.strip_suffix(".png")?;
    (!name.contains('/') && !name.starts_with('?')).then(|| decode(name))
}

/// Downloads and installs game images, one at a time.
pub struct Fetcher {
    http: reqwest::Client,
    paths: Paths,
    /// Listings used by the current batch.
    lists: HashMap<(&'static str, ArtKind), Arc<ThumbList>>,
    /// thumbnails.libretro.com lacked a folder that GitHub has: images come
    /// from GitHub.
    mirror: bool,
}

impl Fetcher {
    pub fn new(http: reqwest::Client, paths: Paths) -> Self {
        Self {
            http,
            paths,
            lists: HashMap::new(),
            mirror: false,
        }
    }

    /// Frees the listings held in memory.
    pub fn forget_lists(&mut self) {
        self.lists.clear();
    }

    /// Finds and installs the images of `kinds` that game `stem` lacks, each
    /// at its [`kind_path`]. With `bulk`, names are resolved from the folder
    /// listing (one request per image found); otherwise the exact name is
    /// tried first. Gives the types saved. A type that fails is logged and
    /// the next one is tried; the error comes back only when no type was
    /// saved.
    pub async fn fetch(
        &mut self,
        system: &'static RomFolder,
        stem: &str,
        kinds: &[ArtKind],
        bulk: bool,
    ) -> anyhow::Result<Vec<ArtKind>> {
        let roms = self.paths.game_dir(system, stem);
        let mut saved = Vec::new();
        let mut error = None;
        for &kind in kinds {
            // Where the image folder is the ROM folder (PICO-8), a folder in
            // it would show as a folder of games.
            if kind.subdir().is_some() && image_dir(&roms) == roms {
                continue;
            }
            let dest = kind_path(&roms, stem, kind);
            if dest.exists() {
                continue;
            }
            // Fetched while the game was a download row.
            let cached = remote_image_path(&self.paths, system, stem, kind);
            if cached.is_file() {
                if let Some(dir) = dest.parent() {
                    fs::create_dir_all(dir)?;
                }
                if fs::rename(&cached, &dest).is_ok() {
                    info!("image {stem}: {} from the cache", kind.dir());
                    saved.push(kind);
                    continue;
                }
            }
            match self.find_into(system, stem, kind, bulk, &dest).await {
                Ok(true) => saved.push(kind),
                Ok(false) => {}
                Err(e) => {
                    warn!("{} for {stem}: {e:#}", kind.dir());
                    error = Some(e);
                }
            }
        }
        match error {
            Some(e) if saved.is_empty() => Err(e),
            _ => Ok(saved),
        }
    }

    /// Finds and saves the images of `kinds` for game `stem`, not installed
    /// yet, at [`remote_image_path`]. True when one of them is there. As in
    /// [`Fetcher::fetch`], the error comes back only when none is there.
    pub async fn fetch_remote(
        &mut self,
        system: &'static RomFolder,
        stem: &str,
        kinds: &[ArtKind],
    ) -> anyhow::Result<bool> {
        let mut any = false;
        let mut error = None;
        for &kind in kinds {
            let dest = remote_image_path(&self.paths, system, stem, kind);
            if dest.exists() {
                any = true;
                continue;
            }
            match self.find_into(system, stem, kind, false, &dest).await {
                Ok(found) => any |= found,
                Err(e) => {
                    warn!("{} for {stem}: {e:#}", kind.dir());
                    error = Some(e);
                }
            }
            if let Some(dir) = dest.parent() {
                let dir = dir.to_owned();
                let _ = tokio::task::spawn_blocking(move || prune_remote_images(&dir)).await;
            }
        }
        match error {
            Some(e) if !any => Err(e),
            _ => Ok(any),
        }
    }

    /// Searches libretro's folders for an image of type `kind` of `stem` and
    /// saves it at `dest`. True when one was saved.
    async fn find_into(
        &mut self,
        system: &'static RomFolder,
        stem: &str,
        kind: ArtKind,
        bulk: bool,
        dest: &Path,
    ) -> anyhow::Result<bool> {
        let wanted = candidates(&self.paths, system, stem);
        if wanted.is_empty() {
            return Ok(false);
        }
        for &dir in system.thumbs() {
            let mut list = self.cached_list(dir, kind).await;
            if list.is_none() && !bulk {
                for name in &wanted {
                    let name = libretro_name(name);
                    if let Some(data) = self.download(dir, kind, &name, false).await? {
                        self.install(data, dest).await?;
                        info!("image {stem}: {} {name}", kind.dir());
                        return Ok(true);
                    }
                }
            }
            if list.is_none() {
                list = Some(self.list(dir, kind).await?);
            }
            let list = list.expect("set above");
            let Some(name) = wanted.iter().find_map(|w| list.best_match(w)) else {
                continue;
            };
            let name = name.to_owned();
            if let Some(data) = self.download(dir, kind, &name, true).await? {
                self.install(data, dest).await?;
                info!("image {stem}: {} {name}", kind.dir());
                return Ok(true);
            }
        }
        info!("no {} for {stem}", kind.dir());
        Ok(false)
    }

    fn listing_path(&self, dir: &str, kind: ArtKind) -> PathBuf {
        self.paths
            .thumbs_cache()
            .join(dir)
            .join(format!("{}.txt", kind.dir()))
    }

    /// The listing from memory or a fresh enough cache file.
    async fn cached_list(&mut self, dir: &'static str, kind: ArtKind) -> Option<Arc<ThumbList>> {
        if let Some(l) = self.lists.get(&(dir, kind)) {
            return Some(l.clone());
        }
        let path = self.listing_path(dir, kind);
        let list = tokio::task::spawn_blocking(move || -> Option<ThumbList> {
            let age = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())?;
            let text = fs::read_to_string(&path).ok()?;
            let max_age = if text.is_empty() {
                EMPTY_LISTING_MAX_AGE
            } else {
                LISTING_MAX_AGE
            };
            if age > max_age {
                return None;
            }
            Some(ThumbList::new(text.lines().map(str::to_owned).collect()))
        })
        .await
        .ok()
        .flatten()?;
        let list = Arc::new(list);
        self.lists.insert((dir, kind), list.clone());
        Some(list)
    }

    /// Downloads the folder listing (an Apache index page) and caches it.
    async fn list(&mut self, dir: &'static str, kind: ArtKind) -> anyhow::Result<Arc<ThumbList>> {
        let url = format!("{BASE}/{}/{}/", encode(dir), kind.dir());
        info!("fetching {url}");
        let mut resp = self
            .http
            .get(&url)
            .timeout(LISTING_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("listing {dir}/{}", kind.dir()))?;
        let mut names = Vec::new();
        if resp.status() != reqwest::StatusCode::NOT_FOUND {
            resp = resp
                .error_for_status()
                .with_context(|| format!("listing {dir}/{}", kind.dir()))?;
            let mut buf: Vec<u8> = Vec::new();
            while let Some(chunk) = resp.chunk().await.context("reading listing")? {
                buf.extend_from_slice(&chunk);
                while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=nl).collect();
                    names.extend(listing_entry(&String::from_utf8_lossy(&line)));
                }
            }
            names.extend(listing_entry(&String::from_utf8_lossy(&buf)));
        } else if let Some(mirrored) = self.mirror_list(dir, kind).await? {
            info!("{dir}/{}: from GitHub", kind.dir());
            self.mirror = true;
            names = mirrored;
        }
        let path = self.listing_path(dir, kind);
        let body = names.join("\n");
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            crate::fsutil::write_atomic(&path, body.as_bytes())
        })
        .await??;
        let list = Arc::new(ThumbList::new(names));
        self.lists.insert((dir, kind), list.clone());
        Ok(list)
    }

    /// The names in the GitHub repository of `dir`, or `None` when it has
    /// no such folder.
    async fn mirror_list(&self, dir: &str, kind: ArtKind) -> anyhow::Result<Option<Vec<String>>> {
        let url = mirror_tree_url(dir, kind);
        info!("fetching {url}");
        let mut resp = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .timeout(LISTING_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("listing {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        resp = resp
            .error_for_status()
            .with_context(|| format!("listing {url}"))?;
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.context("reading listing")? {
            buf.extend_from_slice(&chunk);
            if buf.len() > MAX_TREE {
                bail!("listing too large: {url}");
            }
        }
        mirror_entries(&buf).map(Some)
    }

    /// The PNG `name`, or `None` when no source has it. A `listed` name that
    /// thumbnails.libretro.com does not have is asked of GitHub, and then
    /// GitHub serves the rest of the images.
    async fn download(
        &mut self,
        dir: &str,
        kind: ArtKind,
        name: &str,
        listed: bool,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        if self.mirror {
            return self.download_url(&mirror_image_url(dir, kind, name)).await;
        }
        let found = self.download_url(&image_url(dir, kind, name)).await?;
        if found.is_some() || !listed {
            return Ok(found);
        }
        let found = self
            .download_url(&mirror_image_url(dir, kind, name))
            .await?;
        if found.is_some() {
            info!("images from GitHub");
            self.mirror = true;
        }
        Ok(found)
    }

    /// The PNG at `url`, or `None` when there is none.
    async fn download_url(&self, url: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let mut resp = self
            .http
            .get(url)
            .timeout(IMAGE_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("downloading {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        resp = resp
            .error_for_status()
            .with_context(|| format!("downloading {url}"))?;
        let mut data = Vec::new();
        while let Some(chunk) = resp.chunk().await.context("reading image")? {
            data.extend_from_slice(&chunk);
            if data.len() > MAX_PNG {
                bail!("image too large: {url}");
            }
        }
        if !data.starts_with(PNG_SIGNATURE) {
            warn!("not a PNG: {url}");
            return Ok(None);
        }
        Ok(Some(data))
    }

    async fn install(&self, data: Vec<u8>, dest: &Path) -> anyhow::Result<()> {
        let dest = dest.to_owned();
        tokio::task::spawn_blocking(move || save_png(&data, &dest)).await?
    }
}

/// Writes the image to `dest` resized to fit 250×360 (`scale::fit`), through
/// a `.part` file and a rename.
fn save_png(data: &[u8], dest: &Path) -> anyhow::Result<()> {
    let dir = dest.parent().context("image path has a folder")?;
    let file_name = dest.file_name().context("image path has a name")?;
    let resized =
        scale::fit(data, MAX_W, MAX_H).with_context(|| format!("resizing {}", dest.display()))?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let part = dir.join(format!(".{}.part", file_name.to_string_lossy()));
    fs::write(&part, resized.as_deref().unwrap_or(data))
        .with_context(|| format!("writing {}", part.display()))?;
    fs::rename(&part, dest).with_context(|| format!("moving to {}", dest.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_the_oldest_remote_images() {
        let dir = std::env::temp_dir().join(format!("kiln-remote-art-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let start = SystemTime::now() - std::time::Duration::from_secs(10_000);
        for i in 0..REMOTE_IMAGES_KEPT + 2 {
            let path = dir.join(format!("{i:04}.png"));
            fs::write(&path, b"png").unwrap();
            let t = start + std::time::Duration::from_secs(i as u64);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        prune_remote_images(&dir);
        assert!(!dir.join("0000.png").exists());
        assert!(!dir.join("0001.png").exists());
        assert!(dir.join("0002.png").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), REMOTE_IMAGES_KEPT);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn list(names: &[&str]) -> ThumbList {
        ThumbList::new(names.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn names_follow_libretro_rules_and_urls_are_encoded() {
        assert_eq!(
            libretro_name("Mortal Kombat I & II (USA, Europe)"),
            "Mortal Kombat I _ II (USA, Europe)"
        );
        assert_eq!(libretro_name("Q*bert: Qubes"), "Q_bert_ Qubes");
        assert_eq!(
            image_url("Nintendo - Game Boy", ArtKind::Boxart, "Tetris (World) [b]"),
            "https://thumbnails.libretro.com/Nintendo%20-%20Game%20Boy/Named_Boxarts/Tetris%20(World)%20%5Bb%5D.png"
        );
        assert_eq!(decode("Manic%20Miner%20%232%5ba%5d"), "Manic Miner #2[a]");
        assert_eq!(
            mirror_image_url("Nintendo - Game Boy", ArtKind::Snap, "Tetris (World)"),
            "https://raw.githubusercontent.com/libretro-thumbnails/Nintendo_-_Game_Boy/master/Named_Snaps/Tetris%20(World).png"
        );
        assert_eq!(
            mirror_tree_url("Nintendo - Game Boy", ArtKind::Title),
            "https://api.github.com/repos/libretro-thumbnails/Nintendo_-_Game_Boy/git/trees/master:Named_Titles"
        );
    }

    #[test]
    fn github_listing_yields_png_names_without_links() {
        let json = br#"{"sha":"x","tree":[
            {"path":"Tetris (World).png","mode":"100644","type":"blob"},
            {"path":"Tetris \"DX\" (World).png","mode":"100644","type":"blob"},
            {"path":"Alias (USA).png","mode":"120000","type":"blob"},
            {"path":"readme.txt","mode":"100644","type":"blob"}
        ],"truncated":false}"#;
        assert_eq!(
            mirror_entries(json).expect("listing"),
            ["Tetris (World)", "Tetris \"DX\" (World)"]
        );
    }

    #[test]
    fn images_follow_the_emulator_imgpath() {
        let dir = std::env::temp_dir().join(format!("kiln-imgdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let roms = dir.join("Roms/FC");
        assert_eq!(image_dir(&roms), roms.join("Imgs"), "no config");
        let emu = |id: &str, rom: &str, img: &str| {
            fs::create_dir_all(dir.join("Emu").join(id)).expect("emu");
            fs::write(
                dir.join("Emu").join(id).join("config.json"),
                format!(r#"{{"rompath":"../../Roms/{rom}","imgpath":"{img}"}}"#),
            )
            .expect("config");
            crate::finder::model::paths::forget_emulators();
        };
        emu("FC", "FC", "../../Imgs/FC");
        assert_eq!(image_dir(&roms), dir.join("Imgs/FC"));
        assert_eq!(image_path(&roms, "Zelda"), dir.join("Imgs/FC/Zelda.png"));
        emu("PS", "PS", "../../Imgs/PS/");
        assert_eq!(image_dir(&dir.join("Roms/PS")), dir.join("Imgs/PS"));
        emu("WSC", "WS", "../../Imgs/WS");
        assert_eq!(
            image_dir(&dir.join("Roms/WS")),
            dir.join("Imgs/WS"),
            "another name"
        );
        assert_eq!(
            image_dir(&dir.join("Roms/ws")),
            dir.join("Imgs/WS"),
            "vfat ignores case"
        );
        fs::create_dir_all(dir.join("RApp/fbahack")).expect("rapp");
        fs::write(
            dir.join("RApp/fbahack/config.json"),
            r#"{"rompath":"../../Roms/FBAHACK","imgpath":"../../Imgs/fbahack"}"#,
        )
        .expect("config");
        crate::finder::model::paths::forget_emulators();
        assert_eq!(
            image_dir(&dir.join("Roms/FBAHACK")),
            dir.join("Imgs/fbahack"),
            "RetroArch"
        );
        emu("FC", "NES", "../../Imgs/FC");
        assert_eq!(image_dir(&roms), roms.join("Imgs"), "another rompath");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidates_map_fbneo_shortnames_to_titles() {
        let arcade = Some(SetList::Arcade);
        assert_eq!(
            candidates_in(arcade, None, "mslug"),
            ["Metal Slug - Super Vehicle-001", "mslug"]
        );
        assert!(
            candidates_in(arcade, None, "neogeo").is_empty(),
            "BIOS gets no image"
        );
        assert_eq!(
            candidates_in(None, None, "Tetris (World)"),
            ["Tetris (World)"]
        );
        assert_eq!(
            candidates_in(None, Some("Captain Commando (World 911202)"), "captcomm"),
            ["Captain Commando (World 911202)", "captcomm"]
        );
        assert!(
            candidates_in(None, Some("[BIOS] Neo Geo"), "neogeo").is_empty(),
            "a BIOS of the game list gets no image"
        );
    }

    #[test]
    fn listing_lines_yield_png_names() {
        let line = r#"<tr><td valign="top"><img src="/icons/image2.gif" alt="[IMG]"></td><td><a href="Legend%20of%20Zelda,%20The%20(France).png">Legend…</a></td></tr>"#;
        assert_eq!(
            listing_entry(line).as_deref(),
            Some("Legend of Zelda, The (France)")
        );
        assert_eq!(listing_entry(r#"<a href="?C=N;O=D">Name</a>"#), None);
        assert_eq!(listing_entry(r#"<a href="Named_Snaps/">x</a>"#), None);
    }

    #[test]
    fn best_match_prefers_exact_then_region_then_fewer_tags() {
        let l = list(&[
            "Tetris (Japan)",
            "Tetris (World) (Rev 1)",
            "Tetris (World)",
            "Tetris 2 (USA)",
            "Mortal Kombat I _ II (USA, Europe)",
        ]);
        assert_eq!(l.best_match("Tetris (World)"), Some("Tetris (World)"));
        assert_eq!(
            l.best_match("Tetris (World) (Rev 2)"),
            Some("Tetris (World)")
        );
        assert_eq!(
            l.best_match("Tetris (Japan) (Rev 1)"),
            Some("Tetris (Japan)")
        );
        assert_eq!(l.best_match("Tetris (Europe)"), Some("Tetris (World)"));
        assert_eq!(
            l.best_match("Mortal Kombat I & II (USA, Europe)"),
            Some("Mortal Kombat I _ II (USA, Europe)")
        );
        assert_eq!(l.best_match("Tetris Plus (USA)"), None);
    }

    #[test]
    fn best_match_uses_the_first_disc_for_multi_disc_games() {
        let l = list(&[
            "Final Fantasy VII (USA) (Disc 2)",
            "Final Fantasy VII (USA) (Disc 1)",
            "Final Fantasy VII (Europe)",
        ]);
        assert_eq!(
            l.best_match("Final Fantasy VII (USA)"),
            Some("Final Fantasy VII (USA) (Disc 1)")
        );
        let l = list(&["Final Fantasy VII (USA) (Disc 2)"]);
        assert_eq!(l.best_match("Final Fantasy VII (USA)"), None);
    }

    #[test]
    fn tosec_names_match_by_title() {
        let l = list(&[
            "Manic Miner (1983)(Software Projects)[re-release]",
            "Manic Miner (1983)(Bug-Byte)",
        ]);
        assert_eq!(
            l.best_match("Manic Miner (1983)(Bug-Byte)[a]"),
            Some("Manic Miner (1983)(Bug-Byte)")
        );
    }

    #[test]
    fn image_types_have_their_own_folders() {
        let roms = Path::new("/nonexistent/Roms/GB");
        assert_eq!(
            all_images(roms, "Tetris"),
            [
                roms.join("Imgs/Tetris.png"),
                roms.join("Imgs/Snaps/Tetris.png"),
                roms.join("Imgs/Titles/Tetris.png"),
            ]
        );
    }

    /// Talks to thumbnails.libretro.com: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn fetches_real_listing_and_image() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let dir = std::env::temp_dir().join(format!("kiln-finder-art-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let paths = Paths {
            cache: dir.join("cache"),
            tmp: dir.join("tmp"),
            queue: dir.join("queue.json"),
            card_slots: vec![dir.clone()],
            emu: dir.join("Emu"),
            settings: dir.join("settings.json"),
            onion_scraper: dir.join("scraper.json"),
            seven_zip: dir.join("7z"),
            states: dir.join("states"),
            app_dir: dir.clone(),
            credentials: dir.join("credentials.toml"),
            known_hosts: dir.join("known_hosts"),
            arcade_names: dir.join("arcade-rom-names.txt"),
        };
        let gb = RomFolder::by_id("GB").expect("GB");
        let http = reqwest::Client::builder()
            .user_agent("kiln-test")
            .build()
            .expect("client");
        let mut f = Fetcher::new(http, paths.clone());
        rt.block_on(async {
            let l = f
                .list("Nintendo - Game Boy", ArtKind::Boxart)
                .await
                .expect("list");
            assert!(!l.is_empty());
            let got = f
                .fetch(gb, "Tetris (World) (Rev 9)", &[ArtKind::Boxart], false)
                .await
                .expect("fetch");
            assert_eq!(got, [ArtKind::Boxart]);
        });
        let img = image_path(&paths.install_dir(gb, None), "Tetris (World) (Rev 9)");
        assert!(fs::read(&img).expect("image").starts_with(PNG_SIGNATURE));
        let _ = fs::remove_dir_all(&dir);
    }
}
