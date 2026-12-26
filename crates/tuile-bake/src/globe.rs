// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Assembles a streaming globe from Cesium ion, behind the boundary.
//!
//! Every other consumer of the core resolves its own sources — that is the
//! point of the `TileTree` and `TileLoader` seams, and [`Session::new`] still
//! takes them ready-made. This module exists because *this* host cannot: a C++
//! plugin has no way to call `tuile_planetary::globe`, and asking it to
//! reimplement ion's endpoint dance and Bing's metadata document across an FFI
//! boundary would be worse than doing it here.
//!
//! So the facade is specialised for its host, per `docs/01-architecture.md`,
//! and the specialisation is exactly this: one turnkey constructor.

use std::sync::Arc;
use std::time::Duration;

use tuile_bing::{BingImageryProvider, BingMetadata};
use tuile_cesium_ion::{tms::TmsImagery, AssetEndpoint, IonClient, IonTerrainSource};
use tuile_core::offload;
use tuile_core::texels::{ImageryPlan, StoredPlan};
use tuile_native_fetchers::{NativeHttp, RetryConfig, TransportConfig};
use tuile_planetary::{globe_with_provenance, GlobeOptions, Held, ImageryPlanHandle, LayerBudget};

/// Where a globe's tiles come from, when the host brings its own sources:
/// defined beside the crossing it feeds, and re-exported here because this is
/// where a bake's host has always found it.
pub use tuile_planetary::Sources;

use crate::session::{Session, SessionConfig};

/// A pool to decode and resample on: one thread per core less one, or
/// `TUILE_DECODE_THREADS` of them.
///
/// The count is read here rather than in the core, which reads no
/// environment: the core sizes the pool it is told to.
fn decode_pool() -> Arc<dyn offload::Offload> {
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let threads = *THREADS.get_or_init(|| {
        crate::session::count_knob("TUILE_DECODE_THREADS")
            .unwrap_or_else(offload::ThreadPool::machine_threads)
    });
    Arc::new(offload::ThreadPool::with_threads(threads))
}

/// How deep the quadtree may divide, from `TUILE_MAX_LEVEL`.
///
/// Unset means "as deep as the imagery provider goes", which is the right
/// answer for a render. It is a knob because a diagnostic run wants to ask
/// what a shallower globe would have selected, and because a number nobody
/// can vary is a number nobody can rule out.
fn max_level() -> Option<u32> {
    std::env::var("TUILE_MAX_LEVEL")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|level| *level > 0)
}

/// ion's asset id for Cesium World Terrain.
pub const CESIUM_WORLD_TERRAIN: i64 = 1;
/// ion's asset id for Bing Aerial imagery.
pub const BING_AERIAL: i64 = 2;

/// What a host must state to open a globe.
#[derive(Debug, Clone)]
pub struct GlobeConfig {
    /// An ion access token. Never logged, never stored.
    pub ion_token: String,
    /// The terrain asset. [`CESIUM_WORLD_TERRAIN`] unless you know otherwise.
    pub terrain_asset_id: i64,
    /// The imagery asset, or `None` for terrain only — the geometry debug view.
    pub imagery_asset_id: Option<i64>,
    /// Where to keep the on-disk tile cache. `None` uses the per-user default.
    ///
    /// Worth setting deliberately on a render farm: every node starting with a
    /// cold cache multiplies the traffic to ion and Bing by the node count, and
    /// on a shot whose frames overlap heavily that is the dominant cost long
    /// before the renderer is.
    pub cache_dir: Option<std::path::PathBuf>,
    /// What the caller already holds, so its layers are never fetched.
    ///
    /// A bake writing a pack is the caller that has one: after the first frame
    /// an orbit re-selects almost the same ground, and every one of those tiles
    /// is already stored. See [`tuile_planetary::HeldDrape`], and
    /// [`tuile_core::raster::drape_identity`] for what an identity is.
    pub held_drape: Option<tuile_planetary::HeldDrape>,
    /// Where source tiles are kept between runs and between machines, keyed
    /// by source and tile address; `None` fetches every tile from its source.
    ///
    /// The terrain is cached under the namespace [`source_namespace`] of its
    /// asset, the imagery under its own. What is stored is what the source
    /// served, so a pack baked through a cache is the pack baked without one.
    pub tile_cache: Option<TileCache>,
    /// The host's own sources, in place of the built-in ones: see
    /// [`Sources`]. With one, the token is not read.
    pub sources: Option<SourcesHandle>,
    /// Sources for the imagery alone, the terrain staying ion's: an open
    /// imagery over ion's relief. Ignored when [`Self::sources`] is set.
    pub imagery_sources: Option<SourcesHandle>,
    /// The imagery the imagery's far tiles are draped from
    /// ([`SubstituteSource`]), cached under its own namespace. What tiles
    /// wear it is [`SessionConfig::fallbacks`]' to say; `None`, the
    /// default, has no substitute. See
    /// `docs/explorations/imagery-layer-substitution.md`.
    pub substitute: Option<SubstituteSource>,
    /// The night layer's source, draped above the imagery as one more
    /// layer, each tile at the level the budget gives it
    /// ([`tuile_planetary::GlobeOptions::night`]), and cached under its own
    /// namespace. `None`, the default, has no night layer.
    pub night: Option<NightSource>,
    pub session: SessionConfig,
}

/// Where a globe's substitute imagery comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubstituteSource {
    /// A catalog asset, asked of the same sources as the imagery
    /// ([`GlobeConfig::sources`] or [`GlobeConfig::imagery_sources`]):
    /// refused where there are none.
    Asset(i64),
    /// A tile server's layer, named by its URL template: fetched over this
    /// process's HTTP, with the token its issuer hands out held in memory
    /// only ([`tuile_native_fetchers::template`]), whatever the ground.
    Template(tuile_native_fetchers::template::TemplateLayer),
}

impl SubstituteSource {
    /// The namespace its tiles are kept under, in the tile cache and the
    /// tile store: an asset's ([`source_namespace`]), a template's
    /// (`imagery-template-<key>`).
    pub fn namespace(&self) -> String {
        match self {
            Self::Asset(asset) => source_namespace(*asset),
            Self::Template(layer) => layer.namespace(),
        }
    }
}

/// A night layer's source as a config carries it: its asset, which names
/// its namespace in the tile cache, and the provider of its tiles.
#[derive(Clone)]
pub struct NightSource {
    pub asset: i64,
    pub provider: Arc<dyn tuile_core::raster::ImageryProvider>,
}

impl std::fmt::Debug for NightSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NightSource")
            .field("asset", &self.asset)
            .finish_non_exhaustive()
    }
}

/// A [`Sources`] a config can carry.
#[derive(Clone)]
pub struct SourcesHandle(pub Arc<dyn Sources>);

impl std::fmt::Debug for SourcesHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sources")
    }
}

/// A [`ContentStore`](tuile_core::storage::ContentStore) the globe caches
/// source tiles in.
#[derive(Clone)]
pub struct TileCache(pub Arc<dyn tuile_core::storage::ContentStore>);

impl std::fmt::Debug for TileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TileCache")
    }
}

/// The cache namespace of a source asset: `asset-1` for the terrain asset 1.
/// A tile store names its layers the same way.
pub fn source_namespace(asset_id: i64) -> String {
    format!("asset-{asset_id}")
}

/// The source asset a namespace names: the inverse of [`source_namespace`].
/// A pack of references records its two sources this way, as the layers of
/// the tile store its tiles came through.
pub fn asset_of_namespace(namespace: &str) -> Option<i64> {
    namespace.strip_prefix("asset-")?.parse().ok()
}

impl GlobeConfig {
    /// The common case: World Terrain draped with Bing Aerial.
    pub fn new(ion_token: impl Into<String>) -> Self {
        Self {
            ion_token: ion_token.into(),
            terrain_asset_id: CESIUM_WORLD_TERRAIN,
            imagery_asset_id: Some(BING_AERIAL),
            cache_dir: None,
            held_drape: None,
            tile_cache: None,
            sources: None,
            imagery_sources: None,
            substitute: None,
            night: None,
            session: SessionConfig::default(),
        }
    }

    /// The same globe, its far tiles draped from `source` under `rule` (the
    /// base layer's): the substitute and its specification set together.
    #[must_use]
    pub fn with_substitute(
        mut self,
        source: SubstituteSource,
        rule: tuile_core::budget::FallbackRule,
    ) -> Self {
        self.substitute = Some(source);
        self.session.fallbacks = tuile_core::budget::FallbackSpec::one(rule);
        self
    }
}

/// Why a globe could not be opened.
///
/// Deliberately distinct from a frame failing. These are all configuration or
/// connectivity problems that happen once, before any geometry exists, and a
/// host should report them differently from a tile that did not arrive.
#[derive(Debug, thiserror::Error)]
pub enum GlobeError {
    #[error("no ion token was supplied")]
    MissingToken,
    #[error("the host's sources: {0}")]
    Sources(String),
    #[error("starting the tokio runtime: {0}")]
    Runtime(#[from] std::io::Error),
    #[error("the native HTTP transport: {0}")]
    Transport(String),
    #[error("ion: {0}")]
    Ion(String),
    #[error("ion asset {0} is not imagery")]
    NotImagery(i64),
    #[error("bing: {0}")]
    Bing(String),
    /// ion proxies an imagery provider this crate has no connector for.
    ///
    /// Named rather than mistreated: every imagery endpoint used to be handed
    /// to the Bing path, so an Azure or Google asset failed with "endpoint has
    /// no key" — a message about Bing, for an asset that is not Bing.
    #[error("ion asset {asset} is {kind} imagery, and this build has no connector for it")]
    UnsupportedImagery { asset: i64, kind: String },
    #[error("ion imagery: {0}")]
    Imagery(String),
}

impl Session {
    /// Opens a streaming globe on ion, resolving its sources first.
    ///
    /// Blocks: resolving means fetching an ion endpoint and a Bing metadata
    /// document, and there is nothing to hand back until they arrive. Call it
    /// once, off whatever thread the host can afford to block.
    pub fn globe(config: GlobeConfig) -> Result<Self, GlobeError> {
        if config.sources.is_none() && config.ion_token.trim().is_empty() {
            return Err(GlobeError::MissingToken);
        }

        let runtime = Session::runtime()?;
        // Sources resolve on the session's own runtime rather than a temporary
        // one, so the connection pool and cache that serve this call are the
        // same ones that will serve every tile afterwards.
        let (tree, loader, heights, provenance) = runtime.block_on(resolve(&config))?;

        let mut session_config = config.session.clone();
        session_config.dataset = config.dataset_name();
        // Each tile's drape is loaded at the level the budget asks of it —
        // the views' own texel footprint over that tile, not the terrain's
        // level — so exposure seams between imagery capture batches do not
        // line up with terrain level boundaries.
        let mut session = Session::from_parts(runtime, tree, loader, session_config)?;
        session.set_heights(heights);
        // What each tile is made from, for a pack that refers to the tile
        // store instead of — or beside — carrying the tiles.
        session.set_provenance(provenance);
        Ok(session)
    }
}

impl GlobeConfig {
    /// A stable name for the data this configuration reads.
    ///
    /// Derived from the ion asset ids and nothing else — not the token, not the
    /// cache directory, not the screen-space error. Those change *how* the same
    /// tiles are fetched, and two sessions differing only in them serve
    /// identical imagery, so sharing a name is correct rather than a collision.
    ///
    /// What it must never do is depend on the order sessions are opened: two
    /// farm nodes rendering the same frame would then emit different asset
    /// paths for identical data, and a comparison would report a difference
    /// that is not there.
    pub fn dataset_name(&self) -> String {
        match self.imagery_asset_id {
            Some(imagery) => format!("ion-{}-{imagery}", self.terrain_asset_id),
            None => format!("ion-{}-noimagery", self.terrain_asset_id),
        }
    }
}

/// Stands in for an imagery provider when there is to be no imagery.
///
/// `globe()` is generic over a provider and there is no null implementation to
/// hand it, so terrain-only would otherwise mean resolving Bing and then
/// throwing the result away — a network round trip and a set of credentials for
/// data nothing reads.
///
/// Its fetch is unreachable rather than empty: with `no_imagery` set the loader
/// never drapes, so a call here would mean the option stopped being honoured,
/// and an error naming that is worth more than a blank texture that quietly
/// looks like a missing tile.
struct NoImagery;

#[async_trait::async_trait]
impl tuile_core::raster::ImageryProvider for NoImagery {
    fn tiling_scheme(&self) -> tuile_core::raster::TilingScheme {
        // Never consulted for draping; shaped to be obviously inert if it is.
        tuile_core::raster::TilingScheme {
            projection: tuile_core::raster::Projection::Geographic,
            root_tiles_x: 2,
            root_tiles_y: 1,
            tile_size: 1,
            minimum_level: 0,
            maximum_level: 0,
        }
    }

    async fn fetch_tile_bytes(
        &self,
        coord: tuile_core::raster::ImageryCoord,
    ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, tuile_core::raster::RasterError> {
        Err(tuile_core::raster::RasterError::Image(format!(
            "imagery is disabled for this session, but {coord:?} was requested"
        )))
    }
}

/// A source, behind the tile cache or not — one type either way, so the globe
/// is assembled by the same code in both cases.
enum Cached<T, C> {
    Direct(T),
    Through(C),
}

impl<T: tuile_terrain::TerrainSource> Cached<T, tuile_terrain::CachedTerrain<T>> {
    fn wrap_terrain(
        inner: T,
        cache: Option<Arc<dyn tuile_core::storage::ContentStore>>,
        asset: i64,
    ) -> Self {
        match cache {
            Some(c) => Cached::Through(tuile_terrain::CachedTerrain::new(
                inner,
                c,
                source_namespace(asset),
            )),
            None => Cached::Direct(inner),
        }
    }
}

impl<P: tuile_core::raster::ImageryProvider> Cached<P, tuile_core::raster::CachedImagery<P>> {
    fn wrap_imagery(
        inner: P,
        cache: Option<Arc<dyn tuile_core::storage::ContentStore>>,
        asset: i64,
    ) -> Self {
        match cache {
            Some(c) => Cached::Through(tuile_core::raster::CachedImagery::new(
                inner,
                c,
                source_namespace(asset),
            )),
            None => Cached::Direct(inner),
        }
    }

    /// [`Self::wrap_imagery`], under a namespace of its own: a source that
    /// is not a catalog's asset.
    fn wrap_imagery_as(
        inner: P,
        cache: Option<Arc<dyn tuile_core::storage::ContentStore>>,
        namespace: String,
    ) -> Self {
        match cache {
            Some(c) => Cached::Through(tuile_core::raster::CachedImagery::new(inner, c, namespace)),
            None => Cached::Direct(inner),
        }
    }
}

#[async_trait::async_trait]
impl<T: tuile_terrain::TerrainSource, C: tuile_terrain::TerrainSource> tuile_terrain::TerrainSource
    for Cached<T, C>
{
    async fn fetch_tile(
        &self,
        coord: tuile_terrain::TileCoord,
    ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError> {
        match self {
            Cached::Direct(s) => s.fetch_tile(coord).await,
            Cached::Through(s) => s.fetch_tile(coord).await,
        }
    }
}

#[async_trait::async_trait]
impl<P: tuile_core::raster::ImageryProvider, C: tuile_core::raster::ImageryProvider>
    tuile_core::raster::ImageryProvider for Cached<P, C>
{
    fn tiling_scheme(&self) -> tuile_core::raster::TilingScheme {
        match self {
            Cached::Direct(p) => p.tiling_scheme(),
            Cached::Through(p) => p.tiling_scheme(),
        }
    }

    async fn fetch_tile_bytes(
        &self,
        coord: tuile_core::raster::ImageryCoord,
    ) -> Result<tuile_core::fetch::Fetched<bytes::Bytes>, tuile_core::raster::RasterError> {
        match self {
            Cached::Direct(p) => p.fetch_tile_bytes(coord).await,
            Cached::Through(p) => p.fetch_tile_bytes(coord).await,
        }
    }

    async fn fetch_tile_stamp(
        &self,
        coord: tuile_core::raster::ImageryCoord,
    ) -> tuile_core::storage::Stamp {
        match self {
            Cached::Direct(p) => p.fetch_tile_stamp(coord).await,
            Cached::Through(p) => p.fetch_tile_stamp(coord).await,
        }
    }
}

/// Whether this globe's tiles are named and never drawn: a session that
/// finishes its tiles by identity composes no drape, so a tile the store can
/// describe need not be downloaded (see `GlobeOptions::imagery_by_stamp`),
/// and lights no mesh, so no terrain tile's normals are decoded
/// (`GlobeOptions::decode_normals`) — the render decodes the store's bytes
/// again, normals and all. (Every terrain tile's skirts come apart from its
/// surface — `tuile_terrain::to_ground` — and a bake that draws its frames
/// hangs them back: `session::finished_as`.)
fn names_only(config: &GlobeConfig) -> bool {
    config.session.finish == crate::session::Finish::Identity
}

/// The substitute imagery of `config`, cached under its own namespace, or
/// `None` when it names none: an asset asked of `sources`, a template's
/// layer over `http` — the globe's own when it has one, else the bake's
/// ([`bake_http`]).
async fn substitute_of(
    config: &GlobeConfig,
    sources: Option<&Arc<dyn Sources>>,
    http: Option<&NativeHttp>,
) -> Result<Option<tuile_planetary::SubstituteImagery>, GlobeError> {
    let Some(substitute) = &config.substitute else {
        return Ok(None);
    };
    let provider =
        match (substitute, sources) {
            (SubstituteSource::Asset(asset), Some(sources)) => {
                sources.imagery(*asset).await.map_err(GlobeError::Sources)?
            }
            (SubstituteSource::Asset(_), None) => return Err(GlobeError::Sources(
                "a substitute asset is resolved through the host's sources, and none were given"
                    .to_owned(),
            )),
            (SubstituteSource::Template(layer), _) => {
                let http = match http {
                    Some(http) => http.clone(),
                    None => bake_http(config).await?,
                };
                layer.provider(&http, None).map_err(GlobeError::Sources)?
            }
        };
    let cached = Cached::wrap_imagery_as(
        Held(provider),
        config.tile_cache.clone().map(|c| c.0),
        substitute.namespace(),
    );
    Ok(Some(tuile_planetary::SubstituteImagery(Arc::new(cached))))
}

/// The night layer of `config`, through the tile cache under its own
/// namespace, or `None` when it names none.
fn night_of(config: &GlobeConfig) -> Option<tuile_planetary::NightImagery> {
    let night = config.night.as_ref()?;
    let cached = Cached::wrap_imagery(
        Held(Arc::clone(&night.provider)),
        config.tile_cache.clone().map(|c| c.0),
        night.asset,
    );
    Some(tuile_planetary::NightImagery(Arc::new(cached)))
}

/// The bake's transport: pooled and cached under the config's directory,
/// and patient — a bake is all or nothing (see `RetryConfig::patient`).
async fn bake_http(config: &GlobeConfig) -> Result<NativeHttp, GlobeError> {
    let transport = TransportConfig {
        retry: RetryConfig::patient(),
        ..match &config.cache_dir {
            Some(dir) => TransportConfig::at(dir),
            None => TransportConfig::at(tuile_native_fetchers::default_cache_dir()),
        }
    };
    NativeHttp::with_transport(transport)
        .await
        .map_err(|e| GlobeError::Transport(e.to_string()))
}

/// Resolves terrain and imagery into the two seams the core consumes.
///
/// A near-transcription of what the example apps do, and deliberately so: the
/// value here is that it happens behind the boundary, not that it is different.
async fn resolve(
    config: &GlobeConfig,
) -> Result<
    (
        Box<dyn tuile_core::source::TileTree>,
        Arc<dyn tuile_core::source::TileLoader>,
        Arc<tuile_terrain::TerrainHeights>,
        Arc<tuile_planetary::Provenance>,
    ),
    GlobeError,
> {
    // Not a budget — the count of imagery layers one drape may CARRY. The
    // loader silently drops layers past it and the ground reverts to the
    // coarse capture exactly where tiles straddle worst: measured as an
    // exposure checkerboard across the whole frame, absent from the viewer
    // over the same data. The bake runs on the CPU, where a layer costs a
    // loop iteration and not a per-fragment fetch, so the ceiling applies.
    let imagery_slots = LayerBudget::default();
    imagery_slots.set_unbounded();
    // The host's own sources: the same globe, the same options, the same
    // cache in front — and nothing resolved here.
    if let Some(sources) = &config.sources {
        let cache = || config.tile_cache.clone().map(|c| c.0);
        let (layer, terrain) = sources
            .0
            .terrain(config.terrain_asset_id)
            .await
            .map_err(GlobeError::Sources)?;
        let terrain = Cached::wrap_terrain(Held(terrain), cache(), config.terrain_asset_id);
        let options = |no_imagery| GlobeOptions {
            no_imagery,
            max_level: max_level(),
            imagery_slots: imagery_slots.clone(),
            deterministic_floor: true,
            held_drape: config.held_drape.clone(),
            composed_at: config.session.bake_max_size,
            imagery_by_stamp: names_only(config),
            // A bake never compresses: its textures are written out as PNG, and
            // a tile stored compressed is unpacked to RGBA8.
            imagery_plan: ImageryPlanHandle::new(ImageryPlan::RGBA8),
            stored_imagery: StoredPlan::OFF,
            tones: Default::default(),
            decode_normals: !names_only(config),
            substitute: None,
            night: None,
            imagery_draws: tuile_planetary::DEFAULT_IMAGERY_PASSES,
            imagery_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
            mesh_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
        };
        return Ok(match config.imagery_asset_id {
            None => globe_with_provenance(terrain, NoImagery, layer, options(true), decode_pool()),
            Some(asset) => {
                let imagery = sources
                    .0
                    .imagery(asset)
                    .await
                    .map_err(GlobeError::Sources)?;
                let imagery = Cached::wrap_imagery(Held(imagery), cache(), asset);
                let mut options = options(false);
                options.substitute = substitute_of(config, Some(&sources.0), None).await?;
                options.night = night_of(config);
                globe_with_provenance(terrain, imagery, layer, options, decode_pool())
            }
        });
    }

    // One pooled, cached transport drives ion and Bing both, so they share a
    // connection pool and a cache rather than competing for sockets.
    // Patient, parce qu'une cuisson est tout-ou-rien.
    //
    // Le défaut — trois tentatives, cinq secondes — est dimensionné pour un
    // viewport, où une tuile qui ne vient pas vaut mieux sautée qu'attendue.
    // Ici c'est l'inverse : personne ne regarde, la frame doit être exacte, et
    // abandonner jette tout ce qui est déjà cuit. Le 19 septembre 2026 une
    // cuisson est morte à la frame 2807 sur 2880, après vingt-sept minutes, sur
    // un unique `http status 500`. Voir `RetryConfig::patient`.
    let http = Arc::new(bake_http(config).await?);

    let terrain = IonTerrainSource::new(
        IonClient::new(Arc::clone(&http), config.ion_token.clone()),
        config.terrain_asset_id as u64,
    );
    let layer = terrain
        .layer()
        .await
        .map_err(|e| GlobeError::Ion(e.to_string()))?;
    // Through the tile cache when there is one: a tile any earlier run fetched
    // is read from it, and every tile fetched now is offered to it.
    let terrain = Cached::wrap_terrain(
        terrain,
        config.tile_cache.clone().map(|c| c.0),
        config.terrain_asset_id,
    );

    // Terrain only: a valid mode, and the one to reach for when the geometry
    // looks wrong and a texture is the last thing you want on top of it.
    let Some(imagery_asset_id) = config.imagery_asset_id else {
        // Decode and resample on a real pool: the bulk driver blocks one
        // thread polling the server, and `globe()`'s inline offload would put
        // every tile's decode on that same thread — measured at sixty-four
        // loads in flight and one core busy.
        let (tree, loader, heights, provenance) = globe_with_provenance(
            terrain,
            NoImagery,
            layer,
            GlobeOptions {
                no_imagery: true,
                max_level: max_level(),
                imagery_slots: imagery_slots.clone(),
                deterministic_floor: true,
                held_drape: config.held_drape.clone(),
                composed_at: config.session.bake_max_size,
                imagery_by_stamp: names_only(config),
                // A bake never compresses: its textures are written out as PNG, and
                // a tile stored compressed is unpacked to RGBA8.
                imagery_plan: ImageryPlanHandle::new(ImageryPlan::RGBA8),
                stored_imagery: StoredPlan::OFF,
                tones: Default::default(),
                decode_normals: !names_only(config),
                substitute: None,
                // No imagery, no drape: nothing for a night layer to lie on.
                night: None,
                imagery_draws: tuile_planetary::DEFAULT_IMAGERY_PASSES,
                imagery_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
                mesh_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
            },
            decode_pool(),
        );
        return Ok((tree, loader, heights, provenance));
    };

    // An imagery of the host's over ion's terrain: asked of it, as a
    // host's sources are, and cached the same way.
    if let Some(sources) = &config.imagery_sources {
        let imagery = sources
            .0
            .imagery(imagery_asset_id)
            .await
            .map_err(GlobeError::Sources)?;
        let imagery = Cached::wrap_imagery(
            Held(imagery),
            config.tile_cache.clone().map(|c| c.0),
            imagery_asset_id,
        );
        let substitute = substitute_of(config, Some(&sources.0), None).await?;
        let options = GlobeOptions {
            no_imagery: false,
            max_level: max_level(),
            imagery_slots,
            deterministic_floor: true,
            held_drape: config.held_drape.clone(),
            composed_at: config.session.bake_max_size,
            imagery_by_stamp: names_only(config),
            // A bake never compresses: its textures are written out as PNG, and
            // a tile stored compressed is unpacked to RGBA8.
            imagery_plan: ImageryPlanHandle::new(ImageryPlan::RGBA8),
            stored_imagery: StoredPlan::OFF,
            tones: Default::default(),
            decode_normals: !names_only(config),
            substitute,
            night: night_of(config),
            imagery_draws: tuile_planetary::DEFAULT_IMAGERY_PASSES,
            imagery_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
            mesh_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
        };
        return Ok(globe_with_provenance(
            terrain,
            imagery,
            layer,
            options,
            decode_pool(),
        ));
    }

    let ion = IonClient::new(Arc::clone(&http), config.ion_token.clone());
    let endpoint = match ion
        .asset_endpoint(imagery_asset_id as u64)
        .await
        .map_err(|e| GlobeError::Ion(e.to_string()))?
    {
        AssetEndpoint::Imagery(e) => *e,
        _ => return Err(GlobeError::NotImagery(imagery_asset_id)),
    };

    let options = GlobeOptions {
        no_imagery: false,
        max_level: max_level(),
        imagery_slots,
        // On, and not a knob. Everything else in this crate is exact by
        // construction — `exact_traversal` refuses stand-ins and forbids
        // holes for the same reason — and a coarse layer chosen from
        // whatever a bounded cache happens to hold is the last decision
        // here that depends on how fast tiles arrived. It was measured
        // re-draping 16 of 80 identically selected tiles between two runs
        // of one frame.
        deterministic_floor: true,
        held_drape: config.held_drape.clone(),
        composed_at: config.session.bake_max_size,
        imagery_by_stamp: names_only(config),
        // A bake never compresses: its textures are written out as PNG, and
        // a tile stored compressed is unpacked to RGBA8.
        imagery_plan: ImageryPlanHandle::new(ImageryPlan::RGBA8),
        stored_imagery: StoredPlan::OFF,
        tones: Default::default(),
        decode_normals: !names_only(config),
        // A template's layer over ion's imagery; an asset is a host's, and
        // refused here.
        substitute: substitute_of(config, None, Some(http.as_ref())).await?,
        night: night_of(config),
        imagery_draws: tuile_planetary::DEFAULT_IMAGERY_PASSES,
        imagery_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
        mesh_cache_tiles: tuile_planetary::DEFAULT_CACHE_TILES,
    };

    // Ce que l'endpoint est, et non ce qu'on espère qu'il soit.
    //
    // Toute imagerie partait au chemin Bing, qui exige `options.key` : viser
    // un asset hébergé par ion — Sentinel-2, 3954 — ne donnait pas une image
    // douteuse, ça donnait « endpoint has no key », un message sur Bing pour
    // un asset qui n'est pas Bing. `externalType` absent veut dire
    // TileMapService, exactement la branche par défaut de cesium-native
    // (`IonRasterOverlay.cpp`, le `else` après `BING`).
    let (tree, loader, heights, provenance) = match endpoint.external_type.as_deref() {
        None => {
            let tms = TmsImagery::from_endpoint(ion, imagery_asset_id as u64, endpoint)
                .await
                .map_err(|e| GlobeError::Imagery(e.to_string()))?;
            let tms = Cached::wrap_imagery(
                tms,
                config.tile_cache.clone().map(|c| c.0),
                imagery_asset_id,
            );
            globe_with_provenance(terrain, tms, layer, options, decode_pool())
        }
        Some("BING") => {
            let o = &endpoint.options;
            let metadata_url = BingMetadata::metadata_url(
                o.url
                    .as_deref()
                    .ok_or_else(|| GlobeError::Bing("endpoint has no url".into()))?,
                o.map_style.as_deref().unwrap_or("Aerial"),
                o.key
                    .as_deref()
                    .ok_or_else(|| GlobeError::Bing("endpoint has no key".into()))?,
            );
            let bing = BingImageryProvider::from_metadata_url(Arc::clone(&http), &metadata_url)
                .await
                .map_err(|e| GlobeError::Bing(e.to_string()))?;
            let bing = Cached::wrap_imagery(
                bing,
                config.tile_cache.clone().map(|c| c.0),
                imagery_asset_id,
            );
            globe_with_provenance(terrain, bing, layer, options, decode_pool())
        }
        Some(kind) => {
            return Err(GlobeError::UnsupportedImagery {
                asset: imagery_asset_id,
                kind: kind.to_string(),
            })
        }
    };
    Ok((tree, loader, heights, provenance))
}

/// An imagery asset, opened and not yet asked for a tile: what it is, as
/// its own descriptor states it — or as the host's sources give it.
///
/// For a source that is not drawn but measured against — a reference a
/// film's imagery is brought to. Opening it and fetching from it are two
/// steps because the cache its tiles go through can only be opened in
/// between: a store keeps tiles by layer, and a layer is declared with the
/// grid and the format only the open asset can tell.
pub struct ReferenceImagery {
    provider: Arc<dyn tuile_core::raster::ImageryProvider>,
    asset: i64,
    pub scheme: tuile_core::raster::TilingScheme,
    /// The file extension of its tiles: `jpg`, `png`. Empty when the
    /// imagery comes from a host's sources: the host's own store says what
    /// its tiles are.
    pub extension: String,
}

/// What became of the tiles a reference was asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReferenceFetched {
    pub asked: usize,
    /// Tiles that came — from the cache or from the source.
    pub there: usize,
    /// Tiles the source says it has not.
    pub absent: usize,
    pub bytes: u64,
}

/// Tiles asked of the source at once.
const REFERENCE_AT_ONCE: usize = 16;

impl ReferenceImagery {
    /// Opens the asset: its endpoint and its descriptor, no tile.
    pub async fn open(config: &GlobeConfig, asset: i64) -> Result<Self, GlobeError> {
        use tuile_core::raster::ImageryProvider as _;
        // The host's own sources, as for a globe: nothing resolved here.
        if let Some(sources) = &config.sources {
            let provider = sources
                .0
                .imagery(asset)
                .await
                .map_err(GlobeError::Sources)?;
            return Ok(Self {
                scheme: provider.tiling_scheme(),
                extension: String::new(),
                provider,
                asset,
            });
        }
        let transport = TransportConfig {
            retry: RetryConfig::patient(),
            ..match &config.cache_dir {
                Some(dir) => TransportConfig::at(dir),
                None => TransportConfig::at(tuile_native_fetchers::default_cache_dir()),
            }
        };
        let http = Arc::new(
            NativeHttp::with_transport(transport)
                .await
                .map_err(|e| GlobeError::Transport(e.to_string()))?,
        );
        let ion = IonClient::new(http, config.ion_token.clone());
        let tms = TmsImagery::open(ion, asset as u64)
            .await
            .map_err(|e| GlobeError::Ion(e.to_string()))?;
        Ok(Self {
            scheme: tms.tiling_scheme(),
            extension: tms.extension().unwrap_or_default(),
            provider: Arc::new(tms),
            asset,
        })
    }

    /// Brings `wanted` tiles through `cache`, and does nothing else: no
    /// terrain, no traversal, no frame. A tile the cache holds is not asked
    /// of the source again; one the source says it has not is remembered as
    /// absent.
    pub async fn fetch(
        self,
        wanted: &[tuile_core::raster::ImageryCoord],
        cache: TileCache,
    ) -> Result<ReferenceFetched, GlobeError> {
        use tuile_core::raster::ImageryProvider as _;
        let asset = self.asset;
        let tms = tuile_core::raster::CachedImagery::new(
            Held(self.provider),
            cache.0,
            source_namespace(asset),
        );
        let mut done = ReferenceFetched {
            asked: wanted.len(),
            ..ReferenceFetched::default()
        };
        for some in wanted.chunks(REFERENCE_AT_ONCE) {
            let got =
                futures_util::future::join_all(some.iter().map(|c| tms.fetch_tile_bytes(*c))).await;
            for (coord, tile) in some.iter().zip(got) {
                match tile {
                    Ok(fetched) => {
                        done.there += 1;
                        done.bytes += fetched.value.len() as u64;
                    }
                    Err(tuile_core::raster::RasterError::Fetch(
                        tuile_core::fetch::FetchError::NotFound(_),
                    )) => {
                        done.absent += 1;
                    }
                    // Anything else is a tile the reference should have and
                    // does not: a measure taken without it would be a
                    // measure against a hole.
                    Err(e) => {
                        return Err(GlobeError::Imagery(format!(
                            "reference {asset} tile {coord:?}: {e}"
                        )))
                    }
                }
            }
        }
        Ok(done)
    }
}

/// Seconds, as a C ABI carries a duration, into a `Duration`.
///
/// Non-finite and non-positive both mean "the caller did not choose", which is
/// different from "the caller chose zero" — a zero timeout would fail every
/// frame instantly, and that is never what someone means.
///
/// Public because the ABI is what carries seconds as a bare `f64`, and the ABI
/// now lives in another crate. The rule it encodes belongs beside the session
/// it defends, not beside the boundary that happens to invoke it.
pub fn duration_or(seconds: f64, fallback: Duration) -> Duration {
    if seconds.is_finite() && seconds > 0.0 {
        Duration::from_secs_f64(seconds)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sources that say what was asked of them, and have nothing.
    struct Asked(std::sync::Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl Sources for Asked {
        async fn terrain(
            &self,
            asset: i64,
        ) -> Result<
            (
                tuile_terrain::LayerJson,
                Arc<dyn tuile_terrain::TerrainSource>,
            ),
            String,
        > {
            self.0
                .lock()
                .expect("lock")
                .push(format!("terrain {asset}"));
            Err("no terrain here".into())
        }
        async fn imagery(
            &self,
            asset: i64,
        ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
            self.0
                .lock()
                .expect("lock")
                .push(format!("imagery {asset}"));
            Err("no imagery here".into())
        }
    }

    /// Terrain whose every tile is one made-up mesh carrying normals and
    /// its four edges, as a real source's do; no imagery.
    struct Lit;

    #[async_trait::async_trait]
    impl tuile_terrain::TerrainSource for Lit {
        async fn fetch_tile(
            &self,
            _coord: tuile_terrain::TileCoord,
        ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError>
        {
            // A 3 × 3 grid, numbered in the order its triangles use it.
            let (u, v) = (
                [0.0, 0.5, 0.0, 0.5, 1.0, 1.0, 0.0, 0.5, 1.0],
                [0.0, 0.0, 0.5, 0.5, 0.0, 0.5, 1.0, 1.0, 1.0],
            );
            let height = [0.1, 0.4, 0.3, 0.9, 0.2, 0.6, 0.0, 0.7, 1.0];
            let indices = [
                0, 1, 2, 2, 1, 3, 1, 4, 3, 3, 4, 5, 2, 3, 6, 6, 3, 7, 3, 5, 7, 7, 5, 8,
            ];
            let normals = [[0.0f32, 0.0, 1.0]; 9];
            let header = tuile_terrain::Header {
                center: [6_378_137.0, 0.0, 0.0],
                min_height: 10.0,
                max_height: 250.0,
                bounding_sphere_center: [6_378_137.0, 0.0, 0.0],
                bounding_sphere_radius: 1.0e6,
                horizon_occlusion: [0.0; 3],
            };
            let edges = [vec![0, 2, 6], vec![0, 1, 4], vec![4, 5, 8], vec![6, 7, 8]];
            Ok(tuile_core::fetch::Fetched::undated(
                tuile_terrain::decode::encode(
                    &header,
                    &u,
                    &v,
                    &height,
                    &indices,
                    Some(&normals),
                    &edges,
                ),
            ))
        }
    }

    #[async_trait::async_trait]
    impl Sources for Lit {
        async fn terrain(
            &self,
            _asset: i64,
        ) -> Result<
            (
                tuile_terrain::LayerJson,
                Arc<dyn tuile_terrain::TerrainSource>,
            ),
            String,
        > {
            let layer = tuile_terrain::LayerJson::from_slice(
                br#"{"tilejson":"2.1.0","format":"quantized-mesh-1.0","scheme":"tms",
                    "projection":"EPSG:4326","tiles":["{z}/{x}/{y}.terrain"],
                    "bounds":[-180,-90,180,90],"available":[[{"startX":0,"startY":0,"endX":1,"endY":0}]]}"#,
            )
            .map_err(|e| e.to_string())?;
            Ok((layer, Arc::new(Lit)))
        }
        async fn imagery(
            &self,
            _asset: i64,
        ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
            Err("no imagery here".into())
        }
    }

    /// The mesh a globe's loader hands over for tile 0/0/0, under `finish`.
    #[allow(clippy::panic, reason = "a test asserting by panicking")]
    fn loaded(finish: crate::session::Finish) -> tuile_core::content::DecodedMesh {
        let mut config = GlobeConfig::new("");
        config.sources = Some(SourcesHandle(Arc::new(Lit)));
        config.imagery_asset_id = None;
        config.session.finish = finish;
        let runtime = Session::runtime().expect("runtime");
        let (_tree, loader, _heights, _provenance) =
            runtime.block_on(resolve(&config)).expect("resolved");
        let tile = tuile_core::source::TileId::from_terrain(0, 0, 0);
        match runtime.block_on(loader.load(tile)).expect("loaded") {
            tuile_core::source::Loaded::Content(content) => {
                let mut mesh = content.meshes[0].clone();
                // Skirts that came apart, hung back to compare whole tiles.
                if let Some(skirts) = content
                    .apart
                    .as_ref()
                    .and_then(|a| a.get::<tuile_terrain::Skirts>())
                {
                    skirts.hang_on(content.local_origin_ecef, &mut mesh);
                }
                mesh
            }
            _ => panic!("terrain loads content"),
        }
    }

    /// A bake that names its tiles lights none of them: their normals are
    /// not decoded, and the mesh is otherwise the one a bake that draws
    /// gets, bit for bit — the same vertices, so the same counts in its pack.
    #[test]
    fn a_bake_by_identity_decodes_no_normals() {
        use crate::session::Finish;
        let (named, drawn) = (loaded(Finish::Identity), loaded(Finish::Pictures));
        assert_eq!(
            drawn.normals.as_ref().map(Vec::len),
            Some(drawn.positions.len())
        );
        assert!(
            named.normals.is_none(),
            "a bake by identity decoded normals"
        );
        let bits = |m: &tuile_core::content::DecodedMesh| {
            let p: Vec<u32> = m.positions.iter().flatten().map(|f| f.to_bits()).collect();
            let uv: Vec<u32> = m
                .uvs
                .iter()
                .flatten()
                .flatten()
                .map(|f| f.to_bits())
                .collect();
            (p, uv, m.indices.clone())
        };
        assert_eq!(bits(&named), bits(&drawn));
    }

    /// With a host's sources the globe resolves nothing itself: no token is
    /// needed, and the first thing that happens is the host being asked.
    #[test]
    #[allow(clippy::panic, reason = "a test asserting by panicking")]
    fn a_host_s_sources_are_asked_and_no_token_is_needed() {
        let asked = Arc::new(Asked(std::sync::Mutex::new(Vec::new())));
        let mut config = GlobeConfig::new("");
        config.sources = Some(SourcesHandle(asked.clone()));
        match Session::globe(config) {
            Err(GlobeError::Sources(why)) => assert_eq!(why, "no terrain here"),
            Err(other) => panic!("wrong error: {other:?}"),
            Ok(_) => panic!("a globe out of sources that have nothing"),
        }
        assert_eq!(
            *asked.0.lock().expect("lock"),
            [format!("terrain {CESIUM_WORLD_TERRAIN}")]
        );
    }

    /// A reference imagery is asked of the host's sources too, by its asset.
    #[test]
    #[allow(clippy::panic, reason = "a test asserting by panicking")]
    fn a_reference_imagery_is_asked_of_a_host_s_sources() {
        let asked = Arc::new(Asked(std::sync::Mutex::new(Vec::new())));
        let mut config = GlobeConfig::new("");
        config.sources = Some(SourcesHandle(asked.clone()));
        let runtime = Session::runtime().expect("runtime");
        match runtime.block_on(ReferenceImagery::open(&config, 3954)) {
            Err(GlobeError::Sources(why)) => assert_eq!(why, "no imagery here"),
            Err(other) => panic!("wrong error: {other:?}"),
            Ok(_) => panic!("a reference out of sources that have nothing"),
        }
        assert_eq!(*asked.0.lock().expect("lock"), ["imagery 3954"]);
    }

    /// An empty token is a configuration mistake worth naming, not a network
    /// error to be discovered three seconds later against ion's 401.
    #[test]
    #[allow(clippy::panic, reason = "a test asserting by panicking")]
    fn an_empty_token_is_refused_before_any_request() {
        for token in ["", "   "] {
            match Session::globe(GlobeConfig::new(token)) {
                Err(GlobeError::MissingToken) => {}
                Err(other) => panic!("wrong error for {token:?}: {other:?}"),
                Ok(_) => panic!("{token:?} was accepted as a token"),
            }
        }
    }

    #[test]
    fn the_default_globe_is_world_terrain_with_bing() {
        let config = GlobeConfig::new("token");
        assert_eq!(config.terrain_asset_id, CESIUM_WORLD_TERRAIN);
        // A source's name in a pack is its asset, both ways.
        assert_eq!(asset_of_namespace(&source_namespace(3954)), Some(3954));
        assert_eq!(asset_of_namespace("imagery"), None);
        assert_eq!(config.imagery_asset_id, Some(BING_AERIAL));
    }

    /// Zero and NaN both mean "unset" across the boundary, because a C struct
    /// cannot hold an Option and a zero timeout would fail every frame.
    #[test]
    fn an_unset_duration_falls_back_rather_than_becoming_zero() {
        let fallback = Duration::from_secs(120);
        for unset in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(duration_or(unset, fallback), fallback, "{unset}");
        }
        assert_eq!(duration_or(2.5, fallback), Duration::from_secs_f64(2.5));
    }
}
