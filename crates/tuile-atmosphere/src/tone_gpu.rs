// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The local tone's grid on a GPU ([`crate::tone`]), shared by every wgpu
//! renderer that draws a picture: the viewer's frame and a film's.
//!
//! A renderer draws its picture's linear light into a texture of its own,
//! hands that texture to a [`ToneGrid`], records the grid's four passes, and
//! reads the grid back in its own last pass with [`WGSL`]'s `tone_apply`:
//! the uniform is [`ToneGrid::uniform`], the grid [`ToneGrid::grid`].
//!
//! Everything the grid holds is reported by [`ToneGrid::bytes`], for the
//! graphics budget.

use crate::tone::{fine_size, grid_size, LocalTone, TILES};
use wgpu::util::DeviceExt;

/// The shared functions: `tone_apply` and what it reads. A renderer's own
/// last pass includes it.
pub const WGSL: &str = include_str!("tone.wgsl");

/// The grid's four passes, after [`WGSL`].
pub const PASSES_WGSL: &str = include_str!("tone_passes.wgsl");

/// The fine picture's format: one 32-bit float, the log luminance.
pub const FINE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
/// The grid's format: two bins a texel, each a weight and a sum; half
/// floats, so that a tile is read between cells by one filtered sample.
pub const GRID_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// `tone.wgsl`'s `ToneFrame`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ToneFrame {
    /// Strength, clamp, latitude, the highlight knee.
    pub tone: [f32; 4],
    /// The picture's size, then the fine picture's.
    pub picture: [f32; 4],
    /// The grid's columns and rows.
    pub grid: [f32; 4],
}

impl ToneFrame {
    /// The uniform for a picture of `size` under `tone`, rolling highlights
    /// off at `knee` (one or more: none).
    pub fn new(size: (u32, u32), tone: LocalTone, knee: f32) -> Self {
        let (fw, fh) = fine_size(size);
        let (cols, rows) = grid_size(size);
        Self {
            tone: [tone.strength, tone.clamp, tone.latitude, knee],
            picture: [size.0 as f32, size.1 as f32, fw as f32, fh as f32],
            grid: [cols as f32, rows as f32, 0.0, 0.0],
        }
    }
}

/// Whether a device can build the grid: its two float formats as render
/// targets, the grid's filtered. WebGL2 without `EXT_color_buffer_float`
/// cannot.
pub fn device_can_build(adapter: &wgpu::Adapter) -> bool {
    let target = |f: wgpu::TextureFormat| {
        adapter
            .get_texture_format_features(f)
            .allowed_usages
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING)
    };
    target(FINE_FORMAT)
        && target(GRID_FORMAT)
        && adapter
            .get_texture_format_features(GRID_FORMAT)
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
}

/// The grid of one picture size, its passes and its uniform.
pub struct ToneGrid {
    size: (u32, u32),
    uniform: wgpu::Buffer,
    sampler: wgpu::Sampler,
    fine: wgpu::TextureView,
    /// The grid once built and blurred down: what `tone_apply` reads.
    grid: wgpu::TextureView,
    /// The grid as built, before its blur.
    built: wgpu::TextureView,
    /// Between the two blurs.
    across: wgpu::TextureView,
    passes: [(wgpu::RenderPipeline, wgpu::BindGroup, &'static str); 4],
    bytes: u64,
}

impl ToneGrid {
    /// The grid of a picture of `size`, built from `source`: the picture's
    /// linear light, one sample a pixel, `size` texels.
    pub fn new(device: &wgpu::Device, source: &wgpu::TextureView, size: (u32, u32)) -> Self {
        let size = (size.0.max(1), size.1.max(1));
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tuile local tone"),
            source: wgpu::ShaderSource::Wgsl([WGSL, PASSES_WGSL].concat().into()),
        });
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tuile local tone"),
            contents: bytemuck::bytes_of(&ToneFrame::new(size, LocalTone::NONE, 1.0)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let (fw, fh) = fine_size(size);
        let (cols, rows) = grid_size(size);
        let texture = |label, format, (w, h): (u32, u32)| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let grid_texels = (cols, rows * TILES);
        let fine = texture("tuile local tone fine", FINE_FORMAT, (fw, fh));
        let across = texture("tuile local tone across", GRID_FORMAT, grid_texels);
        let built = texture("tuile local tone built", GRID_FORMAT, grid_texels);
        let grid = texture("tuile local tone grid", GRID_FORMAT, grid_texels);
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tuile local tone"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tuile local tone"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pass = |entry: &'static str, format, input: &wgpu::TextureView| {
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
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
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(entry),
                layout: &bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(input),
                    },
                ],
            });
            (pipeline, group, entry)
        };
        let passes = [
            pass("fs_fine", FINE_FORMAT, source),
            pass("fs_build", GRID_FORMAT, &fine),
            pass("fs_across", GRID_FORMAT, &built),
            pass("fs_down", GRID_FORMAT, &across),
        ];
        let bytes = u64::from(fw * fh) * 4 + 3 * u64::from(grid_texels.0 * grid_texels.1) * 8;
        // Between cells, linear; never past a tile's edge, which a read
        // clamps to its cells' centres.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("tuile local tone grid"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            size,
            uniform,
            sampler,
            fine,
            grid,
            built,
            across,
            passes,
            bytes,
        }
    }

    /// The picture size this grid was made for.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The uniform `tone_apply` reads, the grid's passes too.
    pub fn uniform(&self) -> &wgpu::Buffer {
        &self.uniform
    }

    /// The grid `tone_apply` reads, once [`ToneGrid::record`]ed.
    pub fn grid(&self) -> &wgpu::TextureView {
        &self.grid
    }

    /// The filtering sampler `tone_apply` reads the grid with.
    pub fn sampler(&self) -> &wgpu::Sampler {
        &self.sampler
    }

    /// Writes the tone's values for the next frames.
    pub fn set(&self, queue: &wgpu::Queue, tone: LocalTone, knee: f32) {
        queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::bytes_of(&ToneFrame::new(self.size, tone, knee)),
        );
    }

    /// The GPU bytes the grid holds: the fine picture and three grids.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Records the four passes, from the source to the grid.
    pub fn record(&self, encoder: &mut wgpu::CommandEncoder) {
        let targets = [&self.fine, &self.built, &self.across, &self.grid];
        for ((pipeline, group, label), target) in self.passes.iter().zip(targets) {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}
