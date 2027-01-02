// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sun's disc as the sky draws it, on the CPU: `disc_seen` in
//! `seen.wgsl` for an emitter, in f64, held to the shader by
//! `tests/disc_seen.rs`; and for a reflector, the Moon — its phase,
//! its surface's albedo and relief read from its table as the shader
//! samples it ([`reflector_seen`]).
//!
//! What a line of sight sends the eye of the disc is its law at the point
//! of the disc the line meets — the limb darkened channel by channel
//! ([`LimbDarkening`]), the law divided by its mean so that the disc
//! carries its light — over the disc's solid angle, and the share of the
//! pixel it covers; a disc a few pixels across is drawn as a star is, an
//! image as spread as its light and the pixel's, carrying the same light. In units of the sun's irradiance outside the
//! air, as everything of [`crate::LutAtmosphere`]: the air before the disc
//! is not taken here, a caller multiplies by the transmittance along the
//! line, as the shader does. What this gives is what an instrument holds
//! the sky's aureole against: at the disc's centre the sun is some
//! eighteen thousand times its irradiance per steradian, more in the blue
//! than in the red.

use glam::DVec3;

use crate::hillaire::SUN_ANGULAR_RADIUS;
use crate::limb::LimbDarkening;

/// How far, in its own standard deviations, the image of a disc too small
/// for its law to be drawn point by point reaches: a Gaussian cut there and
/// lowered to nought at the cut — `SOFT_CUT` in `seen.wgsl`, which says why
/// two and a half.
pub const SOFT_CUT: f64 = 2.5;

/// The solid angle of a disc of angular radius `rho`, radians: `2π (1 −
/// cos ρ)`, written as `4π sin²(ρ/2)` — the same in f64, and a disc a
/// quarter of a degree across keeps its digits.
pub fn disc_solid_angle(rho: f64) -> f64 {
    let s = (0.5 * rho).sin();
    4.0 * std::f64::consts::PI * s * s
}

/// Where the light of a disc darkened by `law` is spread, along any axis,
/// in units of its radius squared, as the image of a disc too small to be
/// drawn point by point is drawn: the green channel's
/// [`LimbDarkening::variance`], the one the uniform hands the shader for
/// every channel (`sun_disc.z`, read by `body_of` in `seen.wgsl`).
pub fn image_variance(law: &LimbDarkening) -> f64 {
    law.variance()[1]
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
    /// Its limb darkening, per channel.
    pub limb: LimbDarkening,
    /// An axis across the sky, unit and square to `towards`, along which
    /// its light's centre and spread are read.
    pub axis: DVec3,
    /// Its light's centre along `axis`, in units of `rho`.
    pub centre: f64,
    /// Its light's variance along `axis` and across it, in units of `rho`
    /// squared.
    pub variance: [f64; 2],
}

impl Emitter {
    /// The sun along `towards`, drawn `scale` times its size
    /// (`SkyLook::sun_scale`): what `AtmosphereUniform::new` hands the
    /// shader and `body_of(0u)` makes of it.
    pub fn sun(towards: DVec3, scale: f64) -> Self {
        let limb = LimbDarkening::sun();
        let v = image_variance(&limb);
        Self {
            towards,
            rho: SUN_ANGULAR_RADIUS * scale.max(0.0),
            true_rho: SUN_ANGULAR_RADIUS,
            solid: disc_solid_angle(SUN_ANGULAR_RADIUS),
            weight: 1.0,
            limb,
            axis: across_of(towards),
            centre: 0.0,
            variance: [v, v],
        }
    }
}

/// A unit vector square to the unit `t`: `across_of` in `seen.wgsl`.
fn across_of(t: DVec3) -> DVec3 {
    let other = if t.z.abs() > 0.9 { DVec3::X } else { DVec3::Z };
    t.cross(other).normalize()
}

/// A disc along a line of sight: the radiance it sends the eye, before the
/// air, per channel (red, green, blue), and how much of the pixel it
/// covers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiscSeen {
    pub radiance: [f64; 3],
    pub cover: f64,
}

/// An emitter's law at a point of its disc and its sum over the disc:
/// `disc_law` in `seen.wgsl` for an emitter.
struct DiscLaw {
    /// The limb darkening at the point, over its mean, per channel.
    law: [f64; 3],
    /// The law's sum over the disc, per unit of its light: 1.
    sum: f64,
}

/// `disc_law` for an emitter, at the point of its disc whose surface's
/// slope to the eye has the cosine `mu`: its law lowered to `(1 − u (1 −
/// μ)) μ^α` over its mean, a channel ([`LimbDarkening::normalised`]).
fn emitter_law(body: &Emitter, mu: f64) -> DiscLaw {
    DiscLaw {
        law: body.limb.normalised(mu),
        sum: 1.0,
    }
}

/// The share per steradian, at (`a`, `c`) radians from its centre, of the
/// light of an image whose variances along two square axes are `va` and
/// `vc`, cut at [`SOFT_CUT`] (it holds all of the light): `soft_image` in
/// `seen.wgsl`.
pub fn soft_image(a: f64, c: f64, va: f64, vc: f64) -> f64 {
    let m2 = a * a / va + c * c / vc;
    let cut = SOFT_CUT * SOFT_CUT;
    if m2 >= cut {
        return 0.0;
    }
    let edge = (-0.5 * cut).exp();
    let whole = 2.0 * std::f64::consts::PI * (va * vc).sqrt() * (1.0 - edge * (1.0 + 0.5 * cut));
    ((-0.5 * m2).exp() - edge) / whole
}

/// `disc_seen` for an emitter: the disc `body` along the unit `n`, drawn for
/// a pixel `pixel` radians wide — before the transmittance the shader
/// multiplies it by.
pub fn disc_seen(n: DVec3, pixel: f64, body: &Emitter) -> DiscSeen {
    let none = DiscSeen {
        radiance: [0.0; 3],
        cover: 0.0,
    };
    if body.weight <= 0.0 || body.rho <= 0.0 {
        return none;
    }
    let c = n.dot(body.towards);
    if c <= 0.0 {
        return none;
    }
    let off = n - body.towards * c;
    let apart = off.length();
    let rho = body.rho;
    let sigma = 0.8 * pixel;
    let va = sigma * sigma + body.variance[0] * rho * rho;
    let vc = sigma * sigma + body.variance[1] * rho * rho;
    if apart > rho + pixel + SOFT_CUT * va.max(vc).sqrt() {
        return none;
    }
    // The point of the disc the pixel stands for; past the edge, the point
    // as far inside it.
    let x = (apart.min(2.0 * rho - apart) / rho).clamp(0.0, 1.0);
    let mu = (1.0 - x * x).max(0.0).sqrt();
    let law = emitter_law(body, mu);
    let cover = ((rho - apart) / pixel + 0.5).clamp(0.0, 1.0);
    let sharp = law
        .law
        .map(|l| body.weight * l / body.solid * cover / (1.0 + pixel * pixel / (12.0 * rho * rho)));
    // Its light as its image, about the centre of its light and as spread
    // as it.
    let scale = rho / body.true_rho;
    let flux = body.weight * law.sum * scale * scale;
    let across = body.towards.cross(body.axis);
    let along = off.dot(body.axis) - body.centre * rho;
    let soft = flux * soft_image(along, off.dot(across), va, vc);
    // The blend is on how far its light spreads against the pixel: twice
    // its widest deviation.
    let spread = 2.0 * body.variance[0].max(body.variance[1]).sqrt() * rho;
    let k = ((spread / pixel - 2.5) / 2.5).clamp(0.0, 1.0);
    DiscSeen {
        radiance: sharp.map(|s| soft + (s - soft) * k),
        cover,
    }
}

/// The Moon's table as a shader samples it (`moon_ground` in `seen.wgsl`):
/// its mip levels ([`crate::moon_surface::MoonSurface::texture_levels`]),
/// each texel the albedo and the height over the Moon's radius, read
/// between texels as a linear, clamped sampler reads them.
#[derive(Debug, Clone, PartialEq)]
pub struct MoonTable {
    /// Each level: its width, its height and its texels.
    pub levels: Vec<(u32, u32, Vec<[f32; 2]>)>,
}

impl MoonTable {
    /// The embedded surface's first `levels` levels, in f32.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn of_surface(levels: u32) -> Self {
        Self {
            levels: crate::moon_surface::moon_surface().texture_levels(levels),
        }
    }

    /// The rows of the first level: what a texel is, in radians of the
    /// Moon's arc, from.
    fn rows(&self) -> f64 {
        f64::from(self.levels[0].1)
    }

    /// The table at `uv`, level `level`: a linear sampler clamped at the
    /// edges.
    fn sample(&self, u: f64, v: f64, level: usize) -> [f64; 2] {
        let (w, h, texels) = &self.levels[level.min(self.levels.len() - 1)];
        let (w, h) = (*w as i64, *h as i64);
        let x = u * w as f64 - 0.5;
        let y = v * h as f64 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |i: i64, j: i64| {
            let t = texels[(j.clamp(0, h - 1) * w + i.clamp(0, w - 1)) as usize];
            [f64::from(t[0]), f64::from(t[1])]
        };
        let (i, j) = (x0 as i64, y0 as i64);
        let [a, b, c, d] = [at(i, j), at(i + 1, j), at(i, j + 1), at(i + 1, j + 1)];
        [0, 1].map(|k| {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bottom = c[k] + (d[k] - c[k]) * fx;
            top + (bottom - top) * fy
        })
    }

    /// The table at latitude `lat`, east longitude `lon`, radians.
    fn at(&self, lat: f64, lon: f64, level: usize) -> [f64; 2] {
        use std::f64::consts::PI;
        self.sample((lon + PI) / (2.0 * PI), (0.5 * PI - lat) / PI, level)
    }
}

/// The Moon's surface laid on its disc: the turn from the Earth's frame to
/// the Moon's, one over the near side's mean albedo, the table and its
/// last level.
#[derive(Debug, Clone, PartialEq)]
pub struct LaidSurface {
    pub body: glam::DMat3,
    pub inverse_near_mean: f64,
    pub table: MoonTable,
}

/// A disc that sends back the sun's light: the Moon, as `body_of(1u)` in
/// `seen.wgsl` holds it, from what `AtmosphereUniform::new` hands it.
#[derive(Debug, Clone, PartialEq)]
pub struct Reflector {
    /// Towards its centre, unit.
    pub towards: DVec3,
    /// Its drawn angular radius, radians.
    pub rho: f64,
    /// Its own angular radius, radians.
    pub true_rho: f64,
    /// The solid angle of its own disc.
    pub solid: f64,
    /// Its light outside the air, against the sun's.
    pub weight: f64,
    /// Across the sky towards the sun, unit and square to `towards`: the
    /// phase's axis on the disc.
    pub axis: DVec3,
    /// Its light's centre along `axis`, in units of `rho`.
    pub centre: f64,
    /// Its light's variance along `axis` and across it.
    pub variance: [f64; 2],
    /// The phase angle, radians.
    pub alpha: f64,
    /// What the sunlit law is divided by: its mean over the disc, the
    /// surface laid on it when it is.
    pub mean: f64,
    /// The earthshine against that mean.
    pub earth: f64,
    /// The surface, or `None` for a uniform, smooth Moon.
    pub surface: Option<LaidSurface>,
}

impl Reflector {
    /// The Moon towards `to_moon` (unit), at phase angle `alpha`, of
    /// angular radius `angular_radius`, its light `weight` against the
    /// sun's, the sun towards `to_sun`, drawn `scale` times its size, its
    /// surface laid on from `table` when `ecef_to_moon` turns it: the
    /// uniform's arithmetic (`AtmosphereUniform::new`), in f64.
    pub fn moon(
        to_moon: DVec3,
        to_sun: DVec3,
        alpha: f64,
        angular_radius: f64,
        weight: f64,
        scale: f64,
        surface: Option<(glam::DMat3, MoonTable)>,
    ) -> Self {
        let towards = to_moon.normalize_or_zero();
        let towards_eye = -towards;
        let axis = (to_sun - towards_eye * to_sun.dot(towards_eye))
            .try_normalize()
            .unwrap_or_else(|| towards_eye.any_orthonormal_vector());
        let distance = crate::moon::MOON_RADIUS / angular_radius.sin().max(1e-9);
        let disc = crate::moon_light::MoonDisc::at(alpha, distance);
        let data = crate::data::SkyData::default();
        let (mean, surface) = match surface.zip(data.moon()) {
            Some(((body, table), held)) => {
                let near = held.near_side_mean;
                let laid = held
                    .surface
                    .disc(alpha, towards, axis, body, disc.mean, near);
                (
                    laid.lit_mean,
                    Some(LaidSurface {
                        body,
                        inverse_near_mean: 1.0 / near,
                        table,
                    }),
                )
            }
            None => (disc.mean, None),
        };
        Self {
            towards,
            rho: angular_radius * scale.max(0.0),
            true_rho: angular_radius,
            solid: disc_solid_angle(angular_radius),
            weight,
            axis,
            centre: disc.centroid,
            variance: disc.variance,
            alpha: disc.alpha,
            mean: mean.max(1e-30),
            earth: disc.earthshine / disc.mean,
            surface,
        }
    }
}

/// `moon_ground` in `seen.wgsl`: the albedo ratio and the normal, the
/// relief's slopes tilting it, of the Moon's ground whose untilted normal
/// is `n`, read at `level`.
fn moon_ground(surface: &Option<LaidSurface>, n: DVec3, level: f64) -> (f64, DVec3) {
    let Some(s) = surface else {
        return (1.0, n);
    };
    let q = (s.body * n).normalize();
    let lat = q.z.clamp(-1.0, 1.0).asin();
    let lon = q.y.atan2(q.x);
    let l = level as usize;
    let d = std::f64::consts::PI / s.table.rows() * level.exp2();
    let here = s.table.at(lat, lon, l);
    let east_slope = (s.table.at(lat, lon + d, l)[1] - s.table.at(lat, lon - d, l)[1])
        / (2.0 * d * lat.cos().max(d));
    let north_slope = (s.table.at(lat + d, lon, l)[1] - s.table.at(lat - d, lon, l)[1]) / (2.0 * d);
    let east = DVec3::new(-lon.sin(), lon.cos(), 0.0);
    let north = DVec3::new(-lat.sin() * lon.cos(), -lat.sin() * lon.sin(), lat.cos());
    let tilted = (q - east * east_slope - north * north_slope).normalize();
    (here[0] * s.inverse_near_mean, s.body.transpose() * tilted)
}

/// `disc_law` for a reflector: Akimov's law in its phase at its ground's
/// own facing, times the ground's albedo ratio, over the sunlit mean, and
/// the earthshine, the albedo's too; the sum one and the earthshine.
fn reflector_law(body: &Reflector, p: DVec3, mu: f64, level: f64) -> DiscLaw {
    let (ratio, n) = moon_ground(&body.surface, p - body.towards * mu, level);
    let x1 = n.dot(body.axis);
    let x2 = n.dot(body.towards.cross(body.axis));
    let lit =
        ratio * crate::moon_light::akimov(body.alpha, x1, x2, -n.dot(body.towards)) / body.mean;
    let law = lit + body.earth * ratio;
    DiscLaw {
        law: [law; 3],
        sum: 1.0 + body.earth,
    }
}

/// `disc_seen` for a reflector: the Moon `body` along the unit `n`, drawn
/// for a pixel `pixel` radians wide, its table read at `max_level` at most
/// — before the transmittance and the Moon's colour, which the shader
/// multiplies it by.
pub fn reflector_seen(n: DVec3, pixel: f64, body: &Reflector, max_level: f64) -> DiscSeen {
    let none = DiscSeen {
        radiance: [0.0; 3],
        cover: 0.0,
    };
    if body.weight <= 0.0 || body.rho <= 0.0 {
        return none;
    }
    let c = n.dot(body.towards);
    if c <= 0.0 {
        return none;
    }
    let off = n - body.towards * c;
    let apart = off.length();
    let rho = body.rho;
    let sigma = 0.8 * pixel;
    let va = sigma * sigma + body.variance[0] * rho * rho;
    let vc = sigma * sigma + body.variance[1] * rho * rho;
    if apart > rho + pixel + SOFT_CUT * va.max(vc).sqrt() {
        return none;
    }
    let x = (apart.min(2.0 * rho - apart) / rho).clamp(0.0, 1.0);
    let p = off / apart.max(1e-30) * x;
    let mu = (1.0 - x * x).max(0.0).sqrt();
    let rows = body.surface.as_ref().map_or(1.0, |s| s.table.rows());
    let texels = pixel / rho * rows / std::f64::consts::PI;
    let level = texels.max(1e-6).log2().clamp(0.0, max_level).round();
    let law = reflector_law(body, p, mu, level);
    let cover = ((rho - apart) / pixel + 0.5).clamp(0.0, 1.0);
    let sharp = law
        .law
        .map(|l| body.weight * l / body.solid * cover / (1.0 + pixel * pixel / (12.0 * rho * rho)));
    let scale = rho / body.true_rho;
    let flux = body.weight * law.sum * scale * scale;
    let across = body.towards.cross(body.axis);
    let along = off.dot(body.axis) - body.centre * rho;
    let soft = flux * soft_image(along, off.dot(across), va, vc);
    let spread = 2.0 * body.variance[0].max(body.variance[1]).sqrt() * rho;
    let k = ((spread / pixel - 2.5) / 2.5).clamp(0.0, 1.0);
    DiscSeen {
        radiance: sharp.map(|s| soft + (s - soft) * k),
        cover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disc many pixels across carries its light: summed over a grid of
    /// pixels, its radiance is its irradiance, one, in every channel.
    #[test]
    fn a_wide_disc_sends_its_light() {
        let sun = Emitter::sun(DVec3::Z, 1.0);
        for pixel in [SUN_ANGULAR_RADIUS / 20.0, SUN_ANGULAR_RADIUS / 2.0] {
            let n = (4.0 * SUN_ANGULAR_RADIUS / pixel) as i32;
            let mut sum = [0.0; 3];
            for j in -n..=n {
                for i in -n..=n {
                    let d = DVec3::new(i as f64 * pixel, j as f64 * pixel, 1.0).normalize();
                    let r = disc_seen(d, pixel, &sun).radiance;
                    for (s, r) in sum.iter_mut().zip(r) {
                        *s += r * pixel * pixel;
                    }
                }
            }
            for (c, s) in sum.iter().enumerate() {
                assert!((s - 1.0).abs() < 0.03, "pixel {pixel} channel {c}: {s}");
            }
        }
    }

    /// A disc no wider than a pixel is drawn as its image: summed over a
    /// grid of pixels it carries its light, and past [`SOFT_CUT`] of its
    /// image's deviations it sends nothing, however near the disc's edge.
    #[test]
    fn a_small_discs_image_carries_its_light_and_stops_at_its_cut() {
        let sun = Emitter::sun(DVec3::Z, 1.0);
        let pixel = 2.0 * SUN_ANGULAR_RADIUS;
        let mut sum = [0.0; 3];
        for j in -2..=2 {
            for i in -2..=2 {
                let d = DVec3::new(i as f64 * pixel, j as f64 * pixel, 1.0).normalize();
                let r = disc_seen(d, pixel, &sun).radiance;
                for (s, r) in sum.iter_mut().zip(r) {
                    *s += r * pixel * pixel;
                }
            }
        }
        for (c, s) in sum.iter().enumerate() {
            assert!((s - 1.0).abs() < 0.01, "channel {c}: {s}");
        }
        // A pixel a quarter of the radius: the image reaches 2.5 × √0.262
        // radii, some 1.28, and the ramp ends at 1.125.
        let pixel = SUN_ANGULAR_RADIUS / 4.0;
        let d = DVec3::new((1.5 * SUN_ANGULAR_RADIUS).tan(), 0.0, 1.0).normalize();
        assert_eq!(disc_seen(d, pixel, &sun).radiance, [0.0; 3]);
    }

    /// At its centre, the disc is its light over its solid angle, raised by
    /// the limb darkening's mean, channel by channel: some eighteen thousand
    /// times the sun's irradiance per steradian, the blue's more than the
    /// red's.
    #[test]
    fn the_centre_is_the_light_over_the_solid_angle() {
        let sun = Emitter::sun(DVec3::Z, 1.0);
        let centre = disc_seen(DVec3::Z, SUN_ANGULAR_RADIUS / 50.0, &sun).radiance;
        let mean = sun.limb.mean();
        for c in 0..3 {
            let expected = 1.0 / disc_solid_angle(SUN_ANGULAR_RADIUS) / mean[c];
            assert!(
                (centre[c] / expected - 1.0).abs() < 1e-3,
                "channel {c}: {} {expected}",
                centre[c]
            );
            assert!(centre[c] > 1.5e4, "channel {c}: {}", centre[c]);
        }
        assert!(centre[2] > centre[0], "{centre:?}");
    }
}
