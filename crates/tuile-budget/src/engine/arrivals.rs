// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The step's arrivals and its need: the recorded events applied in a
//! canonical order, then the need read and the camera's reach marked on the
//! copies.

use crate::cost::{within_drift, Cost};
use crate::error::SessionError;
use crate::need_state::NeedState;
use crate::origin::Origin;
use crate::state::{CpuCopy, Gpu, Load, Mark, Slot};
use crate::stats::{layer_index, level_index, BudgetStats};
use crate::tier::{Presence, Source};
use crate::types::{
    sat_u32, Bytes, Class, Failure, Generation, LayerId, Micros, Policy, ResourceId,
};
use crate::{Budget, Event, FrameInput, NeedInput};

use super::{backoff, latency_bucket, release};

impl Budget {
    /// The arrivals (step 1): the events recorded since the last step, in a
    /// canonical order, each handed to what it is — a load that answered,
    /// failed or missed its store, an upload acknowledged or discarded, a
    /// compression done.
    pub(crate) fn apply_events(&mut self, now: Micros, st: &mut BudgetStats) {
        let mut events = std::mem::take(&mut self.events);
        // Events are compared whole: equal ones are identical, and an
        // unstable sort orders them as a stable one would.
        events.sort_unstable();
        // The origins that answered after they were down.
        let mut back: Vec<Origin> = Vec::new();
        for &ev in &events {
            match ev {
                Event::Loaded(r, g, cost) => self.apply_loaded(now, r, g, cost, &mut back, st),
                Event::Failed(r, g, why) => self.apply_failed(now, r, g, why, &mut back, st),
                Event::StoreMiss(r, g) => self.apply_store_miss(r, g, st),
                Event::Drawable(r, g, actual) => self.apply_drawable(r, g, actual, st),
                Event::Compressed(r, g, actual) => self.compress_done(r, g, actual, st),
                Event::Discarded(r, g) => self.apply_discarded(now, r, g),
            }
        }
        events.clear();
        self.events = events;
        for o in back {
            self.retry_origin(o, now);
        }
    }

    /// The load of generation `g` in flight for `s`, if that is the one in
    /// flight: its source, when it started, and the epoch it was started at.
    fn loading(&self, s: Slot, g: Generation) -> Option<(Source, Micros, u64)> {
        match self.arena.load(s) {
            Load::Loading {
                gen,
                source,
                started,
                epoch,
            } if gen == g => Some((source, started, epoch)),
            _ => None,
        }
    }

    /// Gives back what a load from `source` held: its class's slot, or a
    /// local read.
    pub(super) fn release_load(&mut self, class: Class, source: Source) {
        match source {
            Source::Network | Source::Derived => {
                release(&mut self.in_flight[class], &mut self.underflows)
            }
            Source::Local => release(&mut self.local_reads, &mut self.underflows),
        }
    }

    /// `r`'s load answered with a decoded copy of `cost`: the copy is kept,
    /// the load's slot or read given back. An answer to a load that is no
    /// longer the one in flight is stale.
    fn apply_loaded(
        &mut self,
        now: Micros,
        r: ResourceId,
        g: Generation,
        cost: Cost,
        back: &mut Vec<Origin>,
        st: &mut BudgetStats,
    ) {
        let Some(s) = self.arena.find(r) else {
            st.stale += 1;
            return;
        };
        let Some((source, started, epoch)) = self.loading(s, g) else {
            st.stale += 1;
            return;
        };
        let class = self.arena.class(s);
        // What the gate admitted the load at, read before the load ends.
        let counted = self.arena.counted(s);
        // The answer of a down origin: its resources that back off are
        // retried (`origin`). Not an expired copy's load, which the store
        // may have served for an origin that cannot answer.
        if source == Source::Network
            && !self.arena.cold(s).store_missed
            && self.origins.answered(Origin::of(r, class))
        {
            back.push(Origin::of(r, class));
        }
        self.arena.set_load(s, Load::Idle);
        self.release_load(class, source);
        if source == Source::Local {
            st.network_bytes_avoided = st.network_bytes_avoided.plus(cost.gpu);
        }
        // The largest decoded copy of its class landed lately: what a
        // start of a class whose size only its landing tells is counted
        // at.
        self.envelope
            .learn_peak(&self.spec.params.envelope, class, cost.transfer);
        // The decoded bytes per texel a drape landed at: what the next
        // drapes' starts are counted at, each at its own side.
        if let Some((units, base)) = self.drape_units(r, self.arena.level(s)) {
            self.envelope
                .learn_scaled(class, cost.transfer, units, base);
        }
        self.arena.put_cpu(
            s,
            &mut self.ledger,
            CpuCopy {
                gen: g,
                cost,
                epoch,
                delivered_before: false,
            },
        );
        // An admission is for the size the gate counted (#484): a copy that
        // lands larger has not passed the gate at its size. It lands as a
        // claim, and asks the gate at its own size in the step's order —
        // held if there is room, else let go last when the tier must.
        if counted.is_some_and(|c| cost.transfer > c) && self.cfg.policy != Policy::Batch {
            self.arena.admit(s, false);
        }
        let cold = self.arena.cold_mut(s);
        cold.failures = 0;
        cold.set_failed(false);
        cold.store_missed = false;
        st.completed += 1;
        st.levels.completions[class][level_index(self.arena.level(s))] += 1;
        if let Some(l) = self.arena.id(s).layer() {
            st.layers.completions[layer_index(l)] += 1;
        }
        st.latency_ms[latency_bucket(now.since(started))] += 1;
    }

    /// `r`'s load failed for `why`: its slot or read is given back, and it
    /// backs off before its next attempt — or ends the session, in a batch.
    /// A load its origin answered as under way is an answer of that origin,
    /// as a landing is (`back`), not a failure of it.
    fn apply_failed(
        &mut self,
        now: Micros,
        r: ResourceId,
        g: Generation,
        why: Failure,
        back: &mut Vec<Origin>,
        st: &mut BudgetStats,
    ) {
        let Some(s) = self.arena.find(r) else {
            return;
        };
        let Some((source, _, _)) = self.loading(s, g) else {
            return;
        };
        self.arena.set_load(s, Load::Idle);
        let class = self.arena.class(s);
        self.release_load(class, source);
        st.failed += 1;
        st.failures[class][why.index()] += 1;
        if let Some(l) = r.layer() {
            st.layers.failures[layer_index(l)] += 1;
        }
        if self.cfg.policy == Policy::Batch {
            self.fatal.get_or_insert(SessionError::LoadFailed(r));
            return;
        }
        if source == Source::Network {
            let o = Origin::of(r, class);
            if why != Failure::UnderWay {
                self.origins.failed(o, now, &self.cfg.origin);
            } else if !self.arena.cold(s).store_missed && self.origins.answered(o) {
                // An origin that says "wait" is alive: up again, as on a
                // landing (an expired copy's load excepted, as there).
                back.push(o);
            }
        }
        let cold = self.arena.cold_mut(s);
        cold.failures += 1;
        if why != Failure::UnderWay {
            cold.set_failed(true);
        }
        cold.retry_at = now.plus(backoff(self.cfg.failure, cold.failures, why));
        self.troubled.insert(r);
    }

    /// The local store did not hold `r` after all: its read is given back,
    /// and it is known absent from there.
    fn apply_store_miss(&mut self, r: ResourceId, g: Generation, st: &mut BudgetStats) {
        let Some(s) = self.arena.find(r) else {
            return;
        };
        let Some((Source::Local, _, _)) = self.loading(s, g) else {
            return;
        };
        self.arena.set_load(s, Load::Idle);
        release(&mut self.local_reads, &mut self.underflows);
        let cold = self.arena.cold_mut(s);
        cold.store_missed = true;
        cold.presence = Some(Presence::Absent);
        self.arena.note_tier(s);
        st.store_misses += 1;
    }

    /// The consumer uploaded `r` at generation `g`, holding `actual` bytes
    /// on the GPU.
    fn apply_drawable(
        &mut self,
        r: ResourceId,
        g: Generation,
        actual: Bytes,
        st: &mut BudgetStats,
    ) {
        let Some(s) = self.arena.find(r) else {
            // Uploaded although its delivery was withdrawn and its slot is
            // gone: the GPU holds a copy nothing tracks; the step evicts it
            // (a consumer a message late, the web's worker, uploads what it
            // was handed before it reads the withdrawal).
            st.stale += 1;
            if self.cfg.policy == Policy::Interactive {
                self.orphans.push(r);
            }
            return;
        };
        // The cost it was delivered at, once drawable: what the compression
        // reads of it (CB9).
        let landed = if self.arena.transit(s).is_some_and(|t| t.gen == g) {
            self.land_delivery(s, g, actual, st)
        } else if !self.arena.has_transit(s) && !self.arena.has_gpu(s) {
            self.land_withdrawn(r, s, g, actual)
        } else {
            st.stale += 1;
            None
        };
        if self.arena.has_gpu(s) {
            self.landed_in_reach(s);
            // A sea that lands after its drape has gone goes at the step.
            if r.sea_drape().is_some_and(|drape| !self.drawable(drape)) {
                self.dependents.push(r);
            }
        }
        if let Some(cost) = landed {
            self.compress_admit(r, g, cost, actual);
        }
    }

    /// The delivery in transit for `s` was uploaded: its copy is on the GPU
    /// at the `actual` bytes it holds there. Returns the cost it was
    /// delivered at.
    fn land_delivery(
        &mut self,
        s: Slot,
        g: Generation,
        actual: Bytes,
        st: &mut BudgetStats,
    ) -> Option<Cost> {
        let a = &mut self.arena;
        let mut landed = None;
        if let Some(t) = a.take_transit(s, &mut self.ledger) {
            landed = Some(t.cost);
            if t.cost.is_fallback(actual) {
                // An encode that fell back to the form it crossed in:
                // charged as it is held, and not the estimator's error.
                st.fallbacks[a.class(s)] += 1;
            } else if !within_drift(t.cost.gpu, actual) {
                st.drift_exceeded[a.class(s)] += 1;
            }
            a.put_gpu(
                s,
                &mut self.ledger,
                Gpu {
                    gen: g,
                    bytes: actual,
                    epoch: t.epoch,
                },
            );
        }
        a.mark_delivered(s, g);
        landed
    }

    /// `r` was uploaded although its delivery was withdrawn: the GPU holds
    /// it, so the ledger does — its decoded copy kept or not (released
    /// since the withdrawal, the copy on the GPU is the same content: of
    /// the epoch the copy had, or the epoch now). Returns the cost it was
    /// delivered at, while its decoded copy is still there to say.
    fn land_withdrawn(
        &mut self,
        r: ResourceId,
        s: Slot,
        g: Generation,
        actual: Bytes,
    ) -> Option<Cost> {
        // The epoch now, for a copy whose delivery is forgotten.
        let epoch_now = self.epoch(r, self.arena.class(s));
        let a = &mut self.arena;
        let same = a.cpu(s).filter(|c| c.gen == g);
        let epoch = same.map_or(epoch_now, |c| c.epoch);
        let landed = same.map(|c| c.cost);
        a.put_gpu(
            s,
            &mut self.ledger,
            Gpu {
                gen: g,
                bytes: actual,
                epoch,
            },
        );
        landed
    }

    /// The consumer discarded the delivery of `r` in transit: it is taken
    /// back, and delivered again after a backoff.
    fn apply_discarded(&mut self, now: Micros, r: ResourceId, g: Generation) {
        let Some(s) = self.arena.find(r) else {
            return;
        };
        if self.arena.transit(s).is_some_and(|t| t.gen == g) {
            self.arena.take_transit(s, &mut self.ledger);
            let cold = self.arena.cold_mut(s);
            cold.discards = cold.discards.saturating_add(1);
            let discards = u32::from(cold.discards);
            cold.deliver_after = now.plus(backoff(self.cfg.failure, discards, Failure::Transient));
        }
    }

    /// `o` answered after it was down: every resource of it backing off is
    /// due at `now` — wanted now or not yet (a drape whose tile's mesh is
    /// still on its way) — its work read again this step, and the prune
    /// free to let go of the ones the view left. Its failure count stays
    /// (the load timeout it earned, the next backoff). A walk of every
    /// slot, once per origin that comes back.
    fn retry_origin(&mut self, o: Origin, now: Micros) {
        let mut due = std::mem::take(&mut self.scratch.origin_due);
        due.clear();
        due.extend(self.arena.iter().filter(|&s| {
            self.arena.backing_off(s, now) && Origin::of(self.arena.id(s), self.arena.class(s)) == o
        }));
        self.walk(self.arena.len());
        for &s in &due {
            self.arena.cold_mut(s).retry_at = now;
            self.arena.note_work(s);
        }
        self.scratch.origin_due = due;
    }

    /// Whether `r`'s load waits for its origin, down and between two probes
    /// (`origin`). A resource whose stored copy expired is never held back:
    /// its load serves that copy when the origin cannot answer.
    pub(super) fn origin_holds_back(&self, r: ResourceId, class: Class, now: Micros) -> bool {
        self.origins.any_down()
            && self.origins.blocks(Origin::of(r, class), now)
            && !self
                .arena
                .find(r)
                .is_some_and(|s| self.arena.cold(s).store_missed)
    }

    // 2. The need: the one kept, changed by what the step is told.
    pub(super) fn read_need(
        &mut self,
        need: &mut NeedState,
        input: &FrameInput<'_>,
        st: &mut BudgetStats,
    ) {
        // The tree positions of the tiles that entered or changed; what a
        // tile that did not change told the budget is already known.
        let named = match input.need {
            NeedInput::Full(n) => need.apply_full(n, &mut self.tiles),
            NeedInput::Delta(d) => need.apply_delta(d, &mut self.tiles),
        };
        #[cfg(debug_assertions)]
        for (t, info) in need.positions() {
            assert_eq!(
                self.tiles.get(&t),
                Some(&info),
                "the tree position of {t:?} is the whole need's"
            );
        }
        st.rejected_inputs = st.rejected_inputs.saturating_add(sat_u32(need.rejected()));
        st.work = st.work.saturating_add(named);
        self.mark_reach(need);
    }

    /// The camera's reach on the copies the GPU holds (`Mark::Reach`): the
    /// tiles that entered it or left it at this step mark their mesh and
    /// their drapes (and the drapes' seas) there, or stop marking them. A copy that lands is
    /// marked as it lands (`landed_in_reach`); a copy that leaves loses its
    /// mark with it. The mark is all a walk reads of the reach
    /// afterwards: what the reach keeps is in orders of its own, and costs
    /// a step only when it changes.
    fn mark_reach(&mut self, need: &NeedState) {
        let moved = need.reached();
        self.walk(moved.len());
        let mut drapes = std::mem::take(&mut self.scratch.reached);
        for &(t, within) in moved {
            if let Some(s) = self.arena.find(ResourceId::Mesh(t)) {
                self.arena.mark(s, Mark::Reach, within);
            }
            // Its drapes on the GPU, whatever their layer and level: a
            // range of the arena's ordered index.
            let lo = ResourceId::drape(t, LayerId(0), 0);
            let hi = ResourceId::drape(t, LayerId(u16::MAX), u32::MAX);
            drapes.clear();
            drapes.extend(self.arena.gpu_drapes(lo..=hi));
            self.walk(drapes.len());
            for r in &drapes {
                if let Some(s) = self.arena.find(*r) {
                    self.arena.mark(s, Mark::Reach, within);
                }
                // And the drape's sea, on the GPU with it.
                let sea = ResourceId::sea_of(*r).and_then(|x| self.arena.find(x));
                if let Some(s) = sea.filter(|s| self.arena.has_gpu(*s)) {
                    self.arena.mark(s, Mark::Reach, within);
                }
            }
        }
        drapes.clear();
        self.scratch.reached = drapes;
    }

    /// A copy of `s` landed on the GPU: it is within the camera's reach, or
    /// not, as the need last listed its tile.
    fn landed_in_reach(&mut self, s: Slot) {
        let within = self.need.reach().contains_key(&self.arena.id(s).tile());
        self.arena.mark(s, Mark::Reach, within);
    }
}
