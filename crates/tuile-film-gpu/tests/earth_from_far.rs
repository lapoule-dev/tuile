// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The whole Earth seen from far, on a real GPU.
//!
//! From tens of thousands of kilometres the selection holds the first
//! levels of the ellipsoid's tiles, whose quads are 5.6° across. The ground
//! is prepared as the render service prepares it (skirts kept, smoothed into
//! geometry) and drawn under the physical atmosphere: a sea of one colour,
//! lit from the side. Nothing on it varies at the pitch of the mesh, so
//! nothing may show at that pitch in the picture.
//!
//! The measure is `coarse_ground.rs`'s: the spread of the picture's luma
//! once what varies smoothly across it is taken away, here over a box at
//! the middle of the disc.
//!
//! Skipped when the machine has no adapter; `TUILE_REQUIRE_GPU=1` turns the
//! skip into a failure.

use glam::DVec3;
use image::{ImageBuffer, Luma};
use tuile_atmosphere::AtmosphereParams;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_film::ground::{prepared, Prepare};
use tuile_film::smoothing::{Smooth, DEFAULT_BOUND_M};
use tuile_film::{BakedView, FrameCamera, Look, Mesh, TileKey};
use tuile_film_gpu::{FilmGpu, Settings, TileMesh};
use tuile_terrain::{Ellipsoid, GeographicTilingScheme, TileCoord};

const WIDTH: u32 = 512;
const HEIGHT: u32 = 384;

/// The eye's height over the ground, in metres.
const EYE_HEIGHT_M: f64 = 30_000_000.0;

/// The vertical field of view: the disc some 150 pixels in radius, a quad
/// of a root tile some 14 pixels across at its middle.
const FOVY_RAD: f64 = 0.45;

/// A dark sea, as the imagery has one.
const SEA: [u8; 3] = [14, 36, 52];

/// Blur for the measure: under half a quad's pitch at the disc's middle.
const SIGMA: f32 = 6.0;

/// Half the side of the box measured, in pixels, about the disc's middle:
/// well inside the limb, which the blur must not read.
const HALF_BOX: u32 = 64;

/// The most the pattern may be, in 8-bit levels: about what quantising a
/// smooth picture leaves (`coarse_ground.rs` measured 0.19 there).
const MOST_PATTERN: f64 = 0.6;

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let found = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("earth from far test"),
                ..Default::default()
            })
            .await
            .ok()
    });
    if found.is_none() {
        assert!(
            std::env::var("TUILE_REQUIRE_GPU").is_err(),
            "TUILE_REQUIRE_GPU is set and there is no usable adapter"
        );
        eprintln!("SKIP: no adapter");
    }
    found
}

fn le<T: Copy + bytemuck::Pod>(v: &[T]) -> Vec<u8> {
    bytemuck::cast_slice(v).to_vec()
}

/// One of the ellipsoid's tiles as a film is handed it: its terrain tile
/// made ground (`tuile_terrain::to_ground`), as `from_store::terrain_mesh`
/// makes it.
fn ellipsoid_mesh(coord: TileCoord) -> Mesh {
    let quantized = tuile_terrain::decode(&Ellipsoid::tile(coord)).expect("decode");
    let rect = GeographicTilingScheme::default().tile_rect(coord);
    let content = tuile_terrain::to_ground(&quantized, &rect);
    let built = content.meshes.first().expect("a mesh");
    let flat3 = |values: &[[f32; 3]]| le(&values.iter().flatten().copied().collect::<Vec<_>>());
    Mesh {
        origin_ecef: content.local_origin_ecef.to_array(),
        positions: flat3(&built.positions),
        normals: built.normals.as_deref().map(flat3).unwrap_or_default(),
        uvs: built
            .uvs
            .as_deref()
            .map(|uvs| le(&uvs.iter().flatten().copied().collect::<Vec<_>>()))
            .unwrap_or_default(),
        indices: le(&built.indices),
        index_count: built.indices.len() as u32,
        base_color_factor: [1.0; 4],
        water: None,
    }
}

/// The two root tiles of the ellipsoid, prepared as `smooth` says, entered
/// with a texture of one colour.
fn enter_the_roots(film: &mut FilmGpu, smooth: Smooth) -> Vec<TileKey> {
    let mut keys = Vec::new();
    for x in 0..2 {
        let (mesh, _) = prepared(
            ellipsoid_mesh(TileCoord::new(0, x, 0)),
            Prepare {
                skirts: true,
                smooth,
            },
        );
        let texture = film.create_albedo(4, 4);
        film.write_rgba(&texture, &[SEA[0], SEA[1], SEA[2], 255].repeat(16));
        let key = TileKey { id: x, drape: 0 };
        film.enter(
            key,
            &TileMesh {
                origin_ecef: mesh.origin_ecef,
                positions: &mesh.positions,
                normals: &mesh.normals,
                uvs: &mesh.uvs,
                indices: &mesh.indices,
                index_count: mesh.index_count,
                base_color_factor: mesh.base_color_factor,
            },
            Some(texture),
        )
        .expect("enter");
        keys.push(key);
    }
    keys
}

fn unit_towards(lon_deg: f64, lat_deg: f64) -> DVec3 {
    geodetic_to_ecef(Geodetic {
        lon: lon_deg.to_radians(),
        lat: lat_deg.to_radians(),
        height: 0.0,
    })
    .normalize()
}

/// From `EYE_HEIGHT_M` over `lon_deg`, `lat_deg`, towards the Earth's
/// centre, north up.
fn from_far(lon_deg: f64, lat_deg: f64) -> BakedView {
    let eye = geodetic_to_ecef(Geodetic {
        lon: lon_deg.to_radians(),
        lat: lat_deg.to_radians(),
        height: EYE_HEIGHT_M,
    });
    let direction = -eye.normalize();
    let up = (DVec3::Z - direction * DVec3::Z.dot(direction)).normalize();
    BakedView {
        position: eye.to_array(),
        direction: direction.to_array(),
        up: up.to_array(),
        viewport_px: [f64::from(WIDTH), f64::from(HEIGHT)],
        fovy_rad: FOVY_RAD,
    }
}

fn draw(film: &mut FilmGpu, view: &BakedView, selection: &[TileKey]) -> image::RgbaImage {
    let aspect = (view.viewport_px[0] / view.viewport_px[1]) as f32;
    let camera = FrameCamera::of(view, aspect);
    let encoder = film.render(&camera, selection).expect("render");
    film.queue().submit([encoder.finish()]);
    let texture = film.output().clone();
    let size = texture.size();
    let row = size.width * 4;
    let padded = row.div_ceil(256) * 256;
    let buffer = film.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(padded * size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = film.device().create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(size.height),
            },
        },
        size,
    );
    film.queue().submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    film.device()
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let bytes = slice.get_mapped_range().expect("map range").to_vec();
    let rgba: Vec<u8> = bytes
        .chunks(padded as usize)
        .flat_map(|r| r[..row as usize].to_vec())
        .collect();
    image::RgbaImage::from_raw(size.width, size.height, rgba).expect("image")
}

fn save(picture: &image::RgbaImage, name: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
    std::fs::create_dir_all(&dir).expect("create test-renders");
    let path = dir.join(name);
    picture.save(&path).expect("save png");
    eprintln!("written to {}", path.display());
}

/// The spread of the picture's luma less its Gaussian blur of `SIGMA`
/// pixels over the box `HALF_BOX` about the picture's middle, and the box's
/// mean luma — in 8-bit levels, Rec. 709's weights on the stored values.
fn pattern(picture: &image::RgbaImage) -> (f64, f64) {
    let (width, height) = picture.dimensions();
    let luma: ImageBuffer<Luma<f32>, Vec<f32>> = ImageBuffer::from_fn(width, height, |x, y| {
        let [r, g, b, _] = picture.get_pixel(x, y).0.map(f32::from);
        Luma([0.2126 * r + 0.7152 * g + 0.0722 * b])
    });
    let smooth = image::imageops::blur(&luma, SIGMA);
    let (cx, cy) = (width / 2, height / 2);
    let (mut n, mut sum, mut sum_sq, mut level) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for y in cy - HALF_BOX..cy + HALF_BOX {
        for x in cx - HALF_BOX..cx + HALF_BOX {
            let at = luma.get_pixel(x, y).0[0];
            let fine = f64::from(at - smooth.get_pixel(x, y).0[0]);
            n += 1.0;
            sum += fine;
            sum_sq += fine * fine;
            level += f64::from(at);
        }
    }
    let mean = sum / n;
    ((sum_sq / n - mean * mean).max(0.0).sqrt(), level / n)
}

/// The sea of the ellipsoid's root tiles, seen whole from 30 000 km through
/// the physical atmosphere, the sun 30° west of the eye: its ground as the
/// render service prepares it, and as it comes, and with normals alone —
/// none shows the mesh.
///
/// Measured on lavapipe with the new vertices of the ground smoothed into
/// geometry left on their chords — up to 15 km under the ground, which the
/// air took for ground: a lattice of the quads at 3.90 levels, the disc's
/// mean luma 119; as the ground comes, 0.42; with normals alone, 0.23 (both
/// a mean of 103).
#[test]
fn the_whole_earth_from_far_shows_no_lattice_of_its_tiles() {
    let look = Look {
        to_sun: unit_towards(-20.0, 15.0).as_vec3(),
        atmosphere: Some(AtmosphereParams::default()),
        ..Look::default()
    };
    let preparations = [
        (
            "geometry",
            Smooth::Geometry {
                bound: DEFAULT_BOUND_M,
            },
        ),
        ("off", Smooth::Off),
        ("shading", Smooth::Shading),
    ];
    let mut failed = Vec::new();
    for (name, smooth) in preparations {
        let Some((device, queue)) = device() else {
            return;
        };
        let mut film = FilmGpu::new(
            device,
            queue,
            Settings {
                width: WIDTH,
                height: HEIGHT,
                supersample: 1,
                look,
            },
        );
        let keys = enter_the_roots(&mut film, smooth);
        let drawn = draw(&mut film, &from_far(10.0, 15.0), &keys);
        save(&drawn, &format!("film-earth-from-far-{name}.png"));
        let (spread, level) = pattern(&drawn);
        eprintln!("{name}: pattern {spread:.3} levels over a mean luma of {level:.1}");
        assert!(
            level > 20.0,
            "{name}: the sea is drawn, lit: mean luma {level}"
        );
        if spread >= MOST_PATTERN {
            failed.push(format!("{name}: a pattern of {spread:.3} levels"));
        }
    }
    assert!(
        failed.is_empty(),
        "the tiles' mesh shows through the air: {}",
        failed.join("; ")
    );
}

/// The picture's mean luma, its luma in the top-left corner (space), and
/// the share of its pixels at white — 8-bit levels, as `pattern`.
fn levels(picture: &image::RgbaImage) -> (f64, f64, f64) {
    let luma = |p: &image::Rgba<u8>| {
        let [r, g, b, _] = p.0.map(f64::from);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let n = f64::from(picture.width() * picture.height());
    let mean = picture.pixels().map(luma).sum::<f64>() / n;
    let white = picture.pixels().filter(|p| luma(p) > 250.0).count() as f64 / n;
    (mean, luma(picture.get_pixel(4, 4)), white)
}

/// From 30 000 km over the night side — 10° E, 30° N at 23:00 UTC in June,
/// the sun out of the frame, 54° off its axis and not behind the planet —
/// a camera shows space dark and does not saturate at its own exposure,
/// and brightens as its exposure is raised. The glare of a lens is the
/// light of the image it forms spread about: a sun outside the field forms
/// none.
///
/// Measured on lavapipe with the glare of the sun out of the frame drawn
/// whole: 92.5 % of the frame at white at exposures 0 and +3, space at 251
/// levels, the frame unmoved by the exposure; without any glare, a mean
/// luma of 28, space at 8, none at white.
#[test]
fn the_night_side_from_far_is_dark_space_and_answers_its_exposure() {
    let to_sun = unit_towards(-165.0, 23.44).as_vec3();
    let mut drawn = Vec::new();
    for (glare, exposure) in [(1.0, 0.0), (1.0, 3.0), (1.0, 6.0), (0.0, 0.0), (0.0, 6.0)] {
        let look = Look {
            to_sun,
            atmosphere: Some(AtmosphereParams::default()),
            exposure_ev: exposure,
            glare,
            ..Look::default()
        };
        let Some((device, queue)) = device() else {
            return;
        };
        let mut film = FilmGpu::new(
            device,
            queue,
            Settings {
                width: WIDTH,
                height: HEIGHT,
                supersample: 1,
                look,
            },
        );
        let keys = enter_the_roots(
            &mut film,
            Smooth::Geometry {
                bound: DEFAULT_BOUND_M,
            },
        );
        let picture = draw(&mut film, &from_far(10.0, 30.0), &keys);
        save(
            &picture,
            &format!("film-night-from-far-glare{glare}-ev{exposure}.png"),
        );
        let (mean, space, white) = levels(&picture);
        eprintln!(
            "glare {glare}, exposure {exposure:+}: mean luma {mean:.1}, space {space:.1}, \
             {:.1} % at white",
            100.0 * white
        );
        drawn.push((glare, exposure, mean, space, white));
    }
    for &(glare, exposure, mean, space, white) in drawn.iter().filter(|d| d.1 == 0.0) {
        assert!(
            space < 40.0 && white < 0.01,
            "glare {glare}, exposure {exposure:+}: space at {space:.1}, {:.1} % of the \
             frame at white (mean {mean:.1})",
            100.0 * white
        );
    }
    let lens = &drawn[..3];
    for pair in lens.windows(2) {
        assert!(
            pair[1].2 > pair[0].2 + 1.0,
            "raising the exposure from {:+} to {:+} brightens the frame: mean {:.1} → {:.1}",
            pair[0].1,
            pair[1].1,
            pair[0].2,
            pair[1].2
        );
    }
}

/// From 30 000 km, looking away from the Earth, the sun led across the
/// frame's right edge two pixels a frame: its glare fades as its disc leaves
/// the picture, by no more a frame than the share of the disc a step is —
/// its pixels over the disc's width in pixels, `2 ρ / θ` for a disc of angular
/// radius ρ and pixels θ across — and once the disc is out, nothing of it
/// is left. Read where the glare is, a quarter of the frame across.
#[test]
fn a_sun_leaving_the_frame_takes_its_glare_with_it_continuously() {
    let eye = geodetic_to_ecef(Geodetic {
        lon: 10f64.to_radians(),
        lat: 15f64.to_radians(),
        height: EYE_HEIGHT_M,
    });
    let fwd = eye.normalize();
    let up = (DVec3::Z - fwd * DVec3::Z.dot(fwd)).normalize();
    let right = fwd.cross(up);
    let half_tan = (FOVY_RAD / 2.0).tan();
    let aspect = f64::from(WIDTH) / f64::from(HEIGHT);
    let view = BakedView {
        position: eye.to_array(),
        direction: fwd.to_array(),
        up: up.to_array(),
        viewport_px: [f64::from(WIDTH), f64::from(HEIGHT)],
        fovy_rad: FOVY_RAD,
    };
    // The sun `k` pixels right of the frame's right edge, on its middle row.
    let sun_at = |k: f64| {
        let x = 1.0 + 2.0 * k / f64::from(WIDTH);
        (fwd + right * (x * half_tan * aspect))
            .normalize()
            .as_vec3()
    };
    let read = |glare: f32, k: f64| -> Option<f64> {
        let (device, queue) = device()?;
        let look = Look {
            to_sun: sun_at(k),
            atmosphere: Some(AtmosphereParams::default()),
            glare,
            ..Look::default()
        };
        let mut film = FilmGpu::new(
            device,
            queue,
            Settings {
                width: WIDTH,
                height: HEIGHT,
                supersample: 1,
                look,
            },
        );
        let picture = draw(&mut film, &view, &[]);
        let [r, g, b, _] = picture
            .get_pixel(3 * WIDTH / 4, HEIGHT / 2)
            .0
            .map(f64::from);
        Some(0.2126 * r + 0.7152 * g + 0.0722 * b)
    };
    let Some(none) = read(0.0, 0.0) else {
        return;
    };
    let steps: Vec<f64> = (-3..=4).map(|k| f64::from(2 * k)).collect();
    let mut levels = Vec::new();
    for &k in &steps {
        let level = read(1.0, k).expect("an adapter");
        eprintln!("sun {k:+} px past the edge: {level:.1} levels (no glare: {none:.1})");
        levels.push(level);
    }
    let inside = levels[0];
    assert!(
        inside > none + 5.0,
        "the glare of a sun in the frame shows: {inside:.1} against {none:.1}"
    );
    // The sun's disc in pixels across, at the frame's middle.
    let pixel = 2.0 * (FOVY_RAD / 2.0).tan() / f64::from(HEIGHT);
    let across = (2.0 * 0.004_652 / pixel).max(1.0);
    // The display's curve steepens a linear step by at most twice over the
    // range read here; and a level of rounding.
    let step = steps[1] - steps[0];
    let most = (inside - none) * 2.0 * step / across + 1.0;
    for (pair, k) in levels.windows(2).zip(&steps) {
        assert!(
            (pair[1] - pair[0]).abs() <= most,
            "from {k:+} px a step on: {:.1} → {:.1} levels, more than {most:.1}",
            pair[0],
            pair[1]
        );
    }
    let out = *levels.last().expect("levels");
    assert!(
        (out - none).abs() <= 1.0,
        "a sun out of the frame leaves no glare: {out:.1} against {none:.1}"
    );
}
