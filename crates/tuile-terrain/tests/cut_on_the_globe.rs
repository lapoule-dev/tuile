// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A cut tile's surface stays on the globe.** The cut measures a point's
//! error as its distance from the *plane* of the heights around it
//! (`tuile_simplify::Errors::of`, `furthest_from_plane`), in the grid's own
//! two dimensions. Nothing in that measure knows the tile will be laid on a
//! sphere.
//!
//! Over ground of one height — water, a plain, a flat survey — every such
//! error is nought, so the tolerance is met by a single pair of triangles
//! and the interior is collapsed to them. Those triangles are a **chord**:
//! their vertices sit on the ellipsoid and everything between them cuts
//! under it, by `side² / 8R` for a span of `side`. The grid it replaced cut
//! under by the same formula over one step, which is 64² or 256² times
//! less — which is why nobody met this before the cut.
//!
//! What the chord costs, against the geometric error each level states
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
//! So a tile coarser than about level 7 sinks further under the globe than
//! the error it promises, and at level 3 it does so fifteen times over. A
//! camera looking at the horizon draws exactly those levels there, and
//! ground that has sunk kilometres lets a ray that should have struck it
//! pass out to space: a band of sky under the limb, which the wgpu census
//! counts as ground that did not draw.
//!
//! This file measures the sinking directly, in metres, with no GPU.

use glam::DVec3;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};
use tuile_terrain::tiling::{GeographicTilingScheme, TileCoord};
use tuile_terrain::{decode, GeoRect, HeightfieldSource, Heights, Pass, Simplification};

/// Ground of one height over the whole globe, which every error of the cut
/// reads as nought.
struct Flat;

impl Heights for Flat {
    fn height(&self, _: f64, _: f64) -> f64 {
        0.0
    }
    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(-180.0, -85.0, 180.0, 85.0)
    }
}

/// The furthest any triangle of `c`'s mesh falls under the ground it states,
/// in metres: the height at each triangle's middle, against the height its
/// three corners were given.
fn under_the_ground(source: &HeightfieldSource<Flat>, c: TileCoord) -> f64 {
    let tile = source.relief(c, None).expect("a tile of flat ground");
    let mesh = decode(&tile.bytes).expect("decodes");
    let rect = GeographicTilingScheme::default().tile_rect(c);
    let (low, high) = (
        f64::from(mesh.header.min_height),
        f64::from(mesh.header.max_height),
    );
    let at = |k: usize| -> DVec3 {
        geodetic_to_ecef(Geodetic {
            lon: rect.west + mesh.u[k] * rect.width(),
            lat: rect.south + mesh.v[k] * rect.height(),
            height: low + mesh.height[k] * (high - low),
        })
    };
    let mut worst = 0.0f64;
    let (triangles, _) = mesh.indices.as_chunks::<3>();
    for t in triangles {
        let (a, b, cc) = (at(t[0] as usize), at(t[1] as usize), at(t[2] as usize));
        // The middle of the triangle as it is drawn — a point of the chord —
        // against the height its corners were read at.
        let drawn = ecef_to_geodetic((a + b + cc) / 3.0).height;
        let stated = [t[0], t[1], t[2]]
            .iter()
            .map(|&k| low + mesh.height[k as usize] * (high - low))
            .sum::<f64>()
            / 3.0;
        worst = worst.max(stated - drawn);
    }
    worst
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

/// **No tile of cut ground falls further under the globe than the error it
/// states.** That is what a geometric error is a promise about, and a
/// surface that sinks under the globe by more than its error is ground a
/// ray passes through.
#[test]
fn cut_ground_stays_within_its_error_of_the_globe() {
    holds_to_the_globe(Pass::Exact);
}

/// The same promise of the faster pass ([`Pass::Fast`]).
#[test]
fn fast_cut_ground_stays_within_its_error_of_the_globe() {
    holds_to_the_globe(Pass::Fast);
}

fn holds_to_the_globe(pass: Pass) {
    // A source that declares how finely it is sampled, which is what makes
    // the cut read a closing grid and simplify it at all; without a
    // declaration the grid is taken whole and nothing here is exercised.
    let source = HeightfieldSource {
        tile_steps: tuile_core::tile_steps::TileSteps::new(76, Vec::new(), Some(0.5))
            .expect("a declaration"),
        simplify: Simplification {
            pass,
            ..Simplification::default()
        },
        ..HeightfieldSource::new(Flat, 18)
    };
    let mut over = Vec::new();
    for level in 0..14 {
        let c = tile(level);
        let under = under_the_ground(&source, c);
        let stated = tuile_terrain::level_geometric_error(level, tuile_core::geo::WGS84_A, 2);
        println!(
            "level {level:2}: cut ground falls {under:10.2} m under the globe, \
             against the {stated:9.2} m it states ({:.2} times)",
            under / stated
        );
        if under > stated {
            over.push((level, under, stated));
        }
    }
    assert!(
        over.is_empty(),
        "levels whose cut ground sinks further under the globe than their own \
         error (level, metres under, metres stated): {over:?}"
    );
}
