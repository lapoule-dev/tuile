// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The vocabulary of the budget: classes, bytes, time, generations, resource
//! identities and the platform signals.
//!
//! Everything here is an integer. Floats enter the budget only through
//! [`Need`](super::Need) and are quantised once, at the boundary, so no
//! ordering decision ever compares two floats.

use std::ops::{Index, IndexMut};

pub use crate::tile_id::TileId;

/// A kind of GPU resource, each with its own target, overflow and request
/// quota, so that one class cannot starve another (a 3D Tiles fly-over cannot
/// eat the ground's imagery).
///
/// Deliberately exhaustive: [`PerClass`] is a fixed array indexed by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// A terrain tile's mesh (vertex and index buffers, uniform, CPU copy).
    TerrainMesh,
    /// A 3D Tiles content mesh.
    Tiles3dMesh,
    /// A terrain tile's imagery at one level: the mosaic texture draped on it.
    Drape,
    /// Any other overlay texture.
    Overlay,
    /// A drape's procedural sea: the textures derived on the GPU from the
    /// drape and its tile's water mask. Optional: the ground is whole
    /// without it, so it is the first to go when the device struggles.
    Sea,
}

// Decision D3 (spec §10): no class for stand-ins. A wanted tile that is not
// drawable is shown by the draw set's roles — `Role::Fallback` (coarser
// ground under it) and `Role::Held` (finer ground kept on a zoom-out).

impl Class {
    /// Every class, in index order.
    pub const ALL: [Class; 5] = [
        Class::TerrainMesh,
        Class::Tiles3dMesh,
        Class::Drape,
        Class::Overlay,
        Class::Sea,
    ];

    /// Whether it lies on the globe — a terrain mesh, a drape, an overlay —
    /// rather than standing on it or over it as a 3D Tiles mesh does. The
    /// floor ([`BudgetConfig::pinned_level`](super::BudgetConfig::pinned_level))
    /// and the coarse ground drawn first while ground is lost (P1.1) are the
    /// ground's: a tileset's coarsest tiles are no floor, and a tileset's
    /// tile not yet drawn holds no ground back. Nor is a sea ground: it is
    /// [optional](Self::is_optional), so it is no floor and no ground waits
    /// for it.
    pub const fn is_ground(self) -> bool {
        !matches!(self, Class::Tiles3dMesh | Class::Sea)
    }

    /// Whether the scene is whole without it: a resource of an optional
    /// class adds to what is drawn and never stands for anything, so its
    /// absence is no hole. It is the first shed when the device struggles,
    /// and its bytes never coarsen the level of detail of the others.
    pub const fn is_optional(self) -> bool {
        matches!(self, Class::Sea)
    }

    /// The class's slot in a [`PerClass`].
    pub const fn index(self) -> usize {
        match self {
            Class::TerrainMesh => 0,
            Class::Tiles3dMesh => 1,
            Class::Drape => 2,
            Class::Overlay => 3,
            Class::Sea => 4,
        }
    }
}

/// A length as a `u32`, saturating: `as` would wrap above `u32::MAX` on a
/// 64-bit target and not on wasm32, where a `usize` is 32 bits.
pub(crate) fn sat_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// One value per [`Class`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PerClass<T>(pub [T; 5]);

impl<T: Copy> PerClass<T> {
    /// The same value for every class.
    pub const fn splat(v: T) -> Self {
        PerClass([v; 5])
    }

    /// Builds each class's value from a function of the class.
    pub fn from_fn(mut f: impl FnMut(Class) -> T) -> Self {
        PerClass(Class::ALL.map(&mut f))
    }

    /// Iterates `(class, value)` in class order.
    pub fn iter(&self) -> impl Iterator<Item = (Class, T)> + '_ {
        Class::ALL.iter().map(move |c| (*c, self.0[c.index()]))
    }
}

impl<T> Index<Class> for PerClass<T> {
    type Output = T;
    fn index(&self, c: Class) -> &T {
        &self.0[c.index()]
    }
}

impl<T> IndexMut<Class> for PerClass<T> {
    fn index_mut(&mut self, c: Class) -> &mut T {
        &mut self.0[c.index()]
    }
}

/// A byte count. Arithmetic saturates: a budget never wraps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bytes(pub u64);

impl Bytes {
    /// Zero bytes.
    pub const ZERO: Bytes = Bytes(0);
    /// The unbounded budget of [`Policy::Batch`].
    pub const MAX: Bytes = Bytes(u64::MAX);

    /// `n` KiB.
    pub const fn kib(n: u64) -> Self {
        Bytes(n.saturating_mul(1 << 10))
    }
    /// `n` MiB.
    pub const fn mib(n: u64) -> Self {
        Bytes(n.saturating_mul(1 << 20))
    }
    /// `n` GiB.
    pub const fn gib(n: u64) -> Self {
        Bytes(n.saturating_mul(1 << 30))
    }
    /// Saturating sum.
    pub const fn plus(self, o: Bytes) -> Bytes {
        Bytes(self.0.saturating_add(o.0))
    }
    /// Saturating difference.
    pub const fn minus(self, o: Bytes) -> Bytes {
        Bytes(self.0.saturating_sub(o.0))
    }
    /// `self × num / den`, in 128-bit, saturating; `den == 0` gives `MAX`.
    pub const fn scaled(self, num: u64, den: u64) -> Bytes {
        if den == 0 {
            return Bytes::MAX;
        }
        let v = (self.0 as u128) * (num as u128) / (den as u128);
        if v > u64::MAX as u128 {
            Bytes::MAX
        } else {
            // In range: checked just above (`try_from` is not `const`).
            #[allow(clippy::cast_possible_truncation)]
            Bytes(v as u64)
        }
    }
}

/// A point in time or a duration, in integer microseconds.
///
/// The spec sketches `Seconds`; an integer keeps time out of float rounding,
/// so a decision is a function of its inputs on every platform. Time only
/// ever enters as an input ([`FrameInput::now`](super::FrameInput)): the
/// budget never reads a clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Micros(pub u64);

impl Micros {
    /// The origin, or a zero duration.
    pub const ZERO: Micros = Micros(0);
    /// "Never": a deadline that does not come.
    pub const NEVER: Micros = Micros(u64::MAX);

    /// `ms` milliseconds.
    pub const fn from_millis(ms: u64) -> Self {
        Micros(ms.saturating_mul(1_000))
    }
    /// `s` seconds.
    pub const fn from_secs(s: u64) -> Self {
        Micros(s.saturating_mul(1_000_000))
    }
    /// Saturating sum.
    pub const fn plus(self, o: Micros) -> Micros {
        Micros(self.0.saturating_add(o.0))
    }
    /// Saturating difference (`ZERO` if `o` is later).
    pub const fn since(self, o: Micros) -> Micros {
        Micros(self.0.saturating_sub(o.0))
    }
}

/// The generation of one load request. Every result carries the generation of
/// the request that produced it; a result whose generation is not the current
/// one is stale and is discarded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(pub u64);

/// An imagery layer: one source draped over the ground. Layers stack in
/// their order, 0 at the bottom (the base imagery), upper ground layers
/// above (the night lights): ground, not the host's overlays.
///
/// A layer with [`LayerId::SUBSTITUTE`] set is the **substitute** of the
/// layer without it: the same ground from another source, worn in its place
/// where a fallback rule says so ([`crate::fallback`]). The two are one
/// family: a substitute sorts right after its base layer, so the stacking
/// of the upper layers is untouched, and a tile waiting for one is dressed
/// by the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LayerId(pub u16);

impl LayerId {
    /// The bit that marks a substitute layer.
    pub const SUBSTITUTE: u16 = 0x8000;

    /// This layer's substitute.
    pub const fn substitute(self) -> LayerId {
        LayerId(self.0 | Self::SUBSTITUTE)
    }

    /// The layer this one stands for: itself, for a base layer.
    pub const fn base(self) -> LayerId {
        LayerId(self.0 & !Self::SUBSTITUTE)
    }

    /// Whether this is a substitute layer.
    pub const fn is_substitute(self) -> bool {
        self.0 & Self::SUBSTITUTE != 0
    }

    /// The other layer of its family: the substitute of a base layer, the
    /// base of a substitute.
    pub const fn sibling(self) -> LayerId {
        LayerId(self.0 ^ Self::SUBSTITUTE)
    }

    /// The stacking key: the base layer, then the substitute after it.
    const fn key(self) -> (u16, bool) {
        (self.0 & !Self::SUBSTITUTE, self.is_substitute())
    }
}

impl PartialOrd for LayerId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

// By family: a layer, then its substitute, then the next layer. For layers
// without the bit — every session without a fallback rule — the order is
// the numbers', as it always was.
impl Ord for LayerId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// What the budget manages: a tile's mesh, a tile's drape — its imagery
/// of one layer at one level (D-A4) — or a drape's sea. Requests, the
/// ledger and evictions are all keyed by it; the derived order is the final
/// tie-break of every decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResourceId {
    /// The tile's geometry.
    Mesh(TileId),
    /// The tile's imagery mosaic of one layer at one imagery level.
    Drape {
        /// The tile it drapes.
        tile: TileId,
        /// Its layer.
        layer: LayerId,
        /// Its imagery level.
        level: u32,
    },
    /// The procedural sea derived on the GPU from one drape and its tile's
    /// water mask ([`Class::Sea`]): named by that drape's tile, layer and
    /// level. Last, so the variants of before keep their order and their
    /// place in the digest.
    Sea {
        /// The tile of the drape it is derived from.
        tile: TileId,
        /// The drape's layer.
        layer: LayerId,
        /// The drape's imagery level.
        level: u32,
    },
}

impl ResourceId {
    /// A tile's drape of `layer` at `level`.
    pub const fn drape(tile: TileId, layer: LayerId, level: u32) -> Self {
        ResourceId::Drape { tile, layer, level }
    }

    /// The sea derived from `drape`; `None` for what is not a drape.
    pub const fn sea_of(drape: ResourceId) -> Option<Self> {
        match drape {
            ResourceId::Drape { tile, layer, level } => {
                Some(ResourceId::Sea { tile, layer, level })
            }
            ResourceId::Mesh(_) | ResourceId::Sea { .. } => None,
        }
    }

    /// The drape a sea is derived from; `None` for what is not a sea.
    pub const fn sea_drape(self) -> Option<Self> {
        match self {
            ResourceId::Sea { tile, layer, level } => {
                Some(ResourceId::Drape { tile, layer, level })
            }
            ResourceId::Mesh(_) | ResourceId::Drape { .. } => None,
        }
    }

    /// The tile this resource belongs to.
    pub const fn tile(self) -> TileId {
        match self {
            ResourceId::Mesh(t)
            | ResourceId::Drape { tile: t, .. }
            | ResourceId::Sea { tile: t, .. } => t,
        }
    }

    /// The greatest resource of tile `t`, whatever its kind: every resource
    /// of `t` lies between [`ResourceId::Mesh`]`(t)` and it. A range over
    /// one tile's resources, in a map ordered by tile first, ends here, so a
    /// kind of resource added after the drapes falls in the range without
    /// touching its readers.
    pub const fn last_of(t: TileId) -> Self {
        ResourceId::Sea {
            tile: t,
            layer: LayerId(u16::MAX),
            level: u32::MAX,
        }
    }

    /// The layer whose content epoch the resource follows: a drape's own,
    /// a sea's drape's (new imagery is a new sea); `None` for a mesh.
    pub const fn epoch_layer(self) -> Option<LayerId> {
        match self {
            ResourceId::Mesh(_) => None,
            ResourceId::Drape { layer, .. } | ResourceId::Sea { layer, .. } => Some(layer),
        }
    }

    /// A drape's layer; `None` for a mesh, and for a sea: a sea is no
    /// layer's imagery, its drape's layer is in [`Self::sea_drape`].
    pub const fn layer(self) -> Option<LayerId> {
        match self {
            ResourceId::Mesh(_) | ResourceId::Sea { .. } => None,
            ResourceId::Drape { layer, .. } => Some(layer),
        }
    }
}

/// What the host draws of the optional layers ([`Class::is_optional`]): a
/// host that draws none wants none, and is sent none. Nothing by default.
/// Non-exhaustive: the layers to come take their place here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Draws {
    /// The procedural sea ([`Class::Sea`]).
    pub sea: bool,
}

impl Draws {
    /// No optional layer.
    pub const NONE: Draws = Draws { sea: false };

    /// `self`, drawing the sea or not.
    pub const fn with_sea(mut self, sea: bool) -> Self {
        self.sea = sea;
        self
    }
}

/// How the budget behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Policy {
    /// Viewers: bounded targets, visible-only overflow, LOD relaxation,
    /// cancellation of what left the need in exchange for what the need
    /// waits on, retry with backoff.
    Interactive,
    /// Films and bakes: unbounded targets, nothing needed is ever evicted, a
    /// frame is drawn only when complete, no relaxation, no cancellation of
    /// needed work, a failure ends the session.
    Batch,
}

/// The platform's memory signal (iOS memory warnings, background).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pressure {
    /// No signal.
    #[default]
    Normal,
    /// A memory warning: targets shrink.
    Warning,
    /// A repeated or critical warning: targets shrink further.
    Critical,
    /// The app is in the background: keep only the floor and what is drawn.
    Background,
}

/// The platform's thermal state (`ProcessInfo.thermalState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Thermal {
    /// Cool.
    #[default]
    Nominal,
    /// Warm, no action.
    Fair,
    /// Hot: uploads and requests slow down, the LOD coarsens.
    Serious,
    /// Very hot: more of the same.
    Critical,
}

crate::labelled::labelled! {
    /// Why a load failed.
    pub enum Failure {
        /// Worth retrying (timeout, 5xx, connection reset).
        Transient => "transient",
        /// Not worth retrying soon (404, undecodable payload).
        Permanent => "permanent",
        /// Nobody said that it failed: it is only not here yet. Retried as a
        /// transient failure is.
        UnderWay => "under_way",
    }
}
