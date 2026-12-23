// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One picture of the viewer's own frame, headless, with a document's aerial
//! lifts over the globe — and the same picture without them, to compare.
//!
//! ```text
//! cargo run --release -p tuile-wgpu-viewer --example aerialways_shot -- \
//!     --aerialways crates/tuile-aerialways/tests/fixtures/aiguille-du-midi.geojson \
//!     --scene valley.yaml \
//!     --lon 6.905 --lat 45.885 --altitude 3300 --heading 250 --pitch 12 \
//!     --at 2026-02-10T09:30:00Z --out videos/aerialways
//! ```
//!
//! Writes `<out>/without.png` and `<out>/with.png`. `--scene` names a scene
//! document whose `ground` and `imagery` the run draws (a terrain's
//! `layer.json` and an imagery template need no token); without it, the
//! host's own (`tuile_wgpu_viewer::Public`, its token read as the window
//! reads it, never printed). `--seconds` is how long the lifts are given
//! once the globe has settled, for the ground under them to refine.

use std::path::PathBuf;
use std::sync::Arc;

use tuile_atmosphere::clock::parse_rfc3339;
use tuile_viewer::control::{Action, Headless, Start, View};

struct Asked {
    view: View,
    aerialways: PathBuf,
    scene: Option<PathBuf>,
    at: f64,
    out: PathBuf,
    size: (u32, u32),
    seconds: f64,
}

fn read(args: &[String]) -> Result<Asked, String> {
    let mut flags = std::collections::BTreeMap::new();
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or_else(|| format!("{flag} needs a value"))?;
        flags.insert(flag.as_str(), value.as_str());
    }
    let number = |flag: &str, or: f64| -> Result<f64, String> {
        flags.get(flag).map_or(Ok(or), |v| {
            v.parse()
                .map_err(|_| format!("{flag} wants a number, got {v:?}"))
        })
    };
    Ok(Asked {
        view: View {
            lon: number("--lon", 6.905)?,
            lat: number("--lat", 45.885)?,
            altitude: number("--altitude", 3_300.0)?,
            heading: number("--heading", 250.0)?,
            pitch: number("--pitch", 12.0)?,
        },
        aerialways: PathBuf::from(
            flags
                .get("--aerialways")
                .ok_or("--aerialways names the document to draw")?,
        ),
        scene: flags.get("--scene").map(PathBuf::from),
        at: parse_rfc3339(flags.get("--at").copied().unwrap_or("2026-02-10T09:30:00Z"))?,
        out: PathBuf::from(
            flags
                .get("--out")
                .copied()
                .unwrap_or("videos/aerialways-shot"),
        ),
        size: (
            number("--width", 1600.0)? as u32,
            number("--height", 1000.0)? as u32,
        ),
        seconds: number("--seconds", 8.0)?,
    })
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "error,foyer_storage=off".into()),
        )
        .try_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let asked = read(&args).unwrap_or_else(|why| {
        eprintln!("{why}");
        std::process::exit(2);
    });
    if let Err(why) = run(&asked) {
        eprintln!("{why}");
        std::process::exit(1);
    }
}

fn shoot(
    asked: &Asked,
    aerialways: Option<tuile_aerialways::Aerialways>,
    name: &str,
) -> Result<(), String> {
    let dir = tempfile::Builder::new()
        .prefix("tuile-aerialways-shot-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let mut start = Start {
        view: asked.view,
        size: asked.size,
        scale: 1.0,
        lit_at: asked.at,
        aerialways,
        ..Start::new(
            Arc::new(tuile_wgpu_viewer::Public),
            dir.path().join("tiles"),
        )
    };
    if let Some(scene) = &asked.scene {
        start = start.scene(scene).map_err(|e| e.to_string())?;
        // The scene's ground and imagery; the eye and the instant asked.
        start.view = asked.view;
        start.lit_at = asked.at;
    }
    let mut run = Headless::start(start).map_err(|e| e.to_string())?;
    // Placed again once the ground under it is known: at the start the
    // floor is the coarsest relief's.
    run.settle(120.0);
    run.act(&Action::Go(asked.view));
    let settled = run.settle(120.0);
    let _ = run.wait_until(60.0, tuile_viewer::control::State::idle);
    run.run_for(asked.seconds);
    let (pixels, (w, h)) = run.picture(0).ok_or("the eye drew nothing")?;
    let path = asked.out.join(format!("{name}.png"));
    image::save_buffer(&path, pixels, w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    println!(
        "{}: settled {} in {:.1} s, {} black pixels",
        path.display(),
        settled.settled,
        settled.seconds,
        run.state().black(),
    );
    run.finish().map(|_| ())
}

fn run(asked: &Asked) -> Result<(), String> {
    std::fs::create_dir_all(&asked.out).map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(&asked.aerialways)
        .map_err(|e| format!("{}: {e}", asked.aerialways.display()))?;
    let document = tuile_aerialways::Aerialways::from_geojson(&text).map_err(|e| e.to_string())?;
    println!(
        "{}: {} lifts, {} features left out",
        asked.aerialways.display(),
        document.lines.len(),
        document.skipped
    );
    shoot(asked, None, "without")?;
    shoot(asked, Some(document), "with")
}
