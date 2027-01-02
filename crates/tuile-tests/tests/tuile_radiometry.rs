// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `tuile-radiometry`'s integration tests, compiled into tuile-tests' one binary. Each
//! file stays in `crates/tuile-radiometry/tests`; `tuile-radiometry` keeps the
//! target with `test = false`, so `cargo test -p tuile-radiometry --test <name>` still
//! builds its own binary when you work on that crate alone.

#[path = "../../tuile-radiometry/tests/pyramid.rs"]
mod pyramid;
