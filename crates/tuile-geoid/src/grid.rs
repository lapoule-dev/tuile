// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A national or regional vertical datum, given as a grid of offsets.

use url::Url;

use crate::GeoidError;

/// Why a description whose size in bytes cannot be counted is refused.
const TOO_LARGE: &str = "its columns × rows × 4 bytes exceed what an address can count";

/// Where an offset grid is and how it is laid out: what a catalogue says of
/// a vertical datum it designates by EPSG code.
///
/// **The layout read.** `columns × rows` little-endian IEEE-754 `f32`
/// values, nothing before or after them (`columns · rows · 4` bytes),
/// row-major: row 0 along the north edge, column 0 along the west edge, as
/// an image is. Sample `(column, row)` lies at
/// `west + column · (east − west) / (columns − 1)`,
/// `north − row · (north − south) / (rows − 1)` (degrees, WGS84) — the first
/// and last samples on the footprint's edges. Each value is the height of
/// the datum's surface above the WGS84 ellipsoid, metres: a height above
/// the datum plus the value is a height above the ellipsoid. A value equal
/// to `no_data`, or NaN, is no value.
#[derive(Debug, Clone, PartialEq)]
pub struct OffsetGridSource {
    /// The grid's bytes, fetched by the host's [`GridFetcher`].
    ///
    /// [`GridFetcher`]: crate::GridFetcher
    pub url: Url,
    pub columns: usize,
    pub rows: usize,
    /// Degrees.
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
    pub no_data: Option<f32>,
}

impl OffsetGridSource {
    /// Why the description cannot be a grid, if it cannot.
    pub fn check(&self) -> Result<(), GeoidError> {
        let fault = |why: &str| {
            Err(GeoidError::Layout {
                url: self.url.to_string(),
                why: why.to_owned(),
            })
        };
        if self.columns < 2 || self.rows < 2 {
            return fault("a grid needs at least 2 × 2 samples");
        }
        if self.byte_len().is_none() {
            return fault(TOO_LARGE);
        }
        let edges = [self.west, self.south, self.east, self.north];
        if edges.iter().any(|e| !e.is_finite()) {
            return fault("its edges are not numbers");
        }
        if !(self.east > self.west && self.north > self.south) {
            return fault("its footprint has no area (west must be less than east)");
        }
        if self.west < -180.0 || self.east > 180.0 || self.south < -90.0 || self.north > 90.0 {
            return fault("its footprint lies off the globe");
        }
        Ok(())
    }

    /// The grid's size in bytes, `columns · rows · 4`; `None` where that
    /// product overflows `usize` (a description no grid can fit).
    pub fn byte_len(&self) -> Option<usize> {
        self.columns.checked_mul(self.rows)?.checked_mul(4)
    }
}

/// A grid of offsets read from its bytes ([`OffsetGridSource`]'s layout),
/// read bilinearly.
#[derive(Debug, Clone)]
pub struct OffsetGrid {
    source: OffsetGridSource,
    values: Vec<f32>,
    step_lon: f64,
    step_lat: f64,
}

impl OffsetGrid {
    /// The grid `source` describes, from its bytes.
    pub fn from_le_bytes(source: &OffsetGridSource, bytes: &[u8]) -> Result<Self, GeoidError> {
        source.check()?;
        let Some(expected) = source.byte_len() else {
            // `check` has refused it already; said again rather than assumed.
            return Err(GeoidError::Layout {
                url: source.url.to_string(),
                why: TOO_LARGE.to_owned(),
            });
        };
        if bytes.len() != expected {
            return Err(GeoidError::Length {
                url: source.url.to_string(),
                expected,
                len: bytes.len(),
            });
        }
        let values = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        Ok(Self {
            step_lon: (source.east - source.west) / (source.columns - 1) as f64,
            step_lat: (source.north - source.south) / (source.rows - 1) as f64,
            source: source.clone(),
            values,
        })
    }

    pub fn source(&self) -> &OffsetGridSource {
        &self.source
    }

    /// The datum's height above the ellipsoid at a point (degrees), metres,
    /// bilinear between the four samples around it; `None` outside the
    /// footprint and wherever one of the four has no value.
    pub fn offset(&self, lon_deg: f64, lat_deg: f64) -> Option<f64> {
        let s = &self.source;
        let c = (lon_deg - s.west) / self.step_lon;
        let r = (s.north - lat_deg) / self.step_lat;
        let (last_column, last_row) = ((s.columns - 1) as f64, (s.rows - 1) as f64);
        if !(0.0..=last_column).contains(&c) || !(0.0..=last_row).contains(&r) {
            return None;
        }
        // The cell's corner kept inside the grid, so the last sample is
        // reached with a weight of one rather than read past.
        let c0 = c.floor().min(last_column - 1.0);
        let r0 = r.floor().min(last_row - 1.0);
        let (fc, fr) = (c - c0, r - r0);
        let (c0, r0) = (c0 as usize, r0 as usize);
        let at = |column: usize, row: usize| self.value(column, row);
        let (nw, ne) = (at(c0, r0)?, at(c0 + 1, r0)?);
        let (sw, se) = (at(c0, r0 + 1)?, at(c0 + 1, r0 + 1)?);
        let north = nw * (1.0 - fc) + ne * fc;
        let south = sw * (1.0 - fc) + se * fc;
        Some(north * (1.0 - fr) + south * fr)
    }

    /// Sample `(column, row)`, or `None` where it has no value.
    fn value(&self, column: usize, row: usize) -> Option<f64> {
        let v = self.values[row * self.source.columns + column];
        let absent = v.is_nan() || self.source.no_data == Some(v);
        (!absent).then_some(f64::from(v))
    }
}
