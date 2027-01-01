// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Tilesets a person named by their own URL (`--tileset-url`), on offer
//! beside the host's own.
//!
//! The host addresses its tilesets by a service's asset number, which is the
//! right thing for the tilesets a host publishes and no use at all for the
//! rest of the standard's world: a tileset served from a bucket, a
//! repository, a directory on this machine, or any of the public tilesets
//! that exist to be read by whoever wants them. This crate implements a
//! standard, and a reader of that standard that can only open one catalogue
//! is not one.
//!
//! So a URL named here is given a number of its own — negative, where no
//! service's asset can reach — and answered from this module with a plain
//! HTTP fetcher carrying no credential. A tileset that wants one is a
//! tileset for the host to serve.

use std::sync::Arc;

use tuile_planetary::{Sources, TilesetSource};

use crate::embed::{Identity, ImageryChoice, TerrainChoice, TilesetChoice, ViewerHost};

/// What a URL named on the command line becomes: a name to read on the
/// switch, and the root document it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedTileset {
    pub(crate) name: String,
    pub(crate) url: url::Url,
}

impl NamedTileset {
    /// From one word of a command line: an `http`, `https` or `file` URL, or
    /// a path on this machine.
    ///
    /// The name a person reads is the last part of the path that is not the
    /// document's own file name — `…/wilhelmina/tileset.json` reads as
    /// "wilhelmina" — because a menu of three entries all called
    /// "tileset.json" names nothing.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let url = match url::Url::parse(text) {
            Ok(url) => url,
            // Not a URL: a path, which is one once it is made absolute.
            Err(_) => {
                let path = std::path::Path::new(text);
                let absolute = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map_err(|e| format!("{text}: {e}"))?
                        .join(path)
                };
                url::Url::from_file_path(&absolute)
                    .map_err(|()| format!("{text} is neither a URL nor a path"))?
            }
        };
        if !matches!(url.scheme(), "http" | "https" | "file") {
            return Err(format!(
                "{}: a tileset is opened over http, https or file",
                url.scheme()
            ));
        }
        Ok(Self {
            name: name_of(&url),
            url,
        })
    }
}

/// The name a URL reads as on the switch.
fn name_of(url: &url::Url) -> String {
    let parts: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    // The last segment that is not the document itself; failing that, the
    // host; failing that, the whole path.
    let named = parts
        .iter()
        .rev()
        .find(|p| !p.ends_with(".json") && !p.ends_with(".tileset"))
        .copied()
        .or_else(|| url.host_str())
        .unwrap_or("tileset");
    named.to_owned()
}

/// `inner`, with `named` on offer beside its own tilesets.
pub(crate) struct Opened {
    inner: Arc<dyn ViewerHost>,
    named: Vec<NamedTileset>,
}

impl Opened {
    /// `inner` itself when nothing was named.
    pub(crate) fn wrap(
        inner: Arc<dyn ViewerHost>,
        named: Vec<NamedTileset>,
    ) -> Arc<dyn ViewerHost> {
        if named.is_empty() {
            inner
        } else {
            Arc::new(Self { inner, named })
        }
    }
}

/// The number the `n`th named tileset answers to: −1, −2, … No service
/// issues a negative asset, so one of these can never stand for one of
/// theirs, and a session that keeps its switched-on tilesets by number
/// cannot resurrect a URL that is no longer on the command line.
pub(crate) fn asset_of(n: usize) -> i64 {
    -(n as i64) - 1
}

#[async_trait::async_trait]
impl ViewerHost for Opened {
    fn identity(&self) -> Identity {
        self.inner.identity()
    }

    fn terrain(&self) -> TerrainChoice {
        self.inner.terrain()
    }

    fn imagery(&self) -> Vec<ImageryChoice> {
        self.inner.imagery()
    }

    fn tilesets(&self) -> Vec<TilesetChoice> {
        let mut all = self.inner.tilesets();
        for (n, named) in self.named.iter().enumerate() {
            all.push(TilesetChoice::new(&named.name, asset_of(n)));
        }
        all
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Ok(Arc::new(Over {
            inner: self.inner.connect().await?,
            named: self.named.clone(),
        }))
    }
}

/// The host's sources, answering the named URLs itself.
struct Over {
    inner: Arc<dyn Sources>,
    named: Vec<NamedTileset>,
}

#[async_trait::async_trait]
impl Sources for Over {
    async fn terrain(
        &self,
        asset: i64,
    ) -> Result<
        (
            tuile_terrain::LayerJson,
            Arc<dyn tuile_terrain::TerrainSource>,
        ),
        String,
    > {
        self.inner.terrain(asset).await
    }

    async fn imagery(
        &self,
        asset: i64,
    ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
        self.inner.imagery(asset).await
    }

    async fn tileset(&self, asset: i64) -> Result<TilesetSource, String> {
        let named = self
            .named
            .iter()
            .enumerate()
            .find(|(n, _)| asset_of(*n) == asset);
        match named {
            Some((_, named)) => Ok(TilesetSource {
                url: named.url.clone(),
                // By the scheme, and with no credential either way: a
                // tileset named on the command line is one that is served to
                // whoever asks, or one that is already on this machine.
                fetcher: match named.url.scheme() {
                    "file" => Arc::new(tuile_core::fetch::FsFetcher),
                    _ => Arc::new(tuile_core::fetch::HttpFetcher::default()),
                },
                // Whatever this tileset asks for, its own contents say
                // (`DecodedTileContent::copyright`); the URL says nothing.
                credits: Vec::new(),
            }),
            None => self.inner.tileset(asset).await,
        }
    }
}

#[cfg(test)]
#[path = "opened_tests.rs"]
mod tests;
