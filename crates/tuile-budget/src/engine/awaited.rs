// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the view waits for, said for whoever looks at it: whether something
//! it needs is on its way, and whether something it needs has failed. Read
//! by no decision.

use std::collections::BTreeSet;

use crate::decisions::Decisions;
use crate::downstream::Wants;
use crate::need::Membership;
use crate::need_state::TileNeed;
use crate::origin::Origin;
use crate::priority::{PriorityKey, Urgency};
use crate::sorted::SortedMap;
use crate::types::{Micros, ResourceId, TileId};
use crate::Budget;

use super::{Job, Want};

impl Budget {
    /// Sets `d.view_loading` and `d.view_failing`, once the step's starts
    /// and deliveries are in `d`. `jobs` is the work it ranked.
    ///
    /// Looks only at what is in flight for the view, at what this step
    /// started or handed over, at what failed, and while an origin is down
    /// at what waits for it: nothing at rest.
    pub(super) fn say_awaited(
        &mut self,
        now: Micros,
        jobs: &[(PriorityKey, Job, Want)],
        wants: Wants<'_>,
        tiles: &SortedMap<TileId, TileNeed>,
        d: &mut Decisions,
    ) {
        let arena = &self.arena;
        self.troubled
            .retain(|r| arena.find(*r).is_some_and(|s| arena.cold(s).failures > 0));
        // Worked out for the first floor resource that comes up.
        let mut bare: Option<BTreeSet<TileId>> = None;
        let mut is_needed = |r: ResourceId, urgency: Urgency| match urgency {
            Urgency::Floor => bare
                .get_or_insert_with(|| self.under_bare_ground(tiles))
                .contains(&r.tile()),
            _ => urgency <= Urgency::Drape,
        };
        let (mut loading, mut failing) = (false, false);
        let started = d.start.iter().map(|s| s.resource);
        let handed = d.deliver.iter().map(|(r, _)| *r);
        let looked_at = (self.down.flying())
            .chain(started)
            .chain(handed)
            .chain(self.troubled.iter().copied());
        for r in looked_at {
            if loading && failing {
                break;
            }
            self.walk(1);
            let (Some(w), Some(s)) = (wants.get(&r), arena.find(r)) else {
                continue;
            };
            let has_failed = arena.cold(s).has_failed();
            if has_failed && failing || !has_failed && loading {
                continue;
            }
            // Late, and due to be tried again: not one that waits for room.
            let is_late = || {
                !arena.has_cpu(s)
                    && arena.cold(s).failures > 0
                    && (arena.backing_off(s, now) || self.origin_holds_back(r, arena.class(s), now))
            };
            let is_awaited = has_failed || arena.loading(s) || arena.has_transit(s) || is_late();
            if is_awaited && is_needed(r, w.urgency) {
                failing |= has_failed;
                loading |= !has_failed;
            }
        }
        // Not tried itself yet, for its origin's sake: it is as what the
        // origin was last asked for.
        let held_up = jobs.iter().filter(|_| self.origins.any_down());
        for (key, job, w) in held_up {
            if loading && failing {
                break;
            }
            self.walk(1);
            let (r, class) = (key.resource, self.class_of(key.resource, w.class));
            let is_new = arena
                .find(r)
                .is_none_or(|s| !arena.loading(s) && arena.cold(s).failures == 0);
            if *job == Job::Load
                && is_new
                && self.origin_holds_back(r, class, now)
                && is_needed(r, w.urgency)
            {
                let has_failed = self.origins.has_failed(Origin::of(r, class));
                failing |= has_failed;
                loading |= !has_failed;
            }
        }
        (d.view_loading, d.view_failing) = (loading, failing);
    }

    /// The tiles in view that are not drawn as themselves in what they need,
    /// and all above them: where the floor is what is seen, or what is waited
    /// for.
    fn under_bare_ground(&self, tiles: &SortedMap<TileId, TileNeed>) -> BTreeSet<TileId> {
        let mut under = BTreeSet::new();
        self.walk(tiles.len());
        for (t, tn) in tiles.iter() {
            let is_seen = matches!(tn.membership, Membership::Drawn | Membership::Blocker);
            if !is_seen || self.tile_exact(*t, tn) {
                continue;
            }
            let mut up = Some(*t);
            while let Some(tile) = up.filter(|tile| under.insert(*tile)) {
                self.walk(1);
                up = self.tiles.get(&tile).and_then(|i| i.parent());
            }
        }
        under
    }
}
