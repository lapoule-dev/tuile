// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A preload carries its imagery: a tile the budget preloads (a pose's
//! candidates — the reachable floor's, a prediction's — and the chain above
//! what is drawn) is wanted with the drapes its need lists, so that when the view draws
//! it, its ground arrives dressed at its own level and not as geometry under
//! a coarser ancestor's drape.
//!
//! The need is the one the geometry server's traversal builds
//! (`tuile_core::runtime::need`, `need_of`): every entry, preload or not,
//! carries its imagery need.

#![allow(clippy::unwrap_used, clippy::panic)]

use tuile_budget_fixtures as budget_common;

use std::collections::BTreeSet;

use budget_common::*;
use tuile_budget::{Micros, Need, NeedSet, PoseUse, ResourceId, TileId, UseKind, CERTAIN};

/// The drawn ground: the `side` × `side` block of level-13 tiles whose
/// north-west corner is `(x, y)`.
fn drawn_block(x: u64, y: u64, side: u64) -> Vec<TileId> {
    let mut out = Vec::new();
    for dx in 0..side {
        for dy in 0..side {
            out.push(t(13, x + dx, y + dy));
        }
    }
    out
}

/// The drawn ground: the level-13 tiles around `(x, y)` within one tile.
fn drawn_around(x: u64, y: u64) -> Vec<TileId> {
    drawn_block(x, y, 2)
}

/// The need of a still view drawing `drawn` at level 13, every entry
/// draped at its own level: the chain of the drawn tiles as ancestors, and
/// a pose's candidates, level-13 neighbours two tiles out, each used as
/// `pose` says.
fn still_view(drawn: &[TileId], pose: PoseUse) -> NeedSet {
    let set: BTreeSet<TileId> = drawn.iter().copied().collect();
    let mut ns = NeedSet::default();
    for &d in drawn {
        ns.drawn.push((d, draped(d, 13)));
    }
    let mut chain = BTreeSet::new();
    for &d in drawn {
        let mut p = parent(d);
        while let Some(a) = p {
            chain.insert(a);
            p = parent(a);
        }
    }
    for a in chain {
        let (l, ..) = a.terrain_coord();
        ns.ancestors.push((a, draped(a, l)));
    }
    let coords = || drawn.iter().map(|d| d.terrain_coord());
    let x0 = coords().map(|(_, x, _)| x).min().unwrap_or(0);
    let x1 = coords().map(|(_, x, _)| x).max().unwrap_or(0);
    let y0 = coords().map(|(.., y)| y).min().unwrap_or(0);
    let y1 = coords().map(|(.., y)| y).max().unwrap_or(0);
    for x in x0 - 2..=x1 + 2 {
        for y in y0 - 2..=y1 + 2 {
            let id = t(13, x, y);
            if set.contains(&id) {
                continue;
            }
            ns.candidates.push((id, draped(id, 13).with_use(pose)));
        }
    }
    ns
}

/// Every resource started while stepping on `need` with every load and
/// upload completed, until a step asks for nothing (at most 600 steps).
fn started_settling(r: &mut Rig, need: &NeedSet) -> BTreeSet<ResourceId> {
    let mut started = BTreeSet::new();
    for _ in 0..600 {
        let d = r.step(need);
        started.extend(d.start.iter().map(|s| s.resource));
        let idle = d.start.is_empty() && d.deliver.is_empty() && d.upload_plan.items.is_empty();
        if idle {
            break;
        }
        r.complete(&d);
    }
    started
}

/// The tiles of `list` whose mesh was started but none of whose drapes was.
fn bare_preloads(list: &[(TileId, Need)], started: &BTreeSet<ResourceId>) -> Vec<TileId> {
    list.iter()
        .map(|(id, _)| *id)
        .filter(|id| started.contains(&ResourceId::Mesh(*id)))
        .filter(|id| {
            !started
                .iter()
                .any(|r| matches!(r, ResourceId::Drape { tile, .. } if tile == id))
        })
        .collect()
}

/// The reachable floor's candidates (no prediction) and the chain above
/// what is drawn are preloaded with their drapes. With room for everything
/// and a still view (512 MiB, no pinned floor), every candidate and
/// ancestor mesh the budget loads has a drape loaded with it.
///
/// Red on main: `Budget::draped` (engine.rs) lets only drawn tiles and
/// blockers ask for drapes, so a candidate or ancestor tile wants its mesh alone
/// (`tile_wants`' arm for an undrawn candidate never runs).
#[test]
fn the_candidates_and_the_chains_preloads_carry_their_drapes() {
    let mut r = Rig::interactive();
    let drawn = drawn_around(4_100, 2_900);
    let reachable = PoseUse {
        kind: UseKind::Reachable,
        p: u16::try_from(CERTAIN).unwrap_or(u16::MAX),
        due: Micros::from_millis(500),
    };
    let need = still_view(&drawn, reachable);
    let started = started_settling(&mut r, &need);
    for &d in &drawn {
        assert!(
            started.contains(&ResourceId::Mesh(d)) && started.contains(&dr(d, 13)),
            "the fixture is wrong: drawn {d:?} not loaded with its drape"
        );
    }
    let candidates = bare_preloads(&need.candidates, &started);
    let chain = bare_preloads(&need.ancestors, &started);
    let candidate_meshes = need
        .candidates
        .iter()
        .filter(|(id, _)| started.contains(&ResourceId::Mesh(*id)))
        .count();
    assert!(
        candidate_meshes > 0,
        "the fixture is wrong: no candidate mesh preloaded"
    );
    assert!(
        candidates.is_empty() && chain.is_empty(),
        "preloaded without imagery: {} of {} candidate meshes, {} of {} ancestors",
        candidates.len(),
        candidate_meshes,
        chain.len(),
        need.ancestors.len()
    );
}

/// A prediction's candidates are preloaded with their drapes too: the
/// prediction that loads a mesh ahead of the camera loads its imagery.
///
/// Red on main for the same reason (`Budget::draped`).
#[test]
fn predicted_candidates_are_preloaded_with_their_drapes() {
    let mut r = Rig::interactive();
    let drawn = drawn_around(4_100, 2_900);
    let predicted = PoseUse {
        kind: UseKind::Predicted,
        p: u16::try_from(CERTAIN * 9 / 10).unwrap_or(u16::MAX),
        due: Micros::from_millis(500),
    };
    let need = still_view(&drawn, predicted);
    let started = started_settling(&mut r, &need);
    let candidate_meshes = need
        .candidates
        .iter()
        .filter(|(id, _)| started.contains(&ResourceId::Mesh(*id)))
        .count();
    assert!(
        candidate_meshes > 0,
        "the fixture is wrong: no candidate mesh preloaded"
    );
    let bare = bare_preloads(&need.candidates, &started);
    assert!(
        bare.is_empty(),
        "predicted and preloaded without imagery: {} of {} candidate meshes",
        bare.len(),
        candidate_meshes
    );
}

/// The present need's loads before the preloads no pose asks for: while a
/// drawn tile's load waits to start, the reachable floor's candidates start
/// nothing — no mesh, no drape — whatever slots and room are free. No load
/// completes here, so the drawn tiles' stay in flight.
///
/// The view draws more tiles than the mesh class has slots, so a drawn
/// mesh is refused its start every step and the gate stays shut. The
/// drapes are the class the gate must be read on: the drawn tiles' hold a
/// fraction of their own quota, so the floor's are refused on the gate and
/// on nothing else. A 2 × 2 view instead proves nothing here — its loads
/// all start, the gate never shuts, and the floor's drapes stop only where
/// the drape quota is small enough for the chain's preloads to fill it.
#[test]
fn the_reachable_floor_waits_for_the_present_needs_loads() {
    let mut r = Rig::interactive();
    let drawn = drawn_block(4_100, 2_900, 5);
    let reachable = PoseUse {
        kind: UseKind::Reachable,
        p: u16::try_from(CERTAIN).unwrap_or(u16::MAX),
        due: Micros::from_millis(500),
    };
    let need = still_view(&drawn, reachable);
    let mut started = BTreeSet::new();
    for _ in 0..8 {
        let d = r.step(&need);
        started.extend(d.start.iter().map(|s| s.resource));
    }
    let drawn_meshes = drawn
        .iter()
        .filter(|d| started.contains(&ResourceId::Mesh(**d)))
        .count();
    assert!(
        drawn_meshes > 0 && drawn_meshes < drawn.len(),
        "the fixture is wrong: {drawn_meshes} of {} drawn meshes started, so none waits to start",
        drawn.len()
    );
    let drawn_drapes = drawn
        .iter()
        .filter(|d| started.contains(&dr(**d, 13)))
        .count();
    assert!(
        drawn_drapes == drawn.len(),
        "the fixture is wrong: the drape class has no free slot left for the floor \
         ({drawn_drapes} of {} drawn drapes started)",
        drawn.len()
    );
    let early: Vec<ResourceId> = started
        .iter()
        .copied()
        .filter(|s| need.candidates.iter().any(|(id, _)| *id == s.tile()))
        .collect();
    assert!(
        early.is_empty(),
        "the reachable floor started beside the present need's loads: {early:?}"
    );
}

/// A load of the present need in flight holds its own slot and wants no
/// other: once every load the view draws is in flight and none waits to
/// start, the reachable floor's candidates take the slots left free. One
/// drawn tile and no chain above it, so its two loads start at once and
/// leave their classes' slots free. No load completes here.
///
/// Red where any present load in flight shuts the gate: the slots stay
/// idle for as long as the drawn tile's loads are in flight, and the
/// anticipation falls behind the view (the rotation and back-and-forth
/// scenarios of `budget_sim` refetch what it would have held).
#[test]
fn a_present_load_in_flight_leaves_the_free_slots_to_the_reachable_floor() {
    let mut r = Rig::interactive();
    let drawn = vec![t(13, 4_100, 2_900)];
    let reachable = PoseUse {
        kind: UseKind::Reachable,
        p: u16::try_from(CERTAIN).unwrap_or(u16::MAX),
        due: Micros::from_millis(500),
    };
    let mut need = still_view(&drawn, reachable);
    need.ancestors.clear();
    let mut started = BTreeSet::new();
    for _ in 0..8 {
        let d = r.step(&need);
        started.extend(d.start.iter().map(|s| s.resource));
    }
    assert!(
        started.contains(&ResourceId::Mesh(drawn[0])) && started.contains(&dr(drawn[0], 13)),
        "the fixture is wrong: the drawn tile's loads did not start"
    );
    let early = started
        .iter()
        .filter(|s| need.candidates.iter().any(|(id, _)| *id == s.tile()))
        .count();
    assert!(
        early > 0,
        "the reachable floor started nothing beside the present need's loads in flight"
    );
}
