// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How the Moon's disc is lit: where on it the light falls, in its phase,
//! and how much its night side sends back of the Earth's.
//!
//! # The disc's law
//!
//! The Moon is a sunlit rock, rough at every scale, and its brightness
//! across the disc is not a Lambert sphere's: at full it has next to no
//! limb darkening, and towards the terminator it fades over a wide band.
//! Akimov's disk function (Akimov 1975, 1988; Shkuratov, Kaydash and
//! Opanasenko et al., *Planetary and Space Science* 59, 2011, 1326 — the
//! law used to reduce telescopic and spacecraft photometry of the Moon)
//! holds both, with no parameter:
//!
//! ```text
//! D(α, β, γ) = cos(α/2) · cos(π/(π − α) · (γ − α/2)) / cos γ · cos(β)^(α/(π − α))
//! ```
//!
//! `α` the phase angle; `β` and `γ` the photometric latitude and longitude
//! of a point of the surface — measured from the plane through the Sun,
//! the Moon and the eye, the longitude from the point under the eye,
//! positive towards the Sun. `D` is one everywhere at full and nought on
//! the terminator. Written with `u = π/2 − γ`, the ratio of the two cosines
//! is `sin(k u) / sin u` (`k = π/(π − α)`), which stays finite at the limb.
//!
//! # How much light
//!
//! The disc's total light is the Moon's published magnitude law
//! ([`crate::moon_irradiance`], Allen's): the law above only spreads it.
//! The disc's radiance at a point is the light over the disc's solid angle
//! times `D` over its mean ([`MoonDisc::mean`]) — so no brightness is
//! invented, and none is fitted here. Every integral over the disc is
//! taken in photometric coordinates, where the lit part is a rectangle,
//! `γ ∈ [α − π/2, π/2]`, `β ∈ [−π/2, π/2]`, and `D` separates: the thinnest
//! crescent is integrated as exactly as a full Moon.
//!
//! # Earthshine
//!
//! The night side is lit by the Earth, nearly from where the eye is: the
//! disc's law at phase nought, one all over. Its irradiance at the Moon
//! against the Sun's is the Earth's geometric albedo (0.434, NASA's Earth
//! fact sheet) times a Lambert sphere's phase function at the Earth's phase
//! angle seen from the Moon (Russell 1916: `(sin β + (π − β) cos β)/π`),
//! times the square of the Earth's radius over the distance. The Earth's
//! phase angle is taken as `π − α`, the Sun at infinity and the eye at the
//! Earth's centre: off by under a degree; the distance the disc's size
//! gives, from the eye rather than the Earth's centre: under 2 % apart. The
//! Earth is no Lambert sphere —
//! its clouds change its albedo by a tenth from day to day — and earthshine
//! is known to that.

use std::f64::consts::PI;

/// The Earth's geometric albedo (NASA, Earth fact sheet).
pub const EARTH_GEOMETRIC_ALBEDO: f64 = crate::air_defaults::MOON_EARTH_GEOMETRIC_ALBEDO;
/// The Earth's mean radius, metres (NASA, Earth fact sheet: volumetric
/// mean radius).
pub const EARTH_MEAN_RADIUS: f64 = 6_371_000.0;

/// Akimov's disk function at phase angle `alpha` (radians), at a point of
/// the disc given by its surface normal in the frame of the phase: `x1`
/// towards the Sun across the sky, `x2` across the plane of the phase and
/// `mu` towards the eye (a unit vector). Nought where the point is dark or
/// turned away.
pub fn akimov(alpha: f64, x1: f64, x2: f64, mu: f64) -> f64 {
    let room = PI - alpha;
    if room <= 1e-9 || mu < 0.0 {
        return 0.0;
    }
    let k = PI / room;
    // π/2 − γ: 0 at the limb on the Sun's side, π at the far limb.
    let u = mu.atan2(x1);
    if k * u >= PI {
        return 0.0;
    }
    let s = u.sin();
    let ratio = if s > 1e-12 { (k * u).sin() / s } else { k };
    let cos_beta = (1.0 - x2 * x2).max(0.0).sqrt();
    let exponent = alpha / room;
    let latitude = if exponent == 0.0 {
        1.0
    } else {
        cos_beta.powf(exponent)
    };
    (0.5 * alpha).cos() * ratio * latitude
}

/// The Earth's irradiance at the Moon against the Sun's, the Moon at phase
/// angle `alpha` (radians) and `distance` metres from the Earth.
pub fn earthshine_ratio(alpha: f64, distance: f64) -> f64 {
    let beta = (PI - alpha).clamp(0.0, PI);
    let phase = (beta.sin() + (PI - beta) * beta.cos()) / PI;
    let r = EARTH_MEAN_RADIUS / distance.max(EARTH_MEAN_RADIUS);
    EARTH_GEOMETRIC_ALBEDO * phase * r * r
}

/// The Moon's disc at one phase: how its light is spread, in units of the
/// disc's radius, on the sky's plane — `x1` towards the Sun, `x2` across.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoonDisc {
    /// The phase angle, radians.
    pub alpha: f64,
    /// The mean of [`akimov`] over the disc: what it is divided by so that
    /// the sunlit disc carries the Moon's light.
    pub mean: f64,
    /// The earthshine, in the units of [`akimov`]: added to it all over
    /// the disc.
    pub earthshine: f64,
    /// The centre of the disc's light (sunlit and earthshine), along `x1`;
    /// nought along `x2`, by symmetry.
    pub centroid: f64,
    /// The variance of the disc's light about its centre along `x1` and
    /// along `x2`.
    pub variance: [f64; 2],
}

impl MoonDisc {
    /// The disc at phase angle `alpha` (radians), `distance` metres away
    /// from the Earth: the earthshine against the sunlit disc as the Earth's
    /// light ([`earthshine_ratio`]) over the Sun's, times the full Moon's
    /// light over the Moon's at this phase ([`crate::moon_irradiance`]).
    pub fn at(alpha: f64, distance: f64) -> Self {
        let alpha = alpha.abs().min(PI);
        let sunlit = Integrals::of(alpha);
        let mean = (sunlit.zero / PI).max(1e-300);
        let full_over_now = crate::moon_irradiance(0.0, distance)
            / crate::moon_irradiance(alpha, distance).max(1e-300);
        let earthshine = mean * earthshine_ratio(alpha, distance) * full_over_now;
        // The earthshine is uniform: its light is π ε, centred, with a
        // variance of a quarter along each axis.
        let total = sunlit.zero + PI * earthshine;
        let centroid = sunlit.first / total;
        let along = (sunlit.second_along + 0.25 * PI * earthshine) / total - centroid * centroid;
        let across = (sunlit.second_across + 0.25 * PI * earthshine) / total;
        Self {
            alpha,
            mean,
            earthshine,
            centroid,
            variance: [along.max(0.0), across.max(0.0)],
        }
    }

    /// The disc's law at the point (`x1`, `x2`) of the unit disc: its
    /// sunlit share and earthshine over the sunlit mean — what the disc's
    /// radiance is, times the Moon's light over its solid angle. Nought off
    /// the disc.
    pub fn law(&self, x1: f64, x2: f64) -> f64 {
        let r2 = x1 * x1 + x2 * x2;
        if r2 >= 1.0 {
            return 0.0;
        }
        let mu = (1.0 - r2).sqrt();
        (akimov(self.alpha, x1, x2, mu) + self.earthshine) / self.mean
    }

    /// The disc's whole light over the sunlit disc's: one and the
    /// earthshine's share.
    pub fn total(&self) -> f64 {
        1.0 + self.earthshine / self.mean
    }
}

/// The sunlit disc's moments over the unit disc, `∫ D x1ⁱ x2ʲ dA`: of
/// order nought, one along `x1`, two along each axis.
struct Integrals {
    zero: f64,
    first: f64,
    second_along: f64,
    second_across: f64,
}

impl Integrals {
    /// In photometric coordinates, `x1 = cos β sin γ`, `x2 = sin β`, the
    /// disc's area is `cos² β cos γ dγ dβ` and `D dA` separates:
    /// `cos(α/2) · cos(k(γ − α/2)) dγ · cos(β)^(m + 2) dβ`, `m = α/(π − α)`.
    /// With `t = k(γ − α/2)` the lit longitudes are `t ∈ [−π/2, π/2]`.
    fn of(alpha: f64) -> Self {
        let room = PI - alpha;
        if room <= 1e-9 {
            return Self {
                zero: 0.0,
                first: 0.0,
                second_along: 0.0,
                second_across: 0.0,
            };
        }
        let k = PI / room;
        let m = alpha / room;
        let c = (0.5 * alpha).cos();
        let gamma = |t: f64| 0.5 * alpha + t / k;
        let g0 = midpoint(|t| t.cos(), -0.5 * PI, 0.5 * PI) / k;
        let g1 = midpoint(|t| t.cos() * gamma(t).sin(), -0.5 * PI, 0.5 * PI) / k;
        let g2 = midpoint(|t| t.cos() * gamma(t).sin().powi(2), -0.5 * PI, 0.5 * PI) / k;
        let b = |n: f64| midpoint(|beta| beta.cos().max(0.0).powf(n), -0.5 * PI, 0.5 * PI);
        let (b2, b3, b4) = (b(m + 2.0), b(m + 3.0), b(m + 4.0));
        Self {
            zero: c * g0 * b2,
            first: c * g1 * b3,
            second_along: c * g2 * b4,
            // x2² = sin² β = 1 − cos² β.
            second_across: c * g0 * (b2 - b4),
        }
    }
}

/// `∫ f` over `[a, b]` by the midpoint rule on 4096 points: the integrands
/// here are smooth, the narrowest `cos^n β` of a Moon a degree from new
/// some forty points wide.
fn midpoint(f: impl Fn(f64) -> f64, a: f64, b: f64) -> f64 {
    const N: usize = 4096;
    let h = (b - a) / N as f64;
    (0..N).map(|i| f(a + (i as f64 + 0.5) * h)).sum::<f64>() * h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moon::MOON_MEAN_DISTANCE;

    /// `∫ f` over the unit disc on an n×n grid: the brute force the
    /// photometric integrals are held against.
    fn over_disc(n: usize, f: impl Fn(f64, f64) -> f64) -> f64 {
        let h = 2.0 / n as f64;
        let mut sum = 0.0;
        for j in 0..n {
            for i in 0..n {
                let x = -1.0 + (i as f64 + 0.5) * h;
                let y = -1.0 + (j as f64 + 0.5) * h;
                if x * x + y * y < 1.0 {
                    sum += f(x, y);
                }
            }
        }
        sum * h * h
    }

    fn d(alpha: f64, x: f64, y: f64) -> f64 {
        akimov(alpha, x, y, (1.0 - x * x - y * y).max(0.0).sqrt())
    }

    #[test]
    fn the_full_moon_is_as_bright_at_its_limb_as_at_its_centre() {
        for (x, y) in [(0.0, 0.0), (0.7, 0.0), (0.0, -0.99), (-0.6, 0.6)] {
            assert!((d(0.0, x, y) - 1.0).abs() < 1e-12, "{x} {y}");
        }
        assert!((MoonDisc::at(0.0, MOON_MEAN_DISTANCE).mean - 1.0).abs() < 1e-6);
    }

    /// Lit where the terminator — the ellipse `x1 = −cos α · √(1 − x2²)` —
    /// leaves the Sun's side, dark beyond, fading to it continuously.
    #[test]
    fn the_light_ends_on_the_terminator_and_fades_into_it() {
        for alpha_deg in [30.0f64, 90.0, 141.7, 170.0] {
            let a = alpha_deg.to_radians();
            for y in [0.0f64, 0.5, -0.8] {
                let edge = -a.cos() * (1.0 - y * y).sqrt();
                assert!(d(a, edge + 0.02, y) > 0.0, "{alpha_deg}° inside at {y}");
                assert_eq!(d(a, edge - 0.02, y), 0.0, "{alpha_deg}° beyond at {y}");
                assert!(d(a, edge + 1e-4, y) < 0.02, "{alpha_deg}° at the edge");
            }
        }
    }

    /// The lit share of the disc's area is the illuminated fraction
    /// `(1 + cos α)/2`: the terminator is where the geometry puts it.
    #[test]
    fn the_lit_area_is_the_illuminated_fraction() {
        for alpha_deg in [0.0f64, 45.0, 90.0, 141.7, 165.0] {
            let a = alpha_deg.to_radians();
            let lit = over_disc(1200, |x, y| f64::from(u8::from(d(a, x, y) > 0.0))) / PI;
            let want = 0.5 * (1.0 + a.cos());
            assert!((lit - want).abs() < 4e-3, "{alpha_deg}°: {lit} vs {want}");
        }
    }

    /// The separated integrals are the disc's: held against brute force on
    /// a grid, at phases a grid resolves.
    #[test]
    fn the_disc_integrals_are_the_brute_forces() {
        for alpha_deg in [0.0f64, 40.0, 90.0, 141.7] {
            let a = alpha_deg.to_radians();
            let i = Integrals::of(a);
            let n = 1600;
            let zero = over_disc(n, |x, y| d(a, x, y));
            let first = over_disc(n, |x, y| d(a, x, y) * x);
            let along = over_disc(n, |x, y| d(a, x, y) * x * x);
            let across = over_disc(n, |x, y| d(a, x, y) * y * y);
            for (name, got, want) in [
                ("zero", i.zero, zero),
                ("first", i.first, first),
                ("along", i.second_along, along),
                ("across", i.second_across, across),
            ] {
                assert!(
                    (got - want).abs() < 3e-3 * zero.max(1e-3),
                    "{alpha_deg}° {name}: {got} vs {want}"
                );
            }
        }
    }

    /// The crescent's light is on the Sun's side, and the thinner the
    /// crescent the nearer the limb: at 141.7° (the dusk of 2026-06-17,
    /// 11 % lit) past three quarters of the radius. Thinner still, the
    /// earthshine — centred — weighs against the fading crescent, and the
    /// centre of the whole light comes back in: not checked past 141.7°.
    #[test]
    fn a_crescent_s_light_is_at_its_sunward_limb() {
        let mut last = 0.0;
        for alpha_deg in [10.0f64, 60.0, 90.0, 120.0, 141.7] {
            let disc = MoonDisc::at(alpha_deg.to_radians(), MOON_MEAN_DISTANCE);
            assert!(disc.centroid > last, "{alpha_deg}°: {}", disc.centroid);
            last = disc.centroid;
        }
        let dusk = MoonDisc::at(141.7f64.to_radians(), MOON_MEAN_DISTANCE);
        assert!(
            dusk.centroid > 0.75 && dusk.centroid < 1.0,
            "{}",
            dusk.centroid
        );
        // Long across, thin along.
        assert!(
            dusk.variance[1] > 4.0 * dusk.variance[0],
            "{:?}",
            dusk.variance
        );
    }

    /// Earthshine: at a thin crescent the night side is some thousands of
    /// times fainter than the lit limb — the "old Moon in the new Moon's
    /// arms" a camera shows only exposed for it; at full the Earth is new
    /// in the Moon's sky and there is none. Against the Earth's light worked
    /// by hand: 0.434 × (6371/384400)² at full Earth.
    #[test]
    fn the_night_side_is_lit_by_the_earth_a_thousand_times_fainter() {
        let dusk = MoonDisc::at(141.7f64.to_radians(), MOON_MEAN_DISTANCE);
        // The night side's law against the brightest of the lit limb's.
        let bright = (0..200)
            .map(|i| dusk.law(0.9 + 0.0005 * f64::from(i), 0.0))
            .fold(0.0, f64::max);
        let dark = dusk.law(-0.5, 0.0);
        let ratio = dark / bright;
        assert!((1e-4..3e-3).contains(&ratio), "{ratio}");
        assert!(MoonDisc::at(0.0, MOON_MEAN_DISTANCE).earthshine < 1e-12);
        // The Earth full in the Moon's sky: 0.434 × (6371/384400)².
        let full_earth = earthshine_ratio(PI, MOON_MEAN_DISTANCE);
        assert!((full_earth - 1.192e-4).abs() < 1e-6, "{full_earth}");
    }

    /// The night side is the full Moon lit by the Earth instead of the Sun:
    /// its radiance over the full Moon's is the Earth's irradiance over the
    /// Sun's, whatever the phase.
    #[test]
    fn the_night_side_is_the_full_moon_under_the_earth_s_light() {
        let d = MOON_MEAN_DISTANCE;
        let full = MoonDisc::at(0.0, d).law(0.0, 0.0) * crate::moon_irradiance(0.0, d);
        for alpha_deg in [60.0f64, 120.0, 141.7, 170.0] {
            let a = alpha_deg.to_radians();
            let night = MoonDisc::at(a, d).law(-0.7, 0.1) * crate::moon_irradiance(a, d);
            let want = earthshine_ratio(a, d);
            assert!(
                // The full Moon's mean is a midpoint sum: to a few 10⁻⁸.
                (night / full / want - 1.0).abs() < 1e-6,
                "{alpha_deg}°: {} vs {want}",
                night / full
            );
        }
    }

    /// The law carries the disc's light: its mean over the disc is the
    /// total, one for the sunlit share.
    #[test]
    fn the_law_s_mean_over_the_disc_is_its_total() {
        for alpha_deg in [0.0f64, 70.0, 141.7] {
            let disc = MoonDisc::at(alpha_deg.to_radians(), MOON_MEAN_DISTANCE);
            let mean = over_disc(1600, |x, y| disc.law(x, y)) / PI;
            assert!(
                (mean - disc.total()).abs() < 3e-3 * disc.total(),
                "{alpha_deg}°: {mean} vs {}",
                disc.total()
            );
        }
    }
}
