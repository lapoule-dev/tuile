// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A point cloud is drawn against the depth of what is there, and never
//! makes the ground under it vanish.**
//!
//! The fixture: a flat green ground tile, and a cloud of red points in front
//! of it over its left half and of blue points behind it over its right
//! half, the cloud drawn as a surface over the globe is in the viewer —
//! among the covering tiles, before the ground. Reading the picture says
//! which won each pixel: red where a point is in front, green everywhere
//! else, blue nowhere.
//!
//! A machine without a usable adapter skips, with a printed reason. Set
//! `TUILE_REQUIRE_GPU=1` to turn that skip into a failure.

use super::support;

use std::sync::Arc;

use glam::{DVec3, Vec3};

use support::{exact, gpu, select, Scripted};
use tuile_core::budget::{Class, FrameDeadline, Generation, ResourceId};
use tuile_core::content::{DecodedMesh, DecodedTileContent, MaterialDesc};
use tuile_core::points::DecodedPoints;
use tuile_core::protocol::{ClientMessage, ResourceContent, ServerMessage};
use tuile_core::source::TileId;
use tuile_wgpu::{
    ContentPump, GpuContext, PointSize, PointsFrame, PreparedTile, TileRenderer, ViewUniform,
    DEPTH_FORMAT, SAMPLES, TEXTURE_FORMAT,
};

const SIZE: u32 = 256;

/// A point on the equator: everything is placed in its local frame, so the
/// rebase is exercised as in a session. Up is +X there.
const ORIGIN: DVec3 = DVec3::new(6_378_137.0, 0.0, 0.0);

/// A square of ground facing up (+X), `half` metres each side of the
/// origin, green.
fn ground(half: f32) -> DecodedTileContent {
    let mut content = DecodedTileContent::of_points(cloud(&[]), ORIGIN);
    content.points.clear();
    content.meshes.push(DecodedMesh {
        bound: None,
        positions: vec![
            [0.0, -half, -half],
            [0.0, half, -half],
            [0.0, half, half],
            [0.0, -half, half],
        ],
        normals: Some(vec![[1.0, 0.0, 0.0]; 4]),
        uvs: None,
        indices: vec![0, 1, 2, 0, 2, 3],
        material: MaterialDesc {
            base_color_factor: [0.1, 0.8, 0.1, 1.0],
            base_color_texture: None,
            unlit: true,
        },
    });
    content
}

fn cloud(points: &[([f32; 3], [u8; 4])]) -> DecodedPoints {
    DecodedPoints {
        positions: points.iter().map(|(p, _)| *p).collect(),
        colours: Some(points.iter().map(|(_, c)| *c).collect()),
        normals: None,
        columns: Vec::new(),
        spacing: 1.0,
        translucent: false,
        splats: None,
    }
}

/// A grid of red points 10 m in front of the ground over its left half
/// (y < 0), and of blue points 10 m behind it over its right half.
fn the_cloud() -> DecodedTileContent {
    let mut points = Vec::new();
    for i in 0..10 {
        for j in 0..10 {
            let (y, z) = (-90.0 + i as f32 * 8.0, -40.0 + j as f32 * 8.0);
            points.push(([10.0, y, z], [255, 0, 0, 255]));
            points.push(([-10.0, -y, z], [0, 0, 255, 255]));
        }
    }
    DecodedTileContent::of_points(cloud(&points), ORIGIN)
}

/// Draws `covering` as the viewer draws its tilesets and `tiles` as its
/// ground, looking down at the origin from 400 m; returns RGBA8.
fn draw(
    gpu: &GpuContext,
    covering: &[&PreparedTile],
    tiles: &[&PreparedTile],
    sized: bool,
) -> Vec<u8> {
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
        "points msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let msaa_view = msaa.create_view(&wgpu::TextureViewDescriptor::default());
    let target = make(
        "points target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let depth = make(
        "points depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    let fovy = 60f32.to_radians();
    // The eye 400 m up, the render origin at the eye, as the viewer has it.
    let eye = ORIGIN + DVec3::X * 400.0;
    let view_m = glam::camera::rh::view::look_to_mat4(Vec3::ZERO, -Vec3::X, Vec3::Z);
    let proj = glam::camera::rh::proj::directx::perspective(fovy, 1.0, 1.0, 10_000.0);
    renderer.set_view(
        &gpu.queue,
        &ViewUniform {
            view_proj: (proj * view_m).to_cols_array(),
            params: [1.0, 0.0, 0.0, 0.0],
            ..Default::default()
        },
    );
    if sized {
        renderer.set_points(
            &gpu.queue,
            &PointsFrame {
                picture_px: [SIZE, SIZE],
                fovy_rad: fovy,
                size: PointSize::Pixels(4.0),
            },
        );
    }
    assert_eq!(renderer.points_sized(), sized);
    for tile in covering.iter().chain(tiles) {
        tile.rebase(&gpu.queue, eye);
    }

    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("points"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&view),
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
        renderer.paint_replacing(
            &mut pass,
            std::iter::empty(),
            covering.iter().copied(),
            std::iter::empty(),
            tiles.iter().copied(),
            std::iter::empty(),
            None,
            false,
        );
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("points readback"),
        size: (SIZE * SIZE * 4) as u64,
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
    let pixels = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    pixels
}

/// Pixels of each colour in the columns `cols`: (red, green, blue, black).
fn census(pixels: &[u8], cols: std::ops::Range<u32>) -> (u32, u32, u32, u32) {
    let mut n = (0, 0, 0, 0);
    for row in 0..SIZE {
        for col in cols.clone() {
            let i = ((row * SIZE + col) * 4) as usize;
            let (r, g, b) = (pixels[i], pixels[i + 1], pixels[i + 2]);
            match (r, g, b) {
                _ if r > g.saturating_add(60) && r > b.saturating_add(60) => n.0 += 1,
                _ if g > r.saturating_add(60) && g > b.saturating_add(60) => n.1 += 1,
                _ if b > r.saturating_add(60) && b > g.saturating_add(60) => n.2 += 1,
                _ if r < 8 && g < 8 && b < 8 => n.3 += 1,
                _ => {}
            }
        }
    }
    n
}

#[test]
fn points_meet_the_ground_by_depth_and_never_hide_it() {
    let Some(gpu) = gpu() else { return };
    let ground = tuile_wgpu::prepare(&gpu, &ground(1000.0), ORIGIN);
    let cloud = tuile_wgpu::prepare(&gpu, &the_cloud(), ORIGIN);
    assert_eq!(cloud.points.len(), 1);
    let pixels = draw(&gpu, &[&cloud], &[&ground], true);
    // Looking down −X with Z up, the left of the picture is −Y... or +Y:
    // whichever half the red points fell in, the other has none.
    let (left, right) = (
        census(&pixels, 0..SIZE / 2),
        census(&pixels, SIZE / 2..SIZE),
    );
    let (front, back) = if left.0 >= right.0 {
        (left, right)
    } else {
        (right, left)
    };
    assert!(front.0 > 100, "the points in front are drawn: {front:?}");
    assert_eq!(
        left.2 + right.2,
        0,
        "a point behind the ground is hidden by it"
    );
    assert!(
        front.1 > front.0,
        "the ground is drawn between the points in front of it: {front:?}"
    );
    assert_eq!(
        back.0, 0,
        "no red on the half the blue points are behind: {back:?}"
    );
    assert!(
        back.1 > SIZE * SIZE / 4,
        "the ground over the hidden points is whole: {back:?}"
    );
    assert_eq!(
        left.3 + right.3,
        0,
        "the ground fills the picture: no black"
    );

    // Without a size, no point is drawn, and the ground is all there is.
    let unsized_ = draw(&gpu, &[&cloud], &[&ground], false);
    let all = census(&unsized_, 0..SIZE);
    assert_eq!(all.0 + all.2, 0, "no point drawn without a size");
    assert_eq!(all.3, 0, "and the ground whole");
}

/// A point tile's bytes are its buffers as created, and the pump
/// acknowledges exactly what the budget charged for it.
#[test]
fn a_cloud_is_acknowledged_with_what_the_budget_charged() {
    let Some(gpu) = gpu() else { return };
    let content = the_cloud();
    let prepared = tuile_wgpu::prepare(&gpu, &content, ORIGIN);
    let points = &prepared.points[0];
    let charged = tuile_core::budget::cost::points_cost(
        content.points[0].len() as u64,
        tuile_core::points::POINT_STRIDE,
    );
    assert_eq!(points.bytes as u64, charged.gpu.0);
    assert_eq!(
        prepared.gpu_bytes, points.bytes,
        "nothing else in a cloud's tile"
    );

    let tile = TileId::from_terrain(3, 1, 1);
    let estimate = content.cost_held(false).gpu.0;
    let mut stream = Scripted::new([
        ServerMessage::Content {
            resource: ResourceId::Mesh(tile),
            gen: Generation(1),
            class: Class::Tiles3dMesh,
            ancestry: support::ancestry(tile),
            content: ResourceContent::Mesh(Arc::new(content)),
        },
        select(vec![exact(tile)], 1),
    ]);
    let mut pump = ContentPump::new(ORIGIN);
    for _ in 0..3 {
        pump.pump(&mut stream, &gpu, FrameDeadline::UNBOUNDED);
        pump.acknowledge(&mut stream, &gpu);
    }
    let acked = stream
        .sent
        .lock()
        .expect("sent")
        .iter()
        .find_map(|m| match m {
            ClientMessage::Ack { bytes, .. } => Some(*bytes),
            _ => None,
        })
        .expect("acknowledged");
    assert_eq!(acked, estimate, "the bytes held are the bytes charged");
}
