// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the budget reports of itself: a resource's view, the audit, the
//! scores' events and statistics, the room ahead of the view.

use crate::error::AuditError;
use crate::priority::Urgency;
use crate::score::{Reason, ScoreEvent, Side, Terms};
use crate::state::{Held, Load, Mark, Rank, Slot};
use crate::stats::{level_index, BudgetStats};
use crate::tier::{Presence, Source, Tier};
use crate::types::{Bytes, Class, Micros, PerClass, ResourceId};
use crate::view::{ResourceState, ResourceView};
use crate::{Budget, Ledger};

use super::{AheadRoom, Eff, Want};

/// The classes of a ground tile held ahead of the view: its mesh and its
/// drape.
const GROUND: [Class; 2] = [Class::TerrainMesh, Class::Drape];

impl Budget {
    pub(crate) fn view(&self, r: ResourceId) -> Option<ResourceView> {
        let a = &self.arena;
        let s = a.find(r)?;
        let filed = self.down.filed(r);
        let cold = a.cold(s);
        let now = self.last_now.unwrap_or(Micros::ZERO);
        let load = a.load(s);
        let state = match load {
            Load::Loading { source, .. } => ResourceState::Loading { source },
            Load::Idle if a.has_transit(s) => ResourceState::InTransit,
            Load::Idle if a.has_gpu(s) => ResourceState::Drawable,
            Load::Idle if a.has_cpu(s) => ResourceState::Loaded,
            Load::Idle if cold.backing_off(now) => ResourceState::Failed {
                retries: cold.failures,
                next_at: cold.retry_at,
            },
            Load::Idle => ResourceState::Wanted,
        };
        let gen = match load {
            Load::Loading { gen, .. } => Some(gen),
            Load::Idle => a
                .transit(s)
                .map(|t| t.gen)
                .or(a.gpu(s).map(|g| g.gen))
                .or(a.cpu(s).map(|c| c.gen)),
        };
        let epoch = self.epoch(r, a.class(s));
        let tier = if a.has_gpu(s) {
            Tier::Gpu
        } else if a.fresh_cpu(s, epoch).is_some() {
            Tier::Decoded
        } else if matches!(r, ResourceId::Sea { .. }) {
            Tier::Derived
        } else if cold.presence == Some(Presence::Stored) && !cold.store_missed {
            Tier::Stored
        } else {
            Tier::Remote
        };
        Some(ResourceView {
            state,
            tier,
            gen,
            gpu: a.gpu(s).map(|g| g.bytes).unwrap_or(Bytes::ZERO),
            decoded: a.cpu(s).map(|c| c.cost.transfer).unwrap_or(Bytes::ZERO),
            protected: self.protection_of(r, s),
            // Ranked this step, or kept in its lane's order.
            urgency: a.urgency(s).or(filed.map(|f| f.key.urgency)),
            priority: a
                .priority(s)
                .or(filed.map(|f| Rank::of(&f.key)))
                .map(|p| p.key(r)),
        })
    }

    pub(crate) fn audit_impl(&self) -> Result<(), AuditError> {
        if self.underflows > 0 {
            return Err(AuditError::SlotUnderflow {
                count: self.underflows,
            });
        }
        let mut l = Ledger::default();
        let mut flight = PerClass::splat(0u32);
        let a = &self.arena;
        debug_assert!(
            a.gpu_drapes_consistent(),
            "the ordered index of GPU drapes drifted from the slots"
        );
        debug_assert!(
            a.evict_index_consistent(),
            "the eviction index drifted from the slots"
        );
        debug_assert!(a.room_consistent(), "the room drifted from the slots");
        debug_assert!(self.firm_marked(), "the firm marks drifted from the fades");
        debug_assert!(
            a.sums_consistent(),
            "the protected bytes or the GPU copies by epoch drifted from the slots"
        );
        debug_assert!(
            a.active_consistent(),
            "the active slots drifted from their places or their runs"
        );
        debug_assert!(
            a.extras_consistent(),
            "a decoded copy's cost extras outlive it, or name an identity cost"
        );
        for s in a.iter() {
            let class = a.class(s);
            if let Some(g) = a.gpu(s) {
                l.gpu[class] = l.gpu[class].plus(g.bytes);
            }
            if let Some(t) = a.transit(s) {
                l.gpu[class] = l.gpu[class].plus(t.held());
                l.in_transit = l.in_transit.plus(t.cost.staging);
            }
            if let Some(c) = a.cpu(s) {
                l.decoded = l.decoded.plus(c.cost.transfer);
            }
            // A derivation holds one of its class's slots, as a network
            // load does (`release_load`).
            if let Load::Loading {
                source: Source::Network | Source::Derived,
                ..
            } = a.load(s)
            {
                flight[class] += 1;
            }
        }
        for c in Class::ALL {
            if l.gpu[c] != self.ledger.gpu[c] {
                return Err(AuditError::Gpu {
                    class: c,
                    ledger: self.ledger.gpu[c].0,
                    states: l.gpu[c].0,
                });
            }
            if flight[c] != self.in_flight[c] {
                return Err(AuditError::InFlight {
                    class: c,
                    ledger: self.in_flight[c],
                    states: flight[c],
                });
            }
        }
        if l.decoded != self.ledger.decoded {
            return Err(AuditError::Decoded {
                ledger: self.ledger.decoded.0,
                states: l.decoded.0,
            });
        }
        Ok(())
    }

    /// The score of the GPU copy of `s` as the release key reads it, as a
    /// decision record of `side` for `reason`
    /// (`docs/explorations/budget-preload-by-expected-value.md` §2.3). Read
    /// before the copy goes.
    pub(super) fn held_event(&self, s: Slot, side: Side, reason: Reason) -> ScoreEvent {
        let a = &self.arena;
        ScoreEvent {
            resource: a.id(s),
            class: a.class(s),
            level: a.level(s),
            band: u8::try_from(a.place(s).2).unwrap_or(u8::MAX),
            side,
            reason,
            terms: self.held_terms(s),
        }
    }

    /// The terms of the score of the copies `s` holds.
    pub(super) fn held_terms(&self, s: Slot) -> Terms {
        let a = &self.arena;
        let v = a.valuation();
        let (_, p, _) = a.place(s);
        let (pa, d) = (p, crate::value::CERTAIN);
        let at = level_index(a.level(s));
        let held = a.held_copies(s).unwrap_or(Held::Gpu);
        let bytes = match held {
            Held::Cpu => a.cpu(s).map_or(0, |c| c.cost.gpu.0),
            Held::Both | Held::Gpu => a.gpu(s).map_or(0, |g| g.bytes.0),
        };
        Terms::new(
            pa,
            d,
            p,
            u64::from(v.credit(a.class(s), at, held)),
            bytes,
            v.ref_bytes(),
        )
    }

    /// A preload started, as a decision record: its want's terms, `R` the
    /// restore cost of the tier it comes from, its bytes the reference size
    /// (a load does not know its own yet).
    pub(super) fn load_event(
        &self,
        r: ResourceId,
        class: Class,
        w: &Want,
        tier: Tier,
    ) -> ScoreEvent {
        let p = crate::value::probability(&self.spec, w.urgency, &w.q);
        let due = crate::value::due(w.urgency, &w.q);
        let restore = self.costed.params.restore.of(tier);
        let (pa, pd) = (p, crate::value::served(&self.costed, restore, due));
        let ref_bytes = self.spec.params.ref_bytes.0.max(1);
        ScoreEvent {
            resource: r,
            class,
            level: w.level,
            band: u8::try_from(crate::score::due_band(w.q.due)).unwrap_or(u8::MAX),
            side: Side::Preload,
            reason: Reason::Preload,
            terms: Terms::new(
                pa,
                pd,
                p,
                self.costed.params.restore.of(tier).0,
                ref_bytes,
                ref_bytes,
            ),
        }
    }

    /// What a tile kept ahead of the view holds on the GPU in `class`, and
    /// decoded: the mean of the preloads held there now (`Arena::ahead`) —
    /// a measure of what is there, which a burst of deliveries of another
    /// size does not move — and while none is held, the mean size the
    /// preloads were delivered at. Decoded, in the ratio the copies are
    /// delivered at.
    pub(super) fn ahead_size(&self, class: Class) -> (Bytes, Bytes) {
        let ref_bytes = self.spec.params.ref_bytes;
        let mean = self.envelope.estimate(class, ref_bytes);
        let mean_decoded = self.envelope.estimate_decoded(class, ref_bytes);
        let (bytes, tiles) = self.arena.ahead();
        let gpu = match tiles[class] {
            0 => self.envelope.estimate_ahead(class, ref_bytes),
            n => Bytes(bytes[class].0 / u64::from(n)),
        };
        let gpu = Bytes(gpu.0.max(1));
        (gpu, gpu.scaled(mean_decoded.0, mean.0.max(1)))
    }

    /// A drape's texture and its class's base texture, as the RGBA8 their
    /// sides hold with their chains: the base an imagery tile's side, a
    /// drape `r` on a tile at `level` that side doubled for each imagery
    /// level it climbs above its tile, up to the cap
    /// ([`BudgetConfig::imagery_cap`]). `None` for what is not a drape:
    /// its size is known only once it lands.
    ///
    /// [`BudgetConfig::imagery_cap`]: crate::BudgetConfig::imagery_cap
    pub(super) fn drape_units(&self, r: ResourceId, level: u32) -> Option<(Bytes, Bytes)> {
        use crate::cost::{drape_cost, TextureFormat};
        let ResourceId::Drape { level: imagery, .. } = r else {
            return None;
        };
        let up = imagery.saturating_sub(level).min(self.cfg.imagery_cap());
        let tile = self.cfg.imagery_tile_px;
        let side = tile.checked_shl(up).unwrap_or(tile);
        let units = drape_cost(side, side, TextureFormat::Rgba8).transfer;
        let base = drape_cost(tile, tile, TextureFormat::Rgba8).transfer;
        Some((units, base))
    }

    /// The decoded bytes a start of `r`, of `class` on a tile at `level`,
    /// brings: once it landed, the size it landed at (`known`); before, a
    /// drape's from its side ([`Self::drape_units`]) at the decoded bytes
    /// per texel the class's copies landed at, and before any landed at
    /// the RGBA8 its side holds; anything else, whose size only its
    /// landing tells, at the largest of its class landed lately
    /// (`Envelope::peak_decoded`), and before any landed at its class's
    /// estimate ([`Self::ahead_size`]).
    pub(super) fn start_decoded(
        &self,
        r: ResourceId,
        class: Class,
        level: u32,
        known: Option<Bytes>,
    ) -> Bytes {
        if let Some(b) = known {
            return b;
        }
        match self.drape_units(r, level) {
            Some((units, base)) => self.envelope.estimate_scaled(class, units, base, base),
            None => self
                .envelope
                .peak_decoded(class)
                .unwrap_or_else(|| self.ahead_size(class).1),
        }
    }

    /// The decoded bytes of one view: what the protected set's copies hold
    /// decoded, at the sizes delivered (`regulator`'s means). The decoded
    /// tier keeps that much for the view to work in — the copies of a view
    /// that changes whole pass through it on their way to the GPU — and
    /// holds there, meanwhile, the copies of what the view draws. A
    /// preload's copy waits in what is left: the view's loads never take
    /// its place, and it is not fetched twice.
    pub(super) fn view_decoded(&self) -> Bytes {
        let ref_bytes = self.spec.params.ref_bytes;
        let protected = self.arena.protected();
        Class::ALL.iter().fold(Bytes::ZERO, |a, c| {
            let gpu = self.envelope.estimate(*c, ref_bytes).0.max(1);
            let decoded = self.envelope.estimate_decoded(*c, ref_bytes).0;
            a.plus(protected[*c].scaled(decoded, gpu))
        })
    }

    /// The ground tiles there is room to keep ahead of the view, now: on
    /// the GPU what the view leaves of the targets (`gpu_room_ahead`), and
    /// in the decoded tier what a view's working room leaves
    /// (`view_decoded`), at the mean size a tile's mesh and drape are
    /// delivered at. A device's memory, the pressure it is under, a
    /// retarget and the view move it; nothing in it is a setting, and
    /// nothing in it is a passing state — the present need's reserve bounds
    /// what a preload may start and deliver (E1), not what is asked ahead,
    /// so that a burst of loads does not empty the list and fill it again.
    /// Unbounded under Batch, which lists no such floor.
    pub(crate) fn reach_room_now(&self, kept: PerClass<Bytes>) -> u32 {
        let eff = self.eff();
        if eff.batch {
            return u32::MAX;
        }
        let gpu = self
            .gpu_room_ahead(&eff, kept)
            .tiles(&GROUND, |c| self.ahead_size(c).0 .0);
        let decoded = GROUND.iter().fold(0u64, |a, c| {
            a.saturating_add(self.ahead_size(*c).1 .0.max(1))
        });
        let ram = eff.decoded.minus(self.view_decoded()).0 / decoded;
        u32::try_from(gpu.saturating_add(ram)).unwrap_or(u32::MAX)
    }

    /// The room on the GPU ahead of the view: what the view leaves of the
    /// targets — each class's own ceiling and the pool's, less the bytes
    /// the view protects and `held`, what holds its room there besides.
    /// The one measure of that room: the list of what a gesture may
    /// uncover is cut to it (`reach_room_now`), and a preload starts into
    /// what is left of it (`envelope_use`).
    pub(super) fn gpu_room_ahead(&self, eff: &Eff, held: PerClass<Bytes>) -> AheadRoom {
        let protected = self.arena.protected();
        let class = PerClass::from_fn(|c| {
            let ceiling = match &eff.pool {
                Some(p) if p.members[c] => p.ceil_target[c],
                _ => eff.target[c],
            };
            ceiling.minus(protected[c]).minus(held[c])
        });
        let pool = eff.pool.as_ref().map(|p| {
            let used = Class::ALL
                .iter()
                .filter(|c| p.members[**c])
                .fold(Bytes::ZERO, |a, c| a.plus(protected[*c]).plus(held[*c]));
            (p.members, p.target.minus(used))
        });
        AheadRoom { class, pool }
    }

    /// The score's parameters in force.
    pub(super) fn score_params(&self) -> crate::score::ScoreParams {
        let p = &self.spec.params;
        crate::score::ScoreParams {
            horizon_ms: u32::try_from(p.horizon.0 / 1_000).unwrap_or(u32::MAX),
            reach_gap_levels: u32::from(p.reach_gap_levels),
            margin_permille: p.margin_permille,
            floor_level: self.cfg.pinned_level,
            preload_slots_permille: u32::from(p.speculation.slots_permille),
            headroom_permille: u32::from(p.headroom_permille),
            floor_value_permille: u32::from(p.floor_value_permille),
            restore_us: {
                let r = &self.costed.params.restore;
                [r.decoded.0, r.stored.0, r.http_cache.0, r.remote.0]
            },
            restore_measured: {
                let s = &self.smoothed;
                let m = |t: &crate::inputs::SmoothedTier| t.latency_us.get().is_some();
                [
                    false,
                    m(&s.store) || m(&s.http_cache),
                    m(&s.http_cache),
                    m(&s.network),
                ]
            },
        }
    }

    /// The step's score statistics read off the arena: the preloads in
    /// flight by level and band, the evictions of `scores`.
    pub(super) fn score_stats(&mut self, scores: &[ScoreEvent], st: &mut BudgetStats) {
        let rekeys = self.arena.take_rekeys();
        let places = std::mem::take(&mut self.places);
        let a = &self.arena;
        let mut out = crate::score::ScoreStats {
            params: self.score_params(),
            places,
            rekeys,
            headroom_bytes: self.dynamic_headroom().0,
            ..Default::default()
        };
        for &s in a.active() {
            if a.loading(s) && a.urgency(s).is_some_and(|u| u >= Urgency::Candidate) {
                let band = a.place(s).2.min(crate::score::DUE_BANDS - 1);
                out.preload_in_flight[level_index(a.level(s))][band] += 1;
            }
        }
        for e in scores {
            let band = usize::from(e.band).min(crate::score::DUE_BANDS - 1);
            if e.side == Side::Evict {
                out.evictions[level_index(e.level)][band] += 1;
            }
            if matches!(e.side, Side::Evict | Side::Decoded) {
                if let Some(i) = crate::score::release_reason(e.reason) {
                    out.released[i][level_index(e.level)][band] += 1;
                }
            }
        }
        st.score = out;
    }

    /// [`Budget::held_report`]: the GPU copies by score, a walk of the
    /// arena — statistics, never a decision's work.
    pub(crate) fn held_report_impl(&self, reservoir: bool) -> crate::score::HeldReport {
        use crate::score::{
            HeldReport, HeldState, HeldTile, ReservoirState, ReservoirTile, HELD_LISTED,
            RESERVOIR_LISTED,
        };
        let a = &self.arena;
        let mut report = HeldReport {
            step: self.steps,
            ..Default::default()
        };
        let mut tiles: Vec<HeldTile> = Vec::new();
        for s in a.iter().filter(|&s| a.has_gpu(s)) {
            let terms = self.held_terms(s);
            let (_, _, band) = a.place(s);
            let level = a.level(s);
            report
                .board
                .put(level_index(level), band, Side::Held, &terms);
            let state = if self.is_floor(a.class(s), level) {
                HeldState::Floor
            } else if self.kept(s) {
                HeldState::Kept
            } else if a.marked(s, Mark::Wanted) {
                HeldState::Wanted
            } else {
                HeldState::Left
            };
            if state != HeldState::Floor {
                tiles.push(HeldTile {
                    resource: a.id(s),
                    class: a.class(s),
                    level,
                    band: u8::try_from(band).unwrap_or(u8::MAX),
                    terms,
                    state,
                    why: a.place(s).0,
                });
            }
        }
        let key = |t: &HeldTile| (t.terms.score, t.resource);
        let n = HELD_LISTED.min(tiles.len());
        if n > 0 {
            if tiles.len() > n {
                tiles.select_nth_unstable_by_key(n - 1, key);
            }
            let mut low = tiles[..n].to_vec();
            low.sort_unstable_by_key(key);
            report.lowest = low;
            let len = tiles.len();
            if len > n {
                tiles.select_nth_unstable_by_key(len - n, key);
            }
            let mut high = tiles[len - n..].to_vec();
            high.sort_unstable_by_key(|t| std::cmp::Reverse(key(t)));
            report.highest = high;
        }
        if reservoir {
            for s in a.iter() {
                if report.reservoir.len() >= RESERVOIR_LISTED {
                    break;
                }
                let gpu = a.has_gpu(s);
                let flying = a.loading(s) || a.has_transit(s);
                // Why it is wanted if it is, else why it was last placed.
                let urgency = self.wanted_urgency(a.id(s)).or_else(|| a.urgency(s));
                let why = self.want_reason_impl(a.id(s)).or(a.place(s).0);
                let state = if gpu {
                    if a.marked(s, Mark::Drawn) {
                        ReservoirState::Drawn
                    } else if self.is_floor(a.class(s), a.level(s)) {
                        ReservoirState::Floor
                    } else if self.kept(s) {
                        ReservoirState::Kept
                    } else if a.marked(s, Mark::Wanted) {
                        ReservoirState::Wanted
                    } else {
                        ReservoirState::Left
                    }
                } else if flying {
                    ReservoirState::InFlight
                } else if urgency == Some(Urgency::Hole) {
                    ReservoirState::Hole
                } else if a.marked(s, Mark::Wanted) || urgency.is_some() {
                    ReservoirState::Queued
                } else {
                    continue;
                };
                let (_, _, band) = a.place(s);
                report.reservoir.push(ReservoirTile {
                    resource: a.id(s),
                    class: a.class(s),
                    level: a.level(s),
                    band: u8::try_from(band).unwrap_or(u8::MAX),
                    terms: self.held_terms(s),
                    state,
                    why,
                    reason: ReservoirTile::reason_of(state, why),
                });
            }
        }
        report
    }
}
