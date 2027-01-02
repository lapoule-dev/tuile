// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A catalogue's entries as a globe's sources: the relief under the camera
//! and the pictures draped on it, read straight from the services the
//! catalogue names.
//!
//! A catalogue ([`tuile_catalogue`]) lists sources as data. This crate
//! turns an entry into what a globe asks for — a [`Sources`] every host
//! shares, whatever draws it: the interactive viewers, the terminal, and
//! the film, which had none and so refused half the catalogue.
//!
//! An entry is asked for by an asset number of its own, negative and
//! derived from its id ([`asset_of`]), so that a switch, a store, a menu
//! and a pack treat it as any layer; [`CatalogueSources`] answers those
//! numbers and hands every other to the host's own sources.
//!
//! **A layer that does not cover the world is drawn over what is under
//! it**: the entry's fallback, else the host's first layer, else the
//! catalogue's first imagery entry that covers the world
//! ([`tuile_core::stack::StackedImagery`]). Shallower than its first level
//! and outside its box, the ground under it shows — never a hole; with
//! nothing at all under it, the layer is refused by name. That is what
//! lets a national orthophotography be drawn at all: it covers one
//! country, and the world's imagery is what it climbs down to where it
//! stops.
//!
//! Terrain entries are answered the same way: a quantized mesh from its
//! `layer.json`, a relief read from elevation tiles, or a **survey** — a
//! region's heights drawn by a coverage service or read from a grid of
//! files, laid over the globe's terrain where it reaches.
//!
//! An entry read by a connector the host has ([`CONNECTORS`]) is answered
//! by that connector, asked for the entry's asset with the credential the
//! entry names: imagery, terrain or 3D Tiles alike. An entry naming any
//! other connector stays not yet drawable.
//!
//! Nothing here needs a server of ours: every entry is fetched from its
//! source's own endpoint, through the core's fetchers.
//!
//! A dated entry opens on its latest vintage here; choosing among them by
//! the scene's date is the host's.

use std::sync::Arc;

use tuile_catalogue::entry::{Carried, ElevationEncoding, Level, Reader};
use tuile_catalogue::{Catalogue, Kind, Source};
use tuile_core::fetch::{Credential, QueryCredential, TileFetcher};
use tuile_core::raster::{GeoRect, ImageryProvider, TemplateProvider};
use tuile_core::stack::{Layer, StackedImagery};
use tuile_core::tilejson::TileJson;
use tuile_planetary::{Credit, Sources, TilesetSource};
use tuile_terrain::{
    HttpTerrainSource, LayerJson, RgbEncoding, RgbTerrainSource, SurveyTerrainSource, TerrainSource,
};

/// The connectors this application has: an entry naming one of them is
/// read by it.
pub const CONNECTORS: &[&str] = &[tuile_cesium_ion::CONNECTOR];

/// The first of the asset numbers catalogue layers are given.
const CATALOGUE_ASSETS: i64 = -1_000_000;

/// The asset number of catalogue entry `id`: negative, below every number
/// the command line or a page gives, and the same in every revision of the
/// catalogue.
pub fn asset_of(id: &str) -> i64 {
    let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    CATALOGUE_ASSETS - (hash >> 24) as i64
}

/// The entry of `catalogue` asked for by the number `asset`
/// ([`asset_of`]), if it has one.
///
/// What a host needs to go back the other way: a pack, a log line or a
/// report holds the number, and the number alone names nothing a person
/// reads.
pub fn entry_of(catalogue: &Catalogue, asset: i64) -> Option<&Source> {
    catalogue
        .sources()
        .iter()
        .find(|source| asset_of(&source.id) == asset)
}

/// How an entry is listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    Drawable,
    /// Greyed: the credential of this name is not provided.
    NeedsCredential(String),
    /// Greyed: why it cannot be drawn yet.
    NotYetDrawable(String),
}

impl Listing {
    /// The note beside a greyed entry; `None` for a drawable one.
    pub fn note(&self) -> Option<String> {
        match self {
            Self::Drawable => None,
            Self::NeedsCredential(name) => Some(format!("needs {name}")),
            Self::NotYetDrawable(why) => Some(format!("not yet drawable: {why}")),
        }
    }
}

/// What the host provides, for an entry to be drawn.
pub struct Provided<'a> {
    /// Whether the credential of a name is provided.
    pub named: &'a dyn Fn(&str) -> bool,
    /// The host's own credential, the one the asset service answers to.
    pub host: HostToken,
}

impl Provided<'_> {
    /// Everything: what a session asks once an entry is chosen, its
    /// credentials then being looked up for real.
    pub fn everything() -> Provided<'static> {
        Provided {
            named: &|_| true,
            host: HostToken::Provided,
        }
    }
}

/// Whether the host has its own credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostToken {
    Provided,
    /// Missing: the name it is provided under.
    Missing(String),
}

/// How `source` is listed, given what is `provided`.
pub fn listing(source: &Source, provided: &Provided<'_>) -> Listing {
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
        return Listing::NotYetDrawable(why);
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
///
/// **Names what is missing.** A scene that asks for a source no
/// implementation answers for is refused here, at wiring, and refused by
/// name: a globe that quietly found nothing, or fell back to another
/// layer, is a black screen with no one to ask. Which connector is missing
/// and which ones this application has are both said, because the answer is
/// either to build with that connector or to correct the entry.
fn unread_connector(source: &Source) -> Option<String> {
    let Reader::Connector { name, .. } = &source.reader else {
        return None;
    };
    if !CONNECTORS.contains(&name.as_str()) {
        return Some(format!(
            "read by the connector {name:?}, which this application does not have (it has: {})",
            if CONNECTORS.is_empty() {
                "none".to_owned()
            } else {
                CONNECTORS.join(", ")
            }
        ));
    }
    source.credential.is_none().then(|| {
        format!(
            "the connector {name:?} reads an entry with a credential, and this entry names none"
        )
    })
}

/// Whether an entry is a survey: a region's relief drawn by a map service
/// as a grid of heights, laid over the globe's terrain where it reaches.
pub fn is_survey(source: &Source) -> bool {
    source.kind == Kind::Terrain
        && matches!(
            source.elevation_encoding,
            Some(ElevationEncoding::Float32 | ElevationEncoding::GeoTiff)
        )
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
    simplify: tuile_terrain::Simplification,
    raised: tokio::sync::OnceCell<SurveyTerrainSource>,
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

/// `entry`'s survey as a terrain source: its heights fetched by `fetcher`,
/// placed by the model of its datum, whose grid `grids` fetches on the first
/// tile asked.
pub fn datumed(
    entry: Source,
    fetcher: Arc<dyn TileFetcher>,
    grids: Arc<dyn TileFetcher>,
    simplify: tuile_terrain::Simplification,
) -> Arc<dyn TerrainSource> {
    Arc::new(Datumed {
        entry,
        fetcher,
        grids,
        simplify,
        raised: tokio::sync::OnceCell::new(),
    })
}

// As the trait itself is declared: a browser's futures are not `Send`.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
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

/// What a catalogue layer is fetched with: a fetcher carrying the
/// credential, when it needs one, under its header.
pub trait Fetchers: Send + Sync {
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
pub struct CatalogueSources {
    /// The host's sources, or why the host could not connect: that reason
    /// is what asking the host for anything answers.
    pub inner: Result<Arc<dyn Sources>, String>,
    pub catalogue: Catalogue,
    /// The host's first layer: what a layer that does not cover the world
    /// is drawn over when its entry names no fallback.
    pub base: Option<i64>,
    pub fetchers: Arc<dyn Fetchers>,
    /// How far a tile's mesh may depart from the grid its source samples
    /// ([`tuile_terrain::Simplification`]), handed to every grid source
    /// built here — a survey read box by box, and elevation tiles read as
    /// pictures. A quantized-mesh service's own mesh is already a network
    /// and nothing here touches it.
    pub simplify: tuile_terrain::Simplification,
}

impl CatalogueSources {
    fn inner(&self) -> Result<&Arc<dyn Sources>, String> {
        self.inner.as_ref().map_err(Clone::clone)
    }

    fn entry_of(&self, asset: i64) -> Option<&Source> {
        entry_of(&self.catalogue, asset)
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
        let survey = datumed(
            source.clone(),
            fetcher,
            self.fetchers.plain(),
            self.simplify,
        );
        Ok((layer, survey))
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

/// Whether the entry leaves part of the world to what is under it: it is
/// an overlay, it names a fallback, it keeps to a box, or it starts deeper
/// than level 0. One that does is drawn over what is under it
/// ([`Sources::imagery`]), never alone and never as a hole.
pub fn covers_part(source: &Source) -> bool {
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
