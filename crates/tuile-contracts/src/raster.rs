// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What an imagery source is: [`ImageryProvider`], the grid its tiles are
//! cut on, the terms they come under, and the provider any URL template
//! makes.
//!
//! The tiles a provider answers with are **bytes as served**. Decoding them,
//! resampling them and draping them on ground is the engine's, and none of it
//! is here.

use crate::fetch::{FetchError, Fetched, TileFetcher};
use crate::geo::{Geodetic, WGS84_A};
use async_trait::async_trait;
use bytes::Bytes;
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
    /// The tiles, row-major NW→SE — the order the engine's `stitch_mosaic` expects.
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
pub const EDGE_REACH: f32 = 1.0e-4;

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
    /// reading it, synchronously: see [`ContentStore::holds`](crate::storage::ContentStore::holds). The default
    /// knows of no store.
    fn holds(&self, coord: ImageryCoord) -> bool {
        let _ = coord;
        false
    }

    /// What a local store holds of this provider's tiles, by level, added
    /// into `out`: see [`ContentStore::stored`](crate::storage::ContentStore::stored). The default knows of no
    /// store.
    fn stored(&self, out: &mut crate::storage::ByLevel) -> bool {
        let _ = out;
        false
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
