// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Allocation ratchets (A3.g): what `decide` asks of the heap, and what a
//! budget holds per tracked resource, measured by the counting allocator and
//! frozen in `alloc_ratchets.txt` like the goldens.
//!
//! A ratchet only goes down. A measure above its frozen value is a
//! regression; one below it is an improvement the same change must record
//! (`TUILE_BLESS_BUDGET=1`), so a frozen value is always the current one and
//! the next regression is seen at its first block. Allocation counts do not
//! depend on the allocator underneath, so they hold on the Linux CI as on
//! the Mac that recorded them.

use tuile_budget::{Budget, BudgetMeter, BudgetObserver, Micros, Pressure, StepRecord, Thermal};

use super::scenarios::{approach, home};
use super::server::{Profile, Sim};

/// The still view: the approach, then still until nothing churns, then 120
/// steps measured. The worst step's blocks (`decide_into`, its output's
/// buffers the host's: everything the step asked the heap for), what a
/// fresh copy of its output would take, what it drew, and the worst step of
/// a `BudgetMeter` watching it (past its first two, which fill its maps).
fn still() -> (u64, u64, u32, u64) {
    let mut sim = Sim::new(Profile::desktop(), 7);
    sim.run(5.0, &approach);
    let stop = sim.now;
    sim.run(25.0, &|_| home());
    assert!(
        sim.settled_after(stop).is_some(),
        "the still view never settled"
    );
    sim.count_output = true;
    let from = sim.decide_allocs.len();
    let mut meter = BudgetMeter::new(sim.budget.config());
    let mut metered = Vec::new();
    for step in 0..120u64 {
        let (need, d) = sim.step(home());
        let rec = StepRecord {
            step,
            frame: sim.frame,
            now: sim.now,
            views_changed: false,
            eyes: 1,
            need: &need,
            events: &[],
            presence: &[],
            decisions: &d,
            ledger: sim.budget.ledger(),
            pressure: Pressure::Normal,
            thermal: Thermal::Nominal,
            decide_wall: None,
        };
        let ((), t) = super::alloc::counted(|| meter.step(&rec));
        metered.push(t.allocs);
    }
    let meter_worst = metered.iter().skip(2).copied().max().unwrap_or(0);
    let w = &sim.decide_allocs[from..];
    let worst = w.iter().map(|a| a.heap.allocs).max().unwrap_or(0);
    let output = w.iter().map(|a| a.output).max().unwrap_or(0);
    let drawn = w.iter().map(|a| a.drawn).max().unwrap_or(0);
    (worst, output, drawn, meter_worst)
}

/// The soak's tour for a simulated minute: the p99 of the blocks per step
/// (`decide_into`) and of the host's diff's past the first ten seconds, the
/// step buffers the budget holds then (`release_scratch`), and the heap the
/// budget frees when dropped without them, per tracked resource.
///
/// `bytes-per-tracked-resource` and `scratch-bytes-after-tour` went up
/// once, by a decision (PR #175): 429 -> 455 and 234 360 -> 236 688 B. The
/// kept maps became sorted blocks (`sorted.rs`), whose change shifts its
/// block only where one sorted vector shifted the whole map. Their room is
/// about 80 % used against about 94 % for a vector grown by an eighth;
/// each map keeps one spare block, so that a split after a merge allocates
/// nothing; and each block keeps its keys and its values in two columns,
/// so that a search reads the keys alone (a second vector header, ~24 B,
/// for each of ~300 blocks). Over the change that made the ancestry the
/// held set (467 -> 429, 244 216 -> 234 360), the net over #175 is
/// 467 -> 455 and 244 216 -> 236 688; against `main` before O1.4 (#170),
/// 470 -> 455 and 340 096 -> 236 688.
///
/// `scratch-bytes-after-tour` went up once more with the drape levels'
/// maps on sorted blocks: 229 584 -> 236 624 B. Not more held: the room
/// those blocks keep through removals is given back by `release_scratch`
/// (their compaction), where the standard maps' nodes were the budget's
/// own — the budget alone fell 453 -> 451 B per tracked resource, 858 ->
/// 850 after shrinking, and the two together after the tour 1 555 968 ->
/// 1 557 152 B (+0.08 %), with fewer blocks per step (p99 26 -> 24).
///
/// Then by 64 B (236 624 -> 236 688), the place of each want a tile's
/// pass reads (`wants_pass`'s `old_wants`, 16 B an entry), which spares
/// the search that wrote back every changed want: 2.3 % of decide's
/// instructions at 16 k and 40 k tracked.
///
/// `bytes-per-tracked-resource-after-shrinking` went up once, by a
/// decision (O1.5 part 2, Laurent's): 870 -> 872. The wants map keyed
/// tile-first ends the shrink flight with the one emptied block its pool
/// keeps for the next split (1 280 B; the design above) where the resource
/// order's history left none — a block of room any history may leave in any
/// kept map, bounded, not growth with the set.
///
/// And once more, by a decision (Laurent's, colour consistency before
/// detail): 850 -> 853. A drape worn a level finer than its need now loads
/// its own level after the deficit's dwell, so the shrink flight ends with
/// 1 076 resources tracked where it ended with 1 055, those own levels
/// beside what the finer ones left (918 029 B held against 897 593): the
/// same structures over another history, not growth with the set.
///
/// `bytes-per-tracked-resource` went up by one, 451 -> 452, and
/// `bytes-per-tracked-resource-after-shrinking` by three, 853 -> 856, with
/// the cost per path (CB2, for review): a `Cost` carries what crosses, what
/// is held while an encode runs and the blocks it writes (16 -> 40 B), in
/// the events a step drains and in the copies in transit — kept buffers,
/// sized by the busiest step, not by the tracked set. The decoded copies'
/// extras live apart and allocate nothing without compression.
///
/// And by two, 902 -> 904, with the compression in place (CB9, for
/// review): a `Cost` also says what it would hold compressed and the
/// blocks that writes (40 -> 56 B), in the same kept buffers — the events
/// and the transits — sized by the busiest step. Nothing else of CB9
/// allocates without a compressible cost.
fn motion() -> (u64, u64, i64, i64, usize) {
    let mut sim = Sim::new(Profile::desktop(), 11);
    sim.count_output = true;
    let end = Micros::from_secs(60);
    while sim.now < end {
        let t = sim.now.0 as f64 / 1e6;
        sim.step(super::soak::tour(t));
    }
    let p99_of = |mut v: Vec<u64>| {
        v.sort_unstable();
        v.get(v.len() * 99 / 100).copied().unwrap_or(0)
    };
    let p99 = p99_of(
        sim.decide_allocs
            .iter()
            .filter(|a| a.now >= Micros::from_secs(10))
            .map(|a| a.heap.allocs)
            .collect(),
    );
    // The host's diff: the blocks it allocates per step.
    let diff: Vec<u64> = sim
        .diff_us
        .iter()
        .filter(|(t, _, _)| *t >= Micros::from_secs(10))
        .map(|(_, _, a)| *a)
        .collect();
    let mut sorted = diff.clone();
    sorted.sort_unstable();
    eprintln!(
        "tour: the host's diff allocates p50 {} blocks per step",
        sorted.get(sorted.len() / 2).copied().unwrap_or(0)
    );
    let diff_p99 = p99_of(diff);
    let tracked = sim.budget.tracked();
    // The budget alone: the reference's digests are not measured.
    let ((), t) = super::alloc::counted(|| sim.budget.real.release_scratch());
    let scratch = -t.live;
    let cfg = sim.budget.config().clone();
    let fresh = Budget::new(cfg).unwrap();
    // `Budget::new` holds nothing on the heap (empty maps and vectors), so
    // what the swap and drop give back is the old budget's whole heap.
    let ((), t) = super::alloc::counted(|| drop(std::mem::replace(&mut sim.budget.real, fresh)));
    let per = -t.live / (tracked.max(1) as i64);
    (p99, diff_p99, scratch, per, tracked)
}

/// A3.g: the converged still view, the tour's p99 and the bytes per tracked
/// resource hold their frozen values exactly — never above (a regression),
/// never below (an improvement left unrecorded).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn allocation_ratchets_hold() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/budget_sim/alloc_ratchets.txt");
    let (still_worst, still_output, still_drawn, meter_worst) = still();
    let (motion_p99, diff_p99, scratch, per_tracked, tracked) = motion();
    let (_, shrunk_to, shrunk_held) = grown_then_shrunk();
    let per_shrunk = shrunk_held / shrunk_to.max(1) as i64;
    eprintln!(
        "still: {still_worst} blocks per step at worst (a fresh copy of the output would take \
         {still_output}, {still_drawn} drawn), a meter watching it {meter_worst}; tour: p99 \
         {motion_p99} blocks per step, the host's diff p99 {diff_p99}, then {scratch} B of step \
         buffers and {per_tracked} B per tracked resource ({tracked} tracked)"
    );
    let got = format!(
        "still-allocs-per-step {still_worst}\n\
         meter-allocs-per-still-step {meter_worst}\n\
         motion-allocs-per-step-p99 {motion_p99}\n\
         diff-allocs-per-step-p99 {diff_p99}\n\
         scratch-bytes-after-tour {scratch}\n\
         bytes-per-tracked-resource {per_tracked}\n\
         bytes-per-tracked-resource-after-shrinking {per_shrunk}\n"
    );
    if std::env::var_os("TUILE_BLESS_BUDGET").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).expect("ratchets recorded");
    for (g, w) in got.lines().zip(want.lines()) {
        let (name, g) = g.split_once(' ').unwrap();
        let (wname, w) = w.split_once(' ').unwrap();
        assert_eq!(name, wname, "ratchet names");
        let (g, w): (i64, i64) = (g.parse().unwrap(), w.parse().unwrap());
        assert!(g <= w, "{name}: {g}, above its ratchet {w}: a regression");
        assert!(
            g >= w,
            "{name}: {g}, below its ratchet {w}: an improvement — record it \
             (TUILE_BLESS_BUDGET=1) in the same change"
        );
    }
    assert_eq!(got.lines().count(), want.lines().count(), "ratchet count");
}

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
    sim.count_output = true;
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

/// The flight that grows the tracked set, then shrinks it
/// (`scenarios::fly_grow_then_shrink`): the tracked peak, the tracked at
/// the end, and the heap the budget frees when dropped without its step
/// buffers.
fn grown_then_shrunk() -> (usize, usize, i64) {
    let mut sim = Sim::new(Profile::desktop(), 7);
    let peak = super::scenarios::fly_grow_then_shrink(&mut sim, |_, _, _| {});
    let tracked = sim.budget.tracked();
    let ((), _) = super::alloc::counted(|| sim.budget.real.release_scratch());
    let cfg = sim.budget.config().clone();
    let fresh = Budget::new(cfg).unwrap();
    let ((), t) = super::alloc::counted(|| drop(std::mem::replace(&mut sim.budget.real, fresh)));
    (peak, tracked, -t.live)
}

/// The flight that grows the tracked set, then shrinks it: the tracked
/// peak, the tracked at the end, and the heap the arena alone — the
/// per-resource columns, their index and free list — frees when dropped.
fn arena_after_shrinking() -> (usize, usize, i64) {
    let mut sim = Sim::new(Profile::desktop(), 7);
    let peak = super::scenarios::fly_grow_then_shrink(&mut sim, |_, _, _| {});
    let tracked = sim.budget.tracked();
    let arena = sim.budget.real.take_arena_to_measure();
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
    let arena = sim.budget.real.take_arena_to_measure();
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

// The tests of this module that record: all the bless runs.
super::reference::recorders![
    allocation_ratchets_hold,
    the_arena_of_a_tracked_set_that_shrinks_gives_its_room_back,
    the_pressure_scenario_stays_over_target,
];
