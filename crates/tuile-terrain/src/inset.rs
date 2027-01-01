// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A fine relief laid inside a coarse one ([`Inset`]): a survey of a few
//! kilometres at a metre a sample within a world model at thirty, served as
//! one [`Heights`].

use tuile_core::geo::WGS84_A;

use crate::heightfield::Heights;
use crate::tiling::GeoRect;

/// Metres over which the fine relief gives way to the coarse one inside its
/// border unless told otherwise ([`Inset::with_blend_m`]).
///
/// Two models of the same ground disagree: a surface model counts the
/// canopy and the roofs a terrain model leaves out, up to twenty metres in
/// a forest, and two surveys of different epochs and datums by a few metres
/// anywhere. Over 200 m, twenty metres is a 10 % ramp — a gentle slope, not
/// a cliff — and 200 m is six or seven samples of a 30 m model, so the ramp
/// is drawn by several of the coarse one's facets, not hidden in one. Narrow
/// enough to leave all but the rim of a survey a few kilometres wide to its
/// own samples.
pub const DEFAULT_INSET_BLEND_M: f64 = 200.0;

/// Metres to a degree of latitude, on a sphere of the ellipsoid's
/// equatorial radius: a blend's width needs no better than the 0.3 % this
/// is off at the poles.
const METRES_PER_DEGREE: f64 = WGS84_A * std::f64::consts::PI / 180.0;

/// A fine relief inside a coarse one: the fine one where it is, the coarse
/// one elsewhere.
///
/// - **No cliff at the border.** Within [`Inset::blend_m`] of the fine
///   relief's footprint, the height moves from the fine one's to the coarse
///   one's along a smoothstep, so the slope is continuous at both edges of
///   the blend and no crease shows in the normals. The blend lies inside the
///   footprint: outside it, only the coarse relief is read.
/// - **Holes filled.** Where the fine relief answers NaN — a hole in its
///   samples, [`Grid::with_no_data`] — the coarse one answers.
/// - **The right source for the span.** A vertex standing for a box of
///   ground reads the fine relief only as far as the whole box lies inside
///   its footprint, by the box's margin to the border: a box wider than the
///   fine relief reads the coarse one alone, where the fine one's mean would
///   count the ground outside it as zero.
///
/// Every answer is a function of the point and the span only, so two
/// neighbouring tiles still get bit-identical heights along their common
/// edge. The footprint is the smallest rectangle holding both.
///
/// [`Grid::with_no_data`]: crate::heightfield::Grid::with_no_data
#[derive(Debug, Clone)]
pub struct Inset<F, C> {
    fine: F,
    coarse: C,
    blend_m: f64,
    /// The fine relief's footprint in degrees: `[west, south, east, north]`.
    fine_deg: [f64; 4],
}

impl<F: Heights, C: Heights> Inset<F, C> {
    /// `fine` laid inside `coarse`, blended over [`DEFAULT_INSET_BLEND_M`].
    pub fn new(fine: F, coarse: C) -> Self {
        let f = fine.footprint();
        Self {
            fine,
            coarse,
            blend_m: DEFAULT_INSET_BLEND_M,
            fine_deg: [f.west, f.south, f.east, f.north].map(f64::to_degrees),
        }
    }

    /// The same inset blended over `metres` inside the fine relief's
    /// border; zero (or less) switches from one to the other at the border.
    pub fn with_blend_m(self, metres: f64) -> Self {
        Self {
            blend_m: metres.max(0.0),
            ..self
        }
    }

    pub fn blend_m(&self) -> f64 {
        self.blend_m
    }

    pub fn fine(&self) -> &F {
        &self.fine
    }

    pub fn coarse(&self) -> &C {
        &self.coarse
    }

    /// How much the fine relief counts for a box of `half_lon × half_lat`
    /// degrees either side of the point: 1 deep inside its footprint, 0
    /// outside, a smoothstep of the box's margin to the border between.
    fn fine_weight(&self, lon_deg: f64, lat_deg: f64, half_lon: f64, half_lat: f64) -> f64 {
        let [west, south, east, north] = self.fine_deg;
        let margin_lon = (lon_deg - west).min(east - lon_deg) - half_lon;
        let margin_lat = (lat_deg - south).min(north - lat_deg) - half_lat;
        let east_m = METRES_PER_DEGREE * libm::cos(lat_deg.to_radians()).max(0.0);
        let across = ramp(margin_lon * east_m, self.blend_m);
        let down = ramp(margin_lat * METRES_PER_DEGREE, self.blend_m);
        across * down
    }

    /// The fine relief's answer blended with the coarse one's by `weight`,
    /// each read only when it counts; the coarse one where the fine one has
    /// a hole.
    fn blend(&self, weight: f64, fine: impl FnOnce() -> f64, coarse: impl FnOnce() -> f64) -> f64 {
        if weight <= 0.0 {
            return coarse();
        }
        let f = fine();
        if f.is_nan() {
            return coarse();
        }
        if weight >= 1.0 {
            return f;
        }
        weight * f + (1.0 - weight) * coarse()
    }
}

/// 0 at a margin of zero or less, 1 at `blend` or more, a smoothstep
/// between; a step at the border when there is no blend.
fn ramp(margin: f64, blend: f64) -> f64 {
    if blend <= 0.0 {
        return if margin >= 0.0 { 1.0 } else { 0.0 };
    }
    let t = (margin / blend).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl<F: Heights, C: Heights> Heights for Inset<F, C> {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        let weight = self.fine_weight(lon_deg, lat_deg, 0.0, 0.0);
        self.blend(
            weight,
            || self.fine.height(lon_deg, lat_deg),
            || self.coarse.height(lon_deg, lat_deg),
        )
    }

    fn footprint(&self) -> GeoRect {
        let (f, c) = (self.fine.footprint(), self.coarse.footprint());
        GeoRect {
            west: f.west.min(c.west),
            south: f.south.min(c.south),
            east: f.east.max(c.east),
            north: f.north.max(c.north),
        }
    }

    fn mean_height(&self, lon_deg: f64, lat_deg: f64, span_lon_deg: f64, span_lat_deg: f64) -> f64 {
        let weight = self.fine_weight(lon_deg, lat_deg, span_lon_deg / 2.0, span_lat_deg / 2.0);
        self.blend(
            weight,
            || {
                self.fine
                    .mean_height(lon_deg, lat_deg, span_lon_deg, span_lat_deg)
            },
            || {
                self.coarse
                    .mean_height(lon_deg, lat_deg, span_lon_deg, span_lat_deg)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heightfield::{Grid, HeightfieldSource};
    use crate::tiling::TileCoord;

    /// A relief of one height everywhere in its footprint.
    struct Flat {
        height: f64,
        footprint: GeoRect,
    }

    impl Heights for Flat {
        fn height(&self, _: f64, _: f64) -> f64 {
            self.height
        }
        fn footprint(&self) -> GeoRect {
            self.footprint
        }
    }

    /// The coarse relief: 100 m over a degree around the fine one.
    fn coarse() -> Flat {
        Flat {
            height: 100.0,
            footprint: GeoRect::from_degrees(6.0, 45.0, 7.0, 46.0),
        }
    }

    /// The fine relief: a 129 × 129 grid at 120 m, about 5.5 km a side, with
    /// a hole of no-data in the middle.
    fn fine_bounds() -> [f64; 4] {
        [6.45, 45.45, 6.52, 45.50]
    }

    fn fine() -> Grid {
        let [w, s, e, n] = fine_bounds();
        let side = 129;
        let heights = (0..side * side)
            .map(|k| {
                let (column, row) = (k % side, k / side);
                if (60..70).contains(&column) && (60..70).contains(&row) {
                    -9999.0
                } else {
                    120.0
                }
            })
            .collect();
        Grid::new(side, side, heights, GeoRect::from_degrees(w, s, e, n))
            .expect("grid")
            .with_no_data(-9999.0)
    }

    fn inset() -> Inset<Grid, Flat> {
        Inset::new(fine(), coarse())
    }

    /// Deep inside, the fine relief; outside, the coarse one; across the
    /// border, a ramp from one to the other whose steepest step between two
    /// points a metre apart is what a 20 m disagreement spread over the
    /// blend by a smoothstep makes (1.5 × 20 / 200 per metre), never the
    /// cliff of the whole 20 m.
    #[test]
    fn the_border_is_a_ramp_not_a_cliff() {
        let inset = inset();
        let [w, s, _, n] = fine_bounds();
        let lat = (s + n) / 2.0;
        assert_eq!(inset.height(6.47, lat), 120.0);
        assert_eq!(inset.height(6.3, lat), 100.0);
        let metre_lon = 1.0 / (METRES_PER_DEGREE * lat.to_radians().cos());
        let (mut steepest, mut previous) = (0.0f64, inset.height(w - 50.0 * metre_lon, lat));
        let mut seen_between = false;
        for m in -49..400 {
            let h = inset.height(w + f64::from(m) * metre_lon, lat);
            steepest = steepest.max((h - previous).abs());
            seen_between |= h > 100.5 && h < 119.5;
            previous = h;
        }
        let bound = 1.5 * 20.0 / DEFAULT_INSET_BLEND_M * 1.01;
        assert!(steepest <= bound, "a step of {steepest} m in a metre");
        assert!(seen_between, "the blend has heights between the two");
        // Without a blend, the cliff.
        let hard = inset.with_blend_m(0.0);
        assert_eq!(hard.height(w + metre_lon, lat), 120.0);
        assert_eq!(hard.height(w - metre_lon, lat), 100.0);
    }

    /// Where the fine relief has a hole, the coarse one answers — bilinearly
    /// and in a box mean alike; never NaN, never the no-data value mixed in.
    #[test]
    fn a_hole_in_the_fine_relief_reads_the_coarse_one() {
        let inset = inset();
        let grid = inset.fine();
        let [w, s, e, n] = fine_bounds();
        let (step_lon, step_lat) = ((e - w) / 128.0, (n - s) / 128.0);
        let (lon, lat) = (w + 64.5 * step_lon, n - 64.5 * step_lat);
        assert!(grid.height(lon, lat).is_nan(), "the grid's hole");
        assert_eq!(inset.height(lon, lat), 100.0);
        assert_eq!(
            inset.mean_height(lon, lat, 4.0 * step_lon, 4.0 * step_lat),
            100.0
        );
        // Beside the hole, the fine relief.
        assert_eq!(inset.height(w + 40.0 * step_lon, lat), 120.0);
        for k in 0..400 {
            let lon = w + f64::from(k) * (e - w) / 399.0;
            let h = inset.height(lon, lat);
            assert!((100.0..=120.0).contains(&h), "{lon}: {h}");
        }
    }

    /// A vertex standing for more ground than the fine relief covers reads
    /// the coarse one alone; one whose box lies well inside reads the fine
    /// one; and a box reaching past the border is blended by its margin,
    /// never the fine one's mean counting the ground outside it as zero.
    #[test]
    fn a_span_wider_than_the_fine_relief_reads_the_coarse_one() {
        let inset = inset();
        let [w, s, e, n] = fine_bounds();
        let (lon, lat) = (w + 0.2 * (e - w), (s + n) / 2.0);
        assert_eq!(inset.mean_height(lon, lat, 0.2, 0.2), 100.0);
        let inside = inset.mean_height(lon, lat, 0.001, 0.001);
        assert!((inside - 120.0).abs() < 1e-9, "{inside}");
        // The point is 1.09 km inside the west border: a box reaching
        // within 200 m of it, 0.023° to 0.028° wide, is blended (and clear
        // of the hole), and the wider the box, the less the fine relief
        // counts.
        let mut previous = 120.0 + 1e-9;
        for span in [0.005, 0.01, 0.02, 0.024, 0.026, 0.03] {
            let h = inset.mean_height(lon, lat, span, span);
            assert!(h <= previous + 1e-9, "span {span}: {h} after {previous}");
            assert!(
                (100.0 - 1e-9..=120.0 + 1e-9).contains(&h),
                "span {span}: {h}"
            );
            if span > 0.023 && span < 0.028 {
                assert!(h > 100.01 && h < 119.99, "span {span} is blended: {h}");
            }
            previous = h;
        }
        assert_eq!(previous, 100.0, "past the border, the coarse relief");
    }

    /// Served as tiles, the inset keeps the module's rule: a tile and its
    /// northern neighbour ask for the same points along their common edge
    /// and get the same bits — here on an edge that runs from the coarse
    /// relief through the blend into the fine one.
    #[test]
    fn neighbouring_tiles_share_their_edge_across_the_blend() {
        let source = HeightfieldSource::new(inset(), 16);
        let [w, s, _, n] = fine_bounds();
        let scheme = crate::tiling::GeographicTilingScheme::default();
        for level in [13u32, 14, 15] {
            // The grid the source samples at, which a declaration meant to
            // be cut rounds up from: not the declared count.
            let n_side = source.sampled_per_side(level) as i64;
            // The tile holding the blend, 100 m inside the west border, and
            // the line between tiles nearest the fine relief's middle — one
            // lies within it from level 13, tiles 0.022° tall.
            let x = ((w + 0.0013 + 180.0) / 360.0 * scheme.tiles_x(level) as f64) as u64;
            let y = (((s + n) / 2.0 + 90.0) / 180.0 * scheme.tiles_y(level) as f64).round() as u64;
            let a = TileCoord::new(level, x, y - 1);
            let north = TileCoord::new(level, x, y);
            let (sa, sn) = (source.samples(a), source.samples(north));
            let mut blended = 0;
            for k in 0..n_side {
                let (p, q) = (sa.get(k, n_side - 1), sn.get(k, 0));
                assert_eq!(
                    (p.0.to_bits(), p.1.to_bits(), p.2.to_bits()),
                    (q.0.to_bits(), q.1.to_bits(), q.2.to_bits()),
                    "level {level}, vertex {k}"
                );
                assert!((100.0..=120.0).contains(&p.2), "level {level}: {}", p.2);
                blended += usize::from(p.2 > 100.0 && p.2 < 120.0);
            }
            assert!(blended > 0, "level {level}: the edge crosses the blend");
            crate::decode::decode(&source.tile(a).expect("a")).expect("decodes");
        }
    }
}
