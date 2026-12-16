// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scenario composed over a synthetic ground: a plain at 800 m, and a
//! slope.

use glam::DVec3;
use tuile_bench::compose::{compose, offset, JOIN_M};
use tuile_bench::flight;
use tuile_bench::scenario::Scenario;
use tuile_core::geo::ecef_to_geodetic;
use tuile_tape::Tape;

const PLAIN_M: f64 = 800.0;
const RADIUS_M: f64 = 1000.0;
const AGL_M: f64 = 100.0;

fn plain(_lon: f64, _lat: f64) -> Option<f64> {
    Some(PLAIN_M)
}

/// Rises 1 m for every 0.001° of longitude east of 0.5°.
fn slope(lon: f64, _lat: f64) -> Option<f64> {
    Some(PLAIN_M + (lon - 0.5) * 1000.0)
}

/// The pitch an orbit looks at its centre's ground with, from `AGL_M` over a
/// ground as high as the centre's.
fn orbit_pitch() -> f64 {
    (-AGL_M).atan2(RADIUS_M).to_degrees()
}

/// A scenario: a hold, a northward path that ends on the orbit's circle, a
/// zoom out, a hold, an orbit.
fn text(extra_head: &str, segments: &str) -> String {
    format!(
        r#"
[scenario]
name = "synthetic"
refresh_hz = 60
pace = "wall"
{extra_head}

[follow]
lead_s = 2.0
smooth_s = 1.5
clearance_m = 30

{segments}
"#
    )
}

/// The segments of a complete scenario, the path ending on the circle.
fn segments() -> String {
    let end = (0.52, 42.70);
    let start = offset(end, 180.0, 1500.0);
    let centre = offset(end, 0.0, RADIUS_M);
    let pitch = orbit_pitch();
    format!(
        r#"
[[segment]]
kind = "hold"
seconds = 3

[[segment]]
kind = "path"
waypoints = [
  "{},{},agl={AGL_M}:0,{pitch}:50",
  "{},{},agl={AGL_M}:0,{pitch}:50",
]

[[segment]]
kind = "zoom"
to_agl_m = 5000
seconds = 4

[[segment]]
kind = "zoom"
to_agl_m = {AGL_M}
seconds = 4

[[segment]]
kind = "hold"
seconds = 1

[[segment]]
kind = "orbit"
centre = "{},{}"
radius_m = {RADIUS_M}
agl_m = {AGL_M}
turns = 1.0
seconds = 20
"#,
        start.0, start.1, end.0, end.1, centre.0, centre.1
    )
}

fn composed(ground: &dyn tuile_tape::follow::Ground) -> tuile_bench::compose::Composed {
    let scenario = Scenario::parse(&text("", &segments())).expect("parses");
    compose(&scenario, ground).expect("composes")
}

fn height_over(ground: &dyn tuile_tape::follow::Ground, position: [f64; 3]) -> f64 {
    let g = ecef_to_geodetic(DVec3::from(position));
    g.height
        - ground
            .height(g.lon.to_degrees(), g.lat.to_degrees())
            .expect("known")
}

/// Every segment is where it is said to be, and the whole is as long as the
/// segments say (a join's camera is drawn once).
#[test]
fn the_segments_lie_end_to_end_with_their_durations() {
    let c = composed(&plain);
    let kinds: Vec<_> = c.spans.iter().map(|s| (s.kind, s.frames)).collect();
    assert_eq!(kinds[0], ("hold", 180));
    assert_eq!(kinds[2], ("zoom", 240));
    assert_eq!(kinds[3], ("zoom", 240));
    assert_eq!(kinds[4], ("hold", 60));
    // 1500 m at 50 m/s, less the join's camera.
    assert!((kinds[1].1 as i64 - (30 * 60 - 1)).abs() <= 2, "{kinds:?}");
    // The orbit lasts what it says, within a frame.
    assert!((kinds[5].1 as i64 - (20 * 60 - 1)).abs() <= 2, "{kinds:?}");
    for pair in c.spans.windows(2) {
        assert_eq!(pair[0].first + pair[0].frames, pair[1].first);
    }
    assert_eq!(
        c.frames.len(),
        c.spans.iter().map(|s| s.frames).sum::<usize>()
    );
    // A join's camera is drawn once: no moving segment opens on the pose the
    // segment before it closed on.
    for span in c.spans.iter().filter(|s| s.kind != "hold" && s.first > 0) {
        assert_ne!(
            c.frames[span.first],
            c.frames[span.first - 1],
            "the {} at frame {} repeats the join's camera",
            span.kind,
            span.first
        );
    }
}

/// A scenario starts still: the head hold is the camera where the path
/// begins, frame for frame.
#[test]
fn the_still_frames_at_the_head_are_where_the_first_segment_begins() {
    let c = composed(&plain);
    let hold = &c.frames[..180];
    assert!(hold.iter().all(|f| *f == hold[0]));
    let start = offset((0.52, 42.70), 180.0, 1500.0);
    let g = ecef_to_geodetic(DVec3::from(hold[0].position));
    assert!((g.lon.to_degrees() - start.0).abs() < 1e-5);
    assert!((g.lat.to_degrees() - start.1).abs() < 1e-5);
    // And the path goes on from it.
    assert_ne!(c.frames[180], hold[0]);
}

/// The path flies at its height over the ground, and over a slope too.
#[test]
fn the_path_flies_over_the_ground_it_was_resolved_against() {
    for ground in [&plain as &dyn tuile_tape::follow::Ground, &slope] {
        let c = composed(ground);
        let path = &c.spans[1];
        for f in &c.frames[path.first..path.first + path.frames] {
            let agl = height_over(ground, f.position);
            assert!(agl >= 30.0 - 1e-6, "{agl} m over the ground");
        }
    }
    // On the plain, the stated height exactly.
    let c = composed(&plain);
    let mid = c.spans[1].first + c.spans[1].frames / 2;
    let agl = height_over(&plain, c.frames[mid].position);
    assert!((agl - AGL_M).abs() < 0.5, "{agl}");
}

/// The zoom goes up the local vertical to the height asked, by a constant
/// ratio a frame, its look held.
#[test]
fn a_zoom_climbs_the_vertical_by_a_constant_ratio_to_its_height() {
    let c = composed(&plain);
    let up = &c.spans[2];
    let before = c.frames[up.first - 1];
    let frames = &c.frames[up.first..up.first + up.frames];
    let last = frames[frames.len() - 1];
    assert!((height_over(&plain, last.position) - 5000.0).abs() < 1e-6);
    let a = ecef_to_geodetic(DVec3::from(before.position));
    let b = ecef_to_geodetic(DVec3::from(last.position));
    assert!((a.lon - b.lon).abs() < 1e-12 && (a.lat - b.lat).abs() < 1e-12);
    assert!(frames.iter().all(|f| f.direction == before.direction));
    let agl: Vec<f64> = frames
        .iter()
        .map(|f| height_over(&plain, f.position))
        .collect();
    let ratios: Vec<f64> = agl.windows(2).map(|w| w[1] / w[0]).collect();
    let spread = ratios.iter().cloned().fold(f64::MIN, f64::max)
        - ratios.iter().cloned().fold(f64::MAX, f64::min);
    assert!(spread < 1e-9, "the ratio drifts by {spread}");
    // And back in, to the height it left.
    let down = &c.spans[3];
    let end = c.frames[down.first + down.frames - 1];
    assert!((height_over(&plain, end.position) - AGL_M).abs() < 1e-6);
}

/// The orbit stays on its circle at its height over the ground, looking at
/// the centre, and turns once.
#[test]
fn an_orbit_keeps_its_circle_its_height_and_its_gaze() {
    let c = composed(&plain);
    let orbit = &c.spans[5];
    let centre = offset((0.52, 42.70), 0.0, RADIUS_M);
    let centre_ecef = tuile_tape::travel::Place {
        lon_deg: centre.0,
        lat_deg: centre.1,
        height_m: PLAIN_M,
    }
    .ecef();
    let frames = &c.frames[orbit.first..orbit.first + orbit.frames];
    let mut swept = 0.0;
    let mut previous: Option<f64> = None;
    for f in frames {
        let p = DVec3::from(f.position);
        let g = ecef_to_geodetic(p);
        let (lon, lat) = (g.lon.to_degrees(), g.lat.to_degrees());
        let (n, e) = (
            (lat - centre.1).to_radians() * 6.36e6,
            (lon - centre.0).to_radians() * 6.38e6 * lat.to_radians().cos(),
        );
        let radius = n.hypot(e);
        assert!(
            (radius - RADIUS_M).abs() < 15.0,
            "{radius} m from the centre"
        );
        assert!((height_over(&plain, f.position) - AGL_M).abs() < 1.0);
        let to_centre = (centre_ecef - p).normalize();
        let off = to_centre
            .dot(DVec3::from(f.direction))
            .clamp(-1.0, 1.0)
            .acos()
            .to_degrees();
        assert!(off < 1.0, "looks {off} degrees off the centre");
        let bearing = e.atan2(n).to_degrees().rem_euclid(360.0);
        if let Some(before) = previous {
            let mut d = bearing - before;
            if d > 180.0 {
                d -= 360.0
            }
            if d < -180.0 {
                d += 360.0
            }
            swept += d;
        }
        previous = Some(bearing);
    }
    assert!((swept - 360.0).abs() < 8.0, "{swept} degrees swept");
}

/// A scenario starts with a hold: nothing else does.
#[test]
fn a_scenario_that_does_not_start_still_is_refused() {
    let moving = segments().replacen(
        "kind = \"hold\"\nseconds = 3",
        "kind = \"hold\"\nseconds = 3\n\n[[segment]]\nkind = \"hold\"\nseconds = 1",
        1,
    );
    assert!(Scenario::parse(&text("", &moving)).is_ok());
    let no_hold = segments().replacen("[[segment]]\nkind = \"hold\"\nseconds = 3\n", "", 1);
    let err = Scenario::parse(&text("", &no_hold)).expect_err("refused");
    assert!(err.contains("starts with a hold"), "{err}");
}

/// Segments that do not join are refused, with how far off they are.
#[test]
fn segments_that_do_not_join_are_refused() {
    let centre = offset(offset((0.52, 42.70), 0.0, RADIUS_M), 90.0, 500.0);
    let was = offset((0.52, 42.70), 0.0, RADIUS_M);
    let wrong = segments().replace(
        &format!("centre = \"{},{}\"", was.0, was.1),
        &format!("centre = \"{},{}\"", centre.0, centre.1),
    );
    assert_ne!(wrong, segments());
    // A centre elsewhere puts the circle elsewhere: the orbit begins where
    // the camera is, so the radius is what does not join.
    let scenario = Scenario::parse(&text("", &wrong)).expect("parses");
    let err = compose(&scenario, &plain).expect_err("refused");
    assert!(err.contains("does not join"), "{err}");
    assert!(err.contains(&format!("{JOIN_M}")), "{err}");
}

/// A zoom and an orbit that come first have no camera to start from.
#[test]
fn a_zoom_cannot_come_first_and_an_orbit_that_does_states_its_bearing() {
    let zoom_first = "[[segment]]\nkind = \"hold\"\nseconds = 1\n\n[[segment]]\nkind = \"zoom\"\nto_agl_m = 10\nseconds = 1\n";
    let scenario = Scenario::parse(&text("", zoom_first)).expect("parses");
    let err = compose(&scenario, &plain).expect_err("refused");
    assert!(err.contains("cannot come first"), "{err}");
    let orbit_first = "[[segment]]\nkind = \"hold\"\nseconds = 1\n\n[[segment]]\nkind = \"orbit\"\ncentre = \"0.5,42.7\"\nradius_m = 500\nagl_m = 100\nturns = 0.5\nseconds = 5\n";
    let scenario = Scenario::parse(&text("", orbit_first)).expect("parses");
    let err = compose(&scenario, &plain).expect_err("refused");
    assert!(err.contains("start_deg"), "{err}");
    // With a bearing it flies, and the hold is the camera on the circle.
    let stated = orbit_first.replace("seconds = 5", "seconds = 5\nstart_deg = 90");
    let scenario = Scenario::parse(&text("", &stated)).expect("parses");
    let c = compose(&scenario, &plain).expect("flies");
    assert_eq!(c.frames[0], c.frames[59]);
    assert_ne!(c.frames[59], c.frames[100]);
}

/// A height over the ellipsoid, a pace but the wall's, a period that is not
/// the refresh's: each refused where it is written.
#[test]
fn what_a_scenario_may_not_say_is_refused_where_it_says_it() {
    let ellipsoid = segments().replacen("agl=100", "100", 1);
    let err = Scenario::parse(&text("", &ellipsoid)).expect_err("refused");
    assert!(err.contains("agl="), "{err}");
    let err =
        Scenario::parse(&text("", &segments()).replace("pace = \"wall\"", "pace = \"frame\""))
            .expect_err("refused");
    assert!(err.contains("wall"), "{err}");
    let err = Scenario::parse(&text("wall_period_s = 0.02", &segments())).expect_err("refused");
    assert!(err.contains("refresh_hz"), "{err}");
    assert!(Scenario::parse(&text("wall_period_s = 0.016666666666666666", &segments())).is_ok());
    let err = Scenario::parse(&text("bogus = 1", &segments())).expect_err("refused");
    assert!(err.contains("bogus"), "{err}");
}

/// The tape states its period, exactly, and replays to the frames composed.
#[test]
fn the_tape_that_is_written_states_its_period_and_replays_the_frames() {
    let c = composed(&plain);
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("scenario.mcap");
    let rows = flight::rows(&c, &plain).expect("rows");
    let written = flight::write_tape(&c, &rows, &path).expect("written");
    assert_eq!(written as usize, c.frames.len());
    let tape = Tape::replaying(&path).expect("reads");
    let pace = tape.pace().expect("states its period");
    assert_eq!(pace, tuile_tape::Pace::per_second(60).expect("pace"));
    // A tape lasts until its last pose: one period less than its frames.
    let seconds = tape.duration_s(None).expect("lasts");
    let last = c.pace.time_of(c.frames.len() as u64 - 1);
    assert!((seconds - last).abs() < 1e-9, "{seconds} against {last}");
    let pose = tape.pose_at(10.0, None).expect("pose");
    assert_eq!(pose.frame, c.frames[600]);
}

/// Where the ground is not known, the scenario is refused, not guessed at.
#[test]
fn an_unknown_ground_refuses_the_scenario() {
    let nowhere = |_: f64, _: f64| None;
    let scenario = Scenario::parse(&text("", &segments())).expect("parses");
    assert!(compose(&scenario, &nowhere).is_err());
}
