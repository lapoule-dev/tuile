// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The tile render pipeline. The host owns the surface, the event loop and
//! the render pass; this type owns the pipelines and the view uniform.

use crate::context::{GpuContext, SunMaps};
use crate::ground_paint::{GroundPaint, GroundPaintUniform, PaintRefusal, PaintSheets};
use crate::host::TargetLayout;
use crate::paint_sheets::{Laying, PaintTexture};
use crate::prepare::{PreparedTile, Vertex};
use glam::Mat4;
use tuile_atmosphere::AerialPerspective;
use tuile_core::raster::Pictures;
use tuile_core::sun_map::{SunView, SUN_MAPS};
use wgpu::util::DeviceExt;

/// Per-frame view data. `view_proj` must be relative to the same render
/// origin the tiles were prepared with.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ViewUniform {
    pub view_proj: [f32; 16],
    /// Direction the light travels, normalized (xyz); w = the sine of the
    /// twilight's depth when the ground's own day and night are stated, 0
    /// otherwise ([`ViewUniform::with_day_night`]).
    pub sun_dir: [f32; 4],
    /// x = ambient term, or the brightness by night when the ground's own day
    /// and night are stated; y = the diagnostic view (0 the real picture); z
    /// = the tiles' outlines over the real picture when 1 (the levels written
    /// on the tiles are read against them); w = the brightness by day when
    /// they are stated, unused otherwise.
    ///
    /// Without a day and night stated, the ground's light is the ambient term
    /// and the sun's height over the facet. The physical atmosphere, when set
    /// ([`TileRenderer::set_sky`]), lights the ground instead of either.
    pub params: [f32; 4],
    /// The air between the eye and the ground. Off by default — a scene that is
    /// not a planet has no air in it, and the model is
    /// [`tuile_atmosphere`]'s rather than this crate's so that a second backend
    /// cannot quietly disagree about the colour of air.
    pub atmosphere: AerialPerspective,
}

impl Default for ViewUniform {
    fn default() -> Self {
        Self {
            view_proj: Mat4::IDENTITY.to_cols_array(),
            sun_dir: [0.0, 0.0, -1.0, 0.0],
            params: [0.25, 0.0, 0.0, 0.0],
            atmosphere: AerialPerspective::default(),
        }
    }
}

/// The view as the ground's shader reads it: the host's, then what the
/// renderer was told once ([`TileRenderer::set_steep_faces`]).
#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct GroundUniform {
    view: ViewUniform,
    /// [`crate::SteepFaces::uniform`]; zeroes read every photograph as it is.
    steep: [[f32; 4]; 2],
}

/// The ground's own day and night, for a ground drawn without a physical
/// atmosphere: one brightness by day, one by night, and a twilight between
/// them, read on the sun's elevation over the local vertical.
///
/// With `e` the sine of the sun's elevation over the local horizon and `t`
/// the sine of [`DayNight::twilight`], the ground's colour is multiplied by
/// `night + (day - night) * s((e + t) / t)`, where `s(u) = 3u² - 2u³` on
/// `u` clamped to 0..1: the night's brightness once the sun is the
/// twilight's depth under the horizon, the day's from the horizon up, and
/// in between a curve continuous with a continuous slope, rising with the
/// sun — no step anywhere. The local vertical is the planet's under the eye
/// ([`AerialPerspective::earth`], as the air reads it), never a facet's: a
/// slope turned from a high sun is in the day.
///
/// The physical atmosphere is the reference: where one is set
/// ([`TileRenderer::set_sky`]), its own sunset and twilight light the
/// ground, and this changes nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayNight {
    /// The factor the ground's colour is shown at by day; may be above 1.
    pub day: f32,
    /// The factor by night; may be above 1.
    pub night: f32,
    /// The twilight's depth, radians: how far under the local horizon the
    /// sun goes between the day's brightness and the night's. Above 0, or
    /// no day and night are stated.
    pub twilight: f32,
}

impl DayNight {
    /// Civil twilight, the sun 6° under the horizon: the twilight's depth
    /// by default.
    pub const CIVIL_TWILIGHT: f32 = 6.0 * std::f32::consts::PI / 180.0;

    /// A day and a night of these brightnesses, over a civil twilight.
    pub fn new(day: f32, night: f32) -> Self {
        Self {
            day,
            night,
            twilight: Self::CIVIL_TWILIGHT,
        }
    }
}

impl ViewUniform {
    /// This view with the ground's own day and night stated, or not stated
    /// (`None`: the ambient term and the sun's height over the facet, as
    /// before). A twilight that is not above 0 states none. Per frame, as
    /// the whole view is.
    pub fn with_day_night(mut self, day_night: Option<DayNight>) -> Self {
        match day_night {
            Some(d) if d.twilight > 0.0 => {
                self.params[0] = d.night;
                self.params[3] = d.day;
                self.sun_dir[3] = d.twilight.min(std::f32::consts::FRAC_PI_2).sin();
            }
            _ => {
                self.params[3] = 0.0;
                self.sun_dir[3] = 0.0;
            }
        }
        self
    }
}

/// Debug line vertex (bounding volumes).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineVertex {
    pub position: [f32; 3],
    pub color: [f32; 3],
}

/// The mark a surface stamps to claim the ground it owns.
///
/// One value, set on every pass that touches the stencil. It must be set: the
/// default reference is 0, so an unset pass would stamp 0 and the fallback's
/// `NotEqual` test would then be false everywhere — the fallback would draw
/// nothing at all, which is a hole, which is black ground.
const OWNED: u32 = 1;

/// The mark a surface that **replaces** the ground stamps, besides
/// [`OWNED`]: a 3D Tiles mesh of the whole surface — buildings, trees and
/// the ground under them — drawn over a globe.
///
/// Two surfaces of the same ground from two sources never agree to the
/// centimetre, so a depth test between them is a coin toss per pixel: the
/// z-fighting this mark exists to make impossible. The replacing surface is
/// drawn first and stamps it; the globe's own surfaces draw only where it is
/// absent, whatever their depth. Where the replacing surface has nothing —
/// not loaded yet, or not covering — the globe is drawn exactly as without
/// it, so the ground is never bare.
const REPLACED: u32 = 2;

/// The mark a surface stamps instead, where the ground is cut along its
/// footprint ([`TileRenderer::set_ground_cut`]). None of the ground is left
/// under it to fight, so depth decides between them as between any two
/// things — and it must: [`REPLACED`] gives the surface its pixels whatever
/// stands in front, and a cliff's overhangs were seen through the snow
/// slope before it. The mark only keeps the surface's stand-ins out of it.
const SURFACE: u32 = 4;
/// The sun's map's depth: 32 bits, as the film's, for a map that spans
/// kilometres.
const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// The pipelines the ground is drawn with: one set a shader module.
struct Ground {
    pipeline: wgpu::RenderPipeline,
    /// Draws without touching depth — see [`TileRenderer::render_background`].
    background: wgpu::RenderPipeline,
    /// Redraws geometry the main pipeline already drew, to spend imagery layers
    /// one draw could not bind. See [`TileRenderer::render`].
    layers: wgpu::RenderPipeline,
    /// Draws ancestors standing in for ground that is not theirs: tests depth,
    /// never writes it, drawn last. See `Pass::Fallback`.
    fallback: wgpu::RenderPipeline,
    /// Draws a surface that replaces the ground where it is drawn, and its
    /// stand-ins. See [`REPLACED`] and [`TileRenderer::paint_replacing`].
    replacing: wgpu::RenderPipeline,
    replacing_fallback: wgpu::RenderPipeline,
    wireframe: Option<wgpu::RenderPipeline>,
}

pub struct TileRenderer {
    /// The ground's pipelines, the sea's code in them.
    ground: Ground,
    /// The same without the sea's code, drawn with while no sea is set —
    /// where the context asked for them
    /// ([`GpuContext::with_ground_without_sea`]).
    dry: Option<Ground>,
    /// Whether a sea is set ([`Self::set_sea`]).
    sea_set: std::sync::atomic::AtomicBool,
    /// See [`TileRenderer::set_ground_cut`].
    ground_cut: std::sync::atomic::AtomicBool,
    /// See [`TileRenderer::set_ground_pictures`].
    ground_pictures: Pictures,
    /// The colours a host lays over the ground, where the stage has a unit
    /// for them ([`crate::context::paint_unit`]): their place on the globe
    /// and the sheets held, one texel of nothing until a host states some.
    paint: Option<Paint>,
    lines: wgpu::RenderPipeline,
    /// The physical atmosphere: its tables, uniform and sky-view, and when
    /// they are worked out again. See [`TileRenderer::set_sky`].
    sky: crate::sky::Sky,
    /// The atmosphere as the ground reads it (group 3): its tables without
    /// the sky-view.
    ground_air_bg: wgpu::BindGroup,
    /// The air past everything: see [`TileRenderer::render_sky`].
    sky_pipeline: wgpu::RenderPipeline,
    sky_buf: wgpu::Buffer,
    sky_bg: wgpu::BindGroup,
    sky_air_bg: wgpu::BindGroup,
    view_buf: wgpu::Buffer,
    /// The sea the frame states (`tuile_sea::SeaUniform`), beside the view
    /// in group 0; no sea unless [`TileRenderer::set_sea`] says so.
    sea_buf: wgpu::Buffer,
    view_bg: wgpu::BindGroup,
    /// The sun's view of the frame (`SunMap` in `shader.wgsl`), beside the
    /// view in group 0, and alone in the sun pass's own group; no shadows
    /// unless [`TileRenderer::set_shadows`] says so.
    sun_buf: wgpu::Buffer,
    /// What draws the sun's maps: the ground's depth down the sun's rays,
    /// through `vs_sun` ([`TileRenderer::render_shadows`]).
    sun_pipeline: wgpu::RenderPipeline,
    /// The same while the ground is cut ([`TileRenderer::set_ground_cut`]):
    /// what is cut is not drawn, and casts nothing.
    sun_pipeline_cut: wgpu::RenderPipeline,
    /// The view each of the maps is drawn through, in that pass's own group.
    sun_passes: [SunPass; SUN_MAPS],
    /// The sun's maps, only while a host's shadows are drawn
    /// ([`TileRenderer::hold_shadow_map`]): none is made before, and they
    /// are let go of when they stop.
    shadow_map: Option<ShadowMap>,
    /// How the ground reads the maps, and what group 0 binds in their place
    /// while there are none — depths of one texel, never read (the uniform
    /// says no shadows) — where the stage has a unit for them
    /// ([`crate::context::shadow_unit`]); `None` where it has not, and the
    /// ground is built without the binding.
    shadow_binding: Option<ShadowBinding>,
    /// A host's shapes that stand in the scene, and in the sun's maps
    /// ([`crate::WorldOverlayRenderer::render_in_scene`]).
    shapes: crate::scene_shapes::ShapePipelines,
    line_buf: Option<(wgpu::Buffer, u32)>,
    /// Point clouds: their pipeline and the frame's size law
    /// ([`Self::set_points`]).
    points: crate::points::PointsPipeline,
    /// Fields of gaussian splats: their pipeline and the frame's projection
    /// law ([`Self::set_splats`]).
    splats: crate::splats::SplatsPipeline,
}

/// What the ground reads of a host's paint ([`TileRenderer::set_paint`]).
struct Paint {
    uniform: wgpu::Buffer,
    sheets: PaintTexture,
    /// The sheets asked for since, on their way.
    laying: Option<Laying>,
}

impl Paint {
    fn new(gpu: &GpuContext) -> Self {
        Self {
            uniform: gpu
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("tuile ground paint uniform"),
                    contents: bytemuck::bytes_of(&GroundPaintUniform::default()),
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                }),
            sheets: PaintTexture::empty(&gpu.device),
            laying: None,
        }
    }
}

/// The view one of the sun's maps is drawn through, alone: a pass cannot
/// bind the maps it is drawing into.
struct SunPass {
    buf: wgpu::Buffer,
    bg: wgpu::BindGroup,
}

/// `SunMapView` in `shader.wgsl`, byte for byte: one map of the sun.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct SunMapViewUniform {
    view_proj: [[f32; 4]; 4],
    /// x: a texel of the map on the ground, in metres; y: the metres between
    /// its near plane and its far one; z: how far from the render origin its
    /// shadows reach, in metres; w: unused.
    shape: [f32; 4],
}

/// `SunMap` in `shader.wgsl`, byte for byte: the sun's views of the frame
/// and what their maps are, then how a photograph is shaded. Zero — the
/// default — is a frame without shadows and without that shading.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct SunMapUniform {
    maps: [SunMapViewUniform; SUN_MAPS],
    /// x: how much of the sun a shadow takes, 0 for no shadows at all;
    /// y: how many of `maps` the frame has; z: their side, in texels; w:
    /// unused.
    shadow: [f32; 4],
    /// [`PhotoUniform`]: written apart from the shadows, at its own
    /// offset ([`PHOTO_OFFSET`]).
    photo: PhotoUniform,
}

/// How a photograph is shaded ([`tuile_atmosphere::PhotoShade`]), as
/// `SunMap` in `shader.wgsl` carries it. Zero is no statement: the
/// imagery is lit as it always was.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct PhotoUniform {
    /// x: 1 where the shading is stated, 0 where not; y: `own_facing`;
    /// z: `most_gain`; w: `reference_facing`.
    shade: [f32; 4],
    /// x: `shade_tint`; y: `sunlit_tint`; z: `light_colour`;
    /// w: `terminator`.
    tint: [f32; 4],
    /// xy: `highlight`.
    band: [f32; 4],
}

impl PhotoUniform {
    fn of(stated: Option<&tuile_atmosphere::PhotoShade>) -> Self {
        let Some(p) = stated else {
            return Self::default();
        };
        Self {
            shade: [1.0, p.own_facing, p.most_gain, p.reference_facing],
            tint: [p.shade_tint, p.sunlit_tint, p.light_colour, p.terminator],
            band: [p.highlight[0], p.highlight[1], 0.0, 0.0],
        }
    }
}

/// How a map of the sun is drawn into: the nearest the sun, zero, wins, and
/// is laid a little behind itself.
pub(crate) fn sun_map_depth() -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: SHADOW_FORMAT,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::LessEqual),
        stencil: Default::default(),
        bias: wgpu::DepthBiasState {
            constant: 2,
            slope_scale: 2.0,
            clamp: 0.0,
        },
    }
}

/// Where [`PhotoUniform`] starts in the sun's uniform.
const PHOTO_OFFSET: u64 = std::mem::offset_of!(SunMapUniform, photo) as u64;

/// Cast shadows a host asks a frame for: the ground shaded where other
/// ground stands between it and the sun (`HostFrame::shadows` in the
/// viewer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadows {
    /// How much of the sun a shadow takes, 0 to 1: 1 leaves the shaded
    /// ground its ambient light alone.
    pub strength: f32,
    /// The side of the sun's map, in texels, where the host states it.
    /// `None`, the default, derives it from the view
    /// ([`tuile_core::sun_map::needed_side`]). Stated or derived, it is
    /// never more than the device binds nor than the graphics budget
    /// grants the frame ([`tuile_core::sun_map::side_within`]).
    pub side: Option<u32>,
}

impl Default for Shadows {
    fn default() -> Self {
        Self {
            strength: 1.0,
            side: None,
        }
    }
}

/// How big the sun's maps are held ([`TileRenderer::hold_shadow_map`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowMapSize {
    /// The side of each, in texels.
    pub side: u32,
    /// How many, the finest first: 1 to [`SUN_MAPS`].
    pub maps: u32,
}

/// The sun's maps while shadows are drawn: the layers of one texture, and
/// group 0 bound with it.
struct ShadowMap {
    texture: wgpu::Texture,
    /// Each map, as its pass draws it.
    layers: Vec<wgpu::TextureView>,
    size: ShadowMapSize,
    view_bg: wgpu::BindGroup,
}

/// How the ground's group 0 binds the sun's maps, where the stage has a unit
/// for them: the comparison sampler, and the one-texel texture bound while
/// there are none.
struct ShadowBinding {
    sampler: wgpu::Sampler,
    _placeholder: wgpu::Texture,
    placeholder_view: wgpu::TextureView,
}

/// The bytes a texel of a sun's map holds: its format's, 32-bit depth.
pub const SHADOW_TEXEL_BYTES: u64 = 4;

/// The sun's maps a frame draws its shadows with: what
/// [`TileRenderer::set_shadows`] packs. The views are fitted from the frame's
/// render origin ([`SunView::fitted`] with the tiles' spheres from it), so
/// call it with the frame's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowFrame {
    /// The finest first: a place is read from the first map that holds it.
    /// Those after the first `None` are not read.
    pub views: [Option<SunView>; SUN_MAPS],
    pub strength: f32,
}

impl ShadowFrame {
    /// A frame with one map.
    pub fn one(view: SunView, strength: f32) -> Self {
        Self::of([view], strength)
    }

    /// A frame with these maps, the finest first; those past [`SUN_MAPS`]
    /// are left out.
    pub fn of(views: impl IntoIterator<Item = SunView>, strength: f32) -> Self {
        let mut views = views.into_iter();
        Self {
            views: std::array::from_fn(|_| views.next()),
            strength,
        }
    }

    /// The maps the frame has, the finest first.
    pub fn maps(&self) -> impl Iterator<Item = &SunView> {
        self.views.iter().map_while(Option::as_ref)
    }
}

/// The sea a frame draws, seen from its render origin: what
/// [`TileRenderer::set_sea`] packs.
pub struct SeaFrame<'a> {
    pub field: &'a tuile_sea::SeaField,
    /// The render origin, ECEF: what the frame's f32 positions are from.
    pub origin: glam::DVec3,
    /// The eye, ECEF.
    pub eye: glam::DVec3,
}

impl TileRenderer {
    /// `target_format` is the color format of the host's surface or
    /// offscreen target, drawn with our own frame's depth and samples
    /// ([`TargetLayout::own`]). Wireframe is created only when the device has
    /// `POLYGON_MODE_LINE`.
    pub fn new(gpu: &GpuContext, target_format: wgpu::TextureFormat) -> Self {
        Self::for_layout(gpu, TargetLayout::own(target_format))
    }

    /// The pipelines for targets of `layout`: a host's colour format, sample
    /// count and depth convention, drawn through a [`crate::HostPass`] of the
    /// same layout.
    pub fn for_layout(gpu: &GpuContext, layout: TargetLayout) -> Self {
        let target_format = layout.colour;
        let depth_format = layout.drawn_depth(&gpu.device);
        let direction = layout.direction;
        let samples = layout.samples;
        let points = crate::points::PointsPipeline::new(gpu, layout);
        let splats = crate::splats::SplatsPipeline::new(gpu, layout);
        let target = layout;
        // Assembled, not one file: the two halves that are not about wgpu live
        // with the code they mirror — the air in `tuile-atmosphere`, the mosaic
        // rule beside the table it consumes in `tuile-core::raster`. What is
        // left in `shader.wgsl` is the bindings and the entry points, which is
        // what this crate is actually for.
        //
        // Order matters: WGSL wants a declaration before its use, and the
        // plumbing calls into both fragments.
        let sun_maps = SunMaps::of(&gpu.device, gpu.shadow_unit);
        let sheets = PaintSheets::of(gpu.paint_unit);
        let shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("tuile ground"),
                source: wgpu::ShaderSource::Wgsl(
                    ground_wgsl(gpu.imagery_slots, true, sun_maps, sheets).into(),
                ),
            });
        let dry_shader = gpu.ground_without_sea.then(|| {
            gpu.device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("tuile ground, no sea"),
                    source: wgpu::ShaderSource::Wgsl(
                        ground_wgsl(gpu.imagery_slots, false, sun_maps, sheets).into(),
                    ),
                })
        });
        // The physical atmosphere: the ground reads its tables (group 3),
        // the sky its sky-view besides.
        let ground_air_bgl =
            tuile_atmosphere::gpu::layout(&gpu.device, wgpu::ShaderStages::VERTEX_FRAGMENT, false);
        let sky_air_bgl =
            tuile_atmosphere::gpu::layout(&gpu.device, wgpu::ShaderStages::FRAGMENT, true);
        let mut sky_state = crate::sky::Sky::new(&gpu.device, &sky_air_bgl);
        // A float target is the scene before the picture: the pass that
        // reads it rolls the highlights off (`crate::tone`), not the scene's
        // shaders.
        sky_state.defers_roll_off = crate::tone::is_scene_format(target_format);
        let ground_air_bg = sky_state
            .atmosphere
            .bind_group(&gpu.device, &ground_air_bgl, false);
        let sky_air_bg = sky_state
            .atmosphere
            .bind_group(&gpu.device, &sky_air_bgl, true);
        gpu.queue.write_buffer(
            &sky_state.atmosphere.uniform,
            0,
            bytemuck::bytes_of(&tuile_atmosphere::gpu::AtmosphereUniform::zeroed_off()),
        );
        let layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("tuile pipeline"),
                bind_group_layouts: &[
                    Some(&gpu.view_bgl),
                    Some(&gpu.tile_bgl),
                    Some(&gpu.material_bgl),
                    Some(&ground_air_bgl),
                ],
                immediate_size: 0,
            });

        // Three shapes of the same pipeline, differing only in how they meet
        // the depth buffer and what they do to the colour already there.
        #[derive(Clone, Copy, PartialEq)]
        enum Pass {
            /// Writes depth, tests `Less`, replaces the colour. The scene.
            Solid,
            /// Neither writes nor tests depth. What is behind everything.
            Backdrop,
            /// An ancestor standing in for ground that is not its own, over
            /// ground it shares with finer tiles. One alone on its ground is
            /// drawn as `Solid`: see [`TileRenderer::render_fallback`].
            ///
            /// It **tests** depth and never **writes** it, and it is drawn after
            /// the surfaces that own their ground. Testing is what keeps it on
            /// the near side of the planet: a skirt is a vertical wall, so on the
            /// far side of the globe its outward face still points at the camera
            /// and back-face culling does not remove it. Drawn with `Always` —
            /// which is right for the shell, and was wrong here — such a wall
            /// paints straight through the Earth, and that is exactly what it
            /// looked like: pale ribbons crossing the ocean at angles, brightest
            /// at the limb, because a fragment that far away comes back as pure
            /// haze.
            ///
            /// Not writing is what keeps it from blocking anything: it colours
            /// the ground nothing else reached and leaves the depth buffer as
            /// the surfaces that own their ground left it.
            Fallback,
            /// The same geometry a `Solid` pass already drew, carrying the next
            /// batch of imagery layers.
            ///
            /// `LessOrEqual` rather than `Less`, because the fragments are at
            /// *exactly* the depth the first pass wrote and `Less` would reject
            /// every one of them — the pass would compile, bind, draw, and
            /// change nothing. Alpha blending composes it over what is there,
            /// which is what makes an uncovered fragment keep the pass beneath
            /// it rather than be painted with untextured ground.
            Layers,
            /// A surface that replaces the ground where it is drawn: depth
            /// as `Solid`, and the [`REPLACED`] mark, which the ground's own
            /// passes then keep out of.
            Replacing,
            /// An ancestor standing in for the replacing surface where none
            /// of its own tiles is ready: only where no replacing tile
            /// drew, and then replacing as they do.
            ReplacingFallback,
        }
        /// How a pass treats the ownership mark. See `stencil` below.
        fn stencil_face(kind: Pass) -> wgpu::StencilFaceState {
            // The comparison is `reference OP (stored & read_mask)`.
            let face = |compare, pass_op| wgpu::StencilFaceState {
                compare,
                fail_op: wgpu::StencilOperation::Keep,
                depth_fail_op: wgpu::StencilOperation::Keep,
                pass_op,
            };
            match kind {
                // Owns its ground: stamp the mark — except where a replacing
                // surface drew (read through the REPLACED bit alone, against
                // a reference that does not carry it).
                Pass::Solid | Pass::Layers => face(
                    wgpu::CompareFunction::Equal,
                    wgpu::StencilOperation::Replace,
                ),
                // Borrows it: draw only where nobody stamped anything.
                Pass::Fallback => {
                    face(wgpu::CompareFunction::Greater, wgpu::StencilOperation::Keep)
                }
                // Replaces it: stamp both marks, unconditionally.
                Pass::Replacing => face(
                    wgpu::CompareFunction::Always,
                    wgpu::StencilOperation::Replace,
                ),
                // Stands in for it: only where the replacing surface has
                // not stamped yet, and stamp as it does.
                Pass::ReplacingFallback => face(
                    wgpu::CompareFunction::Greater,
                    wgpu::StencilOperation::Replace,
                ),
                Pass::Backdrop => wgpu::StencilFaceState::IGNORE,
            }
        }
        let make_pipeline = |shader: &wgpu::ShaderModule,
                             polygon_mode: wgpu::PolygonMode,
                             kind: Pass| {
            gpu.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("tuile tiles"),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: shader,
                        entry_point: Some("vs_main"),
                        compilation_options: Default::default(),
                        buffers: &[Some(Vertex::LAYOUT)],
                    },
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        cull_mode: Some(wgpu::Face::Back),
                        polygon_mode,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: depth_format,
                        // A background neither writes depth nor tests against
                        // it. It is not geometry competing for a place in the
                        // scene — it is what is behind everything, and saying
                        // so is the whole difference between a backstop that
                        // works and one that has to guess how deep to sit.
                        //
                        // Guessing was tried: a shell five hundred metres under
                        // the ellipsoid was shredded by the terrain's own
                        // triangles, which cut chords through the sphere and
                        // dip kilometres below it at coarse levels. There is no
                        // depth at which that stops being true for every level
                        // at once.
                        depth_write_enabled: Some(matches!(
                            kind,
                            Pass::Solid | Pass::Layers | Pass::Replacing | Pass::ReplacingFallback
                        )),
                        depth_compare: Some(match kind {
                            Pass::Backdrop => wgpu::CompareFunction::Always,
                            Pass::Solid
                            | Pass::Fallback
                            | Pass::Replacing
                            | Pass::ReplacingFallback => direction.nearer(),
                            Pass::Layers => direction.nearer_or_level(),
                        }),
                        // **The mark that says who owns this ground.**
                        //
                        // A surface the traversal chose writes 1. A fallback —
                        // an ancestor borrowing ground that is not its own —
                        // draws only where the mark is *not* 1, so it covers
                        // everything nobody owns and can never take a pixel from
                        // a surface that does.
                        //
                        // Depth cannot express that, and the failure is not
                        // subtle: over real relief a coarse tessellation rises
                        // *above* the fine tiles under it, passes `Less`, and
                        // paints over them — measured at 16384 pixels of 16384
                        // in `tests/no_two_surfaces.rs`, and on a globe as sharp
                        // and blurry imagery interleaved in ragged outlines that
                        // follow the terrain. Every comparison that would reject
                        // the fallback there also rejects it over bare ground,
                        // where it is the only thing covering — so the two cases
                        // are not separable by depth at all.
                        //
                        // A stand-in makes it worse and is why this could not
                        // wait: a stand-in *is* `tuile_terrain::upsample` of an
                        // ancestor, so a drawn stand-in and its drawn ancestor
                        // are one surface submitted twice, and the winner is
                        // decided by float equality. Measured in the viewer at
                        // 34 such pairs, stable while nothing was loading.
                        //
                        // `Backdrop` writes nothing and tests nothing: it is
                        // behind everything by construction and must not disturb
                        // the mark.
                        //
                        // A surface that replaces the ground adds a second
                        // bit, [`REPLACED`]: see there.
                        stencil: wgpu::StencilState {
                            front: stencil_face(kind),
                            back: stencil_face(kind),
                            read_mask: match kind {
                                Pass::Solid | Pass::Layers => REPLACED,
                                Pass::Fallback => OWNED | REPLACED,
                                Pass::ReplacingFallback => OWNED | REPLACED | SURFACE,
                                Pass::Replacing | Pass::Backdrop => 0,
                            },
                            write_mask: match kind {
                                Pass::Solid | Pass::Layers => OWNED,
                                Pass::Replacing | Pass::ReplacingFallback => {
                                    OWNED | REPLACED | SURFACE
                                }
                                Pass::Backdrop | Pass::Fallback => 0,
                            },
                        },
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState {
                        count: samples,
                        ..Default::default()
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: shader,
                        entry_point: Some("fs_main"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: target_format,
                            blend: (kind == Pass::Layers)
                                .then_some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
        };
        let fill = wgpu::PolygonMode::Fill;
        let ground_of = |shader: &wgpu::ShaderModule| Ground {
            pipeline: make_pipeline(shader, fill, Pass::Solid),
            background: make_pipeline(shader, fill, Pass::Backdrop),
            layers: make_pipeline(shader, fill, Pass::Layers),
            fallback: make_pipeline(shader, fill, Pass::Fallback),
            replacing: make_pipeline(shader, fill, Pass::Replacing),
            replacing_fallback: make_pipeline(shader, fill, Pass::ReplacingFallback),
            wireframe: gpu
                .device
                .features()
                .contains(wgpu::Features::POLYGON_MODE_LINE)
                .then(|| make_pipeline(shader, wgpu::PolygonMode::Line, Pass::Solid)),
        };
        let ground = ground_of(&shader);
        let dry = dry_shader.as_ref().map(ground_of);

        // The sun's map: the same vertices through the sun's view, depth
        // only, both faces — a tile seen edge-on by the sun still casts.
        // Ground seen at a grazing angle by the sun is pushed back by its
        // own slope, so that it does not shade itself (the film's bias).
        let sun_layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("tuile sun"),
                bind_group_layouts: &[Some(&gpu.sun_bgl), Some(&gpu.tile_bgl)],
                immediate_size: 0,
            });
        let [sun_pipeline, sun_pipeline_cut] = [false, true].map(|cut| {
            gpu.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("tuile sun map"),
                    layout: Some(&sun_layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_sun"),
                        compilation_options: Default::default(),
                        buffers: &[Some(Vertex::LAYOUT)],
                    },
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: Some(sun_map_depth()),
                    multisample: Default::default(),
                    fragment: cut.then(|| wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_sun"),
                        compilation_options: Default::default(),
                        targets: &[],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
        });
        // Without the sea's code: no shape is sea.
        let shapes = crate::scene_shapes::ShapePipelines::new(
            gpu,
            &crate::scene_shapes::ShapeStage {
                shader: &shader,
                air: &ground_air_bgl,
                target,
                depth_format,
            },
        );
        // How the ground reads the maps, where its stage has the unit: the
        // maps themselves are made only when a host's shadows are drawn.
        let shadow_binding = gpu.shadow_unit.then(|| {
            // Lit where the map holds nothing nearer the sun: the comparison
            // passes where the fragment's depth is at most the map's.
            let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("tuile shadow sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                compare: Some(wgpu::CompareFunction::LessEqual),
                ..Default::default()
            });
            let nothing = ShadowMapSize { side: 1, maps: 1 };
            let placeholder = shadow_texture(gpu, nothing, "tuile no shadow map");
            let placeholder_view = shadow_layers(&placeholder);
            ShadowBinding {
                sampler,
                _placeholder: placeholder,
                placeholder_view,
            }
        });

        let line_shader = gpu
            .device
            .create_shader_module(wgpu::include_wgsl!("lines.wgsl"));
        let line_layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("tuile lines"),
                bind_group_layouts: &[Some(&gpu.view_bgl)],
                immediate_size: 0,
            });
        let lines = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("tuile lines"),
                layout: Some(&line_layout),
                vertex: wgpu::VertexState {
                    module: &line_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<LineVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::LineList,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(direction.nearer()),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &line_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(target_format.into())],
                }),
                multiview_mask: None,
                cache: None,
            });

        // The sky: one triangle over the picture, before everything, on the
        // far plane, writing neither depth nor the ownership mark — what is
        // behind the backdrop, as the backdrop is behind the ground.
        let sky_bgl = gpu
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("tuile sky"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });
        let sky_shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("tuile sky"),
                source: wgpu::ShaderSource::Wgsl(sky_wgsl(direction.far()).into()),
            });
        let sky_layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("tuile sky"),
                bind_group_layouts: &[Some(&sky_bgl), Some(&sky_air_bgl)],
                immediate_size: 0,
            });
        let sky_pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("tuile sky"),
                layout: Some(&sky_layout),
                vertex: wgpu::VertexState {
                    module: &sky_shader,
                    entry_point: Some("vs_sky"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    // On the far plane, so level with a cleared depth and
                    // behind anything a host drew first.
                    depth_compare: Some(direction.nearer_or_level()),
                    stencil: wgpu::StencilState {
                        front: wgpu::StencilFaceState::IGNORE,
                        back: wgpu::StencilFaceState::IGNORE,
                        read_mask: 0xff,
                        write_mask: 0,
                    },
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &sky_shader,
                    entry_point: Some("fs_sky"),
                    compilation_options: Default::default(),
                    targets: &[Some(target_format.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
        let sky_buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile sky uniform"),
                contents: bytemuck::bytes_of(&SkyUniform::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
        let sky_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tuile sky"),
            layout: &sky_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: sky_buf.as_entire_binding(),
            }],
        });

        let view_buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile view uniform"),
                contents: bytemuck::bytes_of(&GroundUniform::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
        let sea_buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile sea uniform"),
                contents: bytemuck::bytes_of(&tuile_sea::SeaUniform::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
        let sun_buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile sun map uniform"),
                contents: bytemuck::bytes_of(&SunMapUniform::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
        let paint = gpu.paint_unit.then(|| Paint::new(gpu));
        let view_bg = view_bind_group(
            gpu,
            [&view_buf, &sea_buf, &sun_buf],
            shadow_binding
                .as_ref()
                .map(|b| (&b.placeholder_view, &b.sampler)),
            paint.as_ref(),
        );
        let sun_passes = std::array::from_fn(|_| {
            let buf = gpu
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("tuile sun pass uniform"),
                    contents: bytemuck::bytes_of(&[[0f32; 4]; 4]),
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                });
            let bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("tuile sun"),
                layout: &gpu.sun_bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: crate::context::SUN_PASS_BINDING,
                    resource: buf.as_entire_binding(),
                }],
            });
            SunPass { buf, bg }
        });

        Self {
            ground,
            dry,
            sea_set: std::sync::atomic::AtomicBool::new(false),
            ground_cut: std::sync::atomic::AtomicBool::new(false),
            ground_pictures: Pictures::default(),
            paint,
            lines,
            sky: sky_state,
            ground_air_bg,
            sky_pipeline,
            sky_buf,
            sky_bg,
            sky_air_bg,
            view_buf,
            sea_buf,
            view_bg,
            sun_buf,
            sun_pipeline,
            sun_pipeline_cut,
            sun_passes,
            shadow_map: None,
            shadow_binding,
            shapes,
            line_buf: None,
            points,
            splats,
        }
    }

    /// How big this frame's points are drawn, from the picture's size and
    /// field of view: [`PointSize::attenuated`](crate::PointSize::attenuated)
    /// with the traversal's screen-space error is what the reference clients
    /// draw. Call it whenever the picture or the law changes; until it is
    /// called no point is drawn ([`Self::points_sized`]).
    pub fn set_points(&self, queue: &wgpu::Queue, frame: &crate::PointsFrame) {
        self.points.set_frame(queue, frame);
    }

    /// How this frame projects its fields of gaussian splats: the camera
    /// matrix and the picture the ellipses are sized in
    /// ([`crate::SplatsFrame`]). Call it whenever the camera or the picture
    /// changes; until it is called no field is drawn
    /// ([`Self::splats_framed`]).
    pub fn set_splats(&self, queue: &wgpu::Queue, frame: &crate::SplatsFrame) {
        self.splats.set_frame(queue, frame);
    }

    /// Whether fields are drawn: a projection was set ([`Self::set_splats`])
    /// for a picture of some pixels.
    pub fn splats_framed(&self) -> bool {
        self.splats.framed()
    }

    /// Whether points are drawn: a size was set ([`Self::set_points`]) for a
    /// picture of some pixels.
    pub fn points_sized(&self) -> bool {
        self.points.sized()
    }

    /// Whether this renderer can draw cast shadows at all: where the
    /// ground's stage has a texture unit for the sun's map once the imagery
    /// has all of its slots ([`crate::context::shadow_unit`]). Not on WebGL2
    /// or the WebGPU baseline: there a host's shadows are refused, and the
    /// imagery keeps every slot.
    pub fn shadows_available(&self) -> bool {
        self.shadow_binding.is_some()
    }

    /// The size the sun's maps are held at, while they are
    /// ([`Self::hold_shadow_map`]): what [`SunView::fitted`] is given is
    /// their side.
    pub fn shadow_map_size(&self) -> Option<ShadowMapSize> {
        self.shadow_map.as_ref().map(|map| map.size)
    }

    /// The GPU bytes the sun's maps hold: four a texel, over their side
    /// squared and the layers of their texture; zero without them. What the
    /// frame charges the graphics budget for them, beside its local tone
    /// (`ClientMessage::ReserveFrame`).
    pub fn shadow_map_bytes(&self) -> u64 {
        self.shadow_map.as_ref().map_or(0, |map| {
            u64::from(map.texture.width()).pow(2)
                * u64::from(map.texture.depth_or_array_layers())
                * SHADOW_TEXEL_BYTES
        })
    }

    /// Group 0 as the ground's passes bind it: with the sun's map while
    /// one is held, with the one-texel stand-in (or no map binding at all)
    /// while not.
    fn group0(&self) -> &wgpu::BindGroup {
        self.shadow_map
            .as_ref()
            .map_or(&self.view_bg, |map| &map.view_bg)
    }

    /// Whether this renderer can lay a host's colours over the ground
    /// ([`Self::set_paint`]): where the ground's stage has a texture unit
    /// left once the imagery and the sun's maps have theirs
    /// ([`crate::context::paint_unit`]).
    pub fn paint_available(&self) -> bool {
        self.paint.is_some()
    }

    /// The GPU bytes the sheets laid over the ground hold, their mips with
    /// them: charged to the graphics budget with the frame, beside
    /// [`Self::shadow_map_bytes`]; zero without any. While sheets are on
    /// their way, theirs and those of the sheets still drawn.
    pub fn paint_bytes(&self) -> u64 {
        self.paint.as_ref().map_or(0, |held| {
            held.sheets.bytes + held.laying.as_ref().map_or(0, |laying| laying.bytes)
        })
    }

    /// Whether sheets asked for are still on their way
    /// ([`Self::lay_paint`]).
    pub fn paint_laying(&self) -> bool {
        self.paint
            .as_ref()
            .is_some_and(|held| held.laying.is_some())
    }

    /// The colours this frame lays over the ground, from the frame's render
    /// origin — or none, the default, which lets go of the sheets held.
    /// Sheets already held are not uploaded again: a strength moved every
    /// frame costs a uniform, and the sheets stay held at none.
    ///
    /// Other sheets are uploaded by [`Self::lay_paint`], a part a frame, and
    /// drawn once whole: until then the frame shows the sheets it had.
    ///
    /// What cannot be laid is refused and nothing of it is drawn: the ground
    /// is then the ground, as without it.
    pub fn set_paint(
        &mut self,
        gpu: &GpuContext,
        paint: Option<(&GroundPaint, glam::DVec3)>,
    ) -> Result<(), PaintRefusal> {
        let Some(held) = &mut self.paint else {
            return paint.map_or(Ok(()), |_| Err(PaintRefusal::NoUnit));
        };
        let most = gpu.device.limits().max_texture_dimension_2d;
        let asked = paint.map(|(paint, origin)| paint.check(most).map(|()| (paint, origin)));
        let (laid, said) = match asked {
            None => (None, Ok(())),
            Some(Ok(laid)) => (Some(laid), Ok(())),
            Some(Err(why)) => (None, Err(why)),
        };
        let mut uniform = GroundPaintUniform::default();
        let mut let_go = false;
        match laid {
            None => {
                held.laying = None;
                let_go = held.sheets.of.is_some();
            }
            Some((paint, origin)) => {
                if held.sheets.holds(paint) {
                    held.laying = None;
                    held.sheets.of = Some(paint.clone());
                } else if !held.laying.as_ref().is_some_and(|l| l.is_of(paint)) {
                    held.laying = Some(Laying::begin(&gpu.device, paint));
                }
                if let Some(drawn) = &held.sheets.of {
                    uniform = drawn.uniform(origin);
                }
            }
        }
        gpu.queue
            .write_buffer(&held.uniform, 0, bytemuck::bytes_of(&uniform));
        if let_go {
            held.sheets = PaintTexture::empty(&gpu.device);
            self.bind_the_view_again(gpu);
        }
        said
    }

    /// Uploads what `deadline` has room for of the sheets on their way
    /// ([`Self::set_paint`]), one band of rows at the least; the bytes
    /// written. The last of them bound, the next [`Self::set_paint`] draws
    /// them, and only then do the old ones go.
    pub fn lay_paint(
        &mut self,
        gpu: &GpuContext,
        deadline: tuile_core::budget::FrameDeadline,
    ) -> u64 {
        let Some(held) = &mut self.paint else {
            return 0;
        };
        let Some(laying) = &mut held.laying else {
            return 0;
        };
        let moved = laying.lay(&gpu.queue, deadline);
        if let Some(whole) = held.laying.take_if(|laying| laying.is_done()) {
            held.sheets = whole.done();
            self.bind_the_view_again(gpu);
        }
        moved
    }

    /// Group 0 again, both as it is with the sun's maps held and without,
    /// once what it binds beside them has changed.
    fn bind_the_view_again(&mut self, gpu: &GpuContext) {
        let buffers = [&self.view_buf, &self.sea_buf, &self.sun_buf];
        let paint = self.paint.as_ref();
        let shadow = self.shadow_binding.as_ref();
        self.view_bg = view_bind_group(
            gpu,
            buffers,
            shadow.map(|b| (&b.placeholder_view, &b.sampler)),
            paint,
        );
        if let (Some(map), Some(binding)) = (&mut self.shadow_map, shadow) {
            let layers = shadow_layers(&map.texture);
            map.view_bg = view_bind_group(gpu, buffers, Some((&layers, &binding.sampler)), paint);
        }
    }

    /// Holds the sun's maps at `size` — made when there are none, made
    /// again when it changes — or lets them go (`None`). A side past what
    /// the device binds is the device's. Where shadows are not available
    /// ([`Self::shadows_available`]) nothing is held.
    ///
    /// Never a gap: the new maps are made and bound before the old ones are
    /// let go of, and a frame reads them only while [`Self::set_shadows`]
    /// says so — call it with `None` before letting them go, and draw the
    /// new ones ([`Self::render_shadows`]) before the frame's pass.
    pub fn hold_shadow_map(&mut self, gpu: &GpuContext, size: Option<ShadowMapSize>) {
        let Some(binding) = &self.shadow_binding else {
            return;
        };
        let size = size.map(|size| ShadowMapSize {
            side: size
                .side
                .clamp(1, gpu.device.limits().max_texture_dimension_2d),
            maps: size.maps.clamp(1, SUN_MAPS as u32),
        });
        if size == self.shadow_map_size() {
            return;
        }
        // The new maps are in place before the old ones go.
        self.shadow_map = size.map(|size| {
            let texture = shadow_texture(gpu, size, "tuile shadow maps");
            let view_bg = view_bind_group(
                gpu,
                [&self.view_buf, &self.sea_buf, &self.sun_buf],
                Some((&shadow_layers(&texture), &binding.sampler)),
                self.paint.as_ref(),
            );
            let layers = (0..size.maps)
                .map(|layer| shadow_layer(&texture, layer))
                .collect();
            ShadowMap {
                texture,
                layers,
                size,
                view_bg,
            }
        });
        if self.shadow_map.is_none() {
            // Nothing reads a map from here on.
            self.set_shadows(&gpu.queue, None);
        }
    }

    /// The sun's maps this frame reads its shadows from — or none, the
    /// default, which lights the ground as if nothing stood before the sun
    /// and reads nothing. With them, hold them first
    /// ([`Self::hold_shadow_map`]) and call [`Self::render_shadows`] before
    /// the frame's pass, with the tiles the frame draws: the maps are theirs.
    /// Without a map held, a frame has no shadows whatever it is given.
    pub fn set_shadows(&self, queue: &wgpu::Queue, shadows: Option<&ShadowFrame>) {
        let mut uniform = SunMapUniform::default();
        if let (Some(frame), Some(held)) = (
            shadows.filter(|frame| frame.strength > 0.0),
            self.shadow_map.as_ref().map(|map| map.size),
        ) {
            let maps = frame.maps().take(held.maps as usize);
            let mut count = 0;
            for ((map, pass), packed) in maps.zip(&self.sun_passes).zip(&mut uniform.maps) {
                *packed = SunMapViewUniform {
                    view_proj: map.view_proj.to_cols_array_2d(),
                    shape: [map.texel, map.depth, map.reach, 0.0],
                };
                queue.write_buffer(&pass.buf, 0, bytemuck::bytes_of(&packed.view_proj));
                count += 1;
            }
            uniform.shadow = [
                frame.strength.clamp(0.0, 1.0),
                count as f32,
                held.side as f32,
                0.0,
            ];
        }
        // The photograph's shading is stated apart, and stays as it is.
        let shadows = &bytemuck::bytes_of(&uniform)[..PHOTO_OFFSET as usize];
        queue.write_buffer(&self.sun_buf, 0, shadows);
    }

    /// How a photograph is shaded from the next frame on
    /// ([`tuile_atmosphere::PhotoShade`]): stated, or not (`None`, the
    /// default), which lights the imagery exactly as it always was.
    fn set_photo_shade(&self, queue: &wgpu::Queue, stated: Option<&tuile_atmosphere::PhotoShade>) {
        queue.write_buffer(
            &self.sun_buf,
            PHOTO_OFFSET,
            bytemuck::bytes_of(&PhotoUniform::of(stated)),
        );
    }

    /// Draws the sun's maps, where they are held: `tiles`' depth down the
    /// sun's rays, through the views `frame` has, which
    /// [`Self::set_shadows`] was given — on its own encoder, submitted here,
    /// so that the frame's pass that follows reads them. Every tile the
    /// frame draws as ground belongs in `tiles`: what is not drawn here
    /// casts no shadow. A map is drawn from the tiles that can stand in it,
    /// `origin` the frame's render origin. `shapes` are the host's, their
    /// view set for this frame already: the opaque ones that stand in the
    /// scene stand in the maps too.
    pub fn render_shadows<'t>(
        &self,
        gpu: &GpuContext,
        frame: &ShadowFrame,
        origin: glam::DVec3,
        tiles: impl Iterator<Item = &'t PreparedTile> + Clone,
        shapes: Option<&crate::WorldOverlayRenderer>,
    ) {
        let Some(held) = &self.shadow_map else {
            return;
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("tuile sun map"),
            });
        let cut = self.ground_cut.load(std::sync::atomic::Ordering::Relaxed);
        // One span over every cascade: the stamp that begins it on the
        // first pass, the one that ends it on the last, so the number is
        // what the sun's maps cost the card altogether
        // ([`crate::frame_timing`]).
        let stamps = gpu
            .frame_timing
            .as_ref()
            .and_then(|t| t.writes(crate::frame_timing::Span::Shadow));
        let last = self
            .sun_passes
            .len()
            .min(held.layers.len())
            .saturating_sub(1);
        for (at, ((map, sun), layer)) in frame
            .maps()
            .zip(&self.sun_passes)
            .zip(&held.layers)
            .enumerate()
        {
            let timestamp_writes = stamps
                .as_ref()
                .map(|writes| wgpu::RenderPassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: (at == 0)
                        .then_some(writes.beginning_of_pass_write_index)
                        .flatten(),
                    end_of_pass_write_index: (at == last)
                        .then_some(writes.end_of_pass_write_index)
                        .flatten(),
                });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tuile sun map"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: layer,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes,
                ..Default::default()
            });
            pass.set_pipeline(if cut {
                &self.sun_pipeline_cut
            } else {
                &self.sun_pipeline
            });
            pass.set_bind_group(0, &sun.bg, &[]);
            for tile in tiles.clone() {
                let (centre, radius) = tile.bounding_sphere_from(origin);
                if !map.can_hold(centre, radius) {
                    continue;
                }
                pass.set_bind_group(1, &tile.tile_bg, &[]);
                for mesh in &tile.meshes {
                    pass.set_vertex_buffer(0, mesh.vertex_buf.slice(..));
                    pass.set_index_buffer(mesh.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..mesh.index_count, 0, 0..1);
                }
            }
            if let Some(shapes) = shapes.filter(|shapes| shapes.has_casters()) {
                pass.set_pipeline(&self.shapes.sun);
                shapes.cast(&mut pass);
            }
        }
        gpu.queue.submit([encoder.finish()]);
    }

    /// The sea this frame draws where a tile's mask says water — or none,
    /// the default, which leaves the imagery as it is. The field is packed
    /// from the frame's render origin, so call it with the frame's own
    /// (`tuile_sea::SeaUniform::of`).
    pub fn set_sea(&self, queue: &wgpu::Queue, sea: Option<&SeaFrame<'_>>) {
        let uniform = match sea {
            Some(frame) => tuile_sea::SeaUniform::of(
                frame.field,
                &tuile_sea::SeaView {
                    origin: frame.origin,
                    eye: frame.eye,
                },
                tuile_sea::WAVES as u32,
            ),
            None => tuile_sea::SeaUniform::default(),
        };
        queue.write_buffer(&self.sea_buf, 0, bytemuck::bytes_of(&uniform));
        self.sea_set
            .store(sea.is_some(), std::sync::atomic::Ordering::Relaxed);
    }

    /// The pipelines this frame's ground is drawn with: those without the
    /// sea's code while no sea is set, where the context asked for them.
    fn ground(&self) -> &Ground {
        match &self.dry {
            Some(dry) if !self.sea_set.load(std::sync::atomic::Ordering::Relaxed) => dry,
            _ => &self.ground,
        }
    }

    /// Binds what the shapes lit by the scene are drawn with: `view`, their
    /// own view, in the tile's place.
    pub(crate) fn begin_shapes(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        translucent: bool,
        view: &wgpu::BindGroup,
    ) {
        pass.set_pipeline(self.shapes.lit(translucent));
        pass.set_bind_group(0, self.group0(), &[]);
        pass.set_bind_group(1, view, &[]);
        pass.set_bind_group(3, &self.ground_air_bg, &[]);
    }

    /// Binds what flat shapes that receive shadows are drawn with: over the
    /// ground whatever its depth when `always`.
    pub(crate) fn begin_shaded(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        always: bool,
        translucent: bool,
        view: &wgpu::BindGroup,
    ) {
        self.begin_shapes(pass, translucent, view);
        pass.set_pipeline(self.shapes.shaded(always, translucent));
    }

    pub fn has_wireframe(&self) -> bool {
        self.ground.wireframe.is_some()
    }

    /// Uploads the per-frame view uniform — and, for the sky, its inverse
    /// projection, worked out here so that no host has to.
    pub fn set_view(&self, queue: &wgpu::Queue, view: &ViewUniform) {
        queue.write_buffer(&self.view_buf, 0, bytemuck::bytes_of(view));
        let inverse = crate::sky::inverse_view_proj(&view.view_proj);
        queue.write_buffer(
            &self.sky_buf,
            0,
            bytemuck::bytes_of(&inverse.to_cols_array()),
        );
    }

    /// The physical atmosphere for this frame, lit at `sky`'s instant — or
    /// none, the default: a scene that is not a planet has no air, and its
    /// ground keeps [`ViewUniform::atmosphere`]'s closed-form haze.
    ///
    /// With one, the sky is drawn past the ground ([`Self::render_sky`]),
    /// and every ground fragment is lit by the sun and the Moon of the
    /// instant where it is, through the air between it and the eye — the
    /// film's own model and code (`tuile_atmosphere::gpu`). Call it every
    /// frame, after [`Self::set_view`]: the light and the sky-view are made
    /// on the GPU every frame, from that frame alone (see `sky.rs`).
    pub fn set_sky(&mut self, gpu: &GpuContext, sky: Option<&crate::sky::SkyFrame>) {
        // A photograph's shading is the physical atmosphere's: stated in
        // its look, read only under it.
        let photo = match self.ground_pictures {
            Pictures::Photograph => sky.and(self.sky.look().photo_shade),
            Pictures::Reflectance => None,
        };
        self.set_photo_shade(&gpu.queue, photo.as_ref());
        match sky {
            None => self.sky.off(&gpu.queue),
            Some(frame) => {
                self.sky.update(&gpu.device, &gpu.queue, frame);
                gpu.queue.write_buffer(
                    &self.sky_buf,
                    64,
                    bytemuck::bytes_of(&[crate::sky::pixel_angle(&frame.view), 0.0, 0.0, 0.0]),
                );
            }
        }
    }

    /// The host's atmosphere for this frame: drawn, from its clock at
    /// `wall` (Unix seconds) and `view`, when it is enabled; when it is
    /// not, the path without one — closed-form haze, the clear colour past
    /// the ground. The same as [`Self::set_air`] and [`Self::set_sky`]
    /// together.
    pub fn draw_atmosphere(
        &mut self,
        gpu: &GpuContext,
        atmosphere: &crate::sky::Atmosphere,
        view: &crate::sky::SkyView,
        wall: f64,
    ) {
        if !atmosphere.enabled {
            self.set_sky(gpu, None);
            return;
        }
        self.set_air(atmosphere.params, atmosphere.look);
        self.set_sky(gpu, Some(&atmosphere.frame(*view, wall)));
    }

    /// What the air is made of and how it is drawn: a clear day's and a
    /// film's default look unless a host says otherwise
    /// ([`tuile_atmosphere::AirTuning`], [`tuile_atmosphere::SkyLook::tuned`]).
    pub fn set_air(
        &mut self,
        params: tuile_atmosphere::AtmosphereParams,
        look: tuile_atmosphere::SkyLook,
    ) {
        self.sky.set_air(params, look);
    }

    /// The store the sky's data is read from ([`tuile_atmosphere::data`]),
    /// for a host to fill: holding the embedded files already on native
    /// targets, empty on wasm.
    pub fn sky_data(&self) -> tuile_atmosphere::data::SkyData {
        self.sky.atmosphere.data().clone()
    }

    /// Reads the sky's data from `data` from the next frame on: a store a
    /// host keeps from one renderer to the next, or an empty one.
    pub fn set_sky_data(&mut self, data: tuile_atmosphere::data::SkyData) {
        self.sky.set_data(data);
    }

    /// What the imagery draped over the ground is, from the next
    /// [`Self::set_sky`] on: photographs until a host says.
    pub fn set_ground_pictures(&mut self, pictures: Pictures) {
        self.ground_pictures = pictures;
    }

    /// How the imagery of a steep face is read, from the next frame on:
    /// [`crate::SteepFaces::OFF`] until a host says.
    pub fn set_steep_faces(&self, queue: &wgpu::Queue, steep: crate::SteepFaces) {
        queue.write_buffer(
            &self.view_buf,
            std::mem::offset_of!(GroundUniform, steep) as u64,
            bytemuck::bytes_of(&steep.uniform()),
        );
    }

    /// What the tilesets drawn state of the filter on a surface whose
    /// material carries its light (`KHR_materials_unlit`: photogrammetry):
    /// its brightness, contrast and pivot, each the law's
    /// ([`tuile_atmosphere::baked`]) unless stated — the film's own filter,
    /// drawn by the same shader. Heard from the next frame on.
    pub fn set_baked_filter(&mut self, stated: tuile_atmosphere::baked::BakedFilter) {
        self.sky.set_baked_filter(stated);
    }

    /// The uniform the physical atmosphere was last drawn with, as the CPU
    /// wrote it: where the sun and the Moon stood, the air's sphere, the
    /// stars. Its light is made on the GPU ([`Self::read_sky_light`]).
    pub fn sky_uniform(&self) -> Option<tuile_atmosphere::gpu::AtmosphereUniform> {
        self.sky
            .is_on()
            .then_some(self.sky.atmosphere.frame_uniform)
    }

    /// The light the physical atmosphere was last drawn with, as the GPU
    /// made it, read back — blocking: for a test, a trace or an instrument,
    /// never a frame's loop. None without an atmosphere.
    pub fn read_sky_light(&self, gpu: &GpuContext) -> Option<SkyLightRead> {
        if !self.sky.is_on() {
            return None;
        }
        let read = self.sky.light.read(&gpu.device, &gpu.queue);
        let exposure = read.extra(tuile_atmosphere::frame_light::Extra::Exposure);
        Some(SkyLightRead {
            uniform: read.over(self.sky.atmosphere.frame_uniform),
            exposure: exposure[0],
            ev100: exposure[1],
        })
    }

    /// How many times the frame's light was worked out and its sky-view
    /// made since this renderer was built: once a frame each.
    pub fn sky_updates(&self) -> (u64, u64) {
        (self.sky.lights, self.sky.views)
    }

    /// Draws the sky: the air on every line of sight, over the whole picture,
    /// on the far plane and writing no depth — so everything drawn after it
    /// covers it, and nothing a host drew before it is covered. Nothing
    /// without a physical atmosphere ([`Self::set_sky`]): the clear colour
    /// stays.
    pub fn render_sky(&self, pass: &mut wgpu::RenderPass<'_>) {
        if !self.sky.is_on() {
            return;
        }
        pass.set_pipeline(&self.sky_pipeline);
        pass.set_bind_group(0, &self.sky_bg, &[]);
        pass.set_bind_group(1, &self.sky_air_bg, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Replaces the debug line set (e.g. bounding volume edges).
    pub fn set_lines(&mut self, gpu: &GpuContext, vertices: &[LineVertex]) {
        if vertices.is_empty() {
            self.line_buf = None;
            return;
        }
        let buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile lines"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        self.line_buf = Some((buf, vertices.len() as u32));
    }

    /// Draws tiles into the host's pass (the layout's colour and depth). Falls back to fill when wireframe is
    /// requested but unsupported.
    /// Draws a surface **behind** everything, taking no part in depth.
    ///
    /// For the whole-planet shell that guarantees ground is never bare. Drawn
    /// first, it fills the colour buffer where the globe is; every tile drawn
    /// afterwards passes the depth test against a cleared buffer and covers it.
    /// The shell therefore cannot poke through the terrain no matter how coarse
    /// that terrain's triangulation is — which a depth-tested shell did, in
    /// bands of spikes, because a level-2 tile's flat triangles cut a chord
    /// kilometres below the ellipsoid the shell was following.
    /// Draws ancestors standing in for ground that is not their own, after the
    /// surfaces that own theirs.
    ///
    /// **One that is the only surface on its ground is drawn as ground**: by
    /// depth, which it writes. That is every ancestor cut to what is missing
    /// (`tuile_core::stitch::plan_cut`), or with nothing finer drawn within
    /// it. Nothing is there for it to paint over, and what is behind it must
    /// be hidden: the mark says which pixels owned ground took, not which
    /// ground, and an ancestor kept out of all of them let a valley be seen
    /// through the mountain in front of it, in holes with straight tile edges.
    ///
    /// **The others share their ground** with finer tiles (a mesh the stitch
    /// cannot cut, or a pump that stitches nothing): kept out of every pixel
    /// owned, testing depth and never writing it. Both halves matter and each
    /// was got wrong once:
    ///
    /// - drawn with the shell, taking no part in depth, a fallback paints
    ///   through the planet. Not the tile — back-face culling removes that —
    ///   but its **skirt**, which is a vertical wall whose outward face still
    ///   points at the camera from the far side of the globe. On screen: pale
    ///   ribbons crossing the ocean at angles, brightest at the limb.
    /// - writing depth, a fallback blocks the surfaces that own the ground it
    ///   is only borrowing.
    ///
    /// What this does not fix, said plainly: such an ancestor gives way to owned
    /// ground *behind* it too. Neither depth nor the mark can express "lose to
    /// that surface, hide this one".
    pub fn render_fallback<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        tiles: impl Iterator<Item = &'t PreparedTile>,
    ) {
        let ground = self.ground();
        let (alone, sharing): (Vec<_>, Vec<_>) = tiles.partition(|t| t.alone);
        pass.set_stencil_reference(OWNED);
        pass.set_bind_group(0, self.group0(), &[]);
        pass.set_bind_group(3, &self.ground_air_bg, &[]);
        for (pipeline, tiles) in [(&ground.pipeline, alone), (&ground.fallback, sharing)] {
            pass.set_pipeline(pipeline);
            for tile in tiles {
                pass.set_bind_group(1, &tile.tile_bg, &[]);
                for mesh in &tile.meshes {
                    let Some(first) = mesh.material_bgs.first() else {
                        continue;
                    };
                    pass.set_bind_group(2, first, &[]);
                    draw_mesh(pass, &tile.tile_bg, mesh);
                }
            }
        }
    }

    pub fn render_background<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        tiles: impl Iterator<Item = &'t PreparedTile>,
    ) {
        pass.set_stencil_reference(OWNED);
        pass.set_pipeline(&self.ground().background);
        pass.set_bind_group(0, self.group0(), &[]);
        pass.set_bind_group(3, &self.ground_air_bg, &[]);
        for tile in tiles {
            pass.set_bind_group(1, &tile.tile_bg, &[]);
            for mesh in &tile.meshes {
                // First pass only. A backdrop neither writes nor tests depth, so
                // a second pass over it would not be composed on top of the
                // first — it would race it, and the winner would be whichever
                // was submitted last. What is behind everything is drawn once.
                let Some(first) = mesh.material_bgs.first() else {
                    continue;
                };
                pass.set_bind_group(2, first, &[]);
                draw_mesh(pass, &tile.tile_bg, mesh);
            }
        }
    }

    pub fn render<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        tiles: impl Iterator<Item = &'t PreparedTile>,
        wireframe: bool,
    ) {
        let ground = self.ground();
        let (solid, wireframing) = match (wireframe, &ground.wireframe) {
            (true, Some(wf)) => (wf, true),
            _ => (&ground.pipeline, false),
        };
        // Every first pass, then every later one. Grouping by pipeline rather
        // than by mesh is not an optimisation here, it is the correctness: a
        // later pass has to compose over the *finished* solid surface, and a
        // per-mesh interleaving would compose it over whatever happened to be
        // drawn so far — a neighbouring tile's ground, in the worst case.
        pass.set_stencil_reference(OWNED);
        pass.set_pipeline(solid);
        pass.set_bind_group(0, self.group0(), &[]);
        pass.set_bind_group(3, &self.ground_air_bg, &[]);
        let tiles: Vec<&PreparedTile> = tiles.collect();
        for tile in &tiles {
            pass.set_bind_group(1, &tile.tile_bg, &[]);
            for mesh in &tile.meshes {
                let Some(first) = mesh.material_bgs.first() else {
                    continue;
                };
                pass.set_bind_group(2, first, &[]);
                draw_mesh(pass, &tile.tile_bg, mesh);
            }
        }
        // A wireframe is not a surface and has no layers to add; drawing them
        // would fill the lines back in.
        if !wireframing && tiles.iter().any(|t| t.needs_more_passes()) {
            pass.set_pipeline(&ground.layers);
            for tile in &tiles {
                pass.set_bind_group(1, &tile.tile_bg, &[]);
                for mesh in &tile.meshes {
                    for bg in mesh.material_bgs.iter().skip(1) {
                        pass.set_bind_group(2, bg, &[]);
                        draw_mesh(pass, &tile.tile_bg, mesh);
                    }
                }
            }
        }
        // The clouds of these tiles, after every pass of the ground (which
        // shares their group 3 slot): tested against the depth it left, its
        // marks untouched.
        self.points
            .render(pass, self.group0(), tiles.iter().copied());
        // The fields of those clouds, after the points: an ellipse is
        // blended over what is already there, so everything it blends over
        // has to be drawn first.
        self.splats
            .render(pass, self.group0(), tiles.iter().copied());
        if let Some((buf, count)) = &self.line_buf {
            pass.set_pipeline(&self.lines);
            pass.set_bind_group(0, self.group0(), &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..*count, 0..1);
        }
    }

    /// Whether the ground drawn is cut where the replacing surface stands
    /// ([`PreparedTile::open_under`] on every tile of it): the two are then
    /// told apart by depth, the ground in front of the surface hiding it.
    /// Call it once they are open: what cuts them is on the GPU when it
    /// returns, for this frame and for its sun's maps.
    pub fn set_ground_cut(&self, gpu: &GpuContext, cut: bool) {
        gpu.flush_uploads();
        self.ground_cut
            .store(cut, std::sync::atomic::Ordering::Relaxed);
    }

    /// Draws a surface that replaces the ground where it is drawn: its tiles,
    /// then its stand-ins where none of them reached. Before the ground, so
    /// the ground keeps out of every pixel it took — see `REPLACED`.
    pub fn render_replacing<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        tiles: impl Iterator<Item = &'t PreparedTile>,
        fallback: impl Iterator<Item = &'t PreparedTile>,
    ) {
        let cut = self.ground_cut.load(std::sync::atomic::Ordering::Relaxed);
        pass.set_stencil_reference(if cut { SURFACE } else { OWNED | REPLACED });
        pass.set_bind_group(0, self.group0(), &[]);
        pass.set_bind_group(3, &self.ground_air_bg, &[]);
        let tiles: Vec<&PreparedTile> = tiles.collect();
        let fallback: Vec<&PreparedTile> = fallback.collect();
        for (pipeline, tiles) in [
            (&self.ground().replacing, &tiles),
            (&self.ground().replacing_fallback, &fallback),
        ] {
            pass.set_pipeline(pipeline);
            for tile in tiles.iter().copied() {
                pass.set_bind_group(1, &tile.tile_bg, &[]);
                for mesh in &tile.meshes {
                    // A mesh of its own carries its own pictures: one pass.
                    let Some(first) = mesh.material_bgs.first() else {
                        continue;
                    };
                    pass.set_bind_group(2, first, &[]);
                    draw_mesh(pass, &tile.tile_bg, mesh);
                }
            }
        }
        // Their clouds: a cloud stamps no mark, so the ground is drawn
        // around and under its points, which win or lose against it by
        // depth alone — a cloud never makes the ground vanish.
        self.points
            .render(pass, self.group0(), tiles.iter().chain(&fallback).copied());
        self.splats
            .render(pass, self.group0(), tiles.iter().chain(&fallback).copied());
    }

    /// [`TileRenderer::paint`], with a surface that replaces the ground
    /// where it is drawn — a 3D Tiles mesh over a globe — between the
    /// backdrop and the ground: `replacing` its tiles, `replacing_fallback`
    /// the ancestors standing in for those not ready.
    ///
    /// The order is the guarantee once more. Drawn after the backdrop, the
    /// replacing surface covers it; drawn before the ground, it is never
    /// fought for a pixel — the ground keeps out of every pixel it took and
    /// covers every pixel it left, so where it has nothing yet the globe is
    /// there as it would be without it.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_replacing<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        backdrop: impl Iterator<Item = &'t PreparedTile>,
        replacing: impl Iterator<Item = &'t PreparedTile>,
        replacing_fallback: impl Iterator<Item = &'t PreparedTile>,
        tiles: impl Iterator<Item = &'t PreparedTile>,
        fallback: impl Iterator<Item = &'t PreparedTile>,
        overlay: Option<&crate::overlay::OverlayRenderer>,
        wireframe: bool,
    ) {
        self.render_sky(pass);
        self.render_background(pass, backdrop);
        self.render_replacing(pass, replacing, replacing_fallback);
        self.render(pass, tiles, wireframe);
        self.render_fallback(pass, fallback);
        if let Some(overlay) = overlay {
            overlay.render(pass);
        }
    }

    /// The whole scene, in the order it has to go in.
    ///
    /// The order **is** the guarantee, and that is why it lives here instead of
    /// in each host. The backdrop is drawn first and without touching depth, so
    /// the selection always covers it and no frame can show bare ground; the
    /// overlay is drawn last into the same colour attachment, so a control is
    /// always on top and shares no depth with the globe.
    ///
    /// Left to the host, this was a sequence of four calls with the reason for
    /// their order written in a comment beside them — which is exactly the kind
    /// of instruction a second host reimplements in a different order without
    /// ever seeing the comment. `CLAUDE.md` calls black ground the one forbidden
    /// output; this is the smallest shape that makes the ordering part of the
    /// signature rather than part of the folklore.
    ///
    /// `backdrop` is whatever should sit behind the selection — a whole-planet
    /// shell, a complete coarse level, both, or nothing at all. What goes in it
    /// is the host's choice; that it is drawn *first and depthless* is not.
    pub fn paint<'t>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        backdrop: impl Iterator<Item = &'t PreparedTile>,
        tiles: impl Iterator<Item = &'t PreparedTile>,
        fallback: impl Iterator<Item = &'t PreparedTile>,
        overlay: Option<&crate::overlay::OverlayRenderer>,
        wireframe: bool,
    ) {
        // After the tiles that own their ground, so it is occluded by them —
        // see `render_fallback`.
        self.paint_replacing(
            pass,
            backdrop,
            std::iter::empty(),
            std::iter::empty(),
            tiles,
            fallback,
            overlay,
            wireframe,
        );
    }
}

/// The depth texture of the sun's maps, one a layer: drawn into by the sun's
/// passes, read by the ground. OpenGL takes a texture of one layer for one
/// without layers, which the ground's binding is not: two there at the least.
fn shadow_texture(gpu: &GpuContext, size: ShadowMapSize, label: &str) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.side,
            height: size.side,
            depth_or_array_layers: if crate::context::on_opengl(&gpu.device) {
                size.maps.max(2)
            } else {
                size.maps
            },
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: SHADOW_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

/// The sun's maps as the ground reads them, all of them.
fn shadow_layers(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

/// One of the sun's maps, as its pass draws it.
fn shadow_layer(texture: &wgpu::Texture, layer: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2),
        base_array_layer: layer,
        array_layer_count: Some(1),
        ..Default::default()
    })
}

/// Group 0 of the ground: the view, the sea and the sun's uniforms, and —
/// where the context binds one ([`crate::context::shadow_unit`]) — the sun's
/// map and its comparison sampler, then a host's paint
/// ([`crate::context::paint_unit`]).
fn view_bind_group(
    gpu: &GpuContext,
    [view, sea, sun]: [&wgpu::Buffer; 3],
    shadow: Option<(&wgpu::TextureView, &wgpu::Sampler)>,
    paint: Option<&Paint>,
) -> wgpu::BindGroup {
    let mut entries = vec![
        wgpu::BindGroupEntry {
            binding: 0,
            resource: view.as_entire_binding(),
        },
        wgpu::BindGroupEntry {
            binding: 1,
            resource: sea.as_entire_binding(),
        },
        wgpu::BindGroupEntry {
            binding: crate::context::SUN_MAP_BINDING,
            resource: sun.as_entire_binding(),
        },
    ];
    if let Some((map, sampler)) = shadow {
        entries.extend([
            wgpu::BindGroupEntry {
                binding: crate::context::SUN_MAP_BINDING + 1,
                resource: wgpu::BindingResource::TextureView(map),
            },
            wgpu::BindGroupEntry {
                binding: crate::context::SUN_MAP_BINDING + 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ]);
    }
    if let Some(paint) = paint {
        entries.extend([
            wgpu::BindGroupEntry {
                binding: crate::context::PAINT_BINDING,
                resource: paint.uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: crate::context::PAINT_BINDING + 1,
                resource: wgpu::BindingResource::TextureView(&paint.sheets.view),
            },
        ]);
    }
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tuile view"),
        layout: &gpu.view_bgl,
        entries: &entries,
    })
}

/// The colours a host lays over the ground ([`GroundPaint`]), where the
/// stage binds them.
const PAINT_BINDINGS: &str = include_str!("ground_paint.wgsl");

/// How far up the sun's rays stands what shades a point: the mean distance,
/// in metres, of what the map holds before it around its place, 0 where
/// there is nothing. Read as plain depths ([`SunMaps::Read`]).
const SUN_BLOCKER: &str = "\
const SUN_SEARCH_TAPS: u32 = 12u;
fn sun_blocker(i: u32, uv: vec2f, z: f32, shape: vec4f) -> f32 {
    let side = i32(sun_map.shadow.z);
    var gap = 0.0;
    var found = 0.0;
    for (var k = 0u; k < SUN_SEARCH_TAPS; k++) {
        let to = vec2i(floor(uv * sun_map.shadow.z + sun_tap(k, SUN_SEARCH_TAPS) * 0.6 * PENUMBRA_MOST));
        let held = textureLoad(shadow_map, clamp(to, vec2i(0), vec2i(side - 1)), i, 0);
        if (held < z) { gap += z - held; found += 1.0; }
    }
    return gap / max(found, 1.0) * shape.y;
}";

/// Every edge as crisp as the map: see [`SUN_BLOCKER`].
const SUN_NO_BLOCKER: &str = "\
fn sun_blocker(i: u32, uv: vec2f, z: f32, shape: vec4f) -> f32 {
    return 0.0;
}";

/// The ground shader, assembled from its three parts and sized for `slots`
/// imagery layers.
///
/// `slots` is what the device said it would bind, passed through
/// [`tuile_core::raster::imagery_slots`] — not a number anyone wrote down. It
/// decides three things that must agree exactly, and this is the only place all
/// three are stated: the length of the uniform array, how many textures are
/// declared, and how many are sampled. A shader that declares more than the
/// bind-group layout binds fails validation; one that samples fewer than it
/// declares loses its finest layers silently, at exactly the tiles that straddle
/// worst.
///
/// Public so a test — or a translator aiming at another shading language — can
/// ask for exactly what the backend compiles, rather than reassembling it and
/// hoping the order matches.
///
/// Without the sea, `sea_here` answers no water at once and the sea's surface
/// is not in the fragment stage at all: what a renderer draws with while no
/// sea is set ([`GpuContext::with_ground_without_sea`]). The bindings are
/// the same, so are the pipeline layouts.
///
/// With `sun_maps` bound, the ground reads them ([`SunMaps`]); without, it
/// declares neither maps nor sampler — not a texture unit more than the
/// imagery's — and every fragment is in the sun.
pub fn ground_wgsl(slots: u32, with_sea: bool, sun_maps: SunMaps, paint: PaintSheets) -> String {
    let air = format!(
        "{}{}\n{}\n{}",
        tuile_atmosphere::hillaire::wgsl_bindings(3),
        tuile_atmosphere::hillaire::WGSL,
        tuile_atmosphere::gpu::SEEN_WGSL,
        tuile_atmosphere::gpu::aerial_wgsl(),
    );
    let mut bindings = String::from("struct ImageryUniform {\n");
    // Two vec4 per slot: coverage, then placement. One array rather than an
    // array of structs, because that is the layout with no padding to reason
    // about — see `tuile_core::raster::imagery_layer_table`, which packs it.
    bindings.push_str(&format!("    layers: array<vec4f, {}>,\n", 2 * slots));
    // Then the slots' crossfade weights, four to a vec4
    // (`tuile_core::raster::opacity_table`).
    bindings.push_str(&format!(
        "    fade: array<vec4f, {}>,\n}}\n",
        tuile_core::raster::opacity_lanes(slots)
    ));
    bindings.push_str("@group(2) @binding(3) var<uniform> imagery: ImageryUniform;\n");
    bindings.push_str(&format!(
        "@group(2) @binding({}) var sea_tex: texture_2d<f32>;\n",
        crate::context::SEA_BINDING
    ));
    let mut samples = String::new();
    for slot in 0..slots {
        bindings.push_str(&format!(
            "@group(2) @binding({}) var img{slot}: texture_2d<f32>;\n",
            crate::context::IMAGERY_BINDING_0 + slot
        ));
        samples.push_str(&format!(
            "    ground = layer(ground, img{slot}, in.uv, {slot}u);\n"
        ));
    }
    // The sea's uniform sits beside the view in group 0, its surface after
    // the air: `fs_main` draws it where a tile's sea texture says water.
    let sea = format!("{}{}", tuile_sea::wgsl_bindings(0, 1), tuile_sea::WGSL);
    format!(
        "{}\n{}\n{}\n{air}\n{sea}\n{}",
        tuile_core::raster::WGSL,
        tuile_core::stitch::WGSL,
        tuile_atmosphere::WGSL,
        include_str!("shader.wgsl")
            .replace(
                "/*STITCH_ROWS_TWICE*/",
                &(2 * crate::prepare::STITCH_ROWS).to_string()
            )
            .replace("/*STITCH_ROWS*/", &crate::prepare::STITCH_ROWS.to_string())
            .replace(
                "/*STITCH_BAND*/",
                &format!("{:?}", tuile_core::stitch::BAND)
            )
            .replace("/*SUN_MAPS*/", &SUN_MAPS.to_string())
            .replace(
                "/*ANISOTROPY*/",
                &format!("{:?}", f32::from(crate::context::ANISOTROPY)),
            )
            .replace(
                "/*SUN_BLOCKER*/",
                match sun_maps {
                    SunMaps::Read => SUN_BLOCKER,
                    SunMaps::Compared | SunMaps::Unbound => SUN_NO_BLOCKER,
                },
            )
            .replace("//#IMAGERY_BINDINGS", &bindings)
            .replace(
                "//#PAINT_BINDINGS",
                match paint {
                    PaintSheets::Bound => PAINT_BINDINGS,
                    PaintSheets::Unbound => "",
                },
            )
            .replace(
                "//#PAINTED",
                match paint {
                    PaintSheets::Bound =>
                        "albedo = vec4f(painted(albedo.rgb, in.world), albedo.a);",
                    PaintSheets::Unbound => "",
                },
            )
            .replace(
                "//#SHADOW_BINDINGS",
                if sun_maps.bound() {
                    "@group(0) @binding(3) var shadow_map: texture_depth_2d_array;\n\
                     @group(0) @binding(4) var shadow_samp: sampler_comparison;"
                } else {
                    ""
                },
            )
            .replace(
                "//#SHADOW_COMPARE",
                if sun_maps.bound() {
                    "return textureSampleCompareLevel(shadow_map, shadow_samp, uv, i, depth);"
                } else {
                    "return 1.0;"
                },
            )
            .replace("//#IMAGERY_SAMPLES", samples.trim_start())
            .replace(
                "//#SEA_HERE",
                if with_sea {
                    ""
                } else {
                    "if (true) { return vec4f(0.0); }"
                }
            ),
    )
}

/// The sky's own uniform: its inverse projection and a star's size.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SkyUniform {
    inverse_view_proj: [f32; 16],
    stars: [f32; 4],
}

impl Default for SkyUniform {
    fn default() -> Self {
        Self {
            inverse_view_proj: Mat4::IDENTITY.to_cols_array(),
            stars: [0.0; 4],
        }
    }
}

/// The sky shader: the atmosphere's bindings (group 1), its WGSL, then the
/// sky's own pass, drawn at `far_depth` — the far plane of the target's
/// depth convention.
///
/// Public for the same reason as the ground's shader: a test, or a translator,
/// asks for exactly what the backend compiles.
pub fn sky_wgsl(far_depth: f32) -> String {
    format!(
        "{}{}\n{}\n{}",
        tuile_atmosphere::hillaire::wgsl_bindings(1),
        tuile_atmosphere::hillaire::WGSL,
        tuile_atmosphere::gpu::SEEN_WGSL,
        include_str!("sky.wgsl").replace("/*SKY_DEPTH*/", &format!("{far_depth:?}")),
    )
}

/// The light a frame of the physical atmosphere was drawn with, read back
/// from the GPU ([`TileRenderer::read_sky_light`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyLightRead {
    /// The frame's uniform, its light as the GPU made it.
    pub uniform: tuile_atmosphere::gpu::AtmosphereUniform,
    /// The exposure's linear multiplier, every light pre-exposed by it.
    pub exposure: f32,
    /// The EV100 the camera metered.
    pub ev100: f32,
}

/// Draws `mesh` with the material bound: whole, placed by its tile's
/// `tile_bg`, or as the pieces of a cut, each placed by its own — the
/// tile's bind group bound again after, for the meshes that follow.
fn draw_mesh(
    pass: &mut wgpu::RenderPass<'_>,
    tile_bg: &wgpu::BindGroup,
    mesh: &crate::prepare::PreparedMesh,
) {
    let pieces = !mesh.pieces.is_empty();
    for (bg, vertices, indices, count) in mesh.draws(tile_bg) {
        if pieces {
            pass.set_bind_group(1, bg, &[]);
        }
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..count, 0, 0..1);
    }
    if pieces {
        pass.set_bind_group(1, tile_bg, &[]);
    }
}
