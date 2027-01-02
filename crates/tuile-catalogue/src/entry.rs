// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One source of the catalogue: the schema, field by field, and its
//! validation.
//!
//! | Field | Meaning |
//! |---|---|
//! | `id` | stable identifier, `[a-z0-9][a-z0-9._-]*`, at most 128 characters |
//! | `name` | what a person reads |
//! | `kind` | `imagery`, `map`, `overlay` (drawn above a base), `terrain`, `tileset` (3D Tiles) |
//! | `collection` | the group it is listed under (STAC `collection`) |
//! | `depicts` | a raster layer: what its pictures show — `aerial-photograph`, `satellite-image`, `road-map`, `topographic-map`, `shaded-relief`, `night-lights`, `labels` — for a menu to say beside its name |
//! | `provider` | who publishes the source — `IGN`, `Microsoft Bing` — the first level a menu orders its entries by |
//! | `description` | text for a reader (STAC `description`) |
//! | `fallback` | a raster layer: the id of the source drawn where it has nothing, shallower than its first level or outside its box; the host's base layer when absent |
//! | `content` | a tileset: its 3D Tiles content formats (`b3dm`, `i3dm`, `pnts`, `cmpt`, `glb`, `gltf`), so a host lists one it cannot draw as not yet drawable |
//! | `in_account` | an `asset-service` or `connector` entry: `false` when the asset is not yet added to the account the credential belongs to |
//! | `[source.date]` | the vintages it serves, how one is asked for (`asked_by`: `param`, `layers`, `time`) and the pick rule: see [`crate::date`] |
//! | `footprints` | a raster layer: the id of its capture footprints |
//! | `template`, `axis_order`, `url`, `date_property`, `resolution_property` | a `footprints` source's: a `feature-service` request with one `{bbox}` (`axis_order`: `east-north`, default, or `north-east`), or a `geojson` document's `url`; the feature properties holding the capture date and the ground sample distance in metres |
//! | `reader` | how it is read, by level (see the crate): `tile-template`, `tilejson`, `wms`, `quantized-mesh`, `3d-tiles`; `asset-service`; `connector` |
//! | `body` | the body it lies on: `earth` (the default), `moon`, `mars` |
//! | `template`, `level_format`, `subdomains`, `params`, `crs`, `tile_size` | a tile template's, see [`tuile_contracts::template`]; `level_format` is `decimal` or `zero-padded-N`; `crs` 3857 or 4326, never assumed; `tile_size` 256 unless said |
//! | `url`, `layers`, `styles`, `format`, `service_version`, `transparent` | a map service's (`wms`): its address, the layers and styles asked for, the image format, `1.1.1` or `1.3.0`, a transparent background (an overlay's); with `crs` (3857 or 4326) and `tile_size` |
//! | `url` | the document a `tilejson`, `quantized-mesh` (`layer.json`) or `3d-tiles` (`tileset.json`) reader starts from; a `tilejson` entry may give `tile_size` for a document that does not |
//! | `asset` | the asset service's number for the asset |
//! | `connector`, `options` | a connector's name and its options, text |
//! | `elevation_encoding` | a terrain read from image tiles (`tile-template`, `tilejson`): `terrarium` or `terrain-rgb`, how a pixel's colour is a height; a terrain read from a map service (`wms`): `float32`, its heights drawn as little-endian 32-bit floats (`format = "image/x-bil;bits=32"`, `crs = 4326`), a survey's |
//! | `url`, `coverage`, `format`, `service_version`, `axis_labels`, `scale_axis_labels`, `crs` | a coverage service's (`wcs`, a terrain's heights): its address, the coverage asked for, the GeoTIFF's name on that server, `1.0.0` or `2.0.1`; for 2.0.1 the labels it cuts the box on and sizes it by, latitude's then longitude's (`["Lat", "Long"]` unless said; sized by the same unless said); `crs`, the projected system a coverage cut only on its own grid is asked on (EPSG:4326 unless said; its axes then labelled northing's then easting's); with `elevation_encoding = "geotiff"` |
//! | `template`, `crs`, `square_size`, `url` | a survey's files named by their square (`file-grid`, a terrain's heights): the template of a file's address with its square's south-west corner in kilometres, `{e}` and `{n}` (or metres, `{e_m}` and `{n_m}`), and `{year}` for a survey flown over years; the grid's EPSG code; the side of a square in metres; for `{year}`, the address of the document listing the files, by name or by whole link (the latest of each square read); with `elevation_encoding = "geotiff"`: files GeoTIFF, zipped or not, or text of places and heights, told apart by their bytes |
//! | `url`, `asset_suffix`, `crs` | a STAC collection's (`stac`, a terrain's heights as files on a projected grid): its `items` endpoint, how the key of the GeoTIFF read ends, the grid's EPSG code (2056, 3035 and 25828 to 25838 read); with `elevation_encoding = "geotiff"` |
//! | `elevation_no_data` | a `float32` terrain's: the value it draws where it has no height, a hole the relief under it fills |
//! | `elevation_scale` | a survey's (`float32`, `geotiff`): the metres one unit of its samples is, `0.01` for a survey answering centimetres (1 unless said); its no-data value is the sample's own |
//! | `tile_steps` | a terrain made from height grids (read from image tiles, or a survey's map service, coverage service or files): the steps along a tile's side, a number for every level or `{ steps, levels = [{ from, to, steps }], sample_spacing_m }` — by level range, and no vertex finer than the survey's sample spacing ([`tuile_contracts::tile_steps`]); 76 where unstated. A quantized-mesh terrain's tiles have their own vertices and are never resampled: refused there |
//! | `vertical_datum` | a terrain's: `ellipsoid` (WGS 84 ellipsoidal heights) or `EPSG:<code>` of a vertical reference; required, never guessed |
//! | `vertical_grid` | a terrain above `EPSG:<code>` other than EGM96's 5773: where its datum's grid of offsets is and how it is laid out — `url`, `columns`, `rows`, `bbox` (the first and last samples' edges, degrees), `no_data`; little-endian `f32`, row 0 to the north ([`tuile_geoid::OffsetGridSource`]); fetched by the host at run time ([`Source::vertical_model`]) |
//! | `zoom`, `bbox` | the levels served, `[min, max]`; the area covered, `[west, south, east, north]` in degrees (west past east crosses the antimeridian) |
//! | `licence`, `attribution` | SPDX identifier where one exists; the credit kept on screen |
//! | `permissions` | `may_store` (kept beyond the response's own cache headers: on disk, offline, in bulk), `may_derive`, `may_mix_with_others`, `may_use_commercially`, `may_prefetch` (asked a little ahead of the view, held in memory and on the GPU for the session, within the budget): `yes`, `no` or `unknown` (the default) |
//! | `credential` | `name` of the secret the host resolves, and the `header` it goes in (`Authorization` by default) or, for a source that takes its key in no header, the `query` parameter added at the request; never a value |
//! | `docs` | the provider's documentation |
//! | `accuracy` | `gsd` (m), `positional` and `vertical` (`measure`: `rmse`, `ce90`/`le90`, `std-dev`; `value_m`), `surface` (`dtm`, `dsm`), `processing:level`, `processing:lineage`, and `documented_by` |
//! | `capture` | `datetime`, or `start_datetime` and `end_datetime`; `grain` (`tile`, `scene`, `flight-footprint`, `region`, `vintage`, `none`); `eo:cloud_cover` (%), `view:sun_azimuth`, `view:sun_elevation` (degrees); and `documented_by` |
//! | `revision`, `retired_at`, `store` | a server's: kept, not interpreted |
//!
//! The names of the description follow the standards that have them: STAC
//! common metadata (`gsd`, `datetime`, `start_datetime`, `end_datetime`) and
//! its `eo`, `view` and `processing` extensions; the accuracy measures after
//! ISO 19157.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::date::{read_date, Asked, DateDimension};
use tuile_contracts::fetch::TileFetcher;
use tuile_contracts::raster::{template_tiling, LevelFormat, TileTemplate, TilingScheme};
use tuile_contracts::template::AxisOrder;
use tuile_contracts::tile_steps::TileSteps;
use tuile_contracts::wcs::{AxisLabels, GetCoverage, WcsVersion};
use tuile_contracts::wms::{GetMap, WmsVersion, FLOAT_GRID_FORMAT};
use url::Url;

use crate::raw::{RawAccuracy, RawCapture, RawMeasure, RawPermissions, RawSource, RawVerticalGrid};
use crate::time::{parse_instant, parse_period, Period};
use tuile_geoid::{
    GridFetchError, GridFetcher, OffsetGridSource, VerticalModel, VerticalReference, EGM96_EPSG,
};

/// What a source gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Pictures of the ground: a base layer.
    Imagery,
    /// A drawn map: a base layer.
    Map,
    /// Drawn above a base layer: labels, slopes, boundaries.
    Overlay,
    /// The ground's relief.
    Terrain,
    /// 3D Tiles.
    Tileset,
    /// Polygons each with the day the pixels inside it were captured:
    /// never drawn, asked at a point ([`crate::footprints`]).
    Footprints,
}

impl Kind {
    fn read(text: &str) -> Result<Self, String> {
        Ok(match text {
            "imagery" => Self::Imagery,
            "map" => Self::Map,
            "overlay" => Self::Overlay,
            "terrain" => Self::Terrain,
            "tileset" => Self::Tileset,
            "footprints" => Self::Footprints,
            _ => {
                return Err(format!(
                    "{text:?} is not a kind: imagery, map, overlay, terrain, tileset or footprints"
                ))
            }
        })
    }

    /// Whether it is draped on the ground as pictures.
    pub fn is_raster(self) -> bool {
        matches!(self, Self::Imagery | Self::Map | Self::Overlay)
    }
}

/// What a raster layer's pictures show: the nature of the map, for a
/// person choosing among layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depicts {
    /// Photographs taken from aircraft, orthorectified.
    AerialPhotograph,
    /// Images taken from orbit, or a mosaic of them.
    SatelliteImage,
    /// A drawn map of roads, places and land use.
    RoadMap,
    /// A drawn map of the relief, the land and what stands on it: a
    /// national survey's, typically.
    TopographicMap,
    /// The relief drawn as light and shade, with or without land cover.
    ShadedRelief,
    /// The lights of the night side, seen from orbit.
    NightLights,
    /// Names and roads alone, drawn over another layer.
    Labels,
}

impl Depicts {
    /// Every value, in the order a menu would group them.
    pub const ALL: [Self; 7] = [
        Self::AerialPhotograph,
        Self::SatelliteImage,
        Self::RoadMap,
        Self::TopographicMap,
        Self::ShadedRelief,
        Self::NightLights,
        Self::Labels,
    ];

    /// The word a document writes.
    pub fn word(self) -> &'static str {
        match self {
            Self::AerialPhotograph => "aerial-photograph",
            Self::SatelliteImage => "satellite-image",
            Self::RoadMap => "road-map",
            Self::TopographicMap => "topographic-map",
            Self::ShadedRelief => "shaded-relief",
            Self::NightLights => "night-lights",
            Self::Labels => "labels",
        }
    }

    /// What a person reads: lower case, to stand beside a name.
    pub fn words(self) -> &'static str {
        match self {
            Self::AerialPhotograph => "aerial photograph",
            Self::SatelliteImage => "satellite image",
            Self::RoadMap => "road map",
            Self::TopographicMap => "topographic map",
            Self::ShadedRelief => "shaded relief",
            Self::NightLights => "night lights",
            Self::Labels => "labels",
        }
    }

    fn read(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.word() == text)
    }
}

/// The body a source lies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Body {
    #[default]
    Earth,
    Moon,
    Mars,
}

/// How a source is read: its level, see the crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Generic,
    AssetService,
    Connector,
}

/// The reader a source names, with what it needs.
#[derive(Debug, Clone, PartialEq)]
pub enum Reader {
    /// A tile URL template.
    TileTemplate(TemplateReader),
    /// Tiles described by a TileJSON document
    /// ([`tuile_contracts::tilejson`]): the template, levels and bounds are the
    /// document's; `tile_size` stands where it gives none.
    TileJson { url: Url, tile_size: u32 },
    /// A map service's `GetMap`, asked tile by tile ([`tuile_contracts::wms`]).
    Wms(GetMap),
    /// A coverage service's `GetCoverage`, asked box by box for a survey's
    /// heights ([`tuile_contracts::wcs`]).
    Wcs(GetCoverage),
    /// Files of heights on a projected grid, one a square, listed by a STAC
    /// collection: its `items` endpoint, how the key of the asset read ends
    /// (one resolution's GeoTIFF), the grid's EPSG code.
    Stac {
        items: Url,
        asset_suffix: String,
        crs: u32,
    },
    /// Files of heights on a projected grid, one a square, named by a
    /// template of the square's south-west corner in kilometres (`{e}`,
    /// `{n}`) — and `{year}`, the files then those the index document at
    /// `index` lists, the latest of each square.
    FileGrid {
        template: String,
        crs: u32,
        square_m: f64,
        index: Option<Url>,
    },
    /// Capture footprints: polygons with a capture date, as GeoJSON.
    Footprints(FootprintsReader),
    /// Quantized-mesh terrain from its `layer.json`.
    QuantizedMesh { url: Url },
    /// 3D Tiles from its `tileset.json`.
    Tiles3d { url: Url },
    /// An asset of the asset service, by its number.
    AssetService { asset: i64 },
    /// A connector of its own, by name, with its options.
    Connector {
        name: String,
        options: BTreeMap<String, String>,
    },
}

impl Reader {
    /// Its level.
    pub fn level(&self) -> Level {
        match self {
            Self::TileTemplate(_)
            | Self::TileJson { .. }
            | Self::Wms(_)
            | Self::Wcs(_)
            | Self::Stac { .. }
            | Self::FileGrid { .. }
            | Self::Footprints(_)
            | Self::QuantizedMesh { .. }
            | Self::Tiles3d { .. } => Level::Generic,
            Self::AssetService { .. } => Level::AssetService,
            Self::Connector { .. } => Level::Connector,
        }
    }
}

/// Where capture footprints are read.
#[derive(Debug, Clone, PartialEq)]
pub enum FootprintsAt {
    /// A feature service asked for the features in a box: its request with
    /// one `{bbox}`, written west, south, east, north in degrees, or south,
    /// west, north, east as `axes` says.
    Service { template: String, axes: AxisOrder },
    /// One GeoJSON document, read whole.
    File(Url),
}

/// A footprints source's reader: where, and which feature properties hold
/// the capture date and the ground sample distance.
#[derive(Debug, Clone, PartialEq)]
pub struct FootprintsReader {
    pub at: FootprintsAt,
    pub date_property: String,
    pub resolution_property: Option<String>,
}

/// The grid a template's tiles are cut on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grid {
    /// EPSG:3857.
    WebMercator,
    /// EPSG:4326, two root tiles.
    Geographic,
    /// A projected tile matrix set of another system, by its EPSG code:
    /// read into the catalogue, not drawn ([`Need::ProjectedGrid`]).
    Projected(u32),
}

/// A tile template, filled in, and the grid it is cut on.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateReader {
    pub template: TileTemplate,
    pub grid: Grid,
    pub tile_size: u32,
}

impl TemplateReader {
    /// The grid, as deep and as shallow as `coverage` says it is served;
    /// `None` for a projected grid, which no engine grid holds.
    pub fn tiling(&self, coverage: &Coverage) -> Option<TilingScheme> {
        let geographic = match self.grid {
            Grid::WebMercator => false,
            Grid::Geographic => true,
            Grid::Projected(_) => return None,
        };
        let scheme = template_tiling(geographic, None).with_tile_size(self.tile_size);
        Some(match coverage.zoom {
            Some((min, max)) => scheme.with_levels(min, max),
            None => scheme,
        })
    }
}

/// What drawing a source asks of the host beyond the readers and grids
/// every host has: a host compares it with what it holds, and lists a source
/// whose need it lacks as not yet drawable, with this as the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// Tiles on a projected tile matrix set.
    ProjectedGrid(u32),
    /// A body other than the Earth.
    Body(Body),
    /// A 3D Tiles content format (`b3dm`, `i3dm`, `pnts`, `cmpt`, `glb`).
    Content(String),
    /// Heights above a vertical reference other than the ellipsoid.
    VerticalDatum(u32),
    /// The asset added to the account its credential belongs to.
    AddedToAccount,
}

impl std::fmt::Display for Need {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProjectedGrid(code) => write!(f, "projected tile matrix set (EPSG:{code})"),
            Self::Body(body) => write!(f, "a body other than the Earth ({body:?})"),
            Self::Content(format) => write!(f, "3D Tiles content {format}"),
            Self::VerticalDatum(code) => write!(f, "heights above EPSG:{code}, not the ellipsoid"),
            Self::AddedToAccount => f.write_str("not added to the account"),
        }
    }
}

/// The 3D Tiles content formats an entry may declare.
const CONTENT_FORMATS: [&str; 6] = ["b3dm", "i3dm", "pnts", "cmpt", "glb", "gltf"];

/// How a terrain read from image tiles encodes a height in a pixel's
/// colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationEncoding {
    /// `R·256 + G + B/256 − 32768` metres.
    Terrarium,
    /// `−10000 + (R·65536 + G·256 + B) · 0.1` metres.
    TerrainRgb,
    /// Metres as little-endian 32-bit floats, drawn by a map service for
    /// any box asked: a survey's grid of heights.
    Float32,
    /// Metres as a GeoTIFF's samples, answered by a coverage service for
    /// any box asked: a survey's grid of heights.
    GeoTiff,
}

/// What a terrain's heights are measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalDatum {
    /// The WGS 84 ellipsoid.
    Ellipsoid,
    /// A vertical reference by its EPSG code: a geoid, say.
    Epsg(u32),
}

/// Where and how deep a source is served.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Coverage {
    pub zoom: Option<(u32, u32)>,
    pub bbox: Option<Bbox>,
}

/// An area in degrees. `west` past `east` crosses the antimeridian.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bbox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Bbox {
    /// Whether the point (`lon`, `lat`), degrees, is inside.
    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        let across = if self.west <= self.east {
            (self.west..=self.east).contains(&lon)
        } else {
            lon >= self.west || lon <= self.east
        };
        across && (self.south..=self.north).contains(&lat)
    }
}

/// What a licence permits, as the catalogue states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Permission {
    Yes,
    No,
    #[default]
    Unknown,
}

/// The permissions a host acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Permissions {
    /// Its tiles may be kept beyond what each response's own cache headers
    /// allow: a store on disk, a download for offline use, a bulk copy.
    /// `No` keeps a tile no longer than its response says.
    pub may_store: Permission,
    /// A derived product may be made: a mosaic, a recolouring.
    pub may_derive: Permission,
    /// It may be drawn with other sources' pictures on the same view.
    pub may_mix_with_others: Permission,
    /// It may be used commercially; `No` for an evaluation or a trial.
    pub may_use_commercially: Permission,
    /// Its tiles may be asked for a little ahead of need: the look-ahead
    /// around the view and where it is going, held in memory and on the GPU
    /// for the running session, within the graphics budget — never a bulk
    /// download, which [`Permissions::may_store`] governs. `No` loads a
    /// tile only when it is drawn.
    pub may_prefetch: Permission,
}

/// A credential, by the name of the secret the host resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialName {
    pub name: String,
    /// How it travels with each request.
    pub carried: Carried,
}

/// How a credential travels with each request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Carried {
    /// In the header of this name: the default, and the one to prefer.
    Header(String),
    /// As the query parameter of this name, added at the request: for a
    /// source that takes its key in no header.
    Query(String),
}

/// An accuracy measure, after ISO 19157.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    Rmse,
    /// Circular (planimetric) or linear (vertical) error at 90 %.
    Ce90,
    Le90,
    StdDev,
}

/// A documented accuracy.
#[derive(Debug, Clone, PartialEq)]
pub struct Accuracy {
    pub gsd_m: Option<f64>,
    pub positional: Option<(Measure, f64)>,
    pub vertical: Option<(Measure, f64)>,
    /// `dtm` or `dsm`, as written.
    pub surface: Option<String>,
    pub processing_level: Option<String>,
    pub processing_lineage: Option<String>,
    pub documented_by: Url,
}

/// The grain at which a capture date is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grain {
    Tile,
    Scene,
    FlightFootprint,
    Region,
    Vintage,
    None,
}

/// A documented capture.
#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub when: Option<Period>,
    pub grain: Grain,
    pub cloud_cover: Option<f64>,
    /// The sun's azimuth and elevation at capture, degrees: where the
    /// shadows baked into the picture fall.
    pub sun: Option<(f64, f64)>,
    pub documented_by: Url,
}

/// A source of the catalogue: see the module.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub body: Body,
    /// The group it is listed under (STAC `collection`).
    pub collection: Option<String>,
    /// A raster layer: what its pictures show.
    pub depicts: Option<Depicts>,
    /// Who publishes it, as a person reads it: what a menu orders its
    /// entries by first.
    pub provider: Option<String>,
    /// What a reader should know of it, as text (STAC `description`).
    pub description: Option<String>,
    /// The source drawn where this one has nothing: shallower than its
    /// first level, outside its box. By id; the host's base layer when
    /// none is named.
    pub fallback: Option<String>,
    /// A raster layer: the id of its capture footprints, a source of kind
    /// `footprints` that answers, at a point, when the pixels there were
    /// captured.
    pub footprints: Option<String>,
    /// A tileset's 3D Tiles content formats, as declared.
    pub content: Vec<String>,
    /// An asset-service entry: whether the asset is added to the account
    /// the credential belongs to. True unless said.
    pub in_account: bool,
    pub reader: Reader,
    pub vertical_datum: Option<VerticalDatum>,
    /// A terrain above a national or regional datum: its grid of offsets.
    pub vertical_grid: Option<OffsetGridSource>,
    /// A terrain read from image tiles: how their colours are heights.
    pub elevation_encoding: Option<ElevationEncoding>,
    /// What a `float32` terrain draws where it has no height.
    pub elevation_no_data: Option<f32>,
    /// The metres one unit of a survey's samples is (1 unless said).
    pub elevation_scale: Option<f32>,
    /// A terrain made from height grids: the steps along a tile's side, by
    /// level, as declared; `None` where the entry says nothing, and the
    /// reader's default applies.
    pub tile_steps: Option<TileSteps>,
    pub coverage: Coverage,
    pub licence: String,
    pub attribution: String,
    pub permissions: Permissions,
    pub credential: Option<CredentialName>,
    pub docs: Option<Url>,
    pub accuracy: Option<Accuracy>,
    pub capture: Option<Capture>,
    /// The vintages it serves and how one is asked for
    /// ([`crate::date`]).
    pub date: Option<DateDimension>,
    /// A server's: its revision of the entry, when it was withdrawn, how it
    /// holds the tiles. Kept as given.
    pub revision: Option<String>,
    pub retired_at: Option<f64>,
    pub store: Option<serde_json::Value>,
}

/// Why an entry was refused: the field at fault, if one is, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub field: Option<String>,
    pub reason: String,
}

impl Fault {
    pub(crate) fn at(field: &str, reason: impl Into<String>) -> Self {
        Self {
            field: Some(field.to_owned()),
            reason: reason.into(),
        }
    }
}

/// The names a credential is carried under in a URL: refused in a template
/// or its parameters, where a secret would be written in the file and in
/// every log line that prints a URL.
const SECRET_NAMES: [&str; 8] = [
    "token",
    "key",
    "apikey",
    "api_key",
    "access_token",
    "accesstoken",
    "signature",
    "sig",
];

impl Source {
    /// The entry `raw`, checked: see the module.
    pub(crate) fn read(raw: RawSource) -> Result<Self, Fault> {
        check_id(&raw.id)?;
        if raw.name.trim().is_empty() {
            return Err(Fault::at("name", "a source has a name"));
        }
        let kind = Kind::read(&raw.kind).map_err(|e| Fault::at("kind", e))?;
        let body = read_body(raw.body.as_deref())?;
        let reader = read_reader(&raw)?;
        let date = raw
            .date
            .as_ref()
            .map(|d| {
                let words = match &reader {
                    Reader::TileTemplate(t) => t.template.param_names(),
                    _ => Vec::new(),
                };
                read_date(d, |w| words.contains(&w), matches!(reader, Reader::Wms(_)))
            })
            .transpose()?;
        let content = read_content(kind, raw.content.clone())?;
        if raw.in_account.is_some() && reader.level() == Level::Generic {
            return Err(Fault::at(
                "in_account",
                "only an asset of an asset service or a connector is added to an account",
            ));
        }
        if let Some(footprints) = &raw.footprints {
            check_id(footprints).map_err(|f| Fault::at("footprints", f.reason))?;
            if !kind.is_raster() {
                return Err(Fault::at(
                    "footprints",
                    "a raster layer names its capture footprints",
                ));
            }
        }
        if let Some(fallback) = &raw.fallback {
            check_id(fallback).map_err(|f| Fault::at("fallback", f.reason))?;
            if *fallback == raw.id || !kind.is_raster() {
                return Err(Fault::at(
                    "fallback",
                    "a raster layer falls back on another source",
                ));
            }
        }
        let elevation_encoding = read_encoding(kind, &reader, raw.elevation_encoding.as_deref())?;
        check_kind_and_reader(kind, &reader, elevation_encoding.is_some())?;
        let surveyed = matches!(
            elevation_encoding,
            Some(ElevationEncoding::Float32 | ElevationEncoding::GeoTiff)
        );
        if raw.elevation_no_data.is_some() && !surveyed {
            return Err(Fault::at(
                "elevation_no_data",
                "only a survey's terrain (float32, geotiff) has a no-data value",
            ));
        }
        match raw.elevation_scale {
            Some(_) if !surveyed => {
                return Err(Fault::at(
                    "elevation_scale",
                    "only a survey's terrain (float32, geotiff) has a scale",
                ))
            }
            Some(s) if !(s.is_finite() && s > 0.0) => {
                return Err(Fault::at(
                    "elevation_scale",
                    "a scale is a positive number of metres",
                ))
            }
            _ => {}
        }
        let tile_steps = read_tile_steps(kind, &reader, raw.tile_steps.clone())?;
        let vertical_datum = read_datum(kind, raw.vertical_datum.as_deref())?;
        let vertical_grid = raw
            .vertical_grid
            .map(|g| read_vertical_grid(vertical_datum, g))
            .transpose()?;
        if raw.attribution.trim().is_empty() {
            return Err(Fault::at("attribution", "a source credits its owner"));
        }
        if raw.licence.trim().is_empty() {
            return Err(Fault::at("licence", "a source names its licence"));
        }
        Ok(Self {
            id: raw.id,
            name: raw.name,
            kind,
            body,
            collection: raw.collection.filter(|c| !c.trim().is_empty()),
            depicts: read_depicts(kind, raw.depicts.as_deref())?,
            provider: raw
                .provider
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty()),
            description: raw.description.filter(|d| !d.trim().is_empty()),
            fallback: raw.fallback,
            footprints: raw.footprints,
            content,
            in_account: raw.in_account.unwrap_or(true),
            reader,
            vertical_datum,
            vertical_grid,
            elevation_encoding,
            elevation_no_data: raw.elevation_no_data,
            elevation_scale: raw.elevation_scale,
            tile_steps,
            coverage: read_coverage(raw.zoom, raw.bbox)?,
            licence: raw.licence,
            attribution: raw.attribution,
            permissions: read_permissions(raw.permissions)?,
            credential: read_credential(raw.credential)?,
            docs: raw.docs.as_deref().map(|d| url_at("docs", d)).transpose()?,
            accuracy: raw.accuracy.map(read_accuracy).transpose()?,
            capture: raw.capture.map(read_capture).transpose()?,
            date,
            revision: raw.revision,
            retired_at: raw
                .retired_at
                .as_deref()
                .map(|t| parse_instant(t).map_err(|e| Fault::at("retired_at", e)))
                .transpose()?,
            store: raw.store,
        })
    }

    /// The level of its reader.
    pub fn level(&self) -> Level {
        self.reader.level()
    }

    /// Its reader asking for vintage `index` of its date dimension; its
    /// reader as it is for a source with none, or an index past the last.
    pub fn reader_for(&self, index: usize) -> Reader {
        let (Some(date), mut reader) = (&self.date, self.reader.clone()) else {
            return self.reader.clone();
        };
        let Some(vintage) = date.vintages.get(index) else {
            return reader;
        };
        match (&date.asked, &mut reader) {
            (Asked::Param(name), Reader::TileTemplate(t)) => {
                t.template = t.template.clone().with_param(name, &vintage.value);
            }
            (Asked::Layers, Reader::Wms(get)) => get.layers.clone_from(&vintage.value),
            (Asked::Time, Reader::Wms(get)) => get.time = Some(vintage.value.clone()),
            _ => {}
        }
        reader
    }

    /// The asset number it is read by, at the asset service or through a
    /// connector; `None` for a generic reader's source.
    pub fn asset(&self) -> Option<i64> {
        match &self.reader {
            Reader::AssetService { asset } => Some(*asset),
            Reader::Connector { options, .. } => options.get("asset")?.parse().ok(),
            _ => None,
        }
    }

    /// What drawing it asks beyond the readers and grids every host has
    /// ([`Need`]): empty for a source any host draws.
    pub fn needs(&self) -> Vec<Need> {
        let mut needs = Vec::new();
        if let Reader::TileTemplate(TemplateReader {
            grid: Grid::Projected(code),
            ..
        }) = self.reader
        {
            needs.push(Need::ProjectedGrid(code));
        }
        let projected = match &self.reader {
            Reader::Stac { crs, .. } | Reader::FileGrid { crs, .. } => Some(*crs),
            Reader::Wcs(get) => get.crs,
            _ => None,
        };
        if let Some(crs) = projected {
            if !PROJECTED_GRIDS_READ.contains(&crs) {
                needs.push(Need::ProjectedGrid(crs));
            }
        }
        if self.body != Body::Earth {
            needs.push(Need::Body(self.body));
        }
        needs.extend(self.content.iter().cloned().map(Need::Content));
        if let Some(VerticalDatum::Epsg(code)) = self.vertical_datum {
            needs.push(Need::VerticalDatum(code));
        }
        if !self.in_account {
            needs.push(Need::AddedToAccount);
        }
        needs
    }

    /// Whether its heights are already above the WGS 84 ellipsoid, as an
    /// engine that converts nothing places them: yes for a terrain whose
    /// entry says `ellipsoid`, and the sentence that says why not otherwise.
    /// Never guessed: a terrain states its datum ([`Self::vertical_datum`]).
    /// A host that converts heights reads [`Self::vertical_reference`]
    /// instead, and makes the conversion with [`Self::vertical_model`].
    pub fn ellipsoidal_heights(&self) -> Result<(), String> {
        match self.vertical_datum {
            Some(VerticalDatum::Ellipsoid) => Ok(()),
            Some(VerticalDatum::Epsg(code)) => Err(format!(
                "{}: its heights are above EPSG:{code}, not the WGS 84 ellipsoid; they are \
                 placed only once converted (its vertical model)",
                self.id
            )),
            None => Err(format!("{}: not a terrain", self.id)),
        }
    }

    /// What its heights are measured from, as a model can be made of it:
    /// the ellipsoid, the EGM96 geoid (EPSG:5773, no download), or another
    /// datum by the grid its entry gives (`vertical_grid`). The sentence
    /// that says why not for a datum given with no grid, or a source that
    /// is not a terrain.
    pub fn vertical_reference(&self) -> Result<VerticalReference, String> {
        match (self.vertical_datum, &self.vertical_grid) {
            (Some(VerticalDatum::Ellipsoid), _) => Ok(VerticalReference::Ellipsoid),
            (Some(VerticalDatum::Epsg(EGM96_EPSG)), _) => Ok(VerticalReference::Egm96),
            (Some(VerticalDatum::Epsg(epsg)), Some(source)) => Ok(VerticalReference::Grid {
                epsg,
                source: source.clone(),
            }),
            (Some(VerticalDatum::Epsg(code)), None) => Err(format!(
                "{}: its heights are above EPSG:{code}, and its entry gives no grid of that \
                 datum (vertical_grid)",
                self.id
            )),
            (None, _) => Err(format!("{}: not a terrain", self.id)),
        }
    }

    /// The model that makes its heights ellipsoidal, the datum's grid, if
    /// it has one, fetched now through the host's `fetcher` — where the
    /// host keeps its cache.
    pub async fn vertical_model<F: TileFetcher + ?Sized>(
        &self,
        fetcher: Arc<F>,
    ) -> Result<VerticalModel, String> {
        let reference = self.vertical_reference()?;
        VerticalModel::new(&reference, &GridThrough(fetcher))
            .await
            .map_err(|e| format!("{}: {e}", self.id))
    }
}

/// Any [`TileFetcher`] as the [`GridFetcher`] a vertical model fetches its
/// grid through.
pub struct GridThrough<F: ?Sized>(pub Arc<F>);

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl<F: TileFetcher + ?Sized> GridFetcher for GridThrough<F> {
    async fn fetch_grid(&self, url: &Url) -> Result<bytes::Bytes, GridFetchError> {
        // The error's words withhold every query value (`FetchError`).
        self.0
            .fetch(url)
            .await
            .map_err(|e| GridFetchError(e.to_string()))
    }
}

/// A terrain's `vertical_grid`: only above a datum EGM96 is not, which the
/// grid is of; its layout checked here, its bytes when it is fetched.
fn read_vertical_grid(
    datum: Option<VerticalDatum>,
    raw: RawVerticalGrid,
) -> Result<OffsetGridSource, Fault> {
    match datum {
        Some(VerticalDatum::Epsg(code)) if code != EGM96_EPSG => {}
        _ => {
            return Err(Fault::at(
                "vertical_grid",
                "a grid of offsets is given for a terrain above EPSG:<code>, other than EGM96's \
                 5773, which needs none",
            ))
        }
    }
    let [west, south, east, north] = raw.bbox;
    let source = OffsetGridSource {
        url: url_at("vertical_grid.url", &raw.url)?,
        columns: raw.columns,
        rows: raw.rows,
        west,
        south,
        east,
        north,
        no_data: raw.no_data,
    };
    source
        .check()
        .map_err(|e| Fault::at("vertical_grid", e.to_string()))?;
    Ok(source)
}

fn check_id(id: &str) -> Result<(), Fault> {
    let well_formed = !id.is_empty()
        && id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if well_formed {
        Ok(())
    } else {
        Err(Fault::at(
            "id",
            format!("{id:?} is not an id: [a-z0-9][a-z0-9._-]*, at most 128"),
        ))
    }
}

/// What a raster layer shows, where it says: a word of [`Depicts`], and
/// only on a raster layer.
fn read_depicts(kind: Kind, text: Option<&str>) -> Result<Option<Depicts>, Fault> {
    let Some(text) = text else {
        return Ok(None);
    };
    if !kind.is_raster() {
        return Err(Fault::at("depicts", "only a raster layer depicts"));
    }
    let words: Vec<&str> = Depicts::ALL.iter().map(|d| d.word()).collect();
    Depicts::read(text).map(Some).ok_or_else(|| {
        Fault::at(
            "depicts",
            format!("{text:?} is not what a map depicts: {}", words.join(", ")),
        )
    })
}

fn read_body(text: Option<&str>) -> Result<Body, Fault> {
    Ok(match text {
        None | Some("earth") => Body::Earth,
        Some("moon") => Body::Moon,
        Some("mars") => Body::Mars,
        Some(other) => {
            return Err(Fault::at(
                "body",
                format!("{other:?} is not a body: earth, moon or mars"),
            ))
        }
    })
}

/// The fields a reader reads; any other reader's field given is refused.
fn fields_given(raw: &RawSource) -> Vec<&'static str> {
    [
        ("template", raw.template.is_some()),
        ("level_format", raw.level_format.is_some()),
        ("subdomains", raw.subdomains.is_some()),
        ("params", raw.params.is_some()),
        ("crs", raw.crs.is_some()),
        ("tile_size", raw.tile_size.is_some()),
        ("url", raw.url.is_some()),
        ("layers", raw.layers.is_some()),
        ("coverage", raw.coverage.is_some()),
        ("axis_labels", raw.axis_labels.is_some()),
        ("scale_axis_labels", raw.scale_axis_labels.is_some()),
        ("asset_suffix", raw.asset_suffix.is_some()),
        ("square_size", raw.square_size.is_some()),
        ("styles", raw.styles.is_some()),
        ("format", raw.format.is_some()),
        ("service_version", raw.service_version.is_some()),
        ("transparent", raw.transparent.is_some()),
        ("axis_order", raw.axis_order.is_some()),
        ("date_property", raw.date_property.is_some()),
        ("resolution_property", raw.resolution_property.is_some()),
        ("asset", raw.asset.is_some()),
        ("connector", raw.connector.is_some()),
        ("options", raw.options.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, given)| given.then_some(name))
    .collect()
}

const TEMPLATE_FIELDS: [&str; 6] = [
    "template",
    "level_format",
    "subdomains",
    "params",
    "crs",
    "tile_size",
];
const WMS_FIELDS: [&str; 8] = [
    "url",
    "layers",
    "styles",
    "format",
    "service_version",
    "transparent",
    "crs",
    "tile_size",
];
const GENERIC_FIELDS: [&str; 17] = [
    "template",
    "level_format",
    "subdomains",
    "params",
    "crs",
    "tile_size",
    "url",
    "layers",
    "styles",
    "format",
    "service_version",
    "transparent",
    "coverage",
    "axis_labels",
    "scale_axis_labels",
    "asset_suffix",
    "square_size",
];

fn read_reader(raw: &RawSource) -> Result<Reader, Fault> {
    let given = fields_given(raw);
    let only = |allowed: &[&str]| -> Result<(), Fault> {
        match given.iter().find(|f| !allowed.contains(*f)) {
            Some(field) => Err(Fault::at(
                field,
                format!("the reader {:?} reads no {field}", raw.reader),
            )),
            None => Ok(()),
        }
    };
    // The order of preference: a generic reader's fields given to a level
    // below it say that the generic reader suffices.
    let generic_suffices = |level: &str| -> Result<(), Fault> {
        match given.iter().find(|f| GENERIC_FIELDS.contains(*f)) {
            Some(field) => Err(Fault::at(
                field,
                format!(
                    "a {level} is for what no generic reader expresses, and {field} is a \
                     generic reader's: read the source with it"
                ),
            )),
            None => Ok(()),
        }
    };
    match raw.reader.as_str() {
        "tile-template" => {
            only(&TEMPLATE_FIELDS)?;
            read_template(raw).map(Reader::TileTemplate)
        }
        "tilejson" => {
            only(&["url", "tile_size"])?;
            let text = raw.url.as_deref().ok_or_else(|| {
                Fault::at("url", "the reader starts from a TileJSON document's URL")
            })?;
            Ok(Reader::TileJson {
                url: url_at("url", text)?,
                tile_size: read_tile_size(raw.tile_size)?,
            })
        }
        "wms" => {
            only(&WMS_FIELDS)?;
            read_wms(raw).map(Reader::Wms)
        }
        "wcs" => {
            only(&WCS_FIELDS)?;
            read_wcs(raw).map(Reader::Wcs)
        }
        "stac" => {
            only(&["url", "asset_suffix", "crs"])?;
            let text = raw
                .url
                .as_deref()
                .ok_or_else(|| Fault::at("url", "a STAC collection is read from its items"))?;
            let items = url_at("url", text)?;
            secret_free("url", query_names(text).iter())?;
            let asset_suffix = raw
                .asset_suffix
                .clone()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Fault::at("asset_suffix", "how the key of the file read ends: _2_2056_5728.tif")
                })?;
            let crs = raw
                .crs
                .ok_or_else(|| Fault::at("crs", "the grid the files lie on is stated, never assumed"))?;
            Ok(Reader::Stac {
                items,
                asset_suffix,
                crs,
            })
        }
        "file-grid" => {
            only(&["template", "crs", "square_size", "url"])?;
            read_file_grid(raw)
        }
        "feature-service" => {
            only(&["template", "axis_order", "date_property", "resolution_property"])?;
            read_footprints(raw, true).map(Reader::Footprints)
        }
        "geojson" => {
            only(&["url", "date_property", "resolution_property"])?;
            read_footprints(raw, false).map(Reader::Footprints)
        }
        "quantized-mesh" | "3d-tiles" => {
            only(&["url"])?;
            let text = raw
                .url
                .as_deref()
                .ok_or_else(|| Fault::at("url", "the reader starts from a URL"))?;
            let url = url_at("url", text)?;
            Ok(if raw.reader == "3d-tiles" {
                Reader::Tiles3d { url }
            } else {
                Reader::QuantizedMesh { url }
            })
        }
        "asset-service" => {
            generic_suffices("asset service")?;
            only(&["asset"])?;
            let asset = raw
                .asset
                .ok_or_else(|| Fault::at("asset", "the asset service is asked by number"))?;
            Ok(Reader::AssetService { asset })
        }
        "connector" => {
            generic_suffices("connector")?;
            only(&["connector", "options", "asset"])?;
            read_connector(raw)
        }
        other => Err(Fault::at(
            "reader",
            format!(
                "{other:?} is not a reader: tile-template, tilejson, wms, wcs, stac, file-grid, feature-service, geojson, quantized-mesh, 3d-tiles, \
                 asset-service or connector"
            ),
        )),
    }
}

fn read_file_grid(raw: &RawSource) -> Result<Reader, Fault> {
    let template = raw.template.clone().ok_or_else(|| {
        Fault::at(
            "template",
            "a survey's files are named by a template of their square: {e}, {n}",
        )
    })?;
    let probe = template
        .replace("{e}", "1")
        .replace("{n}", "2")
        .replace("{e_m}", "1000")
        .replace("{n_m}", "2000")
        .replace("{year}", "2020");
    let km = template.contains("{e}") && template.contains("{n}");
    let m = template.contains("{e_m}") && template.contains("{n_m}");
    if !(km || m) || probe.contains('{') || (m && template.contains("{year}")) {
        return Err(Fault::at(
            "template",
            "a file's name holds its square's corner, {e} and {n} in kilometres or {e_m} and \
             {n_m} in metres, and {year} at most (with kilometres)",
        ));
    }
    url_at("template", &probe)?;
    secret_free("template", query_names(&probe).iter())?;
    let crs = raw
        .crs
        .ok_or_else(|| Fault::at("crs", "the grid the files lie on is stated, never assumed"))?;
    let square_m = raw
        .square_size
        .filter(|s| s.is_finite() && *s >= 1.0)
        .ok_or_else(|| Fault::at("square_size", "the side of a file's square, metres"))?;
    let index = match (raw.url.as_deref(), template.contains("{year}")) {
        (Some(text), true) => {
            secret_free("url", query_names(text).iter())?;
            Some(url_at("url", text)?)
        }
        (None, true) => {
            return Err(Fault::at(
                "url",
                "a template naming {year} reads the files an index lists: its address",
            ))
        }
        (Some(_), false) => {
            return Err(Fault::at(
                "url",
                "an index is read only for a template naming {year}",
            ))
        }
        (None, false) => None,
    };
    Ok(Reader::FileGrid {
        template,
        crs,
        square_m,
        index,
    })
}

fn read_footprints(raw: &RawSource, service: bool) -> Result<FootprintsReader, Fault> {
    let at = if service {
        let template = raw.template.clone().ok_or_else(|| {
            Fault::at(
                "template",
                "a feature service is asked by a request with {bbox}",
            )
        })?;
        let words = template.matches("{bbox}").count();
        let probe = template.replace("{bbox}", "0,0,1,1");
        if words != 1 || probe.contains('{') {
            return Err(Fault::at(
                "template",
                "a feature service's request names {bbox} once and no other word",
            ));
        }
        url_at("template", &probe)?;
        secret_free("template", query_names(&probe).iter())?;
        let axes = match raw.axis_order.as_deref() {
            None | Some("east-north") => AxisOrder::EastNorth,
            Some("north-east") => AxisOrder::NorthEast,
            Some(other) => {
                return Err(Fault::at(
                    "axis_order",
                    format!("{other:?} is not east-north or north-east"),
                ))
            }
        };
        FootprintsAt::Service { template, axes }
    } else {
        let text = raw
            .url
            .as_deref()
            .ok_or_else(|| Fault::at("url", "a GeoJSON document is read at its address"))?;
        FootprintsAt::File(url_at("url", text)?)
    };
    let date_property = raw
        .date_property
        .clone()
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| {
            Fault::at(
                "date_property",
                "the feature property that holds the capture date is named",
            )
        })?;
    Ok(FootprintsReader {
        at,
        date_property,
        resolution_property: raw.resolution_property.clone(),
    })
}

/// The projected grids a STAC collection's files are read on: those the
/// terrain crate projects onto (`tuile_relief::projected::Projection`, in tuile-sources).
pub const PROJECTED_GRIDS_READ: [u32; 14] = [
    2056, 3035, 25828, 25829, 25830, 25831, 25832, 25833, 25834, 25835, 25836, 25837, 25838,
    // Not a projection: a coverage asked on the geographic grid.
    4326,
];

const WCS_FIELDS: [&str; 7] = [
    "url",
    "coverage",
    "format",
    "service_version",
    "axis_labels",
    "scale_axis_labels",
    "crs",
];

fn read_wcs(raw: &RawSource) -> Result<GetCoverage, Fault> {
    let text = raw
        .url
        .as_deref()
        .ok_or_else(|| Fault::at("url", "a coverage service is asked at its address"))?;
    let service = url_at("url", text)?;
    secret_free("url", query_names(text).iter())?;
    let version = raw.service_version.as_deref().unwrap_or_default();
    let version = WcsVersion::parse(version).ok_or_else(|| {
        Fault::at(
            "service_version",
            format!("{version:?} is not 1.0.0 or 2.0.1"),
        )
    })?;
    let coverage = raw
        .coverage
        .clone()
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| {
            Fault::at(
                "coverage",
                "a coverage service is asked for a coverage by name",
            )
        })?;
    let format = raw
        .format
        .clone()
        .filter(|f| !f.trim().is_empty())
        .ok_or_else(|| {
            Fault::at(
                "format",
                "the GeoTIFF's name on that server: image/tiff, GeoTIFF",
            )
        })?;
    let labels = |field: &str, given: &Option<[String; 2]>| -> Result<Option<AxisLabels>, Fault> {
        match given {
            None => Ok(None),
            Some(_) if version == WcsVersion::V1_0_0 => Err(Fault::at(
                field,
                "a 1.0.0 request names no axis: it asks a box and a size",
            )),
            Some([lat, long]) if lat.trim().is_empty() || long.trim().is_empty() => Err(Fault::at(
                field,
                "the latitude's and the longitude's labels, in that order",
            )),
            Some([lat, long]) => Ok(Some(AxisLabels {
                latitude: lat.clone(),
                longitude: long.clone(),
            })),
        }
    };
    let axes = labels("axis_labels", &raw.axis_labels)?.unwrap_or_default();
    let scale_axes =
        labels("scale_axis_labels", &raw.scale_axis_labels)?.unwrap_or_else(|| axes.clone());
    Ok(GetCoverage {
        service,
        version,
        coverage,
        format,
        axes,
        scale_axes,
        // A projected system the coverage is cut on; EPSG:4326 unless
        // said.
        crs: raw.crs.filter(|&code| code != 4326),
    })
}

fn read_wms(raw: &RawSource) -> Result<GetMap, Fault> {
    let text = raw
        .url
        .as_deref()
        .ok_or_else(|| Fault::at("url", "a map service is asked at its address"))?;
    let service = url_at("url", text)?;
    secret_free("url", query_names(text).iter())?;
    let version = raw.service_version.as_deref().unwrap_or_default();
    let version = WmsVersion::parse(version).ok_or_else(|| {
        Fault::at(
            "service_version",
            format!("{version:?} is not 1.1.1 or 1.3.0"),
        )
    })?;
    let layers = raw
        .layers
        .clone()
        .filter(|l| !l.trim().is_empty())
        .ok_or_else(|| Fault::at("layers", "a map service is asked for its layers by name"))?;
    let format = raw
        .format
        .clone()
        .filter(|f| f.starts_with("image/"))
        .ok_or_else(|| {
            Fault::at(
                "format",
                "the image format asked for: image/png, image/jpeg",
            )
        })?;
    Ok(GetMap {
        service,
        version,
        layers,
        styles: raw.styles.clone().unwrap_or_default(),
        format,
        transparent: raw.transparent.unwrap_or(false),
        geographic: read_grid(raw.crs)?,
        tile_size: read_tile_size(raw.tile_size)?,
        time: None,
    })
}

/// The grid a `crs` names: geographic for 4326, web-mercator for 3857;
/// never assumed.
fn read_grid(crs: Option<u32>) -> Result<bool, Fault> {
    match crs {
        Some(3857) => Ok(false),
        Some(4326) => Ok(true),
        Some(other) => Err(Fault::at(
            "crs",
            format!("EPSG:{other} is not a grid read here: 3857 or 4326"),
        )),
        None => Err(Fault::at(
            "crs",
            "the grid is stated, never assumed: 3857 or 4326",
        )),
    }
}

fn read_connector(raw: &RawSource) -> Result<Reader, Fault> {
    let name = raw
        .connector
        .clone()
        .ok_or_else(|| Fault::at("connector", "a connector is named"))?;
    let mut options = raw.options.clone().unwrap_or_default();
    if let Some(field) = options
        .keys()
        .find(|k| GENERIC_FIELDS.contains(&k.as_str()))
    {
        return Err(Fault::at(
            "options",
            format!("{field} is a generic reader's: read the source with it"),
        ));
    }
    if let Some(asset) = raw.asset {
        options.insert("asset".to_owned(), asset.to_string());
    }
    secret_free("options", options.keys())?;
    Ok(Reader::Connector { name, options })
}

fn read_template(raw: &RawSource) -> Result<TemplateReader, Fault> {
    let text = raw
        .template
        .as_deref()
        .ok_or_else(|| Fault::at("template", "a tile template is given"))?;
    let grid = match raw.crs {
        Some(3857) => Grid::WebMercator,
        Some(4326) => Grid::Geographic,
        Some(code) if code > 0 => Grid::Projected(code),
        _ => {
            return Err(Fault::at(
                "crs",
                "the grid is stated by its EPSG code, never assumed",
            ))
        }
    };
    let mut template = TileTemplate::parse(text)
        .with_level_format(read_level_format(raw.level_format.as_deref())?);
    if let Some(subdomains) = &raw.subdomains {
        template = template.with_subdomains(subdomains.iter().cloned());
    }
    let params = raw.params.clone().unwrap_or_default();
    secret_free("params", params.keys())?;
    for (name, value) in &params {
        template = template.with_param(name, value);
    }
    // A dated template's word is filled by the vintage chosen: checked here
    // with the first.
    if let Some(date) = &raw.date {
        if let (Some(name), Some(first)) = (&date.param, date.vintage.first()) {
            if params.contains_key(name) {
                return Err(Fault::at(
                    "params",
                    format!("{name} is the date's word: a vintage fills it"),
                ));
            }
            template = template.with_param(name, &first.value);
        }
    }
    secret_free("template", template.param_names().into_iter())?;
    secret_free("template", query_names(text).iter())?;
    template
        .check("the template")
        .map_err(|e| Fault::at("template", e))?;
    let tile_size = raw.tile_size.unwrap_or(256);
    if !(1..=4096).contains(&tile_size) {
        return Err(Fault::at(
            "tile_size",
            format!("{tile_size} pixels is not a tile size"),
        ));
    }
    Ok(TemplateReader {
        template,
        grid,
        tile_size,
    })
}

/// A tileset's declared content formats: each one of 3D Tiles'.
fn read_content(kind: Kind, given: Option<Vec<String>>) -> Result<Vec<String>, Fault> {
    let Some(formats) = given else {
        return Ok(Vec::new());
    };
    if kind != Kind::Tileset {
        return Err(Fault::at(
            "content",
            "only a tileset declares its content formats",
        ));
    }
    match formats
        .iter()
        .find(|f| !CONTENT_FORMATS.contains(&f.as_str()))
    {
        Some(other) => Err(Fault::at(
            "content",
            format!(
                "{other:?} is not a 3D Tiles content format: b3dm, i3dm, pnts, cmpt, glb, gltf"
            ),
        )),
        None => Ok(formats),
    }
}

/// A tile's size in pixels: 256 unless said.
fn read_tile_size(given: Option<u32>) -> Result<u32, Fault> {
    let tile_size = given.unwrap_or(256);
    if (1..=4096).contains(&tile_size) {
        Ok(tile_size)
    } else {
        Err(Fault::at(
            "tile_size",
            format!("{tile_size} pixels is not a tile size"),
        ))
    }
}

fn read_level_format(text: Option<&str>) -> Result<LevelFormat, Fault> {
    let bad = |t: &str| {
        Fault::at(
            "level_format",
            format!("{t:?} is not a level format: decimal or zero-padded-N"),
        )
    };
    match text {
        None | Some("decimal") => Ok(LevelFormat::Decimal),
        Some(t) => {
            let digits = t
                .strip_prefix("zero-padded-")
                .and_then(|d| d.parse::<u8>().ok())
                .filter(|d| (1..=9).contains(d))
                .ok_or_else(|| bad(t))?;
            Ok(LevelFormat::ZeroPadded { digits })
        }
    }
}

/// The names of a URL's query parameters, before any word is filled in.
fn query_names(text: &str) -> Vec<String> {
    let Some((_, query)) = text.split_once('?') else {
        return Vec::new();
    };
    query
        .split('&')
        .filter_map(|pair| pair.split('=').next())
        .map(str::to_owned)
        .collect()
}

fn secret_free<S: AsRef<str>>(field: &str, names: impl Iterator<Item = S>) -> Result<(), Fault> {
    for name in names {
        let lower = name.as_ref().to_ascii_lowercase();
        if SECRET_NAMES.contains(&lower.as_str()) {
            return Err(Fault::at(
                field,
                format!(
                    "{:?} carries a credential: a catalogue names it in [credential] and the host \
                     adds it at the request, never in the written URL",
                    name.as_ref()
                ),
            ));
        }
    }
    Ok(())
}

fn read_encoding(
    kind: Kind,
    reader: &Reader,
    text: Option<&str>,
) -> Result<Option<ElevationEncoding>, Fault> {
    let from_images = matches!(reader, Reader::TileTemplate(_) | Reader::TileJson { .. });
    let from_service = matches!(reader, Reader::Wms(_));
    if let Reader::Wcs(_) | Reader::Stac { .. } | Reader::FileGrid { .. } = reader {
        return match text {
            Some("geotiff") if kind == Kind::Terrain => Ok(Some(ElevationEncoding::GeoTiff)),
            _ => Err(Fault::at(
                "elevation_encoding",
                "a coverage service or a STAC collection is read for a terrain's heights: geotiff",
            )),
        };
    }
    match text {
        None if kind == Kind::Terrain && from_images => Err(Fault::at(
            "elevation_encoding",
            "a terrain read from image tiles says how a colour is a height: terrarium or terrain-rgb",
        )),
        None if kind == Kind::Terrain && from_service => Err(Fault::at(
            "elevation_encoding",
            "a terrain read from a map service says how it draws its heights: float32",
        )),
        None => Ok(None),
        Some(_) if !(kind == Kind::Terrain && (from_images || from_service)) => Err(Fault::at(
            "elevation_encoding",
            "only a terrain read from image tiles or a map service has an elevation encoding",
        )),
        Some("float32") => match reader {
            Reader::Wms(get) if get.geographic && get.format == FLOAT_GRID_FORMAT => {
                Ok(Some(ElevationEncoding::Float32))
            }
            Reader::Wms(_) => Err(Fault::at(
                "elevation_encoding",
                format!("a float32 terrain is asked as {FLOAT_GRID_FORMAT} on crs 4326"),
            )),
            _ => Err(Fault::at(
                "elevation_encoding",
                "float32 heights are read from a map service (wms)",
            )),
        },
        Some(_) if from_service => Err(Fault::at(
            "elevation_encoding",
            "a map service's heights are float32",
        )),
        Some("terrarium") => Ok(Some(ElevationEncoding::Terrarium)),
        Some("terrain-rgb") => Ok(Some(ElevationEncoding::TerrainRgb)),
        Some(other) => Err(Fault::at("elevation_encoding", format!("{other:?} is not terrarium or terrain-rgb"))),
    }
}

/// Whether a source of `kind` read by `reader` is a terrain whose tiles are
/// made from grids of heights: one read from image tiles. A quantized-mesh
/// terrain — read from its `layer.json`, the asset service's, a
/// connector's — has its own vertices.
fn made_from_grids(kind: Kind, reader: &Reader) -> bool {
    kind == Kind::Terrain
        && matches!(
            reader,
            Reader::TileTemplate(_)
                | Reader::TileJson { .. }
                | Reader::Wms(_)
                | Reader::Wcs(_)
                | Reader::Stac { .. }
                | Reader::FileGrid { .. }
        )
}

/// A terrain's `tile_steps`: only a terrain made from height grids
/// declares them, and the numbers make tiles ([`TileSteps::new`]).
fn read_tile_steps(
    kind: Kind,
    reader: &Reader,
    written: Option<serde_json::Value>,
) -> Result<Option<TileSteps>, Fault> {
    let Some(written) = written else {
        return Ok(None);
    };
    if !made_from_grids(kind, reader) {
        return Err(Fault::at(
            "tile_steps",
            "only a terrain made from height grids lays its own vertices: a quantized-mesh \
             terrain's tiles have theirs, and they are never resampled",
        ));
    }
    serde_json::from_value(written).map(Some).map_err(|e| {
        Fault::at(
            "tile_steps",
            format!(
                "{e}: a number of steps for every level, or {{ steps, levels = [{{ from, to, \
                 steps }}], sample_spacing_m }}"
            ),
        )
    })
}

fn check_kind_and_reader(kind: Kind, reader: &Reader, encoded: bool) -> Result<(), Fault> {
    let fits = match reader {
        Reader::TileTemplate(_) | Reader::TileJson { .. } => {
            kind.is_raster() || (kind == Kind::Terrain && encoded)
        }
        Reader::Wms(_) => kind.is_raster() || (kind == Kind::Terrain && encoded),
        Reader::Wcs(_) | Reader::Stac { .. } | Reader::FileGrid { .. } => {
            kind == Kind::Terrain && encoded
        }
        Reader::Footprints(_) => kind == Kind::Footprints,
        Reader::QuantizedMesh { .. } => kind == Kind::Terrain,
        Reader::Tiles3d { .. } => kind == Kind::Tileset,
        Reader::AssetService { .. } | Reader::Connector { .. } => true,
    };
    if fits {
        Ok(())
    } else {
        Err(Fault::at(
            "kind",
            format!("a {kind:?} source is not read by this reader"),
        ))
    }
}

fn read_datum(kind: Kind, text: Option<&str>) -> Result<Option<VerticalDatum>, Fault> {
    let datum = match text {
        None if kind == Kind::Terrain => {
            return Err(Fault::at(
                "vertical_datum",
                "a terrain states what its heights are measured from: ellipsoid or EPSG:<code>",
            ))
        }
        None => return Ok(None),
        Some(_) if kind != Kind::Terrain => {
            return Err(Fault::at(
                "vertical_datum",
                "only a terrain has a vertical datum",
            ))
        }
        Some("ellipsoid") => VerticalDatum::Ellipsoid,
        Some(t) => VerticalDatum::Epsg(
            t.strip_prefix("EPSG:")
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| {
                    Fault::at(
                        "vertical_datum",
                        format!("{t:?} is neither ellipsoid nor EPSG:<code>"),
                    )
                })?,
        ),
    };
    Ok(Some(datum))
}

fn read_coverage(zoom: Option<[u32; 2]>, bbox: Option<[f64; 4]>) -> Result<Coverage, Fault> {
    let zoom = match zoom {
        Some([min, max]) if min <= max && max <= TilingScheme::MAX_LEVEL => Some((min, max)),
        Some(z) => {
            return Err(Fault::at(
                "zoom",
                format!("{z:?} is not [min, max] within 0..=31"),
            ))
        }
        None => None,
    };
    let bbox = match bbox {
        Some([west, south, east, north]) => {
            let lon = |v: f64| (-180.0..=180.0).contains(&v);
            let lat = |v: f64| (-90.0..=90.0).contains(&v);
            if !(lon(west) && lon(east) && lat(south) && lat(north) && south < north) {
                return Err(Fault::at(
                    "bbox",
                    "[west, south, east, north] in degrees, south below north",
                ));
            }
            Some(Bbox {
                west,
                south,
                east,
                north,
            })
        }
        None => None,
    };
    Ok(Coverage { zoom, bbox })
}

fn read_permission(field: &str, text: Option<String>) -> Result<Permission, Fault> {
    Ok(match text.as_deref() {
        None | Some("unknown") => Permission::Unknown,
        Some("yes") => Permission::Yes,
        Some("no") => Permission::No,
        Some(other) => {
            return Err(Fault::at(
                field,
                format!("{other:?} is not yes, no or unknown"),
            ))
        }
    })
}

fn read_permissions(raw: Option<RawPermissions>) -> Result<Permissions, Fault> {
    let Some(raw) = raw else {
        return Ok(Permissions::default());
    };
    Ok(Permissions {
        may_store: read_permission("permissions.may_store", raw.may_store)?,
        may_derive: read_permission("permissions.may_derive", raw.may_derive)?,
        may_mix_with_others: read_permission(
            "permissions.may_mix_with_others",
            raw.may_mix_with_others,
        )?,
        may_use_commercially: read_permission(
            "permissions.may_use_commercially",
            raw.may_use_commercially,
        )?,
        may_prefetch: read_permission("permissions.may_prefetch", raw.may_prefetch)?,
    })
}

fn read_credential(
    raw: Option<crate::raw::RawCredential>,
) -> Result<Option<CredentialName>, Fault> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let name_ok = raw.name.starts_with(|c: char| c.is_ascii_uppercase())
        && raw
            .name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !name_ok {
        return Err(Fault::at(
            "credential.name",
            "a credential is the NAME of a secret, [A-Z][A-Z0-9_]*, which the host resolves",
        ));
    }
    let carried = match (raw.header, raw.query) {
        (Some(_), Some(_)) => {
            return Err(Fault::at(
                "credential.query",
                "a credential travels in a header or in the query, not both",
            ))
        }
        (None, Some(query)) => Carried::Query(name_of("credential.query", query)?),
        (header, None) => Carried::Header(name_of(
            "credential.header",
            header.unwrap_or_else(|| "Authorization".to_owned()),
        )?),
    };
    Ok(Some(CredentialName {
        name: raw.name,
        carried,
    }))
}

/// `name`, if it is a header or parameter name: letters, digits, `-`, `_`.
fn name_of(field: &str, name: String) -> Result<String, Fault> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(name)
    } else {
        Err(Fault::at(
            field,
            format!("{name:?} is not a header or parameter name"),
        ))
    }
}

fn url_at(field: &str, text: &str) -> Result<Url, Fault> {
    Url::parse(text.trim()).map_err(|e| Fault::at(field, format!("{text:?} is not a URL: {e}")))
}

fn read_measure(field: &str, raw: RawMeasure) -> Result<(Measure, f64), Fault> {
    let measure = match raw.measure.as_str() {
        "rmse" => Measure::Rmse,
        "ce90" => Measure::Ce90,
        "le90" => Measure::Le90,
        "std-dev" => Measure::StdDev,
        other => {
            return Err(Fault::at(
                field,
                format!("{other:?} is not rmse, ce90, le90 or std-dev"),
            ))
        }
    };
    if !(raw.value_m.is_finite() && raw.value_m >= 0.0) {
        return Err(Fault::at(field, "value_m is a distance in metres"));
    }
    Ok((measure, raw.value_m))
}

fn read_accuracy(raw: RawAccuracy) -> Result<Accuracy, Fault> {
    if raw.gsd.is_some_and(|g| !(g.is_finite() && g > 0.0)) {
        return Err(Fault::at(
            "accuracy.gsd",
            "a ground sample distance is a positive number of metres",
        ));
    }
    Ok(Accuracy {
        gsd_m: raw.gsd,
        positional: raw
            .positional
            .map(|m| read_measure("accuracy.positional", m))
            .transpose()?,
        vertical: raw
            .vertical
            .map(|m| read_measure("accuracy.vertical", m))
            .transpose()?,
        surface: raw.surface,
        processing_level: raw.processing_level,
        processing_lineage: raw.processing_lineage,
        documented_by: url_at("accuracy.documented_by", &raw.documented_by)?,
    })
}

fn read_capture(raw: RawCapture) -> Result<Capture, Fault> {
    let period = |field: &str, t: &str| parse_period(t).map_err(|e| Fault::at(field, e));
    let when = match (&raw.datetime, &raw.start_datetime, &raw.end_datetime) {
        (Some(t), None, None) => Some(period("capture.datetime", t)?),
        (None, Some(s), Some(e)) => Some(Period {
            start: period("capture.start_datetime", s)?.start,
            end: period("capture.end_datetime", e)?.end,
        }),
        (None, None, None) => None,
        _ => {
            return Err(Fault::at(
                "capture.datetime",
                "a capture is a datetime, or a start_datetime with an end_datetime",
            ))
        }
    };
    let grain = match raw.grain.as_str() {
        "tile" => Grain::Tile,
        "scene" => Grain::Scene,
        "flight-footprint" => Grain::FlightFootprint,
        "region" => Grain::Region,
        "vintage" => Grain::Vintage,
        "none" => Grain::None,
        other => {
            return Err(Fault::at(
                "capture.grain",
                format!("{other:?} is not a grain"),
            ))
        }
    };
    if raw.cloud_cover.is_some_and(|c| !(0.0..=100.0).contains(&c)) {
        return Err(Fault::at(
            "capture.eo:cloud_cover",
            "a percentage, 0 to 100",
        ));
    }
    let sun = match (raw.sun_azimuth, raw.sun_elevation) {
        (Some(a), Some(e)) => Some((a, e)),
        (None, None) => None,
        _ => {
            return Err(Fault::at(
                "capture.view:sun_azimuth",
                "the sun at capture is its azimuth and its elevation, both",
            ))
        }
    };
    Ok(Capture {
        when,
        grain,
        cloud_cover: raw.cloud_cover,
        sun,
        documented_by: url_at("capture.documented_by", &raw.documented_by)?,
    })
}
