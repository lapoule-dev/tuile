// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! [`Decisions`]: what one step tells the loaders and the consumer to do.

use smallvec::SmallVec;

use super::error::SessionError;
use super::imagery::UvTransform;
use super::stats::BudgetStats;
use super::tier::Source;
use super::types::{Bytes, Class, Generation, LayerId, ResourceId, TileId};

/// The drapes a drawn mesh wears: one or two in place (a tile wears one or
/// two layers), more on the heap.
pub type Drapes = SmallVec<[DrapeChoice; 2]>;

/// The tiles a drawn mesh stands for: up to four in place (an exact or held
/// mesh serves one; a fallback a few), more on the heap.
pub type Serves = SmallVec<[TileId; 4]>;

/// A load to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Start {
    /// What to load.
    pub resource: ResourceId,
    /// The generation its result must carry.
    pub gen: Generation,
    /// Its class.
    pub class: Class,
    /// Where to read it from.
    pub source: Source,
}

crate::labelled::labelled! {
    /// How a drawn mesh is drawn.
    pub enum Role {
        /// A wanted tile, drawable: drawn as itself.
        Exact => "exact",
        /// A finer tile kept on screen because the coarser tile wanted in its
        /// place is not drawable yet (zoom-out: the children stop being drawn only
        /// when the parent is drawable).
        Held => "held",
        /// A coarser ancestor standing in, under the fallback pass: it fills only
        /// what no `Exact` or `Held` mesh covers.
        Fallback => "fallback",
    }
}

/// A drape a drawn mesh wears, for one layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrapeChoice {
    /// The drape: the tile's own at some level, or an ancestor's, of
    /// `layer`.
    pub resource: ResourceId,
    /// Its layer.
    pub layer: LayerId,
    /// Its imagery level.
    pub level: u32,
    /// The imagery level the wearer asked for this step, of this layer:
    /// `level` when it wears what it asked for; more than `level` when it
    /// wears a coarser drape — its own at a coarser level, or an
    /// ancestor's — while the one asked for loads; less when a finer drape
    /// it holds ranks before fetching. A diagnostic view colours each tile
    /// by the gap; nothing else reads it.
    pub need: u32,
    /// The levels the terrain's level denied the wearer's imagery: how far
    /// the level the footprint alone would ask — the coarsest sharp enough
    /// for the screen, the source's deepest at most — lies above the
    /// ceiling of the tile's terrain level plus the imagery cap; 0 when the
    /// ceiling was not reached. `need` is already the capped level, so a
    /// tile told this still wears what it asked for; a diagnostic view and
    /// a status line count it. Nothing else reads it.
    pub capped: u32,
    /// The mapping of the mesh's UV square into it.
    pub uv: UvTransform,
    /// Whether the drape's sea ([`ResourceId::sea_of`]) is drawable and
    /// worn with it: the consumer draws the sea derived from this drape
    /// only then, and the sea of the tile's mask alone otherwise.
    pub sea: bool,
}

impl DrapeChoice {
    /// The sea worn with the drape, when [`Self::sea`].
    pub fn worn_sea(&self) -> Option<ResourceId> {
        self.sea
            .then(|| ResourceId::sea_of(self.resource))
            .flatten()
    }
}

/// A drape a drawn mesh still wears beside the one it now wears for the
/// same layer, while the picture goes from one to the other (the imagery
/// crossfade, `docs/explorations/imagery-crossfade.md`): **under** the worn
/// drape, which fades in over it, or **over** it, fading out — the picture
/// of a mesh this one took the ground of on a zoom (law 11).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Underlay {
    /// The mesh that wears it.
    pub mesh: ResourceId,
    /// The layer of the stack it is in.
    pub layer: LayerId,
    /// The drape: drawable, like everything in the draw set.
    pub resource: ResourceId,
    /// Its imagery level.
    pub level: u32,
    /// The mapping of the mesh's UV square into it. Over a mesh that took
    /// the ground of others, it may cover only part of the square: the
    /// rest is masked out, as for any layer.
    pub uv: UvTransform,
    /// Whether its sea is worn with it, as [`DrapeChoice::sea`].
    pub sea: bool,
    /// The budget's time at which the drape over it went on top: what its
    /// fade is counted from (law 12). Under the worn drape, the drape
    /// above it fades in from it; over, it fades out from it. Later than
    /// the step's time ([`DrawSet::fade_now`]) while the fade waits to
    /// start with the others of its arrival (law 15).
    pub since: crate::types::Micros,
    /// Drawn over the worn drape, fading out, rather than under it.
    pub over: bool,
    /// Whether the fade it is part of is a picture landing after it was
    /// asked (law S3): under the worn drape, the drape over it landed;
    /// over it, the swap that put it there waited on a load. Its weight
    /// then also follows the time since the consumer first drew it, up to
    /// the scene's; otherwise the camera's motion made the change among
    /// resident pictures, and the weight is the scene's alone.
    pub landed: bool,
    /// The texel footprint ratio of the mesh this step
    /// ([`TexelFootprint::ratio`](crate::imagery::TexelFootprint::ratio),
    /// under the LOD's relaxation): what the crossfade's scene weight is
    /// read from (law S1), with the levels of the drapes. The same on every
    /// entry of a mesh's stack; 0 where the step does not know it, which
    /// has no scene weight.
    pub ratio: f64,
}

impl Underlay {
    /// The sea worn with the drape, when [`Self::sea`].
    pub fn worn_sea(&self) -> Option<ResourceId> {
        self.sea
            .then(|| ResourceId::sea_of(self.resource))
            .flatten()
    }
}

/// One drawn mesh.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawItem {
    /// The mesh drawn.
    pub mesh: ResourceId,
    /// How.
    pub role: Role,
    /// The drapes it wears: one per layer the tiles it serves ask for, in
    /// stacking order (D-A4). A mesh whose need asks for imagery is drawn
    /// only dressed, every layer it needs worn (I1, D-A1).
    pub drapes: Drapes,
    /// The wanted tiles it stands for (itself when `Exact`), sorted.
    pub serves: Serves,
}

impl DrawItem {
    /// `mesh` drawn as `role`, wearing nothing, serving nothing yet.
    pub fn new(mesh: ResourceId, role: Role) -> Self {
        DrawItem {
            mesh,
            role,
            drapes: Drapes::new(),
            serves: Serves::new(),
        }
    }

    /// The drape it wears for `layer`, if any.
    pub fn drape(&self, layer: LayerId) -> Option<&DrapeChoice> {
        self.drapes.iter().find(|d| d.layer == layer)
    }
}

/// Everything drawn this step, sorted by mesh. The consumer applies it
/// before it applies the step's evictions: new before old, in one step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrawSet {
    /// The drawn meshes, sorted by `mesh`.
    pub items: Vec<DrawItem>,
    /// The drapes drawn meshes wore before, still under the ones they now
    /// wear while those fade in, and the pictures of the meshes they took
    /// the ground of, over them while those fade out: sorted by mesh, then
    /// layer, then the drapes under bottom first, then those over, newest
    /// first ([`DrawSet::under`]). Apart from the items, so a draw set
    /// with no fade in it — nearly every step — costs nothing more. Empty
    /// outside a fade.
    pub under: Vec<Underlay>,
    /// How long a drape takes to fade in over the one under it
    /// ([`DrawSet::under`]): the crossfade's duration, the budget's
    /// [`BudgetConfig::imagery_fade`](crate::config::BudgetConfig::imagery_fade).
    pub fade: crate::types::Micros,
    /// What the weight of every fade follows, the clock or the camera
    /// (`tuile_core::fade::driven`): the budget's
    /// [`BudgetConfig::imagery_fade_driver`](crate::config::BudgetConfig::imagery_fade_driver).
    pub fade_driver: crate::config::FadeDriver,
    /// The budget's time this step, while a fade in [`DrawSet::under`]
    /// waits for its start — an [`Underlay::since`] later than it, the
    /// fades of one arrival gathered to start together
    /// ([`FadeStart::gather`](crate::config::FadeStart::gather), law 15):
    /// what a consumer reads how long the ramp is still to wait from.
    /// Zero when none waits, so a draw set at rest does not change from
    /// one step to the next.
    pub fade_now: crate::types::Micros,
}

impl DrawSet {
    /// The item drawing `mesh`, if any.
    pub fn get(&self, mesh: ResourceId) -> Option<&DrawItem> {
        self.items
            .binary_search_by(|i| i.mesh.cmp(&mesh))
            .ok()
            .and_then(|i| self.items.get(i))
    }

    /// The drapes beside the one `mesh` wears for `layer`: those under it,
    /// bottom first, then those over it ([`Underlay::over`]), newest first.
    /// For each layer, the first under is drawn opaque and every drape over
    /// it — the later ones, then the item's own for the layer — is mixed
    /// over what is under it by the crossfade's weight
    /// (`tuile_core::fade`); then each drape over is mixed over all that by
    /// one minus its weight.
    pub fn under(&self, mesh: ResourceId, layer: LayerId) -> impl Iterator<Item = &Underlay> + '_ {
        let from = self
            .under
            .partition_point(|u| (u.mesh, u.layer) < (mesh, layer));
        self.under[from..]
            .iter()
            .take_while(move |u| u.mesh == mesh && u.layer == layer)
    }

    /// Whether `tile`'s mesh is drawn, in any role.
    pub fn draws(&self, tile: TileId) -> bool {
        self.get(ResourceId::Mesh(tile)).is_some()
    }
}

/// Resources that become drawable together, so that a swap completes in one
/// step: the children of a refining parent, or a mesh and its drape.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwapGroup {
    /// The members, sorted.
    pub members: Vec<ResourceId>,
}

/// The consumer's uploads this frame, in order, capped in bytes. The first
/// item always goes, so a single large resource cannot block the queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadPlan {
    /// The resources to upload, in order.
    pub items: Vec<ResourceId>,
    /// Their estimated bytes.
    pub bytes: Bytes,
    /// The 4×4 blocks their GPU encodes write (CB5): capped per step by
    /// `BudgetConfig::encode_blocks_per_step`. Zero without compression.
    pub encode_blocks: u64,
    /// Swap groups among them, completed together when possible.
    pub groups: Vec<SwapGroup>,
}

impl UploadPlan {
    /// Empties the plan, its buffers kept: the items' and each group's
    /// members' room stays for the next plan (the groups are overwritten in
    /// place by [`UploadPlan::group`], then cut to those used).
    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.bytes = Bytes::ZERO;
        self.encode_blocks = 0;
    }

    /// The `n`th group of the plan being built, emptied, to fill: an old
    /// group's buffer when there is one at `n`, else a new one.
    pub(crate) fn group(&mut self, n: usize) -> &mut Vec<ResourceId> {
        if n == self.groups.len() {
            self.groups.push(SwapGroup::default());
        }
        let g = &mut self.groups[n].members;
        g.clear();
        g
    }
}

/// One step's decisions.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Decisions {
    /// Loads to start, in priority order.
    pub start: Vec<Start>,
    /// Loads to cancel (and their decode skipped).
    pub cancel: Vec<(ResourceId, Generation)>,
    /// Decoded resources to hand to the consumer, within the delivery credit.
    pub deliver: Vec<(ResourceId, Generation)>,
    /// GPU copies to drop, after `draw` is applied.
    pub evict: Vec<ResourceId>,
    /// Decoded CPU copies to drop.
    pub release: Vec<ResourceId>,
    /// The consumer's uploads this frame.
    pub upload_plan: UploadPlan,
    /// GPU copies to compress in place (CB9: display at once, compress
    /// what lasts), in the order to compress them: each in its frames'
    /// spare GPU time, the compressed copy made and bound before the RGBA8
    /// one goes, then acknowledged with `Budget::on_compressed`.
    pub compress: Vec<(ResourceId, Generation)>,
    /// What to draw.
    pub draw: DrawSet,
    /// The LOD relaxation fed back to the traversal, in thousandths
    /// (1000 = none). Interactive only.
    pub sse_scale_milli: u32,
    /// Batch: every mesh and drape the frame needs is drawable, exactly.
    pub frame_ready: bool,
    /// Something the view needs is on its way, and has not failed before:
    /// the picture will still change. False where what it needs waits only
    /// for room. For whoever looks at the view, read by no decision: out of
    /// [`Decisions::digest`].
    pub view_loading: bool,
    /// Something the view needs has failed, and has not succeeded since.
    /// As [`Decisions::view_loading`], read by no decision.
    pub view_failing: bool,
    /// Batch: the session must end.
    pub fatal: Option<SessionError>,
    /// The step's statistics.
    pub stats: BudgetStats,
    /// Every preload started and every GPU copy evicted, with its score's
    /// terms (`docs/explorations/budget-progressive-coarse-preload.md` §7):
    /// what the budget window, the score metrics and the log records read.
    /// Statistics: out of [`Decisions::digest`].
    pub scores: Vec<crate::score::ScoreEvent>,
    /// How long each load started waited in the queue, and the resources
    /// newly ranked for a load (`docs/explorations/budget-preload-by-expected-value.md`,
    /// M1). Statistics: out of [`Decisions::digest`], read by no decision.
    pub timings: crate::timings::Timings,
}

impl Decisions {
    /// Empties the decisions for a step to fill, every buffer's room kept:
    /// the lists, the plan's items and groups, the draw set's items (each
    /// overwritten in place by the step). A host that hands the same
    /// `Decisions` to every step gives the step nothing to allocate for its
    /// output once they have grown to the view.
    pub(crate) fn clear(&mut self) {
        self.start.clear();
        self.cancel.clear();
        self.deliver.clear();
        self.evict.clear();
        self.release.clear();
        self.upload_plan.clear();
        self.compress.clear();
        self.sse_scale_milli = 0;
        self.frame_ready = false;
        self.view_loading = false;
        self.view_failing = false;
        self.fatal = None;
        self.stats = BudgetStats::default();
        self.scores.clear();
        self.timings.clear();
    }

    /// The relaxation as a factor on the SSE threshold.
    pub fn sse_scale(&self) -> f32 {
        self.sse_scale_milli as f32 / 1000.0
    }

    /// A digest of the decisions (statistics excluded), FNV-1a over a
    /// canonical encoding: equal inputs give equal digests on every platform.
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.u64(self.start.len() as u64);
        for s in &self.start {
            h.resource(s.resource);
            h.u64(s.gen.0);
            h.u64(s.class.index() as u64);
            h.u64(s.source as u64);
        }
        for list in [&self.cancel, &self.deliver] {
            h.u64(list.len() as u64);
            for (r, g) in list {
                h.resource(*r);
                h.u64(g.0);
            }
        }
        for list in [&self.evict, &self.release, &self.upload_plan.items] {
            h.u64(list.len() as u64);
            for r in list {
                h.resource(*r);
            }
        }
        h.u64(self.upload_plan.bytes.0);
        // Only when the plan encodes (CB5): a digest without compression is
        // the one it was.
        if self.upload_plan.encode_blocks > 0 {
            h.u64(self.upload_plan.encode_blocks);
        }
        h.u64(self.upload_plan.groups.len() as u64);
        for g in &self.upload_plan.groups {
            h.u64(g.members.len() as u64);
            for r in &g.members {
                h.resource(*r);
            }
        }
        h.u64(self.draw.items.len() as u64);
        for i in &self.draw.items {
            h.resource(i.mesh);
            h.u64(i.role as u64);
            h.u64(i.drapes.len() as u64);
            for d in &i.drapes {
                h.resource(d.resource);
                h.u64(u64::from(d.level));
                for f in d.uv.scale.iter().chain(&d.uv.offset) {
                    h.u64(f.to_bits());
                }
                // Only when worn: a digest with no sea is the one it was.
                if d.sea {
                    h.u64(0x5ea);
                }
            }
            h.u64(i.serves.len() as u64);
            for t in &i.serves {
                h.u64(t.0);
            }
        }
        // Only during a crossfade: a digest with no fade in it is the one
        // it was.
        if !self.draw.under.is_empty() {
            h.u64(0xfade);
            h.u64(self.draw.under.len() as u64);
            for u in &self.draw.under {
                h.resource(u.mesh);
                h.u64(u64::from(u.layer.0));
                h.resource(u.resource);
                h.u64(u64::from(u.level));
                for f in u.uv.scale.iter().chain(&u.uv.offset) {
                    h.u64(f.to_bits());
                }
                if u.sea {
                    h.u64(0x5ea);
                }
                h.u64(u.since.0);
                h.u64(u64::from(u.over));
                h.u64(u64::from(u.landed));
                h.u64(u.ratio.to_bits());
            }
        }
        // Only when something is compressed (CB9): a digest without
        // compression is the one it was.
        if !self.compress.is_empty() {
            h.u64(0xc04d_9e55);
            h.u64(self.compress.len() as u64);
            for (r, g) in &self.compress {
                h.resource(*r);
                h.u64(g.0);
            }
        }
        h.u64(u64::from(self.sse_scale_milli));
        h.u64(u64::from(self.frame_ready));
        h.u64(u64::from(self.fatal.is_some()));
        h.finish()
    }
}

/// 64-bit FNV-1a: a dozen lines, no dependency, the same on every platform.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn u64(&mut self, v: u64) {
        for b in v.to_le_bytes() {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn resource(&mut self, r: ResourceId) {
        match r {
            ResourceId::Mesh(t) => {
                self.u64(0);
                self.u64(t.0);
            }
            ResourceId::Drape { tile, layer, level } => {
                self.u64(1);
                self.u64(tile.0);
                self.u64(u64::from(layer.0));
                self.u64(u64::from(level));
            }
            ResourceId::Sea { tile, layer, level } => {
                self.u64(2);
                self.u64(tile.0);
                self.u64(u64::from(layer.0));
                self.u64(u64::from(level));
            }
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}
