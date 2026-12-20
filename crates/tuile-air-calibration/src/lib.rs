// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The air's calibration: public datasets in, constraints, a fit, and the
//! air's defaults (`crates/tuile-atmosphere/air-defaults.toml`) out.
//!
//! The forward model is the engine's own, in f64, read only through
//! `tuile-atmosphere`'s public functions: what is fitted is what draws.
//! This first part holds the datasets' manifest and its licence gate
//! ([`manifest`]) and the observables the fit will hold against them
//! ([`observe`]); nothing is fetched and nothing is fitted until the owner
//! has agreed to the datasets.

pub mod candidate;
pub mod derive;
pub mod fetch;
pub mod fit;
pub mod hypothesis;
pub mod manifest;
pub mod observe;
pub mod program;
pub mod sky;
pub mod veil_fit;
