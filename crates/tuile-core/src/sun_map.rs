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
}

/// How far shadows reach for an eye `height` metres over the ground (the
/// viewer) or the ellipsoid (a film, which does not know its ground): this
/// many times its height, and four kilometres at the least. A film's
/// frame draws tiles all the way round the Earth, coarser with distance;
/// a map that held them all would spend a texel on kilometres of ground.
/// Shadows are drawn where they can be seen for what they are.
pub fn shadow_reach(height: f64) -> f64 {
    (16.0 * height).clamp(4_000.0, 400_000.0)
}

/// The depth the relief that casts is priced at for a viewer's map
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

/// The relief a shadow can be cast from, metres: the Earth's highest
/// ground over its lowest.
pub const CASTING_RELIEF_M: f64 = 9_000.0;

/// The lattice the sun map's grid is anchored on, metres: the anchor
/// nearest the eye.
const GRID_ANCHOR_STEP_M: f64 = 2_000.0;

/// How far up the sun's rays, from the ground a camera at `eye` sees,
/// stands the relief that can shade it: [`CASTING_RELIEF_M`] over the
/// sine of the sun's elevation at the eye, and never past `reach`. What
/// the casting view reaches toward the sun
/// ([`crate::traversal::ViewState::casting`]), and what the sun's map
/// reaches past the camera's own box ([`SunView::fitted_with_casters`]):
/// the two agree, so that a caster selected is a caster drawn. Zero with
/// the sun at or below the eye's horizon.
pub fn casting_extension(to_sun: DVec3, eye: DVec3, reach: f64) -> f64 {
    let elevation = to_sun.dot(eye.normalize_or_zero());
    if elevation <= 0.0 || !(reach.is_finite() && reach > 0.0) {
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
        Self::fit(to_sun, eye, spheres, rays, reach, 0.0, side)
    }

    /// [`Self::fitted`], for a frame whose tiles were selected with the
    /// view that adds what casts a shadow into it
    /// ([`crate::traversal::ViewState::casting`]): the map's box reaches
    /// past the camera's own toward the sun, as far as that view does
    /// ([`casting_extension`]), so that the relief it selected off screen
    /// is held between the map's planes and not only flattened onto the
    /// near one. A frame selected by its camera alone keeps
    /// [`Self::fitted`]: its map is the one it always drew.
    pub fn fitted_with_casters(
        to_sun: Vec3,
        eye: DVec3,
        spheres: impl Iterator<Item = (DVec3, f64)>,
        rays: &[Vec3],
        reach: f64,
        side: u32,
    ) -> Option<Self> {
        let to_sun = to_sun.as_dvec3().try_normalize()?;
        let toward_sun = casting_extension(to_sun, eye, reach);
        Self::fit(to_sun, eye, spheres, rays, reach, toward_sun, side)
    }

    /// The fit itself, `to_sun` a unit vector: the camera's box reaching
    /// `toward_sun` metres past its own up the sun's rays.
    fn fit(
        to_sun: DVec3,
        eye: DVec3,
        spheres: impl Iterator<Item = (DVec3, f64)>,
        rays: &[Vec3],
        reach: f64,
        toward_sun: f64,
        side: u32,
    ) -> Option<Self> {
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
        // as often as not: with casters selected the box reaches that far
        // toward the sun, as the view that selects them does.
        let (mut near, mut far) = (DVec3::ZERO, DVec3::ZERO);
        for ray in rays {
            let end = view.transform_vector3(ray.as_dvec3() * reach);
            (near, far) = (near.min(end), far.max(end));
        }
        if toward_sun > 0.0 {
            far.z += toward_sun;
        }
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
        })
    }
}

/// The side, in texels, the sun's map needs for a frame `pixels` across
/// (width, height), when the map is `width` metres wide and the ground the
/// camera sees within reach, of it, `seen` metres wide (the same fit
/// without the casters' reach toward the sun, [`SunView::fitted`]): as
/// many texels over the ground seen as the screen has pixels to show it,
/// `√(w·h)` across, and the map wider by what it holds past that ground.
/// Finer than that, no pixel tells two texels apart on average; a single
/// map over a perspective view is still coarser than a pixel on the
/// nearest ground and finer on the farthest. On the ladder of sides four
/// rungs to a doubling, rounded up, so that the side changes once a rung
/// and not with every frame's fit.
pub fn needed_side(pixels: (u32, u32), width: f64, seen: f64) -> u32 {
    let across = libm::sqrt(f64::from(pixels.0) * f64::from(pixels.1));
    let wider = if seen > 0.0 && width > seen {
        width / seen
    } else {
        1.0
    };
    rung(across * wider, libm::ceil)
}

/// The largest side, in texels, on the same ladder ([`needed_side`]), of a
/// map of `texel_bytes` a texel that holds no more than `bytes`: what the
/// graphics budget grants the map bounds its side. Zero when not even one
/// texel fits.
pub fn side_within(bytes: u64, texel_bytes: u64) -> u32 {
    let texels = bytes / texel_bytes.max(1);
    if texels == 0 {
        return 0;
    }
    let side = rung(libm::sqrt(texels as f64), libm::floor);
    // A rung rounded to whole texels may pass the bytes by one: step down.
    let mut side = u64::from(side);
    while side * side > texels {
        side -= 1;
    }
    side as u32
}

/// `side` on the ladder four rungs to a doubling, `round` choosing the
/// rung (up or down), in whole texels, at least one.
fn rung(side: f64, round: fn(f64) -> f64) -> u32 {
    if !(side.is_finite() && side >= 1.0) {
        return 1;
    }
    let side = libm::exp2(round(libm::log2(side) * 4.0) / 4.0);
    libm::round(side).clamp(1.0, f64::from(u32::MAX)) as u32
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
        let seen = || [ground, caster].into_iter();
        let sun =
            SunView::fitted_with_casters(to_sun, EYE, seen(), &down, FAR, 1024).expect("a view");
        for (centre, _) in [ground, caster] {
            let clip = sun.view_proj.project_point3(centre.as_vec3());
            assert!((-1e-4..=1.0 + 1e-4).contains(&clip.z), "{centre}: {clip}");
        }
        // Fitted to what the camera sees alone, the map stops at the
        // camera's box: the caster is before its near plane, where the
        // raster flattens it.
        let alone = SunView::fitted(to_sun, EYE, seen(), &down, FAR, 1024).expect("a view");
        assert!(alone.view_proj.project_point3(caster.0.as_vec3()).z < 0.0);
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

    /// The casters' depth is held while the eye moves near the ground, and
    /// changes at most once a doubling of its height.
    #[test]
    fn the_casters_depth_changes_once_a_doubling() {
        assert_eq!(casters_priced_at(2.0), casters_priced_at(3_900.0));
        assert_eq!(casters_priced_at(4_000.0), 2.0 * casters_priced_at(3_900.0));
        assert_eq!(casters_priced_at(4_000.0), casters_priced_at(7_900.0));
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

    /// The map's side follows the screen: `√(w·h)` over the ground seen,
    /// wider by what the casters add, on the ladder, and never past what
    /// the budget's bytes hold.
    #[test]
    fn the_maps_side_follows_the_screen_and_the_budget() {
        let hd = needed_side((1920, 1080), 6_000.0, 6_000.0);
        let across = (1920.0f64 * 1080.0).sqrt();
        assert!(
            f64::from(hd) >= across && f64::from(hd) < across * 2f64.powf(0.25) + 1.0,
            "{hd}"
        );
        // Twice the ground for the casters: twice the side, within a rung.
        let wide = needed_side((1920, 1080), 12_000.0, 6_000.0);
        assert!(
            f64::from(wide) >= 2.0 * across
                && f64::from(wide) < 2.0 * across * 2f64.powf(0.25) + 1.0
        );
        // A larger screen asks for more, a smaller for less.
        assert!(needed_side((3840, 2160), 6_000.0, 6_000.0) > hd);
        assert!(needed_side((640, 360), 6_000.0, 6_000.0) < hd);
        // What the bytes hold, four a texel.
        for bytes in [0u64, 3, 4, 1 << 20, 64 << 20, 12_345_678] {
            let side = u64::from(side_within(bytes, 4));
            assert!(side * side * 4 <= bytes, "{bytes}: {side}");
            assert!(bytes < 4 || side >= 1);
        }
        assert_eq!(side_within(64 << 20, 4), 4096);
    }
}
