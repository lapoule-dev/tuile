// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The program's steps put together: derive, fit, write the candidate.

use std::path::Path;

use tuile_atmosphere::AtmosphereParams;

use crate::candidate::{self, Written};
use crate::derive::{self, Molecules, Ozone};
use crate::fetch::verified;
use crate::fit::{self, AerosolFit, Cost, MoonFit, SkyResiduals};
use crate::manifest::Manifest;
use crate::sky::{self, Convention};

/// The channels' wavelengths, µm: the file's.
pub const WAVELENGTHS: [f64; 3] = tuile_atmosphere::air_defaults::MEDIUM_CHANNEL_WAVELENGTHS_UM;

/// What follows without a fit.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Derived {
    pub molecules: Molecules,
    pub ozone: Ozone,
    pub rayleigh_depth_before: f64,
}

/// Derive the molecules and the ozone from the fetched files.
pub fn derive(cache: &Path) -> Result<Derived, String> {
    let m = Manifest::committed()?;
    // The standard atmosphere and Bodhaine's formulas are in the code
    // (their constants); their documents are read to hold the code to them
    // and must be the documents recorded.
    verified(
        cache,
        m.dataset("us-standard-atmosphere-1976")?,
        "19770009539.pdf",
    )?;
    verified(
        cache,
        m.dataset("bodhaine-1999")?,
        "rayleighOpticalDepth.pdf",
    )?;
    let table = verified(
        cache,
        m.dataset("ozone-cross-sections-serdyuchenko")?,
        "SerdyuchenkoGorshelev5digits_latest.dat",
    )?;
    let p = AtmosphereParams::default();
    Ok(Derived {
        molecules: derive::molecules(WAVELENGTHS),
        ozone: derive::ozone(&table, WAVELENGTHS, p.ozone_absorption[1])?,
        rayleigh_depth_before: p.rayleigh_depth(),
    })
}

/// The fit's report.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Report {
    pub derived: Derived,
    pub captures: usize,
    pub convention: Convention,
    pub one_evaluation: Cost,
    pub planned_evaluations: usize,
    pub residuals_before: Option<SkyResiduals>,
    pub residuals_derived: Option<SkyResiduals>,
    pub aerosols: Option<AerosolFit>,
    pub moon: MoonFit,
    pub written: Vec<Written>,
    /// The captures whose name starts with the `--fit-on` prefix are fitted;
    /// the rest are held out and only scored.
    pub held_out: Option<HeldOut>,
    /// The depths and anisotropies within 5 % of the best residual.
    pub valley: Option<Valley>,
    pub observed_before: Option<crate::observe::Observed>,
    pub observed_after: Option<crate::observe::Observed>,
}

/// The held-out part's residuals.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HeldOut {
    pub fitted_on: String,
    pub fitted_captures: usize,
    pub held_captures: usize,
    pub held_before: SkyResiduals,
    pub held_after: SkyResiduals,
}

/// How flat the minimum is.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Valley {
    pub depth: (f64, f64),
    pub anisotropy: (f64, f64),
    pub on_a_bound: bool,
}

fn valley(a: &AerosolFit, anisotropies: &[f64]) -> Valley {
    let best = a.residuals.rms;
    let near: Vec<&(f64, f64, f64)> = a.grid.iter().filter(|p| p.2 <= best * 1.05).collect();
    let lo =
        |f: fn(&(f64, f64, f64)) -> f64| near.iter().map(|p| f(p)).fold(f64::INFINITY, f64::min);
    let hi = |f: fn(&(f64, f64, f64)) -> f64| {
        near.iter().map(|p| f(p)).fold(f64::NEG_INFINITY, f64::max)
    };
    let on_a_bound = a.depth_550 <= DEPTHS[0]
        || a.depth_550 >= DEPTHS[DEPTHS.len() - 1]
        || (anisotropies.len() > 1
            && (a.anisotropy <= anisotropies[0]
                || a.anisotropy >= anisotropies[anisotropies.len() - 1]));
    Valley {
        depth: (lo(|p| p.0), hi(|p| p.0)),
        anisotropy: (lo(|p| p.1), hi(|p| p.1)),
        on_a_bound,
    }
}

const DEPTHS: [f64; 17] = [
    0.0, 0.025, 0.05, 0.075, 0.1, 0.125, 0.15, 0.175, 0.2, 0.225, 0.25, 0.275, 0.3, 0.325, 0.35,
    0.375, 0.4,
];
const ANISOTROPIES: [f64; 13] = [
    0.3, 0.35, 0.4, 0.45, 0.5, 0.55, 0.6, 0.65, 0.7, 0.75, 0.8, 0.85, 0.9,
];

/// The atmosphere the derivation gives, its aerosols' depth the default's.
fn derived_params(d: &Derived) -> AtmosphereParams {
    let p = AtmosphereParams::default();
    let mut q = p;
    q.rayleigh_scattering = d.molecules.scattering_per_m;
    q.rayleigh_scale_height = d.molecules.scale_height_m;
    q.ozone_absorption = d.ozone.absorption_per_m;
    q.with_aerosol_depth(p.aerosol_depth())
}

/// Fit, and write the candidate to `out`; with `measure_only`, time one
/// evaluation and say how many the fit would take, and stop.
pub fn fit(
    cache: &Path,
    captures_dir: &Path,
    threads: usize,
    measure_only: bool,
    out: Option<&Path>,
    fit_on: Option<&str>,
    fixed_anisotropy: Option<f64>,
) -> Result<Report, String> {
    let fixed = fixed_anisotropy.map(|g| [g]);
    let anisotropies: &[f64] = match &fixed {
        Some(g) => g,
        None => &ANISOTROPIES,
    };
    let derived = derive(cache)?;
    let captures = sky::read_captures(captures_dir, WAVELENGTHS)?;
    if captures.is_empty() {
        return Err(format!("{}: no capture", captures_dir.display()));
    }
    let convention = sky::azimuth_convention(&captures);
    let base = derived_params(&derived);
    let one_evaluation = fit::one_evaluation(base, &captures, &convention);
    let planned_evaluations = DEPTHS.len() * anisotropies.len() + 48 + 3;
    let committed = (
        tuile_atmosphere::air_defaults::MOON_PHASE_LAW_LINEAR_PER_DEG,
        tuile_atmosphere::air_defaults::MOON_PHASE_LAW_QUARTIC_PER_DEG4,
    );
    let moon = fit::fit_moon(committed.0, committed.1);
    let mut report = Report {
        derived,
        captures: captures.len(),
        convention,
        one_evaluation,
        planned_evaluations,
        residuals_before: None,
        residuals_derived: None,
        aerosols: None,
        moon,
        written: Vec::new(),
        held_out: None,
        valley: None,
        observed_before: None,
        observed_after: None,
    };
    if measure_only {
        return Ok(report);
    }
    if let Some(prefix) = fit_on {
        let (fitted, held): (Vec<_>, Vec<_>) = captures
            .iter()
            .cloned()
            .partition(|c| c.name.starts_with(prefix));
        if fitted.is_empty() || held.is_empty() {
            return Err(format!("--fit-on {prefix}: one side is empty"));
        }
        let a = fit::fit_aerosols(base, &fitted, &convention, &DEPTHS, anisotropies, threads);
        let after = fit::with_anisotropy(base, a.anisotropy).with_aerosol_depth(a.depth_550);
        report.held_out = Some(HeldOut {
            fitted_on: prefix.to_string(),
            fitted_captures: fitted.len(),
            held_captures: held.len(),
            held_before: fit::sky_residuals(AtmosphereParams::default(), &held, &convention),
            held_after: fit::sky_residuals(after, &held, &convention),
        });
        report.valley = Some(valley(&a, anisotropies));
        report.aerosols = Some(a);
        return Ok(report);
    }
    report.residuals_before = Some(fit::sky_residuals(
        AtmosphereParams::default(),
        &captures,
        &convention,
    ));
    report.residuals_derived = Some(fit::sky_residuals(base, &captures, &convention));
    let aerosols = fit::fit_aerosols(
        base,
        &captures,
        &convention,
        &DEPTHS,
        &ANISOTROPIES,
        threads,
    );
    let out = out.ok_or("no --out")?;
    report.written = write_candidate(&report.derived, &aerosols, &report.moon, cache, out)?;
    report.valley = Some(valley(&aerosols, anisotropies));
    let after =
        fit::with_anisotropy(base, aerosols.anisotropy).with_aerosol_depth(aerosols.depth_550);
    report.observed_before = Some(crate::observe::observe(AtmosphereParams::default()));
    report.observed_after = Some(crate::observe::observe(after));
    report.aerosols = Some(aerosols);
    Ok(report)
}

/// One value the candidate writes: where, what, from which datasets, and
/// why it rests on a weak source if it does.
struct Row<'a> {
    section: &'a str,
    key: &'a str,
    value: String,
    sources: Vec<&'a str>,
    weak: Option<&'a str>,
}

fn write_candidate(
    d: &Derived,
    a: &AerosolFit,
    moon: &MoonFit,
    cache: &Path,
    out: &Path,
) -> Result<Vec<Written>, String> {
    let _ = cache;
    let mut text = include_str!("../../tuile-atmosphere/air-defaults.toml").to_string();
    let turbidity = 1.0 + a.depth_550 / d.molecules.depth_550;
    let weak_aerosol = "the aerosols' reference (AERONET) is not fetched: fitted on the sky \
        measurements of 2014 alone, a cross-check source (two days, one site, the shape of the \
        sky only)";
    let weak_ozone = "the column is the committed one: the column climatology is not fetched; \
        only the channels' ratios are the cross-sections'";
    let rows: Vec<Row> = vec![
        Row {
            section: "medium.rayleigh",
            key: "scattering_per_m",
            value: candidate::array(&d.molecules.scattering_per_m),
            sources: vec!["us-standard-atmosphere-1976", "bodhaine-1999"],
            weak: None,
        },
        Row {
            section: "medium.rayleigh",
            key: "scale_height_m",
            value: format!("{:?}", d.molecules.scale_height_m),
            sources: vec!["us-standard-atmosphere-1976"],
            weak: None,
        },
        Row {
            section: "medium.ozone",
            key: "absorption_per_m",
            value: candidate::array(&d.ozone.absorption_per_m),
            sources: vec!["ozone-cross-sections-serdyuchenko"],
            weak: Some(weak_ozone),
        },
        Row {
            section: "medium.aerosol",
            key: "turbidity",
            value: format!("{turbidity:?}"),
            sources: vec!["sky-measurements-2014"],
            weak: Some(weak_aerosol),
        },
        Row {
            section: "medium.aerosol",
            key: "anisotropy",
            value: format!("{:?}", a.anisotropy),
            sources: vec!["sky-measurements-2014"],
            weak: Some(weak_aerosol),
        },
        Row {
            section: "moon",
            key: "phase_law",
            value: format!(
                "{{ linear_per_deg = {:?}, quartic_per_deg4 = {:?} }}",
                moon.linear_per_deg, moon.quartic_per_deg4
            ),
            sources: vec!["rolo-lunar-model"],
            weak: None,
        },
    ];
    let mut written = Vec::new();
    for Row {
        section,
        key,
        value,
        sources,
        weak,
    } in rows
    {
        let before = candidate::set(&mut text, section, key, &value)?;
        written.push(Written {
            key: format!("{section}.{key}"),
            before,
            after: value,
            sources: sources.iter().map(|s| s.to_string()).collect(),
            weak: weak.map(str::to_string),
        });
    }
    let m = Manifest::committed()?;
    let mut prov = String::from(
        "[provenance]\nwritten_by = \"fit\"\nprogram = \"tuile-air-calibration fit: a candidate, \
         not the defaults\"\n",
    );
    let mut ids: Vec<&str> = written
        .iter()
        .flat_map(|w| w.sources.iter().map(String::as_str))
        .collect();
    ids.sort();
    ids.dedup();
    prov.push_str("inputs = [\n");
    for id in &ids {
        let ds = m.dataset(id)?;
        for f in &ds.files {
            prov.push_str(&format!("  \"{id}/{} sha256:{}\",\n", f.name, f.sha256));
        }
    }
    prov.push_str("]\n\n[provenance.sources]\n");
    for w in &written {
        prov.push_str(&format!("\"{}\" = {:?}\n", w.key, w.sources));
    }
    prov.push_str("\n[provenance.weak]\n");
    for w in written.iter().filter(|w| w.weak.is_some()) {
        prov.push_str(&format!(
            "\"{}\" = {:?}\n",
            w.key,
            w.weak.as_deref().unwrap_or("")
        ));
    }
    prov.push('\n');
    candidate::set_provenance(&mut text, &prov)?;
    text = text.replace(
        "# This version is a transcription: nothing in it is fitted.",
        "# This version is a CANDIDATE written by the calibration program: see\n# [provenance] for what fed each value fitted, and which rest on a weak source.",
    );
    std::fs::write(out, text).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(written)
}

/// The pyranometer's mean over each capture, by capture name, from the
/// fetched series (`data__<date>__IRRADIANCE__<Y.M.D.H.M.S>.txt`: a value
/// in W/m² and a time a line).
pub fn irradiance(cache: &Path) -> Result<crate::hypothesis::Irradiance, String> {
    let m = Manifest::committed()?;
    let sky = m.dataset("sky-measurements-2014")?;
    let mut out = crate::hypothesis::Irradiance::new();
    for f in sky
        .files
        .iter()
        .filter(|f| f.name.contains("__IRRADIANCE__"))
    {
        let path = verified(cache, sky, &f.name)?;
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let values: Vec<f64> = text
            .lines()
            .filter_map(|l| l.split_whitespace().next()?.parse().ok())
            .filter(|v: &f64| v.is_finite())
            .collect();
        if values.is_empty() {
            continue;
        }
        // data__2013-05-27__IRRADIANCE__2013.05.27.09.30.00.txt
        let stem = f.name.trim_end_matches(".txt");
        let mut parts = stem.split("__");
        let (Some(_), Some(date), Some(_), Some(stamp)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let t: Vec<&str> = stamp.split('.').collect();
        if t.len() < 5 {
            continue;
        }
        let name = format!("{date}___{}.{}.00", t[3], t[4]);
        out.insert(name, values.iter().sum::<f64>() / values.len() as f64);
    }
    Ok(out)
}

/// Every hypothesis of the catalogue (or `only` of them) at each aureole
/// radius, fitted and judged; and the scanner's convention per day.
pub fn hypotheses(
    cache: &Path,
    captures_dir: &Path,
    aureoles: &[f64],
    only: Option<&[String]>,
    settings: crate::hypothesis::Settings,
    held_out: bool,
) -> Result<serde_json::Value, String> {
    let derived = derive(cache)?;
    let captures = sky::read_captures(captures_dir, WAVELENGTHS)?;
    let convention = sky::azimuth_convention(&captures);
    let per_day: Vec<(String, Convention)> = crate::hypothesis::days(&captures)
        .into_iter()
        .map(|d| {
            let c: Vec<sky::Capture> = captures
                .iter()
                .filter(|c| crate::hypothesis::day_of(&c.name) == d)
                .cloned()
                .collect();
            (d, sky::azimuth_convention(&c))
        })
        .collect();
    let irr = irradiance(cache)?;
    let data = crate::hypothesis::Data {
        captures: &captures,
        irradiance: &irr,
        sense: convention.sense,
        offset: convention.offset,
        base: derived_params(&derived),
    };
    let mut judged = Vec::new();
    for &a in aureoles {
        for h in crate::hypothesis::catalogue(a) {
            if only.is_some_and(|o| !o.contains(&h.name)) {
                continue;
            }
            let t = std::time::Instant::now();
            let j = crate::hypothesis::judge(&data, &h, settings, held_out)?;
            eprintln!(
                "{} at {a}°: objective {:.2}, BIC {:.2}, {} evaluations, {:.0} s",
                h.name,
                j.optimum.objective,
                j.bic,
                j.optimum.evaluations,
                t.elapsed().as_secs_f64()
            );
            judged.push(j);
        }
    }
    serde_json::to_value(serde_json::json!({
        "convention": convention,
        "convention_per_day": per_day,
        "irradiance": irr,
        "base": format!("{:?}", data.base),
        "judged": judged,
    }))
    .map_err(|e| e.to_string())
}
