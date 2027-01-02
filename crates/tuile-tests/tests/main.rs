// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The workspace's integration tests, built as ONE test binary (Cargo.toml
//! says why). Each crate's test targets are a module file beside this one,
//! `tuile_<crate>.rs`, which declares them with `#[path]` from the crate's
//! own `tests/`: a test is named `<crate>::<target>::<file>::<test>`, and
//! nextest still runs every test in its own process.
//!
//! A test target added to a gathered crate is declared in its
//! `tuile_<crate>.rs` here and given `test = false` in the crate;
//! `scripts/check-test-modules.py` fails the `static` job otherwise.
//!
//! `dependency_rules` is this binary's own: a test of the workspace rather
//! than of one crate, which reads the members' manifests.

mod dependency_rules;
mod tuile_atmosphere;
mod tuile_bevy;
mod tuile_budget;
mod tuile_budget_sim;
mod tuile_cesium_ion;
mod tuile_core;
mod tuile_extension;
mod tuile_gltf;
mod tuile_ground;
mod tuile_module;
mod tuile_overlay;
mod tuile_planetary;
mod tuile_pnts;
mod tuile_radiometry;
mod tuile_raster;
mod tuile_raster_bake;
mod tuile_scene;
mod tuile_tape;
mod tuile_terrain;
mod tuile_tile_server;
mod tuile_wgpu;
