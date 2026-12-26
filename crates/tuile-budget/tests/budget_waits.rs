// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a step says of the view to whoever looks at it: whether something it
//! needs is on its way, and whether something it needs has failed.

#![allow(clippy::unwrap_used, clippy::panic)]

mod budget_common;

use budget_common::*;
use tuile_budget::{Bytes, Class, Decisions, Failure, Micros, NeedSet, ResourceId, TileId};

const NOTHING: (bool, bool) = (false, false);
const LOADING: (bool, bool) = (true, false);
const FAILING: (bool, bool) = (false, true);
const BOTH: (bool, bool) = (true, true);

fn mesh(id: TileId) -> ResourceId {
    ResourceId::Mesh(id)
}

fn waits(d: &Decisions) -> (bool, bool) {
    (d.view_loading, d.view_failing)
}

/// The load of `resource` in flight fails.
fn fail(r: &mut Rig, resource: ResourceId, why: Failure) {
    let gen = r.pending.remove(&resource).expect("in flight");
    r.b.on_failed(resource, gen, why);
}

/// Steps until `resource` is in flight; what each step before that said.
fn until_tried(r: &mut Rig, need: &NeedSet, resource: ResourceId) -> Vec<(bool, bool)> {
    let mut said = Vec::new();
    for _ in 0..10_000 {
        let d = r.step(need);
        said.push(waits(&d));
        if r.pending.contains_key(&resource) {
            return said;
        }
    }
    panic!("{resource:?} was never tried");
}

fn all(said: &[(bool, bool)], what: (bool, bool)) -> bool {
    !said.is_empty() && said.iter().all(|s| *s == what)
}

/// From the first start to the last upload without a gap, over the mesh
/// landing, the drape after it and the deliveries.
#[test]
fn a_load_of_the_view_is_loading_until_it_is_drawable() {
    let mut r = Rig::interactive();
    let a = t(3, 2, 2);
    let need = drawn_draped(&[a], 3);
    let first = r.step(&need);
    assert_eq!(waits(&first), LOADING, "started this step");
    // The mesh alone, up to the GPU.
    r.load_where(|x| x == mesh(a));
    for step in 0..20 {
        let d = r.step(&need);
        r.upload(&d);
        assert_eq!(waits(&d), LOADING, "the drape is on its way, step {step}");
    }
    // Then the drape, held at the consumer for a while.
    r.load_where(|_| true);
    let handed = r.step(&need);
    assert!(!handed.deliver.is_empty(), "{:?}", handed.deliver);
    assert_eq!(waits(&handed), LOADING, "handed over this step");
    assert_eq!(waits(&r.step(&need)), LOADING, "not uploaded yet");
    r.upload(&handed);
    let d = r.settle(&need, 20);
    assert_eq!(waits(&d), NOTHING);
    assert!(d.stats.converged);
}

#[test]
fn a_preload_is_neither() {
    let mut r = Rig::interactive();
    let (a, ahead, above) = (t(3, 2, 2), t(3, 6, 6), t(2, 1, 1));
    let mut need = drawn_draped(&[a], 3);
    r.settle(&need, 20);
    need.candidates.push((ahead, posed(draped(ahead, 3))));
    need.ancestors.push((above, need_of(above)));
    let d = r.step(&need);
    for x in [mesh(ahead), mesh(above)] {
        assert!(r.pending.contains_key(&x), "{x:?} is not loaded ahead");
    }
    assert_eq!(waits(&d), NOTHING, "in flight");
    for x in [mesh(ahead), mesh(above)] {
        fail(&mut r, x, Failure::Transient);
    }
    assert_eq!(waits(&r.step(&need)), NOTHING, "failed");
}

fn need_of(id: TileId) -> tuile_budget::Need {
    need(id)
}

/// What waits only for room is not on its way, also when it was late before.
#[test]
fn a_full_memory_is_not_loading() {
    for is_late in [false, true] {
        let mut c = Rig::interactive_config();
        c.target[Class::TerrainMesh] = MESH;
        c.overflow[Class::TerrainMesh] = Bytes::ZERO;
        c.hard_limit[Class::TerrainMesh] = MESH;
        c.pool.target = MESH;
        c.decoded_target = Bytes::ZERO;
        let mut r = Rig::new(c);
        let tiles = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0), t(3, 3, 0)];
        let need = drawn(&tiles);
        let mut d = r.step(&need);
        if is_late {
            for (x, gen) in std::mem::take(&mut r.pending) {
                r.b.on_failed(x, gen, Failure::UnderWay);
            }
        }
        for _ in 0..600 {
            r.complete(&d);
            d = r.step(&need);
        }
        let tried = tiles.map(|id| r.b.resource(mesh(id)).map(|v| v.state));
        assert!(!d.stats.converged, "everything found room: {tried:?}");
        assert!(r.pending.is_empty(), "{:?}", r.pending);
        assert_eq!(waits(&d), NOTHING, "late: {is_late}, {tried:?}");
    }
}

#[test]
fn a_second_try_is_failing_and_not_loading() {
    let mut r = Rig::interactive();
    let a = t(3, 2, 2);
    let need = drawn(&[a]);
    r.step(&need);
    fail(&mut r, mesh(a), Failure::Transient);
    let said = until_tried(&mut r, &need, mesh(a));
    assert!(said.len() > 2, "it waits before it is tried again");
    assert!(all(&said, FAILING), "{said:?}");
    assert_eq!(waits(&r.step(&need)), FAILING, "in flight again");
    r.load_where(|_| true);
    assert_eq!(waits(&r.settle(&need, 20)), NOTHING);
}

#[test]
fn one_that_fails_does_not_hide_that_another_loads() {
    let mut r = Rig::interactive();
    let (a, b) = (t(3, 2, 2), t(3, 3, 2));
    let need = drawn(&[a, b]);
    r.step(&need);
    fail(&mut r, mesh(a), Failure::Transient);
    assert_eq!(waits(&r.step(&need)), BOTH);
    r.load_where(|x| x == mesh(b));
    let d = r.step(&need);
    r.upload(&d);
    assert_eq!(waits(&r.step(&need)), FAILING);
}

#[test]
fn a_slow_load_is_loading_between_its_tries() {
    let mut r = Rig::interactive();
    let a = t(3, 2, 2);
    let need = drawn(&[a]);
    r.step(&need);
    // Often enough for its origin to count as down, were a late answer a
    // failure of it (it is not: `an_origin_that_answers_under_way_is_not_down`).
    for _ in 0..6 {
        fail(&mut r, mesh(a), Failure::UnderWay);
        let said = until_tried(&mut r, &need, mesh(a));
        assert!(all(&said, LOADING), "{said:?}");
    }
    // Whatever was late before, this is a failure.
    fail(&mut r, mesh(a), Failure::Transient);
    assert_eq!(waits(&r.step(&need)), FAILING);
    until_tried(&mut r, &need, mesh(a));
    fail(&mut r, mesh(a), Failure::UnderWay);
    assert_eq!(waits(&r.step(&need)), FAILING, "late does not undo it");
}

#[test]
fn the_time_limit_is_not_a_failure() {
    let mut r = Rig::interactive();
    let a = t(3, 2, 2);
    let need = drawn(&[a]);
    let ds = r.idle_for(&need, Micros::from_secs(15));
    assert!(ds.iter().any(|d| !d.cancel.is_empty()), "no limit was met");
    assert!(ds.iter().all(|d| waits(d) == LOADING));
    if !r.pending.contains_key(&mesh(a)) {
        until_tried(&mut r, &need, mesh(a));
    }
    fail(&mut r, mesh(a), Failure::Transient);
    let ds = r.idle_for(&need, Micros::from_secs(60));
    assert!(ds.iter().any(|d| !d.cancel.is_empty()), "no limit was met");
    assert!(ds.iter().all(|d| waits(d) == FAILING));
}

#[test]
fn a_failure_out_of_view_is_forgotten() {
    let mut r = Rig::interactive();
    let (a, b) = (t(3, 2, 2), t(3, 5, 5));
    let elsewhere = drawn(&[b]);
    r.settle(&elsewhere, 20);
    let need = drawn(&[a]);
    r.step(&need);
    fail(&mut r, mesh(a), Failure::Transient);
    assert_eq!(waits(&r.step(&need)), FAILING);
    assert_eq!(waits(&r.step(&elsewhere)), NOTHING);
    assert_eq!(waits(&r.step(&need)), FAILING, "back before it is retried");
}

/// The coarse floor, wanted whatever the view: it counts under ground in
/// view that is not drawn with its own tile yet.
#[test]
fn the_floor_counts_only_under_ground_not_drawn_yet() {
    let mut c = Rig::interactive_config();
    c.pinned_level = Some(2);
    let mut r = Rig::new(c);
    let a = t(4, 5, 5);
    let (below, far) = (t(2, 1, 1), t(2, 3, 3));
    let mut need = drawn(&[a]);
    let mut up = parent(a);
    while let Some(p) = up {
        need.ancestors.push((p, need_of(p)));
        up = parent(p);
    }
    need.ancestors.push((far, need_of(far)));
    need.ancestors.sort_by_key(|(id, _)| *id);
    for _ in 0..3 {
        r.step(&need);
    }
    for x in [mesh(a), mesh(below), mesh(far)] {
        assert!(r.pending.contains_key(&x), "{x:?} is not asked for");
    }
    // Everything else is in, and the far one alone is on its way.
    let but = |not: &[TileId]| {
        let not: Vec<_> = not.iter().map(|id| mesh(*id)).collect();
        move |x: ResourceId| !not.contains(&x)
    };
    r.load_where(but(&[a, below, far]));
    let settle = |r: &mut Rig| {
        let mut d = r.step(&need);
        for _ in 0..5 {
            r.upload(&d);
            d = r.step(&need);
        }
        d
    };
    settle(&mut r);
    fail(&mut r, mesh(far), Failure::Transient);
    assert_eq!(waits(&r.step(&need)), LOADING, "the far one failed");
    fail(&mut r, mesh(below), Failure::Transient);
    assert_eq!(waits(&r.step(&need)), BOTH, "the one below failed");
    r.load_where(|x| x == mesh(a));
    assert_eq!(waits(&settle(&mut r)), NOTHING, "drawn with its own tile");
}

/// An origin that is down is asked for one thing at a time. What waits for its
/// turn meanwhile, never tried itself, is failing: an origin is down only after
/// loads of it failed.
#[test]
fn what_waits_for_an_origin_that_is_down_is_not_forgotten() {
    let (why, what) = (Failure::Transient, FAILING);
    let mut r = Rig::interactive();
    let before = drawn(&row(1));
    r.step(&before);
    for id in row(1) {
        fail(&mut r, mesh(id), why);
    }
    // Until something is asked for again, which the origin holds up.
    while r.pending.is_empty() {
        r.step(&before);
    }
    let after = drawn(&row(5));
    let mut waited = 0;
    while row(5).iter().all(|id| !r.pending.contains_key(&mesh(*id))) {
        let d = r.step(&after);
        let is_tried = !row(5).iter().all(|id| !r.pending.contains_key(&mesh(*id)));
        assert!(is_tried || waits(&d) == what, "{why:?}: {:?}", waits(&d));
        waited += 1;
        assert!(waited < 10_000, "never tried");
    }
    assert!(waited > 2, "{why:?}: nothing was held up");
    // One is tried now, and the others go on waiting.
    let d = r.step(&after);
    assert_eq!(waits(&d), BOTH);
    for _ in 0..3_000 {
        let d = r.step(&after);
        r.complete(&d);
        r.load_where(|_| true);
    }
    assert_eq!(waits(&r.step(&after)), NOTHING);
}

/// The tiles of one row, all of one origin.
fn row(y: u64) -> [TileId; 5] {
    [0, 1, 2, 3, 4].map(|x| t(3, x, y))
}

/// How many of `tiles` are in flight.
fn tried(r: &Rig, tiles: &[TileId]) -> usize {
    tiles
        .iter()
        .filter(|id| r.pending.contains_key(&mesh(**id)))
        .count()
}

/// An origin that answers "under way" has answered: however often it says so
/// in a row, it is not down, and what else is wanted of it is asked for at
/// once. The same number of failures takes it down.
#[test]
fn an_origin_that_answers_under_way_is_not_down() {
    for (why, is_down) in [(Failure::Transient, true), (Failure::UnderWay, false)] {
        let mut r = Rig::interactive();
        r.step(&drawn(&row(1)));
        for id in row(1) {
            fail(&mut r, mesh(id), why);
        }
        let after = drawn(&row(5));
        let d = r.step(&after);
        let n = tried(&r, &row(5));
        if is_down {
            assert!(n <= 1, "{why:?}: {n} asked of a down origin");
        } else {
            assert_eq!(n, 5, "{why:?}: held back as if down");
            assert_eq!(waits(&d), LOADING, "late is not failing");
        }
    }
}

/// The answer "under way" of a down origin's probe is an answer: the origin is
/// up again, and what waited for it is asked for at once.
#[test]
fn an_answer_under_way_brings_a_down_origin_back() {
    let mut r = Rig::interactive();
    r.step(&drawn(&row(1)));
    for id in row(1) {
        fail(&mut r, mesh(id), Failure::Transient);
    }
    let after = drawn(&row(5));
    let mut waited = 0;
    while r.pending.is_empty() {
        r.step(&after);
        waited += 1;
        assert!(waited < 10_000, "never probed");
    }
    assert_eq!(r.pending.len(), 1, "one probe at a time: {:?}", r.pending);
    let probe = *r.pending.keys().next().unwrap();
    fail(&mut r, probe, Failure::UnderWay);
    r.step(&after);
    let n = tried(&r, &row(5));
    assert!(n >= 4, "{n} asked once the origin answered");
}
