// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod artifacts;
mod camera;
mod cursor;
pub mod drape;
pub mod from_store;
pub mod ground;
mod look;
pub mod make;
mod mesh;
mod overlay;
pub mod parts;
mod ranges;
pub mod scene;
pub mod smoothing;
mod stereo;
pub mod stitching;
mod survey;

pub use camera::{clearance, FrameCamera, NearMesh, NEAR_FLOOR, NEAR_FRACTION};
pub use cursor::{
    by_layer, referred, store_tiles, Cursor, FilmError, FrameDiff, LayerTiles, StoreAt, TileKey,
};
pub use look::{FrameAir, FrameGrade, FrameLight, Haze, HazeAt, Imagery, Look};
pub use mesh::{texture, texture_of_span, Mesh};
pub use overlay::{
    extension_view, GroundedMesh, HeightReference, OverlayBlend, OverlayCamera, OverlayDepth,
    OverlayEyes, OverlayMesh, OverlayShadow, Overlays, Picture, Placement, Placer,
    MIN_SHADOW_TEXELS,
};
pub use ranges::{block_plan, coalesce, file_reads, Fetch};
pub use scene::{Hosted, SceneFilm, SceneOverlays, SceneSource, SceneSources, SceneTileset};
pub use stereo::{
    pack_i420, pack_rgba, Convergence, Eye, EyePair, Packing, Stereo, StereoError,
    DEFAULT_DIVERGENCE, MAX_DIVERGENCE,
};
pub use survey::{cameras, frame_tiles, CameraSample, TileInfo};
pub use tuile_atmosphere::{AtmosphereParams, ReferenceIllumination};
pub use tuile_pack::{
    blob_start, fb, refs_of, BakedView, Content, Fnv1a, ImageryPlacement, Pack, PackError,
    StoreTile, TileRefs, PREAMBLE,
};
