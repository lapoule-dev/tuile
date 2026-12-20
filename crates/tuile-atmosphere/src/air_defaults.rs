// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The air's defaults, as `air-defaults.toml` states them.
//!
//! `build.rs` reads the file and writes one `const` per key, named after
//! its path (`[medium.rayleigh] scattering_per_m` is
//! [`MEDIUM_RAYLEIGH_SCATTERING_PER_M`]), and one `PRESET_<NAME>_<PATH>` per
//! value a preset sets. The engine's modules take their defaults from here
//! and hold no number of their own: to change a default is to change the
//! file. `air_default_text!("<path>")` (and `("<path>", i)` for one number of
//! a colour or a pair) is the same value as the text a tuning value's
//! documentation shows, so the two cannot drift.

#![allow(missing_docs)]

include!(concat!(env!("OUT_DIR"), "/air_defaults.rs"));

pub(crate) use air_default_text;
