// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The imagery crossfade's stacks (`docs/explorations/imagery-crossfade.md`).
//!
//! When the drape a drawn mesh wears for a layer changes, the one it wore
//! stays under the new one, so the new one can be faded in over it on the
//! same surface. When drawn meshes leave the draw set and an ancestor or a
//! descendant of theirs takes their ground (a zoom), the taker wears their
//! pictures over its own drape, fading out (law 11). This module keeps
//! those stacks: it starts one when a worn drape changes or a zoom swaps
//! meshes, puts a third drape on top of a stack already fading, drops a
//! drape once the weight over it is 1 — by the clock, the fade and the
//! consumer's lag after the drape over it went on (law 4), or by the
//! camera: the scene's weight, read from the mesh's texel footprint (law
//! S1), and the ramp of a picture that landed late (law S3), as the
//! configuration's [`FadeDriver`] says — and
//! collapses every stack when the budget is pressed. It
//! keeps its drapes from eviction for as long as they are in a stack, and it
//! writes them into the draw set as [`DrawSet::under`](crate::DrawSet::under).
//!
//! Which changes start a fade at all, and how many a mesh may be in, is the
//! configuration's [`FadeStart`] (laws 13 and 14): a change it does not
//! admit is made at once, and a picture arriving on a stack already fading
//! takes the running fade's place rather than start another.
//!
//! It never changes the drape a mesh wears: the top of every stack is the
//! drape the step chose. No clock of its own: the step's footprints and the
//! step's time are what it reads (law S4).

use std::collections::BTreeMap;

use smallvec::SmallVec;

use crate::config::{FadeDriver, FadeDuring, FadeStart};
use crate::decisions::{DrapeChoice, DrawSet, Underlay};
use crate::imagery::{scene_complete, GeoRect, UvTransform};
use crate::types::{LayerId, Micros, ResourceId, TileId};

/// The drapes fading in a stack can hold over its bottom: a third drape
/// arriving during a fade goes on top of the two, and a fourth drops the
/// bottom.
pub const MAX_FADING: usize = 2;

/// The pictures that can fade out over a mesh's drape for one layer: the
/// four quarters of a zoom-out, and as many carried from an earlier swap.
/// One more drops the oldest, the most faded out.
pub const MAX_OVER: usize = 8;

/// A drape beside the top of a stack. Under it: when the drape went on top
/// itself (the bottom's is not read: it is drawn opaque). Over it: when the
/// swap that put it there happened, which its fade out counts from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Entry {
    drape: Underlay,
    since: Micros,
    /// Whether it landed after it was asked (law S3): under, when it went
    /// on top; over, the swap that put it there.
    landed: bool,
}

/// The step's time, and what ends a fade at it: the driver, and how long
/// a ramp is covered — the fade and the consumer's lag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Clock {
    /// The budget's time this step.
    pub now: Micros,
    /// The fade's duration and the consumer's lag (laws 4 and S3).
    pub hold: Micros,
    /// What the weights follow.
    pub driver: FadeDriver,
    /// Which changes start a fade (laws 13 and 14).
    pub start: FadeStart,
    /// How long the camera has been at rest: since the last step whose
    /// need moved the view. None on a step that moved it.
    pub rested: Option<Micros>,
}

impl Clock {
    /// Whether a ramp started at `since` still runs.
    fn runs(&self, since: Micros) -> bool {
        self.now < since.plus(self.hold)
    }
}

/// One drawn mesh's stack for one layer.
#[derive(Clone, Debug, PartialEq)]
struct Stack {
    /// Under the top, bottom first. In place: a stack holds at most a
    /// bottom and [`MAX_FADING`] drapes, one more for the instant a drape
    /// goes on top of a full one.
    under: SmallVec<[Entry; MAX_FADING + 1]>,
    /// Over the top, fading out, newest first: the pictures of the meshes
    /// whose ground this one took. At most [`MAX_OVER`].
    over: SmallVec<[Entry; 4]>,
    /// The top: the drape the mesh wears for the layer.
    top: ResourceId,
    /// The top's imagery level.
    level: u32,
    /// When the top went on.
    since: Micros,
    /// Whether the top landed after it was asked (law S3).
    landed: bool,
    /// The mesh's texel footprint ratio this step: what the scene's weight
    /// is read from (law S1). 0 when unknown: no scene weight.
    ratio: f64,
}

impl Stack {
    /// A stack with nothing beside its top yet.
    fn bare(top: DrapeChoice, since: Micros, landed: bool) -> Self {
        Stack {
            under: SmallVec::new(),
            over: SmallVec::new(),
            top: top.resource,
            level: top.level,
            since,
            landed,
            ratio: 0.0,
        }
    }

    /// Whether a drape of level `new`, on top since `since`, covers one of
    /// level `old` whole. By the clock ([`FadeDriver::Time`]): its ramp is
    /// over — the hold of the budget's time since it went on (law 4),
    /// wherever the camera is. By the camera ([`FadeDriver::Scene`]): the
    /// scene's weight is 1 at this step's footprint (law S1) and, for a
    /// drape that `landed` after it was asked, its ramp is over (law S3); a
    /// change the camera made is the scene's alone.
    fn covers(&self, at: Clock, (new, old): (u32, u32), since: Micros, landed: bool) -> bool {
        match at.driver {
            FadeDriver::Time => !at.runs(since),
            FadeDriver::Scene => {
                !(landed && at.runs(since)) && scene_complete(self.ratio, new, old, landed)
            }
        }
    }

    /// Drops what a drape over it covers whole ([`Self::covers`]):
    /// everything under the highest such drape — the whole stack once the
    /// top covers what is under it — and every picture over the top that
    /// the top covers whole.
    fn expire(&mut self, at: Clock) {
        let (top, since, landed) = (self.level, self.since, self.landed);
        let over = std::mem::take(&mut self.over);
        self.over = over
            .into_iter()
            .filter(|e| !self.covers(at, (top, e.drape.level), e.since, e.landed))
            .collect();
        if self
            .under
            .last()
            .is_some_and(|e| self.covers(at, (top, e.drape.level), since, landed))
        {
            self.under.clear();
            return;
        }
        let covered = (1..self.under.len()).rev().find(|&i| {
            let (e, below) = (&self.under[i], &self.under[i - 1]);
            self.covers(at, (e.drape.level, below.drape.level), e.since, e.landed)
        });
        if let Some(i) = covered {
            self.under.drain(..i);
        }
    }

    /// Whether a ramp in it still runs: the top's, a drape's under it, or
    /// a picture's over it. By the clock every fade is a ramp; by the
    /// camera, a landing's only.
    fn ramping(&self, at: Clock) -> bool {
        let runs = |landed: bool, since: Micros| {
            (landed || at.driver == FadeDriver::Time) && at.runs(since)
        };
        (!self.under.is_empty() && runs(self.landed, self.since))
            || self.under.iter().skip(1).any(|e| runs(e.landed, e.since))
            || self.over.iter().any(|e| runs(e.landed, e.since))
    }

    /// Nothing beside the top.
    fn is_empty(&self) -> bool {
        self.under.is_empty() && self.over.is_empty()
    }

    /// The budget's time at which the drape over the `i`th under went on
    /// top.
    fn covered_since(&self, i: usize) -> Micros {
        self.under.get(i + 1).map_or(self.since, |e| e.since)
    }

    /// Whether the drape over the `i`th under landed after it was asked.
    fn covered_landed(&self, i: usize) -> bool {
        self.under.get(i + 1).map_or(self.landed, |e| e.landed)
    }

    /// Everything beside the top, as the draw set carries it: the drapes
    /// under, bottom first, each with the time the drape over it went on
    /// top; then the pictures over, newest first.
    fn underlays(&self) -> impl Iterator<Item = Underlay> + '_ {
        let under = self.under.iter().enumerate().map(|(i, e)| Underlay {
            since: self.covered_since(i),
            over: false,
            landed: self.covered_landed(i),
            ratio: self.ratio,
            ..e.drape
        });
        let over = self.over.iter().map(|e| Underlay {
            since: e.since,
            over: true,
            landed: e.landed,
            ratio: self.ratio,
            ..e.drape
        });
        under.chain(over)
    }
}

/// The stacks of every drawn mesh in a fade.
#[derive(Clone, Debug, Default)]
pub(crate) struct Fades {
    /// By mesh, then layer.
    stacks: BTreeMap<(ResourceId, LayerId), Stack>,
    /// The drapes beside a top, and the seas worn with them, and how many
    /// stacks hold each: kept from eviction while in one.
    held: BTreeMap<ResourceId, u32>,
    /// The drapes drawn meshes wore that this step's items replace, for
    /// the same layer: where a fade may start.
    changed: Vec<(ResourceId, DrapeChoice)>,
    /// The drapes of the meshes that left the draw set this step.
    vanished: Vec<(ResourceId, DrapeChoice)>,
    /// The meshes whose drawn item changed this step, still drawn.
    touched: Vec<ResourceId>,
    /// Of those, the meshes that were not drawn the step before.
    entered: Vec<ResourceId>,
    /// The stacks a ramp still holds — every one by the clock, a
    /// landing's by the camera (law S3): work left, which time alone ends.
    /// The others the scene holds, for as long as the camera stays.
    ramping: usize,
    /// The drapes beside a top in a stack a ramp holds: kept even from
    /// the room the budget's own work makes. The others — blends the
    /// scene holds for as long as the camera stays — give way to it (law
    /// S2).
    firm: BTreeMap<ResourceId, ()>,
    /// What the last step changed in `firm`, in resource order: a drape
    /// that came in (`true`) or went out (`false`). Empty on a step that
    /// moved no ramp.
    firm_moved: Vec<(ResourceId, bool)>,
    /// When the last fade of a mesh for a layer ended, kept for as long as
    /// the start rule makes the next change at once ([`FadeStart::quiet`]).
    /// Empty without a quiet time.
    ended: BTreeMap<(ResourceId, LayerId), Micros>,
    /// When the fades being gathered start ([`FadeStart::gather`], law
    /// 15): the end of the window the first of them opened. A window is
    /// open while the step's time is before it.
    gathered: Micros,
}

/// What one step did to the stacks, for its statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FadeStep {
    /// Fades started this step.
    pub started: u32,
    /// Stacks collapsed by pressure this step.
    pub yielded: u32,
    /// Drapes changed on a mesh drawn before and after.
    pub changed: u32,
    /// Of those, a layer changed for its substitute or back.
    pub switched: u32,
    /// Changes that started no fade: pressed, or the old drape gone.
    pub refused: u32,
    /// Meshes that left the draw set, their ground taken by an ancestor or
    /// a descendant.
    pub swapped: u32,
    /// Meshes wearing the picture of a mesh whose ground they took.
    pub inherited: u32,
    /// Fades started by a picture that landed late (law S3).
    pub landed: u32,
    /// Changes the start rule asked no fade for (law 13): made at once.
    pub spared: u32,
    /// Pictures that arrived on a stack already fading and started no fade
    /// of their own (law 14).
    pub joined: u32,
}

/// What a step reads of the tiles: a tile's parent, its footprint, the
/// texel footprint ratio of a drawn mesh, and what landed this step.
pub(crate) struct Places<P, R, F, L> {
    /// A tile's parent, as the need told it.
    pub parent: P,
    /// A tile's footprint, as the need told it.
    pub rect: R,
    /// A drawn mesh's texel footprint ratio this step (law S1), 0 when the
    /// step does not know it.
    pub ratio: F,
    /// Whether a resource came onto the GPU this step: a picture that was
    /// waiting for its load (law S3).
    pub landed: L,
}

impl Fades {
    /// `mesh`'s drawn item no longer wears `was`: another drape replaces
    /// it for its layer this step.
    pub fn note(&mut self, mesh: ResourceId, was: DrapeChoice) {
        self.changed.push((mesh, was));
    }

    /// `mesh` left the draw set this step, wearing `was`.
    pub fn vanish(&mut self, mesh: ResourceId, was: DrapeChoice) {
        self.vanished.push((mesh, was));
    }

    /// `mesh`'s drawn item changed this step, and it is still drawn.
    pub fn touch(&mut self, mesh: ResourceId) {
        self.touched.push(mesh);
    }

    /// `mesh` entered the draw set this step: it was not drawn the step
    /// before.
    pub fn enter(&mut self, mesh: ResourceId) {
        self.touched.push(mesh);
        self.entered.push(mesh);
    }

    /// Whether `r` is beside the top of a stack.
    pub fn holds(&self, r: ResourceId) -> bool {
        !self.held.is_empty() && self.held.contains_key(&r)
    }

    /// The drapes beside a top, each once.
    pub fn held(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.held.keys().copied()
    }

    /// The stacks with a drape beside their top.
    pub fn fading(&self) -> usize {
        self.stacks.len()
    }

    /// Whether `r` is beside the top of a stack a ramp holds: any fade by
    /// the clock, a landing's by the camera.
    pub fn holds_firm(&self, r: ResourceId) -> bool {
        !self.firm.is_empty() && self.firm.contains_key(&r)
    }

    /// What the last step changed in the drapes a ramp holds
    /// ([`Self::holds_firm`]): each drape that came in (`true`) or went
    /// out (`false`), in resource order.
    pub fn firm_moved(&self) -> &[(ResourceId, bool)] {
        &self.firm_moved
    }

    /// Notes in `firm_moved` what the step changed from `old`, the drapes
    /// a ramp held before it, to `firm`: a merge of the two, which the
    /// step's own rebuild of `firm` already walked.
    fn note_firm(&mut self, old: &BTreeMap<ResourceId, ()>) {
        self.firm_moved.clear();
        let (mut a, mut b) = (old.keys().peekable(), self.firm.keys().peekable());
        loop {
            let moved = match (a.peek(), b.peek()) {
                (Some(x), Some(y)) if x == y => {
                    a.next();
                    b.next();
                    continue;
                }
                (Some(&&x), Some(&&y)) if x < y => {
                    a.next();
                    (x, false)
                }
                (Some(&&x), None) => {
                    a.next();
                    (x, false)
                }
                (_, Some(&&y)) => {
                    b.next();
                    (y, true)
                }
                (None, None) => break,
            };
            self.firm_moved.push(moved);
        }
    }

    /// The stacks a ramp still holds, as of the last step.
    pub fn ramping(&self) -> usize {
        self.ramping
    }

    /// When a fade asked for at `at` starts its ramp (law 15): at once
    /// without a gathering time; otherwise at the end of the window open at
    /// `at`, which this fade opens if none is.
    fn start(&mut self, at: Clock) -> Micros {
        let gather = at.start.gather;
        if gather == Micros::ZERO {
            return at.now;
        }
        if at.now >= self.gathered {
            self.gathered = at.now.plus(gather);
        }
        self.gathered
    }

    /// Whether `key`'s last fade ended less than the rule's quiet time
    /// before `at` (law 14): its next change is made at once.
    fn quiet(&self, key: (ResourceId, LayerId), at: Clock) -> bool {
        self.ended
            .get(&key)
            .is_some_and(|t| at.now < t.plus(at.start.quiet))
    }

    /// The step: `worn(mesh)` is what each mesh now wears (none for a mesh
    /// not drawn), `drawable(r)` whether a drape (or its sea) is on the
    /// GPU and may be drawn, `places` where the tiles are. A changed mesh
    /// whose worn drape of a layer differs from the one it wore starts a
    /// fade, or puts the new drape on top of the stack it has; a mesh that
    /// took the ground of meshes that left the draw set wears their pictures
    /// over its drape; neither when the step is `pressed`, nor when the
    /// start rule (`at.start`, laws 13 and 14) asks no fade for the change:
    /// the new picture is then worn at once. Every stack then
    /// reads its mesh's footprint and drops what a drape over it covers
    /// whole at `at` (by the clock, the hold since that drape went on: law
    /// 4; by the camera, the scene's weight 1 and a landing's hold: laws
    /// S2, S3), or everything when `pressed`, and what is no longer
    /// drawable; a sea under a top no longer drawable stops being worn.
    pub fn step<'a, W, I, P, R, F, L>(
        &mut self,
        at: Clock,
        pressed: bool,
        worn: W,
        drawable: impl Fn(ResourceId) -> bool,
        places: Places<P, R, F, L>,
    ) -> FadeStep
    where
        W: Fn(ResourceId) -> Option<I>,
        I: Iterator<Item = &'a crate::decisions::DrapeChoice>,
        P: Fn(TileId) -> Option<TileId>,
        R: Fn(TileId) -> Option<GeoRect>,
        F: Fn(ResourceId) -> f64,
        L: Fn(ResourceId) -> bool,
    {
        let now = at.now;
        let mut out = FadeStep::default();
        let mut vanished = std::mem::take(&mut self.vanished);
        let mut touched = std::mem::take(&mut self.touched);
        let mut entered = std::mem::take(&mut self.entered);
        let pairs = if !vanished.is_empty() && !touched.is_empty() {
            swaps(
                &mut vanished,
                (&mut touched, &mut entered),
                &worn,
                &places.parent,
            )
        } else {
            Vec::new()
        };
        entered.clear();
        self.entered = entered;
        if !pairs.is_empty() {
            let mut gone: Vec<ResourceId> = pairs.iter().map(|p| p.1).collect();
            gone.sort_unstable();
            gone.dedup();
            out.swapped = sat(gone.len());
        }
        if self.changed.is_empty() && self.stacks.is_empty() && pairs.is_empty() {
            vanished.clear();
            touched.clear();
            self.vanished = vanished;
            self.touched = touched;
            self.ramping = 0;
            let old = std::mem::take(&mut self.firm);
            self.note_firm(&old);
            return out;
        }
        let mut changed = std::mem::take(&mut self.changed);
        // A drape replaced twice in a step: the first note is the drape it
        // wore. Sorted, so the order of the stacks touched is the meshes'.
        changed.sort_by_key(|(m, was)| (*m, was.layer));
        changed.dedup_by_key(|(m, was)| (*m, was.layer));
        for (mesh, old) in &changed {
            // A layer the mesh no longer wears is no fade: its stack, if
            // any, goes with the check of the tops below. A layer and its
            // substitute are one picture of the ground.
            let Some(c) = worn(*mesh)
                .and_then(|mut d| d.find(|c| c.layer.base() == old.layer.base()))
                .copied()
            else {
                continue;
            };
            if old.layer == c.layer && old.resource == c.resource && same_uv(old.uv, c.uv) {
                continue;
            }
            out.changed += 1;
            if old.layer != c.layer {
                out.switched += 1;
                // The stack of the layer it wore goes on as the new one's.
                if let Some(st) = self.stacks.remove(&(*mesh, old.layer)) {
                    let moved = Stack {
                        under: st.under.iter().map(|e| e.on(*mesh, c.layer)).collect(),
                        over: st.over.iter().map(|e| e.on(*mesh, c.layer)).collect(),
                        ..st
                    };
                    self.stacks.insert((*mesh, c.layer), moved);
                }
            }
            let key = (*mesh, c.layer);
            // A picture that was waiting for its load, rather than one the
            // camera's motion chose among the resident ones: it landed this
            // step, or the need did not move and only what is worn did.
            let landed = (places.landed)(c.resource) || old.need == c.need;
            let off = Entry {
                drape: Underlay {
                    mesh: *mesh,
                    layer: c.layer,
                    resource: old.resource,
                    level: old.level,
                    uv: old.uv,
                    sea: old.sea,
                    since: Micros::ZERO,
                    over: false,
                    landed: false,
                    ratio: 0.0,
                },
                since: Micros::ZERO,
                landed: false,
            };
            // Whether the rule asks a fade for this change (law 13), and
            // whether the mesh is out of the quiet after its last (law 14).
            let admitted = at.start.admits(
                at.rested,
                landed,
                old.layer == c.layer,
                (old.level, c.level),
            ) && !self.quiet(key, at);
            let st = self.stacks.get_mut(&key);
            let fading = st.as_ref().is_some_and(|st| !st.under.is_empty());
            if !fading && (pressed || !drawable(old.resource)) {
                out.refused += 1;
                if let Some(st) = st {
                    st.top = c.resource;
                    st.level = c.level;
                    st.since = now;
                    st.landed = landed;
                }
                continue;
            }
            // A picture on a stack already fading (law 14): on top of it,
            // a fade of its own, only where the rule piles fades and admits
            // this one; otherwise it ends the fade there, or takes the
            // place of the picture the fade was bringing in — the same
            // ramp, from the same picture.
            if let Some(st) = st {
                let pile = at.start.during == FadeDuring::Stack && admitted;
                if !pile {
                    out.joined += 1;
                    st.top = c.resource;
                    st.level = c.level;
                    if at.start.during == FadeDuring::Cut {
                        st.under.clear();
                        st.over.clear();
                        st.since = now;
                        st.landed = landed;
                    }
                    continue;
                }
            } else if !admitted {
                out.spared += 1;
                continue;
            }
            if !fading {
                out.started += 1;
                out.landed += u32::from(landed);
            }
            // The ramp starts with the others of its arrival (law 15).
            let start = self.start(at);
            let st = self
                .stacks
                .entry(key)
                .or_insert_with(|| Stack::bare(c, start, landed));
            // A drape over a fade: on top of the stack as it is.
            st.under.push(Entry {
                since: st.since,
                landed: st.landed,
                ..off
            });
            st.top = c.resource;
            st.level = c.level;
            st.since = start;
            st.landed = landed;
            if st.under.len() > MAX_FADING {
                st.under.remove(0);
            }
        }
        changed.clear();
        self.changed = changed;
        // A zoom: each taker wears the pictures of the meshes whose ground
        // it took, over its own drape (law 11).
        if !pressed && !pairs.is_empty() {
            (out.inherited, out.spared) = self.hand_over(
                (at, out.spared),
                &pairs,
                &vanished,
                &worn,
                &drawable,
                (&places.rect, &places.landed),
            );
        }
        vanished.clear();
        touched.clear();
        self.vanished = vanished;
        self.touched = touched;
        // A stack whose mesh is no longer drawn, or no longer wears its
        // top for the layer, is no fade: dropped first, so the pressure
        // counts only the fades it cuts short.
        self.stacks.retain(|(mesh, layer), st| {
            worn(*mesh).is_some_and(|mut d| d.any(|c| c.layer == *layer && c.resource == st.top))
        });
        // The expiry, the pressure and what has left the GPU.
        let quiet = at.start.quiet > Micros::ZERO;
        let ended = &mut self.ended;
        ended.retain(|_, t| quiet && now < t.plus(at.start.quiet));
        self.stacks.retain(|(mesh, layer), st| {
            if st.is_empty() {
                // Cut short by a newer picture (law 14).
                if quiet {
                    ended.insert((*mesh, *layer), now);
                }
                return false;
            }
            if pressed {
                out.yielded += 1;
                return false;
            }
            st.ratio = (places.ratio)(*mesh);
            st.expire(at);
            st.under.retain(|e| drawable(e.drape.resource));
            st.over.retain(|e| drawable(e.drape.resource));
            // A sea under a fade stays worn while it is drawable.
            for e in &mut st.under {
                e.drape.sea &= e.drape.worn_sea().is_some_and(&drawable);
            }
            if st.is_empty() && quiet {
                ended.insert((*mesh, *layer), now);
            }
            !st.is_empty()
        });
        self.ramping = self.stacks.values().filter(|st| st.ramping(at)).count();
        self.held.clear();
        let old = std::mem::take(&mut self.firm);
        for st in self.stacks.values() {
            let firm = st.ramping(at);
            for e in st.under.iter().chain(&st.over) {
                *self.held.entry(e.drape.resource).or_insert(0) += 1;
                if let Some(sea) = e.drape.worn_sea() {
                    *self.held.entry(sea).or_insert(0) += 1;
                }
                if firm {
                    self.firm.insert(e.drape.resource, ());
                }
            }
        }
        self.note_firm(&old);
        out
    }

    /// Puts over each taker's drape, for each layer it wears, the picture
    /// the mesh it replaced wore for that layer's family, mapped onto the
    /// taker: that mesh's top, then the drapes under it, top-most first,
    /// then the pictures it was fading out itself. Where the start rule
    /// asks no fade from the replaced mesh's picture to the taker's (law
    /// 13), nothing is handed: the taker's picture shows at once. Where it
    /// keeps a mesh to one fade (law 14), only the replaced mesh's top is
    /// handed, and nothing to a taker already in a fade. Returns the takers
    /// that wear one, and `spared` with the swaps the rule asked no fade
    /// for.
    fn hand_over<'a, W, I>(
        &mut self,
        (at, mut spared): (Clock, u32),
        pairs: &[(ResourceId, ResourceId)],
        vanished: &[(ResourceId, DrapeChoice)],
        worn: &W,
        drawable: &impl Fn(ResourceId) -> bool,
        (rect, landed): (
            &impl Fn(TileId) -> Option<GeoRect>,
            &impl Fn(ResourceId) -> bool,
        ),
    ) -> (u32, u32)
    where
        W: Fn(ResourceId) -> Option<I>,
        I: Iterator<Item = &'a DrapeChoice>,
    {
        let now = at.now;
        let once = at.start.during != FadeDuring::Stack;
        let mut takers = 0;
        let mut last = None;
        // The replaced meshes one of whose takers landed this step: the
        // swap waited on that load, for every mesh that takes the ground
        // with it — children enter together when the last one lands, and
        // the others were resident a step or more before.
        let taker_landed =
            |n: ResourceId| landed(n) || worn(n).is_some_and(|mut d| d.any(|c| landed(c.resource)));
        let mut waited: Vec<ResourceId> = pairs
            .iter()
            .filter(|&&(n, _)| taker_landed(n))
            .map(|&(_, o)| o)
            .collect();
        waited.sort_unstable();
        waited.dedup();
        // The stacks handed a picture at this step: a fade of this step,
        // whatever time it starts at (law 15).
        let mut fresh: SmallVec<[(ResourceId, LayerId); 8]> = SmallVec::new();
        for &(n, o) in pairs {
            let (Some(rn), Some(ro)) = (rect(n.tile()), rect(o.tile())) else {
                continue;
            };
            let Some(rel) = UvTransform::relative(rn, ro) else {
                continue;
            };
            let Some(choices) = worn(n) else {
                continue;
            };
            // A swap waiting on a load — the mesh of one of the takers of
            // this ground, or a drape it wears, landed this step — or one
            // the camera's motion made among resident meshes (law S3).
            let swap_landed = waited.binary_search(&o).is_ok();
            let from = vanished.partition_point(|(m, _)| *m < o);
            let wore = vanished[from..].iter().take_while(|(m, _)| *m == o);
            let mut any = false;
            for c in choices {
                let Some((_, v)) = wore.clone().find(|(_, v)| v.layer.base() == c.layer.base())
                else {
                    continue;
                };
                // The swap is a change from the replaced mesh's picture
                // to the taker's: the rule reads it as one (law 13).
                let key = (n, c.layer);
                let admitted = at.start.admits(
                    at.rested,
                    swap_landed,
                    v.layer == c.layer,
                    (v.level, c.level),
                ) && !self.quiet(key, at);
                // Its top, unless it is the taker's own picture already.
                let own = v.resource == c.resource && same_uv(rel.then(v.uv), c.uv);
                if !admitted {
                    spared += u32::from(!own && drawable(v.resource));
                    continue;
                }
                // One fade per mesh (law 14): a taker in a fade of before
                // this step takes no other.
                let busy = self.stacks.get(&key).is_some_and(|st| {
                    !st.under.is_empty() || (!st.over.is_empty() && !fresh.contains(&key))
                });
                if once && busy {
                    continue;
                }
                // The picture fades out with the others of its arrival
                // (law 15).
                let start = if !own && drawable(v.resource) {
                    self.start(at)
                } else {
                    now
                };
                let mut add: SmallVec<[Entry; 4]> = SmallVec::new();
                let mut put = |resource: ResourceId,
                               level: u32,
                               uv: UvTransform,
                               since: Micros,
                               was_landed: bool| {
                    let uv = rel.then(uv);
                    let same = add
                        .iter()
                        .any(|e| e.drape.resource == resource && e.since == since);
                    if !same && drawable(resource) {
                        add.push(Entry {
                            drape: Underlay {
                                mesh: n,
                                layer: c.layer,
                                resource,
                                level,
                                uv,
                                sea: false,
                                since,
                                over: true,
                                landed: was_landed,
                                ratio: 0.0,
                            },
                            since,
                            landed: was_landed,
                        });
                    }
                };
                if !own {
                    put(v.resource, v.level, v.uv, start, swap_landed);
                }
                if let Some(st) = self.stacks.get(&(o, v.layer)).filter(|_| !once) {
                    for i in (0..st.under.len()).rev() {
                        let e = &st.under[i].drape;
                        put(
                            e.resource,
                            e.level,
                            e.uv,
                            st.covered_since(i),
                            st.covered_landed(i),
                        );
                    }
                    for e in &st.over {
                        put(
                            e.drape.resource,
                            e.drape.level,
                            e.drape.uv,
                            e.since,
                            e.landed,
                        );
                    }
                }
                if add.is_empty() {
                    continue;
                }
                any = true;
                if !fresh.contains(&key) {
                    fresh.push(key);
                }
                let st = self
                    .stacks
                    .entry((n, c.layer))
                    .or_insert_with(|| Stack::bare(*c, now, swap_landed));
                for e in add.into_iter().rev() {
                    let dup = st
                        .over
                        .iter()
                        .any(|x| x.drape.resource == e.drape.resource && x.since == e.since);
                    if !dup {
                        st.over.insert(0, e);
                    }
                }
                st.over.truncate(MAX_OVER);
            }
            if any && last != Some(n) {
                takers += 1;
                last = Some(n);
            }
        }
        (takers, spared)
    }

    /// Writes the stacks into `draw` ([`DrawSet::under`]: by mesh, then
    /// layer, as the stacks are kept; under bottom first, then over newest
    /// first, as each is), the fade's duration and its driver. Every
    /// stack's mesh is drawn: [`Self::step`] drops the others.
    pub fn dress(&self, draw: &mut DrawSet, now: Micros, fade: Micros, driver: FadeDriver) {
        draw.fade = fade;
        draw.fade_driver = driver;
        draw.under.clear();
        for st in self.stacks.values() {
            draw.under.extend(st.underlays());
        }
        // The step's time, only while a fade waits for its start (law 15).
        let waits = draw.under.iter().any(|u| u.since > now);
        draw.fade_now = if waits { now } else { Micros::ZERO };
    }
}

impl Entry {
    /// The same drape, on `mesh`'s stack for `layer`.
    fn on(&self, mesh: ResourceId, layer: LayerId) -> Entry {
        Entry {
            drape: Underlay {
                mesh,
                layer,
                ..self.drape
            },
            since: self.since,
            landed: self.landed,
        }
    }
}

/// The deepest a walk up the parents goes looking for a swap's other side.
const SWAP_DEPTH: usize = 64;

/// The meshes that left the draw set this step paired with the drawn mesh
/// that took their ground: `(taker, gone)`, the taker an ancestor of the
/// gone mesh (a zoom-out: the parent drawn in place of its children) or a
/// descendant of it (a zoom-in: the children in place of their parent),
/// the nearest found up the parent links. Only meshes that wore a drape,
/// and takers that wear one. Sorted by taker; for one taker, the meshes
/// gone below it, then the one gone above it: [`Fades::hand_over`] puts
/// each pair's pictures under the ones before, and a coarser mesh that
/// stood in above the taker was behind the finer ones held in its place,
/// so its picture is painted first, theirs over it.
///
/// A zoom-in's taker is a mesh that `entered` the draw set this step, and
/// the mesh gone is the nearest ancestor of it that was drawn. A mesh
/// drawn the step before showed its own picture on its ground, in front
/// of any coarser mesh standing in behind it (`Role::Fallback`): when that
/// stand-in leaves, it took nothing from it, though its item changed the
/// same step — the level it asks moves with the camera. And a mesh that
/// enters under an ancestor still drawn had that ancestor's picture on
/// its ground, not the one of a coarser mesh gone above it. Either would
/// put a coarser picture, opaque on the first frame, over ground that
/// showed a finer one.
fn swaps<'a, W, I>(
    vanished: &mut [(ResourceId, DrapeChoice)],
    (touched, entered): (&mut Vec<ResourceId>, &mut Vec<ResourceId>),
    worn: &W,
    parent: &impl Fn(TileId) -> Option<TileId>,
) -> Vec<(ResourceId, ResourceId)>
where
    W: Fn(ResourceId) -> Option<I>,
    I: Iterator<Item = &'a DrapeChoice>,
{
    vanished.sort_by_key(|(m, was)| (*m, was.layer));
    touched.sort_unstable();
    touched.dedup();
    touched.retain(|m| worn(*m).is_some_and(|mut d| d.next().is_some()));
    entered.sort_unstable();
    entered.dedup();
    entered.retain(|m| touched.binary_search(m).is_ok());
    let gone = |m: ResourceId| vanished.binary_search_by_key(&m, |(g, _)| *g).is_ok();
    let taker = |m: ResourceId| touched.binary_search(&m).is_ok();
    let up = |t: TileId| {
        std::iter::successors(parent(t), |p| parent(*p))
            .take(SWAP_DEPTH)
            .map(ResourceId::Mesh)
    };
    // (taker, whether a zoom-in, gone).
    let mut pairs = Vec::new();
    // A zoom-in: a taker below a mesh gone.
    for &n in entered.iter() {
        let above = up(n.tile()).find(|a| gone(*a) || worn(*a).is_some());
        if let Some(o) = above.filter(|a| gone(*a)) {
            pairs.push((n, true, o));
        }
    }
    // A zoom-out: a mesh gone below a taker.
    let mut last = None;
    for &(o, _) in vanished.iter() {
        if last == Some(o) {
            continue;
        }
        last = Some(o);
        if let Some(n) = up(o.tile()).find(|a| taker(*a)) {
            pairs.push((n, false, o));
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs.into_iter().map(|(n, _, o)| (n, o)).collect()
}

/// A count, saturated.
fn sat(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Whether two uv transforms are the same, bit for bit.
pub(crate) fn same_uv(a: UvTransform, b: UvTransform) -> bool {
    a.scale.map(f64::to_bits) == b.scale.map(f64::to_bits)
        && a.offset.map(f64::to_bits) == b.offset.map(f64::to_bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decisions::DrapeChoice;
    use crate::types::TileId;

    const HOLD: Micros = Micros(350_000);
    const L: LayerId = LayerId(0);

    /// The step's clock of the tests of the stacks themselves (laws 1–12):
    /// the default driver. They give no footprint and call every change a
    /// landing, so the hold alone ends a fade under either driver.
    fn at(now: u64) -> Clock {
        Clock {
            now: Micros(now),
            hold: HOLD,
            driver: FadeDriver::Time,
            start: FadeStart::EVERY_CHANGE,
            rested: None,
        }
    }

    fn mesh() -> ResourceId {
        ResourceId::Mesh(TileId(1))
    }

    fn dr(level: u32) -> ResourceId {
        ResourceId::Drape {
            tile: TileId(1),
            layer: L,
            level,
        }
    }

    fn choice(level: u32) -> DrapeChoice {
        DrapeChoice {
            resource: dr(level),
            layer: L,
            level,
            need: level,
            capped: 0,
            uv: UvTransform::IDENTITY,
            sea: false,
        }
    }

    /// One step of a mesh that wore `was` and wears `now_worn`.
    fn step(f: &mut Fades, now: u64, was: Option<u32>, wears: u32, pressed: bool) -> FadeStep {
        if let Some(w) = was {
            f.note(mesh(), choice(w));
        }
        let worn = [choice(wears)];
        f.step(
            at(now),
            pressed,
            |m| (m == mesh()).then(|| worn.iter()),
            |_| true,
            places(),
        )
    }

    /// No tile's place known: no swap is ever found.
    fn places() -> Quad {
        Places {
            parent: |_| None,
            rect: |_| None,
            ratio: |_| 0.0,
            landed: |_| true,
        }
    }

    /// A quadtree over the unit square, `y` southward: `(level, x, y)`.
    fn tile(l: u32, x: u64, y: u64) -> TileId {
        TileId::from_terrain(l, x, y)
    }

    fn quad_parent(t: TileId) -> Option<TileId> {
        let (l, x, y) = t.terrain_coord();
        (l > 0).then(|| tile(l - 1, x / 2, y / 2))
    }

    fn quad_rect(t: TileId) -> Option<GeoRect> {
        let (l, x, y) = t.terrain_coord();
        let size = 1.0 / f64::from(1u32 << l);
        Some(GeoRect {
            west: x as f64 * size,
            east: (x + 1) as f64 * size,
            north: 1.0 - y as f64 * size,
            south: 1.0 - (y + 1) as f64 * size,
        })
    }

    /// The places of a test: every footprint unknown (no scene weight) and
    /// every change a landing, so a stack is held by the landing's ramp —
    /// the cover of laws 4 and S3 — alone.
    type Quad = Places<
        fn(TileId) -> Option<TileId>,
        fn(TileId) -> Option<GeoRect>,
        fn(ResourceId) -> f64,
        fn(ResourceId) -> bool,
    >;

    fn no_ratio(_: ResourceId) -> f64 {
        0.0
    }

    fn all_landed(_: ResourceId) -> bool {
        true
    }

    fn quad() -> Quad {
        Places {
            parent: quad_parent,
            rect: quad_rect,
            ratio: no_ratio,
            landed: all_landed,
        }
    }

    /// `t`'s own drape at `level`, worn as is.
    fn own(t: TileId, level: u32) -> DrapeChoice {
        DrapeChoice {
            resource: ResourceId::drape(t, L, level),
            layer: L,
            level,
            need: level,
            capped: 0,
            uv: UvTransform::IDENTITY,
            sea: false,
        }
    }

    /// One step where `gone` left the draw set and `drawn` is drawn, each
    /// mesh `drawn` names entered this step.
    fn swap_step(
        f: &mut Fades,
        now: u64,
        gone: &[(TileId, DrapeChoice)],
        drawn: &[(TileId, DrapeChoice)],
        pressed: bool,
    ) -> FadeStep {
        for (t, c) in gone {
            f.vanish(ResourceId::Mesh(*t), *c);
        }
        for (t, _) in drawn {
            f.enter(ResourceId::Mesh(*t));
        }
        let worn: Vec<(ResourceId, [DrapeChoice; 1])> = drawn
            .iter()
            .map(|(t, c)| (ResourceId::Mesh(*t), [*c]))
            .collect();
        f.step(
            at(now),
            pressed,
            |m| worn.iter().find(|(w, _)| *w == m).map(|(_, c)| c.iter()),
            |_| true,
            quad(),
        )
    }

    fn beside(f: &Fades, t: TileId) -> Vec<Underlay> {
        let mut d = DrawSet::default();
        f.dress(&mut d, Micros::ZERO, Micros(250_000), FadeDriver::Time);
        d.under(ResourceId::Mesh(t), L).copied().collect()
    }

    #[test]
    fn on_a_zoom_in_each_child_wears_its_parents_picture_over_its_own() {
        let p = tile(3, 2, 1);
        let kids = [tile(4, 4, 2), tile(4, 5, 2), tile(4, 4, 3), tile(4, 5, 3)];
        let mut f = Fades::default();
        let drawn: Vec<_> = kids.iter().map(|k| (*k, own(*k, 5))).collect();
        let done = swap_step(&mut f, 1_000, &[(p, own(p, 4))], &drawn, false);
        assert_eq!((done.swapped, done.inherited), (1, 4));
        for (i, k) in kids.iter().enumerate() {
            let b = beside(&f, *k);
            assert_eq!(b.len(), 1, "{k:?}");
            let u = b[0];
            assert!(u.over, "the parent's picture fades out over the child's");
            assert_eq!(u.resource, ResourceId::drape(p, L, 4));
            assert_eq!(u.since, Micros(1_000));
            // The child's quarter of the parent's drape.
            let (dx, dy) = ((i % 2) as f64, (i / 2) as f64);
            assert_eq!(u.uv.scale, [0.5, 0.5]);
            assert_eq!(u.uv.offset, [0.5 * dx, 0.5 * dy]);
        }
        assert!(f.holds(ResourceId::drape(p, L, 4)));
        // Released at the hold, as every fade.
        swap_step(&mut f, 1_000 + HOLD.0, &[], &drawn, false);
        assert!(kids.iter().all(|k| beside(&f, *k).is_empty()));
        assert!(!f.holds(ResourceId::drape(p, L, 4)));
    }

    #[test]
    fn on_a_zoom_out_the_parent_wears_its_childrens_pictures_over_its_own() {
        let p = tile(3, 2, 1);
        let kids = [tile(4, 4, 2), tile(4, 5, 2), tile(4, 4, 3)];
        let mut f = Fades::default();
        // Three of the four children drawn: the fourth quarter shows the
        // parent's own drape, under everything.
        let gone: Vec<_> = kids.iter().map(|k| (*k, own(*k, 5))).collect();
        let done = swap_step(&mut f, 1_000, &gone, &[(p, own(p, 4))], false);
        assert_eq!((done.swapped, done.inherited), (3, 1));
        let b = beside(&f, p);
        assert_eq!(b.len(), 3);
        for u in &b {
            assert!(u.over);
            let (_, x, y) = u.resource.tile().terrain_coord();
            let (dx, dy) = ((x - 4) as f64, (y - 2) as f64);
            // The parent's square onto the child's: twice as large, shifted.
            assert_eq!(u.uv.scale, [2.0, 2.0]);
            assert_eq!(u.uv.offset, [-dx, -dy]);
        }
    }

    #[test]
    fn a_picture_handed_over_twice_keeps_its_start() {
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let g = tile(5, 8, 4);
        let mut f = Fades::default();
        swap_step(&mut f, 1_000, &[(p, own(p, 4))], &[(k, own(k, 5))], false);
        let done = swap_step(&mut f, 2_000, &[(k, own(k, 5))], &[(g, own(g, 6))], false);
        assert_eq!(done.inherited, 1);
        let b = beside(&f, g);
        let got: Vec<_> = b.iter().map(|u| (u.resource, u.since, u.over)).collect();
        assert_eq!(
            got,
            [
                (ResourceId::drape(k, L, 5), Micros(2_000), true),
                (ResourceId::drape(p, L, 4), Micros(1_000), true),
            ],
            "the child's picture, newest first, then its parent's, still fading from its own swap"
        );
        // The grandchild's quarter of the grandparent's drape.
        assert_eq!(b[1].uv.scale, [0.25, 0.25]);
    }

    #[test]
    fn a_swap_under_pressure_hands_nothing_over() {
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let mut f = Fades::default();
        let done = swap_step(&mut f, 1_000, &[(p, own(p, 4))], &[(k, own(k, 5))], true);
        assert_eq!((done.swapped, done.inherited), (1, 0));
        assert!(beside(&f, k).is_empty());
    }

    #[test]
    fn a_child_wearing_its_parents_drape_already_has_nothing_to_fade() {
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let mut f = Fades::default();
        let mut worn = own(p, 4);
        worn.uv = UvTransform {
            scale: [0.5, 0.5],
            offset: [0.0, 0.0],
        };
        let done = swap_step(&mut f, 1_000, &[(p, own(p, 4))], &[(k, worn)], false);
        assert_eq!((done.swapped, done.inherited), (1, 0));
        assert!(beside(&f, k).is_empty());
    }

    #[test]
    fn a_switch_to_the_substitute_fades() {
        let sub = LayerId(LayerId::SUBSTITUTE);
        let mut f = Fades::default();
        f.note(mesh(), choice(3));
        let worn = [DrapeChoice {
            resource: ResourceId::Drape {
                tile: TileId(1),
                layer: sub,
                level: 3,
            },
            layer: sub,
            ..choice(3)
        }];
        let done = f.step(
            at(0),
            false,
            |m| (m == mesh()).then(|| worn.iter()),
            |_| true,
            places(),
        );
        assert_eq!((done.changed, done.switched, done.started), (1, 1, 1));
        let mut d = DrawSet::default();
        f.dress(&mut d, Micros::ZERO, Micros(250_000), FadeDriver::Time);
        let under: Vec<_> = d.under(mesh(), sub).map(|u| u.resource).collect();
        assert_eq!(under, [dr(3)], "the layer's drape under its substitute's");
    }

    fn under(f: &Fades) -> Vec<ResourceId> {
        let mut d = DrawSet {
            items: vec![crate::DrawItem::new(mesh(), crate::Role::Exact)],
            ..Default::default()
        };
        f.dress(&mut d, Micros::ZERO, Micros(250_000), FadeDriver::Time);
        d.under(mesh(), L).map(|u| u.resource).collect()
    }

    #[test]
    fn a_changed_drape_keeps_the_old_one_under_it_for_the_hold() {
        let mut f = Fades::default();
        assert_eq!(step(&mut f, 0, Some(3), 4, false).started, 1);
        assert_eq!(under(&f), [dr(3)]);
        assert!(f.holds(dr(3)));
        step(&mut f, HOLD.0 - 1, None, 4, false);
        assert_eq!(under(&f), [dr(3)], "still fading a microsecond before");
        step(&mut f, HOLD.0, None, 4, false);
        assert!(under(&f).is_empty(), "released at the hold");
        assert!(!f.holds(dr(3)));
    }

    #[test]
    fn a_third_drape_goes_on_top_of_the_stack_as_it_is() {
        let mut f = Fades::default();
        step(&mut f, 0, Some(3), 4, false);
        step(&mut f, 100_000, Some(4), 5, false);
        assert_eq!(under(&f), [dr(3), dr(4)]);
        // 4 has been on top for the hold: 3 under it goes, 4 stays under 5.
        step(&mut f, HOLD.0, None, 5, false);
        assert_eq!(under(&f), [dr(4)]);
        step(&mut f, 100_000 + HOLD.0, None, 5, false);
        assert!(under(&f).is_empty());
    }

    #[test]
    fn a_fourth_drape_drops_the_bottom() {
        let mut f = Fades::default();
        step(&mut f, 0, Some(3), 4, false);
        step(&mut f, 10, Some(4), 5, false);
        step(&mut f, 20, Some(5), 6, false);
        assert_eq!(under(&f), [dr(4), dr(5)]);
    }

    #[test]
    fn pressure_collapses_every_stack_and_starts_none() {
        let mut f = Fades::default();
        step(&mut f, 0, Some(3), 4, false);
        assert_eq!(step(&mut f, 10, None, 4, true).yielded, 1);
        assert!(under(&f).is_empty());
        assert_eq!(step(&mut f, 20, Some(4), 5, true).started, 0);
        assert!(under(&f).is_empty());
    }

    #[test]
    fn a_drape_gone_from_the_gpu_leaves_the_stack() {
        let mut f = Fades::default();
        step(&mut f, 0, Some(3), 4, false);
        let worn = [choice(4)];
        f.step(
            at(10),
            false,
            |m| (m == mesh()).then(|| worn.iter()),
            |r| r != dr(3),
            places(),
        );
        assert!(under(&f).is_empty());
    }

    #[test]
    fn a_mesh_no_longer_drawn_takes_its_stack() {
        let mut f = Fades::default();
        step(&mut f, 0, Some(3), 4, false);
        // Not drawn: no drape of it is replaced, so nothing is noted.
        f.step(
            at(10),
            false,
            |_| None::<std::slice::Iter<'_, DrapeChoice>>,
            |_| true,
            places(),
        );
        assert_eq!(f.fading(), 0);
    }

    #[test]
    fn the_same_drape_again_is_no_fade() {
        let mut f = Fades::default();
        assert_eq!(step(&mut f, 0, Some(4), 4, false).started, 0);
        assert_eq!(f.fading(), 0);
    }

    /// One step of the scene's laws (S1–S3), [`FadeDriver::Scene`]: a mesh
    /// that wore `was` and wears `wears`, its footprint at `λ = lambda`,
    /// the new drape a landing or the camera's change.
    fn scene_step(
        f: &mut Fades,
        now: u64,
        was: Option<u32>,
        wears: u32,
        lambda: f64,
        landed: bool,
    ) {
        driven_step(f, FadeDriver::Scene, now, (was, wears), lambda, landed);
    }

    /// [`scene_step`] under [`FadeDriver::Time`]: the same camera, the
    /// clock's laws.
    fn time_step(f: &mut Fades, now: u64, was: Option<u32>, wears: u32, lambda: f64, landed: bool) {
        driven_step(f, FadeDriver::Time, now, (was, wears), lambda, landed);
    }

    fn driven_step(
        f: &mut Fades,
        driver: FadeDriver,
        now: u64,
        (was, wears): (Option<u32>, u32),
        lambda: f64,
        landed: bool,
    ) {
        if let Some(w) = was {
            f.note(mesh(), choice(w));
        }
        let worn = [choice(wears)];
        let ratio = 2f64.powf(lambda);
        f.step(
            Clock {
                now: Micros(now),
                hold: HOLD,
                driver,
                start: FadeStart::EVERY_CHANGE,
                rested: None,
            },
            false,
            |m| (m == mesh()).then(|| worn.iter()),
            |_| true,
            Places {
                parent: |_| None,
                rect: |_| None,
                ratio: |_| ratio,
                landed: |_| landed,
            },
        );
    }

    #[test]
    fn by_the_clock_a_camera_stopped_mid_band_ends_on_the_chosen_picture() {
        // The same camera as the scene's test below: level 4 asked at
        // λ = 3.5, the camera stopped at λ = 4, both pictures resident.
        let mut f = Fades::default();
        time_step(&mut f, 0, Some(3), 4, 4.0, false);
        assert!(f.holds(dr(3)) && f.holds_firm(dr(3)));
        assert_eq!(f.ramping(), 1, "a fade by the clock is work left");
        time_step(&mut f, HOLD.0 - 1, None, 4, 4.0, false);
        assert!(f.holds(dr(3)), "still fading a microsecond before");
        time_step(&mut f, HOLD.0, None, 4, 4.0, false);
        assert!(!f.holds(dr(3)), "released at the hold, the camera still");
        assert_eq!((f.fading(), f.ramping()), (0, 0));
    }

    #[test]
    fn by_the_clock_the_camera_neither_holds_a_fade_nor_ends_it() {
        // Where the scene's weight is 0 (the camera went back): released
        // at the hold all the same.
        let mut f = Fades::default();
        time_step(&mut f, 0, Some(3), 4, 3.6, false);
        time_step(&mut f, HOLD.0, None, 4, 3.0, false);
        assert!(!f.holds(dr(3)));
        // Where it is 1 at the very next step: held for the ramp.
        let mut f = Fades::default();
        time_step(&mut f, 0, Some(3), 4, 3.6, false);
        time_step(&mut f, 1, None, 4, 4.6, false);
        assert!(f.holds(dr(3)), "the ramp has not run: the weight is not 1");
        // A coarser picture, and a landing: the same hold.
        for landed in [false, true] {
            let mut f = Fades::default();
            time_step(&mut f, 0, Some(5), 4, 3.4, landed);
            time_step(&mut f, HOLD.0 - 1, None, 4, 3.4, landed);
            assert!(f.holds(dr(5)));
            time_step(&mut f, HOLD.0, None, 4, 3.4, landed);
            assert!(!f.holds(dr(5)));
        }
    }

    #[test]
    fn the_draw_set_says_which_driver_weighs_its_fades() {
        let f = Fades::default();
        let mut d = DrawSet::default();
        assert_eq!(d.fade_driver, FadeDriver::Time);
        f.dress(&mut d, Micros::ZERO, Micros(250_000), FadeDriver::Scene);
        assert_eq!(d.fade_driver, FadeDriver::Scene);
    }

    #[test]
    fn a_camera_change_is_held_for_as_long_as_the_camera_stays_mid_band() {
        let mut f = Fades::default();
        // Level 4 asked at λ = 3.5; the camera stops at λ = 4: half way.
        scene_step(&mut f, 0, Some(3), 4, 4.0, false);
        assert!(f.holds(dr(3)));
        assert!(!f.holds_firm(dr(3)), "the scene's blend gives way to work");
        assert_eq!(f.ramping(), 0);
        for k in 1..=100 {
            scene_step(&mut f, k * 100_000, None, 4, 4.0, false);
            assert!(f.holds(dr(3)), "let go at {} ms, the camera still", k * 100);
        }
        // Back to where it was asked: still both.
        scene_step(&mut f, 10_100_000, None, 4, 3.5, false);
        scene_step(&mut f, 10_200_000, None, 4, 3.0, false);
        assert!(
            f.holds(dr(3)),
            "the camera went back: the old picture is all there is"
        );
        // On to the band's end: let go.
        scene_step(&mut f, 10_300_000, None, 4, 4.51, false);
        assert!(!f.holds(dr(3)));
        assert_eq!(f.fading(), 0);
    }

    #[test]
    fn a_camera_change_to_a_coarser_drape_is_the_scenes_too() {
        let mut f = Fades::default();
        // Level 4 asked going out at λ = 3.5; done at λ = 2.5.
        scene_step(&mut f, 0, Some(5), 4, 3.4, false);
        scene_step(&mut f, 5_000_000, None, 4, 2.6, false);
        assert!(f.holds(dr(5)));
        scene_step(&mut f, 5_100_000, None, 4, 2.4, false);
        assert!(!f.holds(dr(5)));
    }

    #[test]
    fn a_change_by_the_camera_needs_no_time() {
        let mut f = Fades::default();
        scene_step(&mut f, 0, Some(3), 4, 3.6, false);
        assert!(f.holds(dr(3)));
        // Past the band at the very next step: the scene says 1.
        scene_step(&mut f, 1, None, 4, 4.6, false);
        assert!(!f.holds(dr(3)));
    }

    #[test]
    fn a_landing_is_held_for_its_ramp_then_for_the_scene() {
        let mut f = Fades::default();
        // Past the band: the ramp alone holds it.
        scene_step(&mut f, 0, Some(3), 4, 4.8, true);
        scene_step(&mut f, HOLD.0 - 1, None, 4, 4.8, true);
        assert!(f.holds(dr(3)));
        scene_step(&mut f, HOLD.0, None, 4, 4.8, true);
        assert!(!f.holds(dr(3)));
        // Mid-band: the ramp, then the scene.
        let mut f = Fades::default();
        scene_step(&mut f, 0, Some(3), 4, 4.0, true);
        scene_step(&mut f, 10 * HOLD.0, None, 4, 4.0, true);
        assert!(f.holds(dr(3)));
        scene_step(&mut f, 11 * HOLD.0, None, 4, 4.51, true);
        assert!(!f.holds(dr(3)));
    }

    #[test]
    fn a_stand_in_replaced_by_a_landing_is_past_its_band() {
        // A stand-in three levels coarser: no band of the camera's joins it
        // to the new picture; the ramp alone brings the new one in.
        let mut f = Fades::default();
        scene_step(&mut f, 0, Some(1), 4, 3.8, true);
        scene_step(&mut f, HOLD.0, None, 4, 3.8, true);
        assert!(!f.holds(dr(1)));
    }

    #[test]
    fn the_scenes_band_ends_where_the_next_switch_falls() {
        use crate::imagery::scene_complete;
        let r = |l: f64| 2f64.powf(l);
        // Finer, by the camera: from n − ½ to n + ½.
        assert!(!scene_complete(r(4.49), 4, 3, false));
        assert!(scene_complete(r(4.51), 4, 3, false));
        // Coarser: from n − ½ down to n − 1½.
        assert!(!scene_complete(r(2.51), 4, 5, false));
        assert!(scene_complete(r(2.49), 4, 5, false));
        // A landing over a stand-in: from the stand-in's own band.
        assert!(scene_complete(r(2.51), 4, 1, true));
        assert!(!scene_complete(r(2.49), 4, 1, true));
        // The same level, or no footprint: at once.
        assert!(scene_complete(r(0.0), 4, 4, false));
        assert!(scene_complete(0.0, 4, 3, false));
        assert!(scene_complete(r(-3.0), 0, 2, false));
    }

    // The start rule (laws 13 and 14).

    /// A rule's clock: the camera at rest for `rested`, none on a step
    /// that moved it.
    fn ruled(now: u64, start: FadeStart, rested: Option<u64>) -> Clock {
        Clock {
            start,
            rested: rested.map(Micros),
            ..at(now)
        }
    }

    /// At rest for as long as the default rule asks.
    const REST: Option<u64> = Some(100_000);

    /// One step of a mesh that wore `was` (when it changed) and wears
    /// `wears`, a picture that `landed` late or one the camera chose.
    fn rule_step(f: &mut Fades, at: Clock, was: Option<u32>, wears: u32, landed: bool) -> FadeStep {
        if let Some(w) = was {
            f.note(mesh(), choice(w));
        }
        let worn = [choice(wears)];
        f.step(
            at,
            false,
            |m| (m == mesh()).then(|| worn.iter()),
            |_| true,
            Places {
                landed: if landed { all_landed } else { none_landed },
                ..places()
            },
        )
    }

    fn none_landed(_: ResourceId) -> bool {
        false
    }

    /// [`swap_step`] under a rule's clock.
    fn rule_swap(
        f: &mut Fades,
        at: Clock,
        gone: &[(TileId, DrapeChoice)],
        drawn: &[(TileId, DrapeChoice)],
    ) -> FadeStep {
        for (t, c) in gone {
            f.vanish(ResourceId::Mesh(*t), *c);
        }
        for (t, _) in drawn {
            f.enter(ResourceId::Mesh(*t));
        }
        let worn: Vec<(ResourceId, [DrapeChoice; 1])> = drawn
            .iter()
            .map(|(t, c)| (ResourceId::Mesh(*t), [*c]))
            .collect();
        f.step(
            at,
            false,
            |m| worn.iter().find(|(w, _)| *w == m).map(|(_, c)| c.iter()),
            |_| true,
            quad(),
        )
    }

    #[test]
    fn the_default_rule_is_a_landing_at_rest_once() {
        let d = FadeStart::DEFAULT;
        assert!(d.is_valid() && FadeStart::EVERY_CHANGE.is_valid());
        assert_eq!(d.rest, Some(Micros(100_000)));
        assert!(d.landings_only);
        assert_eq!((d.finer_by, d.during), (1, FadeDuring::Retarget));
        assert_eq!(d.quiet, Micros(1_000_000));
    }

    #[test]
    fn under_a_moving_camera_a_landing_starts_no_fade() {
        let mut f = Fades::default();
        // The camera moved this step: the picture is worn at once.
        let done = rule_step(&mut f, ruled(0, FadeStart::DEFAULT, None), Some(3), 4, true);
        assert_eq!((done.changed, done.started, done.spared), (1, 0, 1));
        assert!(under(&f).is_empty() && !f.holds(dr(3)));
        assert_eq!(f.fading(), 0);
        // At rest, but for less than the rule asks.
        let done = rule_step(
            &mut f,
            ruled(10, FadeStart::DEFAULT, Some(99_999)),
            Some(4),
            5,
            true,
        );
        assert_eq!((done.started, done.spared), (0, 1));
        assert!(under(&f).is_empty());
    }

    #[test]
    fn at_rest_a_sharper_picture_that_lands_fades_in() {
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, FadeStart::DEFAULT, REST), Some(3), 4, true);
        assert_eq!((done.started, done.landed, done.spared), (1, 1, 0));
        assert_eq!(under(&f), [dr(3)]);
        // Released at the hold, as every fade by the clock.
        rule_step(
            &mut f,
            ruled(HOLD.0, FadeStart::DEFAULT, REST),
            None,
            4,
            true,
        );
        assert!(under(&f).is_empty());
    }

    #[test]
    fn a_change_the_moving_camera_made_starts_no_fade() {
        // The level asked moved and the picture for it was resident: not a
        // landing. Read without the rest, to see the class alone.
        let landings = FadeStart {
            rest: None,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, landings, None), Some(3), 4, false);
        assert_eq!((done.started, done.spared), (0, 1));
        assert!(under(&f).is_empty());
        // A picture that lands under the same moving camera fades.
        let done = rule_step(&mut f, ruled(10, landings, None), Some(4), 5, true);
        assert_eq!((done.started, done.spared), (1, 0));
        // And any change on a step the camera did not move: it is not the
        // camera's doing, whatever came onto the GPU when.
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, landings, Some(0)), Some(3), 4, false);
        assert_eq!((done.started, done.spared), (1, 0));
        // Asked for every cause, the camera's change fades too.
        let any = FadeStart {
            landings_only: false,
            ..landings
        };
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, any, None), Some(3), 4, false);
        assert_eq!((done.started, done.spared), (1, 0));
    }

    #[test]
    fn a_picture_a_leap_sharper_fades_whatever_made_the_change() {
        // No rest asked, landings alone, and a leap of two levels: the
        // moving camera's own change of one level is made at once, its
        // change of two fades as a landing would.
        let leap = FadeStart {
            rest: None,
            leap: 2,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, leap, None), Some(3), 4, false);
        assert_eq!((done.started, done.spared), (0, 1));
        assert!(under(&f).is_empty());
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, leap, None), Some(3), 5, false);
        assert_eq!((done.started, done.spared), (1, 0));
        assert_eq!(under(&f), [dr(3)]);
        // A coarser picture is no leap, however far.
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, leap, None), Some(6), 3, false);
        assert_eq!((done.started, done.spared), (0, 1));
        // Where a rest is asked, the leap does not start a fade under a
        // moving camera: the rest comes first.
        let rested = FadeStart {
            leap: 2,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        let done = rule_step(&mut f, ruled(0, rested, None), Some(3), 5, false);
        assert_eq!((done.started, done.spared), (0, 1));
    }

    #[test]
    fn a_picture_no_sharper_starts_no_fade() {
        for (was, wears) in [(4, 3), (4, 4)] {
            let mut f = Fades::default();
            let mut old = choice(was);
            // Another mosaic of the same level, for the equal case.
            old.uv.offset = [0.5, 0.0];
            f.note(mesh(), old);
            let worn = [choice(wears)];
            let done = f.step(
                ruled(0, FadeStart::DEFAULT, REST),
                false,
                |m| (m == mesh()).then(|| worn.iter()),
                |_| true,
                places(),
            );
            assert_eq!((done.changed, done.started, done.spared), (1, 0, 1));
            assert!(under(&f).is_empty(), "{was} to {wears}");
        }
        // Two levels asked: one is not a pop, two are.
        let two = FadeStart {
            finer_by: 2,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        assert_eq!(
            rule_step(&mut f, ruled(0, two, REST), Some(3), 4, true).started,
            0
        );
        let mut f = Fades::default();
        assert_eq!(
            rule_step(&mut f, ruled(0, two, REST), Some(3), 5, true).started,
            1
        );
        // Any direction asked: a coarser picture fades.
        let any = FadeStart {
            finer_by: 0,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        assert_eq!(
            rule_step(&mut f, ruled(0, any, REST), Some(4), 3, true).started,
            1
        );
    }

    #[test]
    fn a_layer_and_its_substitute_are_two_pictures_whatever_their_levels() {
        let sub = LayerId(LayerId::SUBSTITUTE);
        let mut f = Fades::default();
        f.note(mesh(), choice(3));
        let worn = [DrapeChoice {
            resource: ResourceId::Drape {
                tile: TileId(1),
                layer: sub,
                level: 3,
            },
            layer: sub,
            ..choice(3)
        }];
        let step = |f: &mut Fades, rested| {
            f.step(
                ruled(0, FadeStart::DEFAULT, rested),
                false,
                |m| (m == mesh()).then(|| worn.iter()),
                |_| true,
                places(),
            )
        };
        // At rest the substitute of the same level fades in.
        assert_eq!(step(&mut f, REST).started, 1);
        // Under a moving camera it does not.
        let mut f = Fades::default();
        f.note(mesh(), choice(3));
        let done = step(&mut f, None);
        assert_eq!((done.switched, done.started, done.spared), (1, 0, 1));
    }

    #[test]
    fn a_picture_on_a_stack_already_fading_takes_the_fades_place() {
        let start = FadeStart {
            quiet: Micros::ZERO,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        rule_step(&mut f, ruled(0, start, REST), Some(3), 4, true);
        let done = rule_step(&mut f, ruled(100_000, start, REST), Some(4), 5, true);
        assert_eq!((done.started, done.joined, done.spared), (0, 1, 0));
        // One fade: from the picture it started from, to the newest.
        assert_eq!(under(&f), [dr(3)]);
        assert!(!f.holds(dr(4)), "the picture it replaced is let go");
        let mut d = DrawSet::default();
        f.dress(&mut d, Micros::ZERO, Micros(250_000), FadeDriver::Time);
        assert_eq!(d.under[0].since, Micros(0), "the same ramp goes on");
        // Under a moving camera too: the fade running is not piled on.
        let done = rule_step(&mut f, ruled(200_000, start, None), Some(5), 6, true);
        assert_eq!((done.started, done.joined), (0, 1));
        assert_eq!(under(&f), [dr(3)]);
        // And it ends when it would have.
        rule_step(&mut f, ruled(HOLD.0, start, REST), None, 6, true);
        assert!(under(&f).is_empty());
        assert_eq!(f.fading(), 0);
    }

    #[test]
    fn asked_to_cut_a_newer_picture_ends_the_fade() {
        let start = FadeStart {
            during: FadeDuring::Cut,
            quiet: Micros::ZERO,
            ..FadeStart::DEFAULT
        };
        let mut f = Fades::default();
        rule_step(&mut f, ruled(0, start, REST), Some(3), 4, true);
        let done = rule_step(&mut f, ruled(100_000, start, REST), Some(4), 5, true);
        assert_eq!((done.started, done.joined), (0, 1));
        assert!(under(&f).is_empty());
        assert!(!f.holds(dr(3)) && !f.holds(dr(4)));
        assert_eq!(f.fading(), 0);
    }

    #[test]
    fn after_a_fade_the_mesh_is_quiet_for_the_time_asked() {
        let start = FadeStart::DEFAULT;
        let quiet = start.quiet.0;
        let mut f = Fades::default();
        rule_step(&mut f, ruled(0, start, REST), Some(3), 4, true);
        rule_step(&mut f, ruled(HOLD.0, start, REST), None, 4, true);
        assert!(under(&f).is_empty(), "the fade ended at the hold");
        // A microsecond short of the quiet: at once.
        let done = rule_step(
            &mut f,
            ruled(HOLD.0 + quiet - 1, start, REST),
            Some(4),
            5,
            true,
        );
        assert_eq!((done.started, done.spared), (0, 1));
        assert!(under(&f).is_empty());
        // The quiet over: the next landing fades.
        let done = rule_step(&mut f, ruled(HOLD.0 + quiet, start, REST), Some(5), 6, true);
        assert_eq!((done.started, done.spared), (1, 0));
        assert_eq!(under(&f), [dr(5)]);
    }

    #[test]
    fn under_a_moving_camera_a_zoom_hands_no_picture_over() {
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let mut f = Fades::default();
        let done = rule_swap(
            &mut f,
            ruled(1_000, FadeStart::DEFAULT, None),
            &[(p, own(p, 4))],
            &[(k, own(k, 5))],
        );
        assert_eq!((done.swapped, done.inherited, done.spared), (1, 0, 1));
        assert!(
            beside(&f, k).is_empty(),
            "no coarser picture over the child"
        );
        assert!(!f.holds(ResourceId::drape(p, L, 4)));
    }

    #[test]
    fn at_rest_children_that_land_fade_in_over_their_parents_picture() {
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let mut f = Fades::default();
        let done = rule_swap(
            &mut f,
            ruled(1_000, FadeStart::DEFAULT, REST),
            &[(p, own(p, 4))],
            &[(k, own(k, 5))],
        );
        assert_eq!((done.swapped, done.inherited, done.spared), (1, 1, 0));
        let b = beside(&f, k);
        assert_eq!(b.len(), 1);
        assert!(b[0].over && b[0].resource == ResourceId::drape(p, L, 4));
    }

    fn one_child_landed(r: ResourceId) -> bool {
        r == ResourceId::Mesh(tile(4, 4, 2))
    }

    #[test]
    fn children_that_enter_on_the_last_ones_landing_all_fade() {
        // Two children take their parent's ground on the step the last of
        // them lands; the other was resident before. The swap waited on a
        // load for both: both fade, under a rule that fades landings alone.
        let landings = FadeStart {
            rest: None,
            ..FadeStart::DEFAULT
        };
        let p = tile(3, 2, 1);
        let kids = [tile(4, 4, 2), tile(4, 5, 2)];
        let drawn: Vec<_> = kids.iter().map(|k| (*k, own(*k, 5))).collect();
        let mut f = Fades::default();
        f.vanish(ResourceId::Mesh(p), own(p, 4));
        for k in kids {
            f.enter(ResourceId::Mesh(k));
        }
        let worn: Vec<(ResourceId, [DrapeChoice; 1])> = drawn
            .iter()
            .map(|(t, c)| (ResourceId::Mesh(*t), [*c]))
            .collect();
        let done = f.step(
            ruled(1_000, landings, None),
            false,
            |m| worn.iter().find(|(w, _)| *w == m).map(|(_, c)| c.iter()),
            |_| true,
            Places {
                parent: quad_parent,
                rect: quad_rect,
                ratio: no_ratio,
                landed: one_child_landed,
            },
        );
        assert_eq!((done.swapped, done.inherited, done.spared), (1, 2, 0));
        for k in kids {
            assert_eq!(beside(&f, k).len(), 1, "{k:?}");
        }
    }

    #[test]
    fn at_rest_a_parent_no_sharper_than_its_children_takes_nothing() {
        let p = tile(3, 2, 1);
        let kids = [tile(4, 4, 2), tile(4, 5, 2), tile(4, 4, 3), tile(4, 5, 3)];
        let gone: Vec<_> = kids.iter().map(|k| (*k, own(*k, 5))).collect();
        let mut f = Fades::default();
        let done = rule_swap(
            &mut f,
            ruled(1_000, FadeStart::DEFAULT, REST),
            &gone,
            &[(p, own(p, 4))],
        );
        assert_eq!((done.swapped, done.inherited, done.spared), (4, 0, 4));
        assert!(beside(&f, p).is_empty());
    }

    #[test]
    fn a_mesh_in_a_fade_hands_over_its_top_alone() {
        let start = FadeStart {
            quiet: Micros::ZERO,
            ..FadeStart::DEFAULT
        };
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let mut f = Fades::default();
        // The parent fades from 3 to 4.
        f.note(ResourceId::Mesh(p), own(p, 3));
        let worn = [own(p, 4)];
        f.step(
            ruled(0, start, REST),
            false,
            |m| (m == ResourceId::Mesh(p)).then(|| worn.iter()),
            |_| true,
            quad(),
        );
        assert_eq!(beside(&f, p).len(), 1);
        // Its child lands and takes its ground: the picture it wore, not
        // the one still under it.
        let done = rule_swap(
            &mut f,
            ruled(100_000, start, REST),
            &[(p, own(p, 4))],
            &[(k, own(k, 5))],
        );
        assert_eq!(done.inherited, 1);
        let b = beside(&f, k);
        assert_eq!(b.len(), 1, "one fade on the child: {b:?}");
        assert_eq!(b[0].resource, ResourceId::drape(p, L, 4));
        // Where fades pile, the whole stack is handed (law 11).
        let pile = FadeStart {
            during: FadeDuring::Stack,
            ..start
        };
        let mut f = Fades::default();
        f.note(ResourceId::Mesh(p), own(p, 3));
        f.step(
            ruled(0, pile, REST),
            false,
            |m| (m == ResourceId::Mesh(p)).then(|| worn.iter()),
            |_| true,
            quad(),
        );
        rule_swap(
            &mut f,
            ruled(100_000, pile, REST),
            &[(p, own(p, 4))],
            &[(k, own(k, 5))],
        );
        assert_eq!(beside(&f, k).len(), 2);
    }

    #[test]
    fn a_taker_already_in_a_fade_takes_no_other() {
        let start = FadeStart {
            quiet: Micros::ZERO,
            ..FadeStart::DEFAULT
        };
        let g = tile(2, 1, 0);
        let p = tile(3, 2, 1);
        let k = tile(4, 4, 2);
        let mut f = Fades::default();
        // The child took its parent's ground: one fade on it.
        rule_swap(
            &mut f,
            ruled(0, start, REST),
            &[(p, own(p, 4))],
            &[(k, own(k, 5))],
        );
        assert_eq!(beside(&f, k).len(), 1);
        // A coarser stand-in gone above it, the child named again: the
        // fade it is in goes on, alone.
        f.vanish(ResourceId::Mesh(g), own(g, 3));
        f.enter(ResourceId::Mesh(k));
        let worn = [own(k, 5)];
        f.step(
            ruled(100_000, start, REST),
            false,
            |m| (m == ResourceId::Mesh(k)).then(|| worn.iter()),
            |_| true,
            quad(),
        );
        let b = beside(&f, k);
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].resource, ResourceId::drape(p, L, 4));
    }

    #[test]
    fn a_rule_that_never_ends_is_not_a_rule() {
        let never = FadeStart {
            quiet: Micros::NEVER,
            ..FadeStart::DEFAULT
        };
        assert!(!never.is_valid());
        let never = FadeStart {
            rest: Some(Micros::NEVER),
            ..FadeStart::DEFAULT
        };
        assert!(!never.is_valid());
        let deep = FadeStart {
            finer_by: 32,
            ..FadeStart::DEFAULT
        };
        assert!(!deep.is_valid());
        let mut cfg = crate::BudgetConfig::interactive(crate::Bytes::mib(512));
        cfg.imagery_fade_start = never;
        assert_eq!(cfg.validate(), Err(crate::ConfigError::FadeStart));
    }

    /// The default rule with the fades of one arrival gathered for 300 ms.
    fn gathering() -> FadeStart {
        FadeStart {
            gather: Micros(300_000),
            ..FadeStart::DEFAULT
        }
    }

    /// One step where each of `changed` wore its first level and wears its
    /// second, and every mesh of `drawn` wears the level beside it.
    fn many_step(
        f: &mut Fades,
        at: Clock,
        changed: &[(TileId, u32)],
        drawn: &[(TileId, u32)],
    ) -> FadeStep {
        for (t, was) in changed {
            f.note(ResourceId::Mesh(*t), own(*t, *was));
        }
        let worn: Vec<(ResourceId, [DrapeChoice; 1])> = drawn
            .iter()
            .map(|(t, l)| (ResourceId::Mesh(*t), [own(*t, *l)]))
            .collect();
        f.step(
            at,
            false,
            |m| worn.iter().find(|(w, _)| *w == m).map(|(_, c)| c.iter()),
            |_| true,
            places(),
        )
    }

    fn dressed(f: &Fades, now: u64) -> DrawSet {
        let mut d = DrawSet::default();
        f.dress(&mut d, Micros(now), Micros(250_000), FadeDriver::Time);
        d
    }

    #[test]
    fn fades_asked_for_inside_one_window_start_together_at_its_end() {
        let (a, b) = (tile(4, 4, 2), tile(4, 5, 2));
        let mut f = Fades::default();
        // The first sharper picture lands: it opens the window.
        let rule = |now| ruled(now, gathering(), REST);
        assert_eq!(
            many_step(&mut f, rule(1_000_000), &[(a, 3)], &[(a, 4), (b, 3)]).started,
            1
        );
        // Another lands 100 ms later, inside it.
        assert_eq!(
            many_step(&mut f, rule(1_100_000), &[(b, 3)], &[(a, 4), (b, 4)]).started,
            1
        );
        let d = dressed(&f, 1_100_000);
        let since: Vec<_> = d.under.iter().map(|u| u.since).collect();
        assert_eq!(since, [Micros(1_300_000); 2], "one start, the window's end");
        assert_eq!(
            d.fade_now,
            Micros(1_100_000),
            "a fade waits: the step's time"
        );
        // Once the ramps run, the draw set no longer carries the time.
        many_step(&mut f, rule(1_300_000), &[], &[(a, 4), (b, 4)]);
        let d = dressed(&f, 1_300_000);
        assert_eq!((d.under.len(), d.fade_now), (2, Micros::ZERO));
        // The pictures before are held for the hold from that start, not
        // from the step that asked.
        many_step(&mut f, rule(1_300_000 + HOLD.0 - 1), &[], &[(a, 4), (b, 4)]);
        assert_eq!(dressed(&f, 0).under.len(), 2, "a microsecond before");
        assert!(f.holds(ResourceId::drape(a, L, 3)) && f.holds(ResourceId::drape(b, L, 3)));
        many_step(&mut f, rule(1_300_000 + HOLD.0), &[], &[(a, 4), (b, 4)]);
        assert!(dressed(&f, 0).under.is_empty(), "both let go at once");
    }

    #[test]
    fn a_fade_asked_for_after_the_window_opens_another() {
        let (a, b) = (tile(4, 4, 2), tile(4, 5, 2));
        let mut f = Fades::default();
        let rule = |now| ruled(now, gathering(), REST);
        many_step(&mut f, rule(1_000_000), &[(a, 3)], &[(a, 4), (b, 3)]);
        // At the window's end it is closed: the next fade opens its own.
        many_step(&mut f, rule(1_300_000), &[(b, 3)], &[(a, 4), (b, 4)]);
        let d = dressed(&f, 1_300_000);
        let since: Vec<_> = d.under.iter().map(|u| (u.mesh.tile(), u.since)).collect();
        assert_eq!(since, [(a, Micros(1_300_000)), (b, Micros(1_600_000))]);
        assert_eq!(d.fade_now, Micros(1_300_000));
    }

    #[test]
    fn without_a_gathering_time_a_fade_starts_at_its_step() {
        let (a, b) = (tile(4, 4, 2), tile(4, 5, 2));
        let mut f = Fades::default();
        let rule = |now| ruled(now, FadeStart::DEFAULT, REST);
        many_step(&mut f, rule(1_000_000), &[(a, 3)], &[(a, 4), (b, 3)]);
        many_step(&mut f, rule(1_100_000), &[(b, 3)], &[(a, 4), (b, 4)]);
        let d = dressed(&f, 1_100_000);
        let since: Vec<_> = d.under.iter().map(|u| u.since).collect();
        assert_eq!(since, [Micros(1_000_000), Micros(1_100_000)]);
        assert_eq!(d.fade_now, Micros::ZERO, "no fade waits");
    }

    #[test]
    fn a_picture_handed_over_fades_out_with_its_arrival() {
        let p = tile(3, 2, 1);
        let kids = [tile(4, 4, 2), tile(4, 5, 2)];
        let other = tile(4, 8, 8);
        let mut f = Fades::default();
        let rule = |now| ruled(now, gathering(), REST);
        // A tile elsewhere sharpens and opens the window.
        many_step(&mut f, rule(1_000_000), &[(other, 3)], &[(other, 4)]);
        // 50 ms later children land in place of their parent: its picture
        // is over each, to fade out from the same start.
        f.note(ResourceId::Mesh(other), own(other, 4));
        let drawn: Vec<_> = kids.iter().map(|k| (*k, own(*k, 5))).collect();
        for (t, _) in &drawn {
            f.enter(ResourceId::Mesh(*t));
        }
        f.vanish(ResourceId::Mesh(p), own(p, 4));
        let mut worn: Vec<(ResourceId, [DrapeChoice; 1])> = drawn
            .iter()
            .map(|(t, c)| (ResourceId::Mesh(*t), [*c]))
            .collect();
        worn.push((ResourceId::Mesh(other), [own(other, 4)]));
        let done = f.step(
            rule(1_050_000),
            false,
            |m| worn.iter().find(|(w, _)| *w == m).map(|(_, c)| c.iter()),
            |_| true,
            quad(),
        );
        assert_eq!(done.inherited, 2);
        let d = dressed(&f, 1_050_000);
        assert_eq!(d.under.len(), 3);
        assert!(d.under.iter().all(|u| u.since == Micros(1_300_000)));
        assert!(d.under.iter().filter(|u| u.over).count() == 2);
    }

    #[test]
    fn a_gathering_time_that_never_ends_is_refused() {
        let never = FadeStart {
            gather: Micros::NEVER,
            ..FadeStart::DEFAULT
        };
        assert!(!never.is_valid());
        assert!(gathering().is_valid());
    }

    /// What a step moved in the drapes a ramp holds is each drape that
    /// came in or went out, once, in resource order — whichever of the old
    /// and the new set holds the smaller resource first.
    #[test]
    fn the_firm_drapes_a_step_moved_are_each_named_once_in_order() {
        let mut f = Fades::default();
        let old: BTreeMap<ResourceId, ()> = [dr(2), dr(5)].into_iter().map(|r| (r, ())).collect();
        f.firm = [dr(1), dr(5), dr(7)].into_iter().map(|r| (r, ())).collect();
        f.note_firm(&old);
        assert_eq!(
            f.firm_moved(),
            [(dr(1), true), (dr(2), false), (dr(7), true)]
        );
    }
}
