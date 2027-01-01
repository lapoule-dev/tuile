// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's run (`docs/23-flight-bench.md`): what joins the
//! headless viewer to the film's encoders, so that neither depends on the
//! other.
//!
//! - [`capture`]: every frame the run draws, encoded into `frames.mp4`
//!   while it is drawn, sample `n` being drawn frame `n`.
//! - [`check`]: the checker, which writes `/anomalies`, the summary and
//!   the completed manifest into a run's session.
//! - [`proto`]: the session's protobuf messages and their schemas.
//! - [`runner`]: one run of a scenario over a corridor, left in a store as
//!   one `session.mcap` (`tuile-bench-run run`).
//! - [`session`]: a recorded session written again with records added.
//! - [`video`]: the run's film as the session's `/video` topic.

pub mod capture;
pub mod check;
pub mod proto;
pub mod runner;
pub mod session;
pub mod video;

pub use capture::{agree, EncodeSettings, Encoder, EncoderSink, Reports};
