// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Deliveries: decoded copies handed to the consumer within the credit,
//! the target, the hard limit and its reserve, and the upload plan.

use std::cmp::Reverse;

use crate::cost::Cost;
use crate::decisions::{Decisions, UploadPlan};
use crate::downstream::{Read, Wants};
use crate::need::Membership;
use crate::need_state::TileNeed;
use crate::priority::{PriorityKey, Urgency};
use crate::sorted::SortedMap;
use crate::state::{CpuCopy, Slot, Transit};
use crate::stats::{layer_index, BudgetStats, CancelReason};
use crate::tier::Tier;
use crate::types::{sat_u32, Bytes, Class, Micros, ResourceId, TileId};
use crate::Budget;

use super::{floor_group, is_preload, Eff, Grouped, Job, Tried, Want};

impl Budget {
    /// Delivers the present need's, picked from the step's ranking in its
    /// order, then the preloads' that wait decoded for a place on the GPU,
    /// from the heads of their lanes (`deliver_ahead`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn deliver(
        &mut self,
        now: Micros,
        eff: &Eff,
        jobs: &[(PriorityKey, Job, Want)],
        picked: &[u32],
        tiles: &SortedMap<TileId, TileNeed>,
        coarsening: &SortedMap<TileId, ()>,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> (bool, bool) {
        let mut flags = (false, false);
        self.scratch.no_transit_exchange = false;
        for (key, _, w) in picked.iter().filter_map(|i| jobs.get(*i as usize)) {
            self.deliver_job(
                now,
                eff,
                key.resource,
                w,
                tiles,
                coarsening,
                wants,
                d,
                st,
                &mut flags,
            );
        }
        self.deliver_ahead(now, eff, tiles, coarsening, wants, d, st, &mut flags);
        flags
    }

    /// Delivers the preloads that wait decoded for a place on the GPU: the
    /// first of each lane, the most likely used first across the lanes
    /// ([`Filed::turn`]), for as long as the lanes last. A lane whose first
    /// delivery is refused — the delivery credit or the frame's upload lane
    /// taken, the present need short of room, no place under its class's
    /// line and none to take from a weaker preload (`make_room_ahead`) — is
    /// left for the step: those behind it, no more likely used, would be
    /// refused the same, and are not looked at. So a step looks at what it
    /// delivers and at one delivery a lane, however many wait; and each
    /// waits where it is, decoded, in its place in the order, with no clock
    /// to wake it: the step that finds it room delivers it.
    #[allow(clippy::too_many_arguments)]
    fn deliver_ahead(
        &mut self,
        now: Micros,
        eff: &Eff,
        tiles: &SortedMap<TileId, TileNeed>,
        coarsening: &SortedMap<TileId, ()>,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
        flags: &mut (bool, bool),
    ) {
        let mut heads = std::mem::take(&mut self.scratch.heads);
        heads.clear();
        heads.extend(
            self.down
                .lanes()
                .filter(|l| l.read == Read::Decoded)
                .filter_map(|l| self.down.ahead_next(l, None).map(|k| (k, l))),
        );
        let mut looked = heads.len();
        while let Some(i) = (0..heads.len()).min_by_key(|i| heads[*i].0) {
            let (turn, lane) = heads[i];
            let key = turn.1;
            let r = key.resource;
            let outcome = match wants.get(&r) {
                Some(w) => {
                    let w = Want {
                        urgency: key.urgency,
                        ..*w
                    };
                    self.deliver_job(now, eff, r, &w, tiles, coarsening, wants, d, st, flags)
                }
                None => Tried::Own,
            };
            let next = match outcome {
                Tried::Lane => None,
                Tried::Started | Tried::Own => self.down.ahead_next(lane, Some(turn)),
            };
            match next {
                Some(next) => {
                    heads[i].0 = next;
                    looked += 1;
                }
                None => {
                    heads.swap_remove(i);
                }
            }
        }
        self.walk(looked);
        self.scratch.heads = heads;
    }

    /// Delivers `r`, wanted as `w` — with its swap group when it is of the
    /// floor's.
    #[allow(clippy::too_many_arguments)]
    fn deliver_job(
        &mut self,
        now: Micros,
        eff: &Eff,
        r: ResourceId,
        w: &Want,
        tiles: &SortedMap<TileId, TileNeed>,
        coarsening: &SortedMap<TileId, ()>,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
        flags: &mut (bool, bool),
    ) -> Tried {
        let Some(group) = floor_group(tiles, r, |c, l| self.is_floor(c, l)) else {
            return self.deliver_one(now, eff, r, w, coarsening, wants, d, st, flags);
        };
        // A floor mesh and its drapes are one swap group (D-A1): none
        // goes until every one is loaded, then they go together.
        let a = &self.arena;
        let ready = group.clone().all(|m| {
            a.find(m).is_some_and(|s| {
                a.has_gpu(s)
                    || a.has_transit(s)
                    || a.fresh_cpu(s, self.epoch(m, a.class(s))).is_some()
            })
        });
        // The members' copies the decoded gate has not admitted ask it
        // first (`deliver_one`), as one: refused, the group waits whole,
        // decoded, and nothing was done for it — no delivery withdrawn, no
        // copy released, no member admitted (`group_admitted`).
        let ready = ready && {
            let members: Vec<(ResourceId, Want)> = group
                .clone()
                .map(|m| (m, wants.get(&m).copied().unwrap_or(*w)))
                .collect();
            self.group_admitted(eff, &members, wants, d, st)
        };
        if ready {
            for m in group {
                let mw = wants.get(&m).copied().unwrap_or(*w);
                self.deliver_one(now, eff, m, &mw, coarsening, wants, d, st, flags);
            }
        }
        Tried::Own
    }

    /// The delivery credit full, a wanted delivery — a preload's too —
    /// takes the credit of a delivery out of every need ([`Self::exchangeable`]):
    /// handed to the consumer and not yet drawn, the one out of the need
    /// the longest, then the lowest resource. It is withdrawn — the
    /// exchange, recorded as [`CancelReason::Exchanged`] — and its bytes
    /// leave the credit in the same step. A start of the present need that
    /// the decoded gate refuses takes the room it holds the same way
    /// (`present_has_decoded_room`). A delivery out of the need is never
    /// withdrawn while nothing waits for its credit or its room. Only the
    /// deliveries in transit are looked at — as many as the credit lets,
    /// whatever the view holds. Returns whether one was withdrawn; a step
    /// with none to withdraw does not look again.
    pub(super) fn exchange_transit(
        &mut self,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        if self.scratch.no_transit_exchange {
            return false;
        }
        let a = &self.arena;
        let victim = a
            .transit_slots()
            .filter(|&s| self.exchangeable(s, wants))
            .filter_map(|s| a.cold(s).unneeded_since().map(|u| (u, a.id(s), s)))
            .min();
        st.work = st.work.saturating_add(sat_u32(a.transits_len()));
        let Some((_, r, s)) = victim else {
            self.scratch.no_transit_exchange = true;
            return false;
        };
        let Some(t) = self.arena.take_transit(s, &mut self.ledger) else {
            self.scratch.no_transit_exchange = true;
            return false;
        };
        d.cancel.push((r, t.gen));
        st.cancelled += 1;
        st.cancels[CancelReason::Exchanged.index()] += 1;
        true
    }

    /// Delivers `r` if it is decoded, not yet on its way, and fits the
    /// credit and its class's limit. `flags`: (blocked, strained). A
    /// preload refused is refused on its lane's terms ([`Tried::Lane`]).
    #[allow(clippy::too_many_arguments)]
    fn deliver_one(
        &mut self,
        now: Micros,
        eff: &Eff,
        r: ResourceId,
        w: &Want,
        coarsening: &SortedMap<TileId, ()>,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
        flags: &mut (bool, bool),
    ) -> Tried {
        let Some((s, c)) = self.deliverable(r) else {
            return Tried::Own;
        };
        // In transit a copy is held whatever the decoded gate said: one the
        // present need wants that the gate has not admitted asks it here,
        // with the room a hole or the floor may take from copies of lower
        // urgency (`claim_admitted`), wherever its delivery was found — a
        // ranked one, one waiting ahead in a lane. Refused, it stays a copy
        // the tier may release, and asks again at the next delivery.
        if !self.claim_admitted(eff, r, w, wants, d, st) {
            return Tried::Own;
        }
        let class = self.arena.class(s);
        let credit_ok = |b: &Budget| {
            b.ledger.in_transit == Bytes::ZERO
                || b.ledger.in_transit.plus(c.cost.staging) <= b.cfg.delivery_credit
        };
        // A wanted delivery, a preload's too, takes the credit of
        // deliveries out of every need, one at a time, for as long as it
        // waits for it.
        while !credit_ok(self) {
            if eff.batch || !self.exchange_transit(wants, d, st) {
                return Tried::Lane;
            }
        }
        if !eff.batch {
            let shrinking = matches!(r, ResourceId::Mesh(t) if coarsening.contains_key(&t));
            let urgent = matches!(w.urgency, Urgency::Floor | Urgency::Hole | Urgency::Drape);
            let preload = is_preload(w.urgency, r);
            if preload && self.preload_waits(eff, class, c.cost, *flags) {
                return Tried::Lane;
            }
            let mut limit = self.delivery_limit(eff, class, shrinking, urgent, preload);
            let peak = c.cost.gpu.plus(c.cost.transient);
            // A class the scene needs, held back by the pool's optional
            // bytes: those nothing protects give their room first.
            if !class.is_optional() && self.ledger.gpu[class].plus(peak) > limit {
                let short = self.ledger.gpu[class].plus(peak).minus(limit);
                if self.yield_optional(now, eff, class, short, wants, d, st) {
                    limit = self.delivery_limit(eff, class, shrinking, urgent, preload);
                }
            }
            let mut strain = false;
            let prob = crate::value::probability(&self.spec, w.urgency, &w.q);
            // The present need weighed by its place on screen, as what it
            // would displace is (`downstream`'s places).
            let prob = if w.urgency <= Urgency::Drape {
                let screen = crate::value::screen_weight(&self.spec, w.q.centrality);
                u32::try_from(u64::from(prob) * screen / 1_000)
                    .unwrap_or(prob)
                    .max(1)
            } else {
                prob
            };
            // Within the camera's reach, its level: coverage before detail
            // there (`claim`).
            let within = wants.reaches(&r).then(|| self.arena.level(s));
            // Room for its peak: resident, and what an encode on the GPU
            // holds beside it until it has run.
            let ok = self.make_room(
                now,
                class,
                c.cost.gpu.plus(c.cost.transient),
                limit,
                w.urgency,
                (prob, within),
                wants,
                d,
                st,
                &mut strain,
            );
            if strain && w.urgency <= Urgency::Blocker {
                flags.1 = true;
            }
            if !ok {
                // A preload with no room and none to take waits where it
                // is, decoded, at its place in its lane (`deliver_ahead`).
                // One the pool's optional bytes alone hold back is no
                // strain of the scene's — the optional classes are shed at
                // the next step, and give their room — and never relaxes
                // the detail (I-S4).
                let held_back = urgent || shrinking;
                if held_back && self.optional_in_way(eff, class, peak, limit) {
                    self.optional_in_way = true;
                } else {
                    flags.0 |= held_back;
                }
                return Tried::Lane;
            }
        }
        self.send(r, s, w, c, d, st);
        Tried::Started
    }

    /// The GPU bytes the optional members of `class`'s pool hold.
    fn pooled_optional(&self, eff: &Eff, class: Class) -> Bytes {
        let Some(p) = eff.pool.filter(|p| p.members[class]) else {
            return Bytes::ZERO;
        };
        Class::ALL
            .iter()
            .filter(|c| c.is_optional() && p.members[**c])
            .fold(Bytes::ZERO, |a, c| a.plus(self.ledger.gpu[*c]))
    }

    /// Whether `class`, a class the scene needs, would take `peak` bytes
    /// under `limit` but for its pool's optional bytes.
    fn optional_in_way(&self, eff: &Eff, class: Class, peak: Bytes, limit: Bytes) -> bool {
        let optional = self.pooled_optional(eff, class);
        !class.is_optional()
            && optional > Bytes::ZERO
            && self.ledger.gpu[class].plus(peak) <= limit.plus(optional)
    }

    /// Evicts the optional members' GPU copies of `class`'s pool that
    /// nothing keeps — not drawn, in no swap, not in transit — in eviction
    /// order, until `short` bytes are given back or none is left: the room
    /// a class the scene needs takes before it waits. Returns whether any
    /// went.
    #[allow(clippy::too_many_arguments)]
    fn yield_optional(
        &mut self,
        now: Micros,
        eff: &Eff,
        class: Class,
        short: Bytes,
        wants: Wants<'_>,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) -> bool {
        let optional = |c: Class| c.is_optional() && eff.pool.is_some_and(|p| p.members[c]);
        if self.pooled_optional(eff, class) == Bytes::ZERO {
            return false;
        }
        let room = self.take_room(wants);
        let mut freed = Bytes::ZERO;
        let mut walk = super::Walk::default();
        while freed < short {
            let Some((_, s)) = walk.next(
                &self.arena,
                Grouped::Room,
                optional,
                &crate::state::Held::GPU,
                crate::state::Scope::Every,
                &mut st.work,
            ) else {
                break;
            };
            st.work = st.work.saturating_add(1);
            let a = &self.arena;
            if self.kept(s) || a.has_transit(s) {
                continue;
            }
            let Some(g) = a.gpu(s) else {
                continue;
            };
            freed = freed.plus(g.bytes);
            let c = a.class(s);
            self.evict_gpu(
                now,
                s,
                c,
                crate::score::Reason::Shed,
                crate::stats::EvictReason::Admission,
                d,
                st,
            );
        }
        self.scratch.room = Some(room);
        freed > Bytes::ZERO
    }

    /// `r`'s slot and its decoded copy, when it can be delivered: tracked,
    /// not evicted untracked this step, neither on its way nor on the GPU
    /// at the current epoch (a stale GPU copy is redelivered: new before
    /// old), and decoded at that epoch.
    fn deliverable(&self, r: ResourceId) -> Option<(Slot, CpuCopy)> {
        let s = self.arena.find(r)?;
        if self.orphans_now.contains(&r) {
            return None;
        }
        let epoch = self.epoch(r, self.arena.class(s));
        if self.arena.has_transit(s) || self.arena.gpu(s).is_some_and(|g| g.epoch == epoch) {
            return None;
        }
        Some((s, self.arena.fresh_cpu(s, epoch)?))
    }

    /// Whether a preload's delivery waits, decoded, at its place in its
    /// lane (`flags`: the step's deliveries blocked, strained).
    fn preload_waits(&self, eff: &Eff, class: Class, cost: Cost, flags: (bool, bool)) -> bool {
        let (blocked, strained) = flags;
        if strained || blocked {
            return true;
        }
        // A preload goes to the GPU only within the frame's upload lane:
        // what is on its way — the present need's first, delivered before
        // it — and it are one frame's plan. Nothing delivered ahead of its
        // use then waits in transit behind the present need, holding the
        // delivery credit its next deliveries need. One larger than the
        // lane goes when nothing is on its way: first and alone in the
        // frame's plan (`plan`), on a step the present need delivers
        // nothing.
        let in_transit = self.ledger.in_transit;
        if in_transit != Bytes::ZERO && in_transit.plus(cost.staging) > eff.upload {
            return true;
        }
        // Speculation waits while the specification's fixed headroom is
        // short (0 by default) — it never evicts to make that room.
        let h = u64::from(self.spec.params.headroom_permille.min(1_000));
        let line = eff.target[class].scaled(1_000 - h, 1_000);
        h > 0 && self.ledger.gpu[class].plus(cost.gpu) > line
    }

    /// The bytes `class` may hold once a delivery has landed: up to its
    /// hard limit for the mesh of a tile the view coarsens to
    /// (`shrinking`); less the hard reserve for what the view waits on
    /// (`urgent`); the envelope's line for a `preload` (`is_preload`) —
    /// under the target less the present need's reserve (E1, E3); the
    /// target for the rest: the chain of ancestors' meshes is what is
    /// drawn's fallback (coverage) and takes the room the present need
    /// takes. A pool's member also stays within what the pool leaves it
    /// now, the other members' deliveries of this step counted.
    fn delivery_limit(
        &self,
        eff: &Eff,
        class: Class,
        shrinking: bool,
        urgent: bool,
        preload: bool,
    ) -> Bytes {
        let limit = if shrinking {
            eff.hard[class]
        } else if urgent {
            eff.hard[class].minus(eff.reserve[class])
        } else if preload {
            eff.line(class)
        } else {
            eff.target[class].min(eff.hard[class].minus(eff.reserve[class]))
        };
        let Some(p) = eff.pool.filter(|p| p.members[class]) else {
            return limit;
        };
        let reserve = p.hard.scaled(u64::from(self.cfg.hard_reserve_percent), 100);
        let whole = if shrinking {
            p.hard
        } else if urgent {
            p.hard.minus(reserve)
        } else if preload {
            p.target.minus(eff.pool_env(&p))
        } else {
            p.target.min(p.hard.minus(reserve))
        };
        limit.min(whole.minus(p.others(class, &self.ledger.gpu)))
    }

    /// `r`'s decoded copy `c` goes on its way to the GPU: in transit,
    /// counted, and handed to the consumer.
    fn send(
        &mut self,
        r: ResourceId,
        s: Slot,
        w: &Want,
        c: CpuCopy,
        d: &mut Decisions,
        st: &mut BudgetStats,
    ) {
        let class = self.arena.class(s);
        // A copy on its way again was on the GPU only if stale, and a stale
        // copy the step's room could count — not drawn, not in a swap, not
        // of the floor — was evicted by this step's recycle (`recycle`,
        // before the deliveries): none of the room's bytes leaves with it.
        debug_assert!(
            self.scratch.room.is_none() || {
                let a = &self.arena;
                !(a.grouped(s)
                    && a.has_gpu(s)
                    && !self.kept_from_work(s)
                    && !self.is_floor(a.class(s), a.level(s)))
            },
            "{r:?}: a stale copy the room counts is delivered again"
        );
        // `make_room` frees no slot: `s` is still `r`'s.
        self.arena.list_active(s);
        self.arena.put_transit(
            s,
            &mut self.ledger,
            Transit {
                gen: c.gen,
                cost: c.cost,
                epoch: c.epoch,
            },
        );
        if c.delivered_before {
            st.network_bytes_avoided = st.network_bytes_avoided.plus(c.cost.gpu);
            if let Some(l) = r.layer() {
                st.layers.ram_hits[layer_index(l)] += 1;
            }
        }
        st.delivered += 1;
        self.delivered_bytes = self.delivered_bytes.plus(c.cost.gpu);
        self.envelope.learn(class, c.cost.gpu, c.cost.transfer);
        if is_preload(w.urgency, r) {
            self.envelope.learn_ahead(class, c.cost.gpu);
        } else {
            // Delivered: no longer room to make ahead of it.
            self.ahead[class] = self.ahead[class].minus(c.cost.gpu);
        }
        d.deliver.push((r, c.gen));
    }

    /// The consumer's uploads this frame, into `plan`: the copies in
    /// transit in priority order, grouped — the blockers of one parent
    /// (meshes and drapes), else a tile's mesh and its drape — each group
    /// going whole at its first member, byte-capped (the first item always
    /// goes). Nothing allocated once the step's buffers have grown: the
    /// transits and their order by group are step buffers, the plan's
    /// groups overwritten in place.
    pub(super) fn plan(
        &mut self,
        eff: &Eff,
        key: &dyn Fn(&Budget, ResourceId) -> Option<PriorityKey>,
        tiles: &SortedMap<TileId, TileNeed>,
        plan: &mut UploadPlan,
    ) {
        plan.clear();
        let group_of = |r: ResourceId| -> (u8, TileId) {
            let t = r.tile();
            match tiles.get(&t) {
                Some(tn) if tn.membership == Membership::Blocker => match tn.need.parent() {
                    Some(p) => (0, p),
                    None => (1, t),
                },
                _ => (1, t),
            }
        };
        let mut transit = std::mem::take(&mut self.scratch.transit);
        let mut by_group = std::mem::take(&mut self.scratch.picked);
        transit.clear();
        for r in self.arena.transits() {
            let Some(t) = self.arena.find(r).and_then(|s| self.arena.transit(s)) else {
                continue;
            };
            let k = key(self, r).unwrap_or(PriorityKey {
                precedence: crate::priority::Precedence::Anticipation,
                urgency: Urgency::Refresh,
                score: Reverse(i64::MIN),
                tier: Tier::Remote,
                resource: r,
            });
            // What the upload moves across, not what it will hold: a
            // texture the GPU encodes crosses as RGBA8.
            transit.push((k, t.cost.transfer, group_of(r), false));
        }
        // Keys end in the resource: total, so unstable is stable.
        transit.sort_unstable_by_key(|a| a.0);
        // Each group's members as a run, in transit order within the group:
        // the places of `transit`, by (group, place).
        by_group.clear();
        by_group.extend((0..transit.len()).map(|i| u32::try_from(i).unwrap_or(u32::MAX)));
        by_group.sort_unstable_by_key(|&i| (transit[i as usize].2, i));
        let mut groups = 0;
        // The blocks a member's GPU encode writes, looked up only while
        // something in transit encodes (CB5): nothing to read without
        // compression.
        let encoding = self.arena.encode_blocks_in_transit() > 0;
        let a = &self.arena;
        let blocks_of = |r: ResourceId| -> u64 {
            if !encoding {
                return 0;
            }
            a.find(r)
                .and_then(|s| a.transit(s))
                .map_or(0, |t| t.cost.encode_blocks)
        };
        for i in 0..transit.len() {
            // A group goes whole, at its first member in transit order: a
            // later member finds it gone.
            if transit[i].3 {
                continue;
            }
            let (k, b, g, _) = transit[i];
            let from = by_group.partition_point(|&j| transit[j as usize].2 < g);
            let to = from + by_group[from..].partition_point(|&j| transit[j as usize].2 == g);
            let members = &by_group[from..to];
            let bytes = members
                .iter()
                .fold(Bytes::ZERO, |a, &j| a.plus(transit[j as usize].1));
            let blocks = members.iter().fold(0u64, |a, &j| {
                a.saturating_add(blocks_of(transit[j as usize].0.resource))
            });
            let over = plan.bytes.plus(bytes) > eff.upload
                || plan.encode_blocks.saturating_add(blocks) > eff.encode;
            if plan.items.is_empty() && over {
                // The first item always goes, alone if its group is too big.
                plan.items.push(k.resource);
                plan.bytes = b;
                plan.encode_blocks = blocks_of(k.resource);
                break;
            }
            if over {
                // Passed over, not waited on: what is behind it and fits
                // what is left of the lane goes this frame. A group that
                // stopped the plan held back everything after it, frame
                // after frame, for as long as more urgent work kept
                // arriving ahead of it.
                continue;
            }
            plan.items
                .extend(members.iter().map(|&j| transit[j as usize].0.resource));
            plan.bytes = plan.bytes.plus(bytes);
            plan.encode_blocks = plan.encode_blocks.saturating_add(blocks);
            for &j in members {
                transit[j as usize].3 = true;
            }
            if members.len() > 1 {
                let out = plan.group(groups);
                out.extend(members.iter().map(|&j| transit[j as usize].0.resource));
                out.sort_unstable();
                groups += 1;
            }
        }
        plan.groups.truncate(groups);
        debug_assert!(
            plan.groups
                .iter()
                .all(|g| g.members.len() > 1 && g.members.iter().all(|m| plan.items.contains(m))),
            "every group kept is a group of the plan's items"
        );
        self.scratch.transit = transit;
        self.scratch.picked = by_group;
    }

    /// The room the arena keeps against a recount, before the sweeps:
    /// per class, its GPU bytes against those of its residents. `None`
    /// when they agree.
    pub(super) fn room_drift(&self) -> Option<(Class, Bytes, Bytes)> {
        let (grouped, bytes) = self.room_kept();
        let a = &self.arena;
        Class::ALL.into_iter().find_map(|c| {
            let counted = bytes[c].iter().fold(Bytes::ZERO, |x, y| x.plus(*y));
            let found = grouped
                .iter()
                .filter(|&&(_, s)| a.class(s) == c && !a.has_transit(s))
                .filter_map(|&(_, s)| a.gpu(s))
                .fold(Bytes::ZERO, |x, g| x.plus(g.bytes));
            (counted != found).then_some((c, counted, found))
        })
    }

    /// The dynamic headroom, bytes: the smoothed upload rate over the
    /// specification's horizon, plus what is in transit.
    pub(super) fn dynamic_headroom(&self) -> Bytes {
        let rate = self.upload_rate.get().unwrap_or(0);
        let over = u128::from(rate) * u128::from(self.costed.params.horizon.0) / 1_000_000;
        Bytes(u64::try_from(over).unwrap_or(u64::MAX)).plus(self.ledger.in_transit)
    }

    /// Takes the step's delivered bytes into the upload rate.
    pub(super) fn measure_uploads(&mut self, now: Micros) {
        let dt = self.last_now.map_or(Micros::ZERO, |l| now.since(l));
        let bytes = std::mem::take(&mut self.delivered_bytes);
        if dt.0 == 0 {
            return;
        }
        let rate = u128::from(bytes.0) * 1_000_000 / u128::from(dt.0);
        self.upload_rate.take(
            u64::try_from(rate).unwrap_or(u64::MAX),
            dt,
            Micros::from_millis(500),
        );
    }
}
