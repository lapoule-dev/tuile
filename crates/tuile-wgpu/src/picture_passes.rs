// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A host's passes over the picture (`tuile_extension`), in the viewer:
//! each a full-screen draw, its result composed by the blend, `scene × (1 −
//! a) + rgb` (premultiplied), in the order of the registry.
//!
//! Passes that do not read the distance are drawn inside the frame's pass
//! ([`PicturePasses::render`]), after the scene — the ground with its air,
//! the sea, the sky, the tilesets, the overlays tested against the ground —
//! and before what is over the air. Where one reads the distance, all are
//! drawn in a pass after the frame's ([`PicturePasses::render_after`]), which
//! reads the frame's depth, kept for it ([`crate::FrameTargets::with_distance`]),
//! as metres from the eye along each pixel's line of sight: `TUILE_FAR` where
//! nothing was drawn. A WebGL2 context cannot read a multisampled depth: a
//! pass that reads the distance is refused there, by name.

use tuile_extension::gpu::{PassFrame, Passes, Waiting};
use tuile_extension::wgsl::Drawn;
use tuile_extension::{Refusal, Registry};

use crate::context::{GpuContext, DEPTH_FORMAT, SAMPLES};
use crate::surface::FramePass;

/// The passes, their group and a pipeline each.
pub struct PicturePasses {
    passes: Passes,
    bind: Option<wgpu::BindGroup>,
    pipelines: Vec<wgpu::RenderPipeline>,
    /// Where a pass reads the distance: the eye's inverse projection the
    /// frame's depth is read back through, and the passes drawn after the
    /// frame's pass.
    distance: Option<wgpu::Buffer>,
    /// Where the picture sits in the frame, `x, y, width, height` in pixels
    /// (all zero: the frame itself), read by the passes at binding 1.
    picture: Option<wgpu::Buffer>,
    rect: [u32; 4],
}

/// The viewer's own bindings beside the passes', where one reads the
/// distance: the frame's depth, and the inverse of the projection it was
/// drawn with.
fn picture_entry() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 1,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn distance_entries() -> Vec<wgpu::BindGroupLayoutEntry> {
    vec![
        wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: true,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 3,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        },
    ]
}

impl PicturePasses {
    /// None: what the viewer draws until a host gives it some.
    pub fn none() -> Self {
        Self {
            passes: Passes::none(0, wgpu::ShaderStages::FRAGMENT),
            bind: None,
            pipelines: Vec::new(),
            distance: None,
            picture: None,
            rect: [0; 4],
        }
    }

    /// The uses of `registry`, drawn into the frame's multisampled target of
    /// `target_format` (its depth [`DEPTH_FORMAT`], [`SAMPLES`] samples),
    /// each held to the shader profile. What cannot be drawn is refused,
    /// naming the extension.
    pub fn new(
        gpu: &GpuContext,
        target_format: wgpu::TextureFormat,
        registry: &Registry,
    ) -> Result<Self, Refusal> {
        let reads = registry
            .manifests()
            .any(|m| m.pass.as_ref().is_some_and(|pass| pass.distance));
        let webgl = gpu.device.adapter_info().backend == wgpu::Backend::Gl;
        let mut own = vec![picture_entry()];
        if reads {
            own.extend(distance_entries());
        }
        let passes = Passes::of(
            &gpu.device,
            &gpu.queue,
            registry,
            0,
            wgpu::ShaderStages::FRAGMENT,
            own,
        )?;
        if webgl {
            if let Some(i) = (0..passes.len()).find(|i| passes.reads_distance(*i)) {
                return Err(Refusal(format!(
                    "extension `{}`: its pass reads the distance, and a WebGL2 context cannot read the frame's depth",
                    passes.id(i)
                )));
            }
        }
        let Some(group) = passes.layout() else {
            return Ok(Self::none());
        };
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("tuile picture passes"),
                source: wgpu::ShaderSource::Wgsl(wgsl(&passes, reads).into()),
            });
        let layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("tuile picture passes"),
                bind_group_layouts: &[Some(group)],
                immediate_size: 0,
            });
        let pipelines = (0..passes.len())
            .map(|i| {
                let entry = format!("tuile_picture_{i}");
                gpu.device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(passes.id(i)),
                        layout: Some(&layout),
                        vertex: wgpu::VertexState {
                            module: &module,
                            entry_point: Some("tuile_picture_vs"),
                            compilation_options: Default::default(),
                            buffers: &[],
                        },
                        primitive: wgpu::PrimitiveState::default(),
                        // In the frame's pass, whose attachment it shares:
                        // tested against nothing, writing nothing. After
                        // it, reading its depth: no depth attachment.
                        depth_stencil: (!reads).then(|| wgpu::DepthStencilState {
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
                            entry_point: Some(&entry),
                            compilation_options: Default::default(),
                            targets: &[Some(wgpu::ColorTargetState {
                                format: target_format,
                                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                                write_mask: wgpu::ColorWrites::ALL,
                            })],
                        }),
                        multiview_mask: None,
                        cache: None,
                    })
            })
            .collect();
        let distance = reads.then(|| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tuile picture passes: the eye's inverse projection"),
                size: 64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let picture = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tuile picture passes: the picture's rectangle"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue
            .write_buffer(&picture, 0, bytemuck::cast_slice(&[0u32; 4]));
        Ok(Self {
            // Where the distance is read, the group holds the frame's depth
            // and is made with it, each frame ([`Self::render_after`]).
            bind: (!reads)
                .then(|| {
                    passes.bind_group(
                        &gpu.device,
                        &[wgpu::BindGroupEntry {
                            binding: 1,
                            resource: picture.as_entire_binding(),
                        }],
                    )
                })
                .flatten(),
            passes,
            pipelines,
            distance,
            picture: Some(picture),
            rect: [0; 4],
        })
    }

    /// Whether a pass reads the distance: the frame then keeps its depth
    /// ([`crate::FrameTargets::with_distance`]) and the passes are drawn
    /// after its pass ([`Self::render_after`]).
    pub fn reads_distance(&self) -> bool {
        self.distance.is_some()
    }

    /// The projection the frame is drawn with, from world positions taken
    /// relative to the eye to clip space — the renderer's `view_proj`
    /// where its render origin is the eye: what the frame's depth is read
    /// back through, from the next frame on. Nothing where no pass reads
    /// the distance.
    pub fn set_view(&self, gpu: &GpuContext, view_proj_from_eye: [f32; 16]) {
        let Some(buffer) = &self.distance else {
            return;
        };
        let inverse = glam::Mat4::from_cols_array(&view_proj_from_eye)
            .as_dmat4()
            .inverse()
            .as_mat4()
            .to_cols_array();
        gpu.queue
            .write_buffer(buffer, 0, bytemuck::cast_slice(&inverse));
    }

    /// Where the picture sits in the frame, in pixels: its top-left corner
    /// and its size, where a letterbox leaves bars around it. The passes
    /// are drawn inside it only, and are handed `coord` from its corner and
    /// the distance read at the pixel under it. Left alone, the picture is the
    /// frame itself, as a film's.
    pub fn set_picture(&mut self, gpu: &GpuContext, origin: (u32, u32), size: (u32, u32)) {
        let rect = [origin.0, origin.1, size.0, size.1];
        let Some(buffer) = &self.picture else {
            return;
        };
        if rect != self.rect {
            gpu.queue
                .write_buffer(buffer, 0, bytemuck::cast_slice(&rect));
            self.rect = rect;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }

    /// Asks each pass for the frame, once, and writes what the frame's eye
    /// reads. A pass not ready keeps what it last drew, or is not drawn
    /// while it never was; the uses waiting are returned, for the viewer to
    /// say so.
    pub fn frame(
        &mut self,
        gpu: &GpuContext,
        frame: &PassFrame<'_>,
    ) -> Result<Vec<Waiting>, Refusal> {
        let waiting = self.passes.frame(frame)?;
        self.passes
            .write_eye(&gpu.queue, frame.camera, Drawn::First, frame);
        Ok(waiting)
    }

    /// Draws every pass that has been ready, in order, inside the frame's
    /// pass. Nothing where a pass reads the distance: they are drawn after
    /// it ([`Self::render_after`]).
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(bind) = &self.bind else {
            return;
        };
        for (i, pipeline) in self.pipelines.iter().enumerate() {
            if !self.passes.drawn(i) {
                continue;
            }
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Where a pass reads the distance: every pass that has been ready, in
    /// order, in a pass of its own after the frame's, over its samples and
    /// resolved as the frame's was, reading its depth. `frame` is what the
    /// frame's pass leaves ([`FramePass`]); a frame that kept no depth
    /// draws nothing here. Nothing where no pass reads the distance.
    pub fn render_after(
        &self,
        gpu: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FramePass<'_>,
    ) {
        let (Some(eye), Some(picture), Some(depth)) = (&self.distance, &self.picture, frame.depth)
        else {
            return;
        };
        if !(0..self.passes.len()).any(|i| self.passes.drawn(i)) {
            return;
        }
        let Some(bind) = self.passes.bind_group(
            &gpu.device,
            &[
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: picture.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: eye.as_entire_binding(),
                },
            ],
        ) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("tuile picture passes"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: frame.colour,
                resolve_target: Some(frame.resolve),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        // Inside the picture only: the bars around it keep what was drawn.
        let [x, y, w, h] = self.rect;
        if w != 0 && h != 0 {
            pass.set_viewport(x as f32, y as f32, w as f32, h as f32, 0.0, 1.0);
            pass.set_scissor_rect(x, y, w, h);
        }
        for (i, pipeline) in self.pipelines.iter().enumerate() {
            if !self.passes.drawn(i) {
                continue;
            }
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// The passes' module: their WGSL, a full-screen triangle, and a fragment
/// entry each, `tuile_picture_{i}`; where the distance is read, what reads
/// it from the frame's depth.
fn wgsl(passes: &Passes, reads: bool) -> String {
    let mut out = passes.wgsl();
    out += "
@vertex
fn tuile_picture_vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let at = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(at * 2.0 - 1.0, 0.0, 1.0);
}
";
    out += "
// The picture in the frame: its corner and size in pixels; size 0, the frame.
@group(0) @binding(1) var<uniform> tuile_viewer_picture: vec4u;
";
    let distance = if reads {
        out += "
@group(0) @binding(2) var tuile_viewer_depth: texture_depth_multisampled_2d;
// From clip space back to world positions relative to the eye.
@group(0) @binding(3) var<uniform> tuile_viewer_unproject: mat4x4f;

// Metres from the eye to what the frame drew at `coord`, counted from the
// picture's corner, along its line of sight; `TUILE_FAR` where it drew
// nothing (the depth as cleared).
fn tuile_viewer_distance(coord: vec2u) -> f32 {
    let depth = textureLoad(tuile_viewer_depth, coord + tuile_viewer_picture.xy, 0);
    if (depth >= 1.0) { return TUILE_FAR; }
    var size = vec2f(textureDimensions(tuile_viewer_depth));
    if (tuile_viewer_picture.z > 0u && tuile_viewer_picture.w > 0u) {
        size = vec2f(tuile_viewer_picture.zw);
    }
    let uv = (vec2f(coord) + 0.5) / size;
    let ndc = vec4f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    let at = tuile_viewer_unproject * ndc;
    if (abs(at.w) < 1e-30) { return TUILE_FAR; }
    return min(length(at.xyz / at.w), TUILE_FAR);
}
";
        "tuile_viewer_distance(coord)"
    } else {
        "TUILE_FAR"
    };
    for i in 0..passes.len() {
        let call = passes.call(i, "coord", "tuile_ray(coord)", distance);
        out += &format!(
            "
@fragment
fn tuile_picture_{i}(@builtin(position) at: vec4f) -> @location(0) vec4f {{
    tuile_frame = tuile_frame_of_eye;
    let coord = vec2u(at.xy) - tuile_viewer_picture.xy;
    return {call};
}}
"
        );
    }
    out
}
