// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The per-resource state machine, the ledger it keeps exact, and the arena
//! that holds it.
//!
//! A resource's copies are independent: a load in flight, a decoded CPU
//! copy, a copy in transit to the consumer, a copy on the GPU. Each carries
//! the generation of the load that produced it and the content epoch it was
//! loaded under. Every change to a copy goes through the methods here, which
//! update the [`Ledger`](super::Ledger) in the same breath; `audit` checks
//! the two never drift.
//!
//! The resources live in a dense [`Arena`]: each tracked resource has a
//! [`Slot`], and its state is kept as columns indexed by slot — what every
//! full scan reads (class, which copies are held, the eviction key) in
//! small contiguous columns, each copy's payload in a column of its own, the
//! rarely read rest apart. A resource finds its slot through a hash index
//! with a fixed seed that is never iterated: every decision that walks the
//! resources walks the slots and orders what it finds by a total key, or —
//! a drape's drawable levels — reads an ordered index kept with the GPU
//! copies. Slots are assigned and reused deterministically (a freed slot is
//! the next one taken), though no decision depends on a slot's number:
//! when the tracked resources fall far under the columns' room, the arena
//! renumbers its live slots in order and gives the room back
//! ([`Arena::compact`]), every decision and the whole internal state
//! unchanged.
//!
//! The arena also keeps the eviction order up to date, rather than have a
//! step rebuild it (O1.2). A resource's eviction key — last needed, then
//! finer, then farther, then the resource — moves when the view touches it,
//! which is every step for everything drawn; so the arena files only what
//! the view left alone. The resources needed at the two most recent times
//! are *grouped*: listed by the time they were last needed, outside the
//! index. Every other resource holding a copy outside transit is *filed*: in
//! an ordered set per class and per copies held (both, GPU only, decoded
//! only), by its key, and its GPU bytes counted in its class's idle bytes
//! when it is not of the floor. When a third time comes, the older group's
//! resources not needed since are filed; a resource needed again leaves the
//! index for the newest group. So a step that draws what it drew moves
//! nothing, and one that turns files only what it left. A walk of the order
//! merges the index with the groups. The grouped copies the view's own
//! work may take — on the GPU, outside transit, not drawn, in no swap,
//! beside no ramp, above the floor — are kept in order too, by group,
//! class and recency weight ([`RoomIndex`]), so that a step that makes
//! room for a delivery neither collects nor sorts them.
//!
//! The newest group is not rewritten each step either (O1.4): its members
//! carry a mark, "needed at the newest time", rather than the time itself,
//! so a step that needs what it needed changes none of them. When the time
//! moves on, the caller names the members that the new step no longer
//! needs ([`Arena::advance`]): they alone take the old time and become the
//! older group. A time that goes back is played as before, every member
//! touched one by one ([`Arena::regress`]).
//!
//! Beyond the copies, a slot carries the marks of the sets a step keeps from
//! one step to the next — drawn, swap, chain, in flight or in transit, of
//! the floor's loads, wanted — so that the protected bytes are kept up to
//! date as copies and marks change, and every change of a slot's copies or
//! load is noted, for the step to know what changed since it last looked.

// The decisions are integer arithmetic: floats stay in `imagery` and
// `priority`, quantised once, where bit-exactness is controlled.
#![deny(clippy::float_arithmetic)]

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::BuildHasher;

use foldhash::fast::FixedState;
use hashbrown::HashTable;

use super::cost::Cost;
use super::priority::{PriorityKey, Urgency};
use super::sorted::SortedMap;
use super::stats::{layer_index, level_index, KeptMap, Upkeep, LAYERS, LEVELS};
use super::tier::Tier;
use super::tier::{Presence, Source};
use super::types::ResourceId;
use super::types::{sat_u32, Bytes, Class, Generation, LayerId, Micros, PerClass};
use super::Ledger;

/// A load in flight, or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Load {
    Idle,
    Loading {
        gen: Generation,
        source: Source,
        started: Micros,
        epoch: u64,
    },
}

/// A decoded CPU copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CpuCopy {
    pub gen: Generation,
    pub cost: Cost,
    pub epoch: u64,
    /// It reached the GPU once: delivering it again saves a fetch.
    pub delivered_before: bool,
}

/// A copy handed to the consumer, not yet acknowledged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Transit {
    pub gen: Generation,
    pub cost: Cost,
    pub epoch: u64,
}

impl Transit {
    /// The GPU bytes it holds until acknowledged: resident, and, for a
    /// texture the GPU encodes, the RGBA8 the encoder reads beside it —
    /// the peak, until the GPU has finished.
    pub fn held(&self) -> Bytes {
        self.cost.gpu.plus(self.cost.transient)
    }
}

/// A copy on the GPU, acknowledged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Gpu {
    pub gen: Generation,
    pub bytes: Bytes,
    pub epoch: u64,
}

/// A priority key without its resource, which the slot's id already is:
/// 16 bytes instead of 32 in every tracked slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rank {
    urgency: Urgency,
    score: std::cmp::Reverse<i64>,
    tier: Tier,
}

impl Rank {
    pub fn of(k: &PriorityKey) -> Self {
        Rank {
            urgency: k.urgency,
            score: k.score,
            tier: k.tier,
        }
    }

    /// The full key, for `resource`.
    pub fn key(self, resource: ResourceId) -> PriorityKey {
        PriorityKey {
            precedence: super::priority::Precedence::of(self.urgency),
            urgency: self.urgency,
            score: self.score,
            tier: self.tier,
            resource,
        }
    }
}

/// A tracked resource's place in the [`Arena`]: an index into its columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Slot(u32);

impl Slot {
    /// Its column index. A `u32` widens into a `usize` on every target the
    /// crate builds for (64-bit hosts, wasm32).
    fn i(self) -> usize {
        self.0 as usize
    }
}

// Which copies a slot holds, and what its payload columns mean, then the
// sets the step keeps it in: two bytes per slot, read before any payload.
/// The slot holds a tracked resource (a freed slot does not).
const LIVE: u16 = 1;
/// A decoded copy: `cpu` holds it.
const CPU: u16 = 1 << 1;
/// The decoded copy reached the GPU once (`CpuCopy::delivered_before`).
const DELIVERED: u16 = 1 << 2;
/// A copy in transit: `transit` holds it.
const TRANSIT: u16 = 1 << 3;
/// A copy on the GPU: `gpu` holds it.
const GPU: u16 = 1 << 4;
/// A load in flight: `load` holds it.
const LOADING: u16 = 1 << 5;
/// The load in flight reads a local store (`Source::Local`); else the
/// network, or a derivation as its payload says.
const LOCAL: u16 = 1 << 6;
/// Needed at one of the two most recent times: listed in that time's group,
/// not filed in the eviction index.
const GROUPED: u16 = 1 << 7;

/// The sets a step keeps a resource in, as marks on its slot ([`Mark`]).
const DRAWN: u16 = 1 << 8;
const SWAP: u16 = 1 << 9;
const CHAIN: u16 = 1 << 10;
const ACTIVE: u16 = 1 << 11;
const FLOOR_SET: u16 = 1 << 12;
const WANTED: u16 = 1 << 13;
const REACH: u16 = 1 << 14;
const FIRM: u16 = 1 << 15;

/// The sets a step keeps from one step to the next, as marks on the slots
/// of their members: what protects a resource, and what the view wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    /// Drawn: a mesh of the draw set, or a drape one wears.
    Drawn,
    /// The drawable half of a swap the view waits on.
    Swap,
    /// An ancestor of the drawn cut, drawable (a swap's member too).
    Chain,
    /// A load in flight or a copy in transit, until the prune notes it is
    /// neither ([`Arena::active`]).
    Active,
    /// A load started at the floor's levels (`Budget::floor_set`).
    FloorSet,
    /// Wanted or drawn at the last step (`Budget::wanted_last`).
    Wanted,
    /// A copy on the GPU whose tile is within the camera's reach, as the
    /// need lists it (`NeedSet::reach`, `Budget::mark_reach`): put when the
    /// copy lands or its tile enters the reach, taken off when its tile
    /// leaves it, and gone with the copy. What carries it is kept apart in
    /// the orders eviction reads ([`Scope`], `held_reach`): no walk passes
    /// over it to find what it may take.
    Reach,
    /// A drape beside the top of a stack a ramp holds (`FadeSet::holds_firm`),
    /// as of the fades' last step: kept from the room the step's own work
    /// makes, as a drawn copy is (`Budget::kept_from_work`).
    Firm,
}

impl Mark {
    fn bit(self) -> u16 {
        match self {
            Mark::Drawn => DRAWN,
            Mark::Swap => SWAP,
            Mark::Chain => CHAIN,
            Mark::Active => ACTIVE,
            Mark::FloorSet => FLOOR_SET,
            Mark::Wanted => WANTED,
            Mark::Reach => REACH,
            Mark::Firm => FIRM,
        }
    }
}

/// The time of the newest group, standing for it in a member's
/// `last_needed`: the group's members do not move when the time does.
const CUR: Micros = Micros(u64::MAX);

/// What changed of a resource ([`Arena::changes`]), as bits.
pub(super) struct Change;

impl Change {
    /// Its GPU copy: whether it is drawable, and its tier.
    pub const GPU: u8 = 1;
    /// Its decoded copy: its tier.
    pub const CPU: u8 = 1 << 1;
    /// Its load, its transit, its slot made: its work only.
    pub const LOAD: u8 = 1 << 2;
    /// Its tier otherwise: a store missed it, its slot went.
    pub const TIER: u8 = 1 << 3;
}

/// What [`Arena::advance`] did with a new time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Advance {
    /// The groups moved on: the leavers left.
    Moved,
    /// The newest group's own time: nothing moved, the leavers stay.
    Same,
    /// An earlier time: nothing moved; [`Arena::regress`] plays it.
    Back,
}

/// The release order, the low end of the decider's one value
/// (`docs/explorations/budget-eviction-prefetch-spec.md` §3.1, §8): the
/// band first — an optional class's before the fine, the fine before the
/// coarse, whatever the value (law 2) — packed in the top bits of the
/// value; then the value, lowest first; then finer, then farther; the
/// resource last, so the order is total.
pub(super) type EvictKey = (u64, Reverse<u32>, Reverse<u32>, ResourceId);

/// The band's place in [`EvictKey`]'s first field: its top two bits.
const BAND_SHIFT: u32 = 62;
/// The value's bits under the band's.
const VALUE_MASK: u64 = (1 << BAND_SHIFT) - 1;

// The bands, released first to last. The three of the ground keep their
// order among themselves, so their release order is the one it was.
/// An optional class's ([`Class::is_optional`]): the scene is whole
/// without it, so it goes first, whatever its value.
const BAND_OPTIONAL: u64 = 0;
/// Finer than [`super::spec::Params::coarse_through`].
const BAND_FINE: u64 = 1;
/// Up to `coarse_through`, above the floor.
const BAND_COARSE: u64 = 2;
/// The pinned floor.
const BAND_FLOOR: u64 = 3;
// In order, and in the band's two bits.
const _: () = assert!(
    BAND_OPTIONAL < BAND_FINE
        && BAND_FINE < BAND_COARSE
        && BAND_COARSE < BAND_FLOOR
        && BAND_FLOOR < 1 << (64 - BAND_SHIFT)
);

/// The copies a resource outside transit holds, as the eviction index files
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// A GPU copy and a decoded one.
    Both,
    /// A GPU copy only.
    Gpu,
    /// A decoded copy only.
    Cpu,
}

/// Which filed copies a walk of the eviction order visits, by the camera's
/// reach ([`Mark::Reach`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Those out of the camera's reach: all a proactive release and work
    /// ahead of the view may take of what nothing wants (`claim`).
    Unreached,
    /// Every one: the present need's work, the way back within the target.
    Every,
}

impl Held {
    /// Those with a GPU copy: what eviction walks.
    pub const GPU: [Held; 2] = [Held::Both, Held::Gpu];
    /// Every one.
    pub const ALL: [Held; 3] = [Held::Both, Held::Gpu, Held::Cpu];

    pub(crate) fn i(self) -> usize {
        match self {
            Held::Both => 0,
            Held::Gpu => 1,
            Held::Cpu => 2,
        }
    }
}

/// The resources last needed at one time.
#[derive(Debug, Default)]
struct Group {
    at: Option<Micros>,
    /// Each slot listed when it joined; a slot that left since (needed
    /// again later, freed) stays listed and is told apart by its time —
    /// [`CUR`] for the newest group's members.
    slots: Vec<Slot>,
}

/// One `T` by copies held, by class, for the filed resources out of the
/// camera's reach then for those within it ([`Scope`]).
type Filed<T> = [PerClass<[T; 3]>; 2];

/// The eviction order, kept up to date (see the module documentation).
#[derive(Debug)]
struct EvictIndex {
    /// The filed resources, those out of the camera's reach then those
    /// within it ([`Mark::Reach`]), by class and copies held, each set
    /// ordered by `(EvictKey, Slot)`: the standard library's ordered set,
    /// no structure of our own.
    filed: Filed<BTreeSet<(EvictKey, Slot)>>,
    /// By class, the GPU bytes of the filed resources outside the floor:
    /// none of them was needed this step, so all of them can be evicted.
    idle: PerClass<Bytes>,
    /// The newest group, and the one before.
    cur: Group,
    prev: Group,
    /// The newest group's members (live, marked [`CUR`]).
    cur_len: usize,
    /// While a time that went back is played: members carry their times,
    /// the newest group's too, as before the mark (`regress`).
    explicit: bool,
    /// The grouped copies the step's own work may take, in order.
    room: RoomIndex,
}

/// What the room of the view's own work may take of the grouped resources
/// (`Budget::make_room`): the GPU copies needed at one of the two most
/// recent times, outside transit, not drawn, in no swap the view waits on,
/// beside no top a ramp holds ([`Mark::Firm`]), above the floor — kept up
/// to date as copies, marks and groups change, rather than collected and
/// sorted by every step that makes room.
///
/// Each group's are split by class and recency weight, each part ordered
/// by its standing key ([`Arena::standing_key`]): within a part every
/// member adds the same recency term at the group's time, so the standing
/// order is the eviction order, whatever the specification weighs. A walk
/// merges the parts' heads by their eviction keys ([`RoomWalk`]). The one
/// exception is the value's clamp ([`VALUE_MASK`]): where a part's
/// recency term and the largest credit could reach it, two clamped values
/// tie and the order falls to the finer, which the standing key does not
/// read — that walk sorts what it walks. At the largest weight the clamp
/// is about twelve days of time away.
#[derive(Debug, Default)]
struct RoomIndex {
    /// By group (the newest, the older), by class and recency weight.
    parts: [RoomParts; 2],
    /// By class, their GPU bytes by what the step wants of them
    /// ([`Arena::set_want`]).
    bytes: PerClass<[Bytes; ROOM_WANTS]>,
    /// How many.
    len: usize,
}

/// The room's bytes by want: not wanted, then one per urgency.
pub(super) const ROOM_WANTS: usize = 9;

/// A group's part of the room: its group, class and recency weight.
type Part = (usize, (Class, u32));

/// A copy in the room, by where it stands: its standing key and slot.
type Standing = (EvictKey, Slot);

/// One group's room: by class and recency weight, its copies in standing
/// order.
type RoomParts = BTreeMap<(Class, u32), BTreeSet<Standing>>;

/// Where a slot stands in the room: its part, its standing key, its GPU
/// bytes and want.
type RoomEntry = (Part, (EvictKey, Slot), Bytes, usize);

/// A walk of the room in eviction order (`Arena::next_room`): each part's
/// last visited entry, or the walk sorted once where the clamp could tie.
#[derive(Debug, Default)]
pub(super) enum RoomWalk {
    #[default]
    Unstarted,
    Merged(Vec<(Part, Option<(EvictKey, Slot)>)>),
    Sorted(Vec<(EvictKey, Slot)>, usize),
}

impl Default for EvictIndex {
    fn default() -> Self {
        EvictIndex {
            filed: Default::default(),
            idle: PerClass::splat(Bytes::ZERO),
            cur: Group::default(),
            prev: Group::default(),
            cur_len: 0,
            explicit: false,
            room: RoomIndex::default(),
        }
    }
}

/// [`super::value::CERTAIN`] as an [`Order::prob`].
const CERTAIN_U16: u16 = 32_000;
const _: () = assert!(CERTAIN_U16 as u32 == super::value::CERTAIN);

/// What the eviction order reads, together.
#[derive(Clone, Copy, Debug, Default)]
struct Order {
    last_needed: Micros,
    /// The tile's last known distance, metres.
    distance: u32,
    /// The tile's level (clamped to [`MAX_ORDER_LEVEL`]) in the low five
    /// bits, its deadline band when last wanted
    /// ([`super::score::due_band`]) in the high three.
    level_band: u8,
    /// Why it was last wanted ([`super::score::WantReason::code`];
    /// [`NO_REASON`] before it ever was): statistics, for the reports.
    why: u8,
    /// Its probability of use when last wanted, [`super::value::CERTAIN`]
    /// units: the score's `P`.
    prob: u16,
}

/// The deepest level the release order tells apart: deeper ones sort as it
/// (the per-level breakdowns stop at 24 already).
pub(super) const MAX_ORDER_LEVEL: u32 = 31;
/// [`Order::why`] of a resource never wanted.
pub(super) const NO_REASON: u8 = u8::MAX;

impl Order {
    fn level(&self) -> u32 {
        u32::from(self.level_band & 31)
    }

    fn band(&self) -> usize {
        usize::from(self.level_band >> 5)
    }
}

/// A decoded copy's payload; whether it was delivered is a flag. Its
/// cost's resident and moved bytes: what an identity cost is whole, the
/// rest kept apart ([`CostExtra`]) for the few that are not.
#[derive(Clone, Copy, Debug, Default)]
struct CpuPayload {
    gen: Generation,
    gpu: Bytes,
    staging: Bytes,
    epoch: u64,
}

/// The parts of a cost that are not an identity's ([`Cost::is_identity`]):
/// a texture the GPU encodes on the way, or may compress in place later.
/// Kept by slot beside the column, so that nothing compressed costs a slot
/// more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CostExtra {
    transfer: Bytes,
    transient: Bytes,
    encode_blocks: u64,
    compressed: Bytes,
    compress_blocks: u64,
}

/// A load's payload; its source is a flag, or its `derived`.
#[derive(Clone, Copy, Debug, Default)]
struct LoadPayload {
    gen: Generation,
    started: Micros,
    epoch: u64,
    /// A derivation (`Source::Derived`): neither a store's read, which the
    /// slot's flags tell, nor the network.
    derived: bool,
    /// The decoded bytes the present decoded gate counted the copy at when
    /// it admitted the load (#484); zero for a load it did not admit.
    counted: Bytes,
}

/// What a slot keeps that no full scan reads.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Cold {
    first_wanted: Micros,
    unneeded_since: Micros,
    pub retry_at: Micros,
    pub deliver_after: Micros,
    pub failures: u32,
    pub discards: u16,
    /// How many times a class the scene needs took this optional
    /// resource's room (`engine`'s `yield_optional`): its wait before it is
    /// delivered again doubles with each ([`crate::SeaYield`]).
    pub yields: u16,
    pub presence: Option<Presence>,
    pub store_missed: bool,
    /// Which of `first_wanted`, `unneeded_since` hold a time, and whether
    /// the decoded copy it brings or holds was admitted by the present
    /// decoded gate (`ADMITTED`).
    has: u8,
    /// Its place in [`Arena::active`] while it is marked `Active`. In the
    /// room the other fields leave (`Cold` stays 48 bytes).
    active_at: u32,
    /// What the step wants of it, as the room counts its bytes
    /// ([`Arena::set_want`]): 0 for nothing, else one past the urgency.
    want: u8,
}

const _: () = assert!(std::mem::size_of::<Cold>() == 48);

/// The place of a GPU copy held ahead of the view among its class's and
/// kind's ([`Ahead`]): its probability of use, then finer first, then its
/// resource.
pub(super) type AheadKey = (u16, Reverse<u32>, ResourceId);

/// What a GPU copy held ahead of the view is held as: what its want's
/// reason says ([`Arena::set_place`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ahead {
    /// A preload delivered: a pose's candidate, a refresh, an ancestor's
    /// drape (`engine::is_preload`).
    Preload = 0,
    /// A mesh of the chain the view falls back on, not drawn.
    Chain = 1,
}

/// What a decoded copy is to the decoded tier's release, of what the view
/// is shown or wants now, in the order the tier lets them go
/// (`Budget::release_decoded`). What nothing wants is in the eviction
/// order instead. Each kind is kept in the eviction order its copies have
/// among themselves ([`Arena::standing_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spare {
    /// A copy of what the GPU holds and the view is shown: drawn, or in a
    /// swap.
    Shown = 0,
    /// A copy of what the GPU holds, wanted.
    Double = 1,
    /// A preload's only copy (`engine::is_preload`), waiting for room on
    /// the GPU.
    Preload = 2,
    /// The present need's only copy, waiting for its upload — the chain's
    /// meshes with it — that the present decoded gate admitted: held.
    Present = 3,
    /// The present need's only copy, waiting for its upload, that the gate
    /// has not admitted: a cached copy the need came to want, or the
    /// decoded twin of a GPU copy evicted. Not held: the tier releases it
    /// last, as it released the present need's copies before #484, until
    /// the gate finds it room.
    Claim = 4,
}

/// The place of a GPU copy wanted ahead of the view within the camera's
/// reach among its class's: finer first, then its resource — coverage
/// before detail there (`claim`).
pub(super) type ReachKey = (Reverse<u32>, ResourceId);

/// Where a slot is in the orders kept of what the view wants: among the
/// GPU copies wanted ahead — out of the camera's reach, or within it —
/// among the decoded copies.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Places {
    held: Option<(Ahead, AheadKey)>,
    reach: Option<ReachKey>,
    /// Its GPU bytes when it is in the reach's order (`reach`) and listed
    /// at less than certain use: what work ahead may ever take there.
    reach_room: Bytes,
    spare: Option<(Spare, EvictKey)>,
}

/// What a slot adds to the arena's tallies of decoded bytes that give way
/// to no preload, of GPU copies held ahead of the view and of those the
/// camera's reach alone keeps.
#[derive(Clone, Copy)]
struct Tally {
    firm: Bytes,
    gate: Bytes,
    ahead: Option<Bytes>,
    kept: Bytes,
    places: Places,
}

const FIRST_WANTED: u8 = 1;
const UNNEEDED: u8 = 1 << 1;
/// The present decoded gate admitted the copy this slot brings or holds
/// (#484): a present start it let through, or a wanted copy it found room
/// for. Cleared when the copy goes, when the GPU acknowledges holding it,
/// when nothing wants it any more, and when its want becomes a preload's;
/// set again only by the gate.
const ADMITTED: u8 = 1 << 2;

impl Cold {
    fn time(&self, bit: u8, t: Micros) -> Option<Micros> {
        (self.has & bit != 0).then_some(t)
    }

    pub fn first_wanted(&self) -> Option<Micros> {
        self.time(FIRST_WANTED, self.first_wanted)
    }

    pub fn unneeded_since(&self) -> Option<Micros> {
        self.time(UNNEEDED, self.unneeded_since)
    }

    pub fn set_first_wanted(&mut self, t: Option<Micros>) {
        self.first_wanted = t.unwrap_or(Micros::ZERO);
        self.has = (self.has & !FIRST_WANTED) | if t.is_some() { FIRST_WANTED } else { 0 };
    }

    pub fn set_unneeded_since(&mut self, t: Option<Micros>) {
        self.unneeded_since = t.unwrap_or(Micros::ZERO);
        self.has = (self.has & !UNNEEDED) | if t.is_some() { UNNEEDED } else { 0 };
    }

    /// `first_wanted.get_or_insert(now)`.
    pub fn first_wanted_or(&mut self, now: Micros) {
        if self.first_wanted().is_none() {
            self.set_first_wanted(Some(now));
        }
    }

    /// `unneeded_since.get_or_insert(now)`.
    pub fn unneeded_since_or(&mut self, now: Micros) {
        if self.unneeded_since().is_none() {
            self.set_unneeded_since(Some(now));
        }
    }

    /// Failed and waiting for its retry.
    pub fn backing_off(&self, now: Micros) -> bool {
        self.failures > 0 && self.retry_at > now
    }
}

/// The hash index's seed: fixed, so a run is the same on every target and
/// in every process. The index is only ever probed, never iterated.
const SEED: u64 = 0x7475_696c_655f_6275; // "tuile_bu"

/// Every tracked resource's state, by slot (see the module documentation).
#[derive(Debug)]
pub(super) struct Arena {
    hasher: FixedState,
    /// Resource → slot. Probed, never iterated.
    index: HashTable<Slot>,
    /// Freed slots, the last freed taken first.
    free: Vec<Slot>,
    /// The slots marked `Active` — a load in flight or a copy in transit,
    /// until the prune notes they are neither — in two runs: those still
    /// loading or in transit (`..active_busy`), then those that are
    /// neither, moved there the moment their last load or transit ended
    /// (each slot knows its place, `Cold::active_at`). The prune drops the
    /// second run whole, without a scan; no decision reads the order.
    active: Vec<Slot>,
    active_busy: usize,
    /// Live slots.
    live: usize,
    id: Vec<ResourceId>,
    class: Vec<Class>,
    flags: Vec<u16>,
    order: Vec<Order>,
    gpu: Vec<Gpu>,
    /// The copies in transit, by slot: few at a time, so kept apart.
    transit: SortedMap<u32, Transit>,
    /// The blocks their GPU encodes write, summed (CB5): zero without
    /// compression, so a plan reads no transit's cost for them.
    transit_blocks: u64,
    cpu: Vec<CpuPayload>,
    /// The decoded copies whose cost is not an identity's, by slot: made on
    /// the first such copy, so a budget that never sees imagery encoded on
    /// the GPU holds nothing for it.
    cpu_extra: Option<SortedMap<u32, CostExtra>>,
    /// The loads in flight, by slot: few at a time, so kept apart.
    load: SortedMap<u32, LoadPayload>,
    /// This step's urgency and priority of the slots with work, by slot:
    /// few, so kept apart rather than in two columns.
    ranks: SortedMap<u32, (Urgency, Rank)>,
    cold: Vec<Cold>,
    /// The decoded bytes its last copy landed at, by slot (zero: none
    /// landed yet): what a start of it brings once it is known.
    landed: Vec<Bytes>,
    /// The bytes of the GPU copies, per class, by level
    /// (`stats::level_index` of each slot's level): kept as `put_gpu` and
    /// `take_gpu` charge and credit the ledger, so a step reads it without
    /// a walk.
    gpu_by_level: PerClass<[Bytes; LEVELS]>,
    /// The GPU copies, the decoded copies and their bytes, per class, by
    /// level: kept with the ledger as `gpu_by_level` is.
    gpu_tiles_by_level: PerClass<[u32; LEVELS]>,
    cpu_by_level: PerClass<[Bytes; LEVELS]>,
    cpu_tiles_by_level: PerClass<[u32; LEVELS]>,
    /// The drapes with a GPU copy, in resource order: a tile's drawable
    /// drapes of one layer are a range of it, by level.
    gpu_drapes: BTreeSet<ResourceId>,
    /// The drapes' GPU copies and their bytes, by layer
    /// (`stats::layer_index`): kept as `gpu_by_level` is, so the step's
    /// layer statistics read them without a walk of `gpu_drapes`.
    gpu_layer_tiles: [u32; LAYERS],
    gpu_layer_bytes: [Bytes; LAYERS],
    /// The floor's last level (`BudgetConfig::pinned_level`).
    pinned: Option<u32>,
    /// The specification's terms the eviction key reads.
    valuation: super::value::Valuation,
    evict: EvictIndex,
    /// Every resource whose copies, load or tier changed, in order, with
    /// what changed ([`Change`]), since the step last took them
    /// ([`Arena::changes`]); a resource may come twice.
    changed: Vec<(ResourceId, u8)>,
    /// By class, the bytes of the protected resources (`protection_of`):
    /// kept up to date as copies and marks change.
    protected: PerClass<Bytes>,
    /// By class, the decoded bytes that give way to nothing a preload
    /// brings ([`Arena::firm_decoded`]).
    firm: PerClass<Bytes>,
    /// By class, the decoded bytes the tier will not release
    /// ([`Arena::held_decoded`]).
    gate: PerClass<Bytes>,
    /// By class, the bytes and the count of the GPU copies held ahead of
    /// the view ([`Arena::ahead`]).
    ahead: PerClass<Bytes>,
    ahead_tiles: PerClass<u32>,
    /// Those copies wanted ahead of the view, by class and kind
    /// ([`Ahead`]), the least likely used first — the probability their
    /// place gives them, then the finer, then the resource
    /// ([`Arena::next_ahead`]): where a preload looks for a weaker one to
    /// take the place of, and the envelope for what leaves it first,
    /// without a sort of every recent holder. `spares`: the decoded copies
    /// of what the view is shown or wants, by kind ([`Spare`]), in eviction
    /// order ([`Arena::standing_key`], [`Arena::next_spare`]): what the
    /// decoded tier releases of them, first to last. `held_upkeep`: the
    /// entries moved in both since the step last took the count.
    held_ahead: PerClass<[BTreeSet<AheadKey>; 2]>,
    /// Those wanted ahead of the view within the camera's reach
    /// ([`Mark::Reach`]), by class, the finer first
    /// ([`Arena::next_in_reach`]): the envelope lets none of them go, and
    /// of work ahead only a coarser tile of the reach takes one's place
    /// (`claim`) — it finds the finest at the head, without a look at the
    /// others. In neither order of `held_ahead`.
    held_reach: PerClass<BTreeSet<ReachKey>>,
    /// By class, the GPU bytes of `held_reach` listed at less than certain
    /// use ([`Arena::reach_room`]).
    reach_room: PerClass<Bytes>,
    /// By class, the GPU bytes the camera's reach alone keeps: of the
    /// copies within it that nothing wants and nothing protects
    /// ([`Arena::kept_in_reach`]).
    kept: PerClass<Bytes>,
    spares: [BTreeSet<EvictKey>; 5],
    held_upkeep: u64,
    /// The GPU copies by class, layer and content epoch: whether any is of
    /// an older epoch than its own, without a scan.
    gpu_epochs: BTreeMap<(Class, Option<LayerId>, u64), u32>,
    /// Slots that held nothing at some point since the prune last looked:
    /// the only ones a prune can free.
    emptied: Vec<Slot>,
    /// Re-keys of the release index by a change of place since the step
    /// last took them ([`Arena::take_rekeys`]).
    rekeys: u32,
}

/// The bytes one slot holds across the columns, its index and free-list
/// entries aside. It holds no `usize`, so the bound holds on wasm32 too:
/// every full scan walks the slots, and they are the bulk of the bytes per
/// tracked resource (240 B as one entry of an ordered map, its key apart).
pub(super) const SLOT_BYTES: usize = std::mem::size_of::<ResourceId>()
    + std::mem::size_of::<Class>()
    + std::mem::size_of::<u16>()
    + std::mem::size_of::<Order>()
    + std::mem::size_of::<Gpu>()
    + std::mem::size_of::<CpuPayload>()
    + std::mem::size_of::<Cold>();
const _: () = assert!(SLOT_BYTES <= MAX_SLOT_BYTES);
const MAX_SLOT_BYTES: usize = 139;

/// [`Arena::compact`]'s number for a slot that held nothing.
pub(super) const DEAD: u32 = u32::MAX;

/// The arena gives its columns' room back ([`Arena::compact`]) when the
/// tracked resources used less than a quarter of it ...
pub(super) const SHRINK_BELOW: usize = 4;
/// ... at this many prunes in a row (one every eighth step: 64 steps,
/// about a second at 60 Hz, so that a view passing through does not
/// compact). Measured: the five-minute soak, the tour, the pressure
/// scenario and P6.4's run never compact; the flight that grows the
/// tracked set to 4 889 and falls back to 995 compacts once ...
pub(super) const SHRINK_AFTER: u32 = 8;
/// ... down to twice the tracked resources: the columns grow by an eighth
/// when full, so the room given back is taken again only once the tracked
/// set has doubled, and a set that shrank by four is not compacted again
/// before it shrinks by two more.
pub(super) const SHRINK_TO: usize = 2;
/// Never below this many slots: a small arena is not worth compacting.
pub(super) const SHRINK_FLOOR: usize = 256;

impl Default for Arena {
    fn default() -> Self {
        Arena {
            hasher: FixedState::with_seed(SEED),
            index: HashTable::new(),
            free: Vec::new(),
            active: Vec::new(),
            active_busy: 0,
            live: 0,
            id: Vec::new(),
            class: Vec::new(),
            flags: Vec::new(),
            order: Vec::new(),
            gpu: Vec::new(),
            transit: SortedMap::default(),
            transit_blocks: 0,
            cpu: Vec::new(),
            cpu_extra: None,
            load: SortedMap::default(),
            ranks: SortedMap::default(),
            cold: Vec::new(),
            landed: Vec::new(),
            gpu_by_level: PerClass::splat([Bytes::ZERO; LEVELS]),
            gpu_tiles_by_level: PerClass::splat([0; LEVELS]),
            cpu_by_level: PerClass::splat([Bytes::ZERO; LEVELS]),
            cpu_tiles_by_level: PerClass::splat([0; LEVELS]),
            gpu_drapes: BTreeSet::new(),
            gpu_layer_tiles: [0; LAYERS],
            gpu_layer_bytes: [Bytes::ZERO; LAYERS],
            pinned: None,
            valuation: super::value::Valuation::default(),
            evict: EvictIndex::default(),
            changed: Vec::new(),
            protected: PerClass::splat(Bytes::ZERO),
            firm: PerClass::splat(Bytes::ZERO),
            gate: PerClass::splat(Bytes::ZERO),
            ahead: PerClass::splat(Bytes::ZERO),
            ahead_tiles: PerClass::splat(0),
            held_ahead: PerClass::default(),
            held_reach: PerClass::default(),
            reach_room: PerClass::splat(Bytes::ZERO),
            kept: PerClass::splat(Bytes::ZERO),
            spares: Default::default(),
            held_upkeep: 0,
            gpu_epochs: BTreeMap::new(),
            emptied: Vec::new(),
            rekeys: 0,
        }
    }
}

impl Arena {
    /// An empty arena for a budget whose floor ends at `pinned`.
    pub fn new(pinned: Option<u32>) -> Self {
        Arena {
            pinned,
            ..Arena::default()
        }
    }

    /// Files what its maps spent keeping their order since the last call.
    pub fn file_upkeep(&mut self, by: &mut Upkeep) {
        by.file(KeptMap::Transit, self.transit.take_upkeep());
        by.file(KeptMap::Load, self.load.take_upkeep());
        by.file(KeptMap::Ranks, self.ranks.take_upkeep());
        by.file(KeptMap::HeldAhead, std::mem::take(&mut self.held_upkeep));
    }

    /// How many resources are tracked.
    pub fn len(&self) -> usize {
        self.live
    }

    /// The slot of `r`, if tracked.
    pub fn find(&self, r: ResourceId) -> Option<Slot> {
        let h = self.hasher.hash_one(r);
        self.index.find(h, |s| self.id[s.i()] == r).copied()
    }

    /// The slot of `r`, tracked from now on if it was not, as a resource of
    /// `class` at `level`, first needed `now`, holding nothing. The newest
    /// group is `now`'s ([`Arena::advance`]).
    pub fn find_or_insert(&mut self, r: ResourceId, class: Class, level: u32, now: Micros) -> Slot {
        if let Some(s) = self.find(r) {
            return s;
        }
        let explicit = self.evict.explicit;
        let order = Order {
            last_needed: if explicit { now } else { CUR },
            distance: 0,
            level_band: u8::try_from(level.min(MAX_ORDER_LEVEL)).unwrap_or(31),
            why: NO_REASON,
            prob: CERTAIN_U16,
        };
        if explicit {
            // The group of `now` first: making it may file an older group,
            // which the new slot is not part of.
            self.group_at(now);
        } else {
            debug_assert_eq!(
                self.evict.cur.at,
                Some(now),
                "a slot joins the newest group"
            );
        }
        let s = match self.free.pop() {
            Some(s) => {
                let i = s.i();
                self.id[i] = r;
                self.class[i] = class;
                self.flags[i] = LIVE | GROUPED;
                self.order[i] = order;
                self.gpu[i] = Gpu::default();
                self.cpu[i] = CpuPayload::default();
                debug_assert!(
                    self.extra(s).is_none(),
                    "a freed slot kept a decoded copy's cost"
                );
                self.cold[i] = Cold::default();
                self.landed[i] = Bytes::ZERO;
                s
            }
            None => {
                // Slots are numbered by `u32`: four billion tracked
                // resources is far past any memory a budget manages.
                let s = Slot(u32::try_from(self.id.len()).unwrap_or(u32::MAX));
                self.grow();
                self.id.push(r);
                self.class.push(class);
                self.flags.push(LIVE | GROUPED);
                self.order.push(order);
                self.gpu.push(Gpu::default());
                self.cpu.push(CpuPayload::default());
                self.cold.push(Cold::default());
                self.landed.push(Bytes::ZERO);
                s
            }
        };
        let Arena {
            hasher, index, id, ..
        } = self;
        index.insert_unique(hasher.hash_one(r), s, |x| hasher.hash_one(id[x.i()]));
        self.live += 1;
        if explicit {
            self.join(s, now);
        } else {
            self.evict.cur.slots.push(s);
            self.evict.cur_len += 1;
        }
        self.changed.push((r, Change::LOAD));
        self.emptied.push(s);
        s
    }

    /// Makes room for one more slot in every column. A column grows by an
    /// eighth when full, not twice: the room is given back only once the
    /// tracked resources fell under a quarter of it ([`Arena::compact`]),
    /// so a doubling would leave up to half of every column unused until
    /// then.
    fn grow(&mut self) {
        fn grow<T>(v: &mut Vec<T>) {
            if v.len() == v.capacity() {
                v.reserve_exact((v.capacity() / 8).max(64));
            }
        }
        grow(&mut self.id);
        grow(&mut self.class);
        grow(&mut self.flags);
        grow(&mut self.order);
        grow(&mut self.gpu);
        grow(&mut self.cpu);
        grow(&mut self.cold);
        grow(&mut self.landed);
    }

    /// Whether the columns' room is far more than the tracked resources
    /// use: over [`SHRINK_FLOOR`] slots, and more than [`SHRINK_BELOW`]
    /// times the live ones.
    pub fn sparse(&self) -> bool {
        let room = self.room();
        room > SHRINK_FLOOR && room > SHRINK_BELOW.saturating_mul(self.live)
    }

    /// The slots the columns have room for before they grow.
    pub fn room(&self) -> usize {
        self.id.capacity()
    }

    /// Gives the columns' room back: the live slots moved down, in order,
    /// to `0..len()`, every column cut to [`SHRINK_TO`] times as many
    /// slots ([`SHRINK_FLOOR`] at least), the hash index rebuilt at that
    /// size, the free list emptied. `map` gets each old slot's new number,
    /// [`DEAD`] for a slot that held nothing, for the holders of slots
    /// outside the arena to follow ([`Arena::moved`]). Returns the entries
    /// moved: the slots walked, the index's entries, the filed sets' and
    /// the lists' (the maps keyed by slot count their own upkeep).
    ///
    /// The live slots keep their order, so every walk in slot order — the
    /// columns, the sets keyed by slot, the eviction index's ties (none:
    /// an [`EvictKey`] ends with the resource) — finds them in the same
    /// order. The slots taken next differ (the end of the columns, not the
    /// last freed): no decision reads a slot's number.
    pub fn compact(&mut self, map: &mut Vec<u32>) -> u64 {
        let n = self.id.len();
        map.clear();
        map.reserve_exact(n);
        let mut moved = n as u64;
        let mut w = 0usize;
        for i in 0..n {
            if self.flags[i] & LIVE == 0 {
                map.push(DEAD);
                continue;
            }
            map.push(u32::try_from(w).unwrap_or(DEAD));
            if w != i {
                self.id.swap(w, i);
                self.class.swap(w, i);
                self.flags.swap(w, i);
                self.order.swap(w, i);
                self.gpu.swap(w, i);
                self.cpu.swap(w, i);
                self.cold.swap(w, i);
                self.landed.swap(w, i);
            }
            w += 1;
        }
        debug_assert_eq!(w, self.live, "every live slot moved");
        let room = SHRINK_TO.saturating_mul(w).max(SHRINK_FLOOR);
        fn cut<T>(v: &mut Vec<T>, len: usize, room: usize) {
            v.truncate(len);
            v.shrink_to(room);
        }
        cut(&mut self.id, w, room);
        cut(&mut self.class, w, room);
        cut(&mut self.flags, w, room);
        cut(&mut self.order, w, room);
        cut(&mut self.gpu, w, room);
        cut(&mut self.cpu, w, room);
        cut(&mut self.cold, w, room);
        cut(&mut self.landed, w, room);
        // No slot is free: the list is emptied and its room given back
        // with the columns' (keeping room for every live slot to be freed
        // costs 4 B a slot, which the shrunk budget's ratchet counts; the
        // list grows again by doubling, a handful of allocations over a
        // session, none on a still step).
        self.free.clear();
        self.free.shrink_to_fit();
        let Arena { hasher, id, .. } = &*self;
        let mut index = HashTable::with_capacity(room);
        for (i, r) in id.iter().enumerate() {
            let s = Slot(u32::try_from(i).unwrap_or(DEAD));
            index.insert_unique(hasher.hash_one(*r), s, |x| hasher.hash_one(id[x.i()]));
        }
        moved += w as u64;
        self.index = index;
        // The sets keyed by slot: renumbered in place, their order kept
        // (each map counts the pass in its upkeep).
        let to = |n: &u32| map.get(*n as usize).copied().unwrap_or(DEAD);
        self.transit.rekey(to);
        if let Some(x) = &mut self.cpu_extra {
            x.rekey(to);
        }
        self.load.rekey(to);
        self.ranks.rekey(to);
        for (w, c) in [0, 1].into_iter().flat_map(|w| Class::ALL.map(|c| (w, c))) {
            for set in &mut self.evict.filed[w][c] {
                moved += set.len() as u64;
                *set = std::mem::take(set)
                    .into_iter()
                    .map(|(k, s)| (k, Slot(map[s.i()])))
                    .collect();
            }
        }
        for parts in &mut self.evict.room.parts {
            for set in parts.values_mut() {
                moved += set.len() as u64;
                *set = std::mem::take(set)
                    .into_iter()
                    .map(|(k, s)| (k, Slot(map[s.i()])))
                    .collect();
            }
        }
        // The lists: the slots that held nothing dropped (they name no
        // resource; a list's filter would skip them).
        moved += Self::moved(map, &mut self.evict.cur.slots);
        moved += Self::moved(map, &mut self.evict.prev.slots);
        moved += Self::moved(map, &mut self.emptied);
        // An active slot is live (only an empty slot is freed): none is
        // dropped, so each keeps its place.
        moved += Self::moved(map, &mut self.active);
        debug_assert!(
            self.active_consistent(),
            "the active slots keep their places"
        );
        moved
    }

    /// `slots` renumbered by a [`Arena::compact`]'s `map`, in order, the
    /// slots that held nothing dropped; its room cut to [`SHRINK_TO`] times
    /// what it holds. Returns the entries walked.
    pub fn moved(map: &[u32], slots: &mut Vec<Slot>) -> u64 {
        let walked = slots.len() as u64;
        slots.retain_mut(|s| match map.get(s.i()) {
            Some(&n) if n != DEAD => {
                *s = Slot(n);
                true
            }
            _ => false,
        });
        slots.shrink_to(SHRINK_TO.saturating_mul(slots.len()));
        walked
    }

    /// The new number of `s` after a [`Arena::compact`]'s `map`, if it
    /// held a resource.
    pub fn moved_slot(map: &[u32], s: Slot) -> Option<Slot> {
        map.get(s.i()).filter(|n| **n != DEAD).map(|n| Slot(*n))
    }

    /// Stops tracking the resource of `s`, which holds nothing; its slot
    /// is the next one taken.
    pub fn remove(&mut self, s: Slot) {
        debug_assert!(self.is_empty(s), "a slot is freed holding nothing");
        let h = self.hasher.hash_one(self.id[s.i()]);
        if let Ok(e) = self.index.find_entry(h, |x| *x == s) {
            e.remove();
        }
        if self.is_cur(s) {
            self.evict.cur_len -= 1;
        }
        self.ranks.remove(&s.0);
        // Untracked, it is asked of the presence index again.
        self.changed.push((self.id[s.i()], Change::TIER));
        self.flags[s.i()] = 0;
        self.free.push(s);
        self.live -= 1;
    }

    /// Every slot, live or not: `0..slots()`; [`Arena::live`] tells.
    pub fn slots(&self) -> u32 {
        u32::try_from(self.flags.len()).unwrap_or(u32::MAX)
    }

    /// The live slot of number `n`, if it is live.
    pub fn live(&self, n: u32) -> Option<Slot> {
        let s = Slot(n);
        (self.flags[s.i()] & LIVE != 0).then_some(s)
    }

    /// Every live slot, in slot order (not resource order).
    pub fn iter(&self) -> impl Iterator<Item = Slot> + '_ {
        (0..self.slots()).filter_map(|n| self.live(n))
    }

    pub fn id(&self, s: Slot) -> ResourceId {
        self.id[s.i()]
    }

    pub fn class(&self, s: Slot) -> Class {
        self.class[s.i()]
    }

    pub fn level(&self, s: Slot) -> u32 {
        self.order[s.i()].level()
    }

    /// Why `s` was last wanted (`None` before it ever was), its
    /// probability of use then, and its deadline band: what the score read.
    pub fn place(&self, s: Slot) -> (Option<super::score::WantReason>, u32, usize) {
        let o = self.order[s.i()];
        (
            super::score::WantReason::of_code(o.why),
            u32::from(o.prob),
            o.band(),
        )
    }

    /// The re-keys of the release index by a change of place since the
    /// last call: each O(log N), only for a resource whose probability
    /// moved.
    pub fn take_rekeys(&mut self) -> u32 {
        std::mem::take(&mut self.rekeys)
    }

    /// The specification's table the release key reads.
    pub fn valuation(&self) -> &super::value::Valuation {
        &self.valuation
    }

    /// The copies `s` holds, as the release key reads them.
    pub fn held_copies(&self, s: Slot) -> Option<Held> {
        self.held(s)
    }

    /// When the resource of `s` was last needed.
    pub fn last_needed(&self, s: Slot) -> Micros {
        match self.order[s.i()].last_needed {
            CUR => self.evict.cur.at.unwrap_or(Micros::ZERO),
            t => t,
        }
    }

    /// Whether `s` is a member of the newest group.
    fn is_cur(&self, s: Slot) -> bool {
        let f = self.flags[s.i()];
        f & LIVE != 0 && f & GROUPED != 0 && self.order[s.i()].last_needed == CUR
    }

    /// The newest group's time, once a step made one.
    pub fn newest(&self) -> Option<Micros> {
        self.evict.cur.at
    }

    /// Whether `s` is a member of the newest group.
    pub fn is_newest(&self, s: Slot) -> bool {
        self.is_cur(s)
    }

    /// How many members the newest group has.
    pub fn newest_len(&self) -> usize {
        self.evict.cur_len
    }

    /// Whether `s` holds a tracked resource.
    pub fn live_slot(&self, s: Slot) -> bool {
        self.has(s, LIVE)
    }

    /// Level, distance and last needed (a newest group's member at the
    /// group's time), for the test-only snapshot.
    pub fn order_fields(&self, s: Slot) -> (u32, u32, Micros) {
        let o = self.order[s.i()];
        (o.level(), o.distance, self.last_needed(s))
    }

    pub fn set_distance(&mut self, s: Slot, d: u32) {
        if self.order[s.i()].distance == d {
            return;
        }
        let places = self.places(s);
        self.unfile(s);
        self.order[s.i()].distance = d;
        self.file(s);
        self.replace(s, places);
    }

    /// Sets the place of `s` in the need: why it is wanted, its
    /// probability of use ([`super::value::CERTAIN`] units) and deadline
    /// band. Its key moves only when the probability changed.
    pub fn set_place(&mut self, s: Slot, why: super::score::WantReason, prob: u32, band: usize) {
        let prob = u16::try_from(prob.min(super::value::CERTAIN)).unwrap_or(CERTAIN_U16);
        let why = why.code();
        let o = self.order[s.i()];
        let level_band = (o.level_band & 31) | (u8::try_from(band.min(7)).unwrap_or(7) << 5);
        if o.prob == prob && o.level_band == level_band && o.why == why {
            return;
        }
        // Only the probability is in the key: the rest is statistics. A
        // grouped resource is in no index: nothing to re-key.
        let rekey = o.prob != prob;
        let places = self.places(s);
        let gate = self.gate_bytes(s);
        if rekey {
            if !self.grouped(s) && self.held(s).is_some() {
                self.rekeys = self.rekeys.saturating_add(1);
            }
            self.unfile(s);
        }
        let o = &mut self.order[s.i()];
        o.prob = prob;
        o.level_band = level_band;
        o.why = why;
        if self.wanted_ahead_as(s) == Some(Ahead::Preload) {
            // A preload's: outside the gate, whose admission it no longer
            // holds should the present need come back to it.
            self.cold[s.i()].has &= !ADMITTED;
        }
        if rekey {
            self.file(s);
        }
        self.regate(s, gate);
        self.replace(s, places);
    }

    /// The resource of `s` was needed at `t`, the newest group's time (once
    /// [`Arena::advance`] made it so): it joins the newest group, leaving
    /// the index if it was filed. A member stays as it is.
    pub fn touch(&mut self, s: Slot, t: Micros) {
        if self.evict.explicit {
            self.touch_explicit(s, t);
            return;
        }
        debug_assert_eq!(self.evict.cur.at, Some(t), "touched at the newest time");
        if self.is_cur(s) {
            return;
        }
        if self.grouped(s) {
            self.unroom(s);
        } else {
            self.unfile(s);
            self.set(s, GROUPED, true);
        }
        self.order[s.i()].last_needed = CUR;
        self.evict.cur.slots.push(s);
        self.evict.cur_len += 1;
        self.enroom(s);
    }

    /// `touch` with the time written in the slot: the group of `t` made
    /// first, the slot joining the group of its time.
    fn touch_explicit(&mut self, s: Slot, t: Micros) {
        self.group_at(t);
        if self.grouped(s) {
            if self.order[s.i()].last_needed == t {
                return;
            }
            self.unroom(s);
        } else {
            self.unfile(s);
            self.set(s, GROUPED, true);
        }
        self.order[s.i()].last_needed = t;
        self.join(s, t);
        self.enroom(s);
    }

    /// The newest time is `t`. Later than the newest group's: the older
    /// group's resources not needed since are filed; `leavers` — the newest
    /// group's members a step at `t` no longer needs, every one of them —
    /// become the older group, at the newest group's time; the other
    /// members stay, now members at `t`, without a write. The newest
    /// group's time itself: nothing moves. Earlier: nothing moves either,
    /// and [`Arena::regress`] must play the step.
    pub fn advance(&mut self, t: Micros, leavers: &[Slot]) -> Advance {
        debug_assert!(!self.evict.explicit, "a time gone back is settled first");
        let at = self.evict.cur.at;
        match at {
            Some(a) if t == a => return Advance::Same,
            Some(a) if t < a => return Advance::Back,
            _ => {}
        }
        for &s in leavers {
            self.unroom(s);
        }
        let old = std::mem::take(&mut self.evict.prev);
        if let Some(pat) = old.at {
            for &s in &old.slots {
                if self.has(s, LIVE) && self.grouped(s) && self.order[s.i()].last_needed == pat {
                    self.unroom(s);
                    self.set(s, GROUPED, false);
                    self.file(s);
                }
            }
        }
        debug_assert!(
            self.evict.room.parts[1].is_empty(),
            "the older group's room went with it"
        );
        let mut slots = old.slots;
        slots.clear();
        if let Some(a) = at {
            for &s in leavers {
                debug_assert!(self.is_cur(s), "a leaver is a member of the newest group");
                self.order[s.i()].last_needed = a;
                slots.push(s);
            }
            self.evict.cur_len -= leavers.len();
        } else {
            debug_assert!(leavers.is_empty(), "no group, no member");
        }
        self.evict.prev = Group { at, slots };
        self.evict.cur.at = Some(t);
        for &s in leavers {
            self.enroom(s);
        }
        // The newest group's list keeps the members that left it: dropped
        // once they outnumber the members.
        if self.evict.cur.slots.len() > 2 * self.evict.cur_len + 64 {
            self.compact_newest();
        }
        Advance::Moved
    }

    /// The newest group's list, its members only, each once.
    fn compact_newest(&mut self) {
        let mut slots = std::mem::take(&mut self.evict.cur.slots);
        slots.retain(|&s| self.is_cur(s));
        slots.sort_unstable();
        slots.dedup();
        self.evict.cur.slots = slots;
    }

    /// A step at a time earlier than the newest group's: every member of the
    /// newest group takes its time, and until [`Arena::settle`] the groups
    /// are kept as before the mark — the caller touches every resource the
    /// step needs. Returns the work: the members written.
    pub fn regress(&mut self) -> usize {
        let at = self.evict.cur.at.unwrap_or(Micros::ZERO);
        let slots = std::mem::take(&mut self.evict.cur.slots);
        for &s in &slots {
            if self.is_cur(s) {
                self.order[s.i()].last_needed = at;
            }
        }
        let n = slots.len();
        self.evict.cur.slots = slots;
        self.evict.cur_len = 0;
        self.evict.explicit = true;
        n
    }

    /// Ends a step [`Arena::regress`] began: the newest group's resources
    /// marked members again. Returns them, for the caller to know whom the
    /// next step may leave.
    pub fn settle(&mut self, out: &mut Vec<Slot>) {
        if !self.evict.explicit {
            return;
        }
        let at = self.evict.cur.at;
        let mut slots = std::mem::take(&mut self.evict.cur.slots);
        slots.retain(|&s| {
            self.has(s, LIVE) && self.grouped(s) && Some(self.order[s.i()].last_needed) == at
        });
        slots.sort_unstable();
        slots.dedup();
        for &s in &slots {
            self.order[s.i()].last_needed = CUR;
        }
        self.evict.cur_len = slots.len();
        out.extend_from_slice(&slots);
        self.evict.cur.slots = slots;
        self.evict.explicit = false;
    }

    /// Lists `s` in the group of `t`, which is one of the two.
    fn join(&mut self, s: Slot, t: Micros) {
        let e = &mut self.evict;
        if e.cur.at == Some(t) {
            e.cur.slots.push(s);
        } else {
            e.prev.slots.push(s);
        }
    }

    /// Makes `t` one of the two group times: a new time files the older
    /// group's resources still last needed at its time, and the newer group
    /// becomes the older.
    fn group_at(&mut self, t: Micros) {
        let e = &mut self.evict;
        if e.cur.at == Some(t) || e.prev.at == Some(t) {
            return;
        }
        let old = std::mem::take(&mut e.prev);
        if let Some(at) = old.at {
            for &s in &old.slots {
                if self.has(s, LIVE) && self.grouped(s) && self.order[s.i()].last_needed == at {
                    self.unroom(s);
                    self.set(s, GROUPED, false);
                    self.file(s);
                }
            }
        }
        let mut slots = old.slots;
        slots.clear();
        let cur = std::mem::replace(&mut self.evict.cur, Group { at: Some(t), slots });
        self.evict.prev = cur;
        // The newest group's members, at their time, are the older group's
        // now: its room with them.
        let room = &mut self.evict.room;
        debug_assert!(
            room.parts[1].is_empty(),
            "the older group's room went with it"
        );
        room.parts.swap(0, 1);
    }

    /// The eviction key of the resource of `s`: its band, then its value —
    /// when it was last needed, weighed by the recency term, plus what
    /// releasing it would cost to undo per byte (the restore-cost credit,
    /// scaled by the reference size over its own, at most sixteen times) —
    /// then finer, farther, the resource.
    pub fn evict_key(&self, s: Slot) -> EvictKey {
        self.key_at(s, self.last_needed(s))
    }

    /// The eviction key of `s`, its recency apart: its place among the
    /// resources needed at one same time, whatever that time — what the
    /// view wants now are all needed now. Under a specification that
    /// weighs recency alike for every class and level (the ones this crate
    /// ships), exactly their eviction order.
    fn standing_key(&self, s: Slot) -> EvictKey {
        self.key_at(s, Micros::ZERO)
    }

    fn key_at(&self, s: Slot, last_needed: Micros) -> EvictKey {
        let o = self.order[s.i()];
        let v = &self.valuation;
        let class = self.class(s);
        let at = level_index(o.level());
        let band: u64 = if class.is_optional() {
            BAND_OPTIONAL
        } else if self.is_floor(s) {
            BAND_FLOOR
        } else if v.coarse(o.level()) {
            BAND_COARSE
        } else {
            BAND_FINE
        };
        let held = self.held(s).map(|h| {
            let bytes = match h {
                Held::Cpu => self.cpu_bytes(s),
                Held::Both | Held::Gpu => self.gpu[s.i()].bytes,
            };
            (h, bytes)
        });
        let value = v
            .held_value(class, at, last_needed, held, u32::from(o.prob))
            .0
            .min(VALUE_MASK);
        (
            band << BAND_SHIFT | value,
            Reverse(o.level()),
            Reverse(o.distance),
            self.id[s.i()],
        )
    }

    /// Takes the specification's table: when it changes, every filed
    /// resource is filed again under its new key, and every decoded copy
    /// of what the view wants placed again (a re-specification's one-off
    /// cost, O(N log N)). Returns how many were.
    pub fn set_valuation(&mut self, v: super::value::Valuation) -> usize {
        if self.valuation == v {
            return 0;
        }
        let mut filed: Vec<Slot> = Vec::new();
        for sets in &mut self.evict.filed {
            for c in Class::ALL {
                for set in &mut sets[c] {
                    filed.extend(set.iter().map(|(_, s)| *s));
                    set.clear();
                }
            }
        }
        let spares: Vec<ResourceId> = self
            .spares
            .iter_mut()
            .flat_map(std::mem::take)
            .map(|k| k.3)
            .collect();
        // The room's parts and keys read the table too: put again whole.
        let roomed: Vec<Slot> = self
            .evict
            .room
            .parts
            .iter()
            .flat_map(|parts| parts.values().flat_map(|set| set.iter().map(|&(_, s)| s)))
            .collect();
        self.evict.room = RoomIndex::default();
        self.valuation = v;
        for &s in &roomed {
            self.enroom(s);
        }
        for &s in &filed {
            let (k, class, h) = (self.node_key(s.0), self.class(s), self.held(s));
            if let Some(h) = h {
                let w = self.within(s);
                self.evict.filed[w][class][h.i()].insert(k);
            }
        }
        for &r in &spares {
            if let Some((kind, k)) = self.find(r).and_then(|s| self.places(s).spare) {
                self.spares[kind as usize].insert(k);
            }
        }
        filed.len() + spares.len() + roomed.len()
    }

    /// Whether the resource of `s` is of the floor.
    pub fn is_floor(&self, s: Slot) -> bool {
        self.class(s).is_ground() && self.pinned.is_some_and(|p| self.order[s.i()].level() <= p)
    }

    /// Whether `s` is grouped (needed at one of the two most recent times)
    /// rather than filed.
    pub fn grouped(&self, s: Slot) -> bool {
        self.has(s, GROUPED)
    }

    /// The grouped slots, unordered, a slot possibly more than once.
    pub fn grouped_slots(&self) -> impl Iterator<Item = Slot> + '_ {
        let e = &self.evict;
        let newest = e.cur.slots.iter().copied().filter(move |&s| {
            self.has(s, LIVE) && self.grouped(s) && {
                let t = self.order[s.i()].last_needed;
                t == CUR || (e.explicit && Some(t) == e.cur.at)
            }
        });
        let older = e.prev.slots.iter().copied().filter(move |&s| {
            self.has(s, LIVE) && self.grouped(s) && Some(self.order[s.i()].last_needed) == e.prev.at
        });
        newest.chain(older)
    }

    /// The copies `s` holds as the index files them; none in transit.
    fn held(&self, s: Slot) -> Option<Held> {
        let f = self.flags[s.i()];
        if f & TRANSIT != 0 {
            return None;
        }
        match (f & GPU != 0, f & CPU != 0) {
            (true, true) => Some(Held::Both),
            (true, false) => Some(Held::Gpu),
            (false, true) => Some(Held::Cpu),
            (false, false) => None,
        }
    }

    /// The GPU bytes a filed `s` holding `h` counts as idle.
    fn idle_bytes(&self, s: Slot, h: Held) -> Bytes {
        if h == Held::Cpu || self.is_floor(s) {
            Bytes::ZERO
        } else {
            self.gpu[s.i()].bytes
        }
    }

    /// Which of the index's two halves files `s`: 1 within the camera's
    /// reach, 0 out of it.
    fn within(&self, s: Slot) -> usize {
        usize::from(self.has(s, REACH))
    }

    /// Takes a filed `s` out of the index, before its copies, its key or
    /// its reach change.
    fn unfile(&mut self, s: Slot) {
        if self.grouped(s) {
            self.unroom(s);
            return;
        }
        let Some(h) = self.held(s) else {
            return;
        };
        let (k, class, idle) = (self.node_key(s.0), self.class(s), self.idle_bytes(s, h));
        let w = self.within(s);
        let e = &mut self.evict;
        let was = e.filed[w][class][h.i()].remove(&k);
        debug_assert!(was, "a filed slot is in the index");
        e.idle[class] = e.idle[class].minus(idle);
    }

    /// Files `s` again, once its copies or its key changed.
    fn file(&mut self, s: Slot) {
        if self.grouped(s) {
            self.enroom(s);
            return;
        }
        let Some(h) = self.held(s) else {
            return;
        };
        let (k, class, idle) = (self.node_key(s.0), self.class(s), self.idle_bytes(s, h));
        let w = self.within(s);
        let e = &mut self.evict;
        e.filed[w][class][h.i()].insert(k);
        e.idle[class] = e.idle[class].plus(idle);
    }

    /// Where `s` stands in the room ([`RoomIndex`]), if it is in it.
    fn room_entry(&self, s: Slot) -> Option<RoomEntry> {
        let f = self.flags[s.i()];
        let held = LIVE | GROUPED | GPU;
        if f & held != held || f & (TRANSIT | DRAWN | SWAP | FIRM) != 0 || self.is_floor(s) {
            return None;
        }
        let o = self.order[s.i()];
        let newest = o.last_needed == CUR || Some(o.last_needed) == self.evict.cur.at;
        let class = self.class(s);
        let weight = self.valuation.recency(class, level_index(o.level()));
        Some((
            (usize::from(!newest), (class, weight)),
            (self.standing_key(s), s),
            self.gpu[s.i()].bytes,
            usize::from(self.cold[s.i()].want),
        ))
    }

    /// Takes `s` out of the room, before what places it there changes.
    fn unroom(&mut self, s: Slot) {
        let Some(((g, part), k, bytes, want)) = self.room_entry(s) else {
            return;
        };
        let room = &mut self.evict.room;
        let set = room.parts[g].get_mut(&part);
        let was = set.is_some_and(|set| set.remove(&k));
        debug_assert!(
            was,
            "{:?}: a copy the room holds is in its part",
            self.id[s.i()]
        );
        if room.parts[g].get(&part).is_some_and(BTreeSet::is_empty) {
            room.parts[g].remove(&part);
        }
        let at = &mut room.bytes[part.0][want];
        *at = at.minus(bytes);
        room.len -= 1;
    }

    /// Puts `s` in the room, once what places it there changed.
    fn enroom(&mut self, s: Slot) {
        let Some(((g, part), k, bytes, want)) = self.room_entry(s) else {
            return;
        };
        let room = &mut self.evict.room;
        let fresh = room.parts[g].entry(part).or_default().insert(k);
        debug_assert!(fresh, "{:?}: put in the room twice", self.id[s.i()]);
        let at = &mut room.bytes[part.0][want];
        *at = at.plus(bytes);
        room.len += 1;
    }

    /// What the step wants of `s`, as the room counts its bytes: 0 for
    /// nothing, else one past its urgency.
    pub fn set_want(&mut self, s: Slot, want: usize) {
        debug_assert!(want < ROOM_WANTS, "a want of the room's buckets");
        let want = u8::try_from(want).unwrap_or(0);
        if self.cold[s.i()].want == want {
            return;
        }
        self.unroom(s);
        self.cold[s.i()].want = want;
        self.enroom(s);
    }

    /// By want, the GPU bytes of `class` the room holds.
    pub fn room_bytes(&self, class: Class) -> &[Bytes; ROOM_WANTS] {
        &self.evict.room.bytes[class]
    }

    /// How many copies the room holds.
    pub fn room_len(&self) -> usize {
        self.evict.room.len
    }

    /// Test only: skews the room's count of `class`'s GPU bytes by `by`,
    /// to see the step's recount (`Budget::room_drift`) catch a drift.
    #[cfg(test)]
    pub(crate) fn skew_room_bytes(&mut self, class: Class, by: Bytes) {
        let b = &mut self.evict.room.bytes[class][0];
        *b = b.plus(by);
    }

    /// The time the members of group `g` were last needed at.
    fn group_time(&self, g: usize) -> Option<Micros> {
        match g {
            0 => self.evict.cur.at,
            _ => self.evict.prev.at,
        }
    }

    /// Whether a walk of `part` of group `g` could find two values tied
    /// by the clamp: its recency term at the group's time and the largest
    /// credit reaching [`VALUE_MASK`].
    fn may_clamp(&self, g: usize, weight: u32) -> bool {
        let t = self.group_time(g).unwrap_or(Micros::ZERO);
        let top = super::value::Valuation::recency_at(t, weight) + self.valuation.credit_bound();
        top >= u128::from(VALUE_MASK)
    }

    /// The room's copies of a class `class` takes, sorted by eviction key.
    fn room_sorted(&self, class: impl Fn(Class) -> bool) -> Vec<(EvictKey, Slot)> {
        let mut v: Vec<(EvictKey, Slot)> = self
            .evict
            .room
            .parts
            .iter()
            .flat_map(|parts| parts.iter())
            .filter(|((c, _), _)| class(*c))
            .flat_map(|(_, set)| set.iter().map(|&(_, s)| (self.evict_key(s), s)))
            .collect();
        v.sort_unstable();
        v
    }

    /// The next copy of the room in eviction order, of a class `class`
    /// takes, after those `walk` visited; returns it with its eviction
    /// key, and the parts it looked at. What left the room since the walk
    /// began is not found; what entered it after its part was passed is
    /// not either.
    pub fn next_room(
        &self,
        walk: &mut RoomWalk,
        class: impl Fn(Class) -> bool + Copy,
    ) -> (Option<(EvictKey, Slot)>, usize) {
        if matches!(walk, RoomWalk::Unstarted) {
            let parts: Vec<(Part, Option<(EvictKey, Slot)>)> = (0..2)
                .flat_map(|g| {
                    self.evict.room.parts[g]
                        .keys()
                        .filter(|(c, _)| class(*c))
                        .map(move |&p| ((g, p), None))
                })
                .collect();
            *walk = if parts.iter().any(|&((g, (_, w)), _)| self.may_clamp(g, w)) {
                let v = self.room_sorted(class);
                let n = v.len();
                let (found, looked) = self.next_room(&mut RoomWalk::Sorted(v.clone(), 0), class);
                let at = found.map_or(n, |f| v.partition_point(|x| *x <= f));
                *walk = RoomWalk::Sorted(v, at);
                return (found, n + looked);
            } else {
                RoomWalk::Merged(parts)
            };
        }
        match walk {
            RoomWalk::Unstarted => (None, 0),
            RoomWalk::Sorted(v, at) => {
                // What left the room since the sort is passed over.
                let mut looked = 0;
                while let Some(&(k, s)) = v.get(*at) {
                    *at += 1;
                    looked += 1;
                    if self.room_entry(s).is_some() {
                        return (Some((k, s)), looked);
                    }
                }
                (None, looked)
            }
            RoomWalk::Merged(parts) => {
                let mut best: Option<(usize, Standing, Standing)> = None;
                for (i, ((g, part), after)) in parts.iter().enumerate() {
                    let Some(set) = self.evict.room.parts[*g].get(part) else {
                        continue;
                    };
                    let head = match after {
                        Some(a) => set
                            .range((std::ops::Bound::Excluded(a), std::ops::Bound::Unbounded))
                            .next(),
                        None => set.first(),
                    };
                    let Some(&(sk, s)) = head else {
                        continue;
                    };
                    let k = (self.evict_key(s), s);
                    if best.as_ref().is_none_or(|b| k < b.2) {
                        best = Some((i, (sk, s), k));
                    }
                }
                let looked = parts.len();
                match best {
                    Some((i, standing, k)) => {
                        parts[i].1 = Some(standing);
                        (Some(k), looked)
                    }
                    None => (None, looked),
                }
            }
        }
    }

    /// The idle bytes of `class`: on the GPU, filed, outside the floor.
    pub fn idle(&self, class: Class) -> Bytes {
        self.evict.idle[class]
    }

    /// The first filed resource after `after` in the eviction order, of a
    /// class `class` takes, holding one of `held`, among those of `scope`:
    /// a walk of those out of the camera's reach costs nothing for what is
    /// kept within it.
    pub fn next_filed(
        &self,
        after: Option<&(EvictKey, Slot)>,
        class: impl Fn(Class) -> bool,
        held: &[Held],
        scope: Scope,
    ) -> Option<(EvictKey, Slot)> {
        let halves = match scope {
            Scope::Unreached => &self.evict.filed[..1],
            Scope::Every => &self.evict.filed[..],
        };
        let mut best: Option<(EvictKey, Slot)> = None;
        for sets in halves {
            for c in Class::ALL.into_iter().filter(|c| class(*c)) {
                for h in held {
                    let set = &sets[c][h.i()];
                    let n = match after {
                        Some(a) => set
                            .range((std::ops::Bound::Excluded(a), std::ops::Bound::Unbounded))
                            .next(),
                        None => set.first(),
                    }
                    .copied();
                    if let Some(n) = n.filter(|n| best.as_ref().is_none_or(|b| n < b)) {
                        best = Some(n);
                    }
                }
            }
        }
        best
    }

    fn node_key(&self, n: u32) -> (EvictKey, Slot) {
        let s = Slot(n);
        (self.evict_key(s), s)
    }

    /// The eviction index is exactly the filed slots holding a copy outside
    /// transit, each in its class's and holdings' ordered set by its key, the idle
    /// bytes their sum, and every grouped slot listed in the group of its
    /// time: checked by `audit` in debug builds against a recomputation.
    pub fn evict_index_consistent(&self) -> bool {
        let mut listed: Vec<Slot> = self.grouped_slots().collect();
        listed.sort_unstable();
        listed.dedup();
        // The newest group's members are counted, and listed.
        let members = self.iter().filter(|&s| self.is_cur(s)).count();
        if members != self.evict.cur_len
            || self
                .iter()
                .any(|s| self.is_cur(s) && !self.evict.cur.slots.contains(&s))
        {
            return false;
        }
        let mut idle = PerClass::splat(Bytes::ZERO);
        let mut want: Filed<Vec<(EvictKey, Slot)>> = Default::default();
        for s in self.iter() {
            let class = self.class(s);
            if self.grouped(s) {
                if listed.binary_search(&s).is_err() {
                    return false;
                }
            } else if let Some(h) = self.held(s) {
                want[self.within(s)][class][h.i()].push(self.node_key(s.0));
                idle[class] = idle[class].plus(self.idle_bytes(s, h));
            }
        }
        for (kept, found) in self.evict.filed.iter().zip(&mut want) {
            for c in Class::ALL {
                for h in Held::ALL {
                    found[c][h.i()].sort_unstable();
                    if !kept[c][h.i()].iter().eq(found[c][h.i()].iter()) {
                        return false;
                    }
                }
            }
        }
        idle == self.evict.idle
    }

    /// The room is exactly what a scan of the slots places in it, each
    /// part ordered by standing key, and its bytes their sum by class and
    /// want: checked by `audit` in debug builds.
    pub fn room_consistent(&self) -> bool {
        let mut parts: [RoomParts; 2] = Default::default();
        let mut bytes = PerClass::splat([Bytes::ZERO; ROOM_WANTS]);
        let mut len = 0;
        for s in self.iter() {
            if let Some(((g, part), k, b, want)) = self.room_entry(s) {
                parts[g].entry(part).or_default().insert(k);
                bytes[part.0][want] = bytes[part.0][want].plus(b);
                len += 1;
            }
        }
        let room = &self.evict.room;
        room.parts == parts && room.bytes == bytes && room.len == len
    }

    /// The protected bytes, the GPU copies by epoch and the copies by
    /// level are those a scan finds: checked by `audit` in debug builds.
    pub fn sums_consistent(&self) -> bool {
        let mut protected = PerClass::splat(Bytes::ZERO);
        let mut firm = PerClass::splat(Bytes::ZERO);
        let mut gate = PerClass::splat(Bytes::ZERO);
        let mut ahead = PerClass::splat(Bytes::ZERO);
        let mut ahead_tiles = PerClass::splat(0u32);
        let mut held_ahead: PerClass<[Vec<AheadKey>; 2]> = PerClass::default();
        let mut held_reach: PerClass<Vec<ReachKey>> = PerClass::default();
        let mut reach_room = PerClass::splat(Bytes::ZERO);
        let mut kept = PerClass::splat(Bytes::ZERO);
        let mut spares: [Vec<EvictKey>; 5] = Default::default();
        let mut epochs: BTreeMap<(Class, Option<LayerId>, u64), u32> = BTreeMap::new();
        let mut gpu_tiles = PerClass::splat([0u32; LEVELS]);
        let mut layer_tiles = [0u32; LAYERS];
        let mut layer_bytes = [Bytes::ZERO; LAYERS];
        let mut cpu = PerClass::splat([Bytes::ZERO; LEVELS]);
        let mut cpu_tiles = PerClass::splat([0u32; LEVELS]);
        for s in self.iter() {
            let c = self.class(s);
            let at = level_index(self.level(s));
            protected[c] = protected[c].plus(self.protection_bytes(s));
            firm[c] = firm[c].plus(self.firm_bytes(s));
            gate[c] = gate[c].plus(self.gate_bytes(s));
            if let Some(b) = self.ahead_of(s) {
                ahead[c] = ahead[c].plus(b);
                ahead_tiles[c] += 1;
            }
            kept[c] = kept[c].plus(self.kept_bytes(s));
            // The reach is a GPU copy's.
            if self.has(s, REACH) && !self.has(s, GPU) {
                return false;
            }
            let places = self.places(s);
            if let Some((kind, k)) = places.held {
                held_ahead[c][kind as usize].push(k);
            }
            if let Some(k) = places.reach {
                held_reach[c].push(k);
            }
            reach_room[c] = reach_room[c].plus(places.reach_room);
            if let Some((kind, k)) = places.spare {
                spares[kind as usize].push(k);
            }
            if let Some(g) = self.gpu(s) {
                *epochs.entry(self.epoch_key(s, g.epoch)).or_insert(0) += 1;
                gpu_tiles[c][at] += 1;
                if let Some(x) = self.id(s).layer() {
                    let i = layer_index(x);
                    layer_tiles[i] += 1;
                    layer_bytes[i] = layer_bytes[i].plus(g.bytes);
                }
            }
            if let Some(k) = self.cpu(s) {
                cpu[c][at] = cpu[c][at].plus(k.cost.transfer);
                cpu_tiles[c][at] += 1;
            }
        }
        for c in Class::ALL {
            for (kept, found) in self.held_ahead[c].iter().zip(&mut held_ahead[c]) {
                found.sort_unstable();
                if !kept.iter().eq(found.iter()) {
                    return false;
                }
            }
            held_reach[c].sort_unstable();
            if !self.held_reach[c].iter().eq(held_reach[c].iter()) {
                return false;
            }
        }
        for (kept, found) in self.spares.iter().zip(&mut spares) {
            found.sort_unstable();
            if !kept.iter().eq(found.iter()) {
                return false;
            }
        }
        if firm != self.firm
            || gate != self.gate
            || ahead != self.ahead
            || reach_room != self.reach_room
            || ahead_tiles != self.ahead_tiles
            || kept != self.kept
            || gpu_tiles != self.gpu_tiles_by_level
            || layer_tiles != self.gpu_layer_tiles
            || layer_bytes != self.gpu_layer_bytes
            || cpu != self.cpu_by_level
            || cpu_tiles != self.cpu_tiles_by_level
        {
            return false;
        }
        let transits = self.iter().filter(|&s| self.has_transit(s)).map(|s| s.0);
        let loads = self.iter().filter(|&s| self.loading(s)).map(|s| s.0);
        protected == self.protected
            && epochs == self.gpu_epochs
            && transits.eq(self.transit.keys().copied())
            && loads.eq(self.load.keys().copied())
    }

    pub fn cold(&self, s: Slot) -> &Cold {
        &self.cold[s.i()]
    }

    pub fn cold_mut(&mut self, s: Slot) -> &mut Cold {
        &mut self.cold[s.i()]
    }

    pub fn urgency(&self, s: Slot) -> Option<Urgency> {
        self.ranks.get(&s.0).map(|r| r.0)
    }

    pub fn priority(&self, s: Slot) -> Option<Rank> {
        self.ranks.get(&s.0).map(|r| r.1)
    }

    /// This step's urgency and priority.
    pub fn set_rank(&mut self, s: Slot, urgency: Option<Urgency>, priority: Option<Rank>) {
        match (urgency, priority) {
            (Some(u), Some(p)) => {
                self.ranks.insert(s.0, (u, p));
            }
            _ => {
                self.ranks.remove(&s.0);
            }
        }
    }

    fn has(&self, s: Slot, bit: u16) -> bool {
        self.flags[s.i()] & bit != 0
    }

    fn set(&mut self, s: Slot, bit: u16, on: bool) {
        let f = &mut self.flags[s.i()];
        *f = if on { *f | bit } else { *f & !bit };
        if bit & (LOADING | TRANSIT) != 0 && *f & ACTIVE != 0 {
            self.place_active(s);
        }
    }

    /// Lists `s` as active (marked `Active`), in the run its load and
    /// transit put it in; a slot listed already stays where it is.
    pub fn list_active(&mut self, s: Slot) {
        if self.has(s, ACTIVE) {
            return;
        }
        self.mark(s, Mark::Active, true);
        self.cold[s.i()].active_at = sat_u32(self.active.len());
        self.active.push(s);
        self.place_active(s);
    }

    /// Moves the active slot `s` into the run its load and transit say.
    fn place_active(&mut self, s: Slot) {
        let busy = self.has(s, LOADING) || self.has(s, TRANSIT);
        let at = self.cold[s.i()].active_at as usize;
        if busy && at >= self.active_busy {
            self.swap_active(at, self.active_busy);
            self.active_busy += 1;
        } else if !busy && at < self.active_busy {
            self.active_busy -= 1;
            self.swap_active(at, self.active_busy);
        }
    }

    fn swap_active(&mut self, i: usize, j: usize) {
        self.active.swap(i, j);
        self.cold[self.active[i].i()].active_at = sat_u32(i);
        self.cold[self.active[j].i()].active_at = sat_u32(j);
    }

    /// The slots marked `Active`, in no order a decision may read.
    pub fn active(&self) -> &[Slot] {
        &self.active
    }

    /// Drops from the active slots those neither loading nor in transit,
    /// their marks taken off, into `out`; a list emptied gives its room
    /// back, and one a burst left larger than twice its use, the excess.
    pub fn drop_idle_active(&mut self, out: &mut Vec<Slot>) {
        out.clear();
        out.extend_from_slice(&self.active[self.active_busy..]);
        self.active.truncate(self.active_busy);
        for &s in out.iter() {
            self.mark(s, Mark::Active, false);
        }
        if out.is_empty() {
            return;
        }
        if self.active.is_empty() {
            self.active = Vec::new();
        } else {
            let n = self.active.len();
            super::sorted::trim(&mut self.active, n);
        }
    }

    /// Whether every active slot is marked, knows its place, and sits in
    /// the run its load and transit say.
    pub fn active_consistent(&self) -> bool {
        self.active.iter().enumerate().all(|(i, &s)| {
            self.has(s, ACTIVE)
                && self.cold[s.i()].active_at as usize == i
                && (i < self.active_busy) == (self.has(s, LOADING) || self.has(s, TRANSIT))
        }) && self.active_busy <= self.active.len()
    }

    /// Whether `s` carries `m`.
    pub fn marked(&self, s: Slot, m: Mark) -> bool {
        self.has(s, m.bit())
    }

    /// Puts `m` on `s`, or takes it off; the protected bytes, the tallies
    /// and the orders follow. The reach is a GPU copy's
    /// ([`Mark::Reach`]): put on nothing else, and it moves a filed copy
    /// to the index's other half.
    pub fn mark(&mut self, s: Slot, m: Mark, on: bool) {
        let on = on && (m != Mark::Reach || self.has(s, GPU));
        if self.has(s, m.bit()) == on {
            return;
        }
        // The firm mark is the room's alone: nothing else reads it.
        if m == Mark::Firm {
            self.unroom(s);
            self.set(s, FIRM, on);
            self.enroom(s);
            return;
        }
        let before = self.protection_bytes(s);
        let tally = self.tally(s);
        let room = matches!(m, Mark::Drawn | Mark::Swap);
        if m == Mark::Reach {
            self.unfile(s);
        } else if room {
            self.unroom(s);
        }
        self.set(s, m.bit(), on);
        if m == Mark::Wanted && !on {
            // Nothing wants it: a cached copy, which the gate is asked
            // again for if the need comes back to it.
            self.cold[s.i()].has &= !ADMITTED;
        }
        if m == Mark::Reach {
            self.file(s);
        } else if room {
            self.enroom(s);
        }
        self.reprotect(s, before);
        self.retally(s, tally);
    }

    /// The decoded bytes `s` holds that the decoded tier does not release
    /// to make room for a preload's copy: a copy on its way to the GPU, and
    /// a wanted copy the GPU has none of — the present need's before its
    /// delivery, a preload's waiting for room. A copy of what the GPU holds
    /// is a double, one nothing wants is a cache: both give way.
    fn firm_bytes(&self, s: Slot) -> Bytes {
        let f = self.flags[s.i()];
        if f & CPU != 0 && (f & TRANSIT != 0 || (f & GPU == 0 && f & WANTED != 0)) {
            self.cpu_bytes(s)
        } else {
            Bytes::ZERO
        }
    }

    /// Recounts `s` in the firm decoded bytes after a change of what it
    /// holds or of whether it is wanted; `before` is its count before.
    fn refirm(&mut self, s: Slot, before: Bytes) {
        let (c, after) = (self.class(s), self.firm_bytes(s));
        self.firm[c] = self.firm[c].minus(before).plus(after);
    }

    /// The decoded bytes `s` holds that the decoded tier will not release
    /// (#484): a copy in transit, and a present copy the gate admitted
    /// waiting for its upload ([`Spare::Present`]). A preload's waiting
    /// copy and a claim the gate has not admitted give way to the target.
    fn gate_bytes(&self, s: Slot) -> Bytes {
        let f = self.flags[s.i()];
        let held = f & TRANSIT != 0
            || (f & GPU == 0
                && f & WANTED != 0
                && self.admitted(s)
                && self.wanted_ahead_as(s) != Some(Ahead::Preload));
        if f & CPU != 0 && held {
            self.cpu_bytes(s)
        } else {
            Bytes::ZERO
        }
    }

    /// Recounts `s` in the held decoded bytes after a change; `before` is
    /// its count before.
    fn regate(&mut self, s: Slot, before: Bytes) {
        let (c, after) = (self.class(s), self.gate_bytes(s));
        self.gate[c] = self.gate[c].minus(before).plus(after);
    }

    /// By class, the decoded bytes the tier will not release
    /// (`gate_bytes`), summed: what the present decoded gate counts beside
    /// the loads it admitted in flight.
    pub fn held_decoded(&self) -> PerClass<Bytes> {
        self.gate
    }

    /// Whether the present decoded gate admitted the copy `s` brings or
    /// holds ([`ADMITTED`]).
    pub fn admitted(&self, s: Slot) -> bool {
        self.cold[s.i()].has & ADMITTED != 0
    }

    /// Admits the copy `s` brings or holds through the present decoded
    /// gate, or withdraws its admission; the tallies and orders follow.
    pub fn admit(&mut self, s: Slot, on: bool) {
        if self.admitted(s) == on {
            return;
        }
        let tally = self.tally(s);
        let h = &mut self.cold[s.i()].has;
        *h = if on { *h | ADMITTED } else { *h & !ADMITTED };
        self.retally(s, tally);
    }

    /// Records the decoded bytes the gate counted the load in flight for
    /// `s` at, admitting it ([`Arena::admit`]): what its copy is held at
    /// once it lands, and what it counts for while it flies.
    pub fn admit_load(&mut self, s: Slot, counted: Bytes) {
        if let Some(l) = self.load.get_mut(&s.0) {
            l.counted = counted;
        }
        self.admit(s, true);
    }

    /// The decoded bytes the gate counted the load in flight for `s` at,
    /// if it admitted one.
    pub fn counted(&self, s: Slot) -> Option<Bytes> {
        self.load
            .get(&s.0)
            .map(|l| l.counted)
            .filter(|_| self.admitted(s) && self.loading(s))
    }

    /// The decoded copies the gate has not admitted that the present need
    /// waits to upload ([`Spare::Claim`]): whether there is any.
    pub fn any_claim(&self) -> bool {
        !self.spares[Spare::Claim as usize].is_empty()
    }

    /// Whether `s` holds such a copy.
    pub fn is_claim(&self, s: Slot) -> bool {
        matches!(self.places(s).spare, Some((Spare::Claim, _)))
    }

    /// By class, the decoded bytes that give way to nothing a preload
    /// brings (`firm_bytes`), summed: what a preload's copy must fit
    /// beside in the decoded tier, and what is on its way to the GPU or
    /// waits for its place there.
    pub fn firm_decoded(&self) -> PerClass<Bytes> {
        self.firm
    }

    /// The bytes of `s`'s GPU copy if it is held ahead of the view: on the
    /// GPU, wanted and not protected — a preload delivered. What a past
    /// view left there and nothing wants is not: it is what gives its
    /// place, not what is kept.
    fn ahead_of(&self, s: Slot) -> Option<Bytes> {
        let f = self.flags[s.i()];
        (f & GPU != 0 && f & WANTED != 0 && self.protection_bytes(s) == Bytes::ZERO)
            .then(|| self.gpu[s.i()].bytes)
    }

    /// By class, the bytes and the count of the GPU copies held ahead of
    /// the view (`ahead_of`): what a tile kept ahead costs here, measured
    /// on those that are.
    pub fn ahead(&self) -> (PerClass<Bytes>, PerClass<u32>) {
        (self.ahead, self.ahead_tiles)
    }

    /// What `s` is wanted ahead of the view as, by the reason its place
    /// records: `None` for the present view's own (what it draws, waits on
    /// or wears, the floor) and for what was never wanted.
    fn wanted_ahead_as(&self, s: Slot) -> Option<Ahead> {
        use super::score::WantReason;
        match WantReason::of_code(self.order[s.i()].why)? {
            WantReason::Present | WantReason::Floor => None,
            WantReason::Ancestor if matches!(self.id[s.i()], ResourceId::Mesh(_)) => {
                Some(Ahead::Chain)
            }
            _ => Some(Ahead::Preload),
        }
    }

    /// Where `s` is in the orders kept of what the view wants
    /// (`held_ahead`, `held_reach`, `spares`). Among the GPU copies wanted
    /// ahead: held ahead (`ahead_of`), for a reason that is not the
    /// present view's — out of the camera's reach by its probability of
    /// use, within it ([`Mark::Reach`]) by its level.
    /// Among the decoded copies: outside transit, of what the view is
    /// shown or wants.
    fn places(&self, s: Slot) -> Places {
        let f = self.flags[s.i()];
        let o = self.order[s.i()];
        let ahead = self.wanted_ahead_as(s);
        let wanted_ahead = self.ahead_of(s).and(ahead);
        let within = f & REACH != 0;
        let held = wanted_ahead
            .filter(|_| !within)
            .map(|kind| (kind, (o.prob, Reverse(o.level()), self.id[s.i()])));
        let reach = wanted_ahead
            .filter(|_| within)
            .map(|_| (Reverse(o.level()), self.id[s.i()]));
        // Work ahead takes a copy of the reach only when likelier than its
        // listing by the margin (`claim`): never one listed as certain.
        let reach_room = match reach {
            Some(_) if u32::from(o.prob) < super::value::CERTAIN => self.gpu[s.i()].bytes,
            _ => Bytes::ZERO,
        };
        // A decoded copy newer than the GPU's is no double of it: it is
        // the picture of the new epoch on its way there (a change of
        // imagery), and the only one.
        let doubled = f & GPU != 0 && !self.refreshes_gpu(s);
        let spare = if f & CPU == 0 || f & TRANSIT != 0 {
            None
        } else if doubled && f & (DRAWN | SWAP) != 0 {
            Some(Spare::Shown)
        } else if f & WANTED == 0 {
            None
        } else if doubled {
            Some(Spare::Double)
        } else if f & GPU != 0 && f & (DRAWN | SWAP) != 0 {
            Some(Spare::Present)
        } else if ahead == Some(Ahead::Preload) {
            Some(Spare::Preload)
        } else if self.admitted(s) {
            Some(Spare::Present)
        } else {
            Some(Spare::Claim)
        };
        Places {
            held,
            reach,
            reach_room,
            spare: spare.map(|kind| (kind, self.standing_key(s))),
        }
    }

    /// `s` changed: its places were `before`.
    fn replace(&mut self, s: Slot, before: Places) {
        let after = self.places(s);
        if after.held != before.held {
            let c = self.class(s);
            if let Some((kind, k)) = before.held {
                self.held_ahead[c][kind as usize].remove(&k);
                self.held_upkeep += 1;
            }
            if let Some((kind, k)) = after.held {
                self.held_ahead[c][kind as usize].insert(k);
                self.held_upkeep += 1;
            }
        }
        if after.reach != before.reach {
            let c = self.class(s);
            if let Some(k) = before.reach {
                self.held_reach[c].remove(&k);
                self.held_upkeep += 1;
            }
            if let Some(k) = after.reach {
                self.held_reach[c].insert(k);
                self.held_upkeep += 1;
            }
        }
        if after.reach_room != before.reach_room {
            let c = self.class(s);
            self.reach_room[c] = self.reach_room[c]
                .minus(before.reach_room)
                .plus(after.reach_room);
        }
        if after.spare != before.spare {
            if let Some((kind, k)) = before.spare {
                self.spares[kind as usize].remove(&k);
                self.held_upkeep += 1;
            }
            if let Some((kind, k)) = after.spare {
                self.spares[kind as usize].insert(k);
                self.held_upkeep += 1;
            }
        }
    }

    /// The decoded copy of kind `kind` that comes after `after` — the
    /// first, after none — in eviction order: the order the decoded tier
    /// releases its kind in.
    pub fn next_spare(&self, kind: Spare, after: Option<&EvictKey>) -> Option<EvictKey> {
        use std::ops::Bound::{Excluded, Unbounded};
        let set = &self.spares[kind as usize];
        match after {
            Some(a) => set.range((Excluded(a), Unbounded)).next(),
            None => set.first(),
        }
        .copied()
    }

    /// The grouped slots the last step did not need — the older group's;
    /// every grouped slot once a time went back — unordered, a slot
    /// possibly more than once: as many as the need left behind, not as
    /// many as it holds.
    pub fn left_slots(&self) -> impl Iterator<Item = Slot> + '_ {
        let e = &self.evict;
        let newest = e
            .explicit
            .then(|| e.cur.slots.iter().copied())
            .into_iter()
            .flatten()
            .filter(move |&s| {
                self.has(s, LIVE)
                    && self.grouped(s)
                    && Some(self.order[s.i()].last_needed) == e.cur.at
            });
        let older = e.prev.slots.iter().copied().filter(move |&s| {
            self.has(s, LIVE) && self.grouped(s) && Some(self.order[s.i()].last_needed) == e.prev.at
        });
        newest.chain(older)
    }

    /// The GPU copy of kind `kind` wanted ahead of the view that comes
    /// after `after` — the first, after none — among those of the classes
    /// `class` takes, the least likely used first: its probability of use
    /// ([`super::value::CERTAIN`] units), then the finer, then its
    /// resource. Kept in that order as copies, marks and places change.
    pub fn next_ahead(
        &self,
        kind: Ahead,
        after: Option<&AheadKey>,
        class: impl Fn(Class) -> bool,
    ) -> Option<AheadKey> {
        use std::ops::Bound::{Excluded, Unbounded};
        Class::ALL
            .into_iter()
            .filter(|c| class(*c))
            .filter_map(|c| {
                let set = &self.held_ahead[c][kind as usize];
                match after {
                    Some(a) => set.range((Excluded(a), Unbounded)).next(),
                    None => set.first(),
                }
            })
            .min()
            .copied()
    }

    /// The GPU copy wanted ahead of the view within the camera's reach
    /// that comes after `after` — the first, after none — among those of
    /// `class`, the finer first, then its resource.
    pub fn next_in_reach(&self, class: Class, after: Option<&ReachKey>) -> Option<ReachKey> {
        use std::ops::Bound::{Excluded, Unbounded};
        let set = &self.held_reach[class];
        match after {
            Some(a) => set.range((Excluded(a), Unbounded)).next(),
            None => set.first(),
        }
        .copied()
    }

    /// By class, the GPU bytes of the copies within the camera's reach that
    /// work ahead may ever take: in the reach's order
    /// ([`Arena::next_in_reach`]), listed at less than certain use.
    pub fn reach_room(&self, class: Class) -> Bytes {
        self.reach_room[class]
    }

    /// The GPU bytes `s` holds that the camera's reach alone keeps: within
    /// it ([`Mark::Reach`]), wanted by nothing, protected by nothing and
    /// not of the floor.
    fn kept_bytes(&self, s: Slot) -> Bytes {
        let f = self.flags[s.i()];
        if f & GPU != 0
            && f & REACH != 0
            && f & WANTED == 0
            && !self.is_floor(s)
            && self.protection_bytes(s) == Bytes::ZERO
        {
            self.gpu[s.i()].bytes
        } else {
            Bytes::ZERO
        }
    }

    /// By class, the GPU bytes the camera's reach alone keeps
    /// (`kept_bytes`), summed: the room they hold is not the reachable
    /// floor's to ask for again.
    pub fn kept_in_reach(&self) -> PerClass<Bytes> {
        self.kept
    }

    /// What `s` adds to the tallies kept beside the protected bytes, read
    /// before a change of what it holds or of its marks.
    fn tally(&self, s: Slot) -> Tally {
        Tally {
            firm: self.firm_bytes(s),
            gate: self.gate_bytes(s),
            ahead: self.ahead_of(s),
            kept: self.kept_bytes(s),
            places: self.places(s),
        }
    }

    /// Recounts `s` in those tallies after the change; `before` is what it
    /// added before.
    fn retally(&mut self, s: Slot, before: Tally) {
        self.refirm(s, before.firm);
        self.regate(s, before.gate);
        let after = self.ahead_of(s);
        if after != before.ahead {
            let c = self.class(s);
            if let Some(b) = before.ahead {
                self.ahead[c] = self.ahead[c].minus(b);
                self.ahead_tiles[c] = self.ahead_tiles[c].saturating_sub(1);
            }
            if let Some(b) = after {
                self.ahead[c] = self.ahead[c].plus(b);
                self.ahead_tiles[c] += 1;
            }
        }
        let kept = self.kept_bytes(s);
        if kept != before.kept {
            let c = self.class(s);
            self.kept[c] = self.kept[c].minus(before.kept).plus(kept);
        }
        self.replace(s, before.places);
    }

    /// The bytes `s` adds to its class's protected bytes: its GPU and
    /// in-transit bytes when it is protected — a member of the drawn, swap,
    /// active or floor sets, and drawn, in a swap, in transit, or of the
    /// floor with a copy on or bound for the GPU (`Budget::protection_of`).
    fn protection_bytes(&self, s: Slot) -> Bytes {
        let f = self.flags[s.i()];
        if f & (DRAWN | SWAP | ACTIVE | FLOOR_SET) == 0 {
            return Bytes::ZERO;
        }
        let floor = self.is_floor(s) && f & (GPU | TRANSIT) != 0;
        if !floor && f & (DRAWN | SWAP | TRANSIT) == 0 {
            return Bytes::ZERO;
        }
        let gpu = if f & GPU != 0 {
            self.gpu[s.i()].bytes
        } else {
            Bytes::ZERO
        };
        let transit = if f & TRANSIT != 0 {
            self.transit.get(&s.0).map_or(Bytes::ZERO, Transit::held)
        } else {
            Bytes::ZERO
        };
        gpu.plus(transit)
    }

    /// `s` changed: its protected bytes were `before`.
    fn reprotect(&mut self, s: Slot, before: Bytes) {
        let after = self.protection_bytes(s);
        if after != before {
            let c = self.class(s);
            self.protected[c] = self.protected[c].minus(before).plus(after);
        }
    }

    /// By class, the bytes of the protected resources.
    pub fn protected(&self) -> PerClass<Bytes> {
        self.protected
    }

    /// Whether `s` is counted in its class's protected bytes.
    pub fn counted_protected(&self, s: Slot) -> bool {
        self.protection_bytes(s) != Bytes::ZERO
    }

    /// The blocks the copies in transit encode on the GPU, summed.
    pub fn encode_blocks_in_transit(&self) -> u64 {
        self.transit_blocks
    }

    /// The resources with a copy in transit, in order.
    pub fn transits(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.transit.keys().map(|n| self.id[Slot(*n).i()])
    }

    /// The slots with a copy in transit.
    pub fn transit_slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.transit.keys().map(|&i| Slot(i))
    }

    /// How many resources have a copy in transit.
    pub fn transits_len(&self) -> usize {
        self.transit.len()
    }

    /// The resources whose copies, load or tier changed since the step
    /// last took them, in order, with what changed (a resource may come
    /// twice).
    pub fn changes(&self) -> &[(ResourceId, u8)] {
        &self.changed
    }

    /// The tier of the resource of `s` changed outside its copies: a store
    /// missed it.
    pub fn note_tier(&mut self, s: Slot) {
        self.note(s, Change::TIER);
    }

    /// The work of the resource of `s` changed outside its load: its retry
    /// fell due early (`origin`).
    pub fn note_work(&mut self, s: Slot) {
        self.note(s, Change::LOAD);
    }

    /// Forgets the changes up to `n`.
    pub fn forget_changes(&mut self, n: usize) {
        self.changed.drain(..n.min(self.changed.len()));
    }

    /// The slots emptied since the last call, sorted, each once, as many
    /// as are still live and empty: the only ones a prune can free.
    pub fn take_emptied(&mut self, out: &mut Vec<Slot>) {
        out.clear();
        out.extend(
            self.emptied
                .drain(..)
                .filter(|&s| self.flags[s.i()] & LIVE != 0),
        );
        out.retain(|&s| self.is_empty(s));
        out.sort_unstable();
        out.dedup();
    }

    /// The GPU copies of a content key (class, and layer for drapes), by
    /// epoch, with how many hold it.
    pub fn gpu_epochs(&self) -> impl Iterator<Item = ((Class, Option<LayerId>, u64), u32)> + '_ {
        self.gpu_epochs.iter().map(|(k, n)| (*k, *n))
    }

    /// The content key the GPU copy of `s` is counted under.
    fn epoch_key(&self, s: Slot, epoch: u64) -> (Class, Option<LayerId>, u64) {
        (self.class(s), self.id(s).epoch_layer(), epoch)
    }

    /// A GPU copy of epoch `epoch` came (`+1`) or went (`-1`).
    fn count_epoch(&mut self, s: Slot, epoch: u64, came: bool) {
        let k = self.epoch_key(s, epoch);
        if came {
            *self.gpu_epochs.entry(k).or_insert(0) += 1;
        } else if let Some(n) = self.gpu_epochs.get_mut(&k) {
            *n -= 1;
            if *n == 0 {
                self.gpu_epochs.remove(&k);
            }
        }
    }

    /// `what` changed of `s`: noted, and kept for the prune if it now holds
    /// nothing.
    fn note(&mut self, s: Slot, what: u8) {
        self.changed.push((self.id[s.i()], what));
        if self.is_empty(s) {
            self.emptied.push(s);
        }
    }

    pub fn has_gpu(&self, s: Slot) -> bool {
        self.has(s, GPU)
    }

    pub fn has_cpu(&self, s: Slot) -> bool {
        self.has(s, CPU)
    }

    pub fn has_transit(&self, s: Slot) -> bool {
        self.has(s, TRANSIT)
    }

    pub fn loading(&self, s: Slot) -> bool {
        self.has(s, LOADING)
    }

    /// The slots with a load in flight, whatever its source.
    pub fn loading_slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.load.keys().map(|&i| Slot(i))
    }

    pub fn gpu(&self, s: Slot) -> Option<Gpu> {
        self.has_gpu(s).then(|| self.gpu[s.i()])
    }

    pub fn transit(&self, s: Slot) -> Option<Transit> {
        self.transit.get(&s.0).copied()
    }

    /// The decoded bytes `s`'s last copy landed at, if one landed.
    pub fn landed(&self, s: Slot) -> Option<Bytes> {
        Some(self.landed[s.i()]).filter(|b| *b != Bytes::ZERO)
    }

    pub fn cpu(&self, s: Slot) -> Option<CpuCopy> {
        self.has_cpu(s).then(|| {
            let c = self.cpu[s.i()];
            let mut cost = Cost::new(c.gpu, c.staging);
            if let Some(x) = self.extra(s) {
                cost.transfer = x.transfer;
                cost.transient = x.transient;
                cost.encode_blocks = x.encode_blocks;
                cost.compressed = x.compressed;
                cost.compress_blocks = x.compress_blocks;
            }
            CpuCopy {
                gen: c.gen,
                cost,
                epoch: c.epoch,
                delivered_before: self.has(s, DELIVERED),
            }
        })
    }

    /// Every kept extra is a live decoded copy's, and not an identity's.
    pub fn extras_consistent(&self) -> bool {
        self.cpu_extra.iter().flat_map(|m| m.iter()).all(|(n, x)| {
            let s = Slot(*n);
            s.i() < self.cpu.len()
                && self.has_cpu(s)
                && (x.transfer != self.cpu[s.i()].gpu
                    || x.transient != Bytes::ZERO
                    || x.encode_blocks != 0
                    || x.compressed != Bytes::ZERO
                    || x.compress_blocks != 0)
        })
    }

    /// The parts of `s`'s decoded copy's cost that are not an identity's.
    fn extra(&self, s: Slot) -> Option<&CostExtra> {
        self.cpu_extra.as_ref()?.get(&s.0)
    }

    /// The bytes `s`'s decoded copy holds: its texels as they crossed
    /// (`Cost::transfer`), RGBA8 for a texture the GPU will encode.
    pub fn cpu_bytes(&self, s: Slot) -> Bytes {
        self.extra(s).map_or(self.cpu[s.i()].gpu, |x| x.transfer)
    }

    pub fn load(&self, s: Slot) -> Load {
        if !self.loading(s) {
            return Load::Idle;
        }
        let Some(&l) = self.load.get(&s.0) else {
            return Load::Idle;
        };
        Load::Loading {
            gen: l.gen,
            source: if self.has(s, LOCAL) {
                Source::Local
            } else if l.derived {
                Source::Derived
            } else {
                Source::Network
            },
            started: l.started,
            epoch: l.epoch,
        }
    }

    pub fn set_load(&mut self, s: Slot, load: Load) {
        self.note(s, Change::LOAD);
        match load {
            Load::Idle => {
                self.load.remove(&s.0);
                self.set(s, LOADING, false);
                self.set(s, LOCAL, false);
                if self.is_empty(s) {
                    self.emptied.push(s);
                }
            }
            Load::Loading {
                gen,
                source,
                started,
                epoch,
            } => {
                self.load.insert(
                    s.0,
                    LoadPayload {
                        gen,
                        started,
                        epoch,
                        derived: source == Source::Derived,
                        counted: Bytes::ZERO,
                    },
                );
                self.set(s, LOADING, true);
                self.set(s, LOCAL, source == Source::Local);
            }
        }
    }

    /// The decoded copy, of generation `gen`, reached the GPU.
    pub fn mark_delivered(&mut self, s: Slot, gen: Generation) {
        if self.has_cpu(s) && self.cpu[s.i()].gen == gen {
            self.set(s, DELIVERED, true);
        }
    }

    /// Nothing held, nothing in flight.
    pub fn is_empty(&self, s: Slot) -> bool {
        self.flags[s.i()] & (CPU | TRANSIT | GPU | LOADING) == 0
    }

    pub fn put_cpu(&mut self, s: Slot, l: &mut Ledger, c: CpuCopy) {
        self.note(s, Change::CPU);
        let places = self.places(s);
        self.unfile(s);
        self.drop_cpu(s, l);
        // The decoded tier holds what crossed: the RGBA8 a GPU encode
        // reads, not the blocks it will hold.
        l.decoded = l.decoded.plus(c.cost.transfer);
        self.landed[s.i()] = c.cost.transfer;
        let (class, at) = (self.class(s), level_index(self.level(s)));
        self.cpu_by_level[class][at] = self.cpu_by_level[class][at].plus(c.cost.transfer);
        self.cpu_tiles_by_level[class][at] += 1;
        self.cpu[s.i()] = CpuPayload {
            gen: c.gen,
            gpu: c.cost.gpu,
            staging: c.cost.staging,
            epoch: c.epoch,
        };
        if !c.cost.is_identity() {
            let extra = CostExtra {
                transfer: c.cost.transfer,
                transient: c.cost.transient,
                encode_blocks: c.cost.encode_blocks,
                compressed: c.cost.compressed,
                compress_blocks: c.cost.compress_blocks,
            };
            self.cpu_extra
                .get_or_insert_with(SortedMap::default)
                .insert(s.0, extra);
        }
        self.set(s, CPU, true);
        self.set(s, DELIVERED, c.delivered_before);
        // `drop_cpu` took the copy it replaced off the firm and held bytes.
        self.refirm(s, Bytes::ZERO);
        self.regate(s, Bytes::ZERO);
        self.file(s);
        self.replace(s, places);
    }

    pub fn take_cpu(&mut self, s: Slot, l: &mut Ledger) -> Option<CpuCopy> {
        if !self.has_cpu(s) {
            return None;
        }
        let places = self.places(s);
        self.unfile(s);
        let c = self.drop_cpu(s, l);
        // The copy is gone: a new one passes the gate again.
        self.cold[s.i()].has &= !ADMITTED;
        self.file(s);
        self.replace(s, places);
        self.note(s, Change::CPU);
        c
    }

    fn drop_cpu(&mut self, s: Slot, l: &mut Ledger) -> Option<CpuCopy> {
        let c = self.cpu(s)?;
        let (class, firm, gate) = (self.class(s), self.firm_bytes(s), self.gate_bytes(s));
        self.firm[class] = self.firm[class].minus(firm);
        self.gate[class] = self.gate[class].minus(gate);
        if let Some(x) = &mut self.cpu_extra {
            x.remove(&s.0);
        }
        l.decoded = l.decoded.minus(c.cost.transfer);
        let (class, at) = (self.class(s), level_index(self.level(s)));
        self.cpu_by_level[class][at] = self.cpu_by_level[class][at].minus(c.cost.transfer);
        self.cpu_tiles_by_level[class][at] = self.cpu_tiles_by_level[class][at].saturating_sub(1);
        self.set(s, CPU, false);
        self.set(s, DELIVERED, false);
        Some(c)
    }

    pub fn put_transit(&mut self, s: Slot, l: &mut Ledger, t: Transit) {
        self.note(s, Change::LOAD);
        let before = self.protection_bytes(s);
        let tally = self.tally(s);
        self.unfile(s);
        self.drop_transit(s, l);
        let class = self.class(s);
        l.gpu[class] = l.gpu[class].plus(t.held());
        l.in_transit = l.in_transit.plus(t.cost.staging);
        self.transit_blocks = self.transit_blocks.saturating_add(t.cost.encode_blocks);
        self.transit.insert(s.0, t);
        self.set(s, TRANSIT, true);
        self.reprotect(s, before);
        self.retally(s, tally);
    }

    pub fn take_transit(&mut self, s: Slot, l: &mut Ledger) -> Option<Transit> {
        let before = self.protection_bytes(s);
        let tally = self.tally(s);
        let t = self.drop_transit(s, l)?;
        self.file(s);
        self.reprotect(s, before);
        self.retally(s, tally);
        self.note(s, Change::LOAD);
        Some(t)
    }

    fn drop_transit(&mut self, s: Slot, l: &mut Ledger) -> Option<Transit> {
        let t = self.transit(s)?;
        let class = self.class(s);
        l.gpu[class] = l.gpu[class].minus(t.held());
        l.in_transit = l.in_transit.minus(t.cost.staging);
        self.transit_blocks = self.transit_blocks.saturating_sub(t.cost.encode_blocks);
        self.set(s, TRANSIT, false);
        self.transit.remove(&s.0);
        Some(t)
    }

    pub fn put_gpu(&mut self, s: Slot, l: &mut Ledger, g: Gpu) {
        self.note(s, Change::GPU);
        let before = self.protection_bytes(s);
        let tally = self.tally(s);
        self.unfile(s);
        let class = self.class(s);
        let at = level_index(self.level(s));
        let layer = self.id(s).layer().map(layer_index);
        match self.gpu(s) {
            Some(old) => {
                l.gpu[class] = l.gpu[class].minus(old.bytes);
                self.gpu_by_level[class][at] = self.gpu_by_level[class][at].minus(old.bytes);
                if let Some(i) = layer {
                    self.gpu_layer_bytes[i] = self.gpu_layer_bytes[i].minus(old.bytes);
                }
                self.count_epoch(s, old.epoch, false);
            }
            None => {
                if let r @ ResourceId::Drape { .. } = self.id(s) {
                    self.gpu_drapes.insert(r);
                }
                if let Some(i) = layer {
                    self.gpu_layer_tiles[i] += 1;
                }
                self.gpu_tiles_by_level[class][at] += 1;
            }
        }
        l.gpu[class] = l.gpu[class].plus(g.bytes);
        self.gpu_by_level[class][at] = self.gpu_by_level[class][at].plus(g.bytes);
        if let Some(i) = layer {
            self.gpu_layer_bytes[i] = self.gpu_layer_bytes[i].plus(g.bytes);
        }
        self.gpu[s.i()] = g;
        self.set(s, GPU, true);
        // The GPU holds it: the admission is spent. Cleared here, at the
        // acknowledgement, and not when the upload begins: an upload
        // discarded leaves the copy admitted.
        self.cold[s.i()].has &= !ADMITTED;
        self.count_epoch(s, g.epoch, true);
        self.file(s);
        self.reprotect(s, before);
        self.retally(s, tally);
    }

    /// The bytes of the GPU copies, per class, by level.
    pub fn gpu_by_level(&self) -> &PerClass<[Bytes; LEVELS]> {
        &self.gpu_by_level
    }

    /// How many GPU copies, per class, by level.
    pub fn gpu_tiles_by_level(&self) -> &PerClass<[u32; LEVELS]> {
        &self.gpu_tiles_by_level
    }

    /// The drapes' GPU copies and their bytes, by layer.
    pub fn gpu_by_layer(&self) -> (&[u32; LAYERS], &[Bytes; LAYERS]) {
        (&self.gpu_layer_tiles, &self.gpu_layer_bytes)
    }

    /// The decoded copies' bytes and count, per class, by level.
    pub fn cpu_by_level(&self) -> (&PerClass<[Bytes; LEVELS]>, &PerClass<[u32; LEVELS]>) {
        (&self.cpu_by_level, &self.cpu_tiles_by_level)
    }

    pub fn take_gpu(&mut self, s: Slot, l: &mut Ledger) -> Option<Gpu> {
        let g = self.gpu(s)?;
        let before = self.protection_bytes(s);
        let tally = self.tally(s);
        self.unfile(s);
        let class = self.class(s);
        l.gpu[class] = l.gpu[class].minus(g.bytes);
        let at = level_index(self.level(s));
        self.gpu_by_level[class][at] = self.gpu_by_level[class][at].minus(g.bytes);
        self.gpu_tiles_by_level[class][at] = self.gpu_tiles_by_level[class][at].saturating_sub(1);
        self.set(s, GPU, false);
        // The reach is the copy's: it goes with it.
        self.set(s, REACH, false);
        self.count_epoch(s, g.epoch, false);
        if let r @ ResourceId::Drape { layer, .. } = self.id(s) {
            self.gpu_drapes.remove(&r);
            let i = layer_index(layer);
            self.gpu_layer_tiles[i] = self.gpu_layer_tiles[i].saturating_sub(1);
            self.gpu_layer_bytes[i] = self.gpu_layer_bytes[i].minus(g.bytes);
        }
        self.file(s);
        self.reprotect(s, before);
        self.retally(s, tally);
        self.note(s, Change::GPU);
        Some(g)
    }

    /// Whether the decoded copy of `s` is of a newer epoch than its GPU
    /// copy: not a double of what the GPU holds but what replaces it, after
    /// a change of imagery. Releasing it as a double — first, for costing
    /// nothing — left the old picture on the GPU and read the new one
    /// again at once, for as long as the tier was full (#484).
    pub fn refreshes_gpu(&self, s: Slot) -> bool {
        match (self.cpu(s), self.gpu(s)) {
            (Some(c), Some(g)) => g.epoch < c.epoch,
            _ => false,
        }
    }

    /// The decoded copy, if it is of the current epoch.
    pub fn fresh_cpu(&self, s: Slot, epoch: u64) -> Option<CpuCopy> {
        self.cpu(s).filter(|c| c.epoch == epoch)
    }

    /// Whether the GPU copy is of an older epoch.
    pub fn stale_gpu(&self, s: Slot, epoch: u64) -> bool {
        self.gpu(s).is_some_and(|g| g.epoch < epoch)
    }

    /// Failed and waiting for its retry.
    pub fn backing_off(&self, s: Slot, now: Micros) -> bool {
        self.cold(s).backing_off(now)
    }

    /// The drapes with a GPU copy in `range`, in resource order.
    pub fn gpu_drapes(
        &self,
        range: std::ops::RangeInclusive<ResourceId>,
    ) -> impl Iterator<Item = ResourceId> + '_ {
        self.gpu_drapes.range(range).copied()
    }

    /// The ordered index of GPU drapes is exactly the live drapes holding
    /// a GPU copy: checked by `audit` in debug builds.
    pub fn gpu_drapes_consistent(&self) -> bool {
        let mut n = 0usize;
        for s in self.iter() {
            if let r @ ResourceId::Drape { .. } = self.id(s) {
                if self.has_gpu(s) {
                    n += 1;
                    if !self.gpu_drapes.contains(&r) {
                        return false;
                    }
                }
            }
        }
        n == self.gpu_drapes.len()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::TileId;

    fn mesh(n: u64) -> ResourceId {
        ResourceId::Mesh(TileId(n))
    }

    #[test]
    fn a_freed_slot_is_the_next_taken_and_starts_empty() {
        let mut a = Arena::default();
        let mut l = Ledger::default();
        a.advance(Micros(5), &[]);
        let s0 = a.find_or_insert(mesh(1), Class::TerrainMesh, 3, Micros(5));
        let s1 = a.find_or_insert(mesh(2), Class::TerrainMesh, 4, Micros(5));
        assert_ne!(s0, s1);
        assert_eq!(
            a.find_or_insert(mesh(1), Class::Drape, 9, Micros(9)),
            s0,
            "found, not inserted again"
        );
        assert_eq!(a.len(), 2);
        a.put_gpu(
            s0,
            &mut l,
            Gpu {
                gen: Generation(1),
                bytes: Bytes(10),
                epoch: 0,
            },
        );
        a.take_gpu(s0, &mut l);
        a.cold_mut(s0).failures = 3;
        a.remove(s0);
        assert_eq!(a.find(mesh(1)), None);
        assert_eq!(a.len(), 1);
        a.advance(Micros(8), &[s1]);
        let s2 = a.find_or_insert(mesh(3), Class::Drape, 7, Micros(8));
        assert_eq!(s2, s0, "the freed slot is reused");
        assert_eq!(a.id(s2), mesh(3));
        assert_eq!(a.class(s2), Class::Drape);
        assert_eq!(a.level(s2), 7);
        assert_eq!(a.last_needed(s2), Micros(8));
        assert!(a.is_empty(s2));
        assert_eq!(a.cold(s2).failures, 0, "the old state does not leak");
        assert_eq!(a.find(mesh(2)), Some(s1));
        assert_eq!(a.iter().count(), 2);
    }

    /// #484: after a change of imagery the decoded copy is of a newer epoch
    /// than the GPU's: what replaces it, not a double of it.
    #[test]
    fn a_decoded_copy_of_a_newer_epoch_is_no_double_of_the_gpu_copy() {
        let mut a = Arena::default();
        let mut l = Ledger::default();
        a.advance(Micros(5), &[]);
        let s = a.find_or_insert(mesh(1), Class::Drape, 3, Micros(5));
        let gpu = |epoch| Gpu {
            gen: Generation(1),
            bytes: Bytes(10),
            epoch,
        };
        let cpu = |epoch| CpuCopy {
            gen: Generation(2),
            cost: Cost::flat(Bytes(8)),
            epoch,
            delivered_before: false,
        };
        a.put_cpu(s, &mut l, cpu(1));
        assert!(!a.refreshes_gpu(s), "nothing on the GPU to replace");
        a.put_gpu(s, &mut l, gpu(0));
        assert!(a.refreshes_gpu(s), "the new picture, the old one shown");
        a.take_cpu(s, &mut l);
        a.put_cpu(s, &mut l, cpu(0));
        assert!(!a.refreshes_gpu(s), "the same picture twice: a double");
    }

    #[test]
    fn the_flags_carry_the_optional_fields() {
        let mut a = Arena::default();
        let mut l = Ledger::default();
        a.advance(Micros(5), &[]);
        let s = a.find_or_insert(mesh(1), Class::TerrainMesh, 3, Micros(5));
        let load = Load::Loading {
            gen: Generation(4),
            source: Source::Local,
            started: Micros(2),
            epoch: 1,
        };
        a.set_load(s, load);
        assert_eq!(a.load(s), load);
        a.set_load(s, Load::Idle);
        assert_eq!(a.load(s), Load::Idle);
        let c = CpuCopy {
            gen: Generation(4),
            cost: Cost::flat(Bytes(8)),
            epoch: 1,
            delivered_before: false,
        };
        a.put_cpu(s, &mut l, c);
        a.mark_delivered(s, Generation(3));
        assert_eq!(a.cpu(s), Some(c), "another generation's delivery");
        a.mark_delivered(s, Generation(4));
        assert_eq!(
            a.cpu(s),
            Some(CpuCopy {
                delivered_before: true,
                ..c
            })
        );
        assert_eq!(l.decoded, Bytes(8));
        a.take_cpu(s, &mut l);
        assert_eq!((a.cpu(s), l.decoded), (None, Bytes::ZERO));
        let cold = a.cold_mut(s);
        assert_eq!(cold.first_wanted(), None);
        cold.first_wanted_or(Micros(7));
        cold.first_wanted_or(Micros(9));
        assert_eq!(cold.first_wanted(), Some(Micros(7)));
        cold.set_unneeded_since(Some(Micros::ZERO));
        assert_eq!(cold.unneeded_since(), Some(Micros::ZERO));
        cold.set_first_wanted(None);
        assert_eq!(cold.first_wanted(), None);
        assert_eq!(cold.unneeded_since(), Some(Micros::ZERO));
    }

    /// `reach_room` against a recount of the reach's order: the GPU bytes
    /// of the copies listed there at less than certain use.
    fn reach_room_recount(a: &Arena, class: Class) -> Bytes {
        let mut sum = Bytes::ZERO;
        let mut after = None;
        while let Some(k) = a.next_in_reach(class, after.as_ref()) {
            after = Some(k);
            let s = a.find(k.1).unwrap();
            if a.place(s).1 < crate::value::CERTAIN {
                sum = sum.plus(a.gpu(s).unwrap().bytes);
            }
        }
        sum
    }

    /// The reach's room follows every change that moves a copy in or out
    /// of it, or its listing to or from certain: a copy entering and
    /// leaving the reach, wanted or not, a probability moving, a delivery
    /// and an eviction — each checked against a recount.
    #[test]
    fn the_reach_room_follows_the_copies_and_their_listings() {
        use crate::score::WantReason;
        let mut a = Arena::default();
        let mut l = Ledger::default();
        a.advance(Micros(0), &[]);
        let gpu = |b| Gpu {
            gen: Generation(1),
            bytes: Bytes(b),
            epoch: 0,
        };
        let c = Class::TerrainMesh;
        let slots: Vec<Slot> = (0..6)
            .map(|i| a.find_or_insert(mesh(i), c, 4 + u32::try_from(i).unwrap(), Micros(0)))
            .collect();
        let check = |a: &Arena, what: &str| {
            assert_eq!(a.reach_room(c), reach_room_recount(a, c), "{what}");
            assert!(a.sums_consistent(), "{what}: the audit");
        };
        let certain = crate::value::CERTAIN;
        for (i, &s) in slots.iter().enumerate() {
            a.put_gpu(s, &mut l, gpu(10 + i as u64));
            check(&a, "a delivery");
            let prob = if i % 2 == 0 { certain } else { certain / 3 };
            a.set_place(s, WantReason::Predicted, prob, 0);
            a.mark(s, Mark::Wanted, true);
            check(&a, "listed ahead");
            a.mark(s, Mark::Reach, true);
            check(&a, "entering the reach");
        }
        assert_eq!(
            a.reach_room(c),
            Bytes(11 + 13 + 15),
            "the uncertain ones only"
        );
        a.set_place(slots[0], WantReason::Predicted, certain / 2, 0);
        check(&a, "from certain");
        a.set_place(slots[1], WantReason::Predicted, certain, 0);
        check(&a, "to certain");
        a.mark(slots[3], Mark::Wanted, false);
        check(&a, "no longer wanted");
        a.mark(slots[5], Mark::Reach, false);
        check(&a, "leaving the reach");
        a.put_gpu(slots[0], &mut l, gpu(40));
        check(&a, "delivered again, larger");
        a.take_gpu(slots[0], &mut l);
        check(&a, "an eviction");
        assert_eq!(a.reach_room(c), Bytes::ZERO, "none left uncertain");
    }

    #[test]
    fn the_gpu_drapes_follow_the_gpu_copies() {
        let mut a = Arena::default();
        let mut l = Ledger::default();
        let g = Gpu {
            gen: Generation(1),
            bytes: Bytes(4),
            epoch: 0,
        };
        let d = |lv| ResourceId::drape(TileId(1), crate::LayerId(0), lv);
        a.advance(Micros(0), &[]);
        for lv in [5, 2, 9] {
            let s = a.find_or_insert(d(lv), Class::Drape, 1, Micros(0));
            a.put_gpu(s, &mut l, g);
        }
        let m = a.find_or_insert(mesh(1), Class::TerrainMesh, 1, Micros(0));
        a.put_gpu(m, &mut l, g);
        let all = || a.gpu_drapes(d(0)..=d(u32::MAX)).collect::<Vec<_>>();
        assert_eq!(all(), vec![d(2), d(5), d(9)], "by level, drapes only");
        let s5 = a.find(d(5)).unwrap();
        a.put_gpu(s5, &mut l, g);
        a.take_gpu(s5, &mut l);
        assert_eq!(a.gpu_drapes(d(0)..=d(u32::MAX)).count(), 2);
        assert!(a.gpu_drapes_consistent());
        assert_eq!(l.gpu[Class::Drape], Bytes(8));
    }

    /// Every filed resource of `class` holding one of `held`, in order.
    fn filed(a: &Arena, class: Class, held: &[Held]) -> Vec<ResourceId> {
        let mut out = Vec::new();
        let mut after = None;
        while let Some(n) = a.next_filed(after.as_ref(), |c| c == class, held, Scope::Every) {
            out.push(n.0 .3);
            after = Some(n);
        }
        out
    }

    /// The release order is the decider's value (spec §3.1, laws 2 and 6):
    /// the fine band before the coarse whatever the recency; within a band,
    /// what is cheap to restore (a decoded copy kept) and large before what
    /// is dear and small; a re-specification files everything again under
    /// its keys.
    #[test]
    fn the_release_order_follows_the_value_coarse_band_last() {
        use crate::spec::Specification;
        use crate::value::Valuation;
        let mut a = Arena::new(Some(1));
        let mut spec = Specification::interactive();
        spec.params.coarse_through = 5;
        assert_eq!(a.set_valuation(Valuation::of(&spec, Some(1))), 0);
        let mut l = Ledger::default();
        let g = |b| Gpu {
            gen: Generation(1),
            bytes: Bytes(b),
            epoch: 0,
        };
        let c = CpuCopy {
            gen: Generation(1),
            cost: Cost::flat(Bytes(5)),
            epoch: 0,
            delivered_before: false,
        };
        let r = 256 << 10;
        // Needed at 10: a coarse mesh (level 4); at 20, two fine ones
        // (level 9), one of them also decoded, and a small fine one.
        a.advance(Micros(10), &[]);
        let coarse = a.find_or_insert(mesh(1), Class::TerrainMesh, 4, Micros(10));
        a.put_gpu(coarse, &mut l, g(r));
        a.advance(Micros::from_secs(20), &[coarse]);
        let fine: Vec<Slot> = (2..=4)
            .map(|n| a.find_or_insert(mesh(n), Class::TerrainMesh, 9, Micros::from_secs(20)))
            .collect();
        a.put_gpu(fine[0], &mut l, g(r));
        a.put_gpu(fine[1], &mut l, g(r));
        a.put_cpu(fine[1], &mut l, c);
        a.put_gpu(fine[2], &mut l, g(r / 16));
        a.advance(Micros::from_secs(30), &fine);
        a.advance(Micros::from_secs(40), &[]);
        let order = filed(&a, Class::TerrainMesh, &Held::GPU[..]);
        assert_eq!(
            order,
            vec![mesh(3), mesh(2), mesh(4), mesh(1)],
            "the decoded one first (cheap to restore), the small one after the \
             large (dear per byte), the coarse one last though needed earliest"
        );
        assert!(a.evict_index_consistent());
        // A specification that values restore cost nothing: recency alone
        // within the fine band, ties by finer then the resource.
        let mut flat = spec.clone();
        flat.set_weight(crate::spec::Term::RestoreCost, 0);
        assert_eq!(a.set_valuation(Valuation::of(&flat, Some(1))), 4);
        assert!(a.evict_index_consistent());
        assert_eq!(
            filed(&a, Class::TerrainMesh, &Held::GPU[..]),
            vec![mesh(2), mesh(3), mesh(4), mesh(1)]
        );
    }

    /// The bands, released first to last: an optional class's, whatever
    /// its level, then the fine, the coarse and the floor, in the order the
    /// three of the ground always had.
    #[test]
    fn an_optional_class_is_released_before_every_band_of_the_ground() {
        use crate::spec::Specification;
        use crate::value::Valuation;
        let mut a = Arena::new(Some(1));
        let mut spec = Specification::interactive();
        spec.params.coarse_through = 5;
        a.set_valuation(Valuation::of(&spec, Some(1)));
        let mut l = Ledger::default();
        let g = Gpu {
            gen: Generation(1),
            bytes: Bytes(256 << 10),
            epoch: 0,
        };
        a.advance(Micros(10), &[]);
        let mut at = |a: &mut Arena, r, class, level| {
            let s = a.find_or_insert(r, class, level, Micros(10));
            a.put_gpu(s, &mut l, g);
            s
        };
        let floor = at(&mut a, mesh(1), Class::TerrainMesh, 1);
        let coarse = at(&mut a, mesh(2), Class::TerrainMesh, 4);
        let fine = at(&mut a, mesh(3), Class::TerrainMesh, 9);
        // Optional at the floor's level, at a coarse one and at a fine one:
        // its band is its class's, not its level's.
        let optional: Vec<Slot> = [1, 4, 9]
            .into_iter()
            .map(|level| {
                let r = ResourceId::drape(TileId(9), crate::LayerId(0), level);
                at(&mut a, r, Class::Sea, level)
            })
            .collect();
        let band = |s| a.evict_key(s).0 >> BAND_SHIFT;
        assert_eq!(
            [band(fine), band(coarse), band(floor)],
            [BAND_FINE, BAND_COARSE, BAND_FLOOR]
        );
        for &o in &optional {
            assert_eq!(band(o), BAND_OPTIONAL);
            assert!(a.evict_key(o) < a.evict_key(fine));
        }
        assert!(a.evict_key(fine) < a.evict_key(coarse));
        assert!(a.evict_key(coarse) < a.evict_key(floor));
    }

    #[test]
    fn the_eviction_index_files_what_the_view_left_alone() {
        let mut a = Arena::new(Some(1));
        let mut l = Ledger::default();
        let g = |b| Gpu {
            gen: Generation(1),
            bytes: Bytes(b),
            epoch: 0,
        };
        let c = CpuCopy {
            gen: Generation(1),
            cost: Cost::flat(Bytes(5)),
            epoch: 0,
            delivered_before: false,
        };
        // Four meshes needed at 10: one of the floor, one decoded too.
        a.advance(Micros(10), &[]);
        let s: Vec<Slot> = (1..=4)
            .map(|n| {
                a.find_or_insert(
                    mesh(n),
                    Class::TerrainMesh,
                    if n == 1 { 1 } else { 5 },
                    Micros(10),
                )
            })
            .collect();
        for (i, &x) in s.iter().enumerate() {
            a.put_gpu(x, &mut l, g(10 * (i as u64 + 1)));
        }
        a.put_cpu(s[2], &mut l, c);
        assert!(s.iter().all(|x| a.grouped(*x)), "needed at the newest time");
        assert_eq!(a.idle(Class::TerrainMesh), Bytes::ZERO);
        // At 20 the view keeps mesh 4; at 30, nothing: the group of 10 is
        // filed then, mesh 4 still grouped (20 is one of the two times).
        assert_eq!(a.advance(Micros(20), &s[..3]), Advance::Moved);
        a.touch(s[3], Micros(20));
        a.touch(s[3], Micros(20));
        assert_eq!(a.advance(Micros(20), &[]), Advance::Same);
        assert!(filed(&a, Class::TerrainMesh, &Held::ALL).is_empty());
        assert_eq!(a.last_needed(s[0]), Micros(10));
        assert_eq!(a.last_needed(s[3]), Micros(20));
        a.advance(Micros(30), &[s[3]]);
        let x = a.find_or_insert(mesh(9), Class::TerrainMesh, 5, Micros(30));
        assert!(a.grouped(x));
        assert_eq!(
            filed(&a, Class::TerrainMesh, &Held::GPU),
            vec![mesh(2), mesh(3), mesh(1)],
            "finer first among equals"
        );
        assert_eq!(filed(&a, Class::TerrainMesh, &[Held::Both]), vec![mesh(3)]);
        assert!(!a.grouped(s[0]) && a.grouped(s[3]));
        assert_eq!(
            a.idle(Class::TerrainMesh),
            Bytes(20 + 30),
            "the floor is not idle"
        );
        assert!(a.evict_index_consistent());
        // A key that moves, copies that change: refiled in place.
        a.set_distance(s[1], 7);
        a.take_gpu(s[2], &mut l);
        assert_eq!(filed(&a, Class::TerrainMesh, &[Held::Cpu]), vec![mesh(3)]);
        assert_eq!(a.idle(Class::TerrainMesh), Bytes(20));
        a.put_transit(
            s[1],
            &mut l,
            Transit {
                gen: Generation(2),
                cost: Cost::flat(Bytes(20)),
                epoch: 0,
            },
        );
        assert_eq!(filed(&a, Class::TerrainMesh, &Held::GPU), vec![mesh(1)]);
        assert_eq!(a.idle(Class::TerrainMesh), Bytes::ZERO);
        a.take_transit(s[1], &mut l);
        assert_eq!(a.idle(Class::TerrainMesh), Bytes(20));
        assert!(a.evict_index_consistent());
        // Needed again: grouped, out of the index.
        a.touch(s[1], Micros(30));
        assert_eq!(filed(&a, Class::TerrainMesh, &Held::GPU), vec![mesh(1)]);
        assert_eq!(a.idle(Class::TerrainMesh), Bytes::ZERO);
        assert!(a.evict_index_consistent());
    }

    /// The loads and transits that ended are apart when the prune comes, in
    /// any order they ended or started again: the prune takes exactly the
    /// slots neither loading nor in transit, their marks off, and walks
    /// nothing else. Red with the slot not moved when its load ends (the
    /// prune keeps an idle slot) and when its load starts again (it drops
    /// a busy one).
    #[test]
    fn the_loads_that_ended_are_apart_for_the_prune() {
        let mut a = Arena::new(None);
        let mut l = Ledger::default();
        a.advance(Micros(1), &[]);
        let load = Load::Loading {
            gen: Generation(1),
            source: Source::Network,
            started: Micros(1),
            epoch: 0,
        };
        let transit = Transit {
            gen: Generation(1),
            cost: Cost::flat(Bytes(10)),
            epoch: 0,
        };
        let slots: Vec<Slot> = (0..40u64)
            .map(|i| {
                let s = a.find_or_insert(mesh(i), Class::TerrainMesh, 3, Micros(1));
                a.list_active(s);
                if i % 3 == 0 {
                    a.put_transit(s, &mut l, transit);
                } else {
                    a.set_load(s, load);
                }
                s
            })
            .collect();
        assert!(a.active_consistent());
        // Ended in a scattered order; one ends then starts again; one
        // listed while idle.
        let mut ended = Vec::new();
        for i in [7usize, 0, 39, 12, 25, 1, 30] {
            let s = slots[i];
            if i % 3 == 0 {
                a.take_transit(s, &mut l);
            } else {
                a.set_load(s, Load::Idle);
            }
            ended.push(s);
            assert!(a.active_consistent());
        }
        let again = slots[25];
        a.set_load(again, load);
        ended.retain(|s| *s != again);
        let idle = a.find_or_insert(mesh(99), Class::TerrainMesh, 3, Micros(1));
        a.list_active(idle);
        ended.push(idle);
        assert!(a.active_consistent());
        let mut out = Vec::new();
        a.drop_idle_active(&mut out);
        out.sort_unstable();
        ended.sort_unstable();
        assert_eq!(out, ended, "the prune takes exactly the slots that ended");
        assert!(out.iter().all(|s| !a.marked(*s, Mark::Active)));
        assert_eq!(a.active().len(), 41 - ended.len());
        assert!(a
            .active()
            .iter()
            .all(|s| a.marked(*s, Mark::Active) && (a.loading(*s) || a.has_transit(*s))));
        assert!(a.active_consistent());
    }

    /// The transit the compaction test puts on resource `i`.
    fn transit_of(i: u64) -> Transit {
        Transit {
            gen: Generation(2),
            cost: Cost::flat(Bytes(i + 7)),
            epoch: 1,
        }
    }

    /// The load the compaction test gives resource `i`.
    fn load_of(i: u64) -> Load {
        Load::Loading {
            gen: Generation(3),
            source: Source::Network,
            started: Micros(i),
            epoch: 2,
        }
    }

    /// The rank the compaction test gives resource `i`.
    fn rank_of(i: u64) -> Rank {
        Rank {
            urgency: Urgency::Hole,
            score: Reverse(i64::try_from(i).unwrap()),
            tier: Tier::Remote,
        }
    }

    /// Resource `i`, kept through a compaction from slot `old`: found
    /// again at its dense slot, with its transit, its load and its rank.
    /// Returns that slot.
    fn check_moved(a: &Arena, map: &[u32], old: Slot, i: u64) -> Slot {
        let r = mesh(i);
        let s = a.find(r).unwrap();
        assert_eq!(a.id(s), r);
        assert_eq!(Arena::moved_slot(map, old), Some(s));
        assert_eq!(s, Slot(u32::try_from(i / 10).unwrap()), "in order, dense");
        assert_eq!(a.transit(s), i.is_multiple_of(30).then(|| transit_of(i)));
        assert_eq!(
            a.load(s),
            if i % 20 == 10 { load_of(i) } else { Load::Idle }
        );
        assert_eq!(a.priority(s), i.is_multiple_of(5).then(|| rank_of(i)));
        assert_eq!(a.urgency(s), i.is_multiple_of(5).then_some(Urgency::Hole));
        s
    }

    /// The resources filed in the eviction index, in its order.
    fn filed_order(a: &Arena) -> Vec<ResourceId> {
        let mut out = Vec::new();
        let mut after = None;
        while let Some(e) = a.next_filed(after.as_ref(), |_| true, &Held::ALL, Scope::Every) {
            out.push(e.0 .3);
            after = Some(e);
        }
        out
    }

    #[test]
    fn a_compacted_arena_keeps_every_resource_and_its_order() {
        let mut a = Arena::new(Some(1));
        let mut l = Ledger::default();
        let g = |b| Gpu {
            gen: Generation(1),
            bytes: Bytes(b),
            epoch: 0,
        };
        a.advance(Micros(1), &[]);
        let n = 2_000u64;
        let slots: Vec<Slot> = (0..n)
            .map(|i| {
                let s = a.find_or_insert(
                    mesh(i),
                    Class::TerrainMesh,
                    u32::try_from(i % 7).unwrap(),
                    Micros(1),
                );
                if i % 2 == 0 {
                    a.put_gpu(s, &mut l, g(i + 1));
                }
                s
            })
            .collect();
        // Time moves on twice: every slot filed in the eviction index.
        a.advance(Micros(2), &slots);
        a.advance(Micros(3), &[]);
        // The maps keyed by slot: a transit, a load, a rank on some of the
        // slots that stay (and on some that go).
        for (i, &s) in slots.iter().enumerate() {
            let i = i as u64;
            if i.is_multiple_of(30) {
                a.put_transit(s, &mut l, transit_of(i));
            }
            if i % 20 == 10 {
                a.set_load(s, load_of(i));
            }
            if i.is_multiple_of(5) {
                a.set_rank(s, Some(Urgency::Hole), Some(rank_of(i)));
            }
        }
        let gpu_before: Vec<Option<Gpu>> = slots.iter().map(|&s| a.gpu(s)).collect();
        let ledger_before = l;
        let filed_before: Vec<ResourceId> = filed_order(&a);
        // Most go: a sparse arena.
        for (i, &s) in slots.iter().enumerate() {
            if i % 10 != 0 {
                a.take_gpu(s, &mut l);
                a.take_transit(s, &mut l);
                a.set_load(s, Load::Idle);
                a.set_rank(s, None, None);
                a.remove(s);
            }
        }
        assert!(a.sparse(), "200 of 2 000 slots live");
        let room_before = a.room();
        let mut map = Vec::new();
        let moved = a.compact(&mut map);
        assert!(!a.sparse(), "the room given back");
        assert_eq!(a.len(), 200);
        assert_eq!(a.room(), SHRINK_TO * 200);
        let n_slots = usize::try_from(n).unwrap();
        assert!(room_before >= n_slots && moved >= n + 200);
        assert_eq!(map.len(), n_slots);
        // Every resource found again, in slot order as before, with its
        // copies, its transit, its load and its rank at its new slot.
        let ids: Vec<ResourceId> = a.iter().map(|s| a.id(s)).collect();
        let want: Vec<ResourceId> = (0..n).filter(|i| i % 10 == 0).map(mesh).collect();
        assert_eq!(ids, want);
        for (at, &old) in slots.iter().enumerate() {
            let i = at as u64;
            if !i.is_multiple_of(10) {
                assert_eq!(a.find(mesh(i)), None);
                assert_eq!(Arena::moved_slot(&map, old), None);
                continue;
            }
            let s = check_moved(&a, &map, old, i);
            assert_eq!(a.gpu(s), gpu_before[at]);
        }
        assert!(l.gpu[Class::TerrainMesh] < ledger_before.gpu[Class::TerrainMesh]);
        let filed_after: Vec<ResourceId> = filed_order(&a);
        let kept: Vec<ResourceId> = filed_before
            .into_iter()
            .filter(|r| want.contains(r) && a.gpu(a.find(*r).unwrap()).is_some())
            .collect();
        assert_eq!(filed_after, kept, "the eviction order kept");
        assert!(a.evict_index_consistent() && a.sums_consistent() && a.gpu_drapes_consistent());
        // A new resource takes the next slot at the end.
        let s = a.find_or_insert(mesh(n), Class::TerrainMesh, 0, Micros(3));
        assert_eq!(a.id(s), mesh(n));
        assert_eq!(a.len(), 201);
    }

    #[test]
    fn the_eviction_index_keeps_its_order_through_any_churn() {
        // Slots filed and unfiled in a scrambled order, against an ordered
        // set of the same keys: times that go back, played one by one.
        let mut a = Arena::new(None);
        let mut l = Ledger::default();
        a.regress();
        let mut oracle = BTreeSet::new();
        let n = 300u64;
        let slots: Vec<Slot> = (0..n)
            .map(|i| {
                let t = Micros((i * 7919) % 97);
                let s = a.find_or_insert(mesh(i), Class::Drape, u32::try_from(i % 5).unwrap(), t);
                a.put_gpu(
                    s,
                    &mut l,
                    Gpu {
                        gen: Generation(1),
                        bytes: Bytes(1),
                        epoch: 0,
                    },
                );
                s
            })
            .collect();
        // Two new times file every slot.
        a.find_or_insert(mesh(n), Class::Drape, 0, Micros(1_000));
        a.find_or_insert(mesh(n + 1), Class::Drape, 0, Micros(1_001));
        for &s in &slots {
            oracle.insert((a.evict_key(s), s));
        }
        for (k, &s) in slots.iter().enumerate() {
            if k % 3 == 0 {
                oracle.remove(&(a.evict_key(s), s));
                a.take_gpu(s, &mut l);
            } else if k % 3 == 1 {
                oracle.remove(&(a.evict_key(s), s));
                a.set_distance(s, u32::try_from(k).unwrap());
                oracle.insert((a.evict_key(s), s));
            }
        }
        let walked: Vec<_> = {
            let mut out = Vec::new();
            let mut after = None;
            while let Some(e) = a.next_filed(after.as_ref(), |_| true, &Held::GPU, Scope::Every) {
                out.push(e);
                after = Some(e);
            }
            out
        };
        assert_eq!(walked, oracle.into_iter().collect::<Vec<_>>());
        assert!(a.evict_index_consistent());
    }

    /// The room as a scan finds it, each part's walk aside: the grouped
    /// GPU copies outside transit, the drawn, the swaps, the firm marks and
    /// the floor, of a class `class` takes, sorted by eviction key.
    fn room_scanned(a: &Arena, class: impl Fn(Class) -> bool) -> Vec<(EvictKey, Slot)> {
        let mut v: Vec<(EvictKey, Slot)> = a
            .iter()
            .filter(|&s| {
                a.grouped(s)
                    && a.has_gpu(s)
                    && !a.has_transit(s)
                    && !a.marked(s, Mark::Drawn)
                    && !a.marked(s, Mark::Swap)
                    && !a.marked(s, Mark::Firm)
                    && !a.is_floor(s)
                    && class(a.class(s))
            })
            .map(|s| (a.evict_key(s), s))
            .collect();
        v.sort_unstable();
        v
    }

    /// The room walked whole, of a class `class` takes.
    fn room_walked(a: &Arena, class: impl Fn(Class) -> bool + Copy) -> Vec<(EvictKey, Slot)> {
        let mut walk = RoomWalk::default();
        let mut out = Vec::new();
        while let (Some(e), _) = a.next_room(&mut walk, class) {
            out.push(e);
        }
        out
    }

    /// A specification whose recency weighs the drapes three times what it
    /// weighs the rest, and the coarse levels half again: no one order of
    /// standing keys is the eviction order across them.
    fn uneven_recency() -> crate::spec::Specification {
        use crate::spec::{Predicate, Rule, Term};
        let mut spec = crate::spec::Specification::interactive();
        spec.rules.push(Rule {
            when: Predicate::Class(Class::Drape),
            term: Term::Recency,
            weight: 2_000,
        });
        spec.rules.push(Rule {
            when: Predicate::LevelAtMost(2),
            term: Term::Recency,
            weight: 500,
        });
        spec
    }

    fn gpu_of(bytes: u64) -> Gpu {
        Gpu {
            gen: Generation(1),
            bytes: Bytes(bytes),
            epoch: 0,
        }
    }

    /// One change the room reads, for its property test.
    #[derive(Clone, Debug)]
    enum RoomOp {
        Make(u64),
        Gpu(u64, u64),
        Ungpu(u64),
        Cpu(u64),
        Uncpu(u64),
        Transit(u64),
        Untransit(u64),
        Mark(u64, u8, bool),
        Distance(u64, u32),
        Prob(u64, u32),
        Want(u64, usize),
        Touch(u64),
        Advance(u64, Vec<u64>),
        Back(u64, Vec<u64>),
        Valuation(bool),
    }

    fn room_op() -> impl proptest::strategy::Strategy<Value = RoomOp> {
        use proptest::prelude::*;
        let r = 0u64..24;
        prop_oneof![
            r.clone().prop_map(RoomOp::Make),
            (r.clone(), 1u64..5_000).prop_map(|(i, b)| RoomOp::Gpu(i, b)),
            r.clone().prop_map(RoomOp::Ungpu),
            r.clone().prop_map(RoomOp::Cpu),
            r.clone().prop_map(RoomOp::Uncpu),
            r.clone().prop_map(RoomOp::Transit),
            r.clone().prop_map(RoomOp::Untransit),
            (r.clone(), 0u8..4, any::<bool>()).prop_map(|(i, m, on)| RoomOp::Mark(i, m, on)),
            (r.clone(), 0u32..50).prop_map(|(i, d)| RoomOp::Distance(i, d)),
            (r.clone(), 0u32..32_000).prop_map(|(i, p)| RoomOp::Prob(i, p)),
            (r.clone(), 0usize..ROOM_WANTS).prop_map(|(i, w)| RoomOp::Want(i, w)),
            r.clone().prop_map(RoomOp::Touch),
            (1u64..40, proptest::collection::vec(r.clone(), 0..6))
                .prop_map(|(dt, l)| RoomOp::Advance(dt, l)),
            (1u64..5, proptest::collection::vec(r.clone(), 0..6))
                .prop_map(|(dt, l)| RoomOp::Back(dt, l)),
            any::<bool>().prop_map(RoomOp::Valuation),
        ]
    }

    /// Plays `op` on `a` at `now` (moved by the steps that move time).
    fn play(a: &mut Arena, l: &mut Ledger, now: &mut Micros, op: &RoomOp) {
        let class_of = |i: u64| {
            let n = Class::ALL.len() as u64;
            Class::ALL[usize::try_from(i % n).unwrap_or(0)]
        };
        let res = |i: u64| match class_of(i) {
            Class::Drape | Class::Overlay | Class::Sea => {
                ResourceId::drape(crate::TileId(i), crate::LayerId(0), 3)
            }
            _ => mesh(i),
        };
        let slot = |a: &Arena, i: u64| a.find(res(i));
        match *op {
            RoomOp::Make(i) => {
                let level = u32::try_from(i % 7).unwrap_or(0);
                a.find_or_insert(res(i), class_of(i), level, *now);
            }
            RoomOp::Gpu(i, b) => {
                if let Some(s) = slot(a, i).filter(|&s| !a.has_transit(s)) {
                    a.put_gpu(s, l, gpu_of(b));
                }
            }
            RoomOp::Ungpu(i) => {
                if let Some(s) = slot(a, i) {
                    a.take_gpu(s, l);
                }
            }
            RoomOp::Cpu(i) => {
                if let Some(s) = slot(a, i).filter(|&s| !a.has_cpu(s)) {
                    let c = CpuCopy {
                        gen: Generation(1),
                        cost: Cost::flat(Bytes(64 + i)),
                        epoch: 0,
                        delivered_before: false,
                    };
                    a.put_cpu(s, l, c);
                }
            }
            RoomOp::Uncpu(i) => {
                if let Some(s) = slot(a, i) {
                    a.take_cpu(s, l);
                }
            }
            RoomOp::Transit(i) => {
                if let Some(s) = slot(a, i).filter(|&s| !a.has_transit(s)) {
                    a.put_transit(s, l, transit_of(i));
                }
            }
            RoomOp::Untransit(i) => {
                if let Some(s) = slot(a, i) {
                    a.take_transit(s, l);
                }
            }
            RoomOp::Mark(i, m, on) => {
                let m = [Mark::Drawn, Mark::Swap, Mark::Firm, Mark::Reach][usize::from(m)];
                if let Some(s) = slot(a, i) {
                    a.mark(s, m, on);
                }
            }
            RoomOp::Distance(i, d) => {
                if let Some(s) = slot(a, i) {
                    a.set_distance(s, d);
                }
            }
            RoomOp::Prob(i, p) => {
                if let Some(s) = slot(a, i) {
                    a.set_place(s, crate::score::WantReason::Present, p, 0);
                }
            }
            RoomOp::Want(i, w) => {
                if let Some(s) = slot(a, i) {
                    a.set_want(s, w);
                }
            }
            RoomOp::Touch(i) => {
                if let Some(s) = slot(a, i) {
                    a.touch(s, *now);
                }
            }
            RoomOp::Advance(dt, ref list) => {
                let mut leavers: Vec<Slot> = list
                    .iter()
                    .filter_map(|&i| slot(a, i))
                    .filter(|&s| a.is_newest(s))
                    .collect();
                leavers.sort_unstable();
                leavers.dedup();
                *now = now.plus(Micros(dt));
                assert_eq!(a.advance(*now, &leavers), Advance::Moved);
            }
            RoomOp::Back(dt, ref list) => {
                // A time gone back that names a resource, other than the
                // older group's own (which a step would not go back to).
                let back = Micros(now.0.saturating_sub(dt));
                let named: Vec<Slot> = list.iter().filter_map(|&i| slot(a, i)).collect();
                if back.0 == 0 || named.is_empty() || a.evict.prev.at == Some(back) {
                    return;
                }
                *now = back;
                a.regress();
                for &s in &named {
                    a.touch(s, *now);
                }
                a.settle(&mut Vec::new());
            }
            RoomOp::Valuation(uneven) => {
                let spec = if uneven {
                    uneven_recency()
                } else {
                    crate::spec::Specification::interactive()
                };
                a.set_valuation(super::super::value::Valuation::of(&spec, Some(1)));
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// Through any churn of copies, marks, keys, wants, groups — time
        /// on and back — and of the specification's table, the room the
        /// arena keeps is what a scan of the slots finds, and its walk,
        /// a merge of its parts' heads, is the scan sorted: whole, and for
        /// one class alone.
        #[test]
        fn the_room_walk_is_the_sort_of_a_scan_through_any_churn(
            ops in proptest::collection::vec(room_op(), 1..120),
        ) {
            let mut a = Arena::new(Some(1));
            let mut l = Ledger::default();
            let mut now = Micros(1_000);
            a.set_valuation(super::super::value::Valuation::of(&uneven_recency(), Some(1)));
            assert_eq!(a.advance(now, &[]), Advance::Moved);
            for op in &ops {
                play(&mut a, &mut l, &mut now, op);
                proptest::prop_assert!(a.room_consistent(), "after {:?}", op);
                proptest::prop_assert_eq!(room_walked(&a, |_| true), room_scanned(&a, |_| true));
                let drapes = |c: Class| c == Class::Drape;
                proptest::prop_assert_eq!(room_walked(&a, drapes), room_scanned(&a, drapes));
            }
        }
    }

    /// A walk of the room that the merge could not order — two values
    /// clamped at [`VALUE_MASK`], tied, ordered by the finer and the
    /// farther, which the standing key does not read — sorts what it
    /// walks: the order is the scan's, not the parts'. The clamp is reached
    /// at the largest recency weight after about twelve days of time
    /// (2⁶² × 1 000 / (2³² − 1) µs).
    #[test]
    fn a_walk_where_the_clamp_could_tie_sorts_what_it_walks() {
        use crate::spec::{Rule, Term};
        let mut spec = crate::spec::Specification::interactive();
        spec.rules.push(Rule::always(Term::Recency, u32::MAX));
        let mut a = Arena::new(None);
        let mut l = Ledger::default();
        a.set_valuation(super::super::value::Valuation::of(&spec, None));
        let days = Micros(13 * 24 * 3_600 * 1_000_000);
        assert!(
            super::super::value::Valuation::recency_at(days, u32::MAX) >= u128::from(VALUE_MASK),
            "thirteen days at the largest weight clamp"
        );
        assert_eq!(a.advance(days, &[]), Advance::Moved);
        // The smaller copy carries the larger credit, so the standing keys
        // put the larger first; clamped, the farther goes first.
        let small = a.find_or_insert(mesh(1), Class::TerrainMesh, 9, days);
        let large = a.find_or_insert(mesh(2), Class::TerrainMesh, 9, days);
        a.put_gpu(small, &mut l, gpu_of(10));
        a.put_gpu(large, &mut l, gpu_of(1 << 30));
        a.set_distance(small, 9);
        a.set_distance(large, 1);
        assert!(
            a.standing_key(large) < a.standing_key(small),
            "the standing order puts the larger copy first"
        );
        let scanned = room_scanned(&a, |_| true);
        assert_eq!(
            scanned.iter().map(|e| e.1).collect::<Vec<_>>(),
            [small, large],
            "clamped, the farther goes first"
        );
        let mut walk = RoomWalk::default();
        let first = a.next_room(&mut walk, |_| true).0;
        assert!(matches!(walk, RoomWalk::Sorted(..)), "the walk sorts");
        assert_eq!(first, scanned.first().copied());
        assert_eq!(room_walked(&a, |_| true), scanned);
    }

    /// The specification's table places the room's copies in its parts:
    /// one part per class and group when recency weighs every class and
    /// level alike, one per weight when it does not, and a change of the
    /// table moves them, either way, the walk the scan sorted.
    #[test]
    fn a_new_table_moves_the_room_between_its_parts() {
        let mut a = Arena::new(None);
        let mut l = Ledger::default();
        let now = Micros(1_000);
        let even =
            super::super::value::Valuation::of(&crate::spec::Specification::interactive(), None);
        let uneven = super::super::value::Valuation::of(&uneven_recency(), None);
        a.set_valuation(even.clone());
        assert_eq!(a.advance(now, &[]), Advance::Moved);
        for i in 0..12u64 {
            let class = if i % 2 == 0 {
                Class::Drape
            } else {
                Class::TerrainMesh
            };
            let r = if class == Class::Drape {
                ResourceId::drape(crate::TileId(i), crate::LayerId(0), 3)
            } else {
                mesh(i)
            };
            let s = a.find_or_insert(r, class, u32::try_from(i % 5).unwrap(), now);
            a.put_gpu(s, &mut l, gpu_of(100 + i));
        }
        let parts = |a: &Arena| a.evict.room.parts[0].len();
        assert_eq!(parts(&a), 2, "even: one part per class");
        assert_eq!(room_walked(&a, |_| true), room_scanned(&a, |_| true));
        assert_eq!(
            a.set_valuation(uneven),
            12,
            "every copy of the room placed again"
        );
        assert_eq!(parts(&a), 4, "uneven: the coarse levels apart, per class");
        assert!(a.room_consistent());
        assert_eq!(room_walked(&a, |_| true), room_scanned(&a, |_| true));
        a.set_valuation(even);
        assert_eq!(parts(&a), 2, "even again: one part per class");
        assert!(a.room_consistent());
        assert_eq!(room_walked(&a, |_| true), room_scanned(&a, |_| true));
    }

    /// An arena of `n` terrain copies on the GPU, all needed at `now`, of
    /// recency weighed by `spec`.
    fn room_of(n: u64, spec: &crate::spec::Specification, now: Micros) -> (Arena, Ledger) {
        let mut a = Arena::new(None);
        let mut l = Ledger::default();
        a.set_valuation(super::super::value::Valuation::of(spec, None));
        assert_eq!(a.advance(now, &[]), Advance::Moved);
        for i in 0..n {
            let s = a.find_or_insert(mesh(i), Class::TerrainMesh, 9, now);
            a.put_gpu(s, &mut l, gpu_of(10 + i));
            a.set_distance(s, u32::try_from(n - i).unwrap());
        }
        (a, l)
    }

    /// The specification and time of a walk the clamp could tie: the
    /// largest recency weight, thirteen days on.
    fn clamped() -> (crate::spec::Specification, Micros) {
        use crate::spec::{Rule, Term};
        let mut spec = crate::spec::Specification::interactive();
        spec.rules.push(Rule::always(Term::Recency, u32::MAX));
        (spec, Micros(13 * 24 * 3_600 * 1_000_000))
    }

    /// The room counts its copies: as many as a scan finds, one fewer
    /// when one leaves it.
    #[test]
    fn the_room_counts_the_copies_a_scan_finds() {
        let (mut a, mut l) = room_of(3, &crate::spec::Specification::interactive(), Micros(1_000));
        assert_eq!(a.room_len(), 3);
        assert_eq!(a.room_len(), room_scanned(&a, |_| true).len());
        let s = a.find(mesh(1)).unwrap();
        a.take_gpu(s, &mut l);
        assert_eq!(a.room_len(), 2, "a copy that left the GPU left the room");
    }

    /// The room's checker sees a room that is not what a scan of the slots
    /// places in it: each of its parts, its bytes and its count, skewed
    /// alone, makes it say so.
    #[test]
    fn the_room_checker_sees_each_of_its_drifts_alone() {
        let (mut a, _l) = room_of(3, &crate::spec::Specification::interactive(), Micros(1_000));
        assert!(a.room_consistent(), "a room the arena kept is consistent");

        let b = a.evict.room.bytes[Class::TerrainMesh][0];
        a.evict.room.bytes[Class::TerrainMesh][0] = b.plus(Bytes(1));
        assert!(!a.room_consistent(), "its bytes skewed alone");
        a.evict.room.bytes[Class::TerrainMesh][0] = b;
        assert!(a.room_consistent());

        let part = *a.evict.room.parts[0].keys().next().unwrap();
        let gone = a.evict.room.parts[0]
            .get_mut(&part)
            .unwrap()
            .pop_first()
            .unwrap();
        assert!(!a.room_consistent(), "a copy taken out of its part alone");
        a.evict.room.parts[0].get_mut(&part).unwrap().insert(gone);
        assert!(a.room_consistent());

        a.evict.room.len += 1;
        assert!(!a.room_consistent(), "its count skewed alone");
        a.evict.room.len -= 1;
        assert!(a.room_consistent());
    }

    /// A walk the clamp cannot tie merges its parts' heads and sorts
    /// nothing, even where the recency term times the credit bound would
    /// reach the clamp: what can tie is their sum.
    #[test]
    fn a_walk_the_clamp_cannot_tie_merges_its_parts() {
        let spec = crate::spec::Specification::interactive();
        let v = super::super::value::Valuation::of(&spec, None);
        let bound = v.credit_bound();
        let weight = v.recency(Class::TerrainMesh, level_index(9));
        let mask = u128::from(VALUE_MASK);
        // The least time whose recency term times the bound reaches the
        // clamp.
        let recency = mask.div_ceil(bound);
        let t = Micros(u64::try_from((recency * 1_000).div_ceil(u128::from(weight))).unwrap());
        let term = super::super::value::Valuation::recency_at(t, weight);
        assert!(term * bound >= mask, "the product reaches the clamp");
        assert!(term + bound < mask, "the sum does not");
        let (a, _l) = room_of(3, &spec, t);
        let mut walk = RoomWalk::default();
        let first = a.next_room(&mut walk, |_| true).0;
        assert!(matches!(walk, RoomWalk::Merged(..)), "the walk merges");
        assert_eq!(first, room_scanned(&a, |_| true).first().copied());
        assert_eq!(room_walked(&a, |_| true), room_scanned(&a, |_| true));
    }

    /// A sorted walk counts its work: the sort's copies and the one it
    /// took on its first call; then each copy it passes, those that left
    /// the room since the sort among them, and finds the next still in it.
    #[test]
    fn a_sorted_walk_counts_its_sort_and_passes_what_left_the_room() {
        let (spec, days) = clamped();
        let (mut a, mut l) = room_of(3, &spec, days);
        let scanned = room_scanned(&a, |_| true);
        assert_eq!(scanned.len(), 3);
        let mut walk = RoomWalk::default();
        let (first, looked) = a.next_room(&mut walk, |_| true);
        assert!(matches!(walk, RoomWalk::Sorted(..)), "the walk sorts");
        assert_eq!(first, Some(scanned[0]));
        assert_eq!(looked, 3 + 1, "the three sorted and the one taken");
        a.take_gpu(scanned[1].1, &mut l);
        let (next, looked) = a.next_room(&mut walk, |_| true);
        assert_eq!(next, Some(scanned[2]), "what left the room is passed");
        assert_eq!(looked, 2, "the one passed and the one taken");
        assert_eq!(a.next_room(&mut walk, |_| true), (None, 0));
    }
}
