// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The frame's local tone: the scene drawn in linear light, its grid built,
//! and the picture written through it ([`tuile_atmosphere::tone`]).
//!
//! Where the device can draw a float target with four samples and resolve
//! it, and build the grid, our own frame takes three steps rather than one:
//!
//! 1. the scene (the ground, the sky, a host's shapes) is drawn into a
//!    multisampled float target and resolved into a float texture,
//!    highlights not yet rolled off;
//! 2. the grid's four small passes read that texture (`tuile_atmosphere::
//!    tone_gpu::ToneGrid`, shared with every renderer that draws a picture);
//! 3. one full-screen pass writes the picture through the grid into the
//!    display's target, rolls the highlights off there, and the viewer's
//!    controls are drawn over it in the same pass: they are the display's,
//!    and no exposure is theirs.
//!
//! The capability decides, never a setting: [`scene_format`]. Where it is
//! missing (WebGL2 without `EXT_color_buffer_float`) the frame is drawn as
//! it always was, in one pass, its highlights rolled off in the scene's
//! shaders, and no local tone. [`TonePath`] says which a frame takes.
//!
//! # What it holds
//!
//! The float texture the scene resolves into (4 bytes a pixel in
//! `Rg11b10Ufloat`, 8 in `Rgba16Float`) and the grid (a fine picture of four
//! texels a cell a side, in 32-bit floats, and three grids of 64 rows in half
//! floats: under a megabyte at any size). The multisampled float target
//! is transient where the device allows it, as the frame's own colour is:
//! on a tiled GPU (Apple's, a phone's) it lives in tile memory and holds
//! nothing; elsewhere it holds four samples a pixel. [`ToneTargets::bytes`]
//! counts what is resident, for the graphics budget.

use crate::context::{GpuContext, DEPTH_FORMAT, SAMPLES};
use tuile_atmosphere::tone::LocalTone;
use tuile_atmosphere::tone_gpu::{ToneGrid, WGSL};

/// Which way a frame is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonePath {
    /// The scene in `format`, linear, then the local tone.
    Local(wgpu::TextureFormat),
    /// One pass, the global exposure alone: the device cannot draw the
    /// scene in a float target or build the grid.
    Global,
}

/// The float format the scene is drawn in where the adapter can draw,
/// multisample, blend and resolve it, and build the grid; `None` where it
/// cannot. The compact `Rg11b10Ufloat` where the device has the feature
/// that makes it renderable (`RG11B10UFLOAT_RENDERABLE`, which a host then
/// requests: [`scene_features`]), `Rgba16Float` otherwise.
pub fn scene_format(adapter: &wgpu::Adapter) -> Option<wgpu::TextureFormat> {
    if !tuile_atmosphere::tone_gpu::device_can_build(adapter) {
        return None;
    }
    let drawable = |format: wgpu::TextureFormat| {
        let f = adapter.get_texture_format_features(format);
        f.allowed_usages
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING)
            && f.flags.contains(
                wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4
                    | wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE
                    | wgpu::TextureFormatFeatureFlags::BLENDABLE,
            )
    };
    let compact = wgpu::TextureFormat::Rg11b10Ufloat;
    if adapter
        .features()
        .contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
        && drawable(compact)
    {
        return Some(compact);
    }
    let wide = wgpu::TextureFormat::Rgba16Float;
    drawable(wide).then_some(wide)
}

/// The device features [`scene_format`]'s choice needs.
pub fn scene_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    match scene_format(adapter) {
        Some(wgpu::TextureFormat::Rg11b10Ufloat) => wgpu::Features::RG11B10UFLOAT_RENDERABLE,
        _ => wgpu::Features::empty(),
    }
}

/// Whether a target of `format` holds a scene before its picture: a float
/// format, whose highlights the pass that reads it rolls off.
pub fn is_scene_format(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rg11b10Ufloat
            | wgpu::TextureFormat::Rgba16Float
            | wgpu::TextureFormat::Rgba32Float
    )
}

/// The bytes a pixel of `format` holds, for the targets [`ToneTargets`]
/// makes.
fn texel_bytes(format: wgpu::TextureFormat) -> u64 {
    match format {
        wgpu::TextureFormat::Rg11b10Ufloat => 4,
        _ => 8,
    }
}

/// The scene's targets, the grid and the last pass, for one size.
pub(crate) struct ToneTargets {
    pub(crate) format: wgpu::TextureFormat,
    /// The multisampled scene, transient where the device allows it.
    pub(crate) samples: wgpu::TextureView,
    /// The multisampled scene kept past its pass, for a pass after the
    /// frame that draws over its samples: made when first asked for.
    kept: std::sync::OnceLock<wgpu::TextureView>,
    /// The scene, resolved: what the grid and the last pass read.
    pub(crate) scene: wgpu::TextureView,
    pub(crate) grid: ToneGrid,
    pipeline: wgpu::RenderPipeline,
    group: wgpu::BindGroup,
    size: (u32, u32),
    transient: bool,
}

impl ToneTargets {
    /// `display` is the format the picture is written in: the frame's.
    pub(crate) fn new(
        gpu: &GpuContext,
        format: wgpu::TextureFormat,
        display: wgpu::TextureFormat,
        size: (u32, u32),
        transient: bool,
    ) -> Self {
        let device = &gpu.device;
        let texture = |label, samples, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let samples = texture(
            "tuile scene samples",
            SAMPLES,
            if transient {
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TRANSIENT_ATTACHMENT
            } else {
                wgpu::TextureUsages::RENDER_ATTACHMENT
            },
        );
        let scene = texture(
            "tuile scene",
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let grid = ToneGrid::new(device, &scene, size);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tuile local tone picture"),
            source: wgpu::ShaderSource::Wgsl([WGSL, PICTURE].concat().into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tuile local tone picture"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            // The picture's pass carries the frame's depth for the controls
            // drawn after it; this pass neither tests nor writes it.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(display.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tuile local tone picture"),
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
                    resource: wgpu::BindingResource::TextureView(&scene),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(grid.sampler()),
                },
            ],
        });
        Self {
            format,
            samples,
            kept: std::sync::OnceLock::new(),
            scene,
            grid,
            pipeline,
            group,
            size,
            transient,
        }
    }

    /// The multisampled scene a frame draws into: kept past its pass when a
    /// pass after it loads its samples.
    pub(crate) fn samples(&self, gpu: &GpuContext, kept: bool) -> &wgpu::TextureView {
        if !kept || !self.transient {
            return &self.samples;
        }
        self.kept.get_or_init(|| {
            gpu.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("tuile scene samples (kept)"),
                    size: wgpu::Extent3d {
                        width: self.size.0,
                        height: self.size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: SAMPLES,
                    dimension: wgpu::TextureDimension::D2,
                    format: self.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        })
    }

    pub(crate) fn set(&self, queue: &wgpu::Queue, tone: LocalTone, knee: f32) {
        self.grid.set(queue, tone, knee);
    }

    /// The GPU bytes resident: the resolved scene, the grid, and the
    /// multisampled scene where it is not transient (and its kept twin,
    /// once made).
    pub(crate) fn bytes(&self) -> u64 {
        let pixels = u64::from(self.size.0) * u64::from(self.size.1);
        let texel = texel_bytes(self.format);
        let samples = pixels * texel * u64::from(SAMPLES);
        let multisampled = if self.transient { 0 } else { samples }
            + if self.kept.get().is_some() {
                samples
            } else {
                0
            };
        pixels * texel + self.grid.bytes() + multisampled
    }

    /// Draws the picture through the grid: the first draw of the picture's
    /// pass.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_viewport(0.0, 0.0, self.size.0 as f32, self.size.1 as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, self.size.0, self.size.1);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// The last pass's own entry points, after `tone.wgsl`.
pub(crate) const PICTURE: &str = r"
@group(0) @binding(0) var<uniform> frame: ToneFrame;
@group(0) @binding(1) var grid: texture_2d<f32>;
@group(0) @binding(2) var scene: texture_2d<f32>;
@group(0) @binding(3) var grid_sampler: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let corner = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = vec2u(at.xy);
    return vec4f(tone_apply(grid, grid_sampler, frame, p, textureLoad(scene, p, 0).rgb), 1.0);
}
";
