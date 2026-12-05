// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The bake, on rasters the tests write themselves. No real data: a DEM that
//! is a plane, orthophotos that are colour gradients, so every value a tile
//! must hold is known by arithmetic and compared to what the bake wrote.
//!
//! Not covered here (and stated in the pull request): a real source's file
//! quirks (these are small GeoTIFFs written by the test, not what a national
//! mapping agency delivers), and JPEG 2000 / ECW deliveries, which the reader
//! refuses by name.

mod common;

use std::path::{Path, PathBuf};

use common::tiff_writer::{write, Compression, Geo, Layout, Pixels, Predictor};
use tuile_bench::bake::{bake, plan_memory, BakeOptions, BakeReport};
use tuile_bench::corridor::{Corridor, Lookup, Role, StageOptions};
use tuile_terrain::{AvailabilityRange, GeoRect, HeightfieldSource, Heights};

/// The DEM's relief: a plane, metres above the ellipsoid.
fn plane(lon: f64, lat: f64) -> f64 {
    100.0 + 50.0 * lon + 20.0 * (lat - 40.0)
}

struct Plane;

impl Heights for Plane {
    fn height(&self, lon: f64, lat: f64) -> f64 {
        plane(lon, lat)
    }
    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(0.0, 43.0, 0.5, 43.5)
    }
}

/// A DEM over lon -1..7, lat 38..46 at 0.02°: it holds the whole of every
/// terrain tile of levels 5 and 6 over the corridor.
fn write_dem(path: &Path, vertical: Option<u32>) {
    let (w, h) = (400u32, 400u32);
    let values: Vec<f32> = (0..h)
        .flat_map(|r| {
            (0..w).map(move |c| {
                let (lon, lat) = (
                    -1.0 + (f64::from(c) + 0.5) * 0.02,
                    46.0 - (f64::from(r) + 0.5) * 0.02,
                );
                plane(lon, lat) as f32
            })
        })
        .collect();
    let mut geo = Geo::geographic(4326, (-1.0, 46.0), (0.02, 0.02));
    geo.vertical = vertical;
    write(
        path,
        w,
        h,
        Pixels::F32(&values),
        Compression::Deflate,
        Predictor::Float,
        Layout::Strips { rows: 16 },
        &geo,
    );
}

/// A geoid grid: a constant `n` metres over lon -2..8, lat 37..47.
fn write_geoid(path: &Path, n: f32, west: f64) {
    let (w, h) = (50u32, 50u32);
    let values = vec![n; (w * h) as usize];
    let geo = Geo::geographic(4326, (west, 47.0), (0.2, 0.2));
    write(
        path,
        w,
        h,
        Pixels::F32(&values),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &geo,
    );
}

/// The colours the imagery is painted with, by place.
fn colour(lon: f64, lat: f64) -> [u8; 3] {
    [
        ((lon + 20.0) * 5.0).clamp(0.0, 255.0) as u8,
        ((lat - 20.0) * 6.0).clamp(0.0, 255.0) as u8,
        128,
    ]
}

/// Imagery over lon -20..30, lat 20..60 at 0.05°, painted by [`colour`].
fn write_ortho(path: &Path) {
    let (w, h) = (1000u32, 800u32);
    let bytes: Vec<u8> = (0..h)
        .flat_map(|r| {
            (0..w).flat_map(move |c| {
                let (lon, lat) = (
                    -20.0 + (f64::from(c) + 0.5) * 0.05,
                    60.0 - (f64::from(r) + 0.5) * 0.05,
                );
                colour(lon, lat)
            })
        })
        .collect();
    let geo = Geo::geographic(4326, (-20.0, 60.0), (0.05, 0.05));
    write(
        path,
        w,
        h,
        Pixels::Rgb8(&bytes),
        Compression::Lzw,
        Predictor::Horizontal,
        Layout::Tiles { w: 64, h: 64 },
        &geo,
    );
}

fn description(
    extra_terrain: &str,
    extra_imagery: &str,
    terrain_inputs: &str,
    imagery_inputs: &str,
) -> String {
    format!(
        r#"
name = "synthetic"
[bounds]
west = 0.0
south = 43.0
east = 0.5
north = 43.5

[[layer]]
name = "terrain"
role = "terrain"
source = "a synthetic plane"
licence = "none: written by the test"
attribution = "the test"
min_level = 5
max_level = 6
inputs = {terrain_inputs}
{extra_terrain}

[[layer]]
name = "imagery"
role = "imagery"
source = "a synthetic gradient"
licence = "none: written by the test"
attribution = "the test"
min_level = 4
max_level = 6
inputs = {imagery_inputs}
{extra_imagery}
"#
    )
}

fn standard(dir: &Path) -> String {
    write_dem(&dir.join("dem.tif"), None);
    write_ortho(&dir.join("ortho.tif"));
    description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"ortho.tif\"]",
    )
}

fn options(jobs: usize) -> BakeOptions {
    BakeOptions {
        jobs,
        memory_bytes: 512 << 20,
        max_supersample: 2,
        jpeg_quality: 95,
    }
}

fn run(text: &str, base: &Path, out: &Path, jobs: usize) -> Result<BakeReport, String> {
    bake(text, base, out, &options(jobs))
}

fn rgb(bytes: &[u8]) -> image::RgbImage {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
        .expect("a JPEG tile")
        .to_rgb8()
}

/// Tile `(level, x, y)` of the web-mercator grid: the place of its pixel `(i, j)`.
fn place(level: u32, x: u64, y: u64, i: f64, j: f64) -> (f64, f64) {
    let n = f64::from(1u32 << level);
    let lon = (x as f64 + i / 256.0) / n * 360.0 - 180.0;
    let t = std::f64::consts::PI * (1.0 - 2.0 * (y as f64 + j / 256.0) / n);
    (lon, t.sinh().atan().to_degrees())
}

/// The tile of `level` that holds the place.
fn tile_at(level: u32, lon: f64, lat: f64) -> (u64, u64) {
    let n = f64::from(1u32 << level);
    let x = ((lon + 180.0) / 360.0 * n).floor() as u64;
    let phi = lat.to_radians();
    let y = ((1.0 - (phi.tan() + 1.0 / phi.cos()).ln() / std::f64::consts::PI) / 2.0 * n).floor()
        as u64;
    (x, y)
}

async fn imagery(dir: &Path, level: u32, x: u64, y: u64) -> Vec<u8> {
    let c = Corridor::open(dir, StageOptions::default())
        .await
        .expect("opens");
    match c.lookup(Role::Imagery, level, x, y).await {
        Lookup::Held { bytes, .. } => bytes.to_vec(),
        other => panic!("imagery {level}/{x}/{y}: {other:?}"),
    }
}

#[tokio::test]
async fn a_baked_corridor_opens_verified_and_holds_what_the_inputs_say() {
    let work = tempfile::tempdir().expect("dir");
    let text = standard(work.path());
    let out = tempfile::tempdir().expect("out");
    let report = run(&text, work.path(), out.path(), 2).expect("bakes");

    // Opens by the digest it was written under, every checksum verified.
    assert!(report.dir.ends_with(format!("synthetic/{}", report.digest)));
    let corridor = Corridor::open(&report.dir, StageOptions::default())
        .await
        .expect("opens");
    assert_eq!(corridor.spec.layers.len(), 2);

    // Every declared tile is held (the corridor is whole).
    for layer in &corridor.spec.layers {
        let role = layer.role;
        let mut declared = 0;
        for level in layer.min_level..=layer.max_level {
            for x in 0..(1u64 << (level + 1)) {
                for y in 0..(1u64 << level) {
                    if layer.declares(level, x, y) {
                        declared += 1;
                        let r = corridor.lookup(role, level, x, y).await;
                        assert!(
                            matches!(r, Lookup::Held { .. }),
                            "{role:?} {level}/{x}/{y}: {r:?}"
                        );
                    }
                }
            }
        }
        assert!(declared > 0);
        let report = report
            .layers
            .iter()
            .find(|l| l.name == layer.name)
            .expect("report");
        assert_eq!(report.tiles, declared as u64, "{}", layer.name);
    }

    // Imagery: a pixel of a tile is the colour painted at its place.
    let (lon, lat) = (0.25, 43.25);
    let (x, y) = tile_at(6, lon, lat);
    let tile = rgb(&imagery(&report.dir, 6, x, y).await);
    assert_eq!((tile.width(), tile.height()), (256, 256));
    let mut worst = 0i32;
    for (i, j) in [(10, 10), (128, 128), (200, 40), (30, 220), (250, 250)] {
        let (lo, la) = place(6, x, y, f64::from(i) + 0.5, f64::from(j) + 0.5);
        let want = colour(lo, la);
        let got = tile.get_pixel(i, j).0;
        for k in 0..3 {
            worst = worst.max((i32::from(got[k]) - i32::from(want[k])).abs());
        }
    }
    println!("imagery: worst colour error {worst} code values (JPEG quality 95, gradient)");
    assert!(worst <= 6, "worst colour error {worst}");

    // Terrain: a tile's heights are the plane's, to what a vertex can say.
    let rect = GeoRect::from_degrees(0.0, 43.0, 0.5, 43.5);
    for level in [5u32, 6] {
        let r = AvailabilityRange::covering(rect, level).expect("range");
        let analytic = HeightfieldSource::new(Plane, level);
        for ty in r.start_y..=r.end_y {
            for tx in r.start_x..=r.end_x {
                let Lookup::Held { bytes, .. } =
                    corridor.lookup(Role::Terrain, level, tx, ty).await
                else {
                    panic!("terrain {level}/{tx}/{ty} is not held");
                };
                let got = tuile_terrain::decode(&bytes).expect("quantized mesh");
                let want = tuile_terrain::decode(
                    &analytic
                        .tile(tuile_terrain::TileCoord::new(level, tx, ty))
                        .expect("tile"),
                )
                .expect("quantized mesh");
                assert!(got.normals.is_some(), "octvertexnormals");
                assert!(
                    (got.header.min_height - want.header.min_height).abs() < 0.05
                        && (got.header.max_height - want.header.max_height).abs() < 0.05,
                    "terrain {level}/{tx}/{ty}: heights {}..{} against the plane's {}..{}",
                    got.header.min_height,
                    got.header.max_height,
                    want.header.min_height,
                    want.header.max_height
                );
            }
        }
    }
}

/// Two bakes of the same inputs write the same bytes, whatever the number of
/// workers and so whatever the order the tiles were finished in.
#[test]
fn two_bakes_of_the_same_inputs_are_byte_identical_whatever_the_workers() {
    let work = tempfile::tempdir().expect("dir");
    let text = standard(work.path());
    let (a, b) = (
        tempfile::tempdir().expect("a"),
        tempfile::tempdir().expect("b"),
    );
    let first = run(&text, work.path(), a.path(), 1).expect("bakes");
    let second = run(&text, work.path(), b.path(), 4).expect("bakes");
    assert_eq!(first.digest, second.digest);
    for file in ["corridor.toml", "terrain.pmtiles", "imagery.pmtiles"] {
        let (x, y) = (
            std::fs::read(first.dir.join(file)).expect("first"),
            std::fs::read(second.dir.join(file)).expect("second"),
        );
        assert!(!x.is_empty());
        assert_eq!(x, y, "{file} differs between 1 and 4 workers");
    }
    for (l, m) in first.layers.iter().zip(&second.layers) {
        assert_eq!(l.sha256, m.sha256);
    }
}

/// A parent is the 2 × 2 mean of its children: the pyramid is the pixels
/// averaged, not a picture taken again.
#[tokio::test]
async fn a_parent_tile_is_the_mean_of_its_four_children() {
    let work = tempfile::tempdir().expect("dir");
    let text = standard(work.path());
    let out = tempfile::tempdir().expect("out");
    let report = run(&text, work.path(), out.path(), 2).expect("bakes");
    let (px, py) = tile_at(5, 0.25, 43.25);
    let parent = rgb(&imagery(&report.dir, 5, px, py).await);
    let corridor = Corridor::open(&report.dir, StageOptions::default())
        .await
        .expect("opens");
    let mut checked = 0;
    for (q, (dx, dy)) in [(0u64, 0u64), (1, 0), (0, 1), (1, 1)]
        .into_iter()
        .enumerate()
    {
        let (cx, cy) = (2 * px + dx, 2 * py + dy);
        // The corridor declares only the children that touch its bounds; a
        // child outside them is still built, but not served.
        let Lookup::Held { bytes, .. } = corridor.lookup(Role::Imagery, 6, cx, cy).await else {
            continue;
        };
        let child = rgb(&bytes);
        let (ox, oy) = ((q as u32 % 2) * 128, (q as u32 / 2) * 128);
        let mut worst = 0i32;
        for j in (0..128).step_by(9) {
            for i in (0..128).step_by(9) {
                for k in 0..3 {
                    let m: i32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                        .iter()
                        .map(|(a, b)| i32::from(child.get_pixel(2 * i + a, 2 * j + b).0[k]))
                        .sum::<i32>();
                    let want = (m + 2) / 4;
                    let got = i32::from(parent.get_pixel(ox + i, oy + j).0[k]);
                    worst = worst.max((got - want).abs());
                }
            }
        }
        println!("child {q}: parent against the mean of its pixels, worst {worst} code values");
        assert!(worst <= 6, "child {q}: {worst}");
        checked += 1;
    }
    assert!(checked >= 1, "at least one child is served");
}

fn solid(path: &Path, colour: [u8; 3], origin: (f64, f64), size: (u32, u32), pixel: f64) {
    let bytes: Vec<u8> = (0..size.0 * size.1).flat_map(|_| colour).collect();
    let geo = Geo::geographic(4326, origin, (pixel, pixel));
    write(
        path,
        size.0,
        size.1,
        Pixels::Rgb8(&bytes),
        Compression::Deflate,
        Predictor::None,
        Layout::Strips { rows: 8 },
        &geo,
    );
}

/// Per pixel, the first input that covers it: a red patch listed before a
/// blue background shows over it and only over it, and the tile has no hole.
#[tokio::test]
async fn per_pixel_the_first_input_that_covers_it_wins() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), None);
    // Red over lon 0.5..3.5, lat 42..44; blue over everything the tiles need.
    solid(
        &work.path().join("red.tif"),
        [220, 10, 10],
        (0.5, 44.0),
        (600, 400),
        0.005,
    );
    solid(
        &work.path().join("blue.tif"),
        [10, 10, 220],
        (-20.0, 60.0),
        (1000, 800),
        0.05,
    );
    let text = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"red.tif\", \"blue.tif\"]",
    );
    let out = tempfile::tempdir().expect("out");
    let report = run(&text, work.path(), out.path(), 2).expect("bakes");
    let (x, y) = tile_at(6, 0.3, 43.2);
    let tile = rgb(&imagery(&report.dir, 6, x, y).await);
    let (mut red, mut blue, mut other) = (0, 0, 0);
    for j in (0..256).step_by(4) {
        for i in (0..256).step_by(4) {
            let (lon, lat) = place(6, x, y, f64::from(i) + 0.5, f64::from(j) + 0.5);
            let p = tile.get_pixel(i, j).0;
            let inside = (0.6..3.4).contains(&lon) && (42.1..43.9).contains(&lat);
            let outside = !(0.4..3.6).contains(&lon) || !(41.9..44.1).contains(&lat);
            if p[0] > 150 && p[2] < 80 {
                red += 1;
                assert!(!outside, "red outside the patch at {lon},{lat}");
            } else if p[2] > 150 && p[0] < 80 {
                blue += 1;
                assert!(!inside, "blue inside the patch at {lon},{lat}");
            } else {
                other += 1;
            }
        }
    }
    println!("tile {x}/{y}: {red} red, {blue} blue, {other} blended at the patch's edge");
    assert!(
        red > 100 && blue > 100,
        "the patch and the background both show"
    );
    assert!(other < 100, "only the patch's edge is blended: {other}");
}

#[test]
fn a_pixel_no_input_covers_refuses_the_bake_naming_the_tile() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), None);
    // Covers the corridor but not the whole tiles around it.
    solid(
        &work.path().join("small.tif"),
        [1, 2, 3],
        (-0.5, 44.0),
        (400, 300),
        0.005,
    );
    let text = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"small.tif\"]",
    );
    let out = tempfile::tempdir().expect("out");
    let e = run(&text, work.path(), out.path(), 2).expect_err("a hole is refused");
    assert!(
        e.contains("imagery") && e.contains("cannot be baked whole") && e.contains("/"),
        "{e}"
    );
    assert!(e.contains("no input covers lon"), "{e}");
    assert!(
        !out.path()
            .join("corridors/synthetic")
            .read_dir()
            .map_or(false, |mut d| d.next().is_some()),
        "nothing is left behind"
    );
}

#[test]
fn a_dem_that_does_not_cover_the_tiles_refuses_the_bake_naming_the_tile() {
    let work = tempfile::tempdir().expect("dir");
    write_ortho(&work.path().join("ortho.tif"));
    // A DEM over the corridor only: the level-5 tiles reach past it.
    let (w, h) = (60u32, 60u32);
    let values = vec![100.0f32; (w * h) as usize];
    let mut geo = Geo::geographic(4326, (-0.1, 43.6), (0.01, 0.01));
    geo.vertical = None;
    write(
        &work.path().join("dem.tif"),
        w,
        h,
        Pixels::F32(&values),
        Compression::None,
        Predictor::None,
        Layout::Strips { rows: 10 },
        &geo,
    );
    let text = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"ortho.tif\"]",
    );
    let out = tempfile::tempdir().expect("out");
    let e = run(&text, work.path(), out.path(), 2).expect_err("refused");
    assert!(
        e.contains("terrain layer terrain")
            && e.contains("cannot be baked whole")
            && e.contains("no DEM input covers"),
        "{e}"
    );
}

/// The vertical reference is stated, converted or refused; never assumed.
#[test]
fn heights_are_never_taken_for_ellipsoidal_in_silence() {
    let work = tempfile::tempdir().expect("dir");
    write_ortho(&work.path().join("ortho.tif"));
    write_dem(&work.path().join("dem.tif"), None);
    let out = tempfile::tempdir().expect("out");
    let go = |terrain_extra: &str| {
        let text = description(terrain_extra, "", "[\"dem.tif\"]", "[\"ortho.tif\"]");
        run(&text, work.path(), out.path(), 2)
    };

    let e = go("").expect_err("not stated");
    assert!(e.contains("`vertical` is not stated"), "{e}");

    let e = go("vertical = \"egm2008\"").expect_err("no geoid");
    assert!(
        e.contains("need `geoid`") && e.contains("never written off by the geoid in silence"),
        "{e}"
    );

    let e = go("vertical = \"ellipsoidal\"\ngeoid = \"n.tif\"")
        .expect_err("a geoid for ellipsoidal heights");
    assert!(e.contains("geoid grid for ellipsoidal heights"), "{e}");

    let e = go("vertical = \"mean sea level\"").expect_err("unknown");
    assert!(e.contains("not read"), "{e}");

    // A file that says it is orthometric, described as ellipsoidal.
    write_dem(&work.path().join("dem.tif"), Some(3855));
    let e = go("vertical = \"ellipsoidal\"").expect_err("mismatch");
    assert!(
        e.contains("never reinterpreted") && e.contains("3855"),
        "{e}"
    );

    // And one the bake cannot place.
    write_dem(&work.path().join("dem.tif"), Some(5703));
    let e = go("vertical = \"ellipsoidal\"").expect_err("unknown vertical");
    assert!(e.contains("EPSG:5703"), "{e}");
}

/// Orthometric heights plus the undulation: the tile's heights move by it.
#[tokio::test]
async fn an_orthometric_dem_is_lifted_by_the_geoid_grid_it_is_given() {
    let work = tempfile::tempdir().expect("dir");
    write_ortho(&work.path().join("ortho.tif"));
    write_dem(&work.path().join("dem.tif"), None);
    write_geoid(&work.path().join("n.tif"), 50.0, -2.0);
    let flat = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"ortho.tif\"]",
    );
    let lifted = description(
        "vertical = \"egm2008\"\ngeoid = \"n.tif\"",
        "",
        "[\"dem.tif\"]",
        "[\"ortho.tif\"]",
    );
    let (a, b) = (
        tempfile::tempdir().expect("a"),
        tempfile::tempdir().expect("b"),
    );
    // The DEM states nothing about its heights, the description says they are
    // above the geoid: that is the owner's statement, taken as one.
    let first = run(&flat, work.path(), a.path(), 2).expect("bakes");
    let second = run(&lifted, work.path(), b.path(), 2).expect("bakes");
    let rect = GeoRect::from_degrees(0.0, 43.0, 0.5, 43.5);
    let r = AvailabilityRange::covering(rect, 5).expect("range");
    let min = |dir: &Path| {
        let dir = dir.to_owned();
        async move {
            let c = Corridor::open(&dir, StageOptions::default())
                .await
                .expect("opens");
            let Lookup::Held { bytes, .. } = c.lookup(Role::Terrain, 5, r.start_x, r.start_y).await
            else {
                panic!("held");
            };
            let h = tuile_terrain::decode(&bytes).expect("decode").header;
            (h.min_height, h.max_height)
        }
    };
    let (m0, x0) = min(&first.dir).await;
    let (m1, x1) = min(&second.dir).await;
    assert!(
        (m1 - m0 - 50.0).abs() < 0.1 && (x1 - x0 - 50.0).abs() < 0.1,
        "{m0}..{x0} then {m1}..{x1}"
    );
    assert_ne!(first.digest, second.digest);
}

#[test]
fn a_geoid_grid_that_does_not_cover_the_tile_refuses_the_bake() {
    let work = tempfile::tempdir().expect("dir");
    write_ortho(&work.path().join("ortho.tif"));
    write_dem(&work.path().join("dem.tif"), None);
    // Starts east of the corridor.
    write_geoid(&work.path().join("n.tif"), 50.0, 2.0);
    let text = description(
        "vertical = \"egm2008\"\ngeoid = \"n.tif\"",
        "",
        "[\"dem.tif\"]",
        "[\"ortho.tif\"]",
    );
    let out = tempfile::tempdir().expect("out");
    let e = run(&text, work.path(), out.path(), 2).expect_err("refused");
    assert!(e.contains("the geoid grid does not cover"), "{e}");
}

/// Imagery delivered in Lambert-93 lands where the projection puts it.
#[tokio::test]
async fn projected_imagery_lands_where_its_projection_puts_it() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), None);
    // Painted by Lambert-93 x and y: red by easting, green by northing.
    let crs = tuile_bench::crs::Crs::from_epsg(2154).expect("2154");
    // The plane box of the whole lon/lat box the level-4 tile reaches
    // (lon 0..22.5, lat 41..56), by its border points, plus a margin.
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for i in 0..=34 {
        for j in 0..=24 {
            let (x, y) = crs.forward(-8.0 + f64::from(i), 36.0 + f64::from(j));
            xs.push(x);
            ys.push(y);
        }
    }
    let fold = |v: &[f64], f: fn(f64, f64) -> f64, init: f64| v.iter().copied().fold(init, f);
    let (west, east) = (
        fold(&xs, f64::min, f64::MAX) - 20_000.0,
        fold(&xs, f64::max, f64::MIN) + 20_000.0,
    );
    let (south, north) = (
        fold(&ys, f64::min, f64::MAX) - 20_000.0,
        fold(&ys, f64::max, f64::MIN) + 20_000.0,
    );
    let px = 5_000.0;
    let (w, h) = (
        ((east - west) / px).ceil() as u32,
        ((north - south) / px).ceil() as u32,
    );
    let paint = |x: f64, y: f64| -> [u8; 3] {
        [
            ((x - west) / (east - west) * 255.0) as u8,
            ((y - south) / (north - south) * 255.0) as u8,
            90,
        ]
    };
    let bytes: Vec<u8> = (0..h)
        .flat_map(|r| {
            (0..w).flat_map(move |c| {
                paint(
                    west + (f64::from(c) + 0.5) * px,
                    north - (f64::from(r) + 0.5) * px,
                )
            })
        })
        .collect();
    let geo = Geo::projected(2154, (west, north), (px, px));
    write(
        &work.path().join("lambert.tif"),
        w,
        h,
        Pixels::Rgb8(&bytes),
        Compression::Deflate,
        Predictor::None,
        Layout::Strips { rows: 16 },
        &geo,
    );
    let text = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"lambert.tif\"]",
    );
    let out = tempfile::tempdir().expect("out");
    let report = run(&text, work.path(), out.path(), 2).expect("bakes");
    let (x, y) = tile_at(6, 0.25, 43.25);
    let tile = rgb(&imagery(&report.dir, 6, x, y).await);
    let mut worst = 0i32;
    for (i, j) in [(8, 8), (128, 128), (240, 30), (40, 230), (250, 250)] {
        let (lon, lat) = place(6, x, y, f64::from(i) + 0.5, f64::from(j) + 0.5);
        let (px_, py_) = crs.forward(lon, lat);
        let want = paint(px_, py_);
        let got = tile.get_pixel(i, j).0;
        for k in 0..3 {
            worst = worst.max((i32::from(got[k]) - i32::from(want[k])).abs());
        }
    }
    println!("lambert imagery: worst colour error {worst} code values");
    assert!(worst <= 8, "worst {worst}");
}

#[test]
fn what_the_reader_does_not_take_refuses_the_bake_naming_the_file() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), None);
    std::fs::write(
        work.path().join("ortho.jp2"),
        [0u8, 0, 0, 12, b'j', b'P', b' ', b' ', 13, 10, 0x87, 10],
    )
    .expect("write");
    let text = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"ortho.jp2\"]",
    );
    let out = tempfile::tempdir().expect("out");
    let e = run(&text, work.path(), out.path(), 1).expect_err("refused");
    assert!(
        e.contains("ortho.jp2") && e.contains("JPEG 2000") && e.contains("GeoTIFF only"),
        "{e}"
    );
}

#[test]
fn a_description_the_bake_cannot_read_is_refused() {
    let work = PathBuf::from(".");
    let out = tempfile::tempdir().expect("out");
    for (text, what) in [
        ("name = \"x\"\nsurprise = 1\n", "unknown field"),
        (
            &description("vertical = \"ellipsoidal\"", "", "[]", "[\"a.tif\"]"),
            "no inputs",
        ),
    ] {
        assert!(run(text, &work, out.path(), 1).is_err(), "{what}");
    }
    let layer_levels = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"a.tif\"]",
        "[\"a.tif\"]",
    )
    .replace(
        "max_level = 6\ninputs = [\"a.tif\"]\nvertical",
        "max_level = 31\ninputs = [\"a.tif\"]\nvertical",
    );
    let e = run(&layer_levels, &work, out.path(), 1).expect_err("levels");
    assert!(e.contains("not within 0..=30"), "{e}");
}

#[test]
fn a_memory_bound_under_the_workers_floor_is_refused_and_the_split_is_derived() {
    let mut o = BakeOptions {
        jobs: 4,
        memory_bytes: 8 << 20,
        ..BakeOptions::default()
    };
    let e = plan_memory(&o, 3, 8).expect_err("under the floor");
    assert!(
        e.contains("under what 4 workers need") && e.contains("lower --jobs"),
        "{e}"
    );
    o.memory_bytes = 256 << 20;
    let plan = plan_memory(&o, 4, 8).expect("fits");
    // (3 × 8 + 3) tiles of 192 KiB and a megabyte, for each of 4 workers.
    assert_eq!(plan.per_job_bytes, 27 * 196_608 + (1 << 20));
    assert_eq!(plan.cache_pool_bytes, (256 << 20) - 4 * plan.per_job_bytes);
    assert_eq!(plan.cache_per_input_bytes, plan.cache_pool_bytes / 4);
}

/// An output pixel stands for the ground it covers: an input finer than the
/// output is averaged over it, not read at one point. The same bake with the
/// supersampling at one sample shows the stripes the averaging removes.
#[tokio::test(flavor = "multi_thread")]
async fn an_input_finer_than_the_output_is_averaged_over_each_pixel() {
    let work = tempfile::tempdir().expect("dir");
    write_dem(&work.path().join("dem.tif"), None);
    // Stripes one pixel wide over lon 0..22.5, lat 41..56 and a margin, at
    // 0.0125 degrees: the level-6 tile's pixel (0.022 degrees) covers 1.76 of them.
    let (w, h) = (2000u32, 1300u32);
    let bytes: Vec<u8> = (0..h)
        .flat_map(|_| (0..w).flat_map(|c| if c % 2 == 0 { [0u8; 3] } else { [255u8; 3] }))
        .collect();
    let geo = Geo::geographic(4326, (-1.0, 57.0), (0.0125, 0.0125));
    write(
        &work.path().join("stripes.tif"),
        w,
        h,
        Pixels::Rgb8(&bytes),
        Compression::Deflate,
        Predictor::None,
        Layout::Strips { rows: 16 },
        &geo,
    );
    let text = description(
        "vertical = \"ellipsoidal\"",
        "",
        "[\"dem.tif\"]",
        "[\"stripes.tif\"]",
    );
    let spread = |samples: u32| {
        let out = tempfile::tempdir().expect("out");
        let report = bake(
            &text,
            work.path(),
            out.path(),
            &BakeOptions {
                max_supersample: samples,
                ..options(2)
            },
        )
        .expect("bakes");
        let rt = tokio::runtime::Handle::current();
        let (x, y) = tile_at(6, 0.3, 43.2);
        let bytes = tokio::task::block_in_place(|| rt.block_on(imagery(&report.dir, 6, x, y)));
        let tile = rgb(&bytes);
        let values: Vec<f64> = (0..256)
            .map(|i| f64::from(tile.get_pixel(i, 128).0[0]))
            .collect();
        let mean = values.iter().sum::<f64>() / 256.0;
        (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 256.0).sqrt()
    };
    let (averaged, point) = (spread(2), spread(1));
    println!(
        "stripes: spread {averaged:.1} averaged over 2 x 2 samples, {point:.1} read at a point"
    );
    assert!(
        averaged < 0.8 * point,
        "averaging smooths: {averaged} against {point}"
    );
}
