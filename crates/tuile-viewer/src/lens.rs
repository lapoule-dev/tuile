// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The viewer's lens: the person's choice of optics, live
//! (`docs/24-camera-lens.md` §5).
//!
//! Every viewer reads it the same way, as [`crate::sea`] and
//! [`crate::lighting`] are read: what was said for this session (`--lens`, a
//! page's option, the phone's settings page), else the person's last choice
//! (the menu, `tuile://lens?focal=85`), else the globe's own 38 mm.
//!
//! # Why the menu holds stops and not a slider
//!
//! There is no slider anywhere in this viewer, and there cannot be one in
//! the place the lens belongs: the menus of every platform are built from
//! one [`crate::menu::Entry`], whose three shapes are an item, a separator
//! and a note, and on macOS they become a `muda` menu bar, which holds no
//! control of any kind. A slider would be a fifth surface — a panel — and a
//! panel is not where a person reaches for a lens.
//!
//! So the lens is continuous where a lens is actually racked, and named
//! where a value has to be exact:
//!
//! - **continuous** — `Alt` with the wheel or the trackpad racks the focal
//!   length under the pointer, every frame, the way `Alt` with a zoom ring
//!   racks a real one; and `G` / `H` held down repeat, as `E` / `R` do for
//!   the clock. Nothing steps: [`Lens::racked_by`] is a ratio, so a rack is
//!   smooth at 14 mm and at 600 mm alike.
//! - **named** — the menu lists [`STOPS`], the focal lengths a photographer
//!   asks for by name, with a mark beside the one in use; and
//!   `tuile://lens?focal=137.5`, `--lens focal=137.5` and the scripting
//!   dictionary's `focal length` take any value at all.
//!
//! # The mapping, and why the rack racks it too
//!
//! A fisheye is a **mapping** and not a focal length (L-8), so it is a
//! choice and it sits in the menu beside the stops: equidistant, equisolid,
//! stereographic, orthographic, or the rectilinear lens the globe has always
//! had. Its field of view is a second continuous value, and it is the one
//! that goes past 180° — the thing no focal length can reach.
//!
//! The field does **not** get a second gesture. `Alt` with the wheel, and
//! `G` / `H`, rack *the lens in use*: with a fisheye on they move the field,
//! with no fisheye they move the focal length ([`Lens::racked_by`]). One
//! gesture in one place, whichever lens a person is wearing — and the focal
//! length underneath is untouched, so switching the mapping off comes back
//! to the framing they had.
//!
//! Nothing here is a restart and nothing is per-device: the field of view
//! *is* the focal length (L-1), so a change needs no propagation beyond the
//! camera, and L-3 is what makes a rack affordable enough to put under a
//! wheel — the tile count on screen does not follow the focal length, so
//! racking from 14 mm to 600 mm asks for different tiles, not more of them.

/// The focal lengths the menu names, millimetres on the 35 mm still frame:
/// the ladder a photographer asks for, from the widest rectilinear lens
/// anyone makes to a long telephoto.
///
/// A ladder, not a range: the menu needs names, and these are the names.
/// Anything between two of them is reachable by the wheel, by the URL and by
/// the dictionary — the ladder bounds nothing.
pub const STOPS: [f64; 9] = [14.0, 24.0, 35.0, 38.0, 50.0, 85.0, 135.0, 200.0, 400.0];

/// How much one press of `G` or `H` moves the focal length, as a ratio.
///
/// A ratio and not a step, because a lens is logarithmic: 5 mm is a third of
/// a 14 mm lens and a hundredth of a 400 mm one. A twelfth of an octave —
/// the semitone — is fine enough that a held key reads as a rack and coarse
/// enough that a single press is visible.
pub const RACK_PER_PRESS: f64 = 1.059_463_094_359_295_3;

/// How much one notch of the wheel moves it, as a ratio: a fifth of a press,
/// so a trackpad's flick is a rack and not a jump.
pub const RACK_PER_NOTCH: f64 = 1.011_619_440_260_757_3;

/// The fields of view the menu names for a fisheye, degrees.
///
/// A ladder, like [`STOPS`], and for the same reason: the menu needs names.
/// 180° is the fisheye every fisheye measurement is made with; 220° is the
/// widest a circular fisheye is actually manufactured at; 360° is every
/// direction at once, which only a mapping and not a lens can give, and
/// which is the clearest demonstration that the field is not bounded by
/// 180° any more.
pub const FIELD_STOPS: [f64; 6] = [120.0, 150.0, 180.0, 220.0, 270.0, 360.0];

/// The field a fisheye opens at when a person switches one on without
/// saying a field: the canonical one.
pub const DEFAULT_FISHEYE_FOV_DEG: f64 = 180.0;

/// The person's choice of optics.
///
/// Said as `focal=<millimetres>`, the keys that follow as the stack above
/// this one lands. The default is the globe's own field
/// ([`tuile_camera::DEFAULT_GLOBE_FOVY`], a 38 mm lens), so a session that
/// says nothing is framed exactly as it always was (L-4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lens {
    /// The focal length, millimetres on the 35 mm still frame. The camera's
    /// field of view in other units (L-1), clamped to
    /// [`tuile_camera::optics::MIN_FOCAL_MM`] …
    /// [`tuile_camera::optics::MAX_FOCAL_MM`].
    ///
    /// Kept even while a fisheye is on, and untouched by it: a fisheye's
    /// field is its own quantity, and switching the mapping off comes back
    /// to the framing the person had.
    pub focal_mm: f64,
    /// How directions become image points (L-8):
    /// [`tuile_camera::optics::LensProjection::Rectilinear`] unless the
    /// person asked for a fisheye, which is what every session opens at and
    /// what every film bakes.
    pub projection: Projection,
}

/// The mapping, as the viewer says it — `tuile-camera`'s, re-exported so the
/// viewer's surfaces have one name for it.
pub use tuile_camera::optics::{Fisheye, ImageCircle, LensProjection as Projection};

impl Default for Lens {
    fn default() -> Self {
        Self {
            focal_mm: tuile_camera::optics::focal_mm(tuile_camera::DEFAULT_GLOBE_FOVY),
            projection: Projection::Rectilinear,
        }
    }
}

impl Lens {
    /// The lens of a field of view, radians: what the running camera is
    /// wearing.
    pub fn of_fovy(fovy_rad: f64) -> Self {
        Self {
            focal_mm: tuile_camera::optics::focal_mm(fovy_rad),
            projection: Projection::Rectilinear,
        }
    }

    /// The same lens with a stated mapping: one of the four fisheye
    /// mappings, or `None` for the rectilinear one the globe has always had.
    ///
    /// Switching a fisheye **on** keeps the field it had, or opens at
    /// [`DEFAULT_FISHEYE_FOV_DEG`]; switching it **off** keeps nothing,
    /// because there is nothing to keep — the rectilinear field is the focal
    /// length, which was never touched.
    pub fn with_mapping(self, mapping: Option<Fisheye>) -> Self {
        let Some(mapping) = mapping else {
            return Self {
                projection: Projection::Rectilinear,
                ..self
            };
        };
        let fov = self
            .field_deg()
            .unwrap_or(DEFAULT_FISHEYE_FOV_DEG)
            .to_radians();
        Self {
            projection: Projection::fisheye(mapping, fov, self.circle()),
            ..self
        }
    }

    /// The same lens at a stated field of view, degrees. A rectilinear lens
    /// has no field to state here — its field *is* its focal length (L-1) —
    /// so this turns one into an equidistant fisheye, which is what a person
    /// asking for a 200° field has asked for.
    pub fn at_field_deg(self, deg: f64) -> Self {
        let mapping = self.mapping().unwrap_or_default();
        Self {
            projection: Projection::fisheye(mapping, deg.to_radians(), self.circle()),
            ..self
        }
    }

    /// The same lens with the image circle inscribed in the frame, or on its
    /// diagonal. Ignored by a rectilinear lens, which has no image circle.
    pub fn with_circle(self, circle: ImageCircle) -> Self {
        match self.projection {
            Projection::Rectilinear => self,
            Projection::Fisheye {
                mapping,
                half_angle_rad,
                ..
            } => Self {
                projection: Projection::Fisheye {
                    mapping,
                    half_angle_rad,
                    circle,
                },
                ..self
            },
        }
    }

    /// The next mapping round the ring: rectilinear, then the four a
    /// fisheye is made in, then rectilinear again. What `M` asks for, and
    /// the reason it is a ring and not a toggle — there are five, and a
    /// person comparing stereographic with equidistant wants one key.
    pub fn next_mapping(self) -> Self {
        let next = match self.mapping() {
            None => Some(Fisheye::ALL[0]),
            Some(here) => {
                let at = Fisheye::ALL.iter().position(|m| *m == here).unwrap_or(0);
                Fisheye::ALL.get(at + 1).copied()
            }
        };
        self.with_mapping(next)
    }

    /// The mapping in use; `None` for the rectilinear lens.
    pub fn mapping(self) -> Option<Fisheye> {
        match self.projection {
            Projection::Rectilinear => None,
            Projection::Fisheye { mapping, .. } => Some(mapping),
        }
    }

    /// The fisheye's field of view, degrees; `None` for a rectilinear lens,
    /// whose field is its focal length.
    pub fn field_deg(self) -> Option<f64> {
        self.projection.fov_rad().map(f64::to_degrees)
    }

    /// Where the image circle meets the frame; the default for a
    /// rectilinear lens, which has none.
    pub fn circle(self) -> ImageCircle {
        match self.projection {
            Projection::Fisheye { circle, .. } => circle,
            Projection::Rectilinear => ImageCircle::default(),
        }
    }

    /// The optics a camera builds its view through
    /// ([`tuile_camera::GlobeCamera::view_state_through`]): the frame, and
    /// this lens's mapping.
    pub fn optics(self) -> tuile_camera::optics::Optics {
        tuile_camera::optics::Optics::default().with_projection(self.projection)
    }

    /// The field of view this lens gives, radians — what every consumer
    /// downstream reads, and the only thing a focal change propagates (L-1,
    /// L-2).
    pub fn fovy(self) -> f64 {
        tuile_camera::optics::fovy_of_focal_mm(
            self.focal_mm,
            tuile_camera::optics::Frame::STILL_35MM,
        )
    }

    /// The same lens at `focal_mm`, held inside the allowed range.
    pub fn at_focal_mm(self, focal_mm: f64) -> Self {
        Self {
            focal_mm: tuile_camera::optics::focal_mm(tuile_camera::optics::fovy_of_focal_mm(
                focal_mm,
                tuile_camera::optics::Frame::STILL_35MM,
            )),
            ..self
        }
    }

    /// The same lens racked by a ratio: above 1 longer, under 1 wider.
    /// Continuous, so a wheel and a held key rack the same way at any focal
    /// length.
    ///
    /// **A rack racks the lens in use.** With a fisheye on, the gesture is
    /// the same gesture and it moves the *field*, because that is what the
    /// lens a person is wearing is racked by; the focal length underneath is
    /// untouched and comes back when the mapping goes off. One ratio, one
    /// gesture, either lens — which is the only way `Alt` with the wheel can
    /// stay the one place a person reaches for the lens.
    pub fn racked_by(self, ratio: f64) -> Self {
        if !(ratio.is_finite() && ratio > 0.0) {
            return self;
        }
        match self.field_deg() {
            // Above 1 is *longer*, and a longer lens is a narrower field:
            // the ratio inverts, so the wheel turns the same way for the
            // same effect under either mapping.
            Some(deg) => self.at_field_deg(deg / ratio),
            None => self.at_focal_mm(self.focal_mm * ratio),
        }
    }

    /// The nearest named stop at or past the lens in use, `longer` away;
    /// the end of the ladder keeps racking by [`RACK_PER_PRESS`], so the
    /// ladder names stops without bounding the lens.
    ///
    /// With a fisheye on the ladder is [`FIELD_STOPS`] and `longer` narrows
    /// the field, so `G` opens and `H` closes whatever lens is in use.
    pub fn next_stop(self, longer: bool) -> Self {
        if let Some(deg) = self.field_deg() {
            // Longer is narrower: the ladder is walked the other way.
            let found = if longer {
                FIELD_STOPS.iter().rev().copied().find(|s| *s < deg * 0.999)
            } else {
                FIELD_STOPS.iter().copied().find(|s| *s > deg * 1.001)
            };
            return match found {
                Some(stop) => self.at_field_deg(stop),
                None => self.racked_by(if longer {
                    RACK_PER_PRESS
                } else {
                    1.0 / RACK_PER_PRESS
                }),
            };
        }
        let here = self.focal_mm;
        // A hair of slack, so a stop in use steps off itself.
        let found = if longer {
            STOPS.iter().copied().find(|s| *s > here * 1.001)
        } else {
            STOPS.iter().rev().copied().find(|s| *s < here * 0.999)
        };
        match found {
            Some(stop) => self.at_focal_mm(stop),
            None => self.racked_by(if longer {
                RACK_PER_PRESS
            } else {
                1.0 / RACK_PER_PRESS
            }),
        }
    }

    /// Whether this lens is at the named stop `mm`, for the menu's mark. A
    /// fisheye is at no focal stop: its field is not a focal length.
    pub fn at_stop(self, mm: f64) -> bool {
        self.mapping().is_none() && (self.focal_mm - mm).abs() < 0.5
    }

    /// Whether this lens is at the named field `deg`, for the menu's mark.
    pub fn at_field(self, deg: f64) -> bool {
        self.field_deg()
            .is_some_and(|here| (here - deg).abs() < 0.5)
    }

    /// `focal=<millimetres>`, or a bare number of millimetres. Anything else
    /// is the sentence that says what it takes.
    pub fn named(text: &str) -> Result<Self, String> {
        let text = text.trim().to_ascii_lowercase();
        if text.is_empty() {
            return Err("a lens is focal=<millimetres>".to_owned());
        }
        text.split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .try_fold(Self::default(), Self::with)
    }

    /// The same with one `key=value` said.
    fn with(self, part: &str) -> Result<Self, String> {
        let (key, value) = match part.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            // A bare number is the focal length: `tuile://lens?focal=85` is
            // already keyed, and `--lens 85` should not need saying twice.
            // A bare mapping is the mapping, for the same reason.
            None if Fisheye::named(part).is_some() => ("mapping", part),
            None => ("focal", part),
        };
        let trimmed = value.trim_end_matches("mm").trim_end_matches('°');
        let trimmed = trimmed.trim_end_matches("deg").trim();
        let number = trimmed.parse::<f64>().ok().filter(|n| n.is_finite());
        match (key, number) {
            ("focal", Some(mm)) if mm > 0.0 => Ok(self.at_focal_mm(mm)),
            ("focal", _) => Err(format!(
                "a focal length is millimetres above 0, not {value:?}"
            )),
            // `mapping=rectilinear` is how a link says the fisheye is off,
            // so a framing with no fisheye comes back from its link exactly.
            ("mapping", _) if value.eq_ignore_ascii_case("rectilinear") => {
                Ok(self.with_mapping(None))
            }
            ("mapping", _) => match Fisheye::named(value) {
                Some(mapping) => Ok(self.with_mapping(Some(mapping))),
                None => Err(format!(
                    "a mapping is rectilinear, equidistant, equisolid, \
                     stereographic or orthographic, not {value:?}"
                )),
            },
            ("field", Some(deg)) if deg > 0.0 => Ok(self.at_field_deg(deg)),
            ("field", _) => Err(format!("a field is degrees above 0, not {value:?}")),
            ("circle", _) => match ImageCircle::named(value) {
                Some(circle) => Ok(self.with_circle(circle)),
                None => Err(format!(
                    "an image circle is inscribed or diagonal, not {value:?}"
                )),
            },
            _ => Err(format!(
                "a lens takes focal=, mapping=, field= or circle=, not {part:?}"
            )),
        }
    }

    /// What [`Lens::named`] reads back.
    ///
    /// The focal length is always written, fisheye or not, because it is
    /// what the lens comes back to when the mapping goes off; the mapping,
    /// the field and the image circle only when there is a fisheye, so a
    /// rectilinear lens's name is the name it always was.
    pub fn name(self) -> String {
        // Two decimals: a rack by a twelfth of an octave moves a 14 mm lens
        // by 0.8 mm, and a link to a racked view has to come back to it.
        let focal = format!("focal={:.2}", self.focal_mm);
        match (self.mapping(), self.field_deg()) {
            (Some(mapping), Some(deg)) => format!(
                "{focal},mapping={},field={deg:.2},circle={}",
                mapping.name(),
                self.circle().name()
            ),
            _ => focal,
        }
    }

    /// Whether the person has changed anything.
    pub fn is_default(self) -> bool {
        self == Self::default()
    }
}

/// The lens this session runs with: what was said for it, else the person's
/// last choice, else the globe's own — the order every viewer setting
/// follows.
pub fn chosen(said: Option<Lens>, kept: Option<Lens>) -> Lens {
    said.or(kept).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **L-4 — a lens nobody set is the field the globe always had.** The
    /// default lens's field of view is `DEFAULT_GLOBE_FOVY` to the bit, so a
    /// session that says nothing is framed exactly as before.
    #[test]
    fn the_default_lens_is_the_globes_own_field() {
        let fovy = Lens::default().fovy();
        assert!(
            (fovy - tuile_camera::DEFAULT_GLOBE_FOVY).abs() < 1e-12,
            "{fovy} vs {}",
            tuile_camera::DEFAULT_GLOBE_FOVY
        );
        assert!(Lens::default().is_default());
        assert!((Lens::default().focal_mm - 38.06).abs() < 0.05);
    }

    /// A rack is a ratio, so it moves the same *proportion* at any focal
    /// length — which is what makes one gesture work from 14 mm to 400 mm —
    /// and it never leaves the allowed range however long it is held.
    #[test]
    fn a_rack_is_proportional_and_stays_in_range() {
        let lens = Lens::default();
        let longer = lens.racked_by(2.0);
        assert!((longer.focal_mm - lens.focal_mm * 2.0).abs() < 1e-9);
        assert!((longer.racked_by(0.5).focal_mm - lens.focal_mm).abs() < 1e-9);
        // Held down for a thousand frames, either way.
        let mut far = lens;
        for _ in 0..1000 {
            far = far.racked_by(RACK_PER_PRESS);
        }
        assert_eq!(far.focal_mm, tuile_camera::optics::MAX_FOCAL_MM);
        let mut near = lens;
        for _ in 0..1000 {
            near = near.racked_by(1.0 / RACK_PER_PRESS);
        }
        assert_eq!(near.focal_mm, tuile_camera::optics::MIN_FOCAL_MM);
        // And nothing a gesture can produce moves it at all.
        for ratio in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(lens.racked_by(ratio), lens);
        }
    }

    /// The ladder names stops without bounding the lens: stepping past
    /// either end keeps racking.
    #[test]
    fn the_stops_are_names_not_a_range() {
        let mut lens = Lens::default().at_focal_mm(STOPS[0]);
        for stop in STOPS.iter().skip(1) {
            lens = lens.next_stop(true);
            assert!(lens.at_stop(*stop), "{} is not {stop}", lens.focal_mm);
        }
        // Past the longest stop it keeps going, by a press.
        let past = lens.next_stop(true);
        assert!(past.focal_mm > STOPS[STOPS.len() - 1], "{}", past.focal_mm);
        // And back down the ladder.
        let mut lens = Lens::default().at_focal_mm(STOPS[STOPS.len() - 1]);
        for stop in STOPS.iter().rev().skip(1) {
            lens = lens.next_stop(false);
            assert!(lens.at_stop(*stop), "{} is not {stop}", lens.focal_mm);
        }
        assert!(lens.next_stop(false).focal_mm < STOPS[0]);
    }

    /// A lens crosses a link and comes back to the same framing, including
    /// one racked to a value no stop names.
    #[test]
    fn a_lens_round_trips_through_its_name() {
        for lens in [
            Lens::default(),
            Lens::default().at_focal_mm(85.0),
            Lens::default()
                .racked_by(RACK_PER_NOTCH)
                .racked_by(RACK_PER_NOTCH),
            Lens::default().at_focal_mm(tuile_camera::optics::MAX_FOCAL_MM),
        ] {
            let back = Lens::named(&lens.name()).expect("a lens");
            assert!(
                (back.focal_mm - lens.focal_mm).abs() < 0.01,
                "{} came back as {}",
                lens.name(),
                back.focal_mm
            );
        }
        // The shapes a person and a phone's settings page write.
        assert!(Lens::named("85").expect("a lens").at_stop(85.0));
        assert!(Lens::named("85mm").expect("a lens").at_stop(85.0));
        assert!(Lens::named("focal=85 mm").expect("a lens").at_stop(85.0));
        // And what is refused, with a sentence.
        for bad in ["", "focal=", "focal=0", "focal=wide", "aperture=2.8"] {
            let why = Lens::named(bad).expect_err(bad);
            assert!(!why.is_empty(), "{bad}");
        }
    }

    /// **L-8 in the viewer — a fisheye is a choice, and the field is the
    /// thing that passes 180°.**
    ///
    /// Also the property the owner asked for in plain words: switching the
    /// mapping off comes back to the framing that was there, because the
    /// focal length was never touched.
    #[test]
    fn a_fisheye_goes_on_and_comes_off_without_moving_the_framing() {
        let flat = Lens::default().at_focal_mm(85.0);
        assert_eq!(flat.mapping(), None);
        assert_eq!(flat.field_deg(), None);
        let fisheye = flat.with_mapping(Some(Fisheye::Equidistant));
        assert_eq!(fisheye.mapping(), Some(Fisheye::Equidistant));
        assert!((fisheye.field_deg().expect("a field") - DEFAULT_FISHEYE_FOV_DEG).abs() < 1e-9);
        // The focal length is untouched, and switching off comes back to it.
        assert_eq!(fisheye.focal_mm, flat.focal_mm);
        assert_eq!(fisheye.with_mapping(None), flat);
        // A field past 180° is the whole point, and no focal length reaches
        // it.
        let wide = fisheye.at_field_deg(270.0);
        assert!(wide.field_deg().expect("a field") > 180.0);
        assert_eq!(wide.focal_mm, flat.focal_mm);
        // The mapping changes without moving the field.
        let other = wide.with_mapping(Some(Fisheye::Stereographic));
        assert_eq!(other.mapping(), Some(Fisheye::Stereographic));
        assert!((other.field_deg().expect("a field") - 270.0).abs() < 1e-9);
    }

    /// **The rack racks the lens in use.** One gesture, either lens: with a
    /// fisheye on it moves the field, with none it moves the focal length,
    /// and it turns the same way for the same effect under both.
    #[test]
    fn a_rack_moves_the_field_when_a_fisheye_is_on() {
        let flat = Lens::default();
        let longer = flat.racked_by(2.0);
        assert!(longer.focal_mm > flat.focal_mm, "a flat rack moved nothing");

        let fisheye = flat.with_mapping(Some(Fisheye::Equidistant));
        let narrower = fisheye.racked_by(2.0);
        // Longer is narrower, under either mapping.
        assert!(
            narrower.field_deg().expect("a field") < fisheye.field_deg().expect("a field"),
            "{:?} did not narrow",
            narrower.field_deg()
        );
        assert_eq!(narrower.focal_mm, fisheye.focal_mm);
        // And held down either way, it never leaves the range or becomes a
        // field that is not a number.
        for ratio in [RACK_PER_PRESS, 1.0 / RACK_PER_PRESS] {
            let mut held = fisheye;
            for _ in 0..1000 {
                held = held.racked_by(ratio);
            }
            let deg = held.field_deg().expect("a field");
            assert!(deg.is_finite() && deg > 0.0 && deg <= 360.0, "{deg}");
        }
        // The ladder the keys walk is the field's, and `G` opens it.
        let wider = fisheye.next_stop(false);
        assert!(wider.field_deg().expect("a field") > 180.0);
        assert!(fisheye.next_stop(true).field_deg().expect("a field") < 180.0);
        // A fisheye is at no focal stop, so the menu marks no focal length.
        assert!(!fisheye.at_stop(38.0));
        assert!(fisheye.at_field(180.0));
    }

    /// A fisheye crosses a link and comes back to the same picture — the
    /// mapping, the field and the image circle with it, and the focal length
    /// it will come back to.
    #[test]
    fn a_fisheye_round_trips_through_its_name() {
        for lens in [
            Lens::default().with_mapping(Some(Fisheye::Equidistant)),
            Lens::default()
                .at_focal_mm(200.0)
                .with_mapping(Some(Fisheye::Stereographic))
                .at_field_deg(220.0)
                .with_circle(ImageCircle::Diagonal),
            Lens::default()
                .with_mapping(Some(Fisheye::Equisolid))
                .at_field_deg(360.0),
            Lens::default()
                .with_mapping(Some(Fisheye::Orthographic))
                .at_field_deg(180.0),
        ] {
            let back = Lens::named(&lens.name()).expect("a lens");
            assert_eq!(back.mapping(), lens.mapping(), "{}", lens.name());
            assert_eq!(back.circle(), lens.circle(), "{}", lens.name());
            assert!(
                (back.field_deg().expect("a field") - lens.field_deg().expect("a field")).abs()
                    < 0.01,
                "{} came back at {:?}",
                lens.name(),
                back.field_deg()
            );
            assert!(
                (back.focal_mm - lens.focal_mm).abs() < 0.01,
                "{}",
                lens.name()
            );
            assert!(!back.is_default());
        }
        // A rectilinear lens's name is the name it always was: no mapping,
        // no field, no circle written (L-4 in the link).
        let flat = Lens::default().at_focal_mm(85.0);
        assert_eq!(flat.name(), "focal=85.00");
        assert_eq!(Lens::named("focal=85.00").expect("a lens"), flat);

        // The shapes a person writes by hand.
        let by_hand = Lens::named("equidistant").expect("a lens");
        assert_eq!(by_hand.mapping(), Some(Fisheye::Equidistant));
        let with_field = Lens::named("mapping=stereographic,field=200deg").expect("a lens");
        assert_eq!(with_field.mapping(), Some(Fisheye::Stereographic));
        assert!((with_field.field_deg().expect("a field") - 200.0).abs() < 1e-9);
        assert!(Lens::named("field=200")
            .expect("a lens")
            .mapping()
            .is_some());
        assert_eq!(
            Lens::named("mapping=rectilinear")
                .expect("a lens")
                .mapping(),
            None
        );
        // And what is refused, with a sentence that says what it takes.
        for bad in [
            "mapping=fish",
            "mapping=",
            "field=0",
            "field=wide",
            "circle=round",
            "aperture=2.8",
        ] {
            let why = Lens::named(bad).expect_err(bad);
            assert!(!why.is_empty(), "{bad}");
        }
    }

    /// The session's lens: what was said, else what was kept, else the
    /// globe's own.
    #[test]
    fn a_said_lens_wins_over_a_kept_one() {
        let said = Lens::default().at_focal_mm(200.0);
        let kept = Lens::default().at_focal_mm(85.0);
        assert_eq!(chosen(Some(said), Some(kept)), said);
        assert_eq!(chosen(None, Some(kept)), kept);
        assert_eq!(chosen(None, None), Lens::default());
    }
}
