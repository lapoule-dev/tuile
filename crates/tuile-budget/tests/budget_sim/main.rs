// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The budget's deterministic simulation (plan Step 3): a synthetic world
//! with sea, plain and mountains, a seeded network with failures and stalls,
//! a GPU that refuses the impossible, scripted cameras, and every invariant
//! I1–I15 that applies checked at every step.
//!
//! Scenarios are named after the behaviour they pin down. The one-hour soak
//! is `#[ignore]`d and run by hand in release (no nightly job exists yet); a
//! five-minute soak runs on every PR.

#![allow(clippy::unwrap_used, clippy::panic)]
// The counting allocator (`alloc.rs`) is the one unsafe item: a
// `GlobalAlloc` that forwards to the system allocator. Test-only.
#![allow(unsafe_code)]

mod alloc;
mod compress;
mod depth;
mod detmath;
mod gpu;
mod motion;
mod net;
mod patterns;
mod ratchets;
#[path = "../reference/mod.rs"]
mod reference;
mod rng;
mod scenarios;
mod server;
mod soak;
mod world;

/// Every allocation of this binary goes through the counter; it counts only
/// on a thread that armed it (`alloc::counted`).
#[global_allocator]
static HEAP: alloc::Counting = alloc::Counting;

/// Joins the runs' lines recorded by both binaries' `references` into
/// `tests/reference/recorded.txt` (`scripts/budget-reference.sh record`).
#[test]
#[ignore = "records the reference: scripts/budget-reference.sh record"]
fn assemble_the_recorded_reference() {
    let runs = reference::assemble();
    eprintln!(
        "{runs} runs assembled into {}",
        reference::recorded_path().display()
    );
}

/// Every module's recorders (`reference::recorders!`), the modules with the
/// longest first.
pub(crate) const REFERENCE_RECORDERS: &[&[reference::Recorder]] = &[
    scenarios::RECORDERS,
    soak::RECORDERS,
    ratchets::RECORDERS,
    patterns::RECORDERS,
    motion::RECORDERS,
    compress::RECORDERS,
];

/// The references of this binary, checked or recorded
/// (`scripts/budget-reference.sh check|record`): its runs of the recorded
/// reference are its recorders', each in a module.
#[test]
#[ignore = "the reference job and the bless: scripts/budget-reference.sh check|record"]
fn references() {
    reference::run(REFERENCE_RECORDERS, reference::mode_from_env(), &|key| {
        reference::sim_owner(key)
            .filter(|name| name.contains("::"))
            .map(str::to_owned)
    });
}

/// A short scenario for the self-test: still over the plain for ten
/// seconds, past a checkpoint.
fn ten_still_seconds() {
    let mut sim = server::Sim::new(server::Profile::desktop(), 1);
    sim.run(10.0, &|_| scenarios::home());
    assert!(sim.budget.steps > reference::digest::CHECKPOINT);
}

/// The comparison itself: a short scenario recorded, then checked against
/// that recording, holds; checked again with a step perturbed, it fails,
/// naming the run and the steps.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn the_reference_check_finds_a_divergence() {
    let why = reference::self_test("reference::self_test", ten_still_seconds, 100);
    assert!(
        why.contains("run sim/reference::self_test#0: steps 1..=256 diverge"),
        "{why}"
    );
}
