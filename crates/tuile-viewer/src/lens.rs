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
    pub focal_mm: f64,
}

impl Default for Lens {
    fn default() -> Self {
        Self {
            focal_mm: tuile_camera::optics::focal_mm(tuile_camera::DEFAULT_GLOBE_FOVY),
        }
    }
}

impl Lens {
    /// The lens of a field of view, radians: what the running camera is
    /// wearing.
    pub fn of_fovy(fovy_rad: f64) -> Self {
        Self {
            focal_mm: tuile_camera::optics::focal_mm(fovy_rad),
        }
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
        }
    }

    /// The same lens racked by a ratio: above 1 longer, under 1 wider.
    /// Continuous, so a wheel and a held key rack the same way at any focal
    /// length.
    pub fn racked_by(self, ratio: f64) -> Self {
        if !(ratio.is_finite() && ratio > 0.0) {
            return self;
        }
        self.at_focal_mm(self.focal_mm * ratio)
    }

    /// The nearest named stop at or past this focal length, `longer` away;
    /// the end of the ladder keeps racking by [`RACK_PER_PRESS`], so the
    /// ladder names stops without bounding the lens.
    pub fn next_stop(self, longer: bool) -> Self {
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

    /// Whether this lens is at the named stop `mm`, for the menu's mark.
    pub fn at_stop(self, mm: f64) -> bool {
        (self.focal_mm - mm).abs() < 0.5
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
            None => ("focal", part),
        };
        let value = value.trim_end_matches("mm").trim();
        let number = value.parse::<f64>().ok().filter(|n| n.is_finite());
        match (key, number) {
            ("focal", Some(mm)) if mm > 0.0 => Ok(self.at_focal_mm(mm)),
            ("focal", _) => Err(format!(
                "a focal length is millimetres above 0, not {value:?}"
            )),
            _ => Err(format!("a lens takes focal=, not {part:?}")),
        }
    }

    /// What [`Lens::named`] reads back.
    pub fn name(self) -> String {
        // Two decimals: a rack by a twelfth of an octave moves a 14 mm lens
        // by 0.8 mm, and a link to a racked view has to come back to it.
        format!("focal={:.2}", self.focal_mm)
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
