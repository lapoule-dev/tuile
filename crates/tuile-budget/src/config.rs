// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! [`BudgetConfig`]: every number the budget runs on, validated once.

use super::error::ConfigError;
use super::types::{Bytes, Class, Micros, PerClass, Policy};

/// What a failed load does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FailurePolicy {
    /// Batch: a film never ships a hole, so the first failure ends the session.
    EndSession,
    /// Interactive (decision D1): retry after `first`, doubling up to `max`.
    /// The fallback stays drawn meanwhile, and the failed load holds no slot.
    RetryBackoff {
        /// The first delay.
        first: Micros,
        /// The ceiling of the doubling.
        max: Micros,
    },
}

/// The numbers of the origins' reachability: when an origin whose loads
/// keep failing is held to one probe at a time, and how far apart its probes
/// are (`origin`, the budget's reachability module).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OriginBackoff {
    /// Failed network loads of one origin in a row, with no answer between
    /// them, after which it is down.
    pub down_after: u32,
    /// The delay before the second probe of a down origin (the first goes
    /// at once); it doubles from there.
    pub probe_first: Micros,
    /// The ceiling of the doubling. Jitter adds up to as much again, so two
    /// probes of a down origin are never more than twice this apart.
    pub probe_max: Micros,
}

impl OriginBackoff {
    /// Three failures in a row; probes from 500 ms, doubling to 2 s (4 s
    /// apart at most, with the jitter): a network back is seen within 4 s,
    /// for one request every 2 to 4 s per origin while it is out.
    pub const DEFAULT: Self = OriginBackoff {
        down_after: 3,
        probe_first: Micros::from_millis(500),
        probe_max: Micros::from_secs(2),
    };

    /// Whether the numbers can run.
    pub fn is_valid(&self) -> bool {
        self.down_after > 0 && self.probe_first > Micros::ZERO && self.probe_first <= self.probe_max
    }
}

/// How long an optional resource ([`Class::is_optional`]: the procedural
/// sea) waits before it is delivered again once another's room took it —
/// a class the scene needs, or another of its own class. Given back at
/// once, the room was filled again the next step and taken again by the
/// next delivery: during a fast move, a sea was derived over and over.
/// Only the resource taken waits; the others are delivered as soon as they
/// fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SeaYield {
    /// The wait, in budget time, the first time its room is taken.
    pub first: Micros,
    /// The ceiling of the doubling.
    pub max: Micros,
    /// The most times the wait doubles from `first`, whatever `max`: each
    /// time the room is taken again, twice as long as the time before.
    pub max_doublings: u32,
}

impl SeaYield {
    /// 1 s the first time, doubling to 16 s; eight doublings at most.
    pub const DEFAULT: Self = SeaYield {
        first: Micros::from_secs(1),
        max: Micros::from_secs(16),
        max_doublings: 8,
    };

    /// Whether the numbers can run: a first wait, no more than the
    /// ceiling, and fewer doublings than a 64-bit wait holds.
    pub fn is_valid(&self) -> bool {
        self.first > Micros::ZERO && self.first <= self.max && self.max_doublings < u64::BITS
    }

    /// The wait after the room was taken `yields` times before: `first`,
    /// doubled once per earlier time up to `max_doublings`, held to `max`.
    pub fn wait(&self, yields: u32) -> Micros {
        let doublings = yields.min(self.max_doublings);
        Micros(self.first.0.saturating_mul(1 << doublings)).min(self.max)
    }
}

/// Which preloads order a sea ahead of its tile being drawn. A sea of a
/// drape drawn or stood in with is always wanted ([`Urgency::Sea`]); these
/// say whether the sea of a drape preloaded for a tile not yet drawn is
/// wanted too, at that drape's urgency.
///
/// [`Urgency::Sea`]: crate::Urgency::Sea
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SeaPreload {
    /// A candidate's drape (a tile a pose ahead lists). Off by default: in
    /// the simulation's backward passes over a coast, 128 of 343 sea
    /// derivations were candidates' and one of them was ever worn — GPU
    /// work nobody sees.
    pub candidates: bool,
    /// An ancestor's drape (the coarser cover a zoom-out falls back on).
    /// Off by default: in the same passes these seas took the room of the
    /// ones worn, and on the desktop half the derivations went with them.
    /// A zoom-out may show a tile before its sea.
    pub ancestors: bool,
}

impl SeaPreload {
    /// Neither a candidate's sea nor an ancestor's: a sea is derived for a
    /// drape drawn or stood in with.
    pub const DEFAULT: Self = SeaPreload {
        candidates: false,
        ancestors: false,
    };
}

/// Time-based LOD relaxation (`sse_scale`), in thousandths per second, so it
/// behaves the same at 30 and at 120 frames per second.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Relaxation {
    /// Rise of the scale per second while the protected set exceeds
    /// `target + overflow` (thousandths: 1000 = +1.0 per second).
    pub up_per_second: u32,
    /// Decay per second while every class's protected bytes fit under its
    /// target less the present need's reserve (`regulator`).
    pub down_per_second: u32,
    /// The ceiling of the scale (thousandths: 8000 = ×8).
    pub max_scale: u32,
}

/// The fractions of the configured targets kept under each [`Pressure`](super::Pressure)
/// level, in percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PressureFractions {
    /// Under a memory warning.
    pub warning_percent: u8,
    /// Under a critical warning.
    pub critical_percent: u8,
    /// In the background.
    pub background_percent: u8,
}

/// The pooled ledger (D-A3, decided 2026-10-20): classes that share one pool
/// of bytes, so that the split between them follows the view instead of a
/// fixed ratio. The members' bytes together are held to the pool's target,
/// overflow and hard limit; each member between a floor (a percent of the
/// pool) and a ceiling (its own `target`, `overflow` and `hard_limit`). A
/// member's effective target is what the pool leaves once the other
/// members' bytes are counted, clamped to its floor and its ceiling; one
/// eviction sweep runs over the members in the one eviction order; the
/// relaxation reads the pool's protected bytes. Classes outside the pool
/// keep their own targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pool {
    /// The classes that share the pool.
    pub members: PerClass<bool>,
    /// The members' bytes together are trimmed to this.
    pub target: Bytes,
    /// Visible-only headroom above the pool's target.
    pub overflow: Bytes,
    /// The members' bytes together never cross this.
    pub hard_limit: Bytes,
    /// Each member's floor, percent of the pool's target and hard limit.
    pub floor_percent: PerClass<u8>,
}

impl Pool {
    /// No pool: every class keeps its own target.
    pub const NONE: Pool = Pool {
        members: PerClass([false; 5]),
        target: Bytes::ZERO,
        overflow: Bytes::ZERO,
        hard_limit: Bytes::ZERO,
        floor_percent: PerClass([0; 5]),
    };

    /// Whether `c` shares the pool.
    pub fn holds(&self, c: Class) -> bool {
        self.members[c]
    }
}

/// The procedural sea's share of a viewer's pool ([`Class::Sea`]), which
/// [`BudgetConfig::interactive_with_sea`] sizes it from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SeaShare {
    /// The ceiling of the sea's bytes, percent of the ground's figure (82 %
    /// of the device): its hard limit, its target and overflow following by
    /// the rule of every other class.
    pub ceiling_percent: u8,
}

impl SeaShare {
    /// A fifth of the ground's figure. A first proposal, to tune from
    /// simulated curves.
    pub const DEFAULT: Self = SeaShare {
        ceiling_percent: 20,
    };
}

/// The imagery crossfade's default duration ([`BudgetConfig::imagery_fade`]).
pub const IMAGERY_FADE: Micros = Micros::from_millis(250);

/// The consumer's lag a crossfade's hold covers by default
/// ([`BudgetConfig::imagery_fade_lag`]).
pub const IMAGERY_FADE_LAG: Micros = Micros::from_millis(100);

/// What drives the imagery crossfade's weight: how far a picture has come
/// in over the one a drawn mesh wore before it, and when the one under it
/// is let go (`docs/explorations/imagery-crossfade.md`, "The two drivers").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FadeDriver {
    /// The clock: every fade is a ramp over [`BudgetConfig::imagery_fade`]
    /// from when it started, whatever the camera does, and the drape under
    /// it is released when the ramp and the consumer's lag
    /// ([`BudgetConfig::imagery_fade_lag`]) are over (laws 1–12). A camera
    /// at rest always ends on the picture the budget chose, whole.
    #[default]
    Time,
    /// The camera: the weight is read from the mesh's texel footprint, and
    /// both pictures stay resident for as long as it is under 1 — a camera
    /// that stops inside a band holds the blend; only a picture that was
    /// waiting for its load ramps in, up to the scene's weight (laws
    /// S1–S5). The blends it holds are fades of the camera's own changes:
    /// a host that wants them asks a fade of every change with it
    /// ([`FadeStart::EVERY_CHANGE`]); under the default start rule it is
    /// left with the landings at rest.
    Scene,
}

impl FadeDriver {
    /// The clock. On a phone replaying a user's camera path, the camera's
    /// weight left the picture a quarter to a half less sharp and uneven
    /// from one tile to the next at rest: the measurement is in the
    /// crossfade's note.
    pub const DEFAULT: Self = FadeDriver::Time;
}

/// What a picture that arrives on a stack already fading does
/// ([`FadeStart::during`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FadeDuring {
    /// It goes on top of the stack as it is, a fade of its own over the
    /// one running (law 5): up to two drapes fading in over a bottom, and a
    /// zoom's swap hands a mesh's whole stack over (law 11).
    Stack,
    /// It takes the place of the picture the running fade was bringing in:
    /// the same ramp, from the same picture, to the newest one. One fade,
    /// which ends when it would have (law 14).
    #[default]
    Retarget,
    /// The running fade ends there: the newest picture is worn whole, at
    /// once.
    Cut,
}

/// When the imagery crossfade starts a fade at all, and how many a mesh
/// may be in (`docs/explorations/imagery-crossfade.md`, laws 13 and 14).
/// A change of picture the rule does not admit is made at once, as it was
/// before the crossfade: the picture the step chose, whole. The rule never
/// changes what is worn, only whether the picture before stays beside it.
///
/// It is the budget's alone: the draw set carries the fades it started,
/// and a consumer draws what it is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FadeStart {
    /// How long the camera must have been at rest for a fade to start:
    /// the budget's time since the last step whose need showed a tile on
    /// screen from elsewhere (its distance, its place off the view's axis
    /// or its texel footprint changed). A camera at rest whose tiles
    /// arrive is at rest: tiles enter and leave its need, none is seen
    /// otherwise. Longer than the time between two poses of a moving
    /// camera as the host sends them, since the budget also steps between
    /// them, on arrivals. `Some(Micros::ZERO)` asks only that this step's
    /// need did not move the view. `None`: whatever the camera does.
    pub rest: Option<Micros>,
    /// Only a picture that was waiting for its load and lands starts a
    /// fade: the camera did not move at this step, so the change is not
    /// its doing, or it is the landing of law S3 (the new drape came onto
    /// the GPU this step, or the level asked did not move and only what is
    /// worn did). A change a moving camera made among resident pictures —
    /// the level asked moved, a zoom swapped resident meshes — is made at
    /// once.
    pub landings_only: bool,
    /// The least levels the new picture is finer than the one it replaces,
    /// for a fade to start: 1 fades only towards a sharper picture, 2 only
    /// over a stand-in two levels short. 0: any change, a coarser picture
    /// too. Read between two drapes of one layer; a layer and its
    /// substitute are two pictures whatever their levels, and always pass.
    pub finer_by: u32,
    /// What a picture arriving on a stack already fading does.
    pub during: FadeDuring,
    /// How long after a mesh's fade for a layer ended — its last drape
    /// let go — the next change of that mesh and layer is made at once
    /// rather than faded. Zero: a fade may follow another.
    pub quiet: Micros,
    /// How long the fades of one arrival are gathered to start together
    /// (law 15). The first fade the rule asks for opens a window of this
    /// long; it and every fade asked for while the window is open start
    /// their ramp at the window's end, as one: until then each mesh shows
    /// the picture it had, whole. Tiles whose sharper pictures land a few
    /// frames apart then sharpen at once, rather than patch by patch. It
    /// delays a picture's ramp by at most this long, and holds the picture
    /// before for as long. Zero: each fade starts at its own step.
    pub gather: Micros,
    /// The least levels a picture is sharper than the one it replaces for
    /// the change to start a fade whatever made it: one the moving camera
    /// chose among resident pictures too, which `landings_only` otherwise
    /// makes at once. A camera that tilts or turns moves a tile's level one
    /// at a time; a camera that arrives after a jump finds tiles preloaded
    /// several levels sharper than the stand-in on screen, and those popped
    /// while the ones that were still loading faded. Zero: no such leap.
    /// It is read after `rest`: where a rest is asked, a moving camera's
    /// change starts no fade whatever its leap.
    pub leap: u32,
}

impl FadeStart {
    /// A fade only for a sharper picture that lands late on a camera at
    /// rest for 100 ms, one per mesh at a time, and none for a second after
    /// it. Under a hand that tilts or turns, every tile's level follows the
    /// camera: a fade on each change kept the ground between two pictures
    /// for as long as the hand moved (measured, the crossfade's note).
    pub const DEFAULT: Self = FadeStart {
        rest: Some(Micros::from_millis(100)),
        landings_only: true,
        finer_by: 1,
        during: FadeDuring::Retarget,
        quiet: Micros::from_secs(1),
        gather: Micros::ZERO,
        leap: 0,
    };

    /// Every change of picture fades, and fades pile (laws 1, 5 and 11 as
    /// they were written): what [`FadeDriver::Scene`]'s blends need, since
    /// the camera's own changes are the ones it weighs.
    pub const EVERY_CHANGE: Self = FadeStart {
        rest: None,
        landings_only: false,
        finer_by: 0,
        during: FadeDuring::Stack,
        quiet: Micros::ZERO,
        gather: Micros::ZERO,
        leap: 0,
    };

    /// Whether the numbers can run: times that end, and a gap in levels a
    /// tile pyramid can have.
    pub fn is_valid(&self) -> bool {
        self.rest.is_none_or(|r| r < Micros::NEVER)
            && self.quiet < Micros::NEVER
            && self.gather < Micros::NEVER
            && self.finer_by < u32::BITS
    }

    /// Whether a picture of level `new` replacing one of level `old` starts
    /// a fade, as far as the change itself tells: `rested` is how long the
    /// camera has been at rest (none on a step that moved it), `landed`
    /// whether the new picture was waiting for its load, `same_layer`
    /// whether both are drapes of one layer.
    pub fn admits(
        &self,
        rested: Option<Micros>,
        landed: bool,
        same_layer: bool,
        (old, new): (u32, u32),
    ) -> bool {
        self.rest.is_none_or(|r| rested.is_some_and(|s| s >= r))
            && (!self.landings_only
                || landed
                || rested.is_some()
                || (self.leap > 0 && new >= old.saturating_add(self.leap)))
            && (self.finer_by == 0 || !same_layer || new >= old.saturating_add(self.finer_by))
    }
}

/// Every number the budget runs on.
///
/// Built from [`BudgetConfig::interactive`] or [`BudgetConfig::batch`], then
/// adjusted field by field; [`Budget::new`](super::Budget::new) validates it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BudgetConfig {
    /// Interactive or Batch.
    pub policy: Policy,
    /// GPU bytes each class is trimmed down to. Batch: [`Bytes::MAX`].
    pub target: PerClass<Bytes>,
    /// Visible-only headroom above the target, per class. Batch: unused.
    pub overflow: PerClass<Bytes>,
    /// The ceiling no delivery ever crosses, per class, whatever its
    /// urgency: the guard against a jetsam or out-of-memory kill. Set by the
    /// profile from the device. Batch: [`Bytes::MAX`].
    pub hard_limit: PerClass<Bytes>,
    /// The part of `hard_limit`, in percent, kept for swaps that shrink the
    /// set: a coarser parent replacing its drawn children. Other work stops
    /// below it, so a zoom-out at the ceiling can always complete.
    pub hard_reserve_percent: u8,
    /// Decoded CPU bytes kept off the GPU (the second tier), all classes.
    /// A target like the GPU's: retargeted with them
    /// ([`Budget::retarget`](super::Budget::retarget)) and scaled by
    /// pressure. Batch: [`Bytes::MAX`].
    pub decoded_target: Bytes,
    /// Network loads in flight per class: the profile's quota, which a
    /// specification overrides class by class
    /// ([`spec::Params::max_in_flight`](crate::spec::Params::max_in_flight),
    /// `in_flight_<class>=` in its query); the budget runs on
    /// [`Budget::max_in_flight`](super::Budget::max_in_flight). Divided by
    /// the thermal state, never below 1. A GPU derivation (a sea) takes its
    /// class's slot as a download does.
    pub max_in_flight: PerClass<u32>,
    /// Local-store reads in flight, all classes: a separate quota, so local
    /// reads never wait behind network work.
    pub max_local_reads: u32,
    /// Per class, the residents a step's preload swaps look at, at most,
    /// lowest scores first (`engine::make_room`): what a preload that does
    /// not fit reads to find a lower one to take the room of. A swap the
    /// looks run out before finding waits for the next step.
    pub swap_looks_per_step: u32,
    /// The bounded wish list actually scheduled in one step.
    pub request_heap: u32,
    /// GPU upload bytes per frame. Batch: [`Bytes::MAX`].
    pub upload_bytes_per_frame: Bytes,
    /// The 4×4 blocks a step's upload plan may ask the GPU to encode
    /// (CB5): the plan's encode lane, as `upload_bytes_per_frame` is its
    /// byte lane; the executor's own lane (`FrameDeadline::encode_blocks`)
    /// paces the frames. Interactive: three 256² tiles with their chains;
    /// Batch: `u64::MAX`.
    pub encode_blocks_per_step: u64,
    /// Decoded bytes in transit to the consumer, not yet acknowledged. A
    /// delivery of the present need that finds it full takes the credit of
    /// a delivery out of every need, which is cancelled (exchanged): no
    /// timer cancels a delivery.
    pub delivery_credit: Bytes,
    /// A load unanswered this long is cancelled and handled as a transient
    /// failure, so a stalled host never holds a slot for ever. Batch: the
    /// failure ends the session.
    ///
    /// A tuning value, the host's to set: it must cover the whole retry
    /// envelope of the client the loads go through (every attempt and
    /// backoff of one tile), or a load the client would still have saved is
    /// cut short. `batch` and `interactive` start from a default.
    pub load_timeout: Micros,
    /// LOD relaxation under overflow.
    pub relax: Relaxation,
    /// Target fractions under memory pressure.
    pub pressure: PressureFractions,
    /// The coarse floor (terrain and imagery): levels `0..=pinned_level` are
    /// requested first and never evicted.
    pub pinned_level: Option<u32>,
    /// The most imagery levels a drape may sit above its tile's terrain level
    /// (a profile parameter: desktop 3, handheld 2, low handheld 1).
    pub imagery_over_terrain_cap: u32,
    /// The largest drape texture side, texels (desktop 2048, handheld 1024):
    /// beyond it the drape is composed at the deepest level that fits.
    pub max_drape_side: u32,
    /// The side of one imagery tile, texels.
    pub imagery_tile_px: u32,
    /// What a failed load does.
    pub failure: FailurePolicy,
    /// When an origin is down, and how it is probed until it answers.
    /// Interactive only: a batch ends on its first failure.
    pub origin: OriginBackoff,
    /// How long a sea whose room another's took waits before it is
    /// delivered again. Interactive only: a batch wants no optional
    /// resource.
    pub sea_yield: SeaYield,
    /// Which preloads order their drape's sea ahead of its tile being
    /// drawn.
    pub sea_preload: SeaPreload,
    /// A load that has waited this long gets the full age bonus.
    pub age_full: Micros,
    /// The pooled ledger (D-A3): the ground's terrain and imagery, in a
    /// viewer.
    pub pool: Pool,
    /// GPU bytes held per class by the executor outside any resource — the
    /// GPU encoder's scratch, for the drapes — taken off the class's (and
    /// its pool's) target, overflow and hard limit. Set by the host from
    /// its executor once at setup. Zero by default.
    pub reserved: PerClass<Bytes>,
    /// CPU bytes held outside the decoded copies — the web decode workers'
    /// encodes in flight — taken off `decoded_target`. Zero by default.
    pub decoded_reserved: Bytes,
    /// GPU bytes the consumer's frame holds beyond the attachments every
    /// frame has: the local tone's float scene and its grid, which follow
    /// the surface's size. Taken off the pool's target, overflow and hard
    /// limit, where there is a pool (a viewer's); a budget without one
    /// sizes no frame. Zero by default.
    pub frame_reserved: Bytes,
    /// How long a drape takes to fade in over the one a drawn mesh wore
    /// before it, for the same layer: the imagery crossfade's duration
    /// (`docs/explorations/imagery-crossfade.md`), handed to the consumer
    /// with the draw set ([`DrawSet::fade`](crate::DrawSet::fade)). Zero is
    /// a fade that is over at once. 250 ms by default, interactive and
    /// batch alike: one law in every mode.
    pub imagery_fade: Micros,
    /// How much longer than [`Self::imagery_fade`] the drape under a fade
    /// is kept: the lag between a step and the consumer's first draw of it,
    /// which the consumer's own clock starts the fade from. A consumer that
    /// lags by no more than this has finished its fade when the drape under
    /// it goes. 100 ms by default.
    pub imagery_fade_lag: Micros,
    /// What the crossfade's weight follows: the clock, or the camera. The
    /// clock by default, interactive and batch alike; handed to the
    /// consumer with the draw set
    /// ([`DrawSet::fade_driver`](crate::DrawSet::fade_driver)).
    pub imagery_fade_driver: FadeDriver,
    /// Which changes of picture start a fade, and how many a mesh may be
    /// in at a time: by default only a sharper picture landing late on a
    /// camera at rest, one at a time ([`FadeStart::DEFAULT`]).
    /// [`FadeStart::EVERY_CHANGE`] is the crossfade of before the rule.
    pub imagery_fade_start: FadeStart,
}

impl BudgetConfig {
    /// A viewer's budget for `gpu` bytes in total.
    ///
    /// The scene is one pool (D-A3, decided 2026-10-20; 3D Tiles joined it
    /// 2026-11-02): terrain, imagery and 3D Tiles share it, the split
    /// following the view, and no class has a share of the device of its
    /// own. The pool is trimmed to 70 % of 82 % of the device, with 15 % of
    /// that over it for what is on screen — the ground's numbers of before,
    /// so a globe alone decides as it did — and never crosses 97 %: the
    /// 15 % 3D Tiles kept apart is the scene's headroom, for whichever class
    /// the view needs it. Within it terrain keeps between 25 % and 60 % (of
    /// the 82 %), imagery between 40 % and 75 %, 3D Tiles from nothing to
    /// what the ground's floors leave (35 %): the ground's floors hold only
    /// when it is contested. The procedural sea shares the pool from
    /// nothing to [`SeaShare::DEFAULT`]'s ceiling of the ground's figure: an
    /// optional class holds no floor. Overlays keep 3 % of their own. Every
    /// other number is a first proposal (decision D5), tuned per profile
    /// from simulated curves.
    pub fn interactive(gpu: Bytes) -> Self {
        Self::interactive_with_sea(gpu, SeaShare::DEFAULT)
    }

    /// [`Self::interactive`], the sea's ceiling as `sea` says.
    pub fn interactive_with_sea(gpu: Bytes, sea: SeaShare) -> Self {
        let share = |pct: u64| gpu.scaled(pct, 100);
        // What the targets are measured on: the ground's pool of before.
        let ground = share(82);
        let mut members = PerClass::splat(false);
        members[Class::TerrainMesh] = true;
        members[Class::Tiles3dMesh] = true;
        members[Class::Drape] = true;
        members[Class::Sea] = true;
        let mut floor_percent = PerClass::splat(0u8);
        floor_percent[Class::TerrainMesh] = 25;
        floor_percent[Class::Drape] = 40;
        let pool = Pool {
            members,
            target: ground.scaled(70, 100),
            overflow: ground.scaled(15, 100),
            hard_limit: share(97),
            floor_percent,
        };
        // The members' own limits are their ceilings.
        let hard_limit = PerClass([
            ground.scaled(60, 100),
            ground.scaled(35, 100),
            ground.scaled(75, 100),
            share(3),
            ground.scaled(u64::from(sea.ceiling_percent), 100),
        ]);
        BudgetConfig {
            policy: Policy::Interactive,
            target: PerClass::from_fn(|c| hard_limit[c].scaled(70, 100)),
            overflow: PerClass::from_fn(|c| hard_limit[c].scaled(15, 100)),
            hard_limit,
            hard_reserve_percent: 15,
            decoded_target: gpu.scaled(1, 4),
            // A specification overrides each (`in_flight_<class>=`). The
            // decoded room bounds the present need's starts under them
            // (`engine::loads`), so a quota is a ceiling, not a load.
            max_in_flight: PerClass([
                16,  // terrain meshes: more crowd out drapes (simulator, 2026-12-04)
                16,  // 3D Tiles content: as the terrain's, apart from the ground
                128, // drapes: 16 left fast moves blurred; the decoded room bounds it
                4,   // overlays: no resource of the class is loaded today
                4,   // seas: GPU derivations from a drape, no download; optional
            ]),
            max_local_reads: 8,
            swap_looks_per_step: 64,
            request_heap: 256,
            upload_bytes_per_frame: Bytes::mib(8),
            encode_blocks_per_step: 3 * 5_463,
            delivery_credit: Bytes::mib(32),
            load_timeout: Micros::from_secs(4),
            relax: Relaxation {
                up_per_second: 1_000,
                down_per_second: 250,
                max_scale: 8_000,
            },
            pressure: PressureFractions {
                warning_percent: 50,
                critical_percent: 25,
                background_percent: 0,
            },
            pinned_level: Some(2),
            imagery_over_terrain_cap: 3,
            max_drape_side: 2_048,
            imagery_tile_px: 256,
            failure: FailurePolicy::RetryBackoff {
                first: Micros::from_millis(500),
                max: Micros::from_secs(30),
            },
            origin: OriginBackoff::DEFAULT,
            sea_yield: SeaYield::DEFAULT,
            sea_preload: SeaPreload::DEFAULT,
            age_full: Micros::from_secs(2),
            pool,
            reserved: PerClass::splat(Bytes::ZERO),
            decoded_reserved: Bytes::ZERO,
            frame_reserved: Bytes::ZERO,
            imagery_fade: IMAGERY_FADE,
            imagery_fade_lag: IMAGERY_FADE_LAG,
            imagery_fade_driver: FadeDriver::DEFAULT,
            imagery_fade_start: FadeStart::DEFAULT,
        }
    }

    /// A film's or a bake's budget: unbounded, exact, never cancelling.
    pub fn batch() -> Self {
        BudgetConfig {
            policy: Policy::Batch,
            target: PerClass::splat(Bytes::MAX),
            overflow: PerClass::splat(Bytes::ZERO),
            hard_limit: PerClass::splat(Bytes::MAX),
            hard_reserve_percent: 0,
            decoded_target: Bytes::MAX,
            // A film waits on nothing a person sees: the ground's waves
            // within the native client's connections per host (`tuile-bake`'s
            // fetch wave test). A specification overrides each
            // (`in_flight_<class>=`).
            max_in_flight: PerClass([
                64, // terrain meshes: four times the viewer's
                32, // 3D Tiles content: twice the viewer's
                64, // drapes: as their meshes
                8,  // overlays: no resource of the class is loaded today
                8,  // seas: GPU derivations, no download
            ]),
            max_local_reads: 32,
            swap_looks_per_step: 64,
            request_heap: 4_096,
            upload_bytes_per_frame: Bytes::MAX,
            encode_blocks_per_step: u64::MAX,
            delivery_credit: Bytes::MAX,
            load_timeout: Micros::from_secs(120),
            relax: Relaxation {
                up_per_second: 0,
                down_per_second: 0,
                max_scale: 1_000,
            },
            pressure: PressureFractions {
                warning_percent: 100,
                critical_percent: 100,
                background_percent: 100,
            },
            pinned_level: Some(2),
            imagery_over_terrain_cap: 3,
            max_drape_side: 2_048,
            imagery_tile_px: 256,
            failure: FailurePolicy::EndSession,
            origin: OriginBackoff::DEFAULT,
            sea_yield: SeaYield::DEFAULT,
            sea_preload: SeaPreload::DEFAULT,
            age_full: Micros::from_secs(2),
            pool: Pool::NONE,
            reserved: PerClass::splat(Bytes::ZERO),
            decoded_reserved: Bytes::ZERO,
            frame_reserved: Bytes::ZERO,
            imagery_fade: IMAGERY_FADE,
            imagery_fade_lag: IMAGERY_FADE_LAG,
            imagery_fade_driver: FadeDriver::DEFAULT,
            imagery_fade_start: FadeStart::DEFAULT,
        }
    }

    /// The most levels a drape may climb above its terrain: the configured
    /// cap, and no more than the largest drape side allows.
    pub fn imagery_cap(&self) -> u32 {
        let mut fit = 0;
        while fit < 16
            && u64::from(self.imagery_tile_px) << (fit + 1) <= u64::from(self.max_drape_side)
        {
            fit += 1;
        }
        self.imagery_over_terrain_cap.min(fit)
    }

    /// Checks the numbers are coherent.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.request_heap == 0 {
            return Err(ConfigError::ZeroRequestHeap);
        }
        for c in Class::ALL {
            if self.max_in_flight[c] == 0 {
                return Err(ConfigError::ZeroQuota(c));
            }
            if self.hard_limit[c] < self.target[c] {
                return Err(ConfigError::HardBelowTarget(c));
            }
            if self.reserved[c] > self.hard_limit[c] {
                return Err(ConfigError::Reserved(c));
            }
        }
        if self.frame_reserved > self.pool.hard_limit {
            return Err(ConfigError::FrameReserved);
        }
        if self.hard_reserve_percent > 50 {
            return Err(ConfigError::Reserve(self.hard_reserve_percent));
        }
        if self.imagery_tile_px == 0 || self.max_drape_side < self.imagery_tile_px {
            return Err(ConfigError::DrapeSide);
        }
        if self.relax.max_scale < 1_000 {
            return Err(ConfigError::RelaxCeiling(self.relax.max_scale));
        }
        if let FailurePolicy::RetryBackoff { first, max } = self.failure {
            if first > max || first == Micros::ZERO {
                return Err(ConfigError::Backoff);
            }
        }
        if !self.origin.is_valid() {
            return Err(ConfigError::OriginBackoff);
        }
        if !self.sea_yield.is_valid() {
            return Err(ConfigError::SeaYield);
        }
        if !self.imagery_fade_start.is_valid() {
            return Err(ConfigError::FadeStart);
        }
        if self.policy == Policy::Batch && self.failure != FailurePolicy::EndSession {
            return Err(ConfigError::BatchMustEndOnFailure);
        }
        let p = &self.pool;
        if Class::ALL.iter().any(|c| p.members[*c]) {
            let floors: u32 = Class::ALL
                .iter()
                .filter(|c| p.members[**c])
                .map(|c| u32::from(p.floor_percent[*c]))
                .sum();
            if p.hard_limit < p.target || floors > 100 {
                return Err(ConfigError::Pool);
            }
        }
        Ok(())
    }
}
