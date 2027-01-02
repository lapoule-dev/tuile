// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `tuile-core`'s integration tests, compiled into tuile-tests' one binary. Each
//! file stays in `crates/tuile-core/tests`; `tuile-core` keeps the
//! target with `test = false`, so `cargo test -p tuile-core --test <name>` still
//! builds its own binary when you work on that crate alone.

#[path = "../../tuile-core/tests/budget_imagery.rs"]
mod budget_imagery;
#[path = "../../tuile-core/tests/main.rs"]
mod integration;
#[path = "../../tuile-core/tests/loop_instruments.rs"]
mod loop_instruments;
