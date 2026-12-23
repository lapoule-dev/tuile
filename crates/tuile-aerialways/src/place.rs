// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The lifts stood on the ground: each support's foot and top in the world,
//! and each rope's catenary from one support to the next, sampled.
//!
//! Everything here depends on the ground and nothing on the camera, so it
//! is done once — and again when the host's ground has changed under the
//! lifts — not once a frame. [`crate::mesh`] turns it into triangles for an
//! eye.

use glam::{DVec3, Vec3};
use tuile_core::geo::{ecef_to_geodetic, enu_frame, geodetic_to_ecef, Geodetic};

use crate::catenary::Catenary;
use crate::input::{Aerialways, Line, Role};
use crate::kind::{Build, Kind};

/// The longest a straight piece of a sampled rope may be, metres: short
/// enough that a sagging span reads as a curve.
const ROPE_STEP: f64 = 20.0;
/// The fewest and the most pieces a span is sampled in.
const FEWEST_PIECES: usize = 4;
const MOST_PIECES: usize = 64;
/// How far under the lowest ground of its footprint a foot is sunk, metres:
/// a box stood on a slope must not show daylight under its downhill side.
const SUNK: f64 = 0.5;

/// A support, stood on the ground. Positions are relative to
/// [`Placed::origin`], in f64.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stood {
    pub role: Role,
    /// The ground under its middle.
    pub ground: DVec3,
    /// The lowest its footprint reaches, sunk: where its walls start.
    pub foot: DVec3,
    /// Where its ropes run, over the middle of its strands.
    pub top: DVec3,
    /// Up, along the line (level, unit) and across it (to the right looking
    /// along, unit).
    pub up: DVec3,
    pub along: DVec3,
    pub across: DVec3,
}

/// One rope over one span: its samples in [`Placed::points`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RopeSpan {
    pub first: u32,
    pub count: u32,
    pub diameter: f32,
    /// A sphere about the span, for leaving out what is too far to draw.
    pub centre: DVec3,
    pub radius: f64,
}

/// One lift, stood.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedLine {
    pub kind: Kind,
    pub name: Option<String>,
    pub build: Build,
    pub supports: Vec<Stood>,
    pub ropes: Vec<RopeSpan>,
}

/// The lifts of a document stood on a ground.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placed {
    /// ECEF metres: what every position is relative to.
    pub origin: DVec3,
    pub lines: Vec<PlacedLine>,
    /// Every rope's samples, span after span.
    pub points: Vec<DVec3>,
    /// Lines left out because the ground under one of their supports is not
    /// known yet: worth placing again once more of it is.
    pub waiting: usize,
}

impl Placed {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// How far `eye` (ECEF) is from the nearest support's top, metres;
    /// infinite with no line.
    pub fn nearest(&self, eye: DVec3) -> f64 {
        let eye = eye - self.origin;
        self.lines
            .iter()
            .flat_map(|l| l.supports.iter())
            .map(|s| s.top.distance(eye))
            .fold(f64::INFINITY, f64::min)
    }

    /// Every position's place in the world, for a test or an instrument.
    pub fn ecef(&self, relative: DVec3) -> DVec3 {
        self.origin + relative
    }
}

fn geodetic(lon_deg: f64, lat_deg: f64, height: f64) -> Geodetic {
    Geodetic {
        lon: lon_deg.to_radians(),
        lat: lat_deg.to_radians(),
        height,
    }
}

/// The part of `v` across `up`, unit; zero for a vertical one.
fn level(v: DVec3, up: DVec3) -> DVec3 {
    (v - up * v.dot(up)).normalize_or_zero()
}

impl Aerialways {
    /// Stands every lift on the ground `ground` answers: the height of the
    /// ground above the WGS 84 ellipsoid, metres, at a longitude and a
    /// latitude in **radians** — `None` where it is not known.
    ///
    /// A support whose ground the document gives (a third coordinate) is
    /// stood there and `ground` is not asked. A line with one support whose
    /// ground is known neither way is left out, and counted in
    /// [`Placed::waiting`].
    pub fn place(&self, ground: &mut dyn FnMut(f64, f64) -> Option<f64>) -> Placed {
        let anchors: Vec<DVec3> = self
            .lines
            .iter()
            .flat_map(|l| l.supports.iter())
            .map(|s| geodetic_to_ecef(geodetic(s.lon, s.lat, 0.0)))
            .collect();
        let origin = if anchors.is_empty() {
            DVec3::ZERO
        } else {
            anchors.iter().sum::<DVec3>() / anchors.len() as f64
        };
        let mut placed = Placed {
            origin,
            ..Placed::default()
        };
        for line in &self.lines {
            match stand(line, origin, ground, &mut placed.points) {
                Some(stood) => placed.lines.push(stood),
                None => placed.waiting += 1,
            }
        }
        placed
    }
}

/// The lowest ground under the corners of a footprint about `centre`, or the
/// centre's where a corner's is not known.
fn lowest_under(
    centre: DVec3,
    ground_there: f64,
    corners: &[DVec3],
    ground: &mut dyn FnMut(f64, f64) -> Option<f64>,
) -> f64 {
    corners
        .iter()
        .map(|c| {
            let g = ecef_to_geodetic(centre + *c);
            ground(g.lon, g.lat).unwrap_or(ground_there)
        })
        .fold(ground_there, f64::min)
}

/// One lift stood on the ground, its ropes' samples appended to `points`;
/// `None` when the ground under a support is not known. Nothing is appended
/// then.
fn stand(
    line: &Line,
    origin: DVec3,
    ground: &mut dyn FnMut(f64, f64) -> Option<f64>,
    points: &mut Vec<DVec3>,
) -> Option<PlacedLine> {
    let build = line.kind.build();
    // The ground under each support first: a line waits whole.
    let heights: Vec<f64> = line
        .supports
        .iter()
        .map(|s| {
            s.ground
                .or_else(|| ground(s.lon.to_radians(), s.lat.to_radians()))
        })
        .collect::<Option<_>>()?;
    let at: Vec<(DVec3, DVec3)> = line
        .supports
        .iter()
        .zip(&heights)
        .map(|(s, h)| {
            let g = geodetic(s.lon, s.lat, *h);
            (geodetic_to_ecef(g), enu_frame(g).z_axis)
        })
        .collect();
    let last = at.len() - 1;
    let mut supports = Vec::with_capacity(at.len());
    for (i, (support, &(base, up))) in line.supports.iter().zip(&at).enumerate() {
        let ahead = (i < last).then(|| level(at[i + 1].0 - base, up));
        let behind = (i > 0).then(|| level(base - at[i - 1].0, up));
        let along = match (behind, ahead) {
            (Some(b), Some(a)) => (a + b).normalize_or(a),
            (Some(d), None) | (None, Some(d)) => d,
            (None, None) => DVec3::ZERO,
        };
        let across = along.cross(up).normalize_or_zero();
        let (rope_height, half_length, half_width) = match support.role {
            Role::Station => (
                build.station_rope_height,
                build.station[0] / 2.0,
                build.station[1] / 2.0,
            ),
            Role::Pylon => (
                support.height.unwrap_or(build.pylon_height),
                build.pylon_foot,
                build.pylon_foot,
            ),
        };
        let corners = [
            along * half_length + across * half_width,
            along * half_length - across * half_width,
            -along * half_length + across * half_width,
            -along * half_length - across * half_width,
        ];
        let under = if support.ground.is_some() {
            heights[i]
        } else {
            lowest_under(base, heights[i], &corners, ground)
        };
        supports.push(Stood {
            role: support.role,
            ground: base - origin,
            foot: base - origin - up * (heights[i] - under + SUNK),
            top: base - origin + up * rope_height,
            up,
            along,
            across,
        });
    }
    let strands: &[f64] = if build.strand_spacing > 0.0 {
        &[-0.5, 0.5]
    } else {
        &[0.0]
    };
    let mut ropes = Vec::new();
    for pair in supports.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let up = (a.up + b.up).normalize();
        for strand in strands {
            for [across, rise] in build.ropes {
                let offset =
                    |s: &Stood| s.across * (strand * build.strand_spacing + across) + s.up * rise;
                let start = a.top + offset(a);
                let chord = b.top + offset(b) - start;
                let h = chord.dot(up);
                let ground_run = chord - up * h;
                let length = ground_run.length();
                let dir = ground_run.normalize_or_zero();
                let hang = Catenary::new(length, h, build.sag * length);
                let pieces =
                    ((length / ROPE_STEP).ceil() as usize).clamp(FEWEST_PIECES, MOST_PIECES);
                let first = points.len() as u32;
                for k in 0..=pieces {
                    let x = length * k as f64 / pieces as f64;
                    points.push(start + dir * x + up * hang.height_at(x));
                }
                let centre = start + chord * 0.5;
                let radius = 0.5 * chord.length() + build.sag * length;
                ropes.push(RopeSpan {
                    first,
                    count: pieces as u32 + 1,
                    diameter: build.rope_diameter as f32,
                    centre,
                    radius,
                });
            }
        }
    }
    Some(PlacedLine {
        kind: line.kind,
        name: line.name.clone(),
        build,
        supports,
        ropes,
    })
}

/// A vector of a placed line, narrowed for a vertex.
pub(crate) fn narrow(v: DVec3) -> [f32; 3] {
    let v: Vec3 = v.as_vec3();
    v.to_array()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A chair lift up a slope: three supports, 400 m apart, the ground
    /// rising 100 m between two.
    fn slope() -> Aerialways {
        Aerialways::from_value(&json!({
            "type": "Feature",
            "properties": { "aerialway": "chair_lift" },
            "geometry": { "type": "LineString",
                          "coordinates": [[6.0, 45.0], [6.0, 45.0036], [6.0, 45.0072]] }
        }))
        .expect("a lift")
    }

    /// Ground rising northward, 100 m every 400 m.
    fn rising(_lon: f64, lat: f64) -> Option<f64> {
        Some(1_000.0 + (lat.to_degrees() - 45.0) / 0.0036 * 100.0)
    }

    fn height_of(placed: &Placed, relative: DVec3) -> f64 {
        ecef_to_geodetic(placed.ecef(relative)).height
    }

    #[test]
    fn a_pylon_stands_on_the_ground_and_its_top_its_height_over_it() {
        let placed = slope().place(&mut rising);
        assert_eq!(placed.waiting, 0);
        let line = &placed.lines[0];
        let pylon = line.supports[1];
        assert_eq!(pylon.role, Role::Pylon);
        let ground = height_of(&placed, pylon.ground);
        assert!((ground - 1_100.0).abs() < 0.5, "{ground}");
        let top = height_of(&placed, pylon.top);
        assert!(
            (top - ground - line.build.pylon_height).abs() < 0.01,
            "{top}"
        );
        // Its foot is sunk under the lowest corner of its footprint, on a
        // slope.
        let foot = height_of(&placed, pylon.foot);
        assert!(foot < ground - SUNK, "{foot}");
        assert!(foot > ground - 2.0, "{foot}");
    }

    #[test]
    fn a_station_holds_its_ropes_at_the_kind_s_height() {
        let placed = slope().place(&mut rising);
        let line = &placed.lines[0];
        for s in [line.supports[0], line.supports[2]] {
            assert_eq!(s.role, Role::Station);
            let rise = height_of(&placed, s.top) - height_of(&placed, s.ground);
            assert!((rise - line.build.station_rope_height).abs() < 0.01);
        }
    }

    #[test]
    fn a_document_s_ground_is_taken_and_the_host_s_not_asked() {
        let doc = Aerialways::from_value(&json!({
            "type": "Feature",
            "properties": { "aerialway": "gondola", "height": 25 },
            "geometry": { "type": "LineString",
                          "coordinates": [[6.0, 45.0, 1200.0], [6.0, 45.002, 1300.0],
                                          [6.0, 45.004, 1400.0]] }
        }))
        .expect("a lift");
        let placed = doc.place(&mut |_, _| panic!("the document gave every height"));
        let pylon = placed.lines[0].supports[1];
        assert!((height_of(&placed, pylon.ground) - 1_300.0).abs() < 1e-6);
        assert!((height_of(&placed, pylon.top) - 1_325.0).abs() < 1e-6);
    }

    #[test]
    fn a_line_waits_for_the_ground_under_every_support() {
        let placed = slope().place(&mut |_, lat| (lat.to_degrees() < 45.005).then_some(1_000.0));
        assert!(placed.is_empty());
        assert_eq!(placed.waiting, 1);
        assert!(
            placed.points.is_empty(),
            "nothing of a waiting line is kept"
        );
    }

    /// Two strands a side of the line, one rope each, two spans: four ropes,
    /// each starting and ending at its supports' tops, offset across.
    #[test]
    fn each_rope_runs_from_top_to_top_and_hangs_between() {
        let placed = slope().place(&mut rising);
        let line = &placed.lines[0];
        assert_eq!(line.ropes.len(), 4);
        let half = line.build.strand_spacing / 2.0;
        for (i, rope) in line.ropes.iter().enumerate() {
            let span = i / 2;
            let (a, b) = (line.supports[span], line.supports[span + 1]);
            let points = &placed.points[rope.first as usize..(rope.first + rope.count) as usize];
            let (first, last) = (points[0], points[points.len() - 1]);
            assert!((first.distance(a.top) - half).abs() < 0.01, "{i}");
            assert!((last.distance(b.top) - half).abs() < 0.01, "{i}");
            // Under the chord all along, and at most by about the kind's
            // sag: the samples are evenly spaced along the ground, so the
            // chord's point for each is at the same fraction.
            let up = (a.up + b.up).normalize();
            let n = (points.len() - 1) as f64;
            let below: Vec<f64> = points
                .iter()
                .enumerate()
                .map(|(k, p)| (first + (last - first) * (k as f64 / n) - *p).dot(up))
                .collect();
            assert!(below[1..below.len() - 1].iter().all(|b| *b > 0.0), "{i}");
            let deepest = below.iter().copied().fold(0.0, f64::max);
            let expected = line.build.sag * 400.0;
            assert!(
                (deepest - expected).abs() < 0.1 * expected,
                "{i}: {deepest}"
            );
        }
    }

    #[test]
    fn a_long_span_is_sampled_finely_and_a_short_one_still_curves() {
        let doc = Aerialways::from_value(&json!({
            "type": "FeatureCollection",
            "features": [
                { "type": "Feature", "properties": { "aerialway": "cable_car" },
                  "geometry": { "type": "LineString",
                                "coordinates": [[6.0, 45.0, 1000.0], [6.0, 45.025, 2500.0]] } },
                { "type": "Feature", "properties": { "aerialway": "rope_tow" },
                  "geometry": { "type": "LineString",
                                "coordinates": [[6.1, 45.0, 1000.0], [6.1, 45.0002, 1001.0]] } }
            ]
        }))
        .expect("lifts");
        let placed = doc.place(&mut |_, _| None);
        assert_eq!(placed.lines.len(), 2);
        let tram = &placed.lines[0];
        // Two tracks of three ropes over the one span.
        assert_eq!(tram.ropes.len(), 6);
        assert_eq!(tram.ropes[0].count as usize, MOST_PIECES + 1);
        assert_eq!(placed.lines[1].ropes[0].count as usize, FEWEST_PIECES + 1);
    }

    #[test]
    fn the_nearest_support_is_measured_from_the_eye() {
        let placed = slope().place(&mut rising);
        let top = placed.ecef(placed.lines[0].supports[0].top);
        assert!(placed.nearest(top) < 1e-6);
        assert!(placed.nearest(top + DVec3::X * 50.0) <= 50.0 + 1e-6);
        assert_eq!(Placed::default().nearest(top), f64::INFINITY);
    }
}
