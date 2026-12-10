// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight as composed (`/flight/segments`, `/flight/frame` in the tape),
//! over a synthetic ground (a plain at 800 m, and a slope).

use tuile_bench::compose::{compose, offset, Composed};
use tuile_bench::flight::{self, Row};
use tuile_bench::scenario::Scenario;
use tuile_tape::follow::Ground;

const SPEED_MPS: f64 = 50.0;

fn plain(_lon: f64, _lat: f64) -> Option<f64> {
    Some(800.0)
}

/// Rises 1 m for every 0.001° of longitude east of 0.5°.
fn slope(lon: f64, _lat: f64) -> Option<f64> {
    Some(800.0 + (lon - 0.5) * 1000.0)
}

/// A hold, a straight leg north at a stated ground speed, a zoom out, a
/// hold.
fn composed(ground: &dyn Ground) -> Composed {
    let start = (0.52, 42.70);
    let end = offset(start, 0.0, 3000.0);
    let text = format!(
        r#"
[scenario]
name = "flight"
refresh_hz = 60
pace = "wall"

[follow]
lead_s = 2.0
smooth_s = 1.5
clearance_m = 30

[[segment]]
kind = "hold"
seconds = 2

[[segment]]
kind = "path"
waypoints = [
  "{},{},agl=100:0,-5:{SPEED_MPS}",
  "{},{},agl=100:0,-5:{SPEED_MPS}",
]

[[segment]]
kind = "zoom"
to_agl_m = 1500
seconds = 3

[[segment]]
kind = "hold"
seconds = 2
"#,
        start.0, start.1, end.0, end.1
    );
    compose(&Scenario::parse(&text).expect("parses"), ground).expect("composes")
}

fn rows_of(ground: &dyn Ground) -> (Composed, Vec<Row>) {
    let c = composed(ground);
    let rows = flight::rows(&c, ground).expect("rows");
    (c, rows)
}

/// One row per tape frame, each at its instant, each in its segment.
#[test]
fn there_is_one_row_per_tape_frame_at_its_instant_in_its_segment() {
    let (c, rows) = rows_of(&plain);
    assert_eq!(rows.len(), c.frames.len());
    for (k, row) in rows.iter().enumerate() {
        assert_eq!(row.tape_frame, k as u64);
        assert!((row.tape_s - k as f64 / 60.0).abs() < 1e-12);
    }
    for (index, span) in c.spans.iter().enumerate() {
        for row in &rows[span.first..span.first + span.frames] {
            assert_eq!(row.segment as usize, index);
            assert_eq!(row.segment_kind, span.kind);
        }
    }
    let kinds: Vec<_> = c.spans.iter().map(|s| s.kind).collect();
    assert_eq!(kinds, ["hold", "path", "zoom", "hold"]);
}

/// The height above ground is the height less the ground's, on a plain and
/// on a slope.
#[test]
fn the_height_above_ground_is_the_height_less_the_ground() {
    for ground in [&plain as &dyn Ground, &slope] {
        let (_, rows) = rows_of(ground);
        for row in &rows {
            let g = ground.height(row.lon_deg, row.lat_deg).expect("known");
            assert_eq!(row.ground_m, g);
            assert!((row.agl_m - (row.height_m - row.ground_m)).abs() < 1e-9);
        }
        // And it is not a constant: the path is 100 m up, the zoom's end is
        // 1500 m.
        let last = rows.last().expect("rows");
        assert!((last.agl_m - 1500.0).abs() < 1e-6, "{}", last.agl_m);
    }
}

/// A held camera is at rest: every speed and the turn rate are exactly zero
/// on every frame of a hold, the one after the zoom as well.
#[test]
fn on_a_hold_every_speed_is_zero() {
    let (_, rows) = rows_of(&plain);
    let held: Vec<_> = rows.iter().filter(|r| r.segment_kind == "hold").collect();
    assert_eq!(held.len(), 240);
    for row in held {
        assert_eq!(row.ground_speed_mps, 0.0, "frame {}", row.tape_frame);
        assert_eq!(row.vertical_speed_mps, 0.0, "frame {}", row.tape_frame);
        assert_eq!(row.turn_rate_dps, 0.0, "frame {}", row.tape_frame);
    }
}

/// On a leg flown at a stated ground speed the column reads that speed,
/// within 1 %, away from the leg's two ends (where the planner eases).
#[test]
fn a_leg_flown_at_a_stated_ground_speed_reads_that_speed() {
    for ground in [&plain as &dyn Ground, &slope] {
        let (c, rows) = rows_of(ground);
        let path = &c.spans[1];
        let mid = &rows[path.first + 120..path.first + path.frames - 120];
        assert!(mid.len() > 600);
        for row in mid {
            let off = (row.ground_speed_mps - SPEED_MPS).abs() / SPEED_MPS;
            assert!(
                off < 0.01,
                "{} m/s at frame {}",
                row.ground_speed_mps,
                row.tape_frame
            );
        }
    }
}

/// A zoom out rises and goes nowhere over the ground.
#[test]
fn a_zoom_out_climbs_and_stays_over_the_same_place() {
    let (c, rows) = rows_of(&plain);
    let zoom = &c.spans[2];
    for row in &rows[zoom.first..zoom.first + zoom.frames] {
        assert!(row.vertical_speed_mps > 0.0, "frame {}", row.tape_frame);
        assert!(row.ground_speed_mps < 1e-3, "{}", row.ground_speed_mps);
    }
}

/// What is written into the tape is what is read back, bit for bit, beside
/// cameras that still fly: one per frame.
#[test]
fn the_tape_read_back_holds_what_was_written() {
    let (c, rows) = rows_of(&slope);
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("tape.mcap");
    let written = flight::write_tape(&c, &rows, &path).expect("written");
    assert_eq!(written, c.frames.len() as u64);
    let (segments, read) = flight::read(&path).expect("read");
    assert_eq!(read, rows);
    assert_eq!(segments, flight::segments(&c));
    let mut replay = tuile_tape::Tape::replaying(&path).expect("replay");
    let mut flown = Vec::new();
    while let Some(frame) = replay.next_frame() {
        flown.push(frame);
    }
    assert_eq!(flown, c.frames);
    assert_eq!(replay.pace(), Some(c.pace));
}

/// The segments state the tape's period and each segment's frames and
/// instants, end to end.
#[test]
fn the_segments_state_where_each_segment_sits() {
    let (c, rows) = rows_of(&plain);
    let s = flight::segments(&c);
    assert_eq!(s.period, "1/60");
    assert_eq!(s.frames, c.frames.len() as u64);
    assert_eq!(s.segments.len(), c.spans.len());
    let mut next = 0;
    for (index, (seg, span)) in s.segments.iter().zip(&c.spans).enumerate() {
        assert_eq!(seg.index as usize, index);
        assert_eq!(seg.kind, span.kind);
        assert_eq!(seg.first_frame, next);
        assert_eq!(seg.frames, span.frames as u64);
        let last = (seg.first_frame + seg.frames - 1) as usize;
        assert_eq!(seg.start_s, rows[seg.first_frame as usize].tape_s);
        assert_eq!(seg.end_s, rows[last].tape_s);
        next += seg.frames;
    }
    assert_eq!(next, s.frames);
}

/// A flight whose rows are not of the composition is refused.
#[test]
fn rows_of_another_composition_are_refused() {
    let (c, mut rows) = rows_of(&plain);
    rows.pop();
    let dir = tempfile::tempdir().expect("dir");
    assert!(flight::write_tape(&c, &rows, &dir.path().join("tape.mcap")).is_err());
}
