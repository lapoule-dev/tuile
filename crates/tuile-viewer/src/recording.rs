// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Opening, salvaging and closing the camera recordings.
//!
//! Two different jobs share this file because they share a file format. A
//! **tape** reproduces a session — the same gestures, flown again exactly — and
//! a **trace** explains one, because "there was a black square" is not something
//! a camera path can record and needs the picture beside it.

/// Where the trace goes, from `TUILE_TRACE`.
pub(crate) fn trace_path() -> Option<String> {
    std::env::var("TUILE_TRACE").ok().filter(|p| !p.is_empty())
}

/// Opens the trace, which records the camera and the frame together.
pub(crate) fn open_trace() -> Option<tuile_tape::Tape> {
    let path = trace_path()?;
    match tuile_tape::Tape::session(&path) {
        Ok(tape) => {
            tracing::info!(path, "tracing the camera and every frame it draws");
            Some(tape)
        }
        Err(e) => {
            tracing::error!(path, "cannot open the trace: {e}");
            None
        }
    }
}

/// The tapes a session opens at its start: the one flown, how, and the
/// one written.
#[derive(Default)]
pub(crate) struct Opened {
    /// A camera path put in place of the camera.
    pub flown: Option<tuile_tape::Tape>,
    /// On the wall clock, when it is.
    pub playback: Option<crate::app::playback::Playback>,
    /// The session recorded.
    pub written: Option<tuile_tape::Tape>,
}

/// Opens the tape to fly and the session to record, each if asked, both
/// if both are: a scripted flight recorded with its pictures.
///
/// The session is `--record`'s file, else `TUILE_RECORD`'s. The tape to fly
/// is `--replay`'s, which is on the wall clock: the tape's own frame period,
/// or `--replay-period`'s when it states none, and refused with neither; else
/// `TUILE_REPLAY`'s, which is on the wall clock when the tape states its
/// period and one pose a drawn frame when it does not, as it always was.
/// Replaying *into* the file being written is the one combination that
/// cannot mean anything, and is refused. A path that will not open is
/// reported and ignored — a viewer that refuses to start because a debugging
/// aid is missing helps nobody.
///
/// A recording is a session's (`tuile_tape::session`): beside the camera,
/// each frame's clocks, viewport, atmosphere and input.
pub(crate) fn open_tapes(settings: &RecordSettings) -> Opened {
    opened_from(
        settings,
        std::env::var("TUILE_RECORD").ok(),
        std::env::var("TUILE_REPLAY").ok(),
    )
}

/// [`open_tapes`], the two environment variables read by the caller.
fn opened_from(
    settings: &RecordSettings,
    env_record: Option<String>,
    env_replay: Option<String>,
) -> Opened {
    let record = settings
        .path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .or(env_record);
    let (replay, named) = match &settings.replay {
        Some(path) => (Some(path.to_string_lossy().into_owned()), true),
        None => (env_replay, false),
    };
    let mut opened = Opened::default();
    if let (Some(record), Some(replay)) = (&record, &replay) {
        if record == replay {
            tracing::error!(path = replay, "cannot replay into the file being recorded");
            return Opened {
                written: open_session(record),
                ..Opened::default()
            };
        }
    }
    opened.written = record.as_deref().and_then(open_session);
    let Some(path) = replay else {
        return opened;
    };
    let tape = match tuile_tape::Tape::replaying(&path) {
        Ok(tape) => tape,
        Err(e) => {
            tracing::error!(path, "cannot replay the camera path: {e}");
            return opened;
        }
    };
    let (_, frames) = tape.progress();
    tracing::info!(path, frames, "replaying a camera path");
    if named {
        match crate::app::playback::Playback::new(&tape, settings.replay_period) {
            Ok(playback) => opened.playback = Some(playback),
            Err(why) => {
                tracing::error!(path, "cannot replay the camera path: {why}");
                return opened;
            }
        }
    } else {
        opened.playback = crate::app::playback::Playback::of_a_replay(&tape);
    }
    opened.flown = Some(tape);
    opened
}

/// The session `path` names, opened for writing.
fn open_session(path: &str) -> Option<tuile_tape::Tape> {
    salvage_any_abandoned_journal(path);
    match tuile_tape::Tape::session(path) {
        Ok(tape) => {
            tracing::info!(path, "recording the camera path");
            Some(tape)
        }
        Err(e) => {
            tracing::error!(path, "cannot record the camera path: {e}");
            None
        }
    }
}

/// Turns a journal left behind by a session that died into the MCAP file it
/// was going to become, before this one overwrites it.
///
/// Recovering on the way *in* rather than offering a command to do it means a
/// crashed flight is never silently thrown away by the next run — which is the
/// only moment anyone would notice it had been.
pub(crate) fn salvage_any_abandoned_journal(path: &str) {
    let journal = format!("{path}{}", tuile_tape::JOURNAL_SUFFIX);
    if !std::path::Path::new(&journal).exists() {
        return;
    }
    let rescued = format!("{path}.recovered");
    match tuile_tape::Tape::recover(&journal, &rescued) {
        Ok(0) => {
            let _ = std::fs::remove_file(&journal);
        }
        Ok(frames) => {
            let _ = std::fs::remove_file(&journal);
            tracing::warn!(
                frames,
                path = rescued,
                "a previous session ended without closing its recording; \
                 what reached the disk was salvaged here"
            );
        }
        Err(e) => tracing::error!(journal, "cannot salvage the previous recording: {e}"),
    }
}

/// How a recording keeps the pictures the viewer drew: how often, how
/// large, and in what.
///
/// The pictures are the evidence. A replay draws the same cameras again,
/// but not the session: not the tiles resident at that moment, not the
/// streaming's timing, not the exposure's history — so a recording keeps
/// what was on the screen, read back from the GPU without stalling the
/// frame (`tuile_wgpu::ReadbackRing`) and encoded on threads of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PictureSettings {
    /// Pictures a second of wall time; 0 keeps every frame drawn
    /// (`--record-fps`).
    pub fps: f64,
    /// The picture's size over the frame's: 1, ½, ⅓, … — a frame is
    /// averaged in blocks of `1 / scale` pixels a side (`--record-scale`).
    pub scale: f64,
    /// JPEG, or PNG to keep every bit (`--record-codec`).
    pub codec: PictureCodec,
}

/// What a recorded picture is encoded as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PictureCodec {
    Jpeg { quality: u8 },
    Png,
}

impl Default for PictureSettings {
    /// Thirty pictures a second at half the frame's size, in JPEG: on a
    /// Retina display a 1440×900 picture of 2880×1800, some 150 kB.
    fn default() -> Self {
        Self {
            fps: 30.0,
            scale: 0.5,
            codec: PictureCodec::Jpeg { quality: 90 },
        }
    }
}

impl PictureSettings {
    /// What a page records: four pictures a second at a third of the frame
    /// each way, in JPEG. A page encodes on the frame's own thread — it has
    /// no other — so the pictures are few and small: a 640×360 picture of a
    /// 1920×1080 frame takes a few milliseconds and some 40 kB, and a minute
    /// of them some 10 MB in the page's memory.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) const fn for_a_page() -> Self {
        Self {
            fps: 4.0,
            scale: 1.0 / 3.0,
            codec: PictureCodec::Jpeg { quality: 80 },
        }
    }

    /// The side of the block of frame pixels a picture's pixel averages.
    pub(crate) fn step(&self) -> u32 {
        (1.0 / self.scale).round().clamp(1.0, 16.0) as u32
    }

    /// From the text of `--record-fps`, `--record-scale` and
    /// `--record-codec`, each optional.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn parse(
        fps: Option<&str>,
        scale: Option<&str>,
        codec: Option<&str>,
    ) -> Result<Self, String> {
        let mut settings = Self::default();
        if let Some(text) = fps {
            settings.fps = text
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && (0.0..=240.0).contains(v))
                .ok_or_else(|| {
                    format!("--record-fps wants pictures a second from 0 to 240, got {text:?}")
                })?;
        }
        if let Some(text) = scale {
            settings.scale = text
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0 && *v <= 1.0)
                .ok_or_else(|| {
                    format!("--record-scale wants a size over the frame's, 0 to 1, got {text:?}")
                })?;
        }
        if let Some(text) = codec {
            settings.codec = match text.to_ascii_lowercase().as_str() {
                "jpeg" | "jpg" => PictureCodec::Jpeg { quality: 90 },
                "png" => PictureCodec::Png,
                _ => return Err(format!("--record-codec is jpeg or png, got {text:?}")),
            };
        }
        Ok(settings)
    }
}

/// Where and how a session is recorded: `--record` and its pictures'
/// settings.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct RecordSettings {
    /// The file `--record` named, if it did: recorded from the start.
    pub path: Option<std::path::PathBuf>,
    /// The tape `--replay` named, if it did: flown on the wall clock, and
    /// recorded if `--record` is given too.
    pub replay: Option<std::path::PathBuf>,
    /// `--replay-period`: the wall time one frame of that tape lasts, when
    /// the tape states none.
    pub replay_period: Option<tuile_tape::Pace>,
    pub pictures: PictureSettings,
}

/// Whether frames are copied off the surface: asked of the surface when it
/// is configured, so it is set before a recording's first frame.
static CAPTURING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn set_capturing(on: bool) {
    CAPTURING.store(on, std::sync::atomic::Ordering::Release);
}

pub(crate) fn capturing() -> bool {
    CAPTURING.load(std::sync::atomic::Ordering::Acquire)
}

/// Where a recording started from the key or the menu goes: the
/// directory `TUILE_RECORD_DIR` names, else `tuile-recordings` in the home
/// directory, a file named for the instant it began.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn new_recording_path() -> std::path::PathBuf {
    let dir = std::env::var_os("TUILE_RECORD_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join("tuile-recordings"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dir);
    let stamp =
        tuile_atmosphere::clock::format_rfc3339(crate::app::wall_seconds()).replace(':', "-");
    dir.join(format!("tuile-session-{stamp}.mcap"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_settings_read_their_three_flags() {
        assert_eq!(
            PictureSettings::parse(None, None, None),
            Ok(PictureSettings::default())
        );
        let s = PictureSettings::parse(Some("0"), Some("1"), Some("png")).expect("reads");
        assert_eq!((s.fps, s.step(), s.codec), (0.0, 1, PictureCodec::Png));
        assert_eq!(
            PictureSettings::parse(None, Some("0.25"), None).map(|s| s.step()),
            Ok(4)
        );
        for (fps, scale, codec) in [
            (Some("-1"), None, None),
            (Some("x"), None, None),
            (None, Some("0"), None),
            (None, Some("2"), None),
            (None, None, Some("h264")),
        ] {
            assert!(
                PictureSettings::parse(fps, scale, codec).is_err(),
                "{fps:?} {scale:?} {codec:?}"
            );
        }
    }
}

#[cfg(test)]
mod opened_tests {
    use super::*;
    use tuile_tape::{Frame, Pace, Tape};

    /// A tape of 10 frames, stating `pace` if it is given one.
    fn tape(dir: &std::path::Path, name: &str, pace: Option<Pace>) -> std::path::PathBuf {
        let file = dir.join(name);
        let mut tape = Tape::recording(&file).expect("tape");
        if let Some(pace) = pace {
            tape.set_pace(pace).expect("pace");
        }
        for k in 0..10 {
            tape.push(Frame {
                position: [f64::from(k), 0.0, 0.0],
                direction: [0.0, 1.0, 0.0],
                up: [0.0, 0.0, 1.0],
                fovy: 1.0,
            });
        }
        tape.finish().expect("finish");
        file
    }

    fn settings(
        record: Option<&std::path::Path>,
        replay: Option<&std::path::Path>,
    ) -> RecordSettings {
        RecordSettings {
            path: record.map(std::path::Path::to_path_buf),
            replay: replay.map(std::path::Path::to_path_buf),
            ..RecordSettings::default()
        }
    }

    /// A tape named to fly and a session to record are both opened: the
    /// scripted flight is recorded, the recording does not replace the replay.
    #[test]
    fn a_tape_to_fly_and_a_session_to_record_are_both_opened() {
        let dir = tempfile::tempdir().expect("dir");
        let flown = tape(
            dir.path(),
            "flight.mcap",
            Some(Pace::per_second(24).expect("pace")),
        );
        let session = dir.path().join("session.mcap");
        let opened = opened_from(&settings(Some(&session), Some(&flown)), None, None);
        assert!(
            opened.flown.as_ref().is_some_and(|t| !t.is_recording()),
            "no tape to fly"
        );
        assert!(opened.playback.is_some(), "not on the wall clock");
        assert!(
            opened.written.as_ref().is_some_and(Tape::is_recording),
            "no session"
        );
    }

    /// The environment names them the same way, and a tape that states no
    /// period is flown one pose a frame, as it always was.
    #[test]
    fn the_environment_flies_and_records_too() {
        let dir = tempfile::tempdir().expect("dir");
        let flown = tape(dir.path(), "old.mcap", None);
        let session = dir.path().join("session.mcap");
        let opened = opened_from(
            &RecordSettings::default(),
            Some(session.to_string_lossy().into_owned()),
            Some(flown.to_string_lossy().into_owned()),
        );
        assert!(opened.flown.is_some() && opened.written.is_some());
        assert!(
            opened.playback.is_none(),
            "a tape without a period is one pose a frame"
        );
    }

    /// `--replay` is on the wall clock: a tape that states no period is
    /// refused unless `--replay-period` gives one.
    #[test]
    fn a_named_tape_without_a_period_needs_one_to_be_given() {
        let dir = tempfile::tempdir().expect("dir");
        let flown = tape(dir.path(), "old.mcap", None);
        let session = dir.path().join("session.mcap");
        let refused = opened_from(&settings(Some(&session), Some(&flown)), None, None);
        assert!(refused.flown.is_none(), "flown without a period");
        assert!(refused.written.is_some(), "the session is still recorded");
        let given = RecordSettings {
            replay_period: Pace::per_second(24).ok(),
            ..settings(None, Some(&flown))
        };
        let opened = opened_from(&given, None, None);
        assert!(opened.flown.is_some() && opened.playback.is_some());
    }

    /// Replaying into the file being written is refused.
    #[test]
    fn a_tape_is_not_replayed_into_itself() {
        let dir = tempfile::tempdir().expect("dir");
        let file = tape(
            dir.path(),
            "same.mcap",
            Some(Pace::per_second(24).expect("pace")),
        );
        let opened = opened_from(&settings(Some(&file), Some(&file)), None, None);
        assert!(opened.flown.is_none());
    }
}
