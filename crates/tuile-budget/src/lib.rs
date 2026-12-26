// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]
// Determinism guards (A3.f): a hash container's order is seeded per process
// and differs between targets, so nothing here may iterate one; and a
// `usize` is 32 bits on wasm32, so no length is narrowed by `as` (see
// `types::sat_u32`).
#![deny(clippy::iter_over_hash_type)]
#![deny(clippy::cast_possible_truncation)]
// Readability guard: a function past clippy's default cognitive complexity
// is cut into named parts, not grown.
#![warn(clippy::cognitive_complexity)]

pub mod blocked;
mod claim;
pub mod compress;
mod compress_pass;
pub mod config;
pub mod cost;
pub mod deadline;
pub mod decisions;
mod downstream;
mod engine;
pub mod error;
mod fade;
pub mod fallback;
mod held;
pub mod imagery;
pub mod inputs;
pub mod labelled;
pub mod need;
mod need_state;
pub mod observe;
mod origin;
pub mod priority;
pub mod reach;
pub mod regulator;
pub mod score;
#[doc(hidden)]
pub mod snapshot;
mod sorted;
pub mod spec;
mod state;
pub mod stats;
mod sweep;
pub mod tier;
pub mod tiers;
pub mod tile_id;
pub mod timings;
pub mod types;
mod value;
pub mod view;
pub mod waits;

pub use blocked::{Blocked, BLOCKED, BLOCKED_LABELS, REASONS as BLOCKED_REASONS};
pub use config::{
    BudgetConfig, FadeDriver, FadeDuring, FadeStart, FailurePolicy, OriginBackoff, Pool,
    PressureFractions, Relaxation, SeaPreload, SeaShare, SeaYield,
};
pub use deadline::{swap_unit, EncodeBucket, FrameDeadline};
pub use decisions::{
    Decisions, DrapeChoice, Drapes, DrawItem, DrawSet, Role, Serves, Start, SwapGroup, Underlay,
    UploadPlan,
};
pub use error::{AuditError, ConfigError, SessionError};
pub use fallback::{FallbackContext, FallbackReport, FallbackRule, FallbackSpec, FallbackState};
pub use imagery::{DrapeCandidate, GeoRect, LevelClamp, TexelFootprint, UvTransform};
pub use inputs::{Measured, Prediction, Smoothed, TierSample};
pub use labelled::Labelled;
pub use need::{
    fuse, ImageryNeed, LayerReach, Membership, Need, NeedDelta, NeedSet, PoseUse, PoseWants,
    UseKind, Water,
};
pub use observe::{
    check, BudgetEvent, BudgetMeter, BudgetObserver, BudgetSignals, EyeCoverage, FrameRecord,
    Histogram, StepRecord, Violations,
};
pub use priority::{Precedence, PriorityKey, Quantised, Urgency};
pub use spec::{
    Band, Facts, Params, Predicate, RestoreCosts, Rule, SpecError, SpecKind, Specification,
    Speculation, Term,
};
pub use stats::{
    layer_index, level_index, BudgetStats, CancelReason, Deficit, EvictReason, KeptMap, LayerStats,
    LevelStats, LoadKind, Pass, Recycled, ScaleCause, LAYERS, LEVELS,
};
pub use tier::{NoStore, Presence, PresenceOracle, Source, Tier};
pub use tiers::{ByLevel, DiskTiers};
pub use types::{
    Bytes, Class, Draws, Failure, Generation, LayerId, Micros, PerClass, Policy, Pressure,
    ResourceId, Thermal, TileId,
};
pub use value::{served, CERTAIN};
pub use view::{Protection, ResourceState, ResourceView};

/// One decision step's input.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct FrameInput<'a> {
    /// The frame number (Batch: the film frame).
    pub frame: u64,
    /// The time of this step, simulated or real. Never read inside.
    pub now: Micros,
    /// What the traversal wants: the whole need, or what changed in it.
    pub need: NeedInput<'a>,
    /// The local stores' presence index.
    pub presence: &'a dyn PresenceOracle,
}

/// What a step is told of the need.
#[derive(Clone, Copy, Debug)]
pub enum NeedInput<'a> {
    /// The whole need: what the budget kept of the last one is replaced.
    /// The first step, a resynchronisation, or a host that only has whole
    /// needs.
    Full(&'a NeedSet),
    /// What changed since the need of the step before, which the budget
    /// kept: applied to it, it gives this step's need. Only valid when that
    /// step was this budget's, and the delta is from its need.
    Delta(&'a NeedDelta),
}

static NO_STORE: NoStore = NoStore;

impl<'a> FrameInput<'a> {
    /// A step at `now` for the whole need `need`, with no local store.
    pub fn new(frame: u64, now: Micros, need: &'a NeedSet) -> Self {
        FrameInput {
            frame,
            now,
            need: NeedInput::Full(need),
            presence: &NO_STORE,
        }
    }

    /// A step at `now` for the need of the step before changed by `delta`,
    /// with no local store. It decides exactly as [`FrameInput::new`] on
    /// the whole need the delta leads to, without reading what did not
    /// change.
    pub fn from_delta(frame: u64, now: Micros, delta: &'a NeedDelta) -> Self {
        FrameInput {
            frame,
            now,
            need: NeedInput::Delta(delta),
            presence: &NO_STORE,
        }
    }

    /// The same step, asking `presence` about local stores.
    pub fn with_presence(mut self, presence: &'a dyn PresenceOracle) -> Self {
        self.presence = presence;
        self
    }
}

/// Where the detail scale's way back down stands (`engine::relax`).
///
/// A descent is a trial: the budget cannot tell what a finer view weighs
/// before the traversal has asked for it. A descent the budget had to take
/// back — the scale came down, the view it gave did not fit, the scale rose
/// again — would be taken back the same way every few steps for as long as
/// neither the view nor a limit moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScaleHold {
    /// The scale comes down whenever what must be held fits.
    #[default]
    Free,
    /// A descent was taken back while the view may have been moving: the
    /// scale waits where it rose to until the view is seen to move (free
    /// again) or to stand still (one more descent).
    Waiting,
    /// The one descent from a view seen to stand still.
    Probing,
    /// That descent was taken back too: the scale stays where it rose to
    /// until the view or a limit moves.
    Held,
}

/// The ledger: bytes charged, per tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    /// GPU bytes per class: drawable (actual) plus in transit (estimated).
    pub gpu: PerClass<Bytes>,
    /// Decoded CPU bytes, all classes.
    pub decoded: Bytes,
    /// Bytes delivered and not yet acknowledged.
    pub in_transit: Bytes,
}

/// What [`Budget::release_beyond`] let go of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Released {
    /// The GPU copies the consumer drops (announced as `Evict`).
    pub gpu: Vec<ResourceId>,
    /// The decoded copies the session drops from its decoded tier.
    pub decoded: Vec<ResourceId>,
}

/// An arrival, recorded between steps and applied at the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    Loaded(ResourceId, Generation, cost::Cost),
    Failed(ResourceId, Generation, Failure),
    StoreMiss(ResourceId, Generation),
    Drawable(ResourceId, Generation, Bytes),
    Discarded(ResourceId, Generation),
    Compressed(ResourceId, Generation, Bytes),
}

/// Recently evicted resources, for the thrash count, bounded.
const RECENT_CAP: usize = 4_096;
/// The thrash window.
const THRASH_WINDOW: Micros = Micros::from_secs(10);
/// The most expired evictions a step takes out of `recent`. Whatever P6.4's
/// bound allows a step that changes nothing (256) less what such a step
/// walks besides; a burst of 2 800 evictions (the app sent to the
/// background) is gone 44 steps after its window ends, where the prune
/// took it out on one step (W 2 072 on a step where nothing changed).
const RECENT_DRAIN: usize = 64;

/// The most resources the budget keeps backing off after a failed load once
/// the view has left them (for 30 s at most each), so that a server that is
/// down is not asked again the moment a tile comes back into view. Past
/// it, the ones the view left longest are forgotten first: a want that
/// comes back retries at once. What one costs the budget is its metadata
/// alone — its slot in the arena's columns, its entry in the arena's index,
/// in the prune's kept map and in its queue, and the entry of its tile's
/// place, which it keeps alive, [`BACKOFF_KEPT_BYTES`] — and the cap holds
/// those under 128 KiB, whatever the network does. Left out, bounded
/// multiples of the same count: the index's spare room (hashbrown keeps its
/// table under 7/8 full, at a power of two: up to twice its entries'
/// bytes) and the queue's stale entries (at most twice the live ones, plus
/// 64). The resources the view still wants are its own: counted with the
/// need, not here.
pub const BACKOFF_KEEP_MAX: usize = (128 << 10) / BACKOFF_KEPT_BYTES;

/// What one resource kept backing off costs: its slot across the arena's
/// columns, its index entry (a slot and a control byte, hashbrown's), the
/// kept map's entry (slot and time), its entry in the queue by due time
/// (time and slot), and its tile's place (its `TileInfo` and its key in the
/// tiles' map), kept as long as a resource of the tile is tracked — at
/// worst one tile per kept resource.
pub const BACKOFF_KEPT_BYTES: usize = state::SLOT_BYTES
    + 5
    + 12
    + 16
    + std::mem::size_of::<TileInfo>()
    + std::mem::size_of::<TileId>();

/// What the budget knows of a tile's place in its tree: its parent, level
/// and footprint, packed (48 bytes, not 64: the budget keeps one per tile
/// it knows of), and how many resources of the tile the arena tracks (for
/// the prune: a tile with one is kept).
#[derive(Clone, Copy, Debug, Default)]
struct TileInfo {
    /// The parent's id, when `has_parent`.
    parent: u64,
    /// West, south, east, north, when `has_rect`.
    rect: [f64; 4],
    level: u32,
    has_parent: bool,
    has_rect: bool,
    /// The tile's tracked resources (saturating: the prune then falls back
    /// on its full walk, `downstream::Support`).
    slots: u16,
}

impl TileInfo {
    fn new(parent: Option<TileId>, level: u32, rect: Option<GeoRect>) -> Self {
        TileInfo {
            parent: parent.map_or(0, |p| p.0),
            rect: rect.map_or([0.0; 4], |r| [r.west, r.south, r.east, r.north]),
            level,
            has_parent: parent.is_some(),
            has_rect: rect.is_some(),
            slots: 0,
        }
    }

    fn parent(&self) -> Option<TileId> {
        self.has_parent.then_some(TileId(self.parent))
    }

    fn rect(&self) -> Option<GeoRect> {
        let [west, south, east, north] = self.rect;
        self.has_rect.then_some(GeoRect {
            west,
            south,
            east,
            north,
        })
    }
}

/// Bit for bit: a position told again is the same position.
impl PartialEq for TileInfo {
    fn eq(&self, o: &Self) -> bool {
        let key = |i: &Self| (i.parent(), i.level, i.rect.map(f64::to_bits), i.has_rect);
        key(self) == key(o)
    }
}

/// The budget. See the [module documentation](self).
#[derive(Debug)]
pub struct Budget {
    cfg: BudgetConfig,
    pressure: Pressure,
    thermal: Thermal,
    /// `retarget`: a factor `num / den` on targets, overflows, hard limits.
    factor: (u64, u64),
    events: Vec<Event>,
    /// Every tracked resource's state, by slot.
    arena: state::Arena,
    /// Every tile the budget knows the place of: what the need told it, as
    /// long as the tile or a descendant is referenced. Changed only by what
    /// the need changes.
    tiles: sorted::SortedMap<TileId, TileInfo>,
    /// The need last read, each wanted tile's best entry: a step changes
    /// it by what changed.
    need: need_state::NeedState,
    /// Uploads acknowledged for a resource the budget no longer tracks —
    /// its delivery withdrawn, its slot gone, before the consumer read the
    /// withdrawal: the GPU holds them, so the next step evicts them.
    orphans: Vec<ResourceId>,
    /// The orphans this step evicts: none of them is delivered in it.
    orphans_now: Vec<ResourceId>,
    /// Seas that landed after their drape had gone: the next step evicts
    /// them (`engine::evict_dependents`).
    dependents: Vec<ResourceId>,
    /// Each drawn or blocking tile's imagery level per layer, as last
    /// chosen (the hysteresis reads it), and those of the tiles held. Its
    /// upkeep is not counted into `work` (on the sorted blocks it put P6.4
    /// over its bound on the tour's big zoom, 115 978 against 113 728, and
    /// on a still step by one unit, O1.5, when it was): as when it was an
    /// ordered map of the standard library, whose upkeep went uncounted.
    /// Sorted blocks: the passes read it tile by tile in order, the block
    /// the last lookup found answering the next.
    imagery_prev: engine::LevelMap<engine::DrapeLevel>,
    /// Where a stand-in is worn in place of the level the footprint gave
    /// (`engine`'s `drape_levels`, under a relaxation), that level: the
    /// one the hysteresis reads, never the stand-in, so a tile back at
    /// scale one re-levels to its need. Sparse: the stand-ins only.
    imagery_stood_in: engine::LevelMap<u32>,
    /// By how many levels the drape level chosen is coarser than the level
    /// the picture needs at scale 1, where it is (a stand-in, a
    /// relaxation): the quality deficit reads them. Few entries; none at
    /// rest once every tile wears its need.
    imagery_short: engine::LevelMap<u32>,
    /// `imagery_short`'s entries and their gaps, summed.
    short_sums: (u32, u32),
    /// When each drape level in `imagery_prev` came to be: the dwell the
    /// deficit want weighs (`Budget::deficit_due`).
    level_since: engine::LevelMap<Micros>,
    /// The time of the step being taken.
    now: Micros,
    /// The tiles whose meshes were drawn last step as themselves or held
    /// (not as a fallback).
    held_last: sorted::SortedMap<TileId, ()>,
    /// Resources ranked last step (their urgency is cleared next step).
    ranked_last: Vec<ResourceId>,
    /// When each resource ranked for a load first was: statistics only,
    /// read by no decision (`timings`).
    queue_clock: timings::QueueClock,
    /// Steps taken, for the amortised prune.
    steps: u64,
    /// The finest level the present view wants a mesh at, as the last
    /// step's wants gave it: statistics, and the line past which a copy
    /// no longer wanted is far finer than the view (`far_finer`).
    need_level: Option<u32>,
    /// Places set this step (`score::ScoreStats::places`).
    places: u32,
    /// The bytes delivered this step, and their rate, bytes a second,
    /// smoothed: the dynamic headroom's measure.
    delivered_bytes: Bytes,
    /// The preload envelope's reserve and size estimates (`regulator`).
    envelope: regulator::Envelope,
    /// What the present need has pending this step and not yet delivered:
    /// the room the sweep makes ahead of it (E3).
    ahead: PerClass<Bytes>,
    upload_rate: inputs::Ema,
    /// What the passes after the need keep from one step to the next: the
    /// draw set, the wants, the work, and what changed (O1.4).
    down: downstream::Downstream,
    /// A step's buffers, kept across steps.
    scratch: engine::Scratch,
    /// The resources whose last load did not land, failed or only late:
    /// what a step looks at to say what the view waits for
    /// (`engine::awaited`). The step takes out those that landed since.
    troubled: std::collections::BTreeSet<ResourceId>,
    /// Recently evicted resources and when (the thrash count). An ordered
    /// map of the standard library: on the sorted blocks (tried in O1.5)
    /// the entries that expire scattered by key leave the blocks half full,
    /// 19 B more per tracked resource after the shrink flight, for one
    /// block less at motion's p99.
    recent: std::collections::BTreeMap<ResourceId, Micros>,
    /// The evictions before this time have left `recent`, whether or not
    /// their entries are gone yet: the prune moves it, every eighth step,
    /// to the thrash window's start, and the entries behind it are taken
    /// out a few a step (`RECENT_DRAIN`), so that the evictions of a burst
    /// do not all cost their removal on the one step their window ends.
    recent_horizon: Micros,
    epochs: PerClass<u64>,
    /// Per imagery layer, added to the drape class's epoch.
    layer_epochs: std::collections::BTreeMap<LayerId, u64>,
    /// An epoch moved since the old epochs' copies were last recycled:
    /// the next step looks at every slot (`engine::recycle`).
    recycle: bool,
    next_gen: u64,
    last_now: Option<Micros>,
    /// How many ground tiles the device has room to keep ahead of the view
    /// (`engine`'s `reach_room_now`), as the last step left it: it falls
    /// at once and rises only past the margin, so a list cut to it does not
    /// change with every delivery.
    reach_room: u32,
    scale: u32,
    scale_fine: u64,
    /// Where the scale's way back down stands (`engine::relax`).
    scale_hold: ScaleHold,
    /// Whether the scale has come down since it last rose: a strain then
    /// is the descent's.
    scale_descended: bool,
    /// The steps the scale has stood, saturating.
    scale_quiet: u8,
    /// The steps the need has stood at a scale that stood, saturating.
    need_quiet: u8,
    /// The pressure the last relaxation step saw, and whether a pressure
    /// was lifted since the scale last stood at one: the relaxation it drove
    /// comes down fast ([`engine`]'s `relax`).
    pressure_relaxed: Pressure,
    relax_lifted: bool,
    /// Whether the last relaxation found a class the scene needs at its
    /// hard limit, or the step's deliveries blocked
    /// ([`Budget::sheds_optional`]).
    relax_at_hard: bool,
    /// Whether the optional classes are shed this step: read once, at its
    /// start ([`Budget::sheds_optional`]).
    shedding: bool,
    /// Whether a delivery of a class the scene needs waited on the pool's
    /// optional bytes alone since the shedding was last read.
    optional_in_way: bool,
    ledger: Ledger,
    in_flight: PerClass<u32>,
    /// Per class, the network loads in flight for a moving pose's
    /// prediction (`engine::predicted`) as the last step left them, plus
    /// those started since: the gate of the present need's preemption
    /// (`engine::start`), which looks for a victim among the active loads
    /// only when there may be one.
    preloads_in_flight: PerClass<u32>,
    /// The preloads being loaded, per class, as the step's envelope counted
    /// them: the decoded copies they will bring (`engine::envelope_use`).
    preloads_loading: PerClass<u32>,
    local_reads: u32,
    /// Load slots freed below zero (`engine::release`): never, unless an
    /// invariant broke; `audit` reports it.
    underflows: u32,
    fatal: Option<SessionError>,
    /// The statistics of arrivals applied ahead of their step
    /// ([`Budget::apply_arrivals`]), reported by it.
    pending: BudgetStats,
    /// The specification in force (`spec`), and one given for the next
    /// step.
    spec: spec::Specification,
    spec_next: Option<spec::Specification>,
    /// The measured inputs as smoothed from the samples given
    /// (`inputs`), and the sample given for the next step.
    smoothed: inputs::Smoothed,
    measured_next: Option<inputs::Measured>,
    /// Whether each origin answers (`origin`): the ones whose loads failed
    /// since they last answered.
    origins: origin::Origins,
    /// The specification in force with its restore costs replaced by the
    /// measured ones where a tier has samples (quantised to an eighth of an
    /// octave, so that noise does not re-file the release order): what the
    /// load gain, the deficit and the release key read
    /// (`docs/explorations/budget-progressive-coarse-preload.md` §2, `R`).
    costed: spec::Specification,
    /// The copies that may be compressed in place, and the compressions
    /// in flight (CB9, [`compress`]).
    compress: compress::Compressions,
    /// The imagery crossfade's stacks: the drapes drawn meshes still wear
    /// under the ones they wear now, while those fade in (`fade`).
    fades: fade::Fades,
    /// The time of the last step whose need moved the view
    /// (`NeedState::view_moved`): since when the camera is at rest, for the
    /// crossfade's start rule ([`FadeStart::rest`]).
    view_moved: Micros,
}

impl Budget {
    /// A budget running on `cfg`.
    pub fn new(cfg: BudgetConfig) -> Result<Self, ConfigError> {
        cfg.validate()?;
        let policy = cfg.policy;
        Ok(Budget {
            arena: state::Arena::new(cfg.pinned_level),
            cfg,
            pressure: Pressure::Normal,
            thermal: Thermal::Nominal,
            factor: (1, 1),
            events: Vec::new(),
            tiles: Default::default(),
            need: Default::default(),
            orphans: Vec::new(),
            orphans_now: Vec::new(),
            dependents: Vec::new(),
            imagery_prev: Default::default(),
            imagery_stood_in: Default::default(),
            imagery_short: Default::default(),
            short_sums: (0, 0),
            level_since: Default::default(),
            now: Micros::ZERO,
            held_last: Default::default(),
            ranked_last: Vec::new(),
            queue_clock: Default::default(),
            steps: 0,
            need_level: None,
            places: 0,
            delivered_bytes: Bytes::ZERO,
            envelope: regulator::Envelope::default(),
            ahead: PerClass::splat(Bytes::ZERO),
            upload_rate: inputs::Ema::default(),
            down: Default::default(),
            scratch: Default::default(),
            compress: Default::default(),
            fades: Default::default(),
            view_moved: Micros::ZERO,
            recent: Default::default(),
            recent_horizon: Micros::ZERO,
            epochs: PerClass::splat(0),
            layer_epochs: Default::default(),
            recycle: false,
            next_gen: 1,
            last_now: None,
            reach_room: 0,
            scale: 1_000,
            scale_fine: 1_000_000_000,
            scale_hold: ScaleHold::Free,
            scale_descended: false,
            scale_quiet: 0,
            need_quiet: 0,
            pressure_relaxed: Pressure::Normal,
            relax_lifted: false,
            relax_at_hard: false,
            shedding: false,
            optional_in_way: false,
            ledger: Ledger::default(),
            in_flight: PerClass::splat(0),
            preloads_in_flight: PerClass::splat(0),
            preloads_loading: PerClass::splat(0),
            local_reads: 0,
            underflows: 0,
            fatal: None,
            pending: BudgetStats::default(),
            spec: spec::Specification::for_policy(policy),
            spec_next: None,
            smoothed: inputs::Smoothed::default(),
            measured_next: None,
            origins: Default::default(),
            troubled: Default::default(),
            costed: spec::Specification::for_policy(policy),
        })
        .map(|mut b: Budget| {
            let v = value::Valuation::of(&b.costed, b.cfg.pinned_level);
            b.arena.set_valuation(v);
            b.reach_room = b.reach_room_now(PerClass::splat(Bytes::ZERO));
            b
        })
    }

    /// The specification in force: the policy of the decider
    /// (`docs/explorations/budget-eviction-prefetch-spec.md` §3).
    pub fn specification(&self) -> &spec::Specification {
        &self.spec
    }

    /// How many ground tiles this device has room to keep ahead of the
    /// view, on the GPU and decoded in memory: where a host that lists the
    /// reachable floor stops, coarse levels first. Not a setting: what the
    /// present view leaves of the targets, at the size tiles are delivered
    /// at — it follows the device's memory, the pressure it is under, a
    /// retarget and the view itself, step after step. Asking for more than
    /// this would be asking for what cannot be kept.
    pub fn reach_room(&self) -> u32 {
        self.reach_room
    }

    /// Gives the decider another specification, from the next step on: the
    /// host's, chosen by its use context (ordinary navigation, an FPV
    /// flight, a film's plan), or a diagnostic override. Refused when
    /// invalid; the one in force stays. The host records it with the step
    /// (`BudgetEvent::Specify`), so a replay gives it back at the same step.
    pub fn specify(&mut self, s: spec::Specification) -> Result<(), spec::SpecError> {
        s.validate()?;
        self.spec_next = Some(s);
        Ok(())
    }

    /// What the host measured (the device's memory, each tier's cost), for
    /// the next step: smoothed by the budget, deterministically over the
    /// samples given (spec §4). The host records it with the step
    /// (`BudgetEvent::Measured`).
    pub fn measure(&mut self, m: inputs::Measured) {
        self.measured_next = Some(m);
    }

    /// The measured inputs, smoothed.
    pub fn smoothed(&self) -> &inputs::Smoothed {
        &self.smoothed
    }

    /// Takes in what the host gave since the last step: called first in a
    /// step, at its time.
    pub(crate) fn take_inputs(&mut self, now: Micros) {
        self.now = now;
        let respecified = self.spec_next.is_some();
        if let Some(s) = self.spec_next.take() {
            self.spec = s;
        }
        if let Some(m) = self.measured_next.take() {
            self.smoothed.take(&m, now);
        }
        let restore = self.restore_costs();
        if respecified || restore != self.costed.params.restore {
            self.costed = self.spec.clone();
            self.costed.params.restore = restore;
            let v = value::Valuation::of(&self.costed, self.cfg.pinned_level);
            let refiled = self.arena.set_valuation(v);
            self.walk(refiled);
            // The loads ahead are keyed by their gain, which these price.
            self.down.ahead_again();
            // And the deficit's dwell: a want waiting for it falls due at
            // another time.
            self.down.repriced();
        }
    }

    /// The restore costs in force: each tier's smoothed measurement for a
    /// resource of the reference size, where the tier has samples, else the
    /// specification's; quantised to three significant bits.
    pub fn restore_costs(&self) -> spec::RestoreCosts {
        let base = self.spec.params.restore;
        let size = self.spec.params.ref_bytes;
        let q = |m: Micros| {
            let bits = 64 - m.0.leading_zeros();
            Micros(if bits > 4 {
                m.0 & !((1u64 << (bits - 4)) - 1)
            } else {
                m.0
            })
        };
        let of = |t: &inputs::SmoothedTier, or: Micros| t.cost(size).map_or(or, q);
        let s = &self.smoothed;
        spec::RestoreCosts {
            decoded: base.decoded,
            // Nothing measures a derivation yet: the specification's.
            derived: base.derived,
            stored: of(&s.store, of(&s.http_cache, base.stored)),
            http_cache: of(&s.http_cache, base.http_cache),
            remote: of(&s.network, base.remote),
        }
    }

    /// The configuration.
    pub fn config(&self) -> &BudgetConfig {
        &self.cfg
    }

    /// The network loads in flight per class it runs on, before the
    /// thermal division: the specification's number where it asks one
    /// ([`spec::Params::max_in_flight`]), the profile's
    /// ([`BudgetConfig::max_in_flight`]) elsewhere.
    pub fn max_in_flight(&self) -> PerClass<u32> {
        self.spec.in_flight(&self.cfg.max_in_flight)
    }

    /// How many origins are down: their loads held to one probe at a time
    /// until one answers (`OriginBackoff`).
    pub fn origins_down(&self) -> usize {
        self.origins.down()
    }

    /// The GPU-held set by the progressive score
    /// (`docs/explorations/budget-progressive-coarse-preload.md` §7): its
    /// aggregates by level and distance band, and the lowest and highest
    /// scored copies outside the floor. A walk of the tracked resources:
    /// for a host's periodic report, never called by a step.
    pub fn held_report(&self) -> score::HeldReport {
        self.held_report_impl(false)
    }

    /// [`Budget::held_report`] with, in [`score::HeldReport::reservoir`], every
    /// resource the reservoir view shows: held, in flight, wanted. Read
    /// only; a host asks for it while the view is open, never in a step.
    pub fn reservoir_report(&self) -> score::HeldReport {
        self.held_report_impl(true)
    }

    /// Why the last step wanted `r`, if it did: the pose that wants it or
    /// the part of the present view's need it is
    /// ([`score::WantReason`]). Read only, for a report.
    pub fn want_reason(&self, r: ResourceId) -> Option<score::WantReason> {
        self.want_reason_impl(r)
    }

    /// The urgency the last step wanted `r` at, if it did — its want's, not
    /// the rank kept for a job ([`ResourceView::urgency`]): a resource in
    /// flight or on its way to the GPU has a want and no rank. Read only,
    /// for a report.
    pub fn want_urgency(&self, r: ResourceId) -> Option<Urgency> {
        self.wanted_urgency(r)
    }

    /// One decision step: applies the recorded arrivals, then decides.
    /// [`Budget::decide_into`] with a fresh `Decisions`.
    pub fn decide(&mut self, input: FrameInput<'_>) -> Decisions {
        let mut d = Decisions::default();
        self.decide_into(input, &mut d);
        d
    }

    /// One decision step, its decisions written into `out`: emptied first,
    /// its buffers kept — the lists, the plan's items and groups, the draw
    /// set's items, each overwritten in place. A host that hands the same
    /// `Decisions` to every step gives the step nothing to allocate for its
    /// output once they have grown to the view. The same decisions as
    /// [`Budget::decide`], bit for bit.
    pub fn decide_into(&mut self, input: FrameInput<'_>, out: &mut Decisions) {
        out.clear();
        self.step(input, out);
    }

    /// Applies the arrivals recorded since the last step now, at `now`, so
    /// that [`Budget::residency`] answers with them: the step's traversal
    /// then walks what this step's acknowledgements made drawable, rather
    /// than what the last step saw. The next [`Budget::decide`] — at the
    /// same `now` — decides exactly as if it had applied them itself, and
    /// reports them in its statistics.
    pub fn apply_arrivals(&mut self, now: Micros) {
        let mut st = std::mem::take(&mut self.pending);
        self.apply_events(now, &mut st);
        self.pending = st;
    }

    /// A load finished decoding; `cost` is the estimator's
    /// ([`cost`]), for the decoded copy, the GPU and staging.
    pub fn on_loaded(&mut self, r: ResourceId, gen: Generation, cost: cost::Cost) {
        self.events.push(Event::Loaded(r, gen, cost));
    }

    /// A load failed.
    pub fn on_failed(&mut self, r: ResourceId, gen: Generation, why: Failure) {
        self.events.push(Event::Failed(r, gen, why));
    }

    /// A local read found nothing despite a `Stored` hint: the resource
    /// degrades to a network fetch, once.
    pub fn on_store_miss(&mut self, r: ResourceId, gen: Generation) {
        self.events.push(Event::StoreMiss(r, gen));
    }

    /// The consumer uploaded a delivered resource; `actual` GPU bytes. Only
    /// from this acknowledgement on is the resource drawn.
    pub fn on_drawable(&mut self, r: ResourceId, gen: Generation, actual: Bytes) {
        self.events.push(Event::Drawable(r, gen, actual));
    }

    /// The consumer dropped a delivered resource without uploading it (an
    /// upload that failed): it stays undrawn, and is delivered again later.
    pub fn on_discarded(&mut self, r: ResourceId, gen: Generation) {
        self.events.push(Event::Discarded(r, gen));
    }

    /// The consumer compressed `r` of generation `gen` in place, as
    /// [`Decisions::compress`] asked, and it now holds `actual` bytes — the
    /// RGBA8 copy released. `actual` no less than what it held is a
    /// compression the consumer could not do: held as it is, never asked
    /// again (CB9).
    pub fn on_compressed(&mut self, r: ResourceId, gen: Generation, actual: Bytes) {
        self.events.push(Event::Compressed(r, gen, actual));
    }

    /// The content of `class` changed upstream (imagery epoch, radiometric
    /// or source update): every resident resource of the class — of
    /// `layer` only, for a drape layer's update (D-A4) — is refreshed at the
    /// lowest urgency, new before old, without a hole.
    ///
    /// Everything else of the old content goes, from the next step: its
    /// loads in flight are cancelled, its decoded copies released, and its
    /// GPU copies not drawn (nor in a swap, nor of the floor) evicted. Only
    /// what is on screen keeps the old content, until its refresh is
    /// drawable.
    pub fn new_epoch(&mut self, class: Class, layer: Option<LayerId>) {
        match (class, layer) {
            (Class::Drape, Some(l)) => *self.layer_epochs.entry(l).or_insert(0) += 1,
            _ => self.epochs[class] += 1,
        }
        self.recycle = true;
        // Every copy's freshness moved: the next step reads it again.
        self.down.everything_again();
    }

    /// The platform's memory signal; takes effect at the next step.
    pub fn set_pressure(&mut self, p: Pressure) {
        self.pressure = p;
        self.scale_hold = ScaleHold::Free;
    }

    /// The imagery crossfade's duration from the next step on (a host's
    /// setting changed while the session runs). The fades running keep
    /// their start and take the new duration; at zero they are drawn ended
    /// at once and no other starts. A duration that never ends is not
    /// taken.
    pub fn set_imagery_fade(&mut self, duration: Micros) {
        if duration < Micros::NEVER {
            self.cfg.imagery_fade = duration;
        }
    }

    /// Re-derives every class's target, overflow and hard limit, and the
    /// decoded tier's target, from a new total, keeping the configured
    /// split: the host calls it when the
    /// platform's available memory changes (`os_proc_available_memory`,
    /// `VK_EXT_memory_budget`, an Android `onTrimMemory` level, a browser's
    /// device-memory hint). The budget itself knows no platform. Takes effect
    /// at the next step.
    pub fn retarget(&mut self, total: Bytes) {
        // The device's whole: the pool's hard limit once, and the hard
        // limits of the classes outside it.
        let pool = self.cfg.pool;
        let outside = self
            .cfg
            .hard_limit
            .iter()
            .filter(|(c, _)| !pool.holds(*c))
            .fold(Bytes::ZERO, |a, (_, b)| a.plus(b));
        let pooled = Class::ALL.iter().any(|c| pool.holds(*c));
        let den = if pooled {
            outside.plus(pool.hard_limit)
        } else {
            outside
        }
        .0
        .max(1);
        self.factor = (total.0, den);
        self.scale_hold = ScaleHold::Free;
    }

    /// What the executor holds of `class`'s memory outside any resource
    /// from now on ([`BudgetConfig::reserved`]): its encoder's scratch, which
    /// a consumer that changes how it holds imagery under a running session
    /// takes or lets go of. Replaces what was reserved; off the limits from
    /// the next step. More than the class's hard limit is refused, and what
    /// was reserved is kept.
    pub fn reserve(&mut self, class: Class, bytes: Bytes) -> Result<(), ConfigError> {
        if bytes > self.cfg.hard_limit[class] {
            return Err(ConfigError::Reserved(class));
        }
        self.cfg.reserved[class] = bytes;
        self.scale_hold = ScaleHold::Free;
        Ok(())
    }

    /// What the consumer's frame holds beyond the attachments every frame
    /// has, from now on ([`BudgetConfig::frame_reserved`]): the local
    /// tone's scene and grid, sent again when the surface changes size.
    /// Replaces what was reserved; off the pool's limits from the next
    /// step. More than the pool's hard limit is refused, and what was
    /// reserved is kept.
    pub fn reserve_frame(&mut self, bytes: Bytes) -> Result<(), ConfigError> {
        if bytes > self.cfg.pool.hard_limit {
            return Err(ConfigError::FrameReserved);
        }
        self.cfg.frame_reserved = bytes;
        self.scale_hold = ScaleHold::Free;
        Ok(())
    }

    /// Whether the device struggles, so that the optional classes
    /// ([`Class::is_optional`]: the procedural sea) are shed: no resource
    /// of theirs is wanted, drawn or protected, and the sweep takes them
    /// first. It does under a memory signal (any [`Pressure`] but
    /// `Normal`), a hot device ([`Thermal::Serious`] and over), a level of
    /// detail relaxed (the scale over 1.0), at a hard limit of a class the
    /// scene needs, and when a delivery of such a class waited on the
    /// optional bytes alone. They come back when it eases. A batch sheds
    /// nothing: it wants no optional resource.
    pub fn sheds_optional(&self) -> bool {
        self.cfg.policy == Policy::Interactive
            && (self.pressure != Pressure::Normal
                || self.thermal >= Thermal::Serious
                || self.scale > 1_000
                || self.relax_at_hard
                || self.optional_in_way)
    }

    /// The platform's thermal state; takes effect at the next step.
    pub fn set_thermal(&mut self, t: Thermal) {
        self.thermal = t;
        self.scale_hold = ScaleHold::Free;
    }

    /// Batch, between frames: lets go of what the last step did not need,
    /// in eviction order, until the GPU and the decoded tier each hold at
    /// most `target` bytes. Each resource let go is let go whole, both its
    /// copies: a batch's decoded target is unbounded, so a copy left there
    /// would never go, and an in-process consumer's copy is the allocation
    /// the decoded one shares. Deterministic.
    pub fn release_beyond(&mut self, target: Bytes) -> Released {
        self.release_beyond_impl(target)
    }

    /// Lets go of what the budget holds of source `tag` (a composite's
    /// sources tag their tiles, [`TileId::tag`]) that the last step did not
    /// want: both copies of each resource, whole, as
    /// [`release_beyond`](Self::release_beyond) does. For a source that left
    /// the scene, once its tiles have left the need: its GPU copies are the
    /// consumer's to drop (announced as `Evict`) at once, rather than
    /// waiting for the pool to need their room. Deterministic.
    pub fn release_source(&mut self, tag: u8) -> Released {
        self.release_source_impl(tag)
    }

    /// Lets go of every copy of `class` outside transit, both copies of
    /// each resource, whole, whatever wanted or wore it: for a host that
    /// stops drawing an optional class (the procedural sea), so that none
    /// waits for the pool to need its room. Its GPU copies are the
    /// consumer's to drop (announced as `Evict`) at once; the next step
    /// wears none, and wants none once the need asks for none. A drape let
    /// go of takes its sea. Deterministic.
    pub fn release_class(&mut self, class: Class) -> Released {
        self.release_class_impl(class)
    }

    /// Whether the budget tracks any resource of source `tag`: a load in
    /// flight, a copy, or a slot kept for its failures. A source's tag is
    /// given to another only once none is left, so that no id of the old
    /// source ever names a tile of the new one.
    pub fn tracks_source(&self, tag: u8) -> bool {
        self.arena
            .iter()
            .any(|s| self.arena.id(s).tile().tag() == tag)
    }

    /// The traversal's residency: drawable (Interactive) or loaded (Batch).
    pub fn residency(&self) -> ResidencyView<'_> {
        ResidencyView { budget: self }
    }

    /// One resource's state, if the budget tracks it.
    pub fn resource(&self, r: ResourceId) -> Option<ResourceView> {
        self.view(r)
    }

    /// The ledger.
    pub fn ledger(&self) -> Ledger {
        self.ledger
    }

    /// Recomputes the ledger from the resource states and compares.
    pub fn audit(&self) -> Result<(), AuditError> {
        self.audit_impl()
    }

    /// How many resources the budget tracks.
    pub fn tracked(&self) -> usize {
        self.arena.len()
    }

    /// How many resources the budget has room to track before its state
    /// grows. The room follows the tracked set: it grows with it, and is
    /// given back once the set stayed under a quarter of it for about a
    /// second (then twice the set).
    pub fn tracked_room(&self) -> usize {
        self.arena.room()
    }

    /// The whole internal state, in a canonical form: for the tests that
    /// compare it against a reference step by step. Not part of the API.
    #[doc(hidden)]
    pub fn snapshot(&self) -> snapshot::Snapshot {
        let a = &self.arena;
        // The sets a step keeps, as the marks on their members' slots.
        let marked = |m: state::Mark| -> Vec<ResourceId> {
            let mut v: Vec<ResourceId> = a
                .iter()
                .filter(|&s| a.marked(s, m))
                .map(|s| a.id(s))
                .collect();
            v.sort_unstable();
            v
        };
        let mut resources: Vec<snapshot::ResourceSnapshot> = a
            .iter()
            .map(|s| {
                let id = a.id(s);
                let (level, distance, last_needed) = a.order_fields(s);
                let c = a.cold(s);
                snapshot::ResourceSnapshot {
                    id,
                    class: a.class(s),
                    level,
                    distance,
                    last_needed,
                    first_wanted: c.first_wanted(),
                    unneeded_since: c.unneeded_since(),
                    load: match a.load(s) {
                        state::Load::Idle => None,
                        state::Load::Loading {
                            gen,
                            source,
                            started,
                            epoch,
                        } => Some((gen, source, started, epoch)),
                    },
                    cpu: a
                        .cpu(s)
                        .map(|c| (c.gen, c.cost, c.epoch, c.delivered_before)),
                    transit: a.transit(s).map(|t| (t.gen, t.cost, t.epoch)),
                    gpu: a.gpu(s).map(|g| (g.gen, g.bytes, g.epoch)),
                    presence: c.presence,
                    store_missed: c.store_missed,
                    failures: c.failures,
                    retry_at: c.retry_at,
                    discards: c.discards.into(),
                    deliver_after: c.deliver_after,
                    urgency: a.urgency(s),
                    priority: a.priority(s).map(|p| p.key(id)),
                }
            })
            .collect();
        resources.sort_unstable_by_key(|r| r.id);
        snapshot::Snapshot {
            resources,
            tiles: self
                .tiles
                .iter()
                .map(|(t, i)| (*t, i.parent(), i.level, i.rect().map(snapshot::rect_bits)))
                .collect(),
            imagery_prev: self
                .imagery_prev
                .iter()
                .map(|(k, v)| (*k, v.level))
                .collect(),
            imagery_stood_in: self
                .imagery_stood_in
                .iter()
                .map(|(k, v)| (*k, *v))
                .collect(),
            held_last: self.held_last.keys().copied().collect(),
            drawn_last: marked(state::Mark::Drawn),
            worn_last: self
                .down
                .items()
                .flat_map(|(m, i)| i.drapes().map(move |d| (*m, *d)))
                .collect(),
            swap_last: marked(state::Mark::Swap),
            chain_last: marked(state::Mark::Chain),
            active: {
                let mut v: Vec<ResourceId> = a.active().iter().map(|s| a.id(*s)).collect();
                v.sort_unstable();
                v
            },
            floor_set: marked(state::Mark::FloorSet),
            ranked_last: self.ranked_last.clone(),
            // Every resource wanted or drawn, tracked or not: the marks are
            // on tracked slots only.
            wanted_last: {
                let mut w: Vec<ResourceId> = self
                    .down
                    .wanted()
                    .chain(marked(state::Mark::Drawn))
                    .collect();
                w.sort_unstable();
                w.dedup();
                w
            },
            recent: self
                .recent
                .iter()
                .filter(|(_, t)| **t >= self.recent_horizon)
                .map(|(k, v)| (*k, *v))
                .collect(),
            epochs: self.epochs,
            layer_epochs: self.layer_epochs.iter().map(|(k, v)| (*k, *v)).collect(),
            next_gen: self.next_gen,
            last_now: self.last_now,
            scale: self.scale,
            scale_fine: self.scale_fine,
            scale_hold: self.scale_hold,
            scale_descended: self.scale_descended,
            scale_quiet: self.scale_quiet,
            need_quiet: self.need_quiet,
            ledger: self.ledger,
            in_flight: self.in_flight,
            local_reads: self.local_reads,
            underflows: self.underflows,
            fatal: self.fatal.clone(),
            pending: self.pending.clone(),
            pressure: self.pressure,
            thermal: self.thermal,
            factor: self.factor,
            steps: self.steps,
            events: self.events.len(),
        }
    }

    /// Takes the arena out, an empty one in its place, for a test to drop
    /// it under a counting allocator: the heap the arena alone holds.
    /// Leaves the budget unusable for decisions; measurement only.
    #[doc(hidden)]
    pub fn take_arena_to_measure(&mut self) -> Box<dyn std::any::Any> {
        let empty = state::Arena::new(self.cfg.pinned_level);
        Box::new(std::mem::replace(&mut self.arena, empty))
    }

    /// Drops the buffers a step reuses from one step to the next, which
    /// have grown to the size of the view: a host freeing memory (sent to
    /// the background) can give them back; the next step grows them again.
    /// Decides nothing.
    pub fn release_scratch(&mut self) {
        self.scratch = Default::default();
        self.need.release_scratch();
        self.down.release_scratch();
        // The drape levels' blocks, kept near half full through removals,
        // packed again: the room a shrunk view no longer needs given back.
        self.imagery_prev.compact();
        self.imagery_stood_in.compact();
        self.imagery_short.compact();
        self.level_since.compact();
    }
}

/// The residency the traversal reads.
#[derive(Clone, Copy, Debug)]
pub struct ResidencyView<'a> {
    budget: &'a Budget,
}

impl ResidencyView<'_> {
    /// Whether the traversal may treat `tile` as resident: its mesh is
    /// drawable (Interactive), or loaded (Batch).
    pub fn resident(&self, tile: TileId) -> bool {
        match self.budget.cfg.policy {
            Policy::Interactive => self.drawable(tile),
            Policy::Batch => self.loaded(tile),
        }
    }

    /// Whether `tile`'s mesh is on the GPU, acknowledged.
    pub fn drawable(&self, tile: TileId) -> bool {
        let a = &self.budget.arena;
        a.find(ResourceId::Mesh(tile)).is_some_and(|s| a.has_gpu(s))
    }

    /// Whether `tile`'s mesh is decoded or on the GPU.
    pub fn loaded(&self, tile: TileId) -> bool {
        let a = &self.budget.arena;
        a.find(ResourceId::Mesh(tile))
            .is_some_and(|s| a.has_gpu(s) || a.has_cpu(s))
    }
}
