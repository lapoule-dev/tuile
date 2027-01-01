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

/// One column of a strip: a slice of the tape axis, and the **worst** frame in
/// it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Column {
    pub start_s: f64,
    pub end_s: f64,
    /// The largest share of the screen any frame in this slice flagged.
    pub worst: f64,
    /// The frame that flagged it, when any did.
    pub worst_frame: Option<u32>,
    /// That frame's magnitude, in the detector's own unit.
    pub magnitude: Option<f64>,
    /// The most separate regions any frame in this slice flagged.
    pub events: u32,
}

/// A detector's per-frame rows, reduced to `count` columns over `range`.
///
/// **The worst frame in a slice, never the mean.** A screen can be wrong for
/// one frame out of a thousand and that is a bug worth a morning; an average
/// over a thousand frames shows it as nothing at all. A strip that has been
/// averaged is a strip that lies about exactly the thing the bench exists to
/// find, so this takes the maximum and says which frame it was.
///
/// `count` of 0, or a range of no width, gives no columns.
#[must_use]
pub fn columns(
    tape_s: &[f64],
    frame: &[u32],
    fraction: &[f64],
    magnitude: &[Option<f64>],
    events: &[u32],
    range: (f64, f64),
    count: usize,
) -> Vec<Column> {
    let (from, to) = range;
    let width = to - from;
    // A width that is zero, negative or not a number has no columns: the two
    // runs shared no axis, and an axis invented here would be a lie about
    // where they diverge.
    if count == 0 || !width.is_finite() || width <= 0.0 {
        return Vec::new();
    }
    let step = width / count as f64;
    let mut out: Vec<Column> = (0..count)
        .map(|i| Column {
            start_s: from + step * i as f64,
            end_s: from + step * (i + 1) as f64,
            worst: 0.0,
            worst_frame: None,
            magnitude: None,
            events: 0,
        })
        .collect();
    for (i, t) in tape_s.iter().enumerate() {
        let slot = ((*t - from) / step).floor();
        if slot < 0.0 {
            continue;
        }
        // The last column takes an instant exactly at the end of the range.
        let slot = (slot as usize).min(count - 1);
        let Some(column) = out.get_mut(slot) else {
            continue;
        };
        let value = fraction.get(i).copied().unwrap_or(0.0);
        let these = events.get(i).copied().unwrap_or(0);
        column.events = column.events.max(these);
        if value > column.worst || (column.worst_frame.is_none() && value > 0.0) {
            column.worst = value;
            column.worst_frame = frame.get(i).copied();
            column.magnitude = magnitude.get(i).copied().flatten();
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

    /// The one test this module exists for. A screen wrong for a single frame
    /// out of a thousand is a bug worth a morning; averaged into a column it
    /// is nothing at all. The column takes the worst frame and names it.
    #[test]
    fn one_bad_frame_in_a_thousand_survives_the_strip() {
        let n = 1000usize;
        let tape: Vec<f64> = (0..n).map(|i| i as f64 / 60.0).collect();
        let frame: Vec<u32> = (0..n as u32).collect();
        let mut fraction = vec![0.0; n];
        let mut magnitude = vec![None; n];
        let events = vec![0u32; n];
        fraction[617] = 0.4;
        magnitude[617] = Some(123.0);
        let range = (0.0, n as f64 / 60.0);
        let columns = columns(&tape, &frame, &fraction, &magnitude, &events, range, 10);
        assert_eq!(columns.len(), 10);
        let worst = columns
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.worst.total_cmp(&b.1.worst))
            .expect("a worst column");
        assert_eq!(worst.0, 6, "the frame is at 617/1000 of the axis");
        assert_eq!(worst.1.worst, 0.4, "the worst frame, not the mean of 100");
        assert_eq!(worst.1.worst_frame, Some(617));
        assert_eq!(worst.1.magnitude, Some(123.0));
        // Every other column is clean, and says so.
        assert!(columns
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 6)
            .all(|(_, c)| c.worst == 0.0 && c.worst_frame.is_none()));
    }

    #[test]
    fn a_strip_of_no_width_or_no_columns_has_none() {
        let tape = [0.0, 1.0];
        let frame = [0u32, 1];
        let fraction = [0.5, 0.5];
        let magnitude = [None, None];
        let events = [1u32, 1];
        assert!(columns(&tape, &frame, &fraction, &magnitude, &events, (0.0, 0.0), 4).is_empty());
        assert!(columns(&tape, &frame, &fraction, &magnitude, &events, (0.0, 2.0), 0).is_empty());
    }

    /// An instant exactly at the end of the range belongs to the last column,
    /// not to one past the end.
    #[test]
    fn the_last_instant_lands_in_the_last_column() {
        let tape = [0.0, 1.0, 2.0];
        let frame = [0u32, 1, 2];
        let fraction = [0.0, 0.0, 0.75];
        let magnitude = [None, None, None];
        let events = [0u32, 0, 3];
        let columns = columns(&tape, &frame, &fraction, &magnitude, &events, (0.0, 2.0), 2);
        let last = columns.last().expect("a last column");
        assert_eq!(last.worst, 0.75);
        assert_eq!(last.worst_frame, Some(2));
        assert_eq!(last.events, 3);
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
