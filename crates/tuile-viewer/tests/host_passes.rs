// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A host's pass over the picture, named by the application's host
//! ([`ViewerHost::extensions`]), in the application off screen over flat
//! made-up ground: drawn over every frame, handed the distance to what the
//! frame drew.
//!
//! A machine without a usable adapter skips, with a printed reason, unless
//! `TUILE_REQUIRE_GPU` is set.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_extension::{
    Extension, FrameContext, FrameOut, Instance, Manifest, PassDecl, Readiness, Refusal, Setup,
    Used, Version,
};
use tuile_terrain::{GeoRect, HeightfieldSource, Heights, LayerJson, TerrainSource};
use tuile_viewer::offscreen::{
    AdapterChoice, ClockSettings, ImageryCompression, Lens, Lighting, OffscreenStart,
    OffscreenViewer, Sea, View,
};
use tuile_viewer::{control::Refused, Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

const SIZE: (u32, u32) = (320, 200);
/// The bound anything waited for comes within.
const BOUND: Duration = Duration::from_secs(120);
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
        GeoRect::from_degrees(-60.0, 0.0, 60.0, 70.0)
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

/// The made-up ground; `true` names the pass.
struct Ground(bool);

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

    fn extensions(&self) -> Vec<Used> {
        if !self.0 {
            return Vec::new();
        }
        vec![Used {
            extension: Arc::new(Near(near())),
            with: Default::default(),
        }]
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Ok(Arc::new(Self(self.0)))
    }
}

/// Black over what the frame drew nearer than 5 km; nothing farther.
struct Near(Manifest);

struct NearNow;

impl Instance for NearNow {
    fn frame(&mut self, _: &FrameContext<'_>, _: &mut FrameOut<'_>) -> Readiness {
        Readiness::Ready
    }
}

impl Extension for Near {
    fn manifest(&self) -> &Manifest {
        &self.0
    }

    fn instance(&self, _: &mut Setup<'_>) -> Result<Box<dyn Instance>, Refusal> {
        Ok(Box::new(NearNow))
    }
}

fn near() -> Manifest {
    Manifest {
        id: "example.near".into(),
        version: Version(1, 0, 0),
        prefix: "near".into(),
        params: Vec::new().into(),
        geometry: false,
        pass: Some(PassDecl {
            wgsl: "fn near_over(coord: vec2u, ray: vec3f, distance: f32) -> vec4f {\n    if (distance < 5000.0) { return vec4f(0.0, 0.0, 0.0, 1.0); }\n    return vec4f(0.0);\n}\n".into(),
            function: "near_over".into(),
            distance: true,
            uniform: Vec::new().into(),
            textures: Vec::new().into(),
        }),
        scales: false,
    }
}

/// Straight down at midday in June over 10° east, 40° north.
#[allow(clippy::panic, reason = "a test helper failing its test by panicking")]
fn viewer(store: &std::path::Path, passes: bool) -> Option<OffscreenViewer> {
    let started = OffscreenViewer::start(OffscreenStart {
        host: Arc::new(Ground(passes)),
        store: store.join("store"),
        view: View {
            lon: 10.0,
            lat: 40.0,
            altitude: 1_500.0,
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
            // 2026-06-21T11:20:00Z, held.
            start: tuile_atmosphere::Start::At(1_782_040_800.0),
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

/// Runs until the view rests: the light of the middle of its last picture,
/// linear, 0 to 1.
fn light_at_rest(viewer: &mut OffscreenViewer) -> f64 {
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
    let picture = last.expect("a picture");
    let at = ((SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) * 4) as usize;
    let c = f64::from(picture[at + 1]) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn veiled_where_near() {
    let dir = tempfile::tempdir().expect("a directory");
    let Some(mut plain) = viewer(dir.path(), false) else {
        return;
    };
    let bare = light_at_rest(&mut plain);
    drop(plain);
    let mut veiled = viewer(dir.path(), true).expect("a second viewer");
    let under = light_at_rest(&mut veiled);
    eprintln!("the ground 1 500 m below: {bare:.4} bare, {under:.4} under the pass");
    assert!(bare > 0.02, "{bare}: the bare ground is lit");
    assert!(
        under < 0.002,
        "{under}: the ground nearer than 5 km is veiled"
    );
}

/// **A host's pass over the picture is drawn by the application, handed
/// the distance.** The ground 1 500 m straight below, under a pass that
/// blacks out what is nearer than 5 km, is black; without it, lit.
#[test]
fn a_hosts_pass_reads_the_distance_in_the_application() {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(veiled_where_near)
        .expect("a thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}
