// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tape's stated frame period, and playing it on the wall clock.

use tuile_tape::{messages, Frame, Pace, Tape, TapeError};

fn frames(n: u32) -> Vec<Frame> {
    (0..n)
        .map(|k| {
            let a = f64::from(k) * 0.02;
            Frame {
                position: [1.0e6 + f64::from(k), 2.0e6, 3.0e6],
                direction: [a.sin(), a.cos(), 0.0],
                up: [0.0, 0.0, 1.0],
                fovy: 0.9,
            }
        })
        .collect()
}

fn write(path: &std::path::Path, frames: &[Frame], pace: Option<Pace>) {
    let mut tape = Tape::recording(path).expect("tape");
    if let Some(pace) = pace {
        tape.set_pace(pace).expect("pace");
    }
    for f in frames {
        tape.push(*f);
    }
    tape.finish().expect("finish");
}

fn read(path: &std::path::Path) -> Tape {
    Tape::replaying(path).expect("replay")
}

/// A tape states its period exactly, and reads it back.
#[test]
fn a_tape_states_its_frame_period() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("t.mcap");
    let pace = Pace::new(1001, 24000).expect("pace");
    write(&file, &frames(10), Some(pace));
    let tape = read(&file);
    assert_eq!(tape.pace(), Some(pace));
    assert_eq!(tape.duration_s(None).expect("duration"), pace.time_of(9));
}

/// A tape that states none is played only at a period the caller gives;
/// one that states a period uses it, whatever the caller says; with neither,
/// it is refused.
#[test]
fn nothing_is_guessed_when_a_tape_states_no_period() {
    let dir = tempfile::tempdir().expect("dir");
    let (silent, stated) = (dir.path().join("a.mcap"), dir.path().join("b.mcap"));
    write(&silent, &frames(10), None);
    write(
        &stated,
        &frames(10),
        Some(Pace::per_second(10).expect("pace")),
    );
    let (silent, stated) = (read(&silent), read(&stated));

    assert_eq!(silent.pace(), None);
    assert!(matches!(silent.pose_at(0.05, None), Err(TapeError::NoPace)));
    assert!(matches!(silent.duration_s(None), Err(TapeError::NoPace)));
    let given = Pace::per_second(20).expect("pace");
    assert_eq!(
        silent.duration_s(Some(given)).expect("duration"),
        9.0 / 20.0
    );

    let other = Pace::per_second(1).expect("pace");
    assert_eq!(stated.duration_s(Some(other)).expect("duration"), 0.9);
    assert!(stated.pose_at(0.0, None).is_ok());
}

/// The pose at a frame's time is the frame, bit for bit, read back from a
/// file; the tape is over at its duration and not before.
#[test]
fn the_pose_at_a_frame_s_time_is_the_frame_read_back() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("t.mcap");
    let pace = Pace::new(1, 24).expect("pace");
    let written = frames(50);
    write(&file, &written, Some(pace));
    let tape = read(&file);
    for (k, f) in written.iter().enumerate() {
        let pose = tape.pose_at(pace.time_of(k as u64), None).expect("pose");
        assert!(pose.frame == *f, "frame {k}");
        assert_eq!(pose.over, k == 49, "frame {k}");
    }
    let half = tape
        .pose_at(pace.time_of(3) + pace.period_s() / 2.0, None)
        .expect("pose");
    assert!(!half.over);
    assert!((half.frame.position[0] - (written[3].position[0] + 0.5)).abs() < 1e-6);
}

/// What the readers see of a tape that states its period is what they see of
/// one that does not: the same frames, the same messages.
#[test]
fn the_existing_readers_do_not_see_the_period() {
    let dir = tempfile::tempdir().expect("dir");
    let (plain, paced) = (dir.path().join("a.mcap"), dir.path().join("b.mcap"));
    let f = frames(300);
    // Repeated frames too: a run of holds.
    let mut with_holds = f.clone();
    with_holds.extend(std::iter::repeat_n(f[299], 40));
    write(&plain, &with_holds, None);
    write(
        &paced,
        &with_holds,
        Some(Pace::per_second(24).expect("pace")),
    );

    assert!(messages(&plain).expect("messages") == messages(&paced).expect("messages"));
    let (mut a, mut b) = (read(&plain), read(&paced));
    assert_eq!(a.progress(), b.progress());
    while let Some(x) = a.next_frame() {
        assert!(Some(x) == b.next_frame());
    }
    assert!(b.next_frame().is_none());
    assert_eq!(Tape::replaying(&plain).expect("replay").pace(), None);
}

/// A tape that states no period is the same bytes it has always been.
#[test]
fn a_tape_that_states_no_period_is_unchanged() {
    let dir = tempfile::tempdir().expect("dir");
    let (a, b) = (dir.path().join("a.mcap"), dir.path().join("b.mcap"));
    write(&a, &frames(100), None);
    write(&b, &frames(100), None);
    let (a, b) = (
        std::fs::read(a).expect("read"),
        std::fs::read(b).expect("read"),
    );
    assert!(a == b);
    assert!(
        !a.windows(10).any(|w| w == b"tuile.pace"),
        "a tape without a period carries no pace record"
    );
}
