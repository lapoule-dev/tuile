// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The verdict of a streaming run: whether its capture lost a frame or
//! slowed the render, and what it was derived from.
//!
//! The invariant is that every drawn frame has its picture and the render
//! never waits on capture. A run that broke it is invalid and says why; a
//! run whose figures could not be judged is never valid either.

use crate::app::capture::{quantile, DepthBasis};

/// Why a run is invalid, the specification's words.
pub const FRAME_MISSED: &str = "frame_missed";
pub const READBACK_FULL: &str = "readback_full";
pub const CAPTURE_SLOWED_RENDER: &str = "capture_slowed_render";
pub const TAPE_UNFINISHED: &str = "tape_unfinished";

/// What a tape flown came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tape {
    /// None was flown: nothing to finish.
    NotFlown,
    /// The last pose was shown.
    Flown,
    /// The run ended before the tape's last pose.
    Unfinished,
}

/// The pipeline's own latency over the run, from a frame's start to its
/// sink, microseconds: set against the pre-roll's, it shows an underestimate
/// under load in figures, not only as an invalid run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLatency {
    pub p99_us: u64,
    pub max_us: u64,
}

/// The verdict: see the module.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureVerdict {
    /// No reason raised, and nothing left unjudged.
    pub valid: bool,
    /// The reasons raised, in the specification's words.
    pub reasons: Vec<&'static str>,
    /// The reasons the run could not be judged against. A run with any is
    /// not valid, and has no reason for it: its figures say what is missing.
    pub unevaluated: Vec<&'static str>,
    /// Frames the render loop drew, and frames that reached the sink.
    pub frames_drawn: u64,
    pub frames_captured: u64,
    /// Frames the buffer had no slot for, and frames lost between the
    /// buffer and the sink.
    pub frames_refused: u64,
    pub frames_lost: u64,
    /// The slots the buffer began with (derived by the pre-roll) and ended
    /// with, and the frames that found every slot in flight and gained one.
    pub readback_slots_start: usize,
    pub readback_slots: usize,
    pub readback_grown_at: Vec<u64>,
    /// The most slots were ever in flight at once: a count, not a reason.
    pub readback_high_water: usize,
    /// The GPU memory the buffer's slots hold at the end, and the most the
    /// caller allowed it. Not registered in the graphics budget: an observed
    /// run decides as an unobserved one.
    pub readback_bytes: u64,
    pub readback_bytes_max: u64,
    /// What capture cost the render thread in a frame: the 99th percentile
    /// and the worst.
    pub capture_us_p99: u64,
    pub capture_us_max: u64,
    /// What a frame's capture may cost, when it could be derived or was
    /// given, and the still frames it was derived from.
    pub capture_bound_us: Option<u64>,
    pub hold_frames: u64,
    /// What the depth was derived from.
    pub depth: DepthBasis,
    pub latency: RunLatency,
}

/// What a run counted, for [`judge`].
pub(crate) struct Evidence<'a> {
    pub(crate) drawn: u64,
    pub(crate) captured: u64,
    pub(crate) refused: u64,
    pub(crate) lost: u64,
    pub(crate) slots: usize,
    pub(crate) slots_start: usize,
    pub(crate) grown_at: &'a [u64],
    pub(crate) high_water: usize,
    pub(crate) bytes: u64,
    pub(crate) bytes_max: u64,
    /// Each frame's capture time on the render thread, microseconds.
    pub(crate) capture_us: &'a [u64],
    pub(crate) capture_us_max: u64,
    /// Each frame's time on the render thread, microseconds, and whether
    /// the camera had not moved since the frame before.
    pub(crate) frames: &'a [(u64, bool)],
    /// What the run was told to bound capture by.
    pub(crate) given_bound_us: Option<u64>,
    pub(crate) tape: Tape,
    pub(crate) depth: DepthBasis,
    pub(crate) latencies: &'a [u64],
}

/// The spread of the still frames' times — their 99th percentile minus
/// their median — and how many there were: capture work smaller than the
/// frame's own jitter cannot be what slowed it. `None` with fewer than two.
pub(crate) fn hold_bound(frames: &[(u64, bool)]) -> Option<(u64, u64)> {
    let mut held: Vec<u64> = frames
        .iter()
        .filter(|(_, hold)| *hold)
        .map(|(us, _)| *us)
        .collect();
    if held.len() < 2 {
        return None;
    }
    held.sort_unstable();
    let spread = quantile(&held, 0.99).saturating_sub(quantile(&held, 0.5));
    Some((spread, held.len() as u64))
}

pub(crate) fn judge(e: &Evidence<'_>) -> CaptureVerdict {
    let mut reasons = Vec::new();
    let mut unevaluated = Vec::new();
    if e.captured < e.drawn {
        reasons.push(FRAME_MISSED);
    }
    // Only the bound makes it full: a buffer that filled, grew and lost
    // nothing is a valid run.
    if e.refused > 0 {
        reasons.push(READBACK_FULL);
    }
    let held = hold_bound(e.frames);
    let bound = e.given_bound_us.or(held.map(|(bound, _)| bound));
    match bound {
        Some(bound) if e.capture_us_max > bound => reasons.push(CAPTURE_SLOWED_RENDER),
        Some(_) => {}
        None => unevaluated.push(CAPTURE_SLOWED_RENDER),
    }
    if e.tape == Tape::Unfinished {
        reasons.push(TAPE_UNFINISHED);
    }
    let mut sorted = e.latencies.to_vec();
    sorted.sort_unstable();
    let mut spent = e.capture_us.to_vec();
    spent.sort_unstable();
    CaptureVerdict {
        valid: reasons.is_empty() && unevaluated.is_empty(),
        reasons,
        unevaluated,
        frames_drawn: e.drawn,
        frames_captured: e.captured,
        frames_refused: e.refused,
        frames_lost: e.lost,
        readback_slots_start: e.slots_start,
        readback_slots: e.slots,
        readback_grown_at: e.grown_at.to_vec(),
        readback_high_water: e.high_water,
        readback_bytes: e.bytes,
        readback_bytes_max: e.bytes_max,
        capture_us_p99: quantile(&spent, 0.99),
        capture_us_max: e.capture_us_max,
        capture_bound_us: bound,
        hold_frames: held.map_or(0, |(_, n)| n),
        depth: e.depth,
        latency: RunLatency {
            p99_us: quantile(&sorted, 0.99),
            max_us: sorted.last().copied().unwrap_or(0),
        },
    }
}

impl CaptureVerdict {
    /// As the session log writes it, on `/viewer/capture`.
    pub fn to_json(&self) -> serde_json::Value {
        let mut json = serde_json::json!({
            "version": 1,
            "valid": self.valid,
            "reasons": self.reasons,
            "unevaluated": self.unevaluated,
            "frames_drawn": self.frames_drawn,
            "frames_captured": self.frames_captured,
            "frames_refused": self.frames_refused,
            "frames_lost": self.frames_lost,
            "readback_slots_start": self.readback_slots_start,
            "readback_slots": self.readback_slots,
            "readback_grown_at": self.readback_grown_at,
            "readback_high_water": self.readback_high_water,
            "readback_bytes": self.readback_bytes,
            "readback_bytes_max": self.readback_bytes_max,
            "capture_us_p99": self.capture_us_p99,
            "capture_us_max": self.capture_us_max,
            "hold_frames": self.hold_frames,
            "depth": {
                "p50_us": self.depth.p50_us,
                "p99_us": self.depth.p99_us,
                "period_s": self.depth.period_s,
                "slots": self.depth.slots,
            },
            "latency": {"p99_us": self.latency.p99_us, "max_us": self.latency.max_us},
        });
        // Absent, never null or zero, when it could not be derived.
        if let (Some(bound), Some(map)) = (self.capture_bound_us, json.as_object_mut()) {
            map.insert("capture_bound_us".to_owned(), bound.into());
        }
        json
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEPTH: DepthBasis = DepthBasis {
        p50_us: 1,
        p99_us: 2,
        period_s: 0.016,
        slots: 3,
    };

    /// A clean run: every frame captured, a slot to spare, capture inside
    /// the jitter of the still frames.
    fn clean(frames: &[(u64, bool)]) -> Evidence<'_> {
        Evidence {
            drawn: 10,
            captured: 10,
            refused: 0,
            lost: 0,
            slots: 3,
            slots_start: 2,
            grown_at: &[7],
            high_water: 2,
            bytes: 0,
            bytes_max: 100,
            capture_us: &[10, 50],
            capture_us_max: 50,
            frames,
            given_bound_us: None,
            tape: Tape::NotFlown,
            depth: DEPTH,
            latencies: &[1, 2, 3],
        }
    }

    fn still() -> Vec<(u64, bool)> {
        // Median 1000, 99th percentile 1200: a spread of 200.
        let mut f: Vec<(u64, bool)> = (0..95).map(|_| (1000, true)).collect();
        f.extend((0..5).map(|_| (1200, true)));
        f
    }

    #[test]
    fn a_clean_run_is_valid() {
        let frames = still();
        let v = judge(&clean(&frames));
        assert!(v.valid, "{v:?}");
        assert_eq!(v.capture_bound_us, Some(200));
        assert_eq!(v.hold_frames, 100);
    }

    #[test]
    fn a_frame_not_captured_is_missed() {
        let frames = still();
        let v = judge(&Evidence {
            captured: 9,
            ..clean(&frames)
        });
        assert_eq!(v.reasons, [FRAME_MISSED]);
        assert!(!v.valid);
    }

    #[test]
    fn a_buffer_that_filled_and_grew_without_a_loss_is_valid() {
        let frames = still();
        let v = judge(&Evidence {
            high_water: 3,
            ..clean(&frames)
        });
        assert!(v.valid, "{v:?}");
        assert_eq!((v.readback_slots_start, v.readback_slots), (2, 3));
        assert_eq!(v.readback_grown_at, [7]);
    }

    #[test]
    fn a_frame_refused_at_the_bound_is_full() {
        let frames = still();
        let v = judge(&Evidence {
            refused: 1,
            captured: 9,
            ..clean(&frames)
        });
        assert!(v.reasons.contains(&READBACK_FULL), "{v:?}");
    }

    #[test]
    fn capture_above_the_stills_jitter_slowed_the_render() {
        let frames = still();
        let v = judge(&Evidence {
            capture_us_max: 201,
            ..clean(&frames)
        });
        assert_eq!(v.reasons, [CAPTURE_SLOWED_RENDER]);
        let given = judge(&Evidence {
            capture_us_max: 201,
            given_bound_us: Some(300),
            ..clean(&frames)
        });
        assert!(given.valid);
    }

    #[test]
    fn a_tape_not_flown_to_its_end_is_unfinished() {
        let frames = still();
        let v = judge(&Evidence {
            tape: Tape::Unfinished,
            ..clean(&frames)
        });
        assert_eq!(v.reasons, [TAPE_UNFINISHED]);
        let over = judge(&Evidence {
            tape: Tape::Flown,
            ..clean(&frames)
        });
        assert!(over.valid);
    }

    /// With no still frame there is no bound: the reason is neither raised
    /// nor passed, the field is absent, and the run is not valid.
    #[test]
    fn without_still_frames_nothing_is_judged_and_nothing_is_valid() {
        let moving: Vec<(u64, bool)> = (0..10).map(|_| (1000, false)).collect();
        let v = judge(&Evidence {
            capture_us_max: 1_000_000,
            ..clean(&moving)
        });
        assert!(v.reasons.is_empty(), "{v:?}");
        assert_eq!(v.unevaluated, [CAPTURE_SLOWED_RENDER]);
        assert!(!v.valid);
        assert_eq!(v.capture_bound_us, None);
        assert!(v.to_json().get("capture_bound_us").is_none());
    }
}
