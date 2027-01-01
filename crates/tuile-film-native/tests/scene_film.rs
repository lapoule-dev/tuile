// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scene file made into a film: the shared film document, over a relief
//! and an imagery made here, baked and rendered by the code
//! `tuile-film-produce` runs, on the machine's adapter. Skipped when there
//! is none.
//!
//! What is measured is on the pictures: the ground is there, the route lies
//! where the relief puts it, the name is over its place, and nothing else
//! moved. The pictures are left in the target directory's `tmp/scene-film`,
//! to be looked at.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use glam::DVec3;
use tuile_bake::open::Ground;
use tuile_bake::tape::TapeBake;
use tuile_bake::tiles::Tiles;
use tuile_bake::SourcesHandle;
use tuile_core::fetch::Fetched;
use tuile_core::geo::Geodetic;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_farm::{ObjectRunStore, RunStore, Tuning};
use tuile_film::{Look, Overlays, Picture, SceneFilm};
use tuile_film_native::engine::RenderSpec;
use tuile_film_native::render::{render, Order};
use tuile_film_native::{scene, Error, Film, Sink, Sources};
use tuile_scene::camera::{ecef, Place};
use tuile_terrain::heightfield::{HeightfieldSource, Heights};
use tuile_terrain::{GeoRect, LayerJson, TerrainSource};

const FILM: &str = include_str!("../../tuile-scene/tests/shared/film.json");
const FPS: f64 = 1.0;
const PICTURE: (f64, f64) = (640.0, 360.0);
/// Where the film's place is.
const PASS: Place = Place {
    lon: 6.239,
    lat: 45.841,
    height_m: 1_180.0,
};

/// The slope the film's route climbs, a hill where its camera starts, and a
/// swell across.
#[derive(Clone, Copy)]
struct Valley;

impl Heights for Valley {
    fn height(&self, lon: f64, lat: f64) -> f64 {
        let climbed = ((lon - 6.208) / 0.057).clamp(0.0, 1.0);
        let hill = ((lon - 6.198) / 0.006).powi(2) + ((lat - 45.8365) / 0.005).powi(2);
        494.0 + 1_191.0 * climbed + 900.0 * (-hill).exp() + 30.0 * (lat * 900.0).sin()
    }

    fn footprint(&self) -> GeoRect {
        let [west, south, east, north] = [5.9f64, 45.6, 6.6, 46.1].map(f64::to_radians);
        GeoRect {
            west,
            south,
            east,
            north,
        }
    }
}

/// Fields of two greens, a tile's own quarter each: the ground is seen to
/// lie, and no texel of it is dark or yellow.
struct Fields;

#[async_trait::async_trait]
impl ImageryProvider for Fields {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(&self, _: ImageryCoord) -> Result<Fetched<Bytes>, RasterError> {
        let picture = image::RgbImage::from_fn(256, 256, |x, y| {
            if (x < 128) == (y < 128) {
                image::Rgb([70, 120, 110])
            } else {
                image::Rgb([90, 140, 130])
            }
        });
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&picture)
            .map_err(|e| RasterError::Image(e.to_string()))?;
        Ok(Fetched::undated(bytes.into()))
    }
}

struct MadeUp;

#[async_trait::async_trait]
impl tuile_bake::Sources for MadeUp {
    async fn terrain(&self, _: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let source = HeightfieldSource::new(Valley, 14);
        Ok((source.layer(), Arc::new(source)))
    }

    async fn imagery(&self, _: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(Fields))
    }
}

fn has_adapter() -> bool {
    pollster::block_on(async {
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle())
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .is_ok()
    })
}

/// The bake of a scene: its cameras not set out yet. The sources answer for
/// the default numbers of a relief and an imagery, whose layers the store
/// declares; nothing here reaches either.
fn bake() -> TapeBake {
    TapeBake {
        token: String::new(),
        cache_dir: None,
        poses: Vec::new(),
        viewport: PICTURE,
        sse: Some(6.0),
        terrain: None,
        imagery: None,
        content: tuile_pack::Content::References,
        ground: Ground::Ion,
        night_lights: None,
        night: Default::default(),
        substitute: None,
        sources: Some(SourcesHandle(Arc::new(MadeUp))),
        catalogue: None,
        surveys: Vec::new(),
        addressed: Default::default(),
        detail: Vec::new(),
    }
}

/// The scene `text`, as a file read and set out on its bake.
async fn film_of(text: &str, dir: &Path) -> (SceneFilm, TapeBake) {
    let file = dir.join("film.json");
    std::fs::write(&file, text).unwrap();
    let mut bake = bake();
    let film = scene::read(&file, FPS).unwrap();
    let film = scene::set_out(film, &mut bake, None).await.unwrap();
    (film, bake)
}

/// The film's document, changed.
fn edited(change: impl Fn(&mut serde_json::Value)) -> String {
    let mut document = serde_json::from_str(FILM).unwrap();
    change(&mut document);
    document.to_string()
}

/// Every picture, kept.
#[derive(Default)]
struct Kept {
    size: (u32, u32),
    pictures: Vec<image::RgbaImage>,
}

impl Sink for Kept {
    fn open(&mut self, width: u32, height: u32, _: u32) -> Result<(), Error> {
        self.size = (width, height);
        Ok(())
    }

    fn picture(&mut self, _: u32, _: u32, rgba: &[u8], _: &[u8]) -> Result<(), Error> {
        let picture = image::RgbaImage::from_raw(self.size.0, self.size.1, rgba.to_vec());
        self.pictures
            .push(picture.ok_or("a picture of another size")?);
        Ok(())
    }
}

async fn drawn(
    sources: &Sources,
    film: &Film,
    order: &Order,
    overlays: &mut dyn Overlays,
) -> Vec<image::RgbaImage> {
    let mut kept = Kept::default();
    render(sources, film, order, overlays, &mut kept, &mut ())
        .await
        .unwrap();
    kept.pictures
}

fn seen(view: &tuile_tape::Frame) -> Picture {
    Picture {
        eye: DVec3::from_array(view.position),
        forward: DVec3::from_array(view.direction),
        up: DVec3::from_array(view.up),
        fovy: view.fovy,
        width_px: PICTURE.0,
        height_px: PICTURE.1,
    }
}

/// Where a place falls on a picture, right and down from its corner.
fn pixel(picture: &Picture, at: Place) -> Option<[f64; 2]> {
    let [x, y] = picture.project(ecef(at))?;
    Some([PICTURE.0 / 2.0 + x, PICTURE.1 / 2.0 - y])
}

/// What the marks changed on one picture.
#[derive(Default, Debug)]
struct Changed {
    /// Turned towards the route's yellow, near the line of the route.
    route: u32,
    /// Turned towards the name's white, where the name is.
    name: u32,
    /// Anywhere else.
    astray: u32,
}

/// The pixels of `with` that are not those of `without`, by what they are.
fn changed(
    without: &image::RgbaImage,
    with: &image::RgbaImage,
    picture: &Picture,
    route: &[Place],
) -> Changed {
    let line: Vec<[f64; 2]> = route.iter().filter_map(|p| pixel(picture, *p)).collect();
    let foot = pixel(picture, PASS).unwrap_or([f64::MAX; 2]);
    let mut count = Changed::default();
    for (x, y, new) in with.enumerate_pixels() {
        let old = without.get_pixel(x, y);
        let more = |i: usize| i32::from(new[i]) - i32::from(old[i]);
        if (0..3).all(|i| more(i).abs() < 24) {
            continue;
        }
        let at = [f64::from(x) + 0.5, f64::from(y) + 0.5];
        // 30 lines of 360 are 10.8 pixels an em, eight letters of it.
        let named = (at[0] - foot[0]).abs() < 45.0 && (-12.0..2.0).contains(&(at[1] - foot[1]));
        let on_route = || {
            line.iter()
                .any(|p| (p[0] - at[0]).hypot(p[1] - at[1]) < 6.0)
        };
        if named && more(2) > 0 {
            count.name += 1;
        } else if more(0) > more(2) && on_route() {
            count.route += 1;
        } else {
            count.astray += 1;
        }
    }
    count
}

/// The route's ground, a place every few metres.
fn route() -> Vec<Place> {
    let document: serde_json::Value = serde_json::from_str(FILM).unwrap();
    let points = document["define"]["route"]["line"].as_array().unwrap();
    let at = |i: usize, axis: usize| points[i][axis].as_f64().unwrap();
    (0..points.len() - 1)
        .flat_map(|i| (0..24).map(move |n| (i, f64::from(n) / 24.0)))
        .map(|(i, t)| {
            let [lon, lat] = [0, 1].map(|axis| at(i, axis) + t * (at(i + 1, axis) - at(i, axis)));
            Place {
                lon,
                lat,
                height_m: Valley.height(lon, lat),
            }
        })
        .collect()
}

/// The film's camera is held over the relief it is baked from, and is the
/// scene's own wherever that relief is not in its way.
async fn the_camera_is_held_over_its_relief(poses: &[tuile_tape::Frame], dir: &Path) {
    let free = edited(|d| {
        d["camera"].as_object_mut().unwrap().remove("clear");
    });
    let (_, free) = film_of(&free, dir).await;
    let mut raised = 0;
    for (held, free) in poses.iter().zip(&free.poses) {
        let [held, free] = [held, free]
            .map(|pose| tuile_core::geo::ecef_to_geodetic(DVec3::from_array(pose.position)));
        let Geodetic { lon, lat, height } = held;
        let above = height - Valley.height(lon.to_degrees(), lat.to_degrees());
        // The relief is read at posts of level 12, about 60 m apart.
        assert!(above > 50.0, "{above} m over the relief");
        assert!(held.height > free.height - 1e-3);
        raised += u32::from(held.height > free.height + 5.0);
    }
    assert!((1..=20).contains(&raised), "raised on {raised} of 24");
}

/// Bakes the whole of `bake` into the run store's directory.
async fn baked(bake: &TapeBake, runs: &ObjectRunStore, dir: &Path) -> String {
    let io = tokio::runtime::Handle::current();
    let (bake, out) = (bake.clone(), dir.join("film.tuilepack"));
    let to = out.clone();
    tokio::task::spawn_blocking(move || {
        let tiles = Tiles::from_env_with_layers(&io, bake.store_layers())
            .unwrap()
            .unwrap();
        bake.bake(1, bake.poses.len() as u32, &to, Some(&tiles))
            .unwrap();
        tiles.flush().unwrap();
    })
    .await
    .unwrap();
    runs.put(&out, "packs/film.tuilepack").await.unwrap();
    "packs/film.tuilepack".into()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scene_file_gives_its_film() {
    if !has_adapter() {
        eprintln!("no GPU adapter: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // This file's one test, so the environment is its own.
    let tiles_dir = dir.path().join("tiles");
    std::fs::create_dir_all(&tiles_dir).unwrap();
    std::env::set_var("TUILE_TILES_LOCAL", &tiles_dir);
    std::env::remove_var("TUILE_TILES_BUCKET");

    let (film, bake) = film_of(FILM, dir.path()).await;
    assert_eq!((film.frames(), bake.poses.len()), (24, 24));
    the_camera_is_held_over_its_relief(&bake.poses, dir.path()).await;

    let local = |to: PathBuf| Arc::new(ObjectRunStore::local(&to, Tuning::default()).unwrap());
    let runs = local(dir.path().join("runs"));
    let tiles = local(tiles_dir);
    let pack = baked(&bake, &runs, dir.path()).await;
    let sources = Sources::open(runs.clone(), tiles.clone(), &dir.path().join("cache"))
        .await
        .unwrap();
    let packed = Film::of(sources.packs.objects.as_ref(), &[pack.as_str()])
        .await
        .unwrap();
    let rendering = RenderSpec::default().rendering_of(&film).unwrap();

    // The same film with no layers: the ground alone, its light the same.
    let bare = edited(|d| {
        d.as_object_mut().unwrap().remove("layers");
    });
    let (bare, _) = film_of(&bare, dir.path()).await;
    let look: Look = rendering.order.look;
    let without = drawn(
        &sources,
        &packed,
        &rendering.order,
        &mut bare.overlays(look),
    )
    .await;
    let with = drawn(
        &sources,
        &packed,
        &rendering.order,
        &mut film.overlays(look),
    )
    .await;
    assert_eq!((without.len(), with.len()), (24, 24));
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scene-film");
    std::fs::create_dir_all(&out).unwrap();

    let route = route();
    let (mut routed, mut named) = (0, 0);
    for (n, ((ground, picture), pose)) in without.iter().zip(&with).zip(&bake.poses).enumerate() {
        let frame = n as u32 + 1;
        picture.save(out.join(format!("{frame:03}.png"))).unwrap();
        let dark = |p: &image::Rgba<u8>| p.0[..3].iter().all(|c| *c < 24);
        let black = ground.pixels().filter(|p| dark(p)).count();
        assert!(black < 100, "frame {frame}: {black} black pixels");

        let count = changed(ground, picture, &seen(pose), &route);
        println!("frame {frame}: {count:?}");
        assert!(count.astray <= 20, "frame {frame}: {count:?}");
        routed += u32::from(count.route > 60);
        let shown = film.scene().texts[0].shown_at(film.shown_s(frame));
        // Eight letters, some 11 pixels tall and 1 or 2 thick.
        assert_eq!(
            (60..900).contains(&count.name),
            shown,
            "frame {frame}: {count:?}"
        );
        named += u32::from(shown);
    }
    // Not at its start, where there is none yet.
    assert!(routed >= 21, "the route is on {routed} of 24");
    assert!((2..=4).contains(&named), "the name is on {named} of 24");

    joined(film, bake, runs, tiles, dir.path(), &out).await;
}

/// The same, through the stages of a production, to a film that plays: as
/// `tuile-film-produce` makes it. Where an H.264 encoder is.
#[cfg(any(
    all(target_os = "macos", feature = "videotoolbox"),
    all(target_os = "linux", feature = "nvenc")
))]
async fn joined(
    film: SceneFilm,
    bake: TapeBake,
    runs: Arc<ObjectRunStore>,
    tiles: Arc<ObjectRunStore>,
    dir: &Path,
    out: &Path,
) {
    use tuile_farm::produce::{produce, Host, Journal, Order, Stretch};
    use tuile_film_native::engine::Engine;
    let spec = RenderSpec {
        fps: 1,
        codec: "h264".into(),
        ..RenderSpec::default()
    };
    let rendering = spec.rendering_of(&film).unwrap();
    let plain = spec.rendering().unwrap();
    let cache = dir.join("engine");
    let named = |rendering| {
        let (runs, tiles) = (runs.clone(), tiles.clone());
        Engine::open(bake.clone(), rendering, 1, runs, tiles, &cache)
    };
    // The scene is in the film's name: its marks are of the picture.
    let host = named(rendering).await.unwrap();
    assert_ne!(host.film(), named(plain).await.unwrap().film());
    let host: Arc<dyn Host> = Arc::new(host);
    let order = Order {
        fps: Some(1.0),
        ..Order::of(Stretch { first: 1, last: 24 })
    };
    let made = produce(&order, runs.as_ref(), host, &Journal::default())
        .await
        .unwrap();
    assert_eq!(made.frames, 24);
    let mp4 = out.join("film.mp4");
    RunStore::get(runs.as_ref(), &made.key, &mp4).await.unwrap();
    let probe = tuile_farm::concat::probe(&mp4).unwrap();
    assert_eq!(probe.frames, 24);
    assert!((probe.seconds - 24.0).abs() < 1e-3, "{}", probe.seconds);
}

#[cfg(not(any(
    all(target_os = "macos", feature = "videotoolbox"),
    all(target_os = "linux", feature = "nvenc")
)))]
async fn joined(
    _: SceneFilm,
    _: TapeBake,
    _: Arc<ObjectRunStore>,
    _: Arc<ObjectRunStore>,
    _: &Path,
    _: &Path,
) {
}
