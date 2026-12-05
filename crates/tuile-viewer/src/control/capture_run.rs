// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A streaming run, whole: the headless viewer on a synthetic world, a tape
//! flown on the wall clock, every frame into a sink, the log read back.
//!
//! The world is a flat heightfield and one grey picture, served in process
//! and counted: no network, nothing real.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_terrain::{
    GeoRect, Grid, HeightfieldSource, LayerJson, TerrainSource, TerrainSourceError,
};

use super::*;
use crate::embed::{Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

/// What the world was asked for.
#[derive(Default)]
struct Asked {
    tiles: AtomicU64,
    first: Mutex<Option<Instant>>,
}

impl Asked {
    fn note(&self) {
        self.tiles.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut first) = self.first.lock() {
            first.get_or_insert_with(Instant::now);
        }
    }
}

struct Flat(Arc<Asked>);

#[async_trait::async_trait]
impl ViewerHost for Flat {
    fn identity(&self) -> Identity {
        Identity::default()
    }
    fn terrain(&self) -> TerrainChoice {
        TerrainChoice {
            asset: 1,
            cache: "flat".into(),
        }
    }
    fn imagery(&self) -> Vec<ImageryChoice> {
        vec![ImageryChoice::new("grey", "Grey", 2, "synthetic")]
    }
    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Ok(Arc::new(Flat(Arc::clone(&self.0))))
    }
}

struct FlatTerrain {
    inner: HeightfieldSource<Arc<Grid>>,
    asked: Arc<Asked>,
}

#[async_trait::async_trait]
impl TerrainSource for FlatTerrain {
    async fn fetch_tile(
        &self,
        coord: tuile_terrain::TileCoord,
    ) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        self.asked.note();
        self.inner.tile(coord).map(Fetched::undated)
    }
}

struct Grey {
    picture: Bytes,
    asked: Arc<Asked>,
}

#[async_trait::async_trait]
impl ImageryProvider for Grey {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }
    async fn fetch_tile_bytes(&self, _: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        self.asked.note();
        Ok(Fetched::undated(self.picture.clone()))
    }
}

#[async_trait::async_trait]
impl Sources for Flat {
    async fn terrain(&self, _: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        // Western Europe, flat at sea level: a point on the globe the
        // default view looks at.
        let footprint = GeoRect {
            west: (-12.0_f64).to_radians(),
            south: 34.0_f64.to_radians(),
            east: 16.0_f64.to_radians(),
            north: 56.0_f64.to_radians(),
        };
        let grid = Grid::new(8, 8, vec![0.0; 64], footprint).map_err(|e| e.to_string())?;
        let inner = HeightfieldSource::new(Arc::new(grid), 8);
        let layer = inner.layer();
        let terrain = FlatTerrain {
            inner,
            asked: Arc::clone(&self.0),
        };
        Ok((layer, Arc::new(terrain)))
    }
    async fn imagery(&self, _: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        let mut picture = Vec::new();
        let grey = image::RgbImage::from_pixel(256, 256, image::Rgb([120, 130, 110]));
        image::codecs::jpeg::JpegEncoder::new(&mut picture)
            .encode(grey.as_raw(), 256, 256, image::ExtendedColorType::Rgb8)
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Grey {
            picture: picture.into(),
            asked: Arc::clone(&self.0),
        }))
    }
}

/// A tape of `frames` poses 300 km over France, looking down, stating a
/// period of 30 a second: two seconds of flight, the first of them still.
/// Each pose has its `/flight/frame` beside it, as a composed scenario's
/// tape has.
fn tape(dir: &std::path::Path, frames: u32) -> tuile_tape::Tape {
    let file = dir.join("flight.mcap");
    let mut tape = tuile_tape::Tape::recording(&file).expect("tape");
    tape.set_pace(tuile_tape::Pace::per_second(30).expect("pace"))
        .expect("stated");
    for k in 0..frames {
        let eye = tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
            // The first twenty poses are one: the still frames a bound on
            // capture's cost is derived from.
            lon: (2.0 + f64::from(k.saturating_sub(20)) * 0.02_f64).to_radians(),
            lat: 46.0_f64.to_radians(),
            height: 300_000.0,
        });
        tape.push(tuile_tape::Frame {
            position: eye.to_array(),
            direction: (-eye).normalize().to_array(),
            up: [0.0, 0.0, 1.0],
            fovy: 0.8,
        });
        tape.push_json(
            "/flight/frame",
            "tuile.FlightFrame",
            r#"{"type":"object"}"#,
            &format!(r#"{{"version":1,"tape_frame":{k}}}"#),
        );
    }
    tape.finish().expect("finish");
    tuile_tape::Tape::replaying(&file).expect("replay")
}

/// **A streaming run captures every frame it draws, and the pre-roll asks
/// the world for nothing**: the sink holds every drawn frame in index order,
/// the log carries `/viewer/frame`, `/viewer/uploads` and `/viewer/pace` for
/// every drawn frame, and the pre-roll asked the world for no tile.
#[test]
fn a_streaming_run_captures_every_drawn_frame_and_the_pre_roll_moves_nothing() {
    // The application is drawn from a thread with the stack a main thread
    // has, as every headless runner does: a test thread's is too small for
    // a debug build of it.
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(streaming_run)
        .expect("thread")
        .join()
        .expect("the run");
}

fn streaming_run() {
    let _alone = crate::app::capture::TIMED.lock();
    let asked = Arc::new(Asked::default());
    let dir = tempfile::tempdir().expect("dir");
    let keep = Keep::default();
    // The sinks are made when the pre-roll begins and when it ends: what
    // the world was asked in between is what the pre-roll asked.
    let seen = Arc::new(Mutex::new(Vec::<(SinkRole, u64)>::new()));
    let settings = {
        let keep = keep.clone();
        let seen = Arc::clone(&seen);
        let asked = Arc::clone(&asked);
        // Room for sixty-four slots of this run's frames: the caller's
        // bound, here a test's.
        CaptureSettings::new(
            tuile_wgpu::ReadbackRing::slot_bytes((160, 100)) * 64,
            move |role| {
                seen.lock()
                    .expect("seen")
                    .push((role, asked.tiles.load(Ordering::SeqCst)));
                match role {
                    SinkRole::Probe => Box::new(Discard) as Box<dyn FrameSink>,
                    SinkRole::Run => Box::new(keep.clone()),
                }
            },
        )
    };
    let log = dir.path().join("session.mcap");
    let mut start = Start::new(Arc::new(Flat(Arc::clone(&asked))), dir.path().join("store"));
    start.size = (160, 100);
    start.scale = 1.0;
    start.log = Some(log.clone());
    start.capture = Some(settings);
    let mut run = match Headless::start(start) {
        Ok(run) => run,
        Err(Refused::NoGpu(why)) => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {why}"
            );
            eprintln!("SKIP streaming run: {why}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    // The pre-roll was over before the application existed: the world had
    // not been asked for a tile when it began, nor when it ended.
    let seen = seen.lock().expect("seen").clone();
    assert_eq!(
        seen.iter().map(|(r, _)| *r).collect::<Vec<_>>(),
        [SinkRole::Probe, SinkRole::Run]
    );
    assert_eq!(seen[0].1, 0, "a tile was asked for before the pre-roll");
    assert_eq!(seen[1].1, 0, "the pre-roll asked the world for a tile");
    assert!(
        asked.tiles.load(Ordering::SeqCst) > 0,
        "the session asked for nothing at all: the counter counts nothing"
    );
    run.fly(tape(dir.path(), 66), Pace::Frame).expect("flies");
    let mut steps = 0;
    while run.flying() && steps < 600 {
        run.step();
        steps += 1;
    }
    let drawn_steps = run.history().iter().filter(|s| s.drew).count() as u64;
    let verdict = run.capture_verdict().expect("a verdict");
    // The sink was finished, once, before the verdict was given.
    assert_eq!(
        *keep.finished.lock().expect("finished"),
        [verdict.frames_captured as usize]
    );

    assert!(verdict.frames_drawn > 10, "{verdict:?}");
    assert_eq!(verdict.frames_captured, verdict.frames_drawn, "{verdict:?}");
    assert!(!verdict.reasons.contains(&"frame_missed"), "{verdict:?}");
    assert!(!verdict.reasons.contains(&"tape_unfinished"), "{verdict:?}");
    // Whether the buffer filled and grew is a figure of the run: under the
    // load of a session coming up it may, and the run is valid all the
    // same. (The deterministic proof that a buffer starting too small is
    // still a valid run is in the offscreen tests.)
    //
    // The verdict is a wall-clock one. On a card the ordinary run of this
    // fixture is valid whole: no reason, nothing unevaluated. On a CPU
    // rasteriser shared with other jobs (the checks' runner) one frame's copy
    // waited 4 s behind queued drawing, which the render thread does spend
    // and the verdict rightly reports, so there `capture_slowed_render` is
    // tolerated and nothing else. The log says which branch ran.
    let adapter = pollster::block_on(tuile_wgpu::GpuContext::headless())
        .ok()
        .and_then(|gpu| gpu.adapter_info().cloned());
    let software = adapter
        .as_ref()
        .is_none_or(|info| info.device_type == wgpu::DeviceType::Cpu);
    eprintln!(
        "adapter: {} ({}); verdict asserted {}",
        adapter
            .as_ref()
            .map_or("unknown", |info| info.name.as_str()),
        if software { "software" } else { "hardware" },
        if software {
            "but for capture_slowed_render"
        } else {
            "whole"
        },
    );
    if software {
        assert!(
            verdict
                .reasons
                .iter()
                .all(|r| *r == "capture_slowed_render"),
            "{verdict:?}"
        );
    } else {
        assert!(verdict.valid, "{verdict:?}");
    }
    assert_eq!(verdict.readback_slots_start, verdict.depth.slots);
    assert_eq!(
        verdict.readback_slots,
        verdict.readback_slots_start + verdict.readback_grown_at.len()
    );
    assert_eq!(
        verdict.frames_refused + verdict.frames_lost,
        0,
        "{verdict:?}"
    );
    // The still frames gave the bound, so the run could be judged whole.
    assert!(verdict.hold_frames > 0, "{verdict:?}");
    assert!(verdict.capture_bound_us.is_some(), "{verdict:?}");
    assert!(verdict.unevaluated.is_empty(), "{verdict:?}");
    // What the depth came from is in the verdict.
    assert!(
        verdict.depth.slots >= 2 && verdict.depth.p99_us > 0,
        "{verdict:?}"
    );
    assert!(verdict.readback_bytes > 0);
    assert!(verdict.latency.max_us >= verdict.latency.p99_us);
    eprintln!("verdict: {verdict:#?}\nsteps {steps}, drawn steps {drawn_steps}");

    // Every frame the sink holds is in index order, and a gap is told.
    let frames = keep.frames.lock().expect("frames");
    assert_eq!(frames.len() as u64, verdict.frames_captured);
    let tags: Vec<u64> = frames.iter().map(|k| k.frame).collect();
    assert!(tags.windows(2).all(|w| w[0] < w[1]), "{tags:?}");
    drop(frames);

    let path = run.finish().expect("closes").expect("a log");
    let frames = tuile_tape::session::read(&path).expect("reads back");
    let framed = frames.iter().filter(|f| f.context.is_some()).count();
    let uploaded = frames.iter().filter(|f| f.uploads.is_some()).count();
    assert_eq!(framed as u64, drawn_steps, "/viewer/frame per drawn frame");
    assert_eq!(
        uploaded as u64, drawn_steps,
        "/viewer/uploads per drawn frame"
    );

    let bytes = std::fs::read(&path).expect("log");
    let mut pace = Vec::new();
    let mut closing = None;
    let mut flight = Vec::new();
    for message in mcap::MessageStream::new(&bytes).expect("stream") {
        let message = message.expect("message");
        let json: serde_json::Value = serde_json::from_slice(&message.data).unwrap_or_default();
        match message.channel.topic.as_str() {
            "/viewer/pace" => pace.push(json),
            "/viewer/capture" => closing = Some(json),
            "/flight/frame" => flight.push(json),
            _ => {}
        }
    }
    assert!(!pace.is_empty());
    assert!(pace.iter().all(|p| p["capture_us"].is_u64()
        && p["captured"].is_boolean()
        && p["readback_in_flight"].is_u64()
        && p["frame_us"].is_u64()));
    // The poses drawn are the tape's, in order.
    let flown: Vec<f64> = pace.iter().filter_map(|p| p["tape_s"].as_f64()).collect();
    assert!(flown.windows(2).all(|w| w[0] <= w[1]), "{flown:?}");
    assert!(pace.iter().all(|p| p["pace"] == "frame"));
    let closing = closing.expect("the verdict closes the log");
    assert_eq!(closing["frames_drawn"], verdict.frames_drawn);
    // The flown tape's flight is in the session, every tape frame of it,
    // in order, as the tape had it.
    let carried: Vec<u64> = flight
        .iter()
        .filter_map(|f| f["tape_frame"].as_u64())
        .collect();
    assert_eq!(carried, (0..66).collect::<Vec<u64>>());
}
