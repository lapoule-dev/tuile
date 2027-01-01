// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Two runs put on one axis, by **tape instant** and never by frame number
//! (`docs/23-flight-bench.md` §6).
//!
//! On the wall clock two versions do not draw the same number of frames, so
//! frame *n* of one run and frame *n* of another show different poses. Each
//! drawn frame records the tape instant it drew (`/viewer/pace` `tape_s`), and
//! that instant is the only axis the two share.
//!
//! A run with no frame at an instant is not an error and not a blank: it is a
//! stall, or the end of that run, and saying so is information the reader
//! wants. Nothing here invents a frame to fill a gap.
//!
//! Pure, and built for wasm as well as for the server: the page aligns in the
//! browser with the same code that the server's tests exercise.

/// How long a frame may stay on screen, in multiples of the run's usual frame
/// duration, before the run counts as having none at that instant.
///
/// It is a multiple rather than a duration because a run's frame rate is its
/// own: 2.5 times the median is a frame that plainly did not arrive, on a run
/// at any pace.
pub const STALL_FACTOR: f64 = 2.5;

/// The longest a frame may stay on screen before the run counts as having
/// none: [`STALL_FACTOR`] times the median frame duration.
///
/// `None` when the run drew no frame, which is a run with no axis at all.
#[must_use]
pub fn stall_threshold(frame_s: &[f64]) -> Option<f64> {
    if frame_s.is_empty() {
        return None;
    }
    let mut sorted = frame_s.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    Some(STALL_FACTOR * sorted[sorted.len() / 2])
}

/// The frame a run shows at one tape instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameAt {
    /// The frame's index among the run's drawn frames, or `None` when the
    /// instant is before the run's first frame.
    pub index: Option<usize>,
    /// Seconds from that frame's own instant to the instant asked for.
    pub gap_s: f64,
    /// Whether the run has no frame on screen at that instant: before its
    /// first, or held past the stall threshold.
    pub missing: bool,
}

/// The frame a run shows at tape instant `t`: the last frame drawn at or
/// before it. `tape_s` is ascending.
#[must_use]
pub fn frame_at(tape_s: &[f64], stall_s: f64, t: f64) -> FrameAt {
    let mut lo = 0usize;
    let mut hi = tape_s.len();
    // The first index whose instant is past `t`; the one before it is the
    // frame on screen.
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if tape_s[mid] <= t {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return FrameAt {
            index: None,
            gap_s: f64::INFINITY,
            missing: true,
        };
    }
    let index = lo - 1;
    let gap_s = t - tape_s[index];
    FrameAt {
        index: Some(index),
        gap_s,
        missing: gap_s > stall_s,
    }
}

/// The tape range a run covers: from its first frame's instant to the end of
/// its last frame. `None` when it drew none.
#[must_use]
pub fn tape_range(tape_s: &[f64], frame_s: &[f64]) -> Option<(f64, f64)> {
    let last = tape_s.len().checked_sub(1)?;
    let tail = frame_s.get(last).copied().unwrap_or(0.0);
    Some((tape_s[0], tape_s[last] + tail))
}

/// The tape range that covers both runs, so one axis carries the pair.
#[must_use]
pub fn shared_range(a: Option<(f64, f64)>, b: Option<(f64, f64)>) -> Option<(f64, f64)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// Per frame, whether any of the given per-frame series is above its own
/// threshold: a frame is flagged when at least one detector says so.
#[must_use]
pub fn flagged_frames(series: &[(&[f64], f64)]) -> Vec<bool> {
    let n = series.iter().map(|(v, _)| v.len()).max().unwrap_or(0);
    let mut out = vec![false; n];
    for (values, above) in series {
        for (i, v) in values.iter().enumerate() {
            if *v > *above {
                out[i] = true;
            }
        }
    }
    out
}

/// The tape instants at which an anomaly episode starts: a flagged frame whose
/// predecessor is not flagged.
///
/// An episode rather than a frame because a hole that lasts a second is one
/// thing to go and look at, not sixty.
#[must_use]
pub fn episode_starts(tape_s: &[f64], flagged: &[bool]) -> Vec<f64> {
    let mut out = Vec::new();
    for (i, on) in flagged.iter().enumerate() {
        if *on && !(i > 0 && flagged[i - 1]) {
            if let Some(t) = tape_s.get(i) {
                out.push(*t);
            }
        }
    }
    out
}

/// The nearest episode start strictly after (`forward`) or before the instant
/// `t`, over several runs' start lists. `None` when there is none that way.
///
/// `eps` absorbs the float noise of an instant just landed on, so pressing the
/// key twice moves twice.
#[must_use]
pub fn neighbour_episode(starts: &[&[f64]], t: f64, forward: bool, eps: f64) -> Option<f64> {
    let mut best: Option<f64> = None;
    for list in starts {
        for s in *list {
            let takes = if forward { *s > t + eps } else { *s < t - eps };
            if !takes {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) if forward => *s < b,
                Some(b) => *s > b,
            };
            if better {
                best = Some(*s);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 60 frames a second: the usual frame duration is 1/60 s, so a frame held
    /// for more than 2.5 of them is a stall.
    #[test]
    fn the_stall_threshold_is_the_runs_own_pace() {
        let frame_s = vec![1.0 / 60.0; 9];
        let stall = stall_threshold(&frame_s).expect("a threshold");
        assert!((stall - 2.5 / 60.0).abs() < 1e-12, "{stall}");
        assert_eq!(stall_threshold(&[]), None);
    }

    /// Frame *n* of one run is not frame *n* of the other: each side shows the
    /// last frame it drew at or before the instant.
    #[test]
    fn each_side_shows_its_last_frame_at_or_before_the_instant() {
        // A run at 60 fps and one that drew every other frame.
        let fast: Vec<f64> = (0..10).map(|i| f64::from(i) / 60.0).collect();
        let slow: Vec<f64> = (0..5).map(|i| f64::from(i) / 30.0).collect();
        let t = 5.5 / 60.0;
        assert_eq!(frame_at(&fast, 2.5 / 60.0, t).index, Some(5));
        assert_eq!(frame_at(&slow, 2.5 / 30.0, t).index, Some(2));
    }

    /// Before the first frame there is nothing on screen, and that is said
    /// rather than shown as frame zero.
    #[test]
    fn before_the_first_frame_a_run_has_none() {
        let tape = [1.0, 2.0, 3.0];
        let at = frame_at(&tape, 2.5, 0.5);
        assert_eq!(at.index, None);
        assert!(at.missing);
    }

    /// A frame held past the stall threshold is "no frame at this instant",
    /// which is itself information (§6).
    #[test]
    fn a_frame_held_past_the_stall_is_no_frame_at_that_instant() {
        let tape = [0.0, 1.0];
        let stall = 0.1;
        let held = frame_at(&tape, stall, 0.9);
        assert_eq!(held.index, Some(0), "it is still the frame that was drawn");
        assert!(held.missing, "but the run has nothing on screen at 0.9 s");
        let fresh = frame_at(&tape, stall, 1.05);
        assert_eq!(fresh.index, Some(1));
        assert!(!fresh.missing);
    }

    /// An instant exactly on a frame's own instant shows that frame, not the
    /// one before it.
    #[test]
    fn an_instant_on_a_frames_own_instant_shows_that_frame() {
        let tape = [0.0, 1.0, 2.0];
        assert_eq!(frame_at(&tape, 2.5, 1.0).index, Some(1));
        assert_eq!(frame_at(&tape, 2.5, 1.0).gap_s, 0.0);
    }

    #[test]
    fn one_axis_covers_both_runs() {
        let a = tape_range(&[0.0, 1.0, 2.0], &[1.0, 1.0, 1.0]);
        let b = tape_range(&[0.5, 1.5], &[1.0, 1.0]);
        assert_eq!(a, Some((0.0, 3.0)));
        assert_eq!(shared_range(a, b), Some((0.0, 3.0)));
        assert_eq!(shared_range(None, b), b);
        assert_eq!(shared_range(None, None), None);
        assert_eq!(tape_range(&[], &[]), None);
    }

    /// A hole that lasts twenty frames is one episode to go and look at.
    #[test]
    fn an_episode_starts_where_the_flagging_starts() {
        let tape: Vec<f64> = (0..8).map(f64::from).collect();
        let flagged = [false, true, true, false, false, true, false, false];
        assert_eq!(episode_starts(&tape, &flagged), [1.0, 5.0]);
    }

    #[test]
    fn a_frame_is_flagged_when_any_detector_says_so() {
        let holes = [0.0, 0.2, 0.0];
        let delay = [0.0, 0.0, 0.5];
        let flagged = flagged_frames(&[(&holes, 0.0), (&delay, 0.25)]);
        assert_eq!(flagged, [false, true, true]);
    }

    /// The next episode is taken across both runs: the reader asks "where do
    /// these two diverge", not "where does this one".
    #[test]
    fn the_next_episode_is_the_nearest_on_either_side() {
        let before = [1.0, 4.0];
        let next = [2.5];
        let starts: [&[f64]; 2] = [&before, &next];
        assert_eq!(neighbour_episode(&starts, 0.0, true, 1e-6), Some(1.0));
        assert_eq!(neighbour_episode(&starts, 1.0, true, 1e-6), Some(2.5));
        assert_eq!(neighbour_episode(&starts, 4.0, true, 1e-6), None);
        assert_eq!(neighbour_episode(&starts, 4.0, false, 1e-6), Some(2.5));
        assert_eq!(neighbour_episode(&starts, 1.0, false, 1e-6), None);
    }
}
