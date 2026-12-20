// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The headless viewer's screen: one texture per eye, read back after every
//! frame through the readback buffer ([`super::capture`]) and scanned for
//! bare ground.
//!
//! Drawn into exactly as a window's surface is — the same targets, the same
//! pass, the same resolve ([`tuile_wgpu::draw_to_texture`]) — and then copied
//! back, so a test looks at the picture the frame made rather than at what the
//! bookkeeping says it made. What each eye's scan finds is published where
//! every other number the engine counts is: `eye_ground_pixels` and
//! `eye_black_pixels` in `tuile_core::metrics`.

use std::cell::Cell;

use tuile_camera::GlobeCamera;
use tuile_tape::scan::Bare;
use tuile_wgpu::{GpuContext, ReadbackRing};

use super::capture::{Capture, DepthBasis};

/// The format an eye is drawn in: the renderer's own sRGB target.
pub(crate) const FORMAT: wgpu::TextureFormat = tuile_wgpu::TEXTURE_FORMAT;

/// One eye's picture.
pub(crate) struct Eye {
    texture: wgpu::Texture,
    /// The last frame read back: tightly packed RGBA8, sRGB.
    pub(crate) pixels: Option<Vec<u8>>,
    /// What the scan of it found.
    pub(crate) bare: Bare,
}

/// The textures a headless frame is drawn into.
pub(crate) struct Offscreen {
    pub(crate) eyes: Vec<Eye>,
    /// Each eye's way back from the GPU. Kept when the eyes are made again
    /// (a resize, a surface given back): what is in flight is not lost.
    captures: Vec<Capture>,
    size: (u32, u32),
    count: usize,
    released: bool,
    /// The frames the streaming capture may have in flight, when the session
    /// states it: the buffer's bytes follow the frame's size.
    depth: Option<usize>,
    /// A frame asked for and not drawn yet: what a window's
    /// `request_redraw` is, with the loop being whoever steps the session.
    redraw: Cell<bool>,
}

impl Offscreen {
    pub(crate) fn new(gpu: &GpuContext, size: (u32, u32), eyes: usize) -> Self {
        let size = (size.0.max(1), size.1.max(1));
        let count = eyes.max(1);
        Self {
            eyes: (0..count).map(|_| eye(gpu, size)).collect(),
            captures: (0..count).map(|_| Capture::synchronous()).collect(),
            size,
            count,
            released: false,
            depth: None,
            redraw: Cell::new(true),
        }
    }

    pub(crate) fn request_redraw(&self) {
        self.redraw.set(true);
    }

    /// Whether a frame was asked for since the last call.
    pub(crate) fn take_redraw(&self) -> bool {
        self.redraw.replace(false)
    }

    pub(crate) fn is_released(&self) -> bool {
        self.released
    }

    pub(crate) fn resize(&mut self, gpu: &GpuContext, size: (u32, u32)) {
        let size = (size.0.max(1), size.1.max(1));
        if size != self.size || self.eyes.is_empty() {
            self.size = size;
            if !self.released {
                self.eyes = (0..self.count).map(|_| eye(gpu, size)).collect();
            }
            // What is in flight keeps its own size and its own slot; the
            // buffer may hold as many frames of the new size as before.
            if let Some(depth) = self.depth {
                for capture in self.captures.iter_mut().filter(|c| c.is_streaming()) {
                    capture.rebound(depth as u64 * ReadbackRing::slot_bytes(size));
                }
            }
        }
    }

    /// Streams eye 0 into `sink`, up to `depth` frames in flight whatever the
    /// frame's size.
    pub(crate) fn start_pipeline(
        &mut self,
        gpu: &GpuContext,
        depth: usize,
        sink: Box<dyn super::capture::FrameSink>,
    ) -> Result<(), String> {
        let depth = depth.max(1);
        let basis = DepthBasis {
            p50_us: 0,
            p99_us: 0,
            period_s: 0.0,
            slots: 1,
        };
        let bytes_max = depth as u64 * ReadbackRing::slot_bytes(self.size);
        self.start_streaming(gpu, &basis, bytes_max, sink)?;
        self.depth = Some(depth);
        Ok(())
    }

    /// Lets go of every eye's texture, as a phone lets go of its surface.
    pub(crate) fn release(&mut self) {
        self.eyes.clear();
        self.released = true;
    }

    pub(crate) fn restore(&mut self, gpu: &GpuContext, size: (u32, u32)) {
        self.released = false;
        self.size = (size.0.max(1), size.1.max(1));
        self.eyes = (0..self.count).map(|_| eye(gpu, self.size)).collect();
    }

    /// Draws `paint` into every eye, each with its own view set first.
    pub(crate) fn draw(
        &mut self,
        gpu: &GpuContext,
        targets: &tuile_wgpu::FrameTargets,
        views: &[tuile_wgpu::ViewUniform],
        set_view: impl Fn(&tuile_wgpu::ViewUniform),
        clear: wgpu::Color,
        // The frame's pass and what follows it, together: one frame is drawn
        // in two, and splitting them into two arguments only to count them
        // separately is not a clearer signature.
        draw: (
            impl Fn(&mut wgpu::RenderPass<'_>),
            impl Fn(&mut wgpu::RenderPass<'_>),
            Option<impl Fn(&mut wgpu::CommandEncoder, &tuile_wgpu::FramePass<'_>)>,
        ),
    ) {
        let (paint, over, after) = draw;
        self.begin_frame();
        for (eye, view) in self.eyes.iter_mut().zip(views) {
            // Written before the eye's submit, so the eye's pass reads it:
            // a queue write lands at the start of the next submission.
            set_view(view);
            tuile_wgpu::draw_to_texture(
                tuile_wgpu::FrameOnTexture {
                    gpu,
                    texture: &eye.texture,
                    targets,
                    clear,
                    capture: None,
                },
                &paint,
                Some(&over),
                after.as_ref(),
            );
        }
    }

    /// Reads every eye back through the readback buffer and scans it against
    /// the camera that drew it — the picture's rectangle of it, whose shape
    /// the camera was drawn for: the bars around it (a held aspect, the
    /// credits bar) are not the camera's.
    ///
    /// Synchronous, an eye's [`Eye::pixels`] and [`Eye::bare`] are this
    /// frame's, and the step waits for them: a script is there to look at
    /// its pictures. Streaming, nothing waits: the picture goes to the sink,
    /// and the scans that have finished — of earlier frames — are published.
    pub(crate) fn read(
        &mut self,
        gpu: &GpuContext,
        cameras: &[GlobeCamera],
        picture: crate::frame_host::Letterbox,
    ) {
        let m = tuile_core::metrics::metrics();
        let size = self.size;
        for (index, (eye, camera)) in self.eyes.iter_mut().zip(cameras).enumerate() {
            let Some(capture) = self.captures.get_mut(index) else {
                continue;
            };
            capture.capture(gpu, &eye.texture, size, frame_of(camera), picture);
            if capture.is_streaming() {
                for bare in capture.take_scans() {
                    eye.bare = bare;
                    m.eye_ground_pixels.set(index, bare.ground);
                    m.eye_black_pixels.set(index, bare.black);
                }
                continue;
            }
            let done = capture.take_done();
            eye.bare = done.as_ref().map_or(Bare::default(), |d| d.bare);
            eye.pixels = done.and_then(|d| d.pixels);
            m.eye_ground_pixels.set(index, eye.bare.ground);
            m.eye_black_pixels.set(index, eye.bare.black);
        }
    }

    /// From now on eye 0 streams into `sink`, in a buffer of the derived
    /// depth. One eye only.
    pub(crate) fn start_streaming(
        &mut self,
        gpu: &GpuContext,
        basis: &DepthBasis,
        bytes_max: u64,
        sink: Box<dyn super::capture::FrameSink>,
    ) -> Result<(), String> {
        if self.count != 1 {
            return Err("a capture takes one eye".to_owned());
        }
        let mut capture = Capture::streaming(self.size, basis.slots, bytes_max, sink);
        capture.reserve(gpu, self.size);
        self.captures = vec![capture];
        Ok(())
    }

    /// The frame about to be drawn begins now: its capture's latency is
    /// measured from here.
    pub(crate) fn begin_frame(&mut self) {
        for capture in &mut self.captures {
            capture.begin_frame();
        }
    }

    pub(crate) fn capture(&mut self) -> Option<&mut Capture> {
        self.captures.first_mut().filter(|c| c.is_streaming())
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        self.size
    }

    /// What the last frame's readback waited for, eye 0.
    pub(crate) fn waits(&self) -> super::capture::Waits {
        self.captures.first().map(|c| c.waits).unwrap_or_default()
    }
}

/// The picture's rectangle of a frame of `size`, tightly packed RGBA8, and
/// its size. The whole frame when the picture is the frame.
pub(super) fn crop(
    pixels: &[u8],
    size: (u32, u32),
    picture: crate::frame_host::Letterbox,
) -> (std::borrow::Cow<'_, [u8]>, u32, u32) {
    let x = picture.x.min(size.0);
    let y = picture.y.min(size.1);
    let w = picture.width.min(size.0 - x);
    let h = picture.height.min(size.1 - y);
    if (x, y, w, h) == (0, 0, size.0, size.1) || w == 0 || h == 0 {
        return (std::borrow::Cow::Borrowed(pixels), size.0, size.1);
    }
    let stride = size.0 as usize * 4;
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let start = row as usize * stride + x as usize * 4;
        out.extend_from_slice(&pixels[start..start + w as usize * 4]);
    }
    (std::borrow::Cow::Owned(out), w, h)
}

/// A camera, as a tape and a scan speak of one.
pub(crate) fn frame_of(camera: &GlobeCamera) -> tuile_tape::Frame {
    tuile_tape::Frame {
        position: camera.position.to_array(),
        direction: camera.direction.to_array(),
        up: camera.up.to_array(),
        fovy: camera.fovy,
    }
}

/// A texture of an eye's kind, for the pre-roll's probes.
pub(super) fn probe_texture(gpu: &GpuContext, size: (u32, u32)) -> wgpu::Texture {
    eye(gpu, size).texture
}

fn eye(gpu: &GpuContext, size: (u32, u32)) -> Eye {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tuile headless eye"),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    Eye {
        texture,
        pixels: None,
        bare: Bare::default(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use glam::DVec3;
    use tuile_wgpu::{GpuContext, ReadbackRing};

    use super::*;
    use crate::app::capture::{depth_for, quantile, CaptureSettings, FrameSink, Keep, SinkRole};
    use crate::control::{judge, Evidence};

    const SIZE: (u32, u32) = (96, 64);
    /// A frame period a test can wait out: the run steps at 60 Hz.
    const PERIOD: f64 = 1.0 / 60.0;

    fn gpu() -> Option<GpuContext> {
        match pollster::block_on(GpuContext::headless()) {
            Ok(gpu) => Some(gpu),
            Err(e) => {
                assert!(
                    std::env::var("TUILE_REQUIRE_GPU").is_err(),
                    "TUILE_REQUIRE_GPU is set and there is no usable adapter: {e}"
                );
                eprintln!("SKIP capture test: {e}");
                None
            }
        }
    }

    /// sRGB code `v` as the linear value a clear writes it from.
    fn linear(v: u64) -> f64 {
        let c = v as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    /// Draws frame `n` as a clear that encodes it: red is `n % 256`, green
    /// `n / 256`, in sRGB codes.
    fn draw(gpu: &GpuContext, eye: &Eye, n: u64) {
        let view = eye.texture.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("capture test"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: linear(n % 256),
                        g: linear(n / 256),
                        b: 0.0,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        }));
        gpu.queue.submit([encoder.finish()]);
    }

    /// The frame a picture is: every pixel must say the same number.
    fn frame_of_picture(rgba: &[u8]) -> u64 {
        let first = (u64::from(rgba[0]), u64::from(rgba[1]));
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .all(|p| (u64::from(p[0]), u64::from(p[1])) == first),
            "a picture of two frames"
        );
        first.0 + 256 * first.1
    }

    fn camera() -> GlobeCamera {
        GlobeCamera::look_at(
            DVec3::new(2.0 * 6_378_137.0, 0.0, 0.0),
            DVec3::ZERO,
            DVec3::Z,
            0.6,
        )
    }

    fn whole() -> crate::frame_host::Letterbox {
        crate::frame_host::Letterbox {
            x: 0,
            y: 0,
            width: SIZE.0,
            height: SIZE.1,
        }
    }

    /// The bytes `slots` slots hold at the test's size: the bound a test
    /// states for the buffer's growth.
    fn bound(slots: u64) -> u64 {
        ReadbackRing::slot_bytes(SIZE) * slots
    }

    /// A gate a test holds shut while it draws: a sink waits on it, and the
    /// test opens it when it is done. The wait has a deadline so that a
    /// render that waits for the sink ends the test with a failure, not a
    /// hang: the deadline is not what the test measures, only what keeps it
    /// from blocking forever.
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<GateState>, Condvar)>);

    #[derive(Default)]
    struct GateState {
        open: bool,
        timed_out: bool,
    }

    /// How long a held sink waits before it gives up: far beyond any run of
    /// these tests, a frame of which takes milliseconds.
    const GATE_DEADLINE: Duration = Duration::from_secs(60);

    impl Gate {
        fn wait(&self) {
            let (state, opened) = &*self.0;
            let held = state.lock().expect("gate");
            let (mut held, waited) = opened
                .wait_timeout_while(held, GATE_DEADLINE, |s| !s.open)
                .expect("gate");
            if waited.timed_out() {
                held.timed_out = true;
            }
        }

        fn open(&self) {
            let (state, opened) = &*self.0;
            state.lock().expect("gate").open = true;
            opened.notify_all();
        }

        fn timed_out(&self) -> bool {
            self.0 .0.lock().expect("gate").timed_out
        }
    }

    /// A sink that takes its time: on every frame, or on the first only;
    /// and, given a gate, held on the first frame it is handed until the
    /// gate opens.
    struct Slow {
        inner: Box<dyn FrameSink>,
        takes: Duration,
        first_only: bool,
        taken: Arc<AtomicU64>,
        gate: Option<Gate>,
    }

    impl FrameSink for Slow {
        fn accept(&mut self, frame: u64, rgba: &[u8], size: (u32, u32)) {
            if let Some(gate) = self.gate.take() {
                gate.wait();
            }
            if !self.first_only || frame == 0 {
                std::thread::sleep(self.takes);
            }
            self.taken.fetch_add(1, Ordering::SeqCst);
            self.inner.accept(frame, rgba, size);
        }
        fn missed(&mut self, frame: u64) {
            self.inner.missed(frame);
        }
    }

    /// What a run of `frames` frames at 60 Hz came to.
    struct Run {
        /// Each frame's time on the render thread, draw and read, µs.
        frame_us: Vec<u64>,
        offscreen: Offscreen,
    }

    /// Draws and reads `frames` frames of the encoding fixture, on the
    /// 60 Hz grid, each tagged with its index.
    fn fly(gpu: &GpuContext, mut offscreen: Offscreen, frames: u64) -> Run {
        let began = Instant::now();
        let mut frame_us = Vec::new();
        for n in 0..frames {
            let due = began + Duration::from_secs_f64(PERIOD) * n as u32;
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            let at = Instant::now();
            offscreen.begin_frame();
            draw(gpu, &offscreen.eyes[0], n);
            offscreen.read(gpu, &[camera()], whole());
            frame_us.push(at.elapsed().as_micros() as u64);
        }
        Run {
            frame_us,
            offscreen,
        }
    }

    fn streaming(gpu: &GpuContext, settings: &CaptureSettings) -> Offscreen {
        streaming_at(gpu, settings, None).0
    }

    /// Streaming from the depth the pre-roll derived, or from `slots` whatever
    /// it said; with the basis it came from.
    fn streaming_at(
        gpu: &GpuContext,
        settings: &CaptureSettings,
        slots: Option<usize>,
    ) -> (Offscreen, DepthBasis) {
        let mut offscreen = Offscreen::new(gpu, SIZE, 1);
        let (mut basis, sink) =
            crate::app::capture::pre_roll(SIZE, settings, PERIOD).expect("rolls");
        if let Some(slots) = slots {
            basis.slots = slots;
        }
        offscreen
            .start_streaming(gpu, &basis, settings.readback_bytes_max, sink)
            .expect("streams");
        (offscreen, basis)
    }

    /// The frames drawn and not read: what a frame costs without capture.
    fn fly_bare(gpu: &GpuContext, frames: u64) -> Vec<u64> {
        let offscreen = Offscreen::new(gpu, SIZE, 1);
        let began = Instant::now();
        let mut frame_us = Vec::new();
        for n in 0..frames {
            let due = began + Duration::from_secs_f64(PERIOD) * n as u32;
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            let at = Instant::now();
            draw(gpu, &offscreen.eyes[0], n);
            frame_us.push(at.elapsed().as_micros() as u64);
        }
        frame_us
    }

    /// The figures of a run, one line, for whoever reads the log: the
    /// pre-roll's latency, the run's, what capture cost a frame, the frame
    /// with and without it, the slots at the start and the end.
    fn print_figures(
        gpu: &GpuContext,
        label: &str,
        basis: &DepthBasis,
        run: &mut Run,
        bare: &[u64],
    ) {
        let capture = run.offscreen.capture().expect("streaming");
        capture.finish(gpu);
        let latencies = sorted(capture.latencies());
        let spent = sorted(
            &capture
                .take_reports()
                .iter()
                .map(|r| r.capture_us)
                .collect::<Vec<_>>(),
        );
        let (with, without) = (sorted(&run.frame_us), sorted(bare));
        eprintln!(
            "FIGURES {label}: pre-roll p50 {} p99 {} us; run latency p99 {} max {} us; \
             capture_us p99 {} max {}; frame p50 with {} without {} us, p99 with {} without {}, \
             worst with {} without {}; slots {} -> {}, grown at {:?}",
            basis.p50_us,
            basis.p99_us,
            quantile(&latencies, 0.99),
            latencies.last().copied().unwrap_or(0),
            quantile(&spent, 0.99),
            spent.last().copied().unwrap_or(0),
            quantile(&with, 0.5),
            quantile(&without, 0.5),
            quantile(&with, 0.99),
            quantile(&without, 0.99),
            with.last().copied().unwrap_or(0),
            without.last().copied().unwrap_or(0),
            capture.slots_start(),
            capture.slots(),
            capture.grown_at(),
        );
    }

    fn sorted(us: &[u64]) -> Vec<u64> {
        let mut v = us.to_vec();
        v.sort_unstable();
        v
    }

    /// **The synchronous policy is the frame it drew, exactly**: each read
    /// returns the picture of the frame just drawn, and its scan.
    #[test]
    fn a_synchronous_eye_is_the_frame_just_drawn() {
        let _alone = crate::app::capture::TIMED.lock();
        let Some(gpu) = gpu() else { return };
        let mut offscreen = Offscreen::new(&gpu, SIZE, 1);
        for n in [3u64, 300, 7, 255, 256] {
            draw(&gpu, &offscreen.eyes[0], n);
            offscreen.read(&gpu, &[camera()], whole());
            let pixels = offscreen.eyes[0].pixels.as_deref().expect("a picture");
            assert_eq!(frame_of_picture(pixels), n);
            assert!(offscreen.eyes[0].bare.ground > 0, "no scan of the frame");
        }
    }

    /// **With a fast sink every drawn frame reaches it, in order, each
    /// picture being the frame of its index.**
    #[test]
    fn a_fast_sink_gets_every_frame_in_order_each_its_own() {
        let _alone = crate::app::capture::TIMED.lock();
        let Some(gpu) = gpu() else { return };
        let keep = Keep::default();
        let settings = {
            let keep = keep.clone();
            CaptureSettings::new(bound(32), move |role| match role {
                SinkRole::Probe => Box::new(crate::app::capture::Discard) as Box<dyn FrameSink>,
                SinkRole::Run => Box::new(keep.clone()),
            })
        };
        let frames = 90;
        let mut run = fly(&gpu, streaming(&gpu, &settings), frames);
        let capture = run.offscreen.capture().expect("streaming");
        capture.finish(&gpu);
        let tally = capture.tally();
        let kept = keep.frames.lock().expect("kept");
        assert_eq!(tally.drawn, frames);
        assert_eq!(tally.captured, frames, "{tally:?}");
        assert_eq!((tally.refused, tally.lost), (0, 0), "{tally:?}");
        assert_eq!(kept.len() as u64, frames);
        for (i, k) in kept.iter().enumerate() {
            assert_eq!(k.frame, i as u64, "out of order at {i}");
            assert_eq!(frame_of_picture(&k.rgba), i as u64, "frame {i}'s picture");
            assert_eq!(k.size, SIZE);
        }
        assert!(keep.gaps.lock().expect("gaps").is_empty());
        drop(kept);
        assert_eq!(
            *keep.finished.lock().expect("finished"),
            [frames as usize],
            "the sink is finished once, after its last frame"
        );
    }

    /// **A sink made slow makes the run invalid with `readback_full`, and no
    /// frame waits.** No frame waiting is shown by a count, not a time: the
    /// sink is held on the first frame it is handed until every frame has
    /// been drawn and read, so a render that waited for the sink could not
    /// finish its frames while the sink had taken none. A bound on a frame's
    /// wall time would say the same on an idle machine and fail on a busy
    /// one, where a frame can be late for reasons that are not the sink.
    /// The sink is also shown to have been slow (the pipeline's own latency
    /// says so, and frames were refused).
    #[test]
    fn a_slow_sink_fills_the_buffer_and_no_frame_waits() {
        let _alone = crate::app::capture::TIMED.lock();
        let Some(gpu) = gpu() else { return };
        let frames = 90;
        let bare = fly_bare(&gpu, frames);

        let takes = Duration::from_secs_f64(PERIOD * 4.0);
        // What the run's sink finished, apart from the pre-roll's probes,
        // which are slow too and finish their frames before the first one.
        let taken = Arc::new(AtomicU64::new(0));
        let probed = Arc::new(AtomicU64::new(0));
        let keep = Keep::default();
        let gate = Gate::default();
        let settings = {
            let taken = Arc::clone(&taken);
            let probed = Arc::clone(&probed);
            let keep = keep.clone();
            let gate = gate.clone();
            // Room for four slots: a sink four times slower than the render
            // reaches it, and the buffer cannot follow it further.
            CaptureSettings::new(bound(4), move |role| {
                let inner: Box<dyn FrameSink> = match role {
                    SinkRole::Probe => Box::new(crate::app::capture::Discard),
                    SinkRole::Run => Box::new(keep.clone()),
                };
                // Only the run's sink is held: the probes before the first
                // frame are not.
                let gate = (role == SinkRole::Run).then(|| gate.clone());
                let taken = match role {
                    SinkRole::Probe => Arc::clone(&probed),
                    SinkRole::Run => Arc::clone(&taken),
                };
                Box::new(Slow {
                    inner,
                    takes,
                    first_only: false,
                    taken,
                    gate,
                })
            })
        };
        let (offscreen, basis) = streaming_at(&gpu, &settings, None);
        let mut slow = fly(&gpu, offscreen, frames);

        // No frame waited: every frame was drawn and read while the sink,
        // held on its first frame, had finished none.
        let finished_while_held = taken.load(Ordering::SeqCst);
        gate.open();
        assert_eq!(slow.frame_us.len() as u64, frames);
        assert_eq!(
            finished_while_held, 0,
            "a frame waited for the sink: it had finished {finished_while_held} \
             frames when the last frame was drawn"
        );
        assert!(
            !gate.timed_out(),
            "a frame waited for the sink: it was held until the gate's deadline"
        );

        let capture = slow.offscreen.capture().expect("streaming");
        let slots = capture.slots();
        capture.finish(&gpu);
        let tally = capture.tally();
        let latencies = sorted(capture.latencies());

        // Control 1: the sink was slow, and the buffer was derived for it.
        let takes_us = takes.as_micros() as u64;
        assert!(taken.load(Ordering::SeqCst) > 0, "the sink took nothing");
        assert!(
            quantile(&latencies, 0.5) >= takes_us,
            "the sink's latency was {} µs, not {takes_us}",
            quantile(&latencies, 0.5)
        );
        assert!(slots > depth_for(0, PERIOD), "the depth ignored the sink");
        assert!(
            tally.refused > 0,
            "no frame found the buffer full: {tally:?}"
        );

        // Every frame drawn is either in the sink or a gap the sink was told,
        // and the sink was told in index order: nothing is silently
        // missing, and a gap comes before the frame that follows it.
        let gaps = keep.gaps.lock().expect("gaps").clone();
        assert_eq!(gaps.len() as u64, tally.refused + tally.lost, "{gaps:?}");
        let told = keep.order.lock().expect("order").clone();
        assert_eq!(
            told,
            (0..frames).collect::<Vec<_>>(),
            "a frame vanished or was told late"
        );

        // The verdict.
        let verdict = judge(&Evidence {
            drawn: tally.drawn,
            captured: tally.captured,
            refused: tally.refused,
            lost: tally.lost,
            slots,
            slots_start: capture.slots_start(),
            grown_at: capture.grown_at(),
            high_water: tally.high_water,
            bytes: capture.bytes(),
            bytes_max: capture.bytes_max(),
            capture_us: &[],
            capture_us_max: tally.capture_us_max,
            frames: &[],
            given_bound_us: Some(u64::MAX),
            tape: crate::control::TapeEnd::NotFlown,
            depth: crate::app::capture::DepthBasis {
                p50_us: 0,
                p99_us: 0,
                period_s: PERIOD,
                slots,
            },
            latencies: &latencies,
        });
        assert!(!verdict.valid);
        assert!(
            verdict.reasons.contains(&"readback_full"),
            "{:?}",
            verdict.reasons
        );

        print_figures(&gpu, "slow sink", &basis, &mut slow, &bare);
    }

    /// **A buffer that starts too small grows, and the run is valid.** The
    /// pre-roll cannot know what the run's latency will be, so the depth it
    /// derives is only where the buffer starts: here it starts at one slot,
    /// whatever the pre-roll said, and the sink stalls on the first frame
    /// for five periods. Every frame that finds the buffer full gains a slot
    /// and is captured; none is refused, none is lost, none is waited for.
    #[test]
    fn a_buffer_that_starts_too_small_grows_and_the_run_is_valid() {
        let _alone = crate::app::capture::TIMED.lock();
        let Some(gpu) = gpu() else { return };
        let frames = 90;
        let keep = Keep::default();
        let settings = {
            let keep = keep.clone();
            CaptureSettings::new(bound(32), move |role| {
                let inner: Box<dyn FrameSink> = match role {
                    SinkRole::Probe => Box::new(crate::app::capture::Discard),
                    SinkRole::Run => Box::new(keep.clone()),
                };
                Box::new(Slow {
                    inner,
                    takes: Duration::from_secs_f64(PERIOD * 5.0),
                    first_only: true,
                    taken: Arc::default(),
                    gate: None,
                })
            })
        };
        let (offscreen, basis) = streaming_at(&gpu, &settings, Some(1));
        let mut run = fly(&gpu, offscreen, frames);
        let capture = run.offscreen.capture().expect("streaming");
        capture.finish(&gpu);
        let tally = capture.tally();
        let latencies = sorted(capture.latencies());
        let verdict = judge(&Evidence {
            drawn: tally.drawn,
            captured: tally.captured,
            refused: tally.refused,
            lost: tally.lost,
            slots: capture.slots(),
            slots_start: capture.slots_start(),
            grown_at: capture.grown_at(),
            high_water: tally.high_water,
            bytes: capture.bytes(),
            bytes_max: capture.bytes_max(),
            capture_us: &[],
            capture_us_max: tally.capture_us_max,
            frames: &[],
            given_bound_us: Some(u64::MAX),
            tape: crate::control::TapeEnd::NotFlown,
            depth: basis,
            latencies: &latencies,
        });
        assert_eq!(capture.slots_start(), 1);
        assert!(
            capture.slots() >= 3 && !capture.grown_at().is_empty(),
            "the buffer never grew: {} slots",
            capture.slots()
        );
        assert_eq!((tally.refused, tally.lost), (0, 0), "{tally:?}");
        assert_eq!(tally.captured, frames, "{tally:?}");
        assert!(verdict.valid, "{verdict:?}");
        assert!(keep.gaps.lock().expect("gaps").is_empty());
        let told = keep.order.lock().expect("order").clone();
        assert_eq!(told, (0..frames).collect::<Vec<_>>());
        let bare = fly_bare(&gpu, frames);
        print_figures(&gpu, "grown", &basis, &mut run, &bare);
    }

    /// **The readback survives a resize.** Frames drawn before a resize are
    /// in flight when the eye is made again, bigger then smaller: each lands
    /// at the size and with the pixels it was drawn with, none is a picture
    /// of two frames, none is lost to the new size, and the buffer's bound
    /// follows the frame's size.
    #[test]
    fn frames_in_flight_across_a_resize_land_at_their_own_size() {
        let _alone = crate::app::capture::TIMED.lock();
        let Some(gpu) = gpu() else { return };
        let keep = Keep::default();
        let mut offscreen = Offscreen::new(&gpu, SIZE, 1);
        offscreen
            .start_pipeline(&gpu, 3, Box::new(keep.clone()))
            .expect("streams");
        let sizes = [SIZE, (SIZE.0 * 2, SIZE.1 * 3), (SIZE.0 / 2, SIZE.1 / 2)];
        let mut drawn = Vec::new();
        for size in &sizes {
            offscreen.resize(&gpu, *size);
            assert_eq!(
                offscreen.capture().expect("streaming").bytes_max(),
                3 * ReadbackRing::slot_bytes(*size),
                "the bound follows the size"
            );
            for _ in 0..4 {
                let n = drawn.len() as u64;
                let picture = crate::frame_host::Letterbox {
                    x: 0,
                    y: 0,
                    width: size.0,
                    height: size.1,
                };
                offscreen.begin_frame();
                draw(&gpu, &offscreen.eyes[0], n);
                offscreen.read(&gpu, &[camera()], picture);
                drawn.push((n, *size));
            }
        }
        offscreen.capture().expect("streaming").finish(&gpu);
        let tally = offscreen.capture().expect("streaming").tally();
        let kept = keep.frames.lock().expect("frames").clone();
        // A frame the buffer had no room for is a gap, told as one; every
        // frame that did arrive is whole and of the size it was drawn at.
        assert_eq!(tally.captured as usize, kept.len(), "{tally:?}");
        assert!(!kept.is_empty());
        for frame in &kept {
            let (n, size) = drawn[frame.frame as usize];
            assert_eq!(frame.size, size, "frame {n}");
            assert_eq!(frame.rgba.len(), (size.0 * size.1 * 4) as usize);
            assert_eq!(frame_of_picture(&frame.rgba), n);
        }
        assert_eq!(
            kept.len() + keep.gaps.lock().expect("gaps").len(),
            drawn.len(),
            "every frame is delivered or told as a gap"
        );
    }
}
