// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Raster imagery overlays: providers, tiling schemes, and the
//! geometry↔imagery mapping.
//!
//! Imagery is a capability INDEPENDENT of geometry — its own providers, its
//! own 2D quadtree, its own fetches — that crosses geometry at exactly one
//! seam: the [`OverlayAttachment`] computed per decoded geometry tile (which
//! imagery tiles drape it, with which texture coordinates). Imagery tiles
//! are shared N:M between geometry tiles, which is why they are referenced
//! by [`ImageryCoord`] rather than embedded.
//!
//! Everything here is pure except [`ImageryProvider::fetch_tile`], which
//! goes through the same [`TileFetcher`] abstraction as geometry content —
//! so local files, plain HTTP and `tuile-cesium-ion` all work unchanged.

use crate::content::{DecodedTexture, DecodedTileContent};
use crate::fetch::{FetchError, Fetched, TileFetcher};
use crate::geo::{ecef_to_geodetic, Geodetic, WGS84_A};
use crate::math::Obb;
use crate::storage::ContentStore;
use async_trait::async_trait;
use bytes::Bytes;
use glam::DVec3;
use std::sync::Arc;
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum RasterError {
    #[error("fetch: {0}")]
    Fetch(#[from] FetchError),
    #[error("image decode: {0}")]
    Image(String),
    #[error("invalid imagery url: {0}")]
    InvalidUrl(#[from] url::ParseError),
    /// The provider could not address or serve this tile, and the reason is
    /// neither a transport failure nor a decode failure.
    ///
    /// Asking for a level a provider does not publish, or a token it refused,
    /// is not an "image decode" problem — and reporting it as one sends the
    /// reader to the wrong half of the system. Bing's connector predates this
    /// variant and still folds such cases into `Image`.
    #[error("imagery provider: {0}")]
    Provider(String),
    /// The tile is not here yet and is still being fetched: whoever asks
    /// again may find it. Not a failure of the tile: nobody said that it
    /// cannot be had.
    ///
    /// For a provider that knows it. No fetcher of this workspace produces
    /// it yet: a fetch that ends on its own time limit, or on an origin's
    /// answer that the tile is not ready, comes back as
    /// [`RasterError::Fetch`], a failure.
    #[error("still under way: {0}")]
    UnderWay(String),
}

/// Address of an imagery tile in its provider's quadtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageryCoord {
    pub level: u32,
    pub x: u64,
    pub y: u64,
}

/// What makes one composed drape different from another: the imagery that went
/// into it, in order, and the size it was composed at.
///
/// **The identity has to be computable from both sides of the fetch.** A
/// consumer that already holds a composed drape wants to skip downloading and
/// decoding its layers, and it can only decide that before asking for them —
/// from the coords it is *about* to request. The same function, run afterwards
/// over the layers that actually arrived, has to produce the same number, or
/// the two halves would never recognise each other.
///
/// The two agree whenever every requested tile was served as requested. They
/// differ when a layer was substituted by a coarser one, or dropped as
/// invisible — and that difference is safe in one direction only, which is the
/// direction it happens in: the before-key simply fails to match anything, so
/// the layers are fetched as they always were. It can never name a drape that
/// was composed from different pixels, because a stored identity was itself
/// produced by this function over the layers that composed it.
pub fn drape_identity(coords: impl IntoIterator<Item = ImageryCoord>, composed_at: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    composed_at.hash(&mut hasher);
    for coord in coords {
        coord.level.hash(&mut hasher);
        coord.x.hash(&mut hasher);
        coord.y.hash(&mut hasher);
    }
    hasher.finish()
}

/// The bit of [`ImageryLayer::source`] that marks a tile of a **substitute**
/// layer (`docs/explorations/imagery-layer-substitution.md`): the other half
/// of its identity, so a substitute tile never shares a texture, a cache
/// entry or a drape identity with the source tile of the same coord. The
/// rest of the number is the imagery generation, as for any layer.
pub const SUBSTITUTE_SOURCE: u32 = 0x8000_0000;

/// The bit of [`ImageryLayer::source`] that marks a tile of an **upper
/// ground layer**: ground draped above the base imagery and kept apart from
/// it (any layer but `LayerId(0)` and its substitute — the night lights), so
/// that its tile never shares a texture or a cache entry with a base tile of
/// the same coord. The rest of the number is the layer's imagery
/// generation, as for any layer.
pub const UPPER_SOURCE: u32 = 0x4000_0000;

/// [`drape_identity`], for a drape of `layer`: the same number for the base
/// layer, `LayerId(0)` — every drape there was before substitutes and upper
/// ground layers — and, for any other layer (a substitute, an upper ground
/// layer), that
/// number mixed with the layer, so two drapes of one tile at one level
/// never share an identity.
pub fn drape_identity_of(
    layer: crate::budget::LayerId,
    coords: impl IntoIterator<Item = ImageryCoord>,
    composed_at: u32,
) -> u64 {
    let base = drape_identity(coords, composed_at);
    if layer != crate::budget::LayerId(0) {
        // FNV-1a's step over the layer: cheap, fixed, and a bijection of
        // `base` for a given layer.
        (base ^ u64::from(layer.0)).wrapping_mul(0x0100_0000_01b3)
    } else {
        base
    }
}

/// A geographic rectangle, radians, WGS84. No antimeridian crossing in v1
/// (split rectangles upstream).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoRect {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl GeoRect {
    pub fn width(&self) -> f64 {
        (self.east - self.west).max(0.0)
    }
    pub fn height(&self) -> f64 {
        (self.north - self.south).max(0.0)
    }
}

pub use crate::template::{AxisOrder, LevelFormat, TileTemplate};

/// The latitude Web Mercator stops at, `2·atan(e^π) − π/2` — the one that
/// makes the projected world square.
///
/// Written to full double precision rather than rounded, because it is used in
/// both directions: `to_normalized` clamps to it and `from_normalized` produces
/// it, and a truncated constant makes the pair disagree by a few metres at the
/// top of the map. That difference is invisible in a picture and very visible
/// in a round-trip assertion, which is how it was found.
pub const MERCATOR_MAX_LAT: f64 = 1.484_422_229_745_332_4;

/// Map projection of an imagery layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    /// EPSG:3857, the slippy-map standard. One root tile.
    WebMercator,
    /// EPSG:4326 (geographic / equirectangular). Two root tiles side by side.
    Geographic,
}

impl Projection {
    /// Projects to normalized \[0,1\]² map space; (0,0) is the north-west
    /// corner (image convention: v grows southward).
    pub fn to_normalized(&self, g: Geodetic) -> (f64, f64) {
        use std::f64::consts::{FRAC_PI_4, PI, TAU};
        let x = (g.lon + PI) / TAU;
        let y = match self {
            Projection::WebMercator => {
                let lat = g.lat.clamp(-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT);
                let merc = libm::log(libm::tan(FRAC_PI_4 + lat / 2.0));
                0.5 - merc / TAU
            }
            Projection::Geographic => 0.5 - g.lat / PI,
        };
        (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
    }

    /// Inverse of [`Projection::to_normalized`], at height 0.
    ///
    /// Not an exact inverse at the poles, and cannot be: `to_normalized`
    /// *clamps* latitudes past the Mercator limit onto the edge of the square,
    /// which throws the excess away. Round-tripping such a latitude returns the
    /// limit — which is what the clamp meant, and what every consumer here wants.
    pub fn from_normalized(&self, x: f64, y: f64) -> Geodetic {
        use std::f64::consts::{FRAC_PI_2, PI, TAU};
        let lon = x * TAU - PI;
        let lat = match self {
            Projection::WebMercator => 2.0 * libm::atan(libm::exp((0.5 - y) * TAU)) - FRAC_PI_2,
            Projection::Geographic => (0.5 - y) * PI,
        };
        Geodetic {
            lon,
            lat,
            height: 0.0,
        }
    }
}

/// A quadtree tiling scheme over a projection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TilingScheme {
    pub projection: Projection,
    /// Tiles across at level 0 (1 for WebMercator, 2 for Geographic).
    pub root_tiles_x: u64,
    pub root_tiles_y: u64,
    /// Texture size of one tile, pixels.
    pub tile_size: u32,
    /// Shallowest level the source actually serves. 0 for most schemes; some
    /// providers (Bing: empty quadkey at level 0 is invalid) start at 1, so
    /// draping must never pick a tile shallower than this.
    pub minimum_level: u32,
    pub maximum_level: u32,
}

impl TilingScheme {
    pub fn web_mercator() -> Self {
        Self {
            projection: Projection::WebMercator,
            root_tiles_x: 1,
            root_tiles_y: 1,
            tile_size: 256,
            minimum_level: 0,
            maximum_level: 19,
        }
    }

    pub fn geographic() -> Self {
        Self {
            projection: Projection::Geographic,
            root_tiles_x: 2,
            root_tiles_y: 1,
            tile_size: 256,
            minimum_level: 0,
            maximum_level: 19,
        }
    }

    /// The same grid, its tiles `pixels` wide: 512 for a server that cuts
    /// its tiles so. The level a drape picks follows the texels a tile
    /// carries, so a 512-pixel tile is chosen one level shallower than a
    /// 256-pixel one for the same sharpness.
    #[must_use]
    pub fn with_tile_size(mut self, pixels: u32) -> Self {
        self.tile_size = pixels.max(1);
        self
    }

    /// The same grid, served from level `shallowest` to level `deepest`.
    #[must_use]
    pub fn with_levels(mut self, shallowest: u32, deepest: u32) -> Self {
        self.minimum_level = shallowest.min(deepest);
        self.maximum_level = deepest;
        self
    }

    /// How many tiles span the world at `level`, as `(columns, rows)`.
    ///
    /// The shift is bounded rather than left to wrap. A level of 64 or more
    /// would shift a `u64` by its own width — a panic in debug and a masked,
    /// silently wrong answer in release. No served scheme comes near that, but
    /// the level here is arithmetic on a camera altitude, and that is exactly
    /// the kind of input that arrives absurd once.
    pub fn tiles_at(&self, level: u32) -> (u64, u64) {
        let shift = level.min(Self::MAX_LEVEL);
        (self.root_tiles_x << shift, self.root_tiles_y << shift)
    }

    /// The deepest level the arithmetic stays exact at.
    ///
    /// A tile count is `root << level`, and a mosaic multiplies two of them, so
    /// the product is what binds: at level 31 the world is `2^62` tiles, still
    /// inside a `u64`; at 32 it is not. Twelve levels past anything a provider
    /// serves, and nothing has to be signed or arbitrary-precision to hold it.
    pub const MAX_LEVEL: u32 = 31;

    /// The \[0,1\]² extent of a tile (x0, y0, x1, y1).
    pub fn tile_extent(&self, c: ImageryCoord) -> (f64, f64, f64, f64) {
        let (nx, ny) = self.tiles_at(c.level);
        let w = 1.0 / nx as f64;
        let h = 1.0 / ny as f64;
        (
            c.x as f64 * w,
            c.y as f64 * h,
            (c.x + 1) as f64 * w,
            (c.y + 1) as f64 * h,
        )
    }

    /// The geographic rectangle an imagery tile covers.
    ///
    /// [`TilingScheme::tile_extent`] read back through the projection. The
    /// latitude mapping is nonlinear under Web Mercator but strictly monotone,
    /// so the corners of the normalized extent are the corners of the rectangle
    /// and no sampling in between is needed.
    ///
    /// This is what makes an imagery tile placeable *on its own*, without
    /// reference to whatever geometry happens to be draped in it — which is the
    /// whole point of sharing one reprojected texture between the many geometry
    /// tiles it covers.
    pub fn tile_rect(&self, c: ImageryCoord) -> GeoRect {
        let (x0, y0, x1, y1) = self.tile_extent(c);
        let nw = self.projection.from_normalized(x0, y0);
        let se = self.projection.from_normalized(x1, y1);
        GeoRect {
            west: nw.lon,
            north: nw.lat,
            east: se.lon,
            south: se.lat,
        }
    }

    /// Picks the level where one imagery texel roughly covers
    /// `rect.width / target_texels` of the map — i.e. the rect is sampled by
    /// about `target_texels` texels across. Clamped to `maximum_level`.
    pub fn level_for_rectangle(&self, rect: &GeoRect, target_texels: f64) -> u32 {
        use std::f64::consts::TAU;
        let frac = (rect.width() / TAU).max(1e-12);
        let texels_needed = target_texels.max(1.0);
        // texels across the rect at level L:
        //   frac * root_x * 2^L * tile_size
        let across = frac * self.root_tiles_x as f64 * self.tile_size as f64;
        // libm: a level of its own on one target would be another drape.
        let ideal = libm::log2(texels_needed / across).ceil().max(0.0) as u32;
        ideal.min(self.maximum_level)
    }

    /// All tiles of `level` intersecting `rect`.
    /// The inclusive tile index range `(x0, x1, y0, y1)` covering `rect` at
    /// `level`.
    ///
    /// Arithmetic only — no allocation and no iteration, whatever the rectangle
    /// or the level. That matters more than it looks: the range can be
    /// astronomically wide, and anything that walks it pays for every tile.
    pub fn tile_range(&self, rect: &GeoRect, level: u32) -> (u64, u64, u64, u64) {
        let nw = self.projection.to_normalized(Geodetic {
            lon: rect.west,
            lat: rect.north,
            height: 0.0,
        });
        let se = self.projection.to_normalized(Geodetic {
            lon: rect.east,
            lat: rect.south,
            height: 0.0,
        });
        let (nx, ny) = self.tiles_at(level);
        let clamp_tile = |v: f64, n: u64| -> u64 { ((v * n as f64) as u64).min(n - 1) };
        (
            clamp_tile(nw.0, nx),
            clamp_tile(se.0.max(nw.0), nx),
            clamp_tile(nw.1, ny),
            clamp_tile(se.1.max(nw.1), ny),
        )
    }

    /// Every tile covering `rect` at `level`, one entry each.
    ///
    /// The cost is the number of tiles, and that number is `4^(level - rect's
    /// own level)` — a continent-sized rectangle at level 19 is on the order of
    /// a billion entries, which is not a slow call but a hung process. Ask
    /// [`TilingScheme::tile_range`] instead whenever the extent is all that is
    /// wanted, and never call this at a level you have not bounded.
    pub fn tiles_in_rectangle(&self, rect: &GeoRect, level: u32) -> Vec<ImageryCoord> {
        let (x0, x1, y0, y1) = self.tile_range(rect, level);
        let mut out = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
        for y in y0..=y1 {
            for x in x0..=x1 {
                out.push(ImageryCoord { level, x, y });
            }
        }
        out
    }

    /// The deepest single imagery tile that fully contains `rect`. Used for
    /// simple single-texture draping: one imagery tile covers a whole
    /// geometry tile (coarser than per-tile multi-texturing, but no atlas).
    pub fn containing_tile(&self, rect: &GeoRect) -> ImageryCoord {
        let mut best = ImageryCoord {
            level: 0,
            x: 0,
            y: 0,
        };
        // Level 0 may itself have several root tiles; start from the level
        // where the rect first fits in one tile.
        for level in 0..=self.maximum_level {
            let tiles = self.tiles_in_rectangle(rect, level);
            if tiles.len() == 1 {
                best = tiles[0];
            } else {
                break;
            }
        }
        if best.level < self.minimum_level {
            // The natural containing level is shallower than this source
            // serves (e.g. a coarse geographic geometry tile straddles two
            // Web-Mercator tiles in latitude, so it only "fits" at level 0,
            // which Bing has no tile for). Drop to the minimum level and take
            // the tile covering the rect's centre; the geometry tile may
            // overflow it slightly and `uvs_for_positions` clamps the overflow.
            best = self.tile_at_center(rect, self.minimum_level);
        }
        best
    }

    /// The tile at `level` whose extent contains the rectangle's centre.
    fn tile_at_center(&self, rect: &GeoRect, level: u32) -> ImageryCoord {
        let (nx, ny) = self.tiles_at(level);
        let (u, v) = self.projection.to_normalized(Geodetic {
            lon: 0.5 * (rect.west + rect.east),
            lat: 0.5 * (rect.south + rect.north),
            height: 0.0,
        });
        ImageryCoord {
            level,
            x: ((u * nx as f64) as u64).min(nx - 1),
            y: ((v * ny as f64) as u64).min(ny - 1),
        }
    }

    /// Matched-LOD mosaic of every imagery tile covering `rect`: the level is
    /// chosen so the rectangle is sampled by ~`target_texels` texels across
    /// (clamped to the served range and coarsened until at most `max_tiles`
    /// tiles), and ALL overlapping tiles are returned. A geometry tile
    /// straddling an imagery-tile boundary (the prime meridian is one at every
    /// Web-Mercator level) is thus fully covered — no coarse single-tile
    /// fallback, no seam. This is how Cesium's `ImageryLayer` drapes terrain.
    pub fn mosaic_for_rectangle(
        &self,
        rect: &GeoRect,
        target_texels: f64,
        max_tiles: u32,
    ) -> ImageryMosaic {
        let level = self.level_for_rectangle(rect, target_texels);
        self.mosaic_at_level(rect, level, max_tiles)
    }

    /// The imagery level whose texel spacing best matches `texel_spacing`
    /// meters at `lat` (radians) — Cesium's `getLevelWithMaximumTexelSpacing`.
    /// Pass a terrain tile's geometric error to tie imagery detail to terrain
    /// detail (the imagery is as sharp as the geometry it drapes, no sharper).
    pub fn level_for_texel_spacing(&self, texel_spacing: f64, lat: f64) -> u32 {
        use std::f64::consts::TAU;
        let lat_factor = match self.projection {
            Projection::WebMercator => libm::cos(lat),
            Projection::Geographic => 1.0,
        };
        let level_zero_spacing =
            WGS84_A * TAU * lat_factor / (self.tile_size as f64 * self.root_tiles_x as f64);
        let ratio = level_zero_spacing / texel_spacing.max(1.0e-3);
        let level = libm::log2(ratio).round().max(0.0) as u32;
        level.clamp(self.minimum_level, self.maximum_level)
    }

    /// The mosaic covering `rect` at exactly `level` (clamped to the served
    /// range), coarsened a step at a time until it fits in `max_tiles`.
    ///
    /// # The bounds are computed, never enumerated
    ///
    /// This used to call [`TilingScheme::tiles_in_rectangle`] and take the min
    /// and max of the result — building a list of every tile in the rectangle
    /// in order to read its two corners. The level asked for comes from the
    /// camera's altitude while the rectangle comes from the terrain tile, and
    /// on a zoom-out those two disagree wildly: a level-3 tile's rectangle at
    /// level 18 is about `10^9` tiles. Allocating and filling that list froze
    /// the geometry server mid-traversal, which left the consumer holding the
    /// selection from before the zoom — a handful of deep tiles covering a
    /// postage stamp of ground, and black everywhere else. It took two days to
    /// find because the symptom is in the picture and the cause is in a `Vec`.
    ///
    /// The count is also `u64` here. It was `u32`, which silently wraps in
    /// release: a rectangle wide enough could wrap to a small number and be
    /// accepted as fitting.
    pub fn mosaic_at_level(&self, rect: &GeoRect, level: u32, max_tiles: u32) -> ImageryMosaic {
        let mut level = level.clamp(self.minimum_level, self.maximum_level);
        loop {
            let (x0, x1, y0, y1) = self.tile_range(rect, level);
            let cols = x1 - x0 + 1;
            let rows = y1 - y0 + 1;
            if cols.saturating_mul(rows) <= u64::from(max_tiles) || level <= self.minimum_level {
                return ImageryMosaic {
                    level,
                    x0,
                    y0,
                    // Bounded by `max_tiles` above, except at the minimum level
                    // where the whole world is a handful of tiles either way.
                    cols: cols.min(u64::from(u32::MAX)) as u32,
                    rows: rows.min(u64::from(u32::MAX)) as u32,
                };
            }
            level -= 1; // too many tiles for one drape — coarsen a step
        }
    }

    /// Normalized `(x0, y0, x1, y1)` extent a mosaic covers.
    pub fn mosaic_extent(&self, m: &ImageryMosaic) -> (f64, f64, f64, f64) {
        let (nx, ny) = self.tiles_at(m.level);
        (
            m.x0 as f64 / nx as f64,
            m.y0 as f64 / ny as f64,
            (m.x0 + u64::from(m.cols)) as f64 / nx as f64,
            (m.y0 + u64::from(m.rows)) as f64 / ny as f64,
        )
    }

    /// UVs of ECEF-rebased positions within an arbitrary normalized extent
    /// (a mosaic's union), v growing southward; clamped to `[0,1]`.
    pub fn uvs_in_extent(
        &self,
        positions: &[[f32; 3]],
        origin: DVec3,
        ext: (f64, f64, f64, f64),
    ) -> Vec<[f32; 2]> {
        let (x0, y0, x1, y1) = ext;
        let w = (x1 - x0).max(1e-15);
        let h = (y1 - y0).max(1e-15);
        positions
            .iter()
            .map(|p| {
                let ecef = origin + DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
                let (x, y) = self.projection.to_normalized(ecef_to_geodetic(ecef));
                [
                    (((x - x0) / w).clamp(0.0, 1.0)) as f32,
                    (((y - y0) / h).clamp(0.0, 1.0)) as f32,
                ]
            })
            .collect()
    }

    /// Texture coordinates of ECEF-rebased positions within one imagery
    /// tile. (0,0) = tile north-west corner, v grows southward (image
    /// convention); values outside \[0,1\] mean the vertex falls outside the
    /// tile (clamped).
    pub fn uvs_for_positions(
        &self,
        positions: &[[f32; 3]],
        origin: DVec3,
        tile: ImageryCoord,
    ) -> Vec<[f32; 2]> {
        let (x0, y0, x1, y1) = self.tile_extent(tile);
        let w = (x1 - x0).max(1e-15);
        let h = (y1 - y0).max(1e-15);
        positions
            .iter()
            .map(|p| {
                let ecef = origin + DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
                let (x, y) = self.projection.to_normalized(ecef_to_geodetic(ecef));
                [
                    (((x - x0) / w).clamp(0.0, 1.0)) as f32,
                    (((y - y0) / h).clamp(0.0, 1.0)) as f32,
                ]
            })
            .collect()
    }
}

/// A rectangular block of imagery tiles at one level, covering a geometry
/// tile's extent — the matched-LOD mosaic from [`TilingScheme::mosaic_for_rectangle`].
#[derive(Debug, Clone)]
pub struct ImageryMosaic {
    pub level: u32,
    pub x0: u64,
    pub y0: u64,
    pub cols: u32,
    pub rows: u32,
}

impl ImageryMosaic {
    /// The tiles, row-major NW→SE — the order [`stitch_mosaic`] expects.
    /// The coverage rectangles of every tile in this mosaic, in the geometry
    /// tile's uv space, **sharing exact edges**.
    ///
    /// Returned in the same order as [`ImageryMosaic::tiles`], so the two zip.
    ///
    /// # Why this is not computed per layer
    ///
    /// Because two neighbours must agree *to the bit*, and independently
    /// derived numbers do not. Computing each rectangle from geographic
    /// coordinates rounds the shared edge twice — once as one tile's east, once
    /// as the next tile's west — and an `f32` apart is enough: the shader tests
    /// the mask against a uv interpolated per fragment, so a fragment landing
    /// between the two values is covered by neither and shows whatever is under
    /// the mosaic. On screen that is a hairline grid over otherwise perfect
    /// imagery, and it was reported as one.
    ///
    /// So the edges are **chained**: each tile's west edge *is* the previous
    /// tile's east edge, the same float, never recomputed. The reference
    /// implementation does exactly this (`ImageryLayer.js`, `minU = maxU`), and
    /// it is why its mask — identical to ours, down to the branch-free `step` —
    /// leaves no gap.
    ///
    /// The outer edges are forced to `0.0` and `1.0` for the same reason,
    /// stated the same way there: "rounding errors" must not "make the last
    /// image fall shy of the edge of the terrain tile".
    ///
    /// `rect` is the geometry tile's rectangle, `scheme` the one this mosaic is
    /// indexed in.
    pub fn coverage(&self, scheme: &TilingScheme, rect: &GeoRect) -> Vec<[f32; 4]> {
        let (tw, th) = (rect.width().max(1e-15), rect.height().max(1e-15));

        // The column edges, chained: `cols + 1` values, the first exactly 0 and
        // the last exactly 1.
        let mut west = Vec::with_capacity(self.cols as usize + 1);
        west.push(0.0f32); // replaced below; the reach is applied to the ends
        for i in 0..self.cols {
            let coord = ImageryCoord {
                level: self.level,
                x: self.x0 + u64::from(i),
                y: self.y0,
            };
            west.push((((scheme.tile_rect(coord).east - rect.west) / tw) as f32).clamp(0.0, 1.0));
        }
        west[0] = -EDGE_REACH;
        *west.last_mut().expect("cols + 1 edges") = 1.0 + EDGE_REACH;

        // And the row edges. v grows southward, so a row's top edge is measured
        // from the tile's north.
        let mut north = Vec::with_capacity(self.rows as usize + 1);
        north.push(0.0f32); // idem
        for j in 0..self.rows {
            let coord = ImageryCoord {
                level: self.level,
                x: self.x0,
                y: self.y0 + u64::from(j),
            };
            north
                .push((((rect.north - scheme.tile_rect(coord).south) / th) as f32).clamp(0.0, 1.0));
        }
        north[0] = -EDGE_REACH;
        *north.last_mut().expect("rows + 1 edges") = 1.0 + EDGE_REACH;

        let mut out = Vec::with_capacity((self.cols * self.rows) as usize);
        for j in 0..self.rows as usize {
            for i in 0..self.cols as usize {
                out.push([west[i], north[j], west[i + 1], north[j + 1]]);
            }
        }
        out
    }

    pub fn tiles(&self) -> Vec<ImageryCoord> {
        let mut out = Vec::with_capacity((self.cols * self.rows) as usize);
        for j in 0..self.rows {
            for i in 0..self.cols {
                out.push(ImageryCoord {
                    level: self.level,
                    x: self.x0 + u64::from(i),
                    y: self.y0 + u64::from(j),
                });
            }
        }
        out
    }

    /// How many tiles the mosaic binds. `u64` because a mosaic straight off
    /// [`TilingScheme::tile_range`] is only bounded once it has been coarsened
    /// — and a `u32` product wraps in release, turning "far too many" into a
    /// small number that looks acceptable.
    pub fn tile_count(&self) -> u64 {
        u64::from(self.cols).saturating_mul(u64::from(self.rows))
    }
}

/// Stitches mosaic tiles (row-major NW→SE, each ≤ `tile_size`²) into one RGBA8
/// texture laid out as a `cols × rows` grid. Tiles smaller than `tile_size`
/// are copied into the top-left of their cell. A tile that does not carry
/// RGBA8 leaves its cell the stand-in slate, never black.
pub fn stitch_mosaic(
    tiles: &[DecodedTexture],
    cols: u32,
    rows: u32,
    tile_size: u32,
) -> DecodedTexture {
    let ts = tile_size as usize;
    let w = cols as usize * ts;
    let h = rows as usize * ts;
    let mut rgba8 = vec![0u8; w * h * 4];
    for (idx, tex) in tiles.iter().enumerate() {
        let ci = (idx % cols as usize) * ts;
        let cj = (idx / cols as usize) * ts;
        let tw = (tex.width as usize).min(ts);
        let th = (tex.height as usize).min(ts);
        let Some(pixels) = tex.rgba8() else {
            for row in 0..ts {
                let dst = ((cj + row) * w + ci) * 4;
                rgba8[dst..dst + ts * 4]
                    .as_chunks_mut::<4>()
                    .0
                    .fill(crate::content::STAND_IN_RGBA);
            }
            continue;
        };
        for row in 0..th {
            let src = row * tex.width as usize * 4;
            let dst = ((cj + row) * w + ci) * 4;
            rgba8[dst..dst + tw * 4].copy_from_slice(&pixels[src..src + tw * 4]);
        }
    }
    DecodedTexture::from_rgba8(w as u32, h as u32, rgba8)
}

/// Resamples an imagery texture from its source projection (covering
/// `src_extent` in normalized projection coords) into a **geographic**-spaced
/// texture over `rect` (radians) — Cesium's `reprojectToGeographic`, on the
/// CPU. Draping the result with linear lon/lat UVs ([`uvs_geographic`]) is then
/// correct on geographic terrain: no Web-Mercator twist, and latitudes past
/// the projection's limit clamp to its edge row (a smooth polar cap, no
/// pinwheel of stretched meridian wedges).
///
/// Only RGBA8 resamples: block-compressed texels are encoded after
/// reprojection, never before, and are returned as they are.
pub fn reproject_to_geographic(
    src: &DecodedTexture,
    src_extent: (f64, f64, f64, f64),
    rect: &GeoRect,
    projection: Projection,
) -> DecodedTexture {
    let Some(pixels) = src.rgba8() else {
        return src.clone();
    };
    let (w, h) = (src.width.max(1), src.height.max(1));
    let (x0, y0, x1, y1) = src_extent;
    let sw = (x1 - x0).max(1e-15);
    let sh = (y1 - y0).max(1e-15);
    let denom_x = (w - 1).max(1) as f64;
    let denom_y = (h - 1).max(1) as f64;
    // A projection's x is its longitude's alone and its y its latitude's
    // ([`Projection::to_normalized`]): the source texels a column reads and
    // those a row reads are found once each, not once a texel — the texels
    // are the ones a texel-by-texel walk writes.
    let columns: Vec<Span> = (0..w)
        .map(|col| {
            let lon = rect.west + (col as f64 / denom_x) * (rect.east - rect.west);
            let (mx, _) = projection.to_normalized(Geodetic {
                lon,
                lat: 0.0,
                height: 0.0,
            });
            span(((mx - x0) / sw).clamp(0.0, 1.0), src.width)
        })
        .collect();
    let line = (w * 4) as usize;
    let mut rgba8 = vec![0u8; line * h as usize];
    // The two source rows a row is mixed from, their columns mixed already. The
    // next row mostly needs one of them again, or both.
    let mut above = Across::none(line);
    let mut below = Across::none(line);
    for (row, out) in rgba8.chunks_exact_mut(line).enumerate() {
        let lat = rect.north - (row as f64 / denom_y) * (rect.north - rect.south);
        let (_, my) = projection.to_normalized(Geodetic {
            lon: 0.0,
            lat,
            height: 0.0,
        });
        let (first, second, down) = span(((my - y0) / sh).clamp(0.0, 1.0), src.height);
        if above.row != Some(first) && below.row == Some(first) {
            std::mem::swap(&mut above, &mut below);
        }
        above.mix(first, pixels, &columns);
        below.mix(second, pixels, &columns);
        for ((byte, a), b) in out.iter_mut().zip(&above.rgba8).zip(&below.rgba8) {
            *byte = lerp(*a, *b, down);
        }
    }
    DecodedTexture::from_rgba8(w, h, rgba8)
}

/// One row of a source texture, sampled at the columns of the one made from it.
struct Across {
    /// Which row. None before the first.
    row: Option<u32>,
    rgba8: Vec<u8>,
}

impl Across {
    fn none(line: usize) -> Self {
        Self {
            row: None,
            rgba8: vec![0; line],
        }
    }

    /// `pixels` are as wide as there are `columns`.
    fn mix(&mut self, row: u32, pixels: &[u8], columns: &[Span]) {
        if self.row.replace(row) == Some(row) {
            return;
        }
        let line = self.rgba8.len();
        let texels = pixels[row as usize * line..][..line].as_chunks::<4>().0;
        for (texel, (a, b, t)) in self.rgba8.as_chunks_mut::<4>().0.iter_mut().zip(columns) {
            *texel = mix(texels[*a as usize], texels[*b as usize], *t);
        }
    }
}

/// The two texels a coordinate falls between along an axis, and how far
/// from the first.
type Span = (u32, u32, f32);

/// The [`Span`] of `u` in \[0, 1\] along an axis of `n` texels.
fn span(u: f64, n: u32) -> Span {
    let f = u * (n.saturating_sub(1)) as f64;
    let a = f.floor() as u32;
    let b = (a + 1).min(n - 1);
    (a, b, (f - a as f64) as f32)
}

fn lerp(a: u8, b: u8, f: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * f) as u8
}

fn mix(a: [u8; 4], b: [u8; 4], f: f32) -> [u8; 4] {
    [
        lerp(a[0], b[0], f),
        lerp(a[1], b[1], f),
        lerp(a[2], b[2], f),
        lerp(a[3], b[3], f),
    ]
}

/// The four texels of `pixels` (`width` a row) at `column` and `row`, mixed.
fn blend(width: u32, pixels: &[u8], (x0, x1, tx): Span, (y0, y1, ty): Span) -> [u8; 4] {
    let texel = |x: u32, y: u32| {
        let i = ((y * width + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    let top = mix(texel(x0, y0), texel(x1, y0), tx);
    let bottom = mix(texel(x0, y1), texel(x1, y1), tx);
    mix(top, bottom, ty)
}

/// Samples RGBA8 pixels `(width, height, pixels)` at `(u, v)`.
fn bilinear((width, height, pixels): (u32, u32, &[u8]), u: f64, v: f64) -> [u8; 4] {
    blend(width, pixels, span(u, width), span(v, height))
}

/// Per-vertex UVs mapping ECEF positions **linearly** into a geographic
/// rectangle (radians) — for draping a [`reproject_to_geographic`] texture.
/// `v` grows southward (north = 0).
pub fn uvs_geographic(positions: &[[f32; 3]], origin: DVec3, rect: &GeoRect) -> Vec<[f32; 2]> {
    let dw = (rect.east - rect.west).max(1e-12);
    let dh = (rect.north - rect.south).max(1e-12);
    positions
        .iter()
        .map(|p| {
            let ecef = origin + DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
            let g = ecef_to_geodetic(ecef);
            [
                (((g.lon - rect.west) / dw).clamp(0.0, 1.0)) as f32,
                (((rect.north - g.lat) / dh).clamp(0.0, 1.0)) as f32,
            ]
        })
        .collect()
}

/// Geographic extent of a world-space OBB (corner sampling — fine for tile
/// volumes, which are small relative to the globe; antimeridian-crossing
/// volumes are out of v1 scope).
pub fn rectangle_from_obb(obb: &Obb) -> GeoRect {
    let mut rect = GeoRect {
        west: f64::INFINITY,
        south: f64::INFINITY,
        east: f64::NEG_INFINITY,
        north: f64::NEG_INFINITY,
    };
    for corner in obb.corners() {
        let g = ecef_to_geodetic(corner);
        rect.west = rect.west.min(g.lon);
        rect.east = rect.east.max(g.lon);
        rect.south = rect.south.min(g.lat);
        rect.north = rect.north.max(g.lat);
    }
    rect
}

/// The masking and blending rule, as a shader, for any backend that wants it.
///
/// The companion of [`imagery_layer_table`]: that function packs the table,
/// this consumes one slot of it. Kept here so the two cannot drift.
pub const WGSL: &str = include_str!("raster.wgsl");

/// The fewest slots a drape can be correct with.
///
/// A geometry tile draped one level finer than its own geometric error
/// straddles up to a 3×3 block of imagery tiles. Below this the mosaic has to
/// coarsen exactly those tiles, which is neighbours disagreeing about their
/// level — and that disagreement is what makes them differ in colour, the
/// symptom this whole model exists to remove.
pub const MIN_IMAGERY_SLOTS: u32 = 9;

/// The most a mosaic can usefully spend, unless the host says otherwise
/// ([`imagery_slots_capped`]).
///
/// **This is a rendering-cost decision, not a device one.** The blend is
/// branch-free on purpose — a coverage test that skipped the fetch would
/// diverge the control flow a `textureSample` sits in, which shading languages
/// forbid — so *every* slot costs a texture fetch on *every* fragment, whether
/// a layer occupies it or not. The count is therefore linear in fragment cost,
/// and "as many as the device allows" is the wrong answer: Metal reports 128
/// per stage, and a hundred and twenty-eight fetches a fragment would cost far
/// more than the coarsening it saves.
///
/// 5×5 is a tile draped *two* levels finer than its match. Past that the mosaic
/// is asking for imagery at a scale nobody is looking at — a coarse backdrop
/// tile under a close camera, which is drawn behind the selection and never
/// seen sharp.
///
/// This is the default for a host that states no ceiling, a desktop's: 5×5 and
/// the floor. A handheld asks for [`MIN_IMAGERY_SLOTS`], the 3×3 floor, through
/// [`imagery_slots_capped`] (the viewer's `Profile::handheld` does). Measured on
/// an iPhone 12 Pro Max (Metal reports 96), continuous orbit, Instruments: 25
/// slots cost 61–71 ms of GPU a frame, 14–16 fps; 9 slots 17 ms, 40 fps. What
/// a lower ceiling gives up is sharpness, not ground: the mosaic coarsens to
/// fit, or, where the host allows drawing a drape again ([`imagery_passes`]),
/// spills onto further passes.
pub const USEFUL_IMAGERY_SLOTS: u32 = 25;

/// How many imagery slots to build a shader for, given what the device reports,
/// at the default ceiling [`USEFUL_IMAGERY_SLOTS`].
///
/// See [`imagery_slots_capped`].
pub fn imagery_slots(max_sampled_textures_per_stage: u32) -> u32 {
    imagery_slots_capped(max_sampled_textures_per_stage, USEFUL_IMAGERY_SLOTS)
}

/// The textures a tile binds beside its imagery in the ground's fragment
/// stage: its own base colour and its sea texture. What
/// [`imagery_slots_capped`] counts out of the stage before the imagery.
pub const TILE_TEXTURES: u32 = 2;

/// How many imagery slots to build a shader for, given what the device reports
/// and the most the host is willing to pay for.
///
/// Detected rather than written down. The floor is what correctness needs, the
/// ceiling is what the fragment cost allows — `cap`, the host's number — and in
/// between it is whatever the hardware will bind: 16 on WebGL2 and the WebGPU
/// baseline, 128 on Metal. A `cap` below [`MIN_IMAGERY_SLOTS`] is the floor: no
/// host can ask for a drape that disagrees with its neighbours.
///
/// Two texture units are reserved beside the imagery in the same group: the
/// tile's own base colour, and its sea texture (the water mask and what a
/// renderer derives from it).
pub fn imagery_slots_capped(max_sampled_textures_per_stage: u32, cap: u32) -> u32 {
    max_sampled_textures_per_stage
        .saturating_sub(TILE_TEXTURES)
        .clamp(MIN_IMAGERY_SLOTS, cap.max(MIN_IMAGERY_SLOTS))
}

/// How many times a tile may be redrawn to spend layers it could not bind at
/// once.
///
/// The binding limit stops being a limit on *sharpness* here. A drape needing
/// more layers than one draw can bind used to coarsen — every tile of the mosaic
/// stepped back a level until the count fit — and coarsening is not a small loss
/// of sharpness: it makes neighbours disagree about their level, which is what
/// makes them visibly differ in colour.
///
/// The reference implementation does not coarsen. It redraws: a `do … while` over
/// the imagery index, each pass consuming as many layers as the device will bind,
/// the same geometry submitted again with `LESS_OR_EQUAL` depth so it is not
/// rejected by its own first pass, and alpha blending to compose over what is
/// already there — starting from a transparent initial colour so an uncovered
/// fragment keeps the pass beneath it.
///
/// Bounded, because the passes are free of neither vertex work nor draw calls,
/// and because layers are textures somebody uploaded. Four passes is 60 layers on
/// the WebGL2 floor and 100 on Metal — a drape three levels finer than its mesh,
/// which is past what any camera resolves.
pub const MAX_IMAGERY_PASSES: u32 = 4;

/// The most layers one tile may carry, across every pass.
///
/// What a mosaic is allowed to ask for. Beyond this it coarsens, as it always
/// did — the passes move the wall, they do not remove it.
pub fn imagery_layer_budget(slots: u32) -> u32 {
    slots * MAX_IMAGERY_PASSES
}

/// How many passes `layers` layers take at `slots` per pass — at least one, so
/// a tile with no imagery at all still draws its own base colour.
pub fn imagery_passes(layers: usize, slots: u32) -> u32 {
    (layers as u32).div_ceil(slots.max(1)).max(1)
}

/// One imagery texture draped over a geometry tile — **referenced, not owned**.
///
/// This is the type that stops us copying. A geometry tile names the imagery
/// tiles that cover it and says where each one lands in its own uv space; the
/// pixels stay in exactly one place, shared by every geometry tile that names
/// the same [`ImageryCoord`]. Two neighbours therefore cannot disagree about
/// colour or filtering the way they do when each resamples its own copy.
///
/// It follows the shape Cesium's `sampleAndBlend` consumes, because that shape
/// is the minimum a fragment shader needs and no less: a coverage rectangle to
/// How far the mosaic's **outer** edges reach beyond the geometry tile, in its
/// own uv space.
///
/// Interior edges are exact and must stay exact — they are chained, so a
/// neighbour's west edge *is* this tile's east edge and the mask covers the
/// boundary from both sides. The outer edges are a different problem: the uv
/// reaching the fragment shader is **interpolated across the primitive**, and at
/// the very edge of a tile it can land an ULP past 1.0. `step(uv, 1.0)` is then
/// zero, no layer claims the fragment, and what shows is whatever sits under the
/// mosaic.
///
/// That is the hairline grid that survived every other fix: dashed rather than
/// solid, because only the fragments that happen to overshoot are affected, and
/// invisible until the colour under the mosaic stopped being black.
///
/// The reference has the same exposure and never sees it — its `Globe.baseColor`
/// is a dark blue, so a fragment that falls through costs a pixel nobody
/// notices. Reaching past the edge closes it instead.
///
/// A tenth of a pixel on a thousand-pixel tile, and four orders of magnitude
/// above the interpolation error it absorbs.
///
/// It does not absorb multisampling's: a pixel an edge crosses interpolates at
/// its centre, outside the triangle, up to half a pixel's footprint past the
/// edge — far more than this. `blend_layer` clamps the uv to the tile for that.
const EDGE_REACH: f32 = 1.0e-4;

/// mask with, and an affine map into the texture.
#[derive(Debug, Clone)]
pub struct ImageryLayer {
    /// Identity. The upload key on the GPU and the cache key on the CPU — two
    /// geometry tiles naming the same coord must resolve to the same texture.
    pub coord: ImageryCoord,
    /// Which imagery the pixels are from, when a session can hold more than
    /// one: the other half of the identity. **A texture is `(source, coord)`**,
    /// because two imagery sets address the same ground by the same coord.
    ///
    /// Zero for a session with one imagery set, which is most of them. A
    /// source that can be *switched* ([`ImageryProvider::generation`]) stamps
    /// each layer with the generation its pixels were fetched under, so that
    /// while the old picture and the new are both on screen — and they must
    /// be, or the ground goes bare between the two — a consumer never hands a
    /// new tile the old tile's texture because the coord matched.
    pub source: u32,
    /// The pixels, reprojected to geographic spacing over the imagery tile's
    /// own rectangle. Shared; never cloned per geometry tile.
    pub texture: Arc<DecodedTexture>,
    /// The part of the geometry tile's uv space this layer covers, as
    /// `[u_min, v_min, u_max, v_max]`, v growing southward.
    ///
    /// A layer finer than the geometry tile covers a sub-rectangle of it and the
    /// others cover the rest; a layer coarser than it covers all of it. Outside
    /// this rectangle the layer contributes nothing — masking on it is what
    /// lets several layers be blended in one pass without bleeding into each
    /// other.
    pub coverage: [f32; 4],
    /// With [`ImageryLayer::scale`]: `texture_uv = tile_uv * scale + translation`.
    pub translation: [f32; 2],
    pub scale: [f32; 2],
}

impl ImageryLayer {
    /// Places an imagery tile within a geometry tile's uv space.
    ///
    /// Both rectangles are geographic, and both uv spaces are linear in lon/lat
    /// over their own rectangle — which is precisely what reprojecting the
    /// imagery to geographic spacing buys ([`reproject_tile_to_geographic`]).
    /// The map between them is therefore affine, and this is it.
    ///
    /// Nothing here assumes the imagery is finer than the geometry: a coarse
    /// tile containing the geometry places by the same formula, with a scale
    /// below 1 and full coverage.
    pub fn placed(
        coord: ImageryCoord,
        texture: Arc<DecodedTexture>,
        tile: &GeoRect,
        imagery: &GeoRect,
    ) -> Self {
        // The imagery's own share of the tile, in tile uv — the single-layer
        // case, where there is no neighbour to chain an edge with.
        let (tw, th) = (tile.width().max(1e-15), tile.height().max(1e-15));
        // Clamped to the tile, then reaching a hair past wherever it already
        // touches an edge — an interpolated uv can land an ULP outside, and a
        // layer that stops exactly at 1.0 leaves that fragment to the base
        // colour. See [`EDGE_REACH`].
        let reach = |v: f32| {
            if v <= 0.0 {
                -EDGE_REACH
            } else if v >= 1.0 {
                1.0 + EDGE_REACH
            } else {
                v
            }
        };
        let coverage = [
            reach((((imagery.west - tile.west) / tw) as f32).clamp(0.0, 1.0)),
            reach((((tile.north - imagery.north) / th) as f32).clamp(0.0, 1.0)),
            reach((((imagery.east - tile.west) / tw) as f32).clamp(0.0, 1.0)),
            reach((((tile.north - imagery.south) / th) as f32).clamp(0.0, 1.0)),
        ];
        Self::substituted(coord, texture, tile, imagery, coverage)
    }

    /// Places a texture that spans `source` over the ground `covers` asks for.
    ///
    /// The two differ when a provider has no tile at the level wanted and an
    /// ancestor stands in: the pixels span the ancestor's whole rectangle, but
    /// this layer is only responsible for the descendant's share of it — the
    /// siblings covering the rest are placed from the same texture, each masked
    /// to its own quarter. Sampling from the ancestor while masking to the
    /// descendant is how Cesium's `TileImagery` shows a coarse tile under a fine
    /// one, and it is what makes the fallback free: no upsampled copy, no second
    /// generation of filtering, one texture on the GPU however many tiles lean
    /// on it.
    pub fn substituted(
        coord: ImageryCoord,
        texture: Arc<DecodedTexture>,
        tile: &GeoRect,
        source: &GeoRect,
        coverage: [f32; 4],
    ) -> Self {
        let (tw, th) = (tile.width().max(1e-15), tile.height().max(1e-15));
        let (sw, sh) = (source.width().max(1e-15), source.height().max(1e-15));
        // texture_u = (lon - source.west) / sw, and lon = tile.west + u * tw.
        // v grows southward on both sides, hence north rather than south.
        let scale = [(tw / sw) as f32, (th / sh) as f32];
        let translation = [
            ((tile.west - source.west) / sw) as f32,
            ((source.north - tile.north) / sh) as f32,
        ];

        // Edge to edge, and deliberately not inset by half a texel.
        //
        // A half-texel inset was tried here, on the theory that a bilinear fetch
        // at a tile's edge reads two texels from outside it and `ClampToEdge`
        // answers with the wrong ones. It did not remove the seam, and it is an
        // outright deviation from both reference implementations: neither has a
        // half-texel term, a gutter, or padding anywhere in its imagery path —
        // `computeTranslationAndScale` and `_calculateTextureTranslationAndScale`
        // are this same exact affine map and nothing else.
        //
        // It also did active harm. The inset is measured on the *source*
        // texture, so a tile leaning on an ancestor three levels up had its
        // drape displaced by four of its own texels — the substitution case,
        // which is most of the ground during any movement.
        Self {
            coord,
            source: 0,
            texture,
            coverage,
            translation,
            scale,
        }
    }

    /// The same layer, as a picture from imagery `source` — see
    /// [`ImageryLayer::source`].
    #[must_use]
    pub fn from_source(mut self, source: u32) -> Self {
        self.source = source;
        self
    }

    /// Where it sits in its tile's uv square.
    pub fn placement(&self) -> Placement {
        Placement {
            coverage: self.coverage,
            translation: self.translation,
            scale: self.scale,
        }
    }

    /// The same layer, placed in a descendant tile's uv square rather than
    /// its owner's: see [`Placement::through`]. `None` when it covers none
    /// of the descendant.
    pub fn through(&self, uv: crate::budget::UvTransform) -> Option<Self> {
        let p = self.placement().through(uv)?;
        Some(Self {
            coord: self.coord,
            source: self.source,
            texture: Arc::clone(&self.texture),
            coverage: p.coverage,
            translation: p.translation,
            scale: p.scale,
        })
    }

    /// Whether this layer covers any of the geometry tile at all.
    ///
    /// A degenerate coverage rectangle means the two rectangles only touched at
    /// an edge — real, because tile grids are half-open and a geometry tile's
    /// extent is a conservative bound on its vertices. Such a layer costs a
    /// texture binding and contributes no pixels, so it is worth dropping.
    pub fn is_visible(&self) -> bool {
        self.coverage[2] > self.coverage[0] && self.coverage[3] > self.coverage[1]
    }
}

/// Where one imagery layer sits in a tile's uv square: the part it covers,
/// and the affine map into its texture. The half of an [`ImageryLayer`] a
/// renderer binds, without the pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// `[u_min, v_min, u_max, v_max]`, v growing southward.
    pub coverage: [f32; 4],
    /// `texture_uv = tile_uv * scale + translation`.
    pub translation: [f32; 2],
    pub scale: [f32; 2],
}

impl Placement {
    /// The same placement in a descendant tile's uv square: `uv` maps the
    /// descendant's uv into the owner's (`owner = offset + uv × scale`, the
    /// budget's [`UvTransform`](crate::budget::UvTransform)). How a tile
    /// wears an ancestor's drape while its own is not drawable yet — the same
    /// textures, no copy, each layer masked to what it covers of the tile.
    /// `None` when it covers none of the descendant.
    pub fn through(self, uv: crate::budget::UvTransform) -> Option<Self> {
        let (s, o) = (uv.scale, uv.offset);
        if !(s[0] > 0.0 && s[1] > 0.0) {
            return None;
        }
        let c = self.coverage;
        let u = |x: f32| ((f64::from(x) - o[0]) / s[0]) as f32;
        let v = |y: f32| ((f64::from(y) - o[1]) / s[1]) as f32;
        let coverage = [u(c[0]), v(c[1]), u(c[2]), v(c[3])];
        let reaches = coverage[2] >= 0.0
            && coverage[0] <= 1.0
            && coverage[3] >= 0.0
            && coverage[1] <= 1.0
            && coverage[2] > coverage[0]
            && coverage[3] > coverage[1];
        if !reaches {
            return None;
        }
        Some(Self {
            coverage,
            translation: [
                (o[0] * f64::from(self.scale[0]) + f64::from(self.translation[0])) as f32,
                (o[1] * f64::from(self.scale[1]) + f64::from(self.translation[1])) as f32,
            ],
            scale: [
                (s[0] * f64::from(self.scale[0])) as f32,
                (s[1] * f64::from(self.scale[1])) as f32,
            ],
        })
    }
}

/// A coverage rectangle no uv can be inside, for a slot with nothing in it.
///
/// Public because it is part of the same cross-backend contract as
/// [`imagery_layer_table`]: a consumer that has to mask a slot out for its own
/// reasons — a texture that has not decoded yet, say — must mask it out the
/// same way, and `[0, 0, 0, 0]` is *not* the same way. It passes at exactly
/// `uv = (0, 0)`, which is a corner every tile has.
pub const EMPTY_COVERAGE: [f32; 4] = [1.0, 1.0, 0.0, 0.0];

/// The layer table a renderer uploads for one geometry tile: two `vec4` per
/// slot — coverage, then placement — for **every** slot, used or not.
///
/// `[2i]` is `[u_min, v_min, u_max, v_max]` and `[2i + 1]` is
/// `[translation.x, translation.y, scale.x, scale.y]`.
///
/// An unused slot gets an *empty* coverage rectangle rather than a count the
/// shader would have to test. `[1, 1, 0, 0]` fails the mask for every uv in
/// `[0, 1]`, including both corners, so the slot contributes nothing while the
/// shader stays branch-free — which matters because the coverage test sits in
/// the same control flow as a texture sample, and a divergent branch around a
/// sample is exactly what shading languages forbid.
///
/// This lives here rather than in a backend because it is the contract *between*
/// backends: the packing, the sentinel, and the masking rule are the same
/// whether the shader is WGSL, GLSL or a scene-graph material. Only the binding
/// mechanics differ.
pub fn imagery_layer_table(layers: &[ImageryLayer], slots: u32) -> Vec<[f32; 4]> {
    placement_table(layers.iter().map(ImageryLayer::placement), slots)
}

/// [`imagery_layer_table`], from placements alone: what a renderer that keeps
/// the textures and drops the pixels binds.
pub fn placement_table(
    placements: impl IntoIterator<Item = Placement>,
    slots: u32,
) -> Vec<[f32; 4]> {
    let slots = slots as usize;
    let mut table = vec![EMPTY_COVERAGE; 2 * slots];
    for (slot, p) in placements.into_iter().take(slots).enumerate() {
        table[2 * slot] = p.coverage;
        table[2 * slot + 1] = [p.translation[0], p.translation[1], p.scale[0], p.scale[1]];
    }
    table
}

/// How many `vec4` carry the slots' opacities: four slots to a `vec4`,
/// after the placement table — the `fade` array of the ground shader's
/// imagery uniform.
pub fn opacity_lanes(slots: u32) -> u32 {
    slots.div_ceil(4)
}

/// The slots' opacities, packed four to a `vec4` ([`opacity_lanes`]): what
/// `blend_layer` multiplies each layer's mask by. `opacities` gives the
/// first slots'; every other slot is 1, so a table with no fade in it is
/// all ones. See [`crate::fade`].
pub fn opacity_table(opacities: impl IntoIterator<Item = f32>, slots: u32) -> Vec<[f32; 4]> {
    let mut table = vec![[1.0f32; 4]; opacity_lanes(slots) as usize];
    for (slot, o) in opacities.into_iter().take(slots as usize).enumerate() {
        table[slot / 4][slot % 4] = o;
    }
    table
}

/// A pool of per-imagery-tile resources shared between the geometry tiles that
/// drape them — a backend's uploaded textures, typically.
///
/// The sharing is the point of the layered model, and where it is enforced is
/// here rather than in any one renderer: an imagery tile covering twenty
/// geometry tiles is materialised once.
///
/// Eviction is by reference counting rather than by a budget, because the right
/// answer is already known exactly — a resource is needed for precisely as long
/// as some resident tile references it. The pool therefore holds
/// [`Weak`](std::sync::Weak)
/// handles and hands out [`Arc`]s: when the last tile referencing an entry is
/// dropped, the resource frees itself and the dangling key is swept on the next
/// insert. A byte budget here would only be a worse guess at the same question,
/// and one that could free something still being drawn.
pub struct ImageryPool<T> {
    /// Keyed by the whole identity — which imagery, then which tile of it. See
    /// [`ImageryLayer::source`].
    entries: std::collections::HashMap<(u32, ImageryCoord), std::sync::Weak<T>>,
}

impl<T> Default for ImageryPool<T> {
    fn default() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
        }
    }
}

impl<T> ImageryPool<T> {
    /// The resource for `coord`, building it only if no live holder already has
    /// one. `make` runs at most once per coord per lifetime of the resource.
    pub fn get_or_insert(&mut self, coord: ImageryCoord, make: impl FnOnce() -> T) -> Arc<T> {
        self.get_or_insert_from(0, coord, make)
    }

    /// [`ImageryPool::get_or_insert`], for a session that holds more than one
    /// imagery set: the resource for tile `coord` **of imagery `source`**.
    ///
    /// Keying on the coord alone is what a switch of imagery cannot survive.
    /// The old picture is still held by every tile not yet re-draped, so its
    /// entry is live, and a tile arriving with the new picture for the same
    /// coord would be handed the old resource — the switch would then show
    /// nothing new until the last old tile happened to be evicted.
    pub fn get_or_insert_from(
        &mut self,
        source: u32,
        coord: ImageryCoord,
        make: impl FnOnce() -> T,
    ) -> Arc<T> {
        let key = (source, coord);
        if let Some(live) = self.entries.get(&key).and_then(std::sync::Weak::upgrade) {
            return live;
        }
        let entry = Arc::new(make());
        self.entries.insert(key, Arc::downgrade(&entry));
        // Dead keys accumulate silently otherwise: nothing runs when the last
        // `Arc` drops. Sweeping in proportion to the map's own growth keeps the
        // cost amortised without needing a schedule of its own.
        if self.entries.len() > 2 * self.live_count() {
            self.entries.retain(|_, w| w.strong_count() > 0);
        }
        entry
    }

    /// Puts `with` in place of the resource of tile `coord` of imagery
    /// `source`: what a later [`ImageryPool::get_or_insert_from`] hands
    /// out. The resource it replaces lives on for as long as its holders
    /// keep it — a backend that compresses a texture in place binds the
    /// new one to every holder before letting the old one go.
    pub fn replace(&mut self, source: u32, coord: ImageryCoord, with: &Arc<T>) {
        self.entries.insert((source, coord), Arc::downgrade(with));
    }

    /// Whether tile `coord` of imagery `source` is held by some tile now: a
    /// [`ImageryPool::get_or_insert_from`] for it would build nothing. What a
    /// consumer asks before it schedules work that only a miss costs.
    pub fn holds(&self, source: u32, coord: ImageryCoord) -> bool {
        self.entries
            .get(&(source, coord))
            .is_some_and(|w| w.strong_count() > 0)
    }

    fn live_count(&self) -> usize {
        self.entries
            .values()
            .filter(|w| w.strong_count() > 0)
            .count()
    }

    /// Everything still held by some tile. Counting these is the only honest
    /// measure of what imagery costs — a per-tile total counts a shared resource
    /// once per tile that names it, which is the number the sharing exists to
    /// stop being true.
    pub fn live(&self) -> Vec<Arc<T>> {
        self.entries
            .values()
            .filter_map(std::sync::Weak::upgrade)
            .collect()
    }

    /// The same, with the coord each resource was keyed by — so a caller can
    /// break the total down by imagery level rather than only report its size.
    pub fn live_with_coords(&self) -> Vec<(ImageryCoord, Arc<T>)> {
        self.entries
            .iter()
            .filter_map(|((_, coord), weak)| std::sync::Weak::upgrade(weak).map(|r| (*coord, r)))
            .collect()
    }
}

/// Resamples one imagery tile onto geographic spacing over its **own**
/// rectangle, so it can be placed by an affine map alone.
///
/// This is the per-imagery-tile replacement for reprojecting a stitched mosaic
/// per geometry tile, and it is the reason the result can be shared: the output
/// depends on the imagery tile and nothing else.
///
/// Two cases skip the work entirely, both from Cesium's `_reprojectTexture`:
/// a provider already serving geographic tiles has nothing to remap, and a tile
/// whose rectangle spans less than ~1e-5 radians per texel has a Mercator
/// distortion smaller than one texel across its whole height — resampling it
/// would only cost a generation of filtering.
pub fn reproject_tile_to_geographic(
    src: &DecodedTexture,
    scheme: &TilingScheme,
    coord: ImageryCoord,
) -> Option<DecodedTexture> {
    let rect = scheme.tile_rect(coord);
    if scheme.projection == Projection::Geographic {
        return None;
    }
    // Below this many radians of latitude per texel, the Mercator remap moves
    // nothing by as much as a texel across the whole tile — so the resample
    // would only cost a generation of filtering and buy a picture identical to
    // the one it started from.
    const NEGLIGIBLE_DISTORTION_PER_TEXEL: f64 = 1.0e-5;
    if rect.height() / f64::from(src.height.max(1)) <= NEGLIGIBLE_DISTORTION_PER_TEXEL {
        return None;
    }
    Some(reproject_to_geographic(
        src,
        scheme.tile_extent(coord),
        &rect,
        scheme.projection,
    ))
}

/// The geometry↔imagery crossing point: which imagery tile drapes a decoded
/// geometry tile, with which texture coordinates. Imagery PIXELS are not
/// here — they are shared N:M and travel as their own protocol content,
/// keyed by [`ImageryCoord`].
#[derive(Debug, Clone)]
pub struct OverlayAttachment {
    pub imagery: ImageryCoord,
    /// One uv set per mesh, parallel to `DecodedTileContent::meshes`.
    pub uvs: Vec<Vec<[f32; 2]>>,
}

/// Computes the single-tile overlay attachment for a decoded geometry tile:
/// the deepest imagery tile covering its geographic extent, plus the per-mesh
/// uv sets. `rect` is the geometry tile's geographic extent.
pub fn single_tile_attachment(
    content: &DecodedTileContent,
    rect: &GeoRect,
    scheme: &TilingScheme,
) -> OverlayAttachment {
    let imagery = scheme.containing_tile(rect);
    let uvs = content
        .meshes
        .iter()
        .map(|m| scheme.uvs_for_positions(&m.positions, content.local_origin_ecef, imagery))
        .collect();
    OverlayAttachment { imagery, uvs }
}

/// Drapes a single imagery texture onto a decoded geometry tile, in place:
/// adds the texture, writes per-mesh uvs from `attachment`, and points each
/// mesh's `base_color_texture` at it. The existing PBR pipeline then renders
/// the geometry textured with the imagery (base color × imagery). For terrain
/// (neutral base color) this is simply the imagery.
pub fn drape_single(
    content: &mut DecodedTileContent,
    attachment: &OverlayAttachment,
    texture: DecodedTexture,
) {
    let index = content.textures.len();
    content.textures.push(texture);
    for (mesh, uvs) in content.meshes.iter_mut().zip(&attachment.uvs) {
        mesh.uvs = Some(uvs.clone());
        mesh.material.base_color_texture = Some(index);
    }
}

/// CPU replica of `blend_layer` (raster.wgsl): composites a stack of
/// [`ImageryLayer`]s into one texture over the geometry tile's own uv space.
///
/// Semantics texel by texel, kept deliberately identical to the shader: a
/// layer contributes only inside its `coverage` rectangle (bounds inclusive,
/// the shader's `step`), samples at `tile_uv * scale + translation` through a
/// clamping bilinear fetch, and mixes over the accumulated colour weighted by
/// its own texel alpha — layers in order, later ones over earlier ones. A
/// texel no layer reaches keeps `base`. Every layer is at opacity 1: a bake
/// composes one drape, and a crossfade is a renderer's, between two.
///
/// Deterministic: same layers, same size, same bytes.
pub fn bake_layers(layers: &[ImageryLayer], base: [f32; 4], size: (u32, u32)) -> DecodedTexture {
    let (w, h) = (size.0.max(1), size.1.max(1));
    let mut rgba8 = vec![0u8; (w as usize) * (h as usize) * 4];
    let base_rgb = [
        base[0].clamp(0.0, 1.0) * 255.0,
        base[1].clamp(0.0, 1.0) * 255.0,
        base[2].clamp(0.0, 1.0) * 255.0,
    ];
    for row in 0..h {
        let v = (row as f32 + 0.5) / h as f32;
        for col in 0..w {
            let u = (col as f32 + 0.5) / w as f32;
            let mut rgb = base_rgb;
            for layer in layers {
                let c = layer.coverage;
                if u < c[0] || v < c[1] || u > c[2] || v > c[3] {
                    continue;
                }
                let tu = (u * layer.scale[0] + layer.translation[0]).clamp(0.0, 1.0);
                let tv = (v * layer.scale[1] + layer.translation[1]).clamp(0.0, 1.0);
                // Composition reads RGBA8; a layer carrying blocks leaves
                // what is under it showing, never a hole.
                let Some(pixels) = layer.texture.rgba8() else {
                    continue;
                };
                let t = &layer.texture;
                let texel = bilinear((t.width, t.height, pixels), f64::from(tu), f64::from(tv));
                let a = f32::from(texel[3]) / 255.0;
                for (dst, src) in rgb.iter_mut().zip(texel) {
                    *dst += (f32::from(src) - *dst) * a;
                }
            }
            let i = ((row * w + col) * 4) as usize;
            rgba8[i] = (rgb[0] + 0.5) as u8;
            rgba8[i + 1] = (rgb[1] + 0.5) as u8;
            rgba8[i + 2] = (rgb[2] + 0.5) as u8;
            rgba8[i + 3] = 255;
        }
    }
    DecodedTexture::from_rgba8(w, h, rgba8)
}

/// The side of the texture a stack of layers composes into: as many texels
/// as its sharpest layer brings to the tile, within `[64, max_size]`.
///
/// Its own function because the size is part of what a drape is: whoever
/// composes the same layers again elsewhere must compose them at this size.
pub fn composed_side(layers: &[ImageryLayer], max_size: u32) -> u32 {
    layers
        .iter()
        .map(|l| {
            let x = (l.texture.width as f32 * l.scale[0]).ceil() as u32;
            let y = (l.texture.height as f32 * l.scale[1]).ceil() as u32;
            x.max(y)
        })
        .max()
        .unwrap_or(64)
        .clamp(64, max_size.max(64))
}

/// Bakes a tile's draped imagery into a texture it owns.
///
/// The portable form of the drape: offline renderers and interchange formats
/// want one texture per material, not the N-layer pass a rasterizer blends at
/// draw time. After this, `content.textures` carries the mosaic,
/// every mesh's material points at it, and `imagery` is empty — the content
/// renders identically through a path that knows nothing about layers.
///
/// The bake resolution follows the sharpest layer (its texel count across the
/// tile, `texture width × scale`), clamped to `[64, max_size]` — a coarse
/// stand-in stays cheap, a fine mosaic keeps its detail up to the cap. Tiles
/// whose meshes carry no uvs (non-terrain content) are left untouched, as is
/// content with no imagery.
pub fn bake_imagery(content: &mut DecodedTileContent, max_size: u32) {
    if content.imagery.is_empty() || content.meshes.iter().any(|m| m.uvs.is_none()) {
        return;
    }
    let side = composed_side(&content.imagery, max_size);
    let base = content
        .meshes
        .first()
        .map(|m| m.material.base_color_factor)
        .unwrap_or([1.0; 4]);
    let baked = bake_layers(&content.imagery, base, (side, side));
    let index = content.textures.len();
    content.textures.push(baked);
    for mesh in &mut content.meshes {
        mesh.material.base_color_texture = Some(index);
    }
    content.imagery.clear();
}

/// How long a provider's terms let its tiles be kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Storage {
    /// Kept as the store's own policy says.
    #[default]
    Unrestricted,
    /// Kept only for the lifetime the origin's caching headers state, and
    /// never past it: a tile with no stated lifetime is not stored, a stale
    /// copy is not served in place of an answer, and an absence is not
    /// remembered (its lifetime would be the store's, not the origin's).
    OriginHeadersOnly,
}

/// Whether a provider's tiles may be fetched before they are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Prefetch {
    #[default]
    Allowed,
    /// Only what is on screen is fetched: nothing ahead of the camera, nothing
    /// to warm a store.
    Forbidden,
}

/// Whether a provider's imagery may share a scene with another provider's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mixing {
    #[default]
    Open,
    /// Not with the imagery or maps of any other provider.
    Exclusive,
}

/// What a provider's tiles are drawn as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layer {
    /// A ground in its own right.
    #[default]
    Base,
    /// Transparent, drawn over a base (labels, say).
    Overlay,
}

/// What an imagery layer's pictures are of: whether the light is already in
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pictures {
    /// Photographs, which carry the light and the shade of the day they
    /// were taken: shaded as a look states of photographs, where it does.
    #[default]
    Photograph,
    /// The ground's own colour, with no light in it: lit by the sky and the
    /// sun on its own facing, whatever a look states of photographs.
    Reflectance,
}

impl Pictures {
    /// Each, by the name it is given in.
    const NAMED: [(&'static str, Self); 2] = [
        ("photograph", Self::Photograph),
        ("reflectance", Self::Reflectance),
    ];

    /// The one named `text`, or `None`.
    pub fn named(text: &str) -> Option<Self> {
        Self::NAMED
            .iter()
            .find_map(|(name, pictures)| (*name == text).then_some(*pictures))
    }

    /// The name it is given in, by a scene document, a page and a
    /// configuration file alike.
    pub fn name(self) -> &'static str {
        match self {
            Self::Photograph => "photograph",
            Self::Reflectance => "reflectance",
        }
    }
}

/// The terms a provider's tiles come under, as data: what a store, a
/// prefetcher and a scene validator read, so none of them has to know which
/// provider it is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImageryTerms {
    pub storage: Storage,
    pub prefetch: Prefetch,
    pub mixing: Mixing,
    pub layer: Layer,
    /// Who the tiles come from, for [`Mixing::Exclusive`]: imagery of the
    /// same family may share a view, imagery of another may not. `None` for
    /// a provider that states none, which is a family of its own.
    pub family: Option<&'static str>,
}

impl ImageryTerms {
    /// Whether a tile fetched with this `ttl` may be put in a store.
    pub fn may_store(&self, ttl: Option<std::time::Duration>) -> bool {
        match self.storage {
            Storage::Unrestricted => true,
            Storage::OriginHeadersOnly => ttl.is_some_and(|t| !t.is_zero()),
        }
    }

    /// Whether a copy past its lifetime may be served.
    pub fn may_serve_stale(&self) -> bool {
        self.storage == Storage::Unrestricted
    }

    /// Whether imagery under these terms may share a view with imagery
    /// under `other`: an exclusive provider only with its own family.
    pub fn may_share_a_view_with(&self, other: &Self) -> bool {
        let alone = |t: &Self| t.mixing == Mixing::Exclusive;
        let same = self.family.is_some() && self.family == other.family;
        same || !(alone(self) || alone(other))
    }

    /// The terms of imagery made of imagery under `self` and under `other`:
    /// the stricter of each, as a ground.
    #[must_use]
    pub fn joined_with(&self, other: &Self) -> Self {
        fn stricter<T: PartialEq + Copy>(a: T, b: T, strict: T) -> T {
            if a == strict || b == strict {
                strict
            } else {
                a
            }
        }
        Self {
            storage: stricter(self.storage, other.storage, Storage::OriginHeadersOnly),
            prefetch: stricter(self.prefetch, other.prefetch, Prefetch::Forbidden),
            mixing: stricter(self.mixing, other.mixing, Mixing::Exclusive),
            layer: Layer::Base,
            family: self.family.filter(|f| other.family == Some(*f)),
        }
    }
}

/// An imagery source: a tiling scheme plus tile fetching+decoding.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait ImageryProvider: Send + Sync {
    fn tiling_scheme(&self) -> TilingScheme;

    /// Which picture this provider is serving, for one that can be told to
    /// serve another: a number that goes up every time what
    /// [`fetch_tile_bytes`](ImageryProvider::fetch_tile_bytes) answers with
    /// changes — and with it, possibly, the tiling scheme.
    ///
    /// Zero, for ever, for the usual provider, which serves one imagery set
    /// for its whole life. Whoever keeps what a provider returned — a decode
    /// cache, a drape, a GPU texture pool — keeps it *per generation*: a tile
    /// address means a different picture on each side of a change.
    fn generation(&self) -> u64 {
        0
    }

    /// The terms the tiles come under. Unrestricted, for the usual provider.
    fn terms(&self) -> ImageryTerms {
        ImageryTerms::default()
    }

    /// What this source answers with where it has **no imagery**, as the
    /// source declares it: see
    /// [`NoImagery`](crate::empty_imagery::NoImagery).
    ///
    /// Declared rather than asked. A source that sends a picture in place of
    /// imagery — a pale square, a black square — is the only one that knows
    /// which picture; everything downstream is *told*, and learns only that
    /// there is nothing to draw. The default declares nothing, which is the
    /// truth for most sources: they answer 404, and the generic half (an
    /// empty body, a uniform black image) still applies.
    fn no_imagery(&self) -> crate::empty_imagery::NoImagery {
        crate::empty_imagery::NoImagery::default()
    }

    /// The credit the provider requires for what `view` shows at `level`,
    /// when it depends on the view. `None` when there is none to state.
    async fn attribution(&self, view: GeoRect, level: u32) -> Option<String> {
        let _ = (view, level);
        None
    }

    /// The tile's bytes **as served** — JPEG or PNG, still encoded — with the
    /// lifetime its origin stated.
    ///
    /// This is the primary method because it is what a cache should hold. The
    /// decoded form is an order of magnitude larger (a 20 KiB JPEG becomes
    /// 256 KiB of RGBA), so storing it would spend the disk tier ten times
    /// faster to save a decode that costs microseconds.
    async fn fetch_tile_bytes(&self, coord: ImageryCoord) -> Result<Fetched<Bytes>, RasterError>;

    /// What the tile is, **without its bytes**, when the provider can tell:
    /// a stored tile's digest and image size, or a remembered absence. For a
    /// consumer that names tiles and composes none (see
    /// [`crate::storage::ContentStore::stamp`]).
    ///
    /// The default knows nothing, and a consumer told
    /// [`Stamp::Unknown`](crate::storage::Stamp::Unknown) fetches the bytes
    /// as it always has. A provider that answers must answer what
    /// [`fetch_tile_bytes`](ImageryProvider::fetch_tile_bytes) would have:
    /// the digest of the very bytes it would return, and an absence exactly
    /// where it would have said `NotFound`.
    async fn fetch_tile_stamp(&self, coord: ImageryCoord) -> crate::storage::Stamp {
        let _ = coord;
        crate::storage::Stamp::Unknown
    }

    /// Whether a local store holds the tile, asked of its index without
    /// reading it, synchronously: see [`ContentStore::holds`]. The default
    /// knows of no store.
    fn holds(&self, coord: ImageryCoord) -> bool {
        let _ = coord;
        false
    }

    /// What a local store holds of this provider's tiles, by level, added
    /// into `out`: see [`ContentStore::stored`]. The default knows of no
    /// store.
    fn stored(&self, out: &mut crate::budget::ByLevel) -> bool {
        let _ = out;
        false
    }

    /// The decoded tile. Provided: every provider decodes the same way.
    async fn fetch_tile(
        &self,
        coord: ImageryCoord,
    ) -> Result<Fetched<DecodedTexture>, RasterError> {
        self.fetch_tile_bytes(coord)
            .await?
            .try_map(|bytes| decode_image(&bytes))
    }
}

/// A stable key for an address — a template, a URL, a version string: the
/// FNV-1a 64 of its bytes, in hex. The same from one run, one machine and
/// one target to the next, so a store namespace made from it finds again
/// what an earlier run kept.
pub fn address_key(address: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in address.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The store namespace of the imagery a URL template serves:
/// `imagery-template-<key>`, the template and nothing else. Two templates
/// never share their tiles, whoever names them; a server that draws a
/// different map at the same template says so by changing the template (a
/// `?v=2` it ignores is enough).
pub fn template_namespace(template: &str) -> String {
    format!("imagery-template-{}", address_key(template))
}

/// A template's tiles are found by a level, a column and a row — `{z}`,
/// `{x}` and `{y}`, or any word [`TileTemplate`] reads as one of them — every
/// word filled in, and an absolute URL once they are: or the sentence that
/// says what is missing, `what` naming the template.
pub fn check_template(what: &str, template: &str) -> Result<(), String> {
    TileTemplate::parse(template).check(what)
}

/// The grid a template's tiles are cut on — web-mercator unless
/// `geographic` — as deep as `max_level` says they go.
pub fn template_tiling(geographic: bool, max_level: Option<u32>) -> TilingScheme {
    let mut scheme = if geographic {
        TilingScheme::geographic()
    } else {
        TilingScheme::web_mercator()
    };
    if let Some(deepest) = max_level {
        scheme.maximum_level = deepest;
    }
    scheme
}

/// URL-template imagery provider: expands a [`TileTemplate`] against any
/// [`TileFetcher`], a concrete one or a `dyn TileFetcher` chosen at run time, and decodes JPEG/PNG/WebP. `tuile-cesium-ion`'s
/// `ImageryEndpoint::tile_url` produces exactly such URLs.
pub struct TemplateProvider<F: ?Sized> {
    template: TileTemplate,
    fetcher: Arc<F>,
    scheme: TilingScheme,
}

impl<F: TileFetcher + ?Sized> TemplateProvider<F> {
    /// The template `template`, read as [`TileTemplate::parse`] reads it.
    pub fn new(template: impl Into<String>, fetcher: Arc<F>, scheme: TilingScheme) -> Self {
        Self::from_template(TileTemplate::parse(&template.into()), fetcher, scheme)
    }

    /// A template already read and filled in: its level format, its
    /// subdomains, its named parameters.
    pub fn from_template(template: TileTemplate, fetcher: Arc<F>, scheme: TilingScheme) -> Self {
        Self {
            template,
            fetcher,
            scheme,
        }
    }

    /// The URL a tile is fetched from: the template's words filled in for
    /// the coord, wherever they sit — in the path, or in the query string of
    /// a key-value tile service.
    pub fn tile_url(&self, c: ImageryCoord) -> Result<Url, RasterError> {
        Ok(Url::parse(&self.template.url(c, &self.scheme))?)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<F: TileFetcher + ?Sized> ImageryProvider for TemplateProvider<F> {
    fn tiling_scheme(&self) -> TilingScheme {
        self.scheme
    }

    async fn fetch_tile_bytes(&self, coord: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        let url = self.tile_url(coord)?;
        Ok(self.fetcher.fetch_cacheable(&url).await?)
    }
}

/// Wraps an [`ImageryProvider`] with a [`ContentStore`], so a tile served once
/// is not fetched again — across runs, if the store is persistent.
///
/// Caches the tile **as served** (JPEG/PNG), never the decoded RGBA: decoded is
/// an order of magnitude larger, and the decode it would save costs
/// microseconds against a disk read. Entries are kept for the lifetime the
/// origin stated ([`Fetched::ttl`]).
///
/// `namespace` separates providers that number their tiles differently — two
/// sources sharing one store must never read each other's z/x/y.
pub struct CachedImagery<P> {
    inner: P,
    store: Arc<dyn ContentStore>,
    namespace: String,
}

impl<P: ImageryProvider> CachedImagery<P> {
    pub fn new(inner: P, store: Arc<dyn ContentStore>, namespace: impl Into<String>) -> Self {
        Self {
            inner,
            store,
            namespace: namespace.into(),
        }
    }

    fn key(&self, c: ImageryCoord) -> String {
        let ImageryCoord { level, x, y } = c;
        format!("img/{}/{level}/{x}/{y}", self.namespace)
    }

    /// Whether there is a coarser tile for this one to stand on.
    ///
    /// Below the coarsest level, a tile that stands for no imagery is an
    /// absence: the ancestor's picture of the same ground is drawn instead,
    /// never a hole. **At** the coarsest level there is nothing above to
    /// stand on, and the source's own picture — even a black square — is
    /// better than none. That exception is the rule about black ground read
    /// the other way round, and it is kept here so that a cold store and a
    /// warm one drape the same.
    fn stands_over(&self, c: ImageryCoord) -> bool {
        c.level > self.tiling_scheme().minimum_level
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<P: ImageryProvider> ImageryProvider for CachedImagery<P> {
    fn tiling_scheme(&self) -> TilingScheme {
        self.inner.tiling_scheme()
    }

    /// The store's word, when it has one; the provider behind it is never
    /// asked — it would have to fetch the bytes to say anything.
    ///
    /// A stored tile whose digest is one the source declared for "no
    /// imagery" is the absence it stands for: the same answer
    /// [`Self::fetch_tile_bytes`] gives for those bytes, so a consumer that
    /// names tiles without reading them is told what a reader would be. This
    /// is where the verdict survives a cache written before anything was
    /// refused: the bytes are long gone, the digest is all there is, and the
    /// source declared which digests are nothing.
    async fn fetch_tile_stamp(&self, coord: ImageryCoord) -> crate::storage::Stamp {
        match self.store.stamp(&self.key(coord)).await {
            crate::storage::Stamp::Present(stamp)
                if self.no_imagery().is_empty_digest(stamp.digest) && self.stands_over(coord) =>
            {
                crate::storage::Stamp::Absent
            }
            other => other,
        }
    }

    fn no_imagery(&self) -> crate::empty_imagery::NoImagery {
        self.inner.no_imagery()
    }

    fn holds(&self, coord: ImageryCoord) -> bool {
        self.store.holds(&self.key(coord))
    }

    fn stored(&self, out: &mut crate::budget::ByLevel) -> bool {
        self.store.stored(&format!("img/{}", self.namespace), out)
    }

    fn terms(&self) -> ImageryTerms {
        self.inner.terms()
    }

    async fn attribution(&self, view: GeoRect, level: u32) -> Option<String> {
        self.inner.attribution(view, level).await
    }

    async fn fetch_tile_bytes(&self, coord: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        let key = self.key(coord);
        let m = crate::metrics::metrics();
        let nothing = || {
            RasterError::Fetch(FetchError::NotFound(
                Url::parse(&format!("tuile:absent/{key}")).expect("a well-formed sentinel url"),
            ))
        };
        if let Some(bytes) = self.store.get(&key).await {
            m.store_hits.inc();
            // An absence remembered is still a hit: it answered without the
            // network, which is the whole point of having stored it.
            if crate::storage::is_absent(&bytes) {
                return Err(nothing());
            }
            // A picture the source declared for "no imagery", stored as a
            // tile before anything was refused: read as the absence it is,
            // exactly as the store's index reads it by its digest. The
            // bytes stay where they are — nothing is purged.
            if self.stands_over(coord) && self.no_imagery().is_declared_picture(&bytes) {
                m.imagery_absent.inc();
                return Err(nothing());
            }
            m.store_bytes_served.add(bytes.len() as u64);
            // The store already applied the lifetime this was written with;
            // re-stating one here would only be a second, weaker guess.
            return Ok(Fetched::undated(bytes));
        }
        m.store_misses.inc();
        match self.inner.fetch_tile_bytes(coord).await {
            // The source sent one of the pictures it declared for "no
            // imagery" rather than saying so. The absence is what is
            // written, never the picture: a store asked again tomorrow must
            // answer what the source meant, not what it sent. This is where
            // the verdict becomes something the cache keeps.
            Ok(fetched) if self.no_imagery().is_declared_picture(&fetched.value) => {
                m.imagery_absent.inc();
                if self.inner.terms().storage == Storage::Unrestricted {
                    self.store
                        .put(
                            &key,
                            crate::storage::ABSENT,
                            Some(crate::storage::ABSENCE_TTL),
                        )
                        .await;
                }
                if self.stands_over(coord) {
                    return Err(nothing());
                }
                // Nothing above to stand on: the picture is drawn.
                Ok(fetched)
            }
            Ok(fetched) => {
                m.store_bytes_fetched.add(fetched.value.len() as u64);
                // Read after the fetch: a provider that opens on its first
                // fetch states its terms only once it is open.
                if self.inner.terms().may_store(fetched.ttl) {
                    self.store
                        .put(&key, fetched.value.clone(), fetched.ttl)
                        .await;
                }
                Ok(fetched)
            }
            // The provider says there is nothing here. Remember that, or every
            // run asks again — and over a coarse pyramid spanning oceans and
            // poles, that is most of what a warm-up does.
            Err(RasterError::Fetch(FetchError::NotFound(url))) => {
                m.imagery_absent.inc();
                tracing::debug!(z = coord.level, x = coord.x, y = coord.y, "imagery absent");
                if self.inner.terms().storage == Storage::Unrestricted {
                    self.store
                        .put(
                            &key,
                            crate::storage::ABSENT,
                            Some(crate::storage::ABSENCE_TTL),
                        )
                        .await;
                }
                Err(RasterError::Fetch(FetchError::NotFound(url)))
            }
            // The origin could not answer (offline, a timeout, a 5xx): the
            // copy past its lifetime, if the store kept one, is the picture
            // there is. Served as is; the next fetch that reaches the origin
            // replaces it.
            Err(e) if !self.inner.terms().may_serve_stale() => Err(e),
            Err(e) => match self.store.get_stale(&key).await {
                Some(bytes) if !crate::storage::is_absent(&bytes) => {
                    m.store_hits.inc();
                    m.store_bytes_served.add(bytes.len() as u64);
                    Ok(Fetched::undated(bytes))
                }
                _ => Err(e),
            },
        }
    }
}

/// Decodes JPEG/PNG bytes to tightly packed RGBA8. Blocking, no I/O — same
/// contract as `content::decode`.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedTexture, RasterError> {
    let img = image::load_from_memory(bytes).map_err(|e| RasterError::Image(e.to_string()))?;
    let rgba = img.to_rgba8();
    Ok(DecodedTexture::from_rgba8(
        rgba.width(),
        rgba.height(),
        rgba.into_raw(),
    ))
}

/// Everything that turns fetched imagery bytes into a drapeable texture, as one
/// call: decode, then resample onto geographic spacing if the provider's
/// projection is not already geographic.
///
/// The unit exists because it is the unit that **crosses boundaries**. Bytes in,
/// pixels out, no borrowed state and no handle to anything — so the same call is
/// what a native thread pool runs off the server's thread and what a Web Worker
/// runs off the browser's main thread. A closure could express the same work and
/// could not cross: a `Box<dyn FnOnce()>` is a pointer into linear memory, and a
/// Worker only shares that memory under `SharedArrayBuffer`, which costs atomics,
/// a nightly `build-std` and COOP/COEP headers on the server. Shaped as data, it
/// costs a `postMessage` and a transferred buffer.
///
/// Blocking and I/O-free, like [`decode_image`] and `content::decode`; the caller
/// still decides which thread runs it.
pub fn decode_and_reproject(
    bytes: &[u8],
    scheme: &TilingScheme,
    coord: ImageryCoord,
) -> Result<DecodedTexture, RasterError> {
    let decoded = decode_image(bytes)?;
    // `None` means the tile is already on geographic spacing — the common case
    // for a geographic provider, and not a failure.
    Ok(reproject_tile_to_geographic(&decoded, scheme, coord).unwrap_or(decoded))
}

/// [`decode_and_reproject`], for a consumer that may be served tiles stored
/// already compressed (KTX 2.0): what the decode job runs.
///
/// A JPEG or PNG ignores `stored`. It is given one of `tones`, if it has its
/// marks ([`crate::tone::apply`]), before it is resampled: resampling mixes
/// neighbours, and a mark is an exact colour. With no tones its texels are
/// [`decode_and_reproject`]'s. A KTX 2.0 tile is recognised by its content and
/// filled by [`crate::stored::decode`]:
///
/// - held as blocks only when `scheme` is geographic already, since blocks
///   cannot be resampled;
/// - otherwise unpacked to RGBA8 and resampled exactly as a decoded JPEG
///   would be.
///
/// It keeps its own tone either way.
pub fn decode_imagery(
    bytes: &[u8],
    scheme: &TilingScheme,
    coord: ImageryCoord,
    stored: crate::texels::StoredPlan,
    tones: &[crate::tone::Tone],
) -> Result<DecodedTexture, RasterError> {
    decode_imagery_judged(bytes, scheme, coord, stored, tones).map(|(tex, _)| tex)
}

/// [`decode_imagery`], and whether the tile as its origin sent it is entirely
/// black ([`crate::empty_imagery::is_black_rgba8`]) — a provider's way of
/// saying "no data here". Judged before any tone: a tone may make a tile that
/// is not black (an open sea, toned dark) dark enough to look it. With no
/// tones, judged on the texture returned, as before tones existed.
pub fn decode_imagery_judged(
    bytes: &[u8],
    scheme: &TilingScheme,
    coord: ImageryCoord,
    stored: crate::texels::StoredPlan,
    tones: &[crate::tone::Tone],
) -> Result<(DecodedTexture, bool), RasterError> {
    let is_black = |t: &DecodedTexture| t.rgba8().is_some_and(crate::empty_imagery::is_black_rgba8);
    if !crate::stored::is_ktx2(bytes) {
        let (decoded, was_black) = match crate::indexed::decode(bytes, tones) {
            Some((decoded, was_black)) => (decoded, Some(was_black)),
            None => {
                let mut decoded = decode_image(bytes)?;
                let mut was_black = None;
                if let crate::texels::Texels::Rgba8 { pixels, .. } = &mut decoded.texels {
                    if !tones.is_empty() {
                        was_black = Some(crate::empty_imagery::is_black_rgba8(pixels));
                        crate::tone::apply(tones, pixels);
                    }
                }
                (decoded, was_black)
            }
        };
        let tex = reproject_tile_to_geographic(&decoded, scheme, coord).unwrap_or(decoded);
        let black = was_black.unwrap_or_else(|| is_black(&tex));
        return Ok((tex, black));
    }
    let on_grid = scheme.projection == Projection::Geographic;
    let decoded = crate::stored::decode(bytes, on_grid, stored)?;
    if decoded.rgba8().is_none() {
        return Ok((decoded, false));
    }
    let tex = reproject_tile_to_geographic(&decoded, scheme, coord).unwrap_or(decoded);
    let black = is_black(&tex);
    Ok((tex, black))
}

/// Upsamples one quadrant of a parent imagery texture back to a full tile —
/// the quality fallback for imagery a provider lacks at a given zoom. `qx`/`qy`
/// select the quadrant (0/1); `qy = 0` is the north (top) half. Uses `image`'s
/// Catmull-Rom (bicubic) filter, so the magnified result stays smooth rather
/// than blocky.
pub fn upsample_quadrant(src: &DecodedTexture, qx: u32, qy: u32) -> DecodedTexture {
    use image::{imageops, RgbaImage};
    let Some(pixels) = src.rgba8() else {
        return src.clone();
    };
    let Some(img) = RgbaImage::from_raw(src.width, src.height, pixels.to_vec()) else {
        return src.clone();
    };
    let (hw, hh) = (src.width / 2, src.height / 2);
    let quadrant = imageops::crop_imm(&img, qx * hw, qy * hh, hw, hh).to_image();
    let full = imageops::resize(
        &quadrant,
        src.width,
        src.height,
        imageops::FilterType::CatmullRom,
    );
    DecodedTexture::from_rgba8(src.width, src.height, full.into_raw())
}

/// The mip chain of a texture: levels 1.., each half the size of the previous
/// one (WebGPU's `max(1, size >> level)` rule), down to 1×1. The mirror of
/// [`upsample_quadrant`] — same `image` filters, the other direction; `Triangle`
/// over an exact halving is a plain box average.
///
/// Backends generate the chain here, on the CPU, rather than blitting it level
/// by level on the GPU: Apple's Metal driver leaks memory in proportion to the
/// number of **render passes** created (gfx-rs/wgpu#8768, and Dawn has it too),
/// and a GPU chain costs one render pass per level per texture.
///
/// Like `upsample_quadrant`, this averages in the encoded domain rather than in
/// linear light, so the chain darkens very slightly against a filtering GPU
/// sampler's own result. Consistent with the rest of the module.
///
/// Block-compressed texels carry their chain already: they get no levels here.
pub fn mip_chain(src: &DecodedTexture) -> Vec<DecodedTexture> {
    use image::{imageops, ImageBuffer, Rgba};
    let mut levels: Vec<DecodedTexture> = Vec::new();
    loop {
        let prev = levels.last().unwrap_or(src);
        if prev.width <= 1 && prev.height <= 1 {
            return levels;
        }
        let Some(view) = prev
            .rgba8()
            .and_then(|px| ImageBuffer::<Rgba<u8>, _>::from_raw(prev.width, prev.height, px))
        else {
            return levels;
        };
        let width = (prev.width / 2).max(1);
        let height = (prev.height / 2).max(1);
        // A level of even sides, every level of a power-of-two tile: halved
        // by the filter written for it, the same texels in a fraction of
        // the time. Any other goes through `image`.
        let next = match halved(prev.width, prev.height, view.as_raw()) {
            Some(texels) => texels,
            None => {
                imageops::resize(&view, width, height, imageops::FilterType::Triangle).into_raw()
            }
        };
        levels.push(DecodedTexture::from_rgba8(width, height, next));
    }
}

/// What one texel of a halved axis reads: its first source texel, the
/// weights of those it reads, and how many they are.
type Taps = (usize, [f32; 4], usize);

/// The taps of an axis of `n` texels halved: `image`'s `Triangle` at a ratio
/// of two, computed as it computes them (`imageops::sample`) so the texels
/// are its own — over four source texels, fewer at an edge.
fn halving_taps(n: u32) -> Vec<Taps> {
    (0..n / 2)
        .map(|out| {
            let centre = (out as f32 + 0.5) * 2.0;
            let left = ((centre - 2.0).floor() as i64).clamp(0, i64::from(n) - 1);
            let right = ((centre + 2.0).ceil() as i64).clamp(left + 1, i64::from(n));
            let centre = centre - 0.5;
            let mut weights = [0.0f32; 4];
            let count = (right - left) as usize;
            let mut sum = 0.0f32;
            for (i, w) in weights.iter_mut().enumerate().take(count) {
                let x = ((left + i as i64) as f32 - centre) / 2.0;
                *w = if x.abs() < 1.0 { 1.0 - x.abs() } else { 0.0 };
                sum += *w;
            }
            for w in weights.iter_mut().take(count) {
                *w /= sum;
            }
            (left as usize, weights, count)
        })
        .collect()
}

/// RGBA8 `pixels` of `width` × `height` at half the size, as
/// `imageops::resize` with `Triangle` makes them — rows first, in floats,
/// then columns, rounded once. `None` unless each side is even or one texel
/// (which stays one).
fn halved(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let halves = |n: u32| n == 1 || n.is_multiple_of(2);
    if !halves(width) || !halves(height) || pixels.len() != (width * height * 4) as usize {
        return None;
    }
    let row = (width * 4) as usize;
    let out_h = (height / 2).max(1) as usize;
    let out_w = (width / 2).max(1) as usize;
    // Rows.
    let mut tall = vec![0.0f32; row * out_h];
    if height == 1 {
        for (t, p) in tall.iter_mut().zip(pixels) {
            *t = f32::from(*p);
        }
    } else {
        for (out, (top, weights, count)) in tall.chunks_exact_mut(row).zip(halving_taps(height)) {
            for (i, w) in weights.iter().enumerate().take(count) {
                let src = &pixels[(top + i) * row..(top + i + 1) * row];
                for (t, p) in out.iter_mut().zip(src) {
                    *t += f32::from(*p) * w;
                }
            }
        }
    }
    // Columns.
    let near = |t: f32| t.clamp(0.0, 255.0).round() as u8;
    let mut out = vec![0u8; out_w * out_h * 4];
    if width == 1 {
        for (o, t) in out.iter_mut().zip(&tall) {
            *o = near(*t);
        }
        return Some(out);
    }
    let taps = halving_taps(width);
    for (out, src) in out.chunks_exact_mut(out_w * 4).zip(tall.chunks_exact(row)) {
        for (texel, (left, weights, count)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&taps) {
            let mut t = [0.0f32; 4];
            for (i, w) in weights.iter().enumerate().take(*count) {
                let p = &src[(left + i) * 4..(left + i) * 4 + 4];
                for c in 0..4 {
                    t[c] += p[c] * w;
                }
            }
            for c in 0..4 {
                texel[c] = near(t[c]);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod seam_tests {
    use super::*;
    use std::sync::Arc;

    fn texture(size: u32) -> Arc<DecodedTexture> {
        Arc::new(DecodedTexture::from_rgba8(
            size,
            size,
            vec![255; (size * size * 4) as usize],
        ))
    }

    /// A geometry tile somewhere awkward: not aligned to the imagery grid, and
    /// not a round number, so the arithmetic has to actually work.
    fn tile() -> GeoRect {
        GeoRect {
            west: -0.371,
            south: 0.117,
            east: 0.229,
            north: 0.593,
        }
    }

    /// **Neighbouring coverage rectangles share an edge to the bit.**
    ///
    /// Not "within an epsilon" — the same `f32`. That is the whole mechanism:
    /// the shader tests the mask against a uv interpolated per fragment, so two
    /// edges an ULP apart leave fragments covered by neither, and what shows
    /// through is whatever is under the mosaic. On screen, a hairline grid.
    ///
    /// Deriving each rectangle from geography cannot give this — it rounds the
    /// shared edge twice. Chaining can, and does. The reference implementation
    /// reaches the same conclusion the same way (`ImageryLayer.js`,
    /// `minU = maxU`).
    #[test]
    fn neighbouring_coverage_rectangles_share_an_edge_exactly() {
        let scheme = TilingScheme::geographic();
        let rect = tile();
        let mosaic = scheme.mosaic_at_level(&rect, 6, 64);
        let coverage = mosaic.coverage(&scheme, &rect);
        assert!(
            mosaic.cols >= 2 && mosaic.rows >= 2,
            "the fixture must straddle several imagery tiles, got {}×{}",
            mosaic.cols,
            mosaic.rows
        );

        let at = |col: u32, row: u32| coverage[(row * mosaic.cols + col) as usize];
        for row in 0..mosaic.rows {
            for col in 0..mosaic.cols - 1 {
                let (left, right) = (at(col, row), at(col + 1, row));
                assert_eq!(
                    left[2].to_bits(),
                    right[0].to_bits(),
                    "column {col}/{} of row {row}: east {} and west {} differ",
                    col + 1,
                    left[2],
                    right[0]
                );
            }
        }
        for col in 0..mosaic.cols {
            for row in 0..mosaic.rows - 1 {
                let (upper, lower) = (at(col, row), at(col, row + 1));
                assert_eq!(
                    upper[3].to_bits(),
                    lower[1].to_bits(),
                    "row {row}/{} of column {col}: south {} and north {} differ",
                    row + 1,
                    upper[3],
                    lower[1]
                );
            }
        }
    }

    /// The mosaic reaches the tile's own edges exactly, so nothing falls shy of
    /// them — the reference states the same requirement in the same words:
    /// "rounding errors" must not "make the last image fall shy of the edge".
    #[test]
    fn the_mosaic_covers_the_tile_from_edge_to_edge() {
        let scheme = TilingScheme::geographic();
        let rect = tile();
        let mosaic = scheme.mosaic_at_level(&rect, 6, 64);
        let coverage = mosaic.coverage(&scheme, &rect);
        let last = coverage.len() - 1;

        // Past the edge, not on it. An interpolated uv can land an ULP outside
        // the tile, and a mask stopping exactly at 1.0 leaves that fragment
        // uncovered — a dashed hairline at every tile boundary, which is what
        // survived every other fix. See `EDGE_REACH`.
        assert!(
            coverage[0][0] < 0.0,
            "the west edge stops at {}",
            coverage[0][0]
        );
        assert!(
            coverage[0][1] < 0.0,
            "the north edge stops at {}",
            coverage[0][1]
        );
        assert!(
            coverage[last][2] > 1.0,
            "the east edge stops at {}",
            coverage[last][2]
        );
        assert!(
            coverage[last][3] > 1.0,
            "the south edge stops at {}",
            coverage[last][3]
        );
        // And not by enough to see: a tenth of a pixel on a thousand-pixel tile.
        assert!(coverage[last][2] - 1.0 < 1.0e-3);
    }

    /// **A texture covering exactly its tile maps edge to edge, untouched.**
    ///
    /// The identity case, and the one a half-texel inset breaks: `translation`
    /// must be exactly zero and `scale` exactly one, whatever the texture's
    /// size. Both reference implementations compute precisely this affine map
    /// and add no term to it, and the inset that briefly lived here displaced
    /// every tile leaning on an ancestor by several of its own texels.
    #[test]
    fn a_texture_covering_its_tile_maps_edge_to_edge() {
        let rect = tile();
        for size in [2u32, 64, 256, 512] {
            let layer = ImageryLayer::placed(
                ImageryCoord {
                    level: 0,
                    x: 0,
                    y: 0,
                },
                texture(size),
                &rect,
                &rect,
            );
            assert_eq!(
                layer.translation,
                [0.0, 0.0],
                "a {size}-pixel texture shifted its own tile"
            );
            assert_eq!(
                layer.scale,
                [1.0, 1.0],
                "a {size}-pixel texture rescaled its own tile"
            );
        }
    }

    /// **A tile leaning on an ancestor lands on the ancestor's exact quarter.**
    ///
    /// The substitution case is most of the ground during any movement, and it
    /// is where a size-dependent term does the most damage: measured on the
    /// *source* texture, an inset displaces the drape by the ancestor's texel,
    /// which is `2^levels` of the descendant's.
    #[test]
    fn a_tile_leaning_on_an_ancestor_lands_on_its_exact_quarter() {
        let parent = tile();
        // The north-west quarter of it.
        let child = GeoRect {
            west: parent.west,
            east: (parent.west + parent.east) / 2.0,
            south: (parent.south + parent.north) / 2.0,
            north: parent.north,
        };
        let layer = ImageryLayer::substituted(
            ImageryCoord {
                level: 0,
                x: 0,
                y: 0,
            },
            texture(256),
            &child,
            &parent,
            [0.0, 0.0, 1.0, 1.0],
        );
        assert_eq!(layer.scale, [0.5, 0.5], "the quarter is not a quarter");
        assert_eq!(
            layer.translation,
            [0.0, 0.0],
            "the north-west quarter starts at the texture's origin"
        );
    }
}

#[cfg(test)]
mod mosaic_coverage_tests {
    use super::*;

    /// **Every rectangle a mosaic hands back is real, and together they tile the
    /// geometry tile exactly.**
    ///
    /// This is the test that was missing when `ImageryLayer::substituted` stopped
    /// computing its own coverage. It used to derive the rectangle from
    /// geography and clamp it to `[0, 1]`, which cannot produce a degenerate
    /// one; it now *receives* one, so that two neighbours share an edge to the
    /// bit. That is the right change and it moved the failure: a rectangle that
    /// comes back inverted or empty fails `is_visible`, the layer is dropped
    /// **silently**, and the tile falls through to whatever single coarse layer
    /// sits under the mosaic — one image stretched over ground it does not
    /// describe, which draws as a flat rectangle of uniform colour.
    ///
    /// Nothing counts that. `tiles_without_imagery` stays at zero, because the
    /// tile does have a layer; it has the wrong one.
    #[test]
    fn every_coverage_rectangle_is_visible_and_the_set_tiles_the_whole_tile() {
        let scheme = TilingScheme::web_mercator();
        // Rectangles of several shapes and latitudes: Mercator's rows are not
        // uniform in latitude, so a mosaic near the equator and one at 60 N
        // divide their tile differently.
        let rects = [
            GeoRect {
                west: 0.10,
                south: 0.20,
                east: 0.104,
                north: 0.206,
            },
            GeoRect {
                west: -0.9,
                south: 0.75,
                east: -0.88,
                north: 0.79,
            },
            GeoRect {
                west: 2.0,
                south: -0.6,
                east: 2.02,
                north: -0.55,
            },
        ];
        for rect in rects {
            for level in 0..=18 {
                // Both ends of the detected range, since the slot count is
                // now the device's answer rather than a constant: the floor a
                // 3x3 straddle needs, and the ceiling fragment cost allows.
                for budget in [MIN_IMAGERY_SLOTS, USEFUL_IMAGERY_SLOTS] {
                    let mosaic = scheme.mosaic_at_level(&rect, level, budget);
                    let covers = mosaic.coverage(&scheme, &rect);
                    assert_eq!(
                        covers.len() as u64,
                        mosaic.tile_count(),
                        "one rectangle per tile, so the two can be zipped"
                    );
                    for (n, c) in covers.iter().enumerate() {
                        assert!(
                            c[2] > c[0] && c[3] > c[1],
                            "level {level}, budget {budget}, tile {n} of {}: \
                             coverage {c:?} fails `is_visible`, so this layer is \
                             dropped and the ground falls through to whatever is \
                             under the mosaic",
                            mosaic.tile_count()
                        );
                    }
                    // And the set reaches both corners: a mosaic that covers only
                    // part of its tile leaves the rest showing the layer beneath.
                    let umin = covers.iter().map(|c| c[0]).fold(f32::INFINITY, f32::min);
                    let vmin = covers.iter().map(|c| c[1]).fold(f32::INFINITY, f32::min);
                    let umax = covers
                        .iter()
                        .map(|c| c[2])
                        .fold(f32::NEG_INFINITY, f32::max);
                    let vmax = covers
                        .iter()
                        .map(|c| c[3])
                        .fold(f32::NEG_INFINITY, f32::max);
                    assert!(
                        umin <= 0.0 && vmin <= 0.0 && umax >= 1.0 && vmax >= 1.0,
                        "level {level}, budget {budget}: the mosaic spans \
                         u {umin}..{umax}, v {vmin}..{vmax} of a tile that is \
                         0..1 in both — the rest draws whatever is underneath"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_and_reproject, decode_imagery, ImageryCoord, TilingScheme};
    use crate::texels::StoredPlan;
    use crate::tone::Tone;

    /// A Mercator tile far from the equator, where resampling moves its rows.
    const NORTH: ImageryCoord = ImageryCoord {
        level: 3,
        x: 4,
        y: 1,
    };

    fn png(colour: impl Fn(u32) -> [u8; 3]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(64, 64, |_, y| image::Rgb(colour(y)))
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    /// Two marks, and a curve that makes a mix of them far lighter than
    /// either.
    fn tone() -> Tone {
        Tone::through(
            [([9; 3], 20), ([38; 3], 20)],
            &[(0, 20), (9, 20), (20, 200), (27, 200), (38, 20), (255, 20)],
        )
        .expect("a tone")
    }

    #[test]
    fn a_tile_of_one_mark_is_one_grey() {
        let scheme = TilingScheme::web_mercator();
        let tile = png(|_| [38; 3]);
        let t = decode_imagery(&tile, &scheme, NORTH, StoredPlan::OFF, &[tone()]).expect("decodes");
        let pixels = t.rgba8().expect("RGBA8").as_chunks::<4>().0;
        assert_eq!(pixels.len(), 64 * 64);
        assert!(pixels.iter().all(|p| *p == [20, 20, 20, 255]));
    }

    /// Resampling mixes rows, and a mix is no colour of the map's.
    #[test]
    fn a_tone_is_applied_before_resampling() {
        let scheme = TilingScheme::web_mercator();
        let tile = png(|y| if y % 2 == 0 { [9; 3] } else { [38; 3] });
        let t = decode_imagery(&tile, &scheme, NORTH, StoredPlan::OFF, &[tone()]).expect("decodes");
        let pixels = t.rgba8().expect("RGBA8").as_chunks::<4>().0;
        assert!(pixels.iter().all(|p| *p == [20, 20, 20, 255]));
    }

    #[test]
    fn without_tones_a_tile_is_decoded_as_before() {
        let tile = png(|y| [y as u8, 38, 200 - y as u8]);
        for scheme in [TilingScheme::web_mercator(), TilingScheme::geographic()] {
            let before = decode_and_reproject(&tile, &scheme, NORTH).expect("decodes");
            let t = decode_imagery(&tile, &scheme, NORTH, StoredPlan::OFF, &[]).expect("decodes");
            assert_eq!((t.width, t.height), (before.width, before.height));
            assert_eq!(t.texels, before.texels);
        }
    }

    /// The identity is the stack, in order — not the set.
    ///
    /// Layers blend in order and each paints over what is already there, so two
    /// drapes built from the same tiles in a different order are two different
    /// pictures. An identity blind to order would let one answer for the other,
    /// and the wrong ground would be served with no error anywhere.
    #[test]
    fn the_drape_identity_is_ordered() {
        use super::{drape_identity, ImageryCoord};
        let a = ImageryCoord {
            level: 4,
            x: 1,
            y: 2,
        };
        let b = ImageryCoord {
            level: 4,
            x: 2,
            y: 1,
        };
        assert_ne!(
            drape_identity([a, b], 2048),
            drape_identity([b, a], 2048),
            "two stacking orders share a name"
        );
        assert_eq!(
            drape_identity([a, b], 2048),
            drape_identity([a, b], 2048),
            "the same stack must always give the same name"
        );
    }

    /// And the size it was composed at is part of it: the same layers composed
    /// into 1024² and into 2048² are different pixels.
    #[test]
    fn the_composed_size_is_part_of_the_drape_identity() {
        use super::{drape_identity, ImageryCoord};
        let only = ImageryCoord {
            level: 4,
            x: 1,
            y: 2,
        };
        assert_ne!(drape_identity([only], 1024), drape_identity([only], 2048));
    }

    /// No layers is still a name, and it must not collide with one layer.
    #[test]
    fn an_empty_stack_has_its_own_name() {
        use super::{drape_identity, ImageryCoord};
        let only = ImageryCoord {
            level: 0,
            x: 0,
            y: 0,
        };
        assert_ne!(drape_identity([], 2048), drape_identity([only], 2048));
    }
    use super::*;
    use crate::content::{DecodedMesh, MaterialDesc};
    use crate::geo::geodetic_to_ecef;
    use glam::Mat4;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// The host's ceiling is a number: a device that binds more than it
    /// allows gets the ceiling, one that binds less gets what it binds, and
    /// no ceiling takes a shader below the 3×3 a drape needs. The default
    /// ceiling is the one `imagery_slots` has always applied.
    #[test]
    fn the_slot_ceiling_is_the_hosts_and_never_below_the_floor() {
        // Metal reports 96–128: the ceiling decides.
        assert_eq!(imagery_slots_capped(96, MIN_IMAGERY_SLOTS), 9);
        assert_eq!(imagery_slots_capped(96, 16), 16);
        assert_eq!(imagery_slots_capped(128, 1024), 126);
        // WebGL2 and the WebGPU baseline report 16, one for the base colour
        // and one for the sea.
        assert_eq!(imagery_slots_capped(16, 25), 14);
        assert_eq!(imagery_slots_capped(16, 9), 9);
        // A ceiling under the floor is the floor.
        assert_eq!(imagery_slots_capped(96, 0), MIN_IMAGERY_SLOTS);
        assert_eq!(imagery_slots_capped(96, 4), MIN_IMAGERY_SLOTS);
        // The default ceiling is USEFUL_IMAGERY_SLOTS; a host's own number wins.
        for reported in [10, 16, 32, 96, 128, 1024] {
            assert_eq!(
                imagery_slots(reported),
                imagery_slots_capped(reported, USEFUL_IMAGERY_SLOTS)
            );
        }
        assert_eq!(imagery_slots(128), 25);
        assert_eq!(imagery_slots_capped(128, MIN_IMAGERY_SLOTS), 9);
    }

    #[test]
    fn containing_tile_is_deepest_single_cover() {
        let wm = TilingScheme::web_mercator();
        // A tiny rect near the equator/prime meridian: the deepest tile that
        // still contains it should be reasonably deep, and unique.
        let rect = GeoRect {
            west: 0.001,
            south: 0.001,
            east: 0.0011,
            north: 0.0011,
        };
        let tile = wm.containing_tile(&rect);
        // The rect must lie inside the chosen tile's extent.
        let (x0, y0, x1, y1) = wm.tile_extent(tile);
        let nw = wm.projection.to_normalized(Geodetic {
            lon: rect.west,
            lat: rect.north,
            height: 0.0,
        });
        let se = wm.projection.to_normalized(Geodetic {
            lon: rect.east,
            lat: rect.south,
            height: 0.0,
        });
        assert!(x0 <= nw.0 && se.0 <= x1 && y0 <= nw.1 && se.1 <= y1);
        // One level deeper would split the rect across tiles.
        assert!(wm.tiles_in_rectangle(&rect, tile.level + 1).len() > 1);
    }

    #[test]
    fn drape_single_attaches_texture_and_uvs() {
        // A flat geometry tile near (lon 0.01, lat 0.01).
        let center = geodetic_to_ecef(Geodetic {
            lon: 0.01,
            lat: 0.01,
            height: 0.0,
        });
        let p = |lon: f64, lat: f64| {
            let e = geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: 0.0,
            }) - center;
            [e.x as f32, e.y as f32, e.z as f32]
        };
        let mut content = DecodedTileContent {
            points: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            meshes: vec![DecodedMesh {
                bound: None,
                positions: vec![p(0.009, 0.011), p(0.011, 0.011), p(0.009, 0.009)],
                normals: None,
                uvs: None,
                indices: vec![0, 1, 2],
                material: MaterialDesc::default(),
            }],
            textures: Vec::new(),
            imagery: Vec::new(),
            local_origin_ecef: center,
            transform_local: Mat4::IDENTITY,
        };
        let rect = GeoRect {
            west: 0.009,
            south: 0.009,
            east: 0.011,
            north: 0.011,
        };
        let wm = TilingScheme::web_mercator();
        let attachment = single_tile_attachment(&content, &rect, &wm);
        assert_eq!(attachment.uvs.len(), 1);
        assert_eq!(attachment.uvs[0].len(), 3);
        // All uvs inside [0,1] (the geometry fits in the chosen imagery tile).
        for uv in &attachment.uvs[0] {
            assert!((0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1]));
        }

        let tex = DecodedTexture::from_rgba8(1, 1, vec![1, 2, 3, 255]);
        drape_single(&mut content, &attachment, tex);
        assert_eq!(content.textures.len(), 1);
        assert_eq!(content.meshes[0].material.base_color_texture, Some(0));
        assert!(content.meshes[0].uvs.is_some());
    }

    /// The inverse must actually invert, away from the clamped poles — every
    /// rectangle an imagery tile is placed by is read back through it.
    #[test]
    fn normalized_projection_round_trips() {
        for projection in [Projection::WebMercator, Projection::Geographic] {
            for lon in [-3.0, -0.4, 0.0, 1.2, 3.0] {
                for lat in [-1.4, -0.7, 0.0, 0.3, 1.4] {
                    let g = Geodetic {
                        lon,
                        lat,
                        height: 0.0,
                    };
                    let (x, y) = projection.to_normalized(g);
                    let back = projection.from_normalized(x, y);
                    assert!(
                        (back.lon - lon).abs() < 1e-9 && (back.lat - lat).abs() < 1e-9,
                        "{projection:?} at ({lon}, {lat}) came back ({}, {})",
                        back.lon,
                        back.lat
                    );
                }
            }
        }
    }

    /// A tile's rectangle is its normalized extent read back through the
    /// projection — so projecting the rectangle's corners must return the
    /// extent it came from. Under Web Mercator this is the nonlinear direction,
    /// which is exactly where a wrong inverse would hide.
    #[test]
    fn a_tile_rect_projects_back_to_its_extent() {
        for scheme in [TilingScheme::web_mercator(), TilingScheme::geographic()] {
            for c in [coord(0, 0, 0), coord(3, 5, 2), coord(9, 100, 300)] {
                let (nx, ny) = scheme.tiles_at(c.level);
                if c.x >= nx || c.y >= ny {
                    continue;
                }
                let rect = scheme.tile_rect(c);
                let (x0, y0, x1, y1) = scheme.tile_extent(c);
                let nw = scheme.projection.to_normalized(Geodetic {
                    lon: rect.west,
                    lat: rect.north,
                    height: 0.0,
                });
                let se = scheme.projection.to_normalized(Geodetic {
                    lon: rect.east,
                    lat: rect.south,
                    height: 0.0,
                });
                assert!(
                    (nw.0 - x0).abs() < 1e-9 && (nw.1 - y0).abs() < 1e-9,
                    "{c:?} north-west: {nw:?} vs ({x0}, {y0})"
                );
                assert!(
                    (se.0 - x1).abs() < 1e-9 && (se.1 - y1).abs() < 1e-9,
                    "{c:?} south-east: {se:?} vs ({x1}, {y1})"
                );
                assert!(rect.width() > 0.0 && rect.height() > 0.0);
            }
        }
    }

    fn tex1x1() -> Arc<DecodedTexture> {
        Arc::new(DecodedTexture::from_rgba8(1, 1, vec![0, 0, 0, 255]))
    }

    /// The invariant the whole layered model rests on: a point on the ground
    /// has one texture coordinate, and going there through the geometry tile's
    /// uv space must land where the imagery tile's own uv space puts it.
    ///
    /// Checked in both directions of nesting, because they are the two real
    /// cases and they exercise opposite signs: imagery finer than the geometry
    /// (several layers tiling it) and imagery coarser (one ancestor standing in
    /// for a tile still loading).
    #[test]
    fn a_placed_layer_agrees_with_the_imagery_tile_s_own_uvs() {
        let tile = GeoRect {
            west: 0.10,
            south: 0.20,
            east: 0.14,
            north: 0.26,
        };
        let finer = GeoRect {
            west: 0.11,
            south: 0.22,
            east: 0.13,
            north: 0.25,
        };
        let coarser = GeoRect {
            west: 0.00,
            south: 0.10,
            east: 0.40,
            north: 0.60,
        };

        // A realistic texture size, because the mapping now carries a
        // half-texel inset and a 1×1 texture makes that inset a quarter of the
        // image — true to the rule, useless as a fixture.
        const SIZE: u32 = 256;
        let texture = Arc::new(DecodedTexture::from_rgba8(
            SIZE,
            SIZE,
            vec![255; (SIZE * SIZE * 4) as usize],
        ));
        for imagery in [finer, coarser] {
            let layer = ImageryLayer::placed(coord(5, 1, 1), Arc::clone(&texture), &tile, &imagery);
            for (lon, lat) in [(0.115, 0.23), (0.125, 0.245), (0.12, 0.225)] {
                let tile_uv = [
                    (lon - tile.west) / tile.width(),
                    (tile.north - lat) / tile.height(),
                ];
                let got = [
                    tile_uv[0] * f64::from(layer.scale[0]) + f64::from(layer.translation[0]),
                    tile_uv[1] * f64::from(layer.scale[1]) + f64::from(layer.translation[1]),
                ];
                let want = [
                    (lon - imagery.west) / imagery.width(),
                    (imagery.north - lat) / imagery.height(),
                ];
                // Within half a texel, deliberately: the mapping is inset by
                // exactly that so a bilinear fetch never reaches outside the
                // tile and picks up a duplicated edge texel instead of the
                // neighbour's — the other half of a seam. What is under test is
                // that the affine transform is *right*, not that it is
                // uninset.
                let half_texel = 0.5 / f64::from(SIZE);
                assert!(
                    (got[0] - want[0]).abs() <= half_texel
                        && (got[1] - want[1]).abs() <= half_texel,
                    "({lon}, {lat}) mapped to {got:?}, the imagery tile says {want:?}"
                );
            }
        }
    }

    /// When a provider has no tile at the level wanted, the four descendants
    /// stand on their parent's pixels — but each must still answer only for its
    /// own quarter, or they blend over each other. The affine map is the
    /// parent's, identically for all four; only the mask differs.
    #[test]
    fn ancestor_substitution_shares_one_texture_across_disjoint_quarters() {
        let tile = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1.0,
            north: 1.0,
        };
        let parent = tile; // the ancestor happens to span the geometry tile
        let quarters = [
            (
                "north-west",
                GeoRect {
                    west: 0.0,
                    south: 0.5,
                    east: 0.5,
                    north: 1.0,
                },
                [0.0, 0.0, 0.5, 0.5],
            ),
            (
                "north-east",
                GeoRect {
                    west: 0.5,
                    south: 0.5,
                    east: 1.0,
                    north: 1.0,
                },
                [0.5, 0.0, 1.0, 0.5],
            ),
            (
                "south-west",
                GeoRect {
                    west: 0.0,
                    south: 0.0,
                    east: 0.5,
                    north: 0.5,
                },
                [0.0, 0.5, 0.5, 1.0],
            ),
            (
                "south-east",
                GeoRect {
                    west: 0.5,
                    south: 0.0,
                    east: 1.0,
                    north: 0.5,
                },
                [0.5, 0.5, 1.0, 1.0],
            ),
        ];
        let texture = tex1x1();
        let mut placement = None;
        for (name, _covers, expected) in quarters {
            let layer = ImageryLayer::substituted(
                coord(3, 1, 1),
                Arc::clone(&texture),
                &tile,
                &parent,
                expected,
            );
            assert_eq!(layer.coverage, expected, "{name}");
            // Every sibling reads the parent the same way — only the mask
            // moves. Compared to each other rather than to a literal, because
            // the absolute numbers now carry the half-texel inset and the
            // invariant under test is the *sharing*.
            let this = (layer.translation, layer.scale);
            match placement {
                None => placement = Some(this),
                Some(first) => assert_eq!(this, first, "{name} reads the parent differently"),
            }
            assert!(Arc::ptr_eq(&layer.texture, &texture), "{name} copied");
        }
    }

    /// Coverage is what masks a layer outside its own ground, and it must be
    /// stated in the geometry tile's uv space with v southward. A layer nested
    /// inside the tile covers a strict sub-rectangle; one containing the tile
    /// covers all of it.
    #[test]
    fn coverage_masks_a_finer_layer_and_admits_a_coarser_one() {
        let tile = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1.0,
            north: 1.0,
        };
        // The north-east quarter of the tile.
        let quarter = GeoRect {
            west: 0.5,
            south: 0.5,
            east: 1.0,
            north: 1.0,
        };
        let layer = ImageryLayer::placed(coord(1, 1, 0), tex1x1(), &tile, &quarter);
        // u from the west edge, v from the NORTH edge: the north-east quarter is
        // the upper half in v, not the lower.
        // The interior edges are exact; the two that touch the tile's own
        // boundary reach a hair past it, so an interpolated uv landing an ULP
        // outside is still covered. See `EDGE_REACH`.
        assert_eq!(layer.coverage[0], 0.5, "the interior west edge is exact");
        assert_eq!(layer.coverage[3], 0.5, "the interior south edge is exact");
        assert!(
            layer.coverage[1] < 0.0,
            "the north edge reaches past the tile"
        );
        assert!(
            layer.coverage[2] > 1.0,
            "the east edge reaches past the tile"
        );
        assert!(layer.is_visible());

        let containing = GeoRect {
            west: -1.0,
            south: -1.0,
            east: 2.0,
            north: 2.0,
        };
        let ancestor = ImageryLayer::placed(coord(0, 0, 0), tex1x1(), &tile, &containing);
        // A layer containing the whole tile covers all of it, and reaches a
        // hair past every edge so no interpolated uv falls through.
        assert!(ancestor.coverage[0] < 0.0 && ancestor.coverage[1] < 0.0);
        assert!(ancestor.coverage[2] > 1.0 && ancestor.coverage[3] > 1.0);
        assert!(ancestor.scale[0] < 1.0 && ancestor.scale[1] < 1.0);
        assert!(ancestor.is_visible());
    }

    /// A layer that only touches the tile along an edge draws nothing, and tile
    /// grids being half-open makes that a routine outcome rather than a corner
    /// case. It still costs a texture binding, so it is worth naming.
    #[test]
    fn a_layer_touching_only_an_edge_is_not_visible() {
        let tile = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1.0,
            north: 1.0,
        };
        let east_neighbour = GeoRect {
            west: 1.0,
            south: 0.0,
            east: 2.0,
            north: 1.0,
        };
        let layer = ImageryLayer::placed(coord(1, 1, 0), tex1x1(), &tile, &east_neighbour);
        assert!(!layer.is_visible(), "coverage {:?}", layer.coverage);
    }

    /// Reprojection is a resample, so the cheapest correct answer is not to do
    /// it. A geographic provider has nothing to remap at all; a deep Mercator
    /// tile distorts by less than one texel across its own height.
    #[test]
    fn reprojection_is_skipped_where_it_would_change_nothing() {
        let src = DecodedTexture::from_rgba8(256, 256, vec![128; 256 * 256 * 4]);
        let geo = TilingScheme::geographic();
        assert!(
            reproject_tile_to_geographic(&src, &geo, coord(4, 3, 2)).is_none(),
            "a geographic provider is already in the target spacing"
        );

        let wm = TilingScheme::web_mercator();
        // A shallow tile spans tens of degrees: the latitude remap is gross.
        assert!(reproject_tile_to_geographic(&src, &wm, coord(2, 1, 1)).is_some());
        // A deep one spans a few metres, well under a texel of distortion.
        let deep = coord(19, 100_000, 100_000);
        assert!(
            reproject_tile_to_geographic(&src, &wm, deep).is_none(),
            "{:?} rad tall over 256 texels",
            wm.tile_rect(deep).height()
        );
    }

    /// Reprojecting a tile must not move its own corners — they are the fixed
    /// points of the remap, and they are what the affine placement relies on.
    #[test]
    fn reprojection_keeps_a_tile_within_its_own_rectangle() {
        // A vertical ramp: row 0 black, last row white. After a latitude remap
        // the ends must still be the ends, whatever happened in between.
        let (w, h) = (16u32, 16u32);
        let mut rgba8 = Vec::with_capacity((w * h * 4) as usize);
        for row in 0..h {
            let v = (row * 255 / (h - 1)) as u8;
            for _ in 0..w {
                rgba8.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let src = DecodedTexture::from_rgba8(w, h, rgba8);
        let wm = TilingScheme::web_mercator();
        let out = reproject_tile_to_geographic(&src, &wm, coord(2, 1, 1)).expect("reprojected");
        assert_eq!((out.width, out.height), (w, h));
        let first = out.rgba8().unwrap()[0];
        let last = out.rgba8().unwrap()[((h - 1) * w * 4) as usize];
        assert!(first < 8, "north edge drifted to {first}");
        assert!(last > 247, "south edge drifted to {last}");
    }

    #[test]
    fn normalized_projection_reference_points() {
        let wm = Projection::WebMercator;
        let (x, y) = wm.to_normalized(Geodetic {
            lon: 0.0,
            lat: 0.0,
            height: 0.0,
        });
        assert!((x - 0.5).abs() < 1e-12 && (y - 0.5).abs() < 1e-12);
        // North pole clamps to the top edge of the mercator square.
        let (_, y) = wm.to_normalized(Geodetic {
            lon: 0.0,
            lat: 1.5,
            height: 0.0,
        });
        assert!(y.abs() < 1e-6, "y = {y}");

        let geo = Projection::Geographic;
        let (x, y) = geo.to_normalized(Geodetic {
            lon: -std::f64::consts::PI,
            lat: std::f64::consts::FRAC_PI_2,
            height: 0.0,
        });
        assert!((x - 0.0).abs() < 1e-12 && (y - 0.0).abs() < 1e-12);
    }

    #[test]
    fn tile_counts_and_extents() {
        let wm = TilingScheme::web_mercator();
        assert_eq!(wm.tiles_at(0), (1, 1));
        assert_eq!(wm.tiles_at(3), (8, 8));
        let geo = TilingScheme::geographic();
        assert_eq!(geo.tiles_at(0), (2, 1));

        let (x0, y0, x1, y1) = wm.tile_extent(ImageryCoord {
            level: 1,
            x: 1,
            y: 0,
        });
        assert_eq!((x0, y0, x1, y1), (0.5, 0.0, 1.0, 0.5));
    }

    #[test]
    fn level_selection_is_monotonic_and_clamped() {
        let wm = TilingScheme::web_mercator();
        let wide = GeoRect {
            west: -1.0,
            south: 0.0,
            east: 1.0,
            north: 0.5,
        };
        let narrow = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1e-4,
            north: 1e-4,
        };
        let lw = wm.level_for_rectangle(&wide, 512.0);
        let ln = wm.level_for_rectangle(&narrow, 512.0);
        assert!(ln > lw, "narrower extent → deeper level ({ln} vs {lw})");
        assert!(ln <= wm.maximum_level);
        let tiny = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 1e-12,
            north: 1e-12,
        };
        assert_eq!(wm.level_for_rectangle(&tiny, 512.0), wm.maximum_level);
    }

    /// The call that froze the geometry server.
    ///
    /// On a zoom-out the traversal asks for a coarse terrain tile — a rectangle
    /// spanning a continent — while the imagery level still comes from where
    /// the camera was a moment ago, near the ground. Asking level 19 of a
    /// world-sized rectangle is about `10^11` tiles; the old implementation
    /// built a `Vec` of every one of them to read its two corners, on the
    /// server thread, and never came back. The selection stopped updating and
    /// the ground went black everywhere the stale selection did not cover.
    ///
    /// Without the fix this test does not fail — it hangs, which is a loud
    /// enough failure.
    /// A level nobody would ask for on purpose, which is when arithmetic bugs
    /// arrive: the level here is derived from a camera altitude, and an altitude
    /// can be absurd for one frame.
    #[test]
    fn an_absurd_level_is_clamped_rather_than_shifting_off_the_end() {
        let wm = TilingScheme::web_mercator();
        let (nx, ny) = wm.tiles_at(64);
        assert_eq!(wm.tiles_at(TilingScheme::MAX_LEVEL), (nx, ny));
        assert!(nx > 0 && ny > 0, "a world is never zero tiles wide");
        // And the product of two of them still fits, which is the real bound.
        assert!(
            nx.checked_mul(ny).is_some(),
            "the mosaic count must not wrap"
        );
    }

    #[test]
    fn a_world_rectangle_at_the_deepest_level_coarsens_instead_of_enumerating() {
        use std::f64::consts::PI;
        let wm = TilingScheme::web_mercator();
        let world = GeoRect {
            west: -PI,
            south: -1.4,
            east: PI,
            north: 1.4,
        };
        let mosaic = wm.mosaic_at_level(&world, wm.maximum_level, 12);
        assert!(
            mosaic.tile_count() <= 12,
            "the mosaic must fit the layer budget, got {} tiles",
            mosaic.tile_count()
        );
        assert!(
            mosaic.level < wm.maximum_level,
            "and it can only fit by coarsening"
        );
    }

    /// The extent must be arithmetic, not a walk: the range is read straight
    /// off the projection whatever the level, and reading it must not depend on
    /// how many tiles lie inside it.
    #[test]
    fn the_tile_range_agrees_with_the_enumeration_it_replaced() {
        let wm = TilingScheme::web_mercator();
        let rect = GeoRect {
            west: -0.1,
            south: -0.1,
            east: 0.1,
            north: 0.1,
        };
        for level in 0..=6 {
            let (x0, x1, y0, y1) = wm.tile_range(&rect, level);
            let tiles = wm.tiles_in_rectangle(&rect, level);
            let xs: Vec<u64> = tiles.iter().map(|t| t.x).collect();
            let ys: Vec<u64> = tiles.iter().map(|t| t.y).collect();
            assert_eq!(Some(&x0), xs.iter().min(), "x0 at z{level}");
            assert_eq!(Some(&x1), xs.iter().max(), "x1 at z{level}");
            assert_eq!(Some(&y0), ys.iter().min(), "y0 at z{level}");
            assert_eq!(Some(&y1), ys.iter().max(), "y1 at z{level}");
        }
    }

    #[test]
    fn tiles_in_rectangle_cover_boundaries() {
        let wm = TilingScheme::web_mercator();
        // A rect straddling the equator and prime meridian at level 1:
        // all four tiles.
        let rect = GeoRect {
            west: -0.1,
            south: -0.1,
            east: 0.1,
            north: 0.1,
        };
        let tiles = wm.tiles_in_rectangle(&rect, 1);
        assert_eq!(tiles.len(), 4);
        // Fully inside one tile.
        let rect = GeoRect {
            west: 0.2,
            south: -0.4,
            east: 0.3,
            north: -0.3,
        };
        let tiles = wm.tiles_in_rectangle(&rect, 1);
        assert_eq!(
            tiles,
            vec![ImageryCoord {
                level: 1,
                x: 1,
                y: 1
            }]
        );
    }

    #[test]
    fn uvs_map_known_points_into_the_tile() {
        let wm = TilingScheme::web_mercator();
        // Level-1 tile (1,1): lon [0, π], lat [-85°, 0].
        let tile = ImageryCoord {
            level: 1,
            x: 1,
            y: 1,
        };
        let origin = DVec3::ZERO;
        let p = |lon: f64, lat: f64| {
            let e = geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: 0.0,
            });
            [e.x as f32, e.y as f32, e.z as f32]
        };
        // North-west corner of the tile (lon 0, lat 0) → uv (0, 0);
        // mid-longitude on the equator → u 0.5, v 0.
        let uvs = wm.uvs_for_positions(
            &[p(0.0, 0.0), p(std::f64::consts::FRAC_PI_2, 0.0)],
            origin,
            tile,
        );
        assert!(uvs[0][0] < 1e-3 && uvs[0][1] < 1e-3, "{:?}", uvs[0]);
        assert!(
            (uvs[1][0] - 0.5).abs() < 1e-3 && uvs[1][1] < 1e-3,
            "{:?}",
            uvs[1]
        );
    }

    /// Texels that follow no pattern, the same at every run.
    fn noise(width: u32, height: u32, seed: u32) -> Vec<u8> {
        let mut x = seed.wrapping_mul(2_654_435_761).max(1);
        (0..width * height * 4)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 11) as u8
            })
            .collect()
    }

    /// **A level halved here is the level `image` makes**: the filter
    /// written for halving is its `Triangle`, texel for texel — on squares,
    /// on strips, down to one texel, and on flat extremes.
    #[test]
    fn a_halved_level_is_the_one_image_resizes() {
        use image::{imageops, ImageBuffer, Rgba};
        for (i, (w, h)) in [
            (256, 256),
            (512, 256),
            (64, 128),
            (8, 8),
            (4, 2),
            (2, 2),
            (2, 1),
            (1, 2),
            (16, 1),
            (1, 16),
            (6, 10),
        ]
        .into_iter()
        .enumerate()
        {
            for texels in [noise(w, h, i as u32 + 1), vec![255u8; (w * h * 4) as usize]] {
                let view = ImageBuffer::<Rgba<u8>, _>::from_raw(w, h, texels.as_slice()).unwrap();
                let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
                let theirs = imageops::resize(&view, nw, nh, imageops::FilterType::Triangle);
                let ours = halved(w, h, &texels).expect("even sides halve");
                assert_eq!(ours, theirs.into_raw(), "{w}x{h}");
            }
        }
        // Odd sides are left to `image`.
        assert!(halved(5, 4, &noise(5, 4, 9)).is_none());
    }

    /// **A texture reprojected is the texture a texel-by-texel walk makes**:
    /// finding a column's and a row's source texels once each changes none.
    #[test]
    fn a_reprojection_is_the_texel_by_texel_one() {
        let (w, h) = (64u32, 48u32);
        let src = DecodedTexture::from_rgba8(w, h, noise(w, h, 7));
        let rect = GeoRect {
            west: 0.10,
            south: 0.78,
            east: 0.13,
            north: 0.80,
        };
        for projection in [Projection::WebMercator, Projection::Geographic] {
            let (x0, y1) = projection.to_normalized(Geodetic {
                lon: rect.west,
                lat: rect.south,
                height: 0.0,
            });
            let (x1, y0) = projection.to_normalized(Geodetic {
                lon: rect.east,
                lat: rect.north,
                height: 0.0,
            });
            // A source a little wider than the rectangle, so some texels clamp.
            let extent = (x0 + 0.0002, y0 - 0.0003, x1 + 0.0004, y1 - 0.0001);
            let got = reproject_to_geographic(&src, extent, &rect, projection);
            let pixels = src.rgba8().unwrap();
            let mut want = vec![0u8; (w * h * 4) as usize];
            for row in 0..h {
                let lat = rect.north - (row as f64 / (h - 1) as f64) * (rect.north - rect.south);
                for col in 0..w {
                    let lon = rect.west + (col as f64 / (w - 1) as f64) * (rect.east - rect.west);
                    let (mx, my) = projection.to_normalized(Geodetic {
                        lon,
                        lat,
                        height: 0.0,
                    });
                    let su = ((mx - extent.0) / (extent.2 - extent.0)).clamp(0.0, 1.0);
                    let sv = ((my - extent.1) / (extent.3 - extent.1)).clamp(0.0, 1.0);
                    let di = ((row * w + col) * 4) as usize;
                    want[di..di + 4].copy_from_slice(&bilinear((w, h, pixels), su, sv));
                }
            }
            assert_eq!(got.rgba8().unwrap(), want.as_slice());
        }
    }

    #[test]
    fn mip_chain_halves_down_to_one_texel() {
        let src = DecodedTexture::from_rgba8(8, 4, vec![128; 8 * 4 * 4]);
        let chain = mip_chain(&src);
        // 8×4 → 4×2 → 2×1 → 1×1: the WebGPU `max(1, size >> level)` rule, so
        // the chain runs past the shorter side rather than stopping at it.
        let sizes: Vec<(u32, u32)> = chain.iter().map(|t| (t.width, t.height)).collect();
        assert_eq!(sizes, vec![(4, 2), (2, 1), (1, 1)]);
        for level in &chain {
            assert_eq!(
                level.texels.byte_len(),
                (level.width * level.height * 4) as usize,
                "each level is tightly packed RGBA8"
            );
        }
    }

    #[test]
    fn mip_chain_of_a_flat_image_keeps_its_colour() {
        // A box filter over a constant image is that constant: this catches a
        // downsample that misreads the row stride or drops the alpha channel.
        let src = DecodedTexture::from_rgba8(4, 4, [40u8, 90, 200, 255].repeat(4 * 4));
        for level in mip_chain(&src) {
            for texel in level.rgba8().unwrap().as_chunks::<4>().0 {
                assert_eq!(texel, &[40, 90, 200, 255]);
            }
        }
    }

    #[test]
    fn mip_chain_of_a_single_texel_is_empty() {
        let src = DecodedTexture::from_rgba8(1, 1, vec![255; 4]);
        assert!(mip_chain(&src).is_empty(), "nothing left to halve");
    }

    #[test]
    fn rectangle_from_region_obb_matches_region() {
        let region = [-0.0102, 0.7820, -0.0073, 0.7833, 0.0, 500.0];
        let obb = crate::geo::region_to_obb(&region);
        let rect = rectangle_from_obb(&obb);
        // The OBB is conservative: the rect must contain the region with a
        // modest margin.
        assert!(rect.west <= region[0] && rect.east >= region[2]);
        assert!(rect.south <= region[1] && rect.north >= region[3]);
        assert!(rect.width() < (region[2] - region[0]) * 1.5);
    }

    /// A store shared by the tests: records every write so a test can assert
    /// what was cached, not merely that a second read succeeded.
    #[derive(Default)]
    struct MemStore {
        entries: Mutex<HashMap<String, Bytes>>,
        writes: Mutex<Vec<(String, Option<std::time::Duration>)>>,
        /// Entries past their lifetime: a miss for `get`, kept for `get_stale`.
        expired: Mutex<HashMap<String, Bytes>>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl ContentStore for MemStore {
        async fn get(&self, key: &str) -> Option<Bytes> {
            self.entries.lock().expect("lock").get(key).cloned()
        }
        async fn get_stale(&self, key: &str) -> Option<Bytes> {
            let fresh = self.entries.lock().expect("lock").get(key).cloned();
            fresh.or_else(|| self.expired.lock().expect("lock").get(key).cloned())
        }
        async fn put(&self, key: &str, value: Bytes, ttl: Option<std::time::Duration>) {
            self.entries
                .lock()
                .expect("lock")
                .insert(key.to_owned(), value);
            self.writes
                .lock()
                .expect("lock")
                .push((key.to_owned(), ttl));
        }
    }

    /// Counts how many times the origin was actually asked.
    struct CountingImagery {
        calls: Mutex<u32>,
        ttl: Option<std::time::Duration>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl ImageryProvider for CountingImagery {
        fn tiling_scheme(&self) -> TilingScheme {
            TilingScheme::web_mercator()
        }
        async fn fetch_tile_bytes(&self, _c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
            *self.calls.lock().expect("lock") += 1;
            Ok(Fetched {
                value: Bytes::from_static(b"encoded"),
                ttl: self.ttl,
            })
        }
    }

    fn coord(level: u32, x: u64, y: u64) -> ImageryCoord {
        ImageryCoord { level, x, y }
    }

    /// An origin that cannot answer: offline.
    struct OfflineImagery;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl ImageryProvider for OfflineImagery {
        fn tiling_scheme(&self) -> TilingScheme {
            TilingScheme::web_mercator()
        }
        async fn fetch_tile_bytes(&self, _c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
            Err(RasterError::Fetch(FetchError::Io {
                url: Url::parse("https://imagery.invalid/3/4/5").expect("url"),
                message: "offline".to_owned(),
            }))
        }
    }

    /// Offline, a tile the store holds past its lifetime is served rather
    /// than failed: stale imagery, never a bare tile. A remembered absence is
    /// never served as a picture.
    #[test]
    fn offline_an_expired_imagery_tile_is_served_stale() {
        let store = Arc::new(MemStore::default());
        let provider = CachedImagery::new(OfflineImagery, store.clone(), "test");
        let (old, absent) = (coord(3, 4, 5), coord(3, 4, 6));
        for (c, v) in [
            (old, Bytes::from_static(b"old-picture")),
            (absent, crate::storage::ABSENT),
        ] {
            store
                .expired
                .lock()
                .expect("lock")
                .insert(provider.key(c), v);
        }
        let got =
            futures_executor::block_on(provider.fetch_tile_bytes(old)).expect("the stale tile");
        assert_eq!(got.value, Bytes::from_static(b"old-picture"));
        assert!(futures_executor::block_on(provider.fetch_tile_bytes(absent)).is_err());
        assert!(futures_executor::block_on(provider.fetch_tile_bytes(coord(3, 0, 0))).is_err());
    }

    /// Any provider, under terms that let its tiles be kept only as long as
    /// the origin's headers state.
    struct HeadersOnly<P>(P);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl<P: ImageryProvider> ImageryProvider for HeadersOnly<P> {
        fn tiling_scheme(&self) -> TilingScheme {
            self.0.tiling_scheme()
        }
        fn terms(&self) -> ImageryTerms {
            ImageryTerms {
                storage: Storage::OriginHeadersOnly,
                ..ImageryTerms::default()
            }
        }
        async fn fetch_tile_bytes(&self, c: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
            self.0.fetch_tile_bytes(c).await
        }
    }

    /// Under header-only terms a tile is stored when the origin stated a
    /// lifetime, and not when it said nothing: the store's own policy is not
    /// the origin's.
    #[test]
    fn header_only_terms_store_only_a_stated_lifetime() {
        let stated = Some(std::time::Duration::from_secs(600));
        for (ttl, writes) in [(stated, 1), (None, 0), (Some(std::time::Duration::ZERO), 0)] {
            let store = Arc::new(MemStore::default());
            let provider = CachedImagery::new(
                HeadersOnly(CountingImagery {
                    calls: Mutex::new(0),
                    ttl,
                }),
                store.clone(),
                "test",
            );
            futures_executor::block_on(provider.fetch_tile_bytes(coord(3, 4, 5))).expect("fetch");
            assert_eq!(store.writes.lock().expect("lock").len(), writes, "{ttl:?}");
        }
    }

    /// Under header-only terms an origin that cannot answer is not covered
    /// for by a copy past its lifetime, and an absence is not remembered.
    #[test]
    fn header_only_terms_never_serve_stale_nor_remember_absence() {
        let store = Arc::new(MemStore::default());
        let provider = CachedImagery::new(HeadersOnly(OfflineImagery), store.clone(), "test");
        let old = coord(3, 4, 5);
        store
            .expired
            .lock()
            .expect("lock")
            .insert(provider.key(old), Bytes::from_static(b"old-picture"));
        assert!(futures_executor::block_on(provider.fetch_tile_bytes(old)).is_err());
        assert!(store.writes.lock().expect("lock").is_empty());
    }

    /// Unrestricted terms are the default: nothing changes for a provider
    /// that states none.
    #[test]
    fn the_default_terms_restrict_nothing() {
        let terms = ImageryTerms::default();
        assert!(terms.may_store(None));
        assert!(terms.may_serve_stale());
        assert_eq!(terms.prefetch, Prefetch::Allowed);
        assert_eq!(terms.mixing, Mixing::Open);
        assert_eq!(terms.layer, Layer::Base);
    }

    #[test]
    fn a_cached_provider_asks_the_origin_once() {
        let store = Arc::new(MemStore::default());
        let ttl = Some(std::time::Duration::from_secs(600));
        let inner = CountingImagery {
            calls: Mutex::new(0),
            ttl,
        };
        let provider = CachedImagery::new(inner, store.clone(), "test");

        let c = coord(3, 4, 5);
        let first = futures_executor::block_on(provider.fetch_tile_bytes(c)).expect("first");
        let second = futures_executor::block_on(provider.fetch_tile_bytes(c)).expect("second");

        assert_eq!(first.value, second.value);
        // The second call is served from the store, not the origin.
        let calls = *provider.inner.calls.lock().expect("lock");
        assert_eq!(calls, 1, "origin asked {calls} times");
    }

    #[test]
    fn a_cached_provider_stores_the_bytes_as_served_with_their_ttl() {
        let store = Arc::new(MemStore::default());
        let ttl = Some(std::time::Duration::from_secs(600));
        let provider = CachedImagery::new(
            CountingImagery {
                calls: Mutex::new(0),
                ttl,
            },
            store.clone(),
            "test",
        );
        futures_executor::block_on(provider.fetch_tile_bytes(coord(3, 4, 5))).expect("fetch");

        let writes = store.writes.lock().expect("lock");
        let (key, written_ttl) = writes.first().expect("one write");
        assert_eq!(*written_ttl, ttl, "the origin's lifetime is forwarded");
        // Encoded as served — never the decoded RGBA, which is far larger.
        let stored = store.entries.lock().expect("lock")[key].clone();
        assert_eq!(stored, Bytes::from_static(b"encoded"));
    }

    #[test]
    fn cached_keys_separate_tiles_and_namespaces() {
        let store = Arc::new(MemStore::default());
        let mk = |ns: &str| {
            CachedImagery::new(
                CountingImagery {
                    calls: Mutex::new(0),
                    ttl: None,
                },
                store.clone(),
                ns,
            )
        };
        let (a, b) = (mk("bing"), mk("osm"));
        assert_ne!(a.key(coord(3, 4, 5)), a.key(coord(3, 4, 6)));
        // Two providers number their tiles differently: never share entries.
        assert_ne!(a.key(coord(3, 4, 5)), b.key(coord(3, 4, 5)));
    }

    #[test]
    fn template_provider_fetches_and_decodes() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Write a 2x2 PNG (red) at the expected template position.
        std::fs::create_dir_all(dir.path().join("3/5")).expect("mkdir");
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        img.save(dir.path().join("3/5/7.png")).expect("save");

        let template = format!(
            "{}/{{z}}/{{x}}/{{y}}.png",
            Url::from_directory_path(dir.path())
                .expect("dir url")
                .as_str()
                .trim_end_matches('/')
        );
        let provider = TemplateProvider::new(
            template,
            Arc::new(crate::fetch::FsFetcher),
            TilingScheme::web_mercator(),
        );
        let tex = futures_executor::block_on(provider.fetch_tile(ImageryCoord {
            level: 3,
            x: 5,
            y: 7,
        }))
        .expect("fetch");
        assert_eq!((tex.value.width, tex.value.height), (2, 2));
        assert_eq!(&tex.value.rgba8().unwrap()[0..4], &[255, 0, 0, 255]);

        // A miss is a typed error.
        let err = futures_executor::block_on(provider.fetch_tile(ImageryCoord {
            level: 1,
            x: 0,
            y: 0,
        }));
        assert!(matches!(
            err,
            Err(RasterError::Fetch(FetchError::NotFound(_)))
        ));
    }

    /// A tile server may answer in WebP: it decodes like a PNG or a JPEG,
    /// told apart by its bytes, with nothing to configure.
    #[test]
    fn a_webp_tile_decodes() {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 120, 200, 255]));
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .encode(img.as_raw(), 2, 2, image::ExtendedColorType::Rgba8)
            .expect("encode");
        assert_eq!(&webp[8..12], b"WEBP");
        let tex = decode_image(&webp).expect("a WebP tile");
        assert_eq!((tex.width, tex.height), (2, 2));
        assert_eq!(&tex.rgba8().unwrap()[0..4], &[10, 120, 200, 255]);
    }

    /// A key-value tile service names the column and the row in its query
    /// string, row first or column first as it pleases: each placeholder must
    /// land on its own parameter, and the rest of the query must survive.
    #[test]
    fn template_placeholders_expand_in_a_query_string() {
        let provider = TemplateProvider::new(
            "https://tiles.example/wmts?LAYER=a&TILEMATRIX={z}&TILEROW={y}&TILECOL={x}&FORMAT=image/jpeg",
            Arc::new(crate::fetch::FsFetcher),
            TilingScheme::web_mercator(),
        );
        let url = provider
            .tile_url(ImageryCoord {
                level: 19,
                x: 263_008,
                y: 193_067,
            })
            .expect("a well-formed url");
        assert_eq!(
            url.as_str(),
            "https://tiles.example/wmts?LAYER=a&TILEMATRIX=19&TILEROW=193067&TILECOL=263008&FORMAT=image/jpeg"
        );
    }

    /// A filled-in template — its level written in two digits, the row from
    /// the south edge — is what the provider fetches, on a grid of 512-pixel
    /// tiles from level 2.
    #[test]
    fn a_provider_fetches_what_its_filled_template_names() {
        let scheme = TilingScheme::web_mercator()
            .with_tile_size(512)
            .with_levels(2, 14);
        assert_eq!(
            (scheme.tile_size, scheme.minimum_level, scheme.maximum_level),
            (512, 2, 14)
        );
        let template = TileTemplate::parse("https://tiles.example/{Layer}/{z}/{x}/{-y}.webp")
            .with_level_format(LevelFormat::ZeroPadded { digits: 2 })
            .with_param("Layer", "relief");
        let provider =
            TemplateProvider::from_template(template, Arc::new(crate::fetch::FsFetcher), scheme);
        assert_eq!(provider.tiling_scheme().tile_size, 512);
        let url = provider
            .tile_url(ImageryCoord {
                level: 3,
                x: 2,
                y: 1,
            })
            .expect("a well-formed url");
        assert_eq!(url.as_str(), "https://tiles.example/relief/03/2/6.webp");
    }

    /// A fake key-value tile service: it answers a tile, a PNG made here,
    /// only to a request that names its layer, style, format, matrix set and
    /// a level, row and column inside its grid, and records what it was asked.
    struct KeyValueService {
        asked: std::sync::Mutex<Vec<Url>>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl crate::fetch::TileFetcher for KeyValueService {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            self.asked.lock().unwrap().push(url.clone());
            let query: std::collections::HashMap<String, String> = url
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let number = |key: &str| query.get(key).and_then(|v| v.parse::<u64>().ok());
            let well_asked = query.get("LAYER").map(String::as_str) == Some("ORTHO.2021")
                && query.get("STYLE").map(String::as_str) == Some("normal")
                && query.get("FORMAT").map(String::as_str) == Some("image/png")
                && query.get("TILEMATRIXSET").map(String::as_str) == Some("PM")
                && matches!(
                    (number("TILEMATRIX"), number("TILEROW"), number("TILECOL")),
                    (Some(z), Some(row), Some(col)) if row < 1 << z && col < 1 << z
                );
            if !well_asked {
                return Err(FetchError::NotFound(url.clone()));
            }
            let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([30, 60, 90, 255]));
            let mut png = std::io::Cursor::new(Vec::new());
            img.write_to(&mut png, image::ImageFormat::Png)
                .expect("encode");
            Ok(Bytes::from(png.into_inner()))
        }
    }

    /// A tile service addressed by key-value parameters — its layer, style
    /// and format named, a matrix set, the level, row and column under the
    /// service's own words — is read through a template, and a tile comes
    /// back from a server that checks every parameter.
    #[test]
    fn a_key_value_tile_service_is_read_through_its_template() {
        let service = Arc::new(KeyValueService {
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let template = TileTemplate::parse(
            "https://tiles.example/wmts?SERVICE=WMTS&REQUEST=GetTile&VERSION=1.0.0&LAYER={Layer}\
             &STYLE={Style}&TILEMATRIXSET=PM&TILEMATRIX={TileMatrix}&TILEROW={TileRow}\
             &TILECOL={TileCol}&FORMAT=image/png",
        )
        .with_param("Layer", "ORTHO.2021")
        .with_param("Style", "normal");
        assert_eq!(template.check("the template"), Ok(()));
        let provider = TemplateProvider::from_template(
            template,
            service.clone(),
            TilingScheme::web_mercator().with_levels(6, 19),
        );
        let at = ImageryCoord {
            level: 12,
            x: 2_100,
            y: 1_460,
        };
        let tile = futures_executor::block_on(provider.fetch_tile(at)).expect("a tile");
        assert_eq!((tile.value.width, tile.value.height), (4, 4));
        let asked = service.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0]
                .as_str()
                .contains("TILEMATRIX=12&TILEROW=1460&TILECOL=2100"),
            "{}",
            asked[0]
        );
    }

    /// A 1×1 solid texture as a shareable layer source.
    fn solid(rgba: [u8; 4]) -> Arc<DecodedTexture> {
        Arc::new(DecodedTexture::from_rgba8(1, 1, rgba.to_vec()))
    }

    /// Two imagery sets address the same ground by the same coord, and while
    /// one is being switched for the other a consumer holds both. The pool
    /// must keep them apart — or the new picture of a tile is handed the old
    /// one's resource for as long as any tile still holds it — and must still
    /// share within each.
    #[test]
    fn the_pool_shares_by_imagery_set_and_tile_together() {
        let coord = ImageryCoord {
            level: 5,
            x: 3,
            y: 7,
        };
        let mut pool: ImageryPool<&'static str> = ImageryPool::default();
        let old = pool.get_or_insert_from(0, coord, || "old");
        let new = pool.get_or_insert_from(1, coord, || "new");
        assert_eq!(
            (*old, *new),
            ("old", "new"),
            "one coord, two imagery sets, two resources"
        );
        // Within a set, still one resource per tile, built once.
        let again = pool.get_or_insert_from(1, coord, || unreachable!("already live"));
        assert!(Arc::ptr_eq(&new, &again));
        // The plain form is the first set, so a session with one set is as it
        // was.
        assert!(Arc::ptr_eq(
            &old,
            &pool.get_or_insert(coord, || unreachable!("already live"))
        ));
        assert_eq!(pool.live().len(), 2);
        // Held while some tile holds it, by the whole identity, and not after.
        assert!(pool.holds(0, coord) && pool.holds(1, coord));
        assert!(!pool.holds(2, coord));
        let elsewhere = ImageryCoord { x: 4, ..coord };
        let gone = pool.get_or_insert_from(0, elsewhere, || "gone");
        assert!(pool.holds(0, elsewhere));
        drop(gone);
        assert!(!pool.holds(0, elsewhere), "dropped by its last holder");
        assert_eq!(
            pool.live_with_coords()
                .iter()
                .filter(|(c, _)| *c == coord)
                .count(),
            2
        );
    }

    fn layer(texture: Arc<DecodedTexture>, coverage: [f32; 4]) -> ImageryLayer {
        ImageryLayer {
            source: 0,
            coord: ImageryCoord {
                level: 0,
                x: 0,
                y: 0,
            },
            texture,
            coverage,
            translation: [0.0, 0.0],
            scale: [1.0, 1.0],
        }
    }

    #[test]
    fn bake_reproduces_blend_layer_by_hand() {
        // Base colour, a full-coverage opaque red layer, then a half-alpha
        // green layer masked to the right half — the shader's own composition
        // rule, computed by hand.
        let layers = [
            layer(solid([255, 0, 0, 255]), [-0.1, -0.1, 1.1, 1.1]),
            layer(solid([0, 255, 0, 128]), [0.5, -0.1, 1.1, 1.1]),
        ];
        let baked = bake_layers(&layers, [0.2, 0.4, 0.6, 1.0], (4, 4));
        assert_eq!((baked.width, baked.height), (4, 4));
        // Left half: red only (the green layer's mask is zero there).
        assert_eq!(&baked.rgba8().unwrap()[0..4], &[255, 0, 0, 255]);
        // Right half: mix(red, green, 128/255) — 255·(1−a) then 255·a.
        let a = 128.0 / 255.0;
        let expected = [
            (255.0 * (1.0 - a) + 0.5) as u8,
            (255.0 * a + 0.5) as u8,
            0,
            255,
        ];
        assert_eq!(&baked.rgba8().unwrap()[3 * 4..3 * 4 + 4], &expected);
        // A texel no layer reaches keeps the base colour.
        let bare = bake_layers(&[], [0.2, 0.4, 0.6, 1.0], (1, 1));
        assert_eq!(&bare.rgba8().unwrap()[0..4], &[51, 102, 153, 255]);
    }

    #[test]
    fn bake_imagery_owns_the_mosaic_and_clears_the_layers() {
        let rect = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 0.01,
            north: 0.01,
        };
        let origin = geodetic_to_ecef(crate::geo::Geodetic {
            lon: 0.005,
            lat: 0.005,
            height: 0.0,
        });
        let positions = vec![[0.0f32; 3]; 3];
        let uvs = uvs_geographic(&positions, origin, &rect);
        let mut content = DecodedTileContent {
            points: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            meshes: vec![DecodedMesh {
                bound: None,
                positions,
                normals: None,
                uvs: Some(uvs),
                indices: vec![0, 1, 2],
                material: MaterialDesc {
                    base_color_factor: [1.0; 4],
                    base_color_texture: None,
                    unlit: false,
                },
            }],
            textures: Vec::new(),
            imagery: vec![layer(solid([10, 20, 30, 255]), [-0.1, -0.1, 1.1, 1.1])],
            local_origin_ecef: origin,
            transform_local: Mat4::IDENTITY,
        };

        bake_imagery(&mut content, 256);
        assert_eq!(content.textures.len(), 1, "the tile owns its mosaic now");
        assert!(content.imagery.is_empty(), "the layer stack is consumed");
        assert_eq!(content.meshes[0].material.base_color_texture, Some(0));
        // A 1×1 source floors at 64; solid colour everywhere.
        assert_eq!(content.textures[0].width, 64);
        assert_eq!(
            &content.textures[0].rgba8().unwrap()[0..4],
            &[10, 20, 30, 255]
        );

        // The cap binds: a sharp source is clamped, never exceeded.
        let mut sharp = content.clone();
        sharp.imagery = vec![layer(
            Arc::new(DecodedTexture::from_rgba8(
                512,
                512,
                vec![255; 512 * 512 * 4],
            )),
            [-0.1, -0.1, 1.1, 1.1],
        )];
        bake_imagery(&mut sharp, 128);
        assert_eq!(sharp.textures.last().expect("baked").width, 128);

        // No imagery: untouched.
        let mut plain = content.clone();
        let before = plain.textures.len();
        bake_imagery(&mut plain, 256);
        assert_eq!(plain.textures.len(), before);
    }
}
