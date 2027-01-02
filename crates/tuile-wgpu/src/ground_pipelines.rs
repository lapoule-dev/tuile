// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The ground's pipelines, and what they are made from: kept so that the set
//! with the sea's code can be made the day a host first sets a sea, and not
//! before ([`crate::TileRenderer::set_sea`]).

use crate::context::SunMaps;
use crate::ground_paint::PaintSheets;
use crate::host::DepthDirection;
use crate::prepare::Vertex;
use crate::renderer::{ground_wgsl, OWNED, REPLACED, SURFACE};

/// The pipelines the ground is drawn with: one set a shader module.
pub(crate) struct Ground {
    /// Whether the sea's code is in them.
    pub(crate) with_sea: bool,
    pub(crate) pipeline: wgpu::RenderPipeline,
    /// Draws without touching depth — see [`crate::TileRenderer::render_background`].
    pub(crate) background: wgpu::RenderPipeline,
    /// Redraws geometry the main pipeline already drew, to spend imagery layers
    /// one draw could not bind. See [`crate::TileRenderer::render`].
    pub(crate) layers: wgpu::RenderPipeline,
    /// Draws ancestors standing in for ground that is not theirs: tests depth,
    /// never writes it, drawn last. See `Pass::Fallback`.
    pub(crate) fallback: wgpu::RenderPipeline,
    /// Draws a surface that replaces the ground where it is drawn, and its
    /// stand-ins. See [`REPLACED`] and [`crate::TileRenderer::paint_replacing`].
    pub(crate) replacing: wgpu::RenderPipeline,
    pub(crate) replacing_fallback: wgpu::RenderPipeline,
    pub(crate) wireframe: Option<wgpu::RenderPipeline>,
}

/// The ground's shader, and whether the sea's code is in it.
pub(crate) struct GroundShader {
    pub(crate) module: wgpu::ShaderModule,
    with_sea: bool,
}

/// The ground's shader, with the sea's code or without it.
pub(crate) fn ground_shader(
    device: &wgpu::Device,
    slots: u32,
    with_sea: bool,
    sun_maps: SunMaps,
    sheets: PaintSheets,
) -> GroundShader {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(if with_sea {
            "tuile ground, sea"
        } else {
            "tuile ground"
        }),
        source: wgpu::ShaderSource::Wgsl(ground_wgsl(slots, with_sea, sun_maps, sheets).into()),
    });
    GroundShader { module, with_sea }
}

pub(crate) struct GroundRecipe {
    pub(crate) device: wgpu::Device,
    pub(crate) layout: wgpu::PipelineLayout,
    pub(crate) target_format: wgpu::TextureFormat,
    pub(crate) depth_format: wgpu::TextureFormat,
    pub(crate) direction: DepthDirection,
    pub(crate) samples: u32,
    pub(crate) slots: u32,
    pub(crate) sun_maps: SunMaps,
    pub(crate) sheets: PaintSheets,
}

#[derive(Clone, Copy, PartialEq)]
enum Pass {
    /// Writes depth, tests `Less`, replaces the colour. The scene.
    Solid,
    /// Neither writes nor tests depth. What is behind everything.
    Backdrop,
    /// An ancestor standing in for ground that is not its own, over
    /// ground it shares with finer tiles. One alone on its ground is
    /// drawn as `Solid`: see [`crate::TileRenderer::render_fallback`].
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
        Pass::Fallback => face(wgpu::CompareFunction::Greater, wgpu::StencilOperation::Keep),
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

impl GroundRecipe {
    /// The set with the sea's code in it.
    pub(crate) fn with_sea(&self) -> Ground {
        self.pipelines(&ground_shader(
            &self.device,
            self.slots,
            true,
            self.sun_maps,
            self.sheets,
        ))
    }

    /// One pipeline a way of meeting the depth buffer, from `shader`.
    pub(crate) fn pipelines(&self, source: &GroundShader) -> Ground {
        let shader = &source.module;
        let Self {
            device,
            layout,
            target_format,
            depth_format,
            direction,
            samples,
            ..
        } = self;
        let (target_format, depth_format, direction, samples) =
            (*target_format, *depth_format, *direction, *samples);
        let make_pipeline = |shader: &wgpu::ShaderModule,
                             polygon_mode: wgpu::PolygonMode,
                             kind: Pass| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("tuile tiles"),
                layout: Some(layout),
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
                            Pass::Replacing | Pass::ReplacingFallback => OWNED | REPLACED | SURFACE,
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
                        blend: (kind == Pass::Layers).then_some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let fill = wgpu::PolygonMode::Fill;
        Ground {
            with_sea: source.with_sea,
            pipeline: make_pipeline(shader, fill, Pass::Solid),
            background: make_pipeline(shader, fill, Pass::Backdrop),
            layers: make_pipeline(shader, fill, Pass::Layers),
            fallback: make_pipeline(shader, fill, Pass::Fallback),
            replacing: make_pipeline(shader, fill, Pass::Replacing),
            replacing_fallback: make_pipeline(shader, fill, Pass::ReplacingFallback),
            wireframe: device
                .features()
                .contains(wgpu::Features::POLYGON_MODE_LINE)
                .then(|| make_pipeline(shader, wgpu::PolygonMode::Line, Pass::Solid)),
        }
    }
}
