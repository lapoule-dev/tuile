// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The integration tests of `tuile-core`, built as one test binary.
//!
//! Each `tests/<name>.rs` below used to be a test binary of its own, which
//! linked the whole dependency graph again: across the workspace that made
//! the CI's test archive weigh gigabytes. They are modules of this binary
//! now. nextest still runs every test in its own process; a test's name
//! starts with its file's (`<name>::...`). A new test file is declared
//! here, or it is never compiled (`autotests = false` in Cargo.toml):
//! `scripts/check-test-modules.py` fails the `static` job on a file
//! declared nowhere.
//!
//! The test binaries of their own, declared in Cargo.toml: `budget_imagery`.

mod gltf_2_1;
mod gltf_2_1_conformance;
mod gltf_textures;
mod gltf_textures_demo;
mod loop_instruments;
mod the_frame_does_not_collapse;
