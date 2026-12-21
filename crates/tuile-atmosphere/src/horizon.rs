// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The horizon as the model sees it, on the CPU, in f64: the light along
//! lines of sight across the horizon of an eye at some height, finer than
//! any table — the sky over the horizon, and under it the model's ground
//! seen through the air, lit by the sun and by the sky.
//!
//! What a calibration holds against a measured horizon, and what a
//! renderer's horizon is held against: `tuile-film-gpu`'s
//! `tests/horizon_profile.rs` draws the same lines on the GPU and holds the
//! jump at the horizon to this one's. From the profile, two numbers: its
//! [`HorizonProfile::width`], how many radians the change across the
//! horizon takes, and its [`HorizonProfile::contrast`], how much brighter
//! the sky just over it is than the ground just under it.
//!
//! The frame is the eye's: `z` up, the lines of sight in the plane of `y`
//! and `z` (the heading is `y`), the sun anywhere. Elevations are counted
//! from the horizon of the tables' sphere ([`LUT_RADIUS`]) at the eye's
//! height: nought is the line that grazes the ground.

use glam::DVec3;

use crate::hillaire::{LutAtmosphere, LUT_RADIUS};
use crate::REC709_LUMA;

/// One line of sight across the horizon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonSample {
    /// Radians over the horizon (negative: under it).
    pub elevation: f64,
    /// The light along the line, per unit of the sun's irradiance outside
    /// the air, per steradian, red, green, blue: the air's and, under the
    /// horizon, the ground's through it.
    pub light: [f64; 3],
    /// The transmittance along the line, to the ground or out of the air.
    pub through: [f64; 3],
}

/// The light across the horizon of one eye.
#[derive(Debug, Clone, PartialEq)]
pub struct HorizonProfile {
    /// The eye's height over the tables' sphere, metres.
    pub height: f64,
    /// The horizon's depression under the eye's level, radians: how far
    /// down the line grazing the ground looks.
    pub dip: f64,
    /// By increasing elevation.
    pub samples: Vec<HorizonSample>,
}

/// The depression of the horizon of the tables' sphere under the level of
/// an eye `height` over it, radians: `acos(R / (R + h))`.
pub fn horizon_dip(height: f64) -> f64 {
    let r = LUT_RADIUS;
    (r / (r + height.max(0.0))).min(1.0).acos()
}

/// The horizon of an eye `height` over the ground looking along `y`, the
/// sun towards `sun` (unit, the eye's frame), at each of `elevations`
/// (radians over the horizon, increasing): each line marched in `steps`
/// even steps ([`LutAtmosphere::march`]), the ground it ends on lit by the
/// sun as the march lights it, and by the sky as the irradiance table
/// gives it ([`LutAtmosphere::level_irradiance`]) — the model's ground
/// albedo under both.
pub fn horizon_profile(
    air: &LutAtmosphere,
    height: f64,
    sun: DVec3,
    elevations: &[f64],
    steps: usize,
) -> HorizonProfile {
    let h = height.max(0.0);
    let dip = horizon_dip(h);
    let r0 = LUT_RADIUS + h;
    let albedo = air.params().ground_albedo / std::f64::consts::PI;
    let samples = elevations
        .iter()
        .map(|&elevation| {
            let e = elevation - dip;
            let dir = DVec3::new(0.0, e.cos(), e.sin());
            let ray = air.march(h, dir, sun, None, steps, false);
            let mut light = ray.inscattered;
            // The march lights the ground it ends on by the sun alone: the
            // sky's light on it too.
            let disc = r0 * r0 * dir.z * dir.z - (r0 * r0 - LUT_RADIUS * LUT_RADIUS);
            if dir.z < 0.0 && disc >= 0.0 {
                let t = -r0 * dir.z - disc.sqrt();
                let up = (DVec3::new(0.0, 0.0, r0) + dir * t).normalize();
                let sky = air.level_irradiance(0.0, up.dot(sun));
                for c in 0..3 {
                    light[c] += ray.transmittance[c] * sky[c] * albedo;
                }
            }
            HorizonSample {
                elevation,
                light,
                through: ray.transmittance,
            }
        })
        .collect();
    HorizonProfile {
        height: h,
        dip,
        samples,
    }
}

/// The Rec. 709 luminance of a colour.
fn luma(c: [f64; 3]) -> f64 {
    (0..3).map(|k| REC709_LUMA[k] * c[k]).sum()
}

impl HorizonProfile {
    /// The luminance of each sample.
    pub fn luminance(&self) -> Vec<f64> {
        self.samples.iter().map(|s| luma(s.light)).collect()
    }

    /// The mean luminance of the samples within `[a0, a1]` radians.
    fn mean_between(&self, a0: f64, a1: f64) -> Option<f64> {
        let within: Vec<f64> = self
            .samples
            .iter()
            .filter(|s| s.elevation >= a0 && s.elevation <= a1)
            .map(|s| luma(s.light))
            .collect();
        (!within.is_empty()).then(|| within.iter().sum::<f64>() / within.len() as f64)
    }

    /// How many radians the change across the horizon takes: between the
    /// last line under 10 % of the way from the light `reach` radians under
    /// the horizon to the light `reach` over it and the first line over
    /// 90 %, within `±reach`. `None` when there is no change to speak of or
    /// the samples do not span it.
    pub fn width(&self, reach: f64) -> Option<f64> {
        let lo = self.mean_between(-reach - reach / 8.0, -reach + reach / 8.0)?;
        let hi = self.mean_between(reach - reach / 8.0, reach + reach / 8.0)?;
        let span = hi - lo;
        if span.abs() <= 1e-12 * hi.abs().max(lo.abs()) {
            return None;
        }
        let inside: Vec<(f64, f64)> = self
            .samples
            .iter()
            .filter(|s| s.elevation.abs() <= reach)
            .map(|s| (s.elevation, (luma(s.light) - lo) / span))
            .collect();
        let first90 = inside.iter().find(|(_, share)| *share >= 0.9)?.0;
        let last10 = inside.iter().rev().find(|(_, share)| *share <= 0.1)?.0;
        Some((first90 - last10).abs())
    }

    /// The share of the change of light within `±reach` radians of the
    /// horizon that is made across it, within `±across`: the step between
    /// the light at the last line under `−across` and the first line over
    /// `across`, over the whole variation of the light from `−reach` to
    /// `reach` (the sum of the changes from line to line). One where the
    /// horizon is a sharp edge on flat light, nought where it is no edge at
    /// all. `None` when the samples do not span it or nothing changes.
    pub fn step_share(&self, across: f64, reach: f64) -> Option<f64> {
        let inside: Vec<(f64, f64)> = self
            .samples
            .iter()
            .filter(|s| s.elevation.abs() <= reach)
            .map(|s| (s.elevation, luma(s.light)))
            .collect();
        let under = inside.iter().rev().find(|(e, _)| *e <= -across)?.1;
        let over = inside.iter().find(|(e, _)| *e >= across)?.1;
        let variation: f64 = inside.windows(2).map(|w| (w[1].1 - w[0].1).abs()).sum();
        (variation > 0.0).then(|| (over - under).abs() / variation)
    }

    /// How much brighter the sky is just over the horizon than the ground
    /// just under it: `log10` of the ratio of the mean luminance over
    /// `(0, reach]` to the mean over `[−reach, 0)`.
    pub fn contrast(&self, reach: f64) -> Option<f64> {
        let over = self.mean_between(f64::MIN_POSITIVE, reach)?;
        let under = self.mean_between(-reach, -f64::MIN_POSITIVE)?;
        (over > 0.0 && under > 0.0).then(|| (over / under).log10())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AtmosphereParams;

    fn sun_at(az_deg: f64, el_deg: f64) -> DVec3 {
        let (az, el) = (az_deg.to_radians(), el_deg.to_radians());
        DVec3::new(az.sin() * el.cos(), az.cos() * el.cos(), el.sin())
    }

    fn arcmin(a: f64) -> f64 {
        (a / 60.0).to_radians()
    }

    #[test]
    fn the_dip_is_the_tangents() {
        assert_eq!(horizon_dip(0.0), 0.0);
        // From 10 km, some 3.2°.
        let d = horizon_dip(10_000.0).to_degrees();
        assert!((d - 3.2).abs() < 0.03, "{d}");
    }

    #[test]
    fn over_the_horizon_it_is_the_sky_and_under_it_the_ground_through_the_air() {
        let air = LutAtmosphere::today();
        let sun = sun_at(270.0, 5.0);
        let h = 10_000.0;
        let p = horizon_profile(&air, h, sun, &[arcmin(-120.0), arcmin(120.0)], 256);
        let [under, over] = [p.samples[0], p.samples[1]];
        // Over: the march alone, out of the air.
        let e = arcmin(120.0) - p.dip;
        let ray = air.march(h, DVec3::new(0.0, e.cos(), e.sin()), sun, None, 256, false);
        assert_eq!(over.light, ray.inscattered);
        assert_eq!(over.through, ray.transmittance);
        // Under: the march, which lights the ground by the sun, and the
        // sky's light on that ground through the air besides.
        let e = arcmin(-120.0) - p.dip;
        let ray = air.march(h, DVec3::new(0.0, e.cos(), e.sin()), sun, None, 256, false);
        for c in 0..3 {
            assert!(under.light[c] > ray.inscattered[c], "channel {c}");
        }
        assert!(under.through[1] > 0.0 && under.through[1] < 1.0);
    }

    #[test]
    fn the_air_softens_the_horizon_from_a_height() {
        let air = LutAtmosphere::today();
        let sun = sun_at(270.0, 30.0);
        let elevations: Vec<f64> = (-600..=600).map(|i| arcmin(i as f64 * 0.25)).collect();
        let (across, reach) = (arcmin(0.5), arcmin(120.0));
        let low = horizon_profile(&air, 2.0, sun, &elevations, 512);
        let high = horizon_profile(&air, 10_000.0, sun, &elevations, 512);
        let (s_low, s_high) = (
            low.step_share(across, reach).unwrap(),
            high.step_share(across, reach).unwrap(),
        );
        // From 2 m the line just under the horizon ends on ground a few
        // kilometres off and the line just over it crosses the whole air:
        // the horizon is an edge, a fifth of the whole variation of the
        // light within 2° made across a minute of arc (0.195 under the
        // calibrated air, 0.181 under the former). From 10 km both lines
        // cross hundreds of kilometres of air and the ground there is all
        // veil: no edge left (0.0046 and 0.0049). The bounds sit twice
        // inside either side, twenty times apart.
        assert!(s_low > 0.1, "from 2 m: {s_low}");
        assert!(s_high < 0.01, "from 10 km: {s_high}");
        // Defined both ways: the sign is the medium's and the sun's (from
        // 2 m under a sun 30° up, the near ground is brighter than the sky
        // at the horizon).
        assert!(low.contrast(reach).is_some() && high.contrast(reach).is_some());
    }

    #[test]
    fn the_profile_follows_the_medium() {
        // More aerosols: a brighter veil over the ground, less contrast.
        let sun = sun_at(270.0, 30.0);
        let elevations: Vec<f64> = (-480..=480).map(|i| arcmin(i as f64 * 0.25)).collect();
        let reach = arcmin(60.0);
        let clear = LutAtmosphere::today();
        let hazy = LutAtmosphere::new(AtmosphereParams::hazy());
        let c = horizon_profile(&clear, 3_000.0, sun, &elevations, 256);
        let h = horizon_profile(&hazy, 3_000.0, sun, &elevations, 256);
        assert!(h.contrast(reach).unwrap() < c.contrast(reach).unwrap());
    }
}
