// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A surface laid over the ground whose material carries its own light (a
//! photogrammetry tileset: `KHR_materials_unlit`), under the physical
//! atmosphere, seen from an eye a couple of metres over it:
//!
//! - (a′) the globe's ground is never drawn in the sky's place over it, even
//!   where that ground stands higher than the eye (a terrain model a few
//!   metres over a surveyed square);
//! - (a) the surface leaves the sky as it was;
//! - (b) under the reference light (a clear day, the sun 45° up) it is shown
//!   as its own photograph, never brighter;
//! - (c) an eye inside a closed surface (a building's shell) sees out of it:
//!   the shell's inner faces do not paint the frame.
//!
//! Null island: up is +X, north +Z, east +Y; the sun due south, behind an
//! eye looking north. Skipped without an adapter; `TUILE_REQUIRE_GPU=1`
//! turns the skip into a failure.

use glam::{DVec3, Vec3};
use tuile_atmosphere::baked::BakedFilter;
use tuile_atmosphere::AtmosphereParams;
use tuile_film::{BakedView, FrameCamera, Look, TileKey};
use tuile_film_gpu::{FilmGpu, Settings, Surface, TileMesh};

const A: f64 = 6_378_137.0;
const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let found = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("covering light test"),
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

/// The sun `elevation` degrees up, due south.
fn look(elevation: f64) -> Look {
    let e = elevation.to_radians();
    Look {
        to_sun: Vec3::new(e.sin() as f32, 0.0, -e.cos() as f32),
        atmosphere: Some(AtmosphereParams::default()),
        ..Look::default()
    }
}

/// An eye `height` metres over null island, looking north along the
/// horizon, or straight down.
fn view(height: f64, down: bool) -> BakedView {
    BakedView {
        position: [A + height, 0.0, 0.0],
        direction: if down {
            [-1.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 1.0]
        },
        up: if down {
            [0.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0]
        },
        viewport_px: [f64::from(WIDTH), f64::from(HEIGHT)],
        fovy_rad: 0.8,
    }
}

/// A rectangle about `centre` (ECEF), spanned by `u` and `v` (half sides,
/// metres), its front facing `u × v`; one colour, as stored.
struct Quad {
    centre: DVec3,
    u: DVec3,
    v: DVec3,
    colour: [u8; 4],
    surface: Surface,
}

impl Quad {
    /// Level, facing up, `half` a side, `height` over null island.
    fn level(height: f64, half: f64, colour: [u8; 4], surface: Surface) -> Self {
        Self {
            centre: DVec3::new(A + height, 0.0, 0.0),
            u: DVec3::new(0.0, half, 0.0),
            v: DVec3::new(0.0, 0.0, half),
            colour,
            surface,
        }
    }
}

/// The faces of a closed box about `centre`, `half` a side, facing out.
fn shell(centre: DVec3, half: f64, colour: [u8; 4]) -> Vec<Quad> {
    let axes = [DVec3::X, DVec3::Y, DVec3::Z];
    let mut faces = Vec::new();
    for (k, n) in axes.iter().enumerate() {
        let (a, b) = (axes[(k + 1) % 3], axes[(k + 2) % 3]);
        for s in [1.0, -1.0] {
            let (u, v) = if s > 0.0 { (a, b) } else { (b, a) };
            faces.push(Quad {
                centre: centre + *n * (s * half),
                u: u * half,
                v: v * half,
                colour,
                surface: Surface::Covering { unlit: true },
            });
        }
    }
    faces
}

/// The picture of `quads` seen by `view` under `look`, tightly packed RGBA.
fn render(look: Look, view: &BakedView, quads: &[Quad]) -> Option<Vec<u8>> {
    render_stated(look, view, quads, BakedFilter::default())
}

/// `render`, the covering surfaces' dataset stating `stated` of their
/// filter.
fn render_stated(
    look: Look,
    view: &BakedView,
    quads: &[Quad],
    stated: BakedFilter,
) -> Option<Vec<u8>> {
    let (device, queue) = device()?;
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
    film.set_baked_filter(stated);
    let mut keys = Vec::new();
    for (at, q) in quads.iter().enumerate() {
        let corners = [-q.u - q.v, q.u - q.v, q.u + q.v, -q.u + q.v];
        let p: Vec<f32> = corners
            .iter()
            .flat_map(|c| c.as_vec3().to_array())
            .collect();
        let uv = [0.0f32, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
        let i = [0u32, 1, 2, 0, 2, 3];
        let texture = film.create_albedo(4, 4);
        film.write_rgba(&texture, &q.colour.repeat(16));
        let key = TileKey {
            id: at as u64 + 1,
            drape: 0,
        };
        let mesh = TileMesh {
            origin_ecef: q.centre.to_array(),
            positions: &le(&p),
            normals: &[],
            uvs: &le(&uv),
            indices: &le(&i),
            index_count: 6,
            base_color_factor: [1.0; 4],
        };
        film.enter_surface(key, &mesh, Some(texture), q.surface)
            .expect("enter");
        keys.push(key);
    }
    let camera = FrameCamera::of(view, WIDTH as f32 / HEIGHT as f32);
    let encoder = film.render(&camera, &keys).expect("render");
    film.queue().submit([encoder.finish()]);
    Some(picture(&film))
}

fn picture(film: &FilmGpu) -> Vec<u8> {
    let padded = (WIDTH * 4).div_ceil(256) * 256;
    let buffer = film.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(padded * HEIGHT),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = film.device().create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        film.output().as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(HEIGHT),
            },
        },
        film.output().size(),
    );
    film.queue().submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    film.device()
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let rows = slice.get_mapped_range().expect("map range").to_vec();
    rows.chunks(padded as usize)
        .flat_map(|row| row[..(WIDTH * 4) as usize].to_vec())
        .collect()
}

fn pixel(rgba: &[u8], x: u32, y: u32) -> [u8; 3] {
    let at = ((y * WIDTH + x) * 4) as usize;
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

/// The largest difference of any channel between two pictures, over the
/// rows `rows` (the sky's, above the horizon).
fn largest_difference(a: &[u8], b: &[u8], rows: std::ops::Range<u32>) -> (u8, (u32, u32)) {
    let mut worst = (0, (0, 0));
    for y in rows {
        for x in 0..WIDTH {
            let (p, q) = (pixel(a, x, y), pixel(b, x, y));
            let d = (0..3).map(|c| p[c].abs_diff(q[c])).max().unwrap_or(0);
            if d > worst.0 {
                worst = (d, (x, y));
            }
        }
    }
    worst
}

const PAVING: [u8; 4] = [150, 120, 100, 255];
const TERRAIN: [u8; 4] = [60, 140, 60, 255];
/// The rows above the horizon of an eye 2 m up looking along it: the upper
/// third of the picture, well clear of the horizon's row.
const SKY_ROWS: std::ops::Range<u32> = 0..HEIGHT / 3;

/// (a′) A terrain model 10 m over a surveyed square, the eye 2 m over the
/// square: over the square the surveyed surface is the ground, and the sky
/// above the eye is the sky — the terrain's underside never stands in for
/// it.
#[test]
#[ignore = "red until the ground under a covering surface is held below it: the next pull request of the stack"]
fn the_globes_ground_never_stands_in_for_the_sky_over_a_covering_surface() {
    let eye = view(2.0, false);
    let square = || Quad::level(0.0, 300.0, PAVING, Surface::Covering { unlit: true });
    let Some(with_terrain) = render(
        look(45.0),
        &eye,
        &[
            Quad::level(10.0, 1500.0, TERRAIN, Surface::Ground),
            square(),
        ],
    ) else {
        return;
    };
    let without = render(look(45.0), &eye, &[square()]).expect("an adapter");
    let (d, at) = largest_difference(&with_terrain, &without, SKY_ROWS);
    assert!(
        d <= 2,
        "the sky over the square changes by {d} at {at:?} with a terrain over the eye: {:?} \
         against {:?}",
        pixel(&with_terrain, at.0, at.1),
        pixel(&without, at.0, at.1)
    );
}

/// (a) The surveyed square under the eye leaves the sky above the horizon
/// as the same frame shows it with nothing drawn.
#[test]
fn a_covering_surface_leaves_the_sky_as_it_was() {
    let eye = view(2.0, false);
    let Some(with_square) = render(
        look(45.0),
        &eye,
        &[Quad::level(
            0.0,
            300.0,
            PAVING,
            Surface::Covering { unlit: true },
        )],
    ) else {
        return;
    };
    let nothing = render(look(45.0), &eye, &[]).expect("an adapter");
    let (d, at) = largest_difference(&with_square, &nothing, SKY_ROWS);
    assert!(
        d <= 2,
        "the sky changes by {d} at {at:?} over a covering surface: {:?} against {:?}",
        pixel(&with_square, at.0, at.1),
        pixel(&nothing, at.0, at.1)
    );
}

/// (b) Under the reference light — a clear day, the sun 45° up — a surface
/// whose material carries its light is shown as its photograph: each
/// channel within a few code values of its texel, and never brighter. Seen
/// from 30 m straight down, where the air between adds almost nothing.
#[test]
fn under_the_reference_light_a_baked_surface_shows_its_photograph() {
    let Some(rgba) = render(
        look(45.0),
        &view(30.0, true),
        &[Quad::level(
            0.0,
            300.0,
            PAVING,
            Surface::Covering { unlit: true },
        )],
    ) else {
        return;
    };
    let shown = pixel(&rgba, WIDTH / 2, HEIGHT / 2);
    for c in 0..3 {
        assert!(
            shown[c] <= PAVING[c] + 3,
            "channel {c}: shown {shown:?}, brighter than its texel {PAVING:?}"
        );
        assert!(
            shown[c] + 8 >= PAVING[c],
            "channel {c}: shown {shown:?}, far darker than its texel {PAVING:?}"
        );
    }
}

/// (c) An eye inside a closed shell — a building surveyed from outside,
/// the eye walked into it — sees out: the picture is the one without the
/// shell, the shell's inner faces drawing nothing.
#[test]
#[ignore = "red until a covering surface's inner faces are not drawn: the next pull request of the stack"]
fn an_eye_inside_a_closed_surface_sees_out_of_it() {
    let eye = view(2.0, false);
    let shell = shell(DVec3::new(A + 2.0, 0.0, 0.0), 5.0, [90, 90, 90, 255]);
    let mut inside = vec![Quad::level(
        0.0,
        300.0,
        PAVING,
        Surface::Covering { unlit: true },
    )];
    let Some(outside) = render(look(45.0), &eye, &inside) else {
        return;
    };
    inside.extend(shell);
    let within = render(look(45.0), &eye, &inside).expect("an adapter");
    let (d, at) = largest_difference(&within, &outside, 0..HEIGHT);
    assert!(
        d <= 2,
        "the shell's inside paints the frame: {d} at {at:?}, {:?} against {:?}",
        pixel(&within, at.0, at.1),
        pixel(&outside, at.0, at.1)
    );
}

/// The sRGB curve, both ways, on one channel of 0..=255.
fn to_linear(v: u8) -> f64 {
    let c = f64::from(v) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(p: [u8; 3]) -> f64 {
    0.2126 * to_linear(p[0]) + 0.7152 * to_linear(p[1]) + 0.0722 * to_linear(p[2])
}

/// The square seen from 30 m straight down, its texel `texel`, the sun
/// `elevation` degrees up, the dataset stating `stated`: the middle pixel.
fn shown(texel: [u8; 4], elevation: f64, stated: BakedFilter) -> Option<[u8; 3]> {
    render_stated(
        look(elevation),
        &view(30.0, true),
        &[Quad::level(
            0.0,
            300.0,
            texel,
            Surface::Covering { unlit: true },
        )],
        stated,
    )
    .map(|rgba| pixel(&rgba, WIDTH / 2, HEIGHT / 2))
}

/// Nothing clips that did not clip in the photograph: a bright texel —
/// pale stone in sunlight — under the reference light stays under white
/// in every channel, and no brighter than itself.
#[test]
fn a_bright_texel_that_did_not_clip_does_not_clip() {
    let stone = [240, 236, 226, 255];
    let Some(p) = shown(stone, 45.0, BakedFilter::default()) else {
        return;
    };
    for c in 0..3 {
        assert!(p[c] < 255, "channel {c} clips: {p:?} from {stone:?}");
        assert!(
            p[c] <= stone[c] + 3,
            "channel {c} brighter: {p:?} from {stone:?}"
        );
    }
}

/// A stated brightness and contrast are what is shown, whatever the
/// light: brightness 0.5 and contrast 1 halve the texel's linear
/// luminance, at noon as under the reference.
#[test]
fn a_stated_brightness_and_contrast_are_honoured() {
    let stated = BakedFilter {
        brightness: Some(0.5),
        contrast: Some(1.0),
        pivot: None,
    };
    let want = 0.5 * luminance([PAVING[0], PAVING[1], PAVING[2]]);
    for elevation in [45.0, 70.0] {
        let Some(p) = shown(PAVING, elevation, stated) else {
            return;
        };
        let got = luminance(p);
        assert!(
            (got / want - 1.0).abs() < 0.04,
            "sun {elevation}°: shown {p:?}, luminance {got} against {want}"
        );
    }
}

/// From noon to night the shown brightness of a fixed texel never rises
/// as the sun goes down, and it never jumps: through the terminator, each
/// step of the sun moves it by little.
#[test]
#[ignore = "slow: gpu: 22 frames, ~2 min under a software adapter"]
fn a_baked_texel_darkens_with_the_sun_and_never_jumps() {
    let elevations = [
        70.0, 45.0, 30.0, 20.0, 12.0, 8.0, 5.0, 3.0, 2.0, 1.0, 0.5, 0.0, -0.5, -1.0, -2.0, -3.0,
        -4.0, -6.0, -8.0, -10.0, -14.0, -18.0,
    ];
    let mut last: Option<(f64, [u8; 3], f64)> = None;
    for e in elevations {
        let Some(p) = shown(PAVING, e, BakedFilter::default()) else {
            return;
        };
        let y = luminance(p);
        eprintln!("sun {e:>6.1}°: {p:?} luminance {y:.5}");
        if let Some((le, lp, ly)) = last {
            assert!(
                y <= ly * 1.02 + 1e-4,
                "brighter as the sun goes down: {le}° {lp:?} -> {e}° {p:?}"
            );
            let step = (ly - y) / ly.max(1e-6);
            assert!(step < 0.5, "a jump between {le}° {lp:?} and {e}° {p:?}");
        }
        last = Some((e, p, y));
    }
}
