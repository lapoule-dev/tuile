// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The local tone on a real GPU: the grid's four passes
//! ([`tuile_atmosphere::tone_gpu::ToneGrid`]) and `tone_apply`, read back
//! pixel by pixel, against [`tuile_atmosphere::tone`] on the CPU. Skipped
//! when the machine has no adapter, unless `TUILE_REQUIRE_GPU` is set.

#![cfg(feature = "wgpu")]

use tuile_atmosphere::tone::{self, LocalTone, MID};
use tuile_atmosphere::tone_gpu::{ToneGrid, WGSL};

const PROBE: &str = r"
@group(0) @binding(0) var<uniform> frame: ToneFrame;
@group(0) @binding(1) var grid: texture_2d<f32>;
@group(0) @binding(2) var picture: texture_2d<f32>;
@group(0) @binding(3) var grid_sampler: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let corner = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}

// Per pixel: the stops added, the neighbourhood's mean, the toned
// luminance.
@fragment
fn fs(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = vec2u(at.xy);
    let rgb = textureLoad(picture, p, 0).rgb;
    let own = tone_log_luma(rgb);
    let local = tone_local(grid, grid_sampler, frame, p, own);
    let toned = tone_apply(grid, grid_sampler, frame, p, rgb);
    return vec4f(tone_stops(frame, local), local, dot(toned, vec3f(0.2126, 0.7152, 0.0722)), 0.0);
}
";

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

fn gpu() -> Option<Gpu> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    if !tuile_atmosphere::tone_gpu::device_can_build(&adapter) {
        return None;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).ok()?;
    Some(Gpu { device, queue })
}

/// Per pixel `[stops, local, toned luminance, 0]`.
fn run(
    gpu: &Gpu,
    picture: &[[f32; 3]],
    size: (u32, u32),
    tone: LocalTone,
    knee: f32,
) -> Vec<[f32; 4]> {
    let Gpu { device, queue } = gpu;
    let extent = wgpu::Extent3d {
        width: size.0,
        height: size.1,
        depth_or_array_layers: 1,
    };
    let texture = |format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let source = texture(
        wgpu::TextureFormat::Rgba32Float,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    let texels: Vec<[f32; 4]> = picture.iter().map(|c| [c[0], c[1], c[2], 1.0]).collect();
    queue.write_texture(
        source.as_image_copy(),
        bytemuck::cast_slice(&texels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * 16),
            rows_per_image: None,
        },
        extent,
    );
    let source_view = source.create_view(&Default::default());
    let grid = ToneGrid::new(device, &source_view, size);
    grid.set(queue, tone, knee);
    let out = texture(
        wgpu::TextureFormat::Rgba32Float,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("tone probe"),
        source: wgpu::ShaderSource::Wgsl(format!("{WGSL}\n{PROBE}").into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("tone probe"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba32Float.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: grid.uniform().as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(grid.grid()),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&source_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(grid.sampler()),
            },
        ],
    });
    let row = (size.0 * 16).div_ceil(256) * 256;
    let read = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * size.1),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    grid.record(&mut encoder);
    {
        let view = out.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("tone probe"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(
        out.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &read,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        extent,
    );
    queue.submit([encoder.finish()]);
    read.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let data = read.slice(..).get_mapped_range().expect("mapped").to_vec();
    let mut px = Vec::with_capacity((size.0 * size.1) as usize);
    for y in 0..size.1 {
        let line: &[f32] =
            bytemuck::cast_slice(&data[(y * row) as usize..(y * row + size.0 * 16) as usize]);
        for x in 0..size.0 as usize {
            px.push([
                line[4 * x],
                line[4 * x + 1],
                line[4 * x + 2],
                line[4 * x + 3],
            ]);
        }
    }
    px
}

/// Layered ridges at twilight with a sharp horizon and a few stars: every
/// regime the grid has (shared bins, isolated light, the end bins).
fn picture(size: (u32, u32)) -> Vec<[f32; 3]> {
    let (w, h) = size;
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let horizon = 0.35 * h as f32 + 12.0 * (fx * 9.0).sin();
            let y_log = if (y as f32) < horizon {
                // The sky brightening to the horizon; a star now and then.
                let star = (x * 7919 + y * 104_729) % 997 == 0;
                if star {
                    MID + 9.0
                } else {
                    MID + 4.0 - 2.0 * (1.0 - y as f32 / horizon)
                }
            } else {
                let depth = (y as f32 - horizon) / (h as f32 - horizon);
                // Nearer ridges darker; a ripple of relief.
                MID + 3.0 - 9.0 * depth.sqrt() + 0.4 * (fx * 60.0 + depth * 20.0).sin()
            };
            let l = y_log.exp2();
            out.push([l * 1.1, l, l * 0.8]);
        }
    }
    out
}

/// **The shader's local tone is the CPU's**: the stops added at every pixel
/// within a hundredth of a stop, over a picture of every regime, at three
/// tones and two sizes. The GPU's grid is in half floats and read through a
/// filtering sampler, whose weights have a few bits fewer than an f32's.
#[test]
fn the_shaders_local_tone_is_the_cpus() {
    let Some(gpu) = gpu() else {
        assert!(
            std::env::var("TUILE_REQUIRE_GPU").is_err(),
            "TUILE_REQUIRE_GPU is set and no adapter builds the grid"
        );
        return;
    };
    for size in [(640, 480), (1000, 562)] {
        let p = picture(size);
        let grid = tone::grid_of(&p, size);
        for tone in [
            LocalTone {
                strength: 0.4,
                clamp: 1.5,
                latitude: 1.5,
            },
            LocalTone {
                strength: 0.9,
                clamp: 4.0,
                latitude: 0.0,
            },
            LocalTone::NONE,
        ] {
            let knee = 0.5;
            let cpu = tone::stops_on(&tone, &grid, &p, size);
            let toned = tone::toned(&tone, &p, size, knee);
            let out = run(&gpu, &p, size, tone, knee);
            let mut worst = (0.0f32, 0usize);
            for (i, (g, c)) in out.iter().zip(&cpu).enumerate() {
                let d = (g[0] - c).abs();
                if d > worst.0 {
                    worst = (d, i);
                }
                let want = 0.2126 * toned[i][0] + 0.7152 * toned[i][1] + 0.0722 * toned[i][2];
                assert!(
                    (g[2] - want).abs() <= 7e-3 * want.max(1e-3),
                    "{size:?} {tone:?}: pixel {i} toned to {} on the GPU, {want} on the CPU",
                    g[2]
                );
            }
            assert!(
                worst.0 <= 1e-2,
                "{size:?} {tone:?}: pixel {} at {} stops on the GPU, {} on the CPU",
                worst.1,
                out[worst.1][0],
                cpu[worst.1]
            );
        }
    }
}
