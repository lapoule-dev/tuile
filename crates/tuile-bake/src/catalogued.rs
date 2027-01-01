// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A catalogue's entries as sources of the bake, over whatever answers for
//! every other number.
//!
//! A scene can name a relief surveyed from the air and an imagery of one
//! country ([`tuile_catalogue_sources`]). Neither is an asset of a service
//! and neither is a `layer.json`: both are read from the service the
//! catalogue names, by the asset number the entry's id gives. This is what
//! answers those numbers in a bake, and hands every other to the sources
//! under it — the host's, the open ones, the addressed ones, or ion's.
//!
//! **A layer over part of the world is drawn over the imagery under it**,
//! which the catalogue's own sources arrange: where the covering layer
//! stops, the world's picture shows. Never a hole, never black.
//!
//! A film reads its sources with no credential, which the scene reader
//! refuses an entry for by name before a bake is ever built; so the
//! fetchers here carry none, and an entry that asks for one is refused
//! here too, by the name of the credential it asks for.

use std::path::PathBuf;
use std::sync::Arc;

use tuile_catalogue::Catalogue;
use tuile_catalogue_sources::{CatalogueSources, Fetchers};
use tuile_core::fetch::{Credential, TileFetcher};
use tuile_core::raster::ImageryProvider;
use tuile_native_fetchers::NativeHttp;
use tuile_planetary::{Sources, TilesetSource};
use tuile_terrain::{LayerJson, TerrainSource};

use crate::addressed::Under;

/// The catalogue's sources, over `under`.
pub(crate) struct Catalogued {
    catalogue: Catalogue,
    under: Under,
    cache_dir: Option<PathBuf>,
    /// The surveys laid over the terrain, in order: see
    /// [`Sources::terrain`] below.
    surveys: Vec<i64>,
    http: tokio::sync::OnceCell<Arc<NativeHttp>>,
    sources: tokio::sync::OnceCell<CatalogueSources>,
}

impl Catalogued {
    pub(crate) fn new(
        catalogue: Catalogue,
        under: Under,
        cache_dir: Option<PathBuf>,
        surveys: Vec<i64>,
    ) -> Self {
        Self {
            catalogue,
            under,
            cache_dir,
            surveys,
            http: tokio::sync::OnceCell::new(),
            sources: tokio::sync::OnceCell::new(),
        }
    }

    /// The bake's transport: pooled, cached, patient — a bake is all or
    /// nothing, as the addressed sources' is.
    async fn http(&self) -> Result<Arc<NativeHttp>, String> {
        self.http
            .get_or_try_init(|| async { crate::addressed::bake_http(&self.cache_dir).await })
            .await
            .cloned()
    }

    /// The catalogue's sources, made on the first ask: `under` resolved,
    /// and the transport its entries are fetched through.
    async fn sources(&self) -> Result<&CatalogueSources, String> {
        self.sources
            .get_or_try_init(|| async {
                let http = self.http().await?;
                Ok(CatalogueSources {
                    inner: Ok(self.under.resolved(&http).await?),
                    catalogue: self.catalogue.clone(),
                    // What a bake lays is what a session lays: a tile's
                    // mesh departs from its source's grid by the tile's
                    // own geometric error and no more.
                    simplify: tuile_terrain::Simplification::default(),
                    // No layer of a host's own is under a bake's: what a
                    // covering layer climbs down to is its entry's
                    // fallback, else the catalogue's first imagery over
                    // the whole world.
                    base: None,
                    fetchers: Arc::new(Plain(http)),
                })
            })
            .await
    }
}

/// The bake's fetchers: one transport, no credential. An entry that asks
/// for one is refused by the name it asks for, never fetched without it.
struct Plain(Arc<NativeHttp>);

impl Fetchers for Plain {
    fn plain(&self) -> Arc<dyn TileFetcher> {
        Arc::clone(&self.0) as Arc<dyn TileFetcher>
    }

    /// Never reached: nothing here resolves a credential, so nothing asks
    /// for a fetcher carrying one.
    fn with(&self, _credential: Credential) -> Arc<dyn TileFetcher> {
        self.plain()
    }

    fn credential(&self, _name: &str) -> Option<String> {
        None
    }

    fn connector(&self, _name: &str, _token: String) -> Option<Arc<dyn Sources>> {
        None
    }
}

#[async_trait::async_trait]
impl Sources for Catalogued {
    /// The terrain of `asset`, with every survey the bake was given laid
    /// over it in order: the finer ground where each reaches, `asset`'s
    /// where it stops.
    ///
    /// A survey is never asked for as the ground. It has no tile below
    /// the level it begins at, so a globe whose relief were one would
    /// have nothing coarse to draw: black, everywhere. Over the terrain
    /// it is the ground it was surveyed to be.
    ///
    /// A survey that cannot be read is **left out with a warning**, and
    /// the terrain under it is drawn: a service that is down costs detail,
    /// never the ground.
    async fn terrain(&self, asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let sources = self.sources().await?;
        let (layer, ground) = sources.terrain(asset).await?;
        let mut laid = Vec::new();
        for survey in &self.surveys {
            match sources.terrain(*survey).await {
                Ok((layer, source)) => laid.push(tuile_terrain::Survey { source, layer }),
                Err(why) => tracing::warn!(
                    survey,
                    %why,
                    "survey left out: the terrain under it is drawn"
                ),
            }
        }
        if laid.is_empty() {
            return Ok((layer, ground));
        }
        let surveyed = tuile_terrain::Surveyed::new(ground, layer, laid);
        Ok((surveyed.layer().clone(), Arc::new(surveyed)))
    }

    async fn imagery(&self, asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        self.sources().await?.imagery(asset).await
    }

    async fn tileset(&self, asset: i64) -> Result<TilesetSource, String> {
        self.sources().await?.tileset(asset).await
    }
}
