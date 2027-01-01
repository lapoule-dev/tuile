// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A short film of the imagery crossfade, on the interactive path, on a
//! scripted clock: the same frames at the same times are the same bytes.
//!
//! ```text
//! cargo run -p tuile-record --example crossfade_film -- <out.mp4> <fade_ms> [codec]
//! ```
//!
//! A 4 × 4 grid of tiles, each wearing a coarse drape (an 8² picture of the
//! ground, magnified: blurry) and then a fine one (256² of the same ground:
//! sharp), the swaps staggered by four frames; one tile gets a third drape
//! in the middle of its fade. 150 frames at 60 per second, 512². The pump
//! and the renderer are the viewer's; the time is frame / 60; the draw sets
//! are what the budget sends — the drape replaced held under the new one for
//! the fade and its lag. `fade_ms` 0 is the jump of before: no fade, no
//! underlay.
//!
//! Beside the film, `<out>.strip.png`: the frames of tile 5's swap and its
//! third drape (every third frame from 38 to 71, left to right, top to
//! bottom), to look at without a player.
//!
//! Every frame is checked for bare ground (a pixel of the grid no drape
//! reached is black: the background shows through) and the film's digest is
//! printed, to compare two runs.

use std::sync::Arc;

use glam::{DVec3, Mat4, Vec3};
use tuile_core::budget::{
    Bytes, Class, DrapeChoice, DrawItem, DrawSet, FadeDriver, FrameDeadline, Generation, LayerId,
    Micros, PerClass, ResourceId, Role, Underlay, UploadPlan, UvTransform,
};
use tuile_core::content::{
    DecodedMesh, DecodedTexture, DecodedTileContent, DrapeContent, MaterialDesc,
};
use tuile_core::protocol::{
    Ancestry, ClientMessage, GeometryStream, ResourceContent, ServerMessage, StreamError,
};
use tuile_core::raster::{ImageryCoord, ImageryLayer};
use tuile_core::source::TileId;
use tuile_core::traversal::TraversalStats;
use tuile_record::film::{Codec, Film};
use tuile_record::Row;
use tuile_wgpu::{
    ContentPump, GpuContext, PreparedTile, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES,
    TEXTURE_FORMAT,
};

const SIZE: u32 = 512;
const FPS: u64 = 60;
const FRAMES: u64 = 150;
const GRID: u64 = 4;
/// The lag the budget covers past the fade (`BudgetConfig::imagery_fade_lag`).
const LAG: Micros = Micros(100_000);
/// The tile that gets a third drape, and when.
const THIRD: (u64, u64) = (5, 3);

fn at(frame: u64) -> Micros {
    Micros(frame * 1_000_000 / FPS)
}

fn tile(i: u64) -> TileId {
    TileId::from_terrain(4, i % GRID, i / GRID)
}

/// The frame tile `i` swaps to its fine drape.
fn swap_frame(i: u64) -> u64 {
    20 + 4 * i
}

/// The ground: a smooth field of colour with a fine grid over it, so a
/// coarse picture of it is blurry and a fine one is sharp.
fn ground(u: f64, v: f64, hue: f64) -> [u8; 4] {
    let tau = std::f64::consts::TAU;
    let r = 0.5 + 0.35 * (tau * (u * 1.3 + hue)).sin();
    let g = 0.5 + 0.35 * (tau * (v * 1.1 + 0.3 * u)).cos();
    let b = 0.45 + 0.3 * (tau * (u + v + hue)).sin();
    let line = ((u * 32.0).fract() < 0.08 || (v * 32.0).fract() < 0.08) as u8 as f64;
    let k = 1.0 - 0.45 * line;
    let c = |x: f64| ((x * k).clamp(0.0, 1.0) * 255.0).round() as u8;
    [c(r), c(g), c(b), 255]
}

fn picture(gpu: &GpuContext, i: u64, side: u32, hue: f64) -> DecodedTexture {
    let (gx, gy) = ((i % GRID) as f64, (i / GRID) as f64);
    let mut px = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let u = (gx + (f64::from(x) + 0.5) / f64::from(side)) / GRID as f64;
            let v = (gy + (f64::from(y) + 0.5) / f64::from(side)) / GRID as f64;
            px.extend_from_slice(&ground(u, v, hue));
        }
    }
    DecodedTexture::from_rgba8(side, side, px).planned(gpu.imagery_plan())
}

fn drape_of(i: u64, level: u32, texture: DecodedTexture) -> ServerMessage {
    let content = DrapeContent {
        layer: LayerId(0),
        level,
        tiles: vec![ImageryLayer {
            coord: ImageryCoord { level, x: i, y: 0 },
            source: 0,
            texture: Arc::new(texture),
            coverage: [0.0, 0.0, 1.0, 1.0],
            translation: [0.0, 0.0],
            scale: [1.0, 1.0],
        }],
        floor_tiles: 0,
        identity: tile(i).0,
        withheld: false,
    };
    ServerMessage::Content {
        resource: ResourceId::drape(tile(i), LayerId(0), level),
        gen: Generation(1),
        class: Class::Drape,
        ancestry: ancestry(tile(i)),
        content: ResourceContent::Drape(Arc::new(content)),
    }
}

/// Tile `i`'s quad, in its place in the grid, white and bare.
fn quad(i: u64) -> ServerMessage {
    let (x0, y0) = ((i % GRID) as f32 - 2.0, 2.0 - (i / GRID) as f32);
    let (x1, y1) = (x0 + 1.0, y0 - 1.0);
    let content = DecodedTileContent {
        points: Vec::new(),
        shed: Vec::new(),
        apart: None,
        withheld_drape: None,
        copyright: None,
        meshes: vec![DecodedMesh {
            bound: None,
            positions: vec![[x0, y1, 0.0], [x1, y1, 0.0], [x1, y0, 0.0], [x0, y0, 0.0]],
            normals: Some(vec![[0.0, 0.0, 1.0]; 4]),
            uvs: Some(vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]),
            indices: vec![0, 1, 2, 0, 2, 3],
            material: MaterialDesc {
                base_color_factor: [1.0, 1.0, 1.0, 1.0],
                base_color_texture: None,
                unlit: false,
            },
        }],
        textures: Vec::new(),
        imagery: Vec::new(),
        local_origin_ecef: DVec3::ZERO,
        transform_local: Mat4::IDENTITY,
        water: None,
    };
    ServerMessage::Content {
        resource: ResourceId::Mesh(tile(i)),
        gen: Generation(1),
        class: Class::TerrainMesh,
        ancestry: ancestry(tile(i)),
        content: ResourceContent::Mesh(Arc::new(content)),
    }
}

fn ancestry(t: TileId) -> Ancestry {
    let (z, x, y) = t.terrain_coord();
    Ancestry {
        level: z,
        parent: (z > 0).then(|| TileId::from_terrain(z - 1, x / 2, y / 2)),
        covers: false,
    }
}

/// The levels tile `i` has worn by `frame`, oldest first: what the budget
/// has chosen so far.
fn history(i: u64, frame: u64) -> Vec<(u32, u64)> {
    let mut h = vec![(3, 0)];
    if frame >= swap_frame(i) {
        h.push((4, swap_frame(i)));
    }
    if i == THIRD.0 && frame >= swap_frame(i) + THIRD.1 * 2 {
        h.push((5, swap_frame(i) + THIRD.1 * 2));
    }
    h
}

/// The draw set at `frame`: each tile wearing its latest drape, the ones it
/// replaced under it while their successor's hold runs (as the budget's
/// stacks do: a drape goes once the one above it has been on top for the
/// fade and the lag).
fn draw_set(frame: u64, fade: Micros) -> DrawSet {
    let hold = Micros(fade.0 + LAG.0);
    let mut items = Vec::new();
    let mut under = Vec::new();
    for i in 0..GRID * GRID {
        let h = history(i, frame);
        let (level, _) = *h.last().expect("a drape");
        let mesh = ResourceId::Mesh(tile(i));
        let mut item = DrawItem::new(mesh, Role::Exact);
        item.serves.push(tile(i));
        item.drapes.push(DrapeChoice {
            resource: ResourceId::drape(tile(i), LayerId(0), level),
            layer: LayerId(0),
            level,
            need: level,
            capped: 0,
            uv: UvTransform::IDENTITY,
            sea: false,
        });
        items.push(item);
        if fade > Micros::ZERO {
            // The oldest drape still under: the last whose successor's
            // hold has not run out, and everything above it.
            let keep = (1..h.len())
                .find(|&k| at(frame).0 < at(h[k].1).0 + hold.0)
                .map(|k| k - 1);
            if let Some(from) = keep {
                for k in from..h.len() - 1 {
                    let l = h[k].0;
                    under.push(Underlay {
                        mesh,
                        layer: LayerId(0),
                        resource: ResourceId::drape(tile(i), LayerId(0), l),
                        level: l,
                        uv: UvTransform::IDENTITY,
                        sea: false,
                        // When the drape over it went on top: what the one
                        // above fades in from.
                        since: at(h[k + 1].1),
                        over: false,
                        landed: true,
                        ratio: 0.0,
                    });
                }
            }
        }
    }
    items.sort_by_key(|i| i.mesh);
    // By mesh, then bottom first: a stable sort keeps each stack's order.
    under.sort_by_key(|u| (u.mesh, u.layer));
    DrawSet {
        items,
        under,
        fade,
        fade_driver: FadeDriver::Time,
        fade_now: Micros::ZERO,
    }
}

fn select(draw: DrawSet, generation: u64) -> ServerMessage {
    let mut shape: Vec<(TileId, Ancestry)> = Vec::new();
    for item in &draw.items {
        let mut cur = Some(item.mesh.tile());
        while let Some(t) = cur {
            let a = ancestry(t);
            shape.push((t, a));
            cur = a.parent;
        }
    }
    shape.sort_by_key(|(t, _)| *t);
    shape.dedup_by_key(|(t, _)| *t);
    ServerMessage::Select {
        draw,
        plan: UploadPlan::default(),
        ancestry: shape,
        stats: TraversalStats::default(),
        hard_limit: PerClass::splat(Bytes::MAX),
        frame_ready: false,
        converged: false,
        loading: false,
        failing: false,
        lost: 0,
        bare: 0,
        generation,
    }
}

#[derive(Default)]
struct Scripted {
    inbox: std::collections::VecDeque<ServerMessage>,
}

impl GeometryStream for Scripted {
    fn send(&self, _msg: ClientMessage) -> Result<(), StreamError> {
        Ok(())
    }
    fn poll_message(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<ServerMessage>> {
        match self.inbox.pop_front() {
            Some(m) => std::task::Poll::Ready(Some(m)),
            None => std::task::Poll::Pending,
        }
    }
}

struct Targets {
    msaa: wgpu::TextureView,
    view: wgpu::TextureView,
    target: wgpu::Texture,
    depth: wgpu::TextureView,
    readback: wgpu::Buffer,
}

fn targets(gpu: &GpuContext) -> Targets {
    let make = |format, usage, samples| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("crossfade film"),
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
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let target = make(
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let depth = make(
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    Targets {
        msaa: msaa.create_view(&Default::default()),
        view: target.create_view(&Default::default()),
        depth: depth.create_view(&Default::default()),
        target,
        readback: gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("crossfade film readback"),
            size: u64::from(SIZE * SIZE * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        }),
    }
}

fn draw(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    t: &Targets,
    tiles: &[&PreparedTile],
) -> Vec<u8> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("crossfade film"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.msaa,
                depth_slice: None,
                resolve_target: Some(&t.view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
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
        renderer.render(&mut pass, tiles.iter().copied(), false);
    }
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &t.target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &t.readback,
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
    let slice = t.readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let pixels = slice.get_mapped_range().expect("map range").to_vec();
    t.readback.unmap();
    pixels
}

fn main() {
    let mut args = std::env::args().skip(1);
    let usage = "usage: crossfade_film <out.mp4> <fade_ms> [h264|av1]";
    let out = std::path::PathBuf::from(args.next().expect(usage));
    let fade = Micros::from_millis(args.next().expect(usage).parse().expect(usage));
    let codec = args
        .next()
        .map_or(Codec::native(), |c| Codec::parse(&c).expect(usage));
    let gpu = pollster::block_on(GpuContext::headless()).expect("a GPU adapter");
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let view_m =
        glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, -1.2, 4.2), Vec3::ZERO, Vec3::Y);
    let proj = glam::camera::rh::proj::directx::perspective(60f32.to_radians(), 1.0, 0.1, 20.0);
    renderer.set_view(
        &gpu.queue,
        &ViewUniform {
            view_proj: (proj * view_m).to_cols_array(),
            params: [1.0, 0.0, 0.0, 0.0],
            ..Default::default()
        },
    );
    let mut stream = Scripted::default();
    for i in 0..GRID * GRID {
        stream.inbox.push_back(quad(i));
        stream
            .inbox
            .push_back(drape_of(i, 3, picture(&gpu, i, 8, 0.0)));
        stream
            .inbox
            .push_back(drape_of(i, 4, picture(&gpu, i, 256, 0.0)));
        if i == THIRD.0 {
            stream
                .inbox
                .push_back(drape_of(i, 5, picture(&gpu, i, 256, 0.35)));
        }
    }
    let mut pump = ContentPump::new(DVec3::ZERO);
    let t = targets(&gpu);
    let mut film = Film::create(&out, codec, FPS as u32, false, Some((SIZE, SIZE))).expect("film");
    let mut last: Option<DrawSet> = None;
    let mut generation = 0;
    let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
    let mut bare_frames = 0;
    let mut resolving: Vec<f64> = Vec::with_capacity(FRAMES as usize);
    let stills: Vec<u64> = (38..72).step_by(3).collect();
    let mut strip = image::RgbaImage::new(SIZE * 4, SIZE * 3);
    for frame in 0..FRAMES {
        let draw_set = draw_set(frame, fade);
        if last.as_ref() != Some(&draw_set) {
            generation += 1;
            stream.inbox.push_back(select(draw_set.clone(), generation));
            last = Some(draw_set);
        }
        pump.set_time(at(frame));
        pump.pump(&mut stream, &gpu, FrameDeadline::UNBOUNDED);
        pump.rebase(&gpu.queue, DVec3::ZERO);
        // What a frame's resolve costs the CPU, the crossfade's weights
        // written with it: a measure, never an input of the picture.
        let began = std::time::Instant::now();
        let (drawn, _) = pump.resolve(&gpu);
        resolving.push(began.elapsed().as_secs_f64() * 1e6);
        let pixels = draw(&gpu, &renderer, &t, &drawn.exact);
        // The grid fills the middle of the frame: a black pixel there is
        // ground no drape reached.
        let (lo, hi) = (SIZE * 3 / 8, SIZE * 5 / 8);
        let bare = (lo..hi)
            .flat_map(|y| (lo..hi).map(move |x| ((y * SIZE + x) * 4) as usize))
            .filter(|&k| pixels[k] < 8 && pixels[k + 1] < 8 && pixels[k + 2] < 8)
            .count();
        if bare > 0 {
            bare_frames += 1;
            eprintln!("frame {frame}: {bare} bare pixels");
        }
        for b in &pixels {
            digest = (digest ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
        if let Some(k) = stills.iter().position(|&f| f == frame) {
            let picture =
                image::RgbaImage::from_raw(SIZE, SIZE, pixels.clone()).expect("a picture");
            let (x, y) = ((k % 4) as u32 * SIZE, (k / 4) as u32 * SIZE);
            image::imageops::overlay(&mut strip, &picture, i64::from(x), i64::from(y));
        }
        let row = Row {
            frame,
            ..Row::default()
        };
        film.push(&row, &pixels, (SIZE, SIZE)).expect("picture");
    }
    let n = film.finish().expect("film");
    strip
        .save(out.with_extension("strip.png"))
        .expect("the strip");
    // The first frames dress every tile; the rest are the steady state.
    let steady = &mut resolving[2..];
    steady.sort_by(f64::total_cmp);
    let mean = steady.iter().sum::<f64>() / steady.len() as f64;
    let p99 = steady[(steady.len() * 99 / 100).min(steady.len() - 1)];
    println!(
        "{}: {n} frames, fade {} ms, bare frames {bare_frames}, digest {digest:016x}, \
         resolve mean {mean:.1} µs p99 {p99:.1} µs",
        out.display(),
        fade.0 / 1000
    );
    assert_eq!(bare_frames, 0, "bare ground in the film");
}
