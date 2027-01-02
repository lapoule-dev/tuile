// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A survey's relief read from a map service's grid of heights, served as the
//! engine's terrain.
//!
//! The finest public reliefs — a national LiDAR survey's terrain model at a
//! metre or less a sample — are published by map services that draw heights
//! as well as pictures: asked for a box at a size, a `GetMap` answers the
//! heights at the pixels' centres, as 32-bit floats
//! (`image/x-bil;bits=32`, little-endian, row 0 the northernmost). No tile
//! pyramid has to exist: the box is the terrain tile's own.
//!
//! [`SurveyTerrainSource`] asks, for each geographic tile, for the box whose
//! pixel centres are the tile's vertices and the ring of neighbour vertices
//! around them, at the tile's vertex spacing, and builds the tile from those
//! samples through [`HeightfieldSource`]:
//!
//! - **Neighbours agree.** A vertex's place is a function of its level and
//!   its index in that level's global grid ([`HeightfieldSource`]); two tiles
//!   ask the service for the same places on their common edge, and are
//!   answered the same heights. No crack opens between two tiles of the
//!   survey.
//! - **A hole is never guessed.** A sample the service answers with its
//!   no-data value is a hole; a tile with a hole at
//!   one of its vertices is not served by the survey (`no such tile`). The
//!   relief under it — the world's, a coarser survey's — answers there, and
//!   the ground is never black.
//! - **The survey's own reach.** Tiles outside the footprint the survey says
//!   it may cover, shallower than its first level or deeper than its last,
//!   are not its.
//!
//! Heights are placed above the ellipsoid by the offset the host gives
//! ([`SurveyTerrainSource::above`]): a survey's heights are above its
//! country's levelling datum, whose surface the host knows (its catalogue
//! entry's vertical model). None given, they are read as the service draws
//! them.
//!
//! The terrain tiles made here go through the session's terrain pipeline like
//! any quantized-mesh tile, and the graphics budget counts their GPU memory
//! in the terrain class; the grids are read, made into tiles and dropped.

use std::sync::Arc;

use bytes::Bytes;
use tuile_core::fetch::{FetchError, Fetched, TileFetcher};
use tuile_core::wcs::GetCoverage;
use tuile_core::wms::GetMap;
use url::Url;

use crate::heightfield::{Grid, HeightfieldSource, Outside, Simplification, TileSteps};
use crate::layer::LayerJson;
use crate::projected::{ProjectedBox, Projection, TiledFiles};
use crate::source::{TerrainSource, TerrainSourceError};
use crate::tiling::{GeoRect, GeographicTilingScheme, TileCoord};

pub use tuile_core::wms::FLOAT_GRID_FORMAT;

/// Why a sampler has no heights for a box.
#[derive(Debug, Clone, PartialEq)]
pub enum Sampling {
    /// The source says it holds nothing there (a box refused as outside its
    /// coverage, a file it does not have): the relief under it answers.
    Absent(String),
    /// It could not be asked or read: the tile fails, the coarser ground
    /// stays drawn, and it is asked again.
    Failed(String),
}

/// **One survey's heights, at any grid of places**: the abstraction every
/// survey is read through, whatever publishes it.
///
/// A sampler is asked for `size × size` places spread edge to edge over a
/// box (degrees `west`, `south`, `east`, `north`, row 0 north) and answers
/// a sample at each — NaN where it has none, or the source's `no_data`
/// value, never mixed into a neighbour's height. What makes one survey differ
/// from another is composed, never written again:
///
/// - **the protocol** a box or a file is asked by — a map service
///   ([`GetMap`]), a coverage service ([`GetCoverage`]), files located on a
///   grid ([`crate::projected::FileLocator`]: a STAC collection, a template
///   of their squares) read whole or by parts ([`crate::ranged`]);
/// - **the grid** it is asked on — the geographic one, or a projected one
///   ([`Projection`]: UTM zones, the European LAEA grid, the Swiss grid),
///   each place then read where it falls;
/// - **the decoding** of what comes back (`heights_of`: a GeoTIFF of any
///   sample type, its part in a multipart answer, floats with or without a
///   validity mask; files zipped or not, GeoTIFF or XYZ text);
/// - and, around every sampler alike ([`SurveyTerrainSource`]), its no-data
///   value, the scale its heights are given at, the datum they are above,
///   its levels and the vertices of a tile.
///
/// A new survey is a catalogue entry, not a reader.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait HeightSampler: Send + Sync {
    async fn sample(
        &self,
        fetcher: &dyn TileFetcher,
        places: (f64, f64, f64, f64),
        size: usize,
        no_data: f32,
    ) -> Result<Vec<f32>, Sampling>;
}

/// A protocol that asks a service for a box of values at a size.
pub trait BoxProtocol: Send + Sync {
    /// The request for the box (`west`, `south`, `east`, `north`, in the
    /// units of the grid it is asked on) answered `width × height` values.
    fn box_url(&self, bbox: (f64, f64, f64, f64), width: u32, height: u32) -> Option<String>;
}

impl BoxProtocol for GetMap {
    fn box_url(&self, bbox: (f64, f64, f64, f64), width: u32, height: u32) -> Option<String> {
        GetMap::box_url(self, bbox, width, height)
    }
}

impl BoxProtocol for GetCoverage {
    fn box_url(&self, bbox: (f64, f64, f64, f64), width: u32, height: u32) -> Option<String> {
        Some(GetCoverage::box_url(self, bbox, width, height))
    }
}

/// A service asked for a box holding a tile's places: on the geographic
/// grid, the box whose pixel centres are the places themselves; on a
/// projected grid, the box holding their projections, each place then read
/// bilinearly where it falls ([`ProjectedBox`]).
pub struct BoxRequest {
    protocol: Arc<dyn BoxProtocol>,
    grid: Option<Projection>,
}

impl BoxRequest {
    /// A map service drawing heights as floats on the geographic grid; one
    /// on the web-mercator grid or in another format is refused in words.
    pub fn map(get: GetMap) -> Result<Self, String> {
        if !get.geographic {
            return Err("a survey's heights are asked on the geographic grid".into());
        }
        if get.format != FLOAT_GRID_FORMAT {
            return Err(format!(
                "a survey's heights are asked as {FLOAT_GRID_FORMAT}, not {}",
                get.format
            ));
        }
        Ok(Self {
            protocol: Arc::new(get),
            grid: None,
        })
    }

    /// A coverage service, on EPSG:4326 or on the projected grid its
    /// request names; a grid not read here is refused in words.
    pub fn coverage(get: GetCoverage) -> Result<Self, String> {
        let grid = match get.crs {
            Some(code) => Some(
                Projection::from_epsg(code)
                    .ok_or_else(|| format!("EPSG:{code} is not a grid read here"))?,
            ),
            None => None,
        };
        Ok(Self {
            protocol: Arc::new(get),
            grid,
        })
    }

    /// The answer to `text`: a box refused as wholly outside the coverage
    /// (400, 404) is absent.
    async fn fetched(fetcher: &dyn TileFetcher, text: &str) -> Result<Bytes, Sampling> {
        let url = Url::parse(text).map_err(|e| Sampling::Failed(format!("its request: {e}")))?;
        fetcher.fetch(&url).await.map_err(|e| match e {
            FetchError::NotFound(_)
            | FetchError::Status {
                status: 400 | 404, ..
            } => Sampling::Absent(e.to_string()),
            _ => Sampling::Failed(e.to_string()),
        })
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl HeightSampler for BoxRequest {
    async fn sample(
        &self,
        fetcher: &dyn TileFetcher,
        places: (f64, f64, f64, f64),
        size: usize,
        no_data: f32,
    ) -> Result<Vec<f32>, Sampling> {
        let failed = Sampling::Failed;
        match self.grid {
            None => {
                let (west, south, east, north) = places;
                let half_lon = (east - west) / (size - 1) as f64 / 2.0;
                let half_lat = (north - south) / (size - 1) as f64 / 2.0;
                let asked = (
                    west - half_lon,
                    south - half_lat,
                    east + half_lon,
                    north + half_lat,
                );
                let text = self
                    .protocol
                    .box_url(asked, size as u32, size as u32)
                    .ok_or_else(|| failed("a survey on the web-mercator grid".into()))?;
                let bytes = Self::fetched(fetcher, &text).await?;
                heights_of(&bytes, size, size).map_err(failed)
            }
            Some(projection) => {
                let ask = ProjectedBox::around(projection, places, size);
                let text = self
                    .protocol
                    .box_url(ask.bbox, ask.width, ask.height)
                    .ok_or_else(|| failed("a box this service cannot ask".into()))?;
                let bytes = Self::fetched(fetcher, &text).await?;
                let values =
                    heights_of(&bytes, ask.width as usize, ask.height as usize).map_err(failed)?;
                ask.sample(projection, values, places, size, no_data)
                    .map_err(failed)
            }
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl HeightSampler for TiledFiles {
    async fn sample(
        &self,
        fetcher: &dyn TileFetcher,
        places: (f64, f64, f64, f64),
        size: usize,
        no_data: f32,
    ) -> Result<Vec<f32>, Sampling> {
        let _ = no_data;
        TiledFiles::sample(self, fetcher, places, size)
            .await
            .map_err(Sampling::Failed)
    }
}

/// What a survey is read through: a sampler, or what one is made of.
pub trait IntoSampler {
    fn into_sampler(self) -> Result<Arc<dyn HeightSampler>, String>;
}

impl IntoSampler for Arc<dyn HeightSampler> {
    fn into_sampler(self) -> Result<Arc<dyn HeightSampler>, String> {
        Ok(self)
    }
}

impl IntoSampler for GetMap {
    fn into_sampler(self) -> Result<Arc<dyn HeightSampler>, String> {
        Ok(Arc::new(BoxRequest::map(self)?))
    }
}

impl IntoSampler for GetCoverage {
    fn into_sampler(self) -> Result<Arc<dyn HeightSampler>, String> {
        Ok(Arc::new(BoxRequest::coverage(self)?))
    }
}

impl IntoSampler for TiledFiles {
    fn into_sampler(self) -> Result<Arc<dyn HeightSampler>, String> {
        Ok(Arc::new(self))
    }
}

/// A survey's relief, its heights asked of its sampler tile by tile: see
/// the module.
pub struct SurveyTerrainSource {
    fetcher: Arc<dyn TileFetcher>,
    sampler: Arc<dyn HeightSampler>,
    no_data: f32,
    /// What a sample is multiplied by to be metres: 0.01 for a survey
    /// answering centimetres.
    scale: f32,
    footprint: GeoRect,
    levels: (u32, u32),
    offset: Option<Offset>,
    /// The steps along a terrain tile's side, by level: the entry's
    /// declaration, the default where it says nothing. The grid asked of
    /// the service is as many samples a side, and the ring around them.
    pub tile_steps: TileSteps,
    /// How far a tile's mesh may depart from the grid it is sampled from,
    /// handed to the [`HeightfieldSource`] that lays the tiles. A host sets
    /// it; the default states each tile at its own geometric error.
    pub simplify: Simplification,
}

/// The farthest from its datum a height of the ground lies, metres: the
/// deepest trench and the highest summit are within eleven kilometres. A
/// sample past it — a service's extreme float standing for no value, beside
/// the no-data value its entry states — is a hole.
pub const GROUND_REACH_M: f32 = 12_000.0;

/// The height of a survey's datum above the ellipsoid at a place (degrees),
/// metres.
pub type Offset = Arc<dyn Fn(f64, f64) -> f64 + Send + Sync>;

impl SurveyTerrainSource {
    /// The survey `sampler` reads ([`HeightSampler`], or what one is made
    /// of: a map service drawing floats on the geographic grid, a coverage
    /// service, files on a grid) where it may hold heights (`footprint`,
    /// radians), from the first to the last of `levels`, a sample equal to
    /// `no_data` a hole.
    pub fn new(
        fetcher: Arc<dyn TileFetcher>,
        sampler: impl IntoSampler,
        no_data: f32,
        footprint: GeoRect,
        levels: (u32, u32),
    ) -> Result<Self, String> {
        let sampler = sampler.into_sampler()?;
        if levels.0 > levels.1 {
            return Err(format!("levels {} to {} are none", levels.0, levels.1));
        }
        Ok(Self {
            fetcher,
            sampler,
            no_data,
            scale: 1.0,
            footprint,
            levels,
            offset: None,
            tile_steps: TileSteps::default(),
            simplify: Simplification::default(),
        })
    }

    /// The same survey with every height raised by `offset` at its place:
    /// its datum's height above the ellipsoid. A hole stays a hole.
    pub fn above(mut self, offset: Offset) -> Self {
        self.offset = Some(offset);
        self
    }

    /// The same survey, its samples `scale` metres each: 0.01 for one
    /// answering centimetres. The no-data value is the sample's own.
    #[must_use]
    pub fn scaled(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }

    /// The first and the last level it serves.
    pub fn levels(&self) -> (u32, u32) {
        self.levels
    }

    /// Where it may hold heights, radians.
    pub fn footprint(&self) -> GeoRect {
        self.footprint
    }

    /// The `layer.json` its tiles are served under: the footprint's tiles,
    /// first to last level, with oct-encoded normals as every relief's.
    pub fn layer(&self) -> LayerJson {
        let mut layer = self.heightfield(self.flat_grid()).layer();
        for (level, ranges) in layer.available.iter_mut().enumerate() {
            if (level as u32) < self.levels.0 {
                ranges.clear();
            }
        }
        layer
    }

    /// The samples a side the service is asked for at `level`: the grid the
    /// mesh will be built from, declaration and simplification together
    /// ([`crate::heightfield::sampled_vertices_per_side`]).
    fn sampled_per_side(&self, level: u32) -> usize {
        crate::heightfield::sampled_vertices_per_side(&self.tile_steps, level, &self.simplify)
    }

    /// Degrees between two samples of a terrain tile at `level`.
    fn vertex_spacing(&self, level: u32) -> f64 {
        let steps = (self.sampled_per_side(level) - 1) as f64;
        360.0 / (GeographicTilingScheme::default().tiles_x(level) as f64 * steps)
    }

    /// Whether tile `coord` is the survey's to serve.
    fn serves(&self, coord: TileCoord) -> bool {
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let f = &self.footprint;
        (self.levels.0..=self.levels.1).contains(&coord.level)
            && rect.west < f.east
            && rect.east > f.west
            && rect.south < f.north
            && rect.north > f.south
    }

    /// The samples tile `coord` is made of, its ring included: their places
    /// (degrees, the grid's footprint) and the box whose pixel centres they
    /// are.
    fn samples_box(&self, coord: TileCoord) -> (GeoRect, (f64, f64, f64, f64), u32) {
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let s = self.vertex_spacing(coord.level);
        let (west, south) = (rect.west.to_degrees() - s, rect.south.to_degrees() - s);
        let (east, north) = (rect.east.to_degrees() + s, rect.north.to_degrees() + s);
        let places = GeoRect {
            west: west.to_radians(),
            south: south.to_radians(),
            east: east.to_radians(),
            north: north.to_radians(),
        };
        let half = s / 2.0;
        let size = (self.sampled_per_side(coord.level) + 2) as u32;
        (
            places,
            (west - half, south - half, east + half, north + half),
            size,
        )
    }

    /// The grid of heights the sampler answers for tile `coord`.
    async fn grid(&self, coord: TileCoord) -> Result<Grid, TerrainSourceError> {
        let (places, _, size) = self.samples_box(coord);
        let at = (
            places.west.to_degrees(),
            places.south.to_degrees(),
            places.east.to_degrees(),
            places.north.to_degrees(),
        );
        let what = |why: String| {
            format!(
                "survey heights for {}/{}/{}: {why}",
                coord.level, coord.x, coord.y
            )
        };
        let mut heights = self
            .sampler
            .sample(self.fetcher.as_ref(), at, size as usize, self.no_data)
            .await
            .map_err(|e| match e {
                Sampling::Absent(why) => TerrainSourceError::no_such_tile(what(why)),
                Sampling::Failed(why) => TerrainSourceError::failed(what(why)),
            })?;
        if heights.len() != (size * size) as usize {
            return Err(TerrainSourceError::failed(what(format!(
                "{} heights, not {size}×{size}",
                heights.len()
            ))));
        }
        self.place(&mut heights, size as usize, places);
        Grid::new(size as usize, size as usize, heights, places)
            .map_err(|e| TerrainSourceError::failed(e.to_string()))
    }

    /// `heights` as drawn over `places` (`size` a side, row 0 north) made
    /// holes where the service has none, and raised by the datum's offset
    /// everywhere else.
    fn place(&self, heights: &mut [f32], size: usize, places: GeoRect) {
        let step_lon = places.width().to_degrees() / (size - 1) as f64;
        let step_lat = places.height().to_degrees() / (size - 1) as f64;
        let (west, north) = (places.west.to_degrees(), places.north.to_degrees());
        for (i, h) in heights.iter_mut().enumerate() {
            if *h == self.no_data || h.is_nan() {
                *h = f32::NAN;
                continue;
            }
            *h *= self.scale;
            if h.abs() > GROUND_REACH_M {
                *h = f32::NAN;
                continue;
            }
            if let Some(offset) = &self.offset {
                let (row, col) = (i / size, i % size);
                let lon = west + col as f64 * step_lon;
                let lat = north - row as f64 * step_lat;
                *h = (f64::from(*h) + offset(lon, lat)) as f32;
            }
        }
    }

    /// A grid of no heights over the footprint: what the `layer.json` is
    /// made from.
    fn flat_grid(&self) -> Grid {
        Grid::new(2, 2, vec![0.0; 4], self.footprint).unwrap_or_else(|_| {
            Grid::new(
                2,
                2,
                vec![0.0; 4],
                GeographicTilingScheme::default().tile_rect(TileCoord {
                    level: 0,
                    x: 0,
                    y: 0,
                }),
            )
            .unwrap_or_else(|e| unreachable!("a level-0 tile is a footprint: {e}"))
        })
    }

    fn heightfield(&self, grid: Grid) -> HeightfieldSource<Grid> {
        HeightfieldSource {
            heights: grid,
            max_level: self.levels.1,
            tile_steps: self.tile_steps.clone(),
            simplify: self.simplify,
            outside: Outside::NoSuchTile,
            normal_reach_m: 0.0,
        }
    }
}

/// The `width × height` heights an answer holds, row 0 north: a GeoTIFF's
/// one band, whatever its sample type, or raw floats ([`floats`]). Anything
/// else — an error page, another size — is said, never read as heights.
fn heights_of(bytes: &Bytes, width: usize, height: usize) -> Result<Vec<f32>, String> {
    if is_tiff(bytes) {
        return geotiff(bytes, width, height);
    }
    if let Some(part) = tiff_part(bytes) {
        return geotiff(&part, width, height);
    }
    floats(bytes, width * height).ok_or_else(|| {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(120)]);
        format!("{} bytes, not {width}×{height} floats: {head}", bytes.len())
    })
}

/// The GeoTIFF part of a multipart answer — a 2.0.1 server may answer a
/// coverage as its description (GML) and its data, each a part after a
/// `--boundary` line and its headers — or `None` when the bytes are not
/// that. Lines may end with CRLF or LF alone.
fn tiff_part(bytes: &Bytes) -> Option<Bytes> {
    let first = bytes.iter().position(|&b| b == b'\n')?;
    let boundary = bytes[..first]
        .strip_suffix(b"\r")
        .unwrap_or(&bytes[..first]);
    if boundary.len() < 3 || !boundary.starts_with(b"--") {
        return None;
    }
    let at = |from: usize, what: &[u8]| {
        bytes[from..]
            .windows(what.len())
            .position(|w| w == what)
            .map(|i| from + i)
    };
    let mut part = first + 1;
    loop {
        // The part's headers end at its first empty line.
        let (lf, crlf) = (at(part, b"\n\n"), at(part, b"\r\n\r\n"));
        let body = match (lf, crlf) {
            (Some(a), Some(b)) if b < a => b + 4,
            (Some(a), _) => a + 2,
            (None, Some(b)) => b + 4,
            (None, None) => return None,
        };
        let next = at(body, boundary)?;
        if is_tiff(&bytes[body..]) {
            let mut end = next;
            for ending in [&b"\r\n"[..], b"\n"] {
                if bytes[body..end].ends_with(ending) {
                    end -= ending.len();
                    break;
                }
            }
            return Some(bytes.slice(body..end));
        }
        part = next + boundary.len();
        if bytes[part..].starts_with(b"--") {
            return None;
        }
    }
}

/// Whether the bytes begin as a TIFF (classic or big).
fn is_tiff(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..4),
        Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+")
    )
}

/// A GeoTIFF's `width × height` values as floats. Its georeferencing is not
/// read: the box asked for is where they are.
fn geotiff(bytes: &Bytes, size_w: usize, size_h: usize) -> Result<Vec<f32>, String> {
    use tiff::decoder::{Decoder, DecodingResult};
    let fault = |e: tiff::TiffError| format!("its GeoTIFF: {e}");
    let mut decoder = Decoder::new(std::io::Cursor::new(&bytes[..])).map_err(fault)?;
    let (width, height) = decoder.dimensions().map_err(fault)?;
    if (width as usize, height as usize) != (size_w, size_h) {
        return Err(format!(
            "a GeoTIFF of {width}×{height}, not {size_w}×{size_h}"
        ));
    }
    let values: Vec<f32> = match decoder.read_image().map_err(fault)? {
        DecodingResult::F32(v) => v,
        DecodingResult::F64(v) => v.into_iter().map(|x| x as f32).collect(),
        DecodingResult::I16(v) => v.into_iter().map(f32::from).collect(),
        DecodingResult::U16(v) => v.into_iter().map(f32::from).collect(),
        DecodingResult::I32(v) => v.into_iter().map(|x| x as f32).collect(),
        DecodingResult::U8(v) => v.into_iter().map(f32::from).collect(),
        _ => return Err("a GeoTIFF of a sample type heights are not given in".into()),
    };
    if values.len() != size_w * size_h {
        return Err(format!(
            "a GeoTIFF of {} values, not one band of {size_w}×{size_h}",
            values.len()
        ));
    }
    Ok(values)
}

/// `count` little-endian 32-bit floats, or `None` if the bytes are not
/// that many: an error page is never read as heights.
///
/// Some services follow the floats with a mask of which samples hold a
/// value, one bit a sample, the first in the most significant bit, rounded
/// up to whole bytes; a sample whose bit is clear is a hole (NaN).
fn floats(bytes: &Bytes, count: usize) -> Option<Vec<f32>> {
    let mask_len = count.div_ceil(8);
    let (values, mask) = match bytes.len() {
        len if len == count * 4 => (&bytes[..], None),
        len if len == count * 4 + mask_len => {
            let (values, mask) = bytes.split_at(count * 4);
            (values, Some(mask))
        }
        _ => return None,
    };
    let held = |i: usize| mask.is_none_or(|m| m[i / 8] & (0x80 >> (i % 8)) != 0);
    Some(
        values
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if held(i) {
                    f32::from_le_bytes(*b)
                } else {
                    f32::NAN
                }
            })
            .collect(),
    )
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl TerrainSource for SurveyTerrainSource {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        if !self.serves(coord) {
            return Err(TerrainSourceError::no_such_tile(format!(
                "{}/{}/{} is not the survey's",
                coord.level, coord.x, coord.y
            )));
        }
        let grid = self.grid(coord).await?;
        match self.heightfield(grid).relief(coord, None) {
            Some(tile) => Ok(Fetched::undated(tile.bytes)),
            None => Err(TerrainSourceError::no_such_tile(format!(
                "{}/{}/{}: the survey has a hole there",
                coord.level, coord.x, coord.y
            ))),
        }
    }

    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        // The grid a tile is sampled at, which is what it is priced at:
        // see `HeightfieldSource::vertices_per_side`.
        self.serves(coord).then(|| {
            crate::heightfield::sampled_vertices_per_side(
                &self.tile_steps,
                coord.level,
                &self.simplify,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tuile_core::fetch::FetchError;
    use tuile_core::wms::WmsVersion;

    use crate::heightfield::Heights;

    /// A relief as a function of the place, degrees → metres.
    fn relief(lon: f64, lat: f64) -> f64 {
        150.0 + 40.0 * (lon * 50.0).sin() * (lat * 30.0).cos()
    }

    /// A map service drawing [`relief`] as floats, a hole west of
    /// `hole_west_of`; every URL asked is kept.
    struct Service {
        hole_west_of: f64,
        asked: Mutex<Vec<Url>>,
    }

    #[async_trait::async_trait]
    impl TileFetcher for Service {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            self.asked.lock().unwrap().push(url.clone());
            let q = |key: &str| {
                url.query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
                    .unwrap()
            };
            let b: Vec<f64> = q("BBOX").split(',').map(|v| v.parse().unwrap()).collect();
            // 1.3.0 on EPSG:4326: south, west, north, east.
            let (south, west, north, east) = (b[0], b[1], b[2], b[3]);
            let (w, h): (usize, usize) =
                (q("WIDTH").parse().unwrap(), q("HEIGHT").parse().unwrap());
            let mut out = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                let lat = north - (row as f64 + 0.5) * (north - south) / h as f64;
                for col in 0..w {
                    let lon = west + (col as f64 + 0.5) * (east - west) / w as f64;
                    let v = if lon < self.hole_west_of {
                        -9999.0
                    } else {
                        relief(lon, lat) as f32
                    };
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            Ok(Bytes::from(out))
        }
    }

    fn request() -> GetMap {
        GetMap {
            service: Url::parse("https://survey.example.org/wms").unwrap(),
            version: WmsVersion::V1_3_0,
            layers: "terrain".into(),
            styles: String::new(),
            format: FLOAT_GRID_FORMAT.into(),
            transparent: false,
            geographic: true,
            tile_size: 256,
            time: None,
        }
    }

    fn degrees(west: f64, south: f64, east: f64, north: f64) -> GeoRect {
        GeoRect {
            west: west.to_radians(),
            south: south.to_radians(),
            east: east.to_radians(),
            north: north.to_radians(),
        }
    }

    fn source(hole_west_of: f64) -> (SurveyTerrainSource, Arc<Service>) {
        let service = Arc::new(Service {
            hole_west_of,
            asked: Mutex::new(Vec::new()),
        });
        let mut source = SurveyTerrainSource::new(
            service.clone(),
            request(),
            -9999.0,
            degrees(1.0, 43.0, 2.0, 44.0),
            (10, 18),
        )
        .unwrap();
        source.tile_steps = TileSteps::uniform(8);
        (source, service)
    }

    /// The tile of `level` over (`lon`, `lat`), degrees.
    fn tile_at(level: u32, lon: f64, lat: f64) -> TileCoord {
        let scheme = GeographicTilingScheme::default();
        let n = scheme.tiles_x(level) as f64;
        TileCoord {
            level,
            x: ((lon + 180.0) / 360.0 * n) as u64,
            y: ((lat + 90.0) / 180.0 * (n / 2.0)) as u64,
        }
    }

    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        futures_executor::block_on(f)
    }

    /// **A tile's vertices are the service's samples.** The box asked has
    /// one pixel per vertex and its ring, centred on them, and the decoded
    /// tile's corners carry the relief's heights there.
    #[test]
    fn a_tiles_vertices_are_the_services_samples() {
        let (source, service) = source(-180.0);
        let coord = tile_at(14, 1.44, 43.6);
        let bytes = block(source.fetch_tile(coord)).expect("a tile").value;
        let asked = service.asked.lock().unwrap()[0].clone();
        let width = asked.query_pairs().find(|(k, _)| k == "WIDTH").unwrap().1;
        // Nine declared vertices is already a 2^k + 1 grid, so the cut
        // samples exactly those nine, and their ring makes eleven.
        assert_eq!(width, "11", "nine vertices and their ring");
        let mesh = crate::decode(&bytes).expect("a quantized mesh");
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let (lo, hi) = (
            f64::from(mesh.header.min_height),
            f64::from(mesh.header.max_height),
        );
        // Cut to the tile's own error: a subset of the nine by nine the
        // service answered, border whole, every one of them a sample of
        // the service's — which is what the loop below reads.
        assert!(mesh.u.len() <= 81, "more vertices than samples");
        assert!(mesh.u.len() >= 4 * 8, "fewer than its border has");
        assert!(mesh.edges.iter().all(|e| e.len() == 9));
        for i in 0..mesh.u.len() {
            let lon = rect.west.to_degrees() + mesh.u[i] * rect.width().to_degrees();
            let lat = rect.south.to_degrees() + mesh.v[i] * rect.height().to_degrees();
            let h = lo + mesh.height[i] * (hi - lo);
            let want = relief(lon, lat);
            // The quantization's step over the tile's range, and the float
            // the service answers in.
            let step = (hi - lo) / 32_767.0 + 1e-3;
            // A kept vertex is its service's sample, laid at that height or
            // a little over it — the facets it carries are laid as
            // supporting planes, which raises it by at most how far a chord
            // across the whole tile falls under the globe
            // (`tests/cut_on_the_globe.rs`). Never under it.
            let across = tuile_core::geo::WGS84_A * rect.width().max(rect.height());
            let bulge = across * across / (8.0 * tuile_core::geo::WGS84_A);
            assert!(h > want - step, "{h} vs {want}");
            assert!(h < want + step + bulge, "{h} vs {want}, {bulge} of bulge");
        }
    }

    /// **Heights are placed above the ellipsoid** by the datum's offset at
    /// each vertex.
    #[test]
    fn heights_are_raised_by_the_datums_offset() {
        let (plain, _) = source(-180.0);
        let (raised, _) = source(-180.0);
        let raised = raised.above(Arc::new(|lon: f64, _lat: f64| 50.0 + lon));
        let coord = tile_at(14, 1.44, 43.6);
        let low = crate::decode(&block(plain.fetch_tile(coord)).unwrap().value).unwrap();
        let high = crate::decode(&block(raised.fetch_tile(coord)).unwrap().value).unwrap();
        let lift = high.header.max_height - low.header.max_height;
        assert!((f64::from(lift) - 51.44).abs() < 0.05, "{lift}");
    }

    /// A coverage service answering [`relief`], rounded to the metre, as
    /// a GeoTIFF of 16-bit integers, asked in 1.0.0.
    struct Coverage;

    #[async_trait::async_trait]
    impl TileFetcher for Coverage {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            let q = |key: &str| {
                url.query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
                    .unwrap()
            };
            let b: Vec<f64> = q("BBOX").split(',').map(|v| v.parse().unwrap()).collect();
            let (west, south, east, north) = (b[0], b[1], b[2], b[3]);
            let w: u32 = q("WIDTH").parse().unwrap();
            let h: u32 = q("HEIGHT").parse().unwrap();
            let mut values = Vec::new();
            for row in 0..h {
                let lat = north - (f64::from(row) + 0.5) * (north - south) / f64::from(h);
                for col in 0..w {
                    let lon = west + (f64::from(col) + 0.5) * (east - west) / f64::from(w);
                    values.push(relief(lon, lat).round() as i16);
                }
            }
            let mut out = std::io::Cursor::new(Vec::new());
            tiff::encoder::TiffEncoder::new(&mut out)
                .unwrap()
                .write_image::<tiff::encoder::colortype::GrayI16>(w, h, &values)
                .unwrap();
            Ok(Bytes::from(out.into_inner()))
        }
    }

    /// A plane on the UTM zone 32 grid, metres east and north.
    fn grid_plane(e: f64, n: f64) -> f64 {
        100.0 + 0.003 * (e - 476_000.0) + 0.002 * (n - 5_550_000.0)
    }

    /// A coverage service that cuts only on EPSG:25832, answering
    /// [`grid_plane`] as 32-bit floats, asked in 1.0.0.
    struct GridCoverage;

    #[async_trait::async_trait]
    impl TileFetcher for GridCoverage {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            let q = |key: &str| {
                url.query_pairs()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
                    .unwrap()
            };
            assert_eq!(q("CRS"), "EPSG:25832");
            let b: Vec<f64> = q("BBOX").split(',').map(|v| v.parse().unwrap()).collect();
            let (west, south, east, north) = (b[0], b[1], b[2], b[3]);
            let w: u32 = q("WIDTH").parse().unwrap();
            let h: u32 = q("HEIGHT").parse().unwrap();
            let mut values = Vec::new();
            for row in 0..h {
                let n = north - (f64::from(row) + 0.5) * (north - south) / f64::from(h);
                for col in 0..w {
                    let e = west + (f64::from(col) + 0.5) * (east - west) / f64::from(w);
                    values.push(grid_plane(e, n) as f32);
                }
            }
            let mut out = std::io::Cursor::new(Vec::new());
            tiff::encoder::TiffEncoder::new(&mut out)
                .unwrap()
                .write_image::<tiff::encoder::colortype::Gray32Float>(w, h, &values)
                .unwrap();
            Ok(Bytes::from(out.into_inner()))
        }
    }

    /// **A coverage cut only on its projected grid is asked there**, and
    /// each vertex is read where it falls on that grid; a grid not read
    /// here is refused in words when the source is made.
    #[test]
    fn a_coverage_on_a_projected_grid_is_read_where_each_vertex_falls() {
        let request = |crs| tuile_core::wcs::GetCoverage {
            service: Url::parse("https://survey.example.org/wcs").unwrap(),
            version: tuile_core::wcs::WcsVersion::V1_0_0,
            coverage: "dgm1".into(),
            format: "image/tiff".into(),
            axes: Default::default(),
            scale_axes: Default::default(),
            crs: Some(crs),
        };
        let footprint = degrees(8.5, 50.0, 9.0, 50.3);
        let mut source = SurveyTerrainSource::new(
            Arc::new(GridCoverage),
            request(25832),
            -9999.0,
            footprint,
            (12, 18),
        )
        .unwrap();
        source.tile_steps = TileSteps::uniform(8);
        let coord = tile_at(15, 8.68, 50.11);
        let mesh = crate::decode(&block(source.fetch_tile(coord)).expect("a tile").value).unwrap();
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let (lo, hi) = (
            f64::from(mesh.header.min_height),
            f64::from(mesh.header.max_height),
        );
        let utm = crate::projected::Projection::Utm { zone: 32 };
        for i in 0..mesh.u.len() {
            let lon = rect.west.to_degrees() + mesh.u[i] * rect.width().to_degrees();
            let lat = rect.south.to_degrees() + mesh.v[i] * rect.height().to_degrees();
            let (e, n) = utm.forward(lon, lat);
            let h = lo + mesh.height[i] * (hi - lo);
            assert!(
                (h - grid_plane(e, n)).abs() < (hi - lo) / 32_767.0 + 0.01,
                "{h} vs {}",
                grid_plane(e, n)
            );
        }
        let refused = SurveyTerrainSource::new(
            Arc::new(GridCoverage),
            request(31287),
            -9999.0,
            footprint,
            (12, 18),
        );
        assert!(refused.is_err_and(|e| e.contains("EPSG:31287")));
    }

    /// Centimetres at every place, none in the tile's west half.
    struct Centimetres;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    impl HeightSampler for Centimetres {
        async fn sample(
            &self,
            _: &dyn TileFetcher,
            _: (f64, f64, f64, f64),
            size: usize,
            no_data: f32,
        ) -> Result<Vec<f32>, Sampling> {
            Ok((0..size * size)
                .map(|i| {
                    if i % size < size / 2 {
                        no_data
                    } else {
                        29_515.0
                    }
                })
                .collect())
        }
    }

    /// **Any sampler is a survey, its samples scaled to metres**: a survey
    /// answering centimetres is drawn in metres, and its no-data value,
    /// the sample's own, stays a hole whatever the scale.
    #[test]
    fn any_sampler_is_a_survey_its_samples_scaled_to_metres() {
        let sampler: Arc<dyn HeightSampler> = Arc::new(Centimetres);
        let mut source = SurveyTerrainSource::new(
            Arc::new(GridCoverage),
            sampler,
            0.0,
            degrees(6.3, 49.1, 7.4, 49.7),
            (12, 18),
        )
        .unwrap()
        .scaled(0.01);
        source.tile_steps = TileSteps::uniform(8);
        let coord = tile_at(15, 7.0, 49.23);
        let grid = block(source.grid(coord)).expect("a grid");
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let at = |u: f64| {
            let lon = rect.west.to_degrees() + u * rect.width().to_degrees();
            grid.height(
                lon,
                rect.south.to_degrees() + rect.height().to_degrees() / 2.0,
            )
        };
        assert!(at(0.1).is_nan(), "a hole stays a hole: {}", at(0.1));
        assert!((at(0.9) - 295.15).abs() < 1e-3, "{} m", at(0.9));
    }

    /// **A multipart answer's GeoTIFF part is read**, after the coverage's
    /// description, whether its lines end with LF or CRLF; a multipart
    /// answer without one is said, never read as heights.
    #[test]
    fn a_multipart_answers_geotiff_is_read() {
        let values = [53.5f32, 53.75, 54.0, 54.25];
        let mut tiff = std::io::Cursor::new(Vec::new());
        tiff::encoder::TiffEncoder::new(&mut tiff)
            .unwrap()
            .write_image::<tiff::encoder::colortype::Gray32Float>(2, 2, &values)
            .unwrap();
        let tiff = tiff.into_inner();
        for eol in ["\n", "\r\n"] {
            let mut body = format!(
                "--wcs{eol}Content-Type: text/xml{eol}Content-ID: GML-Part{eol}{eol}<gml/>{eol}\
                 --wcs{eol}Content-Type: image/tiff{eol}Content-Transfer-Encoding: binary{eol}{eol}"
            )
            .into_bytes();
            body.extend_from_slice(&tiff);
            body.extend_from_slice(format!("{eol}--wcs--{eol}").as_bytes());
            assert_eq!(
                heights_of(&Bytes::from(body), 2, 2).unwrap(),
                values,
                "{eol:?}"
            );
        }
        let without = Bytes::from_static(b"--wcs\nContent-Type: text/xml\n\n<gml/>\n--wcs--\n");
        assert!(heights_of(&without, 2, 2).is_err());
    }

    /// **A coverage service's GeoTIFF is read as a map service's floats
    /// are**, whatever its sample type: the tile's vertices are its values.
    #[test]
    fn a_coverage_services_geotiff_is_read() {
        let request = tuile_core::wcs::GetCoverage {
            service: Url::parse("https://survey.example.org/wcs").unwrap(),
            version: tuile_core::wcs::WcsVersion::V1_0_0,
            coverage: "dtm".into(),
            format: "GeoTIFF".into(),
            axes: Default::default(),
            scale_axes: Default::default(),
            crs: None,
        };
        let mut source = SurveyTerrainSource::new(
            Arc::new(Coverage),
            request,
            -9999.0,
            degrees(1.0, 43.0, 2.0, 44.0),
            (10, 18),
        )
        .unwrap();
        source.tile_steps = TileSteps::uniform(8);
        let coord = tile_at(14, 1.44, 43.6);
        let mesh = crate::decode(&block(source.fetch_tile(coord)).expect("a tile").value).unwrap();
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let (lo, hi) = (
            f64::from(mesh.header.min_height),
            f64::from(mesh.header.max_height),
        );
        for i in 0..mesh.u.len() {
            let lon = rect.west.to_degrees() + mesh.u[i] * rect.width().to_degrees();
            let lat = rect.south.to_degrees() + mesh.v[i] * rect.height().to_degrees();
            let h = lo + mesh.height[i] * (hi - lo);
            assert!(
                (h - relief(lon, lat)).abs() <= 0.51,
                "{h} vs {}",
                relief(lon, lat)
            );
        }
        assert!(heights_of(&Bytes::from_static(b"<ows:ExceptionReport/>"), 2, 2).is_err());
        // A service's extreme float is a hole, whatever no-data value is
        // stated.
        let mut extreme = vec![1.0f32, f32::MIN, f32::MAX, 2.0];
        source.place(&mut extreme, 2, degrees(1.0, 43.0, 1.1, 43.1));
        assert_eq!(extreme[0], 1.0);
        assert!(extreme[1].is_nan() && extreme[2].is_nan());
    }

    /// A server that refuses a box outside its coverage (400).
    struct Outside;

    #[async_trait::async_trait]
    impl TileFetcher for Outside {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            Err(FetchError::Status {
                status: 400,
                url: url.clone(),
            })
        }
    }

    /// **A box refused as outside the coverage is no such tile**, for the
    /// relief under it to answer; any other failure stays a failure.
    #[test]
    fn a_box_refused_outside_the_coverage_is_no_such_tile() {
        let footprint = degrees(1.0, 43.0, 2.0, 44.0);
        let refused =
            SurveyTerrainSource::new(Arc::new(Outside), request(), -9999.0, footprint, (10, 18))
                .unwrap();
        let answer = block(refused.fetch_tile(tile_at(14, 1.44, 43.6))).expect_err("refused");
        assert!(answer.is_absence(), "{answer}");
    }

    /// **No vertex finer than a sample.** A survey 50 m a sample asks a
    /// level-12 tile (4.9 km) at the declared 76 steps, a level-14 one
    /// (1.2 km) at the 24 samples across it, and makes its mesh of as
    /// many.
    #[test]
    fn the_grid_asked_follows_the_steps_of_the_level() {
        let (mut source, service) = source(-180.0);
        source.tile_steps = TileSteps::new(76, Vec::new(), Some(50.0)).expect("steps");
        // The declared count, and the grid the service is actually asked
        // for: a cut needs a 2^k + 1 grid, so a declaration of 77 vertices
        // is read at 129 and one of 25 at 33. **That is more of the
        // service than the declaration asks for** — 2.8 times the pixels
        // at level 12 — and it is the price of cutting a tile at all.
        // 50 m samples: a tile at level 12 is 4.9 km across and holds 97
        // of them, short of the 129 the halving closes at, so it is read at
        // the 77 it declares. A relevé of half-metre samples holds
        // thousands and is read at 129 — the second half of this test.
        for (level, declared, sampled) in [(12u32, 77usize, 77usize), (14, 25, 25)] {
            let coord = tile_at(level, 1.44, 43.6);
            assert_eq!(source.vertices_per_side(coord), Some(declared));
            assert_eq!(source.sampled_per_side(level), sampled, "level {level}");
            let bytes = block(source.fetch_tile(coord)).expect("a tile").value;
            let asked = service
                .asked
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("asked");
            let width = asked.query_pairs().find(|(k, _)| k == "WIDTH").unwrap().1;
            assert_eq!(width, (sampled + 2).to_string(), "level {level}");
            let mesh = crate::decode(&bytes).expect("a quantized mesh");
            assert!(mesh.u.len() <= sampled * sampled, "level {level}");
            assert!(mesh.u.len() >= 4 * (sampled - 1), "level {level}");
            assert!(
                mesh.edges.iter().all(|e| e.len() == sampled),
                "level {level}"
            );
        }
        assert_eq!(source.vertices_per_side(tile_at(9, 1.44, 43.6)), None);

        // The relevé's own declaration: 152 steps over half-metre samples.
        // A tile at level 12 holds nearly ten thousand of them, so it is
        // read at 257 — 2.8 times the pixels of the 153 it declares, which
        // costs the service nothing and states the ground better.
        source.tile_steps = TileSteps::new(152, Vec::new(), Some(0.5)).expect("steps");
        for (level, declared, sampled) in [(12u32, 153usize, 257usize), (14, 153, 257)] {
            let coord = tile_at(level, 1.44, 43.6);
            assert_eq!(source.vertices_per_side(coord), Some(sampled));
            assert_eq!(
                source.tile_steps.vertices_per_side(level),
                declared,
                "level {level}"
            );
            assert_eq!(source.sampled_per_side(level), sampled, "level {level}");
        }
    }

    /// **Neighbours agree.** Two tiles side by side ask for the same places
    /// on their common edge.
    #[test]
    fn two_neighbours_ask_the_same_places_on_their_edge() {
        let (source, _) = source(-180.0);
        let a = tile_at(14, 1.44, 43.6);
        let b = TileCoord { x: a.x + 1, ..a };
        let (pa, _, _) = source.samples_box(a);
        let (pb, _, _) = source.samples_box(b);
        let s = source.vertex_spacing(14).to_radians();
        // a's last vertex column (its east edge) is b's first: one ring
        // sample in from each grid's side.
        assert!((pa.east - s - (pb.west + s)).abs() < 1e-12);
    }

    /// **A hole is never guessed**, and what is not the survey's is not
    /// served: the relief under it answers there.
    #[test]
    fn holes_and_elsewhere_are_no_such_tile() {
        let (holed, _) = source(1.5);
        let in_hole = tile_at(14, 1.44, 43.6);
        let refused = block(holed.fetch_tile(in_hole)).expect_err("a hole");
        assert!(refused.is_absence(), "{refused}");
        let (whole, service) = source(-180.0);
        for outside in [
            tile_at(14, 5.0, 43.6),
            tile_at(9, 1.44, 43.6),
            tile_at(19, 1.44, 43.6),
        ] {
            let refused = block(whole.fetch_tile(outside)).expect_err("not the survey's");
            assert!(refused.is_absence(), "{outside:?}: {refused}");
        }
        assert!(service.asked.lock().unwrap().is_empty(), "nothing asked");
        assert!(whole.layer().available[9].is_empty());
        assert!(!whole.layer().available[10].is_empty());
    }

    /// An answer that is not the grid asked for — an error page — is a
    /// failure, never heights; a request on the wrong grid or format is
    /// refused at once.
    #[test]
    fn what_is_not_a_grid_of_floats_is_refused() {
        assert_eq!(floats(&Bytes::from_static(b"<ServiceException/>"), 4), None);
        // Three floats and their mask: the second has no value.
        let mut masked = [1.0f32, 2.0, 3.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>();
        masked.push(0b1010_0000);
        let read = floats(&Bytes::from(masked), 3).expect("floats and a mask");
        assert_eq!(read[0], 1.0);
        assert!(read[1].is_nan());
        assert_eq!(read[2], 3.0);
        let mut mercator = request();
        mercator.geographic = false;
        let footprint = degrees(1.0, 43.0, 2.0, 44.0);
        let fetcher: Arc<dyn TileFetcher> = Arc::new(Service {
            hole_west_of: 0.0,
            asked: Mutex::new(Vec::new()),
        });
        assert!(
            SurveyTerrainSource::new(fetcher.clone(), mercator, -9999.0, footprint, (10, 18))
                .is_err()
        );
        let mut png = request();
        png.format = "image/png".into();
        assert!(SurveyTerrainSource::new(fetcher, png, -9999.0, footprint, (10, 18)).is_err());
    }
}
