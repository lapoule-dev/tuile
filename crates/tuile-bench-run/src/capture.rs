// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The run's film: the headless viewer's [`FrameSink`] is a live encoder
//! ([`tuile_film_native::live`]), and sample `n` of `frames.mp4` is drawn
//! frame `n`, always.
//!
//! - **Where it encodes.** On the capture worker, in [`FrameSink::accept`]:
//!   the planes are converted there and handed to the encoder, which on a
//!   Mac encodes on its own hardware, asynchronously. An encoder slower than
//!   the render backs up into the readback buffer, which grows and, at its
//!   bound, makes the run invalid (`readback_full`): the sink never drops a
//!   frame of its own, and nothing waits on the render thread.
//! - **A frame not captured** ([`FrameSink::missed`]) is a constant picture
//!   of [`EncodeSettings::placeholder`]'s colour at its index, listed in the
//!   report. The run is already invalid (`frame_missed`); the film stays
//!   aligned with every per-frame array of the run.
//! - **The probes** of the pre-roll go through an encoder of the same kind,
//!   size and settings, opened when the sink is made, whose packets are
//!   counted and dropped: the latency the readback buffer's depth is derived
//!   from is the encoder's.
//! - **What the encoder did** reaches the runner through [`Reports`], once
//!   the worker has finished the sink ([`FrameSink::finish`]), and must
//!   [`agree`] with the capture's verdict.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tuile_film_native::live::{
    av1_default_quantiser, Av1Live, LiveBackend, LiveEncoder, LiveReport, LiveSpec, Output,
    Recorder,
};
use tuile_mp4::film::Period;
use tuile_viewer::control::{CaptureSettings, CaptureVerdict, FrameSink, SinkRole};

/// The constant quantiser of the hardware H.264 path when none is asked
/// for, on H.264's scale (0–51): pictures a person compares, at a size a
/// run of minutes keeps.
pub const H264_QUANTISER: u8 = 20;

/// Whether this build has a hardware encoder bound. Where it does, `auto`
/// takes it and nothing else: a card that fails is a run that says so, never
/// one quietly encoded in software.
const HARDWARE: bool = cfg!(any(
    target_os = "macos",
    all(target_os = "linux", feature = "nvenc")
));

/// The colour encoded where a frame was not captured: magenta, which the
/// ground never is, and never black, which a hole is.
pub const PLACEHOLDER: [u8; 3] = [255, 0, 255];

/// Which encoder writes the film.
#[derive(Clone, Default)]
pub enum Encoder {
    /// The machine's hardware encoder where it has one, else software.
    #[default]
    Auto,
    /// The machine's hardware encoder: H.264, no reordering. A Mac's
    /// (VideoToolbox), or an NVIDIA card's on Linux (NVENC, the `nvenc`
    /// feature); on a machine without one, every frame is a failure the
    /// report states.
    Hardware,
    /// AV1 by rav1e, any machine, no reordering: for runs at a small size.
    Software,
    /// Nothing encoded: each picture recorded, for tests of the film's
    /// bookkeeping.
    Recorder(Recorder),
}

impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Auto => "Auto",
            Self::Hardware => "Hardware",
            Self::Software => "Software",
            Self::Recorder(_) => "Recorder",
        })
    }
}

/// What the run's film is made with.
#[derive(Debug, Clone)]
pub struct EncodeSettings {
    /// Where `frames.mp4` is written.
    pub film: PathBuf,
    /// The frames' size, pixels: the viewport drawn.
    pub size: (u32, u32),
    /// The tape's wall frame period, exact: the film's frame rate.
    pub period: Period,
    pub encoder: Encoder,
    /// The constant quantiser on the encoder's own scale. Left out: H.264
    /// [`H264_QUANTISER`], AV1 rav1e's own default.
    pub quantiser: Option<u8>,
    /// Frames between two key frames. Left out: one key frame a second of
    /// the period.
    pub gop: Option<u32>,
    pub placeholder: [u8; 3],
    /// Threads the conversion of a frame to the encoder's planes is split
    /// over. Left out: half the machine's, at most four (a 4K frame in about
    /// 3 ms on an M-series Mac).
    pub threads: Option<usize>,
    /// The readback buffer's bound, bytes: the runner's, from its machine.
    pub readback_bytes_max: u64,
    /// The hardware session asked to favour latency (`RealTime`).
    pub real_time: bool,
}

/// What the encoders did, read once the run is over.
#[derive(Debug, Clone, Default)]
pub struct Reports {
    /// The run's film, once its sink is finished.
    pub run: Arc<Mutex<Option<LiveReport>>>,
    /// Each probe encoder of the pre-roll.
    pub probes: Arc<Mutex<Vec<LiveReport>>>,
}

impl Reports {
    pub fn run(&self) -> Option<LiveReport> {
        self.run.lock().ok().and_then(|run| run.clone())
    }
}

impl EncodeSettings {
    /// The film at `film` of frames of `size` drawn every `period`, the
    /// readback buffer bounded at `readback_bytes_max`; every other setting
    /// its default.
    pub fn new(
        film: impl Into<PathBuf>,
        size: (u32, u32),
        period: Period,
        readback_bytes_max: u64,
    ) -> Self {
        Self {
            film: film.into(),
            size,
            period,
            encoder: Encoder::Auto,
            quantiser: None,
            gop: None,
            placeholder: PLACEHOLDER,
            threads: None,
            readback_bytes_max,
            real_time: true,
        }
    }

    /// The encoder this machine gives `Auto`.
    pub fn resolved(&self) -> Encoder {
        match &self.encoder {
            Encoder::Auto if HARDWARE => Encoder::Hardware,
            Encoder::Auto => Encoder::Software,
            other => other.clone(),
        }
    }

    /// The live encode's settings, for `encoder`.
    pub fn spec(&self, encoder: &Encoder) -> LiveSpec {
        let threads = self.threads.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get() / 2)
                .clamp(1, 4)
        });
        LiveSpec {
            size: self.size,
            period: self.period,
            gop: self.gop.unwrap_or_else(|| LiveSpec::gop_of(self.period)),
            quantiser: self.quantiser.unwrap_or(match encoder {
                Encoder::Software => av1_default_quantiser(),
                Encoder::Recorder(_) => 0,
                Encoder::Auto | Encoder::Hardware => H264_QUANTISER,
            }),
            placeholder: self.placeholder,
            threads,
        }
    }

    /// An encoder opened now, into `output`.
    pub fn open(&self, output: Output) -> LiveEncoder {
        let encoder = self.resolved();
        // A recorder writes no stream a film can hold.
        let output = match encoder {
            Encoder::Recorder(_) => Output::Discard,
            _ => output,
        };
        let spec = self.spec(&encoder);
        let backend: Result<Box<dyn LiveBackend>, (&'static str, String)> = match encoder {
            Encoder::Recorder(recorder) => Ok(Box::new(recorder)),
            Encoder::Software => Av1Live::open(&spec)
                .map(|b| Box::new(b) as Box<dyn LiveBackend>)
                .map_err(|why| ("av1", why)),
            Encoder::Hardware | Encoder::Auto => hardware(&spec, self.real_time),
        };
        match backend {
            Ok(backend) => LiveEncoder::open(spec, backend, output),
            Err((codec, why)) => LiveEncoder::failed(spec, codec, why),
        }
    }

    /// The viewer's capture settings: the run's film, the probes' encoder,
    /// and where their reports are read.
    pub fn capture(&self) -> (CaptureSettings, Reports) {
        let reports = Reports::default();
        let settings = self.clone();
        let made = reports.clone();
        let capture = CaptureSettings::new(self.readback_bytes_max, move |role| {
            let (output, report) = match role {
                SinkRole::Probe => (Output::Discard, Kept::Probe(Arc::clone(&made.probes))),
                SinkRole::Run => (
                    Output::File(settings.film.clone()),
                    Kept::Run(Arc::clone(&made.run)),
                ),
            };
            Box::new(EncoderSink {
                encoder: settings.open(output),
                report,
            }) as Box<dyn FrameSink>
        });
        (capture, reports)
    }
}

#[cfg(target_os = "macos")]
fn hardware(
    spec: &LiveSpec,
    real_time: bool,
) -> Result<Box<dyn LiveBackend>, (&'static str, String)> {
    tuile_film_native::videotoolbox::VtLive::open(spec, real_time)
        .map(|b| Box::new(b) as Box<dyn LiveBackend>)
        .map_err(|why| ("h264", why))
}

#[cfg(all(target_os = "linux", feature = "nvenc"))]
fn hardware(
    spec: &LiveSpec,
    _real_time: bool,
) -> Result<Box<dyn LiveBackend>, (&'static str, String)> {
    tuile_film_native::nvenc::NvencLive::open(spec)
        .map(|b| Box::new(b) as Box<dyn LiveBackend>)
        .map_err(|why| ("h264", why))
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "nvenc"))))]
fn hardware(
    _spec: &LiveSpec,
    _real_time: bool,
) -> Result<Box<dyn LiveBackend>, (&'static str, String)> {
    Err((
        "h264",
        "no hardware encoder is bound on this platform yet".into(),
    ))
}

/// Where a sink's report goes when it is finished.
enum Kept {
    Probe(Arc<Mutex<Vec<LiveReport>>>),
    Run(Arc<Mutex<Option<LiveReport>>>),
}

/// The run's sink: a live encoder. See the module.
pub struct EncoderSink {
    encoder: LiveEncoder,
    report: Kept,
}

impl FrameSink for EncoderSink {
    fn accept(&mut self, frame: u64, rgba: &[u8], size: (u32, u32)) {
        self.encoder.picture(frame, rgba, size);
    }

    fn missed(&mut self, frame: u64) {
        self.encoder.gap(frame);
    }

    fn finish(&mut self) {
        let report = self.encoder.finish();
        match &self.report {
            Kept::Probe(probes) => {
                if let Ok(mut probes) = probes.lock() {
                    probes.push(report);
                }
            }
            Kept::Run(run) => {
                if let Ok(mut run) = run.lock() {
                    *run = Some(report);
                }
            }
        }
    }
}

/// Where the encoder's report and the capture's verdict disagree, or the
/// encoder went wrong: empty when the film holds every drawn frame at its
/// index, the captured ones encoded and the others a placeholder each.
pub fn agree(report: &LiveReport, verdict: &CaptureVerdict) -> Vec<String> {
    disagreements(
        report,
        verdict.frames_drawn,
        verdict.frames_captured,
        verdict.frames_refused + verdict.frames_lost,
    )
}

fn disagreements(report: &LiveReport, drawn: u64, captured: u64, missed: u64) -> Vec<String> {
    let mut out: Vec<String> = report
        .errors
        .iter()
        .map(|e| format!("the encoder: {e}"))
        .collect();
    if report.pictures != captured {
        out.push(format!(
            "{} pictures encoded, {captured} frames captured",
            report.pictures
        ));
    }
    if report.placeholders.len() as u64 != missed {
        out.push(format!(
            "{} placeholders, {missed} frames refused or lost",
            report.placeholders.len()
        ));
    }
    if report.samples != drawn {
        out.push(format!(
            "{} samples in the film, {drawn} frames drawn",
            report.samples
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_film_native::live::Spread;

    fn report(pictures: u64, placeholders: Vec<u64>, samples: u64) -> LiveReport {
        LiveReport {
            codec: "none",
            backend: "recorder",
            size: (2, 2),
            period: Period::new(1, 60).expect("period"),
            gop: 60,
            quantiser: 0,
            colour: tuile_film_native::live::BT709,
            placeholder: PLACEHOLDER,
            pictures,
            placeholders,
            samples,
            bytes: 0,
            path: None,
            errors: Vec::new(),
            latency: Spread::default(),
            call: Spread::default(),
        }
    }

    /// The encoder's counts are the verdict's, or the run says so.
    #[test]
    fn the_encoder_s_counts_must_be_the_verdict_s() {
        assert!(disagreements(&report(8, vec![3, 5], 10), 10, 8, 2).is_empty());
        assert_eq!(disagreements(&report(7, vec![3, 5], 10), 10, 8, 2).len(), 1);
        assert_eq!(disagreements(&report(8, vec![3], 10), 10, 8, 2).len(), 1);
        assert_eq!(disagreements(&report(8, vec![3, 5], 9), 10, 8, 2).len(), 1);
        let mut failed = report(8, vec![3, 5], 10);
        failed.errors.push("broke".into());
        assert_eq!(disagreements(&failed, 10, 8, 2).len(), 1);
    }

    /// Left to itself, one key frame a second of the tape, and the codec's
    /// own quantiser scale.
    #[test]
    fn the_defaults_are_derived_from_the_period_and_the_codec() {
        let settings = EncodeSettings::new(
            "frames.mp4",
            (64, 32),
            Period::new(1, 60).expect("period"),
            1 << 20,
        );
        let hardware = settings.spec(&Encoder::Hardware);
        assert_eq!((hardware.gop, hardware.quantiser), (60, H264_QUANTISER));
        let software = settings.spec(&Encoder::Software);
        assert_eq!(software.quantiser, av1_default_quantiser());
        let slow = EncodeSettings {
            period: Period::new(1001, 30_000).expect("period"),
            ..settings
        };
        assert_eq!(slow.spec(&Encoder::Software).gop, 30);
    }
}
