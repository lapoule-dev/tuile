// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight as composed, in the tape beside its cameras:
//! `/flight/segments` (once) and `/flight/frame` (one message per tape
//! frame), `docs/23-flight-bench.md` §3.4 and §3.8. The session a tape is
//! flown in carries them too (`tuile_tape::Tape::carried`).
//!
//! The composer is the one place that knows both the camera and the ground
//! under it, so the checker and the lab read the motion from these topics
//! instead of deriving it again.
//!
//! Speeds and the turn rate are **backward differences**: the value at a
//! frame is the change since the frame before, over the tape's period (the
//! first frame takes the second's). A camera that is held is therefore at
//! exactly zero on every frame of the hold, whatever it did before; the
//! first frame after a stop is the one that still reads the motion that
//! brought it there. The ground speed is over the ground track at sea
//! level, as a waypoint path states its speeds.

use std::path::Path;

use glam::DVec3;
use serde::{Deserialize, Serialize};
use tuile_core::geo::{ecef_to_geodetic, enu_frame};
use tuile_tape::follow::Ground;
use tuile_tape::{Carried, Tape};

use crate::compose::{radii, Composed};

/// The topic of the flight's segments: one message.
pub const SEGMENTS_TOPIC: &str = "/flight/segments";
/// The topic of the flight's frames: one message per tape frame.
pub const FRAME_TOPIC: &str = "/flight/frame";
const SEGMENTS_SCHEMA: &str = "tuile.FlightSegments";
const FRAME_SCHEMA: &str = "tuile.FlightFrame";
/// The version every message of the flight states.
const VERSION: u64 = 1;

const SEGMENTS_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "description": "the scenario's segments, as composed into the tape",
  "properties": {
    "version":  {"type": "integer", "const": 1},
    "period":   {"type": "string", "description": "the tape's frame period, an exact reduced fraction of a second: 1/60"},
    "frames":   {"type": "integer", "description": "the tape's frames"},
    "segments": {"type": "array", "items": {"type": "object", "properties": {
      "index":       {"type": "integer"},
      "kind":        {"type": "string", "description": "hold, path, zoom or orbit"},
      "first_frame": {"type": "integer", "description": "its first tape frame"},
      "frames":      {"type": "integer"},
      "start_s":     {"type": "number", "description": "the tape instant of its first frame, s"},
      "end_s":       {"type": "number", "description": "the tape instant of its last frame, s"}
    }}}
  },
  "required": ["version", "period", "frames", "segments"]
}"#;

const FRAME_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "description": "one tape frame of the flight as composed",
  "properties": {
    "version":            {"type": "integer", "const": 1},
    "tape_frame":         {"type": "integer", "description": "the tape frame, from 0"},
    "tape_s":             {"type": "number", "description": "its instant, index times the period, s"},
    "segment":            {"type": "integer", "description": "the scenario segment it belongs to"},
    "segment_kind":       {"type": "string"},
    "lon_deg":            {"type": "number"},
    "lat_deg":            {"type": "number"},
    "height_m":           {"type": "number", "description": "over the ellipsoid"},
    "ground_m":           {"type": "number", "description": "the ground's height under the camera, over the ellipsoid"},
    "agl_m":              {"type": "number", "description": "height_m - ground_m"},
    "ground_speed_mps":   {"type": "number", "description": "over the ground track at sea level"},
    "vertical_speed_mps": {"type": "number", "description": "positive upwards"},
    "heading_deg":        {"type": "number", "description": "from north through east, [0, 360)"},
    "pitch_deg":          {"type": "number", "description": "over the horizon"},
    "turn_rate_dps":      {"type": "number", "description": "positive clockwise seen from above"}
  },
  "required": ["version", "tape_frame", "tape_s", "segment", "segment_kind", "lon_deg", "lat_deg",
               "height_m", "ground_m", "agl_m", "ground_speed_mps", "vertical_speed_mps",
               "heading_deg", "pitch_deg", "turn_rate_dps"]
}"#;

/// One scenario segment as composed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub index: u16,
    /// `path`, `hold`, `zoom` or `orbit`.
    pub kind: String,
    /// Its first tape frame.
    pub first_frame: u64,
    pub frames: u64,
    /// The tape instants of its first and last frames, seconds.
    pub start_s: f64,
    pub end_s: f64,
}

/// The flight's segments as the tape states them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segments {
    /// The tape's frame period, `<num>/<den>` seconds.
    pub period: String,
    pub frames: u64,
    pub segments: Vec<Segment>,
}

/// One tape frame of the flight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub tape_frame: u64,
    /// Its instant: the index times the tape's period, seconds.
    pub tape_s: f64,
    /// The scenario segment it belongs to.
    pub segment: u16,
    /// `path`, `hold`, `zoom` or `orbit`.
    pub segment_kind: String,
    pub lon_deg: f64,
    pub lat_deg: f64,
    /// Over the ellipsoid, metres.
    pub height_m: f64,
    /// The ground's height under the camera, over the ellipsoid, metres.
    pub ground_m: f64,
    /// `height_m - ground_m`.
    pub agl_m: f64,
    pub ground_speed_mps: f64,
    /// Positive upwards.
    pub vertical_speed_mps: f64,
    /// Degrees from north through east, in [0, 360). Not defined looking
    /// straight up or down, where it reads 0.
    pub heading_deg: f64,
    /// Degrees over the horizon.
    pub pitch_deg: f64,
    /// Degrees a second, positive clockwise seen from above.
    pub turn_rate_dps: f64,
}

/// The flight's rows, over `ground`.
pub fn rows(composed: &Composed, ground: &dyn Ground) -> Result<Vec<Row>, String> {
    let dt = composed.pace.period_s();
    let mut kind_of = vec![("", 0u16); composed.frames.len()];
    for (index, span) in composed.spans.iter().enumerate() {
        for slot in &mut kind_of[span.first..span.first + span.frames] {
            *slot = (span.kind, index as u16);
        }
    }
    struct Seen {
        lon: f64,
        lat: f64,
        height: f64,
        heading: f64,
        pitch: f64,
    }
    let seen: Vec<Seen> = composed
        .frames
        .iter()
        .map(|f| {
            let g = ecef_to_geodetic(DVec3::from(f.position));
            let enu = enu_frame(g);
            let d = DVec3::from(f.direction);
            let (east, north, up) = (d.dot(enu.x_axis), d.dot(enu.y_axis), d.dot(enu.z_axis));
            Seen {
                lon: g.lon.to_degrees(),
                lat: g.lat.to_degrees(),
                height: g.height,
                heading: east.atan2(north).to_degrees().rem_euclid(360.0),
                pitch: up.clamp(-1.0, 1.0).asin().to_degrees(),
            }
        })
        .collect();
    // What changed since the frame before, as (ground metres, up metres,
    // degrees turned).
    let step = |k: usize| {
        let (a, b) = (&seen[k - 1], &seen[k]);
        let (meridian, prime) = radii(a.lat);
        let north = (b.lat - a.lat).to_radians() * meridian;
        let east = (b.lon - a.lon).to_radians() * prime * a.lat.to_radians().cos();
        let mut turn = b.heading - a.heading;
        if turn > 180.0 {
            turn -= 360.0;
        } else if turn < -180.0 {
            turn += 360.0;
        }
        (north.hypot(east), b.height - a.height, turn)
    };
    (0..seen.len())
        .map(|k| {
            let s = &seen[k];
            let ground_m = ground
                .height(s.lon, s.lat)
                .ok_or_else(|| format!("the ground is not known at {:.5},{:.5}", s.lon, s.lat))?;
            let (along, up, turn) = if seen.len() < 2 {
                (0.0, 0.0, 0.0)
            } else {
                step(k.max(1))
            };
            Ok(Row {
                tape_frame: k as u64,
                tape_s: composed.pace.time_of(k as u64),
                segment: kind_of[k].1,
                segment_kind: kind_of[k].0.to_owned(),
                lon_deg: s.lon,
                lat_deg: s.lat,
                height_m: s.height,
                ground_m,
                agl_m: s.height - ground_m,
                ground_speed_mps: along / dt,
                vertical_speed_mps: up / dt,
                heading_deg: s.heading,
                pitch_deg: s.pitch,
                turn_rate_dps: turn / dt,
            })
        })
        .collect()
}

/// The flight's segments, from the composition.
pub fn segments(composed: &Composed) -> Segments {
    let pace = composed.pace;
    Segments {
        period: pace.to_text(),
        frames: composed.frames.len() as u64,
        segments: composed
            .spans
            .iter()
            .enumerate()
            .map(|(index, span)| {
                let first = span.first as u64;
                let last = (span.first + span.frames).saturating_sub(1) as u64;
                Segment {
                    index: index as u16,
                    kind: span.kind.to_owned(),
                    first_frame: first,
                    frames: span.frames as u64,
                    start_s: pace.time_of(first),
                    end_s: pace.time_of(last),
                }
            })
            .collect(),
    }
}

/// A message's JSON: `value`'s fields and its `version`.
fn message<T: Serialize>(value: &T) -> Result<String, String> {
    let mut json = serde_json::to_value(value).map_err(|e| e.to_string())?;
    let object = json
        .as_object_mut()
        .ok_or("a flight message is a JSON object")?;
    object.insert("version".to_owned(), VERSION.into());
    Ok(json.to_string())
}

/// `value` from a message's JSON, refused when it states another version.
fn parse<T: for<'de> Deserialize<'de>>(topic: &str, json: &str) -> Result<T, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("{topic}: {e}"))?;
    match value.get("version").and_then(serde_json::Value::as_u64) {
        Some(VERSION) => {}
        other => return Err(format!("{topic}: version {other:?}, not {VERSION}")),
    }
    serde_json::from_value(value).map_err(|e| format!("{topic}: {e}"))
}

/// Writes the composition to `path` as a tape that states its wall frame
/// period, the flight beside its cameras: `/flight/segments` on the first
/// frame, and each frame's `/flight/frame` on that frame. `rows` are
/// [`rows`] of the same composition. Returns the number of frames written.
pub fn write_tape(composed: &Composed, rows: &[Row], path: &Path) -> Result<u64, String> {
    if rows.len() != composed.frames.len() {
        return Err(format!(
            "{} rows for {} frames: the flight is not of this composition",
            rows.len(),
            composed.frames.len()
        ));
    }
    let segments = message(&segments(composed))?;
    let mut tape = Tape::recording(path).map_err(|e| e.to_string())?;
    tape.set_pace(composed.pace).map_err(|e| e.to_string())?;
    for (k, (frame, row)) in composed.frames.iter().zip(rows).enumerate() {
        tape.push(*frame);
        if k == 0 {
            tape.push_json(
                SEGMENTS_TOPIC,
                SEGMENTS_SCHEMA,
                SEGMENTS_JSON_SCHEMA,
                &segments,
            );
        }
        tape.push_json(FRAME_TOPIC, FRAME_SCHEMA, FRAME_JSON_SCHEMA, &message(row)?);
    }
    tape.finish().map_err(|e| e.to_string())
}

/// The flight that `carried` messages hold — a tape's or a session's
/// (`tuile_tape::Tape::carried`): its segments and its frames, in order.
pub fn from_carried(carried: &[Carried]) -> Result<(Segments, Vec<Row>), String> {
    let mut segments = None;
    let mut rows = Vec::new();
    for m in carried {
        match m.topic.as_str() {
            SEGMENTS_TOPIC => {
                if segments
                    .replace(parse::<Segments>(&m.topic, &m.json)?)
                    .is_some()
                {
                    return Err(format!("{SEGMENTS_TOPIC} twice"));
                }
            }
            FRAME_TOPIC => rows.push(parse::<Row>(&m.topic, &m.json)?),
            _ => {}
        }
    }
    let segments = segments.ok_or_else(|| format!("no {SEGMENTS_TOPIC}"))?;
    Ok((segments, rows))
}

/// Reads the flight back from the tape at `path`.
pub fn read(path: &Path) -> Result<(Segments, Vec<Row>), String> {
    let tape = Tape::replaying(path).map_err(|e| format!("{}: {e}", path.display()))?;
    from_carried(tape.carried())
}
