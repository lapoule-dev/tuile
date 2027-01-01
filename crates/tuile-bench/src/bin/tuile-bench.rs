// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's command line.
//!
//! ```text
//! tuile-bench scenario <scenario.toml> <out-dir> --terrain-url <layer.json URL> [--terrain-level N]
//! tuile-bench corridor <description.toml> <out-dir> [--jobs N] [--memory-bytes N]
//!                      [--max-supersample N] [--jpeg-quality N]
//! tuile-bench mirror <description.toml> <out-dir> [--jobs N]
//! tuile-bench point <lon> <lat> <bearing-deg> <distance-m>
//! tuile-bench serve <corridor-dir> [--network <file>] [--scenario <scenario.toml>] [--seed N]
//!                   [--port N] [--max-staged-bytes N] [--log <file>]
//! ```
//!
//! `scenario` composes the file into a tape that states its wall frame
//! period, every height above the ground read from the terrain at the URL,
//! with the flight as composed in it (`/flight/segments`, and a
//! `/flight/frame` a frame), and writes it under
//! `<out-dir>/scenarios/<name>/<digest>/` with the scenario file as given.
//! `serve` stages the corridor in `<corridor-dir>` (`corridors/<name>/<digest>`)
//! in memory, verifying every archive's checksum, and serves it on 127.0.0.1
//! until stopped, printing the viewer's arguments. The network is the
//! `[network]` table of `--network`'s file, or of the `--scenario` file;
//! with neither it adds nothing. A `--scenario` is also checked against the
//! corridor (its name and digest). `--log` writes one JSON line per request.
//! `corridor` bakes the corridor the description states from the GeoTIFFs it
//! names (paths relative to the description) into
//! `<out-dir>/corridors/<name>/<digest>/`, within `--memory-bytes` (1 GiB when
//! not given) on `--jobs` workers (the machine's cores), and prints the
//! digest and what each layer made and cost.
//! `mirror` fills a corridor from the tile services its description names
//! ([`tuile_bench::mirror`]) and writes it the same way. A terrain layer of
//! the asset service reads its token from `CESIUM_ION_TOKEN`.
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
        Some("serve") => serve(&args[1..]),
        Some("corridor") => corridor(&args[1..]),
        Some("mirror") => mirror(&args[1..]),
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

fn number<T: std::str::FromStr>(args: &[String], name: &str) -> Result<Option<T>, String> {
    option(args, name)
        .map(|v| v.parse::<T>().map_err(|_| format!("{name} {v}")))
        .transpose()
}

fn corridor(args: &[String]) -> Result<(), String> {
    use tuile_raster_bake::bake::{bake, BakeOptions};

    let [description, out_dir, ..] = args else {
        return Err("corridor takes a description file and an output directory".to_owned());
    };
    let mut options = BakeOptions::default();
    if let Some(v) = number::<usize>(args, "--jobs")? {
        options.jobs = v;
    }
    if let Some(v) = number::<u64>(args, "--memory-bytes")? {
        options.memory_bytes = v;
    }
    if let Some(v) = number::<u32>(args, "--max-supersample")? {
        options.max_supersample = v;
    }
    if let Some(v) = number::<u8>(args, "--jpeg-quality")? {
        options.jpeg_quality = v;
    }
    let text = std::fs::read_to_string(description).map_err(|e| format!("{description}: {e}"))?;
    let base = std::path::Path::new(description)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let started = std::time::Instant::now();
    let report = bake(&text, base, std::path::Path::new(out_dir), &options)?;
    println!("corridor {}", report.digest);
    println!("directory {}", report.dir.display());
    for l in &report.layers {
        println!(
            "layer {} tiles {} bytes {} sha256 {} cache-peak {} chunks-decoded {}",
            l.name, l.tiles, l.archive_bytes, l.sha256, l.cache_peak_bytes, l.chunks_decoded
        );
    }
    println!(
        "memory-bound {} cache-limits {} seconds {:.1}",
        report.memory_bytes,
        report.cache_limit_bytes,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn mirror(args: &[String]) -> Result<(), String> {
    use tuile_cesium_ion::{ReqwestHttp, TOKEN_VARIABLE};

    let [description, out_dir, ..] = args else {
        return Err("mirror takes a description file and an output directory".to_owned());
    };
    let jobs = number::<usize>(args, "--jobs")?.unwrap_or(tuile_bench::mirror::DEFAULT_JOBS);
    let text = std::fs::read_to_string(description).map_err(|e| format!("{description}: {e}"))?;
    let token = std::env::var(TOKEN_VARIABLE).ok();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let report = runtime.block_on(tuile_bench::mirror::mirror(
        &text,
        std::path::Path::new(out_dir),
        std::sync::Arc::new(ReqwestHttp::default()),
        token,
        jobs,
    ))?;
    println!("corridor {}", report.digest);
    println!("directory {}", report.dir.display());
    for l in &report.layers {
        println!(
            "layer {} tiles {} bytes {} sha256 {}",
            l.name, l.tiles, l.archive_bytes, l.sha256
        );
    }
    Ok(())
}

fn serve(args: &[String]) -> Result<(), String> {
    use std::sync::Arc;
    use tuile_bench::corridor::{Corridor, StageOptions};
    use tuile_bench::network::Profile;
    use tuile_bench::server::{self, ChannelSink, Config};

    let [dir, ..] = args else {
        return Err("serve takes a corridor directory".to_owned());
    };
    let scenario_file = option(args, "--scenario");
    let scenario_text = scenario_file
        .as_ref()
        .map(|f| std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}")))
        .transpose()?;
    let network_text = match option(args, "--network") {
        Some(f) => Some(std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?),
        None => scenario_text.clone(),
    };
    let mut profile = match &network_text {
        Some(text) => Profile::parse(text)?,
        None => Profile::unshaped(0, 1 << 16),
    };
    if let Some(seed) = number::<u64>(args, "--seed")? {
        profile.seed = seed;
    }
    let options = StageOptions {
        max_staged_bytes: number(args, "--max-staged-bytes")?,
    };
    let port = number::<u16>(args, "--port")?.unwrap_or(0);
    let log = option(args, "--log");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let staging = std::time::Instant::now();
        let corridor = Corridor::open(std::path::Path::new(dir), options).await?;
        if let Some(text) = &scenario_text {
            corridor.check_scenario(&Scenario::parse(text)?)?;
        }
        eprintln!(
            "corridor {} {}: {} layers, {} bytes staged and verified in {:.1} s",
            corridor.spec.name,
            corridor.digest,
            corridor.layers().len(),
            corridor.staged_bytes(),
            staging.elapsed().as_secs_f64()
        );
        let (sink, mut records) = ChannelSink::new();
        let mut config = Config::new();
        config.port = port;
        let handle =
            server::spawn(Arc::new(corridor), profile.clone(), Arc::new(sink), config).await?;
        println!("network {} {}", profile.name, profile.digest());
        println!("{}", handle.viewer_arguments().join(" "));
        let mut out = match &log {
            Some(path) => Some(std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?),
            None => None,
        };
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                Some(record) = records.recv() => {
                    if let Some(file) = out.as_mut() {
                        use std::io::Write;
                        let line = serde_json::to_string(&record).map_err(|e| e.to_string())?;
                        writeln!(file, "{line}").map_err(|e| e.to_string())?;
                    }
                }
            }
        }
        let misses = handle.misses();
        eprintln!(
            "misses: incomplete {}, outside {}, unknown route {}",
            misses.incomplete.count, misses.outside.count, misses.unknown_route.count
        );
        handle.stop();
        Ok(())
    })
}
