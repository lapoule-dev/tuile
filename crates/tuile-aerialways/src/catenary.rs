// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A rope hanging between two supports: the catenary through both, with a
//! given sag.
//!
//! In the vertical plane through the two supports, `x` along the ground from
//! the first and `y` up, a rope of uniform weight hangs as
//!
//! ```text
//! y(x) = a · (cosh((x − x₀) / a) − cosh(x₀ / a))
//! ```
//!
//! which passes through the first support at `(0, 0)`. Its parameter `a`
//! (the ratio of the rope's horizontal tension to its weight per metre) is
//! chosen so that a level span of the same length would hang `sag` metres
//! at its middle — `a · (cosh(L / 2a) − 1) = sag` — and `x₀`, where the
//! curve is lowest, so that it passes through the second support at
//! `(L, h)`:
//!
//! ```text
//! x₀ = L/2 − a · asinh(h / (2a · sinh(L / 2a)))
//! ```
//!
//! A steep span's lowest point falls before its first support, and the
//! rope then rises all the way, as a real one does.

/// The most a rope may hang, as a share of its span: past a quarter the
/// curve is a loop no lift has, and the parameter stops being well
/// conditioned.
pub const MOST_SAG: f64 = 0.25;

/// One span of rope: `length` metres along the ground, `rise` metres up
/// from its first support to its second (negative going down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Catenary {
    length: f64,
    rise: f64,
    /// `a`, or `None` for a straight rope (no sag, or no length).
    a: Option<f64>,
    /// Where the curve is lowest, metres from the first support.
    x0: f64,
}

impl Catenary {
    /// The span `length` long that rises `rise` and would hang `sag` at its
    /// middle were it level. A sag held to [`MOST_SAG`] of the length; none,
    /// or a span shorter than a centimetre, is a straight rope.
    pub fn new(length: f64, rise: f64, sag: f64) -> Self {
        let straight = Self {
            length: length.max(0.0),
            rise,
            a: None,
            x0: 0.0,
        };
        if !(length.is_finite() && rise.is_finite() && sag.is_finite())
            || length < 0.01
            || sag <= 0.0
        {
            return straight;
        }
        let sag = sag.min(MOST_SAG * length);
        let half = length / 2.0;
        let a = parameter(half, sag);
        let delta = a * (rise / (2.0 * a * (half / a).sinh())).asinh();
        Self {
            length,
            rise,
            a: Some(a),
            x0: half - delta,
        }
    }

    /// The height over the first support at `x` metres along the ground
    /// from it, `0 ≤ x ≤ length`.
    pub fn height_at(&self, x: f64) -> f64 {
        match self.a {
            Some(a) => a * (((x - self.x0) / a).cosh() - (self.x0 / a).cosh()),
            None if self.length > 0.0 => self.rise * x / self.length,
            None => 0.0,
        }
    }

    /// How far under the straight line between its supports the rope hangs
    /// at `x`.
    pub fn below_chord(&self, x: f64) -> f64 {
        let chord = if self.length > 0.0 {
            self.rise * x / self.length
        } else {
            0.0
        };
        chord - self.height_at(x)
    }

    pub fn length(&self) -> f64 {
        self.length
    }

    pub fn rise(&self) -> f64 {
        self.rise
    }
}

/// The `a` for which a level span `2 · half` long hangs `sag` at its middle:
/// the root of `a · (cosh(half / a) − 1) − sag`, which falls as `a` grows.
/// Found by bisection on `ln a`, between bounds that hold the root for any
/// sag up to [`MOST_SAG`] of the span.
fn parameter(half: f64, sag: f64) -> f64 {
    let hang = |a: f64| a * ((half / a).cosh() - 1.0) - sag;
    // A parabola's `a`, `half² / 2 sag`, is the root for a shallow rope and
    // over it for a deep one: the root lies within a few times either way.
    let guess = half * half / (2.0 * sag);
    let (mut lo, mut hi) = ((guess / 64.0).ln(), (guess * 4.0).ln());
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if hang(mid.exp()) > 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
        if hi - lo < 1e-14 {
            break;
        }
    }
    (0.5 * (lo + hi)).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn a_rope_passes_through_both_of_its_supports() {
        for (length, rise, sag) in [
            (300.0, 0.0, 9.0),
            (300.0, 120.0, 9.0),
            (300.0, -120.0, 9.0),
            (2_800.0, 1_500.0, 110.0),
            (40.0, 3.0, 0.5),
        ] {
            let c = Catenary::new(length, rise, sag);
            assert!(close(c.height_at(0.0), 0.0, 1e-6), "{length} {rise}");
            assert!(
                close(c.height_at(length), rise, 1e-6 * length.max(1.0)),
                "{length} {rise}: {}",
                c.height_at(length)
            );
        }
    }

    #[test]
    fn a_level_span_hangs_its_sag_at_its_middle_and_is_lowest_there() {
        let c = Catenary::new(400.0, 0.0, 12.0);
        assert!(close(c.height_at(200.0), -12.0, 1e-6));
        for x in [0.0, 50.0, 150.0, 199.0, 201.0, 300.0, 400.0] {
            assert!(c.height_at(x) >= c.height_at(200.0) - 1e-9, "{x}");
        }
        // Symmetric about the middle.
        assert!(close(c.height_at(100.0), c.height_at(300.0), 1e-9));
    }

    /// The sag is proportional to the span: twice the span at the same share
    /// hangs twice as far.
    #[test]
    fn the_sag_grows_with_the_span() {
        let share = 0.04;
        let short = Catenary::new(250.0, 0.0, share * 250.0);
        let long = Catenary::new(500.0, 0.0, share * 500.0);
        let ratio = long.below_chord(250.0) / short.below_chord(125.0);
        assert!(close(ratio, 2.0, 1e-6), "{ratio}");
    }

    /// An inclined span hangs under its chord about as far as a level one of
    /// the same length at the middle — the sag is measured against the
    /// straight line, whatever its slope — and never above it.
    #[test]
    fn an_inclined_span_hangs_under_its_chord() {
        let c = Catenary::new(600.0, 250.0, 18.0);
        let middle = c.below_chord(300.0);
        assert!(middle > 15.0 && middle < 25.0, "{middle}");
        for i in 1..60 {
            assert!(c.below_chord(f64::from(i) * 10.0) > 0.0, "{i}");
        }
    }

    /// A span steep enough rises all the way: its lowest point is behind its
    /// first support.
    #[test]
    fn a_steep_span_rises_all_the_way() {
        let c = Catenary::new(1_000.0, 800.0, 20.0);
        let mut last = c.height_at(0.0);
        for i in 1..=100 {
            let y = c.height_at(f64::from(i) * 10.0);
            assert!(y > last, "{i}");
            last = y;
        }
    }

    #[test]
    fn no_sag_or_no_length_is_a_straight_rope() {
        let c = Catenary::new(100.0, 10.0, 0.0);
        assert!(close(c.height_at(50.0), 5.0, 1e-12));
        let point = Catenary::new(0.0, 0.0, 3.0);
        assert_eq!(point.height_at(0.0), 0.0);
        let nan = Catenary::new(f64::NAN, 0.0, 3.0);
        assert_eq!(nan.height_at(0.0), 0.0);
    }

    #[test]
    fn a_sag_past_the_most_is_held_to_it() {
        let c = Catenary::new(100.0, 0.0, 500.0);
        assert!(close(c.below_chord(50.0), MOST_SAG * 100.0, 1e-6));
    }
}
