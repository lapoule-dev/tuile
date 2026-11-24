// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the passes after the need keep from one step to the next (O1.4), so
//! that a step reads again only what may have changed.
//!
//! Every pass after the need is a function of units: a tile's drape levels,
//! a drawn tile's selection, a mesh's draw item, a tile's wants, a wanted
//! resource's work. Each unit's result is kept, and a unit is read again
//! when what it read may have changed:
//!
//! - its tile was named by the need's change (entered, changed, left);
//! - its tile's drawable copies changed (for a level, its copies' tiers) —
//!   the arena notes what changes of every slot (`state::Arena::changes`):
//!   an arrival, a delivery, an eviction, a release, a prune; a load or a
//!   transit concerns the work alone;
//! - what it is built of changed: a mesh's item when a tile it serves chose
//!   other levels or another selection; a tile's wants when its levels or
//!   its mesh's item did; a resource's work when its want did;
//! - it read another tile — an ancestor's drapes, a held tile's mesh, a
//!   tile's last item (`engine::Reach`) — and what it read of that tile
//!   changed: each such reading is kept (`readers`);
//! - a level that moved is read again next step (the hysteresis reads the
//!   last level); a level that asked the presence index is read again when
//!   the index says its answers may have changed (`PresenceOracle::
//!   generation`), every step if it does not say;
//! - a time it waits on fell due, through queues ordered by time rather
//!   than scans: a work's retry or delivery backoff (`wakes`), a load's
//!   timeout (the cancel's `deadlines`), the
//!   30 s an empty slot backing off is kept (the prune's `kept_due`);
//! - something every unit of a pass reads moved: the LOD scale (levels),
//!   the pressure (wants), an epoch (levels, work, refreshes),
//!   Batch (every step: a film is a function of its frame), a selection
//!   capped to the floor (items).
//!
//! The rest keeps last step's result. The prune keeps its eighth-step
//! cadence but walks only the slots emptied since or whose time fell due,
//! the recent evictions in time order, and the tiles its counts of what keeps
//! each (`Support`) let go. A step's `work` counts the units read and what
//! each walked. The results live in ordered maps of sorted blocks
//! (`sorted`) changed by each pass's batch of changes — nothing allocated
//! once they have grown, the draw items' buffers recycled — each counting
//! what keeping its order costs into `work`. In a debug build every pass is read again whole, from
//! scratch, and compared (the `check_*` functions): a dependant left out of
//! the rules above shows there first.

// The decisions are integer arithmetic: floats stay in `imagery` and
// `priority`, quantised once, where bit-exactness is controlled.
#![deny(clippy::float_arithmetic)]

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use super::decisions::{DrapeChoice, DrawItem, DrawSet, Role};
use super::engine::{
    DrapeLevel, ItemBufs, ItemStats, Job, Reach, Reads, TileSelection, Want, DRAPES, MESH, PLACE,
    WORN,
};
use super::held::{geometric_children, geometric_parent, morton, Morton};
use super::need::Membership;
use super::need_state::{Named, TileNeed};
use super::origin::Origin;
use super::priority::{PriorityKey, Urgency};
use super::sorted::SortedMap;
use super::state::{Advance, Arena, Change, Mark, Slot, SHRINK_AFTER};
use super::stats::{level_index, BudgetStats, KeptMap, Upkeep, GAP_BUCKETS, LEVELS};
use super::tier::PresenceOracle;
use super::types::{sat_u32, Class, LayerId, Micros, PerClass, Pressure, ResourceId, TileId};
use super::TileInfo;
use super::{Budget, Policy, BACKOFF_KEEP_MAX, RECENT_CAP, THRASH_WINDOW};

/// A sorted set.
type Set<K> = SortedMap<K, ()>;

/// A resource keyed tile-first: in a map so keyed a tile's mesh and its
/// drapes are one range, read in one pass, where a map ordered by
/// [`ResourceId`] holds every mesh before every drape (two regions, and two
/// lookups per tile that defeat the sorted blocks' hint). The order within
/// a tile is the resource's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ByTile(pub ResourceId);

impl Ord for ByTile {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.0
            .tile()
            .cmp(&o.0.tile())
            .then_with(|| self.0.cmp(&o.0))
    }
}

impl PartialOrd for ByTile {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

/// What wearing `c` draws: its drape, and its sea when worn with it.
fn worn_by(c: &DrapeChoice) -> impl Iterator<Item = ResourceId> {
    std::iter::once(c.resource).chain(c.worn_sea())
}

/// A batch of changes to a sorted map: a value to set, or `None` to remove.
type Changes<K, V> = Vec<(K, Option<V>)>;

/// The items read from scratch by the debug check: mesh, item, what it read.
#[cfg(debug_assertions)]
type Expected = Vec<(ResourceId, Item, Vec<(TileId, u8)>)>;

/// A unit of the passes that can read beyond its own tile: a drawn tile's
/// selection, or the draw item of a tile's mesh (every mesh drawn is a
/// tile's).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Unit(TileId, u8);

impl Unit {
    const SEL: u8 = 0;
    const ITEM: u8 = 1;

    fn sel(t: TileId) -> Self {
        Unit(t, Self::SEL)
    }

    fn item(mesh: ResourceId) -> Self {
        Unit(mesh.tile(), Self::ITEM)
    }
}

/// A drawn mesh as kept: its role, the drapes it wears — the first in
/// place, the others (a second layer) apart — and what it adds to the
/// statistics. The tiles it serves are its run's (`contrib`), not kept
/// twice.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Item {
    pub role: Role,
    first: Option<DrapeChoice>,
    more: Vec<DrapeChoice>,
    stats: ItemStats,
}

/// A placeholder, for the sorted map that keeps the items.
impl Default for Item {
    fn default() -> Self {
        Item {
            role: Role::Exact,
            first: None,
            more: Vec::new(),
            stats: ItemStats::default(),
        }
    }
}

impl Item {
    /// The drapes it wears, in stacking order.
    pub fn drapes(&self) -> impl Iterator<Item = &DrapeChoice> + '_ {
        self.first.iter().chain(self.more.iter())
    }

    /// What the item was read to be: its statistics.
    pub fn item_stats(&self) -> &ItemStats {
        &self.stats
    }

    /// The drape it wears for `layer`, if any.
    pub fn drape(&self, layer: LayerId) -> Option<&DrapeChoice> {
        self.drapes().find(|d| d.layer == layer)
    }

    /// Whether it is `built`, with `stats`.
    fn same(&self, built: &DrawItem, stats: &ItemStats) -> bool {
        self.role == built.role && self.stats == *stats && self.drapes().eq(built.drapes.iter())
    }

    /// `built`, with `stats`, as kept.
    fn of(built: &DrawItem, stats: ItemStats) -> Self {
        Item {
            role: built.role,
            first: built.drapes.first().copied(),
            more: built.drapes.get(1..).map(<[_]>::to_vec).unwrap_or_default(),
            stats,
        }
    }
}

/// The selection's and the draw set's statistics, as sums over the units.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sums {
    exact: u32,
    fallback: u32,
    lost: u32,
    /// The fallbacks' depths, with how many tiles fall back that deep.
    depths: SortedMap<u32, u32>,
    bare: u32,
    underdraped: u32,
    held: u32,
    over_terrain: [u32; GAP_BUCKETS],
    /// The exact items' drape levels under and over their need, summed;
    /// and the items with any.
    under_levels: u32,
    over_levels: u32,
    under_tiles: u32,
    over_tiles: u32,
}

impl Sums {
    fn selection(&mut self, c: &TileSelection, on: bool) {
        let add = |x: &mut u32, b: bool| {
            if b {
                *x = if on { *x + 1 } else { *x - 1 };
            }
        };
        add(&mut self.exact, c.exact);
        add(&mut self.fallback, c.fallback);
        add(&mut self.lost, c.lost);
        if c.depth > 0 {
            let n = self.depths.get(&c.depth).copied().unwrap_or(0);
            let n = if on { n + 1 } else { n - 1 };
            if n == 0 {
                self.depths.remove(&c.depth);
            } else {
                self.depths.insert(c.depth, n);
            }
        }
    }

    fn item(&mut self, i: &Item, on: bool) {
        let add = |x: &mut u32, b: bool| {
            if b {
                *x = if on { *x + 1 } else { *x - 1 };
            }
        };
        add(&mut self.bare, i.stats.bare);
        add(&mut self.underdraped, i.stats.underdraped);
        add(&mut self.held, i.role == Role::Held);
        add(&mut self.under_tiles, i.stats.under_levels > 0);
        add(&mut self.over_tiles, i.stats.over_levels > 0);
        let sum = |x: &mut u32, v: u16| {
            *x = if on {
                *x + u32::from(v)
            } else {
                *x - u32::from(v)
            };
        };
        sum(&mut self.under_levels, i.stats.under_levels);
        sum(&mut self.over_levels, i.stats.over_levels);
        if i.role == Role::Exact {
            for d in i.drapes() {
                let b = gap_bucket(d.level, i.stats.tile_level);
                self.over_terrain[b] = if on {
                    self.over_terrain[b] + 1
                } else {
                    self.over_terrain[b] - 1
                };
            }
        }
    }

    fn depth(&self) -> u32 {
        self.depths.keys().last().copied().unwrap_or(0)
    }

    /// The levels the wanted tiles standing on an ancestor stand under
    /// their need: each fallback's depth, summed.
    fn depth_levels(&self) -> u32 {
        self.depths
            .iter()
            .fold(0u32, |a, (d, n)| a.saturating_add(d.saturating_mul(*n)))
    }
}

/// The bucket of a drape `level` worn on a tile of `tile_level`.
fn gap_bucket(level: u32, tile_level: u32) -> usize {
    let gap = i64::from(level) - i64::from(tile_level);
    usize::try_from((gap + 8).clamp(0, GAP_BUCKETS as i64 - 1)).unwrap_or(0)
}

/// The prune's count of what keeps each known tile: a tile is kept when it
/// is a seed — wanted, held, or holding a tracked resource — or the parent
/// of a kept tile it knows the place of. `kids` counts each tile's kept
/// children, so the prune frees what the counts let go, without a walk.
#[derive(Debug, Default)]
struct Support {
    ready: bool,
    kids: SortedMap<TileId, u32>,
    /// Tiles that stopped being kept since the prune last looked.
    unkept: Vec<TileId>,
    /// A parent link closed a cycle, or a count overflowed: the prune walks
    /// the whole tree, as before O1.4.
    whole: bool,
}

/// What work ahead of the view — a load, a preload's delivery — waits on
/// beside its own turn: its class's room and slots, its origin, where it
/// reads from, whether it is a preload ([`super::engine::is_preload`]) and,
/// for a load, whether a pose asks for it (`engine::of_a_pose`). The work
/// of one lane goes on the same terms, so the first one refused closes its
/// lane for the step (`Budget::start_ahead`, `Budget::deliver_ahead`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Lane {
    pub class: Class,
    pub origin: Origin,
    pub read: Read,
    pub preload: bool,
    /// A load a pose asks for — the forecast's, an exact path's: while a
    /// load of the present need waits to start, the preloads no pose
    /// asks for start nothing and these still do (`Budget::start_one`), so
    /// they keep lanes of their own. Never set on a delivery.
    pub pose: bool,
}

/// Where a lane's work reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Read {
    /// A local store, under the local reads' quota.
    Stored,
    /// The network, under its class's slots and its origin's health.
    Remote,
    /// The network, after a local store missed it: its origin never holds
    /// it back (`Budget::origin_holds_back`).
    Missed,
    /// The decoded tier: a delivery, waiting for a place on the GPU.
    Decoded,
    /// A derivation, under its class's slots: no store, no origin.
    Derived,
}

/// Where work ahead is kept: its lane and its turn there, and the class
/// and level the queue counts a load at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Filed {
    pub lane: Lane,
    /// What comes before its key in its lane's order. A delivery's: how
    /// far its probability of use is from certain, so that the most likely
    /// used is the first — the order the swap for a place compares in
    /// (`Budget::make_room_ahead`): where the first finds no place, none
    /// behind it does. A load's: 0, its key alone.
    pub turn: u32,
    pub key: PriorityKey,
    pub class: Class,
    pub level: u32,
}

/// The place of work ahead in its lane's order ([`Filed::turn`], then its
/// key).
pub(super) type Turn = (u32, PriorityKey);

/// What the passes after the need keep from one step to the next.
#[derive(Debug, Default)]
pub(super) struct Downstream {
    /// The kept results stand for the last step: false before the first
    /// step and after `release_scratch`, and every unit is read again.
    ready: bool,
    /// Every unit is read again next step (an epoch moved).
    again: bool,
    /// The LOD scale the levels were read with, the pressure the wants;
    /// the presence index's generation when the levels asked it.
    scale: u32,
    pressure: Pressure,
    /// Whether the optional classes were shed when the wants were read
    /// (`Budget::sheds_optional`).
    shedding: bool,
    /// Tiles whose wants read the pressure (`Budget::tile_wants`), sorted:
    /// the only ones a change of pressure to or from `Normal` reads again.
    /// A vector, not the sorted blocks, and its room given back when it is
    /// four times what it holds: a few tiles at a time (a drape worn one
    /// level finer than its need, a moment in a zoom out), where the
    /// blocks' first block and spare one, or a burst's room kept, cost one
    /// byte per tracked resource on the tour (one reader in a room of 64 at
    /// its end, 512 B); the entries an insertion or a removal shifts are
    /// counted in `work`.
    pressure_readers: Vec<TileId>,
    /// Tiles whose wants read the deficit's dwell (`Budget::tile_wants`):
    /// the only ones a change of the restore cost in force reads again.
    deficit_readers: Set<TileId>,
    /// Tiles whose wants read the shedding of the optional classes (those
    /// with water, `Budget::tile_wants`): the only ones a change of
    /// shedding reads again, where a walk of every tile of the view found
    /// them.
    shed_readers: Set<TileId>,
    /// The restore cost in force moved since the wants were read
    /// (`Budget::take_inputs`).
    repriced: bool,
    oracle: Option<u64>,
    /// Tiles whose levels asked the presence index; whose levels moved.
    levels_far: Set<TileId>,
    levels_moved: Set<TileId>,
    /// The floor tiles the need lists, and whether each is in.
    floor: SortedMap<TileId, bool>,
    floor_missing: u32,
    /// Each drawn tile's selection, uncapped: its counts; the entries of
    /// those not drawn as themselves (mesh, role), by tile.
    sel: SortedMap<TileId, TileSelection>,
    entries: Set<(TileId, ResourceId, Role)>,
    /// (mesh, tile, role) of every selection: a mesh's run is what its item
    /// serves.
    contrib: Set<(ResourceId, TileId, Role)>,
    /// What each unit read of other tiles (`engine::PLACE`, `MESH`,
    /// `DRAPES`, `WORN`), and the same by tile: who reads what.
    reach: SortedMap<(TileId, u8, TileId), u8>,
    readers: SortedMap<(TileId, TileId, u8), u8>,
    /// Tiles whose mesh's item changed this step: what of them was read,
    /// their last item, is read again next step.
    next: Vec<TileId>,
    /// Tiles whose held ancestry changed at the step's end: their
    /// selections are read again next step.
    next_sels: Vec<TileId>,
    /// The tiles coarsening: drawn by the finer tiles they held.
    coarsening: Set<TileId>,
    /// The draw set, by mesh.
    items: SortedMap<ResourceId, Item>,
    /// The draw set was built from a selection capped to the floor; the
    /// capped selection's coarsening and counts, which stand for the step's.
    capped: bool,
    capped_coarsening: Set<TileId>,
    capped_sel: Option<Sums>,
    /// The drapes worn, with how many meshes wear each.
    worn: SortedMap<ResourceId, u32>,
    /// The wants the tiles put, and the refreshes of drawn content, by
    /// tile ([`ByTile`]).
    wants: SortedMap<ByTile, Want>,
    refresh: SortedMap<ByTile, Want>,
    /// The wanted resources with work the step ranks — the present need's
    /// loads, every delivery —, those waiting on a time, and those the view
    /// waits on in flight or in transit.
    jobs: Set<ResourceId>,
    /// The work ahead of the view: the loads of an anticipation
    /// ([`super::priority::Precedence::Anticipation`]) — a pose's
    /// candidate, a preloaded ancestor, a refresh — and the preloads'
    /// deliveries, in the order they go, lane by lane. No time moves their
    /// places, so they are kept, and read from the head of each lane, not
    /// ranked again each step: what a step spends on them is what it
    /// starts and delivers, not what waits. `filed`: where each one is;
    /// `lanes`: how many each lane holds; `ahead_queued`: how many loads
    /// wait, by class and level.
    ahead: SortedMap<(Lane, u32, PriorityKey), ()>,
    filed: SortedMap<ResourceId, Filed>,
    lanes: SortedMap<Lane, u32>,
    ahead_queued: PerClass<[u32; LEVELS]>,
    /// The loads ahead read again at the next step: every one, when what
    /// their keys are made of changed (the specification, a tier's measured
    /// cost); those whose store answered otherwise than their key says.
    ahead_stale: bool,
    refile: Vec<ResourceId>,
    /// The time each waits on; `wakes`, the same by time, read as they
    /// fall due (an entry whose time is no longer its resource's is stale).
    waiting: SortedMap<ResourceId, Micros>,
    wakes: BinaryHeap<Reverse<(Micros, ResourceId)>>,
    inflight: Set<ResourceId>,
    sums: Sums,
    /// The held set, as the held ancestry reads it (`held`): the held tiles
    /// whose walk is geometric, in Morton order; the others.
    held_regular: SortedMap<Morton, (TileId, u8)>,
    held_irregular: Set<TileId>,
    ancestry_ready: bool,
    /// How far the arena's changes were read.
    seen: usize,
    /// Resources that left the view since the newest group's time moved.
    departed: Vec<ResourceId>,
    /// Resources given a slot by the last step's loads: marked next step.
    fresh: Vec<ResourceId>,
    /// The newest group's leavers, while no touch moved the time on.
    pub(super) leavers: Vec<Slot>,
    /// Whether this step's time is the newest group's.
    advanced: bool,
    /// This step plays a time that went back (`state::Arena::regress`).
    explicit: bool,
    /// The last step played a time that went back: the resources it
    /// needed may sit in the older group, and the next step touches every
    /// resource it needs, as before O1.4.
    touch_all: bool,
    /// The held set's changes this step, applied at its end.
    held_changes: Vec<(TileId, bool)>,
    support: Support,
    /// The recent evictions, oldest first (some since superseded); whether
    /// a time that went back left them out of order.
    recent: VecDeque<(Micros, ResourceId)>,
    recent_disordered: bool,
    /// The evictions of one time, taken off the queue's front over the
    /// cap (`expire_recent`): a buffer kept across steps.
    recent_group: Vec<(Micros, ResourceId)>,
    /// Empty slots a prune kept, with the time from which it may let each
    /// go (`Micros(u64::MAX)`: when its want goes, which reads it again);
    /// `kept_due`, the same by time, looked at again as they fall due (an
    /// entry whose time is no longer its slot's is stale); `kept_timed`,
    /// how many are kept until a time ([`timed`]): every one whose want
    /// went is among them, the ones the cap is for.
    kept_empty: SortedMap<Slot, Micros>,
    kept_due: BinaryHeap<Reverse<(Micros, Slot)>>,
    kept_timed: usize,
    /// When a load may next be cancelled: its timeout (`Budget::cancel`),
    /// earliest first.
    deadlines: BinaryHeap<Reverse<(Micros, ResourceId)>>,
    /// When a tile's wants are to be read again because a deficit want
    /// falls due then (`Budget::deficit_due`), earliest first; an entry for
    /// a tile read since is merely read once more.
    rewant: BinaryHeap<Reverse<(Micros, TileId)>>,
    /// Each tile's one live entry in `rewant`: an entry whose time is not
    /// its tile's here is stale, and dropped when it surfaces.
    rewant_at: std::collections::BTreeMap<TileId, Micros>,
    /// The tiles `rewant` gave this step.
    rewanted: u32,
    /// The tiles read again this step for an input that moved.
    reread: Reread,
    /// The deadlines are not kept: the next cancel looks at every load.
    deadlines_lost: bool,
    /// Prunes in a row that found the arena's room far more than its
    /// tracked resources use (`state::SHRINK_AFTER`); the slot map of the
    /// last compaction, kept for the next.
    sparse_prunes: u32,
    compact_map: Vec<u32>,
    /// This step's lists and batches.
    step: StepLists,
}

/// What moved since the wants were read, besides the tiles named: what the
/// wants pass reads again (`Budget::wants_pass`).
#[derive(Clone, Copy, Debug)]
struct WantsMoved {
    /// The pressure, to or from `Normal`.
    pressure: bool,
    /// The optional classes' shedding.
    shed: bool,
    /// The restore cost in force, which prices the deficit's dwell.
    price: bool,
}

/// The tiles a step read again because an input their wants read moved
/// (`WantsMoved`), by input: the readers registered for it, before the
/// step's duplicates are removed. None when every tile is read
/// (`wants_pass`'s `all`). Reported in [`BudgetStats`].
#[derive(Clone, Copy, Debug, Default)]
struct Reread {
    pressure: u32,
    price: u32,
    shed: u32,
}

/// A step's lists and batches, refilled in place.
#[derive(Debug, Default)]
struct StepLists {
    /// The tiles read again: named for their shape or place, or whose
    /// drawable copies changed.
    dirty: Vec<TileId>,
    /// Every tile the need's change named (their floats and footprints:
    /// their levels and wants are read again).
    named: Vec<TileId>,
    /// The named tiles whose place or membership changed.
    relinked: Vec<Named>,
    /// The tiles whose drape levels are read again: the dirty ones, and
    /// those whose levels moved, asked a presence index whose answers may
    /// have changed, or read a scale that did.
    lev: Vec<TileId>,
    /// The tiles whose levels moved this step.
    moved: Vec<TileId>,
    /// The selections read again.
    sels: Vec<TileId>,
    /// The meshes whose items are read again.
    items: Vec<ResourceId>,
    /// The tiles whose wants are read again.
    wants_dirty: Vec<TileId>,
    /// Resources whose want changed this step.
    wants: Vec<ResourceId>,
    /// Resources whose drawn mark changed.
    drawn: Vec<ResourceId>,
    /// Resources the arena noted changed; those whose GPU copy did; tiles
    /// whose resources' tiers did.
    all: Vec<ResourceId>,
    logged: Vec<ResourceId>,
    tiered: Vec<TileId>,
    /// Tiles whose held ancestry changed this step.
    pairs: Vec<TileId>,
    marks: Vec<ResourceId>,
    slots: Vec<Slot>,
    held: Vec<TileId>,
    levels: Vec<(LayerId, u32, u32, u32)>,
    layers: Vec<LayerId>,
    entries: Vec<(ResourceId, Role)>,
    old_entries: Vec<(ResourceId, Role)>,
    run: Vec<(TileId, Role)>,
    reach: Reach,
    beyond: Vec<(TileId, u8)>,
    old_reach: Vec<(TileId, u8)>,
    bufs: ItemBufs,
    tile_wants: Vec<(ResourceId, u32, Want)>,
    old_wants: Vec<(ResourceId, Want, super::sorted::Place)>,
    drapes: Vec<(LayerId, u32)>,
    chain: Vec<(TileId, u32)>,
    chain_now: Vec<(TileId, u32)>,
    worn: Vec<(ResourceId, i32)>,
    tiles: Vec<TileId>,
    capped: Vec<(ResourceId, TileId, Role)>,
    /// An item as built, before it is compared with the one kept.
    built: Option<DrawItem>,
    // The batches.
    c_far: Changes<TileId, ()>,
    c_moved: Changes<TileId, ()>,
    c_deficit: Changes<TileId, ()>,
    c_shed: Changes<TileId, ()>,
    c_floor: Changes<TileId, bool>,
    c_sel: Changes<TileId, TileSelection>,
    c_entries: Changes<(TileId, ResourceId, Role), ()>,
    c_contrib: Changes<(ResourceId, TileId, Role), ()>,
    c_reach: Changes<(TileId, u8, TileId), u8>,
    c_readers: Changes<(TileId, TileId, u8), u8>,
    c_coarsening: Changes<TileId, ()>,
    c_items: Changes<ResourceId, Item>,
    c_worn: Changes<ResourceId, u32>,
    c_wants: Changes<ByTile, Want>,
    c_set: Changes<ResourceId, ()>,
    c_filed: Changes<ResourceId, Filed>,
    c_ahead: Changes<(Lane, u32, PriorityKey), ()>,
    c_wait: Changes<ResourceId, Micros>,
    c_kept: Changes<Slot, Micros>,
    /// The kept slots whose want went, with the time it went and their
    /// resource, while the kept slots are over their cap.
    unneeded_kept: Vec<(Micros, ResourceId, Slot)>,
    c_set3: Changes<ResourceId, ()>,
    refresh: Vec<(ResourceId, Want)>,
    gone: Vec<(TileId, LayerId)>,
    done: Vec<ResourceId>,
}

impl StepLists {
    /// Each list's room brought down to what this step used of it, when it
    /// is far more (`sorted::trim`).
    fn trim(&mut self) {
        use super::sorted::trim;
        macro_rules! t {
            ($($v:ident),*) => { $( let n = self.$v.len(); trim(&mut self.$v, n); )* };
        }
        t!(
            dirty,
            named,
            relinked,
            lev,
            moved,
            sels,
            items,
            wants_dirty,
            wants,
            drawn,
            all,
            logged,
            tiered,
            pairs,
            marks,
            slots,
            held,
            levels,
            layers,
            entries,
            old_entries,
            run,
            beyond,
            old_reach,
            tile_wants,
            old_wants,
            drapes,
            chain,
            worn,
            tiles,
            capped,
            refresh,
            gone,
            done
        );
    }
}

/// The wants of a step: the tiles' and the refreshes, disjoint.
#[derive(Clone, Copy)]
pub(super) struct Wants<'a> {
    tiles: &'a SortedMap<ByTile, Want>,
    refresh: &'a SortedMap<ByTile, Want>,
    /// What the camera can reach this step: the need's list
    /// ([`NeedSet::reach`](crate::NeedSet::reach)).
    reach: &'a Set<TileId>,
}

impl<'a> Wants<'a> {
    pub fn get(&self, r: &ResourceId) -> Option<&'a Want> {
        let k = ByTile(*r);
        self.tiles.get(&k).or_else(|| self.refresh.get(&k))
    }

    pub fn contains_key(&self, r: &ResourceId) -> bool {
        self.get(r).is_some()
    }

    /// Whether the camera can reach `r`'s tile this step (`reach`).
    pub fn reaches(&self, r: &ResourceId) -> bool {
        self.reach.contains_key(&r.tile())
    }

    /// Every want, the tiles' then the refreshes', each by tile.
    pub fn iter(&self) -> impl Iterator<Item = (ResourceId, &'a Want)> + 'a {
        self.tiles
            .iter()
            .chain(self.refresh.iter())
            .map(|(k, w)| (k.0, w))
    }
}

/// The wants and coarsening a step reads after the passes: taken out of the
/// budget for the step, put back at its end.
#[derive(Default)]
pub(super) struct Taken {
    /// Every unit of the passes was read: so is every want's work.
    pub full: bool,
    wants: SortedMap<ByTile, Want>,
    refresh: SortedMap<ByTile, Want>,
    coarsening: Set<TileId>,
}

impl Taken {
    pub fn wants<'a>(&'a self, reach: &'a Set<TileId>) -> Wants<'a> {
        Wants {
            tiles: &self.wants,
            refresh: &self.refresh,
            reach,
        }
    }

    pub fn coarsening(&self) -> &Set<TileId> {
        &self.coarsening
    }
}

/// The resources of `t` in a map keyed by tile: its mesh, then its drapes,
/// one range.
fn of_tile<V>(m: &SortedMap<ByTile, V>, t: TileId) -> impl Iterator<Item = (ResourceId, &V)> {
    let lo = ByTile(ResourceId::Mesh(t));
    let hi = ByTile(ResourceId::last_of(t));
    m.range(lo..=hi).map(|(k, v)| (k.0, v))
}

/// The entries of `t`'s selection: implied when it is drawn as itself.
fn sel_entries(
    t: TileId,
    counts: Option<&TileSelection>,
    rows: &Set<(TileId, ResourceId, Role)>,
    out: &mut Vec<(ResourceId, Role)>,
) {
    out.clear();
    match counts {
        Some(c) if c.exact => out.push((ResourceId::Mesh(t), Role::Exact)),
        Some(_) => out.extend(
            rows.range(
                (t, ResourceId::Mesh(TileId(0)), Role::Exact)
                    ..=(t, ResourceId::last_of(TileId(u64::MAX)), Role::Fallback),
            )
            .map(|((_, m, r), _)| (*m, *r)),
        ),
        None => {}
    }
}

/// What a copy that leaves the need keeps of its probability of use: a
/// 64th (six halvings) — a preload left behind falls under the floor value
/// (1 %), a copy drawn a moment ago (1.6 %) stays as the cache a revisit
/// finds, unless far finer than the need (`release_below_floor_value`).
const LEFT_SHIFT: u32 = 6;

/// The swap and chain marks of resource `r`, drawable or not, wanted at
/// urgency `u`: a drawable member of a swap the view waits on (a hole, a
/// blocker, an ancestor), and of an ancestor's chain. An ancestor's drape
/// is neither: it is a preload of the ancestor's own score (`tile_wants`);
/// the chain protects the ancestor's mesh, the fallback, and its drape is
/// protected once drawn, as any drawn. The mark pass sets the marks by
/// this rule and `check_marks` compares every slot's marks with it.
fn swap_chain(r: ResourceId, drawable: bool, u: Option<Urgency>) -> (bool, bool) {
    if matches!(r, ResourceId::Drape { .. }) && u == Some(Urgency::Ancestor) {
        return (false, false);
    }
    let swap = drawable
        && matches!(
            u,
            Some(Urgency::Hole | Urgency::Blocker | Urgency::Ancestor)
        );
    (swap, drawable && u == Some(Urgency::Ancestor))
}

/// Whether the prune keeps empty slot `s` at `now` — backing off after a
/// failure (until 30 s after its want went), or wanted — and if so, the time
/// from which it may let it go, as far as time alone tells
/// (`Micros(u64::MAX)`: only when its want goes).
fn kept_until(a: &super::state::Arena, s: Slot, now: Micros, wants: Wants<'_>) -> Option<Micros> {
    let cold = a.cold(s);
    let unneeded = cold.unneeded_since();
    let mut until = None;
    if cold.backing_off(now) && unneeded.is_none_or(|u| now.since(u) < UNNEEDED_KEEP) {
        let end = unneeded.map_or(cold.retry_at, |u| cold.retry_at.min(u.plus(UNNEEDED_KEEP)));
        until = Some(end);
    }
    if wants.contains_key(&a.id(s)) && unneeded.is_none() {
        until = Some(until.unwrap_or(Micros(u64::MAX)));
    }
    until
}

/// How long the prune keeps an empty slot backing off once its want went.
const UNNEEDED_KEEP: Micros = Micros::from_secs(30);

/// Whether a kept slot's time is one the clock reaches: it is kept backing
/// off, or due for another look — not for its want alone.
fn timed(t: Micros) -> bool {
    t != Micros(u64::MAX)
}

/// Two sorted lists' differences: `f(x, false)` for what only `old` has,
/// `f(x, true)` for what only `new` has; equal entries skipped.
fn diff<T: Ord + Copy>(old: &[T], new: &[T], mut f: impl FnMut(T, bool)) {
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        match (old.get(i), new.get(j)) {
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(a), Some(b)) if a < b => {
                f(*a, false);
                i += 1;
            }
            (Some(a), None) => {
                f(*a, false);
                i += 1;
            }
            (_, Some(b)) => {
                f(*b, true);
                j += 1;
            }
            (None, None) => break,
        }
    }
}

/// Sets `k` to `v` in `m` — in place when `m` has `k`; else, an insertion
/// or a removal, in the batch `c` (applied once the pass is done).
fn put<K: Ord + Copy, V>(m: &mut SortedMap<K, V>, c: &mut Changes<K, V>, k: K, v: Option<V>) {
    match (m.get_mut(&k), v) {
        (Some(slot), Some(v)) => *slot = v,
        (Some(_), None) => c.push((k, None)),
        (None, Some(v)) => c.push((k, Some(v))),
        (None, None) => {}
    }
}

/// Adds `items` to `v`, a list read as a set: when it is full it is sorted
/// and deduplicated before it grows, so it holds about twice its distinct
/// members at most, whatever was added twice. A compaction that frees less
/// than an eighth of it makes a quarter more room: otherwise a list of
/// distinct members with a few repeats sorted itself whole at nearly every
/// push (a quadratic step: 235 ms of the viewer-scale run's slowest step,
/// adding a view's wants into `marks`), where now each sort of `n` is paid
/// by `n / 8` pushes at least.
fn add<T: Ord + Copy>(v: &mut Vec<T>, items: impl IntoIterator<Item = T>) {
    for x in items {
        if v.len() == v.capacity() && v.len() >= 64 {
            v.sort_unstable();
            v.dedup();
            if 8 * (v.capacity() - v.len()) < v.capacity() {
                v.reserve_exact(v.len() / 4);
            }
        }
        v.push(x);
    }
}

impl Downstream {
    /// Every unit is read again at the next step.
    pub fn everything_again(&mut self) {
        self.again = true;
    }

    /// The restore cost in force moved: the deficits it prices are read
    /// again at the next step.
    pub fn repriced(&mut self) {
        self.repriced = true;
    }

    /// Whether the optional classes were shed when the wants were last
    /// read.
    pub fn shedding(&self) -> bool {
        self.shedding
    }

    /// Files what its maps spent keeping their order since the last call.
    pub fn file_upkeep(&mut self, by: &mut Upkeep) {
        by.file(KeptMap::Sums, self.sums.depths.take_upkeep());
        by.file(
            KeptMap::CappedSums,
            self.capped_sel
                .as_mut()
                .map_or(0, |c| c.depths.take_upkeep()),
        );
        by.file(KeptMap::LevelsFar, self.levels_far.take_upkeep());
        by.file(KeptMap::LevelsMoved, self.levels_moved.take_upkeep());
        by.file(KeptMap::Coarsening, self.coarsening.take_upkeep());
        by.file(
            KeptMap::CappedCoarsening,
            self.capped_coarsening.take_upkeep(),
        );
        by.file(KeptMap::Jobs, self.jobs.take_upkeep());
        // The kept order of the work ahead: its three maps as one.
        by.file(
            KeptMap::Ahead,
            self.ahead.take_upkeep() + self.filed.take_upkeep() + self.lanes.take_upkeep(),
        );
        by.file(KeptMap::Inflight, self.inflight.take_upkeep());
        by.file(KeptMap::Entries, self.entries.take_upkeep());
        by.file(KeptMap::Contrib, self.contrib.take_upkeep());
        by.file(KeptMap::Floor, self.floor.take_upkeep());
        by.file(KeptMap::Sel, self.sel.take_upkeep());
        by.file(KeptMap::Reach, self.reach.take_upkeep());
        by.file(KeptMap::Readers, self.readers.take_upkeep());
        by.file(KeptMap::Items, self.items.take_upkeep());
        by.file(KeptMap::Worn, self.worn.take_upkeep());
        by.file(KeptMap::Wants, self.wants.take_upkeep());
        by.file(KeptMap::Refresh, self.refresh.take_upkeep());
        by.file(KeptMap::Waiting, self.waiting.take_upkeep());
        by.file(KeptMap::HeldRegular, self.held_regular.take_upkeep());
        by.file(KeptMap::HeldIrregular, self.held_irregular.take_upkeep());
        by.file(KeptMap::KeptEmpty, self.kept_empty.take_upkeep());
        by.file(KeptMap::Kids, self.support.kids.take_upkeep());
        by.file(
            KeptMap::WantReaders,
            self.deficit_readers.take_upkeep() + self.shed_readers.take_upkeep(),
        );
    }

    /// Drops the step's lists and batches and the indexes the next step
    /// rebuilds — who reads what, the work, the deadlines — keeping the
    /// units' results; every unit is read again at the next step.
    pub fn release_scratch(&mut self) {
        self.step = StepLists::default();
        self.reach = SortedMap::default();
        self.readers = SortedMap::default();
        self.jobs = SortedMap::default();
        self.ahead = SortedMap::default();
        self.filed = SortedMap::default();
        self.lanes = SortedMap::default();
        self.ahead_queued = PerClass::default();
        self.ahead_stale = false;
        self.refile = Vec::new();
        self.waiting = SortedMap::default();
        self.wakes = BinaryHeap::new();
        self.inflight = SortedMap::default();
        self.deadlines = BinaryHeap::new();
        self.deadlines_lost = true;
        self.next = Vec::new();
        self.next_sels = Vec::new();
        self.compact_map = Vec::new();
        self.again = true;
    }

    /// The draw item of `mesh`: last step's while a step reads its passes'
    /// inputs, this step's once its items are built.
    pub fn drawn(&self, mesh: ResourceId) -> Option<&Item> {
        self.items.get(&mesh)
    }

    /// The drapes `mesh` wears (last step's, or this step's once built).
    pub fn worn(&self, mesh: ResourceId) -> impl Iterator<Item = &DrapeChoice> + '_ {
        self.items.get(&mesh).into_iter().flat_map(Item::drapes)
    }

    /// The run of `mesh`: (tile served, role), from the capped selection
    /// when the draw set is drawn for it.
    pub(super) fn run(&self, mesh: ResourceId) -> impl Iterator<Item = (TileId, Role)> + '_ {
        let capped = &self.step.capped;
        let (a, b) = if self.capped {
            let from = capped.partition_point(|x| x.0 < mesh);
            let to = from + capped[from..].partition_point(|x| x.0 == mesh);
            (&capped[from..to], None)
        } else {
            (&[][..], Some(mesh))
        };
        let kept = b.into_iter().flat_map(move |m| {
            self.contrib
                .range((m, TileId(0), Role::Exact)..=(m, TileId(u64::MAX), Role::Fallback))
                .map(|((_, t, r), _)| (*t, *r))
        });
        a.iter().map(|x| (x.1, x.2)).chain(kept)
    }

    /// How many tiles `mesh`'s item serves.
    pub fn serves(&self, mesh: ResourceId) -> usize {
        let mut n = 0;
        let mut last = None;
        for (t, _) in self.run(mesh) {
            if last != Some(t) {
                n += 1;
                last = Some(t);
            }
        }
        n
    }

    /// The draw set, for the step's decisions, into `out`: its items
    /// overwritten in place (their drapes and tiles served in their own
    /// room), those beyond this step's dropped.
    pub fn draw_set_into(&self, out: &mut DrawSet) {
        let n = self.items.len();
        out.items.truncate(n);
        for (i, (m, it)) in self.items.iter().enumerate() {
            let item = match out.items.get_mut(i) {
                Some(item) => item,
                None => {
                    out.items.push(DrawItem::new(*m, it.role));
                    &mut out.items[i]
                }
            };
            item.mesh = *m;
            item.role = it.role;
            item.drapes.clear();
            item.drapes.extend(it.drapes().copied());
            item.serves.clear();
            item.serves.extend(self.run(*m).map(|x| x.0));
            item.serves.dedup();
        }
    }

    /// The geometric held tiles, by Morton key (`held`).
    pub fn held_regular(&self) -> &SortedMap<Morton, (TileId, u8)> {
        &self.held_regular
    }

    /// The other held tiles (`held`).
    pub fn held_irregular(&self) -> &Set<TileId> {
        &self.held_irregular
    }

    /// The work the step ranks.
    pub fn jobs(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.jobs.keys().copied()
    }

    /// The lanes that hold work ahead, in order.
    pub fn lanes(&self) -> impl Iterator<Item = Lane> + '_ {
        self.lanes.keys().copied()
    }

    /// The work ahead of `lane` that goes after `after`: its first, after
    /// none.
    pub fn ahead_next(&self, lane: Lane, after: Option<Turn>) -> Option<Turn> {
        let from = after.unwrap_or((0, PriorityKey::FIRST));
        self.ahead
            .range((lane, from.0, from.1)..=(lane, u32::MAX, PriorityKey::LAST))
            .map(|(k, _)| (k.1, k.2))
            .find(|k| Some(*k) != after)
    }

    /// Where `r`'s work ahead is kept, when it has some.
    pub fn filed(&self, r: ResourceId) -> Option<&Filed> {
        self.filed.get(&r)
    }

    /// The loads ahead that wait, by class and level.
    pub fn ahead_queued(&self) -> &PerClass<[u32; LEVELS]> {
        &self.ahead_queued
    }

    /// All the work ahead is read again at the next step.
    pub fn ahead_again(&mut self) {
        self.ahead_stale = true;
    }

    /// `r`'s work ahead is read again at the next step.
    pub fn refile(&mut self, r: ResourceId) {
        self.refile.push(r);
    }

    /// Applies `changes` to the empty slots kept, those kept until a time
    /// counted (`kept_timed`).
    fn keep(&mut self, changes: &mut Changes<Slot, Micros>) {
        for &(s, to) in changes.iter() {
            let from = self.kept_empty.get(&s).copied();
            self.kept_timed -= usize::from(from.is_some_and(timed));
            self.kept_timed += usize::from(to.is_some_and(timed));
        }
        self.kept_empty.apply(changes, |_| {});
    }

    /// The resources the tiles want, in order (the refreshes left out:
    /// they are drawn).
    pub fn wanted(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.wants.keys().map(|k| k.0)
    }

    /// Whether the view waits on something in flight or in transit.
    pub fn view_waits(&self) -> bool {
        !self.inflight.is_empty()
    }

    /// What the view waits on in flight or in transit, as of the ranking.
    pub fn flying(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.inflight.keys().copied()
    }

    /// The draw set's meshes and items, in mesh order.
    pub fn items(&self) -> impl Iterator<Item = (&ResourceId, &Item)> + '_ {
        self.items.iter()
    }

    /// `r` may be cancelled at `t`.
    pub fn deadline(&mut self, t: Micros, r: ResourceId) {
        self.deadlines.push(Reverse((t, r)));
    }

    /// How many deadlines are kept (some for loads long gone).
    pub fn deadlines_len(&self) -> usize {
        self.deadlines.len()
    }

    /// Forgets every deadline (to set those of the loads still going).
    pub fn clear_deadlines(&mut self) {
        self.deadlines.clear();
    }

    /// The deadlines' room brought down to what they hold, when it is far
    /// more.
    pub fn trim_deadlines(&mut self) {
        let n = self.deadlines.len();
        if self.deadlines.capacity() > 4 * n + 256 {
            self.deadlines.shrink_to(2 * n + 64);
        }
    }

    /// The deadlines due at `now`, popped; `None` when they are not kept
    /// (every load is then looked at, and its deadlines kept again).
    pub fn due(&mut self, now: Micros, out: &mut Vec<ResourceId>) -> bool {
        if std::mem::take(&mut self.deadlines_lost) {
            self.deadlines.clear();
            return false;
        }
        while let Some(&Reverse((t, r))) = self.deadlines.peek() {
            if t > now {
                break;
            }
            self.deadlines.pop();
            out.push(r);
        }
        true
    }

    /// The selection's and the draw set's statistics, into `st`.
    pub fn stats(&self, floor_in: bool, short: (u32, u32), st: &mut BudgetStats) {
        let s = &self.sums;
        let sel = self.capped_sel.as_ref().unwrap_or(s);
        st.floor_in = floor_in;
        st.exact += sel.exact;
        st.fallback += sel.fallback;
        st.lost += sel.lost;
        st.fallback_depth_max = st.fallback_depth_max.max(sel.depth());
        st.bare += s.bare;
        st.underdraped += s.underdraped;
        st.held += s.held;
        st.rewants += self.rewanted;
        st.reread_pressure += self.reread.pressure;
        st.reread_price += self.reread.price;
        st.reread_shed += self.reread.shed;
        st.deficit.mesh_under_tiles += sel.fallback;
        st.deficit.mesh_under_levels += sel.depth_levels();
        st.deficit.mesh_over_tiles += s.held;
        st.deficit.imagery_under_tiles += s.under_tiles;
        st.deficit.imagery_under_levels += s.under_levels;
        st.deficit.imagery_short_layers += short.0;
        st.deficit.imagery_short_levels += short.1;
        st.deficit.imagery_over_tiles += s.over_tiles;
        st.deficit.imagery_over_levels += s.over_levels;
        for (b, n) in st.imagery_over_terrain.iter_mut().zip(&s.over_terrain) {
            *b += n;
        }
    }

    /// Whether the floor is in: every floor tile the need lists drawable
    /// with its floor drapes, and the need lists one at least.
    pub fn floor_in(&self) -> bool {
        !self.floor.is_empty() && self.floor_missing == 0
    }
}

impl Budget {
    /// The passes after the need: drape levels, the floor, the selection,
    /// the draw set, the wants and the refreshes, each unit read again only
    /// if what it reads may have changed (the module documentation).
    /// `named` are the tiles the need's change named — a whole need's
    /// too, the tiles it lists and those it dropped — with their tree
    /// positions before, whether they were wanted, and what changed.
    pub(super) fn downstream(
        &mut self,
        tiles: &SortedMap<TileId, TileNeed>,
        named: &[Named],
        presence: &dyn PresenceOracle,
        st: &mut BudgetStats,
    ) -> Taken {
        let batch = self.cfg.policy == Policy::Batch;
        let full = !self.down.ready || self.down.again || batch;
        let mut l = std::mem::take(&mut self.down.step);

        // What changed in the arena since the passes last read it: the
        // drawable copies (every pass reads them), and the tiers (the
        // levels read them). Loads and transits are the work's alone.
        l.logged.clear();
        l.tiered.clear();
        l.all.clear();
        let changes = self.arena.changes();
        let new = &changes[self.down.seen.min(changes.len())..];
        self.walk(new.len());
        for &(r, what) in new {
            add(&mut l.all, [r]);
            if what & Change::GPU != 0 {
                l.logged.push(r);
            }
            if what & (Change::GPU | Change::CPU | Change::TIER) != 0 {
                l.tiered.push(r.tile());
            }
        }
        self.down.seen = changes.len();
        l.logged.sort_unstable();
        l.logged.dedup();

        // The tree: the held ancestry and the prune's support follow the
        // named tiles whose place or membership changed (in motion, most
        // tiles are named for their floats alone).
        l.relinked.clear();
        l.relinked.extend(
            named
                .iter()
                .filter(|x| x.moved() || x.was_wanted() != tiles.get(&x.tile).is_some()),
        );
        self.walk(named.len());
        let relinked = std::mem::take(&mut l.relinked);
        l.pairs.clear();
        self.ancestry_follow(&relinked, full, &mut l);
        self.support_follow(&relinked, tiles);
        l.relinked = relinked;

        // The tiles read again: named for their shape or place, or whose
        // drawable copies changed.
        // (Units that read a tile's last item are read again through the
        // readers, below, when it changed.)
        let oracle = presence.generation();
        let mut next = std::mem::take(&mut self.down.next);
        next.sort_unstable();
        next.dedup();
        l.dirty.clear();
        add(&mut l.dirty, l.logged.iter().map(|r| r.tile()));
        if full {
            add(&mut l.dirty, tiles.keys().copied());
            add(&mut l.dirty, self.down.sel.keys().copied());
            add(&mut l.dirty, self.down.floor.keys().copied());
            add(&mut l.dirty, self.down.wants.keys().map(|r| r.0.tile()));
        } else {
            add(
                &mut l.dirty,
                named
                    .iter()
                    .filter(|x| x.shaped() || x.moved())
                    .map(|x| x.tile),
            );
        }
        l.dirty.sort_unstable();
        l.dirty.dedup();
        // Their levels; those that moved (the hysteresis reads the last);
        // those that asked the presence index, when its answers may have
        // changed; every one under a new LOD scale. A level that does not
        // move changes nothing past it.
        l.lev.clear();
        add(&mut l.lev, l.dirty.iter().copied());
        // A named tile's footprint may have moved.
        l.named.clear();
        l.named.extend(named.iter().map(|x| x.tile));
        add(&mut l.lev, l.named.iter().copied());
        add(&mut l.lev, l.tiered.iter().copied());
        if !full {
            add(&mut l.lev, self.down.levels_moved.keys().copied());
            if oracle.is_none() || oracle != self.down.oracle {
                add(&mut l.lev, self.down.levels_far.keys().copied());
            }
            if self.down.scale != self.scale {
                self.walk(tiles.len());
                add(
                    &mut l.lev,
                    tiles
                        .iter()
                        .filter(|(_, tn)| self.draped(tn))
                        .map(|(t, _)| *t),
                );
            }
        }
        l.lev.sort_unstable();
        l.lev.dedup();

        // The selections and items read again: the dirty tiles', those that
        // read what changed of a tile, those whose held ancestry changed.
        l.sels.clear();
        add(&mut l.sels, l.dirty.iter().copied());
        add(&mut l.sels, l.pairs.iter().copied());
        add(&mut l.sels, self.down.next_sels.drain(..));
        l.items.clear();
        if !full {
            let changed = l
                .logged
                .iter()
                .map(|r| match r {
                    ResourceId::Mesh(t) => (*t, MESH),
                    // A sea is worn with its tile's drapes.
                    ResourceId::Drape { tile, .. } | ResourceId::Sea { tile, .. } => {
                        (*tile, DRAPES)
                    }
                })
                .chain(next.iter().map(|t| (*t, WORN)))
                .chain(named.iter().filter(|x| x.moved()).map(|x| (x.tile, PLACE)));
            for (x, what) in changed {
                let lo = (x, TileId(0), Unit::SEL);
                let hi = (x, TileId(u64::MAX), Unit::ITEM);
                for ((_, t, tag), _) in self
                    .down
                    .readers
                    .range(lo..=hi)
                    .filter(|(_, w)| **w & what != 0)
                {
                    self.walk(1);
                    match *tag {
                        Unit::SEL => add(&mut l.sels, [*t]),
                        _ => add(&mut l.items, [ResourceId::Mesh(*t)]),
                    }
                }
            }
        }
        next.clear();
        self.down.next = next;
        l.sels.sort_unstable();
        l.sels.dedup();
        if full {
            // Every unit is read: who reads what is rebuilt with them.
            self.down.reach.clear();
            self.down.readers.clear();
        }

        #[cfg(debug_assertions)]
        let last = (self.imagery_prev.clone(), self.imagery_stood_in.clone());
        #[cfg(debug_assertions)]
        self.check_ancestry();
        self.levels_pass(tiles, presence, &mut l);
        st.levels_moved = sat_u32(l.moved.len());
        #[cfg(debug_assertions)]
        self.check_levels(tiles, presence, &last.0, &last.1);
        self.floor_pass(tiles, &mut l);
        if !full {
            // A selection reads its tile's drape levels (the fine until its
            // replacement) and its quadtree siblings' (all or nothing): it
            // is read again when its levels moved, and when a sibling was
            // named for its shape, place or membership.
            add(&mut l.sels, l.moved.iter().copied());
            for x in named {
                if x.shaped() || x.moved() || x.was_wanted() != tiles.get(&x.tile).is_some() {
                    self.walk(1);
                    if let Some(kids) = geometric_parent(x.tile).and_then(geometric_children) {
                        add(&mut l.sels, kids);
                    }
                }
            }
            l.sels.sort_unstable();
            l.sels.dedup();
        }
        self.selection_pass(tiles, full, &mut l);
        #[cfg(debug_assertions)]
        self.check_selection(tiles);
        let floor_in = self.down.floor_in();
        self.items_pass(tiles, full, floor_in, &mut l);
        let pressure_moved =
            (self.down.pressure == Pressure::Normal) != (self.pressure == Pressure::Normal);
        let shed_moved = self.down.shedding != self.shedding;
        let moved = WantsMoved {
            pressure: pressure_moved,
            shed: shed_moved,
            price: self.down.repriced,
        };
        self.wants_pass(tiles, full, moved, &mut l);
        self.refresh_pass(full, &mut l);
        #[cfg(debug_assertions)]
        self.check_wants(tiles);

        self.down.stats(floor_in, self.short_sums, st);
        self.down.scale = self.scale;
        self.down.pressure = self.pressure;
        self.down.shedding = self.shedding;
        self.down.oracle = oracle;
        self.down.ready = true;
        self.down.again = false;
        self.down.repriced = false;
        self.down.step = l;
        Taken {
            full,
            wants: std::mem::take(&mut self.down.wants),
            refresh: std::mem::take(&mut self.down.refresh),
            coarsening: if self.down.capped {
                std::mem::take(&mut self.down.capped_coarsening)
            } else {
                std::mem::take(&mut self.down.coarsening)
            },
        }
    }

    /// The urgency tier this resource was wanted at by the last step, if
    /// it was: why a held copy is held. Read only, for the reservoir view.
    pub(super) fn wanted_urgency(&self, r: ResourceId) -> Option<Urgency> {
        let k = ByTile(r);
        self.down
            .wants
            .get(&k)
            .or_else(|| self.down.refresh.get(&k))
            .map(|w| w.urgency)
    }

    /// Why the last step wanted `r`, if it did ([`crate::Budget::want_reason`]).
    pub(super) fn want_reason_impl(&self, r: ResourceId) -> Option<super::score::WantReason> {
        let k = ByTile(r);
        self.down
            .wants
            .get(&k)
            .or_else(|| self.down.refresh.get(&k))
            .map(|w| super::score::WantReason::of(w.urgency, w.q.use_kind))
    }

    /// Puts back what the step took.
    pub(super) fn put_back(&mut self, t: Taken) {
        self.down.wants = t.wants;
        self.down.refresh = t.refresh;
        if self.down.capped {
            self.down.capped_coarsening = t.coarsening;
        } else {
            self.down.coarsening = t.coarsening;
        }
    }

    /// Counts a gap of `imagery_short` in (`on`) or out of its sums.
    fn short_sum(&mut self, gap: Option<u32>, on: bool) {
        let Some(g) = gap else {
            return;
        };
        let (n, levels) = &mut self.short_sums;
        if on {
            *n += 1;
            *levels += g;
        } else {
            *n -= 1;
            *levels -= g;
        }
    }

    /// The drape levels of the tiles in `l.lev` that ask for drapes, and
    /// the levels their terrain denies them, written to `imagery_prev`; the
    /// tiles whose levels moved (either), into `l.moved`.
    fn levels_pass(
        &mut self,
        tiles: &SortedMap<TileId, TileNeed>,
        presence: &dyn PresenceOracle,
        l: &mut StepLists,
    ) {
        l.moved.clear();
        self.walk(l.lev.len());
        for i in 0..l.lev.len() {
            let t = l.lev[i];
            let (mut asked, mut moved) = (false, false);
            if let Some(tn) = tiles.get(&t).filter(|tn| self.draped(tn)) {
                let capped = self.drape_levels(
                    t,
                    tn,
                    presence,
                    self.kept_levels(),
                    &mut l.levels,
                    &mut asked,
                );
                for &(layer, level, footprint, full) in &l.levels {
                    let key = (t, layer);
                    let read = DrapeLevel { level, capped };
                    if self.imagery_prev.insert(key, read) != Some(read) {
                        moved = true;
                    }
                    // A move of the hysteresis' own level is a move too:
                    // the next step reads it.
                    let stood = if footprint == level {
                        self.imagery_stood_in.remove(&key).is_some()
                    } else {
                        self.imagery_stood_in.insert(key, footprint) != Some(footprint)
                    };
                    moved |= stood;
                    let gap = full.saturating_sub(level);
                    let was = if gap > 0 {
                        self.imagery_short.insert(key, gap)
                    } else {
                        self.imagery_short.remove(&key)
                    };
                    self.short_sum(was, false);
                    self.short_sum((gap > 0).then_some(gap), true);
                }
            }
            if moved {
                l.moved.push(t);
            }
            let d = &self.down;
            if d.levels_moved.contains_key(&t) != moved {
                l.c_moved.push((t, moved.then_some(())));
            }
            if d.levels_far.contains_key(&t) != asked {
                l.c_far.push((t, asked.then_some(())));
            }
        }
        self.down.levels_moved.apply(&mut l.c_moved, |_| {});
        self.down.levels_far.apply(&mut l.c_far, |_| {});
        // The deficit's dwell counts from the last change of a tile's level
        // (spec §5.3): a tile whose level moves is not expected to keep it,
        // and is not fetched at every one. Not from a change of its place: a
        // moving camera changes that at every step, and an eased one long
        // after the levels have come to rest.
        let now = self.now;
        for &t in &l.moved {
            let range = (t, LayerId(0))..=(t, LayerId(u16::MAX));
            for (k, _) in self.imagery_prev.range(range) {
                self.level_since.insert(*k, now);
            }
        }
    }

    /// Whether each dirty floor tile is in.
    fn floor_pass(&mut self, tiles: &SortedMap<TileId, TileNeed>, l: &mut StepLists) {
        self.walk(l.dirty.len());
        for i in 0..l.dirty.len() {
            let t = l.dirty[i];
            let now = tiles
                .get(&t)
                .filter(|tn| self.is_floor(tn.need.class, tn.need.level))
                .map(|tn| self.floor_ready(t, tn));
            let d = &mut self.down;
            let before = d.floor.get(&t).copied();
            if before == now {
                continue;
            }
            put(&mut d.floor, &mut l.c_floor, t, now);
            if before == Some(false) {
                d.floor_missing -= 1;
            }
            if now == Some(false) {
                d.floor_missing += 1;
            }
        }
        self.down.floor.apply(&mut l.c_floor, |_| {});
    }

    /// The layers drawn tile `t` asks for, into `out`.
    fn layers_of(
        &self,
        t: TileId,
        tn: &TileNeed,
        drapes: &mut Vec<(LayerId, u32)>,
        out: &mut Vec<LayerId>,
    ) {
        self.drapes_of(t, tn, drapes);
        out.clear();
        out.extend(drapes.iter().map(|x| x.0));
    }

    /// `u` read again: what it read of other tiles was `old`, is `new`
    /// (both by tile); the batches of who reads what follow.
    fn reread(
        u: Unit,
        old: &[(TileId, u8)],
        new: &[(TileId, u8)],
        d: &mut Downstream,
        c_reach: &mut Changes<(TileId, u8, TileId), u8>,
        c_readers: &mut Changes<(TileId, TileId, u8), u8>,
    ) {
        if old == new {
            return;
        }
        // By tile; a tile read in both, its kinds compared.
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            let (o, n) = (old.get(i), new.get(j));
            let (t, ow, nw) = match (o, n) {
                (Some(a), Some(b)) if a.0 == b.0 => {
                    i += 1;
                    j += 1;
                    (a.0, a.1, b.1)
                }
                (Some(a), Some(b)) if a.0 < b.0 => {
                    i += 1;
                    (a.0, a.1, 0)
                }
                (Some(a), None) => {
                    i += 1;
                    (a.0, a.1, 0)
                }
                (_, Some(b)) => {
                    j += 1;
                    (b.0, 0, b.1)
                }
                (None, None) => break,
            };
            if ow == nw {
                continue;
            }
            let w = (nw != 0).then_some(nw);
            put(&mut d.reach, c_reach, (u.0, u.1, t), w);
            put(&mut d.readers, c_readers, (t, u.0, u.1), w);
        }
    }

    /// What unit `u` last read of other tiles, into `out`.
    fn reach_of(&self, u: Unit, out: &mut Vec<(TileId, u8)>) {
        out.clear();
        out.extend(
            self.down
                .reach
                .range((u.0, u.1, TileId(0))..=(u.0, u.1, TileId(u64::MAX)))
                .map(|((.., t), w)| (*t, *w)),
        );
    }

    /// The selection of the tiles in `l.sels`, uncapped; the meshes whose
    /// runs changed, added to `l.items`. Every drawn tile when `full`.
    fn selection_pass(
        &mut self,
        tiles: &SortedMap<TileId, TileNeed>,
        full: bool,
        l: &mut StepLists,
    ) {
        if full {
            add(
                &mut l.sels,
                tiles
                    .iter()
                    .filter(|(_, n)| n.membership == Membership::Drawn)
                    .map(|(t, _)| *t),
            );
            l.sels.sort_unstable();
            l.sels.dedup();
        }
        self.walk(l.sels.len());
        for i in 0..l.sels.len() {
            let t = l.sels[i];
            let new = match tiles.get(&t) {
                Some(tn) if tn.membership == Membership::Drawn => {
                    self.layers_of(t, tn, &mut l.drapes, &mut l.layers);
                    l.reach.clear();
                    let c = self.select_tile(
                        t,
                        tn.need.class,
                        &l.drapes,
                        tiles,
                        None,
                        &mut l.entries,
                        &mut l.reach,
                    );
                    l.reach.beyond(t, &mut l.beyond);
                    Some(c)
                }
                _ => {
                    l.entries.clear();
                    l.beyond.clear();
                    None
                }
            };
            if full {
                l.old_reach.clear();
            } else {
                self.reach_of(Unit::sel(t), &mut l.old_reach);
            }
            Self::reread(
                Unit::sel(t),
                &l.old_reach,
                &l.beyond,
                &mut self.down,
                &mut l.c_reach,
                &mut l.c_readers,
            );
            let d = &mut self.down;
            let old = d.sel.get(&t).copied();
            sel_entries(t, old.as_ref(), &d.entries, &mut l.old_entries);
            if old == new && l.old_entries == l.entries {
                continue;
            }
            if old != new {
                put(&mut d.sel, &mut l.c_sel, t, new);
            }
            if l.old_entries != l.entries {
                let (oe, ne) = (&l.old_entries, &l.entries);
                let (c_contrib, items) = (&mut l.c_contrib, &mut l.items);
                diff(oe, ne, |(m, role), came| {
                    c_contrib.push(((m, t, role), came.then_some(())));
                    items.push(m);
                });
                // The rows of a tile not drawn as itself.
                let rows = |c: Option<&TileSelection>| c.is_some_and(|c| !c.exact);
                let c_entries = &mut l.c_entries;
                if rows(old.as_ref()) {
                    for &(m, role) in oe {
                        c_entries.push(((t, m, role), None));
                    }
                }
                if rows(new.as_ref()) {
                    for &(m, role) in ne {
                        c_entries.push(((t, m, role), Some(())));
                    }
                }
            }
            if let Some(o) = &old {
                d.sums.selection(o, false);
            }
            if let Some(n) = &new {
                d.sums.selection(n, true);
            }
            let held = new.is_some_and(|n| n.held);
            if d.coarsening.contains_key(&t) != held {
                l.c_coarsening.push((t, held.then_some(())));
            }
        }
        let d = &mut self.down;
        d.sel.apply(&mut l.c_sel, |_| {});
        d.entries.apply(&mut l.c_entries, |_| {});
        d.contrib.apply(&mut l.c_contrib, |_| {});
        d.coarsening.apply(&mut l.c_coarsening, |_| {});
        d.reach.apply(&mut l.c_reach, |_| {});
        d.readers.apply_unordered(&mut l.c_readers, |_| {});
    }

    /// The draw set: the items of the meshes whose runs changed, serving a
    /// dirty tile (its layers, its levels), of a dirty tile, or reading
    /// what changed of another; or, capped to the floor, every item from a
    /// whole selection.
    fn items_pass(
        &mut self,
        tiles: &SortedMap<TileId, TileNeed>,
        full: bool,
        floor_in: bool,
        l: &mut StepLists,
    ) {
        // P1.1 (b): coarse ground before any refinement. While wanted
        // ground is lost and the floor not in, no ground finer than the
        // floor is drawn: the whole selection is read again, the ground's
        // capped (only ground is ever lost, `select_tile`).
        let cap = self
            .cfg
            .pinned_level
            .filter(|_| self.down.sums.lost > 0 && !floor_in);
        let mut capped = std::mem::take(&mut l.capped);
        capped.clear();
        let capped_run = cap.map(|p| {
            let mut sums = Sums::default();
            let mut coarsening = Set::default();
            self.walk(tiles.len());
            for (t, tn) in tiles
                .iter()
                .filter(|(_, n)| n.membership == Membership::Drawn)
            {
                self.layers_of(*t, tn, &mut l.drapes, &mut l.layers);
                l.reach.clear();
                // The ground is capped; a 3D Tiles tile is drawn as it would
                // be: it holds no ground back, and no ground holds it back.
                let class = tn.need.class;
                let cap = class.is_ground().then_some(p);
                let c = self.select_tile(
                    *t,
                    class,
                    &l.drapes,
                    tiles,
                    cap,
                    &mut l.entries,
                    &mut l.reach,
                );
                sums.selection(&c, true);
                if c.held {
                    coarsening.insert(*t, ());
                }
                capped.extend(l.entries.iter().map(|(m, role)| (*m, *t, *role)));
            }
            capped.sort_unstable();
            (sums, coarsening)
        });
        let rebuild_all = full || capped_run.is_some() || self.down.capped;
        let mut dirty = std::mem::take(&mut l.items);
        if rebuild_all {
            add(&mut dirty, self.down.items.keys().copied());
            if capped_run.is_some() {
                add(&mut dirty, capped.iter().map(|x| x.0));
            } else {
                add(&mut dirty, self.down.contrib.keys().map(|x| x.0));
            }
        } else {
            // A dirty tile's own mesh (its resources, its place), and those
            // serving it; a moved tile's too (a held mesh reads its levels, a
            // mesh serving it dresses for them).
            for &t in l.dirty.iter().chain(&l.moved) {
                add(&mut dirty, [ResourceId::Mesh(t)]);
                if let Some(c) = self.down.sel.get(&t) {
                    sel_entries(t, Some(c), &self.down.entries, &mut l.entries);
                    add(&mut dirty, l.entries.iter().map(|e| e.0));
                }
            }
        }
        dirty.sort_unstable();
        dirty.dedup();
        // Every item from scratch, before any is replaced: they read last
        // step's draw set.
        #[cfg(debug_assertions)]
        let expected = self.all_items(tiles, capped_run.as_ref().map(|_| &capped[..]));
        l.wants_dirty.clear();
        l.drawn.clear();
        l.worn.clear();
        self.walk(dirty.len());
        for &m in &dirty {
            l.run.clear();
            if capped_run.is_some() {
                let from = capped.partition_point(|x| x.0 < m);
                l.run.extend(
                    capped[from..]
                        .iter()
                        .take_while(|x| x.0 == m)
                        .map(|x| (x.1, x.2)),
                );
            } else {
                let lo = (m, TileId(0), Role::Exact);
                let hi = (m, TileId(u64::MAX), Role::Fallback);
                l.run.extend(
                    self.down
                        .contrib
                        .range(lo..=hi)
                        .map(|((_, t, r), _)| (*t, *r)),
                );
            }
            l.reach.clear();
            l.beyond.clear();
            let new = if l.run.is_empty() {
                None
            } else {
                let built = l.built.get_or_insert_with(|| DrawItem::new(m, Role::Exact));
                let drapes = |s: TileId, out: &mut Vec<(LayerId, u32)>| match tiles.get(&s) {
                    Some(tn) => {
                        self.drapes_of(s, tn, out);
                        self.capped_of(tn)
                    }
                    None => {
                        out.clear();
                        0
                    }
                };
                let stats = self.build_item(m, &l.run, drapes, &mut l.reach, &mut l.bufs, built);
                l.reach.beyond(m.tile(), &mut l.beyond);
                Some(stats)
            };
            if full {
                l.old_reach.clear();
            } else {
                self.reach_of(Unit::item(m), &mut l.old_reach);
            }
            Self::reread(
                Unit::item(m),
                &l.old_reach,
                &l.beyond,
                &mut self.down,
                &mut l.c_reach,
                &mut l.c_readers,
            );
            self.replace_item(m, new, l);
        }
        let d = &mut self.down;
        d.items.apply(&mut l.c_items, |_| {});
        d.reach.apply(&mut l.c_reach, |_| {});
        d.readers.apply_unordered(&mut l.c_readers, |_| {});
        self.wear(l);
        #[cfg(debug_assertions)]
        self.check_items(&expected);
        // The selection's statistics: the capped one's while capped.
        match capped_run {
            Some((sums, coarsening)) => {
                let d = &mut self.down;
                d.capped = true;
                d.capped_coarsening = coarsening;
                d.capped_sel = Some(sums);
            }
            None => {
                self.down.capped = false;
                self.down.capped_sel = None;
            }
        }
        l.items = dirty;
        l.capped = capped;
    }

    /// The item of `m` as built — `l.built` with `stats`, or none — in place
    /// of the one kept, in the batch; what changed follows: the
    /// statistics, the drapes worn, the drawn mark of `m`, the held set (at
    /// the step's end), the wants of `m`'s tile, and what read `m`'s last
    /// item (next step).
    fn replace_item(&mut self, m: ResourceId, stats: Option<ItemStats>, l: &mut StepLists) {
        let d = &mut self.down;
        let old = d.items.get(&m);
        let same = match (old, stats, &l.built) {
            (Some(a), Some(st), Some(b)) => a.same(b, &st),
            (None, None, _) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A drape it wore that the new item replaces, for the same layer:
        // where the crossfade may start (`fade`). Only the drapes that
        // changed, so the bookkeeping is the transitions', not the items'.
        // A layer and its substitute are one picture of the ground: a drape
        // of the other is a replacement too. A mesh that leaves the draw
        // set, and one whose item changed: where a zoom's swap may hand a
        // picture from one mesh to another.
        match (old, &l.built, stats) {
            (Some(o), Some(b), Some(_)) => {
                for was in o.drapes() {
                    let replaced = b
                        .drapes
                        .iter()
                        .find(|now| now.layer.base() == was.layer.base())
                        .is_some_and(|now| {
                            now.layer != was.layer
                                || now.resource != was.resource
                                || !crate::fade::same_uv(now.uv, was.uv)
                        });
                    if replaced {
                        self.fades.note(m, *was);
                    }
                }
                self.fades.touch(m);
            }
            (None, Some(_), Some(_)) => self.fades.enter(m),
            (Some(o), _, None) => {
                for was in o.drapes() {
                    self.fades.vanish(m, *was);
                }
            }
            _ => {}
        }
        let new = match (stats, &l.built) {
            (Some(st), Some(b)) => Some(Item::of(b, st)),
            _ => None,
        };
        add(&mut d.next, [m.tile()]);
        l.wants_dirty.push(m.tile());
        if let Some(o) = old {
            d.sums.item(o, false);
            l.worn.extend(o.drapes().flat_map(worn_by).map(|r| (r, -1)));
        }
        if let Some(n) = &new {
            d.sums.item(n, true);
            l.worn.extend(n.drapes().flat_map(worn_by).map(|r| (r, 1)));
        }
        let held = |i: Option<&Item>| i.is_some_and(|i| i.role != Role::Fallback);
        if held(old) != held(new.as_ref()) {
            d.held_changes.push((m.tile(), held(new.as_ref())));
        }
        if old.is_some() != new.is_some() {
            let on = new.is_some();
            if let Some(s) = self.arena.find(m) {
                self.arena.mark(s, Mark::Drawn, on);
            }
            l.drawn.push(m);
        }
        put(&mut self.down.items, &mut l.c_items, m, new);
    }

    /// The drapes worn: this step's counts applied, each drape that starts
    /// or stops being worn marked drawn or not.
    fn wear(&mut self, l: &mut StepLists) {
        if l.worn.is_empty() {
            return;
        }
        l.worn.sort_unstable_by_key(|w| w.0);
        for run in l.worn.chunk_by(|a, b| a.0 == b.0) {
            let r = run[0].0;
            let delta: i32 = run.iter().map(|x| x.1).sum();
            if delta == 0 {
                continue;
            }
            let before = self.down.worn.get(&r).copied().unwrap_or(0);
            let after = u32::try_from(i64::from(before) + i64::from(delta)).unwrap_or(0);
            put(
                &mut self.down.worn,
                &mut l.c_worn,
                r,
                (after > 0).then_some(after),
            );
            if (before > 0) != (after > 0) {
                if let Some(s) = self.arena.find(r) {
                    self.arena.mark(s, Mark::Drawn, after > 0);
                }
                l.drawn.push(r);
            }
        }
        l.worn.clear();
        self.down.worn.apply(&mut l.c_worn, |_| {});
    }

    /// The wants of the tiles whose need, levels, mesh or mesh's item
    /// changed (every tile's when `all`, those that read the pressure when
    /// it moved to or from `Normal`, those that read the deficit's dwell
    /// when the restore cost pricing it moved, those with water when the
    /// optional classes' shedding moved: `moved`); the resources whose want
    /// changed, into `l.wants`.
    fn wants_pass(
        &mut self,
        tiles: &SortedMap<TileId, TileNeed>,
        all: bool,
        moved: WantsMoved,
        l: &mut StepLists,
    ) {
        let WantsMoved {
            pressure,
            shed,
            price,
        } = moved;
        l.wants.clear();
        let meshes_in = self.meshes_in(tiles);
        let mut dirty = std::mem::take(&mut l.wants_dirty);
        add(&mut dirty, l.dirty.iter().copied());
        add(&mut dirty, l.named.iter().copied());
        add(&mut dirty, l.moved.iter().copied());
        // The deficit wants that fell due.
        let now = self.now;
        self.down.rewanted = 0;
        self.down.reread = Reread::default();
        while let Some(&Reverse((at, t))) = self.down.rewant.peek() {
            if at > now {
                break;
            }
            self.down.rewant.pop();
            if self.down.rewant_at.get(&t) == Some(&at) {
                self.down.rewant_at.remove(&t);
                self.down.rewanted += 1;
                dirty.push(t);
            }
        }
        if all {
            add(&mut dirty, tiles.keys().copied());
            add(&mut dirty, self.down.wants.keys().map(|r| r.0.tile()));
        } else {
            if pressure {
                self.down.reread.pressure = sat_u32(self.down.pressure_readers.len());
                add(&mut dirty, self.down.pressure_readers.iter().copied());
            }
            if price {
                self.walk(self.down.deficit_readers.len());
                self.down.reread.price = sat_u32(self.down.deficit_readers.len());
                add(&mut dirty, self.down.deficit_readers.keys().copied());
            }
            if shed {
                // A tile with water wants its seas, or no longer does.
                self.walk(self.down.shed_readers.len());
                self.down.reread.shed = sat_u32(self.down.shed_readers.len());
                add(&mut dirty, self.down.shed_readers.keys().copied());
            }
        }
        // A tile's level and item are read by its quadtree parent too when
        // that parent is an ancestor of what is drawn: the stand-in it may
        // ask for (`Budget::stand_ins_of`); and its membership, when that
        // parent reads the deficit: a parent whose children load as its
        // swap's blockers does not fetch its own level (`replacing`). By
        // the id, not the tree: a child that left the need is read by its
        // parent all the same.
        if !all {
            let read = dirty.len();
            self.walk(read);
            for i in 0..read {
                let Some(p) = super::held::geometric_parent(dirty[i]) else {
                    continue;
                };
                if self.down.deficit_readers.contains_key(&p)
                    || tiles
                        .get(&p)
                        .is_some_and(|pn| pn.membership == Membership::Ancestor)
                {
                    dirty.push(p);
                }
            }
        }
        dirty.sort_unstable();
        dirty.dedup();
        self.walk(dirty.len());
        for &t in &dirty {
            let reads = match tiles.get(&t) {
                Some(tn) => {
                    let item = self.down.drawn(ResourceId::Mesh(t));
                    let mut reread = None;
                    let reads = self.tile_wants(
                        t,
                        tn,
                        tiles,
                        item,
                        meshes_in,
                        &mut l.drapes,
                        &mut l.tile_wants,
                        &mut reread,
                    );
                    // One live entry per tile, the earliest: a later time
                    // waits behind it (the tile read then registers it
                    // again), so a tile read every step pushes once.
                    let kept = self.down.rewant_at.get(&t).copied();
                    match (reread, kept) {
                        (Some(at), k) if k.is_none_or(|k| at < k) => {
                            self.down.rewant_at.insert(t, at);
                            self.down.rewant.push(Reverse((at, t)));
                        }
                        _ => {}
                    }
                    reads
                }
                None => {
                    l.tile_wants.clear();
                    self.down.rewant_at.remove(&t);
                    Reads::default()
                }
            };
            if self.down.deficit_readers.contains_key(&t) != reads.deficit {
                l.c_deficit.push((t, reads.deficit.then_some(())));
            }
            if self.down.shed_readers.contains_key(&t) != reads.shed {
                l.c_shed.push((t, reads.shed.then_some(())));
            }
            let readers = &mut self.down.pressure_readers;
            let shifted = match (readers.binary_search(&t), reads.pressure) {
                (Err(i), true) => {
                    readers.insert(i, t);
                    readers.len() - i
                }
                (Ok(i), false) => {
                    readers.remove(i);
                    readers.len() - i + 1
                }
                _ => 0,
            };
            self.walk(shifted);
            // The tile's wants as kept, each with its place: one search for
            // the tile, none for a want that changes (written where it is;
            // the map's insertions and removals wait for the pass's end, so
            // the places hold).
            l.old_wants.clear();
            let lo = ByTile(ResourceId::Mesh(t));
            let hi = ByTile(ResourceId::last_of(t));
            l.old_wants.extend(
                self.down
                    .wants
                    .range_placed(lo..=hi)
                    .map(|(p, k, w)| (k.0, *w, p)),
            );
            self.walk(l.old_wants.len());
            // Both lists by resource: a merge.
            let (old, new) = (&l.old_wants, &l.tile_wants);
            let wants = &mut self.down.wants;
            let (mut i, mut j) = (0, 0);
            while i < old.len() || j < new.len() {
                let r = match (old.get(i), new.get(j)) {
                    (Some(a), Some(b)) if a.0 == b.0 => {
                        i += 1;
                        j += 1;
                        if a.1 == b.2 {
                            continue;
                        }
                        *wants.at_mut(a.2) = b.2;
                        b.0
                    }
                    (Some(a), Some(b)) if a.0 < b.0 => {
                        i += 1;
                        l.c_wants.push((ByTile(a.0), None));
                        a.0
                    }
                    (Some(a), None) => {
                        i += 1;
                        l.c_wants.push((ByTile(a.0), None));
                        a.0
                    }
                    (_, Some(b)) => {
                        j += 1;
                        l.c_wants.push((ByTile(b.0), Some(b.2)));
                        b.0
                    }
                    (None, None) => break,
                };
                l.wants.push(r);
            }
        }
        self.down.wants.apply(&mut l.c_wants, |_| {});
        self.down.deficit_readers.apply(&mut l.c_deficit, |_| {});
        self.down.shed_readers.apply(&mut l.c_shed, |_| {});
        // A zoom out's burst of readers does not keep its room.
        let readers = &mut self.down.pressure_readers;
        if readers.capacity() > 4 * readers.len() + 4 {
            readers.shrink_to(2 * readers.len());
        }
        l.wants_dirty = dirty;
    }

    /// Drawn content of an older epoch is refreshed, new before old: read
    /// again whenever some GPU copy is stale, or a refresh was wanted.
    fn refresh_pass(&mut self, full: bool, l: &mut StepLists) {
        if !(full || !self.down.refresh.is_empty() || self.any_stale()) {
            return;
        }
        let mut fresh = std::mem::take(&mut l.refresh);
        fresh.clear();
        for (m, i) in self.down.items.iter() {
            self.walk(1 + i.drapes().count());
            for r in std::iter::once(*m).chain(i.drapes().map(|x| x.resource)) {
                if self.down.wants.contains_key(&ByTile(r)) {
                    continue;
                }
                if let Some(w) = self.refresh_of(r) {
                    fresh.push((r, w));
                }
            }
        }
        // The first refresh of a resource listed twice (a stable sort), by
        // tile, as the map keeps them.
        fresh.sort_by_key(|e| ByTile(e.0));
        fresh.dedup_by_key(|e| e.0);
        // The refreshes that came, went or changed.
        let old = &self.down.refresh;
        for (r, w) in old.iter() {
            if fresh
                .binary_search_by_key(r, |e| ByTile(e.0))
                .map(|i| fresh[i].1)
                != Ok(*w)
            {
                l.wants.push(r.0);
            }
        }
        for (r, w) in &fresh {
            if old.get(&ByTile(*r)) != Some(w) {
                l.wants.push(*r);
            }
        }
        self.down
            .refresh
            .rebuild(fresh.iter().map(|(r, w)| (ByTile(*r), *w)));
        l.refresh = fresh;
    }

    /// The held ancestry follows the tree positions the need changed: the
    /// held tiles whose walk passed a named tile, or are named, walk again
    /// (as the positions were, as they are); the tiles their walks reach
    /// differently, into `l.pairs`. Read whole from the held set when it is
    /// not kept.
    fn ancestry_follow(&mut self, named: &[Named], full: bool, l: &mut StepLists) {
        if full || !self.down.ancestry_ready {
            self.held_rebuild();
            return;
        }
        if named.is_empty() {
            return;
        }
        let before = |t: TileId| match named.binary_search_by_key(&t, |x| x.tile) {
            Ok(i) => named[i].before(),
            Err(_) => self.tiles.get(&t).copied(),
        };
        l.held.clear();
        // The held tiles whose walk passed a named tile: the geometric ones
        // from each named tile's interval, the others each walked once
        // against the named list (`held_under`'s union, not one walk of
        // every irregular held tile per named tile).
        l.named.clear();
        for &Named { tile: x, .. } in named {
            if self.held_last.contains_key(&x) {
                l.held.push(x);
            }
            l.held.extend(self.held_regular_under(x).map(|(h, _)| h));
            l.named.push(x);
        }
        self.irregular_reaching(&l.named, before, &mut l.held);
        l.held.sort_unstable();
        l.held.dedup();
        #[cfg(debug_assertions)]
        {
            let mut all: Vec<TileId> = Vec::new();
            for &Named { tile: x, .. } in named {
                if self.held_last.contains_key(&x) {
                    all.push(x);
                }
                all.extend(self.held_under(x, before).map(|(h, _)| h));
            }
            all.sort_unstable();
            all.dedup();
            assert_eq!(all, l.held, "the held tiles to walk again, one walk each");
        }
        for i in 0..l.held.len() {
            let h = l.held[i];
            Self::chain_of(h, before, &mut l.chain);
            Self::chain_of(h, |t| self.tiles.get(&t).copied(), &mut l.chain_now);
            self.walk(2 + l.chain.len() + l.chain_now.len());
            // A tile whose pair with `h` came, went or changed.
            for &(p, passed) in &l.chain {
                if !l.chain_now.contains(&(p, passed)) {
                    l.pairs.push(p);
                }
            }
            for &(p, passed) in &l.chain_now {
                if !l.chain.contains(&(p, passed)) {
                    l.pairs.push(p);
                }
            }
            let was = self.held_key(h, before);
            let now = self.held_key(h, |t| self.tiles.get(&t).copied());
            self.down.held_put(h, was, false);
            self.down.held_put(h, now, true);
        }
    }

    /// The held set read whole: each held tile filed by its walk.
    fn held_rebuild(&mut self) {
        let d = &mut self.down;
        d.held_regular.clear();
        d.held_irregular.clear();
        self.walk(self.held_last.len());
        let held = std::mem::take(&mut self.held_last);
        for (h, _) in held.iter() {
            let k = self.held_key(*h, |t| self.tiles.get(&t).copied());
            self.down.held_put(*h, k, true);
        }
        self.held_last = held;
        self.down.ancestry_ready = true;
    }

    /// Where `h` is filed in the held set, by its walk as `info` tells it:
    /// geometric, by its Morton key with the level its walk reaches; else
    /// (`None`) with the others.
    fn held_key(
        &self,
        h: TileId,
        info: impl Fn(TileId) -> Option<TileInfo>,
    ) -> Option<(Morton, u8)> {
        let k = morton(h)?;
        self.geometric_walk(h, info).map(|top| (k, top))
    }

    /// A held tile `h` joins (`on`) or leaves the held set: the tiles its
    /// walk reaches read the held tiles below them again next step.
    fn ancestry_held(&mut self, h: TileId, on: bool, l: &mut StepLists) {
        if !self.down.ancestry_ready {
            return;
        }
        Self::chain_of(h, |t| self.tiles.get(&t).copied(), &mut l.chain);
        self.walk(1 + l.chain.len());
        for &(p, _) in &l.chain {
            self.down.next_pairs(p);
        }
        let k = self.held_key(h, |t| self.tiles.get(&t).copied());
        self.down.held_put(h, k, on);
    }

    // The prune's support (see `Support`).

    /// Whether `t` is a seed: wanted, held, or holding a tracked resource.
    /// `overlay`: tiles whose change is not yet counted, with their tree
    /// position and membership before it.
    fn seed(&self, t: TileId, tiles: &SortedMap<TileId, TileNeed>, overlay: &[Named]) -> bool {
        let wanted = match overlay.binary_search_by_key(&t, |x| x.tile) {
            Ok(i) => overlay[i].was_wanted(),
            Err(_) => tiles.get(&t).is_some(),
        };
        wanted || self.held_last.contains_key(&t) || self.tiles.get(&t).is_some_and(|i| i.slots > 0)
    }

    /// Where `t`'s keep counts, when it is kept and its place known, and
    /// whether it is kept.
    fn support_of(
        &self,
        t: TileId,
        tiles: &SortedMap<TileId, TileNeed>,
        overlay: &[Named],
    ) -> (Option<TileId>, bool) {
        let kept = self.seed(t, tiles, overlay) || self.down.support.kids.contains_key(&t);
        let info = match overlay.binary_search_by_key(&t, |x| x.tile) {
            Ok(i) => overlay[i].before(),
            Err(_) => self.tiles.get(&t).copied(),
        };
        (info.filter(|_| kept).and_then(|i| i.parent()), kept)
    }

    /// Whether `t`, known, is kept.
    fn kept_tile(&self, t: TileId, tiles: &SortedMap<TileId, TileNeed>) -> bool {
        self.seed(t, tiles, &[]) || self.down.support.kids.contains_key(&t)
    }

    /// `p` gains (`on`) or loses a kept child; what follows up the tree.
    fn kid(&mut self, p: TileId, on: bool, tiles: &SortedMap<TileId, TileNeed>, overlay: &[Named]) {
        let (mut p, mut on) = (p, on);
        for _ in 0..=self.tiles.len() + 1 {
            let before = self.support_of(p, tiles, overlay);
            let kids = &mut self.down.support.kids;
            let n = kids.get(&p).copied().unwrap_or(0);
            if on {
                kids.insert(p, n + 1);
            } else if n <= 1 {
                kids.remove(&p);
            } else {
                kids.insert(p, n - 1);
            }
            let after = self.support_of(p, tiles, overlay);
            if before.1 && !after.1 && self.tiles.get(&p).is_some() {
                self.down.support.unkept.push(p);
            }
            self.walk(1);
            match (before.0, after.0) {
                (None, Some(q)) => (p, on) = (q, true),
                (Some(q), None) => (p, on) = (q, false),
                _ => return,
            }
        }
        // Around a cycle: the counts no longer tell.
        self.down.support.whole = true;
    }

    /// `t`'s seed, place or kids changed: `before` is where its keep counted
    /// and whether it was kept; what follows.
    fn support_moved(
        &mut self,
        t: TileId,
        before: (Option<TileId>, bool),
        tiles: &SortedMap<TileId, TileNeed>,
        overlay: &[Named],
    ) {
        let after = self.support_of(t, tiles, overlay);
        if before.1 && !after.1 && self.tiles.get(&t).is_some() {
            self.down.support.unkept.push(t);
        }
        if before.0 != after.0 {
            if let Some(q) = before.0 {
                self.kid(q, false, tiles, overlay);
            }
            if let Some(q) = after.0 {
                self.kid(q, true, tiles, overlay);
            }
        }
    }

    /// The support follows the named tiles' new places and memberships, one
    /// tile at a time, those not yet counted seen as they were. No support
    /// kept: rebuilt.
    fn support_follow(&mut self, named: &[Named], tiles: &SortedMap<TileId, TileNeed>) {
        if !self.down.support.ready {
            self.support_rebuild(tiles);
            return;
        }
        for i in 0..named.len() {
            let t = named[i].tile;
            let before = self.support_of(t, tiles, &named[i..]);
            self.support_moved(t, before, tiles, &named[i + 1..]);
            // A new parent link may close a cycle.
            let old_parent = named[i].before().and_then(|x| x.parent());
            let new_parent = self.tiles.get(&t).and_then(|x| x.parent());
            if new_parent.is_some() && new_parent != old_parent {
                let mut x = new_parent;
                for _ in 0..=self.tiles.len() {
                    self.walk(1);
                    match x {
                        Some(y) if y == t => {
                            self.down.support.whole = true;
                            break;
                        }
                        Some(y) => x = self.tiles.get(&y).and_then(|i| i.parent()),
                        None => break,
                    }
                }
            }
        }
    }

    /// The support rebuilt: every tile's tracked resources counted, the kept
    /// tiles found from the seeds as the prune finds them, each kept known
    /// tile counted towards its parent.
    fn support_rebuild(&mut self, tiles: &SortedMap<TileId, TileNeed>) {
        self.walk(self.tiles.len() + self.arena.len());
        let mut overflow = false;
        for i in self.tiles.values_mut() {
            i.slots = 0;
        }
        for s in self.arena.iter() {
            let t = self.arena.id(s).tile();
            match self.tiles.get_mut(&t) {
                Some(i) => match i.slots.checked_add(1) {
                    Some(x) => i.slots = x,
                    None => overflow = true,
                },
                None => overflow = true,
            }
        }
        let keep = self.keep_set(tiles);
        let mut kids: SortedMap<TileId, u32> = SortedMap::default();
        let mut unkept = Vec::new();
        let mut parents: Vec<TileId> = Vec::new();
        for (t, i) in self.tiles.iter() {
            if keep.binary_search(t).is_ok() {
                parents.extend(i.parent());
            } else {
                unkept.push(*t);
            }
        }
        parents.sort_unstable();
        kids.rebuild(
            parents
                .chunk_by(|a, b| a == b)
                .map(|run| (run[0], sat_u32(run.len()))),
        );
        // A cycle among the known places: the counts would hold it up.
        let cyclic = self.tiles.iter().any(|(t, i)| {
            let mut x = i.parent();
            for _ in 0..=self.tiles.len() {
                match x {
                    Some(y) if y == *t => return true,
                    Some(y) => x = self.tiles.get(&y).and_then(|i| i.parent()),
                    None => return false,
                }
            }
            true
        });
        self.down.support = Support {
            ready: true,
            kids,
            unkept,
            whole: overflow || cyclic,
        };
    }

    /// The tiles still referenced — wanted, holding a tracked resource,
    /// held — and every ancestor of theirs, sorted: the prune's walk, as
    /// before O1.4.
    fn keep_set(&self, tiles: &SortedMap<TileId, TileNeed>) -> Vec<TileId> {
        let mut keep: Vec<TileId> = tiles.keys().copied().collect();
        keep.reserve(self.arena.len());
        keep.extend(self.arena.iter().map(|s| self.arena.id(s).tile()));
        keep.extend(self.held_last.keys().copied());
        keep.sort_unstable();
        keep.dedup();
        let seeds = keep.len();
        for i in 0..seeds {
            let mut cur = keep[i];
            let walk = keep.len();
            while let Some(p) = self.tiles.get(&cur).and_then(|i| i.parent()) {
                // A seed's ancestors are walked from the seed itself; a
                // tile met twice in one walk is a cycle.
                if keep[..seeds].binary_search(&p).is_ok() || keep[walk..].contains(&p) {
                    break;
                }
                keep.push(p);
                cur = p;
            }
        }
        keep.sort_unstable();
        keep.dedup();
        keep
    }

    /// A slot of tile `t` came (`on`) or went: its tile's count, and what
    /// follows for its keep.
    pub(super) fn tile_slot(&mut self, t: TileId, on: bool, tiles: &SortedMap<TileId, TileNeed>) {
        let before = self.support_of(t, tiles, &[]);
        let Some(i) = self.tiles.get_mut(&t) else {
            // A resource of a tile whose place is unknown: the counts no
            // longer tell.
            self.down.support.whole = true;
            return;
        };
        match if on {
            i.slots.checked_add(1)
        } else {
            i.slots.checked_sub(1)
        } {
            Some(x) => i.slots = x,
            None => {
                self.down.support.whole = true;
                return;
            }
        }
        if self.down.support.ready {
            self.support_moved(t, before, tiles, &[]);
        }
    }

    /// The mark (step 4): each resource whose want, drawn mark or slot
    /// changed — or whose tile's distance may have — is marked needed now,
    /// or unneeded since when; the swap and chain marks follow the wants
    /// and what became drawable; the arena's newest group moves on to
    /// `now`, the resources the view left leaving it.
    pub(super) fn mark(
        &mut self,
        now: Micros,
        tiles: &SortedMap<TileId, TileNeed>,
        named: &[Named],
        wants: Wants<'_>,
    ) {
        let mut l = std::mem::take(&mut self.down.step);
        self.marks_to_read(&mut l, tiles, named, wants);
        l.slots.clear();
        // The finest level of the present view's meshes named this step:
        // what the view needs now, when it changed.
        let mut finest: Option<u32> = None;
        for &r in &l.marks {
            let Some(s) = self.arena.find(r) else {
                continue;
            };
            let in_wants = wants.contains_key(&r);
            let in_drawn = self.arena.marked(s, Mark::Drawn);
            if in_wants {
                finest = finest.max(self.mark_wanted(now, r, s, tiles, wants));
            } else if in_drawn {
                self.mark_stand_in(s);
            } else if self.arena.marked(s, Mark::Wanted) {
                self.mark_left(now, r, s);
            }
            self.arena.mark(s, Mark::Wanted, in_wants || in_drawn);
            self.arena
                .set_want(s, crate::engine::want_bucket(wants.get(&r)));
            if in_wants || in_drawn {
                l.slots.push(s);
            }
        }
        if finest.is_some() {
            self.need_level = finest;
        }
        self.mark_swaps(&l, wants);
        self.move_newest(now, &mut l, wants);
        self.down.step = l;
    }

    /// The resources the mark reads again, sorted and distinct: those whose
    /// want or drawn mark changed, those whose slot was made, and those of
    /// the tiles the need named (their distance may have moved).
    fn marks_to_read(
        &mut self,
        l: &mut StepLists,
        tiles: &SortedMap<TileId, TileNeed>,
        named: &[Named],
        wants: Wants<'_>,
    ) {
        l.marks.clear();
        add(&mut l.marks, l.wants.iter().copied());
        add(&mut l.marks, l.drawn.iter().copied());
        add(&mut l.marks, self.down.fresh.drain(..));
        for &Named { tile: t, .. } in named {
            if tiles.get(&t).is_some() {
                add(&mut l.marks, of_tile(wants.tiles, t).map(|(r, _)| r));
                add(&mut l.marks, of_tile(wants.refresh, t).map(|(r, _)| r));
            }
        }
        l.marks.sort_unstable();
        l.marks.dedup();
        self.walk(l.marks.len());
    }

    /// `r` is wanted: needed now, at its tile's distance and at its score's
    /// place. Returns its level when it is a mesh the present view waits
    /// on.
    fn mark_wanted(
        &mut self,
        now: Micros,
        r: ResourceId,
        s: Slot,
        tiles: &SortedMap<TileId, TileNeed>,
        wants: Wants<'_>,
    ) -> Option<u32> {
        let a = &mut self.arena;
        let cold = a.cold_mut(s);
        cold.set_unneeded_since(None);
        cold.first_wanted_or(now);
        if let Some(tn) = tiles.get(&r.tile()) {
            a.set_distance(s, tn.q.distance);
        }
        let w = wants.get(&r)?;
        // The score's place: what the release key weighs the restore credit
        // by — the want's probability of use, its poses' uses fused — and
        // why it is wanted.
        let p = super::value::probability(&self.spec, w.urgency, &w.q);
        // The present need is kept by its place on screen too: the
        // centre's last. A preload's place is its value's alone.
        let p = if w.urgency <= Urgency::Drape {
            let screen = super::value::screen_weight(&self.spec, w.q.centrality);
            u32::try_from(u64::from(p) * screen / 1_000)
                .unwrap_or(p)
                .max(1)
        } else {
            p
        };
        let why = super::score::WantReason::of(w.urgency, w.q.use_kind);
        a.set_place(s, why, p, super::score::due_band(w.q.due));
        self.places = self.places.saturating_add(1);
        let waited_on = matches!(r, ResourceId::Mesh(_))
            && matches!(w.urgency, Urgency::Hole | Urgency::Blocker);
        waited_on.then_some(w.level)
    }

    /// `s` is drawn (a stand-in for another tile) without being wanted: in
    /// use, of a certain probability.
    fn mark_stand_in(&mut self, s: Slot) {
        let a = &mut self.arena;
        let (_, _, band) = a.place(s);
        a.set_place(
            s,
            super::score::WantReason::Present,
            super::value::CERTAIN,
            band,
        );
        let cold = a.cold_mut(s);
        cold.set_unneeded_since(None);
        cold.set_first_wanted(None);
    }

    /// `r` left the need: it keeps a 64th of its probability of use
    /// (`LEFT_SHIFT`) — a copy drawn a moment ago stays above the floor
    /// value, a preload left behind falls under it and goes
    /// (`docs/explorations/budget-preload-by-expected-value.md` §3). It
    /// keeps why it was wanted, for the reports. Unneeded from now: its
    /// load or transit gives its place to the present need's that waits
    /// for one (`Budget::exchange_load`, `Budget::exchange_transit`).
    fn mark_left(&mut self, now: Micros, r: ResourceId, s: Slot) {
        let a = &mut self.arena;
        let (why, p, band) = a.place(s);
        a.set_place(
            s,
            why.unwrap_or(super::score::WantReason::Present),
            p >> LEFT_SHIFT,
            band,
        );
        let cold = a.cold_mut(s);
        cold.unneeded_since_or(now);
        cold.set_first_wanted(None);
        add(&mut self.down.departed, [r]);
        if let Some(t) = self.down.kept_empty.get_mut(&s) {
            // Kept empty while wanted: the next prune looks at it again,
            // whatever its time (a time may go back).
            self.down.kept_timed += usize::from(!timed(*t));
            *t = Micros::ZERO;
            self.down.kept_due.push(Reverse((Micros::ZERO, s)));
        }
    }

    /// The swap and chain marks: the drawable members of the view's swaps.
    fn mark_swaps(&mut self, l: &StepLists, wants: Wants<'_>) {
        self.walk(l.wants.len() + l.logged.len());
        for &r in l.wants.iter().chain(&l.logged) {
            let Some(s) = self.arena.find(r) else {
                continue;
            };
            let u = wants.get(&r).map(|w| w.urgency);
            let (swap, chain) = swap_chain(r, self.arena.has_gpu(s), u);
            self.arena.mark(s, Mark::Swap, swap);
            self.arena.mark(s, Mark::Chain, chain);
        }
    }

    /// The newest group moves on to `now` with the resources marked needed
    /// (`l.slots`); those that left the view since it last moved, and are
    /// still its members, leave it. A time gone back is played as before:
    /// every resource the view needs is touched, then and the step after.
    fn move_newest(&mut self, now: Micros, l: &mut StepLists, wants: Wants<'_>) {
        let mut leavers = std::mem::take(&mut self.down.leavers);
        leavers.clear();
        self.walk(self.down.departed.len());
        let a = &self.arena;
        let left = |s: &Slot| a.is_newest(*s) && !a.marked(*s, Mark::Wanted);
        let departed = self.down.departed.iter();
        leavers.extend(departed.filter_map(|r| a.find(*r)).filter(left));
        leavers.sort_unstable();
        leavers.dedup();
        self.down.advanced = false;
        if self.arena.newest().is_some_and(|t0| now < t0) {
            let n = self.arena.regress();
            self.walk(n);
            self.down.explicit = true;
            self.needed_now(l, wants);
            for &r in &l.done {
                if let Some(s) = self.arena.find(r) {
                    self.arena.touch(s, now);
                }
            }
            self.down.advanced = true;
        } else {
            if std::mem::take(&mut self.down.touch_all) {
                // After a time gone back: every resource the view needs.
                self.needed_now(l, wants);
                l.slots.clear();
                l.slots
                    .extend(l.done.iter().filter_map(|r| self.arena.find(*r)));
            }
            if !l.slots.is_empty() || self.arena.newest_len() > leavers.len() {
                if self.arena.advance(now, &leavers) == Advance::Moved {
                    self.down.departed.clear();
                }
                for &s in &l.slots {
                    self.arena.touch(s, now);
                }
                self.down.advanced = true;
            }
        }
        self.down.leavers = leavers;
    }

    /// Every resource the view needs — wanted, drawn or worn — into
    /// `l.done`, sorted and distinct.
    fn needed_now(&self, l: &mut StepLists, wants: Wants<'_>) {
        let all = &mut l.done;
        all.clear();
        all.extend(wants.iter().map(|(r, _)| r));
        all.extend(self.down.items.keys().copied());
        all.extend(self.down.worn.keys().copied());
        all.sort_unstable();
        all.dedup();
        self.walk(all.len());
    }

    /// Before a slot is made at `now`: the newest group is `now`'s (the
    /// mark touched nothing, so it did not move it on).
    pub(super) fn newest_at(&mut self, now: Micros) {
        if self.down.advanced {
            return;
        }
        if self.arena.newest() != Some(now) {
            let leavers = std::mem::take(&mut self.down.leavers);
            if self.arena.advance(now, &leavers) == Advance::Moved {
                self.down.departed.clear();
            }
            self.down.leavers = leavers;
        }
        self.down.advanced = true;
    }

    /// A slot was made for `r`, wanted, by a load: marked at the next step.
    pub(super) fn made(&mut self, r: ResourceId) {
        self.down.fresh.push(r);
    }

    /// `r` may be cancelled at `t`.
    pub(super) fn deadline(&mut self, t: Micros, r: ResourceId) {
        self.down.deadline(t, r);
    }

    /// The work: each wanted resource whose want, copies or load changed,
    /// or that waits on a time, is read again — a load, a delivery, none —
    /// and whether the view waits on it in flight. Work ahead of the view
    /// is filed in its lane's order, at its place (`Budget::ahead_place`);
    /// any other work in the set the step ranks.
    pub(super) fn update_jobs(
        &mut self,
        now: Micros,
        wants: Wants<'_>,
        presence: &dyn PresenceOracle,
        full: bool,
    ) {
        let mut l = std::mem::take(&mut self.down.step);
        let read = self.jobs_to_read(now, &mut l, wants, full);
        let marks = std::mem::take(&mut l.marks);
        for &r in &marks {
            self.read_work(now, r, wants, presence, &mut l);
        }
        l.marks = marks;
        let d = &mut self.down;
        d.jobs.apply(&mut l.c_set, |_| {});
        d.inflight.apply(&mut l.c_set3, |_| {});
        d.apply_filed(&mut l);
        d.apply_waits(&mut l);
        #[cfg(debug_assertions)]
        self.check_jobs(now, wants, presence);
        // The changes read are forgotten.
        self.arena.forget_changes(read);
        self.down.seen = 0;
        self.down.step = l;
    }

    /// The resources whose work is read again, sorted and distinct, into
    /// `l.marks`: what changed in the arena since the passes read it (the
    /// cancels), what the passes read, the waits fallen due, the work
    /// ahead to file again — and every want, on a `full` read. Returns how
    /// many of the arena's changes were read.
    fn jobs_to_read(
        &mut self,
        now: Micros,
        l: &mut StepLists,
        wants: Wants<'_>,
        full: bool,
    ) -> usize {
        l.marks.clear();
        let changes = self.arena.changes();
        let since = &changes[self.down.seen.min(changes.len())..];
        self.walk(since.len());
        add(&mut l.marks, since.iter().map(|c| c.0));
        let read = changes.len();
        add(&mut l.marks, l.all.iter().copied());
        add(&mut l.marks, l.wants.iter().copied());
        // Those whose wait fell due: a retry, a delivery's backoff.
        while let Some(&Reverse((t, r))) = self.down.wakes.peek() {
            if t > now {
                break;
            }
            self.down.wakes.pop();
            self.walk(1);
            if self.down.waiting.get(&r) == Some(&t) {
                add(&mut l.marks, [r]);
            }
        }
        if full {
            add(&mut l.marks, wants.iter().map(|(r, _)| r));
            add(&mut l.marks, self.down.jobs.keys().copied());
            add(&mut l.marks, self.down.inflight.keys().copied());
        }
        if full || std::mem::take(&mut self.down.ahead_stale) {
            add(&mut l.marks, self.down.filed.keys().copied());
        }
        let mut refile = std::mem::take(&mut self.down.refile);
        add(&mut l.marks, refile.drain(..));
        self.down.refile = refile;
        l.marks.sort_unstable();
        l.marks.dedup();
        self.walk(l.marks.len());
        read
    }

    /// `r`'s work, read again — a load, a delivery, none; the time it waits
    /// on; its place ahead of the view; whether the view waits on it in
    /// flight — and what of it differs from what is kept, into the step's
    /// batches of changes.
    fn read_work(
        &mut self,
        now: Micros,
        r: ResourceId,
        wants: Wants<'_>,
        presence: &dyn PresenceOracle,
        l: &mut StepLists,
    ) {
        let w = wants.get(&r);
        // The slot looked up once for the work and the flight.
        let e = w.map(|_| self.arena.find(r));
        let (job, wait) = match (w, e) {
            (Some(w), Some(e)) => self.job_of_at(r, w, now, e),
            _ => (None, None),
        };
        let ahead = match (job, w, e) {
            (Some(job), Some(w), Some(e)) => self.ahead_place(r, w, job, now, e, presence),
            _ => None,
        };
        // The queue's clock (`timings`), for the measures only.
        match (job, w) {
            (Some(Job::Load), Some(w)) => self.queue_clock.ranked(
                now,
                r,
                w.class,
                super::stats::LoadKind::of(Some(w.urgency)) == super::stats::LoadKind::Need,
            ),
            _ => self.queue_clock.left(&r),
        }
        let flying = w.is_some_and(|w| w.urgency <= Urgency::Drape)
            && e.flatten()
                .is_some_and(|s| self.arena.has_transit(s) || self.arena.loading(s));
        let d = &self.down;
        let set = |m: &Set<ResourceId>, c: &mut Changes<ResourceId, ()>, on: bool| {
            if m.contains_key(&r) != on {
                c.push((r, on.then_some(())));
            }
        };
        set(&d.jobs, &mut l.c_set, job.is_some() && ahead.is_none());
        set(&d.inflight, &mut l.c_set3, flying);
        if d.waiting.get(&r).copied() != wait {
            l.c_wait.push((r, wait));
        }
        if d.filed.get(&r).copied() != ahead {
            l.c_filed.push((r, ahead));
        }
    }

    /// The debug build's check: the work kept — ranked, filed ahead,
    /// waiting, in flight — is the work found by reading every want again.
    #[cfg(debug_assertions)]
    fn check_jobs(&self, now: Micros, wants: Wants<'_>, presence: &dyn PresenceOracle) {
        let mut jobs = Vec::new();
        let mut waiting = Vec::new();
        let mut inflight = Vec::new();
        let mut ahead = 0usize;
        for (r, w) in wants.iter() {
            let e = self.arena.find(r);
            let (job, wait) = self.job_of_at(r, w, now, e);
            let place = job.and_then(|job| self.ahead_place(r, w, job, now, e, presence));
            self.check_place(r, place);
            ahead += usize::from(place.is_some());
            if job.is_some() && place.is_none() {
                jobs.push(r);
            }
            waiting.extend(wait.map(|t| (r, t)));
            let flying = e.is_some_and(|s| self.arena.has_transit(s) || self.arena.loading(s));
            if w.urgency <= Urgency::Drape && flying {
                inflight.push(r);
            }
        }
        for v in [&mut jobs, &mut inflight] {
            v.sort_unstable();
        }
        waiting.sort_unstable();
        let keys = |m: &Set<ResourceId>| m.keys().copied().collect::<Vec<_>>();
        let d = &self.down;
        assert_eq!(keys(&d.jobs), jobs, "the work kept is the work found");
        d.check_filed(ahead);
        assert_eq!(
            d.waiting.iter().map(|(r, t)| (*r, *t)).collect::<Vec<_>>(),
            waiting,
            "the waits kept are those found"
        );
        for (r, t) in d.waiting.iter() {
            assert!(
                d.wakes.iter().any(|w| w.0 == (*t, *r)),
                "{r:?}'s wait is queued"
            );
        }
        assert_eq!(
            keys(&d.inflight),
            inflight,
            "what the view waits on in flight"
        );
    }

    /// The debug build's check of `r`'s place ahead of the view, kept
    /// against `found`. A place is read again when its resource changes,
    /// not when its store's answer does: that one is asked again at the
    /// head of its lane (`Budget::start_ahead`).
    #[cfg(debug_assertions)]
    fn check_place(&self, r: ResourceId, found: Option<Filed>) {
        match (found, self.down.filed.get(&r)) {
            (Some(found), Some(kept)) => assert!(
                found == *kept || found.key.tier != kept.key.tier,
                "{r:?}'s work ahead is kept at {kept:?}, found at {found:?}"
            ),
            (None, None) => {}
            (found, kept) => assert!(
                found.is_some() == kept.is_some(),
                "{r:?}'s work ahead: kept {kept:?}, found {found:?}"
            ),
        }
    }

    /// The step's end: the held set takes this step's draw set (its
    /// ancestry and the prune's support follow), a time gone back is
    /// settled.
    pub(super) fn end_step(&mut self, tiles: &SortedMap<TileId, TileNeed>) {
        let changes = std::mem::take(&mut self.down.held_changes);
        let mut l = std::mem::take(&mut self.down.step);
        l.held.clear();
        for &(t, on) in &changes {
            let before = self.support_of(t, tiles, &[]);
            let changed = if on {
                self.held_last.insert(t, ()).is_none()
            } else {
                self.held_last.remove(&t).is_some()
            };
            if !changed {
                continue;
            }
            // Its own selection reads whether it was drawn (all or nothing
            // applies to a refine only), and its children's whether their
            // parent stays (`select_tile`): read again.
            add(&mut self.down.next_sels, [t]);
            if let Some(kids) = geometric_children(t) {
                add(&mut self.down.next_sels, kids);
            }
            if !on {
                // Its kept levels may go.
                l.held.push(t);
            }
            self.ancestry_held(t, on, &mut l);
            if self.down.support.ready {
                self.support_moved(t, before, tiles, &[]);
            }
        }
        self.down.held_changes = changes;
        self.down.held_changes.clear();
        #[cfg(debug_assertions)]
        {
            let held: Vec<TileId> = self
                .down
                .items()
                .filter(|(_, i)| i.role != Role::Fallback)
                .map(|(m, _)| m.tile())
                .collect();
            assert_eq!(
                self.held_last.keys().copied().collect::<Vec<_>>(),
                held,
                "the held set is the draw set's"
            );
            self.check_ancestry();
            self.check_support(tiles);
        }
        if self.down.explicit {
            l.slots.clear();
            self.arena.settle(&mut l.slots);
            self.walk(l.slots.len());
            self.down.departed.clear();
            self.down
                .departed
                .extend(l.slots.iter().map(|&s| self.arena.id(s)));
            self.down.explicit = false;
            self.down.touch_all = true;
        }
        self.down.advanced = false;
        l.trim();
        self.down.step = l;
    }

    /// The prune's every step: the kept levels of the tiles that left the
    /// drape needs or the held set. Returns the keys looked at.
    pub(super) fn prune_levels(
        &mut self,
        tiles: &SortedMap<TileId, TileNeed>,
        named: &[Named],
    ) -> u32 {
        let keeps = |b: &Budget, t: TileId, l: LayerId| {
            b.held_last.contains_key(&t)
                || tiles.get(&t).is_some_and(|tn| {
                    b.draped(tn)
                        && tn
                            .need
                            .imagery
                            .as_ref()
                            .is_some_and(|i| i.layers().iter().any(|x| x.layer == l))
                })
        };
        let mut gone = std::mem::take(&mut self.down.step.gone);
        gone.clear();
        let visited;
        if self.cfg.policy == Policy::Batch || !self.down.ready {
            visited = sat_u32(self.imagery_prev.len());
            gone.extend(
                self.imagery_prev
                    .keys()
                    .filter(|k| !keeps(self, k.0, k.1))
                    .copied(),
            );
        } else {
            let mut candidates = std::mem::take(&mut self.down.step.tiles);
            candidates.clear();
            candidates.extend(named.iter().filter(|x| x.shaped()).map(|x| x.tile));
            candidates.extend_from_slice(&self.down.step.held);
            candidates.sort_unstable();
            candidates.dedup();
            let mut n = 0u32;
            for &t in &candidates {
                let lo = (t, LayerId(0));
                let hi = (t, LayerId(u16::MAX));
                for (k, _) in self.imagery_prev.range(lo..=hi) {
                    n += 1;
                    if !keeps(self, k.0, k.1) {
                        gone.push(*k);
                    }
                }
            }
            visited = n;
            self.down.step.tiles = candidates;
        }
        for k in &gone {
            self.imagery_prev.remove(k);
            self.imagery_stood_in.remove(k);
            self.level_since.remove(k);
            let was = self.imagery_short.remove(k);
            self.short_sum(was, false);
        }
        self.down.step.gone = gone;
        visited
    }

    /// The prune's eighth steps: the arena's empty slots that nothing
    /// keeps, the expired recent evictions, the tiles nothing references.
    /// Returns the entries looked at.
    pub(super) fn prune_tracked(
        &mut self,
        now: Micros,
        tiles: &SortedMap<TileId, TileNeed>,
        wants: Wants<'_>,
    ) -> u32 {
        let mut visited = 0u32;
        // Loads and transits: the index keeps only those still going; those
        // that ended since are already apart (`Arena::drop_idle_active`).
        let mut done = std::mem::take(&mut self.down.step.slots);
        self.arena.drop_idle_active(&mut done);
        visited = visited.saturating_add(sat_u32(done.len()));
        // Empty slots: those emptied since, and those kept whose time fell
        // due.
        let mut slots = done;
        self.arena.take_emptied(&mut slots);
        while let Some(&Reverse((t, s))) = self.down.kept_due.peek() {
            if t > now {
                break;
            }
            self.down.kept_due.pop();
            visited = visited.saturating_add(1);
            if self.down.kept_empty.get(&s) == Some(&t) {
                slots.push(s);
            }
        }
        slots.sort_unstable();
        slots.dedup();
        visited = visited.saturating_add(sat_u32(slots.len()));
        let mut c_kept = std::mem::take(&mut self.down.step.c_kept);
        for &s in &slots {
            let until = if self.arena.live_slot(s) && self.arena.is_empty(s) {
                match kept_until(&self.arena, s, now, wants) {
                    Some(t) => Some(t),
                    None => {
                        let t = self.arena.id(s).tile();
                        self.arena.remove(s);
                        self.tile_slot(t, false, tiles);
                        None
                    }
                }
            } else {
                None
            };
            if self.down.kept_empty.get(&s).copied() != until {
                if let Some(t) = until {
                    self.down.kept_due.push(Reverse((t, s)));
                }
                c_kept.push((s, until));
            }
        }
        self.down.keep(&mut c_kept);
        // The kept slots whose want went are bounded (`BACKOFF_KEEP_MAX`):
        // past the cap, the ones whose want went longest ago are let go,
        // their failure history with them. The wanted ones are the view's,
        // counted with the need, never let go for the cap — and never
        // walked for it: a view whose preloads wait for room keeps as many
        // empty slots as it wants, for as long as it stands. The kept slots
        // are walked only when those kept until a time (`kept_timed`: every
        // one whose want went is among them) outnumber the cap, into a step
        // buffer (its room persists across steps, as every step list's
        // does; no index is kept for it): what the cap is for happens
        // rarely, and the walk is bounded by the need, the cap and what a
        // prune adds.
        if self.down.kept_timed > BACKOFF_KEEP_MAX {
            let mut unneeded = std::mem::take(&mut self.down.step.unneeded_kept);
            unneeded.clear();
            unneeded.reserve(self.down.kept_empty.len());
            let a = &self.arena;
            // Keyed by the time the want went, then the resource — the
            // crate's final tie-break — never the slot: a whole place leaves
            // on one step, so ties are the normal case, and slot numbers
            // follow the free list and the compactions, which no decision
            // may read. A kept slot loading again since the prune kept it
            // (its want came back, then went) holds something: it is the
            // cancel's, not the cap's.
            unneeded.extend(self.down.kept_empty.iter().filter_map(|(s, _)| {
                if !a.is_empty(*s) {
                    return None;
                }
                a.cold(*s).unneeded_since().map(|u| (u, a.id(*s), *s))
            }));
            visited = visited.saturating_add(sat_u32(self.down.kept_empty.len()));
            let n = unneeded.len().saturating_sub(BACKOFF_KEEP_MAX);
            if n > 0 {
                // The `n` oldest, in any order: (time, resource) pairs are
                // distinct, so the set chosen is the same whatever the order.
                unneeded.select_nth_unstable_by_key(n - 1, |x| (x.0, x.1));
                for &(_, _, s) in &unneeded[..n] {
                    let t = self.arena.id(s).tile();
                    self.arena.remove(s);
                    self.tile_slot(t, false, tiles);
                    c_kept.push((s, None));
                }
            }
            self.down.step.unneeded_kept = unneeded;
            self.down.keep(&mut c_kept);
        }
        self.down.step.c_kept = c_kept;
        let d = &mut self.down;
        if d.kept_due.len() > 2 * d.kept_empty.len() + 64 {
            // Mostly stale: the slots kept, again.
            d.kept_due.clear();
            d.kept_due
                .extend(d.kept_empty.iter().map(|(s, t)| Reverse((*t, *s))));
        }
        #[cfg(debug_assertions)]
        {
            let mut unneeded_kept = 0usize;
            for s in self.arena.iter() {
                if self.arena.is_empty(s) {
                    assert!(
                        kept_until(&self.arena, s, now, wants).is_some(),
                        "the prune frees every empty slot nothing keeps ({:?})",
                        self.arena.id(s)
                    );
                    unneeded_kept += usize::from(self.arena.cold(s).unneeded_since().is_some());
                }
            }
            assert!(
                unneeded_kept <= BACKOFF_KEEP_MAX,
                "{unneeded_kept} kept slots whose want went, over the cap of {BACKOFF_KEEP_MAX} \
                 ({} kept in all)",
                self.down.kept_empty.len()
            );
            assert_eq!(
                self.down.kept_timed,
                self.down
                    .kept_empty
                    .iter()
                    .filter(|(_, t)| timed(**t))
                    .count(),
                "the kept slots counted as kept until a time"
            );
        }
        self.down.step.slots = slots;
        visited = visited.saturating_add(self.arena_shrink());
        // Recent evictions past the thrash window.
        visited = visited.saturating_add(self.expire_recent(now));
        // The tiles nothing references, nor any descendant.
        visited = visited.saturating_add(self.prune_tiles(tiles));
        visited
    }

    /// The arena's room given back once it stayed far more than the tracked
    /// resources use for [`SHRINK_AFTER`] prunes in a row (`state`): its
    /// slots renumbered, and every slot kept here with them. Returns the
    /// entries moved (the arena's, the kept slots', the queue's, the
    /// leavers'; the kept map counts its own pass).
    fn arena_shrink(&mut self) -> u32 {
        if !self.arena.sparse() {
            self.down.sparse_prunes = 0;
            return 0;
        }
        self.down.sparse_prunes += 1;
        if self.down.sparse_prunes < SHRINK_AFTER {
            return 0;
        }
        self.down.sparse_prunes = 0;
        // The map is a kept buffer: a compaction allocates nothing later.
        let mut map = std::mem::take(&mut self.down.compact_map);
        let mut moved = self.arena.compact(&mut map);
        let d = &mut self.down;
        // A kept slot is a live one: the one site that frees a slot
        // (`prune`) takes it out of the kept map in the same step. Were a
        // dead one left, its old number would alias a renumbered live slot.
        let kept = d.kept_empty.len();
        d.kept_empty
            .retain(|s, _| Arena::moved_slot(&map, *s).is_some());
        debug_assert_eq!(kept, d.kept_empty.len(), "a kept slot is a live slot");
        d.kept_empty
            .rekey(|s| Arena::moved_slot(&map, *s).unwrap_or(*s));
        // The loads and transits in flight: live slots, every one.
        // The queue, in its own vector: stale and dead entries dropped.
        let mut due = std::mem::take(&mut d.kept_due).into_vec();
        moved += due.len() as u64;
        due.retain_mut(|Reverse((_, s))| match Arena::moved_slot(&map, *s) {
            Some(n) => {
                *s = n;
                true
            }
            None => false,
        });
        d.kept_due = BinaryHeap::from(due);
        moved += Arena::moved(&map, &mut d.leavers);
        // The map's room follows the arena's.
        map.shrink_to(self.arena.room());
        d.compact_map = map;
        // The step's room (`engine::Room`) names slots too, but a step
        // drops it as it starts: none is read after the prune.
        u32::try_from(moved).unwrap_or(u32::MAX)
    }

    /// An eviction of `r` at `now`, for the thrash count.
    pub(super) fn evicted(&mut self, r: ResourceId, now: Micros) {
        if now < self.recent_horizon {
            // A time gone back behind the horizon: the entries behind it
            // are taken out now, so that this one is not taken for theirs.
            self.drain_recent(usize::MAX);
            self.recent_horizon = Micros::ZERO;
        }
        self.recent.insert(r, now);
        let d = &mut self.down;
        if d.recent.back().is_some_and(|(t, _)| *t > now) {
            d.recent_disordered = true;
        }
        d.recent.push_back((now, r));
        // Superseded entries: dropped once they outnumber the live ones.
        if d.recent.len() > 2 * self.recent.len() + 64 {
            d.recent.retain(|(t, r)| self.recent.get(r) == Some(t));
        }
    }

    /// The recent evictions past the thrash window go — the horizon moves to
    /// its start, and [`Self::drain_recent`] takes their entries out — and
    /// past the cap, the oldest. Returns the entries looked at.
    fn expire_recent(&mut self, now: Micros) -> u32 {
        let mut visited = 0u32;
        let horizon = Micros(now.0.saturating_sub(THRASH_WINDOW.0));
        if self.down.recent_disordered || self.down.recent.len() < self.recent.len() {
            // Times that went back, or the queue dropped: walked whole, as
            // before O1.4, and the queue rebuilt.
            visited = sat_u32(self.recent.len());
            self.recent.retain(|_, t| *t >= horizon);
            let q = &mut self.down.recent;
            q.clear();
            q.extend(self.recent.iter().map(|(r, t)| (*t, *r)));
            q.make_contiguous().sort_unstable();
            self.down.recent_disordered = false;
        }
        self.recent_horizon = self.recent_horizon.max(horizon);
        if self.recent.len() > RECENT_CAP {
            // Those behind the horizon first, then, if still over, the
            // oldest by (time, resource): one sort, not one scan per
            // removal.
            visited = visited.saturating_add(self.drain_recent(usize::MAX));
        }
        // Still over: the oldest by (time, resource) go, from the queue's
        // front — the evictions of one time taken together, in the
        // resources' order — each entry looked at once, where sorting the
        // whole map again cost its size on every step it stayed over.
        let mut group = std::mem::take(&mut self.down.recent_group);
        while self.recent.len() > RECENT_CAP {
            let Some(&(at, _)) = self.down.recent.front() else {
                break;
            };
            group.clear();
            while let Some(&(t, r)) = self.down.recent.front().filter(|(t, _)| *t == at) {
                self.down.recent.pop_front();
                visited = visited.saturating_add(1);
                if self.recent.get(&r) == Some(&t) {
                    group.push((t, r));
                }
            }
            group.sort_unstable();
            group.dedup();
            let excess = self.recent.len() - RECENT_CAP;
            let goes = excess.min(group.len());
            for (_, r) in group.drain(..goes) {
                self.recent.remove(&r);
            }
            // What stays of that time is the queue's oldest again.
            for e in group.drain(..).rev() {
                self.down.recent.push_front(e);
            }
        }
        self.down.recent_group = group;
        visited
    }

    /// Takes out of `recent` up to `most` entries behind the horizon, oldest
    /// first. Returns the entries looked at.
    pub(super) fn drain_recent(&mut self, most: usize) -> u32 {
        let mut visited = 0usize;
        while visited < most {
            let Some(&(t, r)) = self.down.recent.front() else {
                break;
            };
            if t >= self.recent_horizon {
                break;
            }
            visited += 1;
            self.down.recent.pop_front();
            if self.recent.get(&r) == Some(&t) {
                self.recent.remove(&r);
            }
        }
        sat_u32(visited)
    }

    /// The tiles nothing references any more, nor any descendant, go.
    /// Returns the tiles looked at.
    fn prune_tiles(&mut self, tiles: &SortedMap<TileId, TileNeed>) -> u32 {
        if self.down.support.whole || !self.down.support.ready {
            // The counts do not tell: the whole walk, as before O1.4.
            let keep = self.keep_set(tiles);
            let visited = sat_u32(self.tiles.len() + self.arena.len());
            self.tiles.retain(|t, _| keep.binary_search(t).is_ok());
            return visited;
        }
        let mut gone = std::mem::take(&mut self.down.support.unkept);
        gone.sort_unstable();
        gone.dedup();
        let visited = sat_u32(gone.len());
        gone.retain(|t| self.tiles.get(t).is_some() && !self.kept_tile(*t, tiles));
        #[cfg(debug_assertions)]
        {
            let keep = self.keep_set(tiles);
            let want: Vec<TileId> = self
                .tiles
                .keys()
                .filter(|t| keep.binary_search(t).is_err())
                .copied()
                .collect();
            assert_eq!(gone, want, "the support frees what the prune's walk frees");
        }
        for t in &gone {
            self.tiles.remove(t);
            self.down.support.kids.remove(t);
        }
        gone.clear();
        self.down.support.unkept = gone;
        visited
    }
}

impl Downstream {
    /// The work ahead that left its place, and the places taken: the
    /// lanes' counts and the loads that wait follow, then the places kept.
    fn apply_filed(&mut self, l: &mut StepLists) {
        for &(r, to) in &l.c_filed {
            if let Some(from) = self.filed.get(&r).copied() {
                l.c_ahead.push(((from.lane, from.turn, from.key), None));
                self.leave_lane(from);
            }
            if let Some(to) = to {
                l.c_ahead.push(((to.lane, to.turn, to.key), Some(())));
                self.enter_lane(to);
            }
        }
        self.filed.apply(&mut l.c_filed, |_| {});
        self.ahead.apply_unordered(&mut l.c_ahead, |_| {});
    }

    /// Work ahead leaves the place `from`: its lane counts one less (and
    /// goes with its last), and so do the loads that wait at its level.
    fn leave_lane(&mut self, from: Filed) {
        if from.lane.read != Read::Decoded {
            let n = &mut self.ahead_queued[from.class][level_index(from.level)];
            *n = n.saturating_sub(1);
        }
        match self.lanes.get_mut(&from.lane) {
            Some(n) if *n > 1 => *n -= 1,
            _ => {
                self.lanes.remove(&from.lane);
            }
        }
    }

    /// Work ahead takes the place `to`: its lane counts one more, and so
    /// do the loads that wait at its level.
    fn enter_lane(&mut self, to: Filed) {
        if to.lane.read != Read::Decoded {
            self.ahead_queued[to.class][level_index(to.level)] += 1;
        }
        match self.lanes.get_mut(&to.lane) {
            Some(n) => *n += 1,
            None => {
                self.lanes.insert(to.lane, 1);
            }
        }
    }

    /// The waits that changed: each new one is queued to wake at its time,
    /// and the queue, once mostly stale, is built again from the waits
    /// kept.
    fn apply_waits(&mut self, l: &mut StepLists) {
        let wakes = l.c_wait.iter().filter_map(|&(r, t)| Some(Reverse((t?, r))));
        self.wakes.extend(wakes);
        self.waiting.apply(&mut l.c_wait, |_| {});
        if self.wakes.len() > 2 * self.waiting.len() + 64 {
            self.wakes.clear();
            self.wakes
                .extend(self.waiting.iter().map(|(r, t)| Reverse((*t, *r))));
        }
    }

    /// The debug build's check of the work filed ahead: one place each,
    /// `ahead` of them, and the lanes' counts and the loads that wait are
    /// those a count finds.
    #[cfg(debug_assertions)]
    fn check_filed(&self, ahead: usize) {
        assert_eq!(self.filed.len(), ahead, "no work ahead is kept unwanted");
        assert_eq!(self.ahead.len(), ahead, "one place each");
        let mut lanes = std::collections::BTreeMap::new();
        let mut queued = PerClass::<[u32; LEVELS]>::default();
        for (r, f) in self.filed.iter() {
            assert_eq!(f.key.resource, *r);
            assert!(
                self.ahead.contains_key(&(f.lane, f.turn, f.key)),
                "{r:?}'s place"
            );
            *lanes.entry(f.lane).or_insert(0u32) += 1;
            if f.lane.read != Read::Decoded {
                queued[f.class][level_index(f.level)] += 1;
            }
        }
        assert_eq!(
            self.lanes.iter().map(|(l, n)| (*l, *n)).collect::<Vec<_>>(),
            lanes.into_iter().collect::<Vec<_>>(),
            "the lanes' counts"
        );
        assert_eq!(self.ahead_queued, queued, "the loads ahead that wait");
    }

    /// `h` filed at `key` (`on`), or taken out of it.
    fn held_put(&mut self, h: TileId, key: Option<(Morton, u8)>, on: bool) {
        let d = self;
        match (key.map(|k| (k.0, (h, k.1))), on) {
            (Some((k, v)), true) => {
                d.held_regular.insert(k, v);
            }
            (Some((k, _)), false) => {
                d.held_regular.remove(&k);
            }
            (None, true) => {
                d.held_irregular.insert(h, ());
            }
            (None, false) => {
                d.held_irregular.remove(&h);
            }
        }
    }

    /// The tiles above held tiles whose pairs changed at the step's end:
    /// their selections read the held tiles below them again next step.
    fn next_pairs(&mut self, p: TileId) {
        add(&mut self.next_sels, [p]);
    }
}

// The debug build's check: every unit read again from scratch, compared with
// what the step kept. A dependant the rules leave out shows here.
#[cfg(debug_assertions)]
impl Budget {
    /// The held ancestry against the closure built from the held set: the
    /// held set filed by each walk, and for every tile a walk reaches, the
    /// held tiles below it and the levels passed, as the closure has them.
    fn check_ancestry(&self) {
        if !self.down.ancestry_ready {
            return;
        }
        let info = |t: TileId| self.tiles.get(&t).copied();
        let mut closure = Vec::new();
        let mut chain = Vec::new();
        for (h, _) in self.held_last.iter() {
            Self::chain_of(*h, info, &mut chain);
            closure.extend(chain.iter().map(|&(p, passed)| (p, *h, passed)));
            match self.held_key(*h, info) {
                Some((k, top)) => assert_eq!(
                    self.down.held_regular.get(&k),
                    Some(&(*h, top)),
                    "{h:?} filed geometric"
                ),
                None => assert!(
                    self.down.held_irregular.contains_key(h),
                    "{h:?} filed apart"
                ),
            }
        }
        assert_eq!(
            self.down.held_regular.len() + self.down.held_irregular.len(),
            self.held_last.len(),
            "the held set filed, each once"
        );
        closure.sort_unstable();
        for run in closure.chunk_by(|a, b| a.0 == b.0) {
            let of = run[0].0;
            let mut found: Vec<(TileId, TileId, u32)> =
                self.held_under(of, info).map(|(h, p)| (of, h, p)).collect();
            found.sort_unstable();
            assert_eq!(found, run, "the held tiles below {of:?}");
        }
    }

    /// The support's counts against the prune's walk.
    fn check_support(&self, tiles: &SortedMap<TileId, TileNeed>) {
        let sup = &self.down.support;
        if !sup.ready || sup.whole {
            return;
        }
        let keep = self.keep_set(tiles);
        let mut parents: Vec<TileId> = self
            .tiles
            .iter()
            .filter(|(t, _)| keep.binary_search(t).is_ok())
            .filter_map(|(_, i)| i.parent())
            .collect();
        parents.sort_unstable();
        let kids: Vec<(TileId, u32)> = parents
            .chunk_by(|a, b| a == b)
            .map(|run| (run[0], sat_u32(run.len())))
            .collect();
        let kept: Vec<(TileId, u32)> = sup.kids.iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(
            kept, kids,
            "the support counts each kept tile's kept children"
        );
        let mut slots: Vec<TileId> = self.arena.iter().map(|s| self.arena.id(s).tile()).collect();
        slots.sort_unstable();
        for (t, i) in self.tiles.iter() {
            let n = slots.partition_point(|x| x <= t) - slots.partition_point(|x| x < t);
            assert_eq!(
                usize::from(i.slots),
                n,
                "the tracked resources of {t:?} are counted"
            );
        }
    }

    /// The drape levels against a reading of every tile, from last step's
    /// levels: a tile that asks the presence index must be read again when
    /// its answers may have changed.
    fn check_levels(
        &self,
        tiles: &SortedMap<TileId, TileNeed>,
        presence: &dyn PresenceOracle,
        last: &super::engine::LevelMap<DrapeLevel>,
        stood_in: &super::engine::LevelMap<u32>,
    ) {
        /// Asked, it answers nothing and says so.
        struct Silent(std::cell::Cell<bool>);
        impl PresenceOracle for Silent {
            fn holds(&self, _: ResourceId) -> super::tier::Presence {
                self.0.set(true);
                super::tier::Presence::Absent
            }
        }
        let mut levels = Vec::new();
        // An index that tells its generation is asked again: its answers
        // hold. One that does not is not asked twice in a step.
        let stable = presence.generation().is_some();
        for (t, tn) in tiles.iter().filter(|(_, tn)| self.draped(tn)) {
            let far = self.down.levels_far.contains_key(t);
            if far && !stable {
                continue;
            }
            let silent = Silent(std::cell::Cell::new(false));
            let oracle: &dyn PresenceOracle = if far { presence } else { &silent };
            let mut asked = false;
            let capped =
                self.drape_levels(*t, tn, oracle, (last, stood_in), &mut levels, &mut asked);
            assert!(
                far || (!asked && !silent.0.get()),
                "{t:?} asked the presence index but is not read when it may have changed"
            );
            for &(layer, level, footprint, full) in &levels {
                assert_eq!(
                    self.imagery_prev.get(&(*t, layer)),
                    Some(&DrapeLevel { level, capped }),
                    "the level of {t:?}'s layer {layer:?}, and the levels its terrain \
                     denies, are the ones a reading gives"
                );
                assert_eq!(
                    self.imagery_stood_in.get(&(*t, layer)).copied(),
                    (footprint != level).then_some(footprint),
                    "the level {t:?}'s layer {layer:?} carries under a stand-in is the one a \
                     reading gives"
                );
                assert_eq!(
                    self.imagery_short.get(&(*t, layer)).copied(),
                    // Saturating, as the step counts it: a stand-in taken
                    // under a relaxation may sit a level over the need.
                    Some(full.saturating_sub(level)).filter(|gap| *gap > 0),
                    "the need {t:?}'s layer {layer:?} is short of is the one a reading gives"
                );
            }
        }
    }

    /// The floor and the selection against a reading of every drawn tile.
    fn check_selection(&self, tiles: &SortedMap<TileId, TileNeed>) {
        let floor: Vec<(TileId, bool)> = tiles
            .iter()
            .filter(|(_, tn)| self.is_floor(tn.need.class, tn.need.level))
            .map(|(t, tn)| (*t, self.floor_ready(*t, tn)))
            .collect();
        let kept: Vec<(TileId, bool)> = self.down.floor.iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(kept, floor, "the floor kept is the floor found");
        assert_eq!(
            self.down.floor_missing,
            sat_u32(floor.iter().filter(|f| !f.1).count()),
            "the floor's missing tiles counted"
        );
        let mut contrib = Vec::new();
        let mut coarsening = Vec::new();
        let mut sums = Sums::default();
        let (mut drapes, mut layers, mut entries, mut old) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut reach = Reach::default();
        let mut beyond = Vec::new();
        let mut kept_reach = Vec::new();
        let drawn: Vec<TileId> = tiles
            .iter()
            .filter(|(_, n)| n.membership == Membership::Drawn)
            .map(|(t, _)| *t)
            .collect();
        assert_eq!(
            self.down.sel.keys().copied().collect::<Vec<_>>(),
            drawn,
            "a selection kept for each drawn tile"
        );
        for &t in &drawn {
            let tn = tiles.get(&t).unwrap_or_else(|| unreachable!());
            self.layers_of(t, tn, &mut drapes, &mut layers);
            reach.clear();
            let counts = self.select_tile(
                t,
                tn.need.class,
                &drapes,
                tiles,
                None,
                &mut entries,
                &mut reach,
            );
            reach.beyond(t, &mut beyond);
            self.reach_of(Unit::sel(t), &mut kept_reach);
            assert_eq!(kept_reach, beyond, "what {t:?}'s selection reads");
            assert_eq!(self.down.sel.get(&t), Some(&counts), "{t:?}'s selection");
            sel_entries(t, Some(&counts), &self.down.entries, &mut old);
            assert_eq!(old, entries, "{t:?}'s selection's entries");
            sums.selection(&counts, true);
            if counts.held {
                coarsening.push(t);
            }
            contrib.extend(entries.iter().map(|(m, r)| (*m, t, *r)));
        }
        contrib.sort_unstable();
        assert_eq!(
            self.down.contrib.keys().copied().collect::<Vec<_>>(),
            contrib,
            "the runs kept are those found"
        );
        assert_eq!(
            self.down.coarsening.keys().copied().collect::<Vec<_>>(),
            coarsening,
            "the coarsening tiles"
        );
        let s = &self.down.sums;
        assert_eq!(
            (s.exact, s.fallback, s.lost, &s.depths),
            (sums.exact, sums.fallback, sums.lost, &sums.depths),
            "the selection's counts"
        );
    }

    /// Every item read from scratch, from the runs given (a capped
    /// selection's) or kept, with what each read of other tiles.
    fn all_items(
        &self,
        tiles: &SortedMap<TileId, TileNeed>,
        capped: Option<&[(ResourceId, TileId, Role)]>,
    ) -> Expected {
        let runs: Vec<(ResourceId, TileId, Role)> = match capped {
            Some(all) => all.to_vec(),
            None => self.down.contrib.keys().copied().collect(),
        };
        let mut items = Vec::new();
        let mut bufs = ItemBufs::default();
        for run in runs.chunk_by(|a, b| a.0 == b.0) {
            let m = run[0].0;
            let run: Vec<(TileId, Role)> = run.iter().map(|x| (x.1, x.2)).collect();
            let mut reach = Reach::default();
            let drapes = |s: TileId, out: &mut Vec<(LayerId, u32)>| match tiles.get(&s) {
                Some(tn) => {
                    self.drapes_of(s, tn, out);
                    self.capped_of(tn)
                }
                None => {
                    out.clear();
                    0
                }
            };
            let mut built = DrawItem::new(m, Role::Exact);
            let stats = self.build_item(m, &run, drapes, &mut reach, &mut bufs, &mut built);
            let mut beyond = Vec::new();
            reach.beyond(m.tile(), &mut beyond);
            items.push((m, Item::of(&built, stats), beyond));
        }
        items
    }

    /// The draw set kept against the one read from scratch, and what follows
    /// from it: who reads what, its statistics, the drapes worn, the drawn
    /// marks.
    fn check_items(&self, expected: &Expected) {
        let kept: Vec<(&ResourceId, &Item)> = self.down.items.iter().collect();
        let want: Vec<(&ResourceId, &Item)> = expected.iter().map(|(m, i, _)| (m, i)).collect();
        assert_eq!(kept, want, "the draw set kept is the one built");
        let mut reach = Vec::new();
        for (m, _, beyond) in expected {
            self.reach_of(Unit::item(*m), &mut reach);
            assert_eq!(&reach, beyond, "what {m:?}'s item reads");
        }
        let mut readers: Vec<((TileId, TileId, u8), u8)> = self
            .down
            .reach
            .iter()
            .map(|((ut, tag, t), w)| ((*t, *ut, *tag), *w))
            .collect();
        readers.sort_unstable();
        assert_eq!(
            self.down
                .readers
                .iter()
                .map(|(k, v)| (*k, *v))
                .collect::<Vec<_>>(),
            readers,
            "the readers are the units' reaches"
        );
        let mut sums = Sums::default();
        let mut worn: Vec<ResourceId> = Vec::new();
        for (_, i, _) in expected {
            sums.item(i, true);
            worn.extend(i.drapes().flat_map(worn_by));
        }
        let s = &self.down.sums;
        assert_eq!(
            (s.bare, s.underdraped, s.held, s.over_terrain),
            (sums.bare, sums.underdraped, sums.held, sums.over_terrain),
            "the draw set's counts"
        );
        worn.sort_unstable();
        let worn: Vec<(ResourceId, u32)> = worn
            .chunk_by(|a, b| a == b)
            .map(|run| (run[0], sat_u32(run.len())))
            .collect();
        let kept_worn: Vec<(ResourceId, u32)> =
            self.down.worn.iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(kept_worn, worn, "the drapes worn are counted");
        let a = &self.arena;
        for s in a.iter() {
            let r = a.id(s);
            let drawn =
                self.down.items.contains_key(&r) || worn.binary_search_by_key(&r, |w| w.0).is_ok();
            assert_eq!(a.marked(s, Mark::Drawn), drawn, "the drawn mark of {r:?}");
        }
    }

    /// The wants and refreshes kept against a reading of every tile and
    /// every drawn resource.
    fn check_wants(&self, tiles: &SortedMap<TileId, TileNeed>) {
        let meshes_in = self.meshes_in(tiles);
        let mut want = Vec::new();
        let (mut readers, mut deficit, mut shed) = (Vec::new(), Vec::new(), Vec::new());
        let (mut drapes, mut put) = (Vec::new(), Vec::new());
        for (t, tn) in tiles.iter() {
            let item = self.down.drawn(ResourceId::Mesh(*t));
            let reads = self.tile_wants(
                *t,
                tn,
                tiles,
                item,
                meshes_in,
                &mut drapes,
                &mut put,
                &mut None,
            );
            if reads.pressure {
                readers.push(*t);
            }
            if reads.deficit {
                deficit.push(*t);
            }
            if reads.shed {
                shed.push(*t);
            }
            want.extend(put.iter().map(|(r, _, w)| (*r, *w)));
        }
        assert_eq!(
            self.down.pressure_readers, readers,
            "the tiles kept as reading the pressure are those that do"
        );
        let kept_deficit: Vec<TileId> = self.down.deficit_readers.keys().copied().collect();
        assert_eq!(
            kept_deficit, deficit,
            "the tiles kept as reading the deficit's dwell are those that do"
        );
        let kept_shed: Vec<TileId> = self.down.shed_readers.keys().copied().collect();
        assert_eq!(
            kept_shed, shed,
            "the tiles kept as reading the shedding are those with water"
        );
        want.sort_unstable_by_key(|e| ByTile(e.0));
        let kept: Vec<(ResourceId, Want)> =
            self.down.wants.iter().map(|(k, v)| (k.0, *v)).collect();
        assert_eq!(kept, want, "the wants kept are the wants put");
        let mut refresh: Vec<(ResourceId, Want)> = Vec::new();
        for (m, i) in self.down.items.iter() {
            for r in std::iter::once(*m).chain(i.drapes().map(|x| x.resource)) {
                if want
                    .binary_search_by_key(&ByTile(r), |e| ByTile(e.0))
                    .is_ok()
                {
                    continue;
                }
                if let Some(w) = self.refresh_of(r) {
                    refresh.push((r, w));
                }
            }
        }
        refresh.sort_by_key(|e| ByTile(e.0));
        refresh.dedup_by_key(|e| e.0);
        let kept: Vec<(ResourceId, Want)> =
            self.down.refresh.iter().map(|(k, v)| (k.0, *v)).collect();
        assert_eq!(kept, refresh, "the refreshes kept are those found");
    }

    /// The marks every slot carries against the step's wants and draw set,
    /// and the newest group against them.
    pub(super) fn check_marks(&self, wants: Wants<'_>) {
        let a = &self.arena;
        for s in a.iter() {
            let r = a.id(s);
            let w = wants.get(&r);
            let drawn = a.marked(s, Mark::Drawn);
            assert_eq!(
                a.marked(s, Mark::Wanted),
                w.is_some() || drawn,
                "the wanted mark of {r:?}"
            );
            assert_eq!(
                (a.marked(s, Mark::Swap), a.marked(s, Mark::Chain)),
                swap_chain(r, a.has_gpu(s), w.map(|w| w.urgency)),
                "the swap and chain marks of {r:?}"
            );
            // After a time gone back, the older group may hold what is
            // needed (the next step touches it all).
            let needed = w.is_some() || drawn;
            if !self.down.touch_all && needed {
                assert!(a.is_newest(s), "{r:?}, needed now, is of the newest group");
            } else if !self.down.touch_all && a.is_newest(s) {
                assert!(
                    self.down.departed.contains(&r),
                    "{r:?}, of the newest group but not needed, is to leave it"
                );
            }
            let active = self.arena.active().contains(&s);
            assert_eq!(
                a.marked(s, Mark::Active),
                active,
                "the active mark of {r:?}"
            );
            assert_eq!(
                a.marked(s, Mark::Reach),
                a.has_gpu(s) && wants.reaches(&r),
                "the reach mark of {r:?} is its GPU copy's, its tile listed within reach"
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::state::{SHRINK_BELOW, SHRINK_FLOOR, SHRINK_TO};
    use crate::{Budget, BudgetConfig, Bytes, Class, ResourceId, TileId};

    /// A key that counts its comparisons, on this thread.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Counted(u32);

    thread_local! {
        static COMPARED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    impl Ord for Counted {
        fn cmp(&self, o: &Self) -> std::cmp::Ordering {
            COMPARED.with(|c| c.set(c.get() + 1));
            self.0.cmp(&o.0)
        }
    }

    impl PartialOrd for Counted {
        fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(o))
        }
    }

    /// `add` costs O(log n) a push, amortised, whatever is added twice: a
    /// list of distinct members with a repeat between each two (a view's
    /// wants added again for its named tiles) once sorted itself whole at
    /// nearly every push, n² log n — 235 ms of one step at the viewer's
    /// scale.
    #[test]
    fn adding_to_a_set_list_sorts_it_amortised() {
        let n = 65_536u32;
        let mut v: Vec<Counted> = Vec::with_capacity(64);
        COMPARED.with(|c| c.set(0));
        for i in 0..n {
            add(&mut v, [Counted(i), Counted(0)]);
        }
        let compared = COMPARED.with(std::cell::Cell::get);
        v.sort_unstable();
        v.dedup();
        assert_eq!(v.len(), n as usize, "a set: every member once");
        let bound = 12 * u64::from(n) * u64::from(n.ilog2());
        assert!(
            compared <= bound,
            "{compared} comparisons for {n} pushes, over {bound}"
        );
    }

    /// The budget's prune-side compaction, driven directly: `n` tracked
    /// slots added or taken (empty ones, as a prune frees them).
    struct Rig {
        b: Budget,
        next: u64,
        live: Vec<Slot>,
    }

    impl Rig {
        fn new() -> Self {
            let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
            b.arena.advance(Micros(1), &[]);
            Rig {
                b,
                next: 0,
                live: Vec::new(),
            }
        }

        fn add(&mut self, n: usize) {
            for _ in 0..n {
                let r = ResourceId::Mesh(TileId(self.next));
                self.next += 1;
                let s = self
                    .b
                    .arena
                    .find_or_insert(r, Class::TerrainMesh, 3, Micros(1));
                self.live.push(s);
            }
        }

        fn take(&mut self, n: usize) {
            for _ in 0..n {
                let s = self.live.pop().unwrap();
                self.b.arena.remove(s);
            }
        }

        fn room(&self) -> usize {
            self.b.arena.room()
        }

        /// One prune's look at the arena's room: whether it compacted.
        fn prune(&mut self) -> bool {
            let before = self.room();
            self.b.arena_shrink();
            if self.room() < before {
                // The slots renumbered: found again by their resources.
                self.live = self.b.arena.iter().collect();
                true
            } else {
                false
            }
        }

        /// `n` prunes in a row, none of which compacts (`why`).
        fn prunes_without_compacting(&mut self, n: u32, why: &str) {
            for _ in 0..n {
                assert!(!self.prune(), "{why}");
            }
        }
    }

    /// The compaction has hysteresis: the set must stay under a quarter of
    /// the room for `SHRINK_AFTER` prunes in a row — a set hovering around
    /// the quarter never compacts — and a compaction leaves twice the set's
    /// room, so a set that grows back fills it without one, and the next
    /// compaction takes another `SHRINK_AFTER` sparse prunes once the set
    /// has shrunk again: no thrash.
    #[test]
    fn the_compaction_waits_for_a_set_that_stays_small_and_does_not_thrash() {
        let mut rig = Rig::new();
        rig.add(1_200);
        let room = rig.room();
        assert!(room >= 1_200, "over the floor of {SHRINK_FLOOR}");
        // Hovering around the quarter: sparse for seven prunes, then not,
        // then sparse again — the count starts over.
        let quarter = room / SHRINK_BELOW;
        rig.take(1_200 - (quarter - 1));
        assert!(rig.b.arena.sparse());
        rig.prunes_without_compacting(SHRINK_AFTER - 1, "no compaction");
        rig.add(2);
        assert!(!rig.b.arena.sparse(), "at the quarter: not sparse");
        assert!(!rig.prune());
        assert_eq!(rig.b.down.sparse_prunes, 0, "the count started over");
        rig.take(2);
        rig.prunes_without_compacting(SHRINK_AFTER - 1, "a set back under the quarter waits again");
        assert_eq!(rig.room(), room, "no compaction yet");
        // The eighth sparse prune in a row compacts, to twice the set.
        assert!(rig.prune());
        let live = rig.b.arena.len();
        assert_eq!(live, quarter - 1);
        assert_eq!(rig.room(), (SHRINK_TO * live).max(SHRINK_FLOOR));
        assert!(!rig.b.arena.sparse());
        // Growing back fills the room without a compaction, then grows it.
        let compact_room = rig.room();
        rig.add(compact_room - live);
        rig.prunes_without_compacting(2 * SHRINK_AFTER, "no compaction");
        assert_eq!(rig.room(), compact_room, "filled, not grown");
        rig.add(compact_room);
        assert!(rig.room() >= 2 * compact_room, "grown by eighths");
        rig.prunes_without_compacting(2 * SHRINK_AFTER, "a full arena never compacts");
        // Shrunk again: eight sparse prunes, then one compaction, no more.
        let room = rig.room();
        rig.take(rig.live.len() - room / SHRINK_BELOW / 2);
        rig.prunes_without_compacting(SHRINK_AFTER - 1, "no compaction");
        assert!(rig.prune());
        let live = rig.b.arena.len();
        assert_eq!(rig.room(), (SHRINK_TO * live).max(SHRINK_FLOOR));
        rig.prunes_without_compacting(4 * SHRINK_AFTER, "nothing to give back: no thrash");
        assert_eq!(rig.b.arena.len(), live);
        assert_eq!(rig.b.audit(), Ok(()));
    }

    /// Keyed tile-first, a tile's mesh and its drapes are one range of the
    /// wants map, however many tiles come between them in the resources'
    /// own order (every mesh before every drape): the wants of `t` are read
    /// in one pass, and consecutive tiles read consecutive ranges, so the
    /// sorted blocks' hint holds through a pass. Red with the resources'
    /// order.
    #[test]
    fn a_tiles_resources_are_one_range_of_the_wants_map() {
        let (a, b) = (TileId::from_terrain(3, 1, 1), TileId::from_terrain(3, 1, 2));
        let keys = [
            ByTile(ResourceId::Mesh(a)),
            ByTile(ResourceId::drape(a, LayerId(0), 3)),
            ByTile(ResourceId::drape(a, LayerId(1), 4)),
            ByTile(ResourceId::Mesh(b)),
            ByTile(ResourceId::drape(b, LayerId(0), 3)),
        ];
        assert!(
            keys.windows(2).all(|w| w[0] < w[1]),
            "a tile's resources come together"
        );
        let mut m: SortedMap<ByTile, u32> = SortedMap::default();
        for (i, k) in (0u32..).zip(keys.iter().rev()) {
            m.insert(*k, i);
        }
        let of_a: Vec<ResourceId> = of_tile(&m, a).map(|(r, _)| r).collect();
        assert_eq!(of_a, keys[..3].iter().map(|k| k.0).collect::<Vec<_>>());
        let of_b: Vec<ResourceId> = of_tile(&m, b).map(|(r, _)| r).collect();
        assert_eq!(of_b, keys[3..].iter().map(|k| k.0).collect::<Vec<_>>());
        assert!(
            ResourceId::Mesh(b) < ResourceId::drape(a, LayerId(0), 3),
            "in the resources' order another tile's mesh comes between"
        );
    }

    /// The slots kept for their failure history alone are capped
    /// (`BACKOFF_KEEP_MAX`): twice the cap of empty slots, each failed and
    /// backing off for a minute, each unneeded since its own time, go
    /// through a prune; the cap remains, the ones unneeded longest gone,
    /// the most recent kept; a wanted one is never let go for the cap.
    #[test]
    fn the_slots_kept_for_their_failures_are_capped_the_longest_left_first() {
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
        let now = Micros::from_secs(100);
        b.arena.advance(now, &[]);
        let n = 2 * BACKOFF_KEEP_MAX;
        for i in 0..n {
            let r = ResourceId::Mesh(TileId(i as u64));
            let s = b.arena.find_or_insert(r, Class::TerrainMesh, 3, now);
            let cold = b.arena.cold_mut(s);
            cold.failures = 1;
            cold.retry_at = now.plus(Micros::from_secs(60));
            // Unneeded since `i` milliseconds ago: the lowest ids longest.
            cold.set_unneeded_since(Some(Micros(now.0 - 1_000 * (n - i) as u64)));
        }
        let tiles = SortedMap::default();
        let (t, r) = (SortedMap::default(), SortedMap::default());
        let none = SortedMap::default();
        let wants = Wants {
            tiles: &t,
            refresh: &r,
            reach: &none,
        };
        b.steps = 8;
        b.prune_tracked(now, &tiles, wants);
        assert_eq!(b.arena.len(), BACKOFF_KEEP_MAX, "the cap holds");
        assert_eq!(b.down.kept_empty.len(), BACKOFF_KEEP_MAX);
        for i in 0..n {
            let kept = b.arena.find(ResourceId::Mesh(TileId(i as u64))).is_some();
            assert_eq!(kept, i >= n / 2, "slot {i}: the ones left longest go first");
        }
        // Another prune, nothing new: nothing more goes.
        b.prune_tracked(now.plus(Micros::from_millis(100)), &tiles, wants);
        assert_eq!(b.arena.len(), BACKOFF_KEEP_MAX);
        assert_eq!(b.audit(), Ok(()));
    }

    /// Over their cap the recent evictions lose the oldest by (time,
    /// resource) — the evictions of one time in the resources' order,
    /// whatever order they were made in — at the cost of what goes: the
    /// entries of the times it takes from, not the map's size on every step
    /// it stays over. Red before the walk from the queue's front: the whole
    /// map was sorted again (4 102 entries looked at for six that go).
    #[test]
    fn the_recent_evictions_over_their_cap_lose_the_oldest_at_the_cost_of_what_goes() {
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
        let now = Micros::from_secs(100);
        // Four evictions a millisecond, the highest id first within one:
        // six more than the cap.
        let n = RECENT_CAP + 6;
        let id = |i: usize| (i / 4 * 4 + (3 - i % 4)) as u64;
        for i in 0..n {
            let at = Micros(now.0 + 1_000 * (i / 4) as u64);
            b.evicted(ResourceId::Mesh(TileId(id(i))), at);
        }
        let last = Micros(now.0 + 1_000 * (n / 4) as u64);
        let looked = b.expire_recent(last);
        assert_eq!(b.recent.len(), RECENT_CAP, "the cap holds");
        // The first time's four, and the two lowest ids of the second's.
        for i in 0..n {
            let r = ResourceId::Mesh(TileId(id(i)));
            assert_eq!(b.recent.contains_key(&r), id(i) >= 6, "{r:?}");
        }
        assert_eq!(looked, 8, "the entries of the two times it took from");
        // Within the cap again: nothing more is looked at.
        assert_eq!(b.expire_recent(last), 0);
        assert_eq!(b.recent.len(), RECENT_CAP);
    }

    /// A kept slot loading again when the cap looks — its want came back
    /// (a load started), then went (`unneeded_since` set) before the prune
    /// — holds something: the cap skips it, an exchange or its timeout is
    /// what ends it. The cap of unneeded slots kept by one prune, a third of them
    /// loading again since; then as many more unneeded slots and a prune
    /// over the cap: the cap lets go only the oldest empty ones, every
    /// loading one stays tracked with its load. Red before the skip: the cap
    /// freed a loading slot (the arena's "a slot is freed holding nothing"
    /// assertion).
    #[test]
    fn the_cap_skips_a_kept_slot_loading_again() {
        use crate::state::Load;
        use crate::tier::Source;
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
        let now = Micros::from_secs(100);
        b.arena.advance(now, &[]);
        let n = BACKOFF_KEEP_MAX;
        let tiles = SortedMap::default();
        let (t, r) = (SortedMap::default(), SortedMap::default());
        let none = SortedMap::default();
        let wants = Wants {
            tiles: &t,
            refresh: &r,
            reach: &none,
        };
        // Unneeded since one millisecond per slot ago: the lowest ids
        // longest.
        let make = |b: &mut Budget, i: usize| {
            let r = ResourceId::Mesh(TileId(i as u64));
            let s = b.arena.find_or_insert(r, Class::TerrainMesh, 3, now);
            let cold = b.arena.cold_mut(s);
            cold.failures = 1;
            cold.retry_at = now.plus(Micros::from_secs(60));
            cold.set_unneeded_since(Some(Micros(now.0 - 1_000 * (2 * n - i) as u64)));
            (r, s)
        };
        let first: Vec<(ResourceId, Slot)> = (0..n).map(|i| make(&mut b, i)).collect();
        b.steps = 8;
        b.prune_tracked(now, &tiles, wants);
        assert_eq!(b.arena.len(), n, "within the cap: every slot kept");
        // Every third kept slot loads again; as many new unneeded slots.
        let mut loading = Vec::new();
        for (i, &(r, s)) in first.iter().enumerate() {
            if i % 3 == 0 {
                b.arena.set_load(
                    s,
                    Load::Loading {
                        gen: crate::Generation(1 + i as u64),
                        source: Source::Network,
                        started: now,
                        epoch: 0,
                    },
                );
                b.in_flight[Class::TerrainMesh] += 1;
                loading.push(r);
            }
        }
        for i in n..2 * n {
            make(&mut b, i);
        }
        let later = now.plus(Micros::from_millis(100));
        b.prune_tracked(later, &tiles, wants);
        for r in &loading {
            let s = b.arena.find(*r).expect("a loading slot is never let go");
            assert!(b.arena.loading(s));
        }
        // The empty unneeded ones are within the cap (the oldest went); the
        // loading ones stay beyond it.
        let empty = b.arena.iter().filter(|&s| b.arena.is_empty(s)).count();
        assert_eq!(empty, n, "the cap holds over the empty slots");
        assert_eq!(b.arena.len(), n + loading.len());
        assert_eq!(b.audit(), Ok(()));
    }

    /// The cap's choice does not read a slot's number. A whole place
    /// leaves on one step, so the slots it kept tie on the time their want
    /// went; the tie is broken by the resource, the crate's final tie-break.
    /// The same failures, unneeded since the same time, go through one
    /// prune in three arenas whose slot numbers differ — a fresh one (slots
    /// in insertion order), one that churned first (a freed slot is the
    /// next taken, last freed first: the numbers come out reversed), one
    /// compacted first (renumbered) — and the resources kept are the same
    /// set. Keyed by slot, the churned arena kept the other half.
    #[test]
    fn the_cap_keeps_the_same_resources_whatever_the_slot_numbers() {
        let now = Micros::from_secs(100);
        let n = 2 * BACKOFF_KEEP_MAX;
        let kept_after = |prepare: &dyn Fn(&mut Budget)| -> Vec<ResourceId> {
            let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
            b.arena.advance(now, &[]);
            prepare(&mut b);
            // Three places of a third of the resources each, left at three
            // times: within a place every slot ties, and the cap falls
            // inside the second place, so the tie decides.
            for i in 0..n {
                let r = ResourceId::Mesh(TileId(i as u64));
                let s = b.arena.find_or_insert(r, Class::TerrainMesh, 3, now);
                let cold = b.arena.cold_mut(s);
                cold.failures = 1;
                cold.retry_at = now.plus(Micros::from_secs(60));
                let place = (3 * i / n) as u64;
                cold.set_unneeded_since(Some(Micros(now.0 - 1_000 * (3 - place))));
            }
            let tiles = SortedMap::default();
            let (t, r) = (SortedMap::default(), SortedMap::default());
            let none = SortedMap::default();
            let wants = Wants {
                tiles: &t,
                refresh: &r,
                reach: &none,
            };
            b.steps = 8;
            b.prune_tracked(now, &tiles, wants);
            assert_eq!(b.arena.len(), BACKOFF_KEEP_MAX, "the cap holds");
            assert_eq!(b.audit(), Ok(()));
            let mut kept: Vec<ResourceId> = b.arena.iter().map(|s| b.arena.id(s)).collect();
            kept.sort_unstable();
            kept
        };
        let fresh = kept_after(&|_| {});
        let churned = kept_after(&|b: &mut Budget| {
            // `n` slots taken and freed: the free list hands them out last
            // freed first, so the resources' slots come out reversed.
            let dummies: Vec<Slot> = (0..n)
                .map(|i| {
                    let r = ResourceId::Mesh(TileId(1 << 40 | i as u64));
                    b.arena.find_or_insert(r, Class::TerrainMesh, 3, now)
                })
                .collect();
            for s in dummies {
                b.arena.remove(s);
            }
        });
        let compacted = kept_after(&|b: &mut Budget| {
            let dummies: Vec<Slot> = (0..n)
                .map(|i| {
                    let r = ResourceId::Mesh(TileId(1 << 40 | i as u64));
                    b.arena.find_or_insert(r, Class::TerrainMesh, 3, now)
                })
                .collect();
            for s in dummies.iter().skip(1) {
                b.arena.remove(*s);
            }
            let mut map = Vec::new();
            b.arena.compact(&mut map);
        });
        // The place left longest went whole, the second one up to the cap —
        // its lowest resources first — the most recent stays whole.
        let want: Vec<ResourceId> = (n / 2..n)
            .map(|i| ResourceId::Mesh(TileId(i as u64)))
            .collect();
        assert_eq!(fresh, want, "a fresh arena keeps the places left last");
        assert_eq!(churned, fresh, "a churned arena keeps the same resources");
        assert_eq!(
            compacted, fresh,
            "a compacted arena keeps the same resources"
        );
    }
}
