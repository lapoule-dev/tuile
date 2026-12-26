// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Request priority: an integer lexicographic key, total and deterministic.
//!
//! 1. the urgency tier;
//! 2. the score (higher first): SSE excess weighted by centrality, plus an
//!    age bonus against starvation and a cover bonus for a coarse tile that
//!    many waiting tiles fall back on;
//! 3. the residency tier (cheaper first: it closes a hole sooner);
//! 4. the resource id.
//!
//! No float is compared: [`Need`]'s floats are quantised once.

use std::cmp::Reverse;

use super::need::Need;
use super::tier::Tier;
use super::types::{Micros, ResourceId, TileId};

/// The urgency tiers, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Urgency {
    /// The pinned coarse floor: global coverage.
    Floor,
    /// A tile wanted on screen that is not drawable: it shows a fallback
    /// (coarser ancestor, or finer descendants kept on a zoom-out). Its
    /// absence forces either blur or over-detail.
    Hole,
    /// A child a held parent waits on before it can refine.
    Blocker,
    /// The drape a drawn tile needs, when the one it wears is not it.
    Drape,
    /// The sea of a drape a drawn tile wears or stands in with
    /// ([`Class::Sea`](crate::Class::Sea)): optional, so after the present
    /// need's other loads and with anticipation, never taking another's
    /// place.
    Sea,
    /// A candidate of a pose beyond the present one: what a prediction,
    /// an exact path or the reachable floor wants and the present view
    /// does not list.
    Candidate,
    /// A preloaded ancestor.
    Ancestor,
    /// Resident content whose upstream epoch changed: refreshed with free
    /// slots and budget only, never preempting, new before old.
    Refresh,
}

/// A need's floats, quantised once at the boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Quantised {
    /// SSE excess in thousandths, clamped to ±16 000.
    pub sse_excess: i32,
    /// Centrality in thousandths, `0..=1000`.
    pub centrality: i32,
    /// Distance in whole metres.
    pub distance: u32,
    /// Whether any input float was not finite (it then counts as zero).
    pub rejected: bool,
    /// The probability some pose beyond the present one uses the tile,
    /// its uses fused ([`super::need::fuse`]), [`crate::CERTAIN`] units; 0
    /// for a tile no such pose wants.
    pub p_use: u16,
    /// The earliest of those uses' deadlines, µs from the step (an hour
    /// and more saturates); [`Quantised::NO_USE`] for none.
    pub due: u32,
    /// The kind of the pose of the earliest use, when some pose uses it.
    pub use_kind: Option<super::need::UseKind>,
}

impl Quantised {
    /// [`Quantised::due`] of a need no pose beyond the present one uses.
    pub const NO_USE: u32 = u32::MAX;

    /// Whether a pose beyond the present one uses the tile.
    pub fn used(&self) -> bool {
        self.due != Quantised::NO_USE
    }
}

impl Default for Quantised {
    fn default() -> Self {
        Quantised {
            sse_excess: 0,
            centrality: 0,
            distance: 0,
            rejected: false,
            p_use: 0,
            due: Quantised::NO_USE,
            use_kind: None,
        }
    }
}

impl Quantised {
    /// Quantises a need's floats.
    // The float to integer casts are the quantisation itself, each clamped
    // into its integer's range first.
    #[allow(clippy::cast_possible_truncation)]
    pub fn of(need: &Need) -> Self {
        let mut rejected = false;
        let mut finite = |v: f32| {
            if v.is_finite() {
                v
            } else {
                rejected = true;
                0.0
            }
        };
        let sse = finite(need.sse_excess);
        let centrality = finite(need.centrality);
        let distance = finite(need.distance);
        let (p_use, due) = match super::need::fuse(&need.uses) {
            Some((p, d)) => (
                u16::try_from(p).unwrap_or(u16::MAX),
                u32::try_from(d.0)
                    .unwrap_or(Quantised::NO_USE - 1)
                    .min(Quantised::NO_USE - 1),
            ),
            None => (0, Quantised::NO_USE),
        };
        Quantised {
            p_use,
            due,
            use_kind: need.uses.first().map(|u| u.kind),
            sse_excess: (sse.clamp(-16.0, 16.0) * 1000.0).round() as i32,
            centrality: (centrality.clamp(0.0, 1.0) * 1000.0).round() as i32,
            distance: distance.clamp(0.0, u32::MAX as f32) as u32,
            rejected,
        }
    }
}

/// The score within an urgency tier: higher is more urgent.
///
/// `sse_excess × w(centrality) + age_bonus + cover_bonus`, in integers:
/// `w` the screen weight (`value::centre_weight`, an edge losing
/// `centre_permille` ‰ of the centre's), the age bonus grows linearly to
/// 1000 over `age_full`, the cover bonus is 250 per waiting descendant,
/// capped at 4000.
pub fn score(
    q: Quantised,
    waited: Micros,
    age_full: Micros,
    waiting_descendants: u32,
    centre_permille: u32,
) -> i64 {
    let w = super::value::centre_weight(centre_permille, q.centrality);
    let sse = i64::from(q.sse_excess) * i64::try_from(w).unwrap_or(1_000) / 1000;
    let age = if age_full.0 == 0 {
        1000
    } else {
        // At most 1000: `waited` is capped at `age_full`.
        i64::try_from(u128::from(waited.0.min(age_full.0)) * 1000 / u128::from(age_full.0))
            .unwrap_or(1000)
    };
    let cover = (i64::from(waiting_descendants) * 250).min(4000);
    sse + age + cover
}

/// What a load's place in the order is fixed by before any value: the
/// absolute laws' bands (`docs/explorations/budget-eviction-prefetch-spec.md`
/// §1b, §2.1) — the floor, then coverage (a hole: law 1), then a swap's
/// blockers — and below them one band ordered by the decider's value
/// alone, the present need and anticipation together (the present need
/// ranks first there by its probability, not by a tier).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Precedence {
    /// The pinned floor (law 2, coverage first).
    Floor,
    /// A wanted tile not drawable (law 1).
    Coverage,
    /// A child a held parent waits on (law 1, a swap completes).
    Swap,
    /// The present need's other loads (a drawn tile's drape), by value.
    Value,
    /// Anticipation — the poses' candidates, the preloaded ancestors, a refresh — by
    /// value, after the present need whatever its value (the law "the
    /// present need before anticipation",
    /// `docs/explorations/budget-progressive-coarse-preload.md` §3).
    Anticipation,
}

impl Precedence {
    /// The band of `u`.
    pub fn of(u: Urgency) -> Self {
        match u {
            Urgency::Floor => Precedence::Floor,
            Urgency::Hole => Precedence::Coverage,
            Urgency::Blocker => Precedence::Swap,
            Urgency::Drape => Precedence::Value,
            Urgency::Sea | Urgency::Candidate | Urgency::Ancestor | Urgency::Refresh => {
                Precedence::Anticipation
            }
        }
    }
}

/// The full priority key; smaller sorts first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PriorityKey {
    /// The absolute laws' band.
    pub precedence: Precedence,
    /// The score, reversed so that higher sorts first: in the
    /// [`Precedence::Value`] band, the load's gain in flouz
    /// (`value::load_gain`); above it, the need's score.
    pub score: Reverse<i64>,
    /// The urgency tier: what the want is (a tie-break here; the
    /// admission rules read it).
    pub urgency: Urgency,
    /// The residency tier, cheaper first.
    pub tier: Tier,
    /// The final tie-break.
    pub resource: ResourceId,
}

impl PriorityKey {
    /// The keys every key lies between: the ends of a range over them.
    pub(crate) const FIRST: PriorityKey = PriorityKey {
        precedence: Precedence::Floor,
        score: Reverse(i64::MAX),
        urgency: Urgency::Floor,
        tier: Tier::Gpu,
        resource: ResourceId::Mesh(TileId(0)),
    };
    pub(crate) const LAST: PriorityKey = PriorityKey {
        precedence: Precedence::Anticipation,
        score: Reverse(i64::MIN),
        urgency: Urgency::Refresh,
        tier: Tier::Remote,
        resource: ResourceId::last_of(TileId(u64::MAX)),
    };
}
