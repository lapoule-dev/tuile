// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! [`TerrainTree`] — the geographic quadtree of a quantized-mesh terrain set,
//! exposed as a [`tuile_core::source::TileTree`] so the core's SSE traversal
//! drives it exactly like a 3D Tiles tileset.
//!
//! Tiles are implicit: children are computed `(z+1, 2x|.., 2y|..)` and gated
//! by the `layer.json` availability. Bounding volumes span the height range
//! of the parent's decoded header or, before it lands, a guess made of the
//! nearest decoded ancestor's, widened by the errors ([`TerrainHeights`]);
//! the generous global range only before anything above it has landed.

use std::sync::Arc;

use crate::availability::Availability;
use crate::heights::TerrainHeights;
use crate::layer::LayerJson;
use crate::tiling::{level_geometric_error, GeographicTilingScheme, TileCoord};
use tuile_core::geo::{region_to_obb, WGS84_A};
use tuile_core::math::BoundingVolume;
use tuile_core::source::{TileId, TileProperties, TileTree};
use tuile_core::tileset::Refine;

/// How far past its data the quadtree keeps dividing.
///
/// Where division stops when nobody says otherwise.
///
/// A backstop, not a policy. The policy belongs to whoever composes the scene:
/// dividing past the terrain's data is only worth doing while the *imagery* can
/// still get sharper on the smaller tiles it produces, so the bound is the
/// imagery's own maximum level, and `tuile-planetary` sets it from the provider
/// it was handed. See [`TerrainTree::with_max_level`].
///
/// It has to be bounded by something, because screen-space error will not do it:
/// an upsampled tile's error keeps halving with the level while its surface,
/// being its parent's, gets no more accurate at all. Unbounded, an SSE of 2
/// reached level 22.
const ABSOLUTE_MAX_LEVEL: u32 = 22;

/// The least a tile not decoded yet is allowed above and below its
/// ancestor's decoded range, metres, besides [`ERRORS_ALLOWED`] times its error: a
/// floor for the fine levels, where the error is centimetres and a building
/// the terrain left out is not. See [`TerrainTree::height_range`].
const RELIEF_FLOOR_M: f64 = 20.0;

/// How many times its ancestor's stated error a tile not decoded yet is
/// allowed above and below its ancestor's range. The stated error is a
/// quarter of a sample's spacing; between two samples a cliff climbs more:
/// over the Mont Blanc massif, a level-14 tile of a 1 m survey rose 73 m out
/// of the range of the level-13 world tile over it, whose error is 9.4 m.
///
/// Where 8 comes from: that one observation. 73 m is 7.8 of those errors,
/// so 8 holds it even without the relief floor (20 m) beside it; with the floor
/// it holds 95 m. Twice the error, the allowance before, held 39 m and
/// culled that ground while it was on screen
/// (`a_tile_climbing_out_of_its_ancestors_range_is_not_culled`).
///
/// What it does not cover: it is not derived from the two datasets. A
/// finer survey under a coarser one, or a cliff steeper than the one
/// observed, can climb further out than 8 errors and its ground is then
/// culled until its parent's range lands. A wider allowance costs only
/// taller volumes for tiles not decoded yet, so a few more pass the
/// culling and are asked for.
///
/// The default, which a host states otherwise with
/// [`TerrainTree::with_errors_allowed`]: an engine before it allowed 2.
pub const ERRORS_ALLOWED: f64 = 8.0;

/// A terrain quadtree as a [`TileTree`].
#[derive(Debug, Clone)]
pub struct TerrainTree {
    scheme: GeographicTilingScheme,
    layer: LayerJson,
    /// Tile existence, shared with the loader so the per-tile `metadata`
    /// availability it discovers feeds this traversal (reach the finest LOD).
    availability: Arc<Availability>,
    /// No availability info at all (legacy heightmap): assume present up to
    /// maxzoom rather than consult the (root-only) table.
    assume_full: bool,
    /// The height range (metres) of a tile's bounding volume when neither it
    /// nor any tile above it has been decoded yet ([`Self::heights`]).
    min_height: f64,
    max_height: f64,
    /// The decoded tiles' height ranges, shared with the loader that records
    /// them: what bounds each tile's volume once it or an ancestor has
    /// landed. `None`: every tile spans the global range.
    heights: Option<Arc<TerrainHeights>>,
    /// How far past the data the quadtree may keep dividing.
    ///
    /// Refinement does not stop where the source runs out: a tile with no data
    /// is built from its nearest available ancestor's surface. See
    /// [`crate::upsample`] for why that has to be possible at all — briefly,
    /// because a mosaic's coverage boundaries would otherwise punch holes, and
    /// because imagery can be far sharper than terrain and has nothing small
    /// enough to be drawn on.
    ///
    /// So this is a bound on *division*, not on data. Screen-space error stops
    /// the traversal long before it in any real view — an upsampled tile's
    /// geometric error halves like any other — and this only keeps a degenerate
    /// view from dividing without end.
    max_level: u32,
    /// How many times its ancestor's error a tile not decoded yet is allowed
    /// past its ancestor's range: [`ERRORS_ALLOWED`] unless a host states it.
    errors_allowed: f64,
    /// What the source lays along a tile's side where it serves it, if
    /// anything can say: see [`TerrainTree::with_grid`].
    grid: Option<Arc<dyn crate::source::TileGrid>>,
    /// How many levels past its data a tile's error keeps halving:
    /// [`REACH_PAST_DATA`] unless a host states it.
    reach_past_data: u32,
}

/// How many levels past the deepest it declares a source's quadtree keeps
/// dividing.
///
/// Past the data a tile's surface is its nearest available ancestor's, cut
/// up ([`crate::upsample`]), and it is no more accurate for being smaller.
/// Screen-space error cannot stop there — an upsampled tile's error halves
/// like any other while its surface gets no better — so the division has to,
/// and this is how far it goes.
///
/// Not nought, and that is the whole reason division carries on past the
/// data at all: a tile carries imagery a few levels finer than its own and
/// no finer, so the sharpest photography a provider has is only ever shown
/// on tiles smaller than the terrain data goes. Three is what a drape
/// reaches over its tile on a desktop (`tuile_budget::Config::imagery_cap`
/// — two on a handheld, one where memory is short), which is also as far as
/// a 2048-pixel drape of 256-pixel tiles can reach. Past three, dividing
/// buys smaller tiles and an identical picture.
///
/// What this replaces: `max_level` alone, the imagery provider's deepest,
/// 21 or 22. Over ground whose terrain declares 15 that left six or seven
/// levels of division buying nothing — the level-21 churn a LiDAR session
/// was measured thrashing in, 1 045 mesh and 979 drape evictions at that
/// one level. `max_level` still bounds this from above: a host whose
/// imagery stops shallower than the terrain's data gets its own number.
///
/// A host that drapes nothing states nought
/// ([`TerrainTree::with_reach_past_data`]) and the division stops at the
/// data exactly.
pub const REACH_PAST_DATA: u32 = 3;

impl TerrainTree {
    /// Builds a terrain tree from a parsed `layer.json`, with its own
    /// availability. For the streaming globe, prefer [`TerrainTree::with_availability`]
    /// so the tree and loader share one growing availability.
    pub fn new(layer: LayerJson) -> Self {
        let scheme = GeographicTilingScheme::default();
        let availability = Arc::new(Availability::from_layer(
            &layer,
            scheme.root_tiles_x,
            scheme.root_tiles_y,
        ));
        Self::with_availability(layer, availability)
    }

    /// Builds a terrain tree reading the given shared availability — the same
    /// `Arc` the loader writes its discovered ranges into.
    pub fn with_availability(layer: LayerJson, availability: Arc<Availability>) -> Self {
        let assume_full = layer.available.is_empty() && layer.metadata_availability.is_none();
        let max_level = ABSOLUTE_MAX_LEVEL;
        Self {
            scheme: GeographicTilingScheme::default(),
            assume_full,
            availability,
            layer,
            // Generous global bounds (Dead Sea shore ≈ -430 m, Everest ≈ 8849 m).
            min_height: -1000.0,
            max_height: 9000.0,
            heights: None,
            max_level,
            errors_allowed: ERRORS_ALLOWED,
            grid: None,
            reach_past_data: REACH_PAST_DATA,
        }
    }

    /// Bounds each tile's volume by the decoded height ranges in `heights`
    /// (the loader's [`TerrainHeights::record_range`]), the same `Arc` the
    /// loader writes. See `TerrainTree::height_range`.
    pub fn with_heights(mut self, heights: Arc<TerrainHeights>) -> Self {
        self.heights = Some(heights);
        self
    }

    /// The height range a tile's bounding volume spans, metres.
    ///
    /// **Why not the global range.** Every tile used to span -1000..9000 m,
    /// the Dead Sea to Everest. A level-21 tile is ten metres wide, so its
    /// box was a ten-kilometre column, and two things went wrong with it
    /// (measured 2026-11-28: 801 m over the Landes, 50 deg below the horizon,
    /// 784 of the 1078 tiles selected were nowhere near the field of view).
    /// Every eye under 9000 m is *inside* the column over the ground beneath
    /// it, so that tile is priced at distance zero and refined to the bottom
    /// of the tree; and a column behind the eye crosses each frustum plane
    /// on some side, so the plane test keeps it. The result was a disc of
    /// level-22 ground drawn under and behind the camera, where nothing is
    /// on screen.
    ///
    /// **What bounds it instead: its parent's decoded range.** A tile lies
    /// under the surface of its parent, which the parent's mesh approximates
    /// to its geometric error; the parent's header says that mesh's height
    /// range. So the range is the parent's, widened by [`ERRORS_ALLOWED`]
    /// times its error and [`RELIEF_FLOOR_M`] (a ridge the coarse mesh shaved off must
    /// not cull ground on screen: a culled tile draws nothing, and nothing
    /// stands in for it), never wider than the global range. The roots span
    /// the global range.
    ///
    /// **Why the parent's and never the tile's own**, though its own is
    /// exact: the parent's is the one every tile the traversal looks at
    /// can be given, the tile's own is there only once it is loaded — a
    /// preload, the next frames of a bake loaded ahead — and a selection
    /// that read it when it happened to be there would depend on the order
    /// tiles landed in. The parent's range is the volume a tile *keeps*.
    ///
    /// **Before the parent lands: a guess, never the global range once
    /// anything above has landed.** The traversal does not wait for the
    /// parent ([`TileTree::volume_guess`]): the tile spans its nearest
    /// decoded ancestor's range `A`, widened so that it holds the range it
    /// keeps. The parent's mesh lies within `A`'s error and its own of the
    /// ground, so within `err(A) + err(P)` of `A`'s range; the range the
    /// tile keeps is the parent's widened by [`ERRORS_ALLOWED`] times
    /// `err(P)` and the relief floor on top. So the guess is `A`'s range
    /// widened by `err(A) + (ERRORS_ALLOWED + 1) err(P)` and the relief
    /// floor: wider than the range kept, never narrower, and
    /// what it may be wider by is its thickness. With nothing above decoded
    /// the guess is the global range.
    fn height_range(&self, c: TileCoord) -> (f64, f64) {
        self.bounds(c).0
    }

    /// [`Self::height_range`], and its thickness while it is a guess: the
    /// tile's [`TileTree::volume_guess`].
    fn bounds(&self, c: TileCoord) -> ((f64, f64), Option<f64>) {
        let global = (self.min_height, self.max_height);
        let Some(heights) = self.heights.as_ref().filter(|_| c.level > 0) else {
            return (global, None);
        };
        let parent = TileCoord::new(c.level - 1, c.x / 2, c.y / 2);
        // The convention's error, deliberately, and not the grid-aware one
        // [`Self::tile_error`] prices refinement with.
        //
        // What the slack below has to cover is how far the *ground* climbs
        // out of the range a coarse mesh of it states — a ridge that mesh
        // shaved off, 73 m of Mont Blanc over a level-13 tile — and a finer
        // grid under it does not shrink that by one metre. Pricing the
        // slack off a survey's own error would divide it by two and more,
        // and a volume too short culls ground that is on screen: a culled
        // tile draws nothing, and nothing stands in for it. The slack is a
        // bound, so too wide costs a few tiles asked for and too narrow
        // costs a hole.
        let error = |level| level_geometric_error(level, WGS84_A, self.scheme.root_tiles_x);
        let widened = |(lo, hi): (f32, f32), slack: f64| {
            (
                (f64::from(lo) - slack).max(self.min_height),
                (f64::from(hi) + slack).min(self.max_height),
            )
        };
        let thickness = |(lo, hi): (f64, f64)| (hi - lo).max(0.0);
        match heights.nearest_range(parent) {
            Some((a, range)) if a == parent => (
                widened(
                    range,
                    self.errors_allowed * error(parent.level) + RELIEF_FLOOR_M,
                ),
                None,
            ),
            Some((a, range)) => {
                let slack = error(a.level)
                    + (self.errors_allowed + 1.0) * error(parent.level)
                    + RELIEF_FLOOR_M;
                let guess = widened(range, slack);
                (guess, Some(thickness(guess)))
            }
            None => (global, Some(thickness(global))),
        }
    }

    /// The deepest level the source declares it serves
    /// ([`LayerJson::deepest_data`]), and the ancestor of `c` there — `c`
    /// itself above it.
    ///
    /// The *declaration*, deliberately, and never the availability. A
    /// reveal grows the availability between two passes and must leave the
    /// shape of the tree and every tile's properties exactly as they were
    /// (see [`TileTree::revision`] below): a selection that moved because a
    /// tile happened to land would depend on the order tiles arrived in.
    /// The declaration does not move.
    fn declared_data(&self, c: TileCoord) -> TileCoord {
        let level = c.level.min(self.layer.deepest_data());
        let up = c.level - level;
        TileCoord::new(level, c.x >> up, c.y >> up)
    }

    /// The geometric error (metres) of the surface tile `c` carries.
    ///
    /// **The grid the source really lays, where anything can say it.** A
    /// level's error has always been written as if every tile took 64 steps
    /// a side, the 65 × 65 heightmap the quantized-mesh format grew up with
    /// ([`level_geometric_error`]). For a server's mesh that convention is
    /// all there is — its vertices are its own and unknown until it is read
    /// — and it stays. For a source that builds its tiles from a grid of
    /// heights and declares how many steps it takes
    /// ([`tuile_core::tile_steps`]), the real count is known before the
    /// tile is asked for, and the error is a quarter of *that* spacing.
    ///
    /// Why it matters: a survey declaring 152 steps puts a vertex exactly
    /// where 76 steps one level deeper would, so its tile already carries
    /// the detail the level below would have been asked for — and under the
    /// 65-step convention it was priced at 2.3 times its real error and
    /// refined a level and more too far, each of those tiles carrying four
    /// times the geometry of a default one.
    ///
    /// **It goes on halving with the level past the data**, anchored on the
    /// real spacing at the deepest level the source declares. It has to:
    /// screen-space error refines while a tile is too coarse, so an error
    /// that stood still past the data would refine for ever, to whatever
    /// bounds the division. What stops the refinement there is the
    /// division's own bound ([`Self::children`]), which is where stopping
    /// belongs.
    fn tile_error(&self, c: TileCoord) -> f64 {
        let data = self.declared_data(c);
        let grid = self.grid.as_ref().and_then(|g| g.vertices_per_side(data));
        let Some(vertices) = grid else {
            return level_geometric_error(c.level, WGS84_A, self.scheme.root_tiles_x);
        };
        let at_data =
            tuile_core::tile_steps::grid_geometric_error(data.level, vertices.max(2) as u32 - 1);
        at_data / 2f64.powi((c.level - data.level).min(62) as i32)
    }

    /// Tile `c` over the heights `low..high`.
    fn properties_over(&self, c: TileCoord, (low, high): (f64, f64)) -> TileProperties {
        let rect = self.scheme.tile_rect(c);
        let region = [rect.west, rect.south, rect.east, rect.north, low, high];
        TileProperties {
            bounding_volume: BoundingVolume::Obb(region_to_obb(&region)),
            geometric_error: self.tile_error(c),
            // Terrain children replace the parent.
            refine: Refine::Replace,
            has_content: true,
        }
    }

    /// What the source lays along a tile's side where it serves it: the
    /// grid a tile's geometric error is a quarter of the spacing of
    /// (`Self::tile_error`). Without one every tile keeps the
    /// quantized-mesh convention, which is what a server's own vertices
    /// deserve and what every tree did before.
    #[must_use]
    pub fn with_grid(mut self, grid: Arc<dyn crate::source::TileGrid>) -> Self {
        self.grid = Some(grid);
        self
    }

    /// How many levels past the deepest it declares the source's quadtree
    /// keeps dividing ([`REACH_PAST_DATA`] by default): the same law,
    /// another value. Nought stops the division at the data exactly.
    #[must_use]
    pub fn with_reach_past_data(mut self, levels: u32) -> Self {
        self.reach_past_data = levels;
        self
    }

    /// The deepest level the quadtree divides to: the lesser of what the
    /// imagery can still be sharp on ([`Self::with_max_level`]) and
    /// [`REACH_PAST_DATA`] levels past the data the source declares.
    fn deepest(&self) -> u32 {
        self.max_level.min(
            self.layer
                .deepest_data()
                .saturating_add(self.reach_past_data),
        )
    }

    /// How far the quadtree may divide past the data. See `TerrainTree`'s
    /// own `max_level`.
    pub fn with_max_level(mut self, level: u32) -> Self {
        self.max_level = level;
        self
    }

    /// How many times its ancestor's stated error a tile not decoded yet is
    /// allowed above and below its ancestor's range ([`ERRORS_ALLOWED`] by
    /// default): the same law, another value. At least nought.
    pub fn with_errors_allowed(mut self, errors: f64) -> Self {
        self.errors_allowed = errors.max(0.0);
        self
    }

    /// Overrides the estimated height range used for bounding volumes.
    pub fn with_height_range(mut self, min: f64, max: f64) -> Self {
        self.min_height = min;
        self.max_height = max;
        self
    }

    pub fn scheme(&self) -> &GeographicTilingScheme {
        &self.scheme
    }

    pub fn layer(&self) -> &LayerJson {
        &self.layer
    }

    fn coord(id: TileId) -> TileCoord {
        let (level, x, y) = id.terrain_coord();
        TileCoord::new(level, x, y)
    }

    fn id(c: TileCoord) -> TileId {
        TileId::from_terrain(c.level, c.x, c.y)
    }

    /// Whether a tile exists: the shared availability (seeded from `layer.json`,
    /// grown from each tile's `metadata` extension), or — for a legacy layer
    /// with no availability info at all — assumed present up to maxzoom.
    fn available(&self, c: TileCoord) -> bool {
        if self.assume_full {
            c.level <= self.layer.maxzoom
        } else {
            self.availability.is_available(c)
        }
    }

    /// The shared availability — clone the `Arc` to give the loader the writer
    /// side (it folds in each tile's discovered `metadata` ranges).
    pub fn availability(&self) -> Arc<Availability> {
        Arc::clone(&self.availability)
    }
}

impl TileTree for TerrainTree {
    /// Reveals are held in the shared availability until the gap between two
    /// passes.
    fn defer_edits(&self) {
        self.availability.defer();
        if let Some(h) = &self.heights {
            h.defer();
        }
    }

    fn apply_deferred_edits(&self) -> Vec<(TileId, String)> {
        self.availability.apply_held();
        if let Some(h) = &self.heights {
            h.apply_held();
        }
        Vec::new()
    }

    /// The quadtree's shape never changes: `children` is all four down to
    /// `max_level`. Neither it nor `properties` reads the availability, which
    /// only decides whether a tile has data of its own or is built from its
    /// ancestor's — so the reveals that grow it as tiles land leave this
    /// constant. The roots do read it, and the contract leaves those to the
    /// caller.
    ///
    /// `properties` does read the decoded height ranges (a tile's volume,
    /// `TerrainTree::height_range`), so the revision is their generation:
    /// it moves when a range is folded in, between two passes. Without
    /// heights, a constant.
    fn revision(&self) -> Option<u64> {
        Some(self.heights.as_ref().map_or(0, |h| h.generation()))
    }

    /// The planet, as the largest sphere that fits inside it.
    ///
    /// A quadtree over the whole ellipsoid is the one dataset where most of
    /// what a frustum contains is on the other side of the world. The semi-minor
    /// axis, not the semi-major: a sphere inscribed in the ellipsoid hides
    /// strictly less than the ellipsoid does, so nothing this culls could have
    /// been drawn. Terrain relief needs no allowance here — it is inside each
    /// tile's own bounding volume, and `Occluder::hides` accounts for the whole
    /// volume rather than its centre.
    fn occluder(&self) -> Option<tuile_core::math::Occluder> {
        Some(tuile_core::math::Occluder {
            center: glam::DVec3::ZERO,
            radius: tuile_core::geo::WGS84_B,
        })
    }

    fn roots(&self) -> Vec<TileId> {
        let mut out = Vec::new();
        for x in 0..self.scheme.root_tiles_x {
            for y in 0..self.scheme.root_tiles_y {
                let c = TileCoord::new(0, x, y);
                if self.available(c) {
                    out.push(Self::id(c));
                }
            }
        }
        out
    }

    fn children(&self, id: TileId) -> Vec<TileId> {
        let c = Self::coord(id);
        // Not `layer.maxzoom`. That is where the source's *data* stops, and it
        // used to stop the division too — which is why the ground could never be
        // sharper than the terrain, however much finer the imagery went. Bing
        // reaches level 19 over ground where Cesium World Terrain stops at 12,
        // and none of it could be shown, because nothing small enough existed to
        // draw it on. Past the data a tile is built from its ancestor's surface;
        // see [`crate::upsample`].
        // Nor `max_level` alone any more. That is how deep the *imagery* can
        // still be sharp, 21 or 22, and over ground whose terrain declares 15
        // it left six levels of division buying nothing but churn — 1 045 mesh
        // and 979 drape evictions at level 21 in one measured LiDAR session,
        // where the survey's own data stops at 18. Past the data a tile is its
        // ancestor's surface cut up, and screen-space error will not stop
        // there, so the division does: `REACH_PAST_DATA` levels past the data
        // the source declares, which is as far as a drape over a tile can
        // still gain. See `Self::deepest`.
        if c.level >= self.deepest() {
            return Vec::new();
        }

        // All four children, always. Availability decides whether a tile has
        // *data*, never whether it exists — and division carries on past the
        // data, bounded by `max_level`.
        //
        // Handing back only the children with data was the earlier answer and it
        // punched black strips through the globe: refinement is REPLACE, so
        // those took over and released their parent, leaving the quadrants
        // without a child drawn by nothing at all. A source of this kind is a
        // mosaic whose coverage stops mid-tile — twenty-seven such tiles in one
        // session over Kamchatka, one with a single available child, right where
        // two boundaries crossed.
        //
        // Stopping at the data was the other answer, and it costs the sharpest
        // imagery: the tiles stay large, and a large tile can only carry imagery
        // a couple of levels finer than itself however much finer the source
        // goes. The reference implementation stops there and recovers the detail
        // by binding *more layers per tile* and drawing it in several passes;
        // until that exists here, dividing is what gets the ground sharp.
        //

        //
        // Filtering by availability was the earlier answer and it punched holes
        // through the globe. A source of this kind is a mosaic whose coverage
        // stops mid-tile: Cesium World Terrain has level-11 data over one
        // quadrant and nothing over the next, and the boundaries run as straight
        // lines through the quadtree. Twenty-seven such tiles were in one
        // session over Kamchatka, one of them with a single available child,
        // right where two boundaries crossed. Refinement is REPLACE, so the
        // children that existed took over and released their parent — leaving
        // the quadrants with no child drawn by nothing at all. Black strips with
        // clean tile edges, which never healed, because every frame reached the
        // same decision.
        //
        // The reference implementation reads the same availability and never
        // asks this question: its `canRefine` only checks that the answer is
        // *knowable*, and a child with no data is built from its parent's
        // surface instead. That is what [`crate::upsample`] is for, and it is
        // what makes this line safe.
        c.children().map(Self::id).to_vec()
    }

    fn parent(&self, id: TileId) -> Option<TileId> {
        let c = Self::coord(id);
        (c.level > 0).then(|| TileId::from_terrain(c.level - 1, c.x / 2, c.y / 2))
    }

    /// The level is packed into the id here, so this is the one tree that may
    /// read it out of the handle — it owns the encoding.
    fn level(&self, id: TileId) -> u32 {
        Self::coord(id).level
    }

    /// Over the global range, whatever has been decoded: see
    /// [`TileTree::prior_properties`].
    fn prior_properties(&self, id: TileId) -> TileProperties {
        self.properties_over(Self::coord(id), (self.min_height, self.max_height))
    }

    /// Once its own range is decoded, with heights: its children's volumes
    /// are made of it (`TerrainTree::height_range`). Always, without.
    fn bounds_children(&self, id: TileId) -> bool {
        self.heights
            .as_ref()
            .is_none_or(|h| h.range_of(Self::coord(id)).is_some())
    }

    /// While its parent's range has not landed: the thickness of the guess
    /// its volume spans (`TerrainTree::height_range`). Never, without
    /// heights: every volume is then the global range, for good.
    fn volume_guess(&self, id: TileId) -> Option<f64> {
        self.bounds(Self::coord(id)).1
    }

    fn properties(&self, id: TileId) -> TileProperties {
        let c = Self::coord(id);
        self.properties_over(c, self.height_range(c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **A layer that states no `maxzoom` still divides to its data.**
    ///
    /// `maxzoom` is optional in a `layer.json` and deserialises to nought
    /// when it is left out, while the levels a source serves are listed in
    /// `available`. Reading the bound on division off `maxzoom` alone
    /// therefore stopped such a layer at [`REACH_PAST_DATA`] — level three,
    /// a globe of six enormous tiles — and the only thing that said so was
    /// a film's tile count.
    #[test]
    fn a_layer_without_a_stated_maxzoom_divides_to_the_levels_it_lists() {
        let available: Vec<String> = (0..=12)
            .map(|level: u32| {
                format!(
                    r#"[{{"startX":0,"startY":0,"endX":{},"endY":{}}}]"#,
                    (2u64 << level) - 1,
                    (1u64 << level) - 1
                )
            })
            .collect();
        let layer = LayerJson::from_slice(
            format!(
                r#"{{"format":"quantized-mesh-1.0","tiles":["{{z}}/{{x}}/{{y}}.terrain"],
                    "available":[{}]}}"#,
                available.join(",")
            )
            .as_bytes(),
        )
        .expect("layer");
        assert_eq!(layer.maxzoom, 0, "the field is absent, as in the wild");
        let tree = TerrainTree::new(layer).with_max_level(19);
        assert_eq!(
            tree.deepest(),
            12 + REACH_PAST_DATA,
            "division stops at the listed data, not at an unstated maxzoom"
        );
        // And the tree really hands out children that deep.
        let mut id = TileId::from_terrain(0, 0, 0);
        for level in 1..=12 + REACH_PAST_DATA {
            let children = tree.children(id);
            assert!(
                !children.is_empty(),
                "level {level} has no children to divide into"
            );
            id = children[0];
        }
        assert!(tree.children(id).is_empty(), "and stops there");
    }

    /// The occluder has to survive the trip through `dyn TileTree`.
    ///
    /// Written after the cull silently did nothing on a real frame: the test
    /// that was missing is not "does the maths work" — that one existed and
    /// passed — but "does the traversal ever get told there is a planet".
    /// Through the tree, as the server holds it: deferred, a reveal waits for
    /// the tree's own apply.
    #[test]
    fn the_tree_defers_and_applies_its_availability() {
        let layer = LayerJson::from_slice(
            br#"{ "format": "quantized-mesh-1.0", "tiles": ["{z}/{x}/{y}.terrain"],
                  "maxzoom": 10, "metadataAvailability": 10, "available": [] }"#,
        )
        .expect("layer");
        let boxed: Box<dyn TileTree> = Box::new(TerrainTree::new(layer.clone()));
        let tree = TerrainTree::new(layer);
        let availability = tree.availability();
        let revealed = TileCoord::new(1, 3, 1);
        let reveal = || {
            availability.add_descendant_ranges(
                0,
                &[vec![crate::layer::AvailabilityRange {
                    start_x: 0,
                    start_y: 0,
                    end_x: 3,
                    end_y: 1,
                }]],
            );
        };
        tree.defer_edits();
        reveal();
        assert!(!availability.is_available(revealed), "held");
        assert!(tree.apply_deferred_edits().is_empty());
        assert!(availability.is_available(revealed), "applied");
        // And the trait object forwards to the same.
        boxed.defer_edits();
        assert!(boxed.apply_deferred_edits().is_empty());
    }

    /// The revision is a promise that `children` and `properties` have not
    /// moved, and a reveal is the one thing that happens to this tree while a
    /// session runs. So: reveal a whole level's worth of descendants, and
    /// every answer below the roots must be what it was — down to the bits of
    /// the bounding volume.
    #[test]
    fn a_reveal_leaves_the_shape_the_revision_vouches_for() {
        let layer = LayerJson::from_slice(
            br#"{ "format": "quantized-mesh-1.0", "tiles": ["{z}/{x}/{y}.terrain"],
                  "maxzoom": 10, "metadataAvailability": 10,
                  "available": [[{"startX":0,"startY":0,"endX":1,"endY":0}]] }"#,
        )
        .expect("layer");
        let tree = TerrainTree::new(layer);
        let tiles = [
            TileId::from_terrain(0, 0, 0),
            TileId::from_terrain(1, 3, 1),
            TileId::from_terrain(2, 5, 2),
            TileId::from_terrain(6, 40, 20),
        ];
        let shape = |tree: &TerrainTree| {
            tiles
                .iter()
                .map(|&t| format!("{:?} {:?}", tree.children(t), tree.properties(t)))
                .collect::<Vec<_>>()
        };
        let before = (tree.revision(), shape(&tree));
        let revealed = TileCoord::new(2, 5, 2);
        assert!(!tree.availability().is_available(revealed));
        tree.availability().add_descendant_ranges(
            0,
            &[
                vec![crate::layer::AvailabilityRange {
                    start_x: 0,
                    start_y: 0,
                    end_x: 3,
                    end_y: 1,
                }],
                vec![crate::layer::AvailabilityRange {
                    start_x: 0,
                    start_y: 0,
                    end_x: 7,
                    end_y: 3,
                }],
            ],
        );
        assert!(
            tree.availability().is_available(revealed),
            "the reveal did nothing, so this test proves nothing"
        );
        assert_eq!((tree.revision(), shape(&tree)), before);
        assert!(before.0.is_some(), "a terrain tree vouches for its shape");
    }

    #[test]
    fn the_tree_offers_its_planet_as_an_occluder() {
        let tree = TerrainTree::new(cwt_layer());
        let occluder = tree.occluder().expect("a global terrain has a planet");
        assert_eq!(occluder.center, glam::DVec3::ZERO);
        assert!(
            (occluder.radius - tuile_core::geo::WGS84_B).abs() < 1.0,
            "{} is not the inscribed radius",
            occluder.radius
        );
        // Through the trait object, which is how the runtime holds it — the
        // one thing a direct call cannot prove.
        let boxed: Box<dyn TileTree> = Box::new(TerrainTree::new(cwt_layer()));
        assert_eq!(boxed.occluder(), Some(occluder));
    }

    fn cwt_layer() -> LayerJson {
        // Cesium-World-Terrain-like: 2 roots, maxzoom 4, full availability.
        LayerJson::from_slice(
            br#"{
              "format": "quantized-mesh-1.0", "scheme": "tms",
              "projection": "EPSG:4326", "tiles": ["{z}/{x}/{y}.terrain"],
              "maxzoom": 4,
              "available": [
                [{"startX":0,"startY":0,"endX":1,"endY":0}],
                [{"startX":0,"startY":0,"endX":3,"endY":1}],
                [{"startX":0,"startY":0,"endX":7,"endY":3}],
                [{"startX":0,"startY":0,"endX":15,"endY":7}],
                [{"startX":0,"startY":0,"endX":31,"endY":15}]
              ]
            }"#,
        )
        .expect("layer")
    }

    /// A metadata-driven terrain, as a descent really meets one: it
    /// declares data to level 20 and is seeded with the ranges of the first
    /// few, the rest revealed by the tiles as they land (Cesium World
    /// Terrain's shape).
    ///
    /// What the declaration is for: it bounds the division
    /// ([`TerrainTree::deepest`]), so a fixture declaring four levels and
    /// driven to fifteen by `max_level` alone would be a globe nobody
    /// serves.
    fn deep_layer() -> LayerJson {
        let mut layer = cwt_layer();
        layer.maxzoom = 20;
        layer
    }

    /// Availability that stops mid-tile, which a mosaic source really does.
    ///
    /// Level 2 reaches x = 2 but not x = 3, so the level-1 tile at x = 1 has two
    /// of its four children and the one at x = 0 has all four.
    fn layer_with_a_coverage_boundary() -> LayerJson {
        LayerJson::from_slice(
            br#"{
              "format": "quantized-mesh-1.0", "scheme": "tms",
              "projection": "EPSG:4326", "tiles": ["{z}/{x}/{y}.terrain"],
              "maxzoom": 2,
              "available": [
                [{"startX":0,"startY":0,"endX":1,"endY":0}],
                [{"startX":0,"startY":0,"endX":3,"endY":1}],
                [{"startX":0,"startY":0,"endX":2,"endY":3}]
              ]
            }"#,
        )
        .expect("layer")
    }

    /// A source that lays `vertices` along a tile's side wherever it is
    /// asked.
    #[derive(Debug)]
    struct Grid(usize);

    impl crate::source::TileGrid for Grid {
        fn vertices_per_side(&self, _coord: TileCoord) -> Option<usize> {
            Some(self.0)
        }
    }

    /// **A tile is priced at the spacing its source really lays.**
    ///
    /// A level's error used to be written as if every tile took 64 steps a
    /// side, whatever grid was under it, so a survey laying 152 was priced
    /// at 2.3 times its real error — and refined a level and more too far,
    /// every one of those tiles carrying four times the geometry of a
    /// default one.
    ///
    /// Where nothing declares a grid, nothing changes: a server's quantized
    /// mesh has vertices of its own and keeps the convention it was
    /// authored under.
    #[test]
    fn a_tile_is_priced_at_the_grid_its_source_lays() {
        let convention = |level| level_geometric_error(level, WGS84_A, 2);
        let plain = TerrainTree::new(cwt_layer());
        for level in 0..=2 {
            let got = plain.tile_error(TileCoord::new(level, 0, 0));
            assert!(
                (got - convention(level)).abs() < 1e-12,
                "level {level}: {got} against {}",
                convention(level)
            );
        }
        let at = |steps: usize, level: u32| {
            TerrainTree::new(cwt_layer())
                .with_grid(Arc::new(Grid(steps + 1)))
                .tile_error(TileCoord::new(level, 0, 0))
        };
        // 152 steps against the convention's 65: the error is the ratio of
        // the two, and no tile moved.
        let dense = at(152, 2);
        assert!(
            (dense * 152.0 / 65.0 - convention(2)).abs() < 1e-9,
            "{dense}"
        );
        // And the point of it: 152 steps at a level put a vertex exactly
        // where 76 steps one level deeper would, so the two are the same
        // error — which is why refining the denser one is buying detail it
        // already has.
        assert!((at(152, 1) - at(76, 2)).abs() < 1e-12);
        // The default declaration is 76, not the convention's 65: a source
        // that says nothing about its grid keeps the convention, one that
        // declares the default is priced slightly finer, as it is.
        assert!(at(76, 2) < convention(2));
    }

    /// **The division stops a few levels past the data the source
    /// declares**, not at whatever depth the imagery reaches.
    ///
    /// Past the data a tile's surface is its ancestor's cut up, and no more
    /// accurate for being smaller. Screen-space error will not stop there —
    /// an upsampled tile's error halves like any other — so the division
    /// does. Not *at* the data, because a tile carries imagery a few levels
    /// finer than its own and those levels still buy a sharper picture; a
    /// host that drapes nothing says nought and gets the data exactly.
    ///
    /// And every child still exists down to that bound, which is what keeps
    /// a mosaic's coverage boundary from punching black strips through the
    /// globe.
    #[test]
    fn division_stops_a_few_levels_past_the_data_the_source_declares() {
        // The fixture declares data to level 4.
        let deepest = 4;
        let kids =
            |t: &TerrainTree, level: u32| t.children(TileId::from_terrain(level, 0, 0)).len();
        let tree = TerrainTree::new(cwt_layer()).with_max_level(14);
        for level in 0..deepest + REACH_PAST_DATA {
            assert_eq!(kids(&tree, level), 4, "level {level} still divides");
        }
        assert_eq!(
            kids(&tree, deepest + REACH_PAST_DATA),
            0,
            "and stops {REACH_PAST_DATA} levels past the data, not at 14"
        );
        let strict = TerrainTree::new(cwt_layer())
            .with_max_level(14)
            .with_reach_past_data(0);
        assert_eq!(kids(&strict, deepest - 1), 4);
        assert_eq!(kids(&strict, deepest), 0, "nought: the data exactly");
        // Imagery shallower than the terrain's data keeps its own bound.
        assert_eq!(kids(&TerrainTree::new(cwt_layer()).with_max_level(3), 3), 0);
    }

    /// **Past the data the error goes on halving, from the real spacing.**
    ///
    /// It has to: screen-space error refines while a tile is too coarse, so
    /// an error that stood still past the data would refine for ever, to
    /// whatever bounds the division. The stopping belongs to the division
    /// ([`TerrainTree::children`]), the pricing to this.
    #[test]
    fn past_the_data_the_error_keeps_halving_from_the_declared_grid() {
        let deepest = 4;
        let grid = TerrainTree::new(cwt_layer())
            .with_max_level(14)
            .with_grid(Arc::new(Grid(153)));
        let at_data = grid.tile_error(TileCoord::new(deepest, 0, 0));
        for past in 1..=6 {
            let want = at_data / f64::from(1u32 << past);
            let got = grid.tile_error(TileCoord::new(deepest + past, 0, 0));
            assert!((got - want).abs() < 1e-12, "{past} past: {got} / {want}");
        }
        // And the anchor is the grid's, not the convention's: 152 steps
        // where the convention assumes 64, so every level of this source is
        // priced at 65/152 of what it used to be.
        let plain = TerrainTree::new(cwt_layer()).with_max_level(14);
        for level in [deepest, deepest + 3] {
            let ratio = grid.tile_error(TileCoord::new(level, 0, 0))
                / plain.tile_error(TileCoord::new(level, 0, 0));
            assert!(
                (ratio - 65.0 / 152.0).abs() < 1e-9,
                "level {level}: {ratio}"
            );
        }
    }

    #[test]
    fn children_are_four_and_available() {
        let tree = TerrainTree::new(cwt_layer());
        let root = TileId::from_terrain(0, 0, 0);
        let kids = tree.children(root);
        assert_eq!(kids.len(), 4);
        for k in &kids {
            let (l, _, _) = k.terrain_coord();
            assert_eq!(l, 1);
        }
    }

    /// Division carries on past the data, and stops where it is told to.
    ///
    /// Past the data a tile is built from its parent's surface, which is what
    /// keeps a coverage boundary from punching holes — the children a boundary
    /// leaves without data still exist and are still drawn.
    ///
    /// How far it carries on is bounded twice. Dividing past the terrain is
    /// only worth doing while the *imagery* draped on the smaller tiles can
    /// still get sharper, so one bound is the imagery's maximum, which
    /// `tuile-planetary` sets from the provider it was handed; picking a
    /// number here instead is how the ground once stopped sharpening several
    /// levels short of what the photography actually had. The other is
    /// [`REACH_PAST_DATA`] levels past the data the source declares, because
    /// a drape reaches no further than that over its tile and every level
    /// beyond is smaller tiles with an identical picture.
    #[test]
    fn division_runs_past_the_data_and_stops_where_it_is_told() {
        // The fixture declares data to level 4, so this one stops at 7 —
        // three levels past it — rather than at the 9 it is given.
        let tree = TerrainTree::new(cwt_layer()).with_max_level(9);
        assert_eq!(
            tree.children(TileId::from_terrain(4, 20, 12)).len(),
            4,
            "the deepest tile with data divides"
        );
        assert_eq!(
            tree.children(TileId::from_terrain(6, 80, 48)).len(),
            4,
            "two levels past the data, still dividing"
        );
        assert!(
            tree.children(TileId::from_terrain(7, 160, 96)).is_empty(),
            "and stops three past it, a drape reaching no further"
        );
        // Where the imagery stops first, that is the bound.
        let shallow = TerrainTree::new(deep_layer()).with_max_level(9);
        assert_eq!(shallow.children(TileId::from_terrain(8, 320, 192)).len(), 4);
        assert!(shallow
            .children(TileId::from_terrain(9, 640, 384))
            .is_empty());
    }

    /// But a tile that straddles a coverage boundary still divides into **all
    /// four** children — the ones without data are built from its own surface.
    ///
    /// Handing back only the children that exist is what punched black strips
    /// through the globe: refinement is REPLACE, so they took over and released
    /// their parent, leaving the rest of its ground drawn by nothing.
    #[test]
    fn a_coverage_boundary_still_divides_into_four() {
        let tree = TerrainTree::new(layer_with_a_coverage_boundary());
        let straddling = TileId::from_terrain(1, 1, 0);

        let with_data = TileCoord::new(1, 1, 0)
            .children()
            .into_iter()
            .filter(|c| tree.available(*c))
            .count();
        assert_eq!(with_data, 2, "the fixture must straddle the boundary");
        assert_eq!(
            tree.children(straddling).len(),
            4,
            "a quadtree node has four children, whatever the coverage says"
        );
    }

    #[test]
    fn unavailable_children_are_still_children() {
        // A layer where level 1 only has x in 0..1 available.
        let layer = LayerJson::from_slice(
            br#"{ "format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"],"maxzoom":2,
                  "available":[
                    [{"startX":0,"startY":0,"endX":1,"endY":0}],
                    [{"startX":0,"startY":0,"endX":0,"endY":1}]
                  ]}"#,
        )
        .expect("layer");
        let tree = TerrainTree::new(layer);

        // Two of the four have data. All four are in the tree: the two without
        // are built from their parent's surface when they load.
        assert_eq!(tree.children(TileId::from_terrain(0, 0, 0)).len(), 4);
        let with_data = TileCoord::new(0, 0, 0)
            .children()
            .into_iter()
            .filter(|c| tree.available(*c))
            .count();
        assert_eq!(with_data, 2, "only the x = 0 children have data");
    }

    #[test]
    fn geometric_error_decreases_with_depth_and_obb_contains_the_tile() {
        use tuile_core::geo::{geodetic_to_ecef, Geodetic};

        let tree = TerrainTree::new(cwt_layer());
        let p0 = tree.properties(TileId::from_terrain(0, 0, 0));
        let p1 = tree.properties(TileId::from_terrain(1, 0, 0));
        assert!(p0.geometric_error > p1.geometric_error);
        assert_eq!(p0.refine, Refine::Replace);
        assert!(p0.has_content);

        // The right invariant is *containment*, at every level: the tile's
        // surface points must sit inside its OBB (a coarse level-0 hemisphere
        // legitimately has its center deep inside the Earth — see geo tests).
        for id in [
            TileId::from_terrain(0, 0, 0),
            TileId::from_terrain(10, 540, 380),
        ] {
            let (level, x, y) = id.terrain_coord();
            let rect = tree.scheme().tile_rect(TileCoord::new(level, x, y));
            let props = tree.properties(id);
            for i in 0..=3 {
                for j in 0..=3 {
                    let g = Geodetic {
                        lon: rect.west + (rect.east - rect.west) * i as f64 / 3.0,
                        lat: rect.south + (rect.north - rect.south) * j as f64 / 3.0,
                        height: 0.0,
                    };
                    let d = props.bounding_volume.distance_to_point(geodetic_to_ecef(g));
                    assert!(d < 2.0, "level {level}: surface point outside OBB by {d} m");
                }
            }
        }
    }

    /// How many tiles one traversal of the globe visits from an eye at
    /// `lat` (radians), `lon` (degrees) and `height` (metres), looking almost
    /// straight down with the interactive configuration, an empty residency
    /// and a 1920x1080 view.
    ///
    /// Run on its own thread and waited for with a deadline, so that a
    /// traversal which does not come back fails the test instead of hanging
    /// the suite. The orphaned thread dies with the test binary.
    fn visited_from(lat: f64, lon_deg: f64, height: f64) -> u32 {
        use tuile_core::geo::{geodetic_to_ecef, Geodetic};
        use tuile_core::traversal::{traverse, Config, ResidentSet, TraversalOutput, ViewState};

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let tree = TerrainTree::new(cwt_layer());
            let lon = lon_deg.to_radians();
            let eye = geodetic_to_ecef(Geodetic { lon, lat, height });
            let up = eye.normalize();
            // The local north at the eye, then pitched 88 degrees below the
            // horizon: almost the nadir, heading north.
            let east = glam::DVec3::new(-lon.sin(), lon.cos(), 0.0);
            let north = up.cross(east).normalize();
            let pitch = 88f64.to_radians();
            let forward = north * pitch.cos() - up * pitch.sin();
            let view = ViewState::perspective(
                eye,
                forward.normalize(),
                up,
                glam::dvec2(1920.0, 1080.0),
                60f64.to_radians(),
            );
            let mut out = TraversalOutput::default();
            traverse(
                &tree,
                &ResidentSet::default(),
                &[view],
                &Config::interactive_globe(),
                Default::default(),
                &Default::default(),
                &Default::default(),
                &mut out,
            );
            let _ = tx.send(out.stats.visited);
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the traversal did not come back in 10 s: nothing bounds it")
    }

    /// Where the predictor's clamp put an eye (`lat = pi/2 - 1e-9`, 100 m up):
    /// the 2^(l+1) tiles of every level's polar row meet at the pole, are all
    /// at distance ~0, and all refine to the deepest level - about 1e8 tiles
    /// and 20 GB. A traversal is bounded in nodes, whatever the view.
    #[test]
    fn a_traversal_from_the_pole_at_ground_level_is_bounded() {
        let visited = visited_from(std::f64::consts::FRAC_PI_2 - 1e-9, 0.7912, 100.0);
        let bound = tuile_core::traversal::Config::interactive_globe().max_visits;
        assert!(
            bound <= 500_000,
            "the interactive bound ({bound}) is not a bound"
        );
        assert!(visited <= bound, "visited {visited} tiles, bound {bound}");
    }

    /// The same view anywhere else is the ordinary case, and stays far below
    /// the bound: only the pole explodes.
    #[test]
    fn a_traversal_at_an_ordinary_latitude_is_small() {
        let visited = visited_from(42.8108_f64.to_radians(), 0.7912, 100.0);
        eprintln!("ordinary visited {visited}");
        assert!(visited < 50_000, "visited {visited} tiles");
    }

    /// And the pole seen from far away is ordinary too.
    #[test]
    fn a_traversal_from_the_pole_at_altitude_is_small() {
        let visited = visited_from(std::f64::consts::FRAC_PI_2 - 1e-9, 0.7912, 565_000.0);
        eprintln!("pole 565 km visited {visited}");
        assert!(visited < 50_000, "visited {visited} tiles");
    }

    /// The vertical slack of a tile's test sphere, metres: the ground's
    /// relief round the test view (the Landes, under 100 m) that a sphere
    /// about the tile's ground centre does not know.
    const TEST_RELIEF_M: f64 = 60.0;

    /// A camera over the Landes, 44.8947 N, 0.5212 W, heading 20°, 1600x900:
    /// how far below the horizon it looks and its vertical field, degrees,
    /// and how high it is, metres.
    #[derive(Clone, Copy)]
    struct Shot {
        pitch_deg: f64,
        fovy_deg: f64,
        height_m: f64,
    }

    /// The view of the measure (Laurent, 2026-11-28): 50° below the
    /// horizon, a 45° field.
    const TILTED: Shot = Shot {
        pitch_deg: 50.0,
        fovy_deg: 45.0,
        height_m: 801.0,
    };

    /// The view whose bottom arrived late (2026-12-04): 17° below the
    /// horizon, a 35° field — the bottom of the screen near, the top on the
    /// horizon.
    const LOW: Shot = Shot {
        pitch_deg: 17.0,
        fovy_deg: 35.0,
        height_m: 801.0,
    };

    impl Shot {
        fn view(self) -> tuile_core::traversal::ViewState {
            use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};
            let g = Geodetic {
                lon: (-0.5212f64).to_radians(),
                lat: 44.8947f64.to_radians(),
                height: 0.0,
            };
            let enu = enu_frame(g);
            let (east, north, up) = (enu.col(0), enu.col(1), enu.col(2));
            let (heading, pitch) = (20f64.to_radians(), self.pitch_deg.to_radians());
            let horizontal = north * heading.cos() + east * heading.sin();
            let forward = horizontal * pitch.cos() - up * pitch.sin();
            let cam_up = horizontal * pitch.sin() + up * pitch.cos();
            tuile_core::traversal::ViewState::perspective(
                geodetic_to_ecef(g) + up * self.height_m,
                forward,
                cam_up,
                glam::dvec2(1600.0, 900.0),
                self.fovy_deg.to_radians(),
            )
        }

        /// The ground the shot sees, a grid of `(n + 1)²` of its pixels cast
        /// down to 50 m (the Landes' height): each with its height on the
        /// screen, -1 at the bottom to 1 at the top, and its (longitude,
        /// latitude), radians.
        fn ground(self, n: u32) -> Vec<(f64, (f64, f64))> {
            use tuile_core::geo::{ecef_to_geodetic, Geodetic};
            let view = self.view();
            let (eye, fwd) = (view.position(), view.direction());
            let right = fwd.cross(eye.normalize()).normalize();
            let up = right.cross(fwd);
            let tan_y = (self.fovy_deg.to_radians() / 2.0).tan();
            let tan_x = tan_y * 1600.0 / 900.0;
            let half = f64::from(n) / 2.0;
            let mut seen = Vec::new();
            for i in 0..=n {
                for j in 0..=n {
                    let (u, v) = (f64::from(i) / half - 1.0, f64::from(j) / half - 1.0);
                    let ray = (fwd + right * (u * tan_x) + up * (v * tan_y)).normalize();
                    let height = |t: f64| ecef_to_geodetic(eye + ray * t).height;
                    if height(50_000.0) > 50.0 {
                        continue; // sky
                    }
                    let (mut a, mut b) = (0.0, 50_000.0);
                    for _ in 0..80 {
                        let m = 0.5 * (a + b);
                        if height(m) > 50.0 {
                            a = m;
                        } else {
                            b = m;
                        }
                    }
                    let Geodetic { lon, lat, .. } = ecef_to_geodetic(eye + ray * b);
                    seen.push((v, (lon, lat)));
                }
            }
            seen
        }
    }

    fn tilted_view() -> tuile_core::traversal::ViewState {
        TILTED.view()
    }

    /// Whether terrain tile `id` can touch `view`'s culling frustum: a
    /// sphere about its ground centre, its half diagonal plus
    /// [`TEST_RELIEF_M`] in radius. Outside it is outside by more than its
    /// own size and the ground's relief.
    fn touches(tree: &TerrainTree, view: &tuile_core::traversal::ViewState, id: TileId) -> bool {
        use tuile_core::geo::{geodetic_to_ecef, Geodetic};
        use tuile_core::math::{BoundingVolume, Sphere};
        let (level, x, y) = id.terrain_coord();
        let r = tree.scheme().tile_rect(TileCoord::new(level, x, y));
        let at = |lon, lat| {
            geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: 0.0,
            })
        };
        let centre = at((r.west + r.east) / 2.0, (r.south + r.north) / 2.0);
        let half = (at(r.west, r.south) - at(r.east, r.north))
            .length()
            .max((at(r.west, r.north) - at(r.east, r.south)).length())
            / 2.0;
        BoundingVolume::Sphere(Sphere {
            center: centre,
            radius: half + TEST_RELIEF_M,
        })
        .intersects_frustum(view.frustum())
    }

    /// The tile of `level` under the test view's eye.
    fn under_the_eye(level: u32) -> TileCoord {
        let (lon, lat) = ((-0.5212f64).to_radians(), 44.8947f64.to_radians());
        let s = GeographicTilingScheme::default();
        let x =
            ((lon + std::f64::consts::PI) / std::f64::consts::TAU * s.tiles_x(level) as f64) as u64;
        let y = ((lat + std::f64::consts::FRAC_PI_2) / std::f64::consts::PI
            * s.tiles_y(level) as f64) as u64;
        TileCoord::new(level, x, y)
    }

    /// One pass of the interactive traversal from `shot` over `resident`:
    /// what it selects, and what it asks for.
    fn pass(
        tree: &dyn TileTree,
        resident: &tuile_core::traversal::ResidentSet,
        shot: Shot,
    ) -> tuile_core::traversal::TraversalOutput {
        use tuile_core::traversal::{traverse, Config, TraversalOutput};
        let mut out = TraversalOutput::default();
        traverse(
            tree,
            resident,
            &[shot.view()],
            &Config::interactive_globe(),
            Default::default(),
            &Default::default(),
            &Default::default(),
            &mut out,
        );
        out
    }

    /// `selected` by level: (selected, outside the test view's field).
    fn by_level(
        tree: &TerrainTree,
        selected: &[TileId],
    ) -> std::collections::BTreeMap<u32, (u32, u32)> {
        let view = tilted_view();
        let mut by_level = std::collections::BTreeMap::new();
        for &id in selected {
            let e: &mut (u32, u32) = by_level.entry(id.terrain_coord().0).or_default();
            e.0 += 1;
            e.1 += u32::from(!touches(tree, &view, id));
        }
        by_level
    }

    /// The ground the test view sees, a grid of its pixels cast down to 50 m
    /// (the Landes' height): (longitude, latitude), radians.
    fn ground_seen() -> Vec<(f64, f64)> {
        TILTED.ground(16).into_iter().map(|(_, p)| p).collect()
    }

    /// Whether terrain tile `id` holds the ground point `(lon, lat)`.
    fn holds(tree: &TerrainTree, id: TileId, (lon, lat): (f64, f64)) -> bool {
        let (l, x, y) = id.terrain_coord();
        let r = tree.scheme().tile_rect(TileCoord::new(l, x, y));
        r.west <= lon && lon < r.east && r.south <= lat && lat < r.north
    }

    /// The ground the test view sees ([`ground_seen`]), each point found in
    /// exactly one selected tile: no black ground in the field, and no
    /// ground drawn twice.
    fn assert_the_field_is_covered(tree: &TerrainTree, selected: &[TileId]) {
        let seen = ground_seen();
        for &p in &seen {
            let n = selected.iter().filter(|&&t| holds(tree, t, p)).count();
            assert_eq!(n, 1, "ground {p:?}: in {n} selected tiles");
        }
        assert!(
            seen.len() > 200,
            "the test view sees the ground ({} rays)",
            seen.len()
        );
    }

    /// What the ground under the test view really spans at `level`, as a
    /// decoded header would say: the Pyrenees and Spain in a level-5 tile,
    /// the Landes' forest from level 10, a few tens of metres from 13.
    fn landes_range(level: u32) -> (f32, f32) {
        match level {
            0..=6 => (-100.0, 3400.0),
            7..=9 => (-20.0, 800.0),
            10..=12 => (0.0, 150.0),
            _ => (20.0, 80.0),
        }
    }

    /// Every tile loaded so far, by tile.
    type Loaded = std::collections::BTreeSet<TileId>;

    /// What a session from the test view settles on, from nothing loaded:
    /// round after round, every tile asked for lands (decoded, its range
    /// recorded, resident), `preloads` whether the speculative asks too —
    /// and every tile the pass refined past on a guess
    /// (`TraversalOutput::unsettled`), as a batch waits for them — until a
    /// pass selects only resident tiles and asks for nothing but preloads.
    /// The tree, the settled selection, and every tile loaded on the way.
    fn settle(heights: bool, preloads: bool) -> (TerrainTree, Vec<TileId>, Loaded) {
        let (tree, selected, loaded, _) =
            descend(heights, preloads, TILTED, false, &mut |_, _, _, _| {});
        (tree, selected, loaded)
    }

    /// What a pass is shown at each round: its round, the tree, its output,
    /// and what had landed before it.
    type Each<'a> =
        dyn FnMut(u32, &TerrainTree, &tuile_core::traversal::TraversalOutput, &Loaded) + 'a;

    /// The traversal as it was before a guess could decide: a tile whose
    /// children's volumes wait on its own heights has no children until
    /// they land, so the descent comes down one level a round. The measure
    /// the new descent is compared against, never a mode.
    struct Gated<'a>(&'a TerrainTree);

    impl TileTree for Gated<'_> {
        fn roots(&self) -> Vec<TileId> {
            self.0.roots()
        }
        fn children(&self, id: TileId) -> Vec<TileId> {
            if self.0.bounds_children(id) {
                self.0.children(id)
            } else {
                Vec::new()
            }
        }
        fn properties(&self, id: TileId) -> TileProperties {
            self.0.properties(id)
        }
        fn parent(&self, id: TileId) -> Option<TileId> {
            self.0.parent(id)
        }
        fn level(&self, id: TileId) -> u32 {
            self.0.level(id)
        }
        fn occluder(&self) -> Option<tuile_core::math::Occluder> {
            self.0.occluder()
        }
        fn revision(&self) -> Option<u64> {
            self.0.revision()
        }
        fn prior_properties(&self, id: TileId) -> TileProperties {
            self.0.prior_properties(id)
        }
        fn bounds_children(&self, id: TileId) -> bool {
            self.0.bounds_children(id)
        }
        fn volume_guess(&self, id: TileId) -> Option<f64> {
            self.0.volume_guess(id)
        }
    }

    /// [`settle`] from `shot`, the old traversal when `gated` ([`Gated`]),
    /// showing `each` every pass, and returning, besides, the round it
    /// settled at: how many rounds of loads it took.
    fn descend(
        heights: bool,
        preloads: bool,
        shot: Shot,
        gated: bool,
        each: &mut Each<'_>,
    ) -> (TerrainTree, Vec<TileId>, Loaded, u32) {
        use tuile_core::traversal::{PriorityGroup, ResidentSet};
        let h = Arc::new(TerrainHeights::new(GeographicTilingScheme::default()));
        let tree = if heights {
            TerrainTree::new(deep_layer()).with_heights(Arc::clone(&h))
        } else {
            TerrainTree::new(deep_layer())
        };
        let mut resident = ResidentSet::default();
        let mut loaded = Loaded::new();
        for round in 0..64 {
            let out = if gated {
                pass(&Gated(&tree), &resident, shot)
            } else {
                pass(&tree, &resident, shot)
            };
            each(round, &tree, &out, &loaded);
            let asked: Loaded = out
                .requests
                .iter()
                .filter(|r| preloads || r.group != PriorityGroup::Preload)
                .map(|r| r.tile)
                .chain(out.unsettled.iter().copied())
                .filter(|t| !loaded.contains(t))
                .collect();
            if asked.is_empty()
                && out
                    .requests
                    .iter()
                    .all(|r| r.group == PriorityGroup::Preload)
            {
                let selected = out.selected.iter().map(|s| s.0).collect();
                eprintln!("settled after {round} rounds of loads");
                return (tree, selected, loaded, round);
            }
            for t in asked {
                let (l, x, y) = t.terrain_coord();
                let (lo, hi) = landes_range(l);
                h.record_range(TileCoord::new(l, x, y), lo, hi);
                resident.insert(t);
                loaded.insert(t);
            }
        }
        panic!("the session did not settle in 64 rounds");
    }

    /// The deepest level among `tiles`.
    fn deepest(tiles: impl IntoIterator<Item = TileId>) -> u32 {
        tiles
            .into_iter()
            .map(|t| t.terrain_coord().0)
            .max()
            .unwrap_or(0)
    }

    /// Over ground nothing has been loaded for, the descent is not a round
    /// a level.
    ///
    /// The traversal used to refine past a tile only once its own mesh had
    /// landed (its children's volumes are made of its heights), so ground
    /// never seen came down one level per round of loads: 18 rounds to
    /// settle this view, the first asking for nothing finer than a root.
    /// A tile whose volume is a guess now refines wherever its least error
    /// is too coarse (`TileTree::volume_guess`): the first pass, with
    /// nothing loaded, asks for tiles ten levels and more down, and the
    /// session settles within [`ROUNDS_TO_SETTLE`].
    ///
    /// In rounds of loads, each landing everything asked at once: not in
    /// seconds, and not with a budget ordering what lands first.
    #[test]
    fn never_seen_ground_is_asked_at_its_level_at_once() {
        use tuile_core::traversal::PriorityGroup;
        let mut first = 0;
        let (_, selected, _, rounds) =
            descend(true, false, TILTED, false, &mut |round, _, out, _| {
                if round == 0 {
                    first = deepest(
                        out.requests
                            .iter()
                            .filter(|r| r.group != PriorityGroup::Preload)
                            .map(|r| r.tile),
                    );
                }
            });
        let settled = deepest(selected.iter().copied());
        eprintln!("first pass asks level {first}; settled at level {settled} in {rounds} rounds");
        assert!(first >= 10, "the first pass asks level {first}");
        assert!(
            rounds <= ROUNDS_TO_SETTLE,
            "{rounds} rounds to come down {settled} levels"
        );
    }

    /// The rounds of loads a view takes to settle from nothing loaded, at
    /// most, whatever the number of levels it comes down: the first from
    /// the global range to within a few levels of the need (where the
    /// error at the depth plus ten kilometres falls under the threshold),
    /// the next from a deep ancestor's own range, thin against the depth,
    /// to the need or a level short of it, the last on exact volumes. It
    /// grows only where the guess is as thick as the depth — an eye a few
    /// tens of metres over steep relief — and then with the logarithm of
    /// their ratio, not with the levels.
    const ROUNDS_TO_SETTLE: u32 = 5;

    /// The descent takes the same rounds from 4 km as from 801 m, though it
    /// comes down more levels from 801 m — where the old traversal took a
    /// round more for each level more. Prints the table, shown on a pass too.
    #[test]
    fn the_rounds_to_settle_do_not_grow_with_the_levels() {
        let high = Shot {
            height_m: 4000.0,
            ..TILTED
        };
        let mut table = Vec::new();
        for shot in [high, TILTED] {
            let (_, kept, _, before) = descend(true, false, shot, true, &mut |_, _, _, _| {});
            let (_, _, _, after) = descend(true, false, shot, false, &mut |_, _, _, _| {});
            table.push((shot.height_m, deepest(kept), before, after));
        }
        eprintln!("| eye height (m) | deepest level | rounds before | rounds after |");
        eprintln!("|---|---|---|---|");
        for (height, levels, before, after) in &table {
            eprintln!("| {height} | {levels} | {before} | {after} |");
        }
        let (higher, lower) = (table[0], table[1]);
        assert!(
            lower.1 > higher.1,
            "801 m comes down more levels: {table:?}"
        );
        assert!(
            lower.2 > higher.2,
            "the old descent took a round a level: {table:?}"
        );
        for (height, levels, _, after) in &table {
            assert!(
                *after <= ROUNDS_TO_SETTLE,
                "{after} rounds to come down {levels} levels from {height} m"
            );
        }
        // The values the pull request quotes: before, one round a level and
        // one more to settle; after, two or three rounds at either height.
        assert_eq!(
            table,
            [(4000.0, 14, 15, 2), (801.0, 17, 18, 3)],
            "the measured descent"
        );
    }

    /// While the ground comes down, nothing the view sees is bare: from the
    /// second pass on (the first has nothing loaded at all), every point of
    /// the field lies in one tile the pass chose, and that tile or one of
    /// its ancestors has landed to stand in for it.
    ///
    /// Covers the traversal's side: the stand-in is the nearest landed
    /// ancestor, which is what the graphics budget draws in a session. Does
    /// not cover the budget's drawing itself, nor its stencil.
    #[test]
    fn coverage_never_drops_while_the_ground_comes_down() {
        let seen = ground_seen();
        descend(
            true,
            false,
            TILTED,
            false,
            &mut |round, tree, out, loaded| {
                if round == 0 {
                    return;
                }
                for &p in &seen {
                    let chosen: Vec<TileId> = out
                        .chosen
                        .iter()
                        .copied()
                        .filter(|&t| holds(tree, t, p))
                        .collect();
                    assert_eq!(
                        chosen.len(),
                        1,
                        "round {round}, ground {p:?}: chosen {chosen:?}"
                    );
                    let mut at = Some(chosen[0]);
                    let mut stood = false;
                    while let Some(t) = at {
                        if loaded.contains(&t) {
                            stood = true;
                            break;
                        }
                        at = tree.parent(t);
                    }
                    assert!(
                        stood,
                        "round {round}, ground {p:?}: nothing landed under {chosen:?}"
                    );
                }
            },
        );
    }

    /// For each ground point of `shot` (81 of them), from nothing loaded,
    /// the old traversal when `gated`: the level the settled selection
    /// draws it at, and the round of loads after which a pass first draws
    /// it at that level (itself, or the nearest landed ancestor standing in
    /// for the tile chosen there); and the settled selection.
    fn rounds_to_level(shot: Shot, gated: bool) -> (Vec<(f64, u32, u32)>, Vec<TileId>) {
        let ground = shot.ground(8);
        let mut drawn: Vec<Vec<u32>> = vec![Vec::new(); ground.len()];
        let (tree, selected, _, rounds) =
            descend(true, false, shot, gated, &mut |_, tree, out, loaded| {
                for (k, &(_, p)) in ground.iter().enumerate() {
                    let mut at = out.chosen.iter().copied().find(|&t| holds(tree, t, p));
                    let mut level = 0;
                    while let Some(t) = at {
                        if loaded.contains(&t) {
                            level = t.terrain_coord().0;
                            break;
                        }
                        at = tree.parent(t);
                    }
                    drawn[k].push(level);
                }
            });
        let points = ground
            .iter()
            .zip(&drawn)
            .map(|(&(v, p), levels)| {
                let need = selected
                    .iter()
                    .copied()
                    .find(|&t| holds(&tree, t, p))
                    .map_or(0, |t| t.terrain_coord().0);
                let first = levels
                    .iter()
                    .position(|&l| l >= need)
                    .map_or(rounds, |r| r as u32);
                (v, need, first)
            })
            .collect();
        (points, selected)
    }

    /// The screen's thirds, bottom first, as the measure splits them.
    const THIRDS: [(&str, f64, f64); 3] = [
        ("bottom", -1.0, -1.0 / 3.0),
        ("middle", -1.0 / 3.0, 1.0 / 3.0),
        ("top", 1.0 / 3.0, 1.0),
    ];

    /// Of the points in one third: the mean level needed, the mean and the
    /// most rounds to reach it.
    fn third_of(points: &[(f64, u32, u32)], (_, low, high): (&str, f64, f64)) -> (f64, f64, u32) {
        let inside: Vec<_> = points
            .iter()
            .filter(|p| low <= p.0 && (p.0 < high || high >= 1.0))
            .collect();
        let n = inside.len().max(1) as f64;
        (
            inside.iter().map(|p| f64::from(p.1)).sum::<f64>() / n,
            inside.iter().map(|p| f64::from(p.2)).sum::<f64>() / n,
            inside.iter().map(|p| p.2).max().unwrap_or(0),
        )
    }

    /// The bottom of the screen no longer arrives late.
    ///
    /// A view 17° below the horizon with a 35° field, 801 m and 4 km up: the bottom
    /// of the screen is ground a kilometre or two away, the top is ground
    /// near the horizon, and the bottom needs levels the top does not. When
    /// a tile was refined past only once its own heights had landed, every
    /// level was one more round of loads, so the bottom third came down
    /// rounds after the top. Now a guess refines wherever it already
    /// decides, and the rounds a row takes do not grow with the levels it
    /// comes down.
    ///
    /// Measured in rounds of loads, each landing everything asked at once,
    /// the old traversal ([`Gated`]) beside the new on the same tree. The
    /// table is printed, and CI shows it on a pass (`.config/nextest.toml`). What it does not measure: the
    /// budget's queue, which in a session decides how long a round takes
    /// and in which order a round's loads land — that is the simulator's.
    #[test]
    fn the_bottom_of_the_screen_comes_down_with_the_top() {
        eprintln!(
            "| eye (m) | third | levels needed (mean) | rounds before (mean / most) \
             | rounds after (mean / most) |"
        );
        eprintln!("|---|---|---|---|---|");
        // Tenths, as printed.
        let tenths = |x: f64| (x * 10.0).round() as i64;
        let mut rows = Vec::new();
        for height_m in [801.0, 4000.0] {
            let shot = Shot { height_m, ..LOW };
            let (before, kept_before) = rounds_to_level(shot, true);
            let (after, kept_after) = rounds_to_level(shot, false);
            assert_eq!(
                kept_before, kept_after,
                "{height_m} m: the settled selection is the one the old traversal settled on"
            );
            let mut most = [[0u32; 3]; 2];
            for (k, third) in THIRDS.iter().enumerate() {
                let (need, mean_b, most_b) = third_of(&before, *third);
                let (_, mean_a, most_a) = third_of(&after, *third);
                most[0][k] = most_b;
                most[1][k] = most_a;
                rows.push((
                    height_m as u32,
                    third.0,
                    tenths(need),
                    tenths(mean_b),
                    most_b,
                    tenths(mean_a),
                    most_a,
                ));
                eprintln!(
                    "| {height_m} | {} | {need:.1} | {mean_b:.1} / {most_b} \
                     | {mean_a:.1} / {most_a} |",
                    third.0
                );
            }
            let ([b_bottom, _, b_top], [a_bottom, _, a_top]) = (most[0], most[1]);
            assert!(
                b_bottom > b_top,
                "{height_m} m: the measure sees the bottom arrive late before: {most:?}"
            );
            let worst = |m: [u32; 3]| m.into_iter().max().unwrap_or(0);
            assert!(
                worst(most[1]) <= ROUNDS_TO_SETTLE,
                "{height_m} m: after, every row within the bound: {most:?}"
            );
            assert!(
                i64::from(a_bottom) - i64::from(a_top) < i64::from(b_bottom) - i64::from(b_top),
                "{height_m} m: the bottom no longer lags the top as it did: {most:?}"
            );
        }
        // The values the pull request quotes, in tenths where they are means:
        // eye, third, levels needed, rounds before (mean, most), rounds after
        // (mean, most).
        assert_eq!(
            rows,
            [
                (801, "bottom", 160, 170, 17, 21, 3),
                (801, "middle", 151, 161, 17, 21, 3),
                (801, "top", 135, 145, 15, 20, 2),
                (4000, "bottom", 137, 147, 15, 20, 2),
                (4000, "middle", 127, 137, 14, 17, 2),
                (4000, "top", 119, 129, 13, 19, 2),
            ],
            "the measured thirds"
        );
    }

    /// The poses ahead are not held at what has landed either: with only the
    /// roots' heights known, the walk of what the camera can reach lists
    /// ground many levels below them.
    #[test]
    fn what_the_camera_can_reach_runs_past_what_has_landed() {
        let heights = Arc::new(TerrainHeights::new(GeographicTilingScheme::default()));
        let tree = TerrainTree::new(deep_layer()).with_heights(Arc::clone(&heights));
        for root in tree.roots() {
            let (l, x, y) = root.terrain_coord();
            let (lo, hi) = landes_range(l);
            heights.record_range(TileCoord::new(l, x, y), lo, hi);
        }
        let (tiles, cut) = tuile_core::pose::within_reach(
            &tree,
            &tilted_view(),
            2.0,
            0.0,
            None,
            tuile_core::traversal::DEFAULT_MAX_VISITS,
            &|_| Some(ABSOLUTE_MAX_LEVEL),
        );
        assert!(!cut);
        let reached = deepest(tiles);
        assert!(reached >= 8, "reached level {reached} only");
    }

    /// The traversal selects only what touches the field of view.
    ///
    /// A camera 801 m up looking 50 deg below the horizon sees ground from
    /// some 250 m ahead; the ground under and behind it is not on screen.
    /// Measured in the viewer (2026-11-28): 1196 of 1480 drawn terrain
    /// meshes were outside this view's frustum, a disc round the eye, every
    /// tile at levels 20 and 21. The cause was each tile's volume spanning
    /// the global -1000..9000 m: the eye inside the column over the ground
    /// beneath it priced that ground at distance zero, and columns behind the
    /// eye crossed every frustum plane ([`TerrainTree::height_range`]).
    /// Without the decoded ranges the settled selection is 1078 tiles, 784
    /// of them outside the field.
    ///
    /// Covers the settled selection of one still view. Does not cover the
    /// passes before it: until the ancestry under the eye has landed, a
    /// coarse range that reaches the eye's height still refines the ground
    /// under it (each round is printed).
    #[test]
    fn a_tilted_view_selects_nothing_outside_its_field() {
        for preloads in [false, true] {
            let (tree, selected, loaded) = settle(true, preloads);
            let levels = by_level(&tree, &selected);
            let outside: u32 = levels.values().map(|e| e.1).sum();
            eprintln!(
                "ranges, preloads {preloads}: selected {} outside {outside}, loaded {}; {levels:?}",
                selected.len(),
                loaded.len()
            );
            assert_eq!(outside, 0, "selected outside the field: {levels:?}");
            assert_the_field_is_covered(&tree, &selected);
        }
    }

    /// The settled selection is the same whatever else has landed: the
    /// speculative loads (preloads) record ranges the session did not wait
    /// for, and change nothing. What a bake's lookahead needs.
    #[test]
    fn the_settled_selection_does_not_depend_on_what_else_landed() {
        let (_, without, _) = settle(true, false);
        let (_, with, _) = settle(true, true);
        assert_eq!(without, with);
    }

    /// The same session without the decoded ranges: what the viewer drew.
    /// Not a requirement, the measure the ones above are against.
    #[test]
    fn without_the_ranges_the_settled_selection_reaches_behind_the_eye() {
        let (tree, selected, loaded) = settle(false, false);
        let levels = by_level(&tree, &selected);
        let outside: u32 = levels.values().map(|e| e.1).sum();
        eprintln!(
            "global range: selected {} outside {outside}, loaded {}; {levels:?}",
            selected.len(),
            loaded.len()
        );
        assert!(outside > 0);
        assert_the_field_is_covered(&tree, &selected);
    }

    /// A tile's volume spans its parent's decoded range, widened, never past
    /// the global range, and that is final; before its parent is decoded, a
    /// guess made of its nearest decoded ancestor's, which holds the final
    /// one and says how thick it is; the global range, a guess, before
    /// anything above it is decoded, and final for a root. Its children's
    /// volumes are final once its own range is decoded, and the revision
    /// moves when a range lands.
    #[test]
    fn a_tiles_volume_spans_its_parents_decoded_range() {
        let heights = Arc::new(TerrainHeights::new(GeographicTilingScheme::default()));
        let tree = TerrainTree::new(cwt_layer()).with_heights(Arc::clone(&heights));
        let error = |level| level_geometric_error(level, WGS84_A, 2);
        let c = under_the_eye(16);
        let parent = under_the_eye(15);
        assert_eq!(parent, TileCoord::new(15, c.x / 2, c.y / 2));
        assert_eq!(tree.height_range(c), (-1000.0, 9000.0));
        assert_eq!(tree.volume_guess(TerrainTree::id(c)), Some(10_000.0));
        assert!(!tree.bounds_children(TerrainTree::id(parent)));
        // An ancestor three levels up lands: the guess is made of it.
        heights.record_range(under_the_eye(12), 0.0, 150.0);
        let wide = error(12) + (ERRORS_ALLOWED + 1.0) * error(15) + RELIEF_FLOOR_M;
        let guess = tree.height_range(c);
        assert_eq!(guess, (0.0 - wide, 150.0 + wide));
        let thickness = tree.volume_guess(TerrainTree::id(c)).expect("a guess");
        assert!((thickness - (guess.1 - guess.0)).abs() < 1e-9);
        let r0 = tree.revision();
        heights.record_range(parent, 10.0, 90.0);
        assert_ne!(tree.revision(), r0);
        assert!(tree.bounds_children(TerrainTree::id(parent)));
        assert_eq!(tree.volume_guess(TerrainTree::id(c)), None);
        let slack = ERRORS_ALLOWED * error(15) + RELIEF_FLOOR_M;
        assert_eq!(tree.height_range(c), (10.0 - slack, 90.0 + slack));
        // The guess held the range kept.
        assert!(guess.0 <= 10.0 - slack && 90.0 + slack <= guess.1);
        // Its own range, decoded, does not move its volume.
        heights.record_range(c, 20.0, 40.0);
        assert_eq!(tree.height_range(c), (10.0 - slack, 90.0 + slack));
        heights.record_range(under_the_eye(1), -500.0, 8800.0);
        assert_eq!(tree.height_range(under_the_eye(2)), (-1000.0, 9000.0));
        assert_eq!(
            tree.height_range(TileCoord::new(0, 0, 0)),
            (-1000.0, 9000.0)
        );
        // Without heights, every volume is the global range, for good.
        let plain = TerrainTree::new(cwt_layer());
        assert!(plain.bounds_children(TerrainTree::id(parent)));
        assert_eq!(plain.volume_guess(TerrainTree::id(c)), None);
        assert_eq!(plain.height_range(c), (-1000.0, 9000.0));
    }

    /// The case `ERRORS_ALLOWED` was set for: a level-14 tile not decoded
    /// yet whose ground stands 73 m above its decoded level-13 parent's
    /// range, the parent's error being 9.4 m. Looked at from the side, level
    /// with that ground, through a field so narrow it sees nothing 6 m above
    /// or below it, the tile's volume is still in the frustum: the tile is
    /// not culled while its ground is on screen. A volume widened by twice
    /// the error, as before, is not.
    #[test]
    fn a_tile_climbing_out_of_its_ancestors_range_is_not_culled() {
        use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};
        let heights = Arc::new(TerrainHeights::new(GeographicTilingScheme::default()));
        let tree = TerrainTree::new(cwt_layer()).with_heights(Arc::clone(&heights));
        let error = |level| level_geometric_error(level, WGS84_A, 2);
        assert!((error(13) - 9.4).abs() < 0.05, "{}", error(13));
        let parent = under_the_eye(13);
        let c = TileCoord::new(14, parent.x * 2, parent.y * 2);
        heights.record_range(parent, 0.0, 100.0);
        assert!(tree.bounds_children(TerrainTree::id(parent)));
        // Its ground, 73 m above the parent's range, at its centre.
        let rect = tree.scheme().tile_rect(c);
        let centre = Geodetic {
            lon: (rect.west + rect.east) / 2.0,
            lat: (rect.south + rect.north) / 2.0,
            height: 173.0,
        };
        let ground = geodetic_to_ecef(centre);
        let enu = enu_frame(centre);
        let (east, up) = (enu.col(0), enu.col(2));
        // Two kilometres east of it, level with it, looking west at it
        // through a fifth of a degree: at the tile's far side, 2.5 km off,
        // the culling field (the screen's and `CULL_MARGIN`) is 5.3 m high
        // either way.
        let view = tuile_core::traversal::ViewState::perspective(
            ground + east * 2_000.0,
            -east,
            up,
            glam::dvec2(1600.0, 900.0),
            0.2f64.to_radians(),
        );
        let volume = tree.properties(TerrainTree::id(c)).bounding_volume;
        assert!(
            volume.intersects_frustum(view.frustum()),
            "the tile under its ground on screen was culled: {:?}",
            tree.height_range(c)
        );
        // The allowance before, twice the error: the same ground culled.
        let before = 2.0 * error(13) + RELIEF_FLOOR_M;
        let narrow = tree.properties_over(c, (0.0 - before, 100.0 + before));
        assert!(!narrow.bounding_volume.intersects_frustum(view.frustum()));
        // And a host that states that allowance gets that volume, and that
        // culling: the value is the host's, the law the engine's.
        let stated = TerrainTree::new(cwt_layer())
            .with_heights(Arc::clone(&heights))
            .with_errors_allowed(2.0);
        assert_eq!(
            stated.height_range(c),
            (0.0 - before, 100.0 + before),
            "the stated allowance widens the parent's range by it"
        );
        let volume = stated.properties(TerrainTree::id(c)).bounding_volume;
        assert!(!volume.intersects_frustum(view.frustum()));
    }
}
