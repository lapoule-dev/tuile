// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The integration tests of `tuile-terrain`, built as one test binary.
//!
//! Each `tests/<name>.rs` below used to be a test binary of its own, which
//! linked the whole dependency graph again: across the workspace that made
//! the CI's test archive weigh gigabytes. They are modules of this binary
//! now. nextest still runs every test in its own process; a test's name
//! starts with its file's (`<name>::...`). A new test file is declared
//! here, or it is never compiled (`autotests = false` in Cargo.toml):
//! `scripts/check-test-modules.py` fails the `static` job on a file
//! declared nowhere.

use tuile_terrain_fixtures::reliefs;

mod cut_on_the_globe;
mod horizon;
mod no_ray_passes;
mod reach;
mod relief_detail;
