// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! M1 of `docs/explorations/budget-preload-by-expected-value.md`: the loads'
//! times and the need's arrival rate are measured, and only measured.
//!
//! Each test drives the behaviour through a budget played by hand (`Rig`)
//! and a meter shown every step with the events the host applied, then
//! reads what the meter publishes. The control of each is the same run
//! with the measure not moving: the decisions' digest, which no timing
//! enters.

#![allow(clippy::unwrap_used, clippy::panic)]

mod budget_common;

use budget_common::*;
use tuile_budget::{
    BudgetConfig, BudgetEvent, BudgetMeter, BudgetObserver, BudgetSignals, Class, Decisions,
    Failure, Micros, NeedSet, Pressure, Thermal,
};

/// A rig whose steps are shown to a meter with the events applied before
/// each, as a host records them.
struct Timed {
    r: Rig,
    meter: BudgetMeter,
    events: Vec<BudgetEvent>,
    step: u64,
}

impl Timed {
    fn new(cfg: BudgetConfig) -> Self {
        Timed {
            meter: BudgetMeter::new(&cfg),
            r: Rig::new(cfg),
            events: Vec::new(),
            step: 0,
        }
    }

    /// The time of the step about to be taken.
    fn now(&self) -> Micros {
        self.r.now
    }

    fn step(&mut self, need: &NeedSet) -> Decisions {
        let now = self.r.now;
        let frame = self.r.frame;
        let d = self.r.step(need);
        let events = std::mem::take(&mut self.events);
        self.meter.step(&tuile_budget::StepRecord {
            step: self.step,
            frame,
            now,
            views_changed: false,
            eyes: 1,
            need,
            events: &events,
            presence: &[],
            decisions: &d,
            ledger: self.r.b.ledger(),
            pressure: Pressure::Normal,
            thermal: Thermal::Nominal,
            decide_wall: None,
        });
        self.step += 1;
        d
    }

    /// Every load the rig has pending lands.
    fn land(&mut self) {
        for (r, g) in std::mem::take(&mut self.r.pending) {
            let cost = est(r);
            self.r.b.on_loaded(r, g, cost);
            self.events.push(BudgetEvent::Loaded(r, g, cost));
        }
    }

    /// Every plan item `d` asks to upload is drawable.
    fn draw(&mut self, d: &Decisions) {
        for r in &d.upload_plan.items {
            if let Some(g) = self.r.delivered.get(r) {
                let actual = est(*r).gpu;
                self.r.b.on_drawable(*r, *g, actual);
                self.events.push(BudgetEvent::Drawable(*r, *g, actual));
            }
        }
    }

    fn s(&self) -> BudgetSignals {
        self.meter.signals()
    }
}

fn one_at_a_time() -> BudgetConfig {
    let mut c = Rig::interactive_config();
    c.max_in_flight[Class::TerrainMesh] = 1;
    c
}

/// The queue: three tiles ranked at once under a quota of one wait their
/// turn, and the wait is the time since they were first ranked.
#[test]
fn a_load_waits_in_the_queue_from_the_step_it_was_first_ranked() {
    let tiles = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0)];
    let need = drawn(&tiles);
    let mut m = Timed::new(one_at_a_time());
    let mut waits = Vec::new();
    for _ in 0..12 {
        let now = m.now();
        let d = m.step(&need);
        for w in &d.timings.queue_waits {
            // All three were first ranked at step 0, at time 0.
            assert_eq!(w.wait, Some(now), "waited since the first step");
            assert!(w.need && w.class == Class::TerrainMesh);
            waits.push(w.wait.unwrap());
        }
        m.land();
        m.draw(&d);
    }
    assert_eq!(waits.len(), 3, "three loads started: {waits:?}");
    assert_eq!(waits[0], Micros::ZERO, "the first starts at once");
    assert!(waits[1] > Micros::ZERO && waits[2] > waits[1], "{waits:?}");
    // The meter has them by class, level and kind.
    let q = &m.s().timings.queue[Class::TerrainMesh][3][0];
    assert_eq!(q.count(), 3);
    assert_eq!(q.sum_micros, waits.iter().map(|w| w.0).sum::<u64>());
}

/// The arrivals: what is first ranked for a load counts once, as a need;
/// the same need again counts for nothing.
#[test]
fn a_resource_arrives_once() {
    let tiles = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0)];
    let need = drawn(&tiles);
    let mut m = Timed::new(one_at_a_time());
    let first = m.step(&need);
    assert_eq!(first.timings.arrivals[0][Class::TerrainMesh], 3);
    assert_eq!(first.timings.arrivals[1][Class::TerrainMesh], 0);
    let second = m.step(&need);
    assert_eq!(second.timings.arrivals[0][Class::TerrainMesh], 0);
    let s = m.s().timings;
    assert_eq!(s.arrivals[0][Class::TerrainMesh], 3);
    assert_eq!(s.need_arrivals_peak[Class::TerrainMesh], 0, "no second yet");
}

/// A preload that becomes the need arrives as a need, and its wait as a
/// need runs from then, not from its first ranking.
#[test]
fn a_preload_that_becomes_the_need_waits_as_a_need_from_then() {
    let a = t(3, 0, 0);
    let b = t(3, 1, 0);
    let mut preloads = NeedSet::default();
    preloads.candidates.push((a, posed(need(a))));
    preloads.candidates.push((b, posed(need(b))));
    // Quota zero for the network is not available: hold the quota with a
    // tile that never lands, so that the preloads wait behind it.
    let held = t(3, 5, 0);
    let mut cfg = one_at_a_time();
    cfg.max_in_flight[Class::TerrainMesh] = 1;
    let mut m = Timed::new(cfg);
    let mut with_held = preloads.clone();
    with_held.drawn.push((held, need(held)));
    let d0 = m.step(&with_held);
    assert_eq!(d0.start.len(), 1, "the slot is the need's");
    assert_eq!(d0.timings.arrivals[0][Class::TerrainMesh], 1);
    assert_eq!(
        d0.timings.arrivals[1][Class::TerrainMesh],
        2,
        "the preloads"
    );
    for _ in 0..10 {
        m.step(&with_held);
    }
    // The view turns: `a` is wanted on screen, ten steps later.
    let promoted_at = m.now();
    let mut turned = NeedSet::default();
    turned.drawn.push((held, need(held)));
    turned.drawn.push((a, need(a)));
    turned.candidates.push((b, posed(need(b))));
    let d = m.step(&turned);
    assert_eq!(
        d.timings.arrivals[0][Class::TerrainMesh],
        1,
        "`a` arrives again, as a need"
    );
    // The held tile lands; the slot frees; `a` starts.
    m.land();
    let mut waited = None;
    for _ in 0..6 {
        let d = m.step(&turned);
        for w in &d.timings.queue_waits {
            if w.resource == tuile_budget::ResourceId::Mesh(a) {
                waited = Some((w.need, w.wait.unwrap(), m.now()));
            }
        }
        m.land();
    }
    let (need_kind, wait, _) = waited.expect("`a` started");
    assert!(need_kind, "it started as a need");
    assert!(
        wait < Micros(m.now().0 - promoted_at.0 + 1),
        "counted from the promotion, not from step 0: {wait:?}"
    );
    assert!(
        wait < Micros(10 * 16_667),
        "well under the ten steps it spent as a preload: {wait:?}"
    );
}

/// Service and upload: from the start to the host's `on_loaded`, then to
/// `on_drawable`, in the steps' time.
#[test]
fn service_and_upload_are_timed_from_the_hosts_events() {
    let tile = t(3, 0, 0);
    let need = drawn(&[tile]);
    let mut m = Timed::new(Rig::interactive_config());
    let started = m.now();
    let d = m.step(&need);
    assert_eq!(d.start.len(), 1);
    // The load takes five steps to land.
    for _ in 0..5 {
        m.step(&need);
    }
    let landed = m.now();
    m.land();
    // The step that applies it, and then the uploads.
    let mut loaded_at = None;
    for _ in 0..10 {
        let at = m.now();
        let d = m.step(&need);
        if loaded_at.is_none() && !d.deliver.is_empty() {
            loaded_at = Some(at);
        }
        m.draw(&d);
    }
    let s = m.s().timings;
    let svc = &s.service[Class::TerrainMesh][3][1];
    assert_eq!(svc.count(), 1, "one load served, from the network");
    assert_eq!(
        svc.sum_micros,
        landed.since(started).0,
        "from its start to the step that applied `on_loaded`"
    );
    // `land` queued the event for the step at `landed`.
    let up = &s.upload[Class::TerrainMesh][3][0];
    assert_eq!(up.count(), 1, "one upload, as a need");
    assert!(up.sum_micros <= 4 * 16_667, "{}", up.sum_micros);
}

/// A load that fails before it lands is an aborted load, not a service.
#[test]
fn a_failed_load_is_counted_aborted_not_served() {
    let tile = t(3, 0, 0);
    let need = drawn(&[tile]);
    let mut m = Timed::new(Rig::interactive_config());
    m.step(&need);
    for (r, g) in std::mem::take(&mut m.r.pending) {
        m.r.b.on_failed(r, g, Failure::Transient);
        m.events.push(BudgetEvent::Failed(r, g, Failure::Transient));
    }
    m.step(&need);
    let s = m.s().timings;
    assert_eq!(s.aborted[0][Class::TerrainMesh], 1);
    assert_eq!(s.service[Class::TerrainMesh][3][1].count(), 0);
}

/// The need's arrival rate: the most arrivals in one second, and the need
/// in the system, since the last publish.
#[test]
fn the_arrival_peak_and_the_need_in_the_system_are_read_per_publish() {
    let burst: Vec<_> = (0..20).map(|x| t(4, x, 0)).collect();
    let need = drawn(&burst);
    let mut m = Timed::new(one_at_a_time());
    for _ in 0..80 {
        m.step(&need);
    }
    let s = m.meter.publish().timings;
    assert_eq!(s.need_arrivals_peak[Class::TerrainMesh], 20);
    assert!(
        s.need_in_system_peak[Class::TerrainMesh] >= 19,
        "queued and in flight: {}",
        s.need_in_system_peak[Class::TerrainMesh]
    );
    // The peaks start again with the publish; the totals do not.
    for _ in 0..80 {
        m.step(&need);
    }
    let s = m.meter.publish().timings;
    assert_eq!(s.need_arrivals_peak[Class::TerrainMesh], 0);
    assert_eq!(s.arrivals[0][Class::TerrainMesh], 20);
}

/// The histograms leave as cumulative buckets: monotone, ending at
/// `+Inf` with the count, in closed label sets; a cell with no wait leaves
/// nothing.
#[test]
fn the_histograms_are_exposed_as_cumulative_buckets() {
    let tiles = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0)];
    let need = drawn(&tiles);
    let mut m = Timed::new(one_at_a_time());
    for _ in 0..12 {
        let d = m.step(&need);
        m.land();
        m.draw(&d);
    }
    let series = m.s().series();
    let cell: Vec<_> = series
        .iter()
        .filter(|(n, l, _)| {
            *n == "load_queue_ms_bucket"
                && l.contains(&("class", "terrain_mesh"))
                && l.contains(&("level", "3"))
                && l.contains(&("kind", "need"))
        })
        .collect();
    assert!(!cell.is_empty(), "the queue cell is exposed");
    let values: Vec<f64> = cell.iter().map(|s| s.2).collect();
    assert!(values.windows(2).all(|w| w[0] <= w[1]), "{values:?}");
    let inf = cell.last().unwrap();
    assert!(inf.1.contains(&("le", "+Inf")), "ends at +Inf");
    assert_eq!(inf.2, 3.0, "the three loads");
    let count = series
        .iter()
        .find(|(n, l, _)| *n == "load_queue_ms_count" && l.contains(&("level", "3")))
        .unwrap();
    assert_eq!(count.2, 3.0);
    assert!(
        !series
            .iter()
            .any(|(n, l, _)| *n == "load_queue_ms_bucket" && l.contains(&("level", "9"))),
        "no wait at level 9, no series"
    );
    // One cell is at most one series per bucket plus +Inf, count and sum.
    assert!(cell.len() + 2 <= 20);
}

/// Nothing the measures hold enters a decision: the digest of a step
/// does not see the timings, which are statistics.
#[test]
fn the_timings_are_out_of_the_decisions_digest() {
    let tiles = [t(3, 0, 0), t(3, 1, 0)];
    let need = drawn(&tiles);
    let mut r = Rig::interactive();
    let d = r.step(&need);
    let mut other = d.clone();
    other.timings.queue_waits.clear();
    other.timings.arrivals = Default::default();
    assert_ne!(d.timings, other.timings, "the control: they differ");
    assert_eq!(d.digest(), other.digest());
}
