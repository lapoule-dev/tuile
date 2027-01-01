// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One streaming session, driven a frame at a time.
//!
//! Everything the C ABI exposes is a thin projection of what is here, so this
//! module is testable in plain Rust without going through the boundary.
//!
//! The shell of the bake's engine (`engine.rs`): a tokio runtime its loads run on, a
//! thread for its server, a pool its tiles are finished on, a bound on a
//! frame's time, and the environment's knobs.

use std::sync::Arc;
use std::time::Duration;

use tuile_core::budget::BudgetConfig;
use tuile_core::offload::{Job, Offload};
use tuile_core::source::{TileLoader, TileTree};
use tuile_core::traversal::{Config, ViewStateParams};

use crate::drawer::GroundDrawer;
use crate::engine::{Engine, Means};
use crate::settings::Tuning;
use crate::stages::FRAMES_AHEAD;

pub use crate::engine::{pose_view, GroundMemory, SessionConfig};
pub(crate) use crate::tile::TextureMemo;
#[cfg(test)]
pub(crate) use crate::tile::{
    dress_for, finish_dressed_as, finish_tile, finish_tile_as, finish_tile_from, Shape, TileNight,
};
pub use crate::tile::{EncodedTexture, Frame, FrameError, TileGeometry};

impl Default for SessionConfig {
    fn default() -> Self {
        // TUILE_BAKE_MAX caps the baked mosaic's side per job: sharper
        // shots raise it where the RAM is real, a laptop lowers it.
        Self {
            release_beyond: std::env::var("TUILE_BAKE_KEEP_GIB")
                .ok()
                .and_then(|gib| gib.parse::<f64>().ok())
                .map(|gib| (gib * f64::from(1u32 << 30)) as u64),
            ..Self::exact(env_knob("TUILE_BAKE_MAX", 2048_u32))
        }
    }
}

impl Default for TextureMemo {
    fn default() -> Self {
        Self::new(env_knob("TUILE_TEXTURE_MEMO_MB", 1024_usize).max(1) * 1024 * 1024)
    }
}

/// The bytes of tiles a drawer keeps beyond the last ground's, unless
/// `TUILE_GROUND_PARKED_MIB` says: 256 MiB.
const PARKED_MIB: usize = 256;

impl Default for GroundDrawer {
    fn default() -> Self {
        Self::new()
    }
}

impl GroundDrawer {
    /// A drawer keeping, beyond each ground's tiles, what
    /// `TUILE_GROUND_PARKED_MIB` says of the ones before (default 256).
    pub fn new() -> Self {
        let mib = count_knob("TUILE_GROUND_PARKED_MIB").unwrap_or(PARKED_MIB);
        Self::with_parked_budget(mib << 20)
    }
}

impl Frame {
    /// Builds a frame from its tiles, with nothing encoded yet.
    pub fn new(dataset: impl Into<Arc<str>>, tiles: Vec<Arc<TileGeometry>>) -> Self {
        Self::with_memo(dataset, tiles, Arc::new(TextureMemo::default()))
    }
}

impl std::fmt::Debug for Session {
    /// Deliberately says almost nothing. A live session owns a tokio runtime,
    /// a server thread and a stream, none of which have a useful textual form
    /// — and its configuration can carry an ion token, which must not end up
    /// in a log line because someone printed a `Result`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("source", &if self.is_packed() { "pack" } else { "live" })
            .finish_non_exhaustive()
    }
}

/// A live session over one tile source: the engine, and what it runs on.
pub(crate) struct Live {
    /// Declared before the runtime, so dropped before it: the server hears
    /// its client hang up and ends, aborting the loads in flight, before
    /// the runtime is torn down ([`BoundedRuntime`]).
    engine: Engine,
    runtime: BoundedRuntime,
    /// Kept alive for as long as the session: dropping it ends the server.
    _server: std::thread::JoinHandle<()>,
}

/// A live session's runtime, torn down within
/// [`SessionConfig::teardown_timeout`].
///
/// Dropped after the session's stream, so its server has been told the
/// client went: it waits for the server to end — the server aborts every
/// load still in flight as it does — then shuts the runtime down, the two
/// within the bound. What has not stopped by then (a load that never
/// yields, a blocking call) is said, with how long it waited, and let go:
/// it runs on its own threads until it ends or the process does.
struct BoundedRuntime {
    runtime: Option<tokio::runtime::Runtime>,
    /// Told when the server's loop has returned.
    server_ended: std::sync::mpsc::Receiver<()>,
    bound: Duration,
}

impl std::ops::Deref for BoundedRuntime {
    type Target = tokio::runtime::Runtime;
    fn deref(&self) -> &Self::Target {
        self.runtime
            .as_ref()
            .expect("a session's runtime lives as long as the session")
    }
}

impl Drop for BoundedRuntime {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        // Inside an async context a runtime may not be waited for: it is
        // let go at once.
        if tokio::runtime::Handle::try_current().is_ok() {
            runtime.shutdown_background();
            return;
        }
        let began = std::time::Instant::now();
        let server = self.server_ended.recv_timeout(self.bound);
        let server_ended = !matches!(server, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        let metrics = runtime.metrics();
        runtime.shutdown_timeout(self.bound.saturating_sub(began.elapsed()));
        let waited = began.elapsed();
        // Counted after the shutdown: the tasks it could not drop, each held
        // by a worker in a poll that never returned. A blocking call is no
        // task of these: the shutdown running out its bound is what says one
        // is left.
        let left_tasks = metrics.num_alive_tasks();
        let ran_out = waited >= self.bound;
        if !server_ended || left_tasks > 0 || ran_out {
            tracing::warn!(
                left_tasks,
                server_ended,
                ran_out,
                waited_ms = waited.as_millis() as u64,
                bound_ms = self.bound.as_millis() as u64,
                "SESSION-TEARDOWN: {left_tasks} task(s) and any blocking call still running \
                 were left after waiting {waited:?} of the session's {:?} teardown bound; \
                 they run on their own threads until they end or the process does",
                self.bound
            );
        }
    }
}

/// A session over one scene, from one of two places.
///
/// The split is the whole architecture in one type. A **live** session
/// resolves ion and Bing, traverses, loads, drapes, bakes and encodes — the
/// CPU work that is 89 % of a farm job's cost and the reason a render job was
/// paying for a globe it could have been handed. A **packed** session opens a
/// file.
///
/// What a packed session does not have is the point of it: no network, no ion
/// token, no traversal, no convergence. A frame it answers is not reproducible
/// because a race was stabilised; there is no race.
pub struct Session(Source);

enum Source {
    Live(Box<Live>),
    Packed(crate::packed::Packed),
}

impl Session {
    /// Reads a scene from a pack instead of from the network.
    ///
    /// `scene` is the digest the caller believes it is rendering. A pack that
    /// answers a different one is refused here rather than rendered: that is
    /// the one failure a split pipeline adds and a live one does not have —
    /// rendering last week's bake of another trajectory, successfully.
    pub fn from_pack(
        path: &std::path::Path,
        scene: Option<&str>,
    ) -> Result<Self, crate::packed::PackedError> {
        Ok(Self(Source::Packed(crate::packed::Packed::open(
            path, scene,
        )?)))
    }

    /// Whether this session reads a pack rather than the network.
    pub fn is_packed(&self) -> bool {
        matches!(self.0, Source::Packed(_))
    }

    /// Starts a live session over an already-resolved tree and loader.
    pub fn new(
        tree: Box<dyn TileTree>,
        loader: Arc<dyn TileLoader>,
        config: SessionConfig,
    ) -> std::io::Result<Self> {
        Ok(Self(Source::Live(Box::new(Live::new(
            tree, loader, config,
        )?))))
    }

    pub(crate) fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
        Live::runtime()
    }

    pub(crate) fn from_parts(
        runtime: tokio::runtime::Runtime,
        tree: Box<dyn TileTree>,
        loader: Arc<dyn TileLoader>,
        config: SessionConfig,
    ) -> std::io::Result<Self> {
        Ok(Self(Source::Live(Box::new(Live::from_parts(
            runtime, tree, loader, config,
        )?))))
    }

    pub(crate) fn set_heights(&mut self, heights: Arc<tuile_terrain::TerrainHeights>) {
        if let Source::Live(live) = &mut self.0 {
            live.engine.heights = Some(heights);
        }
    }

    pub(crate) fn set_provenance(&mut self, provenance: Arc<tuile_planetary::Provenance>) {
        if let Source::Live(live) = &mut self.0 {
            live.engine.provenance = Some(provenance);
        }
    }

    /// The ground's heights, read from the terrain this session has resident.
    ///
    /// The same terrain the frames are selected from, so a height read here is
    /// the height the pack shows: a caller that places a camera against the
    /// ground — clearing a ridge between the eye and what it films — decides
    /// on the ground the bake will draw, not on a second copy of it. `None` for
    /// a packed session and for a live one over a source that keeps no heights.
    pub fn heights(&self) -> Option<Arc<tuile_terrain::TerrainHeights>> {
        match &self.0 {
            Source::Live(live) => live.engine.heights.clone(),
            Source::Packed(_) => None,
        }
    }

    /// Keeps, from now on, the terrain mesh of every tile that becomes
    /// resident, for [`Self::ground`] — whatever the session's `finish`
    /// does with it. Tiles already resident have none. Nothing for a packed
    /// session.
    pub fn keep_ground(&mut self) {
        if let Source::Live(live) = &mut self.0 {
            live.engine.keep_ground();
        }
    }

    /// [`Self::keep_ground`], and beside what it keeps, every mesh as it
    /// came — the whole of it, which is what keeping the ground used to
    /// cost — for [`Self::ground_as_it_came`]. For tests that compare the
    /// two grounds on one session; never for a bake.
    #[doc(hidden)]
    pub fn keep_ground_and_meshes(&mut self) {
        if let Source::Live(live) = &mut self.0 {
            live.engine.keep_ground_and_meshes();
        }
    }

    /// The ground [`Self::ground`] draws, drawn the way it was before the
    /// meshes were kept small: from the meshes as they came, each tile
    /// prepared again and stitched on a stitching of its own. The same
    /// selection, the same functions; `None` unless the session was asked
    /// to [keep the meshes](Self::keep_ground_and_meshes).
    #[doc(hidden)]
    pub fn ground_as_it_came(
        &self,
        how: tuile_film::ground::Prepare,
    ) -> Option<tuile_film::ground::Ground> {
        match &self.0 {
            Source::Live(live) => live.engine.ground_as_it_came(how),
            Source::Packed(_) => None,
        }
    }

    /// The ground the last frame's selection draws, as a film's renderer
    /// draws it: each tile's mesh prepared as `how` says (skirts,
    /// smoothing), then stitched to its neighbours — the renderer's own
    /// functions (`tuile_film::ground`). A camera placed against it is
    /// placed against the picture.
    ///
    /// `None` for a packed session, and for a live one not asked to
    /// [keep the ground](Self::keep_ground).
    ///
    /// Always stitched: neither this nor [`Self::ground_as_it_came`] can
    /// draw the ground otherwise.
    ///
    /// ```compile_fail
    /// fn unstitched(s: &mut tuile_bake::Session, how: tuile_film::ground::Prepare) {
    ///     let _ = s.ground(how, false);
    /// }
    /// ```
    ///
    /// ```compile_fail
    /// fn unstitched(s: &tuile_bake::Session, how: tuile_film::ground::Prepare) {
    ///     let _ = s.ground_as_it_came(how, false);
    /// }
    /// ```
    pub fn ground(
        &mut self,
        how: tuile_film::ground::Prepare,
    ) -> Option<tuile_film::ground::Ground> {
        match &mut self.0 {
            Source::Live(live) => live.engine.ground(how),
            Source::Packed(_) => None,
        }
    }

    /// The last frame's selection, frozen for its ground: each selected
    /// tile whose terrain the session keeps, with that terrain. A
    /// [`crate::GroundDrawer`] builds its ground — anywhere, any time
    /// after — exactly as [`Self::ground`] would have now. `None` where
    /// [`Self::ground`] answers none.
    pub fn selected_ground(&self) -> Option<crate::drawer::Selected> {
        match &self.0 {
            Source::Live(live) => live.engine.selected_ground(),
            Source::Packed(_) => None,
        }
    }

    /// What the last frame converged on, as one number: its selected tiles,
    /// in order ([`tuile_core::determinism::digest`]). Two runs that agree
    /// on every frame's digest selected the same tiles every frame. `None`
    /// for a packed session.
    pub fn selection_digest(&self) -> Option<u64> {
        match &self.0 {
            Source::Live(live) => Some(live.engine.selection_digest()),
            Source::Packed(_) => None,
        }
    }

    /// The bytes the ground a camera is kept over takes: what is kept of
    /// every resident tile, what is prepared of the selected ones, and what
    /// the last [`Self::ground`] built on them. `None` where
    /// [`Self::ground`] answers none.
    pub fn ground_memory(&self) -> Option<GroundMemory> {
        match &self.0 {
            Source::Live(live) => live.engine.ground_memory(),
            Source::Packed(_) => None,
        }
    }

    /// Resolves one frame for the given views.
    ///
    /// The two sources answer the same question by opposite means: one
    /// converges a traversal against a network, the other looks up the camera
    /// in a table. Which is why the packed side takes the *views* rather than
    /// a frame number — a Hydra host cooks at a timecode and hands a session a
    /// camera, and asking it for a frame number would mean changing the ABI
    /// and the procedural for a fact the camera already carries.
    pub fn frame(&mut self, views: Vec<ViewStateParams>) -> Result<Frame, FrameError> {
        match &mut self.0 {
            Source::Live(live) => live.frame(views),
            Source::Packed(packed) => packed.frame(&views),
        }
    }

    /// One frame of a camera path: **one pose, one convergence**.
    ///
    /// This is how an offline consumer drives a session, and the fact that it
    /// is *one* view is the whole content of the method. [`Self::frame`] takes
    /// a vector because a stereo rig or a cube map genuinely has several eyes
    /// looking at once; a film does not. A film has one eye that moves, and
    /// the temptation — converging a whole stretch of a path at once, on the
    /// theory that frusta which overlap by 99% ought to cost about as much as
    /// one — is a trap.
    ///
    /// It is a trap because a traversal keeps re-running as tiles land, and
    /// every re-run evaluates every view it was given. The work goes as
    /// *arrivals × views*, not as tiles. Measured over Cesium World Terrain at
    /// 3840×2160 and SSE 3, from cold:
    ///
    /// | views in one convergence | tiles selected | wall clock |
    /// |---|---|---|
    /// | 6 | 1711 | 28.6 s |
    /// | 60 | 3401 | 365 s |
    /// | 300 | — | did not converge in 900 s |
    ///
    /// Ten times the views buys twice the tiles and thirteen times the wait,
    /// and enough of them buys nothing at all. Frame by frame costs nothing
    /// extra in exchange, because residency carries: a camera moves a few
    /// metres between frames and re-selects almost the same ground.
    ///
    /// The viewport belongs to the call rather than to the pose because a pack
    /// is the bake of the viewport it was made for, while a tape of poses is
    /// not: the same path can be filmed at two sizes, and they are two packs.
    pub fn frame_for_pose(
        &mut self,
        pose: &tuile_tape::Frame,
        viewport: (f64, f64),
    ) -> Result<Frame, FrameError> {
        self.frame(vec![pose_view(pose, viewport)])
    }

    /// The views of the frames that come next, in their order: their tiles
    /// are loaded while this session converges and places the ones before
    /// — with the load slots the current frame leaves, never in its place —
    /// and kept between frames ([`SessionConfig::release_beyond`]) until
    /// they are drawn. Replaces the views given before. What any frame
    /// selects is the same with or without them: only when its tiles
    /// arrive changes (`ClientMessage::Ahead`). Nothing for a packed
    /// session, which loads nothing.
    pub fn ahead(&mut self, views: Vec<ViewStateParams>) -> Result<(), FrameError> {
        match &mut self.0 {
            Source::Live(live) => live.engine.ahead(views),
            Source::Packed(_) => Ok(()),
        }
    }
}

/// How many frames ahead of the one it converges a bake announces
/// ([`Session::ahead`]), unless `TUILE_BAKE_AHEAD` says: a tuning of how
/// far the loads may run before the frames that need them.
pub(crate) fn frames_ahead() -> usize {
    count_knob("TUILE_BAKE_AHEAD").unwrap_or(FRAMES_AHEAD)
}

/// The frames a bake announces at the frame `index` of its sequence:
/// [`crate::stages::coming`], [`frames_ahead`] of them.
pub(crate) fn announced(index: usize, len: usize) -> Option<std::ops::Range<usize>> {
    crate::stages::coming(frames_ahead(), index, len)
}

/// The pool tiles are finished on, as the engine is lent it.
struct FinishPool;

impl Offload for FinishPool {
    fn submit(&self, job: Job) {
        finish_pool().spawn(job);
    }
}

impl Live {
    /// Starts a session over an already-resolved tree and loader.
    ///
    /// The host resolves its own sources — this crate knows nothing about ion,
    /// Bing or HTTP, exactly like every other consumer of the core.
    pub fn new(
        tree: Box<dyn TileTree>,
        loader: Arc<dyn TileLoader>,
        config: SessionConfig,
    ) -> std::io::Result<Self> {
        Self::from_parts(Self::runtime()?, tree, loader, config)
    }

    /// The runtime a session drives everything on.
    ///
    /// Exposed to the crate because resolving sources is itself async — an ion
    /// endpoint and a Bing metadata document have to be fetched before there is
    /// a tree to hand over — and doing that on a second runtime would mean two
    /// thread pools and two sets of connections for one session.
    ///
    /// `TUILE_SESSION_THREADS` sets its worker count; unset, the threads
    /// available to the process ([`available_threads`]).
    pub(crate) fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(count_knob("TUILE_SESSION_THREADS").unwrap_or_else(available_threads))
            .enable_all()
            .build()
    }

    /// Starts a session on an already-built runtime.
    pub(crate) fn from_parts(
        runtime: tokio::runtime::Runtime,
        tree: Box<dyn TileTree>,
        loader: Arc<dyn TileLoader>,
        config: SessionConfig,
    ) -> std::io::Result<Self> {
        let traversal = exact_traversal(config.traversal.clone());
        let budget = exact_budget(config.budget.clone());
        let bound = config.teardown_timeout;
        let means = Means {
            textures: Arc::new(TextureMemo::default()),
            drawer: GroundDrawer::new(),
            work: Arc::new(FinishPool),
            watch: Arc::new(crate::progress::ProcessWatch),
        };
        let (engine, server) = Engine::open(tree, loader, config, traversal, budget, means)?;
        // Loads run as tasks on the session's runtime: they advance while the
        // server traverses, and arrivals ready together are answered by one
        // pass. What a frame settles on does not depend on the order they land
        // in: the refine hysteresis remembers what the previous frame chose,
        // not what a pass drew while tiles were on their way.
        let spawn = tuile_core::runtime::Spawn::Tokio(runtime.handle().clone());
        tracing::info!(loads = ?spawn, "where the session's loads run");
        let server = server.with_spawn(spawn);

        // The server runs on its own runtime handle so a frame call can block
        // the calling thread — which is what Hydra's cook wants — without
        // deadlocking against the loads it is waiting for. The loads
        // themselves are tasks on the same runtime's workers,
        // so they advance while this thread traverses.
        let handle = runtime.handle().clone();
        let (ended, server_ended) = std::sync::mpsc::channel();
        let server_thread = std::thread::Builder::new()
            .name("tuile-hydra-server".into())
            .spawn(move || {
                handle.block_on(server.run());
                let _ = ended.send(());
            })?;
        Ok(Self {
            engine,
            runtime: BoundedRuntime {
                runtime: Some(runtime),
                server_ended,
                bound,
            },
            _server: server_thread,
        })
    }

    /// Resolves one frame for the given views, blocking until it converges
    /// or [`SessionConfig::frame_timeout`] has passed.
    pub fn frame(&mut self, views: Vec<ViewStateParams>) -> Result<Frame, FrameError> {
        // Where the frame is, for whoever asks while it waits: the lane goes
        // back to idle when the frame returns, by whichever way.
        let _selecting = crate::progress::InPhase::new(
            crate::progress::Lane::Main,
            crate::progress::Phase::Select,
        );
        let timeout = self.engine.config.frame_timeout;
        let Self {
            engine, runtime, ..
        } = self;
        runtime
            .block_on(async { tokio::time::timeout(timeout, engine.frame(views)).await })
            .unwrap_or(Err(FrameError::TimedOut(timeout)))
    }
}

/// The pool tiles are finished on: one thread per core (unless
/// `TUILE_FINISH_THREADS` says), built once per process.
pub(crate) fn finish_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("TUILE_FINISH_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n: &usize| *n > 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()));
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("tuile-finish-{i}"))
            .build()
            .expect("the tile finishing pool")
    })
}

/// A numeric knob from the environment, or its default.
///
/// The USD path's tuning lives in the environment on purpose: the stage
/// carries the SHOT (camera, assets, SSE), the job carries the MACHINE
/// (memory, concurrency, sharpness ceilings) — a farm pod and a laptop
/// render the same manifest with different envs.
fn env_knob<T: std::str::FromStr + PartialOrd>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<T>().ok())
        .unwrap_or(default)
}

/// A positive count from `raw`, or `None` when it is absent, unparsable or
/// zero — the caller's default then applies, since a pool of no threads or a
/// limit of nothing in flight would never finish anything.
pub(crate) fn parse_count(raw: Option<&str>) -> Option<usize> {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
}

/// The threads this process may run on: `available_parallelism`, which on
/// Linux honours a cgroup CPU quota, so a container gets its share rather
/// than the host's core count. Two when it cannot be told.
pub(crate) fn available_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get())
}

/// [`parse_count`] of the environment variable `name`.
///
/// For concurrency knobs, read where the pool or runtime they size is built,
/// never per request.
pub(crate) fn count_knob(name: &str) -> Option<usize> {
    parse_count(std::env::var(name).ok().as_deref())
}

/// The traversal a bulk frame runs, whatever the caller asked for.
///
/// Holes are forbidden: a bulk frame has no "while", it is ready or it
/// fails, and what it is ready with must not depend on how fast the tiles
/// came. The rest of what makes a bulk frame exact — no stand-ins, no
/// residency limit, no cancelling what a frame waits on, no subtree given up
/// on — is the batch budget's ([`exact_budget`], `BudgetConfig::batch`), not
/// the traversal's.
///
/// Public because a **bake** has to be able to name what it baked. A pack is
/// the bake of the settings it was made with, not of the defaults, so the
/// scene digest is computed over the config this returns — the resolved one,
/// after every knob above has been read. Computing it over the config before
/// resolution would give two packs made with different maximum screen-space
/// errors the same name, and they would answer for each other.
pub fn exact_traversal(config: Config) -> Config {
    Tuning::of_environment().traversal(config)
}

/// The budget a bulk frame runs on: `budget` with the environment's knobs.
///
/// - `TUILE_PINNED_LEVEL` sizes the coarse pyramid every session primes: the
///   floor under the globe, never let go, and 2730 tiles of it is most of a
///   cold frame's cost. `-1` leaves no floor.
/// - `TUILE_IMAGERY_BOOST` is how many levels a drape may climb above its
///   terrain tile (`imagery_over_terrain_cap`).
/// - `TUILE_LOAD_TIMEOUT_S` is how long one load may take before the
///   session ends on it (`load_timeout`, 120 s in `BudgetConfig::batch`):
///   set it to cover the retry envelope of the client the tiles come
///   through, every attempt and backoff of one tile.
///
/// Public for the same reason as [`exact_traversal`]: what decides a
/// frame's content goes into the name of the scene a pack is the bake of
/// ([`crate::budget_settings`]).
pub fn exact_budget(budget: BudgetConfig) -> BudgetConfig {
    Tuning::of_environment().budget(budget)
}

impl Tuning {
    /// What this machine's environment changes of a bake.
    ///
    /// - `TUILE_CULL=0` keeps every tile the traversal reaches, however far
    ///   off screen, and `TUILE_NO_HORIZON_CULL` the far side of the planet:
    ///   diagnoses, not modes to render in.
    /// - `TUILE_MAX_SSE` overrides the manifest's `tuile:maxSse` for a
    ///   machine-side sweep, without rewriting the stage and rebuilding an
    ///   image for each value.
    /// - `TUILE_UNIFORM_RADIUS` sizes the uniform disc; 0 disables it.
    /// - The budget's three: see [`exact_budget`].
    pub fn of_environment() -> Self {
        let asked = Self::default();
        let positive = |v: f64| (v > 0.0).then_some(v);
        let radius = asked.uniform_radius.unwrap_or(0.0);
        Self {
            cull: env_knob("TUILE_CULL", 1u32) != 0,
            horizon_culling: std::env::var("TUILE_NO_HORIZON_CULL").is_err(),
            maximum_screen_space_error: positive(env_knob("TUILE_MAX_SSE", 0.0)),
            uniform_radius: positive(env_knob("TUILE_UNIFORM_RADIUS", radius)),
            pinned_level: parsed::<i64>("TUILE_PINNED_LEVEL").map(|l| u32::try_from(l).ok()),
            imagery_over_terrain: parsed("TUILE_IMAGERY_BOOST"),
            load_timeout: parsed::<f64>("TUILE_LOAD_TIMEOUT_S")
                .filter(|s| s.is_finite() && *s > 0.0)
                .map(|s| tuile_core::budget::Micros((s * 1e6) as u64)),
        }
    }
}

/// The environment variable `name`, when it is there and reads as a `T`.
fn parsed<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.trim().parse().ok()
}

#[cfg(test)]
pub(crate) mod tests {

    #[test]
    fn a_count_knob_is_a_positive_number_or_nothing() {
        use super::parse_count;
        assert_eq!(parse_count(None), None);
        assert_eq!(parse_count(Some("")), None);
        assert_eq!(parse_count(Some("two")), None);
        assert_eq!(parse_count(Some("-2")), None);
        assert_eq!(parse_count(Some("0")), None);
        assert_eq!(parse_count(Some("3")), Some(3));
        assert_eq!(parse_count(Some(" 12\n")), Some(12));
    }

    use super::*;
    use crate::{Cancel, Finish};
    use glam::DVec3;
    use tuile_core::content::{DecodedTexture, DecodedTileContent};
    use tuile_core::protocol::{ClientMessage, GeometryStream};
    use tuile_core::source::TileId;

    /// A frame holding one tile with one small opaque texture.
    fn frame_with_a_texture() -> Frame {
        Frame::new(
            "ion-1-2",
            vec![Arc::new(TileGeometry {
                tile: TileId(7),
                origin_ecef: DVec3::ZERO,
                content: DecodedTileContent {
                    points: Vec::new(),
                    shed: Vec::new(),
                    apart: None,
                    water: None,
                    withheld_drape: None,
                    copyright: None,
                    meshes: Vec::new(),
                    textures: vec![DecodedTexture::from_rgba8(2, 2, vec![255u8; 2 * 2 * 4])],
                    imagery: Vec::new(),
                    local_origin_ecef: DVec3::ZERO,
                    transform_local: glam::Mat4::IDENTITY,
                },
                baked: None,
                memoized: None,
                refs: None,
                shape: None,
                night: None,
            })],
        )
    }

    /// Both sides derive the texture's name from this one function, so it is
    /// worth pinning: a change here silently unresolves every material.
    #[test]
    fn the_texture_uri_is_stable_and_scheme_qualified() {
        assert_eq!(
            Frame::texture_uri("ion-1-2", TileId(7), 0, 0),
            "tuile://ion-1-2/tile/7/texture/0.0000000000000000.png"
        );
    }

    /// The fetch wave may not exceed what can be on the wire.
    ///
    /// The two numbers live in different crates and drifted apart: the wave
    /// said 256 while the client held 64 connections per host, so three
    /// requests in four were queued inside the process rather than issued. The
    /// symptom is not a failure — it is memory held, timeouts that measure the
    /// queue, and an origin answering 500 to a flood.
    #[test]
    fn the_fetch_wave_fits_the_connection_pool() {
        let budget = exact_budget(SessionConfig::default().budget);
        for (class, in_flight) in budget.max_in_flight.iter() {
            assert!(
                in_flight as usize <= tuile_native_fetchers::CONNECTIONS_PER_HOST,
                "{class:?}: {in_flight} requests in flight against {} connections — \
                 the surplus only queues",
                tuile_native_fetchers::CONNECTIONS_PER_HOST,
            );
        }
    }

    /// The same tile re-draped is a different picture, so it must be a
    /// different asset: any cache between here and the renderer keys on this
    /// name, and one that did not change would keep serving the old pixels.
    #[test]
    fn a_redraped_tile_gets_a_new_asset_name() {
        assert_ne!(
            Frame::texture_uri("ion-1-2", TileId(7), 0, 0xdead),
            Frame::texture_uri("ion-1-2", TileId(7), 0, 0xbeef)
        );
    }

    /// And the name a frame hands out is the one built from the drape it
    /// actually baked — not a guess made at the boundary.
    ///
    /// The dataset is given to `finish_tile`, not only to the frame, because
    /// the name is now stamped when the mosaic is encoded — which is on
    /// arrival, so that the raw pixels can be dropped. In a session the two are
    /// the same string (`config.dataset`); here they have to be written twice.
    #[test]
    fn the_encoded_uri_carries_the_tile_s_own_drape() {
        let memo = Arc::new(TextureMemo::default());
        let tile = finish_tile(&memo, "ion-1-2", TileId(7), draped_content(), 256);
        let drape = tile.drape();
        assert_ne!(drape, 0, "a draped tile is keyed by its drape");
        let frame = Frame::with_memo("ion-1-2", vec![Arc::new(tile)], memo);
        let texture = frame.texture_png(0, 0).expect("encoding").expect("present");
        assert_eq!(
            texture.uri,
            Frame::texture_uri("ion-1-2", TileId(7), 0, drape)
        );
    }

    /// The whole reason the dataset is in the path: a TileId is unique within
    /// one tree, so two sessions hand out the same ids for different tiles and
    /// a resolver keyed on the id alone would answer with the wrong imagery —
    /// silently, since the bytes are a valid PNG either way.
    #[test]
    fn two_datasets_never_collide_on_a_tile_id() {
        assert_ne!(
            Frame::texture_uri("ion-1-2", TileId(7), 0, 0),
            Frame::texture_uri("ion-1-3812", TileId(7), 0, 0)
        );
    }

    #[test]
    fn a_texture_encodes_to_png() {
        let frame = frame_with_a_texture();
        let texture = frame
            .texture_png(0, 0)
            .expect("encoding")
            .expect("the texture exists");
        assert_eq!(
            texture.uri,
            "tuile://ion-1-2/tile/7/texture/0.0000000000000000.png"
        );
        // The PNG signature, so this is decodable bytes rather than the raw
        // RGBA the host's image plugin cannot read.
        assert_eq!(&texture.png[..8], b"\x89PNG\r\n\x1a\n");
    }

    /// The C boundary hands out a pointer into these bytes and promises it
    /// stays valid for the frame's life. That only holds if the second call
    /// returns the same allocation rather than encoding again.
    #[test]
    fn encoding_happens_once_and_the_bytes_do_not_move() {
        let frame = frame_with_a_texture();
        let first = frame.texture_png(0, 0).expect("encoding").expect("present");
        let second = frame.texture_png(0, 0).expect("encoding").expect("present");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.png.as_ptr(), second.png.as_ptr());
    }

    /// An untextured tile and a past-the-end index are ordinary answers, not
    /// errors — a caller enumerates until one of them comes back.
    #[test]
    fn absent_textures_report_absence_rather_than_failing() {
        let frame = frame_with_a_texture();
        assert!(frame.texture_png(0, 1).expect("no error").is_none());
        assert!(frame.texture_png(9, 0).expect("no error").is_none());
    }

    /// A frame must give the patience room to work.
    ///
    /// The two numbers live in different crates and contradicted each other:
    /// 182 s of retry budget against a 120 s frame, so the chain could never
    /// finish inside a frame. Nothing failed loudly — the retries logged at
    /// `debug` — so the bake reported only that frame 1 had not converged,
    /// which is true and says nothing.
    ///
    /// Both shapes have to stay sound, because the profile is a knob:
    ///
    /// - bounded patience — the frame must outlast it, or the retries are
    ///   decoration;
    /// - unlimited patience — the frame is the sole bound, so it must be
    ///   finite *and* long enough for the waiting to amount to something. A
    ///   frame shorter than a handful of backoffs gives up after two attempts
    ///   and the word "patient" means nothing.
    #[test]
    fn a_frame_gives_the_patience_room_to_work() {
        let retry = tuile_native_fetchers::RetryConfig::patient();
        let frame = SessionConfig::default().frame_timeout;
        match retry.budget() {
            Some(budget) => assert!(
                frame > budget,
                "a tile may wait {budget:?} and the frame gives up at {frame:?}: \
                 the retry chain can never finish inside a frame"
            ),
            None => assert!(
                frame >= retry.max_backoff * 10,
                "unlimited patience inside a {frame:?} frame is {} attempts at \
                 a {:?} ceiling — not patience, decoration",
                frame.as_secs_f64() / retry.max_backoff.as_secs_f64(),
                retry.max_backoff
            ),
        }
    }

    #[test]
    fn the_default_frame_timeout_is_finite() {
        // A bulk frame can block forever on a hung fetch or a budget too small
        // to converge. The default must bound that, not inherit it.
        let config = SessionConfig::default();
        assert!(config.frame_timeout > Duration::ZERO);
        assert!(config.frame_timeout < Duration::from_secs(3600));
    }

    /// A failed tile does not leave a hole — an ancestor stands in — so a frame
    /// can look fine and be wrong. Anything keeping its output wants this loud.
    #[test]
    fn tile_errors_fail_the_frame_by_default() {
        assert!(SessionConfig::default().fail_on_tile_errors);
    }

    /// Whatever the caller's traversal config says, a bulk frame is exact:
    /// holes stay forbidden, and the session runs on the batch budget.
    #[test]
    fn bulk_traversal_is_exact_whatever_the_caller_asked() {
        let exact = exact_traversal(Config {
            forbid_holes: false,
            ..Config::default()
        });
        assert!(exact.forbid_holes);
        assert_eq!(
            SessionConfig::default().budget.policy,
            tuile_core::budget::Policy::Batch
        );
    }

    /// Une erreur d'écran posée par l'appelant survit à la résolution.
    ///
    /// C'est la moitié utile du correctif de septembre 2026 : le lanceur
    /// savait nommer `--sse 3` et le bake cuisait à 16, parce que la valeur
    /// n'arrivait jamais jusqu'ici. Elle arrive maintenant par
    /// `config.session.traversal`, et ce test dit que `exact_traversal` —
    /// qui écrase délibérément `forbid_holes` — ne l'écrase
    /// PAS au passage. Il ne couvre pas la plomberie du shell : que
    /// `bake_job.sh` passe bien `--sse` ne se vérifie qu'en lisant la ligne
    /// `BAKE-BEGIN` d'une vraie cuisson.
    #[test]
    fn an_explicit_screen_space_error_survives_resolution() {
        let exact = exact_traversal(Config {
            maximum_screen_space_error: 3.0,
            ..Config::default()
        });
        assert_eq!(exact.maximum_screen_space_error, 3.0);
        // Et le défaut reste le défaut quand personne ne demande rien.
        assert_eq!(
            exact_traversal(Config::default()).maximum_screen_space_error,
            Config::default().maximum_screen_space_error
        );
    }

    /// A tile's reference into the tile store is taken from what the loader
    /// noted, before the layers are composed and gone.
    #[test]
    fn a_finished_tile_says_where_it_comes_from_when_the_loader_noted_it() {
        use tuile_core::raster::ImageryCoord;
        let tile = TileId(7);
        let (level, x, y) = tile.terrain_coord();
        let coord = tuile_terrain::TileCoord::new(level, x, y);
        let imagery = ImageryCoord {
            level: 0,
            x: 0,
            y: 0,
        };
        let memo = TextureMemo::default();

        // Nothing noted, or no record at all: no reference.
        let silent = tuile_planetary::Provenance::default();
        for provenance in [None, Some(&silent)] {
            let finished = finish_tile_from(&memo, "t", tile, draped_content(), 256, provenance);
            assert_eq!(finished.refs, None);
        }

        // The terrain alone is half a reference, which is none.
        let noted = tuile_planetary::Provenance::default();
        let centre = draped_content().local_origin_ecef.to_array();
        noted.fetched_terrain(coord, centre, tuile_planetary::digest(b"terrain bytes"));
        let half = finish_tile_from(&memo, "t", tile, draped_content(), 256, Some(&noted));
        assert_eq!(half.refs, None);

        noted.fetched_imagery(imagery, b"imagery bytes");
        let content = draped_content();
        let layer = content.imagery[0].clone();
        let side = tuile_core::raster::composed_side(&content.imagery, 256);
        let finished = finish_tile_from(&memo, "t", tile, content, 256, Some(&noted));
        assert!(
            finished.content.imagery.is_empty(),
            "the layers are consumed"
        );
        let refs = finished.refs.expect("a reference");
        assert_eq!(
            refs.terrain.digest,
            tuile_planetary::digest(b"terrain bytes")
        );
        assert_eq!(
            (
                u32::from(refs.terrain.level),
                u64::from(refs.terrain.x),
                u64::from(refs.terrain.y)
            ),
            (level, x, y)
        );
        assert_eq!(refs.composed_side, side);
        assert_eq!(refs.imagery.len(), 1);
        let placed = refs.imagery[0];
        assert_eq!(
            placed.tile.digest,
            tuile_planetary::digest(b"imagery bytes")
        );
        assert_eq!(
            (placed.coverage, placed.translation, placed.scale),
            (layer.coverage, layer.translation, layer.scale)
        );
    }

    /// A tile with draped imagery must cross the boundary as one owned
    /// texture: the bake happens in the session, before the ABI, or every ion
    /// terrain tile reports `base_color_texture == -1` and renders untextured.
    /// One tile of terrain with one draped imagery layer — the shape every
    /// ion tile arrives in, and the only one the bake path acts on.
    pub(crate) fn draped_content() -> DecodedTileContent {
        use tuile_core::content::{DecodedMesh, MaterialDesc};
        use tuile_core::geo::{geodetic_to_ecef, Geodetic};
        use tuile_core::raster::{uvs_geographic, GeoRect, ImageryCoord, ImageryLayer};
        let rect = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 0.01,
            north: 0.01,
        };
        let origin = geodetic_to_ecef(Geodetic {
            lon: 0.005,
            lat: 0.005,
            height: 0.0,
        });
        let positions = vec![[0.0f32; 3]; 3];
        let uvs = uvs_geographic(&positions, origin, &rect);
        DecodedTileContent {
            points: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            meshes: vec![DecodedMesh {
                bound: None,
                positions,
                normals: None,
                uvs: Some(uvs),
                indices: vec![0, 1, 2],
                material: MaterialDesc {
                    base_color_factor: [1.0; 4],
                    base_color_texture: None,
                    unlit: false,
                },
            }],
            textures: Vec::new(),
            imagery: vec![ImageryLayer {
                source: 0,
                coord: ImageryCoord {
                    level: 0,
                    x: 0,
                    y: 0,
                },
                texture: Arc::new(DecodedTexture::from_rgba8(2, 2, vec![128u8; 2 * 2 * 4])),
                coverage: [-0.1, -0.1, 1.1, 1.1],
                translation: [0.0, 0.0],
                scale: [1.0, 1.0],
            }],
            local_origin_ecef: origin,
            transform_local: glam::Mat4::IDENTITY,
        }
    }

    #[test]
    fn a_finished_tile_owns_its_mosaic() {
        use tuile_core::content::{DecodedMesh, MaterialDesc};
        use tuile_core::geo::{geodetic_to_ecef, Geodetic};
        use tuile_core::raster::{uvs_geographic, GeoRect, ImageryCoord, ImageryLayer};

        let rect = GeoRect {
            west: 0.0,
            south: 0.0,
            east: 0.01,
            north: 0.01,
        };
        let origin = geodetic_to_ecef(Geodetic {
            lon: 0.005,
            lat: 0.005,
            height: 0.0,
        });
        let positions = vec![[0.0f32; 3]; 3];
        let uvs = uvs_geographic(&positions, origin, &rect);
        let decoded = DecodedTileContent {
            points: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            meshes: vec![DecodedMesh {
                bound: None,
                positions,
                normals: None,
                uvs: Some(uvs),
                indices: vec![0, 1, 2],
                material: MaterialDesc {
                    base_color_factor: [1.0; 4],
                    base_color_texture: None,
                    unlit: false,
                },
            }],
            textures: Vec::new(),
            imagery: vec![ImageryLayer {
                source: 0,
                coord: ImageryCoord {
                    level: 0,
                    x: 0,
                    y: 0,
                },
                texture: Arc::new(DecodedTexture::from_rgba8(2, 2, vec![128u8; 2 * 2 * 4])),
                coverage: [-0.1, -0.1, 1.1, 1.1],
                translation: [0.0, 0.0],
                scale: [1.0, 1.0],
            }],
            local_origin_ecef: origin,
            transform_local: glam::Mat4::IDENTITY,
        };

        let memo = TextureMemo::default();
        let tile = finish_tile(&memo, "test", TileId(7), decoded, 256);
        assert!(tile.content.imagery.is_empty(), "the layers are consumed");
        assert_eq!(
            tile.content.meshes[0].material.base_color_texture,
            Some(0),
            "the material points at the baked texture"
        );
        // Owned, and owned ENCODED: the composed mosaic does not stay resident
        // as raw pixels. See `encode_baked`.
        assert!(
            tile.content.textures.is_empty(),
            "the raw mosaic is still resident"
        );
        assert!(tile.memoized.is_some(), "the tile carries its PNG");
    }

    /// A withheld drape keeps its identity, so the pack can reference it.
    ///
    /// The loader skips fetching a tile's imagery when the consumer already
    /// holds the composed drape, and hands back content with no layers and
    /// `withheld_drape` set. If `finish_tile` read that as "no imagery", the
    /// tile would get a drape of zero — and a drape of zero is what a pack
    /// stores for terrain that has no picture at all. Real ground, no texture,
    /// and every counter green.
    #[test]
    fn a_withheld_drape_survives_into_the_tile_s_identity() {
        let memo = TextureMemo::default();
        let mut content = draped_content();
        // What the loader produces: the identity, and none of the layers.
        let identity = tuile_core::raster::drape_identity(
            content.imagery.iter().map(|layer| layer.coord),
            256,
        );
        content.imagery.clear();
        content.withheld_drape = Some(identity);

        let tile = finish_tile(&memo, "ion-1-2", TileId(7), content, 256);
        assert_eq!(
            tile.drape(),
            identity,
            "the tile forgot which drape it stands for"
        );
        assert!(
            tile.content.textures.is_empty(),
            "nothing was fetched, so nothing can have been composed"
        );
        assert_eq!(
            tile.content.meshes[0].material.base_color_texture,
            Some(0),
            "the material must still point where the held drape will bind"
        );
    }

    /// And the identity it keeps is the one the layers would have produced.
    ///
    /// This is the whole contract between the two sides: the loader hashes the
    /// coords it is about to request, the consumer hashes the layers that
    /// arrived, and a drape is only withheld when those two numbers match. If
    /// they could differ for the same coords, a bake would skip a fetch and
    /// then fail to find what it skipped it for.
    #[test]
    fn the_withheld_identity_is_the_one_the_layers_would_have_given() {
        let memo = TextureMemo::default();
        let fetched = finish_tile(&memo, "ion-1-2", TileId(7), draped_content(), 256);

        let content = draped_content();
        let before = tuile_core::raster::drape_identity(
            content.imagery.iter().map(|layer| layer.coord),
            256,
        );
        assert_eq!(
            before,
            fetched.drape(),
            "the loader and the consumer disagree on what this drape is called"
        );
    }

    /// A freshly baked tile must not hold its mosaic in raw pixels.
    ///
    /// The measure, rather than the shape: a 2048² mosaic is sixteen mebibytes
    /// raw, and a bulk frame holds every tile it selected at once. Two bakes at
    /// 20 km died on exactly that (19 September 2026, status 137, before the
    /// first frame). PNG of the same picture is several times smaller, and a
    /// bake encodes every tile anyway — so the only thing eager encoding costs
    /// is the order the CPU is spent in.
    #[test]
    fn a_baked_tile_holds_no_raw_mosaic() {
        let memo = TextureMemo::default();
        let tile = finish_tile(&memo, "test", TileId(7), draped_content(), 256);
        let raw: usize = tile
            .content
            .textures
            .iter()
            .map(|t| t.texels.byte_len())
            .sum();
        assert_eq!(raw, 0, "{raw} bytes of raw mosaic stayed resident");
        let png = tile
            .memoized
            .as_ref()
            .expect("encoded on arrival")
            .png
            .len();
        // The header alone is 8 bytes; anything this small is not a picture.
        assert!(png > 32, "the PNG is {png} bytes — nothing was encoded");
    }

    /// A tree of two tiles with content — no file, no network, no GPU. Enough
    /// to exercise what the streaming protocol guarantees.
    struct TwoTiles;

    impl TileTree for TwoTiles {
        fn roots(&self) -> Vec<TileId> {
            vec![TileId(0)]
        }
        fn children(&self, id: TileId) -> Vec<TileId> {
            if id == TileId(0) {
                vec![TileId(1)]
            } else {
                Vec::new()
            }
        }
        fn parent(&self, id: TileId) -> Option<TileId> {
            (id == TileId(1)).then_some(TileId(0))
        }
        fn properties(&self, id: TileId) -> tuile_core::source::TileProperties {
            use tuile_core::math::{BoundingVolume, Sphere};
            tuile_core::source::TileProperties {
                bounding_volume: BoundingVolume::Sphere(Sphere {
                    center: DVec3::ZERO,
                    radius: if id == TileId(0) { 100.0 } else { 30.0 },
                }),
                geometric_error: if id == TileId(0) { 50.0 } else { 0.0 },
                refine: tuile_core::tileset::Refine::Replace,
                has_content: true,
            }
        }
    }

    /// Counts loads, so a test can say "the server never fetched it twice".
    struct CountingLoader(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl TileLoader for CountingLoader {
        async fn load(
            &self,
            _id: TileId,
        ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(tuile_core::source::Loaded::Content(draped_content()))
        }
    }

    fn a_view() -> ViewStateParams {
        ViewStateParams {
            position: DVec3::new(0.0, 0.0, 200.0),
            direction: DVec3::new(0.0, 0.0, -1.0),
            up: DVec3::new(0.0, 1.0, 0.0),
            viewport_px: glam::DVec2::new(960.0, 720.0),
            fovy_rad: 45f64.to_radians(),
            fov: None,
            scale: 1.0,
            casting: None,
            widened: 0.0,
            projection: tuile_core::traversal::Projection::Rectilinear,
        }
    }

    /// The reason this session keeps a residency at all.
    ///
    /// The server sends a tile's `Content` **once per residency** and never
    /// again. A consumer that rebuilt its state each frame — which is what
    /// happened while Blender rebuilt the whole scene index — saw the tiles on
    /// the first frame and nothing afterwards. Revert the residency and the
    /// second frame comes back empty, which is exactly what this pins.
    #[test]
    fn a_second_frame_still_sees_tiles_whose_content_came_once() {
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(CountingLoader(Arc::clone(&loads))),
            SessionConfig::default(),
        )
        .expect("session");

        let first = session.frame(vec![a_view()]).expect("frame 1");
        assert!(!first.tiles.is_empty(), "the first frame has ground");
        let loaded_once = loads.load(std::sync::atomic::Ordering::Relaxed);
        assert!(loaded_once > 0, "something was actually fetched");

        let second = session.frame(vec![a_view()]).expect("frame 2");
        assert_eq!(
            second.tiles.len(),
            first.tiles.len(),
            "the second frame sees the same ground"
        );
        assert_eq!(
            loads.load(std::sync::atomic::Ordering::Relaxed),
            loaded_once,
            "and nothing was fetched a second time"
        );
        assert!(
            Arc::ptr_eq(&first.tiles[0], &second.tiles[0]),
            "it is the same tile, not a copy of it"
        );
    }

    /// **A frame is polled on the caller's own thread**, and a host's thread
    /// may have no more than the 2 MiB a spawned one gets: a host that
    /// grounds a track from such a thread aborted in a debug build ("has
    /// overflowed its stack") once a frame's future had grown.
    #[test]
    fn a_frame_resolves_on_a_thread_with_a_two_mib_stack() {
        let tiles = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(|| {
                let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let config = SessionConfig {
                    finish: Finish::Identity,
                    release_beyond: Some(0),
                    ..SessionConfig::default()
                };
                let mut session =
                    Session::new(Box::new(TwoTiles), Arc::new(CountingLoader(loads)), config)
                        .expect("session");
                session.frame(vec![a_view()]).expect("frame").tiles.len()
            })
            .expect("thread")
            .join()
            .expect("the frame");
        assert!(tiles > 0);
    }

    /// The most a frame's future may hold. It lives on the caller's stack
    /// while it is polled, and a debug build moves it through several frames
    /// of that stack on the way there. A future's size does not depend on
    /// the build's profile, so this holds what an optimised test run cannot
    /// see as an overflow.
    const FRAME_FUTURE_BYTES: usize = 16 * 1024;

    #[test]
    fn a_frame_s_future_is_small_enough_for_a_caller_s_stack() {
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(CountingLoader(loads)),
            SessionConfig::default(),
        )
        .expect("session");
        let Source::Live(live) = &mut session.0 else {
            panic!("a live session")
        };
        let bytes = std::mem::size_of_val(&live.engine.frame(vec![a_view()]));
        assert!(
            bytes <= FRAME_FUTURE_BYTES,
            "a frame's future holds {bytes} bytes, over {FRAME_FUTURE_BYTES}"
        );
    }

    /// What a frame does is on the progress while it resolves, and the lane is
    /// free again once it has: a supervisor that asks mid-frame gets the
    /// counters of the selection, and one that asks after gets no stale phase.
    #[test]
    fn a_resolved_frame_leaves_its_counters_and_no_phase_behind() {
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(CountingLoader(loads)),
            SessionConfig::default(),
        )
        .expect("session");
        crate::progress::progress().begin_frame(7, 0, 1);
        session.frame(vec![a_view()]).expect("frame");
        let snap = crate::progress::snapshot();
        assert_eq!(snap.frame, Some(7));
        assert_eq!(snap.frames_done, 1);
        assert!(snap.messages > 0, "the pump took messages in");
        assert!(snap.visited > 0, "the selection's visits are kept");
        assert_eq!(
            snap.max_visits,
            u64::from(SessionConfig::default().traversal.max_visits)
        );
        assert_eq!(
            snap.lanes[0].phase, "idle",
            "the lane is free once the frame is"
        );
        assert!(
            snap.waits.iter().all(|w| !w.site.starts_with("converge")),
            "{snap}"
        );
    }

    /// The fix for sixty seconds a frame: a tile whose drape has already been
    /// baked and encoded is not composed again, and the second frame hands out
    /// the very same bytes rather than an identical copy.
    #[test]
    fn a_repeated_drape_is_baked_and_encoded_once() {
        let memo = Arc::new(TextureMemo::default());

        // Frame 1: nothing is known, so the mosaic is composed — then encoded
        // on the spot, which is why `textures` is already empty here.
        let first = finish_tile(&memo, "ion-1-2", TileId(7), draped_content(), 256);
        assert!(
            first.content.textures.is_empty(),
            "frame 1 composes, encodes, and lets the raw mosaic go"
        );
        let frame1 = Frame::with_memo("ion-1-2", vec![Arc::new(first)], Arc::clone(&memo));
        let png1 = frame1
            .texture_png(0, 0)
            .expect("encoding")
            .expect("present");

        // Frame 2: same tile, same drape — no bake, no encode.
        let second = finish_tile(&memo, "ion-1-2", TileId(7), draped_content(), 256);
        assert!(second.memoized.is_some(), "the drape is recognised");
        assert!(
            second.content.textures.is_empty(),
            "frame 2 skips the bake entirely"
        );
        assert_eq!(
            second.content.meshes[0].material.base_color_texture,
            Some(0),
            "the material still points at texture 0, served from the memo"
        );
        let frame2 = Frame::with_memo("ion-1-2", vec![Arc::new(second)], Arc::clone(&memo));
        let png2 = frame2
            .texture_png(0, 0)
            .expect("encoding")
            .expect("present");
        assert!(Arc::ptr_eq(&png1, &png2), "one allocation, two frames");
    }

    /// A drape at a different imagery level is a different picture, and must
    /// not be served from the memo — that is how a moving camera would keep
    /// yesterday's sharpness.
    #[test]
    fn a_different_drape_is_a_different_key() {
        let memo = Arc::new(TextureMemo::default());
        let baseline = finish_tile(&memo, "test", TileId(7), draped_content(), 256);
        let coarser = finish_tile(&memo, "test", TileId(7), draped_content(), 128);
        assert_ne!(
            baseline.baked.expect("keyed"),
            coarser.baked.expect("keyed"),
            "the bake size is part of what the pixels are"
        );
    }

    /// Terrain tiles where they are on the Earth: one at level 14 and its four
    /// children, flat, the parent at 600 m and the children at 640 m — so a
    /// height read says which of them is drawn.
    struct GeoQuad;

    const GEO_ROOT: (u32, u64, u64) = (14, 9000, 6200);

    fn geo_height(level: u32) -> f64 {
        600.0 + 40.0 * f64::from(level - GEO_ROOT.0)
    }

    fn geo_at(level: u32, x: u64, y: u64, u: f64, north: f64, height: f64) -> DVec3 {
        use std::f64::consts::PI;
        let size = PI / 2f64.powi(level as i32);
        tuile_core::geo::geodetic_to_ecef(tuile_core::geo::Geodetic {
            lon: -PI + (x as f64 + u) * size,
            lat: -PI / 2.0 + (y as f64 + north) * size,
            height,
        })
    }

    impl TileTree for GeoQuad {
        fn roots(&self) -> Vec<TileId> {
            let (l, x, y) = GEO_ROOT;
            vec![TileId::from_terrain(l, x, y)]
        }
        fn children(&self, id: TileId) -> Vec<TileId> {
            let (level, x, y) = id.terrain_coord();
            if level > GEO_ROOT.0 {
                return Vec::new();
            }
            [(0, 0), (1, 0), (0, 1), (1, 1)]
                .into_iter()
                .map(|(dx, dy)| TileId::from_terrain(level + 1, 2 * x + dx, 2 * y + dy))
                .collect()
        }
        fn parent(&self, id: TileId) -> Option<TileId> {
            let (level, x, y) = id.terrain_coord();
            (level > GEO_ROOT.0).then(|| TileId::from_terrain(level - 1, x / 2, y / 2))
        }
        fn properties(&self, id: TileId) -> tuile_core::source::TileProperties {
            use tuile_core::math::{BoundingVolume, Sphere};
            let (level, x, y) = id.terrain_coord();
            let h = geo_height(level);
            let center = geo_at(level, x, y, 0.5, 0.5, h);
            let radius = center.distance(geo_at(level, x, y, 0.0, 0.0, h)) + 10.0;
            tuile_core::source::TileProperties {
                bounding_volume: BoundingVolume::Sphere(Sphere { center, radius }),
                geometric_error: if level > GEO_ROOT.0 {
                    0.0
                } else {
                    radius / 8.0
                },
                refine: tuile_core::tileset::Refine::Replace,
                has_content: true,
            }
        }
    }

    struct GeoLoader;

    #[async_trait::async_trait]
    impl TileLoader for GeoLoader {
        async fn load(
            &self,
            id: TileId,
        ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
            let (level, x, y) = id.terrain_coord();
            let h = geo_height(level);
            let origin = geo_at(level, x, y, 0.5, 0.5, h);
            let n = 4u32;
            let (mut positions, mut uvs, mut indices) = (Vec::new(), Vec::new(), Vec::new());
            for j in 0..=n {
                for i in 0..=n {
                    let (u, north) = (f64::from(i) / f64::from(n), f64::from(j) / f64::from(n));
                    positions.push(
                        (geo_at(level, x, y, u, north, h) - origin)
                            .as_vec3()
                            .to_array(),
                    );
                    uvs.push([u as f32, 1.0 - north as f32]);
                }
            }
            for j in 0..n {
                for i in 0..n {
                    let k = j * (n + 1) + i;
                    indices.extend_from_slice(&[k, k + 1, k + n + 1, k + n + 1, k + 1, k + n + 2]);
                }
            }
            let mut content = draped_content();
            content.local_origin_ecef = origin;
            content.meshes[0].positions = positions;
            content.meshes[0].uvs = Some(uvs);
            content.meshes[0].indices = indices;
            content.imagery[0].coord = tuile_core::raster::ImageryCoord { level, x, y };
            Ok(tuile_core::source::Loaded::Content(content))
        }
    }

    fn geo_view(u: f64, north: f64, above: f64) -> ViewStateParams {
        let (l, x, y) = GEO_ROOT;
        let ground = geo_at(l, x, y, u, north, 0.0);
        let up = ground.normalize();
        ViewStateParams {
            position: geo_at(l, x, y, u, north, geo_height(l + 1) + above),
            direction: -up,
            up: up.cross(DVec3::Z).cross(up).normalize(),
            viewport_px: glam::DVec2::new(960.0, 720.0),
            fovy_rad: 45f64.to_radians(),
            fov: None,
            scale: 1.0,
            casting: None,
            widened: 0.0,
            projection: tuile_core::traversal::Projection::Rectilinear,
        }
    }

    /// A session that keeps the ground answers the height the frame draws —
    /// the parent's from high up, a child's from low — even finishing by
    /// identity, which lets every mesh go; one not asked to keep it answers
    /// nothing.
    #[test]
    fn the_ground_of_a_frame_is_the_ground_it_draws_even_by_identity() {
        let session = || {
            Session::new(
                Box::new(GeoQuad),
                Arc::new(GeoLoader),
                SessionConfig {
                    finish: Finish::Identity,
                    ..SessionConfig::default()
                },
            )
            .expect("session")
        };
        let how = tuile_film::ground::Prepare::default();
        let (l, x, y) = GEO_ROOT;
        let place = |u: f64, north: f64| {
            let g = tuile_core::geo::ecef_to_geodetic(geo_at(l, x, y, u, north, 0.0));
            (g.lon, g.lat)
        };

        let mut unkept = session();
        unkept
            .frame(vec![geo_view(0.3, 0.3, 200_000.0)])
            .expect("frame");
        assert!(unkept.ground(how).is_none());

        let mut kept = session();
        kept.keep_ground();
        let high = kept
            .frame(vec![geo_view(0.3, 0.3, 200_000.0)])
            .expect("frame");
        assert_eq!(high.tiles.len(), 1, "the parent alone from high up");
        assert!(
            high.tiles[0].content.meshes.is_empty(),
            "finished by identity"
        );
        let ground = kept.ground(how).expect("kept");
        let (lon, lat) = place(0.3, 0.3);
        let h = ground.height_at(lon, lat).expect("on the parent");
        assert!((h - geo_height(l)).abs() < 0.05, "{h}");

        let low = kept.frame(vec![geo_view(0.3, 0.3, 300.0)]).expect("frame");
        assert!(low.tiles.len() > 1, "children from low down");
        let ground = kept.ground(how).expect("kept");
        let h = ground.height_at(lon, lat).expect("on a child");
        assert!((h - geo_height(l + 1)).abs() < 0.05, "{h}");
    }

    /// **No black ground when a shed tile comes back.** A session that names
    /// its tiles holds none of their meshes, only the ground kept of each,
    /// handed over by its loader. Flown over the same views, it draws the
    /// same ground and names the same tiles, with the same counts, whether
    /// everything is kept between frames, or let go and delivered again —
    /// or whether nothing is handed over at all and every ground is read
    /// again from the store.
    #[test]
    fn a_shed_tile_let_go_and_delivered_again_draws_the_same_ground() {
        let views = [
            geo_view(0.3, 0.3, 200_000.0),
            geo_view(0.3, 0.3, 300.0),
            geo_view(0.7, 0.6, 200_000.0),
            geo_view(0.7, 0.6, 300.0),
            geo_view(0.3, 0.3, 200_000.0),
            geo_view(0.3, 0.3, 300.0),
        ];
        let how = tuile_film::ground::Prepare {
            skirts: true,
            ..tuile_film::ground::Prepare::default()
        };
        let (l, x, y) = GEO_ROOT;
        type Flown = Vec<(Vec<(u64, u64, Option<Shape>)>, Vec<Option<u64>>)>;
        let fly = |release_beyond: Option<u64>, hand_nothing: bool| -> (Flown, usize) {
            let mut session = Session::new(
                Box::new(GeoQuad),
                Arc::new(GeoLoader),
                SessionConfig {
                    finish: Finish::Identity,
                    release_beyond,
                    ..SessionConfig::default()
                },
            )
            .expect("session");
            session.keep_ground();
            let Source::Live(live) = &session.0 else {
                unreachable!("live");
            };
            let shedding = Arc::clone(
                live.engine
                    .shedding
                    .as_ref()
                    .expect("a session by identity sheds"),
            );
            shedding
                .hand_nothing
                .store(hand_nothing, std::sync::atomic::Ordering::SeqCst);
            let flown = views
                .iter()
                .map(|view| {
                    let frame = session.frame(vec![*view]).expect("frame");
                    let tiles = frame
                        .tiles
                        .iter()
                        .map(|t| {
                            assert!(t.content.meshes.is_empty(), "named, not drawn");
                            (t.tile.0, t.drape(), t.shape)
                        })
                        .collect();
                    let ground = session.ground(how).expect("kept");
                    let heights = (0..8)
                        .flat_map(|i| (0..8).map(move |j| (i, j)))
                        .map(|(i, j)| {
                            let (u, north) =
                                (0.05 + 0.12 * f64::from(i), 0.05 + 0.12 * f64::from(j));
                            let g =
                                tuile_core::geo::ecef_to_geodetic(geo_at(l, x, y, u, north, 0.0));
                            ground.height_at(g.lon, g.lat).map(f64::to_bits)
                        })
                        .collect();
                    (tiles, heights)
                })
                .collect();
            let rereads = shedding.rereads.load(std::sync::atomic::Ordering::SeqCst);
            (flown, rereads)
        };
        let (kept, _) = fly(None, false);
        assert!(
            kept.iter().all(|(_, h)| h.iter().all(Option::is_some)),
            "the ground answers everywhere"
        );
        assert!(kept
            .iter()
            .all(|(t, _)| t.iter().all(|(_, _, s)| s.is_some())));
        let (let_go, _) = fly(Some(0), false);
        assert_eq!(let_go, kept, "let go and delivered again");
        let (read_again, rereads) = fly(Some(0), true);
        assert!(rereads > 0, "every ground read again from the store");
        assert_eq!(read_again, kept, "read again from the store");
    }

    /// A flat square of ground as a quadtree five levels deep: 341 tiles, each
    /// with its own mesh and its own picture, so that two tiles can never be
    /// mistaken for one another in a digest.
    struct Quad;

    const QUAD_LEVELS: u32 = 5;
    const QUAD_SIDE_M: f64 = 1600.0;

    fn quad_base(level: u32) -> u64 {
        (4u64.pow(level) - 1) / 3
    }

    fn quad_id(level: u32, x: u64, y: u64) -> TileId {
        TileId(quad_base(level) + y * (1 << level) + x)
    }

    fn quad_coord(id: TileId) -> (u32, u64, u64) {
        let level = (0..QUAD_LEVELS)
            .rev()
            .find(|l| id.0 >= quad_base(*l))
            .expect("a tile of the quad");
        let within = id.0 - quad_base(level);
        (level, within % (1 << level), within / (1 << level))
    }

    impl TileTree for Quad {
        fn roots(&self) -> Vec<TileId> {
            vec![quad_id(0, 0, 0)]
        }
        /// The quad never changes shape, and says so: the flight's golden
        /// then holds with the session keeping its nearest-content distance
        /// from pass to pass, as it does over a real terrain globe.
        fn revision(&self) -> Option<u64> {
            Some(0)
        }
        fn children(&self, id: TileId) -> Vec<TileId> {
            let (level, x, y) = quad_coord(id);
            if level + 1 >= QUAD_LEVELS {
                return Vec::new();
            }
            [(0, 0), (1, 0), (0, 1), (1, 1)]
                .into_iter()
                .map(|(dx, dy)| quad_id(level + 1, 2 * x + dx, 2 * y + dy))
                .collect()
        }
        fn parent(&self, id: TileId) -> Option<TileId> {
            let (level, x, y) = quad_coord(id);
            (level > 0).then(|| quad_id(level - 1, x / 2, y / 2))
        }
        fn properties(&self, id: TileId) -> tuile_core::source::TileProperties {
            use tuile_core::math::{BoundingVolume, Sphere};
            let (level, x, y) = quad_coord(id);
            let side = QUAD_SIDE_M / f64::from(1u32 << level);
            tuile_core::source::TileProperties {
                bounding_volume: BoundingVolume::Sphere(Sphere {
                    center: DVec3::new((x as f64 + 0.5) * side, (y as f64 + 0.5) * side, 0.0),
                    radius: side * std::f64::consts::FRAC_1_SQRT_2,
                }),
                geometric_error: if level + 1 >= QUAD_LEVELS {
                    0.0
                } else {
                    side / 4.0
                },
                refine: tuile_core::tileset::Refine::Replace,
                has_content: true,
            }
        }
    }

    /// Serves the quad, counting loads; each tile's mesh and picture are its
    /// own.
    struct QuadLoader(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl TileLoader for QuadLoader {
        async fn load(
            &self,
            id: TileId,
        ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (level, x, y) = quad_coord(id);
            let mut content = draped_content();
            content.meshes[0].positions[1] = [id.0 as f32, 1.0, 0.0];
            let layer = &mut content.imagery[0];
            layer.coord = tuile_core::raster::ImageryCoord { level, x, y };
            layer.texture = Arc::new(DecodedTexture::from_rgba8(
                2,
                2,
                [
                    (id.0 % 251) as u8,
                    (id.0 / 251) as u8,
                    level as u8 * 40,
                    255,
                ]
                .repeat(4),
            ));
            Ok(tuile_core::source::Loaded::Content(content))
        }
    }

    fn quad_view(x: f64, y: f64, height: f64) -> ViewStateParams {
        ViewStateParams {
            position: DVec3::new(x, y, height),
            direction: DVec3::new(0.0, 0.0, -1.0),
            up: DVec3::new(0.0, 1.0, 0.0),
            viewport_px: glam::DVec2::new(960.0, 720.0),
            fovy_rad: 45f64.to_radians(),
            fov: None,
            scale: 1.0,
            casting: None,
            widened: 0.0,
            projection: tuile_core::traversal::Projection::Rectilinear,
        }
    }

    /// Bytes folded into one number, the same on every machine and toolchain.
    fn fnv(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }

    /// A tile handed over: its id, its drape, and digests of its mesh and
    /// of its encoded picture.
    type Handed = (u64, u64, u64, u64);

    /// What a flight over the quad hands a consumer, frame by frame: which
    /// tiles, under which drape, with which mesh and which encoded picture —
    /// and how many tiles were fetched to get there.
    fn quad_flight() -> (Vec<Vec<Handed>>, usize) {
        let (frames, loads) = quad_flight_finished(Finish::Pictures);
        let frames = frames
            .into_iter()
            .map(|(frame, tiles)| {
                tiles
                    .into_iter()
                    .enumerate()
                    .map(|(index, (id, drape))| {
                        let tile = frame
                            .tiles
                            .iter()
                            .position(|t| t.tile.0 == id)
                            .expect("the tile is in its frame");
                        let _ = index;
                        let mesh = &frame.tiles[tile].content.meshes[0];
                        let positions: Vec<u8> = mesh
                            .positions
                            .iter()
                            .flatten()
                            .flat_map(|v| v.to_le_bytes())
                            .collect();
                        let png = frame
                            .texture_png(tile, 0)
                            .expect("encoding")
                            .expect("a draped tile has its picture");
                        (id, drape, fnv(&positions), fnv(&png.png))
                    })
                    .collect()
            })
            .collect();
        (frames, loads)
    }

    /// The flight, finished one way or the other: each frame, and the tiles
    /// it names with their drapes, in order.
    #[allow(clippy::type_complexity)]
    fn quad_flight_finished(finish: Finish) -> (Vec<(Frame, Vec<(u64, u64)>)>, usize) {
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut session = Session::new(
            Box::new(Quad),
            Arc::new(QuadLoader(Arc::clone(&loads))),
            SessionConfig {
                finish,
                ..SessionConfig::default()
            },
        )
        .expect("session");
        let poses = [
            (800.0, 800.0, 6000.0),
            (800.0, 800.0, 1500.0),
            (500.0, 700.0, 600.0),
            (1100.0, 300.0, 250.0),
            (1100.0, 300.0, 2500.0),
            (300.0, 1200.0, 400.0),
        ];
        let frames = poses
            .into_iter()
            .map(|(x, y, height)| {
                let frame = session
                    .frame(vec![quad_view(x, y, height)])
                    .expect("a frame");
                let mut tiles: Vec<(u64, u64)> =
                    frame.tiles.iter().map(|t| (t.tile.0, t.drape())).collect();
                tiles.sort_unstable();
                (frame, tiles)
            })
            .collect();
        (frames, loads.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The quad's flight with `config`: each frame's tiles and drapes, the
    /// loads, and how many tiles the session held after the last frame.
    #[allow(clippy::type_complexity)]
    fn quad_flight_with(config: SessionConfig) -> (Vec<Vec<(u64, u64)>>, usize, usize) {
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut session = Session::new(
            Box::new(Quad),
            Arc::new(QuadLoader(Arc::clone(&loads))),
            config,
        )
        .expect("session");
        let poses = [
            (800.0, 800.0, 6000.0),
            (800.0, 800.0, 1500.0),
            (500.0, 700.0, 600.0),
            (1100.0, 300.0, 250.0),
            (1100.0, 300.0, 2500.0),
            (300.0, 1200.0, 400.0),
            (1300.0, 1300.0, 300.0),
        ];
        let frames = poses
            .into_iter()
            .map(|(x, y, height)| {
                let frame = session
                    .frame(vec![quad_view(x, y, height)])
                    .expect("a frame");
                let mut tiles: Vec<(u64, u64)> =
                    frame.tiles.iter().map(|t| (t.tile.0, t.drape())).collect();
                tiles.sort_unstable();
                tiles
            })
            .collect();
        let held = match &session.0 {
            Source::Live(live) => live.engine.held.meshes.len(),
            Source::Packed(_) => unreachable!("a live session"),
        };
        (
            frames,
            loads.load(std::sync::atomic::Ordering::Relaxed),
            held,
        )
    }

    /// Letting go between frames bounds what a long flight holds, and keeps
    /// a bake a function of its flight: two bakes that let go give the same
    /// frames, tile for tile and drape for drape, each one whole. What was
    /// let go is fetched again when a frame needs it.
    ///
    /// Not the frames of a bake that keeps everything, in general: a frame
    /// converges over passes, refinement has a dead band against the pass
    /// before (`Config::refine_hysteresis`), and a zoom-out that has to
    /// fetch its coarse ground again settles on the other side of it.
    #[test]
    fn letting_go_between_frames_bounds_what_is_held_and_is_the_same_twice() {
        for finish in [Finish::Pictures, Finish::Identity] {
            // The quad is five levels deep: the default floor of pinned
            // levels would keep all of it.
            let config = |release| SessionConfig {
                budget: {
                    let mut budget = BudgetConfig::batch();
                    budget.pinned_level = None;
                    budget
                },
                finish,
                release_beyond: release,
                ..SessionConfig::default()
            };
            let (kept, kept_loads, kept_held) = quad_flight_with(config(None));
            let (trimmed, trimmed_loads, trimmed_held) = quad_flight_with(config(Some(1)));
            let (again, _, _) = quad_flight_with(config(Some(1)));
            let differ = trimmed.iter().zip(&kept).filter(|(t, k)| t != k).count();
            println!(
                "{finish:?}: everything kept, {kept_loads} loads and {kept_held} held; \
                 let go, {trimmed_loads} loads and {trimmed_held} held; \
                 {differ} frame(s) of {} drawn otherwise",
                kept.len()
            );
            assert_eq!(trimmed, again, "{finish:?}: the same frames twice");
            assert!(
                trimmed_held < kept_held / 2,
                "{finish:?}: {trimmed_held} held against {kept_held}"
            );
            assert!(
                trimmed_loads > kept_loads,
                "{finish:?}: what was let go came back"
            );
        }
    }

    /// The behaviour every change to how a frame is resolved must leave alone:
    /// the same flight gives the same tiles, drapes, meshes and pictures, and
    /// fetches no more than it did. Printed in full when it moves, so the
    /// difference can be read rather than guessed.
    #[test]
    fn a_flight_over_the_quad_resolves_as_it_always_has() {
        let (loads, summary) = quad_summary(quad_flight());
        println!("QUAD-FLIGHT loads={loads} frames={summary:?}");
        assert_eq!(
            (loads, summary.as_slice()),
            QUAD_FLIGHT,
            "the flight no longer resolves as it did"
        );
    }

    /// Loads as tasks on a multi-thread runtime land in whatever order the
    /// workers finish them. Ten flights, ten times the golden: what a frame
    /// selects does not depend on that order.
    ///
    /// What this does not cover: a loader that reshapes the tree (the quad's
    /// does not), whose deferred edits are tested in `tuile-core` and
    /// `tuile-terrain`; and arrival orders a real network produces that ten
    /// runs of an instant loader happen not to.
    #[test]
    fn ten_flights_with_loads_as_tasks_resolve_alike() {
        for run in 0..10 {
            let (loads, summary) = quad_summary(quad_flight());
            assert_eq!(
                (loads, summary.as_slice()),
                QUAD_FLIGHT,
                "run {run}: the flight resolved otherwise"
            );
        }
    }

    /// A flight's frames, each as its tile count and one digest.
    fn quad_summary((frames, loads): (Vec<Vec<Handed>>, usize)) -> (usize, Vec<(usize, u64)>) {
        let summary: Vec<(usize, u64)> = frames
            .iter()
            .map(|tiles| {
                let bytes: Vec<u8> = tiles
                    .iter()
                    .flat_map(|(id, drape, mesh, png)| {
                        [id, drape, mesh, png]
                            .into_iter()
                            .flat_map(|v| v.to_le_bytes())
                    })
                    .collect();
                (tiles.len(), fnv(&bytes))
            })
            .collect();
        (loads, summary)
    }

    /// A pack that refers to the tile store holds no mesh and no picture: a
    /// tile's identity and its drape's are all a bake by reference needs. The
    /// same flight then names exactly the same tiles under the same drapes,
    /// fetches the same, and composes and encodes nothing.
    #[test]
    fn a_flight_finished_by_identity_names_the_same_tiles_and_makes_no_picture() {
        let (pictures, loads_with) = quad_flight_finished(Finish::Pictures);
        let (identity, loads_without) = quad_flight_finished(Finish::Identity);
        assert_eq!(loads_without, loads_with, "the same tiles are fetched");
        let named = |flight: &[(Frame, Vec<(u64, u64)>)]| -> Vec<Vec<(u64, u64)>> {
            flight.iter().map(|(_, tiles)| tiles.clone()).collect()
        };
        assert_eq!(
            named(&identity),
            named(&pictures),
            "the same tiles, the same drapes"
        );
        assert!(named(&identity)
            .iter()
            .flatten()
            .all(|(_, drape)| *drape != 0));
        for (frame, _) in &identity {
            for (index, tile) in frame.tiles.iter().enumerate() {
                assert!(
                    tile.memoized.is_none(),
                    "tile {}: a picture was encoded",
                    tile.tile.0
                );
                assert!(tile.content.textures.is_empty() && tile.content.imagery.is_empty());
                assert!(
                    tile.content.meshes.is_empty(),
                    "tile {}: a mesh was kept",
                    tile.tile.0
                );
                assert!(frame.texture_png(index, 0).expect("asked").is_none());
            }
        }
        // And with pictures, every tile still has its own.
        for (frame, _) in &pictures {
            assert!(frame
                .tiles
                .iter()
                .all(|t| t.memoized.is_some() && !t.content.meshes.is_empty()));
        }
    }

    /// A bake over the quad moves its timers: one frame and one pose per
    /// frame baked, and a finish for every tile the pack holds at least.
    ///
    /// The metrics are the process's, and other tests bake, finish and pose
    /// alongside this one: the counts are compared as deltas, and as at least
    /// what this bake did. What this does not cover: that a sample's duration
    /// is right — only that each one is taken.
    #[test]
    fn a_bake_times_its_frames_poses_and_finishes() {
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut session = Session::new(
            Box::new(Quad),
            Arc::new(QuadLoader(loads)),
            SessionConfig::default(),
        )
        .expect("session");
        let poses: Vec<tuile_tape::Frame> = [
            (800.0, 800.0, 6000.0),
            (800.0, 800.0, 1500.0),
            (500.0, 700.0, 600.0),
            (1100.0, 300.0, 250.0),
        ]
        .into_iter()
        .map(|(x, y, height)| tuile_tape::Frame {
            position: [x, y, height],
            direction: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            fovy: 45f64.to_radians(),
        })
        .collect();
        let m = tuile_core::metrics::metrics();
        let counts = || {
            (
                m.bake_frame_seconds.count(),
                m.pose_seconds.count(),
                m.finish_seconds.count(),
            )
        };
        let before = counts();
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("quad.tuilepack");
        crate::bake::bake_frames(
            &mut session,
            &crate::bake::BakeFrames {
                first: 1,
                last: poses.len() as u32,
                viewport: (960.0, 720.0),
                out: &out,
                scene: crate::bake::SceneName::Given("quad".into()),
                culling: "full",
                content: &crate::bake::PackContent::embedded(),
                packed: &crate::bake::PackedMirror::new(),
            },
            &mut crate::bake::Poses(&poses),
        )
        .expect("a bake");
        let after = counts();
        let bytes = std::fs::read(&out).expect("the pack");
        let tiles = tuile_pack::Pack::open(&bytes).expect("open").tile_count() as u64;
        let frames = poses.len() as u64;
        assert!(tiles > 0, "the bake packed tiles");
        assert!(
            after.0 - before.0 >= frames,
            "bake frames: {before:?} -> {after:?}"
        );
        assert!(
            after.1 - before.1 >= frames,
            "poses: {before:?} -> {after:?}"
        );
        assert!(
            after.2 - before.2 >= tiles,
            "finishes for {tiles} tiles: {before:?} -> {after:?}"
        );
    }

    /// Building a ground and reading heights off it are timed and counted:
    /// one sample per ground built; the queries by samples, each standing
    /// for `SAMPLED` of them.
    #[test]
    fn a_ground_and_its_heights_are_timed_and_counted() {
        let mut session = Session::new(
            Box::new(GeoQuad),
            Arc::new(GeoLoader),
            SessionConfig {
                finish: Finish::Identity,
                ..SessionConfig::default()
            },
        )
        .expect("session");
        session.keep_ground();
        session
            .frame(vec![geo_view(0.3, 0.3, 300.0)])
            .expect("frame");
        let (l, x, y) = GEO_ROOT;
        let g = tuile_core::geo::ecef_to_geodetic(geo_at(l, x, y, 0.3, 0.3, 0.0));
        let m = tuile_core::metrics::metrics();
        let counts = || {
            (
                m.ground_seconds.count(),
                m.height_queries.get(),
                m.height_query_seconds.count(),
            )
        };
        let before = counts();
        let how = tuile_film::ground::Prepare::default();
        let sampled = tuile_film::ground::SAMPLED;
        // Two grounds, as two frames of a film ask for them.
        for _ in 0..2 {
            let ground = session.ground(how).expect("kept");
            for _ in 0..2 * sampled {
                assert!(ground.height_at(g.lon, g.lat).is_some());
            }
        }
        // Four times `SAMPLED` queries on this thread: four samples at
        // least, whatever it had asked before.
        let after = counts();
        assert!(after.0 - before.0 >= 2, "grounds: {before:?} -> {after:?}");
        assert!(
            after.1 - before.1 >= 4 * sampled,
            "queries: {before:?} -> {after:?}"
        );
        assert!(
            after.2 - before.2 >= 4 * sampled,
            "query samples: {before:?} -> {after:?}"
        );
    }

    /// What a tile refers to in the tile store — its terrain tile, its imagery
    /// tiles and how they are placed, the side its mosaic would have — is the
    /// same whether or not the picture is made: that is what a pack by
    /// reference stores.
    #[test]
    fn what_a_tile_refers_to_does_not_depend_on_its_picture_being_made() {
        let tile = TileId(7);
        let (level, x, y) = tile.terrain_coord();
        let noted = tuile_planetary::Provenance::default();
        noted.fetched_terrain(
            tuile_terrain::TileCoord::new(level, x, y),
            draped_content().local_origin_ecef.to_array(),
            tuile_planetary::digest(b"terrain bytes"),
        );
        noted.fetched_imagery(draped_content().imagery[0].coord, b"imagery bytes");
        let memo = TextureMemo::default();
        let finished = |finish| {
            finish_tile_as(
                &memo,
                "t",
                tile,
                draped_content(),
                256,
                Some(&noted),
                finish,
            )
        };
        let (with, without) = (finished(Finish::Pictures), finished(Finish::Identity));
        assert!(with.refs.is_some(), "a reference");
        assert_eq!(without.refs, with.refs);
        assert_eq!(without.drape(), with.drape());
        assert_eq!(without.origin_ecef, with.origin_ecef);
        assert!(with.memoized.is_some() && without.memoized.is_none());
    }

    /// A residency budget is an interactive notion: it keeps a viewer inside
    /// its device by letting go of tiles it can fetch again. A batch frame is
    /// exact or it is nothing — it is ready when every tile it draws is
    /// there — so evicting on a budget while it loads only takes away tiles
    /// it is waiting on, and the frame never ends (measured: frame 19 of a
    /// 4K bake spent its fifteen minutes this way). The session's budget is
    /// the batch one: unbounded, nothing needed ever cancelled.
    #[test]
    fn the_batch_path_has_no_residency_budget() {
        use tuile_core::budget::Bytes;
        let budget = exact_budget(SessionConfig::default().budget);
        for (class, target) in budget.target.iter() {
            assert_eq!(target, Bytes::MAX, "{class:?}");
        }
        for (class, hard) in budget.hard_limit.iter() {
            assert_eq!(hard, Bytes::MAX, "{class:?}");
        }
    }

    /// What [`quad_flight`] gave before anything was optimised.
    const QUAD_FLIGHT: (usize, &[(usize, u64)]) = (
        341,
        &[
            (16, 16587390133593125620),
            (256, 16996631967489129171),
            (80, 15948968281700671764),
            (24, 15794992583552988641),
            (256, 16996631967489129171),
            (42, 3053308558410328886),
        ],
    );

    /// Eviction must never strand a frame that already promised a texture:
    /// the frame holds its own reference to the bytes.
    #[test]
    fn eviction_cannot_strand_a_live_frame() {
        // A budget of one byte evicts on every insert.
        let memo = Arc::new(TextureMemo::new(1));
        let tile = finish_tile(&memo, "test", TileId(7), draped_content(), 256);
        let frame = Frame::with_memo("ion-1-2", vec![Arc::new(tile)], Arc::clone(&memo));
        let png = frame.texture_png(0, 0).expect("encoding").expect("present");
        // Push another texture through; the first is evicted from the memo.
        let other = finish_tile(&memo, "test", TileId(9), draped_content(), 256);
        let other_frame = Frame::with_memo("ion-1-2", vec![Arc::new(other)], Arc::clone(&memo));
        let _ = other_frame.texture_png(0, 0).expect("encoding");
        // The first frame still answers, from its own map.
        let again = frame.texture_png(0, 0).expect("encoding").expect("present");
        assert!(Arc::ptr_eq(&png, &again));
    }

    /// Answers after `.0`: a load as slow as a cold store's.
    struct SlowLoader(Duration);

    #[async_trait::async_trait]
    impl TileLoader for SlowLoader {
        async fn load(
            &self,
            _id: TileId,
        ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
            tokio::time::sleep(self.0).await;
            Ok(tuile_core::source::Loaded::Content(draped_content()))
        }
    }

    /// A frame waiting on loads that take half a minute is given up as soon
    /// as the host raises the flag, not when they come; every frame after it
    /// is refused at once, and the session goes as fast. On 11 Nov. 2026 a
    /// cancelled film's bakes ran on for 35 minutes, 10 GiB each, because
    /// nothing in them could hear it.
    #[test]
    fn a_frame_waiting_on_its_loads_stops_as_soon_as_the_bake_is_cancelled() {
        let cancel = Cancel::new();
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(SlowLoader(Duration::from_secs(30))),
            SessionConfig {
                cancel: cancel.clone(),
                ..SessionConfig::default()
            },
        )
        .expect("session");
        let raiser = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                cancel.cancel();
            })
        };
        let began = std::time::Instant::now();
        let waited = session.frame(vec![a_view()]);
        let took = began.elapsed();
        raiser.join().expect("raised");
        assert!(
            matches!(waited, Err(FrameError::Cancelled)),
            "{:?}",
            waited.map(|f| f.tiles.len())
        );
        assert!(
            took < Duration::from_secs(5),
            "given up in {took:?}, not when the loads came"
        );
        let again = std::time::Instant::now();
        assert!(matches!(
            session.frame(vec![a_view()]),
            Err(FrameError::Cancelled)
        ));
        assert!(
            again.elapsed() < Duration::from_secs(1),
            "every frame after it refused at once"
        );
        let dropping = std::time::Instant::now();
        drop(session);
        assert!(
            dropping.elapsed() < Duration::from_secs(5),
            "and what it held let go at once: {:?}",
            dropping.elapsed()
        );
    }

    /// Holds its worker for `.0` without ever yielding: a load nothing can
    /// abort.
    struct NeverYields(Duration);

    #[async_trait::async_trait]
    impl TileLoader for NeverYields {
        async fn load(
            &self,
            _id: TileId,
        ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
            std::thread::sleep(self.0);
            Ok(tuile_core::source::Loaded::Content(draped_content()))
        }
    }

    /// Starts a blocking call that lasts `.0` — work a load started and
    /// nobody can stop — and fails, refused by its source.
    struct RefusedLeavingWork(Duration);

    #[async_trait::async_trait]
    impl TileLoader for RefusedLeavingWork {
        async fn load(
            &self,
            _id: TileId,
        ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
            let lasts = self.0;
            drop(tokio::task::spawn_blocking(move || {
                std::thread::sleep(lasts)
            }));
            Err(tuile_core::source::LoadError::Failed(
                "refused by its source".into(),
            ))
        }
    }

    /// A session dropped while a load holds its worker and never yields is
    /// let go within its teardown bound, not when the load ends.
    ///
    /// Not a wall-clock test in the conventions' sense: it tells a bound of
    /// half a second from a hold of thirty, and asserts below ten, a margin
    /// no loaded run closes. Its sibling below keeps the same margin.
    #[test]
    fn a_load_that_never_yields_holds_the_session_no_longer_than_its_teardown_bound() {
        let teardown = Duration::from_millis(500);
        let stuck = Duration::from_secs(30);
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(NeverYields(stuck)),
            SessionConfig {
                frame_timeout: Duration::from_millis(300),
                teardown_timeout: teardown,
                ..SessionConfig::default()
            },
        )
        .expect("session");
        let waited = session.frame(vec![a_view()]);
        assert!(
            matches!(waited, Err(FrameError::TimedOut(_))),
            "{:?}",
            waited.map(|f| f.tiles.len())
        );
        let dropping = std::time::Instant::now();
        drop(session);
        let took = dropping.elapsed();
        assert!(
            took < Duration::from_secs(10),
            "the session was let go in {took:?}: past its teardown bound of {teardown:?}, \
             the load that never yields ({stuck:?}) held it"
        );
    }

    /// A bake whose load is refused returns that refusal — not a timeout —
    /// and returns it while work the load started is still running: its
    /// session's teardown waits no longer than its bound.
    #[test]
    fn a_bake_whose_load_fails_returns_that_failure_while_work_it_started_runs_on() {
        use crate::bake::{
            bake_frames, BakeFrames, PackContent, PackedMirror, PoseSource, SceneName,
        };

        struct Still;
        impl PoseSource for Still {
            fn pose(&mut self, _: u32, _: &mut Session) -> Result<tuile_tape::Frame, String> {
                let v = a_view();
                Ok(tuile_tape::Frame {
                    position: v.position.to_array(),
                    direction: v.direction.to_array(),
                    up: v.up.to_array(),
                    fovy: v.fovy_rad,
                })
            }
        }

        let teardown = Duration::from_millis(500);
        let lasts = Duration::from_secs(30);
        let began = std::time::Instant::now();
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(RefusedLeavingWork(lasts)),
            SessionConfig {
                teardown_timeout: teardown,
                bake_max_size: 64,
                ..SessionConfig::default()
            },
        )
        .expect("session");
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("p.tuilepack");
        let (content, packed) = (PackContent::embedded(), PackedMirror::new());
        let baked = bake_frames(
            &mut session,
            &BakeFrames {
                first: 1,
                last: 2,
                viewport: (960.0, 720.0),
                out: &out,
                scene: SceneName::Given("s".into()),
                culling: "full",
                content: &content,
                packed: &packed,
            },
            &mut Still,
        );
        drop(session);
        let took = began.elapsed();
        let said = baked.expect_err("a refused load fails the bake");
        assert!(
            said.contains("refused by its source") && !said.contains("timed out"),
            "the bake returns the refusal: {said}"
        );
        assert!(
            took < Duration::from_secs(10),
            "the bake and its session ended in {took:?}: the work its load started \
             ({lasts:?}) held the teardown past its bound of {teardown:?}"
        );
        assert!(!out.exists(), "no pack");
    }

    /// A session whose server has ended on a refused load: the camera sent,
    /// the server waited for until its loop returned. The order a bake's
    /// first send can lose its race in, made certain.
    fn ended_on_a_refused_load() -> Session {
        let session = Session::new(
            Box::new(TwoTiles),
            Arc::new(RefusedLeavingWork(Duration::ZERO)),
            SessionConfig::default(),
        )
        .expect("session");
        let Source::Live(live) = &session.0 else {
            unreachable!("a session over a tree is live")
        };
        live.engine
            .stream
            .send(ClientMessage::ViewerState {
                views: vec![a_view().into()],
                generation: 0,
            })
            .expect("the server hears the camera");
        live.runtime
            .server_ended
            .recv_timeout(Duration::from_secs(60))
            .expect("the server ends on the refused load");
        session
    }

    /// The refusal, and not "the geometry server hung up".
    fn assert_the_refusal(said: Result<(), FrameError>) {
        match said {
            Err(FrameError::TilesFailed { first, .. }) => assert!(
                first.contains("refused by its source"),
                "the frame returns the refusal: {first}"
            ),
            other => panic!("the frame returns the refusal, not {other:?}"),
        }
    }

    /// A frame asked after its server ended on a refused load returns that
    /// refusal: the server hanging up is the refusal's consequence, read
    /// from what the server said before it went, and never its cause.
    #[test]
    fn a_frame_asked_after_its_server_ended_on_a_refused_load_returns_the_refusal() {
        let mut session = ended_on_a_refused_load();
        assert_the_refusal(session.frame(vec![a_view()]).map(|_| ()));
    }

    /// The frames ahead, announced after the server ended on a refused
    /// load, return that refusal too.
    #[test]
    fn frames_announced_after_the_server_ended_on_a_refused_load_return_the_refusal() {
        let mut session = ended_on_a_refused_load();
        assert_the_refusal(session.ahead(vec![a_view()]));
    }

    /// A bake asked to stop stops at the frame it is on: the frames after
    /// it are never asked for, and the bake says why it ended.
    #[test]
    fn a_bake_cancelled_between_frames_bakes_no_frame_after() {
        use crate::bake::{
            bake_frames, BakeFrames, PackContent, PackedMirror, PoseSource, SceneName,
        };

        struct Raising {
            cancel: Cancel,
            at: u32,
            asked: Vec<u32>,
        }
        impl PoseSource for Raising {
            fn pose(&mut self, number: u32, _: &mut Session) -> Result<tuile_tape::Frame, String> {
                self.asked.push(number);
                if number == self.at {
                    self.cancel.cancel();
                }
                let v = a_view();
                Ok(tuile_tape::Frame {
                    position: v.position.to_array(),
                    direction: v.direction.to_array(),
                    up: v.up.to_array(),
                    fovy: v.fovy_rad,
                })
            }
        }

        let cancel = Cancel::new();
        let mut session = Session::new(
            Box::new(TwoTiles),
            Arc::new(CountingLoader(Arc::default())),
            SessionConfig {
                cancel: cancel.clone(),
                bake_max_size: 64,
                ..SessionConfig::default()
            },
        )
        .expect("session");
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("p.tuilepack");
        let (content, packed) = (PackContent::embedded(), PackedMirror::new());
        let mut source = Raising {
            cancel,
            at: 3,
            asked: Vec::new(),
        };
        let baked = bake_frames(
            &mut session,
            &BakeFrames {
                first: 1,
                last: 10,
                viewport: (960.0, 720.0),
                out: &out,
                scene: SceneName::Given("s".into()),
                culling: "full",
                content: &content,
                packed: &packed,
            },
            &mut source,
        );
        let said = baked.expect_err("cancelled at frame 3");
        assert!(
            said.contains("frame 3") && said.contains("cancelled"),
            "{said}"
        );
        assert_eq!(
            source.asked,
            vec![1, 2, 3],
            "no frame after the one it was on"
        );
        assert!(!out.exists(), "no pack");
    }
}
