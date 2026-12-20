// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `tuile-air-calibration`: every command prints a JSON summary on stdout
//! and exits non-zero on a refusal.
//!
//! - `manifest`: the datasets, their licences and verdicts, and which may
//!   feed the committed defaults today;
//! - `observe [--turbidity T]`: the observables of the default atmosphere,
//!   or of the default at another turbidity, by the engine's own model.
//!
//! Fetching and fitting wait on the owner's agreement to the datasets: they
//! are not here yet.

use std::process::ExitCode;

use tuile_air_calibration::manifest::Manifest;
use tuile_air_calibration::observe::observe;
use tuile_atmosphere::AtmosphereParams;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(why) => {
            println!("{}", serde_json::json!({ "refused": why }));
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let json = |v: serde_json::Value| serde_json::to_string_pretty(&v).map_err(|e| e.to_string());
    match args.first().map(String::as_str) {
        Some("manifest") => {
            let m = Manifest::committed()?;
            let rows: Vec<serde_json::Value> = m
                .datasets
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "id": d.id,
                        "verdict": d.verdict,
                        "effective": d.effective(),
                        "owner": d.owner,
                        "account": d.account,
                        "approved": d.approved,
                        "may_feed_the_defaults": d.may_feed_the_defaults(),
                        "may_enter_the_repository": d.may_enter_the_repository(),
                        "may_enter_ci": d.may_enter_ci(),
                        "terms_read": d.terms_read,
                        "licence": d.licence,
                        "urls": d.urls,
                    })
                })
                .collect();
            json(serde_json::json!({ "schema": m.schema, "datasets": rows }))
        }
        Some("observe") => {
            let params = match args.get(1).map(String::as_str) {
                None => AtmosphereParams::default(),
                Some("--turbidity") => {
                    let t: f64 = args
                        .get(2)
                        .and_then(|t| t.parse().ok())
                        .filter(|t: &f64| t.is_finite() && *t >= 1.0)
                        .ok_or("--turbidity takes a number of at least 1")?;
                    AtmosphereParams::default().with_turbidity(t)
                }
                Some(other) => return Err(format!("observe: unknown argument {other:?}")),
            };
            serde_json::to_string_pretty(&observe(params)).map_err(|e| e.to_string())
        }
        Some("fetch") => {
            let cache =
                flag(args, "--cache").ok_or("fetch --cache <dir outside the repository>")?;
            let cache = tuile_air_calibration::fetch::check_cache(std::path::Path::new(&cache))?;
            let only = flag(args, "--only");
            let m = Manifest::committed()?;
            let mut out = Vec::new();
            for d in m
                .datasets
                .iter()
                .filter(|d| d.fetch_agreed && !d.files.is_empty())
            {
                if only.as_deref().is_some_and(|o| o != d.id) {
                    continue;
                }
                out.extend(tuile_air_calibration::fetch::fetch(&cache, d)?);
            }
            if let Some(o) = &only {
                if !m.datasets.iter().any(|d| &d.id == o && d.fetch_agreed) {
                    return Err(format!("{o}: the owner has not agreed to fetch it"));
                }
            }
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
        }
        Some("unpack") => {
            let cache = flag(args, "--cache").ok_or("unpack --cache <dir> --into <new dir>")?;
            let cache = tuile_air_calibration::fetch::check_cache(std::path::Path::new(&cache))?;
            let into = flag(args, "--into").ok_or("unpack --into <new dir>")?;
            let into = tuile_air_calibration::fetch::check_cache(std::path::Path::new(&into))?;
            if std::fs::read_dir(&into)
                .map_err(|e| e.to_string())?
                .next()
                .is_some()
            {
                return Err(format!("{}: not empty", into.display()));
            }
            let m = Manifest::committed()?;
            let sky = m.dataset("sky-measurements-2014")?;
            let mut n = 0;
            for f in sky.files.iter().filter(|f| f.name.ends_with(".7z")) {
                let path = tuile_air_calibration::fetch::verified(&cache, sky, &f.name)?;
                let ok = std::process::Command::new("bsdtar")
                    .arg("-xf")
                    .arg(&path)
                    .arg("-C")
                    .arg(&into)
                    .status()
                    .map_err(|e| format!("bsdtar: {e}"))?
                    .success();
                if !ok {
                    return Err(format!("bsdtar failed on {}", f.name));
                }
                n += 1;
            }
            json(serde_json::json!({ "unpacked": n, "into": into }))
        }
        Some("derive") => {
            let cache = flag(args, "--cache").ok_or("derive --cache <dir>")?;
            let cache = tuile_air_calibration::fetch::check_cache(std::path::Path::new(&cache))?;
            serde_json::to_string_pretty(&tuile_air_calibration::program::derive(&cache)?)
                .map_err(|e| e.to_string())
        }
        Some("fit") => {
            let cache =
                flag(args, "--cache").ok_or("fit --cache <dir> --captures <dir> --out <file>")?;
            let cache = tuile_air_calibration::fetch::check_cache(std::path::Path::new(&cache))?;
            let captures = flag(args, "--captures").ok_or("fit --captures <dir>")?;
            let threads: usize = flag(args, "--threads")
                .map(|t| t.parse().map_err(|_| "--threads takes a count"))
                .transpose()?
                .unwrap_or(4)
                .clamp(1, 8);
            let measure_only = args.iter().any(|a| a == "--measure");
            let out = flag(args, "--out");
            if !measure_only && out.is_none() && flag(args, "--fit-on").is_none() {
                return Err("fit --out <candidate file outside the repository>".into());
            }
            let report = tuile_air_calibration::program::fit(
                &cache,
                std::path::Path::new(&captures),
                threads,
                measure_only,
                out.as_deref().map(std::path::Path::new),
                flag(args, "--fit-on").as_deref(),
                flag(args, "--anisotropy")
                    .map(|g| {
                        g.parse::<f64>()
                            .ok()
                            .filter(|g| (0.0..0.99).contains(g))
                            .ok_or("--anisotropy takes a number in [0, 0.99)")
                    })
                    .transpose()?,
            )?;
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
        }
        Some("veil") => {
            if args.iter().any(|a| a == "--ridges") {
                tuile_air_calibration::veil_fit::ridges();
            } else {
                tuile_air_calibration::veil_fit::fit();
            }
            Ok(String::new())
        }
        Some("hypotheses") => {
            let cache = flag(args, "--cache").ok_or("hypotheses --cache <dir> --captures <dir>")?;
            let cache = tuile_air_calibration::fetch::check_cache(std::path::Path::new(&cache))?;
            let captures = flag(args, "--captures").ok_or("hypotheses --captures <dir>")?;
            let aureoles: Vec<f64> = flag(args, "--aureole")
                .unwrap_or_else(|| "8".into())
                .split(',')
                .map(|a| {
                    a.parse()
                        .map_err(|_| "--aureole takes degrees, comma-separated")
                })
                .collect::<Result<_, _>>()?;
            let only: Option<Vec<String>> =
                flag(args, "--only").map(|o| o.split(',').map(str::to_string).collect());
            let number = |name: &str, default: u64| -> Result<u64, String> {
                flag(args, name)
                    .map(|v| v.parse().map_err(|_| format!("{name} takes a number")))
                    .transpose()
                    .map(|v| v.unwrap_or(default))
            };
            let settings = tuile_air_calibration::hypothesis::Settings {
                seed: number("--seed", 20261220)?,
                max_evaluations: number("--evaluations", 300)? as usize,
                threads: (number("--threads", 4)? as usize).clamp(1, 4),
            };
            let report = tuile_air_calibration::program::hypotheses(
                &cache,
                std::path::Path::new(&captures),
                &aureoles,
                only.as_deref(),
                settings,
                !args.iter().any(|a| a == "--no-held-out"),
            )?;
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
        }
        Some(other) => Err(format!(
            "unknown command {other:?}: manifest, observe, fetch, unpack, derive, fit, hypotheses, veil"
        )),
        None => Err("a command: manifest, observe".into()),
    }
}

/// The value after `name` in `args`.
fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}
