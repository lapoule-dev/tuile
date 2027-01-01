// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Map sources from a catalogue, as layers of the Imagery menu.
//!
//! A catalogue ([`tuile_catalogue`]) lists sources as data. Its raster
//! entries become imagery layers here, beside the host's own:
//!
//! - **drawable** — listed and chosen like any layer;
//! - **waiting for a credential** — listed greyed, with the name of the
//!   credential it needs ([`Listing::NeedsCredential`]): the name, never a
//!   value, is all the catalogue carries;
//! - **not yet drawable** — listed greyed, with the reason
//!   ([`Listing::NotYetDrawable`]): a projected tile matrix set, a body
//!   other than the Earth, a content format, an asset not added to the
//!   account. Never loaded as an empty layer.
//!
//! An entry whose terms do not allow commercial use says so in its name.
//!
//! A catalogue layer is asked for by an asset number of its own, negative
//! and derived from its id ([`asset_of`]), so that the switch, the store and
//! the menu treat it as any layer; [`CatalogueSources`] answers those
//! numbers and hands every other to the host's sources.
//!
//! A layer that does not cover the world — it starts deeper than level 0,
//! keeps to a box, or is an overlay — is drawn over what is under it: the
//! entry's fallback, else the host's first layer, else the catalogue's first
//! imagery entry that covers the world
//! ([`tuile_core::stack::StackedImagery`]). Shallower than its first level
//! and outside its box, the ground under it shows: never a hole; with
//! nothing at all under it, the layer is refused by name.
//!
//! Terrain entries are answered here too: a quantized mesh from its
//! `layer.json`, or a relief read from elevation tiles.
//!
//! An entry read by a connector this application has
//! ([`CONNECTORS`]) is answered by that connector, asked for the entry's
//! asset with the credential the entry names: imagery, terrain or 3D Tiles
//! alike. An entry naming any other connector stays not yet drawable.
//!
//! Nothing here needs a server of ours: every entry is fetched from its
//! source's own endpoint, through the core's fetchers.
//!
//! A dated entry opens on its latest vintage here; the scene's date choosing
//! among them is the render-date control's.

use std::sync::Arc;

use tuile_catalogue::entry::{Bbox, Carried, ElevationEncoding, Level, Permission, Reader};
use tuile_catalogue::{Catalogue, Kind, Source};
use tuile_core::fetch::{Credential, QueryCredential, TileFetcher};
use tuile_core::raster::{GeoRect, ImageryProvider, TemplateProvider};
use tuile_core::stack::{Layer, StackedImagery};
use tuile_core::tilejson::TileJson;
use tuile_planetary::{Credit, Sources, TilesetSource};
use tuile_terrain::{
    HttpTerrainSource, LayerJson, RgbEncoding, RgbTerrainSource, SurveyTerrainSource, TerrainSource,
};

use crate::embed::{ImageryChoice, SurveyChoice, TerrainChoice, TilesetChoice};
use crate::survey_terrain::SurveyTerrain;

/// The connectors this application has: an entry naming one of them is
/// read by it.
pub(crate) const CONNECTORS: &[&str] = &[tuile_cesium_ion::CONNECTOR];

/// The first of the asset numbers catalogue layers are given.
const CATALOGUE_ASSETS: i64 = -1_000_000;

/// The asset number of catalogue entry `id`: negative, below every number
/// the command line or a page gives, and the same in every revision of the
/// catalogue.
pub(crate) fn asset_of(id: &str) -> i64 {
    let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    CATALOGUE_ASSETS - (hash >> 24) as i64
}

/// How an entry is listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Listing {
    Drawable,
    /// Greyed: the credential of this name is not provided.
    NeedsCredential(String),
    /// Greyed: why it cannot be drawn yet.
    NotYetDrawable(String),
}

impl Listing {
    /// The note beside a greyed entry; `None` for a drawable one.
    pub(crate) fn note(&self) -> Option<String> {
        match self {
            Self::Drawable => None,
            Self::NeedsCredential(name) => Some(format!("needs {name}")),
            Self::NotYetDrawable(why) => Some(format!("not yet drawable: {why}")),
        }
    }
}

/// What the host provides, for an entry to be drawn.
pub(crate) struct Provided<'a> {
    /// Whether the credential of a name is provided.
    pub(crate) named: &'a dyn Fn(&str) -> bool,
    /// The host's own credential, the one the asset service answers to.
    pub(crate) host: HostToken,
}

impl Provided<'_> {
    /// Everything: what a session asks once an entry is chosen, its
    /// credentials then being looked up for real.
    pub(crate) fn everything() -> Provided<'static> {
        Provided {
            named: &|_| true,
            host: HostToken::Provided,
        }
    }
}

/// Whether the host has its own credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostToken {
    Provided,
    /// Missing: the name it is provided under.
    Missing(String),
}

/// How `source` is listed, given what is `provided`.
pub(crate) fn listing(source: &Source, provided: &Provided<'_>) -> Listing {
    let mut needs = source.needs();
    // A survey's heights are placed by its datum's model when it has one
    // (`CatalogueSources::survey`): its datum is no need then.
    if is_survey(source) && source.vertical_reference().is_ok() {
        needs.retain(|need| !matches!(need, tuile_catalogue::entry::Need::VerticalDatum(_)));
    }
    if !needs.is_empty() {
        let why: Vec<String> = needs.iter().map(ToString::to_string).collect();
        return Listing::NotYetDrawable(why.join(", "));
    }
    if let Some(why) = unread_connector(source) {
        return Listing::NotYetDrawable(why.to_owned());
    }
    if let (Level::AssetService, HostToken::Missing(name)) = (source.level(), &provided.host) {
        return Listing::NeedsCredential(name.clone());
    }
    match &source.credential {
        Some(credential) if !(provided.named)(&credential.name) => {
            Listing::NeedsCredential(credential.name.clone())
        }
        _ => Listing::Drawable,
    }
}

/// Why an entry read by a connector cannot be: the application lacks the
/// connector, or the entry names no credential to read it with.
fn unread_connector(source: &Source) -> Option<&'static str> {
    let Reader::Connector { name, .. } = &source.reader else {
        return None;
    };
    if !CONNECTORS.contains(&name.as_str()) {
        return Some("a connector of its own, which this application lacks");
    }
    source
        .credential
        .is_none()
        .then_some("a connector's entry names the credential it is read with")
}

/// The catalogue's 3D Tiles entries that can be drawn with what is
/// provided, as tilesets to switch on, in its order.
pub(crate) fn tilesets(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<TilesetChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| s.kind == Kind::Tileset && listing(s, provided) == Listing::Drawable)
        .map(|s| TilesetChoice::new(&listed_name(s), asset_of(&s.id)))
        .collect()
}

/// Whether an entry is a survey: a region's relief drawn by a map service
/// as a grid of heights, laid over the globe's terrain where it reaches.
fn is_survey(source: &Source) -> bool {
    source.kind == Kind::Terrain
        && matches!(
            source.elevation_encoding,
            Some(ElevationEncoding::Float32 | ElevationEncoding::GeoTiff)
        )
}

/// The terrain a chosen survey is laid as.
fn survey_terrain_of(source: &Source) -> TerrainChoice {
    TerrainChoice {
        asset: asset_of(&source.id),
        cache: format!("survey-{}", source.id),
    }
}

/// The surveys `chosen` names, of the catalogue's that can be drawn with
/// what is provided, in its order: each laid over the globe's terrain where
/// it reaches, its tiles stored under a namespace of its own.
///
/// **None at all where the LiDAR menu is off** ([`crate::survey_terrain`]),
/// which is how a session comes: a survey nobody asked for is not named
/// here, so nothing downstream resolves it, lays it, selects a tile of it
/// or sends a request to its service. That is the whole of the guarantee —
/// this is the one place a catalogue entry becomes a survey of the globe.
pub(crate) fn surveys(
    catalogue: &Catalogue,
    provided: &Provided<'_>,
    chosen: &SurveyTerrain,
) -> Vec<TerrainChoice> {
    if !chosen.is_on() {
        return Vec::new();
    }
    catalogue
        .sources()
        .iter()
        .filter(|s| {
            is_survey(s) && chosen.includes(&s.id) && listing(s, provided) == Listing::Drawable
        })
        .map(survey_terrain_of)
        .collect()
}

/// Every survey the catalogue holds, chosen or not, as the LiDAR menu lists
/// them: what each is, where it reaches, and — greyed — why one cannot be
/// chosen. In the catalogue's order; the menu puts them in its own
/// (`crate::embed::survey_menu_order`), as it does the imagery.
pub(crate) fn survey_listing(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<SurveyChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| is_survey(s))
        .map(|s| SurveyChoice {
            id: s.id.clone(),
            name: listed_name(s),
            terrain: survey_terrain_of(s),
            attribution: s.attribution.clone(),
            provider: s.provider.clone(),
            depicts: survey_depicts(s),
            covers: s.coverage.bbox.as_ref().map(covered_box),
            note: listing(s, provided).note(),
        })
        .collect()
}

/// What a survey is, in the words a menu says beside its name: the relief it
/// draws and how far apart its samples are, where its entry says.
fn survey_depicts(source: &Source) -> Option<String> {
    let surface = match source.accuracy.as_ref().and_then(|a| a.surface.as_deref()) {
        Some("dsm") => "surface model",
        // A survey of this kind is a bare-ground model unless it says
        // otherwise: that is what a national LiDAR survey publishes.
        _ => "terrain",
    };
    match source
        .tile_steps
        .as_ref()
        .and_then(|steps| steps.sample_spacing_m())
        .or_else(|| source.accuracy.as_ref().and_then(|a| a.gsd_m))
    {
        Some(spacing) if spacing > 0.0 => Some(format!("LiDAR {surface}, {}", metres(spacing))),
        _ => Some(format!("LiDAR {surface}")),
    }
}

/// `metres` as a person reads it: "0.5 m", "1 m", "2.5 m".
fn metres(m: f64) -> String {
    if (m - m.round()).abs() < 0.05 {
        format!("{} m", m.round() as i64)
    } else {
        format!("{m:.1} m")
    }
}

/// Where a survey reaches, in the words a menu says beside its name: the
/// box it declares, in whole degrees — "41–51°N 5°W–10°E".
fn covered_box(bbox: &Bbox) -> String {
    format!(
        "{} {}",
        degrees(bbox.south, bbox.north, 'S', 'N'),
        degrees(bbox.west, bbox.east, 'W', 'E'),
    )
}

/// One side of a box: "41–51°N" where both edges are of a hemisphere,
/// "5°W–10°E" where they straddle it.
fn degrees(from: f64, to: f64, below: char, above: char) -> String {
    let side = |d: f64| if d < 0.0 { below } else { above };
    let whole = |d: f64| d.abs().round() as i64;
    if side(from) == side(to) {
        format!("{}–{}°{}", whole(from), whole(to), side(to))
    } else {
        format!("{}°{}–{}°{}", whole(from), side(from), whole(to), side(to))
    }
}

/// The levels a survey whose entry gives none serves: from where its tiles
/// are a few hundred metres across, finer than the world's relief, to a
/// metre between vertices.
const SURVEY_LEVELS: (u32, u32) = (12, 18);

/// The side of a survey's file square from which its files are read by
/// parts only, metres.
const HUGE_SQUARE_M: f64 = 10_000.0;

/// A survey entry's relief, its heights as the service draws them.
fn survey_of(
    source: &Source,
    fetcher: Arc<dyn TileFetcher>,
    simplify: tuile_terrain::Simplification,
) -> Result<SurveyTerrainSource, String> {
    use std::f64::consts::{FRAC_PI_2, PI};
    use tuile_terrain::projected::{
        FileLocator, Projection, StacLocator, TemplateLocator, TiledFiles,
    };
    use tuile_terrain::survey::IntoSampler;
    let failed = |e: String| format!("{}: {e}", source.id);
    let grid = |crs: u32| {
        Projection::from_epsg(crs)
            .ok_or_else(|| failed(format!("EPSG:{crs} is not a grid read here")))
    };
    // Files on a projected grid: where they are is all a survey declares.
    let files = |projection: Projection, locator: Arc<dyn FileLocator>, square_m: f64| {
        let files = TiledFiles::new(
            projection,
            locator,
            source.elevation_no_data.unwrap_or(f32::NAN),
        );
        // A square of ten kilometres or more at a metre is gigabytes: read
        // by parts, never whole.
        if square_m >= HUGE_SQUARE_M {
            files.parts_only()
        } else {
            files
        }
    };
    let sampler = match &source.reader {
        Reader::Wms(get) => get.clone().into_sampler(),
        Reader::Wcs(get) => get.clone().into_sampler(),
        Reader::Stac {
            items,
            asset_suffix,
            crs,
        } => {
            let locator = StacLocator {
                fetcher: Arc::clone(&fetcher),
                items: items.clone(),
                asset_suffix: asset_suffix.clone(),
            };
            files(grid(*crs)?, Arc::new(locator), 0.0).into_sampler()
        }
        Reader::FileGrid {
            template,
            crs,
            square_m,
            index,
        } => {
            let projection = grid(*crs)?;
            let index = index.clone().map(|url| (Arc::clone(&fetcher), url));
            let locator = TemplateLocator::new(projection, template, *square_m, index);
            files(projection, Arc::new(locator), *square_m).into_sampler()
        }
        _ => {
            return Err(failed(
                "a survey is read from a map or a coverage service, or files".into(),
            ))
        }
    }
    .map_err(failed)?;
    let footprint = match source.coverage.bbox {
        Some(b) if b.west < b.east => tuile_terrain::GeoRect {
            west: b.west.to_radians(),
            south: b.south.to_radians(),
            east: b.east.to_radians(),
            north: b.north.to_radians(),
        },
        Some(_) => {
            return Err(format!(
                "{}: a survey across the antimeridian is not read",
                source.id
            ))
        }
        None => tuile_terrain::GeoRect {
            west: -PI,
            south: -FRAC_PI_2,
            east: PI,
            north: FRAC_PI_2,
        },
    };
    SurveyTerrainSource::new(
        fetcher,
        sampler,
        source.elevation_no_data.unwrap_or(f32::NAN),
        footprint,
        source.coverage.zoom.unwrap_or(SURVEY_LEVELS),
    )
    .map(|survey| {
        // The steps along its tiles' sides, as the entry declares them:
        // the reader's default where it says nothing.
        let mut survey = survey.scaled(source.elevation_scale.unwrap_or(1.0));
        survey.tile_steps = source.tile_steps.clone().unwrap_or_default();
        survey.simplify = simplify;
        survey
    })
    .map_err(|e| format!("{}: {e}", source.id))
}

/// A survey whose heights are placed above the ellipsoid by its datum's
/// model, the model made on the first tile asked: the grid it may fetch
/// is not waited for when the session opens. While the model cannot be
/// made — its grid unreachable — each tile fails, so the coarser ground
/// stays drawn and the tile is asked again; nothing is stored as absent.
struct Datumed {
    entry: Source,
    fetcher: Arc<dyn TileFetcher>,
    grids: Arc<dyn TileFetcher>,
    raised: tokio::sync::OnceCell<SurveyTerrainSource>,
    simplify: tuile_terrain::Simplification,
}

impl Datumed {
    async fn raised(&self) -> Result<&SurveyTerrainSource, String> {
        self.raised
            .get_or_try_init(|| async {
                let model = self.entry.vertical_model(Arc::clone(&self.grids)).await?;
                let survey = survey_of(&self.entry, Arc::clone(&self.fetcher), self.simplify)?;
                Ok(survey.above(Arc::new(move |lon: f64, lat: f64| model.offset(lon, lat))))
            })
            .await
    }
}

#[async_trait::async_trait]
impl TerrainSource for Datumed {
    async fn fetch_tile(
        &self,
        coord: tuile_terrain::TileCoord,
    ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError> {
        match self.raised().await {
            Ok(survey) => survey.fetch_tile(coord).await,
            Err(why) => Err(tuile_terrain::TerrainSourceError::failed(format!(
                "its heights cannot be placed yet: {why}"
            ))),
        }
    }

    /// The steps the entry declares, by level, as the reader will lay them
    /// ([`survey_of`] hands the same declaration to the survey it builds).
    ///
    /// **From the declaration and never from [`Self::raised`].** The answer
    /// is read by the graphics budget before a tile lands and by the
    /// quadtree on every pass, and it must not depend on whether the
    /// datum's grid has arrived — a selection that changed when a model
    /// landed would depend on the order things arrived in. The declaration
    /// is there from the start.
    ///
    /// Not answered at all where the entry declares nothing: the reader's
    /// default is the reader's, and a tile is priced at the convention
    /// until a source says otherwise.
    ///
    /// Only asked for tiles this survey's own `layer.json` holds
    /// (`tuile_terrain::Surveyed`), so the footprint is already settled and
    /// the level is all that is left to answer by.
    fn vertices_per_side(&self, coord: tuile_terrain::TileCoord) -> Option<usize> {
        Some(
            self.entry
                .tile_steps
                .as_ref()?
                .vertices_per_side(coord.level),
        )
    }
}

/// The catalogue's raster entries as imagery layers, in its order: see the
/// module.
pub(crate) fn layers(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<ImageryChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| s.kind.is_raster())
        .map(|s| layer_of(s, &listing(s, provided)))
        .collect()
}

/// The Imagery menu's layers: the host's, then the catalogue's
/// ([`layers`]), **one entry per map**. A host layer that is a catalogue
/// entry's map by another route stands for it: the entry is not listed
/// again, and what the entry says of the map — what it shows, who
/// publishes it — is said of the host's layer where the host says nothing.
///
/// A host layer is an entry's map when it says so
/// ([`ImageryChoice::same_as`]), or when its asset is the one the entry
/// reads at the asset service or through a connector: the host's sources
/// answer the account's assets by their numbers (a layer of its own has a
/// negative one).
pub(crate) fn listed(
    host: Vec<ImageryChoice>,
    catalogue: &Catalogue,
    provided: &Provided<'_>,
) -> Vec<ImageryChoice> {
    let raster = |s: &&Source| s.kind.is_raster();
    let entry = |id: &str| {
        catalogue
            .sources()
            .iter()
            .filter(raster)
            .find(|s| s.id == id)
    };
    let of_asset = |asset: i64| {
        (asset > 0)
            .then(|| {
                catalogue
                    .sources()
                    .iter()
                    .filter(raster)
                    .find(|s| s.asset() == Some(asset))
            })
            .flatten()
    };
    let mut listed: Vec<ImageryChoice> = host
        .into_iter()
        .map(|mut layer| {
            let same = match layer.same_as.as_deref() {
                Some(id) => entry(id),
                None => of_asset(layer.asset),
            };
            if let Some(same) = same {
                layer.same_as = Some(same.id.clone());
                if layer.depicts.is_none() {
                    layer.depicts = same.depicts.map(|d| d.words().to_owned());
                }
                if layer.provider.is_none() {
                    layer.provider = same.provider.clone();
                }
            }
            layer
        })
        .collect();
    let repeated: Vec<String> = listed.iter().filter_map(|l| l.same_as.clone()).collect();
    listed.extend(
        layers(catalogue, provided)
            .into_iter()
            .filter(|layer| !repeated.contains(&layer.key)),
    );
    listed
}

/// The name an entry is listed under: one whose terms do not allow
/// commercial use says so.
fn listed_name(source: &Source) -> String {
    let mut name = source.name.clone();
    if source.permissions.may_use_commercially == Permission::No {
        name.push_str(" (not for commercial use)");
    }
    name
}

fn layer_of(source: &Source, listing: &Listing) -> ImageryChoice {
    let name = listed_name(source);
    let mut choice =
        ImageryChoice::new(&source.id, &name, asset_of(&source.id), &source.attribution)
            .cached_as(&format!("catalogue-{}", source.id));
    choice.note = listing.note();
    choice.depicts = source.depicts.map(|d| d.words().to_owned());
    choice.provider = source.provider.clone();
    choice
}

/// What a catalogue layer is fetched with: a fetcher carrying the
/// credential, when it needs one, under its header.
pub(crate) trait Fetchers: Send + Sync {
    /// A fetcher with no credential.
    fn plain(&self) -> Arc<dyn TileFetcher>;
    /// A fetcher sending `credential` with every request.
    fn with(&self, credential: Credential) -> Arc<dyn TileFetcher>;
    /// The value of the credential named `name`, if it is provided. Never
    /// logged.
    fn credential(&self, name: &str) -> Option<String>;
    /// The sources of the connector named `name` ([`CONNECTORS`]), asked
    /// with `token`; `None` for a connector this application lacks.
    fn connector(&self, name: &str, token: String) -> Option<Arc<dyn Sources>>;
}

/// The host's sources, and the catalogue's layers by their numbers: see the
/// module.
pub(crate) struct CatalogueSources {
    /// The host's sources, or why the host could not connect: that reason
    /// is what asking the host for anything answers.
    pub(crate) inner: Result<Arc<dyn Sources>, String>,
    pub(crate) catalogue: Catalogue,
    /// The host's first layer: what a layer that does not cover the world
    /// is drawn over when its entry names no fallback.
    pub(crate) base: Option<i64>,
    pub(crate) fetchers: Arc<dyn Fetchers>,
    /// How far a tile's mesh may depart from the grid its source samples
    /// ([`tuile_terrain::Simplification`]), handed to every grid source
    /// built here — a survey read box by box, and elevation tiles read as
    /// pictures. A quantized-mesh service's own mesh is already a network
    /// and nothing here touches it.
    pub(crate) simplify: tuile_terrain::Simplification,
}

impl CatalogueSources {
    fn inner(&self) -> Result<&Arc<dyn Sources>, String> {
        self.inner.as_ref().map_err(Clone::clone)
    }

    fn entry_of(&self, asset: i64) -> Option<&Source> {
        self.catalogue
            .sources()
            .iter()
            .find(|s| asset_of(&s.id) == asset)
    }

    fn fetcher_for(&self, source: &Source) -> Result<Arc<dyn TileFetcher>, String> {
        let Some(credential) = &source.credential else {
            return Ok(self.fetchers.plain());
        };
        let value = self
            .fetchers
            .credential(&credential.name)
            .ok_or_else(|| format!("{}: needs {}", source.id, credential.name))?;
        Ok(match &credential.carried {
            Carried::Header(header) => self.fetchers.with(Credential::under(header, &value)),
            Carried::Query(param) => {
                Arc::new(QueryCredential::new(self.fetchers.plain(), param, &value))
            }
        })
    }

    /// The connector an entry is read by, with the credential it names, and
    /// the entry's asset.
    fn connected(&self, source: &Source) -> Result<(Arc<dyn Sources>, i64), String> {
        let Reader::Connector { name, options } = &source.reader else {
            return Err(format!("{}: read by no connector", source.id));
        };
        let asset = options
            .get("asset")
            .and_then(|a| a.parse().ok())
            .ok_or_else(|| format!("{}: names no asset for its connector", source.id))?;
        let credential = source
            .credential
            .as_ref()
            .ok_or_else(|| format!("{}: names no credential", source.id))?;
        let token = self
            .fetchers
            .credential(&credential.name)
            .ok_or_else(|| format!("{}: needs {}", source.id, credential.name))?;
        let sources = self
            .fetchers
            .connector(name, token)
            .ok_or_else(|| format!("{}: no connector {name:?} here", source.id))?;
        Ok((sources, asset))
    }

    /// The entry's pictures as its reader serves them: imagery, or the
    /// elevation tiles of a terrain read from images.
    async fn pictures(
        &self,
        source: &Source,
        reader: Reader,
    ) -> Result<Arc<dyn ImageryProvider>, String> {
        let fetcher = || self.fetcher_for(source);
        Ok(match reader {
            Reader::TileTemplate(t) => {
                let tiling = t
                    .tiling(&source.coverage)
                    .ok_or_else(|| format!("{}: a projected tile matrix set", source.id))?;
                Arc::new(TemplateProvider::from_template(
                    t.template,
                    fetcher()?,
                    tiling,
                ))
            }
            Reader::TileJson { url, tile_size } => {
                let fetcher = fetcher()?;
                let described = TileJson::open(fetcher.as_ref(), &url)
                    .await
                    .map_err(|e| e.to_string())?;
                Arc::new(TemplateProvider::from_template(
                    described.template(),
                    fetcher,
                    described.tiling(tile_size),
                ))
            }
            Reader::Wms(get) => {
                let mut tiling = get.tiling();
                if let Some((first, last)) = source.coverage.zoom {
                    tiling = tiling.with_levels(first, last);
                }
                Arc::new(TemplateProvider::from_template(
                    get.template(),
                    fetcher()?,
                    tiling,
                ))
            }
            Reader::AssetService { asset } => self.inner()?.imagery(asset).await?,
            Reader::Connector { .. } => {
                let (connector, asset) = self.connected(source)?;
                connector.imagery(asset).await?
            }
            other => return Err(format!("{}: {other:?} is no imagery reader", source.id)),
        })
    }

    /// The entry's own tiles, at its latest vintage when it is dated.
    async fn own(&self, source: &Source) -> Result<Arc<dyn ImageryProvider>, String> {
        if let Listing::NotYetDrawable(why) = listing(source, &Provided::everything()) {
            return Err(format!("{}: not yet drawable: {why}", source.id));
        }
        let latest = source
            .date
            .as_ref()
            .map_or(0, |d| d.vintages.len().saturating_sub(1));
        self.pictures(source, source.reader_for(latest)).await
    }

    /// The entry's relief: a quantized-mesh terrain from its `layer.json`,
    /// or one read from elevation tiles. Its heights must be above the
    /// ellipsoid: a terrain states its datum, and none is guessed.
    async fn relief(&self, source: &Source) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        if let Listing::NotYetDrawable(why) = listing(source, &Provided::everything()) {
            return Err(format!("{}: not yet drawable: {why}", source.id));
        }
        if is_survey(source) {
            return self.survey(source).await;
        }
        source.ellipsoidal_heights()?;
        if let Reader::Connector { .. } = &source.reader {
            let (connector, asset) = self.connected(source)?;
            return connector.terrain(asset).await;
        }
        if let Reader::QuantizedMesh { url } = &source.reader {
            let terrain = HttpTerrainSource::open(self.fetcher_for(source)?, url.clone())
                .await
                .map_err(|e| format!("{}: {e}", source.id))?;
            return Ok((terrain.layer().clone(), Arc::new(terrain)));
        }
        let encoding = match source.elevation_encoding {
            Some(ElevationEncoding::Terrarium) => RgbEncoding::Terrarium,
            Some(ElevationEncoding::TerrainRgb) => RgbEncoding::TerrainRgb,
            Some(ElevationEncoding::Float32 | ElevationEncoding::GeoTiff) | None => {
                return Err(format!("{}: no terrain reader", source.id))
            }
        };
        let images = self.pictures(source, source.reader.clone()).await?;
        // The steps along its tiles' sides, as the entry declares them:
        // the reader's default where it says nothing.
        let mut terrain = RgbTerrainSource::new(images, encoding)
            .with_tile_steps(source.tile_steps.clone().unwrap_or_default());
        terrain.simplify = self.simplify;
        Ok((terrain.layer(), Arc::new(terrain)))
    }

    /// A survey's relief, asked of its map service tile by tile, its heights
    /// placed above the ellipsoid by its datum's model — fetched on its
    /// first tile ([`Datumed`]), so a session opens without waiting on a
    /// datum's grid.
    async fn survey(&self, source: &Source) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let fetcher = self.fetcher_for(source)?;
        let layer = survey_of(source, Arc::clone(&fetcher), self.simplify)?.layer();
        let datumed = Datumed {
            entry: source.clone(),
            fetcher,
            grids: self.fetchers.plain(),
            raised: tokio::sync::OnceCell::new(),
            simplify: self.simplify,
        };
        Ok((layer, Arc::new(datumed)))
    }

    /// What a layer that does not cover the world is drawn over.
    async fn under(&self, source: &Source) -> Result<Arc<dyn ImageryProvider>, String> {
        if let Some(fallback) = source
            .fallback
            .as_deref()
            .and_then(|id| self.catalogue.get(id))
        {
            return self.own(fallback).await;
        }
        if let Some(asset) = self.base {
            return self.inner()?.imagery(asset).await;
        }
        match self.catalogue_base() {
            Some(base) => self.own(base).await,
            None => Err(format!("{}: nothing to draw under it", source.id)),
        }
    }

    /// The entry's 3D Tiles: from its `tileset.json`, or the asset
    /// service's asset, credited as the entry says.
    async fn tiles(&self, source: &Source) -> Result<TilesetSource, String> {
        if let Listing::NotYetDrawable(why) = listing(source, &Provided::everything()) {
            return Err(format!("{}: not yet drawable: {why}", source.id));
        }
        match &source.reader {
            Reader::Tiles3d { url } => Ok(TilesetSource {
                url: url.clone(),
                fetcher: self.fetcher_for(source)?,
                credits: vec![Credit {
                    text: source.attribution.clone(),
                    logo: None,
                    link: None,
                }],
            }),
            Reader::AssetService { asset } => self.inner()?.tileset(*asset).await,
            Reader::Connector { .. } => {
                let (connector, asset) = self.connected(source)?;
                connector.tileset(asset).await
            }
            other => Err(format!("{}: {other:?} is no 3D Tiles reader", source.id)),
        }
    }

    /// Whether the asset service can be asked: the host connected.
    fn host_token(&self) -> HostToken {
        match self.inner {
            Ok(_) => HostToken::Provided,
            Err(_) => HostToken::Missing("the host's credential".to_owned()),
        }
    }

    /// The catalogue's own base, when the host has no layer: its first
    /// imagery or map entry that covers the world and can be drawn with what is
    /// provided.
    fn catalogue_base(&self) -> Option<&Source> {
        self.catalogue.sources().iter().find(|s| {
            matches!(s.kind, Kind::Imagery | Kind::Map)
                && !covers_part(s)
                && listing(
                    s,
                    &Provided {
                        named: &|name| self.fetchers.credential(name).is_some(),
                        host: self.host_token(),
                    },
                ) == Listing::Drawable
        })
    }
}

/// Whether the entry leaves part of the world to what is under it.
fn covers_part(source: &Source) -> bool {
    source.kind == Kind::Overlay
        || source.fallback.is_some()
        || source.coverage.bbox.is_some()
        || source.coverage.zoom.is_some_and(|(first, _)| first > 0)
}

/// The entry's box, radians.
fn bounds_of(source: &Source) -> Option<GeoRect> {
    source.coverage.bbox.map(|b| GeoRect {
        west: b.west.to_radians(),
        south: b.south.to_radians(),
        east: b.east.to_radians(),
        north: b.north.to_radians(),
    })
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Sources for CatalogueSources {
    async fn terrain(&self, asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        match self.entry_of(asset) {
            Some(source) if source.kind == Kind::Terrain => self.relief(source).await,
            _ => self.inner()?.terrain(asset).await,
        }
    }

    async fn imagery(&self, asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        let Some(source) = self.entry_of(asset) else {
            return self.inner()?.imagery(asset).await;
        };
        let own = self.own(source).await?;
        if !covers_part(source) {
            return Ok(own);
        }
        let under = self.under(source).await?;
        let stack = StackedImagery::new(
            under,
            vec![Layer {
                imagery: own,
                bounds: bounds_of(source),
            }],
        )
        .map_err(|e| format!("{}: {e}", source.id))?;
        Ok(Arc::new(stack))
    }

    async fn tileset(&self, asset: i64) -> Result<TilesetSource, String> {
        match self.entry_of(asset) {
            Some(source) if source.kind == Kind::Tileset => self.tiles(source).await,
            _ => self.inner()?.tileset(asset).await,
        }
    }
}

#[cfg(test)]
mod connected;
#[cfg(test)]
mod serverless;

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = r#"
schema_version = 1

[[source]]
id = "example.open"
name = "Open aerial"
kind = "imagery"
depicts = "aerial-photograph"
reader = "tile-template"
template = "https://a.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "CC-BY-4.0"
attribution = "(c) Open aerial"

[[source]]
id = "example.keyed"
name = "Keyed aerial"
kind = "imagery"
reader = "tile-template"
template = "https://k.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "proprietary"
attribution = "(c) Keyed aerial"
credential = { name = "EXAMPLE_KEY", header = "X-Key" }
permissions = { may_use_commercially = "no" }

[[source]]
id = "example.national"
name = "National grid"
kind = "imagery"
reader = "tile-template"
template = "https://n.example.org/{z}/{x}/{y}.jpg"
crs = 2154
licence = "CC-BY-4.0"
attribution = "(c) National"

[[source]]
id = "example.relief"
name = "Relief"
kind = "terrain"
reader = "quantized-mesh"
url = "https://t.example.org/layer.json"
vertical_datum = "ellipsoid"
licence = "CC-BY-4.0"
attribution = "(c) Relief"
"#;

    fn catalogue() -> Catalogue {
        let loaded = Catalogue::read(DOCUMENT.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        loaded.catalogue
    }

    /// **One entry per map.** A host layer that is a catalogue entry's map
    /// by another route stands for it: the entry is not listed again, and
    /// the host's layer says what the entry says the map shows. Every other
    /// entry is listed, saying what it shows where the catalogue says it.
    #[test]
    fn a_map_is_listed_once_saying_what_it_shows() {
        let host = vec![
            ImageryChoice::new("aerial", "Aerial", 2, "a").same_map_as("example.open"),
            ImageryChoice::new("mine", "Mine", 7, "b"),
        ];
        let listed = listed(host, &catalogue(), &Provided::everything());
        let titles: Vec<String> = listed.iter().map(ImageryChoice::listed_title).collect();
        assert_eq!(
            titles,
            [
                "Aerial · aerial photograph",
                "Mine",
                "Keyed aerial (not for commercial use)",
                "National grid",
            ]
        );
        assert_eq!(listed[0].asset, 2, "the host's layer stands");
        let keys: Vec<&str> = listed.iter().map(|l| l.key.as_str()).collect();
        assert!(!keys.contains(&"example.open"), "{keys:?}");
    }

    /// **A host layer of the asset a catalogue entry reads is that entry's
    /// map**, whether or not the host says so: a configuration file's
    /// layer of the account's asset 2 and the built-in entry reading asset
    /// 2 through the connector are one map, listed once, saying what it
    /// shows and who publishes it.
    #[test]
    fn a_host_layer_of_an_entrys_asset_stands_for_it() {
        let document = r#"
schema_version = 1

[[source]]
id = "ion.aerial"
name = "Connector aerial"
kind = "imagery"
depicts = "aerial-photograph"
provider = "Aerial publisher"
reader = "connector"
connector = "cesium-ion"
asset = 2
licence = "LicenseRef-provider-terms"
attribution = "Aerial publisher"
permissions = { may_store = "no", may_derive = "no", may_mix_with_others = "unknown", may_use_commercially = "unknown", may_prefetch = "no" }
credential = { name = "EXAMPLE_TOKEN" }

[[source]]
id = "ion.road"
name = "Connector road"
kind = "map"
depicts = "road-map"
provider = "Aerial publisher"
reader = "connector"
connector = "cesium-ion"
asset = 4
licence = "LicenseRef-provider-terms"
attribution = "Aerial publisher"
permissions = { may_store = "no", may_derive = "no", may_mix_with_others = "unknown", may_use_commercially = "unknown", may_prefetch = "no" }
credential = { name = "EXAMPLE_TOKEN" }
"#;
        let loaded = Catalogue::read(document.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let host = vec![
            ImageryChoice::new("photo", "Photo", 2, "a"),
            ImageryChoice::new("far", "Far", -1, "b"),
        ];
        let listed = listed(host, &loaded.catalogue, &Provided::everything());
        let keys: Vec<&str> = listed.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, ["photo", "far", "ion.road"]);
        assert_eq!(listed[0].depicts.as_deref(), Some("aerial photograph"));
        assert_eq!(listed[0].provider.as_deref(), Some("Aerial publisher"));
        assert_eq!(listed[2].provider.as_deref(), Some("Aerial publisher"));
    }

    /// Raster entries are listed; one whose credential is missing is greyed
    /// with the name it needs, one on a projected grid with its reason, and
    /// one whose terms forbid commercial use says so.
    #[test]
    fn entries_are_listed_greyed_with_what_they_lack() {
        let layers = layers(
            &catalogue(),
            &Provided {
                named: &|_| false,
                host: HostToken::Provided,
            },
        );
        let listed: Vec<(&str, Option<&str>)> = layers
            .iter()
            .map(|l| (l.name.as_str(), l.note.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [
                ("Open aerial", None),
                (
                    "Keyed aerial (not for commercial use)",
                    Some("needs EXAMPLE_KEY")
                ),
                (
                    "National grid",
                    Some("not yet drawable: projected tile matrix set (EPSG:2154)")
                ),
            ]
        );
        let provided = layers_with_key();
        assert_eq!(provided[1].note, None);
        assert_eq!(provided[0].attribution, "(c) Open aerial");
    }

    fn layers_with_key() -> Vec<ImageryChoice> {
        layers(
            &catalogue(),
            &Provided {
                named: &|name| name == "EXAMPLE_KEY",
                host: HostToken::Provided,
            },
        )
    }

    /// Every entry has a number of its own, the same in every revision,
    /// below every number a command line or a page gives.
    /// **Every survey the catalogue names is laid over the terrain once the
    /// surveys are on**: one whose datum has a model (the world geoid here)
    /// is drawable, one whose datum has no grid is not, nor is a terrain
    /// that is no survey.
    #[test]
    fn every_drawable_survey_is_laid_over_the_terrain() {
        let survey = |id: &str, datum: &str| {
            format!(
                "[[source]]\nid = \"{id}\"\nname = \"{id}\"\nkind = \"terrain\"\nreader = \"wms\"\n\
                 url = \"https://m.example.org/wms\"\nservice_version = \"1.3.0\"\nlayers = \"dtm\"\n\
                 format = \"image/x-bil;bits=32\"\ncrs = 4326\nvertical_datum = \"{datum}\"\n\
                 elevation_encoding = \"float32\"\nelevation_no_data = -9999.0\n\
                 bbox = [1.0, 43.0, 2.0, 44.0]\nzoom = [12, 19]\nlicence = \"CC0-1.0\"\nattribution = \"x\"\n"
            )
        };
        let text = format!(
            "schema_version = 1\n{}{}[[source]]\nid = \"example.world\"\nname = \"World\"\n\
             kind = \"terrain\"\nreader = \"quantized-mesh\"\nurl = \"https://t.example.org/layer.json\"\n\
             vertical_datum = \"ellipsoid\"\nlicence = \"CC0-1.0\"\nattribution = \"x\"\n",
            survey("example.geoid", "EPSG:5773"),
            survey("example.gridless", "EPSG:5720"),
        );
        let loaded = Catalogue::read(text.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let geoid = TerrainChoice {
            asset: asset_of("example.geoid"),
            cache: "survey-example.geoid".into(),
        };
        let laid =
            |chosen: SurveyTerrain| surveys(&loaded.catalogue, &Provided::everything(), &chosen);
        assert_eq!(laid(SurveyTerrain::Automatic), std::slice::from_ref(&geoid));
        assert!(
            laid(SurveyTerrain::Off).is_empty(),
            "and none at all while the LiDAR menu is off"
        );
        // Chosen by id: that one, and nothing the choice does not name.
        assert_eq!(
            laid(SurveyTerrain::Chosen(vec!["example.geoid".to_owned()])),
            [geoid]
        );
        assert!(
            laid(SurveyTerrain::Chosen(vec!["example.gridless".to_owned()])).is_empty(),
            "one that cannot be drawn is not laid, chosen or not"
        );
        assert!(
            laid(SurveyTerrain::Chosen(vec!["example.world".to_owned()])).is_empty(),
            "a terrain that is no survey is never laid as one"
        );
    }

    /// **The LiDAR menu lists every survey the catalogue holds**, chosen or
    /// not: what each is, where it reaches, and — greyed, with the
    /// credential named — the ones that cannot be chosen. In the
    /// catalogue's order here; the menu puts them in the imagery menu's
    /// (`crate::embed::survey_menu_order`, exercised in `crate::menu`).
    #[test]
    fn the_survey_listing_says_what_each_is_and_greys_what_needs_a_credential() {
        let survey = |id: &str, name: &str, provider: &str, spacing: &str, key: &str| {
            format!(
                "[[source]]\nid = \"{id}\"\nname = \"{name}\"\nprovider = \"{provider}\"\n\
                 kind = \"terrain\"\nreader = \"wms\"\nurl = \"https://m.example.org/wms\"\n\
                 service_version = \"1.3.0\"\nlayers = \"dtm\"\nformat = \"image/x-bil;bits=32\"\n\
                 crs = 4326\nvertical_datum = \"ellipsoid\"\nelevation_encoding = \"float32\"\n\
                 elevation_no_data = -9999.0\ntile_steps = {{ steps = 152, sample_spacing_m = {spacing} }}\n\
                 bbox = [-5.0, 41.0, 10.0, 51.0]\nzoom = [12, 19]\nlicence = \"CC0-1.0\"\n\
                 attribution = \"(c) {provider}\"\n{key}"
            )
        };
        let text = format!(
            "schema_version = 1\n{}{}{}",
            survey("b.fine", "Fine", "Zeta", "0.5", ""),
            survey(
                "a.keyed",
                "Keyed",
                "Alpha",
                "1.0",
                // A credential is named in a table, as the schema has it
                // and as the built-in catalogue writes it: a bare string
                // is refused, and a refused entry is not listed at all.
                "credential = { name = \"EXAMPLE_KEY\" }\n"
            ),
            survey("c.coarse", "Coarse", "Zeta", "2.0", ""),
        );
        let loaded = Catalogue::read(text.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let listed = survey_listing(
            &loaded.catalogue,
            &Provided {
                named: &|_| false,
                host: HostToken::Provided,
            },
        );
        let ids: Vec<&str> = listed.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["b.fine", "a.keyed", "c.coarse"], "the catalogue's");
        let ordered: Vec<&str> = crate::embed::survey_menu_order(&listed)
            .into_iter()
            .map(|i| listed[i].id.as_str())
            .collect();
        assert_eq!(
            ordered,
            ["a.keyed", "b.fine", "c.coarse"],
            "by provider, then by what it is, then by name"
        );
        assert_eq!(
            listed[1].note.as_deref(),
            Some("needs EXAMPLE_KEY"),
            "greyed, with the credential it waits for"
        );
        assert!(!listed[1].can_be_chosen());
        assert!(listed[0].can_be_chosen() && listed[2].can_be_chosen());
        assert_eq!(
            listed[0].listed_title(),
            "Fine · LiDAR terrain, 0.5 m · 41–51°N 5°W–10°E",
            "what it is and where it reaches, beside its name"
        );
        assert_eq!(
            listed[2].listed_title(),
            "Coarse · LiDAR terrain, 2 m · 41–51°N 5°W–10°E"
        );
        assert_eq!(
            listed[0].terrain,
            TerrainChoice {
                asset: asset_of("b.fine"),
                cache: "survey-b.fine".into(),
            },
            "the terrain it is laid as when it is chosen"
        );
    }

    /// **A survey's declared grid survives the wrappers.**
    ///
    /// The declaration is what the graphics budget counts a tile at before
    /// it lands and what the quadtree prices its geometric error from
    /// (`tuile_terrain::TerrainTree::with_grid`). It reaches neither if a
    /// wrapper on the way forgets to forward the question — and `Datumed`,
    /// which every survey with a vertical datum goes through, forgot: the
    /// whole chain answered `None` for a relevé declaring 152 steps a side,
    /// so the budget counted its meshes at a grid it does not use and the
    /// tree refined them a level and more too far.
    ///
    /// Answered from the declaration and never from the datum's model, so
    /// that the answer is the same before and after the model lands.
    #[test]
    fn a_surveys_declared_grid_survives_its_wrappers() {
        use tuile_core::fetch::{FetchError, TileFetcher};

        /// Nothing is fetched here: the answer comes from the declaration,
        /// which is the point of the test.
        struct NoFetches;

        #[async_trait::async_trait]
        impl TileFetcher for NoFetches {
            async fn fetch(&self, url: &url::Url) -> Result<bytes::Bytes, FetchError> {
                Err(FetchError::NotFound(url.clone()))
            }
        }

        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        let declaring: Vec<&Source> = built_in
            .sources()
            .iter()
            .filter(|s| is_survey(s) && s.tile_steps.is_some())
            .collect();
        assert!(
            !declaring.is_empty(),
            "a built-in survey declares its grid, or this test proves nothing"
        );
        let mut finest = 0;
        for entry in declaring {
            let steps = entry.tile_steps.clone().expect("declared");
            let datumed = Datumed {
                simplify: tuile_terrain::Simplification::default(),
                entry: (*entry).clone(),
                fetcher: Arc::new(NoFetches),
                grids: Arc::new(NoFetches),
                raised: tokio::sync::OnceCell::new(),
            };
            let source: Arc<dyn TerrainSource> = Arc::new(datumed);
            for level in 10..=20 {
                let coord = tuile_terrain::TileCoord::new(level, 0, 0);
                assert_eq!(
                    source.vertices_per_side(coord),
                    Some(steps.vertices_per_side(level)),
                    "{} at level {level}",
                    entry.id
                );
            }
            finest = finest.max(
                source
                    .vertices_per_side(tuile_terrain::TileCoord::new(18, 0, 0))
                    .expect("declared"),
            );
        }
        // And at least one of them is finer than the reader's default, or
        // the forwarding above would cost nothing to get wrong: the LiDAR
        // relevé lays 152 steps where the default is 76, which is four
        // times the triangles a tile. (Another declares only a sample
        // spacing, and is answered coarser than the default at fine levels
        // — the same law, the other way.)
        assert!(
            finest > 77,
            "nothing declares a grid finer than the default"
        );
    }

    /// **The survey terrain the viewer ships with is off until a person
    /// turns it on.** The built-in catalogue names national surveys — a
    /// metre a sample, read one box at a time from services that refuse a
    /// flood — and a session nobody asked lays none of them over the
    /// terrain, so none is resolved and none is asked for a tile.
    #[test]
    fn the_built_in_surveys_are_laid_only_once_they_are_turned_on() {
        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        assert!(
            built_in.sources().iter().any(is_survey),
            "the built-in catalogue names survey terrain"
        );
        let laid = surveys(
            &built_in,
            &Provided::everything(),
            &SurveyTerrain::default(),
        );
        assert!(
            laid.is_empty(),
            "no survey is laid over the terrain until a person chooses one: {laid:?}"
        );
        let automatic = surveys(
            &built_in,
            &Provided::everything(),
            &SurveyTerrain::Automatic,
        );
        assert!(
            !automatic.is_empty(),
            "and automatic lays the catalogue's surveys"
        );
        // Every one of them is in the menu, so a person can pick it.
        let listed = survey_listing(&built_in, &Provided::everything());
        let drawable: Vec<_> = listed.iter().filter(|s| s.can_be_chosen()).collect();
        assert_eq!(drawable.len(), automatic.len());
        for survey in drawable {
            assert!(
                automatic.contains(&survey.terrain),
                "{} is listed as drawable but never laid",
                survey.id
            );
        }
    }

    #[test]
    fn an_entry_is_asked_for_by_a_number_of_its_own() {
        let a = asset_of("example.open");
        assert_eq!(a, asset_of("example.open"));
        assert_ne!(a, asset_of("example.keyed"));
        assert!(a <= CATALOGUE_ASSETS);
    }

    /// A layer that keeps to a box or starts deep is drawn over what is
    /// under it; one that covers the world is drawn alone.
    #[test]
    fn a_partial_layer_is_drawn_over_the_ground_under_it() {
        let c = catalogue();
        assert!(!covers_part(c.get("example.open").unwrap()));
        let text = DOCUMENT.replacen(
            "crs = 3857\nlicence = \"CC-BY-4.0\"",
            "crs = 3857\nzoom = [6, 19]\nlicence = \"CC-BY-4.0\"",
            1,
        );
        let floored = Catalogue::read(text.as_bytes()).unwrap().catalogue;
        assert!(covers_part(floored.get("example.open").unwrap()));
    }
}
