// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The camera's lens, in photographic terms — `docs/24-camera-lens.md`.
//!
//! This module is the only place in the workspace that knows a millimetre
//! from a radian. It holds what a person says about a lens (a focal length,
//! the frame it is read against) and converts it, once, into the terms the
//! tile selection and the graphics budget consume: a field of view in
//! radians, and — as the later layers of the stack land — a culling shape
//! and a blur radius in pixels. `tuile-core` cannot depend on this crate, so
//! nothing downstream of the camera reads a millimetre (L-0).

/// The frame a focal length is read against, in millimetres.
///
/// A focal length means nothing on its own: 50 mm is a normal lens on a
/// 35 mm still frame and a long lens on a phone. Tuile therefore states the
/// frame beside the focal length, and defaults it to the 35 mm still frame,
/// 36 × 24 mm, because that is the frame photography quotes focal lengths
/// against and the one a person means when they say "a 24 mm".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    /// The frame's width, millimetres.
    pub width_mm: f64,
    /// The frame's height, millimetres — what the *vertical* field of view
    /// is read from (L-1).
    pub height_mm: f64,
}

impl Frame {
    /// The 35 mm still frame, 36 × 24 mm: the default, and what every focal
    /// length in this codebase is quoted on unless a scene says otherwise.
    pub const STILL_35MM: Frame = Frame {
        width_mm: 36.0,
        height_mm: 24.0,
    };

    /// The frame's diagonal, millimetres.
    pub fn diagonal_mm(&self) -> f64 {
        (self.width_mm * self.width_mm + self.height_mm * self.height_mm).sqrt()
    }
}

impl Default for Frame {
    fn default() -> Self {
        Frame::STILL_35MM
    }
}

/// The shortest focal length a lens is allowed, millimetres.
///
/// At 2 mm the vertical field is already 161° and `tan(fovy/2)` is 12: every
/// screen-space error is a twelfth of what a normal lens gives, the frustum
/// is all but a half-space, and the corners of a rectilinear frame are
/// stretched past anything a person would call a picture. No rectilinear
/// lens that wide exists — the widest ever made is about 12 mm — and what
/// people mean by one is a fisheye, which is a projection and not a focal
/// length (L-8).
pub const MIN_FOCAL_MM: f64 = 2.0;

/// The longest focal length a lens is allowed, millimetres. Not a limit of
/// the optics — a limit of the tile trees: past about 2 000 mm on the 35 mm
/// frame the selection asks for detail below a centimetre a texel, which no
/// source in the world answers, so the lens would ask and ask and get the
/// same tile back. L-3 says the count does not grow; it does not say the
/// data exists.
pub const MAX_FOCAL_MM: f64 = 2000.0;

/// **L-1 — a focal length is a field of view.** The vertical field of view,
/// radians, of `focal_mm` on `frame`.
///
/// ```
/// use tuile_camera::optics::{fovy_of_focal_mm, Frame};
/// // A 50 mm lens on the 35 mm still frame: the familiar 27°.
/// let fovy = fovy_of_focal_mm(50.0, Frame::STILL_35MM);
/// assert!((fovy.to_degrees() - 27.0).abs() < 0.1);
/// ```
pub fn fovy_of_focal_mm(focal_mm: f64, frame: Frame) -> f64 {
    // `clamp` carries a NaN through; a lens that is not a number is no lens,
    // and the globe's own is the one nobody chose.
    let focal = if focal_mm.is_nan() {
        focal_mm_of_fovy(crate::DEFAULT_GLOBE_FOVY, frame)
    } else {
        focal_mm.clamp(MIN_FOCAL_MM, MAX_FOCAL_MM)
    };
    2.0 * libm::atan(frame.height_mm / (2.0 * focal))
}

/// **L-1, the other way.** The focal length, millimetres, of a vertical
/// field of view on `frame`: the inverse of [`fovy_of_focal_mm`] over
/// `[MIN_FOCAL_MM, MAX_FOCAL_MM]`.
pub fn focal_mm_of_fovy(fovy_rad: f64, frame: Frame) -> f64 {
    if fovy_rad.is_nan() {
        return frame.height_mm / (2.0 * libm::tan(crate::DEFAULT_GLOBE_FOVY / 2.0));
    }
    let half = (fovy_rad / 2.0).clamp(1e-9, std::f64::consts::FRAC_PI_2 * 0.999_999);
    (frame.height_mm / (2.0 * libm::tan(half))).clamp(MIN_FOCAL_MM, MAX_FOCAL_MM)
}

/// The 35 mm equivalent focal length of a field of view: [`focal_mm_of_fovy`]
/// on [`Frame::STILL_35MM`], which is how a focal length is named.
pub fn focal_mm(fovy_rad: f64) -> f64 {
    focal_mm_of_fovy(fovy_rad, Frame::STILL_35MM)
}

/// A camera's lens, beside its field of view.
///
/// The focal length is **not** here: it is the camera's field of view, in
/// other units (L-1). What is here is everything the field of view does not
/// already say — the frame the focal length is read against, and, as the
/// stack lands, the hole (depth of field) and the mapping (rectilinear or
/// fisheye).
///
/// [`Optics::default()`] is a pinhole on the 35 mm frame: a camera with no
/// lens set draws exactly what it drew before lenses existed (L-4).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Optics {
    /// The frame focal lengths are read against.
    pub frame: Frame,
}

impl Optics {
    /// The 35 mm still frame, nothing else said.
    pub const PINHOLE_35MM: Optics = Optics {
        frame: Frame::STILL_35MM,
    };

    /// The same optics on another frame.
    pub fn on_frame(mut self, frame: Frame) -> Self {
        self.frame = frame;
        self
    }

    /// The field of view, radians, of `focal_mm` through these optics.
    pub fn fovy_of_focal_mm(&self, focal_mm: f64) -> f64 {
        fovy_of_focal_mm(focal_mm, self.frame)
    }

    /// The focal length, millimetres, of a field of view through these
    /// optics.
    pub fn focal_mm_of_fovy(&self, fovy_rad: f64) -> f64 {
        focal_mm_of_fovy(fovy_rad, self.frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **L-1 — a focal length and a field of view are one quantity.** The
    /// two conversions are inverse over the whole allowed range, and the
    /// familiar lengths land on the familiar angles.
    #[test]
    fn a_focal_length_round_trips_through_its_field_of_view() {
        for mm in [
            MIN_FOCAL_MM,
            8.0,
            14.0,
            24.0,
            35.0,
            50.0,
            85.0,
            200.0,
            600.0,
            MAX_FOCAL_MM,
        ] {
            let back = focal_mm(fovy_of_focal_mm(mm, Frame::STILL_35MM));
            assert!((back - mm).abs() < 1e-9, "{mm} mm came back as {back}");
        }
        // The lengths a photographer names, to a twentieth of a degree,
        // **vertically** — 14 mm is 81.2° high and 114° across, and it is
        // the 81.2° that L-1 reads against the frame's 24 mm height.
        for (mm, deg) in [(14.0, 81.20), (24.0, 53.13), (50.0, 26.99), (200.0, 6.867)] {
            let got = fovy_of_focal_mm(mm, Frame::STILL_35MM).to_degrees();
            assert!((got - deg).abs() < 0.05, "{mm} mm is {got}°, not {deg}°");
        }
    }

    /// **The globe's default field is a 38 mm lens, not the 60 mm its own
    /// documentation called it.**
    ///
    /// [`crate::DEFAULT_GLOBE_FOVY`] is 35° *vertical*, and 35° vertical on
    /// a 24 mm frame height is 38 mm. "Around a 60 mm" reads the same 35° as
    /// a **horizontal** field (57 mm) or as a diagonal (69 mm) — which is
    /// how a focal length is loosely talked about, and exactly the ambiguity
    /// L-1 exists to remove: a focal length is read against the frame's
    /// *height*, because `fovy` is vertical.
    ///
    /// The picture did not change and no default moved. What moved is the
    /// name: the globe is framed at 38 mm, whose horizontal field is that of
    /// a 57 mm, which is still the slightly-long lens aerial imagery is shot
    /// at. This test is the pin.
    #[test]
    fn the_globes_default_field_is_a_thirty_eight_millimetre_lens() {
        let mm = focal_mm(crate::DEFAULT_GLOBE_FOVY);
        assert!((mm - 38.06).abs() < 0.05, "{mm} mm");
        // The horizontal field of the same lens is a 57 mm's, which is where
        // "around a 60 mm" came from.
        let across = focal_mm_of_fovy(
            crate::DEFAULT_GLOBE_FOVY,
            Frame {
                width_mm: 36.0,
                height_mm: 36.0,
            },
        );
        assert!((across - 57.09).abs() < 0.05, "{across} mm");
    }

    /// A focal length outside the range is clamped rather than turned into
    /// a field of view that is not a number.
    #[test]
    fn an_impossible_focal_length_is_clamped_not_infinite() {
        for mm in [0.0, -50.0, 1e12, f64::NAN] {
            let fovy = fovy_of_focal_mm(mm, Frame::STILL_35MM);
            assert!(fovy.is_finite() && fovy > 0.0, "{mm} mm gave {fovy}");
            assert!(fovy < std::f64::consts::PI, "{mm} mm gave {fovy}");
        }
        for fovy in [0.0, -1.0, std::f64::consts::PI, f64::NAN] {
            let mm = focal_mm(fovy);
            assert!(
                (MIN_FOCAL_MM..=MAX_FOCAL_MM).contains(&mm),
                "{fovy} rad gave {mm} mm"
            );
        }
    }

    /// A longer frame is a wider field at the same focal length: a focal
    /// length means nothing without the frame beside it.
    #[test]
    fn the_frame_decides_what_a_focal_length_means() {
        let phone = Frame {
            width_mm: 5.76,
            height_mm: 4.29,
        };
        let wide = fovy_of_focal_mm(24.0, Frame::STILL_35MM);
        let narrow = fovy_of_focal_mm(24.0, phone);
        assert!(narrow < wide / 4.0, "{narrow} vs {wide}");
        // The same *angle* is a much shorter lens on the small frame.
        assert!(focal_mm_of_fovy(wide, phone) < 5.0);
    }

    /// **L-4 — a lens nobody set is no lens.** The default optics are the
    /// 35 mm frame and nothing else, and they convert a field of view to
    /// itself.
    #[test]
    fn default_optics_change_no_field_of_view() {
        let optics = Optics::default();
        assert_eq!(optics, Optics::PINHOLE_35MM);
        assert_eq!(optics.frame, Frame::STILL_35MM);
        assert!(optics.projection.is_rectilinear());
        let fovy = crate::DEFAULT_GLOBE_FOVY;
        let there_and_back = optics.fovy_of_focal_mm(optics.focal_mm_of_fovy(fovy));
        assert!((there_and_back - fovy).abs() < 1e-12);
    }

    /// **L-8 — the four mappings are the four mappings**, and not a
    /// distortion parameter dressed up.
    ///
    /// Checked against the textbook radii at the angles their names come
    /// from: every one of them is `f·θ`-ish near the axis (a lens is a lens
    /// where it is nearly flat) and they part company at the rim, which is
    /// the whole reason a person chooses between them.
    #[test]
    fn the_named_mappings_are_the_radii_their_names_mean() {
        let deg = |d: f64| f64::to_radians(d);
        // At 90° off the axis: θ = π/2, 2 sin(45°) = √2, 2 tan(45°) = 2,
        // sin(90°) = 1.
        for (mapping, at_90) in [
            (Fisheye::Equidistant, std::f64::consts::FRAC_PI_2),
            (Fisheye::Equisolid, std::f64::consts::SQRT_2),
            (Fisheye::Stereographic, 2.0),
            (Fisheye::Orthographic, 1.0),
        ] {
            let got = mapping.radius_over_focal(deg(90.0));
            assert!(
                (got - at_90).abs() < 1e-12,
                "{} gave {got} at 90°, not {at_90}",
                mapping.name()
            );
        }
        // Near the axis every mapping is `f·θ` to within a thousandth: a
        // fisheye of a narrow field is a lens, not a gimmick.
        for mapping in Fisheye::ALL {
            let theta = deg(2.0);
            let got = mapping.radius_over_focal(theta);
            assert!(
                (got / theta - 1.0).abs() < 1e-3,
                "{} is not flat near the axis: {got} vs {theta}",
                mapping.name()
            );
        }
        // The inverse is the inverse, over each mapping's own range.
        for mapping in Fisheye::ALL {
            for i in 0..=20 {
                let theta = mapping.max_half_angle_rad() * f64::from(i) / 20.0;
                let back = mapping.theta_of_radius_over_focal(mapping.radius_over_focal(theta));
                assert!(
                    (back - theta).abs() < 1e-9,
                    "{} sent {theta} back as {back}",
                    mapping.name()
                );
            }
        }
    }

    /// **The field may pass 180°, which is the whole point.**
    ///
    /// A rectilinear lens cannot: `tan(π/2)` is not a number, and
    /// [`MIN_FOCAL_MM`]'s own documentation says the widest rectilinear lens
    /// ever made is about 12 mm. Two of the four mappings reach a whole
    /// sphere; orthographic reaches exactly 180° and no further, by its own
    /// arithmetic and not by policy.
    #[test]
    fn a_fisheye_passes_a_hundred_and_eighty_degrees_where_a_flat_lens_cannot() {
        let full = LensProjection::fisheye(
            Fisheye::Equidistant,
            std::f64::consts::TAU,
            ImageCircle::Inscribed,
        );
        assert_eq!(full.fov_rad().map(f64::to_degrees), Some(360.0));
        let wide = LensProjection::fisheye(
            Fisheye::Stereographic,
            f64::to_radians(250.0),
            ImageCircle::Inscribed,
        );
        assert!(wide.fov_rad().expect("a field") > std::f64::consts::PI);
        // Orthographic stops at 180°, because `sin θ` turns over.
        let ortho = LensProjection::fisheye(
            Fisheye::Orthographic,
            f64::to_radians(300.0),
            ImageCircle::Inscribed,
        );
        let held = ortho.fov_rad().expect("a field").to_degrees();
        assert!((held - 180.0).abs() < 1e-9, "orthographic held {held}°");
        // Nothing a person or a URL can write leaves the range.
        for fov in [0.0, -1.0, f64::NAN, f64::INFINITY, 1.0e9] {
            for mapping in Fisheye::ALL {
                let p = LensProjection::fisheye(mapping, fov, ImageCircle::Inscribed);
                let f = p.fov_rad().expect("a field");
                assert!(
                    f.is_finite() && f > 0.0 && f <= std::f64::consts::TAU,
                    "{} took {fov} to {f}",
                    mapping.name()
                );
            }
        }
    }

    /// **L-9 — the stretch, and why it is capped.**
    ///
    /// The scale at the centre is `f` for all four; away from it the image
    /// stretches, and the largest stretch over the field is what the
    /// selection is priced at so no part of the frame is under-refined. The
    /// figures are the ones `docs/24-camera-lens.md` §4 now carries.
    #[test]
    fn the_stretch_is_flat_at_the_centre_and_named_at_the_rim() {
        for mapping in Fisheye::ALL {
            let near_axis = mapping.stretch_at(f64::to_radians(0.5));
            assert!(
                (near_axis - 1.0).abs() < 1e-3,
                "{} stretches {near_axis} on the axis",
                mapping.name()
            );
        }
        let at_90 = f64::to_radians(90.0);
        // equidistant: (π/2)/sin(π/2) = 1.5708
        assert!((Fisheye::Equidistant.stretch_at(at_90) - 1.5708).abs() < 1e-3);
        // equisolid: 1/cos(45°) = √2
        assert!((Fisheye::Equisolid.stretch_at(at_90) - std::f64::consts::SQRT_2).abs() < 1e-6);
        // stereographic: 1/cos²(45°) = 2
        assert!((Fisheye::Stereographic.stretch_at(at_90) - 2.0).abs() < 1e-9);
        // orthographic: flat, everywhere.
        assert!((Fisheye::Orthographic.stretch_at(at_90) - 1.0).abs() < 1e-12);
        // It grows with the field, and never becomes "not a number" however
        // wide the field gets — which is what the cap needs to bite on.
        for mapping in Fisheye::ALL {
            let mut last = 0.0;
            for deg in [10.0, 60.0, 120.0, 179.0, 180.0, 360.0] {
                let s = mapping.stretch_at(f64::to_radians(deg) / 2.0);
                assert!(
                    s.is_finite() && s >= 1.0,
                    "{} at {deg}°: {s}",
                    mapping.name()
                );
                assert!(s >= last - 1e-9, "{} fell at {deg}°", mapping.name());
                last = s;
            }
        }
    }

    /// **L-0 — what crosses into the core is a cone and a scale, and
    /// nothing else.**
    ///
    /// And the property that says the conversion is right rather than merely
    /// typed: **as the field narrows, a fisheye's price converges on the
    /// rectilinear lens's of the same field.** A fisheye of two degrees is a
    /// telephoto through a curved mapping, and it had better cost what the
    /// telephoto costs, or the scale is out by a factor nobody would notice
    /// until a film came back soft.
    #[test]
    fn a_narrow_fisheye_is_priced_as_the_flat_lens_of_the_same_field() {
        use tuile_core::traversal::Projection;
        let viewport = glam::dvec2(1024.0, 1024.0);
        // A rectilinear camera's focal in pixels per unit of tangent.
        let flat_focal_px = |fov: f64| (viewport.y / 2.0) / libm::tan(fov / 2.0);
        for deg in [2.0, 5.0, 10.0] {
            let fov = f64::to_radians(deg);
            for mapping in Fisheye::ALL {
                let lens = LensProjection::fisheye(mapping, fov, ImageCircle::Inscribed);
                let Projection::Radial {
                    focal_px_per_rad, ..
                } = lens.for_selection(viewport, fov)
                else {
                    panic!("{} gave no radial projection", mapping.name());
                };
                let flat = flat_focal_px(fov);
                assert!(
                    (focal_px_per_rad / flat - 1.0).abs() < 0.02,
                    "{} at {deg}° prices at {focal_px_per_rad} where the flat lens \
                     prices at {flat}",
                    mapping.name()
                );
            }
        }
        // And a rectilinear lens converts to the core's rectilinear, with no
        // cone and no scale: a camera that says nothing says nothing.
        assert_eq!(
            LensProjection::Rectilinear.for_selection(viewport, 0.6),
            Projection::Rectilinear
        );
    }

    /// The scale is capped, so a 170° stereographic fisheye asks for two
    /// levels more detail and not seven — the rim is under-refined, never
    /// absent, and the middle of the frame is not refined for it.
    #[test]
    fn the_rims_stretch_buys_two_levels_at_the_most() {
        use tuile_core::traversal::{Projection, RADIAL_STRETCH_MAX};
        let viewport = glam::dvec2(1024.0, 1024.0);
        let scale = |mapping: Fisheye, deg: f64| {
            let fov = f64::to_radians(deg);
            match LensProjection::fisheye(mapping, fov, ImageCircle::Inscribed)
                .for_selection(viewport, fov)
            {
                Projection::Radial {
                    focal_px_per_rad, ..
                } => focal_px_per_rad,
                Projection::Rectilinear => panic!("no radial projection"),
            }
        };
        // Uncapped, stereographic at 340° would magnify the rim 131-fold.
        let at_centre = |mapping: Fisheye, deg: f64| {
            let half = f64::to_radians(deg) / 2.0;
            let half = half.min(mapping.max_half_angle_rad());
            (viewport.y / 2.0) / mapping.radius_over_focal(half)
        };
        for mapping in Fisheye::ALL {
            for deg in [90.0, 180.0, 300.0, 360.0] {
                let got = scale(mapping, deg);
                let centre = at_centre(mapping, deg);
                assert!(
                    got <= centre * RADIAL_STRETCH_MAX * (1.0 + 1e-9),
                    "{} at {deg}° priced {got} against a centre of {centre}",
                    mapping.name()
                );
                assert!(got >= centre * (1.0 - 1e-9));
            }
        }
    }

    /// The two shapes a fisheye is made in, and what each does to the frame.
    #[test]
    fn the_image_circle_is_inscribed_or_on_the_diagonal() {
        let (w, h) = (1600.0, 900.0);
        let inscribed = ImageCircle::Inscribed.radius_px(w, h);
        let diagonal = ImageCircle::Diagonal.radius_px(w, h);
        assert!((inscribed - 450.0).abs() < 1e-9, "{inscribed}");
        assert!((diagonal - w.hypot(h) / 2.0).abs() < 1e-9, "{diagonal}");
        // The diagonal circle fills the frame, so it is the larger of the
        // two, and it reaches the stated field only at the corners.
        assert!(diagonal > inscribed);
        // A square frame is the one case the two nearly meet: √2 apart.
        let square = (
            ImageCircle::Inscribed.radius_px(1000.0, 1000.0),
            ImageCircle::Diagonal.radius_px(1000.0, 1000.0),
        );
        assert!((square.1 / square.0 - std::f64::consts::SQRT_2).abs() < 1e-9);
        // A viewport of nothing is not a division by zero.
        for c in [ImageCircle::Inscribed, ImageCircle::Diagonal] {
            assert!(c.radius_px(0.0, 0.0).is_finite() && c.radius_px(0.0, 0.0) > 0.0);
        }
    }

    /// **L-4, on the camera's side: a camera with no mapping builds the view
    /// it always built — the same object, field for field.**
    ///
    /// `view_state_through(v, Optics::default())` must be
    /// `view_state(v)` and not merely something that selects the same tiles,
    /// because every film, bake and scene goes through it and the owner's
    /// standing condition on this stack is that none of them move.
    #[test]
    fn a_camera_with_no_mapping_builds_the_view_it_always_built() {
        let camera = crate::GlobeCamera::from_geodetic(
            f64::to_radians(44.89),
            f64::to_radians(-0.52),
            3_000.0,
            0.4,
            0.7,
            crate::DEFAULT_GLOBE_FOVY,
        );
        let viewport = glam::dvec2(1440.0, 900.0);
        let plain = camera.view_state(viewport);
        let through = camera.view_state_through(viewport, Optics::default());
        assert!(through.same_as(&plain));
        assert_eq!(through.projection(), plain.projection());
        assert_eq!(through.frustum(), plain.frustum());
        assert_eq!(through.focal_px(), plain.focal_px());
        assert_eq!(through.cone(), None);
        // And a fisheye is a different view, or none of this was worth
        // doing.
        let fisheye = camera.view_state_through(
            viewport,
            Optics::default().as_fisheye(
                Fisheye::Equidistant,
                std::f64::consts::PI,
                ImageCircle::Inscribed,
            ),
        );
        assert!(!fisheye.same_as(&plain));
        assert!(fisheye.cone().is_some());
        assert_eq!(fisheye.position(), plain.position());
        assert_eq!(fisheye.direction(), plain.direction());
    }

    /// A mapping and a circle cross a link by name and come back.
    #[test]
    fn a_mapping_round_trips_through_its_name() {
        for mapping in Fisheye::ALL {
            assert_eq!(Fisheye::named(mapping.name()), Some(mapping));
            assert_eq!(
                Fisheye::named(&mapping.name().to_uppercase()),
                Some(mapping)
            );
        }
        for circle in [ImageCircle::Inscribed, ImageCircle::Diagonal] {
            assert_eq!(ImageCircle::named(circle.name()), Some(circle));
        }
        for bad in ["", "fish", "rectilinear", "equi"] {
            assert_eq!(Fisheye::named(bad), None, "{bad}");
        }
    }
}
