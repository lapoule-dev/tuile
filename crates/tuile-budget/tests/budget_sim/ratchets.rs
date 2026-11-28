// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the budget holds and keeps (A3.g), measured by the counting
//! allocator: the pressure scenario stays over its target, and the arena of
//! a tracked set that shrinks gives its room back. The allocation ratchets
//! that froze per-step allocation counts in a file were removed with the
//! budget's references: an allocation regression that breaks no assertion
//! here is no longer caught.

use tuile_budget::Micros;

use super::server::{Profile, Sim};

/// O1.0's memory-pressure scenario (`soak::pressure_profile`), measured:
/// the soak's tour for a simulated minute. Not a ratchet (its numbers are
/// printed, `--nocapture`): the test holds the scenario to what it claims —
/// over its target on at least 90 % of its steps (the eviction order
/// walked), evicting on at least 10 %, the view not relaxed — so that
/// the bench's `decide/pressure` measures what it names.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn the_pressure_scenario_stays_over_target() {
    let mut sim = Sim::new(super::soak::pressure_profile(), 11);
    super::soak::under_pressure(&mut sim);
    let end = Micros::from_secs(60);
    let (mut steps, mut evicting, mut over, mut drawn) = (0u32, 0u32, 0u32, 0usize);
    while sim.now < end {
        let t = sim.now.0 as f64 / 1e6;
        let measured = sim.now >= Micros::from_secs(10);
        let (_, d) = sim.step(super::soak::pressure_tour(t));
        if measured {
            steps += 1;
            evicting += u32::from(!d.evict.is_empty());
            over += u32::from(
                tuile_budget::Class::ALL
                    .iter()
                    .any(|c| d.stats.gpu[*c] > d.stats.target[*c]),
            );
            drawn += d.draw.items.len();
            assert_eq!(
                d.sse_scale_milli, 1_000,
                "the pressure scenario relaxed its view"
            );
        }
    }
    let mut blocks: Vec<u64> = sim
        .decide_allocs
        .iter()
        .filter(|a| a.now >= Micros::from_secs(10))
        .map(|a| a.heap.allocs)
        .collect();
    blocks.sort_unstable();
    let p50 = blocks.get(blocks.len() / 2).copied().unwrap_or(0);
    let p99 = blocks.get(blocks.len() * 99 / 100).copied().unwrap_or(0);
    eprintln!(
        "pressure ({} MiB): over target on {over}/{steps} steps, evicting on {evicting}, \
         {} drawn on average; blocks per step p50 {p50}, p99 {p99}; {} tracked",
        super::soak::PRESSURE_MIB,
        drawn / steps.max(1) as usize,
        sim.budget.tracked()
    );
    assert!(
        over * 10 >= steps * 9,
        "the pressure scenario fell under its target"
    );
    assert!(
        evicting * 10 >= steps,
        "the pressure scenario evicts too seldom"
    );
}

/// The flight that grows the tracked set, then shrinks it: the tracked
/// peak, the tracked at the end, and the heap the arena alone — the
/// per-resource columns, their index and free list — frees when dropped.
fn arena_after_shrinking() -> (usize, usize, i64) {
    let mut sim = Sim::new(Profile::desktop(), 7);
    let peak = super::scenarios::fly_grow_then_shrink(&mut sim, |_, _, _| {});
    let tracked = sim.budget.tracked();
    let arena = sim.budget.take_arena_to_measure();
    let ((), t) = super::alloc::counted(|| drop(arena));
    (peak, tracked, -t.live)
}

/// The arena's heap per tracked resource on a steady view: the ratchets'
/// tour (`motion`), a minute, its arena alone dropped under the counter.
fn arena_on_a_steady_view() -> (usize, i64) {
    let mut sim = Sim::new(Profile::desktop(), 11);
    let end = Micros::from_secs(60);
    while sim.now < end {
        let t = sim.now.0 as f64 / 1e6;
        sim.step(super::soak::tour(t));
    }
    let tracked = sim.budget.tracked();
    let arena = sim.budget.take_arena_to_measure();
    let ((), t) = super::alloc::counted(|| drop(arena));
    (tracked, -t.live / tracked.max(1) as i64)
}

/// The arena gives its room back: after the tracked set grew five times
/// over and fell back, the ARENA — the per-resource columns, their index
/// and free list — holds at most twice per tracked resource what it holds
/// on a steady view (the ratchets' tour): it keeps twice its tracked
/// resources' room once it shrank (`state::SHRINK_TO`). The arena alone,
/// on both sides: the budget's other maps hold what the flight left (the
/// eviction memory, the drape levels' blocks), and a smaller tracked set
/// divides them by less — measured whole by
/// `bytes-per-tracked-resource-after-shrinking`. An arena that keeps its
/// peak room (columns not cut) holds 817 B per tracked resource here.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn the_arena_of_a_tracked_set_that_shrinks_gives_its_room_back() {
    let (peak, tracked, held) = arena_after_shrinking();
    let per = held / tracked.max(1) as i64;
    let (steady_tracked, steady) = arena_on_a_steady_view();
    eprintln!(
        "grown to {peak}, shrunk to {tracked} tracked: the arena holds {held} B, {per} B per \
         tracked resource ({steady} on a steady view of {steady_tracked})"
    );
    assert!(
        peak >= 3 * tracked,
        "the scenario shrinks the tracked set ({peak} -> {tracked})"
    );
    assert!(
        per <= 2 * steady,
        "the arena holds {per} B per tracked resource after the set shrank from {peak} to \
         {tracked}, against {steady} on a steady view: its room is kept"
    );
}
