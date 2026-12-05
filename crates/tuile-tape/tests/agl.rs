// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A path flown at a height above a synthetic ground: ridges, a cliff, a
//! plateau and a gentle swell, along one parallel.

use glam::DVec3;
use tuile_core::geo::ecef_to_geodetic;
use tuile_tape::follow::Follow;
use tuile_tape::travel::Place;
use tuile_tape::waypoints::{Length, Waypoint, WaypointPath};
use tuile_tape::{Frame, Tape};

const LON0: f64 = 0.5;
const LAT: f64 = 42.7;
const FPS: f64 = 30.0;
/// Metres east of the first waypoint, for a longitude in degrees.
fn east_m(lon_deg: f64) -> f64 {
    (lon_deg - LON0).to_radians() * 6_378_137.0 * LAT.to_radians().cos()
}

fn lon_at(east_m: f64) -> f64 {
    LON0 + (east_m / (6_378_137.0 * LAT.to_radians().cos())).to_degrees()
}

/// The ground, by metres east: a gentle swell to 4 km, a ridge (150 m, 300 m
/// wide) at 6 km, a cliff of 100 m in 20 m at 9 km held to a plateau's edge at
/// 12 km, where it falls back in 20 m.
fn ground_east(x: f64) -> f64 {
    let ramp = |from: f64, width: f64| ((x - from) / width).clamp(0.0, 1.0);
    let smooth = |t: f64| t * t * (3.0 - 2.0 * t);
    let swell = if x < 4000.0 {
        30.0 * (std::f64::consts::TAU * x / 2000.0).sin()
    } else {
        0.0
    };
    let ridge = if (6000.0..6300.0).contains(&x) {
        150.0 * (std::f64::consts::PI * (x - 6000.0) / 300.0).sin()
    } else {
        0.0
    };
    let cliff = 100.0 * (smooth(ramp(9000.0, 20.0)) - smooth(ramp(12_000.0, 20.0)));
    1000.0 + swell + ridge + cliff
}

fn ground(lon_deg: f64, _lat_deg: f64) -> Option<f64> {
    Some(ground_east(east_m(lon_deg)))
}

const AGL: f64 = 120.0;

fn flight() -> WaypointPath {
    let at = |east: f64, speed: f64| Waypoint {
        place: Place {
            lon_deg: lon_at(east),
            lat_deg: LAT,
            height_m: 0.0,
        },
        agl_m: Some(AGL),
        heading_deg: 90.0,
        pitch_deg: -5.0,
        speed: Some(speed),
    };
    WaypointPath {
        waypoints: vec![
            at(0.0, 0.0),
            at(1000.0, 100.0),
            at(15_000.0, 100.0),
            at(16_000.0, 0.0),
        ],
        length: Length::Natural,
        fps: FPS,
        fovy_deg: 60.0,
        start_utc: None,
    }
}

const FOLLOW: Follow = Follow {
    lead_s: 6.0,
    smooth_s: 4.0,
    clearance_m: 30.0,
    sample_s: None,
};

fn height_over_ellipsoid(frame: &Frame) -> f64 {
    ecef_to_geodetic(DVec3::from_array(frame.position)).height
}

fn height_over_ground(frame: &Frame) -> (f64, f64) {
    let g = ecef_to_geodetic(DVec3::from_array(frame.position));
    let under = ground(g.lon.to_degrees(), g.lat.to_degrees()).expect("ground");
    (g.height - under, east_m(g.lon.to_degrees()))
}

/// The camera, 10 times a frame, is never nearer the ground than the
/// clearance floor — through the ridge, up the cliff, over the plateau.
#[test]
fn the_camera_never_goes_under_the_clearance_floor() {
    let plan = flight().plan_over(&ground, &FOLLOW).expect("planned");
    let steps = (plan.duration_s() * FPS * 10.0) as usize;
    let least = (0..=steps)
        .map(|k| height_over_ground(&plan.camera(k as f64 / (FPS * 10.0))).0)
        .fold(f64::INFINITY, f64::min);
    eprintln!("least height over the ground: {least:.2} m");
    assert!(
        least >= FOLLOW.clearance_m,
        "the camera came to {least:.2} m over the ground, under the floor of {} m",
        FOLLOW.clearance_m
    );
}

/// Over the swell the camera is the height asked over the ground, and no
/// more than the swell's own range above it: it does not copy the swell.
#[test]
fn over_smooth_ground_it_stays_within_a_band_of_the_height_asked() {
    let plan = flight().plan_over(&ground, &FOLLOW).expect("planned");
    let (mut least, mut most) = (f64::INFINITY, f64::NEG_INFINITY);
    for frame in plan.cameras() {
        let (over, east) = height_over_ground(&frame);
        if (200.0..3000.0).contains(&east) {
            least = least.min(over);
            most = most.max(over);
        }
    }
    // The swell is 60 m crest to trough: the look-ahead puts the camera over
    // the crest ahead, at most that much above the ground under it.
    let swell = 60.0;
    eprintln!("over the swell: {least:.2} .. {most:.2} m, asked {AGL}");
    assert!(
        least >= AGL - 0.5,
        "{least:.2} m is under the {AGL} m asked"
    );
    assert!(
        most <= AGL + swell + 0.5,
        "{most:.2} m is more than {swell} m over the {AGL} m asked"
    );
}

/// Its vertical acceleration, from the frames, stays under the bound the
/// envelope states for the highest step the ground makes (the ridge, 150 m).
#[test]
fn the_vertical_acceleration_stays_under_the_bound() {
    let plan = flight().plan_over(&ground, &FOLLOW).expect("planned");
    let heights: Vec<f64> = plan.cameras().iter().map(height_over_ellipsoid).collect();
    let dt = 1.0 / FPS;
    let bound = FOLLOW.vertical_acceleration_bound(150.0);
    let worst = heights
        .windows(3)
        .map(|h| ((h[2] - 2.0 * h[1] + h[0]) / (dt * dt)).abs())
        .fold(0.0, f64::max);
    eprintln!("worst vertical acceleration {worst:.2} m/s², bound {bound:.2}");
    assert!(
        worst <= bound,
        "vertical acceleration {worst:.2} m/s² is over the bound of {bound:.2}"
    );
}

/// The height is continuous in position and velocity: no frame's vertical
/// speed differs from its neighbour's by more than the acceleration bound
/// allows in a frame.
#[test]
fn the_height_has_no_velocity_step() {
    let plan = flight().plan_over(&ground, &FOLLOW).expect("planned");
    let dt = 1.0 / (FPS * 10.0);
    let n = (plan.duration_s() / dt) as usize;
    let height = |k: usize| height_over_ellipsoid(&plan.camera(k as f64 * dt));
    let speeds: Vec<f64> = (0..n).map(|k| (height(k + 1) - height(k)) / dt).collect();
    let step = FOLLOW.vertical_acceleration_bound(150.0) * dt;
    let worst = speeds
        .windows(2)
        .map(|v| (v[1] - v[0]).abs())
        .fold(0.0, f64::max);
    assert!(
        worst <= step,
        "the vertical speed steps by {worst:.4} m/s in {dt:.4} s, over {step:.4}"
    );
}

/// The tape the path makes reads back as it was written, to the bit.
#[test]
fn the_tape_reads_back_bit_for_bit() {
    let cameras = flight().cameras_over(&ground, &FOLLOW).expect("cameras");
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("agl.mcap");
    let mut tape = Tape::recording(&file).expect("tape");
    for camera in &cameras {
        tape.push(*camera);
    }
    assert_eq!(tape.finish().expect("finish"), cameras.len() as u64);
    let mut tape = Tape::replaying(&file).expect("replay");
    for (n, camera) in cameras.iter().enumerate() {
        let read = tape.next_frame().expect("a frame");
        let same = |a: [f64; 3], b: [f64; 3]| a.map(f64::to_bits) == b.map(f64::to_bits);
        assert!(
            same(read.position, camera.position),
            "position of frame {n}"
        );
        assert!(same(read.direction, camera.direction), "direction of {n}");
        assert!(same(read.up, camera.up), "up of {n}");
        assert_eq!(read.fovy.to_bits(), camera.fovy.to_bits(), "fovy of {n}");
    }
    assert!(tape.next_frame().is_none());
}

/// What is refused: a height over the ground without a ground, a ground
/// that does not know a place, a height under the clearance, a mixture.
#[test]
fn what_cannot_be_flown_is_refused() {
    let path = flight();
    let said = |r: Result<_, String>| match r {
        Ok(_) => panic!("planned"),
        Err(e) => e,
    };
    assert!(said(path.plan()).contains("plan_over"));
    let unknown = |lon: f64, _lat: f64| (east_m(lon) < 8000.0).then_some(1000.0);
    assert!(said(path.plan_over(&unknown, &FOLLOW)).contains("not known"));
    let mut low = path.clone();
    low.waypoints[1].agl_m = Some(FOLLOW.clearance_m - 1.0);
    assert!(said(low.plan_over(&ground, &FOLLOW)).contains("clearance"));
    let mut mixed = path.clone();
    mixed.waypoints[1].agl_m = None;
    assert!(said(mixed.plan_over(&ground, &FOLLOW)).contains("ellipsoid"));
    let no_lead = Follow {
        lead_s: 0.0,
        ..FOLLOW
    };
    assert!(said(path.plan_over(&ground, &no_lead)).contains("lead"));
}

/// The first and last frames are at the first and last waypoints in plan,
/// whatever the ground.
#[test]
fn the_ends_are_at_the_waypoints_in_plan() {
    let plan = flight().plan_over(&ground, &FOLLOW).expect("planned");
    let cameras = plan.cameras();
    for (frame, east) in [(cameras[0], 0.0), (cameras[cameras.len() - 1], 16_000.0)] {
        let g = ecef_to_geodetic(DVec3::from_array(frame.position));
        assert!((g.lon.to_degrees() - lon_at(east)).abs() < 1e-9, "{east}");
        assert!((g.lat.to_degrees() - LAT).abs() < 1e-3, "{east}");
    }
}

/// The path over a ground is the path at sea level, lifted: at every instant
/// the camera is over the same place, looking the same way, so the lead time
/// the envelope was given is exactly the film's own, and the speeds are
/// ground speeds.
#[test]
fn the_ground_changes_the_height_only() {
    let path = flight();
    let over = path.plan_over(&ground, &FOLLOW).expect("planned");
    let mut sea = path.clone();
    for w in &mut sea.waypoints {
        w.agl_m = None;
        w.place.height_m = 0.0;
    }
    let sea = sea.plan().expect("planned at sea level");
    assert_eq!(over.duration_s(), sea.duration_s());
    for n in (0..over.frames()).step_by(97) {
        let t = f64::from(n) / FPS;
        let (a, b) = (over.camera(t), sea.camera(t));
        let (ga, gb) = (
            ecef_to_geodetic(DVec3::from_array(a.position)),
            ecef_to_geodetic(DVec3::from_array(b.position)),
        );
        assert!(
            (ga.lon - gb.lon).abs() < 1e-12 && (ga.lat - gb.lat).abs() < 1e-12,
            "frame {n}"
        );
        assert!(ga.height > gb.height, "frame {n} is not lifted");
    }
}
