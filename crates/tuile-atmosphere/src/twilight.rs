// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The twilight curve, on the CPU: as the sun goes down, the light on level
//! ground — the sun's beam and the sky's — and the zenith's radiance, per
//! unit of the sun's irradiance outside the air. What a calibration holds
//! against measured twilight curves (illuminance in lux against the sun's
//! elevation), from the sun well up to astronomical night at −18°.
//!
//! The beam takes the planet's shadow ([`LutAtmosphere::sunlight`]), so
//! that the sun's disc setting is a fall, not a cut; the sky's light on the
//! ground comes from the irradiance table, which spans the sun under the
//! horizon ([`LutAtmosphere::level_irradiance`]). How well the model's
//! multiple scattering holds in deep twilight is what such a curve tests.

use glam::DVec3;

use crate::hillaire::{LutAtmosphere, LUT_RADIUS};
use crate::REC709_LUMA;

/// The light of one elevation of the sun.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TwilightSample {
    /// The sun's elevation over the level of the eye, radians.
    pub sun_elevation: f64,
    /// The sun's beam on level ground, red, green, blue.
    pub beam: [f64; 3],
    /// The sky's light on level ground.
    pub sky: [f64; 3],
    /// The radiance straight up, per steradian.
    pub zenith: [f64; 3],
}

impl TwilightSample {
    /// The light on level ground, the beam's and the sky's.
    pub fn ground(&self) -> [f64; 3] {
        [0, 1, 2].map(|c| self.beam[c] + self.sky[c])
    }

    /// The Rec. 709 luminance of [`Self::ground`].
    pub fn ground_luminance(&self) -> f64 {
        let g = self.ground();
        (0..3).map(|c| REC709_LUMA[c] * g[c]).sum()
    }
}

/// The twilight curve at `height` over the ground, at each of the sun's
/// `elevations` (radians).
pub fn twilight_curve(air: &LutAtmosphere, height: f64, elevations: &[f64]) -> Vec<TwilightSample> {
    let h = height.max(0.0);
    elevations
        .iter()
        .map(|&e| {
            let mu_s = e.sin();
            let sun = DVec3::new(e.cos(), 0.0, mu_s);
            let beam = air.sunlight(LUT_RADIUS + h, mu_s);
            TwilightSample {
                sun_elevation: e,
                beam: beam.map(|b| b * mu_s.max(0.0)),
                sky: air.level_irradiance(h, mu_s),
                zenith: air.sky_radiance(h, DVec3::Z, sun),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn degrees(from: f64, to: f64, step: f64) -> Vec<f64> {
        let n = ((from - to) / step).round() as usize;
        (0..=n)
            .map(|i| (from - i as f64 * step).to_radians())
            .collect()
    }

    #[test]
    fn the_light_falls_as_the_sun_goes_down_and_the_setting_disc_is_a_fall() {
        let air = LutAtmosphere::today();
        let curve = twilight_curve(&air, 500.0, &degrees(20.0, -18.0, 0.25));
        let ground: Vec<f64> = curve.iter().map(TwilightSample::ground_luminance).collect();
        for (i, w) in ground.windows(2).enumerate() {
            let e = curve[i + 1].sun_elevation.to_degrees();
            assert!(w[1] < w[0], "{e}°: {} after {}", w[1], w[0]);
            // While the disc sets, a quarter of a degree never takes the
            // light down by more than a factor of two: a fall, not a cut.
            // (In deep twilight the fall is scalloped, steeper then
            // shallower every 3.7° or so: the multiple-scattering table's
            // columns, read linearly — not held here.)
            if e.abs() <= 1.0 {
                assert!(w[1] > 0.5 * w[0], "{e}°: {} after {}", w[1], w[0]);
            }
        }
        let at = |deg: f64| {
            curve
                .iter()
                .min_by(|a, b| {
                    (a.sun_elevation.to_degrees() - deg)
                        .abs()
                        .total_cmp(&(b.sun_elevation.to_degrees() - deg).abs())
                })
                .unwrap()
                .ground_luminance()
        };
        let noonish = at(20.0);
        assert!(at(-6.0) / noonish < 1e-2, "{}", at(-6.0) / noonish);
        assert!(at(-18.0) / noonish < at(-6.0) / noonish);
    }

    #[test]
    fn under_the_horizon_there_is_no_beam_and_the_zenith_stays_lit_a_while() {
        let air = LutAtmosphere::today();
        let curve = twilight_curve(&air, 0.0, &[(-3f64).to_radians(), 10f64.to_radians()]);
        assert_eq!(curve[0].beam, [0.0; 3]);
        assert!(curve[1].beam[1] > 0.0);
        assert!(curve[0].zenith[2] > 0.0 && curve[0].sky[2] > 0.0);
        // The zenith at twilight is blue: ozone's Chappuis band takes the
        // green and the red.
        assert!(curve[0].zenith[2] > curve[0].zenith[0]);
    }
}
