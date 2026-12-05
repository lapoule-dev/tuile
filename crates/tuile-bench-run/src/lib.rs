// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's run (`docs/23-flight-bench.md`): what joins the
//! headless viewer to the film's encoders, so that neither depends on the
//! other.
//!
//! - [`capture`]: every frame the run draws, encoded into `frames.mp4`
//!   while it is drawn, sample `n` being drawn frame `n`.

pub mod capture;

pub use capture::{agree, EncodeSettings, Encoder, EncoderSink, Reports};
