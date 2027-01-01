// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Elevation encoded in the colours of image tiles, served as the engine's
//! terrain.
//!
//! Two encodings are published and widely served, each a height from the
//! red, green and blue of a pixel ([`RgbEncoding`]):
//!
//! - **Terrarium**: `h = R·256 + G + B/256 − 32768` metres;
//! - **Terrain-RGB**: `h = −10000 + (R·65536 + G·256 + B) · 0.1` metres.
//!
//! The tiles are imagery tiles — any [`ImageryProvider`]: a template, a
//! TileJSON layer — usually web-mercator, 256 or 512 pixels a side. The
//! engine's terrain is quantized-mesh on the geographic quadtree, so
//! [`RgbTerrainSource`] is a [`TerrainSource`] that, for each geographic
//! tile, fetches the image tiles under it at one level, decodes their
//! heights and samples them at the tile's vertices through the
//! [`HeightfieldSource`]'s vertex grid. Heights are read as they are
//! encoded, in `f64`, and taken as **ellipsoidal**: the vertical reference
//! is the catalogue entry's to state, and a host hands this source only a
//! relief whose entry says so.
//!
//! # Neighbours agree: no crack, no black
//!
//! Two neighbouring tiles must put the same height on their common edge, or
//! the ground cracks there. They do, by construction:
//!
//! - a vertex's longitude and latitude are a function of its level and its
//!   index in that level's global vertex grid, never of its tile
//!   ([`HeightfieldSource`]);
//! - the image level a geographic tile reads is a function of its **level**
//!   alone ([`RgbTerrainSource::image_level`]): the coarsest whose pixels are
//!   no wider than the vertex spacing;
//! - a height at a point is the bilinear interpolation of the four pixels
//!   around it at that image level, whichever image tiles they are in — each
//!   geographic tile fetches every image tile one of its samples touches,
//!   its ring of neighbour vertices included.
//!
//! So both tiles evaluate the same function at the same points, and the
//! only difference left is each tile's own quantization to its height range,
//! which the skirts the client hangs from the edges cover.
//!
//! An image tile the server says does not exist is ground at the ellipsoid
//! (0 m), the same for every tile that reads it. An image tile that could
//! not be fetched fails the terrain tile, as a failure and not an absence:
//! the client keeps drawing the coarser tile it has and asks again. Ground
//! is never a hole.
//!
//! Deeper than the image level whose pixels are finer than the vertices,
//! there is nothing more to read: the source stops at
//! [`RgbTerrainSource::max_level`] and the client refines by cutting the
//! deepest tile, as it does for any terrain.
//!
//! The terrain tiles made here go through the session's terrain pipeline
//! like any quantized-mesh tile, and the graphics budget counts their GPU
//! memory in the terrain class; the image tiles are read, decoded to
//! heights and dropped, and never reach the GPU.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::join_all;
use tuile_core::fetch::{FetchError, Fetched};
use tuile_core::geo::Geodetic;
use tuile_core::raster::{
    ImageryCoord, ImageryProvider, RasterError, TilingScheme, MERCATOR_MAX_LAT,
};

use crate::heightfield::{HeightfieldSource, Heights, Outside, Simplification, TileSteps};
use crate::layer::LayerJson;
use crate::source::{TerrainSource, TerrainSourceError};
use crate::tiling::{GeoRect, GeographicTilingScheme, TileCoord};

/// How a pixel's colour is a height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RgbEncoding {
    /// `R·256 + G + B/256 − 32768` metres.
    Terrarium,
    /// `−10000 + (R·65536 + G·256 + B) · 0.1` metres.
    TerrainRgb,
}

impl RgbEncoding {
    /// The height a pixel's red, green and blue encode, metres.
    pub fn height(self, r: u8, g: u8, b: u8) -> f64 {
        self.decode(code(r, g, b))
    }

    /// The height of a 24-bit code `R·65536 + G·256 + B`.
    fn decode(self, code: u32) -> f64 {
        let code = f64::from(code);
        match self {
            Self::Terrarium => code / 256.0 - 32_768.0,
            Self::TerrainRgb => -10_000.0 + code * 0.1,
        }
    }
}

fn code(r: u8, g: u8, b: u8) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// One image tile's pixels, as their 24-bit codes: exact, and half the size
/// of the `f64` heights they decode to.
struct Codes {
    width: u32,
    height: u32,
    codes: Vec<u32>,
}

/// The image tiles one geographic tile reads, at one level: a [`Heights`]
/// over the whole image grid. A tile missing from it is ground at 0 m.
struct Mosaic {
    encoding: RgbEncoding,
    scheme: TilingScheme,
    level: u32,
    tiles: HashMap<(u64, u64), Option<Codes>>,
}

impl Mosaic {
    /// The height at global pixel (`gx`, `gy`) of the level, clamped to the
    /// grid's edges.
    fn pixel(&self, gx: i64, gy: i64) -> f64 {
        let size = i64::from(self.scheme.tile_size);
        let (columns, rows) = self.scheme.tiles_at(self.level);
        let gx = gx.clamp(0, columns as i64 * size - 1);
        let gy = gy.clamp(0, rows as i64 * size - 1);
        let tile = ((gx / size) as u64, (gy / size) as u64);
        let Some(Some(codes)) = self.tiles.get(&tile) else {
            return 0.0;
        };
        // A tile served at another size than the grid says is read at its
        // own: the same place, its own pixels.
        let lx = (gx % size) * i64::from(codes.width) / size;
        let ly = (gy % size) * i64::from(codes.height) / size;
        let index = ly as usize * codes.width as usize + lx as usize;
        codes
            .codes
            .get(index)
            .map_or(0.0, |c| self.encoding.decode(*c))
    }

    /// Where the point is on the level's pixel grid, pixel centres at
    /// half-integers.
    fn position(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        let (nx, ny) = self.scheme.projection.to_normalized(Geodetic {
            lon: lon_deg.to_radians(),
            lat: lat_deg.to_radians(),
            height: 0.0,
        });
        let (columns, rows) = self.scheme.tiles_at(self.level);
        let size = f64::from(self.scheme.tile_size);
        (
            nx * columns as f64 * size - 0.5,
            ny * rows as f64 * size - 0.5,
        )
    }

    /// The image tiles whose pixels the samples inside `rect` (degrees)
    /// read: every tile one of the four pixels around a sample is in.
    fn tiles_under(&self, west: f64, south: f64, east: f64, north: f64) -> Vec<(u64, u64)> {
        let (x0, y0) = self.position(west, north);
        let (x1, y1) = self.position(east, south);
        let size = f64::from(self.scheme.tile_size);
        let (columns, rows) = self.scheme.tiles_at(self.level);
        let range = |lo: f64, hi: f64, count: u64| {
            let first = ((lo.min(hi) - 1.0) / size).floor().max(0.0) as u64;
            let last = (((lo.max(hi) + 1.0) / size).floor().max(0.0) as u64).min(count - 1);
            first..=last
        };
        range(y0, y1, rows)
            .flat_map(|y| range(x0, x1, columns).map(move |x| (x, y)))
            .collect()
    }
}

impl Heights for Mosaic {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        let (px, py) = self.position(lon_deg, lat_deg);
        let (x0, y0) = (px.floor(), py.floor());
        let (fx, fy) = (px - x0, py - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let top = self.pixel(x0, y0) * (1.0 - fx) + self.pixel(x0 + 1, y0) * fx;
        let bottom = self.pixel(x0, y0 + 1) * (1.0 - fx) + self.pixel(x0 + 1, y0 + 1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// The image grid's reach: the whole world in longitude, and in latitude
    /// as far as its projection goes.
    fn footprint(&self) -> GeoRect {
        let north = match self.scheme.projection {
            tuile_core::raster::Projection::WebMercator => MERCATOR_MAX_LAT,
            tuile_core::raster::Projection::Geographic => std::f64::consts::FRAC_PI_2,
        };
        GeoRect {
            west: -std::f64::consts::PI,
            south: -north,
            east: std::f64::consts::PI,
            north,
        }
    }
}

/// Elevation tiles as terrain: see the module.
pub struct RgbTerrainSource {
    images: Arc<dyn ImageryProvider>,
    encoding: RgbEncoding,
    /// The steps along a terrain tile's side, by level: the entry's
    /// declaration, the default where it says nothing.
    pub tile_steps: TileSteps,
    /// How far a tile's mesh may depart from the grid it is sampled from,
    /// handed to the [`HeightfieldSource`] that lays the tiles. A host sets
    /// it; the default states each tile at its own geometric error.
    pub simplify: Simplification,
}

impl RgbTerrainSource {
    /// The elevation tiles `images` serves, encoded as `encoding`, their
    /// heights ellipsoidal.
    pub fn new(images: Arc<dyn ImageryProvider>, encoding: RgbEncoding) -> Self {
        Self {
            images,
            encoding,
            tile_steps: TileSteps::default(),
            simplify: Simplification::default(),
        }
    }

    /// The same, its tiles `tile_steps` a side.
    pub fn with_tile_steps(mut self, tile_steps: TileSteps) -> Self {
        self.tile_steps = tile_steps;
        self
    }

    /// Degrees between two vertices of a terrain tile at `level`.
    fn vertex_spacing(&self, level: u32) -> f64 {
        let steps = f64::from(self.tile_steps.at(level));
        360.0 / (GeographicTilingScheme::default().tiles_x(level) as f64 * steps)
    }

    /// The image level terrain tiles of `level` read: the coarsest whose
    /// pixels are no wider than their vertex spacing, no shallower than the
    /// images' first level; `None` past the deepest the images serve.
    pub fn image_level(&self, level: u32) -> Option<u32> {
        let scheme = self.images.tiling_scheme();
        let spacing = self.vertex_spacing(level);
        (0..=scheme.maximum_level)
            .find(|&m| {
                let pixel = 360.0 / (scheme.tiles_at(m).0 as f64 * f64::from(scheme.tile_size));
                pixel <= spacing
            })
            .map(|m| m.max(scheme.minimum_level))
    }

    /// The deepest terrain level with an image level of its own: deeper,
    /// a client cuts this one.
    pub fn max_level(&self) -> u32 {
        (0..TilingScheme::MAX_LEVEL)
            .take_while(|&level| self.image_level(level).is_some())
            .last()
            .unwrap_or(0)
    }

    /// The `layer.json` its tiles are served under.
    pub fn layer(&self) -> LayerJson {
        self.heightfield(self.empty_mosaic(0)).layer()
    }

    fn empty_mosaic(&self, level: u32) -> Mosaic {
        Mosaic {
            encoding: self.encoding,
            scheme: self.images.tiling_scheme(),
            level,
            tiles: HashMap::new(),
        }
    }

    fn heightfield(&self, mosaic: Mosaic) -> HeightfieldSource<Mosaic> {
        HeightfieldSource {
            heights: mosaic,
            max_level: self.max_level(),
            tile_steps: self.tile_steps.clone(),
            simplify: self.simplify,
            outside: Outside::Ellipsoid,
            normal_reach_m: 0.0,
        }
    }

    /// The image tiles terrain tile `coord` reads, fetched and decoded.
    async fn mosaic(&self, coord: TileCoord, level: u32) -> Result<Mosaic, TerrainSourceError> {
        let mut mosaic = self.empty_mosaic(level);
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        // The ring of neighbour vertices the edge normals are taken from.
        let ring = self.vertex_spacing(coord.level);
        let wanted = mosaic.tiles_under(
            (rect.west.to_degrees() - ring).max(-180.0),
            (rect.south.to_degrees() - ring).max(-90.0),
            (rect.east.to_degrees() + ring).min(180.0),
            (rect.north.to_degrees() + ring).min(90.0),
        );
        let fetches = wanted
            .iter()
            .map(|&(x, y)| self.images.fetch_tile(ImageryCoord { level, x, y }));
        for (&tile, fetched) in wanted.iter().zip(join_all(fetches).await) {
            let codes = match fetched {
                Ok(Fetched { value, .. }) => Some(codes_of(&value)?),
                Err(RasterError::Fetch(FetchError::NotFound(_))) => None,
                Err(e) => {
                    return Err(TerrainSourceError::failed(format!(
                        "elevation tile {level}/{}/{}: {e}",
                        tile.0, tile.1
                    )))
                }
            };
            mosaic.tiles.insert(tile, codes);
        }
        Ok(mosaic)
    }
}

/// A decoded image tile's pixels as 24-bit codes.
fn codes_of(texture: &tuile_core::content::DecodedTexture) -> Result<Codes, TerrainSourceError> {
    let rgba = texture.rgba8().ok_or_else(|| {
        TerrainSourceError::failed("an elevation tile decoded to compressed texels")
    })?;
    Ok(Codes {
        width: texture.width,
        height: texture.height,
        codes: rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|[r, g, b, _]| code(*r, *g, *b))
            .collect(),
    })
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl TerrainSource for RgbTerrainSource {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        let Some(level) = self.image_level(coord.level) else {
            return Err(TerrainSourceError::no_such_tile(format!(
                "{}/{}/{} is deeper than the elevation tiles",
                coord.level, coord.x, coord.y
            )));
        };
        let mosaic = self.mosaic(coord, level).await?;
        self.heightfield(mosaic).tile(coord).map(Fetched::undated)
    }

    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        // The grid a tile is sampled at, which is what it is priced at:
        // see `HeightfieldSource::vertices_per_side`.
        self.image_level(coord.level).map(|_| {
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
    use bytes::Bytes;
    use tuile_core::content::DecodedTexture;
    use url::Url;

    /// The published worked values: sea level in each encoding.
    #[test]
    fn each_encoding_reads_its_published_values() {
        assert_eq!(RgbEncoding::Terrarium.height(128, 0, 0), 0.0);
        assert_eq!(RgbEncoding::Terrarium.height(128, 1, 128), 1.5);
        assert_eq!(RgbEncoding::Terrarium.height(0, 0, 0), -32_768.0);
        assert_eq!(RgbEncoding::TerrainRgb.height(1, 134, 160), 0.0);
        assert_eq!(RgbEncoding::TerrainRgb.height(0, 0, 0), -10_000.0);
        assert!((RgbEncoding::TerrainRgb.height(1, 134, 170) - 1.0).abs() < 1e-9);
    }

    /// A relief as a function of the place, degrees → metres.
    fn relief(lon: f64, lat: f64) -> f64 {
        1_000.0 + 500.0 * (lon.to_radians() * 3.0).sin() * (lat.to_radians() * 2.0).cos()
    }

    /// Elevation tiles of [`relief`], Terrarium-encoded, made in the test;
    /// tiles in `missing` answer that they do not exist, tiles in `failing`
    /// fail.
    struct Images {
        scheme: TilingScheme,
        missing: Vec<ImageryCoord>,
        failing: Vec<ImageryCoord>,
    }

    impl Images {
        fn new(tile_size: u32, deepest: u32) -> Self {
            Self {
                scheme: TilingScheme::web_mercator()
                    .with_tile_size(tile_size)
                    .with_levels(0, deepest),
                missing: Vec::new(),
                failing: Vec::new(),
            }
        }
    }

    #[async_trait::async_trait]
    impl ImageryProvider for Images {
        fn tiling_scheme(&self) -> TilingScheme {
            self.scheme
        }

        async fn fetch_tile_bytes(&self, _: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
            Err(RasterError::Provider("decoded tiles only".into()))
        }

        async fn fetch_tile(
            &self,
            c: ImageryCoord,
        ) -> Result<Fetched<DecodedTexture>, RasterError> {
            let url = Url::parse("https://elevation.example.org/tile").unwrap();
            if self.missing.contains(&c) {
                return Err(RasterError::Fetch(FetchError::NotFound(url)));
            }
            if self.failing.contains(&c) {
                return Err(RasterError::Provider("timed out".into()));
            }
            let size = self.scheme.tile_size;
            let (columns, rows) = self.scheme.tiles_at(c.level);
            let mut pixels = Vec::with_capacity((size * size * 4) as usize);
            for j in 0..size {
                for i in 0..size {
                    let nx = (c.x as f64 + (f64::from(i) + 0.5) / f64::from(size)) / columns as f64;
                    let ny = (c.y as f64 + (f64::from(j) + 0.5) / f64::from(size)) / rows as f64;
                    let g = self.scheme.projection.from_normalized(nx, ny);
                    let code = ((relief(g.lon.to_degrees(), g.lat.to_degrees()) + 32_768.0) * 256.0)
                        .round() as u32;
                    pixels.extend_from_slice(&[
                        (code >> 16) as u8,
                        (code >> 8) as u8,
                        code as u8,
                        255,
                    ]);
                }
            }
            Ok(Fetched::undated(DecodedTexture::from_rgba8(
                size, size, pixels,
            )))
        }
    }

    fn tile(source: &RgbTerrainSource, coord: TileCoord) -> crate::decode::QuantizedMesh {
        let bytes = futures_executor::block_on(source.fetch_tile(coord)).expect("a tile");
        crate::decode::decode(&bytes.value).expect("a quantized mesh")
    }

    /// The heights of a mesh's edge (`side`: west, south, east, north), by
    /// the vertex's place along it, metres.
    fn edge(mesh: &crate::decode::QuantizedMesh, side: usize) -> Vec<(i64, f64)> {
        let (lo, hi) = (
            f64::from(mesh.header.min_height),
            f64::from(mesh.header.max_height),
        );
        let mut points: Vec<(i64, f64)> = mesh.edges[side]
            .iter()
            .map(|&i| {
                let i = i as usize;
                let along = if side.is_multiple_of(2) {
                    mesh.v[i]
                } else {
                    mesh.u[i]
                };
                (
                    (along * 1e6).round() as i64,
                    lo + mesh.height[i] * (hi - lo),
                )
            })
            .collect();
        points.sort_by_key(|p| p.0);
        points
    }

    /// The image level follows the vertex spacing, and stops where the
    /// images stop.
    #[test]
    fn the_image_level_is_the_coarsest_as_fine_as_the_vertices() {
        let source = RgbTerrainSource::new(Arc::new(Images::new(256, 10)), RgbEncoding::Terrarium);
        // 76 spacings of a level-3 tile (22.5°): 0.296°; level 3 pixels are
        // 0.176°, level 2's 0.35°.
        assert_eq!(source.image_level(3), Some(3));
        assert_eq!(source.image_level(0), Some(0));
        assert_eq!(source.image_level(10), Some(10));
        assert_eq!(source.image_level(11), None);
        assert_eq!(source.max_level(), 10);
        let wide = RgbTerrainSource::new(Arc::new(Images::new(512, 10)), RgbEncoding::Terrarium);
        assert_eq!(
            wide.image_level(3),
            Some(2),
            "512-pixel tiles: a level shallower"
        );
    }

    /// The entry's declared steps are the tiles' grid, and the image level
    /// read follows the vertices they space: twice the steps, a level
    /// finer.
    #[test]
    fn the_declared_steps_are_the_tiles_grid() {
        let images: Arc<dyn ImageryProvider> = Arc::new(Images::new(256, 8));
        let plain = RgbTerrainSource::new(images.clone(), RgbEncoding::Terrarium);
        let dense = RgbTerrainSource::new(images, RgbEncoding::Terrarium)
            .with_tile_steps(TileSteps::uniform(152));
        assert_eq!(plain.image_level(3), Some(3));
        assert_eq!(dense.image_level(3), Some(4), "vertices twice as close");
        let c = TileCoord::new(4, 17, 10);
        // The declaration is what the source answers and the budget prices
        // at; the mesh is sampled at the next 2^k + 1 and cut to the tile's
        // own error, its border kept whole.
        assert_eq!(dense.vertices_per_side(c), Some(153));
        for (source, declared) in [(&plain, 77usize), (&dense, 153)] {
            let mesh = tile(source, c);
            let sampled = crate::heightfield::sampled_vertices_per_side(
                &source.tile_steps,
                c.level,
                &source.simplify,
            );
            assert!(sampled >= declared, "sampled {sampled} under {declared}");
            assert!(mesh.vertex_count() <= sampled * sampled);
            assert!(mesh.vertex_count() >= 4 * (sampled - 1));
            assert!(mesh.edges.iter().all(|e| e.len() == sampled));
        }
        // Off means off: the declared grid, every vertex of it.
        let mut whole = RgbTerrainSource::new(
            Arc::new(Images::new(256, 8)) as Arc<dyn ImageryProvider>,
            RgbEncoding::Terrarium,
        )
        .with_tile_steps(TileSteps::uniform(152));
        whole.simplify = crate::Simplification::off();
        assert_eq!(tile(&whole, c).vertex_count(), 153 * 153);
        assert_eq!(
            dense.vertices_per_side(TileCoord::new(12, 0, 0)),
            None,
            "deeper than the images"
        );
    }

    /// Two neighbours put the same heights on their common edge, east-west
    /// and north-south, and the relief is the encoded one.
    #[test]
    fn neighbours_agree_on_their_common_edge() {
        let source = RgbTerrainSource::new(Arc::new(Images::new(256, 8)), RgbEncoding::Terrarium);
        let a = tile(&source, TileCoord::new(4, 17, 10));
        let east = tile(&source, TileCoord::new(4, 18, 10));
        let north = tile(&source, TileCoord::new(4, 17, 11));
        let quantum = |m: &crate::decode::QuantizedMesh| {
            f64::from(m.header.max_height - m.header.min_height) / 32_767.0
        };
        for (other, mine, theirs) in [(&east, 2, 0), (&north, 3, 1)] {
            let (here, there) = (edge(&a, mine), edge(other, theirs));
            assert_eq!(here.len(), there.len());
            let tolerance = quantum(&a) + quantum(other) + 1e-6;
            for ((pa, ha), (pb, hb)) in here.iter().zip(&there) {
                assert_eq!(pa, pb);
                assert!((ha - hb).abs() <= tolerance, "{ha} against {hb}");
            }
        }
        assert!(
            a.header.min_height > 400.0 && a.header.max_height < 1_600.0,
            "{:?}",
            a.header
        );
    }

    /// A missing elevation tile is ground at the ellipsoid; one that fails
    /// fails the terrain tile as a failure, not as an absence.
    #[test]
    fn a_missing_image_is_ground_and_a_failed_one_is_asked_again() {
        let mut images = Images::new(256, 8);
        images.missing = vec![ImageryCoord {
            level: 2,
            x: 2,
            y: 1,
        }];
        images.failing = vec![ImageryCoord {
            level: 2,
            x: 0,
            y: 1,
        }];
        let source = RgbTerrainSource::new(Arc::new(images), RgbEncoding::Terrarium);
        // Level 2's vertices read image level 2. Tile (2, 4, 2) spans
        // 0°..45°E, 0°..45°N: image tile (2, 2, 1) entirely.
        assert_eq!(source.image_level(2), Some(2));
        let flat = tile(&source, TileCoord::new(2, 4, 2));
        assert!(flat.header.min_height.abs() < 1e-3 && flat.header.max_height < 1_600.0);
        let failed =
            futures_executor::block_on(source.fetch_tile(TileCoord::new(2, 0, 2))).unwrap_err();
        assert!(!failed.is_absence(), "{failed}");
        let deep =
            futures_executor::block_on(source.fetch_tile(TileCoord::new(12, 0, 0))).unwrap_err();
        assert!(deep.is_absence(), "deeper than the images: not served");
    }
}
