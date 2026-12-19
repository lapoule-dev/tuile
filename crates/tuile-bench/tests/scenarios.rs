// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The scenario files shipped in `scenarios/` are valid, say what their
//! header says they do, and compose over a synthetic ground built to agree
//! with what they assume of the real one. The real terrain is not read: the
//! numbers here are the synthetic ground's, and the real ground will differ.

use tuile_bench::compose::{compose, Composed};
use tuile_bench::flight;
use tuile_bench::scenario::{Scenario, Segment};

fn load(name: &str) -> Scenario {
    let path = format!("{}/scenarios/{name}.toml", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).expect("the scenario file");
    Scenario::parse(&text).expect("a valid scenario")
}

/// The pic du Midi de Bigorre, degrees.
const SUMMIT: (f64, f64) = (0.1425, 42.9372);
/// The col du Tourmalet's height and the summit's, metres over the sea: what
/// the file's look at the summit assumes.
const COL_M: f64 = 2115.0;
const SUMMIT_M: f64 = 2877.0;
/// The col's distance to the summit, metres.
const COL_TO_SUMMIT_M: f64 = 3187.3;

/// A cone: the summit at 2877 m falling to the col's 2115 m at the col's
/// distance, flat at 2115 m beyond it.
fn ground(lon: f64, lat: f64) -> Option<f64> {
    let north = (lat - SUMMIT.1).to_radians() * 6.36e6;
    let east = (lon - SUMMIT.0).to_radians() * 6.38e6 * SUMMIT.1.to_radians().cos();
    let d = north.hypot(east);
    Some(COL_M + (SUMMIT_M - COL_M) * (1.0 - d / COL_TO_SUMMIT_M).max(0.0))
}

fn composed() -> (Scenario, Composed) {
    let s = load("pyrenees-low");
    let c = compose(&s, &ground).expect("the segments join over the synthetic ground");
    (s, c)
}

/// The central Pyrenees: a still at each end, a slow leg and fast legs, a
/// zoom out and back in, an orbit, every height 50 to 150 m above the ground.
#[test]
fn the_central_pyrenees_scenario_is_what_it_says() {
    let s = load("pyrenees-low");
    assert_eq!(s.name, "pyrenees-low");
    assert_eq!(s.refresh_hz, 60);
    let kinds: Vec<_> = s.segments.iter().map(Segment::kind).collect();
    assert_eq!(
        kinds,
        ["hold", "path", "path", "zoom", "zoom", "orbit", "path", "hold"]
    );
    let mut speeds = Vec::new();
    for segment in &s.segments {
        if let Segment::Path { waypoints } = segment {
            for word in waypoints {
                let w = tuile_tape::waypoints::Waypoint::parse(word).expect("a waypoint");
                let agl = w.agl_m.expect("above the ground");
                assert!((50.0..=150.0).contains(&agl), "{agl} m in {word}");
                speeds.extend(w.speed.filter(|v| *v > 0.0));
            }
        }
    }
    assert!(
        speeds.iter().any(|v| (40.0..=43.0).contains(v)),
        "{speeds:?}"
    );
    assert!(
        speeds.iter().any(|v| (164.0..=169.0).contains(v)),
        "{speeds:?}"
    );
    let Some(Segment::Orbit {
        radius_m,
        turns,
        seconds,
        ..
    }) = s
        .segments
        .iter()
        .find(|s| matches!(s, Segment::Orbit { .. }))
    else {
        panic!("an orbit");
    };
    let orbit_speed = std::f64::consts::TAU * radius_m * turns.abs() / seconds;
    assert!((orbit_speed - 167.0).abs() < 2.0, "{orbit_speed} m/s");
}

/// Over the synthetic ground the whole composes (the segments join), lasts
/// about four and a half minutes, and flies at the speeds it says.
#[test]
fn it_composes_over_the_synthetic_ground_within_its_budget() {
    let (s, c) = composed();
    let total = c.duration_s();
    let rows = flight::rows(&c, &ground).expect("rows");
    let at = |i: usize| (c.spans[i].first, c.spans[i].frames);
    let seconds = |i: usize| at(i).1 as f64 / f64::from(s.refresh_hz);
    let fastest = rows
        .iter()
        .map(|r| r.ground_speed_mps)
        .fold(0.0_f64, f64::max);
    let lowest = rows
        .iter()
        .filter(|r| r.segment_kind != "zoom")
        .map(|r| r.agl_m)
        .fold(f64::MAX, f64::min);
    eprintln!(
        "TOTALS frames={} seconds={total:.1} segments={:?} fastest={fastest:.1} m/s \
         lowest_agl={lowest:.1} m",
        c.frames.len(),
        c.spans
            .iter()
            .map(|s| format!("{} {:.1}s", s.kind, s.frames as f64 / 60.0))
            .collect::<Vec<_>>()
    );
    assert!((200.0..=310.0).contains(&total), "{total} s");
    // The slow leg is at most 45 s.
    assert!(seconds(1) <= 45.0, "the slow leg lasts {} s", seconds(1));
    assert!(fastest > 150.0 && fastest < 185.0, "{fastest} m/s");
    assert!(lowest >= 50.0, "{lowest} m over the ground");
}
