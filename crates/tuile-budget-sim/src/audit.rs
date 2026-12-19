// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a run's quality deficit is made of: each step's deficit attributed
//! to the state of the copy the picture waits for, each eviction checked
//! against the need that follows, each load a view ahead asked for
//! followed to its use or its eviction, and each present tile's wait from
//! the step it is wanted to the step it is drawn.
//!
//! The views ahead are read from the need as the engine has them: a tile
//! the present view does not list, with a use of a predicted pose or of an
//! exact path's ([`UseKind`]). The reachable floor's synthetic pose names
//! no view ahead and is not counted as one.
//!
//! The simulation's, read from the decisions and the budget's view of its
//! resources: nothing in the engine knows of it.

use std::collections::{BTreeMap, BTreeSet};

use tuile_budget::score::{Reason, Side};
use tuile_budget::{
    Budget, Class, Decisions, Need, NeedSet, ResourceId, ResourceState, ResourceView, Role, TileId,
    UseKind,
};

/// How long after an eviction the need asking the tile again makes the
/// eviction a regret, and how long a view ahead counts as having named a
/// tile the present need then asks for, in seconds: the same for every run,
/// with views ahead or without, so that two runs' audits compare.
pub const WINDOW_S: f64 = 2.0;

/// The state of the copy a picture waits for, as the step left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CopyAt {
    /// Wanted and not started, or waiting out a failure.
    Waiting,
    /// Its load in flight.
    Loading,
    /// Decoded in memory, not handed to the consumer.
    Decoded,
    /// Handed to the consumer, not acknowledged.
    Uploading,
    /// Drawable on the GPU.
    OnGpu,
    /// Evicted within the window before the step.
    EvictedBefore,
    /// Not tracked by the budget.
    Untracked,
}

impl CopyAt {
    /// How many states: the length of an array counted by them.
    pub const COUNT: usize = 7;

    /// Every state, in index order.
    pub const ALL: [CopyAt; CopyAt::COUNT] = [
        CopyAt::Waiting,
        CopyAt::Loading,
        CopyAt::Decoded,
        CopyAt::Uploading,
        CopyAt::OnGpu,
        CopyAt::EvictedBefore,
        CopyAt::Untracked,
    ];

    /// Its label in the tables.
    pub const fn label(self) -> &'static str {
        match self {
            CopyAt::Waiting => "waiting",
            CopyAt::Loading => "loading",
            CopyAt::Decoded => "decoded",
            CopyAt::Uploading => "uploading",
            CopyAt::OnGpu => "on-gpu",
            CopyAt::EvictedBefore => "evicted-before",
            CopyAt::Untracked => "untracked",
        }
    }

    /// Its place in [`CopyAt::ALL`].
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The state of a resource the budget reports as `view`, evicted
    /// within the window or not.
    pub fn of(view: Option<ResourceView>, evicted: bool) -> CopyAt {
        if evicted {
            return CopyAt::EvictedBefore;
        }
        match view.map(|v| v.state) {
            None => CopyAt::Untracked,
            Some(ResourceState::Wanted) | Some(ResourceState::Failed { .. }) => CopyAt::Waiting,
            Some(ResourceState::Loading { .. }) => CopyAt::Loading,
            Some(ResourceState::Loaded) => CopyAt::Decoded,
            Some(ResourceState::InTransit) => CopyAt::Uploading,
            Some(ResourceState::Drawable) => CopyAt::OnGpu,
            // A state the budget adds later: counted untracked until the
            // audit learns it.
            Some(_) => CopyAt::Untracked,
        }
    }
}

/// The number of eviction reasons.
pub const REASON_COUNT: usize = 11;

/// Every eviction reason, in the order of [`Audit::evicted`]'s slots.
pub const REASONS: [Reason; REASON_COUNT] = [
    Reason::Preload,
    Reason::Admission,
    Reason::Swap,
    Reason::Sweep,
    Reason::BelowFloorValue,
    Reason::Pressure,
    Reason::Fit,
    Reason::Recycled,
    Reason::Envelope,
    Reason::Shed,
    Reason::Dependent,
];

/// `r`'s place in [`REASONS`].
pub const fn reason_index(r: Reason) -> usize {
    match r {
        Reason::Preload => 0,
        Reason::Admission => 1,
        Reason::Swap => 2,
        Reason::Sweep => 3,
        Reason::BelowFloorValue => 4,
        Reason::Pressure => 5,
        Reason::Fit => 6,
        Reason::Recycled => 7,
        Reason::Envelope => 8,
        Reason::Shed => 9,
        Reason::Dependent => 10,
    }
}

/// What asked for a load started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Asker {
    /// The present view: a tile it draws or a swap waits on.
    Present,
    /// A view ahead only.
    Predicted,
    /// Anything else: ancestors, the reachable floor, the floor.
    Other,
}

impl Asker {
    /// Every asker, in the order of [`Audit::starts`]' slots.
    pub const ALL: [Asker; 3] = [Asker::Present, Asker::Predicted, Asker::Other];

    /// Its label in the tables.
    pub const fn label(self) -> &'static str {
        match self {
            Asker::Present => "present",
            Asker::Predicted => "predicted",
            Asker::Other => "other",
        }
    }
}

/// Where a run's deficit comes from (module documentation).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audit {
    /// The run's own deficit, level·seconds, by kind as the step's
    /// statistics count it: meshes, drapes worn under the level decided,
    /// layers decided short of their need.
    pub by_kind: [f64; 3],
    /// Steps whose picture was relaxed: the level-of-detail scale over
    /// 1000 thousandths (coarser, the memory being short).
    pub relaxed_steps: u64,
    /// The meshes' deficit, level·seconds, by the state of the mesh the
    /// fallback stands in for ([`CopyAt`]'s order).
    pub mesh_by_state: [f64; CopyAt::COUNT],
    /// The drapes' deficit, level·seconds, by the state of the drape asked.
    pub drape_by_state: [f64; CopyAt::COUNT],
    /// The meshes' deficit as this audit counts it, level·seconds: to
    /// compare with `by_kind[0]`.
    pub mesh_counted: f64,
    /// The drapes' deficit as this audit counts it.
    pub drape_counted: f64,
    /// Evictions, by reason ([`REASONS`]' order).
    pub evicted: [u64; REASON_COUNT],
    /// Evictions the present need asked back within the window, not
    /// drawable when it did, by reason.
    pub regret: [u64; REASON_COUNT],
    /// Of the regrets, those whose tile a view ahead named when it went.
    pub regret_predicted: u64,
    /// Of the regrets, those of a step that delivered a predicted load.
    pub regret_with_predicted_delivery: u64,
    /// Starts by what asked them ([`Asker`]'s order).
    pub starts: [u64; 3],
    /// Predicted loads whose tile the present need then asked for.
    pub predicted_used: u64,
    /// Predicted loads evicted before the present need asked for them.
    pub predicted_wasted: u64,
    /// Their bytes.
    pub predicted_wasted_bytes: u64,
    /// Present tiles first asked without a drawable mesh.
    pub cold: u64,
    /// Of them, those a view ahead had named within the window before.
    pub cold_predicted: u64,
    /// Of them, those whose mesh was past waiting (loading, decoded, on its
    /// way or on the GPU) when the present need first asked for it.
    pub cold_in_hand: u64,
    /// The cold tiles' waits, seconds, from first asked to drawn exact.
    pub waits: Vec<f64>,
    /// Of those waits, the part before the mesh's load started.
    pub waits_before_start: Vec<f64>,
    /// The score's probability term P at each preload of a present tile.
    pub p_present: Vec<u32>,
    /// P at each preload of a tile only a view ahead names.
    pub p_predicted: Vec<u32>,
    /// The GPU bytes of the meshes only a view ahead names, at each step,
    /// per mille of the mesh class's target.
    pub predicted_gpu_permille: Vec<u32>,
    /// The deficit this audit counts, levels, of each step.
    pub per_step: Vec<u32>,
    /// The traced steps' lines.
    pub trace: Vec<String>,
}

/// A tile's last eviction.
#[derive(Clone, Copy, Debug)]
struct Eviction {
    step: u64,
    reason: Reason,
    /// A view ahead named the tile when it went.
    predicted: bool,
    /// The step delivered a predicted load.
    with_predicted_delivery: bool,
}

/// A present tile asked without a drawable mesh, followed to its drawing.
#[derive(Clone, Copy, Debug)]
struct Cold {
    first: u64,
    started: Option<u64>,
}

/// What one step's need says, as the audit reads it.
struct StepNeed {
    /// The tiles the present view draws or waits on, and their levels.
    present: BTreeMap<TileId, u32>,
    /// The tiles only a view ahead names.
    predicted: BTreeSet<TileId>,
}

impl StepNeed {
    fn of(need: &NeedSet) -> Self {
        let present: BTreeMap<TileId, u32> = need
            .drawn
            .iter()
            .chain(&need.blockers)
            .map(|(t, n)| (*t, n.level))
            .collect();
        let predicted = need
            .candidates
            .iter()
            .chain(&need.ancestors)
            .filter(|(t, n)| named_ahead(n) && !present.contains_key(t))
            .map(|(t, _)| *t)
            .collect();
        StepNeed { present, predicted }
    }

    fn asker(&self, t: TileId) -> Asker {
        if self.present.contains_key(&t) {
            Asker::Present
        } else if self.predicted.contains(&t) {
            Asker::Predicted
        } else {
            Asker::Other
        }
    }
}

/// Whether a view ahead names the tile `n` is the need of: a use of a
/// predicted pose or of an exact path's.
fn named_ahead(n: &Need) -> bool {
    n.uses.iter().any(|u| match u.kind {
        UseKind::Predicted | UseKind::Exact => true,
        UseKind::Reachable => false,
    })
}

/// The running audit of one run.
#[derive(Default)]
pub struct Auditor {
    /// The audit so far.
    pub out: Audit,
    window: u64,
    secs: f64,
    trace: Option<(u64, u64)>,
    step: u64,
    evicted_at: BTreeMap<TileId, Eviction>,
    /// Tile → the last step a view ahead named it.
    predicted_at: BTreeMap<TileId, u64>,
    /// Predicted loads started and not yet used nor evicted.
    pending: BTreeSet<ResourceId>,
    cold: BTreeMap<TileId, Cold>,
    present_last: BTreeSet<TileId>,
    lines: Vec<String>,
}

impl Auditor {
    /// An audit of a run of `dt_s` steps, tracing the steps in `trace`
    /// (first, past the last).
    pub fn new(dt_s: f64, trace: Option<(u64, u64)>) -> Self {
        Auditor {
            window: (WINDOW_S / dt_s).ceil() as u64,
            secs: dt_s,
            trace,
            ..Auditor::default()
        }
    }

    /// One step: its need, its decisions, the budget after it.
    pub fn step(&mut self, need: &NeedSet, d: &Decisions, b: &Budget) {
        let n = StepNeed::of(need);
        for t in &n.predicted {
            self.predicted_at.insert(*t, self.step);
        }
        self.by_kind(d);
        let levels = self.deficit(&n, d, b);
        self.out.per_step.push(levels);
        self.evictions(&n, d);
        self.regrets(&n, b);
        self.starts(&n, d);
        self.used(&n);
        self.p_terms(&n, d);
        self.cold_tiles(&n, b);
        self.waits(&n, d);
        self.predicted_held(&n, d, b);
        self.trace_step(&n, d, levels);
        self.present_last = n.present.into_keys().collect();
        self.step += 1;
    }

    fn tracing(&self) -> bool {
        self.trace.is_some_and(|(a, z)| (a..z).contains(&self.step))
    }

    fn evicted_recently(&self, t: TileId) -> bool {
        self.evicted_at
            .get(&t)
            .is_some_and(|e| self.step - e.step <= self.window)
    }

    fn by_kind(&mut self, d: &Decisions) {
        let q = &d.stats.deficit;
        let kinds = [
            q.mesh_under_levels,
            q.imagery_under_levels,
            q.imagery_short_levels,
        ];
        for (sum, v) in self.out.by_kind.iter_mut().zip(kinds) {
            *sum += f64::from(v) * self.secs;
        }
        self.out.relaxed_steps += u64::from(d.sse_scale_milli > 1_000);
    }

    /// The deficit, by the state of what the picture waits for: its levels.
    fn deficit(&mut self, n: &StepNeed, d: &Decisions, b: &Budget) -> u32 {
        let mut levels = 0;
        for item in &d.draw.items {
            levels += match item.role {
                Role::Fallback => self.fallback(n, item, b),
                Role::Exact => self.drapes(item, b),
                Role::Held => 0,
            };
        }
        levels
    }

    fn fallback(&mut self, n: &StepNeed, item: &tuile_budget::DrawItem, b: &Budget) -> u32 {
        let at = item.mesh.tile().terrain_coord().0;
        let mut levels = 0;
        for t in &item.serves {
            let want = n.present.get(t).copied().unwrap_or(t.terrain_coord().0);
            let depth = want.saturating_sub(at);
            if depth == 0 {
                continue;
            }
            let k = CopyAt::of(b.resource(ResourceId::Mesh(*t)), self.evicted_recently(*t));
            self.out.mesh_by_state[k.index()] += f64::from(depth) * self.secs;
            self.out.mesh_counted += f64::from(depth) * self.secs;
            levels += depth;
            if self.tracing() {
                let ahead = if n.predicted.contains(t) {
                    " predicted"
                } else {
                    ""
                };
                self.lines.push(format!(
                    "mesh {t:?} L{want} on L{at} (-{depth}) {}{ahead}",
                    k.label()
                ));
            }
        }
        levels
    }

    fn drapes(&mut self, item: &tuile_budget::DrawItem, b: &Budget) -> u32 {
        let t = item.mesh.tile();
        let mut levels = 0;
        for c in item.drapes.iter().filter(|c| c.need > c.level) {
            let depth = c.need - c.level;
            let k = CopyAt::of(b.resource(ResourceId::drape(t, c.layer, c.need)), false);
            self.out.drape_by_state[k.index()] += f64::from(depth) * self.secs;
            self.out.drape_counted += f64::from(depth) * self.secs;
            levels += depth;
            if self.tracing() {
                self.lines.push(format!(
                    "drape {t:?} {:?} L{} worn L{} (-{depth}) {}",
                    c.layer,
                    c.need,
                    c.level,
                    k.label()
                ));
            }
        }
        levels
    }

    fn evictions(&mut self, n: &StepNeed, d: &Decisions) {
        let delivered = d
            .deliver
            .iter()
            .any(|(r, _)| n.predicted.contains(&r.tile()));
        for e in d.scores.iter().filter(|e| e.side == Side::Evict) {
            let t = e.resource.tile();
            self.out.evicted[reason_index(e.reason)] += 1;
            if self.pending.remove(&e.resource) {
                self.out.predicted_wasted += 1;
                self.out.predicted_wasted_bytes += e.terms.bytes;
            }
            let at = Eviction {
                step: self.step,
                reason: e.reason,
                predicted: n.predicted.contains(&t),
                with_predicted_delivery: delivered,
            };
            self.evicted_at.insert(t, at);
            if self.tracing() {
                self.lines
                    .push(format!("evict {:?} ({})", e.resource, e.reason.label()));
            }
        }
    }

    /// The evictions the present need asks back, newly, within the window,
    /// the mesh not drawable when it does.
    fn regrets(&mut self, n: &StepNeed, b: &Budget) {
        for t in n.present.keys() {
            if self.present_last.contains(t) {
                continue;
            }
            let Some(e) = self.evicted_at.get(t).copied() else {
                continue;
            };
            let drawable = b
                .resource(ResourceId::Mesh(*t))
                .is_some_and(|v| v.state == ResourceState::Drawable);
            if self.step - e.step <= self.window && !drawable {
                self.out.regret[reason_index(e.reason)] += 1;
                self.out.regret_predicted += u64::from(e.predicted);
                self.out.regret_with_predicted_delivery += u64::from(e.with_predicted_delivery);
            }
        }
    }

    fn starts(&mut self, n: &StepNeed, d: &Decisions) {
        for st in &d.start {
            let t = st.resource.tile();
            let asker = n.asker(t);
            if asker == Asker::Predicted {
                self.pending.insert(st.resource);
            }
            self.out.starts[asker as usize] += 1;
            if let Some(c) = self.cold.get_mut(&t) {
                if c.started.is_none() && st.resource == ResourceId::Mesh(t) {
                    c.started = Some(self.step);
                }
            }
        }
    }

    /// The predicted loads whose tile the present need now asks for.
    fn used(&mut self, n: &StepNeed) {
        let before = self.pending.len();
        self.pending.retain(|r| !n.present.contains_key(&r.tile()));
        self.out.predicted_used += (before - self.pending.len()) as u64;
    }

    fn p_terms(&mut self, n: &StepNeed, d: &Decisions) {
        for e in d.scores.iter().filter(|e| e.side == Side::Preload) {
            match n.asker(e.resource.tile()) {
                Asker::Present => self.out.p_present.push(e.terms.p),
                Asker::Predicted => self.out.p_predicted.push(e.terms.p),
                Asker::Other => {}
            }
        }
    }

    /// Present tiles newly asked without a drawable mesh.
    fn cold_tiles(&mut self, n: &StepNeed, b: &Budget) {
        let s = self.step;
        for t in n.present.keys() {
            if self.present_last.contains(t) || self.cold.contains_key(t) {
                continue;
            }
            let v = b.resource(ResourceId::Mesh(*t));
            let k = CopyAt::of(v, false);
            if k == CopyAt::OnGpu {
                continue;
            }
            self.out.cold += 1;
            let named = self
                .predicted_at
                .get(t)
                .is_some_and(|p| *p < s && s - p <= self.window);
            self.out.cold_predicted += u64::from(named);
            let in_hand = match k {
                CopyAt::Loading | CopyAt::Decoded | CopyAt::Uploading | CopyAt::OnGpu => true,
                CopyAt::Waiting | CopyAt::EvictedBefore | CopyAt::Untracked => false,
            };
            self.out.cold_in_hand += u64::from(in_hand);
            self.cold.insert(
                *t,
                Cold {
                    first: s,
                    started: None,
                },
            );
        }
    }

    /// The cold tiles drawn exact this step: their waits. Those the present
    /// need let go of before are dropped.
    fn waits(&mut self, n: &StepNeed, d: &Decisions) {
        let drawn: BTreeSet<TileId> = d
            .draw
            .items
            .iter()
            .filter(|i| i.role == Role::Exact)
            .map(|i| i.mesh.tile())
            .collect();
        let (s, dt) = (self.step, self.secs);
        let mut done = Vec::new();
        for (t, c) in &self.cold {
            if drawn.contains(t) {
                self.out.waits.push((s - c.first) as f64 * dt);
                let started = c.started.unwrap_or(c.first);
                self.out
                    .waits_before_start
                    .push((started - c.first) as f64 * dt);
                done.push(*t);
            } else if !n.present.contains_key(t) {
                done.push(*t);
            }
        }
        for t in done {
            self.cold.remove(&t);
        }
    }

    /// What the meshes only a view ahead names hold on the GPU.
    fn predicted_held(&mut self, n: &StepNeed, d: &Decisions, b: &Budget) {
        let target = d.stats.target[Class::TerrainMesh].0.max(1);
        let held: u64 = n
            .predicted
            .iter()
            .filter_map(|t| b.resource(ResourceId::Mesh(*t)))
            .map(|v| v.gpu.0)
            .sum();
        self.out
            .predicted_gpu_permille
            .push(u32::try_from(held * 1_000 / target).unwrap_or(u32::MAX));
    }

    fn trace_step(&mut self, n: &StepNeed, d: &Decisions, levels: u32) {
        let lines = std::mem::take(&mut self.lines);
        if !self.tracing() {
            return;
        }
        let q = &d.stats.deficit;
        self.out.trace.push(format!(
            "step {}: deficit {levels} levels (mesh {} drape {} short {}), {} predicted, starts {}, evicts {}, scale {}‰",
            self.step,
            q.mesh_under_levels,
            q.imagery_under_levels,
            q.imagery_short_levels,
            n.predicted.len(),
            d.start.len(),
            d.evict.len(),
            d.sse_scale_milli,
        ));
        self.out
            .trace
            .extend(lines.into_iter().map(|l| format!("    {l}")));
    }
}

/// The `q` quantile of `v`, NaN when empty.
pub fn quantile<T: Copy + Into<f64>>(v: &[T], q: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut x: Vec<f64> = v.iter().map(|a| (*a).into()).collect();
    x.sort_by(f64::total_cmp);
    x[((x.len() - 1) as f64 * q).round() as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_states_and_the_reasons_are_in_their_index_order() {
        for (i, k) in CopyAt::ALL.iter().enumerate() {
            assert_eq!(k.index(), i);
        }
        for (i, r) in REASONS.iter().enumerate() {
            assert_eq!(reason_index(*r), i);
        }
        for (i, a) in Asker::ALL.iter().enumerate() {
            assert_eq!(*a as usize, i);
        }
    }
}
