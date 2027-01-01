// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The day and the night seen from far, in the application off screen, lit,
//! over flat made-up ground of one grey: the ground the sun is up on is
//! drawn brighter than the ground it set on hours ago, by stops — the
//! terminator is seen.
//!
//! A machine without a usable adapter skips, with a printed reason, unless
//! `TUILE_REQUIRE_GPU` is set.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_terrain::{GeoRect, HeightfieldSource, Heights, LayerJson, TerrainSource};
use tuile_viewer::offscreen::{
    AdapterChoice, ClockSettings, ImageryCompression, Lens, Lighting, OffscreenStart,
    OffscreenViewer, Sea, View,
};
use tuile_viewer::{control::Refused, Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

/// The frame: the default globe field of view (35° high) over this aspect
/// puts the ground 30° of longitude either side of the eye at
/// [`DAY_X`] and [`NIGHT_X`].
const SIZE: (u32, u32) = (320, 200);
/// The column of the ground under 30° W, 30° N, seen from 9 000 km over
/// 0° E, 30° N: the sun 25° up there.
const DAY_X: u32 = 69;
/// The column of the ground under 30° E, 30° N: the sun 19° under its
/// horizon there, past the astronomical twilight.
const NIGHT_X: u32 = 251;
/// The least ratio of the day's drawn light to the night's: three stops. Seen
/// from space the night side of the Earth, without a Moon, is all but black
/// beside the day: three stops is a terminator anybody sees, far short of
/// the true one.
const LEAST_DAY_OVER_NIGHT: f64 = 8.0;
/// The bound anything waited for comes within.
const BOUND: Duration = Duration::from_secs(180);
/// As many turns with nothing drawn are a view at rest.
const QUIET: u32 = 12;
/// A debug build's frames outgrow a test thread's default stack.
const STACK: usize = 8 * 1024 * 1024;

struct Flat;

impl Heights for Flat {
    fn height(&self, _lon: f64, _lat: f64) -> f64 {
        0.0
    }

    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(-80.0, -10.0, 80.0, 80.0)
    }
}

/// One grey picture for every tile.
struct Grey(bytes::Bytes);

impl Grey {
    fn new() -> Self {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 4, image::Rgb([90, 90, 90]))
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("a picture written");
        Self(png.into_inner().into())
    }
}

#[async_trait::async_trait]
impl ImageryProvider for Grey {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Ok(Fetched::undated(self.0.clone()))
    }
}

struct Ground;

#[async_trait::async_trait]
impl Sources for Ground {
    async fn terrain(&self, _asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let heights = HeightfieldSource::new(Flat, 5);
        Ok((heights.layer(), Arc::new(heights)))
    }

    async fn imagery(&self, _asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(Grey::new()))
    }
}

#[async_trait::async_trait]
impl ViewerHost for Ground {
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
        vec![ImageryChoice::new("made-up", "Made up", 2, "made up")]
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Ok(Arc::new(Self))
    }
}

/// Straight down from 9 000 km over 0° E, 30° N, north up, at
/// 2026-12-09T16:30:00Z — a new Moon, so that no moonlight lifts the night.
#[allow(clippy::panic, reason = "a test helper failing its test by panicking")]
fn viewer(store: &std::path::Path) -> Option<OffscreenViewer> {
    let started = OffscreenViewer::start(OffscreenStart {
        host: Arc::new(Ground),
        store: store.join("store"),
        view: View {
            lon: 0.0,
            lat: 30.0,
            altitude: 9_000_000.0,
            heading: 0.0,
            pitch: 90.0,
        },
        size: SIZE,
        scale: 1.0,
        adapter: AdapterChoice::Preferred,
        lighting: Lighting::On,
        sea: Sea::default(),
        // The globe's own field: a render names what it frames, and a
        // lens is the one thing these tests are not about.
        lens: Lens::default(),
        clock: ClockSettings {
            start: tuile_atmosphere::Start::At(1_796_833_800.0),
            rate: 0.0,
            ..ClockSettings::default()
        },
        imagery_compression: ImageryCompression::Off,
        imagery_encode_level: 0,
        air: Default::default(),
        compensation_ev: None,
        played: None,
        controls: false,
        tilesets: Vec::new(),
        tilesets_on: Vec::new(),
        tileset_fit: Vec::new(),
        // No survey terrain: this host offers none.
        surveys: Vec::new(),
    });
    match started {
        Ok(mut viewer) => {
            viewer.draw_credits_bar(false);
            Some(viewer)
        }
        Err(Refused::NoGpu(why)) => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {why}"
            );
            eprintln!("skipping GPU test: no usable adapter ({why})");
            None
        }
        Err(other) => panic!("the viewer did not start: {other}"),
    }
}

/// Runs until the view rests: its last picture, RGBA8 in display colour.
fn picture_at_rest(viewer: &mut OffscreenViewer) -> Vec<u8> {
    let began = Instant::now();
    let (mut last, mut quiet) = (None, 0);
    while last.is_none() || quiet < QUIET {
        assert!(began.elapsed() < BOUND, "the view never rests");
        let drawn = viewer.turn().map(|picture| picture.pixels.to_vec());
        std::thread::sleep(viewer.wake());
        match drawn {
            Some(picture) => (last, quiet) = (Some(picture), 0),
            None => quiet += 1,
        }
    }
    last.expect("a picture")
}

fn linear(c: u8) -> f64 {
    let c = f64::from(c) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The mean linear luminance of the 5×5 pixels about column `x` of the
/// middle row.
fn light_about(picture: &[u8], x: u32) -> f64 {
    let y = SIZE.1 / 2;
    let mut sum = 0.0;
    for dy in 0..5 {
        for dx in 0..5 {
            let at = (((y + dy - 2) * SIZE.0 + x + dx - 2) * 4) as usize;
            sum += 0.2126 * linear(picture[at])
                + 0.7152 * linear(picture[at + 1])
                + 0.0722 * linear(picture[at + 2]);
        }
    }
    sum / 25.0
}

fn day_over_night() {
    let dir = tempfile::tempdir().expect("a directory");
    let Some(mut viewer) = viewer(dir.path()) else {
        return;
    };
    let picture = picture_at_rest(&mut viewer);
    let (day, night) = (light_about(&picture, DAY_X), light_about(&picture, NIGHT_X));
    let ratio = day / night.max(1e-6);
    eprintln!("day {day:.5}, night {night:.5}: the day {ratio:.2} times the night");
    assert!(day > 0.01, "the day side is drawn dark: {day}");
    assert!(
        ratio >= LEAST_DAY_OVER_NIGHT,
        "the day is drawn only {ratio:.2} times as bright as the night, \
         {LEAST_DAY_OVER_NIGHT} at the least: no terminator to see"
    );
}

/// **The terminator is seen from far.** Lit, from 9 000 km, the ground the
/// sun is 25° up on is drawn at least three stops over the ground it is 19°
/// under, on a night without a Moon.
#[test]
fn the_terminator_is_seen_from_far() {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(day_over_night)
        .expect("a thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}
