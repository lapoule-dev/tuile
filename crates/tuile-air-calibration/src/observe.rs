// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The observables the fit holds against the datasets, computed by the
//! engine's own model for one atmosphere: each in the unit it is fitted in.
//!
//! - the aerosols' optical depth at 550 nm and the visual range at sea
//!   level (Koschmieder: `3.912 / σ`, `σ` the green's extinction there);
//! - the horizon by eye height: the width of the change across it, in
//!   arc-minutes, and its contrast, `log10` sky over ground
//!   ([`tuile_atmosphere::horizon`]);
//! - the twilight curve: `log10` of the light on level ground and of the
//!   zenith's radiance against the sun's elevation
//!   ([`tuile_atmosphere::twilight`]);
//! - the Moon's irradiance against the Sun's by phase
//!   ([`tuile_atmosphere::moon_irradiance`]).
//!
//! Deterministic: the same atmosphere gives the same numbers to the bit —
//! no randomness, no threads, a fixed order.

use glam::DVec3;
use serde::Serialize;
use tuile_atmosphere::horizon::horizon_profile;
use tuile_atmosphere::twilight::twilight_curve;
use tuile_atmosphere::{AtmosphereParams, LutAtmosphere, REC709_LUMA};

/// Koschmieder's constant: the log of one over the 2 % contrast an eye
/// still sees.
pub const KOSCHMIEDER: f64 = 3.912;

/// The eye heights the horizon is observed from, metres.
pub const HORIZON_HEIGHTS: [f64; 5] = [2.0, 300.0, 3_000.0, 10_000.0, 400_000.0];

/// The sun the horizon is observed under: 270° (west, across the line of
/// sight), 30° up.
pub const HORIZON_SUN_DEG: (f64, f64) = (270.0, 30.0);

/// How far either side of the horizon its levels are read, arc-minutes.
pub const HORIZON_REACH_ARCMIN: f64 = 120.0;

/// The horizon's samples: every quarter arc-minute over ±150′.
const HORIZON_SPAN_ARCMIN: f64 = 150.0;
const HORIZON_STEP_ARCMIN: f64 = 0.25;
/// The march's steps along each line.
const HORIZON_STEPS: usize = 512;

/// The twilight curve's elevations: +20° to −18°, every half degree.
const TWILIGHT_FROM_DEG: f64 = 20.0;
const TWILIGHT_TO_DEG: f64 = -18.0;
const TWILIGHT_STEP_DEG: f64 = 0.5;
/// The eye's height for the twilight curve, metres.
const TWILIGHT_HEIGHT: f64 = 0.0;

/// The horizon seen from one height.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Horizon {
    pub height_m: f64,
    pub width_arcmin: Option<f64>,
    pub contrast_log10: Option<f64>,
}

/// One point of the twilight curve.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Twilight {
    pub sun_elevation_deg: f64,
    pub ground_log10: f64,
    pub zenith_log10: f64,
}

/// The Moon at one phase.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MoonPhase {
    pub phase_deg: f64,
    pub irradiance_log10: f64,
}

/// Every observable of one atmosphere.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Observed {
    pub turbidity: f64,
    pub aerosol_depth_550: f64,
    pub visual_range_km: f64,
    pub horizon: Vec<Horizon>,
    pub twilight: Vec<Twilight>,
    pub moon: Vec<MoonPhase>,
}

fn luma(c: [f64; 3]) -> f64 {
    (0..3).map(|k| REC709_LUMA[k] * c[k]).sum()
}

/// The visual range at sea level, km: Koschmieder's, on the green's
/// extinction there.
pub fn visual_range_km(params: &AtmosphereParams) -> f64 {
    KOSCHMIEDER / params.medium(0.0).extinction[1] / 1_000.0
}

/// The horizon from each of [`HORIZON_HEIGHTS`].
pub fn horizons(air: &LutAtmosphere) -> Vec<Horizon> {
    let (az, el) = (
        HORIZON_SUN_DEG.0.to_radians(),
        HORIZON_SUN_DEG.1.to_radians(),
    );
    let sun = DVec3::new(az.sin() * el.cos(), az.cos() * el.cos(), el.sin());
    let n = (2.0 * HORIZON_SPAN_ARCMIN / HORIZON_STEP_ARCMIN).round() as i64;
    let elevations: Vec<f64> = (0..=n)
        .map(|i| ((-HORIZON_SPAN_ARCMIN + i as f64 * HORIZON_STEP_ARCMIN) / 60.0).to_radians())
        .collect();
    let reach = (HORIZON_REACH_ARCMIN / 60.0).to_radians();
    HORIZON_HEIGHTS
        .iter()
        .map(|&h| {
            let p = horizon_profile(air, h, sun, &elevations, HORIZON_STEPS);
            Horizon {
                height_m: h,
                width_arcmin: p.width(reach).map(|w| w.to_degrees() * 60.0),
                contrast_log10: p.contrast(reach),
            }
        })
        .collect()
}

/// The twilight curve.
pub fn twilight(air: &LutAtmosphere) -> Vec<Twilight> {
    let n = ((TWILIGHT_FROM_DEG - TWILIGHT_TO_DEG) / TWILIGHT_STEP_DEG).round() as usize;
    let elevations: Vec<f64> = (0..=n)
        .map(|i| (TWILIGHT_FROM_DEG - i as f64 * TWILIGHT_STEP_DEG).to_radians())
        .collect();
    twilight_curve(air, TWILIGHT_HEIGHT, &elevations)
        .into_iter()
        .map(|s| Twilight {
            sun_elevation_deg: s.sun_elevation.to_degrees(),
            ground_log10: s.ground_luminance().max(1e-300).log10(),
            zenith_log10: luma(s.zenith).max(1e-300).log10(),
        })
        .collect()
}

/// The Moon's irradiance by phase, every 15° from full to 165°, at its
/// mean distance.
pub fn moon() -> Vec<MoonPhase> {
    (0..12)
        .map(|i| {
            let phase = 15.0 * f64::from(i);
            let e = tuile_atmosphere::moon_irradiance(
                phase.to_radians(),
                tuile_atmosphere::moon::MOON_MEAN_DISTANCE,
            );
            MoonPhase {
                phase_deg: phase,
                irradiance_log10: e.log10(),
            }
        })
        .collect()
}

/// Every observable of the atmosphere `params`.
pub fn observe(params: AtmosphereParams) -> Observed {
    let air = LutAtmosphere::of(params);
    Observed {
        turbidity: params.turbidity(),
        aerosol_depth_550: params.aerosol_depth(),
        visual_range_km: visual_range_km(&params),
        horizon: horizons(&air),
        twilight: twilight(&air),
        moon: moon(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_visual_range_is_koschmieders() {
        // The air named here, not the defaults (which the calibration
        // moves): the model's former reference air, Rayleigh at 5.802,
        // 13.558 and 33.1 per 10⁶ m over 8 km, turbidity 2. σ(550) at sea
        // level 1.04e-4 /m: a visual range of some 37.6 km.
        let mut air = AtmosphereParams::default();
        air.rayleigh_scattering = [5.802e-6, 13.558e-6, 33.1e-6];
        air.rayleigh_scale_height = 8_000.0;
        let air = air.with_turbidity(2.0);
        let v = visual_range_km(&air);
        assert!((v - 37.6).abs() < 0.1, "{v}");
        assert!(visual_range_km(&air.with_turbidity(4.0)) < v);
        let defaults = AtmosphereParams::default();
        assert!(visual_range_km(&AtmosphereParams::hazy()) < visual_range_km(&defaults));
    }

    #[test]
    fn the_observables_are_the_same_to_the_bit_twice() {
        let a = observe(AtmosphereParams::default());
        let b = observe(AtmosphereParams::default());
        assert_eq!(
            serde_json::to_string(&a).unwrap_or_default(),
            serde_json::to_string(&b).unwrap_or_default()
        );
        assert_eq!(a.horizon.len(), HORIZON_HEIGHTS.len());
        // The full Moon is some 1/400 000 of the Sun.
        let full = a.moon[0].irradiance_log10;
        assert!((full + 5.6).abs() < 0.1, "{full}");
        // The light falls through twilight.
        assert!(a
            .twilight
            .windows(2)
            .all(|w| w[1].ground_log10 < w[0].ground_log10));
    }
}
