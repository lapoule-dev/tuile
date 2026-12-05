// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A georeferenced raster, as the bake reads one.
//!
//! [`Raster`] is the seam: the bake asks for the value at a place and does not
//! know whether the pixels are in memory ([`MemRaster`], what the tests use) or
//! decoded on demand from a GeoTIFF behind a bounded cache
//! ([`crate::geotiff::GeoTiff`]).
//!
//! **Georeferencing is stated, never assumed.** A [`GeoRef`] names the system
//! ([`Crs`]), the position of pixel (0, 0) and the pixel size, and says
//! whether that position is the pixel's *corner* (`PixelIsArea`, GeoTIFF's
//! default) or its *centre* (`PixelIsPoint`). Taking one for the other shifts
//! the raster by half a pixel, which on a relief against imagery is a visible
//! slide of the picture over the ground; so the flag is kept, converted once
//! to the area corner ([`GeoRef::area_origin`]), and tested both ways.

use std::sync::Arc;

use crate::crs::Crs;

/// What the position of pixel (0, 0) designates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelIs {
    /// The pixel's north-west corner: the pixel covers `[x, x + w) × (y − h, y]`.
    Area,
    /// The pixel's centre.
    Point,
}

/// Where a raster lies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoRef {
    pub crs: Crs,
    pub pixel_is: PixelIs,
    /// The position of pixel (0, 0) in the system's units, as stated: its
    /// corner or its centre by `pixel_is`.
    pub origin_x: f64,
    pub origin_y: f64,
    /// The pixel's size in the system's units, both positive: columns grow
    /// east, rows grow south.
    pub pixel_w: f64,
    pub pixel_h: f64,
}

impl GeoRef {
    /// The north-west corner of pixel (0, 0): `pixel_is` taken into account.
    pub fn area_origin(&self) -> (f64, f64) {
        match self.pixel_is {
            PixelIs::Area => (self.origin_x, self.origin_y),
            PixelIs::Point => (
                self.origin_x - self.pixel_w / 2.0,
                self.origin_y + self.pixel_h / 2.0,
            ),
        }
    }
}

/// A raster of `channels` samples a pixel.
pub trait Raster: Send + Sync {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn channels(&self) -> usize;
    fn georef(&self) -> &GeoRef;
    /// A value that marks a pixel as holding no data (all of its channels
    /// equal to it).
    fn nodata(&self) -> Option<f32>;
    /// The samples of pixel (`col`, `row`) into `out` (`channels` of them).
    fn read(&self, col: u32, row: u32, out: &mut [f32]) -> Result<(), String>;
}

/// A raster held in memory.
#[derive(Debug, Clone)]
pub struct MemRaster {
    pub width: u32,
    pub height: u32,
    pub channels: usize,
    pub georef: GeoRef,
    pub nodata: Option<f32>,
    /// Row-major, channels interleaved.
    pub data: Vec<f32>,
}

impl MemRaster {
    /// A raster whose samples are `f(col, row, channel)`.
    pub fn from_fn(
        width: u32,
        height: u32,
        channels: usize,
        georef: GeoRef,
        f: impl Fn(u32, u32, usize) -> f32,
    ) -> Self {
        let mut data = Vec::with_capacity(width as usize * height as usize * channels);
        for row in 0..height {
            for col in 0..width {
                for c in 0..channels {
                    data.push(f(col, row, c));
                }
            }
        }
        Self {
            width,
            height,
            channels,
            georef,
            nodata: None,
            data,
        }
    }
}

impl Raster for MemRaster {
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn georef(&self) -> &GeoRef {
        &self.georef
    }
    fn nodata(&self) -> Option<f32> {
        self.nodata
    }
    fn read(&self, col: u32, row: u32, out: &mut [f32]) -> Result<(), String> {
        if col >= self.width || row >= self.height {
            return Err(format!(
                "pixel {col},{row} is outside a {}x{} raster",
                self.width, self.height
            ));
        }
        let at = (row as usize * self.width as usize + col as usize) * self.channels;
        out.copy_from_slice(&self.data[at..at + self.channels]);
        Ok(())
    }
}

/// Bilinear sample of `raster` at a longitude and latitude (degrees) into
/// `out`. Returns whether the place is covered: inside the raster's extent
/// and not on a no-data pixel (any of the four it blends is no-data: the
/// place is not covered, never blended with a hole). Pixel centres are the
/// sample points, so a place at a centre returns that pixel exactly.
pub fn sample(
    raster: &dyn Raster,
    lon_deg: f64,
    lat_deg: f64,
    out: &mut [f32],
) -> Result<bool, String> {
    let g = raster.georef();
    let (x, y) = g.crs.forward(lon_deg, lat_deg);
    let (ox, oy) = g.area_origin();
    let col = (x - ox) / g.pixel_w;
    let row = (oy - y) / g.pixel_h;
    let (w, h) = (raster.width(), raster.height());
    if !(col >= 0.0 && col <= f64::from(w) && row >= 0.0 && row <= f64::from(h)) {
        return Ok(false);
    }
    let (u, v) = (col - 0.5, row - 0.5);
    let (i0, j0) = (u.floor(), v.floor());
    let (fu, fv) = (u - i0, v - j0);
    let clamp = |i: f64, n: u32| (i.max(0.0) as u32).min(n - 1);
    let (ci0, ci1) = (clamp(i0, w), clamp(i0 + 1.0, w));
    let (rj0, rj1) = (clamp(j0, h), clamp(j0 + 1.0, h));
    let channels = raster.channels();
    let mut acc = vec![0.0f64; channels];
    let mut px = vec![0.0f32; channels];
    for (c, r, wt) in [
        (ci0, rj0, (1.0 - fu) * (1.0 - fv)),
        (ci1, rj0, fu * (1.0 - fv)),
        (ci0, rj1, (1.0 - fu) * fv),
        (ci1, rj1, fu * fv),
    ] {
        raster.read(c, r, &mut px)?;
        if let Some(nd) = raster.nodata() {
            if px.iter().all(|s| *s == nd) {
                return Ok(false);
            }
        }
        for (a, s) in acc.iter_mut().zip(&px) {
            *a += f64::from(*s) * wt;
        }
    }
    for (o, a) in out.iter_mut().zip(&acc) {
        *o = *a as f32;
    }
    Ok(true)
}

/// Samples the first raster of `rasters` that covers the place. Returns its
/// index, or `None` when none does.
pub fn sample_first(
    rasters: &[Arc<dyn Raster>],
    lon_deg: f64,
    lat_deg: f64,
    out: &mut [f32],
) -> Result<Option<usize>, String> {
    for (i, r) in rasters.iter().enumerate() {
        if sample(r.as_ref(), lon_deg, lat_deg, out)? {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn georef(pixel_is: PixelIs) -> GeoRef {
        GeoRef {
            crs: Crs::Geographic,
            pixel_is,
            origin_x: 10.0,
            origin_y: 50.0,
            pixel_w: 0.5,
            pixel_h: 0.5,
        }
    }

    /// Column index as the value: a ramp east.
    fn ramp(pixel_is: PixelIs) -> MemRaster {
        MemRaster::from_fn(8, 8, 1, georef(pixel_is), |c, _, _| c as f32)
    }

    fn at(r: &MemRaster, lon: f64, lat: f64) -> Option<f32> {
        let mut out = [0.0f32];
        sample(r, lon, lat, &mut out)
            .expect("sample")
            .then_some(out[0])
    }

    #[test]
    fn the_area_origin_of_a_point_raster_is_half_a_pixel_out() {
        assert_eq!(georef(PixelIs::Area).area_origin(), (10.0, 50.0));
        assert_eq!(georef(PixelIs::Point).area_origin(), (9.75, 50.25));
    }

    /// Pixel (3, 0) of an area raster is centred at lon 10 + 3.5 × 0.5.
    #[test]
    fn a_pixel_centre_returns_the_pixel() {
        let r = ramp(PixelIs::Area);
        assert_eq!(at(&r, 10.0 + 3.5 * 0.5, 49.75), Some(3.0));
        // Between centres: the blend.
        assert_eq!(at(&r, 10.0 + 4.0 * 0.5, 49.75), Some(3.5));
    }

    /// The same numbers read as `PixelIsPoint` put pixel (3, 0) at lon 11.5
    /// exactly, half a pixel west of where `PixelIsArea` puts it: ignoring the
    /// flag is a half-pixel (here 0.25°) shift.
    #[test]
    fn ignoring_pixel_is_point_shifts_the_raster_by_half_a_pixel() {
        let area = ramp(PixelIs::Area);
        let point = ramp(PixelIs::Point);
        let lon = 11.5;
        assert_eq!(
            at(&point, lon, 50.0),
            Some(3.0),
            "a point raster: the centre is at the stated place"
        );
        assert_eq!(
            at(&area, lon, 49.75),
            Some(2.5),
            "the same place read as an area raster is another pixel's"
        );
    }

    #[test]
    fn outside_the_extent_is_not_covered() {
        let r = ramp(PixelIs::Area);
        assert_eq!(at(&r, 9.99, 49.0), None);
        assert_eq!(at(&r, 14.01, 49.0), None);
        assert_eq!(at(&r, 12.0, 50.01), None);
        assert_eq!(at(&r, 12.0, 45.99), None);
        assert!(at(&r, 14.0, 46.0).is_some(), "the far corner is inside");
    }

    #[test]
    fn a_no_data_neighbour_makes_a_place_not_covered_never_a_blend() {
        let mut r = ramp(PixelIs::Area);
        r.nodata = Some(-9999.0);
        r.data[4] = -9999.0;
        assert_eq!(at(&r, 10.0 + 4.5 * 0.5, 49.75), None, "on the hole");
        assert_eq!(
            at(&r, 10.0 + 4.0 * 0.5, 49.75),
            None,
            "between the hole and a pixel"
        );
        assert_eq!(at(&r, 10.0 + 6.5 * 0.5, 49.75), Some(6.0), "away from it");
    }

    #[test]
    fn the_first_raster_that_covers_wins() {
        let a: Arc<dyn Raster> = Arc::new(MemRaster::from_fn(
            2,
            2,
            1,
            georef(PixelIs::Area),
            |_, _, _| 1.0,
        ));
        let mut g = georef(PixelIs::Area);
        g.origin_x = 10.0;
        let b: Arc<dyn Raster> = Arc::new(MemRaster::from_fn(8, 8, 1, g, |_, _, _| 2.0));
        let mut out = [0.0f32];
        assert_eq!(
            sample_first(&[a.clone(), b.clone()], 10.4, 49.6, &mut out).expect("s"),
            Some(0)
        );
        assert_eq!(out[0], 1.0);
        assert_eq!(
            sample_first(&[a, b], 13.0, 49.6, &mut out).expect("s"),
            Some(1)
        );
        assert_eq!(out[0], 2.0);
    }
}
