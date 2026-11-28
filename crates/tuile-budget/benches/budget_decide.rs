// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What one `decide` costs (A3), on the simulation's world:
//!
//! - `decide/still`: a converged still view, 484 tiles drawn, the
//!   same need every step, told as what changed (nothing): the steady
//!   state;
//! - `decide/still-full`: the same, the whole need told every step (a
//!   host with whole needs only, or a resynchronisation);
//! - `decide/motion`: the soak's tour, the step's `decide` alone timed;
//! - `decide/pressure`: the tour's orbit, looped, under memory pressure
//!   (`soak::pressure_profile`: over target on nearly every step, so the
//!   eviction order is walked every step), `decide` alone timed.
//!
//! - `diff/still`, `diff/motion`: the host's side of a delta step, the
//!   `NeedDelta::diff` the runtime (`tuile-core`'s `runtime.rs`) computes
//!   from the need it kept and the new one before each `decide`: on the
//!   still view, the same need again; on the tour, consecutive needs (for
//!   criterion, a fixed stretch of the tour, 10–70 s, recorded once, so
//!   that every build diffs the same pairs). The
//!   percentiles also report `decide + diff` per step, what a delta step
//!   costs the host in all, to compare with `decide` told the whole need.
//!
//! The simulation runs its budget alone here (`Sim::unchecked`): the check
//! against the recorded reference the tests run (`tests/reference/`) is
//! left out.
//!
//! Criterion gives the means; the percentiles are printed first
//! (`decide still: mean … p50 … p99 …`), from individually timed calls,
//! since a p99 is what a frame budget feels.
//!
//! `cargo bench -p tuile-budget --bench budget_decide`

#![allow(dead_code, unused_imports, clippy::unwrap_used, clippy::panic)]
// The simulation's modules come in whole, its counting allocator with them
// (never installed here: the bench times the system allocator).
#![allow(unsafe_code)]

#[path = "../tests/budget_sim/alloc.rs"]
mod alloc;
#[path = "../tests/budget_sim/detmath.rs"]
mod detmath;
#[path = "../tests/budget_sim/gpu.rs"]
mod gpu;
#[path = "../tests/budget_sim/net.rs"]
mod net;
#[path = "../tests/reference/mod.rs"]
mod reference;
/// No recorder here: the bench runs the budget unchecked.
const REFERENCE_RECORDERS: &[&[reference::Recorder]] = &[];
#[path = "../tests/budget_sim/rng.rs"]
mod rng;
#[path = "../tests/budget_sim/server.rs"]
mod server;
#[path = "../tests/budget_sim/soak.rs"]
mod soak;
#[path = "../tests/budget_sim/world.rs"]
mod world;

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, Criterion};
use tuile_budget::{Decisions, FrameInput, Micros, NeedDelta, NeedSet};

use server::{Profile, Sim};
use world::{Camera, SIDE};

/// Over the plain, 2 km up, looking east and 20° down: 484 tiles drawn.
fn still_camera() -> Camera {
    Camera {
        x: 0.6 * SIDE,
        y: 0.5 * SIDE,
        h: 2_000.0,
        heading: 0.0,
        pitch: 20f64.to_radians(),
    }
}

/// A desktop simulation converged on the still camera, and the need it
/// keeps asking.
fn converged() -> (Sim, NeedSet) {
    let mut sim = Sim::unchecked(Profile::desktop(), 7);
    let cam = still_camera();
    let mut need = NeedSet::new();
    while sim.now < Micros::from_secs(30) {
        need = sim.step(cam).0;
    }
    (sim, need)
}

/// One more step of the same need, `decide_into` alone (its decisions
/// written into `out`, the step before's, as the geometry server does):
/// told whole, or as what changed (nothing).
fn decide_still(sim: &mut Sim, need: &NeedSet, whole: bool, out: &mut Decisions) -> usize {
    static NOTHING: std::sync::OnceLock<NeedDelta> = std::sync::OnceLock::new();
    let nothing = NOTHING.get_or_init(NeedDelta::new);
    let input = if whole {
        FrameInput::new(sim.frame, sim.now, need)
    } else {
        FrameInput::from_delta(sim.frame, sim.now, nothing)
    }
    .with_presence(&sim.net.store);
    sim.budget
        .decide_into_with(input, need, out, |b, i, o| b.decide_into(i, o));
    sim.frame += 1;
    sim.now = sim.now.plus(sim.profile.dt);
    out.draw.items.len()
}

fn percentiles(name: &str, mut us: Vec<f64>, drawn: usize) {
    us.sort_by(f64::total_cmp);
    let at = |p: usize| us.get(us.len() * p / 100).copied().unwrap_or(0.0);
    let mean = us.iter().sum::<f64>() / us.len().max(1) as f64;
    eprintln!(
        "decide {name}: mean {mean:.1} µs, p50 {:.1} µs, p99 {:.1} µs, max {:.1} µs \
         ({} calls, {drawn} drawn)",
        at(50),
        at(99),
        us.last().copied().unwrap_or(0.0),
        us.len()
    );
}

/// The host's diff on the still view: the need it kept, and the same need
/// traversed again (an equal set, not the same one).
fn diff_still(delta: &mut NeedDelta, last: &NeedSet, need: &NeedSet) -> usize {
    delta.diff(last, need);
    delta.tiles()
}

/// The percentiles, from individually timed calls.
fn report() {
    for (name, whole) in [("still", false), ("still-full", true)] {
        let (mut sim, need) = converged();
        let mut out = Decisions::default();
        let mut drawn = 0;
        let mut us = Vec::with_capacity(2_000);
        for _ in 0..2_000 {
            let t = Instant::now();
            drawn = black_box(decide_still(&mut sim, &need, whole, &mut out));
            us.push(t.elapsed().as_secs_f64() * 1e6);
        }
        percentiles(name, us, drawn);
    }
    {
        let (mut sim, need) = converged();
        let again = need.clone();
        let mut delta = NeedDelta::new();
        let mut out = Decisions::default();
        let (mut diff, mut both) = (Vec::with_capacity(2_000), Vec::with_capacity(2_000));
        let mut drawn = 0;
        for _ in 0..2_000 {
            let t = Instant::now();
            black_box(diff_still(&mut delta, &need, &again));
            let d = t.elapsed().as_secs_f64() * 1e6;
            let t = Instant::now();
            drawn = black_box(decide_still(&mut sim, &need, false, &mut out));
            diff.push(d);
            both.push(d + t.elapsed().as_secs_f64() * 1e6);
        }
        percentiles_named("diff", "still", diff, drawn);
        percentiles_named("decide+diff", "still", both, drawn);
    }

    for (name, pressed) in [("motion", false), ("pressure", true)] {
        let mut sim = tour_sim(pressed);
        while sim.now < Micros::from_secs(240) {
            let t = sim.now.0 as f64 / 1e6;
            sim.step(camera(pressed, t));
        }
        let us: Vec<f64> = sim
            .decide_us
            .iter()
            .filter(|(t, _)| *t >= Micros::from_secs(10))
            .map(|(_, d)| *d)
            .collect();
        let drawn = sim.decide_allocs.iter().map(|a| a.drawn).max().unwrap_or(0);
        percentiles(name, us, drawn as usize);
        if !pressed {
            // The diff of each delta step, and its step's decide beside it.
            let decide: std::collections::BTreeMap<u64, f64> =
                sim.decide_us.iter().map(|(t, d)| (t.0, *d)).collect();
            let measured = sim
                .diff_us
                .iter()
                .filter(|(t, _, _)| *t >= Micros::from_secs(10));
            let diff: Vec<f64> = measured.clone().map(|(_, d, _)| *d).collect();

            let both: Vec<f64> = measured
                .map(|(t, d, _)| d + decide.get(&t.0).copied().unwrap_or(0.0))
                .collect();
            percentiles_named("diff", name, diff, drawn as usize);
            percentiles_named("decide+diff", name, both, drawn as usize);
        }
    }
}

fn percentiles_named(what: &str, name: &str, mut us: Vec<f64>, drawn: usize) {
    us.sort_by(f64::total_cmp);
    let at = |p: usize| us.get(us.len() * p / 100).copied().unwrap_or(0.0);
    let mean = us.iter().sum::<f64>() / us.len().max(1) as f64;
    eprintln!(
        "{what} {name}: mean {mean:.1} µs, p50 {:.1} µs, p99 {:.1} µs, max {:.1} µs \
         ({} calls, {drawn} drawn)",
        at(50),
        at(99),
        us.last().copied().unwrap_or(0.0),
        us.len()
    );
}

/// The tour's camera at `t`; under pressure, its orbit, looped
/// (`soak::pressure_tour`).
fn camera(pressed: bool, t: f64) -> world::Camera {
    if pressed {
        soak::pressure_tour(t)
    } else {
        soak::tour(t)
    }
}

/// The tour's simulation, under memory pressure or not.
fn tour_sim(pressed: bool) -> Sim {
    if !pressed {
        return Sim::unchecked(Profile::desktop(), 11);
    }
    let mut sim = Sim::unchecked(soak::pressure_profile(), 11);
    soak::under_pressure(&mut sim);
    sim
}

/// The tour's consecutive needs from `from` to `to`, in pairs.
fn tour_needs(from: Micros, to: Micros) -> Vec<(NeedSet, NeedSet)> {
    let mut sim = tour_sim(false);
    let mut last: Option<NeedSet> = None;
    let mut pairs = Vec::new();
    while sim.now < to {
        let t = sim.now.0 as f64 / 1e6;
        let need = sim.step(camera(false, t)).0;
        if sim.now > from {
            if let Some(l) = last.take() {
                pairs.push((l, need.clone()));
            }
        }
        last = Some(need);
    }
    pairs
}

fn bench(c: &mut Criterion) {
    report();
    let mut g = c.benchmark_group("decide");
    for (name, whole) in [("still", false), ("still-full", true)] {
        let (mut sim, need) = converged();
        let mut out = Decisions::default();
        g.bench_function(name, |b| {
            b.iter(|| black_box(decide_still(&mut sim, &need, whole, &mut out)))
        });
    }
    for (name, pressed) in [("motion", false), ("pressure", true)] {
        let mut sim = tour_sim(pressed);
        g.bench_function(name, |b| {
            b.iter_custom(|iters| {
                let mut total = Duration::ZERO;
                for _ in 0..iters {
                    let t = sim.now.0 as f64 / 1e6;
                    sim.step(camera(pressed, t));
                    let us = sim.decide_us.last().map_or(0.0, |(_, d)| *d);
                    total += Duration::from_secs_f64(us / 1e6);
                }
                total
            })
        });
    }
    g.finish();
    let mut g = c.benchmark_group("diff");
    {
        let (_, need) = converged();
        let again = need.clone();
        let mut delta = NeedDelta::new();
        g.bench_function("still", |b| {
            b.iter(|| black_box(diff_still(&mut delta, &need, &again)))
        });
    }
    {
        // A fixed stretch of the tour, its consecutive needs recorded once:
        // every build diffs the same pairs, however many iterations its
        // own speed lets criterion run (stepping one simulation on, a
        // faster build reached later, costlier parts of the tour).
        let pairs = tour_needs(Micros::from_secs(10), Micros::from_secs(70));
        let mut delta = NeedDelta::new();
        let mut i = 0usize;
        g.bench_function("motion", |b| {
            b.iter(|| {
                let (last, need) = &pairs[i % pairs.len()];
                i += 1;
                delta.diff(last, need);
                black_box(&delta);
            })
        });
    }
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
