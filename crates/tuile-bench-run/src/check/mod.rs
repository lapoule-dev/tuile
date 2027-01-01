// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The checker (`docs/23-flight-bench.md` §3.7, §4, §5, lot L8): reads a
//! stored run's `session.mcap` and writes it again with `/anomalies`, the
//! summary (`tuile.bench.summary`) and the manifest completed, the manifest
//! last.
//!
//! What it evaluates today (L8a):
//! - `hole_missing`, from `/aux/ids` and `/camera`, and its `holes` row (the
//!   union of the hole detectors evaluated, so far that one);
//! - `download_delay`, from the waits of the lifecycle ([`delay`]);
//! - the validity reason it owns, `topics_dropped`, from `/budget/dropped`.
//!
//! What it cannot evaluate it says, in the manifest's
//! `checker.unevaluated` and the summary's `unevaluated`, and writes no row
//! for: the other detectors (L8b–e), and the hole detectors of a session
//! without `/aux/ids` (L5 writes them).

pub mod delay;
pub mod holes;
pub mod read;

use std::collections::BTreeMap;
use std::io::{Seek, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::proto;
use crate::runner::{MANIFEST, MANIFEST_SCHEMA};
use crate::session::{self, Additions, Record, Topic};
use crate::video::NANOS_PER_FRAME;
use read::{Camera, Read};

pub const ANOMALIES_TOPIC: &str = "/anomalies";
pub const SUMMARY: &str = "tuile.bench.summary";
pub const SUMMARY_SCHEMA: u32 = 1;

/// The detectors in the order a frame's messages are written (§3.7).
pub const DETECTORS: [&str; 8] = [
    "hole_missing",
    "hole_coarse",
    "hole_texture_late",
    "holes",
    "flicker",
    "texture_change",
    "vertex_change",
    "download_delay",
];

/// The figures in the order of the page's strips.
pub const FIGURES: [&str; 5] = [
    "holes",
    "download_delay",
    "flicker",
    "texture_change",
    "vertex_change",
];

/// Not written by L8a: their lots are to come.
const LATER: [&str; 5] = [
    "hole_coarse",
    "hole_texture_late",
    "flicker",
    "texture_change",
    "vertex_change",
];

/// What a check wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub manifest: Value,
    pub summary: Value,
    /// `/anomalies` messages, by detector.
    pub rows: BTreeMap<String, u64>,
}

/// The camera flown at `step`: the last `/camera` at or before it.
fn camera_at(cameras: &[Camera], step: u64) -> Option<&Camera> {
    let at = cameras.partition_point(|c| c.step <= step);
    at.checked_sub(1).map(|i| &cameras[i])
}

/// The flight's row at `tape_s`, interpolated between the composed rows
/// around it; the segment is the earlier row's.
fn flight_at(flight: &[read::Flight], tape_s: f64) -> Option<(u64, f64, f64)> {
    let at = flight.partition_point(|r| r.tape_s <= tape_s);
    let before = flight.get(at.checked_sub(1)?)?;
    let Some(after) = flight.get(at) else {
        return Some((before.segment, before.ground_speed_mps, before.agl_m));
    };
    let span = after.tape_s - before.tape_s;
    let k = if span > 0.0 {
        (tape_s - before.tape_s) / span
    } else {
        0.0
    };
    let lerp = |a: f64, b: f64| a + (b - a) * k;
    Some((
        before.segment,
        lerp(before.ground_speed_mps, after.ground_speed_mps),
        lerp(before.agl_m, after.agl_m),
    ))
}

/// The per-frame fields every detector's row of the frame repeats.
fn frame_fields(read: &Read) -> Vec<serde_json::Map<String, Value>> {
    let walls: Vec<Option<f64>> = read
        .pace
        .iter()
        .map(|p| read.walls.get(&p.step).copied())
        .collect();
    let first = walls.iter().flatten().next().copied();
    let mut durations: Vec<Option<f64>> = walls
        .windows(2)
        .map(|w| match (w[0], w[1]) {
            (Some(a), Some(b)) => Some((b - a).max(0.0)),
            _ => None,
        })
        .collect();
    let mut known: Vec<f64> = durations.iter().flatten().copied().collect();
    known.sort_by(f64::total_cmp);
    durations.push(delay::quantile(&known, 0.5));
    read.pace
        .iter()
        .zip(walls.iter().zip(&durations))
        .map(|(p, (wall, duration))| {
            let mut m = serde_json::Map::new();
            m.insert("version".into(), json!(1));
            m.insert("frame".into(), json!(p.frame));
            m.insert("step".into(), json!(p.step));
            if let Some(tape_s) = p.tape_s {
                m.insert("tape_s".into(), json!(tape_s));
                if let Some((segment, speed, agl)) = flight_at(&read.flight, tape_s) {
                    m.insert("segment".into(), json!(segment));
                    m.insert("ground_speed_mps".into(), json!(speed));
                    m.insert("agl_m".into(), json!(agl));
                }
            }
            if let (Some(wall), Some(first)) = (wall, first) {
                m.insert("wall_s".into(), json!(wall - first));
            }
            if let Some(d) = duration {
                m.insert("frame_s".into(), json!(d));
            }
            m
        })
        .collect()
}

/// One row: the frame's fields and the detector's.
fn row(fields: &serde_json::Map<String, Value>, detector: &str, values: Value) -> Value {
    let mut m = fields.clone();
    m.insert("detector".into(), json!(detector));
    if let Value::Object(v) = values {
        m.extend(v);
    }
    for key in ["level_from", "level_to", "role_to", "after_cancel"] {
        m.entry(key).or_insert(Value::Null);
    }
    Value::Object(m)
}

/// A pixel detector's values for a frame.
fn pixel_values(f: &holes::Flagged) -> Value {
    json!({
        "pixels": f.pixels,
        "fraction": if f.total > 0 { f.pixels as f64 / f.total as f64 } else { 0.0 },
        "magnitude": if f.pixels > 0 { json!(f.largest) } else { Value::Null },
        "events": f.events,
        "worst_resource": Value::Null,
    })
}

/// Per detector: frames flagged, pixels, events, the largest magnitude.
#[derive(Default)]
struct Totals {
    rows: u64,
    frames_flagged: u64,
    pixels: u64,
    events: u64,
    magnitude_max: Option<f64>,
}

impl Totals {
    fn add(&mut self, row: &Value) {
        self.rows += 1;
        let pixels = row["pixels"].as_u64().unwrap_or(0);
        let events = row["events"].as_u64().unwrap_or(0);
        if pixels > 0 || events > 0 {
            self.frames_flagged += 1;
        }
        self.pixels += pixels;
        self.events += events;
        if let Some(m) = row["magnitude"].as_f64() {
            self.magnitude_max = Some(self.magnitude_max.map_or(m, |x| x.max(m)));
        }
    }
}

/// Checks a closed, stored session into `out`.
pub fn check<W: Write + Seek>(recorded: &[u8], out: W) -> Result<Checked, String> {
    let manifest_record = session::record(recorded, MANIFEST)?
        .ok_or("the session has no manifest: it is not a finished run")?;
    let mut manifest: Value = serde_json::from_str(
        manifest_record
            .get("json")
            .ok_or("the manifest record has no json")?,
    )
    .map_err(|e| format!("the manifest: {e}"))?;
    let read = read::read(recorded)?;
    if read.topics.contains_key(ANOMALIES_TOPIC) {
        return Err("the session is checked already: it has /anomalies".to_owned());
    }

    let fields = frame_fields(&read);
    let times = delay::frame_times(&read);
    let waits = delay::waits(&read, &times);
    let at_frames = delay::at_frames(&waits, &times);
    let planes: BTreeMap<u64, &read::IdsPlane> = read.ids.iter().map(|p| (p.frame, p)).collect();
    let pixels_evaluated = !read.ids.is_empty();

    let mut messages = Vec::new();
    let mut totals: BTreeMap<&str, Totals> = BTreeMap::new();
    let mut hole_screen_s = 0.0;
    let mut flight_s = 0.0;
    let mut aux_frames = 0u64;
    for (index, pace) in read.pace.iter().enumerate() {
        let f = &fields[index];
        let frame_s = f.get("frame_s").and_then(Value::as_f64).unwrap_or(0.0);
        flight_s += frame_s;
        let stamp = pace.step * NANOS_PER_FRAME;
        let mut rows = Vec::new();
        let plane = planes.get(&pace.frame);
        let camera = camera_at(&read.cameras, pace.step);
        if let (Some(plane), Some(camera)) = (plane, camera) {
            aux_frames += 1;
            let missing = holes::missing(plane, camera);
            let values = pixel_values(&missing);
            hole_screen_s += values["fraction"].as_f64().unwrap_or(0.0) * frame_s;
            rows.push(row(f, "hole_missing", values.clone()));
            rows.push(row(f, "holes", values));
        }
        let at = &at_frames[index];
        rows.push(row(
            f,
            "download_delay",
            json!({
                "pixels": 0,
                "fraction": 0.0,
                "magnitude": at.longest_s,
                "events": at.waiting,
                "worst_resource": at.longest,
            }),
        ));
        for r in rows {
            let detector = r["detector"].as_str().unwrap_or("").to_owned();
            totals
                .entry(
                    DETECTORS
                        .iter()
                        .find(|d| **d == detector)
                        .copied()
                        .unwrap_or("unknown"),
                )
                .or_default()
                .add(&r);
            let json = serde_json::to_vec(&r).map_err(|e| e.to_string())?;
            let bytes = proto::encode(proto::message_of(ANOMALIES_TOPIC), &json)?;
            messages.push((stamp, bytes));
        }
    }

    let mut unevaluated: Vec<&str> = LATER.to_vec();
    if !pixels_evaluated {
        unevaluated.splice(0..0, ["hole_missing", "holes"]);
    }
    let evaluated: Vec<&str> = DETECTORS
        .iter()
        .copied()
        .filter(|d| !unevaluated.contains(d))
        .collect();

    // Validity: the reason the checker owns.
    let validity = &mut manifest["validity"];
    let mut reasons: Vec<Value> = validity["reasons"].as_array().cloned().unwrap_or_default();
    let mut still: Vec<Value> = validity["unevaluated"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(dropped) = &read.dropped {
        still.retain(|r| r != "topics_dropped");
        if dropped.values().any(|n| *n > 0) && !reasons.iter().any(|r| r == "topics_dropped") {
            reasons.push(json!("topics_dropped"));
        }
    }
    let valid = reasons.is_empty() && still.is_empty();
    *validity = json!({"valid": valid, "reasons": reasons, "unevaluated": still});
    manifest["checker"] = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "options": {},
        "evaluated": evaluated,
        "unevaluated": unevaluated,
        "topics_dropped": read.dropped,
    });
    manifest["counts"]["aux_frames"] = json!(aux_frames);

    let detectors: serde_json::Map<String, Value> = totals
        .iter()
        .map(|(name, t)| {
            (
                (*name).to_owned(),
                json!({
                    "frames_flagged": t.frames_flagged,
                    "pixels": t.pixels,
                    "events": t.events,
                    "magnitude_max": t.magnitude_max,
                }),
            )
        })
        .collect();
    let mut summary = json!({
        "schema": SUMMARY_SCHEMA,
        "run": manifest["run"]["id"],
        "valid": valid,
        "detector_order": FIGURES,
        "flight_s": flight_s,
        "download_delay": delay::figure(&waits),
        "detectors": detectors,
        "unevaluated": unevaluated,
    });
    if pixels_evaluated {
        summary["holes"] = json!({
            "screen_seconds": hole_screen_s,
            "missing": hole_screen_s,
            "share": if flight_s > 0.0 { hole_screen_s / flight_s } else { 0.0 },
        });
    }

    let rows: BTreeMap<String, u64> = totals
        .iter()
        .map(|(name, t)| ((*name).to_owned(), t.rows))
        .collect();
    let record = |name: &str, value: &Value, schema: u32| -> Result<Record, String> {
        Ok(Record {
            name: name.to_owned(),
            map: BTreeMap::from([
                ("schema".to_owned(), schema.to_string()),
                (
                    "json".to_owned(),
                    serde_json::to_string(value).map_err(|e| e.to_string())?,
                ),
            ]),
        })
    };
    let additions = Additions {
        topics: vec![Topic {
            topic: ANOMALIES_TOPIC.to_owned(),
            messages,
        }],
        records: vec![
            record(SUMMARY, &summary, SUMMARY_SCHEMA)?,
            record(MANIFEST, &manifest, MANIFEST_SCHEMA)?,
        ],
        replaced: vec![MANIFEST.to_owned()],
    };
    session::copy_with(recorded, out, &additions)?;
    Ok(Checked {
        manifest,
        summary,
        rows,
    })
}

/// Checks the session at `path` in place: written beside it under a hidden
/// name, then renamed over it.
pub fn check_file(path: &Path) -> Result<Checked, String> {
    let at = |e: std::io::Error| format!("{}: {e}", path.display());
    let recorded = std::fs::read(path).map_err(at)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{}: not a file name", path.display()))?;
    let partial = path.with_file_name(format!(".{name}.checked"));
    let checked = {
        let file = std::fs::File::create(&partial).map_err(at)?;
        check(&recorded, std::io::BufWriter::new(file))
    };
    match checked {
        Ok(checked) => {
            std::fs::rename(&partial, path).map_err(at)?;
            Ok(checked)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}
