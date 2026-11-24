// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What each tile of the need asks to be loaded, and where each want
//! stands: its tier, its job, its place ahead of the view, its key.

use std::cmp::Reverse;

use smallvec::SmallVec;

use crate::decisions::Role;
use crate::downstream::{Filed, Item, Lane, Read};
use crate::need::Membership;
use crate::need_state::TileNeed;
use crate::origin::Origin;
use crate::priority::{score, PriorityKey, Quantised, Urgency};
use crate::sorted::SortedMap;
use crate::state::{Mark, Slot};
use crate::tier::{Presence, PresenceOracle, Tier};
use crate::types::{sat_u32, Bytes, Class, LayerId, Micros, Policy, Pressure, ResourceId, TileId};
use crate::view::Protection;
use crate::Budget;

use super::{coarse_first, is_preload, layers, of_a_pose, Job, Want};

/// What a tile's wants read besides its need, its levels and its items
/// (`Budget::tile_wants`): what re-reads it when that moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reads {
    /// The pressure, to or from `Normal`.
    pub pressure: bool,
    /// The deficit's dwell, which the restore cost in force prices.
    pub deficit: bool,
    /// The shedding of the optional classes: a tile with water, whose
    /// seas the shedding takes away or gives back.
    pub shed: bool,
}

impl Budget {
    /// What tile `t` puts in the wants, into `out` merged — per resource the
    /// most urgent, then the best scored; of equals, the first put — in
    /// resource order. `item` is the draw item of its mesh, `meshes_in`
    /// whether Batch may want its drapes (always under Interactive).
    /// Returns what else they read: the pressure — a drape worn one level
    /// finer than its need is wanted coarser at once under pressure, after
    /// the deficit's dwell otherwise (colour consistency), and a change of
    /// pressure to or from `Normal` moves no other want — and the deficit's
    /// dwell, priced by the restore cost measured: a change of that price
    /// moves when such a want falls due, and no other want — and the
    /// shedding of the optional classes, for a tile with water: its seas
    /// (`Self::sea_wants`) are all a change of shedding moves.
    // The buffers a step reuses, and the re-read time it hands back: no
    // struct of its own for one caller and the debug check.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tile_wants(
        &self,
        t: TileId,
        tn: &TileNeed,
        tiles: &SortedMap<TileId, TileNeed>,
        item: Option<&Item>,
        meshes_in: bool,
        drapes: &mut Vec<(LayerId, u32)>,
        out: &mut Vec<(ResourceId, u32, Want)>,
        reread: &mut Option<Micros>,
    ) -> Reads {
        out.clear();
        *reread = None;
        let mut reads = Reads {
            shed: tn.need.water.is_some(),
            ..Reads::default()
        };
        let batch = self.cfg.policy == Policy::Batch;
        // Every want put, in order; merged below.
        let put = |out: &mut Vec<(ResourceId, u32, Want)>, r: ResourceId, w: Want| {
            let seq = u32::try_from(out.len()).unwrap_or(u32::MAX);
            out.push((r, seq, w));
        };
        let floor = self.is_floor(tn.need.class, tn.need.level);
        let mesh_drawable = self.drawable(ResourceId::Mesh(t));
        let urgency = if floor {
            Urgency::Floor
        } else {
            match tn.membership {
                Membership::Drawn => Urgency::Hole,
                Membership::Blocker => Urgency::Blocker,
                Membership::Candidate => Urgency::Candidate,
                Membership::Ancestor => Urgency::Ancestor,
            }
        };
        put(
            out,
            ResourceId::Mesh(t),
            Want {
                urgency,
                q: tn.q,
                class: tn.need.class,
                level: tn.need.level,
                mesh_bytes: tn.mesh_bytes(),
            },
        );
        if floor {
            for reach in tn.need.imagery.as_ref().map(layers).unwrap_or(&[]) {
                put(
                    out,
                    ResourceId::drape(t, reach.layer, tn.need.level),
                    Want {
                        urgency: Urgency::Floor,
                        q: tn.q,
                        class: Class::Drape,
                        level: tn.need.level,
                        mesh_bytes: Bytes::ZERO,
                    },
                );
            }
        }
        if meshes_in {
            self.drapes_of(t, tn, drapes);
            for &(layer, n) in drapes.iter() {
                self.walk(1);
                let drape = ResourceId::drape(t, layer, n);
                // Near the screen's centre, a drape two levels or more under
                // the need is loaded as the mesh is (Laurent, 2026-11-24):
                // the centre is never painted much coarser than its need.
                let worn_far_under = item
                    .and_then(|i| i.drape(layer))
                    .is_some_and(|w| w.level.saturating_add(2) <= n);
                let central =
                    tn.q.centrality >= i32::from(self.spec.params.centre_region_permille);
                let du = match tn.membership {
                    Membership::Blocker => Some(Urgency::Blocker),
                    _ if !mesh_drawable => Some(urgency),
                    // Its mesh drawn only as a stand-in for other tiles
                    // while it is held back itself (the fine until its
                    // replacement): its own drape is wanted now.
                    Membership::Drawn if item.is_some_and(|i| i.role == Role::Fallback) => {
                        Some(Urgency::Drape)
                    }
                    Membership::Drawn if worn_far_under && central => Some(urgency),
                    // A pose's candidate, not drawn (a prediction, an exact
                    // path's, the reachable floor's): its drapes are
                    // preloads too, of the tile's own score — never the
                    // present need's.
                    Membership::Candidate if item.is_none() => Some(urgency),
                    // A preload drawn for another tile (an ancestor standing
                    // in for its children): its own drapes stay preloads;
                    // what its children wear meanwhile is their stand-in,
                    // asked below at the present need's urgency.
                    _ if self.preload(tn) => Some(urgency),
                    _ => {
                        let worn = item.and_then(|i| i.drape(layer).copied());
                        let off = match worn {
                            None => true,
                            Some(w) if batch => w.resource != drape,
                            // A stand-in of the other layer of the family
                            // (a switch to or from a substitute): its own
                            // is wanted, whatever its level.
                            Some(w) if w.resource.layer() != Some(layer) => true,
                            Some(w) if w.level.abs_diff(n) > 1 => true,
                            Some(w) if w.level == n => false,
                            Some(w) => {
                                // A level under its need: wanted once the
                                // quality it brings over the time it is
                                // expected to serve pays for its restore
                                // cost (spec §5.3); until then, read again
                                // when it will. A level over it — a finer
                                // drape kept from a zoom-out — is another
                                // acquisition of the imagery than its
                                // neighbours' own levels, a patch of another
                                // colour: its own level is wanted the same
                                // way, the gap weighed less than a missing
                                // level's (`Params::finer_gap_permille`), and
                                // at once under pressure (coarser is lighter).
                                let finer = w.level > n;
                                reads.pressure |= finer;
                                if finer && self.pressure != Pressure::Normal {
                                    true
                                } else {
                                    reads.deficit = true;
                                    if self.replacing(t, tiles) {
                                        // Its replacement is loading: it
                                        // serves only until its swap lands,
                                        // not for the time the dwell
                                        // expects (§5.3).
                                        false
                                    } else {
                                        let gap = w.level.abs_diff(n);
                                        let at = self.deficit_due(t, layer, tn, gap, finer);
                                        if let Some(at) = at.filter(|at| *at > self.now) {
                                            *reread = Some(reread.map_or(at, |r| r.min(at)));
                                        }
                                        at.is_some_and(|at| at <= self.now)
                                    }
                                }
                            }
                        };
                        off.then_some(if floor {
                            Urgency::Floor
                        } else {
                            Urgency::Drape
                        })
                    }
                };
                if let Some(du) = du {
                    put(
                        out,
                        drape,
                        Want {
                            urgency: du,
                            q: tn.q,
                            class: Class::Drape,
                            level: tn.need.level,
                            mesh_bytes: Bytes::ZERO,
                        },
                    );
                }
            }
        }
        // An ancestor's drape, as its drawn children's stand-in while their
        // own load: the present need's, as theirs (a child wearing the floor
        // is ground on screen), and never under Batch, which draws exact
        // levels only.
        if meshes_in && !batch && !floor && tn.membership == Membership::Ancestor {
            let mut stand_ins = SmallVec::new();
            self.stand_ins_of(t, tn, tiles, &mut stand_ins);
            for drape in stand_ins {
                put(
                    out,
                    drape,
                    Want {
                        urgency: Urgency::Drape,
                        q: tn.q,
                        class: Class::Drape,
                        level: tn.need.level,
                        mesh_bytes: Bytes::ZERO,
                    },
                );
            }
        }
        self.sea_wants(t, tn, item, mesh_drawable, out);
        // Per resource the most urgent, then the best scored; of equals,
        // the first put.
        out.sort_unstable_by_key(|(r, seq, w)| (*r, w.urgency, Reverse(w.q), *seq));
        out.dedup_by_key(|e| e.0);
        reads
    }

    /// The seas tile `t` puts in the wants, after its drapes' wants in
    /// `out`: with water under it, the sea of each drape of its base layer
    /// (the lowest layer and its substitute; never an overlay's) it wears
    /// or puts, once that drape and its mesh are drawable — the mask the
    /// sea is derived from comes with the mesh. A sea of a drape drawn or
    /// stood in with is wanted at [`Urgency::Sea`], one of a candidate's or
    /// an ancestor's own drape at that drape's urgency — a preload — when
    /// the config's [`crate::SeaPreload`] asks for it. None while the
    /// optional classes are shed, and none under Batch, which draws no sea
    /// yet.
    fn sea_wants(
        &self,
        t: TileId,
        tn: &TileNeed,
        item: Option<&Item>,
        mesh_drawable: bool,
        out: &mut Vec<(ResourceId, u32, Want)>,
    ) {
        if tn.need.water.is_none()
            || self.shedding
            || self.cfg.policy == Policy::Batch
            || !mesh_drawable
        {
            return;
        }
        let Some(base) = tn
            .need
            .imagery
            .as_ref()
            .and_then(|i| layers(i).iter().map(|r| r.layer.base()).min())
        else {
            return;
        };
        let of_base = |r: ResourceId| matches!(r, ResourceId::Drape { tile, layer, .. } if tile == t && layer.base() == base);
        let mut seas: SmallVec<[(ResourceId, Urgency); 4]> = SmallVec::new();
        if let Some(i) = item {
            seas.extend(
                i.drapes()
                    .map(|c| c.resource)
                    .filter(|r| of_base(*r))
                    .map(|r| (r, Urgency::Sea)),
            );
        }
        seas.extend(out.iter().filter(|(r, ..)| of_base(*r)).map(|(r, _, w)| {
            let u = if w.urgency >= Urgency::Candidate {
                w.urgency
            } else {
                Urgency::Sea
            };
            (*r, u)
        }));
        self.walk(seas.len());
        let preload = self.cfg.sea_preload;
        for (drape, urgency) in seas {
            let ahead = match urgency {
                Urgency::Candidate => preload.candidates,
                Urgency::Ancestor => preload.ancestors,
                _ => true,
            };
            if !ahead {
                continue;
            }
            let Some(sea) = ResourceId::sea_of(drape) else {
                continue;
            };
            if !self.drawable(drape) {
                continue;
            }
            let seq = u32::try_from(out.len()).unwrap_or(u32::MAX);
            out.push((
                sea,
                seq,
                Want {
                    urgency,
                    q: tn.q,
                    class: Class::Sea,
                    level: tn.need.level,
                    mesh_bytes: Bytes::ZERO,
                },
            ));
        }
    }

    /// Whether tile `t` is being replaced: one of its quadtree children is
    /// a blocker of its swap, loading to take its place. Read again when a
    /// child's membership moves (`wants_pass`: a deficit reader is re-read
    /// with its children).
    fn replacing(&self, t: TileId, tiles: &SortedMap<TileId, TileNeed>) -> bool {
        self.walk(4);
        crate::held::geometric_children(t).is_some_and(|kids| {
            kids.iter().any(|k| {
                tiles
                    .get(k)
                    .is_some_and(|kn| kn.membership == Membership::Blocker)
            })
        })
    }

    /// [`crate::value::deficit_due`] for tile `t`'s layer `layer`.
    pub(super) fn deficit_due(
        &self,
        t: TileId,
        layer: LayerId,
        tn: &TileNeed,
        gap: u32,
        finer: bool,
    ) -> Option<Micros> {
        let level = tn.need.level;
        let input = crate::value::DeficitInput {
            tile: t,
            centrality: tn.q.centrality,
            gap,
            finer,
            since: self
                .level_since
                .get(&(t, layer))
                .copied()
                .unwrap_or(Micros::ZERO),
            facts: crate::spec::Facts {
                class: Class::Drape,
                level,
                tier: Tier::Remote,
                band: self.spec.band(Class::Drape, level, self.cfg.pinned_level),
                membership: Some(tn.membership),
                predicted: false,
            },
        };
        crate::value::deficit_due(&self.costed, &input)
    }

    /// Whether Batch may want drapes this step: every mesh the frame draws
    /// and waits on is loaded. Under Interactive, always.
    pub(crate) fn meshes_in(&self, tiles: &SortedMap<TileId, TileNeed>) -> bool {
        if self.cfg.policy != Policy::Batch {
            return true;
        }
        tiles
            .iter()
            .filter(|(_, tn)| matches!(tn.membership, Membership::Drawn | Membership::Blocker))
            .inspect(|_| self.walk(1))
            .all(|(t, _)| {
                let a = &self.arena;
                a.find(ResourceId::Mesh(*t))
                    .is_some_and(|s| a.has_gpu(s) || a.has_cpu(s))
            })
    }

    /// The refresh `r`, drawn, asks for, if its GPU copy is of an older
    /// epoch.
    pub(crate) fn refresh_of(&self, r: ResourceId) -> Option<Want> {
        let s = self.arena.find(r)?;
        let class = self.arena.class(s);
        self.arena.stale_gpu(s, self.epoch(r, class)).then(|| Want {
            urgency: Urgency::Refresh,
            q: Quantised::default(),
            class,
            level: self.arena.level(s),
            mesh_bytes: Bytes::ZERO,
        })
    }

    /// Whether some GPU copy is of an older epoch than its class's (and
    /// layer's): only then can a refresh be wanted.
    pub(crate) fn any_stale(&self) -> bool {
        self.arena.gpu_epochs().any(|((class, layer, epoch), _)| {
            let now = self.epochs[class]
                + layer.map_or(0, |l| self.layer_epochs.get(&l).copied().unwrap_or(0));
            epoch < now
        })
    }

    /// What protects `r`, whose slot is `s`.
    pub(super) fn protection_of(&self, r: ResourceId, s: Slot) -> Option<Protection> {
        let a = &self.arena;
        if self.is_floor(a.class(s), a.level(s)) && (a.has_gpu(s) || a.has_transit(s)) {
            return Some(Protection::Floor);
        }
        if a.marked(s, Mark::Drawn) {
            return Some(Protection::Drawn);
        }
        if self.fades.holds(r) {
            return Some(Protection::Fading);
        }
        if a.has_transit(s) {
            return Some(Protection::InTransit);
        }
        if a.marked(s, Mark::Swap) {
            return Some(match r {
                ResourceId::Mesh(_) if a.marked(s, Mark::Chain) => Protection::Chain,
                _ => Protection::Swap,
            });
        }
        None
    }

    pub(super) fn tier(
        &self,
        r: ResourceId,
        e: Option<Slot>,
        class: Class,
        presence: &dyn PresenceOracle,
    ) -> Tier {
        self.tier_asked(r, e, class, presence, &mut false)
    }

    /// `tier`, `asked` set when the presence index answered.
    pub(super) fn tier_asked(
        &self,
        r: ResourceId,
        e: Option<Slot>,
        class: Class,
        presence: &dyn PresenceOracle,
        asked: &mut bool,
    ) -> Tier {
        let a = &self.arena;
        let epoch = self.epoch(r, class);
        match e {
            Some(s) if a.gpu(s).is_some_and(|g| g.epoch == epoch) => Tier::Gpu,
            Some(s) if a.fresh_cpu(s, epoch).is_some() => Tier::Decoded,
            // A sea comes from no store: it is derived, the index unasked.
            _ if matches!(r, ResourceId::Sea { .. }) => Tier::Derived,
            // A wrong hint is believed once; otherwise the index is asked
            // afresh, since a store fills as the session runs.
            Some(s) if a.cold(s).store_missed => Tier::Remote,
            _ => {
                *asked = true;
                match presence.holds(r) {
                    Presence::Stored => Tier::Stored,
                    Presence::Absent => Tier::Remote,
                }
            }
        }
    }

    /// The work `r`, wanted as `w`, asks for now — a load or a delivery —
    /// and, asking for none, the time it waits on (a delivery's backoff or a
    /// retry's) that will change that. `e` is `r`'s slot, found by the
    /// caller: one that reads the slot again looks it up once.
    pub(crate) fn job_of_at(
        &self,
        r: ResourceId,
        w: &Want,
        now: Micros,
        e: Option<Slot>,
    ) -> (Option<Job>, Option<Micros>) {
        let class = self.class_of(r, w.class);
        let epoch = self.epoch(r, class);
        let a = &self.arena;
        match e {
            Some(s) if a.gpu(s).is_some_and(|g| g.epoch == epoch) => (None, None),
            Some(s) if a.has_transit(s) => (None, None),
            Some(s) if a.fresh_cpu(s, epoch).is_some() => {
                let after = a.cold(s).deliver_after;
                if after <= now {
                    (Some(Job::Deliver), None)
                } else {
                    (None, Some(after))
                }
            }
            Some(s) if a.loading(s) => (None, None),
            Some(s) if a.backing_off(s, now) => (None, Some(a.cold(s).retry_at)),
            _ => (Some(Job::Load), None),
        }
    }

    /// Where the work `job` of `r`, wanted as `w`, is kept when it is ahead
    /// of the view: its lane and its key there. An anticipation's load — a
    /// pose's candidate, a preloaded ancestor, a refresh — and a preload's
    /// delivery, which waits decoded for a place on the GPU. Its key is
    /// made of its want, its copies and its store's answer, and of no time:
    /// it holds until one of them changes (`update_jobs`), and the store is
    /// asked again when a load reaches the head of its lane
    /// (`start_ahead`). The present need's work has no place: its score
    /// ages, and the step ranks it; nor has the delivery of an ancestor's
    /// mesh, which the envelope counts with the present need's, nor a
    /// floor resource's, which goes with its swap group (`deliver`).
    pub(crate) fn ahead_place(
        &self,
        r: ResourceId,
        w: &Want,
        job: Job,
        now: Micros,
        e: Option<Slot>,
        presence: &dyn PresenceOracle,
    ) -> Option<Filed> {
        let class = self.class_of(r, w.class);
        let stale = e.is_some_and(|s| self.arena.stale_gpu(s, self.epoch(r, class)));
        let urgency = if stale { Urgency::Refresh } else { w.urgency };
        let preload = is_preload(urgency, r);
        let ahead = match job {
            Job::Load => {
                crate::priority::Precedence::of(urgency)
                    == crate::priority::Precedence::Anticipation
            }
            Job::Deliver => preload && !self.is_floor(class, w.level),
        };
        if !ahead {
            return None;
        }
        let key = self.key_of_at(r, w, now, &|_| false, presence, e);
        // A delivery's turn: the most likely used first, as its place on
        // the GPU is found (`make_room_ahead`).
        let turn = match job {
            Job::Load => 0,
            Job::Deliver => {
                let certain = crate::value::CERTAIN;
                certain - crate::value::probability(&self.spec, urgency, &w.q).min(certain)
            }
        };
        let read = if job == Job::Deliver {
            Read::Decoded
        } else if key.tier == Tier::Derived {
            Read::Derived
        } else if key.tier == Tier::Stored {
            Read::Stored
        } else if e.is_some_and(|s| self.arena.cold(s).store_missed) {
            Read::Missed
        } else {
            Read::Remote
        };
        Some(Filed {
            lane: Lane {
                class,
                origin: Origin::of(r, class),
                read,
                preload,
                pose: job == Job::Load && of_a_pose(&Want { urgency, ..*w }),
            },
            turn,
            key,
            class: w.class,
            level: w.level,
        })
    }

    /// The priority key of `r`, wanted as `w`, now: its urgency (a stale
    /// GPU copy's refresh), score and tier.
    pub(super) fn key_of(
        &self,
        r: ResourceId,
        w: &Want,
        now: Micros,
        coarsening: &dyn Fn(TileId) -> bool,
        presence: &dyn PresenceOracle,
    ) -> PriorityKey {
        self.key_of_at(r, w, now, coarsening, presence, self.arena.find(r))
    }

    /// [`Budget::key_of`], `r`'s slot found already (`e`).
    pub(super) fn key_of_at(
        &self,
        r: ResourceId,
        w: &Want,
        now: Micros,
        coarsening: &dyn Fn(TileId) -> bool,
        presence: &dyn PresenceOracle,
        e: Option<Slot>,
    ) -> PriorityKey {
        let class = self.class_of(r, w.class);
        let epoch = self.epoch(r, class);
        let a = &self.arena;
        let mut urgency = w.urgency;
        if e.is_some_and(|s| a.stale_gpu(s, epoch)) {
            urgency = Urgency::Refresh;
        }
        let waited = e
            .and_then(|s| a.cold(s).first_wanted())
            .map(|f| now.since(f))
            .unwrap_or(Micros::ZERO);
        // How many wanted tiles it stands in for, as a fallback.
        let cover = match self.down.drawn(r) {
            Some(i) if i.role == Role::Fallback => sat_u32(self.down.serves(r)),
            _ => 0,
        };
        let tier = self.tier(r, e, class, presence);
        let precedence = crate::priority::Precedence::of(urgency);
        let sc = if precedence >= crate::priority::Precedence::Value {
            // The one currency (spec §1b): what loading it gains, from its
            // arrival on.
            let p = crate::value::probability(&self.spec, urgency, &w.q);
            let due = crate::value::due(urgency, &w.q);
            let gain = crate::value::load_gain(&self.costed, p, w.q.centrality, tier, due);
            let gain = i64::try_from(gain.0).unwrap_or(i64::MAX);
            if precedence == crate::priority::Precedence::Anticipation {
                // Coarse before fine, whatever the value
                // (`docs/explorations/budget-preload-by-expected-value.md`
                // §7bis): a coarse tile is the fallback of everything under
                // it, so no preload of a finer level starts before one of a
                // coarser — the level in the top bits, the value under.
                coarse_first(w.level, gain)
            } else {
                gain
            }
        } else {
            let centre = u32::from(self.spec.params.centre_permille);
            let mut sc = score(w.q, waited, self.cfg.age_full, cover, centre);
            if urgency == Urgency::Hole && coarsening(r.tile()) {
                // At the ceiling a coarser covering tile frees bytes: first.
                sc += 1_000_000;
            }
            sc
        };
        PriorityKey {
            precedence,
            urgency,
            score: Reverse(sc),
            tier,
            resource: r,
        }
    }
}
