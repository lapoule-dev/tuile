// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The observability contract's core (spec §16): one vocabulary for tests
//! and production.
//!
//! - [`BudgetObserver`]: watch-only, called by the host after each `decide`
//!   ([`StepRecord`]) and after each render frame ([`FrameRecord`]); it
//!   takes nothing back. No I/O, no allocation per step beyond bounded
//!   maps, wasm32.
//! - [`BudgetMeter`]: the observer that accumulates every signal of §16.3,
//!   read as a [`BudgetSignals`] snapshot by the sinks — Prometheus, the
//!   MCAP tape, tracing, the control API, the overlay, the web worker's
//!   channel — and by the tests, under the same names (without the
//!   `tuile_budget_` prefix).
//! - [`check`]: the invariants one record allows, so that a device counts
//!   the violations a test asserts on.
//!
//! Counts and digests come from the decisions and are the same on every
//! platform. Wall-clock measures (`decide_seconds`, `frame_upload_seconds`)
//! are named as such and never feed a decision. Labels take their values
//! from closed sets ([`BudgetSignals::series`]).

use std::collections::{BTreeMap, BTreeSet};

use super::config::BudgetConfig;
use super::cost::Cost;
use super::deadline::FrameDeadline;
use super::decisions::{Decisions, Role};
use super::need::NeedSet;
use super::score::DUE_BANDS;
use super::stats::{
    CancelReason, EvictReason, LayerStats, LevelStats, LoadKind, GAP_BUCKETS, LATENCY_BUCKETS,
    LAYERS, LEVELS,
};
use super::tier::{Presence, Source};
use super::types::{
    Bytes, Class, Failure, Generation, LayerId, Micros, PerClass, Policy, Pressure, ResourceId,
    Thermal, TileId,
};
use super::Ledger;

/// What the host handed the budget between two steps, recorded as it calls
/// it. The order does not matter: the budget applies arrivals canonically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BudgetEvent {
    /// `on_loaded`.
    Loaded(ResourceId, Generation, Cost),
    /// `on_failed`.
    Failed(ResourceId, Generation, Failure),
    /// `on_store_miss`.
    StoreMiss(ResourceId, Generation),
    /// `on_drawable`.
    Drawable(ResourceId, Generation, Bytes),
    /// `on_discarded`.
    Discarded(ResourceId, Generation),
    /// `set_pressure`.
    Pressure(Pressure),
    /// `set_thermal`.
    Thermal(Thermal),
    /// `retarget`.
    Retarget(Bytes),
    /// `reserve`: what the executor holds of a class outside any resource
    /// from this step on.
    Reserved(Class, Bytes),
    /// `reserve_frame`: what the consumer's frame holds from this step on.
    FrameReserved(Bytes),
    /// `new_epoch`.
    NewEpoch(Class, Option<LayerId>),
    /// `release_beyond`, and how many GPU copies it dropped.
    ReleaseBeyond(Bytes, u32),
    /// `specify`: the kind and the digest of the specification given (its
    /// whole text travels in the host's record, as its query), and whether
    /// a diagnostic override gave it rather than the host's context.
    Specify(crate::spec::SpecKind, u64, bool),
    /// `measure`: the samples given.
    Measured(crate::inputs::Measured),
    /// A fallback specification put in force: its digest
    /// ([`crate::FallbackSpec::digest`]).
    Fallbacks(u64),
    /// `on_compressed` (CB9).
    Compressed(ResourceId, Generation, Bytes),
    /// The numbers predicting the views ahead changed: their digest
    /// (`tuile_camera::predict::PredictConfig::digest`), as the consumer
    /// sent it with them.
    Predictor(u64),
    /// What the host draws of the optional layers changed
    /// ([`crate::Draws`]).
    Draws(crate::Draws),
}

/// One decision step, as the host saw it.
#[derive(Clone, Copy, Debug)]
pub struct StepRecord<'a> {
    /// The step's ordinal, from 0.
    pub step: u64,
    /// The frame number given to `decide`.
    pub frame: u64,
    /// The step's time.
    pub now: Micros,
    /// Some eye's pose or lens moved since the last step.
    pub views_changed: bool,
    /// How many views the need was built from.
    pub eyes: u8,
    /// The need `decide` read.
    pub need: &'a NeedSet,
    /// The events applied by this step.
    pub events: &'a [BudgetEvent],
    /// The presence answers the step used.
    pub presence: &'a [(ResourceId, Presence)],
    /// The decisions, statistics included.
    pub decisions: &'a Decisions,
    /// The ledger after the step.
    pub ledger: Ledger,
    /// The platform's memory signal.
    pub pressure: Pressure,
    /// The platform's thermal state.
    pub thermal: Thermal,
    /// The wall time around `decide`, measured by the host.
    pub decide_wall: Option<Micros>,
}

/// One eye's picture in a render frame: wanted tiles inside its frustum
/// with no cover, and drawn items without their drapes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EyeCoverage {
    /// Wanted tiles inside the eye's frustum with nothing drawn over them.
    pub lost: u32,
    /// Items the eye drew bare.
    pub bare: u32,
}

/// One render frame, as the executor saw it.
#[derive(Clone, Copy, Debug)]
pub struct FrameRecord<'a> {
    /// The render frame.
    pub frame: u64,
    /// The step whose draw set it drew.
    pub generation: u64,
    /// Its upload deadline.
    pub deadline: FrameDeadline,
    /// What it uploaded, with the actual bytes.
    pub uploaded: &'a [(ResourceId, Bytes)],
    /// Plan items its byte lane deferred: what did not fit its deadline.
    pub deferred: u32,
    /// Plan items its encode lane deferred: what did not fit the encodes'
    /// share, whole swap groups. Counted apart from [`Self::deferred`].
    pub deferred_encode: u32,
    /// Imagery tiles it encoded on the GPU, and the 4×4 blocks they wrote.
    pub encoded_tiles: u32,
    pub encode_blocks: u64,
    /// The encodes' GPU time: measured by the executor (timestamps, or the
    /// blocks times its measured cost of a block). Zero when nothing is
    /// encoded.
    pub encode_gpu: Micros,
    /// The encode lane's share this frame, blocks (`u64::MAX`: no lane),
    /// and its carry after the frame's encodes — negative, the debt.
    pub encode_share: u64,
    pub encode_carry: i64,
    /// The wall time its uploads took.
    pub upload_wall: Micros,
    /// Per eye, at most four.
    pub eyes: &'a [EyeCoverage],
}

/// Watch-only: called by the host, takes nothing back (the pattern of
/// `tuile-film-native`'s `Observer`).
pub trait BudgetObserver {
    /// After each `decide`.
    fn step(&mut self, _s: &StepRecord<'_>) {}
    /// After each render frame.
    fn frame(&mut self, _f: &FrameRecord<'_>) {}
}

impl BudgetObserver for () {}

impl BudgetObserver for Vec<Box<dyn BudgetObserver + Send>> {
    fn step(&mut self, s: &StepRecord<'_>) {
        for o in self.iter_mut() {
            o.step(s);
        }
    }
    fn frame(&mut self, f: &FrameRecord<'_>) {
        for o in self.iter_mut() {
            o.frame(f);
        }
    }
}

/// A histogram of integer values (microseconds, bytes, steps) in
/// power-of-two buckets: bucket `i` counts values in `[2^(i-1), 2^i)`,
/// bucket 0 the zeros. Deterministic: no float decides a bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Histogram {
    /// The counts per bucket.
    pub buckets: [u64; 64],
    /// The sum of the values.
    pub sum: u64,
    /// How many values.
    pub count: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Histogram {
            buckets: [0; 64],
            sum: 0,
            count: 0,
        }
    }
}

impl Histogram {
    /// Records `v`.
    pub fn record(&mut self, v: u64) {
        let i = (64 - v.leading_zeros()) as usize;
        self.buckets[i.min(63)] += 1;
        self.sum = self.sum.saturating_add(v);
        self.count += 1;
    }

    /// The upper bound of the bucket holding the `q`-th quantile
    /// (`q` in thousandths), or 0 when empty.
    pub fn quantile_upper(&self, q_permille: u32) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let rank = (self.count * u64::from(q_permille.min(1_000))).div_ceil(1_000);
        let mut seen = 0;
        for (i, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank.max(1) {
                return if i == 0 { 0 } else { (1u64 << i.min(63)) - 1 };
            }
        }
        u64::MAX
    }
}

/// The invariants one record allows, as `check` counts them, indexed by
/// invariant: `[0]` is I1, `[17]` I18, then the sea's, `[18]` I-S1 to
/// `[21]` I-S4 ([`IS1`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Violations {
    /// Counts per invariant.
    pub counts: [u64; 22],
}

/// The place of I-S1 among the invariants (`Violations::of(IS1)`), I-S2
/// to I-S4 after it: the procedural sea's
/// (`docs/explorations/budget-extensible-resource-classes.md`, the design
/// of lapoule-dev/tuile#419).
pub const IS1: usize = 19;

impl Violations {
    /// The violations of `In` (1-based).
    pub fn of(&self, invariant: usize) -> u64 {
        self.counts
            .get(invariant.wrapping_sub(1))
            .copied()
            .unwrap_or(0)
    }

    fn add(&mut self, invariant: usize) {
        if let Some(c) = self.counts.get_mut(invariant - 1) {
            *c += 1;
        }
    }

    /// No violation at all.
    pub fn none(&self) -> bool {
        self.counts.iter().all(|c| *c == 0)
    }
}

/// The checks one record and the configuration allow (spec §16.2): I1 (lost
/// and bare once the floor is in, bare from the first step), I2 (unprotected
/// bytes over the target, a class over its hard limit), I7 (the heap over
/// its cap, duplicates in flight), I11 (an evicted resource drawn or worn,
/// or a floor resource evicted), I13 (an eviction or an inexact item in a
/// ready Batch frame). What needs the world — each eye's frustum, the
/// network's truth for I5 and I14 — stays in the simulation and the
/// headless harness.
pub fn check(s: &StepRecord<'_>, cfg: &BudgetConfig, out: &mut Violations) {
    let d = s.decisions;
    let st = &d.stats;
    if st.bare > 0 || (st.floor_in && st.lost > 0) {
        out.add(1);
    }
    for c in Class::ALL {
        if st.gpu[c].minus(st.protected[c]) > st.target[c] || st.gpu[c] > st.hard_limit[c] {
            out.add(2);
            break;
        }
    }
    if st.heap_len > cfg.request_heap || st.duplicates_in_flight > 0 {
        out.add(7);
    }
    // What I11 compares evictions with, built only when something is
    // evicted: a still step evicts nothing and allocates nothing here.
    if !d.evict.is_empty() {
        let worn: BTreeSet<ResourceId> = d
            .draw
            .items
            .iter()
            .flat_map(|i| std::iter::once(i.mesh).chain(i.drapes.iter().map(|x| x.resource)))
            .collect();
        let floor_tiles: BTreeSet<TileId> = s
            .need
            .entries()
            .filter(|(_, _, n)| {
                n.class.is_ground() && cfg.pinned_level.is_some_and(|p| n.level <= p)
            })
            .map(|(_, t, _)| t)
            .collect();
        for e in &d.evict {
            if worn.contains(e) || floor_tiles.contains(&e.tile()) {
                out.add(11);
                break;
            }
        }
    }
    if cfg.policy == Policy::Batch && d.frame_ready {
        let exact =
            s.need.drawn.iter().all(|(t, _)| {
                d.draw.get(ResourceId::Mesh(*t)).map(|i| i.role) == Some(Role::Exact)
            });
        if !d.evict.is_empty() || !exact || !s.need.blockers.is_empty() {
            out.add(13);
        }
    }
    check_seas(s, out);
}

/// The sea's invariants a record allows: I-S1, no sea worn with a drape
/// the step evicts; I-S2, none started or worn under a memory signal or on
/// a hot device, and none started when no tile has water; I-S3, a step that delivers
/// seas alone makes no room of anything else; I-S4, the level of detail
/// relaxed with every class the scene needs within its target and
/// overflow and under its hard limit, while an optional one is over them
/// (what only an optional class could have raised it for).
fn check_seas(s: &StepRecord<'_>, out: &mut Violations) {
    let d = s.decisions;
    let st = &d.stats;
    let is_sea = |r: &ResourceId| matches!(r, ResourceId::Sea { .. });
    let seas_worn = || {
        d.draw
            .items
            .iter()
            .flat_map(|i| i.drapes.iter().filter_map(|c| c.worn_sea()))
            .chain(d.draw.under.iter().filter_map(|u| u.worn_sea()))
    };
    if !d.evict.is_empty()
        && seas_worn().any(|sea| sea.sea_drape().is_some_and(|dr| d.evict.contains(&dr)))
    {
        out.add(IS1);
    }
    let strained = s.pressure != Pressure::Normal || s.thermal >= Thermal::Serious;
    let water = s.need.entries().any(|(_, _, n)| n.water.is_some());
    let started = d.start.iter().any(|x| is_sea(&x.resource));
    if (started && (strained || !water)) || (strained && seas_worn().next().is_some()) {
        out.add(IS1 + 1);
    }
    let seas_only = !d.deliver.is_empty() && d.deliver.iter().all(|(r, _)| is_sea(r));
    if seas_only
        && d.scores.iter().any(|e| {
            e.side == crate::score::Side::Evict
                && e.reason == crate::score::Reason::Admission
                && !e.class.is_optional()
        })
    {
        out.add(IS1 + 2);
    }
    let fits = |c: Class| {
        st.protected[c] <= st.target[c].plus(st.overflow[c]) && st.gpu[c] < st.hard_limit[c]
    };
    let needed_fit = Class::ALL
        .iter()
        .filter(|c| !c.is_optional())
        .all(|c| fits(*c));
    let optional_over = Class::ALL
        .iter()
        .filter(|c| c.is_optional())
        .any(|c| !fits(*c));
    if st.sse_scale_milli > 1_000 && s.thermal < Thermal::Serious && needed_fit && optional_over {
        out.add(IS1 + 3);
    }
}

/// Every signal of spec §16.3, by its name without the `tuile_budget_`
/// prefix. Gauges are the last step's or frame's; `_total`s count from the
/// meter's start; peaks hold since the last [`BudgetMeter::publish`].
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct BudgetSignals {
    /// `bytes{class,state}`, by [`CopyState`] per class.
    pub bytes: PerClass<[u64; CopyState::COUNT]>,
    /// `bytes_by_level{class,state,level}`: `bytes` split by the level the
    /// budget files each resource at, by [`CopyState`] per level.
    pub bytes_by_level: PerClass<[[u64; CopyState::COUNT]; LEVELS]>,
    /// The levels of each class that have held bytes since the meter's
    /// start, one bit each: only these are exposed, and once exposed a level
    /// stays so (a gauge left behind would keep its last value).
    pub bytes_levels: PerClass<u32>,
    /// `evictions_by_level_total{class,level}`: the evictions of
    /// `evictions_total`'s sweep, pressure and admission, by the evicted
    /// resource's level. Exposed from a level's first.
    pub evictions_by_level_total: PerClass<[u64; LEVELS]>,
    /// The last step per level ([`LevelStats`]): the gauges
    /// `copies_by_level{class,tier,level}` (gpu, decoded),
    /// `decoded_bytes_by_level{class,level}`,
    /// `tiles_by_level{class,state,level}` (drawn, selected, under_need) and
    /// `loads_by_level{class,state,kind,level}` (in_flight, queued × need,
    /// prefetch), each exposed from the level's first non-zero value, as
    /// `bytes_by_level` is.
    pub levels: LevelStats,
    /// The levels of each class [`Self::levels`] has named since the
    /// meter's start, one bit each.
    pub levels_seen: PerClass<u32>,
    /// The reasons ([`crate::blocked::Blocked`]) each level of each class
    /// has had a tile under its need for since the meter's start, one bit
    /// each: the gauges `blocked_tiles{class,level,reason}` (from
    /// `levels.blocked`) and `blocked_oldest_seconds{class,reason}` (the
    /// oldest of the class's levels, from `levels.blocked_oldest_ms`) are
    /// exposed from a reason's first tile, and stay so.
    pub blocked_seen: PerClass<[u16; LEVELS]>,
    /// `level_events_total{class,kind,level}`, the sums of
    /// [`Self::levels`]' counters, by [`LevelEvent`].
    pub level_events_total: PerClass<[[u64; LevelEvent::COUNT]; LEVELS]>,
    /// The last step's drapes per imagery layer ([`LayerStats`]), by the
    /// layer's index and never its name: `drapes_by_layer{layer,state}`
    /// (gpu, drawn, in_flight) and `drape_bytes_by_layer{layer}`, exposed
    /// from the layer's first.
    pub layers: LayerStats,
    /// The layers named since the meter's start, one bit each.
    pub layers_seen: u32,
    /// The floor's last level (`BudgetConfig::pinned_level`): the levels
    /// up to it are protected ground.
    pub floor_level: Option<u32>,
    /// `layer_loads_total{layer,kind}`, by [`LayerLoad`]: requests by
    /// source, RAM hits, completions, failures.
    pub layer_loads_total: [[u64; LayerLoad::COUNT]; LAYERS],
    /// `decoded_bytes`.
    pub decoded_bytes: u64,
    /// `protected_bytes{class}`.
    pub protected_bytes: PerClass<u64>,
    /// `target_bytes{class}`, effective.
    pub target_bytes: PerClass<u64>,
    /// `overflow_bytes{class}`, effective.
    pub overflow_bytes: PerClass<u64>,
    /// `hard_limit_bytes{class}`, effective.
    pub hard_limit_bytes: PerClass<u64>,
    /// `reserved_bytes{class}`: held by the executor outside any resource
    /// (the encoder's scratch), off the class's limits.
    pub reserved_bytes: PerClass<u64>,
    /// `decoded_reserved_bytes`: off the decoded tier's target.
    pub decoded_reserved_bytes: u64,
    /// `frame_reserved_bytes`: the consumer's frame (the local tone's
    /// scene and grid), off the pool's limits.
    pub frame_reserved_bytes: u64,
    /// `over_target_seconds_total{class}`, in microseconds.
    pub over_target_micros_total: PerClass<u64>,
    /// `lost_tiles`: wanted tiles with no cover, once the floor is in.
    pub lost_tiles: u32,
    /// `lost_tile_steps_total`.
    pub lost_tile_steps_total: u64,
    /// `bare_items`.
    pub bare_items: u32,
    /// `bare_item_steps_total`.
    pub bare_item_steps_total: u64,
    /// `drawn_tiles{role}`, by [`Role`].
    pub drawn_tiles: [u32; Role::COUNT],
    /// `eye_lost_tiles{eye}`.
    pub eye_lost_tiles: [u32; 4],
    /// `eye_bare_items{eye}`.
    pub eye_bare_items: [u32; 4],
    /// `floor_in`.
    pub floor_in: bool,
    /// `floor_seconds`, in microseconds from the first step.
    pub floor_micros: Option<u64>,
    /// `fallback_depth_max`, since the last publish.
    pub fallback_depth_max: u32,
    /// `underdraped_tiles`.
    pub underdraped_tiles: u32,
    /// `imagery_over_terrain{gap}`, gap −8 to 8.
    pub imagery_over_terrain: [u32; GAP_BUCKETS],
    /// `converged`.
    pub converged: bool,
    /// `converged_seconds`: from the views going still to convergence, µs.
    pub converged_micros: Histogram,
    /// `unconverged_seconds`: still and not converged, for how long, µs.
    pub unconverged_micros: u64,
    /// `converge_bound_seconds`: the profile's T_conv, µs (host-set).
    pub converge_bound_micros: u64,
    /// `flaps_total{kind}`, by [`Flap`].
    pub flaps_total: [u64; Flap::COUNT],
    /// `sse_scale`, thousandths.
    pub sse_scale_milli: u32,
    /// `pressure_level`, 0–3.
    pub pressure_level: u8,
    /// `thermal_level`, 0–3.
    pub thermal_level: u8,
    /// `starts_total{class,source}`, by [`Source`].
    pub starts_total: PerClass<[u64; Source::COUNT]>,
    /// `wasted_starts_total{class}`.
    pub wasted_starts_total: PerClass<u64>,
    /// `local_waits_total`.
    pub local_waits_total: u64,
    /// `cancels_total{reason}`, by [`CancelReason`].
    pub cancels_total: [u64; CancelReason::COUNT],
    /// `completions_total`.
    pub completions_total: u64,
    /// `failures_total{class,kind}`, by [`Failure`].
    pub failures_total: PerClass<[u64; Failure::COUNT]>,
    /// `stale_results_total`.
    pub stale_results_total: u64,
    /// `load_seconds`: load latency, milliseconds, the budget's buckets.
    pub load_millis: [u64; LATENCY_BUCKETS],
    /// `in_flight{class,source="network"}`.
    pub in_flight: PerClass<u32>,
    /// `in_flight{source="local"}`, all classes.
    pub local_reads: u32,
    /// `request_heap_entries`.
    pub request_heap_entries: u32,
    /// `tracked_resources`.
    pub tracked_resources: u32,
    /// `duplicates_in_flight`.
    pub duplicates_in_flight: u32,
    /// `decide_seconds`, wall clock, µs.
    pub decide_micros: Histogram,
    /// `decide_peak_seconds`, since the last publish, µs.
    pub decide_peak_micros: u64,
    /// `decide_share_seconds`: the profile's share of a frame, µs (host-set).
    pub decide_share_micros: u64,
    /// `decide_work`.
    pub decide_work: u32,
    /// `decide_work_total`.
    pub decide_work_total: u64,
    /// `evictions_total{class,reason}`, by [`Evicted`].
    pub evictions_total: PerClass<[u64; Evicted::COUNT]>,
    /// `releases_total{class}`.
    pub releases_total: PerClass<u64>,
    /// `thrash_total`.
    pub thrash_total: u64,
    /// `rereads_total`.
    pub rereads_total: u64,
    /// `network_bytes_avoided_total`.
    pub network_bytes_avoided_total: u64,
    /// `store_misses_total`.
    pub store_misses_total: u64,
    /// `upload_plan_bytes`.
    pub upload_plan_bytes: u64,
    /// `uploads_total{class}`.
    pub uploads_total: PerClass<u64>,
    /// `upload_bytes_total{class}`.
    pub upload_bytes_total: PerClass<u64>,
    /// `frame_upload_bytes`.
    pub frame_upload_bytes: Histogram,
    /// `frame_deadline_bytes`.
    pub frame_deadline_bytes: u64,
    /// `deadline_deferrals_total`: the byte lane's deferrals.
    pub deadline_deferrals_total: u64,
    /// `upload_deferred_total{lane}`: plan items a frame deferred, by
    /// [`UploadLane`].
    pub upload_deferred_total: [u64; UploadLane::COUNT],
    /// `encoded_tiles_total`: imagery tiles the executor encoded.
    pub encoded_tiles_total: u64,
    /// `encode_blocks_total`: the 4×4 blocks those encodes wrote.
    pub encode_blocks_total: u64,
    /// `frame_encode_seconds`: a frame's encodes' GPU time, µs, for the
    /// frames that encoded something.
    pub frame_encode_micros: Histogram,
    /// The last frame's encodes: `frame_encoded_tiles`,
    /// `frame_encode_blocks`, `frame_encode_gpu_seconds` (µs).
    pub frame_encoded_tiles: u32,
    pub frame_encode_blocks: u64,
    pub frame_encode_gpu_micros: u64,
    /// The last frame's deferrals by lane: `frame_deferred{lane}`.
    pub frame_deferred: [u32; UploadLane::COUNT],
    /// The encode lane: `encode_share_blocks` (`u64::MAX` without a
    /// lane) and `encode_carry_blocks` (negative: in debt) after the last
    /// frame.
    pub encode_share_blocks: u64,
    pub encode_carry_blocks: i64,
    /// `transient_bytes{class}`: of the bytes in transit, what encodes on
    /// the GPU hold beside the blocks until they have run.
    pub transient_bytes: PerClass<u64>,
    /// `transfer_bytes{class}`: what the copies in transit cross in.
    pub transfer_bytes: PerClass<u64>,
    /// `frame_upload_seconds`, wall clock, µs.
    pub frame_upload_micros: Histogram,
    /// `estimate_drift_exceeded_total{class}`.
    pub estimate_drift_exceeded_total: PerClass<u64>,
    /// `encode_fallbacks_total{class}`: acknowledgements of an encode that
    /// fell back to the form it crossed in.
    pub encode_fallbacks_total: PerClass<u64>,
    /// `swaps_total{kind}`, by [`SwapKind`].
    pub swaps_total: [u64; SwapKind::COUNT],
    /// `swap_gaps_total`: ground covered at the last step, uncovered now.
    pub swap_gaps_total: u64,
    /// `batch_steps_per_frame`.
    pub batch_steps_per_frame: Histogram,
    /// `batch_fatal_total`.
    pub batch_fatal_total: u64,
    /// `invariant_violations_total{invariant}`, I1 to I18.
    pub invariant_violations_total: [u64; 22],
    /// The score (`docs/explorations/budget-preload-by-expected-value.md`
    /// §2.3): `param{name}`, the parameters in force.
    pub score_params: crate::score::ScoreParams,
    /// `preload_by_level_due{level,due}`: preloads in flight
    /// after the last step.
    pub preload_by_level_due: [[u32; DUE_BANDS]; LEVELS],
    /// `evictions_by_level_due{level,due}`: the last step's GPU
    /// evictions.
    pub evictions_by_level_due: [[u32; DUE_BANDS]; LEVELS],
    /// `released_by_level_due{level,due,reason}`: the last
    /// step's releases, GPU and decoded, by reason.
    pub released_by_level_due: [[[u32; DUE_BANDS]; LEVELS]; 3],
    /// `released_total{reason}`.
    pub released_total: [u64; 3],
    /// `score_decisions_total{level,due,side}` and
    /// `score_sum_total{level,due,side,term}`: every preload started
    /// and copy evicted since the meter's start, with its terms (sides
    /// preload and evict).
    pub score_total: crate::score::ScoreBoard,
    /// `score_min{…}` and `score_max{…}`: the same since the last publish.
    pub score_recent: crate::score::ScoreBoard,
    /// The present need's waits since the meter's start, first loads and
    /// reloads after an eviction (`crate::waits`): `waits_total{kind,
    /// class,level}`, `wait_p50_ms{kind}`, `wait_p95_ms{kind}` (from the
    /// durations' histogram by kind) and `reloads_total{reason}`.
    pub waits: crate::waits::WaitTotals,
    /// The waits ended since the last publish, by kind, and the time they
    /// span, µs: a rate per second.
    pub waits_recent: [u64; 3],
    pub waits_recent_micros: u64,
    /// Where a load's time goes and how fast the need arrives
    /// (`crate::timings`): `load_queue_ms`, `load_service_ms`,
    /// `load_upload_ms`, `load_arrivals_total`, `load_aborted_total`,
    /// `need_arrivals_peak_per_s`, `need_in_system_peak`. Boxed: it is large.
    pub timings: Box<crate::timings::TimingTotals>,
    /// `exchange_threshold`: λ, the score at the memory boundary since
    /// the last publish — the highest score released to make room or keep
    /// the target (sweep, pressure, admission, swap): what is held under it
    /// would be released, a candidate over it loaded. `None` without
    /// pressure.
    pub score_lambda: Option<u64>,
    /// The decisions since the last publish, each with its terms, at most
    /// [`SCORE_EVENTS_KEPT`]: the log records' source.
    pub score_events: Vec<crate::score::ScoreEvent>,
    /// `score_events_dropped_total`: decisions not kept in `score_events`.
    pub score_events_dropped_total: u64,
    /// The GPU-held set by score as the host last reported it
    /// ([`BudgetMeter::set_held`]): `score_held_*{level,due,term}`.
    pub score_held: Option<crate::score::HeldReport>,
    /// `rejected_inputs_total`.
    pub rejected_inputs_total: u64,
    /// `under_need_tiles{kind}`, by [`DeficitKind`]: drawn tiles under the
    /// level the step needs (the quality deficit, `BudgetStats::deficit`).
    pub under_need_tiles: [u32; DeficitKind::COUNT],
    /// `over_need_tiles{kind}`.
    pub over_need_tiles: [u32; DeficitKind::COUNT],
    /// `deficit_levels{kind}`: the levels under need, summed.
    pub deficit_levels: [u32; DeficitKind::COUNT],
    /// `deficit_level_seconds_total{kind}`: the deficit integrated over
    /// time, level·µs — the objective's integral.
    pub deficit_level_micros_total: [u64; DeficitKind::COUNT],
    /// `under_need_still_seconds`: the views still and some tile under its
    /// need, for how long, µs (0 once none is).
    pub under_need_still_micros: u64,
    /// `spec_info{spec,source}`: the specification in force (1 for it, 0
    /// for the others), and whether a diagnostic override set it
    /// (`source` = `override`) rather than the host's context.
    pub spec: crate::spec::SpecKind,
    pub spec_overridden: bool,
    /// `spec_changes_total`: re-specifications recorded.
    pub spec_changes_total: u64,
    /// What the session's local store holds, by class, layer and level —
    /// the disk tier of `tuile_tier_*` ([`crate::tiers`]). Filled by the
    /// session from its loader when it publishes; the meter leaves it
    /// empty.
    pub disk: crate::tiers::DiskTiers,
}

/// The decisions [`BudgetSignals::score_events`] keeps between two
/// publishes: the log records' rate limit.
pub const SCORE_EVENTS_KEPT: usize = 512;

pub mod labels;

use labels::{
    CopyState, CopyTier, DeficitKind, Evicted, Flap, LayerLoad, LevelEvent, LevelState, SpecSource,
    SwapKind, UploadLane,
};

/// Microseconds, in seconds.
fn secs(us: u64) -> f64 {
    us as f64 / 1e6
}

/// One series of `name` per class.
fn per(out: &mut Vec<Series>, name: &'static str, p: &PerClass<u64>) {
    for (c, v) in p.iter() {
        out.push((name, vec![("class", labels::class(c))], v as f64));
    }
}

/// One exposed series: a name, its labels, its value.
pub type Series = (&'static str, Vec<(&'static str, &'static str)>, f64);

impl BudgetSignals {
    /// The render frames' signals of `frames` — a meter the executor fed
    /// ([`BudgetObserver::frame`]) — over this one's: for a host whose
    /// budget runs in one place and whose frames in another (a web page's
    /// pump, a worker's budget), so that the signals it publishes say what
    /// both did. The steps' signals stay this one's.
    pub fn take_frames_from(&mut self, frames: &BudgetSignals) {
        self.uploads_total = frames.uploads_total;
        self.upload_bytes_total = frames.upload_bytes_total;
        self.frame_upload_bytes = frames.frame_upload_bytes.clone();
        self.frame_deadline_bytes = frames.frame_deadline_bytes;
        self.deadline_deferrals_total = frames.deadline_deferrals_total;
        self.upload_deferred_total = frames.upload_deferred_total;
        self.encoded_tiles_total = frames.encoded_tiles_total;
        self.encode_blocks_total = frames.encode_blocks_total;
        self.frame_encode_micros = frames.frame_encode_micros.clone();
        self.frame_encoded_tiles = frames.frame_encoded_tiles;
        self.frame_encode_blocks = frames.frame_encode_blocks;
        self.frame_encode_gpu_micros = frames.frame_encode_gpu_micros;
        self.frame_deferred = frames.frame_deferred;
        self.encode_share_blocks = frames.encode_share_blocks;
        self.encode_carry_blocks = frames.encode_carry_blocks;
        self.frame_upload_micros = frames.frame_upload_micros.clone();
        self.eye_lost_tiles = frames.eye_lost_tiles;
        self.eye_bare_items = frames.eye_bare_items;
        let both = SwapKind::MeshDrape.index();
        self.swaps_total[both] = frames.swaps_total[both];
    }

    /// Every series, as a sink exposes it: names without the prefix, labels
    /// from the closed sets of [`labels`], values in the spec's units
    /// (bytes, seconds, counts). Histograms expose their count and sum.
    pub fn series(&self) -> Vec<Series> {
        let mut out: Vec<Series> = Vec::new();
        self.bytes_series(&mut out);
        self.blocked_series(&mut out);
        self.level_series(&mut out);
        self.layer_series(&mut out);
        self.limit_series(&mut out);
        self.coverage_series(&mut out);
        self.convergence_series(&mut out);
        self.condition_series(&mut out);
        self.load_series(&mut out);
        self.work_series(&mut out);
        self.eviction_series(&mut out);
        self.upload_series(&mut out);
        self.swap_series(&mut out);
        self.fault_series(&mut out);
        self.score_series(&mut out);
        self.timing_series(&mut out);
        out
    }

    /// The GPU bytes held, by class, state and level, and the evictions by
    /// level.
    fn bytes_series(&self, out: &mut Vec<Series>) {
        for (c, v) in self.bytes.iter() {
            for s in CopyState::ALL {
                out.push((
                    "bytes",
                    vec![("class", labels::class(c)), ("state", s.label())],
                    v[s.index()] as f64,
                ));
            }
        }
        for (c, levels) in self.bytes_by_level.iter() {
            let seen = self.bytes_levels[c];
            for (l, v) in levels.iter().enumerate() {
                if seen & (1 << l) == 0 {
                    continue;
                }
                for s in CopyState::ALL {
                    out.push((
                        "bytes_by_level",
                        vec![
                            ("class", labels::class(c)),
                            ("state", s.label()),
                            ("level", labels::LEVEL[l]),
                        ],
                        v[s.index()] as f64,
                    ));
                }
            }
        }
        for (c, levels) in self.evictions_by_level_total.iter() {
            for (l, v) in levels.iter().enumerate().filter(|(_, v)| **v > 0) {
                out.push((
                    "evictions_by_level_total",
                    vec![("class", labels::class(c)), ("level", labels::LEVEL[l])],
                    *v as f64,
                ));
            }
        }
    }

    /// Why the tiles under their need wait (`crate::blocked`), by class
    /// and level.
    fn blocked_series(&self, out: &mut Vec<Series>) {
        let v = &self.levels;
        // Why the tiles under their need wait (`crate::blocked`).
        for c in Class::ALL {
            let mut oldest = [None::<u32>; crate::blocked::BLOCKED];
            for (l, seen) in self.blocked_seen[c].iter().enumerate() {
                for (k, reason) in labels::BLOCKED.iter().enumerate() {
                    if seen & (1 << k) == 0 {
                        continue;
                    }
                    out.push((
                        "blocked_tiles",
                        vec![
                            ("class", labels::class(c)),
                            ("level", labels::LEVEL[l]),
                            ("reason", reason),
                        ],
                        f64::from(v.blocked[c][l][k]),
                    ));
                    let ms = v.blocked_oldest_ms[c][l][k];
                    oldest[k] = Some(oldest[k].unwrap_or(0).max(ms));
                }
            }
            for (k, ms) in oldest.iter().enumerate() {
                if let Some(ms) = ms {
                    out.push((
                        "blocked_oldest_seconds",
                        vec![("class", labels::class(c)), ("reason", labels::BLOCKED[k])],
                        f64::from(*ms) / 1_000.0,
                    ));
                }
            }
        }
    }

    /// The copies, the tiles, the loads and their events, by class and
    /// level.
    fn level_series(&self, out: &mut Vec<Series>) {
        let v = &self.levels;
        for c in Class::ALL {
            let seen = self.levels_seen[c];
            for l in (0..LEVELS).filter(|l| seen & (1 << l) != 0) {
                let at = |more: Vec<(&'static str, &'static str)>| {
                    let mut k = vec![("class", labels::class(c)), ("level", labels::LEVEL[l])];
                    k.extend(more);
                    k
                };
                for (tier, n) in [
                    (CopyTier::Gpu, v.gpu_tiles[c][l]),
                    (CopyTier::Decoded, v.decoded_tiles[c][l]),
                ] {
                    out.push((
                        "copies_by_level",
                        at(vec![("tier", tier.label())]),
                        f64::from(n),
                    ));
                }
                out.push((
                    "decoded_bytes_by_level",
                    at(vec![]),
                    v.decoded[c][l].0 as f64,
                ));
                for (state, n) in [
                    (LevelState::Drawn, v.drawn[c][l]),
                    (LevelState::Selected, v.selected[c][l]),
                    (LevelState::UnderNeed, v.under_need[c][l]),
                ] {
                    out.push((
                        "tiles_by_level",
                        at(vec![("state", state.label())]),
                        f64::from(n),
                    ));
                }
                for (state, n) in [
                    (LevelState::InFlight, v.in_flight[c][l]),
                    (LevelState::Queued, v.queued[c][l]),
                ] {
                    for kind in LoadKind::ALL {
                        out.push((
                            "loads_by_level",
                            at(vec![("state", state.label()), ("kind", kind.label())]),
                            f64::from(n[kind.index()]),
                        ));
                    }
                }
            }
            for (l, e) in self.level_events_total[c].iter().enumerate() {
                for kind in LevelEvent::ALL.into_iter().filter(|k| e[k.index()] > 0) {
                    out.push((
                        "level_events_total",
                        vec![
                            ("class", labels::class(c)),
                            ("kind", kind.label()),
                            ("level", labels::LEVEL[l]),
                        ],
                        e[kind.index()] as f64,
                    ));
                }
            }
        }
    }

    /// The imagery layers' drapes and loads.
    fn layer_series(&self, out: &mut Vec<Series>) {
        let y = &self.layers;
        for i in (0..LAYERS).filter(|i| self.layers_seen & (1 << i) != 0) {
            let layer = labels::LAYER[i];
            for (state, n) in [
                (LevelState::Gpu, y.gpu_tiles[i]),
                (LevelState::Drawn, y.drawn[i]),
                (LevelState::InFlight, y.in_flight[i]),
            ] {
                out.push((
                    "drapes_by_layer",
                    vec![("layer", layer), ("state", state.label())],
                    f64::from(n),
                ));
            }
            out.push((
                "drape_bytes_by_layer",
                vec![("layer", layer)],
                y.gpu_bytes[i].0 as f64,
            ));
            for kind in LayerLoad::ALL {
                out.push((
                    "layer_loads_total",
                    vec![("layer", layer), ("kind", kind.label())],
                    self.layer_loads_total[i][kind.index()] as f64,
                ));
            }
        }
    }

    /// The decoded bytes, and the GPU bytes against their limits.
    fn limit_series(&self, out: &mut Vec<Series>) {
        out.push(("decoded_bytes", vec![], self.decoded_bytes as f64));
        per(out, "protected_bytes", &self.protected_bytes);
        per(out, "target_bytes", &self.target_bytes);
        per(out, "overflow_bytes", &self.overflow_bytes);
        per(out, "hard_limit_bytes", &self.hard_limit_bytes);
        for (c, v) in self.over_target_micros_total.iter() {
            out.push((
                "over_target_seconds_total",
                vec![("class", labels::class(c))],
                secs(v),
            ));
        }
    }

    /// What covers the view: the tiles lost or drawn bare, the floor, the
    /// roles drawn, each eye and the gaps to the need.
    fn coverage_series(&self, out: &mut Vec<Series>) {
        let plain: [(&'static str, f64); 9] = [
            ("lost_tiles", f64::from(self.lost_tiles)),
            ("lost_tile_steps_total", self.lost_tile_steps_total as f64),
            ("bare_items", f64::from(self.bare_items)),
            ("bare_item_steps_total", self.bare_item_steps_total as f64),
            ("floor_in", f64::from(u8::from(self.floor_in))),
            ("fallback_depth_max", f64::from(self.fallback_depth_max)),
            ("underdraped_tiles", f64::from(self.underdraped_tiles)),
            ("converged", f64::from(u8::from(self.converged))),
            ("unconverged_seconds", secs(self.unconverged_micros)),
        ];
        for (n, v) in plain {
            out.push((n, vec![], v));
        }
        if let Some(f) = self.floor_micros {
            out.push(("floor_seconds", vec![], secs(f)));
        }
        for r in Role::ALL {
            out.push((
                "drawn_tiles",
                vec![("role", r.label())],
                f64::from(self.drawn_tiles[r.index()]),
            ));
        }
        for (i, e) in labels::EYE.iter().enumerate() {
            out.push((
                "eye_lost_tiles",
                vec![("eye", e)],
                f64::from(self.eye_lost_tiles[i]),
            ));
            out.push((
                "eye_bare_items",
                vec![("eye", e)],
                f64::from(self.eye_bare_items[i]),
            ));
        }
        for (i, g) in labels::GAP.iter().enumerate() {
            out.push((
                "imagery_over_terrain",
                vec![("gap", g)],
                f64::from(self.imagery_over_terrain[i]),
            ));
        }
    }

    /// How long the view takes to converge, and how far under its need
    /// it is drawn meanwhile.
    fn convergence_series(&self, out: &mut Vec<Series>) {
        out.push((
            "converged_seconds_count",
            vec![],
            self.converged_micros.count as f64,
        ));
        out.push((
            "converged_seconds_sum",
            vec![],
            secs(self.converged_micros.sum),
        ));
        out.push((
            "converge_bound_seconds",
            vec![],
            secs(self.converge_bound_micros),
        ));
        for k in DeficitKind::ALL {
            let i = k.index();
            let kind = || vec![("kind", k.label())];
            out.push((
                "under_need_tiles",
                kind(),
                f64::from(self.under_need_tiles[i]),
            ));
            out.push((
                "over_need_tiles",
                kind(),
                f64::from(self.over_need_tiles[i]),
            ));
            out.push(("deficit_levels", kind(), f64::from(self.deficit_levels[i])));
            out.push((
                "deficit_level_seconds_total",
                kind(),
                secs(self.deficit_level_micros_total[i]),
            ));
        }
        out.push((
            "under_need_still_seconds",
            vec![],
            secs(self.under_need_still_micros),
        ));
    }

    /// The conditions the step ran under: the specification, the detail
    /// scale, the pressure and the thermal state — and the flaps.
    fn condition_series(&self, out: &mut Vec<Series>) {
        let source = if self.spec_overridden {
            SpecSource::Override
        } else {
            SpecSource::Context
        }
        .label();
        for k in crate::spec::SpecKind::ALL {
            out.push((
                "spec_info",
                vec![("spec", k.label()), ("source", source)],
                f64::from(u8::from(k == self.spec)),
            ));
        }
        out.push(("spec_changes_total", vec![], self.spec_changes_total as f64));
        for k in Flap::ALL {
            out.push((
                "flaps_total",
                vec![("kind", k.label())],
                self.flaps_total[k.index()] as f64,
            ));
        }
        out.push((
            "sse_scale",
            vec![],
            f64::from(self.sse_scale_milli) / 1000.0,
        ));
        out.push(("pressure_level", vec![], f64::from(self.pressure_level)));
        out.push(("thermal_level", vec![], f64::from(self.thermal_level)));
    }

    /// The loads: started, cancelled, completed, failed, in flight.
    fn load_series(&self, out: &mut Vec<Series>) {
        for (c, v) in self.starts_total.iter() {
            for s in Source::ALL {
                out.push((
                    "starts_total",
                    vec![("class", labels::class(c)), ("source", s.label())],
                    v[s.index()] as f64,
                ));
            }
        }
        per(out, "wasted_starts_total", &self.wasted_starts_total);
        out.push(("local_waits_total", vec![], self.local_waits_total as f64));
        for r in CancelReason::ALL {
            out.push((
                "cancels_total",
                vec![("reason", r.label())],
                self.cancels_total[r.index()] as f64,
            ));
        }
        out.push(("completions_total", vec![], self.completions_total as f64));
        for (c, v) in self.failures_total.iter() {
            for k in Failure::ALL {
                out.push((
                    "failures_total",
                    vec![("class", labels::class(c)), ("kind", k.label())],
                    v[k.index()] as f64,
                ));
            }
        }
        out.push((
            "stale_results_total",
            vec![],
            self.stale_results_total as f64,
        ));
        out.push((
            "load_seconds_count",
            vec![],
            self.load_millis.iter().sum::<u64>() as f64,
        ));
        for (c, v) in self.in_flight.iter() {
            out.push((
                "in_flight",
                vec![
                    ("class", labels::class(c)),
                    ("source", Source::Network.label()),
                ],
                f64::from(v),
            ));
        }
        out.push((
            "in_flight",
            vec![("source", Source::Local.label())],
            f64::from(self.local_reads),
        ));
    }

    /// The step's own work: what it tracks, what a decide costs, what it
    /// did twice.
    fn work_series(&self, out: &mut Vec<Series>) {
        let counts: [(&'static str, f64); 12] = [
            ("request_heap_entries", f64::from(self.request_heap_entries)),
            ("tracked_resources", f64::from(self.tracked_resources)),
            ("duplicates_in_flight", f64::from(self.duplicates_in_flight)),
            ("decide_seconds_count", self.decide_micros.count as f64),
            ("decide_seconds_sum", secs(self.decide_micros.sum)),
            ("decide_peak_seconds", secs(self.decide_peak_micros)),
            ("decide_share_seconds", secs(self.decide_share_micros)),
            ("decide_work", f64::from(self.decide_work)),
            ("decide_work_total", self.decide_work_total as f64),
            ("thrash_total", self.thrash_total as f64),
            ("rereads_total", self.rereads_total as f64),
            ("store_misses_total", self.store_misses_total as f64),
        ];
        for (n, v) in counts {
            out.push((n, vec![], v));
        }
    }

    /// The GPU copies evicted and the decoded copies released.
    fn eviction_series(&self, out: &mut Vec<Series>) {
        for (c, v) in self.evictions_total.iter() {
            for r in Evicted::ALL {
                out.push((
                    "evictions_total",
                    vec![("class", labels::class(c)), ("reason", r.label())],
                    v[r.index()] as f64,
                ));
            }
        }
        per(out, "releases_total", &self.releases_total);
    }

    /// The uploads and the encodes: what a frame takes, defers and holds
    /// in reserve.
    fn upload_series(&self, out: &mut Vec<Series>) {
        let more: [(&'static str, f64); 8] = [
            (
                "network_bytes_avoided_total",
                self.network_bytes_avoided_total as f64,
            ),
            ("upload_plan_bytes", self.upload_plan_bytes as f64),
            (
                "frame_upload_bytes_count",
                self.frame_upload_bytes.count as f64,
            ),
            ("frame_upload_bytes_sum", self.frame_upload_bytes.sum as f64),
            ("frame_deadline_bytes", self.frame_deadline_bytes as f64),
            (
                "deadline_deferrals_total",
                self.deadline_deferrals_total as f64,
            ),
            (
                "frame_upload_seconds_sum",
                secs(self.frame_upload_micros.sum),
            ),
            ("swap_gaps_total", self.swap_gaps_total as f64),
        ];
        for (n, v) in more {
            out.push((n, vec![], v));
        }
        for l in UploadLane::ALL {
            out.push((
                "upload_deferred_total",
                vec![("lane", l.label())],
                self.upload_deferred_total[l.index()] as f64,
            ));
        }
        let encodes: [(&'static str, f64); 4] = [
            ("encoded_tiles_total", self.encoded_tiles_total as f64),
            ("encode_blocks_total", self.encode_blocks_total as f64),
            (
                "frame_encode_seconds_count",
                self.frame_encode_micros.count as f64,
            ),
            (
                "frame_encode_seconds_sum",
                secs(self.frame_encode_micros.sum),
            ),
        ];
        for (n, v) in encodes {
            out.push((n, vec![], v));
        }
        per(out, "uploads_total", &self.uploads_total);
        per(out, "upload_bytes_total", &self.upload_bytes_total);
        per(
            out,
            "estimate_drift_exceeded_total",
            &self.estimate_drift_exceeded_total,
        );
        per(out, "encode_fallbacks_total", &self.encode_fallbacks_total);
        per(out, "reserved_bytes", &self.reserved_bytes);
        per(out, "transient_bytes", &self.transient_bytes);
        per(out, "transfer_bytes", &self.transfer_bytes);
        for l in UploadLane::ALL {
            out.push((
                "frame_deferred",
                vec![("lane", l.label())],
                f64::from(self.frame_deferred[l.index()]),
            ));
        }
        let lane: [(&'static str, f64); 5] = [
            ("frame_encoded_tiles", f64::from(self.frame_encoded_tiles)),
            ("frame_encode_blocks", self.frame_encode_blocks as f64),
            (
                "frame_encode_gpu_seconds",
                secs(self.frame_encode_gpu_micros),
            ),
            (
                "encode_share_blocks",
                if self.encode_share_blocks == u64::MAX {
                    -1.0
                } else {
                    self.encode_share_blocks as f64
                },
            ),
            ("encode_carry_blocks", self.encode_carry_blocks as f64),
        ];
        for (n, v) in lane {
            out.push((n, vec![], v));
        }
        out.push((
            "decoded_reserved_bytes",
            vec![],
            self.decoded_reserved_bytes as f64,
        ));
        out.push((
            "frame_reserved_bytes",
            vec![],
            self.frame_reserved_bytes as f64,
        ));
    }

    /// The swaps completed on screen.
    fn swap_series(&self, out: &mut Vec<Series>) {
        for k in SwapKind::ALL {
            out.push((
                "swaps_total",
                vec![("kind", k.label())],
                self.swaps_total[k.index()] as f64,
            ));
        }
    }

    /// What went wrong: a batch that ended, an invariant violated, an
    /// input rejected.
    fn fault_series(&self, out: &mut Vec<Series>) {
        out.push((
            "batch_steps_per_frame_count",
            vec![],
            self.batch_steps_per_frame.count as f64,
        ));
        out.push(("batch_fatal_total", vec![], self.batch_fatal_total as f64));
        for (i, n) in labels::INVARIANT.iter().enumerate() {
            out.push((
                "invariant_violations_total",
                vec![("invariant", n)],
                self.invariant_violations_total[i] as f64,
            ));
        }
        out.push((
            "rejected_inputs_total",
            vec![],
            self.rejected_inputs_total as f64,
        ));
    }

    /// The loads' times (`crate::timings`): per class and level, the three
    /// waits as cumulative buckets (`_bucket{le}`, to the last bucket that
    /// holds a wait, then `+Inf`), their count and their sum in ms; and the
    /// arrivals. A cell appears from its first wait on.
    fn timing_series(&self, out: &mut Vec<Series>) {
        use crate::timings::{ByClassLevel, LE};
        let t = &*self.timings;
        let stages: [(
            &ByClassLevel,
            [&'static str; 3],
            &'static str,
            [&'static str; 2],
        ); 3] = [
            (
                &t.queue,
                [
                    "load_queue_ms_bucket",
                    "load_queue_ms_count",
                    "load_queue_ms_sum",
                ],
                "kind",
                LoadKind::labels(),
            ),
            (
                &t.service,
                [
                    "load_service_ms_bucket",
                    "load_service_ms_count",
                    "load_service_ms_sum",
                ],
                "source",
                // A derivation's service is not timed (`timings`).
                [Source::Local.label(), Source::Network.label()],
            ),
            (
                &t.upload,
                [
                    "load_upload_ms_bucket",
                    "load_upload_ms_count",
                    "load_upload_ms_sum",
                ],
                "kind",
                LoadKind::labels(),
            ),
        ];
        for (by, [bucket, count, sum], axis, names) in stages {
            for c in Class::ALL {
                for (l, per) in by[c].iter().enumerate() {
                    for (k, h) in per.iter().enumerate() {
                        let n = h.count();
                        if n == 0 {
                            continue;
                        }
                        let at = |le: &'static str| {
                            vec![
                                ("class", labels::class(c)),
                                ("level", labels::LEVEL[l]),
                                (axis, names[k]),
                                ("le", le),
                            ]
                        };
                        let last = h.buckets.iter().rposition(|b| *b > 0).unwrap_or(0);
                        let mut cum = 0u64;
                        for (i, b) in h.buckets.iter().enumerate().take(last + 1) {
                            cum += b;
                            if i < LE.len() - 1 {
                                out.push((bucket, at(LE[i]), cum as f64));
                            }
                        }
                        out.push((bucket, at("+Inf"), n as f64));
                        let mut plain = at("");
                        plain.pop();
                        out.push((count, plain.clone(), n as f64));
                        out.push((sum, plain, (h.sum_micros / 1_000) as f64));
                    }
                }
            }
        }
        for kind in LoadKind::ALL {
            for c in Class::ALL {
                out.push((
                    "load_arrivals_total",
                    vec![("class", labels::class(c)), ("kind", kind.label())],
                    t.arrivals[kind.index()][c] as f64,
                ));
                out.push((
                    "load_aborted_total",
                    vec![("class", labels::class(c)), ("kind", kind.label())],
                    t.aborted[kind.index()][c] as f64,
                ));
            }
        }
        for c in Class::ALL {
            out.push((
                "need_arrivals_peak_per_s",
                vec![("class", labels::class(c))],
                f64::from(t.need_arrivals_peak[c]),
            ));
            out.push((
                "need_in_system_peak",
                vec![("class", labels::class(c))],
                f64::from(t.need_in_system_peak[c]),
            ));
        }
    }

    /// The score's series
    /// (`docs/explorations/budget-preload-by-expected-value.md` §2.3): labels
    /// `level`, `due`, `side`, `term` and `name` only, never a tile.
    fn score_series(&self, out: &mut Vec<Series>) {
        use crate::score::DUE_BAND_LABELS;
        for (name, v) in self.score_params.pairs() {
            out.push(("param", vec![("name", name)], v as f64));
        }
        self.wait_series(out);
        for (i, reason) in labels::RELOAD.iter().enumerate() {
            out.push((
                "reloads_total",
                vec![("reason", reason)],
                self.waits.reload_reasons[i] as f64,
            ));
        }
        if let Some(l) = self.score_lambda {
            out.push(("exchange_threshold", vec![], l as f64));
        }
        for (tier, us) in crate::score::RESTORE_TIERS
            .iter()
            .zip(self.score_params.restore_us)
        {
            out.push((
                "restore_cost_seconds",
                vec![("tier", tier)],
                us as f64 / 1e6,
            ));
        }
        for l in 0..LEVELS {
            for (b, band) in DUE_BAND_LABELS.iter().enumerate() {
                self.score_cell_series(out, l, b, band);
            }
        }
        self.released_series(out);
        for l in 0..LEVELS {
            self.score_quantile_series(out, l);
        }
        out.push((
            "score_events_dropped_total",
            vec![],
            self.score_events_dropped_total as f64,
        ));
    }

    /// The waits, by kind (`crate::waits`): how many by class and level,
    /// and their percentiles.
    fn wait_series(&self, out: &mut Vec<Series>) {
        for (k, kind) in crate::waits::WAIT_KINDS.iter().enumerate() {
            for c in Class::ALL {
                let counts = self.waits.count[c].iter().enumerate();
                for (l, n) in counts.map(|(l, per)| (l, per[k])).filter(|x| x.1 > 0) {
                    out.push((
                        "waits_total",
                        vec![
                            ("kind", kind),
                            ("class", labels::class(c)),
                            ("level", labels::LEVEL[l]),
                        ],
                        n as f64,
                    ));
                }
            }
            for (q, name) in [(50, "wait_p50_ms"), (95, "wait_p95_ms")] {
                if let Some(ms) = crate::waits::percentile_ms(&self.waits.millis[k], q) {
                    out.push((name, vec![("kind", kind)], ms as f64));
                }
            }
        }
    }

    /// The score's series of level `l` and due band `b` (`band`): what was
    /// preloaded and evicted there, the decisions of each side and the
    /// tiles held.
    fn score_cell_series(&self, out: &mut Vec<Series>, l: usize, b: usize, band: &'static str) {
        use crate::score::Side;
        let at = vec![("level", labels::LEVEL[l]), ("due", band)];
        let p = self.preload_by_level_due[l][b];
        let e = self.evictions_by_level_due[l][b];
        let total = |side| self.score_total.cell(l, b, side).count;
        // A level and band is exposed from its first decision on: a gauge
        // left behind keeps its last value.
        if total(Side::Preload) > 0 || p > 0 {
            out.push(("preload_by_level_due", at.clone(), f64::from(p)));
        }
        if total(Side::Evict) > 0 || e > 0 {
            out.push(("evictions_by_level_due", at.clone(), f64::from(e)));
        }
        for side in [Side::Preload, Side::Evict] {
            self.score_decision_series(out, l, b, side, &at);
        }
        self.score_held_series(out, l, b, &at);
    }

    /// The decisions of `side` at level `l` and band `b`: how many, and
    /// the sum of each of the score's terms — with its extremes over the
    /// recent ones.
    fn score_decision_series(
        &self,
        out: &mut Vec<Series>,
        l: usize,
        b: usize,
        side: crate::score::Side,
        at: &[(&'static str, &'static str)],
    ) {
        let c = self.score_total.cell(l, b, side);
        if c.count == 0 {
            return;
        }
        let mut k = at.to_vec();
        k.push(("side", side.label()));
        out.push(("score_decisions_total", k.clone(), f64::from(c.count)));
        let r = self.score_recent.cell(l, b, side);
        for (t, term) in crate::score::TERM_LABELS.iter().enumerate() {
            let mut kt = k.clone();
            kt.push(("term", term));
            out.push(("score_sum_total", kt.clone(), c.term(t).sum as f64));
            if r.count > 0 {
                out.push(("score_min", kt.clone(), r.term(t).min as f64));
                out.push(("score_max", kt, r.term(t).max as f64));
            }
        }
    }

    /// The tiles held at level `l` and band `b`, when the held are
    /// scored: how many, and each of the score's terms over them.
    fn score_held_series(
        &self,
        out: &mut Vec<Series>,
        l: usize,
        b: usize,
        at: &[(&'static str, &'static str)],
    ) {
        use crate::score::Side;
        let Some(h) = &self.score_held else {
            return;
        };
        let c = h.board.cell(l, b, Side::Held);
        let mut k = at.to_vec();
        k.push(("side", Side::Held.label()));
        out.push(("score_held_tiles", k.clone(), f64::from(c.count)));
        if c.count == 0 {
            return;
        }
        for (t, term) in crate::score::TERM_LABELS.iter().enumerate() {
            let mut kt = k.clone();
            kt.push(("term", term));
            out.push(("score_held_sum", kt.clone(), c.term(t).sum as f64));
            out.push(("score_held_min", kt.clone(), c.term(t).min as f64));
            out.push(("score_held_max", kt, c.term(t).max as f64));
        }
    }

    /// What was released, by reason — and by level and due band.
    fn released_series(&self, out: &mut Vec<Series>) {
        use crate::score::{Side, DUE_BAND_LABELS};
        for (i, reason) in crate::score::RELEASE_REASONS.iter().enumerate() {
            out.push((
                "released_total",
                vec![("reason", reason)],
                self.released_total[i] as f64,
            ));
            for l in 0..LEVELS {
                for (b, band) in DUE_BAND_LABELS.iter().enumerate() {
                    let v = self.released_by_level_due[i][l][b];
                    if v > 0 || self.score_total.cell(l, b, Side::Evict).count > 0 {
                        out.push((
                            "released_by_level_due",
                            vec![
                                ("level", labels::LEVEL[l]),
                                ("due", *band),
                                ("reason", reason),
                            ],
                            f64::from(v),
                        ));
                    }
                }
            }
        }
    }

    /// The score's quantiles at level `l`, per side, from the histograms:
    /// `score_quantile{side,q,level}`.
    fn score_quantile_series(&self, out: &mut Vec<Series>, l: usize) {
        use crate::score::{Cell, Side};
        let mut held = Cell::default();
        let (mut pre, mut ev) = (Cell::default(), Cell::default());
        for b in 0..DUE_BANDS {
            if let Some(h) = &self.score_held {
                held.add(h.board.cell(l, b, Side::Held));
            }
            pre.add(self.score_recent.cell(l, b, Side::Preload));
            ev.add(self.score_recent.cell(l, b, Side::Evict));
        }
        for (side, cell) in [
            (Side::Held, &held),
            (Side::Preload, &pre),
            (Side::Evict, &ev),
        ] {
            let Some(q) = crate::score::quantiles(cell) else {
                continue;
            };
            for (name, v) in labels::QUANTILE.iter().zip(q) {
                out.push((
                    "score_quantile",
                    vec![
                        ("side", side.label()),
                        ("q", name),
                        ("level", labels::LEVEL[l]),
                    ],
                    v as f64,
                ));
            }
        }
    }
}

/// The flap window (I4).
const FLAP_WINDOW: Micros = Micros::from_secs(10);

/// Per tile, while the views are still: the mesh level and the drape level
/// it was drawn at, and when each last changed (I4).
#[derive(Clone, Debug)]
struct Shown {
    mesh: u32,
    drape: u32,
    mesh_changed: Option<Micros>,
    drape_changed: Option<Micros>,
}

/// The observer that accumulates the signals: bounded per-tile maps for
/// flaps, swaps and gaps, counters for the rest.
#[derive(Clone, Debug, Default)]
pub struct BudgetMeter {
    s: BudgetSignals,
    cfg_pinned: Option<u32>,
    cfg_policy: Option<Policy>,
    start: Option<Micros>,
    last_now: Option<Micros>,
    still_since: Option<Micros>,
    converged_counted: bool,
    shown: BTreeMap<TileId, Shown>,
    /// Each drawn mesh's tile last step and its role, by tile.
    drawn_last: Vec<(TileId, Role)>,
    /// The tiles drawn items served last step, sorted.
    served_last: Vec<TileId>,
    /// The layers each drawn mesh wore last step, by tile then layer.
    worn_layers_last: Vec<(TileId, LayerId)>,
    /// The tree as the last need knew it, by child: a held child is no
    /// longer listed once its parent is wanted.
    parents_last: Vec<(TileId, TileId)>,
    /// This step's buffers, swapped with the `_last` ones: a step allocates
    /// nothing once they have grown to the view (the zero-cost contract).
    scratch: MeterScratch,
    batch_steps: u64,
    violations: Violations,
    /// The present need's waits, followed (`crate::waits`).
    waits: crate::waits::WaitTracker,
    /// The loads' times, followed (`crate::timings`).
    timing: crate::timings::TimingTracker,
}

/// The meter's per-step buffers.
#[derive(Clone, Debug, Default)]
struct MeterScratch {
    /// The need's entries: (tile, order listed, level, parent).
    listed: Vec<(TileId, u32, u32, Option<TileId>)>,
    /// Each listed tile's level, the last listing's, by tile.
    levels: Vec<(TileId, u32)>,
    /// The tiles wanted drawn, sorted.
    wanted: Vec<TileId>,
    drawn: Vec<(TileId, Role)>,
    served: Vec<TileId>,
    worn_layers: Vec<(TileId, LayerId)>,
    parents: Vec<(TileId, TileId)>,
    /// Parents refined or coarsened this step, counted once each.
    swapped: Vec<TileId>,
}

/// The value at `k` of a vector of pairs sorted by key.
fn lookup<'v, K: Ord, V>(v: &'v [(K, V)], k: &K) -> Option<&'v V> {
    v.binary_search_by(|e| e.0.cmp(k)).ok().map(|i| &v[i].1)
}

/// The run of a vector of pairs sorted by key whose key is `k`.
fn run_of<'v, K: Ord, V>(v: &'v [(K, V)], k: &K) -> &'v [(K, V)] {
    let from = v.partition_point(|e| e.0 < *k);
    let to = from + v[from..].partition_point(|e| e.0 == *k);
    &v[from..to]
}

impl BudgetMeter {
    /// A meter for a budget on `cfg`.
    pub fn new(cfg: &BudgetConfig) -> Self {
        let mut m = BudgetMeter {
            cfg_pinned: cfg.pinned_level,
            cfg_policy: Some(cfg.policy),
            ..BudgetMeter::default()
        };
        m.s.spec = crate::spec::Specification::for_policy(cfg.policy).kind;
        m.s.floor_level = cfg.pinned_level;
        m.s.reserved_bytes = PerClass::from_fn(|c| cfg.reserved[c].0);
        m.s.decoded_reserved_bytes = cfg.decoded_reserved.0;
        m.s.frame_reserved_bytes = cfg.frame_reserved.0;
        m
    }

    /// The profile's convergence bound and `decide`'s share of a frame:
    /// host-set gauges.
    pub fn set_bounds(&mut self, converge: Micros, decide_share: Micros) {
        self.s.converge_bound_micros = converge.0;
        self.s.decide_share_micros = decide_share.0;
    }

    /// The signals now.
    pub fn signals(&self) -> BudgetSignals {
        let mut s = self.s.clone();
        s.invariant_violations_total = self.violations.counts;
        s
    }

    /// The signals now; the peaks start again.
    pub fn publish(&mut self) -> BudgetSignals {
        let s = self.signals();
        self.s.decide_peak_micros = 0;
        self.s.fallback_depth_max = 0;
        self.s.score_recent = crate::score::ScoreBoard::default();
        self.s.score_lambda = None;
        self.s.waits_recent = [0; 3];
        self.s.waits_recent_micros = 0;
        self.s.timings.publish();
        self.s.score_events.clear();
        s
    }

    /// The GPU-held set by score ([`crate::Budget::held_report`]), as the
    /// host took it: published with the next signals.
    pub fn set_held(&mut self, report: crate::score::HeldReport) {
        self.s.score_held = Some(report);
    }

    /// The violations `check` counted.
    pub fn violations(&self) -> &Violations {
        &self.violations
    }

    /// The need's levels and parents, by tile: a tile listed twice keeps
    /// its last listing's, as a map collected from the entries would.
    fn read_need(x: &mut MeterScratch, need: &NeedSet) {
        x.listed.clear();
        x.listed.extend(
            need.entries()
                .enumerate()
                .map(|(i, (_, t, n))| (t, u32::try_from(i).unwrap_or(u32::MAX), n.level, n.parent)),
        );
        // By tile, the last listing first.
        x.listed
            .sort_unstable_by_key(|e| (e.0, std::cmp::Reverse(e.1)));
        x.levels.clear();
        x.parents.clear();
        for run in x.listed.chunk_by(|a, b| a.0 == b.0) {
            x.levels.push((run[0].0, run[0].2));
            // The last listing that names a parent.
            if let Some(p) = run.iter().find_map(|e| e.3) {
                x.parents.push((run[0].0, p));
            }
        }
    }
}

impl BudgetMeter {
    /// The progressive score: one source, the step's records.
    fn take_scores(&mut self, r: &StepRecord<'_>) {
        let d = r.decisions;
        let st = &d.stats;
        let s = &mut self.s;
        // The progressive score: one source, the step's records.
        s.score_params = st.score.params;
        s.preload_by_level_due = st.score.preload_in_flight;
        s.evictions_by_level_due = st.score.evictions;
        s.released_by_level_due = st.score.released;
        for (i, r) in st.score.released.iter().enumerate() {
            s.released_total[i] += r.iter().flatten().map(|v| u64::from(*v)).sum::<u64>();
        }
        crate::score::board_of(&d.scores, &mut s.score_total);
        crate::score::board_of(&d.scores, &mut s.score_recent);
        for e in d.scores.iter().filter(|e| {
            e.side == crate::score::Side::Evict
                && matches!(
                    e.reason,
                    crate::score::Reason::Sweep
                        | crate::score::Reason::Pressure
                        | crate::score::Reason::Fit
                        | crate::score::Reason::Admission
                        | crate::score::Reason::Swap
                        | crate::score::Reason::Envelope
                )
        }) {
            s.score_lambda = Some(
                s.score_lambda
                    .map_or(e.terms.score, |l| l.max(e.terms.score)),
            );
        }
        for e in &d.scores {
            if s.score_events.len() < SCORE_EVENTS_KEPT {
                s.score_events.push(*e);
            } else {
                s.score_events_dropped_total += 1;
            }
        }
    }

    /// The bytes each class holds against its limits, and what the step
    /// started, failed, evicted and released of it.
    fn take_memory(&mut self, r: &StepRecord<'_>, dt: u64) {
        let st = &r.decisions.stats;
        let s = &mut self.s;
        // Memory.
        for c in Class::ALL {
            let transit = st.transit[c].0;
            s.bytes[c] = CopyState::ALL.map(|state| match state {
                CopyState::Drawable => st.gpu[c].0.saturating_sub(transit),
                CopyState::InTransit => transit,
            });
            s.protected_bytes[c] = st.protected[c].0;
            s.target_bytes[c] = st.target[c].0;
            s.overflow_bytes[c] = st.overflow[c].0;
            s.hard_limit_bytes[c] = st.hard_limit[c].0;
            if st.gpu[c] > st.target[c] {
                s.over_target_micros_total[c] += dt;
            }
            for i in Source::ALL.map(Source::index) {
                s.starts_total[c][i] += u64::from(st.starts[c][i]);
            }
            for i in Failure::ALL.map(Failure::index) {
                s.failures_total[c][i] += u64::from(st.failures[c][i]);
            }
            s.wasted_starts_total[c] += u64::from(st.wasted_starts[c]);
            for r in EvictReason::ALL {
                s.evictions_total[c][Evicted::from(r).index()] +=
                    u64::from(st.evictions[c][r.index()]);
            }
            s.releases_total[c] += u64::from(st.releases[c]);
            for l in 0..LEVELS {
                let (drawable, transit) =
                    (st.drawable_by_level[c][l].0, st.transit_by_level[c][l].0);
                s.bytes_by_level[c][l] = CopyState::ALL.map(|state| match state {
                    CopyState::Drawable => drawable,
                    CopyState::InTransit => transit,
                });
                if drawable != 0 || transit != 0 {
                    s.bytes_levels[c] |= 1 << l;
                }
                s.evictions_by_level_total[c][l] += u64::from(st.evictions_by_level[c][l]);
                let v = &st.levels;
                let events = LevelEvent::ALL.map(|e| match e {
                    LevelEvent::Start => v.starts[c][l],
                    LevelEvent::Completion => v.completions[c][l],
                    LevelEvent::Wasted => v.wasted[c][l],
                    LevelEvent::Release => v.releases[c][l],
                });
                for (t, n) in s.level_events_total[c][l].iter_mut().zip(events) {
                    *t += u64::from(n);
                }
                let named = v.gpu_tiles[c][l] != 0
                    || v.decoded_tiles[c][l] != 0
                    || v.drawn[c][l] != 0
                    || v.selected[c][l] != 0
                    || v.in_flight[c][l] != [0, 0]
                    || v.queued[c][l] != [0, 0];
                if named {
                    s.levels_seen[c] |= 1 << l;
                }
            }
            s.estimate_drift_exceeded_total[c] += u64::from(st.drift_exceeded[c]);
            s.encode_fallbacks_total[c] += u64::from(st.fallbacks[c]);
            s.transient_bytes[c] = st.transient[c].0;
            s.transfer_bytes[c] = st.transfer[c].0;
        }
    }

    /// The step's levels, and the reasons a tile under its need waited for
    /// that were seen.
    fn take_levels(&mut self, r: &StepRecord<'_>) {
        let st = &r.decisions.stats;
        let s = &mut self.s;
        s.levels = st.levels;
        for c in Class::ALL {
            for (l, seen) in s.blocked_seen[c].iter_mut().enumerate() {
                for (k, n) in st.levels.blocked[c][l].iter().enumerate() {
                    if *n > 0 {
                        *seen |= 1 << k;
                    }
                }
            }
        }
    }

    /// The imagery layers' drapes and loads.
    fn take_layers(&mut self, r: &StepRecord<'_>) {
        let st = &r.decisions.stats;
        let s = &mut self.s;
        let y = &st.layers;
        s.layers = *y;
        for i in 0..LAYERS {
            let events = LayerLoad::ALL.map(|e| match e {
                LayerLoad::Store => y.requests[i][Source::Local.index()],
                LayerLoad::Network => y.requests[i][Source::Network.index()],
                LayerLoad::Ram => y.ram_hits[i],
                LayerLoad::Completion => y.completions[i],
                LayerLoad::Failure => y.failures[i],
            });
            for (t, n) in s.layer_loads_total[i].iter_mut().zip(events) {
                *t += u64::from(n);
            }
            if y.gpu_tiles[i] != 0
                || y.drawn[i] != 0
                || y.in_flight[i] != 0
                || events != [0; LayerLoad::COUNT]
            {
                s.layers_seen |= 1 << i;
            }
        }
    }

    /// What is in flight and decoded, and what covers the view: the floor,
    /// the tiles lost or drawn bare, the roles drawn.
    fn take_coverage(&mut self, r: &StepRecord<'_>, start: Micros) {
        let st = &r.decisions.stats;
        let s = &mut self.s;
        s.in_flight = st.in_flight;
        s.local_reads = st.local_reads;
        s.decoded_bytes = st.decoded.0;
        // Coverage.
        s.floor_in = st.floor_in;
        if st.floor_in && s.floor_micros.is_none() {
            s.floor_micros = Some(r.now.since(start).0);
        }
        s.lost_tiles = if st.floor_in { st.lost } else { 0 };
        s.lost_tile_steps_total += u64::from(s.lost_tiles);
        s.bare_items = st.bare;
        s.bare_item_steps_total += u64::from(st.bare);
        s.drawn_tiles = Role::ALL.map(|role| match role {
            Role::Exact => st.exact,
            Role::Held => st.held,
            Role::Fallback => st.fallback,
        });
        s.fallback_depth_max = s.fallback_depth_max.max(st.fallback_depth_max);
    }

    /// The host's settings the step recorded: a reservation, a
    /// specification.
    fn take_settings(&mut self, r: &StepRecord<'_>) {
        let s = &mut self.s;
        for e in r.events {
            // The reservation in force, as the budget now takes it off the
            // limits: a switch of the consumer's encoder is seen here.
            if let BudgetEvent::Reserved(class, bytes) = e {
                s.reserved_bytes[*class] = bytes.0;
            }
            if let BudgetEvent::FrameReserved(bytes) = e {
                s.frame_reserved_bytes = bytes.0;
            }
            if let BudgetEvent::Specify(kind, _, overridden) = e {
                s.spec = *kind;
                s.spec_overridden = *overridden;
                s.spec_changes_total += 1;
            }
        }
    }

    /// How far under its need the view is drawn, and for how long.
    fn take_deficit(&mut self, r: &StepRecord<'_>, dt: u64) {
        let st = &r.decisions.stats;
        let s = &mut self.s;
        s.underdraped_tiles = st.underdraped;
        s.imagery_over_terrain = st.imagery_over_terrain;
        let q = &st.deficit;
        for k in DeficitKind::ALL {
            let (under, over, levels) = match k {
                DeficitKind::Mesh => (q.mesh_under_tiles, q.mesh_over_tiles, q.mesh_under_levels),
                DeficitKind::Imagery => (
                    q.imagery_under(),
                    q.imagery_over_tiles,
                    q.imagery_under_levels
                        .saturating_add(q.imagery_short_levels),
                ),
            };
            s.under_need_tiles[k.index()] = under;
            s.over_need_tiles[k.index()] = over;
            s.deficit_levels[k.index()] = levels;
        }
        for (t, l) in s
            .deficit_level_micros_total
            .iter_mut()
            .zip(s.deficit_levels)
        {
            *t = t.saturating_add(u64::from(l).saturating_mul(dt));
        }
        s.under_need_still_micros = if r.views_changed || q.under_tiles() == 0 {
            0
        } else {
            s.under_need_still_micros.saturating_add(dt)
        };
    }

    /// The convergence, timed from the views going still, and the
    /// conditions the step ran under.
    fn take_convergence(&mut self, r: &StepRecord<'_>) {
        let d = r.decisions;
        let st = &d.stats;
        let s = &mut self.s;
        // Convergence, from the views going still.
        s.converged = st.converged;
        if r.views_changed {
            // Moving: nothing to time until the views hold still.
            self.still_since = None;
            self.converged_counted = false;
            s.unconverged_micros = 0;
        } else {
            let still_since = *self.still_since.get_or_insert(r.now);
            if st.converged {
                if !self.converged_counted {
                    s.converged_micros.record(r.now.since(still_since).0);
                    self.converged_counted = true;
                }
                s.unconverged_micros = 0;
            } else {
                s.unconverged_micros = r.now.since(still_since).0;
            }
        }
        s.sse_scale_milli = d.sse_scale_milli;
        s.pressure_level = r.pressure as u8;
        s.thermal_level = r.thermal as u8;
    }

    /// The step's work: the loads cancelled and completed, what a decide
    /// cost, what it did twice.
    fn take_work(&mut self, r: &StepRecord<'_>) {
        let d = r.decisions;
        let st = &d.stats;
        let s = &mut self.s;
        // Work.
        s.local_waits_total += u64::from(st.local_waits);
        for r in CancelReason::ALL {
            s.cancels_total[r.index()] += u64::from(st.cancels[r.index()]);
        }
        s.completions_total += u64::from(st.completed);
        s.stale_results_total += u64::from(st.stale);
        for (i, n) in st.latency_ms.iter().enumerate() {
            s.load_millis[i] += u64::from(*n);
        }
        s.request_heap_entries = st.heap_len;
        s.tracked_resources = st.tracked;
        s.duplicates_in_flight = st.duplicates_in_flight;
        if let Some(w) = r.decide_wall {
            s.decide_micros.record(w.0);
            s.decide_peak_micros = s.decide_peak_micros.max(w.0);
        }
        s.decide_work = st.work;
        s.decide_work_total += u64::from(st.work);
        s.thrash_total += u64::from(st.thrash);
        s.rereads_total += u64::from(st.rereads);
        s.network_bytes_avoided_total += st.network_bytes_avoided.0;
        s.store_misses_total += u64::from(st.store_misses);
        s.upload_plan_bytes = d.upload_plan.bytes.0;
        s.rejected_inputs_total += u64::from(st.rejected_inputs);
        for e in r.events {
            if let BudgetEvent::ReleaseBeyond(_, n) = e {
                // Batch drops between frames: their class is not recorded,
                // so they count under the terrain mesh's release_beyond.
                s.evictions_total[Class::TerrainMesh][Evicted::ReleaseBeyond.index()] +=
                    u64::from(*n);
            }
        }
    }

    /// A batch's steps per frame, and its end.
    fn take_batch(&mut self, r: &StepRecord<'_>) {
        let d = r.decisions;
        let s = &mut self.s;
        // Batch.
        if self.cfg_policy == Some(Policy::Batch) {
            self.batch_steps += 1;
            if d.frame_ready {
                s.batch_steps_per_frame.record(self.batch_steps);
                self.batch_steps = 0;
            }
            if d.fatal.is_some() {
                s.batch_fatal_total += 1;
            }
        }
    }

    /// Flaps (I4): a tile's second level change within the flap window,
    /// the views still.
    fn take_flaps(&mut self, r: &StepRecord<'_>, x: &mut MeterScratch) {
        let d = r.decisions;
        let s = &mut self.s;
        if r.views_changed {
            self.shown.clear();
        } else {
            for i in &d.draw.items {
                let Some(&mesh) = lookup(&x.levels, &i.mesh.tile()) else {
                    continue;
                };
                let drape = i.drapes.first().map_or(0, |x| x.level);
                for t in &i.serves {
                    let e = self.shown.entry(*t).or_insert(Shown {
                        mesh,
                        drape,
                        mesh_changed: None,
                        drape_changed: None,
                    });
                    if e.mesh != mesh {
                        if e.mesh_changed.is_some_and(|c| r.now.since(c) < FLAP_WINDOW) {
                            s.flaps_total[Flap::Terrain.index()] += 1;
                        }
                        e.mesh = mesh;
                        e.mesh_changed = Some(r.now);
                    }
                    if e.drape != drape {
                        if e.drape_changed
                            .is_some_and(|c| r.now.since(c) < FLAP_WINDOW)
                        {
                            s.flaps_total[Flap::Imagery.index()] += 1;
                        }
                        e.drape = drape;
                        e.drape_changed = Some(r.now);
                    }
                }
            }
            x.wanted.clear();
            x.wanted.extend(r.need.drawn.iter().map(|(t, _)| *t));
            x.wanted.sort_unstable();
            let wanted = &x.wanted;
            self.shown.retain(|t, _| wanted.binary_search(t).is_ok());
        }
    }

    /// What the step draws and serves, by tile: the items are sorted by
    /// mesh, so by tile.
    fn read_draw(x: &mut MeterScratch, d: &Decisions) {
        // Swaps and gaps (I9). Items are sorted by mesh, so by tile.
        x.drawn.clear();
        x.drawn
            .extend(d.draw.items.iter().map(|i| (i.mesh.tile(), i.role)));
        x.served.clear();
        x.served
            .extend(d.draw.items.iter().flat_map(|i| i.serves.iter().copied()));
        x.served.sort_unstable();
        x.served.dedup();
    }

    /// The waits — the draw ends them, the need opens them — and the
    /// loads' times.
    fn take_waits(&mut self, r: &StepRecord<'_>, dt: u64, x: &MeterScratch) {
        let d = r.decisions;
        let s = &mut self.s;
        // The waits: the draw ends them, the need opens them.
        s.waits_recent_micros += dt;
        self.waits.step(
            r.now,
            r.need,
            d,
            &x.drawn,
            &mut s.waits,
            &mut s.waits_recent,
        );
        self.timing.step(r.now, r.events, d, &mut s.timings);
    }

    /// The swaps completed (I9): a refinement, a coarsening.
    fn take_swaps(&mut self, x: &mut MeterScratch) {
        let s = &mut self.s;
        let drawn = &x.drawn;
        let parents = &x.parents;
        x.swapped.clear();
        for (t, role) in drawn {
            if *role == Role::Exact {
                // A parent drawn last step, gone now that its child is
                // drawn as itself: a refinement completed.
                if let Some(p) = lookup(parents, t) {
                    if lookup(&self.drawn_last, p).is_some() && lookup(drawn, p).is_none() {
                        x.swapped.push(*p);
                    }
                }
            }
        }
        x.swapped.sort_unstable();
        x.swapped.dedup();
        s.swaps_total[SwapKind::Refine.index()] += x.swapped.len() as u64;
        x.swapped.clear();
        for (t, role) in &self.drawn_last {
            // A finer tile drawn last step (as itself, or held), gone now
            // that its parent is drawn as itself: a coarsening completed.
            if *role != Role::Fallback && lookup(drawn, t).is_none() {
                if let Some(p) = lookup(parents, t).or_else(|| lookup(&self.parents_last, t)) {
                    let was = lookup(&self.drawn_last, p);
                    if lookup(drawn, p) == Some(&Role::Exact) && was != Some(&Role::Exact) {
                        x.swapped.push(*p);
                    }
                }
            }
        }
        x.swapped.sort_unstable();
        x.swapped.dedup();
        s.swaps_total[SwapKind::Coarsen.index()] += x.swapped.len() as u64;
    }

    /// The drawn tiles whose set of layers changed.
    fn take_layer_swaps(&mut self, r: &StepRecord<'_>, x: &mut MeterScratch) {
        let d = r.decisions;
        let s = &mut self.s;
        // The rows of a tile, sorted and distinct, are the set of layers it
        // wears.
        x.worn_layers.clear();
        x.worn_layers.extend(
            d.draw
                .items
                .iter()
                .flat_map(|i| i.drapes.iter().map(move |y| (i.mesh.tile(), y.layer))),
        );
        x.worn_layers.sort_unstable();
        x.worn_layers.dedup();
        for i in &d.draw.items {
            let t = i.mesh.tile();
            let layers = run_of(&x.worn_layers, &t);
            let was = run_of(&self.worn_layers_last, &t);
            if !was.is_empty() && !layers.is_empty() && was != layers {
                s.swaps_total[SwapKind::Layer.index()] += 1;
            }
        }
    }

    /// The gaps (I9): a tile served last step, wanted still, served by
    /// nothing now.
    fn take_gaps(&mut self, r: &StepRecord<'_>, x: &MeterScratch) {
        let st = &r.decisions.stats;
        let s = &mut self.s;
        if st.floor_in {
            let gaps = r
                .need
                .drawn
                .iter()
                .filter(|(t, _)| {
                    self.served_last.binary_search(t).is_ok() && x.served.binary_search(t).is_err()
                })
                .count();
            s.swap_gaps_total += gaps as u64;
        }
    }
}

impl BudgetObserver for BudgetMeter {
    fn step(&mut self, r: &StepRecord<'_>) {
        let d = r.decisions;
        self.take_scores(r);
        let start = *self.start.get_or_insert(r.now);
        let dt = self.last_now.map_or(0, |l| r.now.since(l).0);
        self.last_now = Some(r.now);
        self.take_memory(r, dt);
        self.take_levels(r);
        self.take_layers(r);
        self.take_coverage(r, start);
        self.take_settings(r);
        self.take_deficit(r, dt);
        self.take_convergence(r);
        self.take_work(r);
        self.take_batch(r);
        // Flaps (I4): a tile's second level change within 10 s, still.
        let mut x = std::mem::take(&mut self.scratch);
        Self::read_need(&mut x, r.need);
        self.take_flaps(r, &mut x);
        Self::read_draw(&mut x, d);
        self.take_waits(r, dt, &x);
        self.take_swaps(&mut x);
        self.take_layer_swaps(r, &mut x);
        self.take_gaps(r, &x);
        std::mem::swap(&mut self.drawn_last, &mut x.drawn);
        std::mem::swap(&mut self.served_last, &mut x.served);
        std::mem::swap(&mut self.worn_layers_last, &mut x.worn_layers);
        std::mem::swap(&mut self.parents_last, &mut x.parents);
        self.scratch = x;
        // The record-local checks.
        let cfg = BudgetConfig {
            pinned_level: self.cfg_pinned,
            policy: self.cfg_policy.unwrap_or(Policy::Interactive),
            ..BudgetConfig::interactive(Bytes::ZERO)
        };
        let mut cfg = cfg;
        cfg.request_heap = u32::MAX;
        check(r, &cfg, &mut self.violations);
    }

    fn frame(&mut self, f: &FrameRecord<'_>) {
        let s = &mut self.s;
        let mut bytes = 0u64;
        let mut meshes = BTreeSet::new();
        let mut drapes = BTreeSet::new();
        for (r, b) in f.uploaded {
            let c = match r {
                ResourceId::Mesh(_) => Class::TerrainMesh,
                ResourceId::Drape { .. } => Class::Drape,
                ResourceId::Sea { .. } => Class::Sea,
            };
            s.uploads_total[c] += 1;
            s.upload_bytes_total[c] += b.0;
            bytes += b.0;
            match r {
                ResourceId::Mesh(t) => {
                    meshes.insert(*t);
                }
                ResourceId::Drape { tile, .. } => {
                    drapes.insert(*tile);
                }
                // A sea's upload swaps no mesh and no drape.
                ResourceId::Sea { .. } => {}
            }
        }
        s.swaps_total[SwapKind::MeshDrape.index()] += meshes.intersection(&drapes).count() as u64;
        s.frame_upload_bytes.record(bytes);
        s.frame_deadline_bytes = f.deadline.bytes.0;
        s.deadline_deferrals_total += u64::from(f.deferred);
        let deferred = UploadLane::ALL.map(|lane| match lane {
            UploadLane::Bytes => f.deferred,
            UploadLane::Encode => f.deferred_encode,
        });
        for lane in UploadLane::ALL.map(UploadLane::index) {
            s.upload_deferred_total[lane] += u64::from(deferred[lane]);
        }
        s.encoded_tiles_total += u64::from(f.encoded_tiles);
        s.encode_blocks_total += f.encode_blocks;
        if f.encode_blocks > 0 {
            s.frame_encode_micros.record(f.encode_gpu.0);
        }
        s.frame_encoded_tiles = f.encoded_tiles;
        s.frame_encode_blocks = f.encode_blocks;
        s.frame_encode_gpu_micros = f.encode_gpu.0;
        s.frame_deferred = deferred;
        s.encode_share_blocks = f.encode_share;
        s.encode_carry_blocks = f.encode_carry;
        s.frame_upload_micros.record(f.upload_wall.0);
        s.eye_lost_tiles = [0; 4];
        s.eye_bare_items = [0; 4];
        for (i, e) in f.eyes.iter().take(4).enumerate() {
            s.eye_lost_tiles[i] = e.lost;
            s.eye_bare_items[i] = e.bare;
        }
        if f.uploaded.len() > 1 && bytes > f.deadline.bytes.0 {
            self.violations.add(18);
        }
        if f.eyes.iter().any(|e| e.lost > 0 || e.bare > 0) {
            self.violations.add(17);
        }
    }
}
