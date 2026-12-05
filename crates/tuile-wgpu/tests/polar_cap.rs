// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **Past the limit of Web Mercator, the cap is the row at the limit
//! prolonged to the pole — the same at every level, and never absent.**
//!
//! Web Mercator stops at ±85.05°; the terrain reaches the pole. The globe's
//! loader covers the cap with the imagery grid's outer row, placed by its
//! true rectangle, and the clamping sampler holds that row's edge from the
//! limit on. Placed by a rectangle widened to the pole instead, the row was
//! stretched to it by a factor its level set: a cap drawn at several levels
//! showed the same coast at several scales, in rings.
//!
//! The chain is the real one, end to end: the ellipsoid served as terrain,
//! the globe's loader composing each tile's drape from a synthetic Web
//! Mercator source, the tiles prepared and drawn from straight above the
//! North Pole, orthographic, and the picture read back. The source's colour
//! says where each texel is: red the longitude, blue a ramp over the last
//! degree before the limit, green a marker band at 82–83.5°N. Drawn twice,
//! from the polar row of the terrain grid at level 3 and at level 4, each
//! with its own imagery level:
//!
//! | claim | what breaking it looks like |
//! |---|---|
//! | along each meridian, every pixel past the limit is the colour just past it | the outer row stretched over the cap: blue ramping on towards the pole |
//! | the two levels draw the cap alike | rings where the level changes |
//! | the marker shows once along each meridian, below the limit, where it is | the same coast repeated, or moved |
//! | the coverage view shows no ground without imagery, and no pixel of the cap is black | a disc of bare or black ground on the pole |
//!
//! A machine without a usable adapter skips, with a printed reason.

mod support;

use glam::{DVec3, Mat4};

use support::gpu;
use tuile_core::budget::LayerId;
use tuile_core::fetch::Fetched;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_core::raster::{
    ImageryCoord, ImageryProvider, Projection, RasterError, TilingScheme, MERCATOR_MAX_LAT,
};
use tuile_core::source::{Loaded, TileId};
use tuile_terrain::Ellipsoid;
use tuile_wgpu::{
    prepare, GpuContext, PreparedTile, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES,
    TEXTURE_FORMAT,
};

/// The picture's side, pixels.
const SIZE: u32 = 256;
/// Half the picture's side on the ground, metres: out to about 78.7°N.
const HALF: f64 = 1.25e6;
/// The marker band, degrees north: below the limit, in every coarse row.
const MARKER: (f64, f64) = (82.0, 83.5);
/// The blue ramp: 0 at its foot, 255 at the limit.
const RAMP_FOOT: f64 = 84.0;
/// The unlit view: the imagery as sampled.
const VIEW_UNLIT: f32 = 1.0;
/// The coverage view: magenta where no layer reaches.
const VIEW_COVERAGE: f32 = 2.0;
/// What two pixels of one colour may differ by, 1/255: filtering. Past
/// the limit the texture coordinate runs off the edge, so the sampler picks
/// a coarser mip there and blends the edge row with the rows under it; the
/// steep blue ramp makes that blend a few units. A row stretched over the
/// cap instead carries the ramp on toward the pole, far past this.
const SAME: i32 = 12;

/// A Web Mercator source whose every texel says where it is.
struct Located;

/// The colour of the source at `lon`, `lat` (degrees).
fn located(lon: f64, lat: f64) -> [u8; 4] {
    let red = ((lon + 180.0) / 360.0 * 255.0).round().clamp(0.0, 255.0) as u8;
    let green = if (MARKER.0..=MARKER.1).contains(&lat) {
        230
    } else {
        60
    };
    let limit = MERCATOR_MAX_LAT.to_degrees();
    let blue = ((lat - RAMP_FOOT) / (limit - RAMP_FOOT) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
    [red, green, blue, 255]
}

#[async_trait::async_trait]
impl ImageryProvider for Located {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        c: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        let side = 256u32;
        let n = (1u64 << c.level) as f64;
        let mut img = image::RgbaImage::new(side, side);
        for (px, py, p) in img.enumerate_pixels_mut() {
            let x = (c.x as f64 + (f64::from(px) + 0.5) / f64::from(side)) / n;
            let y = (c.y as f64 + (f64::from(py) + 0.5) / f64::from(side)) / n;
            let g = Projection::WebMercator.from_normalized(x, y);
            *p = image::Rgba(located(g.lon.to_degrees(), g.lat.to_degrees()));
        }
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| RasterError::Image(e.to_string()))?;
        Ok(Fetched::undated(bytes::Bytes::from(png.into_inner())))
    }
}

/// The North Pole on the ellipsoid: the picture's render origin.
fn pole() -> DVec3 {
    geodetic_to_ecef(Geodetic {
        lon: 0.0,
        lat: std::f64::consts::FRAC_PI_2,
        height: 0.0,
    })
}

/// The polar row of the terrain grid at `level`, each tile draped at
/// imagery level `imagery` by the globe's loader, prepared against the pole.
fn polar_row(gpu: &GpuContext, level: u32, imagery: u32) -> Vec<PreparedTile> {
    let (_tree, loader, _heights) = tuile_planetary::globe(
        Ellipsoid,
        Located,
        Ellipsoid::layer(),
        tuile_planetary::GlobeOptions {
            deterministic_floor: true,
            ..Default::default()
        },
    );
    let rows = 1u64 << level;
    (0..2 * rows)
        .map(|x| {
            let id = TileId::from_terrain(level, x, rows - 1);
            let loaded = futures_executor::block_on(loader.load(id)).expect("a polar tile");
            let mut content = match loaded {
                Loaded::Content(content) => Some(content),
                Loaded::Expanded => None,
            }
            .expect("a polar tile with content");
            let drape = futures_executor::block_on(loader.load_drape(id, LayerId(0), imagery))
                .expect("a drape");
            content.imagery = drape.tiles;
            prepare(gpu, &content, pole())
        })
        .collect()
}

/// Straight down on the pole, orthographic, `HALF` metres to each side,
/// east (longitude 0) to the right and longitude 90°E up.
fn from_above(view: f32) -> ViewUniform {
    from_above_within(view, HALF)
}

/// Straight down on the pole, `half` metres to each side.
fn from_above_within(view: f32, half: f64) -> ViewUniform {
    // Render space is ECEF less the pole: the ground lies at z ≤ 0.
    let (top, depth) = (1.0e5, 3.0e6);
    let proj = Mat4::from_cols_array(&[
        (1.0 / half) as f32,
        0.0,
        0.0,
        0.0,
        0.0,
        (1.0 / half) as f32,
        0.0,
        0.0,
        0.0,
        0.0,
        (-1.0 / depth) as f32,
        0.0,
        0.0,
        0.0,
        (top / depth) as f32,
        1.0,
    ]);
    ViewUniform {
        view_proj: proj.to_cols_array(),
        params: [1.0, view, 0.0, 0.0],
        ..Default::default()
    }
}

/// One frame of `tiles`, `SIZE × SIZE`, RGBA8 row by row; black where
/// nothing is drawn.
fn picture(gpu: &GpuContext, tiles: &[PreparedTile], view: &ViewUniform) -> Vec<u8> {
    let make = |label, format, usage, samples| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: SIZE,
                height: SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let msaa = make(
        "polar msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let target = make(
        "polar target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let depth = make(
        "polar depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let (msaa_view, target_view, depth_view) = (
        msaa.create_view(&wgpu::TextureViewDescriptor::default()),
        target.create_view(&wgpu::TextureViewDescriptor::default()),
        depth.create_view(&wgpu::TextureViewDescriptor::default()),
    );
    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    renderer.set_view(&gpu.queue, view);
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("polar pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&target_view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.render(&mut pass, tiles.iter(), false);
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("polar readback"),
        size: u64::from(SIZE * SIZE * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIZE * 4),
                rows_per_image: Some(SIZE),
            },
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let rgba = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    rgba
}

/// The pixel the ground at `lon`, `lat` (degrees) falls on.
fn pixel_at(lon: f64, lat: f64) -> (u32, u32) {
    pixel_within(lon, lat, HALF)
}

/// The pixel the ground at `lon`, `lat` falls on, `half` metres to a side.
fn pixel_within(lon: f64, lat: f64, half: f64) -> (u32, u32) {
    let p = geodetic_to_ecef(Geodetic {
        lon: lon.to_radians(),
        lat: lat.to_radians(),
        height: 0.0,
    }) - pole();
    let col = (p.x / half * 0.5 + 0.5) * f64::from(SIZE);
    let row = (0.5 - p.y / half * 0.5) * f64::from(SIZE);
    (col as u32, row as u32)
}

/// The colour drawn at `lon`, `lat`.
fn at(picture: &[u8], lon: f64, lat: f64) -> [i32; 4] {
    let (col, row) = pixel_at(lon, lat);
    let i = ((row * SIZE + col) * 4) as usize;
    [0, 1, 2, 3].map(|k| i32::from(picture[i + k]))
}

/// The meridians read: away from the antimeridian, where the source's red
/// wraps.
fn meridians() -> impl Iterator<Item = f64> {
    (-15..=15).map(|k| f64::from(k) * 10.0)
}

/// Latitudes from `from` to `to`, degrees, every twentieth of a degree.
fn latitudes(from: f64, to: f64) -> impl Iterator<Item = f64> {
    let steps = ((to - from) * 20.0).round() as i32;
    (0..=steps).map(move |k| from + f64::from(k) / 20.0)
}

fn close(a: [i32; 4], b: [i32; 4]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() <= SAME)
}

#[test]
#[ignore = "slow: gpu: past the limit the polar cap is the row at the limit prolonged, at every level, ~14 s under a software adapter"]
fn past_the_limit_the_cap_is_the_row_at_the_limit_prolonged_alike_at_every_level() {
    let Some(gpu) = gpu() else { return };
    let limit = MERCATOR_MAX_LAT.to_degrees();
    // Past the limit, read from a little beyond it to where a pixel still
    // spans few degrees of longitude.
    let (cap_from, cap_to) = (limit + 0.3, 87.5);
    let mut pictures = Vec::new();
    for (level, imagery) in [(3u32, 5u32), (4, 8)] {
        let tiles = polar_row(&gpu, level, imagery);
        let unlit = picture(&gpu, &tiles, &from_above(VIEW_UNLIT));
        let coverage = picture(&gpu, &tiles, &from_above(VIEW_COVERAGE));

        for lon in meridians() {
            // Never absent, never black: every pixel from 80°N to the pole's
            // neighbourhood has imagery and a colour.
            for lat in latitudes(80.0, cap_to) {
                let c = at(&coverage, lon, lat);
                assert!(
                    !(c[0] > 200 && c[1] < 60 && c[2] > 200),
                    "level {level}: no imagery at {lon}°, {lat}°N (coverage {c:?})"
                );
                let u = at(&unlit, lon, lat);
                assert!(
                    u[..3].iter().any(|v| *v > 8),
                    "level {level}: black at {lon}°, {lat}°N"
                );
            }
            // Past the limit, the colour just past it, all the way.
            let edge = at(&unlit, lon, cap_from);
            for lat in latitudes(cap_from, cap_to) {
                let here = at(&unlit, lon, lat);
                assert!(
                    close(here, edge),
                    "level {level}, imagery {imagery}: at {lon}°, {lat}°N the cap is {here:?}, \
                     not the colour just past the limit {edge:?}"
                );
            }
            // The marker once, below the limit, where the source has it.
            let mut runs = Vec::new();
            let mut inside: Option<f64> = None;
            for lat in latitudes(79.5, cap_to) {
                let marked = at(&unlit, lon, lat)[1] > 145;
                match (marked, inside) {
                    (true, None) => inside = Some(lat),
                    (false, Some(from)) => {
                        runs.push((from, lat));
                        inside = None;
                    }
                    _ => {}
                }
            }
            if let Some(from) = inside {
                runs.push((from, cap_to));
            }
            assert_eq!(
                runs.len(),
                1,
                "level {level}, imagery {imagery}: the marker along {lon}° shows {runs:?}"
            );
            let (from, to) = runs[0];
            assert!(
                (from - MARKER.0).abs() < 0.6 && (to - MARKER.1).abs() < 0.6,
                "level {level}, imagery {imagery}: the marker along {lon}° lies at \
                 {from}–{to}°N, not {}–{}°N",
                MARKER.0,
                MARKER.1
            );
        }
        pictures.push(unlit);
    }
    // The two levels draw the cap alike.
    for lon in meridians() {
        for lat in latitudes(cap_from, cap_to) {
            let (a, b) = (at(&pictures[0], lon, lat), at(&pictures[1], lon, lat));
            assert!(
                close(a, b),
                "at {lon}°, {lat}°N the cap is {a:?} at level 3 and {b:?} at level 4"
            );
        }
    }
}

/// The geometry view: the ground lit by its normals alone, grey.
const VIEW_GEOMETRY: f32 = 3.0;

/// The polar row's level: at level 0 two tiles of 180° meet at the pole,
/// and each lit it by the mean of its own faces there — a normal leaning
/// far toward its own side, so the two halves of the pole's surroundings
/// were lit apart by up to 20 levels. At level 1 the lean is 1.3° and the
/// light near the pole moved by 3 levels at most, under what the tiles'
/// own borders show there: drawn alone, without the neighbours the stitch
/// would settle their common sides with, each tile lights its sides by its
/// own faces. A light check at level 1 could not fail.
const POLE_LEVEL: u32 = 0;
/// The sun's height over the horizon, degrees: low, because the lean is
/// horizontal and the light reads a horizontal normal by the cosine of it.
const POLE_SUN: f64 = 10.0;
/// Half the picture's side on the ground, metres: 1.6 km a pixel.
const POLE_HALF: f64 = 2.0e5;
/// The radius of the circles the light is read on, pixels: round the pole,
/// inside the triangles that meet there and that its normal lights.
const POLE_CIRCLE: f64 = 4.0;
/// Where the light is read away from the pole, degrees of latitude: 0.6°
/// from it, in the middle of each tile, away from both its sides.
const POLE_CONTROL_LAT: f64 = 89.4;

/// The largest less the smallest light on a circle of [`POLE_CIRCLE`]
/// pixels round `centre`, 1/255 of luma.
fn spread_round(picture: &[u8], centre: (u32, u32)) -> f64 {
    let lights: Vec<f64> = (0..32)
        .map(|k| {
            let a = f64::from(k) * std::f64::consts::TAU / 32.0;
            let col = (f64::from(centre.0) + POLE_CIRCLE * a.cos()).round() as u32;
            let row = (f64::from(centre.1) - POLE_CIRCLE * a.sin()).round() as u32;
            let i = ((row * SIZE + col) * 4) as usize;
            let [r, g, b] = [0, 1, 2].map(|k| f64::from(picture[i + k]));
            0.2126 * r + 0.7152 * g + 0.0722 * b
        })
        .collect();
    let most = lights.iter().copied().fold(f64::MIN, f64::max);
    let least = lights.iter().copied().fold(f64::MAX, f64::min);
    most - least
}

/// **The pole is lit by the axis, one light round it.** The polar row of
/// the terrain grid at [`POLE_LEVEL`] — each tile gathering its polar side
/// into the pole, no tile across that side to share it with — lit in the
/// geometry view by a low sun toward longitude 0.
///
/// Every vertex on the Earth's axis is lit by the axis (its normal within
/// 1e-6 of it), whichever tile states it. And the light round the pole is
/// one light: on a small circle round it, the light spreads no more than on
/// the same circle in the middle of each tile near it (what the sun's slant
/// over the curve gives across the circle), plus a level. Each tile lit the
/// pole by the mean of its own faces instead, and the pole's surroundings
/// were lit apart, tile by tile.
///
/// The figures are printed, and the picture saved when
/// `TUILE_POLE_PICTURES` names a directory, before either verdict.
#[test]
fn the_pole_is_lit_by_the_axis_one_light_round_it() {
    let Some(gpu) = gpu() else { return };
    let (_tree, loader, _heights) = tuile_planetary::globe(
        Ellipsoid,
        Located,
        Ellipsoid::layer(),
        tuile_planetary::GlobeOptions {
            deterministic_floor: true,
            ..Default::default()
        },
    );
    let rows = 1u64 << POLE_LEVEL;
    let mut off_the_axis = Vec::new();
    let tiles: Vec<PreparedTile> = (0..2 * rows)
        .map(|x| {
            let id = TileId::from_terrain(POLE_LEVEL, x, rows - 1);
            let content =
                match futures_executor::block_on(loader.load(id)).expect("a polar tile") {
                    Loaded::Content(content) => Some(content),
                    Loaded::Expanded => None,
                }
                .expect("a polar tile with content");
            let origin = content.local_origin_ecef;
            for mesh in &content.meshes {
                let normals = tuile_core::smoothing::vertex_normals(mesh, origin);
                for (p, n) in mesh.positions.iter().zip(&normals) {
                    let at = origin + glam::Vec3::from(*p).as_dvec3();
                    if at.truncate().length() < 1.0 {
                        let axis = glam::Vec3::Z * at.z.signum() as f32;
                        off_the_axis.push((x, (glam::Vec3::from(*n) - axis).length(), *n));
                    }
                }
            }
            prepare(&gpu, &content, pole())
        })
        .collect();
    let elevation = POLE_SUN.to_radians();
    let mut view = from_above_within(VIEW_GEOMETRY, POLE_HALF);
    // The light travels down and away from longitude 0.
    view.sun_dir = [-elevation.cos() as f32, 0.0, -elevation.sin() as f32, 0.0];
    let drawn = picture(&gpu, &tiles, &view);
    if let Some(dir) = std::env::var_os("TUILE_POLE_PICTURES") {
        image::RgbaImage::from_raw(SIZE, SIZE, drawn.clone())
            .expect("image")
            .save(std::path::Path::new(&dir).join("pole-geometry.png"))
            .expect("save");
    }
    let round_the_pole = spread_round(&drawn, pixel_within(0.0, 90.0, POLE_HALF));
    let width = 360.0 / (2 * rows) as f64;
    let mut elsewhere = 0.0f64;
    for k in 0..2 * rows {
        let middle = -180.0 + (k as f64 + 0.5) * width;
        let spread = spread_round(&drawn, pixel_within(middle, POLE_CONTROL_LAT, POLE_HALF));
        println!("tile {k}, {middle}°E at {POLE_CONTROL_LAT}°N: the light spreads {spread:.2}/255");
        elsewhere = elsewhere.max(spread);
    }
    let worst = off_the_axis.iter().map(|o| o.1).fold(0.0f32, f32::max);
    println!(
        "{} vertices on the axis, the farthest lit {worst:e} off it; the light spreads \
         {round_the_pole:.2}/255 round the pole, {elsewhere:.2} at most elsewhere",
        off_the_axis.len()
    );
    assert!(
        round_the_pole <= elsewhere + 1.0,
        "the pole's surroundings are lit apart: the light spreads {round_the_pole:.2}/255 \
         round the pole, {elsewhere:.2} at most on the same circle elsewhere"
    );
    assert!(off_the_axis.len() >= tiles.len(), "every tile has the pole");
    for (x, off, n) in &off_the_axis {
        assert!(
            *off <= 1.0e-6,
            "tile {x}: a vertex on the axis is lit {off:e} off it: {n:?}"
        );
    }
}
