// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A preload carries its imagery: a pose's candidate the budget preloads
//! is wanted with the drapes its need lists, so that when the view draws
//! it, its ground arrives dressed at its own level and not as geometry under
//! a coarser ancestor's drape.
//!
//! The need is the one the geometry server's traversal builds
//! (`tuile_core::runtime::need`, `need_of`): every entry, preload or not,
//! carries its imagery need.

#![allow(clippy::unwrap_used, clippy::panic)]

mod budget_common;

use std::collections::BTreeSet;

use budget_common::*;
use tuile_budget::{Micros, Need, NeedSet, PoseUse, ResourceId, TileId, UseKind, CERTAIN};

/// The drawn ground: the level-13 tiles around `(x, y)` within one tile.
fn drawn_around(x: u64, y: u64) -> Vec<TileId> {
    let mut out = Vec::new();
    for dx in 0..2 {
        for dy in 0..2 {
            out.push(t(13, x + dx, y + dy));
        }
    }
    out
}

/// The need of a still view drawing `drawn` at level 13, every entry
/// draped at its own level: the chain of the drawn tiles as ancestors, and
/// as candidates the level-13 tiles two tiles out that a pose selects with
/// the use `ahead` (a pan's pose, say).
fn still_view(drawn: &[TileId], ahead: PoseUse) -> NeedSet {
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
    let (_, x0, y0) = drawn[0].terrain_coord();
    for x in x0 - 2..x0 + 4 {
        for y in y0 - 2..y0 + 4 {
            let id = t(13, x, y);
            if set.contains(&id) {
                continue;
            }
            ns.candidates.push((id, draped(id, 13).with_use(ahead)));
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

/// A predicted pose's candidates are preloaded with their drapes. With
/// room for everything and a still view (512 MiB, no pinned floor), every
/// candidate mesh the budget loads has a drape loaded with it.
///
/// The chain above what is drawn keeps its own rule (`Budget::draped`): an
/// ancestor asks for no drape of its own levels, only its children's
/// stand-in while a child needs it — the whole chain asking for its drapes
/// was measured never to converge on a still view.
///
/// Red on the poses' contract (#380): `Budget::draped` (engine.rs) lets
/// only drawn tiles and blockers ask for drapes, so a candidate wants its
/// mesh alone.
#[test]
fn a_predicted_poses_candidates_are_preloaded_with_their_drapes() {
    let mut r = Rig::interactive();
    let drawn = drawn_around(4_100, 2_900);
    let need = still_view(&drawn, predicted(500, 600));
    let started = started_settling(&mut r, &need);
    for &d in &drawn {
        assert!(
            started.contains(&ResourceId::Mesh(d)) && started.contains(&dr(d, 13)),
            "the fixture is wrong: drawn {d:?} not loaded with its drape"
        );
    }
    let posed = bare_preloads(&need.candidates, &started);
    let posed_meshes = need
        .candidates
        .iter()
        .filter(|(id, _)| started.contains(&ResourceId::Mesh(*id)))
        .count();
    assert!(
        posed_meshes > 0,
        "the fixture is wrong: no candidate mesh preloaded"
    );
    assert!(
        posed.is_empty(),
        "preloaded without imagery: {} of {} candidate meshes",
        posed.len(),
        posed_meshes,
    );
}

/// A pose's use of probability `permille`, due in `ms`.
fn predicted(ms: u64, permille: u32) -> PoseUse {
    PoseUse {
        kind: UseKind::Predicted,
        p: u16::try_from(permille * CERTAIN / 1_000).unwrap(),
        due: Micros::from_millis(ms),
    }
}

/// A candidate an exact pose names (a film's next frames, certain) is
/// preloaded with its drapes too: the pose that loads a mesh ahead of the
/// camera loads its imagery.
#[test]
fn an_exact_poses_candidates_are_preloaded_with_their_drapes() {
    let mut r = Rig::interactive();
    let drawn = drawn_around(4_100, 2_900);
    let exact = PoseUse {
        kind: UseKind::Exact,
        p: u16::try_from(CERTAIN).unwrap(),
        due: Micros::from_millis(500),
    };
    let need = still_view(&drawn, exact);
    let started = started_settling(&mut r, &need);
    let meshes = need
        .candidates
        .iter()
        .filter(|(id, _)| started.contains(&ResourceId::Mesh(*id)))
        .count();
    assert!(
        meshes > 0,
        "the fixture is wrong: no candidate mesh preloaded"
    );
    let bare = bare_preloads(&need.candidates, &started);
    assert!(
        bare.is_empty(),
        "posed and preloaded without imagery: {} of {} candidate meshes",
        bare.len(),
        meshes
    );
}
