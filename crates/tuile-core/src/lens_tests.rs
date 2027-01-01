// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The laws of `docs/24-camera-lens.md` that the selection owns, tested
//! against a real traversal rather than against the formula they came from.
//!
//! The tree is an implicit quadtree on a plane square to the view
//! ([`PlaneTree`]), because the laws are about *counts* and a plane square
//! to the view is the one geometry whose count can be reasoned about in
//! closed form: priced by depth, every tile of the plane sits at exactly the
//! eye's height, so the only thing a change of lens moves is how much of the
//! plane the screen holds and how finely it is cut — which is precisely what
//! L-3 claims cancels.

use super::*;
use crate::source::{Refine, TileProperties};
use glam::{dvec2, dvec3};

/// An implicit quadtree over the square `[-side/2, side/2]²` of the plane
/// `z = 0`, to `MAX_LEVEL` levels: each level halves the cell and halves the
/// geometric error, which is the relation every real tiling scheme has and
/// the one L-3 is stated over.
///
/// Implicit, not built: a telephoto descends past level 12, and a tree built
/// in memory to level 12 is 22 million nodes. Nothing here allocates.
struct PlaneTree {
    side: f64,
    /// The root's geometric error; a level's is this over `2^level`.
    error: f64,
}

impl PlaneTree {
    const MAX_LEVEL: u32 = 20;

    /// The root's error is its cell's side, as a tiling scheme's is.
    fn new(side: f64) -> PlaneTree {
        PlaneTree { side, error: side }
    }

    /// The centre and the half-diagonal of cell `(level, x, y)`.
    fn cell(&self, level: u32, x: u64, y: u64) -> (DVec3, f64) {
        let n = f64::from(1u32 << level.min(31));
        let step = self.side / n;
        let at = |i: u64| -self.side / 2.0 + (i as f64 + 0.5) * step;
        (
            dvec3(at(x), at(y), 0.0),
            step * std::f64::consts::SQRT_2 / 2.0,
        )
    }
}

impl crate::source::TileTree for PlaneTree {
    fn roots(&self) -> Vec<TileId> {
        vec![TileId::from_terrain(0, 0, 0)]
    }

    fn children(&self, id: TileId) -> Vec<TileId> {
        let (level, x, y) = id.terrain_coord();
        if level >= Self::MAX_LEVEL {
            return Vec::new();
        }
        let (l, x, y) = (level + 1, x * 2, y * 2);
        vec![
            TileId::from_terrain(l, x, y),
            TileId::from_terrain(l, x + 1, y),
            TileId::from_terrain(l, x, y + 1),
            TileId::from_terrain(l, x + 1, y + 1),
        ]
    }

    fn properties(&self, id: TileId) -> TileProperties {
        let (level, x, y) = id.terrain_coord();
        let (center, radius) = self.cell(level, x, y);
        TileProperties {
            bounding_volume: crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                center,
                radius,
            }),
            geometric_error: self.error / f64::from(1u32 << level.min(31)),
            refine: Refine::Replace,
            has_content: true,
        }
    }
}

/// Everything resident: these tests are about what the selection *asks*
/// for, which is the lens's business; what arrives is the budget's.
struct AllResident;

impl Residency for AllResident {
    fn is_resident(&self, _t: TileId) -> bool {
        true
    }
}

/// The eye `height` metres over the plane, looking straight down, through a
/// square viewport of `px` logical pixels a side at a vertical field of
/// `fovy_rad`.
fn looking_down(height: f64, px: f64, fovy_rad: f64) -> ViewState {
    ViewState::perspective(
        dvec3(0.0, 0.0, height),
        dvec3(0.0, 0.0, -1.0),
        dvec3(0.0, 1.0, 0.0),
        dvec2(px, px),
        fovy_rad,
    )
}

/// What one pass of the traversal selects on `tree` through `view`.
fn selected(tree: &PlaneTree, view: ViewState) -> Vec<(TileId, f64)> {
    let mut out = TraversalOutput::default();
    traverse(
        tree,
        &AllResident,
        &[view],
        &Config::default(),
        0,
        &HashSet::new(),
        &HashSet::new(),
        &mut out,
    );
    out.selected
}

/// **L-3 — at a fixed screen-space error, the tile count on screen does not
/// depend on the focal length.**
///
/// This is the law the graphics budget is entitled to rely on, and the
/// reason the focal length needs no budget adaptation at all: a telephoto's
/// screen holds less ground but cuts it finer, in the same proportion, so
/// the two cancel. Stated in `docs/24-camera-lens.md` §2; asserted here over
/// six stops of focal length — a 14 mm wide angle to a 600 mm telephoto, a
/// factor of 43 in the field of view.
///
/// The bound is ±25 %, not equality, and the slack is the tree's and not the
/// law's: a field of view lands where it lands across a quadtree's cell
/// boundaries, and the tiles that straddle the screen's edge are a larger
/// share of a small count than of a large one. The *trend* is what would
/// break the budget, and a trend would show as a factor of 43, not 1.25.
#[test]
fn the_tile_count_on_screen_does_not_follow_the_focal_length() {
    let tree = PlaneTree::new(1.0e7);
    let counts: Vec<(f64, usize)> = [14.0, 24.0, 50.0, 100.0, 200.0, 600.0]
        .iter()
        .map(|mm| {
            let fovy = 2.0 * libm::atan(24.0 / (2.0 * mm));
            (
                *mm,
                selected(&tree, looking_down(4000.0, 1024.0, fovy)).len(),
            )
        })
        .collect();
    let least = counts.iter().map(|(_, n)| *n).min().expect("a count");
    let most = counts.iter().map(|(_, n)| *n).max().expect("a count");
    assert!(least > 0, "nothing selected: {counts:?}");
    assert!(
        (most as f64) <= 1.25 * (least as f64),
        "the count follows the focal length: {counts:?}"
    );
}

/// **L-2 — a longer lens asks for finer tiles, over less ground.**
///
/// The other half of L-3, and the half a person sees: doubling the focal
/// length descends one more level. Exactly one, because the screen-space
/// error is linear in `1 / tan(fovy/2)` and a level halves the error.
#[test]
fn doubling_the_focal_length_descends_one_level() {
    let tree = PlaneTree::new(1.0e7);
    let level_of = |mm: f64| -> f64 {
        let fovy = 2.0 * libm::atan(24.0 / (2.0 * mm));
        let chosen = selected(&tree, looking_down(4000.0, 1024.0, fovy));
        let sum: u32 = chosen.iter().map(|(t, _)| t.terrain_coord().0).sum();
        f64::from(sum) / chosen.len() as f64
    };
    let (short, long) = (level_of(50.0), level_of(100.0));
    assert!(
        (long - short - 1.0).abs() < 0.2,
        "50 mm sits at level {short}, 100 mm at {long}"
    );
    // And a whole stop of focal length is a whole level, over the range.
    let very_long = level_of(400.0);
    assert!(
        (very_long - short - 3.0).abs() < 0.3,
        "50 mm at {short}, 400 mm at {very_long}"
    );
}

/// **L-2 — the focal length moves where the detail goes, and the ancestor
/// chain with it.** A telephoto's cut sits deeper, so the chain the budget
/// protects to reach it is longer, by one tile per doubling and no more:
/// logarithmic, which is what makes a focal rack affordable.
#[test]
fn a_telephotos_chain_grows_by_one_tile_a_stop() {
    let tree = PlaneTree::new(1.0e7);
    let deepest = |mm: f64| -> u32 {
        let fovy = 2.0 * libm::atan(24.0 / (2.0 * mm));
        selected(&tree, looking_down(4000.0, 1024.0, fovy))
            .iter()
            .map(|(t, _)| t.terrain_coord().0)
            .max()
            .unwrap_or(0)
    };
    let (a, b, c) = (deepest(50.0), deepest(100.0), deepest(200.0));
    assert_eq!((b - a, c - b), (1, 1), "levels: {a}, {b}, {c}");
}

/// **L-8's first half — the view decides what it sees, and for a
/// rectilinear view it decides exactly what the frustum decided.**
///
/// `ViewState::sees` replaced `volume.intersects_frustum(view.frustum())`
/// at every caller. Until a radial projection lands it must be that call and
/// nothing else, on every volume, including the ones that straddle a plane:
/// a refactor that changed one answer would change what is drawn.
#[test]
fn a_rectilinear_view_sees_exactly_what_its_frustum_held() {
    let view = looking_down(4000.0, 1024.0, GLOBE_FOVY);
    let wide = view.widened_by(0.3);
    let mut tested = 0;
    for x in -6..=6 {
        for y in -6..=6 {
            for z in [-5000.0, -100.0, 0.0, 100.0, 3999.0, 4000.0, 9000.0] {
                for radius in [1.0, 300.0, 5000.0] {
                    let sphere = crate::math::Sphere {
                        center: dvec3(f64::from(x) * 900.0, f64::from(y) * 900.0, z),
                        radius,
                    };
                    let volume = crate::math::BoundingVolume::Sphere(sphere);
                    for v in [&view, &wide] {
                        assert_eq!(
                            v.sees(&volume),
                            volume.intersects_frustum(v.frustum()),
                            "{volume:?}"
                        );
                        tested += 1;
                    }
                    let obb = crate::math::BoundingVolume::Obb(crate::math::Obb {
                        center: sphere.center,
                        half_axes: glam::DMat3::from_diagonal(dvec3(
                            radius,
                            radius * 0.5,
                            radius * 2.0,
                        )),
                    });
                    for v in [&view, &wide] {
                        assert_eq!(v.sees(&obb), obb.intersects_frustum(v.frustum()), "{obb:?}");
                        tested += 1;
                    }
                }
            }
        }
    }
    assert!(tested > 2000, "only {tested} volumes tested");
}

/// The globe's own field of view, 35°, as `tuile-camera` states it — spelt
/// out here because `tuile-core` cannot depend on the camera.
const GLOBE_FOVY: f64 = 35.0 * std::f64::consts::PI / 180.0;

/// **L-4 — a camera with no lens draws what it drew.** A view built the way
/// every view is built today, serialized and read back, is the same view:
/// the lens's terms ride behind `serde(default)`, so a tape recorded before
/// lenses existed decodes to what it always decoded to.
#[test]
fn a_view_with_no_lens_crosses_a_wire_unchanged() {
    let view = looking_down(4000.0, 1024.0, GLOBE_FOVY);
    let json = serde_json::to_string(&view).expect("json");
    let back: ViewState = serde_json::from_str(&json).expect("a view");
    assert!(back.same_as(&view), "{json}");
    assert_eq!(back.focal_px(), view.focal_px());
    let probe = crate::math::BoundingVolume::Sphere(crate::math::Sphere {
        center: dvec3(0.0, 0.0, 0.0),
        radius: 100.0,
    });
    assert_eq!(back.sse_depth(&probe), view.sse_depth(&probe));
    // And a message written before any of this existed still reads.
    let old = r#"{"position":[0.0,0.0,4000.0],"direction":[0.0,0.0,-1.0],
        "up":[0.0,1.0,0.0],"viewport_px":[1024.0,1024.0],"fovy_rad":0.6108652381980153}"#;
    let plain: ViewState = serde_json::from_str(old).expect("an old view");
    assert!(plain.same_as(&view), "{old}");
}
