// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

use std::cell::Cell;

use super::*;

/// A sphere's radius, metres: the test ground's body. The placement asks
/// the ground for every place and vertical, so any body will do.
const R: f64 = 6_371_000.0;

/// A test ground: a sphere, heights from a function, and tiles — rectangles
/// with a generation — whose generations make the stamps. Counts the
/// heights asked.
struct TestGround {
    height: Box<dyn Fn(f64, f64) -> Option<f64>>,
    tiles: Vec<([f64; 4], u64)>,
    version: u64,
    asked: Cell<usize>,
}

impl TestGround {
    fn new(height: impl Fn(f64, f64) -> Option<f64> + 'static) -> Self {
        Self {
            height: Box::new(height),
            tiles: vec![([-4.0, -2.0, 4.0, 2.0], 1)],
            version: 1,
            asked: Cell::new(0),
        }
    }
}

impl DrawnGround for TestGround {
    fn place_of(&self, at: DVec3) -> [f64; 3] {
        let r = at.length();
        [at.y.atan2(at.x), (at.z / r).asin(), r - R]
    }

    fn up_at(&self, lon: f64, lat: f64) -> DVec3 {
        DVec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin())
    }

    fn height_at(&self, lon: f64, lat: f64) -> Option<f64> {
        self.asked.set(self.asked.get() + 1);
        (self.height)(lon, lat)
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn stamp_over(&self, rect: [f64; 4]) -> u64 {
        self.tiles
            .iter()
            .filter(|(r, _)| {
                !(r[0] > rect[2] || r[2] < rect[0] || r[1] > rect[3] || r[3] < rect[1])
            })
            .fold(17, |s, (_, g)| s.wrapping_mul(31).wrapping_add(*g))
    }
}

fn ecef(lon_deg: f64, lat_deg: f64, height: f64) -> DVec3 {
    let (lon, lat) = (lon_deg.to_radians(), lat_deg.to_radians());
    DVec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()) * (R + height)
}

/// A mesh of vertices at the given places (degrees) and stated heights,
/// about an origin at the first of them, each with `reference`.
fn stated(places: &[(f64, f64, f64)], heights: Vec<HeightReference>) -> GroundedMesh {
    let origin = ecef(places[0].0, places[0].1, 0.0);
    let positions = places
        .iter()
        .map(|&(lon, lat, h)| (ecef(lon, lat, h) - origin).as_vec3().to_array())
        .collect::<Vec<_>>();
    let n = positions.len();
    GroundedMesh {
        mesh: OverlayMesh {
            origin_ecef: origin.to_array(),
            positions,
            colors: vec![[1.0; 4]; n],
            indices: Vec::new(),
            ..Default::default()
        },
        heights,
        anchors: Vec::new(),
    }
}

/// Where each vertex of `mesh` is: longitude, latitude (radians), height.
fn placed_at(mesh: &OverlayMesh, ground: &TestGround) -> Vec<[f64; 3]> {
    let origin = DVec3::from_array(mesh.origin_ecef);
    mesh.positions
        .iter()
        .map(|p| ground.place_of(origin + DVec3::from_array(p.map(f64::from))))
        .collect()
}

/// An f32 offset of a few hundred metres is good to a few hundredths of a
/// millimetre; a millimetre is the tolerance on every height here.
const MM: f64 = 1e-3;

/// A slope: 100 m a hundredth of a degree of longitude, eastward.
fn slope(lon: f64, _lat: f64) -> Option<f64> {
    Some(100.0 * lon.to_degrees() / 0.01 + 500.0)
}

fn on_the_ground(places: &[(f64, f64, f64)]) -> GroundedMesh {
    stated(places, vec![HeightReference::Ground; places.len()])
}

const RIBBON: [(f64, f64, f64); 4] = [
    (0.0, 0.0, 10.0),
    (0.003, 0.0, 10.0),
    (0.006, 0.001, 10.0),
    (0.009, 0.001, 10.0),
];

/// Ten metres above the ground is ten metres above the drawn surface at
/// every vertex — before a refinement, and after it on the new surface.
#[test]
fn a_mesh_stated_ten_metres_above_the_ground_stands_ten_metres_above_it() {
    let mut ground = TestGround::new(slope);
    let mut placer = Placer::default();
    placer
        .set("ribbon", vec![on_the_ground(&RIBBON)])
        .expect("whole");
    assert!(placer.place(&ground, None));
    let mesh = placer.meshes().next().expect("placed").clone();
    for [lon, lat, h] in placed_at(&mesh, &ground) {
        let under = slope(lon, lat).expect("known");
        assert!((h - under - 10.0).abs() < MM, "{h} over {under}");
    }
    // The ground refines: a finer tile with a bump of 30 m comes in.
    ground.height = Box::new(|lon, lat| Some(slope(lon, lat)? + 30.0));
    ground.tiles.push(([-0.001, -0.001, 0.001, 0.001], 2));
    ground.version = 2;
    assert!(placer.place(&ground, None), "placed again");
    let after = placer.meshes().next().expect("placed").clone();
    for [lon, lat, h] in placed_at(&after, &ground) {
        let under = slope(lon, lat).expect("known") + 30.0;
        assert!((h - under - 10.0).abs() < MM, "{h} over {under}");
    }
    assert_eq!(
        placer.placement(),
        Placement {
            placed: 1,
            behind: 0,
            waiting: 0
        }
    );
}

/// A vertex on the ellipsoid is drawn where it is stated, and its bits are
/// the stated ones.
#[test]
fn a_vertex_on_the_ellipsoid_is_left_as_stated() {
    let ground = TestGround::new(slope);
    let mesh = stated(&RIBBON, Vec::new());
    assert_eq!(place(&mesh, &ground), Some(mesh.mesh.clone()));
    assert_eq!(ground.asked.get(), 0, "no height asked");
    let mut mixed = on_the_ground(&RIBBON);
    mixed.heights[1] = HeightReference::Ellipsoid;
    let placed = place(&mixed, &ground).expect("placed");
    let [_, _, h] = placed_at(&placed, &ground)[1];
    assert!((h - 10.0).abs() < MM, "{h}");
}

/// A column on one anchor stands level: every vertex moves by the same
/// height, so its top stays flat on a slope, and its foot is on the ground
/// under the anchor.
#[test]
fn a_column_on_an_anchor_stands_level() {
    let ground = TestGround::new(slope);
    let side = 0.0002;
    let mut column = stated(
        &[
            (0.004, 0.0, 0.0),
            (0.004 + side, 0.0, 0.0),
            (0.004, 0.0, 25.0),
            (0.004 + side, 0.0, 25.0),
        ],
        vec![HeightReference::Anchor(0); 4],
    );
    column.anchors = vec![[0.004f64.to_radians(), 0.0]];
    let placed = place(&column, &ground).expect("placed");
    let at = placed_at(&placed, &ground);
    let foot = slope(0.004f64.to_radians(), 0.0).expect("known");
    assert!((at[0][2] - foot).abs() < MM, "{:?}", at[0]);
    // The two tops at the same height, though the ground under them is not.
    assert!((at[2][2] - (foot + 25.0)).abs() < MM, "{:?}", at[2]);
    assert!((at[3][2] - at[2][2]).abs() < 0.01, "{:?}", at[3]);
    let under_second = slope(at[1][0], at[1][1]).expect("known");
    assert!((under_second - foot).abs() > 1.0, "the slope is real");
}

/// A line hung between two supports: its ends at the top of each, on the
/// ground under its anchor, its middle on the straight line between them
/// less the sag it was stated with.
#[test]
fn a_span_hangs_between_its_ends_by_its_stated_sag() {
    let ground = TestGround::new(slope);
    let (top, sag) = (20.0, 4.0);
    let mut line = stated(
        &[(0.0, 0.0, top), (0.005, 0.0, top - sag), (0.01, 0.0, top)],
        vec![
            HeightReference::Anchor(0),
            HeightReference::Span {
                from: 0,
                to: 1,
                at: 0.5,
            },
            HeightReference::Anchor(1),
        ],
    );
    line.anchors = vec![[0.0, 0.0], [0.01f64.to_radians(), 0.0]];
    let placed = place(&line, &ground).expect("placed");
    let at = placed_at(&placed, &ground);
    let a = slope(0.0, 0.0).expect("known");
    let b = slope(0.01f64.to_radians(), 0.0).expect("known");
    assert!((at[0][2] - (a + top)).abs() < MM, "{:?}", at[0]);
    assert!((at[2][2] - (b + top)).abs() < MM, "{:?}", at[2]);
    assert!(
        (at[1][2] - ((a + b) / 2.0 + top - sag)).abs() < MM,
        "{:?}",
        at[1]
    );
}

/// Nothing is asked of the ground while its version stands, nor for a mesh
/// whose ground changed only elsewhere.
#[test]
fn a_mesh_is_placed_again_only_when_the_ground_under_it_changed() {
    let mut ground = TestGround::new(slope);
    let mut placer = Placer::default();
    placer
        .set("ribbon", vec![on_the_ground(&RIBBON)])
        .expect("whole");
    placer.place(&ground, None);
    let first = ground.asked.get();
    assert_eq!(first, RIBBON.len(), "one height a vertex");
    for _ in 0..10 {
        assert!(!placer.place(&ground, None));
    }
    assert_eq!(
        ground.asked.get(),
        first,
        "nothing asked: the version stood"
    );
    // A tile far away changes: the version moves, the stamp over the
    // ribbon does not.
    ground.tiles.push(([1.0, 1.0, 1.1, 1.1], 3));
    ground.version = 3;
    assert!(!placer.place(&ground, None));
    assert_eq!(ground.asked.get(), first, "nothing asked: not under it");
}

/// The placement a mesh had stays drawn until a new one is made whole: on
/// a ground that no longer knows a vertex's height, it is the old one; and
/// a mesh that never had one is counted as waiting, not as nothing.
#[test]
fn the_old_placement_stays_until_the_new_one_is_whole() {
    let mut ground = TestGround::new(slope);
    let mut placer = Placer::default();
    placer
        .set("ribbon", vec![on_the_ground(&RIBBON)])
        .expect("whole");
    placer.place(&ground, None);
    let before = placer.meshes().next().expect("placed").clone();
    // The ground under the last vertex goes.
    let east = RIBBON[3].0.to_radians() - 1e-9;
    ground.height =
        Box::new(move |lon, lat| (lon < east).then(|| slope(lon, lat).expect("known") + 50.0));
    ground.tiles[0].1 = 9;
    ground.version = 4;
    assert!(!placer.place(&ground, None), "nothing new to draw");
    assert_eq!(placer.meshes().next(), Some(&before), "the old placement");
    assert_eq!(placer.placement().behind, 1, "drawn where it stood");
    assert!(!placer.placement().is_exact());
    // A mesh set over unknown ground waits, and says so.
    placer
        .set(
            "far",
            vec![on_the_ground(&[(0.02, 0.0, 1.0), (0.021, 0.0, 1.0)])],
        )
        .expect("whole");
    ground.height = Box::new(|lon, _| (lon < 0.015f64.to_radians()).then_some(0.0));
    ground.version = 5;
    placer.place(&ground, None);
    assert_eq!(
        placer.placement(),
        Placement {
            placed: 1,
            behind: 0,
            waiting: 1
        }
    );
    assert_eq!(placer.meshes().count(), 1);
}

/// With a budget of vertices, a change is placed over several calls, and on
/// every call each mesh is drawn — the old placement or the new.
#[test]
fn a_budgeted_placement_never_drops_a_mesh() {
    let mut ground = TestGround::new(slope);
    let mut placer = Placer::default();
    let meshes: Vec<GroundedMesh> = (0..8)
        .map(|i| {
            let lon = 0.001 * f64::from(i);
            on_the_ground(&[(lon, 0.0, 5.0), (lon + 0.0005, 0.0, 5.0)])
        })
        .collect();
    placer.set("posts", meshes).expect("whole");
    assert!(placer.pending(), "set, not placed");
    while placer.placement().waiting > 0 {
        placer.place(&ground, Some(4));
    }
    assert!(!placer.pending(), "every mesh placed");
    let placed_once: Vec<OverlayMesh> = placer.meshes().cloned().collect();
    ground.height = Box::new(|lon, lat| Some(slope(lon, lat)? - 40.0));
    ground.tiles[0].1 = 2;
    ground.version = 2;
    let mut calls = 0;
    loop {
        calls += 1;
        placer.place(&ground, Some(4));
        assert_eq!(placer.meshes().count(), 8, "call {calls}");
        let placement = placer.placement();
        assert_eq!(placement.placed + placement.behind, 8, "call {calls}");
        let now: Vec<&OverlayMesh> = placer.meshes().collect();
        if now.iter().zip(&placed_once).all(|(a, b)| *a != b) {
            assert!(!placer.pending(), "call {calls}: every mesh placed");
            break;
        }
        assert!(placer.pending(), "call {calls}: meshes left to place");
        assert!(calls < 8, "never finished");
    }
    assert!(calls > 1, "spread over several calls");
    // A placed set at a version that stands leaves nothing to do.
    placer.place(&ground, Some(4));
    assert!(!placer.pending());
    // Clearing placed meshes is pending until a placement says they went.
    placer.clear("posts");
    assert!(placer.pending(), "placed meshes let go");
    assert!(placer.place(&ground, Some(4)));
    assert!(!placer.pending());
    // A layer cleared before it was placed leaves nothing: nothing of it
    // was drawn, so nothing is left to take off.
    placer
        .set("fresh", vec![on_the_ground(&RIBBON)])
        .expect("whole");
    assert!(placer.pending());
    placer.clear("fresh");
    assert!(!placer.pending(), "nothing left to place");
}

/// What is wrong with a grounded mesh is named, and a placer refuses the
/// whole set over it, keeping what the layer had.
#[test]
fn a_faulty_grounded_mesh_is_refused_whole() {
    let good = on_the_ground(&RIBBON);
    assert_eq!(good.fault(), None);
    let mut short = good.clone();
    short.heights.pop();
    assert!(short.fault().is_some());
    let mut past = good.clone();
    past.heights[0] = HeightReference::Anchor(0);
    assert!(past.fault().is_some(), "no anchor");
    let mut span = good.clone();
    span.anchors = vec![[0.0, 0.0], [0.001, 0.0]];
    span.heights[1] = HeightReference::Span {
        from: 0,
        to: 1,
        at: 1.5,
    };
    assert!(span.fault().is_some(), "outside its ends");
    span.heights[1] = HeightReference::Span {
        from: 0,
        to: 2,
        at: 0.5,
    };
    assert!(span.fault().is_some(), "no third anchor");
    span.heights[1] = HeightReference::Span {
        from: 0,
        to: 1,
        at: f32::NAN,
    };
    assert!(span.fault().is_some(), "not a fraction");
    span.heights[1] = HeightReference::Span {
        from: 0,
        to: 1,
        at: 1.0,
    };
    assert_eq!(span.fault(), None);
    span.anchors[1] = [f64::NAN, 0.0];
    assert!(span.fault().is_some(), "not a place");

    let ground = TestGround::new(slope);
    let mut placer = Placer::default();
    placer.set("ribbon", vec![good.clone()]).expect("whole");
    placer.place(&ground, None);
    let before: Vec<OverlayMesh> = placer.meshes().cloned().collect();
    assert!(placer.set("ribbon", vec![good, short]).is_err());
    placer.place(&ground, None);
    assert_eq!(placer.meshes().cloned().collect::<Vec<_>>(), before);
    assert_eq!(place(&past, &ground), None, "never placed in part");
}

/// Clearing a layer, or setting it again — empty included — makes the next
/// placement say the drawn meshes changed, even on a ground that stands:
/// a renderer that uploads on change never keeps drawing what was let go.
#[test]
fn letting_placed_meshes_go_is_a_change() {
    let ground = TestGround::new(slope);
    let mut placer = Placer::default();
    placer
        .set("ribbon", vec![on_the_ground(&RIBBON)])
        .expect("whole");
    assert!(placer.place(&ground, None));
    assert!(!placer.place(&ground, None), "the same ground, nothing new");

    placer.clear("ribbon");
    assert!(placer.pending(), "the change is the next call's to say");
    assert!(placer.place(&ground, None), "cleared");
    assert_eq!(placer.meshes().count(), 0);
    assert!(!placer.pending());
    assert!(!placer.place(&ground, None), "said once");

    placer
        .set("ribbon", vec![on_the_ground(&RIBBON)])
        .expect("whole");
    assert!(placer.place(&ground, None));
    placer.set("ribbon", Vec::new()).expect("empty is a set");
    assert!(placer.place(&ground, None), "set empty");
    assert_eq!(placer.meshes().count(), 0);

    // Clearing what was never placed changes nothing drawn.
    placer.clear("never");
    assert!(!placer.place(&ground, None));
}
