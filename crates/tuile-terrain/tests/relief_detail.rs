// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a fine relief costs and how far each level lies from the ground, on
//! an alpine ridge and a town made up at a metre a sample.
//!
//! The three choices these figures settle are the raster bake's defaults:
//! how many vertices a side, whether a layer states another geometric error
//! than the convention's, and over what distance a slope is taken. Each test
//! prints what it measures (`--nocapture`).
//!
//! Not covered: a real survey. The ridge is noise folded over a crest; how
//! much rougher real rock is, only real rock says.

use tuile_core::budget::cost::mesh_cost;
use tuile_core::content::VERTEX_STRIDE;
use tuile_core::geo::WGS84_A;
use tuile_terrain::{
    decode, level_geometric_error, AvailabilityRange, HeightfieldSource, ReliefTile, TileCoord,
};

use super::reliefs;

/// The deepest level at 39 vertices a side: about a metre between two, the
/// survey's own detail. At 77 the level above holds the same.
const DEEPEST: u32 = 19;

fn source(relief: fn(f64, f64) -> f64, vertices: usize) -> HeightfieldSource<tuile_terrain::Grid> {
    let deepest = if vertices > 50 { DEEPEST - 1 } else { DEEPEST };
    HeightfieldSource {
        tile_steps: tuile_core::tile_steps::TileSteps::uniform(vertices as u32 - 1),
        ..HeightfieldSource::new(reliefs::surveyed(relief), deepest)
    }
}

/// The tiles of `level` inside the survey, away from its border.
fn tiles(level: u32) -> impl Iterator<Item = TileCoord> {
    let r = AvailabilityRange::within(reliefs::footprint(), level).expect("tiles inside");
    (r.start_y..=r.end_y)
        .flat_map(move |y| (r.start_x..=r.end_x).map(move |x| TileCoord::new(level, x, y)))
}

/// How far `level` lies from the deepest one: the 95th hundredth and the
/// greatest, as multiples of the error the convention states.
fn off(source: &HeightfieldSource<tuile_terrain::Grid>, level: u32) -> (f64, f64) {
    let mut all: Vec<f64> = tiles(level)
        .filter_map(|c| source.relief(c, None))
        .flat_map(|t: ReliefTile| source.departures(&t, 16))
        .collect();
    all.sort_by(f64::total_cmp);
    let stated = level_geometric_error(level, WGS84_A, 2);
    let at = |q: usize| all[(all.len() - 1) * q / 100] / stated;
    (at(95), at(100))
}

/// A tile at 77 vertices a side weighs close to four of 39, and holds no
/// more than the level below at 39: vertices and levels are the same detail
/// bought twice over.
#[test]
fn vertices_a_side_weigh_as_their_square_and_buy_one_level() {
    let bytes = |n: u64| {
        mesh_cost(n * n, VERTEX_STRIDE, (n - 1) * (n - 1) * 6, true)
            .gpu
            .0 as f64
    };
    let ratio = bytes(77) / bytes(39);
    println!("77 a side: {ratio:.2} times the bytes of 39");
    assert!((3.6..4.1).contains(&ratio), "{ratio}");

    let (coarse, fine) = (source(reliefs::alpine, 77), source(reliefs::alpine, 39));
    for level in [16, 17] {
        let metres = |s, l| off(s, l).0 * level_geometric_error(l, WGS84_A, 2);
        let (at_77, at_39) = (metres(&coarse, level), metres(&fine, level + 1));
        println!(
            "level {level} at 77: {at_77:.2} m; level {} at 39: {at_39:.2} m",
            level + 1
        );
        assert!((0.85..1.15).contains(&(at_77 / at_39)), "{at_77} {at_39}");
    }
}

/// On a ridge the convention's error is the ground's within a factor of
/// two and a half for 95 % of it, at 39 a side, and about right at 77; the
/// worst point is several times off. In a town the worst point is ten times
/// off and more, whatever the level: a wall is as tall at every level, so an
/// error stated by the worst point would never fall and the whole pyramid
/// would be loaded down to its floor.
#[test]
fn the_stated_error_holds_most_of_a_ridge_and_never_a_town_s_walls() {
    let (ridge_39, ridge_77) = (source(reliefs::alpine, 39), source(reliefs::alpine, 77));
    let town = source(reliefs::town, 39);
    for level in [16, 17] {
        let ((p39, m39), (p77, m77)) = (off(&ridge_39, level), off(&ridge_77, level));
        let (pt, mt) = off(&town, level);
        println!(
            "level {level}, times the stated error (95 %, worst): ridge at 39 {p39:.1}, {m39:.1}; \
             ridge at 77 {p77:.1}, {m77:.1}; town at 39 {pt:.1}, {mt:.1}"
        );
        assert!((1.3..2.5).contains(&p39), "{p39}");
        assert!((0.6..1.3).contains(&p77), "{p77}");
        assert!((4.0..12.0).contains(&m39), "{m39}");
        assert!(m77 < m39, "{m77} {m39}");
        assert!(mt > 8.0, "{mt}");
    }
}

/// Taken over its own spacing, a level lights rough ground otherwise than
/// the next; taken over twelve metres, the levels closer than that agree to
/// the normals' own rounding.
#[test]
fn slopes_over_one_distance_light_every_level_the_same() {
    let changes = |reach: f64, level: u32| {
        let source = HeightfieldSource {
            normal_reach_m: reach,
            ..source(reliefs::alpine, 39)
        };
        // The vertices a tile shares with its south-west child: every other
        // one of the child's.
        let normal = |c: TileCoord| {
            let mesh = decode(&source.relief(c, None).expect("whole").bytes).expect("decodes");
            let normals = mesh.normals.clone().expect("normals");
            move |u: f64, v: f64| {
                let k = (0..mesh.vertex_count())
                    .find(|&k| (mesh.u[k] - u).abs() < 1e-3 && (mesh.v[k] - v).abs() < 1e-3)
                    .expect("a vertex there");
                glam::Vec3::from_array(normals[k])
            }
        };
        let coarse = tiles(level).nth(3).expect("a tile");
        let (above, below) = (normal(coarse), normal(coarse.children()[0]));
        let mut degrees = Vec::new();
        for j in 0..=9u32 {
            for i in 0..=9u32 {
                let (u, v) = (f64::from(i) / 19.0, f64::from(j) / 19.0);
                let cos = above(u, v).dot(below(2.0 * u, 2.0 * v)).clamp(-1.0, 1.0);
                degrees.push(f64::from(cos.acos().to_degrees()));
            }
        }
        degrees.iter().sum::<f64>() / degrees.len() as f64
    };
    for level in [16, 17, 18] {
        let (own, one) = (changes(0.0, level), changes(12.0, level));
        println!(
            "level {level} to the next: {own:.1} degrees over its spacing, {one:.2} over 12 m"
        );
        assert!(own > 3.0, "{own}");
        assert!(one < 1.0, "{one}");
    }
}

/// Two neighbours light the edge they share alike: a slope over twelve
/// metres is the place's, not the tile's.
#[test]
fn neighbours_agree_on_the_normals_of_their_shared_edge() {
    let source = HeightfieldSource {
        normal_reach_m: 12.0,
        ..source(reliefs::alpine, 39)
    };
    let west = tiles(17).nth(1).expect("a tile");
    let east = TileCoord::new(17, west.x + 1, west.y);
    let edge = |c: TileCoord, u: f64| {
        let mesh = decode(&source.relief(c, None).expect("whole").bytes).expect("decodes");
        let normals = mesh.normals.expect("normals");
        let mut on: Vec<(f64, [f32; 3])> = (0..mesh.u.len())
            .filter(|&k| mesh.u[k] == u)
            .map(|k| (mesh.v[k], normals[k]))
            .collect();
        on.sort_by(|a, b| a.0.total_cmp(&b.0));
        on
    };
    let (a, b) = (edge(west, 1.0), edge(east, 0.0));
    // The grid the source samples at, not the 39 it declares: a tile meant
    // to be cut is read at the next 2^k + 1, and its border is kept whole,
    // so every one of those points is on the edge of both tiles.
    let n = tuile_terrain::sampled_vertices_per_side(&source.tile_steps, 17, &source.simplify);
    assert_eq!(a.len(), n);
    assert_eq!(a, b);
}

/// A hole reaches the tiles that need it, and no other.
#[test]
fn a_tile_that_needs_a_hole_is_not_made_and_its_neighbour_is() {
    let level = 17;
    let range = AvailabilityRange::within(reliefs::footprint(), level).expect("tiles");
    let holed = TileCoord::new(level, range.start_x + 2, range.start_y + 2);
    let scheme = tuile_terrain::GeographicTilingScheme::default();
    let (lon, lat) = scheme.tile_rect(holed).center();
    struct Holed(tuile_terrain::Grid, f64, f64);
    impl tuile_terrain::Heights for Holed {
        fn height(&self, lon: f64, lat: f64) -> f64 {
            if (lon - self.1).abs() < 1e-4 && (lat - self.2).abs() < 1e-4 {
                return f64::NAN;
            }
            self.0.height(lon, lat)
        }
        fn footprint(&self) -> tuile_terrain::GeoRect {
            self.0.footprint()
        }
    }
    let heights = Holed(
        reliefs::surveyed(reliefs::alpine),
        lon.to_degrees(),
        lat.to_degrees(),
    );
    let source = HeightfieldSource::new(heights, 17);
    for y in range.start_y + 1..=range.start_y + 3 {
        for x in range.start_x + 1..=range.start_x + 3 {
            let c = TileCoord::new(level, x, y);
            assert_eq!(source.relief(c, None).is_some(), c != holed, "{c:?}");
        }
    }
}

/// The header spans the ground beneath the tile, and the mesh still says
/// each vertex's height.
#[test]
fn a_header_spans_the_ground_beneath_and_moves_no_vertex() {
    let source = source(reliefs::alpine, 39);
    let c = tiles(17).next().expect("a tile");
    let own = source.relief(c, None).expect("whole");
    let beneath = (own.range.0 + 1.0, own.range.1 + 60.0);
    let spanning = source.relief(c, Some(beneath)).expect("whole");
    assert_eq!(spanning.range, (own.range.0, beneath.1));
    let (a, b) = (
        decode(&own.bytes).expect("a"),
        decode(&spanning.bytes).expect("b"),
    );
    assert_eq!(b.header.max_height, beneath.1);
    let height = |m: &tuile_terrain::QuantizedMesh, k: usize| {
        let (lo, hi) = (
            f64::from(m.header.min_height),
            f64::from(m.header.max_height),
        );
        lo + m.height[k] * (hi - lo)
    };
    let quantum = f64::from(spanning.range.1 - spanning.range.0) / 32767.0;
    for k in 0..a.vertex_count() {
        assert!((height(&a, k) - height(&b, k)).abs() <= quantum, "{k}");
    }
}

/// **A tile of relief stands no higher than the ground it was read from.**
/// A needle of relief was seen standing over the top of a mount laid with
/// a survey's heights, far above anything in the served data — which was
/// checked and holds no outlier and no no-data value. So a tile is built
/// here over a made-up town, whose 5 to 18 m buildings give the same
/// abrupt steps a rock face does, and every vertex of it is put against
/// the grid it came from.
///
/// Both halves are checked, because they fail differently: the header's
/// stated range, which a decoder stretches every height over, and the
/// heights themselves. A header that overstates its range lifts nothing —
/// but a vertex over the grid's own greatest height is a needle.
#[test]
fn no_vertex_of_a_tile_stands_over_the_ground_it_was_read_from() {
    let source = source(reliefs::town, 39);
    let mut worst: Option<(TileCoord, f64, f64)> = None;
    for c in tiles(17).take(8) {
        let tile = source.relief(c, None).expect("a tile of the town");
        let mesh = decode(&tile.bytes).expect("decodes");
        let (low, high) = (
            f64::from(mesh.header.min_height),
            f64::from(mesh.header.max_height),
        );
        let top = mesh
            .height
            .iter()
            .fold(f64::NEG_INFINITY, |a, &h| a.max(low + h * (high - low)));
        // The town's buildings reach 18 m over ground that rises by 2 %
        // across the footprint; nothing in it passes 200 m.
        let over = top - f64::from(tile.range.1);
        if worst.is_none_or(|(_, w, _)| over > w) {
            worst = Some((c, over, top));
        }
    }
    let (c, over, top) = worst.expect("a tile");
    println!(
        "the highest vertex of a tile of the town stands {over:+.3} m over the \
         range that tile states, at {top:.2} m ({c:?})"
    );
    // A tenth of a millimetre: the height is stored in sixteen bits over
    // the tile's range, so a vertex lands on the range's top, never over it.
    assert!(
        over < 1.0e-4,
        "a vertex of {c:?} stands {over} m over the {:.2} m its tile states: a needle",
        top - over
    );
}
