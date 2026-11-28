// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The poses' contract (`docs/explorations/budget-preload-by-expected-value.md`
//! §7bis.9, D4–D8): the present view protected and independent of the poses
//! ahead, the poses' uses fused, a truncated pose dropped whole, coarse
//! before fine, and the same need giving the same decisions whatever order
//! the poses come in.

#![allow(clippy::unwrap_used, clippy::panic)]

mod budget_common;

use std::collections::{BTreeMap, BTreeSet};

use budget_common::*;
use proptest::prelude::*;
use tuile_budget::{
    fuse, BudgetConfig, Bytes, Membership, Micros, NeedSet, PoseUse, PoseWants, ResourceId, TileId,
    UseKind, CERTAIN,
};

fn p(permille: u32) -> u16 {
    u16::try_from(permille * CERTAIN / 1_000).unwrap()
}

fn pose(tiles: &[TileId], permille: u32, due_ms: u64) -> PoseWants {
    PoseWants {
        tiles: tiles
            .iter()
            .map(|t| (*t, p(permille), Micros::from_millis(due_ms)))
            .collect(),
        kind: Some(UseKind::Predicted),
        truncated: false,
    }
}

/// The present view: level-6 tiles drawn, a blocker, their chain.
fn present() -> NeedSet {
    let drawn_tiles: Vec<TileId> = (0..4).map(|x| t(6, 20 + x, 30)).collect();
    let mut n = drawn(&drawn_tiles);
    n.blockers.push((t(7, 40, 60), need(t(7, 40, 60))));
    let mut chain = BTreeSet::new();
    for d in &drawn_tiles {
        let mut c = parent(*d);
        while let Some(a) = c {
            chain.insert(a);
            c = parent(a);
        }
    }
    n.ancestors = chain.into_iter().map(|a| (a, need(a))).collect();
    n
}

fn joined(base: &NeedSet, poses: &[PoseWants]) -> NeedSet {
    let mut n = base.clone();
    n.join_poses(poses, 10, parent, |t| Some(need(t)));
    n
}

/// Test 1 — the present's independence: the poses change nothing of what
/// the present view lists — the same tiles, in the same lists, in the same
/// order, with the same needs — they only attach their uses to it. Red if
/// a pose's tile were moved into (or out of) a present list.
#[test]
fn the_poses_change_nothing_the_present_view_lists() {
    let base = present();
    let poses = [
        pose(&[t(6, 20, 30), t(6, 30, 30), t(7, 40, 60)], 700, 250),
        pose(&[t(5, 10, 15), t(6, 31, 30)], 400, 1_000),
    ];
    let n = joined(&base, &poses);
    let strip = |l: &[(TileId, tuile_budget::Need)]| -> Vec<(TileId, u32, f32)> {
        l.iter().map(|(t, n)| (*t, n.level, n.sse_excess)).collect()
    };
    assert_eq!(strip(&n.drawn), strip(&base.drawn));
    assert_eq!(strip(&n.blockers), strip(&base.blockers));
    assert_eq!(strip(&n.ancestors), strip(&base.ancestors));
    let listed: BTreeSet<TileId> = base
        .drawn
        .iter()
        .chain(&base.blockers)
        .chain(&base.ancestors)
        .map(|(t, _)| *t)
        .collect();
    assert!(
        n.candidates.iter().all(|(t, _)| !listed.contains(t)),
        "a present tile listed again as a candidate"
    );
    // The uses are attached: the drawn tile the first pose names carries it.
    let d = n.drawn.iter().find(|(t, _)| *t == t6(20)).unwrap();
    assert_eq!(d.1.uses.len(), 1);
    assert!(!n.candidates.is_empty());
}

fn t6(x: u64) -> TileId {
    t(6, x, 30)
}

/// Test 2 — the protected status: a candidate worth all it can be (certain,
/// due now) never delays a hole of the present view, nor evicts what it
/// draws, however tight the budget. Red with candidates in the present's
/// precedence.
#[test]
fn a_candidate_of_any_value_never_delays_or_evicts_the_present() {
    let mut c = BudgetConfig::interactive(Bytes::mib(4));
    c.pinned_level = None;
    c.max_in_flight = tuile_budget::PerClass::splat(2);
    let mut r = Rig::new(c);
    let here: Vec<TileId> = (0..4).map(|x| t(8, 100 + x, 100)).collect();
    let mut n = drawn(&here);
    let many: Vec<TileId> = (0..200).map(|x| t(9, x, 500)).collect();
    n.join_poses(&[pose(&many, 1_000, 0)], 10, parent, |t| Some(need(t)));
    // The first steps start the present view's holes, never a candidate
    // before them.
    let mut started_present = BTreeSet::new();
    for _ in 0..40 {
        let d = r.step(&n);
        for s in &d.start {
            let ResourceId::Mesh(t) = s.resource else {
                continue;
            };
            if here.contains(&t) {
                started_present.insert(t);
            } else {
                assert_eq!(
                    started_present.len(),
                    here.len(),
                    "candidate {t:?} started before the present's holes"
                );
            }
        }
        for e in &d.evict {
            if let ResourceId::Mesh(t) = e {
                assert!(
                    !here.contains(t),
                    "the present's {t:?} evicted for a candidate"
                );
            }
        }
        r.complete(&d);
    }
    assert_eq!(started_present.len(), here.len());
}

/// Test 3 — the fusion: a tile two poses name is worth `1 − Π(1 − Pj)` at
/// the earliest of their deadlines, not the likelier alone nor the later.
#[test]
fn the_poses_uses_fuse() {
    let a = PoseUse {
        kind: UseKind::Predicted,
        p: p(600),
        due: Micros::from_millis(1_000),
    };
    let b = PoseUse {
        kind: UseKind::Exact,
        p: p(500),
        due: Micros::from_millis(250),
    };
    let (fused, due) = fuse(&[a, b]).unwrap();
    assert_eq!(fused, CERTAIN * 8 / 10, "1 − 0.4 × 0.5");
    assert_eq!(due, Micros::from_millis(250));
    assert_eq!(fuse(&[]), None);
    // Joined: one use per pose, earliest first.
    let n = joined(
        &NeedSet::new(),
        &[
            pose(&[t(9, 1, 1)], 600, 1_000),
            pose(&[t(9, 1, 1)], 500, 250),
        ],
    );
    let (_, c) = n.candidates.iter().find(|(x, _)| *x == t(9, 1, 1)).unwrap();
    assert_eq!(c.uses.len(), 2);
    assert_eq!(c.uses[0].due, Micros::from_millis(250));
    assert_eq!(fuse(&c.uses).unwrap().0, CERTAIN * 8 / 10);
}

/// Test 4 — the truncation: a pose whose pass was cut at its bound adds
/// nothing, neither candidates nor uses; the others are kept whole.
#[test]
fn a_truncated_pose_is_dropped_whole() {
    let mut cut = pose(&[t(9, 2, 2), t(6, 20, 30)], 900, 0);
    cut.truncated = true;
    let whole = pose(&[t(9, 3, 3)], 300, 500);
    let n = joined(&present(), &[cut, whole]);
    let named: BTreeSet<TileId> = n.candidates.iter().map(|(t, _)| *t).collect();
    assert!(!named.contains(&t(9, 2, 2)));
    assert!(named.contains(&t(9, 3, 3)));
    let d = n.drawn.iter().find(|(x, _)| *x == t(6, 20, 30)).unwrap();
    assert!(d.1.uses.is_empty(), "the cut pose's use attached");
}

/// Test 5 — a film speculates on nothing (D6): its specification lists no
/// reachable floor; every other kind does.
#[test]
fn a_film_speculates_on_nothing() {
    use tuile_budget::SpecKind;
    for k in SpecKind::ALL {
        let film = matches!(k, SpecKind::Film | SpecKind::FpvFilm);
        assert_eq!(k.speculates(), !film, "{k:?}");
    }
}

/// Test 7 — no list, category, label or series of the budget names a tile
/// for being near the eye: the memberships are the present's lists and the
/// poses' candidates, the reasons the poses' kinds.
#[test]
fn no_neighbourhood_category_survives() {
    let lists: Vec<String> = Membership::ALL.iter().map(|m| format!("{m:?}")).collect();
    assert_eq!(lists, ["Drawn", "Blocker", "Ancestor", "Candidate"]);
    for w in tuile_budget::score::WantReason::ALL {
        assert!(
            [
                "present",
                "ancestor",
                "floor",
                "predicted",
                "exact",
                "reachable",
                "refresh"
            ]
            .contains(&w.label()),
            "{w:?}"
        );
    }
    let series = tuile_budget::observe::BudgetSignals::default().series();
    for (name, labels, _) in &series {
        let all = std::iter::once(name.to_string()).chain(
            labels
                .iter()
                .flat_map(|(k, v)| [k.to_string(), v.to_string()]),
        );
        for s in all {
            let s = s.to_ascii_lowercase();
            assert!(
                !s.contains("ring") && !s.contains("proximity") && !s.contains("rho"),
                "series {name}: {s}"
            );
        }
    }
}

/// Test 8 — determinism and replay: the same poses in any order give the
/// same need, and the same need the same decisions, step for step.
#[test]
fn the_poses_order_changes_nothing() {
    let poses = vec![
        pose(&[t(9, 1, 1), t(9, 2, 1)], 600, 1_000),
        pose(&[t(9, 2, 1), t(8, 0, 0)], 300, 250),
        pose(&[t(6, 20, 30)], 900, 500),
    ];
    let mut rev = poses.clone();
    rev.reverse();
    let a = joined(&present(), &poses);
    let b = joined(&present(), &rev);
    assert_eq!(a, b);
    let run = |n: &NeedSet| {
        let mut r = Rig::interactive();
        let mut out = Vec::new();
        for _ in 0..30 {
            let d = r.step(n);
            out.push((
                d.start.iter().map(|s| s.resource).collect::<Vec<_>>(),
                d.evict.clone(),
            ));
            r.complete(&d);
        }
        out
    };
    assert_eq!(run(&a), run(&b));
}

/// Coarse before fine, sampled: a coarse tile is the fallback of all under
/// it, so its fused probability is at least any of its descendants', and no
/// candidate starts loading while one of its ancestors the need lists is
/// neither resident nor started.
fn coarse_first_holds(poses: &[PoseWants], budget_mib: u64) -> Result<(), TestCaseError> {
    let n = joined(&NeedSet::new(), poses);
    let by_tile: BTreeMap<TileId, u32> = n
        .candidates
        .iter()
        .map(|(t, c)| (*t, fuse(&c.uses).map_or(0, |u| u.0)))
        .collect();
    for (t, p) in &by_tile {
        let mut c = parent(*t);
        while let Some(a) = c {
            if let Some(pa) = by_tile.get(&a) {
                prop_assert!(pa >= p, "{a:?} {pa} < its descendant {t:?} {p}");
            }
            c = parent(a);
        }
    }
    let mut cfg = BudgetConfig::interactive(Bytes::mib(budget_mib));
    cfg.pinned_level = None;
    cfg.max_in_flight = tuile_budget::PerClass::splat(3);
    let mut r = Rig::new(cfg);
    let mut started: BTreeSet<TileId> = BTreeSet::new();
    for _ in 0..80 {
        let d = r.step(&n);
        for s in &d.start {
            let ResourceId::Mesh(t) = s.resource else {
                continue;
            };
            let mut c = parent(t);
            while let Some(a) = c {
                if by_tile.contains_key(&a) {
                    let held =
                        r.b.resource(ResourceId::Mesh(a))
                            .is_some_and(|v| v.gpu > Bytes::ZERO);
                    prop_assert!(
                        held || started.contains(&a),
                        "{t:?} started before its ancestor {a:?}"
                    );
                }
                c = parent(a);
            }
            started.insert(t);
        }
        r.complete(&d);
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_fine_candidate_never_goes_before_its_coarse_ancestor(
        poses in proptest::collection::vec(
            (proptest::collection::vec((3u32..10, 0u64..64, 0u64..64), 1..12), 1u32..1_000, 0u64..2_000),
            1..5,
        ),
        mib in 2u64..64,
    ) {
        let poses: Vec<PoseWants> = poses
            .into_iter()
            .map(|(tiles, permille, due)| {
                let tiles: Vec<TileId> = tiles
                    .into_iter()
                    .map(|(l, x, y)| t(l, x % (1 << l), y % (1 << l)))
                    .collect();
                pose(&tiles, permille, due)
            })
            .collect();
        coarse_first_holds(&poses, mib)?;
    }
}

/// Under a tight budget the coarsest goes last: what the poses named and the
/// budget held, released under pressure, goes finer first, level by level.
#[test]
fn under_a_tight_budget_the_coarsest_survives_last() {
    let mut cfg = BudgetConfig::interactive(Bytes::mib(64));
    cfg.pinned_level = None;
    let mut r = Rig::new(cfg);
    let mut tiles = Vec::new();
    for l in 3..=9u32 {
        for x in 0..6u64 {
            tiles.push(t(l, x, 1));
        }
    }
    let n = joined(&NeedSet::new(), &[pose(&tiles, 500, 500)]);
    r.settle(&n, 400);
    r.b.retarget(Bytes::mib(1));
    let mut finest_left = u32::MAX;
    let mut evicted = 0;
    for _ in 0..40 {
        let d = r.step(&n);
        for e in &d.evict {
            let ResourceId::Mesh(t) = e else { continue };
            let l = t.terrain_coord().0;
            assert!(
                l <= finest_left,
                "level {l} released after level {finest_left}"
            );
            finest_left = l;
            evicted += 1;
        }
        r.complete(&d);
    }
    assert!(evicted > 0, "nothing released: the test proves nothing");
}

/// A prediction never delays the present need: with every slot of the
/// class taken by a candidate's load, a swap's blocker preempts it (and a
/// hole preempts any preload), even while a pose still names the
/// candidate.
#[test]
fn a_blocker_preempts_a_predicted_load_in_flight() {
    let mut c = Rig::interactive_config();
    c.max_in_flight[tuile_budget::Class::TerrainMesh] = 1;
    let mut r = Rig::new(c);
    let (g, b) = (t(3, 1, 1), t(3, 6, 6));
    let ahead = NeedSet {
        candidates: vec![(g, posed(need(g)))],
        ..NeedSet::new()
    };
    let d = r.step(&ahead);
    assert_eq!(
        d.start.iter().map(|s| s.resource).collect::<Vec<_>>(),
        vec![ResourceId::Mesh(g)],
        "the fixture: the candidate takes the only slot"
    );
    let swap = NeedSet {
        blockers: vec![(b, need(b))],
        candidates: vec![(g, posed(need(g)))],
        ..NeedSet::new()
    };
    let d = r.step(&swap);
    assert!(
        d.cancel.iter().any(|(x, _)| *x == ResourceId::Mesh(g)),
        "the predicted load kept its slot against a blocker"
    );
    assert!(
        d.start.iter().any(|s| s.resource == ResourceId::Mesh(b)),
        "the blocker did not start"
    );
}
