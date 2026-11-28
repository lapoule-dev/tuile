// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The traversals of the poses to come
//! (`docs/explorations/budget-preload-by-expected-value.md` §7bis.2, §7bis.5):
//! one traversal per predicted pose, each its own result, beside the
//! present view's pass and never feeding it.
//!
//! - **Separate.** Each pose is traversed on its own, with its own memo
//!   ([`NearestContent`]), reading the residency and the present pass's
//!   hysteresis memory and writing nothing the present pass reads: what the
//!   present view selects is the same with or without any pose here.
//! - **Bounded.** Each traversal gets the [`Config::max_visits`] it is given
//!   (the runtime gives a fraction of the present pass's); one cut at its
//!   bound is dropped whole — its tiles are none, its result says
//!   `truncated` — and is not walked again until its pose moves. At most
//!   `max_walks` traversals run per step: the rest keep their last result
//!   and go first next step.
//! - **Conflated.** A pose is walked again only when its footprint moved
//!   ([`FootprintKey`]: the eye to a hundredth of its height over the
//!   Earth, or of its distance to the tree's roots in another frame, the
//!   frustum's
//!   planes to a fraction of a degree, the focal), when the tree changed
//!   shape ([`TileTree::revision`]), or when a tile its last traversal
//!   asked for has arrived (its selection may now refine). A pose whose
//!   footprint is the present view's is not walked at all: its tiles are the
//!   present pass's. So a still camera, whose predicted poses hold still,
//!   costs no traversal step after step.
//!
//! What comes out is geometry: per pose, the tiles its traversal wants
//! (selected and requested, with content), its due time and whether its
//! traversal was cut. How likely each is, and what it is worth, is the
//! budget's.

use std::collections::HashSet;

use glam::DVec3;

use crate::budget::Micros;
use crate::source::{TileId, TileTree};
use crate::traversal::{
    traverse_with, Config, FrameNumber, NearestContent, Residency, TraversalOutput, ViewState,
};

/// How many pose traversals a step runs by default, at most.
pub const MAX_WALKS_PER_STEP: usize = 8;

/// A view's footprint, quantised: two views with the same key select the
/// same tiles but for what a fraction of their quantum moves. Integers, the
/// same on every target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FootprintKey {
    /// The position's quantum, sixteenths of an octave of metres.
    quantum: i32,
    position: [i64; 3],
    /// The frustum's plane normals, to 1/512.
    planes: [[i32; 3]; 6],
    /// The focal, sixteenths of an octave of pixels.
    focal: i32,
}

impl FootprintKey {
    /// The key of `view` over `tree`.
    pub fn of(tree: &dyn TileTree, view: &ViewState) -> FootprintKey {
        let p = view.position();
        // How far the eye is from the content: its height over a globe, in
        // any frame the tree is in.
        let away = tree
            .roots()
            .into_iter()
            .map(|r| tree.properties(r).bounding_volume.distance_to_point(p))
            .fold(f64::INFINITY, f64::min);
        let away = if away.is_finite() { away.max(0.0) } else { 0.0 };
        // A root's volume may hold the eye (a hemisphere's box holds the
        // air above it): over the Earth, the height says more.
        let height = crate::geo::ecef_to_geodetic(p).height;
        let away = if (-1.0e4..1.0e8).contains(&height) {
            away.max(height)
        } else {
            away
        };
        // A hundredth of that, at least a quarter of a metre, on a
        // logarithmic grid so that nearby distances share their quantum.
        let quantum = (16.0 * (0.01 * away).max(0.25).log2()).round();
        let q = (quantum / 16.0).exp2();
        let cell = |v: f64| (v / q).round() as i64;
        let normal = |n: DVec3| [n.x, n.y, n.z].map(|c| (c * 512.0).round() as i32);
        let planes = view.frustum().planes.map(|pl| normal(pl.normal));
        let focal = (16.0 * view.focal_px().max(1e-9).log2()).round() as i32;
        FootprintKey {
            quantum: quantum as i32,
            position: [cell(p.x), cell(p.y), cell(p.z)],
            planes,
            focal,
        }
    }
}

/// One pose to traverse: its view (widened by its spread, if the caller
/// widens) and when it is due.
#[derive(Clone, Copy, Debug)]
pub struct ForecastPose {
    pub view: ViewState,
    pub due: Micros,
}

/// One pose's result.
#[derive(Clone, Copy, Debug)]
pub struct PoseTiles<'a> {
    /// The pose's index in what [`ForecastPasses::walk`] was last given.
    pub index: usize,
    pub due: Micros,
    /// What its traversal wants, selected or requested, with content,
    /// sorted; empty when cut.
    pub tiles: &'a [TileId],
    /// Its traversal was cut at its bound: nothing of it is to be used.
    pub truncated: bool,
    /// Its footprint is the present view's: its tiles are the present
    /// pass's, walked by nothing here.
    pub present: bool,
}

/// What one step of [`ForecastPasses::walk`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkStats {
    /// Traversals run.
    pub walked: usize,
    /// Poses whose last result still stood (nothing it depends on moved).
    pub conflated: usize,
    /// Poses that wanted a traversal past this step's `max_walks`.
    pub deferred: usize,
    /// Traversals cut at their bound this step.
    pub truncated: usize,
    /// Poses whose footprint is the present view's.
    pub present: usize,
    /// Tiles visited, all traversals together.
    pub visited: u64,
}

#[derive(Debug, Default)]
struct Slot {
    key: Option<FootprintKey>,
    revision: Option<u64>,
    due: Micros,
    out: TraversalOutput,
    near: NearestContent,
    tiles: Vec<TileId>,
    truncated: bool,
    present: bool,
    /// The step of its last traversal.
    walked: u64,
}

/// The traversals of the poses to come, kept from step to step. See the
/// module.
#[derive(Debug, Default)]
pub struct ForecastPasses {
    slots: Vec<Slot>,
}

/// The tiles of a traversal's output a pose wants: selected or requested,
/// with content, sorted and unique.
fn wanted(tree: &dyn TileTree, out: &TraversalOutput, into: &mut Vec<TileId>) {
    into.clear();
    into.extend(
        out.selected
            .iter()
            .map(|(t, _)| *t)
            .chain(out.requests.iter().map(|r| r.tile))
            .filter(|t| tree.properties(*t).has_content),
    );
    into.sort_unstable();
    into.dedup();
}

impl ForecastPasses {
    pub fn new() -> Self {
        ForecastPasses::default()
    }

    /// Forgets every pose (no pose to come).
    pub fn clear(&mut self) {
        self.slots.clear();
    }

    /// One step: each pose of `poses` walked again if what its traversal
    /// depends on moved (see the module), at most `max_walks` of them, the
    /// poses whose footprint moved first, then the longest unwalked.
    /// `present` and `present_out` are the present views and their pass's
    /// output (read only); `config` bounds each traversal. `step` orders
    /// the deferred ones.
    #[allow(clippy::too_many_arguments)]
    pub fn walk(
        &mut self,
        tree: &dyn TileTree,
        residency: &dyn Residency,
        present: &[ViewState],
        present_out: &TraversalOutput,
        poses: &[ForecastPose],
        config: &Config,
        frame: FrameNumber,
        rendered_last: &HashSet<TileId>,
        chosen_before: &HashSet<TileId>,
        max_walks: usize,
        step: u64,
    ) -> WalkStats {
        let mut stats = WalkStats::default();
        self.slots.truncate(poses.len());
        self.slots.resize_with(poses.len(), Slot::default);
        let present_keys: Vec<FootprintKey> =
            present.iter().map(|v| FootprintKey::of(tree, v)).collect();
        let revision = tree.revision();
        // (footprint moved, last walked, index) of each pose to walk.
        let mut stale: Vec<(bool, u64, usize)> = Vec::new();
        for (i, (slot, pose)) in self.slots.iter_mut().zip(poses).enumerate() {
            slot.due = pose.due;
            let key = FootprintKey::of(tree, &pose.view);
            if present_keys.contains(&key) {
                stats.present += 1;
                slot.key = Some(key);
                slot.present = true;
                slot.truncated = present_out.truncated;
                if present_out.truncated {
                    slot.tiles.clear();
                } else {
                    wanted(tree, present_out, &mut slot.tiles);
                }
                continue;
            }
            let moved = slot.key != Some(key) || slot.present;
            let shape = revision.is_none() || slot.revision != revision;
            // A cut traversal stays cut until its pose moves: walking it
            // again would cut it again.
            let arrived = !slot.truncated
                && slot
                    .out
                    .requests
                    .iter()
                    .any(|r| residency.is_resident(r.tile));
            if moved || shape || arrived {
                stale.push((moved, slot.walked, i));
            } else {
                stats.conflated += 1;
            }
        }
        // Moved first, then the longest unwalked, then in order.
        stale.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        stats.deferred = stale.len().saturating_sub(max_walks);
        for &(_, _, i) in stale.iter().take(max_walks) {
            let slot = &mut self.slots[i];
            let view = poses[i].view;
            traverse_with(
                tree,
                residency,
                std::slice::from_ref(&view),
                config,
                frame,
                rendered_last,
                chosen_before,
                &mut slot.near,
                &mut slot.out,
            );
            stats.walked += 1;
            stats.visited += u64::from(slot.out.stats.visited);
            slot.key = Some(FootprintKey::of(tree, &view));
            slot.revision = revision;
            slot.present = false;
            slot.walked = step;
            slot.truncated = slot.out.truncated;
            if slot.truncated {
                stats.truncated += 1;
                slot.tiles.clear();
            } else {
                wanted(tree, &slot.out, &mut slot.tiles);
            }
        }
        stats
    }

    /// Every pose's last result, in the order of the poses last given.
    pub fn results(&self) -> impl Iterator<Item = PoseTiles<'_>> + '_ {
        self.slots.iter().enumerate().map(|(index, s)| PoseTiles {
            index,
            due: s.due,
            tiles: &s.tiles,
            truncated: s.truncated,
            present: s.present,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traversal::tests::{Node, TestTree};
    use crate::traversal::ResidentSet;
    use glam::DVec2;

    fn view_at(x: f64, z: f64) -> ViewState {
        ViewState::perspective(
            DVec3::new(x, 0.0, z),
            DVec3::NEG_Z,
            DVec3::Y,
            DVec2::new(1920.0, 1080.0),
            60f64.to_radians(),
        )
    }

    struct Run {
        tree: TestTree,
        residency: ResidentSet,
        passes: ForecastPasses,
        present_out: TraversalOutput,
        step: u64,
    }

    /// A quadtree over the plane `z = 0`, `depth` levels under its root of
    /// side `size`, centred on `(x, y)`.
    fn quad(x: f64, y: f64, size: f64, depth: u32) -> Node {
        let error = if depth == 0 { 0.0 } else { size / 4.0 };
        let node = Node::sphere(x, y, 0.0, size * 0.75, error);
        if depth == 0 {
            return node;
        }
        let h = size / 4.0;
        node.with(vec![
            quad(x - h, y - h, size / 2.0, depth - 1),
            quad(x + h, y - h, size / 2.0, depth - 1),
            quad(x - h, y + h, size / 2.0, depth - 1),
            quad(x + h, y + h, size / 2.0, depth - 1),
        ])
    }

    /// How many tiles [`quad`] of `depth` has.
    fn tiles(depth: u32) -> u64 {
        (4u64.pow(depth + 1) - 1) / 3
    }

    const DEPTH: u32 = 5;

    impl Run {
        fn new() -> Self {
            let tree = TestTree::new(quad(0.0, 0.0, 1600.0, DEPTH));
            Run {
                tree,
                residency: ResidentSet::default(),
                passes: ForecastPasses::new(),
                present_out: TraversalOutput::default(),
                step: 0,
            }
        }

        fn step(
            &mut self,
            present: &[ViewState],
            poses: &[ForecastPose],
            walks: usize,
        ) -> WalkStats {
            self.step += 1;
            crate::traversal::traverse(
                &self.tree,
                &self.residency,
                present,
                &Config::default(),
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut self.present_out,
            );
            self.passes.walk(
                &self.tree,
                &self.residency,
                present,
                &self.present_out,
                poses,
                &Config::default(),
                0,
                &HashSet::new(),
                &HashSet::new(),
                walks,
                self.step,
            )
        }
    }

    fn pose(view: ViewState, ms: u64) -> ForecastPose {
        ForecastPose {
            view,
            due: Micros::from_millis(ms),
        }
    }

    /// At rest, nothing is walked again: the first step walks every pose,
    /// the next ones none; a pose on the present view is never walked.
    #[test]
    fn a_still_forecast_walks_nothing_again() {
        let mut r = Run::new();
        let present = [view_at(0.0, 400.0)];
        let poses = [
            pose(view_at(0.0, 400.0), 200),
            pose(view_at(300.0, 400.0), 500),
            pose(view_at(-300.0, 300.0), 1000),
        ];
        let first = r.step(&present, &poses, 8);
        assert_eq!((first.walked, first.present), (2, 1), "{first:?}");
        for _ in 0..5 {
            let s = r.step(&present, &poses, 8);
            assert_eq!(s.walked, 0, "{s:?}");
            assert_eq!(s.conflated, 2, "{s:?}");
        }
        let results: Vec<_> = r.passes.results().collect();
        assert!(results[0].present);
        assert!(!results[1].tiles.is_empty());
        assert_eq!(results[2].due, Micros::from_millis(1000));
    }

    /// A pose that moves past its quantum is walked again; one that moves
    /// within it is not.
    #[test]
    fn a_pose_is_walked_again_when_its_footprint_moves() {
        let mut r = Run::new();
        let present = [view_at(0.0, 400.0)];
        r.step(&present, &[pose(view_at(300.0, 400.0), 200)], 8);
        let within = r.step(&present, &[pose(view_at(300.0001, 400.0), 200)], 8);
        assert_eq!(within.walked, 0, "{within:?}");
        let moved = r.step(&present, &[pose(view_at(350.0, 400.0), 200)], 8);
        assert_eq!(moved.walked, 1, "{moved:?}");
    }

    /// A tile a pose asked for arrives: the pose is walked again, and its
    /// result follows the residency.
    #[test]
    fn an_arrival_walks_the_pose_that_asked_for_it_again() {
        let mut r = Run::new();
        let present = [view_at(0.0, 400.0)];
        let poses = [pose(view_at(300.0, 200.0), 200)];
        r.step(&present, &poses, 8);
        let asked: Vec<TileId> = r.passes.slots[0]
            .out
            .requests
            .iter()
            .map(|q| q.tile)
            .collect();
        assert!(!asked.is_empty());
        for t in asked {
            r.residency.insert(t);
        }
        let s = r.step(&present, &poses, 8);
        assert_eq!(s.walked, 1, "{s:?}");
    }

    /// The bound per step: past `max_walks` the rest wait, and are walked
    /// on the next steps, the longest unwalked first.
    #[test]
    fn at_most_max_walks_traversals_run_a_step() {
        let mut r = Run::new();
        let present = [view_at(0.0, 400.0)];
        let poses: Vec<ForecastPose> = (1..=5)
            .map(|k| pose(view_at(100.0 * f64::from(k), 400.0), 200))
            .collect();
        let a = r.step(&present, &poses, 2);
        assert_eq!((a.walked, a.deferred), (2, 3), "{a:?}");
        let b = r.step(&present, &poses, 2);
        assert_eq!((b.walked, b.deferred), (2, 1), "{b:?}");
        let c = r.step(&present, &poses, 2);
        assert_eq!((c.walked, c.deferred), (1, 0), "{c:?}");
        let d = r.step(&present, &poses, 2);
        assert_eq!(d.walked, 0, "{d:?}");
    }

    /// A traversal cut at its bound gives no tiles and says so, and is not
    /// walked again while its pose holds; the present view's pass is
    /// untouched by it.
    #[test]
    fn a_cut_traversal_is_dropped_whole() {
        let mut r = Run::new();
        let present = [view_at(0.0, 400.0)];
        let poses = [pose(view_at(300.0, 50.0), 200)];
        for t in 0..tiles(DEPTH) {
            r.residency.insert(TileId(t));
        }
        r.step(&present, &[], 8);
        let alone = r.present_out.selected.clone();
        let tight = Config {
            max_visits: 3,
            ..Config::default()
        };
        let s = r.passes.walk(
            &r.tree,
            &r.residency,
            &present,
            &r.present_out,
            &poses,
            &tight,
            0,
            &HashSet::new(),
            &HashSet::new(),
            8,
            9,
        );
        assert_eq!(s.truncated, 1, "{s:?}");
        let res: Vec<_> = r.passes.results().collect();
        assert!(res[0].truncated && res[0].tiles.is_empty());
        r.step(&present, &poses, 8);
        assert_eq!(r.present_out.selected, alone, "the present pass is its own");
        let again = r.passes.walk(
            &r.tree,
            &r.residency,
            &present,
            &r.present_out,
            &poses,
            &tight,
            0,
            &HashSet::new(),
            &HashSet::new(),
            8,
            10,
        );
        assert_eq!(again.walked, 0, "{again:?}");
    }
}
