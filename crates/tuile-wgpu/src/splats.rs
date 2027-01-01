// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Fields of gaussian splats on the GPU: a field's instance buffer and the
//! order it is drawn in ([`PreparedSplats`]), the law a frame projects them
//! by ([`SplatsFrame`]) and the pipeline that draws them
//! ([`SplatsPipeline`]).
//!
//! A splat is an ellipse facing the screen, one instance of six corners, as
//! a point is a square. Two things make it not a point.
//!
//! **It is ordered.** Alpha blending is not commutative, so a field is drawn
//! back to front, and the order is recomputed on the CPU when the eye has
//! moved far enough to change it ([`tuile_core::splat_order`]). The ordered
//! splats are then gathered into the instance buffer in that order. An
//! index buffer would be cheaper to upload and cannot be used: with
//! instancing, instance `i` reads element `i` of *every* instance-stepped
//! buffer, so a second buffer of indices would hand the shader the `i`th
//! order alongside the `i`th splat and order nothing at all. Indexing the
//! splats in the shader instead needs a storage buffer in the vertex stage,
//! which WebGL2 does not have and this backend still compiles for.
//!
//! **It tests depth and does not write it.** Tested, so the ground in front
//! of a field hides it — that is terrain occlusion, whole. Not written, so
//! the splats of one field do not cut each other, which back-to-front
//! blending requires. Nothing drawn after a field is occluded by it, so the
//! pass sits where the ground has already been drawn.

use std::sync::Arc;

use tuile_core::points::DecodedPoints;
use tuile_core::splat_order::{CountingSort, SplatOrder, SplatView};
use tuile_core::splats::DecodedSplats;

use crate::context::GpuContext;
use crate::host::TargetLayout;

/// One splat as uploaded: where it is, what colour it reconstructs to from
/// its direct term, and the shape of it — the spread along its own three
/// axes and the turn that puts those axes in the world.
///
/// 44 bytes. The bands above the direct term are not here: they are a
/// sheen, nine times the rest of a splat as floats, and nothing evaluates
/// them yet.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SplatInstance {
    pub position: [f32; 3],
    pub colour: [u8; 4],
    pub scale: [f32; 3],
    pub rotation: [f32; 4],
}

impl SplatInstance {
    /// One instance a splat: the corners come from the vertex index.
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<SplatInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![
            0 => Float32x3, 1 => Unorm8x4, 2 => Float32x3, 3 => Float32x4
        ],
    };
}

/// The corners a splat is drawn with: two triangles, as a point's square.
const CORNERS: u32 = 6;

/// A field on the GPU, with the order it is drawn in.
pub struct PreparedSplats {
    /// The splats, back to front. Rewritten when the eye has moved far
    /// enough that the order no longer stands.
    instances: wgpu::Buffer,
    count: u32,
    /// The field itself, kept so the order can be recomputed without
    /// reading it back off the GPU.
    field: Arc<DecodedSplats>,
    /// The sort's own scratch, kept so that reordering allocates nothing
    /// after the first time.
    sort: CountingSort,
    /// Where the eye was when the order was last computed. `None` before
    /// the first one.
    ordered_from: Option<SplatView>,
    /// The order, as the sort last wrote it.
    indices: Vec<u32>,
    /// The ordered instances, gathered here before they are uploaded.
    gathered: Vec<SplatInstance>,
    /// What it holds on the GPU: the instance buffer as created.
    pub bytes: usize,
}

impl PreparedSplats {
    /// How many splats.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Puts the field in order for an eye at `eye`, in the tile's own local
    /// frame, and uploads it — unless the order it already holds still
    /// stands, in which case nothing is computed and nothing is written.
    ///
    /// Returns whether it reordered, which is what a test reads to show the
    /// staleness rule doing its work.
    pub fn reorder(&mut self, queue: &wgpu::Queue, eye: glam::Vec3) -> bool {
        let view = SplatView { eye };
        if let Some(from) = &self.ordered_from {
            if tuile_core::splat_order::order_still_holds(&self.field, from, &view) {
                return false;
            }
        }
        self.sort.order(&self.field, &view, &mut self.indices);
        self.gathered.clear();
        self.gathered
            .extend(self.indices.iter().map(|&i| instance_of(&self.field, i)));
        queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&self.gathered));
        self.ordered_from = Some(view);
        true
    }

    /// Whether an order has been computed at all. A field is not drawn
    /// before one has: the first frame of a field would otherwise be the
    /// one frame drawn in whatever order the source wrote it, which over a
    /// globe is the one order that is certainly wrong.
    pub fn ordered(&self) -> bool {
        self.ordered_from.is_some()
    }
}

/// Uploads the field hanging off `points`, if one does.
pub(crate) fn prepare_splats(gpu: &GpuContext, points: &DecodedPoints) -> Option<PreparedSplats> {
    let field = points.splats.as_ref()?;
    if field.is_empty() {
        return None;
    }
    // Uploaded in the source's own order and not drawn in it: `ordered()`
    // is false until the first `reorder` replaces these bytes.
    let instances: Vec<SplatInstance> = (0..field.len())
        .map(|i| instance_of(field, i as u32))
        .collect();
    let instance_buf = gpu.buffer_with(
        "tuile splats",
        wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        bytemuck::cast_slice(&instances),
    );
    Some(PreparedSplats {
        bytes: instance_buf.size() as usize,
        count: u32::try_from(instances.len()).unwrap_or(u32::MAX),
        instances: instance_buf,
        field: Arc::clone(field),
        sort: CountingSort::default(),
        ordered_from: None,
        indices: Vec::new(),
        gathered: Vec::with_capacity(instances.len()),
    })
}

/// Splat `i` of `field` as the GPU holds it.
fn instance_of(field: &DecodedSplats, i: u32) -> SplatInstance {
    let i = i as usize;
    let [r, g, b] = field.diffuse_colour(i);
    SplatInstance {
        position: field.means[i],
        colour: [byte(r), byte(g), byte(b), byte(field.opacities[i])],
        scale: field.scales[i],
        rotation: field.rotations[i],
    }
}

/// A normalised value as the byte a colour carries.
fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// How a frame projects a field: what the vertex shader needs that the
/// view's own uniform does not carry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplatsFrame {
    /// World to camera, the matrix the Jacobian of the projection is taken
    /// at. The view's uniform carries only `view_proj`, out of which the
    /// camera-space depth of a splat cannot be recovered.
    pub view: [f32; 16],
    /// The picture's size in pixels.
    pub picture_px: [u32; 2],
    /// The vertical field of view, radians.
    pub fovy_rad: f32,
    /// How far out a splat's quad reaches, in standard deviations.
    ///
    /// `sqrt(2 ln 255)`, about 3.33, by default: the distance at which a
    /// gaussian falls under a byte of alpha, and so the nearest place the
    /// quad can end without ending on an edge. Three, the number usually
    /// quoted, is not that place — at three standard deviations a gaussian
    /// is still at 1.1% of its peak, nearly three times a byte, and a quad
    /// cut there ends on a visible rim. That is one of the ways a field of
    /// ellipses comes out looking like a field of squares.
    pub reach: f32,
    /// Added to the projected covariance's diagonal, pixels squared, so
    /// that a splat narrower than a pixel is widened to one rather than
    /// falling through the raster. A field full of holes is worse than a
    /// field slightly too soft.
    pub dilation: f32,
    /// The most pixels a splat's quad may reach from its centre: one splat
    /// at the eye must not cost the whole picture's fill rate.
    pub max_px: f32,
}

/// How far out a quad reaches, in standard deviations: where a gaussian
/// falls under a byte of alpha, `sqrt(2 ln 255)`. Nearer than this the quad
/// ends while the splat still has alpha to draw, and the splat gets an edge
/// it never had; further is fill rate spent on nothing.
const CUT: f32 = 3.329_043;

impl Default for SplatsFrame {
    fn default() -> Self {
        Self {
            view: glam::Mat4::IDENTITY.to_cols_array(),
            picture_px: [0, 0],
            fovy_rad: std::f32::consts::FRAC_PI_2,
            reach: CUT,
            dilation: 0.3,
            max_px: 1024.0,
        }
    }
}

impl SplatsFrame {
    /// The focal length in pixels along each axis, from the field of view
    /// and the picture: the number the Jacobian is built from.
    fn focal(&self) -> [f32; 2] {
        let height = self.picture_px[1] as f32;
        let width = self.picture_px[0] as f32;
        let fy = 0.5 * height / (0.5 * self.fovy_rad).tan();
        // The horizontal focal length is the vertical one: a pixel is
        // square, and the horizontal field widens with the picture.
        [fy.max(0.0), fy.max(0.0)].map(|f| if width > 0.0 { f } else { 0.0 })
    }

    /// Whether a field can be drawn by it: a picture of no size projects
    /// nothing.
    pub fn drawable(&self) -> bool {
        self.picture_px[0] > 0 && self.picture_px[1] > 0 && self.fovy_rad > 0.0
    }

    /// The uniform's words: the view matrix, the picture and the law.
    fn uniform(&self) -> [f32; 24] {
        let [fx, fy] = self.focal();
        let mut out = [0.0f32; 24];
        out[..16].copy_from_slice(&self.view);
        out[16] = self.picture_px[0] as f32;
        out[17] = self.picture_px[1] as f32;
        out[18] = fx;
        out[19] = fy;
        out[20] = self.dilation;
        out[21] = self.reach;
        out[22] = self.max_px;
        out
    }
}

/// The splat shader, as the backend compiles it.
pub fn splats_wgsl() -> &'static str {
    include_str!("splats.wgsl")
}

/// The pipeline fields are drawn with, and the frame's projection law.
pub(crate) struct SplatsPipeline {
    pipeline: wgpu::RenderPipeline,
    frame_buf: wgpu::Buffer,
    frame_bg: wgpu::BindGroup,
    /// Whether a host has said how its fields project this session; none
    /// drawn before.
    framed: std::sync::atomic::AtomicBool,
}

impl SplatsPipeline {
    pub(crate) fn new(gpu: &GpuContext, layout: TargetLayout) -> Self {
        let device = &gpu.device;
        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tuile splats frame"),
            entries: &[crate::points::vertex_uniform(0)],
        });
        let frame_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tuile splats frame"),
            size: std::mem::size_of::<[f32; 24]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tuile splats frame"),
            layout: &frame_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_buf.as_entire_binding(),
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tuile splats"),
            source: wgpu::ShaderSource::Wgsl(splats_wgsl().into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tuile splats"),
            bind_group_layouts: &[Some(&gpu.view_bgl), Some(&gpu.tile_bgl), Some(&frame_bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tuile splats"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_splats"),
                compilation_options: Default::default(),
                buffers: &[Some(SplatInstance::LAYOUT)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            // Tested and not written: see the module's note. The stencil is
            // not touched — the ground's ownership marks are the ground's.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: layout.drawn_depth(device),
                depth_write_enabled: Some(false),
                depth_compare: Some(layout.direction.nearer()),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: layout.samples,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_splats"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: layout.colour,
                    // The fragment shader multiplies the colour by the
                    // alpha itself, so the blend adds what arrives and
                    // keeps what the alpha leaves of what is already there.
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            frame_buf,
            frame_bg,
            framed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Whether a host has said how its fields project.
    pub(crate) fn framed(&self) -> bool {
        self.framed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_frame(&self, queue: &wgpu::Queue, frame: &SplatsFrame) {
        queue.write_buffer(&self.frame_buf, 0, bytemuck::cast_slice(&frame.uniform()));
        self.framed
            .store(frame.drawable(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Draws every field of `tiles`, each in the order it holds. Leaves the
    /// pass on its own pipeline.
    pub(crate) fn render<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        view_bg: &wgpu::BindGroup,
        tiles: impl Iterator<Item = &'t crate::PreparedTile>,
    ) {
        if !self.framed() {
            return;
        }
        let mut tiles = tiles.filter(|t| t.splats.iter().any(PreparedSplats::ordered));
        let Some(first) = tiles.next() else {
            return;
        };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, view_bg, &[]);
        pass.set_bind_group(2, &self.frame_bg, &[]);
        for tile in std::iter::once(first).chain(tiles) {
            pass.set_bind_group(1, &tile.tile_bg, &[]);
            for field in &tile.splats {
                // A field whose order has not been computed is not drawn:
                // the one order certainly wrong is the source's own.
                if !field.ordered() {
                    continue;
                }
                pass.set_vertex_buffer(0, field.instances.slice(..));
                pass.draw(0..CORNERS, 0..field.count);
            }
        }
    }
}

/// The clouds of `content` that are drawn as points.
///
/// A cloud that carries a field of gaussian splats is **not** one of them.
/// That cloud is the *fallback* the extension describes — what a reader
/// which cannot draw ellipses should draw in their place — and a reader
/// that draws both puts one hard opaque square over every ellipse. The
/// field is still there, behind, and never seen: the picture is a point
/// cloud wearing a splat field's memory.
pub(crate) fn drawn_as_points(clouds: &[DecodedPoints]) -> impl Iterator<Item = &DecodedPoints> {
    clouds.iter().filter(|cloud| cloud.splats.is_none())
}

#[cfg(test)]
#[path = "splats_tests.rs"]
mod tests;
