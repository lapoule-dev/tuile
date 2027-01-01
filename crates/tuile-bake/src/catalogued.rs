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

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_catalogue_sources::asset_of;

    /// Entries of each shape that matters here: the world's relief as a
    /// mesh service, a relief surveyed from the air read from a coverage
    /// service as the national surveys are, an imagery, and one relief
    /// read with a credential.
    const DOCUMENT: &str = r#"
schema_version = 1

[[source]]
id = "example.relief"
name = "World relief"
kind = "terrain"
reader = "quantized-mesh"
url = "https://t.example.org/layer.json"
vertical_datum = "ellipsoid"
licence = "CC-BY-4.0"
attribution = "(c) Relief"

[[source]]
id = "example.survey"
name = "Survey relief"
kind = "terrain"
reader = "wms"
url = "https://s.example.org/wms"
service_version = "1.3.0"
layers = "EXAMPLE.TERRAIN"
format = "image/x-bil;bits=32"
crs = 4326
elevation_encoding = "float32"
elevation_no_data = -9999.0
vertical_datum = "ellipsoid"
zoom = [12, 18]
tile_steps = { steps = 152, sample_spacing_m = 0.5 }
bbox = [2.0, 42.4, 3.2, 42.9]
licence = "etalab-2.0"
attribution = "(c) Survey"

[[source]]
id = "example.ortho"
name = "An imagery"
kind = "imagery"
reader = "tile-template"
template = "https://o.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "etalab-2.0"
attribution = "(c) Ortho"

[[source]]
id = "example.keyed"
name = "Keyed relief"
kind = "terrain"
reader = "quantized-mesh"
url = "https://k.example.org/layer.json"
vertical_datum = "ellipsoid"
credential = { name = "EXAMPLE_KEY", header = "X-Key" }
licence = "proprietary"
attribution = "(c) Keyed"
"#;

    fn catalogue() -> Catalogue {
        let loaded = Catalogue::read(DOCUMENT.as_bytes()).expect("the document reads");
        // A fixture whose entries the document itself refuses proves
        // nothing about what a bake does with them.
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        loaded.catalogue
    }

    /// **A bake lays a relief named in a catalogue**, the relief and the
    /// surveys over it each asked for by the number its id gives, in the
    /// order the surveys are named. Until this, a bake could name a relief
    /// only by an asset number of one service: a film of a national survey
    /// was not a film anybody could bake.
    #[test]
    fn a_relief_and_its_surveys_are_named_in_the_catalogue() {
        let catalogue = catalogue();
        let (ground, surveys) = numbers_of(
            &catalogue,
            Some("example.relief"),
            &["example.survey".to_owned()],
        )
        .expect("a relief and a survey of the catalogue");
        assert_eq!(ground, Some(asset_of("example.relief")));
        assert_eq!(surveys, vec![asset_of("example.survey")]);
        // Nothing named, nothing laid: a bake lays what it is asked for.
        assert_eq!(
            numbers_of(&catalogue, None, &[]).expect("nothing"),
            (None, Vec::new())
        );
    }

    /// **A survey is laid over the ground and is never the ground.** It
    /// has no tile at all below the level it begins at, so a globe whose
    /// relief were one would have nothing coarse to draw anywhere: black,
    /// everywhere. Named as the ground it is refused, and the refusal says
    /// where to name it instead.
    #[test]
    fn a_survey_is_laid_over_the_ground_and_is_never_the_ground() {
        let catalogue = catalogue();
        let why = numbers_of(&catalogue, Some("example.survey"), &[])
            .expect_err("a survey is no ground")
            .to_string();
        assert!(why.contains("--surveyed"), "{why}");
        let why = numbers_of(&catalogue, None, &["example.relief".to_owned()])
            .expect_err("the world's relief is no survey")
            .to_string();
        assert!(why.contains("no survey"), "{why}");
        // And neither is an imagery a relief.
        let why = numbers_of(&catalogue, Some("example.ortho"), &[])
            .expect_err("an imagery is no relief")
            .to_string();
        assert!(why.contains("no relief"), "{why}");
        // An id the catalogue does not hold is said by name.
        let why = numbers_of(&catalogue, Some("example.absent"), &[])
            .expect_err("no such entry")
            .to_string();
        assert!(why.contains("example.absent"), "{why}");
    }

    /// **An entry read with a credential is refused by the credential's
    /// name**, before a frame is selected and without its value: a bake
    /// runs where nobody is there to be asked for one, and a pack and a
    /// log travel.
    #[test]
    fn an_entry_read_with_a_credential_is_refused_by_name() {
        let why = numbers_of(&catalogue(), Some("example.keyed"), &[])
            .expect_err("a bake carries no credential")
            .to_string();
        assert!(why.contains("EXAMPLE_KEY"), "{why}");
        assert!(why.contains("example.keyed"), "{why}");
    }

    /// **A ground with a survey laid over it is other geometry than the
    /// ground alone**, and every store of tiles keeps a source's tiles
    /// under its number. Sharing a number, a bake that laid a survey would
    /// publish its tiles as the plain ground's and the next render of the
    /// plain ground would read them back, drawing a relief nobody asked
    /// for and saying nothing.
    #[test]
    fn a_ground_under_a_survey_takes_a_number_of_its_own() {
        let ground = 3956;
        let one = asset_of("example.survey");
        let two = asset_of("example.relief");
        assert_eq!(
            surveyed_asset(ground, &[]),
            ground,
            "nothing laid, nothing moved"
        );
        let laid = surveyed_asset(ground, &[one]);
        assert_ne!(laid, ground);
        assert_ne!(laid, one);
        assert_eq!(
            laid,
            surveyed_asset(ground, &[one]),
            "the same laying, the same number"
        );
        // The order they are laid in decides what is drawn, so it decides
        // the number too.
        assert_ne!(
            surveyed_asset(ground, &[one, two]),
            surveyed_asset(ground, &[two, one])
        );
        // And the range is its own: no asset, no catalogue entry and no
        // address ever lands on it.
        for number in [laid, surveyed_asset(ground, &[one, two])] {
            assert!(number <= SURVEYED_ASSETS, "{number}");
            assert!(
                number as f64 as i64 == number,
                "{number} is exact in an f64"
            );
        }
    }
}
