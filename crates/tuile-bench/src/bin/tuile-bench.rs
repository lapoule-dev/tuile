// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's command line.
//!
//! ```text
//! tuile-bench scenario <scenario.toml> <out-dir> --terrain-url <layer.json URL> [--terrain-level N]
//! tuile-bench point <lon> <lat> <bearing-deg> <distance-m>
//! ```
//!
//! `scenario` composes the file into a tape that states its wall frame
//! period, every height above the ground read from the terrain at the URL,
//! with `flight.parquet` beside it (the flight as composed, a row a frame),
//! and writes both under `<out-dir>/scenarios/<name>/<digest>/` with the
//! scenario file as given.
//! `point` prints where a bearing and a distance from a place lead, as an
//! orbit's circle is laid, so that a path can end on it.

use std::process::ExitCode;

use tuile_bench::compose::{compose, offset};
use tuile_bench::scenario::Scenario;
use tuile_bench::terrain::TerrainGround;

/// The deepest terrain level read when none is asked for.
const DEFAULT_LEVEL: u32 = 12;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("scenario") => scenario(&args[1..]),
        Some("point") => point(&args[1..]),
        _ => Err(
            "usage: tuile-bench scenario <scenario.toml> <out-dir> --terrain-url <url> \
             [--terrain-level N]\n       tuile-bench point <lon> <lat> <bearing-deg> <distance-m>"
                .to_owned(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tuile-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn scenario(args: &[String]) -> Result<(), String> {
    let [file, out, ..] = args else {
        return Err("scenario takes a scenario file and a directory to write under".to_owned());
    };
    let url = option(args, "--terrain-url")
        .ok_or("--terrain-url is required: heights are resolved against a terrain")?;
    let level = option(args, "--terrain-level")
        .map(|l| l.parse::<u32>().map_err(|_| format!("--terrain-level {l}")))
        .transpose()?
        .unwrap_or(DEFAULT_LEVEL);
    let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let scenario = Scenario::parse(&text)?;
    let ground = TerrainGround::open(&url, level)?;
    let composed = compose(&scenario, &ground)?;
    let rows = tuile_bench::flight::rows(&composed, &ground)?;
    let dir = tuile_bench::write_scenario(
        &text,
        &scenario,
        &composed,
        &rows,
        std::path::Path::new(out),
    )?;
    println!(
        "{}: {} frames, {:.1} s at {} Hz",
        dir.display(),
        composed.frames.len(),
        composed.duration_s(),
        scenario.refresh_hz
    );
    for span in &composed.spans {
        println!(
            "  {:>6} from frame {:>6}, {:>6} frames",
            span.kind, span.first, span.frames
        );
    }
    Ok(())
}

fn point(args: &[String]) -> Result<(), String> {
    let numbers: Vec<f64> = args
        .iter()
        .map(|a| a.parse::<f64>().map_err(|_| format!("not a number: {a}")))
        .collect::<Result<_, _>>()?;
    let [lon, lat, bearing, distance] = numbers.as_slice() else {
        return Err("point takes <lon> <lat> <bearing-deg> <distance-m>".to_owned());
    };
    let (lon, lat) = offset((*lon, *lat), *bearing, *distance);
    println!("{lon:.7},{lat:.7}");
    Ok(())
}
