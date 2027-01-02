// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod dated;
pub mod jobs;
mod provenance;
pub mod reach;
pub mod renew;
mod store_log;
mod switch;

pub use dated::{Acquisition, Dated, DatedImagery};
pub use provenance::{digest, ImagerySet, Provenance, TerrainOrigin};
pub use reach::{DeferredImagery, DeferredTerrain, Memory, Patience};
// Where a globe's tiles come from is a source's contract, not the globe's.
pub use switch::SwitchableImagery;
pub use tuile_contracts::sources::{credit_line, Credit, Held, Sources, TilesetSource};

use async_trait::async_trait;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tuile_core::budget::{LayerId, LayerReach, Presence, ResourceId};
use tuile_core::content::{DecodedTexture, DrapeContent};
use tuile_core::fetch::FetchError;
use tuile_core::geo::WGS84_A;
use tuile_core::offload::{self, Offload};
use tuile_core::raster::{self, GeoRect, ImageryCoord, ImageryProvider, RasterError};
use tuile_core::source::{DrapeReach, LoadError, Loaded, TileId, TileLoader, TileTree};
use tuile_terrain::{
    to_ground_with, Availability, AvailabilityRange, GeographicTilingScheme, LayerJson,
    TerrainHeights, TerrainSource, TerrainTree, TileCoord,
};

/// How coarse the guaranteed bottom layer is.
///
/// Level 4 is 256 tiles for the whole planet at most — and in practice a
/// handful resident, since one tile spans a region and is shared by every
/// terrain tile inside it. That is what makes it a floor worth having: it is
/// the level that is *always* there, because nothing evicts it and everything
/// wants it.
///
/// It must not be deeper than the level the host pins and preloads, or the
/// guarantee is a promise about tiles nothing keeps: the floor would name a
/// level-5 tile that the GPU never held and that eviction is free to drop, and
/// the ground under it would be bare exactly when the fallback was needed.
/// `tuile-wgpu-viewer`'s `TUILE_PIN_LEVEL` defaults to 4 to match.
///
/// Deeper would also be sharper and would defeat the purpose — a level-17
/// stand-in is as likely to be missing as the level-18 tile it stands in for.
const FLOOR_LEVEL: u32 = 4;

/// The recursive upsample walk's return type, with `Send` where `Send` exists.
///
/// `terrain_mesh` recurses onto its parent, so it must name its own future
/// rather than be an `async fn`. Naming it means restating the auto-traits by
/// hand, and the honest restatement differs by target: natively the future
/// crosses to whatever thread polls the server and must be `Send`; in a browser
/// there is one thread, [`TerrainSource`] is declared `?Send` there, and
/// demanding `Send` here would make this crate uncompilable for wasm — which it
/// was, for exactly this line.
#[cfg(not(target_arch = "wasm32"))]
type MeshFuture<'a> = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<Arc<tuile_terrain::QuantizedMesh>, LoadError>>
            + Send
            + 'a,
    >,
>;

#[cfg(target_arch = "wasm32")]
type MeshFuture<'a> = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<Arc<tuile_terrain::QuantizedMesh>, LoadError>> + 'a,
    >,
>;

impl GlobeOptions {
    /// These options with the consumer's imagery compression: one choice,
    /// resolved against its own device into both
    /// [`imagery_plan`](Self::imagery_plan) (JPEG/PNG tiles, encoded at load)
    /// and [`stored_imagery`](Self::stored_imagery) (tiles stored already
    /// compressed, transcoded only), so the two cannot disagree.
    ///
    /// Not calling it is [`ImageryCompression::Off`](tuile_core::texels::ImageryCompression::Off):
    /// RGBA8 everywhere.
    pub fn with_imagery_compression(
        mut self,
        choice: tuile_core::texels::ImageryCompression,
        caps: tuile_core::texels::GpuTextureCaps,
    ) -> Self {
        self.imagery_plan = ImageryPlanHandle::new(choice.plan(caps));
        self.stored_imagery = choice.stored(caps);
        self
    }

    /// Which coarse tile goes under a drape.
    ///
    /// The choice lives here, on the options, rather than inline at the one
    /// call site — so it can be exercised on its own. Testing `fixed_floor`
    /// and `coarse_floor` separately proves each does what it says and proves
    /// nothing about which one a bulk render gets, and that dispatch is the
    /// whole of the behaviour.
    fn floor_under(
        &self,
        scheme: &raster::TilingScheme,
        rect: &GeoRect,
        cache: &Mutex<ImageryCache>,
    ) -> ImageryCoord {
        if self.deterministic_floor {
            fixed_floor(scheme, rect)
        } else {
            coarse_floor(scheme, rect, cache)
        }
    }
}

/// The floor a rectangle always gets, whatever any cache holds.
///
/// A pure function of the geometry, which is the whole point: see
/// [`GlobeOptions::deterministic_floor`].
fn fixed_floor(scheme: &raster::TilingScheme, rect: &GeoRect) -> ImageryCoord {
    let deepest = scheme.containing_tile(rect);
    let level = FLOOR_LEVEL.max(scheme.minimum_level).min(deepest.level);
    let up = deepest.level - level;
    ImageryCoord {
        level,
        x: deepest.x >> up,
        y: deepest.y >> up,
    }
}

/// The tile to lay underneath the sharp mosaic: the closest ancestor already
/// decoded, or the guaranteed floor if none is.
///
/// A fixed level would be the simple answer and it wastes what is already in
/// hand. Descending to level 18 leaves every level on the way down in the cache;
/// pulling back and covering the ground with level 5 — 4.9 km per texel — when
/// level 12 is sitting right there is gratuitous blur, and blur that lasts for
/// as long as the network takes.
///
/// So the walk starts at the deepest tile that covers the rectangle whole and
/// climbs until it finds one that is decoded, stopping at [`FLOOR_LEVEL`],
/// which is pinned and therefore always there. As sharp as what is available,
/// never sharper, and never nothing. This is what the reference implementation
/// does when a tile's own imagery has not arrived — it walks up to the closest
/// ready ancestor rather than to a level chosen in advance.
fn coarse_floor(
    scheme: &raster::TilingScheme,
    rect: &GeoRect,
    decoded: &Mutex<ImageryCache>,
) -> ImageryCoord {
    let deepest = scheme.containing_tile(rect);
    let floor = FLOOR_LEVEL.max(scheme.minimum_level).min(deepest.level);
    let ancestor = |level: u32| {
        let up = deepest.level - level;
        ImageryCoord {
            level,
            x: deepest.x >> up,
            y: deepest.y >> up,
        }
    };
    // Deepest first: the sharpest ancestor that is already in hand wins.
    if let Ok(cache) = decoded.lock() {
        for level in (floor..=deepest.level).rev() {
            let candidate = ancestor(level);
            if cache.has(&candidate) {
                return candidate;
            }
        }
    }
    // Nothing cached on the way up. The floor is pinned in the server's
    // residency, so asking for it is the request most likely to be free.
    ancestor(floor)
}

/// The imagery tile one level up that covers `c`.
fn parent_of(c: ImageryCoord) -> ImageryCoord {
    ImageryCoord {
        level: c.level - 1,
        x: c.x / 2,
        y: c.y / 2,
    }
}

/// What shows under a mosaic wherever no layer reaches.
///
/// A muted slate, close to deep water and to ground in shadow — the two things
/// most of a globe is.
const UNCOVERED_GROUND: [f32; 4] = [0.16, 0.20, 0.24, 1.0];

/// Extends the top and bottom rows of an imagery grid to the poles.
///
/// Web Mercator stops at ±85°: the projection has no tile for the caps, and it
/// never will, because the projection sends them to infinity. Terrain does not
/// stop there. So a geometry tile reaching past the limit had fragments that
/// fell outside *every* layer's coverage, kept the material's base colour, and
/// showed as a white disc centred on the pole with its edge exactly at 85° — one
/// of the more legible bugs to come out of a render.
///
/// The answer is the edge row of imagery, the best data there is up there,
/// standing for everything beyond it. This widens the *coverage* only: the
/// rectangle the layer answers for reaches the pole, and nothing else. The
/// texture is still placed by the tile's true rectangle, which ends at the
/// limit, so a fragment past it reads a texture coordinate past the edge and
/// the clamping sampler hands it the edge row — the row at the limit's own
/// latitude, the same row at every level, prolonged to the pole along each
/// meridian.
///
/// Widening the rectangle the texture is *placed* by instead stretches the
/// whole row to the pole, by a factor that grows with the level — one level's
/// top row is a few hundredths of a degree tall, another's twenty degrees —
/// and a cap drawn at several levels showed the same coast at several scales,
/// in rings.
fn to_the_pole(mut rect: GeoRect, coord: ImageryCoord, rows: u64) -> GeoRect {
    use std::f64::consts::FRAC_PI_2;
    if coord.y == 0 {
        rect.north = FRAC_PI_2;
    }
    if coord.y + 1 >= rows {
        rect.south = -FRAC_PI_2;
    }
    rect
}

/// Imagery tile `coord` of a grid `rows` tall, its pixels spanning `own` — its
/// true rectangle — placed over the geometry tile `tile`: placed by `own`, and
/// covering, past the limit of the grid's first or last row, all the way to
/// the pole ([`to_the_pole`]).
fn placed_to_the_pole(
    coord: ImageryCoord,
    texture: Arc<DecodedTexture>,
    tile: &GeoRect,
    own: &GeoRect,
    rows: u64,
) -> raster::ImageryLayer {
    let mut reach = to_the_pole(*own, coord, rows);
    // The geometry grid states its pole as it computes it, an ULP or so off
    // π/2: reaching the tile's own polar edge leaves no sliver between the
    // two, and `placed` then reaches past it.
    if coord.y == 0 {
        reach.north = reach.north.max(tile.north);
    }
    if coord.y + 1 >= rows {
        reach.south = reach.south.min(tile.south);
    }
    let coverage = raster::ImageryLayer::placed(coord, Arc::clone(&texture), tile, &reach).coverage;
    raster::ImageryLayer::substituted(coord, texture, tile, own, coverage)
}

/// Shared, host-declared count of imagery layers one drape may carry.
///
/// A handle rather than a number for a reason of ordering, not of taste: the
/// answer belongs to the renderer — how many textures it will bind in one draw,
/// which a wgpu backend reads off the device and a WebGL2 one off its context —
/// and the loader is usually built **before** there is a window to have a device
/// in. The viewer builds its stream, then its surface, then its GPU; asking the
/// loader to know at construction time would mean either creating the device
/// twice or writing the number down, and writing it down is what this replaces.
///
/// Until the host says otherwise it reads [`raster::MIN_IMAGERY_SLOTS`], the
/// fewest a drape can be correct with — so a host that never speaks gets coarse
/// ground rather than layers nothing samples.
#[derive(Clone)]
pub struct LayerBudget(Arc<std::sync::atomic::AtomicU32>);

impl Default for LayerBudget {
    fn default() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicU32::new(
            raster::MIN_IMAGERY_SLOTS,
        )))
    }
}

impl std::fmt::Debug for LayerBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LayerBudget({})", self.get())
    }
}

impl LayerBudget {
    /// Declares how many imagery textures one draw will bind. Call once, as soon
    /// as the renderer exists.
    ///
    /// Clamped through [`raster::imagery_slots`] rather than taken as given: the
    /// floor is what a 3×3 drape needs to be correct and the ceiling is what the
    /// per-fragment fetch cost allows, and neither is the host's to overrule.
    /// The argument is therefore what the *device reported*, not a budget the
    /// host already computed.
    pub fn set_from_device(&self, max_sampled_textures_per_stage: u32) {
        self.set_from_device_capped(max_sampled_textures_per_stage, raster::USEFUL_IMAGERY_SLOTS);
    }

    /// [`Self::set_from_device`] under the host's own ceiling
    /// ([`raster::imagery_slots_capped`]): the number the renderer's shader
    /// was built for (`GpuContext::with_slot_ceiling`), so the loader asks for
    /// drapes of the width the shader reads. A phone passes
    /// [`raster::MIN_IMAGERY_SLOTS`]; the floor holds whatever is asked.
    pub fn set_from_device_capped(&self, max_sampled_textures_per_stage: u32, ceiling: u32) {
        self.0.store(
            raster::imagery_slots_capped(max_sampled_textures_per_stage, ceiling),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Declares that a drape may carry as many layers as its mosaic needs.
    ///
    /// For consumers that COMPOSE on the CPU (the bake path behind the Hydra
    /// boundary): there is no per-fragment fetch there, so the 5×5 shading
    /// ceiling that [`LayerBudget::set_from_device`] enforces would only
    /// coarsen the mosaic back — measured as an exposure checkerboard, one
    /// imagery level per terrain level. A GPU viewer must never call this:
    /// its ceiling is a real per-fragment cost.
    pub fn set_unbounded(&self) {
        self.0.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn get(&self) -> u32 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// A small FIFO memo of decoded terrain meshes.
///
/// It exists for the upsample chain. A tile past the source's data is built from
/// its **immediate parent's** mesh, one level at a time — which is what the
/// reference implementation does, and the only affordable way: rebuilding each
/// descendant from a distant ancestor re-clips that ancestor's whole mesh once
/// per tile, which is quadratic in the gap and pinned a core at a hundred
/// percent over ten levels.
///
/// With each rung remembered, a chain is walked once and a tile's siblings find
/// their shared parent already built. Without this, "start from the real data
/// and come back down" is exactly the quadratic thing again.
struct MeshCache {
    map: HashMap<TileCoord, Arc<tuile_terrain::QuantizedMesh>>,
    order: VecDeque<TileCoord>,
    cap: usize,
}

impl MeshCache {
    fn new(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap,
        }
    }

    fn get(&self, c: TileCoord) -> Option<Arc<tuile_terrain::QuantizedMesh>> {
        self.map.get(&c).map(Arc::clone)
    }

    /// Keeps `mesh` for `c`; `changed` hears of `c` when it is new here
    /// (kept), and of each tile let go to make room.
    fn put(
        &mut self,
        c: TileCoord,
        mesh: Arc<tuile_terrain::QuantizedMesh>,
        changed: &mut dyn FnMut(TileCoord, store_log::Way),
    ) {
        if self.map.insert(c, mesh).is_none() {
            changed(c, store_log::Way::Kept);
            self.order.push_back(c);
            while self.order.len() > self.cap {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                    changed(old, store_log::Way::LetGo);
                }
            }
        }
    }
}

/// A small FIFO cache of decoded, reprojected imagery tiles, so the many
/// terrain tiles that share one imagery tile neither re-decode nor re-resample
/// it. (The network cache — disk, in-memory — belongs to the injected provider.)
///
/// It holds `Arc`s and hands out `Arc`s: an entry evicted here is still alive
/// for as long as a loaded terrain tile references it, so eviction bounds how
/// long a tile is remembered, never whether one is still valid.
struct ImageryCache {
    map: HashMap<ImageryCoord, Arc<DecodedTexture>>,
    order: VecDeque<ImageryCoord>,
    cap: usize,
    /// The provider's [`generation`](ImageryProvider::generation) everything
    /// in `map` was fetched under. A coord names a different picture on each
    /// side of a switch of imagery, so the cache belongs to one generation at
    /// a time — see [`ImageryCache::turn_to`].
    generation: u64,
}

impl ImageryCache {
    fn new(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap,
            generation: 0,
        }
    }

    /// Makes this the cache of `generation`, forgetting every tile of any
    /// other: whether it did.
    ///
    /// Forgetting is safe and it is not what takes the old picture off the
    /// screen: the cache hands out `Arc`s, so every drape already built keeps
    /// the textures it names for as long as its tile is resident. What is
    /// forgotten is only the *lookup*, which from here on would answer the
    /// new imagery's question with the old imagery's tile.
    fn turn_to(&mut self, generation: u64) -> bool {
        if self.generation == generation {
            return false;
        }
        self.map.clear();
        self.order.clear();
        self.generation = generation;
        true
    }

    /// Whether this tile is already decoded, without taking a reference.
    fn has(&self, c: &ImageryCoord) -> bool {
        self.map.contains_key(c)
    }

    fn get(&self, c: &ImageryCoord) -> Option<Arc<DecodedTexture>> {
        self.map.get(c).map(Arc::clone)
    }

    /// Keeps `tex` for `c`; `changed` hears of `c` when it is new here
    /// (kept), and of each tile let go to make room.
    fn put(
        &mut self,
        c: ImageryCoord,
        tex: Arc<DecodedTexture>,
        changed: &mut dyn FnMut(ImageryCoord, store_log::Way),
    ) {
        if self.map.insert(c, tex).is_none() {
            changed(c, store_log::Way::Kept);
            self.order.push_back(c);
            while self.order.len() > self.cap {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                    changed(old, store_log::Way::LetGo);
                }
            }
        }
    }
}

/// Tuning for [`globe`].
///
/// Caching is deliberately absent here. A terrain source and an imagery
/// provider each cache their own bytes (`tuile_terrain::CachedTerrain`,
/// `tuile_core::raster::CachedImagery`), which is where the bytes and their
/// stated lifetimes actually are — this crate composes what the host hands it
/// and adds no tier of its own.
///
/// Its default is the interactive contract: in particular no deterministic
/// floor, for a viewer showing blur it did not have to show is a
/// regression.
#[derive(Debug, Clone)]
pub struct GlobeOptions {
    /// When true, terrain only (no imagery) — the geometry debug view.
    pub no_imagery: bool,
    /// How deep the quadtree may divide, or `None` for "as deep as the imagery
    /// provider goes".
    ///
    /// A ceiling on refinement, not on reach. Set it to see what a shallower
    /// globe would have selected without regenerating anything — and to bound
    /// a diagnostic run whose tile count would otherwise be the source's.
    pub max_level: Option<u32>,
    /// How many imagery layers one drape may carry.
    ///
    /// This is a **consumer** limit and the loader cannot know it: it is how
    /// many textures the renderer will bind in one draw, which a wgpu backend
    /// reads off the device (`GpuContext::imagery_slots`) and a WebGL2 one gets
    /// from its own context. Asking for more than the consumer can bind loses
    /// the extra layers silently — they are packed into a table nothing samples,
    /// and the ground quietly reverts to the coarse layer underneath at exactly
    /// the tiles that straddle worst.
    ///
    /// A handle rather than a number because the renderer usually does not
    /// exist yet when the loader is built — see [`LayerBudget`].
    pub imagery_slots: LayerBudget,
    /// How many draws of a tile a drape may spend its layers on:
    /// [`DEFAULT_IMAGERY_PASSES`] (1) by default, clamped to
    /// `1..=`[`raster::MAX_IMAGERY_PASSES`].
    ///
    /// **This is what a ceiling on the slots does to a mosaic.** One pass: the
    /// mosaic is at most `slots - 1` tiles (the floor takes the last slot), and
    /// where the imagery wanted more the whole mosaic coarsens a level until
    /// it fits — the ground waits at a coarser level instead of drawing, which
    /// is what was measured when passes were first spent on a finer mosaic (24
    /// layers raised to 99: sixteen times the imagery to fetch and upload, a
    /// globe that spent its time waiting). With `n` passes the mosaic may be
    /// `n × slots - 1` tiles and the renderer draws the tile `n` times, the
    /// shader still reading only `slots` fetches a fragment; only the tiles
    /// that need the width pay for the extra draws. Neither leaves ground
    /// bare: the floor layer is always drawn, in the first pass.
    ///
    /// A phone that caps its slots at 9 and wants the 3×3 and 5×5 mosaics of
    /// a desktop sets 3 (27 layers), at the price of three draws of the tiles
    /// that straddle worst.
    pub imagery_draws: u32,
    /// Whether the coarse layer under a drape is chosen by geometry alone.
    ///
    /// **This is the difference between a render that reproduces and one that
    /// does not.** `coarse_floor` normally lays down the sharpest ancestor
    /// that happens to be decoded already, which is right for a viewer — it
    /// spends what is in hand rather than blurring ground it could show. But
    /// "what happens to be decoded" is a function of the order concurrent
    /// loads finished and of what a bounded LRU evicted, so the same tile in
    /// the same frame gets a different floor from one run to the next, the
    /// drape key changes with it, and the composed pixels change.
    ///
    /// Measured, 2026-09-10: two bakes of one scene, one warm cache, identical
    /// settings, selected **exactly the same 80 and 60 tiles** — and 16 of the
    /// 80 came out draped differently. The ground was never in doubt; the
    /// imagery was.
    ///
    /// On, the floor is always the tile's `FLOOR_LEVEL` ancestor: pinned,
    /// therefore always available, and a pure function of the rectangle. It
    /// costs sharpness only where the sharp mosaic has a hole, and a converged
    /// bulk frame has none — so a batch render pays approximately nothing for
    /// being reproducible.
    pub deterministic_floor: bool,
    /// What the consumer already holds, asked **before** any imagery is
    /// requested.
    ///
    /// Given `(tile id, drape identity)` it answers whether the composed drape
    /// is already in hand. When it says yes, the layers are neither downloaded
    /// nor decoded nor reprojected nor composed: the content comes back with no
    /// imagery and [`tuile_core::DecodedTileContent::withheld_drape`] set to
    /// the identity it would have had.
    ///
    /// A camera orbit re-selects nearly the same ground every frame, so on a
    /// long shot this is most of the imagery work. The HTTP cache already
    /// spares the *network* for a second look at the same tile; it does not
    /// spare the JPEG decode, the reprojection to geographic spacing, or the
    /// mosaic compose — which are the expensive halves, and the ones that hold
    /// megabytes while they run.
    ///
    /// Left `None`, nothing changes and nothing is withheld.
    pub held_drape: Option<HeldDrape>,
    /// The size a drape is composed at, which is part of its identity.
    ///
    /// The loader does not compose anything — that happens in the consumer —
    /// but it cannot ask [`GlobeOptions::held_drape`] about an identity without
    /// it. Ignored when `held_drape` is `None`.
    pub composed_at: u32,
    /// Whether the imagery's pixels go unused: the consumer names each
    /// drape's tiles — their coords, placements and digests — and composes
    /// nothing. A bake by reference.
    ///
    /// Then a tile the provider can describe without its bytes
    /// ([`ImageryProvider::fetch_tile_stamp`]) is neither downloaded nor
    /// decoded: it is placed from its coord and the image size the provider
    /// states, and its digest noted from the provider's word. The layer
    /// carries a texture of that size **and no pixels** — nothing may read
    /// them, which is what this option promises. Every drape comes out with
    /// the same layers, placements, digests and composed size as from the
    /// bytes; a tile the provider cannot describe is fetched as always.
    pub imagery_by_stamp: bool,
    /// How the consumer holds the imagery it is handed: its own
    /// [`tuile_core::texels::ImageryCompression`] resolved against its own
    /// device. The default is RGBA8, and nothing here chooses otherwise.
    ///
    /// Read at each decode: a texture decoded under a plan that encodes on the
    /// consumer's GPU comes out RGBA8 marked with the plan's target
    /// ([`tuile_core::content::DecodedTexture::planned`]), so the budget charges it in
    /// that format. A plan that encodes on the CPU leaves it RGBA8 for now:
    /// that encoder runs in the decode job, which does not exist yet.
    ///
    /// A handle, like [`Self::imagery_slots`], because the plan needs the
    /// device and the device comes after the loader — see [`ImageryPlanHandle`].
    pub imagery_plan: ImageryPlanHandle,
    /// What the consumer does with imagery tiles stored already compressed
    /// (KTX 2.0 holding UASTC, BC7 or ASTC 4×4): its own
    /// [`tuile_core::texels::ImageryCompression::stored`] on its own device.
    ///
    /// The default, [`StoredPlan::OFF`](tuile_core::texels::StoredPlan::OFF),
    /// unpacks UASTC to RGBA8 and holds nothing as blocks. A JPEG or PNG
    /// tile ignores it.
    pub stored_imagery: tuile_core::texels::StoredPlan,
    /// The styles of map this host knows, and the greys it shows each in: a
    /// JPEG or PNG tile is given the tone whose marks most of its pixels
    /// have, as it is decoded. A tile with no mark, and one stored already
    /// compressed, is drawn as it came. At most
    /// [`tuile_core::tone::MAX_TONES`], refused where they are stated
    /// ([`tuile_core::tone::Tones::new`]); empty by default, and nothing
    /// changes. Whether a tile is a provider's black "no data" is judged on
    /// the tile as it came, before its tone.
    ///
    /// Marks are exact colours: a JPEG's compression seldom leaves one
    /// exact, so in practice it is maps served as PNG that are toned. Each
    /// tile picks its tone by its own pixels, so two neighbours may be
    /// given different tones and differ at their seam.
    pub tones: tuile_core::tone::Tones,
    /// Whether a terrain tile's normals are decoded and handed over with
    /// its mesh. True by default: a consumer that lights the ground needs
    /// them.
    ///
    /// Off, the oct-encoded normals a source sends are let go as soon as
    /// the tile is decoded, and no mesh carries any
    /// ([`tuile_terrain::to_ground_with`]): twelve bytes a vertex, held as
    /// long as the tile, for a consumer that never lights what it holds — a
    /// bake that names its tiles, whose render decodes their bytes again,
    /// normals and all. What is fetched, and what the tile is named by, is
    /// the same either way.
    pub decode_normals: bool,
    /// The substitute of the imagery layer: another source the loader can
    /// drape a tile from, in the layer's place, when the session's fallback
    /// specification says so. `None` by default: no substitute is ever
    /// asked for, and nothing changes.
    pub substitute: Option<SubstituteImagery>,
    /// The night layer: a source of the lights the ground gives at night,
    /// draped above the imagery as layer [`NIGHT_LAYER`] by the same rule —
    /// each tile at the level the budget gives it — from its own tiles and
    /// its own floor. `None` by default: no night layer is declared, asked
    /// for or counted, and nothing changes.
    pub night: Option<NightImagery>,
    /// How many decoded, reprojected imagery tiles the loader remembers for
    /// the terrain tiles that share them (each lane: the imagery, its
    /// substitute, the night layer). 512 by default: 128 MiB of RGBA8 256-pixel tiles held
    /// outside the budget, which a phone may want smaller.
    pub imagery_cache_tiles: usize,
    /// How many decoded terrain meshes the loader remembers. 512 by default.
    pub mesh_cache_tiles: usize,
    /// How many times its ancestor's stated error a terrain tile not decoded
    /// yet is allowed above and below its ancestor's height range
    /// ([`TerrainTree::with_errors_allowed`]). The tree's default,
    /// [`tuile_terrain::tree::ERRORS_ALLOWED`], unless a host states
    /// otherwise.
    pub terrain_errors_allowed: f64,
}

impl Default for GlobeOptions {
    fn default() -> Self {
        Self {
            no_imagery: false,
            max_level: None,
            imagery_slots: LayerBudget::default(),
            imagery_draws: DEFAULT_IMAGERY_PASSES,
            deterministic_floor: false,
            held_drape: None,
            composed_at: 0,
            imagery_by_stamp: false,
            imagery_plan: ImageryPlanHandle::default(),
            stored_imagery: tuile_core::texels::StoredPlan::default(),
            tones: tuile_core::tone::Tones::default(),
            decode_normals: true,
            substitute: None,
            night: None,
            imagery_cache_tiles: DEFAULT_CACHE_TILES,
            mesh_cache_tiles: DEFAULT_CACHE_TILES,
            terrain_errors_allowed: tuile_terrain::tree::ERRORS_ALLOWED,
        }
    }
}

/// The entries each of the loader's two caches holds unless the host says
/// otherwise ([`GlobeOptions::imagery_cache_tiles`], [`GlobeOptions::mesh_cache_tiles`]).
pub const DEFAULT_CACHE_TILES: usize = 512;

/// The draws of a tile a drape spends its layers on unless the host says
/// otherwise ([`GlobeOptions::imagery_draws`]): one, as it has always been.
pub const DEFAULT_IMAGERY_PASSES: u32 = 1;

impl GlobeOptions {
    /// The most imagery tiles a mosaic may hold, the floor's slot left
    /// out: what one draw binds, times the draws the options allow, less
    /// that one.
    ///
    /// At the default of one draw this is `slots - 1`, as it has always been.
    /// A budget set unbounded ([`LayerBudget::set_unbounded`]) stays
    /// unbounded: the product saturates.
    fn mosaic_layers(&self) -> u32 {
        let draws = self.imagery_draws.clamp(1, raster::MAX_IMAGERY_PASSES);
        self.imagery_slots.get().saturating_mul(draws) - 1
    }

    /// The loader's cache of decoded imagery, sized by these options.
    fn imagery_cache(&self) -> ImageryCache {
        ImageryCache::new(self.imagery_cache_tiles)
    }

    /// The loader's cache of decoded terrain meshes, sized by these options.
    fn mesh_cache(&self) -> MeshCache {
        MeshCache::new(self.mesh_cache_tiles)
    }
}

/// The consumer's imagery plan, shared with the loader and set once the
/// consumer's device exists: the same ordering as [`LayerBudget`]. Until it
/// is set — and for every consumer that never sets it — it reads
/// [`tuile_core::texels::ImageryPlan::RGBA8`].
///
/// A texture is marked when it is decoded and keeps that mark in the decoded
/// cache, so a plan set later applies to what is decoded from then on.
///
/// It may also carry the plan for tiles stored already compressed
/// ([`Self::set_stored`]), for a consumer that changes its choice under a
/// running session; until it does, the loader uses
/// [`GlobeOptions::stored_imagery`].
#[derive(Clone, Default)]
pub struct ImageryPlanHandle(Arc<std::sync::Mutex<HeldPlans>>);

#[derive(Clone, Copy, Default)]
struct HeldPlans {
    plan: tuile_core::texels::ImageryPlan,
    stored: Option<tuile_core::texels::StoredPlan>,
}

impl ImageryPlanHandle {
    /// A handle that already reads `plan`.
    pub fn new(plan: tuile_core::texels::ImageryPlan) -> Self {
        Self(Arc::new(std::sync::Mutex::new(HeldPlans {
            plan,
            stored: None,
        })))
    }

    /// Declares the plan, as soon as the consumer's device says what it is.
    pub fn set(&self, plan: tuile_core::texels::ImageryPlan) {
        if let Ok(mut held) = self.0.lock() {
            held.plan = plan;
        }
    }

    pub fn get(&self) -> tuile_core::texels::ImageryPlan {
        self.0.lock().map(|p| p.plan).unwrap_or_default()
    }

    /// Declares what is done with tiles stored already compressed from now
    /// on, in place of [`GlobeOptions::stored_imagery`]: a consumer's choice
    /// changed under a running session.
    pub fn set_stored(&self, stored: tuile_core::texels::StoredPlan) {
        if let Ok(mut held) = self.0.lock() {
            held.stored = Some(stored);
        }
    }

    /// The stored plan declared through [`Self::set_stored`], else `options`.
    pub fn stored_or(
        &self,
        options: tuile_core::texels::StoredPlan,
    ) -> tuile_core::texels::StoredPlan {
        self.0.lock().ok().and_then(|p| p.stored).unwrap_or(options)
    }
}

impl std::fmt::Debug for ImageryPlanHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImageryPlanHandle({:?})", self.get())
    }
}

/// The consumer's answer to "do you already hold this drape?".
///
/// A named type rather than a bare `Arc<dyn Fn>` so [`GlobeOptions`] can keep
/// its `Debug`, which every option struct here has and which is worth more than
/// the closure's identity.
#[derive(Clone)]
pub struct HeldDrape(pub std::sync::Arc<dyn Fn(u64, u64) -> bool + Send + Sync>);

impl HeldDrape {
    pub fn new(f: impl Fn(u64, u64) -> bool + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(f))
    }

    fn holds(&self, tile: u64, drape: u64) -> bool {
        (self.0)(tile, drape)
    }
}

impl std::fmt::Debug for HeldDrape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldDrape(..)")
    }
}

/// Which imagery a fetch is of: the source layer, its substitute
/// ([`GlobeOptions::substitute`]), or the night layer above them
/// ([`GlobeOptions::night`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Source,
    Substitute,
    Night,
}

impl Lane {
    fn role(self) -> tuile_core::metrics::LayerRole {
        match self {
            Lane::Source => tuile_core::metrics::LayerRole::Source,
            Lane::Substitute => tuile_core::metrics::LayerRole::Substitute,
            Lane::Night => tuile_core::metrics::LayerRole::Upper,
        }
    }

    /// The imagery set its tiles are noted under.
    fn set(self) -> ImagerySet {
        match self {
            Lane::Source => ImagerySet::Source,
            Lane::Substitute => ImagerySet::Substitute,
            Lane::Night => ImagerySet::Night,
        }
    }

    /// The lane a drape's floor is drawn from: the source's under a
    /// substitute drape — the pinned floor is one set of tiles, and the
    /// guarantee against black ground is not the substitute's — and its
    /// own for every other lane: the night layer stands on its own coarse
    /// tiles, never on the ground's picture.
    fn floor(self) -> Lane {
        match self {
            Lane::Substitute => Lane::Source,
            own => own,
        }
    }

    /// Whether a tile of it absent at every level is left out of its drape
    /// rather than failing it: the substitute's, which the source floor
    /// covers, and the night's, where absent is no light at all. The
    /// source's ground would be bare: its absence is an error.
    fn leaves_out_absent(self) -> bool {
        !matches!(self, Lane::Source)
    }

    /// Whether its drape is the ground's picture, which bare or short
    /// coverage leaves showing the uncovered colour: the source's and the
    /// substitute's. A night drape with no tile over it is unlit ground.
    fn is_ground(self) -> bool {
        !matches!(self, Lane::Night)
    }

    /// What a drape of it is identified by ([`DrapeContent::identity`]).
    fn identified_by(self) -> Identified {
        match self {
            Lane::Night => Identified::Asked,
            Lane::Source | Lane::Substitute => Identified::Served,
        }
    }

    /// The [`ImageryLayer::source`](raster::ImageryLayer::source) of a tile
    /// of its drape: the imagery's generation, `generation`; under a
    /// substitute drape, its mosaic (not its `floor`) with the substitute's
    /// bit over the lane's generation; every tile of a night drape with
    /// the upper layer's bit over the night's.
    fn stamp(self, floor: bool, generation: u64, lane_generation: u64) -> u32 {
        // Truncated on purpose: an identity among the imagery sets one
        // session holds at once, of which there are a handful.
        match self {
            Lane::Substitute if !floor => {
                (lane_generation as u32 & !raster::SUBSTITUTE_SOURCE) | raster::SUBSTITUTE_SOURCE
            }
            Lane::Night => {
                (lane_generation as u32 & !(raster::SUBSTITUTE_SOURCE | raster::UPPER_SOURCE))
                    | raster::UPPER_SOURCE
            }
            _ => generation as u32,
        }
    }
}

/// What a drape's identity is taken over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identified {
    /// The tiles served, an ancestor where one stood in: the ground's, as
    /// a consumer recomputes it from the layers it composed.
    Served,
    /// The tiles asked for — the identity a consumer that holds the drape
    /// is asked about ([`GlobeOptions::held_drape`]) — so that a drape the
    /// consumer recorded under its identity is withheld whatever stood in
    /// for its tiles. The night layer's: where its absences are the rule, an
    /// identity of what was served would never be the one asked about.
    Asked,
}

/// A lane of the loader beside the source's: its provider, its decoded
/// tiles, its fetches in flight — the source's, again, for another imagery
/// set (the substitute, the night layer).
struct SideLane {
    provider: Arc<dyn ImageryProvider>,
    cache: Mutex<ImageryCache>,
    fetching: ImageryInFlight,
}

impl SideLane {
    fn of(provider: Arc<dyn ImageryProvider>, opts: &GlobeOptions) -> Self {
        Self {
            provider,
            cache: Mutex::new(opts.imagery_cache()),
            fetching: ImageryInFlight::default(),
        }
    }
}

/// Why a tile of a side lane has no picture: absent at its level and at
/// every level above. Its drape leaves it out: the source floor covers a
/// substitute's ground; a night tile's ground has no light.
const ABSENT_EVERYWHERE: &str = "absent at every level of the layer";

/// The layer the night lights are draped as: an upper ground layer, above
/// the base imagery (`LayerId(0)`) and ground as much as it is, its level
/// chosen per tile by the budget like any layer's ([`GlobeOptions::night`]).
pub const NIGHT_LAYER: LayerId = LayerId(1);

/// A source of the lights the ground gives at night, draped as
/// [`NIGHT_LAYER`]: any provider — a URL template, a repository source, a
/// tile store's layer. Where it has no tile at any level, there is no
/// light.
#[derive(Clone)]
pub struct NightImagery(pub Arc<dyn ImageryProvider>);

impl std::fmt::Debug for NightImagery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NightImagery(..)")
    }
}

/// An imagery source to draw a layer's far tiles from, in its place: any
/// provider — a URL template, a catalog entry, a repository source. What
/// tiles wear it is a fallback specification's to say
/// (`tuile_core::budget::fallback`), not the loader's. See
/// `docs/explorations/imagery-layer-substitution.md`.
#[derive(Clone)]
pub struct SubstituteImagery(pub Arc<dyn ImageryProvider>);

impl std::fmt::Debug for SubstituteImagery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubstituteImagery(..)")
    }
}

/// What every asker of one imagery tile is answered: the coord served and its
/// texture, or why there is none.
type ImageryAnswer = Result<(ImageryCoord, Arc<DecodedTexture>), LoadError>;

/// The imagery tiles being fetched, by imagery generation and coord, with
/// whoever else is waiting for each.
///
/// Without it, every terrain tile under one imagery tile fetched that tile
/// itself, at the same moment: a browser showed the same quadkeys two and
/// three times over, each holding a connection, and serialised them behind
/// its cache lock — the pending requests under which the page stopped.
///
/// The same holds of terrain: every tile past the source's data is cut from
/// its ancestor, and a whole block of them loading at once fetched that one
/// ancestor once each — a browser showed one terrain tile requested 23 times,
/// many of them at once ([`TerrainInFlight`]).
struct InFlight<K, A>(Mutex<HashMap<K, Vec<futures_channel::oneshot::Sender<A>>>>);

impl<K, A> Default for InFlight<K, A> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

type ImageryInFlight = InFlight<(u64, ImageryCoord), ImageryAnswer>;

/// What every asker of one terrain tile is answered: its mesh, or why not.
type TerrainAnswer = Result<Arc<tuile_terrain::QuantizedMesh>, LoadError>;

/// The terrain tiles being fetched or built, by coord.
type TerrainInFlight = InFlight<TileCoord, TerrainAnswer>;

/// Whether an asker fetches, or waits for the one that does.
enum Turn<A> {
    Lead,
    Wait(futures_channel::oneshot::Receiver<A>),
}

impl<K: std::hash::Hash + Eq + Copy, A: Clone> InFlight<K, A> {
    fn join(&self, key: K) -> Turn<A> {
        let mut flights = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match flights.get_mut(&key) {
            Some(waiting) => {
                let (tell, answer) = futures_channel::oneshot::channel();
                waiting.push(tell);
                Turn::Wait(answer)
            }
            None => {
                flights.insert(key, Vec::new());
                Turn::Lead
            }
        }
    }

    /// The tiles being fetched right now.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// The asker that fetches. Dropped without [`Leading::finish`] — cancelled —
/// it lets go of the tile, and its waiters' channels close: the next of them
/// fetches.
struct Leading<'a, K: std::hash::Hash + Eq, A> {
    flight: &'a InFlight<K, A>,
    key: K,
    /// Counts a cancel that leaves a live waiter without its fetch, when
    /// the flight is one of imagery.
    orphans: Option<&'a tuile_core::metrics::Counter>,
}

impl<K: std::hash::Hash + Eq, A: Clone> Leading<'_, K, A> {
    fn finish(self, answer: &A) {
        let waiting = self
            .flight
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        for tell in waiting.into_iter().flatten() {
            let _ = tell.send(answer.clone());
        }
        std::mem::forget(self);
    }
}

impl<K: std::hash::Hash + Eq, A> Drop for Leading<'_, K, A> {
    fn drop(&mut self) {
        let waiting = self
            .flight
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        let waited = waiting.is_some_and(|w| w.iter().any(|tell| !tell.is_canceled()));
        if let Some(orphans) = self.orphans.filter(|_| waited) {
            orphans.inc();
        }
    }
}

/// Loads a terrain tile and drapes the imagery covering it, by reference.
/// Generic over the terrain source `T` and imagery provider `I` — no ion, no
/// Bing, no transport.
pub struct PlanetaryLoader<T: TerrainSource, I: ImageryProvider> {
    /// Shared with the tree, which asks it one question and never fetches:
    /// what grid the source lays under a tile
    /// (`tuile_terrain::SourceGrid`, `TerrainTree::with_grid`).
    terrain: Arc<T>,
    imagery: I,
    scheme: GeographicTilingScheme,
    opts: GlobeOptions,
    cache: Mutex<ImageryCache>,
    /// Decoded terrain meshes, so an upsample chain is walked once.
    meshes: Mutex<MeshCache>,
    /// Shared with the tree: each terrain tile's `metadata` extension reveals
    /// the availability of its descendants, folded in here so traversal can
    /// keep refining toward the finest LOD.
    availability: Arc<Availability>,
    /// What each mesh and each imagery tile was made from, noted as it is
    /// fetched.
    provenance: Arc<Provenance>,
    /// Shared with the host's camera: each decoded tile's relief, so the eye can
    /// be kept above the ground rather than above the ellipsoid.
    heights: Arc<TerrainHeights>,
    /// The imagery tiles being fetched, so a tile several terrain tiles want
    /// at once is fetched once: see [`ImageryInFlight`].
    fetching: ImageryInFlight,
    /// The substitute layer's lane, when the host gave one.
    substitute: Option<SideLane>,
    /// The night layer's lane, when the host gave one.
    night: Option<SideLane>,
    /// The terrain tiles being fetched or built, likewise.
    building: TerrainInFlight,
    /// What changed in what [`TileLoader::holds`] reads, as it changed: the
    /// store events the session keeps its presence answers by.
    changes: store_log::StoreLog,
    /// Where decoding and resampling run.
    ///
    /// Not a detail of taste: the server is one future, so any CPU work left in
    /// an `async fn` here runs on the single thread polling it, and the sixty
    /// other loads in flight queue behind it. Defaults to
    /// [`offload::Inline`](tuile_core::offload::Inline), which is the old
    /// behaviour and the only possible one on wasm.
    offload: Arc<dyn Offload>,
}

impl<T: TerrainSource + 'static, I: ImageryProvider + 'static> PlanetaryLoader<T, I> {
    /// The decoded-imagery cache, as the cache of the imagery being served
    /// **now**. Every access goes through here, so no lookup can answer with
    /// a tile fetched before a switch.
    fn decoded(&self) -> std::sync::MutexGuard<'_, ImageryCache> {
        self.decoded_of(Lane::Source)
    }

    /// [`Self::decoded`], of the source or of the substitute.
    fn decoded_of(&self, lane: Lane) -> std::sync::MutexGuard<'_, ImageryCache> {
        let mut cache = self.cache_of(lane).lock().expect("imagery cache");
        if cache.turn_to(self.provider(lane).generation()) && lane == Lane::Source {
            self.changes.note(store_log::Change::All);
        }
        cache
    }

    /// The lane a drape of `layer` is drawn from: the night layer's, the
    /// substitute's, each when the loader has one, else the source's. A
    /// layer asked of a loader without its lane is the source: the loader
    /// never declares one it cannot drape ([`TileLoader::drapes`]).
    fn lane_of(&self, layer: LayerId) -> Lane {
        if layer == NIGHT_LAYER && self.night.is_some() {
            Lane::Night
        } else if layer.is_substitute() && self.substitute.is_some() {
            Lane::Substitute
        } else {
            Lane::Source
        }
    }

    /// The side lane `lane` is, when the loader has it.
    fn side(&self, lane: Lane) -> Option<&SideLane> {
        match lane {
            Lane::Source => None,
            Lane::Substitute => self.substitute.as_ref(),
            Lane::Night => self.night.as_ref(),
        }
    }

    /// The provider of `lane`: the source's, or the side lane's when there
    /// is one.
    fn provider(&self, lane: Lane) -> &dyn ImageryProvider {
        match self.side(lane) {
            Some(s) => s.provider.as_ref(),
            None => &self.imagery,
        }
    }

    fn cache_of(&self, lane: Lane) -> &Mutex<ImageryCache> {
        self.side(lane).map_or(&self.cache, |s| &s.cache)
    }

    fn flights(&self, lane: Lane) -> &ImageryInFlight {
        self.side(lane).map_or(&self.fetching, |s| &s.fetching)
    }

    /// Keeps a decoded tile of `lane`: the source's as
    /// [`Self::keep_imagery`] does, a side lane's in its own cache (its
    /// store's presence is not followed by the store log: see the design).
    fn keep_of(
        &self,
        lane: Lane,
        cache: &mut ImageryCache,
        scheme: &raster::TilingScheme,
        c: ImageryCoord,
        tex: Arc<DecodedTexture>,
    ) {
        match lane {
            Lane::Source => self.keep_imagery(cache, scheme, c, tex),
            Lane::Substitute | Lane::Night => cache.put(c, tex, &mut |_, _| {}),
        }
    }

    /// Notes a change to what a drape's presence reads at imagery tile `c`:
    /// decoded (`decoded`) or stored, kept or let go.
    fn imagery_changed(
        &self,
        scheme: &raster::TilingScheme,
        c: ImageryCoord,
        decoded: bool,
        way: store_log::Way,
    ) {
        self.changes.note(store_log::Change::Imagery {
            rect: scheme.tile_rect(c),
            level: c.level,
            decoded,
            way,
        });
    }

    /// Keeps a decoded imagery tile, noting the tiles it adds and lets go
    /// whose answers may move.
    ///
    /// A drape is held when each of its tiles is decoded or stored, and its
    /// floor is the deepest decoded ancestor or, failing one, the ancestor
    /// at the floor level. So a tile the imagery store holds, under a floor
    /// tile that is held, changes no answer by being decoded or let go: it
    /// was held and stays held, and the floor it gives or takes is held
    /// either way. Every other change is noted.
    fn keep_imagery(
        &self,
        cache: &mut ImageryCache,
        scheme: &raster::TilingScheme,
        c: ImageryCoord,
        tex: Arc<DecodedTexture>,
    ) {
        let mut changed = Vec::new();
        cache.put(c, tex, &mut |at, way| changed.push((at, way)));
        let floor = FLOOR_LEVEL.max(scheme.minimum_level);
        let held = |t: ImageryCoord| cache.has(&t) || self.imagery.holds(t);
        for (at, way) in changed {
            let under = if at.level > floor {
                let up = at.level - floor;
                ImageryCoord {
                    level: floor,
                    x: at.x >> up,
                    y: at.y >> up,
                }
            } else {
                at
            };
            if !(self.imagery.holds(at) && held(under)) {
                self.imagery_changed(scheme, at, true, way);
            }
        }
    }

    /// Fetches imagery tile `c`'s bytes, noting a change when the imagery
    /// store's index says otherwise of it after than before.
    async fn imagery_bytes(
        &self,
        scheme: &raster::TilingScheme,
        c: ImageryCoord,
    ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, RasterError> {
        self.imagery_bytes_of(Lane::Source, scheme, c).await
    }

    /// [`Self::imagery_bytes`], of `lane`, measured by layer role: the
    /// request, its answer (a picture, an absence, an error), its bytes and
    /// how long it took.
    async fn imagery_bytes_of(
        &self,
        lane: Lane,
        scheme: &raster::TilingScheme,
        c: ImageryCoord,
    ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, RasterError> {
        let provider = self.provider(lane);
        let m = tuile_core::metrics::metrics().layer.of(lane.role());
        m.requests.inc();
        let started = tuile_core::metrics::stamp();
        let before = provider.holds(c);
        let fetched = provider.fetch_tile_bytes(c).await;
        let after = provider.holds(c);
        m.seconds.record(started.elapsed());
        match &fetched {
            Ok(f) => {
                m.hits.inc();
                m.bytes.add(f.value.len() as u64);
            }
            Err(RasterError::Fetch(FetchError::NotFound(_))) => m.absents.inc(),
            Err(_) => m.errors.inc(),
        }
        if after != before && lane == Lane::Source {
            self.imagery_changed(scheme, c, false, store_log::Way::of(after));
        }
        fetched
    }

    /// Fetches terrain tile `c`'s bytes, noting a change when the terrain
    /// store's index says otherwise of it after than before.
    async fn terrain_bytes(
        &self,
        c: TileCoord,
    ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError> {
        let before = self.terrain.holds(c);
        let fetched = self.terrain.fetch_tile(c).await;
        let after = self.terrain.holds(c);
        if after != before {
            self.changes
                .note(store_log::Change::Mesh(c, store_log::Way::of(after)));
        }
        fetched
    }

    /// Folds a tile's `metadata` ranges into the shared availability, so the
    /// next traversal can refine past this level (how Cesium World Terrain
    /// reaches its finest LOD). Idempotent by way of the availability's own
    /// range merging — a store hit may replay ranges already known.
    fn reveal(&self, c: TileCoord, ranges: Option<&[Vec<AvailabilityRange>]>) {
        let Some(ranges) = ranges else { return };
        tracing::debug!(
            z = c.level,
            x = c.x,
            y = c.y,
            levels = ranges.len(),
            deepest = c.level as usize + ranges.len(),
            "metadata availability"
        );
        self.availability.add_descendant_ranges(c.level, ranges);
    }

    /// One imagery tile of `lane`, decoded and reprojected onto geographic
    /// spacing over its own rectangle — the form that can be shared, because
    /// it depends on the imagery tile and nothing else.
    ///
    /// Returns the coord **actually served**, which is not always the one asked
    /// for: where a provider has no tile at this zoom, the nearest available
    /// ancestor is returned as-is and the caller masks it to the ground the
    /// request stood for. That is strictly better than the upsampled copy this
    /// used to fabricate — no second generation of filtering, no private texture
    /// per missing coord, and the ancestor is shared with everything else
    /// leaning on it.
    ///
    /// The small in-process cache spares the decode *and* the resample for the
    /// many terrain tiles that share a tile; persistence across runs is the
    /// provider's business, not this one's.
    ///
    /// Every lane alike: an absent tile of a side lane stands on its own
    /// ancestors, exactly as the source's does, never on the source.
    async fn fetch_imagery_in(
        &self,
        lane: Lane,
        c: ImageryCoord,
    ) -> Result<(ImageryCoord, Arc<DecodedTexture>), LoadError> {
        if let Some(tex) = self.decoded_of(lane).get(&c) {
            return Ok((c, tex));
        }
        // One fetch per tile at a time: an imagery tile spans several terrain
        // tiles, and their loads ask for it together. Whoever asks first
        // fetches; the others wait for its answer. If that first one is
        // cancelled — its terrain tile left the view — the next in line
        // fetches instead, so nobody waits on a fetch nobody makes.
        let key = (self.provider(lane).generation(), c);
        let fetching = self.flights(lane);
        let m = tuile_core::metrics::metrics();
        // Whether this drape waited on a fetch its leader's cancel aborted.
        let mut orphaned = false;
        loop {
            match fetching.join(key) {
                Turn::Wait(answer) => match answer.await {
                    Ok(answer) => return answer,
                    Err(futures_channel::oneshot::Canceled) => {
                        orphaned = true;
                        continue;
                    }
                },
                Turn::Lead => {
                    if orphaned {
                        m.imagery_shared_restarted.inc();
                    }
                    let lead = Leading {
                        flight: fetching,
                        key,
                        orphans: Some(&m.imagery_shared_aborted),
                    };
                    let answer = self.fetch_imagery_once(lane, c).await;
                    lead.finish(&answer);
                    return answer;
                }
            }
        }
    }

    /// [`Self::fetch_imagery_in`], of the source: the tests' shorthand.
    #[cfg(test)]
    async fn fetch_imagery(
        &self,
        c: ImageryCoord,
    ) -> Result<(ImageryCoord, Arc<DecodedTexture>), LoadError> {
        self.fetch_imagery_in(Lane::Source, c).await
    }

    /// [`Self::fetch_imagery_in`], for the one asker that fetches.
    async fn fetch_imagery_once(
        &self,
        lane: Lane,
        c: ImageryCoord,
    ) -> Result<(ImageryCoord, Arc<DecodedTexture>), LoadError> {
        let provider = self.provider(lane);
        // An absent tile stood on its parent, counted by layer role.
        let stand_on_parent = || {
            tuile_core::metrics::metrics()
                .layer
                .of(lane.role())
                .ancestor_fallbacks
                .inc();
            Box::pin(self.fetch_imagery_in(lane, parent_of(c)))
        };
        // Read before the fetch, and compared after it: bytes that were asked
        // of one imagery set and answered across a switch belong to neither
        // side's cache.
        let generation = provider.generation();
        if let Some(tex) = self.decoded_of(lane).get(&c) {
            return Ok((c, tex));
        }
        let scheme = provider.tiling_scheme();
        // What this source says it answers with where it has no imagery,
        // read once: a declaration, not a question put to a named provider.
        let no_imagery = provider.no_imagery();
        if self.opts.imagery_by_stamp {
            match provider.fetch_tile_stamp(c).await {
                // The digest of a picture the source **declared** it sends
                // for "no imagery": the absence it stands for, as below.
                // Nothing here knows whose picture it is — the source said
                // so, and a digest is all a store's index has to go on.
                tuile_core::storage::Stamp::Present(stamp)
                    if c.level > scheme.minimum_level
                        && no_imagery.is_empty_digest(stamp.digest) =>
                {
                    return stand_on_parent().await;
                }
                tuile_core::storage::Stamp::Present(stamp) => {
                    self.provenance
                        .stamped_imagery_of(lane.set(), c, stamp.digest);
                    // The size the bytes would have decoded to — reprojection
                    // keeps it — and no pixels: nothing composes this drape.
                    let tex = Arc::new(DecodedTexture::from_rgba8(
                        stamp.width,
                        stamp.height,
                        Vec::new(),
                    ));
                    let mut cache = self.decoded_of(lane);
                    if cache.generation == generation {
                        self.keep_of(lane, &mut cache, &scheme, c, Arc::clone(&tex));
                    }
                    return Ok((c, tex));
                }
                // Remembered as absent: stand on the parent, exactly as the
                // `NotFound` below would. At the coarsest level the bytes
                // path says what it says.
                tuile_core::storage::Stamp::Absent if c.level > scheme.minimum_level => {
                    return stand_on_parent().await;
                }
                _ => {}
            }
        }
        // As above: the cache hit is already gone, and the recursion onto the
        // parent below counts itself when it reaches this line.
        let m = tuile_core::metrics::metrics();
        m.texture_fetches.inc();
        let outstanding =
            tuile_core::metrics::InFlight::new(&m.textures_in_flight, &m.texture_fetch_seconds);
        // Bytes, not the decoded texture: decoding is CPU work, and taking it
        // here rather than inside the provider is what lets it leave this
        // thread together with the resampling below, in one hop.
        let fetched = self.imagery_bytes_of(lane, &scheme, c).await;
        drop(outstanding);
        // Below the coarsest level, what stands for no imagery is stood over:
        // never draped, never a hole — the ancestor's picture of the same
        // ground. At the coarsest level there is nothing above to stand on,
        // and a black tile is still better than none.
        //
        // Which bytes stand for no imagery is the **source's** word, not a
        // question asked of it here: a source that answers with a picture in
        // place of imagery declares those pictures, and what it fetches
        // through — `tuile_core::raster::CachedImagery` — answers the
        // absence they stand for. So this reads an absence, and never a
        // provider's name.
        let stands_over = c.level > scheme.minimum_level;
        match fetched {
            Ok(fetched) if stands_over && no_imagery.is_declared_picture(&fetched.value) => {
                tracing::debug!(
                    z = c.level,
                    x = c.x,
                    y = c.y,
                    "a picture the source declared for no imagery, standing on parent"
                );
                stand_on_parent().await
            }
            Ok(fetched) => {
                tracing::debug!(z = c.level, x = c.x, y = c.y, "imagery tile");
                self.provenance
                    .fetched_imagery_of(lane.set(), c, &fetched.value);
                // Decode, resample and inspect in a single offloaded job. All
                // three are pure CPU over the same buffer, so splitting them
                // would only pay the hop three times and undo the locality.
                //
                // As data rather than a closure, so that in a browser it can
                // cross to a decode worker: see `jobs`.
                let off = Arc::clone(&self.offload);
                let job = jobs::ImageryDecode {
                    bytes: fetched.value,
                    scheme,
                    coord: c,
                    stored: self.opts.imagery_plan.stored_or(self.opts.stored_imagery),
                    plan: self.opts.imagery_plan.get(),
                    tones: self.opts.tones.clone(),
                };
                let (tex, black) = offload::run_portable(off.as_ref(), job)
                    .await
                    .map_err(|e| LoadError::Failed(format!("imagery {c:?}: {e}")))?;
                // Held as the consumer's plan says: what the budget charges.
                let tex = Arc::new(tex.planned(self.opts.imagery_plan.get()));
                // A provider's way of saying "no data here" is often an opaque
                // black image. Draped on good geometry that is a clean black
                // quad with sharp edges — visually identical to a rendering
                // fault, and argued about as one. Named at the source instead.
                // Black night is no light, the night layer's commonest
                // answer: nothing to warn of. It stands over like an
                // absence, and at the coarsest level is one: left out, from
                // the bytes as from a store that keeps it as an absence once
                // written, so that a cold store and a warm one drape the same.
                if black && lane == Lane::Night {
                    return if stands_over {
                        stand_on_parent().await
                    } else {
                        Err(LoadError::Failed(ABSENT_EVERYWHERE.to_owned()))
                    };
                }
                if black {
                    tracing::warn!(
                        z = c.level,
                        x = c.x,
                        y = c.y,
                        "BLACK IMAGERY: the provider returned an opaque black tile"
                    );
                    tuile_core::metrics::metrics().black_textures.inc();
                    if stands_over {
                        return stand_on_parent().await;
                    }
                }
                {
                    let mut cache = self.decoded_of(lane);
                    if cache.generation == generation {
                        self.keep_of(lane, &mut cache, &scheme, c, Arc::clone(&tex));
                    }
                }
                Ok((c, tex))
            }
            // Absent at this zoom: stand on the parent. Recursing returns the
            // ancestor's own coord, so it is cached and shared under that coord
            // rather than copied once per descendant that wanted it.
            Err(RasterError::Fetch(FetchError::NotFound(_))) if stands_over => {
                tracing::debug!(
                    z = c.level,
                    x = c.x,
                    y = c.y,
                    "imagery absent, standing on parent"
                );
                stand_on_parent().await
            }
            // A side lane's tile absent all the way up: its drape leaves it
            // out — the source floor covers a substitute's ground, a night
            // tile's ground has no light. Not an error — an answer — so it
            // never backs the substitute off.
            Err(RasterError::Fetch(FetchError::NotFound(_))) if lane.leaves_out_absent() => {
                Err(LoadError::Failed(ABSENT_EVERYWHERE.to_owned()))
            }
            Err(e) => {
                let why = format!("imagery {c:?}: {e}");
                Err(match e {
                    RasterError::UnderWay(_) => LoadError::UnderWay(why),
                    _ => LoadError::Failed(why),
                })
            }
        }
    }

    /// The mesh for a tile, built from its parent's when the source has none of
    /// its own.
    ///
    /// One level at a time, always, and every rung remembered. That is the whole
    /// design and both halves earn their place:
    ///
    /// - **From the parent**, because the parent's mesh already covers only the
    ///   parent's ground. Rebuilding a deep tile from a distant ancestor re-clips
    ///   that ancestor's entire mesh once per descendant, which is quadratic in
    ///   the gap; ten levels of it pinned a core at a hundred percent and stopped
    ///   the traversal getting a turn at all.
    /// - **Remembered**, because a tile's three siblings share its parent, and
    ///   its own children will share it in turn. Without the memo, walking down
    ///   from the real data is the quadratic thing wearing a different hat.
    ///
    /// The reference implementation does exactly this: `upsample` there reads
    /// `parent.data.terrainData` and waits if the parent is not ready yet.
    ///
    /// No new detail is invented. The tile has its ancestor's shape described by
    /// fewer triangles per unit of ground — the mesh stops improving where the
    /// data stops, while the imagery draped on it keeps sharpening.
    fn terrain_mesh<'a>(&'a self, coord: TileCoord) -> MeshFuture<'a> {
        Box::pin(async move {
            if let Some(mesh) = self.meshes.lock().expect("mesh cache").get(coord) {
                return Ok(mesh);
            }
            // One fetch or build per tile at a time: whoever else wants it
            // waits for that one's answer. A leader dropped — its load
            // cancelled — lets the tile go, and the next asker leads.
            loop {
                match self.building.join(coord) {
                    Turn::Wait(answer) => match answer.await {
                        Ok(answer) => return answer,
                        Err(futures_channel::oneshot::Canceled) => continue,
                    },
                    Turn::Lead => {
                        let lead = Leading {
                            flight: &self.building,
                            key: coord,
                            orphans: None,
                        };
                        let answer = self.terrain_mesh_once(coord).await;
                        lead.finish(&answer);
                        return answer;
                    }
                }
            }
        })
    }

    /// [`Self::terrain_mesh`], for the one asker that fetches or builds.
    fn terrain_mesh_once<'a>(&'a self, coord: TileCoord) -> MeshFuture<'a> {
        Box::pin(async move {
            if let Some(mesh) = self.meshes.lock().expect("mesh cache").get(coord) {
                return Ok(mesh);
            }

            // Whether the source has this tile at all. Asking the network to find
            // out costs a round trip per level and, over ground the source does
            // not reach, drowned the server in failures; availability is already
            // here and answers without one.
            let known = self.availability.range_count() > 0;
            // But only once it *can* answer. A metadata-driven layer tells
            // whether a tile exists in the `metadata` of an ancestor; until
            // that ancestor has loaded, the tile is not known yet — which is
            // not absent. Deciding then built the tile from its parent, kept
            // that copy for good and recorded its relief, so what a tile was
            // made of depended on whether its ancestor happened to land first:
            // the same track grounded 300 m apart from one run to the next
            // (the pinned floor's loads and the runtime's worker count
            // decided the order). The ancestor is loaded first — cached, and
            // a load of the ground anyway — and its reveal read at once,
            // held for the tree's next pass or not.
            if known {
                if let Some(by) = self.availability.revealed_by(coord) {
                    self.terrain_mesh(by).await?;
                }
            }
            let has_data = !known || self.availability.is_available_or_held(coord);

            let mesh = if has_data {
                // Only the network counts. A cache hit returned above and an
                // upsample below are not fetches, and folding either in would
                // make the mean say the source is fast when it is simply not
                // being asked.
                let m = tuile_core::metrics::metrics();
                m.mesh_fetches.inc();
                let outstanding =
                    tuile_core::metrics::InFlight::new(&m.meshes_in_flight, &m.mesh_fetch_seconds);
                let fetched = self.terrain_bytes(coord).await;
                drop(outstanding);
                match fetched {
                    Ok(fetched) => {
                        tracing::debug!(
                            z = coord.level,
                            x = coord.x,
                            y = coord.y,
                            kib = fetched.value.len() / 1024,
                            "terrain tile"
                        );
                        let digest = provenance::digest(&fetched.value);
                        // Decoding a quantized mesh is the same kind of work as
                        // decoding a JPEG and belongs off this thread for the
                        // same reason: nothing in it awaits, and holding the
                        // poller for its duration stalls every other load.
                        let off = Arc::clone(&self.offload);
                        let job = jobs::TerrainDecode {
                            bytes: fetched.value,
                        };
                        let mut decoded = offload::run_portable(off.as_ref(), job)
                            .await
                            .map_err(LoadError::Failed)?;
                        // Let go at once when nothing will light the mesh:
                        // the cache below keeps the tile, and every tile cut
                        // from it, without them.
                        if !self.opts.decode_normals {
                            decoded.normals = None;
                        }
                        // Decoding is also what reveals which descendants exist —
                        // the source may have served these bytes from a cache, but
                        // the ranges still reach the shared availability, so
                        // refinement never stalls at a cached level.
                        self.provenance
                            .fetched_terrain(coord, decoded.header.center, digest);
                        self.reveal(coord, decoded.metadata_available.as_deref());
                        Some(Arc::new(decoded))
                    }
                    // Availability said yes and the source disagreed. Fall through
                    // and build it from the parent rather than fail the tile.
                    Err(e) if coord.level > 0 => {
                        tracing::debug!(
                            z = coord.level,
                            x = coord.x,
                            y = coord.y,
                            "terrain absent though available: {e}"
                        );
                        None
                    }
                    Err(e) => {
                        return Err(LoadError::Failed(format!(
                            "terrain {}/{}/{}: {e}",
                            coord.level, coord.x, coord.y
                        )))
                    }
                }
            } else {
                None
            };

            let mesh = match mesh {
                Some(mesh) => mesh,
                None => {
                    if coord.level == 0 {
                        return Err(LoadError::Failed(
                            "terrain 0/0/0 is missing and has no parent to stand on".into(),
                        ));
                    }
                    let parent = TileCoord::new(coord.level - 1, coord.x / 2, coord.y / 2);
                    let from = self.terrain_mesh(parent).await?;
                    let built = tuile_terrain::upsample(&from, parent, coord).ok_or_else(|| {
                        LoadError::Failed(format!(
                            "terrain {}/{}/{}: nothing of its parent covers it",
                            coord.level, coord.x, coord.y
                        ))
                    })?;
                    self.provenance
                        .upsampled_terrain(coord, parent, from.header.center);
                    let m = tuile_core::metrics::metrics();
                    m.tiles_upsampled.inc();
                    m.upsampled_by_level.inc(coord.level);
                    tracing::debug!(
                        z = coord.level,
                        x = coord.x,
                        y = coord.y,
                        "terrain upsampled from its parent"
                    );
                    Arc::new(built)
                }
            };

            self.keep_mesh(coord, Arc::clone(&mesh));
            Ok(mesh)
        })
    }

    /// Keeps a decoded mesh, noting the tiles it adds and lets go whose
    /// answers may move. A tile the source has and the terrain store holds
    /// answers from the store, decoded or not: its mesh, and those built
    /// from it, are held either way.
    fn keep_mesh(&self, coord: TileCoord, mesh: Arc<tuile_terrain::QuantizedMesh>) {
        let mut changed = Vec::new();
        self.meshes
            .lock()
            .expect("mesh cache")
            .put(coord, mesh, &mut |at, way| changed.push((at, way)));
        let known = self.availability.range_count() > 0;
        for (at, way) in changed {
            let available = !known || self.availability.is_available(at);
            if !(available && self.terrain.holds(at)) {
                self.changes.note(store_log::Change::Mesh(at, way));
            }
        }
    }

    /// The ground under one texel of a 256-texel tile at terrain level 0:
    /// what the budget's imagery levels count from. A budget level `L` is the
    /// imagery whose texels are this halved `L` times, so it compares with
    /// the terrain's own level (spec §4).
    fn texel_l0(&self) -> f64 {
        WGS84_A * std::f64::consts::TAU / (256.0 * self.scheme.root_tiles_x as f64)
    }

    /// How many levels the provider's grid sits above the budget's at
    /// latitude `lat`: the provider's level for budget level `L` is
    /// `L + offset`, clamped to what it serves.
    fn level_offset(&self, scheme: &raster::TilingScheme, lat: f64) -> i64 {
        let lat_factor = match scheme.projection {
            raster::Projection::WebMercator => libm::cos(lat),
            raster::Projection::Geographic => 1.0,
        };
        let level_zero = WGS84_A * std::f64::consts::TAU * lat_factor
            / (f64::from(scheme.tile_size) * scheme.root_tiles_x as f64);
        // libm, the same bits on every target: a pack's drapes hang on it.
        libm::log2((level_zero / self.texel_l0()).max(1e-12)).round() as i64
    }

    /// The provider's level for the budget's imagery level `level` over a
    /// tile at latitude `lat`.
    fn provider_level(&self, scheme: &raster::TilingScheme, level: u32, lat: f64) -> u32 {
        (i64::from(level) + self.level_offset(scheme, lat)).clamp(
            i64::from(scheme.minimum_level),
            i64::from(scheme.maximum_level),
        ) as u32
    }

    /// A terrain tile's rectangle, as the imagery's geography.
    fn georect(&self, coord: TileCoord) -> GeoRect {
        let rect = self.scheme.tile_rect(coord);
        GeoRect {
            west: rect.west,
            south: rect.south,
            east: rect.east,
            north: rect.north,
        }
    }

    /// Whether a tile's mesh is in hand without the network: decoded here,
    /// held by the terrain store, or — past the source's data — built from
    /// an ancestor that is.
    fn mesh_held(&self, coord: TileCoord) -> bool {
        let mut at = coord;
        // Upsampled tiles climb to the data they come from; the source's
        // data is a handful of levels from any tile.
        for _ in 0..32 {
            if self
                .meshes
                .lock()
                .map(|m| m.get(at).is_some())
                .unwrap_or(false)
            {
                return true;
            }
            let known = self.availability.range_count() > 0;
            if !known || self.availability.is_available(at) {
                return self.terrain.holds(at);
            }
            if at.level == 0 {
                return false;
            }
            at = TileCoord::new(at.level - 1, at.x / 2, at.y / 2);
        }
        false
    }

    /// The imagery tiles `id`'s drape of `lane` at the budget's `level`
    /// would be made of, without fetching any: the floor (of
    /// [`Lane::floor`]'s lane), and the tiles to hold of `lane` — the floor
    /// first when it is the lane's own, then the mosaic; for the substitute
    /// its mosaic alone.
    fn drape_coords_of(
        &self,
        lane: Lane,
        id: TileId,
        level: u32,
    ) -> (ImageryCoord, Vec<ImageryCoord>) {
        let (z, x, y) = id.terrain_coord();
        let rect = self.georect(TileCoord::new(z, x, y));
        let floor_lane = lane.floor();
        let floor_scheme = self.provider(floor_lane).tiling_scheme();
        let scheme = self.provider(lane).tiling_scheme();
        let lat = 0.5 * (rect.south + rect.north);
        let mosaic = scheme.mosaic_at_level(
            &rect,
            self.provider_level(&scheme, level, lat),
            self.opts.mosaic_layers(),
        );
        let floor = self
            .opts
            .floor_under(&floor_scheme, &rect, self.cache_of(floor_lane));
        if floor_lane == lane {
            let mut coords = vec![floor];
            coords.extend(mosaic.tiles());
            (floor, coords)
        } else {
            (floor, mosaic.tiles())
        }
    }

    /// Whether every tile of `coords`, of `lane`, is decoded or held by the
    /// lane's store: asked of the index, never read.
    fn lane_holds(&self, lane: Lane, coords: &[ImageryCoord]) -> bool {
        let cache = self.decoded_of(lane);
        let provider = self.provider(lane);
        coords.iter().all(|c| cache.has(c) || provider.holds(*c))
    }

    /// Composes `id`'s drape of `layer` at the budget's imagery `level`,
    /// whole and from one imagery set.
    ///
    /// A drape is several fetches, and a provider that can be switched
    /// ([`ImageryProvider::generation`]) may be switched between two of them.
    /// The result would be a tile half in each picture — and, when the two
    /// are cut on different grids, tiles of one placed by the other's
    /// rectangles. So the generation is read before and after, and a drape
    /// that straddled a switch is thrown away and built again; every layer of
    /// the one that is kept is stamped with the generation it belongs to.
    async fn compose(
        &self,
        id: TileId,
        layer: LayerId,
        level: u32,
    ) -> Result<DrapeContent, LoadError> {
        let (z, x, y) = id.terrain_coord();
        let rect = self.georect(TileCoord::new(z, x, y));
        let lane = self.lane_of(layer);
        loop {
            let generation = self.imagery.generation();
            let lane_generation = self.provider(lane).generation();
            let mut drape = self.compose_once(&rect, id, layer, level).await?;
            if self.imagery.generation() == generation
                && self.provider(lane).generation() == lane_generation
            {
                let floor_tiles = drape.floor_tiles;
                // A side lane's tiles carry its bit: another picture of the
                // same coords (a substitute's floor is the source's).
                for (i, tile) in drape.tiles.iter_mut().enumerate() {
                    tile.source = lane.stamp(i < floor_tiles, generation, lane_generation);
                }
                return Ok(drape);
            }
        }
    }

    async fn compose_once(
        &self,
        rect: &GeoRect,
        id: TileId,
        layer: LayerId,
        budget_level: u32,
    ) -> Result<DrapeContent, LoadError> {
        // The cache is turned to the imagery being served before anything
        // looks into it — `floor_under` below does, by its own lock.
        drop(self.decoded());
        // A drape of the substitute layer: its mosaic from the substitute,
        // its floor from the source — the pinned floor is one set of tiles,
        // and the guarantee against black ground is not the substitute's.
        // A drape of the night layer: mosaic and floor its own.
        let lane = self.lane_of(layer);
        drop(self.decoded_of(lane));
        let floor_lane = lane.floor();
        let floor_scheme = self.provider(floor_lane).tiling_scheme();
        let scheme = self.provider(lane).tiling_scheme();
        // The level the budget asked for, on the provider's grid: chosen per
        // tile from how large a texel looks on screen, independently of the
        // terrain level (I10) — not from a global altitude, not frozen when
        // the mesh loads.
        let lat = 0.5 * (rect.south + rect.north);
        let level = self.provider_level(&scheme, budget_level, lat);
        // One slot is reserved for a coarse layer underneath everything else.
        //
        // What **one draw** binds, not what the passes could carry.
        //
        // The passes exist so that a mosaic is never silently truncated, which
        // is a correctness property. Spending them on a *finer* mosaic is a
        // different decision, and a much larger one: raising this to
        // `imagery_layer_budget` took the ceiling from 24 layers to 99, which is
        // up to three levels deeper, sixteen times the imagery tiles to fetch
        // and upload for the same ground, and — measured — a globe that spent
        // its time waiting rather than drawing. If a deeper drape is wanted it
        // has to be asked for on its own, with the memory and the fetch count
        // in front of it.
        let mosaic = scheme.mosaic_at_level(rect, level, self.opts.mosaic_layers());
        let terrain_level = id.terrain_coord().0;
        // The four numbers that decide how sharp the ground gets, in the order
        // they constrain each other: what the terrain's own error asks for, what
        // the camera's altitude asks for, what was requested, and what survived
        // the layer budget. A gap between the last two is the budget coarsening
        // the request back, which is the thing to watch — it is the only reason
        // imagery cannot go deeper than the mesh it drapes.
        tracing::debug!(
            terrain_level,
            budget_level,
            wanted = level,
            got = mosaic.level,
            tiles = mosaic.tile_count(),
            "imagery level"
        );
        let coords = mosaic.tiles();

        // The floor of the stack, decided before anything is asked for.
        //
        // It was chosen further down, between the mosaic's fetch and its own —
        // which was fine while every layer was going to be fetched anyway. It
        // has to move up here because it is part of what identifies the drape,
        // and the identity has to exist before the first request.
        let floor = self
            .opts
            .floor_under(&floor_scheme, rect, self.cache_of(floor_lane));

        // Already composed by the consumer: fetch nothing, decode nothing.
        //
        // The identity is taken over the coords about to be REQUESTED, in the
        // order the layers would be stacked — floor first, then the mosaic —
        // because that is the order the consumer hashed them in when it
        // composed the drape it is holding. See `raster::drape_identity` for
        // why the two agree, and for the one direction in which they may not.
        let asked = tuile_core::raster::drape_identity_of(
            layer,
            std::iter::once(floor).chain(coords.iter().copied()),
            self.opts.composed_at,
        );
        if let Some(held) = &self.opts.held_drape {
            if held.holds(id.0, asked) {
                // `withheld` is what stops an empty drape from being read as
                // "this ground has no picture". The consumer must resolve it;
                // there is no fallback here, deliberately.
                tuile_core::metrics::metrics().drapes_withheld.inc();
                return Ok(DrapeContent {
                    layer,
                    level: budget_level,
                    tiles: Vec::new(),
                    floor_tiles: 0,
                    identity: asked,
                    withheld: true,
                });
            }
        }

        let fetched =
            futures_util::future::join_all(coords.iter().map(|c| self.fetch_imagery_in(lane, *c)))
                .await;

        let mut layers = Vec::with_capacity(coords.len() + 1);

        // The floor of the stack: one coarse tile that covers this whole
        // rectangle on its own, laid down before anything else.
        //
        // Layers blend in order — each one paints only where its coverage
        // rectangle says, over whatever is already there — so the sharp mosaic
        // still decides every pixel it actually has. What changes is the pixels
        // it does *not* have: a tile the provider never served, or served as an
        // opaque black "no data" image, used to leave the ground bare, and a
        // clean black quad over good terrain is indistinguishable from a
        // rendering fault. Now the coarse tile shows through: softer ground,
        // which is what a stand-in should look like.
        //
        // It costs one binding out of twelve and almost no memory: a tile
        // spanning a whole region is shared by every terrain tile inside it, so
        // it is fetched once and drawn by hundreds. It is also, for the same
        // reason, the tile most likely to be resident already.
        match self.fetch_imagery_in(floor_lane, floor).await {
            Ok((served, texture)) => {
                // The floor covers the whole tile on its own, so there is no
                // neighbour to share an edge with and `placed` is the right
                // call: it derives the one rectangle it needs — the served
                // tile's, which is the floor's own or, where the floor is
                // absent, the ancestor it stood on — covering, past the
                // limit of the grid's outer row, on to the pole.
                let layer = placed_to_the_pole(
                    served,
                    texture,
                    rect,
                    &floor_scheme.tile_rect(served),
                    floor_scheme.tiles_at(served.level).1,
                );
                if layer.is_visible() {
                    layers.push(layer);
                }
            }
            // A night floor absent all the way up: no light under this tile,
            // which is an answer and nothing to warn of.
            Err(LoadError::Failed(why)) if why == ABSENT_EVERYWHERE => {}
            // Not fatal: the sharp mosaic may well cover everything, and
            // failing the whole tile because its safety net is missing would
            // trade a soft patch for no patch at all.
            Err(e) => tracing::warn!(
                z = floor.level,
                x = floor.x,
                y = floor.y,
                "no coarse imagery under this tile: {e}"
            ),
        }

        // The mosaic's coverage rectangles, computed once for the whole grid so
        // neighbours share an edge **to the bit**. Deriving each one separately
        // from geography rounds the shared edge twice, and a fragment landing
        // between the two values is covered by neither — a hairline grid over
        // otherwise perfect imagery. See `ImageryMosaic::coverage`.
        let coverage = mosaic.coverage(&scheme, rect);
        let floor_layers = layers.len();
        let floor_tiles = floor_layers;
        let mut dropped = 0usize;
        // `zip` stops at the shorter of the two and says nothing. If the mosaic
        // ever hands back fewer rectangles than tiles, the surplus tiles are
        // fetched, decoded, uploaded — and then silently never placed.
        if coverage.len() != fetched.len() {
            tracing::warn!(
                z = terrain_level,
                tiles = fetched.len(),
                rectangles = coverage.len(),
                "MOSAIC MISMATCH: zip drops the surplus without a word"
            );
        }
        // One that failed counts over one that is only late, wherever each is
        // in the grid.
        let absent = |why: &str| lane.leaves_out_absent() && why == ABSENT_EVERYWHERE;
        let failed = fetched.iter().find_map(|got| match got {
            Err(e @ LoadError::Failed(why)) if !absent(why) => Some(e.clone()),
            _ => None,
        });
        if let Some(e) = failed {
            return Err(e);
        }
        for (got, covers) in fetched.into_iter().zip(coverage) {
            let (served, texture) = match got {
                // A side lane's tile absent all the way up: left out — the
                // source floor covers a substitute's ground, a night tile's
                // has no light. Never the source retried for it.
                Err(LoadError::Failed(why)) if absent(&why) => {
                    dropped += 1;
                    continue;
                }
                got => got?,
            };
            let layer = raster::ImageryLayer::substituted(
                served,
                texture,
                rect,
                // Placed by the served tile's own rectangle, never one widened
                // to the pole: past the limit of Web Mercator the mosaic's
                // outer row already covers the geometry tile to its edge
                // (`ImageryMosaic::coverage` forces the outer edges), and the
                // clamping sampler prolongs the row at the limit from there,
                // the same row at every level ([`to_the_pole`]).
                &scheme.tile_rect(served),
                covers,
            );
            // A tile the mosaic's bounding box included but the rectangle only
            // touches contributes no pixels and would still cost a binding.
            if layer.is_visible() {
                layers.push(layer);
            } else {
                dropped += 1;
            }
        }

        // **The mosaic contributed nothing, and the floor is holding the tile
        // on its own.**
        //
        // Not the same fault as no imagery at all, which is counted just below
        // just below. Here the tile *has* a layer, so every
        // instrument reads it as covered — and what it has is one coarse image
        // stretched over ground it does not describe, which at any depth is a
        // rectangle of flat colour with straight tile-aligned edges. That is a
        // different artefact from the ragged organic outlines of two surfaces
        // fighting, and it was mistaken for one.
        //
        // A rectangle that fails `is_visible` is inverted or empty, which the
        // arithmetic in `ImageryMosaic::coverage` should never produce for a
        // rect the mosaic was built from — so reaching here at all says the
        // geometry tile's rectangle is degenerate or crosses the antimeridian,
        // which `rectangle_from_obb` states is out of scope.
        if lane.is_ground() && layers.len() == floor_layers {
            tracing::warn!(
                z = terrain_level,
                west = rect.west,
                south = rect.south,
                east = rect.east,
                north = rect.north,
                dropped,
                wanted = level,
                got = mosaic.level,
                mosaic_tiles = mosaic.tile_count(),
                "MOSAIC LOST over this tile: one layer covers all of it, so the coverage \
                 view reads green where it should read blue, and the ground is one \
                 flat colour"
            );
        }

        // The uv set is the TILE's own space, and the mesh already stated it —
        // `to_decoded` carries it straight from the quantized mesh. It used to
        // be recovered here instead, by projecting every vertex back to a
        // longitude and measuring it against the tile's rectangle, which is
        // slower and tears at the antimeridian: see `tuile_terrain::surface_uvs`.
        // Every layer maps out of that space by its own affine transform, so the
        // vertices carry no imagery level and a layer can be swapped without
        // touching the geometry.
        // Ground with no imagery over it at all, painted so it cannot be
        // mistaken for anything else.
        //
        // The default base colour is white, so such a tile renders as a pale
        // patch — indistinguishable from haze, from a snowfield, or from a
        // texture that simply has not arrived. A colour no aerial photograph
        // contains says instead: *this tile was drawn, and nothing covered it*.
        // Which is a different fault from a tile that was never selected, and
        // the two were impossible to tell apart on screen.
        if lane.is_ground() && layers.is_empty() {
            tracing::warn!(
                z = terrain_level,
                west = rect.west,
                south = rect.south,
                east = rect.east,
                north = rect.north,
                wanted = level,
                got = mosaic.level,
                mosaic_tiles = mosaic.tile_count(),
                "NO IMAGERY over this tile: the drape is empty"
            );
            tuile_core::metrics::metrics().tiles_without_imagery.inc();
        }

        // **Do the layers actually reach the ground, or merely exist?**
        //
        // Every count above asks whether a layer is *present*. None asks whether
        // it covers, and those are different questions: the shader masks each
        // layer to its own coverage rectangle, so a tile can hold a full set of
        // visible layers and still show `UNCOVERED_GROUND` on every fragment.
        // That is a rectangle of flat dark blue with straight tile-aligned
        // edges — reported from the viewer, and invisible to every instrument
        // here, because `layers` was neither empty nor short.
        //
        // The union must reach both corners. `placed` gives the floor the whole
        // tile with `EDGE_REACH` past each side, so this can only fail if the
        // floor is missing *and* the mosaic's own rectangles fall short.
        if lane.is_ground() && !layers.is_empty() {
            let (mut umin, mut vmin) = (f32::INFINITY, f32::INFINITY);
            let (mut umax, mut vmax) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for l in &layers {
                umin = umin.min(l.coverage[0]);
                vmin = vmin.min(l.coverage[1]);
                umax = umax.max(l.coverage[2]);
                vmax = vmax.max(l.coverage[3]);
            }
            if umin > 0.0 || vmin > 0.0 || umax < 1.0 || vmax < 1.0 {
                tracing::warn!(
                    z = terrain_level,
                    layers = layers.len(),
                    umin,
                    vmin,
                    umax,
                    vmax,
                    "COVERAGE SHORT: the layers span u {umin}..{umax}, v {vmin}..{vmax} \
                     of a tile that is 0..1 in both — the rest draws UNCOVERED_GROUND"
                );
            }
        }
        let identity = match lane.identified_by() {
            Identified::Asked => asked,
            Identified::Served => tuile_core::raster::drape_identity_of(
                layer,
                layers.iter().map(|l| l.coord),
                self.opts.composed_at,
            ),
        };
        Ok(DrapeContent {
            layer,
            level: budget_level,
            tiles: layers,
            floor_tiles,
            identity,
            withheld: false,
        })
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<T: TerrainSource + 'static, I: ImageryProvider + 'static> TileLoader
    for PlanetaryLoader<T, I>
{
    /// Pulls the coarse pyramid into the store before the camera asks for it.
    ///
    /// Terrain and imagery both, level by level from the top, because the
    /// fallback chain needs both: a mesh with no imagery draws bare,
    /// imagery with no mesh draws nothing at all.
    ///
    /// Availability is consulted first for terrain, so ground the source does
    /// not cover costs no request. Imagery has no such oracle, and a level the
    /// provider declines is simply a miss — which the store remembers as
    /// cheaply as a hit.
    ///
    /// Bounded concurrency: this competes with the loads the picture is waiting
    /// on, and a warm-up that starves the first frame has defeated itself.
    /// The imagery being served: a switch of imagery is a change of what
    /// every tile's content is, which is exactly what an epoch says.
    ///
    /// Read by the server every step, so it is also where the decoded tiles
    /// of an imagery switched away from — the source's or a side lane's —
    /// are let go: at once, not at the next drape asked for.
    fn epoch(&self) -> u64 {
        drop(self.decoded_of(Lane::Source));
        let mut epoch = self.imagery.generation();
        // A switch of a side lane's imagery is a change of what its drapes
        // are too.
        for lane in [Lane::Substitute, Lane::Night] {
            if let Some(side) = self.side(lane) {
                drop(self.decoded_of(lane));
                epoch = epoch.wrapping_add(side.provider.generation());
            }
        }
        epoch
    }

    async fn warm_up(&self, through_level: u32) {
        use futures_util::stream::StreamExt;

        /// Few enough to leave the visible frontier its share of the pipe.
        const AT_ONCE: usize = 8;

        let started = tuile_core::metrics::stamp();
        let scheme = self.imagery.tiling_scheme();
        let mut terrain_tiles = 0u64;
        let mut imagery_tiles = 0u64;

        for level in 0..=through_level {
            // Terrain, over the geographic scheme the tree uses.
            let (tx, ty) = (
                self.scheme.root_tiles_x << level,
                self.scheme.root_tiles_y << level,
            );
            let coords: Vec<TileCoord> = (0..ty)
                .flat_map(|y| (0..tx).map(move |x| TileCoord::new(level, x, y)))
                .filter(|c| {
                    self.availability.range_count() == 0 || self.availability.is_available(*c)
                })
                .collect();
            terrain_tiles += coords.len() as u64;
            futures_util::stream::iter(coords)
                .for_each_concurrent(AT_ONCE, |c| async move {
                    let _ = self.terrain_bytes(c).await;
                })
                .await;

            // Imagery, over its own scheme, which may start deeper than 0.
            if self.opts.no_imagery || level < scheme.minimum_level {
                continue;
            }
            let (ix, iy) = scheme.tiles_at(level);
            let coords: Vec<ImageryCoord> = (0..iy)
                .flat_map(|y| (0..ix).map(move |x| ImageryCoord { level, x, y }))
                .collect();
            imagery_tiles += coords.len() as u64;
            futures_util::stream::iter(coords)
                .for_each_concurrent(AT_ONCE, |c| async move {
                    let _ = self.imagery_bytes(&scheme, c).await;
                })
                .await;
        }

        tracing::info!(
            through_level,
            terrain_tiles,
            imagery_tiles,
            seconds = started.elapsed().as_secs_f32(),
            "coarse pyramid warmed"
        );
    }

    async fn load(&self, id: TileId) -> Result<Loaded, LoadError> {
        let started = tuile_core::metrics::stamp();
        let (z, x, y) = id.terrain_coord();
        let coord = TileCoord::new(z, x, y);
        let qm = self.terrain_mesh(coord).await?;
        // The header already carries the tile's relief, so the surface a camera
        // is clamped against sharpens for free as the globe refines, and so do
        // the tree's bounding volumes (`TerrainTree::height_range`).
        self.heights
            .record_range(coord, qm.header.min_height, qm.header.max_height);
        let rect = self.scheme.tile_rect(coord);
        // The surface alone; the skirts it would need ride apart, for a
        // consumer with no stitch of its own (`to_ground`).
        let mut content = to_ground_with(&qm, &rect, self.opts.decode_normals);
        if !self.opts.no_imagery {
            for mesh in &mut content.meshes {
                // Terrain owns no base-colour texture: its drapes are the
                // ground, loaded on their own (`load_drape`). What shows
                // wherever no layer reaches is the colour of unremarkable
                // ground, so a gap of one pixel costs a pixel nobody notices
                // instead of announcing itself — `D` cycles to the coverage
                // view, which paints magenta there.
                mesh.material.base_color_texture = None;
                mesh.material.base_color_factor = UNCOVERED_GROUND;
            }
        }
        tuile_core::metrics::metrics()
            .load_seconds
            .record(started.elapsed());
        Ok(Loaded::Content(content))
    }

    /// The grid the terrain source makes the tile's mesh of, as it declares
    /// it ([`TerrainSource::vertices_per_side`]): what the budget counts
    /// the tile at before it lands.
    fn vertices_per_side(&self, id: TileId) -> Option<u32> {
        let (z, x, y) = id.terrain_coord();
        self.terrain
            .vertices_per_side(TileCoord::new(z, x, y))
            .and_then(|n| u32::try_from(n).ok())
    }

    /// The imagery that drapes a terrain tile: the provider's layer, and
    /// the night layer above it when there is one, each reaching as deep as
    /// its source serves over the tile's latitude.
    fn drapes(&self, id: TileId) -> Option<DrapeReach> {
        if self.opts.no_imagery {
            return None;
        }
        let (z, x, y) = id.terrain_coord();
        let rect = self.georect(TileCoord::new(z, x, y));
        let lat = 0.5 * (rect.south + rect.north);
        let reach = |lane: Lane, layer: LayerId| {
            let scheme = self.provider(lane).tiling_scheme();
            LayerReach {
                layer,
                max_level: (i64::from(scheme.maximum_level) - self.level_offset(&scheme, lat))
                    .max(0) as u32,
            }
        };
        let mut layers = vec![reach(Lane::Source, LayerId(0))];
        if self.night.is_some() {
            layers.push(reach(Lane::Night, NIGHT_LAYER));
        }
        Some(DrapeReach {
            texel_l0_m: self.texel_l0(),
            rect: tuile_core::budget::GeoRect {
                west: rect.west,
                south: rect.south,
                east: rect.east,
                north: rect.north,
            },
            layers,
            // The substitute's reach, on its own grid, when there is one.
            substitutes: self
                .substitute
                .as_ref()
                .map(|_| reach(Lane::Substitute, LayerId(0).substitute()))
                .into_iter()
                .collect(),
        })
    }

    async fn load_drape(
        &self,
        id: TileId,
        layer: LayerId,
        level: u32,
    ) -> Result<DrapeContent, LoadError> {
        let started = tuile_core::metrics::stamp();
        let drape = self.compose(id, layer, level).await?;
        tuile_core::metrics::metrics()
            .load_seconds
            .record(started.elapsed());
        Ok(drape)
    }

    /// Whether the terrain store holds a tile's mesh (or the ancestor it is
    /// built from, past the source's data), and whether the imagery store
    /// holds every tile of a drape: asked of their indexes, never read.
    fn holds(&self, r: ResourceId) -> Presence {
        let held = match r {
            ResourceId::Mesh(t) => {
                let (z, x, y) = t.terrain_coord();
                self.mesh_held(TileCoord::new(z, x, y))
            }
            ResourceId::Drape { tile, layer, level } => {
                // The coords first: choosing the floor reads the cache under
                // its own lock, which must not be held here yet. A floor of
                // another lane's (a substitute drape's) is asked of that
                // lane, one lock at a time.
                let lane = self.lane_of(layer);
                let (floor, coords) = self.drape_coords_of(lane, tile, level);
                let floor_lane = lane.floor();
                (floor_lane == lane || self.lane_holds(floor_lane, &[floor]))
                    && self.lane_holds(lane, &coords)
            }
            // A sea is derived on the GPU: no store holds one.
            ResourceId::Sea { .. } => false,
        };
        if held {
            Presence::Stored
        } else {
            Presence::Absent
        }
    }

    /// Noted as the loader changes what [`holds`](TileLoader::holds) reads
    /// — a decoded mesh or imagery tile kept or let go, a store's index
    /// changed by a fetch through this loader — and polled for what changes
    /// without it: the imagery switched, the availability grown.
    ///
    /// Not seen: an entry a store drops on its own (a disk tier's eviction,
    /// a store suspended, another writer's put). An answer it makes wrong is
    /// a hint the budget believes until the resource is loaded — its read
    /// then goes to the network under the local quota, once, and the load
    /// puts it back — or until a change near it is noted.
    fn store_events(&self) -> u64 {
        self.changes.count(self.imagery.generation(), |from, out| {
            self.availability.added_since(from, out)
        })
    }

    fn store_changes(
        &self,
        since: u64,
        asked: &[(ResourceId, Presence)],
        touched: &mut Vec<ResourceId>,
    ) -> u64 {
        self.store_events();
        self.changes.touched(since, asked, self, touched)
    }

    /// The terrain store's meshes; the imagery store's tiles of the layer
    /// served (layer 0), of its substitute and of the night layer, by
    /// imagery level.
    fn stored(&self, out: &mut tuile_core::budget::DiskTiers) -> bool {
        use tuile_core::budget::{layer_index, ByLevel, Class};
        let mut by = ByLevel::default();
        let mut known = self.terrain.stored(&mut by);
        out.add(Class::TerrainMesh, None, &by);
        let mut by = ByLevel::default();
        known |= self.imagery.stored(&mut by);
        out.add(Class::Drape, Some(layer_index(LayerId(0))), &by);
        for (side, layer) in [
            (&self.substitute, LayerId(0).substitute()),
            (&self.night, NIGHT_LAYER),
        ] {
            if let Some(s) = side {
                let mut by = ByLevel::default();
                known |= s.provider.stored(&mut by);
                out.add(Class::Drape, Some(layer_index(layer)), &by);
            }
        }
        known
    }
}

/// What the store events read of the loader as it is now.
impl<T: TerrainSource + 'static, I: ImageryProvider + 'static> store_log::Reads
    for PlanetaryLoader<T, I>
{
    fn rect(&self, t: TileCoord) -> GeoRect {
        self.georect(t)
    }

    /// As [`PlanetaryLoader::mesh_held`] climbs.
    fn stops(&self, t: TileCoord) -> bool {
        let decoded = self
            .meshes
            .lock()
            .map(|m| m.get(t).is_some())
            .unwrap_or(false);
        decoded || self.availability.range_count() == 0 || self.availability.is_available(t)
    }

    /// As [`PlanetaryLoader::drape_coords`] chooses them.
    fn levels(&self, t: TileCoord, level: u32) -> (u32, u32, u32) {
        let rect = self.georect(t);
        let scheme = self.imagery.tiling_scheme();
        let covering = scheme.containing_tile(&rect).level;
        let provider = self.provider_level(&scheme, level, 0.5 * (rect.south + rect.north));
        // A level of margin under the covering one: where the mosaic stops
        // coarsening is counted by its own ranges, which may take in a tile
        // the covering one's edge only touches.
        (
            FLOOR_LEVEL.max(scheme.minimum_level).min(covering),
            provider.min(covering).saturating_sub(1),
            provider,
        )
    }
}

/// The terrain quadtree of a parsed `layer.json`, as a boxed [`TileTree`].
pub fn terrain_tree(layer: LayerJson) -> Box<dyn TileTree> {
    Box::new(TerrainTree::new(layer))
}

/// Crosses an already-resolved terrain source and imagery provider into a
/// `(tree, loader, heights)` ready for `tuile_core::runtime::in_process_with`.
/// `layer` is the terrain's `layer.json` (the host resolves it). The loader
/// loads each terrain tile's mesh and, as resources of their own, its drapes
/// at the imagery level the session's budget asks for; the returned
/// [`TerrainHeights`] is the surface to hand a camera controller so it stays
/// above the ground. Pure: the host has already chosen backends + transport.
pub fn globe<T, I>(
    terrain: T,
    imagery: I,
    layer: LayerJson,
    opts: GlobeOptions,
) -> (Box<dyn TileTree>, Arc<dyn TileLoader>, Arc<TerrainHeights>)
where
    T: TerrainSource + 'static,
    I: ImageryProvider + 'static,
{
    globe_on(terrain, imagery, layer, opts, offload::inline())
}

/// [`globe`], with the decode and resample work placed explicitly.
///
/// A native host should pass an [`Offload`] backed by a real pool. `globe`'s
/// default runs that work on whichever thread polls the server, and since the
/// server is a single future that means one core doing the work of every load
/// in flight — measured at sixty-four loads outstanding and one thread busy.
pub fn globe_on<T, I>(
    terrain: T,
    imagery: I,
    layer: LayerJson,
    opts: GlobeOptions,
    offload: Arc<dyn Offload>,
) -> (Box<dyn TileTree>, Arc<dyn TileLoader>, Arc<TerrainHeights>)
where
    T: TerrainSource + 'static,
    I: ImageryProvider + 'static,
{
    let (tree, loader, heights, _) = globe_with_provenance(terrain, imagery, layer, opts, offload);
    (tree, loader, heights)
}

/// What [`globe_with_provenance`] hands back: [`globe_on`]'s three, and the
/// provenance record the loader fills.
pub type GlobeWithProvenance = (
    Box<dyn TileTree>,
    Arc<dyn TileLoader>,
    Arc<TerrainHeights>,
    Arc<Provenance>,
);

/// [`globe_on`], with the record of what each tile is made from: for a
/// consumer that will want to build the same tiles again from the same
/// source tiles, and so has to know which they were.
pub fn globe_with_provenance<T, I>(
    terrain: T,
    imagery: I,
    layer: LayerJson,
    opts: GlobeOptions,
    offload: Arc<dyn Offload>,
) -> GlobeWithProvenance
where
    T: TerrainSource + 'static,
    I: ImageryProvider + 'static,
{
    let provenance = Arc::new(Provenance::default());
    // One growing availability, shared by the tree (reader) and loader (writer):
    // the loader folds in each tile's `metadata` ranges, the tree refines on them.
    let scheme = GeographicTilingScheme::default();
    let availability = Arc::new(Availability::from_layer(
        &layer,
        scheme.root_tiles_x,
        scheme.root_tiles_y,
    ));
    // Divide the terrain as deep as the *imagery* can still be sharp on it, and
    // no deeper.
    //
    // The two are not independent: a tile carries imagery about a level or two
    // finer than its own match, so the only way to show the sharpest photography
    // a provider has is for the tiles under it to be smaller than the terrain
    // data goes. Past the imagery's own maximum, dividing buys smaller tiles and
    // identical pictures.
    //
    // This belongs here rather than in the tree because it is the one place that
    // holds both: the tree knows nothing about imagery, and the imagery provider
    // knows nothing about the quadtree it drapes.
    let deepest_useful = opts
        .max_level
        .unwrap_or_else(|| imagery.tiling_scheme().maximum_level);
    // The decoded height ranges bound the tree's volumes: the loader records
    // each tile's, the tree reads them (`TerrainTree::with_heights`).
    let heights = Arc::new(TerrainHeights::new(scheme));
    // The source, shared: the loader fetches through it, and the tree asks
    // it the one thing a tile's level does not say — how many vertices a
    // side the source lays where it serves the tile. A survey declaring 152
    // steps is priced at its own spacing, not at the 65-step convention a
    // server's mesh is authored under.
    let terrain = Arc::new(terrain);
    let grid = tuile_terrain::SourceGrid(Arc::clone(&terrain) as Arc<dyn TerrainSource>);
    let tree: Box<dyn TileTree> = Box::new(
        TerrainTree::with_availability(layer, Arc::clone(&availability))
            .with_max_level(deepest_useful)
            .with_heights(Arc::clone(&heights))
            .with_errors_allowed(opts.terrain_errors_allowed)
            .with_grid(Arc::new(grid)),
    );
    let (cache, meshes) = (opts.imagery_cache(), opts.mesh_cache());
    let substitute = opts.substitute.clone().map(|s| SideLane::of(s.0, &opts));
    let night = opts.night.clone().map(|n| SideLane::of(n.0, &opts));
    let loader: Arc<dyn TileLoader> = Arc::new(PlanetaryLoader {
        terrain,
        imagery,
        scheme,
        opts,
        cache: Mutex::new(cache),
        meshes: Mutex::new(meshes),
        fetching: ImageryInFlight::default(),
        substitute,
        night,
        building: TerrainInFlight::default(),
        changes: store_log::StoreLog::default(),
        availability,
        provenance: Arc::clone(&provenance),
        heights: Arc::clone(&heights),
        offload,
    });
    (tree, loader, heights, provenance)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two caches take their size from the options; the default is the
    /// 512 entries they have always held. A cache that ignored its option
    /// (or kept a literal) would hold 512 here and never let a tile go.
    #[test]
    fn the_loaders_caches_are_sized_by_the_options() {
        let defaults = GlobeOptions::default();
        assert_eq!(defaults.imagery_cache().cap, 512);
        assert_eq!(defaults.mesh_cache().cap, 512);

        let small = GlobeOptions {
            imagery_cache_tiles: 2,
            mesh_cache_tiles: 3,
            ..GlobeOptions::default()
        };
        let (mut imagery, meshes) = (small.imagery_cache(), small.mesh_cache());
        assert_eq!((imagery.cap, meshes.cap), (2, 3));

        let mut let_go = Vec::new();
        let tile = |x| ImageryCoord { level: 3, x, y: 0 };
        for x in 0..3 {
            let texture = Arc::new(DecodedTexture::from_rgba8(1, 1, vec![0; 4]));
            imagery.put(tile(x), texture, &mut |c, way| {
                if matches!(way, store_log::Way::LetGo) {
                    let_go.push(c);
                }
            });
        }
        assert_eq!(let_go, vec![tile(0)], "the oldest of three goes at two");
        assert_eq!(imagery.map.len(), 2);
        assert_eq!(meshes.order.len(), 0);
    }

    /// The loader compresses nothing unless its consumer asks.
    #[test]
    fn imagery_is_held_as_rgba8_by_default() {
        assert_eq!(
            GlobeOptions::default().imagery_plan.get(),
            tuile_core::texels::ImageryPlan::RGBA8
        );
        assert_eq!(
            GlobeOptions::default().stored_imagery,
            tuile_core::texels::StoredPlan::OFF
        );
    }

    /// One client choice sets both plans, from the same device; Off leaves
    /// the defaults.
    #[test]
    fn one_choice_sets_both_imagery_plans() {
        use tuile_core::texels::{GpuTextureCaps, ImageryCompression};
        let caps = GpuTextureCaps {
            bc: true,
            astc: false,
            compute: false,
        };
        for choice in [
            ImageryCompression::Off,
            ImageryCompression::Auto,
            ImageryCompression::Format(tuile_core::texels::BlockFormat::Bc7),
        ] {
            let o = GlobeOptions::default().with_imagery_compression(choice, caps);
            assert_eq!(o.imagery_plan.get(), choice.plan(caps), "{choice:?}");
            assert_eq!(o.stored_imagery, choice.stored(caps), "{choice:?}");
        }
        let off = GlobeOptions::default().with_imagery_compression(ImageryCompression::Off, caps);
        assert_eq!(
            off.imagery_plan.get(),
            GlobeOptions::default().imagery_plan.get()
        );
        assert_eq!(off.stored_imagery, GlobeOptions::default().stored_imagery);
    }

    /// A choice changed under a running session reaches the loader through
    /// the handle it shares: both plans, the stored one in place of the
    /// options' from then on, and every clone of the handle sees it.
    #[test]
    fn a_choice_changed_under_a_session_reaches_both_plans() {
        use tuile_core::texels::{GpuTextureCaps, ImageryCompression};
        let caps = GpuTextureCaps {
            bc: true,
            astc: false,
            compute: true,
        };
        let o = GlobeOptions::default().with_imagery_compression(ImageryCompression::Auto, caps);
        let loader_side = o.imagery_plan.clone();
        assert_eq!(
            loader_side.stored_or(o.stored_imagery),
            ImageryCompression::Auto.stored(caps),
            "the options' until a change"
        );
        o.imagery_plan.set(ImageryCompression::Off.plan(caps));
        o.imagery_plan
            .set_stored(ImageryCompression::Off.stored(caps));
        assert_eq!(loader_side.get(), ImageryCompression::Off.plan(caps));
        assert_eq!(
            loader_side.stored_or(o.stored_imagery),
            ImageryCompression::Off.stored(caps)
        );
        assert_ne!(
            ImageryCompression::Off.stored(caps),
            ImageryCompression::Auto.stored(caps),
            "the change is a change"
        );
    }

    /// An imagery provider that refuses everything and counts being asked.
    ///
    /// Refusing rather than serving is deliberate: this test's whole claim is
    /// that nothing is requested, so a provider that could satisfy a request
    /// would let the test pass for the wrong reason.
    struct CountingImagery(std::sync::atomic::AtomicUsize);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for CountingImagery {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::web_mercator()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(raster::RasterError::Image(format!(
                "{coord:?} was requested"
            )))
        }
    }

    /// A terrain source that has nothing, says so after a turn of the
    /// executor (so that loads overlap), and counts every request.
    struct Barren(std::sync::atomic::AtomicUsize);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl tuile_terrain::TerrainSource for Barren {
        async fn fetch_tile(
            &self,
            coord: TileCoord,
        ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError>
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut turned = false;
            futures_util::future::poll_fn(|cx| {
                if turned {
                    std::task::Poll::Ready(())
                } else {
                    turned = true;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
            Err(tuile_terrain::TerrainSourceError::no_such_tile(format!(
                "{coord:?}"
            )))
        }
    }

    /// **One terrain tile is asked for once at a time**, however many loads
    /// need it together: two siblings built from the same ancestors fetch
    /// each ancestor once between them — four requests, not six. A browser
    /// showed one terrain tile requested 23 times, many of them at once.
    #[test]
    fn concurrent_loads_ask_for_a_shared_ancestor_once() {
        let scheme = GeographicTilingScheme::default();
        let loader = PlanetaryLoader {
            terrain: Arc::new(Barren(std::sync::atomic::AtomicUsize::new(0))),
            imagery: CountingImagery(std::sync::atomic::AtomicUsize::new(0)),
            scheme,
            opts: GlobeOptions::default(),
            cache: Mutex::new(ImageryCache::new(8)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        };
        let (a, b) = futures_executor::block_on(futures_util::future::join(
            loader.terrain_mesh(TileCoord::new(2, 0, 0)),
            loader.terrain_mesh(TileCoord::new(2, 1, 0)),
        ));
        assert!(a.is_err() && b.is_err(), "the source has nothing");
        assert_eq!(
            loader.terrain.0.load(std::sync::atomic::Ordering::SeqCst),
            4,
            "two siblings, their parent and the root, once each"
        );
    }

    /// A metadata-driven terrain, Cesium World Terrain's shape in small: the
    /// layer knows the two roots, and each root's `metadata` reveals levels
    /// 1 to 3 everywhere. Every tile has data of its own, its maximum height
    /// its own ([`Revealing::max_of`]), and answers after its own number of
    /// executor turns: the order tiles land in is the test's to choose.
    struct Revealing {
        turns: HashMap<TileCoord, usize>,
        fetched: Mutex<Vec<TileCoord>>,
    }

    impl Revealing {
        const LAYER: &'static str = r#"{ "format": "quantized-mesh-1.0",
            "tiles": ["{z}/{x}/{y}.terrain"], "maxzoom": 3, "metadataAvailability": 10,
            "available": [[{"startX": 0, "startY": 0, "endX": 1, "endY": 0}]] }"#;

        /// A tile's own maximum height: higher at every level, so a tile
        /// built from its parent can never carry it.
        fn max_of(c: TileCoord) -> f32 {
            (100 * (c.level + 1)) as f32 + (c.x + c.y) as f32
        }

        /// Two triangles over the tile, rising from 0 to its maximum, and
        /// for a root the `metadata` extension revealing levels 1 to 3.
        fn tile(c: TileCoord) -> Vec<u8> {
            let scheme = GeographicTilingScheme::default();
            let rect = scheme.tile_rect(c);
            let (lon, lat) = rect.center();
            let centre = tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
                lon,
                lat,
                height: 0.0,
            })
            .to_array();
            let header = tuile_terrain::Header {
                center: centre,
                min_height: 0.0,
                max_height: Self::max_of(c),
                bounding_sphere_center: centre,
                bounding_sphere_radius: rect.height().max(rect.width()) * WGS84_A,
                horizon_occlusion: [0.0; 3],
            };
            let (u, v, height) = (
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
            );
            let edges = [vec![0, 2], vec![0, 1], vec![1, 3], vec![2, 3]];
            let mut bytes = tuile_terrain::decode::encode(
                &header,
                &u,
                &v,
                &height,
                &[0, 1, 2, 2, 1, 3],
                None,
                &edges,
            );
            if c.level == 0 {
                let levels: Vec<String> = (1..=3)
                    .map(|level| {
                        format!(
                            r#"[{{"startX": 0, "startY": 0, "endX": {}, "endY": {}}}]"#,
                            scheme.tiles_x(level) - 1,
                            scheme.tiles_y(level) - 1
                        )
                    })
                    .collect();
                let json = format!(r#"{{"available": [{}]}}"#, levels.join(","));
                let len = u32::try_from(json.len()).expect("short");
                bytes.push(4);
                bytes.extend_from_slice(&(len + 4).to_le_bytes());
                bytes.extend_from_slice(&len.to_le_bytes());
                bytes.extend_from_slice(json.as_bytes());
            }
            bytes
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl tuile_terrain::TerrainSource for Revealing {
        async fn fetch_tile(
            &self,
            coord: TileCoord,
        ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError>
        {
            self.fetched.lock().expect("fetched").push(coord);
            let mut left = self.turns.get(&coord).copied().unwrap_or(0);
            futures_util::future::poll_fn(|cx| {
                if left == 0 {
                    std::task::Poll::Ready(())
                } else {
                    left -= 1;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
            Ok(tuile_core::fetch::Fetched::undated(Self::tile(coord)))
        }
    }

    /// Every ordering of `n` items.
    fn permutations(n: usize) -> Vec<Vec<usize>> {
        if n == 0 {
            return vec![Vec::new()];
        }
        let mut out = Vec::new();
        for rest in permutations(n - 1) {
            for at in 0..=rest.len() {
                let mut p = rest.clone();
                p.insert(at, n - 1);
                out.push(p);
            }
        }
        out
    }

    /// **A tile is made of its own data whatever order the tiles land in.**
    ///
    /// Whether a metadata-driven layer has a tile is told by an ancestor's
    /// `metadata`. A tile asked for before that ancestor had landed — or
    /// after, while its reveal was held for the tree's next pass — was taken
    /// for absent, built from its parent, and kept that way: its relief, the
    /// ground a camera is placed over, was its parent's. The same flight
    /// grounded 300 m apart from one run to the next. Here every ordering of
    /// four answers, the root's included, with reveals folded at once and
    /// held as a session holds them, gives every tile its own maximum, each
    /// fetched once.
    #[test]
    fn a_tile_is_made_of_its_own_data_whatever_order_the_tiles_land_in() {
        let root = TileCoord::new(0, 0, 0);
        let wanted = [
            TileCoord::new(3, 5, 2),
            TileCoord::new(2, 2, 1),
            TileCoord::new(1, 1, 0),
        ];
        let tiles: Vec<TileCoord> = std::iter::once(root).chain(wanted).collect();
        let layer = LayerJson::from_slice(Revealing::LAYER.as_bytes()).expect("layer");
        for deferred in [false, true] {
            for order in permutations(tiles.len()) {
                let scheme = GeographicTilingScheme::default();
                let availability = Arc::new(Availability::from_layer(
                    &layer,
                    scheme.root_tiles_x,
                    scheme.root_tiles_y,
                ));
                if deferred {
                    availability.defer();
                }
                let loader = PlanetaryLoader {
                    terrain: Arc::new(Revealing {
                        turns: tiles.iter().zip(&order).map(|(c, k)| (*c, 3 * k)).collect(),
                        fetched: Mutex::default(),
                    }),
                    imagery: CountingImagery(std::sync::atomic::AtomicUsize::new(0)),
                    scheme,
                    opts: GlobeOptions::default(),
                    cache: Mutex::new(ImageryCache::new(8)),
                    meshes: Mutex::new(MeshCache::new(8)),
                    fetching: ImageryInFlight::default(),
                    substitute: None,
                    night: None,
                    building: TerrainInFlight::default(),
                    changes: store_log::StoreLog::default(),
                    availability,
                    provenance: Arc::default(),
                    heights: Arc::new(TerrainHeights::new(scheme)),
                    offload: offload::inline(),
                };
                let meshes = futures_executor::block_on(futures_util::future::join_all(
                    wanted.iter().map(|c| loader.terrain_mesh(*c)),
                ));
                for (c, mesh) in wanted.iter().zip(meshes) {
                    let mesh = mesh.expect("every tile has data");
                    assert_eq!(
                        mesh.header.max_height,
                        Revealing::max_of(*c),
                        "{c:?}, answers landing in the order {order:?}, reveals {}: \
                         made of its own data, not its parent's",
                        if deferred { "held" } else { "folded" }
                    );
                }
                let fetched = loader.terrain.fetched.lock().expect("fetched").clone();
                for c in &tiles {
                    assert_eq!(
                        fetched.iter().filter(|f| *f == c).count(),
                        1,
                        "{c:?} fetched once, order {order:?}; fetched {fetched:?}"
                    );
                }
            }
        }
    }

    /// A terrain source that is never reached: `drape` does not touch it.
    struct NoTerrain;

    /// **The terrain's allowance a host states reaches the globe's tree.**
    /// A tile not decoded yet is bounded by its parent's decoded range,
    /// widened by the allowance: the globe a host builds with a narrower one
    /// bounds that tile tighter, its default is the tree's. Deep enough
    /// (a parent at level 12, an error of some 19 m) that neither range
    /// reaches the global one, which bounds every widening.
    #[test]
    fn the_terrain_allowance_a_host_states_reaches_the_globes_tree() {
        assert_eq!(
            GlobeOptions::default().terrain_errors_allowed,
            tuile_terrain::tree::ERRORS_ALLOWED
        );
        let volume = |opts: GlobeOptions| {
            let layer = LayerJson::from_slice(Revealing::LAYER.as_bytes()).expect("layer");
            let imagery = CountingImagery(std::sync::atomic::AtomicUsize::new(0));
            let (tree, _, heights, _) =
                globe_with_provenance(NoTerrain, imagery, layer, opts, offload::inline());
            heights.record_range(TileCoord::new(12, 2048, 1024), 0.0, 100.0);
            format!(
                "{:?}",
                tree.properties(TileId::from_terrain(13, 4096, 2048))
                    .bounding_volume
            )
        };
        let default = volume(GlobeOptions::default());
        let stated = GlobeOptions {
            terrain_errors_allowed: tuile_terrain::tree::ERRORS_ALLOWED,
            ..GlobeOptions::default()
        };
        assert_eq!(volume(stated), default, "the same allowance, the same tree");
        let narrow = GlobeOptions {
            terrain_errors_allowed: 2.0,
            ..GlobeOptions::default()
        };
        assert_ne!(volume(narrow), default, "a narrower allowance is not heard");
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl tuile_terrain::TerrainSource for NoTerrain {
        async fn fetch_tile(
            &self,
            _coord: TileCoord,
        ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError>
        {
            unreachable!("drape never asks for terrain")
        }
    }

    fn a_loader(held: Option<HeldDrape>) -> PlanetaryLoader<NoTerrain, CountingImagery> {
        let scheme = GeographicTilingScheme::default();
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: CountingImagery(std::sync::atomic::AtomicUsize::new(0)),
            scheme,
            opts: GlobeOptions {
                deterministic_floor: true,
                composed_at: 2048,
                held_drape: held,
                ..GlobeOptions::default()
            },
            cache: Mutex::new(ImageryCache::new(8)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    /// The tile `some_ground` is.
    const GROUND: TileCoord = TileCoord {
        level: 8,
        x: 130,
        y: 90,
    };

    fn ground_id() -> TileId {
        TileId::from_terrain(GROUND.level, GROUND.x, GROUND.y)
    }

    fn drape_once(loader: &PlanetaryLoader<NoTerrain, CountingImagery>) -> Option<DrapeContent> {
        futures_executor::block_on(loader.compose(ground_id(), LayerId(0), 9)).ok()
    }

    /// An imagery set that is one flat shade everywhere, on the geographic
    /// grid.
    struct Painted(u8);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for Painted {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::geographic()
        }

        async fn fetch_tile_bytes(
            &self,
            _coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            let picture =
                image::RgbaImage::from_pixel(4, 4, image::Rgba([self.0, self.0, self.0, 255]));
            let mut png = std::io::Cursor::new(Vec::new());
            picture
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("a png");
            Ok(tuile_core::fetch::Fetched::undated(bytes::Bytes::from(
                png.into_inner(),
            )))
        }
    }

    /// Imagery that waits at a gate before it answers, and counts how often
    /// it is asked.
    struct GatedImagery {
        asked: std::sync::atomic::AtomicUsize,
        gate: Arc<futures_util::lock::Mutex<()>>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for GatedImagery {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::geographic()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _open = self.gate.lock().await;
            Painted(40).fetch_tile_bytes(coord).await
        }
    }

    fn gated_loader(
        gate: Arc<futures_util::lock::Mutex<()>>,
    ) -> PlanetaryLoader<NoTerrain, GatedImagery> {
        let scheme = GeographicTilingScheme::default();
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: GatedImagery {
                asked: std::sync::atomic::AtomicUsize::new(0),
                gate,
            },
            scheme,
            opts: GlobeOptions::default(),
            cache: Mutex::new(ImageryCache::new(64)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    /// **Asking whether a drape is held never waits on the loader's own
    /// cache.** The budget asks the presence oracle from inside its step,
    /// synchronously; choosing a drape's floor reads the decoded-imagery cache
    /// under its lock, and the question once held that same lock around it —
    /// a session that hung on its first step, with nothing in its log.
    #[test]
    fn asking_whether_a_drape_is_held_does_not_deadlock() {
        let gate = Arc::new(futures_util::lock::Mutex::new(()));
        let loader = Arc::new(gated_loader(gate));
        let asking = Arc::clone(&loader);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = asking.holds(ResourceId::drape(ground_id(), LayerId(0), 9));
            let _ = tx.send(answer);
        });
        let answer = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the presence query never returned");
        assert_eq!(answer, Presence::Absent, "nothing is stored anywhere");
    }

    const SHARED: ImageryCoord = ImageryCoord {
        level: 5,
        x: 40,
        y: 12,
    };

    /// **One imagery tile wanted by several terrain tiles at once is fetched
    /// once.** The askers that come second wait for the first one's answer,
    /// and all of them get the same texture.
    #[test]
    fn an_imagery_tile_asked_for_at_once_is_fetched_once() {
        let gate = Arc::new(futures_util::lock::Mutex::new(()));
        let loader = gated_loader(Arc::clone(&gate));
        let answers = futures_executor::block_on(async {
            let closed = gate.lock().await;
            let askers =
                futures_util::future::join_all((0..3).map(|_| loader.fetch_imagery(SHARED)));
            // Polled after every asker has been once: they are all waiting.
            let open = async {
                assert_eq!(loader.fetching.len(), 1, "one tile in flight");
                drop(closed);
            };
            futures_util::future::join(askers, open).await.0
        });
        assert_eq!(
            loader
                .imagery
                .asked
                .load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fetched once for three askers"
        );
        let textures: Vec<_> = answers
            .into_iter()
            .map(|a| a.expect("an answer").1)
            .collect();
        assert!(textures.iter().all(|t| Arc::ptr_eq(t, &textures[0])));
        assert_eq!(loader.fetching.len(), 0, "nothing left in flight");
    }

    /// Imagery that is late everywhere, and cannot be had where the column is
    /// odd. It waits at a gate first, and notes what it is asked.
    struct LateImagery {
        gate: Arc<futures_util::lock::Mutex<()>>,
        any_broken: bool,
        asked: Mutex<Vec<ImageryCoord>>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for LateImagery {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::geographic()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            self.asked.lock().expect("asked").push(coord);
            let _open = self.gate.lock().await;
            Err(if self.any_broken && coord.x % 2 == 1 {
                raster::RasterError::Provider("broken".into())
            } else {
                raster::RasterError::UnderWay("late".into())
            })
        }
    }

    fn late_loader(any_broken: bool) -> PlanetaryLoader<NoTerrain, LateImagery> {
        let scheme = GeographicTilingScheme::default();
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: LateImagery {
                gate: Arc::default(),
                any_broken,
                asked: Mutex::default(),
            },
            scheme,
            opts: GlobeOptions::default(),
            cache: Mutex::new(ImageryCache::new(64)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    /// **A late tile is under way for everyone who waits for it**: the kind
    /// is not lost where one fetch answers several askers.
    #[test]
    fn a_slow_tile_is_under_way_for_all_who_wait() {
        let loader = late_loader(false);
        let gate = Arc::clone(&loader.imagery.gate);
        let answers = futures_executor::block_on(async {
            let closed = gate.lock().await;
            let askers =
                futures_util::future::join_all((0..3).map(|_| loader.fetch_imagery(SHARED)));
            futures_util::future::join(askers, async { drop(closed) })
                .await
                .0
        });
        assert_eq!(loader.imagery.asked.lock().expect("asked").len(), 1);
        for answer in answers {
            assert!(matches!(answer, Err(LoadError::UnderWay(_))), "{answer:?}");
        }
    }

    /// **A drape with a tile that failed has failed**, although one before it
    /// is only late: a retry cannot make it whole.
    #[test]
    fn a_real_failure_counts_over_a_slow_tile() {
        for any_broken in [false, true] {
            let loader = late_loader(any_broken);
            let drape = futures_executor::block_on(loader.compose(ground_id(), LayerId(0), 9));
            let asked = loader.imagery.asked.lock().expect("asked").clone();
            assert_eq!(asked[0].x % 2, 0, "a late one comes first: {asked:?}");
            assert!(asked.iter().any(|c| c.x % 2 == 1), "{asked:?}");
            match drape {
                Err(LoadError::Failed(_)) => assert!(any_broken),
                Err(LoadError::UnderWay(_)) => assert!(!any_broken),
                other => panic!("{other:?}"),
            }
        }
    }

    /// **A shared fetch aborted with its leader is counted, and so is its
    /// restart.** A drape that leads an imagery fetch is cancelled while
    /// another waits on it: the fetch is aborted (`imagery_shared_aborted`)
    /// and the waiter asks the source again (`imagery_shared_restarted`),
    /// two requests for one tile — what a hand-over of the fetch would
    /// save. A leader cancelled with nobody waiting counts nothing.
    #[test]
    fn a_shared_fetch_aborted_with_its_leader_is_counted() {
        use std::future::Future;
        let m = tuile_core::metrics::metrics();
        let gate = Arc::new(futures_util::lock::Mutex::new(()));
        let loader = gated_loader(Arc::clone(&gate));
        let waker = futures_util::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        let closed = futures_executor::block_on(gate.lock());
        // Alone: cancelled with nobody waiting.
        let aborted = m.imagery_shared_aborted.get();
        let mut alone = Box::pin(loader.fetch_imagery(SHARED));
        assert!(alone.as_mut().poll(&mut cx).is_pending(), "at the gate");
        drop(alone);
        assert_eq!(m.imagery_shared_aborted.get(), aborted, "nobody waited");
        // Led, and waited on.
        let restarted = m.imagery_shared_restarted.get();
        let mut leader = Box::pin(loader.fetch_imagery(SHARED));
        assert!(leader.as_mut().poll(&mut cx).is_pending(), "leading");
        let mut waiter = Box::pin(loader.fetch_imagery(SHARED));
        assert!(waiter.as_mut().poll(&mut cx).is_pending(), "waiting");
        drop(leader);
        assert!(
            m.imagery_shared_aborted.get() > aborted,
            "the abort counted"
        );
        drop(closed);
        futures_executor::block_on(waiter).expect("the waiter's own fetch");
        assert!(
            m.imagery_shared_restarted.get() > restarted,
            "the restart counted"
        );
        assert_eq!(
            loader
                .imagery
                .asked
                .load(std::sync::atomic::Ordering::SeqCst),
            3,
            "asked by the lone one, the leader, and the waiter again"
        );
    }

    /// **The loader holds what it decodes as its consumer's plan says**, read
    /// at each decode: RGBA8 until a plan is set, then marked with the target
    /// the consumer's GPU encodes it into.
    #[test]
    fn decoded_imagery_follows_the_consumers_plan() {
        use tuile_core::texels::{ImageryEncode, ImageryFormat, ImageryPlan};
        let gate = Arc::new(futures_util::lock::Mutex::new(()));
        let loader = gated_loader(gate);
        let fetch = |c| {
            futures_executor::block_on(loader.fetch_imagery(c))
                .expect("a texture")
                .1
        };
        assert_eq!(fetch(SHARED).resident_format(), ImageryFormat::Rgba8);
        loader.opts.imagery_plan.set(ImageryPlan {
            target: ImageryFormat::Astc4x4,
            encode: ImageryEncode::Gpu,
        });
        let next = ImageryCoord { x: 41, ..SHARED };
        let planned = fetch(next);
        assert_eq!(planned.resident_format(), ImageryFormat::Astc4x4);
        assert!(planned.rgba8().is_some(), "still RGBA8: the GPU encodes it");
        assert_eq!(
            fetch(SHARED).resident_format(),
            ImageryFormat::Rgba8,
            "what was decoded before keeps its mark"
        );
    }

    /// The tones of the options are the ones a tile is decoded with.
    #[test]
    fn decoded_imagery_is_in_the_hosts_tone() {
        use tuile_core::tone::{Tone, Tones};
        let mut loader = gated_loader(Arc::default());
        let tone = Tone::through([([40; 3], 16)], &[(0, 16), (255, 16)]).expect("a tone");
        loader.opts.tones = Tones::new([tone]).expect("tones");
        let tex = futures_executor::block_on(loader.fetch_imagery(SHARED))
            .expect("a texture")
            .1;
        assert_eq!(tex.rgba8().expect("RGBA8")[..4], [16, 16, 16, 255]);
    }

    /// **A tile toned near black is not a provider's black "no data".** A
    /// tone that shows a sea dark — down to a grey a black tile has — keeps
    /// the tile itself: it is not counted black, nor drawn from its parent.
    #[test]
    fn a_tile_toned_near_black_is_kept() {
        use tuile_core::empty_imagery::BLACK_LEVEL;
        use tuile_core::tone::{Tone, Tones};
        let mut loader = gated_loader(Arc::default());
        let dark = BLACK_LEVEL - 1;
        let tone = Tone::through([([40; 3], dark)], &[(0, dark), (255, dark)]).expect("a tone");
        loader.opts.tones = Tones::new([tone]).expect("tones");
        let (at, tex) =
            futures_executor::block_on(loader.fetch_imagery(SHARED)).expect("a texture");
        assert_eq!(at, SHARED, "drawn from another tile");
        let pixels = tex.rgba8().expect("RGBA8");
        assert!(
            tuile_core::empty_imagery::is_black_rgba8(pixels),
            "toned dark"
        );
    }

    /// **The asker that fetches may be cancelled; the others are not left
    /// waiting on a fetch nobody makes.** The next one fetches instead.
    #[test]
    fn a_cancelled_fetch_hands_the_tile_to_the_next_asker() {
        use futures_util::FutureExt;
        let gate = Arc::new(futures_util::lock::Mutex::new(()));
        let loader = gated_loader(Arc::clone(&gate));
        let closed = futures_executor::block_on(gate.lock());
        let mut first = Box::pin(loader.fetch_imagery(SHARED));
        let mut second = Box::pin(loader.fetch_imagery(SHARED));
        assert!(
            first.as_mut().now_or_never().is_none(),
            "the first one fetches"
        );
        assert!(
            second.as_mut().now_or_never().is_none(),
            "the second one waits"
        );
        // The first one's terrain tile left the view.
        drop(first);
        drop(closed);
        let answer = futures_executor::block_on(second);
        assert!(answer.is_ok(), "{answer:?}");
        assert_eq!(
            loader
                .imagery
                .asked
                .load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the second asker fetched it itself"
        );
        assert_eq!(loader.fetching.len(), 0);
    }

    /// **After a switch, a drape is the new imagery and says so.**
    ///
    /// Two things have to hold, and each was a way for a switch to show
    /// nothing. The decode cache is keyed by tile address, so without turning
    /// it over the second drape is answered from the first one's tiles — the
    /// old picture, served as the new. And a consumer shares textures by
    /// `(source, coord)`, so a layer not stamped with its generation is handed
    /// the old texture still held by every tile not yet refreshed.
    #[test]
    fn a_switch_of_imagery_drapes_the_new_set_under_a_new_identity() {
        let switch = SwitchableImagery::new(Arc::new(Painted(10)));
        let scheme = GeographicTilingScheme::default();
        let loader = PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: switch.clone(),
            scheme,
            opts: GlobeOptions::default(),
            cache: Mutex::new(ImageryCache::new(64)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        };
        let drape = || {
            let content = futures_executor::block_on(loader.compose(ground_id(), LayerId(0), 9))
                .expect("a drape");
            assert!(!content.tiles.is_empty(), "nothing was draped");
            content
                .tiles
                .iter()
                .map(|layer| (layer.source, layer.coord, layer.texture.rgba8().unwrap()[0]))
                .collect::<Vec<_>>()
        };

        let before = drape();
        assert!(before
            .iter()
            .all(|(source, _, shade)| (*source, *shade) == (0, 10)));
        assert_eq!(TileLoader::epoch(&loader), 0);

        assert!(
            !loader.cache.lock().unwrap().map.is_empty(),
            "the first drape decoded its tiles"
        );
        assert_eq!(switch.switch_to(Arc::new(Painted(200))), 1);
        assert_eq!(
            TileLoader::epoch(&loader),
            1,
            "the loader's epoch is the imagery's"
        );
        // The server reads the epoch every step: from then on nothing of
        // the old imagery is kept decoded, whether or not a drape is asked.
        assert_eq!(
            loader.cache.lock().unwrap().map.len(),
            0,
            "the old imagery's decoded tiles outlived the switch"
        );
        let after = drape();
        // The same ground, so the same tile addresses — and none of the old
        // pixels, and none of the old identities.
        assert_eq!(
            after.iter().map(|(_, coord, _)| *coord).collect::<Vec<_>>(),
            before
                .iter()
                .map(|(_, coord, _)| *coord)
                .collect::<Vec<_>>(),
        );
        for (source, coord, shade) in &after {
            assert_eq!(
                *shade, 200,
                "{coord:?} was served from the old imagery's cache"
            );
            assert_eq!(
                *source, 1,
                "{coord:?} still carries the old imagery's identity"
            );
        }
    }

    /// A drape the consumer already holds costs **nothing**: no request leaves.
    ///
    /// Not "is served from the cache" — not asked for at all. The HTTP cache
    /// already spares the network for a second look at the same imagery tile,
    /// and it still pays the JPEG decode, the reprojection and the mosaic
    /// compose every time. Those are the expensive halves, and on an orbit that
    /// re-selects nearly the same ground every frame they are almost all of the
    /// imagery work.
    #[test]
    fn a_held_drape_is_never_requested() {
        let loader = a_loader(Some(HeldDrape::new(|_, _| true)));
        let content = drape_once(&loader).expect("a withheld drape");
        assert_eq!(
            loader.imagery.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the loader asked for imagery it was told the consumer holds"
        );
        assert!(
            content.withheld,
            "nothing was fetched and nothing says why — this is bare ground"
        );
        assert!(content.tiles.is_empty(), "no layers were attached");
    }

    /// And the same ground, unheld, does ask — otherwise the test above would
    /// pass over a drape that was never going to fetch anything anyway.
    #[test]
    fn an_unheld_drape_is_requested_as_it_always_was() {
        let loader = a_loader(Some(HeldDrape::new(|_, _| false)));
        let content = drape_once(&loader);
        assert!(
            loader.imagery.0.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "nothing was requested for a drape nobody holds"
        );
        // The provider refuses everything, so the drape fails; it is not
        // reported withheld.
        assert!(
            content.is_none_or(|c| !c.withheld),
            "nothing was withheld, so the flag must stay clear"
        );
    }

    /// The floor a bulk render uses depends on the ground, and on nothing else.
    ///
    /// This is the property a batch render is reproducible *because of*.
    /// `coarse_floor` deliberately consults the imagery cache — a viewer should
    /// spend the sharpest ancestor it already holds rather than blur ground it
    /// could show — and "what it already holds" is a function of the order
    /// concurrent loads finished and of what a bounded LRU evicted. The floor
    /// then changes between runs, the drape key changes with it, and the
    /// composed pixels change underneath an identical selection.
    ///
    /// Measured before this existed, 2026-09-10: two bakes of one scene, one
    /// warm cache, identical settings, selecting exactly the same 80 and 60
    /// tiles — and 16 of the 80 draped differently. Afterwards the two packs
    /// were byte-identical.
    ///
    /// What this does **not** cover: that `drape` calls `floor_under` at all.
    /// That single call site is held only by the end-to-end measurement above
    /// (`tuile-bake` twice, then `cmp`), because covering it in a unit test
    /// would mean a `PlanetaryLoader` over fake quantized-mesh and imagery
    /// sources, which does not exist here yet.
    #[test]
    fn the_bulk_floor_is_a_function_of_the_ground_and_nothing_else() {
        let scheme = raster::TilingScheme::web_mercator();
        let rect = inset(
            &scheme,
            ImageryCoord {
                level: 12,
                x: 2100,
                y: 1500,
            },
        );

        let fixed = fixed_floor(&scheme, &rect);
        assert_eq!(
            fixed.level,
            FLOOR_LEVEL.max(scheme.minimum_level),
            "the bulk floor is the pinned level, which is always resident"
        );
        // An empty cache and a full one must answer the same, because the
        // cache is not consulted at all.
        assert_eq!(fixed, fixed_floor(&scheme, &rect));

        // …and it is an ancestor of the tile, not some other patch of Earth.
        let deepest = scheme.containing_tile(&rect);
        let up = deepest.level - fixed.level;
        assert_eq!((deepest.x >> up, deepest.y >> up), (fixed.x, fixed.y));

        // The interactive floor is the one that moves: given a cache holding a
        // deeper ancestor it answers differently, which is exactly why a bake
        // must not use it.
        let cache = Mutex::new(ImageryCache::new(8));
        let empty_answer = coarse_floor(&scheme, &rect, &cache);
        assert_eq!(empty_answer, fixed, "with nothing cached, both agree");
        let deeper = ImageryCoord {
            level: fixed.level + 3,
            x: deepest.x >> (deepest.level - (fixed.level + 3)),
            y: deepest.y >> (deepest.level - (fixed.level + 3)),
        };
        cache.lock().expect("cache").put(
            deeper,
            Arc::new(DecodedTexture::from_rgba8(1, 1, vec![255, 255, 255, 255])),
            &mut |_, _| {},
        );
        assert_eq!(
            coarse_floor(&scheme, &rect, &cache),
            deeper,
            "the interactive floor follows the cache — the behaviour a viewer \
             wants and a bake cannot have"
        );
        assert_eq!(
            fixed_floor(&scheme, &rect),
            fixed,
            "and the bulk floor does not move when the cache does"
        );

        // The dispatch, which is the behaviour. Proving the two functions do
        // what they say proves nothing about which one a bulk render gets.
        let bulk = GlobeOptions {
            deterministic_floor: true,
            ..GlobeOptions::default()
        };
        let interactive = GlobeOptions::default();
        assert_eq!(bulk.floor_under(&scheme, &rect, &cache), fixed);
        assert_eq!(interactive.floor_under(&scheme, &rect, &cache), deeper);
    }

    /// Draping asks for the mosaic at a level and gets back at most the layer
    /// budget, whatever the level asked for — the coarsening is what keeps the
    /// shader's binding count a promise rather than a hope.
    /// A rect strictly inside `coord`, so tile ranges never pick up the
    /// boundary neighbours.
    fn inset(scheme: &raster::TilingScheme, coord: ImageryCoord) -> GeoRect {
        let r = scheme.tile_rect(coord);
        let (w, h) = (r.width() * 0.01, r.height() * 0.01);
        GeoRect {
            west: r.west + w,
            east: r.east - w,
            // v grows southward: north > south.
            south: r.south + h,
            north: r.north - h,
        }
    }

    #[test]
    fn a_drape_never_asks_for_more_layers_than_a_draw_can_bind() {
        let scheme = tuile_core::raster::TilingScheme::web_mercator();
        let rect = GeoRect {
            west: 0.100,
            south: 0.200,
            east: 0.104,
            north: 0.206,
        };
        // Every budget a device can produce, not one written down here: the
        // floor, the ceiling, and the WebGPU baseline in between. The coarsening
        // has to hold for all of them, because which one is in force is decided
        // by the machine the viewer happens to run on.
        for budget in [
            raster::MIN_IMAGERY_SLOTS,
            raster::imagery_slots(16),
            raster::USEFUL_IMAGERY_SLOTS,
        ] {
            for level in 0..=scheme.maximum_level {
                let mosaic = scheme.mosaic_at_level(&rect, level, budget);
                assert!(
                    mosaic.tile_count() <= u64::from(budget),
                    "budget {budget}, level {level} produced {} layers",
                    mosaic.tile_count()
                );
            }
        }
    }

    /// **The host's ceiling on the slots, and its draws, decide how wide a
    /// mosaic may be: coarsen at one draw, spill at several.**
    ///
    /// The mosaic is capped at what one draw binds less the floor's slot.
    /// With the 9 a phone asks for, a drape that wants more than 8 tiles
    /// steps back a level (the ground waits at a coarser level, never bare);
    /// with draws allowed the same drape keeps its level and the renderer
    /// draws the tile again for the rest. The default is one draw, as ever.
    #[test]
    fn the_slot_ceiling_and_the_draws_bound_the_mosaic() {
        let scheme = tuile_core::raster::TilingScheme::web_mercator();
        let rect = GeoRect {
            west: 0.100,
            south: 0.200,
            east: 0.104,
            north: 0.206,
        };
        // A level whose full mosaic does not fit in one draw of 9, and fits
        // in the four draws of 9 the renderer allows.
        let count = |level| scheme.mosaic_at_level(&rect, level, u32::MAX).tile_count();
        let wanted = (0..=scheme.maximum_level)
            .find(|&level| (9..=35).contains(&count(level)))
            .expect("some level needs between 9 and 35 tiles");
        let full = count(wanted);

        let options = |ceiling: u32, draws: u32| {
            let options = GlobeOptions {
                imagery_draws: draws,
                ..GlobeOptions::default()
            };
            // A device that binds a hundred: the ceiling decides.
            options.imagery_slots.set_from_device_capped(100, ceiling);
            options
        };
        let phone = options(raster::MIN_IMAGERY_SLOTS, 1);
        assert_eq!(phone.imagery_slots.get(), 9);
        assert_eq!(phone.mosaic_layers(), 8);
        let coarse = scheme.mosaic_at_level(&rect, wanted, phone.mosaic_layers());
        assert!(
            coarse.level < wanted,
            "one draw of 9 coarsens: {full} tiles"
        );
        assert!(coarse.tile_count() <= 8);

        // Draws enough for the whole mosaic: the level is kept.
        let draws = (full as u32 + 1).div_ceil(9);
        let spilled = options(raster::MIN_IMAGERY_SLOTS, draws);
        assert_eq!(spilled.mosaic_layers(), 9 * draws - 1);
        let kept = scheme.mosaic_at_level(&rect, wanted, spilled.mosaic_layers());
        assert_eq!(kept.level, wanted);
        assert_eq!(kept.tile_count(), full);
        // Drawn again no more often than the renderer will: the floor's slot
        // and the mosaic fit `draws` passes of 9.
        assert!(
            raster::imagery_passes(kept.tile_count() as usize + 1, 9) <= raster::MAX_IMAGERY_PASSES
        );

        // The default ceiling is 25: a wide device gets 24 for the mosaic. The
        // draws asked for are bounded by what the renderer does.
        let desktop = options(raster::USEFUL_IMAGERY_SLOTS, DEFAULT_IMAGERY_PASSES);
        assert_eq!(desktop.mosaic_layers(), 24);
        let greedy = options(raster::MIN_IMAGERY_SLOTS, u32::MAX);
        assert_eq!(greedy.mosaic_layers(), 9 * raster::MAX_IMAGERY_PASSES - 1);
        let none = options(raster::MIN_IMAGERY_SLOTS, 0);
        assert_eq!(none.mosaic_layers(), 8, "never fewer than one draw");
        // Unbounded (the bake's) stays unbounded.
        let bulk = GlobeOptions {
            imagery_draws: raster::MAX_IMAGERY_PASSES,
            ..GlobeOptions::default()
        };
        bulk.imagery_slots.set_unbounded();
        assert_eq!(bulk.mosaic_layers(), u32::MAX - 1);
    }

    /// **The detected budget never exceeds what the device said it would bind.**
    ///
    /// The failure this guards is a validation error at the first draw, on some
    /// machine that is not this one: a shader is generated for `n` slots, the
    /// bind-group layout declares `n` textures, and the device refuses the
    /// pipeline because `n` is more than its stage allows. Nothing about it is
    /// visible on a Metal box reporting 128.
    #[test]
    fn the_budget_fits_inside_what_the_device_reports() {
        // 16 is both the WebGPU baseline and the WebGL2 floor; 128 is Metal.
        //
        // Nothing below 10 is covered, and deliberately: the floor is 9 slots
        // plus the base colour, so a device offering fewer cannot host this
        // renderer at all and the clamp would hand back a number larger than
        // what it said it would bind. No such device is reachable — WebGL2
        // guarantees 16 — so this is a documented edge rather than a case.
        for reported in [16u32, 32, 128, 1024] {
            let slots = raster::imagery_slots(reported);
            assert!(
                slots < reported,
                "device offers {reported} textures, budget asked for {slots} \
                 — and one of them is the tile's own base colour"
            );
            assert!(
                slots >= raster::MIN_IMAGERY_SLOTS,
                "budget {slots} is below the 3x3 a drape needs to be correct"
            );
            assert!(
                slots <= raster::USEFUL_IMAGERY_SLOTS,
                "budget {slots} spends more fetches per fragment than coarsening costs"
            );
        }
    }

    /// A loader over flat imagery and a terrain store, holding `cap`
    /// decoded imagery tiles.
    fn store_loader(cap: usize) -> PlanetaryLoader<StoredTerrain, Painted> {
        let scheme = GeographicTilingScheme::default();
        PlanetaryLoader {
            terrain: Arc::new(StoredTerrain::default()),
            imagery: Painted(40),
            scheme,
            opts: GlobeOptions::default(),
            cache: Mutex::new(ImageryCache::new(cap)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    /// A terrain store with nothing behind it: a fetch answers that the
    /// tile does not exist, and the store remembers the absence, as
    /// `CachedTerrain` does.
    #[derive(Default)]
    struct StoredTerrain(Mutex<std::collections::HashSet<TileCoord>>);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl tuile_terrain::TerrainSource for StoredTerrain {
        async fn fetch_tile(
            &self,
            coord: TileCoord,
        ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError>
        {
            self.0.lock().expect("store").insert(coord);
            Err(tuile_terrain::TerrainSourceError::no_such_tile(format!(
                "{coord:?}"
            )))
        }

        fn holds(&self, coord: TileCoord) -> bool {
            self.0.lock().expect("store").contains(&coord)
        }
    }

    /// The store events' answer about `asked` (with the answers they were
    /// given) since `since`.
    fn touched<T: tuile_terrain::TerrainSource + 'static, I: ImageryProvider + 'static>(
        loader: &PlanetaryLoader<T, I>,
        since: u64,
        asked: &[(ResourceId, Presence)],
    ) -> Vec<ResourceId> {
        let mut out = Vec::new();
        loader.store_changes(since, asked, &mut out);
        out
    }

    /// **A drape's imagery decoded, then let go, is a store event each time,
    /// naming that drape and not one elsewhere; and the answer follows.**
    /// The cache holds one drape's tiles: composing a drape on the other
    /// side of the globe lets the first one's go.
    #[test]
    fn a_drapes_imagery_kept_and_let_go_are_store_events() {
        let here = ResourceId::drape(ground_id(), LayerId(0), 9);
        let far = TileId::from_terrain(GROUND.level, 3 * GROUND.x, GROUND.y);
        let there = ResourceId::drape(far, LayerId(0), 9);
        let cap = store_loader(1)
            .drape_coords_of(Lane::Source, ground_id(), 9)
            .1
            .len();
        let loader = store_loader(cap);
        let start = loader.store_events();
        assert_eq!(loader.holds(here), Presence::Absent);
        assert_eq!(loader.store_events(), start, "asking is no event");
        futures_executor::block_on(loader.compose(ground_id(), LayerId(0), 9)).expect("drape");
        let kept = loader.store_events();
        assert!(
            kept > start,
            "keeping the drape's imagery is no store event"
        );
        assert_eq!(
            touched(
                &loader,
                start,
                &[(here, Presence::Absent), (there, Presence::Absent)]
            ),
            vec![here]
        );
        assert_eq!(loader.holds(here), Presence::Stored);
        futures_executor::block_on(loader.compose(far, LayerId(0), 9)).expect("drape");
        assert!(loader.store_events() > kept);
        assert!(
            touched(
                &loader,
                kept,
                &[(here, Presence::Stored), (there, Presence::Stored)]
            )
            .contains(&here),
            "letting the drape's imagery go is no event about it"
        );
        assert_eq!(loader.holds(here), Presence::Absent);
        assert_eq!(
            touched(&loader, loader.store_events(), &[(here, Presence::Stored)]),
            vec![]
        );
    }

    /// **A terrain tile the store comes to hold is a store event about its
    /// mesh and those built from it, not about a tile that reads its own.**
    /// The source has levels 1 to 3 everywhere and nothing in them, so the
    /// tile and its ancestors to level 1 are fetched (each stored as
    /// absent). A level-5 tile under it climbs to it — its own level and
    /// the one above are not the source's — and is touched; a level-3 tile
    /// elsewhere reads its own tile, and is not.
    #[test]
    fn a_terrain_tile_stored_is_a_store_event_about_the_meshes_built_from_it() {
        let loader = store_loader(8);
        let every = |level: u32| AvailabilityRange {
            start_x: 0,
            start_y: 0,
            end_x: (2 << level) - 1,
            end_y: (1 << level) - 1,
        };
        loader
            .availability
            .add_descendant_ranges(0, &[vec![every(1)], vec![every(2)], vec![every(3)]]);
        let at = TileCoord::new(3, 4, 2);
        let mesh = |c: TileCoord| ResourceId::Mesh(TileId::from_terrain(c.level, c.x, c.y));
        let asked = [
            mesh(at),
            mesh(TileCoord::new(5, 17, 9)),
            mesh(TileCoord::new(3, 12, 2)),
        ];
        let start = loader.store_events();
        assert_eq!(loader.holds(asked[0]), Presence::Absent);
        assert_eq!(loader.holds(asked[1]), Presence::Absent);
        let _ = futures_executor::block_on(loader.terrain_mesh(at));
        assert!(loader.store_events() > start);
        assert_eq!(
            touched(&loader, start, &asked.map(|r| (r, Presence::Absent))),
            asked[..2].to_vec()
        );
        assert_eq!(loader.holds(asked[0]), Presence::Stored);
        assert_eq!(loader.holds(asked[1]), Presence::Stored);
        // The source turns out to have level 4 too: the level-5 tile now
        // climbs to a tile the store does not hold.
        let seen = loader.store_events();
        loader
            .availability
            .add_descendant_ranges(3, &[vec![every(4)]]);
        assert!(
            loader.store_events() > seen,
            "availability revealed is no event"
        );
        let answers = [
            (asked[0], Presence::Stored),
            (asked[1], Presence::Stored),
            (asked[2], Presence::Absent),
        ];
        assert_eq!(touched(&loader, seen, &answers), vec![asked[1]]);
        assert_eq!(loader.holds(asked[1]), Presence::Absent);
        // A mesh decoded at a tile the store holds is no event; one decoded
        // where the store holds nothing touches what climbs to it.
        let quad = || {
            Arc::new(tuile_terrain::QuantizedMesh {
                header: tuile_terrain::Header {
                    center: [0.0; 3],
                    min_height: 0.0,
                    max_height: 1.0,
                    bounding_sphere_center: [0.0; 3],
                    bounding_sphere_radius: 1.0,
                    horizon_occlusion: [0.0; 3],
                },
                u: vec![0.0, 1.0, 0.0],
                v: vec![0.0, 0.0, 1.0],
                height: vec![0.0; 3],
                indices: vec![0, 1, 2],
                normals: None,
                edges: [vec![], vec![], vec![], vec![]],
                metadata_available: None,
                watermask: None,
                cut: 0,
            })
        };
        let seen = loader.store_events();
        loader.keep_mesh(at, quad());
        assert_eq!(
            loader.store_events(),
            seen,
            "a stored tile decoded is an event"
        );
        loader.keep_mesh(TileCoord::new(4, 8, 4), quad());
        assert!(loader.store_events() > seen);
        let answers = [
            (asked[0], Presence::Stored),
            (asked[1], Presence::Absent),
            (asked[2], Presence::Absent),
        ];
        assert_eq!(touched(&loader, seen, &answers), vec![asked[1]]);
        assert_eq!(loader.holds(asked[1]), Presence::Stored);
    }

    /// Flat imagery behind a store holding the tiles listed.
    struct StoredImagery(Mutex<std::collections::HashSet<ImageryCoord>>);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for StoredImagery {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::geographic()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            Painted(40).fetch_tile_bytes(coord).await
        }

        fn holds(&self, coord: ImageryCoord) -> bool {
            self.0.lock().expect("store").contains(&coord)
        }
    }

    /// **A stored imagery tile decoded is an event only while the floor
    /// under it is not held**: decoded, it may become a drape's floor in
    /// place of one that is not held, or, let go, give the floor back to
    /// it. Under a held floor it changes no answer.
    #[test]
    fn a_stored_imagery_tile_decoded_is_an_event_while_its_floor_is_not_held() {
        let scheme = GeographicTilingScheme::default();
        let loader = PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: StoredImagery(Mutex::default()),
            scheme,
            opts: GlobeOptions::default(),
            cache: Mutex::new(ImageryCache::new(8)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        };
        let imagery = loader.imagery.tiling_scheme();
        let tile = ImageryCoord {
            level: FLOOR_LEVEL + 3,
            x: 40,
            y: 20,
        };
        let floor = ImageryCoord {
            level: FLOOR_LEVEL,
            x: 5,
            y: 2,
        };
        let tex = || Arc::new(DecodedTexture::from_rgba8(1, 1, vec![0, 0, 0, 255]));
        loader.imagery.0.lock().expect("store").insert(tile);
        let seen = loader.store_events();
        loader.keep_imagery(&mut loader.decoded(), &imagery, tile, tex());
        assert!(loader.store_events() > seen, "its floor is not held");
        loader.decoded().map.clear();
        loader.decoded().order.clear();
        loader.imagery.0.lock().expect("store").insert(floor);
        let seen = loader.store_events();
        loader.keep_imagery(&mut loader.decoded(), &imagery, tile, tex());
        assert_eq!(loader.store_events(), seen, "its floor is held");
    }

    /// A picture a source sends in place of imagery, as one was found
    /// stored in a JPEG layer: a pale square with an icon on it, which
    /// nothing after the source can tell from a photograph of pale ground.
    const PLACEHOLDER: &[u8] =
        include_bytes!("../../tuile-core/tests/fixtures/no-imagery/placeholder.png");
    /// A black tile, as one was found stored.
    const BLACK: &[u8] = include_bytes!("../../tuile-core/tests/fixtures/no-imagery/black.jpg");

    /// What the `Bay` below declares it answers where it has no imagery:
    /// the two pictures above, by their exact bytes. A source states this of
    /// itself; the engine is told.
    fn bay_declares() -> tuile_core::empty_imagery::NoImagery {
        tuile_core::empty_imagery::NoImagery {
            pictures: std::borrow::Cow::Owned(
                [PLACEHOLDER, BLACK]
                    .iter()
                    .map(|body| tuile_core::empty_imagery::KnownEmpty {
                        len: body.len(),
                        digest: tuile_core::empty_imagery::digest(body),
                    })
                    .collect(),
            ),
        }
    }

    fn jpeg(picture: image::RgbImage) -> bytes::Bytes {
        let mut out = std::io::Cursor::new(Vec::new());
        picture
            .write_to(&mut out, image::ImageFormat::Jpeg)
            .expect("a jpeg");
        bytes::Bytes::from(out.into_inner())
    }

    /// Water at dusk: dark, and a picture all the same.
    fn dark() -> bytes::Bytes {
        jpeg(image::RgbImage::from_fn(64, 64, |x, y| {
            let n = ((x * 7 + y * 13) % 9) as u8;
            image::Rgb([n, n + 2, n + 5])
        }))
    }

    /// A bay: the imagery at level `from` and below is `finest` — what a
    /// store holds there — and every coarser level a real picture. Stamped
    /// as a store's index stamps when `stamped`.
    struct Bay {
        finest: bytes::Bytes,
        stamped: bool,
        from: u32,
    }

    const BAY_LEVEL: u32 = 5;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for Bay {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::geographic()
        }

        fn no_imagery(&self) -> tuile_core::empty_imagery::NoImagery {
            bay_declares()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            if coord.level >= self.from {
                return Ok(tuile_core::fetch::Fetched::undated(self.finest.clone()));
            }
            Painted(40).fetch_tile_bytes(coord).await
        }

        async fn fetch_tile_stamp(&self, coord: ImageryCoord) -> tuile_core::storage::Stamp {
            if !self.stamped {
                return tuile_core::storage::Stamp::Unknown;
            }
            let bytes = match self.fetch_tile_bytes(coord).await {
                Ok(f) => f.value,
                Err(_) => return tuile_core::storage::Stamp::Absent,
            };
            tuile_core::storage::Stamp::Present(tuile_core::storage::ValueStamp {
                digest: tuile_core::empty_imagery::digest(&bytes),
                width: 256,
                height: 256,
            })
        }
    }

    fn bay_loader(finest: &[u8], stamped: bool) -> PlanetaryLoader<NoTerrain, Bay> {
        bay_from(finest, stamped, BAY_LEVEL)
    }

    fn bay_from(finest: &[u8], stamped: bool, from: u32) -> PlanetaryLoader<NoTerrain, Bay> {
        let scheme = GeographicTilingScheme::default();
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: Bay {
                finest: bytes::Bytes::copy_from_slice(finest),
                stamped,
                from,
            },
            scheme,
            opts: GlobeOptions {
                imagery_by_stamp: stamped,
                ..GlobeOptions::default()
            },
            cache: Mutex::new(ImageryCache::new(8)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    /// The tile asked for in the bay, and the one above it.
    const IN_THE_BAY: ImageryCoord = ImageryCoord {
        level: BAY_LEVEL,
        x: 33,
        y: 9,
    };

    fn served(loader: &PlanetaryLoader<NoTerrain, Bay>, c: ImageryCoord) -> ImageryCoord {
        let (at, tex) = futures_executor::block_on(loader.fetch_imagery(c))
            .expect("never nothing: a picture of the ground is served");
        // Never black ground: what is served covers the tile, and has texels.
        assert!(tex.width > 0 && tex.height > 0, "{c:?}: an empty texture");
        let side = 1u64 << (c.level - at.level);
        assert_eq!((c.x / side, c.y / side), (at.x, at.y), "it covers {c:?}");
        at
    }

    /// **What stands for no imagery is stood over**: the provider's
    /// placeholder or a black tile, by their bytes, are not draped; the
    /// ground stands on the tile above, as for any absence.
    #[test]
    fn the_placeholder_and_a_black_tile_are_stood_over_for_the_parent() {
        for (what, finest) in [
            ("placeholder", PLACEHOLDER.to_vec()),
            ("bing black", BLACK.to_vec()),
            (
                "other black",
                jpeg(image::RgbImage::from_pixel(64, 64, image::Rgb([0, 0, 0]))).to_vec(),
            ),
        ] {
            let loader = bay_loader(&finest, false);
            assert_eq!(
                served(&loader, IN_THE_BAY),
                parent_of(IN_THE_BAY),
                "{what}: the parent's picture"
            );
        }
    }

    /// The same by reference: the stamp of the placeholder or of the black
    /// tile, a digest and no bytes, is the absence it stands for.
    #[test]
    fn the_stamp_of_what_stands_for_no_imagery_is_stood_over() {
        for finest in [PLACEHOLDER, BLACK] {
            let loader = bay_loader(finest, true);
            assert_eq!(served(&loader, IN_THE_BAY), parent_of(IN_THE_BAY));
        }
    }

    /// A dark picture is a picture: kept where it is, by bytes and by stamp.
    #[test]
    fn dark_ground_is_draped() {
        for stamped in [false, true] {
            let loader = bay_loader(&dark(), stamped);
            assert_eq!(served(&loader, IN_THE_BAY), IN_THE_BAY, "stamped {stamped}");
        }
    }

    /// At the coarsest level there is nothing above to stand on: a black
    /// tile is drawn rather than nothing.
    #[test]
    fn at_the_coarsest_level_black_is_kept_rather_than_nothing() {
        // Black from the top down: nothing anywhere to stand on.
        let loader = bay_from(BLACK, false, 0);
        let top = ImageryCoord {
            level: 0,
            x: 1,
            y: 0,
        };
        assert_eq!(served(&loader, top), top);
        // And below it, black stands on black up to the top: still ground.
        assert_eq!(served(&loader, IN_THE_BAY), top);
    }

    /// A flat shade that logs what it is asked, absent at and below level
    /// `absent_from`, or unreachable.
    struct Logged {
        shade: u8,
        absent_from: u32,
        unreachable: bool,
        asked: Mutex<Vec<ImageryCoord>>,
    }

    impl Logged {
        fn new(shade: u8) -> Arc<Self> {
            Arc::new(Logged {
                shade,
                absent_from: u32::MAX,
                unreachable: false,
                asked: Mutex::new(Vec::new()),
            })
        }
        fn asked(&self) -> Vec<ImageryCoord> {
            self.asked.lock().expect("asked").clone()
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for Logged {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::geographic()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            self.asked.lock().expect("asked").push(coord);
            if self.unreachable {
                return Err(RasterError::Fetch(FetchError::Io {
                    url: url::Url::parse("https://substitute.invalid/").expect("a url"),
                    message: "unreachable".to_owned(),
                }));
            }
            if coord.level >= self.absent_from {
                return Err(RasterError::Fetch(FetchError::NotFound(
                    url::Url::parse(&format!("https://substitute.invalid/{}", coord.level))
                        .expect("a url"),
                )));
            }
            Painted(self.shade).fetch_tile_bytes(coord).await
        }
    }

    /// A loader over `source`, with `substitute` as its substitute lane.
    fn lane_loader(
        source: &Arc<Logged>,
        substitute: Option<&Arc<Logged>>,
    ) -> PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>> {
        let scheme = GeographicTilingScheme::default();
        let source: Arc<dyn ImageryProvider> = Arc::clone(source) as Arc<dyn ImageryProvider>;
        let sub = substitute.map(|s| SubstituteImagery(Arc::clone(s) as Arc<dyn ImageryProvider>));
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: Held(source),
            scheme,
            opts: GlobeOptions {
                substitute: sub.clone(),
                ..GlobeOptions::default()
            },
            cache: Mutex::new(ImageryCache::new(64)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: sub.map(|s| SideLane {
                provider: s.0,
                cache: Mutex::new(ImageryCache::new(64)),
                fetching: ImageryInFlight::default(),
            }),
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    fn drape_of(
        loader: &PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>>,
        layer: LayerId,
    ) -> Result<DrapeContent, LoadError> {
        futures_executor::block_on(loader.load_drape(ground_id(), layer, 9))
    }

    /// **A floor its source lacks is placed where the ancestor that stands
    /// in for it lies**: its texture spans the ancestor's rectangle, and is
    /// placed by that rectangle — not by the floor's own, which would
    /// stretch a texture four times the floor's area over the floor's.
    #[test]
    fn a_floor_served_by_its_ancestor_is_placed_where_the_ancestor_lies() {
        let source = Arc::new(Logged {
            shade: 200,
            absent_from: FLOOR_LEVEL,
            unreachable: false,
            asked: Mutex::new(Vec::new()),
        });
        let loader = lane_loader(&source, None);
        let drape = drape_of(&loader, LayerId(0)).expect("a drape");
        assert_eq!(drape.floor_tiles, 1);
        let floor = &drape.tiles[0];
        assert_eq!(floor.coord.level, FLOOR_LEVEL - 1, "its parent stood in");
        let scheme = raster::TilingScheme::geographic();
        let rect_of = |c: ImageryCoord| scheme.tile_rect(c);
        let ground = loader.georect(GROUND);
        let placed = |c| {
            raster::ImageryLayer::placed(
                floor.coord,
                Arc::clone(&floor.texture),
                &ground,
                &rect_of(c),
            )
        };
        let served = placed(floor.coord);
        assert_eq!(
            (floor.translation, floor.scale),
            (served.translation, served.scale),
            "placed by the rectangle of the tile served"
        );
        let own = fixed_floor(&scheme, &ground);
        assert_eq!(own.level, FLOOR_LEVEL, "the floor asked for");
        assert_ne!(
            (served.translation, served.scale),
            (placed(own).translation, placed(own).scale),
            "the two rectangles place it apart"
        );
    }

    /// One flat shade, on the Web Mercator grid.
    struct MercatorPainted(u8);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for MercatorPainted {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme::web_mercator()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            Painted(self.0).fetch_tile_bytes(coord).await
        }
    }

    /// A loader over Web Mercator imagery, deterministic floor and all.
    fn mercator_loader() -> PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>> {
        let scheme = GeographicTilingScheme::default();
        let source: Arc<dyn ImageryProvider> = Arc::new(MercatorPainted(150));
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: Held(source),
            scheme,
            opts: GlobeOptions {
                deterministic_floor: true,
                ..GlobeOptions::default()
            },
            cache: Mutex::new(ImageryCache::new(64)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: None,
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
        }
    }

    /// Where a layer reads its texture at the latitude `lat` of the
    /// geometry tile `rect`, along v (0 the texture's north edge, 1 its
    /// south): what its placement makes of that latitude.
    fn texture_v_at(layer: &raster::ImageryLayer, rect: &GeoRect, lat: f64) -> f64 {
        let tile_v = (rect.north - lat) / rect.height();
        tile_v * f64::from(layer.scale[1]) + f64::from(layer.translation[1])
    }

    /// A terrain rectangle as the imagery's geography.
    fn as_imagery_rect(r: tuile_terrain::GeoRect) -> GeoRect {
        GeoRect {
            west: r.west,
            south: r.south,
            east: r.east,
            north: r.north,
        }
    }

    /// The geometry tile the mosaic pairs with imagery level `level` at
    /// `lat`, longitude 10°: the coarsest tile of the terrain grid holding
    /// that place whose mosaic is not coarsened below `level`
    /// (`TilingScheme::mosaic_at_level`, crates/tuile-core/src/raster.rs:453:
    /// a drape steps its level down until its tiles fit `max_tiles`).
    fn paired_tile(
        scheme: &raster::TilingScheme,
        level: u32,
        lat: f64,
        max_tiles: u32,
    ) -> (GeoRect, raster::ImageryMosaic) {
        use std::f64::consts::{FRAC_PI_2, PI, TAU};
        let grid = GeographicTilingScheme::default();
        let lon = 10f64.to_radians();
        let at = |t: u32| {
            let rows = 1u64 << t;
            let y = (((lat + FRAC_PI_2) / PI * rows as f64).floor() as u64).min(rows - 1);
            let x = ((lon + PI) / TAU * (2 * rows) as f64).floor() as u64;
            let rect = as_imagery_rect(grid.tile_rect(TileCoord::new(t, x, y)));
            (rect, scheme.mosaic_at_level(&rect, level, max_tiles))
        };
        // A terrain tile of level 60 is finer than any imagery tile: the
        // last one tried is never coarsened.
        (0..60u32)
            .map(at)
            .find(|(_, mosaic)| mosaic.level == level)
            .unwrap_or_else(|| at(60))
    }

    /// What holding a placement in `f32` may cost at the latitude it is read:
    /// each of `scale` and `translation` rounded once, to within half an ULP
    /// (2^-24 of itself), and the `f64` arithmetic around them.
    fn f32_placement_bound(scale: f64, tile_v: f64, translation: f64) -> f64 {
        let size = (scale * tile_v).abs() + translation.abs();
        size * (2f64.powi(-24) + 8.0 * f64::EPSILON) + 8.0 * f64::EPSILON
    }

    /// **An outer row is placed by its true rectangle at every level**: from
    /// level 1 to the deepest a tiling scheme can state
    /// (`TilingScheme::MAX_LEVEL`), north and south, over the geometry tile
    /// the mosaic pairs it with, the row's polar edge reads the texture's
    /// outer edge, to within what holding the placement in `f32` costs there
    /// ([`f32_placement_bound`]), and the layer covers that tile on to its
    /// polar edge. The row's polar edge is the limit of Web Mercator, to the
    /// last bits of an `f64`.
    #[test]
    fn an_outer_row_places_the_limit_on_its_edge_at_every_level() {
        use raster::MERCATOR_MAX_LAT as LIMIT;
        let scheme = raster::TilingScheme {
            maximum_level: raster::TilingScheme::MAX_LEVEL,
            ..raster::TilingScheme::web_mercator()
        };
        let max_tiles = GlobeOptions::default().mosaic_layers();
        let texture = Arc::new(DecodedTexture::from_rgba8(1, 1, vec![9, 9, 9, 255]));
        for level in 1..=raster::TilingScheme::MAX_LEVEL {
            let rows = scheme.tiles_at(level).1;
            for (north, limit) in [(true, LIMIT), (false, -LIMIT)] {
                let (tile, mosaic) = paired_tile(&scheme, level, limit, max_tiles);
                assert_eq!(
                    mosaic.level, level,
                    "no terrain tile is paired with {level}"
                );
                let y = if north { 0 } else { rows - 1 };
                let coord = ImageryCoord {
                    level,
                    x: mosaic.x0,
                    y,
                };
                assert!(
                    mosaic.y0 <= y && y < mosaic.y0 + u64::from(mosaic.rows),
                    "level {level}: the paired mosaic {mosaic:?} holds no row {y}"
                );
                let own = scheme.tile_rect(coord);
                let (edge_lat, edge) = if north {
                    (own.north, 0.0)
                } else {
                    (own.south, 1.0)
                };
                assert!(
                    (edge_lat - limit).abs() <= 4.0 * f64::EPSILON,
                    "level {level}: the row ends at {edge_lat}, not at the limit {limit}"
                );
                let layer = placed_to_the_pole(coord, Arc::clone(&texture), &tile, &own, rows);
                let tile_v = (tile.north - edge_lat) / tile.height();
                let at = texture_v_at(&layer, &tile, edge_lat);
                let bound = f32_placement_bound(
                    f64::from(layer.scale[1]),
                    tile_v,
                    f64::from(layer.translation[1]),
                );
                assert!(
                    (at - edge).abs() <= bound,
                    "level {level}, row {y}: the edge reads v = {at}, not {edge} within {bound} \
                     (scale {})",
                    layer.scale[1]
                );
                let reaches = if north {
                    layer.coverage[1] <= 0.0
                } else {
                    layer.coverage[3] >= 1.0
                };
                assert!(
                    reaches,
                    "level {level}, row {y}: coverage {:?} stops short of the tile's polar edge",
                    layer.coverage
                );
            }
        }
    }

    /// **How far `f32` can carry an outer row's placement, and how far the
    /// mosaic asks it to.** A drape holds at most `max_tiles` imagery tiles,
    /// so a geometry tile (as wide as it is tall, on the geographic grid)
    /// spans at most `max_tiles` columns of its imagery level; a Web
    /// Mercator row is as tall, in latitude, as a column is wide times the
    /// cosine of its latitude, least at the limit. The scale between them,
    /// the tile's height over the row's, is therefore at most
    /// `max_tiles / cos(limit)`, wherever the tile lies, the cap included.
    ///
    /// Asserted: the scales the mosaic really makes for the outer rows, over
    /// every terrain level, stay within that bound; at the bound the
    /// placement costs less than half a texel; and the margin, printed. The
    /// bound grows with the slots the device binds, which only the device
    /// limits ([`raster::imagery_slots_capped`]): the slot count past which
    /// half a texel is lost is printed with it.
    #[test]
    fn the_largest_scale_the_mosaic_makes_is_placed_within_half_a_texel() {
        use raster::MERCATOR_MAX_LAT as LIMIT;
        use std::f64::consts::{FRAC_PI_2, PI, TAU};
        let scheme = raster::TilingScheme {
            maximum_level: raster::TilingScheme::MAX_LEVEL,
            ..raster::TilingScheme::web_mercator()
        };
        let texels = f64::from(scheme.tile_size);
        let max_tiles = GlobeOptions::default().mosaic_layers();
        let largest = f64::from(max_tiles) / LIMIT.cos();
        // At the edge the tile reads, `|scale · tile_v| + |translation|` is at
        // most twice the scale and one.
        let cost = |scale: f64| f32_placement_bound(scale, 1.0, scale + 1.0) * texels;

        let grid = GeographicTilingScheme::default();
        let mut seen = 0.0f64;
        for t in 0..=40u32 {
            let rows = 1u64 << t;
            for lat in [LIMIT, -LIMIT, 89.9f64.to_radians(), -89.9f64.to_radians()] {
                let y = (((lat + FRAC_PI_2) / PI * rows as f64).floor() as u64).min(rows - 1);
                let rect = as_imagery_rect(grid.tile_rect(TileCoord::new(t, 0, y)));
                let mosaic =
                    scheme.mosaic_at_level(&rect, raster::TilingScheme::MAX_LEVEL, max_tiles);
                let outer = scheme.tiles_at(mosaic.level).1 - 1;
                for row in [0, outer] {
                    let own = scheme.tile_rect(ImageryCoord {
                        level: mosaic.level,
                        x: mosaic.x0,
                        y: row,
                    });
                    seen = seen.max(rect.height() / own.height());
                }
            }
        }
        let (at_bound, at_seen) = (cost(largest), cost(seen));
        // Solving `cost(max_tiles / cos(limit)) = 1/2` for the slots, with
        // `max_tiles = slots × MAX_IMAGERY_PASSES − 1`.
        let scale_at_half = (0.5 / texels / 2f64.powi(-24) - 1.0) / 2.0;
        let slots_at_half =
            (scale_at_half * LIMIT.cos() + 1.0) / f64::from(raster::MAX_IMAGERY_PASSES);
        println!(
            "outer rows: largest scale made {seen:.1} ({at_seen:.4} texel), bound \
             {largest:.1} for {max_tiles} tiles a drape ({at_bound:.4} texel, {:.0}x under half \
             a texel); half a texel is lost past {slots_at_half:.0} slots a draw",
            0.5 / at_bound
        );
        // The scales are read off rectangles in `f64`: a row at the deepest
        // level is the difference of two latitudes near the limit, each to
        // within an ULP, over its own height.
        let finest_row = TAU / (1u64 << raster::TilingScheme::MAX_LEVEL) as f64 * LIMIT.cos();
        let read_off = 4.0 * f64::EPSILON * LIMIT / finest_row;
        assert!(
            seen <= largest * (1.0 + read_off),
            "the mosaic made a scale of {seen}, past the bound {largest} (read to {read_off})"
        );
        assert!(
            at_bound < 0.5,
            "at the bound the placement costs {at_bound} texel"
        );
    }

    /// **Past the limit of Web Mercator, the row at the limit is prolonged
    /// to the pole, the same row at every level.** A geometry tile on the
    /// polar row of the terrain grid, at several levels, draped from Web
    /// Mercator imagery: every layer of the grid's outer row — the coarse
    /// floor as the sharp tiles — reads its texture's outer edge at the
    /// limit's latitude, whatever its level, and covers the tile on to the
    /// pole, where the clamping sampler holds that edge. Placed by a
    /// rectangle widened to the pole instead, a row is stretched to it by a
    /// factor its level sets, and the limit falls inside the texture at a
    /// different place at each level: the same coast in rings.
    #[test]
    fn past_the_limit_the_outer_row_is_prolonged_alike_at_every_level() {
        use raster::MERCATOR_MAX_LAT as LIMIT;
        let loader = mercator_loader();
        let scheme = raster::TilingScheme::web_mercator();
        for (north, level) in [(true, 2u32), (true, 4), (true, 6), (false, 3), (false, 5)] {
            let rows_terrain = 1u64 << level;
            let y = if north { rows_terrain - 1 } else { 0 };
            let tile = TileCoord::new(level, 3, y);
            let rect = loader.georect(tile);
            let id = TileId::from_terrain(level, 3, y);
            for wanted in [level, level + 3] {
                let drape = futures_executor::block_on(loader.load_drape(id, LayerId(0), wanted))
                    .expect("a drape");
                let outer: Vec<_> = drape
                    .tiles
                    .iter()
                    .filter(|t| {
                        let rows = scheme.tiles_at(t.coord.level).1;
                        if north {
                            t.coord.y == 0
                        } else {
                            t.coord.y + 1 == rows
                        }
                    })
                    .collect();
                assert!(
                    !outer.is_empty() && drape.floor_tiles == 1,
                    "level {level}, wanted {wanted}: no layer of the outer row"
                );
                let (limit, edge) = if north { (LIMIT, 0.0) } else { (-LIMIT, 1.0) };
                for layer in outer {
                    let at = texture_v_at(layer, &rect, limit);
                    assert!(
                        (at - edge).abs() < 1.0e-4,
                        "level {level}, wanted {wanted}, {:?}: the limit reads v = {at}, \
                         not the texture's edge {edge}",
                        layer.coord
                    );
                    // Covering the tile on to the pole: never absent there.
                    let reaches = if north {
                        layer.coverage[1] <= 0.0
                    } else {
                        layer.coverage[3] >= 1.0
                    };
                    assert!(
                        reaches,
                        "level {level}, wanted {wanted}, {:?}: coverage {:?} stops short of \
                         the pole",
                        layer.coord, layer.coverage
                    );
                }
            }
        }
    }

    /// **Coarse imagery lands where it lies, well short of the poles too.**
    /// The first and last rows of a coarse Web Mercator level reach far
    /// from the poles: level 1's span the equator to the limit, level 2's
    /// from 66.5°, level 3's from 79.2°. Over terrain tiles of levels 0 to
    /// 3 holding 40°, 72° and 81°, north and south, draped at their own
    /// level and up to three finer, every layer holding that latitude reads
    /// the texel of its own latitude.
    ///
    /// And the fixture sees the fault it guards: at each latitude, some of
    /// those layers are outer rows that, placed as if they reached the pole
    /// (`to_the_pole`'s rectangle), read more than 0.1° off (2.2° south of
    /// 40°N on level 1's first row).
    #[test]
    fn coarse_imagery_lands_at_its_own_latitude() {
        use std::f64::consts::{FRAC_PI_2, PI, TAU};
        let loader = mercator_loader();
        let scheme = raster::TilingScheme::web_mercator();
        let lon = 10f64.to_radians();
        for lat in [40.0f64, 72.0, 81.0, -40.0, -72.0, -81.0] {
            let phi = lat.to_radians();
            let mut bites = 0;
            for t in 0..=3u32 {
                let rows = 1u64 << t;
                let y = (((phi + FRAC_PI_2) / PI * rows as f64).floor() as u64).min(rows - 1);
                let x = ((lon + PI) / TAU * (2 * rows) as f64).floor() as u64;
                let terrain = TileCoord::new(t, x, y);
                let rect = loader.georect(terrain);
                let id = TileId::from_terrain(t, x, y);
                for wanted in t..=t + 3 {
                    let drape =
                        futures_executor::block_on(loader.load_drape(id, LayerId(0), wanted))
                            .expect("a drape");
                    for layer in &drape.tiles {
                        let own = scheme.tile_rect(layer.coord);
                        if !(own.south <= phi && phi <= own.north) {
                            continue;
                        }
                        let read = own.north - texture_v_at(layer, &rect, phi) * own.height();
                        assert!(
                            (read - phi).to_degrees().abs() < 0.01,
                            "{lat}° on terrain {terrain:?} draped at {wanted}, {:?} reads the \
                             texel of {}°",
                            layer.coord,
                            read.to_degrees()
                        );
                        let rows_of = scheme.tiles_at(layer.coord.level).1;
                        let reach = to_the_pole(own, layer.coord, rows_of);
                        let old = own.north - (reach.north - phi) / reach.height() * own.height();
                        if (old - phi).to_degrees().abs() > 0.1 {
                            bites += 1;
                        }
                    }
                }
            }
            assert!(
                bites > 0,
                "{lat}°: no layer the old placement put off: the fixture guards nothing"
            );
        }
    }

    /// **A substitute drape is its own picture**: its mosaic asked of the
    /// substitute and stamped with the substitute's bit, its floor the
    /// source's, its identity another than the source drape's of the same
    /// tile and level. The source drape asks the substitute nothing.
    #[test]
    fn a_substitute_drape_is_composed_from_the_substitute_over_the_source_floor() {
        let (source, sub) = (Logged::new(200), Logged::new(60));
        let loader = lane_loader(&source, Some(&sub));
        let plain = drape_of(&loader, LayerId(0)).expect("the source drape");
        assert!(
            sub.asked().is_empty(),
            "the source drape asked the substitute"
        );
        assert!(plain.tiles.iter().all(|t| t.source == 0));
        let asked_before = source.asked().len();
        let drape = drape_of(&loader, LayerId(0).substitute()).expect("the substitute drape");
        assert!(!sub.asked().is_empty());
        assert_eq!(drape.floor_tiles, 1);
        assert_eq!(drape.tiles[0].source, 0, "the floor is the source's");
        assert!(drape.tiles[1..]
            .iter()
            .all(|t| t.source & raster::SUBSTITUTE_SOURCE != 0));
        assert!(drape.tiles[1..]
            .iter()
            .all(|t| t.texture.rgba8().and_then(|p| p.first()) == Some(&60)));
        assert_eq!(
            source.asked().len(),
            asked_before,
            "the source asked again for a substitute drape"
        );
        assert_ne!(drape.identity, plain.identity);
        let reach = loader.drapes(ground_id()).expect("draped");
        assert_eq!(
            reach.substitute(LayerId(0)),
            Some(reach.layers[0].max_level)
        );
    }

    /// **By default there is no substitute**: none reported, none asked.
    #[test]
    fn without_a_substitute_none_is_reported_or_asked() {
        let source = Logged::new(200);
        let loader = lane_loader(&source, None);
        assert!(loader
            .drapes(ground_id())
            .expect("draped")
            .substitutes
            .is_empty());
        // A substitute layer asked of a loader without one is the source.
        let drape = drape_of(&loader, LayerId(0).substitute()).expect("drape");
        assert!(drape.tiles.iter().all(|t| t.source == 0));
    }

    /// **An absent substitute stands on its own ancestor, never on the
    /// source**; absent all the way up, the tile is left to the source
    /// floor — a drape, never an empty one, never an error.
    #[test]
    fn an_absent_substitute_stands_on_its_ancestor_then_on_the_floor() {
        let source = Logged::new(200);
        let sub = Arc::new(Logged {
            absent_from: 7,
            ..Arc::try_unwrap(Logged::new(60)).ok().expect("one")
        });
        let loader = lane_loader(&source, Some(&sub));
        let before = source.asked().len();
        let drape = drape_of(&loader, LayerId(0).substitute()).expect("a drape");
        let mosaic = &drape.tiles[drape.floor_tiles..];
        assert!(!mosaic.is_empty());
        assert!(mosaic.iter().all(|t| t.coord.level < 7), "its ancestor");
        let floor_only = drape.floor_tiles;
        assert!(
            source.asked().len() <= before + floor_only,
            "the source retried for a substitute tile"
        );
        let nowhere = Arc::new(Logged {
            absent_from: 0,
            ..Arc::try_unwrap(Logged::new(60)).ok().expect("one")
        });
        let loader = lane_loader(&source, Some(&nowhere));
        let drape = drape_of(&loader, LayerId(0).substitute()).expect("a drape");
        assert_eq!(drape.tiles.len(), 1, "the floor alone");
        assert_eq!(drape.tiles[0].source, 0);
    }

    /// **An unreachable substitute fails its drape** — so the session backs
    /// off from it — and the source's drapes are untouched.
    #[test]
    fn an_unreachable_substitute_fails_its_drape_only() {
        let source = Logged::new(200);
        let sub = Arc::new(Logged {
            unreachable: true,
            ..Arc::try_unwrap(Logged::new(60)).ok().expect("one")
        });
        let loader = lane_loader(&source, Some(&sub));
        assert!(drape_of(&loader, LayerId(0).substitute()).is_err());
        assert!(drape_of(&loader, LayerId(0)).is_ok());
        let m = tuile_core::metrics::metrics()
            .layer
            .of(tuile_core::metrics::LayerRole::Substitute);
        assert!(m.errors.get() > 0, "the substitute's errors counted");
    }

    /// Night lights on a geographic grid of 320-texel tiles, levels 3 to 7,
    /// as a store keeps them: each tile one shade of grey its coord names
    /// (never black), black everywhere when `black`, absent at and below
    /// level `absent_from`; every tile asked logged.
    struct NightTiles {
        base: u8,
        black: bool,
        absent_from: u32,
        asked: Mutex<Vec<ImageryCoord>>,
    }

    /// The finest level [`NightTiles`] serves.
    const NIGHT_FINEST: u32 = 7;

    impl NightTiles {
        fn new(base: u8) -> Arc<Self> {
            Self::with(base, false, u32::MAX)
        }

        fn with(base: u8, black: bool, absent_from: u32) -> Arc<Self> {
            Arc::new(NightTiles {
                base,
                black,
                absent_from,
                asked: Mutex::new(Vec::new()),
            })
        }

        /// The shade of tile `c`: its own, so a texel says which tile it is
        /// from.
        fn shade(&self, c: ImageryCoord) -> u8 {
            let n = u64::from(self.base) + u64::from(c.level) * 31 + c.x * 7 + c.y * 3;
            4 + (n % 240) as u8
        }

        fn asked(&self) -> Vec<ImageryCoord> {
            self.asked.lock().expect("asked").clone()
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for NightTiles {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            raster::TilingScheme {
                tile_size: 320,
                minimum_level: 3,
                maximum_level: NIGHT_FINEST,
                ..raster::TilingScheme::geographic()
            }
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            self.asked.lock().expect("asked").push(coord);
            if coord.level >= self.absent_from {
                return Err(RasterError::Fetch(FetchError::NotFound(
                    url::Url::parse(&format!("https://night.invalid/{}", coord.level))
                        .expect("a url"),
                )));
            }
            let shade = if self.black { 0 } else { self.shade(coord) };
            let picture = image::GrayImage::from_pixel(8, 8, image::Luma([shade]));
            let mut png = std::io::Cursor::new(Vec::new());
            picture
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("a png");
            Ok(tuile_core::fetch::Fetched::undated(bytes::Bytes::from(
                png.into_inner(),
            )))
        }
    }

    /// A loader over `source`, with `night` as its night lane.
    fn night_loader(
        source: &Arc<Logged>,
        night: Option<Arc<dyn ImageryProvider>>,
    ) -> PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>> {
        night_loader_held(source, night, None)
    }

    /// [`night_loader`], asking `held` what a consumer holds.
    fn night_loader_held(
        source: &Arc<Logged>,
        night: Option<Arc<dyn ImageryProvider>>,
        held: Option<HeldDrape>,
    ) -> PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>> {
        let scheme = GeographicTilingScheme::default();
        let source: Arc<dyn ImageryProvider> = Arc::clone(source) as Arc<dyn ImageryProvider>;
        let night = night.map(NightImagery);
        let opts = GlobeOptions {
            night: night.clone(),
            deterministic_floor: true,
            held_drape: held,
            ..GlobeOptions::default()
        };
        PlanetaryLoader {
            terrain: Arc::new(NoTerrain),
            imagery: Held(source),
            scheme,
            cache: Mutex::new(ImageryCache::new(64)),
            meshes: Mutex::new(MeshCache::new(8)),
            fetching: ImageryInFlight::default(),
            substitute: None,
            night: night.map(|n| SideLane::of(n.0, &opts)),
            building: TerrainInFlight::default(),
            changes: store_log::StoreLog::default(),
            availability: Arc::new(tuile_terrain::Availability::default()),
            provenance: Arc::default(),
            heights: Arc::new(TerrainHeights::new(scheme)),
            offload: offload::inline(),
            opts,
        }
    }

    fn night_drape(
        loader: &PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>>,
        level: u32,
    ) -> DrapeContent {
        futures_executor::block_on(loader.load_drape(ground_id(), NIGHT_LAYER, level))
            .expect("a night drape, never an error")
    }

    /// The tiles of the night grid's `level` over `GROUND`, as the tiling
    /// scheme counts them: at the finer levels an edge of the ground falls
    /// on a tile's edge, and the tile beyond it is counted too.
    fn tiles_over_ground(
        loader: &PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>>,
        level: u32,
    ) -> Vec<ImageryCoord> {
        NightTiles::new(0)
            .tiling_scheme()
            .tiles_in_rectangle(&loader.georect(GROUND), level)
    }

    /// The one tile of the night grid's coarse `level` over `GROUND`.
    fn over_ground(
        loader: &PlanetaryLoader<NoTerrain, Held<dyn ImageryProvider>>,
        level: u32,
    ) -> ImageryCoord {
        let tiles = tiles_over_ground(loader, level);
        assert_eq!(tiles.len(), 1, "one tile of level {level} over the ground");
        tiles[0]
    }

    /// **A night drape is the night layer's tiles at the level the standard
    /// rule gives the tile**: asked at the budget's imagery level `L`, its
    /// mosaic is the night source's tiles of level `min(L, 7)` over the
    /// ground — past the source's last level, the tile of its last level —
    /// each the source's own texels (8 of them across, its shade), never
    /// resampled; its floor is the night layer's own coarse tile; every
    /// tile carries the upper layer's bit; the imagery is asked nothing.
    #[test]
    fn a_night_drape_is_the_night_tiles_at_the_level_the_budget_gives() {
        let source = Logged::new(200);
        let night = NightTiles::new(0);
        let loader = night_loader(
            &source,
            Some(Arc::clone(&night) as Arc<dyn ImageryProvider>),
        );
        for level in [3, 5, 7, 8, 9, 12] {
            let drape = night_drape(&loader, level);
            assert_eq!(drape.layer, NIGHT_LAYER);
            assert_eq!(drape.floor_tiles, 1, "level {level}: its own floor");
            let floor = &drape.tiles[0];
            assert_eq!(
                floor.coord,
                over_ground(&loader, FLOOR_LEVEL),
                "level {level}"
            );
            let mosaic = &drape.tiles[drape.floor_tiles..];
            assert!(!mosaic.is_empty(), "level {level}: no mosaic");
            let wanted = tiles_over_ground(&loader, level.min(NIGHT_FINEST));
            for tile in mosaic {
                assert!(
                    wanted.contains(&tile.coord),
                    "level {level}: {:?} is not over the ground",
                    tile.coord
                );
            }
            for tile in &drape.tiles {
                let texels = tile.texture.rgba8().expect("rgba8");
                assert_eq!(
                    (tile.texture.width, tile.texture.height),
                    (8, 8),
                    "level {level}: {:?} resampled",
                    tile.coord
                );
                assert!(
                    texels.chunks(4).all(|t| t[0] == night.shade(tile.coord)),
                    "level {level}: {:?} is not the source's texels",
                    tile.coord
                );
                assert!(tile.source & raster::UPPER_SOURCE != 0);
                assert_eq!(tile.source & raster::SUBSTITUTE_SOURCE, 0);
            }
        }
        assert!(source.asked().is_empty(), "a night drape asked the imagery");
        let plain = futures_executor::block_on(loader.load_drape(ground_id(), LayerId(0), 9))
            .expect("the imagery's drape");
        assert!(plain.tiles.iter().all(|t| t.source == 0));
        assert_ne!(
            plain.identity,
            night_drape(&loader, 9).identity,
            "two drapes of one tile at one level share no identity"
        );
    }

    /// **The night layer is declared above the imagery**, reaching the
    /// source's last level (its 320-texel tiles' texel is the budget's
    /// level-0 texel's, within the rounding of a level); without one,
    /// the imagery alone is declared, as it always was.
    #[test]
    fn the_night_layer_is_declared_above_the_imagery_to_its_last_level() {
        let source = Logged::new(200);
        let with = night_loader(
            &source,
            Some(NightTiles::new(0) as Arc<dyn ImageryProvider>),
        );
        let reach = with.drapes(ground_id()).expect("draped");
        assert_eq!(reach.layers.len(), 2);
        assert_eq!(reach.layers[0].layer, LayerId(0));
        assert_eq!(
            reach.layers[1],
            LayerReach {
                layer: NIGHT_LAYER,
                max_level: NIGHT_FINEST,
            }
        );
        let without = night_loader(&source, None);
        let alone = without.drapes(ground_id()).expect("draped");
        assert_eq!(alone.layers, vec![reach.layers[0]]);
        assert!(alone.substitutes.is_empty());
    }

    /// **Whether a night drape is held is asked of the night lane**: its
    /// tiles decoded there make it held, whatever the imagery holds.
    #[test]
    fn a_night_drape_is_held_by_the_night_lane() {
        let source = Logged::new(200);
        let loader = night_loader(
            &source,
            Some(NightTiles::new(0) as Arc<dyn ImageryProvider>),
        );
        let drape = ResourceId::drape(ground_id(), NIGHT_LAYER, 9);
        assert_eq!(loader.holds(drape), Presence::Absent);
        night_drape(&loader, 9);
        assert_eq!(loader.holds(drape), Presence::Stored);
        assert_eq!(
            loader.holds(ResourceId::drape(ground_id(), LayerId(0), 9)),
            Presence::Absent,
            "the imagery holds nothing: the answer above was the night lane's"
        );
    }

    /// **An absent night tile stands on its own ancestor**, never on the
    /// imagery, never on nothing; absent at every level, the ground has no
    /// light: a drape with no tile, not an error.
    #[test]
    fn an_absent_night_tile_stands_on_its_ancestor_and_absent_everywhere_is_no_light() {
        let source = Logged::new(200);
        let sparse = NightTiles::with(0, false, 6);
        let loader = night_loader(
            &source,
            Some(Arc::clone(&sparse) as Arc<dyn ImageryProvider>),
        );
        let drape = night_drape(&loader, 9);
        let mosaic = &drape.tiles[drape.floor_tiles..];
        assert!(!mosaic.is_empty(), "its ancestor, never nothing");
        assert!(mosaic.iter().all(|t| t.coord == over_ground(&loader, 5)));
        assert!(
            tiles_over_ground(&loader, NIGHT_FINEST)
                .iter()
                .all(|t| sparse.asked().contains(t)),
            "the tile of the level asked was asked first"
        );
        let nowhere = NightTiles::with(0, false, 0);
        let loader = night_loader(&source, Some(nowhere as Arc<dyn ImageryProvider>));
        let drape = night_drape(&loader, 9);
        assert!(drape.tiles.is_empty(), "no light, and no stand-in for it");
        assert!(
            source.asked().is_empty(),
            "the imagery stood in for the night"
        );
    }

    /// **A night drape is identified by the tiles asked for**, so that one a
    /// consumer recorded under its identity is withheld the next time, even
    /// where its tiles stood on ancestors — most of the night, where dark
    /// ground is absent from the store.
    #[test]
    fn a_night_drape_held_under_its_identity_is_withheld_whatever_stood_in() {
        let source = Logged::new(200);
        let held: Arc<Mutex<std::collections::HashSet<(u64, u64)>>> = Arc::default();
        let holds = Arc::clone(&held);
        let loader = night_loader_held(
            &source,
            Some(NightTiles::with(0, false, 6) as Arc<dyn ImageryProvider>),
            Some(HeldDrape::new(move |tile, drape| {
                holds.lock().expect("held").contains(&(tile, drape))
            })),
        );
        let first = night_drape(&loader, 9);
        assert!(!first.withheld);
        assert!(
            first.tiles.iter().any(|t| t.coord.level == 5),
            "its tiles stood on ancestors"
        );
        held.lock()
            .expect("held")
            .insert((ground_id().0, first.identity));
        let again = night_drape(&loader, 9);
        assert!(again.withheld, "composed again");
        assert_eq!(again.identity, first.identity);
        assert!(again.tiles.is_empty());
    }

    /// **Black at the night layer's coarsest level is no light**, as its
    /// absence is: a store keeps a black tile as an absence once written,
    /// so the bytes and the store must drape the same.
    #[test]
    fn a_black_night_tile_is_draped_as_its_absence_is() {
        let source = Logged::new(200);
        let black = NightTiles::with(0, true, u32::MAX);
        let absent = NightTiles::with(0, false, 0);
        let from_bytes = night_drape(
            &night_loader(&source, Some(black as Arc<dyn ImageryProvider>)),
            9,
        );
        let from_store = night_drape(
            &night_loader(&source, Some(absent as Arc<dyn ImageryProvider>)),
            9,
        );
        assert!(from_bytes.tiles.is_empty(), "black kept as light");
        assert_eq!(from_bytes.identity, from_store.identity);
    }

    /// A night set that, the first time it is asked, switches the night
    /// lane to `next` — and answers with its own picture all the same.
    struct SwitchingNight {
        own: Arc<NightTiles>,
        switch: SwitchableImagery,
        next: Arc<NightTiles>,
        switched: std::sync::atomic::AtomicBool,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    impl raster::ImageryProvider for SwitchingNight {
        fn tiling_scheme(&self) -> raster::TilingScheme {
            self.own.tiling_scheme()
        }

        async fn fetch_tile_bytes(
            &self,
            coord: ImageryCoord,
        ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, raster::RasterError> {
            if !self
                .switched
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                self.switch
                    .switch_to(Arc::clone(&self.next) as Arc<dyn ImageryProvider>);
            }
            self.own.fetch_tile_bytes(coord).await
        }
    }

    /// **A night drape is of one night imagery set**: one that straddled a
    /// switch of the night layer is thrown away and built again, every tile
    /// of the new set, stamped with the new generation and the upper
    /// layer's bit; and the loader's epoch moves with the night's generation.
    #[test]
    fn a_night_drape_that_straddles_a_switch_is_built_again_from_the_new_set() {
        let source = Logged::new(200);
        let (old, new) = (NightTiles::new(0), NightTiles::new(100));
        let switch = SwitchableImagery::new(Arc::clone(&old) as Arc<dyn ImageryProvider>);
        let loader = night_loader(
            &source,
            Some(Arc::new(switch.clone()) as Arc<dyn ImageryProvider>),
        );
        let epoch = TileLoader::epoch(&loader);
        switch.switch_to(Arc::new(SwitchingNight {
            own: Arc::clone(&old),
            switch: switch.clone(),
            next: Arc::clone(&new),
            switched: std::sync::atomic::AtomicBool::new(false),
        }));
        let drape = night_drape(&loader, 9);
        assert!(!drape.tiles.is_empty());
        for tile in &drape.tiles {
            let shade = tile.texture.rgba8().expect("rgba8")[0];
            assert_eq!(
                shade,
                new.shade(tile.coord),
                "{:?} is of the set switched away from",
                tile.coord
            );
            assert_eq!(tile.source, 2 | raster::UPPER_SOURCE);
        }
        assert_eq!(TileLoader::epoch(&loader), epoch + 2);
    }

    /// **Only the first row reaches the north pole, only the last the south
    /// one.** Of a grid four rows tall, row 0 is carried to +π/2 and keeps
    /// its south, row 3 to −π/2 and keeps its north, and the rows between
    /// are left as they are. A grid one row tall reaches both poles.
    #[test]
    fn to_the_pole_carries_the_outer_rows_and_only_them() {
        use std::f64::consts::FRAC_PI_2;
        let own = GeoRect {
            west: 0.1,
            south: -0.2,
            east: 0.3,
            north: 0.4,
        };
        let at = |y| ImageryCoord { level: 2, x: 1, y };
        let reach = |y, rows| to_the_pole(own, at(y), rows);
        let first = reach(0, 4);
        assert_eq!(
            (first.north, first.south),
            (FRAC_PI_2, own.south),
            "row 0 of 4"
        );
        let last = reach(3, 4);
        assert_eq!(
            (last.north, last.south),
            (own.north, -FRAC_PI_2),
            "row 3 of 4"
        );
        for y in [1, 2] {
            assert_eq!(reach(y, 4), own, "row {y} of 4 is not an outer row");
        }
        let only = reach(0, 1);
        assert_eq!(
            (only.north, only.south),
            (FRAC_PI_2, -FRAC_PI_2),
            "the one row of 1"
        );
        assert_eq!(
            (only.west, only.east),
            (own.west, own.east),
            "longitudes untouched"
        );
    }

    /// **An outer row's placed layer covers its geometry tile to the tile's
    /// polar edge; an inner row's covers only its own rectangle.** The
    /// geometry tile here reaches a tenth of a radian past the pole, so a
    /// layer that stops at the pole stops visibly short of its edge: the
    /// last row of a grid covers the tile down to its south edge, the first
    /// up to its north one, and a middle row exactly what it would placed
    /// by its own rectangle.
    #[test]
    fn placed_to_the_pole_reaches_the_tile_edge_from_the_outer_rows_only() {
        use std::f64::consts::FRAC_PI_2;
        let texture = Arc::new(DecodedTexture::from_rgba8(1, 1, vec![9, 9, 9, 255]));
        let tile = GeoRect {
            west: 0.0,
            south: -FRAC_PI_2 - 0.1,
            east: 1.0,
            north: FRAC_PI_2 + 0.1,
        };
        let rows = 4;
        let own_of = |y: u64| {
            let height = std::f64::consts::PI / rows as f64;
            GeoRect {
                west: 0.0,
                south: FRAC_PI_2 - (y + 1) as f64 * height,
                east: 1.0,
                north: FRAC_PI_2 - y as f64 * height,
            }
        };
        let coverage = |y: u64| {
            let coord = ImageryCoord { level: 2, x: 0, y };
            placed_to_the_pole(coord, Arc::clone(&texture), &tile, &own_of(y), rows).coverage
        };
        let (first, last) = (coverage(0), coverage(rows - 1));
        assert!(
            first[1] <= 0.0,
            "row 0 stops short of the tile's north edge: {first:?}"
        );
        assert!(
            last[3] >= 1.0,
            "the last row stops short of the tile's south edge: {last:?}"
        );
        for y in [1, 2] {
            let coord = ImageryCoord { level: 2, x: 0, y };
            let own = raster::ImageryLayer::placed(coord, Arc::clone(&texture), &tile, &own_of(y));
            assert_eq!(
                coverage(y),
                own.coverage,
                "row {y} reaches past its own rectangle"
            );
        }
    }
}
