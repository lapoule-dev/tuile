// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sun's disc as the sky draws it, on the CPU: `disc_seen` in
//! `seen.wgsl` for an emitter, in f64, held to the shader by
//! `tests/disc_seen.rs`.
//!
//! What a line of sight sends the eye of the disc is its law at the point
//! of the disc the line meets — the limb darkened, the law divided by its
//! mean so that the disc carries its light — over the disc's solid angle,
//! and the share of the pixel it covers; a disc a few pixels across is
//! drawn as a star is, a Gaussian carrying the same light. In units of the
//! sun's irradiance outside the air, as everything of
//! [`crate::LutAtmosphere`]: the air before the disc is not taken here, a
//! caller multiplies by the transmittance along the line, as the shader
//! does. What this gives is what an instrument holds the sky's aureole
//! against: at the disc's centre the sun is some fifteen thousand times
//! its irradiance per steradian.

use glam::DVec3;

use crate::hillaire::SUN_ANGULAR_RADIUS;

/// The sun's linear limb darkening, `1 − u (1 − μ)`: grey, `u = 0.6`.
pub const SUN_LIMB_DARKENING: f64 = 0.6;

/// The solid angle of a disc of angular radius `rho`, radians: `2π (1 −
/// cos ρ)`, written as `4π sin²(ρ/2)` — the same in f64, and a disc a
/// quarter of a degree across keeps its digits.
pub fn disc_solid_angle(rho: f64) -> f64 {
    let s = (0.5 * rho).sin();
    4.0 * std::f64::consts::PI * s * s
}

/// A disc that sends its own light, darkened towards its limb: the sun, as
/// the shader's `Body` holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Emitter {
    /// Towards its centre, unit.
    pub towards: DVec3,
    /// Its drawn angular radius (its own times the look's scale), radians.
    pub rho: f64,
    /// Its own angular radius, radians.
    pub true_rho: f64,
    /// The solid angle of its own disc, steradians.
    pub solid: f64,
    /// Its light outside the air, against the sun's.
    pub weight: f64,
    /// Its linear limb darkening's coefficient.
    pub limb: f64,
}

impl Emitter {
    /// The sun along `towards`, drawn `scale` times its size
    /// (`SkyLook::sun_scale`): what `AtmosphereUniform::new` hands the
    /// shader.
    pub fn sun(towards: DVec3, scale: f64) -> Self {
        Self {
            towards,
            rho: SUN_ANGULAR_RADIUS * scale.max(0.0),
            true_rho: SUN_ANGULAR_RADIUS,
            solid: disc_solid_angle(SUN_ANGULAR_RADIUS),
            weight: 1.0,
            limb: SUN_LIMB_DARKENING,
        }
    }
}

/// A disc along a line of sight: the radiance it sends the eye, before the
/// air, and how much of the pixel it covers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiscSeen {
    pub radiance: f64,
    pub cover: f64,
}

/// `disc_seen` for an emitter: the disc `body` along the unit `n`, drawn for
/// a pixel `pixel` radians wide — before the transmittance the shader
/// multiplies it by.
pub fn disc_seen(n: DVec3, pixel: f64, body: &Emitter) -> DiscSeen {
    let none = DiscSeen {
        radiance: 0.0,
        cover: 0.0,
    };
    if body.weight <= 0.0 || body.rho <= 0.0 {
        return none;
    }
    let c = n.dot(body.towards);
    if c <= 0.0 {
        return none;
    }
    let apart = (n - body.towards * c).length();
    let rho = body.rho;
    let sigma = 0.8 * pixel;
    let spread = (sigma * sigma + 0.25 * rho * rho).sqrt();
    if apart > rho + pixel + 5.0 * spread {
        return none;
    }
    // The point of the disc the pixel stands for; past the edge, the point
    // as far inside it.
    let x = (apart.min(2.0 * rho - apart) / rho).clamp(0.0, 1.0);
    let mu = (1.0 - x * x).max(0.0).sqrt();
    let u = body.limb;
    let law = (1.0 - u * (1.0 - mu)) / (1.0 - u / 3.0);
    let cover = ((rho - apart) / pixel + 0.5).clamp(0.0, 1.0);
    let sharp = body.weight * law / body.solid * cover / (1.0 + pixel * pixel / (12.0 * rho * rho));
    let scale = rho / body.true_rho;
    let flux = body.weight * scale * scale;
    let soft = flux * (-apart * apart / (2.0 * spread * spread)).exp()
        / (2.0 * std::f64::consts::PI * spread * spread);
    let k = ((rho / pixel - 2.5) / 2.5).clamp(0.0, 1.0);
    DiscSeen {
        radiance: soft + (sharp - soft) * k,
        cover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disc many pixels across carries its light: summed over a grid of
    /// pixels, its radiance is its irradiance, one.
    #[test]
    fn a_wide_disc_sends_its_light() {
        let sun = Emitter::sun(DVec3::Z, 1.0);
        for pixel in [SUN_ANGULAR_RADIUS / 20.0, SUN_ANGULAR_RADIUS / 2.0] {
            let n = (4.0 * SUN_ANGULAR_RADIUS / pixel) as i32;
            let mut sum = 0.0;
            for j in -n..=n {
                for i in -n..=n {
                    let d = DVec3::new(i as f64 * pixel, j as f64 * pixel, 1.0).normalize();
                    sum += disc_seen(d, pixel, &sun).radiance * pixel * pixel;
                }
            }
            assert!((sum - 1.0).abs() < 0.03, "pixel {pixel}: {sum}");
        }
    }

    /// At its centre, the disc is its light over its solid angle, raised by
    /// the limb darkening's mean: some eighteen thousand times the sun's
    /// irradiance per steradian.
    #[test]
    fn the_centre_is_the_light_over_the_solid_angle() {
        let sun = Emitter::sun(DVec3::Z, 1.0);
        let centre = disc_seen(DVec3::Z, SUN_ANGULAR_RADIUS / 50.0, &sun).radiance;
        let expected =
            1.0 / disc_solid_angle(SUN_ANGULAR_RADIUS) / (1.0 - SUN_LIMB_DARKENING / 3.0);
        assert!(
            (centre / expected - 1.0).abs() < 1e-3,
            "{centre} {expected}"
        );
        assert!(centre > 1.5e4, "{centre}");
    }
}
