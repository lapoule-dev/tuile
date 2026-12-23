// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Aerial lifts in a film, on a real GPU: a gondola over flat ground, made
//! by `tuile_film::aerialways::Lifts` for the frame's camera and drawn with
//! the frame — its ropes and pylons on screen, and their shadows projected
//! on the ground under a low sun.
//!
//! With `AERIALWAYS_PICTURES=<dir>`, the two pictures (`without.png`,
//! `with.png`) are written there.
//!
//! Skipped when the machine has no adapter.

use glam::DVec3;
use tuile_aerialways::{Aerialways, Style};
use tuile_film::aerialways::Lifts;
use tuile_film::ground::Ground;
use tuile_film::{
    BakedView, FrameCamera, Imagery, Look, OverlayCamera, OverlayMesh, Overlays, TileKey,
};
use tuile_film_gpu::{FilmGpu, Settings, Shot, TileMesh};

const A: f64 = 6_378_137.0;
const UP: DVec3 = DVec3::X;
const EAST: DVec3 = DVec3::Y;
const NORTH: DVec3 = DVec3::Z;
/// A light meadow, so that a shadow on it shows.
const GROUND_SRGB: [u8; 4] = [150, 175, 120, 255];
const SIZE: (u32, u32) = (960, 600);

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("aerialways"),
                required_limits: adapter.limits(),
                ..Default::default()
            })
            .await
            .ok()
    })
}

fn le<T: Copy + bytemuck::Pod>(v: &[T]) -> Vec<u8> {
    bytemuck::cast_slice(v).to_vec()
}

/// A sun in the south-south-east, low: long shadows towards the
/// north-north-west, where the camera is.
fn look() -> Look {
    let (az, el) = (160f64.to_radians(), 28f64.to_radians());
    let to_sun = (UP * el.sin() + (EAST * az.sin() + NORTH * az.cos()) * el.cos()).normalize();
    Look {
        to_sun: to_sun.as_vec3(),
        imagery: Imagery::Decoded,
        shadow: 1.0,
        contrast: 1.0,
        saturation: 1.0,
        ..Look::default()
    }
}

/// A renderer with 20 km of flat ground in it, at null island.
fn film() -> Option<(FilmGpu, TileKey)> {
    let (device, queue) = device()?;
    let mut film = FilmGpu::new(
        device,
        queue,
        Settings {
            width: SIZE.0,
            height: SIZE.1,
            supersample: 2,
            look: look(),
        },
    );
    let half = 10_000.0f32;
    let p = [
        0.0f32, -half, -half, 0.0, half, -half, 0.0, half, half, 0.0, -half, half,
    ];
    let texture = film.create_albedo(4, 4);
    film.write_rgba(&texture, &GROUND_SRGB.repeat(16));
    let key = TileKey { id: 1, drape: 0 };
    film.enter(
        key,
        &TileMesh {
            origin_ecef: [A, 0.0, 0.0],
            positions: &le(&p),
            normals: &le(&[1.0f32, 0.0, 0.0].repeat(4)),
            uvs: &le(&[0.0f32, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0]),
            indices: &le(&[0u32, 1, 2, 0, 2, 3]),
            index_count: 6,
            base_color_factor: [1.0; 4],
        },
        Some(texture),
    )
    .expect("enter");
    Some((film, key))
}

/// A gondola 900 m long running east, its ground the ellipsoid, given in
/// the document: two pylons between its stations.
fn lifts() -> Lifts {
    let document = Aerialways::from_geojson(
        r#"{ "type": "Feature", "properties": { "aerialway": "gondola", "height": 25 },
             "geometry": { "type": "LineString",
                           "coordinates": [[0.0, 0.0, 0.0], [0.0027, 0.0, 0.0],
                                           [0.0054, 0.0, 0.0], [0.0081, 0.0, 0.0]] } }"#,
    )
    .expect("a lift");
    Lifts::new(
        document,
        Style {
            shadows: true,
            ..Style::default()
        },
    )
}

/// The picture the last frame submitted left, tightly packed RGBA.
fn picture(film: &FilmGpu) -> Vec<u8> {
    let (width, height) = (film.settings().width, film.settings().height);
    let padded = (width * 4).div_ceil(256) * 256;
    let buffer = film.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut e = film.device().create_command_encoder(&Default::default());
    e.copy_texture_to_buffer(
        film.output().as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        film.output().size(),
    );
    film.queue().submit([e.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    film.device()
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let data = slice.get_mapped_range().expect("map range").to_vec();
    data.chunks(padded as usize)
        .flat_map(|r| r[..(width * 4) as usize].to_vec())
        .collect()
}

#[test]
fn a_gondola_is_drawn_and_casts_its_shadows() {
    let Some((mut film, key)) = film() else {
        eprintln!("no GPU adapter: skipped");
        return;
    };
    // From the north-north-west, 160 m up, looking at the middle of the
    // line: the shadows fall towards the eye.
    let middle = DVec3::new(A, 450.0, 0.0);
    let eye = middle + UP * 160.0 + NORTH * 420.0 - EAST * 160.0;
    let d = (middle - eye).normalize();
    let view = BakedView {
        position: eye.to_array(),
        direction: d.to_array(),
        up: UP.to_array(),
        viewport_px: [f64::from(SIZE.0), f64::from(SIZE.1)],
        fovy_rad: 0.8,
    };
    let aspect = SIZE.0 as f32 / SIZE.1 as f32;
    let camera = FrameCamera::of(&view, aspect);
    let mut lifts = lifts();
    lifts.ground(0, &Ground::default());
    let mut shapes: Vec<OverlayMesh> = Vec::new();
    lifts.frame(0, &OverlayCamera::of(view, aspect), &mut shapes);
    assert_eq!(
        shapes.len(),
        3,
        "pylons and stations, ropes, ropes' shadows"
    );
    let mut shoot = |shapes: &[OverlayMesh]| {
        let shot = Shot {
            camera,
            frame: camera,
            eye: None,
        };
        let encoder = film.render_shot(&shot, &[key], shapes).expect("render");
        film.queue().submit([encoder.finish()]);
        picture(&film)
    };
    let without = shoot(&[]);
    let with = shoot(&shapes);
    if let Ok(dir) = std::env::var("AERIALWAYS_PICTURES") {
        for (name, p) in [("without", &without), ("with", &with)] {
            image::save_buffer(
                format!("{dir}/{name}.png"),
                p,
                SIZE.0,
                SIZE.1,
                image::ColorType::Rgba8,
            )
            .expect("saved");
        }
    }
    // What changed: grey where a rope or a pylon stands (its channels
    // alike), and the meadow, darker, where their shadows fall (still
    // green).
    let (mut drawn, mut shaded) = (0usize, 0usize);
    for (a, b) in without.chunks(4).zip(with.chunks(4)) {
        let darker = i32::from(a[1]) - i32::from(b[1]);
        if darker.abs() < 12 && (i32::from(a[0]) - i32::from(b[0])).abs() < 12 {
            continue;
        }
        let green = i32::from(b[1]) - i32::from(b[0]);
        if green > 8 && darker > 0 {
            shaded += 1;
        } else {
            drawn += 1;
        }
    }
    eprintln!("drawn {drawn} px, shaded {shaded} px");
    assert!(drawn > 500, "the lift is on screen: {drawn} px");
    assert!(shaded > 200, "its shadows are on the ground: {shaded} px");
}
