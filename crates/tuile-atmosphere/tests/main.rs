// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The integration tests of `tuile-atmosphere`, built as one test binary.
//!
//! Each `tests/<name>.rs` below used to be a test binary of its own, which
//! linked the whole dependency graph again: across the workspace that made
//! the CI's test archive weigh gigabytes. They are modules of this binary
//! now. nextest still runs every test in its own process; a test's name
//! starts with its file's (`<name>::...`). A new test file is declared
//! here, or it is never compiled (`autotests = false` in Cargo.toml):
//! `scripts/check-test-modules.py` fails the `static` job on a file
//! declared nowhere.

mod aerial_table;
mod air_defaults;
mod air_floor_seen;
mod air_grade;
mod disc_over_aureole;
mod disc_seen;
mod earth_from_far_measure;
mod frame_light;
mod moon_seen;
mod night_ground_printed;
mod night_lights;
mod refraction_field;
mod sky_view_passes;
mod stars_seen;
mod tone_seen;
mod towns;
mod veil_seen;
