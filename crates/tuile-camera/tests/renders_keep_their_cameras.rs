// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The guarantee that the hand's gestures are no part of a render's camera:
//! a film's camera plan and a scripted path, replayed through the controller,
//! give these states to the micrometre. The figures were read before the
//! gestures' turns were changed, and a change to the gestures leaves them.

use tuile_camera::path::{follow_camera, pursue, TurnLimits};
use tuile_camera::{CameraController, GlobeCamera, DEFAULT_GLOBE_FOVY};
use tuile_core::geo::{geodetic_to_ecef, Geodetic};

/// Eye, look and up.
type State = [f64; 9];

fn state(c: &GlobeCamera) -> State {
    let [p, d, u] = [c.position, c.direction, c.up].map(|v| v.to_array());
    [p[0], p[1], p[2], d[0], d[1], d[2], u[0], u[1], u[2]]
}

fn assert_states(got: &[State], wanted: &[State]) {
    assert_eq!(got.len(), wanted.len(), "{got:?}");
    for (i, (g, w)) in got.iter().zip(wanted).enumerate() {
        for k in 0..9 {
            // Metres for the eye, units for the two axes.
            let within = if k < 3 { 1e-6 } else { 1e-12 };
            assert!(
                (g[k] - w[k]).abs() < within,
                "state {i} is not the one recorded:\n got {g:?}\nwant {w:?}"
            );
        }
    }
}

/// A film's camera: following a subject along a route, its heading pursued
/// at a bounded rate, each frame driven as a replay drives it.
#[test]
fn a_films_camera_plan_replays_to_the_same_states() {
    let dt = 1.0 / 30.0;
    let targets: Vec<f64> = (0..90).map(|i| 0.4 + f64::from(i) * 0.02).collect();
    let limits = TurnLimits {
        max_rate: 0.5,
        max_accel: 0.5,
    };
    let headings = pursue(&targets, dt, limits);
    let plan = headings.iter().enumerate().map(|(i, &heading)| {
        let subject = geodetic_to_ecef(Geodetic {
            lon: (6.4 + i as f64 * 1e-4).to_radians(),
            lat: 45.1_f64.to_radians(),
            height: 1500.0,
        });
        follow_camera(subject, heading, 0.5, 900.0, DEFAULT_GLOBE_FOVY)
    });

    let mut controller: Option<CameraController> = None;
    let mut kept = Vec::new();
    for (i, planned) in plan.enumerate() {
        let c = controller.get_or_insert_with(|| CameraController::new(planned));
        c.drive(planned);
        c.advance(dt);
        assert_eq!(state(&c.camera), state(&planned), "frame {i} left the plan");
        if i % 44 == 1 {
            kept.push(state(&c.camera));
        }
    }
    assert_states(
        &kept,
        &[
            [
                4483521.080837359,
                502605.48346586636,
                4496054.581812689,
                -0.9433025992486531,
                0.23853177934970957,
                0.23083066627074583,
                0.2839949638593963,
                0.21997041615326304,
                0.9332523112855713,
            ],
            [
                4483347.576156002,
                502617.88902047207,
                4496225.060706729,
                -0.7934385471244662,
                0.6072400768459812,
                0.04140967289297374,
                0.3658591809296962,
                0.42145806047655904,
                0.8297711509740437,
            ],
            [
                4482946.069010716,
                502755.3022300326,
                4496607.444176882,
                -0.3902677971381748,
                0.8370476828823827,
                -0.38346084949855164,
                0.5861054730214207,
                0.5470639106867087,
                0.5976633267304442,
            ],
        ],
    );
}

/// A scripted path: places jumped to one after the other, each then advanced
/// frame by frame.
#[test]
fn a_scripted_path_of_jumps_replays_to_the_same_states() {
    let place = |lat: f64, lon: f64, alt: f64, heading: f64, pitch: f64| {
        GlobeCamera::from_geodetic(
            lat.to_radians(),
            lon.to_radians(),
            alt,
            heading.to_radians(),
            pitch.to_radians(),
            DEFAULT_GLOBE_FOVY,
        )
    };
    let mut controller = CameraController::new(place(46.0, 2.0, 2.0e6, 0.0, 90.0));
    let mut kept = Vec::new();
    for camera in [
        place(45.83, 6.86, 6000.0, 135.0, 30.0),
        place(48.6361, -1.5115, 400.0, 270.0, 10.0),
        place(-33.9, 18.4, 250_000.0, 45.0, 75.0),
    ] {
        controller.jump_to(camera);
        for _ in 0..30 {
            controller.advance(1.0 / 60.0);
        }
        kept.push(state(&controller.camera));
    }
    assert_states(
        &kept,
        &[
            [
                4424172.435781071,
                532250.0701757955,
                4556405.1721376795,
                0.01705054303951048,
                0.6188393045511239,
                -0.785332537288975,
                0.8086674655075095,
                0.45338948072559093,
                0.37482650519545724,
            ],
            [
                4221686.857323703,
                -111396.6932913465,
                4764212.792309093,
                -0.14069043684255522,
                -0.9814381687260736,
                -0.13032774819148119,
                0.6459926192167815,
                -0.190754280124936,
                0.7391253889100684,
            ],
            [
                5225418.473081479,
                1738265.3670580164,
                -3676681.6251501786,
                -0.7216544478603648,
                -0.04718933668256109,
                0.6906431961489321,
                0.3497195417619652,
                0.8361485891880879,
                0.4225538769299974,
            ],
        ],
    );
}
