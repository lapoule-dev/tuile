// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scenario composed into frames: `docs/23-flight-bench.md` §3.8.
//!
//! Every height above the ground is resolved here, against the [`Ground`]
//! the caller hands in (the corridor's own terrain, read by
//! [`crate::terrain::TerrainGround`]); the frames that come out are ECEF
//! cameras, and `tuile-tape` reads no terrain.
//!
//! Each segment starts where the one before it ended, and a scenario whose
//! segments do not join is refused ([`JOIN_M`], [`JOIN_DEG`]). A `hold` has
//! no pose of its own: it takes where the camera is, or, at the head of the
//! scenario, where the next segment begins.

use glam::DVec3;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};
use tuile_tape::follow::Ground;
use tuile_tape::travel::Place;
use tuile_tape::waypoints::{Length, Waypoint, WaypointPath};
use tuile_tape::{Frame, Pace};

use crate::scenario::{centre_of, waypoints_of, Scenario, Segment};

/// How far apart, metres, one segment's last camera and the next one's first
/// may be and still join.
pub const JOIN_M: f64 = 10.0;
/// How far apart, degrees, their looks may be.
pub const JOIN_DEG: f64 = 2.0;
/// Waypoints a turn of an orbit is flown through.
const ORBIT_WAYPOINTS_PER_TURN: f64 = 72.0;

/// Where a segment sits in the composed frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub kind: &'static str,
    /// The index of its first frame.
    pub first: usize,
    pub frames: usize,
}

/// A scenario flown: its frames, the period of each on the wall, and where
/// each segment sits.
#[derive(Debug, Clone, PartialEq)]
pub struct Composed {
    pub frames: Vec<Frame>,
    pub pace: Pace,
    pub spans: Vec<Span>,
}

impl Composed {
    /// The wall time of the flight, seconds.
    pub fn duration_s(&self) -> f64 {
        self.pace.time_of(self.frames.len() as u64)
    }
}

/// `scenario` composed over `ground`.
pub fn compose(scenario: &Scenario, ground: &dyn Ground) -> Result<Composed, String> {
    let pace = scenario.pace()?;
    let hz = f64::from(scenario.refresh_hz);
    // First pass: every segment that moves, from where the one before ended.
    let mut flown: Vec<Option<Vec<Frame>>> = Vec::with_capacity(scenario.segments.len());
    let mut last: Option<Frame> = None;
    for (index, segment) in scenario.segments.iter().enumerate() {
        let frames = match segment {
            Segment::Hold { .. } => None,
            moving => {
                let frames = fly(moving, scenario, ground, last.as_ref())
                    .map_err(|e| format!("segment {index} ({}): {e}", moving.kind()))?;
                // A zoom's cameras follow the one it starts from: it joins
                // by construction, and its first is a step on.
                let joined = !matches!(moving, Segment::Zoom { .. });
                if let (true, Some(before), Some(first)) = (joined, last.as_ref(), frames.first()) {
                    joins(before, first)
                        .map_err(|e| format!("segment {index} ({}): {e}", moving.kind()))?;
                }
                Some(frames)
            }
        };
        if let Some(end) = frames.as_ref().and_then(|f| f.last()) {
            last = Some(*end);
        }
        flown.push(frames);
    }
    // Second pass: the frames in order, the holds between them.
    let mut out: Vec<Frame> = Vec::new();
    let mut spans = Vec::new();
    let mut at: Option<Frame> = None;
    for (index, segment) in scenario.segments.iter().enumerate() {
        let first = out.len();
        match (&flown[index], segment) {
            (Some(frames), _) => {
                // The first camera of a segment that follows another is the
                // one the other ended on: it is not drawn twice.
                let skip = usize::from(at.is_some() && !matches!(segment, Segment::Zoom { .. }));
                out.extend(frames.iter().skip(skip));
                at = frames.last().copied();
            }
            (None, Segment::Hold { seconds }) => {
                let pose = at
                    .or_else(|| {
                        flown[index..]
                            .iter()
                            .flatten()
                            .next()
                            .and_then(|f| f.first().copied())
                    })
                    .ok_or_else(|| "a hold with no camera to hold".to_owned())?;
                let n = (seconds * hz).round() as usize;
                out.extend(std::iter::repeat_n(pose, n));
                at = Some(pose);
            }
            (None, _) => return Err(format!("segment {index} was not flown")),
        }
        spans.push(Span {
            kind: segment.kind(),
            first,
            frames: out.len() - first,
        });
    }
    Ok(Composed {
        frames: out,
        pace,
        spans,
    })
}

fn fly(
    segment: &Segment,
    scenario: &Scenario,
    ground: &dyn Ground,
    from: Option<&Frame>,
) -> Result<Vec<Frame>, String> {
    let hz = f64::from(scenario.refresh_hz);
    match segment {
        Segment::Hold { .. } => Err("a hold is not flown".to_owned()),
        Segment::Path { waypoints } => {
            path(waypoints_of(waypoints)?, Length::Natural, scenario, ground)
        }
        Segment::Zoom { to_agl_m, seconds } => {
            let from =
                from.ok_or("a zoom starts from where the camera is: it cannot come first")?;
            zoom(from, *to_agl_m, (seconds * hz).round() as usize, ground)
        }
        Segment::Orbit {
            centre,
            radius_m,
            agl_m,
            turns,
            seconds,
            start_deg,
        } => {
            let (lon, lat) = centre_of(centre)?;
            let start =
                match (from, start_deg) {
                    (Some(from), _) => bearing_from(lon, lat, from),
                    (None, Some(start)) => *start,
                    (None, None) => return Err(
                        "an orbit that comes first states start_deg, the bearing of the camera \
                         from the centre"
                            .to_owned(),
                    ),
                };
            let waypoints = orbit_waypoints(
                (lon, lat),
                *radius_m,
                *agl_m,
                *turns,
                *seconds,
                start,
                ground,
            )?;
            path(waypoints, Length::Seconds(*seconds), scenario, ground)
        }
    }
}

fn path(
    waypoints: Vec<Waypoint>,
    length: Length,
    scenario: &Scenario,
    ground: &dyn Ground,
) -> Result<Vec<Frame>, String> {
    WaypointPath {
        waypoints,
        length,
        fps: f64::from(scenario.refresh_hz),
        fovy_deg: scenario.fovy_deg,
        start_utc: None,
    }
    .cameras_over(ground, &scenario.follow)
}

/// Straight along the local vertical of the camera's place, its look held,
/// the height above the ground going to `to_agl_m` by a constant ratio a
/// frame, as a wheel does. The first camera is the start's, which the caller
/// has already drawn: `frames` cameras follow it, the last at `to_agl_m`.
fn zoom(
    from: &Frame,
    to_agl_m: f64,
    frames: usize,
    ground: &dyn Ground,
) -> Result<Vec<Frame>, String> {
    let here = ecef_to_geodetic(DVec3::from(from.position));
    let (lon_deg, lat_deg) = (here.lon.to_degrees(), here.lat.to_degrees());
    let floor = ground
        .height(lon_deg, lat_deg)
        .ok_or_else(|| format!("the ground is not known at {lon_deg:.5},{lat_deg:.5}"))?;
    let from_agl = here.height - floor;
    if from_agl <= 0.0 {
        return Err(format!(
            "the camera is {from_agl:.1} m over the ground at {lon_deg:.5},{lat_deg:.5}: a zoom \
             starts above it"
        ));
    }
    Ok((1..=frames)
        .map(|i| {
            let t = i as f64 / frames as f64;
            let agl = from_agl * (to_agl_m / from_agl).powf(t);
            let position = geodetic_to_ecef(Geodetic {
                height: floor + agl,
                ..here
            });
            Frame {
                position: position.to_array(),
                ..*from
            }
        })
        .collect())
}

/// The waypoints of an orbit: a circle of `radius_m` round the centre at
/// `agl_m` over the ground, from the bearing `start_deg` (of the camera from
/// the centre), each looking at the centre's ground.
fn orbit_waypoints(
    centre: (f64, f64),
    radius_m: f64,
    agl_m: f64,
    turns: f64,
    seconds: f64,
    start_deg: f64,
    ground: &dyn Ground,
) -> Result<Vec<Waypoint>, String> {
    let target = ground.height(centre.0, centre.1).ok_or_else(|| {
        format!(
            "the ground is not known at the centre {},{}",
            centre.0, centre.1
        )
    })?;
    let speed = std::f64::consts::TAU * radius_m * turns.abs() / seconds;
    let steps = (turns.abs() * ORBIT_WAYPOINTS_PER_TURN).ceil().max(8.0) as usize;
    (0..=steps)
        .map(|i| {
            let bearing = start_deg + 360.0 * turns * i as f64 / steps as f64;
            let (lon_deg, lat_deg) = offset(centre, bearing, radius_m);
            let floor = ground
                .height(lon_deg, lat_deg)
                .ok_or_else(|| format!("the ground is not known at {lon_deg:.5},{lat_deg:.5}"))?;
            let pitch = (target - (floor + agl_m)).atan2(radius_m).to_degrees();
            Ok(Waypoint {
                place: Place {
                    lon_deg,
                    lat_deg,
                    height_m: 0.0,
                },
                agl_m: Some(agl_m),
                heading_deg: (bearing + 180.0).rem_euclid(360.0),
                pitch_deg: pitch,
                speed: (i == 0 || i == steps).then_some(speed),
            })
        })
        .collect()
}

/// WGS84: the meridian's and the prime vertical's radii of curvature at a
/// latitude, metres.
pub(crate) fn radii(lat_deg: f64) -> (f64, f64) {
    const A: f64 = 6_378_137.0;
    const E2: f64 = 0.006_694_379_990_14;
    let s = lat_deg.to_radians().sin();
    let w = (1.0 - E2 * s * s).sqrt();
    (A * (1.0 - E2) / (w * w * w), A / w)
}

/// The place `distance_m` from `centre` at `bearing_deg` (from north through
/// east), on the local tangent plane of the centre: exact at the centre,
/// off by a metre at a few kilometres.
pub fn offset(centre: (f64, f64), bearing_deg: f64, distance_m: f64) -> (f64, f64) {
    let (meridian, prime) = radii(centre.1);
    let b = bearing_deg.to_radians();
    let north = distance_m * b.cos();
    let east = distance_m * b.sin();
    (
        centre.0 + (east / (prime * centre.1.to_radians().cos())).to_degrees(),
        centre.1 + (north / meridian).to_degrees(),
    )
}

/// The bearing of a camera from `centre`, degrees from north through east,
/// the inverse of [`offset`].
fn bearing_from(lon_deg: f64, lat_deg: f64, camera: &Frame) -> f64 {
    let here = ecef_to_geodetic(DVec3::from(camera.position));
    let (meridian, prime) = radii(lat_deg);
    let north = (here.lat.to_degrees() - lat_deg).to_radians() * meridian;
    let east = (here.lon.to_degrees() - lon_deg).to_radians() * prime * lat_deg.to_radians().cos();
    east.atan2(north).to_degrees().rem_euclid(360.0)
}

/// Whether `next` starts where `before` ended.
fn joins(before: &Frame, next: &Frame) -> Result<(), String> {
    let apart = DVec3::from(before.position).distance(DVec3::from(next.position));
    let turned = DVec3::from(before.direction)
        .dot(DVec3::from(next.direction))
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees();
    if apart > JOIN_M || turned > JOIN_DEG {
        return Err(format!(
            "does not join the segment before it: it starts {apart:.1} m and {turned:.2}° from \
             where that one ended (at most {JOIN_M} m and {JOIN_DEG}°)"
        ));
    }
    Ok(())
}
