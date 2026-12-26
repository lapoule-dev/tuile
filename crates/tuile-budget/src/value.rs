// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The decider's one currency (`docs/explorations/budget-eviction-prefetch-spec.md`
//! §1b, laws 6, 7 and 9): what a resource is worth, from the specification
//! in force, in integers.
//!
//! - [`Valuation`]: the specification's terms tabulated per class, level
//!   and copies held, so the arena's held-side index reads a resource's
//!   value without evaluating predicates; the restore-cost credit of
//!   GreedyDual-Size (the tier a release sends it back to, per byte).
//! - [`deficit_due`]: when a drawn tile's own level, a level or more from
//!   the one it wears, becomes worth its restore cost with the margin.
//!
//! The currency is the **flouz** (spec §1b): one level of detail gained
//! over one screen pixel for one step — px·lvl·step. [`Flouz`] and
//! [`FlouzPerByte`] carry it; a time is a [`Micros`] and never a value.
//!
//! Nothing here reads a clock or a global: every input is a parameter.

use crate::priority::Quantised;
use crate::priority::Urgency;
use crate::spec::{Facts, Specification, Term};
use crate::state::Held;
use crate::stats::LEVELS;
use crate::tier::Tier;
use crate::types::{Bytes, Class, Micros, PerClass, TileId};

/// An amount of the currency, in millionths of a flouz (µflouz): px·lvl·µs
/// at one level over one pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Flouz(pub u64);

impl Flouz {
    /// What releasing a resource loses (spec §1b): the quality missing
    /// while it comes back — `P × Δq × w × T_restore` — here at `P` = 1, one
    /// level over `pixels`, for the restore time `restore`. The restore cost
    /// is in the numerator: what is dear to restore is worth more held.
    pub fn loss(pixels: u64, levels: u64, restore: Micros) -> Flouz {
        Flouz(pixels.saturating_mul(levels).saturating_mul(restore.0))
    }
}

/// The currency per byte held, in a fixed-point scale of the specification
/// — `ref_bytes / ref_pixels` µflouz per byte, one unit per µs of recency
/// for a resource of the reference size: the release order compares only
/// values of one specification, so the scale is the same on both sides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FlouzPerByte(pub u64);

/// The specification's terms of a held resource's value, tabulated for the
/// arena's key (`Specification` evaluated once per class, level and copies
/// held, not per key): what the key reads of the specification, so a key
/// filed is the key found as long as the table stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Valuation {
    /// Levels up to this are the coarse band.
    coarse_through: u32,
    /// The restore-cost credit, µs for a resource of `ref_bytes`, by class,
    /// level (`level_index`) and copies held: what releasing it would cost
    /// to undo (GreedyDual-Size's credit).
    credit: PerClass<[[u32; 3]; LEVELS]>,
    /// The recency weight, ‰, by class and level.
    recency: PerClass<[u32; LEVELS]>,
    /// The size the credit is given for.
    ref_bytes: u64,
}

impl Default for Valuation {
    /// Recency alone, no credit, no coarse band: least recently needed
    /// first.
    fn default() -> Self {
        Valuation {
            coarse_through: 0,
            credit: PerClass::splat([[0; 3]; LEVELS]),
            recency: PerClass::splat([1_000; LEVELS]),
            ref_bytes: 1,
        }
    }
}

impl Valuation {
    /// The table of `spec`, for a floor ending at `pinned`.
    pub fn of(spec: &crate::spec::Specification, pinned: Option<u32>) -> Self {
        use crate::spec::{Facts, Term};
        let mut v = Valuation {
            coarse_through: spec.params.coarse_through,
            ref_bytes: spec.params.ref_bytes.0.max(1),
            ..Valuation::default()
        };
        for class in Class::ALL {
            for at in 0..LEVELS {
                let level = u32::try_from(at).unwrap_or(u32::MAX);
                let band = spec.band(class, level, pinned);
                let facts = |tier| Facts {
                    class,
                    level,
                    tier,
                    band,
                    membership: None,
                    predicted: false,
                };
                v.recency[class][at] = spec.weight(Term::Recency, &facts(Tier::Remote));
                for h in Held::ALL {
                    // Releasing the GPU copy of one held twice demotes it to
                    // its decoded copy; any other release sends it back to
                    // the network.
                    let tier = match h {
                        Held::Both => Tier::Decoded,
                        Held::Gpu | Held::Cpu => Tier::Remote,
                    };
                    let w = u64::from(spec.weight(Term::RestoreCost, &facts(tier)));
                    // The loss of a release, one level over one pixel
                    // (the reference size's), in µflouz.
                    let cost = Flouz::loss(1, 1, spec.params.restore.of(tier)).0;
                    v.credit[class][at][h.i()] =
                        u32::try_from(cost.saturating_mul(w) / 1_000).unwrap_or(u32::MAX);
                }
            }
        }
        v
    }
}

impl Valuation {
    /// `R`: the restore-cost credit of a resource of `class` at level
    /// index `at` holding `held`, µs for a resource of the reference size.
    pub fn credit(&self, class: Class, at: usize, held: Held) -> u32 {
        self.credit[class][at][held.i()]
    }

    /// The size the credit is given for.
    pub fn ref_bytes(&self) -> u64 {
        self.ref_bytes
    }

    /// Whether `level` is of the coarse band.
    pub fn coarse(&self, level: u32) -> bool {
        level <= self.coarse_through
    }

    /// The recency weight, ‰, of `class` at level index `at`: what the
    /// key adds per µs of a resource's time.
    pub fn recency(&self, class: Class, at: usize) -> u32 {
        self.recency[class][at]
    }

    /// A bound on the credit a held resource carries: the table's largest,
    /// times the reference size over the smallest size a credit is given
    /// for ([`Self::held_value`]), a certain use.
    pub fn credit_bound(&self) -> u128 {
        let top = Class::ALL
            .into_iter()
            .flat_map(|c| self.credit[c].iter().flatten().copied())
            .max()
            .unwrap_or(0);
        let least = (self.ref_bytes / 16).max(1);
        u128::from(top) * u128::from(self.ref_bytes) / u128::from(least)
    }

    /// The recency term of a resource of weight `weight` last needed at
    /// `t`: the part of the value [`Self::held_value`] adds for its time.
    pub fn recency_at(t: Micros, weight: u32) -> u128 {
        u128::from(t.0) * u128::from(weight) / 1_000
    }

    /// The value of a held resource of `class` at level index `at`, last
    /// needed at `last_needed`, holding `held` copies of `bytes`, of
    /// probability of use `probability` ([`CERTAIN`] units): recency
    /// weighed by the specification, plus the restore-cost credit scaled by
    /// the reference size over its own (at most sixteen times) and by the
    /// probability — the progressive score `P × R / bytes`
    /// (`docs/explorations/budget-progressive-coarse-preload.md` §2) over
    /// GreedyDual-Size's `L`. Law 6: a dearer restore, a smaller resource
    /// or a likelier use is worth more per byte held.
    pub fn held_value(
        &self,
        class: Class,
        at: usize,
        last_needed: Micros,
        held: Option<(Held, Bytes)>,
        probability: u32,
    ) -> FlouzPerByte {
        let recency = Self::recency_at(last_needed, self.recency[class][at]);
        let credit = held.map_or(0, |(h, bytes)| {
            let size = bytes.0.max(self.ref_bytes / 16).max(1);
            u128::from(self.credit[class][at][h.i()])
                * u128::from(self.ref_bytes)
                * u128::from(probability.min(CERTAIN))
                / (u128::from(size) * u128::from(CERTAIN))
        });
        FlouzPerByte(u64::try_from(recency.saturating_add(credit)).unwrap_or(u64::MAX))
    }
}

/// Certainty, the scale of a probability of use: a probability `p` is
/// `p × CERTAIN`. A multiple of 1 000, so a probability in thousandths is
/// exact on it; 2¹⁵ halvings of it reach one unit.
pub const CERTAIN: u32 = 32_000;

/// A want's probability of use, in [`CERTAIN`] units
/// (`docs/explorations/budget-preload-by-expected-value.md` §2.3, §7bis.4):
///
/// - the present view's wants (the floor, a hole, a blocker, a drawn
///   tile's drape) are certain;
/// - a pose's candidate is worth its uses fused, `1 − Π(1 − Pⱼ)`
///   ([`crate::need::fuse`]): an exact path's pose is certain, a predicted
///   one its weight times its field's chance, the reachable floor's certain
///   at its deadline;
/// - an ancestor of what the present view draws is its fallback chain,
///   which costs nothing to want: worth the poses' uses when some pose
///   uses it, else the specification's value floor — listed, never
///   speculated on;
/// - a refresh, a tenth (unchanged, without a measure behind it).
pub fn probability(spec: &Specification, u: Urgency, q: &Quantised) -> u32 {
    let floor = u32::from(spec.params.floor_value_permille) * (CERTAIN / 1_000);
    match u {
        Urgency::Candidate => u32::from(q.p_use).min(CERTAIN),
        Urgency::Ancestor => u32::from(q.p_use).max(floor).min(CERTAIN),
        Urgency::Refresh => 100 * (CERTAIN / 1_000),
        _ => CERTAIN,
    }
}

/// When a want is used, from the step: now for the present view's wants,
/// the earliest pose's deadline for a candidate or an ancestor some pose
/// uses.
pub fn due(u: Urgency, q: &Quantised) -> Micros {
    match u {
        Urgency::Candidate | Urgency::Ancestor if q.used() => Micros(u64::from(q.due)),
        _ => Micros::ZERO,
    }
}

/// The share of a use's window a load serves, in [`CERTAIN`] units: the
/// window opens `due` from now and lasts the specification's horizon `H`,
/// the load arrives `restore` from now, and what it misses is the part of
/// the window before it lands — `(H − (T − due)⁺)⁺ / H`. For the present
/// view (`due` = 0) it is the specification's `(H − T)⁺`; for a use far
/// enough ahead, the whole window. A step function of the latency: the
/// measured distribution (`F_c`, M1) replaces it when it is recorded.
pub fn served(spec: &Specification, restore: Micros, due: Micros) -> u32 {
    let h = spec.params.horizon.0;
    if h == 0 {
        return 0;
    }
    let late = restore.0.saturating_sub(due.0);
    let left = h.saturating_sub(late);
    u32::try_from(u128::from(left) * u128::from(CERTAIN) / u128::from(h)).unwrap_or(CERTAIN)
}

/// What loading a missing resource of the value band gains (spec §1b), in
/// flouz: its expected value `P × w × H × served` — its probability of use
/// `probability` ([`probability`], [`CERTAIN`] units), the place's screen
/// weight (‰ of the reference pixel), over the specification's horizon,
/// counted only from its arrival on ([`served`]: a slow fetch earns less, a
/// local one is preferred at equal worth, a use far ahead loses nothing to
/// the latency). One formula for the present need (`due` = 0, the spec's
/// `(H − T)⁺`) and for every pose's candidate.
pub fn load_gain(
    spec: &Specification,
    probability: u32,
    centrality: i32,
    tier: Tier,
    due: Micros,
) -> Flouz {
    let p = &spec.params;
    let screen = screen_weight(spec, centrality);
    let share = u64::from(served(spec, p.restore.of(tier), due));
    Flouz(
        u64::from(probability)
            .saturating_mul(screen)
            .saturating_mul(p.horizon.0)
            / (u64::from(CERTAIN) * 1_000)
            * share
            / u64::from(CERTAIN),
    )
}

/// The screen weight of a place of screen centrality `centrality`
/// (thousandths, `Quantised::centrality`), ‰: 1000 at the centre, `1000 −
/// centre_permille` at the half-diagonal and beyond
/// ([`super::spec::Params::centre_permille`]).
pub fn screen_weight(spec: &Specification, centrality: i32) -> u64 {
    centre_weight(u32::from(spec.params.centre_permille), centrality)
}

/// [`screen_weight`] for an edge loss of `centre_permille` ‰.
pub fn centre_weight(centre_permille: u32, centrality: i32) -> u64 {
    let c = u64::try_from(centrality.clamp(0, 1_000)).unwrap_or(0);
    let loss = u64::from(centre_permille.min(1_000));
    1_000 - loss * (1_000 - c) / 1_000
}

/// What [`deficit_due`] reads of a drawn tile.
#[derive(Clone, Copy, Debug)]
pub struct DeficitInput {
    /// The tile, for the spread of due times.
    pub tile: TileId,
    /// Its centrality, thousandths (`Quantised::centrality`).
    pub centrality: i32,
    /// Levels between the drape worn and the level needed.
    pub gap: u32,
    /// Whether the drape worn is finer than the level needed: a gap that
    /// costs colour consistency, not detail, weighed
    /// the specification's `finer_gap_permille` of an under-need gap.
    pub finer: bool,
    /// When the tile's need last changed.
    pub since: Micros,
    /// The facts a predicate reads (membership, band).
    pub facts: Facts,
}

/// When tile `d.tile`'s own drape becomes worth loading while it wears one
/// `d.gap` levels under its need, or over it (`d.finer`, weighed the
/// specification's `finer_gap_permille`: a drape worn finer than its need
/// shows another acquisition than its neighbours — colour consistency
/// before extra detail — but weighs less than missing detail) (spec §5.3, law 7): once `w × gap × dwell ≥
/// cost × (1 + margin)`, the dwell counted from the last change of the
/// tile's need (a moving camera is not expected to keep the level), `w` the
/// place's screen weight times the specification's deficit weight, `cost`
/// the network's restore cost (the dearest tier: an upper bound until the
/// tiers are measured). Spread over 64 ms by the tile, so the tiles a stop
/// brought to rest together fall due over a few steps (§6.3, no peaks).
/// `None` when the specification gives the deficit no weight.
pub fn deficit_due(spec: &Specification, d: &DeficitInput) -> Option<Micros> {
    let weight = u64::from(spec.weight(Term::Deficit, &d.facts));
    // The screen weight, ‰ (the priority's own weighting).
    let screen = screen_weight(spec, d.centrality);
    let mut per_us = weight * screen * u64::from(d.gap.max(1)) / 1_000;
    if d.finer {
        per_us = per_us * u64::from(spec.params.finer_gap_permille) / 1_000;
    }
    if per_us == 0 {
        return None;
    }
    let p = &spec.params;
    let cost = u128::from(p.restore.remote.0) * u128::from(1_000 + p.margin_permille);
    let dwell = u64::try_from(cost / u128::from(per_us)).unwrap_or(u64::MAX);
    let spread = d.tile.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58;
    Some(
        d.since
            .plus(Micros(dwell))
            .plus(Micros::from_millis(spread)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::need::Membership;
    use crate::spec::Band;

    fn input(gap: u32, centrality: i32) -> DeficitInput {
        DeficitInput {
            tile: TileId(0),
            centrality,
            gap,
            finer: false,
            since: Micros::from_secs(10),
            facts: Facts {
                class: Class::Drape,
                level: 9,
                tier: Tier::Remote,
                band: Band::Fine,
                membership: Some(Membership::Drawn),
                predicted: false,
            },
        }
    }

    /// The inversion the first draft of the spec had (dividing by the
    /// restore cost) is not the code: with the same recency, size and
    /// class, a resource that would come back from the network is worth
    /// more held than one that would come back from its decoded copy, and
    /// so is released after it (law 6).
    #[test]
    fn a_dear_restore_is_worth_more_held() {
        let v = Valuation::of(&Specification::interactive(), None);
        let at = crate::stats::level_index(9);
        let bytes = Bytes(256 << 10);
        let network = v.held_value(
            Class::Drape,
            at,
            Micros(1_000),
            Some((Held::Gpu, bytes)),
            CERTAIN,
        );
        let decoded = v.held_value(
            Class::Drape,
            at,
            Micros(1_000),
            Some((Held::Both, bytes)),
            CERTAIN,
        );
        assert!(network > decoded, "{network:?} {decoded:?}");
        assert!(Flouz::loss(1, 1, Micros(150_000)) > Flouz::loss(1, 1, Micros(2_000)));
    }

    /// The load side of the currency: the present need over anticipation,
    /// the centre over the edge, a local tier over the network.
    #[test]
    fn a_load_gains_by_probability_place_and_arrival() {
        let s = Specification::interactive();
        let q = Quantised {
            p_use: 16_000,
            due: 500_000,
            ..Quantised::default()
        };
        let g = |u, c, t| load_gain(&s, probability(&s, u, &q), c, t, due(u, &q));
        assert!(g(Urgency::Drape, 0, Tier::Remote) > g(Urgency::Candidate, 0, Tier::Remote));
        let bare = Quantised::default();
        let a = load_gain(
            &s,
            probability(&s, Urgency::Ancestor, &bare),
            0,
            Tier::Remote,
            Micros::ZERO,
        );
        assert!(g(Urgency::Candidate, 0, Tier::Remote) > a);
        assert!(g(Urgency::Drape, 1_000, Tier::Remote) > g(Urgency::Drape, 0, Tier::Remote));
        assert!(g(Urgency::Drape, 0, Tier::Stored) > g(Urgency::Drape, 0, Tier::Remote));
        assert!(g(Urgency::Refresh, 1_000, Tier::Decoded) < g(Urgency::Drape, 0, Tier::Remote));
    }

    /// Law 9 made a number: with the interactive defaults (network 150 ms,
    /// margin 25 %, deficit ×1, the edge a quarter of the centre), an edge
    /// tile one level short is wanted 750 ms after its need settled, a
    /// centre one at 187.5 ms, two levels short sooner still; a
    /// specification without the deficit never wants it.
    #[test]
    fn the_deficit_falls_due_sooner_for_more_quality() {
        let s = Specification::interactive();
        let at = |gap, c| deficit_due(&s, &input(gap, c)).map(|t| t.since(Micros::from_secs(10)));
        // TileId(0) spreads by nothing.
        assert_eq!(at(1, 0), Some(Micros::from_millis(750)));
        assert_eq!(
            at(1, 1_000),
            Some(Micros::from_millis(187).plus(Micros(500)))
        );
        assert!(at(2, 0) < at(1, 0));
        let mut none = s.clone();
        none.set_weight(Term::Deficit, 0);
        assert_eq!(deficit_due(&none, &input(1, 0)), None);
    }

    /// Colour consistency before detail: a drape worn finer than its need
    /// falls due — a gap over the need is a want — but after an under-need
    /// gap of the same size: two levels over weigh as one under.
    #[test]
    fn a_finer_gap_falls_due_after_an_under_gap_of_the_same_size() {
        let s = Specification::interactive();
        let at = |gap, finer| {
            let d = DeficitInput {
                finer,
                ..input(gap, 0)
            };
            deficit_due(&s, &d).map(|t| t.since(Micros::from_secs(10)))
        };
        assert_eq!(at(1, true), Some(Micros::from_millis(1_500)));
        assert!(at(1, false) < at(1, true));
        assert!(at(2, false) < at(2, true));
        assert_eq!(at(2, true), at(1, false));
    }

    /// The credit bound is the largest credit a held copy carries: that of
    /// the table's largest credit at the smallest size a credit is given
    /// for, a certain use; no copy, of any size, carries more.
    #[test]
    fn the_credit_bound_is_the_largest_credit_a_copy_carries() {
        let v = Valuation::of(&Specification::interactive(), None);
        let credit = |c, at, h, bytes| {
            v.held_value(c, at, Micros::ZERO, Some((h, Bytes(bytes))), CERTAIN)
                .0
        };
        let mut largest = 0u64;
        for c in Class::ALL {
            for at in 0..LEVELS {
                for h in Held::ALL {
                    largest = largest.max(credit(c, at, h, 1));
                    for bytes in [v.ref_bytes / 3, v.ref_bytes, v.ref_bytes * 5] {
                        assert!(u128::from(credit(c, at, h, bytes)) <= v.credit_bound());
                    }
                }
            }
        }
        assert!(largest > 0, "the table gives a credit");
        assert_eq!(v.credit_bound(), u128::from(largest));
    }

    /// Recency weighs a resource's time in thousandths: a weight of `w` ‰
    /// adds `w` to the value per millisecond since the start.
    #[test]
    fn recency_weighs_a_resources_time_in_thousandths() {
        let v = Valuation::of(&Specification::interactive(), None);
        let at = crate::stats::level_index(9);
        let w = v.recency(Class::Drape, at);
        assert!(w > 0, "the drapes' time is weighed");
        assert_eq!(Valuation::recency_at(Micros(3_000), w), 3 * u128::from(w));
        assert_eq!(
            v.held_value(Class::Drape, at, Micros(3_000), None, CERTAIN)
                .0,
            3 * u64::from(w)
        );
    }
}
