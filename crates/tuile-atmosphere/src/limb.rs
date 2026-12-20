// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A star's limb darkening: how its disc dims from its centre to its edge,
//! channel by channel — a property of the body, read by the one disc law
//! the shaders draw every emitter with (`disc_seen`).
//!
//! The law is stated as a body states it ([`LimbDarkening`]) and lowered to
//! one form the GPU evaluates for every law,
//! `I(μ)/I(1) = (1 − u (1 − μ)) μ^α` per channel — `μ` the cosine of the
//! angle the photosphere is seen at, `√(1 − x²)` at `x` of the disc's
//! radius — with its mean over the disc worked out here in f64, so that
//! the shader divides by it and the disc carries the star's light whatever
//! the law ([`LimbDarkening::mean`]).
//!
//! The Sun's is Hestroffer & Magnan's power law (A&A 333, 338, 1998),
//! `α(λ) = −0.023 + 0.292 / λ[µm]` over 416–1099 nm, fitted on Pierce &
//! Slaughter 1977 and Neckel & Labs 1994 and exact for the Sun to a few
//! percent: at the engine's 680, 550 and 440 nm, `α` is 0.406, 0.508 and
//! 0.641, and the limb is redder than the centre — the disc's mean keeps
//! the Sun's colour.

/// The wavelengths the engine's three channels stand for, micrometres:
/// red, green and blue.
pub const RGB_WAVELENGTHS_UM: [f64; 3] = crate::air_defaults::MEDIUM_CHANNEL_WAVELENGTHS_UM;

/// How a star's disc dims towards its limb, per channel (red, green, blue).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LimbDarkening {
    /// `1 − u (1 − μ)`: the classical linear law. `u = 0.6` grey was the
    /// engine's sun before the power law.
    Linear { u: [f64; 3] },
    /// `μ^α` (Hestroffer & Magnan 1998): one parameter a channel.
    Power { alpha: [f64; 3] },
}

impl LimbDarkening {
    /// Hestroffer & Magnan's power law at `wavelengths_um`:
    /// `α = −0.023 + 0.292 / λ`.
    pub fn hestroffer_magnan(wavelengths_um: [f64; 3]) -> Self {
        Self::Power {
            alpha: wavelengths_um.map(|l| {
                crate::air_defaults::SUN_LIMB_DARKENING_A
                    + crate::air_defaults::SUN_LIMB_DARKENING_B_UM / l
            }),
        }
    }

    /// The Sun's: Hestroffer & Magnan's at the engine's wavelengths.
    pub fn sun() -> Self {
        Self::hestroffer_magnan(RGB_WAVELENGTHS_UM)
    }

    /// The law in the one form the GPU evaluates: `(u, α)` a channel, the
    /// disc's light at `μ` being `(1 − u (1 − μ)) μ^α` of its centre's.
    pub fn lowered(&self) -> ([f64; 3], [f64; 3]) {
        match *self {
            Self::Linear { u } => (u, [0.0; 3]),
            Self::Power { alpha } => ([0.0; 3], alpha),
        }
    }

    /// The disc's light at `mu` against its centre's, per channel.
    pub fn at(&self, mu: f64) -> [f64; 3] {
        let (u, alpha) = self.lowered();
        let mu = mu.clamp(0.0, 1.0);
        [0, 1, 2].map(|c| (1.0 - u[c] * (1.0 - mu)) * mu.powf(alpha[c]))
    }

    /// The law's mean over the disc, per channel, in closed form: with
    /// `dA ∝ μ dμ` over the disc, `2 ∫₀¹ (1 − u + u μ) μ^(α+1) dμ =
    /// 2 [(1 − u)/(α + 2) + u/(α + 3)]` — `1 − u/3` for the linear law,
    /// `2/(α + 2)` for the power law.
    pub fn mean(&self) -> [f64; 3] {
        let (u, alpha) = self.lowered();
        [0, 1, 2].map(|c| 2.0 * ((1.0 - u[c]) / (alpha[c] + 2.0) + u[c] / (alpha[c] + 3.0)))
    }

    /// The variance of the disc's light along any axis across it, per
    /// channel, in units of its radius squared: `∫ x² I dA / ∫ I dA`. With
    /// `x² = (1 − μ²)/2` on average over the angle and `dA ∝ μ dμ`,
    /// `[(1 − u)/((α + 2)(α + 4)) + u/((α + 3)(α + 5))] / [(1 − u)/(α + 2) +
    /// u/(α + 3)]` — `1/4` for a uniform disc, `1/(α + 4)` for the power law.
    /// How wide a disc too small to be drawn point by point is drawn
    /// (`disc_seen`).
    pub fn variance(&self) -> [f64; 3] {
        let (u, alpha) = self.lowered();
        [0, 1, 2].map(|c| {
            let (u, a) = (u[c], alpha[c]);
            let moment = (1.0 - u) / ((a + 2.0) * (a + 4.0)) + u / ((a + 3.0) * (a + 5.0));
            moment / ((1.0 - u) / (a + 2.0) + u / (a + 3.0))
        })
    }

    /// The law divided by its mean: what a disc that carries its star's
    /// light is drawn with.
    pub fn normalised(&self, mu: f64) -> [f64; 3] {
        let (at, mean) = (self.at(mu), self.mean());
        [0, 1, 2].map(|c| at[c] / mean[c])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mean in closed form is the disc's own, summed over a fine grid.
    #[test]
    fn the_mean_is_the_discs_own() {
        for law in [
            LimbDarkening::sun(),
            LimbDarkening::Linear { u: [0.6; 3] },
            LimbDarkening::Linear { u: [0.3, 0.5, 0.8] },
        ] {
            let n = 2000;
            let mut sum = [0.0; 3];
            let mut count = 0usize;
            for j in 0..n {
                for i in 0..n {
                    let x = (i as f64 + 0.5) / n as f64 * 2.0 - 1.0;
                    let y = (j as f64 + 0.5) / n as f64 * 2.0 - 1.0;
                    let r2 = x * x + y * y;
                    if r2 >= 1.0 {
                        continue;
                    }
                    let at = law.at((1.0 - r2).sqrt());
                    for c in 0..3 {
                        sum[c] += at[c];
                    }
                    count += 1;
                }
            }
            let mean = law.mean();
            for c in 0..3 {
                let grid = sum[c] / count as f64;
                assert!(
                    (grid / mean[c] - 1.0).abs() < 1e-4,
                    "{law:?} {c}: {grid} against {}",
                    mean[c]
                );
            }
        }
    }

    /// The Sun's law as the study tabulates it
    /// (`docs/explorations/sun-and-moon.md` §2.1): α, the disc's mean, and
    /// the centre and the limb (x = 0.95) against the mean, per channel.
    #[test]
    fn the_suns_law_is_hestroffer_and_magnans() {
        let sun = LimbDarkening::sun();
        let LimbDarkening::Power { alpha } = sun else {
            unreachable!("the Sun's law is a power law")
        };
        let expected = [
            (0.406, 0.831, 1.20, 0.75),
            (0.508, 0.797, 1.25, 0.69),
            (0.641, 0.757, 1.32, 0.63),
        ];
        let mean = sun.mean();
        let centre = sun.normalised(1.0);
        let limb = sun.normalised((1.0f64 - 0.95 * 0.95).sqrt());
        for c in 0..3 {
            let (a, m, ce, li) = expected[c];
            assert!((alpha[c] - a).abs() < 5e-4, "α {c}: {}", alpha[c]);
            assert!((mean[c] - m).abs() < 5e-4, "mean {c}: {}", mean[c]);
            assert!((centre[c] - ce).abs() < 5e-3, "centre {c}: {}", centre[c]);
            assert!((limb[c] - li).abs() < 5e-3, "limb {c}: {}", limb[c]);
        }
        // The centre bluer than the disc's mean, the limb redder.
        assert!(centre[2] / centre[0] > 1.09);
        assert!(limb[2] / limb[0] < 0.85);
    }

    /// The variance in closed form is the disc's own along an axis, summed
    /// over a fine grid; the linear law's is the engine's former one.
    #[test]
    fn the_variance_is_the_discs_own() {
        for law in [
            LimbDarkening::sun(),
            LimbDarkening::Linear { u: [0.6; 3] },
            LimbDarkening::Linear { u: [0.0, 0.5, 0.8] },
        ] {
            let n = 2000;
            let mut light = [0.0; 3];
            let mut moment = [0.0; 3];
            for j in 0..n {
                for i in 0..n {
                    let x = (i as f64 + 0.5) / n as f64 * 2.0 - 1.0;
                    let y = (j as f64 + 0.5) / n as f64 * 2.0 - 1.0;
                    let r2 = x * x + y * y;
                    if r2 >= 1.0 {
                        continue;
                    }
                    let at = law.at((1.0 - r2).sqrt());
                    for c in 0..3 {
                        light[c] += at[c];
                        moment[c] += x * x * at[c];
                    }
                }
            }
            let variance = law.variance();
            for c in 0..3 {
                let grid = moment[c] / light[c];
                assert!(
                    (grid / variance[c] - 1.0).abs() < 1e-3,
                    "{law:?} {c}: {grid} against {}",
                    variance[c]
                );
            }
        }
        let u = 0.6;
        let former = ((1.0 - u) / 4.0 + 2.0 * u / 15.0) / (1.0 - u / 3.0);
        for v in (LimbDarkening::Linear { u: [u; 3] }).variance() {
            assert!((v - former).abs() < 1e-12, "{v} against {former}");
        }
    }

    /// The linear law stays a value a body may state: grey 0.6 lowers to
    /// what the engine drew before the power law, its mean 0.8.
    #[test]
    fn the_linear_law_lowers_to_the_engines_former_sun() {
        let linear = LimbDarkening::Linear { u: [0.6; 3] };
        assert_eq!(linear.lowered(), ([0.6; 3], [0.0; 3]));
        for m in linear.mean() {
            assert!((m - 0.8).abs() < 1e-15);
        }
        for v in linear.at(0.5) {
            assert!((v - 0.7).abs() < 1e-15);
        }
    }
}
