// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Measures, not checks: the encoder's latency and throughput at the bench's
//! sizes, and what it costs a run's render. They print figures and assert
//! nothing about time; they run only when `TUILE_BENCH_MEASURE` is set, in a
//! release build on the machine to be measured:
//!
//! ```text
//! TUILE_BENCH_MEASURE=1 cargo test --release -p tuile-bench-run --test measure -- --nocapture --test-threads 1
//! ```

mod common;

use std::time::{Duration, Instant};

use common::{run, settings, Flight};
use tuile_bench_run::Encoder;
use tuile_film_native::live::{Output, Spread};
use tuile_viewer::control::{CaptureSettings, Pace};

fn wanted() -> bool {
    std::env::var_os("TUILE_BENCH_MEASURE").is_some()
}

/// Eight RGBA pictures of ground-like noise that drifts, cycled: as hard to
/// compress as terrain seen from low, never one picture repeated.
fn pictures((w, h): (u32, u32)) -> Vec<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let field: Vec<u8> = (0..(w + 64) * h).map(|_| (next() % 200) as u8).collect();
    (0..8)
        .map(|f| {
            let mut rgba = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                for x in 0..w {
                    let v = field[y * (w + 64) + x + 8 * f];
                    let smooth = ((x + y + 16 * f) / 8 % 64) as u8;
                    rgba.extend([v / 2 + smooth, v / 3 + smooth + 40, v / 4 + 30, 255]);
                }
            }
            rgba
        })
        .collect()
}

/// `frames` pictures into a live encoder of `encoder`, one every `period`
/// when paced, else as fast as it takes them; what it reports, and the
/// pictures a second it held.
fn encode(size: (u32, u32), encoder: Encoder, frames: u64, paced: bool) {
    let dir = tempfile::tempdir().expect("dir");
    let flight = Flight {
        size,
        per_second: 60,
        ..Flight::SMALL
    };
    let settings = settings(dir.path(), &flight, encoder);
    let pictures = pictures(size);
    // As the run makes it: opened before its first picture.
    let mut live = settings.open(Output::File(settings.film.clone()));
    let period = Duration::from_secs_f64(1.0 / 60.0);
    let began = Instant::now();
    for n in 0..frames {
        if paced {
            let due = began + period * n as u32;
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        live.picture(n, &pictures[n as usize % pictures.len()], size);
    }
    let report = live.finish();
    let seconds = began.elapsed().as_secs_f64();
    println!(
        "MEASURE encoder {:?} {}x{} {} frames {}: backend {} q{} gop {}; latency p50 {} p99 {} max {} us; \
         call p50 {} p99 {} max {} us; {:.1} pictures/s; {:.0} bytes/frame; whole {} {:?}",
        settings.encoder,
        size.0,
        size.1,
        frames,
        if paced { "paced at 60 Hz" } else { "unpaced" },
        report.backend,
        report.quantiser,
        report.gop,
        report.latency.p50_us,
        report.latency.p99_us,
        report.latency.max_us,
        report.call.p50_us,
        report.call.p99_us,
        report.call.max_us,
        frames as f64 / seconds,
        report.bytes as f64 / report.samples.max(1) as f64,
        report.whole(),
        report.errors,
    );
}

#[test]
fn the_encoder_alone_at_the_bench_s_sizes() {
    if !wanted() {
        return;
    }
    for size in [(1920, 1080), (3840, 2160)] {
        if cfg!(target_os = "macos") {
            encode(size, Encoder::Hardware, 600, true);
            encode(size, Encoder::Hardware, 600, false);
        }
    }
    encode((1920, 1080), Encoder::Software, 60, false);
}

/// The run's render, with the encoder as its sink and with a sink that
/// throws every frame away: the frame times side by side, the readback
/// buffer's slots and the verdict.
#[test]
fn a_run_s_render_with_the_encoder_and_without() {
    if !wanted() {
        return;
    }
    let encoders: &[Encoder] = if cfg!(target_os = "macos") {
        &[Encoder::Hardware]
    } else {
        &[Encoder::Software]
    };
    let flight = Flight {
        size: (1920, 1080),
        per_second: 60,
        poses: 600,
        // The period is the tape's: `common::tape` states it.
        pace: Pace::Wall(None),
        refresh_hz: 60.0,
    };
    for encoder in encoders.iter().cloned().map(Some).chain([None]) {
        let dir = tempfile::tempdir().expect("dir");
        let label = format!("{encoder:?}");
        let settings = settings(dir.path(), &flight, encoder.clone().unwrap_or_default());
        let discard = encoder.is_none();
        let bytes_max = settings.readback_bytes_max;
        let Some(ran) = run(dir.path(), flight, &settings, move |made| {
            if discard {
                CaptureSettings::discarding(bytes_max)
            } else {
                made
            }
        }) else {
            return;
        };
        let frame = Spread::of(&ran.frame_us);
        let v = &ran.verdict;
        println!(
            "MEASURE run {label} 1920x1080 wall 60 Hz: frames drawn {} captured {}; frame_us p50 {} p99 {} max {}; \
             capture_us p99 {} max {}; slots start {} end {} grown at {:?} high water {}; depth p99 {} us; \
             latency p99 {} max {} us; valid {} reasons {:?} unevaluated {:?}",
            v.frames_drawn,
            v.frames_captured,
            frame.p50_us,
            frame.p99_us,
            frame.max_us,
            v.capture_us_p99,
            v.capture_us_max,
            v.readback_slots_start,
            v.readback_slots,
            v.readback_grown_at,
            v.readback_high_water,
            v.depth.p99_us,
            v.latency.p99_us,
            v.latency.max_us,
            v.valid,
            v.reasons,
            v.unevaluated,
        );
        if let Some(report) = &ran.report {
            println!(
                "MEASURE run {label} encoder: latency p50 {} p99 {} max {} us; call p50 {} p99 {} max {} us; \
                 {:.0} bytes/frame; samples {}; agree {:?}",
                report.latency.p50_us,
                report.latency.p99_us,
                report.latency.max_us,
                report.call.p50_us,
                report.call.p99_us,
                report.call.max_us,
                report.bytes as f64 / report.samples.max(1) as f64,
                report.samples,
                tuile_bench_run::agree(report, v),
            );
        }
    }
}
