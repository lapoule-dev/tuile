// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One decision step, in order:
//!
//! 1. apply the recorded arrivals, in a canonical order;
//! 2. read the need: the need kept from the last step, changed by what
//!    changed (or replaced by a whole need) — each tile that entered or
//!    changed quantised and merged again (`need_state`); then choose each
//!    tile's imagery level (with hysteresis, Interactive only);
//! 3. build the draw set from acknowledged resources only: exact, held finer
//!    descendants on a zoom-out, the nearest drawable ancestor otherwise, and
//!    each mesh's best drawable drape;
//! 4. the protected set: drawn, in transit, the floor;
//! 5. cancel loads past their timeout (what left the need is cancelled
//!    only in exchange, at 6 and 7);
//! 6. rank the work by an integer key; start loads within per-class quotas,
//!    local reads under their own;
//! 7. deliver decoded copies within the credit, the target, the hard limit
//!    and its reserve;
//! 8. plan the consumer's uploads, byte-capped, swap groups together;
//! 9. evict outside the protected set down to the low watermark; release
//!    decoded copies over their budget;
//! 10. relax the LOD with time, never with frames.
//!
//! The step itself is here (`Budget::step`), with what its parts share.
//! Each part is a file of its own under `engine/`:
//!
//! - `arrivals`: the recorded events, the need, the camera's reach (1, 2);
//! - `draw`: the draw set and the drapes each mesh wears (3);
//! - `wants`: what each tile asks to be loaded, and each want's key (6);
//! - `loads`: the cancels, the present need's envelope, the starts (5, 6);
//! - `room`: what holds each GPU copy (`claim`), and the room made for a
//!   load, for the present need and ahead of the view;
//! - `deliveries`: the deliveries and the upload plan (7, 8);
//! - `evictions` and `releases`: the GPU copies and the decoded copies let
//!   go (9);
//! - `detail`: the level of detail relaxed (10);
//! - `levels` and `report`: the step's statistics by level, and what the
//!   budget reports of itself.
//!
//! Every container that is iterated is ordered (`BTreeMap`, `BTreeSet`,
//! sorted `Vec`, the arena's slots, whose finds are sorted by a total key
//! before they decide anything): no decision depends on a hash order. The
//! arena's hash index is only probed.
//!
//! Eviction walks an order the arena keeps up to date (`state`'s eviction
//! index, merged with the recently needed resources sorted once a step), and
//! knows whether room can be made from the bytes it counts, without a scan.

// The decisions are integer arithmetic: floats stay in `imagery` and
// `priority`, quantised once, where bit-exactness is controlled.
#![deny(clippy::float_arithmetic)]

use std::sync::atomic::Ordering::Relaxed;

use smallvec::SmallVec;

use super::blocked::{Blocked, BLOCKED};
use super::config::FailurePolicy;
use super::decisions::{Decisions, Role};
use super::downstream::{Lane, Turn};
use super::need::{LayerReach, Membership};
use super::need_state::{TileNeed, WantedImagery};
use super::priority::{PriorityKey, Quantised, Urgency};
use super::sorted::SortedMap;
use super::state::{Arena, EvictKey, Held, Mark, Rank, Scope, Slot};
use super::stats::{level_index, BudgetStats, KeptMap, LoadKind, Pass, Upkeep, LATENCY_BUCKETS};
use super::tier::Tier;
use super::types::{
    sat_u32, Bytes, Class, Failure, LayerId, Micros, PerClass, Policy, Pressure, ResourceId,
    Thermal, TileId,
};
use super::{Budget, Event, FrameInput};

mod arrivals;
mod awaited;
mod deliveries;
mod detail;
mod draw;
mod evictions;
mod levels;
mod loads;
mod releases;
mod report;
mod room;
mod wants;

pub(crate) use wants::Reads;

/// The step's effective numbers, after pressure, thermal and retarget.
struct Eff {
    target: PerClass<Bytes>,
    overflow: PerClass<Bytes>,
    hard: PerClass<Bytes>,
    reserve: PerClass<Bytes>,
    decoded: Bytes,
    quota: PerClass<u32>,
    local: u32,
    upload: Bytes,
    /// The plan's encode lane, blocks a step (CB5).
    encode: u64,
    batch: bool,
    /// The pooled ledger's numbers (D-A3); `None` with no member, and
    /// under Batch.
    pool: Option<PoolEff>,
    /// The preload envelope (`regulator`, E1–E2): the bytes and network
    /// slots each class reserves for the present need, and the decoded
    /// bytes; all zero under Batch.
    env: PerClass<Bytes>,
    env_slots: PerClass<u32>,
    env_decoded: Bytes,
}

impl Eff {
    /// The line a class's preloads fit under, with the present need's
    /// bytes: its target less its reserve.
    fn line(&self, c: Class) -> Bytes {
        self.target[c].minus(self.env[c])
    }

    /// The pool members' reserves together.
    fn pool_env(&self, p: &PoolEff) -> Bytes {
        Class::ALL
            .iter()
            .filter(|c| p.members[**c])
            .fold(Bytes::ZERO, |a, c| a.plus(self.env[*c]))
    }
}

/// Whether work of `urgency` on `r` is a preload (`regulator`): a pose's
/// candidate, a refresh, an ancestor's own drapes (E4), a sea — never what
/// the view draws, the chain of meshes it falls back on, or a drape a
/// drawn tile wears. A sea fits or waits as a preload does: optional work
/// takes no other work's room.
pub(super) fn is_preload(urgency: Urgency, r: ResourceId) -> bool {
    matches!(
        urgency,
        Urgency::Sea | Urgency::Candidate | Urgency::Refresh
    ) || (urgency == Urgency::Ancestor && matches!(r, ResourceId::Drape { .. }))
}

/// What the loads a step starts share.
#[derive(Default)]
struct StartRun {
    /// Stored resources left unstarted for any reason but their own quota:
    /// a network load of lower priority starting after them is a local
    /// wait (I15).
    skipped_stored: u32,
    /// The decoded bytes held firm and on their way (`Budget::landing`),
    /// read at the first present-need network start that has a load of its
    /// class in flight, and grown by each network start after it.
    landing: Option<Bytes>,
    /// The envelope (E1, E3), read at the first preload.
    env: Option<EnvUse>,
    /// The decoded bytes a start of the present need must fit beside,
    /// read at its first (`Budget::present_has_decoded_room`): those the
    /// tier will not release, with the copies the loads the gate admitted
    /// in flight will bring, and those the step admitted since.
    present_decoded: Option<Bytes>,
    /// The classes with no load out of every need left to give its slot
    /// to the present need (`Budget::exchange_load`), this step.
    no_exchange: PerClass<bool>,
    /// Whether one of the present need's loads waits to start, in any
    /// class: tried this step and refused a slot or room. The preloads no
    /// pose asks for then start nothing (`Budget::start_one`). A load of
    /// the present need in flight holds its own slot and wants no other.
    present_busy: bool,
}

/// What became of work given to `Budget::start_one` or
/// `Budget::deliver_one`.
enum Tried {
    /// Started, or delivered.
    Started,
    /// Refused on its lane's terms ([`Lane`]): so is all the work of its
    /// lane, this step.
    Lane,
    /// Left for a reason of its own.
    Own,
}

/// What a step's preloads may still take (E1, E3): per class the GPU bytes
/// held outside the cache (what nothing wants, which any admission takes
/// first) with what the preloads have pending — in flight at their
/// estimate, decoded at their cost — and the decoded bytes with the loads
/// in flight.
struct EnvUse {
    /// The decoded bytes a preload's copy must fit beside: those the tier
    /// releases for none (`Arena::firm_decoded`), with the copies the
    /// preloads being loaded will bring.
    decoded: Bytes,
    /// The decoded bytes kept for the view to work in: a view's worth of
    /// copies (`Budget::view_decoded`), or the present need's reserve if it
    /// is larger.
    working: Bytes,
    /// The room on the GPU ahead of the view that nothing has taken
    /// (`Budget::gpu_room_ahead`): not what the reach alone keeps there,
    /// not what is held ahead already, not what the present need has
    /// pending (E1), not the copies fetched that are not there yet.
    gpu: AheadRoom,
}

impl EnvUse {
    /// Whether one more preload of `class` has a place that keeps it — a
    /// preload is fetched only into one — its copy holding `size` on the
    /// GPU and decoded: on the GPU, while there is room there ahead of
    /// the view, or decoded in memory, in a tier of `tier` bytes less the
    /// room the view works in. The two places are those the list of what
    /// a gesture may uncover is cut to (`Budget::reach_room_now`): what
    /// is listed starts, on a device whose view alone fills the decoded
    /// tier as on any other. Whatever the GPU's room, every copy passes
    /// through the decoded tier on its way there: no more are fetched
    /// than the tier holds at once.
    fn admits(&self, tier: Bytes, class: Class, size: (Bytes, Bytes)) -> bool {
        let (gpu, copy) = size;
        let fits = |reserve| super::regulator::fits(self.decoded, copy, tier, reserve);
        fits(self.working) || (fits(Bytes::ZERO) && self.gpu.fits(class, gpu))
    }

    /// Counts a preload of `class` started, its copy holding `size` on the
    /// GPU and decoded.
    fn take(&mut self, class: Class, size: (Bytes, Bytes)) {
        self.gpu.take(class, size.0);
        self.decoded = self.decoded.plus(size.1);
    }
}

/// The room on the GPU ahead of the view (`Budget::gpu_room_ahead`): each
/// class's under its own ceiling, and the pool's, which its members share.
#[derive(Clone, Copy)]
pub(super) struct AheadRoom {
    class: PerClass<Bytes>,
    /// The pool's members, and the room they share.
    pool: Option<(PerClass<bool>, Bytes)>,
}

impl AheadRoom {
    /// Whether `bytes` more of `class` fit.
    fn fits(&self, class: Class, bytes: Bytes) -> bool {
        let shared = match self.pool {
            Some((members, room)) if members[class] => room,
            _ => Bytes::MAX,
        };
        bytes <= self.class[class].min(shared)
    }

    /// Takes `bytes` of `class`.
    fn take(&mut self, class: Class, bytes: Bytes) {
        self.class[class] = self.class[class].minus(bytes);
        if let Some((members, room)) = &mut self.pool {
            if members[class] {
                *room = room.minus(bytes);
            }
        }
    }

    /// How many tiles fit, a tile holding `size(class)` bytes of each of
    /// `classes`.
    fn tiles(&self, classes: &[Class], size: impl Fn(Class) -> u64) -> u64 {
        let mut tiles = u64::MAX;
        let mut tile = 0u64;
        for &c in classes {
            tiles = tiles.min(self.class[c].0 / size(c).max(1));
            tile = tile.saturating_add(size(c));
        }
        match self.pool {
            Some((members, room)) if classes.iter().any(|c| members[*c]) => {
                tiles.min(room.0 / tile.max(1))
            }
            _ => tiles,
        }
    }
}

/// The pool's numbers for a step (D-A3): its totals after pressure and
/// `retarget`, each member's floor and its ceilings.
#[derive(Clone, Copy)]
struct PoolEff {
    members: PerClass<bool>,
    target: Bytes,
    overflow: Bytes,
    hard: Bytes,
    floor_percent: PerClass<u8>,
    /// Each member's own target and hard limit: its ceilings.
    ceil_target: PerClass<Bytes>,
    ceil_overflow: PerClass<Bytes>,
    ceil_hard: PerClass<Bytes>,
}

impl PoolEff {
    /// What the other members use.
    fn others(&self, c: Class, used: &PerClass<Bytes>) -> Bytes {
        Class::ALL
            .iter()
            .filter(|o| **o != c && self.members[**o])
            .fold(Bytes::ZERO, |a, o| a.plus(used[*o]))
    }

    /// A member's floor, of the pool's `total`.
    fn floor(&self, c: Class, total: Bytes) -> Bytes {
        total.scaled(u64::from(self.floor_percent[c]), 100)
    }

    /// A member's target, given what every member uses: what the pool
    /// leaves once the others are counted, between its floor and its
    /// ceiling.
    fn target(&self, c: Class, used: &PerClass<Bytes>) -> Bytes {
        self.target
            .minus(self.others(c, used))
            .max(self.floor(c, self.target))
            .min(self.ceil_target[c])
    }

    /// Its overflow, in proportion to its target.
    fn overflow(&self, c: Class, target: Bytes) -> Bytes {
        self.overflow
            .scaled(target.0, self.target.0.max(1))
            .min(self.ceil_overflow[c])
    }

    /// Its hard limit: what the pool's hard limit leaves once the others
    /// are counted, between its floor and its ceiling, never under its
    /// target.
    fn hard(&self, c: Class, used: &PerClass<Bytes>, target: Bytes) -> Bytes {
        self.hard
            .minus(self.others(c, used))
            .max(self.floor(c, self.hard))
            .min(self.ceil_hard[c])
            .max(target)
    }
}

/// One wanted resource this step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Want {
    pub urgency: Urgency,
    pub q: Quantised,
    pub class: Class,
    pub level: u32,
    /// A mesh's: what it will cost once landed, as its need declares it
    /// ([`Need::mesh_bytes`](crate::Need::mesh_bytes)); zero where nothing
    /// declares it, and for every other resource.
    pub mesh_bytes: Bytes,
}

/// A placeholder, for the sorted maps that keep wants.
impl Default for Want {
    fn default() -> Self {
        Want {
            urgency: Urgency::Refresh,
            q: Quantised::default(),
            class: Class::Drape,
            level: 0,
            mesh_bytes: Bytes::ZERO,
        }
    }
}

/// What a drawn tile's selection adds to the step's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TileSelection {
    /// Drawn as itself.
    pub exact: bool,
    /// Drawn by an ancestor alone.
    pub fallback: bool,
    /// Ground drawn by nothing (a 3D Tiles tile not drawn is never lost:
    /// the ground under it is drawn).
    pub lost: bool,
    /// Drawn by the finer tiles it held last step: coarsening.
    pub held: bool,
    /// How far up its ancestor is, when one stands in.
    pub depth: u32,
}

/// What a unit of the passes read beyond its own tile's mesh and drapes:
/// the tiles whose place, mesh, drapes or last item it read. A change to
/// any of them reads the unit again (`downstream`).
#[derive(Debug, Default)]
pub(super) struct Reach {
    pub tiles: Vec<(TileId, u8)>,
}

/// What a unit read of a tile ([`Reach`]): its place in the tree (parent,
/// level, footprint), whether its mesh is drawable, which of its drapes
/// are, the drapes its mesh wore last step.
pub(super) const PLACE: u8 = 1;
pub(super) const MESH: u8 = 1 << 1;
pub(super) const DRAPES: u8 = 1 << 2;
pub(super) const WORN: u8 = 1 << 3;

/// A map by (tile, layer) of what a step keeps about each drape level: the
/// level chosen, a stand-in's own, a gap, a dwell's start. Sorted blocks —
/// the passes read it tile by tile in key order — whose upkeep is not
/// counted into `work` (see `Budget::imagery_prev`).
pub(super) type LevelMap<V> = super::sorted::SortedMap<(TileId, LayerId), V>;

/// The imagery levels kept from the step before: the level chosen, and,
/// where a stand-in was worn in its place, the level the hysteresis carries
/// (`Budget::drape_levels`).
pub(super) type KeptLevels<'a> = (&'a LevelMap<DrapeLevel>, &'a LevelMap<u32>);

impl Reach {
    /// It read `what` of `t`.
    pub fn saw(&mut self, t: TileId, what: u8) {
        self.tiles.push((t, what));
    }

    /// Starts over.
    pub fn clear(&mut self) {
        self.tiles.clear();
    }

    /// What it read beyond what every unit of `own` reads — `own`'s place,
    /// mesh and drapes — by tile, sorted, each tile once, into `out`.
    pub fn beyond(&mut self, own: TileId, out: &mut Vec<(TileId, u8)>) {
        self.tiles.sort_unstable();
        out.clear();
        for &(t, w) in &self.tiles {
            let w = if t == own { w & WORN } else { w };
            if w == 0 {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.0 == t => last.1 |= w,
                _ => out.push((t, w)),
            }
        }
    }
}

/// What a drawn tile's layer was last read as: the imagery level it asks
/// for, and the levels the terrain's level denies the tile's imagery
/// ([`DrapeChoice::capped`], the same for each of its layers). The second
/// moves with the footprint while the first stays, and a change of either
/// is a level that moved: the items that say it are built again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DrapeLevel {
    pub level: u32,
    pub capped: u32,
}

/// A draw item's buffers while it is built.
#[derive(Debug, Default)]
pub(super) struct ItemBufs {
    needs: Vec<(LayerId, u32)>,
    own: Vec<(LayerId, u32)>,
}

/// What a draw item adds to the step's statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ItemStats {
    /// A layer it needs is worn by no drape.
    pub bare: bool,
    /// Exact, but some layer worn more than a level off its need.
    pub underdraped: bool,
    /// Exact: the levels its drapes are worn under their need, summed over
    /// its layers (the quality deficit's imagery part).
    pub under_levels: u16,
    /// Exact: the levels its drapes are worn over their need, summed.
    pub over_levels: u16,
    /// Its tile's level, for the imagery-over-terrain histogram.
    pub tile_level: u32,
}

/// What a walk of the levels must agree with: the deficit the header
/// counts, and the selection's exact, fallback, held and lost tiles. The
/// per-level `under_need` is the deficit by level, so the two are read off
/// the same step.
fn walk_counts(st: &BudgetStats) -> (super::stats::Deficit, [u32; 4]) {
    (st.deficit, [st.exact, st.fallback, st.held, st.lost])
}

/// A tile under its need, waiting on `r` for `why`, counted at level `at`
/// of class `c`: dated by the step it has been waited on since (`prev`,
/// sorted by resource; `now` for a new one), listed for the next walk.
#[allow(clippy::too_many_arguments)]
fn note_blocked(
    w: &mut WalkedLevels,
    prev: &[(ResourceId, Micros)],
    next: &mut Vec<(ResourceId, Micros)>,
    r: ResourceId,
    c: Class,
    at: usize,
    why: Blocked,
    now: Micros,
) {
    let since = prev
        .binary_search_by_key(&r, |e| e.0)
        .map_or(now, |i| prev[i].1);
    next.push((r, since));
    let k = why.index();
    let first = &mut w.blocked_since[c][at][k];
    if w.blocked[c][at][k] == 0 || since < *first {
        *first = since;
    }
    w.blocked[c][at][k] += 1;
}

/// What `Budget::level_stats` walks for: kept from one step to the next.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct WalkedLevels {
    selected: PerClass<[u32; super::stats::LEVELS]>,
    drawn: PerClass<[u32; super::stats::LEVELS]>,
    under_need: PerClass<[u32; super::stats::LEVELS]>,
    /// The tiles of `under_need` by why each waits, and the earliest
    /// step each reason's tiles have been under their need since.
    blocked: PerClass<[[u32; BLOCKED]; super::stats::LEVELS]>,
    blocked_since: PerClass<[[Micros; BLOCKED]; super::stats::LEVELS]>,
    layer_drawn: [u32; super::stats::LAYERS],
}

/// A step's buffers, kept across steps so that a step allocates nothing
/// once they have grown to the view.
#[derive(Debug, Default)]
pub(super) struct Scratch {
    /// The slots of an origin that came back, read by `retry_origin`.
    pub(super) origin_due: Vec<Slot>,
    /// The walked part of the last step's statistics per level and
    /// layer (`level_stats`), kept for the still steps that read it again.
    walked_levels: Option<WalkedLevels>,
    /// The resources the tiles under their need wait on, sorted, with the
    /// step each has been waited on since (`walk_levels`); and the buffer
    /// the next walk writes.
    blocked_since: Vec<(ResourceId, Micros)>,
    blocked_next: Vec<(ResourceId, Micros)>,
    /// The bare ground `say_awaited` reads the floor's need against.
    awaited_bare: awaited::Bare,
    walked_scale: u32,
    /// The deficit and the selection's counts the last walk was taken
    /// with: a step that moves them is not still for the walk, whatever
    /// else it decided (a drape swapped for one already resident moves
    /// the draw set and nothing else).
    walked_counts: Option<(super::stats::Deficit, [u32; 4])>,
    /// A drawn tile's chosen drape levels, for the step per level
    /// (`level_stats`).
    chosen: Vec<(LayerId, u32)>,
    /// The work ranked: each job's key (its resource in it), what it is,
    /// its want.
    jobs: Vec<(PriorityKey, Job, Want)>,
    /// The loads whose timeout passed.
    due: Vec<ResourceId>,
    /// Whether this step found no delivery out of every need left to give
    /// its credit to the present need's (`Budget::exchange_transit`).
    no_transit_exchange: bool,
    /// This step's room: built at its first use, dropped with the step's
    /// evictions. Only a step under pressure builds it.
    room: Option<Room>,
    /// The loads, then the deliveries, picked from `jobs`: their places;
    /// then the plan's transits by group.
    picked: Vec<u32>,
    /// The lanes' next work ahead, while a step starts or delivers from
    /// them (`start_ahead`, `deliver_ahead`).
    heads: Vec<(Turn, Lane)>,
    /// The deliveries of copies the present decoded gate has not admitted
    /// (`Spare::Claim`): their places in `jobs`, taken in that order with
    /// the starts (`start`).
    claims: Vec<u32>,
    /// The plan's: the copies in transit with their key (their resource in
    /// it), bytes and group, and whether the plan took them.
    transit: Vec<(PriorityKey, Bytes, (u8, TileId), bool)>,
    /// What the step's read-only passes walk, added to its `work`.
    walked: std::sync::atomic::AtomicU32,
    /// Per class, the looks this step's preload swaps have left
    /// ([`crate::BudgetConfig::swap_looks_per_step`]), and the weaker
    /// copies a swap found (`make_room_ahead`).
    swap_looks: PerClass<u32>,
    weaker: Vec<Slot>,
    /// The GPU drapes of a tile whose reach changed (`mark_reach`).
    reached: Vec<ResourceId>,
    /// The decoded tier's release: the decoded copies the need has just
    /// left, which no index files yet, and those a crossfade holds under
    /// its top, each sorted by key (`release_decoded`).
    left: Vec<(EvictKey, Slot)>,
    faded: Vec<(EvictKey, Slot)>,
    /// The copies the compression pass visits, and those it finds
    /// eligible (CB9).
    pub(super) compress_visit: Vec<ResourceId>,
    pub(super) compress_found: Vec<super::compress_pass::Found>,
}

/// What a step's room reads beyond the arena: the idle bytes a crossfade
/// keeps, as at its first use in the step. The grouped GPU residents the
/// view's work may take, in eviction order, and their bytes by what the
/// step wants of them, the arena keeps up to date (`Arena::next_room`,
/// `Arena::room_bytes`): no step collects or sorts them.
#[derive(Debug)]
pub(super) struct Room {
    /// By class, the idle bytes a crossfade holds (`Budget::kept`): filed —
    /// no longer drawn, wanted by nothing — and kept from eviction all the
    /// same for as long as the fade draws them under the new drape.
    fading: PerClass<Bytes>,
}

/// A resource's bucket in the room's bytes (`Arena::set_want`): 0 if the
/// step does not want it, else [`urgency_bucket`].
pub(crate) fn want_bucket(w: Option<&Want>) -> usize {
    w.map_or(0, |w| urgency_bucket(w.urgency))
}

/// The bucket of a want of urgency `u`: one past it, in urgency order.
fn urgency_bucket(u: Urgency) -> usize {
    1 + u as usize
}

const _: () = assert!(Urgency::Refresh as usize + 1 < crate::state::ROOM_WANTS);

/// What a walk of the eviction order merges with the arena's filed
/// resources: nothing, the room the arena keeps (`Arena::next_room`), or a
/// list of grouped ones, sorted.
#[derive(Clone, Copy)]
pub(super) enum Grouped<'a> {
    None,
    Room,
    List(&'a [(EvictKey, Slot)]),
}

/// A walk of the eviction order: the arena's filed resources, by key,
/// merged with grouped ones ([`Grouped`]). The two are disjoint (a
/// resource is filed or grouped), and both stay ordered while the walk
/// evicts what it visits.
#[derive(Default)]
struct Walk {
    /// The last filed entry visited.
    after: Option<(EvictKey, Slot)>,
    /// The next entry of a list.
    next: usize,
    /// The room's walk, and its next entry, looked up once.
    room: crate::state::RoomWalk,
    peeked: Option<Option<(EvictKey, Slot)>>,
}

impl Walk {
    /// The next entry of a class `class` takes, holding one of `held` if
    /// filed, among the filed ones of `scope`, and of `grouped`: the
    /// grouped ones are taken as they are, their holdings left to the
    /// caller. What the room's walk looks at is counted in `work`.
    fn next(
        &mut self,
        a: &Arena,
        grouped: Grouped<'_>,
        class: impl Fn(Class) -> bool + Copy,
        held: &[Held],
        scope: Scope,
        work: &mut u32,
    ) -> Option<(EvictKey, Slot)> {
        let g = match grouped {
            Grouped::None => None,
            Grouped::List(list) => {
                while list
                    .get(self.next)
                    .is_some_and(|(_, s)| !class(a.class(*s)))
                {
                    self.next += 1;
                }
                list.get(self.next).copied()
            }
            Grouped::Room => match self.peeked {
                Some(g) => g,
                None => {
                    let (g, looked) = a.next_room(&mut self.room, class);
                    *work = work.saturating_add(crate::types::sat_u32(looked));
                    // A room entry looked up stays the next until it is
                    // taken: the walk visits each once. One that left the
                    // room meanwhile is taken all the same, as a sorted
                    // list's is; its taker passes over it.
                    self.peeked = Some(g);
                    g
                }
            },
        };
        let f = a.next_filed(self.after.as_ref(), class, held, scope);
        let take_grouped = match (f, g) {
            (Some(f), Some(g)) => g < f,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        if take_grouped {
            self.next += 1;
            self.peeked = None;
            return g;
        }
        self.after = f;
        f
    }
}

/// Work on a wanted resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Job {
    Load,
    Deliver,
}

/// The layers a need asks for, in stacking order.
fn layers(img: &WantedImagery) -> &[LayerReach] {
    img.layers()
}

/// The layers `img` asks for, each once, in layer order.
fn layers_of_need(img: &WantedImagery) -> SmallVec<[LayerId; 4]> {
    let mut v: SmallVec<[LayerId; 4]> = layers(img).iter().map(|x| x.layer).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The floor swap group `r` belongs to (D-A1), if any: a floor tile's mesh
/// and its floor drape of every layer it wears, in stacking order.
fn floor_group<'t>(
    tiles: &'t SortedMap<TileId, TileNeed>,
    r: ResourceId,
    is_floor: impl Fn(Class, u32) -> bool,
) -> Option<impl Iterator<Item = ResourceId> + Clone + 't> {
    let t = r.tile();
    let tn = tiles.get(&t)?;
    let img = tn.need.imagery.as_ref()?;
    let level = tn.need.level;
    if !is_floor(tn.need.class, level) {
        return None;
    }
    let drapes = layers(img)
        .iter()
        .map(move |x| ResourceId::drape(t, x.layer, level));
    let member = r == ResourceId::Mesh(t) || drapes.clone().any(|m| m == r);
    member.then(|| std::iter::once(ResourceId::Mesh(t)).chain(drapes))
}

/// Frees one load slot of `count`. A slot freed twice would wrap a `u32`
/// to `u32::MAX` and freeze its quota (or panic in a debug build): it
/// saturates at 0 instead, and `underflows` records it for `audit`.
fn release(count: &mut u32, underflows: &mut u32) {
    match count.checked_sub(1) {
        Some(n) => *count = n,
        None => *underflows = underflows.saturating_add(1),
    }
}

fn backoff(policy: FailurePolicy, failures: u32, why: Failure) -> Micros {
    match policy {
        FailurePolicy::RetryBackoff { first, max } => match why {
            Failure::Permanent => max,
            Failure::Transient | Failure::UnderWay => {
                let shift = failures.saturating_sub(1).min(30);
                Micros(first.0.saturating_mul(1 << shift).min(max.0))
            }
        },
        _ => Micros::ZERO,
    }
}

fn latency_bucket(d: Micros) -> usize {
    let ms = d.0 / 1_000;
    let i = (64 - ms.leading_zeros()) as usize;
    i.min(LATENCY_BUCKETS - 1)
}

impl Budget {
    /// Counts what the kept maps spent keeping their order since the last
    /// step took it.
    pub(super) fn walk_upkeep(&mut self) -> [u32; KeptMap::COUNT] {
        let mut by = Upkeep::default();
        by.file(KeptMap::Tiles, self.tiles.take_upkeep());
        by.file(KeptMap::Held, self.held_last.take_upkeep());
        self.arena.file_upkeep(&mut by);
        self.need.file_upkeep(&mut by);
        self.down.file_upkeep(&mut by);
        let by = by.by_map();
        let n = by.iter().fold(0u64, |a, b| a.saturating_add(*b));
        self.walk(usize::try_from(n).unwrap_or(usize::MAX));
        by.map(|n| u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Files the work counted since `counted` (the step's direct counts and
    /// its walks) under `pass`.
    fn pass_done(&self, pass: Pass, counted: &mut u64, st: &mut BudgetStats) {
        let total = u64::from(st.work) + u64::from(self.scratch.walked.load(Relaxed));
        st.work_by_pass[pass.index()] =
            u32::try_from(total.saturating_sub(*counted)).unwrap_or(u32::MAX);
        *counted = total;
    }

    /// Counts `n` more elements walked by the step.
    pub(super) fn walk(&self, n: usize) {
        // Relaxed: a counter the step alone reads, through `&self` (a
        // `Budget` stays `Sync`).
        let w = &self.scratch.walked;
        let n = sat_u32(n);
        w.store(w.load(Relaxed).saturating_add(n), Relaxed);
    }

    fn class_of(&self, r: ResourceId, mesh_class: Class) -> Class {
        match r {
            ResourceId::Mesh(_) => mesh_class,
            ResourceId::Drape { .. } => Class::Drape,
            ResourceId::Sea { .. } => Class::Sea,
        }
    }

    /// The content epoch `r` must be of: its class's, plus its layer's for
    /// a drape (D-A4: a layer refreshes on its own) and for a sea, its
    /// drape's layer: new imagery is a new sea.
    fn epoch(&self, r: ResourceId, class: Class) -> u64 {
        self.epochs[class]
            + r.epoch_layer()
                .map_or(0, |l| self.layer_epochs.get(&l).copied().unwrap_or(0))
    }

    /// Whether a resource of `class` at `level` is of the floor: the
    /// ground's levels up to `pinned_level` ([`Class::is_ground`]).
    pub(super) fn is_floor(&self, class: Class, level: u32) -> bool {
        class.is_ground() && self.cfg.pinned_level.is_some_and(|p| level <= p)
    }

    fn eff(&self) -> Eff {
        let batch = self.cfg.policy == Policy::Batch;
        let (num, den) = self.factor;
        let pct = if batch {
            100
        } else {
            match self.pressure {
                Pressure::Normal => 100,
                Pressure::Warning => u64::from(self.cfg.pressure.warning_percent),
                Pressure::Critical => u64::from(self.cfg.pressure.critical_percent),
                Pressure::Background => u64::from(self.cfg.pressure.background_percent),
            }
        };
        let scale = |b: Bytes, p: u64| {
            if b == Bytes::MAX {
                b
            } else {
                b.scaled(num, den).scaled(p, 100)
            }
        };
        let thermal_div = if batch {
            1
        } else {
            match self.thermal {
                Thermal::Nominal | Thermal::Fair => 1,
                Thermal::Serious => 2,
                Thermal::Critical => 4,
            }
        };
        let mut hard = PerClass::from_fn(|c| scale(self.cfg.hard_limit[c], 100));
        let mut target = PerClass::from_fn(|c| scale(self.cfg.target[c], pct));
        let mut overflow = PerClass::from_fn(|c| scale(self.cfg.overflow[c], pct));
        let cp = self.cfg.pool;
        let pool = (!batch && Class::ALL.iter().any(|c| cp.members[*c])).then(|| {
            let p = PoolEff {
                members: cp.members,
                target: scale(cp.target, pct),
                overflow: scale(cp.overflow, pct),
                hard: scale(cp.hard_limit, 100),
                floor_percent: cp.floor_percent,
                ceil_target: target,
                ceil_overflow: overflow,
                ceil_hard: hard,
            };
            for c in Class::ALL.into_iter().filter(|c| p.members[*c]) {
                let t = p.target(c, &self.ledger.gpu);
                target[c] = t;
                overflow[c] = p.overflow(c, t);
                hard[c] = p.hard(c, &self.ledger.gpu, t);
            }
            p
        });
        // What the executor holds outside any resource (the encoder's
        // scratch) is off the limits it would otherwise count against —
        // the pool's included, for its members'. Nothing is taken when
        // nothing is reserved: limits as they were.
        let reserved = self.cfg.reserved;
        let off = |b: Bytes, r: Bytes| if b == Bytes::MAX { b } else { b.minus(r) };
        let mut pool = pool;
        if let Some(p) = pool.as_mut() {
            // And the consumer's frame, off the pool alone.
            let members = Class::ALL
                .iter()
                .filter(|c| p.members[**c])
                .fold(self.cfg.frame_reserved, |a, c| a.plus(reserved[*c]));
            p.target = off(p.target, members);
            p.overflow = off(p.overflow, members);
            p.hard = off(p.hard, members);
            for c in Class::ALL {
                p.ceil_target[c] = off(p.ceil_target[c], reserved[c]);
                p.ceil_overflow[c] = off(p.ceil_overflow[c], reserved[c]);
                p.ceil_hard[c] = off(p.ceil_hard[c], reserved[c]);
            }
        }
        for c in Class::ALL {
            target[c] = off(target[c], reserved[c]);
            overflow[c] = off(overflow[c], reserved[c]);
            hard[c] = off(hard[c], reserved[c]);
        }
        Eff {
            // Read after the ranking (`Budget::envelope_step`).
            env: PerClass::splat(Bytes::ZERO),
            env_slots: PerClass::splat(0),
            env_decoded: Bytes::ZERO,
            pool,
            target,
            overflow,
            reserve: PerClass::from_fn(|c| {
                if hard[c] == Bytes::MAX {
                    Bytes::ZERO
                } else {
                    hard[c].scaled(u64::from(self.cfg.hard_reserve_percent), 100)
                }
            }),
            hard,
            // The decoded tier is a target like the GPU's: retargeted with
            // them and scaled by pressure. The copies an eviction demotes
            // to are tracked state, bounded by this.
            decoded: off(
                scale(self.cfg.decoded_target, pct),
                self.cfg.decoded_reserved,
            ),
            quota: {
                // The specification's number where it asks one, the
                // profile's elsewhere; the thermal state divides either.
                let base = self.max_in_flight();
                PerClass::from_fn(|c| (base[c] / thermal_div).max(1))
            },
            local: self.cfg.max_local_reads,
            encode: if self.cfg.encode_blocks_per_step == u64::MAX {
                u64::MAX
            } else {
                self.cfg.encode_blocks_per_step / u64::from(thermal_div)
            },
            upload: if self.cfg.upload_bytes_per_frame == Bytes::MAX {
                Bytes::MAX
            } else {
                Bytes(self.cfg.upload_bytes_per_frame.0 / u64::from(thermal_div))
            },
            batch,
        }
    }

    /// The ranks of the step before are cleared: what is ranked this step
    /// is ranked again (`set_ranks`).
    fn clear_ranks(&mut self) {
        let mut ranked = std::mem::take(&mut self.ranked_last);
        self.walk(ranked.len());
        for r in &ranked {
            if let Some(s) = self.arena.find(*r) {
                self.arena.set_rank(s, None, None);
            }
        }
        ranked.clear();
        self.ranked_last = ranked;
    }

    /// What the GPU holds untracked goes first; nothing of it is delivered
    /// this step (`deliver_one`).
    fn evict_orphans(&mut self, d: &mut Decisions) {
        self.orphans_now.clear();
        for r in std::mem::take(&mut self.orphans) {
            let tracked = self
                .arena
                .find(r)
                .is_some_and(|s| self.arena.has_gpu(s) || self.arena.has_transit(s));
            if !tracked && !self.orphans_now.contains(&r) {
                d.evict.push(r);
                self.orphans_now.push(r);
            }
        }
    }

    /// The work ranked (step 6): each wanted resource with a load or a
    /// delivery to start, at its key, in the keys' order.
    fn rank_jobs(
        &self,
        now: Micros,
        wants: super::downstream::Wants<'_>,
        is_coarsening: &dyn Fn(TileId) -> bool,
        presence: &dyn super::tier::PresenceOracle,
        jobs: &mut Vec<(PriorityKey, Job, Want)>,
    ) {
        jobs.clear();
        for r in self.down.jobs() {
            let Some(w) = wants.get(&r) else {
                continue;
            };
            // The slot looked up once for both.
            let e = self.arena.find(r);
            let (Some(job), _) = self.job_of_at(r, w, now, e) else {
                continue;
            };
            let key = self.key_of_at(r, w, now, is_coarsening, presence, e);
            jobs.push((
                key,
                job,
                Want {
                    urgency: key.urgency,
                    ..*w
                },
            ));
        }
        // Keys end in the resource: total, so unstable is stable.
        jobs.sort_unstable_by_key(|j| j.0);
        self.walk(jobs.len());
    }

    /// The ranked work's resources carry their rank, and are remembered
    /// for the next step to clear.
    fn set_ranks(&mut self, jobs: &[(PriorityKey, Job, Want)]) {
        self.ranked_last.extend(jobs.iter().map(|j| j.0.resource));
        // A burst of work does not keep its room once it is done.
        let used = self.ranked_last.len();
        super::sorted::trim(&mut self.ranked_last, used);
        for (k, _, w) in jobs {
            if let Some(s) = self.arena.find(k.resource) {
                self.arena.set_rank(s, Some(w.urgency), Some(Rank::of(k)));
            }
        }
    }

    /// Whether the ranked work `j` is a load the step may start: a load
    /// whose origin is down waits for its probe, out of the heap, so that
    /// it holds no place work of another origin could take.
    fn load_may_start(&self, j: &(PriorityKey, Job, Want), now: Micros) -> bool {
        let (key, job, w) = j;
        let r = key.resource;
        *job == Job::Load
            && (key.tier == Tier::Stored
                || !self.origin_holds_back(r, self.class_of(r, w.class), now))
    }

    /// The loads ahead that wait, counted by level as they are filed; what
    /// this step starts of them leaves the count (`start_ahead`).
    fn count_queued_ahead(&self, st: &mut BudgetStats) {
        for c in Class::ALL {
            for (l, n) in self.down.ahead_queued()[c].iter().enumerate() {
                st.levels.queued[c][l][LoadKind::Prefetch.index()] += n;
            }
        }
    }

    /// The loads ranked and not started: the queue, by level.
    fn count_queued(&self, jobs: &[(PriorityKey, Job, Want)], st: &mut BudgetStats) {
        for (k, job, w) in jobs {
            let loading = self
                .arena
                .find(k.resource)
                .is_some_and(|s| self.arena.loading(s));
            if *job == Job::Load && !loading {
                st.levels.queued[w.class][level_index(w.level)]
                    [LoadKind::of(Some(w.urgency)).index()] += 1;
            }
        }
    }

    /// Compression before eviction (CB9, law 4). Both policies: in a film
    /// a decision is a frame (law 2); nothing runs without a compressible
    /// copy. `still`: a step whose need changed nothing, the view at rest
    /// (law 2).
    fn compress_step(
        &mut self,
        eff: &Eff,
        still: bool,
        wants: super::downstream::Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let (pressed, hard) = self.compress_limits(eff);
        // The compressions in flight: the specification's tiles, scaled
        // with the thermal state as the encode lane is (CB9, law 6).
        let tiles = u64::from(self.costed.params.compress.flight_tiles);
        let flight = tiles.saturating_mul(super::cost::chain_blocks(256, 256));
        let lane = if eff.encode == u64::MAX || self.cfg.encode_blocks_per_step == 0 {
            flight
        } else {
            flight.saturating_mul(eff.encode) / self.cfg.encode_blocks_per_step
        };
        self.compress_pass(still, lane, &hard, &pressed, wants, d, st);
    }

    /// The detail scale's floor under the device's thermal state, in
    /// thousandths: a batch keeps its detail whatever the state.
    fn thermal_floor(&self, batch: bool) -> u32 {
        match (batch, self.thermal) {
            (true, _) => 1_000,
            (_, Thermal::Serious) => 1_500,
            (_, Thermal::Critical) => 2_000,
            _ => 1_000,
        }
    }

    /// The room for what a gesture may uncover: held until it moves past
    /// the margin either way — the score's hysteresis — so the list a host
    /// cuts to it holds while deliveries land and the sizes measured
    /// settle: a list cut again every step is a need that changes every
    /// step, and a view never at rest. A list a margin too long asks for
    /// what finds no place: it is not started (`EnvUse::admits`). A
    /// pressure, a retarget, a view that takes the room move it by more
    /// than the margin, at the next step. What is there of the reach and
    /// no pose lists holds its room (`Arena::kept_in_reach`): the list is
    /// cut to what it leaves.
    fn hold_reach_room(&mut self) {
        let room = self.reach_room_now(self.arena.kept_in_reach());
        let held = u64::from(self.reach_room);
        let margin = held * u64::from(self.spec.params.margin_permille) / 1_000;
        let moved = u64::from(room).saturating_add(margin) < held
            || u64::from(room) > held.saturating_add(margin);
        if moved {
            self.reach_room = room;
        }
    }

    /// Whether every drawn tile is drawn exactly: a batch's frame is
    /// ready.
    fn frame_exact(&self, tiles: &SortedMap<TileId, TileNeed>) -> bool {
        tiles
            .iter()
            .filter(|(_, n)| n.membership == Membership::Drawn)
            .all(|(t, tn)| self.tile_exact(*t, tn))
    }

    /// Whether `t` is drawn at its own mesh, wearing the drape of each of
    /// its layers at the level it needs.
    fn tile_exact(&self, t: TileId, tn: &TileNeed) -> bool {
        let item = self.down.drawn(ResourceId::Mesh(t));
        let exact = item.is_some_and(|i| i.role == Role::Exact);
        let mut drapes = Vec::new();
        self.drapes_of(t, tn, &mut drapes);
        let drape_ok = drapes.iter().all(|&(l, n)| {
            item.and_then(|i| i.drape(l))
                .is_some_and(|x| x.resource == ResourceId::drape(t, l, n))
        });
        exact && drape_ok
    }

    /// The step, into `d` (emptied by the caller, its buffers kept).
    pub(super) fn step(&mut self, input: FrameInput<'_>, d: &mut Decisions) {
        let now = input.now;
        self.take_inputs(now);
        let mut st = std::mem::take(&mut self.pending);
        // The work counted so far, for the split by pass (`pass_done`).
        let mut counted = 0u64;
        let mut eff = self.eff();
        self.scratch.room = None;
        self.scratch.swap_looks = PerClass::splat(self.cfg.swap_looks_per_step);
        self.clear_ranks();
        self.steps += 1;

        let arrivals = self.events.len();
        // What comes onto the GPU this step: a picture that was waiting for
        // its load, for the crossfade (law S3).
        let mut landed: Vec<ResourceId> = self
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Drawable(r, ..) => Some(*r),
                _ => None,
            })
            .collect();
        landed.sort_unstable();
        self.apply_events(now, &mut st);
        // What the device's strain sheds, read once for the step: the seas
        // worn are read again when it moves.
        self.shedding = self.sheds_optional();
        self.optional_in_way = false;
        if self.shedding != self.down.shedding() && self.ledger.gpu[Class::Sea] != Bytes::ZERO {
            self.down.everything_again();
        }
        self.evict_orphans(d);
        let mut need = std::mem::take(&mut self.need);
        self.read_need(&mut need, &input, &mut st);
        let tiles = need.tiles();
        let named = need.named();
        let full = self.cfg.policy == Policy::Batch;

        self.pass_done(Pass::Need, &mut counted, &mut st);
        // 2–3. Drape levels, the floor, the selection, the draw set, the
        // wants: what may have changed read again (`downstream`).
        let taken = self.downstream(tiles, named, input.presence, &mut st);
        self.pass_done(Pass::Downstream, &mut counted, &mut st);
        let wants = taken.wants(need.reach());
        let coarsening = taken.coarsening();
        // 3b. The crossfade: the drapes the draw set stopped wearing stay
        // under the ones it wears, kept, while those fade in — before the
        // marks, so the eviction never takes what a stack holds.
        // The camera at rest: since when no tile on screen is seen from
        // elsewhere.
        let view_moved = need.view_moved();
        if view_moved {
            self.view_moved = now;
        }
        let rested = (!view_moved).then(|| now.since(self.view_moved));
        self.fade_step((now, rested), &eff, (tiles, &landed), &mut st);
        self.pass_done(Pass::Firm, &mut counted, &mut st);

        // 4. Mark: needed now, or unneeded since when; the swap and chain
        // sets; the eviction order's newest group.
        self.mark(now, tiles, named, wants);
        self.pass_done(Pass::Mark, &mut counted, &mut st);

        // 5. Cancellations: timeouts; then what an epoch left
        // behind.
        self.cancel(now, &eff, d, &mut st);
        if !eff.batch {
            self.recycle(now, d, &mut st);
        }
        self.pass_done(Pass::Cancel, &mut counted, &mut st);

        // 6. Rank the work: the wanted resources with a load or a delivery
        // to start, kept up to date.
        // A time gone back reads every want's work again: a wait that ended
        // may have begun again.
        let back = self.last_now.is_some_and(|l| now < l);
        self.update_jobs(now, wants, input.presence, full || taken.full || back);
        let mut jobs = std::mem::take(&mut self.scratch.jobs);
        let is_coarsening = |t: TileId| coarsening.contains_key(&t);
        self.rank_jobs(now, wants, &is_coarsening, input.presence, &mut jobs);
        // The queue's clock, for the measures (`timings`): read by no
        // decision, and kept up where the work changes (`update_jobs`).
        self.queue_clock.drain(&mut d.timings);
        self.set_ranks(&jobs);
        // The key of a wanted resource, for those in flight or in transit.
        let key = |b: &Budget, r: ResourceId| {
            wants
                .get(&r)
                .map(|w| b.key_of(r, w, now, &is_coarsening, input.presence))
        };

        // The envelope (E2): what the present need has pending, reserved.
        if !eff.batch {
            self.envelope_step(&mut eff, &jobs, wants, &mut st);
        }

        let mut picked = std::mem::take(&mut self.scratch.picked);
        picked.clear();
        // Places: a `u32` each, as many as the jobs.
        let place = |i: usize| u32::try_from(i).unwrap_or(u32::MAX);
        picked.extend(
            jobs.iter()
                .enumerate()
                .filter(|(_, j)| self.load_may_start(j, now))
                .take(self.cfg.request_heap as usize)
                .map(|(i, _)| place(i)),
        );
        st.heap_len = sat_u32(picked.len());
        self.walk(picked.len());
        self.pass_done(Pass::Rank, &mut counted, &mut st);
        self.count_queued_ahead(&mut st);
        self.start(
            now,
            &eff,
            &jobs,
            &picked,
            &key,
            wants,
            input.presence,
            tiles,
            d,
            &mut st,
        );
        self.count_queued(&jobs, &mut st);

        self.pass_done(Pass::Start, &mut counted, &mut st);
        // 7. Deliveries.
        picked.clear();
        picked.extend(
            jobs.iter()
                .enumerate()
                .filter(|(_, j)| j.1 == Job::Deliver)
                .map(|(i, _)| place(i)),
        );
        self.walk(jobs.len() + picked.len());
        let (blocked, strained) = self.deliver(
            now, &eff, &jobs, &picked, tiles, coarsening, wants, d, &mut st,
        );

        self.say_awaited(now, &eff, &jobs, wants, tiles, d);

        self.pass_done(Pass::Deliver, &mut counted, &mut st);
        // 8. The upload plan (`picked` lent for its order by group).
        self.scratch.picked = picked;
        self.plan(&eff, &key, tiles, &mut d.upload_plan);
        picked = std::mem::take(&mut self.scratch.picked);
        st.work = st.work.saturating_add(sat_u32(self.arena.transits_len()));
        self.pass_done(Pass::Plan, &mut counted, &mut st);

        // 9. Compression before eviction (CB9, law 4), then eviction and
        // release.
        self.compress_step(&eff, named.is_empty(), wants, d, &mut st);
        self.pass_done(Pass::Compress, &mut counted, &mut st);
        if !eff.batch {
            self.evict(now, &eff, wants, d, &mut st);
        }
        // Every drape evicted this step, at whatever pass, takes its sea.
        self.evict_dependents(now, d, &mut st);
        self.pass_done(Pass::Evict, &mut counted, &mut st);

        // 10. Relaxation.
        let protected = self.protected_bytes();
        st.scale_cause = self.relax(
            now,
            &eff,
            &protected,
            (blocked, strained),
            !named.is_empty(),
        );
        d.sse_scale_milli = self.scale.max(self.thermal_floor(eff.batch));
        self.measure_uploads(now);
        st.envelope = eff.env;
        st.envelope_slots = eff.env_slots;
        self.last_now = Some(now);
        self.hold_reach_room();

        // Batch completeness. What the view waits on: work ranked, or in
        // flight or in transit — since the ranking, as nothing in flight
        // for the view lands or is cancelled in between, and what the step
        // started or delivered was ranked.
        self.walk(jobs.len());
        let pending_view =
            jobs.iter().any(|j| j.2.urgency <= Urgency::Drape) || self.down.view_waits();
        if eff.batch {
            self.walk(tiles.len());
            let complete = need.blockers() == 0 && self.frame_exact(tiles);
            d.frame_ready = complete && self.fatal.is_none();
        }
        d.fatal = self.fatal.clone();
        st.converged = if eff.batch {
            d.frame_ready
        } else {
            st.lost == 0 && st.fallback == 0 && st.held == 0 && st.underdraped == 0 && !pending_view
        };

        self.pass_done(Pass::Relax, &mut counted, &mut st);
        // Bookkeeping for the next step: the held set, then the prune.
        self.end_step(tiles);
        let pruned = self.prune(now, tiles, named, wants);
        st.work = st.work.saturating_add(pruned);
        self.pass_done(Pass::Prune, &mut counted, &mut st);
        #[cfg(debug_assertions)]
        self.check_marks(wants);
        jobs.clear();
        self.scratch.jobs = jobs;
        picked.clear();
        self.scratch.picked = picked;
        self.down.draw_set_into(&mut d.draw);
        self.fades.dress(
            &mut d.draw,
            now,
            self.cfg.imagery_fade,
            self.cfg.imagery_fade_driver,
        );
        // The stacks were stepped before the evictions: a drape under a
        // fade that gave its room to the view's work went with its sea
        // (I-S1), and that sea is worn no more.
        let a = &self.arena;
        for u in &mut d.draw.under {
            u.sea &= u
                .worn_sea()
                .is_some_and(|sea| a.find(sea).is_some_and(|s| a.has_gpu(s)));
        }
        // A step that changed nothing the walk reads: no need named, no
        // arrival, no decision, the same scale.
        let quiet = named.is_empty()
            && arrivals == 0
            && d.start.is_empty()
            && d.deliver.is_empty()
            && d.evict.is_empty()
            && d.release.is_empty()
            && d.cancel.is_empty()
            && d.upload_plan.items.is_empty()
            && d.sse_scale_milli == self.scratch.walked_scale
            && self.scratch.walked_counts == Some(walk_counts(&st));
        self.scratch.walked_scale = d.sse_scale_milli;
        self.scratch.walked_counts = Some(walk_counts(&st));
        self.level_stats(tiles, quiet, d, wants, now, &mut st);
        self.pass_done(Pass::Levels, &mut counted, &mut st);
        self.put_back(taken);
        self.need = need;

        // Statistics.
        st.gpu = self.ledger.gpu;
        st.drawable_by_level = *self.arena.gpu_by_level();
        st.target = eff.target;
        st.overflow = eff.overflow;
        st.hard_limit = eff.hard;
        if let Some(p) = eff.pool {
            // The pool's shares as the step leaves them.
            for c in Class::ALL.into_iter().filter(|c| p.members[*c]) {
                let t = p.target(c, &self.ledger.gpu);
                st.target[c] = t;
                st.overflow[c] = p.overflow(c, t);
            }
        }
        st.decoded = self.ledger.decoded;
        st.in_transit = self.ledger.in_transit;
        st.sse_scale_milli = d.sse_scale_milli;
        st.in_flight = self.in_flight;
        st.local_reads = self.local_reads;
        st.tracked = sat_u32(self.arena.len());
        self.walk(self.arena.transits_len());
        for r in self.arena.transits() {
            if let Some(s) = self.arena.find(r) {
                if let Some(t) = self.arena.transit(s) {
                    let c = self.arena.class(s);
                    st.transit[c] = st.transit[c].plus(t.held());
                    st.transient[c] = st.transient[c].plus(t.cost.transient);
                    st.transfer[c] = st.transfer[c].plus(t.cost.transfer);
                    let at = super::stats::level_index(self.arena.level(s));
                    st.transit_by_level[c][at] = st.transit_by_level[c][at].plus(t.held());
                }
            }
        }
        st.protected = protected;
        self.pass_done(Pass::Stats, &mut counted, &mut st);
        // What keeping the kept maps in order cost, this step and the
        // events applied since the last.
        st.upkeep_by_map = self.walk_upkeep();
        self.pass_done(Pass::Upkeep, &mut counted, &mut st);
        st.work = st.work.saturating_add(self.scratch.walked.swap(0, Relaxed));
        self.score_stats(&d.scores, &mut st);
        d.stats = st;
    }

    /// The crossfade's step (`fade`): the stacks the draw set's changes
    /// start, extend and end, given way under pressure — the platform's
    /// signal, or the drape class past its target and the headroom over it
    /// (its pool's share, as the view sets it) — and their statistics.
    fn fade_step(
        &mut self,
        (now, rested): (Micros, Option<Micros>),
        eff: &Eff,
        (needs, landed): (&SortedMap<TileId, TileNeed>, &[ResourceId]),
        st: &mut BudgetStats,
    ) {
        let c = Class::Drape;
        let pressed = (!eff.batch && self.pressure != Pressure::Normal)
            || self.ledger.gpu[c] > eff.target[c].plus(eff.overflow[c]);
        let at = super::fade::Clock {
            now,
            hold: self.cfg.imagery_fade.plus(self.cfg.imagery_fade_lag),
            driver: self.cfg.imagery_fade_driver,
            start: self.cfg.imagery_fade_start,
            rested,
        };
        let down = &self.down;
        let arena = &self.arena;
        let shedding = self.shedding;
        let tiles = &self.tiles;
        let scale = self.scale;
        // A tile's footprint ratio under the LOD's relaxation, as its level
        // is chosen from: a mesh's own need, or for a mesh drawn in the
        // place of others, the finest of theirs (law S1).
        let ratio_of = |t: TileId| {
            needs
                .get(&t)
                .and_then(|tn| tn.need.imagery.as_ref())
                .map(|i| i.footprint.relaxed(scale).ratio())
        };
        let done = self.fades.step(
            at,
            pressed,
            |m| down.drawn(m).map(|i| i.drapes()),
            // A sea is drawn only while the optional classes are not shed.
            |r| {
                (!shedding || !matches!(r, ResourceId::Sea { .. }))
                    && arena.find(r).is_some_and(|s| arena.has_gpu(s))
            },
            super::fade::Places {
                parent: |t: TileId| tiles.get(&t).and_then(|i| i.parent()),
                rect: |t: TileId| tiles.get(&t).and_then(|i| i.rect()),
                ratio: |m: ResourceId| {
                    ratio_of(m.tile())
                        .or_else(|| {
                            down.run(m)
                                .filter_map(|(t, _)| ratio_of(t))
                                .reduce(f64::max)
                        })
                        .unwrap_or(0.0)
                },
                landed: |r: ResourceId| landed.binary_search(&r).is_ok(),
            },
        );
        st.firm_moves = sat_u32(self.mark_firm());
        st.fades_started = done.started;
        st.fades_yielded = done.yielded;
        st.drapes_changed = done.changed;
        st.layers_switched = done.switched;
        st.fades_refused = done.refused;
        st.meshes_swapped = done.swapped;
        st.fades_inherited = done.inherited;
        st.fades_landed = done.landed;
        st.fades_spared = done.spared;
        st.fades_joined = done.joined;
        st.fades_ramping = sat_u32(self.fades.ramping());
        st.fading = sat_u32(self.fades.fading());
        let a = &self.arena;
        st.fading_bytes = self
            .fades
            .held()
            .filter_map(|r| a.find(r))
            .filter(|&s| !a.marked(s, Mark::Drawn))
            .filter_map(|s| a.gpu(s))
            .fold(Bytes::ZERO, |b, g| b.plus(g.bytes));
    }
}

impl Budget {
    /// The arena's firm marks follow the fades' step: the drapes the step
    /// took from a ramp lose the mark, those it gave one gain it. The room
    /// reads the mark (`Arena::next_room`); costs what the step changed,
    /// nothing on a step that moved no ramp.
    /// Returns the drapes it marked or unmarked.
    fn mark_firm(&mut self) -> usize {
        let moved = self.fades.firm_moved();
        if moved.is_empty() {
            return 0;
        }
        self.walk(moved.len());
        for &(r, on) in moved {
            if let Some(s) = self.arena.find(r) {
                self.arena.mark(s, Mark::Firm, on);
            }
        }
        moved.len()
    }

    /// Whether the arena's firm marks are the drapes a ramp holds: on the
    /// slots of those the fades name, and on no other.
    pub(super) fn firm_marked(&self) -> bool {
        let a = &self.arena;
        a.iter()
            .all(|s| a.marked(s, Mark::Firm) == self.fades.holds_firm(a.id(s)))
    }

    /// Marks `s`, a slot just made for `r`, firm if a ramp holds `r`: the
    /// fades' step marked only the slots that were there.
    pub(super) fn mark_firm_made(&mut self, s: Slot) {
        if self.fades.holds_firm(self.arena.id(s)) {
            self.arena.mark(s, Mark::Firm, true);
        }
    }
}

/// A moving pose's prediction: a candidate whose first use is
/// [`crate::UseKind::Predicted`], the one preload the present need (a
/// blocker, a drawn tile's drape) may take the slot of.
fn predicted(w: &Want) -> bool {
    w.urgency == Urgency::Candidate && w.q.use_kind == Some(crate::UseKind::Predicted)
}

/// Whether `w` is a candidate a pose asks for — the forecast's or an exact
/// path's: the need of a frame to come, not of the reachable floor.
fn of_a_pose(w: &Want) -> bool {
    w.urgency == Urgency::Candidate
        && matches!(
            w.q.use_kind,
            Some(crate::UseKind::Predicted | crate::UseKind::Exact)
        )
}

/// The anticipation's load score, coarse first: the level's place in the
/// top bits (`31 − level`, higher sorts first), the gain under it, capped.
fn coarse_first(level: u32, gain: i64) -> i64 {
    const LEVEL_SHIFT: u32 = 57;
    let gain = gain.clamp(0, (1 << LEVEL_SHIFT) - 1);
    (i64::from(31 - level.min(31)) << LEVEL_SHIFT) | gain
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::cost::Cost;
    use crate::error::AuditError;
    use crate::{BudgetConfig, Need, NeedSet};

    #[test]
    fn a_slot_freed_twice_saturates_and_is_recorded() {
        let (mut n, mut under) = (2u32, 0u32);
        release(&mut n, &mut under);
        assert_eq!((n, under), (1, 0));
        release(&mut n, &mut under);
        release(&mut n, &mut under);
        assert_eq!((n, under), (0, 1), "saturates at 0, the underflow counted");
    }

    /// **The frame's reservation comes off the pool**: the local tone's
    /// scene and grid lower the pool's target, overflow and hard limit by
    /// their bytes, and a member's own ceilings not at all; more than the
    /// pool's hard limit is refused and changes nothing.
    #[test]
    fn the_frames_reservation_comes_off_the_pool() {
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(512))).unwrap();
        let before = b.eff().pool.expect("a viewer's pool");
        let frame = Bytes::mib(23);
        b.reserve_frame(frame).unwrap();
        let after = b.eff().pool.expect("a viewer's pool");
        assert_eq!(after.target, before.target.minus(frame));
        assert_eq!(after.overflow, before.overflow.minus(frame));
        assert_eq!(after.hard, before.hard.minus(frame));
        assert_eq!(after.ceil_hard, before.ceil_hard);
        let too_much = Bytes(b.config().pool.hard_limit.0 + 1);
        assert!(b.reserve_frame(too_much).is_err());
        assert_eq!(b.config().frame_reserved, frame);
        b.reserve_frame(Bytes::ZERO).unwrap();
        assert_eq!(b.eff().pool.expect("a pool").hard, before.hard);
    }

    #[test]
    fn the_audit_reports_a_slot_underflow() {
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
        assert_eq!(b.audit(), Ok(()));
        release(&mut b.local_reads, &mut b.underflows);
        assert_eq!(b.local_reads, 0);
        assert_eq!(b.audit(), Err(AuditError::SlotUnderflow { count: 1 }));
    }

    /// O1.2's debt, closed by the recycle: a stale GPU copy redelivered in
    /// a step whose room is built would leave the room, its bytes still
    /// counted as evictable while on their way, and a later `make_room` of
    /// the step would free bytes that are not there. Since an epoch's
    /// recycle evicts every stale copy the room can count before the
    /// deliveries, it never happens. Here a candidate resident `r` and an idle
    /// one `v`, both stale after an epoch, are evicted on the epoch's step,
    /// and `r` is delivered again fresh. Without the recycle this is the
    /// old scenario — `r1`'s delivery builds the room evicting `v`, then
    /// `r`'s stale copy is delivered again — and `deliver_one`'s debug
    /// assertion fires on `r`.
    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "the room is checked by a debug assertion"
    )]
    fn a_stale_copy_never_reaches_the_steps_room() {
        let t3d = Class::Tiles3dMesh;
        let mut cfg = BudgetConfig::interactive(Bytes::mib(64));
        cfg.pinned_level = None;
        cfg.target[t3d] = Bytes::mib(4);
        cfg.hard_limit[t3d] = Bytes::mib(6);
        let mut b = Budget::new(cfg).unwrap();
        // The recycle, not the envelope: the present need's reserve follows
        // its pending bytes, so the candidates are not held back after `v`.
        let mut spec = crate::spec::Specification::interactive();
        spec.params.envelope.fall_permille = 1_000;
        b.specify(spec).unwrap();
        let tile = |x| TileId::from_terrain(1, x, 0);
        let (v, r, r1) = (tile(0), tile(1), tile(2));
        let want = |t: TileId, sse: f32| (t, Need::new(1, t3d).with_sse_excess(sse));
        let predicted = crate::PoseUse {
            kind: crate::UseKind::Predicted,
            p: 16_000,
            due: Micros::from_millis(500),
        };
        let need = |drawn: &[TileId], candidates: &[(TileId, f32)]| NeedSet {
            drawn: drawn.iter().map(|t| want(*t, 1.0)).collect(),
            candidates: candidates
                .iter()
                .map(|(t, s)| {
                    let (t, n) = want(*t, *s);
                    (t, n.with_use(predicted))
                })
                .collect(),
            ..NeedSet::default()
        };
        let mut now = Micros::ZERO;
        let mut step = |b: &mut Budget, n: &NeedSet| {
            now = now.plus(Micros(16_667));
            b.decide(crate::FrameInput::new(0, now, n))
        };
        let load = |b: &mut Budget, d: &Decisions, t: TileId, mib: u64| {
            let s = d.start.iter().find(|s| s.resource == ResourceId::Mesh(t));
            let s = s.unwrap_or_else(|| panic!("{t:?} not started: {d:?}"));
            b.on_loaded(s.resource, s.gen, Cost::flat(Bytes::mib(mib)));
        };
        let ack = |b: &mut Budget, d: &Decisions, t: TileId, mib: u64| {
            let (res, g) = d
                .deliver
                .iter()
                .find(|x| x.0 == ResourceId::Mesh(t))
                .unwrap();
            b.on_drawable(*res, *g, Bytes::mib(mib));
        };
        // `r` resident as a candidate, then `v` drawn beside it, then left.
        let alone = need(&[], &[(r, 0.0)]);
        let d = step(&mut b, &alone);
        load(&mut b, &d, r, 1);
        let d = step(&mut b, &alone);
        ack(&mut b, &d, r, 1);
        let with_v = need(&[v], &[(r, 0.0)]);
        let d = step(&mut b, &with_v);
        load(&mut b, &d, v, 3);
        let d = step(&mut b, &with_v);
        ack(&mut b, &d, v, 3);
        step(&mut b, &alone);
        step(&mut b, &alone);
        // A new epoch: the copies of `r` (a candidate) and `v` (left) are stale,
        // and neither is drawn: both recycled on the step that sees the
        // epoch; `r` and a fresher `r1` load.
        b.new_epoch(t3d, None);
        let both = need(&[], &[(r, 0.0), (r1, 3.0)]);
        let d = step(&mut b, &both);
        assert!(d.evict.contains(&ResourceId::Mesh(r)), "{d:?}");
        assert!(d.evict.contains(&ResourceId::Mesh(v)), "{d:?}");
        assert_eq!(
            d.stats.recycled[t3d][crate::stats::Recycled::Gpu.index()],
            2
        );
        load(&mut b, &d, r, 1);
        load(&mut b, &d, r1, 1);
        // Both delivered, `r` fresh: no stale copy of it left to be on its
        // way again (`deliver_one`'s assertion holds).
        let d = step(&mut b, &both);
        let mut delivered: Vec<_> = d.deliver.iter().map(|x| x.0).collect();
        delivered.sort_unstable();
        assert_eq!(delivered, [ResourceId::Mesh(r), ResourceId::Mesh(r1)]);
        assert!(b
            .resource(ResourceId::Mesh(r))
            .is_some_and(|x| x.gpu == Bytes::ZERO));
    }

    fn drape(level: u32) -> ResourceId {
        ResourceId::drape(TileId(1), crate::LayerId(0), level)
    }

    fn worn(level: u32) -> crate::decisions::DrapeChoice {
        crate::decisions::DrapeChoice {
            resource: drape(level),
            layer: crate::LayerId(0),
            level,
            need: level,
            capped: 0,
            uv: crate::UvTransform::IDENTITY,
            sea: false,
        }
    }

    /// A budget whose fades hold `drape(3)` in a ramp: a mesh that wore it
    /// wears `drape(4)`, the fade started now, the arena at its time.
    fn fading() -> Budget {
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
        let mesh = ResourceId::Mesh(TileId(1));
        b.fades.note(mesh, worn(3));
        let now = [worn(4)];
        b.fades.step(
            crate::fade::Clock {
                now: Micros(1_000),
                hold: Micros(1_000_000),
                driver: crate::FadeDriver::Time,
                start: crate::FadeStart::EVERY_CHANGE,
                rested: None,
            },
            false,
            |m| (m == mesh).then(|| now.iter()),
            |_| true,
            crate::fade::Places {
                parent: |_| None,
                rect: |_| None,
                ratio: |_| 0.0,
                landed: |_| true,
            },
        );
        assert!(b.fades.holds_firm(drape(3)), "the ramp holds the old drape");
        assert!(!b.fades.holds_firm(drape(4)));
        b.arena.advance(Micros(1_000), &[]);
        b
    }

    /// The firm marks' checker sees a mark the fades do not hold, and a
    /// drape they hold left unmarked.
    #[test]
    fn the_firm_marks_checker_sees_a_mark_off_the_ramps() {
        let mut b = fading();
        let held = b
            .arena
            .find_or_insert(drape(3), Class::Drape, 3, Micros(1_000));
        let free = b
            .arena
            .find_or_insert(drape(4), Class::Drape, 4, Micros(1_000));
        assert!(!b.firm_marked(), "a drape a ramp holds, unmarked");
        b.arena.mark(held, crate::state::Mark::Firm, true);
        assert!(b.firm_marked(), "the marks are the ramps'");
        b.arena.mark(free, crate::state::Mark::Firm, true);
        assert!(!b.firm_marked(), "a mark no ramp holds");
    }

    /// A slot made for a drape a ramp holds is marked firm, so the room
    /// of the step's own work never takes it; a slot made for another
    /// drape is not.
    #[test]
    fn a_slot_made_for_a_drape_a_ramp_holds_is_marked_firm() {
        let mut b = fading();
        let held = b
            .arena
            .find_or_insert(drape(3), Class::Drape, 3, Micros(1_000));
        b.mark_firm_made(held);
        let free = b
            .arena
            .find_or_insert(drape(4), Class::Drape, 4, Micros(1_000));
        b.mark_firm_made(free);
        assert!(b.arena.marked(held, crate::state::Mark::Firm));
        assert!(!b.arena.marked(free, crate::state::Mark::Firm));
        assert!(b.firm_marked());
    }

    /// The step's recount of the room sees the arena's count of a class's
    /// bytes drift from its residents' GPU copies, and names the class,
    /// the bytes counted and the bytes found.
    #[test]
    fn the_rooms_recount_sees_its_bytes_drift() {
        let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
        let now = Micros(1_000);
        b.arena.advance(now, &[]);
        let s = b
            .arena
            .find_or_insert(ResourceId::Mesh(TileId(7)), Class::TerrainMesh, 9, now);
        let gpu = crate::state::Gpu {
            gen: crate::types::Generation(1),
            bytes: Bytes(100),
            epoch: 0,
        };
        b.arena.put_gpu(s, &mut b.ledger, gpu);
        assert_eq!(b.arena.room_len(), 1, "the copy is in the room");
        assert_eq!(b.room_drift(), None);
        b.arena.skew_room_bytes(Class::TerrainMesh, Bytes(5));
        assert_eq!(
            b.room_drift(),
            Some((Class::TerrainMesh, Bytes(105), Bytes(100)))
        );
    }

    /// **A swap group is admitted by the decoded gate whole** (D-A1,
    /// `group_admitted`). The floor's mesh and drape wait decoded, claims
    /// the gate has not admitted, beside a blocker's admitted copy. The
    /// mesh, of the floor, is admitted by releasing the blocker's copy;
    /// then the drape finds no room left. The group does not go, and
    /// nothing was done for it: the ledger and the held bytes as they
    /// were, both members still claims, the blocker's copy still held,
    /// nothing released, evicted or withdrawn. With a drape that fits,
    /// the whole group is admitted, the blocker's copy released for it.
    #[test]
    fn a_swap_group_refused_by_the_decoded_gate_leaves_everything_as_it_was() {
        use crate::state::CpuCopy;
        use crate::types::Generation;
        for drape_fits in [false, true] {
            let mut b = Budget::new(BudgetConfig::interactive(Bytes::mib(64))).unwrap();
            let eff = b.eff();
            let cap = eff.decoded;
            assert!(cap > Bytes::mib(1), "a decoded tier to fill: {cap:?}");
            let tile = TileId::from_terrain(1, 0, 0);
            let (mesh, drape) = (
                ResourceId::Mesh(tile),
                ResourceId::drape(tile, LayerId(0), 1),
            );
            let blocker = ResourceId::Mesh(TileId::from_terrain(1, 1, 0));
            let decoded = |b: &mut Budget, r: ResourceId, class: Class, bytes: Bytes| {
                b.newest_at(Micros::ZERO);
                let s = b.arena.find_or_insert(r, class, 1, Micros::ZERO);
                b.arena.mark(s, Mark::Wanted, true);
                let copy = CpuCopy {
                    gen: Generation(1),
                    cost: Cost::flat(bytes),
                    epoch: 0,
                    delivered_before: false,
                };
                b.arena.put_cpu(s, &mut b.ledger, copy);
                s
            };
            let bs = decoded(&mut b, blocker, Class::TerrainMesh, cap.scaled(1, 2));
            let key = PriorityKey {
                precedence: crate::priority::Precedence::of(Urgency::Blocker),
                score: std::cmp::Reverse(0),
                urgency: Urgency::Blocker,
                tier: Tier::Decoded,
                resource: blocker,
            };
            b.arena
                .set_rank(bs, Some(Urgency::Blocker), Some(Rank::of(&key)));
            b.arena.admit(bs, true);
            let ms = decoded(&mut b, mesh, Class::TerrainMesh, cap.scaled(3, 4));
            let drape_bytes = if drape_fits {
                cap.scaled(1, 4)
            } else {
                cap.scaled(1, 2)
            };
            let ds = decoded(&mut b, drape, Class::Drape, drape_bytes);
            assert!(b.arena.is_claim(ms) && b.arena.is_claim(ds));
            let floor = |class| Want {
                urgency: Urgency::Floor,
                q: Quantised::default(),
                class,
                level: 1,
                mesh_bytes: Bytes::ZERO,
            };
            let members = [
                (mesh, floor(Class::TerrainMesh)),
                (drape, floor(Class::Drape)),
            ];
            let (ledger, held) = (b.ledger, b.arena.held_decoded());
            let taken = crate::downstream::Taken::default();
            let reach = SortedMap::default();
            let (mut d, mut st) = (Decisions::default(), BudgetStats::default());
            let admitted = b.group_admitted(&eff, &members, taken.wants(&reach), &mut d, &mut st);
            assert_eq!(admitted, drape_fits);
            assert_eq!(st.claims_refused, u32::from(!drape_fits));
            assert!(
                d.evict.is_empty() && d.cancel.is_empty(),
                "evicted {:?}, withdrawn {:?}",
                d.evict,
                d.cancel
            );
            if drape_fits {
                assert_eq!(d.release, [blocker]);
                assert!(b.arena.admitted(ms) && b.arena.admitted(ds));
                let held: Bytes = Class::ALL
                    .iter()
                    .fold(Bytes::ZERO, |x, c| x.plus(b.arena.held_decoded()[*c]));
                assert_eq!(held, cap.scaled(3, 4).plus(drape_bytes));
                continue;
            }
            assert!(d.release.is_empty(), "released {:?}", d.release);
            assert_eq!(b.ledger, ledger);
            for c in Class::ALL {
                assert_eq!(b.arena.held_decoded()[c], held[c], "{c:?}");
            }
            assert!(b.arena.is_claim(ms) && b.arena.is_claim(ds));
            assert!(b.arena.has_cpu(bs) && b.arena.admitted(bs));
        }
    }
}
