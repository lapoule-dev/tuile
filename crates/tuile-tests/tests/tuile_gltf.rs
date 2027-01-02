// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `tuile-gltf`'s integration tests, compiled into tuile-tests' one binary. Each
//! file stays in `crates/tuile-gltf/tests`; `tuile-gltf` keeps the
//! target with `test = false`, so `cargo test -p tuile-gltf --test <name>` still
//! builds its own binary when you work on that crate alone.

#[path = "../../tuile-gltf/tests/main.rs"]
mod integration;
#[path = "../../tuile-gltf/tests/loop_instruments.rs"]
mod loop_instruments;
