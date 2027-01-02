// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every shader of the interactive path, held to WebGL2.
//!
//! A browser without WebGPU runs this renderer on wgpu's GL backend, which
//! translates WGSL to GLSL ES 3.00 and runs it under WebGL2's limits. Nothing
//! on a desktop exercises that translation, so a shader that leaves it — a
//! storage buffer, a compute stage, one sampler too many — would compile and
//! render everywhere a developer looks and fail only in someone's browser.
//!
//! So each module is parsed, validated with no optional capability at all,
//! and written out as GLSL ES 3.00 for WebGL, entry point by entry point; and
//! the ground shader at the slot budget a WebGL2 device reports is held to
//! WebGL2's sixteen texture units per fragment stage.

use crate::ground_paint::PaintSheets;

/// The texture units a WebGL2 fragment stage is guaranteed: `MAX_TEXTURE_IMAGE_UNITS`.
const WEBGL2_TEXTURE_UNITS: u32 = 16;

/// Parses, validates and translates `source` for WebGL2; returns the GLSL of
/// each entry point.
fn webgl2(name: &str, source: &str) -> Vec<String> {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(source)));
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .unwrap_or_else(|e| {
        panic!(
            "{name} needs more than WebGL2 offers: {}",
            e.emit_to_string(source)
        )
    });
    let options = naga::back::glsl::Options {
        version: naga::back::glsl::Version::Embedded {
            version: 300,
            is_webgl: true,
        },
        ..Default::default()
    };
    assert!(!module.entry_points.is_empty(), "{name}: no entry point");
    module
        .entry_points
        .iter()
        .map(|entry| {
            assert_ne!(
                entry.stage,
                naga::ShaderStage::Compute,
                "{name}: a compute stage cannot run on WebGL2"
            );
            let pipeline = naga::back::glsl::PipelineOptions {
                shader_stage: entry.stage,
                entry_point: entry.name.clone(),
                multiview: None,
            };
            let mut glsl = String::new();
            naga::back::glsl::Writer::new(
                &mut glsl,
                &module,
                &info,
                &options,
                &pipeline,
                naga::proc::BoundsCheckPolicies::default(),
            )
            .and_then(|mut writer| writer.write().map(|_| ()))
            .unwrap_or_else(|e| panic!("{name}/{}: not GLSL ES 3.00: {e}", entry.name));
            glsl
        })
        .collect()
}

/// The ground shader, at every slot budget a device can produce — the WebGL2
/// one included — the overlay, and the wireframe lines.
#[test]
fn every_viewer_shader_runs_on_webgl2() {
    for slots in [
        tuile_core::raster::MIN_IMAGERY_SLOTS,
        webgl2_slots(),
        tuile_core::raster::USEFUL_IMAGERY_SLOTS,
    ] {
        // Without the sea's code, what a host that states no sea draws
        // with, and with it.
        for with_sea in [false, true] {
            webgl2(
                &format!("ground ({slots} slots, sea {with_sea})"),
                &crate::renderer::ground_wgsl(
                    slots,
                    with_sea,
                    crate::context::SunMaps::Unbound,
                    PaintSheets::Unbound,
                ),
            );
        }
    }
    webgl2("overlay", include_str!("overlay.wgsl"));
    // A stencil-less host's depth, into tuile's companion and back: one
    // sample a pixel there, `frag_depth` written from a depth texture.
    webgl2("depth crossing", &crate::host::crossing_wgsl(false));
    webgl2("lines", include_str!("lines.wgsl"));
    // Point clouds: instanced squares, sized in the vertex stage — WebGL2
    // draws them as WebGPU does, a point primitive being one pixel.
    webgl2("points", crate::points::points_wgsl());
    // The physical atmosphere: the sky past the ground, in either depth
    // convention, and its sky-view tables drawn by a render pass — WebGL2
    // has no compute to make them in.
    webgl2("sky", &crate::renderer::sky_wgsl(1.0));
    webgl2("sky (reverse depth)", &crate::renderer::sky_wgsl(0.0));
    webgl2(
        "sky view",
        &format!(
            "@group(0) @binding(0) var<uniform> atmosphere: Atmosphere;\n\
             @group(0) @binding(1) var transmittance_lut: texture_2d<f32>;\n\
             @group(0) @binding(2) var multi_scattering_lut: texture_2d<f32>;\n\
             @group(0) @binding(6) var irradiance_lut: texture_2d<f32>;\n\
             @group(0) @binding(7) var night_lights_lut: texture_2d<f32>;\n\
             @group(0) @binding(8) var lut_sampler: sampler;\n\
             @group(0) @binding(9) var star_table: texture_2d<f32>;\n\
             {}\n{}\n{}",
            tuile_atmosphere::hillaire::WGSL,
            tuile_atmosphere::gpu::SKY_VIEW_WGSL,
            tuile_atmosphere::gpu::SKY_VIEW_RENDER_WGSL
        ),
    );
    // The aerial table, made every frame, drawn by a render pass: the
    // ground reads its air from it.
    webgl2(
        "aerial table",
        &tuile_atmosphere::gpu::aerial_table_source(tuile_atmosphere::gpu::SkyViewPass::Render),
    );
    // The frame's light, made every frame, drawn by two render passes.
    webgl2(
        "frame light",
        &tuile_atmosphere::frame_light::wgsl(tuile_atmosphere::gpu::SkyViewPass::Render),
    );
    // The local tone: the grid's four passes and the picture through it,
    // fragment passes all, where the device draws float targets
    // (`EXT_color_buffer_float`).
    webgl2(
        "local tone grid",
        &[
            tuile_atmosphere::tone_gpu::WGSL,
            tuile_atmosphere::tone_gpu::PASSES_WGSL,
        ]
        .concat(),
    );
    webgl2(
        "local tone picture",
        &[tuile_atmosphere::tone_gpu::WGSL, crate::tone::PICTURE].concat(),
    );
    // A host's shapes in the world, with the light it shares with the film:
    // the same text the film compiles, so a WebGL2 browser draws the HUD.
    webgl2(
        "world overlay",
        &[
            tuile_overlay::gpu::LIGHT_WGSL,
            include_str!("world_overlay.wgsl"),
        ]
        .concat(),
    );
}

/// The imagery slots a WebGL2 device gets: its units, less the physical
/// atmosphere's tables, as [`crate::GpuContext::new`] counts them.
fn webgl2_slots() -> u32 {
    tuile_core::raster::imagery_slots(WEBGL2_TEXTURE_UNITS - tuile_atmosphere::gpu::GROUND_TEXTURES)
}

/// At the budget WebGL2 reports, the ground's fragment stage fits the
/// texture units WebGL2 guarantees: the imagery slots, the tile's own base
/// colour and the atmosphere's tables, each a sampler of its own once
/// translated.
#[test]
fn the_ground_fits_webgl2_texture_units() {
    let slots = webgl2_slots();
    // WebGL2 has no unit to spare for the sun's map: its ground is built
    // without it.
    assert!(!crate::context::shadow_unit(WEBGL2_TEXTURE_UNITS, slots));
    let glsl = webgl2(
        "ground",
        &crate::renderer::ground_wgsl(
            slots,
            true,
            crate::context::SunMaps::Unbound,
            PaintSheets::Unbound,
        ),
    );
    let samplers = fragment_samplers(&glsl);
    assert!(
        samplers <= WEBGL2_TEXTURE_UNITS,
        "{samplers} samplers in the fragment stage; WebGL2 guarantees {WEBGL2_TEXTURE_UNITS}"
    );
    assert!(samplers > slots, "every imagery slot is a sampler");
}

/// Of a translated module's stages, the samplers of the one that binds the
/// most: the fragment's. A shadow sampler counts: `sampler2DShadow` starts
/// as `sampler2D` does.
fn fragment_samplers(glsl: &[String]) -> u32 {
    glsl.iter()
        .map(|stage| stage.matches("uniform highp sampler2D").count() as u32)
        .max()
        .expect("a stage")
}

/// **The sun's map costs one texture unit, and never an imagery slot.**
/// WebGL2 and the WebGPU baseline (16 units) keep every slot they had and
/// get no shadow binding; a stage with units beyond the imagery's ceiling
/// (Metal's 128) binds the map with exactly one sampler more, at the same
/// imagery slots.
#[test]
fn the_suns_map_takes_a_spare_unit_never_an_imagery_slot() {
    for units in [WEBGL2_TEXTURE_UNITS, 16] {
        let slots =
            tuile_core::raster::imagery_slots(units - tuile_atmosphere::gpu::GROUND_TEXTURES);
        assert_eq!(
            slots,
            webgl2_slots(),
            "{units} units: the imagery's slots as before"
        );
        assert!(!crate::context::shadow_unit(units, slots), "{units} units");
    }
    let units = 128;
    let slots = tuile_core::raster::imagery_slots(units - tuile_atmosphere::gpu::GROUND_TEXTURES);
    assert_eq!(slots, tuile_core::raster::USEFUL_IMAGERY_SLOTS);
    assert!(crate::context::shadow_unit(units, slots));
    let without = fragment_samplers(&webgl2(
        "ground, no map",
        &crate::renderer::ground_wgsl(
            slots,
            true,
            crate::context::SunMaps::Unbound,
            PaintSheets::Unbound,
        ),
    ));
    let with = fragment_samplers(&webgl2(
        "ground, the map",
        &crate::renderer::ground_wgsl(
            slots,
            true,
            crate::context::SunMaps::Compared,
            PaintSheets::Unbound,
        ),
    ));
    assert_eq!(
        with,
        without + crate::context::SHADOW_TEXTURES,
        "the map's cost, stated"
    );
    // A host's paint takes the next one, and only where there is one.
    assert!(!crate::context::paint_unit(16, webgl2_slots()));
    assert!(crate::context::paint_unit(units, slots));
    let painted = fragment_samplers(&webgl2(
        "ground, painted",
        &crate::renderer::ground_wgsl(
            slots,
            true,
            crate::context::SunMaps::Compared,
            PaintSheets::Bound,
        ),
    ));
    assert_eq!(
        painted,
        with + crate::context::PAINT_TEXTURES,
        "the paint's cost, stated"
    );
}
