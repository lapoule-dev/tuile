// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Point clouds on the GPU: a cloud's vertex buffer and uniform
//! ([`PreparedPoints`]), the law its points are sized by ([`PointSize`],
//! [`PointsFrame`]) and the pipeline that draws them ([`PointsPipeline`]).
//!
//! A point is a square facing the screen: one instance of six corners,
//! drawn with instancing — what WebGPU and WebGL2 both have, where a
//! point primitive's size is fixed at one pixel. It writes and tests depth
//! like any surface and never touches the stencil, so the ground under a
//! cloud is drawn as if the cloud were not there: a cloud never takes a
//! pixel of ground it does not cover with a point.

use tuile_core::budget::cost::{POINTS_UNIFORM_BYTES, UNIFORM_ALIGNMENT};
use tuile_core::points::{DecodedPoints, PointColour};

use crate::context::GpuContext;
use crate::host::TargetLayout;

/// One point as uploaded: its position in the tile's local frame and its
/// colour, sRGB-encoded with a linear alpha. 16 bytes, as the budget
/// charges ([`tuile_core::points::POINT_STRIDE`]).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PointVertex {
    pub position: [f32; 3],
    pub colour: [u8; 4],
}

impl PointVertex {
    /// One vertex an instance: the corners come from the vertex index.
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<PointVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Unorm8x4],
    };
}

/// The corners a point is drawn with: two triangles.
const CORNERS: u32 = 6;

/// A cloud on the GPU.
pub struct PreparedPoints {
    pub(crate) vertex_buf: wgpu::Buffer,
    pub(crate) count: u32,
    pub(crate) bind_group: wgpu::BindGroup,
    _uniform: wgpu::Buffer,
    /// What it holds: its vertex buffer as created, and its uniform at the
    /// alignment a uniform takes — as the tile's own uniform is counted.
    pub bytes: usize,
}

/// The uniform's bytes as charged: aligned as a uniform offset must be.
fn uniform_bytes() -> u64 {
    POINTS_UNIFORM_BYTES.div_ceil(UNIFORM_ALIGNMENT) * UNIFORM_ALIGNMENT
}

/// Uploads `points`, coloured as the context says
/// ([`GpuContext::point_colour`]).
pub(crate) fn prepare_points(gpu: &GpuContext, points: &DecodedPoints) -> PreparedPoints {
    let vertices = vertices_of(points, gpu.point_colour());
    let vertex_buf = gpu.buffer_with(
        "tuile points",
        wgpu::BufferUsages::VERTEX,
        bytemuck::cast_slice(&vertices),
    );
    let spacing = [points.spacing, 0.0, 0.0, 0.0];
    let uniform = gpu.buffer_with(
        "tuile points uniform",
        wgpu::BufferUsages::UNIFORM,
        bytemuck::cast_slice(&spacing),
    );
    crate::ops::OpCounters::add(&gpu.ops.bind_groups_created, 1);
    let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tuile points"),
        layout: &gpu.points_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform.as_entire_binding(),
        }],
    });
    PreparedPoints {
        bytes: (vertex_buf.size() + uniform_bytes()) as usize,
        count: u32::try_from(vertices.len()).unwrap_or(u32::MAX),
        vertex_buf,
        bind_group,
        _uniform: uniform,
    }
}

/// `points`' vertices, coloured by `how`.
pub(crate) fn vertices_of(points: &DecodedPoints, how: &PointColour) -> Vec<PointVertex> {
    points
        .positions
        .iter()
        .zip(points.colours_by(how))
        .map(|(position, colour)| PointVertex {
            position: *position,
            colour,
        })
        .collect()
}

/// How big a point is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointSize {
    /// Every point this many pixels across.
    Pixels(f32),
    /// Each cloud's spacing ([`DecodedPoints::spacing`]) times `scale`, in
    /// metres, attenuated by distance: between one pixel and `max_px`.
    Metres { scale: f32, max_px: f32 },
}

impl PointSize {
    /// What the reference clients draw by default: a cloud's spacing in
    /// metres, as its tile's geometric error states it, never larger on
    /// screen than the error the traversal holds tiles to — the screen-space
    /// error a tile is refined at is the size its detail is allowed to show.
    pub fn attenuated(max_error_px: f32) -> Self {
        PointSize::Metres {
            scale: 1.0,
            max_px: max_error_px,
        }
    }
}

/// What a frame's points are sized from: the picture, the projection's
/// field of view, and the law.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointsFrame {
    /// The picture's size, pixels.
    pub picture_px: [u32; 2],
    /// The vertical field of view, radians.
    pub fovy_rad: f32,
    pub size: PointSize,
}

impl PointsFrame {
    /// The uniform the shader reads (`points.wgsl`'s `PointsFrame`).
    pub(crate) fn uniform(&self) -> [f32; 8] {
        let [w, h] = self.picture_px.map(|v| v as f32);
        // The pixels one metre spans one metre away.
        let px_per_metre = h / (2.0 * (self.fovy_rad / 2.0).tan());
        let (law, size, max_px) = match self.size {
            PointSize::Pixels(px) => (0.0, px, px.max(1.0)),
            PointSize::Metres { scale, max_px } => (1.0, scale, max_px.max(1.0)),
        };
        [w, h, px_per_metre, max_px, law, size, 0.0, 0.0]
    }

    /// Whether points can be placed at all: a picture of no pixels has none.
    pub(crate) fn drawable(&self) -> bool {
        self.picture_px[0] > 0 && self.picture_px[1] > 0
    }
}

/// The layout of a cloud's own uniform: group 3 of the points pipeline.
pub(crate) fn cloud_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("tuile points cloud"),
        entries: &[vertex_uniform(0)],
    })
}

pub(crate) fn vertex_uniform(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// The points shader, as the backend compiles it.
pub fn points_wgsl() -> &'static str {
    include_str!("points.wgsl")
}

/// The pipeline points are drawn with, and the frame's size law.
pub(crate) struct PointsPipeline {
    pipeline: wgpu::RenderPipeline,
    frame_buf: wgpu::Buffer,
    frame_bg: wgpu::BindGroup,
    /// Whether a host has said how big its points are this session
    /// ([`crate::TileRenderer::set_points`]); none drawn before.
    framed: std::sync::atomic::AtomicBool,
}

impl PointsPipeline {
    pub(crate) fn new(gpu: &GpuContext, layout: TargetLayout) -> Self {
        let device = &gpu.device;
        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tuile points frame"),
            entries: &[vertex_uniform(0)],
        });
        let frame_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tuile points frame"),
            size: std::mem::size_of::<[f32; 8]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tuile points frame"),
            layout: &frame_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_buf.as_entire_binding(),
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tuile points"),
            source: wgpu::ShaderSource::Wgsl(points_wgsl().into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tuile points"),
            bind_group_layouts: &[
                Some(&gpu.view_bgl),
                Some(&gpu.tile_bgl),
                Some(&frame_bgl),
                Some(&gpu.points_bgl),
            ],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tuile points"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_points"),
                compilation_options: Default::default(),
                buffers: &[Some(PointVertex::LAYOUT)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            // Depth as any surface: nearer wins, and it is written, so the
            // ground and the meshes behind a point lose to it and those in
            // front of it win. The stencil is not touched: the ground's
            // ownership marks are the ground's.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: layout.drawn_depth(device),
                depth_write_enabled: Some(true),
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
                entry_point: Some("fs_points"),
                compilation_options: Default::default(),
                targets: &[Some(layout.colour.into())],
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

    /// Whether a host has said how big its points are.
    pub(crate) fn sized(&self) -> bool {
        self.framed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_frame(&self, queue: &wgpu::Queue, frame: &PointsFrame) {
        queue.write_buffer(&self.frame_buf, 0, bytemuck::cast_slice(&frame.uniform()));
        self.framed
            .store(frame.drawable(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Draws every cloud of `tiles`. Leaves the pass on its own pipeline:
    /// whatever is drawn next sets its own.
    pub(crate) fn render<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        view_bg: &wgpu::BindGroup,
        tiles: impl Iterator<Item = &'t crate::PreparedTile>,
    ) {
        let mut tiles = tiles.filter(|t| !t.points.is_empty()).peekable();
        if tiles.peek().is_none() {
            return;
        }
        // A point's size needs the picture's: a host that never said it
        // (`TileRenderer::set_points`) draws none, which
        // `TileRenderer::points_sized` tells it.
        if !self.sized() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, view_bg, &[]);
        pass.set_bind_group(2, &self.frame_bg, &[]);
        for tile in tiles {
            pass.set_bind_group(1, &tile.tile_bg, &[]);
            for cloud in &tile.points {
                pass.set_bind_group(3, &cloud.bind_group, &[]);
                pass.set_vertex_buffer(0, cloud.vertex_buf.slice(..));
                pass.draw(0..CORNERS, 0..cloud.count);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The uniform says what the law says: the pixels a metre spans at one
    /// metre from the field of view, and the cap.
    #[test]
    fn the_frame_uniform_states_the_law() {
        let frame = PointsFrame {
            picture_px: [800, 600],
            fovy_rad: std::f32::consts::FRAC_PI_2,
            size: PointSize::attenuated(16.0),
        };
        let u = frame.uniform();
        assert_eq!(&u[..2], &[800.0, 600.0]);
        // A 90° field: one metre at one metre spans half the picture's height.
        assert!((u[2] - 300.0).abs() < 1e-3, "{}", u[2]);
        assert_eq!(&u[3..6], &[16.0, 1.0, 1.0]);
        let pixels = PointsFrame {
            size: PointSize::Pixels(3.0),
            ..frame
        };
        assert_eq!(&pixels.uniform()[3..6], &[3.0, 0.0, 3.0]);
        assert!(!PointsFrame {
            picture_px: [0, 600],
            ..frame
        }
        .drawable());
    }

    /// A vertex is the 16 bytes the budget charges a point.
    #[test]
    fn a_point_is_the_bytes_the_budget_charges() {
        assert_eq!(
            std::mem::size_of::<PointVertex>() as u64,
            tuile_core::points::POINT_STRIDE
        );
        assert_eq!(uniform_bytes(), UNIFORM_ALIGNMENT);
    }
}
