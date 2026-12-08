//! Picks the transport of a source's URL by its scheme. The transports
//! themselves sit below the catalogue and the worker; this module is above
//! them all, because the BitTorrent transport needs the piece cache of
//! [`crate::finder::torrent::rangefetch`], which needs the transport trait.

use anyhow::Result;

use crate::finder::model::sources::Scheme;
use crate::finder::torrent::transport as torrent;
#[cfg(feature = "ftp")]
use crate::finder::transport::ftp;
#[cfg(feature = "http")]
use crate::finder::transport::http;
#[cfg(feature = "sftp")]
use crate::finder::transport::sftp;
#[cfg(any(feature = "webdav", feature = "smb", feature = "ftp", feature = "sftp"))]
use crate::finder::transport::share::Share;
#[cfg(feature = "smb")]
use crate::finder::transport::smb;
#[cfg(feature = "webdav")]
use crate::finder::transport::webdav;
use crate::finder::transport::{Context, Transport, Validated, bbs, root_file};

/// The error of a scheme whose transport this build leaves out.
#[cfg(not(all(
    feature = "http",
    feature = "webdav",
    feature = "ftp",
    feature = "sftp",
    feature = "smb"
)))]
fn not_built(scheme: Scheme) -> anyhow::Error {
    anyhow::anyhow!("this build of Kiln has no {}: transport", scheme.name())
}

/// Opens the transport of `url`'s scheme, with `url` as its root.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    let scheme = Scheme::of(url)?;
    match scheme {
        Scheme::Torrent | Scheme::Magnet => torrent::open(url, ctx),
        Scheme::LexaloffleBbs => bbs::open(url, ctx),
        Scheme::Http | Scheme::Https => {
            #[cfg(feature = "http")]
            return http::open(url, ctx);
            #[cfg(not(feature = "http"))]
            return Err(not_built(scheme));
        }
        Scheme::Webdav | Scheme::Webdavs => {
            #[cfg(feature = "webdav")]
            return webdav::open(url, ctx);
            #[cfg(not(feature = "webdav"))]
            return Err(not_built(scheme));
        }
        Scheme::Ftp | Scheme::Ftps => {
            #[cfg(feature = "ftp")]
            return ftp::open(url, ctx);
            #[cfg(not(feature = "ftp"))]
            return Err(not_built(scheme));
        }
        Scheme::Sftp => {
            #[cfg(feature = "sftp")]
            return sftp::open(url, ctx);
            #[cfg(not(feature = "sftp"))]
            return Err(not_built(scheme));
        }
        Scheme::Smb => {
            #[cfg(feature = "smb")]
            return smb::open(url, ctx);
            #[cfg(not(feature = "smb"))]
            return Err(not_built(scheme));
        }
    }
}

/// Opens a [`Share`] on the folder `url`, for writing, over WebDAV, SMB,
/// FTP or SFTP.
/// A URL without a final `/` names the folder all the same.
#[cfg(any(feature = "webdav", feature = "smb", feature = "ftp", feature = "sftp"))]
pub fn open_share(url: &str, ctx: &Context) -> Result<Box<dyn Share>> {
    let folder = if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    };
    let scheme = Scheme::of(&folder)?;
    match scheme {
        #[cfg(feature = "webdav")]
        Scheme::Webdav | Scheme::Webdavs => webdav::open_share(&folder, ctx),
        #[cfg(feature = "smb")]
        Scheme::Smb => smb::open_share(&folder, ctx),
        #[cfg(feature = "ftp")]
        Scheme::Ftp | Scheme::Ftps => ftp::open_share(&folder, ctx),
        #[cfg(feature = "sftp")]
        Scheme::Sftp => sftp::open_share(&folder, ctx),
        _ => anyhow::bail!("this build of Kiln does not write to {}", scheme.name()),
    }
}

/// Whether the resource at `url` changed since the version `known`: a
/// conditional request for HTTP and HTTPS ([`http::validate`]), else the
/// version of [`root_file`]. A transport that gives no version has
/// changed it every time.
pub async fn validate(url: &str, ctx: &Context, known: Option<&str>) -> Result<Validated> {
    #[cfg(feature = "http")]
    if matches!(Scheme::of(url)?, Scheme::Http | Scheme::Https) {
        return http::validate(url, ctx, known).await;
    }
    let t = open(url, ctx)?;
    let version = root_file(t.as_ref()).await?.version;
    Ok(match (version, known) {
        (Some(new), Some(old)) if new == old => Validated::Unchanged,
        (version, _) => Validated::Changed { version },
    })
}
