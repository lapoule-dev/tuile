// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The observability contract (spec §16, test plan §2.8): every signal of
//! the `BudgetMeter` moves when its behaviour happens and stays still when
//! it does not. Each test drives the behaviour and its control — through the
//! budget where the budget can be made to do it, through a fabricated
//! record where the budget forbids it (a bare item, a duplicate in flight:
//! the signal is the alarm for what must never happen).

#![allow(clippy::unwrap_used, clippy::panic)]

mod budget_common;

use budget_common::*;
use tuile_budget::{
    check, BudgetConfig, BudgetMeter, BudgetObserver, BudgetSignals, Bytes, Class, Decisions,
    EyeCoverage, FrameDeadline, FrameRecord, LayerId, Micros, NeedSet, Pressure, ResourceId,
    StepRecord, Thermal, Violations,
};

const RED: &str = "the signal did not move";

/// A rig whose every step is shown to a meter, as a host would.
struct Metered {
    r: Rig,
    meter: BudgetMeter,
    step: u64,
    still: bool,
    pressure: Pressure,
    thermal: Thermal,
    wall: Micros,
}

impl Metered {
    fn new(cfg: BudgetConfig) -> Self {
        Metered {
            meter: BudgetMeter::new(&cfg),
            r: Rig::new(cfg),
            step: 0,
            still: true,
            pressure: Pressure::Normal,
            thermal: Thermal::Nominal,
            wall: Micros(100),
        }
    }

    fn interactive() -> Self {
        Metered::new(Rig::interactive_config())
    }

    fn step(&mut self, need: &NeedSet) -> Decisions {
        let now = self.r.now;
        let frame = self.r.frame;
        let d = self.r.step(need);
        let rec = StepRecord {
            step: self.step,
            frame,
            now,
            views_changed: !self.still,
            eyes: 1,
            need,
            events: &[],
            presence: &[],
            decisions: &d,
            ledger: self.r.b.ledger(),
            pressure: self.pressure,
            thermal: self.thermal,
            decide_wall: Some(self.wall),
        };
        self.meter.step(&rec);
        self.step += 1;
        d
    }

    fn settle(&mut self, need: &NeedSet, max: usize) -> Decisions {
        for (r, g) in std::mem::take(&mut self.r.pending) {
            self.r.b.on_loaded(r, g, est(r));
        }
        let mut last = self.step(need);
        for _ in 0..max {
            if last.start.is_empty() && last.deliver.is_empty() && last.upload_plan.items.is_empty()
            {
                break;
            }
            self.r.complete(&last);
            last = self.step(need);
        }
        last
    }

    fn idle(&mut self, need: &NeedSet, d: Micros) {
        let end = self.r.now.plus(d);
        while self.r.now < end {
            self.step(need);
        }
    }

    fn s(&self) -> BudgetSignals {
        self.meter.signals()
    }
}

/// A record of fabricated decisions, for what the budget forbids.
fn fabricated(meter: &mut BudgetMeter, need: &NeedSet, d: &Decisions, step: u64) {
    meter.step(&StepRecord {
        step,
        frame: step,
        now: Micros(step * 16_667),
        views_changed: false,
        eyes: 1,
        need,
        events: &[],
        presence: &[],
        decisions: d,
        ledger: Default::default(),
        pressure: Pressure::Normal,
        thermal: Thermal::Nominal,
        decide_wall: None,
    });
}

fn floored() -> BudgetConfig {
    let mut c = Rig::interactive_config();
    c.pinned_level = Some(0);
    c
}

/// I1: `lost_tiles` counts a wanted tile with no cover once the floor is
/// in, and `lost_tile_steps_total` keeps it.
#[test]
fn the_lost_tiles_signal_counts_a_wanted_tile_with_no_cover() {
    let mut m = Metered::new(floored());
    let root = t(0, 0, 0);
    let floor = drawn_draped(&[root], 0);
    m.settle(&floor, 20);
    // Ground of another tree: no ancestor can stand for it. (Ground: a 3D
    // Tiles tile not drawn is never lost — the ground under it is drawn.)
    let other = tuile_budget::TileId(u64::MAX - 7);
    let mut need = floor.clone();
    need.drawn
        .push((other, tuile_budget::Need::new(5, Class::TerrainMesh)));
    let d = m.step(&need);
    assert!(d.stats.floor_in, "the floor is in");
    assert_eq!(m.s().lost_tiles, 1, "{RED}");
    assert_eq!(m.s().lost_tile_steps_total, 1);
    m.settle(&need, 20);
    assert_eq!(m.s().lost_tiles, 0, "drawable now");
    let mut control = Metered::new(floored());
    control.settle(&floor, 20);
    assert_eq!(
        control.s().lost_tile_steps_total,
        0,
        "no lost tile, no count"
    );
}

/// I1 (D-A1): `bare_items` counts an item drawn without its drapes. The
/// budget never draws one; the signal is the alarm, fed a record that does.
#[test]
fn the_bare_items_signal_counts_an_item_without_its_drapes() {
    let mut meter = BudgetMeter::new(&floored());
    let need = NeedSet::default();
    let mut d = Decisions::default();
    fabricated(&mut meter, &need, &d, 0);
    assert_eq!(meter.signals().bare_item_steps_total, 0);
    d.stats.bare = 2;
    fabricated(&mut meter, &need, &d, 1);
    assert_eq!(meter.signals().bare_items, 2, "{RED}");
    assert_eq!(meter.signals().bare_item_steps_total, 2);
    assert_eq!(
        meter.signals().invariant_violations_total[0],
        1,
        "I1 counted"
    );
}

/// P1.1: `floor_in` rises once the floor's mesh and drape are both
/// drawable, and `floor_seconds` holds when.
#[test]
fn the_floor_signal_rises_once_mesh_and_drape_are_drawable() {
    let mut m = Metered::new(floored());
    let root = t(0, 0, 0);
    let need = drawn_draped(&[root], 0);
    m.step(&need);
    m.r.load_where(|x| x == ResourceId::Mesh(root));
    for _ in 0..3 {
        let d = m.step(&need);
        m.r.upload(&d);
    }
    assert!(!m.s().floor_in, "the mesh alone is not the floor");
    assert_eq!(m.s().floor_micros, None);
    m.settle(&need, 20);
    assert!(m.s().floor_in, "{RED}");
    assert!(m.s().floor_micros.is_some_and(|f| f > 0));
}

/// I2: `bytes{class,state}` splits drawable from in transit.
#[test]
fn the_bytes_signal_splits_drawable_from_in_transit() {
    let mut m = Metered::interactive();
    let a = t(3, 1, 1);
    let need = drawn(&[a]);
    let d = m.step(&need);
    m.r.load(&d);
    let d = m.step(&need);
    assert!(!d.deliver.is_empty());
    let mesh = m.s().bytes[Class::TerrainMesh];
    assert_eq!(mesh, [0, MESH.0], "in transit, not drawable: {RED}");
    m.r.upload(&d);
    m.step(&need);
    assert_eq!(m.s().bytes[Class::TerrainMesh], [MESH.0, 0], "drawable");
    assert_eq!(m.s().bytes[Class::Drape], [0, 0], "no drape asked for");
}

/// I2, P3.2: `over_target_seconds_total` runs only while a class is over
/// its target.
#[test]
fn the_over_target_seconds_run_only_while_over() {
    let mut c = Rig::interactive_config();
    c.target[Class::TerrainMesh] = Bytes(MESH.0 * 2);
    let mut m = Metered::new(c);
    let tiles: Vec<_> = (0..4).map(|x| t(4, x, 0)).collect();
    m.settle(&drawn(&tiles), 30);
    let before = m.s().over_target_micros_total[Class::TerrainMesh];
    m.idle(&drawn(&tiles), Micros::from_millis(500));
    let over = m.s().over_target_micros_total[Class::TerrainMesh] - before;
    assert!(over >= 450_000, "{RED}: {over} µs over target in 500 ms");
    let mut control = Metered::interactive();
    control.settle(&drawn(&tiles), 30);
    control.idle(&drawn(&tiles), Micros::from_millis(500));
    assert_eq!(control.s().over_target_micros_total[Class::TerrainMesh], 0);
}

/// I3: `converged_seconds` measures from the views going still, once per
/// still interval; `unconverged_seconds` grows while still and not there.
#[test]
fn the_converged_seconds_measure_from_the_stop() {
    let mut m = Metered::interactive();
    let a = t(3, 2, 2);
    m.still = false;
    m.step(&drawn(&[a]));
    m.still = true;
    for _ in 0..3 {
        m.step(&drawn(&[a]));
    }
    assert!(m.s().unconverged_micros > 0, "still and not converged");
    m.settle(&drawn(&[a]), 20);
    m.idle(&drawn(&[a]), Micros::from_millis(200));
    let s = m.s();
    assert!(s.converged, "{RED}");
    assert_eq!(s.converged_micros.count, 1, "once per still interval");
    assert!(s.converged_micros.sum > 0);
    assert_eq!(s.unconverged_micros, 0);
    let mut moving = Metered::interactive();
    moving.still = false;
    moving.settle(&drawn(&[a]), 20);
    assert_eq!(
        moving.s().converged_micros.count,
        0,
        "never still, never timed"
    );
}

/// I4: `flaps_total{kind}` counts a tile's second level change within ten
/// seconds while the views are still.
#[test]
fn the_flaps_signal_counts_a_second_change_within_ten_seconds() {
    let a = t(3, 2, 2);
    let mut m = Metered::interactive();
    for level in [3, 6, 3] {
        m.settle(&drawn_draped(&[a], level), 20);
    }
    assert_eq!(m.s().flaps_total, [0, 1], "{RED}");
    let mut once = Metered::interactive();
    for level in [3, 6] {
        once.settle(&drawn_draped(&[a], level), 20);
    }
    assert_eq!(once.s().flaps_total, [0, 0], "one change is no flap");
    let mut slow = Metered::interactive();
    slow.settle(&drawn_draped(&[a], 3), 20);
    slow.settle(&drawn_draped(&[a], 6), 20);
    slow.idle(&drawn_draped(&[a], 6), Micros::from_secs(11));
    slow.settle(&drawn_draped(&[a], 3), 20);
    assert_eq!(
        slow.s().flaps_total,
        [0, 0],
        "changes 11 s apart are no flap"
    );
}

/// One network load of terrain in flight at a time: a second needed one
/// exchanges for it.
fn one_slot() -> Metered {
    let mut c = Rig::interactive_config();
    c.max_in_flight[Class::TerrainMesh] = 1;
    Metered::new(c)
}

/// I5: `cancels_total{reason}` names the exchange and the timeout.
#[test]
fn the_cancels_signal_names_the_exchange_and_the_timeout() {
    let a = t(3, 1, 1);
    let b = t(3, 6, 6);
    let mut m = one_slot();
    m.step(&drawn(&[a]));
    m.idle(&drawn(&[b]), Micros::from_secs(1));
    assert_eq!(m.s().cancels_total[0], 1, "{RED}: exchanged");
    let mut m = Metered::interactive();
    m.step(&drawn(&[a]));
    m.r.pending.clear();
    m.idle(&drawn(&[a]), Micros::from_secs(5));
    assert!(m.s().cancels_total[1] >= 1, "{RED}: timeout");
    let mut still = Metered::interactive();
    still.settle(&drawn(&[a]), 20);
    still.idle(&drawn(&[a]), Micros::from_secs(5));
    assert_eq!(still.s().cancels_total, [0, 0, 0]);
}

/// P2.2: `wasted_starts_total{class}` counts a start the view left before
/// it was delivered.
#[test]
fn the_wasted_starts_signal_counts_a_start_the_view_left() {
    let (a, b) = (t(3, 1, 1), t(3, 6, 6));
    let mut m = one_slot();
    m.step(&drawn(&[a]));
    m.idle(&drawn(&[b]), Micros::from_secs(1));
    assert_eq!(m.s().wasted_starts_total[Class::TerrainMesh], 1, "{RED}");
    let mut kept = Metered::interactive();
    kept.settle(&drawn(&[a]), 20);
    kept.idle(&drawn(&[a]), Micros::from_secs(1));
    assert_eq!(kept.s().wasted_starts_total[Class::TerrainMesh], 0);
}

/// I14, I15: `starts_total{class,source}` splits local reads from network
/// loads.
#[test]
fn the_starts_signal_splits_local_from_network() {
    let (a, b) = (t(3, 1, 1), t(3, 6, 6));
    let mut m = Metered::interactive();
    m.r.store.0.insert(ResourceId::Mesh(a));
    m.step(&drawn(&[a, b]));
    assert_eq!(m.s().starts_total[Class::TerrainMesh], [1, 1, 0], "{RED}");
    assert_eq!(m.s().starts_total[Class::Drape], [0, 0, 0]);
}

/// I15: `local_waits_total` counts a stored resource left behind a network
/// load. The budget's separate quotas forbid it; the signal is the alarm.
#[test]
fn the_local_waits_signal_counts_a_stored_tile_left_behind_the_network() {
    let mut meter = BudgetMeter::new(&Rig::interactive_config());
    let need = NeedSet::default();
    let mut d = Decisions::default();
    fabricated(&mut meter, &need, &d, 0);
    assert_eq!(meter.signals().local_waits_total, 0);
    d.stats.local_waits = 1;
    fabricated(&mut meter, &need, &d, 1);
    assert_eq!(meter.signals().local_waits_total, 1, "{RED}");
    // And the budget's own count stays 0 with a full local quota.
    let mut c = Rig::interactive_config();
    c.max_local_reads = 1;
    let mut m = Metered::new(c);
    let tiles: Vec<_> = (0..4).map(|x| t(4, x, 0)).collect();
    for x in &tiles {
        m.r.store.0.insert(ResourceId::Mesh(*x));
    }
    m.step(&drawn(&tiles));
    assert_eq!(m.s().local_waits_total, 0);
}

/// I14: `thrash_total` counts a network refetch within ten seconds of an
/// eviction; `rereads_total` a local one.
#[test]
fn the_thrash_signal_counts_a_refetch_within_ten_seconds() {
    let a = t(3, 1, 1);
    let others: Vec<_> = (0..3).map(|x| t(4, x, 9)).collect();
    let run = |stored: bool| {
        let mut c = Rig::interactive_config();
        c.target[Class::TerrainMesh] = Bytes(MESH.0 * 2);
        c.overflow[Class::TerrainMesh] = Bytes::ZERO;
        c.decoded_target = Bytes::ZERO;
        let mut m = Metered::new(c);
        m.settle(&drawn(&[a]), 20);
        if stored {
            m.r.store.0.insert(ResourceId::Mesh(a));
        }
        m.settle(&drawn(&others), 40);
        m.settle(&drawn(&[a]), 40);
        m.s()
    };
    let net = run(false);
    assert!(net.thrash_total >= 1, "{RED}: thrash");
    assert_eq!(net.rereads_total, 0);
    let local = run(true);
    assert_eq!(local.thrash_total, 0);
    assert!(local.rereads_total >= 1, "{RED}: rereads");
}

/// I11, P3.2: `evictions_total{class,reason}` names the sweep, the
/// pressure and the admission.
#[test]
fn the_evictions_signal_names_its_reason() {
    let tiles: Vec<_> = (0..6).map(|x| t(4, x, 0)).collect();
    let more: Vec<_> = (0..6).map(|x| t(4, x, 9)).collect();
    let mut c = Rig::interactive_config();
    c.target[Class::TerrainMesh] = Bytes(MESH.0 * 4);
    c.overflow[Class::TerrainMesh] = Bytes::ZERO;
    let mut m = Metered::new(c.clone());
    m.settle(&drawn(&tiles), 30);
    m.settle(&drawn(&more), 30);
    let e = m.s().evictions_total[Class::TerrainMesh];
    assert!(e[0] + e[2] > 0, "{RED}: sweep or admission");
    let mut p = Metered::new(c);
    p.settle(&drawn(&tiles), 30);
    p.r.b.set_pressure(Pressure::Warning);
    p.pressure = Pressure::Warning;
    p.settle(&drawn(&tiles[..1]), 30);
    assert!(
        p.s().evictions_total[Class::TerrainMesh][1] > 0,
        "{RED}: pressure"
    );
    let mut quiet = Metered::interactive();
    quiet.settle(&drawn(&tiles), 30);
    assert_eq!(quiet.s().evictions_total[Class::TerrainMesh], [0; 5]);
}

/// `bytes_by_level{class,state,level}` splits `bytes` by the level of each
/// resource and sums back to it; `evictions_by_level_total{class,level}`
/// counts the sweep's, the pressure's and the admission's evictions at the
/// evicted resource's level, and sums back to theirs.
#[test]
fn the_per_level_signals_split_the_bytes_and_the_evictions() {
    let coarse: Vec<_> = (0..3).map(|x| t(3, x, 0)).collect();
    let fine: Vec<_> = (0..4).map(|x| t(5, x, 9)).collect();
    let mut c = Rig::interactive_config();
    c.target[Class::TerrainMesh] = Bytes(MESH.0 * 4);
    c.overflow[Class::TerrainMesh] = Bytes::ZERO;
    let mut m = Metered::new(c);
    let mut both = coarse.clone();
    both.extend(&fine[..1]);
    m.settle(&drawn(&both), 30);
    let s = m.s();
    let mesh = s.bytes_by_level[Class::TerrainMesh];
    assert_eq!(mesh[3][0], MESH.0 * 3, "{RED}: three meshes at level 3");
    assert_eq!(mesh[5][0], MESH.0, "{RED}: one at level 5");
    let total = |s: &BudgetSignals, c: Class, i: usize| -> u64 {
        s.bytes_by_level[c].iter().map(|v| v[i]).sum()
    };
    for c in Class::ALL {
        assert_eq!(total(&s, c, 0), s.bytes[c][0], "{c:?} drawable");
        assert_eq!(total(&s, c, 1), s.bytes[c][1], "{c:?} in transit");
    }
    assert_eq!(s.evictions_by_level_total[Class::TerrainMesh], [0; 25]);
    // Only the levels that have held bytes are exposed, for the classes
    // that held them.
    let named: Vec<String> = s
        .series()
        .into_iter()
        .filter(|(n, _, _)| *n == "bytes_by_level")
        .map(|(_, l, _)| format!("{l:?}"))
        .collect();
    assert_eq!(named.len(), 4, "{named:?}");
    assert!(
        named.iter().all(|l| l.contains("terrain_mesh")),
        "{named:?}"
    );

    // The fine tiles push the coarse ones out: evictions at level 3.
    m.settle(&drawn(&fine), 30);
    let s = m.s();
    let by_level = s.evictions_by_level_total[Class::TerrainMesh];
    let by_reason = s.evictions_total[Class::TerrainMesh];
    assert!(by_level[3] > 0, "{RED}: evictions at level 3: {by_level:?}");
    assert_eq!(
        by_level.iter().sum::<u64>(),
        by_reason[0] + by_reason[1] + by_reason[2],
        "every eviction counted at one level"
    );
    assert_eq!(s.bytes_by_level[Class::TerrainMesh][5][0], MESH.0 * 4);
    // Level 3, emptied, is still exposed — at zero, not at its last value.
    let at3 = s
        .series()
        .into_iter()
        .find(|(n, l, _)| {
            *n == "bytes_by_level"
                && l.contains(&("level", "3"))
                && l.contains(&("state", "drawable"))
        })
        .expect("level 3 still exposed");
    assert_eq!(at3.2, (s.bytes_by_level[Class::TerrainMesh][3][0]) as f64);
    assert!(s
        .series()
        .iter()
        .any(|(n, l, v)| *n == "evictions_by_level_total"
            && l.contains(&("level", "3"))
            && *v > 0.0));
}

/// I9: `swaps_total{kind}` counts refinements and coarsenings, and
/// `swap_gaps_total` stays still — and moves only for ground covered one
/// step and not the next.
#[test]
fn the_swaps_signal_counts_refines_and_coarsenings_and_never_a_gap() {
    let p = t(2, 1, 1);
    let kids = children(p);
    let mut m = Metered::interactive();
    m.settle(&drawn(&[p]), 20);
    let mut refined = drawn(&kids);
    refined.ancestors.push((p, need(p)));
    m.settle(&refined, 20);
    assert_eq!(m.s().swaps_total[0], 1, "{RED}: refine");
    m.settle(&drawn(&[p]), 20);
    assert!(m.s().swaps_total[1] >= 1, "{RED}: coarsen");
    assert_eq!(m.s().swap_gaps_total, 0);
    // A gap, fabricated: covered, then not.
    let mut meter = BudgetMeter::new(&Rig::interactive_config());
    let a = t(3, 2, 2);
    let need = drawn(&[a]);
    let mut d = Decisions::default();
    d.stats.floor_in = true;
    let mut item = tuile_budget::DrawItem::new(ResourceId::Mesh(a), tuile_budget::Role::Exact);
    item.serves.push(a);
    d.draw.items.push(item);
    fabricated(&mut meter, &need, &d, 0);
    d.draw.items.clear();
    fabricated(&mut meter, &need, &d, 1);
    assert_eq!(meter.signals().swap_gaps_total, 1, "{RED}: gap");
}

/// The deficit by level and the deficit are one count: the drapes under
/// their need summed over the levels are the tiles the header counts, the
/// meshes under theirs the tiles drawn by an ancestor — on every step,
/// still ones included.
fn per_level_is_the_deficit(d: &Decisions) {
    let l = &d.stats.levels;
    let q = &d.stats.deficit;
    let drapes: u32 = l.under_need[Class::Drape].iter().sum();
    let meshes: u32 = l.under_need[Class::TerrainMesh].iter().sum::<u32>()
        + l.under_need[Class::Tiles3dMesh].iter().sum::<u32>();
    assert_eq!(drapes, q.imagery_under_tiles, "drapes under need by level");
    assert_eq!(meshes, q.mesh_under_tiles, "meshes under need by level");
}

/// The quality deficit (eviction/prefetch spec §1, §7.1): a drape worn
/// under the level the step needs counts its tile once and its levels, as
/// the `under_need_tiles{kind="imagery"}` and `deficit_levels` signals.
#[test]
fn the_deficit_signals_count_the_drapes_worn_under_their_need() {
    let a = t(3, 2, 2);
    let mut m = Metered::interactive();
    m.settle(&drawn_draped(&[a], 3), 20);
    assert_eq!(m.s().under_need_tiles, [0, 0]);
    assert_eq!(m.s().deficit_levels, [0, 0]);
    let d = m.step(&drawn_draped(&[a], 6));
    per_level_is_the_deficit(&d);
    assert_eq!(d.stats.deficit.imagery_under(), 1, "{RED}");
    assert_eq!(d.stats.deficit.under_levels(), 3, "three levels short");
    assert_eq!(m.s().under_need_tiles, [0, 1], "{RED}");
    assert_eq!(m.s().deficit_levels, [0, 3]);
    let before = m.s().deficit_level_micros_total[1];
    m.step(&drawn_draped(&[a], 6));
    assert!(
        m.s().deficit_level_micros_total[1] > before,
        "the deficit integrates over time"
    );
    let d = m.settle(&drawn_draped(&[a], 6), 20);
    per_level_is_the_deficit(&d);
    // Still steps after: the walk read again only when the deficit moves.
    for _ in 0..3 {
        per_level_is_the_deficit(&m.step(&drawn_draped(&[a], 6)));
    }
    assert_eq!(m.s().under_need_tiles, [0, 0], "worn at its need");
    assert_eq!(m.s().deficit_levels, [0, 0]);
}

/// The specification in force and its changes, as the host recorded them:
/// `spec_info{spec,source}` and `spec_changes_total`.
#[test]
fn the_spec_signals_follow_the_recorded_specifications() {
    use tuile_budget::{BudgetEvent, SpecKind};
    let mut m = Metered::interactive();
    let a = t(3, 2, 2);
    m.step(&drawn(&[a]));
    assert_eq!(m.s().spec, SpecKind::Interactive);
    assert_eq!(m.s().spec_changes_total, 0);
    let d = m.r.step(&drawn(&[a]));
    let events = [BudgetEvent::Specify(SpecKind::Fpv, 1, true)];
    m.meter.step(&StepRecord {
        step: 99,
        frame: 0,
        now: m.r.now,
        views_changed: false,
        eyes: 1,
        need: &drawn(&[a]),
        events: &events,
        presence: &[],
        decisions: &d,
        ledger: m.r.b.ledger(),
        pressure: Pressure::Normal,
        thermal: Thermal::Nominal,
        decide_wall: None,
    });
    let s = m.s();
    assert_eq!(
        (s.spec, s.spec_overridden, s.spec_changes_total),
        (SpecKind::Fpv, true, 1),
        "{RED}"
    );
    let info: Vec<_> = s
        .series()
        .into_iter()
        .filter(|(n, _, v)| *n == "spec_info" && *v == 1.0)
        .map(|(_, l, _)| l)
        .collect();
    assert_eq!(info, vec![vec![("spec", "fpv"), ("source", "override")]]);
}

/// A wanted tile standing on its parent is a mesh deficit of one level.
#[test]
fn the_deficit_counts_a_tile_drawn_by_its_ancestor() {
    let p = t(3, 2, 2);
    let c = children(p)[0];
    let mut m = Metered::interactive();
    m.settle(&drawn(&[p]), 20);
    let d = m.step(&drawn(&[c]));
    per_level_is_the_deficit(&d);
    assert_eq!(d.stats.deficit.mesh_under_tiles, 1, "{RED}");
    assert_eq!(d.stats.deficit.mesh_under_levels, 1);
    assert_eq!(m.s().under_need_tiles, [1, 0]);
    let d = m.settle(&drawn(&[c]), 20);
    per_level_is_the_deficit(&d);
    per_level_is_the_deficit(&m.step(&drawn(&[c])));
    assert_eq!(m.s().under_need_tiles, [0, 0]);
}

/// I10: `underdraped_tiles` and `imagery_over_terrain{gap}` follow the
/// drapes worn.
#[test]
fn the_underdraped_and_gap_signals_follow_the_drapes_worn() {
    let a = t(3, 2, 2);
    let mut m = Metered::interactive();
    m.settle(&drawn_draped(&[a], 3), 20);
    let s = m.s();
    assert_eq!(s.underdraped_tiles, 0);
    assert_eq!(
        s.imagery_over_terrain[8], 1,
        "the drape at the terrain's level"
    );
    m.step(&drawn_draped(&[a], 6));
    assert_eq!(m.s().underdraped_tiles, 1, "{RED}: three levels short");
    m.settle(&drawn_draped(&[a], 6), 20);
    assert_eq!(m.s().underdraped_tiles, 0);
    assert_eq!(
        m.s().imagery_over_terrain[11],
        1,
        "three levels over terrain"
    );
}

/// P2, P4.1: `fallback_depth_max` holds the deepest climb until published.
#[test]
fn the_fallback_depth_holds_the_deepest_climb_until_published() {
    let root = t(0, 0, 0);
    let mut m = Metered::interactive();
    m.settle(&drawn(&[root]), 20);
    let kid = children(root)[0];
    let grandkid = children(kid)[0];
    let deep = children(grandkid)[0];
    let mut need = drawn(&[deep]);
    // The chain the traversal walked down, as preload.
    for a in [root, kid, grandkid] {
        need.ancestors.push((a, need_of(a)));
    }
    m.step(&need);
    assert_eq!(m.s().fallback_depth_max, 3, "{RED}");
    m.settle(&drawn(&[root]), 20);
    assert_eq!(m.s().fallback_depth_max, 3, "held until published");
    let published = m.meter.publish();
    assert_eq!(published.fallback_depth_max, 3);
    assert_eq!(m.s().fallback_depth_max, 0, "reset by the publish");
}

fn need_of(id: tuile_budget::TileId) -> tuile_budget::Need {
    need(id)
}

/// I8: `pressure_level`, `thermal_level` and `target_bytes` follow the
/// platform.
#[test]
fn the_pressure_and_thermal_levels_follow_the_platform() {
    let a = t(3, 2, 2);
    let mut m = Metered::interactive();
    m.step(&drawn(&[a]));
    let before = m.s().target_bytes[Class::Drape];
    assert_eq!((m.s().pressure_level, m.s().thermal_level), (0, 0));
    m.r.b.set_pressure(Pressure::Warning);
    m.pressure = Pressure::Warning;
    m.r.b.set_thermal(Thermal::Serious);
    m.thermal = Thermal::Serious;
    m.step(&drawn(&[a]));
    let s = m.s();
    assert_eq!((s.pressure_level, s.thermal_level), (1, 2), "{RED}");
    assert!(s.target_bytes[Class::Drape] < before, "the target shrank");
}

/// P6.4: `decide_work` follows what the step visits, and its total adds
/// up.
#[test]
fn the_decide_work_signal_follows_the_changes() {
    let small = drawn(&[t(3, 2, 2)]);
    let big = drawn(&(0..32).map(|x| t(5, x, 3)).collect::<Vec<_>>());
    let mut m = Metered::interactive();
    m.step(&small);
    let one = m.s().decide_work;
    m.step(&big);
    let many = m.s().decide_work;
    assert!(many > one, "{RED}: {one} → {many}");
    assert_eq!(m.s().decide_work_total, u64::from(one) + u64::from(many));
}

/// P6.4: `decide_peak_seconds` holds the worst step until published.
#[test]
fn the_decide_peak_holds_the_worst_step_until_published() {
    let a = drawn(&[t(3, 2, 2)]);
    let mut m = Metered::interactive();
    for us in [100, 500, 200] {
        m.wall = Micros(us);
        m.step(&a);
    }
    assert_eq!(m.s().decide_peak_micros, 500, "{RED}");
    assert_eq!(m.s().decide_micros.count, 3);
    assert_eq!(m.meter.publish().decide_peak_micros, 500);
    assert_eq!(m.s().decide_peak_micros, 0);
}

fn frame(
    meter: &mut BudgetMeter,
    uploaded: &[(ResourceId, Bytes)],
    deferred: u32,
    eyes: &[EyeCoverage],
) {
    meter.frame(&FrameRecord {
        frame: 0,
        generation: 0,
        deadline: FrameDeadline {
            bytes: Bytes(250),
            time: Micros(1_000),
            encode_blocks: u64::MAX,
        },
        uploaded,
        deferred,
        deferred_encode: 0,
        encoded_tiles: 0,
        encode_blocks: 0,
        encode_gpu: Micros::ZERO,
        encode_share: u64::MAX,
        encode_carry: 0,
        upload_wall: Micros(300),
        eyes,
    });
}

/// **Byte and encode deferrals are counted apart**: `upload_deferred_total`
/// by lane, `deadline_deferrals_total` the byte lane's alone, and the
/// encodes' tiles, blocks and GPU time summed — the time only of frames
/// that encoded. A page's frames carried over to a worker's signals keep
/// them.
#[test]
fn byte_and_encode_deferrals_are_counted_apart() {
    let mut meter = BudgetMeter::new(&Rig::interactive_config());
    let a = ResourceId::drape(t(3, 0, 0), LayerId(0), 3);
    let deadline = FrameDeadline {
        bytes: Bytes(1 << 20),
        time: Micros(4_000),
        encode_blocks: u64::MAX,
    };
    let record = |deferred, deferred_encode, encoded_tiles, encode_blocks, gpu| FrameRecord {
        frame: 0,
        generation: 0,
        deadline,
        uploaded: &[],
        deferred,
        deferred_encode,
        encoded_tiles,
        encode_blocks,
        encode_gpu: Micros(gpu),
        encode_share: 6_000,
        encode_carry: -1_000,
        upload_wall: Micros(300),
        eyes: &[],
    };
    meter.frame(&FrameRecord {
        uploaded: &[(a, Bytes(349_524))],
        ..record(2, 3, 1, 5_463, 9_500)
    });
    meter.frame(&record(1, 0, 0, 0, 0));
    let s = meter.signals();
    assert_eq!(s.upload_deferred_total, [3, 3], "{RED}");
    assert_eq!(s.deadline_deferrals_total, 3, "the byte lane alone");
    assert_eq!((s.encoded_tiles_total, s.encode_blocks_total), (1, 5_463));
    assert_eq!(
        (s.frame_encode_micros.count, s.frame_encode_micros.sum),
        (1, 9_500),
        "a frame that encoded nothing is not an encode's time"
    );
    let series = s.series();
    let find = |name: &str, label: Option<(&str, &str)>| {
        series
            .iter()
            .find(|(n, l, _)| *n == name && label.is_none_or(|x| l.contains(&x)))
            .map(|(_, _, v)| *v)
    };
    assert_eq!(
        find("upload_deferred_total", Some(("lane", "bytes"))),
        Some(3.0)
    );
    assert_eq!(
        find("upload_deferred_total", Some(("lane", "encode"))),
        Some(3.0)
    );
    assert_eq!(find("encode_blocks_total", None), Some(5_463.0));
    // A worker's budget, the page's frames over it.
    let mut worker = tuile_budget::BudgetSignals::default();
    worker.take_frames_from(&s);
    assert_eq!(worker.upload_deferred_total, [3, 3]);
    assert_eq!(worker.uploads_total[Class::Drape], 1);
    assert_eq!(worker.encode_blocks_total, 5_463);
}

/// I18: `deadline_deferrals_total` counts what a frame deferred, and
/// `frame_upload_bytes` what it uploaded; a frame over its deadline (more
/// than one item) is an I18 violation.
#[test]
fn the_deferrals_signal_counts_a_deadline_overrun() {
    let mut meter = BudgetMeter::new(&Rig::interactive_config());
    let (a, b) = (ResourceId::Mesh(t(3, 0, 0)), ResourceId::Mesh(t(3, 1, 0)));
    frame(&mut meter, &[(a, Bytes(100))], 0, &[]);
    assert_eq!(meter.signals().deadline_deferrals_total, 0);
    frame(&mut meter, &[(a, Bytes(100)), (b, Bytes(100))], 3, &[]);
    let s = meter.signals();
    assert_eq!(s.deadline_deferrals_total, 3, "{RED}");
    assert_eq!(s.frame_upload_bytes.count, 2);
    assert_eq!(s.frame_upload_bytes.sum, 300);
    assert_eq!(s.frame_deadline_bytes, 250);
    assert_eq!(s.invariant_violations_total[17], 0, "within the deadline");
    frame(&mut meter, &[(a, Bytes(200)), (b, Bytes(200))], 0, &[]);
    assert_eq!(meter.signals().invariant_violations_total[17], 1, "I18");
}

/// I17: `eye_lost_tiles{eye}` and `eye_bare_items{eye}` name the eye.
#[test]
fn the_eye_signals_name_the_eye_that_lost_ground() {
    let mut meter = BudgetMeter::new(&Rig::interactive_config());
    let ok = EyeCoverage::default();
    frame(&mut meter, &[], 0, &[ok, ok]);
    assert_eq!(meter.signals().eye_lost_tiles, [0; 4]);
    let lost = EyeCoverage { lost: 2, bare: 1 };
    frame(&mut meter, &[], 0, &[ok, lost]);
    let s = meter.signals();
    assert_eq!(s.eye_lost_tiles, [0, 2, 0, 0], "{RED}");
    assert_eq!(s.eye_bare_items, [0, 1, 0, 0]);
    assert_eq!(s.invariant_violations_total[16], 1, "I17");
}

/// I16: `uploads_total{class}` counts one upload per resource, whatever
/// the number of eyes that draw it, and a mesh with its drape in one frame
/// is a `mesh_drape` swap.
#[test]
fn the_uploads_signal_counts_one_upload_per_resource_for_two_eyes() {
    let mut meter = BudgetMeter::new(&Rig::interactive_config());
    let a = t(3, 0, 0);
    let ok = EyeCoverage::default();
    frame(
        &mut meter,
        &[(ResourceId::Mesh(a), Bytes(10)), (dr(a, 3), Bytes(20))],
        0,
        &[ok, ok],
    );
    let s = meter.signals();
    assert_eq!(s.uploads_total[Class::TerrainMesh], 1, "{RED}");
    assert_eq!(s.uploads_total[Class::Drape], 1);
    assert_eq!(s.upload_bytes_total[Class::Drape], 20);
    assert_eq!(s.swaps_total[2], 1, "the mesh and its drape together");
}

/// Every record-local check of spec §16.2 names the invariant it breaks.
#[test]
fn the_violations_signal_names_the_invariant_broken() {
    let cfg = floored();
    let a = t(3, 2, 2);
    let need = drawn(&[a]);
    fn record<'a>(need: &'a NeedSet, d: &'a Decisions) -> StepRecord<'a> {
        StepRecord {
            step: 0,
            frame: 0,
            now: Micros::ZERO,
            views_changed: false,
            eyes: 1,
            need,
            events: &[],
            presence: &[],
            decisions: d,
            ledger: Default::default(),
            pressure: Pressure::Normal,
            thermal: Thermal::Nominal,
            decide_wall: None,
        }
    }
    let clean = Decisions::default();
    let mut v = Violations::default();
    check(&record(&need, &clean), &cfg, &mut v);
    assert!(v.none(), "a clean record breaks nothing: {v:?}");
    type Breaks = fn(&mut Decisions);
    let cases: [(usize, Breaks); 5] = [
        (1, |d| d.stats.bare = 1),
        (2, |d| d.stats.gpu[Class::Drape] = Bytes(1)),
        (7, |d| d.stats.duplicates_in_flight = 1),
        (11, |d| {
            let a = t(3, 2, 2);
            d.evict.push(ResourceId::Mesh(a));
            let mut item =
                tuile_budget::DrawItem::new(ResourceId::Mesh(a), tuile_budget::Role::Exact);
            item.serves.push(a);
            d.draw.items.push(item);
        }),
        (1, |d| {
            d.stats.floor_in = true;
            d.stats.lost = 1;
        }),
    ];
    for (invariant, break_it) in cases {
        let mut d = Decisions::default();
        break_it(&mut d);
        let mut v = Violations::default();
        check(&record(&need, &d), &cfg, &mut v);
        assert_eq!(v.of(invariant), 1, "I{invariant} {RED}: {v:?}");
    }
    let mut batch = BudgetConfig::batch();
    batch.pinned_level = None;
    let mut d = Decisions::default();
    d.frame_ready = true;
    d.evict.push(ResourceId::Mesh(t(3, 6, 6)));
    let mut v = Violations::default();
    check(&record(&need, &d), &batch, &mut v);
    assert_eq!(v.of(13), 1, "I13");
}

/// Bounded cardinality (spec §16.5): over a random walk of the budget,
/// every label of every series takes its value from its closed set.
#[test]
fn labels_stay_within_their_closed_sets() {
    use tuile_budget::observe::labels::{
        self, CopyState, CopyTier, DeficitKind, Evicted, Flap, LayerLoad, LevelEvent, LevelState,
        SpecSource, SwapKind, UploadLane,
    };
    use tuile_budget::{CancelReason, Failure, LoadKind, Role, Source};
    let mut m = Metered::new(floored());
    let root = t(0, 0, 0);
    for k in 0..200u64 {
        let x = k % 7;
        let mut need = drawn_draped(&[t(3, x, (k / 7) % 8)], 3 + (k % 4) as u32);
        need.ancestors.push((root, draped(root, 0)));
        let d = m.step(&need);
        if k % 2 == 0 {
            m.r.complete(&d);
        }
        frame(
            &mut m.meter,
            &[(ResourceId::Mesh(root), Bytes(1))],
            (k % 3) as u32,
            &[EyeCoverage::default(); 2],
        );
    }
    let classes: Vec<&str> = Class::ALL.iter().map(|c| labels::class(*c)).collect();
    let allowed = |key: &str, value: &str| -> bool {
        let set: Vec<&str> = match key {
            "class" => classes.clone(),
            "state" => [&CopyState::labels()[..], &LevelState::labels()[..]].concat(),
            "tier" => [&CopyTier::labels()[..], &labels::RESTORE_TIER[..]].concat(),
            "layer" => labels::LAYER.to_vec(),
            "source" => [&Source::labels()[..], &SpecSource::labels()[..]].concat(),
            "spec" => tuile_budget::SpecKind::ALL.map(|k| k.label()).to_vec(),
            "role" => Role::labels().to_vec(),
            "reason" => [
                &CancelReason::labels()[..],
                &Evicted::labels()[..],
                &labels::RELEASE[..],
                &labels::RELOAD[..],
            ]
            .concat(),
            "kind" => [
                &Failure::labels()[..],
                &Flap::labels()[..],
                &SwapKind::labels()[..],
                &DeficitKind::labels()[..],
                &LoadKind::labels()[..],
                &LevelEvent::labels()[..],
                &LayerLoad::labels()[..],
                &labels::WAIT_KIND[..],
            ]
            .concat(),
            "gap" => labels::GAP.to_vec(),
            "level" => labels::LEVEL.to_vec(),
            "eye" => labels::EYE.to_vec(),
            "invariant" => labels::INVARIANT.to_vec(),
            "lane" => UploadLane::labels().to_vec(),
            "name" => labels::PARAM.to_vec(),
            "due" => labels::DUE.to_vec(),
            "side" => labels::SIDE.to_vec(),
            "term" => labels::TERM.to_vec(),
            "q" => labels::QUANTILE.to_vec(),
            "le" => labels::LE.to_vec(),
            _ => Vec::new(),
        };
        set.contains(&value)
    };
    let series = m.meter.signals().series();
    assert!(series.len() > 100, "every signal exposed");
    for (name, labels, value) in &series {
        assert!(value.is_finite(), "{name}");
        for (k, v) in labels {
            assert!(allowed(k, v), "{name}: label {k}={v} outside its set");
        }
    }
    let _ = LayerId(0);
}

/// The step per level (`levels`, `copies_by_level`, `tiles_by_level`,
/// `loads_by_level`, `level_events_total`): each count is at the level of
/// what it counts and sums back to the total the other signals give — the
/// copies to the ledger, the loads in flight to `in_flight`, the starts and
/// completions to theirs; a wanted tile drawn by its parent is under its
/// need at its own level; a load ranked past the slots is queued.
#[test]
fn the_step_per_level_sums_back_to_the_totals() {
    let coarse: Vec<_> = (0..3).map(|x| t(3, x, 0)).collect();
    let fine = t(5, 1, 9);
    let mut all = coarse.clone();
    all.push(fine);
    let mut c = Rig::interactive_config();
    c.max_in_flight[Class::TerrainMesh] = 2;
    let mut m = Metered::new(c);
    m.settle(&drawn_draped(&all, 4), 40);
    let s = m.s();
    let v = s.levels;
    let mesh = Class::TerrainMesh;
    assert_eq!(v.gpu_tiles[mesh][3], 3, "{RED}: three meshes at level 3");
    assert_eq!(v.gpu_tiles[mesh][5], 1, "{RED}: one at level 5");
    assert_eq!(v.drawn[mesh][3], 3, "{RED}: drawn at level 3");
    assert_eq!(v.selected[mesh][3], 3, "{RED}: selected at level 3");
    assert_eq!(v.selected[mesh][5], 1);
    let worn: u32 = v.drawn[Class::Drape].iter().sum();
    assert_eq!(worn, 4, "{RED}: a drape worn on each tile");
    assert_eq!(
        v.selected[Class::Drape],
        v.drawn[Class::Drape],
        "{RED}: at rest, the drapes worn are the ones selected"
    );
    let decoded: u64 = Class::ALL
        .iter()
        .flat_map(|c| v.decoded[*c].iter())
        .map(|b| b.0)
        .sum();
    assert_eq!(decoded, s.decoded_bytes, "{RED}: decoded bytes by level");
    for c in Class::ALL {
        let gpu: u64 = (0..25).map(|l| u64::from(v.gpu_tiles[c][l])).sum();
        assert_eq!(gpu > 0, s.bytes[c][0] > 0, "{c:?}");
    }
    let events = |s: &BudgetSignals, c: Class, k: usize| -> u64 {
        s.level_events_total[c].iter().map(|e| e[k]).sum()
    };
    for c in Class::ALL {
        assert_eq!(
            events(&s, c, 0),
            s.starts_total[c][0] + s.starts_total[c][1],
            "{c:?} starts"
        );
    }
    assert_eq!(
        Class::ALL.iter().map(|c| events(&s, *c, 1)).sum::<u64>(),
        s.completions_total,
        "{RED}: completions by level"
    );
    assert!(s.series().iter().any(|(n, l, v)| *n == "copies_by_level"
        && l.contains(&("level", "3"))
        && l.contains(&("tier", "gpu"))
        && *v == 3.0));

    // Four children of a drawn tile wanted at once: two slots, so two in
    // flight and two queued, and each child drawn by its parent meanwhile.
    let kids = children(coarse[0]);
    let mut need = drawn_draped(&kids, 4);
    need.ancestors.push((coarse[0], draped(coarse[0], 4)));
    m.step(&need);
    let s = m.s();
    let v = s.levels;
    let flying: u32 = (0..25)
        .map(|l| v.in_flight[mesh][l][0] + v.in_flight[mesh][l][1])
        .sum();
    assert_eq!(flying, s.in_flight[mesh], "{RED}: in flight by level");
    assert_eq!(
        v.in_flight[mesh][4][0], 2,
        "{RED}: the two started, as needs"
    );
    assert_eq!(v.queued[mesh][4][0], 2, "{RED}: the two waiting for a slot");
    assert_eq!(v.under_need[mesh][4], 4, "{RED}: drawn by their parent");

    // A step later the two are still in flight, and still the view's
    // needs: a load is counted by what wants it now, not by the rank of
    // the step it started on.
    m.step(&need);
    let v = m.s().levels;
    assert_eq!(
        v.in_flight[mesh][4],
        [2, 0],
        "{RED}: in flight a step later, still as needs"
    );
    assert_eq!(v.queued[mesh][4][0], 2, "{RED}: the two still waiting");
}

/// Why each tile under its need waits (`levels.blocked`,
/// `blocked_tiles`, `blocked_oldest_seconds`, Laurent 2026-11-24: "far too
/// many tiles stay red, and why is unknown"): every tile `under_need`
/// counts has exactly one reason, read off the resource it waits on — so
/// a level's reasons sum to its `under_need` — and the oldest of each
/// reason is aged from the step it fell under its need.
mod blocked {
    use super::*;
    use tuile_budget::{Blocked, Failure, TileId, BLOCKED};

    const TERRAIN: Class = Class::TerrainMesh;

    fn reasons(s: &BudgetSignals, c: Class, l: usize) -> [u32; BLOCKED] {
        s.levels.blocked[c][l]
    }

    fn n(s: &BudgetSignals, c: Class, l: usize, why: Blocked) -> u32 {
        reasons(s, c, l)[why.index()]
    }

    /// Every level of every class: its reasons sum to its `under_need`.
    fn sums_back(s: &BudgetSignals) {
        for c in Class::ALL {
            for l in 0..25 {
                let sum: u32 = reasons(s, c, l).iter().sum();
                assert_eq!(
                    sum,
                    s.levels.under_need[c][l],
                    "{RED}: {c:?} level {l}: {:?}",
                    reasons(s, c, l)
                );
            }
        }
    }

    /// Steps on `need`, completing nothing, until `want` tiles at level 4
    /// wait for `why` (at most 20 steps); the signals then.
    fn until(m: &mut Metered, need: &NeedSet, why: Blocked, want: u32) -> BudgetSignals {
        for _ in 0..20 {
            m.step(need);
            let s = m.s();
            if n(&s, TERRAIN, 4, why) >= want {
                return s;
            }
        }
        m.s()
    }

    /// A parent at level 3 drawn, its four children wanted with two load
    /// slots: the rig, the children and the need.
    fn four_children(slots: u32) -> (Metered, [TileId; 4], NeedSet) {
        let p = t(3, 0, 0);
        let mut c = Rig::interactive_config();
        c.max_in_flight[TERRAIN] = slots;
        let mut m = Metered::new(c);
        m.settle(&drawn(&[p]), 40);
        let kids = children(p);
        let mut need = drawn(&kids);
        need.ancestors.push((p, super::need(p)));
        (m, kids, need)
    }

    /// Two in flight, two queued; loaded and handed over, uploading; once
    /// acknowledged, drawn and no longer counted; handed over and
    /// discarded, decoded and waiting for a delivery — the ones left aged
    /// from the step the children were first wanted.
    #[test]
    fn a_mesh_reports_each_state_it_is_stuck_in() {
        let (mut m, kids, need) = four_children(2);
        let first = m.r.now;
        m.step(&need);
        let s = m.s();
        assert_eq!(s.levels.under_need[TERRAIN][4], 4, "drawn by their parent");
        assert_eq!(n(&s, TERRAIN, 4, Blocked::FetchingNetwork), 2, "{RED}");
        assert_eq!(n(&s, TERRAIN, 4, Blocked::Queued), 2, "{RED}");
        sums_back(&s);

        // The two loads land and are handed to the consumer, one delivery
        // a step at most: uploading until it acknowledges them.
        let mut first_two = m.r.pending.keys().copied();
        let (a, b) = (first_two.next().unwrap(), first_two.next().unwrap());
        assert!(kids.iter().any(|k| ResourceId::Mesh(*k) == a));
        m.r.load_where(|r| r == a || r == b);
        let s = until(&mut m, &need, Blocked::Uploading, 2);
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::Uploading),
            2,
            "{RED}: {:?}",
            reasons(&s, TERRAIN, 4)
        );
        sums_back(&s);

        // Acknowledged: drawn as themselves, no longer under their need;
        // the two left still in flight, aged from the step they were first
        // wanted.
        for r in [a, b] {
            let g = m.r.delivered[&r];
            m.r.b.on_drawable(r, g, est(r).gpu);
        }
        let now = m.r.now;
        m.step(&need);
        let s = m.s();
        assert_eq!(s.levels.under_need[TERRAIN][4], 2, "two drawn");
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::FetchingNetwork),
            2,
            "{RED}: {:?}",
            reasons(&s, TERRAIN, 4)
        );
        sums_back(&s);
        let ms = u32::try_from(now.since(first).0 / 1_000).unwrap();
        assert_eq!(
            s.levels.blocked_oldest_ms[TERRAIN][4][Blocked::FetchingNetwork.index()],
            ms,
            "{RED}: aged from the step they fell under their need"
        );

        // The last two land, are handed over, and the consumer discards
        // them: decoded again, their delivery backing off.
        let mut rest = kids
            .iter()
            .map(|k| ResourceId::Mesh(*k))
            .filter(|r| *r != a && *r != b);
        let (c, e) = (rest.next().unwrap(), rest.next().unwrap());
        let s = until(&mut m, &need, Blocked::FetchingNetwork, 2);
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::FetchingNetwork),
            2,
            "{:?}",
            reasons(&s, TERRAIN, 4)
        );
        m.r.load_where(|r| r == c || r == e);
        let s = until(&mut m, &need, Blocked::Uploading, 2);
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::Uploading),
            2,
            "{:?}",
            reasons(&s, TERRAIN, 4)
        );
        for r in [c, e] {
            let g = m.r.delivered[&r];
            m.r.b.on_discarded(r, g);
        }
        m.step(&need);
        let s = m.s();
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::Decoded),
            2,
            "{RED}: {:?}",
            reasons(&s, TERRAIN, 4)
        );
        sums_back(&s);
        assert!(s
            .series()
            .iter()
            .any(|(name, l, v)| *name == "blocked_tiles"
                && l.contains(&("level", "4"))
                && l.contains(&("reason", "decoded"))
                && *v == 2.0));
        assert!(s
            .series()
            .iter()
            .any(|(name, l, v)| *name == "blocked_oldest_seconds"
                && l.contains(&("class", "terrain_mesh"))
                && l.contains(&("reason", "decoded"))
                && *v > 0.0));
    }

    /// A load from the local store reads it; a failed one waits out its
    /// backoff; with its origin down, a wanted one waits for the probe.
    #[test]
    fn a_mesh_reports_the_store_the_backoff_and_a_down_origin() {
        let (mut m, kids, need) = four_children(2);
        for k in &kids[..2] {
            m.r.store.0.insert(ResourceId::Mesh(*k));
        }
        m.step(&need);
        let s = m.s();
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::FetchingStore),
            2,
            "{RED}: {:?}",
            reasons(&s, TERRAIN, 4)
        );
        sums_back(&s);

        let mut c = Rig::interactive_config();
        c.max_in_flight[TERRAIN] = 2;
        c.origin.down_after = 1;
        let mut m = Metered::new(c);
        let p = t(3, 0, 0);
        m.settle(&drawn(&[p]), 40);
        m.step(&need);
        let flying: Vec<_> = m.r.pending.iter().map(|(r, g)| (*r, *g)).collect();
        assert_eq!(flying.len(), 2);
        for (r, g) in flying {
            m.r.pending.remove(&r);
            m.r.b.on_failed(r, g, Failure::Transient);
        }
        m.step(&need);
        let s = m.s();
        let at = reasons(&s, TERRAIN, 4);
        assert_eq!(n(&s, TERRAIN, 4, Blocked::Backoff), 2, "{RED}: {at:?}");
        assert!(n(&s, TERRAIN, 4, Blocked::OriginDown) >= 1, "{RED}: {at:?}");
        assert_eq!(
            n(&s, TERRAIN, 4, Blocked::OriginDown) + n(&s, TERRAIN, 4, Blocked::FetchingNetwork),
            2,
            "the others wait for the origin, or are its probe: {at:?}"
        );
        sums_back(&s);
    }

    /// A drape worn one level under its new need: its own level is not
    /// wanted yet (the deficit's dwell) — deferred, not stalled for nothing.
    #[test]
    fn a_drape_a_level_coarse_is_deferred() {
        let mut m = Metered::interactive();
        let a = t(3, 2, 2);
        m.settle(&drawn_draped(&[a], 3), 20);
        m.step(&drawn_draped(&[a], 4));
        let s = m.s();
        let under: u32 = s.levels.under_need[Class::Drape].iter().sum();
        assert_eq!(under, 1, "a level under its need");
        assert_eq!(
            n(&s, Class::Drape, 3, Blocked::Deferred),
            1,
            "{RED}: {:?}",
            reasons(&s, Class::Drape, 3)
        );
        sums_back(&s);
    }
}

/// The drapes per imagery layer (`layers`, `drapes_by_layer`,
/// `layer_loads_total`): two layers on the same tiles, each counted under
/// its own index — its GPU copies and bytes, the drapes worn, its requests
/// and completions — and the series name the index, never a name.
#[test]
fn the_drapes_are_counted_per_layer() {
    let tiles: Vec<_> = (0..3).map(|x| t(3, x, 0)).collect();
    let mut m = Metered::interactive();
    m.settle(&drawn_layered(&tiles, 4, &[0, 1]), 40);
    let s = m.s();
    let y = s.layers;
    assert_eq!(y.gpu_tiles[0], 3, "{RED}: layer 0 resident");
    assert_eq!(y.gpu_tiles[1], 3, "{RED}: layer 1 resident");
    assert_eq!(y.drawn[0], 3);
    assert_eq!(y.drawn[1], 3);
    assert_eq!(
        y.gpu_bytes[0].0 + y.gpu_bytes[1].0,
        s.bytes[Class::Drape][0],
        "{RED}: the layers' bytes are the drapes'"
    );
    for (i, loads) in s.layer_loads_total.iter().take(2).enumerate() {
        let [store, network, _, completion, _] = *loads;
        assert_eq!(store + network, 3, "{RED}: layer {i} requested its three");
        assert_eq!(completion, 3, "{RED}: and they came");
    }
    let named: Vec<_> = s
        .series()
        .into_iter()
        .filter(|(n, _, _)| *n == "drapes_by_layer")
        .flat_map(|(_, l, _)| l.into_iter().filter(|(k, _)| *k == "layer").map(|(_, v)| v))
        .collect();
    assert!(named.iter().all(|v| *v == "0" || *v == "1"), "{named:?}");
    assert!(!named.is_empty(), "{RED}: exposed");
}

/// The score's numbers have one source
/// (`docs/explorations/budget-preload-by-expected-value.md` §7bis): the
/// series the meter exports for a run are the decisions the steps returned
/// with their terms — the count per level, band and side, and each term's
/// sum — and the parameters are the budget's.
#[test]
fn the_score_series_are_the_decisions_terms() {
    use tuile_budget::score::{Side, TERM_LABELS};
    let mut c = Rig::interactive_config();
    c.pinned_level = Some(1);
    let mut m = Metered::new(c);
    // A view at level 6 with the poses' candidates around it, each due
    // further out.
    let drawn_tiles: Vec<_> = (0..3).map(|x| t(6, 20 + x, 30)).collect();
    let mut need = drawn(&drawn_tiles);
    for l in 2..=7u32 {
        let k = 1u64 << (l - 2);
        for x in 0..3 {
            let id = t(l, 5 * k + x, 7 * k);
            need.candidates.push((
                id,
                need_of(id).with_use(tuile_budget::PoseUse {
                    kind: tuile_budget::UseKind::Predicted,
                    p: 16_000,
                    due: tuile_budget::Micros::from_millis(250 * (x + 1)),
                }),
            ));
        }
    }
    let mut events = Vec::new();
    for _ in 0..30 {
        let d = m.step(&need);
        events.extend(d.scores.iter().copied());
        m.r.complete(&d);
    }
    m.r.b.retarget(Bytes::mib(1));
    for _ in 0..5 {
        let d = m.step(&need);
        events.extend(d.scores.iter().copied());
    }
    assert!(events.iter().any(|e| e.side == Side::Preload));
    assert!(events.iter().any(|e| e.side == Side::Evict));
    let series = m.meter.signals().series();
    let find = |name: &str, want: &[(&str, &str)]| -> f64 {
        series
            .iter()
            .filter(|(n, l, _)| {
                *n == name
                    && want
                        .iter()
                        .all(|w| l.iter().any(|x| x.0 == w.0 && x.1 == w.1))
            })
            .map(|(_, _, v)| *v)
            .sum()
    };
    for side in [Side::Preload, Side::Evict] {
        let of_side: Vec<_> = events.iter().filter(|e| e.side == side).collect();
        let total = find("score_decisions_total", &[("side", side.label())]);
        assert_eq!(total as usize, of_side.len(), "{side:?}");
        let score: u64 = of_side.iter().map(|e| e.terms.score).sum();
        let summed = find(
            "score_sum_total",
            &[("side", side.label()), ("term", TERM_LABELS[0])],
        );
        assert_eq!(summed as u64, score, "{side:?}");
        for e in &of_side {
            let band = tuile_budget::score::DUE_BAND_LABELS[usize::from(e.band)];
            assert!(
                find(
                    "score_decisions_total",
                    &[("side", side.label()), ("due", band)]
                ) > 0.0
            );
        }
    }
    // λ: the highest score released for room since the last publish.
    let lambda = events
        .iter()
        .filter(|e| e.side == Side::Evict)
        .map(|e| e.terms.score)
        .max();
    assert_eq!(m.meter.signals().score_lambda, lambda);
    if let Some(l) = lambda {
        assert_eq!(find("exchange_threshold", &[]), l as f64);
    }
    assert!(series.iter().any(|(n, _, _)| *n == "score_quantile"));
    // The waits of the drawn tiles, first loads.
    assert!(find("waits_total", &[("kind", "first")]) > 0.0);
    assert_eq!(find("param", &[("name", "reach_gap_levels")]), 1.0);
    assert_eq!(find("param", &[("name", "floor_level")]), 1.0);
}
