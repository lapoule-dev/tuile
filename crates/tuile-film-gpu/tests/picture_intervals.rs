// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film's pictures held by what they measure, never by a frozen copy.
//!
//! Each test draws a small scene whose physics is known — a textured
//! square, a Gaussian hill, a sun and a Moon aimed at with a long lens, the
//! sky over a sunset, ground running to the horizon — and holds a quantity
//! measured on what was drawn (a ratio of radiances, a fitted extinction, a
//! disc's area and place, a colour order) inside bounds that each carry
//! their reason: a law (Lambert's, Koschmieder's, the phase of the Moon), a
//! published value, or what the CPU air the tables are held to says.
//!
//! These replace the films and the hill frozen to the byte on one GPU
//! (`FROZEN_DEFAULT_FILM`, `FROZEN_ATMOSPHERE_FILM`, `FROZEN_DISCS_FILM`
//! and `tests/frozen/hill-*.png`): a frozen picture said that something
//! moved, never whether what moved was wrong, and held on one adapter
//! only. A bound holds on every adapter, the CI's software Vulkan included.
//!
//! Each frame drawn by a day or twilight test is also held to have no black
//! region: black ground is a bug, always.
//!
//! Every picture is written to `target/test-renders/` to be looked at.
//! Skipped when the machine has no adapter; `TUILE_REQUIRE_GPU=1` turns the
//! skip into a failure.

use glam::DVec3;
use tuile_atmosphere::hillaire::{LUT_RADIUS, SUN_ANGULAR_RADIUS};
use tuile_atmosphere::refraction::RefractionField;
use tuile_atmosphere::AtmosphereParams;
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};
use tuile_film::{BakedView, FrameCamera, FrameLight, Haze, Look, TileKey};
use tuile_film_gpu::{FilmGpu, Settings, TileMesh};

/// The equator's radius: null island's distance from the Earth's centre.
const A: f64 = tuile_core::geo::WGS84_A;

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let found = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("picture intervals"),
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

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn film(look: Look, supersample: u32) -> Option<FilmGpu> {
    let (device, queue) = device()?;
    Some(FilmGpu::new(
        device,
        queue,
        Settings {
            width: WIDTH,
            height: HEIGHT,
            supersample,
            look,
        },
    ))
}

/// Up at null island is +X; north +Z; east +Y. A sun `elevation` degrees
/// up, due south.
fn sun_at(elevation: f64) -> DVec3 {
    let e = elevation.to_radians();
    DVec3::new(e.sin(), 0.0, -e.cos())
}

fn look(elevation: f64, atmosphere: bool) -> Look {
    Look {
        to_sun: sun_at(elevation).as_vec3(),
        atmosphere: atmosphere.then(AtmosphereParams::default),
        ..Look::default()
    }
}

/// From `height` metres over null island, along the unit `towards`.
fn view(height: f64, towards: DVec3, fovy: f64) -> BakedView {
    let up = if towards.x.abs() > 0.999 {
        DVec3::Z
    } else {
        (DVec3::X - towards * towards.x).normalize()
    };
    BakedView {
        position: [A + height, 0.0, 0.0],
        direction: towards.to_array(),
        up: up.to_array(),
        viewport_px: [f64::from(WIDTH), f64::from(HEIGHT)],
        fovy_rad: fovy,
    }
}

/// Towards north (`north` true) or south, `pitch` degrees over the
/// horizontal.
fn along(north: bool, pitch: f64) -> DVec3 {
    let p = pitch.to_radians();
    let z = if north { 1.0 } else { -1.0 };
    DVec3::new(p.sin(), 0.0, z * p.cos())
}

/// The direction through pixel `(x, y)`'s centre of `view`.
fn ray(view: &BakedView, x: f64, y: f64) -> DVec3 {
    let forward = DVec3::from_array(view.direction).normalize();
    let up = DVec3::from_array(view.up).normalize();
    let right = forward.cross(up).normalize();
    let up = right.cross(forward);
    let t = (view.fovy_rad / 2.0).tan();
    let (w, h) = (view.viewport_px[0], view.viewport_px[1]);
    let sx = ((x + 0.5) / w * 2.0 - 1.0) * t * w / h;
    let sy = (1.0 - (y + 0.5) / h * 2.0) * t;
    (forward + right * sx + up * sy).normalize()
}

/// What one frame drew: its linear light (the renderer's units, before
/// the lens's glare and the exposure) and its display bytes.
struct Frame {
    linear: Vec<[f32; 4]>,
    display: Vec<u8>,
}

impl Frame {
    fn linear(&self, x: u32, y: u32) -> [f64; 3] {
        let p = self.linear[(y * WIDTH + x) as usize];
        [p[0], p[1], p[2]].map(f64::from)
    }

    /// The mean linear light of the `(2r+1)²` pixels about `(x, y)`.
    fn linear_about(&self, x: u32, y: u32, r: u32) -> [f64; 3] {
        let mut sum = [0.0; 3];
        let mut n = 0.0;
        for j in y - r..=y + r {
            for i in x - r..=x + r {
                let p = self.linear(i, j);
                for c in 0..3 {
                    sum[c] += p[c];
                }
                n += 1.0;
            }
        }
        sum.map(|s| s / n)
    }

    fn display_luma(&self, x: u32, y: u32) -> f64 {
        let i = ((y * WIDTH + x) * 4) as usize;
        luma([self.display[i], self.display[i + 1], self.display[i + 2]].map(f64::from))
    }

    fn save(&self, name: &str) {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
        std::fs::create_dir_all(&dir).expect("create test-renders");
        let path = dir.join(format!("intervals-{name}.png"));
        image::RgbaImage::from_raw(WIDTH, HEIGHT, self.display.clone())
            .expect("picture")
            .save(&path)
            .expect("save png");
        eprintln!("written to {}", path.display());
    }

    /// No black region: every block of 4 × 4 pixels shows at least
    /// `floor` levels of luma on average. Black ground is a bug, always;
    /// what these scenes draw at their darkest — twilight ground, a sky
    /// four degrees after sunset — stands at thirty levels and more.
    fn assert_no_black(&self, what: &str) {
        let floor = 8.0;
        let mut darkest = (f64::MAX, 0, 0);
        for by in 0..HEIGHT / 4 {
            for bx in 0..WIDTH / 4 {
                let mut sum = 0.0;
                for y in 4 * by..4 * by + 4 {
                    for x in 4 * bx..4 * bx + 4 {
                        sum += self.display_luma(x, y);
                    }
                }
                if sum / 16.0 < darkest.0 {
                    darkest = (sum / 16.0, 4 * bx, 4 * by);
                }
            }
        }
        assert!(
            darkest.0 >= floor,
            "{what}: a black region, {:.1} levels at ({}, {})",
            darkest.0,
            darkest.1,
            darkest.2
        );
    }
}

const LUMA: [f64; 3] = tuile_atmosphere::REC709_LUMA;

fn luma(c: [f64; 3]) -> f64 {
    c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
}

fn draw(film: &mut FilmGpu, view: &BakedView, selection: &[TileKey]) -> Frame {
    let camera = FrameCamera::of(view, WIDTH as f32 / HEIGHT as f32);
    let mut encoder = film.render(&camera, selection).expect("render");
    let linear = film.write_linear(&mut encoder).clone();
    film.queue().submit([encoder.finish()]);
    let lin = read_texture(film, &linear, 16);
    let out = film.output().clone();
    let display = read_texture(film, &out, 4);
    Frame {
        linear: bytemuck::cast_slice(&lin).to_vec(),
        display,
    }
}

fn read_texture(film: &FilmGpu, texture: &wgpu::Texture, bytes_per_texel: u32) -> Vec<u8> {
    let size = texture.size();
    let row = size.width * bytes_per_texel;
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
    bytes
        .chunks(padded as usize)
        .flat_map(|r| r[..row as usize].to_vec())
        .collect()
}

fn srgb_to_linear(v: f64) -> f64 {
    let c = v / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The two triangles of each quad of a grid of `cells` × `cells`, its
/// vertices row by row from the south-west.
fn grid_triangles(cells: u32) -> Vec<u32> {
    let at = |row: u32, column: u32| row * (cells + 1) + column;
    let mut i = Vec::new();
    for row in 0..cells {
        for column in 0..cells {
            let (sw, se, ne, nw) = (
                at(row, column),
                at(row, column + 1),
                at(row + 1, column + 1),
                at(row + 1, column),
            );
            i.extend([sw, se, ne, sw, ne, nw]);
        }
    }
    i
}

/// The red of the ramp's column `k` of 16: what the textured square and the
/// hill wear, so that a texture bound shows as a colour that varies across
/// the ground, and an unbound one as one flat colour.
fn ramp_red(k: f64) -> f64 {
    40.0 + 8.0 * k
}

fn ramp(film: &mut FilmGpu) -> wgpu::Texture {
    let mut texels = Vec::new();
    for y in 0..16u8 {
        for x in 0..16u8 {
            texels.extend([ramp_red(f64::from(x)) as u8, 60 + 6 * y, 30, 255]);
        }
    }
    let texture = film.create_albedo(16, 16);
    film.write_rgba(&texture, &texels);
    texture
}

/// A flat square `side` metres a side under null island, facing up, the
/// ramp on it: `u` runs east (+Y), `v` south.
fn textured_square(film: &mut FilmGpu, side: f32) -> TileKey {
    let h = side / 2.0;
    let p = [0.0f32, -h, -h, 0.0, h, -h, 0.0, h, h, 0.0, -h, h];
    let n = [1.0f32, 0.0, 0.0].repeat(4);
    let uv = [0.0f32, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
    let i = [0u32, 1, 2, 0, 2, 3];
    let texture = ramp(film);
    let key = TileKey { id: 1, drape: 0 };
    film.enter(
        key,
        &TileMesh {
            origin_ecef: [A, 0.0, 0.0],
            positions: &le(&p),
            normals: &le(&n),
            uvs: &le(&uv),
            indices: &le(&i),
            index_count: 6,
            base_color_factor: [1.0; 4],
        },
        Some(texture),
    )
    .expect("enter");
    key
}

/// Level ground of one grey, `side` degrees a side about null island, on
/// the ellipsoid, its normals the ellipsoid's.
fn level_ground(film: &mut FilmGpu, side: f64, cells: u32, grey: u8) -> TileKey {
    let origin = geodetic_to_ecef(Geodetic {
        lon: 0.0,
        lat: 0.0,
        height: 0.0,
    });
    let (mut p, mut n, mut uv) = (Vec::new(), Vec::new(), Vec::new());
    for row in 0..=cells {
        for column in 0..=cells {
            let (u, v) = (
                f64::from(column) / f64::from(cells),
                f64::from(row) / f64::from(cells),
            );
            let g = Geodetic {
                lon: (side * (u - 0.5)).to_radians(),
                lat: (side * (v - 0.5)).to_radians(),
                height: 0.0,
            };
            p.extend((geodetic_to_ecef(g) - origin).as_vec3().to_array());
            n.extend(enu_frame(g).z_axis.as_vec3().to_array());
            uv.extend([u as f32, 1.0 - v as f32]);
        }
    }
    let texture = film.create_albedo(4, 4);
    film.write_rgba(&texture, &[grey, grey, grey, 255].repeat(16));
    let key = TileKey { id: 7, drape: 0 };
    let i = grid_triangles(cells);
    film.enter(
        key,
        &TileMesh {
            origin_ecef: origin.to_array(),
            positions: &le(&p),
            normals: &le(&n),
            uvs: &le(&uv),
            indices: &le(&i),
            index_count: i.len() as u32,
            base_color_factor: [1.0; 4],
        },
        Some(texture),
    )
    .expect("enter");
    key
}

/// The hill's height at `east`, `north` kilometres from its top.
fn hill_height(east: f64, north: f64) -> f64 {
    2_500.0 * (-(east * east + north * north) / 64.0).exp()
}

/// A Gaussian hill 2 500 m high, its sides one standard deviation
/// (5.66 km) from its top, on ground meshed a kilometre apart about null
/// island; lit by its own facets (no normals), the ramp on it.
fn hill(film: &mut FilmGpu) -> TileKey {
    let cells = 40u32;
    let step = 0.009f64; // degrees: a kilometre
    let origin = geodetic_to_ecef(Geodetic {
        lon: 0.0,
        lat: 0.0,
        height: 0.0,
    });
    let (mut p, mut uv) = (Vec::new(), Vec::new());
    for row in 0..=cells {
        for column in 0..=cells {
            let east = f64::from(column) - f64::from(cells) / 2.0;
            let north = f64::from(row) - f64::from(cells) / 2.0;
            let g = Geodetic {
                lon: (east * step).to_radians(),
                lat: (north * step).to_radians(),
                height: hill_height(east, north),
            };
            p.extend((geodetic_to_ecef(g) - origin).as_vec3().to_array());
            uv.extend([
                column as f32 / cells as f32,
                1.0 - row as f32 / cells as f32,
            ]);
        }
    }
    let texture = ramp(film);
    let key = TileKey { id: 8, drape: 0 };
    let i = grid_triangles(cells);
    film.enter(
        key,
        &TileMesh {
            origin_ecef: origin.to_array(),
            positions: &le(&p),
            normals: &[],
            uvs: &le(&uv),
            indices: &le(&i),
            index_count: i.len() as u32,
            base_color_factor: [1.0; 4],
        },
        Some(texture),
    )
    .expect("enter");
    key
}

/// Imagery draped on the ground shows: a square wearing a ramp of red,
/// seen from overhead, sends back at each point the red its texture holds
/// there, in proportion. Under one light, a level Lambert face returns
/// each channel in proportion to its albedo (Lambert's law: the light is
/// the same at every point of it), so the ratio of the red radiances a
/// quarter and three quarters across is the ratio of the texture's linear
/// reds there — 3.8 — with or without the air, which over 400 m of level
/// ground lights and dims both alike.
///
/// Bound: within 10 %. The texture is sampled bilinearly, on mips, over a
/// pixel's footprint of half a texel: the mean of a ramp's linear light
/// over a texel moves it by a few hundredths. An unbound texture, a flat
/// colour, gives 1.
#[test]
#[ignore = "slow: gpu: imagery draped on ground shows, ~10 s in debug"]
fn imagery_on_the_ground_shows_as_its_texture_holds_it() {
    for atmosphere in [false, true] {
        let Some(mut film) = film(look(45.0, atmosphere), 1) else {
            return;
        };
        let key = textured_square(&mut film, 400.0);
        let overhead = view(1000.0, -DVec3::X, 0.8);
        let frame = draw(&mut film, &overhead, &[key]);
        let what = if atmosphere { "air" } else { "no-air" };
        frame.save(&format!("ramp-{what}"));
        frame.assert_no_black(what);
        // The pixels over u = 1/4 and 3/4: 100 m west and east of the
        // centre, seen from 1 000 m.
        let focal = f64::from(HEIGHT) / 2.0 / (0.8f64 / 2.0).tan();
        let mut red = [0.0; 2];
        let mut wanted = [0.0; 2];
        for (side, u) in [(0, 0.25), (1, 0.75)] {
            let x = (32.0 + focal * (400.0 * u - 200.0) / 1000.0).floor() as u32;
            let mut sum = 0.0;
            for y in 22..26 {
                sum += frame.linear(x, y)[0];
            }
            red[side] = sum / 4.0;
            // The texel centres either side of u, in linear light.
            let k = u * 16.0 - 0.5;
            let (k0, t) = (k.floor(), k - k.floor());
            wanted[side] =
                srgb_to_linear(ramp_red(k0)) * (1.0 - t) + srgb_to_linear(ramp_red(k0 + 1.0)) * t;
        }
        let drawn = red[1] / red[0];
        let ratio = wanted[1] / wanted[0];
        println!("{what}: red east over west {drawn:.3}, the texture's {ratio:.3}");
        assert!(
            (drawn / ratio - 1.0).abs() <= 0.10,
            "{what}: the ground's red east over west is {drawn:.3}, its texture's {ratio:.3}"
        );
    }
}

/// The sun's disc is drawn where the air shows it, at its size, and
/// outshines the sky about it: a sun truly 2° up, aimed at along where
/// refraction lifts it, through a lens of 0.1 rad over 48 pixels.
///
/// Bounds:
/// - Its light's centroid within half a pixel (0.06°) of the frame's
///   centre: the frame is aimed at the lifted sun; a disc drawn at its true
///   place (refraction forgotten) is 0.3° — two and a half pixels — low.
/// - The pixels at half its peak or more cover between π(r − 1)² and
///   π(r + 1)², r its angular radius in pixels (2.2): the disc's edge
///   falls anywhere within a pixel.
/// - Shown, it is white (luma ≥ 250 of 255) and no darker than its sky two
///   to three radii out: the brightest thing in the sky is shown brightest.
#[test]
#[ignore = "slow: gpu: the sun's disc, ~10 s in debug"]
fn the_suns_disc_is_where_the_air_shows_it_at_its_size_and_outshines_its_sky() {
    let params = AtmosphereParams::default();
    let true_sun = sun_at(2.0);
    let lifted = RefractionField::of(&params).lifted_towards(true_sun, DVec3::X, 1000.0);
    let Some(mut film) = film(look(2.0, true), 2) else {
        return;
    };
    let fovy = 0.1;
    let frame = draw(&mut film, &view(1000.0, lifted, fovy), &[]);
    frame.save("sun-disc");
    frame.assert_no_black("sun");
    let pixel = fovy / f64::from(HEIGHT);
    let r = SUN_ANGULAR_RADIUS / pixel;
    let disc = Disc::of(&frame, 0.5);
    let ring = frame.ring_luma(2.0 * r, 3.0 * r);
    println!(
        "sun: centroid ({:.2}, {:.2}), {} pixels at half its peak (π(r∓1)² {:.1}..{:.1}), \
         shown {:.1} against its sky's {:.1}",
        disc.centroid[0],
        disc.centroid[1],
        disc.area,
        std::f64::consts::PI * (r - 1.0).powi(2),
        std::f64::consts::PI * (r + 1.0).powi(2),
        disc.shown,
        ring
    );
    let off = ((disc.centroid[0] - 32.0).powi(2) + (disc.centroid[1] - 24.0).powi(2)).sqrt();
    assert!(
        off <= 0.5,
        "the sun's disc is {off:.2} pixels from where the air shows it"
    );
    let area = disc.area as f64;
    assert!(
        area >= std::f64::consts::PI * (r - 1.0).powi(2)
            && area <= std::f64::consts::PI * (r + 1.0).powi(2),
        "the sun's disc covers {area} pixels, its radius {r:.2}"
    );
    assert!(
        disc.shown >= 250.0,
        "the sun's disc is shown at {:.1}",
        disc.shown
    );
    assert!(
        disc.shown >= ring,
        "the sun's disc is shown at {:.1}, darker than its sky's {ring:.1}",
        disc.shown
    );
}

/// A gibbous Moon high in a night sky is drawn where it is, lit on its
/// sun's side by its phase, and outshines its sky: aimed at through a lens
/// of 0.05 rad over 48 pixels, the Moon 0.0045 rad in radius (4.3 pixels),
/// its phase angle one radian.
///
/// Bounds:
/// - Its lit pixels (a tenth of its peak or more) lie within r + 1 pixels
///   of the frame's centre: it is where it is aimed at.
/// - They cover between k·π(r − 1)² and k·π(r + 1)², k = (1 + cos 1)/2 =
///   0.77 the lit share of its disc (the phase law); the terminator's own
///   soft edge and the pixel's footprint inside that.
/// - Its light is a hundred times its sky's two to three radii out at the
///   least: the moonlit sky is some 10⁻² cd/m², the Moon's face 10³.
#[test]
#[ignore = "slow: gpu: the Moon's disc, ~10 s in debug"]
fn a_gibbous_moon_is_where_it_is_lit_by_its_phase_and_outshines_its_sky() {
    let to_moon = DVec3::new(20f64.to_radians().sin(), 0.6, -0.8).normalize();
    let look = look(-20.0, true);
    let Some(mut film) = film(look, 2) else {
        return;
    };
    let radius = 0.0045f64;
    let mut light = FrameLight::of(&look);
    light.illumination.moon = Some(tuile_atmosphere::Moonlight {
        to_moon_ecef: to_moon,
        phase_angle: 1.0,
        angular_radius: radius as f32,
        moon_rgb: [0.0; 3],
        ecef_to_moon: None,
    });
    film.set_light(light);
    let fovy = 0.05;
    let frame = draw(&mut film, &view(1000.0, to_moon, fovy), &[]);
    frame.save("moon-disc");
    let r = radius / (fovy / f64::from(HEIGHT));
    let disc = Disc::of(&frame, 0.1);
    let sky = frame.ring_linear(2.0 * r, 3.0 * r);
    let k = (1.0 + 1f64.cos()) / 2.0;
    let pi = std::f64::consts::PI;
    println!(
        "moon: {} lit pixels (k·π(r∓½)² {:.1}..{:.1}), farthest {:.2} px (r {r:.2}), \
         peak {:.3e} against its sky's {:.3e}",
        disc.area,
        k * pi * (r - 0.5).powi(2),
        k * pi * (r + 0.5).powi(2),
        disc.farthest,
        disc.peak,
        sky
    );
    assert!(
        disc.farthest <= r + 1.0,
        "a lit pixel of the Moon {:.2} pixels from where it is, its radius {r:.2}",
        disc.farthest
    );
    let area = disc.area as f64;
    assert!(
        area >= k * pi * (r - 0.5).powi(2) && area <= k * pi * (r + 0.5).powi(2),
        "the Moon's lit pixels cover {area}, its lit share {k:.2} of a radius {r:.2}"
    );
    assert!(
        disc.peak >= 100.0 * sky,
        "the Moon's light {:.3e} against its sky's {sky:.3e}",
        disc.peak
    );
}

/// A bright disc in a frame: the pixels at `share` of the frame's peak
/// linear luminance or more.
struct Disc {
    peak: f64,
    area: usize,
    /// The light-weighted centroid of those pixels, in pixel coordinates
    /// (the frame's centre at 32, 24).
    centroid: [f64; 2],
    /// The farthest of them from the frame's centre, to its centre, in
    /// pixels.
    farthest: f64,
    /// Their mean display luma.
    shown: f64,
}

impl Disc {
    fn of(frame: &Frame, share: f64) -> Self {
        let mut peak = 0.0f64;
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                peak = peak.max(luma(frame.linear(x, y)));
            }
        }
        let (mut area, mut w, mut cx, mut cy, mut farthest, mut shown) =
            (0usize, 0.0, 0.0, 0.0, 0.0f64, 0.0);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let l = luma(frame.linear(x, y));
                if l >= share * peak {
                    let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                    area += 1;
                    w += l;
                    cx += l * px;
                    cy += l * py;
                    farthest = farthest.max(((px - 32.0).powi(2) + (py - 24.0).powi(2)).sqrt());
                    shown += frame.display_luma(x, y);
                }
            }
        }
        Self {
            peak,
            area,
            centroid: [cx / w, cy / w],
            farthest,
            shown: shown / area as f64,
        }
    }
}

impl Frame {
    /// The pixels whose centres lie between `inner` and `outer` pixels of
    /// the frame's centre.
    fn ring(&self, inner: f64, outer: f64) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let d = ((f64::from(x) + 0.5 - 32.0).powi(2) + (f64::from(y) + 0.5 - 24.0).powi(2))
                    .sqrt();
                if d >= inner && d <= outer {
                    out.push((x, y));
                }
            }
        }
        out
    }

    fn ring_luma(&self, inner: f64, outer: f64) -> f64 {
        let ring = self.ring(inner, outer);
        ring.iter()
            .map(|&(x, y)| self.display_luma(x, y))
            .sum::<f64>()
            / ring.len() as f64
    }

    fn ring_linear(&self, inner: f64, outer: f64) -> f64 {
        let ring = self.ring(inner, outer);
        ring.iter()
            .map(|&(x, y)| luma(self.linear(x, y)))
            .sum::<f64>()
            / ring.len() as f64
    }
}

/// The sky's light over the ground's follows the sun's height as the CPU
/// air says. From 1 000 m: the sky 10° over the northern horizon, the sun
/// behind, against level grey ground straight down, for a sun 45°, 20°, 6°
/// and 2° up.
///
/// The CPU air — the reference the GPU's tables are held to — gives both:
/// the sky's radiance along that line, and the ground's, `ρ/π` times the
/// sun's beam through the air on level ground and the sky's light on it —
/// `ρ` the grey's true reflectance, its linear value times the look's
/// `reflectance` (what a texel of one stands for).
/// The drawn ratio is held to it within a quarter, and rises as the sun
/// sets (the ground's light falls with the sun's height, the low sky's
/// far less).
///
/// Bound: within 15 % (8 % measured at most, at a sun 2° up). The drawn
/// ground is seen through the kilometre of air under the eye, which adds
/// its own light and takes some of the ground's; its sky light is the
/// frame's harmonic, not the CPU's integral; the tables are read where
/// they interpolate, coarsest at a low sun.
#[test]
#[ignore = "slow: gpu: the sky over the ground by the sun's height, ~30 s in debug"]
fn the_skys_light_over_the_grounds_follows_the_suns_height_as_the_air_says() {
    let grey = 110u8;
    let albedo = srgb_to_linear(f64::from(grey));
    let mut last = 0.0;
    for elevation in [45.0, 20.0, 6.0, 2.0] {
        let look_of = look(elevation, true);
        let Some(mut film) = film(look_of, 1) else {
            return;
        };
        let key = level_ground(&mut film, 1.0, 32, grey);
        // Each frame is exposed by its own meter: its light, over what one
        // unit of the model's radiance is in it, is the model's radiance.
        let mut model = |sight: &BakedView, at: (u32, u32), what: &str| {
            let frame = draw(&mut film, sight, &[key]);
            frame.save(&format!("{what}-sun{elevation}"));
            frame.assert_no_black(&format!("{what}, sun {elevation}°"));
            let (uniform, _) = film.sky_seen().expect("a physical atmosphere");
            let light = frame.linear_about(at.0, at.1, 1);
            let unit = uniform.illuminance;
            luma(std::array::from_fn(|c| light[c] / f64::from(unit[c])))
        };
        let ground_seen = model(&view(1000.0, -DVec3::X, 0.8), (32, 24), "ground");
        let sky_seen = model(&view(1000.0, along(true, 10.0), 0.8), (32, 23), "sky");
        let drawn = sky_seen / ground_seen;
        let (_, air) = film.sky_seen().expect("a physical atmosphere");
        // Local frame: x east, y north, z up.
        let e = elevation.to_radians();
        let sun = DVec3::new(0.0, -e.cos(), e.sin());
        let sight = DVec3::new(0.0, 10f64.to_radians().cos(), 10f64.to_radians().sin());
        let sky = air.sky_radiance(1000.0, sight, sun);
        let beam = air.transmittance(LUT_RADIUS, e.sin());
        let level = air.level_irradiance(0.0, e.sin());
        // A texel of one stands for ground of the look's reflectance: the
        // grey's true reflectance is its linear value times that.
        let reflectance = albedo * f64::from(look_of.reflectance);
        let ground: [f64; 3] = std::array::from_fn(|c| {
            reflectance / std::f64::consts::PI * (beam[c] * e.sin() + level[c])
        });
        let said = luma(sky) / luma(ground);
        println!("sun {elevation}°: sky over ground drawn {drawn:.3}, the CPU air's {said:.3}");
        assert!(
            (drawn / said).ln().abs() <= 1.15f64.ln(),
            "sun {elevation}°: the sky over the ground is drawn {drawn:.3}, the air says {said:.3}"
        );
        assert!(
            drawn > last,
            "sun {elevation}°: the sky over the ground {drawn:.3} after {last:.3}, as the sun set"
        );
        last = drawn;
    }
}

/// Twilight's colours in their order: a sun 4° under the horizon, the sky
/// over it from 1 000 m is warm low down and blue high up, and turns
/// bluer all the way up. Low sky is lit along grazing paths hundreds of
/// kilometres long, which the molecules' λ⁻⁴ strips of blue; the high sky
/// is lit along shorter, higher paths, and the ozone layer's Chappuis band
/// takes some orange and red from them (Hulburt, 1953).
///
/// Bounds: red over blue (linear) above one at 1° over the horizon, under
/// one at 30°, and falling at each of 1°, 5°, 15°, 30°. Molecules made
/// grey break the order; ozone taken away does not — its share of the
/// zenith's blue is not held here.
#[test]
#[ignore = "slow: gpu: twilight's colours in their order, ~10 s in debug"]
fn twilights_sky_is_warm_low_and_blue_high_in_that_order() {
    let Some(mut film) = film(look(-4.0, true), 1) else {
        return;
    };
    let fovy = 0.8f64;
    let pitch = 10.0;
    let towards = along(false, pitch);
    let sight = view(1000.0, towards, fovy);
    let frame = draw(&mut film, &sight, &[]);
    frame.save("twilight");
    frame.assert_no_black("twilight");
    let focal = f64::from(HEIGHT) / 2.0 / (fovy / 2.0).tan();
    let mut last = f64::MAX;
    let mut warmth = Vec::new();
    for over in [1.0f64, 5.0, 15.0, 30.0] {
        let y = 24.0 - focal * (over - pitch).to_radians().tan();
        let y = y.floor() as u32;
        let c = frame.linear_about(32, y, 1);
        let red_over_blue = c[0] / c[2];
        warmth.push((over, red_over_blue));
        assert!(
            red_over_blue < last,
            "twilight: red over blue {red_over_blue:.3} at {over}°, after {last:.3} lower down"
        );
        last = red_over_blue;
    }
    println!("twilight, red over blue by height over the horizon: {warmth:?}");
    assert!(
        warmth[0].1 > 1.0,
        "twilight's low sky is not warm: {warmth:?}"
    );
    assert!(
        warmth[3].1 < 1.0,
        "twilight's high sky is not blue: {warmth:?}"
    );
}

/// The distance along `dir` from the eye `height` metres over null island
/// to the sphere of the equator's radius, if it meets it.
fn ground_distance(height: f64, dir: DVec3) -> Option<f64> {
    let o = DVec3::new(A + height, 0.0, 0.0);
    let b = o.dot(dir);
    let c = o.length_squared() - A * A;
    let disc = b * b - c;
    (disc >= 0.0 && b < 0.0).then(|| -b - disc.sqrt())
}

/// Ground seen 100 m up through the look's haze fades as the haze's law
/// says: the ground's light `L₀` times what the haze leaves along the path,
/// `T`, plus the haze's horizon for the rest. Each row of level grey ground
/// from 2 to 15 km away gives `T = (L − H)/(L₀ − H)`; held to the haze's
/// own transmittance along that path, to 0.03.
///
/// Bound: 0.01 of transmittance. The sun's beam on the ground is the
/// ellipsoid's normal's at the hit, which leans by a tenth of a degree
/// over the distances read; pixels are a footprint, not a point.
#[test]
#[ignore = "slow: gpu: the look's haze by distance, ~10 s in debug"]
fn ground_fades_into_the_looks_haze_as_its_law_says() {
    let haze = Haze {
        density: 6.0e-5,
        ..Haze::default()
    };
    let elevation = 30.0;
    let look = Look {
        haze: Some(haze),
        ..look(elevation, false)
    };
    let Some(mut film) = film(look, 1) else {
        return;
    };
    let grey = 110u8;
    let albedo = srgb_to_linear(f64::from(grey));
    let key = level_ground(&mut film, 1.0, 64, grey);
    let height = 100.0;
    let sight = view(height, along(true, -1.0), 0.06);
    let frame = draw(&mut film, &sight, &[key]);
    frame.save("haze");
    frame.assert_no_black("haze");
    let cos = elevation.to_radians().sin();
    let lit = |c: usize| albedo * f64::from(look.world[c] + look.sun[c] * cos as f32);
    let horizon = haze.horizon;
    let mut worst = (0.0f64, 0.0, 0.0, 0.0);
    let mut rows = 0;
    for y in 0..HEIGHT {
        let dir = ray(&sight, 31.5, f64::from(y));
        let Some(d) = ground_distance(height, dir) else {
            continue;
        };
        if !(2_000.0..=15_000.0).contains(&d) {
            continue;
        }
        rows += 1;
        let drawn = frame.linear_about(32, y, 0)[1];
        let left = (drawn - f64::from(horizon[1])) / (lit(1) - f64::from(horizon[1]));
        let law = f64::from(haze.transmittance(height as f32, 0.0, d as f32));
        if (left - law).abs() > worst.0 {
            worst = ((left - law).abs(), d, left, law);
        }
    }
    println!(
        "haze: {rows} rows; worst at {:.0} m, left {:.3} against the law's {:.3}",
        worst.1, worst.2, worst.3
    );
    assert!(rows >= 10, "only {rows} rows of ground between 2 and 15 km");
    assert!(
        worst.0 <= 0.01,
        "haze at {:.0} m leaves {:.3} of the ground, its law {:.3}",
        worst.1,
        worst.2,
        worst.3
    );
}

/// Ground seen 100 m up through the physical air fades by Koschmieder's
/// law: along a near-level path through air of one extinction σ, the
/// ground's light runs from its own to the horizon sky's as `e^(−σd)`.
/// Fitted over level grey ground 2 to 15 km away, in green, as
/// `L(d) = L∞ + (L₀ − L∞)·e^(−σd)`:
///
/// - σ is held to the air's own extinction at 50 m — Rayleigh's and the
///   aerosol's, from the parameters — within 10 %. The light the path
///   gathers is the sun's, scattered by an angle that changes little along
///   it, and the sky's; Koschmieder assumes both even. The path descends
///   100 m, a hundredth of the molecules' scale height and a twelfth of the
///   aerosol's.
/// - `L∞`, what the ground fades to, is held to the sky just over the
///   horizon within 15 %: the sky there is seen along a path of hundreds
///   of kilometres, all but the whole of it in the dense air near the
///   ground, which is what an endless level path tends to. Air that leaves
///   the ground undimmed under its own light fades it to the ground's and
///   the horizon's sum; air that dims the ground and adds nothing fades it
///   to black.
#[test]
#[ignore = "slow: gpu: the air's extinction by distance, ~10 s in debug"]
fn ground_fades_into_the_air_by_koschmieders_law() {
    let elevation = 30.0;
    let Some(mut film) = film(look(elevation, true), 1) else {
        return;
    };
    let key = level_ground(&mut film, 1.0, 64, 110);
    let height = 100.0;
    let sight = view(height, along(true, -1.0), 0.06);
    let frame = draw(&mut film, &sight, &[key]);
    frame.save("air-distance");
    frame.assert_no_black("air by distance");
    let mut points = Vec::new();
    let mut last_sky = None;
    for y in 0..HEIGHT {
        let dir = ray(&sight, 31.5, f64::from(y));
        let Some(d) = ground_distance(height, dir) else {
            last_sky = Some(y);
            continue;
        };
        if (2_000.0..=15_000.0).contains(&d) {
            points.push((d, frame.linear_about(32, y, 0)[1]));
        }
    }
    assert!(points.len() >= 10, "only {} rows of ground", points.len());
    // Two rows over the last whose ray misses the ground: sky only, the
    // pixel's footprint clear of the horizon.
    let horizon = frame.linear_about(32, last_sky.expect("sky over the ground") - 2, 0)[1];
    let (fitted, far) = extinction_fit(&points);
    let p = AtmosphereParams::default();
    let h = 50.0;
    let air = p.rayleigh_scattering[1] * (-h / p.rayleigh_scale_height).exp()
        + (p.mie_scattering + p.mie_absorption) * (-h / p.mie_scale_height).exp();
    println!(
        "air: {} rows; fitted σ {fitted:.3e} /m against the air's {air:.3e} /m; \
         fades to {far:.4e} against the horizon's {horizon:.4e}",
        points.len()
    );
    assert!(
        (fitted / air).ln().abs() <= 1.1f64.ln(),
        "the ground fades by σ = {fitted:.3e} /m, the air's extinction {air:.3e} /m"
    );
    assert!(
        (far / horizon).ln().abs() <= 1.15f64.ln(),
        "the ground fades to {far:.4e}, the horizon's sky {horizon:.4e}"
    );
}

/// The σ and `L∞` of `L(d) = L∞ + (L₀ − L∞)·e^(−σd)` that fit `points`
/// best, by least squares: for each σ tried, `L∞` and `L₀ − L∞` are a
/// straight line's intercept and slope against `e^(−σd)`.
fn extinction_fit(points: &[(f64, f64)]) -> (f64, f64) {
    let line = |sigma: f64| {
        let xs: Vec<f64> = points.iter().map(|(d, _)| (-sigma * d).exp()).collect();
        let n = xs.len() as f64;
        let (sx, sy) = (
            xs.iter().sum::<f64>(),
            points.iter().map(|p| p.1).sum::<f64>(),
        );
        let sxx = xs.iter().map(|x| x * x).sum::<f64>();
        let sxy = xs.iter().zip(points).map(|(x, p)| x * p.1).sum::<f64>();
        let slope = (n * sxy - sx * sy) / (n * sxx - sx * sx);
        let intercept = (sy - slope * sx) / n;
        let residual = xs
            .iter()
            .zip(points)
            .map(|(x, p)| (intercept + slope * x - p.1).powi(2))
            .sum::<f64>();
        (residual, intercept)
    };
    let mut best = (f64::MAX, 0.0, 0.0);
    // σ from 10⁻⁷ to 4·10⁻⁴ per metre: no air to ten times a hazy day's.
    for i in 1..=4000 {
        let sigma = 1e-7 * f64::from(i);
        let (r, far) = line(sigma);
        if r < best.0 {
            best = (r, sigma, far);
        }
    }
    (best.1, best.2)
}

/// Relief is shaded by Lambert's law: the hill's side facing the sun,
/// 30° up in the south, against the side facing away, one standard
/// deviation from the top each, seen from 15 km straight up; red only,
/// which the ramp holds the same along a column.
///
/// Under the look's own dome and sun, the ratio is Lambert's,
/// `(dome + sun·cos i₁)/(dome + sun·cos i₂)`, the incidences from the
/// hill's slope there (15°): within 5 %, the facets of a kilometre
/// leaning a little off the surface they sample.
///
/// Through the air, it lies between the ratio of the direct beam alone
/// (the sky's light adds to both sides, and only lowers it) and the ratio
/// were the beam half the light on level ground — at a sun 30° up in a
/// clear sky, the beam is three quarters of it and more (published
/// direct-to-global ratios).
#[test]
#[ignore = "slow: gpu: relief shaded by Lambert's law, ~10 s in debug"]
fn relief_is_shaded_by_lamberts_law() {
    let elevation = 30.0f64;
    let sun = sun_at(elevation);
    let height = 15_000.0;
    let fovy = 1.2f64;
    let focal = f64::from(HEIGHT) / 2.0 / (fovy / 2.0).tan();
    let side = 32f64.sqrt(); // km: one standard deviation
    let top = hill_height(0.0, side);
    // Pixel rows over the south and north sides, and the incidences there.
    let row = |north: f64| 24.0 - focal * north * 1000.0 / (height - top);
    let (south_y, north_y) = (row(-side).floor() as u32, row(side).floor() as u32);
    let slope = 2.0 * side / 64.0 * top / 1000.0; // rise over run, downhill
    let incidence = |facing_south: bool| {
        // The normal leans towards the south on the south side.
        let lean = slope.atan() * if facing_south { 1.0 } else { -1.0 };
        let normal = DVec3::new(lean.cos(), 0.0, -lean.sin());
        normal.dot(sun).max(0.0)
    };
    let (cos_s, cos_n) = (incidence(true), incidence(false));
    for atmosphere in [false, true] {
        let what = if atmosphere { "air" } else { "no-air" };
        let look = look(elevation, atmosphere);
        let Some(mut film) = film(look, 1) else {
            return;
        };
        let key = hill(&mut film);
        let frame = draw(&mut film, &view(height, -DVec3::X, fovy), &[key]);
        frame.save(&format!("hill-{what}"));
        frame.assert_no_black(what);
        let south = frame.linear_about(32, south_y, 1)[0];
        let north = frame.linear_about(32, north_y, 1)[0];
        let drawn = south / north;
        let beam = cos_s / cos_n;
        if atmosphere {
            let half = (0.5 * cos_s / elevation.to_radians().sin() + 0.5)
                / (0.5 * cos_n / elevation.to_radians().sin() + 0.5);
            println!("{what}: sunward over away {drawn:.3}; between {half:.3} and {beam:.3}");
            assert!(
                drawn >= half && drawn <= beam,
                "{what}: the hill's sides {drawn:.3}, Lambert's bounds {half:.3}..{beam:.3}"
            );
        } else {
            let (dome, sun) = (f64::from(look.world[0]), f64::from(look.sun[0]));
            let lambert = (dome + sun * cos_s) / (dome + sun * cos_n);
            println!("{what}: sunward over away {drawn:.3}; Lambert's {lambert:.3}");
            assert!(
                (drawn / lambert - 1.0).abs() <= 0.05,
                "{what}: the hill's sides {drawn:.3}, Lambert's {lambert:.3}"
            );
        }
    }
}
