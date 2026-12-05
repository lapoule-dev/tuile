// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How a headless eye's picture comes back from the GPU: always through the
//! readback buffer ([`tuile_wgpu::ReadbackRing`]), under a policy chosen by
//! whoever drives the run, as the pace of a tape is.
//!
//! - **Synchronous** (the default: scripts, and every test that reads
//!   [`crate::control::State::eyes`] or `picture(eye)`): one slot, a waiting
//!   poll, and the scan done on the capture worker and awaited by the step.
//!   What the step returns is the frame it drew, exactly.
//! - **Streaming** ([`CaptureSettings`]): the frame is copied into a slot,
//!   mapped when the GPU is done, and handed to a worker that reads it,
//!   scans it for bare ground and gives it to a [`FrameSink`]. The render
//!   thread never waits: with every slot in flight the frame is still drawn,
//!   not captured, and the sink is told its index. The depth of the buffer
//!   is derived from the latency the pipeline measures on itself before the
//!   first frame ([`derive_depth`]) and is only where it starts: a frame that
//!   finds every slot in flight adds a slot and is captured, up to a bound in
//!   bytes the caller states ([`CaptureSettings::readback_bytes_max`]). A
//!   frame is missed only when the bound is reached.
//!
//! One thread renders, the GPU maps, one worker reads, scans and feeds the
//! sink. A frame's tag is its index among the frames drawn, from 0 — the
//! `frame` of the specification, the sample of the film — and frames reach
//! the sink in that order. (A step of the loop draws no frame, one, or two,
//! so the step's index in the session log is not a frame's.)

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{channel, sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tuile_tape::scan::Bare;
use tuile_wgpu::{GpuContext, MappedFrame, ReadbackRing};

use crate::frame_host::Letterbox;

/// Where the pictures of a streaming run go: the encoder of a later lot
/// plugs in here.
pub trait FrameSink: Send {
    /// Frame `frame` (its index in the session log), tightly packed RGBA8,
    /// sRGB, `size` pixels. Called on the capture worker, in index order.
    fn accept(&mut self, frame: u64, rgba: &[u8], size: (u32, u32));

    /// Frame `frame` was drawn and not captured: a gap, told before the
    /// next frame that follows it.
    fn missed(&mut self, _frame: u64) {}

    /// The run is over: called once on the capture worker, after the last
    /// frame or gap and before the verdict is written. A sink that writes a
    /// file finishes it here, where an error can still be reported.
    fn finish(&mut self) {}
}

/// What a sink is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkRole {
    /// The probes that derive the buffer's depth before the first frame.
    Probe,
    /// The run itself.
    Run,
}

/// Makes the sink of a role: one for the probes, one for the run.
pub type SinkFactory = Arc<dyn Fn(SinkRole) -> Box<dyn FrameSink> + Send + Sync>;

/// A run that captures into a sink: see the module.
#[derive(Clone)]
pub struct CaptureSettings {
    pub sink: SinkFactory,
    /// The most GPU memory the readback buffer may hold, bytes. Stated by the
    /// caller, from the machine it runs on: nothing here chooses it.
    pub readback_bytes_max: u64,
    /// What a frame's capture may cost the render thread, microseconds,
    /// before the run is invalid. Left out, it is derived from the run's own
    /// still frames: the spread of their frame times.
    pub capture_bound_us: Option<u64>,
}

impl CaptureSettings {
    /// Captures into the sinks `factory` makes, in a buffer that grows up to
    /// `readback_bytes_max` bytes.
    pub fn new(
        readback_bytes_max: u64,
        factory: impl Fn(SinkRole) -> Box<dyn FrameSink> + Send + Sync + 'static,
    ) -> Self {
        Self {
            sink: Arc::new(factory),
            readback_bytes_max,
            capture_bound_us: None,
        }
    }

    /// Captures and throws every frame away.
    pub fn discarding(readback_bytes_max: u64) -> Self {
        Self::new(readback_bytes_max, |_| Box::new(Discard))
    }
}

impl std::fmt::Debug for CaptureSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureSettings")
            .field("readback_bytes_max", &self.readback_bytes_max)
            .field("capture_bound_us", &self.capture_bound_us)
            .finish_non_exhaustive()
    }
}

/// A sink that drops every frame.
pub struct Discard;

impl FrameSink for Discard {
    fn accept(&mut self, _frame: u64, _rgba: &[u8], _size: (u32, u32)) {}
}

/// A frame a [`Keep`] holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub frame: u64,
    pub rgba: Vec<u8>,
    pub size: (u32, u32),
}

/// A sink that keeps what it is given, for a test to read.
#[derive(Debug, Clone, Default)]
pub struct Keep {
    pub frames: Arc<Mutex<Vec<Kept>>>,
    pub gaps: Arc<Mutex<Vec<u64>>>,
    /// Every index the sink was told of, frame or gap, in the order it was
    /// told.
    pub order: Arc<Mutex<Vec<u64>>>,
    /// Each time the sink was finished, the frames it held then.
    pub finished: Arc<Mutex<Vec<usize>>>,
}

impl FrameSink for Keep {
    fn accept(&mut self, frame: u64, rgba: &[u8], size: (u32, u32)) {
        if let Ok(mut order) = self.order.lock() {
            order.push(frame);
        }
        if let Ok(mut frames) = self.frames.lock() {
            frames.push(Kept {
                frame,
                rgba: rgba.to_vec(),
                size,
            });
        }
    }

    fn missed(&mut self, frame: u64) {
        if let Ok(mut order) = self.order.lock() {
            order.push(frame);
        }
        if let Ok(mut gaps) = self.gaps.lock() {
            gaps.push(frame);
        }
    }

    fn finish(&mut self) {
        let held = self.frames.lock().map_or(0, |frames| frames.len());
        if let Ok(mut finished) = self.finished.lock() {
            finished.push(held);
        }
    }
}

/// The frames of a streaming run the render thread could not hand to the
/// worker, or read back, are gaps like those the buffer refused.
type Gaps = Arc<Mutex<BTreeSet<u64>>>;

struct Job {
    frame: MappedFrame,
    camera: tuile_tape::Frame,
    picture: Letterbox,
    /// When the frame began: the latency is measured from here.
    at: Instant,
    keep: bool,
}

/// What the worker made of a frame.
pub(crate) struct Done {
    pub(crate) bare: Bare,
    /// The frame's picture, kept when the policy is synchronous.
    pub(crate) pixels: Option<Vec<u8>>,
    pub(crate) read: bool,
    pub(crate) latency: Duration,
}

/// About a quarter of a million rays an eye, whatever the frame: every pixel
/// of a small one, every fourth of a phone's — a hole is thousands of pixels.
fn scan_step(size: (u32, u32)) -> usize {
    const SAMPLES: f64 = 262_144.0;
    ((f64::from(size.0) * f64::from(size.1) / SAMPLES)
        .sqrt()
        .ceil() as usize)
        .max(1)
}

fn work(
    jobs: Receiver<Job>,
    done: &std::sync::mpsc::Sender<Done>,
    mut sink: Option<Box<dyn FrameSink>>,
    gaps: &Gaps,
) {
    let told = |sink: &mut Option<Box<dyn FrameSink>>, before: Option<u64>| {
        let Some(sink) = sink.as_mut() else { return };
        let Ok(mut gaps) = gaps.lock() else { return };
        let later = before.map_or_else(BTreeSet::new, |tag| gaps.split_off(&tag));
        let earlier = std::mem::replace(&mut *gaps, later);
        for gap in earlier {
            sink.missed(gap);
        }
    };
    for job in jobs {
        let tag = job.frame.tag;
        let size = job.frame.size;
        let Some(rgba) = job.frame.read(1) else {
            if let Ok(mut gaps) = gaps.lock() {
                gaps.insert(tag);
            }
            let _ = done.send(Done {
                bare: Bare::default(),
                pixels: None,
                read: false,
                latency: job.at.elapsed(),
            });
            continue;
        };
        let bare = {
            let (cropped, w, h) = super::offscreen::crop(&rgba, size, job.picture);
            tuile_tape::scan::bare_ground(&cropped, w, h, &job.camera, scan_step(size))
        };
        told(&mut sink, Some(tag));
        if let Some(sink) = sink.as_mut() {
            sink.accept(tag, &rgba, size);
        }
        let _ = done.send(Done {
            bare,
            pixels: job.keep.then_some(rgba),
            read: true,
            latency: job.at.elapsed(),
        });
    }
    told(&mut sink, None);
    if let Some(sink) = sink.as_mut() {
        sink.finish();
    }
}

struct Pending {
    tag: u64,
    camera: tuile_tape::Frame,
    picture: Letterbox,
    at: Instant,
}

/// What one frame cost the render thread, and how full the buffer was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameReport {
    /// The frame's index among the frames drawn.
    pub(crate) frame: u64,
    pub(crate) captured: bool,
    pub(crate) in_flight: usize,
    pub(crate) capture_us: u64,
}

/// What a streaming capture counted over the run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) drawn: u64,
    pub(crate) captured: u64,
    /// Frames the buffer had no slot for.
    pub(crate) refused: u64,
    /// Frames that could not be handed to the worker, or read back.
    pub(crate) lost: u64,
    pub(crate) high_water: usize,
    pub(crate) capture_us_max: u64,
}

/// One eye's way back from the GPU: see the module.
pub(crate) struct Capture {
    ring: ReadbackRing,
    streaming: bool,
    /// The slots the ring began with, and the bytes it may grow to.
    slots_start: usize,
    bytes_max: u64,
    /// The frames that found every slot in flight and gained a slot.
    grown_at: Vec<u64>,
    began: Instant,
    pending: VecDeque<Pending>,
    waiting: BTreeMap<u64, MappedFrame>,
    jobs: Option<SyncSender<Job>>,
    done: Receiver<Done>,
    worker: Option<JoinHandle<()>>,
    gaps: Gaps,
    scans: Vec<Bare>,
    kept: Option<Done>,
    /// Frames handed to the worker whose result nobody has taken: what the
    /// synchronous step waits for.
    awaiting: u64,
    tally: Tally,
    reports: Vec<FrameReport>,
    /// Microseconds from a frame's start to its sink, every frame.
    latencies: Vec<u64>,
}

impl Capture {
    /// One slot, a waiting poll, the scan awaited by the step.
    pub(crate) fn synchronous() -> Self {
        Self::new((1, 1), 1, 0, false, None)
    }

    /// `slots` of buffer to begin with, growing to `bytes_max` bytes for
    /// frames of `size`; frames given to `sink`.
    pub(crate) fn streaming(
        size: (u32, u32),
        slots: usize,
        bytes_max: u64,
        sink: Box<dyn FrameSink>,
    ) -> Self {
        Self::new(size, slots, bytes_max, true, Some(sink))
    }

    fn new(
        size: (u32, u32),
        slots: usize,
        bytes_max: u64,
        streaming: bool,
        sink: Option<Box<dyn FrameSink>>,
    ) -> Self {
        let slots = slots.max(1);
        // The hand-over's capacity is the most slots the buffer can come to:
        // what is in flight is bounded by them, so it cannot fill.
        let most = ((bytes_max / ReadbackRing::slot_bytes(size).max(1)) as usize).max(slots);
        let (jobs, queue) = sync_channel::<Job>(most);
        let (finished, done) = channel();
        let gaps = Gaps::default();
        let worker = {
            let gaps = Arc::clone(&gaps);
            std::thread::Builder::new()
                .name("tuile-capture".to_owned())
                .spawn(move || work(queue, &finished, sink, &gaps))
                .ok()
        };
        Self {
            ring: ReadbackRing::new(slots),
            streaming,
            slots_start: slots,
            bytes_max,
            grown_at: Vec::new(),
            began: Instant::now(),
            pending: VecDeque::new(),
            waiting: BTreeMap::new(),
            jobs: Some(jobs),
            done,
            worker,
            gaps,
            scans: Vec::new(),
            kept: None,
            awaiting: 0,
            tally: Tally::default(),
            reports: Vec::new(),
            latencies: Vec::new(),
        }
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.streaming
    }

    pub(crate) fn reserve(&mut self, gpu: &GpuContext, size: (u32, u32)) {
        self.ring.reserve(gpu, size);
    }

    /// The frame about to be drawn begins now.
    pub(crate) fn begin_frame(&mut self) {
        self.began = Instant::now();
    }

    pub(crate) fn tally(&self) -> Tally {
        self.tally
    }

    pub(crate) fn slots(&self) -> usize {
        self.ring.slots()
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.ring.bytes()
    }

    pub(crate) fn bytes_max(&self) -> u64 {
        self.bytes_max
    }

    pub(crate) fn slots_start(&self) -> usize {
        self.slots_start
    }

    pub(crate) fn grown_at(&self) -> &[u64] {
        &self.grown_at
    }

    pub(crate) fn latencies(&self) -> &[u64] {
        &self.latencies
    }

    /// Nothing in flight: the next frame has a slot.
    fn idle(&self) -> bool {
        self.ring.in_flight() == 0 && self.pending.is_empty()
    }

    /// What each frame drawn since the last call cost, oldest first.
    pub(crate) fn take_reports(&mut self) -> Vec<FrameReport> {
        std::mem::take(&mut self.reports)
    }

    /// The scans that finished since the last call (streaming), oldest first.
    pub(crate) fn take_scans(&mut self) -> Vec<Bare> {
        std::mem::take(&mut self.scans)
    }

    /// The frame the synchronous policy just had read and scanned.
    pub(crate) fn take_done(&mut self) -> Option<Done> {
        self.kept.take()
    }

    /// Copies `texture`, the frame just drawn, into a slot and sends what
    /// the GPU has finished on its way. Streaming: never waits. Synchronous:
    /// waits for the frame, and for its scan.
    pub(crate) fn capture(
        &mut self,
        gpu: &GpuContext,
        texture: &wgpu::Texture,
        size: (u32, u32),
        camera: tuile_tape::Frame,
        picture: Letterbox,
    ) {
        let began = Instant::now();
        let tag = self.tally.drawn;
        self.tally.drawn += 1;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let mut captured = self.ring.capture(gpu, &mut encoder, texture, size, tag);
        // Every slot in flight: the buffer gains one, the frame is captured,
        // nothing waits. Only the bound stops it; the allocation is inside
        // this frame's `capture_us`.
        let grown = (self.ring.slots() as u64 + 1) * ReadbackRing::slot_bytes(size);
        if !captured && self.streaming && grown <= self.bytes_max {
            self.ring.grow(gpu, size);
            self.grown_at.push(tag);
            captured = self.ring.capture(gpu, &mut encoder, texture, size, tag);
        }
        let in_flight = self.ring.in_flight();
        if captured {
            gpu.queue.submit([encoder.finish()]);
            self.ring.submitted();
            self.pending.push_back(Pending {
                tag,
                camera,
                picture,
                at: self.began,
            });
        } else {
            self.tally.refused += 1;
            if let Ok(mut gaps) = self.gaps.lock() {
                gaps.insert(tag);
            }
        }
        self.tally.high_water = self.tally.high_water.max(in_flight);
        if self.streaming {
            self.hand_over(gpu, false);
            self.fold();
            let capture_us = began.elapsed().as_micros() as u64;
            self.tally.capture_us_max = self.tally.capture_us_max.max(capture_us);
            self.reports.push(FrameReport {
                frame: tag,
                captured,
                in_flight,
                capture_us,
            });
        } else {
            self.await_the_scan(gpu);
        }
    }

    /// Hands what the GPU has finished to the worker, and folds what the
    /// worker has finished. The streaming run calls it on frames it does
    /// not capture too.
    pub(crate) fn poll(&mut self, gpu: &GpuContext) {
        self.hand_over(gpu, false);
        self.fold();
    }

    fn await_the_scan(&mut self, gpu: &GpuContext) {
        self.hand_over(gpu, true);
        if self.awaiting > 0 {
            self.awaiting -= 1;
            if let Ok(done) = self.done.recv() {
                self.kept = Some(done);
            }
        } else {
            // A mapping that failed reads as no pixels, as it always has.
            self.pending.clear();
        }
    }

    /// In index order only: a frame mapped before the one under it waits
    /// for it, holding its slot, which the slot count bounds.
    fn hand_over(&mut self, gpu: &GpuContext, wait: bool) {
        for frame in self.ring.ready(gpu, wait) {
            self.waiting.insert(frame.tag, frame);
        }
        while let Some(front) = self.pending.front() {
            let Some(frame) = self.waiting.remove(&front.tag) else {
                break;
            };
            let Some(pending) = self.pending.pop_front() else {
                break;
            };
            self.send(frame, &pending);
        }
        // A frame that never maps would hold every later one: it is a gap.
        while self.pending.len() > self.ring.slots() {
            if let Some(lost) = self.pending.pop_front() {
                self.tally.lost += 1;
                if let Ok(mut gaps) = self.gaps.lock() {
                    gaps.insert(lost.tag);
                }
            }
        }
    }

    // `try_send` gives the job back when it fails, whole, so that its slot
    // can be given back: the error is as large as the job on purpose.
    #[allow(clippy::result_large_err)]
    fn send(&mut self, frame: MappedFrame, pending: &Pending) {
        let job = Job {
            frame,
            camera: pending.camera,
            picture: pending.picture,
            at: pending.at,
            keep: !self.streaming,
        };
        let sent = match self.jobs.as_ref().map(|jobs| jobs.try_send(job)) {
            Some(Ok(())) => {
                if !self.streaming {
                    self.awaiting += 1;
                }
                return;
            }
            Some(Err(TrySendError::Full(job) | TrySendError::Disconnected(job))) => Some(job),
            None => None,
        };
        // Never a wait: the frame is a gap, and its slot goes back.
        self.tally.lost += 1;
        if let Ok(mut gaps) = self.gaps.lock() {
            gaps.insert(pending.tag);
        }
        if let Some(job) = sent {
            let _ = job.frame.read(1);
        }
    }

    fn fold(&mut self) {
        let finished: Vec<Done> = self.done.try_iter().collect();
        for done in finished {
            self.note(&done);
            self.scans.push(done.bare);
        }
    }

    fn note(&mut self, done: &Done) {
        if done.read {
            self.tally.captured += 1;
            self.latencies.push(done.latency.as_micros() as u64);
        } else {
            self.tally.lost += 1;
        }
    }

    /// Waits for every frame in flight, hands them over, and joins the
    /// worker: the end of a run. Outside any frame.
    pub(crate) fn finish(&mut self, gpu: &GpuContext) {
        if self.jobs.is_none() {
            return;
        }
        self.hand_over(gpu, true);
        self.pending.clear();
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if self.streaming {
            self.fold();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// What the buffer's depth was derived from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthBasis {
    /// The pipeline's latency over the pre-roll, from a frame's start to
    /// its sink, microseconds.
    pub p50_us: u64,
    pub p99_us: u64,
    /// The frame period it was divided by, seconds.
    pub period_s: f64,
    pub slots: usize,
}

/// The nearest-rank quantile `q` of `sorted`.
pub(crate) fn quantile(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// `ceil(p99 / period) + 1` slots, from `p99` microseconds and `period`
/// seconds.
pub(crate) fn depth_for(p99_us: u64, period_s: f64) -> usize {
    ((p99_us as f64 / 1e6) / period_s).ceil() as usize + 1
}

/// How long the pre-roll measures: the specification's first second.
const PRE_ROLL: Duration = Duration::from_secs(1);

/// The pre-roll: the buffer's depth, derived on a device of its own before
/// the application exists — so that nothing of the scene is asked to move
/// while it measures, not a step of the geometry server, not a load, not a
/// fetch — and the sink the run will use, made at its end.
pub(crate) fn pre_roll(
    size: (u32, u32),
    settings: &CaptureSettings,
    period_s: f64,
) -> Result<(DepthBasis, Box<dyn FrameSink>), String> {
    let gpu = pollster::block_on(GpuContext::headless()).map_err(|e| e.to_string())?;
    let texture = super::offscreen::probe_texture(&gpu, size);
    let basis = derive_depth(&gpu, &texture, size, settings, period_s);
    Ok((basis, (settings.sink)(SinkRole::Run)))
}

/// The latency of the whole path — copy, map, worker read, scan, sink — at
/// the run's size, measured by the path itself before the run's first frame:
/// probes go through a [`Capture`] of one slot, a frame period apart.
fn derive_depth(
    gpu: &GpuContext,
    texture: &wgpu::Texture,
    size: (u32, u32),
    settings: &CaptureSettings,
    period_s: f64,
) -> DepthBasis {
    // A probe's camera: the globe whole, so the scan has rays to cast.
    let camera = tuile_tape::Frame {
        position: [2.0 * 6_378_137.0, 0.0, 0.0],
        direction: [-1.0, 0.0, 0.0],
        up: [0.0, 0.0, 1.0],
        fovy: 0.6,
    };
    let picture = Letterbox {
        x: 0,
        y: 0,
        width: size.0,
        height: size.1,
    };
    // The probes need no growth: one goes at a time.
    let mut probe = Capture::streaming(size, 1, 0, (settings.sink)(SinkRole::Probe));
    probe.reserve(gpu, size);
    let tick = Duration::from_secs_f64(period_s);
    let began = Instant::now();
    let mut k: u32 = 0;
    while began.elapsed() < PRE_ROLL {
        let due = began + tick * k;
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        probe.begin_frame();
        if probe.idle() {
            probe.capture(gpu, texture, size, camera, picture);
        } else {
            probe.poll(gpu);
        }
        k += 1;
    }
    probe.finish(gpu);
    let mut latencies = probe.latencies().to_vec();
    latencies.sort_unstable();
    let p99_us = quantile(&latencies, 0.99);
    DepthBasis {
        p50_us: quantile(&latencies, 0.5),
        p99_us,
        period_s,
        slots: depth_for(p99_us, period_s),
    }
}

/// The tests that time the render thread run one at a time: a measurement
/// beside another test's GPU work is a measurement of the other test.
#[cfg(test)]
pub(crate) static TIMED: Mutex<()> = Mutex::new(());
