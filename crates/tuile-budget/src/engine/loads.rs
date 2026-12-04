// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Loads: what is cancelled, the envelope of the present need, and what
//! starts within each class's quota — the present need first, then work
//! ahead of the view.

use crate::decisions::{Decisions, Start};
use crate::downstream::{Read, Wants};
use crate::error::SessionError;
use crate::need_state::TileNeed;
use crate::origin::Origin;
use crate::priority::{PriorityKey, Urgency};
use crate::score::{Reason, Side};
use crate::sorted::SortedMap;
use crate::state::{Load, Mark, Rank, Slot, Spare};
use crate::stats::{layer_index, level_index, BudgetStats, CancelReason, LoadKind, Recycled};
use crate::tier::{PresenceOracle, Source, Tier};
use crate::types::{
    sat_u32, Bytes, Class, Failure, Generation, Micros, PerClass, Pressure, ResourceId, TileId,
};
use crate::{Budget, THRASH_WINDOW};

use super::report::declared;
use super::{
    backoff, is_preload, of_a_pose, predicted, release, Eff, EnvUse, Job, StartRun, Tried, Want,
};

impl Budget {
    /// What a new epoch left of the old content, let go: the drape loads
    /// still in flight for it cancelled, its decoded copies released, and its GPU
    /// copies evicted — but those drawn or in a swap this step, which stay
    /// worn until their refresh is drawable (new before old), and those of
    /// the floor, which are wanted and refreshed in place. Looks at every
    /// slot on the step after an epoch moved, then, while some GPU copy is
    /// still of an older epoch, at those the step no longer keeps.
    pub(super) fn recycle(&mut self, now: Micros, d: &mut Decisions, st: &mut BudgetStats) {
        let first = std::mem::take(&mut self.recycle);
        if !first && !self.any_stale() {
            return;
        }
        let a = &self.arena;
        let mut old: Vec<(ResourceId, Slot)> = a
            .iter()
            .filter(|&s| {
                let epoch = self.epoch(a.id(s), a.class(s));
                let loading = matches!(a.load(s), Load::Loading { epoch: e, .. } if e < epoch)
                    && a.class(s) == Class::Drape;
                let cpu = a.cpu(s).is_some_and(|c| c.epoch < epoch) && !a.has_transit(s);
                (first && (loading || cpu)) || a.stale_gpu(s, epoch)
            })
            .map(|s| (a.id(s), s))
            .collect();
        self.walk(self.arena.len());
        // By resource: the order the consumer is told in.
        old.sort_unstable();
        for (r, s) in old {
            let class = self.arena.class(s);
            let epoch = self.epoch(r, class);
            if let Load::Loading {
                gen,
                source,
                epoch: e,
                ..
            } = self.arena.load(s)
            {
                // A drape's only: what a mesh load answers across a mesh
                // epoch is refreshed like any copy, and its slot is kept.
                if e < epoch && class == Class::Drape {
                    self.arena.set_load(s, Load::Idle);
                    match source {
                        Source::Network | Source::Derived => {
                            release(&mut self.in_flight[class], &mut self.underflows)
                        }
                        Source::Local => release(&mut self.local_reads, &mut self.underflows),
                    }
                    d.cancel.push((r, gen));
                    st.cancelled += 1;
                    st.recycled[class][Recycled::Load.index()] += 1;
                    st.wasted_starts[class] += 1;
                }
            }
            let keep = self.kept(s) || self.is_floor(class, self.arena.level(s));
            if self.arena.stale_gpu(s, epoch) && !self.arena.has_transit(s) && !keep {
                let r = self.arena.id(s);
                d.scores
                    .push(self.held_event(s, Side::Evict, Reason::Recycled));
                self.arena.take_gpu(s, &mut self.ledger);
                d.evict.push(r);
                st.evicted += 1;
                st.recycled[class][Recycled::Gpu.index()] += 1;
                st.evictions_by_level[class][crate::stats::level_index(self.arena.level(s))] += 1;
                self.evicted(r, now);
            }
            if self.arena.cpu(s).is_some_and(|c| c.epoch < epoch) && !self.arena.has_transit(s) {
                self.release_one(s, d, st);
                st.recycled[class][Recycled::Decoded.index()] += 1;
            }
        }
    }

    /// What the compression pass weighs per class (CB9): whether the class
    /// is over its low watermark — where a sweep or a delivery's room
    /// starts evicting — once the compressions in flight are acknowledged,
    /// or the platform signals pressure: then compressing comes before
    /// evicting (law 4). And its hard limit, which no compression's
    /// transient crosses.
    pub(super) fn compress_limits(&self, eff: &Eff) -> (PerClass<bool>, PerClass<Bytes>) {
        // Where the release starts (E3): the target less the reserve.
        let settled = self.settled();
        let signalled = self.pressure != Pressure::Normal;
        let pool_over = eff.pool.is_some_and(|p| {
            let used = Class::ALL
                .iter()
                .filter(|c| p.members[**c])
                .fold(Bytes::ZERO, |a, c| a.plus(settled.gpu[*c]));
            used > p.target.minus(eff.pool_env(&p))
        });
        let pressed = PerClass::from_fn(|c| {
            signalled
                || match eff.pool {
                    Some(p) if p.members[c] => {
                        pool_over || settled.gpu[c] > p.ceil_target[c].minus(eff.env[c])
                    }
                    _ => eff.target[c] != Bytes::MAX && settled.gpu[c] > eff.line(c),
                }
        });
        let hard = PerClass::from_fn(|c| match eff.pool {
            Some(p) if p.members[c] => {
                let target = p.target(c, &self.ledger.gpu);
                p.hard(c, &self.ledger.gpu, target)
            }
            _ => eff.hard[c],
        });
        (pressed, hard)
    }

    /// By class, the bytes that cannot be evicted this step: the arena's
    /// protected resources, and the drapes a crossfade still draws under
    /// the new one, kept like what is drawn (`kept`) for as long as the fade
    /// holds them. Left out, the statistic said less than what is held for
    /// the picture, and I2 asked the sweep for room no eviction could make.
    pub(super) fn protected_bytes(&self) -> PerClass<Bytes> {
        let a = &self.arena;
        let mut p = a.protected();
        for s in self.fades.held().filter_map(|r| a.find(r)) {
            if !a.counted_protected(s) {
                let c = a.class(s);
                p[c] = p[c].plus(a.gpu(s).map_or(Bytes::ZERO, |g| g.bytes));
            }
        }
        p
    }

    /// How long a load of `failures` timed-out attempts before may take: the
    /// configured timeout, doubled for each attempt it already lost to the
    /// timeout, up to eight times. An origin slower than the timeout is
    /// otherwise cancelled at the same instant on every retry, and what it
    /// would have served never lands: the drape loads stay in flight, cancelled
    /// and restarted, and the ground is never dressed. Doubling bounds the
    /// waste — the same attempt restarted at most three times before it is
    /// given eight times as long — and leaves a healthy origin's timeout as
    /// it was (no failure, no change).
    fn load_timeout_after(timeout: Micros, failures: u32) -> Micros {
        Micros(timeout.0.saturating_mul(1u64 << failures.min(3)))
    }

    /// Cancels the loads unanswered past their timeout. Nothing else is
    /// cancelled by time: a load out of every need goes on until a load of
    /// the present need waits for its slot and the one out of the need is
    /// expected to finish later than it (`exchange_load`); a delivery out
    /// of every need, until a delivery or a start of the present need
    /// waits for its credit or its room (`exchange_transit`).
    pub(super) fn cancel(
        &mut self,
        now: Micros,
        eff: &Eff,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let timeout = self.cfg.load_timeout;
        let batch = eff.batch;
        let failure = self.cfg.failure;
        let mut fatal = None;
        // Only a load whose timeout ran out since the last step can be
        // cancelled: those whose deadline passed. A time gone back looks at
        // every one, as before O1.4.
        let mut due = std::mem::take(&mut self.scratch.due);
        due.clear();
        let back = self.last_now.is_some_and(|l| now < l);
        if !back && self.down.due(now, &mut due) {
            due.sort_unstable();
            due.dedup();
            due.retain(|r| {
                self.arena
                    .find(*r)
                    .is_some_and(|s| self.arena.marked(s, Mark::Active))
            });
            if self.down.deadlines_len() > 2 * self.arena.active().len() + 64 {
                // Mostly deadlines of loads gone: those of the loads still
                // going, again.
                self.down.clear_deadlines();
                for &s in self.arena.active() {
                    let r = self.arena.id(s);
                    if let Load::Loading { started, .. } = self.arena.load(s) {
                        let t = Self::load_timeout_after(timeout, self.arena.cold(s).failures);
                        self.down.deadline(started.plus(t), r);
                    }
                }
                self.down.trim_deadlines();
            }
        } else {
            // Every load and transit, in resource order (the index is by
            // slot).
            due.clear();
            due.extend(self.arena.active().iter().map(|s| self.arena.id(*s)));
            due.sort_unstable();
            if !back {
                // The deadlines were dropped: every load's, again.
                for r in &due {
                    let Some(s) = self.arena.find(*r) else {
                        continue;
                    };
                    if let Load::Loading { started, .. } = self.arena.load(s) {
                        let t = Self::load_timeout_after(timeout, self.arena.cold(s).failures);
                        self.down.deadline(started.plus(t), *r);
                    }
                }
            }
        }
        self.walk(due.len());
        for r in &due {
            let Some(s) = self.arena.find(*r) else {
                continue;
            };
            let class = self.arena.class(s);
            let Load::Loading {
                gen,
                source,
                started,
                ..
            } = self.arena.load(s)
            else {
                continue;
            };
            if now.since(started) < Self::load_timeout_after(timeout, self.arena.cold(s).failures) {
                continue;
            }
            self.arena.set_load(s, Load::Idle);
            match source {
                Source::Network | Source::Derived => {
                    release(&mut self.in_flight[class], &mut self.underflows)
                }
                Source::Local => release(&mut self.local_reads, &mut self.underflows),
            }
            d.cancel.push((*r, gen));
            st.cancelled += 1;
            st.cancels[CancelReason::Timeout.index()] += 1;
            // A load the need had left fails nothing: it is let go.
            if self.arena.cold(s).unneeded_since().is_some() && !batch {
                continue;
            }
            if batch {
                fatal.get_or_insert(SessionError::LoadFailed(*r));
            } else {
                let cold = self.arena.cold_mut(s);
                cold.failures += 1;
                // Not `set_failed`: only a provider says that.
                cold.retry_at = now.plus(backoff(failure, cold.failures, Failure::UnderWay));
                self.troubled.insert(*r);
            }
        }
        if let Some(f) = fatal {
            self.fatal.get_or_insert(f);
        }
        self.scratch.due = due;
    }

    /// Whether `s`, out of every need, may give its place to the present
    /// need's: nothing protects it — not drawn, not the drawable half of a
    /// swap nor of a fade, not an ancestor of the drawn cut, not a load of
    /// the floor's — and no want lists it, a prediction's included.
    pub(super) fn exchangeable(&self, s: Slot, wants: Wants<'_>) -> bool {
        let a = &self.arena;
        a.cold(s).unneeded_since().is_some()
            && wants.get(&a.id(s)).is_none()
            && !self.kept(s)
            && !a.marked(s, Mark::Chain)
            && !a.marked(s, Mark::FloorSet)
    }

    /// Its class's network slots all taken, a wanted load — of the present
    /// need or a preload: a load out of every need is worth less than any
    /// want — takes the slot of a load out of every need
    /// ([`Self::exchangeable`]) that is expected to finish later than the
    /// wanted load would ([`Self::outlasts`]): the one out of the need the
    /// longest, then the lowest resource. That load is cancelled — the
    /// exchange, recorded as [`CancelReason::Exchanged`] — and its slot is
    /// free in the same step. A load out of the need that will land first
    /// keeps its slot: cancelling it would throw away what it has carried
    /// for a slot its landing frees sooner, and its tile, if the camera
    /// comes back, would be fetched whole again. A load out of the need
    /// goes on for as long as nothing waits for its slot: one that comes
    /// back into the need before then was never cancelled, and nothing is
    /// lost to a turn of the camera. Only the loads in flight are looked
    /// at — as many as the quotas let, whatever the view holds — and a
    /// class with nothing to exchange is not looked at again in the step.
    fn exchange_load(
        &mut self,
        now: Micros,
        class: Class,
        wants: Wants<'_>,
        run: &mut StartRun,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        if run.no_exchange[class] {
            return;
        }
        let a = &self.arena;
        let mut walked = 0usize;
        let victim = a
            .loading_slots()
            .inspect(|_| walked += 1)
            .filter(|&s| {
                a.class(s) == class
                    && matches!(
                        a.load(s),
                        Load::Loading {
                            source: Source::Network,
                            ..
                        }
                    )
                    && self.exchangeable(s, wants)
                    && self.outlasts(s, now)
            })
            .filter_map(|s| a.cold(s).unneeded_since().map(|u| (u, a.id(s), s)))
            .min();
        st.work = st.work.saturating_add(sat_u32(walked));
        let Some((_, r, s)) = victim else {
            run.no_exchange[class] = true;
            return;
        };
        let Load::Loading { gen, .. } = self.arena.load(s) else {
            return;
        };
        self.arena.set_load(s, Load::Idle);
        release(&mut self.in_flight[class], &mut self.underflows);
        d.cancel.push((r, gen));
        st.cancelled += 1;
        st.cancels[CancelReason::Exchanged.index()] += 1;
        st.wasted_starts[class] += 1;
        st.levels.wasted[class][level_index(self.arena.level(s))] += 1;
    }

    /// Whether the network load in `s` is expected to finish later than a
    /// load of its class started `now` would. A load is expected to take
    /// the restore cost from the network in force — the specification's,
    /// or the network measured (`Budget::measure`, recorded with the step)
    /// — scaled from the reference size to its class's size ahead: the one
    /// in `s` ends at its start plus that, the wanted one at `now` plus
    /// that. Of one class the two costs are equal, so the load in `s`
    /// outlasts the wanted one exactly when it has already run past its
    /// own: a stalled or a long load, which gives way at once. One that
    /// will land first keeps its slot. No timer: the expectation is read
    /// from the step's inputs, and moves with the network measured.
    fn outlasts(&self, s: Slot, now: Micros) -> bool {
        let Load::Loading { started, .. } = self.arena.load(s) else {
            return false;
        };
        started.plus(self.expected_load(self.arena.class(s))) <= now
    }

    /// What a network load of `class` is expected to take: the restore
    /// cost from the network in force, for the reference size, scaled to
    /// the class's size ahead (`ahead_size`).
    fn expected_load(&self, class: Class) -> Micros {
        let per_ref = self.costed.params.restore.remote;
        let ref_bytes = self.spec.params.ref_bytes.0.max(1);
        let size = self.ahead_size(class).0 .0;
        let us = u128::from(per_ref.0) * u128::from(size) / u128::from(ref_bytes);
        Micros(u64::try_from(us).unwrap_or(u64::MAX))
    }

    /// The envelope's reserve this step (E2), into `eff`: per class, what
    /// the present need has pending — its loads ranked and in flight at
    /// their estimate, its decoded copies at their cost — through the
    /// filter; the decoded tier's, their sum; and the network slots its
    /// ranked loads wait for.
    pub(super) fn envelope_step(
        &mut self,
        eff: &mut Eff,
        jobs: &[(PriorityKey, Job, Want)],
        wants: Wants<'_>,
        st: &mut BudgetStats,
    ) {
        let ref_bytes = self.spec.params.ref_bytes;
        let mut pending = PerClass::splat(Bytes::ZERO);
        let mut waiting = PerClass::splat(0u32);
        let a = &self.arena;
        for (key, job, w) in jobs {
            let r = key.resource;
            if is_preload(w.urgency, r) {
                continue;
            }
            let c = self.class_of(r, w.class);
            match job {
                // A queued ancestor waits on the score's admission, as a
                // preload does: counted once it is in flight.
                Job::Load if w.urgency >= Urgency::Ancestor => {}
                Job::Load => {
                    let at = declared(w).unwrap_or_else(|| self.envelope.estimate(c, ref_bytes));
                    pending[c] = pending[c].plus(at);
                    if key.tier != Tier::Stored {
                        waiting[c] = waiting[c].saturating_add(1);
                    }
                }
                Job::Deliver => {
                    if let Some(cpu) = a.find(r).and_then(|s| a.fresh_cpu(s, self.epoch(r, c))) {
                        pending[c] = pending[c].plus(cpu.cost.gpu);
                    }
                }
            }
        }
        // The loads in flight, by what wants them now: the present need's
        // are pending, the preloads' are counted for the decoded tier
        // (`envelope_use`). Only the loads in flight are looked at: the
        // active slots keep those that ended until the prune, a step at
        // rest would pay for them.
        let mut preloads = PerClass::splat(0u32);
        let mut looked = 0usize;
        for s in a.loading_slots() {
            looked += 1;
            let (r, c) = (a.id(s), a.class(s));
            match wants.get(&r) {
                Some(w) if is_preload(w.urgency, r) => preloads[c] = preloads[c].saturating_add(1),
                Some(w) => {
                    let at = declared(w).unwrap_or_else(|| self.envelope.estimate(c, ref_bytes));
                    pending[c] = pending[c].plus(at);
                }
                None => {}
            }
        }
        self.preloads_loading = preloads;
        st.work = st.work.saturating_add(sat_u32(jobs.len() + looked));
        self.envelope.observe(&self.spec.params.envelope, pending);
        self.ahead = pending;
        eff.env = PerClass::from_fn(|c| self.envelope.reserve(c));
        eff.env_decoded = eff.env.iter().fold(Bytes::ZERO, |x, (_, b)| x.plus(b));
        eff.env_slots = PerClass::from_fn(|c| waiting[c].min(eff.quota[c]));
    }

    /// The places a preload's copy finds this step ([`EnvUse`]). In the
    /// decoded tier: what it releases for none (`Arena::firm_decoded`: what
    /// is on its way to the GPU, what is wanted and nowhere else), the
    /// copies the preloads being loaded will bring (counted by
    /// `envelope_step`), and the room the view works in, the present
    /// need's reserve if it is larger. On the GPU: the room ahead of the
    /// view (`gpu_room_ahead`) that nothing has taken — what the reach
    /// alone keeps there, what is held ahead already, what the present
    /// need has pending (E1), and those same copies fetched and not there
    /// yet, at the size they hold there.
    fn envelope_use(&self, eff: &Eff) -> EnvUse {
        let a = &self.arena;
        let (kept, ahead, firm) = (a.kept_in_reach(), a.ahead().0, a.firm_decoded());
        let loading =
            |c: Class, one: Bytes| Bytes(one.0.saturating_mul(u64::from(self.preloads_loading[c])));
        let decoded = Class::ALL.iter().fold(Bytes::ZERO, |x, c| {
            x.plus(firm[*c]).plus(loading(*c, self.ahead_size(*c).1))
        });
        let taken = PerClass::from_fn(|c| {
            let (gpu, copy) = self.ahead_size(c);
            let fetched = loading(c, gpu).plus(firm[c].scaled(gpu.0, copy.0.max(1)));
            kept[c].plus(ahead[c]).plus(eff.env[c]).plus(fetched)
        });
        EnvUse {
            decoded,
            working: self.view_decoded().max(eff.env_decoded),
            gpu: self.gpu_room_ahead(eff, taken),
        }
    }

    /// Starts the loads: the present need's, picked from the step's ranking
    /// in its order, then those ahead of the view, from the heads of their
    /// lanes (`start_ahead`) — into the places the request heap has left.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start(
        &mut self,
        now: Micros,
        eff: &Eff,
        jobs: &[(PriorityKey, Job, Want)],
        loads: &[u32],
        key_now: &dyn Fn(&Budget, ResourceId) -> Option<PriorityKey>,
        wants: Wants<'_>,
        presence: &dyn PresenceOracle,
        tiles: &SortedMap<TileId, TileNeed>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let mut run = StartRun::default();
        // The starts run before the deliveries: a delivery out of every
        // need found by neither last step is looked for again.
        self.scratch.no_transit_exchange = false;
        let mut claims = std::mem::take(&mut self.scratch.claims);
        self.claims_in(eff, jobs, &mut claims, st);
        let mut next = claims.iter().copied().peekable();
        for &i in loads {
            while let Some(c) = next.next_if(|c| *c < i) {
                self.claim(eff, jobs, c, wants, &mut run, d, st);
            }
            let Some((key, _, w)) = jobs.get(i as usize) else {
                continue;
            };
            self.start_one(
                now, eff, key, w, &mut run, key_now, wants, presence, tiles, d, st,
            );
        }
        for c in next {
            self.claim(eff, jobs, c, wants, &mut run, d, st);
        }
        self.scratch.claims = claims;
        let places = (self.cfg.request_heap as usize).saturating_sub(loads.len());
        self.start_ahead(
            now, eff, places, &mut run, key_now, wants, presence, tiles, d, st,
        );
    }

    /// Into `claims`, the places in `jobs` of the deliveries of copies the
    /// present decoded gate has not admitted (`Spare::Claim`), in the
    /// step's order. None in a batch, which skips the gate.
    fn claims_in(
        &self,
        eff: &Eff,
        jobs: &[(PriorityKey, Job, Want)],
        claims: &mut Vec<u32>,
        st: &mut BudgetStats,
    ) {
        claims.clear();
        if eff.batch || !self.arena.any_claim() {
            return;
        }
        st.work = st.work.saturating_add(sat_u32(jobs.len()));
        let a = &self.arena;
        claims.extend(
            jobs.iter()
                .enumerate()
                .filter(|(_, (key, job, w))| {
                    let r = key.resource;
                    // A preload as `start_one` reads one: a sea is not.
                    let preload =
                        is_preload(w.urgency, r) && !self.class_of(r, w.class).is_optional();
                    *job == Job::Deliver && !preload && a.find(r).is_some_and(|s| a.is_claim(s))
                })
                .map(|(i, _)| u32::try_from(i).unwrap_or(u32::MAX)),
        );
    }

    /// A copy the present need wants, decoded and not admitted by the gate
    /// (a cached copy the need came to want, the twin of a GPU copy
    /// evicted, a preload's copy the view now wants), asks the gate for
    /// its room at its own size, in the step's order with the starts: the
    /// first clause applied to the doors that bring a copy to wait without
    /// a start (#484). Admitted, it is held; refused, it stays what it was
    /// — a copy the tier may release, last — and asks again at the next
    /// step.
    #[allow(clippy::too_many_arguments)]
    fn claim(
        &mut self,
        eff: &Eff,
        jobs: &[(PriorityKey, Job, Want)],
        place: u32,
        wants: Wants<'_>,
        run: &mut StartRun,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let Some((key, _, w)) = jobs.get(place as usize) else {
            return;
        };
        let Some(s) = self.arena.find(key.resource) else {
            return;
        };
        if !self.arena.is_claim(s) {
            return;
        }
        let copy = self.arena.cpu_bytes(s);
        if self.present_has_decoded_room(eff, w, copy, wants, run, d, st) {
            self.arena.admit(s, true);
            if let Some(u) = run.present_decoded.as_mut() {
                *u = u.plus(copy);
            }
        }
    }

    /// Whether the copy of `r`, about to be delivered, may go as far as the
    /// present decoded gate goes: admitted already, not a copy the present
    /// need waits to upload (`Spare::Claim`), or a batch, which skips the
    /// gate — or admitted now, at its own size, with the room the gate
    /// makes for it (`present_has_decoded_room`). A delivery hands its
    /// copy to transit, where it is held whatever the gate said: so every
    /// door to transit asks the gate, not only the step's ranked claims.
    pub(super) fn claim_admitted(
        &mut self,
        eff: &Eff,
        r: ResourceId,
        w: &Want,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let Some(s) = self.arena.find(r) else {
            return true;
        };
        if eff.batch || !self.arena.is_claim(s) {
            return true;
        }
        let copy = self.arena.cpu_bytes(s);
        let mut run = StartRun::default();
        if !self.present_has_decoded_room(eff, w, copy, wants, &mut run, d, st) {
            st.claims_refused += 1;
            return false;
        }
        self.arena.admit(s, true);
        true
    }

    /// Whether the copies of a swap group (D-A1), about to be delivered
    /// together, may all go as far as the present decoded gate goes — and,
    /// only if they may, admits them. Each member is asked in its order as
    /// [`Self::claim_admitted`] asks it, with the room the ones before it
    /// took and the bytes they hold once admitted; but the answer is
    /// decided whole before anything is done ([`Self::plan_group_room`]):
    /// a group one member of which is refused withdraws no delivery,
    /// releases no copy and admits no member. Admitted, the plan is done
    /// in the order the members' own asks would have done it.
    pub(super) fn group_admitted(
        &mut self,
        eff: &Eff,
        members: &[(ResourceId, Want)],
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let Some(acts) = self.plan_group_room(eff, members, wants, st) else {
            st.claims_refused += 1;
            return false;
        };
        for act in acts {
            match act {
                RoomAct::Exchange => {
                    // The planned victim: the first of the same order
                    // (`exchange_transit`), nothing in transit having
                    // changed since the plan was read.
                    self.exchange_transit(wants, d, st);
                }
                RoomAct::Release(s) => self.release_one(s, d, st),
                RoomAct::Admit(s) => self.arena.admit(s, true),
            }
        }
        true
    }

    /// What admitting a swap group's copies takes, read without doing it:
    /// for each member the gate has not admitted, in the group's order,
    /// the deliveries out of every need withdrawn (`exchange_transit`),
    /// then for a hole or the floor the waiting copies of strictly lower
    /// urgency released, as [`Self::present_has_decoded_room`] would take
    /// them, then its admission. `None` when a member is refused: nothing
    /// is to be done.
    fn plan_group_room(
        &self,
        eff: &Eff,
        members: &[(ResourceId, Want)],
        wants: Wants<'_>,
        st: &mut BudgetStats,
    ) -> Option<Vec<RoomAct>> {
        let a = &self.arena;
        let mut acts = Vec::new();
        if eff.batch {
            return Some(acts);
        }
        let claims = members
            .iter()
            .filter_map(|(r, w)| a.find(*r).filter(|&s| a.is_claim(s)).map(|s| (s, w)));
        if claims.clone().next().is_none() {
            return Some(acts);
        }
        // What a fresh count of the gate gives (`present_has_decoded_room`),
        // kept up to date as the plan goes.
        let mut looked = 0u32;
        let held = a.held_decoded();
        let flying = a
            .loading_slots()
            .inspect(|_| looked += 1)
            .filter_map(|s| a.counted(s))
            .fold(Bytes::ZERO, Bytes::plus);
        let mut counted = Class::ALL
            .iter()
            .fold(Bytes::ZERO, |x, c| x.plus(held[*c]))
            .plus(flying);
        // The deliveries out of every need, in the order the exchange
        // withdraws them.
        let mut victims: Vec<(Micros, ResourceId, Slot)> = if self.scratch.no_transit_exchange {
            Vec::new()
        } else {
            a.transit_slots()
                .filter(|&s| self.exchangeable(s, wants))
                .filter_map(|s| a.cold(s).unneeded_since().map(|u| (u, a.id(s), s)))
                .collect()
        };
        victims.sort_unstable();
        let mut victims = victims.into_iter().map(|(.., s)| s);
        let mut released: Vec<Slot> = Vec::new();
        for (s, w) in claims {
            st.work = st.work.saturating_add(looked);
            let copy = a.cpu_bytes(s);
            let fits = |used: Bytes| {
                used == Bytes::ZERO || crate::regulator::fits(used, copy, eff.decoded, Bytes::ZERO)
            };
            let mut used = counted;
            while !fits(used) {
                let Some(v) = victims.next() else {
                    break;
                };
                let freed = a.held_share(v).minus(a.held_share_out_of_transit(v));
                used = used.minus(freed);
                counted = counted.minus(freed);
                acts.push(RoomAct::Exchange);
            }
            if !fits(used) && w.urgency > Urgency::Hole {
                return None;
            }
            let mut after = None;
            while !fits(used) {
                let Some(k) = a.next_spare(Spare::Present, after.as_ref()) else {
                    break;
                };
                after = Some(k);
                let Some(v) = a.find(k.3) else {
                    st.work = st.work.saturating_add(1);
                    continue;
                };
                if released.contains(&v) {
                    continue;
                }
                st.work = st.work.saturating_add(1);
                if a.urgency(v).is_none_or(|u| u <= w.urgency) {
                    continue;
                }
                // What its release takes from the decoded bytes, as the
                // gate's own release counts it; and from the held bytes.
                used = used.minus(a.cpu_bytes(v));
                counted = counted.minus(a.held_share(v));
                released.push(v);
                acts.push(RoomAct::Release(v));
            }
            if !fits(used) {
                return None;
            }
            counted = counted.plus(a.admission_share(s));
            acts.push(RoomAct::Admit(s));
        }
        Some(acts)
    }

    /// Starts the loads ahead of the view: the first of each lane, in the
    /// order of their keys across the lanes, for as long as the `places`
    /// and the lanes last. A lane whose first load is refused on the lane's
    /// terms — no room in the decoded tier for a preload's copy, no slot,
    /// no local read left, an origin held back, a preload no pose asks for
    /// while a load of the present need waits — is left for the step: the
    /// loads behind it would be refused the same, and are not looked at.
    /// So a step looks at what it starts and at one load a lane, however
    /// many wait: a still view whose preloads find no room spends a look a
    /// lane on them, not their number.
    ///
    /// The store is asked again of a load at the head of its lane: its key
    /// was made when it was filed, and a store fills as the session runs.
    /// One whose answer changed is filed again at the next step, at its new
    /// key (`Downstream::refile`), and starts from there.
    #[allow(clippy::too_many_arguments)]
    fn start_ahead(
        &mut self,
        now: Micros,
        eff: &Eff,
        places: usize,
        run: &mut StartRun,
        key_now: &dyn Fn(&Budget, ResourceId) -> Option<PriorityKey>,
        wants: Wants<'_>,
        presence: &dyn PresenceOracle,
        tiles: &SortedMap<TileId, TileNeed>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let mut heads = std::mem::take(&mut self.scratch.heads);
        heads.clear();
        heads.extend(
            self.down
                .lanes()
                .filter(|l| l.read != Read::Decoded)
                .filter_map(|l| self.down.ahead_next(l, None).map(|k| (k, l))),
        );
        let mut looked = heads.len();
        let mut tried = 0usize;
        while tried < places {
            let Some(i) = (0..heads.len()).min_by_key(|i| heads[*i].0) else {
                break;
            };
            let (turn, lane) = heads[i];
            let key = turn.1;
            tried += 1;
            let r = key.resource;
            let outcome = match wants.get(&r) {
                Some(w) if self.tier(r, self.arena.find(r), lane.class, presence) == key.tier => {
                    let w = Want {
                        urgency: key.urgency,
                        ..*w
                    };
                    let outcome = self.start_one(
                        now, eff, &key, &w, run, key_now, wants, presence, tiles, d, st,
                    );
                    if matches!(outcome, Tried::Started) {
                        // It leaves the queue, and its rank the next step.
                        let q = &mut st.levels.queued[w.class][level_index(w.level)]
                            [LoadKind::of(Some(w.urgency)).index()];
                        *q = q.saturating_sub(1);
                        self.ranked_last.push(r);
                    }
                    outcome
                }
                Some(_) => {
                    self.down.refile(r);
                    Tried::Own
                }
                None => Tried::Own,
            };
            match outcome {
                Tried::Lane => {
                    heads.swap_remove(i);
                }
                Tried::Started | Tried::Own => match self.down.ahead_next(lane, Some(turn)) {
                    Some(next) => {
                        heads[i].0 = next;
                        looked += 1;
                    }
                    None => {
                        heads.swap_remove(i);
                    }
                },
            }
        }
        st.heap_len = st.heap_len.saturating_add(sat_u32(tried));
        self.walk(looked);
        self.scratch.heads = heads;
    }

    /// Starts the load of `key`'s resource, wanted as `w`, if its class's
    /// room and slots, its origin and its source's quota let it.
    #[allow(clippy::too_many_arguments)]
    fn start_one(
        &mut self,
        now: Micros,
        eff: &Eff,
        key: &PriorityKey,
        w: &Want,
        run: &mut StartRun,
        key_now: &dyn Fn(&Budget, ResourceId) -> Option<PriorityKey>,
        wants: Wants<'_>,
        presence: &dyn PresenceOracle,
        tiles: &SortedMap<TileId, TileNeed>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> Tried {
        let r = &key.resource;
        let class = self.class_of(*r, w.class);
        // A sea is no speculation: its quota and its envelope are the
        // preloads', and it fits or waits when it is delivered.
        let preload = is_preload(w.urgency, *r) && !class.is_optional();
        // What a pose needs before what none needs yet, on the loads too:
        // while one of the present need's loads waits to start, in any
        // class, the preloads no pose asks for — the
        // reachable floor, an ancestor's drapes, a refresh — start nothing,
        // not from the network, not from the store. The order alone does
        // not hold it: a preload started on a free slot keeps it when the
        // present need asks for it a step later. A load of the present
        // need in flight holds its own slot: it wants no other, and keeps
        // none from anticipation. A pose's own candidates
        // (the forecast's, an exact path's) are the need of a frame to
        // come: they take the slots the present need leaves, and a
        // forecast's gives its slot back to it (`preempt_preload`). The
        // present need's loads start first (`start`), so each is seen
        // before the first preload. The refusal is the lane's: a pose's
        // loads have lanes of their own (`Lane::pose`), so every load of
        // this one waits the same, and is not looked at this step.
        if preload && !eff.batch && run.present_busy && !of_a_pose(w) {
            if key.tier == Tier::Stored {
                run.skipped_stored += 1;
            }
            return Tried::Lane;
        }
        // What the GPU and the decoded tier will hold of it.
        let size = self.start_size(class, w);
        // A network load wanted at all — a preload too — first takes the
        // slot of a load out of every need that would land after it: worth
        // less than any want.
        let network = !matches!(key.tier, Tier::Stored | Tier::Derived);
        // A load of the present need refused its start below waits:
        // anticipation's no pose asks for waits behind it for the rest of
        // the step (`StartRun::present_busy`). One its origin holds back
        // waits on the origin, not on a slot or room: it keeps nothing
        // from anticipation.
        let held = network && self.origin_holds_back(*r, class, now);
        let waits = !eff.batch && w.urgency <= Urgency::Drape && !held;
        if network && !eff.batch && self.in_flight[class] >= eff.quota[class] {
            self.exchange_load(now, class, wants, run, d, st);
        }
        if preload && !eff.batch && !self.preload_has_place(eff, key, class, size, run) {
            return Tried::Lane;
        }
        // What the decoded tier will hold of a present start: its own size
        // where its need tells it, its class's estimate where it does not.
        let copy = if preload || eff.batch {
            size.1
        } else {
            let known = self.arena.find(*r).and_then(|s| self.arena.landed(s));
            self.start_decoded(*r, class, w, known)
        };
        if !preload && !eff.batch && !self.present_has_decoded_room(eff, w, copy, wants, run, d, st)
        {
            run.present_busy |= waits;
            return Tried::Own;
        }
        let source = match key.tier {
            Tier::Stored => Source::Local,
            Tier::Derived => Source::Derived,
            _ => Source::Network,
        };
        let held_back = match source {
            Source::Local => self.local_reads >= eff.local,
            Source::Network => self.origin_holds_back(*r, class, now),
            // A derivation waits for no origin and no store.
            Source::Derived => false,
        };
        if held_back {
            run.present_busy |= waits;
            return Tried::Lane;
        }
        if source == Source::Network
            && !preload
            && !eff.batch
            && !self.lands_within_decoded(eff, class, run)
        {
            // What is already on its way fills the decoded tier: this load
            // waits for room, as a preload does, never below one slot.
            return Tried::Lane;
        }
        if source == Source::Derived && self.in_flight[class] >= eff.quota[class] {
            run.present_busy |= waits;
            // Its class's slots taken: it takes none of another's.
            return Tried::Lane;
        }
        if source == Source::Network {
            // Failing a load out of every need (above), the present need
            // takes a prediction's slot.
            if self.in_flight[class] >= eff.quota[class] {
                if let Some(refused) = self.preempt_preload(w, class, key_now, wants, d, st) {
                    run.present_busy |= waits;
                    return refused;
                }
            }
            // A down origin's probe: the next waits for its delay.
            self.origins
                .started(Origin::of(*r, class), now, &self.cfg.origin);
        }
        let gen = Generation(self.next_gen);
        self.next_gen += 1;
        let epoch = self.epoch(*r, class);
        let s = self.slot_for_load(now, *r, class, w.level, tiles);
        if self.arena.loading(s) {
            st.duplicates_in_flight += 1;
            return Tried::Own;
        }
        let load = Load::Loading {
            gen,
            source,
            started: now,
            epoch,
        };
        self.set_loading(now, s, key, w, load, presence);
        // What the gate let through is held once it lands, at the size it
        // was counted at; a preload's copy is not (the tier lets it go
        // first).
        if preload {
            self.arena.admit(s, false);
        } else {
            self.arena.admit_load(s, copy);
        }
        if w.urgency >= Urgency::Candidate {
            d.scores.push(self.load_event(*r, class, w, key.tier));
        }
        if source == Source::Network {
            if let Some(landing) = run.landing.as_mut() {
                *landing = landing.plus(self.ahead_size(class).1);
            }
        }
        self.count_start(*r, w, class, source, run, st);
        self.count_return(now, r, source, st);
        if preload {
            if let Some(u) = run.env.as_mut() {
                u.take(class, size);
            }
        } else if let Some(u) = run.present_decoded.as_mut() {
            *u = u.plus(copy);
        }
        d.start.push(Start {
            resource: *r,
            gen,
            class,
            source,
        });
        let need = LoadKind::of(Some(w.urgency)) == LoadKind::Need;
        d.timings.queue_waits.push(crate::timings::QueueWait {
            resource: *r,
            gen,
            class,
            level: w.level,
            source,
            need,
            wait: self.queue_clock.started(now, r, need),
        });
        Tried::Started
    }

    /// Whether a preload of `class` has a place that keeps it, and a slot
    /// the present need leaves. Its place is on the GPU, while there is
    /// room there ahead of the view for it and for the copies on their way,
    /// or in the decoded tier: from there its delivery takes it to the GPU
    /// when there is room or a weaker preload to take the place of, and
    /// leaves it waiting, decoded, when there is not (`deliver_ahead`).
    /// With no place for its copy it is not fetched: it would be decoded,
    /// refused, released and read again, every step for as long as the
    /// view stands. It keeps its place in its lane, and the places are
    /// measured again at the next step.
    fn preload_has_place(
        &self,
        eff: &Eff,
        key: &PriorityKey,
        class: Class,
        size: (Bytes, Bytes),
        run: &mut StartRun,
    ) -> bool {
        let stored = key.tier == Tier::Stored;
        let slot =
            stored || self.in_flight[class].saturating_add(eff.env_slots[class]) < eff.quota[class];
        let room = run.env.get_or_insert_with(|| self.envelope_use(eff));
        let placed = room.admits(eff.decoded, class, size) && slot;
        if !placed && stored {
            run.skipped_stored += 1;
        }
        placed
    }

    /// Whether a start of the present need has room for its copy in the
    /// decoded tier (#484): beside what the tier will not release
    /// (`Arena::held_decoded`: the present copies the gate admitted, the
    /// copies in transit) and the copies the loads it admitted in flight
    /// will bring, each at its own size (`start_decoded`), within the
    /// tier's target. A preload's copy, landed or in flight, is not
    /// counted: the tier releases it before the view's. A copy started under this gate is
    /// never released for the target (`release_decoded`): it waits,
    /// decoded, for its upload, and is not read again. With nothing firm
    /// and nothing in flight one copy starts whatever the target, so a
    /// tier smaller than a copy never leaves the view without ground. A
    /// hole or the floor takes the room of the copies of strictly lower
    /// urgency waiting decoded, lowest value first, until its own fits.
    /// Before that, any start of the present need takes the room of the
    /// deliveries out of every need (`exchange_transit`), as a delivery of
    /// it takes their credit: a copy in transit is held by the gate, and
    /// no timer withdraws it.
    #[allow(clippy::too_many_arguments)]
    fn present_has_decoded_room(
        &mut self,
        eff: &Eff,
        w: &Want,
        copy: Bytes,
        wants: Wants<'_>,
        run: &mut StartRun,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let used = *run.present_decoded.get_or_insert_with(|| {
            let a = &self.arena;
            let held = a.held_decoded();
            let held = Class::ALL.iter().fold(Bytes::ZERO, |x, c| x.plus(held[*c]));
            let mut looked = 0u32;
            let flying = a
                .loading_slots()
                .inspect(|_| looked += 1)
                .filter_map(|s| a.counted(s))
                .fold(Bytes::ZERO, Bytes::plus);
            st.work = st.work.saturating_add(looked);
            held.plus(flying)
        });
        let fits = |used: Bytes| {
            used == Bytes::ZERO || crate::regulator::fits(used, copy, eff.decoded, Bytes::ZERO)
        };
        if fits(used) {
            return true;
        }
        let held = |b: &Budget| {
            let held = b.arena.held_decoded();
            Class::ALL.iter().fold(Bytes::ZERO, |x, c| x.plus(held[*c]))
        };
        let mut used = used;
        while !fits(used) {
            let before = held(self);
            if !self.exchange_transit(wants, d, st) {
                break;
            }
            used = used.minus(before.minus(held(self)));
        }
        run.present_decoded = Some(used);
        if fits(used) {
            return true;
        }
        if w.urgency > Urgency::Hole {
            return false;
        }
        let mut after = None;
        while !fits(used) {
            let Some(k) = self.arena.next_spare(Spare::Present, after.as_ref()) else {
                break;
            };
            after = Some(k);
            st.work = st.work.saturating_add(1);
            let Some(s) = self.arena.find(k.3) else {
                continue;
            };
            if self.arena.urgency(s).is_none_or(|u| u <= w.urgency) {
                continue;
            }
            let before = self.ledger.decoded;
            self.release_one(s, d, st);
            used = used.minus(before.minus(self.ledger.decoded));
        }
        run.present_decoded = Some(used);
        fits(used)
    }

    /// Whether a present-need network load of `class` may start without
    /// what is on its way overrunning the decoded tier: the decoded copies
    /// held firm (`Arena::firm_decoded`: on their way to the GPU, wanted
    /// and nowhere else), plus every load in flight at the decoded size a
    /// load of its class is measured to bring (`ahead_size`), plus this
    /// one, within the decoded target in force — itself scaled by pressure
    /// and retarget. A class with nothing in flight always starts one: the
    /// gate slows the ground, it never stops it. So the quota of loads in
    /// flight is a ceiling, and what the device holds at this step the
    /// bound under it.
    fn lands_within_decoded(&self, eff: &Eff, class: Class, run: &mut StartRun) -> bool {
        if self.in_flight[class] == 0 {
            return true;
        }
        let landing = *run.landing.get_or_insert_with(|| self.landing());
        landing.plus(self.ahead_size(class).1) <= eff.decoded
    }

    /// The decoded bytes held firm, and those the loads in flight will
    /// bring, each class's at its measured decoded size per load.
    fn landing(&self) -> Bytes {
        let firm = self.arena.firm_decoded();
        Class::ALL.iter().fold(Bytes::ZERO, |a, c| {
            let one = self.ahead_size(*c).1;
            let coming = Bytes(one.0.saturating_mul(u64::from(self.in_flight[*c])));
            a.plus(firm[*c]).plus(coming)
        })
    }

    /// Its class's quota full, the present need takes the slot of a preload
    /// in flight — a prediction never delays it: a hole takes the slot of
    /// any preload, a swap's blocker or a drawn tile's drape the slot of a
    /// moving pose's prediction only (`predicted`): a preload of the rest's
    /// poses (exact, reachable) is never cancelled by a still camera (I5).
    /// Nothing else preempts. Returns what became of the work when no slot
    /// was taken.
    fn preempt_preload(
        &mut self,
        w: &Want,
        class: Class,
        key_now: &dyn Fn(&Budget, ResourceId) -> Option<PriorityKey>,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> Option<Tried> {
        if w.urgency > Urgency::Drape {
            return Some(Tried::Lane);
        }
        let hole = w.urgency <= Urgency::Hole;
        // A blocker or a drape looks for a prediction only when one may be
        // in flight: a present need waiting on a quota full of present
        // loads costs nothing step after step.
        if !hole && self.preloads_in_flight[class] == 0 {
            return Some(Tried::Own);
        }
        // Every load is indexed in `active` (`start`).
        st.work = st.work.saturating_add(sat_u32(self.arena.active().len()));
        let Some(victim) = self.preemptable(class, hole, key_now, wants) else {
            if !hole {
                // None of this class's loads is a prediction's: none until
                // one starts.
                self.preloads_in_flight[class] = 0;
            }
            return Some(Tried::Own);
        };
        let load = self.arena.find(victim).map(|vs| (vs, self.arena.load(vs)));
        if let Some((vs, Load::Loading { gen, .. })) = load {
            self.arena.set_load(vs, Load::Idle);
            release(&mut self.in_flight[class], &mut self.underflows);
            self.preloads_in_flight[class] = self.preloads_in_flight[class].saturating_sub(1);
            d.cancel.push((victim, gen));
            st.cancelled += 1;
            st.cancels[CancelReason::Preempted.index()] += 1;
        }
        None
    }

    /// The least urgent of `class`'s network loads in flight that the
    /// present need may take the slot of: a moving pose's prediction, and,
    /// for a `hole`, any candidate's, an ancestor's or a refresh's.
    fn preemptable(
        &self,
        class: Class,
        hole: bool,
        key_now: &dyn Fn(&Budget, ResourceId) -> Option<PriorityKey>,
        wants: Wants<'_>,
    ) -> Option<ResourceId> {
        let a = &self.arena;
        let on_network = |vs: Slot| {
            matches!(
                a.load(vs),
                Load::Loading {
                    source: Source::Network,
                    ..
                }
            )
        };
        let yields = |vs: Slot, vr: ResourceId| {
            wants.get(&vr).is_some_and(|vw| {
                (hole && vw.urgency == Urgency::Candidate)
                    || predicted(vw)
                    || (hole && vw.urgency == Urgency::Ancestor)
            }) || (hole && a.stale_gpu(vs, self.epoch(vr, class)))
        };
        a.active()
            .iter()
            .map(|&vs| (vs, a.id(vs)))
            .filter(|&(vs, vr)| a.class(vs) == class && on_network(vs) && yields(vs, vr))
            .filter_map(|(_, vr)| key_now(self, vr).map(|k| (k, vr)))
            .max()
            .map(|(_, vr)| vr)
    }

    /// `r`'s slot, made if it has none: a new slot joins the newest group,
    /// `now`'s.
    fn slot_for_load(
        &mut self,
        now: Micros,
        r: ResourceId,
        class: Class,
        level: u32,
        tiles: &SortedMap<TileId, TileNeed>,
    ) -> Slot {
        if let Some(s) = self.arena.find(r) {
            return s;
        }
        self.newest_at(now);
        let s = self.arena.find_or_insert(r, class, level, now);
        self.mark_firm_made(s);
        self.arena.mark(s, Mark::Wanted, true);
        self.made(r);
        self.tile_slot(r.tile(), true, tiles);
        s
    }

    /// `s` is loading from `now`: wanted, ranked at `key`, listed among
    /// the loads in flight, and due to be cancelled past its timeout.
    fn set_loading(
        &mut self,
        now: Micros,
        s: Slot,
        key: &PriorityKey,
        w: &Want,
        load: Load,
        presence: &dyn PresenceOracle,
    ) {
        let r = key.resource;
        let derived = matches!(r, ResourceId::Sea { .. });
        let cold = self.arena.cold_mut(s);
        if cold.presence.is_none() && !cold.store_missed && !derived {
            cold.presence = Some(presence.holds(r));
        }
        cold.first_wanted_or(now);
        cold.set_unneeded_since(None);
        self.arena.touch(s, now);
        self.arena.set_rank(s, Some(w.urgency), Some(Rank::of(key)));
        self.arena.set_load(s, load);
        if self.is_floor(w.class, w.level) {
            self.arena.mark(s, Mark::FloorSet, true);
        }
        self.arena.list_active(s);
        let timeout = Self::load_timeout_after(self.cfg.load_timeout, self.arena.cold(s).failures);
        self.deadline(now.plus(timeout), r);
    }

    /// A load of `r` started from `source`: its class's slot or a local
    /// read is taken, and the step's counts follow.
    fn count_start(
        &mut self,
        r: ResourceId,
        w: &Want,
        class: Class,
        source: Source,
        run: &mut StartRun,
        st: &mut BudgetStats,
    ) {
        st.levels.starts[class][level_index(w.level)] += 1;
        if let Some(l) = r.layer() {
            st.layers.requests[layer_index(l)][source.index()] += 1;
        }
        st.starts[class][source.index()] += 1;
        match source {
            Source::Network => {
                self.in_flight[class] += 1;
                if predicted(w) {
                    self.preloads_in_flight[class] += 1;
                }
                st.started_network += 1;
                st.local_waits += run.skipped_stored;
                run.skipped_stored = 0;
            }
            Source::Local => {
                self.local_reads += 1;
                st.started_local += 1;
            }
            // A derivation holds one of its class's slots.
            Source::Derived => self.in_flight[class] += 1,
        }
    }

    /// `r` is read again after it was let go: within the thrash window,
    /// back from a local store is a demotion paying off; back from the
    /// network is thrash.
    fn count_return(&mut self, now: Micros, r: &ResourceId, source: Source, st: &mut BudgetStats) {
        let Some(t) = self.recent.remove(r) else {
            return;
        };
        // An entry behind the horizon has left the window already.
        if t < self.recent_horizon || now.since(t) > THRASH_WINDOW {
            return;
        }
        match source {
            Source::Network => st.thrash += 1,
            Source::Local => st.rereads += 1,
            // Derived again from what is held: neither a fetch nor a read.
            Source::Derived => {}
        }
    }
}

/// One thing a swap group's admission does ([`Budget::group_admitted`]),
/// in the order its members' asks of the gate would have done it.
enum RoomAct {
    /// Withdraws the first delivery out of every need (`exchange_transit`).
    Exchange,
    /// Releases a waiting copy of lower urgency.
    Release(Slot),
    /// Admits a member's copy.
    Admit(Slot),
}
