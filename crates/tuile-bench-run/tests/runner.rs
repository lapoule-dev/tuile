// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The runner, whole (`docs/23-flight-bench.md`, L9): a synthetic corridor
//! and a scenario composed over it, built here, flown into a store that is a
//! directory. Nothing is downloaded and nothing is a real source.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tuile_bench::scenario::Scenario;
use tuile_bench_run::check::{ANOMALIES_TOPIC, SUMMARY as CHECK_SUMMARY};
use tuile_bench_run::runner::{self, Engine, RunOptions, MANIFEST, REQUESTS_TOPIC};
use tuile_bench_run::video::VIDEO_TOPIC;
use tuile_bench_run::{session, Encoder};
use tuile_raster_bake::corridor::{digest_of, write_archive, Bounds, Layer, Role, Tiles};
use tuile_terrain::{GeoRect, HeightfieldSource, Heights, TileCoord};

const BOUNDS: Bounds = Bounds {
    west: 0.0,
    south: 43.0,
    east: 2.0,
    north: 45.0,
};

const GLOBE: Bounds = Bounds {
    west: -180.0,
    south: -85.0,
    east: 180.0,
    north: 85.0,
};

/// The ground's height over the corridor, metres.
const GROUND_M: f64 = 300.0;

struct Level;

impl Heights for Level {
    fn height(&self, _lon_deg: f64, _lat_deg: f64) -> f64 {
        GROUND_M
    }
    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(BOUNDS.west, BOUNDS.south, BOUNDS.east, BOUNDS.north)
    }
}

const TERRAIN_MAX: u32 = 6;

fn jpeg(z: u32, x: u64, y: u64) -> Vec<u8> {
    let rgb = [
        (40 + z * 20) as u8,
        (x % 200) as u8 + 30,
        (y % 200) as u8 + 30,
    ];
    let pixels: Vec<u8> = (0..32 * 32).flat_map(|_| rgb).collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode(&pixels, 32, 32, image::ExtendedColorType::Rgb8)
        .expect("a JPEG");
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A corridor of one terrain layer and two imagery layers (fine over the
/// corridor, coarse over the globe) under `root/corridors/<name>/<digest>`.
fn corridor(root: &Path) -> (PathBuf, String, String) {
    let name = "runner-corridor";
    let staging = root.join("staging");
    std::fs::create_dir_all(&staging).expect("staging");
    let source = HeightfieldSource::new(Level, TERRAIN_MAX);
    let terrain: Vec<TileCoord> = source.tiles().collect();
    let mut text = format!(
        "name = {name:?}\n\n[bounds]\nwest = {:?}\nsouth = {:?}\neast = {:?}\nnorth = {:?}\n",
        BOUNDS.west, BOUNDS.south, BOUNDS.east, BOUNDS.north
    );
    let plans: [(&str, Role, u32, u32, Option<Bounds>); 3] = [
        ("terrain", Role::Terrain, 0, TERRAIN_MAX, None),
        ("imagery-fine", Role::Imagery, 6, 9, None),
        ("imagery-globe", Role::Imagery, 0, 5, Some(GLOBE)),
    ];
    for (stem, role, min, max, bounds) in plans {
        let layer = Layer {
            name: stem.to_owned(),
            role,
            source: String::new(),
            licence: String::new(),
            attribution: String::new(),
            min_level: min,
            max_level: max,
            bounds: bounds.unwrap_or(BOUNDS),
            tiles: Tiles::Archive {
                file: format!("{stem}.pmtiles"),
                sha256: String::new(),
            },
        };
        let mut held = Vec::new();
        match role {
            Role::Terrain => {
                for c in &terrain {
                    if layer.declares(c.level, c.x, c.y) {
                        held.push(((c.level, c.x, c.y), source.tile(*c).expect("a tile")));
                    }
                }
            }
            Role::Imagery => {
                for z in min..=max {
                    for x in 0..(1u64 << z) {
                        for y in 0..(1u64 << z) {
                            if layer.declares(z, x, y) {
                                held.push(((z, x, y), jpeg(z, x, y)));
                            }
                        }
                    }
                }
            }
        }
        let path = staging.join(layer.tiles.archive().unwrap_or_default());
        write_archive(&path, role, stem, held).expect("an archive");
        let sha = hex(&Sha256::digest(std::fs::read(&path).expect("archive")));
        text.push_str(&format!(
            "\n[[layer]]\nrole = {:?}\nsource = \"synthetic\"\nlicence = \"none\"\n\
             attribution = \"synthetic data\"\nmin_level = {min}\nmax_level = {max}\n",
            role.route()
        ));
        if let Some(b) = bounds {
            text.push_str(&format!(
                "bounds = {{ west = {:?}, south = {:?}, east = {:?}, north = {:?} }}\n",
                b.west, b.south, b.east, b.north
            ));
        }
        text.push_str(&format!(
            "archive = {:?}\nsha256 = {sha:?}\n",
            layer.tiles.archive().unwrap_or_default()
        ));
    }
    let digest = digest_of(text.as_bytes());
    let dir = root.join("corridors").join(name).join(&digest);
    std::fs::create_dir_all(&dir).expect("corridor dir");
    for (stem, ..) in plans {
        let file = format!("{stem}.pmtiles");
        std::fs::rename(staging.join(&file), dir.join(&file)).expect("move");
    }
    std::fs::write(dir.join("corridor.toml"), &text).expect("corridor.toml");
    (dir, name.to_owned(), digest)
}

/// A scenario over the corridor: a second's hold, then a few seconds low
/// over the ground, composed into its tape under `root/scenarios/`.
fn scenario(root: &Path, corridor: &str, digest: &str) -> PathBuf {
    let text = format!(
        r#"[scenario]
name = "runner-test"
corridor = "{corridor}"
corridor_digest = "{digest}"
viewport = [160, 100]
refresh_hz = 30
pace = "wall"
scene_instant_utc = "2026-06-21T10:00:00Z"
repetitions = 1

[network]
profile = "loopback"
seed = 1
concurrency = 16

[follow]
lead_s = 1.0
smooth_s = 0.5
clearance_m = 30

[[segment]]
kind = "hold"
seconds = 1

[[segment]]
kind = "path"
waypoints = [
  "1.0,44.0,agl=150:90,-10:20",
  "1.001,44.0,agl=150:90,-10:0",
]
"#
    );
    let parsed = Scenario::parse(&text).expect("a valid scenario");
    let ground = |_: f64, _: f64| Some(GROUND_M);
    let composed = tuile_bench::compose::compose(&parsed, &ground).expect("composes");
    let rows = tuile_bench::flight::rows(&composed, &ground).expect("rows");
    tuile_bench::write_scenario(&text, &parsed, &composed, &rows, root).expect("written")
}

fn engine() -> Engine {
    Engine {
        version: "v0.19.0-3615d44c0a1b".to_owned(),
        commit: "3615d44c0a1b5c9e0f1d2a3b4c5d6e7f80910111".to_owned(),
        image: None,
    }
}

fn options(root: &Path, scenario_dir: PathBuf, corridor_dir: PathBuf) -> RunOptions {
    RunOptions {
        scenario_dir,
        corridor_dir,
        store: root.join("store"),
        work: root.join("work"),
        engine: engine(),
        repetition: 1,
        network: None,
        seed: None,
        encoder: Encoder::Software,
        readback_bytes_max: tuile_wgpu::ReadbackRing::slot_bytes((160, 100)) * 64,
        max_staged_bytes: None,
        memory_bytes: None,
        max_steps: Some(20_000),
    }
}

/// Every file under `dir`, relative to it.
fn files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(
                    path.strip_prefix(dir)
                        .expect("under")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    out.sort();
    out
}

fn topics(bytes: &[u8]) -> std::collections::BTreeMap<String, u64> {
    let mut counts = std::collections::BTreeMap::new();
    for message in mcap::MessageStream::new(bytes).expect("stream") {
        let message = message.expect("message");
        *counts.entry(message.channel.topic.clone()).or_insert(0) += 1;
    }
    counts
}

/// **L9's test**: a local directory store receives the layout of §3.2 — one
/// `session.mcap` under the run's key, complete, carrying the manifest as its
/// data section's last record, with `/server/requests` beside the viewer's
/// topics; the session as the viewer recorded it, without the manifest, is
/// unfinished.
#[test]
fn a_run_leaves_one_finished_session_in_the_store() {
    let root = tempfile::tempdir().expect("dir");
    let (corridor_dir, corridor_name, corridor_digest) = corridor(root.path());
    let scenario_dir = scenario(root.path(), &corridor_name, &corridor_digest);
    let (scenario_name, scenario_digest) = runner::dir_key(&scenario_dir).expect("key");
    let stored = match runner::run(&options(root.path(), scenario_dir, corridor_dir)) {
        Ok(stored) => stored,
        Err(e) if e.starts_with("no GPU to draw with") => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {e}"
            );
            eprintln!("SKIP: {e}");
            return;
        }
        Err(e) => {
            assert!(e.is_empty(), "the run failed: {e}");
            return;
        }
    };

    // The layout: one file, under the run's key, nothing beside it.
    let run_id = stored.manifest["run"]["id"]
        .as_str()
        .expect("an id")
        .to_owned();
    let key = format!("runs/{scenario_name}/{scenario_digest}/v0.19.0-3615d44c0a1b/{run_id}");
    assert_eq!(stored.key, key);
    assert_eq!(
        files(&root.path().join("store")),
        vec![format!("{key}/session.mcap")]
    );

    // Finished, as a lister tells it, and the manifest is what it says.
    let bytes = std::fs::read(&stored.path).expect("the session");
    assert!(session::finished(&bytes));
    let record = session::record(&bytes, MANIFEST)
        .expect("reads")
        .expect("the manifest");
    assert_eq!(record["schema"], "1");
    let manifest: serde_json::Value = serde_json::from_str(&record["json"]).expect("json");
    assert_eq!(manifest, stored.manifest);
    assert_eq!(manifest["scenario"]["name"], "runner-test");
    assert_eq!(manifest["corridor"]["digest"], corridor_digest.as_str());
    assert_eq!(
        manifest["render"]["viewport"],
        serde_json::json!([160, 100])
    );
    assert_eq!(manifest["network"]["profile"], "loopback");
    let drawn = manifest["counts"]["frames_drawn"]
        .as_u64()
        .expect("a count");
    assert!(drawn > 0, "{manifest}");
    // Checked before it was stored: the checker read `/budget/dropped`, so
    // its reason is judged, and it says what it could not evaluate (no aux
    // planes before L5).
    let unevaluated = manifest["validity"]["unevaluated"]
        .as_array()
        .expect("a list");
    assert!(
        !unevaluated.iter().any(|r| r == "topics_dropped"),
        "the checker judges topics_dropped: {manifest}"
    );
    let checker = manifest["checker"]["unevaluated"]
        .as_array()
        .expect("a list");
    assert!(checker.iter().any(|d| d == "hole_missing"), "{manifest}");
    assert_eq!(
        manifest["checker"]["evaluated"],
        serde_json::json!(["download_delay"])
    );
    assert_eq!(manifest["counts"]["aux_frames"], 0);
    let summary_record = session::record(&bytes, CHECK_SUMMARY)
        .expect("reads")
        .expect("the summary");
    let run_summary: serde_json::Value =
        serde_json::from_str(&summary_record["json"]).expect("json");
    assert_eq!(run_summary["run"], manifest["run"]["id"]);
    assert_eq!(run_summary["valid"], manifest["validity"]["valid"]);
    assert!(
        run_summary["download_delay"]["waits"].as_u64().is_some(),
        "{run_summary}"
    );

    // The manifest is the data section's last record.
    let summary = mcap::Summary::read(&bytes)
        .expect("reads")
        .expect("a summary");
    let manifest_at = summary
        .metadata_indexes
        .iter()
        .find(|i| i.name == MANIFEST)
        .expect("indexed")
        .offset;
    let messages_end = summary
        .chunk_indexes
        .iter()
        .map(|c| c.chunk_start_offset + c.chunk_length)
        .max()
        .unwrap_or(0);
    assert!(
        manifest_at >= messages_end,
        "{manifest_at} < {messages_end}"
    );
    // One manifest, the checker's, after the summary.
    let names: Vec<&str> = summary
        .metadata_indexes
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(
        names.iter().filter(|n| **n == MANIFEST).count(),
        1,
        "{names:?}"
    );
    assert_eq!(names.last().copied(), Some(MANIFEST), "{names:?}");
    let summary_at = summary
        .metadata_indexes
        .iter()
        .find(|i| i.name == CHECK_SUMMARY)
        .expect("indexed")
        .offset;
    assert!(summary_at < manifest_at);

    // The server's requests, one message each, and the viewer's own topics.
    let counts = topics(&bytes);
    let requests = manifest["counts"]["requests"].as_u64().expect("a count");
    assert!(requests > 0, "the viewer asked the corridor for nothing");
    assert_eq!(
        counts.get(REQUESTS_TOPIC).copied(),
        Some(requests),
        "{counts:?}"
    );
    // The pictures: one `/video` message a drawn frame, the first a key
    // frame a decoder starts on with nothing out of band.
    assert_eq!(counts.get(VIDEO_TOPIC).copied(), Some(drawn), "{counts:?}");
    // One download-delay row a drawn frame, nothing else without aux planes.
    assert_eq!(
        counts.get(ANOMALIES_TOPIC).copied(),
        Some(drawn),
        "{counts:?}"
    );
    assert_eq!(manifest["counts"]["video_messages"], drawn);
    let codec = manifest["capture"]["codec_string"]
        .as_str()
        .expect("a codec string");
    let first = mcap::MessageStream::new(&bytes)
        .expect("stream")
        .map(|m| m.expect("message"))
        .find(|m| m.channel.topic == VIDEO_TOPIC)
        .expect("a picture");
    assert_eq!((first.sequence, first.log_time), (0, 0));
    // Every channel the viewer, the server and the checker wrote is protobuf.
    for message in mcap::MessageStream::new(&bytes).expect("stream") {
        let channel = message.expect("message").channel;
        assert_eq!(channel.message_encoding, "protobuf", "{}", channel.topic);
    }
    let first =
        tuile_bench_run::proto::decode("foxglove.CompressedVideo", &first.data).expect("decodes");
    let data = first["data"].as_str().expect("base64 in its JSON form");
    match first["format"].as_str().expect("a format") {
        "h264" => {
            assert!(codec.starts_with("avc1."), "{codec}");
            // Annex B, the sequence parameter set first: `AAAAAWf` is
            // 00 00 00 01 67 in base64.
            assert!(
                data.starts_with("AAAAAWf"),
                "{}",
                &data[..data.len().min(16)]
            );
        }
        "av1" => {
            assert!(codec.starts_with("av01."), "{codec}");
            // The sequence header OBU first: header byte 0x0a, `C` in
            // base64's first sextet.
            assert!(data.starts_with('C'), "{}", &data[..data.len().min(16)]);
        }
        other => panic!("/video is {other}"),
    }
    for topic in ["/viewer/pace", "/flight/frame"] {
        assert!(counts.contains_key(topic), "{topic} missing: {counts:?}");
    }

    // What the viewer recorded, before the runner added the manifest, is not
    // a run yet.
    let work = files(&root.path().join("work"));
    let recorded = work
        .iter()
        .find(|f| f.ends_with("recorded.mcap"))
        .expect("the recorded session is kept in the work directory");
    let recorded = std::fs::read(root.path().join("work").join(recorded)).expect("recorded");
    assert!(!session::finished(&recorded));
}

#[test]
fn a_scenario_kept_under_another_digest_is_refused() {
    let root = tempfile::tempdir().expect("dir");
    let (corridor_dir, corridor_name, corridor_digest) = corridor(root.path());
    let scenario_dir = scenario(root.path(), &corridor_name, &corridor_digest);
    let moved = scenario_dir.with_file_name("0000000000000000");
    std::fs::rename(&scenario_dir, &moved).expect("move");
    let err = runner::run(&options(root.path(), moved, corridor_dir)).expect_err("refused");
    assert!(err.contains("digest"), "{err}");
    assert!(!root.path().join("store").exists(), "nothing stored");
}

#[test]
fn an_engine_that_does_not_name_its_commit_is_refused_before_anything_runs() {
    let root = tempfile::tempdir().expect("dir");
    let mut o = options(
        root.path(),
        root.path().join("none"),
        root.path().join("none"),
    );
    o.engine.version = "v0.19.0-000000000000".to_owned();
    let err = runner::run(&o).expect_err("refused");
    assert!(err.contains("does not name the commit"), "{err}");
}
