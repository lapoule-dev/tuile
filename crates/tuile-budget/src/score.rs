// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The score made readable
//! (`docs/explorations/budget-preload-by-expected-value.md` §2.3): its terms
//! for one resource ([`Terms`]), their aggregates per level, deadline band
//! and side ([`ScoreBoard`]), one record per decision ([`ScoreEvent`]) and
//! a periodic picture of the GPU-held set ([`HeldReport`]), each held
//! resource with why it is wanted ([`WantReason`]).
//!
//! One source: the budget fills them while it decides, and the budget
//! window, the metrics and the log records all read these, never a
//! recomputation of their own. Everything is an integer, in the decider's
//! units: `P` and the share served in [`CERTAIN`] units, `R` in µs, bytes in bytes,
//! the score in µflouz per reference byte (`crate::value::FlouzPerByte`'s
//! unit: `P × R × ref_bytes / bytes`, µs at certainty for a resource of the
//! reference size).

use crate::stats::LEVELS;
use crate::types::{Class, ResourceId};
use crate::value::CERTAIN;

/// Deadline bands of the per-level breakdowns: when the want is used —
/// now (the present view, and what no pose uses), within a quarter of a
/// second, half a second, a second, and later (the forecast's horizons).
pub const DUE_BANDS: usize = 5;

/// Labels of the deadline bands, as the metrics and the window print them.
pub const DUE_BAND_LABELS: [&str; DUE_BANDS] = ["now", "0.25s", "0.5s", "1s", "later"];

/// The band of a deadline, µs from the step ([`crate::Quantised::due`]).
pub fn due_band(due: u32) -> usize {
    match due {
        0 => 0,
        crate::priority::Quantised::NO_USE => 0,
        d if d <= 250_000 => 1,
        d if d <= 500_000 => 2,
        d if d <= 1_000_000 => 3,
        _ => 4,
    }
}

/// Why a resource is wanted, as the reports say it: the pose that wants
/// it, or the part of the present view's need it is. Open: a report
/// reader shows a reason it does not know as it shows any other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum WantReason {
    /// The present view draws it, waits on it in a swap, or wears it.
    Present,
    /// An ancestor of what the present view draws: its fallback chain.
    Ancestor,
    /// The pinned floor.
    Floor,
    /// A pose the camera's forecast predicts.
    Predicted,
    /// A pose of an exact path (a film's frame, a glide, a replay).
    Exact,
    /// The reachable floor's synthetic pose.
    Reachable,
    /// Resident content refreshed for a new epoch.
    Refresh,
}

impl WantReason {
    /// Every reason, in code order.
    pub const ALL: [WantReason; 7] = [
        WantReason::Present,
        WantReason::Ancestor,
        WantReason::Floor,
        WantReason::Predicted,
        WantReason::Exact,
        WantReason::Reachable,
        WantReason::Refresh,
    ];

    /// Its label (`reason` in a report).
    pub fn label(self) -> &'static str {
        match self {
            WantReason::Present => "present",
            WantReason::Ancestor => "ancestor",
            WantReason::Floor => "floor",
            WantReason::Predicted => "predicted",
            WantReason::Exact => "exact",
            WantReason::Reachable => "reachable",
            WantReason::Refresh => "refresh",
        }
    }

    /// Its code, for a compact record.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// The reason of `code`, if any.
    pub fn of_code(code: u8) -> Option<WantReason> {
        WantReason::ALL.get(usize::from(code)).copied()
    }

    /// The reason of a want of urgency `u`, its uses' earliest kind `kind`
    /// (a candidate's or an ancestor's some pose uses).
    pub fn of(u: crate::priority::Urgency, kind: Option<crate::need::UseKind>) -> WantReason {
        use crate::need::UseKind;
        use crate::priority::Urgency;
        match u {
            Urgency::Floor => WantReason::Floor,
            Urgency::Hole | Urgency::Blocker | Urgency::Drape => WantReason::Present,
            Urgency::Ancestor => WantReason::Ancestor,
            Urgency::Refresh => WantReason::Refresh,
            Urgency::Candidate => match kind {
                Some(UseKind::Exact) => WantReason::Exact,
                Some(UseKind::Reachable) => WantReason::Reachable,
                Some(UseKind::Predicted) | None => WantReason::Predicted,
            },
        }
    }
}

/// Which side of the decider a number is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    /// A preload started (the value band's anticipation).
    Preload,
    /// A GPU copy evicted.
    Evict,
    /// A GPU copy held.
    Held,
    /// A decoded (RAM) copy released.
    Decoded,
}

impl Side {
    /// Every side, in index order.
    pub const ALL: [Side; 4] = [Side::Preload, Side::Evict, Side::Held, Side::Decoded];

    /// Its label (`side` in telemetry).
    pub fn label(self) -> &'static str {
        match self {
            Side::Preload => "preload",
            Side::Evict => "evict",
            Side::Held => "held",
            Side::Decoded => "decoded",
        }
    }
}

/// Sides of a breakdown.
pub const SIDES: usize = 4;

/// The terms of one resource's score.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Terms {
    /// `P`, the probability of use, its poses' uses fused, [`CERTAIN`]
    /// units.
    pub a: u32,
    /// The share of its use's window a load arriving now serves
    /// ([`crate::value::served`]), [`CERTAIN`] units: 1 for what is held.
    pub d: u32,
    /// The probability the release order weighs, [`CERTAIN`] units.
    pub p: u32,
    /// `R(tier)`: the restore cost, µs.
    pub r_us: u64,
    /// `bytes(t)`: the GPU copy's bytes (a load's: the reference size).
    pub bytes: u64,
    /// `P × R × ref_bytes / bytes`, µflouz per reference byte.
    pub score: u64,
}

impl Terms {
    /// The terms of a resource of probability `p` (`a`, served `d`), restored in `r_us`,
    /// of `bytes` (floored at `ref_bytes / 16`, as the release key does).
    pub fn new(a: u32, d: u32, p: u32, r_us: u64, bytes: u64, ref_bytes: u64) -> Self {
        let size = bytes.max(ref_bytes / 16).max(1);
        let score = u128::from(p.min(CERTAIN)) * u128::from(r_us) * u128::from(ref_bytes)
            / (u128::from(CERTAIN) * u128::from(size));
        Terms {
            a,
            d,
            p,
            r_us,
            bytes,
            score: u64::try_from(score).unwrap_or(u64::MAX),
        }
    }
}

/// Buckets of the score histograms: bucket `i` counts scores in
/// `[2^(i-1), 2^i)` µflouz per reference byte (bucket 0: under 1; the
/// last: the rest).
pub const SCORE_BUCKETS: usize = 24;

/// The bucket of a score.
pub fn score_bucket(score: u64) -> usize {
    let b = 64 - score.leading_zeros() as usize;
    b.min(SCORE_BUCKETS - 1)
}

/// The 10th, 50th and 90th percentiles of a cell's scores, from its
/// histogram ([`SCORE_BUCKETS`], doubling): each the lower bound of the
/// bucket it falls in — no sort, deterministic. `None` for an empty cell.
pub fn quantiles(c: &Cell) -> Option<[u64; 3]> {
    let total: u64 = c.histogram.iter().map(|n| u64::from(*n)).sum();
    if total == 0 {
        return None;
    }
    let at = |q: u64| {
        let rank = (total * q).div_ceil(100).max(1);
        let mut seen = 0u64;
        for (i, n) in c.histogram.iter().enumerate() {
            seen += u64::from(*n);
            if seen >= rank {
                return if i == 0 { 0 } else { 1u64 << (i - 1) };
            }
        }
        0
    };
    Some([at(10), at(50), at(90)])
}

/// The count, sum, least and greatest of one term over a cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Agg {
    /// Values summed.
    pub sum: u64,
    /// The least, when the cell counts any.
    pub min: u64,
    /// The greatest.
    pub max: u64,
}

impl Agg {
    fn put(&mut self, v: u64, first: bool) {
        self.sum = self.sum.saturating_add(v);
        self.min = if first { v } else { self.min.min(v) };
        self.max = self.max.max(v);
    }
}

/// One cell of a [`ScoreBoard`]: the resources of one level, deadline band
/// and side, and their terms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cell {
    /// Resources counted.
    pub count: u32,
    /// The score and each term.
    pub score: Agg,
    pub a: Agg,
    pub d: Agg,
    pub r_us: Agg,
    pub bytes: Agg,
    /// The scores, [`SCORE_BUCKETS`].
    pub histogram: [u32; SCORE_BUCKETS],
}

/// The terms a [`Cell`] aggregates, in [`Cell::term`]'s order, as the
/// metrics label them (`term`): the score in µflouz per reference byte,
/// `P` and the share served in [`CERTAIN`] units, `R` in µs, the bytes in
/// bytes.
pub const TERM_LABELS: [&str; 5] = ["score", "p", "served", "r_us", "bytes"];

impl Cell {
    /// The aggregate of term `i` of [`TERM_LABELS`].
    pub fn term(&self, i: usize) -> &Agg {
        match i {
            0 => &self.score,
            1 => &self.a,
            2 => &self.d,
            3 => &self.r_us,
            _ => &self.bytes,
        }
    }

    /// Counts `t`.
    pub fn put(&mut self, t: &Terms) {
        let first = self.count == 0;
        self.count = self.count.saturating_add(1);
        self.score.put(t.score, first);
        self.a.put(u64::from(t.a), first);
        self.d.put(u64::from(t.d), first);
        self.r_us.put(t.r_us, first);
        self.bytes.put(t.bytes, first);
        self.histogram[score_bucket(t.score)] += 1;
    }

    /// Adds `o` (a cumulative view).
    pub fn add(&mut self, o: &Cell) {
        if o.count == 0 {
            return;
        }
        let first = self.count == 0;
        let both = |a: &mut Agg, b: &Agg| {
            a.sum = a.sum.saturating_add(b.sum);
            a.min = if first { b.min } else { a.min.min(b.min) };
            a.max = a.max.max(b.max);
        };
        both(&mut self.score, &o.score);
        both(&mut self.a, &o.a);
        both(&mut self.d, &o.d);
        both(&mut self.r_us, &o.r_us);
        both(&mut self.bytes, &o.bytes);
        for (h, x) in self.histogram.iter_mut().zip(o.histogram) {
            *h = h.saturating_add(x);
        }
        self.count = self.count.saturating_add(o.count);
    }
}

/// The score's aggregates by level ([`crate::stats::level_index`]),
/// deadline band and side: every class together. Boxed in the statistics,
/// as it is large.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScoreBoard {
    cells: Vec<Cell>,
}

impl Default for ScoreBoard {
    fn default() -> Self {
        ScoreBoard {
            cells: vec![Cell::default(); LEVELS * DUE_BANDS * SIDES],
        }
    }
}

impl ScoreBoard {
    fn i(level: usize, band: usize, side: Side) -> usize {
        (level.min(LEVELS - 1) * DUE_BANDS + band.min(DUE_BANDS - 1)) * SIDES
            + side as usize
    }

    /// The cell of `level` (index), `band`, `side`.
    pub fn cell(&self, level: usize, band: usize, side: Side) -> &Cell {
        &self.cells[Self::i(level, band, side)]
    }

    /// Counts `t` in its cell.
    pub fn put(&mut self, level: usize, band: usize, side: Side, t: &Terms) {
        self.cells[Self::i(level, band, side)].put(t);
    }

    /// Adds every cell of `o` of `side` (a cumulative view).
    pub fn add_side(&mut self, o: &ScoreBoard, side: Side) {
        for level in 0..LEVELS {
            for band in 0..DUE_BANDS {
                let i = Self::i(level, band, side);
                let c = o.cells[i];
                self.cells[i].add(&c);
            }
        }
    }

    /// Empties the cells of `side`.
    pub fn clear_side(&mut self, side: Side) {
        for level in 0..LEVELS {
            for band in 0..DUE_BANDS {
                self.cells[Self::i(level, band, side)] = Cell::default();
            }
        }
    }

    /// Whether it counts nothing.
    pub fn is_empty(&self) -> bool {
        self.cells.iter().all(|c| c.count == 0)
    }

    /// Every non-empty cell: level index, band, side, cell.
    pub fn cells(&self) -> impl Iterator<Item = (usize, usize, Side, &Cell)> + '_ {
        (0..LEVELS).flat_map(move |l| {
            (0..DUE_BANDS).flat_map(move |b| {
                Side::ALL.into_iter().filter_map(move |s| {
                    let c = self.cell(l, b, s);
                    (c.count > 0).then_some((l, b, s, c))
                })
            })
        })
    }
}

/// Why a decision was taken, as the log records say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// A preload started with a free slot.
    Preload,
    /// Room made for a delivery of more value.
    Admission,
    /// A preload displaced by one worth more than it by the margin.
    Swap,
    /// The sweep down to the headroom under the target.
    Sweep,
    /// A copy no longer wanted, its probability under the floor value.
    BelowFloorValue,
    /// The sweep, under a memory signal.
    Pressure,
    /// What the sweep takes to bring a class (or the pool) back within its
    /// target, and what I2 takes when a member's target shrinks under its
    /// unprotected bytes: past the proactive sweep's law (`sweep`).
    Fit,
    /// What an epoch's change left behind.
    Recycled,
}

impl Reason {
    /// Its label (`reason` in a log record).
    pub fn label(self) -> &'static str {
        match self {
            Reason::Preload => "preload",
            Reason::Admission => "admission",
            Reason::Swap => "swap",
            Reason::Sweep => "headroom",
            Reason::BelowFloorValue => "below_floor_value",
            Reason::Pressure => "pressure",
            Reason::Fit => "fit_target",
            Reason::Recycled => "recycled",
        }
    }
}

/// One decision with its score: a preload started or a GPU copy evicted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScoreEvent {
    /// The resource.
    pub resource: ResourceId,
    /// Its class.
    pub class: Class,
    /// Its tile's level.
    pub level: u32,
    /// Its deadline band.
    pub band: u8,
    /// The side.
    pub side: Side,
    /// Why.
    pub reason: Reason,
    /// Its terms.
    pub terms: Terms,
}

/// One GPU-held resource in a [`HeldReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeldTile {
    /// The resource.
    pub resource: ResourceId,
    /// Its class.
    pub class: Class,
    /// Its tile's level.
    pub level: u32,
    /// Its deadline band.
    pub band: u8,
    /// Its terms.
    pub terms: Terms,
    /// What it was last: drawn or in a swap (`kept`), wanted, or left.
    pub state: HeldState,
    /// Why it was last wanted (`None`: never this session). A copy left
    /// over says why it was wanted before it left.
    pub why: Option<WantReason>,
}

/// What a held resource was at the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HeldState {
    /// The floor: never released.
    Floor,
    /// Drawn or in a swap: never released.
    Kept,
    /// Wanted this step: the present need or a preload.
    Wanted,
    /// No longer wanted: released first, by its key.
    Left,
}

impl HeldState {
    /// Its label.
    pub fn label(self) -> &'static str {
        match self {
            HeldState::Floor => "floor",
            HeldState::Kept => "kept",
            HeldState::Wanted => "wanted",
            HeldState::Left => "left",
        }
    }
}

/// What a resource of the reservoir view is, drawn-first: the state
/// the preload view colours it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReservoirState {
    /// Held on the GPU and drawn.
    Drawn,
    /// Held, the floor: never released.
    Floor,
    /// Held, in a swap the view waits on: never released.
    Kept,
    /// Held, not drawn, wanted this step (a preload, an ancestor).
    Wanted,
    /// Held, no longer wanted: released first, by its score.
    Left,
    /// Not held, a load or a transit in flight.
    InFlight,
    /// Not held, wanted, not started: queued or waiting for a slot.
    Queued,
    /// Not held, wanted on screen and not drawable: a hole.
    Hole,
}

impl ReservoirState {
    /// Every state, drawn first.
    pub const ALL: [ReservoirState; 8] = [
        ReservoirState::Drawn,
        ReservoirState::Floor,
        ReservoirState::Kept,
        ReservoirState::Wanted,
        ReservoirState::Left,
        ReservoirState::InFlight,
        ReservoirState::Queued,
        ReservoirState::Hole,
    ];

    /// Its label.
    pub fn label(self) -> &'static str {
        match self {
            ReservoirState::Drawn => "drawn",
            ReservoirState::Floor => "floor",
            ReservoirState::Kept => "kept",
            ReservoirState::Wanted => "held, wanted",
            ReservoirState::Left => "held, left",
            ReservoirState::InFlight => "in flight",
            ReservoirState::Queued => "queued",
            ReservoirState::Hole => "missing (hole)",
        }
    }
}

/// One resource of the reservoir view ([`HeldReport::reservoir`]): where
/// it is (its resource's tile), what it is, its score's terms as the
/// decider holds them, and why the budget wants it, if it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReservoirTile {
    /// The resource.
    pub resource: ResourceId,
    /// Its class.
    pub class: Class,
    /// Its tile's level.
    pub level: u32,
    /// Its deadline band ([`DUE_BANDS`]).
    pub band: u8,
    /// Its terms (a resource not held: as if it were, at the reference
    /// size).
    pub terms: Terms,
    /// What it is.
    pub state: ReservoirState,
    /// Why the budget wants it, if it does or did ([`WantReason`]).
    pub why: Option<WantReason>,
    /// Why the budget holds or wants it: an open category label the view
    /// shows as published (a [`WantReason`]'s label, "left over",
    /// "unranked", and whatever else the budget names). Empty when the
    /// tile is drawn. A view must not rely on the set of names.
    pub reason: &'static str,
}

impl ReservoirTile {
    /// The category label of a tile in `state` that the budget wants for
    /// `why` (if it does).
    pub fn reason_of(state: ReservoirState, why: Option<WantReason>) -> &'static str {
        match (state, why) {
            (ReservoirState::Drawn, _) => "",
            (ReservoirState::Floor, _) => WantReason::Floor.label(),
            (ReservoirState::Left, _) => "left over",
            (_, Some(w)) => w.label(),
            (_, None) => "unranked",
        }
    }
}

/// The most resources [`HeldReport::reservoir`] lists.
pub const RESERVOIR_LISTED: usize = 16_384;

/// How many held resources a [`HeldReport`] lists at each end of the
/// score order.
pub const HELD_LISTED: usize = 32;

/// The GPU-held set as the release order sees it: its aggregates by level
/// and band (side [`Side::Held`] of `board`), and the [`HELD_LISTED`]
/// lowest and highest scored resources outside the floor (the next to go,
/// and the last).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct HeldReport {
    /// The step it was taken at.
    pub step: u64,
    /// The aggregates.
    pub board: ScoreBoard,
    /// The lowest scores, lowest first.
    pub lowest: Vec<HeldTile>,
    /// The highest scores, highest first.
    pub highest: Vec<HeldTile>,
    /// Every resource the reservoir view shows (held, in flight, wanted),
    /// at most [`RESERVOIR_LISTED`]; empty unless asked for
    /// ([`crate::Budget::reservoir_report`]).
    pub reservoir: Vec<ReservoirTile>,
}

/// The parameters of the score in force, for the window's header and the
/// `tuile_budget_param` gauges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ScoreParams {
    /// The horizon `H` a use's window lasts, ms.
    pub horizon_ms: u32,
    /// The reachable floor's gap `G`, levels.
    pub reach_gap_levels: u32,
    /// The margin `m`, ‰.
    pub margin_permille: u32,
    /// The floor's last level, if any.
    pub floor_level: Option<u32>,
    /// The share of each class's network slots preloads may hold, ‰.
    pub preload_slots_permille: u32,
    /// The room kept free under each target, ‰.
    pub headroom_permille: u32,
    /// The probability under which a copy no longer wanted goes, ‰.
    pub floor_value_permille: u32,
    /// `R` per tier in force, µs, in [`RESTORE_TIERS`]' order: measured
    /// where the tier has samples, the specification's otherwise.
    pub restore_us: [u64; 4],
    /// Whether each tier's `R` is measured.
    pub restore_measured: [bool; 4],
}

/// The tiers of [`ScoreParams::restore_us`], as `restore_cost_seconds`
/// labels them (`tier`).
pub const RESTORE_TIERS: [&str; 4] = ["decoded", "stored", "http_cache", "network"];

impl ScoreParams {
    /// `name=value` pairs, as the gauges and the header print them.
    pub fn pairs(&self) -> [(&'static str, i64); 7] {
        let opt = |v: Option<u32>| v.map_or(-1, i64::from);
        [
            ("horizon_ms", i64::from(self.horizon_ms)),
            ("reach_gap_levels", i64::from(self.reach_gap_levels)),
            ("margin_permille", i64::from(self.margin_permille)),
            ("floor_level", opt(self.floor_level)),
            (
                "preload_slots_permille",
                i64::from(self.preload_slots_permille),
            ),
            ("headroom_permille", i64::from(self.headroom_permille)),
            ("floor_value_permille", i64::from(self.floor_value_permille)),
        ]
    }

    /// `R` per tier, one line: milliseconds, `*` where measured.
    pub fn restore_line(&self) -> String {
        let parts: Vec<String> = RESTORE_TIERS
            .iter()
            .zip(self.restore_us)
            .zip(self.restore_measured)
            .map(|((t, us), m)| {
                format!(
                    "{t} {:.1} ms{}",
                    us as f64 / 1000.0,
                    if m { "*" } else { "" }
                )
            })
            .collect();
        format!("R(tier): {} (* measured)", parts.join(", "))
    }

    /// The formula with its numbers, one line.
    pub fn formula(&self) -> String {
        let floor = self
            .floor_level
            .map_or_else(|| "none".to_owned(), |f| format!("≤{f}"));
        format!(
            "load = P·w·H·served, P=1−Π(1−Pj) over the poses · held = P·R/bytes · H={} ms · reachable floor G={} · m={}% · floor {} · preload ≤{}% slots · headroom {:.1}% · floor value P<{:.3}",
            self.horizon_ms,
            self.reach_gap_levels,
            self.margin_permille / 10,
            floor,
            self.preload_slots_permille / 10,
            f64::from(self.headroom_permille) / 10.0,
            f64::from(self.floor_value_permille) / 1000.0,
        )
    }
}

/// One step's score numbers carried in its statistics: preloads in flight
/// and evictions by level and band, and the parameters in force. The
/// decisions themselves, each with its terms, are
/// [`crate::Decisions::scores`]; the held set is [`crate::Budget::held_report`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScoreStats {
    /// Preloads in flight after the step, by level and band.
    pub preload_in_flight: [[u32; DUE_BANDS]; LEVELS],
    /// This step's GPU evictions by level and band.
    pub evictions: [[u32; DUE_BANDS]; LEVELS],
    /// The parameters in force.
    pub params: ScoreParams,
    /// Places set this step (a want's probability or band read again: the
    /// wants the need named), and of them the re-keys of the persistent
    /// release index (a filed resource whose probability moved), each
    /// O(log N): bounded by what the step named, never by what is held.
    pub places: u32,
    pub rekeys: u32,
    /// The dynamic headroom after the step, bytes.
    pub headroom_bytes: u64,
    /// This step's releases, GPU and decoded, by reason
    /// ([`RELEASE_REASONS`]), level and band.
    pub released: [[[u32; DUE_BANDS]; LEVELS]; 3],
}

/// The reasons of [`ScoreStats::released`]: the headroom's sweep (and a
/// memory signal's), the floor value, room made for a delivery or for a
/// shrunk target (I2's fit).
pub const RELEASE_REASONS: [&str; 3] = ["headroom", "below_floor_value", "make_room"];

/// The [`RELEASE_REASONS`] index of `r`; `None` for an epoch's recycling.
pub fn release_reason(r: Reason) -> Option<usize> {
    match r {
        Reason::Sweep | Reason::Pressure => Some(0),
        Reason::BelowFloorValue => Some(1),
        Reason::Admission | Reason::Swap | Reason::Fit => Some(2),
        Reason::Preload | Reason::Recycled => None,
    }
}

impl Default for ScoreStats {
    fn default() -> Self {
        ScoreStats {
            preload_in_flight: [[0; DUE_BANDS]; LEVELS],
            evictions: [[0; DUE_BANDS]; LEVELS],
            params: ScoreParams::default(),
            places: 0,
            rekeys: 0,
            headroom_bytes: 0,
            released: [[[0; DUE_BANDS]; LEVELS]; 3],
        }
    }
}

/// Builds a [`ScoreBoard`] of decisions: their sides' cells.
pub fn board_of(events: &[ScoreEvent], into: &mut ScoreBoard) {
    for e in events {
        into.put(
            crate::stats::level_index(e.level),
            usize::from(e.band),
            e.side,
            &e.terms,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_and_buckets() {
        assert_eq!(due_band(0), 0);
        assert_eq!(due_band(250_000), 1);
        assert_eq!(due_band(250_001), 2);
        assert_eq!(due_band(1_000_000), 3);
        assert_eq!(due_band(2_000_000), 4);
        assert_eq!(due_band(crate::priority::Quantised::NO_USE), 0);
        for r in WantReason::ALL {
            assert_eq!(WantReason::of_code(r.code()), Some(r));
        }
        assert_eq!(score_bucket(0), 0);
        assert_eq!(score_bucket(1), 1);
        assert_eq!(score_bucket(u64::MAX), SCORE_BUCKETS - 1);
    }

    /// Quantiles from the histogram: the lower bound of the bucket each
    /// rank falls in.
    #[test]
    fn quantiles_read_the_histogram() {
        let mut c = Cell::default();
        assert_eq!(quantiles(&c), None);
        for score in [1u64, 3, 3, 3, 3, 3, 3, 3, 3, 1_000] {
            c.put(&Terms {
                score,
                ..Terms::default()
            });
        }
        // 1 in [1, 2), the 3s in [2, 4), 1 000 in [512, 1 024).
        assert_eq!(quantiles(&c), Some([1, 2, 2]));
        c.put(&Terms {
            score: 1_000,
            ..Terms::default()
        });
        let [_, _, p90] = quantiles(&c).unwrap_or_default();
        assert_eq!(
            p90, 512,
            "two of eleven at 1 000: the 90th (the 10th of 11) is one of them"
        );
    }

    #[test]
    fn a_cell_sums_its_terms() {
        let mut c = Cell::default();
        c.put(&Terms::new(
            CERTAIN,
            CERTAIN,
            CERTAIN,
            150_000,
            256 << 10,
            256 << 10,
        ));
        c.put(&Terms::new(
            CERTAIN / 2,
            CERTAIN,
            CERTAIN / 2,
            150_000,
            256 << 10,
            256 << 10,
        ));
        assert_eq!(c.count, 2);
        assert_eq!(c.score.max, 150_000);
        assert_eq!(c.score.min, 75_000);
        assert_eq!(c.score.sum, 225_000);
        let mut d = Cell::default();
        d.add(&c);
        d.add(&c);
        assert_eq!(d.count, 4);
        assert_eq!(d.score.min, 75_000);
    }
}
