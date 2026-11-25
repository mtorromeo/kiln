//! The provider `lexaloffle-bbs:featured`: the featured PICO-8 carts of the
//! Lexaloffle BBS ([`bbs`]), opened like a transport.
//!
//! It lists its carts and downloads them. Its files are the cart file
//! names (`Mole Mole.png`), each with the cart's URL and, as its version,
//! the cart id. It reads no ranges and resumes nothing: a cart is one
//! small request.
//!
//! [`bbs_lister`]: crate::finder::transport::bbs_lister

use std::path::Path;

use anyhow::{Context as _, Result, bail};

use super::{BoxFuture, Context, Control, Downloaded, RemoteFile, Resume, Support, Transport};
use crate::finder::transport::Progress;
use crate::finder::transport::bbs_lister;

/// The featured list.
pub struct BbsProvider {
    http: reqwest::Client,
}

/// Opens `lexaloffle-bbs:featured`, the only list the provider has.
pub fn open(url: &str, ctx: &Context) -> Result<Box<dyn Transport>> {
    if url != "lexaloffle-bbs:featured" {
        bail!("the Lexaloffle BBS has only the list lexaloffle-bbs:featured");
    }
    Ok(Box::new(BbsProvider {
        http: ctx.http.clone(),
    }))
}

impl Transport for BbsProvider {
    fn support<'a>(&'a self, _file: &'a RemoteFile) -> BoxFuture<'a, Result<Support>> {
        Box::pin(async { Ok(Support::default()) })
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteFile>>> {
        Box::pin(async move {
            if !dir.is_empty() {
                return Ok(Vec::new());
            }
            let carts = bbs_lister::fetch_list(&self.http).await?;
            Ok(carts.into_iter().map(cart_file).collect())
        })
    }

    fn read_range<'a>(
        &'a self,
        _file: &'a RemoteFile,
        _offset: u64,
        _len: u64,
        _progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async { bail!("the Lexaloffle BBS reads no byte ranges") })
    }

    fn download<'a>(
        &'a self,
        file: &'a RemoteFile,
        dest: &'a Path,
        _resume: Resume,
        ctl: Control<'a>,
    ) -> BoxFuture<'a, Result<Downloaded>> {
        Box::pin(async move {
            ctl.check()?;
            let lid = file
                .version
                .as_deref()
                .context("a cart file needs its cart id")?;
            let data = bbs_lister::fetch_cart(&self.http, lid).await?;
            tokio::fs::write(dest, &data)
                .await
                .with_context(|| format!("writing {}", dest.display()))?;
            Ok(Downloaded {
                bytes: data.len() as u64,
                restarted: true,
                version: Some(lid.to_owned()),
            })
        })
    }
}

/// The file of a cart in the list.
fn cart_file(cart: bbs_lister::Cart) -> RemoteFile {
    RemoteFile {
        url: Some(bbs_lister::cart_url(&cart.lid)),
        version: Some(cart.lid),
        path: cart.name,
        ..RemoteFile::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cart_is_a_file_with_its_url_and_id() {
        let f = cart_file(bbs_lister::Cart {
            lid: "molemole-1".into(),
            name: "Mole Mole.png".into(),
            author: "Adam Atomic".into(),
        });
        assert_eq!(f.path, "Mole Mole.png");
        assert_eq!(f.version.as_deref(), Some("molemole-1"));
        assert_eq!(
            f.url.as_deref(),
            Some(bbs_lister::cart_url("molemole-1").as_str())
        );
    }
}
