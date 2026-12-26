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
use crate::priority::Urgency;
use crate::sorted::SortedMap;
use crate::types::{Micros, TileId};
use crate::Budget;

impl Budget {
    /// Sets `d.view_loading` and `d.view_failing`, once the step's starts
    /// and deliveries are in `d`.
    ///
    /// Looks only at what is in flight for the view, at what this step
    /// started or handed over, and at what failed: nothing at rest.
    pub(super) fn say_awaited(
        &mut self,
        now: Micros,
        wants: Wants<'_>,
        tiles: &SortedMap<TileId, TileNeed>,
        d: &mut Decisions,
    ) {
        let arena = &self.arena;
        self.troubled
            .retain(|r| arena.find(*r).is_some_and(|s| arena.cold(s).failures > 0));
        let started = d.start.iter().map(|s| s.resource);
        let handed = d.deliver.iter().map(|(r, _)| *r);
        let looked_at = (self.down.flying())
            .chain(started)
            .chain(handed)
            .chain(self.troubled.iter().copied());
        // Worked out for the first floor resource that comes up.
        let mut bare: Option<BTreeSet<TileId>> = None;
        let (mut loading, mut failing) = (false, false);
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
            let counts = w.urgency <= Urgency::Drape
                && (has_failed || arena.loading(s) || arena.has_transit(s) || is_late())
                && (w.urgency != Urgency::Floor
                    || bare
                        .get_or_insert_with(|| self.under_bare_ground(tiles))
                        .contains(&r.tile()));
            if counts {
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
