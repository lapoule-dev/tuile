// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A record, not a judgement: how the ground's normals light coarse tiles,
//! at level boundaries, at the pole and on relief.**
//!
//! Each test draws a fixture through the pump as the engine draws it and
//! prints its numbers, prefixed `RECORD`. Each asserts only that the ground it
//! reads was drawn. The numbers are what a change to the ground's normals is
//! decided on. The assertions that change replaces them with come with it.
//!
//! Luminance is the mean of a pixel's red, green and blue as stored (sRGB),
//! in 1/255. A *deviation* is a pixel against the same pixel lit by the
//! reference normal, in the same view:
//!
//! - on the ellipsoid, the reference is the local vertical. The material is
//!   drawn unlit, and the shader lights it by the direction from the Earth's
//!   centre: geocentric, at most 0.19° from the geodetic vertical. That gap
//!   varies smoothly over a tile, so a step across a few pixels does not
//!   carry it;
//! - on relief, the reference is the relief's own continuous normal at each
//!   vertex.
//!
//! The two views are the geometry view (0.15 + 0.85 × Lambert, no imagery)
//! and the real picture with no imagery and no air (ambient 0.25).
//!
//! A machine without a usable adapter skips, with a printed reason.

use super::support;

use glam::{DVec3, Vec3, Vec4Swizzles};

use support::{exacts, gpu, mesh, Scripted};
use tuile_core::budget::FrameDeadline;
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic, WGS84_A};
use tuile_core::source::TileId;
use tuile_terrain::{
    decode, to_ground, Ellipsoid, GeoRect, GeographicTilingScheme, Header, QuantizedMesh, TileCoord,
};
use tuile_wgpu::{
    ContentPump, GpuContext, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES, TEXTURE_FORMAT,
};

/// The picture's side, pixels.
const SIZE: u32 = 256;
/// The views recorded: name, `params`.
const VIEWS: [(&str, [f32; 4]); 2] = [
    ("geometry", [0.0, 3.0, 0.0, 0.0]),
    ("lit", [0.25, 0.0, 0.0, 0.0]),
];

fn rect_of(tile: TileId) -> GeoRect {
    let (z, x, y) = tile.terrain_coord();
    GeographicTilingScheme::default().tile_rect(TileCoord::new(z, x, y))
}

/// The ellipsoid's own tile, as the engine makes ground of it: no normals
/// from its source.
fn ellipsoid(tile: TileId) -> DecodedTileContent {
    let (z, x, y) = tile.terrain_coord();
    let mesh = decode(&Ellipsoid::tile(TileCoord::new(z, x, y))).expect("the ellipsoid's tile");
    to_ground(&mesh, &rect_of(tile))
}

/// `content` lit by the vertical: the reference on the ellipsoid.
fn by_the_vertical(mut content: DecodedTileContent) -> DecodedTileContent {
    for mesh in &mut content.meshes {
        mesh.material.unlit = true;
    }
    content
}

/// East, north and up at `lon`, `lat` (radians, geodetic).
fn enu(lon: f64, lat: f64) -> (DVec3, DVec3, DVec3) {
    let (so, co, sa, ca) = (lon.sin(), lon.cos(), lat.sin(), lat.cos());
    (
        DVec3::new(-so, co, 0.0),
        DVec3::new(-sa * co, -sa * so, ca),
        DVec3::new(ca * co, ca * so, sa),
    )
}

/// A ground point, radians and metres.
fn ground(lon: f64, lat: f64, height: f64) -> DVec3 {
    geodetic_to_ecef(Geodetic { lon, lat, height })
}

/// The direction a sun at `elevation` and `azimuth` (radians, from north
/// toward east) over `lon`, `lat` travels.
fn sun(lon: f64, lat: f64, elevation: f64, azimuth: f64) -> DVec3 {
    let (e, n, u) = enu(lon, lat);
    -((e * azimuth.sin() + n * azimuth.cos()) * elevation.cos() + u * elevation.sin())
}

/// An eye straight above `lon`, `lat` at `height`, `up` up the picture,
/// with a field of `fov` degrees.
struct Camera {
    eye: DVec3,
    view_proj: glam::Mat4,
    fov: f32,
}

impl Camera {
    fn above(lon: f64, lat: f64, height: f64, up: DVec3, fov: f32) -> Self {
        let eye = ground(lon, lat, height);
        let (_, _, vertical) = enu(lon, lat);
        let view =
            glam::camera::rh::view::look_to_mat4(Vec3::ZERO, (-vertical).as_vec3(), up.as_vec3());
        let near = (height * 1.0e-3).max(1.0) as f32;
        let proj = glam::camera::rh::proj::directx::perspective(
            fov.to_radians(),
            1.0,
            near,
            (height * 4.0 + 2.0 * WGS84_A) as f32,
        );
        Self {
            eye,
            view_proj: proj * view,
            fov,
        }
    }

    /// The uniform of view `params`, lit by `sun`; the Earth's centre
    /// stated, which the reference reads.
    fn uniform(&self, params: [f32; 4], sun: DVec3) -> ViewUniform {
        let mut view = ViewUniform {
            view_proj: self.view_proj.to_cols_array(),
            sun_dir: [sun.x as f32, sun.y as f32, sun.z as f32, 0.0],
            params,
            ..Default::default()
        };
        let centre = -self.eye;
        view.atmosphere.earth = [
            centre.x as f32,
            centre.y as f32,
            centre.z as f32,
            WGS84_A as f32,
        ];
        view
    }

    /// The physical atmosphere over this view, the sun travelling `sun`:
    /// what a viewer with its lighting on draws the ground through.
    fn sky(&self, sun: DVec3) -> tuile_wgpu::SkyFrame {
        let forward = -self.eye.normalize();
        let up = (DVec3::Z - forward * DVec3::Z.dot(forward)).normalize_or(DVec3::X);
        tuile_wgpu::SkyFrame {
            bodies: tuile_wgpu::Lights::fixed(-sun, None).at(0.0, self.eye),
            view: tuile_wgpu::SkyView {
                eye: self.eye,
                render_origin: self.eye,
                forward,
                up,
                fov_y: f64::from(self.fov).to_radians(),
                aspect: 1.0,
                height_px: SIZE,
                ground_height: 0.0,
            },
            wall: 0.0,
        }
    }

    /// The pixel `p` (ECEF) falls on, if in the picture.
    fn pixel(&self, p: DVec3) -> Option<(u32, u32)> {
        let clip = self.view_proj * (p - self.eye).as_vec3().extend(1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.xy() / clip.w;
        let col = (ndc.x * 0.5 + 0.5) * SIZE as f32;
        let row = (0.5 - ndc.y * 0.5) * SIZE as f32;
        let inside = |v: f32| (1.0..(SIZE - 1) as f32).contains(&v);
        (inside(col) && inside(row)).then_some((col as u32, row as u32))
    }
}

/// A picture's luminance, row by row, 1/255; 0 where nothing is drawn.
struct Picture(Vec<f32>);

impl Picture {
    /// The mean over the 3 × 3 pixels round `p`'s, if `p` is in the
    /// picture and drawn.
    fn at(&self, camera: &Camera, p: DVec3) -> Option<f32> {
        let (col, row) = camera.pixel(p)?;
        let mut sum = 0.0;
        for r in row - 1..=row + 1 {
            for c in col - 1..=col + 1 {
                let v = self.0[(r * SIZE + c) as usize];
                if v <= 0.0 {
                    return None;
                }
                sum += v;
            }
        }
        Some(sum / 9.0)
    }
}

/// `tiles` drawn together by one pump, stitched as the engine draws them.
fn drawn(
    gpu: &GpuContext,
    tiles: &[(TileId, DecodedTileContent)],
    camera: &Camera,
    view: &ViewUniform,
) -> Picture {
    let ids: Vec<TileId> = tiles.iter().map(|t| t.0).collect();
    let mut messages = vec![support::select(exacts(&ids), 1)];
    messages.extend(tiles.iter().map(|(id, c)| mesh(*id, 1, c.clone())));
    let mut stream = Scripted::new(messages);
    let mut pump = ContentPump::new(camera.eye);
    pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    picture(gpu, &mut pump, camera.eye, view)
}

/// Normals as uploaded: of each vertex of `tile`'s meshes, its place (ECEF)
/// and its normal.
fn uploaded_normals(
    gpu: &GpuContext,
    tiles: &[(TileId, DecodedTileContent)],
    tile: TileId,
    eye: DVec3,
) -> Vec<(DVec3, DVec3)> {
    let ids: Vec<TileId> = tiles.iter().map(|t| t.0).collect();
    let mut messages = vec![support::select(exacts(&ids), 1)];
    messages.extend(tiles.iter().map(|(id, c)| mesh(*id, 1, c.clone())));
    let mut stream = Scripted::new(messages);
    let mut pump = ContentPump::new(eye);
    pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    let prepared = pump.prepared(tile).expect("uploaded");
    let origin = prepared.origin_ecef();
    prepared
        .uploaded_meshes()
        .iter()
        .flat_map(|m| {
            let normals = m.normals.clone().expect("normals");
            m.positions
                .iter()
                .zip(normals)
                .map(|(p, n)| {
                    (
                        origin + Vec3::from(*p).as_dvec3(),
                        Vec3::from(n).as_dvec3().normalize(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// One frame of what `pump` draws, `SIZE × SIZE`.
fn picture(gpu: &GpuContext, pump: &mut ContentPump, eye: DVec3, view: &ViewUniform) -> Picture {
    picture_under(gpu, pump, eye, view, None)
}

/// [`picture`], under the physical atmosphere of `sky` when there is one:
/// the lit picture of a viewer with its lighting on.
fn picture_under(
    gpu: &GpuContext,
    pump: &mut ContentPump,
    eye: DVec3,
    view: &ViewUniform,
    sky: Option<&tuile_wgpu::SkyFrame>,
) -> Picture {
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
        "record msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let target = make(
        "record target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let depth = make(
        "record depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let (msaa_view, view_of_target, depth_view) = (
        msaa.create_view(&wgpu::TextureViewDescriptor::default()),
        target.create_view(&wgpu::TextureViewDescriptor::default()),
        depth.create_view(&wgpu::TextureViewDescriptor::default()),
    );
    let mut renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    pump.rebase(&gpu.queue, eye);
    renderer.set_view(&gpu.queue, view);
    renderer.set_sky(gpu, sky);
    let (drawn, _) = pump.resolve(gpu);
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("record pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&view_of_target),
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
        renderer.render(&mut pass, drawn.exact.into_iter(), false);
        renderer.render_fallback(&mut pass, drawn.fallback.into_iter());
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("record readback"),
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
    Picture(
        rgba.as_chunks::<4>()
            .0
            .iter()
            .map(|px| (f32::from(px[0]) + f32::from(px[1]) + f32::from(px[2])) / 3.0)
            .collect(),
    )
}

/// `tile`'s four children.
fn children(tile: TileId) -> [TileId; 4] {
    let (z, x, y) = tile.terrain_coord();
    [
        TileId::from_terrain(z + 1, 2 * x, 2 * y),
        TileId::from_terrain(z + 1, 2 * x + 1, 2 * y),
        TileId::from_terrain(z + 1, 2 * x, 2 * y + 1),
        TileId::from_terrain(z + 1, 2 * x + 1, 2 * y + 1),
    ]
}

/// The angle between `a` and `b`, degrees.
fn degrees(a: DVec3, b: DVec3) -> f64 {
    a.dot(b).clamp(-1.0, 1.0).acos().to_degrees()
}

/// **The ocean's squares.** A coarse tile of the ellipsoid (level 2, 45° a
/// side, 32 chords) among its eight same-level neighbours, then the same
/// tile with every neighbour split into its four children: a tile on a
/// level boundary on all four sides. Sun at 45° from the east over the
/// tile's centre. Recorded, in each view: the deviation at the centre, just
/// inside each side's middle and each corner, and just outside each side's
/// middle; and, from the uploaded normals, how far they lean from the
/// vertical inside the tile and on its sides, and how much of that lean
/// points to the tile's centre.
#[test]
#[ignore = "slow: gpu: record a coarse tile among its level and on a level boundary, ~37 s on the CI runner"]
fn record_a_coarse_tile_among_its_level_and_on_a_level_boundary() {
    let Some(gpu) = gpu() else { return };
    let tile = TileId::from_terrain(2, 3, 2);
    let rect = rect_of(tile);
    let (lon, lat) = rect.center();
    let (_, north, _) = enu(lon, lat);
    let camera = Camera::above(lon, lat, 9.0e6, north, 50.0);
    let light = sun(lon, lat, 45f64.to_radians(), 90f64.to_radians());

    let (z, x, y) = tile.terrain_coord();
    let around: Vec<TileId> = (y - 1..=y + 1)
        .flat_map(|ty| (x - 1..=x + 1).map(move |tx| TileId::from_terrain(z, tx, ty)))
        .filter(|t| *t != tile)
        .collect();
    let among = std::iter::once(tile)
        .chain(around.iter().copied())
        .collect::<Vec<_>>();
    let boundary = std::iter::once(tile)
        .chain(around.iter().flat_map(|t| children(*t)))
        .collect::<Vec<_>>();

    // Where to read, as fractions of the tile's rectangle.
    let (inside, outside) = (0.03, -0.03);
    let at = |fu: f64, fv: f64| {
        ground(
            rect.west + fu * rect.width(),
            rect.south + fv * rect.height(),
            0.0,
        )
    };
    let places: [(&str, f64, f64); 13] = [
        ("centre", 0.5, 0.5),
        ("E in", 1.0 - inside, 0.5),
        ("E out", 1.0 - outside, 0.5),
        ("W in", inside, 0.5),
        ("W out", outside, 0.5),
        ("N in", 0.5, 1.0 - inside),
        ("N out", 0.5, 1.0 - outside),
        ("S in", 0.5, inside),
        ("S out", 0.5, outside),
        ("NE in", 1.0 - inside, 1.0 - inside),
        ("NW in", inside, 1.0 - inside),
        ("SE in", 1.0 - inside, inside),
        ("SW in", inside, inside),
    ];

    for (config, ids) in [
        ("among its level", &among),
        ("on a level boundary", &boundary),
    ] {
        let tiles: Vec<_> = ids.iter().map(|t| (*t, ellipsoid(*t))).collect();
        let reference: Vec<_> = ids
            .iter()
            .map(|t| (*t, by_the_vertical(ellipsoid(*t))))
            .collect();
        for (name, params) in VIEWS {
            let view = camera.uniform(params, light);
            let (seen, want) = (
                drawn(&gpu, &tiles, &camera, &view),
                drawn(&gpu, &reference, &camera, &view),
            );
            let mut line = format!("RECORD squares, {config}, {name} view, deviation 1/255:");
            for (label, fu, fv) in places {
                let p = at(fu, fv);
                let (s, w) = (
                    seen.at(&camera, p).expect("drawn"),
                    want.at(&camera, p).expect("drawn"),
                );
                line += &format!(" {label} {:+.2} ({s:.1});", s - w);
            }
            println!("{line}");
        }
        // The normals as uploaded, against the vertical where they are.
        let centre = at(0.5, 0.5);
        let (mut most_in, mut most_side, mut lean_in, mut sides) = (0.0f64, 0.0f64, 0.0f64, 0);
        for (p, n) in uploaded_normals(&gpu, &tiles, tile, camera.eye) {
            let g = ecef_to_geodetic(p);
            if g.height < -1.0 {
                continue; // a skirt
            }
            let (_, _, up) = enu(g.lon, g.lat);
            let fu = (g.lon - rect.west) / rect.width();
            let fv = (g.lat - rect.south) / rect.height();
            let on_side = [fu, fv]
                .iter()
                .any(|f| f.abs() < 1.0e-6 || (1.0 - f).abs() < 1.0e-6);
            let off = degrees(n, up);
            if on_side {
                most_side = most_side.max(off);
                let to_centre = (centre - p) - up * (centre - p).dot(up);
                lean_in += (n - up * n.dot(up))
                    .dot(to_centre.normalize())
                    .asin()
                    .to_degrees();
                sides += 1;
            } else {
                most_in = most_in.max(off);
            }
        }
        println!(
            "RECORD squares, {config}, normals: inside up to {most_in:.3}° off the vertical, \
             on the sides up to {most_side:.3}°, leaning to the centre {:+.3}° on average \
             over {sides} side vertices",
            lean_in / f64::from(sides.max(1))
        );
    }
}

/// **The pole under a low sun.** The polar row of the ellipsoid's grid at
/// level 1 (four tiles) and level 3 (sixteen), seen from above the North
/// Pole, the sun 10° high over longitude 0. Recorded, in each view, round
/// circles at 89.5°N and 88°N, a degree of longitude apart: the
/// deviation's least, greatest and mean, and the largest jump between two
/// neighbouring degrees, against the same for the reference. And the
/// uploaded normals at the pole itself.
#[test]
#[ignore = "slow: gpu: record the light round the pole under a low sun, ~67 s on the CI runner"]
fn record_the_light_round_the_pole_under_a_low_sun() {
    let Some(gpu) = gpu() else { return };
    let pole_lat = std::f64::consts::FRAC_PI_2;
    let light = sun(0.0, pole_lat, 10f64.to_radians(), 180f64.to_radians());
    for level in [1u32, 3] {
        let rows = 1u64 << level;
        let ids: Vec<TileId> = (0..2 * rows)
            .map(|x| TileId::from_terrain(level, x, rows - 1))
            .collect();
        let tiles: Vec<_> = ids.iter().map(|t| (*t, ellipsoid(*t))).collect();
        let reference: Vec<_> = ids
            .iter()
            .map(|t| (*t, by_the_vertical(ellipsoid(*t))))
            .collect();
        for circle in [89.5f64, 88.0] {
            // The circle a third of the picture across.
            let radius = (90.0 - circle).to_radians() * WGS84_A;
            let camera = Camera::above(0.0, pole_lat, 3.0 * radius, DVec3::X, 50.0);
            for (name, params) in VIEWS {
                let view = camera.uniform(params, light);
                let (seen, want) = (
                    drawn(&gpu, &tiles, &camera, &view),
                    drawn(&gpu, &reference, &camera, &view),
                );
                let (mut dev, mut refs) = (Vec::new(), Vec::new());
                for k in 0..360 {
                    let p = ground(f64::from(k).to_radians(), circle.to_radians(), 0.0);
                    let (s, w) = (
                        seen.at(&camera, p).expect("drawn"),
                        want.at(&camera, p).expect("drawn"),
                    );
                    dev.push(s - w);
                    refs.push(w);
                }
                let spread = |v: &[f32]| {
                    let lo = v.iter().copied().fold(f32::MAX, f32::min);
                    let hi = v.iter().copied().fold(f32::MIN, f32::max);
                    let mean = v.iter().sum::<f32>() / v.len() as f32;
                    let jump = (0..v.len())
                        .map(|i| (v[(i + 1) % v.len()] - v[i]).abs())
                        .fold(0.0f32, f32::max);
                    (lo, hi, mean, jump)
                };
                let (lo, hi, mean, jump) = spread(&dev);
                let (rlo, rhi, rmean, rjump) = spread(&refs);
                println!(
                    "RECORD pole, level {level}, {name} view, {circle}°N: deviation \
                     {lo:+.2}..{hi:+.2} mean {mean:+.2}, largest jump {jump:.2}; reference \
                     {rlo:.1}..{rhi:.1} mean {rmean:.1}, largest jump {rjump:.2}"
                );
            }
        }
        // The pole's own normals, tile by tile.
        let mut at_pole = Vec::new();
        for id in &ids {
            let most = uploaded_normals(&gpu, &tiles, *id, ground(0.0, pole_lat, 1.0e5))
                .iter()
                .filter(|(p, _)| ecef_to_geodetic(*p).lat > (89.9999f64).to_radians())
                .map(|(_, n)| degrees(*n, DVec3::Z))
                .fold(0.0f64, f64::max);
            at_pole.push(format!("{most:.2}"));
        }
        println!(
            "RECORD pole, level {level}, normals at the pole, degrees off the axis, tile by \
             tile: {}",
            at_pole.join(" ")
        );
    }
}

/// A grid of `steps` chords a side over `tile`, heights `relief(lon, lat)`,
/// as the engine makes ground of it, with no normals from its source.
fn ground_over(tile: TileId, steps: usize, relief: &dyn Fn(f64, f64) -> f64) -> DecodedTileContent {
    let rect = rect_of(tile);
    let (lon, lat) = rect.center();
    let c = ground(lon, lat, 0.0);
    let n = steps + 1;
    let (mut u, mut v, mut heights) = (Vec::new(), Vec::new(), Vec::new());
    for row in 0..n {
        for col in 0..n {
            let (fu, fv) = (col as f64 / steps as f64, row as f64 / steps as f64);
            u.push(fu);
            v.push(fv);
            heights.push(relief(
                rect.west + fu * rect.width(),
                rect.south + fv * rect.height(),
            ));
        }
    }
    let (low, high) = heights
        .iter()
        .fold((f64::MAX, f64::MIN), |(l, h), x| (l.min(*x), h.max(*x)));
    let mut indices = Vec::new();
    for row in 0..steps {
        for col in 0..steps {
            let i = (row * n + col) as u32;
            let (a, b, cc, d) = (i, i + 1, i + n as u32, i + n as u32 + 1);
            indices.extend_from_slice(&[a, b, cc, cc, b, d]);
        }
    }
    let at = |col: usize, row: usize| (row * n + col) as u32;
    let mesh = QuantizedMesh {
        header: Header {
            center: [c.x, c.y, c.z],
            min_height: low as f32,
            max_height: high as f32,
            bounding_sphere_center: [c.x, c.y, c.z],
            bounding_sphere_radius: 1.0e6,
            horizon_occlusion: [0.0; 3],
        },
        u,
        v,
        height: heights
            .iter()
            .map(|h| (h - low) / (high - low).max(1.0e-9))
            .collect(),
        indices,
        normals: None,
        edges: [
            (0..n).map(|row| at(0, row)).collect(),
            (0..n).map(|col| at(col, 0)).collect(),
            (0..n).map(|row| at(n - 1, row)).collect(),
            (0..n).map(|col| at(col, n - 1)).collect(),
        ],
        metadata_available: None,
        watermask: None,
        cut: 0,
    };
    to_ground(&mesh, &rect)
}

/// Metres east of the meridian `west`, at `lat`.
fn east_of(west: f64, lon: f64, lat: f64) -> f64 {
    (lon - west) * WGS84_A * lat.cos()
}

/// `content` lit by its faces, as the ground was before it was lit smooth:
/// each triangle its own three vertices, each with the triangle's normal.
fn by_its_faces(mut content: DecodedTileContent) -> DecodedTileContent {
    for mesh in &mut content.meshes {
        let uvs = mesh.uvs.clone().expect("uvs");
        let (mut positions, mut normals, mut flat_uvs) = (Vec::new(), Vec::new(), Vec::new());
        for t in mesh.indices.as_chunks::<3>().0 {
            let p = |i: u32| Vec3::from(mesh.positions[i as usize]);
            let face = (p(t[1]) - p(t[0]))
                .cross(p(t[2]) - p(t[0]))
                .normalize_or_zero();
            for i in t {
                positions.push(mesh.positions[*i as usize]);
                normals.push(face.to_array());
                flat_uvs.push(uvs[*i as usize]);
            }
        }
        mesh.indices = (0..positions.len() as u32).collect();
        mesh.positions = positions;
        mesh.normals = Some(normals);
        mesh.uvs = Some(flat_uvs);
    }
    content
}

/// `content` lit by the continuous relief's normal at each vertex:
/// `slope(lon, lat)` is its gradient east, north (metres a metre).
fn by_the_relief(
    mut content: DecodedTileContent,
    slope: &dyn Fn(f64, f64) -> (f64, f64),
) -> DecodedTileContent {
    let origin = content.local_origin_ecef;
    for mesh in &mut content.meshes {
        mesh.normals = Some(
            mesh.positions
                .iter()
                .map(|p| {
                    let g = ecef_to_geodetic(origin + Vec3::from(*p).as_dvec3());
                    let (e, n, u) = enu(g.lon, g.lat);
                    let (de, dn) = slope(g.lon, g.lat);
                    (u - e * de - n * dn).normalize().as_vec3().to_array()
                })
                .collect(),
        );
    }
    content
}

/// **Relief on a coarse tile under a low sun**, lit three ways: by its
/// faces (the ground before it was lit smooth), by the ground's smooth
/// normals (now), and by the continuous relief's normal at each vertex.
/// Recorded in each view: the mean luminance over the slopes that face the
/// sun, over those that face away, and the contrast between them.
///
/// Three reliefs over one level-9 tile of 16 chords (1.8 km a chord), the
/// sun 15° high in the east: ridges along the meridians 4 chords and 8
/// chords from crest to crest, 400 m high, and a plane rising westward one
/// metre in five. On the plane, faces and smooth normals must agree inside
/// the tile: any gap there is a bias, not smoothing. The normals uploaded
/// on the plane are recorded too, against the plane's: inside the tile and
/// on its sides, and how much they lean to its centre.
#[test]
#[ignore = "slow: gpu: record relief on a coarse tile under a low sun, ~76 s on the CI runner"]
fn record_relief_on_a_coarse_tile_under_a_low_sun() {
    let Some(gpu) = gpu() else { return };
    let tile = TileId::from_terrain(9, 520, 380);
    let rect = rect_of(tile);
    let (lon, lat) = rect.center();
    let (_, north, _) = enu(lon, lat);
    let camera = Camera::above(lon, lat, 4.0e4, north, 50.0);
    let light = sun(lon, lat, 15f64.to_radians(), 90f64.to_radians());
    let chord = east_of(rect.west, rect.east, lat) / 16.0;

    type Relief = Box<dyn Fn(f64, f64) -> f64>;
    type Slope = Box<dyn Fn(f64, f64) -> (f64, f64)>;
    let ridge = |wave: f64| -> (Relief, Slope) {
        let k = std::f64::consts::TAU / wave;
        let west = rect.west;
        (
            Box::new(move |lon: f64, lat: f64| {
                1_500.0 + 400.0 * (k * east_of(west, lon, lat)).cos()
            }),
            Box::new(move |lon: f64, lat: f64| {
                (-400.0 * k * (k * east_of(west, lon, lat)).sin(), 0.0)
            }),
        )
    };
    let plane = || -> (Relief, Slope) {
        let west = rect.west;
        (
            Box::new(move |lon: f64, lat: f64| 1_500.0 + 0.2 * (8_000.0 - east_of(west, lon, lat))),
            Box::new(|_: f64, _: f64| (-0.2, 0.0)),
        )
    };

    for (name, (relief, slope)) in [
        ("ridges 4 chords apart", ridge(4.0 * chord)),
        ("ridges 8 chords apart", ridge(8.0 * chord)),
        ("a plane, 1 in 5", plane()),
    ] {
        let content = ground_over(tile, 16, &*relief);
        let ways = [
            ("faces", by_its_faces(content.clone())),
            ("smooth", content.clone()),
            ("relief", by_the_relief(content.clone(), &*slope)),
        ];
        // The places read: the middle of the tile, every 50 m east on
        // thirteen lines a kilometre apart, each classed by the relief's
        // slope there.
        let samples: Vec<(DVec3, f64)> = (-6..=6)
            .flat_map(|row| {
                let lat_k = lat + f64::from(row) * 1_000.0 / WGS84_A;
                let (relief, slope) = (&relief, &slope);
                (-180..=180).map(move |col| {
                    let lon_k = lon + f64::from(col) * 50.0 / (WGS84_A * lat_k.cos());
                    (
                        ground(lon_k, lat_k, relief(lon_k, lat_k)),
                        slope(lon_k, lat_k).0,
                    )
                })
            })
            .collect();
        let steepest = samples.iter().map(|s| s.1.abs()).fold(0.0, f64::max);
        for (view_name, params) in VIEWS {
            let view = camera.uniform(params, light);
            let mut line = format!("RECORD relief, {name}, {view_name} view:");
            for (way, content) in &ways {
                let seen = drawn(&gpu, &[(tile, content.clone())], &camera, &view);
                let (mut toward, mut away, mut all) = (Vec::new(), Vec::new(), Vec::new());
                for (p, de) in &samples {
                    let v = seen.at(&camera, *p).expect("drawn");
                    all.push(v);
                    // Facing east, toward the sun: the ground falls eastward.
                    if steepest > 0.0 && *de < -0.3 * steepest {
                        toward.push(v);
                    } else if steepest > 0.0 && *de > 0.3 * steepest {
                        away.push(v);
                    }
                }
                let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
                let (t, a) = (mean(&toward), mean(&away));
                line += &format!(
                    " {way}: toward {t:.1}, away {a:.1}, contrast {:.1}, all {:.1};",
                    t - a,
                    mean(&all)
                );
            }
            println!("{line}");
        }
        if name.starts_with("a plane") {
            let want = |p: DVec3| {
                let g = ecef_to_geodetic(p);
                let (e, n, u) = enu(g.lon, g.lat);
                let (de, dn) = slope(g.lon, g.lat);
                (u - e * de - n * dn).normalize()
            };
            let centre = ground(lon, lat, relief(lon, lat));
            let (mut most_in, mut most_side, mut lean_in, mut sides) = (0.0f64, 0.0f64, 0.0f64, 0);
            let tiles = [(tile, content.clone())];
            for (p, n) in uploaded_normals(&gpu, &tiles, tile, camera.eye) {
                let g = ecef_to_geodetic(p);
                if g.height < relief(g.lon, g.lat) - 1.0 {
                    continue; // a skirt
                }
                let fu = (g.lon - rect.west) / rect.width();
                let fv = (g.lat - rect.south) / rect.height();
                let on_side = [fu, fv]
                    .iter()
                    .any(|f| f.abs() < 1.0e-6 || (1.0 - f).abs() < 1.0e-6);
                let w = want(p);
                if on_side {
                    most_side = most_side.max(degrees(n, w));
                    let to_centre = (centre - p) - w * (centre - p).dot(w);
                    lean_in += (n - w * n.dot(w))
                        .dot(to_centre.normalize())
                        .asin()
                        .to_degrees();
                    sides += 1;
                } else {
                    most_in = most_in.max(degrees(n, w));
                }
            }
            println!(
                "RECORD relief, {name}, normals against the plane's: inside up to \
                 {most_in:.3}°, on the sides up to {most_side:.3}°, leaning to the centre \
                 {:+.3}° on average over {sides} side vertices",
                lean_in / f64::from(sides.max(1))
            );
        }
    }
}

/// A terrain source of minimal ocean tiles: each tile a fan of four
/// triangles from a centre vertex over its four corners, every height 0,
/// with the geodetic vertical as its normals when `normals`.
struct Fans {
    normals: bool,
    /// The heights of the tiles of level 5 in column `.0`: its corners'
    /// and its centre's, metres.
    deep: Option<(u64, f64, f64)>,
}

impl Fans {
    fn tile(&self, coord: TileCoord) -> Vec<u8> {
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let (corner, middle) = match self.deep {
            Some((x, corner, middle)) if coord.level == 5 && coord.x == x => (corner, middle),
            _ => (0.0, 0.0),
        };
        let heights = [corner, corner, middle, corner, corner];
        let (low, high) = (corner.min(middle), corner.max(middle));
        // South-west, south-east, centre, north-east, north-west: the order
        // the triangles first name them in, as the format's index coding
        // asks.
        let (u, v) = ([0.0, 1.0, 0.5, 1.0, 0.0], [0.0, 0.0, 0.5, 1.0, 1.0]);
        let (lon, lat) = rect.center();
        let centre = ground(lon, lat, 0.0);
        let normals: Vec<[f32; 3]> = u
            .iter()
            .zip(v)
            .map(|(fu, fv)| {
                let (_, _, up) = enu(
                    rect.west + fu * rect.width(),
                    rect.south + fv * rect.height(),
                );
                up.as_vec3().to_array()
            })
            .collect();
        let header = Header {
            center: centre.to_array(),
            min_height: low as f32,
            max_height: high as f32,
            bounding_sphere_center: centre.to_array(),
            bounding_sphere_radius: rect.width().max(rect.height()) * WGS84_A,
            horizon_occlusion: (centre / WGS84_A).to_array(),
        };
        tuile_terrain::decode::encode(
            &header,
            &u,
            &v,
            &heights.map(|h| (h - low) / (high - low).max(1.0)),
            &[0, 1, 2, 1, 3, 2, 3, 4, 2, 4, 0, 2],
            self.normals.then_some(normals.as_slice()),
            &[vec![0, 4], vec![0, 1], vec![1, 3], vec![4, 3]],
        )
    }
}

#[async_trait::async_trait]
impl tuile_terrain::TerrainSource for Fans {
    async fn fetch_tile(
        &self,
        coord: TileCoord,
    ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError> {
        Ok(tuile_core::fetch::Fetched::undated(self.tile(coord)))
    }
}

/// Web Mercator imagery of one colour.
struct Flat;

/// The colour [`Flat`] serves, sRGB: a bright blue unless set darker.
static FLAT_COLOUR: std::sync::Mutex<[u8; 3]> = std::sync::Mutex::new([40, 70, 120]);

#[async_trait::async_trait]
impl tuile_core::raster::ImageryProvider for Flat {
    fn tiling_scheme(&self) -> tuile_core::raster::TilingScheme {
        tuile_core::raster::TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _: tuile_core::raster::ImageryCoord,
    ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, tuile_core::raster::RasterError> {
        let [r, g, b] = *FLAT_COLOUR.lock().expect("the colour");
        let img = image::RgbaImage::from_pixel(256, 256, image::Rgba([r, g, b, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| tuile_core::raster::RasterError::Image(e.to_string()))?;
        Ok(tuile_core::fetch::Fetched::undated(bytes::Bytes::from(
            png.into_inner(),
        )))
    }
}

/// `ids` as the globe's loader makes them over [`Fans`]: mesh and drape.
fn fans(
    ids: &[TileId],
    normals: bool,
    deep: Option<(u64, f64, f64)>,
) -> Vec<(TileId, DecodedTileContent)> {
    let (_tree, loader, _heights) = tuile_planetary::globe(
        Fans { normals, deep },
        Flat,
        Ellipsoid::layer(),
        tuile_planetary::GlobeOptions {
            deterministic_floor: true,
            decode_normals: true,
            ..Default::default()
        },
    );
    ids.iter()
        .map(|id| {
            let loaded = futures_executor::block_on(loader.load(*id)).expect("a tile");
            let mut content = match loaded {
                tuile_core::source::Loaded::Content(c) => Some(c),
                tuile_core::source::Loaded::Expanded => None,
            }
            .expect("content");
            let (z, _, _) = id.terrain_coord();
            let drape = futures_executor::block_on(loader.load_drape(
                *id,
                tuile_core::budget::LayerId(0),
                z + 1,
            ))
            .expect("a drape");
            content.imagery = drape.tiles;
            (*id, content)
        })
        .collect()
}

/// `tiles` drawn by one pump, stitched or not.
fn drawn_stitched(
    gpu: &GpuContext,
    tiles: &[(TileId, DecodedTileContent)],
    camera: &Camera,
    view: &ViewUniform,
    stitching: bool,
    sky: Option<&tuile_wgpu::SkyFrame>,
) -> (Picture, Vec<Vec<(DVec3, DVec3)>>) {
    let ids: Vec<TileId> = tiles.iter().map(|t| t.0).collect();
    let mut messages = vec![support::select(exacts(&ids), 1)];
    messages.extend(tiles.iter().map(|(id, c)| mesh(*id, 1, c.clone())));
    let mut stream = Scripted::new(messages);
    let mut pump = ContentPump::new(camera.eye);
    pump.set_stitching(stitching.then_some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    let normals = ids
        .iter()
        .map(|id| {
            let prepared = pump.prepared(*id).expect("uploaded");
            let origin = prepared.origin_ecef();
            prepared
                .uploaded_meshes()
                .iter()
                .flat_map(|m| {
                    let ns = m.normals.clone().expect("normals");
                    m.positions
                        .iter()
                        .zip(ns)
                        .map(|(p, n)| {
                            (
                                origin + Vec3::from(*p).as_dvec3(),
                                Vec3::from(n).as_dvec3().normalize(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        })
        .collect();
    (
        picture_under(gpu, &mut pump, camera.eye, view, sky),
        normals,
    )
}

/// **The ocean's squares, on minimal tiles.** A block of 4 × 4 level-5
/// tiles (5.625° a side), each a fan of four triangles from a centre vertex
/// as a real ocean tile is, drawn through the globe's loader and the pump.
/// The block either straddles the corner where the level-1 borders cross
/// (90°W, the equator), or lies inside one level-2 tile (crossing level-3
/// and level-4 borders only): the control. Lit view, geometry view and the
/// lit view with the air; sun 45° and 20° high in the east over the
/// block's centre; the tile's normals its source's (the vertical) or the
/// engine's own; stitching on and off.
///
/// Recorded per configuration: over the block's tiles, the deviation from
/// the vertical-lit picture at centres, mid-sides and corners, and the
/// largest step across a tile's edge; then, for one configuration, tile by
/// tile; and per tile the uploaded normals' lean at the centre vertex and
/// the corners.
#[test]
#[ignore = "slow: gpu: record minimal ocean tiles on and off an ancestor border, ~494 s on the CI runner"]
fn record_minimal_ocean_tiles_on_and_off_an_ancestor_border() {
    let Some(gpu) = gpu() else { return };
    let blocks = [("on the borders", 14u64, 14u64), ("inside", 9, 17)];
    for (block, x0, y0) in blocks {
        let ids: Vec<TileId> = (y0..y0 + 4)
            .flat_map(|y| (x0..x0 + 4).map(move |x| TileId::from_terrain(5, x, y)))
            .collect();
        let west = rect_of(ids[0]).west;
        let south = rect_of(ids[0]).south;
        let east = rect_of(ids[15]).east;
        let north = rect_of(ids[15]).north;
        let (lon, lat) = (0.5 * (west + east), 0.5 * (south + north));
        let (_, up_picture, _) = enu(lon, lat);
        let camera = Camera::above(lon, lat, 4.0e6, up_picture, 50.0);
        for normals in [true, false] {
            let tiles = fans(&ids, normals, None);
            let vertical = fans(&ids, true, None);
            let reference: Vec<_> = tiles
                .iter()
                .map(|(id, c)| (*id, by_the_vertical(c.clone())))
                .collect();
            for stitching in [true, false] {
                for (first_sun, elevation) in [(true, 45f64), (false, 20.0)] {
                    let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
                    let air = {
                        let mut v = camera.uniform([0.25, 0.0, 0.0, 0.0], light);
                        v.atmosphere = tuile_atmosphere::AerialPerspective::new(
                            camera.eye,
                            camera.eye,
                            &tuile_atmosphere::Sun::from_direction(-light),
                            1.0,
                        );
                        v
                    };
                    let physical = camera.sky(light);
                    let views = [
                        ("geometry", camera.uniform(VIEWS[0].1, light), None),
                        ("lit", camera.uniform(VIEWS[1].1, light), None),
                        ("lit+air", air, None),
                        (
                            "physical",
                            camera.uniform(VIEWS[1].1, light),
                            Some(physical),
                        ),
                    ];
                    for (name, view, sky) in views {
                        let (seen, uploaded) =
                            drawn_stitched(&gpu, &tiles, &camera, &view, stitching, sky.as_ref());
                        // Under the physical air a material lit by the
                        // vertical is drawn as a photograph, not as ground:
                        // there the reference is the block with the source's
                        // vertical normals.
                        let (want, _) = drawn_stitched(
                            &gpu,
                            if sky.is_some() { &vertical } else { &reference },
                            &camera,
                            &view,
                            stitching,
                            sky.as_ref(),
                        );
                        let dev = |p: DVec3| -> f32 {
                            seen.at(&camera, p).expect("drawn")
                                - want.at(&camera, p).expect("drawn")
                        };
                        let place = |id: TileId, fu: f64, fv: f64| {
                            let r = rect_of(id);
                            ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
                        };
                        let (mut centres, mut mids, mut corners, mut steps) =
                            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                        let mut grid = String::new();
                        for (k, id) in ids.iter().enumerate() {
                            let c = dev(place(*id, 0.5, 0.5));
                            centres.push(c);
                            let m = [(0.5, 0.04), (0.5, 0.96), (0.04, 0.5), (0.96, 0.5)]
                                .map(|(u, v)| dev(place(*id, u, v)));
                            mids.extend(m);
                            corners.extend(
                                [(0.04, 0.04), (0.96, 0.04), (0.96, 0.96), (0.04, 0.96)]
                                    .map(|(u, v)| dev(place(*id, u, v))),
                            );
                            // Across the east and north sides, to the
                            // neighbour inside the block.
                            if k % 4 < 3 {
                                steps.push((m[3] - dev(place(*id, 1.04, 0.5))).abs());
                            }
                            if k / 4 < 3 {
                                steps.push((m[1] - dev(place(*id, 0.5, 1.04))).abs());
                            }
                            let (_, tx, ty) = id.terrain_coord();
                            grid += &format!(
                                " ({tx},{ty}) {c:+.1}/{:+.1};",
                                m.iter().sum::<f32>() / 4.0
                            );
                        }
                        let stats = |v: &[f32]| {
                            let lo = v.iter().copied().fold(f32::MAX, f32::min);
                            let hi = v.iter().copied().fold(f32::MIN, f32::max);
                            format!("{lo:+.1}..{hi:+.1}")
                        };
                        println!(
                            "RECORD fans, {block}, source normals {normals}, stitching \
                             {stitching}, sun {elevation}°, {name}: centres {}, mid-sides {}, \
                             corners {}, largest step across an edge {:.1}",
                            stats(&centres),
                            stats(&mids),
                            stats(&corners),
                            steps.iter().copied().fold(0.0f32, f32::max)
                        );
                        if stitching && first_sun && name != "lit" {
                            println!(
                                "RECORD fans, {block}, source normals {normals}, {name}, \
                                 per tile (x,y) centre/mean mid-side:{grid}"
                            );
                        }
                        if stitching && first_sun && name == "geometry" {
                            let frame = tuile_atmosphere::AerialPerspective::new(
                                camera.eye,
                                camera.eye,
                                &tuile_atmosphere::Sun::from_direction(-light),
                                1.0,
                            );
                            let earth = camera.eye
                                + DVec3::new(
                                    f64::from(frame.earth[0]),
                                    f64::from(frame.earth[1]),
                                    f64::from(frame.earth[2]),
                                );
                            let air_height =
                                |p: DVec3| (p - earth).length() - f64::from(frame.earth[3]);
                            let mut leans = String::new();
                            for (id, verts) in ids.iter().zip(&uploaded) {
                                let r = rect_of(*id);
                                let (cl, cla) = r.center();
                                let (mut centre_lean, mut corner_lean) = (0.0f64, 0.0f64);
                                let (mut centre_h, mut corner_h) = (0.0f64, Vec::new());
                                for (p, n) in verts {
                                    let g = ecef_to_geodetic(*p);
                                    if g.height < -1.0 {
                                        continue;
                                    }
                                    let (_, _, up) = enu(g.lon, g.lat);
                                    let lean = degrees(*n, up);
                                    if (g.lon - cl).abs() < 1e-6 && (g.lat - cla).abs() < 1e-6 {
                                        centre_lean = centre_lean.max(lean);
                                        centre_h = air_height(*p);
                                    } else {
                                        corner_lean = corner_lean.max(lean);
                                        corner_h.push(air_height(*p));
                                    }
                                }
                                let (_, tx, ty) = id.terrain_coord();
                                let mean_h =
                                    corner_h.iter().sum::<f64>() / corner_h.len().max(1) as f64;
                                leans += &format!(
                                    " ({tx},{ty}) {centre_lean:.2}°/{corner_lean:.2}° air \
                                     height {centre_h:.0}/{mean_h:.0} m;"
                                );
                            }
                            println!(
                                "RECORD fans, {block}, source normals {normals}, normals' lean \
                                 off the vertical and the air's height, centre/corners:{leans}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// **How much a deep tile lightens under the air.** The same block of
/// level-5 fans on the borders, its column at 90°W (x = 15) given heights
/// below the sea (the corners, the centre), the others at 0: the lit view
/// with the air, sun 45° in the east, stitching on, the source's vertical
/// normals. Recorded: for the deep column and its neighbour to the east,
/// the luminance at the centre, mid-sides and corners, and the steps across
/// the column's east side.
#[test]
#[ignore = "slow: gpu: record a deep column of fans under the air, ~42 s on the CI runner"]
fn record_a_deep_column_of_fans_under_the_air() {
    let Some(gpu) = gpu() else { return };
    let ids: Vec<TileId> = (14..18u64)
        .flat_map(|y| (14..18u64).map(move |x| TileId::from_terrain(5, x, y)))
        .collect();
    let (west, south) = (rect_of(ids[0]).west, rect_of(ids[0]).south);
    let (east, north) = (rect_of(ids[15]).east, rect_of(ids[15]).north);
    let (lon, lat) = (0.5 * (west + east), 0.5 * (south + north));
    let (_, up_picture, _) = enu(lon, lat);
    let camera = Camera::above(lon, lat, 4.0e6, up_picture, 50.0);
    let light = sun(lon, lat, 45f64.to_radians(), 90f64.to_radians());
    let mut view = camera.uniform([0.25, 0.0, 0.0, 0.0], light);
    view.atmosphere = tuile_atmosphere::AerialPerspective::new(
        camera.eye,
        camera.eye,
        &tuile_atmosphere::Sun::from_direction(-light),
        1.0,
    );
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    let physical = camera.sky(light);
    let lit = camera.uniform([0.25, 0.0, 0.0, 0.0], light);
    let flat = fans(&ids, true, None);
    for (air, view, sky) in [
        ("closed-form air", &view, None),
        ("physical air", &lit, Some(&physical)),
    ] {
        let (level, _) = drawn_stitched(&gpu, &flat, &camera, view, true, sky);
        for (corner, middle) in [(0.0, -4_000.0), (-4_000.0, -4_000.0), (-200.0, -4_000.0)] {
            let tiles = fans(&ids, true, Some((15, corner, middle)));
            let (seen, _) = drawn_stitched(&gpu, &tiles, &camera, view, true, sky);
            let mut line = format!(
                "RECORD deep column, corners {corner} m, centre {middle} m, {air}, against the \
             flat block:"
            );
            for (name, id) in [("deep (15,15)", ids[5]), ("east of it (16,15)", ids[6])] {
                let at = |fu: f64, fv: f64| {
                    let p = place(id, fu, fv);
                    // The height drawn there moves the ground: read where the
                    // flat block's ground is, the pixel is the same within it.
                    seen.at(&camera, p).expect("drawn") - level.at(&camera, p).expect("drawn")
                };
                line += &format!(
                    " {name}: centre {:+.1}, mid-sides {:+.1}/{:+.1}/{:+.1}/{:+.1}, corners \
                 {:+.1}/{:+.1};",
                    at(0.5, 0.5),
                    at(0.5, 0.04),
                    at(0.96, 0.5),
                    at(0.5, 0.96),
                    at(0.04, 0.5),
                    at(0.04, 0.04),
                    at(0.96, 0.96),
                );
            }
            println!("{line}");
        }
    }
}

/// How a coarser side is stitched in: at once, or with the band behind its
/// seam morphing from where it was when the side became coarser, the eye
/// then at `.0` times its distance now (1: held where it set off).
#[derive(Clone, Copy, Debug)]
enum Seam {
    AtOnce,
    Morphing(f64),
}

/// `fine` beside `west` drawn by one pump as `seam` says, the picture
/// taken from `camera`; with the pump, to read what the stitch did.
#[allow(clippy::too_many_arguments)]
fn drawn_beside(
    gpu: &GpuContext,
    fine: &[(TileId, DecodedTileContent)],
    west: &[(TileId, DecodedTileContent)],
    control: &[(TileId, DecodedTileContent)],
    camera: &Camera,
    view: &ViewUniform,
    sky: Option<&tuile_wgpu::SkyFrame>,
    seam: Seam,
) -> (Picture, ContentPump) {
    let ids = |set: &[&[(TileId, DecodedTileContent)]]| -> Vec<TileId> {
        set.iter().flat_map(|s| s.iter().map(|t| t.0)).collect()
    };
    let contents =
        |set: &[&[(TileId, DecodedTileContent)]]| -> Vec<tuile_core::protocol::ServerMessage> {
            set.iter()
                .flat_map(|s| s.iter().map(|(id, c)| mesh(*id, 1, c.clone())))
                .collect()
        };
    let mixed = ids(&[fine, west]);
    let pump = match seam {
        Seam::AtOnce => {
            let mut messages = vec![support::select(exacts(&mixed), 1)];
            messages.extend(contents(&[fine, west]));
            let mut pump = ContentPump::new(camera.eye);
            pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
            pump.pump(&mut Scripted::new(messages), gpu, FrameDeadline::UNBOUNDED);
            pump
        }
        Seam::Morphing(farther) => {
            // The side became coarser with the eye nearer, by `farther`,
            // along the line to the seam's middle.
            let rect = rect_of(fine[0].0);
            let seam = ground(rect.west, rect.north, 0.0);
            let near = seam + (camera.eye - seam) / farther;
            let mut messages = vec![support::select(exacts(&ids(&[fine, control])), 1)];
            messages.extend(contents(&[fine, control, west]));
            let mut pump = ContentPump::new(near);
            pump.set_stitching(Some(tuile_wgpu::Morphing::Continuous));
            pump.pump(&mut Scripted::new(messages), gpu, FrameDeadline::UNBOUNDED);
            let _ = pump.resolve(gpu);
            pump.pump(
                &mut Scripted::new(vec![support::select(exacts(&mixed), 2)]),
                gpu,
                FrameDeadline::UNBOUNDED,
            );
            let _ = pump.resolve(gpu);
            pump
        }
    };
    let mut pump = pump;
    let seen = picture_under(gpu, &mut pump, camera.eye, view, sky);
    (seen, pump)
}

/// **Minimal fans beside a coarser ancestor's.** Level-5 fans east of the
/// level-1 border at 90°W (x 16 to 19, 0° to 22.5°N), and west of it the
/// same ground as level-5 fans (the control), as four level-4 fans (each
/// one facing two fine tiles) or as one level-3 fan (facing four). The
/// physical atmosphere, lit and geometry views, sun 45° and 20° in the
/// east; the seam taken at once, and morphing, held where it set off and
/// half-way (the eye √2 farther than where the side became coarser).
///
/// Recorded, for the fine tiles along the border (x 16) and the row behind
/// (x 17): centre, mid-sides and corners against the control's picture in
/// the same view, and the step to the neighbour behind; per vertex of the
/// border tiles after stitching: where it is drawn against where its source
/// put it, its height over the ellipsoid and over the air's sphere.
#[test]
#[ignore = "slow: gpu: record fine fans beside a coarser ancestor, ~177 s on the CI runner"]
fn record_fine_fans_beside_a_coarser_ancestor() {
    let Some(gpu) = gpu() else { return };
    let t = TileId::from_terrain;
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    let control_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (12..16u64).map(move |x| t(5, x, y)))
        .collect();
    let fine = fans(&fine_ids, true, None);
    let control = fans(&control_ids, true, None);
    let wests = [
        (
            "level 4",
            fans(
                &[t(4, 6, 8), t(4, 7, 8), t(4, 6, 9), t(4, 7, 9)],
                true,
                None,
            ),
        ),
        ("level 3", fans(&[t(3, 3, 4)], true, None)),
        ("level 5 (control)", control.clone()),
    ];
    let (lon, lat) = (-84f64.to_radians(), 11.25f64.to_radians());
    let (_, up_picture, _) = enu(lon, lat);
    let camera = Camera::above(lon, lat, 4.0e6, up_picture, 50.0);
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    let seams = [
        ("at once", Seam::AtOnce),
        ("morph held where it set off", Seam::Morphing(1.0)),
        ("morph half-way", Seam::Morphing(std::f64::consts::SQRT_2)),
    ];
    for elevation in [45f64, 20.0] {
        let light = sun(lon, lat, elevation.to_radians(), 90f64.to_radians());
        let physical = camera.sky(light);
        let frame = tuile_atmosphere::AerialPerspective::new(
            camera.eye,
            camera.eye,
            &tuile_atmosphere::Sun::from_direction(-light),
            1.0,
        );
        let earth = camera.eye
            + DVec3::new(
                f64::from(frame.earth[0]),
                f64::from(frame.earth[1]),
                f64::from(frame.earth[2]),
            );
        let air_height = |p: DVec3| (p - earth).length() - f64::from(frame.earth[3]);
        for (name, view, sky) in [
            ("geometry", camera.uniform(VIEWS[0].1, light), None),
            (
                "physical lit",
                camera.uniform(VIEWS[1].1, light),
                Some(&physical),
            ),
        ] {
            let (want, _) = drawn_beside(
                &gpu,
                &fine,
                &control,
                &control,
                &camera,
                &view,
                sky,
                Seam::AtOnce,
            );
            for (west_name, west) in &wests {
                for (seam_name, seam) in seams {
                    let (seen, pump) =
                        drawn_beside(&gpu, &fine, west, &control, &camera, &view, sky, seam);
                    let dev = |p: DVec3| -> f32 {
                        match (seen.at(&camera, p), want.at(&camera, p)) {
                            (Some(a), Some(b)) => a - b,
                            _ => f32::NAN,
                        }
                    };
                    let mut line = format!(
                        "RECORD beside, west {west_name}, {seam_name}, sun {elevation}°, {name} \
                         (tile: centre | mid-sides w/e/s/n | corners sw/nw/se/ne | step behind):"
                    );
                    for x in [16u64, 17] {
                        for y in 16..20u64 {
                            let id = t(5, x, y);
                            let m = [(0.04, 0.5), (0.96, 0.5), (0.5, 0.04), (0.5, 0.96)]
                                .map(|(u, v)| dev(place(id, u, v)));
                            let c = [(0.04, 0.04), (0.04, 0.96), (0.96, 0.04), (0.96, 0.96)]
                                .map(|(u, v)| dev(place(id, u, v)));
                            let behind = (m[1] - dev(place(t(5, x + 1, y), 0.04, 0.5))).abs();
                            line += &format!(
                                " ({x},{y}) {:+.1} | {:+.1}/{:+.1}/{:+.1}/{:+.1} | \
                                 {:+.1}/{:+.1}/{:+.1}/{:+.1} | {behind:.1};",
                                dev(place(id, 0.5, 0.5)),
                                m[0],
                                m[1],
                                m[2],
                                m[3],
                                c[0],
                                c[1],
                                c[2],
                                c[3],
                            );
                        }
                    }
                    println!("{line}");
                    if elevation != 45.0 || name != "geometry" {
                        continue;
                    }
                    // What the stitch did, vertex by vertex, on the border
                    // tiles and on the coarse tiles facing them.
                    let mut moved = format!(
                        "RECORD beside, west {west_name}, {seam_name}, vertices after stitching \
                         (tile uv: pinned, moved km [vertical km], height over the ellipsoid \
                         km, over the air's sphere km, normal lean °):"
                    );
                    let tiles: Vec<TileId> = (16..20u64)
                        .map(|y| t(5, 16, y))
                        .chain(west.iter().map(|w| w.0))
                        .collect();
                    for id in tiles {
                        let Some(prepared) = pump.prepared(id) else {
                            continue;
                        };
                        let origin = prepared.origin_ecef();
                        let plan = prepared.stitch();
                        let morph = pump.band_morph(id);
                        let (z, x, y) = id.terrain_coord();
                        moved +=
                            &format!(" [{z}/{x}/{y} across {:?} band {:?}]", plan.across, morph);
                        for m in prepared.uploaded_meshes() {
                            let uvs = m.uvs.clone().expect("uvs");
                            let normals = m.normals.clone().expect("normals");
                            for ((p, uv), n) in m.positions.iter().zip(&uvs).zip(&normals) {
                                let local = Vec3::from(*p).as_dvec3();
                                let band = plan.offset(*uv, tuile_core::stitch::BAND).as_dvec3();
                                let at = origin + local + band;
                                let g = ecef_to_geodetic(at);
                                // Skirt feet hang below; the surface only.
                                let source = place(id, f64::from(uv[0]), f64::from(uv[1]));
                                if g.height < -200.0e3 {
                                    continue;
                                }
                                let (_, _, up) = enu(g.lon, g.lat);
                                let d = at - source;
                                moved += &format!(
                                    " ({:.2},{:.2}): {}, {:.1} [{:+.1}], {:+.1}, {:+.1}, {:.2};",
                                    uv[0],
                                    uv[1],
                                    if plan.is_pinned(*uv) { "pin" } else { "free" },
                                    d.length() / 1e3,
                                    d.dot(up) / 1e3,
                                    g.height / 1e3,
                                    air_height(at) / 1e3,
                                    degrees(Vec3::from(*n).as_dvec3().normalize(), up),
                                );
                            }
                        }
                    }
                    println!("{moved}");
                }
            }
        }
    }
}

/// **The same seams seen from afar.** The level-4 and level-3 cases of
/// [`record_fine_fans_beside_a_coarser_ancestor`], from 15 000 and 25 000 km
/// with the border 30° and 50° of the globe's arc west of the point under
/// the eye, the sun 20° and 10° high in the east over the border: the
/// physical atmosphere, against the control. Recorded, for the border
/// tiles: centre, mid-sides and corners.
#[test]
#[ignore = "slow: gpu: record fine fans beside a coarser ancestor from afar, ~109 s on the CI runner"]
fn record_fine_fans_beside_a_coarser_ancestor_from_afar() {
    let Some(gpu) = gpu() else { return };
    // Open ocean's albedo when TUILE_RECORD_DARK is set: a few percent.
    let dark = std::env::var_os("TUILE_RECORD_DARK").is_some();
    if dark {
        *FLAT_COLOUR.lock().expect("the colour") = [6, 14, 30];
    }
    let t = TileId::from_terrain;
    let fine_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (16..20u64).map(move |x| t(5, x, y)))
        .collect();
    let control_ids: Vec<TileId> = (16..20u64)
        .flat_map(|y| (12..16u64).map(move |x| t(5, x, y)))
        .collect();
    let fine = fans(&fine_ids, true, None);
    let control = fans(&control_ids, true, None);
    let wests = [
        (
            "level 4",
            fans(
                &[t(4, 6, 8), t(4, 7, 8), t(4, 6, 9), t(4, 7, 9)],
                true,
                None,
            ),
        ),
        ("level 3", fans(&[t(3, 3, 4)], true, None)),
    ];
    let (border_lon, lat) = (-90f64.to_radians(), 11.25f64.to_radians());
    let place = |id: TileId, fu: f64, fv: f64| {
        let r = rect_of(id);
        ground(r.west + fu * r.width(), r.south + fv * r.height(), 0.0)
    };
    for (height, fov) in [(15.0e6, 40.0f32), (25.0e6, 28.0)] {
        for off in [30f64, 50.0] {
            let lon = border_lon + off.to_radians();
            let (_, up_picture, _) = enu(lon, lat);
            let camera = Camera::above(lon, lat, height, up_picture, fov);
            for elevation in [20f64, 10.0] {
                let light = sun(border_lon, lat, elevation.to_radians(), 90f64.to_radians());
                let physical = camera.sky(light);
                let view = camera.uniform(VIEWS[1].1, light);
                let (want, _) = drawn_beside(
                    &gpu,
                    &fine,
                    &control,
                    &control,
                    &camera,
                    &view,
                    Some(&physical),
                    Seam::AtOnce,
                );
                for (west_name, west) in &wests {
                    let (seen, _) = drawn_beside(
                        &gpu,
                        &fine,
                        west,
                        &control,
                        &camera,
                        &view,
                        Some(&physical),
                        Seam::AtOnce,
                    );
                    let dev = |p: DVec3| -> f32 {
                        match (seen.at(&camera, p), want.at(&camera, p)) {
                            (Some(a), Some(b)) => a - b,
                            _ => f32::NAN,
                        }
                    };
                    let mut line = format!(
                        "RECORD afar{}, {:.0} km, border {off}° off, sun {elevation}°, west \
                         {west_name} (tile: centre | mid-sides w/e/s/n | corners sw/nw | \
                         control's centre):",
                        if dark { " dark" } else { "" },
                        height / 1e3
                    );
                    for y in 16..20u64 {
                        let id = t(5, 16, y);
                        let m = [(0.04, 0.5), (0.96, 0.5), (0.5, 0.04), (0.5, 0.96)]
                            .map(|(u, v)| dev(place(id, u, v)));
                        let c = [(0.04, 0.04), (0.04, 0.96)].map(|(u, v)| dev(place(id, u, v)));
                        line += &format!(
                            " (16,{y}) {:+.1} | {:+.1}/{:+.1}/{:+.1}/{:+.1} | {:+.1}/{:+.1} | \
                             {:.1};",
                            dev(place(id, 0.5, 0.5)),
                            m[0],
                            m[1],
                            m[2],
                            m[3],
                            c[0],
                            c[1],
                            want.at(&camera, place(id, 0.5, 0.5)).unwrap_or(f32::NAN),
                        );
                    }
                    println!("{line}");
                }
            }
        }
    }
}
