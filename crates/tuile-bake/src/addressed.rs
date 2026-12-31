// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A relief and an imagery named by their addresses rather than by asset
//! numbers: a quantized-mesh terrain by its `layer.json`, an imagery by its
//! URL template ([`TemplateLayer`]). What a scene's `url` and `tiles` name,
//! and what its catalogue entries resolve to.
//!
//! A bake asks its sources by number, and a pack, the tile cache and the
//! tile store keep a source's tiles under its number's namespace
//! ([`crate::source_namespace`]). An address is therefore given a number of
//! its own, worked out from the address itself ([`Addressed::terrain_asset`],
//! [`Addressed::imagery_asset`]): two addresses never share a namespace, and
//! the same address finds the tiles an earlier bake kept.
//!
//! What the addresses do not name is asked of the sources under them: the
//! host's, or ion's with the bake's token.

use std::path::PathBuf;
use std::sync::Arc;

use tuile_core::raster::ImageryProvider;
/// An imagery by its URL template: what [`Addressed::imagery`] names.
pub use tuile_native_fetchers::template::TemplateLayer;
use tuile_native_fetchers::{NativeHttp, RetryConfig, TransportConfig};
use tuile_planetary::Sources;
use tuile_terrain::{HttpTerrainSource, LayerJson, TerrainSource};

/// The first of the numbers an address is given: negative, far below a
/// catalogue's numbers and every number a host or a command line gives,
/// and within the integers an `f64` holds exactly.
const ADDRESSED_ASSETS: i64 = -2_000_000_000_000;

/// A relief and an imagery named by their addresses. Either may be absent:
/// that one is the bake's as it would have been.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addressed {
    /// A quantized-mesh terrain, by the address of its `layer.json`.
    pub terrain: Option<url::Url>,
    /// An imagery, by its URL template. Fetched with no credential unless
    /// its issuer hands one out.
    pub imagery: Option<TemplateLayer>,
}

impl Addressed {
    /// Whether it names nothing.
    pub fn is_nothing(&self) -> bool {
        self.terrain.is_none() && self.imagery.is_none()
    }

    /// The number the terrain is asked for by, when there is one.
    pub fn terrain_asset(&self) -> Option<i64> {
        self.terrain
            .as_ref()
            .map(|url| number_of(&format!("terrain {url}")))
    }

    /// The number the imagery is asked for by, when there is one: worked out
    /// from everything that makes its tiles what they are.
    pub fn imagery_asset(&self) -> Option<i64> {
        self.imagery.as_ref().map(|layer| {
            number_of(&format!(
                "imagery {} geographic={} max_level={:?}",
                layer.template, layer.geographic, layer.max_level
            ))
        })
    }
}

/// The number of an address: FNV-1a over its text, in the addressed range.
fn number_of(text: &str) -> i64 {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    ADDRESSED_ASSETS - (hash >> 24) as i64
}

/// The tile store's layer of an addressed terrain, kept under `asset`'s
/// namespace.
pub(crate) fn terrain_layer(asset: i64) -> tuile_tile_server::LayerDef {
    tuile_tile_server::LayerDef {
        name: crate::source_namespace(asset),
        grid: tuile_tile_server::Grid::Geographic,
        tile_type: "other".into(),
        tile_compression: "none".into(),
        zone_level: 9,
        expiry_days: None,
        content_type: "application/vnd.quantized-mesh".into(),
        index: false,
        // The source's own terms.
        licence: None,
        attribution: None,
        derived_from: None,
    }
}

/// What answers for the numbers a wrapper's own sources do not name: the
/// addressed ones' ([`AddressedSources`]) and the catalogue's
/// ([`crate::catalogued::Catalogued`]).
#[derive(Clone)]
pub(crate) enum Under {
    /// The host's own sources.
    Host(Arc<dyn Sources>),
    /// ion's, with this token. Never logged.
    Ion(String),
}

impl Under {
    /// What it names, ready to ask: the host's sources as they are, or
    /// ion's made with `http` and the token — which is never logged.
    pub(crate) async fn resolved(
        &self,
        http: &Arc<NativeHttp>,
    ) -> Result<Arc<dyn Sources>, String> {
        Ok(match self {
            Under::Host(sources) => Arc::clone(sources),
            Under::Ion(token) => {
                if token.trim().is_empty() {
                    return Err("a source of the service needs a token, and none is given".into());
                }
                Arc::new(tuile_cesium_ion::IonSources::new(
                    Arc::clone(http),
                    Arc::clone(http),
                    token.clone(),
                ))
            }
        })
    }
}

/// The bake's transport: pooled, cached, patient — a bake is all or
/// nothing (see `RetryConfig::patient`).
pub(crate) async fn bake_http(cache_dir: &Option<PathBuf>) -> Result<Arc<NativeHttp>, String> {
    let transport = TransportConfig {
        retry: RetryConfig::patient(),
        ..match cache_dir {
            Some(dir) => TransportConfig::at(dir),
            None => TransportConfig::at(tuile_native_fetchers::default_cache_dir()),
        }
    };
    NativeHttp::with_transport(transport)
        .await
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

/// The addressed sources, over `under`.
pub(crate) struct AddressedSources {
    addressed: Addressed,
    under: Under,
    /// What answers for an imagery the addresses do not name, when it is
    /// not `under`: an open imagery over ion's relief.
    imagery_under: Option<Arc<dyn Sources>>,
    cache_dir: Option<PathBuf>,
    http: tokio::sync::OnceCell<Arc<NativeHttp>>,
}

impl AddressedSources {
    pub(crate) fn new(
        addressed: Addressed,
        under: Under,
        cache_dir: Option<PathBuf>,
        imagery_under: Option<Arc<dyn Sources>>,
    ) -> Self {
        Self {
            addressed,
            under,
            imagery_under,
            cache_dir,
            http: tokio::sync::OnceCell::new(),
        }
    }

    async fn http(&self) -> Result<Arc<NativeHttp>, String> {
        self.http
            .get_or_try_init(|| async { bake_http(&self.cache_dir).await })
            .await
            .cloned()
    }

    async fn under(&self) -> Result<Arc<dyn Sources>, String> {
        let http = self.http().await?;
        self.under.resolved(&http).await
    }
}

#[async_trait::async_trait]
impl Sources for AddressedSources {
    async fn terrain(&self, asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        match &self.addressed.terrain {
            Some(url) if self.addressed.terrain_asset() == Some(asset) => {
                let source = HttpTerrainSource::open(self.http().await?, url.clone())
                    .await
                    .map_err(|e| format!("the terrain at {url}: {e}"))?;
                Ok((source.layer().clone(), Arc::new(source)))
            }
            _ => self.under().await?.terrain(asset).await,
        }
    }

    async fn imagery(&self, asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        match &self.addressed.imagery {
            Some(layer) if self.addressed.imagery_asset() == Some(asset) => {
                layer.provider(&*self.http().await?, None)
            }
            _ => match &self.imagery_under {
                Some(open) => open.imagery(asset).await,
                None => self.under().await?.imagery(asset).await,
            },
        }
    }

    async fn tileset(&self, asset: i64) -> Result<tuile_planetary::TilesetSource, String> {
        self.under().await?.tileset(asset).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(template: &str) -> TemplateLayer {
        TemplateLayer {
            key: "scene".to_owned(),
            asset: 0,
            template: template.to_owned(),
            geographic: false,
            max_level: Some(19),
            token_header: None,
            issuer: None,
        }
    }

    /// An address has a number of its own: the same for the same address,
    /// another for another, and none a catalogue's or a host's.
    #[test]
    fn an_address_has_a_number_of_its_own() {
        let a = Addressed {
            terrain: Some(url::Url::parse("https://t.example/relief/layer.json").unwrap()),
            imagery: Some(template("https://t.example/aerial/{z}/{x}/{y}.webp")),
        };
        let b = Addressed {
            terrain: Some(url::Url::parse("https://t.example/other/layer.json").unwrap()),
            imagery: Some(TemplateLayer {
                max_level: Some(18),
                ..template("https://t.example/aerial/{z}/{x}/{y}.webp")
            }),
        };
        assert_eq!(a.terrain_asset(), a.clone().terrain_asset());
        assert_ne!(a.terrain_asset(), b.terrain_asset());
        assert_ne!(
            a.imagery_asset(),
            b.imagery_asset(),
            "its deepest level too"
        );
        assert_ne!(a.terrain_asset(), a.imagery_asset());
        for number in [a.terrain_asset(), a.imagery_asset(), b.imagery_asset()] {
            let number = number.expect("a number");
            assert!(number <= ADDRESSED_ASSETS, "{number}");
            assert!(number.unsigned_abs() < 1 << 53, "{number}");
        }
        assert_eq!(Addressed::default().terrain_asset(), None);
        assert!(Addressed::default().is_nothing());
    }
}
