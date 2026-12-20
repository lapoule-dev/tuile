// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The bake's memory is bounded by its parameter, not by its input.
//!
//! The bake runs as the command, in a child process, and the child's peak
//! resident size (`ps`, sampled) is read: the one number that includes
//! everything (caches, buffers, the allocator's slack, threads), as a counter
//! of the bake's own buffers cannot. A large synthetic GeoTIFF (tens of
//! megabytes on disk, several times that decoded) is baked under a small bound
//! and under a large one: the first stays within the bound plus the process's
//! fixed overhead, the second does not, so the measure tells them apart.

mod common;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::tiff_writer::{write, Compression, Geo, Layout, Pixels, Predictor};

/// The level-8 tiles of a block of 4 × 4: the input covers exactly them.
const LEVEL: u32 = 8;
const BLOCK: u64 = 4;

fn lonlat(x: f64, y: f64) -> (f64, f64) {
    let n = f64::from(1u32 << LEVEL);
    let lon = x / n * 360.0 - 180.0;
    let t = std::f64::consts::PI * (1.0 - 2.0 * y / n);
    (lon, t.sinh().atan().to_degrees())
}

/// Writes the input and the description; returns the decoded size of the
/// input in `f32` samples, bytes.
fn write_inputs(dir: &Path) -> u64 {
    let (x0, y0) = (128u64, 94u64);
    let (west, north) = lonlat(x0 as f64, y0 as f64);
    let (east, south) = lonlat((x0 + BLOCK) as f64, (y0 + BLOCK) as f64);
    // A DEM over a wide enough box for the terrain layer, small: this test is
    // about the imagery's input.
    let w = 4000u32;
    let pixel = (east - west) / f64::from(w);
    let rows = ((north - south) / pixel).ceil() as u32;
    let bytes: Vec<u8> = (0..rows)
        .flat_map(|r| {
            (0..w).flat_map(move |c| [(c / 12) as u8, (r / 12) as u8, ((c + r) / 24) as u8])
        })
        .collect();
    let geo = Geo::geographic(4326, (west, north), (pixel, pixel));
    write(
        &dir.join("ortho.tif"),
        w,
        rows,
        Pixels::Rgb8(&bytes),
        Compression::Deflate,
        Predictor::None,
        Layout::Strips { rows: 16 },
        &geo,
    );
    let values: Vec<f32> = vec![100.0; 100 * 100];
    let mut dem = Geo::geographic(4326, (-1.0, 47.0), (0.1, 0.1));
    dem.vertical = None;
    write(
        &dir.join("dem.tif"),
        100,
        100,
        Pixels::F32(&values),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &dem,
    );
    let bounds = (west + 0.001, south + 0.001, east - 0.001, north - 0.001);
    std::fs::write(
        dir.join("corridor.toml"),
        format!(
            r#"
name = "big"
[bounds]
west = {:?}
south = {:?}
east = {:?}
north = {:?}

[[layer]]
name = "terrain"
role = "terrain"
source = "plane"
licence = "none"
attribution = "test"
min_level = 5
max_level = 5
inputs = ["dem.tif"]
vertical = "ellipsoidal"
bounds = {{ west = 0.0, south = 43.0, east = 0.5, north = 43.5 }}

[[layer]]
name = "imagery"
role = "imagery"
source = "gradient"
licence = "none"
attribution = "test"
min_level = 7
max_level = {LEVEL}
inputs = ["ortho.tif"]
"#,
            bounds.0, bounds.1, bounds.2, bounds.3
        ),
    )
    .expect("description");
    u64::from(w) * u64::from(rows) * 3 * 4
}

/// The `tuile-bench` binary this test drives: where nextest says it is when
/// the test runs from a test archive, on a machine that did not build it, and
/// the path cargo fixed at compile time otherwise.
fn bench_binary() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_tuile-bench")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_tuile-bench")))
}

/// Runs the bake as the command; returns the largest resident size seen
/// while it ran (`ps`, every 10 ms: a sample, so a peak shorter than that can
/// slip between two), bytes, and what it printed.
fn bake(dir: &Path, out: &Path, memory: u64) -> (u64, String) {
    let mut child = Command::new(bench_binary())
        .args(["corridor"])
        .arg(dir.join("corridor.toml"))
        .arg(out)
        .args([
            "--jobs",
            "2",
            "--max-supersample",
            "2",
            "--memory-bytes",
            &memory.to_string(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("runs the command");
    let pid = child.id().to_string();
    let mut peak = 0u64;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        let rss = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid])
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<u64>()
                    .ok()
            });
        peak = peak.max(rss.unwrap_or(0) * 1024);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("read");
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("read");
    assert!(status.success(), "{stderr}");
    (peak, stdout)
}

/// The small bound first, then the companion.
#[test]
fn the_bakes_memory_follows_its_bound_and_not_its_input() {
    let work = tempfile::tempdir().expect("dir");
    let decoded = write_inputs(work.path());
    let on_disk = std::fs::metadata(work.path().join("ortho.tif"))
        .expect("meta")
        .len();
    let small = 24u64 << 20;
    let out = tempfile::tempdir().expect("out");
    let (peak_small, report) = bake(work.path(), out.path(), small);
    println!(
        "input: {} MiB on disk, {} MiB decoded as samples",
        on_disk >> 20,
        decoded >> 20
    );
    println!(
        "bound {} MiB: peak resident {} MiB",
        small >> 20,
        peak_small >> 20
    );
    println!("{report}");
    let cache_peak: u64 = report
        .lines()
        .filter(|l| l.starts_with("layer imagery"))
        .filter_map(|l| l.split("cache-peak ").nth(1))
        .filter_map(|v| v.split_whitespace().next())
        .filter_map(|v| v.parse::<u64>().ok())
        .sum();
    assert!(
        decoded > 3 * small,
        "the input ({} MiB) is well over the bound",
        decoded >> 20
    );
    assert!(
        cache_peak > 0 && cache_peak <= small,
        "caches held {cache_peak} of {small}"
    );
    // The process's fixed overhead (code, thread stacks, the allocator's
    // slack, the JPEG encoder's scratch, the spool's index) is what was
    // measured on the machine this was written on; the bound is exceeded by
    // no more than this.
    const OVERHEAD: u64 = 32 << 20;
    assert!(
        peak_small <= small + OVERHEAD,
        "peak {} MiB over the bound {} MiB + {} MiB of overhead",
        peak_small >> 20,
        small >> 20,
        OVERHEAD >> 20
    );

    // The companion: with room for the whole input, the same bake holds it,
    // so the measure does tell a bounded bake from an unbounded one.
    let again = tempfile::tempdir().expect("again");
    let (peak_big, _) = bake(work.path(), again.path(), 4 << 30);
    println!("bound 4096 MiB: peak resident {} MiB", peak_big >> 20);
    assert!(
        peak_big > peak_small + decoded / 3,
        "a bake with room holds more: {} MiB against {} MiB",
        peak_big >> 20,
        peak_small >> 20
    );
}
