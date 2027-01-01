// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film encoded while it is drawn: pictures pushed one at a time, by
//! their index, and a gap told in place of a picture that never came.
//!
//! This is the encoder of a run that captures what it draws (the flight
//! bench): it knows nothing of a viewer. It is handed tightly packed RGBA
//! pictures, sRGB, in index order, and it holds one rule above every other:
//! **sample `n` of the film is picture `n`**. A picture that never came is
//! told with [`LiveEncoder::gap`], and a constant picture of a stated colour
//! is encoded in its place ([`LiveSpec::placeholder`]). Repeating the previous
//! picture would read as a render that froze, and leaving the sample out
//! would shift every later one; the colour says "no picture here", and the
//! report lists every index it stands at ([`LiveReport::placeholders`]).
//!
//! The encode itself is a [`LiveBackend`]: the Mac's encoder
//! (`crate::videotoolbox::VtLive`, H.264 with no reordering), AV1 by rav1e
//! ([`Av1Live`], any machine, no reordering), or [`Recorder`], which encodes
//! nothing and records what it was handed. The pictures are converted to
//! the planes the backends take ([`crate::encode::rgba_to_i420`]: BT.709,
//! limited range, as the film's own encoders are handed them) on the
//! caller's thread.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rav1e::prelude::*;
use tuile_mp4::film::{Entry, FilmWriter, Period};
use tuile_mp4::{annex_b_to_avcc, nal_units};

use crate::encode::{rgba_to_i420, Encoded};

/// What a live encode is opened with.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSpec {
    /// Pixels, both even.
    pub size: (u32, u32),
    /// The time between two pictures, an exact fraction of a second: the
    /// film's timescale and every sample's duration.
    pub period: Period,
    /// Pictures between two key frames: picture `n` is a key frame when
    /// `n % gop == 0`.
    pub gop: u32,
    /// The constant quantiser, on the backend's own scale (H.264's 0–51,
    /// AV1's quantiser index 0–255).
    pub quantiser: u8,
    /// The colour of the picture encoded where a picture never came, sRGB.
    pub placeholder: [u8; 3],
    /// Threads the RGBA → planes conversion is split over.
    pub threads: usize,
}

impl LiveSpec {
    /// One key frame a second of `period`, at least one picture apart.
    pub fn gop_of(period: Period) -> u32 {
        let per_second = f64::from(period.den) / f64::from(period.num.max(1));
        (per_second.round() as u32).max(1)
    }
}

/// One picture out of a backend, in decoding order.
pub struct Packet {
    /// The sample's bytes as the film holds them: length-prefixed NAL units
    /// (H.264), a temporal unit without its delimiter (AV1), or anything a
    /// backend that writes no stream chooses.
    pub data: Vec<u8>,
    pub key: bool,
    /// The picture's index, as the backend says it.
    pub shown: u64,
    /// The film's sample entry, made from this picture's parameter sets or
    /// sequence header; at least on the first packet of a stream that a film
    /// can be written from.
    pub entry: Option<Entry>,
    /// When the backend had the picture encoded.
    pub done: Instant,
}

/// An H.264 encoder's Annex B pictures as a live film's packets: length
/// prefixes for the film, and the sample entry, made from the parameter sets
/// of the first picture, on the first packet.
pub struct H264Samples {
    size: (u16, u16),
    described: bool,
}

impl H264Samples {
    pub fn new(size: (usize, usize)) -> Result<Self, String> {
        let side = |v: usize| u16::try_from(v).map_err(|e| e.to_string());
        Ok(Self {
            size: (side(size.0)?, side(size.1)?),
            described: false,
        })
    }

    pub fn packet(&mut self, picture: Encoded) -> Result<Packet, String> {
        let entry = if self.described {
            None
        } else {
            let units = nal_units(&picture.data);
            let of = |kind: u8| {
                units
                    .iter()
                    .find(|u| u.first().is_some_and(|b| b & 0x1f == kind))
            };
            let (sps, pps) = of(7)
                .zip(of(8))
                .ok_or("the first H.264 picture carries no parameter sets")?;
            self.described = true;
            Some(
                tuile_mp4::film::avc1(self.size.0, self.size.1, sps, pps)
                    .map_err(|e| e.to_string())?,
            )
        };
        Ok(Packet {
            data: annex_b_to_avcc(&picture.data),
            key: picture.key,
            shown: picture.shown,
            entry,
            done: Instant::now(),
        })
    }
}

/// An encoder a live film is written with: pictures in by index, packets
/// out in decoding order. An NVIDIA card's is `crate::nvenc::NvencLive`.
pub trait LiveBackend: Send {
    /// The codec the packets are in: `"h264"`, `"av1"`, or `"none"`.
    fn codec(&self) -> &'static str;
    /// Which encoder it is.
    fn name(&self) -> &'static str;
    /// Picture `n`, planar 4:2:0 (I420) at the spec's size; a key frame
    /// when `key`.
    fn picture(&mut self, n: u64, i420: &[u8], key: bool) -> Result<(), String>;
    /// The packets ready since the last call, without waiting.
    fn ready(&mut self) -> Result<Vec<Packet>, String>;
    /// Every packet still held: the end of the stream.
    fn finish(&mut self) -> Result<Vec<Packet>, String>;
}

/// Where a live film goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// An mp4 at this path, laid out for a viewer when finished.
    File(PathBuf),
    /// Nowhere: the packets are counted and dropped (an encoder warmed and
    /// timed, the run's pre-roll).
    Discard,
}

/// Percentiles of a list of microseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spread {
    pub p50_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub count: u64,
}

impl Spread {
    pub fn of(values: &[u64]) -> Self {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let at = |q: f64| {
            if sorted.is_empty() {
                return 0;
            }
            let rank = (q * sorted.len() as f64).ceil() as usize;
            sorted[rank.clamp(1, sorted.len()) - 1]
        };
        Self {
            p50_us: at(0.5),
            p99_us: at(0.99),
            max_us: sorted.last().copied().unwrap_or(0),
            count: sorted.len() as u64,
        }
    }
}

/// What a live encode did: the settings that shaped it, and its counts.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveReport {
    pub codec: &'static str,
    pub backend: &'static str,
    pub size: (u32, u32),
    pub period: Period,
    pub gop: u32,
    pub quantiser: u8,
    /// `[primaries, transfer, matrix]` code points of ITU-T H.273, and
    /// whether the range is full: what the stream and the film say.
    pub colour: ([u8; 3], bool),
    pub placeholder: [u8; 3],
    /// Pictures handed in and encoded.
    pub pictures: u64,
    /// Every index a placeholder was encoded at, in order.
    pub placeholders: Vec<u64>,
    /// Packets the backend gave back: the film's samples.
    pub samples: u64,
    /// Bytes of those packets.
    pub bytes: u64,
    /// The film, when one was written.
    pub path: Option<PathBuf>,
    /// What went wrong; empty for a film whose sample `n` is picture `n`.
    pub errors: Vec<String>,
    /// From a picture's hand-in to its packet, per picture.
    pub latency: Spread,
    /// What each hand-in cost the caller's thread: the conversion, the
    /// backend's call, the packets written.
    pub call: Spread,
}

impl LiveReport {
    /// Every index from 0 is in the film once, in order, and nothing went
    /// wrong.
    pub fn whole(&self) -> bool {
        self.errors.is_empty() && self.samples == self.pictures + self.placeholders.len() as u64
    }
}

/// The colour every film the renderer makes says it is: BT.709 primaries,
/// transfer and matrix, limited range (`tuile_mp4::film::bt709`).
pub const BT709: ([u8; 3], bool) = ([1, 1, 1], false);

/// A live film being encoded: see the module.
pub struct LiveEncoder {
    spec: LiveSpec,
    backend: Box<dyn LiveBackend>,
    output: Output,
    writer: Option<FilmWriter>,
    placeholder: Vec<u8>,
    /// The next index expected in, and the next expected out.
    next_in: u64,
    next_out: u64,
    handed: VecDeque<(u64, Instant)>,
    latencies: Vec<u64>,
    calls: Vec<u64>,
    report: LiveReport,
    stopped: bool,
}

impl LiveEncoder {
    /// A live film of `spec` by `backend`, into `output`.
    pub fn open(spec: LiveSpec, backend: Box<dyn LiveBackend>, output: Output) -> Self {
        let (w, h) = spec.size;
        let mut errors = Vec::new();
        if w == 0 || h == 0 || w % 2 == 1 || h % 2 == 1 {
            errors.push(format!("a {w}×{h} picture: both sides must be even"));
        }
        let rgba: Vec<u8> = (0..u64::from(w) * u64::from(h))
            .flat_map(|_| {
                [
                    spec.placeholder[0],
                    spec.placeholder[1],
                    spec.placeholder[2],
                    255,
                ]
            })
            .collect();
        let placeholder = rgba_to_i420(&rgba, (w, h), spec.threads);
        let report = LiveReport {
            codec: backend.codec(),
            backend: backend.name(),
            size: spec.size,
            period: spec.period,
            gop: spec.gop,
            quantiser: spec.quantiser,
            colour: BT709,
            placeholder: spec.placeholder,
            pictures: 0,
            placeholders: Vec::new(),
            samples: 0,
            bytes: 0,
            path: match &output {
                Output::File(path) => Some(path.clone()),
                Output::Discard => None,
            },
            errors,
            latency: Spread::default(),
            call: Spread::default(),
        };
        let stopped = !report.errors.is_empty();
        Self {
            spec,
            backend,
            output,
            writer: None,
            placeholder,
            next_in: 0,
            next_out: 0,
            handed: VecDeque::new(),
            latencies: Vec::new(),
            calls: Vec::new(),
            report,
            stopped,
        }
    }

    /// A backend that failed to open: every picture is counted as not
    /// encoded, and the report says why.
    pub fn failed(spec: LiveSpec, codec: &'static str, why: String) -> Self {
        let mut encoder = Self::open(spec, Box::new(Recorder::default()), Output::Discard);
        encoder.report.codec = codec;
        encoder.report.backend = "none";
        encoder.report.errors.push(why);
        encoder.stopped = true;
        encoder
    }

    /// Picture `n`, `rgba` of `size` pixels.
    pub fn picture(&mut self, n: u64, rgba: &[u8], size: (u32, u32)) {
        let began = Instant::now();
        if self.stopped {
            return;
        }
        if size != self.spec.size || rgba.len() as u64 != u64::from(size.0) * u64::from(size.1) * 4
        {
            self.fail(format!(
                "picture {n}: {}×{} ({} bytes), the film is {}×{}",
                size.0,
                size.1,
                rgba.len(),
                self.spec.size.0,
                self.spec.size.1
            ));
            return;
        }
        if !self.up_to(n) {
            return;
        }
        let i420 = rgba_to_i420(rgba, size, self.spec.threads);
        if self.hand(n, &i420) {
            self.report.pictures += 1;
        }
        self.calls.push(began.elapsed().as_micros() as u64);
    }

    /// Picture `n` never came: a placeholder in its place.
    pub fn gap(&mut self, n: u64) {
        if self.stopped || !self.up_to(n) {
            return;
        }
        let placeholder = std::mem::take(&mut self.placeholder);
        if self.hand(n, &placeholder) {
            self.report.placeholders.push(n);
        }
        self.placeholder = placeholder;
    }

    /// The end of the film: what the backend still holds, the film laid
    /// out, and the report.
    pub fn finish(&mut self) -> LiveReport {
        if !self.stopped {
            match self.backend.finish() {
                Ok(packets) => self.write(packets),
                Err(why) => self.fail(why),
            }
        }
        self.stopped = true;
        if let Some(writer) = self.writer.take() {
            if let Err(e) = writer.finish() {
                self.report.errors.push(format!("the film: {e}"));
            }
        } else if matches!(self.output, Output::File(_)) && self.report.samples > 0 {
            self.report
                .errors
                .push("the backend gave no stream description: no film".into());
        }
        if !self.handed.is_empty() {
            self.report.errors.push(format!(
                "{} pictures handed in never came out",
                self.handed.len()
            ));
            self.handed.clear();
        }
        self.report.latency = Spread::of(&self.latencies);
        self.report.call = Spread::of(&self.calls);
        self.report.clone()
    }

    /// The indices before `n` that were never told: placeholders too, and
    /// an error, since the caller broke the order. `false` when `n` is
    /// behind.
    fn up_to(&mut self, n: u64) -> bool {
        if n < self.next_in {
            self.fail(format!(
                "picture {n} after picture {}: out of order",
                self.next_in - 1
            ));
            return false;
        }
        if n > self.next_in {
            self.report.errors.push(format!(
                "pictures {} to {} were neither given nor told missing",
                self.next_in,
                n - 1
            ));
            // Bounded by the indices missing, whatever a gap does: never a
            // loop that waits on the next index to move.
            for missing in self.next_in..n {
                if self.stopped {
                    break;
                }
                self.gap(missing);
            }
        }
        !self.stopped
    }

    fn hand(&mut self, n: u64, i420: &[u8]) -> bool {
        let key = n.is_multiple_of(u64::from(self.spec.gop.max(1)));
        self.handed.push_back((n, Instant::now()));
        self.next_in = n + 1;
        if let Err(why) = self.backend.picture(n, i420, key) {
            self.fail(why);
            return false;
        }
        match self.backend.ready() {
            Ok(packets) => self.write(packets),
            Err(why) => self.fail(why),
        }
        true
    }

    fn write(&mut self, packets: Vec<Packet>) {
        for packet in packets {
            if packet.shown != self.next_out {
                self.fail(format!(
                    "the encoder gave picture {} where picture {} was due",
                    packet.shown, self.next_out
                ));
                return;
            }
            self.next_out += 1;
            if let Some((n, at)) = self.handed.pop_front() {
                debug_assert_eq!(n, packet.shown);
                self.latencies
                    .push(packet.done.saturating_duration_since(at).as_micros() as u64);
            }
            self.report.samples += 1;
            self.report.bytes += packet.data.len() as u64;
            let Output::File(path) = &self.output else {
                continue;
            };
            if self.writer.is_none() {
                let Some(entry) = packet.entry else {
                    self.fail("the first packet carries no stream description".into());
                    return;
                };
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                match FilmWriter::create_timed(path, entry, self.spec.period) {
                    Ok(writer) => self.writer = Some(writer),
                    Err(e) => {
                        self.fail(format!("the film: {e}"));
                        return;
                    }
                }
            }
            if let Some(writer) = self.writer.as_mut() {
                if let Err(e) = writer.push(&packet.data, packet.key, packet.shown) {
                    self.fail(format!("the film: {e}"));
                    return;
                }
            }
        }
    }

    fn fail(&mut self, why: String) {
        self.report.errors.push(why);
        self.stopped = true;
    }
}

/// What a [`Recorder`] was handed: each picture's index, a digest of its
/// planes, and whether it was asked to be a key frame.
pub type Handed = Arc<Mutex<Vec<(u64, u64, bool)>>>;

/// A backend that encodes nothing: it records each picture it is handed
/// and gives one packet back for it, tagged with its index. What proves the
/// bookkeeping of a live film without an encoder.
#[derive(Default, Clone)]
pub struct Recorder {
    pub handed: Handed,
    waiting: Vec<u64>,
}

/// The digest a [`Recorder`] keeps of a picture's planes.
pub fn digest(planes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    planes.hash(&mut hasher);
    hasher.finish()
}

impl LiveBackend for Recorder {
    fn codec(&self) -> &'static str {
        "none"
    }
    fn name(&self) -> &'static str {
        "recorder"
    }
    fn picture(&mut self, n: u64, i420: &[u8], key: bool) -> Result<(), String> {
        self.handed
            .lock()
            .map_err(|_| "a poisoned record")?
            .push((n, digest(i420), key));
        self.waiting.push(n);
        Ok(())
    }
    fn ready(&mut self) -> Result<Vec<Packet>, String> {
        let done = Instant::now();
        Ok(self
            .waiting
            .drain(..)
            .map(|n| Packet {
                data: n.to_le_bytes().to_vec(),
                key: false,
                shown: n,
                entry: None,
                done,
            })
            .collect())
    }
    fn finish(&mut self) -> Result<Vec<Packet>, String> {
        self.ready()
    }
}

/// AV1 by rav1e, on the caller's thread: no reordering (low latency), key
/// frames at the GOP's pictures only (no scene detection), a constant
/// quantiser. Pure Rust: the encoder of a machine with no card, for runs at
/// a small size.
pub struct Av1Live {
    ctx: Context<u8>,
    size: (usize, usize),
    entry: Option<Entry>,
}

/// rav1e's own default quantiser index (0–255): the AV1 path's constant
/// quantiser when none is asked for.
pub fn av1_default_quantiser() -> u8 {
    EncoderConfig::default().quantizer.min(255) as u8
}

impl Av1Live {
    pub fn open(spec: &LiveSpec) -> Result<Self, String> {
        let (w, h) = (spec.size.0 as usize, spec.size.1 as usize);
        let mut enc = EncoderConfig::with_speed_preset(10);
        enc.width = w;
        enc.height = h;
        enc.bit_depth = 8;
        enc.chroma_sampling = ChromaSampling::Cs420;
        enc.pixel_range = PixelRange::Limited;
        // As the film's AV1 says it (`crate::sink::Av1Film`).
        enc.color_description = Some(ColorDescription {
            color_primaries: ColorPrimaries::BT709,
            transfer_characteristics: TransferCharacteristics::BT709,
            matrix_coefficients: MatrixCoefficients::BT709,
        });
        enc.time_base = Rational::new(u64::from(spec.period.num), u64::from(spec.period.den));
        // No bitrate: the quantiser is constant.
        enc.bitrate = 0;
        enc.quantizer = usize::from(spec.quantiser);
        enc.low_latency = true;
        enc.speed_settings.rdo_lookahead_frames = 1;
        enc.speed_settings.scene_detection_mode = SceneDetectionSpeed::None;
        enc.min_key_frame_interval = u64::from(spec.gop.max(1));
        enc.max_key_frame_interval = u64::from(spec.gop.max(1));
        enc.tiles = if w * h >= 1280 * 720 { 8 } else { 2 };
        let ctx: Context<u8> = Config::new()
            .with_encoder_config(enc)
            .with_threads(0)
            .new_context()
            .map_err(|e| format!("AV1 encoder: {e:?}"))?;
        let entry = tuile_mp4::film::av01(
            u16::try_from(w).map_err(|e| e.to_string())?,
            u16::try_from(h).map_err(|e| e.to_string())?,
            &ctx.container_sequence_header(),
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            ctx,
            size: (w, h),
            entry: Some(entry),
        })
    }

    fn drain(&mut self) -> Result<Vec<Packet>, String> {
        let mut out = Vec::new();
        loop {
            match self.ctx.receive_packet() {
                Ok(packet) => {
                    let data = packet.data.as_slice();
                    out.push(Packet {
                        // A sample does not carry the temporal delimiter
                        // the encoder heads each unit with.
                        data: data.strip_prefix(&[0x12, 0x00]).unwrap_or(data).to_vec(),
                        key: packet.frame_type == FrameType::KEY,
                        shown: packet.input_frameno,
                        entry: self.entry.take(),
                        done: Instant::now(),
                    });
                }
                Err(EncoderStatus::Encoded) => continue,
                Err(EncoderStatus::NeedMoreData | EncoderStatus::LimitReached) => return Ok(out),
                Err(e) => return Err(format!("AV1 encoder: {e:?}")),
            }
        }
    }
}

impl LiveBackend for Av1Live {
    fn codec(&self) -> &'static str {
        "av1"
    }
    fn name(&self) -> &'static str {
        "rav1e"
    }
    fn picture(&mut self, _n: u64, i420: &[u8], key: bool) -> Result<(), String> {
        let (w, h) = self.size;
        let (luma, chroma) = (w * h, (w / 2) * (h / 2));
        if i420.len() != luma + 2 * chroma {
            return Err(format!(
                "a {w}×{h} I420 picture is not {} bytes",
                i420.len()
            ));
        }
        let mut frame = self.ctx.new_frame();
        frame.planes[0].copy_from_raw_u8(&i420[..luma], w, 1);
        frame.planes[1].copy_from_raw_u8(&i420[luma..luma + chroma], w / 2, 1);
        frame.planes[2].copy_from_raw_u8(&i420[luma + chroma..], w / 2, 1);
        let params = FrameParameters {
            frame_type_override: if key {
                FrameTypeOverride::Key
            } else {
                FrameTypeOverride::No
            },
            opaque: None,
            t35_metadata: Box::new([]),
        };
        self.ctx
            .send_frame((frame, params))
            .map_err(|e| format!("AV1 encoder: {e:?}"))
    }
    fn ready(&mut self) -> Result<Vec<Packet>, String> {
        self.drain()
    }
    fn finish(&mut self) -> Result<Vec<Packet>, String> {
        self.ctx.flush();
        self.drain()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(size: (u32, u32), gop: u32) -> LiveSpec {
        LiveSpec {
            size,
            period: Period::new(1, 30).expect("a period"),
            gop,
            quantiser: av1_default_quantiser(),
            placeholder: [255, 0, 255],
            threads: 2,
        }
    }

    /// A picture whose every pixel says its index.
    fn picture(n: u64, (w, h): (u32, u32)) -> Vec<u8> {
        let v = (n * 37 % 200) as u8 + 20;
        (0..w * h).flat_map(|_| [v, 255 - v, v / 2, 255]).collect()
    }

    /// **Sample `n` is picture `n`**: every index handed in once, in order,
    /// a gap a placeholder at its own index, and the key frames where the
    /// GOP says.
    #[test]
    fn each_index_is_handed_once_in_order_and_a_gap_is_a_placeholder() {
        let size = (16, 8);
        let recorder = Recorder::default();
        let handed = Arc::clone(&recorder.handed);
        let mut live = LiveEncoder::open(spec(size, 4), Box::new(recorder), Output::Discard);
        for n in 0..10u64 {
            if n == 3 || n == 7 {
                live.gap(n);
            } else {
                live.picture(n, &picture(n, size), size);
            }
        }
        let report = live.finish();
        assert!(report.whole(), "{report:?}");
        assert_eq!(report.samples, 10);
        assert_eq!(report.pictures, 8);
        assert_eq!(report.placeholders, [3, 7]);
        let handed = handed.lock().expect("record").clone();
        assert_eq!(
            handed.iter().map(|h| h.0).collect::<Vec<_>>(),
            (0..10).collect::<Vec<_>>()
        );
        let placeholder: Vec<u8> = (0..size.0 * size.1)
            .flat_map(|_| [255, 0, 255, 255])
            .collect();
        let placeholder = digest(&rgba_to_i420(&placeholder, size, 1));
        for (n, d, key) in handed {
            let want = if n == 3 || n == 7 {
                placeholder
            } else {
                digest(&rgba_to_i420(&picture(n, size), size, 1))
            };
            assert_eq!(d, want, "picture {n}");
            assert_eq!(key, n.is_multiple_of(4), "picture {n}");
        }
    }

    /// **An encoder that holds its pictures still gives sample `n` picture
    /// `n`**: Annex B pictures handed back late become length-prefixed
    /// samples, the film described once, by the first picture's parameter
    /// sets, and a first picture without them is refused.
    #[test]
    fn annex_b_pictures_become_the_film_s_samples() {
        let sps: &[u8] = &[0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9];
        let pps: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb];
        let idr: &[u8] = &[0x65, 0x88, 0x80];
        let slice: &[u8] = &[0x41, 0x9a, 0x02];
        let stream = |units: &[&[u8]]| -> Vec<u8> {
            units
                .iter()
                .flat_map(|u| [&[0, 0, 0, 1][..], u].concat())
                .collect()
        };
        let picture = |data, shown: u64| Encoded {
            data,
            key: shown == 0,
            shown,
        };
        let mut samples = H264Samples::new((64, 32)).expect("samples");
        let first = samples
            .packet(picture(stream(&[sps, pps, idr]), 0))
            .expect("a packet");
        assert!(first.entry.is_some() && first.key);
        assert_eq!(first.shown, 0);
        let next = samples
            .packet(picture(stream(&[slice]), 1))
            .expect("a packet");
        assert!(next.entry.is_none() && !next.key);
        assert_eq!(next.shown, 1);
        assert_eq!(next.data, [&[0, 0, 0, 3][..], slice].concat());

        let mut late = H264Samples::new((64, 32)).expect("samples");
        assert!(late.packet(picture(stream(&[idr]), 0)).is_err());
    }

    /// An index skipped without a word is a placeholder too, and an error.
    #[test]
    fn an_index_never_told_is_filled_and_reported() {
        let size = (16, 8);
        let mut live = LiveEncoder::open(
            spec(size, 4),
            Box::new(Recorder::default()),
            Output::Discard,
        );
        live.picture(0, &picture(0, size), size);
        live.picture(2, &picture(2, size), size);
        let report = live.finish();
        assert_eq!(report.placeholders, [1]);
        assert_eq!(report.samples, 3);
        assert!(!report.whole(), "{report:?}");
    }

    /// rav1e hands its packets back in the order the pictures went in, each
    /// with its own input index, key frames on the GOP's pictures only, and
    /// the film holds one sample a picture with no reordering.
    #[test]
    fn the_software_encoder_gives_each_picture_back_at_its_own_index() {
        let size = (64, 32);
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("live.mp4");
        let spec = spec(size, 5);
        let backend = Av1Live::open(&spec).expect("opens");
        let mut live = LiveEncoder::open(spec, Box::new(backend), Output::File(path.clone()));
        for n in 0..12u64 {
            if n == 6 {
                live.gap(n);
            } else {
                live.picture(n, &picture(n, size), size);
            }
        }
        let report = live.finish();
        assert!(report.whole(), "{report:?}");
        assert_eq!((report.samples, report.codec), (12, "av1"));
        let mut file = std::fs::File::open(&path).expect("film");
        let track = tuile_mp4::film::read_track(&mut file)
            .expect("reads")
            .expect("a track");
        assert_eq!(track.samples.len(), 12);
        assert_eq!(track.start, 0, "an edit list: frames were reordered");
        assert!(track.samples.iter().all(|s| s.composition == 0));
        assert_eq!(
            track.samples.iter().map(|s| s.key).collect::<Vec<_>>(),
            (0..12).map(|n| n % 5 == 0).collect::<Vec<_>>()
        );
        assert_eq!(track.timescale % 30, 0);
        assert!(track
            .samples
            .iter()
            .all(|s| u64::from(s.duration) * 30 == u64::from(track.timescale)));
    }

    /// The packets' own input indices, straight from the encoder.
    #[test]
    fn rav1e_numbers_its_packets_by_the_picture_they_encode() {
        let size = (64, 32);
        let spec = spec(size, 4);
        let mut backend = Av1Live::open(&spec).expect("opens");
        let mut shown = Vec::new();
        for n in 0..9u64 {
            let i420 = rgba_to_i420(&picture(n, size), size, 1);
            backend
                .picture(n, &i420, n.is_multiple_of(4))
                .expect("takes");
            shown.extend(backend.ready().expect("ready").iter().map(|p| p.shown));
        }
        shown.extend(backend.finish().expect("ends").iter().map(|p| p.shown));
        assert_eq!(shown, (0..9).collect::<Vec<_>>());
    }
}
