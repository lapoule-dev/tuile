// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The integration tests of `tuile-gltf`, built as one test binary.
//!
//! Each `tests/<name>.rs` below is a module of this binary rather than a
//! binary of its own: a binary apiece links the whole dependency graph again,
//! which across the workspace made the CI's test archive weigh gigabytes.
//! nextest still runs every test in its own process; a test's name starts
//! with its file's (`<name>::...`). A new test file is declared here, or it
//! is never compiled (`autotests = false` in Cargo.toml):
//! `scripts/check-test-modules.py` fails the `static` job on a file declared
//! nowhere.

mod decode;
mod gltf_2_1;
mod gltf_2_1_conformance;
mod gltf_textures;
mod gltf_textures_demo;
mod points;
