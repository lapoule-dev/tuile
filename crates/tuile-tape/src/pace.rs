// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tape's wall frame period, and the pose at a time.
//!
//! A tape's frames are indexed, not timed: the camera messages' log time is
//! the frame index over sixty, whatever rate the generator used, and
//! `/clock` states the sky's instant, which a time-lapse sets to hours per
//! frame. Neither says how long a frame lasts on the wall. A tape may state
//! it ([`crate::Tape::set_pace`]), so that playing it at its own speed has
//! something true to read; nothing is guessed when it does not.
//!
//! # The carrier
//!
//! One MCAP **metadata record**, named [`PACE_RECORD`], holding
//! `period = "<seconds numerator>/<seconds denominator>"`, indexed in the
//! summary. It is the lightest carrier the format has: no schema, no
//! channel, no message, so every reader that streams messages ([`crate::messages`],
//! [`crate::Tape::replaying`], the session reader) passes over it, and a tape
//! that does not state a period is byte for byte what it was. The period is
//! a rational number of seconds, exact for 1/24 as for 1001/30000.
//!
//! A tape recovered from its crash journal ([`crate::Tape::recover`]) does
//! not state a period: the journal holds poses only.

use glam::{DMat3, DQuat, DVec3};

use crate::Frame;

/// The name of the metadata record that states a tape's frame period.
pub const PACE_RECORD: &str = "tuile.pace";

/// The key of the period in that record.
pub(crate) const PACE_KEY: &str = "period";

/// The wall time one frame lasts: a rational number of seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    seconds_num: u64,
    seconds_den: u64,
}

impl Pace {
    /// A period of `seconds_num / seconds_den` seconds, both above zero.
    pub fn new(seconds_num: u64, seconds_den: u64) -> Result<Self, String> {
        if seconds_num == 0 || seconds_den == 0 {
            return Err(format!(
                "a frame period is a positive number of seconds, not {seconds_num}/{seconds_den}"
            ));
        }
        let g = gcd(seconds_num, seconds_den);
        Ok(Self {
            seconds_num: seconds_num / g,
            seconds_den: seconds_den / g,
        })
    }

    /// A period of one over `frames` a second.
    pub fn per_second(frames: u64) -> Result<Self, String> {
        Self::new(1, frames)
    }

    /// The period as stored: `<numerator>/<denominator>` seconds, the
    /// fraction reduced.
    pub fn to_text(self) -> String {
        format!("{}/{}", self.seconds_num, self.seconds_den)
    }

    pub(crate) fn from_text(text: &str) -> Result<Self, String> {
        let (num, den) = text
            .split_once('/')
            .ok_or_else(|| format!("a frame period is <num>/<den> seconds, not {text}"))?;
        let number = |n: &str| {
            n.parse::<u64>()
                .map_err(|_| format!("a frame period is <num>/<den> seconds, not {text}"))
        };
        Self::new(number(num)?, number(den)?)
    }

    /// The period in seconds.
    pub fn period_s(&self) -> f64 {
        self.seconds_num as f64 / self.seconds_den as f64
    }

    /// The wall time frame `k` (from 0) is shown at, seconds.
    pub fn time_of(&self, k: u64) -> f64 {
        k as f64 * self.seconds_num as f64 / self.seconds_den as f64
    }

    /// The (fractional) index of the frame shown `seconds` in.
    ///
    /// A time within rounding of a whole number of periods gives that number
    /// exactly: the product `k × period` and its quotient by the period are
    /// two roundings, and a pose at the time of frame `k` is frame `k`, not a
    /// blend one ulp from it.
    pub fn index_at(&self, seconds: f64) -> f64 {
        let u = seconds * self.seconds_den as f64 / self.seconds_num as f64;
        let whole = u.round();
        if (u - whole).abs() <= 4.0 * f64::EPSILON * whole.abs().max(1.0) {
            whole
        } else {
            u
        }
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// A tape's camera at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub frame: Frame,
    /// The time is at or past the tape's duration: this is its last frame.
    pub over: bool,
}

/// The camera `seconds` in, for `frames` shown one every `pace`: the first
/// frame before the start, the last at and after the end, and between two
/// frames the camera interpolated ([`blend`]).
///
/// `frames` is not empty.
pub fn pose_at(frames: &[Frame], pace: Pace, seconds: f64) -> Pose {
    let last = frames.len() - 1;
    // Not a number, or before the start: the first frame.
    if seconds.is_nan() || seconds <= 0.0 {
        return Pose {
            frame: frames[0],
            over: last == 0,
        };
    }
    let u = pace.index_at(seconds);
    if u >= last as f64 {
        return Pose {
            frame: frames[last],
            over: true,
        };
    }
    let k = u.floor();
    let frame = blend(&frames[k as usize], &frames[k as usize + 1], u - k);
    Pose { frame, over: false }
}

/// The camera a share `w` (in \[0, 1\]) of the way from `a` to `b`.
///
/// The position and the field of view are linear. The look is a rotation:
/// the turn that takes `a`'s frame (direction, up) to `b`'s by the shortest
/// way, taken a share `w` of it, so the direction and the up stay unit
/// vectors, square to each other, and continuous with `w`. A camera held
/// (`a == b`) is held exactly, and `w == 0` is `a` exactly.
pub fn blend(a: &Frame, b: &Frame, w: f64) -> Frame {
    if w <= 0.0 || a == b {
        return *a;
    }
    let position = DVec3::from_array(a.position).lerp(DVec3::from_array(b.position), w);
    let fovy = a.fovy + (b.fovy - a.fovy) * w;
    let (direction, up) = match (basis(a), basis(b)) {
        (Some((qa, da, ua)), Some((qb, _, _))) => {
            let turn = (qb * qa.inverse()).normalize();
            let r = DQuat::IDENTITY.slerp(turn, w);
            ((r * da).normalize(), (r * ua).normalize())
        }
        // A frame whose up is no up (along the direction, or none): the
        // look moves straight, renormalised.
        _ => (
            DVec3::from_array(a.direction)
                .lerp(DVec3::from_array(b.direction), w)
                .normalize_or(DVec3::from_array(a.direction)),
            DVec3::from_array(a.up)
                .lerp(DVec3::from_array(b.up), w)
                .normalize_or(DVec3::from_array(a.up)),
        ),
    };
    Frame {
        position: position.to_array(),
        direction: direction.to_array(),
        up: up.to_array(),
        fovy,
    }
}

/// The rotation of a frame's look, with its direction and its up made
/// unit and square to each other.
fn basis(f: &Frame) -> Option<(DQuat, DVec3, DVec3)> {
    let d = DVec3::from_array(f.direction).try_normalize()?;
    let up = DVec3::from_array(f.up);
    let u = (up - d * d.dot(up)).try_normalize()?;
    let q = DQuat::from_mat3(&DMat3::from_cols(d, u, d.cross(u)));
    Some((q, d, u))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(x: f64, heading: f64, fovy: f64) -> Frame {
        let (s, c) = heading.sin_cos();
        Frame {
            position: [x, 2.0 * x, -x],
            direction: [s, c, 0.0],
            up: [0.0, 0.0, 1.0],
            fovy,
        }
    }

    #[test]
    fn a_period_is_exact_and_in_lowest_terms() {
        let p = Pace::new(2, 48).expect("pace");
        assert_eq!(p, Pace::per_second(24).expect("pace"));
        assert_eq!(p.to_text(), "1/24");
        assert_eq!(
            Pace::from_text("1001/30000").expect("pace").to_text(),
            "1001/30000"
        );
        assert!(Pace::new(0, 5).is_err() && Pace::new(1, 0).is_err());
        assert!(Pace::from_text("1/x").is_err() && Pace::from_text("0.04").is_err());
    }

    /// At the time of frame `k` the pose is frame `k`, bit for bit, whatever
    /// the period; between two frames it lies between them.
    #[test]
    fn the_pose_at_a_frame_s_time_is_that_frame() {
        let frames: Vec<Frame> = (0..200)
            .map(|k| {
                frame(
                    f64::from(k) * 1.37,
                    f64::from(k) * 0.01,
                    1.0 + f64::from(k) * 1e-3,
                )
            })
            .collect();
        for pace in [
            Pace::per_second(24).expect("pace"),
            Pace::per_second(60).expect("pace"),
            Pace::new(1001, 30000).expect("pace"),
            Pace::new(1, 7).expect("pace"),
        ] {
            for k in 0..frames.len() as u64 - 1 {
                let pose = pose_at(&frames, pace, pace.time_of(k));
                assert!(pose.frame == frames[k as usize], "frame {k} at {pace:?}");
                assert!(!pose.over);
            }
        }
    }

    #[test]
    fn the_poses_lie_on_the_interpolated_path() {
        let a = frame(0.0, 0.0, 1.0);
        let b = frame(10.0, 1.0, 2.0);
        let frames = [a, b];
        let pace = Pace::per_second(10).expect("pace");
        for step in 1..10 {
            let w = f64::from(step) / 10.0;
            let pose = pose_at(&frames, pace, w * pace.period_s());
            let t = pose.frame;
            // Position and field of view are linear.
            assert!((t.position[0] - 10.0 * w).abs() < 1e-12, "{w}");
            assert!((t.fovy - (1.0 + w)).abs() < 1e-12);
            // The look stays a unit pair, square, and turns by a share of
            // the angle between the two: here a rotation about +z.
            let (d, u) = (DVec3::from_array(t.direction), DVec3::from_array(t.up));
            assert!((d.length() - 1.0).abs() < 1e-12 && (u.length() - 1.0).abs() < 1e-12);
            assert!(d.dot(u).abs() < 1e-12);
            let heading = d[0].atan2(d[1]);
            assert!((heading - w).abs() < 1e-12, "heading {heading} at {w}");
        }
    }

    #[test]
    fn the_end_is_the_last_frame_and_says_so() {
        let frames: Vec<Frame> = (0..5).map(|k| frame(f64::from(k), 0.0, 1.0)).collect();
        let pace = Pace::per_second(4).expect("pace");
        assert!(!pose_at(&frames, pace, 0.99).over);
        for t in [1.0, 1.5, 100.0] {
            let pose = pose_at(&frames, pace, t);
            assert!(pose.over && pose.frame == frames[4], "{t}");
        }
        for t in [-1.0, 0.0, f64::NAN] {
            assert!(pose_at(&frames, pace, t).frame == frames[0], "{t}");
        }
    }

    /// A run of identical frames is held: the pose in it is the frame,
    /// exactly, at any time inside.
    #[test]
    fn a_hold_stays_a_hold() {
        let held = frame(3.0, 0.4, 1.2);
        let frames = [frame(0.0, 0.0, 1.0), held, held, held, frame(9.0, 1.0, 1.0)];
        let pace = Pace::per_second(10).expect("pace");
        for t in [0.11, 0.15, 0.2, 0.25, 0.29] {
            assert!(pose_at(&frames, pace, t).frame == held, "{t}");
        }
    }

    /// Two frames half a turn about the same axis apart do not flip:
    /// the look stays continuous across a large rotation.
    #[test]
    fn the_look_is_continuous_across_a_large_turn() {
        let frames = [frame(0.0, 0.0, 1.0), frame(0.0, 3.0, 1.0)];
        let pace = Pace::per_second(100).expect("pace");
        let mut before = DVec3::from_array(frames[0].direction);
        for step in 1..100 {
            let t = pose_at(&frames, pace, f64::from(step) / 10000.0).frame;
            let d = DVec3::from_array(t.direction);
            assert!(before.angle_between(d) < 0.05, "a jump at step {step}");
            before = d;
        }
    }
}
