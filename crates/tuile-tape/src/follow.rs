// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Flying a height above the ground: the ground a path is asked over, and
//! the envelope that keeps the camera clear of it.
//!
//! A tape knows no terrain. A path whose waypoints state a height above
//! ground ([`crate::waypoints::Waypoint::agl_m`]) is resolved by the
//! generator against a [`Ground`] the caller hands in, once, before the tape
//! is written: the tape that comes out states heights over the ellipsoid
//! like every other.
//!
//! # The envelope
//!
//! The height over the ground is not the ground's profile copied (the camera
//! would shake with every bump) nor a straight line between waypoints (it
//! would go through the first ridge). It is an **envelope** of the ground
//! the camera is about to fly over, in the time domain:
//!
//! 1. the ground is sampled along the path, one sample every
//!    [`Follow::sample_s`] seconds of the flight (a frame, if not stated);
//! 2. at each sample, `M` is the highest ground in the window from
//!    [`Follow::smooth_s`] seconds behind to [`Follow::lead_s`] plus
//!    [`Follow::smooth_s`] seconds ahead: a look-ahead whose length in
//!    metres is the speed times the lead time, whatever the speed;
//! 3. `M` is smoothed by a raised-cosine kernel `smooth_s` seconds each way.
//!
//! The kernel is no wider than the margin the window was given, so every
//! smoothed value is a mean of values each at least the highest ground from
//! now to `lead_s` ahead: **the envelope never goes under the ground of the
//! next `lead_s` seconds**, at the samples, whatever the shape of the ground
//! (a test holds it). The kernel is continuous and compact, so the envelope
//! is continuous in position and in velocity, and its vertical acceleration
//! across a step of the ground of height `J` is at most
//! `J · π / (2 · smooth_s²)` — independent of the speed, because the window
//! is in time.
//!
//! The film's time is the path's own: the path is flown in plan as at sea
//! level, its speeds are ground speeds, and the window is exactly `lead_s` of
//! film.
//!
//! The camera flies the envelope plus a height above it, itself given by the
//! waypoints and at least [`Follow::clearance_m`]; over smooth ground it is
//! that height above the ground ahead (the slope times the look-ahead more
//! on a climb, the slope times the smoothing less on a descent).
//!
//! Every value that shapes the path is the caller's: the lead time, the
//! smoothing time, the clearance floor, the sample spacing (or the frame
//! rate it derives from).

use std::collections::VecDeque;

/// The ground a path is asked over.
///
/// Heights are metres over the WGS84 ellipsoid, as a terrain states them.
/// `None` where nothing is known: a path that has to be flown there is
/// refused, never guessed at.
pub trait Ground {
    /// The height of the ground at `lon_deg`, `lat_deg`, degrees.
    fn height(&self, lon_deg: f64, lat_deg: f64) -> Option<f64>;
}

impl<F: Fn(f64, f64) -> Option<f64>> Ground for F {
    fn height(&self, lon_deg: f64, lat_deg: f64) -> Option<f64> {
        self(lon_deg, lat_deg)
    }
}

/// How a path flies over a [`Ground`]; every field is the caller's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Follow {
    /// Seconds ahead of the camera the envelope clears the ground of.
    pub lead_s: f64,
    /// Seconds each way of the smoothing kernel: the shorter it is, the
    /// steeper the camera follows a step of the ground.
    pub smooth_s: f64,
    /// The least height over the ground, metres: every waypoint states at
    /// least this, so the camera is at least this far above the envelope.
    pub clearance_m: f64,
    /// Seconds of flight between two samples of the ground; `None` is one
    /// frame.
    pub sample_s: Option<f64>,
}

impl Follow {
    /// What is wrong with it, if anything.
    pub fn check(&self) -> Result<(), String> {
        let positive = |what: &str, v: f64| {
            if v.is_finite() && v > 0.0 {
                Ok(())
            } else {
                Err(format!("{what} is a positive number, not {v}"))
            }
        };
        positive("the lead time", self.lead_s)?;
        positive("the smoothing time", self.smooth_s)?;
        if !(self.clearance_m.is_finite() && self.clearance_m >= 0.0) {
            return Err(format!(
                "the clearance is metres, zero or more, not {}",
                self.clearance_m
            ));
        }
        if let Some(sample_s) = self.sample_s {
            positive("the sample spacing", sample_s)?;
        }
        Ok(())
    }

    /// The most the envelope's vertical acceleration is across one step of
    /// the ground of `step_m` metres: `step_m · π / (2 · smooth_s²)`, m/s².
    pub fn vertical_acceleration_bound(&self, step_m: f64) -> f64 {
        step_m * std::f64::consts::PI / (2.0 * self.smooth_s * self.smooth_s)
    }
}

/// The envelope of `ground`, sampled every `dt` seconds: see the module.
/// One value for each sample, never under the highest ground from it to
/// `lead_s` seconds ahead (the samples within, the last included).
pub fn envelope(ground: &[f64], dt: f64, follow: &Follow) -> Vec<f64> {
    let n = ground.len();
    if n == 0 {
        return Vec::new();
    }
    // Whole samples, rounded up: a window is never shorter than its seconds.
    let lead = (follow.lead_s / dt).ceil() as usize;
    let half = ((follow.smooth_s / dt).ceil() as usize).max(1);
    let highest = window_max(ground, half, lead + half);
    // A raised cosine, positive at every sample it spans.
    let weights: Vec<f64> = (0..=2 * half)
        .map(|k| {
            let m = k as f64 - half as f64;
            1.0 + (std::f64::consts::PI * m / (half as f64 + 1.0)).cos()
        })
        .collect();
    let total: f64 = weights.iter().sum();
    (0..n)
        .map(|i| {
            weights
                .iter()
                .enumerate()
                .map(|(k, w)| {
                    // The ends are held: the window beyond is the end's.
                    let p = (i + k).saturating_sub(half).min(n - 1);
                    w * highest[p]
                })
                .sum::<f64>()
                / total
        })
        .collect()
}

/// For each index `p`, the highest value from `p - back` to `p + ahead`,
/// clipped to the slice.
fn window_max(values: &[f64], back: usize, ahead: usize) -> Vec<f64> {
    let n = values.len();
    let mut candidates: VecDeque<usize> = VecDeque::new();
    let mut next = 0;
    let mut out = Vec::with_capacity(n);
    for p in 0..n {
        let right = (p + ahead).min(n - 1);
        while next <= right {
            while candidates
                .back()
                .is_some_and(|&b| values[b] <= values[next])
            {
                candidates.pop_back();
            }
            candidates.push_back(next);
            next += 1;
        }
        let left = p.saturating_sub(back);
        while candidates.front().is_some_and(|&f| f < left) {
            candidates.pop_front();
        }
        out.push(values[candidates[0]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOLLOW: Follow = Follow {
        lead_s: 4.0,
        smooth_s: 2.0,
        clearance_m: 30.0,
        sample_s: None,
    };

    /// The window maximum is the brute force's, at both ends too.
    #[test]
    fn the_window_maximum_is_the_brute_force_one() {
        let values: Vec<f64> = (0..200)
            .map(|i| ((i * 37 % 101) as f64).sin() * 50.0)
            .collect();
        for (back, ahead) in [(0, 0), (3, 0), (0, 7), (5, 11), (300, 300)] {
            let got = window_max(&values, back, ahead);
            for (p, g) in got.iter().enumerate() {
                let lo = p.saturating_sub(back);
                let hi = (p + ahead).min(values.len() - 1);
                let want = values[lo..=hi].iter().copied().fold(f64::MIN, f64::max);
                assert_eq!(*g, want, "{back},{ahead} at {p}");
            }
        }
    }

    /// Whatever the ground, the envelope clears the highest ground from a
    /// sample to the lead time ahead.
    #[test]
    fn the_envelope_clears_the_ground_ahead() {
        let dt = 0.1;
        let ground: Vec<f64> = (0..600)
            .map(|i| {
                let x = f64::from(i);
                1000.0 + 300.0 * (x / 37.0).sin().max(0.0) + if i % 97 == 0 { 120.0 } else { 0.0 }
            })
            .collect();
        let e = envelope(&ground, dt, &FOLLOW);
        let lead = (FOLLOW.lead_s / dt).ceil() as usize;
        for i in 0..ground.len() {
            let ahead = ground[i..=(i + lead).min(ground.len() - 1)]
                .iter()
                .copied()
                .fold(f64::MIN, f64::max);
            assert!(e[i] >= ahead - 1e-9, "{} under {ahead} at {i}", e[i]);
        }
    }

    /// Flat ground gives a flat envelope at its height.
    #[test]
    fn a_flat_ground_has_a_flat_envelope() {
        let e = envelope(&[812.0; 100], 0.1, &FOLLOW);
        assert!(e.iter().all(|h| (h - 812.0).abs() < 1e-9));
    }
}
