// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A headless run, whole, into the run's film: the viewer on a synthetic
//! world (a flat heightfield, one grey picture, served in process), a tape
//! flown, every drawn frame encoded, the film read back.

#![allow(dead_code)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use tuile_bench_run::{EncodeSettings, Encoder};
use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_film_native::live::LiveReport;
use tuile_mp4::film::Period;
use tuile_terrain::{
    GeoRect, Grid, HeightfieldSource, LayerJson, TerrainSource, TerrainSourceError,
};
use tuile_viewer::control::{CaptureSettings, CaptureVerdict, Headless, Pace, Refused, Start};
use tuile_viewer::embed::{Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

struct Flat;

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
        Ok(Arc::new(Flat))
    }
}

struct FlatTerrain(HeightfieldSource<Arc<Grid>>);

#[async_trait::async_trait]
impl TerrainSource for FlatTerrain {
    async fn fetch_tile(
        &self,
        coord: tuile_terrain::TileCoord,
    ) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        self.0.tile(coord).map(Fetched::undated)
    }
}

struct Grey(Bytes);

#[async_trait::async_trait]
impl ImageryProvider for Grey {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }
    async fn fetch_tile_bytes(&self, _: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        Ok(Fetched::undated(self.0.clone()))
    }
}

#[async_trait::async_trait]
impl Sources for Flat {
    async fn terrain(&self, _: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let footprint = GeoRect {
            west: (-12.0_f64).to_radians(),
            south: 34.0_f64.to_radians(),
            east: 16.0_f64.to_radians(),
            north: 56.0_f64.to_radians(),
        };
        let grid = Grid::new(8, 8, vec![0.0; 64], footprint).map_err(|e| e.to_string())?;
        let inner = HeightfieldSource::new(Arc::new(grid), 8);
        let layer = inner.layer();
        Ok((layer, Arc::new(FlatTerrain(inner))))
    }
    async fn imagery(&self, _: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        let mut picture = Vec::new();
        let grey = image::RgbImage::from_pixel(256, 256, image::Rgb([120, 130, 110]));
        image::codecs::jpeg::JpegEncoder::new(&mut picture)
            .encode(grey.as_raw(), 256, 256, image::ExtendedColorType::Rgb8)
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Grey(picture.into())))
    }
}

/// How a run is flown.
#[derive(Debug, Clone, Copy)]
pub struct Flight {
    pub size: (u32, u32),
    /// The tape's frames a second, stated on the tape.
    pub per_second: u32,
    pub poses: u32,
    pub pace: Pace,
    /// The refresh the headless run steps at.
    pub refresh_hz: f64,
}

impl Flight {
    /// A small run, a pose a frame: what the checks fly.
    pub const SMALL: Self = Self {
        size: (160, 100),
        per_second: 30,
        poses: 66,
        pace: Pace::Frame,
        refresh_hz: 60.0,
    };

    pub fn period(&self) -> Period {
        Period::per_second(self.per_second)
    }
}

/// `poses` poses 300 km over France, looking down; the first twenty still.
fn tape(dir: &Path, flight: &Flight) -> tuile_tape::Tape {
    let file = dir.join("flight.mcap");
    let mut tape = tuile_tape::Tape::recording(&file).expect("tape");
    tape.set_pace(tuile_tape::Pace::per_second(u64::from(flight.per_second)).expect("pace"))
        .expect("stated");
    for k in 0..flight.poses {
        let eye = tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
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
    }
    tape.finish().expect("finish");
    tuile_tape::Tape::replaying(&file).expect("replay")
}

/// What a run left: its verdict, the encoder's report, the film's track,
/// and each drawn frame's render-thread time, microseconds.
pub struct Ran {
    pub verdict: CaptureVerdict,
    pub report: Option<LiveReport>,
    pub track: Option<tuile_mp4::film::Track>,
    pub frame_us: Vec<u64>,
}

/// One headless viewer a process: the runs take turns.
static ALONE: Mutex<()> = Mutex::new(());

/// One run of `flight` into `settings`' film, its capture made by `capture`
/// from the film's own settings. `None` where the machine has no adapter.
pub fn run(
    dir: &Path,
    flight: Flight,
    settings: &EncodeSettings,
    capture: impl FnOnce(CaptureSettings) -> CaptureSettings + Send + 'static,
) -> Option<Ran> {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = dir.to_path_buf();
    let settings = settings.clone();
    // The application is drawn from a thread with a main thread's stack.
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let (made, reports) = settings.capture();
            let mut start = Start::new(Arc::new(Flat), dir.join("store"));
            start.size = flight.size;
            start.scale = 1.0;
            start.refresh_hz = flight.refresh_hz;
            start.capture = Some(capture(made));
            let mut run = match Headless::start(start) {
                Ok(run) => run,
                Err(Refused::NoGpu(why)) => {
                    assert!(
                        std::env::var("TUILE_REQUIRE_GPU").is_err(),
                        "TUILE_REQUIRE_GPU is set and there is no usable adapter: {why}"
                    );
                    eprintln!("SKIP: {why}");
                    return None;
                }
                Err(e) => panic!("{e}"),
            };
            run.fly(tape(&dir, &flight), flight.pace).expect("flies");
            let mut steps = 0;
            while run.flying() && steps < 20 * flight.poses {
                run.step();
                steps += 1;
            }
            let verdict = run.capture_verdict().expect("a verdict");
            let frame_us = run
                .history()
                .iter()
                .filter(|s| s.drew)
                .map(|s| (s.took * 1e6) as u64)
                .collect();
            let report = reports.run();
            run.finish().expect("closes");
            let track = std::fs::File::open(&settings.film)
                .ok()
                .and_then(|mut file| tuile_mp4::film::read_track(&mut file).expect("reads"));
            Some(Ran {
                verdict,
                report,
                track,
                frame_us,
            })
        })
        .expect("thread")
        .join()
        .expect("the run")
}

/// The film of `flight` at `dir/frames.mp4` by `encoder`, a readback buffer
/// of up to 64 slots.
pub fn settings(dir: &Path, flight: &Flight, encoder: Encoder) -> EncodeSettings {
    let mut settings = EncodeSettings::new(
        dir.join("frames.mp4"),
        flight.size,
        flight.period(),
        tuile_wgpu::ReadbackRing::slot_bytes(flight.size) * 64,
    );
    settings.encoder = encoder;
    settings
}
