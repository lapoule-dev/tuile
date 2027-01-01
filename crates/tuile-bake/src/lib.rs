// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

// The core of a bake: a future, no file, no clock, no thread, no
// environment. It compiles wherever `tuile-core` does. What only the
// machine's shell asks of it — the ground kept, the drawer, the figures of
// its progress — has no caller elsewhere yet.
mod assembly;
mod cancel;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod drawer;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod driver;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod engine;
mod ground;
pub mod hosted;
mod settings;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod shed;
mod stages;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod tile;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod watch;

// Its shell on a machine: a session over tokio, files, sources over HTTP,
// the tile store, and the environment's knobs.
#[cfg(not(target_arch = "wasm32"))]
pub mod addressed;
#[cfg(not(target_arch = "wasm32"))]
pub mod bake;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod by_index_tests;
#[cfg(not(target_arch = "wasm32"))]
pub mod catalogued;
#[cfg(not(target_arch = "wasm32"))]
mod globe;
#[cfg(not(target_arch = "wasm32"))]
pub mod local_store;
#[cfg(not(target_arch = "wasm32"))]
pub mod memory;
pub mod open;
#[cfg(not(target_arch = "wasm32"))]
pub mod packed;
#[cfg(not(target_arch = "wasm32"))]
pub mod progress;
#[cfg(not(target_arch = "wasm32"))]
mod session;
#[cfg(not(target_arch = "wasm32"))]
pub mod settle;
#[cfg(not(target_arch = "wasm32"))]
pub mod substitute;
#[cfg(not(target_arch = "wasm32"))]
pub mod tape;
#[cfg(not(target_arch = "wasm32"))]
pub mod tiles;

pub use assembly::{asset_of_namespace, source_namespace};
pub use cancel::Cancel;
pub use drawer::{GroundDrawer, Held, Selected};
pub use engine::{budget_settings, frame_views, pose_view, GroundMemory, SessionConfig};
pub use settings::Tuning;
pub use stages::{digest_of_scene, PackContent, PackedMirror, SceneName};
pub use tile::{EncodedTexture, Finish, Frame, FrameError, TileGeometry};
/// What a caller already holds, so a bake never fetches it twice. See
/// [`GlobeConfig::held_drape`].
pub use tuile_planetary::HeldDrape;

#[cfg(not(target_arch = "wasm32"))]
pub use globe::{
    duration_or, GlobeConfig, GlobeError, NightSource, ReferenceFetched, ReferenceImagery, Sources,
    SourcesHandle, SubstituteSource, TileCache, BING_AERIAL, CESIUM_WORLD_TERRAIN,
};
#[cfg(not(target_arch = "wasm32"))]
pub use packed::PackedError;
#[cfg(not(target_arch = "wasm32"))]
pub use session::{exact_budget, exact_traversal, Session};
