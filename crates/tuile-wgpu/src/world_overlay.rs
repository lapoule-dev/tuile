// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A host's shapes, drawn in the world: depth-tested triangles in Earth
//! coordinates, through the frame's own camera.
//!
//! [`crate::OverlayRenderer`] draws 2-D triangles in pixel coordinates, for
//! on-screen controls. This draws `tuile_overlay::OverlayMesh`: a trail that
//! disappears behind a ridge, a frustum standing in the air, a HUD laid in
//! front of the eye. It is the same geometry a film draws, through the same
//! shared light (`tuile_overlay::gpu::LIGHT_WGSL`), so a host that has a
//! film's overlays sees them in the viewer as the film will make them.
//!
//! # The three depth modes, and why one of them needs a pass of its own
//!
//! [`OverlayDepth`] asks for three different things, and the viewer's single
//! depth attachment — shared with the ground, in the viewer's forward-Z
//! convention — can only answer two of them:
//!
//! * [`OverlayDepth::Terrain`]: the attachment's own test. The ground wrote
//!   its depth there, so `Less` is exactly "hidden where the ground is
//!   nearer".
//! * [`OverlayDepth::Always`]: `Always`, writing nothing. Over the ground
//!   whatever stands before it.
//! * [`OverlayDepth::OverlaysOnly`]: hidden by nearer *overlays* and never by
//!   the ground. The ground's depth is in the way of saying that, so these
//!   meshes are drawn in a **second pass, against a depth buffer of their
//!   own** — the same separation the film makes, where the overlays' depth
//!   attachment holds what opaque overlays wrote and nothing of the ground.
//!   It is what the HUD needs: its own plates stand before one another as
//!   their depths say, and no ridge reaches into it.
//!
//! Within a pass, opaque meshes go first — writing depth, so a mesh tested
//! against overlays is hidden where they are nearer — then translucent ones
//! in the order given, reading depth and writing none.
//!
//! # f64, and what is narrowed where
//!
//! A mesh's `origin_ecef` is f64 and so is the render origin. They are
//! subtracted in f64 and only the difference becomes f32, exactly as a tile's
//! vertices are: a position is then a few kilometres at most, and a
//! centimetre survives it. A mesh whose vertices are stored against the
//! Earth's centre has lost its centimetres before it ever arrives, which is
//! the host's to avoid and is said so in `OverlayMesh`.
//!
//! The origin a set was packed against is kept ([`WorldOverlayRenderer::origin`])
//! and the view is built relative to it, so a set left alone while the eye
//! moves stays where it was put in the world. The caller packs it again
//! ([`WorldOverlayRenderer::rebase`]) once the eye has gone far enough for
//! the f32 offsets to matter.
//!
//! # Shadows
//!
//! A mesh that casts ([`tuile_overlay::OverlayShadow`]) stands in the sun's
//! maps and shades the ground; one that receives, and has no normals, is
//! shaded by them ([`WorldOverlayRenderer::render_with_shadows`]). A shadow
//! asked for by projection is the film's alone.
//!
//! # Shapes that stand in the scene
//!
//! A mesh standing in the scene ([`OverlayDepth::Scene`]) is drawn by the ground's
//! own shader, under its sun, sky, night and air, and shaded by the sun's
//! maps ([`WorldOverlayRenderer::render_in_scene`]); an opaque one stands in
//! those maps and shades the ground ([`WorldOverlayRenderer::cast`]). Asked
//! for on a mesh the ground's depth does not test, it is lit by the camera's
//! light, as every other.

use crate::context::{GpuContext, DEPTH_FORMAT};
use glam::{DVec3, Mat4, Vec3};
use tuile_overlay::gpu::OverlayVertex;
use tuile_overlay::{OverlayBlend, OverlayDepth, OverlayMesh};
use wgpu::util::DeviceExt;

/// What the shader is told about the frame: the view, where the eye is, and
/// the camera's own axes for the light that goes with it.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct WorldOverlayView {
    /// World to clip, relative to the origin the meshes were packed against:
    /// [`WorldOverlayRenderer::origin`], which is not the eye once the eye
    /// has moved since the last upload.
    pub view_proj: [f32; 16],
    /// The camera's right, w unused.
    pub right: [f32; 4],
    /// The camera's up, w unused.
    pub up: [f32; 4],
    /// The eye, relative to that same origin, w unused: the light needs the
    /// direction to the eye, and a vertex is only eye-relative when the two
    /// origins coincide.
    pub eye: [f32; 4],
}

impl Default for WorldOverlayView {
    fn default() -> Self {
        Self {
            view_proj: Mat4::IDENTITY.to_cols_array(),
            right: [1.0, 0.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0, 0.0],
            eye: [0.0; 4],
        }
    }
}

impl WorldOverlayView {
    /// The view a camera gives, with the axes its light is built on, for an
    /// eye standing at the packing origin.
    pub fn new(view_proj: Mat4, right: Vec3, up: Vec3) -> Self {
        Self {
            view_proj: view_proj.to_cols_array(),
            right: [right.x, right.y, right.z, 0.0],
            up: [up.x, up.y, up.z, 0.0],
            eye: [0.0; 4],
        }
    }

    /// The same view for an eye at `eye` from the packing origin — the
    /// difference taken in f64 by the caller and only then narrowed.
    pub fn with_eye(mut self, eye: Vec3) -> Self {
        self.eye = [eye.x, eye.y, eye.z, 0.0];
        self
    }
}

/// What is wrong with a batch of meshes, if anything.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WorldOverlayError {
    #[error("{0}")]
    Mesh(&'static str),
}

/// One batch to draw: which pipeline, and which indices.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Batch {
    pass: Pass,
    blend: OverlayBlend,
    /// It receives the sun's shadows and is of its own flat colour: shaded
    /// by [`WorldOverlayRenderer::render_with_shadows`].
    shaded: bool,
    /// It stands in the sun's maps: opaque, and lit by the scene or asked to
    /// cast.
    casts: bool,
    /// Indices into the frame's one index buffer. They are absolute — each
    /// mesh's first vertex is added in when it is packed — because a base
    /// vertex on an indexed draw is something WebGL2 cannot do.
    indices: std::ops::Range<u32>,
}

/// Which depth a batch is tested against: the frame's, or the overlays' own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pass {
    /// Drawn in the frame's pass, against the ground's depth.
    InFrame(InFrame),
    /// Drawn in the frame's pass against the ground's depth, by the ground's
    /// own shader: [`OverlayDepth::Scene`].
    InScene,
    /// Drawn in a pass of its own, against a depth buffer of its own.
    OverlaysOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum InFrame {
    /// Hidden where the ground, or a nearer opaque overlay, is.
    Terrain,
    /// Never hidden.
    Always,
}

/// The vertices and triangles of one frame's overlays, rebased and packed.
///
/// Built before anything is recorded, so a faulty mesh is refused with
/// nothing drawn rather than half a frame committed.
#[derive(Debug, Default)]
struct Packed {
    vertices: Vec<OverlayVertex>,
    indices: Vec<u32>,
    batches: Vec<Batch>,
}

impl Packed {
    /// `origin` is the render origin the tiles were prepared against: the
    /// same f64 point the view matrix is relative to.
    fn of(
        meshes: &[OverlayMesh],
        origin: DVec3,
        eye: Option<tuile_overlay::Eye>,
    ) -> Result<Self, WorldOverlayError> {
        let mut packed = Self::default();
        for mesh in meshes {
            if let Some(fault) = mesh.fault() {
                return Err(WorldOverlayError::Mesh(fault));
            }
            if mesh.indices.is_empty() || !mesh.eyes.shows(eye) {
                continue;
            }
            // f64 all the way to here: the origin meets the render origin,
            // and only their difference is narrowed.
            let from_origin = DVec3::from_array(mesh.origin_ecef) - origin;
            let too_many = || WorldOverlayError::Mesh("a frame's overlays have too many vertices");
            let base = u32::try_from(packed.vertices.len()).map_err(|_| too_many())?;
            // Every index of the mesh is below its vertex count (`fault` saw
            // to it), so this one bound covers every index offset below.
            u32::try_from(packed.vertices.len() + mesh.positions.len()).map_err(|_| too_many())?;
            let flags = tuile_overlay::gpu::flags(mesh);
            let lit = !mesh.normals.is_empty();
            packed
                .vertices
                .extend(
                    mesh.positions
                        .iter()
                        .zip(&mesh.colors)
                        .enumerate()
                        .map(|(i, (p, c))| OverlayVertex {
                            position: (from_origin
                                + DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2])))
                            .as_vec3()
                            .to_array(),
                            color: *c,
                            normal: if lit { mesh.normals[i] } else { [0.0; 3] },
                            flags,
                            // The viewer draws no map of the sun.
                            sunk: 0.0,
                        }),
                );
            let first = packed.indices.len() as u32;
            packed
                .indices
                .extend(mesh.indices.iter().map(|&i| base + i));
            packed.batches.push(Batch {
                pass: match mesh.depth {
                    OverlayDepth::Scene => Pass::InScene,
                    OverlayDepth::Terrain => Pass::InFrame(InFrame::Terrain),
                    OverlayDepth::Always => Pass::InFrame(InFrame::Always),
                    OverlayDepth::OverlaysOnly => Pass::OverlaysOnly,
                },
                blend: mesh.blend,
                shaded: mesh.shadow.receives()
                    && !lit
                    && matches!(mesh.depth, OverlayDepth::Terrain | OverlayDepth::Always),
                casts: mesh.blend == OverlayBlend::Opaque
                    && (mesh.depth == OverlayDepth::Scene || mesh.shadow.casts()),
                indices: first..packed.indices.len() as u32,
            });
        }
        // Opaque first — it writes the depth a translucent mesh is tested
        // against — then each kind in the order the host gave. A stable sort,
        // so "the order given" survives it.
        packed
            .batches
            .sort_by_key(|b| (b.blend == OverlayBlend::Translucent, b.pass));
        Ok(packed)
    }
}

/// A buffer only ever made larger: overlays change every frame and their
/// size hardly does.
#[derive(Default)]
struct Growing(Option<wgpu::Buffer>);

impl Growing {
    fn holding(
        &mut self,
        gpu: &GpuContext,
        label: &'static str,
        usage: wgpu::BufferUsages,
        bytes: &[u8],
    ) -> &wgpu::Buffer {
        let buffer = match self.0.take() {
            Some(buffer) if buffer.size() >= bytes.len() as u64 => buffer,
            _ => gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (bytes.len() as u64).next_power_of_two().max(4096),
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        };
        gpu.queue.write_buffer(&buffer, 0, bytes);
        self.0.insert(buffer)
    }
}

/// Where the picture sits inside the frame it is drawn into, in device
/// pixels from the top-left.
///
/// The whole frame unless the camera is held to a fixed shape, and then the
/// largest rectangle of that shape, centred — the bars around it belong to
/// no pass. The viewer builds one from its own letterbox; a host drawing
/// into a frame it owns outright passes [`Picture::whole`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// The whole of a frame of `size`: no bars, nothing cropped.
    pub fn whole(size: (u32, u32)) -> Self {
        Self {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        }
    }
}

/// Where a pass of its own draws: the frame's colour attachment, the
/// view it resolves to when multisampled, the attachment's size and where
/// the picture sits in it.
struct Target<'a> {
    colour: &'a wgpu::TextureView,
    resolve: Option<&'a wgpu::TextureView>,
    size: (u32, u32),
    picture: Picture,
}

/// Draws `tuile_overlay::OverlayMesh` in the world, through the frame's
/// camera.
///
/// Vertex and fragment stages only: no storage buffer, no compute, so it runs
/// on the WebGL2 path (`crate::webgl2`).
pub struct WorldOverlayRenderer {
    /// By [`Pass`] and [`OverlayBlend`], since a pipeline is the only place a
    /// depth test and a blend can be stated.
    terrain: [wgpu::RenderPipeline; 2],
    always: [wgpu::RenderPipeline; 2],
    overlays_only: [wgpu::RenderPipeline; 2],
    view_buf: wgpu::Buffer,
    view_bg: wgpu::BindGroup,
    vertices: Growing,
    indices: Growing,
    /// This frame's batches, and how much of each buffer holds them.
    packed: Packed,
    /// The meshes last accepted, kept so they can be packed again against a
    /// new origin without the host handing them over again.
    accepted: Vec<OverlayMesh>,
    /// The f64 point `packed` is relative to.
    origin: DVec3,
    /// Which eye `packed` was built for.
    eye: Option<tuile_overlay::Eye>,
    /// The overlays' own depth, for [`OverlayDepth::OverlaysOnly`]. Made when
    /// first needed, and remade when the frame changes size.
    own_depth: Option<(wgpu::TextureView, (u32, u32))>,
}

/// The layout of the shapes' view, group 0 of their own shader and group 1
/// of the ground's.
pub(crate) fn shape_layout(gpu: &GpuContext) -> wgpu::BindGroupLayout {
    gpu.device
        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tuile world overlay"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        })
}

/// How a pipeline that draws shapes reads [`OverlayVertex`].
pub(crate) const SHAPE_ATTRIBUTES: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4, 2 => Float32x3, 3 => Uint32];

/// The vertices of a shape, as every pipeline that draws one takes them.
pub(crate) fn shape_vertices() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<OverlayVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &SHAPE_ATTRIBUTES,
    }
}

impl WorldOverlayRenderer {
    /// `target_format` is the colour format of the pass this draws into.
    ///
    /// The frame's pass carries [`crate::DEPTH_FORMAT`] with a stencil, which
    /// a pipeline has to declare even when it leaves it alone: wgpu rejects
    /// the draw outright otherwise.
    pub fn new(gpu: &GpuContext, target_format: wgpu::TextureFormat) -> Self {
        // The shared light, then this crate's own stages. One string, because
        // a renderer concatenates the text rather than importing a module —
        // see `tuile_overlay::gpu::LIGHT_WGSL`.
        let source = [
            tuile_overlay::gpu::LIGHT_WGSL,
            include_str!("world_overlay.wgsl"),
        ]
        .concat();
        let shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("tuile world overlay"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let bgl = shape_layout(gpu);
        let layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("tuile world overlay"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
        let buffers = [Some(shape_vertices())];
        let pipeline = |label: &str, compare, write: bool, blend: OverlayBlend| {
            gpu.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &buffers,
                    },
                    primitive: wgpu::PrimitiveState {
                        // A ribbon is seen from both sides, and a host's
                        // triangles are not consistently wound: `OverlayMesh`
                        // says either winding.
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: DEPTH_FORMAT,
                        depth_write_enabled: Some(write),
                        depth_compare: Some(compare),
                        // The ground's mark is nothing to an overlay: it is
                        // not ground competing for a pixel of it.
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState {
                        count: crate::context::SAMPLES,
                        ..Default::default()
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: target_format,
                            // Colours arrive premultiplied: `OverlayMesh`
                            // says so, and the film blends them the same way.
                            blend: Some(match blend {
                                OverlayBlend::Opaque => wgpu::BlendState::REPLACE,
                                OverlayBlend::Translucent => {
                                    wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
                                }
                            }),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
        };
        // Opaque writes the depth translucent is tested against; translucent
        // reads it and writes none, so it hides nothing behind it.
        let pair = |label: &str, compare| {
            [
                pipeline(label, compare, true, OverlayBlend::Opaque),
                pipeline(label, compare, false, OverlayBlend::Translucent),
            ]
        };
        let view_buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile world overlay view"),
                contents: bytemuck::bytes_of(&WorldOverlayView::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
        let view_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tuile world overlay view"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: view_buf.as_entire_binding(),
            }],
        });
        Self {
            // Forward-Z, as the whole interactive path is: nearer is less.
            terrain: pair("tuile world overlay (terrain)", wgpu::CompareFunction::Less),
            always: pair(
                "tuile world overlay (always)",
                wgpu::CompareFunction::Always,
            ),
            // Its own depth buffer, cleared to the far plane each frame, so
            // the test is against overlays and nothing else.
            overlays_only: pair(
                "tuile world overlay (overlays only)",
                wgpu::CompareFunction::Less,
            ),
            view_buf,
            view_bg,
            vertices: Growing::default(),
            indices: Growing::default(),
            packed: Packed::default(),
            accepted: Vec::new(),
            origin: DVec3::ZERO,
            eye: None,
            own_depth: None,
        }
    }

    /// The view this frame's overlays are drawn through. Its `view_proj` must
    /// be relative to [`Self::origin`], the point the meshes were packed
    /// against, and its `eye` the eye's offset from it.
    pub fn set_view(&self, queue: &wgpu::Queue, view: &WorldOverlayView) {
        queue.write_buffer(&self.view_buf, 0, bytemuck::bytes_of(view));
    }

    /// The meshes to draw, rebased onto `origin` and uploaded.
    ///
    /// Everything that can fail does here, before anything is recorded: a
    /// faulty mesh leaves the frame holding **what it held before**, which is
    /// the previous overlays and never nothing.
    ///
    /// `eye` is which eye of a stereo pair is being drawn, `None` for one eye.
    pub fn set_meshes(
        &mut self,
        gpu: &GpuContext,
        meshes: &[OverlayMesh],
        origin: DVec3,
        eye: Option<tuile_overlay::Eye>,
    ) -> Result<(), WorldOverlayError> {
        let packed = Packed::of(meshes, origin, eye)?;
        self.upload(gpu, packed);
        self.accepted = meshes.to_vec();
        self.origin = origin;
        self.eye = eye;
        Ok(())
    }

    /// The f64 point the meshes on the GPU were packed against. A view drawn
    /// through them is relative to it, wherever the eye has gone since.
    pub fn origin(&self) -> DVec3 {
        self.origin
    }

    /// Packs the meshes last accepted again, against `origin`.
    ///
    /// For an eye that has travelled away from [`Self::origin`]: the meshes
    /// are still drawn right through a view relative to the old origin, but
    /// their f32 offsets grow with the distance and so does their error. The
    /// meshes were sound when accepted, so this cannot refuse them; the set on
    /// screen is replaced in place, never cleared first.
    pub fn rebase(&mut self, gpu: &GpuContext, origin: DVec3) {
        if let Ok(packed) = Packed::of(&self.accepted, origin, self.eye) {
            self.upload(gpu, packed);
            self.origin = origin;
        }
    }

    /// The new set written over the buffers the old one is in, and only then
    /// made the one drawn: there is no frame with neither.
    fn upload(&mut self, gpu: &GpuContext, packed: Packed) {
        if !packed.batches.is_empty() {
            self.vertices.holding(
                gpu,
                "tuile world overlay vertices",
                wgpu::BufferUsages::VERTEX,
                bytemuck::cast_slice(&packed.vertices),
            );
            self.indices.holding(
                gpu,
                "tuile world overlay indices",
                wgpu::BufferUsages::INDEX,
                bytemuck::cast_slice(&packed.indices),
            );
        }
        self.packed = packed;
    }

    /// Whether this frame has anything to draw at all.
    pub fn is_empty(&self) -> bool {
        self.packed.batches.is_empty()
    }

    /// Whether any mesh asked for [`OverlayDepth::OverlaysOnly`], and so
    /// whether [`Self::render_overlays_only`] has a pass to run.
    pub fn needs_own_depth(&self) -> bool {
        self.packed
            .batches
            .iter()
            .any(|b| b.pass == Pass::OverlaysOnly)
    }

    /// Whether any mesh is never hidden ([`OverlayDepth::Always`]): what
    /// [`Self::render_terrain_only`] leaves for [`Self::render_after_mist`].
    pub fn has_always(&self) -> bool {
        self.packed
            .batches
            .iter()
            .any(|b| b.pass == Pass::InFrame(InFrame::Always))
    }

    /// Draws the meshes hidden by the ground alone ([`OverlayDepth::Terrain`]),
    /// inside the frame's pass: what a mist drawn after the frame's pass
    /// may veil. The never-hidden ones ([`OverlayDepth::Always`]) wait for
    /// [`Self::render_after_mist`], so a HUD stands in front of the mist.
    pub fn render_terrain_only(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw(pass, |b| b.pass == Pass::InFrame(InFrame::Terrain));
    }

    /// Draws what [`Self::render_terrain_only`] left — the never-hidden
    /// meshes — and, when `overlays_only`, those tested against overlays
    /// alone, in the pass of their own ([`Self::render_overlays_only`] with
    /// the never-hidden ones in it): after the mist, over it. A snapshot
    /// without the HUD passes `false`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_after_mist(
        &mut self,
        gpu: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        colour: &wgpu::TextureView,
        resolve: Option<&wgpu::TextureView>,
        size: (u32, u32),
        picture: Picture,
        overlays_only: bool,
    ) {
        if !(overlays_only && self.needs_own_depth()) && !self.has_always() {
            return;
        }
        let target = Target {
            colour,
            resolve,
            size,
            picture,
        };
        self.own_pass(gpu, encoder, target, |b| {
            (overlays_only && b.pass == Pass::OverlaysOnly)
                || b.pass == Pass::InFrame(InFrame::Always)
        });
    }

    /// Draws every mesh tested against the frame's own depth — the ground's:
    /// [`OverlayDepth::Terrain`] and [`OverlayDepth::Always`].
    ///
    /// Call it inside the frame's pass, after the ground. What asked for
    /// [`OverlayDepth::OverlaysOnly`] is not drawn here: see
    /// [`Self::render_overlays_only`].
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw(pass, |b| matches!(b.pass, Pass::InFrame(_)));
    }

    /// Draws every mesh tested against overlays alone, in a pass of its own.
    ///
    /// `colour` is the frame's **own** colour attachment — the multisampled
    /// one, with the `resolve` target it resolves into — loaded rather than
    /// cleared: these shapes are laid over the picture the frame's pass left.
    /// Every attachment of a pass must share its sample count, and these
    /// pipelines are built for [`crate::SAMPLES`], so a single-sample view
    /// here is rejected by wgpu outright.
    ///
    /// The depth is this renderer's, cleared to the far plane, so the ground
    /// is nothing to these shapes.
    ///
    /// `picture` is where the picture sits in that attachment — the whole of
    /// it unless the frame is letterboxed to a fixed shape. The pass is held
    /// to it exactly as the frame's own pass is, because these shapes are
    /// laid out in fractions of the *picture*: a HUD band at 0.9 of the
    /// height is 0.9 of the film, not 0.9 of a window that happens to be
    /// taller. Given the whole frame instead, a badge stretches to the
    /// window's shape and a band meant for the foot of the picture lands in
    /// the bar below it.
    ///
    /// Nothing happens when no mesh asked for it, and resizing the frame is
    /// simply calling it at the new size.
    pub fn render_overlays_only(
        &mut self,
        gpu: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        colour: &wgpu::TextureView,
        resolve: Option<&wgpu::TextureView>,
        size: (u32, u32),
        picture: Picture,
    ) {
        if !self.needs_own_depth() {
            return;
        }
        let target = Target {
            colour,
            resolve,
            size,
            picture,
        };
        self.own_pass(gpu, encoder, target, |b| b.pass == Pass::OverlaysOnly);
    }

    /// The pass with a depth of its own, cleared to the far plane, drawing
    /// the batches `wanted` into `target`.
    fn own_pass(
        &mut self,
        gpu: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        target: Target<'_>,
        wanted: impl Fn(&Batch) -> bool,
    ) {
        let Target {
            colour,
            resolve,
            size,
            picture,
        } = target;
        let size = (size.0.max(1), size.1.max(1));
        let depth = match &self.own_depth {
            Some((view, had)) if *had == size => view,
            _ => {
                let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("tuile world overlay depth"),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: crate::context::SAMPLES,
                    dimension: wgpu::TextureDimension::D2,
                    format: DEPTH_FORMAT,
                    // Cleared and discarded by this one pass: transient, as
                    // the frame's own depth is (see `crate::targets`).
                    usage: if cfg!(target_arch = "wasm32") {
                        wgpu::TextureUsages::RENDER_ATTACHMENT
                    } else {
                        wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TRANSIENT_ATTACHMENT
                    },
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                &self.own_depth.insert((view, size)).0
            }
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("tuile world overlay (overlays only)"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: colour,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    // The picture is already there. Clearing it here would be
                    // the whole frame gone.
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    // Forward-Z: the far plane, so every overlay is nearer
                    // than nothing and the ground has no say.
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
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
        if picture.width != 0 && picture.height != 0 {
            pass.set_viewport(
                picture.x as f32,
                picture.y as f32,
                picture.width as f32,
                picture.height as f32,
                0.0,
                1.0,
            );
            pass.set_scissor_rect(picture.x, picture.y, picture.width, picture.height);
        }
        self.draw(&mut pass, wanted);
    }

    /// Whether any mesh is lit by the scene ([`OverlayDepth::Scene`]).
    pub fn has_in_scene(&self) -> bool {
        self.packed.batches.iter().any(|b| b.pass == Pass::InScene)
    }

    /// Draws the meshes lit by the scene, inside the frame's pass and after
    /// the ground, through `ground`: the renderer that drew it, with the
    /// view, the air and the sun's maps it was given for this frame.
    pub fn render_in_scene(&self, ground: &crate::TileRenderer, pass: &mut wgpu::RenderPass<'_>) {
        if !self.has_in_scene() {
            return;
        }
        for blend in [OverlayBlend::Opaque, OverlayBlend::Translucent] {
            ground.begin_shapes(pass, blend == OverlayBlend::Translucent, &self.view_bg);
            self.draw_unbound(pass, |b| b.pass == Pass::InScene && b.blend == blend);
        }
    }

    /// Whether any mesh stands in the sun's maps ([`Self::cast`]).
    pub fn has_casters(&self) -> bool {
        self.packed.batches.iter().any(|b| b.casts)
    }

    /// Draws every mesh tested against the frame's own depth, as
    /// [`Self::render`] does, those that receive shadows shaded by the sun's
    /// maps of `ground` (see [`Self::render_in_scene`]). With a `mist` to
    /// come, the never-hidden ones wait for [`Self::render_after_mist`],
    /// which has no map to shade them by.
    pub fn render_with_shadows(
        &self,
        ground: &crate::TileRenderer,
        pass: &mut wgpu::RenderPass<'_>,
        mist: bool,
    ) {
        for depth in [InFrame::Terrain, InFrame::Always] {
            let always = depth == InFrame::Always;
            if always && mist {
                break;
            }
            for blend in [OverlayBlend::Opaque, OverlayBlend::Translucent] {
                let shaded =
                    |b: &Batch| b.shaded && b.pass == Pass::InFrame(depth) && b.blend == blend;
                if self.packed.batches.iter().any(shaded) {
                    let translucent = blend == OverlayBlend::Translucent;
                    ground.begin_shaded(pass, always, translucent, &self.view_bg);
                    self.draw_unbound(pass, shaded);
                }
            }
            self.draw(pass, |b| !b.shaded && b.pass == Pass::InFrame(depth));
        }
    }

    /// Draws the meshes that cast into one of the sun's maps: `pass` has the pipeline and the map's view bound, and group 1 is
    /// theirs.
    pub(crate) fn cast(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(1, &self.view_bg, &[]);
        self.draw_unbound(pass, |b| b.casts);
    }

    /// The batches `wanted`, with whatever pipeline and groups are bound.
    fn draw_unbound(&self, pass: &mut wgpu::RenderPass<'_>, wanted: impl Fn(&Batch) -> bool) {
        let (Some(vertices), Some(indices)) = (&self.vertices.0, &self.indices.0) else {
            return;
        };
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        for batch in &self.packed.batches {
            if wanted(batch) {
                pass.draw_indexed(batch.indices.clone(), 0, 0..1);
            }
        }
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, wanted: impl Fn(&Batch) -> bool) {
        let (Some(vertices), Some(indices)) = (&self.vertices.0, &self.indices.0) else {
            return;
        };
        let mut set = None;
        pass.set_bind_group(0, &self.view_bg, &[]);
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        for batch in &self.packed.batches {
            if !wanted(batch) {
                continue;
            }
            let pipelines = match batch.pass {
                // The ground's shader draws them: `render_in_scene`.
                Pass::InScene => continue,
                Pass::InFrame(InFrame::Terrain) => &self.terrain,
                Pass::InFrame(InFrame::Always) => &self.always,
                Pass::OverlaysOnly => &self.overlays_only,
            };
            let which = (batch.pass, batch.blend);
            if set != Some(which) {
                pass.set_pipeline(
                    &pipelines[usize::from(batch.blend == OverlayBlend::Translucent)],
                );
                set = Some(which);
            }
            pass.draw_indexed(batch.indices.clone(), 0, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_overlay::{OverlayEyes, OverlayShadow};

    fn triangle(origin: [f64; 3], depth: OverlayDepth, blend: OverlayBlend) -> OverlayMesh {
        OverlayMesh {
            origin_ecef: origin,
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            colors: vec![[1.0, 0.0, 0.0, 1.0]; 3],
            normals: Vec::new(),
            indices: vec![0, 1, 2],
            depth,
            blend,
            eyes: OverlayEyes::Both,
            shadow: OverlayShadow::None,
        }
    }

    #[test]
    fn a_meshs_vertices_are_rebased_in_f64_before_they_are_narrowed() {
        // A point 20 cm from a mesh origin, with the origin on the far side
        // of the planet from the render origin: narrowing the absolute
        // position first would lose the 20 cm entirely — an f32 holds about
        // half a metre of resolution at 6378 km.
        let far = [6_378_137.0, 0.0, 0.0];
        let mut mesh = triangle(far, OverlayDepth::Terrain, OverlayBlend::Opaque);
        mesh.positions[1] = [0.2, 0.0, 0.0];
        let origin = DVec3::new(6_378_137.0 - 1_000.0, 0.0, 0.0);
        let packed = Packed::of(&[mesh], origin, None).expect("a sound mesh");
        let x = packed.vertices[1].position[0];
        assert!(
            (f64::from(x) - 1_000.2).abs() < 1e-3,
            "rebased to {x}, which is not 1000.2 m from the render origin"
        );
        // And the 20 cm is still there, distinct from the vertex at 1000 m.
        let zero = packed.vertices[0].position[0];
        assert!(
            (f64::from(x - zero) - 0.2).abs() < 1e-3,
            "the 20 cm between two vertices did not survive: {} m",
            x - zero
        );
    }

    #[test]
    fn indices_are_absolute_so_no_draw_needs_a_base_vertex() {
        // WebGL2 has no base vertex on an indexed draw: the second mesh's
        // indices have to point past the first mesh's vertices themselves.
        let meshes = [
            triangle([0.0; 3], OverlayDepth::Always, OverlayBlend::Opaque),
            triangle([0.0; 3], OverlayDepth::Always, OverlayBlend::Opaque),
        ];
        let packed = Packed::of(&meshes, DVec3::ZERO, None).expect("sound meshes");
        assert_eq!(packed.indices, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn opaque_is_drawn_before_translucent_whatever_order_it_arrives_in() {
        let meshes = [
            triangle([0.0; 3], OverlayDepth::Terrain, OverlayBlend::Translucent),
            triangle([0.0; 3], OverlayDepth::Terrain, OverlayBlend::Opaque),
        ];
        let packed = Packed::of(&meshes, DVec3::ZERO, None).expect("sound meshes");
        assert_eq!(packed.batches[0].blend, OverlayBlend::Opaque);
        assert_eq!(packed.batches[1].blend, OverlayBlend::Translucent);
    }

    #[test]
    fn the_order_a_host_gave_survives_within_one_blend() {
        // Two translucent meshes: the second is laid over the first, which is
        // what `OverlayMesh` promises, so the sort has to be stable.
        let mut first = triangle([0.0; 3], OverlayDepth::Always, OverlayBlend::Translucent);
        first.colors = vec![[1.0, 0.0, 0.0, 1.0]; 3];
        let mut second = triangle([0.0; 3], OverlayDepth::Always, OverlayBlend::Translucent);
        second.colors = vec![[0.0, 1.0, 0.0, 1.0]; 3];
        let packed = Packed::of(&[first, second], DVec3::ZERO, None).expect("sound meshes");
        let first_vertex =
            |b: &Batch| &packed.vertices[packed.indices[b.indices.start as usize] as usize];
        assert_eq!(first_vertex(&packed.batches[0]).color[0], 1.0);
        assert_eq!(first_vertex(&packed.batches[1]).color[1], 1.0);
    }

    #[test]
    fn each_depth_mode_reaches_the_pass_it_needs() {
        let meshes = [
            triangle([0.0; 3], OverlayDepth::Terrain, OverlayBlend::Opaque),
            triangle([0.0; 3], OverlayDepth::Always, OverlayBlend::Opaque),
            triangle([0.0; 3], OverlayDepth::OverlaysOnly, OverlayBlend::Opaque),
        ];
        let packed = Packed::of(&meshes, DVec3::ZERO, None).expect("sound meshes");
        let passes: Vec<Pass> = packed.batches.iter().map(|b| b.pass).collect();
        assert!(passes.contains(&Pass::InFrame(InFrame::Terrain)));
        assert!(passes.contains(&Pass::InFrame(InFrame::Always)));
        assert!(passes.contains(&Pass::OverlaysOnly));
        // And an overlays-only mesh is the only thing that costs a pass.
        let hud = Packed::of(&meshes[2..], DVec3::ZERO, None).expect("a sound mesh");
        assert_eq!(hud.batches.len(), 1);
        let ground = Packed::of(&meshes[..2], DVec3::ZERO, None).expect("sound meshes");
        assert!(ground.batches.iter().all(|b| b.pass != Pass::OverlaysOnly));
    }

    #[test]
    fn terrain_is_the_only_mode_tested_against_the_ground() {
        for (depth, behind) in [
            (OverlayDepth::Terrain, true),
            (OverlayDepth::Always, false),
            (OverlayDepth::OverlaysOnly, false),
        ] {
            let packed = Packed::of(
                &[triangle([0.0; 3], depth, OverlayBlend::Opaque)],
                DVec3::ZERO,
                None,
            )
            .expect("a sound mesh");
            let flags = packed.vertices[0].flags;
            assert_eq!(
                flags & tuile_overlay::gpu::BEHIND_GROUND != 0,
                behind,
                "{depth:?}"
            );
        }
    }

    #[test]
    fn a_faulty_mesh_is_refused_with_nothing_packed() {
        let mut mesh = triangle([0.0; 3], OverlayDepth::Terrain, OverlayBlend::Opaque);
        mesh.indices = vec![0, 1, 9];
        let fault = Packed::of(&[mesh], DVec3::ZERO, None).expect_err("an index past the vertices");
        assert!(matches!(fault, WorldOverlayError::Mesh(_)));
    }

    #[test]
    fn a_mesh_for_the_other_eye_is_not_drawn() {
        let mut mesh = triangle([0.0; 3], OverlayDepth::Terrain, OverlayBlend::Opaque);
        mesh.eyes = OverlayEyes::Left;
        let right = Packed::of(
            &[mesh.clone()],
            DVec3::ZERO,
            Some(tuile_overlay::Eye::Right),
        )
        .expect("a sound mesh");
        assert!(right.batches.is_empty());
        let left = Packed::of(&[mesh.clone()], DVec3::ZERO, Some(tuile_overlay::Eye::Left))
            .expect("a sound mesh");
        assert_eq!(left.batches.len(), 1);
        // A viewer of one eye draws every mesh, whatever it says.
        let one = Packed::of(&[mesh], DVec3::ZERO, None).expect("a sound mesh");
        assert_eq!(one.batches.len(), 1);
    }

    #[test]
    fn what_asks_for_shadows_casts_and_is_shaded() {
        let batch = |shadow, depth, blend| {
            let mut mesh = triangle([0.0; 3], depth, blend);
            mesh.shadow = shadow;
            let packed = Packed::of(&[mesh], DVec3::ZERO, None).expect("a sound mesh");
            (packed.batches[0].casts, packed.batches[0].shaded)
        };
        let (opaque, clear) = (OverlayBlend::Opaque, OverlayBlend::Translucent);
        let both = OverlayShadow::CastAndReceive;
        assert_eq!(batch(both, OverlayDepth::Always, opaque), (true, true));
        assert_eq!(batch(both, OverlayDepth::Terrain, clear), (false, true));
        // Beside the scene, over it: nothing there is in the sun.
        assert_eq!(
            batch(OverlayShadow::Receive, OverlayDepth::OverlaysOnly, opaque),
            (false, false)
        );
        assert_eq!(
            batch(OverlayShadow::None, OverlayDepth::Always, opaque),
            (false, false)
        );
        assert_eq!(
            batch(OverlayShadow::None, OverlayDepth::Scene, opaque),
            (true, false)
        );
    }

    #[test]
    fn an_empty_batch_leaves_the_buffers_alone() {
        let packed = Packed::of(&[], DVec3::ZERO, None).expect("nothing is sound");
        assert!(packed.batches.is_empty());
        assert!(packed.vertices.is_empty());
    }

    #[test]
    fn a_meshs_normals_are_dropped_when_it_has_none() {
        let flat = triangle([0.0; 3], OverlayDepth::Always, OverlayBlend::Opaque);
        let packed = Packed::of(&[flat], DVec3::ZERO, None).expect("a sound mesh");
        assert!(packed.vertices.iter().all(|v| v.normal == [0.0; 3]));
        assert!(packed
            .vertices
            .iter()
            .all(|v| v.flags & tuile_overlay::gpu::LIT == 0));
    }

    #[test]
    fn the_view_is_what_the_camera_gave() {
        let view = WorldOverlayView::new(Mat4::IDENTITY, Vec3::X, Vec3::Y);
        assert_eq!(view.right, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(view.up, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(view.view_proj, Mat4::IDENTITY.to_cols_array());
    }
}
