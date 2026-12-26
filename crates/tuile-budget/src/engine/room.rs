// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Room on the GPU: what holds each copy (`claim`), and the room made for
//! the present need and ahead of the view.

use crate::claim::{self, Standing, Taker};
use crate::decisions::Decisions;
use crate::downstream::Wants;
use crate::priority::Urgency;
use crate::score::{Reason, Side};
use crate::state::{Ahead, EvictKey, Held, Load, Mark, Scope, Slot, ROOM_WANTS};
use crate::stats::{BudgetStats, EvictReason};
use crate::sweep::Verdict;
use crate::types::{Bytes, Class, Micros, PerClass, ResourceId};
use crate::Budget;

use super::{is_preload, urgency_bucket, want_bucket, Grouped, Room, Walk};

/// A room walked whole: its residents in eviction order, and their GPU
/// bytes by class and want.
pub(super) type RoomFound = (Vec<(EvictKey, Slot)>, PerClass<[Bytes; ROOM_WANTS]>);

impl Budget {
    /// Kept from eviction this step: drawn, or in a swap the view waits on.
    pub(crate) fn kept(&self, s: Slot) -> bool {
        self.arena.marked(s, Mark::Drawn)
            || self.arena.marked(s, Mark::Swap)
            || self.fades.holds(self.arena.id(s))
    }

    /// Kept from the room the step's own work makes (`room`, `make_room`):
    /// [`Self::kept`], but a blend the scene holds — which may stay for as
    /// long as the camera does — gives its drape way to what the view needs
    /// or preloads; a landing's ramp keeps its own (imagery crossfade, law
    /// S2). The sweep keeps them all.
    pub(super) fn kept_from_work(&self, s: Slot) -> bool {
        self.arena.marked(s, Mark::Drawn)
            || self.arena.marked(s, Mark::Swap)
            || self.fades.holds_firm(self.arena.id(s))
    }

    /// What holds the GPU copy of `s` this step (`claim`): what every
    /// eviction asks of the law before it takes it.
    pub(crate) fn standing(&self, s: Slot, wants: Wants<'_>) -> Standing {
        self.standing_kept(s, wants, self.kept(s))
    }

    /// [`Self::standing`] for the step's own work — the present need's and
    /// work ahead of the view (`Taker::Present`, `Taker::Ahead`): a blend
    /// the scene holds does not fix a copy against it (`kept_from_work`).
    fn standing_for_work(&self, s: Slot, wants: Wants<'_>) -> Standing {
        self.standing_kept(s, wants, self.kept_from_work(s))
    }

    /// [`Self::standing`], `kept` saying whether the copy is kept.
    fn standing_kept(&self, s: Slot, wants: Wants<'_>, kept: bool) -> Standing {
        let a = &self.arena;
        if kept || self.is_floor(a.class(s), a.level(s)) || a.has_transit(s) {
            return Standing::Fixed;
        }
        let r = a.id(s);
        let want = wants.get(&r);
        if let Some(w) = want.filter(|w| w.urgency < Urgency::Candidate) {
            return Standing::Present(w.urgency);
        }
        // Within the camera's reach (`reach`): what its fastest gesture can
        // uncover and is already there, whether a pose ahead wants it or
        // none does.
        if wants.reaches(&r) {
            return Standing::Reach {
                level: a.level(s),
                listed: want.map(|_| a.place(s).1),
            };
        }
        match want {
            Some(w) => Standing::Ahead {
                prob: a.place(s).1,
                chain: !is_preload(w.urgency, r),
            },
            None => Standing::Free,
        }
    }

    /// Whether `taker` may take the place of the GPU copy of `s` (`claim`).
    pub(super) fn takes(&self, taker: Taker, s: Slot, wants: Wants<'_>) -> bool {
        let standing = match taker {
            Taker::Present(_) | Taker::Ahead { .. } => self.standing_for_work(s, wants),
            Taker::Envelope | Taker::Sweep | Taker::Fit => self.standing(s, wants),
        };
        claim::takes(taker, standing, self.spec.params.margin_permille)
    }

    /// Returns whether the hard limit held anything back.
    /// Evicts unprotected residents of `class` worth less than work of
    /// `urgency`, in eviction order, until `bytes` more fit under `limit`.
    /// Admission preempts lower-value residents rather than refusing work.
    /// Work ahead of the view makes its room from the kept orders
    /// (`make_room_ahead`); the view's own, from the step's [`Room`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn make_room(
        &mut self,
        now: Micros,
        class: Class,
        bytes: Bytes,
        limit: Bytes,
        urgency: Urgency,
        ahead: (u32, Option<u32>),
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
        strained: &mut bool,
    ) -> bool {
        if self.ledger.gpu[class].plus(bytes) <= limit {
            return true;
        }
        if urgency >= Urgency::Candidate {
            return self.make_room_ahead(now, class, bytes, limit, ahead, wants, d, st);
        }
        let room = self.take_room(wants);
        // The victims now: what the law lets this work take (`claim`).
        let taker = Taker::Present(urgency);
        let victim = |b: &Budget, s: Slot| -> Option<Bytes> {
            b.takes(taker, s, wants).then_some(b.arena.gpu(s)?.bytes)
        };
        let freeable = self.freeable(&room, class, urgency);
        debug_assert_eq!(
            freeable,
            self.arena
                .iter()
                .filter(|&s| self.arena.class(s) == class)
                .filter_map(|s| victim(self, s))
                .fold(Bytes::ZERO, |a, b| a.plus(b)),
            "the bytes counted evictable are those a scan finds"
        );
        if self.ledger.gpu[class].minus(freeable).plus(bytes) > limit {
            *strained = true;
            self.scratch.room = Some(room);
            return false;
        }
        let mut walk = Walk::default();
        while let Some(((.., r), s)) = walk.next(
            &self.arena,
            Grouped::Room,
            |c| c == class,
            &Held::GPU,
            Scope::Every,
            &mut st.work,
        ) {
            if self.ledger.gpu[class].plus(bytes) <= limit {
                break;
            }
            st.work = st.work.saturating_add(1);
            if victim(self, s).is_none() {
                continue;
            }
            if wants.get(&r).is_some_and(|w| !is_preload(w.urgency, r)) {
                // The present need displaces the present need: the view
                // asks for more than the budget holds. A preload that
                // gives its place is no strain — it is there to give it.
                *strained = true;
            }
            self.evict_for(now, s, class, Reason::Admission, d, st);
        }
        self.scratch.room = Some(room);
        true
    }

    /// Room for work ahead of the view — a preload, a preloaded ancestor —
    /// of probability of use `prob`: `bytes` more under `limit`, made from
    /// what the arena keeps in order, without the step's [`Room`] (every
    /// recent holder the view's work may take), and only of what the law lets work ahead
    /// take (`claim`). What is free gives its place first, in eviction
    /// order: nothing wants it and the camera cannot reach it — what it
    /// can reach stays, until it no longer can or the present need takes
    /// its place. Then the swap
    /// (`docs/explorations/budget-preload-by-expected-value.md` §3, P7):
    /// the copies wanted ahead whose probability of use is under this
    /// one's by more than the margin — the score's hysteresis (law 7) —
    /// the least likely first, the preloads before the meshes of the chain
    /// (`Arena::next_ahead`). In that order the first copy not weaker ends
    /// the look: work that finds no place costs a look, not the view,
    /// however many copies are held. Nothing goes unless the whole place
    /// is found.
    #[allow(clippy::too_many_arguments)]
    fn make_room_ahead(
        &mut self,
        now: Micros,
        class: Class,
        bytes: Bytes,
        limit: Bytes,
        (prob, within): (u32, Option<u32>),
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let need = self.ledger.gpu[class].plus(bytes).minus(limit);
        let taker = Taker::Ahead { prob, within };
        let margin = self.spec.params.margin_permille;
        let mut gives = std::mem::take(&mut self.scratch.weaker);
        gives.clear();
        let mut found = Bytes::ZERO;
        // What is free, in eviction order, the oldest first: of the filed
        // copies, those out of the camera's reach — nothing wants a filed
        // copy, so work ahead takes none of the others (`claim`) and the
        // walk does not visit them.
        let mut law = self.sweep_law();
        let mut walk = Walk::default();
        while found < need {
            let Some((_, s)) = walk.next(
                &self.arena,
                Grouped::None,
                |c| c == class,
                &Held::GPU,
                Scope::Unreached,
                &mut st.work,
            ) else {
                break;
            };
            st.work = st.work.saturating_add(1);
            let standing = self.standing_for_work(s, wants);
            let Some(g) = self.arena.gpu(s).filter(|_| standing != Standing::Fixed) else {
                continue;
            };
            match law.pass(claim::takes(taker, standing, margin)) {
                Verdict::Release => {
                    found = found.plus(g.bytes);
                    gives.push(s);
                }
                Verdict::Keep => {}
                Verdict::Stop => break,
            }
        }
        let free = gives.len();
        if found < need {
            let looks = self.scratch.swap_looks[class];
            let mut looked = 0u32;
            let a = &self.arena;
            for kind in [Ahead::Preload, Ahead::Chain] {
                let chain = kind == Ahead::Chain;
                let mut after = None;
                while found < need && looked < looks {
                    let Some(k) = a.next_ahead(kind, after.as_ref(), |c| c == class) else {
                        break;
                    };
                    after = Some(k);
                    looked += 1;
                    let (old, _, r) = k;
                    let held = Standing::Ahead {
                        prob: u32::from(old),
                        chain,
                    };
                    if !claim::takes(taker, held, margin) {
                        // None of its kind after it is weaker.
                        break;
                    }
                    let Some(s) = a.find(r) else {
                        continue;
                    };
                    if let Some(g) = a.gpu(s).filter(|_| self.takes(taker, s, wants)) {
                        found = found.plus(g.bytes);
                        gives.push(s);
                    }
                }
            }
            // Within the camera's reach, coverage before detail: a tile of
            // the reach takes the place of the finer ones a pose lists
            // there less likely than it by more than the margin (`claim`),
            // the finest first (`Arena::next_in_reach`) — the first that
            // is not finer ends the look. None listed as certain gives its
            // place: when what the others hold (`Arena::reach_room`) cannot
            // make up the need, there is nothing to look at.
            let reach_short = found.plus(a.reach_room(class)) < need;
            #[cfg(debug_assertions)]
            if let Some(level) = within.filter(|_| reach_short) {
                // The skip's oracle: the whole look, with no bound and no
                // effect, finds no more than the skip says it would.
                let mut could = found;
                let mut after = None;
                while let Some(k) = a.next_in_reach(class, after.as_ref()) {
                    after = Some(k);
                    if k.0 .0 <= level {
                        break;
                    }
                    if let Some(g) = a
                        .find(k.1)
                        .and_then(|s| a.gpu(s).filter(|_| self.takes(taker, s, wants)))
                    {
                        could = could.plus(g.bytes);
                    }
                }
                assert!(
                    could < need,
                    "the reach's looks skipped where they would have made room"
                );
            }
            if let Some(level) = within.filter(|_| !reach_short) {
                let mut after = None;
                while found < need && looked < looks {
                    let Some(k) = a.next_in_reach(class, after.as_ref()) else {
                        break;
                    };
                    if k.0 .0 <= level {
                        break;
                    }
                    after = Some(k);
                    looked += 1;
                    let Some(s) = a.find(k.1) else {
                        continue;
                    };
                    if let Some(g) = a.gpu(s).filter(|_| self.takes(taker, s, wants)) {
                        found = found.plus(g.bytes);
                        gives.push(s);
                    }
                }
            }
            st.work = st.work.saturating_add(looked);
            self.scratch.swap_looks[class] = looks - looked;
            if found < need {
                self.scratch.weaker = gives;
                return false;
            }
        }
        let fits = |b: &Budget| b.ledger.gpu[class].plus(bytes) <= limit;
        for (i, &s) in gives.iter().enumerate() {
            if fits(self) {
                break;
            }
            if i < free {
                self.evict_for(now, s, class, Reason::Admission, d, st);
                continue;
            }
            self.evict_for(now, s, class, Reason::Swap, d, st);
        }
        self.scratch.weaker = gives;
        fits(self)
    }

    /// Evicts the GPU copy of `s`, of `class`, to admit other work.
    fn evict_for(
        &mut self,
        now: Micros,
        s: Slot,
        class: Class,
        reason: Reason,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        self.evict_gpu(now, s, class, reason, EvictReason::Admission, d, st);
    }

    /// Evicts the GPU copy of `s`, of `class`, for `reason`, counted as
    /// `counted`: the one way a copy leaves the GPU by the budget's
    /// choice. A compression in flight goes with its copy.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn evict_gpu(
        &mut self,
        now: Micros,
        s: Slot,
        class: Class,
        reason: Reason,
        counted: EvictReason,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let r = self.arena.id(s);
        self.compress.flights.remove(&r);
        d.scores.push(self.held_event(s, Side::Evict, reason));
        self.arena.take_gpu(s, &mut self.ledger);
        d.evict.push(r);
        st.evicted += 1;
        st.evictions[class][counted.index()] += 1;
        st.evictions_by_level[class][crate::stats::level_index(self.arena.level(s))] += 1;
        self.evicted(r, now);
        if class.is_optional() && counted == EvictReason::Admission {
            self.yield_backoff(now, s);
        }
    }

    /// An optional copy evicted for another's room — a class the scene
    /// needs, or another of its own class — waits before it is delivered
    /// again: given back at once, the room is filled again the next step
    /// and taken again by the next delivery, and during a fast move a sea
    /// was derived over and over. It alone waits, twice as long each time
    /// it is taken, as the config says ([`crate::SeaYield`]); its order
    /// stays decoded, and the other seas are delivered as soon as they fit.
    fn yield_backoff(&mut self, now: Micros, s: Slot) {
        let backoff = self.cfg.sea_yield;
        let cold = self.arena.cold_mut(s);
        let wait = backoff.wait(u32::from(cold.yields));
        cold.yields = cold.yields.saturating_add(1);
        cold.deliver_after = cold.deliver_after.max(now.plus(wait));
    }

    /// The seas of the drapes the step evicted, and those that landed after their drape had gone
    /// (`Budget::dependents`): evicted with them, their deliveries in
    /// transit withdrawn and their loads cancelled. No sea is held without
    /// its drape (I-S1).
    pub(super) fn evict_dependents(
        &mut self,
        now: Micros,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let mut seas = std::mem::take(&mut self.dependents);
        seas.extend(d.evict.iter().filter_map(|r| ResourceId::sea_of(*r)));
        self.walk(seas.len());
        for sea in seas.drain(..) {
            let Some(s) = self.arena.find(sea) else {
                continue;
            };
            if let Some(drape) = sea.sea_drape() {
                if self.drawable(drape) {
                    continue;
                }
            }
            if let Load::Loading { gen, source, .. } = self.arena.load(s) {
                self.arena.set_load(s, Load::Idle);
                self.release_load(Class::Sea, source);
                d.cancel.push((sea, gen));
                st.cancelled += 1;
            }
            if let Some(t) = self.arena.transit(s) {
                self.arena.take_transit(s, &mut self.ledger);
                // Delivered this very step, the consumer has not seen it:
                // the delivery is taken back rather than cancelled — a
                // cancel is applied before the deliveries, and the upload
                // would then land a sea the budget no longer counts. The
                // upload plan, built before the evictions, lets it go too.
                match d.deliver.iter().position(|&x| x == (sea, t.gen)) {
                    Some(i) => {
                        d.deliver.remove(i);
                    }
                    None => d.cancel.push((sea, t.gen)),
                }
                st.cancelled += 1;
                unplan(
                    &mut d.upload_plan,
                    sea,
                    t.cost.transfer,
                    t.cost.encode_blocks,
                );
            }
            if self.arena.has_gpu(s) {
                self.evict_gpu(
                    now,
                    s,
                    Class::Sea,
                    Reason::Dependent,
                    EvictReason::Dependent,
                    d,
                    st,
                );
                // An ancestor's sea is marked a member of its swap while it
                // is on the GPU; gone with a drape the swap does not keep,
                // it is a member no more (`swap_chain`). The marks were set
                // before the evictions and are read again only when the
                // want moves.
                self.arena.mark(s, Mark::Swap, false);
                self.arena.mark(s, Mark::Chain, false);
            }
        }
        self.dependents = seas;
    }

    /// This step's [`Room`], built at its first use, after the mark: the
    /// idle bytes a crossfade keeps. The grouped residents it may take the
    /// arena keeps in order; in debug builds, they are checked against a
    /// sort of every one of them, as the room was once built.
    fn room(&self, wants: Wants<'_>) -> Room {
        debug_assert_eq!(
            self.room_by_sort(wants),
            self.room_kept(),
            "the room the arena keeps is the one a sort of the grouped finds"
        );
        Room {
            fading: self.fading_idle(),
        }
    }

    /// The room as a sort of every grouped GPU resident finds it: outside
    /// the kept set, the floor and transit, in eviction order, with their
    /// bytes by class and want. The reference for the room the arena keeps
    /// (`room`, `audit`).
    pub(super) fn room_by_sort(&self, wants: Wants<'_>) -> RoomFound {
        let a = &self.arena;
        let mut grouped: Vec<(EvictKey, Slot)> = a
            .grouped_slots()
            .filter(|&s| {
                a.has_gpu(s)
                    && !a.has_transit(s)
                    && !self.kept_from_work(s)
                    && !self.is_floor(a.class(s), a.level(s))
            })
            .map(|s| (a.evict_key(s), s))
            .collect();
        grouped.sort_unstable();
        grouped.dedup();
        let mut bytes = PerClass::splat([Bytes::ZERO; ROOM_WANTS]);
        for &((.., r), s) in &grouped {
            let (c, i) = (a.class(s), want_bucket(wants.get(&r)));
            bytes[c][i] = bytes[c][i].plus(a.gpu(s).map_or(Bytes::ZERO, |g| g.bytes));
        }
        (grouped, bytes)
    }

    /// The room the arena keeps, walked whole: its residents in eviction
    /// order, with their bytes by class and want.
    pub(super) fn room_kept(&self) -> RoomFound {
        let a = &self.arena;
        let mut walk = crate::state::RoomWalk::default();
        let mut grouped = Vec::with_capacity(a.room_len());
        while let (Some(e), _) = a.next_room(&mut walk, |_| true) {
            grouped.push(e);
        }
        let bytes = PerClass::from_fn(|c| *a.room_bytes(c));
        (grouped, bytes)
    }

    /// By class, the idle bytes a landing's ramp holds: the drapes it keeps
    /// under the new ones that are filed, on the GPU, outside the floor.
    /// The arena counts them idle — nothing wants them — and the step's
    /// work takes none of them (`kept_from_work`); a blend the scene holds
    /// gives its drape way, so its bytes stay freeable.
    fn fading_idle(&self) -> PerClass<Bytes> {
        let a = &self.arena;
        let mut held = PerClass::splat(Bytes::ZERO);
        let firm = self.fades.held().filter(|&r| self.fades.holds_firm(r));
        for s in firm.filter_map(|r| a.find(r)) {
            if !a.grouped(s) && !a.has_transit(s) && !a.is_floor(s) {
                let c = a.class(s);
                held[c] = held[c].plus(a.gpu(s).map_or(Bytes::ZERO, |g| g.bytes));
            }
        }
        held
    }

    /// What `make_room` can evict of `class` for the view's work of
    /// `urgency`: every idle byte (nothing filed is wanted this step) but
    /// those a landing's ramp holds, and of the grouped ones those not wanted,
    /// or wanted less than the work.
    fn freeable(&self, room: &Room, class: Class, urgency: Urgency) -> Bytes {
        let b = self.arena.room_bytes(class);
        let wanted_less = b[urgency_bucket(urgency) + 1..]
            .iter()
            .fold(Bytes::ZERO, |a, x| a.plus(*x));
        self.arena
            .idle(class)
            .minus(room.fading[class])
            .plus(b[0])
            .plus(wanted_less)
    }

    /// The step's [`Room`], taken: the one built earlier in the step, or
    /// built now. Its taker puts it back (`scratch.room`).
    pub(super) fn take_room(&mut self, wants: Wants<'_>) -> Room {
        match self.scratch.room.take() {
            Some(room) => room,
            None => self.room(wants),
        }
    }
}

/// Takes `r`, which crosses as `bytes` and whose GPU encode writes
/// `blocks`, out of `plan`: its items, their bytes and blocks, and its swap
/// group, which is kept only while two members are left.
fn unplan(plan: &mut crate::decisions::UploadPlan, r: ResourceId, bytes: Bytes, blocks: u64) {
    let Some(i) = plan.items.iter().position(|&x| x == r) else {
        return;
    };
    plan.items.remove(i);
    plan.bytes = plan.bytes.minus(bytes);
    plan.encode_blocks = plan.encode_blocks.saturating_sub(blocks);
    for g in &mut plan.groups {
        g.members.retain(|&m| m != r);
    }
    plan.groups.retain(|g| g.members.len() > 1);
}
