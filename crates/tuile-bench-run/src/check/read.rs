// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the checker reads of a session, topic by topic
//! (`docs/23-flight-bench.md` §3.4, §3.5), into plain records.
//!
//! A field the writer leaves out is read as absent, never as zero. A topic
//! the session does not have reads as empty; what that leaves unevaluated is
//! the checker's to say.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::proto;
use crate::video::NANOS_PER_FRAME;

/// `/viewer/pace`: one drawn frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Pace {
    pub frame: u64,
    pub step: u64,
    pub tape_s: Option<f64>,
}

/// `/camera`: the camera flown from `step` for `hold` steps. ECEF metres,
/// unit vectors, `fovy` in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub step: u64,
    pub hold: u64,
    pub position: [f64; 3],
    pub direction: [f64; 3],
    pub up: [f64; 3],
    pub fovy: f64,
}

/// `/flight/frame`: the flight as composed, at one tape instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flight {
    pub tape_s: f64,
    pub segment: u64,
    pub ground_speed_mps: f64,
    pub agl_m: f64,
}

/// One tile of a `/budget/need` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedTile {
    /// The tile id, 16 hex digits, as the resource names spell it.
    pub tile: String,
    pub present: bool,
    /// Per imagery layer, the deepest level wanted.
    pub drapes: Vec<(u64, u64)>,
}

/// `/budget/need` at a step.
#[derive(Debug, Clone, PartialEq)]
pub struct Need {
    pub step: u64,
    pub now_us: i64,
    pub tiles: Vec<NeedTile>,
}

/// One item of a `/budget/draw` set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawItem {
    pub mesh: String,
    pub role: String,
    pub drapes: Vec<String>,
}

/// `/budget/draw`: the draw set in force from `step`.
#[derive(Debug, Clone, PartialEq)]
pub struct Draw {
    pub step: u64,
    pub now_us: i64,
    pub items: Vec<DrawItem>,
}

/// `/budget/frame`: what a render frame of the log's step drew.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudgetFrame {
    /// The log's step the frame was rendered on (`/viewer/pace` `step`).
    pub step: u64,
    /// The step whose draw set the frame drew.
    pub generation: u64,
    pub now_us: Option<i64>,
}

/// `/aux/ids`: one drawn frame's plane, `(R, G)` per pixel, rows top first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdsPlane {
    pub frame: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<(u32, u32)>,
}

/// The aux planes' header: `frame` u64, `width` u32, `height` u32, LE.
pub const AUX_HEADER: usize = 16;
pub const IDS_TOPIC: &str = "/aux/ids";

/// Everything the checker reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Read {
    pub pace: Vec<Pace>,
    /// `/viewer/frame` `wall`, Unix seconds, by step.
    pub walls: BTreeMap<u64, f64>,
    pub cameras: Vec<Camera>,
    pub flight: Vec<Flight>,
    /// `/budget/clock` `budget_us_at_origin`.
    pub origin_us: Option<i64>,
    pub needs: Vec<Need>,
    pub draws: Vec<Draw>,
    pub frames: Vec<BudgetFrame>,
    /// `/budget/dropped` `dropped`, per topic; `None` when the log never
    /// closed its topics.
    pub dropped: Option<BTreeMap<String, u64>>,
    pub ids: Vec<IdsPlane>,
    pub topics: BTreeMap<String, u64>,
}

fn u(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn i(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn f(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn vec3(v: &Value, key: &str) -> Option<[f64; 3]> {
    let a = v.get(key)?.as_array()?;
    match a.as_slice() {
        [x, y, z] => Some([x.as_f64()?, y.as_f64()?, z.as_f64()?]),
        _ => None,
    }
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter())
        .into_iter()
        .flatten()
}

/// A message as a JSON document, whichever of the two its channel declares:
/// protobuf, as a stored session is written, or JSON, as the viewer records
/// one and as the sessions stored before were.
fn document(message: &mcap::Message<'_>) -> Result<Value, String> {
    let channel = &message.channel;
    let topic = channel.topic.as_str();
    match channel.message_encoding.as_str() {
        "json" => serde_json::from_slice(&message.data)
            .map_err(|e| format!("a {topic} message is not JSON: {e}")),
        proto::ENCODING => proto::decode(proto::message_of(topic), &message.data)
            .map_err(|e| format!("a {topic} message: {e}")),
        other => Err(format!("{topic} is encoded as {other}")),
    }
}

fn missing(topic: &str, field: &str) -> String {
    format!("a {topic} message has no {field}")
}

/// One `/camera` message, flown from `step`.
fn camera(v: &Value, step: u64) -> Option<Camera> {
    Some(Camera {
        step,
        hold: u(v, "hold").unwrap_or(1).max(1),
        position: vec3(v, "position")?,
        direction: vec3(v, "direction")?,
        up: vec3(v, "up")?,
        fovy: f(v, "fovy")?,
    })
}

/// One `/aux/ids` message.
pub fn ids_plane(data: &[u8]) -> Result<IdsPlane, String> {
    let header = data
        .get(..AUX_HEADER)
        .ok_or("an /aux/ids message is shorter than its header")?;
    let word = |at: usize, len: usize| -> u64 {
        header[at..at + len]
            .iter()
            .rev()
            .fold(0u64, |n, b| n << 8 | u64::from(*b))
    };
    let (frame, width, height) = (word(0, 8), word(8, 4) as u32, word(12, 4) as u32);
    let body = &data[AUX_HEADER..];
    let count = u64::from(width) * u64::from(height);
    if body.len() as u64 != count * 8 {
        return Err(format!(
            "an /aux/ids plane of {width}×{height} holds {} bytes, not {}",
            body.len(),
            count * 8
        ));
    }
    let pixels = body
        .as_chunks::<8>()
        .0
        .iter()
        .map(|[r0, r1, r2, r3, g0, g1, g2, g3]| {
            (
                u32::from_le_bytes([*r0, *r1, *r2, *r3]),
                u32::from_le_bytes([*g0, *g1, *g2, *g3]),
            )
        })
        .collect();
    Ok(IdsPlane {
        frame,
        width,
        height,
        pixels,
    })
}

/// Reads a closed session.
pub fn read(bytes: &[u8]) -> Result<Read, String> {
    let mut r = Read::default();
    for message in mcap::MessageStream::new(bytes).map_err(|e| e.to_string())? {
        let message = message.map_err(|e| e.to_string())?;
        let topic = message.channel.topic.as_str();
        *r.topics.entry(topic.to_owned()).or_insert(0) += 1;
        let step_of_log = message.log_time / NANOS_PER_FRAME;
        match topic {
            "/viewer/pace" => {
                let v = document(&message)?;
                r.pace.push(Pace {
                    frame: u(&v, "frame").ok_or_else(|| missing(topic, "frame"))?,
                    step: u(&v, "step").ok_or_else(|| missing(topic, "step"))?,
                    tape_s: f(&v, "tape_s"),
                });
            }
            "/viewer/frame" => {
                let v = document(&message)?;
                if let Some(wall) = f(&v, "wall") {
                    r.walls.insert(step_of_log, wall);
                }
            }
            "/camera" => {
                let v = document(&message)?;
                r.cameras.push(
                    camera(&v, step_of_log)
                        .ok_or_else(|| missing(topic, "position, direction, up or fovy"))?,
                );
            }
            "/flight/frame" => {
                let v = document(&message)?;
                r.flight.push(Flight {
                    tape_s: f(&v, "tape_s").ok_or_else(|| missing(topic, "tape_s"))?,
                    segment: u(&v, "segment").unwrap_or(0),
                    ground_speed_mps: f(&v, "ground_speed_mps").unwrap_or(0.0),
                    agl_m: f(&v, "agl_m").unwrap_or(0.0),
                });
            }
            "/budget/clock" => {
                let v = document(&message)?;
                r.origin_us = i(&v, "budget_us_at_origin");
            }
            "/budget/need" => {
                let v = document(&message)?;
                let tiles = list(&v, "tiles")
                    .filter_map(|t| {
                        Some(NeedTile {
                            tile: s(t, "tile")?,
                            present: t.get("present").and_then(Value::as_bool).unwrap_or(false),
                            drapes: list(t, "drapes")
                                .filter_map(|d| Some((u(d, "layer")?, u(d, "max_level")?)))
                                .collect(),
                        })
                    })
                    .collect();
                r.needs.push(Need {
                    step: u(&v, "step").ok_or_else(|| missing(topic, "step"))?,
                    now_us: i(&v, "now_us").ok_or_else(|| missing(topic, "now_us"))?,
                    tiles,
                });
            }
            "/budget/draw" => {
                let v = document(&message)?;
                let items = list(&v, "items")
                    .filter_map(|item| {
                        Some(DrawItem {
                            mesh: s(item, "mesh")?,
                            role: s(item, "role")?,
                            drapes: list(item, "drapes")
                                .filter_map(|d| s(d, "resource"))
                                .collect(),
                        })
                    })
                    .collect();
                r.draws.push(Draw {
                    step: u(&v, "step").ok_or_else(|| missing(topic, "step"))?,
                    now_us: i(&v, "now_us").ok_or_else(|| missing(topic, "now_us"))?,
                    items,
                });
            }
            "/budget/frame" => {
                let v = document(&message)?;
                r.frames.push(BudgetFrame {
                    step: u(&v, "frame").ok_or_else(|| missing(topic, "frame"))?,
                    generation: u(&v, "generation").ok_or_else(|| missing(topic, "generation"))?,
                    now_us: i(&v, "now_us"),
                });
            }
            "/budget/dropped" => {
                let v = document(&message)?;
                let dropped = v
                    .get("dropped")
                    .and_then(Value::as_object)
                    .map(|o| {
                        o.iter()
                            .map(|(k, n)| (k.clone(), n.as_u64().unwrap_or(0)))
                            .collect()
                    })
                    .unwrap_or_default();
                r.dropped = Some(dropped);
            }
            IDS_TOPIC => r.ids.push(ids_plane(&message.data)?),
            _ => {}
        }
    }
    r.needs.sort_by_key(|n| n.step);
    r.draws.sort_by_key(|d| d.step);
    r.cameras.sort_by_key(|c| c.step);
    r.flight.sort_by(|a, b| a.tape_s.total_cmp(&b.tape_s));
    r.pace.sort_by_key(|p| p.frame);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ids_plane_is_its_header_then_its_pixels() {
        let mut data = Vec::new();
        data.extend(7u64.to_le_bytes());
        data.extend(2u32.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        for (r, g) in [(1u32, 0x0003_0000u32), (0, 0)] {
            data.extend(r.to_le_bytes());
            data.extend(g.to_le_bytes());
        }
        let plane = ids_plane(&data).expect("a plane");
        assert_eq!((plane.frame, plane.width, plane.height), (7, 2, 1));
        assert_eq!(plane.pixels, [(1, 0x0003_0000), (0, 0)]);
        data.pop();
        assert!(ids_plane(&data).is_err());
        assert!(ids_plane(&[0; 4]).is_err());
    }
}
