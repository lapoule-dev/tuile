// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The budget's properties over random scripts: random views (quadtree
//! cuts with blockers, ancestors and the poses' candidates, each tile wanting some imagery),
//! random arrivals, failures, pressure, thermal and time.
//!
//! The runner only records; each property asserts one thing over the trace,
//! so a failure names the property it breaks. Cases: `PROPTEST_CASES`
//! (256 locally, 10 000 in CI's release job; no nightly job exists yet).

#![allow(clippy::unwrap_used, clippy::panic)]

mod budget_common;

use std::collections::{BTreeMap, BTreeSet};

use budget_common::*;
use proptest::prelude::*;
use tuile_budget::{
    Budget, BudgetConfig, Bytes, Class, Decisions, Failure, FrameInput, Generation, Micros,
    NeedDelta, NeedSet, Pressure, ResourceId, Role, Source, Thermal, TileId,
};

/// One scripted event.
#[derive(Clone, Debug)]
enum Op {
    /// A decision step on a view drawn from the seed.
    Step(u64),
    /// Some of the loads in flight complete (seeded choice).
    Load(u64),
    /// Some of the delivered resources are uploaded.
    Upload(u64),
    /// Some of the loads in flight fail.
    Fail(u64),
    /// A local read misses.
    Miss(u64),
    /// The platform's memory signal.
    Pressure(u8),
    /// The platform's thermal state.
    Thermal(u8),
    /// Time passes.
    Wait(u16),
    /// The clock goes back (a host whose clock does): the incremental
    /// passes, the deadline queues and the prune must hold then too.
    Back(u16),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => any::<u64>().prop_map(Op::Step),
        4 => any::<u64>().prop_map(Op::Load),
        4 => any::<u64>().prop_map(Op::Upload),
        1 => any::<u64>().prop_map(Op::Fail),
        1 => any::<u64>().prop_map(Op::Miss),
        1 => (0u8..4).prop_map(Op::Pressure),
        1 => (0u8..4).prop_map(Op::Thermal),
        2 => (0u16..3_000).prop_map(Op::Wait),
        1 => (0u16..100).prop_map(Op::Back),
    ]
}

fn script() -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(op(), 1..80)
}

/// SplitMix64: seeded choices inside an op.
struct Mix(u64);
impl Mix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const DEPTH: u32 = 4;

/// A random view: a quadtree cut down to `DEPTH`, its ancestors, blockers
/// under some cut tiles, the poses' candidates, and an imagery need per drawn tile.
fn view(seed: u64, permute: bool) -> NeedSet {
    let mut m = Mix(seed);
    let mut need = NeedSet::new();
    let mut stack = vec![t(0, 0, 0)];
    while let Some(tile) = stack.pop() {
        let (l, ..) = tile.terrain_coord();
        if l < DEPTH && m.chance(55) {
            need.ancestors.push((tile, need_of(tile, &mut m)));
            stack.extend(children(tile));
        } else {
            need.drawn.push((tile, need_of(tile, &mut m)));
            if l < DEPTH && m.chance(20) {
                for k in children(tile) {
                    need.blockers.push((k, need_of(k, &mut m)));
                }
            }
        }
    }
    for _ in 0..(m.next() % 4) {
        let l = (m.next() % 3) as u32 + 1;
        let n = 1u64 << l;
        let g = t(l, m.next() % n, m.next() % n);
        let u = tuile_budget::PoseUse {
            kind: tuile_budget::UseKind::Predicted,
            p: u16::try_from(m.next() % 32_000 + 1).unwrap_or(1),
            due: tuile_budget::Micros::from_millis(m.next() % 2_000),
        };
        need.candidates.push((g, need_of(g, &mut m).with_use(u)));
    }
    if permute {
        need.drawn.reverse();
        let half = need.ancestors.len() / 2;
        need.ancestors.rotate_left(half);
        need.blockers.reverse();
    }
    need
}

fn need_of(tile: TileId, m: &mut Mix) -> tuile_budget::Need {
    let (l, ..) = tile.terrain_coord();
    draped(tile, l + (m.next() % 6) as u32)
        .with_sse_excess((m.next() % 40) as f32 / 10.0 - 1.0)
        .with_centrality((m.next() % 11) as f32 / 10.0)
        .with_distance((m.next() % 100_000) as f32)
}

/// What the harness saw at one step.
struct Record {
    need: NeedSet,
    d: Decisions,
    /// The bytes of the loads landed since the step before, at their
    /// estimates.
    landed: Bytes,
    /// Resources on the harness's GPU before the step.
    gpu_before: BTreeSet<ResourceId>,
    /// Resources delivered and not yet uploaded before the step.
    transit_before: BTreeSet<ResourceId>,
    /// Network loads the harness had in flight after the step, per class.
    network_after: BTreeMap<Class, usize>,
    /// The (resource, generation) results the harness reported fresh.
    fresh: BTreeSet<(ResourceId, Generation)>,
    /// Whether the floor (the root's mesh and drape) was drawable before
    /// the step.
    floor_in: bool,
    /// Stored resources at the step.
    stored: BTreeSet<ResourceId>,
    audit: bool,
    tracked: usize,
}

struct Harness {
    /// The budget under test.
    b: Budget,
    cfg: BudgetConfig,
    now: Micros,
    frame: u64,
    store: Store,
    in_flight: BTreeMap<ResourceId, (Generation, Class, Source)>,
    delivered: BTreeMap<ResourceId, Generation>,
    gpu: BTreeSet<ResourceId>,
    fresh: BTreeSet<(ResourceId, Generation)>,
    /// The bytes landed since the last step.
    landed: Bytes,
    /// The need of the last step (empty before the first).
    need_last: NeedSet,
}

impl Harness {
    /// A run of a script.
    fn new(cfg: BudgetConfig, store_seed: u64) -> Self {
        let b = Budget::new(cfg.clone()).unwrap();
        let mut m = Mix(store_seed);
        let mut store = Store::default();
        for l in 0..=DEPTH {
            let n = 1u64 << l;
            for x in 0..n {
                for y in 0..n {
                    if m.chance(15) {
                        store.0.insert(ResourceId::Mesh(t(l, x, y)));
                    }
                }
            }
        }
        Harness {
            b,
            cfg,
            now: Micros::ZERO,
            frame: 0,
            store,
            in_flight: BTreeMap::new(),
            delivered: BTreeMap::new(),
            gpu: BTreeSet::new(),
            fresh: BTreeSet::new(),
            landed: Bytes::ZERO,
            need_last: NeedSet::new(),
        }
    }

    fn pick<T: Clone>(items: Vec<T>, seed: u64) -> Vec<T> {
        let mut m = Mix(seed);
        items.into_iter().filter(|_| m.chance(60)).collect()
    }

    fn run(mut self, ops: &[Op], permute: bool) -> Vec<Record> {
        let mut out = Vec::new();
        for op in ops {
            match *op {
                Op::Step(seed) => {
                    let need = view(seed, permute);
                    let gpu_before = self.gpu.clone();
                    let transit_before: BTreeSet<_> = self.delivered.keys().copied().collect();
                    // The floor (D-A1): the root's mesh and its drape.
                    let floor_in = self.gpu.contains(&ResourceId::Mesh(t(0, 0, 0)))
                        && self.gpu.contains(&dr(t(0, 0, 0), 0));
                    // A step reads the whole need one time in four (the
                    // first step, a resynchronisation), else what changed
                    // since the step before: the same decisions either way.
                    let delta = NeedDelta::between(&self.need_last, &need);
                    let input = if seed % 4 == 0 {
                        FrameInput::new(self.frame, self.now, &need)
                    } else {
                        FrameInput::from_delta(self.frame, self.now, &delta)
                    }
                    .with_presence(&self.store);
                    let d = self.b.decide(input);
                    self.need_last = need.clone();
                    for (r, g) in &d.cancel {
                        if self.in_flight.get(r).map(|x| x.0) == Some(*g) {
                            self.in_flight.remove(r);
                        }
                        if self.delivered.get(r) == Some(g) {
                            self.delivered.remove(r);
                        }
                    }
                    for s in &d.start {
                        self.in_flight
                            .insert(s.resource, (s.gen, s.class, s.source));
                    }
                    for (r, g) in &d.deliver {
                        self.delivered.insert(*r, *g);
                    }
                    for r in &d.evict {
                        self.gpu.remove(r);
                    }
                    let mut network_after = BTreeMap::new();
                    for (_, class, src) in self.in_flight.values() {
                        if *src == Source::Network {
                            *network_after.entry(*class).or_insert(0) += 1;
                        }
                    }
                    out.push(Record {
                        landed: std::mem::replace(&mut self.landed, Bytes::ZERO),
                        need,
                        gpu_before,
                        transit_before,
                        network_after,
                        fresh: self.fresh.clone(),
                        floor_in,
                        stored: self.store.0.clone(),
                        audit: self.b.audit().is_ok(),
                        tracked: self.b.tracked(),
                        d,
                    });
                    self.frame += 1;
                    self.now = self.now.plus(Micros(16_667));
                }
                Op::Load(seed) => {
                    let done: Vec<_> = self.in_flight.iter().map(|(r, x)| (*r, x.0)).collect();
                    for (r, g) in Self::pick(done, seed) {
                        self.in_flight.remove(&r);
                        self.fresh.insert((r, g));
                        self.landed = self.landed.plus(est(r).gpu);
                        self.b.on_loaded(r, g, est(r));
                    }
                }
                Op::Upload(seed) => {
                    let plan: Vec<_> = out
                        .last()
                        .map(|rec: &Record| rec.d.upload_plan.items.clone())
                        .unwrap_or_default();
                    for r in Self::pick(plan, seed) {
                        if let Some(g) = self.delivered.remove(&r) {
                            self.gpu.insert(r);
                            self.b.on_drawable(r, g, est(r).gpu);
                        }
                    }
                }
                Op::Fail(seed) => {
                    let all: Vec<_> = self.in_flight.iter().map(|(r, x)| (*r, x.0)).collect();
                    for (r, g) in Self::pick(all, seed).into_iter().take(1) {
                        self.in_flight.remove(&r);
                        self.b.on_failed(r, g, Failure::Transient);
                    }
                }
                Op::Miss(seed) => {
                    let local: Vec<_> = self
                        .in_flight
                        .iter()
                        .filter(|(_, x)| x.2 == Source::Local)
                        .map(|(r, x)| (*r, x.0))
                        .collect();
                    for (r, g) in Self::pick(local, seed).into_iter().take(1) {
                        self.in_flight.remove(&r);
                        self.store.0.remove(&r);
                        self.b.on_store_miss(r, g);
                    }
                }
                Op::Pressure(p) => self.b.set_pressure(
                    [
                        Pressure::Normal,
                        Pressure::Warning,
                        Pressure::Critical,
                        Pressure::Background,
                    ][usize::from(p % 4)],
                ),
                Op::Thermal(th) => self.b.set_thermal(
                    [
                        Thermal::Nominal,
                        Thermal::Fair,
                        Thermal::Serious,
                        Thermal::Critical,
                    ][usize::from(th % 4)],
                ),
                Op::Wait(ms) => self.now = self.now.plus(Micros::from_millis(u64::from(ms))),
                Op::Back(ms) => {
                    self.now = Micros(self.now.0.saturating_sub(u64::from(ms) * 1_000));
                }
            }
        }
        let _ = &self.cfg;
        out
    }
}

fn interactive() -> BudgetConfig {
    interactive_on(Bytes(MESH.0 * 24 + drape().0 * 24))
}

fn interactive_on(total: Bytes) -> BudgetConfig {
    let mut c = BudgetConfig::interactive(total);
    c.pinned_level = Some(0);
    c.max_in_flight = tuile_budget::PerClass([4, 2, 4, 1, 1]);
    c.max_local_reads = 2;
    c.request_heap = 32;
    c.upload_bytes_per_frame = Bytes(MESH.0 * 3);
    c.delivery_credit = Bytes(MESH.0 * 6);
    c
}

fn batch() -> BudgetConfig {
    let mut c = BudgetConfig::batch();
    c.pinned_level = Some(0);
    c
}

fn trace(cfg: BudgetConfig, ops: &[Op]) -> Vec<Record> {
    Harness::new(cfg, 7).run(ops, false)
}

/// A random valid specification (eviction/prefetch spec §3.6): any kind,
/// any weights, a coarse band anywhere, rules under random predicates.
fn spec() -> impl Strategy<Value = tuile_budget::Specification> {
    use tuile_budget::{Predicate, Rule, SpecKind, Specification, Term};
    let predicate = prop_oneof![
        Just(Predicate::Always),
        (0u32..6).prop_map(Predicate::LevelAtMost),
        (0u32..6).prop_map(Predicate::LevelAtLeast),
        Just(Predicate::Class(Class::Drape)),
        Just(!Predicate::Class(Class::Drape)),
        Just(Predicate::Predicted),
    ];
    let term = prop_oneof![
        Just(Term::Recency),
        Just(Term::RestoreCost),
        Just(Term::NextUse),
        Just(Term::Deficit),
        Just(Term::ScreenSize),
    ];
    let rule = (predicate, term, 0u32..=16_000).prop_map(|(when, term, weight)| Rule {
        when,
        term,
        weight,
    });
    (
        0usize..SpecKind::ALL.len(),
        proptest::collection::vec(rule, 0..8),
        0u32..8,
        0u32..4_000,
    )
        .prop_map(|(k, rules, coarse, margin)| {
            let mut s = Specification::of_kind(SpecKind::ALL[k]);
            s.rules.extend(rules);
            s.params.coarse_through = coarse;
            s.params.margin_permille = margin;
            s
        })
}

/// [`trace`] under the specification `s`, given before the first step.
fn trace_spec(cfg: BudgetConfig, s: tuile_budget::Specification, ops: &[Op]) -> Vec<Record> {
    let mut h = Harness::new(cfg, 7);
    h.b.specify(s).expect("a valid specification");
    h.run(ops, false)
}

/// Covered: the tile, an ancestor of it, or all four children are drawn.
fn covered(d: &Decisions, tile: TileId, depth: u32) -> bool {
    let mut up = Some(tile);
    while let Some(x) = up {
        if d.draw.draws(x) {
            return true;
        }
        up = parent(x);
    }
    depth > 0
        && children(tile)
            .iter()
            .all(|&k| covered_down(d, k, depth - 1))
}

fn covered_down(d: &Decisions, tile: TileId, depth: u32) -> bool {
    d.draw.draws(tile)
        || (depth > 0
            && children(tile)
                .iter()
                .all(|&k| covered_down(d, k, depth - 1)))
}

fn decided_something(tr: &[Record]) -> bool {
    tr.iter().any(|r| !r.d.start.is_empty())
}

/// A tier of two meshes: the view's loads outnumber it.
fn small_decoded_tier() -> BudgetConfig {
    let mut cfg = interactive();
    cfg.decoded_target = Bytes(MESH.0 * 2);
    cfg
}

/// What the decoded tier may hold at `rec`'s step under
/// [`small_decoded_tier`]: its target, the copies landed since the step
/// before, one copy, and apart from them the copies in transit.
fn decoded_bound(rec: &Record) -> Bytes {
    let one = est(dr(t(0, 0, 0), 0)).gpu.max(MESH);
    small_decoded_tier()
        .decoded_target
        .plus(rec.landed)
        .plus(one)
        .plus(rec.d.stats.in_transit)
}

fn within_the_decoded_tier(rec: &Record) -> bool {
    rec.d.stats.decoded <= decoded_bound(rec)
}

fn decoded_overrun(rec: &Record) -> String {
    format!(
        "decoded {:?} over the target {:?} + landed {:?} + one copy + in transit {:?} = {:?}",
        rec.d.stats.decoded,
        small_decoded_tier().decoded_target,
        rec.landed,
        rec.d.stats.in_transit,
        decoded_bound(rec)
    )
}

fn config() -> ProptestConfig {
    let base = ProptestConfig::default();
    ProptestConfig {
        // Integration tests have no lib.rs to anchor a regressions file.
        failure_persistence: None,
        // About a third of random scripts never reach what a property
        // checks (the floor never comes in, no frame completes) and are
        // rejected as vacuous; the cap must grow with the case count, or
        // 10 000 cases abort on rejects rather than on a counterexample.
        max_global_rejects: base.cases.saturating_mul(4).max(1_024),
        ..base
    }
}

proptest! {
    #![proptest_config(config())]

    /// #484, I7: the decoded tier holds at most its target, the copies
    /// landed since the step before and one copy more, beside the copies
    /// in transit, which are counted apart — as the simulation's
    /// `soak::the_tour_under_pressure_keeps_its_tracked_state_bounded`
    /// counts them. Every start of the present need waits for room counted
    /// with what is in flight, and with nothing counted one starts, so a
    /// tier smaller than a copy still brings the ground (the one copy).
    /// A copy in transit is the consumer's, bounded by the delivery credit:
    /// a claim the gate has not admitted that is delivered into transit is
    /// outside the decoded gate by design, so that the ground it brings is
    /// not held back for the tier's sake. Under a steady memory signal: a
    /// pressure that lowers the target leaves the copies admitted before
    /// it held.
    #[test]
    fn the_decoded_tier_holds_its_target_beside_the_copies_in_transit(ops in script()) {
        // The memory signal is held steady by leaving its changes out of
        // the script, not by rejecting every script that has one: four in
        // five have one, and the run aborted on rejects before it had its
        // cases.
        let ops: Vec<Op> = ops
            .into_iter()
            .filter(|o| !matches!(o, Op::Pressure(_)))
            .collect();
        let tr = trace(small_decoded_tier(), &ops);
        for rec in &tr {
            prop_assert!(within_the_decoded_tier(rec), "{}", decoded_overrun(rec));
        }
        prop_assume!(decided_something(&tr));
    }

    /// I11, C5, C6: nothing protected is ever evicted: not drawn (mesh or
    /// drape worn), not in transit, not the floor.
    #[test]
    fn protected_resources_are_never_evicted(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in &tr {
            for e in &rec.d.evict {
                prop_assert!(!rec.d.draw.items.iter().any(|i| i.mesh == *e || i.drapes.iter().any(|x| x.resource == *e)));
                prop_assert!(rec.gpu_before.contains(e), "{:?} evicted but not on the GPU", e);
                prop_assert!(!rec.transit_before.contains(e), "{:?} evicted in transit", e);
                prop_assert_ne!(e.tile(), t(0, 0, 0));
            }
        }
        prop_assume!(decided_something(&tr));
    }

    /// The absolute laws stand outside every specification (eviction/
    /// prefetch spec §2.1, §3.6): under any valid specification nothing
    /// protected is evicted, the ground stays covered once the floor is in,
    /// and no class crosses its hard limit — a bad specification costs
    /// reloads, never a hole.
    #[test]
    fn the_absolute_laws_hold_under_any_specification(ops in script(), s in spec()) {
        let cfg = interactive();
        let tr = trace_spec(cfg.clone(), s, &ops);
        for rec in &tr {
            for e in &rec.d.evict {
                prop_assert!(!rec.d.draw.items.iter().any(|i| i.mesh == *e || i.drapes.iter().any(|x| x.resource == *e)));
                prop_assert!(!rec.transit_before.contains(e), "{:?} evicted in transit", e);
                prop_assert_ne!(e.tile(), t(0, 0, 0));
            }
            for class in Class::ALL {
                prop_assert!(rec.d.stats.gpu[class] <= cfg.hard_limit[class]);
            }
            if rec.floor_in {
                prop_assert_eq!(rec.d.stats.lost, 0);
                for (tile, _) in &rec.need.drawn {
                    prop_assert!(covered(&rec.d, *tile, DEPTH), "{:?} uncovered", tile);
                }
            }
        }
        prop_assume!(decided_something(&tr));
    }

    /// I12, C11, C25: decisions are stable under any permutation of the need.
    #[test]
    fn decisions_do_not_depend_on_need_order(ops in script()) {
        let a: Vec<u64> = Harness::new(interactive(), 7).run(&ops, false).iter().map(|r| r.d.digest()).collect();
        let tr = Harness::new(interactive(), 7).run(&ops, true);
        prop_assume!(decided_something(&tr));
        let b: Vec<u64> = tr.iter().map(|r| r.d.digest()).collect();
        prop_assert_eq!(a, b);
    }

    /// I12: the same script gives the same digest stream.
    #[test]
    fn the_same_script_gives_the_same_digests(ops in script()) {
        let tr = trace(interactive(), &ops);
        prop_assume!(decided_something(&tr));
        let a: Vec<u64> = tr.iter().map(|r| r.d.digest()).collect();
        let b: Vec<u64> = trace(interactive(), &ops).iter().map(|r| r.d.digest()).collect();
        prop_assert_eq!(a, b);
    }

    /// I2, §8: the ledger equals the sum of the states, every step.
    #[test]
    fn the_ledger_equals_the_sum_of_the_states(ops in script()) {
        let tr = trace(interactive(), &ops);
        prop_assert!(tr.iter().all(|r| r.audit));
        prop_assume!(decided_something(&tr));
    }

    /// I5, C25: a cancelled or stale result is never delivered.
    #[test]
    fn only_fresh_results_are_delivered(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in &tr {
            for (r, g) in &rec.d.deliver {
                prop_assert!(rec.fresh.contains(&(*r, *g)), "{:?} {:?} delivered without a fresh result", r, g);
            }
        }
        prop_assume!(decided_something(&tr));
    }

    /// I1, I9, C27: once the floor is drawable, every wanted tile is covered
    /// on the ground, every step, in both swap directions.
    #[test]
    fn the_ground_is_always_covered_once_the_floor_is_in(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in tr.iter().filter(|r| r.floor_in) {
            prop_assert_eq!(rec.d.stats.lost, 0);
            for (tile, _) in &rec.need.drawn {
                prop_assert!(covered(&rec.d, *tile, DEPTH), "{:?} uncovered", tile);
            }
        }
        prop_assume!(tr.iter().any(|r| r.floor_in));
    }

    /// I1 (D-A1): every drawn item wears its drapes, from the first step:
    /// an item standing for a tile that asks for imagery wears a drape on
    /// the GPU, and the budget counts nothing bare.
    #[test]
    fn every_drawn_item_wears_its_drapes_once_the_floor_is_in(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in &tr {
            prop_assert_eq!(rec.d.stats.bare, 0);
            let draped: BTreeSet<TileId> = rec.need.drawn.iter().filter(|(_, n)| n.imagery.is_some()).map(|(t, _)| *t).collect();
            for i in &rec.d.draw.items {
                if i.serves.iter().any(|t| draped.contains(t)) {
                    prop_assert!(!i.drapes.is_empty(), "{:?} drawn bare", i.mesh);
                }
                // Drawn and worn only once acknowledged on the GPU.
                prop_assert!(rec.gpu_before.contains(&i.mesh), "{:?} drawn, not uploaded", i.mesh);
                for x in &i.drapes {
                    prop_assert!(rec.gpu_before.contains(&x.resource), "{:?} worn, not uploaded", x.resource);
                }
            }
        }
        prop_assume!(tr.iter().any(|r| !r.d.draw.items.is_empty()));
    }

    /// I14: no network request for anything held locally, no re-upload of
    /// anything on the GPU.
    #[test]
    fn nothing_held_is_fetched_again(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in &tr {
            for s in &rec.d.start {
                prop_assert!(!rec.gpu_before.contains(&s.resource));
                if s.source == Source::Network {
                    prop_assert!(!rec.stored.contains(&s.resource), "{:?} fetched while stored", s.resource);
                }
            }
            for (r, _) in &rec.d.deliver {
                prop_assert!(!rec.gpu_before.contains(r));
            }
        }
        prop_assume!(decided_something(&tr));
    }

    /// C16, I15: quotas hold per class, and local reads have their own.
    #[test]
    fn quotas_hold_per_class(ops in script()) {
        let cfg = interactive();
        let tr = trace(cfg.clone(), &ops);
        for rec in &tr {
            for (class, n) in &rec.network_after {
                prop_assert!(*n <= cfg.max_in_flight[*class] as usize);
            }
            prop_assert!(rec.d.stats.local_reads <= cfg.max_local_reads);
            prop_assert_eq!(rec.d.stats.duplicates_in_flight, 0);
        }
        prop_assume!(decided_something(&tr));
    }

    /// I2: what is not protected fits in the target after every step; the
    /// overflow is the protected set's alone.
    #[test]
    fn only_the_protected_set_overflows(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in &tr {
            let s = &rec.d.stats;
            for class in Class::ALL {
                prop_assert!(s.gpu[class].minus(s.protected[class]) <= s.target[class]);
            }
        }
        prop_assume!(decided_something(&tr));
    }

    /// I2, review of point 9: no class ever crosses its hard limit, whatever
    /// the urgency, the pressure or the arrivals.
    #[test]
    fn no_class_ever_crosses_its_hard_limit(ops in script()) {
        let mut cfg = interactive();
        cfg.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 6);
        cfg.target[Class::TerrainMesh] = Bytes(MESH.0 * 3);
        cfg.overflow[Class::TerrainMesh] = Bytes(MESH.0);
        let tr = trace(cfg.clone(), &ops);
        for rec in &tr {
            for class in Class::ALL {
                prop_assert!(rec.d.stats.gpu[class] <= cfg.hard_limit[class]);
            }
            // The pool's members together (D-A3) never cross the pool's.
            let pooled = Class::ALL
                .iter()
                .filter(|c| cfg.pool.holds(**c))
                .fold(Bytes::ZERO, |a, c| a.plus(rec.d.stats.gpu[*c]));
            prop_assert!(pooled <= cfg.pool.hard_limit);
        }
        prop_assume!(decided_something(&tr));
    }

    /// C23, I7: the upload plan and the delivery respect their bytes, but for
    /// their first item; the wish list is bounded.
    #[test]
    fn plans_and_queues_are_bounded(ops in script()) {
        let cfg = interactive();
        let tr = trace(cfg.clone(), &ops);
        for rec in &tr {
            let p = &rec.d.upload_plan;
            prop_assert!(p.items.len() <= 1 || p.bytes <= cfg.upload_bytes_per_frame);
            prop_assert!(rec.d.stats.heap_len <= cfg.request_heap);
            prop_assert!(rec.d.deliver.len() <= 1 || rec.d.stats.in_transit <= cfg.delivery_credit);
            prop_assert!(rec.tracked <= 4 * 85 + 16);
        }
        prop_assume!(decided_something(&tr));
    }

    /// C24: each mesh is drawn once, in one role, and a fallback never serves
    /// a tile drawn as itself.
    #[test]
    fn each_mesh_is_drawn_once_in_one_role(ops in script()) {
        let tr = trace(interactive(), &ops);
        for rec in &tr {
            let items = &rec.d.draw.items;
            prop_assert!(items.windows(2).all(|w| w[0].mesh < w[1].mesh));
            for i in items.iter().filter(|i| i.role == Role::Fallback) {
                prop_assert!(i.serves.iter().all(|s| !rec.d.draw.draws(*s)));
            }
        }
        prop_assume!(tr.iter().any(|r| !r.d.draw.items.is_empty()));
    }

    /// I13: under Batch, a ready frame is exact: every wanted tile drawn as
    /// itself with its needed drape; nothing it needs is evicted.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow: a ready batch frame is exact (runs in release in budget-sim), ~16 s in debug")]
    fn a_ready_batch_frame_is_exact(ops in script(), view_seed in any::<u64>()) {
        // A film holds its frame until complete: end on one view, completed.
        // Failures end a film (tested by hand); here every load succeeds.
        let mut ops: Vec<Op> = ops.into_iter().filter(|o| !matches!(o, Op::Fail(_) | Op::Wait(_))).collect();
        for k in 0..16u64 {
            ops.extend([Op::Step(view_seed), Op::Load(k), Op::Step(view_seed), Op::Upload(k)]);
        }
        let tr = trace(batch(), &ops);
        for rec in &tr {
            let wanted: BTreeSet<ResourceId> = rec.need.drawn.iter().map(|(t, _)| ResourceId::Mesh(*t)).collect();
            for e in &rec.d.evict {
                prop_assert!(!wanted.contains(e));
            }
            if rec.d.frame_ready {
                for (tile, _) in &rec.need.drawn {
                    let item = rec.d.draw.get(ResourceId::Mesh(*tile));
                    prop_assert_eq!(item.map(|i| i.role), Some(Role::Exact));
                }
            }
        }
        prop_assume!(tr.iter().any(|r| r.d.frame_ready));
    }
}

/// O1.4: the parents a need tells may form a cycle. The prune's counts of
/// what keeps each tile cannot see one (a cycle holds itself up): a cycle
/// sends the prune back to its whole walk. The need without the cycle, with
/// it (formed by a change), without it again, every load completing, past
/// several prunes (one every eighth step): in a debug build every step's
/// checks hold — the prune frees what its whole walk frees, the support
/// counts what the walk keeps, every pass equals its full recomputation.
#[test]
fn a_cycle_of_parents_prunes_as_the_walk_does() {
    let cycled = |with: bool| {
        let mut need = view(3, false);
        if with {
            // Two tiles, each the other's parent, both drawn.
            let (a, b) = (t(9, 1, 1), t(9, 2, 2));
            need.drawn.push((a, draped(a, 9).with_parent(b)));
            need.drawn.push((b, draped(b, 9).with_parent(a)));
        }
        need
    };
    let mut lock = Budget::new(interactive()).unwrap();
    let mut now = Micros::ZERO;
    let mut last = NeedSet::new();
    for k in 0..72u64 {
        let need = cycled((12..44).contains(&k));
        let delta = NeedDelta::between(&last, &need);
        let d = lock.decide(FrameInput::from_delta(k, now, &delta));
        for s in &d.start {
            lock.on_loaded(s.resource, s.gen, est(s.resource));
        }
        for r in &d.upload_plan.items {
            if let Some((_, g)) = d.deliver.iter().find(|(x, _)| x == r) {
                lock.on_drawable(*r, *g, est(*r).gpu);
            }
        }
        last = need;
        now = now.plus(Micros(16_667));
    }
}

/// The trace is not vacuous: over a long completing script the budget does
/// decide, and the floor comes in.
#[test]
fn a_completing_script_brings_the_floor_in() {
    let mut ops = Vec::new();
    for k in 0..60u64 {
        ops.extend([Op::Step(k % 5), Op::Load(k), Op::Step(k % 5), Op::Upload(k)]);
    }
    let tr = trace(interactive(), &ops);
    assert!(decided_something(&tr));
    assert!(tr.iter().any(|r| r.floor_in));
}

/// I2, a counterexample `only_the_protected_set_overflows` found on
/// 2026-10-20 (random seed), shrunk by proptest and kept as it came.
///
/// At step 15, the first under critical pressure, the pool's target falls to
/// 1 556 425 bytes: the terrain holds 1 024 000, all protected, so the drape's
/// effective target is its floor, 40 % of the pool, 622 570. The drapes hold
/// two unprotected drapes of 349 524, 699 048 bytes: evicting one would leave
/// 349 524, under the floor, so the sweep keeps both (`evict_pooled`: for the
/// pool's sake, only down to its floor) and I2 broke by less than one drape.
/// The floor now yields to I2 (Laurent, 2026-10-21; spec §15.1): a member
/// goes below its floor when, and only as far as, its unprotected bytes
/// would otherwise stay over its target.
#[test]
fn only_the_protected_set_overflows_under_critical_pressure() {
    use Op::*;
    let ops = [
        Step(14221606094138882575),
        Fail(9247058294758764962),
        Step(407097014948790927),
        Step(4602890098571774514),
        Wait(467),
        Fail(2380909755978544125),
        Load(2931322212256554779),
        Step(476479648722239456),
        Load(5583206321300288920),
        Fail(2551855388808382338),
        Step(14912161159751138441),
        Step(7362518111398382727),
        Wait(484),
        Load(6195026662679607468),
        Step(9641043605914621264),
        Fail(1977524987867638),
        Fail(0),
        Step(87764535625442709),
        Upload(981173675061591633),
        Load(4002932718903631496),
        Step(2106386299728441571),
        Step(7251024675101495551),
        Upload(0),
        Step(488645390518),
        Upload(0),
        Upload(0),
        Step(905582427387015119),
        Thermal(0),
        Upload(0),
        Step(1618427100598063901),
        Fail(647557445613936138),
        Load(10851023134809040177),
        Step(1636695720543371659),
        Load(0),
        Load(0),
        Upload(2008301256151071165),
        Step(907489178961695111),
        Pressure(2),
        Step(0),
        Step(0),
        Step(0),
        Step(0),
        Step(0),
    ];
    let tr = trace(interactive(), &ops);
    for (k, rec) in tr.iter().enumerate() {
        let s = &rec.d.stats;
        for class in Class::ALL {
            assert!(
                s.gpu[class].minus(s.protected[class]) <= s.target[class],
                "step {k}, {class:?}: {} bytes on the GPU, {} protected, target {}",
                s.gpu[class].0,
                s.protected[class].0,
                s.target[class].0
            );
        }
    }
}

/// The tiles of the held-ancestry property: every tile of levels 0 to 2,
/// and eight of level 3.
fn tree_tiles() -> Vec<TileId> {
    let mut v = vec![t(0, 0, 0)];
    for l in 1..=2u32 {
        let n = 1u64 << l;
        v.extend((0..n).flat_map(|x| (0..n).map(move |y| t(l, x, y))));
    }
    v.extend((0..4u64).flat_map(|x| (0..2u64).map(move |y| t(3, x, y))));
    v
}

/// One action on the tree: a step (completing what it asked or not), a
/// tile's parent link told otherwise, a tile drawn or not.
#[derive(Clone, Debug)]
enum TreeOp {
    Step { complete: bool },
    Link { tile: u8, kind: u8, other: u8 },
    Toggle { tile: u8 },
}

fn tree_op() -> impl Strategy<Value = TreeOp> {
    prop_oneof![
        4 => any::<bool>().prop_map(|complete| TreeOp::Step { complete }),
        2 => (any::<u8>(), 0u8..3, any::<u8>())
            .prop_map(|(tile, kind, other)| TreeOp::Link { tile, kind, other }),
        2 => any::<u8>().prop_map(|tile| TreeOp::Toggle { tile }),
    ]
}

proptest! {
    #![proptest_config(config())]

    /// O1.4 (`held`): the held set answers which held tiles lie below a
    /// tile — and the levels each walk passes — as the closure of the
    /// parent links does, on any tree the need tells: the quadtree's own
    /// links, links that are not (another tile's, any), none, cycles; while
    /// tiles land, are drawn and held, and their links change. A debug
    /// build compares every step with the closure built from scratch, and
    /// every selection with one read again.
    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "the comparison is the debug build's: cargo test -p tuile-budget --test budget_properties"
    )]
    fn the_held_set_answers_as_the_closure_of_the_parent_links(
        start in prop::collection::vec((0u8..3, any::<u8>(), any::<bool>()), 29),
        ops in prop::collection::vec(tree_op(), 1..60),
    ) {
        let tiles = tree_tiles();
        let n = tiles.len();
        // Per tile: its link (0 the quadtree's, 1 another tile's, 2 none)
        // and whether it is drawn (else an ancestor of the view).
        let mut links: Vec<(u8, u8)> = start.iter().map(|(k, o, _)| (*k, *o)).collect();
        let mut drawn_now: Vec<bool> = start.iter().map(|(_, _, d)| *d).collect();
        let need_of = |links: &[(u8, u8)], drawn_now: &[bool]| {
            let mut ns = NeedSet::default();
            for (i, &id) in tiles.iter().enumerate() {
                let (l, ..) = id.terrain_coord();
                let mut nd = tuile_budget::Need::new(l, Class::TerrainMesh)
                    .with_rect(rect(id))
                    .with_sse_excess(1.0)
                    .with_distance(1_000.0);
                let p = match links[i].0 {
                    0 => parent(id),
                    1 => Some(tiles[usize::from(links[i].1) % n]),
                    _ => None,
                };
                if let Some(p) = p {
                    nd = nd.with_parent(p);
                }
                if drawn_now[i] {
                    ns.drawn.push((id, nd));
                } else {
                    ns.ancestors.push((id, nd));
                }
            }
            ns
        };
        let mut r = Rig::interactive();
        for op in ops {
            match op {
                TreeOp::Step { complete } => {
                    let d = r.step(&need_of(&links, &drawn_now));
                    if complete {
                        r.complete(&d);
                    }
                }
                TreeOp::Link { tile, kind, other } => {
                    links[usize::from(tile) % n] = (kind, other);
                }
                TreeOp::Toggle { tile } => {
                    let i = usize::from(tile) % n;
                    drawn_now[i] = !drawn_now[i];
                }
            }
        }
    }
}

proptest! {
    /// CB2, `Off` unchanged: every RGBA8 and block drape, and every mesh,
    /// crosses as it is held — `transfer == gpu`, nothing transient, no
    /// encode — so plans, ledgers and digests read what they read before
    /// compression had a cost of its own.
    #[test]
    fn uncompressed_costs_are_identities(
        w in 1u32..4_096,
        h in 1u32..4_096,
        format in 0usize..3,
        vertices in 0u64..200_000,
        indices in 0u64..600_000,
        cpu_copy in any::<bool>(),
    ) {
        use tuile_budget::cost::{drape_cost, mesh_cost, TextureFormat};
        let f = [TextureFormat::Rgba8, TextureFormat::Block16, TextureFormat::Block8][format];
        let d = drape_cost(w, h, f);
        prop_assert_eq!(d.transfer, d.gpu);
        prop_assert_eq!((d.transient, d.encode_blocks), (Bytes::ZERO, 0));
        let m = mesh_cost(vertices, 32, indices, cpu_copy);
        prop_assert!(m.is_identity());
        prop_assert!(!d.is_fallback(d.gpu) && !d.is_fallback(Bytes(d.gpu.0 + 1)));
    }
}

proptest! {
    /// CB5, `Off` unchanged: with no block to encode, the encode lane never
    /// binds — `take_with` takes what `take` takes, whatever the carry.
    #[test]
    fn take_with_no_blocks_is_take(
        costs in proptest::collection::vec(1u64..400_000, 1..12),
        cap in 0u64..2_000_000,
        done in 0u64..500_000,
        split in proptest::collection::vec(any::<bool>(), 12),
        carry in any::<i64>(),
    ) {
        use tuile_budget::{EncodeBucket, FrameDeadline, Micros, SwapGroup};
        let queue: Vec<ResourceId> = (0..costs.len())
            .map(|x| ResourceId::Mesh(t(6, x as u64, 0)))
            .collect();
        // Groups: runs of the queue cut where `split` says.
        let mut groups = Vec::new();
        let mut run = Vec::new();
        for (i, r) in queue.iter().enumerate() {
            run.push(*r);
            if split[i] || i + 1 == queue.len() {
                if run.len() > 1 {
                    let mut members = std::mem::take(&mut run);
                    members.sort_unstable();
                    groups.push(SwapGroup { members });
                }
                run.clear();
            }
        }
        let d = FrameDeadline {
            bytes: Bytes(cap),
            time: Micros(1_000),
            encode_blocks: 0,
        };
        let cost = |r: ResourceId| Bytes(costs[queue.iter().position(|q| *q == r).unwrap_or(0)]);
        let plain = d.take(&queue, &groups, Bytes(done), cost);
        let mut bucket = EncodeBucket { carry };
        let with = d.take_with(&queue, &groups, Bytes(done), &mut bucket, |r| (cost(r), 0));
        prop_assert_eq!(plain, with);
        prop_assert_eq!(bucket.carry, carry, "nothing taken from the lane");
    }
}

/// One event of [`the_decoded_tier_holds_what_its_gate_counts`]'s scripts.
#[derive(Clone, Debug)]
enum Landing {
    /// A decision step; the consumer uploads what it plans.
    Step,
    /// Some loads in flight (seeded choice) land.
    Land(u64),
    /// Time passes.
    Wait(u16),
}

fn landing() -> impl Strategy<Value = Landing> {
    prop_oneof![
        4 => Just(Landing::Step),
        3 => any::<u64>().prop_map(Landing::Land),
        1 => (0u16..500).prop_map(Landing::Wait),
    ]
}

proptest! {
    #![proptest_config(config())]

    /// #484 under the hold: meshes land at any size, from a quarter of a
    /// mesh to one and a half times the tier's target, whatever they were
    /// counted at — and the decoded copies never exceed the larger of the
    /// target and the largest copy landed, with what is in transit, at any
    /// step. What the gate admits fits the target, a copy that lands larger
    /// than counted waits as a claim until the gate has room for it, and a
    /// copy larger than the target starts or is admitted alone on the floor
    /// clause. The view is fixed and the GPU full: copies past the GPU's
    /// room wait decoded, wanted, and those the GPU evicts come back to the
    /// gate. A drop of the target is outside this bound.
    #[test]
    fn the_decoded_tier_holds_what_its_gate_counts(
        script in prop::collection::vec(landing(), 1..160)
    ) {
        let quarter = MESH.0 / 4;
        let mut c = Rig::interactive_config();
        c.target[Class::TerrainMesh] = Bytes(MESH.0 * 2);
        c.overflow[Class::TerrainMesh] = Bytes::ZERO;
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3);
        c.decoded_target = Bytes(MESH.0 * 4);
        let target = c.decoded_target;
        let mut largest = Bytes::ZERO;
        let mut r = Rig::new(c);
        let tiles: Vec<_> = (0..8).map(|x| t(3, x, 0)).collect();
        let need = drawn(&tiles);
        for op in &script {
            match *op {
                Landing::Step => {
                    let d = r.step(&need);
                    prop_assert!(
                        d.stats.decoded <= target.max(largest).plus(d.stats.in_transit),
                        "decoded {:?} over the target {:?}, the largest copy {:?}, + in transit {:?}",
                        d.stats.decoded, target, largest, d.stats.in_transit
                    );
                    r.upload(&d);
                }
                Landing::Land(seed) => {
                    let mut m = Mix(seed);
                    let done: Vec<_> = r.pending.iter().map(|(x, g)| (*x, *g)).collect();
                    for (x, g) in done {
                        if m.chance(60) {
                            r.pending.remove(&x);
                            let size = Bytes(quarter * (m.next() % 24 + 1));
                            largest = largest.max(size);
                            r.b.on_loaded(x, g, tuile_budget::cost::Cost::flat(size));
                        }
                    }
                }
                Landing::Wait(ms) => r.now = r.now.plus(Micros::from_millis(u64::from(ms))),
            }
        }
    }
}

/// #484, I7: a counterexample to the decoded tier's bound as it stood
/// before the copies in transit were counted apart, found on main on
/// 2026-12-21 (random seed), shrunk by proptest and kept as it came. A
/// drape of the floor started as a preload, uncounted; the floor's other
/// drape started beside it, admitted with nothing counted; both landed,
/// and at the next step the first, wanted as the floor, was delivered
/// into transit though the gate had not admitted it.
///
/// A delivery now asks the gate for a copy it has not admitted
/// (`claim_admitted`): the first drape, refused, is not handed to transit
/// and waits decoded, a copy the tier may release. So the gate refuses a
/// delivery (`claims_refused`) — at the step where the delivery into
/// transit used to happen — no step of the script holds a copy in
/// transit, the tier holds a copy at its end, and on every step the tier
/// holds its target beside the copies in transit, counted apart.
#[test]
fn a_claim_the_gate_refused_waits_decoded_and_never_enters_transit() {
    let ops = [
        Op::Step(0),
        Op::Fail(1443572618267882568),
        Op::Step(0),
        Op::Fail(173951777336051317),
        Op::Step(1404016386473352632),
        Op::Wait(467),
        Op::Step(7642892251649169759),
        Op::Fail(819724592483206189),
        Op::Step(0),
        Op::Load(4299885529868051758),
        Op::Step(9913938083975147423),
        Op::Step(0),
    ];
    let tr = trace(small_decoded_tier(), &ops);
    let last = tr.last().expect("steps");
    assert!(
        last.d.stats.decoded > Bytes::ZERO,
        "the script no longer lands the floor's drapes: it proves nothing"
    );
    // The step the floor's drapes land at, where the first used to be
    // delivered into transit: the gate refuses it there.
    let landing = tr
        .iter()
        .position(|rec| rec.landed > Bytes::ZERO)
        .expect("the floor's drapes land");
    assert!(
        tr[landing].d.stats.claims_refused > 0,
        "step {landing}: the gate refused no delivery, so the script proves nothing"
    );
    for (i, rec) in tr.iter().enumerate() {
        assert_eq!(
            rec.d.stats.in_transit,
            Bytes::ZERO,
            "step {i}: a copy the gate refused went to transit"
        );
        assert!(within_the_decoded_tier(rec), "{}", decoded_overrun(rec));
    }
}

/// #484, the same script as the case above, against the bound without the
/// copies in transit: the gate refuses the first drape's claim (the second
/// holds the room), and a claim the gate has not admitted is not delivered,
/// so the tier never holds two copies over a target smaller than one.
#[test]
fn the_decoded_tier_holds_its_target_after_two_landings_and_a_still_step() {
    let ops = [
        Op::Step(0),
        Op::Fail(1443572618267882568),
        Op::Step(0),
        Op::Fail(173951777336051317),
        Op::Step(1404016386473352632),
        Op::Wait(467),
        Op::Step(7642892251649169759),
        Op::Fail(819724592483206189),
        Op::Step(0),
        Op::Load(4299885529868051758),
        Op::Step(9913938083975147423),
        Op::Step(0),
    ];
    let mut cfg = interactive();
    cfg.decoded_target = Bytes(MESH.0 * 2);
    let one = est(dr(t(0, 0, 0), 0)).gpu.max(MESH);
    let tr = trace(cfg.clone(), &ops);
    for rec in &tr {
        let bound = cfg.decoded_target.plus(rec.landed).plus(one);
        assert!(
            rec.d.stats.decoded <= bound,
            "decoded {:?} over the target {:?} + landed {:?} + one copy {:?}",
            rec.d.stats.decoded,
            cfg.decoded_target,
            rec.landed,
            one
        );
    }
}

/// #484, I7: a copy in transit, counted apart from the decoded tier. A
/// random script (seed 227 of a search over short scripts, kept as it
/// came) whose steps 4 and 5 (from 0) hold a delivery in transit beside
/// decoded copies. On every step the decoded tier holds its target, the
/// copies landed since the step before and one copy, beside the copies in
/// transit; and, each by itself, the decoded bytes hold that bound without
/// the transit, and the copies in transit hold the delivery credit, the
/// consumer's bound.
#[test]
fn a_copy_in_transit_is_counted_apart_from_the_decoded_tier() {
    let ops = [
        Op::Load(4586724475921752687),
        Op::Step(4257128463027075981),
        Op::Load(7702617748583167838),
        Op::Upload(8470192222394338348),
        Op::Step(0),
        Op::Step(852623927850463509),
        Op::Step(0),
        Op::Load(15369876122161072906),
        Op::Step(0),
        Op::Step(0),
    ];
    let cfg = small_decoded_tier();
    let tr = trace(cfg.clone(), &ops);
    for i in [4, 5] {
        let stats = &tr.get(i).expect("six steps").d.stats;
        assert!(
            stats.in_transit > Bytes::ZERO && stats.decoded > Bytes::ZERO,
            "step {i}: no copy in transit beside decoded copies ({:?} in transit, {:?} \
             decoded): the script proves nothing",
            stats.in_transit,
            stats.decoded
        );
    }
    let one = est(dr(t(0, 0, 0), 0)).gpu.max(MESH);
    for (i, rec) in tr.iter().enumerate() {
        assert!(
            within_the_decoded_tier(rec),
            "step {i}: {}",
            decoded_overrun(rec)
        );
        let tier = cfg.decoded_target.plus(rec.landed).plus(one);
        assert!(
            rec.d.stats.decoded <= tier,
            "step {i}: decoded {:?} over the target + landed + one copy = {tier:?}",
            rec.d.stats.decoded
        );
        assert!(
            rec.d.stats.in_transit <= cfg.delivery_credit,
            "step {i}: in transit {:?} over the delivery credit {:?}",
            rec.d.stats.in_transit,
            cfg.delivery_credit
        );
    }
}
