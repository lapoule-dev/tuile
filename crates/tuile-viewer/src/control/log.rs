// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The session log, and the sources it writes down.
//!
//! One MCAP file a run, on a tape's timeline (`tuile-tape`): the camera on
//! `/camera`, each step's state on `/state`, every [`Observer`] on its own
//! topic and, as [`Pictures`] says, the eyes' pictures. What it is for is a
//! run that went wrong: the frames that broke an obligation, the numbers
//! around them, and the camera path to fly again (`TUILE_REPLAY`, or
//! `Headless::fly`) until the fault is found.

use std::path::{Path, PathBuf};

use tuile_core::budget::stats::LEVELS;
use tuile_core::budget::{PerClass, BLOCKED, BLOCKED_LABELS};

use super::State;
use crate::app::App;

/// A source of readings, one per step: a topic in the session log beside
/// `/state`, and a key in every [`State::observed`].
///
/// What the run reads of itself — the engine's published numbers, the
/// pictures — is in the state already; an observer is for what something
/// else knows. The budget's observer is one: when the budget drives the
/// frame, it is added here and nothing about the harness changes.
pub trait Observer {
    /// Where its readings go: an MCAP topic, `/budget` say.
    fn topic(&self) -> &str;

    /// One step's reading, given what the run read of the step.
    fn observe(&mut self, state: &State) -> serde_json::Value;
}

/// Which of the eyes' pictures a session log keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pictures {
    /// None: the camera and the numbers only.
    Never,
    /// The frames that broke what every frame is held to
    /// ([`State::wrong`]): the ones a red run is opened to look at.
    WhenWrong,
    /// Every frame drawn.
    Always,
}

/// The schema `/state` is declared with.
const STATE_SCHEMA: &str = "tuile.HeadlessState";
const STATE_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "description": "one step of a headless run: see tuile_viewer::control::State",
  "properties": {
    "frame":    {"type": "integer"},
    "seconds":  {"type": "number"},
    "took":     {"type": "number"},
    "drew":     {"type": "boolean"},
    "view":     {"type": "object"},
    "size":     {"type": "array", "items": {"type": "integer"}},
    "scale":    {"type": "number"},
    "eyes":     {"type": "array", "items": {"type": "object"}},
    "metrics":  {"type": "object", "description": "tuile_core::metrics::Snapshot since the run began"},
    "observed": {"type": "object"}
  },
  "required": ["frame", "seconds", "drew", "view", "metrics"]
}"#;

/// What the loop and the capture cost a frame, and which pose of the tape
/// it drew.
const PACE_TOPIC: &str = "/viewer/pace";
const PACE_SCHEMA: &str = "tuile.ViewerPace";
const PACE_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "description": "one drawn frame's pace: the pose of the flown tape it drew and what it cost the render thread",
  "properties": {
    "version":            {"type": "integer", "const": 1},
    "frame":              {"type": "integer", "description": "the frame's index among the frames drawn, from 0: the sample of the film"},
    "step":               {"type": "integer", "description": "the step of the loop it was drawn on: the log's frame index; a step draws no frame, one or two"},
    "drawn":              {"type": "integer", "description": "frames drawn so far, this one counted"},
    "pace":               {"type": "string", "enum": ["wall", "frame"], "description": "left out while no tape is flown"},
    "tape_s":             {"type": "number", "description": "seconds since the tape's first pose: the instant whose pose was drawn; left out when the tape states no period and is flown a pose a frame"},
    "tape_frame":         {"type": "integer", "description": "the tape frame at or before it"},
    "frame_us":           {"type": "integer", "description": "the render thread's microseconds for the step"},
    "capture_us":         {"type": "integer", "description": "the render thread's microseconds spent on capture; streaming runs only"},
    "captured":           {"type": "boolean", "description": "a slot was free for the frame; streaming runs only"},
    "readback_in_flight": {"type": "integer", "description": "slots in flight after the frame's copy; streaming runs only"}
  },
  "required": ["version", "frame", "step", "drawn", "frame_us"]
}"#;

/// An observer's topic is declared with this: its documents are its own.
const OBSERVED_SCHEMA: &str = "tuile.Observed";
const OBSERVED_JSON_SCHEMA: &str = r#"{"type": "object"}"#;

/// Where a log's messages go: the tape, written where the step runs, or —
/// when the run asked for the budget's topics — a writer thread that owns the
/// tape, so that the render thread hands over and goes on.
enum Out {
    Direct(Box<tuile_tape::Tape>),
    Threaded(super::topics::Threaded),
}

impl Out {
    fn camera(&mut self, frame: tuile_tape::Frame) {
        match self {
            Out::Direct(tape) => tape.push(frame),
            Out::Threaded(t) => t.camera(frame),
        }
    }

    fn json(&mut self, topic: &str, schema: &'static str, json_schema: &'static str, json: String) {
        match self {
            Out::Direct(tape) => tape.push_json(topic, schema, json_schema, &json),
            Out::Threaded(t) => t.json(topic, schema, json_schema, json),
        }
    }

    /// What the frame whose camera was pushed last was drawn under.
    fn context(&mut self, context: tuile_tape::session::FrameContext) {
        match self {
            Out::Direct(tape) => tape.push_context(&context),
            Out::Threaded(t) => t.context(context),
        }
    }

    /// Another tape's carried messages, as they were.
    fn carried(&mut self, carried: &[tuile_tape::Carried]) {
        match self {
            Out::Direct(tape) => tape.push_carried(carried),
            Out::Threaded(t) => t.carried(carried),
        }
    }

    /// What that frame's uploads did.
    fn uploads(&mut self, uploads: tuile_tape::session::UploadFrame) {
        match self {
            Out::Direct(tape) => tape.push_uploads(&uploads),
            Out::Threaded(t) => t.uploads(uploads),
        }
    }

    fn image(&mut self, topic: Option<&str>, pixels: &[u8], size: (u32, u32)) {
        match self {
            Out::Direct(tape) => match topic {
                Some(topic) => tape.push_image_on(topic, pixels, size.0, size.1),
                None => tape.push_image(pixels, size.0, size.1),
            },
            Out::Threaded(t) => t.image(topic, pixels, size),
        }
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Out::Direct(tape) => (*tape).finish().map(|_| ()).map_err(|e| e.to_string()),
            Out::Threaded(t) => t.finish(),
        }
    }
}

/// A run being written down.
pub(super) struct SessionLog {
    out: Out,
    path: PathBuf,
    pictures: Pictures,
    eyes: usize,
}

impl SessionLog {
    pub(super) fn open(path: &Path, pictures: Pictures, eyes: usize) -> Result<Self, String> {
        let tape = tuile_tape::Tape::recording(path).map_err(|e| e.to_string())?;
        Ok(Self {
            out: Out::Direct(Box::new(tape)),
            path: path.to_path_buf(),
            pictures,
            eyes,
        })
    }

    /// A log whose tape sits on a writer thread, and the instruments that
    /// feed the budget's topics into it ([`super::topics`]).
    pub(super) fn open_with_topics(
        path: &Path,
        pictures: Pictures,
        eyes: usize,
        options: &super::topics::TopicsOptions,
    ) -> Result<(Self, crate::native::launch::Instruments), String> {
        let tape = tuile_tape::Tape::recording(path).map_err(|e| e.to_string())?;
        let writer =
            super::topics::Threaded::start(tape, options.queue, std::time::Duration::ZERO)?;
        let instruments = super::topics::instruments(&writer.line());
        Ok((
            Self {
                out: Out::Threaded(writer),
                path: path.to_path_buf(),
                pictures,
                eyes,
            },
            instruments,
        ))
    }

    /// What handing the topics over cost, when this log has any.
    pub(super) fn handover(&self) -> Option<super::topics::Handover> {
        match &self.out {
            Out::Direct(_) => None,
            Out::Threaded(t) => Some(t.shared().handover()),
        }
    }

    /// One step: its camera, its state, what each observer read, and the
    /// pictures it keeps.
    pub(super) fn write(
        &mut self,
        state: &State,
        app: &mut App,
        capture: &[crate::app::capture::FrameReport],
    ) {
        self.out
            .camera(crate::app::offscreen::frame_of(&app.camera()));
        self.out.json(
            "/state",
            STATE_SCHEMA,
            STATE_JSON_SCHEMA,
            state.to_json().to_string(),
        );
        for (topic, reading) in &state.observed {
            self.out.json(
                topic,
                OBSERVED_SCHEMA,
                OBSERVED_JSON_SCHEMA,
                reading.to_string(),
            );
        }
        self.write_the_frame(state, app, capture);
        let keep = match self.pictures {
            Pictures::Never => false,
            Pictures::WhenWrong => state.wrong(),
            Pictures::Always => state.drew,
        };
        if !keep {
            return;
        }
        for eye in 0..self.eyes {
            let Some((pixels, size)) = app.eye_pixels(eye) else {
                continue;
            };
            if self.eyes == 1 {
                // Where a trace keeps its frames: `tuile-scan-black` reads
                // this log as it reads one.
                self.out.image(None, pixels, size);
            } else {
                self.out
                    .image(Some(&format!("/eye/{eye}/frame")), pixels, size);
            }
        }
    }

    /// What a drawn frame was drawn under (`/viewer/frame`), what its uploads
    /// did (`/viewer/uploads`), and what the loop and the capture cost it
    /// (`/viewer/pace`): the messages a window's recording keeps of every
    /// frame, in the headless log too.
    fn write_the_frame(
        &mut self,
        state: &State,
        app: &App,
        capture: &[crate::app::capture::FrameReport],
    ) {
        if state.drew {
            if let Some((context, uploads)) = app.frame_record() {
                self.out.context(context);
                self.out.uploads(uploads);
            }
        }
        // One message for each frame drawn: a streaming run's reports say
        // which, a synchronous one's step drew one if it says it did.
        let drawn = app.frames_presented();
        let mut messages: Vec<(u64, Option<crate::app::capture::FrameReport>)> =
            capture.iter().map(|r| (r.frame, Some(*r))).collect();
        if messages.is_empty() && state.drew {
            messages.push((drawn.saturating_sub(1), None));
        }
        for (frame, report) in messages {
            let mut pace = serde_json::json!({
                "version": 1,
                // The frame's index among the frames drawn, from 0.
                "frame": frame,
                // The step of the loop it was drawn on: the log's own index.
                "step": state.frame.saturating_sub(1),
                "drawn": frame + 1,
                "frame_us": (state.took * 1e6) as u64,
            });
            let Some(map) = pace.as_object_mut() else {
                continue;
            };
            if let Some(pose) = app.pose() {
                map.insert(
                    "pace".to_owned(),
                    if pose.wall { "wall" } else { "frame" }.into(),
                );
                if let Some(tape_s) = pose.tape_s {
                    map.insert("tape_s".to_owned(), tape_s.into());
                }
                map.insert("tape_frame".to_owned(), pose.tape_frame.into());
            }
            if let Some(report) = report {
                map.insert("capture_us".to_owned(), report.capture_us.into());
                map.insert("captured".to_owned(), report.captured.into());
                map.insert("readback_in_flight".to_owned(), report.in_flight.into());
            }
            self.out
                .json(PACE_TOPIC, PACE_SCHEMA, PACE_JSON_SCHEMA, pace.to_string());
        }
    }

    /// A flown tape's carried messages (the flight as composed), written
    /// as they were, on the step the tape began to be flown.
    pub(super) fn carry(&mut self, carried: &[tuile_tape::Carried]) {
        self.out.carried(carried);
    }

    /// A streaming run's verdict, the last message of the log.
    pub(super) fn write_verdict(&mut self, verdict: &super::CaptureVerdict) {
        self.out.json(
            "/viewer/capture",
            "tuile.ViewerCapture",
            r#"{"type": "object", "description": "the verdict of a streaming run: see tuile_viewer::control::CaptureVerdict"}"#,
            verdict.to_json().to_string(),
        );
    }

    /// Closes the file; says where it is.
    pub(super) fn finish(self) -> Result<PathBuf, String> {
        self.out.finish()?;
        Ok(self.path)
    }
}

/// The budget's signals, step by step, on `/budget/step`: what it holds by
/// class, its targets and hard limits, its loads (in flight, local, started,
/// completed, cancelled by reason, failed), its evictions by class and
/// reason, what it drew by role, the ground lost and bare, its relaxation,
/// the platform's signals it heard, whether the view converged, and what
/// is asked for ahead of the view with every class's levels. Read
/// from the session's published signals (`tuile_core::metrics::budget`),
/// which every run has: a red run is opened with the budget's account of it
/// beside the pictures.
pub struct BudgetTopics;

impl Observer for BudgetTopics {
    fn topic(&self) -> &str {
        "/budget/step"
    }

    fn observe(&mut self, _state: &State) -> serde_json::Value {
        let Some(s) = tuile_core::metrics::budget() else {
            return serde_json::Value::Null;
        };
        let mut step = serde_json::json!({
            "bytes": s.bytes.0,
            "decoded_bytes": s.decoded_bytes,
            "target_bytes": s.target_bytes.0,
            "hard_limit_bytes": s.hard_limit_bytes.0,
            "in_flight": s.in_flight.0,
            "local_reads": s.local_reads,
            "starts_total": s.starts_total.0,
            "completions_total": s.completions_total,
            "cancels_total": {"exchanged": s.cancels_total[0], "timeout": s.cancels_total[1], "preempted": s.cancels_total[2]},
            "failures_total": s.failures_total.0,
            "stale_results_total": s.stale_results_total,
            "evictions_total": s.evictions_total.0,
            "releases_total": s.releases_total.0,
            "drawn_tiles": {"exact": s.drawn_tiles[0], "held": s.drawn_tiles[1], "fallback": s.drawn_tiles[2]},
            "lost_tiles": s.lost_tiles,
            "bare_items": s.bare_items,
            "underdraped_tiles": s.underdraped_tiles,
            "imagery_over_terrain": s.imagery_over_terrain,
            "floor_in": s.floor_in,
            "sse_scale_milli": s.sse_scale_milli,
            "pressure_level": s.pressure_level,
            "thermal_level": s.thermal_level,
            "uploads_total": s.uploads_total.0,
            "upload_bytes_total": s.upload_bytes_total.0,
            "deadline_deferrals_total": s.deadline_deferrals_total,
            "thrash_total": s.thrash_total,
            "rereads_total": s.rereads_total,
            "swap_gaps_total": s.swap_gaps_total,
            "converged": s.converged,
            "decide_steps": s.decide_micros.count,
            "decide_micros_sum": s.decide_micros.sum,
            "decide_peak_micros": s.decide_peak_micros,
        });
        // Ground under its need: how many tiles, by how many levels, and
        // for how long once the views are still.
        let under = serde_json::json!({
            "under_need_tiles": {"mesh": s.under_need_tiles[0], "imagery": s.under_need_tiles[1]},
            "over_need_tiles": {"mesh": s.over_need_tiles[0], "imagery": s.over_need_tiles[1]},
            "deficit_levels": {"mesh": s.deficit_levels[0], "imagery": s.deficit_levels[1]},
            "under_need_still_micros": s.under_need_still_micros,
            "fallback_depth_max": s.fallback_depth_max,
        });
        // Why a tile under its need waits (`tuile_budget::blocked`): the
        // tiles and the age of the oldest, every class and level together.
        // Then the loads ranked and in flight, and the waits ended, by kind
        // and duration.
        let waiting = serde_json::json!({
            "blocked_tiles": by_reason(&s.levels.blocked, u32::saturating_add),
            "blocked_oldest_millis": by_reason(&s.levels.blocked_oldest_ms, u32::max),
            "queued": need_and_preload(&s.levels.queued),
            "flying": need_and_preload(&s.levels.in_flight),
            "waits_millis": {
                "first": s.waits.millis[0],
                "reload_5s": s.waits.millis[1],
                "reload_30s": s.waits.millis[2],
            },
            "reload_reasons": s.waits.reload_reasons,
            "local_waits_total": s.local_waits_total,
            "unconverged_micros": s.unconverged_micros,
            "request_heap_entries": s.request_heap_entries,
            "tracked_resources": s.tracked_resources,
        });
        // The budget against its limits, beyond the bytes held; then what a
        // step costs, and the work spent for nothing.
        let cost = serde_json::json!({
            "protected_bytes": s.protected_bytes.0,
            "overflow_bytes": s.overflow_bytes.0,
            "over_target_micros_total": s.over_target_micros_total.0,
            "transient_bytes": s.transient_bytes.0,
            "decide_work": s.decide_work,
            "decide_work_total": s.decide_work_total,
            "wasted_starts_total": s.wasted_starts_total.0,
            "duplicates_in_flight": s.duplicates_in_flight,
            "upload_plan_bytes": s.upload_plan_bytes,
            "frame_upload_micros_sum": s.frame_upload_micros.sum,
            "flaps_total": {"terrain": s.flaps_total[0], "imagery": s.flaps_total[1]},
            "released_total": s.released_total,
        });
        // What a preload queue is made of: the tiles asked for beyond the
        // present view, by who asks (the runtime's own count), and every
        // class's copies, queue and events by level — a floor of reachable
        // ground spreads over the levels, a refresh sits at the view's.
        let m = tuile_core::metrics::metrics();
        let ahead = serde_json::json!({
            "asked_ahead": {
                "predicted": m.ahead_tiles.get(),
                "reachable": m.reachable_tiles.get(),
                "room": m.reach_room_tiles.get(),
                "gap_milli": m.reach_gap_milli.get(),
                "within_reach": m.within_reach_tiles.get(),
            },
            "levels": {
                "gpu_tiles": s.levels.gpu_tiles.0,
                "drawn": s.levels.drawn.0,
                "queued": s.levels.queued.0,
                "in_flight": s.levels.in_flight.0,
                "events_total": s.level_events_total.0,
                "evictions_total": s.evictions_by_level_total.0,
            },
        });
        for part in [under, waiting, cost, ahead] {
            if let (Some(step), serde_json::Value::Object(part)) = (step.as_object_mut(), part) {
                step.extend(part);
            }
        }
        step
    }
}

/// A per-reason breakdown of every class and level, folded into one number a
/// reason: `{reason: n}`, in [`BLOCKED_LABELS`]' words.
fn by_reason(
    levels: &PerClass<[[u32; BLOCKED]; LEVELS]>,
    fold: fn(u32, u32) -> u32,
) -> serde_json::Value {
    let mut row = [0u32; BLOCKED];
    for class in &levels.0 {
        for level in class {
            for (total, n) in row.iter_mut().zip(level) {
                *total = fold(*total, *n);
            }
        }
    }
    BLOCKED_LABELS
        .iter()
        .zip(row)
        .map(|(label, n)| ((*label).to_owned(), serde_json::Value::from(n)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Loads by class, every level together: `[need, preload]` a class.
fn need_and_preload(levels: &PerClass<[[u32; 2]; LEVELS]>) -> serde_json::Value {
    let rows: Vec<[u32; 2]> = levels
        .0
        .iter()
        .map(|class| {
            class.iter().fold([0u32; 2], |sum, level| {
                [
                    sum[0].saturating_add(level[0]),
                    sum[1].saturating_add(level[1]),
                ]
            })
        })
        .collect();
    serde_json::json!(rows)
}
