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

/// Joins the runs' lines recorded under `TUILE_BLESS_REFERENCE=1` into
/// `tests/reference/recorded.txt`: run after `budget_sim` and
/// `budget_properties` have recorded (see `tests/reference/mod.rs`).
#[test]
#[ignore = "records the reference: TUILE_BLESS_REFERENCE=1, after the suites"]
fn assemble_the_recorded_reference() {
    let runs = reference::assemble();
    eprintln!(
        "{runs} runs assembled into {}",
        reference::recorded_path().display()
    );
}

/// Every module's tests that record (`reference::recorders!`).
const RECORDERS: &[&[reference::Recorder]] = &[
    scenarios::RECORDERS,
    soak::RECORDERS,
    ratchets::RECORDERS,
    patterns::RECORDERS,
    motion::RECORDERS,
    compress::RECORDERS,
];

/// This binary's runs of the recorded reference (its tests', each in a
/// module) are its recorders'.
#[test]
fn every_recorded_run_is_registered() {
    reference::every_recorded_run_is_registered(RECORDERS, |key| {
        reference::sim_owner(key)
            .filter(|name| name.contains("::"))
            .map(str::to_owned)
    });
}

/// The recorders, one `RECORDER <test>` line each: the bless's filter.
#[test]
#[ignore = "lists the recorders for the bless (bless-budget-references)"]
fn list_the_recorders() {
    for r in RECORDERS.iter().copied().flatten() {
        println!("RECORDER {}", reference::test_name(r));
    }
}
