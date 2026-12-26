// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! [`BudgetStats`]: one step's numbers, the raw material of the
//! `BudgetObserver` (JSONL and `/metrics`) and of the device audits: bytes per
//! class against the target, cancel/complete ratio, latency histogram,
//! duplicates in flight, holes, underdraped tiles, convergence.

use super::tier::Source;
use super::types::{Bytes, Failure, PerClass};

/// Buckets of the load-latency histogram: bucket `i` counts loads that took
/// `[2^(i-1), 2^i)` milliseconds (bucket 0: under 1 ms; the last: the rest).
pub const LATENCY_BUCKETS: usize = 18;

/// Span of the imagery-over-terrain histogram: index `gap + 8`, clamped.
pub const GAP_BUCKETS: usize = 17;

/// Levels the per-level breakdowns keep (`0..LEVELS`); a deeper level is
/// counted in the last, as `tuile-core`'s per-level series fold theirs.
pub const LEVELS: usize = 25;

/// The slot of `level` in a per-level breakdown: itself, or the last.
pub fn level_index(level: u32) -> usize {
    usize::try_from(level).map_or(LEVELS - 1, |l| l.min(LEVELS - 1))
}

crate::labelled::labelled! {
    /// Why a load or a delivery was cancelled.
    pub enum CancelReason {
        /// Out of every need, its network slot or its delivery credit given
        /// to a load or a delivery of the present need that waited for one
        /// (I5) — a load's once it is expected to finish later than the
        /// one waiting: the exchange, never a timer.
        Exchanged => "exchanged",
        /// Unanswered past the load timeout (§11.3).
        Timeout => "timeout",
        /// Its slot taken by urgent work (§11.3).
        Preempted => "preempted",
    }
}

/// What raised the level-of-detail scale, or kept it from coming down, at
/// a step (`BudgetStats::scale_cause`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleCause {
    /// The present need displaced the present need on the GPU.
    Strained,
    /// A class's protected bytes over its target and overflow.
    ProtectedOver,
    /// The pool's protected bytes over its target and overflow.
    PoolOver,
    /// A class at its hard limit less its reserve.
    AtHard,
    /// An urgent delivery held back for room.
    Blocked,
    /// Not raised, but kept from coming down: what is protected fits the
    /// targets, not the line under them (the target less the envelope's
    /// reserve of the present need's pending work).
    Envelope,
}

impl ScaleCause {
    /// Every cause, in bit order.
    pub const ALL: [ScaleCause; 6] = [
        ScaleCause::Strained,
        ScaleCause::ProtectedOver,
        ScaleCause::PoolOver,
        ScaleCause::AtHard,
        ScaleCause::Blocked,
        ScaleCause::Envelope,
    ];

    /// Its bit in `BudgetStats::scale_cause`.
    pub fn bit(self) -> u8 {
        1 << self as u8
    }
}

crate::labelled::labelled! {
    /// Why a GPU copy was evicted.
    pub enum EvictReason {
        /// The sweep to the low watermark.
        Sweep => "sweep",
        /// The sweep, under a memory signal.
        Pressure => "pressure",
        /// Room made for a delivery (admission preempts lower-value residents).
        Admission => "admission",
        /// Gone with the resource it is derived from (a drape's sea).
        Dependent => "dependent",
    }
}

/// One step's statistics per level ([`level_index`]), per class: the
/// copies held, what is drawn and wanted, the loads going and waiting, and
/// this step's starts, completions, wasted starts and releases. The loads
/// are counted by what they are for ([`LoadKind`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LevelStats {
    /// GPU copies (drawable).
    pub gpu_tiles: PerClass<[u32; LEVELS]>,
    /// Decoded copies, and their bytes.
    pub decoded_tiles: PerClass<[u32; LEVELS]>,
    pub decoded: PerClass<[Bytes; LEVELS]>,
    /// Drawn: meshes at their level, drapes worn at theirs.
    pub drawn: PerClass<[u32; LEVELS]>,
    /// Selected: meshes wanted on screen, at their level; for each layer
    /// they wear, the drape level the selection chose for them.
    pub selected: PerClass<[u32; LEVELS]>,
    /// Under their need: wanted meshes drawn by an ancestor, at the wanted
    /// level; exactly drawn tiles wearing a drape under the level needed,
    /// in the drape class at the tile's level.
    pub under_need: PerClass<[u32; LEVELS]>,
    /// The tiles of `under_need`, by why each waits
    /// ([`crate::blocked::Blocked`]'s index): a level's reasons sum to its
    /// `under_need`.
    pub blocked: PerClass<[[u32; crate::blocked::BLOCKED]; LEVELS]>,
    /// The age of the oldest of them, by reason, milliseconds since the
    /// step it first fell under its need (0 when none).
    pub blocked_oldest_ms: PerClass<[[u32; crate::blocked::BLOCKED]; LEVELS]>,
    /// Loads in flight and loads ranked but not started, need and prefetch.
    pub in_flight: PerClass<[[u32; LoadKind::COUNT]; LEVELS]>,
    pub queued: PerClass<[[u32; LoadKind::COUNT]; LEVELS]>,
    /// This step's loads started, completed, cancelled unneeded (wasted),
    /// and decoded copies released.
    pub starts: PerClass<[u32; LEVELS]>,
    pub completions: PerClass<[u32; LEVELS]>,
    pub wasted: PerClass<[u32; LEVELS]>,
    pub releases: PerClass<[u32; LEVELS]>,
}

/// The imagery layers a breakdown names, the last standing for every
/// layer from it on.
pub const LAYERS: usize = 4;

/// The slot of `layer` in a per-layer breakdown: itself, or the last.
pub fn layer_index(layer: crate::types::LayerId) -> usize {
    usize::from(layer.0).min(LAYERS - 1)
}

/// One step's drapes per imagery layer ([`layer_index`]): what is held and
/// drawn, and how its loads went — a request is a load started, by where
/// it reads from ([`Source`]); a RAM hit is a delivery of a decoded copy
/// kept from before, which no load had to make.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerStats {
    /// GPU copies, and their bytes.
    pub gpu_tiles: [u32; LAYERS],
    pub gpu_bytes: [Bytes; LAYERS],
    /// Drapes worn by the meshes drawn.
    pub drawn: [u32; LAYERS],
    /// Loads in flight.
    pub in_flight: [u32; LAYERS],
    /// This step's requests by source, RAM hits, completions and failures.
    pub requests: [[u32; Source::COUNT]; LAYERS],
    pub ram_hits: [u32; LAYERS],
    pub completions: [u32; LAYERS],
    pub failures: [u32; LAYERS],
}

crate::labelled::labelled! {
    /// What a load is for: see [`LevelStats`].
    pub enum LoadKind {
        /// A load the picture waits on: the floor, a hole, a blocker, a
        /// drawn tile's drape.
        Need => "need",
        /// A pose's candidate, a preloaded ancestor or a refresh.
        Prefetch => "prefetch",
    }
}

impl LoadKind {
    /// The kind of a load at `urgency`.
    pub fn of(urgency: Option<crate::priority::Urgency>) -> Self {
        use crate::priority::Urgency;
        match urgency {
            Some(Urgency::Floor | Urgency::Hole | Urgency::Blocker | Urgency::Drape) => {
                LoadKind::Need
            }
            _ => LoadKind::Prefetch,
        }
    }

    /// The kind of a load the picture waits on (`need`), or not.
    pub const fn needed(need: bool) -> Self {
        if need {
            LoadKind::Need
        } else {
            LoadKind::Prefetch
        }
    }
}

crate::labelled::labelled! {
    /// What an epoch's change lets go of its old content
    /// ([`BudgetStats::recycled`]).
    pub enum Recycled {
        /// A load cancelled.
        Load => "load",
        /// A GPU copy evicted.
        Gpu => "gpu",
        /// A decoded copy released.
        Decoded => "decoded",
    }
}

crate::labelled::labelled! {
    /// A pass of the step, in the step's order: what
    /// [`BudgetStats::work_by_pass`] splits the step's work by.
    pub enum Pass {
        /// The recorded events applied, and the need read.
        Need => "need",
        /// What the changes read again: the drape levels, the selection, the
        /// draw set, the wants.
        Downstream => "downstream",
        /// The fades' firm marks on the arena: one per drape whose ramp
        /// started or ended ([`BudgetStats::firm_moves`]).
        Firm => "firm",
        /// The marks: what is needed now, the swap and chain sets.
        Mark => "mark",
        /// The loads and deliveries cancelled, and what an epoch left behind.
        Cancel => "cancel",
        /// The work ranked, and the present need's envelope.
        Rank => "rank",
        /// The loads started.
        Start => "start",
        /// The decoded copies delivered.
        Deliver => "deliver",
        /// The upload plan.
        Plan => "plan",
        /// The copies compressed.
        Compress => "compress",
        /// The GPU copies evicted and the decoded copies released.
        Evict => "evict",
        /// The level of detail relaxed, and whether the view converged.
        Relax => "relax",
        /// The bookkeeping for the next step.
        Prune => "prune",
        /// The statistics by level.
        Levels => "levels",
        /// The step's other statistics.
        Stats => "stats",
        /// What the kept maps spent keeping their order ([`KeptMap`]).
        Upkeep => "upkeep",
    }
}

crate::labelled::labelled! {
    /// A map the budget keeps in order from one step to the next: what
    /// [`BudgetStats::upkeep_by_map`] splits the upkeep by. The need's tiles
    /// and the last holders, the arena's, the need's own, then the
    /// downstream's, in the order it keeps them.
    pub enum KeptMap {
        /// The tiles the budget tracks.
        Tiles => "tiles",
        /// The tiles held at the last step.
        Held => "held",
        /// The arena's copies in transit.
        Transit => "transit",
        /// The arena's loads.
        Load => "load",
        /// The arena's ranks.
        Ranks => "ranks",
        /// The arena's copies held ahead of the view.
        HeldAhead => "held_ahead",
        /// The need: its tiles and the camera's reach.
        Need => "need",
        /// The selection's counts by depth.
        Sums => "sums",
        /// The same, of a selection capped to the floor.
        CappedSums => "capped_sums",
        /// The tiles whose drape levels asked the presence index.
        LevelsFar => "levels_far",
        /// The tiles whose drape levels moved.
        LevelsMoved => "levels_moved",
        /// The tiles drawn by the finer tiles they held.
        Coarsening => "coarsening",
        /// The same, of a selection capped to the floor.
        CappedCoarsening => "capped_coarsening",
        /// The wanted resources with work the step ranks.
        Jobs => "jobs",
        /// The work ahead of the view, in the order it goes.
        Ahead => "ahead",
        /// What the view waits on in flight or in transit.
        Inflight => "inflight",
        /// The selections not drawn as themselves, by tile.
        Entries => "entries",
        /// Every selection, by the mesh that serves it.
        Contrib => "contrib",
        /// The floor tiles the need lists.
        Floor => "floor",
        /// Each drawn tile's selection.
        Sel => "sel",
        /// What each unit read of other tiles.
        Reach => "reach",
        /// The same by tile: who reads what.
        Readers => "readers",
        /// The draw set, by mesh.
        Items => "items",
        /// The drapes worn.
        Worn => "worn",
        /// The wants the tiles put.
        Wants => "wants",
        /// The refreshes of drawn content.
        Refresh => "refresh",
        /// The resources waiting on a time.
        Waiting => "waiting",
        /// The held tiles whose ancestry is walked geometrically.
        HeldRegular => "held_regular",
        /// The other held tiles.
        HeldIrregular => "held_irregular",
        /// The empty slots a prune kept.
        KeptEmpty => "kept_empty",
        /// Each tile's tracked children.
        Kids => "kids",
        /// The tiles whose wants read the deficit's dwell or the shedding
        /// of the optional classes.
        WantReaders => "want_readers",
    }
}

/// What the kept maps spent keeping their order, by map: each component
/// that keeps maps files its own under their names.
#[derive(Debug, Default)]
pub(crate) struct Upkeep([u64; KeptMap::COUNT]);

impl Upkeep {
    /// Files `spent` under `map`.
    pub(crate) fn file(&mut self, map: KeptMap, spent: u64) {
        let at = &mut self.0[map.index()];
        *at = at.saturating_add(spent);
    }

    /// What was filed, by map.
    pub(crate) fn by_map(&self) -> [u64; KeptMap::COUNT] {
        self.0
    }
}

/// One step's statistics. Counters count this step only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BudgetStats {
    /// GPU bytes per class (drawable plus in transit).
    pub gpu: PerClass<Bytes>,
    /// The protected part of `gpu`.
    pub protected: PerClass<Bytes>,
    /// The effective target per class, after pressure.
    pub target: PerClass<Bytes>,
    /// The effective overflow per class, after pressure.
    pub overflow: PerClass<Bytes>,
    /// The effective hard limit per class, after `retarget`.
    pub hard_limit: PerClass<Bytes>,
    /// The part of `gpu` in transit to the GPU (delivered, not yet
    /// acknowledged), per class.
    pub transit: PerClass<Bytes>,
    /// Of `transit`, what an encode on the GPU holds beside the blocks until
    /// it has run (`Cost::transient`), per class: zero without compression.
    pub transient: PerClass<Bytes>,
    /// What the copies in transit cross in (`Cost::transfer`), per class:
    /// their resident bytes without compression.
    pub transfer: PerClass<Bytes>,
    /// The drawable part of `gpu` (`gpu` less `transit`), per class, by the
    /// level the budget files each resource at ([`level_index`]). Kept as
    /// the copies come and go, never summed over the resources.
    pub drawable_by_level: PerClass<[Bytes; LEVELS]>,
    /// `transit`, per class, by level.
    pub transit_by_level: PerClass<[Bytes; LEVELS]>,
    /// Loads started per class, from a local store (`[0]`) or the network
    /// (`[1]`).
    pub starts: PerClass<[u32; Source::COUNT]>,
    /// Loads started, then cancelled for leaving the need before they were
    /// delivered (P2.2).
    pub wasted_starts: PerClass<u32>,
    /// Stored resources left unstarted while a lower-priority network load
    /// started (must be 0, I15).
    pub local_waits: u32,
    /// Cancels by reason, in [`CancelReason::ALL`]'s order.
    pub cancels: [u32; CancelReason::COUNT],
    /// GPU evictions per class, by reason in [`EvictReason::ALL`]'s order.
    pub evictions: PerClass<[u32; EvictReason::COUNT]>,
    /// The same evictions per class, by the evicted resource's level.
    pub evictions_by_level: PerClass<[u32; LEVELS]>,
    /// The progressive score's step numbers: preloads in flight and
    /// evictions by level and distance band, and its parameters. Not in
    /// [`BudgetStats::digest`].
    pub score: crate::score::ScoreStats,
    /// The compression in place (CB9): what was decided and acknowledged,
    /// and what waits.
    pub compress: crate::compress::CompressStats,
    /// The step per level, per class: what the budget window and the
    /// telemetry's per-level series read.
    pub levels: LevelStats,
    /// The step's drapes per imagery layer: as `levels`.
    pub layers: LayerStats,
    /// What an epoch's change let go of its old content, per class
    /// ([`Recycled`]) — also counted in `cancelled`, `evicted` and
    /// `released`, outside the reasons above.
    pub recycled: PerClass<[u32; Recycled::COUNT]>,
    /// Decoded copies released per class.
    pub releases: PerClass<u32>,
    /// Failures per class, transient (`[0]`) and permanent (`[1]`).
    pub failures: PerClass<[u32; Failure::COUNT]>,
    /// Acknowledgements more than 5 % off their estimate, per class.
    pub drift_exceeded: PerClass<u32>,
    /// Acknowledgements of an encode that fell back to the form it crossed
    /// in (`Cost::is_fallback`), per class: charged as held, not drift.
    pub fallbacks: PerClass<u32>,
    /// The deepest climb this step from a wanted tile to the ancestor that
    /// stands for it, in levels (P2, P4.1).
    pub fallback_depth_max: u32,
    /// Resources the step visited: need entries, wants, ranked work and
    /// tracked entries scanned. Deterministic: P6.4's work counter.
    pub work: u32,
    /// [`Self::work`] by the pass of the step that did it, in the step's
    /// order ([`Pass`]): their sum is `work`.
    pub work_by_pass: [u32; Pass::COUNT],
    /// The `upkeep` pass by the kept map that spent it ([`KeptMap`]):
    /// what each paid to keep its order, this step and on the events
    /// applied since the last.
    pub upkeep_by_map: [u32; KeptMap::COUNT],
    /// Draped tiles whose imagery level moved this step (or the level its
    /// hysteresis carries under a stand-in): a change the need
    /// did not name (the level follows the footprint, the scale, what the
    /// local tiers hold), whose tiles the next step reads again (the
    /// hysteresis reads the last level). A count of work, as `work` is:
    /// out of the recorded reference's digest.
    pub levels_moved: u32,
    /// Decoded CPU bytes held.
    pub decoded: Bytes,
    /// Bytes delivered and not yet acknowledged.
    pub in_transit: Bytes,
    /// The LOD relaxation, thousandths.
    pub sse_scale_milli: u32,
    /// Loads started over the network.
    pub started_network: u32,
    /// Loads started from a local store.
    pub started_local: u32,
    /// Loads cancelled.
    pub cancelled: u32,
    /// Loads completed (fresh generation).
    pub completed: u32,
    /// Results discarded because their generation was stale.
    pub stale: u32,
    /// Resources delivered.
    pub delivered: u32,
    /// GPU copies evicted.
    pub evicted: u32,
    /// Decoded copies released.
    pub released: u32,
    /// Loads failed.
    pub failed: u32,
    /// Local reads that missed after a positive presence hint.
    pub store_misses: u32,
    /// Network bytes avoided by local tiers this step.
    pub network_bytes_avoided: Bytes,
    /// Resources fetched again from the network within 10 s of their
    /// eviction (what I14 forbids in spirit).
    pub thrash: u32,
    /// Resources read again from a local store within 10 s of their
    /// eviction: the eviction demoted them to the Stored tier.
    pub rereads: u32,
    /// Entries of the bounded wish list.
    pub heap_len: u32,
    /// Network loads in flight per class.
    pub in_flight: PerClass<u32>,
    /// Local reads in flight.
    pub local_reads: u32,
    /// Resources with more than one load in flight (must be 0).
    pub duplicates_in_flight: u32,
    /// Resources the budget tracks (bounded state).
    pub tracked: u32,
    /// Wanted tiles drawn as themselves.
    pub exact: u32,
    /// Finer meshes kept for a wanted coarser tile.
    pub held: u32,
    /// Wanted tiles standing on an ancestor.
    pub fallback: u32,
    /// Wanted ground tiles with nothing to draw (must be 0 once the floor is
    /// in). A 3D Tiles tile not drawn yet is not lost: the ground under it is
    /// drawn.
    pub lost: u32,
    /// Drawn items whose tiles ask for imagery and that do not wear a
    /// drawable drape for every layer they need, own or ancestor's (must be
    /// 0: bare ground is black ground, I1 as extended by D-A1).
    pub bare: u32,
    /// The floor is in: every floor tile the need lists has its mesh and,
    /// for every layer it wears, its floor drape drawable (P1.1).
    pub floor_in: bool,
    /// Drawn tiles whose drape is more than one level from their need.
    pub underdraped: u32,
    /// The preload envelope this step (`regulator`, E2): the bytes and the
    /// network slots each class reserved for the present need.
    pub envelope: PerClass<Bytes>,
    pub envelope_slots: PerClass<u32>,
    /// Drawn tiles per imagery-minus-terrain level gap (`gap + 8`).
    pub imagery_over_terrain: [u32; GAP_BUCKETS],
    /// Load latencies of the loads completed this step.
    pub latency_ms: [u32; LATENCY_BUCKETS],
    /// Need entries with a non-finite float.
    pub rejected_inputs: u32,
    /// Every wanted tile drawn exactly with its needed drape, and no work
    /// left for the view.
    pub converged: bool,
    /// Tiles whose wants were read again this step because a deficit want
    /// fell due (`docs/explorations/budget-eviction-prefetch-spec.md`
    /// §5.3): time-driven events, like a load's timeout. Not in
    /// [`BudgetStats::digest`].
    pub rewants: u32,
    /// Tiles whose wants were read again this step because the pressure
    /// moved to or from [`Pressure::Normal`](crate::Pressure::Normal): the
    /// tiles whose wants read it (a drape worn finer than its need). Zero on
    /// a change between two pressures under `Normal`, and on a step that
    /// reads every tile anyway. An instrument of the work bound (P6.4):
    /// what a change of pressure costs. Not in [`BudgetStats::digest`].
    pub reread_pressure: u32,
    /// Tiles whose wants were read again this step because the restore cost
    /// pricing the deficit's dwell moved: the tiles with a deficit want.
    /// Not in [`BudgetStats::digest`].
    pub reread_price: u32,
    /// Tiles whose wants were read again this step because the shedding of
    /// the optional classes moved: the tiles with water. Not in
    /// [`BudgetStats::digest`].
    pub reread_shed: u32,
    /// Why the level-of-detail scale rose or could not come down this
    /// step: [`ScaleCause`]'s bits, 0 when nothing held it. An instrument
    /// of the relaxation (which state of the step coarsens the view). Not
    /// in [`BudgetStats::digest`].
    pub scale_cause: u8,
    /// The quality deficit: what is drawn against what the step needs
    /// (`docs/explorations/budget-eviction-prefetch-spec.md` §1). Not in
    /// [`BudgetStats::digest`]: a measure of the decisions, not one.
    pub deficit: Deficit,
    /// The imagery crossfade (`docs/explorations/imagery-crossfade.md`):
    /// the stacks of drawn meshes with a drape still under the one they
    /// wear, after the step. Not in [`BudgetStats::digest`].
    pub fading: u32,
    /// The bytes of the drapes under a fade that nothing else draws: the
    /// crossfade's transient, resident in the drape class, released once
    /// the fade is over. Not in [`BudgetStats::digest`].
    pub fading_bytes: Bytes,
    /// Crossfades started this step. Not in [`BudgetStats::digest`].
    pub fades_started: u32,
    /// Crossfades cut short this step because the budget was pressed: the
    /// drape under each let go, the picture at the drape worn. Not in
    /// [`BudgetStats::digest`].
    pub fades_yielded: u32,
    /// Drawn meshes whose drape of a layer changed this step, the mesh
    /// drawn before and after: what may start a crossfade on the mesh
    /// itself (a finer drape, a coarser one, the substitute of the layer
    /// or the layer back). Not in [`BudgetStats::digest`].
    pub drapes_changed: u32,
    /// Drapes whose ramp started or ended this step: those the fades' step
    /// gave a firm mark or took it from. Not in [`BudgetStats::digest`].
    pub firm_moves: u32,
    /// Of [`Self::drapes_changed`], those where the mesh went from a layer
    /// to its substitute or back. Not in [`BudgetStats::digest`].
    pub layers_switched: u32,
    /// Drawn meshes that left the draw set this step while an ancestor or
    /// a descendant of theirs took their ground (a zoom: a parent replaced
    /// by its children, or children by their parent). Not in
    /// [`BudgetStats::digest`].
    pub meshes_swapped: u32,
    /// Changes of drape that started no crossfade because the budget was
    /// pressed or the drape replaced was no longer on the GPU. Not in
    /// [`BudgetStats::digest`].
    pub fades_refused: u32,
    /// Changes of picture made at once because the crossfade's start rule
    /// asked no fade for them ([`FadeStart`](crate::FadeStart): the camera
    /// moving, a change the camera made, a picture no sharper, a fade just
    /// ended): a drape replaced on a mesh, or a mesh's picture not handed
    /// to the one that took its ground. Not in [`BudgetStats::digest`].
    pub fades_spared: u32,
    /// Pictures that arrived on a stack already fading and started no fade
    /// of their own: they took the running fade's place, or ended it
    /// ([`FadeDuring`](crate::FadeDuring)). Not in [`BudgetStats::digest`].
    pub fades_joined: u32,
    /// Meshes that took the ground of a mesh that left the draw set and
    /// wear that mesh's picture over their own while it fades out. Not in
    /// [`BudgetStats::digest`].
    pub fades_inherited: u32,
    /// Of the fades started, those of a picture that was waiting for its
    /// load and landed (law S3: brought in by the ramp, up to the scene's
    /// weight); the others the camera's motion made among resident
    /// pictures (the scene's weight alone). Not in
    /// [`BudgetStats::digest`].
    pub fades_landed: u32,
    /// Of the stacks fading ([`BudgetStats::fading`]), those a landing's
    /// ramp still holds: work that time alone ends. The others the scene
    /// holds for as long as the camera stays (law S2). Not in
    /// [`BudgetStats::digest`].
    pub fades_ramping: u32,
}

/// The quality deficit of one step: the levels the picture is drawn under
/// (and over) the levels the step needs, for the meshes and the drapes.
///
/// A mesh's deficit is a wanted tile standing on an ancestor: the tile
/// counts once, its levels are the ancestor's depth under it. A drape's is
/// an exactly drawn tile wearing, for a layer, a level other than the one
/// the step decided for it: the tile counts once, its levels are summed
/// over its layers; and a layer whose decided level is coarser than the
/// level the picture needs at scale 1 (a stand-in, a relaxation). A tile drawn with nothing is a hole (`lost`, `bare`),
/// not a deficit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Deficit {
    /// Wanted tiles drawn by a coarser ancestor (`fallback`).
    pub mesh_under_tiles: u32,
    /// Their levels under their need, summed.
    pub mesh_under_levels: u32,
    /// Finer meshes kept for a coarser wanted tile (`held`).
    pub mesh_over_tiles: u32,
    /// Exactly drawn tiles wearing some layer under the level needed.
    pub imagery_under_tiles: u32,
    /// Their levels under, summed over tiles and layers.
    pub imagery_under_levels: u32,
    /// Exactly drawn tiles wearing some layer over the level needed.
    pub imagery_over_tiles: u32,
    /// Their levels over, summed.
    pub imagery_over_levels: u32,
    /// Drawn or blocking tiles' layers whose decided level is coarser than
    /// the level the picture needs at scale 1 — a local stand-in, a
    /// relaxation (counted per layer).
    pub imagery_short_layers: u32,
    /// Their levels short, summed.
    pub imagery_short_levels: u32,
}

impl Deficit {
    /// Tiles drawn under their need, meshes and drapes (a tile counted in
    /// each it is short of).
    pub fn under_tiles(&self) -> u32 {
        self.mesh_under_tiles.saturating_add(self.imagery_under())
    }

    /// Imagery under its need: tiles worn under the level decided, and
    /// layers decided under the level needed (a tile may count in both).
    pub fn imagery_under(&self) -> u32 {
        self.imagery_under_tiles
            .saturating_add(self.imagery_short_layers)
    }

    /// Levels under need, meshes and drapes.
    pub fn under_levels(&self) -> u32 {
        self.mesh_under_levels
            .saturating_add(self.imagery_under_levels)
            .saturating_add(self.imagery_short_levels)
    }
}

impl BudgetStats {
    /// A digest of every field, FNV-1a, the same on every platform: a device
    /// run's per-step statistics compare to the simulation's.
    pub fn digest(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut put = |v: u64| {
            for b in v.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for per in [
            &self.gpu,
            &self.protected,
            &self.target,
            &self.overflow,
            &self.hard_limit,
            &self.transit,
        ] {
            for (_, b) in per.iter() {
                put(b.0);
            }
        }
        for v in [
            self.decoded.0,
            self.in_transit.0,
            u64::from(self.sse_scale_milli),
            u64::from(self.started_network),
            u64::from(self.started_local),
            u64::from(self.cancelled),
            u64::from(self.completed),
            u64::from(self.stale),
            u64::from(self.delivered),
            u64::from(self.evicted),
            u64::from(self.released),
            u64::from(self.failed),
            u64::from(self.store_misses),
            self.network_bytes_avoided.0,
            u64::from(self.thrash),
            u64::from(self.rereads),
            u64::from(self.heap_len),
            u64::from(self.local_reads),
            u64::from(self.duplicates_in_flight),
            u64::from(self.tracked),
            u64::from(self.exact),
            u64::from(self.held),
            u64::from(self.fallback),
            u64::from(self.lost),
            u64::from(self.bare),
            u64::from(self.floor_in),
            u64::from(self.underdraped),
            u64::from(self.rejected_inputs),
            u64::from(self.converged),
        ] {
            put(v);
        }
        for (_, n) in self.in_flight.iter() {
            put(u64::from(n));
        }
        for (_, n) in self.starts.iter() {
            n.into_iter().for_each(|x| put(u64::from(x)));
        }
        for (_, [a, b, _]) in self.failures.iter() {
            put(u64::from(a));
            put(u64::from(b));
        }
        // Only when a load was late: a digest without one is the one it was
        // before that kind existed.
        if self.failures.iter().any(|(_, [_, _, late])| late > 0) {
            for (_, [_, _, late]) in self.failures.iter() {
                put(u64::from(late));
            }
        }
        for (_, n) in self
            .wasted_starts
            .iter()
            .chain(self.releases.iter())
            .chain(self.drift_exceeded.iter())
        {
            put(u64::from(n));
        }
        for (_, e) in self.evictions.iter() {
            for n in e {
                put(u64::from(n));
            }
        }
        // Only when an encode fell back: a digest without one is the one it
        // was before the count existed.
        if self.fallbacks.iter().any(|(_, n)| n > 0) {
            for (_, n) in self.fallbacks.iter() {
                put(u64::from(n));
            }
        }
        for n in self.cancels {
            put(u64::from(n));
        }
        put(u64::from(self.local_waits));
        put(u64::from(self.fallback_depth_max));
        put(u64::from(self.work));
        put(u64::from(self.levels_moved));
        for n in self.imagery_over_terrain.iter().chain(&self.latency_ms) {
            put(u64::from(*n));
        }
        h
    }
}
