// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The viewer's procedural sea, switched in a running session: the
//! application off screen, on made-up ground whose western hemisphere is
//! water — flat terrain, one picture of imagery, both served in this
//! process.
//!
//! What is measured is the picture, by bounds and not by a stored one: over
//! water it changes with the sea on, moves, and comes back with it off; over
//! land it never moves; and a view with no wave to see asks for no frame.
//! The shared menu a front end without menus shows is driven here too.
//!
//! A machine without a usable adapter skips, with a printed reason, unless
//! `TUILE_REQUIRE_GPU` is set.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_terrain::{
    GeoRect, HeightfieldSource, Heights, LayerJson, TerrainSource, TerrainSourceError, TileCoord,
};
use tuile_viewer::offscreen::{
    AdapterChoice, Chosen, ClockSettings, ImageryCompression, Lens, Lighting, OffscreenStart,
    OffscreenViewer, Sea, SeaShown, View,
};
use tuile_viewer::{control::Refused, Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

/// Level of the deepest tile the made-up terrain has.
const DEEPEST: u32 = 5;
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

/// The relief, each tile stating the water on it — or, `masked` false,
/// nothing.
struct Relief {
    heights: HeightfieldSource<Flat>,
    masked: bool,
}

#[async_trait::async_trait]
impl TerrainSource for Relief {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        let mut tile = self.heights.tile(coord)?;
        if self.masked {
            // The format's `watermask` extension: its number, its length,
            // and the one byte of a tile that is all water or all land.
            let half = 1 << coord.level;
            let water = if coord.x < half { 255 } else { 0 };
            tile.extend_from_slice(&[2, 1, 0, 0, 0, water]);
        }
        Ok(Fetched::undated(tile))
    }
}

/// A 4 x 4 PNG of one colour, for every imagery tile.
struct OnePicture;

const PICTURE: [u8; 73] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4, 8, 2, 0,
    0, 0, 38, 147, 9, 41, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 168, 104, 202, 131, 35, 6,
    226, 56, 0, 73, 242, 22, 129, 231, 235, 56, 46, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[async_trait::async_trait]
impl ImageryProvider for OnePicture {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Ok(Fetched::undated(bytes::Bytes::from_static(&PICTURE)))
    }
}

#[derive(Clone, Copy)]
struct Ground {
    masked: bool,
}

#[async_trait::async_trait]
impl Sources for Ground {
    async fn terrain(&self, _asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let heights = HeightfieldSource::new(Flat, DEEPEST);
        let layer = heights.layer();
        let masked = self.masked;
        Ok((layer, Arc::new(Relief { heights, masked })))
    }

    async fn imagery(&self, _asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(OnePicture))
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
            cache: if self.masked { "masked" } else { "unmasked" }.into(),
        }
    }

    fn imagery(&self) -> Vec<ImageryChoice> {
        vec![ImageryChoice::new("made-up", "Made up", 2, "made up")]
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Ok(Arc::new(*self))
    }
}

/// Straight down over the meridian the water ends at, west to the left.
fn over_the_shore() -> View {
    View {
        lon: 0.0,
        lat: 40.0,
        altitude: 1_500.0,
        heading: 0.0,
        pitch: 90.0,
    }
}

/// The viewer up over `ground`, or none without a GPU.
#[allow(clippy::panic, reason = "a test helper failing its test by panicking")]
fn viewer(ground: Ground, store: &std::path::Path) -> Option<OffscreenViewer> {
    let started = OffscreenViewer::start(OffscreenStart {
        host: Arc::new(ground),
        store: store.join("store"),
        view: over_the_shore(),
        size: SIZE,
        scale: 1.0,
        adapter: AdapterChoice::Preferred,
        lighting: Lighting::Off,
        sea: Sea::default(),
        // The globe's own field: a render names what it frames, and a
        // lens is the one thing these tests are not about.
        lens: Lens::default(),
        // The scene's clock is stopped: the sky, turned by its own second or
        // two, is drawn again over a view at rest, and only the sea is asked
        // about here.
        clock: ClockSettings {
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

/// One turn of a front end's loop, and the picture it drew.
fn turn(viewer: &mut OffscreenViewer) -> Option<Vec<u8>> {
    let drawn = viewer.turn().map(|picture| picture.pixels.to_vec());
    std::thread::sleep(viewer.wake());
    drawn
}

/// Runs until the view rests, and gives the last picture drawn.
#[track_caller]
fn rest(viewer: &mut OffscreenViewer, last: Option<Vec<u8>>) -> Vec<u8> {
    let began = Instant::now();
    let (mut last, mut quiet) = (last, 0);
    while last.is_none() || quiet < QUIET {
        assert!(
            began.elapsed() < BOUND,
            "the view never rests; for the waves alone: {}",
            viewer.only_waves_move()
        );
        match turn(viewer) {
            Some(picture) => (last, quiet) = (Some(picture), 0),
            None => quiet += 1,
        }
    }
    last.expect("a picture")
}

/// How far two pictures are apart over a half of the frame, a channel's
/// mean out of 255, the half without the shore's own columns.
fn apart(a: &[u8], b: &[u8], half: Half) -> f64 {
    let (mut sum, mut n) = (0u64, 0u64);
    for (i, (a, b)) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .enumerate()
    {
        if half.holds(i as u32 % SIZE.0) {
            sum += (0..3).map(|c| u64::from(a[c].abs_diff(b[c]))).sum::<u64>();
            n += 3;
        }
    }
    sum as f64 / n as f64
}

#[derive(Clone, Copy)]
enum Half {
    Water,
    Land,
}

impl Half {
    fn holds(self, x: u32) -> bool {
        let shore = SIZE.0 / 2;
        match self {
            Self::Water => x + 24 < shore,
            Self::Land => x > shore + 24,
        }
    }
}

/// The darkest pixel of a picture, its brightest channel.
fn darkest(picture: &[u8]) -> u8 {
    let brightest = |p: &[u8; 4]| p[0].max(p[1]).max(p[2]);
    picture
        .as_chunks::<4>()
        .0
        .iter()
        .map(brightest)
        .min()
        .unwrap_or(0)
}

fn on_a_stack_of_its_own(test: fn()) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(test)
        .expect("a thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

/// The view moved by a link, and rested there.
#[track_caller]
fn go(viewer: &mut OffscreenViewer, lon: f64, altitude: f64) -> Vec<u8> {
    viewer
        .apply_link(&format!(
            "tuile://goto?lon={lon}&lat=40&altitude={altitude}&heading=0&pitch=90"
        ))
        .expect("a link");
    rest(viewer, None)
}

/// **Switched on, the sea appears over the water, moves, and draws nothing
/// on land; with no wave in sight the viewer rests; switched off, the
/// imagery is back** — in one session, with nothing loaded again and no
/// black at any moment.
#[test]
fn a_sea_is_switched_on_moves_rests_and_goes() {
    on_a_stack_of_its_own(switched);
}

fn switched() {
    let dir = tempfile::tempdir().expect("a directory");
    let Some(mut viewer) = viewer(Ground { masked: true }, dir.path()) else {
        return;
    };
    let without = rest(&mut viewer, None);
    assert_eq!(viewer.sea(), SeaShown::Off);
    assert!(!viewer.only_waves_move());

    viewer.switch_sea().expect("the sea on");
    let began = Instant::now();
    let mut waves: Vec<Vec<u8>> = Vec::new();
    while waves.len() < 30 {
        assert!(began.elapsed() < BOUND, "the sea does not move");
        if let Some(picture) = turn(&mut viewer) {
            assert!(darkest(&picture) > 8, "no black, not for one frame");
            // Once it is the sea's motion alone that draws.
            if viewer.only_waves_move() {
                waves.push(picture);
            }
        }
    }
    assert_eq!(viewer.sea(), SeaShown::On);
    let (first, last) = (&waves[0], &waves[waves.len() - 1]);
    let changed = apart(&without, last, Half::Water);
    assert!(changed > 10.0, "the water is the sea's: {changed}");
    let moved = apart(first, last, Half::Water);
    assert!(moved > 0.05, "and it moves: {moved}");
    let land = apart(&without, last, Half::Land);
    assert!(land < 0.5, "the land is left alone: {land}");

    // Inland, and from high over the water: no wave to see, no frame.
    go(&mut viewer, 17.0, 1_500.0);
    go(&mut viewer, -17.0, 900_000.0);
    assert_eq!(viewer.sea(), SeaShown::On);

    viewer.switch_sea().expect("the sea off");
    let back = go(&mut viewer, 0.0, 1_500.0);
    assert_eq!(viewer.sea(), SeaShown::Off);
    for half in [Half::Water, Half::Land] {
        let left = apart(&without, &back, half);
        assert!(left < 0.5, "the imagery is back: {left}");
    }
}

/// **A terrain that never says where the water is draws none, says so, and
/// asks for no frame.**
#[test]
fn a_terrain_without_a_water_mask_says_so() {
    on_a_stack_of_its_own(unmasked);
}

fn unmasked() {
    let dir = tempfile::tempdir().expect("a directory");
    let Some(mut viewer) = viewer(Ground { masked: false }, dir.path()) else {
        return;
    };
    let without = rest(&mut viewer, None);
    viewer.switch_sea().expect("the sea on");
    let with = rest(&mut viewer, Some(without.clone()));
    assert_eq!(viewer.sea(), SeaShown::NoWaterMask);
    for half in [Half::Water, Half::Land] {
        let moved = apart(&without, &with, half);
        assert!(moved < 0.5, "nothing is drawn: {moved}");
    }
}

/// **The shared menu, chosen from by its lines, does what a window's does**:
/// the marks follow, what needs a system is left to the caller, and a link
/// that is no view's is answered.
#[test]
fn the_menu_is_read_and_chosen_from() {
    on_a_stack_of_its_own(chosen_from);
}

fn chosen_from() {
    let dir = tempfile::tempdir().expect("a directory");
    let Some(mut viewer) = viewer(Ground { masked: true }, dir.path()) else {
        return;
    };
    rest(&mut viewer, None);
    let line = |viewer: &OffscreenViewer, title: &str| {
        let lines = viewer.menu().into_iter().flat_map(|section| section.lines);
        let line = lines.into_iter().find(|line| line.title == title);
        line.expect("the line")
    };
    for title in [
        "Lighting",
        "Compress Imagery",
        "Pause",
        "Diagnostic View: Unlit",
    ] {
        let before = line(&viewer, title);
        let id = before.id.expect("an entry");
        assert_eq!(viewer.choose(id), Ok(Chosen::Done), "{title}");
        until(&mut viewer, title, |viewer| {
            line(viewer, title).checked == before.checked.map(|on| !on)
        });
    }
    for (title, chosen) in [
        ("Save Snapshot", Chosen::Snapshot),
        ("Copy Link to This View", Chosen::CopyLink),
        ("Go to Copied Link", Chosen::PasteLink),
        ("Budget Window", Chosen::Budget),
    ] {
        let id = line(&viewer, title).id.expect("an entry");
        assert_eq!(viewer.choose(id), Ok(chosen), "{title}");
    }
    assert!(viewer.choose(usize::MAX).is_err());
    let time = viewer.menu().into_iter().find(|s| s.title == "Time");
    let clock = time.expect("the section").lines.remove(0);
    assert!(
        clock.id.is_none() && clock.title.contains("UTC"),
        "{clock:?}"
    );

    viewer.go_to_link("not a link").expect("sent");
    until(&mut viewer, "an answer", |viewer| {
        viewer.said().is_some_and(|said| said.contains("no link"))
    });
    viewer
        .go_to_link("tuile://goto?lon=17&lat=40&altitude=1500")
        .expect("sent");
    until(&mut viewer, "the place", |viewer| {
        viewer.link().contains("lon=17")
    });
}

/// Turns the viewer until `done`.
#[track_caller]
fn until(viewer: &mut OffscreenViewer, what: &str, done: impl Fn(&OffscreenViewer) -> bool) {
    let began = Instant::now();
    while !done(viewer) {
        assert!(began.elapsed() < BOUND, "never: {what}");
        turn(viewer);
    }
}
