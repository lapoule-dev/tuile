// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Releases: the decoded tier down to its budget, what fell under the
//! floor value, and what the host lets go of.

use crate::decisions::Decisions;
use crate::downstream::Wants;
use crate::need_state::TileNeed;
use crate::score::{Reason, Side};
use crate::sorted::SortedMap;
use crate::state::{EvictKey, Held, Mark, Scope, Slot, Spare};
use crate::stats::{level_index, BudgetStats, EvictReason};
use crate::types::{sat_u32, Bytes, Class, Micros, ResourceId, TileId};
use crate::{Budget, Ledger};

use super::{Grouped, Walk};

impl Budget {
    /// Releases decoded copies outside transit, down to `target`, each kind
    /// in eviction order. The doubles first — a copy of what the GPU holds,
    /// whose loss costs nothing while it stays there: of the protected
    /// residents (they will not be evicted soon), of what nothing wants,
    /// then of the preloads delivered. Then the only copies, whose loss is
    /// a fetch if they are used again: those nothing wants now (demoted
    /// from the GPU), then the preloads' — waiting for room on the GPU —
    /// and last what the present need waits to upload that the present
    /// decoded gate has not admitted ([`Spare::Claim`]): the view's loads
    /// give way to nothing a preload holds, whatever their sizes and
    /// levels. What the gate admitted is held, never released for the
    /// target (#484).
    ///
    /// A release costs what it releases, not what the view holds: the
    /// copies of what the view is shown or wants are read from the orders
    /// the arena keeps of them (`Spare`), those nothing wants from the
    /// eviction index and from the few the need has just left, which no
    /// index files yet.
    ///
    /// A copy that holds no decoded bytes stays: a derivation's order (a
    /// drape's sea, `Source::Derived`) is one, and releasing it gives the
    /// tier nothing back — the order waiting for its room on the GPU was
    /// only ordered again, a new generation each time, and the sea never
    /// derived. It goes when the budget withdraws it: its drape evicted,
    /// an epoch, the floor value, the host's release.
    pub(super) fn release_decoded(
        &mut self,
        target: Bytes,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let a = &self.arena;
        // What the need has just left: the older group's members, and the
        // newest's leavers while its time stood.
        let mut left = std::mem::take(&mut self.scratch.left);
        left.clear();
        left.extend(
            a.left_slots()
                .chain(self.down.leavers.iter().copied())
                .filter(|&s| {
                    a.live_slot(s)
                        && a.grouped(s)
                        && a.has_cpu(s)
                        && !a.has_transit(s)
                        && !a.marked(s, Mark::Wanted)
                })
                .map(|s| (a.evict_key(s), s)),
        );
        left.sort_unstable();
        left.dedup();
        // What a crossfade holds under its top, neither drawn nor in a
        // swap: protected as those are.
        let mut faded = std::mem::take(&mut self.scratch.faded);
        faded.clear();
        faded.extend(
            self.fades
                .held()
                .filter_map(|r| a.find(r))
                .filter(|&s| {
                    a.grouped(s)
                        && a.has_cpu(s)
                        && a.has_gpu(s)
                        && !a.has_transit(s)
                        && !a.marked(s, Mark::Drawn)
                        && !a.marked(s, Mark::Swap)
                })
                .map(|s| (a.evict_key(s), s)),
        );
        faded.sort_unstable();
        st.work = st
            .work
            .saturating_add(sat_u32(left.len()))
            .saturating_add(sat_u32(faded.len()));
        let _met = self.release_shown(target, &faded, d, st)
            || self.release_unwanted(target, &left, Held::Both, d, st)
            || self.release_spares(target, Spare::Double, d, st)
            || self.release_unwanted(target, &left, Held::Cpu, d, st)
            || self.release_spares(target, Spare::Preload, d, st)
            || self.release_spares(target, Spare::Claim, d, st);
        self.scratch.left = left;
        self.scratch.faded = faded;
    }

    /// Releases, down to `target`, the doubles of the protected residents:
    /// the drawn and the swaps' in their kept order, merged with `faded`.
    /// Whether the target is met.
    fn release_shown(
        &mut self,
        target: Bytes,
        faded: &[(EvictKey, Slot)],
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let mut after: Option<EvictKey> = None;
        let mut next = 0;
        loop {
            if self.ledger.decoded <= target {
                return true;
            }
            let a = &self.arena;
            let shown = a.next_spare(Spare::Shown, after.as_ref());
            let s = match (shown, faded.get(next)) {
                (Some(k), fade) => {
                    let Some(s) = a.find(k.3) else {
                        after = Some(k);
                        continue;
                    };
                    match fade {
                        Some(&(fk, fs)) if fk < a.evict_key(s) => {
                            next += 1;
                            fs
                        }
                        _ => {
                            after = Some(k);
                            s
                        }
                    }
                }
                (None, Some(&(_, fs))) => {
                    next += 1;
                    fs
                }
                (None, None) => return false,
            };
            st.work = st.work.saturating_add(1);
            if self.frees_nothing(s) {
                continue;
            }
            self.release_one(s, d, st);
        }
    }

    /// Whether `s`'s decoded copy holds no bytes: releasing it frees
    /// nothing ([`Budget::release_decoded`]).
    fn frees_nothing(&self, s: Slot) -> bool {
        self.arena.cpu_bytes(s) == Bytes::ZERO
    }

    /// Releases, down to `target`, the decoded copies nothing wants among
    /// the resources holding `held`: the filed ones in eviction order,
    /// merged with `left`. Whether the target is met.
    fn release_unwanted(
        &mut self,
        target: Bytes,
        left: &[(EvictKey, Slot)],
        held: Held,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let gpu = held == Held::Both;
        let mut walk = Walk::default();
        loop {
            if self.ledger.decoded <= target {
                return true;
            }
            let Some((_, s)) = walk.next(
                &self.arena,
                Grouped::List(left),
                |_| true,
                &[held],
                Scope::Every,
                &mut st.work,
            ) else {
                return false;
            };
            st.work = st.work.saturating_add(1);
            let a = &self.arena;
            if !a.has_cpu(s)
                || a.has_gpu(s) != gpu
                || a.marked(s, Mark::Wanted)
                || (gpu && self.kept(s))
                || self.frees_nothing(s)
            {
                continue;
            }
            self.release_one(s, d, st);
        }
    }

    /// Releases, down to `target`, the decoded copies of `kind` in their
    /// kept order. Whether the target is met.
    fn release_spares(
        &mut self,
        target: Bytes,
        kind: Spare,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let mut after: Option<EvictKey> = None;
        loop {
            if self.ledger.decoded <= target {
                return true;
            }
            let Some(k) = self.arena.next_spare(kind, after.as_ref()) else {
                return false;
            };
            after = Some(k);
            st.work = st.work.saturating_add(1);
            let Some(s) = self.arena.find(k.3) else {
                continue;
            };
            // A crossfade's: gone with the protected, or held.
            if (self.arena.has_gpu(s) && self.kept(s)) || self.frees_nothing(s) {
                continue;
            }
            self.release_one(s, d, st);
        }
    }

    /// Releases, from the bottom of the release order, the GPU copies no
    /// longer wanted whose probability of use fell under the
    /// specification's floor value, room or not: far, fine, wanted by no pose.
    /// At most the specification's `release_visits` copies looked at a
    /// step: a frame's
    /// releases stay small; the next step goes on.
    pub(super) fn release_below_floor_value(
        &mut self,
        now: Micros,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let floor =
            crate::value::CERTAIN / 1_000 * u32::from(self.spec.params.floor_value_permille);
        if floor == 0 {
            return;
        }
        let mut after: Option<(EvictKey, Slot)> = None;
        let mut low: Vec<(Slot, Class)> = Vec::new();
        let visits = self.spec.params.release_visits;
        let mut looked = 0u32;
        for _ in 0..visits {
            let Some(e) = self
                .arena
                .next_filed(after.as_ref(), |_| true, &Held::GPU, Scope::Every)
            else {
                break;
            };
            looked += 1;
            after = Some(e);
            let s = e.1;
            let a = &self.arena;
            let (_, p, _) = a.place(s);
            let long_gone = a
                .cold(s)
                .unneeded_since()
                .is_some_and(|t| now.since(t) >= crate::THRASH_WINDOW);
            if (p < floor || self.far_finer(s))
                && long_gone
                && a.has_gpu(s)
                && !a.has_transit(s)
                && !self.kept(s)
                && !self.is_floor(a.class(s), a.level(s))
            {
                low.push((s, a.class(s)));
            }
        }
        // The decoded copies of the same kind, held without a GPU copy.
        let mut after: Option<(EvictKey, Slot)> = None;
        let mut low_cpu: Vec<Slot> = Vec::new();
        for _ in 0..visits {
            let Some(e) =
                self.arena
                    .next_filed(after.as_ref(), |_| true, &[Held::Cpu], Scope::Every)
            else {
                break;
            };
            looked += 1;
            after = Some(e);
            let s = e.1;
            let a = &self.arena;
            let (_, p, _) = a.place(s);
            let long_gone = a
                .cold(s)
                .unneeded_since()
                .is_some_and(|t| now.since(t) >= crate::THRASH_WINDOW);
            if (p < floor || self.far_finer(s)) && long_gone && a.has_cpu(s) && !a.has_transit(s) {
                low_cpu.push(s);
            }
        }
        st.work = st.work.saturating_add(looked);
        for s in low_cpu {
            d.scores
                .push(self.held_event(s, Side::Decoded, Reason::BelowFloorValue));
            self.arena.take_cpu(s, &mut self.ledger);
            d.release.push(self.arena.id(s));
            st.released += 1;
            st.releases[self.arena.class(s)] += 1;
            st.levels.releases[self.arena.class(s)][level_index(self.arena.level(s))] += 1;
        }
        for (s, class) in low {
            d.scores
                .push(self.held_event(s, Side::Evict, Reason::BelowFloorValue));
            let r = self.arena.id(s);
            self.arena.take_gpu(s, &mut self.ledger);
            d.evict.push(r);
            st.evicted += 1;
            st.evictions[class][EvictReason::Sweep.index()] += 1;
            st.evictions_by_level[class][level_index(self.arena.level(s))] += 1;
            self.evicted(r, now);
        }
    }

    /// Releases the decoded copy of `s`, and counts it.
    pub(super) fn release_one(&mut self, s: Slot, d: &mut Decisions, st: &mut BudgetStats) {
        d.scores
            .push(self.held_event(s, Side::Decoded, Reason::Sweep));
        self.arena.take_cpu(s, &mut self.ledger);
        d.release.push(self.arena.id(s));
        st.released += 1;
        st.releases[self.arena.class(s)] += 1;
        st.levels.releases[self.arena.class(s)][level_index(self.arena.level(s))] += 1;
    }

    /// The prune: every step the kept levels of the tiles that left the
    /// drape needs or the held set; every eighth step, amortised, the empty
    /// slots, the expired evictions and the unreferenced tiles. Returns the
    /// entries looked at.
    pub(super) fn prune(
        &mut self,
        now: Micros,
        tiles: &SortedMap<TileId, TileNeed>,
        named: &[crate::need_state::Named],
        wants: Wants<'_>,
    ) -> u32 {
        let mut visited = self.prune_levels(tiles, named);
        if self.steps.is_multiple_of(8) {
            visited = visited.saturating_add(self.prune_tracked(now, tiles, wants));
        }
        visited.saturating_add(self.drain_recent(crate::RECENT_DRAIN))
    }

    pub(crate) fn release_beyond_impl(&mut self, target: Bytes) -> crate::Released {
        let total = |l: &Ledger| {
            Class::ALL
                .iter()
                .fold(Bytes::ZERO, |a, &c| a.plus(l.gpu[c]))
        };
        // Whatever holds a copy — on the GPU, or only decoded (a copy an
        // earlier release or sweep demoted) — and was not needed last.
        let candidate = |b: &Budget, s: Slot| {
            let a = &b.arena;
            (a.has_gpu(s) || a.has_cpu(s))
                && !a.has_transit(s)
                && !a.marked(s, Mark::Wanted)
                && !b.is_floor(a.class(s), a.level(s))
        };
        let a = &self.arena;
        let mut grouped: Vec<(EvictKey, Slot)> = a
            .grouped_slots()
            .filter(|&s| candidate(self, s))
            .map(|s| (a.evict_key(s), s))
            .collect();
        // Keys end in the resource: total, so the slots' order is
        // forgotten; a slot listed twice comes out once.
        grouped.sort_unstable();
        grouped.dedup();
        let mut out = crate::Released::default();
        let mut walk = Walk::default();
        while let Some(((.., r), s)) = walk.next(
            &self.arena,
            Grouped::List(&grouped),
            |_| true,
            &Held::ALL,
            Scope::Every,
            &mut 0,
        ) {
            if total(&self.ledger) <= target && self.ledger.decoded <= target {
                break;
            }
            if !candidate(self, s) {
                continue;
            }
            // Whole: both copies, in one place in the one order.
            if self.arena.take_gpu(s, &mut self.ledger).is_some() {
                out.gpu.push(r);
            }
            if self.arena.take_cpu(s, &mut self.ledger).is_some() {
                out.decoded.push(r);
            }
        }
        self.release_dependents(&mut out);
        out
    }

    pub(crate) fn release_class_impl(&mut self, class: Class) -> crate::Released {
        let a = &self.arena;
        let mut slots: Vec<(ResourceId, Slot)> = a
            .iter()
            .filter(|&s| a.class(s) == class && (a.has_gpu(s) || a.has_cpu(s)) && !a.has_transit(s))
            .map(|s| (a.id(s), s))
            .collect();
        // By resource: the order the consumer is told in.
        slots.sort_unstable();
        let mut out = crate::Released::default();
        for (r, s) in slots {
            if self.arena.take_gpu(s, &mut self.ledger).is_some() {
                out.gpu.push(r);
            }
            if self.arena.take_cpu(s, &mut self.ledger).is_some() {
                out.decoded.push(r);
            }
        }
        self.release_dependents(&mut out);
        out
    }

    /// The seas of the drapes `out` lets go of, let go of with them: no sea
    /// is held without its drape (I-S1). One in transit lands to be evicted
    /// at the next step (`evict_dependents`).
    fn release_dependents(&mut self, out: &mut crate::Released) {
        let seas: Vec<ResourceId> = out
            .gpu
            .iter()
            .filter_map(|r| ResourceId::sea_of(*r))
            .collect();
        for sea in seas {
            let Some(s) = self.arena.find(sea) else {
                continue;
            };
            if self.arena.has_transit(s) {
                continue;
            }
            if self.arena.take_gpu(s, &mut self.ledger).is_some() {
                out.gpu.push(sea);
            }
            if self.arena.take_cpu(s, &mut self.ledger).is_some() {
                out.decoded.push(sea);
            }
        }
    }

    pub(crate) fn release_source_impl(&mut self, tag: u8) -> crate::Released {
        // Whatever holds a copy outside transit and was not wanted last.
        let a = &self.arena;
        let mut slots: Vec<(ResourceId, Slot)> = a
            .iter()
            .filter(|&s| {
                a.id(s).tile().tag() == tag
                    && (a.has_gpu(s) || a.has_cpu(s))
                    && !a.has_transit(s)
                    && !a.marked(s, Mark::Wanted)
            })
            .map(|s| (a.id(s), s))
            .collect();
        // By resource: the order the consumer is told in.
        slots.sort_unstable();
        let mut out = crate::Released::default();
        for (r, s) in slots {
            if self.arena.take_gpu(s, &mut self.ledger).is_some() {
                out.gpu.push(r);
            }
            if self.arena.take_cpu(s, &mut self.ledger).is_some() {
                out.decoded.push(r);
            }
        }
        self.release_dependents(&mut out);
        out
    }
}
