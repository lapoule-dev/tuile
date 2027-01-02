// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

mod chains;
mod compress;
mod context;
mod encode;
mod frame_timing;
mod ground_paint;
mod ground_pipelines;
mod host;
mod in_place;
mod ops;
mod overlay;
mod paint_sheets;
mod picture_passes;
mod points;
mod prepare;
mod pump;
mod readback;
mod renderer;
mod scene_light;
mod scene_shapes;
mod sea_derive;
mod sky;
mod splats;
mod steep;
mod surface;
mod targets;
mod tone;
mod upload;
#[cfg(test)]
mod webgl2;
mod world_overlay;

pub use compress::{
    adapter_plan, caps_of, compression_named, encode_level_named, encode_reservation, format_name,
    plan_features, plan_for, stored_features, texture_caps, EncodeStats, ImageryCompression,
    DEFAULT_ENCODE_LEVEL, MAX_ENCODE_LEVEL,
};
pub use context::{
    adapter_summary, paint_unit, shadow_unit, switchable_features, AdapterChoice, ContextError,
    GpuContext, ImageryTextures, DEPTH_FORMAT, PAINT_TEXTURES, SAMPLES, SHADOW_TEXTURES,
    TEXTURE_FORMAT,
};
pub use ground_paint::{GroundPaint, PaintRefusal, Sheet, PAINT_SHEETS};
pub use host::{view_proj_from_world, DepthDirection, HostFrame, HostPass, TargetLayout};
pub use ops::UploadOps;
pub use overlay::{OverlayMask, OverlayRenderer, OverlayVertex};
pub use picture_passes::PicturePasses;
pub use points::{points_wgsl, PointSize, PointVertex, PointsFrame, PreparedPoints};
pub use prepare::{
    prepare, prepare_drape, sea_lacking_of, sea_neighbours, Footprint, Levels, PreparedDrape,
    PreparedMesh, PreparedTile, Vertex, STITCH_ROWS,
};
pub use pump::{
    ContentPump, Drawn, FrameUploads, Morphing, PumpTotals, Resolution, SeaPacing,
    LANDING_MORPH_SECONDS, UPLOAD_SHARE_PERMILLE,
};
pub use readback::{MappedFrame, Readback, ReadbackRing};
pub use renderer::{
    sky_wgsl, DayNight, LineVertex, SeaFrame, ShadowFrame, ShadowMapSize, Shadows, SkyLightRead,
    TileRenderer, ViewUniform, SHADOW_TEXEL_BYTES,
};
pub use scene_light::{
    departure_colour, departure_legend, ground_params, ground_view, haze_strength, sky_still,
    Lighting, SceneLight, DEPARTURE_DECADES, DEPARTURE_FLOOR_M, DEPARTURE_ON_IT, DEPARTURE_OVER,
    DEPARTURE_UNDER, GROUND_AMBIENT, HAZE_STRENGTH, SKY_RADIANS_PER_SECOND, SKY_STILL_RADIANS,
    VIEW_DEPARTURE, VIEW_REAL, VIEW_UNLIT,
};
pub use sky::{ecef_of, Atmosphere, AtmosphereConfig, Bodies, Lights, SkyFrame, SkyView};
pub use splats::{splats_wgsl, PreparedSplats, SplatInstance, SplatsFrame};
pub use steep::SteepFaces;
pub use surface::{
    draw_to_surface, draw_to_texture, opaque_alpha, preferred_format, surface_format, After,
    FrameOnSurface, FrameOnTexture, FramePass, Over, Presented, SurfaceFormat, NOTHING_AFTER,
    NOTHING_OVER,
};
pub use targets::FrameTargets;
pub use tone::{is_scene_format, scene_features, scene_format, TonePath};
/// The sky's data and how it is retrieved ([`TileRenderer::sky_data`]).
pub use tuile_atmosphere::data as sky_data;
pub use tuile_core::raster::Pictures;
pub use tuile_core::sun_map::{needed_side, shadow_reach, side_within, SunView};
pub use tuile_extension::gpu::{PassFrame, Waiting};
pub use world_overlay::{Picture, WorldOverlayError, WorldOverlayRenderer, WorldOverlayView};
