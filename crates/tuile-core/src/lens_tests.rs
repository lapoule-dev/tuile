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
    /// Deep enough that a 600 mm lens never reaches the leaves: the root is
    /// 1 000 km and a leaf is 24 cm, and the deepest level any lens in these
    /// tests asks for is 19. A tree that bottoms out stops refining, and a
    /// count taken there measures the tree's floor and not the lens — which
    /// is what the first run of this test measured.
    const MAX_LEVEL: u32 = 22;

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

/// The same eye through a radial projection of `half_angle_rad`, on a square
/// viewport of `px` pixels whose image circle is inscribed in it.
///
/// The scale is an **equidistant** fisheye's — `radius / θmax` pixels per
/// radian, no stretch — spelt out here because `tuile-core` cannot depend on
/// `tuile-camera` and must not know the word "equidistant" (L-0). It is the
/// camera's job to compute this; this is a number, which is all the core
/// ever receives.
fn looking_down_radially(height: f64, px: f64, half_angle_rad: f64) -> ViewState {
    ViewState::radial(
        dvec3(0.0, 0.0, height),
        dvec3(0.0, 0.0, -1.0),
        dvec3(0.0, 1.0, 0.0),
        dvec2(px, px),
        half_angle_rad,
        (px / 2.0) / half_angle_rad,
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
/// Asserted over six stops — a 14 mm wide angle to a 600 mm telephoto, a
/// factor of 43 in the field of view — in the three forms the budget
/// actually needs:
///
/// 1. **A closed-form ceiling with no focal length in it.** A selected tile
///    has geometric error at most `E · 2 t d / h` and at least half that
///    (one level), and its ground extent *is* its error here, so the screen
///    — `2 t d` wide, widened by [`CULL_MARGIN`] for culling — holds at most
///    `2 · (h/E) · (1 + margin)` tiles across, whatever `t` is. That square
///    is the ceiling the graphics budget can size against, and it is a
///    function of the viewport and the error alone.
/// 2. **No trend.** A telephoto does not cost more than a wide angle: the
///    count at 600 mm is at or under the count at 14 mm. A law that merely
///    bounded the count would not catch a budget that grows with the focal
///    length and happens to stay under the bound at these six points.
/// 3. **A factor of four, once.** Max over min stays inside a single level
///    of the quadtree's own quantisation. The slack is the tree's, not the
///    law's: a field of view lands where it lands across cell boundaries,
///    and a quadtree can only halve, so the same screen is covered by `n²`
///    or `(2n)²` tiles and nothing between. That is why the ceiling in (1)
///    carries its factor of 2 — and measured, the counts do sit at both ends
///    of it.
#[test]
fn the_tile_count_on_screen_does_not_follow_the_focal_length() {
    let tree = PlaneTree::new(1.0e6);
    let (px, config) = (1024.0, Config::default());
    let counts: Vec<(f64, usize)> = [14.0, 24.0, 50.0, 100.0, 200.0, 600.0]
        .iter()
        .map(|mm| {
            let fovy = 2.0 * libm::atan(24.0 / (2.0 * mm));
            (*mm, selected(&tree, looking_down(4000.0, px, fovy)).len())
        })
        .collect();
    let least = counts.iter().map(|(_, n)| *n).min().expect("a count");
    let most = counts.iter().map(|(_, n)| *n).max().expect("a count");
    assert!(least > 0, "nothing selected: {counts:?}");

    // 1. The ceiling, from the viewport and the error alone. The `+ 2` is
    // the row and the column that straddle each edge.
    let across = 2.0 * (px / config.maximum_screen_space_error) * (1.0 + CULL_MARGIN) + 2.0;
    let ceiling = (across * across) as usize;
    assert!(
        most <= ceiling,
        "over the ceiling {ceiling}, which has no focal length in it: {counts:?}"
    );

    // 2. No trend: the longest lens costs no more than the shortest.
    let (short, long) = (counts[0].1, counts[counts.len() - 1].1);
    assert!(
        long <= short,
        "600 mm costs {long} tiles where 14 mm costs {short}: {counts:?}"
    );

    // 3. One level of the quadtree's quantisation, and no more.
    assert!(
        most <= 4 * least,
        "more than one level apart across the range: {counts:?}"
    );
}

/// **L-2 — a longer lens asks for finer tiles, over less ground.**
///
/// The other half of L-3, and the half a person sees: doubling the focal
/// length descends one more level. Exactly one, because the screen-space
/// error is linear in `1 / tan(fovy/2)` and a level halves the error.
#[test]
fn doubling_the_focal_length_descends_one_level() {
    let tree = PlaneTree::new(1.0e6);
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
    let tree = PlaneTree::new(1.0e6);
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

/// **L-8 — nothing inside the image is culled, for any field up to the whole
/// sphere.**
///
/// The law's claim is one-sided and that is the only side that matters: a
/// cull may admit a volume that is outside (it costs tiles), it may never
/// refuse one that holds a point the image shows (it costs *ground*, which
/// `CLAUDE.md` says is never acceptable). So this discharges the claim by
/// sampling the field densely rather than by restating the inequality:
/// directions over the whole cone, distances over ten decades, volumes from
/// a metre to a continent, half angles from 30° to 180° — the last being a
/// 360° field, which no frustum can express at all.
///
/// It then checks the cull is a cull: a volume well outside the widened cone
/// is refused, or the test would pass on `fn sees(..) -> true`.
#[test]
fn a_radial_view_never_culls_what_its_image_holds() {
    let mut held = 0u32;
    let mut refused = 0u32;
    for half_deg in [30.0, 60.0, 90.0, 120.0, 150.0, 180.0] {
        let half = f64::to_radians(half_deg);
        let view = looking_down_radially(0.0, 1024.0, half);
        // An orthonormal basis about the axis, to place directions by
        // (polar, azimuth) without trigonometric guesswork.
        let axis = dvec3(0.0, 0.0, -1.0);
        let (e1, e2) = (dvec3(1.0, 0.0, 0.0), dvec3(0.0, 1.0, 0.0));
        for i in 0..=8 {
            // Up to the rim itself, which is the case a margin would hide.
            let theta = half * f64::from(i) / 8.0;
            for j in 0..12 {
                let phi = std::f64::consts::TAU * f64::from(j) / 12.0;
                let dir = axis * libm::cos(theta)
                    + (e1 * libm::cos(phi) + e2 * libm::sin(phi)) * libm::sin(theta);
                for decade in 0..10 {
                    let away = libm::pow(10.0, f64::from(decade) - 1.0);
                    for radius in [1.0, 300.0, 1.0e6] {
                        // A volume centred on a point the image holds: the
                        // point is in it, so the image holds part of it.
                        let on_the_point =
                            crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                                center: view.position() + dir * away,
                                radius,
                            });
                        assert!(
                            view.sees(&on_the_point),
                            "{half_deg}° lost a volume holding an in-image point at \
                             θ={theta}, φ={phi}, {away} m, r={radius}"
                        );
                        held += 1;
                    }
                }
            }
        }
        // And it refuses what is certainly outside — a small volume behind
        // the rim by more than the culling margin. Past a 240° field there
        // is no such place at all: 150° of half angle widened by the margin
        // is 187.5°, which is already more than a half turn from the axis,
        // so the two widest fields here have no outside to test and only
        // four of the six can cull anything. That is the point of the
        // shape, not a gap in the test.
        let beyond = half * (1.0 + CULL_MARGIN) + f64::to_radians(20.0);
        if beyond < std::f64::consts::PI {
            let dir = axis * libm::cos(beyond) + dvec3(1.0, 0.0, 0.0) * libm::sin(beyond);
            let outside = crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                center: view.position() + dir * 1.0e5,
                radius: 10.0,
            });
            assert!(!view.sees(&outside), "{half_deg}° culled nothing");
            refused += 1;
        }
    }
    assert!(held > 5000, "only {held} volumes held");
    assert_eq!(refused, 4, "the fields with an outside did not cull it");
}

/// **L-8 — a 360° field is a shape a frustum does not have.**
///
/// Four planes through the eye bound at most a wedge, so the claim is not
/// that a frustum is a worse bound past 180° but that it is *not a bound*.
/// Asserted the only way it can be: at a whole-sphere field the cone holds
/// every direction, including straight backwards, and the frustum the view
/// still answers with for a renderer's sake does not.
#[test]
fn a_whole_sphere_field_holds_what_is_behind_the_eye() {
    let view = looking_down_radially(0.0, 1024.0, std::f64::consts::PI);
    let behind = crate::math::BoundingVolume::Sphere(crate::math::Sphere {
        center: dvec3(0.0, 0.0, 1000.0),
        radius: 1.0,
    });
    assert!(view.sees(&behind), "a whole sphere missed its own back");
    assert!(
        !behind.intersects_frustum(view.frustum()),
        "the frustum held it, so this proves nothing about the cone"
    );
    // The same eye rectilinear does not, at any field a frustum can carry.
    let flat = looking_down(0.0, 1024.0, std::f64::consts::PI * 0.9);
    assert!(!flat.sees(&behind));
}

/// **L-9 — a radial projection prices by distance, not by depth.**
///
/// The consequence a person sees is that detail falls off in *rings* about
/// the eye rather than in bands parallel to the screen: two patches the same
/// distance away are drawn the same size by a fisheye wherever they sit in
/// the frame, because the mapping reads a direction and not a depth. So the
/// test is an equality a rectilinear view fails: same distance, different
/// angle off the axis, same price.
#[test]
fn a_fisheye_prices_two_equal_distances_alike() {
    let half = std::f64::consts::FRAC_PI_2;
    let fisheye = looking_down_radially(4000.0, 1024.0, half);
    // The widest field a rectilinear lens is sanely given, so that the depth
    // floor under a straddling volume (`cos_corner`) is as weak as it gets
    // and the difference below is the *rule's* and not the floor's.
    let flat = looking_down(4000.0, 1024.0, std::f64::consts::FRAC_PI_2);
    let at = |theta: f64| {
        let away = 5000.0;
        crate::math::BoundingVolume::Sphere(crate::math::Sphere {
            center: dvec3(
                libm::sin(theta) * away,
                0.0,
                4000.0 - libm::cos(theta) * away,
            ),
            radius: 1.0,
        })
    };
    let (straight, oblique) = (at(0.0), at(f64::to_radians(60.0)));
    let price = |v: &ViewState, vol| v.screen_space_error(100.0, v.sse_depth(vol));
    let (a, b) = (price(&fisheye, &straight), price(&fisheye, &oblique));
    assert!(
        (a - b).abs() / a < 1.0e-9,
        "a fisheye priced {a} and {b} at one distance"
    );
    // The rectilinear view, priced by depth, does not — which is what makes
    // the equality above a measurement and not a tautology. The oblique
    // patch is *shallower* at the same distance, so it is priced dearer.
    let (c, d) = (price(&flat, &straight), price(&flat, &oblique));
    assert!(d / c > 1.5, "the flat lens priced {c} and {d}, too alike");
}

/// **L-9, and the one number the contract owed the budget: what a fisheye
/// costs.**
///
/// L-3 does not rescue a fisheye, and the contract says so: L-3 compares two
/// *rectilinear* fields at one screen-space error, and a scale in pixels per
/// radian is not a focal length in pixels per tangent. The count grows with
/// the solid angle the frame covers, which is the whole point of the lens.
/// This is that growth, measured on the plane the other laws are measured on
/// — so the pull request quotes a figure instead of an adjective.
///
/// **And the claim this test refuted.** The contract first said a fisheye
/// stays under the ceiling L-3 gives a rectilinear view —
/// `(2·(h/E)·(1+margin)+2)²`, a function of the viewport and the error
/// alone. It does not, and the first run of this test measured **30 004
/// tiles against that ceiling of 26 244** at a 180° field. The reason is
/// structural and is now the law:
///
/// > The rectilinear ceiling holds because a **frustum's footprint on a
/// > plane is bounded**. A 180° cone's is not — it reaches the horizon. So
/// > the count is not a function of the viewport and the error; it is
/// > quadratic in the scale over the error, as the rectilinear one is, and
/// > **logarithmic in the depth range the field spans**:
/// >
/// > ```
/// > N ≈ 2π · (f/E)² · ln(d_far / d_near)
/// > ```
///
/// What holds a fisheye finite on a globe is therefore not this expression
/// but the **horizon and the [`Occluder`]**: `d_far` is where the ground
/// stops, and on a planet it stops.
///
/// [`Occluder`]: crate::math::Occluder
#[test]
fn a_fisheyes_cost_is_its_field_and_the_depth_range_it_spans() {
    let tree = PlaneTree::new(1.0e6);
    let (px, config) = (1024.0, Config::default());
    let counts: Vec<(f64, usize)> = [30.0, 60.0, 90.0, 120.0, 180.0]
        .iter()
        .map(|deg| {
            let half = f64::to_radians(*deg) / 2.0;
            (
                *deg,
                selected(&tree, looking_down_radially(4000.0, px, half)).len(),
            )
        })
        .collect();
    // The field is the cost: wider holds more ground, and unlike a focal
    // length it does not cut it finer in the same proportion.
    for pair in counts.windows(2) {
        assert!(
            pair[1].1 >= pair[0].1,
            "{}° cost {} and {}° cost {}",
            pair[0].0,
            pair[0].1,
            pair[1].0,
            pair[1].1
        );
    }
    assert!(
        counts[4].1 > counts[0].1,
        "the field cost nothing: {counts:?}"
    );
    // The law, per field: quadratic in the scale over the error and
    // logarithmic in the depth range the cone spans. `f` is `radius/θmax`,
    // the radius being `px/2`; the ground reaches `h/cos` of the widened
    // half angle while that is under a right angle, and the whole plane past
    // it.
    //
    // The closed form is an **estimate** and is stated as one: it treats the
    // ground as rings about the eye, which the patch straight below the eye
    // is not, and the factor of four over it is the quadtree's own
    // quantisation — the same factor L-3 carries, and for the same reason.
    // What this assertion catches is not a count off by a third: it is a
    // count that grows as the *square* of the field instead of its
    // logarithm, which is what pricing a radial view by depth (no L-9) or
    // leaving the rim's stretch uncapped (no `RADIAL_STRETCH_MAX`) would do.
    let e = config.maximum_screen_space_error;
    let near = 4000.0;
    let half_diagonal = 1.0e6 * std::f64::consts::SQRT_2 / 2.0;
    for (deg, count) in &counts {
        let half = f64::to_radians(*deg) / 2.0;
        let focal = (px / 2.0) / half;
        let widened = (half * (1.0 + CULL_MARGIN)).min(std::f64::consts::PI);
        let far = if widened < std::f64::consts::FRAC_PI_2 {
            near / libm::cos(widened)
        } else {
            half_diagonal
        };
        let law = std::f64::consts::TAU * (focal / e).powi(2) * libm::log(far / near);
        let ceiling = (law * 4.0) as usize;
        assert!(
            *count <= ceiling,
            "{deg}° cost {count} against {ceiling} (the law gives {law:.0}): {counts:?}"
        );
    }
}

/// **L-4, and the line the whole stack rests on: a camera with no mapping
/// draws exactly what it drew.**
///
/// Not "nearly", and not "on the fixtures we tried". A view built the way
/// every view is built today is rectilinear, keeps the frustum it kept,
/// prices by the depth it priced by, and serialises to the bytes it always
/// serialised to — the projection rides behind `skip_serializing_if`, so the
/// JSON of a view with no lens does not even mention one.
#[test]
fn a_view_with_no_mapping_is_the_view_it_always_was() {
    let view = looking_down(4000.0, 1024.0, GLOBE_FOVY);
    assert!(view.projection().is_rectilinear());
    assert_eq!(view.cone(), None);
    let json = serde_json::to_string(&view).expect("json");
    assert!(
        !json.contains("shape") && !json.contains("projection"),
        "a view with no lens wrote one: {json}"
    );
    let back: ViewState = serde_json::from_str(&json).expect("a view");
    assert!(back.same_as(&view));
    // And a radial view does cross, so the silence above is the default's
    // and not the field's.
    let fisheye = looking_down_radially(4000.0, 1024.0, std::f64::consts::FRAC_PI_2);
    let json = serde_json::to_string(&fisheye).expect("json");
    let back: ViewState = serde_json::from_str(&json).expect("a view");
    assert!(back.same_as(&fisheye), "{json}");
    assert_eq!(back.projection(), fisheye.projection());
    assert_eq!(back.cone(), fisheye.cone());
}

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
