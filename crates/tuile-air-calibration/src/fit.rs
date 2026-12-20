// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The fits: the engine's own model as the forward model, CPU only.
//!
//! - The aerosols: their depth in the green and their anisotropy, against
//!   the angular shape of the sky measurements of 2014 in each channel.
//!   Each capture's radiance in each channel is compared in logarithm and
//!   with its mean taken out, so neither the instrument's absolute scale
//!   nor the sun's irradiance enters: only how the sky's brightness is
//!   spread around the sun and down to the horizon. Directions within 8°
//!   of the sun are left out (the scanner's aureole). The aerosols' albedo
//!   and scale height are not fitted: the shape hardly sees them.
//! - The Moon's phase law: the linear and quartic coefficients of the
//!   magnitude law against the lunar model of Kieffer & Stone 2005 (ROLO,
//!   version 311g) at 553.8 nm, libration nought, from 1.5° to 97° of
//!   phase (the model's range), the magnitude counted from the model's own
//!   phase nought.

use std::time::Instant;

use tuile_atmosphere::{AtmosphereParams, LutAtmosphere};

use crate::sky::{direction, Capture, Convention};

/// Directions closer than this to the sun, degrees, are left out.
pub const AUREOLE_DEG: f64 = 8.0;

/// The residuals of one atmosphere against the captures.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SkyResiduals {
    /// Root mean square of the log residual, all captures, per channel.
    pub rms_per_channel: [f64; 3],
    pub rms: f64,
    /// The largest log residual, per channel.
    pub worst_per_channel: [f64; 3],
    /// Per capture, the RMS over its three channels.
    pub per_capture: Vec<(String, f64)>,
    pub samples: usize,
}

/// The radiance the model gives each kept sample of each capture.
fn model_sky(
    air: &LutAtmosphere,
    captures: &[Capture],
    conv: &Convention,
) -> Vec<Vec<(usize, [f64; 3])>> {
    captures
        .iter()
        .map(|c| {
            let sun = direction(c.sun_azimuth, c.sun_elevation);
            c.samples
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    let v = direction(conv.true_azimuth(s.azimuth), s.elevation);
                    (v.dot(sun) < AUREOLE_DEG.to_radians().cos())
                        .then(|| (i, air.sky_radiance(0.0, v, sun)))
                })
                .collect()
        })
        .collect()
}

/// The residuals of `params` against `captures`.
pub fn sky_residuals(
    params: AtmosphereParams,
    captures: &[Capture],
    conv: &Convention,
) -> SkyResiduals {
    let air = LutAtmosphere::new(params);
    let model = model_sky(&air, captures, conv);
    let mut sq = [0.0f64; 3];
    let mut worst = [0.0f64; 3];
    let mut n = 0usize;
    let mut per_capture = Vec::new();
    for (c, m) in captures.iter().zip(&model) {
        let mut csq = 0.0;
        for ch in 0..3 {
            let r: Vec<f64> = m
                .iter()
                .map(|(i, l)| c.samples[*i].radiance[ch].max(1e-9).ln() - l[ch].max(1e-12).ln())
                .collect();
            let mean = r.iter().sum::<f64>() / r.len() as f64;
            let s: f64 = r.iter().map(|x| (x - mean).powi(2)).sum();
            worst[ch] = r.iter().fold(worst[ch], |w, x| w.max((x - mean).abs()));
            sq[ch] += s;
            csq += s;
        }
        n += m.len();
        per_capture.push((c.name.clone(), (csq / (3 * m.len()) as f64).sqrt()));
    }
    let rms_per_channel = sq.map(|s| (s / n as f64).sqrt());
    SkyResiduals {
        rms_per_channel,
        rms: ((sq[0] + sq[1] + sq[2]) / (3 * n) as f64).sqrt(),
        worst_per_channel: worst,
        per_capture,
        samples: n,
    }
}

/// `params` with aerosols of anisotropy `g`.
pub fn with_anisotropy(params: AtmosphereParams, g: f64) -> AtmosphereParams {
    let mut p = params;
    p.mie_anisotropy = g;
    p
}

/// The cost of one evaluation of the forward model.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Cost {
    pub seconds: f64,
}

/// Time one evaluation.
pub fn one_evaluation(params: AtmosphereParams, captures: &[Capture], conv: &Convention) -> Cost {
    let t = Instant::now();
    let _ = sky_residuals(params, captures, conv);
    Cost {
        seconds: t.elapsed().as_secs_f64(),
    }
}

/// The aerosols' fit: the grid searched, the best point and the
/// residuals there.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AerosolFit {
    pub depth_550: f64,
    pub anisotropy: f64,
    pub residuals: SkyResiduals,
    pub evaluations: usize,
    pub grid: Vec<(f64, f64, f64)>,
}

/// Search a grid of depths × anisotropies, then a finer one around the
/// best, `threads` evaluations at a time.
pub fn fit_aerosols(
    base: AtmosphereParams,
    captures: &[Capture],
    conv: &Convention,
    depths: &[f64],
    anisotropies: &[f64],
    threads: usize,
) -> AerosolFit {
    let eval = |points: &[(f64, f64)]| -> Vec<(f64, f64, f64)> {
        let mut out = vec![(0.0, 0.0, 0.0); points.len()];
        for (chunk_pts, chunk_out) in points.chunks(threads).zip(out.chunks_mut(threads)) {
            std::thread::scope(|s| {
                let hs: Vec<_> = chunk_pts
                    .iter()
                    .map(|&(d, g)| {
                        s.spawn(move || {
                            let p = with_anisotropy(base, g).with_aerosol_depth(d);
                            (d, g, sky_residuals(p, captures, conv).rms)
                        })
                    })
                    .collect();
                for (h, o) in hs.into_iter().zip(chunk_out.iter_mut()) {
                    *o = h.join().unwrap_or((0.0, 0.0, f64::INFINITY));
                }
            });
        }
        out
    };
    let coarse: Vec<(f64, f64)> = depths
        .iter()
        .flat_map(|&d| anisotropies.iter().map(move |&g| (d, g)))
        .collect();
    let mut grid = eval(&coarse);
    let best = |g: &[(f64, f64, f64)]| {
        g.iter().copied().fold(
            (0.0, 0.0, f64::INFINITY),
            |a, b| if b.2 < a.2 { b } else { a },
        )
    };
    let (d0, g0, _) = best(&grid);
    let dd = depths
        .windows(2)
        .map(|w| w[1] - w[0])
        .fold(f64::INFINITY, f64::min)
        / 4.0;
    let dg_step = anisotropies
        .windows(2)
        .map(|w| w[1] - w[0])
        .fold(f64::INFINITY, f64::min)
        / 4.0;
    // One anisotropy given: it is held, and only the depth is refined.
    let (dg, js) = if anisotropies.len() > 1 {
        (dg_step, 3)
    } else {
        (0.0, 0)
    };
    let fine: Vec<(f64, f64)> = (-3..=3)
        .flat_map(|i| (-js..=js).map(move |j| (d0 + f64::from(i) * dd, g0 + f64::from(j) * dg)))
        .filter(|&(d, g)| {
            d >= 0.0 && (0.0..0.99).contains(&g) && (i32::from(d != d0) + i32::from(g != g0)) > 0
        })
        .collect();
    grid.extend(eval(&fine));
    let (depth_550, anisotropy, _) = best(&grid);
    let residuals = sky_residuals(
        with_anisotropy(base, anisotropy).with_aerosol_depth(depth_550),
        captures,
        conv,
    );
    AerosolFit {
        depth_550,
        anisotropy,
        residuals,
        evaluations: grid.len(),
        grid,
    }
}

/// The lunar model's coefficients at 553.8 nm (Kieffer & Stone 2005, table
/// 4 and equation 11): the phase polynomial (per radian), the three
/// opposition terms and their nonlinear parameters (degrees).
pub mod rolo {
    pub const A: [f64; 4] = [-2.125_04, -1.659_70, 0.384_09, -0.206_55];
    pub const D: [f64; 3] = [0.372_06, -0.107_45, 0.003_47];
    pub const P: [f64; 4] = [4.060_54, 12.880_2, 30.585_8, 16.749_8];

    /// ln of the disk-equivalent reflectance at phase `g` degrees,
    /// libration nought.
    pub fn ln_reflectance(g: f64) -> f64 {
        let r = g.to_radians();
        A[0] + A[1] * r
            + A[2] * r * r
            + A[3] * r * r * r
            + D[0] * (-g / P[0]).exp()
            + D[1] * (-g / P[1]).exp()
            + D[2] * ((g - P[2]) / P[3]).cos()
    }

    /// Magnitudes fainter than at phase nought.
    pub fn magnitude(g: f64) -> f64 {
        -2.5 / std::f64::consts::LN_10 * (ln_reflectance(g) - ln_reflectance(0.0))
    }
}

/// The Moon's phase law, fitted.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MoonFit {
    pub linear_per_deg: f64,
    pub quartic_per_deg4: f64,
    /// RMS and largest residual, magnitudes, from 1.5° to 97°, before
    /// (the committed law) and after.
    pub rms_before: f64,
    pub max_before: f64,
    pub rms_after: f64,
    pub max_after: f64,
}

/// Least squares of `c1·g + c4·g⁴` on ROLO's magnitude, every 0.5°.
pub fn fit_moon(linear: f64, quartic: f64) -> MoonFit {
    let gs: Vec<f64> = (3..=194).map(|i| f64::from(i) * 0.5).collect();
    let (mut s11, mut s14, mut s44, mut s1y, mut s4y) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for &g in &gs {
        let (x1, x4, y) = (g, g.powi(4), rolo::magnitude(g));
        s11 += x1 * x1;
        s14 += x1 * x4;
        s44 += x4 * x4;
        s1y += x1 * y;
        s4y += x4 * y;
    }
    let det = s11 * s44 - s14 * s14;
    let (mut c1, mut c4) = ((s1y * s44 - s4y * s14) / det, (s11 * s4y - s14 * s1y) / det);
    // The law runs to 180° and the lunar model stops at 97°: a negative
    // quartic would turn the Moon brighter again past some phase (136° for
    // the free fit). The quartic is held at nought or above, the linear
    // refitted alone when it would go under.
    if c4 < 0.0 {
        c4 = 0.0;
        c1 = s1y / s11;
    }
    let stats = |a: f64, b: f64| {
        let r: Vec<f64> = gs
            .iter()
            .map(|&g| a * g + b * g.powi(4) - rolo::magnitude(g))
            .collect();
        let rms = (r.iter().map(|x| x * x).sum::<f64>() / r.len() as f64).sqrt();
        (rms, r.iter().fold(0.0f64, |m, x| m.max(x.abs())))
    };
    let (rms_before, max_before) = stats(linear, quartic);
    let (rms_after, max_after) = stats(c1, c4);
    MoonFit {
        linear_per_deg: c1,
        quartic_per_deg4: c4,
        rms_before,
        max_before,
        rms_after,
        max_after,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolo_falls_with_phase_and_the_fit_follows_it() {
        // At 90° of phase the Moon is some 3 magnitudes under its phase
        // nought (the opposition surge included): Allen's law says 2.6.
        let m90 = rolo::magnitude(90.0);
        assert!((2.6..3.3).contains(&m90), "{m90}");
        let f = fit_moon(0.026, 4e-9);
        assert!(f.rms_after <= f.rms_before, "{f:?}");
        assert!(f.rms_after < 0.2, "{f:?}");
        // Fainter all the way to 180°.
        let m = |g: f64| f.linear_per_deg * g + f.quartic_per_deg4 * g.powi(4);
        assert!(
            (1..=180).all(|g| m(f64::from(g)) > m(f64::from(g - 1))),
            "{f:?}"
        );
    }
}
