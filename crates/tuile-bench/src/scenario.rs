// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scenario file, read and checked: `docs/23-flight-bench.md` §3.8.
//!
//! The file is TOML. This module owns its shape and what is wrong with a
//! shape; [`crate::compose`] turns a checked scenario into a tape.

use serde::Deserialize;
use tuile_tape::follow::Follow;
use tuile_tape::waypoints::Waypoint;
use tuile_tape::Pace;

/// The vertical field of view when a scenario states none, degrees: the
/// zoom and orbit generators' own.
pub const DEFAULT_FOVY_DEG: f64 = 45.0;

/// The file as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    scenario: Head,
    /// The network profile belongs to the runner, not to the composer: it is
    /// accepted and left unread.
    #[serde(default)]
    #[allow(dead_code)]
    network: Option<toml::Value>,
    follow: FollowFile,
    segment: Vec<Segment>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    name: String,
    corridor: Option<String>,
    corridor_digest: Option<String>,
    viewport: Option<[u32; 2]>,
    refresh_hz: u32,
    pace: String,
    wall_period_s: Option<f64>,
    scene_instant_utc: Option<String>,
    repetitions: Option<u32>,
    fovy_deg: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowFile {
    lead_s: f64,
    smooth_s: f64,
    clearance_m: f64,
    sample_s: Option<f64>,
}

/// One stretch of the flight.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Segment {
    /// Waypoints, speeds being ground speeds over the plan track, m/s.
    Path { waypoints: Vec<String> },
    /// The camera still, for `seconds`.
    Hold { seconds: f64 },
    /// Straight up or down the local vertical, geometrically in the height
    /// above the ground, to `to_agl_m`.
    Zoom { to_agl_m: f64, seconds: f64 },
    /// Around a point on the ground, always looking at it. `turns` are
    /// clockwise seen from above when positive. The camera starts where the
    /// flight is, or at `start_deg` (the bearing of the camera from the
    /// centre) when the orbit comes first.
    Orbit {
        centre: String,
        radius_m: f64,
        agl_m: f64,
        turns: f64,
        seconds: f64,
        start_deg: Option<f64>,
    },
}

impl Segment {
    /// What the file calls it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Path { .. } => "path",
            Self::Hold { .. } => "hold",
            Self::Zoom { .. } => "zoom",
            Self::Orbit { .. } => "orbit",
        }
    }
}

/// A scenario, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub corridor: Option<String>,
    pub corridor_digest: Option<String>,
    pub viewport: Option<[u32; 2]>,
    /// Frames a second of the wall, and so of the tape.
    pub refresh_hz: u32,
    pub scene_instant_utc: Option<String>,
    pub repetitions: Option<u32>,
    pub fovy_deg: f64,
    pub follow: Follow,
    pub segments: Vec<Segment>,
}

impl Scenario {
    /// Reads a scenario file's text and refuses what is wrong with it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| format!("scenario: {e}"))?;
        let head = file.scenario;
        if !head
            .name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            || head.name.is_empty()
        {
            return Err(format!(
                "scenario.name is lower-case ASCII, digits and `-`, not {:?}",
                head.name
            ));
        }
        if head.pace != "wall" {
            return Err(format!(
                "scenario.pace is \"wall\": the bench always flies on the wall clock, not {:?}",
                head.pace
            ));
        }
        if head.refresh_hz == 0 {
            return Err("scenario.refresh_hz is above zero".to_owned());
        }
        if let Some(stated) = head.wall_period_s {
            let own = 1.0 / f64::from(head.refresh_hz);
            if (stated - own).abs() > 1e-12 {
                return Err(format!(
                    "scenario.wall_period_s {stated} is not 1 / refresh_hz ({own}): the tape's \
                     period is exact, so it is derived from refresh_hz and a stated period \
                     must agree"
                ));
            }
        }
        let fovy_deg = head.fovy_deg.unwrap_or(DEFAULT_FOVY_DEG);
        if !(fovy_deg > 0.0 && fovy_deg < 180.0) {
            return Err(format!(
                "scenario.fovy_deg is within (0, 180), not {fovy_deg}"
            ));
        }
        let follow = Follow {
            lead_s: file.follow.lead_s,
            smooth_s: file.follow.smooth_s,
            clearance_m: file.follow.clearance_m,
            sample_s: file.follow.sample_s,
        };
        follow.check().map_err(|e| format!("follow: {e}"))?;
        let scenario = Self {
            name: head.name,
            corridor: head.corridor,
            corridor_digest: head.corridor_digest,
            viewport: head.viewport,
            refresh_hz: head.refresh_hz,
            scene_instant_utc: head.scene_instant_utc,
            repetitions: head.repetitions,
            fovy_deg,
            follow,
            segments: file.segment,
        };
        scenario.check()?;
        Ok(scenario)
    }

    /// The tape's frame period on the wall: exact.
    pub fn pace(&self) -> Result<Pace, String> {
        Pace::per_second(u64::from(self.refresh_hz))
    }

    fn check(&self) -> Result<(), String> {
        // The still frames are what the detectors' defaults are derived from,
        // and a run that starts moving has no still reference to compare to.
        match self.segments.first() {
            Some(Segment::Hold { .. }) => {}
            Some(other) => {
                return Err(format!(
                    "a scenario starts with a hold (the still frames of the checker), not a {}",
                    other.kind()
                ))
            }
            None => return Err("a scenario has segments".to_owned()),
        }
        if self
            .segments
            .iter()
            .all(|s| matches!(s, Segment::Hold { .. }))
        {
            return Err(
                "a scenario with only holds has nowhere to be: add a path or an orbit".to_owned(),
            );
        }
        for (index, segment) in self.segments.iter().enumerate() {
            self.check_segment(segment)
                .map_err(|e| format!("segment {index} ({}): {e}", segment.kind()))?;
        }
        Ok(())
    }

    fn check_segment(&self, segment: &Segment) -> Result<(), String> {
        let seconds_of = |seconds: f64| {
            if !(seconds.is_finite() && seconds > 0.0) {
                return Err(format!("seconds is above zero, not {seconds}"));
            }
            if seconds * f64::from(self.refresh_hz) < 1.0 {
                return Err(format!("{seconds} s is less than one frame"));
            }
            Ok(())
        };
        match segment {
            Segment::Hold { seconds } => seconds_of(*seconds),
            Segment::Zoom { to_agl_m, seconds } => {
                seconds_of(*seconds)?;
                finite_above_zero("to_agl_m", *to_agl_m)
            }
            Segment::Orbit {
                centre,
                radius_m,
                agl_m,
                turns,
                seconds,
                start_deg,
            } => {
                seconds_of(*seconds)?;
                finite_above_zero("radius_m", *radius_m)?;
                finite_above_zero("agl_m", *agl_m)?;
                if !(turns.is_finite() && *turns != 0.0) {
                    return Err(format!("turns is not zero, not {turns}"));
                }
                if let Some(start) = start_deg {
                    if !start.is_finite() {
                        return Err(format!("start_deg is a number, not {start}"));
                    }
                }
                centre_of(centre).map(|_| ())
            }
            Segment::Path { waypoints } => {
                if waypoints.len() < 2 {
                    return Err("a path has two waypoints at least".to_owned());
                }
                let parsed = waypoints_of(waypoints)?;
                if parsed.iter().any(|w| w.agl_m.is_none()) {
                    return Err(
                        "every waypoint of a path states its height above the ground (agl=): \
                         a scenario's heights are resolved against the corridor's terrain"
                            .to_owned(),
                    );
                }
                Ok(())
            }
        }
    }
}

fn finite_above_zero(what: &str, value: f64) -> Result<(), String> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(format!("{what} is above zero, not {value}"))
    }
}

/// The waypoints a path's words state.
pub(crate) fn waypoints_of(words: &[String]) -> Result<Vec<Waypoint>, String> {
    words
        .iter()
        .enumerate()
        .map(|(i, w)| Waypoint::parse(w).map_err(|e| format!("waypoint {i}: {e}")))
        .collect()
}

/// `"<lon>,<lat>"`, degrees.
pub(crate) fn centre_of(text: &str) -> Result<(f64, f64), String> {
    let numbers: Vec<f64> = text
        .split(',')
        .map(|n| n.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("centre is \"<lon>,<lat>\" in degrees, not {text:?}"))?;
    match numbers.as_slice() {
        [lon, lat] if lon.is_finite() && lat.abs() <= 90.0 => Ok((*lon, *lat)),
        _ => Err(format!(
            "centre is \"<lon>,<lat>\" in degrees, not {text:?}"
        )),
    }
}
