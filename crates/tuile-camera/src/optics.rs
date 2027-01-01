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
        let fovy = crate::DEFAULT_GLOBE_FOVY;
        let there_and_back = optics.fovy_of_focal_mm(optics.focal_mm_of_fovy(fovy));
        assert!((there_and_back - fovy).abs() < 1e-12);
    }
}
