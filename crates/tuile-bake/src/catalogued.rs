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

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tuile_catalogue::{Catalogue, Kind, Source};
use tuile_catalogue_sources::{
    is_survey, CatalogueSources, Fetchers, HostToken, Listing, Provided,
};
use tuile_core::fetch::{Credential, TileFetcher};
use tuile_core::raster::ImageryProvider;
use tuile_native_fetchers::NativeHttp;
use tuile_planetary::{Sources, TilesetSource};
use tuile_terrain::{LayerJson, TerrainSource};

use crate::addressed::Under;

/// The catalogue document at `path`, for a relief named as one of its
/// entries.
///
/// An entry the document itself refuses is left out of the catalogue with
/// a warning, as it is everywhere else: one bad entry in a document is not
/// a reason to refuse every other.
pub fn read_document(path: &Path) -> Result<Catalogue, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let loaded =
        Catalogue::read(&bytes).map_err(|e| format!("the catalogue {}: {e}", path.display()))?;
    for refusal in &loaded.refusals {
        tracing::warn!("the catalogue refused an entry: {refusal}");
    }
    Ok(loaded.catalogue)
}

/// What the catalogue ids a bake is given resolve to: the relief's number,
/// when one is named, and each survey's in the order they are laid
/// ([`tuile_catalogue_sources::asset_of`]).
///
/// Everything a bake cannot read is refused **here**, before a frame is
/// selected, and refused **by name**: an entry read with a credential says
/// which credential and never its value, and a survey named as the ground
/// says where to name it instead.
pub fn numbers_of(
    catalogue: &Catalogue,
    relief: Option<&str>,
    surveyed: &[String],
) -> Result<(Option<i64>, Vec<i64>), String> {
    let ground = relief.map(|id| ground_number(catalogue, id)).transpose()?;
    let surveys = surveyed
        .iter()
        .map(|id| survey_number(catalogue, id))
        .collect::<Result<Vec<i64>, String>>()?;
    Ok((ground, surveys))
}

/// The number the relief named `id` is asked for: an entry of the
/// catalogue, of the terrain kind, and not a survey.
fn ground_number(catalogue: &Catalogue, id: &str) -> Result<i64, String> {
    let entry = entry_named(catalogue, id)?;
    if entry.kind != Kind::Terrain {
        return Err(format!(
            "the catalogue's {id:?} is no relief: it is a {:?}",
            entry.kind
        ));
    }
    // A survey has no tile at all below the level it begins at, so a globe
    // whose relief were one would have nothing coarse to draw anywhere:
    // black, everywhere. It is laid over the ground and is never the
    // ground.
    if is_survey(entry) {
        return Err(format!(
            "the catalogue's {id:?} is a relief surveyed from the air, which is laid over the \
             ground and is not one: name it with --surveyed"
        ));
    }
    Ok(tuile_catalogue_sources::asset_of(id))
}

/// The number the drape named `id` is asked for: an entry of the
/// catalogue, of the imagery kind.
///
/// A drape is the other half of a credential-free film. A relief named in
/// the catalogue needs no credential when its entry names none; so must
/// what is drawn over it, or the film still cannot be baked.
pub fn drape_number(catalogue: &Catalogue, id: &str) -> Result<i64, String> {
    let entry = entry_named(catalogue, id)?;
    if entry.kind != Kind::Imagery {
        return Err(format!(
            "the catalogue's {id:?} is no imagery: it is a {:?}, and what is draped over the              ground is an imagery",
            entry.kind
        ));
    }
    Ok(tuile_catalogue_sources::asset_of(id))
}

/// The number the survey named `id` is asked for: an entry of the
/// catalogue, and a survey.
fn survey_number(catalogue: &Catalogue, id: &str) -> Result<i64, String> {
    let entry = entry_named(catalogue, id)?;
    if !is_survey(entry) {
        return Err(format!(
            "the catalogue's {id:?} is no survey: what is laid over the ground is a relief \
             surveyed from the air, its heights read as numbers rather than as a mesh"
        ));
    }
    // Its heights must reach the ellipsoid, or they are laid at the wrong
    // altitude and nothing says so.
    entry
        .ellipsoidal_heights()
        .map_err(|why| format!("the catalogue's {id:?}: {why}"))?;
    Ok(tuile_catalogue_sources::asset_of(id))
}

/// The entry of `catalogue` under `id`, refused by name when a bake cannot
/// read it.
fn entry_named<'a>(catalogue: &'a Catalogue, id: &str) -> Result<&'a Source, String> {
    let entry = catalogue
        .get(id)
        .ok_or_else(|| format!("the catalogue has no {id:?}"))?;
    // A bake carries the host's own credential and no other: it runs where
    // nobody is there to be asked for one.
    let provided = Provided {
        named: &|_| false,
        host: HostToken::Provided,
    };
    match tuile_catalogue_sources::listing(entry, &provided) {
        Listing::Drawable => Ok(entry),
        Listing::NeedsCredential(name) => Err(format!(
            "the catalogue's {id:?} is read with the credential {name}, and a bake carries none: \
             name a source that needs no credential"
        )),
        Listing::NotYetDrawable(why) => {
            Err(format!("the catalogue's {id:?}: not yet drawable: {why}"))
        }
    }
}

/// The first of the numbers a ground with surveys laid over it is given:
/// below every number a catalogue, an address, a host or a command line
/// gives, and within the integers an `f64` holds exactly.
const SURVEYED_ASSETS: i64 = -4_000_000_000_000;

/// The number a ground with `surveys` laid over it is asked for; `ground`
/// itself when none is laid.
///
/// **A ground and the same ground under a survey are other geometry**, and
/// a source's tiles are kept — in the pack, in the tile cache, in the tile
/// store — under its number's namespace. Sharing a number, the two answer
/// for each other: a bake that lays a survey publishes its tiles as the
/// plain ground's, and the next render of the plain ground reads them back
/// and draws a relief nobody asked for, saying nothing. Laid, the ground
/// takes a number of its own, worked out from itself and from every survey
/// over it, in order — so the same laying finds the tiles an earlier bake
/// kept, and a different one never does.
pub(crate) fn surveyed_asset(ground: i64, surveys: &[i64]) -> i64 {
    if surveys.is_empty() {
        return ground;
    }
    let mut text = format!("ground {ground}");
    for survey in surveys {
        text.push_str(&format!(" over {survey}"));
    }
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    SURVEYED_ASSETS - (hash >> 24) as i64
}

/// The catalogue's sources, over `under`.
pub(crate) struct Catalogued {
    catalogue: Catalogue,
    under: Under,
    cache_dir: Option<PathBuf>,
    /// The number the ground itself is asked of the catalogue's sources by.
    ground: i64,
    /// The number the globe asks this for, once the surveys are laid over
    /// `ground` ([`surveyed_asset`]): `ground` when none is laid.
    surveyed: i64,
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
        ground: i64,
        surveys: Vec<i64>,
    ) -> Self {
        Self {
            catalogue,
            under,
            cache_dir,
            ground,
            surveyed: surveyed_asset(ground, &surveys),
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
    /// The terrain of `asset`.
    ///
    /// Asked for the laid ground's own number ([`surveyed_asset`]), it is
    /// the bake's relief with every survey laid over it in order: the
    /// finer ground where each reaches, the relief's where it stops.
    /// Asked for any other number, it is that number's terrain, laid
    /// under nothing — the laid ground is one source, under a number of
    /// its own, because its tiles are not the plain relief's.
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
        if self.surveys.is_empty() || asset != self.surveyed {
            return sources.terrain(asset).await;
        }
        let (layer, ground) = sources.terrain(self.ground).await?;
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

    /// **A bake drapes an imagery named in a catalogue.** Until this, the
    /// drape could be named only by an asset number of one service, which
    /// needs that service's credential — so a film of a national survey,
    /// whose relief needs none since the relief could be named here, still
    /// could not be baked without one. The two halves of a credential-free
    /// film are the relief and what is draped over it.
    #[test]
    fn a_drape_is_named_in_the_catalogue() {
        let catalogue = catalogue();
        assert_eq!(
            drape_number(&catalogue, "example.ortho").expect("an imagery of the catalogue"),
            asset_of("example.ortho")
        );
        // A relief is no drape, and the refusal says so by name.
        let why = drape_number(&catalogue, "example.relief")
            .expect_err("a relief is no drape")
            .to_string();
        assert!(why.contains("no imagery"), "{why}");
        // An id the catalogue does not hold is said by name.
        let why = drape_number(&catalogue, "example.absent")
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
        // A drape is refused the same way, by the same reading of the
        // entry: the rule is the catalogue's, not the relief's.
        let why = drape_number(&catalogue(), "example.keyed")
            .expect_err("a bake carries no credential")
            .to_string();
        assert!(why.contains("EXAMPLE_KEY"), "{why}");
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
