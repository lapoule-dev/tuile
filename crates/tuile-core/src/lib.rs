// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub use tuile_budget as budget;
pub mod content;
pub mod cover;
pub mod determinism;
pub mod drive;
pub mod empty_imagery;
pub mod fade;
pub mod fetch;
pub mod geo;
pub mod ground;
pub mod images;
pub mod implicit;
mod indexed;
pub mod math;
pub mod metrics;
pub mod offload;
pub mod points;
pub mod pose;
pub mod protocol;
pub mod raster;
pub mod report;
pub mod runtime;
pub mod seam;
pub mod smoothing;
pub mod source;
pub mod splat_order;
pub mod splats;
pub mod stack;
pub mod stitch;
pub mod storage;
pub mod stored;
pub mod sun_map;
pub mod surface;
pub mod template;
pub mod texels;
pub mod tile_steps;
pub mod tilejson;
pub mod tiles3d;
pub mod tileset;
pub mod tone;
pub mod traversal;
pub mod unchosen;
pub mod wcs;
pub mod wms;

pub use content::{
    Codecs, ContentCodec, ContentFormat, DecodeContext, DecodedTileContent, Decoding, DrapeContent,
    TileContent,
};
pub use drive::{drive_until_complete, BulkFrame, SceneState};
pub use protocol::{
    ClientMessage, GeometryStream, InProcessStream, ResourceContent, ServerMessage,
};
pub use report::GeometryReport;
pub use runtime::{
    in_process, in_process_composite, in_process_with, Clock, GeometryServer, LoadCancel, LoadDone,
    LoadWatch, SharedMeter,
};
pub use source::{
    Composite, CompositeError, CompositeLoader, CompositeTileTree, DrapeReach, LoadError, Loaded,
    SourceOptions, TileId, TileLoader, TileProperties, TileTree,
};
pub use tiles3d::{SharedTileset, StoredPlanSource, TilesetLoader, TilesetTree};
pub use tileset::Tileset;
pub use traversal::{Config, ViewState};
