// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Terrain made from a height field: a relief known as a function of
//! longitude and latitude, served as quantized-mesh tiles.
//!
//! - [`Heights`]: the relief — metres above the WGS84 ellipsoid at a point,
//!   zero outside its footprint.
//! - [`Grid`]: a relief held as a regular grid of samples, read bilinearly,
//!   and box-filtered where a tile's vertices are farther apart than its
//!   samples so that a coarse mesh does not alias.
//! - [`HeightfieldSource`]: the [`TerrainSource`] that cuts a relief into
//!   the tiles of the geographic quadtree, each a regular grid of vertices
//!   with its full header ([`Header::for_vertices`]), its four edges and its
//!   oct-encoded normals. Around the footprint it answers flat tiles on the
//!   ellipsoid, down to the [`Ellipsoid`]'s levels, so that a client always
//!   has ground to draw.
//!
//! **Shared edges are shared samples.** A vertex's longitude and latitude
//! are a function of its level and its index in that level's global vertex
//! grid, never of the tile it is in, so two neighbouring tiles ask the
//! relief for the very same points along their common edge and get
//! bit-identical heights — and, from the same neighbours, the same normals.
//! The quantization of each tile to its own height range still differs by
//! up to a 65 534th of that range; the skirts a client hangs from the edges
//! cover it.
//!
//! Usable outside any viewer: a server bakes the whole pyramid by walking
//! [`HeightfieldSource::tiles`] and writing [`HeightfieldSource::tile`]
//! beside [`HeightfieldSource::layer`].

use glam::DVec3;
use tuile_core::fetch::Fetched;
use tuile_core::geo::{ecef_to_geodetic, enu_frame, geodetic_to_ecef, Geodetic, WGS84_A, WGS84_B};
pub use tuile_core::tile_steps::{TileSteps, DEFAULT_TILE_STEPS, MAX_TILE_STEPS};
use tuile_simplify::Tin;
pub use tuile_simplify::{Pass, Simplification, Tolerance, WidestFacet, WIDEST_FACET};

use crate::decode::{encode, Header};
use crate::ellipsoid::{Ellipsoid, ELLIPSOID_LEVELS};
use crate::layer::{AvailabilityRange, LayerJson};
use crate::source::{TerrainSource, TerrainSourceError};
use crate::tiling::{GeoRect, GeographicTilingScheme, TileCoord};

/// A relief: heights in metres above the WGS84 ellipsoid.
pub trait Heights: Send + Sync {
    /// The height at a point, longitude and latitude in **degrees**.
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64;

    /// The rectangle (radians) outside which every height is zero: the
    /// tiles a [`HeightfieldSource`] makes are those covering it.
    fn footprint(&self) -> GeoRect;

    /// The mean height over the box `span_lon_deg × span_lat_deg` centred on
    /// the point: what a vertex standing for that much ground should have.
    /// The default samples the centre only — right for a relief smooth at
    /// the scale of the box; a sampled one overrides it ([`Grid`]).
    fn mean_height(&self, lon_deg: f64, lat_deg: f64, span_lon_deg: f64, span_lat_deg: f64) -> f64 {
        let _ = (span_lon_deg, span_lat_deg);
        self.height(lon_deg, lat_deg)
    }
}

impl<H: Heights + ?Sized> Heights for std::sync::Arc<H> {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        (**self).height(lon_deg, lat_deg)
    }
    fn footprint(&self) -> GeoRect {
        (**self).footprint()
    }
    fn mean_height(&self, lon_deg: f64, lat_deg: f64, span_lon_deg: f64, span_lat_deg: f64) -> f64 {
        (**self).mean_height(lon_deg, lat_deg, span_lon_deg, span_lat_deg)
    }
}

/// Why a [`Grid`] could not be made.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum GridError {
    #[error("a grid needs at least 2×2 samples, not {columns}×{rows}")]
    TooSmall { columns: usize, rows: usize },
    #[error("{columns}×{rows} samples, but {len} heights")]
    Length {
        columns: usize,
        rows: usize,
        len: usize,
    },
    #[error("a grid's footprint must have an area")]
    EmptyFootprint,
}

/// A relief held as a regular grid of samples, in metres above the
/// ellipsoid.
///
/// Row-major, **row 0 along the north edge**, column 0 along the west edge,
/// as an image is: sample `(column, row)` lies at
/// `west + column · width / (columns − 1)`,
/// `north − row · height / (rows − 1)` — the first and last samples on the
/// footprint's edges. Outside the footprint the height is zero.
#[derive(Debug, Clone)]
pub struct Grid {
    columns: usize,
    rows: usize,
    heights: Vec<f32>,
    footprint: GeoRect,
    /// The footprint in degrees: what the samples are found by.
    west: f64,
    north: f64,
    /// Degrees between two samples.
    step_lon: f64,
    step_lat: f64,
    /// `halvings[k − 1]`: the grid halved `k` times, each value the mean of
    /// a block of `2^k × 2^k` samples (fewer along the last column and row
    /// when the grid's side is not a multiple of `2^k`), down to one value.
    /// What a box spanning many samples reads ([`Grid::mean_height`]).
    halvings: Vec<Halving>,
}

/// The grid halved some number of times: one mean a block of samples.
#[derive(Debug, Clone)]
struct Halving {
    columns: usize,
    rows: usize,
    means: Vec<f32>,
}

/// The fewest blocks of a halving a box spans in each direction before
/// [`Grid::mean_height`] reads that halving rather than a finer one.
///
/// Every block the box covers whole carries the exact sum of its samples;
/// only the blocks cut by the box's border stand for their samples by their
/// mean. They weigh at most `4 / MIN_BLOCKS_ACROSS` of the box, which bounds
/// the departure from the sample-by-sample mean by half the range of the
/// heights under the box, and on a plane by `1 / (4 · MIN_BLOCKS_ACROSS²)`
/// of it, a 256th. A box is then at most `2 · MIN_BLOCKS_ACROSS + 1` values
/// a side, whatever its span: about 300 reads, where the samples one by one
/// grow as the square of the span.
const MIN_BLOCKS_ACROSS: f64 = 8.0;

impl Grid {
    /// `columns × rows` heights (metres), row 0 the northernmost, over
    /// `footprint` (radians).
    pub fn new(
        columns: usize,
        rows: usize,
        heights: Vec<f32>,
        footprint: GeoRect,
    ) -> Result<Self, GridError> {
        if columns < 2 || rows < 2 {
            return Err(GridError::TooSmall { columns, rows });
        }
        if heights.len() != columns * rows {
            return Err(GridError::Length {
                columns,
                rows,
                len: heights.len(),
            });
        }
        if !(footprint.east > footprint.west && footprint.north > footprint.south) {
            return Err(GridError::EmptyFootprint);
        }
        let halvings = halvings(columns, rows, &heights);
        Ok(Self {
            columns,
            rows,
            heights,
            footprint,
            west: footprint.west.to_degrees(),
            north: footprint.north.to_degrees(),
            step_lon: footprint.width().to_degrees() / (columns - 1) as f64,
            step_lat: footprint.height().to_degrees() / (rows - 1) as f64,
            halvings,
        })
    }

    /// The same grid with every sample equal to `no_data` made a hole: the
    /// relief answers NaN wherever a hole weighs in its answer — bilinearly
    /// beside it, in any box mean that covers it. A value-coded hole would
    /// instead be mixed with its neighbours by every interpolation, a pit of
    /// `−9999 m` smeared into the ground around it; NaN survives the mixing,
    /// and whoever reads the grid sees the hole and fills it ([`Inset`]).
    ///
    /// [`Inset`]: crate::inset::Inset
    pub fn with_no_data(mut self, no_data: f32) -> Self {
        let mut holes = false;
        for h in &mut self.heights {
            if *h == no_data {
                *h = f32::NAN;
                holes = true;
            }
        }
        if holes {
            self.halvings = halvings(self.columns, self.rows, &self.heights);
        }
        self
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The sample at `(column, row)`, or zero off the grid.
    fn at(&self, column: i64, row: i64) -> f64 {
        if column < 0 || row < 0 || column >= self.columns as i64 || row >= self.rows as i64 {
            return 0.0;
        }
        f64::from(self.heights[row as usize * self.columns + column as usize])
    }

    /// Halving `k` (`0`: the samples themselves): its columns, rows, values.
    fn level(&self, k: usize) -> (usize, usize, &[f32]) {
        match k.checked_sub(1).and_then(|i| self.halvings.get(i)) {
            Some(h) => (h.columns, h.rows, &h.means),
            None => (self.columns, self.rows, &self.heights),
        }
    }

    /// The halving a box `across × down` samples wide reads: the coarsest
    /// whose blocks it still spans [`MIN_BLOCKS_ACROSS`] of each way.
    fn level_for(&self, across: f64, down: f64) -> usize {
        let blocks = across.min(down) / MIN_BLOCKS_ACROSS;
        if blocks < 2.0 {
            return 0;
        }
        // `blocks` ≥ 2: its integer part is, and so its floor's log2 ≥ 1.
        (blocks as u64).ilog2().min(self.halvings.len() as u32) as usize
    }

    /// The area-weighted mean over a box centred on `(c, r)` (fractional
    /// samples), `across × down` samples wide, read in halving `k`.
    ///
    /// A block stands for the cells of all its samples: along an axis of `n`
    /// samples, block `i` of halving `k` spans `[i·2^k − ½, min((i+1)·2^k, n)
    /// − ½]`, and weighs by how much of that the box covers. A block covered
    /// whole adds the exact sum of its samples; in halving 0, blocks are
    /// samples and this is the sample-by-sample mean.
    fn box_mean(&self, k: usize, c: f64, r: f64, across: f64, down: f64) -> f64 {
        let (columns, rows, values) = self.level(k);
        let block = (1u64 << k) as f64;
        // The blocks along an axis whose span the box overlaps, and by how
        // much: those off the grid are zeros, which weigh nothing in the
        // sum, so they are not visited — a coarse tile's box spans far more
        // ground than the grid.
        let weights = |centre: f64, width: f64, count: usize, samples: usize| {
            let half = width.max(1.0) / 2.0;
            let (lo, hi) = (centre - half, centre + half);
            let first = (((lo + 0.5) / block).floor() as i64).max(0);
            let last = (((hi + 0.5) / block).floor() as i64).min(count as i64 - 1);
            (first..=last)
                .map(move |i| {
                    let start = i as f64 * block;
                    let end = ((i + 1) as f64 * block).min(samples as f64);
                    let cell = (start - 0.5, end - 0.5);
                    (i, (hi.min(cell.1) - lo.max(cell.0)).max(0.0))
                })
                .filter(|(_, w)| *w > 0.0)
        };
        let area = across.max(1.0) * down.max(1.0);
        let mut sum = 0.0;
        for (row, wr) in weights(r, down, rows, self.rows) {
            for (column, wc) in weights(c, across, columns, self.columns) {
                sum += wr * wc * f64::from(values[row as usize * columns + column as usize]);
            }
        }
        sum / area
    }

    /// Where a point falls among the samples, in fractional columns and rows.
    fn position(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        (
            (lon_deg - self.west) / self.step_lon,
            (self.north - lat_deg) / self.step_lat,
        )
    }
}

impl Heights for Grid {
    /// Bilinear between the four samples around the point; zero outside
    /// the footprint.
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        let (c, r) = self.position(lon_deg, lat_deg);
        let last_column = (self.columns - 1) as f64;
        let last_row = (self.rows - 1) as f64;
        if !(0.0..=last_column).contains(&c) || !(0.0..=last_row).contains(&r) {
            return 0.0;
        }
        // The cell's corner, kept inside the grid so the last sample is
        // reached with a weight of one rather than read past.
        let c0 = c.floor().min(last_column - 1.0);
        let r0 = r.floor().min(last_row - 1.0);
        let (fc, fr) = (c - c0, r - r0);
        let (c0, r0) = (c0 as i64, r0 as i64);
        let top = self.at(c0, r0) * (1.0 - fc) + self.at(c0 + 1, r0) * fc;
        let bottom = self.at(c0, r0 + 1) * (1.0 - fc) + self.at(c0 + 1, r0 + 1) * fc;
        top * (1.0 - fr) + bottom * fr
    }

    fn footprint(&self) -> GeoRect {
        self.footprint
    }

    /// Bilinear where the box is no wider than a sample spacing; otherwise
    /// the mean over the box, each sample standing for the cell around it
    /// and weighted by how much of that cell the box covers — those off the
    /// grid counting as zero — so a coarse vertex carries its ground's mean
    /// height, not whichever sample it happens to land on.
    ///
    /// Weighted by area rather than by counting the samples inside: a count
    /// jumps by a whole row as the box slides, which moves the mean by half a
    /// sample from one vertex to the next and stripes a slope with false
    /// normals. The weights slide with the box, and at one sample wide they
    /// are exactly the bilinear weights.
    ///
    /// A box at least `2 · MIN_BLOCKS_ACROSS` samples wide each way reads
    /// the grid's halvings instead of its samples, the same area weights
    /// over blocks of samples: a few hundred reads, whatever its span, within
    /// the bound `MIN_BLOCKS_ACROSS` states of the sample-by-sample mean.
    /// A narrower box reads the samples, and its mean is exactly theirs.
    fn mean_height(&self, lon_deg: f64, lat_deg: f64, span_lon_deg: f64, span_lat_deg: f64) -> f64 {
        let across = span_lon_deg / self.step_lon;
        let down = span_lat_deg / self.step_lat;
        if across <= 1.0 && down <= 1.0 {
            return self.height(lon_deg, lat_deg);
        }
        let (c, r) = self.position(lon_deg, lat_deg);
        self.box_mean(self.level_for(across, down), c, r, across, down)
    }
}

/// Every halving of a `columns × rows` grid, down to a single value.
fn halvings(columns: usize, rows: usize, heights: &[f32]) -> Vec<Halving> {
    let mut out: Vec<Halving> = Vec::new();
    let mut k = 0u32;
    loop {
        let (c, r, values) = match out.last() {
            Some(h) => (h.columns, h.rows, h.means.as_slice()),
            None => (columns, rows, heights),
        };
        if c == 1 && r == 1 {
            return out;
        }
        let next = halve(c, r, values, k, (columns, rows));
        out.push(next);
        k += 1;
    }
}

/// Samples of an axis of `samples` in block `i` of halving `k`.
fn block_size(i: usize, k: u32, samples: usize) -> usize {
    ((i + 1) << k).min(samples) - (i << k)
}

/// Halving `k + 1` from halving `k` (`c × r` values): each value the mean of
/// up to four, weighted by the samples each stands for — a block along the
/// grid's last column or row may hold fewer, and its mean counts for those.
fn halve(c: usize, r: usize, values: &[f32], k: u32, samples: (usize, usize)) -> Halving {
    let (columns, rows) = (c.div_ceil(2), r.div_ceil(2));
    let mut means = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        for column in 0..columns {
            let (mut sum, mut count) = (0.0f64, 0.0f64);
            for j in (2 * row)..(2 * row + 2).min(r) {
                for i in (2 * column)..(2 * column + 2).min(c) {
                    let weight = (block_size(i, k, samples.0) * block_size(j, k, samples.1)) as f64;
                    sum += weight * f64::from(values[j * c + i]);
                    count += weight;
                }
            }
            means.push((sum / count) as f32);
        }
    }
    Halving {
        columns,
        rows,
        means,
    }
}

/// What a [`HeightfieldSource`] answers for a tile outside its footprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Outside {
    /// The ellipsoid at 0 m, down to [`ELLIPSOID_LEVELS`], and no tile
    /// below: ground everywhere around the relief. Made as the relief's own
    /// tiles are — the same vertices, and normals — not as [`Ellipsoid`]'s:
    /// a tile without the normals the `layer.json` promises is lit
    /// otherwise than its neighbour, and every edge between them shows.
    #[default]
    Ellipsoid,
    /// No tile at all.
    NoSuchTile,
}

/// Vertices along a tile's side unless told otherwise: 76 spacings
/// ([`DEFAULT_TILE_STEPS`]), about 8 m apart in a level-15 tile.
pub const DEFAULT_VERTICES_PER_SIDE: usize = DEFAULT_TILE_STEPS as usize + 1;

/// A relief served as quantized-mesh terrain.
///
/// Every tile covering any part of the footprint down to `max_level` is a
/// regular grid of vertices sampled from the relief, as many a side as
/// [`Self::tile_steps`] says for its level; below `max_level` there is no
/// tile, and a client refines by cutting the deepest one. Outside the
/// footprint, what [`Outside`] says.
pub struct HeightfieldSource<H> {
    pub heights: H,
    /// The deepest level of the relief's tiles.
    pub max_level: u32,
    /// The steps along a tile's side, by level: the source's declaration,
    /// [`DEFAULT_TILE_STEPS`] where it says nothing. One count a level, so
    /// that two neighbours share their edge's vertices.
    pub tile_steps: TileSteps,
    pub outside: Outside,
    /// The ground distance a vertex's slope is taken over, metres, at every
    /// level whose vertices are closer than that; `0` takes it over the
    /// level's own spacing.
    ///
    /// A level's own spacing halves with the level, and on rough ground the
    /// slope changes with the distance it is taken over: the same rock is
    /// then lit otherwise at each level, and flickers as the camera flies
    /// from one to the next. Over one distance the levels agree, down to
    /// the one whose spacing is that distance.
    pub normal_reach_m: f64,
    /// How far a tile's mesh may depart from the grid it is sampled from.
    ///
    /// On by default and at the tile's own geometric error: the mesh then
    /// says exactly what the selection assumed when it chose the tile, and
    /// costs the triangles that takes and no more. A grid of 152 steps —
    /// what a relevé lays — is 46 208 triangles whether the ground bends or
    /// not, where the world's own relief carries about 290 over the same
    /// ground.
    ///
    /// When this cuts, the relief is sampled on the nearest grid the
    /// halving closes ([`tuile_simplify::grid_side_for`]): finer than the
    /// level is priced at, which costs a service nothing and states the
    /// ground better. [`Tolerance::Off`] samples and lays the declared grid
    /// itself, vertex for vertex.
    pub simplify: Simplification,
}

/// The samples along a side of a tile at `level` that a source declaring
/// `tile_steps` reads the relief at: the grid it declares, or — for a
/// source that declares how finely its data is sampled, and when `simplify`
/// cuts — the nearest grid the halving closes, which is never narrower than
/// the declared one until [`tuile_simplify::WIDEST_GRID`] and never finer
/// than the declared spacing allows.
///
/// **Reading a source denser than it declares needs its permission.** A
/// relevé that declares 152 steps and 0.5 m samples is telling us its
/// service holds thousands of samples across a tile it describes with 152:
/// reading 257 costs that service nothing and states the ground better. A
/// source that declares no spacing is telling us the declaration *is* the
/// data, and reading it denser buys nothing for 2.8 times the bytes — which
/// is not free at all. Asked for 129 samples where it declares 77, the
/// world's own relief made a 320x200 view churn for two minutes without
/// ever settling, where it settles in under two seconds.
///
/// A grid that does not close under halving is therefore left alone and
/// never cut: [`tuile_simplify::Grid`] is a 2^k + 1 grid, so a declaration
/// of 77 is laid as the 77 it is.
///
/// One function, so that a reader asking a remote service for a box
/// (a survey's sampler, in `tuile-relief` of tuile-sources) and the mesh built from the answer agree on the
/// samples to the pixel.
pub fn sampled_vertices_per_side(
    tile_steps: &TileSteps,
    level: u32,
    simplify: &Simplification,
) -> usize {
    let declared = tile_steps.vertices_per_side(level).max(2);
    if !simplify.cuts() {
        return declared;
    }
    let Some(held) = tile_steps.samples_held(level) else {
        return declared;
    };
    let closes = tuile_simplify::grid_side_for(tile_steps.at(level));
    // Only a whole closing grid the data actually holds: a declaration of
    // 76 steps over 50 m samples has 97 across a tile at level 12, which is
    // not the 129 the halving closes at, so that tile is read at the 77 it
    // declares and laid whole. Half-way is no grid at all.
    if closes as u64 <= u64::from(held) {
        return closes.max(declared);
    }
    declared
}

/// A tile made from a relief ([`HeightfieldSource::relief`]).
pub struct ReliefTile {
    /// The quantized mesh.
    pub bytes: Vec<u8>,
    /// The heights its header spans, metres: every vertex's, and those of
    /// the ground beneath it.
    pub range: (f32, f32),
    coord: TileCoord,
    samples: Samples,
}

impl ReliefTile {
    /// The sample at `(i, j)` of the grid the tile was cut from, counted
    /// from its south-west corner: `(lon°, lat°, height m)`.
    ///
    /// This is the ground the mesh inside states, and what the mesh is held
    /// to: no sample of it stands above the surface the cut laid over it
    /// (`tests/cut_on_the_globe.rs`). A baker checks that on the CPU, with
    /// no camera in it.
    ///
    /// # Panics
    ///
    /// If `(i, j)` is past the grid's side
    /// ([`HeightfieldSource::sampled_per_side`]).
    #[must_use]
    pub fn sample(&self, i: usize, j: usize) -> (f64, f64, f64) {
        assert!(
            i < self.samples.n && j < self.samples.n,
            "({i}, {j}) is not a sample of a grid {} a side",
            self.samples.n
        );
        self.samples.get(i as i64, j as i64)
    }
}

impl<H: Heights> HeightfieldSource<H> {
    /// `heights` down to `max_level`, [`DEFAULT_VERTICES_PER_SIDE`] a side,
    /// the ellipsoid around it.
    pub fn new(heights: H, max_level: u32) -> Self {
        Self {
            heights,
            max_level,
            tile_steps: TileSteps::default(),
            outside: Outside::default(),
            normal_reach_m: 0.0,
            simplify: Simplification::default(),
        }
    }

    /// The samples a side this source reads tile `coord` at:
    /// [`sampled_vertices_per_side`] of its declaration.
    pub fn sampled_per_side(&self, level: u32) -> usize {
        sampled_vertices_per_side(&self.tile_steps, level, &self.simplify)
    }

    /// The vertices along a side of tile `coord`'s mesh, when this source
    /// makes that tile: [`Self::sampled_per_side`] at its level. `None` for
    /// a tile it does not serve.
    ///
    /// **The grid the tile is sampled at, not the one its steps declare.**
    /// What this answers is what the budget prices a tile at before it
    /// lands, and a price has to be an upper bound: a cut tile's border is
    /// kept whole ([`tuile_simplify`]), so a side really does carry this
    /// many vertices, and the mesh as a whole never carries more than the
    /// square of it. Answering the declared grid under-counted a tile
    /// sampled finer than it is priced at — the budget then admitted more
    /// than it could hold, and a view that should settle in two seconds
    /// churned for two minutes without ever resting.
    pub fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        let made = coord.level <= self.max_level
            && (self.covers(coord)
                || (self.outside == Outside::Ellipsoid && coord.level <= ELLIPSOID_LEVELS));
        made.then(|| self.sampled_per_side(coord.level))
    }

    /// Whether tile `coord` is one of the relief's own: no deeper than
    /// `max_level`, and covering part of the footprint.
    pub fn covers(&self, coord: TileCoord) -> bool {
        coord.level <= self.max_level
            && AvailabilityRange::covering(self.heights.footprint(), coord.level)
                .is_some_and(|r| r.contains(coord.x, coord.y))
    }

    /// Tile `coord`'s quantized mesh — the relief's, the ellipsoid's, or
    /// [`TerrainSourceError::no_such_tile`].
    pub fn tile(&self, coord: TileCoord) -> Result<Vec<u8>, TerrainSourceError> {
        let scheme = GeographicTilingScheme::default();
        let absent = || {
            TerrainSourceError::no_such_tile(format!(
                "{}/{}/{} is not served",
                coord.level, coord.x, coord.y
            ))
        };
        if coord.level > self.max_level
            || coord.x >= scheme.tiles_x(coord.level)
            || coord.y >= scheme.tiles_y(coord.level)
        {
            return Err(absent());
        }
        if self.covers(coord) {
            return Ok(self.relief_tile(coord));
        }
        match self.outside {
            // Every height outside the footprint is zero (`Heights`): the
            // relief's own tile there is the ellipsoid, normals included.
            Outside::Ellipsoid if coord.level <= ELLIPSOID_LEVELS => Ok(self.relief_tile(coord)),
            _ => Err(absent()),
        }
    }

    /// The `layer.json` the tiles are served under: the footprint's tiles to
    /// `max_level`, with oct-encoded normals, and every tile down to the
    /// ellipsoid's levels when the ellipsoid surrounds it.
    pub fn layer(&self) -> LayerJson {
        let mut layer = LayerJson::for_footprint(
            self.heights.footprint(),
            self.max_level,
            &["octvertexnormals"],
        );
        if self.outside == Outside::Ellipsoid {
            let everywhere = Ellipsoid::layer();
            for (level, ranges) in layer.available.iter_mut().enumerate() {
                if let Some(all) = everywhere.available.get(level) {
                    ranges.clone_from(all);
                }
            }
        }
        layer
    }

    /// Every tile of the relief, from the root down to `max_level`: what a
    /// server bakes. The ellipsoid's tiles around it are not listed — there
    /// are hundreds of millions of them, each made in microseconds by
    /// [`Self::tile`] when asked for.
    pub fn tiles(&self) -> impl Iterator<Item = TileCoord> + '_ {
        let footprint = self.heights.footprint();
        (0..=self.max_level).flat_map(move |level| {
            AvailabilityRange::covering(footprint, level)
                .into_iter()
                .flat_map(move |r| {
                    (r.start_y..=r.end_y)
                        .flat_map(move |y| (r.start_x..=r.end_x).map(move |x| (x, y)))
                })
                .map(move |(x, y)| TileCoord::new(level, x, y))
        })
    }

    /// Tile `coord` of the relief, with its header spanning `beneath` as
    /// well: the heights of the finer tiles under it, a summit its own
    /// vertices are too far apart to reach included. A client bounds a tile
    /// not loaded yet by its parent's header, so a parent that says less
    /// than its children hold has them culled while they are on screen.
    ///
    /// `None` where the relief has a hole (NaN) at a vertex, or where a
    /// vertex's slope is taken: a height is never guessed.
    pub fn relief(&self, coord: TileCoord, beneath: Option<(f32, f32)>) -> Option<ReliefTile> {
        let samples = self.samples(coord);
        let normals = self.normals(&samples);
        let whole = samples.whole() && normals.iter().flatten().all(|c| c.is_finite());
        if !whole {
            return None;
        }
        // The same mesh a session lays ([`Self::relief_tile`]): what a bake
        // writes and what a viewer draws are one tile, not two.
        let cut = self.cut(&samples, coord.level);
        let own = raised(samples.range(), cut.as_ref());
        let range = beneath.map_or(own, |(lo, hi)| (own.0.min(lo), own.1.max(hi)));
        let bytes = match &cut {
            Some(cut) => samples.encoded_tin(cut, range, &normals),
            None => samples.encoded(range, &normals),
        };
        Some(ReliefTile {
            bytes,
            range,
            coord,
            samples,
        })
    }

    /// How far `tile`'s surface lies from the relief's deepest level, metres,
    /// at `per_side²` places spread over it: what going down to the deepest
    /// level would move there. Places where the relief has a hole are left
    /// out.
    pub fn departures(&self, tile: &ReliefTile, per_side: usize) -> Vec<f64> {
        let rect = GeographicTilingScheme::default().tile_rect(tile.coord);
        let (west, south) = (rect.west.to_degrees(), rect.south.to_degrees());
        let (width, height) = (rect.width().to_degrees(), rect.height().to_degrees());
        // The deepest level's own vertex spacing: its steps may not be this
        // level's.
        let scheme = GeographicTilingScheme::default();
        let deepest = self.max_level.max(tile.coord.level);
        let steps = f64::from(self.tile_steps.at(deepest));
        let span = (
            360.0 / (scheme.tiles_x(deepest) as f64 * steps),
            180.0 / (scheme.tiles_y(deepest) as f64 * steps),
        );
        let place = |k: usize| (k as f64 + 0.5) / per_side as f64;
        (0..per_side)
            .flat_map(|j| (0..per_side).map(move |i| (place(i), place(j))))
            .map(|(u, v)| {
                let (lon, lat) = (west + u * width, south + v * height);
                let ground = self.heights.mean_height(lon, lat, span.0, span.1);
                (tile.samples.surface(u, v) - ground).abs()
            })
            .filter(|d| d.is_finite())
            .collect()
    }

    /// The unit normal at each vertex, row-major, over
    /// [`Self::normal_reach_m`] or the level's own spacing.
    fn normals(&self, samples: &Samples) -> Vec<[f32; 3]> {
        let n = samples.n as i64;
        (0..n)
            .flat_map(|j| (0..n).map(move |i| (i, j)))
            .map(|(i, j)| self.normal_at(samples, i, j))
            .collect()
    }

    /// A function of the vertex's place and its level's spacing only: two
    /// neighbours agree along their shared edge.
    fn normal_at(&self, samples: &Samples, i: i64, j: i64) -> [f32; 3] {
        let reach_lat = self.normal_reach_m / (WGS84_A * 1f64.to_radians());
        if reach_lat <= samples.span_lat {
            return samples.normal(i, j);
        }
        let (lon, lat, _) = samples.get(i, j);
        let shrink = libm::cos(lat.to_radians()).max(1e-6);
        let reach_lon = (reach_lat / shrink).max(samples.span_lon);
        let at = |dx: f64, dy: f64| {
            self.heights
                .mean_height(lon + dx, lat + dy, reach_lon, reach_lat)
        };
        let metres = 2.0 * WGS84_A * 1f64.to_radians();
        let east = (at(reach_lon, 0.0) - at(-reach_lon, 0.0)) / (metres * reach_lon * shrink);
        let north = (at(0.0, reach_lat) - at(0.0, -reach_lat)) / (metres * reach_lat);
        unit_normal(lon, lat, east, north)
    }

    /// The heights of tile `coord`'s vertices and of a ring of one more
    /// vertex around them, the neighbours its edge normals are taken from.
    pub(crate) fn samples(&self, coord: TileCoord) -> Samples {
        let n = self.sampled_per_side(coord.level);
        let steps = (n - 1) as u64;
        let scheme = GeographicTilingScheme::default();
        // The level's global vertex grid: a vertex's place is its index in
        // it, whichever tile asks.
        let across = scheme.tiles_x(coord.level) * steps;
        let down = scheme.tiles_y(coord.level) * steps;
        let span_lon = 360.0 / across as f64;
        let span_lat = 180.0 / down as f64;
        let lon = |g: i64| (g as f64 * span_lon - 180.0).clamp(-180.0, 180.0);
        let lat = |g: i64| (g as f64 * span_lat - 90.0).clamp(-90.0, 90.0);
        let (x0, y0) = ((coord.x * steps) as i64, (coord.y * steps) as i64);
        let side = n + 2;
        let mut points = Vec::with_capacity(side * side);
        for j in -1..=n as i64 {
            for i in -1..=n as i64 {
                let (lo, la) = (lon(x0 + i), lat(y0 + j));
                let h = self.heights.mean_height(lo, la, span_lon, span_lat);
                points.push((lo, la, h));
            }
        }
        Samples {
            n,
            points,
            span_lon,
            span_lat,
        }
    }

    /// A tile of the relief: its vertices, header, edges, normals — the
    /// sampled grid cut to the tile's own error ([`Self::simplify`]), or the
    /// grid itself where nothing is to be cut or the samples have a hole.
    fn relief_tile(&self, coord: TileCoord) -> Vec<u8> {
        let samples = self.samples(coord);
        let normals = self.normals(&samples);
        let cut = self.cut(&samples, coord.level);
        let range = raised(samples.range(), cut.as_ref());
        match &cut {
            Some(cut) => samples.encoded_tin(cut, range, &normals),
            None => samples.encoded(range, &normals),
        }
    }

    /// `samples` as a mesh stating the ground to the error a tile at
    /// `level` is priced at, with the lift each of its vertices takes to
    /// keep the mesh on the globe ([`tuile_simplify::Grid::support`]) — or
    /// `None` when [`Self::simplify`] cuts nothing, the samples are no grid
    /// the halving closes, or any of them is a hole — in which cases the
    /// grid itself is laid, which is never less ground than was asked for.
    fn cut(&self, samples: &Samples, level: u32) -> Option<Cut> {
        self.simplify
            .metres(self.tile_steps.geometric_error(level))?;
        let heights = samples.heights();
        let grid = tuile_simplify::Grid::new(samples.n, &heights)
            .ok()?
            .laid_on(samples);
        let tin = self
            .simplify
            .mesh(&grid, self.tile_steps.geometric_error(level))
            .filter(|tin| tin.triangle_count() < 2 * (samples.n - 1) * (samples.n - 1))?;
        let mut lift = grid.support(&tin);
        samples.level_the_poles(&tin.points, &mut lift);
        Some(Cut { tin, lift })
    }
}

/// A cut tile's mesh and, one a vertex of it, how far that vertex rises for
/// the mesh to stay on the globe rather than cut under it.
pub(crate) struct Cut {
    tin: Tin,
    lift: Vec<f32>,
}

impl Cut {
    /// The greatest lift any of its vertices takes: what the tile's header
    /// widens by, since a lift is never downwards.
    fn highest_lift(&self) -> f32 {
        self.lift.iter().copied().fold(0.0, f32::max)
    }
}

/// The samples' own height range widened to hold a cut's lifted vertices:
/// a lift only ever raises, so only the top of the range moves, and it is
/// rounded up so that the header really does hold every vertex.
fn raised((low, high): (f32, f32), cut: Option<&Cut>) -> (f32, f32) {
    let lift = cut.map_or(0.0, Cut::highest_lift);
    if lift <= 0.0 {
        return (low, high);
    }
    let exact = f64::from(high) + f64::from(lift);
    let mut top = exact as f32;
    if f64::from(top) < exact {
        top = top.next_up();
    }
    (low, top)
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl<H: Heights> TerrainSource for HeightfieldSource<H> {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        self.tile(coord).map(Fetched::undated)
    }

    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        HeightfieldSource::vertices_per_side(self, coord)
    }
}

/// A tile's sampled vertices and the ring around them: `(lon°, lat°, h)`,
/// row-major from the south-west, indices from −1 to `n`.
pub(crate) struct Samples {
    n: usize,
    points: Vec<(f64, f64, f64)>,
    span_lon: f64,
    span_lat: f64,
}

/// The samples stand on the ellipsoid: a facet between three of them is a
/// chord of it, under the ground it states — so its corners rise for it to
/// clear the ellipsoid instead.
///
/// **Where the body stands highest over the facet.** Not the middle of the
/// hypotenuse, which is what a right-angled isoceles triangle of the grid
/// would suggest: a grid of degrees is squeezed along the parallels by the
/// cosine of the latitude and not at all along the meridians, so the facet
/// is neither right-angled nor isoceles once it is on the body, and at the
/// root of the globe the difference is nine kilometres.
///
/// It is found in the frame where the ellipsoid is the **unit sphere** —
/// each axis divided by its own radius, which carries the ellipsoid's
/// surface onto that sphere exactly. On a sphere the departure along a
/// radius falls off with nothing but the angle from the point of the plane
/// nearest the centre, so that point, clamped to the facet, is where the
/// body stands highest. The scaling is what makes it a sphere question: the
/// ellipsoid's own radius runs 21 km from equator to pole, which tilts a
/// facet's plane against `|x|` far more than the facet's own sag, and the
/// nearest point of the plane then slides tens of kilometres off the facet
/// — at the tenth level it leaves it altogether and the lift comes out
/// nought.
///
/// **How far the corners rise for it.** Exactly and in closed form, back in
/// metres, because a geodetic height is measured along the ellipsoid's own
/// normal: a point `L` metres up from `p` is `ecef(p) + L · up(p)`, with no
/// approximation. Raise all three corners by `L` and the plane at a place
/// of barycentric weights `w` rises by `L · (Σ wₖ · up(cornerₖ)) ·
/// up(place)` — three verticals that lean apart, weighted as the plane
/// weights them and projected on the vertical the departure is measured
/// along. So the lift is that departure divided by that factor.
impl tuile_simplify::LaidOn for Samples {
    fn facet_support_m(&self, corners: [(u32, u32); 3]) -> f32 {
        let place = |p: (u32, u32)| {
            let (lon, lat, _) = self.get(i64::from(p.0), i64::from(p.1));
            Geodetic {
                lon: lon.to_radians(),
                lat: lat.to_radians(),
                height: 0.0,
            }
        };
        let places = corners.map(place);
        let on_body = places.map(geodetic_to_ecef);
        let (leg, other) = (on_body[1] - on_body[0], on_body[2] - on_body[0]);
        if leg.cross(other).length() <= 1e-9 * leg.length() * other.length() {
            // Two corners at one place of the body — the fan the tiling's
            // polar row makes — leave no plane to clear and no area to
            // cover.
            return 0.0;
        }
        let weights = crest_of(on_body);
        let over = ecef_to_geodetic((0..3).map(|k| weights[k] * on_body[k]).sum());
        let crest = Geodetic {
            lon: over.lon,
            lat: over.lat,
            height: 0.0,
        };
        // The facet's plane, as `x · normal = from_centre`, facing outwards
        // whichever way the facet was wound: the cut hands over triangles
        // of both windings.
        let normal = leg.cross(other);
        let normal = normal.normalize() * on_body[0].dot(normal).signum();
        let from_centre = on_body[0].dot(normal);
        let up = enu_frame(crest).z_axis;
        let leaning = up.dot(normal);
        if leaning <= 0.0 {
            // The facet stands on edge to the vertical where the body is
            // highest over it: nothing lifts it clear there.
            return f32::INFINITY;
        }
        // How far the body stands over that plane, along the vertical where
        // it stands highest over it.
        let departure = (geodetic_to_ecef(crest).dot(normal) - from_centre) / leaning;
        if departure <= 0.0 {
            return 0.0;
        }
        let rise: DVec3 = (0..3)
            .map(|k| weights[k] * enu_frame(places[k]).z_axis)
            .sum();
        let rise = rise.dot(up);
        if rise <= 0.0 {
            // The corners' verticals lean a right angle or more from the
            // one the departure is measured along: the inside of the facet
            // does not rise at all, whatever the corners do.
            return f32::INFINITY;
        }
        (departure / rise) as f32
    }
}

/// The barycentric weights of the place where the ellipsoid stands highest
/// over the facet whose corners are `on_body`, each on the ellipsoid.
///
/// Worked in the frame where the ellipsoid is the unit sphere, where that
/// place is the point of the facet's plane nearest the centre, clamped to
/// the facet. Weights carry between the two frames unchanged, a scaling of
/// the axes being linear.
fn crest_of(on_body: [DVec3; 3]) -> [f64; 3] {
    let radii = DVec3::new(WGS84_A, WGS84_A, WGS84_B);
    let round = on_body.map(|p| p / radii);
    let normal = (round[1] - round[0]).cross(round[2] - round[0]);
    let normal = normal.normalize() * round[0].dot(normal).signum();
    weights_in_triangle(round, normal * round[0].dot(normal))
}

/// The barycentric weights of the point of triangle `t` nearest `p`, with
/// `p` in the triangle's own plane: `p`'s own weights where they are all
/// positive, and otherwise those of the nearest point of the nearest edge or
/// corner.
///
/// Ericson's regions, written over the weights themselves so that a caller
/// can weigh what it likes by them — here the corners' places and their
/// verticals both.
fn weights_in_triangle(t: [DVec3; 3], p: DVec3) -> [f64; 3] {
    let (ab, ac, ap) = (t[1] - t[0], t[2] - t[0], p - t[0]);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return [1.0, 0.0, 0.0];
    }
    let bp = p - t[1];
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return [0.0, 1.0, 0.0];
    }
    let cp = p - t[2];
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return [0.0, 0.0, 1.0];
    }
    let along = |weight: f64, at: usize| {
        let mut w = [0.0; 3];
        w[0] = 1.0 - weight;
        w[at] = weight;
        w
    };
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return along(d1 / (d1 - d3), 1);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return along(d2 / (d2 - d6), 2);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return [0.0, 1.0 - w, w];
    }
    let total = va + vb + vc;
    [va / total, vb / total, vc / total]
}

impl std::fmt::Debug for Samples {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Samples")
            .field("n", &self.n)
            .finish_non_exhaustive()
    }
}

impl Samples {
    pub(crate) fn get(&self, i: i64, j: i64) -> (f64, f64, f64) {
        let side = (self.n + 2) as i64;
        self.points[((j + 1) * side + i + 1) as usize]
    }

    /// The tile's own vertices' heights, the ring left out, row-major from
    /// the south-west: what a mesh is built to state.
    fn heights(&self) -> Vec<f32> {
        let n = self.n as i64;
        (0..n)
            .flat_map(|j| (0..n).map(move |i| (i, j)))
            .map(|(i, j)| self.get(i, j).2 as f32)
            .collect()
    }

    /// Raise every lift along a row of the poles to the greatest one there.
    ///
    /// A tile whose north or south side is a pole has a whole row of
    /// samples at one single place of the body — the tiling's own doing,
    /// whether a tile is cut or laid whole. Give two of them different
    /// heights and the fan of facets that covers the cap stands up into a
    /// spike, as tall as the lifts differ; and two lifts of that row do
    /// differ, because they come from facets on either side of the pole
    /// that were cut differently. One height for the row leaves the cap as
    /// flat as it was, and taking the greatest of them takes support from
    /// none of the facets that meet there.
    fn level_the_poles(&self, points: &[(u32, u32)], lift: &mut [f32]) {
        for row in [0, self.n as u32 - 1] {
            let polar = |k: &usize| {
                points[*k].1 == row
                    && self.get(i64::from(points[*k].0), i64::from(row)).1.abs() == 90.0
            };
            let along: Vec<usize> = (0..points.len()).filter(polar).collect();
            let highest = along.iter().fold(0.0f32, |most, &k| most.max(lift[k]));
            for k in along {
                lift[k] = highest;
            }
        }
    }

    /// Whether no vertex is a hole.
    fn whole(&self) -> bool {
        let n = self.n as i64;
        (0..n).all(|j| (0..n).all(|i| self.get(i, j).2.is_finite()))
    }

    /// The least and greatest heights of the tile's vertices, as the
    /// header's f32: rounded outwards, so that they hold every one.
    fn range(&self) -> (f32, f32) {
        let n = self.n as i64;
        let (mut lowest, mut highest) = (f64::INFINITY, f64::NEG_INFINITY);
        for j in 0..n {
            for i in 0..n {
                let h = self.get(i, j).2;
                lowest = lowest.min(h);
                highest = highest.max(h);
            }
        }
        let mut min_height = lowest as f32;
        if f64::from(min_height) > lowest {
            min_height = min_height.next_down();
        }
        let mut max_height = highest as f32;
        if f64::from(max_height) < highest {
            max_height = max_height.next_up();
        }
        (min_height, max_height)
    }

    /// The height of the mesh at `(u, v)` of the tile, from its south-west
    /// corner: on the triangles [`GridTopology`] cuts each cell into.
    fn surface(&self, u: f64, v: f64) -> f64 {
        let steps = (self.n - 1) as f64;
        let cell = |f: f64| (f * steps).floor().clamp(0.0, steps - 1.0);
        let (c, r) = (cell(u), cell(v));
        let (fu, fv) = (u * steps - c, v * steps - r);
        let at = |i: i64, j: i64| self.get(c as i64 + i, r as i64 + j).2;
        if fu + fv <= 1.0 {
            at(0, 0) + fu * (at(1, 0) - at(0, 0)) + fv * (at(0, 1) - at(0, 0))
        } else {
            at(1, 1) + (1.0 - fu) * (at(0, 1) - at(1, 1)) + (1.0 - fv) * (at(1, 0) - at(1, 1))
        }
    }

    /// The tile's quantized mesh, its header spanning `min_height..=max_height`
    /// (every vertex's height is within), `normals` a vertex, row-major.
    fn encoded(&self, range: (f32, f32), normals: &[[f32; 3]]) -> Vec<u8> {
        let n = self.n;
        let points: Vec<(u32, u32)> = (0..n as u32)
            .flat_map(|j| (0..n as u32).map(move |i| (i, j)))
            .collect();
        self.encode_points(&points, &GridTopology::new(n), range, normals, &[])
    }

    /// The tile's quantized mesh holding `cut` — the sampled grid cut to a
    /// tolerance — with each kept vertex's place and normal taken from the
    /// samples it is a point of, and its height that sample's height plus
    /// the lift that keeps the facets it carries on the globe. The normal
    /// stays the grid's: the ground is lit by the slope it really has, over
    /// triangles that say where it is to the tolerance asked.
    fn encoded_tin(&self, cut: &Cut, range: (f32, f32), normals: &[[f32; 3]]) -> Vec<u8> {
        let kept: Vec<[f32; 3]> = cut
            .tin
            .points
            .iter()
            .map(|&(i, j)| normals[j as usize * self.n + i as usize])
            .collect();
        let topology = GridTopology::of_tin(self.n, &cut.tin);
        self.encode_points(&cut.tin.points, &topology, range, &kept, &cut.lift)
    }

    /// `points` of the sampled grid, numbered and wound by `topology`, as a
    /// quantized mesh whose header spans `min_height..=max_height` (every
    /// vertex's height is within), `normals` one a point in the same order,
    /// and `lift` metres added to a point's own height — empty for a mesh
    /// that is laid as the grid states it.
    fn encode_points(
        &self,
        points: &[(u32, u32)],
        topology: &GridTopology,
        (min_height, max_height): (f32, f32),
        normals: &[[f32; 3]],
        lift: &[f32],
    ) -> Vec<u8> {
        let steps = (self.n - 1) as f64;
        let count = points.len();
        let range = f64::from(max_height) - f64::from(min_height);

        let mut u = Vec::with_capacity(count);
        let mut v = Vec::with_capacity(count);
        let mut height = Vec::with_capacity(count);
        let mut ecef = Vec::with_capacity(count);
        for (k, &(i, j)) in points.iter().enumerate() {
            let (lon, lat, h) = self.get(i64::from(i), i64::from(j));
            let raise = f64::from(lift.get(k).copied().unwrap_or(0.0));
            let h = h + raise;
            u.push(f64::from(i) / steps);
            v.push(f64::from(j) / steps);
            let mut fraction = if range > 0.0 {
                ((h - f64::from(min_height)) / range).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if raise > 0.0 {
                // A lift is a promise, and a height is kept in fifteen bits
                // of the tile's range: round a lifted vertex **up** to the
                // step it will be stored at, so that quantization can only
                // ever add to the bulge and never take the support back.
                fraction = (fraction * 32767.0).ceil() / 32767.0;
            }
            height.push(fraction);
            ecef.push(geodetic_to_ecef(Geodetic {
                lon: lon.to_radians(),
                lat: lat.to_radians(),
                height: h,
            }));
        }
        let header = Header::for_vertices(&ecef, min_height, max_height);
        encode(
            &header,
            &topology.reorder(&u),
            &topology.reorder(&v),
            &topology.reorder(&height),
            &topology.indices,
            Some(&topology.reorder(normals)),
            &topology.edges,
        )
    }

    /// The unit normal (ECEF) at vertex `(i, j)`: the slope of the heights
    /// either side of it, east and north, in its local frame.
    fn normal(&self, i: i64, j: i64) -> [f32; 3] {
        let (lon, lat, _) = self.get(i, j);
        let east_metres = 2.0 * self.span_lon.to_radians() * WGS84_A * libm::cos(lat.to_radians());
        let north_metres = 2.0 * self.span_lat.to_radians() * WGS84_A;
        let rise_east = self.get(i + 1, j).2 - self.get(i - 1, j).2;
        let rise_north = self.get(i, j + 1).2 - self.get(i, j - 1).2;
        // At a pole the east step is no distance: no slope that way.
        let slope_east = if east_metres > 1e-9 {
            rise_east / east_metres
        } else {
            0.0
        };
        let slope_north = rise_north / north_metres;
        unit_normal(lon, lat, slope_east, slope_north)
    }
}

/// The unit normal (ECEF) of ground at a place (degrees) rising `east` and
/// `north` metres a metre.
fn unit_normal(lon: f64, lat: f64, east: f64, north: f64) -> [f32; 3] {
    let frame = enu_frame(Geodetic {
        lon: lon.to_radians(),
        lat: lat.to_radians(),
        height: 0.0,
    });
    let world = frame * DVec3::new(-east, -north, 1.0).normalize();
    world.as_vec3().to_array()
}

/// The triangles and edges of an `n × n` grid of vertices, numbered in the
/// order its triangles first name them — the high-water-mark coding of
/// quantized-mesh indices requires it.
pub(crate) struct GridTopology {
    pub indices: Vec<u32>,
    pub edges: [Vec<u32>; 4],
    /// `order[row-major index] = vertex number`.
    order: Vec<u32>,
}

impl GridTopology {
    /// Vertices row-major from the south-west; two triangles a cell.
    pub fn new(n: usize) -> Self {
        let steps = n - 1;
        let mut indices = Vec::with_capacity(steps * steps * 6);
        for j in 0..steps {
            for i in 0..steps {
                let a = (j * n + i) as u32;
                let (b, c, d) = (a + 1, a + n as u32, a + n as u32 + 1);
                indices.extend_from_slice(&[a, b, c, c, b, d]);
            }
        }
        let line = |f: &dyn Fn(usize) -> usize| (0..n).map(|k| f(k) as u32).collect::<Vec<u32>>();
        let edges = [
            line(&|k| k * n),
            line(&|k| k),
            line(&|k| k * n + steps),
            line(&|k| (n - 1) * n + k),
        ];
        Self::numbered(indices, edges, n * n)
    }

    /// The triangles and edges of `tin` over an `n × n` grid of samples:
    /// its own triangles, and along each side the points it kept there, in
    /// order along that side.
    ///
    /// Two neighbours keep what each one's own ground asks for, so their
    /// shared side is two different chains of points. That is what
    /// `tuile_core::stitch` is for: it reads each drawn tile's real edge
    /// chain off its vertices and gives a side a vertex wherever its
    /// neighbour has one, whatever either side's count. A mesh here
    /// therefore owes only that every vertex be a point of the grid, which
    /// `tuile_simplify` guarantees.
    pub fn of_tin(n: usize, tin: &Tin) -> Self {
        let indices: Vec<u32> = tin.triangles.iter().flatten().copied().collect();
        let last = (n - 1) as u32;
        // West and east run south to north, south and north west to east —
        // the order `GridTopology::new` lays them in.
        let side = |on: &dyn Fn((u32, u32)) -> bool, along: &dyn Fn((u32, u32)) -> u32| {
            let mut kept: Vec<u32> = tin
                .points
                .iter()
                .enumerate()
                .filter(|(_, &p)| on(p))
                .map(|(k, _)| k as u32)
                .collect();
            kept.sort_by_key(|&k| along(tin.points[k as usize]));
            kept
        };
        let edges = [
            side(&|(i, _)| i == 0, &|(_, j)| j),
            side(&|(_, j)| j == 0, &|(i, _)| i),
            side(&|(i, _)| i == last, &|(_, j)| j),
            side(&|(_, j)| j == last, &|(i, _)| i),
        ];
        Self::numbered(indices, edges, tin.points.len())
    }

    /// `indices` and `edges` over `vertices` vertices, renumbered in the
    /// order the triangles first name them — the high-water-mark coding of
    /// quantized-mesh indices requires it.
    fn numbered(mut indices: Vec<u32>, edges: [Vec<u32>; 4], vertices: usize) -> Self {
        let mut order = vec![u32::MAX; vertices];
        let mut next = 0u32;
        for i in &mut indices {
            let slot = &mut order[*i as usize];
            if *slot == u32::MAX {
                *slot = next;
                next += 1;
            }
            *i = *slot;
        }
        let edges = edges.map(|e| e.into_iter().map(|i| order[i as usize]).collect());
        Self {
            indices,
            edges,
            order,
        }
    }

    /// Per-vertex values, row-major, put in vertex-number order.
    pub fn reorder<T: Copy + Default>(&self, values: &[T]) -> Vec<T> {
        let mut out = vec![T::default(); values.len()];
        for (old, &new) in self.order.iter().enumerate() {
            out[new as usize] = values[old];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, QuantizedMesh};

    /// 16 km on the equator, east of the prime meridian.
    fn footprint() -> GeoRect {
        GeoRect::from_degrees(0.01, -0.072, 0.154, 0.072)
    }

    /// A deterministic relief over the footprint: ridges and a peak, from 0
    /// to about 1 800 m, 257 samples a side (about 62 m apart).
    fn relief() -> Grid {
        let side = 257;
        let mut heights = Vec::with_capacity(side * side);
        for row in 0..side {
            for column in 0..side {
                let (x, y) = (
                    column as f64 / (side - 1) as f64,
                    row as f64 / (side - 1) as f64,
                );
                let ridges = 400.0 * (x * 23.0).sin() * (y * 17.0).cos();
                let peak = 1200.0 * (-((x - 0.4).powi(2) + (y - 0.6).powi(2)) * 30.0).exp();
                heights.push((600.0 + ridges + peak) as f32);
            }
        }
        Grid::new(side, side, heights, footprint()).expect("grid")
    }

    fn source() -> HeightfieldSource<Grid> {
        HeightfieldSource::new(relief(), 15)
    }

    /// A tile of `level` inside the footprint, away from its edges.
    fn inside(level: u32) -> TileCoord {
        tile_at(level, 0.07, 0.01)
    }

    /// **A facet's lift really does carry it clear of the ellipsoid**, at
    /// every sample the facet covers — against a scan of the facet rather
    /// than the closed form that computed it
    /// ([`tuile_simplify::LaidOn::facet_support_m`]).
    ///
    /// The scan is the thing the closed form stands in for: for every
    /// sample under the facet, how far the ellipsoid stands over the
    /// facet's plane along the vertical there, divided by how far that
    /// place rises when the three corners rise by one metre. The greatest
    /// of those is the lift, and the closed form must be at least it.
    #[test]
    fn a_facets_lift_clears_the_ellipsoid_at_every_sample_it_covers() {
        use tuile_simplify::LaidOn;
        for level in [2u32, 5, 7, 10] {
            // A source that declares its sampling, so the grid is one the
            // halving closes (129 a side) and the facets below are facets
            // the cut really hands over.
            let declared = HeightfieldSource {
                tile_steps: TileSteps::new(76, Vec::new(), Some(0.5)).expect("a declaration"),
                ..HeightfieldSource::new(relief(), 15)
            };
            let samples = declared.samples(tile_at(level, 0.07, 40.0));
            let last = samples.n as u32 - 1;
            assert_eq!(last, 128, "a grid the halving closes");
            // A right facet of the cut's own hierarchy, and a lopsided one
            // whose worst place is on an edge and not inside.
            for corners in [
                [(64, 64), (64, 32), (96, 32)],
                [(0, 0), (last, last), (last, 0)],
                [(32, 32), (64, 32), (64, 64)],
                [(last, 0), (0, 0), (0, last)],
            ] {
                let stated = samples.facet_support_m(corners);
                let scanned = scan_for_the_lift(&samples, corners);
                // The closed form answers the continuous facet and the scan
                // only the samples under it, so the two agree to a
                // thousandth and not exactly.
                assert!(
                    f64::from(stated) >= scanned * 0.999 - 1e-6,
                    "level {level}, facet {corners:?}: states a lift of \
                     {stated} m where a scan of it asks {scanned} m"
                );
                assert!(
                    f64::from(stated) <= scanned * 1.001 + 1e-6,
                    "level {level}, facet {corners:?}: states a lift of \
                     {stated} m where a scan of it asks only {scanned} m"
                );
            }
        }
    }

    /// The greatest lift any sample under the facet asks of its corners,
    /// found by walking the samples: what the closed form answers in one
    /// step.
    fn scan_for_the_lift(samples: &Samples, corners: [(u32, u32); 3]) -> f64 {
        let place = |p: (u32, u32)| {
            let (lon, lat, _) = samples.get(i64::from(p.0), i64::from(p.1));
            Geodetic {
                lon: lon.to_radians(),
                lat: lat.to_radians(),
                height: 0.0,
            }
        };
        let on_body = corners.map(|p| geodetic_to_ecef(place(p)));
        let ups = corners.map(|p| enu_frame(place(p)).z_axis);
        let normal = (on_body[1] - on_body[0]).cross(on_body[2] - on_body[0]);
        let normal = normal.normalize() * on_body[0].dot(normal).signum();
        let from_centre = on_body[0].dot(normal);
        let area = twice_the_area(corners);
        let (lo_x, hi_x) = (
            corners.iter().map(|p| p.0).min().expect("a corner"),
            corners.iter().map(|p| p.0).max().expect("a corner"),
        );
        let (lo_y, hi_y) = (
            corners.iter().map(|p| p.1).min().expect("a corner"),
            corners.iter().map(|p| p.1).max().expect("a corner"),
        );
        let mut most = 0.0f64;
        for j in lo_y..=hi_y {
            for i in lo_x..=hi_x {
                let weights = [
                    twice_the_area([(i, j), corners[1], corners[2]]) as f64 / area as f64,
                    twice_the_area([corners[0], (i, j), corners[2]]) as f64 / area as f64,
                    twice_the_area([corners[0], corners[1], (i, j)]) as f64 / area as f64,
                ];
                if weights.iter().any(|w| *w < 0.0) {
                    continue;
                }
                let here = place((i, j));
                let up = enu_frame(here).z_axis;
                let leaning = up.dot(normal);
                if leaning <= 1e-9 {
                    continue;
                }
                let departure = (geodetic_to_ecef(here).dot(normal) - from_centre) / leaning;
                let rise: DVec3 = (0..3).map(|k| weights[k] * ups[k]).sum();
                let rise = rise.dot(up);
                if departure > 0.0 && rise > 0.0 {
                    most = most.max(departure / rise);
                }
            }
        }
        most
    }

    /// Twice the signed area of a triangle of grid points.
    fn twice_the_area(t: [(u32, u32); 3]) -> i64 {
        let p = t.map(|(x, y)| (i64::from(x), i64::from(y)));
        (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0)
    }

    /// The tile of `level` holding a point (degrees).
    fn tile_at(level: u32, lon_deg: f64, lat_deg: f64) -> TileCoord {
        let (lon, lat) = (lon_deg.to_radians(), lat_deg.to_radians());
        let s = GeographicTilingScheme::default();
        let x = ((lon + std::f64::consts::PI) / (2.0 * std::f64::consts::PI)
            * s.tiles_x(level) as f64) as u64;
        let y = ((lat + std::f64::consts::FRAC_PI_2) / std::f64::consts::PI
            * s.tiles_y(level) as f64) as u64;
        TileCoord::new(level, x, y)
    }

    /// The decoded vertices, back in ECEF.
    fn positions(mesh: &QuantizedMesh, coord: TileCoord) -> Vec<DVec3> {
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let (lo, hi) = (
            f64::from(mesh.header.min_height),
            f64::from(mesh.header.max_height),
        );
        (0..mesh.vertex_count())
            .map(|k| {
                geodetic_to_ecef(Geodetic {
                    lon: rect.west + mesh.u[k] * rect.width(),
                    lat: rect.south + mesh.v[k] * rect.height(),
                    height: lo + mesh.height[k] * (hi - lo),
                })
            })
            .collect()
    }

    /// Whether `q` is hidden from `eye` by the unit sphere (both in the
    /// ellipsoid-scaled frame): the segment between them passes through it.
    fn hidden(eye: DVec3, q: DVec3) -> bool {
        let d = q - eye;
        let (a, b, c) = (d.dot(d), 2.0 * eye.dot(d), eye.dot(eye) - 1.0);
        let disc = b * b - 4.0 * a * c;
        if disc <= 0.0 {
            return false;
        }
        let t = (-b - disc.sqrt()) / (2.0 * a);
        t > 1e-12 && t < 1.0 - 1e-9
    }

    /// The tile decodes to the grid it was made of: every vertex, its height
    /// within the quantization, the header bounding every height, the
    /// sphere every vertex, edges of a full side each, a normal a vertex.
    #[test]
    fn a_relief_tile_round_trips_with_a_header_that_holds_it() {
        let source = source();
        for level in [4u32, 9, 12, 15] {
            let coord = inside(level);
            let bytes = source.tile(coord).expect("covered");
            let mesh = decode(&bytes).expect("decodes");
            let n = source.sampled_per_side(level);
            // Cut to its own error, so not the grid it was sampled from —
            // but **its border is**: every edge is still the whole chain,
            // which is what lets a neighbour meet it without a crack
            // (`tuile_simplify::border_set_apart`).
            assert!(mesh.edges.iter().all(|e| e.len() == n), "{coord:?}");
            assert!(mesh.vertex_count() <= n * n, "{coord:?}");
            assert!(
                mesh.vertex_count() >= 4 * (n - 1),
                "{coord:?}: fewer vertices than its border has"
            );
            assert_eq!(mesh.indices.len() % 3, 0, "{coord:?}");
            assert!(mesh.indices.len() <= (n - 1) * (n - 1) * 6, "{coord:?}");
            assert_eq!(
                mesh.normals.as_ref().map(Vec::len),
                Some(mesh.vertex_count()),
                "{coord:?}"
            );

            let samples = source.samples(coord);
            let (lo, hi) = (mesh.header.min_height, mesh.header.max_height);
            assert!(hi > lo + 1.0, "{coord:?} has relief: {lo}..{hi}");
            let quantum = f64::from(hi - lo) / 32767.0;
            let mut exact = Vec::new();
            for j in 0..n {
                for i in 0..n {
                    let (lon, lat, h) = samples.get(i as i64, j as i64);
                    assert!(f64::from(lo) <= h && h <= f64::from(hi));
                    exact.push(geodetic_to_ecef(Geodetic {
                        lon: lon.to_radians(),
                        lat: lat.to_radians(),
                        height: h,
                    }));
                }
            }
            // The south-west corner is in the tile, and at its own height.
            // Found by where it is rather than by its number: a cut mesh is
            // numbered by its topology, and which vertex comes first is the
            // format's business, not a fact about the ground.
            let (_, _, h0) = samples.get(0, 0);
            let corner = (0..mesh.vertex_count())
                .find(|&at| mesh.u[at] == 0.0 && mesh.v[at] == 0.0)
                .expect("the south-west corner is kept");
            let decoded0 = f64::from(lo) + mesh.height[corner] * f64::from(hi - lo);
            assert!((decoded0 - h0).abs() <= quantum, "{decoded0} vs {h0}");

            let centre = DVec3::from_array(mesh.header.bounding_sphere_center);
            let radius = mesh.header.bounding_sphere_radius;
            for p in &exact {
                assert!(p.distance(centre) <= radius + 1e-6, "{coord:?}");
            }
            // Decoded positions move by a quantum of the tile at most.
            let rect = GeographicTilingScheme::default().tile_rect(coord);
            let slack = rect.width() * WGS84_A / 32767.0 + quantum;
            for p in positions(&mesh, coord) {
                assert!(p.distance(centre) <= radius + slack, "{coord:?}");
            }
            assert_eq!(mesh.header.center, mesh.header.bounding_sphere_center);
        }
    }

    /// The horizon occlusion point keeps its promise: from wherever it is
    /// below the horizon, so is every vertex of the tile. Brute force over
    /// eyes around the tile, near the ground and far out; and the promise
    /// is not empty — the point is hidden from some of them.
    #[test]
    fn whatever_hides_the_horizon_point_hides_the_tile() {
        let source = source();
        let radii = DVec3::new(WGS84_A, WGS84_A, WGS84_B);
        for level in [3u32, 8, 13] {
            let coord = inside(level);
            let mesh = decode(&source.tile(coord).expect("covered")).expect("decodes");
            let point = DVec3::from_array(mesh.header.horizon_occlusion);
            assert!(point.length() >= 1.0, "{coord:?}: {point}");
            let vertices: Vec<DVec3> = positions(&mesh, coord)
                .into_iter()
                .map(|p| p / radii)
                .collect();
            let mut hiding = 0;
            for lon_step in 0..36 {
                for lat_step in -8..=8 {
                    let (lon, lat) = (
                        f64::from(lon_step) * 10f64.to_radians(),
                        f64::from(lat_step) * 10f64.to_radians(),
                    );
                    let dir = DVec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin());
                    for altitude in [1.000_05, 1.001, 1.01, 1.1, 1.5, 3.0, 10.0] {
                        let eye = dir * altitude;
                        if !hidden(eye, point) {
                            continue;
                        }
                        hiding += 1;
                        for (k, q) in vertices.iter().enumerate() {
                            // A vertex sits a quantization step from where
                            // the header was computed: lifted a hair.
                            let q = *q * (1.0 + 1e-9);
                            assert!(
                                hidden(eye, q),
                                "{coord:?}: vertex {k} seen from {eye} though the point is hidden"
                            );
                        }
                    }
                }
            }
            assert!(
                hiding > 100,
                "{coord:?}: the point hid from only {hiding} eyes"
            );
        }
    }

    /// Two neighbouring tiles ask for the same points along the edge they
    /// share, and get the very same heights and normals — at coarse levels
    /// (box-filtered) and fine ones (bilinear) alike.
    #[test]
    fn neighbours_share_their_edge_bit_for_bit() {
        let source = source();
        for level in [2u32, 6, 9, 11, 13, 15] {
            // The grid the source samples at, which is not the grid it
            // declares: a tile meant to be cut is sampled at the next
            // 2^k + 1 ([`sampled_vertices_per_side`]).
            let n = source.sampled_per_side(level) as i64;
            // Just south of the equator: the edge it shares with its
            // northern neighbour crosses the footprint at every level.
            let a = tile_at(level, 0.07, -0.001);
            let east = TileCoord::new(level, a.x + 1, a.y);
            let north = TileCoord::new(level, a.x, a.y + 1);
            let (sa, se, sn) = (
                source.samples(a),
                source.samples(east),
                source.samples(north),
            );
            let mut varied = false;
            for k in 0..n {
                let (p, q) = (sa.get(n - 1, k), se.get(0, k));
                assert_eq!(p.0.to_bits(), q.0.to_bits(), "{level} east lon {k}");
                assert_eq!(p.1.to_bits(), q.1.to_bits(), "{level} east lat {k}");
                assert_eq!(p.2.to_bits(), q.2.to_bits(), "{level} east height {k}");
                assert_eq!(
                    sa.normal(n - 1, k),
                    se.normal(0, k),
                    "{level} east normal {k}"
                );
                let (p, q) = (sa.get(k, n - 1), sn.get(k, 0));
                assert_eq!(
                    (p.0.to_bits(), p.1.to_bits(), p.2.to_bits()),
                    (q.0.to_bits(), q.1.to_bits(), q.2.to_bits()),
                    "{level} north {k}"
                );
                assert_eq!(
                    sa.normal(k, n - 1),
                    sn.normal(k, 0),
                    "{level} north normal {k}"
                );
                varied |= p.2 != 0.0;
            }
            assert!(varied, "level {level}: the shared edge has relief to share");

            // And decoded, the edges meet within a quantum of each tile
            // (the northern neighbour: the relief's at every level, where
            // the eastern one may lie off the footprint, on the ellipsoid).
            let (ma, mn) = (
                decode(&source.tile(a).expect("a")).expect("a"),
                decode(&source.tile(north).expect("north")).expect("north"),
            );
            let (pa, pn) = (positions(&ma, a), positions(&mn, north));
            let slack =
                |m: &QuantizedMesh| f64::from(m.header.max_height - m.header.min_height) / 32767.0;
            // Heights a quantum of each range; positions a quantum of the
            // tile's width along the edge.
            let rect = GeographicTilingScheme::default().tile_rect(a);
            let tolerance = slack(&ma) + slack(&mn) + rect.width() * WGS84_A / 32767.0;
            let mut south_of_north: Vec<DVec3> =
                mn.edges[1].iter().map(|&i| pn[i as usize]).collect();
            for &i in &ma.edges[3] {
                let p = pa[i as usize];
                let (nearest, at) = south_of_north
                    .iter()
                    .enumerate()
                    .map(|(k, q)| (q.distance(p), k))
                    .fold((f64::MAX, 0), |m, d| if d.0 < m.0 { d } else { m });
                assert!(nearest <= tolerance, "{level}: {nearest} m apart");
                south_of_north.swap_remove(at);
            }
        }
    }
    /// A coarse vertex stands for the mean of its ground: a grid of
    /// alternating ±100 m reads as about zero, not as one of its samples.
    /// A fine one reads the samples themselves.
    #[test]
    fn coarse_vertices_are_box_filtered_and_fine_ones_bilinear() {
        let side = 129;
        let heights: Vec<f32> = (0..side * side)
            .map(|k| {
                if (k / side + k % side) % 2 == 0 {
                    100.0
                } else {
                    -100.0
                }
            })
            .collect();
        let grid = Grid::new(side, side, heights, footprint()).expect("grid");
        let source = HeightfieldSource::new(grid.clone(), 15);
        for level in [8u32, 10] {
            let s = source.samples(inside(level));
            for j in 1..DEFAULT_VERTICES_PER_SIDE as i64 - 1 {
                let h = s.get(5, j).2;
                assert!(h.abs() < 30.0, "level {level}: {h}");
            }
        }
        // On a sample, bilinear gives the sample.
        let (step_lon, step_lat) = (grid.step_lon, grid.step_lat);
        let lon = grid.west + 10.0 * step_lon;
        let lat = grid.north - 7.0 * step_lat;
        let sample = 100.0 * if (10 + 7) % 2 == 0 { 1.0 } else { -1.0 };
        assert!((grid.height(lon, lat) - sample).abs() < 1e-9);
        assert_eq!(
            grid.mean_height(lon, lat, step_lon / 2.0, step_lat / 2.0),
            grid.height(lon, lat)
        );
        // Halfway between two samples, their mean.
        assert!(grid.height(lon + step_lon / 2.0, lat).abs() < 1e-9);
        // Off the footprint, zero.
        assert_eq!(grid.height(grid.west - step_lon, lat), 0.0);
        assert_eq!(grid.mean_height(-10.0, 0.0, 1.0, 1.0), 0.0);
    }

    /// On a plane, the box mean follows the plane as the box slides: no
    /// jump of half a sample when a row of samples enters or leaves it,
    /// whatever its width — the stripes a count of the samples inside put
    /// on every slope.
    #[test]
    fn the_box_mean_slides_smoothly_over_a_slope() {
        let side = 129;
        // 10 m per sample eastward, 3 m per sample southward.
        let heights: Vec<f32> = (0..side * side)
            .map(|k| (10 * (k % side) + 3 * (k / side)) as f32)
            .collect();
        let grid = Grid::new(side, side, heights, footprint()).expect("grid");
        let plane = |c: f64, r: f64| 10.0 * c + 3.0 * r;
        for width in [1.3, 2.0, 2.5, 3.7, 6.0] {
            let (span_lon, span_lat) = (width * grid.step_lon, width * grid.step_lat);
            for k in 0..200 {
                let (c, r) = (40.0 + k as f64 * 0.137, 50.0 + k as f64 * 0.071);
                let lon = grid.west + c * grid.step_lon;
                let lat = grid.north - r * grid.step_lat;
                let mean = grid.mean_height(lon, lat, span_lon, span_lat);
                // A sample stands for its cell: at most an eighth of a
                // sample off the plane in each direction.
                let error = (mean - plane(c, r)).abs();
                assert!(
                    error <= 13.0 / 8.0 + 1e-6,
                    "width {width}, at ({c:.3}, {r:.3}): {mean} against {}",
                    plane(c, r)
                );
            }
        }
    }

    /// A `side × side` grid over the footprint, heights from `f(column, row)`.
    fn grid_of(side: usize, f: impl Fn(usize, usize) -> f64) -> Grid {
        let heights = (0..side * side)
            .map(|k| f(k % side, k / side) as f32)
            .collect();
        Grid::new(side, side, heights, footprint()).expect("grid")
    }

    /// Rough ground: a slope and hash noise of ±500 m, sample to sample.
    fn rough(side: usize) -> Grid {
        grid_of(side, |c, r| {
            let mut x = (c as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (r as u64);
            x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x ^= x >> 31;
            2.0 * c as f64 + (x % 1001) as f64 - 500.0
        })
    }

    /// The range of the samples a box touches: what the bound is stated in.
    fn range_under(grid: &Grid, c: f64, r: f64, across: f64, down: f64) -> f64 {
        let span = |centre: f64, width: f64, count: usize| {
            let lo = ((centre - width / 2.0).floor().max(0.0)) as usize;
            let hi = ((centre + width / 2.0).ceil() as usize).min(count - 1);
            lo..=hi
        };
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for row in span(r, down, grid.rows) {
            for column in span(c, across, grid.columns) {
                let h = grid.at(column as i64, row as i64);
                lo = lo.min(h);
                hi = hi.max(h);
            }
        }
        hi - lo
    }

    /// Points spread over the grid, the edges included, where a box is cut
    /// by the grid's border and by its partial last blocks.
    fn spread(side: usize, count: usize) -> impl Iterator<Item = (f64, f64)> {
        let last = (side - 1) as f64;
        (0..count).map(move |k| {
            let t = k as f64 / (count - 1) as f64;
            (t * last, (0.37 + 0.61 * t) % 1.0 * last)
        })
    }

    /// Each value of each halving is the mean of the samples of its block,
    /// the short blocks along the last column and row included: an 11 × 13
    /// grid, neither side a power of two, halved down to one value.
    #[test]
    fn every_halving_value_is_the_mean_of_its_block() {
        let (columns, rows) = (11, 13);
        let heights: Vec<f32> = (0..columns * rows)
            .map(|k| ((k * 37) % 101) as f32 - 50.0)
            .collect();
        let grid = Grid::new(columns, rows, heights.clone(), footprint()).expect("grid");
        assert_eq!(grid.halvings.len(), 4);
        for k in 1..=grid.halvings.len() {
            let (c, r, values) = grid.level(k);
            assert_eq!((c, r), (columns.div_ceil(1 << k), rows.div_ceil(1 << k)));
            for row in 0..r {
                for column in 0..c {
                    let rows_in = (row << k)..((row + 1) << k).min(rows);
                    let columns_in = (column << k)..((column + 1) << k).min(columns);
                    let (mut sum, mut count) = (0.0, 0.0);
                    for j in rows_in {
                        for i in columns_in.clone() {
                            sum += f64::from(heights[j * columns + i]);
                            count += 1.0;
                        }
                    }
                    let got = f64::from(values[row * c + column]);
                    assert!(
                        (got - sum / count).abs() < 1e-5,
                        "halving {k}, block ({column}, {row}): {got} against {}",
                        sum / count
                    );
                }
            }
        }
    }

    /// The halvings answer within their stated bound of the sample-by-sample
    /// mean — the cut blocks weigh at most `4 / MIN_BLOCKS_ACROSS` of the
    /// box, so the departure is at most half the range of the heights under
    /// it — on ground rough from one sample to the next, the worst case for
    /// a block standing for its samples by their mean.
    #[test]
    fn the_halvings_hold_the_box_mean_within_their_bound_on_rough_ground() {
        let side = 1000;
        let grid = rough(side);
        let mut worst = 0.0f64;
        for width in [16.0, 23.7, 40.0, 100.0, 333.0, 600.0] {
            let (across, down) = (width, width * 1.25);
            assert!(
                grid.level_for(across, down) >= 1,
                "width {width} reads a halving"
            );
            for (c, r) in spread(side, 24) {
                let lon = grid.west + c * grid.step_lon;
                let lat = grid.north - r * grid.step_lat;
                let halved =
                    grid.mean_height(lon, lat, across * grid.step_lon, down * grid.step_lat);
                let exact = grid.box_mean(0, c, r, across, down);
                let range = range_under(&grid, c, r, across, down);
                let bound = 4.0 / MIN_BLOCKS_ACROSS * range;
                let off = (halved - exact).abs();
                assert!(
                    off <= bound,
                    "width {width} at ({c:.1}, {r:.1}): {halved} against {exact}"
                );
                worst = worst.max(off / range);
            }
        }
        println!("rough ground: the halvings off by at most {worst:.5} of the range under the box");
    }

    /// On a plane, where a cut block's mean departs from its covered part's
    /// only by the slope across half a block, the halvings are within a
    /// 256th of the range under the box (`1 / (4 · MIN_BLOCKS_ACROSS²)`),
    /// plus the f32 rounding of a stored mean.
    #[test]
    fn the_halvings_follow_a_plane_within_a_256th_of_the_box_s_range() {
        // 1027 a side: the last blocks of each halving hold fewer samples
        // than the others and are merged with full ones.
        let side = 1027;
        let grid = grid_of(side, |c, r| 10.0 * c as f64 + 3.0 * r as f64);
        let mut worst = 0.0f64;
        for width in [16.0, 21.5, 64.0, 150.0, 500.0] {
            for (c, r) in spread(side, 40) {
                let lon = grid.west + c * grid.step_lon;
                let lat = grid.north - r * grid.step_lat;
                let halved =
                    grid.mean_height(lon, lat, width * grid.step_lon, width * grid.step_lat);
                let exact = grid.box_mean(0, c, r, width, width);
                let range = range_under(&grid, c, r, width, width);
                let rounding = 13_400.0 * f64::from(f32::EPSILON);
                let bound = range / (4.0 * MIN_BLOCKS_ACROSS * MIN_BLOCKS_ACROSS) + rounding;
                let off = (halved - exact).abs();
                assert!(
                    off <= bound,
                    "width {width} at ({c:.1}, {r:.1}): {halved} against {exact}, bound {bound}"
                );
                worst = worst.max(off / range);
            }
        }
        println!("plane: the halvings off by at most {worst:.6} of the range under the box");
    }

    /// A box holding the whole grid covers every block whole: the halvings'
    /// mean is the samples', to the f32 rounding of a stored mean. And a box
    /// narrower than two blocks' worth reads the samples, bit for bit.
    #[test]
    fn whole_blocks_are_exact_and_narrow_boxes_read_the_samples() {
        let side = 257;
        let grid = rough(side);
        let (c, r) = (128.0, 128.0);
        let (lon, lat) = (
            grid.west + c * grid.step_lon,
            grid.north - r * grid.step_lat,
        );
        let wide = 3.0 * side as f64;
        let halved = grid.mean_height(lon, lat, wide * grid.step_lon, wide * grid.step_lat);
        let exact = grid.box_mean(0, c, r, wide, wide);
        assert!(grid.level_for(wide, wide) >= 5);
        assert!((halved - exact).abs() <= 1e-4, "{halved} against {exact}");

        let narrow = 2.0 * MIN_BLOCKS_ACROSS - 0.1;
        let (span_lon, span_lat) = (narrow * grid.step_lon, 1000.0 * grid.step_lat);
        let (across, down) = (span_lon / grid.step_lon, span_lat / grid.step_lat);
        assert_eq!(grid.level_for(across, down), 0);
        let (c, r) = grid.position(lon, lat);
        let mean = grid.mean_height(lon, lat, span_lon, span_lat);
        assert_eq!(
            mean.to_bits(),
            grid.box_mean(0, c, r, across, down).to_bits()
        );
    }

    /// Before and after: the cost of a box mean read sample by sample and
    /// read in the halvings, at three spans. Run it in release:
    /// `cargo test --release -p tuile-terrain -- --ignored box_mean_cost --nocapture`.
    #[test]
    #[ignore = "bench: the box mean's cost before and after the halvings, ~1 s in release"]
    fn box_mean_cost() {
        let side = 4097;
        let heights: Vec<f32> = (0..side * side)
            .map(|k| {
                let (x, y) = ((k % side) as f64 / 4096.0, (k / side) as f64 / 4096.0);
                (600.0 + 400.0 * (x * 23.0).sin() * (y * 17.0).cos()) as f32
            })
            .collect();
        let start = std::time::Instant::now();
        let grid = Grid::new(side, side, heights, footprint()).expect("grid");
        println!(
            "{side} × {side} samples: halved in {:.0} ms",
            start.elapsed().as_secs_f64() * 1e3
        );
        for width in [64.0, 256.0, 1024.0] {
            let calls = (4_000_000.0f64 / (width * width)).max(4.0) as usize;
            let points: Vec<(f64, f64)> = spread(side, calls).collect();
            let time = |f: &dyn Fn(f64, f64) -> f64| {
                let start = std::time::Instant::now();
                let mut sink = 0.0;
                for &(c, r) in &points {
                    sink += f(c, r);
                }
                (start.elapsed().as_secs_f64() / calls as f64, sink)
            };
            let (before, a) = time(&|c, r| grid.box_mean(0, c, r, width, width));
            let (after, b) = time(&|c, r| {
                let lon = grid.west + c * grid.step_lon;
                let lat = grid.north - r * grid.step_lat;
                grid.mean_height(lon, lat, width * grid.step_lon, width * grid.step_lat)
            });
            println!(
                "{width} samples a side: {:.1} µs before, {:.2} µs after, {:.0}× (sums {a:.0}, {b:.0})",
                before * 1e6,
                after * 1e6,
                before / after
            );
        }
    }

    #[test]
    fn a_grid_is_refused_when_its_heights_do_not_fit() {
        assert_eq!(
            Grid::new(3, 3, vec![0.0; 8], footprint()).err(),
            Some(GridError::Length {
                columns: 3,
                rows: 3,
                len: 8
            })
        );
        assert!(Grid::new(1, 3, vec![0.0; 3], footprint()).is_err());
        assert!(Grid::new(
            2,
            2,
            vec![0.0; 4],
            GeoRect::from_degrees(1.0, 0.0, 1.0, 1.0)
        )
        .is_err());
    }

    /// Around the footprint, flat tiles on the ellipsoid with the relief's
    /// normals down to the ellipsoid's levels, then nothing; past `max_level`, nothing even inside; and with
    /// [`Outside::NoSuchTile`], nothing anywhere outside.

    #[test]
    fn outside_the_footprint_is_the_ellipsoid_then_nothing() {
        // Declaring its sampling, so its tiles are cut: a source that
        // declares none is read at the grid it declares and laid whole,
        // which the second half of this test holds.
        let plain = source();
        let source = HeightfieldSource {
            tile_steps: TileSteps::new(76, Vec::new(), Some(0.5)).expect("steps"),
            ..source()
        };
        let far = TileCoord::new(5, 3, 7);
        assert!(!source.covers(far));
        let far_deep = TileCoord::new(ELLIPSOID_LEVELS, 100, 200);
        for c in [far, far_deep] {
            let mesh = decode(&source.tile(c).expect("ellipsoid")).expect("a mesh");
            // The ellipsoid itself, and a cut of it that does not sink
            // under it: the facets the cut keeps are laid as supporting
            // planes, so they stand over the body rather than cutting
            // under it, and the header holds that bulge
            // (`tests/cut_on_the_globe.rs`).
            assert_eq!(mesh.header.min_height, 0.0, "{c:?}");
            assert!(
                mesh.header.max_height > 0.0,
                "{c:?}: a cut of the ellipsoid that sinks under it"
            );
            let normals = mesh
                .normals
                .as_ref()
                .expect("the normals the layer promises");
            // The ellipsoid does not bend, so the cut takes the interior
            // down to the width a facet may span ([`WidestFacet`]) and
            // leaves the rim — which is kept whole, so the tile still meets
            // its neighbours along every sampled point. At two cells a
            // facet that is between a third and a quarter of the grid: the
            // saving is real and it is nothing like the saving a bound on
            // the tolerance alone would take, which is the price of a
            // surface that stays on the globe.
            let sampled = source.sampled_per_side(c.level);
            assert!(mesh.edges.iter().all(|e| e.len() == sampled), "{c:?}");
            assert!(mesh.vertex_count() >= 4 * (sampled - 1), "{c:?}");
            assert!(
                mesh.vertex_count() < sampled * sampled / 3,
                "{c:?}: flat ground kept {} of {}",
                mesh.vertex_count(),
                sampled * sampled
            );
            // Flat: every normal is the ellipsoid's up, to the oct encoding's
            // two bytes.
            let rect = GeographicTilingScheme::default().tile_rect(c);
            for (k, n) in normals.iter().enumerate() {
                let lon = rect.west + mesh.u[k] * rect.width();
                let lat = rect.south + mesh.v[k] * rect.height();
                let up = enu_frame(Geodetic {
                    lon,
                    lat,
                    height: 0.0,
                })
                .col(2);
                let n = DVec3::new(f64::from(n[0]), f64::from(n[1]), f64::from(n[2]));
                assert!(n.dot(up) > 0.999, "{c:?} vertex {k}: {n:?}");
            }
        }
        // The same ground from a source that says nothing of its sampling:
        // read at the 77 it declares, and laid as the 77 it is. A grid that
        // does not close under halving is no grid to cut, and reading it
        // denser to make one is what churned a view for two minutes.
        for c in [far, far_deep] {
            let mesh = decode(&plain.tile(c).expect("ellipsoid")).expect("a mesh");
            let n = plain.sampled_per_side(c.level);
            assert_eq!(n, plain.tile_steps.vertices_per_side(c.level), "{c:?}");
            assert_eq!(mesh.vertex_count(), n * n, "{c:?}");
        }
        let beyond = TileCoord::new(ELLIPSOID_LEVELS + 1, 100, 200);
        assert!(source.tile(beyond).expect_err("none").is_absence());
        let deeper = inside(16);
        assert!(source.tile(deeper).expect_err("none").is_absence());
        assert!(source
            .tile(TileCoord::new(0, 2, 0))
            .expect_err("off the scheme")
            .is_absence());

        let bare = HeightfieldSource {
            outside: Outside::NoSuchTile,
            ..source
        };
        assert!(bare.tile(far).expect_err("none").is_absence());
        assert!(bare.tile(inside(15)).is_ok());
    }

    /// A tile straddling the footprint's edge is the relief's, and its part
    /// outside lies on the ellipsoid.
    #[test]
    fn a_tile_straddling_the_edge_is_the_relief_s_and_zero_outside() {
        let source = source();
        // The tile holding the footprint's west edge at level 12.
        let range = AvailabilityRange::covering(footprint(), 12).expect("covered");
        let edge = TileCoord::new(12, range.start_x, range.start_y + 1);
        let rect = GeographicTilingScheme::default().tile_rect(edge);
        assert!(rect.west < footprint().west && footprint().west < rect.east);
        assert!(source.covers(edge));
        let s = source.samples(edge);
        let n = DEFAULT_VERTICES_PER_SIDE as i64;
        assert_eq!(s.get(0, n / 2).2, 0.0, "west of the footprint");
        assert!(s.get(n - 1, n / 2).2 > 0.0, "inside it");
        decode(&source.tile(edge).expect("tile")).expect("decodes");
    }

    /// The pyramid baked is the pyramid the layer lists, and every tile of
    /// it is the relief's.
    #[test]
    fn the_tiles_walked_are_those_the_layer_lists() {
        let source = HeightfieldSource {
            max_level: 11,
            outside: Outside::NoSuchTile,
            ..source()
        };
        let layer = source.layer();
        let tiles: Vec<TileCoord> = source.tiles().collect();
        let listed: u64 = layer
            .available
            .iter()
            .flatten()
            .map(|r| (r.end_x - r.start_x + 1) * (r.end_y - r.start_y + 1))
            .sum();
        assert_eq!(tiles.len() as u64, listed);
        assert!(tiles
            .iter()
            .all(|&t| layer.is_available(t) && source.covers(t)));
        assert_eq!(tiles[0], TileCoord::new(0, 1, 0));
        assert_eq!(layer.maxzoom, 11);
        assert!(layer.has_extension("octvertexnormals"));

        // With the ellipsoid around it, the layer lists the whole globe down
        // to the ellipsoid's levels, and the footprint below.
        let surrounded = HeightfieldSource::new(relief(), 15).layer();
        assert!(surrounded.is_available(TileCoord::new(ELLIPSOID_LEVELS, 0, 0)));
        assert!(!surrounded.is_available(TileCoord::new(15, 0, 0)));
        assert!(surrounded.is_available(inside(15)));
    }

    /// A source's declared steps are its tiles' grid, level by level, and
    /// what it answers the budget for each tile before making it.
    #[test]
    fn a_tile_is_the_grid_its_source_declares_for_its_level() {
        use tuile_core::tile_steps::LevelSteps;
        let cut = HeightfieldSource {
            tile_steps: TileSteps::new(
                40, // a declared grid of 41 vertices a side
                vec![LevelSteps {
                    from: 13,
                    to: 14,
                    steps: 128,
                }],
                None,
            )
            .expect("steps"),
            ..source()
        };
        // Cut to the tile's own error, the default: the declared grid is
        // what the source answers and what the budget prices at, while the
        // mesh is sampled at the next 2^k + 1 and cut — border whole.
        for (level, n) in [(9u32, 41usize), (12, 41), (13, 129), (14, 129), (15, 41)] {
            let c = inside(level);
            let sampled = cut.sampled_per_side(level);
            let mesh = decode(&cut.tile(c).expect("covered")).expect("decodes");
            assert_eq!(cut.vertices_per_side(c), Some(n), "level {level}");
            assert!(sampled >= n, "level {level}: sampled {sampled} under {n}");
            assert!(mesh.vertex_count() <= sampled * sampled, "level {level}");
            assert!(mesh.vertex_count() >= 4 * (sampled - 1), "level {level}");
            assert!(
                mesh.edges.iter().all(|e| e.len() == sampled),
                "level {level}"
            );
        }
        // Off means off: the declared grid, every vertex of it, is the tile.
        let plain = HeightfieldSource {
            simplify: Simplification::off(),
            tile_steps: cut.tile_steps.clone(),
            ..source()
        };
        for (level, n) in [(9u32, 41usize), (12, 41), (13, 129), (14, 129), (15, 41)] {
            let c = inside(level);
            let mesh = decode(&plain.tile(c).expect("covered")).expect("decodes");
            assert_eq!(mesh.vertex_count(), n * n, "off, level {level}");
            assert_eq!(
                mesh.indices.len(),
                (n - 1) * (n - 1) * 6,
                "off, level {level}"
            );
            assert!(
                mesh.edges.iter().all(|e| e.len() == n),
                "off, level {level}"
            );
            assert_eq!(plain.vertices_per_side(c), Some(n), "off, level {level}");
        }
        assert_eq!(cut.vertices_per_side(inside(16)), None, "past max_level");
        let far = TileCoord::new(5, 3, 7);
        assert_eq!(cut.vertices_per_side(far), Some(41), "the ellipsoid around");
        let bare = HeightfieldSource {
            outside: Outside::NoSuchTile,
            ..cut
        };
        assert_eq!(bare.vertices_per_side(far), None, "nothing around");
    }

    /// At a declared count other than the default, two neighbours of a
    /// level still ask for the very same points along their shared edge:
    /// one count a level, one global grid of vertices a level.
    #[test]
    fn neighbours_of_a_declared_grid_share_their_edge_bit_for_bit() {
        let source = HeightfieldSource {
            // A relevé's declaration: 152 steps over data sampled every
            // half metre, which is what lets a tile be read at 257.
            tile_steps: TileSteps::new(152, Vec::new(), Some(0.5)).expect("steps"),
            ..source()
        };
        for level in [6u32, 11, 15] {
            let a = tile_at(level, 0.07, -0.001);
            let east = TileCoord::new(level, a.x + 1, a.y);
            let north = TileCoord::new(level, a.x, a.y + 1);
            let (sa, se, sn) = (
                source.samples(a),
                source.samples(east),
                source.samples(north),
            );
            // 257: a declaration of 152 steps is sampled at the next
            // 2^k + 1, the grid a cut needs, and every one of those points
            // is shared with the neighbour that meets it.
            let n = source.sampled_per_side(level) as i64;
            assert_eq!(n, 257, "the grid sampled at, level {level}");
            for k in 0..n {
                let (p, q) = (sa.get(n - 1, k), se.get(0, k));
                assert_eq!(
                    (p.0.to_bits(), p.1.to_bits(), p.2.to_bits()),
                    (q.0.to_bits(), q.1.to_bits(), q.2.to_bits()),
                    "{level} east {k}"
                );
                let (p, q) = (sa.get(k, n - 1), sn.get(k, 0));
                assert_eq!(
                    (p.0.to_bits(), p.1.to_bits(), p.2.to_bits()),
                    (q.0.to_bits(), q.1.to_bits(), q.2.to_bits()),
                    "{level} north {k}"
                );
            }
        }
    }

    /// A quantized mesh numbers its vertices in 16 bits up to 65,536 of
    /// them, in 32 past: a tile 255 steps a side (65,536 vertices) and one
    /// of 256 (66,049) are both written and read whole, every index within
    /// its tile, at the most steps a declaration may give.
    ///
    /// **Cutting off**, deliberately. The width of an index is the
    /// encoder's business over however many vertices it is handed, and a
    /// cut tile never reaches 65,536 of them — left on, this would quietly
    /// stop exercising the wide case it exists for.
    #[test]
    fn the_densest_grids_are_numbered_in_16_bits_and_past_them_in_32() {
        for (steps, wide) in [(255u32, false), (256, true)] {
            let source = HeightfieldSource {
                tile_steps: TileSteps::uniform(steps),
                simplify: Simplification::off(),
                ..source()
            };
            let c = inside(12);
            let bytes = source.tile(c).expect("covered");
            let mesh = decode(&bytes).expect("decodes");
            let n = steps as usize + 1;
            assert_eq!(mesh.vertex_count(), n * n);
            assert_eq!(mesh.vertex_count() > 65_536, wide);
            assert_eq!(mesh.indices.len(), (n - 1) * (n - 1) * 6);
            assert!(mesh.indices.iter().all(|&i| (i as usize) < n * n));
            assert!(mesh.edges.iter().all(|e| e.len() == n));
            assert_eq!(mesh.normals.as_ref().map(Vec::len), Some(n * n));
        }
        assert_eq!(TileSteps::uniform(10_000).at(0), MAX_TILE_STEPS);
    }

    /// The ellipsoid's grid, numbered the same way: its tiles are made by
    /// the same topology.
    #[test]
    fn the_grid_topology_numbers_vertices_in_first_use_order() {
        let grid = GridTopology::new(4);
        let mut highest = 0;
        for &i in &grid.indices {
            assert!(i <= highest);
            if i == highest {
                highest += 1;
            }
        }
        assert_eq!(highest, 16);
        assert_eq!(grid.reorder(&(0..16).collect::<Vec<u32>>())[0], 0);
    }
}
