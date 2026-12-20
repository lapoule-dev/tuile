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
        Some(other) => Err(format!("unknown command {other:?}: manifest, observe")),
        None => Err("a command: manifest, observe".into()),
    }
}
