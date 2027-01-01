// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the control API's headless viewer asks of the application, and reads
//! from it, beyond what a window's loop does.
//!
//! Small on purpose. Everything the headless viewer *does* goes through the
//! application's own entries — a turn of the loop ([`App::turn`]), a frame
//! ([`App::render`]), a finger, a wheel, a resize, a lifecycle step, a
//! steering command on the queue every other command arrives on — so what is
//! here is only the handful of things a window gets from winit instead: when
//! to draw, where to say things, and the pictures it drew.

use tuile_camera::GlobeCamera;

use super::playback::{Pace, Playback};
use super::App;

/// What a streaming capture counted over a run.
pub(crate) struct CaptureEnd {
    pub(crate) tally: super::capture::Tally,
    pub(crate) slots: usize,
    pub(crate) slots_start: usize,
    pub(crate) grown_at: Vec<u64>,
    pub(crate) bytes: u64,
    pub(crate) bytes_max: u64,
    pub(crate) latencies: Vec<u64>,
}

impl App {
    /// Draws the frame a turn asked for, if it asked for one. Says whether a
    /// frame reached the eyes and was on screen.
    ///
    /// A desktop's window is held shut until the globe has a floor, and is
    /// still drawn into once before that — the first frame asked for, which
    /// is what sends the server its first camera. That frame is drawn here
    /// too, as it is there, and is not one anybody saw.
    pub(crate) fn render_if_asked(&mut self) -> bool {
        let asked = self
            .active
            .as_ref()
            .is_some_and(|active| match &active.screen {
                super::screen::Screen::Offscreen(offscreen) => offscreen.take_redraw(),
                super::screen::Screen::Window(_) => false,
            });
        if !asked {
            return false;
        }
        let shown = !self.warmup.holding;
        let before = self.presented;
        self.render();
        shown && self.presented > before
    }

    /// Where a message for the person goes: a headless run has nobody to
    /// dismiss an alert, and a modal one would hold its thread for ever.
    /// Hands every frame's budget record to `watch`, from the pump this
    /// application makes: call it before `start_offscreen`.
    pub(crate) fn watch_frames(
        &mut self,
        watch: Box<dyn tuile_core::budget::BudgetObserver + Send>,
    ) {
        self.frame_watch = Some(watch);
    }

    pub(crate) fn speak_through(&mut self, speaker: fn(&str, &str) -> bool) {
        self.speaker = speaker;
    }

    /// Tilts the view by `radians` about the eye (+ tilts up), as a right-drag does: through the controller, eased.
    pub(crate) fn tilt_by(&mut self, radians: f64) {
        self.flight = None;
        let vp = self.viewport();
        self.controller.tilt(radians, vp);
    }

    /// Turns the heading by `radians` about the eye.
    pub(crate) fn turn_by(&mut self, radians: f64) {
        self.flight = None;
        let vp = self.viewport();
        self.controller.rotate_heading(radians, vp);
    }

    /// Moves the ground under the centre by `share` of the view (x right,
    /// y down), as a drag from the centre does.
    pub(crate) fn pan_by(&mut self, share: (f64, f64)) {
        self.flight = None;
        let vp = self.viewport();
        let centre = (vp.0 * 0.5, vp.1 * 0.5);
        let to = (centre.0 + share.0 * vp.0, centre.1 + share.1 * vp.1);
        self.controller.drag(centre, to, vp);
    }

    /// The adapter the frames are drawn by.
    pub(crate) fn adapter_info(&self) -> Option<&wgpu::AdapterInfo> {
        self.active.as_ref()?.gpu.adapter_info()
    }

    /// The camera as drawn.
    pub(crate) fn camera(&self) -> GlobeCamera {
        self.controller.camera
    }

    /// Each eye's camera, as the last frame drew it.
    pub(crate) fn eye_cameras(&self) -> Vec<GlobeCamera> {
        self.eyes()
    }

    /// The frame's size in device pixels, and how many of them a point is.
    pub(crate) fn screen_size(&self) -> Option<((u32, u32), f64)> {
        self.active
            .as_ref()
            .map(|active| (active.size, active.scale))
    }

    /// The picture eye `eye` last drew: tightly packed RGBA8, sRGB, and its
    /// size.
    pub(crate) fn eye_pixels(&self, eye: usize) -> Option<(&[u8], (u32, u32))> {
        let active = self.active.as_ref()?;
        let super::screen::Screen::Offscreen(offscreen) = &active.screen else {
            return None;
        };
        let pixels = offscreen.eyes.get(eye)?.pixels.as_deref()?;
        Some((pixels, offscreen.size()))
    }

    /// What the last frame's readback waited for: the GPU, then the worker.
    pub(crate) fn eye_waits(&self) -> (std::time::Duration, std::time::Duration) {
        let waits = self
            .active
            .as_ref()
            .and_then(|active| match &active.screen {
                super::screen::Screen::Offscreen(offscreen) => Some(offscreen.waits()),
                super::screen::Screen::Window(_) => None,
            });
        waits.map_or((Default::default(), Default::default()), |w| {
            (w.gpu, w.worker)
        })
    }

    /// Where the last frame's render time went.
    pub(crate) fn render_split(&self) -> super::RenderSplit {
        self.render_split
    }

    /// Frames that reached the screen since the session began.
    pub(crate) fn frames_presented(&self) -> u64 {
        self.presented
    }

    /// Why the session ended, once it has.
    pub(crate) fn ending(&self) -> Option<&'static str> {
        self.ended_by
    }

    /// Flies `tape` at `pace`: one camera a drawn frame ([`Pace::Frame`]),
    /// or the camera at the wall time elapsed ([`Pace::Wall`]), through the
    /// path a replay takes. Refused, and the tape not flown, when the pace
    /// is the wall's and the tape states no period and none is given.
    pub(crate) fn fly(&mut self, tape: tuile_tape::Tape, pace: Pace) -> Result<(), String> {
        let playback = match pace {
            Pace::Frame => None,
            Pace::Wall(given) => Some(Playback::new(&tape, given)?),
        };
        self.recording.tape = Some(tape);
        self.recording.playback = playback;
        self.recording.finished = false;
        Ok(())
    }

    /// From now on eye 0 is read back into `sink`, without waiting for it,
    /// in a buffer of the depth the pre-roll derived.
    pub(crate) fn start_capture(
        &mut self,
        basis: &super::capture::DepthBasis,
        bytes_max: u64,
        sink: Box<dyn super::capture::FrameSink>,
    ) -> Result<(), String> {
        let active = self
            .active
            .as_mut()
            .ok_or("the application has no screen")?;
        let super::screen::Screen::Offscreen(offscreen) = &mut active.screen else {
            return Err("only an offscreen screen is captured".to_owned());
        };
        offscreen.start_streaming(&active.gpu, basis, bytes_max, sink)
    }

    /// From now on eye 0 is read back into `sink` without waiting, up to
    /// `depth` frames in flight at any size the frame comes to.
    pub(crate) fn start_pipeline(
        &mut self,
        depth: usize,
        sink: Box<dyn super::capture::FrameSink>,
    ) -> Result<(), String> {
        let active = self
            .active
            .as_mut()
            .ok_or("the application has no screen")?;
        let super::screen::Screen::Offscreen(offscreen) = &mut active.screen else {
            return Err("only an offscreen screen is captured".to_owned());
        };
        offscreen.start_pipeline(&active.gpu, depth, sink)
    }

    /// Brings to the sink the frames the GPU has finished, without waiting.
    /// The frame that draws does it itself; this is for a turn that draws
    /// none, with a frame still on its way.
    pub(crate) fn poll_capture(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if let super::screen::Screen::Offscreen(offscreen) = &mut active.screen {
            if let Some(capture) = offscreen.capture() {
                capture.poll(&active.gpu);
            }
        }
    }

    /// How long until the frame still on its way is likely in the sink, as
    /// the last one measured: `None` with none on its way.
    pub(crate) fn readback_due(&mut self) -> Option<std::time::Duration> {
        let active = self.active.as_mut()?;
        let super::screen::Screen::Offscreen(offscreen) = &mut active.screen else {
            return None;
        };
        let capture = offscreen.capture()?;
        capture
            .in_flight()
            .then(|| capture.last_latency().unwrap_or_default())
    }

    /// What each frame drawn since the last call cost its capture.
    pub(crate) fn capture_reports(&mut self) -> Vec<super::capture::FrameReport> {
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        let super::screen::Screen::Offscreen(offscreen) = &mut active.screen else {
            return Vec::new();
        };
        offscreen
            .capture()
            .map_or_else(Vec::new, super::capture::Capture::take_reports)
    }

    /// Waits for every frame in flight and closes the capture's worker, then
    /// says what it counted: the end of a run.
    pub(crate) fn finish_capture(&mut self) -> Option<CaptureEnd> {
        let active = self.active.as_mut()?;
        let super::screen::Screen::Offscreen(offscreen) = &mut active.screen else {
            return None;
        };
        let capture = offscreen.capture()?;
        capture.finish(&active.gpu);
        Some(CaptureEnd {
            tally: capture.tally(),
            slots: capture.slots(),
            slots_start: capture.slots_start(),
            grown_at: capture.grown_at().to_vec(),
            bytes: capture.bytes(),
            bytes_max: capture.bytes_max(),
            latencies: capture.latencies().to_vec(),
        })
    }

    /// The pose of the flown tape the last frame drew.
    pub(crate) fn pose(&self) -> Option<super::tape::Pose> {
        self.recording.pose
    }

    /// Whether a tape is being flown and has frames left.
    pub(crate) fn flying(&self) -> bool {
        self.recording
            .tape
            .as_ref()
            .is_some_and(|tape| !tape.is_recording() && !self.flown(tape))
    }

    /// Whether the tape's last camera has been shown.
    fn flown(&self, tape: &tuile_tape::Tape) -> bool {
        match &self.recording.playback {
            Some(playback) => playback.over(),
            None => tape.progress().0 >= tape.progress().1,
        }
    }

    /// Ends a flown tape where it left the camera, rather than ending the
    /// session: a replay from the command line winds the session up at its
    /// end, a headless run goes on from where the path stopped.
    pub(crate) fn land(&mut self) {
        let flown = self
            .recording
            .tape
            .as_ref()
            .is_some_and(|tape| !tape.is_recording() && self.flown(tape));
        if flown {
            self.recording.tape = None;
            self.recording.playback = None;
            // The gesture target joins the camera, or the easing would pull
            // the eye back to where the path began.
            let camera = self.controller.camera;
            crate::steer::jump(&mut self.controller, camera);
        }
    }

    /// Holds a recorded frame in place of the camera and the clocks, from
    /// the next frame drawn on; `None` lets go.
    pub(crate) fn hold(&mut self, replayed: Option<super::Replayed>) {
        self.recording.replay = replayed;
    }

    /// Draws a frame now, whether or not the loop asked for one. Says
    /// whether it reached the eyes.
    pub(crate) fn draw_now(&mut self) -> bool {
        let before = self.presented;
        self.render_as(true);
        self.presented > before
    }

    /// What the atmosphere lit the last frame with.
    pub(crate) fn sky(&self) -> Option<tuile_tape::session::SkyState> {
        self.active
            .as_ref()
            .and_then(|active| super::tape::sky_state(&active.renderer))
    }

    /// The instant the last frame was lit for, and the wall it was drawn at.
    pub(crate) fn lit(&self) -> (f64, f64) {
        (self.instant, self.recording.wall)
    }
}
