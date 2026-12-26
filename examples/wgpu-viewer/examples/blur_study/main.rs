// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One view, headless, under a configuration file, as a window started with
//! `--config` draws it: the real picture, the unlit imagery, the imagery
//! levels worn, and each tile's levels written on it — to compare the same
//! pose across imagery compression, layers and substitution.
//!
//! ```text
//! cargo run --release -p tuile-wgpu-viewer --example blur_study -- \
//!     --config my.tuile --compression auto --layer aerial --fallback config \
//!     --lon 27.536 --lat 45.7639 --altitude 21000 --heading 200 --pitch 25 \
//!     --out videos/blur-study/auto
//! ```
//!
//! `--fallback config` keeps the file's substitution, `off` turns it off
//! (`tuile://fallback?show=off`). Writes `normal.png`, `unlit.png`,
//! `levels.png` and `labels.png` into `--out`, and prints the imagery held
//! by level and the levels drawn by role.

use std::path::PathBuf;
use std::sync::Arc;

use tuile_atmosphere::clock::parse_rfc3339;
use tuile_viewer::control::{compression_named, Action, Headless, Start, View};

fn flag<'a>(flags: &'a [String], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .position(|f| f == name)
        .and_then(|i| flags.get(i + 1))
        .map(String::as_str)
}

fn number(flags: &[String], name: &str, or: f64) -> f64 {
    flag(flags, name).map_or(or, |v| v.parse().expect(name))
}

fn save(run: &Headless, out: &std::path::Path, name: &str) {
    let (pixels, (w, h)) = run.picture(0).expect("the eye drew nothing");
    let path = out.join(format!("{name}.png"));
    image::save_buffer(&path, pixels, w, h, image::ExtendedColorType::Rgba8).expect("png");
    println!("{}: {} black pixels", path.display(), run.state().black());
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "error,foyer_storage=off".into()),
        )
        .try_init();
    let flags: Vec<String> = std::env::args().skip(1).collect();
    let view = View {
        lon: number(&flags, "--lon", 27.536),
        lat: number(&flags, "--lat", 45.7639),
        altitude: number(&flags, "--altitude", 21_000.0),
        heading: number(&flags, "--heading", 200.0),
        pitch: number(&flags, "--pitch", 25.0),
    };
    let out = PathBuf::from(flag(&flags, "--out").unwrap_or("videos/blur-study"));
    std::fs::create_dir_all(&out).expect("out");
    let compression =
        compression_named(flag(&flags, "--compression").unwrap_or("off")).expect("--compression");
    let store = PathBuf::from(flag(&flags, "--store").expect("--store"));
    let mut host: Arc<dyn tuile_viewer::ViewerHost> = Arc::new(tuile_wgpu_viewer::Public);
    if let Some(config) = flag(&flags, "--config") {
        host = tuile_viewer::control::configured(host, std::path::Path::new(config))
            .expect("--config");
    }
    let mut run = Headless::start(Start {
        view,
        size: (
            number(&flags, "--width", 1600.0) as u32,
            number(&flags, "--height", 1000.0) as u32,
        ),
        scale: 2.0,
        lit_at: parse_rfc3339(flag(&flags, "--at").unwrap_or("2026-11-20T11:00:00Z"))
            .expect("--at"),
        imagery_compression: compression,
        ..Start::new(host, store)
    })
    .expect("the headless view starts");
    if let Some(layer) = flag(&flags, "--layer") {
        run.act(&Action::Url(format!("tuile://imagery?name={layer}")));
    }
    run.settle(60.0);
    if flag(&flags, "--fallback") == Some("off") {
        run.act(&Action::Url("tuile://fallback?show=off".to_owned()));
    }
    if let Some(from) = flag(&flags, "--glide-from") {
        // Arrive by a glide from `from` metres up, as a person flies in:
        // the picture halfway, and the one at arrival.
        let high = View {
            altitude: from.parse().expect("--glide-from"),
            ..view
        };
        run.act(&Action::Go(high));
        run.settle(120.0);
        let _ = run.wait_until(60.0, tuile_viewer::control::State::idle);
        run.act(&Action::Glide(view, 4.0));
        run.run_for(2.0);
        save(&run, &out, "moving");
        run.run_for(2.2);
        save(&run, &out, "arrived");
    }
    run.act(&Action::Go(view));
    run.settle(180.0);
    let _ = run.wait_until(120.0, tuile_viewer::control::State::idle);
    run.run_for(number(&flags, "--seconds", 6.0));
    save(&run, &out, "normal");
    let m = tuile_core::metrics::metrics();
    println!("{}", m.by_level_line());
    for role in tuile_core::metrics::LayerRole::ALL {
        let rows: Vec<String> = m
            .layer
            .drawn(role)
            .occupied()
            .into_iter()
            .map(|(l, n)| format!("{l}:{n}"))
            .collect();
        println!("drawn {}: {}", role.label(), rows.join(" "));
    }
    println!(
        "reference level {}, fallback active {}",
        m.layer.reference_level.get(),
        m.layer.fallback_active.get()
    );
    for (name, url) in [
        ("unlit", "tuile://view?diagnostic=unlit"),
        ("levels", "tuile://view?diagnostic=levels"),
        ("lag", "tuile://view?diagnostic=lag"),
        ("cap", "tuile://view?diagnostic=cap"),
        ("labels", "tuile://view?diagnostic=normal&labels=on"),
    ] {
        run.act(&Action::Url(url.to_owned()));
        run.run_for(1.5);
        save(&run, &out, name);
    }
    let _ = run.finish();
}
