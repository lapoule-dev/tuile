// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Driving a camera path: recording one, or flying one that was recorded.
//!
//! It is the *camera* that is recorded and replayed, not the view state, so the
//! render, the traversal and the log line all come from one set of numbers and
//! a replay has nowhere to diverge from what it is reproducing.
//!
//! A recording is a session's (`tuile_tape::session`): beside each frame's
//! camera, the wall and scene clocks it was drawn at, the viewport, the
//! atmosphere's state and the input that came before it — what a flicker or
//! a star that goes out is correlated with. A replay of one
//! ([`Replayed`]) puts back the camera *and* the two clocks, so the frame is
//! lit as it was, whatever the wall says now.

use super::playback::Step;
use super::App;
use glam::DVec3;
use tuile_camera::GlobeCamera;
use tuile_tape::session::{FrameContext, SkyState, UploadFrame};
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};

/// One recorded frame, put back: its camera, the wall instant it was drawn
/// at and its scene clock there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Replayed {
    pub(crate) camera: tuile_tape::Frame,
    pub(crate) wall: f64,
    pub(crate) instant: f64,
    pub(crate) rate: f64,
}

/// The two camera recordings a session can have open.
///
/// Separate fields because they are different jobs that happen to share a file
/// format — see the module documentation.
#[derive(Default)]
pub(super) struct Recording {
    /// The tape being flown: a camera path put in place of the camera.
    pub(super) tape: Option<tuile_tape::Tape>,
    /// The session being recorded: the camera drawn with each frame, beside
    /// its clocks, its input and its pictures. Apart from [`Self::tape`], so
    /// that a flown tape can be recorded as a session.
    pub(super) session: Option<tuile_tape::Tape>,
    /// How the tape is flown when it is on the wall clock ([`Pace::Wall`]);
    /// none is one pose a drawn frame ([`Pace::Frame`]).
    pub(super) playback: Option<super::playback::Playback>,
    pub(super) trace: Option<tuile_tape::Tape>,
    /// Set when a replay reaches the end of its tape, so the session can wind
    /// up on its own. A reproduction that needs a human to close the window is
    /// one nobody runs twice.
    pub(super) finished: bool,
    /// The input events since the last frame recorded, in a few words each.
    pub(super) inputs: Vec<String>,
    /// The wall instant the frame being drawn reads: the wall's own, or a
    /// replayed frame's.
    pub(super) wall: f64,
    /// A recorded frame held in place of the camera and the clocks.
    pub(super) replay: Option<Replayed>,
    /// `--record` and how its pictures are kept.
    pub(super) settings: crate::recording::RecordSettings,
    /// The pictures of the recording being written.
    pub(super) pictures: Option<super::pictures::Pictures>,
    /// When the recording began: the wall instant and the frames counted.
    pub(super) began: Option<(f64, u64)>,
    /// The pose of the tape the last frame drew, when a tape is flown.
    pub(super) pose: Option<Pose>,
}

/// Which pose of a flown tape a frame drew.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pose {
    /// On the wall clock, rather than one pose a drawn frame.
    pub(crate) wall: bool,
    /// Seconds since the tape's first pose: on the wall clock, the instant
    /// whose pose was drawn; one pose a frame, the tape's own instant of
    /// that frame when it states a period, else none.
    pub(crate) tape_s: Option<f64>,
    /// The tape frame at or before it.
    pub(crate) tape_frame: u64,
}

impl App {
    /// Writes what the recording still holds and closes the file.
    ///
    /// An MCAP file without its footer is one most readers refuse, so this cannot
    /// be left to a `Drop` that has nowhere to report a failure — a truncated
    /// path would look exactly like a short one.
    pub fn close_the_tape(&mut self) {
        self.finish_the_pictures();
        // The trace first: it is the artefact someone is waiting to open, and a
        // failure closing the tape must not take it down with it.
        if let Some(trace) = self.recording.trace.take() {
            match trace.finish() {
                Ok(frames) => tracing::info!(frames, "trace written"),
                Err(e) => tracing::error!("the trace was not closed: {e}"),
            }
        }
        // A tape flown has nothing to write; saying "written" there would be a
        // claim about the disk that is simply untrue.
        self.recording.tape = None;
        self.recording.playback = None;
        let Some(tape) = self.recording.session.take() else {
            return;
        };
        // A page's recording lives in memory and goes to the page: it has
        // no disk to leave it on.
        if tape.is_in_memory() {
            let bound = self.recording.settings.memory_bound();
            hand_over(tape, crate::recording::Closed::Asked, bound);
            return;
        }
        match tape.finish() {
            Ok(0) => {}
            Ok(frames) => tracing::info!(frames, "camera path written"),
            Err(e) => tracing::error!("the camera path was not written: {e}"),
        }
    }

    /// The bound the page states for its recordings in memory, bytes: held
    /// to the ceiling its heap allows, and said so when it is.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn bound_the_recording(&mut self, stated: u64) {
        self.recording.settings.memory_stated = Some(stated);
        let bound = self.recording.settings.memory_bound();
        if let Some(bound) = bound.filter(|bound| *bound < stated) {
            tracing::warn!(stated, bound, "the recording's bound is held to the heap's");
            self.say(&format!(
                "a recording holds {} MiB at most here, not {}",
                bound >> 20,
                stated >> 20
            ));
        }
    }

    /// Puts a few words onto the recording, on the frame being drawn: what
    /// the host or the viewer did. Nothing without a recording.
    pub(super) fn note_on_the_tape(&mut self, text: &str) {
        let wall = self.recording.wall;
        if let Some(tape) = self.recording.session.as_mut() {
            tape.push_note(wall, text);
        }
    }
}

impl Recording {
    /// Puts the picture's progress — what the status line says once a
    /// second — onto the recording, on the frame being drawn: what the
    /// viewer had drawn and was still waiting for when a picture was taken.
    pub(super) fn record_the_progress(&mut self, p: &crate::desktop::Progress<'_>) {
        let Some(tape) = self.session.as_mut() else {
            return;
        };
        let json = format!(
            r#"{{"version":1,"wall":{},"tiles":{},"bare":{},"loading":{},"in_flight":{},"coverage":"{}","sharpness":"{}","converged":{},"mib":{},"scale_milli":{},"held_mib":{},"target_mib":{}}}"#,
            self.wall,
            p.tiles,
            p.bare,
            p.loading,
            p.in_flight,
            p.coverage,
            p.sharpness,
            p.converged.map_or("null".to_owned(), |c| c.to_string()),
            p.mib,
            p.scale_milli,
            p.held_mib,
            p.target_mib,
        );
        tape.push_json(PROGRESS_TOPIC, PROGRESS_SCHEMA, PROGRESS_JSON_SCHEMA, &json);
    }
}

impl App {
    /// Records this frame's camera, or replaces it with the recorded one.
    ///
    /// Driving the *camera* rather than the view state means the render, the
    /// traversal and the log line all come from one set of numbers — there is
    /// nowhere for a replay to diverge from what it is reproducing.
    pub(super) fn run_the_tape(&mut self) {
        if let Some(replayed) = self.recording.replay {
            let camera = &mut self.controller.camera;
            camera.position = DVec3::from_array(replayed.camera.position);
            camera.direction = DVec3::from_array(replayed.camera.direction);
            camera.up = DVec3::from_array(replayed.camera.up);
            camera.fovy = replayed.camera.fovy;
            // Set at the frame's own wall instant, the scene clock reads
            // back exactly the instant recorded: `at(wall)` is
            // `instant + 0 · rate`.
            self.atmosphere.clock.set(replayed.instant, replayed.wall);
            self.atmosphere.clock.set_rate(replayed.rate, replayed.wall);
            return;
        }
        self.recording
            .drive(&mut self.controller.camera, super::wall_seconds());
    }
}

impl Recording {
    /// Flies the tape being flown, if there is one, and writes the camera
    /// the frame is drawn with into the session being recorded, if there is
    /// one: both at once, a scripted flight recorded as a session. The
    /// camera written is the one flown to, never the one the gestures made.
    pub(super) fn drive(&mut self, camera: &mut GlobeCamera, now: f64) {
        self.fly(camera, now);
        if let Some(session) = self.session.as_mut() {
            session.push(tuile_tape::Frame {
                position: camera.position.to_array(),
                direction: camera.direction.to_array(),
                up: camera.up.to_array(),
                fovy: camera.fovy,
            });
        }
    }

    /// Puts the camera of the tape being flown on `camera`, at wall time
    /// `now`, and says so when the tape is over.
    fn fly(&mut self, camera: &mut GlobeCamera, now: f64) {
        let Some(tape) = self.tape.as_mut() else {
            self.pose = None;
            return;
        };
        let mut put = |frame: tuile_tape::Frame| {
            camera.position = DVec3::from_array(frame.position);
            camera.direction = DVec3::from_array(frame.direction);
            camera.up = DVec3::from_array(frame.up);
            camera.fovy = frame.fovy;
        };
        let frame = match self.playback.as_mut() {
            Some(playback) => match playback.step(tape, now) {
                Step::Show(frame) => {
                    let (tape_s, tape_frame) = playback.pose_at(now);
                    self.pose = Some(Pose {
                        wall: true,
                        tape_s: Some(tape_s),
                        tape_frame,
                    });
                    Some(frame)
                }
                Step::Ended => None,
            },
            None => {
                let frame = tape.next_frame();
                if frame.is_some() {
                    let tape_frame = tape.progress().0.saturating_sub(1) as u64;
                    self.pose = Some(Pose {
                        wall: false,
                        tape_s: tape.pace().map(|p| tape_frame as f64 * p.period_s()),
                        tape_frame,
                    });
                }
                frame
            }
        };
        match frame {
            Some(frame) => put(frame),
            // Winding up on its own is what makes a tape usable in a script: a
            // reproduction that needs someone to close a window is one nobody
            // runs twice. (On the wall clock, the last pose was drawn on the
            // frame before this one.)
            None if !self.finished => {
                self.finished = true;
                let (_, frames) = tape.progress();
                tracing::info!(frames, "camera path flown to the end");
            }
            None => {}
        }
    }
}

impl App {
    /// The wall instant this frame is drawn at: a replayed frame's, or the
    /// wall's own. Read once a frame, so the light, the sky and the
    /// recording agree on it.
    pub(super) fn frame_wall(&mut self) -> f64 {
        let wall = self
            .recording
            .replay
            .map_or_else(super::wall_seconds, |r| r.wall);
        self.recording.wall = wall;
        wall
    }

    /// Notes an input event for the recording, if one is being written.
    pub(super) fn note_the_input(&mut self, event: &WindowEvent) {
        if self.recording.session.is_none() {
            return;
        }
        if let Some(said) = described(event) {
            self.recording.inputs.push(said);
        }
    }

    /// Writes what the frame just drawn was drawn under, beside the camera
    /// [`Self::run_the_tape`] pushed for it.
    pub(super) fn record_the_session_frame(&mut self) {
        let Some((context, uploads)) = self.frame_record() else {
            return;
        };
        let sky = self
            .active
            .as_ref()
            .and_then(|active| sky_state(&active.renderer));
        let Some(tape) = self.recording.session.as_mut() else {
            return;
        };
        tape.push_context(&context);
        if let Some(sky) = sky {
            tape.push_sky(&sky);
        }
        tape.push_input(&self.recording.inputs);
        self.recording.inputs.clear();
        tape.push_uploads(&uploads);
        // What the GPU has finished, to the encoders; what they have
        // finished, to the tape.
        if let (Some(pictures), Some(active)) =
            (self.recording.pictures.as_mut(), self.active.as_ref())
        {
            pictures.pump(&active.gpu, tape, false);
        }
        self.close_the_session_at_its_bound();
    }

    /// Closes a recording made in memory once it holds its bound
    /// (`crate::recording::RecordSettings::memory_bound`), and hands it to
    /// the page with that reason: whole, every frame up to there in it. It
    /// holds a frame's records and the pictures still in flight past the
    /// bound at most, and the chunk being filled. The trace and a tape
    /// flown go on.
    fn close_the_session_at_its_bound(&mut self) {
        let Some(bound) = self.recording.settings.memory_bound() else {
            return;
        };
        let full = self
            .recording
            .session
            .as_ref()
            .and_then(tuile_tape::Tape::held_bytes)
            .is_some_and(|held| held >= bound);
        if !full {
            return;
        }
        self.finish_the_pictures();
        if let Some(tape) = self.recording.session.take() {
            hand_over(tape, crate::recording::Closed::Bound, Some(bound));
        }
        self.say(&format!(
            "recording closed at its bound of {} MiB",
            bound >> 20
        ));
    }

    /// What the frame just drawn was drawn under, and what its uploads did:
    /// the two messages a session keeps of every frame, for a window's
    /// recording and for a headless run's log alike.
    pub(crate) fn frame_record(&self) -> Option<(FrameContext, UploadFrame)> {
        let active = self.active.as_ref()?;
        let instant = self.instant;
        let wall = self.recording.wall;
        let context = FrameContext {
            wall,
            instant,
            rate: self.atmosphere.clock.rate(),
            offset: instant - wall,
            viewport: [active.size.0, active.size.1],
            scale: active.scale,
            render_origin: self.controller.camera.position.to_array(),
        };
        // What the frame's uploads did, by lane: the bytes and the encodes.
        let u = active.pump.last_uploads();
        let uploads = UploadFrame {
            deadline_bytes: u.deadline_bytes,
            uploaded: u.uploaded,
            uploaded_bytes: u.uploaded_bytes,
            deferred: u.deferred,
            deferred_encode: u.deferred_encode,
            encoded_tiles: u.encoded_tiles,
            encode_blocks: u.encode_blocks,
            encode_gpu_us: u.encode_gpu_micros,
            upload_wall_us: u.upload_wall_micros,
        };
        Some((context, uploads))
    }
}

/// Closes a recording made in memory and hands its bytes on, saying why it
/// was closed and the bound it had.
fn hand_over(tape: tuile_tape::Tape, why: crate::recording::Closed, bound: Option<u64>) {
    match tape.finish_in_memory() {
        Ok((frames, bytes)) => {
            tracing::info!(
                frames,
                bytes = bytes.len(),
                why = why.word(),
                "recording closed, handed on"
            );
            crate::desktop::recording_finished(frames, bytes, why, bound);
        }
        Err(e) => tracing::error!("the recording was not closed: {e}"),
    }
}

/// Where the picture's progress goes, once a second: the counts the status
/// line prints, so a picture of the recording can be read against what the
/// viewer had drawn and was still waiting for.
pub(crate) const PROGRESS_TOPIC: &str = "/viewer/progress";
const PROGRESS_SCHEMA: &str = "tuile.ViewerProgress";
const PROGRESS_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "description": "the picture's progress, as the status line says it once a second",
  "properties": {
    "version":     {"type": "integer", "const": 1},
    "wall":        {"type": "number", "description": "Unix seconds"},
    "tiles":       {"type": "integer", "description": "tiles drawn"},
    "bare":        {"type": "integer", "description": "wanted tiles drawn bare"},
    "loading":     {"type": "integer", "description": "loads requested and not landed"},
    "in_flight":   {"type": "integer", "description": "of them, in flight"},
    "coverage":    {"type": "string"},
    "sharpness":   {"type": "string"},
    "converged":   {"type": ["boolean", "null"], "description": "whether the budget has converged"},
    "mib":         {"type": "number", "description": "what the GPU holds for the ground, MiB"},
    "scale_milli": {"type": "integer", "description": "the budget's LOD relaxation, thousandths; 1000 is none"},
    "held_mib":    {"type": "number"},
    "target_mib":  {"type": "number"}
  },
  "required": ["version", "wall", "tiles", "bare", "loading", "in_flight", "coverage", "sharpness"]
}"#;

/// What the atmosphere lit the last frame with, as the renderer has it:
/// `None` without an atmosphere.
///
/// The exposure itself is not one of the renderer's published numbers: its
/// lights are pre-exposed, so an exposure that steps is read here as a step
/// in the illuminance and the ambient.
pub(crate) fn sky_state(renderer: &tuile_wgpu::TileRenderer) -> Option<SkyState> {
    let u = renderer.sky_uniform()?;
    let (light_updates, view_updates) = renderer.sky_updates();
    let rgb = |v: [f32; 4]| [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])];
    Some(SkyState {
        exposure: None,
        white_balance: rgb(u.grade),
        ambient: rgb(u.ambient),
        harmonic: [rgb(u.sh_x), rgb(u.sh_y), rgb(u.sh_z)],
        illuminance: rgb(u.illuminance),
        to_sun: rgb(u.sun),
        // The Moon's w is its strength: 0 when there is none to draw.
        to_moon: (u.moon[3] > 0.0).then(|| rgb(u.moon)),
        light_updates,
        view_updates,
        stars_drawn: None,
    })
}

/// An input event in a few words, or `None` for one that says nothing
/// about what the person did (a redraw, a focus change).
fn described(event: &WindowEvent) -> Option<String> {
    let pressed = |state: &ElementState| match state {
        ElementState::Pressed => "pressed",
        ElementState::Released => "released",
    };
    Some(match event {
        WindowEvent::KeyboardInput { event, .. } => {
            format!("key {:?} {}", event.logical_key, pressed(&event.state))
        }
        WindowEvent::MouseInput { state, button, .. } => {
            format!("button {button:?} {}", pressed(state))
        }
        WindowEvent::CursorMoved { position, .. } => {
            format!("cursor {:.1} {:.1}", position.x, position.y)
        }
        WindowEvent::MouseWheel { delta, .. } => match delta {
            MouseScrollDelta::LineDelta(x, y) => format!("wheel lines {x} {y}"),
            MouseScrollDelta::PixelDelta(p) => format!("wheel pixels {:.1} {:.1}", p.x, p.y),
        },
        WindowEvent::PinchGesture { delta, .. } => format!("pinch {delta}"),
        WindowEvent::RotationGesture { delta, .. } => format!("rotate {delta}"),
        WindowEvent::Touch(touch) => format!(
            "touch {} {:?} {:.1} {:.1}",
            touch.id, touch.phase, touch.location.x, touch.location.y
        ),
        WindowEvent::Resized(size) => format!("resized {} {}", size.width, size.height),
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => format!("scale {scale_factor}"),
        _ => return None,
    })
}

impl App {
    /// Whether the session is being recorded.
    pub(super) fn is_recording(&self) -> bool {
        self.recording.session.is_some()
    }

    /// Starts recording the session, or closes the recording: the key `O`
    /// and View > Record Session.
    pub(super) fn record(&mut self, on: bool) {
        if on == self.is_recording() {
            return;
        }
        if !on {
            let frames = self
                .recording
                .session
                .as_ref()
                .map_or(0, tuile_tape::Tape::frames);
            self.close_the_tape();
            self.say(&format!("recording closed: {frames} frames"));
            return;
        }
        // A page has no file: its recording is made in memory and handed
        // to the page when it closes (`crate::desktop::recording_finished`).
        #[cfg(target_arch = "wasm32")]
        let opened = tuile_tape::Tape::in_memory()
            .map(|tape| (tape, "recording the session".to_owned()))
            .map_err(|e| format!("cannot record the session: {e}"));
        // The file `--record` named, the first time; a new one after.
        #[cfg(not(target_arch = "wasm32"))]
        let opened = {
            let path = self
                .recording
                .settings
                .path
                .take()
                .unwrap_or_else(crate::recording::new_recording_path);
            crate::recording::salvage_any_abandoned_journal(&path.to_string_lossy());
            tuile_tape::Tape::recording(&path)
                .map(|tape| (tape, format!("recording to {}", path.display())))
                .map_err(|e| format!("cannot record to {}: {e}", path.display()))
        };
        match opened {
            Ok((tape, said)) => {
                self.recording.session = Some(tape);
                self.start_the_pictures();
                self.say(&said);
            }
            Err(said) => self.say(&said),
        }
    }

    /// Starts keeping the pictures of the recording just opened, and asks
    /// the surface for frames that can be copied.
    pub(super) fn start_the_pictures(&mut self) {
        if !self.is_recording() {
            return;
        }
        self.recording.began = Some((super::wall_seconds(), self.stats.frames));
        self.recording.pictures = Some(super::pictures::Pictures::new(
            self.recording.settings.pictures,
        ));
        if !crate::recording::capturing() {
            crate::recording::set_capturing(true);
            if let Some(active) = self.active.as_mut() {
                super::setup::configure_surface(active);
            }
        }
    }

    /// Waits for the pictures still in flight, writes them, and says what
    /// recording them cost.
    fn finish_the_pictures(&mut self) {
        if let Some(mut pictures) = self.recording.pictures.take() {
            if let (Some(active), Some(tape)) =
                (self.active.as_ref(), self.recording.session.as_mut())
            {
                pictures.pump(&active.gpu, tape, true);
            }
            let (wall, frames) = self.recording.began.unwrap_or((super::wall_seconds(), 0));
            pictures.report(
                self.stats.frames.saturating_sub(frames),
                super::wall_seconds() - wall,
            );
        }
        self.recording.began = None;
    }

    /// Whether the frame about to be drawn is due a picture, and the index
    /// on the tape it is to carry: the frame whose camera was pushed last.
    pub(super) fn picture_due(&mut self) -> Option<u64> {
        let index = self.recording.session.as_ref()?.frames().checked_sub(1)?;
        let wall = self.recording.wall;
        let pictures = self.recording.pictures.as_mut()?;
        pictures.due(wall).then_some(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_tape::{Frame, Pace, Tape};

    /// A tape of 25 frames at 24 a second: the camera is `k` metres east at
    /// frame `k`.
    fn flown(dir: &std::path::Path) -> Tape {
        let file = dir.join("flight.mcap");
        let mut tape = Tape::recording(&file).expect("tape");
        tape.set_pace(Pace::per_second(24).expect("pace"))
            .expect("pace");
        for k in 0..25 {
            tape.push(Frame {
                position: [f64::from(k), 0.0, 0.0],
                direction: [0.0, 1.0, 0.0],
                up: [0.0, 0.0, 1.0],
                fovy: 1.0,
            });
        }
        tape.finish().expect("finish");
        Tape::replaying(&file).expect("replay")
    }

    fn camera() -> GlobeCamera {
        GlobeCamera {
            position: DVec3::new(-1.0, 7.0, 7.0),
            direction: DVec3::X,
            up: DVec3::Z,
            fovy: 0.5,
        }
    }

    /// A tape flown on the wall clock is recorded as a session: the camera
    /// written is the one the tape put in place, frame for frame as drawn —
    /// here five draws a second against a tape of 24 — not the gestures'.
    #[test]
    fn a_flown_tape_is_recorded_as_a_session() {
        let dir = tempfile::tempdir().expect("dir");
        let tape = flown(dir.path());
        let session = dir.path().join("session.mcap");
        let mut recording = Recording {
            playback: Some(super::super::playback::Playback::new(&tape, None).expect("playback")),
            tape: Some(tape),
            session: Some(Tape::recording(&session).expect("session")),
            ..Recording::default()
        };
        let mut camera = camera();
        let mut at = Vec::new();
        for n in 0..8 {
            let now = 100.0 + f64::from(n) * 0.2;
            recording.drive(&mut camera, now);
            at.push((now - 100.0, camera.position.x));
            if recording.finished {
                break;
            }
        }
        // Six poses, 0.0 to 1.0 s, then the end is noticed on the next draw.
        assert_eq!(at.len(), 7, "{at:?}");
        assert!(recording.finished);
        recording
            .session
            .take()
            .expect("session")
            .finish()
            .expect("finish");
        let mut written = Tape::replaying(&session).expect("session replays");
        // Six cameras written, one for each pose shown, none for the draw
        // that found the tape over... which left the camera where it was and
        // was still written once: seven.
        assert_eq!(written.progress().1, 7);
        for (k, (t, x)) in at.iter().enumerate() {
            let frame = written.next_frame().expect("a frame");
            assert!((frame.position[0] - x).abs() < 1e-12, "frame {k}");
            if k < 6 {
                let want = (t * 24.0).min(24.0);
                assert!((x - want).abs() < 1e-9, "{x} against {want} at {t}");
            }
        }
        // The tape flown was left alone: the camera is where it ended.
        assert_eq!(camera.position.x, 24.0);
    }
}
