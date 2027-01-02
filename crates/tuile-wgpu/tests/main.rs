// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The integration tests of `tuile-wgpu`, built as one test binary.
//!
//! Each `tests/<name>.rs` below used to be a test binary of its own, which
//! linked the whole dependency graph again: across the workspace that made
//! the CI's test archive weigh gigabytes. They are modules of this binary
//! now. nextest still runs every test in its own process; a test's name
//! starts with its file's (`<name>::...`). A new test file is declared
//! here, or it is never compiled (`autotests = false` in Cargo.toml):
//! `scripts/check-test-modules.py` fails the `static` job on a file
//! declared nowhere.

mod support;

mod backdrop;
mod batched_uploads;
mod close_to_the_ground;
mod codecs_decode;
mod compressed_imagery;
mod covering_surfaces;
mod drawn_surface;
mod eager_batches;
mod fallback;
mod fast_zoom_never_empties;
mod frame_attachments;
mod frame_signals;
mod ground_light_record;
mod headless;
mod host_targets;
mod imagery_crossfade;
mod imagery_passes;
mod local_tone_frame;
mod no_black_ground;
mod no_seams;
mod no_two_surfaces;
mod overlay;
mod picture_passes;
mod picture_revision;
mod point_cloud;
mod polar_cap;
mod readback_ring;
mod replacing_surface;
mod sea;
mod sea_bench;
mod sea_derive;
mod sea_session;
mod seam_census;
mod seam_ground_height;
mod shadows;
mod sky;
mod sky_flicker;
mod smooth_shading;
mod splat_picture;
mod tile_outlines;
mod upload_bench;
mod world_overlay;
