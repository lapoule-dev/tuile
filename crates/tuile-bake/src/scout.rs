// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Tiles fetched into the tile store ahead of a bake, without touching it.
//!
//! A bake converges its frames one after another, and from cold each frame
//! waits on chains: a tile's children are asked for once it has arrived,
//! and the next frame's tiles once this one is placed. The frames just
//! ahead are announced to the bake's own session ([`Session::ahead`]),
//! which loads their tiles with the load slots the current frame leaves —
//! as far as `TUILE_BAKE_AHEAD` frames (default 8), and no further: the
//! session pays for every view it is given on every pass.
//!
//! A [`Scout`] works past that horizon. It walks the frames beyond the
//! announced ones, up to its lead, on sessions of its own over the same
//! sources and the same tile store: every tile one of those frames will
//! want and the store lacks is fetched by a scout and written to the store,
//! where the bake's session later finds it — a store read in place of a
//! round trip to the source, by the time the bake announces that frame.
//!
//! # Why sessions of their own
//!
//! Fetching ahead must change nothing of what a bake selects, only how long
//! it waits, and must never take anything from the frame being baked. A
//! scout's sessions share nothing with the bake's but the store, and the
//! store answers a tile with the bytes its source served, whoever asked
//! first. So the bake's residency, its load slots and the heights it aims
//! with are its own: with scouts or without, it converges on the same views,
//! from the same residency, onto the same selections; only where its tiles
//! come from changes.
//!
//! Without a tile store there is nowhere for a scout to put what it fetches,
//! and no scout is started ([`Session::scout`]).
//!
//! [`Session::ahead`]: crate::Session::ahead
//! [`Session::scout`]: crate::Session::scout

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tuile_core::traversal::ViewStateParams;

use crate::globe::GlobeConfig;
use crate::session::{count_knob, Finish, Session};
use crate::Cancel;

/// Lanes a scout walks, unless `TUILE_SCOUT_LANES` says: each one a session
/// converging one frame at a time.
const LANES: usize = 2;
/// How many frames past the one the bake converges a scout may work,
/// unless `TUILE_SCOUT_LEAD` says. Always past the announced frames.
const LEAD: usize = 24;
/// What a lane's session keeps of what its frames leave behind, in MiB,
/// unless `TUILE_SCOUT_KEEP_MIB` says: it only fetches.
const KEEP_MIB: u64 = 256;
/// Longest a lane waits on one frame: a frame it gives up is one whose
/// tiles the bake fetches itself.
const PATIENCE: Duration = Duration::from_secs(300);

/// The frames handed to a scout, and how far its lanes may go.
#[derive(Default)]
struct Queue {
    /// The views of the frames given and not taken, by their place in the
    /// bake's order.
    views: BTreeMap<usize, Vec<ViewStateParams>>,
    /// Where the next frame given goes: every place before it was given.
    given: usize,
    /// The first place a lane may take.
    next: usize,
    /// The place of the frame the bake converges.
    reached: usize,
    stop: bool,
}

/// How far a scout works, against the frame the bake converges.
#[derive(Clone, Copy, Debug)]
struct Reach {
    /// The frames the bake announces to its own session: a scout takes
    /// none of them ([`crate::session::frames_ahead`]).
    near: usize,
    /// The farthest frame past the bake's a scout takes.
    lead: usize,
    /// The frames of the bake.
    len: usize,
}

impl Reach {
    /// The places a scout works while the bake converges `place`.
    fn past(self, place: usize) -> Range<usize> {
        (place + self.near + 1).min(self.len)..(place + self.lead + 1).min(self.len)
    }
}

impl Queue {
    /// The bake converges `place`: the places still to give.
    fn reached(&mut self, place: usize, reach: Reach) -> Range<usize> {
        let past = reach.past(place);
        self.reached = self.reached.max(place);
        self.next = self.next.max(past.start);
        let start = self.next.max(self.given);
        // What the bake has gone by, nobody will take.
        self.views = self.views.split_off(&self.next);
        start..past.end.max(start)
    }

    /// Takes `views`, the frames from `first` on, in order.
    fn give(&mut self, first: usize, views: Vec<Vec<ViewStateParams>>) {
        let count = views.len();
        for (place, views) in (first..).zip(views) {
            if place >= self.next {
                self.views.insert(place, views);
            }
        }
        if count > 0 {
            self.given = self.given.max(first + count);
        }
    }

    /// The next frame for a lane: the first given past the announced ones
    /// and within the lead.
    fn take(&mut self, reach: Reach) -> Option<(usize, Vec<ViewStateParams>)> {
        let last = self.reached + reach.lead;
        if self.next > last {
            return None;
        }
        let place = *self.views.range(self.next..=last).next()?.0;
        self.next = place + 1;
        let views = self.views.remove(&place)?;
        Some((place, views))
    }
}

struct Shared {
    queue: Mutex<Queue>,
    moved: Condvar,
    reach: Reach,
}

/// Fetches into the tile store, on sessions of its own, the tiles of the
/// frames a bake converges after the ones it announces. Dropped, it stops:
/// its lanes take no frame more, and the one each converges is cancelled.
pub struct Scout {
    shared: Arc<Shared>,
    cancel: Cancel,
}

impl Scout {
    /// Scouts for a bake of `len` frames on `config`'s sources, into its
    /// tile store: `TUILE_SCOUT_LANES` sessions (default 2, at least one),
    /// each converging the next frame no lane has taken, past the frames
    /// announced and at most `TUILE_SCOUT_LEAD` frames (default 24) ahead
    /// of the bake. `None` without a tile store. A lane whose globe cannot
    /// be opened does not scout; the bake does not depend on it.
    pub fn start(config: &GlobeConfig, len: usize) -> Option<Self> {
        config.tile_cache.as_ref()?;
        let lanes = count_knob("TUILE_SCOUT_LANES").unwrap_or(LANES).max(1);
        let near = crate::session::frames_ahead();
        let lead = count_knob("TUILE_SCOUT_LEAD").unwrap_or(LEAD).max(near + 1);
        let keep = count_knob("TUILE_SCOUT_KEEP_MIB").map_or(KEEP_MIB, |m| m as u64);
        let cancel = Cancel::new();
        let mut config = config.clone();
        // Nothing composed nor encoded: the fetches are those of a bake
        // that finishes its tiles into pictures, the work is not.
        config.session.finish = Finish::Identity;
        config.session.fail_on_tile_errors = false;
        config.session.frame_timeout = PATIENCE;
        config.session.release_beyond = Some(keep << 20);
        config.session.cancel = cancel.clone();
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            moved: Condvar::new(),
            reach: Reach { near, lead, len },
        });
        for lane in 0..lanes {
            let (shared, config) = (Arc::clone(&shared), config.clone());
            let spawned = std::thread::Builder::new()
                .name(format!("tuile-scout-{lane}"))
                .spawn(move || walk(lane, &config, &shared));
            if let Err(e) = spawned {
                tracing::warn!(lane, error = %e, "a scout's lane did not start");
            }
        }
        tracing::info!(
            lanes,
            near,
            lead,
            frames = len,
            "scouting ahead of the bake"
        );
        Some(Self { shared, cancel })
    }

    /// The bake converges the frame at `place` of its order: lanes take
    /// nothing before the frames it announces nor more than the lead past
    /// it. Returns the places whose views the scout still wants
    /// ([`Self::give`]); empty when it has them all.
    pub fn reached(&self, place: usize) -> Range<usize> {
        let Ok(mut queue) = self.shared.queue.lock() else {
            return 0..0;
        };
        let wanted = queue.reached(place, self.shared.reach);
        drop(queue);
        self.shared.moved.notify_all();
        wanted
    }

    /// The views of the frames from `first` on, in the bake's order, as far
    /// as they are known: fewer than asked leaves the rest wanted.
    pub fn give(&self, first: usize, views: Vec<Vec<ViewStateParams>>) {
        let Ok(mut queue) = self.shared.queue.lock() else {
            return;
        };
        queue.give(first, views);
        drop(queue);
        self.shared.moved.notify_all();
    }
}

impl Drop for Scout {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.stop = true;
        }
        self.shared.moved.notify_all();
        self.cancel.cancel();
    }
}

/// One lane: a session of its own, converging the frames no lane has taken
/// yet, as far ahead as the bake allows. A session a frame ended is opened
/// again for the next one.
fn walk(lane: usize, config: &GlobeConfig, shared: &Shared) {
    let metrics = tuile_core::metrics::metrics();
    let mut session: Option<Session> = None;
    while let Some(views) = next_frame(shared) {
        if session.is_none() {
            session = match Session::globe(config.clone()) {
                Ok(session) => Some(session),
                Err(e) => {
                    tracing::warn!(lane, error = %e, "a scout's lane could not open its globe");
                    return;
                }
            };
        }
        let Some(walking) = session.as_mut() else {
            return;
        };
        metrics.scout_frames.inc();
        if let Err(e) = walking.frame(views) {
            if config.session.cancel.is_cancelled() {
                return;
            }
            metrics.scout_frames_given_up.inc();
            tracing::debug!(lane, error = %e, "a scout gave up a frame; the bake fetches it");
            session = None;
        }
    }
}

/// The views of the next frame a lane converges, once there is one; `None`
/// once the scout is dropped.
fn next_frame(shared: &Shared) -> Option<Vec<ViewStateParams>> {
    let mut queue = shared.queue.lock().ok()?;
    loop {
        if queue.stop {
            return None;
        }
        if let Some((_, views)) = queue.take(shared.reach) {
            return Some(views);
        }
        queue = shared.moved.wait(queue).ok()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REACH: Reach = Reach {
        near: 8,
        lead: 24,
        len: 100,
    };

    fn frame(place: usize) -> Vec<ViewStateParams> {
        let pose = tuile_tape::Frame {
            position: [place as f64, 0.0, 0.0],
            direction: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            fovy: 1.0,
        };
        vec![crate::pose_view(&pose, (1.0, 1.0))]
    }

    fn place_of(views: &[ViewStateParams]) -> usize {
        views[0].position.x as usize
    }

    fn give(queue: &mut Queue, places: Range<usize>) {
        let first = places.start;
        queue.give(first, places.map(frame).collect());
    }

    fn taken(queue: &mut Queue) -> Vec<usize> {
        std::iter::from_fn(|| queue.take(REACH))
            .map(|(place, views)| {
                assert_eq!(place_of(&views), place, "the views of another frame");
                place
            })
            .collect()
    }

    #[test]
    fn a_scout_works_past_the_announced_frames_up_to_its_lead() {
        let mut queue = Queue::default();
        let wanted = queue.reached(0, REACH);
        assert_eq!(wanted, 9..25, "past the 8 announced, 24 at most");
        give(&mut queue, wanted);
        assert_eq!(taken(&mut queue), (9..25).collect::<Vec<_>>());
    }

    #[test]
    fn each_frame_is_given_once_and_taken_once() {
        let mut queue = Queue::default();
        let mut all = Vec::new();
        for place in 0..REACH.len {
            let wanted = queue.reached(place, REACH);
            give(&mut queue, wanted);
            all.extend(taken(&mut queue));
        }
        assert_eq!(all, (9..REACH.len).collect::<Vec<_>>());
    }

    #[test]
    fn frames_the_bake_reached_are_no_longer_taken() {
        let mut queue = Queue::default();
        let wanted = queue.reached(0, REACH);
        give(&mut queue, wanted);
        // The lanes were slow: the bake is at 10, announcing up to 18.
        let wanted = queue.reached(10, REACH);
        assert_eq!(wanted, 25..35);
        assert_eq!(
            taken(&mut queue),
            (19..25).collect::<Vec<_>>(),
            "nothing the bake announces or went by"
        );
    }

    #[test]
    fn views_not_known_yet_stay_wanted() {
        let mut queue = Queue::default();
        let wanted = queue.reached(0, REACH);
        // Only the first three are known.
        give(&mut queue, wanted.start..wanted.start + 3);
        assert_eq!(queue.reached(0, REACH), 12..25);
        assert_eq!(taken(&mut queue), vec![9, 10, 11]);
    }

    #[test]
    fn nothing_past_the_last_frame() {
        let mut queue = Queue::default();
        let reach = Reach { len: 12, ..REACH };
        assert_eq!(queue.reached(0, reach), 9..12);
        assert!(queue.reached(5, reach).is_empty());
    }
}
