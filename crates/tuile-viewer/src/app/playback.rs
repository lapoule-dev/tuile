// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How a tape that is flown is paced: one pose to each frame drawn, or the
//! pose at the wall time elapsed.
//!
//! The pace belongs to whoever hands the tape over and drives the loop, not
//! to the tape and not to an environment variable. [`Pace::Frame`] is what a
//! replay always was: the next tape frame on each frame drawn, so a tape
//! made for 24 frames a second runs 2.5 times too fast on a 60 Hz screen and
//! slows when frames drop — and is exact, frame for frame, for a run that
//! needs one pose per picture. [`Pace::Wall`] shows the pose at the elapsed
//! wall time, interpolated between tape frames, so the flight lasts what the
//! tape says whatever the refresh does.
//!
//! The tape's wall frame period is the tape's own when it states one
//! ([`tuile_tape::Tape::set_pace`]); otherwise the caller gives it;
//! otherwise the tape is refused. Nothing is assumed.

use tuile_tape::{Frame, Pace as Period, Tape};

/// How a tape is flown.
///
/// Without the `control` feature (a page, a phone) nothing flies a tape through
/// the headless entry, so what only that entry reads is dead there.
#[cfg_attr(not(feature = "control"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pace {
    /// The next frame of the tape on each frame drawn.
    Frame,
    /// The pose at the wall time elapsed since the first frame drawn. The
    /// period is the tape's when it states one, else this value; with
    /// neither, the tape is refused.
    Wall(Option<Period>),
}

/// A tape flown on the wall clock: its period, when it began, and whether
/// its end has been shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Playback {
    period: Period,
    began: Option<f64>,
    /// The tape's last pose has been handed out.
    over: bool,
}

/// What the loop is to do with the camera on this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Step {
    /// Put the camera here.
    Show(Frame),
    /// The last pose was shown on an earlier frame: the flight is over.
    Ended,
}

impl Playback {
    /// A wall-clock playback of `tape`: its period, or `given`; refused with
    /// neither.
    pub(crate) fn new(tape: &Tape, given: Option<Period>) -> Result<Self, String> {
        let period = tape.pace_or(given).map_err(|e| e.to_string())?;
        Ok(Self {
            period,
            began: None,
            over: false,
        })
    }

    /// The pace for a replay a viewer opens by itself: on the wall clock if
    /// the tape states its period; else one pose a frame, as replays always
    /// were, because nobody gave a period.
    pub(crate) fn of_a_replay(tape: &Tape) -> Option<Self> {
        if tape.is_recording() {
            return None;
        }
        match Self::new(tape, None) {
            Ok(playback) => {
                tracing::info!(
                    period_s = playback.period.period_s(),
                    "replaying on the wall clock: the tape states its frame period"
                );
                Some(playback)
            }
            Err(_) => {
                tracing::info!(
                    "replaying one camera a drawn frame: the tape states no frame period"
                );
                None
            }
        }
    }

    /// Seconds since the first pose, at wall time `now`.
    fn elapsed(&self, now: f64) -> f64 {
        self.began.map_or(0.0, |began| (now - began).max(0.0))
    }

    /// The camera at wall time `now` (seconds, any origin): the first call
    /// starts the flight, and the pose is the tape's at the time elapsed.
    /// The pose that ends the tape is shown once; the call after it says
    /// the flight is over.
    pub(crate) fn step(&mut self, tape: &Tape, now: f64) -> Step {
        if self.over {
            return Step::Ended;
        }
        let began = *self.began.get_or_insert(now);
        let pose = match tape.pose_at((now - began).max(0.0), Some(self.period)) {
            Ok(pose) => pose,
            Err(_) => return Step::Ended,
        };
        self.over = pose.over;
        Step::Show(pose.frame)
    }

    /// The camera `ahead` seconds after wall time `now`, if the flight has
    /// begun or not: the known future a replay announces.
    pub(crate) fn ahead(&self, tape: &Tape, now: f64, ahead: f64) -> Option<Frame> {
        let at = self.elapsed(now) + ahead;
        tape.pose_at(at, Some(self.period)).ok().map(|p| p.frame)
    }

    /// The tape instant whose pose is shown at wall time `now`, seconds
    /// since the first pose, and the tape frame at or before it.
    pub(crate) fn pose_at(&self, now: f64) -> (f64, u64) {
        let seconds = self.elapsed(now);
        (seconds, (seconds / self.period.period_s()).floor() as u64)
    }

    /// Whether the last pose has been handed out.
    #[cfg_attr(not(feature = "control"), allow(dead_code))]
    pub(crate) fn over(&self) -> bool {
        self.over
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 25 frames of a camera that moves 1 m a frame and turns, at 24 a second.
    fn tape_at(dir: &std::path::Path, pace: Option<Period>) -> Tape {
        let file = dir.join("t.mcap");
        let mut tape = Tape::recording(&file).expect("tape");
        if let Some(pace) = pace {
            tape.set_pace(pace).expect("pace");
        }
        for k in 0..25 {
            let a = f64::from(k) * 0.05;
            tape.push(Frame {
                position: [f64::from(k), 0.0, 0.0],
                direction: [a.sin(), a.cos(), 0.0],
                up: [0.0, 0.0, 1.0],
                fovy: 1.0,
            });
        }
        tape.finish().expect("finish");
        Tape::replaying(&file).expect("replay")
    }

    fn shown(step: Step) -> Frame {
        match step {
            Step::Show(frame) => frame,
            Step::Ended => panic!("the flight ended"),
        }
    }

    /// A refresh much slower than the tape: 5 Hz against 24 frames a second.
    /// The flight still ends at the tape's duration (24 frames' worth, one
    /// second), not after 25 draws (5 s), and every pose lies on the path
    /// the tape interpolates to.
    #[test]
    fn a_slow_refresh_still_ends_at_the_tape_s_duration() {
        let dir = tempfile::tempdir().expect("dir");
        let period = Period::per_second(24).expect("period");
        let tape = tape_at(dir.path(), Some(period));
        let duration = tape.duration_s(None).expect("duration");
        assert_eq!(duration, 1.0);
        let mut playback = Playback::new(&tape, None).expect("playback");
        let (start, refresh) = (1_000.0, 0.2);
        let mut draws = 0;
        let mut last_shown_at = f64::NAN;
        for n in 0.. {
            let now = start + f64::from(n) * refresh;
            match playback.step(&tape, now) {
                Step::Ended => break,
                Step::Show(frame) => {
                    draws += 1;
                    last_shown_at = now - start;
                    // On the path: x is the frame index, and the frame index
                    // is the elapsed time over the period.
                    let want = ((now - start) / period.period_s()).min(24.0);
                    assert!(
                        (frame.position[0] - want).abs() < 1e-9,
                        "at {now}: {frame:?}"
                    );
                }
            }
            assert!(n < 100, "the flight never ended");
        }
        // 0, 0.2, ... 1.0 are shown: six draws, the last at the duration.
        assert_eq!(draws, 6);
        assert!((last_shown_at - duration).abs() < 1e-9, "{last_shown_at}");
    }

    /// A fast refresh draws many poses in between, and the tape does not
    /// end before its duration.
    #[test]
    fn a_fast_refresh_does_not_end_the_tape_early() {
        let dir = tempfile::tempdir().expect("dir");
        let tape = tape_at(dir.path(), Some(Period::per_second(24).expect("period")));
        let mut playback = Playback::new(&tape, None).expect("playback");
        for n in 0..119 {
            let now = f64::from(n) / 120.0;
            assert!(matches!(playback.step(&tape, now), Step::Show(_)), "{n}");
            assert!(!playback.over(), "{n}");
        }
    }

    /// The look-ahead is the tape's pose at the elapsed time plus the
    /// horizon.
    #[test]
    fn the_look_ahead_is_the_pose_at_the_elapsed_time_plus_the_horizon() {
        let dir = tempfile::tempdir().expect("dir");
        let tape = tape_at(dir.path(), Some(Period::per_second(24).expect("period")));
        let mut playback = Playback::new(&tape, None).expect("playback");
        let _ = shown(playback.step(&tape, 50.0));
        let ahead = playback.ahead(&tape, 50.25, 0.25).expect("a pose");
        assert!((ahead.position[0] - 12.0).abs() < 1e-9, "{ahead:?}");
        // Past the end it is the last frame.
        let beyond = playback.ahead(&tape, 50.25, 10.0).expect("a pose");
        assert_eq!(beyond.position[0], 24.0);
    }

    /// A tape with no stated period needs the caller's, and is refused with
    /// neither; a replay the viewer opens itself stays one pose a frame.
    #[test]
    fn a_tape_that_states_no_period_needs_one_to_be_given() {
        let dir = tempfile::tempdir().expect("dir");
        let tape = tape_at(dir.path(), None);
        let refused = Playback::new(&tape, None).expect_err("refused");
        assert!(refused.contains("states no frame period"), "{refused}");
        assert!(Playback::of_a_replay(&tape).is_none());
        let given = Period::per_second(10).expect("period");
        assert!(Playback::new(&tape, Some(given)).is_ok());
    }
}
