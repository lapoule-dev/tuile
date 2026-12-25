// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sun's view of a frame: the orthographic projection its shadow map
//! is drawn through, fitted to the ground the frame can show a shadow on.
//! Shared by every renderer that draws the sun's map — the film's and the
//! viewer's — so that both cut it on the same grid and reach as far.

use glam::{DVec3, Mat4, Vec3};

/// The sun's view of one frame: an orthographic projection down the sun's
/// rays over the ground the frame shows, as far as its shadows reach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunView {
    /// Eye-relative world to the map's clip space, depth 0 nearest the sun.
    pub view_proj: Mat4,
    /// A texel of the map on a plane facing the sun, in metres.
    pub texel: f32,
    /// How far from the eye shadows are drawn, in metres: past it the
    /// ground is lit, and they fade out towards it.
    pub reach: f32,
    /// From the map's near plane to its far one, down the sun's rays, in
    /// metres: what turns a difference of depth into a distance.
    pub depth: f32,
}

/// How many maps of the sun a viewer's frame draws, each over more ground
/// than the one before at the same number of texels ([`map_reaches`]).
pub const SUN_MAPS: usize = 3;

/// How far shadows reach for an eye `height` metres over the ground (the
/// viewer) or the ellipsoid (a film, which does not know its ground): this
/// many times its height, and four kilometres at the least. A film's
/// frame draws tiles all the way round the Earth, coarser with distance;
/// a map that held them all would spend a texel on kilometres of ground.
/// Shadows are drawn where they can be seen for what they are.
pub fn shadow_reach(height: f64) -> f64 {
    (16.0 * height).clamp(4_000.0, 400_000.0)
}

/// How far each of a frame's [`SUN_MAPS`] reaches, metres, nearest first,
/// about [`shadow_reach`] for an eye `height` metres over its ground: a
/// third of it, itself, and ten times it. One map over all of it is a few
/// metres a texel, and a summit's shadow is redrawn from other texels as the
/// sun moves; the nearest map is a few decimetres a texel where the picture
/// is looked at, and the farthest puts the shadow of a range on the next.
pub fn map_reaches(height: f64) -> [f64; SUN_MAPS] {
    let reach = shadow_reach(height);
    [reach / 3.0, reach, (10.0 * reach).min(400_000.0)]
}

/// How far from the eye, over its ground by `height`, the relief that casts
/// is selected for a viewer's maps: three times [`shadow_reach`], so that a
/// valley past the middle map is shaded by a range off screen too — but no
/// farther than [`CASTERS_REACH_M`] unless the middle map itself is. The
/// ground to select grows as the square of the reach, and past that a view
/// from a kilometre up gave its budget to ridges nobody sees.
pub fn casters_reach(height: f64) -> f64 {
    let reach = shadow_reach(height);
    (3.0 * reach).min(reach.max(CASTERS_REACH_M))
}

/// See [`casters_reach`].
const CASTERS_REACH_M: f64 = 12_000.0;

/// The depth the relief that casts is priced at for a viewer's maps
/// ([`crate::traversal::Casting::priced_at`]), for an eye `height` metres
/// over its ground. A level changed by the eye's approach moves a ridge by
/// metres, and its shadow, under a low sun, by ten times that in one frame.
/// Held in steps, each twice as high, so that a climb
/// changes it at most once a doubling.
pub fn casters_priced_at(height: f64) -> f64 {
    let step = libm::floor(libm::log2((height / 2_000.0).max(1.0)));
    CASTERS_PRICED_AT_M * libm::exp2(step)
}

/// [`casters_priced_at`], near the ground.
const CASTERS_PRICED_AT_M: f64 = 12_000.0;

/// Within this distance of the eye a caster is priced [`NEAR_CASTERS_FINER`]
/// times nearer. A ridge off screen drawn a dozen metres too low lets a low
/// sun over it: from 400 m away, a dozen metres are two degrees, and half the
/// shaded slopes of a winter morning were lit. A ridge that far or farther
/// loses a few tenths of a degree at most, so its change of level hardly
/// moves its shadow.
pub const NEAR_CASTERS_M: f64 = 3_500.0;

/// See [`NEAR_CASTERS_M`].
pub const NEAR_CASTERS_FINER: f64 = 4.0;

/// The relief a shadow can be cast from, metres: the Earth's highest
/// ground over its lowest.
pub const CASTING_RELIEF_M: f64 = 9_000.0;

/// The lattice the sun map's grid is anchored on, metres: the anchor
/// nearest the eye.
const GRID_ANCHOR_STEP_M: f64 = 2_000.0;

/// How far under the eye's level, as a sine, the sun still lights the ground:
/// the horizon dips 2.7° seen from 7 000 m.
const HORIZON_DIP: f64 = 0.05;

/// How far up the sun's rays, from the ground a camera at `eye` sees,
/// stands the relief that can shade it: [`CASTING_RELIEF_M`] over the
/// sine of the sun's elevation at the eye, and never past `reach`. What
/// the casting view reaches toward the sun
/// ([`crate::traversal::ViewState::casting`]), and what the sun's map
/// reaches past the camera's own box ([`SunView::fitted`]): the two agree,
/// so that a caster selected is a caster drawn. The whole reach while the sun
/// is under the eye's level but still seen from a height ([`HORIZON_DIP`]):
/// casters that came in at the level itself moved every shadow in one frame of
/// a sunrise. Zero below.
pub fn casting_extension(to_sun: DVec3, eye: DVec3, reach: f64) -> f64 {
    let elevation = to_sun.dot(eye.normalize_or_zero());
    if elevation <= -HORIZON_DIP || !(reach.is_finite() && reach > 0.0) {
        return 0.0;
    }
    (CASTING_RELIEF_M / elevation.max(0.1)).min(reach)
}

impl SunView {
    /// Fitted, on a map `side` texels across, to the ground that can
    /// show a shadow: what lies both among `spheres` — each drawn tile's
    /// bounding sphere, its centre from the eye — and in the part of the
    /// camera's view that `rays`, its corners' and edges' unit rays, bound
    /// out to `reach`. `None` when there is nothing to fit to, or no sun
    /// to look from.
    ///
    /// Only the ground that receives is held between the map's near and
    /// far planes. Ground nearer the sun than that casts all the same: the
    /// shadow raster flattens it onto the near plane.
    ///
    /// The map's window is cut on a grid fixed to the Earth, a texel a
    /// step, and its width is one of a ladder of widths: from one frame to
    /// the next, for as long as the tiles drawn ask for the same width, the
    /// ground falls on the same texels and a shadow's edge does not crawl
    /// as the camera moves.
    pub fn fitted(
        to_sun: Vec3,
        eye: DVec3,
        spheres: impl Iterator<Item = (DVec3, f64)>,
        rays: &[Vec3],
        reach: f64,
        side: u32,
    ) -> Option<Self> {
        let to_sun = to_sun.as_dvec3().try_normalize()?;
        // A rotation only: the eye stays the origin, as for the camera.
        let view = glam::dcamera::rh::view::look_to_mat4(
            DVec3::ZERO,
            -to_sun,
            to_sun.any_orthonormal_vector(),
        );
        let (mut low, mut high) = (DVec3::INFINITY, DVec3::NEG_INFINITY);
        for (centre, radius) in spheres {
            let centre = view.transform_vector3(centre);
            low = low.min(centre - radius);
            high = high.max(centre + radius);
        }
        // What the camera sees within reach: the eye, and the end of each
        // ray. Ground that shows a shadow is in both boxes — and what
        // shades it stands up the sun's rays from that ground, off screen
        // as often as not: the box reaches that far toward the sun
        // (`casting_extension`), as the view that selects casters does.
        let (mut near, mut far) = (DVec3::ZERO, DVec3::ZERO);
        for ray in rays {
            let end = view.transform_vector3(ray.as_dvec3() * reach);
            (near, far) = (near.min(end), far.max(end));
        }
        far.z += casting_extension(to_sun, eye, reach);
        let (low, high) = (low.max(near), high.min(far));
        if !(low.is_finite() && high.is_finite()) || low.cmpgt(high).any() {
            return None;
        }
        // The next width up the ladder, four rungs to a doubling.
        let wanted = (high - low).truncate().max_element().max(1.0) * 1.01;
        let width = ((wanted.log2() * 4.0).ceil() / 4.0).exp2();
        let texel = width / f64::from(side);
        // Where the eye is along the sun's axes, from an anchor fixed on
        // the Earth near it: what turns a place from the eye into a place
        // on the Earth, which is where the grid is. Anchored at the Earth's
        // centre, the grid turned with the sun about a point 6 400 km
        // away: a sun turning a few thousandths of a radian a frame moved
        // it by kilometres at the ground, a phase of its own every frame.
        let anchor = (eye / GRID_ANCHOR_STEP_M).round() * GRID_ANCHOR_STEP_M;
        let eye = view.transform_vector3(eye - anchor);
        let snapped = |from_eye: f64, eye: f64| ((from_eye + eye) / texel).floor() * texel - eye;
        let (x, y) = (snapped(low.x, eye.x), snapped(low.y, eye.y));
        // The view looks down −z: what is nearest the sun has the greatest z.
        let projection = glam::dcamera::rh::proj::directx::orthographic(
            x,
            x + width,
            y,
            y + width,
            -high.z,
            -low.z,
        );
        Some(Self {
            view_proj: (projection * view).as_mat4(),
            texel: texel as f32,
            reach: reach as f32,
            depth: (high.z - low.z) as f32,
        })
    }

    /// Whether anything of the sphere at `centre`, from the map's origin, can
    /// be drawn on the map: over its window, and no deeper than its far
    /// plane. Nearer the sun than its near plane it is: it casts from there.
    pub fn can_hold(&self, centre: DVec3, radius: f64) -> bool {
        let at = self.view_proj.project_point3(centre.as_vec3());
        // The map is square: a texel is as long across as up.
        let half = f64::from(self.view_proj.row(0).truncate().length());
        let margin = (radius * half) as f32 + 1e-3;
        let deep = (radius / f64::from(self.depth.max(1e-3))) as f32 + 1e-3;
        at.x.abs() <= 1.0 + margin && at.y.abs() <= 1.0 + margin && at.z <= 1.0 + deep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tile's sphere `east` metres from a point over null island.
    fn sphere(east: f64) -> (DVec3, f64) {
        (DVec3::new(-1000.0, east, 0.0), 300.0)
    }

    const EYE: DVec3 = DVec3::new(6_379_137.0, 10.0, 20.0);

    /// Rays to every side: a camera that sees everything, so that what is
    /// drawn is all that bounds the map.
    const ALL_ROUND: [Vec3; 6] = [
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Y,
        Vec3::NEG_Y,
        Vec3::Z,
        Vec3::NEG_Z,
    ];
    const FAR: f64 = 100_000.0;

    #[test]
    fn the_suns_view_holds_every_sphere_it_was_fitted_to() {
        let to_sun = Vec3::new(1.0, 0.4, 0.3);
        let spheres = [sphere(-2000.0), sphere(0.0), sphere(5000.0)];
        let sun = SunView::fitted(to_sun, EYE, spheres.into_iter(), &ALL_ROUND, FAR, 1024)
            .expect("a view");
        let along = to_sun.normalize().as_dvec3();
        for (centre, radius) in spheres {
            // The centre, and the ends of the sphere along and across.
            for reach in [DVec3::ZERO, along, -along, along.any_orthonormal_vector()] {
                let clip = sun
                    .view_proj
                    .project_point3((centre + reach * radius).as_vec3());
                assert!(clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0, "{clip}");
                assert!((-1e-4..=1.0 + 1e-4).contains(&clip.z), "{clip}");
            }
        }
        // Nearer the sun is nearer zero.
        let (near, far) = (
            sun.view_proj.project_point3((along * 100.0).as_vec3()),
            sun.view_proj.project_point3((along * -100.0).as_vec3()),
        );
        assert!(near.z < far.z);
        // And no wider than a rung of the ladder past what they span.
        assert!(sun.texel * 1024.0 < 7600.0 * 1.25, "{}", sun.texel);
    }

    /// As the sun turns over a still eye, a place near it moves on the
    /// map by what the turn moves it, a small part of a texel, and by
    /// whole texels as the window slides: the grid is not thrown to a new
    /// phase each frame.
    #[test]
    fn a_turning_sun_does_not_throw_the_grid_of_a_still_eye() {
        let side = 1024;
        let around = [sphere(-2000.0), sphere(0.0), sphere(3000.0)];
        let place = DVec3::new(-1000.0, 400.0, 150.0);
        let at = |turn: f32| {
            let to_sun = Vec3::new(1.0, 0.4 + turn, 0.3);
            let sun = SunView::fitted(to_sun, EYE, around.into_iter(), &ALL_ROUND, FAR, side)
                .expect("a view");
            let clip = sun.view_proj.project_point3(place.as_vec3());
            (
                (f64::from(clip.x) + 1.0) / 2.0 * f64::from(side),
                (f64::from(clip.y) + 1.0) / 2.0 * f64::from(side),
                sun.texel,
            )
        };
        let mut was = at(0.0);
        for step in 1..40 {
            let now = at(step as f32 * 0.0003);
            // The same rung of the ladder, so the same texel.
            if now.2 == was.2 {
                // The window slides by whole texels; the grid's phase is
                // what is left over.
                let phase = |d: f64| d - d.round();
                let moved = phase(now.0 - was.0).hypot(phase(now.1 - was.1));
                assert!(moved < 0.2, "step {step}: {moved} of a texel");
            }
            was = now;
        }
    }

    /// As the eye moves, a place on the ground stays on the map's grid: its
    /// texel coordinate moves by whole texels, never by a part of one.
    #[test]
    fn the_suns_map_is_cut_on_a_grid_fixed_to_the_ground() {
        let to_sun = Vec3::new(1.0, 0.4, 0.3);
        let side = 1024;
        // A place on the ground, and what is drawn around the eye: it
        // follows the eye, so the window slides with every frame.
        let place = DVec3::new(6_378_137.0, 1234.5, -321.25);
        let around = [
            DVec3::new(-1000.0, -2000.0, 0.0),
            DVec3::new(-1000.0, 5000.0, 900.0),
        ];
        let texel_of = |eye: DVec3| {
            let drawn = around.iter().map(|c| (*c, 300.0));
            let sun = SunView::fitted(to_sun, eye, drawn, &ALL_ROUND, FAR, side).expect("a view");
            let clip = sun.view_proj.project_point3((place - eye).as_vec3());
            (clip.truncate() * 0.5 + 0.5) * side as f32
        };
        let first = texel_of(EYE);
        let mut moved = false;
        for step in 1..40 {
            // 3.7 m a frame, along nothing in particular.
            let eye = EYE + DVec3::new(0.9, 3.1, -1.8) * f64::from(step);
            let delta = texel_of(eye) - first;
            let off = (delta - delta.round()).abs().max_element();
            assert!(off < 0.02, "step {step}: {off} of a texel off the grid");
            moved |= delta.round().abs().max_element() >= 1.0;
        }
        assert!(moved, "the window never moved: nothing was tested");
    }

    /// A caster off screen, up the sun's rays from the ground seen: past
    /// the camera's own box toward the sun, and in the map all the same.
    #[test]
    fn the_suns_view_reaches_the_relief_over_the_ground_seen() {
        // The sun 30° up in the east, the camera looking straight down.
        let to_sun = Vec3::new(0.5, 0.866, 0.0);
        let down = [Vec3::NEG_X];
        let ground = (DVec3::new(-1000.0, 0.0, 0.0), 300.0);
        // Three kilometres up the sun's ray from that ground.
        let caster = (ground.0 + to_sun.as_dvec3() * 3000.0, 300.0);
        let sun = SunView::fitted(to_sun, EYE, [ground, caster].into_iter(), &down, FAR, 1024)
            .expect("a view");
        for (centre, _) in [ground, caster] {
            let clip = sun.view_proj.project_point3(centre.as_vec3());
            assert!((-1e-4..=1.0 + 1e-4).contains(&clip.z), "{centre}: {clip}");
        }
        // The reach agrees with the view that selects casters.
        let eye = EYE;
        let extension = casting_extension(to_sun.as_dvec3(), eye, FAR);
        assert!(
            (extension - CASTING_RELIEF_M / 0.5).abs() < 1.0,
            "{extension}"
        );
        assert_eq!(casting_extension(-to_sun.as_dvec3(), eye, FAR), 0.0);
        assert!(casting_extension(to_sun.as_dvec3(), eye, 5000.0) <= 5000.0);
    }

    /// What is over the map's window is drawn on it, however near the sun;
    /// what is beside it, or under all it holds, is not.
    #[test]
    fn a_map_is_drawn_from_what_can_stand_in_it() {
        let to_sun = Vec3::new(1.0, 0.0, 0.0);
        let near = [(DVec3::new(-1000.0, 0.0, 0.0), 300.0)];
        let sun =
            SunView::fitted(to_sun, EYE, near.into_iter(), &ALL_ROUND, FAR, 1024).expect("a view");
        let at = |x: f64, y: f64, r: f64| sun.can_hold(DVec3::new(x, y, 0.0), r);
        assert!(at(-1000.0, 0.0, 300.0));
        assert!(at(50_000.0, 0.0, 10.0), "up the sun's rays");
        assert!(at(-1000.0, 5000.0, 4900.0), "reaching in from the side");
        assert!(!at(-1000.0, 5000.0, 300.0), "beside it");
        assert!(!at(-9000.0, 0.0, 300.0), "under it");
    }

    /// Each map reaches farther than the one before.
    #[test]
    fn casters_are_selected_past_the_middle_map_and_within_the_farthest() {
        for height in [2.0, 470.0, 5_000.0, 1e6] {
            let [_, middle, farthest] = map_reaches(height);
            let casters = casters_reach(height);
            assert!(casters >= middle && casters <= farthest, "{height}");
        }
    }

    #[test]
    fn the_maps_reach_in_order() {
        for height in [2.0, 189.0, 5_000.0, 1e7] {
            let reaches = map_reaches(height);
            assert!(
                reaches[0] < reaches[1] && reaches[1] <= reaches[2],
                "{reaches:?}"
            );
        }
    }

    #[test]
    fn nothing_drawn_and_no_sun_have_no_view() {
        let none = std::iter::empty();
        assert!(SunView::fitted(Vec3::X, EYE, none, &ALL_ROUND, FAR, 1024).is_none());
        let one = [sphere(0.0)].into_iter();
        assert!(SunView::fitted(Vec3::ZERO, EYE, one, &ALL_ROUND, FAR, 1024).is_none());
        // What is drawn is all behind the camera: nothing shows a shadow.
        let behind = [(DVec3::new(5000.0, 0.0, 0.0), 300.0)].into_iter();
        assert!(SunView::fitted(Vec3::Z, EYE, behind, &[Vec3::NEG_X], 3000.0, 1024).is_none());
    }
}
