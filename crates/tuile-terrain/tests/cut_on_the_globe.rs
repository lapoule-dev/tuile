// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A cut tile's surface never falls under the surface the grid it was cut
//! from states.** The cut measures a point's error as its distance from the
//! *plane* of the heights around it (`tuile_simplify::Errors::of`,
//! `furthest_from_plane`), in the grid's own two dimensions. Nothing in that
//! measure knows the tile will be laid on a sphere.
//!
//! Over ground of one height — water, a plain, a flat survey — every such
//! error is nought, so the tolerance is met by a single pair of triangles
//! and the interior is collapsed to them. Those triangles would be a
//! **chord**: their vertices on the ellipsoid and everything between them
//! under it, by `s² / 8R` for a span of `s`. The grid they replaced cut
//! under by the same formula over one step, which is 64² or 256² times less
//! — which is why nobody met this before the cut.
//!
//! What that chord costs, against the geometric error each level states
//! (76 steps, the default):
//!
//! | level | tile side | chord under the globe | the level's own error |
//! |---|---|---|---|
//! | 3 | 2 505 km | 122 949 m | 8 239 m |
//! | 5 | 626 km | 7 684 m | 2 060 m |
//! | 7 | 157 km | 480 m | 515 m |
//! | 10 | 19.6 km | 7.5 m | 64 m |
//! | 13 | 2.4 km | 0.12 m | 8.05 m |
//!
//! A camera looking at the horizon draws exactly the coarsest of those
//! levels there, and ground that has sunk kilometres lets a ray that should
//! have struck it pass out to space: a band of sky under the limb.
//!
//! # The promise this file holds, and the one it replaces
//!
//! It held that the sinking stayed **within the level's own geometric
//! error**, and it passed while the globe had a hole in it, for two reasons
//! that are each enough on their own.
//!
//! - A geometric error is a **selection** quantity, a proxy for sample
//!   spacing (`R·2π·0.25 / (65·root_tiles_x)`), and no licence for a
//!   surface to hang that far below the body. At level 0 it allows 77 km.
//!   Worse, it halves from level to level while the sag it would license
//!   quarters, so "within its own error" can never bind at the levels where
//!   the sag is measured in kilometres.
//! - The figure it measured was not a distance from the globe at all. It
//!   took each triangle's middle against the mean of its own corners'
//!   heights — which is the chord's sag whatever height the triangle is
//!   drawn at. Lift the whole mesh a hundred kilometres clear of the body
//!   and that number does not move.
//!
//! What is held here instead is the invariant a baker can check on the CPU,
//! with no camera and no GPU: **no sample of the grid stands above the
//! surface the cut lays over it.** It is measured where it means something —
//! along the vertical at each sample, against the facet drawn over that
//! sample — and over ground of one height it comes out at nought, at every
//! level, because the facets are laid as supporting planes
//! (`tuile_simplify::Grid::support`) and not as chords.
//!
//! # The other side of a supporting plane, and the bound on it
//!
//! A plane that never sinks under a curved body stands **over** it instead,
//! by the same `s²/8R`. Laid as a supporting plane and nothing else, the
//! root's facets stood 61 km over the globe and swallowed a camera at
//! 5 500 m whole: the eye was inside the ground, saw the back of it, and
//! the picture went black. One rigid facet a thousand kilometres across
//! holds a hole at the limb and ground overhead at the same time, and the
//! sign of its departure means opposite things at the two places.
//!
//! So the bulge is bounded too, by the one yardstick a baker has that is
//! neither a camera nor a level: the grid's own sampling
//! (`tuile_simplify::WidestFacet`). A facet spanning at most *k* cells
//! departs from the body by at most what *k* cells of the grid can sag, and
//! this file holds that figure as well as the sinking. **It is a net and
//! not a proof** — at two cells the root stands 3 837 m over the globe,
//! which is under a camera at 5 500 m and over one at 500 m.

use glam::DVec3;
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic, WGS84_A};
use tuile_terrain::tiling::{GeographicTilingScheme, TileCoord};
use tuile_terrain::{
    decode, GeoRect, HeightfieldSource, Heights, Pass, Simplification, WidestFacet,
};

/// Ground of one height over the whole globe, which every error of the cut
/// reads as nought — so the cut collapses the interior to the two triangles
/// that sink furthest, and the body's curvature is the only thing left to
/// measure.
struct Flat;

impl Heights for Flat {
    fn height(&self, _: f64, _: f64) -> f64 {
        0.0
    }
    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(-180.0, -85.0, 180.0, 85.0)
    }
}

/// Relief of one long swell, a kilometre from trough to crest over a
/// quarter turn of the globe: ground a plane states badly enough for the cut
/// to keep vertices, so the facets measured are not all the two coarsest.
///
/// It goes flat at the poles, where a whole row of the grid is one place of
/// the body and relief that varied along it would stand the cap up into a
/// spike whatever the cut did — a thing of the tiling, measured nowhere
/// here.
struct Swell;

impl Heights for Swell {
    fn height(&self, lon: f64, lat: f64) -> f64 {
        let (lon, lat) = (lon.to_radians(), lat.to_radians());
        500.0 * libm::sin(lon * 4.0) * libm::cos(lat * 4.0) * libm::cos(lat) * libm::cos(lat)
    }
    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(-180.0, -85.0, 180.0, 85.0)
    }
}

/// How far the grid's own surface stands **above** the surface the cut laid
/// over it, in metres, at the worst sample of tile `c`; how far it stands
/// below, which is the bulge the lift costs; and how many triangles the cut
/// kept, which is what the lift costs in geometry.
///
/// Measured along the vertical at each sample of the grid: where that
/// vertical meets the plane of the facet drawn over the sample, against the
/// height the sample itself was given. A positive figure is ground a ray
/// flies over.
fn against_the_grid<H: Heights>(source: &HeightfieldSource<H>, c: TileCoord) -> (f64, f64, usize) {
    let tile = source.relief(c, None).expect("a tile of the relief");
    let mesh = decode(&tile.bytes).expect("decodes");
    let n = source.sampled_per_side(c.level) as i64;
    let steps = (n - 1) as f64;
    let (low, high) = (
        f64::from(mesh.header.min_height),
        f64::from(mesh.header.max_height),
    );
    // A vertex's place in the grid, and the height it was drawn at.
    let grid_place = |k: usize| {
        (
            (mesh.u[k] * steps).round() as i64,
            (mesh.v[k] * steps).round() as i64,
        )
    };
    // A vertex is drawn at the place of the sample it is a point of, and at
    // the height the mesh decodes to. Read the place from the grid and not
    // from the mesh's own `u` and `v`: those are quantized over the tile,
    // which at the second level is a step of 150 m sideways — noise of its
    // own, nothing to do with where a facet is laid.
    let drawn_at = |k: usize| -> DVec3 {
        let (i, j) = grid_place(k);
        let (lon, lat, _) = tile.sample(i as usize, j as usize);
        geodetic_to_ecef(Geodetic {
            lon: lon.to_radians(),
            lat: lat.to_radians(),
            height: low + mesh.height[k] * (high - low),
        })
    };
    let (mut above, mut below) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    let (triangles, _) = mesh.indices.as_chunks::<3>();
    for t in triangles {
        let corners = t.map(|k| grid_place(k as usize));
        let points = t.map(|k| drawn_at(k as usize));
        let (e1, e2) = (points[1] - points[0], points[2] - points[0]);
        let normal = e1.cross(e2);
        // A facet two of whose corners are the same place on the body has
        // no plane to speak of: the fan of slivers that the geographic
        // tiling's polar row makes of every tile, cut or whole, which draws
        // nothing and which no lift moves.
        if normal.length() <= 1e-9 * e1.length() * e2.length() {
            continue;
        }
        // Every sample the facet covers, found over its box in the grid.
        let (lo_x, hi_x) = box_of(corners, 0);
        let (lo_y, hi_y) = box_of(corners, 1);
        for j in lo_y..=hi_y {
            for i in lo_x..=hi_x {
                if !covers(corners, (i, j)) {
                    continue;
                }
                let (lon, lat, height) = tile.sample(i as usize, j as usize);
                let place = Geodetic {
                    lon: lon.to_radians(),
                    lat: lat.to_radians(),
                    height: 0.0,
                };
                // Where the vertical at the sample meets the facet's plane,
                // as a height above the body: the ground really drawn there.
                let (base, up) = (geodetic_to_ecef(place), enu_frame(place).z_axis);
                let slope = up.dot(normal);
                if slope.abs() < 1e-9 {
                    continue;
                }
                let laid = (points[0] - base).dot(normal) / slope;
                above = above.max(height - laid);
                below = below.max(laid - height);
            }
        }
    }
    assert!(above.is_finite(), "{c:?}: no sample measured");
    (above, below, mesh.indices.len() / 3)
}

/// The least and greatest of three grid places along axis `axis`.
fn box_of(corners: [(i64, i64); 3], axis: usize) -> (i64, i64) {
    let at = |p: (i64, i64)| if axis == 0 { p.0 } else { p.1 };
    let (a, b, c) = (at(corners[0]), at(corners[1]), at(corners[2]));
    (a.min(b).min(c), a.max(b).max(c))
}

/// Whether the grid place `p` is inside the facet, its sides included. A
/// sample on a shared side is measured against both facets, which is what a
/// promise about every sample asks for.
fn covers(corners: [(i64, i64); 3], p: (i64, i64)) -> bool {
    let side = |a: (i64, i64), b: (i64, i64)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    let (u, v, w) = (
        side(corners[0], corners[1]),
        side(corners[1], corners[2]),
        side(corners[2], corners[0]),
    );
    (u >= 0 && v >= 0 && w >= 0) || (u <= 0 && v <= 0 && w <= 0)
}

/// A tile of `level` over the Atlantic, where flat ground is no fiction.
fn tile(level: u32) -> TileCoord {
    let s = GeographicTilingScheme::default();
    let lon = (-30.0f64).to_radians();
    let lat = 40.0f64.to_radians();
    let x = ((lon + std::f64::consts::PI) / (2.0 * std::f64::consts::PI) * s.tiles_x(level) as f64)
        as u64;
    let y = ((std::f64::consts::FRAC_PI_2 - lat) / std::f64::consts::PI * s.tiles_y(level) as f64)
        as u64;
    TileCoord::new(level, x, y)
}

/// A source that declares how finely it is sampled, which is what makes the
/// cut read a closing grid and simplify it at all; without a declaration the
/// grid is taken whole and nothing here is exercised.
fn source<H: Heights>(heights: H, pass: Pass) -> HeightfieldSource<H> {
    HeightfieldSource {
        tile_steps: tuile_core::tile_steps::TileSteps::new(76, Vec::new(), Some(0.5))
            .expect("a declaration"),
        simplify: Simplification {
            pass,
            ..Simplification::default()
        },
        ..HeightfieldSource::new(heights, 18)
    }
}

/// **No sample of the grid stands above the ground the cut lays over it**,
/// over ground of one height, at any level — so no ray that should strike
/// the globe flies over it.
///
/// Ground of one height is the case that has nothing else in it: the cut
/// has no relief to state and no error of its own, so every metre measured
/// here is the body's curvature and nothing else. Before the facets were
/// laid as supporting planes this came out at 70 611 m at the root.
#[test]
fn no_sample_stands_above_cut_ground() {
    nothing_stands_above_the_cut(Flat, Pass::Exact, 0.0);
}

/// The same promise of the faster pass ([`Pass::Fast`]).
#[test]
fn no_sample_stands_above_fast_cut_ground() {
    nothing_stands_above_the_cut(Flat, Pass::Fast, 0.0);
}

/// **Over relief, what the cut lays short of the grid is the relief's own
/// business and no longer the body's**: within the relief's crest-to-trough
/// range at every level, where the body alone sank the root sixty-one
/// kilometres.
///
/// The strict promise above is not the promise over relief, and saying so
/// is the point of this test. A facet states ground to a tolerance, and a
/// tolerance is two-sided: a crest of the grid may stand over a facet by as
/// much as the cut's own error there, and that is what the selection
/// already assumed when it chose the tile. What may not happen — what did
/// happen — is the body's curvature adding to it, which is a quantity no
/// tolerance licenses and which grows four times faster than a tolerance
/// shrinks.
#[test]
fn over_relief_only_the_relief_stands_above_the_cut() {
    nothing_stands_above_the_cut(Swell, Pass::Exact, SWELL_RANGE_M);
}

/// The swell's crest-to-trough range, metres.
const SWELL_RANGE_M: f64 = 1000.0;

fn nothing_stands_above_the_cut<H: Heights>(heights: H, pass: Pass, relief_m: f64) {
    let source = source(heights, pass);
    let mut over = Vec::new();
    let mut bulging = Vec::new();
    let widest = match Simplification::default().widest_facet {
        WidestFacet::Cells(cells) => cells,
        // Unbounded, there is no figure to hold the bulge to: the cut may
        // take a facet to the whole tile and the body's curvature with it.
        WidestFacet::Whole => u32::MAX,
    };
    for level in 0..14 {
        let c = tile(level);
        let (above, below, triangles) = against_the_grid(&source, c);
        let tile = source.relief(c, None).expect("a tile");
        // How far the cut is allowed to stand **over** the body: the sag of
        // the longest side a facet may have, which is `WIDEST` cells of
        // this tile's grid along its diagonal. Half again, because a chord
        // on an ellipsoid whose radius varies by 21 km from equator to pole
        // sags a little more than the sphere formula says, and because the
        // polar fan is levelled to its row's worst rather than left to
        // stand up as a spike.
        let rect = GeographicTilingScheme::default().tile_rect(c);
        let steps = (source.sampled_per_side(level) - 1) as f64;
        let cell = WGS84_A * rect.width().max(rect.height()) / steps;
        let span = f64::from(widest) * cell * std::f64::consts::SQRT_2;
        let bulge_allowed = 1.5 * span * span / (8.0 * WGS84_A) + relief_m + 1e-3;
        // What the measure is not asked to see through. A height is kept in
        // fifteen bits of the tile's own range and a lift is rounded up
        // into them, so half a step of that is the most the storage can
        // take back, and a millimetre is the arithmetic's own noise over a
        // body measured in thousands of kilometres. Then the relief itself,
        // which a facet states to a tolerance and may stand over.
        let allowed = (f64::from(tile.range.1 - tile.range.0) / 65534.0).max(1e-3) + relief_m;
        println!(
            "level {level:2}: the grid stands {above:10.2} m above the cut \
             ground ({allowed:.3} m is allowed), the cut bulges \
             {below:10.2} m over it ({bulge_allowed:.2} m is allowed), and \
             it kept {triangles} triangles"
        );
        if above > allowed {
            over.push((level, above, allowed));
        }
        if below > bulge_allowed {
            bulging.push((level, below, bulge_allowed));
        }
    }
    assert!(
        over.is_empty(),
        "levels whose cut ground is laid under the grid it was cut from \
         (level, metres the grid stands above it, metres allowed): {over:?}"
    );
    assert!(
        bulging.is_empty(),
        "levels whose cut ground stands further over the body than {widest} \
         cells of their own grid can sag (level, metres it bulges, metres \
         allowed): {bulging:?}"
    );
}
