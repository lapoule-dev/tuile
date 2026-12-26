// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The world geoid, EGM96: what answers wherever no regional grid does.

use std::collections::HashMap;
use std::sync::Mutex;

/// EPSG's code for heights above the EGM96 geoid.
pub const EGM96_EPSG: u32 = 5773;

/// Degrees between two nodes of the world geoid's grid: a quarter degree,
/// the spacing of the 15′ grid NGA distributes the model on.
///
/// The model is a series of spherical harmonics to degree 360, about half a
/// millisecond a point on a laptop in a release build: far too slow for
/// every vertex of a tile. A node is computed from the series the first time
/// it is read and kept, and a point is read bilinearly between four nodes.
/// Measured against the series at 400 points spread over the globe, a
/// quarter degree is 0.04 m off in the root mean square and 0.43 m at worst
/// (in the Himalaya), under the model's own error of about half a metre to a
/// metre; an eighth of a degree is 0.11 m at worst for four times the nodes.
pub const NODE_STEP_DEG: f64 = 0.25;

/// Nodes around a parallel, and between the poles.
const NODES_AROUND: i64 = (360.0 / NODE_STEP_DEG) as i64;
const NODE_ROWS: i64 = (180.0 / NODE_STEP_DEG) as i64;

/// The EGM96 geoid's height above the WGS84 ellipsoid, read bilinearly
/// between nodes computed on first use from the model's spherical
/// harmonics ([`NODE_STEP_DEG`]).
///
/// Holds every node it has computed, a few bytes each: the whole globe
/// would be a million of them; a country, a few thousand, computed in a
/// second or two the first time they are read.
#[derive(Default)]
pub struct WorldGeoid {
    nodes: Mutex<HashMap<(i64, i64), f64>>,
}

impl std::fmt::Debug for WorldGeoid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorldGeoid")
            .field("nodes", &self.lock().len())
            .finish()
    }
}

impl WorldGeoid {
    pub fn new() -> Self {
        Self::default()
    }

    /// The geoid's height above the ellipsoid at a point (degrees), metres:
    /// bilinear between the four nodes around it.
    pub fn undulation(&self, lon_deg: f64, lat_deg: f64) -> f64 {
        let x = (lon_deg + 180.0).rem_euclid(360.0) / NODE_STEP_DEG;
        let y = (lat_deg.clamp(-90.0, 90.0) + 90.0) / NODE_STEP_DEG;
        let (i, j) = (x.floor() as i64, (y.floor() as i64).min(NODE_ROWS - 1));
        let (fx, fy) = (x - i as f64, y - j as f64);
        let mut nodes = self.lock();
        let mut node = |i: i64, j: i64| {
            let key = (i.rem_euclid(NODES_AROUND), j);
            *nodes.entry(key).or_insert_with(|| node_undulation(key))
        };
        let south = node(i, j) * (1.0 - fx) + node(i + 1, j) * fx;
        let north = node(i, j + 1) * (1.0 - fx) + node(i + 1, j + 1) * fx;
        south * (1.0 - fy) + north * fy
    }

    /// The model's own value at a point, from its spherical harmonics, with
    /// no grid: half a millisecond a call.
    pub fn exact(lon_deg: f64, lat_deg: f64) -> f64 {
        egm96::egm96_compute_altitude_offset(lat_deg, lon_deg)
    }

    /// Nodes computed so far.
    pub fn nodes(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(i64, i64), f64>> {
        // A panic while the map was held leaves it whole: every entry is a
        // finished value.
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The model's value at node `(column, row)`, column 0 on the antimeridian,
/// row 0 at the south pole.
fn node_undulation((column, row): (i64, i64)) -> f64 {
    let lon = column as f64 * NODE_STEP_DEG - 180.0;
    let lat = row as f64 * NODE_STEP_DEG - 90.0;
    WorldGeoid::exact(lon, lat)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test values published with NGA's EGM96 program (`F477`, its
    /// `OUTINTPT.DAT`): latitude, longitude east of Greenwich, undulation
    /// in metres, given to the millimetre.
    const PUBLISHED: [(f64, f64, f64); 6] = [
        (38.628_155, 269.779_155, -31.628),
        (-14.621_217, 305.021_114, -2.969),
        (46.874_319, 102.448_729, -43.575),
        (-23.617_446, 133.874_712, 15.871),
        (38.625_473, 359.999_500, 50.066),
        (-0.466_744, 0.002_300, 17.329),
    ];

    /// The series answers NGA's own test values within a centimetre — the
    /// largest difference measured is 3.2 mm, against values rounded to the
    /// millimetre.
    #[test]
    fn the_series_gives_nga_s_published_values() {
        for (lat, lon, published) in PUBLISHED {
            let got = WorldGeoid::exact(lon, lat);
            assert!(
                (got - published).abs() < 0.01,
                "{lat}, {lon}: {got} for {published}"
            );
        }
    }

    /// Read between nodes, within the half metre the node spacing is worth
    /// at worst (0.43 m measured), and across the antimeridian the same
    /// either side of it.
    #[test]
    fn the_node_grid_reads_the_published_values_within_half_a_metre() {
        let geoid = WorldGeoid::new();
        for (lat, lon, published) in PUBLISHED {
            let got = geoid.undulation(lon, lat);
            assert!(
                (got - published).abs() < 0.5,
                "{lat}, {lon}: {got} for {published}"
            );
        }
        assert!(geoid.nodes() <= 4 * PUBLISHED.len());
        let (east, west) = (
            geoid.undulation(180.0, 10.3),
            geoid.undulation(-180.0, 10.3),
        );
        assert_eq!(east.to_bits(), west.to_bits());
        // On a node, the node.
        assert_eq!(geoid.undulation(0.0, 0.0), WorldGeoid::exact(0.0, 0.0));
    }

    /// The cost of a point from the series and from the node grid, warm:
    /// `cargo test --release -p tuile-geoid -- --ignored undulation_cost --nocapture`.
    #[test]
    #[ignore = "bench: the world geoid's cost a point, series against nodes, ~2 s in release"]
    fn undulation_cost() {
        let points: Vec<(f64, f64)> = (0..2000)
            .map(|k| (6.0 + k as f64 * 1e-3, 45.0 + k as f64 * 5e-4))
            .collect();
        let time = |f: &dyn Fn(f64, f64) -> f64| {
            let start = std::time::Instant::now();
            let sink: f64 = points.iter().map(|&(lon, lat)| f(lon, lat)).sum();
            (start.elapsed().as_secs_f64() / points.len() as f64, sink)
        };
        let (series, _) = time(&WorldGeoid::exact);
        let geoid = WorldGeoid::new();
        let (cold, _) = time(&|lon, lat| geoid.undulation(lon, lat));
        let (warm, _) = time(&|lon, lat| geoid.undulation(lon, lat));
        println!(
            "a point: series {:.1} µs; nodes {:.1} µs cold ({} nodes), {:.3} µs warm",
            series * 1e6,
            cold * 1e6,
            geoid.nodes(),
            warm * 1e6
        );
    }
}
