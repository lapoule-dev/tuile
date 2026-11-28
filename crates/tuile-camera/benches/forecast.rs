// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What one frame of the forecast costs: the motion model fed one pose and
//! the fan of every horizon built (`tuile_camera::forecast`), for a still
//! camera and for a hand that pans, zooms and turns at once.
//!
//! ```text
//! cargo bench -p tuile-camera --bench forecast
//! ```

use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use std::hint::black_box;
use tuile_camera::predict::{offset, Future, Pose, PredictConfig, Predictor};
use tuile_core::geo::Geodetic;

/// A pose `t` seconds into a constant motion: ground east and north m/s,
/// log-height, heading and pitch rates.
fn pose_at(t: f64, rate: [f64; 5]) -> Pose {
    let start = Geodetic {
        lon: 0.0139,
        lat: 0.7472,
        height: 3_000.0,
    };
    let g = offset(start, rate[0] * t, rate[1] * t);
    Pose {
        lat: g.lat,
        lon: g.lon,
        height: 3_000.0 * (rate[2] * t).exp(),
        heading: (0.3 + rate[3] * t).rem_euclid(std::f64::consts::TAU),
        pitch: 0.8 + rate[4] * t,
    }
}

/// A predictor warmed on a second of the motion, and the next instant.
fn warmed(rate: [f64; 5]) -> (Predictor, f64) {
    let mut p = Predictor::new(PredictConfig::default());
    let mut t = 0.0;
    while t < 1.0 {
        p.frame(t, &pose_at(t, rate).camera(0.6), Future::Interactive);
        t += 1.0 / 60.0;
    }
    (p, t)
}

fn bench(c: &mut Criterion) {
    for (name, rate) in [
        ("still", [0.0; 5]),
        ("pan_zoom_turn", [2_000.0, 500.0, -0.4, 0.3, 0.02]),
    ] {
        let (p, t) = warmed(rate);
        let camera = pose_at(t, rate).camera(0.6);
        let n = p.clone().frame(t, &camera, Future::Interactive).len();
        c.bench_function(&format!("forecast_frame/{name}/{n}_poses"), |b| {
            b.iter_batched(
                || p.clone(),
                |mut p| black_box(p.frame(t, &camera, Future::Interactive)),
                BatchSize::SmallInput,
            );
        });
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
