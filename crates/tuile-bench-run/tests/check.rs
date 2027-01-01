// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The checker on a synthetic session (`docs/23-flight-bench.md` §7, L8a):
//! one known hole and one known wait are found where they are, and a frame
//! with neither finds nothing.

use std::collections::BTreeMap;

use serde_json::{json, Value};
use tuile_bench_run::check::{self, ANOMALIES_TOPIC, SUMMARY};
use tuile_bench_run::runner::MANIFEST;
use tuile_bench_run::session;

const NPF: u64 = 1_000_000_000 / 60;
const A: f64 = 6_378_137.0;
const ORIGIN_US: i64 = 5_000_000;
const STEP_US: i64 = 33_333;
const FRAMES: u64 = 7;
const HOLE_FRAME: u64 = 3;
const DRAWN_AT_STEP: u64 = 4;
const WAIT_FROM_STEP: u64 = 1;
const W: u32 = 8;
const H: u32 = 6;

fn tile() -> String {
    format!("{:016x}", 5u64 << 54 | 9 << 27 | 4)
}

/// An `/aux/ids` plane: the lower half ground, the upper half sky (nothing
/// drawn), and on the hole frame a 2 × 2 block of ground not drawn.
fn plane(frame: u64) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend(frame.to_le_bytes());
    data.extend(W.to_le_bytes());
    data.extend(H.to_le_bytes());
    for y in 0..H {
        for x in 0..W {
            let ground = y >= H / 2;
            let hole = frame == HOLE_FRAME && (2..4).contains(&x) && (4..6).contains(&y);
            data.extend(u32::from(ground && !hole).to_le_bytes());
            data.extend(0u32.to_le_bytes());
        }
    }
    data
}

struct Writer<'a> {
    writer: mcap::Writer<&'a mut std::io::Cursor<Vec<u8>>>,
    channels: BTreeMap<String, u16>,
    sequence: u32,
}

impl<'a> Writer<'a> {
    fn new(out: &'a mut std::io::Cursor<Vec<u8>>) -> Self {
        Self {
            writer: mcap::Writer::new(out).expect("writer"),
            channels: BTreeMap::new(),
            sequence: 0,
        }
    }

    fn put(&mut self, topic: &str, encoding: &str, log_time: u64, data: &[u8]) {
        let channel = match self.channels.get(topic) {
            Some(c) => *c,
            None => {
                let schema = self
                    .writer
                    .add_schema("test", "jsonschema", b"{}")
                    .expect("schema");
                let c = self
                    .writer
                    .add_channel(schema, topic, encoding, &BTreeMap::new())
                    .expect("channel");
                self.channels.insert(topic.to_owned(), c);
                c
            }
        };
        self.sequence += 1;
        self.writer
            .write_to_known_channel(
                &mcap::records::MessageHeader {
                    channel_id: channel,
                    sequence: self.sequence,
                    log_time,
                    publish_time: log_time,
                },
                data,
            )
            .expect("message");
    }

    fn json(&mut self, topic: &str, log_time: u64, value: Value) {
        self.put(topic, "json", log_time, value.to_string().as_bytes());
    }

    fn finish(mut self, manifest: Option<&Value>) {
        if let Some(m) = manifest {
            self.writer
                .write_metadata(&mcap::records::Metadata {
                    name: MANIFEST.to_owned(),
                    metadata: BTreeMap::from([
                        ("schema".to_owned(), "1".to_owned()),
                        ("json".to_owned(), m.to_string()),
                    ]),
                })
                .expect("manifest");
        }
        self.writer.finish().expect("finish");
    }
}

fn manifest() -> Value {
    json!({
        "run": {"id": "20261220T090000Z-r1-abcdef"},
        "validity": {"valid": false, "reasons": [], "unevaluated": ["topics_dropped"]},
        "counts": {"frames_drawn": FRAMES},
    })
}

fn budget_us(step: u64) -> i64 {
    ORIGIN_US + step as i64 * STEP_US
}

/// The session: seven frames, one a step, a level camera 1 km over the
/// equator looking east; the tile wanted (present) from step 1 and drawn
/// exact from step 4; the hole on frame 3.
fn session(dropped: u64, with_manifest: bool) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut w = Writer::new(&mut out);
    let t = tile();
    w.json(
        "/budget/clock",
        0,
        json!({"version": 1, "unit": "us", "budget_us": ORIGIN_US, "wall_us": 0, "budget_us_at_origin": ORIGIN_US}),
    );
    w.json(
        "/camera",
        0,
        json!({"position": [A + 1000.0, 0.0, 0.0], "direction": [0.0, 1.0, 0.0], "up": [1.0, 0.0, 0.0], "fovy": 0.8, "hold": FRAMES}),
    );
    for (tape_s, segment, speed) in [(0.0, 0, 10.0), (0.1, 1, 20.0), (0.3, 1, 20.0)] {
        w.json(
            "/flight/frame",
            0,
            json!({"tape_s": tape_s, "segment": segment, "ground_speed_mps": speed, "agl_m": 1000.0}),
        );
    }
    for step in 0..FRAMES {
        let stamp = step * NPF;
        let now = budget_us(step);
        if step == 0 || step == WAIT_FROM_STEP {
            let tiles = if step == 0 {
                json!([])
            } else {
                json!([{"tile": t, "level": 5, "present": true, "list": "drawn"}])
            };
            w.json(
                "/budget/need",
                stamp,
                json!({"version": 1, "frame": step, "step": step, "now_us": now, "tiles": tiles}),
            );
        }
        if step == 0 || step == DRAWN_AT_STEP {
            let items = if step == 0 {
                json!([])
            } else {
                json!([{"index": 0, "mesh": format!("mesh/{t}"), "role": "exact", "drapes": []}])
            };
            w.json(
                "/budget/draw",
                stamp,
                json!({"version": 1, "frame": step, "step": step, "now_us": now, "items": items, "fade_us": 0}),
            );
        }
        w.json(
            "/budget/frame",
            stamp,
            json!({"version": 1, "frame": step, "render_frame": step, "generation": step, "now_us": now, "uploaded": []}),
        );
        w.json(
            "/viewer/frame",
            stamp,
            json!({"version": 1, "wall": 1000.0 + step as f64 / 30.0}),
        );
        w.json(
            "/viewer/pace",
            stamp,
            json!({"version": 1, "frame": step, "step": step, "drawn": step + 1, "frame_us": 1000, "tape_s": step as f64 / 30.0}),
        );
        w.put("/aux/ids", "tuile.binary", stamp, &plane(step));
    }
    w.json(
        "/budget/dropped",
        FRAMES * NPF,
        json!({"version": 1, "queue": 16, "dropped": {"/budget/need": dropped}}),
    );
    w.finish(with_manifest.then(manifest).as_ref());
    out.into_inner()
}

fn checked(dropped: u64) -> (check::Checked, Vec<u8>) {
    let recorded = session(dropped, true);
    let mut out = std::io::Cursor::new(Vec::new());
    let checked = check::check(&recorded, &mut out).expect("checks");
    (checked, out.into_inner())
}

fn rows(bytes: &[u8]) -> Vec<(u64, Value)> {
    mcap::MessageStream::new(bytes)
        .expect("stream")
        .map(|m| m.expect("message"))
        .filter(|m| m.channel.topic == ANOMALIES_TOPIC)
        .map(|m| {
            let options = prost_reflect::SerializeOptions::new()
                .use_proto_field_name(true)
                .stringify_64_bit_integers(false)
                .skip_default_fields(true);
            let row = decoded(&m)
                .serialize_with_options(serde_json::value::Serializer, &options)
                .expect("a row");
            (m.log_time, row)
        })
        .collect()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// **L8a's test**: the hole is found on its frame, as many pixels and one
/// region; the sky is never a hole; the other frames flag nothing.
#[test]
fn a_known_hole_is_found_where_it_is_and_nothing_else() {
    let (checked, bytes) = checked(0);
    let rows = rows(&bytes);
    let missing: Vec<&Value> = rows
        .iter()
        .map(|(_, r)| r)
        .filter(|r| r["detector"] == "hole_missing")
        .collect();
    assert_eq!(missing.len() as u64, FRAMES);
    for r in &missing {
        let frame = r["frame"].as_u64().expect("a frame");
        if frame == HOLE_FRAME {
            assert_eq!(r["pixels"], 4, "{r}");
            assert_eq!(r["events"], 1, "{r}");
            assert_eq!(r["magnitude"].as_f64(), Some(4.0), "{r}");
            assert!(close(r["fraction"].as_f64().expect("a share"), 4.0 / 48.0));
            assert!(r["worst_resource"].is_null());
        } else {
            assert_eq!(r["pixels"], 0, "{r}");
            assert_eq!(r["events"], 0, "{r}");
            assert!(r["magnitude"].is_null(), "{r}");
        }
    }
    // `holes` unites the hole detectors evaluated: `hole_missing` alone in L8a.
    assert_eq!(checked.rows.get("holes"), Some(&FRAMES));
    let summary = &checked.summary;
    let hole_s = 4.0 / 48.0 / 30.0;
    assert!(
        close(
            summary["holes"]["screen_seconds"]
                .as_f64()
                .expect("a figure"),
            hole_s
        ),
        "{summary}"
    );
    assert_eq!(summary["detectors"]["hole_missing"]["frames_flagged"], 1);
    assert_eq!(summary["detectors"]["hole_missing"]["pixels"], 4);
}

/// The wait opens when the present view first wants the tile, grows a
/// frame at a time, and ends on the frame that draws it exact.
#[test]
fn a_known_wait_is_measured_from_the_need_to_the_exact_draw() {
    let (checked, bytes) = checked(0);
    let delays: Vec<Value> = rows(&bytes)
        .into_iter()
        .map(|(_, r)| r)
        .filter(|r| r["detector"] == "download_delay")
        .collect();
    assert_eq!(delays.len() as u64, FRAMES);
    for r in &delays {
        let frame = r["frame"].as_u64().expect("a frame");
        let waiting = (WAIT_FROM_STEP..DRAWN_AT_STEP).contains(&frame);
        assert_eq!(r["events"], u64::from(waiting), "{r}");
        assert_eq!(r["pixels"], 0);
        let expected = if waiting {
            (frame - WAIT_FROM_STEP) as f64 * STEP_US as f64 / 1e6
        } else {
            0.0
        };
        assert!(close(r["magnitude"].as_f64().expect("s"), expected), "{r}");
        if waiting {
            assert_eq!(r["worst_resource"], format!("mesh/{}", tile()));
        }
    }
    let figure = &checked.summary["download_delay"];
    let wait_s = (DRAWN_AT_STEP - WAIT_FROM_STEP) as f64 * STEP_US as f64 / 1e6;
    assert_eq!(figure["waits"], 1, "{figure}");
    assert_eq!(figure["never_drawn"], 0, "{figure}");
    for key in ["p50_s", "p95_s", "max_s"] {
        assert!(close(figure[key].as_f64().expect("s"), wait_s), "{figure}");
    }
    assert_eq!(figure["per_level"]["5"]["count"], 1, "{figure}");
}

/// Every row carries its frame's fields, the frame's rows in the
/// detectors' order, each at its step's stamp.
#[test]
fn rows_are_in_frame_and_detector_order_with_their_frame_fields() {
    let (_, bytes) = checked(0);
    let rows = rows(&bytes);
    assert_eq!(rows.len() as u64, 3 * FRAMES);
    for (frame, three) in rows.chunks(3).enumerate() {
        let names: Vec<&str> = three
            .iter()
            .map(|(_, r)| r["detector"].as_str().expect("a name"))
            .collect();
        assert_eq!(names, ["hole_missing", "holes", "download_delay"]);
        for (log_time, r) in three {
            assert_eq!(*log_time, frame as u64 * NPF);
            assert_eq!(r["frame"], frame);
            assert_eq!(r["step"], frame);
            assert!(close(r["frame_s"].as_f64().expect("s"), 1.0 / 30.0), "{r}");
            assert!(
                close(r["wall_s"].as_f64().expect("s"), frame as f64 / 30.0),
                "{r}"
            );
            assert!(r["level_from"].is_null() && r["role_to"].is_null());
        }
    }
    // Frame 6 is at 0.2 s: segment 1, halfway from 0.1 s to 0.3 s.
    let (_, last) = &rows[rows.len() - 1];
    assert_eq!(last["segment"], 1);
    assert!(close(last["ground_speed_mps"].as_f64().expect("m/s"), 20.0));
    let (_, first) = &rows[0];
    assert_eq!(first["segment"], 0);
    assert!(close(
        first["ground_speed_mps"].as_f64().expect("m/s"),
        10.0
    ));
}

/// The manifest is completed, judged and written once, last, after the
/// summary.
#[test]
fn the_manifest_is_completed_and_last_and_the_run_judged() {
    let (checked, bytes) = checked(0);
    let summary = mcap::Summary::read(&bytes)
        .expect("reads")
        .expect("a summary");
    let names: Vec<&str> = summary
        .metadata_indexes
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(names, [SUMMARY, MANIFEST]);
    let manifest: Value = serde_json::from_str(
        &session::record(&bytes, MANIFEST)
            .expect("reads")
            .expect("one")["json"],
    )
    .expect("json");
    assert_eq!(manifest, checked.manifest);
    assert_eq!(manifest["validity"]["valid"], true, "{manifest}");
    assert_eq!(manifest["validity"]["unevaluated"], json!([]));
    assert_eq!(manifest["counts"]["aux_frames"], FRAMES);
    assert_eq!(
        manifest["checker"]["evaluated"],
        json!(["hole_missing", "holes", "download_delay"])
    );
    assert_eq!(checked.summary["valid"], true);
    assert_eq!(checked.summary["run"], manifest["run"]["id"]);

    let (checked, _) = self::checked(2);
    assert_eq!(checked.manifest["validity"]["valid"], false);
    assert_eq!(
        checked.manifest["validity"]["reasons"],
        json!(["topics_dropped"])
    );
}

#[test]
fn a_session_is_checked_once_and_only_when_finished() {
    let (_, bytes) = checked(0);
    let mut out = std::io::Cursor::new(Vec::new());
    let err = check::check(&bytes, &mut out).expect_err("checked already");
    assert!(err.contains("checked already"), "{err}");
    let unfinished = session(0, false);
    let err = check::check(&unfinished, &mut out).expect_err("no manifest");
    assert!(err.contains("no manifest"), "{err}");
}

/// A message decoded with nothing but what its channel carries: the schema
/// embedded in the file, named by the channel.
fn decoded(message: &mcap::Message<'_>) -> prost_reflect::DynamicMessage {
    let channel = &message.channel;
    assert_eq!(
        channel.message_encoding, "protobuf",
        "{} is not protobuf",
        channel.topic
    );
    let schema = channel.schema.as_ref().expect("a schema");
    assert_eq!(schema.encoding, "protobuf", "{}", channel.topic);
    let pool = prost_reflect::DescriptorPool::decode(schema.data.as_ref())
        .expect("a FileDescriptorSet with its imports");
    let descriptor = pool
        .get_message_by_name(&schema.name)
        .expect("the schema's own message among its descriptors");
    prost_reflect::DynamicMessage::decode(descriptor, message.data.as_ref())
        .expect("a message of that schema")
}

/// Every channel of a stored session is protobuf, and decodes from the
/// schema the file itself embeds. The aux planes are raw bytes, as before.
#[test]
fn a_stored_session_is_protobuf_and_describes_itself() {
    let (_, bytes) = checked(0);
    let mut seen = std::collections::BTreeSet::new();
    for message in mcap::MessageStream::new(&bytes).expect("stream") {
        let message = message.expect("message");
        if message.channel.topic == "/aux/ids" {
            continue;
        }
        decoded(&message);
        seen.insert(message.channel.topic.clone());
    }
    for topic in [ANOMALIES_TOPIC, "/camera", "/budget/need", "/viewer/pace"] {
        assert!(seen.contains(topic), "{topic}: {seen:?}");
    }
}

/// **The video is the published `foxglove.CompressedVideo`, its frame as
/// bytes**: one message a frame, numbered by it, holding the access unit the
/// film holds and no text encoding of it.
#[test]
fn the_video_carries_its_frames_as_bytes() {
    use tuile_bench_run::video;
    use tuile_film_native::live::{av1_default_quantiser, Av1Live, LiveEncoder, LiveSpec, Output};

    let (size, frames) = ((64u32, 32u32), 7u64);
    let dir = tempfile::tempdir().expect("dir");
    let film = dir.path().join("frames.mp4");
    let spec = LiveSpec {
        size,
        period: tuile_mp4::film::Period::new(1, 30).expect("a period"),
        gop: 3,
        quantiser: av1_default_quantiser(),
        placeholder: [255, 0, 255],
        threads: 1,
    };
    let backend = Av1Live::open(&spec).expect("opens");
    let mut live = LiveEncoder::open(spec, Box::new(backend), Output::File(film.clone()));
    for n in 0..frames {
        let v = (n * 31) as u8 + 20;
        let rgba: Vec<u8> = (0..size.0 * size.1).flat_map(|_| [v, v, v, 255]).collect();
        live.picture(n, &rgba, size);
    }
    assert!(live.finish().whole());

    let (topic, stream) = video::topic(&film).expect("a topic");
    let empty = {
        let mut out = std::io::Cursor::new(Vec::new());
        mcap::Writer::new(&mut out)
            .expect("writer")
            .finish()
            .expect("finish");
        out.into_inner()
    };
    let mut out = std::io::Cursor::new(Vec::new());
    let additions = session::Additions {
        topics: vec![topic],
        ..Default::default()
    };
    session::copy_with(&empty, &mut out, &additions).expect("copies");
    let bytes = out.into_inner();

    let mut file = std::fs::File::open(&film).expect("film");
    let track = tuile_mp4::film::read_track(&mut file)
        .expect("reads")
        .expect("a track");
    let messages: Vec<_> = mcap::MessageStream::new(&bytes)
        .expect("stream")
        .map(|m| m.expect("message"))
        .collect();
    assert_eq!(messages.len() as u64, frames);
    for (n, (message, sample)) in messages.iter().zip(&track.samples).enumerate() {
        use prost_reflect::ReflectMessage as _;
        use std::io::{Read as _, Seek as _};
        assert_eq!(message.sequence as usize, n);
        let picture = decoded(message);
        let mut raw = vec![0u8; sample.size as usize];
        file.seek(std::io::SeekFrom::Start(sample.offset))
            .expect("seek");
        file.read_exact(&mut raw).expect("read");
        let unit = stream.unit(&raw, sample.key).expect("a unit");
        let data = picture.get_field_by_name("data").expect("data");
        assert_eq!(
            data.as_bytes().map(|b| b.as_ref()),
            Some(&unit[..]),
            "frame {n}"
        );
        assert_eq!(picture.descriptor().full_name(), "foxglove.CompressedVideo");
    }
}
