//! BitTorrent: the `.torrent` bytes of a source (fetched, or resolved from a
//! magnet link), the librqbit session settings, and a bencode reader for the
//! file list and piece length of a `.torrent`. The torrent transport is
//! [`transport`], and [`storage`] is the single-file storage the session
//! writes through. The layers below the catalogue and the worker use these.

pub mod rangefetch;
pub mod storage;
pub mod transport;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerOptions, Session,
    SessionOptions,
};
use tracing::info;

use crate::finder::model::paths::Paths;
use crate::finder::model::sources::{self, Source};
use crate::fsutil::write_atomic;

/// A file listed in a torrent, or an entry of a zip.
#[derive(Debug, PartialEq, Eq)]
pub struct TorrentFile {
    /// The file's index in the torrent, or the entry's in the zip.
    pub idx: u32,
    pub path: String,
    pub len: u64,
}

// ---- Minimal bencode reader: just enough to list a torrent's files. ----

enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Vec<(&'a [u8], Value<'a>)>),
}

impl<'a> Value<'a> {
    fn get(&self, key: &str) -> Option<&Value<'a>> {
        match self {
            Value::Dict(items) => items
                .iter()
                .find(|(k, _)| *k == key.as_bytes())
                .map(|(_, v)| v),
            _ => None,
        }
    }
}

struct Parser<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn value(&mut self) -> anyhow::Result<Value<'a>> {
        match self.buf.get(self.pos).copied() {
            Some(b'i') => {
                self.pos += 1;
                let n = self.until(b'e')?;
                Ok(Value::Int(std::str::from_utf8(n)?.parse()?))
            }
            Some(b'l') => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    items.push(self.value()?);
                }
                self.pos += 1;
                Ok(Value::List(items))
            }
            Some(b'd') => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    let key = self.bytes()?;
                    items.push((key, self.value()?));
                }
                self.pos += 1;
                Ok(Value::Dict(items))
            }
            Some(b'0'..=b'9') => Ok(Value::Bytes(self.bytes()?)),
            Some(c) => bail!("unexpected byte {c:#x} at {}", self.pos),
            None => bail!("unexpected end of data"),
        }
    }

    /// Steps over one value without building it.
    fn skip(&mut self) -> anyhow::Result<()> {
        match self.peek()? {
            b'i' => {
                self.pos += 1;
                self.until(b'e')?;
            }
            b'l' | b'd' => {
                let dict = self.peek()? == b'd';
                self.pos += 1;
                while self.peek()? != b'e' {
                    if dict {
                        self.bytes()?;
                    }
                    self.skip()?;
                }
                self.pos += 1;
            }
            b'0'..=b'9' => {
                self.bytes()?;
            }
            c => bail!("unexpected byte {c:#x} at {}", self.pos),
        }
        Ok(())
    }

    fn peek(&self) -> anyhow::Result<u8> {
        self.buf
            .get(self.pos)
            .copied()
            .context("unexpected end of data")
    }

    fn until(&mut self, end: u8) -> anyhow::Result<&'a [u8]> {
        let rest = &self.buf[self.pos..];
        let n = rest
            .iter()
            .position(|&c| c == end)
            .context("unterminated value")?;
        self.pos += n + 1;
        Ok(&rest[..n])
    }

    fn bytes(&mut self) -> anyhow::Result<&'a [u8]> {
        let len: usize = std::str::from_utf8(self.until(b':')?)?.parse()?;
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.buf.len())
            .context("string past end")?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
}

/// Piece length of a torrent, from its `info` dictionary.
pub fn torrent_piece_length(torrent: &[u8]) -> anyhow::Result<u64> {
    let root = Parser {
        buf: torrent,
        pos: 0,
    }
    .value()?;
    match root.get("info").and_then(|i| i.get("piece length")) {
        Some(&Value::Int(n)) if n > 0 => Ok(u64::try_from(n)?),
        _ => bail!("torrent without a piece length"),
    }
}

/// Lists the files of a torrent, in torrent order (= file index). A
/// single-file torrent is one file, named by `info.name`.
pub fn torrent_files(torrent: &[u8]) -> anyhow::Result<Vec<TorrentFile>> {
    torrent_files_where(torrent, usize::MAX, |_| true)
}

/// The files of a torrent whose path `keep` accepts, in torrent order, at
/// most `limit` of them. The file list is read one entry at a time, so a
/// torrent of 42,000 files costs only the entries kept.
pub fn torrent_files_where(
    torrent: &[u8],
    limit: usize,
    mut keep: impl FnMut(&str) -> bool,
) -> anyhow::Result<Vec<TorrentFile>> {
    let mut out = Vec::new();
    let mut full = false;
    walk_files(torrent, |idx, path, len| {
        if keep(&path) {
            if out.len() == limit {
                full = true;
                return false;
            }
            out.push(TorrentFile { idx, path, len });
        }
        true
    })?;
    if full {
        tracing::warn!("the catalogue stops at {limit} files, the most this console reads");
    }
    Ok(out)
}

/// The index of the file at `path` in the torrent.
pub fn torrent_file_index(torrent: &[u8], path: &str) -> anyhow::Result<Option<u32>> {
    let mut found = None;
    walk_files(torrent, |idx, p, _| {
        if p == path {
            found = Some(idx);
        }
        found.is_none()
    })?;
    Ok(found)
}

/// Calls `f` with the index, path and length of each file of the torrent,
/// until it returns false.
pub(crate) fn walk_files(
    torrent: &[u8],
    mut f: impl FnMut(u32, String, u64) -> bool,
) -> anyhow::Result<()> {
    let mut p = Parser {
        buf: torrent,
        pos: 0,
    };
    ensure_byte(&mut p, b'd')?;
    while p.peek()? != b'e' {
        let key = p.bytes()?;
        if key != b"info" {
            p.skip()?;
            continue;
        }
        ensure_byte(&mut p, b'd')?;
        let (mut name, mut length, mut multi) = (None, None, false);
        while p.peek()? != b'e' {
            let key = p.bytes()?;
            match key {
                b"files" => {
                    multi = true;
                    ensure_byte(&mut p, b'l')?;
                    let mut idx: u32 = 0;
                    while p.peek()? != b'e' {
                        let file = p.value()?;
                        let Some(&Value::Int(len)) = file.get("length") else {
                            bail!("file without length")
                        };
                        let Some(Value::List(parts)) = file.get("path") else {
                            bail!("file without path")
                        };
                        let parts = parts
                            .iter()
                            .map(|p| match p {
                                Value::Bytes(b) => Ok(String::from_utf8_lossy(b)),
                                _ => bail!("bad path component"),
                            })
                            .collect::<anyhow::Result<Vec<_>>>()?;
                        if !f(idx, parts.join("/"), u64::try_from(len)?) {
                            return Ok(());
                        }
                        idx += 1;
                    }
                    p.pos += 1;
                }
                b"name" => name = Some(p.bytes()?),
                b"length" => match p.value()? {
                    Value::Int(n) => length = Some(n),
                    _ => bail!("bad length"),
                },
                _ => p.skip()?,
            }
        }
        if !multi {
            let (Some(name), Some(len)) = (name, length) else {
                bail!("torrent without files");
            };
            f(
                0,
                String::from_utf8_lossy(name).into_owned(),
                u64::try_from(len)?,
            );
        }
        return Ok(());
    }
    bail!("torrent without info")
}

fn ensure_byte(p: &mut Parser, want: u8) -> anyhow::Result<()> {
    if p.peek()? != want {
        bail!("unexpected byte at {}", p.pos);
    }
    p.pos += 1;
    Ok(())
}

/// librqbit session settings for the console: IPv4 only, no upload.
pub fn session_options() -> SessionOptions {
    SessionOptions {
        disable_upload: true,
        // The kernel has no IPv6; LSD only binds [::].
        ipv4_only: true,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            listen_addr: (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
            ipv4_only: true,
            ..Default::default()
        }),
        // No DHT state file in an unknown place; bootstrapping again is cheap.
        dht: Some(DhtSessionConfig {
            persistence: None,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// How long a magnet link may take to yield its metadata: BitTorrent has no
/// deadline of its own, and DHT bootstrapping starts from nothing each run.
const MAGNET_TIMEOUT: Duration = Duration::from_secs(120);

/// The source's `.torrent` bytes, from the cache unless `refresh` or missing.
/// A magnet link is resolved through `session` (its metadata, as a
/// `.torrent`), which is then used like any downloaded torrent.
pub async fn fetch_torrent(
    paths: &Paths,
    http: &reqwest::Client,
    session: Option<&Arc<Session>>,
    source: &Source,
    refresh: bool,
) -> anyhow::Result<Vec<u8>> {
    fetch_torrent_at(paths, http, session, &source.locator(), refresh).await
}

/// [`fetch_torrent`] by the torrent's locator ([`Source::locator`]): the
/// `https://` URL of the `.torrent`, or a magnet link.
pub async fn fetch_torrent_at(
    paths: &Paths,
    http: &reqwest::Client,
    session: Option<&Arc<Session>>,
    locator: &str,
    refresh: bool,
) -> anyhow::Result<Vec<u8>> {
    let path = paths.cache.join(sources::torrent_cache_name(locator));
    if !refresh && let Ok(data) = tokio::fs::read(&path).await {
        return Ok(data);
    }
    let data = if locator.starts_with("magnet:") {
        let session = session.context("no BitTorrent session to resolve a magnet link")?;
        info!("resolving a magnet link");
        resolve_magnet(session, locator).await?
    } else {
        info!("fetching {locator}");
        http.get(locator)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("downloading {locator}"))?
            .bytes()
            .await
            .context("reading torrent")?
            .to_vec()
    };
    let (p, d) = (path.clone(), data.clone());
    tokio::task::spawn_blocking(move || write_atomic(&p, &d)).await??;
    Ok(data)
}

/// The `.torrent` of a magnet link, built from the metadata the swarm sends
/// (`list_only` adds nothing to the session). Its info dictionary, and so
/// the info-hash and the file list, is the same as the published torrent's.
pub(crate) async fn resolve_magnet(
    session: &Arc<Session>,
    magnet: &str,
) -> anyhow::Result<Vec<u8>> {
    let opts = AddTorrentOptions {
        list_only: true,
        ..Default::default()
    };
    let added = tokio::time::timeout(
        MAGNET_TIMEOUT,
        session.add_torrent(AddTorrent::from_url(magnet), Some(opts)),
    )
    .await
    .context("no metadata for the magnet link (timed out)")??;
    match added {
        AddTorrentResponse::ListOnly(listed) => Ok(listed.torrent_bytes.to_vec()),
        _ => bail!("the magnet link was added instead of listed"),
    }
}
