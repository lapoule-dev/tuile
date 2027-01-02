// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The two things about the Earth a tiling grid needs. The rest of the
//! geometry (the ellipsoid, frames, bounding volumes) is the engine's.

/// WGS84 semi-major axis (meters).
pub const WGS84_A: f64 = 6_378_137.0;

/// Geodetic coordinates: longitude/latitude in radians, height in meters
/// above the ellipsoid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geodetic {
    pub lon: f64,
    pub lat: f64,
    pub height: f64,
}
