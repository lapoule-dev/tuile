// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Declared hypotheses about the 2013 sky scans, fitted by CMA-ES (the
//! `cmaes` crate) and compared.
//!
//! A hypothesis names which of the model's quantities are free, at which
//! scope (shared by every capture, or one value per day), within which
//! bounds and under which prior; the sun's aureole radius is a setting of
//! every run. The objective is −2 log-likelihood with each term's σ
//! profiled out: the sky's angular shape (log radiance, each capture's and
//! channel's mean removed) and, when the pyranometer's series is given,
//! the log global irradiance against the model's sun and sky in the green
//! (one scale per day removed), plus each prior's square.
//!
//! Every quantity left out of a hypothesis keeps the base atmosphere's
//! value; nothing is fixed by the program beyond what the hypothesis says.

use std::collections::BTreeMap;

use cmaes::{CMAESOptions, DVector};
use nalgebra::DMatrix;
use tuile_atmosphere::hillaire::LUT_RADIUS;
use tuile_atmosphere::{AtmosphereParams, LutAtmosphere};

use crate::sky::{direction, Capture};

/// A quantity a hypothesis may free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Knob {
    /// The aerosols' optical depth at 550 nm.
    Depth,
    /// Their phase function's anisotropy (Cornette–Shanks).
    Anisotropy,
    /// The ground's albedo under the scanner.
    Albedo,
    /// The scanner's azimuth offset against the inferred convention, degrees.
    AzimuthOffset,
    /// A factor on the molecules' scattering.
    RayleighScale,
    /// A factor on the ozone's absorption.
    OzoneScale,
}

/// One value for every capture, or one per day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Scope {
    Shared,
    PerDay,
}

/// A free quantity.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Free {
    pub knob: Knob,
    pub scope: Scope,
    pub lo: f64,
    pub hi: f64,
    pub start: f64,
    /// A Gaussian prior (mean, σ), if any.
    pub prior: Option<(f64, f64)>,
}

/// A hypothesis.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Hypothesis {
    pub name: String,
    pub what: String,
    pub free: Vec<Free>,
    pub aureole_deg: f64,
}

fn free(knob: Knob, scope: Scope) -> Free {
    let (lo, hi, start, prior) = match knob {
        Knob::Depth => (0.0, 0.6, 0.1, None),
        Knob::Anisotropy => (0.0, 0.95, 0.7, None),
        Knob::Albedo => (0.0, 0.6, 0.2, None),
        Knob::AzimuthOffset => (-20.0, 20.0, 0.0, None),
        Knob::RayleighScale => (0.9, 1.1, 1.0, Some((1.0, 0.02))),
        Knob::OzoneScale => (0.5, 1.5, 1.0, Some((1.0, 0.1))),
    };
    Free {
        knob,
        scope,
        lo,
        hi,
        start,
        prior,
    }
}

/// The hypotheses compared, at aureole radius `aureole_deg`.
pub fn catalogue(aureole_deg: f64) -> Vec<Hypothesis> {
    use Knob::*;
    use Scope::*;
    let h = |name: &str, what: &str, free: Vec<Free>| Hypothesis {
        name: name.into(),
        what: what.into(),
        free,
        aureole_deg,
    };
    vec![
        h(
            "H1",
            "one air for everything",
            vec![free(Depth, Shared), free(Anisotropy, Shared)],
        ),
        h(
            "H2",
            "depth per day, anisotropy shared",
            vec![free(Depth, PerDay), free(Anisotropy, Shared)],
        ),
        h(
            "H3",
            "depth and anisotropy per day",
            vec![free(Depth, PerDay), free(Anisotropy, PerDay)],
        ),
        h(
            "H5",
            "H3 and the ground's albedo, shared",
            vec![
                free(Depth, PerDay),
                free(Anisotropy, PerDay),
                free(Albedo, Shared),
            ],
        ),
        h(
            "H5d",
            "H3 and the ground's albedo per day",
            vec![
                free(Depth, PerDay),
                free(Anisotropy, PerDay),
                free(Albedo, PerDay),
            ],
        ),
        h(
            "H6",
            "H3 and the scanner's azimuth offset per day",
            vec![
                free(Depth, PerDay),
                free(Anisotropy, PerDay),
                free(AzimuthOffset, PerDay),
            ],
        ),
        h(
            "H7",
            "H6, the albedo shared, the molecules and ozone free under their derivations' priors",
            vec![
                free(Depth, PerDay),
                free(Anisotropy, PerDay),
                free(AzimuthOffset, PerDay),
                free(Albedo, Shared),
                free(RayleighScale, Shared),
                free(OzoneScale, Shared),
            ],
        ),
    ]
}

/// The pyranometer's mean over one capture, W/m², by capture name.
pub type Irradiance = BTreeMap<String, f64>;

/// What the objective reads.
pub struct Data<'a> {
    pub captures: &'a [Capture],
    pub irradiance: &'a Irradiance,
    /// The scanner's convention (sense, offset), from the data.
    pub sense: f64,
    pub offset: f64,
    pub base: AtmosphereParams,
}

/// A capture's day: its name's date.
pub fn day_of(name: &str) -> &str {
    name.split("___").next().unwrap_or(name)
}

/// The days, in order.
pub fn days(captures: &[Capture]) -> Vec<String> {
    let mut d: Vec<String> = captures
        .iter()
        .map(|c| day_of(&c.name).to_string())
        .collect();
    d.sort();
    d.dedup();
    d
}

/// One coordinate of the parameter vector.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Coordinate {
    pub knob: Knob,
    pub day: Option<String>,
    pub lo: f64,
    pub hi: f64,
    pub start: f64,
    pub prior: Option<(f64, f64)>,
}

/// The coordinates of `h` over `days`.
pub fn coordinates(h: &Hypothesis, days: &[String]) -> Vec<Coordinate> {
    let mut out = Vec::new();
    for f in &h.free {
        let c = |day: Option<String>| Coordinate {
            knob: f.knob,
            day,
            lo: f.lo,
            hi: f.hi,
            start: f.start,
            prior: f.prior,
        };
        match f.scope {
            Scope::Shared => out.push(c(None)),
            Scope::PerDay => out.extend(days.iter().map(|d| c(Some(d.clone())))),
        }
    }
    out
}

/// Unbounded → bounded, smooth and monotone.
fn to_value(z: f64, c: &Coordinate) -> f64 {
    c.lo + (c.hi - c.lo) * 0.5 * (1.0 + z.tanh())
}

fn to_z(v: f64, c: &Coordinate) -> f64 {
    let u = ((v - c.lo) / (c.hi - c.lo) * 2.0 - 1.0).clamp(-0.999_999, 0.999_999);
    u.atanh()
}

/// The value of `knob` for `day`, if a coordinate sets it.
fn value_for(coords: &[Coordinate], x: &[f64], knob: Knob, day: &str) -> Option<f64> {
    coords
        .iter()
        .zip(x)
        .find(|(c, _)| c.knob == knob && c.day.as_deref().is_none_or(|d| d == day))
        .map(|(_, v)| *v)
}

/// The atmosphere of `day` under values `x`.
fn air_of(data: &Data, coords: &[Coordinate], x: &[f64], day: &str) -> AtmosphereParams {
    let mut p = data.base;
    if let Some(s) = value_for(coords, x, Knob::RayleighScale, day) {
        p.rayleigh_scattering = p.rayleigh_scattering.map(|b| b * s);
    }
    if let Some(s) = value_for(coords, x, Knob::OzoneScale, day) {
        p.ozone_absorption = p.ozone_absorption.map(|b| b * s);
    }
    if let Some(g) = value_for(coords, x, Knob::Anisotropy, day) {
        p.mie_anisotropy = g;
    }
    if let Some(a) = value_for(coords, x, Knob::Albedo, day) {
        p.ground_albedo = a;
    }
    let depth = value_for(coords, x, Knob::Depth, day).unwrap_or(data.base.aerosol_depth());
    p.with_aerosol_depth(depth)
}

/// One kept direction's residual, for the maps: its scattering angle and
/// zenith angle (degrees) and its log residual per channel, the capture's
/// mean taken out.
#[derive(Debug, Clone, Copy)]
pub struct Point {
    pub scattering_deg: f64,
    pub zenith_deg: f64,
    pub residual: [f64; 3],
}

/// The sums of one day: shape residuals (per channel) and irradiance.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DaySums {
    pub shape_sq: [f64; 3],
    pub shape_n: usize,
    pub shape_worst: [f64; 3],
    pub irr_sq: f64,
    pub irr_n: usize,
    /// (scattering angle °, zenith angle °, residual per channel) of every
    /// kept direction, for the maps.
    #[serde(skip)]
    pub points: Vec<Point>,
}

/// One day's residuals under values `x`, over `captures` of that day.
pub fn day_sums(
    data: &Data,
    coords: &[Coordinate],
    x: &[f64],
    day: &str,
    keep: &dyn Fn(&Capture) -> bool,
    aureole_deg: f64,
    want_points: bool,
) -> DaySums {
    let air = LutAtmosphere::new(air_of(data, coords, x, day));
    day_sums_with(&air, data, coords, x, day, keep, aureole_deg, want_points)
}

/// [`day_sums`] with the day's tables already built.
#[allow(clippy::too_many_arguments)]
fn day_sums_with(
    air: &LutAtmosphere,
    data: &Data,
    coords: &[Coordinate],
    x: &[f64],
    day: &str,
    keep: &dyn Fn(&Capture) -> bool,
    aureole_deg: f64,
    want_points: bool,
) -> DaySums {
    let offset = data.offset + value_for(coords, x, Knob::AzimuthOffset, day).unwrap_or(0.0);
    let mut s = DaySums::default();
    let mut irr: Vec<f64> = Vec::new();
    for c in data
        .captures
        .iter()
        .filter(|c| day_of(&c.name) == day && keep(c))
    {
        let sun = direction(c.sun_azimuth, c.sun_elevation);
        let mut rows: Vec<(f64, f64, [f64; 3])> = Vec::new();
        for smp in &c.samples {
            let v = direction(offset + data.sense * smp.azimuth, smp.elevation);
            let cos = v.dot(sun);
            if cos >= aureole_deg.to_radians().cos() {
                continue;
            }
            let l = air.sky_radiance(0.0, v, sun);
            let r = [0, 1, 2].map(|k| smp.radiance[k].max(1e-9).ln() - l[k].max(1e-12).ln());
            rows.push((
                cos.clamp(-1.0, 1.0).acos().to_degrees(),
                90.0 - smp.elevation,
                r,
            ));
        }
        if rows.is_empty() {
            continue;
        }
        let n = rows.len() as f64;
        let mean = [0, 1, 2].map(|k| rows.iter().map(|r| r.2[k]).sum::<f64>() / n);
        for (sa, za, r) in rows {
            let d = [0, 1, 2].map(|k| r[k] - mean[k]);
            for (k, dk) in d.iter().enumerate() {
                s.shape_sq[k] += dk * dk;
                s.shape_worst[k] = s.shape_worst[k].max(dk.abs());
            }
            s.shape_n += 1;
            if want_points {
                s.points.push(Point {
                    scattering_deg: sa,
                    zenith_deg: za,
                    residual: d,
                });
            }
        }
        if let Some(&e) = data.irradiance.get(&c.name) {
            let mu = c.sun_elevation.to_radians().sin();
            let model = air.sunlight(LUT_RADIUS, mu)[1] * mu + air.level_irradiance(0.0, mu)[1];
            if e > 0.0 && model > 0.0 {
                irr.push(e.ln() - model.ln());
            }
        }
    }
    if !irr.is_empty() {
        let m = irr.iter().sum::<f64>() / irr.len() as f64;
        s.irr_sq = irr.iter().map(|r| (r - m).powi(2)).sum();
        s.irr_n = irr.len();
    }
    s
}

/// Every day's sums, the tables built once for each distinct air.
fn all_days(
    data: &Data,
    coords: &[Coordinate],
    x: &[f64],
    days: &[String],
    keep: &dyn Fn(&Capture) -> bool,
    aureole_deg: f64,
) -> Vec<DaySums> {
    let airs: Vec<AtmosphereParams> = days.iter().map(|d| air_of(data, coords, x, d)).collect();
    let mut built: Vec<(AtmosphereParams, LutAtmosphere)> = Vec::new();
    days.iter()
        .zip(&airs)
        .map(|(d, p)| {
            let i = match built.iter().position(|(q, _)| q == p) {
                Some(i) => i,
                None => {
                    built.push((*p, LutAtmosphere::new(*p)));
                    built.len() - 1
                }
            };
            day_sums_with(&built[i].1, data, coords, x, d, keep, aureole_deg, false)
        })
        .collect()
}

/// −2 log-likelihood (σ profiled) of summed days, plus the priors.
fn objective_of(sums: &[DaySums], coords: &[Coordinate], x: &[f64]) -> f64 {
    let sq: f64 = sums.iter().map(|s| s.shape_sq.iter().sum::<f64>()).sum();
    let n: usize = sums.iter().map(|s| 3 * s.shape_n).sum();
    let isq: f64 = sums.iter().map(|s| s.irr_sq).sum();
    let ni: usize = sums.iter().map(|s| s.irr_n).sum();
    let mut f = n as f64 * (sq / n.max(1) as f64).max(1e-300).ln();
    // One scale per day is removed from the irradiance: that many fewer
    // degrees of freedom.
    let dof = ni.saturating_sub(sums.iter().filter(|s| s.irr_n > 0).count());
    if dof > 0 {
        f += dof as f64 * (isq / dof as f64).max(1e-300).ln();
    }
    for (c, v) in coords.iter().zip(x) {
        if let Some((m, sd)) = c.prior {
            f += ((v - m) / sd).powi(2);
        }
    }
    f
}

/// Settings of one run.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Settings {
    pub seed: u64,
    pub max_evaluations: usize,
    pub threads: usize,
}

/// What one optimisation returned.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Optimum {
    pub values: Vec<f64>,
    pub objective: f64,
    pub evaluations: usize,
    pub generations: usize,
    pub reasons: Vec<String>,
    /// The best objective after each generation.
    pub history: Vec<f64>,
}

/// Minimise over `coords` (all free) the objective of `days` with
/// `keep`, starting from each coordinate's start.
pub fn optimise(
    data: &Data,
    coords: &[Coordinate],
    days: &[String],
    keep: &(dyn Fn(&Capture) -> bool + Sync),
    aureole_deg: f64,
    settings: Settings,
) -> Result<Optimum, String> {
    let eval = |z: &DVector<f64>| -> f64 {
        let x: Vec<f64> = z.iter().zip(coords).map(|(z, c)| to_value(*z, c)).collect();
        let sums = all_days(data, coords, &x, days, keep, aureole_deg);
        objective_of(&sums, coords, &x)
    };
    let start: Vec<f64> = coords.iter().map(|c| to_z(c.start, c)).collect();
    let mut cma = CMAESOptions::new(start, 0.5)
        .seed(settings.seed)
        .max_function_evals(settings.max_evaluations)
        .tol_fun(1e-3)
        .tol_x(1e-4)
        .build(eval)
        .map_err(|e| format!("cmaes: {e:?}"))?;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(settings.threads)
        .build()
        .map_err(|e| e.to_string())?;
    let mut history = Vec::new();
    let end = pool.install(|| loop {
        if let Some(t) = cma.next_parallel() {
            break t;
        }
        if let Some(b) = cma.overall_best_individual() {
            history.push(b.value);
        }
    });
    let best = end.overall_best.ok_or("cmaes: no best individual")?;
    Ok(Optimum {
        values: best
            .point
            .iter()
            .zip(coords)
            .map(|(z, c)| to_value(*z, c))
            .collect(),
        objective: best.value,
        evaluations: cma.function_evals(),
        generations: cma.generation(),
        reasons: end.reasons.iter().map(|r| format!("{r:?}")).collect(),
        history,
    })
}

/// The objective at natural values `x`.
fn objective_at(
    data: &Data,
    coords: &[Coordinate],
    days: &[String],
    keep: &(dyn Fn(&Capture) -> bool + Sync),
    aureole_deg: f64,
    x: &[f64],
) -> f64 {
    let sums = all_days(data, coords, x, days, keep, aureole_deg);
    objective_of(&sums, coords, x)
}

/// Each parameter's σ and the correlations, from a central-difference
/// Hessian of the objective (−2 log L) in natural units: cov = 2 H⁻¹.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Uncertainty {
    pub sigma: Vec<Option<f64>>,
    pub correlation: Vec<Vec<Option<f64>>>,
    pub singular: bool,
}

pub fn uncertainty(
    data: &Data,
    coords: &[Coordinate],
    days: &[String],
    keep: &(dyn Fn(&Capture) -> bool + Sync),
    aureole_deg: f64,
    x: &[f64],
    threads: usize,
) -> Uncertainty {
    let n = x.len();
    let step: Vec<f64> = coords.iter().map(|c| (c.hi - c.lo) * 0.01).collect();
    // Every point the central differences need, evaluated 'threads' at a
    // time.
    let mut points: Vec<(usize, usize, i32, i32)> = vec![(0, 0, 0, 0)];
    for i in 0..n {
        points.push((i, i, 1, 0));
        points.push((i, i, -1, 0));
        for j in (i + 1)..n {
            for (a, b) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
                points.push((i, j, a, b));
            }
        }
    }
    let at = |&(i, j, a, b): &(usize, usize, i32, i32)| -> f64 {
        let mut y = x.to_vec();
        y[i] += f64::from(a) * step[i];
        if i != j {
            y[j] += f64::from(b) * step[j];
        }
        objective_at(data, coords, days, keep, aureole_deg, &y)
    };
    let values: Vec<f64> = match rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
        Ok(pool) => pool.install(|| {
            use rayon::prelude::*;
            points.par_iter().map(at).collect()
        }),
        Err(_) => points.iter().map(at).collect(),
    };
    let get = |p: (usize, usize, i32, i32)| -> f64 {
        points
            .iter()
            .position(|q| *q == p)
            .map_or(f64::NAN, |k| values[k])
    };
    let f0 = values[0];
    let mut h = DMatrix::<f64>::zeros(n, n);
    for i in 0..n {
        h[(i, i)] = (get((i, i, 1, 0)) - 2.0 * f0 + get((i, i, -1, 0))) / (step[i] * step[i]);
        for j in (i + 1)..n {
            let v = (get((i, j, 1, 1)) - get((i, j, 1, -1)) - get((i, j, -1, 1))
                + get((i, j, -1, -1)))
                / (4.0 * step[i] * step[j]);
            h[(i, j)] = v;
            h[(j, i)] = v;
        }
    }
    match (h * 0.5).try_inverse() {
        Some(cov) if (0..n).all(|i| cov[(i, i)] > 0.0) => {
            let sigma: Vec<Option<f64>> = (0..n).map(|i| Some(cov[(i, i)].sqrt())).collect();
            let correlation = (0..n)
                .map(|i| {
                    (0..n)
                        .map(|j| Some(cov[(i, j)] / (cov[(i, i)] * cov[(j, j)]).sqrt()))
                        .collect()
                })
                .collect();
            Uncertainty {
                sigma,
                correlation,
                singular: false,
            }
        }
        _ => Uncertainty {
            sigma: vec![None; n],
            correlation: vec![vec![None; n]; n],
            singular: true,
        },
    }
}

/// One parameter as reported.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Reported {
    pub knob: Knob,
    pub day: Option<String>,
    /// The value, or nothing when the data do not identify it.
    pub value: Option<f64>,
    pub sigma: Option<f64>,
    pub range: (f64, f64),
    pub on_a_bound: bool,
    pub identified: bool,
}

/// Residual RMS figures.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Figures {
    pub shape_rms: f64,
    pub shape_rms_per_channel: [f64; 3],
    pub shape_worst_per_channel: [f64; 3],
    pub irradiance_rms: Option<f64>,
    pub per_day_shape_rms: Vec<(String, f64)>,
    pub directions: usize,
}

fn figures(sums: &[(String, DaySums)]) -> Figures {
    let n: usize = sums.iter().map(|s| s.1.shape_n).sum();
    let ch = [0, 1, 2]
        .map(|k| (sums.iter().map(|s| s.1.shape_sq[k]).sum::<f64>() / n.max(1) as f64).sqrt());
    let all = (sums
        .iter()
        .map(|s| s.1.shape_sq.iter().sum::<f64>())
        .sum::<f64>()
        / (3 * n.max(1)) as f64)
        .sqrt();
    let worst = [0, 1, 2].map(|k| sums.iter().fold(0.0f64, |w, s| w.max(s.1.shape_worst[k])));
    let ni: usize = sums.iter().map(|s| s.1.irr_n).sum();
    let isq: f64 = sums.iter().map(|s| s.1.irr_sq).sum();
    Figures {
        shape_rms: all,
        shape_rms_per_channel: ch,
        shape_worst_per_channel: worst,
        irradiance_rms: (ni > 0).then(|| (isq / ni as f64).sqrt()),
        per_day_shape_rms: sums
            .iter()
            .map(|(d, s)| {
                (
                    d.clone(),
                    (s.shape_sq.iter().sum::<f64>() / (3 * s.shape_n.max(1)) as f64).sqrt(),
                )
            })
            .collect(),
        directions: n,
    }
}

/// A residual map: mean residual per channel in bins of scattering angle
/// (10°) and of zenith angle (15°).
#[derive(Debug, Clone, serde::Serialize)]
pub struct Maps {
    pub by_scattering_angle: Vec<Bin>,
    pub by_zenith_angle: Vec<Bin>,
}

/// One bin of a map.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Bin {
    pub centre_deg: f64,
    pub directions: usize,
    pub mean_residual: [f64; 3],
}

fn maps(points: &[Point]) -> Maps {
    let bin = |key: &dyn Fn(&Point) -> f64, width: f64, count: usize| {
        (0..count)
            .map(|b| {
                let lo = b as f64 * width;
                let sel: Vec<&Point> = points
                    .iter()
                    .filter(|p| (lo..lo + width).contains(&key(p)))
                    .collect();
                let n = sel.len();
                let m = [0, 1, 2]
                    .map(|k| sel.iter().map(|p| p.residual[k]).sum::<f64>() / n.max(1) as f64);
                Bin {
                    centre_deg: lo + width / 2.0,
                    directions: n,
                    mean_residual: m,
                }
            })
            .collect()
    };
    Maps {
        by_scattering_angle: bin(&|p| p.scattering_deg, 10.0, 18),
        by_zenith_angle: bin(&|p| p.zenith_deg, 15.0, 6),
    }
}

/// One hypothesis, fitted and judged.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Judged {
    pub hypothesis: Hypothesis,
    pub settings: Settings,
    pub coordinates: Vec<Coordinate>,
    pub optimum: Optimum,
    pub parameters: Vec<Reported>,
    pub correlation: Vec<Vec<Option<f64>>>,
    pub k: usize,
    pub n: usize,
    pub bic: f64,
    pub fitted: Figures,
    /// Every third capture of each day held out, the rest fitted.
    pub held_captures: Option<Figures>,
    /// Shared values from one day, the other day's own values fitted on it
    /// alone, that day scored: (held day, its shape RMS).
    pub held_days: Vec<(String, f64)>,
    pub maps: Maps,
}

fn every_third(i: usize) -> bool {
    i % 3 == 1
}

/// Fit `h` and judge it.
pub fn judge(
    data: &Data,
    h: &Hypothesis,
    settings: Settings,
    held_out: bool,
) -> Result<Judged, String> {
    let days = days(data.captures);
    let coords = coordinates(h, &days);
    let all = |_: &Capture| true;
    let optimum = optimise(data, &coords, &days, &all, h.aureole_deg, settings)?;
    let x = optimum.values.clone();
    let unc = uncertainty(
        data,
        &coords,
        &days,
        &all,
        h.aureole_deg,
        &x,
        settings.threads,
    );
    let sums: Vec<(String, DaySums)> = days
        .iter()
        .map(|d| {
            (
                d.clone(),
                day_sums(data, &coords, &x, d, &all, h.aureole_deg, true),
            )
        })
        .collect();
    let points: Vec<Point> = sums.iter().flat_map(|s| s.1.points.clone()).collect();
    let n: usize = sums.iter().map(|s| 3 * s.1.shape_n + s.1.irr_n).sum();
    let parameters = coords
        .iter()
        .zip(&x)
        .zip(&unc.sigma)
        .map(|((c, v), s)| {
            let width = c.hi - c.lo;
            let on_a_bound = (v - c.lo).abs() < 0.01 * width || (c.hi - v).abs() < 0.01 * width;
            let identified = s.is_some_and(|s| s < width / 4.0);
            Reported {
                knob: c.knob,
                day: c.day.clone(),
                value: identified.then_some(*v),
                sigma: *s,
                range: (c.lo, c.hi),
                on_a_bound,
                identified,
            }
        })
        .collect();
    let mut judged = Judged {
        hypothesis: h.clone(),
        settings,
        coordinates: coords.clone(),
        k: coords.len(),
        n,
        bic: optimum.objective + coords.len() as f64 * (n as f64).ln(),
        optimum,
        parameters,
        correlation: unc.correlation,
        fitted: figures(&sums),
        held_captures: None,
        held_days: Vec::new(),
        maps: maps(&points),
    };
    if held_out {
        // Leave captures out.
        let index: BTreeMap<String, usize> = {
            let mut per_day: BTreeMap<String, usize> = BTreeMap::new();
            data.captures
                .iter()
                .map(|c| {
                    let k = per_day.entry(day_of(&c.name).to_string()).or_default();
                    *k += 1;
                    (c.name.clone(), *k - 1)
                })
                .collect()
        };
        let train = |c: &Capture| !every_third(index[&c.name]);
        let test = |c: &Capture| every_third(index[&c.name]);
        let o = optimise(data, &coords, &days, &train, h.aureole_deg, settings)?;
        let s: Vec<(String, DaySums)> = days
            .iter()
            .map(|d| {
                (
                    d.clone(),
                    day_sums(data, &coords, &o.values, d, &test, h.aureole_deg, false),
                )
            })
            .collect();
        judged.held_captures = Some(figures(&s));
        // Leave one day out.
        for (fit_day, held_day) in [(0usize, 1usize), (1, 0)] {
            if days.len() < 2 {
                break;
            }
            let fd = vec![days[fit_day].clone()];
            let o = optimise(data, &coords, &fd, &all, h.aureole_deg, settings)?;
            // The held day's own coordinates, freed; the shared ones held at
            // the first day's.
            let own: Vec<usize> = coords
                .iter()
                .enumerate()
                .filter(|(_, c)| c.day.as_deref() == Some(days[held_day].as_str()))
                .map(|(i, _)| i)
                .collect();
            let mut x = o.values.clone();
            if !own.is_empty() {
                let sub: Vec<Coordinate> = own.iter().map(|&i| coords[i].clone()).collect();
                let hd = vec![days[held_day].clone()];
                let base_x = x.clone();
                let own_c = own.clone();
                let coords_all = coords.clone();
                let sub_eval = move |y: &[f64]| -> Vec<f64> {
                    let mut z = base_x.clone();
                    for (k, &i) in own_c.iter().enumerate() {
                        z[i] = y[k];
                    }
                    z
                };
                let sub_settings = Settings {
                    max_evaluations: settings.max_evaluations / 2,
                    ..settings
                };
                let sub_opt = optimise_sub(
                    data,
                    &coords_all,
                    &sub,
                    &hd,
                    h.aureole_deg,
                    sub_settings,
                    &sub_eval,
                )?;
                x = sub_eval(&sub_opt);
            }
            let s = day_sums(
                data,
                &coords,
                &x,
                &days[held_day],
                &all,
                h.aureole_deg,
                false,
            );
            judged.held_days.push((
                days[held_day].clone(),
                (s.shape_sq.iter().sum::<f64>() / (3 * s.shape_n.max(1)) as f64).sqrt(),
            ));
        }
    }
    Ok(judged)
}

/// Minimise over a subset `sub` of the coordinates, the rest held by
/// `fill`.
fn optimise_sub(
    data: &Data,
    coords: &[Coordinate],
    sub: &[Coordinate],
    days: &[String],
    aureole_deg: f64,
    settings: Settings,
    fill: &(dyn Fn(&[f64]) -> Vec<f64> + Sync),
) -> Result<Vec<f64>, String> {
    let all = |_: &Capture| true;
    let eval = |z: &DVector<f64>| -> f64 {
        let y: Vec<f64> = z.iter().zip(sub).map(|(z, c)| to_value(*z, c)).collect();
        let x = fill(&y);
        objective_at(data, coords, days, &all, aureole_deg, &x)
    };
    let start: Vec<f64> = sub.iter().map(|c| to_z(c.start, c)).collect();
    let mut cma = CMAESOptions::new(start, 0.5)
        .seed(settings.seed)
        .max_function_evals(settings.max_evaluations)
        .tol_fun(1e-3)
        .tol_x(1e-4)
        .build(eval)
        .map_err(|e| format!("cmaes: {e:?}"))?;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(settings.threads)
        .build()
        .map_err(|e| e.to_string())?;
    let end = pool.install(|| cma.run_parallel());
    let best = end.overall_best.ok_or("cmaes: no best individual")?;
    Ok(best
        .point
        .iter()
        .zip(sub)
        .map(|(z, c)| to_value(*z, c))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transform_holds_the_bounds_and_inverts() {
        let c = Coordinate {
            knob: Knob::Depth,
            day: None,
            lo: 0.0,
            hi: 0.6,
            start: 0.1,
            prior: None,
        };
        for v in [0.01, 0.1, 0.3, 0.59] {
            assert!((to_value(to_z(v, &c), &c) - v).abs() < 1e-9);
        }
        assert!(to_value(50.0, &c) <= 0.6 && to_value(-50.0, &c) >= 0.0);
    }

    #[test]
    fn per_day_coordinates_are_one_a_day() {
        let h = &catalogue(8.0)[1];
        let days = vec!["a".to_string(), "b".to_string()];
        let c = coordinates(h, &days);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].day.as_deref(), Some("a"));
        assert_eq!(c[2].day, None);
        let x = [0.1, 0.2, 0.7];
        assert_eq!(value_for(&c, &x, Knob::Depth, "b"), Some(0.2));
        assert_eq!(value_for(&c, &x, Knob::Anisotropy, "b"), Some(0.7));
        assert_eq!(value_for(&c, &x, Knob::Albedo, "b"), None);
    }

    #[test]
    fn cmaes_finds_a_known_minimum_within_bounds() {
        // The crate, driven as the fit drives it, on a bounded quadratic.
        let c = |lo: f64, hi: f64| Coordinate {
            knob: Knob::Depth,
            day: None,
            lo,
            hi,
            start: (lo + hi) / 2.0,
            prior: None,
        };
        let coords = [c(0.0, 1.0), c(-5.0, 5.0)];
        let f = |z: &DVector<f64>| {
            let x: Vec<f64> = z
                .iter()
                .zip(&coords)
                .map(|(z, c)| to_value(*z, c))
                .collect();
            (x[0] - 0.3).powi(2) + (x[1] + 2.0).powi(2)
        };
        let start: Vec<f64> = coords.iter().map(|c| to_z(c.start, c)).collect();
        let mut cma = CMAESOptions::new(start, 0.5)
            .seed(7)
            .max_function_evals(2000)
            .build(f)
            .unwrap_or_else(|e| panic!("{e:?}"));
        let end = cma.run();
        let best = end.overall_best.unwrap_or_else(|| panic!("no best"));
        let x: Vec<f64> = best
            .point
            .iter()
            .zip(&coords)
            .map(|(z, c)| to_value(*z, c))
            .collect();
        assert!(
            (x[0] - 0.3).abs() < 1e-3 && (x[1] + 2.0).abs() < 1e-3,
            "{x:?}"
        );
    }
}
