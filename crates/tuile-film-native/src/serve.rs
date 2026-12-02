// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The render as a service: a request a segment, answered once the segment is
//! in the store.
//!
//! The bake runs elsewhere and puts its tiles in the tile store, its pack by
//! reference in the run store. A request names the pack; the instance fetches
//! the extracts of the zones the pack's frames read — when the store is a
//! server's, see [`crate::extract`] — renders from them, puts the segment and
//! its receipt in the store, and answers. An instance kept warm keeps its GPU
//! set up for the next segment.
//!
//! What it keeps, it keeps in a generation of caches: one directory, the
//! sources opened over it. Where the disk is memory, as on a serverless
//! container, a cache that only grows ends the instance; so once the
//! directory is past its budget, or the generation past its age, the next
//! segment opens a new one, and the old goes with the last segment that
//! reads it.
//!
//! A host draws its own overlays on the service's films by giving it an
//! [`OverlayFactory`]: the factory's typed order travels in the segment's
//! order ([`SegmentOrder::overlay`]), read straight from the request into
//! the host's own type — fields it does not know refused — and the factory
//! turns it into the segment's [`Overlays`]. The stock service has
//! [`NoOverlays`], whose order says nothing.
//!
//! A segment and a final stage are `tracing` spans, their steps spans inside
//! them, for whatever subscriber the host installs (none: they cost
//! nothing):
//!
//! ```text
//! service_open  the stores opened, the tile store's blocks set up
//! segment       out, pack, first, last; frames, bytes once known; the
//!               instance it ran on (segments_before, uptime_ms); what the
//!               generation's sources read while it ran (pack_asked_bytes,
//!               pack_fetched_bytes, archive_asked_bytes,
//!               archive_fetched_bytes, live_bytes)
//!   overlays      the host's overlays made from the order
//!   generation    the generation of caches it renders in (reused, age_ms)
//!   pack_wait     the pack looked for until it is there
//!   plan          the film's packs read, the segment's sun placed
//!   fetch_tiles   the extracts fetched, or the pins read (pins, parts, bytes)
//!   card_wait     the segment's turn for the card
//!   render        every frame: its steps' milliseconds summed on the span
//!                 (advance_ms, read_ms, overlays_ms, draw_ms, readback_ms,
//!                 sink_ms…); the card's own time on its passes (gpu_ms, and
//!                 an event a kind of pass: pass, gpu_ms, count); the
//!                 encoder's time on its own thread and what it was
//!                 (encode_ms, encoder)
//!     store_ahead   a pack's store tiles asked for before its frames (tiles)
//!     encode        the encoder's own thread, when the sink has one
//!   upload        the segment and its receipt put in the store (bytes)
//! compress      run, render_id, chunks, delivery
//!   gather        the segments fetched and joined
//!   card_wait
//!   encode        the delivery encoded
//!   upload
//! ```
//!
//! A segment's spans are as many whatever its length: a frame's steps are
//! summed on `render`, never a span each. The CPU-bound steps (`render`,
//! `encode`) are entered once, on the thread that does the work, for the
//! whole of it: a host that tags a thread's CPU samples from its spans tags
//! a segment's CPU by its step.
//!
//! A request that asks for it (`Accept: application/x-ndjson`) is answered
//! in lines while it works ([`tuile_farm::progress`]): a line whenever the
//! work has moved on — a step begun, a frame drawn or taken by the encoder,
//! bytes fetched or put — and only then, a wait for the pack or the card
//! said as one; then the answer a plain request gets, or why there is none.
//! A piece of work that has stopped moving goes silent, and its asker can
//! tell it from one that takes its time. Any other request is answered as
//! it always was, once the work is done.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use tracing::field::Empty;
use tracing::Instrument;
use tuile_farm::progress::{asks_for_lines, said, Cadence, Line, NDJSON};
use tuile_farm::{ObjectRunStore, RunStore};
use tuile_film::Overlays;

use crate::engine::RenderSpec;
use crate::extract::{local_key, ExtractRef, Fetched};
use crate::observe::Timings;
use crate::progress::{Drawn, Progress, Step, Taken};
use crate::render::render;
use crate::setup::{film_sink_with_keys, placed_sun};
use crate::sink::Sink;
use crate::source::{Film, Sources};
use crate::Error;

/// A segment to render, and `O`, what the host's overlays are to be made
/// of ([`OverlayFactory::Order`]).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "O: DeserializeOwned"))]
pub struct SegmentOrder<O = NoOrder> {
    /// The pack's key in the run store; it may not be there yet.
    pub pack: String,
    /// First and last frame.
    pub frames: (u32, u32),
    /// The segment's key in the store `store` names; its receipt beside it,
    /// `.json`.
    pub out: String,
    /// Where the segment goes: the run store, or the mezzanine store — a
    /// segment only the final stage reads ([`Service::compress`]).
    #[serde(default)]
    pub store: tuile_farm::compress::Store,
    #[serde(default)]
    pub rendering: RenderSpec,
    /// The film's store tiles for these frames, prepared by the tile
    /// store's server as the bake ended, one per layer: fetched before the
    /// first frame and read in place of the store. None: the store is read.
    #[serde(default)]
    pub extracts: Vec<ExtractRef>,
    /// The film's store tiles for these frames, pinned as the bake ended:
    /// the key of a [`tuile_repository::Pins`] in the tile store, which
    /// names, for each zone the frames read, the archives that hold their
    /// tiles. Read in place of `extracts` when both are named: each archive
    /// is read from the store by its key, which never changes, so what one
    /// segment brought down — this instance's caches, the region's tier —
    /// serves every other segment that reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins: Option<String>,
    /// The sun's direction, earth-centred, for every segment of a film
    /// alike; else `rendering.sun`, placed at this segment's first frame.
    #[serde(default)]
    pub to_sun: Option<[f32; 3]>,
    /// How long to wait for the pack. Default: an hour.
    #[serde(default)]
    pub pack_within_seconds: Option<u64>,
    /// The asker's own, handed back with the outcome of a segment accepted
    /// in the background ([`Notify`]): which film, which chunk.
    #[serde(default)]
    pub context: serde_json::Value,
    /// Frames of the film (numbered as `frames` is) on which the encoder
    /// forces a key frame — an IDR, beside the GOP's own — so that the film
    /// can be cut there at the join without decoding
    /// ([`Service::compress_joined_by`], `tuile_farm::concat::join_pieces`).
    /// Those outside `frames` are another segment's. Empty: the GOP's
    /// alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_frames: Vec<u32>,
    /// The host's overlays for the segment, in the host's own type: handed
    /// to its [`OverlayFactory`]. None: the segment has none.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub overlay: Option<O>,
}

fn none<O>() -> Option<O> {
    None
}

/// What a segment's overlays are made for: the segment as its order says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentContext<'a> {
    pub pack: &'a str,
    pub frames: (u32, u32),
    pub out: &'a str,
    pub rendering: &'a RenderSpec,
    pub to_sun: Option<[f32; 3]>,
}

/// What makes a segment's overlays, from the host's order for them.
///
/// Called once a segment, before its pack is waited for: an order the host
/// cannot make overlays of fails the segment before anything is rendered.
/// The overlays it makes are then asked for frame by frame on the render's
/// own thread.
#[async_trait::async_trait]
pub trait OverlayFactory: Send + Sync + 'static {
    /// The host's order, read from the request as it stands — a field the
    /// type does not know is refused, as it is in the rest of the order.
    type Order: DeserializeOwned + serde::Serialize + std::fmt::Debug + Clone + Send + Sync;

    async fn overlays(
        &self,
        order: &Self::Order,
        segment: &SegmentContext<'_>,
    ) -> Result<Box<dyn Overlays + Send>, Error>;
}

/// The order of a service that draws no overlays: it says nothing, and
/// anything said in it is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoOrder {}

/// A service that draws no overlays: what `tuile-film-serve` is.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOverlays;

#[async_trait::async_trait]
impl OverlayFactory for NoOverlays {
    type Order = NoOrder;

    async fn overlays(
        &self,
        _: &NoOrder,
        _: &SegmentContext<'_>,
    ) -> Result<Box<dyn Overlays + Send>, Error> {
        Ok(Box::new(()))
    }
}

/// Told how a segment accepted in the background ended: the host's way of
/// hearing of it — a message to whoever waits for the segment.
#[async_trait::async_trait]
pub trait Notify<O = NoOrder>: Send + Sync {
    async fn segment_done(&self, order: &SegmentOrder<O>, outcome: Result<&SegmentDone, String>);
}

/// Where a render's time went, as it measured it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RenderTimes {
    /// Opening the adapter and the sink.
    pub setup_seconds: f64,
    /// The first frame, which enters every tile it draws…
    pub opening: Timings,
    /// …and every frame after it, together.
    pub frames: Timings,
    pub tiles_from_store: u64,
    pub tiles_from_pack: u64,
}

/// What a segment came to.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SegmentDone {
    pub out: String,
    pub frames: u64,
    pub bytes: u64,
    /// Seconds waiting for the pack, then rendering.
    pub waited_seconds: f64,
    pub render_seconds: f64,
    /// The extracts fetched before the first frame, if the store is a
    /// server's.
    #[serde(default)]
    pub extract: Option<Fetched>,
    #[serde(default)]
    pub render: RenderTimes,
}

/// How often the pack is looked for.
const LOOK_EVERY: Duration = Duration::from_secs(2);

/// A segment's `render` span, its fields recorded once the render is done
/// ([`record_steps`]).
fn render_span() -> tracing::Span {
    tracing::info_span!(
        "render",
        frames = Empty,
        setup_ms = Empty,
        advance_ms = Empty,
        read_ms = Empty,
        build_ms = Empty,
        stitch_ms = Empty,
        overlays_ms = Empty,
        draw_ms = Empty,
        readback_ms = Empty,
        leave_ms = Empty,
        observe_ms = Empty,
        sink_ms = Empty,
        tiles_from_store = Empty,
        tiles_from_pack = Empty,
        gpu_ms = Empty,
        encode_ms = Empty,
        encoder = Empty,
    )
}

/// A render's steps summed over its frames, in milliseconds, on its span;
/// the card's time on its passes; and `spent`, the encoder's seconds on its
/// own thread by what it was ([`crate::sink::Sink::spent`]).
fn record_steps(span: &tracing::Span, done: &crate::render::Done, spent: &[(String, f64)]) {
    let mut all = done.opening;
    all.add(&done.timings);
    let ms = |s: f64| s.round() as u64;
    span.record("frames", done.frames);
    span.record("setup_ms", ms(done.setup_seconds * 1000.0));
    span.record("advance_ms", ms(all.advance));
    span.record("overlays_ms", ms(all.overlays));
    span.record(
        "read_ms",
        ms(all.read_terrain + all.read_imagery + all.read_pack),
    );
    span.record(
        "build_ms",
        ms(all.mesh + all.decode + all.upload + all.enter),
    );
    span.record("stitch_ms", ms(all.stitch));
    span.record("draw_ms", ms(all.draw));
    span.record("readback_ms", ms(all.readback));
    span.record("leave_ms", ms(all.leave));
    span.record("observe_ms", ms(all.observe));
    span.record("sink_ms", ms(all.sink));
    span.record("tiles_from_store", done.tiles_from_store);
    span.record("tiles_from_pack", done.tiles_from_pack);
    if !done.gpu.is_empty() {
        let seconds: f64 = done.gpu.values().map(|p| p.seconds).sum();
        span.record("gpu_ms", ms(seconds * 1000.0));
    }
    if !spent.is_empty() {
        let seconds: f64 = spent.iter().map(|s| s.1).sum();
        span.record("encode_ms", ms(seconds * 1000.0));
        let encoder = spent
            .iter()
            .map(|s| s.0.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        span.record("encoder", encoder.as_str());
    }
}

/// A render's phases, the costliest first, in seconds.
fn phases(t: &Timings) -> String {
    let mut all = [
        ("advance", t.advance),
        ("read terrain", t.read_terrain),
        ("read imagery", t.read_imagery),
        ("read pack", t.read_pack),
        ("mesh", t.mesh),
        ("decode", t.decode),
        ("upload", t.upload),
        ("enter", t.enter),
        ("stitch", t.stitch),
        ("overlays", t.overlays),
        ("draw", t.draw),
        ("readback", t.readback),
        ("leave", t.leave),
        ("observe", t.observe),
        ("sink", t.sink),
    ];
    all.sort_by(|a, b| b.1.total_cmp(&a.1));
    all.iter()
        .map(|(name, s)| format!("{name} {s:.1}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whole milliseconds of `d`.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Bytes a generation's sources have read so far: of the packs and of the
/// tile store's archives, as the render asked for them and as their caches
/// fetched them from the bucket; of the store's catalog, manifests and
/// tables, as the bucket answered.
///
/// The counts are the generation's, shared by every segment that renders
/// in it: what a segment's span says is what the generation read while the
/// segment ran, its own reads and those of any segment beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ReadBytes {
    pack_asked: u64,
    pack_fetched: u64,
    archive_asked: u64,
    archive_fetched: u64,
    live: u64,
}

impl ReadBytes {
    fn of(sources: &Sources) -> Self {
        let (pack_asked, pack_fetched) = sources.packs.reads();
        let (archive_asked, archive_fetched) = sources.archives.reads();
        Self {
            pack_asked: pack_asked.bytes,
            pack_fetched: pack_fetched.bytes,
            archive_asked: archive_asked.bytes,
            archive_fetched: archive_fetched.bytes,
            live: sources.live.so_far().bytes,
        }
    }

    /// What was read between `before` and these.
    fn since(self, before: &Self) -> Self {
        Self {
            pack_asked: self.pack_asked.saturating_sub(before.pack_asked),
            pack_fetched: self.pack_fetched.saturating_sub(before.pack_fetched),
            archive_asked: self.archive_asked.saturating_sub(before.archive_asked),
            archive_fetched: self.archive_fetched.saturating_sub(before.archive_fetched),
            live: self.live.saturating_sub(before.live),
        }
    }

    /// On a segment's span.
    fn record(&self, span: &tracing::Span) {
        span.record("pack_asked_bytes", self.pack_asked);
        span.record("pack_fetched_bytes", self.pack_fetched);
        span.record("archive_asked_bytes", self.archive_asked);
        span.record("archive_fetched_bytes", self.archive_fetched);
        span.record("live_bytes", self.live);
    }
}

/// What a render service holds for as long as it lives, and `F`, what
/// makes the host's overlays.
pub struct Service<F: OverlayFactory = NoOverlays> {
    pub runs: Arc<ObjectRunStore>,
    /// Where a render's mezzanine is kept (`TUILE_MEZZANINE_STORE`); the run
    /// store when there is none.
    pub mezzanine: Option<Arc<ObjectRunStore>>,
    /// The tile store's server, when it is one: zones are fetched from it
    /// as extracts before a render — unless [`Self::extracts`] keeps them.
    pub remote: Option<Arc<dyn tuile_repository::Get>>,
    /// Where a render's extracts are kept when they are working files of
    /// its film rather than the tile store server's (`TUILE_EXTRACTS_STORE`,
    /// `gs://<bucket>` or a directory): fetched whole from there.
    pub extracts: Option<Arc<ObjectRunStore>>,
    /// The tile store, as the bucket or the routes give it.
    pub tiles: Arc<dyn tuile_repository::Objects>,
    /// Where generations of caches are opened.
    pub cache: PathBuf,
    pub limits: Limits,
    /// How often a request answered in lines is told of its progress.
    pub cadence: Cadence,
    kept: tokio::sync::Mutex<Option<Arc<Generation>>>,
    /// Renders at once on this instance.
    renders: tokio::sync::Semaphore,
    overlays: F,
    /// When the service began opening ([`service_from_env_with`]), or was
    /// made: a segment's span says how long after it arrived.
    started: Instant,
    /// Segments begun on this instance.
    begun: AtomicU64,
}

/// When a generation of caches is let go, and how many renders share the
/// card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub cache_bytes: u64,
    pub generation_age: Duration,
    pub renders_at_once: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cache_bytes: 6 << 30,
            // Sources believe the store as it was when they opened.
            generation_age: Duration::from_secs(3600),
            renders_at_once: 1,
        }
    }
}

/// Sources and the directory their caches live in, gone together.
struct Generation {
    sources: Sources,
    dir: tempfile::TempDir,
    opened: Instant,
}

impl Generation {
    fn spent(&self, limits: &Limits) -> bool {
        self.opened.elapsed() > limits.generation_age
            || bytes_under(self.dir.path()) > limits.cache_bytes
    }
}

/// Bytes the files under `dir` hold. Held, not said: a cache preallocates
/// its files sparse, and a disk in memory pays only for what is written.
fn bytes_under(dir: &Path) -> u64 {
    let Ok(read) = std::fs::read_dir(dir) else {
        return 0;
    };
    read.flatten()
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => bytes_under(&entry.path()),
            Ok(_) => entry.metadata().map(|m| held(&m)).unwrap_or(0),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(unix)]
fn held(file: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(file) * 512
}

#[cfg(not(unix))]
fn held(file: &std::fs::Metadata) -> u64 {
    file.len()
}

impl Service {
    /// A service that draws no overlays.
    pub fn new(
        runs: Arc<ObjectRunStore>,
        tiles: Arc<dyn tuile_repository::Objects>,
        cache: PathBuf,
        limits: Limits,
    ) -> Self {
        Self::with_overlays(runs, tiles, cache, limits, NoOverlays)
    }
}

impl<F: OverlayFactory> Service<F> {
    /// A service whose segments' overlays `overlays` makes.
    pub fn with_overlays(
        runs: Arc<ObjectRunStore>,
        tiles: Arc<dyn tuile_repository::Objects>,
        cache: PathBuf,
        limits: Limits,
        overlays: F,
    ) -> Self {
        Self {
            runs,
            mezzanine: None,
            remote: None,
            extracts: None,
            tiles,
            cache,
            limits,
            cadence: Cadence::default(),
            kept: tokio::sync::Mutex::new(None),
            renders: tokio::sync::Semaphore::new(limits.renders_at_once.max(1)),
            overlays,
            started: Instant::now(),
            begun: AtomicU64::new(0),
        }
    }

    /// The generation a segment begins in: the one kept, unless it is
    /// spent; and whether it was the one kept.
    async fn generation(&self) -> Result<(Arc<Generation>, bool), Error> {
        let mut kept = self.kept.lock().await;
        if let Some(generation) = kept.as_ref().filter(|g| !g.spent(&self.limits)) {
            return Ok((generation.clone(), true));
        }
        std::fs::create_dir_all(&self.cache)?;
        let dir = tempfile::tempdir_in(&self.cache)?;
        let sources = Sources::open(self.runs.clone(), self.tiles.clone(), dir.path()).await?;
        let generation = Arc::new(Generation {
            sources,
            dir,
            opened: Instant::now(),
        });
        *kept = Some(generation.clone());
        Ok((generation, false))
    }
}

impl<F: OverlayFactory> Service<F> {
    /// The extracts `order` names, fetched under `dir`, and every zone the
    /// frames of `film` read pointed at its layer's; `None` when it names
    /// none. `sources` is the segment's own view ([`Sources::view`]): the
    /// zones are given to it alone, never to a segment rendering beside it.
    async fn fetch_extracts(
        &self,
        sources: &Sources,
        film: &Film,
        order: &SegmentOrder<F::Order>,
        dir: &Path,
    ) -> Result<Option<Fetched>, Error> {
        if let Some(key) = &order.pins {
            return self.read_pinned(sources, key).await.map(Some);
        }
        if order.extracts.is_empty() {
            return Ok(None);
        }
        let fetched = match (&self.extracts, &self.remote) {
            (Some(store), _) => crate::extract::fetch_from(store, &order.extracts, dir).await?,
            (None, Some(get)) => crate::extract::fetch(get.clone(), &order.extracts, dir).await?,
            (None, None) => {
                return Err(
                    "extracts named and neither a store nor a tile store server to fetch them from"
                        .into(),
                )
            }
        };
        let local: Arc<dyn tuile_repository::Objects> =
            Arc::new(ObjectRunStore::local(dir, tuile_farm::Tuning::default())?);
        let store = &sources.store.tiles;
        store.forget_extracts();
        let frames = order.frames;
        for file in &film.packs {
            let (a, b) = (file.first.max(frames.0), file.last.min(frames.1));
            if a > b {
                continue;
            }
            let pack = tuile_film::Pack::open_table(&file.head)?;
            if pack.store_layers().is_none() {
                continue;
            }
            let (terrain, imagery) = tuile_film::referred(&pack, a, b)?;
            // A substitute's tiles under its own layer, with its own extract.
            let by_layer = tuile_film::by_layer(&pack, terrain, imagery)?.unwrap_or_default();
            for (layer, tiles) in &by_layer {
                let layer = layer.as_str();
                let (extract, band) = order
                    .extracts
                    .iter()
                    .find_map(|e| Some((e, e.band_of(layer)?)))
                    .ok_or_else(|| format!("no extract of {layer}"))?;
                let zones: std::collections::BTreeSet<String> = tiles
                    .iter()
                    .filter_map(|at| store.zone_of(layer, at.0, at.1, at.2))
                    .collect();
                for zone in zones {
                    store.read_zone_from(&zone, local.clone(), &local_key(extract), band);
                }
            }
        }
        Ok(Some(fetched))
    }

    /// The pins under `key` read from the tile store, and every zone they
    /// name read from its pinned archives from now on, by `sources` — the
    /// segment's own view — alone.
    async fn read_pinned(&self, sources: &Sources, key: &str) -> Result<Fetched, Error> {
        let began = Instant::now();
        let bytes = self.tiles.read_all(key).await?;
        let pins: tuile_repository::Pins =
            serde_json::from_slice(&bytes).map_err(|e| format!("{key}: {e}"))?;
        let store = &sources.store.tiles;
        store.forget_extracts();
        store.read_pinned(&pins);
        Ok(Fetched {
            extracts: 0,
            parts: pins.archives().len() as u64,
            bytes: bytes.len() as u64,
            seconds: began.elapsed().as_secs_f64(),
        })
    }

    /// The overlays `order` asks for, made by the host's factory; none if
    /// it asks for none.
    async fn overlays_of(
        &self,
        order: &SegmentOrder<F::Order>,
    ) -> Result<Box<dyn Overlays + Send>, Error> {
        let Some(overlay) = &order.overlay else {
            return Ok(Box::new(()));
        };
        let segment = SegmentContext {
            pack: &order.pack,
            frames: order.frames,
            out: &order.out,
            rendering: &order.rendering,
            to_sun: order.to_sun,
        };
        self.overlays.overlays(overlay, &segment).await
    }

    /// Renders `order` to the store, once its pack is there.
    pub async fn segment(&self, order: &SegmentOrder<F::Order>) -> Result<SegmentDone, Error> {
        self.segment_watched(order, &Progress::new()).await
    }

    /// [`Self::segment`], its progress told to `progress` as it goes: each
    /// step as it begins, each frame drawn and taken by the encoder, the
    /// bytes fetched and put.
    pub async fn segment_watched(
        &self,
        order: &SegmentOrder<F::Order>,
        progress: &Progress,
    ) -> Result<SegmentDone, Error> {
        let span = tracing::info_span!(
            "segment",
            out = %order.out,
            pack = %order.pack,
            first = order.frames.0,
            last = order.frames.1,
            frames = Empty,
            bytes = Empty,
            segments_before = Empty,
            uptime_ms = Empty,
            pack_asked_bytes = Empty,
            pack_fetched_bytes = Empty,
            archive_asked_bytes = Empty,
            archive_fetched_bytes = Empty,
            live_bytes = Empty,
        );
        self.segment_in(order, progress).instrument(span).await
    }

    async fn segment_in(
        &self,
        order: &SegmentOrder<F::Order>,
        progress: &Progress,
    ) -> Result<SegmentDone, Error> {
        let began = Instant::now();
        // The instance it runs on: the segments it began before this one —
        // none for the one its start was for — and how long it had been up.
        let segment = tracing::Span::current();
        segment.record(
            "segments_before",
            self.begun.fetch_add(1, Ordering::Relaxed),
        );
        segment.record("uptime_ms", millis(began.duration_since(self.started)));
        // Before anything is waited for: an order the host cannot draw
        // fails now, not an hour on.
        let mut overlays = self
            .overlays_of(order)
            .instrument(tracing::info_span!("overlays"))
            .await?;
        let within = Duration::from_secs(order.pack_within_seconds.unwrap_or(3600));
        let opening = tracing::info_span!("generation", reused = Empty, age_ms = Empty);
        let (generation, reused) = self.generation().instrument(opening.clone()).await?;
        opening.record("reused", reused);
        opening.record("age_ms", millis(generation.opened.elapsed()));
        drop(opening);
        // What the generation's sources read so far: the segment's are what
        // it adds.
        let read_before = ReadBytes::of(&generation.sources);
        // The segment reads the generation's store through a view of its
        // own: the zones its extracts or pins give are its alone, and no
        // segment rendering beside it can forget or replace them. All that
        // is read and kept stays the generation's, shared.
        let segment_sources = generation.sources.view();
        let sources = &segment_sources;
        progress.step(Step::PackWait);
        async {
            loop {
                if self.runs.exists(&order.pack).await? {
                    return Ok::<(), Error>(());
                }
                if began.elapsed() > within {
                    return Err(format!(
                        "{} did not come within {} s",
                        order.pack,
                        within.as_secs()
                    )
                    .into());
                }
                tokio::time::sleep(LOOK_EVERY).await;
            }
        }
        .instrument(tracing::info_span!("pack_wait"))
        .await?;
        // The pack's tiles were published before it: zones read before they
        // were, by an earlier segment of this generation, are read again —
        // its clock stands still, and a manifest held is believed.
        sources.store.tiles.forget_manifests();
        progress.step(Step::Plan);
        let (rendering, film, render_order) = async {
            let rendering = order.rendering.rendering()?;
            let film = Film::of(sources.packs.objects.as_ref(), &[order.pack.as_str()]).await?;
            let mut render_order = rendering.order.clone();
            render_order.frames = Some(order.frames);
            match (order.to_sun, rendering.sun) {
                (Some(to_sun), _) => {
                    render_order.look.to_sun = glam::Vec3::from_array(to_sun).normalize()
                }
                // Placed where the segment begins: the one asked for, or the
                // default sun — never the look's unoriented one.
                (None, sun) => {
                    let head = &film.packs.first().ok_or("a film of no pack")?.head;
                    let eye = tuile_film::Pack::open_table(head)?
                        .view_of(order.frames.0)?
                        .position;
                    render_order.look.to_sun = placed_sun(eye, sun);
                }
            }
            Ok::<_, Error>((rendering, film, render_order))
        }
        .instrument(tracing::info_span!("plan"))
        .await?;
        // Under the cache: on a serverless container, the disk it was given
        // rather than a /tmp in memory.
        std::fs::create_dir_all(&self.cache)?;
        let scratch = tempfile::tempdir_in(&self.cache)?;
        let local = scratch.path().join("segment.mp4");
        let fetch = tracing::info_span!(
            "fetch_tiles",
            pins = order.pins.is_some(),
            extracts = order.extracts.len(),
            parts = Empty,
            bytes = Empty,
        );
        progress.step(Step::FetchTiles);
        let extract = self
            .fetch_extracts(sources, &film, order, &scratch.path().join("store"))
            .instrument(fetch.clone())
            .await?;
        if let Some(fetched) = &extract {
            fetch.record("parts", fetched.parts);
            fetch.record("bytes", fetched.bytes);
            progress.bytes(fetched.bytes);
        }
        if let Some(fetched) = &extract {
            tracing::info!(
                segment = %order.out,
                extracts = fetched.extracts,
                parts = fetched.parts,
                bytes = fetched.bytes,
                seconds = fetched.seconds,
                "segment {}: {} extracts, {} parts, {:.1} MB in {:.1} s ({:.0} MB/s)",
                order.out,
                fetched.extracts,
                fetched.parts,
                fetched.bytes as f64 / 1e6,
                fetched.seconds,
                fetched.mb_per_second()
            );
        }
        progress.step(Step::CardWait);
        let _card = self
            .renders
            .acquire()
            .instrument(tracing::info_span!("card_wait"))
            .await
            .map_err(|e| e.to_string())?;
        let waited_seconds = began.elapsed().as_secs_f64();
        progress.step(Step::Render);
        progress.of(u64::from(
            (order.frames.1 + 1).saturating_sub(order.frames.0),
        ));

        // The render holds its thread: on one of its own, its reads waited
        // for on this runtime.
        let rendered = Instant::now();
        let runtime = tokio::runtime::Handle::current();
        // The generation kept alive as long as the render reads its cache.
        let (to, kept) = (local.clone(), generation.clone());
        let keys = keys_within(&order.key_frames, order.frames);
        // A frame's steps summed over the segment, in milliseconds: the
        // encoder's own thread is a span of its own inside this one
        // (`encode`), `sink_ms` the render's wait for its room.
        let render_span = render_span();
        let on_its_thread = render_span.clone();
        // The spans and events the render opens on its own thread — a pack's
        // store tiles asked ahead, the encoder's, the card's passes — go to
        // the subscriber this segment is traced by, whether the host made it
        // the process's or its own scope's.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let told = progress.clone();
        type Rendered = (crate::render::Done, Vec<(String, f64)>);
        let (done, spent) = tokio::task::spawn_blocking(move || -> Result<Rendered, Error> {
            let _traced = tracing::dispatcher::set_default(&dispatch);
            let _entered = on_its_thread.enter();
            let mut sink = Taken {
                sink: film_sink_with_keys(
                    to.to_string_lossy().into_owned(),
                    rendering.bitrate,
                    rendering.codec.as_deref(),
                    keys,
                )?,
                progress: told.clone(),
            };
            let _kept = kept;
            let done = runtime.block_on(render(
                &segment_sources,
                &film,
                &render_order,
                overlays.as_mut(),
                &mut sink,
                &mut Drawn(told),
            ))?;
            // The encoder's own thread, beside the render's.
            let spent = sink.spent();
            drop(sink);
            Ok((done, spent))
        })
        .await
        .map_err(|e| e.to_string())??;
        let render_seconds = rendered.elapsed().as_secs_f64();
        drop(_card);
        record_steps(&render_span, &done, &spent);
        let render = RenderTimes {
            setup_seconds: done.setup_seconds,
            opening: done.opening,
            frames: done.timings,
            tiles_from_store: done.tiles_from_store,
            tiles_from_pack: done.tiles_from_pack,
        };
        tracing::info!(
            segment = %order.out,
            frames = done.frames,
            seconds = render_seconds,
            setup_seconds = render.setup_seconds,
            "segment {}: {} frames in {render_seconds:.1} s — setup {:.1} s; frames: {}",
            order.out,
            done.frames,
            render.setup_seconds,
            phases(&render.frames)
        );
        let frames = done.frames;

        let store = self.store(order.store);
        let upload = tracing::info_span!("upload", bytes = Empty);
        progress.step(Step::Upload);
        let bytes = store
            .put(&local, &order.out)
            .instrument(upload.clone())
            .await?;
        progress.bytes(bytes);
        upload.record("bytes", bytes);
        segment.record("frames", frames);
        segment.record("bytes", bytes);
        ReadBytes::of(&generation.sources)
            .since(&read_before)
            .record(&segment);
        let receipt = SegmentDone {
            out: order.out.clone(),
            frames: u64::from(frames),
            bytes,
            waited_seconds,
            render_seconds,
            extract,
            render,
        };
        let receipt_path = scratch.path().join("segment.json");
        std::fs::write(&receipt_path, serde_json::to_vec_pretty(&receipt)?)?;
        store
            .put(
                &receipt_path,
                &format!("{}.json", order.out.trim_end_matches(".mp4")),
            )
            .instrument(upload)
            .await?;
        Ok(receipt)
    }
}

impl<F: OverlayFactory> Service<F> {
    /// The card, for work of the host's own on it (a decode, an encode):
    /// waits its turn with the renders and the final stages, and holds it
    /// until the permit is dropped.
    pub async fn card(&self) -> Result<tokio::sync::SemaphorePermit<'_>, Error> {
        Ok(self.renders.acquire().await.map_err(|e| e.to_string())?)
    }

    /// The store `store` names: where a render's segments are kept.
    pub fn store(&self, store: tuile_farm::compress::Store) -> &ObjectRunStore {
        match (store, &self.mezzanine) {
            (tuile_farm::compress::Store::Mezzanine, Some(mezzanine)) => mezzanine,
            _ => &self.runs,
        }
    }

    /// The final stage of a film: every segment its receipts vouch for,
    /// fetched from where they are kept and joined here, then delivered as
    /// the order says ([`crate::compress`]) into the run store. The film
    /// that comes out is checked as the join was: every frame, at its
    /// cadence. The encode waits its turn for the card with the renders.
    pub async fn compress(
        &self,
        order: &tuile_farm::compress::CompressOrder,
    ) -> Result<tuile_farm::compress::CompressDone, Error> {
        self.compress_watched(order, &Progress::new()).await
    }

    /// [`Self::compress`], its progress told to `progress` as it goes: each
    /// step as it begins, the segments' bytes as they come in, each frame
    /// decoded and encoded, each encode of the film, the bytes put.
    pub async fn compress_watched(
        &self,
        order: &tuile_farm::compress::CompressOrder,
        progress: &Progress,
    ) -> Result<tuile_farm::compress::CompressDone, Error> {
        self.compress_joined_watched(
            order,
            Box::new(|segments, _, film| tuile_farm::concat::concat_into(segments, film, true)),
            progress,
        )
        .await
    }

    /// [`Self::compress`], the render's segments joined by the host's
    /// `join` ([`tuile_farm::assemble::Join`]): one that cuts them on the
    /// key frames it had the render force (`SegmentOrder::key_frames`) and
    /// puts pieces of its own between, encoded as the render's were
    /// ([`crate::setup::film_sink`]). The joined film must carry the frames
    /// the receipts add up to, at the film's cadence, or the stage fails
    /// before anything is encoded.
    pub async fn compress_joined_by(
        &self,
        order: &tuile_farm::compress::CompressOrder,
        join: tuile_farm::assemble::Join,
    ) -> Result<tuile_farm::compress::CompressDone, Error> {
        self.compress_joined_watched(order, join, &Progress::new())
            .await
    }

    /// [`Self::compress_joined_by`], its progress told to `progress` as
    /// [`Self::compress_watched`]'s is.
    pub async fn compress_joined_watched(
        &self,
        order: &tuile_farm::compress::CompressOrder,
        join: tuile_farm::assemble::Join,
        progress: &Progress,
    ) -> Result<tuile_farm::compress::CompressDone, Error> {
        let span = tracing::info_span!(
            "compress",
            run = %order.run,
            render_id = %order.render_id,
            chunks = order.chunks,
            delivery = %order.delivery.key(),
        );
        self.compress_in(order, join, progress)
            .instrument(span)
            .await
    }

    async fn compress_in(
        &self,
        order: &tuile_farm::compress::CompressOrder,
        join: tuile_farm::assemble::Join,
        progress: &Progress,
    ) -> Result<tuile_farm::compress::CompressDone, Error> {
        use tuile_farm::assemble::{gather_joined, Gathered, RunKeys};
        std::fs::create_dir_all(&self.cache)?;
        let scratch = tempfile::tempdir_in(&self.cache)?;
        let run = RunKeys::new(&order.run, &order.render_id);
        progress.step(Step::Gather);
        let gathered = gather_joined(
            self.runs.as_ref(),
            self.store(order.segments),
            &run,
            order.chunks,
            &scratch.path().join("join"),
            Some(order.fps),
            join,
            progress,
        )
        .instrument(tracing::info_span!("gather"))
        .await?;
        let Gathered::Joined {
            path: joined,
            frames,
            bytes: joined_bytes,
            fetch_seconds,
            join_seconds,
        } = gathered
        else {
            return Err(format!(
                "{}: the receipts of render {} are not all in",
                order.run, order.render_id
            )
            .into());
        };
        progress.step(Step::CardWait);
        let card = self
            .renders
            .acquire()
            .instrument(tracing::info_span!("card_wait"))
            .await
            .map_err(|e| e.to_string())?;
        progress.step(Step::Encode);
        progress.of(frames);
        let delivered = scratch.path().join("film.mp4");
        let (to, delivery) = (delivered.clone(), order.delivery.clone());
        let fps = order.fps.round().max(1.0) as u32;
        let device = std::env::var("TUILE_CUDA_DEVICE")
            .ok()
            .and_then(|d| d.parse().ok())
            .unwrap_or(0);
        let encode = tracing::info_span!("encode", fps);
        let told = progress.clone();
        let compressed = tokio::task::spawn_blocking(move || {
            let _entered = encode.enter();
            crate::compress::compress_watched(&joined, &to, &delivery, fps, device, &told)
        })
        .await
        .map_err(|e| e.to_string())??;
        drop(card);
        let probe = tuile_farm::concat::probe(&delivered)?;
        if probe.frames != frames {
            return Err(format!(
                "the delivered film carries {} frames, the joined one {frames}",
                probe.frames
            )
            .into());
        }
        tuile_farm::concat::check_cadence(probe, order.fps)?;
        let key = order
            .out
            .clone()
            .unwrap_or_else(|| tuile_farm::compress::film_key(&order.run, &order.delivery));
        progress.step(Step::Upload);
        let bytes = self
            .runs
            .put(&delivered, &key)
            .instrument(tracing::info_span!("upload"))
            .await?;
        progress.bytes(bytes);
        let bitrate = (bytes as f64 * 8.0 / probe.seconds.max(1e-3)).round() as u64;
        tracing::info!(
            key = %key,
            frames,
            bytes,
            joined_bytes,
            bitrate,
            passes = compressed.passes,
            seconds = compressed.seconds,
            "compress {key}: {frames} frames, {:.1} MB from {:.1} MB joined ({:.1} Mb/s), \
             {} pass(es) in {:.1} s",
            bytes as f64 / 1e6,
            joined_bytes as f64 / 1e6,
            bitrate as f64 / 1e6,
            compressed.passes,
            compressed.seconds
        );
        Ok(tuile_farm::compress::CompressDone {
            key,
            frames,
            bytes,
            joined_bytes,
            passes: compressed.passes,
            bitrate,
            fetch_seconds,
            join_seconds,
            encode_seconds: compressed.seconds,
        })
    }
}

impl<F: OverlayFactory> Service<F> {
    /// A layer laid over a range of a render ([`crate::composite`]): the
    /// segments that hold the range fetched from where they are kept —
    /// only those, as soon as their receipts are in
    /// ([`tuile_farm::assemble::fetch_range`]) — and the layer from the
    /// run store; the range decoded, laid over and encoded again by the
    /// render's own encoder into one piece, put beside the render's
    /// segments under the order's `out`. The piece is the host's to put in
    /// the range's place at the join ([`Self::compress_joined_by`], with
    /// `tuile_farm::concat::join_pieces`). Waits its turn for the card with
    /// the renders.
    pub async fn composite(
        &self,
        order: &tuile_farm::composite::CompositeOrder,
    ) -> Result<tuile_farm::composite::CompositeDone, Error> {
        let span = tracing::info_span!(
            "composite",
            run = %order.run,
            render_id = %order.render_id,
            first = order.first,
            last = order.last,
        );
        self.composite_in(order).instrument(span).await
    }

    async fn composite_in(
        &self,
        order: &tuile_farm::composite::CompositeOrder,
    ) -> Result<tuile_farm::composite::CompositeDone, Error> {
        use tuile_farm::assemble::{fetch_range, RunKeys};
        use tuile_farm::composite::Layer;
        let began = Instant::now();
        std::fs::create_dir_all(&self.cache)?;
        let scratch = tempfile::tempdir_in(&self.cache)?;
        let run = RunKeys::new(&order.run, &order.render_id);
        let segments = self.store(order.segments);
        let film = fetch_range(
            self.runs.as_ref(),
            segments,
            &run,
            (order.first, order.last),
            &scratch.path().join("film"),
        )
        .instrument(tracing::info_span!("fetch"))
        .await?;
        let layer_path = scratch.path().join("layer");
        self.runs.get(order.layer.key(), &layer_path).await?;
        let fetch_seconds = began.elapsed().as_secs_f64();
        let card = self
            .card()
            .instrument(tracing::info_span!("card_wait"))
            .await?;
        let job = crate::composite::Job {
            film,
            layer: match &order.layer {
                Layer::Still { .. } => crate::composite::LayerFile::Still(layer_path),
                Layer::Clip { .. } => crate::composite::LayerFile::Clip(layer_path),
            },
            fps: order.fps.round().max(1.0) as u32,
            fade_seconds: order.fade_seconds,
            zoom: order.zoom,
            views: order.views,
            codec: order.codec.clone(),
            bitrate: order.mbps.map_or(0, |mbps| (mbps * 1e6) as u32),
            device: std::env::var("TUILE_CUDA_DEVICE")
                .ok()
                .and_then(|d| d.parse().ok())
                .unwrap_or(0),
        };
        let local = scratch.path().join("piece.mp4");
        let to = local.clone();
        let composited = Instant::now();
        let work = tracing::info_span!("composite_frames");
        let done = tokio::task::spawn_blocking(move || {
            let _entered = work.enter();
            crate::composite::composite(&job, &to)
        })
        .await
        .map_err(|e| e.to_string())??;
        let composite_seconds = composited.elapsed().as_secs_f64();
        drop(card);
        let bytes = segments
            .put(&local, &order.out)
            .instrument(tracing::info_span!("upload"))
            .await?;
        tracing::info!(
            key = %order.out,
            frames = done.frames,
            bytes,
            "composite {}: frames {}..={} in {composite_seconds:.1} s (decode {:.1} s, \
             lay {:.1} s, encode {:.1} s), {:.1} MB",
            order.out,
            order.first,
            order.last,
            done.decode_seconds,
            done.lay_seconds,
            done.encode_seconds,
            bytes as f64 / 1e6
        );
        Ok(tuile_farm::composite::CompositeDone {
            key: order.out.clone(),
            frames: done.frames,
            bytes,
            fetch_seconds,
            composite_seconds,
        })
    }
}

impl<F: OverlayFactory> Service<F> {
    /// Accepts `order`, renders it in the background and tells `notify` how
    /// it ended; returns at once. Renders wait their turn for the card
    /// ([`Limits::renders_at_once`]).
    pub fn accept(
        self: &Arc<Self>,
        order: SegmentOrder<F::Order>,
        notify: Arc<dyn Notify<F::Order>>,
    ) {
        let service = self.clone();
        // Under the span it was accepted in: the request's.
        let accepted = tracing::Span::current();
        tokio::spawn(async move {
            let outcome = service.segment(&order).instrument(accepted).await;
            told_segment(&order.out, &outcome);
            notify
                .segment_done(&order, outcome.as_ref().map_err(|e| e.to_string()))
                .await;
        });
    }
}

/// The film's `key_frames` that fall in a segment of `frames`, as its
/// pictures count them (from 0). The segment's first frame is a key frame
/// anyway.
fn keys_within(key_frames: &[u32], (first, last): (u32, u32)) -> Vec<u64> {
    let mut keys: Vec<u64> = key_frames
        .iter()
        .filter(|&&f| f > first && f <= last)
        .map(|&f| u64::from(f - first))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// A number from the environment.
fn number(name: &str) -> Result<Option<u64>, Error> {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => Ok(Some(v.parse().map_err(|e| format!("{name}={v}: {e}"))?)),
        _ => Ok(None),
    }
}

/// The limits the environment says, the defaults otherwise:
/// `TUILE_SERVE_CACHE_GIB`, `TUILE_SERVE_GENERATION_MINUTES`,
/// `TUILE_SERVE_RENDERS`.
pub fn limits_from_env() -> Result<Limits, Error> {
    let default = Limits::default();
    Ok(Limits {
        cache_bytes: number("TUILE_SERVE_CACHE_GIB")?.map_or(default.cache_bytes, |gib| gib << 30),
        generation_age: number("TUILE_SERVE_GENERATION_MINUTES")?
            .map_or(default.generation_age, |m| Duration::from_secs(m * 60)),
        renders_at_once: number("TUILE_SERVE_RENDERS")?
            .map_or(default.renders_at_once, |n| n as usize),
    })
}

/// The service the environment describes: the run store
/// (`TUILE_STORE_*`), the tile store (`TUILE_TILES_*`), its caches under
/// `TUILE_SERVE_CACHE`, its limits.
pub async fn service_from_env() -> Result<Service, Error> {
    service_from_env_with(NoOverlays).await
}

/// [`service_from_env`], its segments' overlays made by `overlays`.
pub async fn service_from_env_with<F: OverlayFactory>(overlays: F) -> Result<Service<F>, Error> {
    // The instance began with this function: its opening is a span of its
    // own, and its segments say how long after it they came.
    let started = Instant::now();
    let mut service = open_from_env(overlays)
        .instrument(tracing::info_span!("service_open"))
        .await?;
    service.started = started;
    Ok(service)
}

async fn open_from_env<F: OverlayFactory>(overlays: F) -> Result<Service<F>, Error> {
    let runs = Arc::new(ObjectRunStore::from_env()?);
    let cache: PathBuf = std::env::var("TUILE_SERVE_CACHE")
        .map(Into::into)
        .unwrap_or_else(|_| std::env::temp_dir().join("tuile-film-serve"));
    let tiles = crate::setup::tile_store(&cache).await?;
    let mut service =
        Service::with_overlays(runs, tiles.objects, cache, limits_from_env()?, overlays);
    service.mezzanine = ObjectRunStore::mezzanine_from_env()?.map(Arc::new);
    // Where the extracts are kept, when they are the films' own files.
    service.extracts = ObjectRunStore::named_at(
        "TUILE_EXTRACTS_STORE",
        std::env::var("TUILE_EXTRACTS_STORE").ok().as_deref(),
    )?
    .map(Arc::new);
    // The tile store's server, when the store is one: extracts come from it.
    service.remote = tuile_repository::HttpGet::from_env()?
        .map(|get| Arc::new(get) as Arc<dyn tuile_repository::Get>);
    Ok(service)
}

/// `work` answered in lines ([`tuile_farm::progress`]): its progress as it
/// moves, read from `progress`, then its answer or why there is none. The
/// work runs on a task of its own, under the request's span, for as long as
/// the answer is read: once the asker has gone, it is dropped — as a plain
/// request's work is when its connection closes.
fn in_lines<T>(
    progress: Progress,
    cadence: Cadence,
    work: impl std::future::Future<Output = Result<T, Error>> + Send + 'static,
) -> axum::response::Response
where
    T: serde::Serialize + Send + 'static,
{
    use axum::response::IntoResponse;
    let (lines, answer) = tokio::sync::mpsc::channel::<Line<T>>(16);
    tokio::spawn(
        async move { said(work, &progress, cadence, lines).await }
            .instrument(tracing::Span::current()),
    );
    let body = futures_util::stream::unfold(answer, |mut answer| async move {
        let line = answer.recv().await?;
        Some((
            Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(line.to_bytes())),
            answer,
        ))
    });
    axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, NDJSON)
        .body(axum::body::Body::from_stream(body))
        .unwrap_or_else(|e| {
            (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        })
}

/// Whether a request asks to be answered in lines.
fn asks_lines(headers: &axum::http::HeaderMap) -> bool {
    asks_for_lines(
        headers
            .get(axum::http::header::ACCEPT)
            .and_then(|v| v.to_str().ok()),
    )
}

/// The service's routes: `GET /`, `POST /segments` — answered once the
/// segment is in the store, or at once (202) when there is a `notify` to
/// tell how it ends — `POST /composite`, a layer laid over a range of a
/// render ([`Service::composite`]), answered once its piece is beside the
/// render's segments, and `POST /compress`, a film's final stage
/// ([`Service::compress`]), answered once the delivered film is in the run
/// store.
///
/// A request whose `Accept` is `application/x-ndjson` is answered in lines
/// ([`tuile_farm::progress`]) as the work goes — its steps, its frames
/// drawn and encoded, its bytes — then the same answer as a plain request's,
/// or why there is none: an asker can tell a piece of work that has stopped
/// moving from one that takes its time. Any other request is answered as it
/// always was.
pub fn router<F: OverlayFactory>(
    service: Arc<Service<F>>,
    notify: Option<Arc<dyn Notify<F::Order>>>,
) -> axum::Router {
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;
    type Held<F> = (
        Arc<Service<F>>,
        Option<Arc<dyn Notify<<F as OverlayFactory>::Order>>>,
    );
    async fn segment<F: OverlayFactory>(
        State((service, notify)): State<Held<F>>,
        headers: axum::http::HeaderMap,
        Json(order): Json<SegmentOrder<F::Order>>,
    ) -> axum::response::Response {
        tracing::info!(
            segment = %order.out,
            pack = %order.pack,
            first = order.frames.0,
            last = order.frames.1,
            "segment {} ← {} {}:{}",
            order.out,
            order.pack,
            order.frames.0,
            order.frames.1
        );
        match notify {
            Some(notify) => {
                let out = order.out.clone();
                service.accept(order, notify);
                (
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({ "accepted": out })),
                )
                    .into_response()
            }
            None if asks_lines(&headers) => {
                let progress = Progress::new();
                let (told, cadence) = (progress.clone(), service.cadence);
                in_lines(progress, cadence, async move {
                    let outcome = service.segment_watched(&order, &told).await;
                    told_segment(&order.out, &outcome);
                    outcome
                })
            }
            None => {
                let outcome = service.segment(&order).await;
                told_segment(&order.out, &outcome);
                match outcome {
                    Ok(done) => Json(done).into_response(),
                    Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
                }
            }
        }
    }
    async fn compress<F: OverlayFactory>(
        State((service, _)): State<Held<F>>,
        headers: axum::http::HeaderMap,
        Json(order): Json<tuile_farm::compress::CompressOrder>,
    ) -> axum::response::Response {
        tracing::info!(
            run = %order.run,
            render = %order.render_id,
            "compress {} ← render {} as {}",
            order.run,
            order.render_id,
            order.delivery.key()
        );
        if asks_lines(&headers) {
            let progress = Progress::new();
            let (told, cadence) = (progress.clone(), service.cadence);
            return in_lines(progress, cadence, async move {
                let outcome = service.compress_watched(&order, &told).await;
                if let Err(e) = &outcome {
                    tracing::error!(run = %order.run, "compress {} failed: {e}", order.run);
                }
                outcome
            });
        }
        match service.compress(&order).await {
            Ok(done) => Json(done).into_response(),
            Err(e) => {
                tracing::error!(run = %order.run, "compress {} failed: {e}", order.run);
                (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
            }
        }
    }
    async fn composite<F: OverlayFactory>(
        State((service, _)): State<Held<F>>,
        Json(order): Json<tuile_farm::composite::CompositeOrder>,
    ) -> axum::response::Response {
        tracing::info!(
            run = %order.run,
            render = %order.render_id,
            "composite {} ← render {} frames {}..={}",
            order.out,
            order.render_id,
            order.first,
            order.last
        );
        match service.composite(&order).await {
            Ok(done) => Json(done).into_response(),
            Err(e) => {
                tracing::error!(run = %order.run, "composite {} failed: {e}", order.out);
                (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
            }
        }
    }
    axum::Router::new()
        .route("/", axum::routing::get(|| async { "tuile-film-serve" }))
        .route("/segments", axum::routing::post(segment::<F>))
        .route("/compress", axum::routing::post(compress::<F>))
        .route("/composite", axum::routing::post(composite::<F>))
        .with_state((service, notify))
}

/// Says how a segment ended, in the service's log: an info line when it
/// rendered, an error when it did not.
fn told_segment(out: &str, outcome: &Result<SegmentDone, Error>) {
    match outcome {
        Ok(done) => tracing::info!(
            segment = %done.out,
            frames = done.frames,
            waited_seconds = done.waited_seconds,
            render_seconds = done.render_seconds,
            "segment {} done: {} frames, waited {:.0} s, rendered in {:.0} s",
            done.out,
            done.frames,
            done.waited_seconds,
            done.render_seconds
        ),
        Err(e) => tracing::error!(segment = %out, "segment {out} failed: {e}"),
    }
}

/// Serves `router` on `PORT` (8080 unless said) until the process ends.
pub async fn serve(router: axum::Router) -> Result<(), Error> {
    let port = number("PORT")?.unwrap_or(8080);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port as u16)).await?;
    tracing::info!(port, "tuile-film-serve: on :{port}");
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The film's key frames are the segment's pictures from 0, those of
    /// other segments left out, its first frame left to the encoder.
    #[test]
    fn a_film_s_key_frames_are_counted_within_the_segment() {
        assert_eq!(keys_within(&[1, 451, 460, 905, 460], (451, 900)), [9]);
        assert_eq!(keys_within(&[900, 452], (451, 900)), [1, 449]);
        assert!(keys_within(&[], (1, 450)).is_empty());
        let order: SegmentOrder = serde_json::from_str(
            r#"{"pack": "p", "frames": [1, 450], "out": "o", "key_frames": [120, 271]}"#,
        )
        .expect("an order");
        assert_eq!(order.key_frames, [120, 271]);
    }

    #[test]
    fn an_order_reads_from_json_with_only_what_it_must_say() {
        let order: SegmentOrder = serde_json::from_str(
            r#"{"pack": "packs/a/1-450.tuilepack", "frames": [1, 450], "out": "films/a/x/parts/1-450.mp4"}"#,
        )
        .expect("an order");
        assert_eq!(order.frames, (1, 450));
        assert_eq!(order.rendering, RenderSpec::default());
        assert!(order.to_sun.is_none());
        // A field nobody knows is refused, not ignored: a typo would render
        // another film.
        assert!(serde_json::from_str::<SegmentOrder>(
            r#"{"pack": "p", "frames": [1, 2], "out": "o", "exposur": 1.5}"#
        )
        .is_err());
        let spec: RenderSpec =
            serde_json::from_str(r#"{"exposure": 1.6, "sun_light": "3.2,1.7,0.8", "mbps": 45}"#)
                .expect("a spec");
        let rendering = spec.rendering().expect("a rendering");
        assert_eq!(rendering.bitrate, 45_000_000);
        assert_eq!(rendering.order.look.exposure_ev, 1.6);
        // The ground smoothed and sewn unless said: geometry, 2 m at most.
        let plain = RenderSpec::default().rendering().expect("a rendering");
        assert_eq!(
            plain.order.smooth,
            tuile_film::smoothing::Smooth::Geometry { bound: 2.0 }
        );
        let asked: RenderSpec =
            serde_json::from_str(r#"{"smooth": "off", "stitch": true}"#).expect("a spec");
        let asked = asked.rendering().expect("a rendering");
        assert_eq!(asked.order.smooth, tuile_film::smoothing::Smooth::Off);
        // Stitching is mandatory: a host that says it is on is heard, one
        // that asks for none is refused, never drawn unstitched nor
        // silently stitched.
        let refused = serde_json::from_str::<RenderSpec>(r#"{"stitch": false}"#)
            .expect("parsed")
            .rendering();
        assert!(
            matches!(&refused, Err(e) if e.to_string().contains("stitching is mandatory")),
            "a spec asking for no stitching is not refused"
        );
        assert!(serde_json::from_str::<RenderSpec>(r#"{"smooth": "bumpy"}"#)
            .expect("parsed")
            .rendering()
            .is_err());
        assert!(
            serde_json::from_str::<RenderSpec>(r#"{"sky_light": "1,2"}"#)
                .expect("parsed")
                .rendering()
                .is_err()
        );
    }

    /// What a span was: its name, its parent's, its fields — those recorded
    /// after it opened too — and whether it was entered on a thread other
    /// than the one it was opened on.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Seen {
        name: String,
        parent: Option<String>,
        fields: Vec<(String, String)>,
        opened_on: Option<std::thread::ThreadId>,
        entered_elsewhere: bool,
    }

    /// Every span the subscriber it makes is told of, in the order they
    /// opened; and every event, with the span it happened in.
    #[derive(Clone, Default)]
    pub(crate) struct Spans(
        Arc<std::sync::Mutex<Vec<(tracing::span::Id, Seen)>>>,
        Arc<std::sync::Mutex<Vec<EventSeen>>>,
    );

    /// An event: the name of the span it happened in, and its fields.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct EventSeen {
        within: Option<String>,
        fields: Vec<(String, String)>,
    }

    impl EventSeen {
        fn field(&self, name: &str) -> Option<&str> {
            self.fields
                .iter()
                .find(|(at, _)| at == name)
                .map(|(_, value)| value.as_str())
        }
    }

    struct Fields<'a>(&'a mut Vec<(String, String)>);

    impl tracing::field::Visit for Fields<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0
                .push((field.name().to_string(), format!("{value:?}")));
        }
    }

    impl<S> tracing_subscriber::Layer<S> for Spans
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            id: &tracing::span::Id,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Vec::new();
            attrs.record(&mut Fields(&mut fields));
            let parent = ctx
                .span(id)
                .and_then(|span| span.parent())
                .map(|parent| parent.name().to_string());
            self.0.lock().expect("lock").push((
                id.clone(),
                Seen {
                    name: attrs.metadata().name().to_string(),
                    parent,
                    fields,
                    opened_on: Some(std::thread::current().id()),
                    entered_elsewhere: false,
                },
            ));
        }

        fn on_record(
            &self,
            id: &tracing::span::Id,
            values: &tracing::span::Record<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut spans = self.0.lock().expect("lock");
            if let Some((_, seen)) = spans.iter_mut().rev().find(|(at, _)| at == id) {
                values.record(&mut Fields(&mut seen.fields));
            }
        }

        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Vec::new();
            event.record(&mut Fields(&mut fields));
            let within = ctx.event_span(event).map(|span| span.name().to_string());
            self.1
                .lock()
                .expect("lock")
                .push(EventSeen { within, fields });
        }

        fn on_enter(&self, id: &tracing::span::Id, _: tracing_subscriber::layer::Context<'_, S>) {
            let mut spans = self.0.lock().expect("lock");
            if let Some((_, seen)) = spans.iter_mut().rev().find(|(at, _)| at == id) {
                seen.entered_elsewhere |= seen.opened_on != Some(std::thread::current().id());
            }
        }
    }

    /// The process's default subscriber while tests run: it records
    /// nothing, and leaves every callsite's interest to be asked again at
    /// each hit.
    ///
    /// A callsite's interest is cached for the whole process the first
    /// time any thread hits it, from the subscribers known then. A
    /// [`Spans`] subscriber is a thread's own (`set_default`); a test
    /// thread with none, hitting a callsite first, would have it cached as
    /// "never" — and the span would then be missing from every [`Spans`],
    /// on every thread, for the rest of the run. With this one as the
    /// global default, a thread without a subscriber of its own answers
    /// "sometimes", and the span is asked of each thread's subscriber.
    struct AskEachTime;

    impl tracing::Subscriber for AskEachTime {
        fn register_callsite(
            &self,
            _: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::sometimes()
        }

        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            false
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, _: &tracing::Event<'_>) {}

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    impl Spans {
        pub(crate) fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync {
            use tracing_subscriber::layer::SubscriberExt;
            static GLOBAL: std::sync::Once = std::sync::Once::new();
            GLOBAL.call_once(|| {
                tracing::subscriber::set_global_default(AskEachTime)
                    .expect("no other global subscriber in the tests");
            });
            tracing_subscriber::registry().with(self.clone())
        }

        pub(crate) fn names(&self) -> Vec<String> {
            let spans = self.0.lock().expect("lock");
            spans.iter().map(|(_, seen)| seen.name.clone()).collect()
        }

        pub(crate) fn span(&self, name: &str) -> Option<Seen> {
            let spans = self.0.lock().expect("lock");
            spans
                .iter()
                .find(|(_, seen)| seen.name == name)
                .map(|(_, seen)| seen.clone())
        }

        /// Every span named `name`, in the order they opened.
        pub(crate) fn all(&self, name: &str) -> Vec<Seen> {
            let spans = self.0.lock().expect("lock");
            spans
                .iter()
                .filter(|(_, seen)| seen.name == name)
                .map(|(_, seen)| seen.clone())
                .collect()
        }

        /// Every event that has a field `field`.
        pub(crate) fn events_with(&self, field: &str) -> Vec<EventSeen> {
            let events = self.1.lock().expect("lock");
            events
                .iter()
                .filter(|heard| heard.field(field).is_some())
                .cloned()
                .collect()
        }

        /// The parent of the first span named `name`.
        pub(crate) fn parent(&self, name: &str) -> Option<String> {
            self.span(name).and_then(|seen| seen.parent)
        }

        /// The last value of `field` on the first span named `name`.
        pub(crate) fn field(&self, name: &str, field: &str) -> Option<String> {
            self.span(name).and_then(|seen| {
                seen.fields
                    .iter()
                    .rev()
                    .find(|(at, _)| at == field)
                    .map(|(_, value)| value.clone())
            })
        }
    }

    impl Seen {
        /// The last value of `field`.
        fn field(&self, field: &str) -> Option<&str> {
            self.fields
                .iter()
                .rev()
                .find(|(at, _)| at == field)
                .map(|(_, value)| value.as_str())
        }
    }

    /// A segment's span says the instance it ran on — how many segments it
    /// began before, how long it had been up — and the generation of caches
    /// it rendered in is a step of its own, opened or reused, its age said;
    /// so is the making of the host's overlays.
    #[tokio::test]
    async fn a_segments_span_says_its_instance_and_its_generation() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        let order: SegmentOrder = serde_json::from_value(serde_json::json!({
            "pack": "packs/never.tuilepack",
            "frames": [1, 30],
            "out": "films/a/parts/1-30.mp4",
            "pack_within_seconds": 0,
        }))
        .expect("order");
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        // Up a moment before its first segment.
        tokio::time::sleep(Duration::from_millis(20)).await;
        service.segment(&order).await.expect_err("no pack");
        service.segment(&order).await.expect_err("no pack");

        let segments = spans.all("segment");
        assert_eq!(segments.len(), 2, "{:?}", spans.names());
        assert_eq!(segments[0].field("segments_before"), Some("0"));
        assert_eq!(segments[1].field("segments_before"), Some("1"));
        let up = |seen: &Seen| -> u64 {
            seen.field("uptime_ms")
                .expect("uptime")
                .parse()
                .expect("a number")
        };
        assert!(up(&segments[0]) >= 20, "{:?}", segments[0]);
        assert!(up(&segments[1]) >= up(&segments[0]));

        for step in ["overlays", "generation"] {
            assert_eq!(spans.parent(step).as_deref(), Some("segment"), "{step}");
        }
        let generations = spans.all("generation");
        assert_eq!(generations.len(), 2);
        assert_eq!(generations[0].field("reused"), Some("false"));
        assert_eq!(generations[1].field("reused"), Some("true"));
        for generation in &generations {
            assert!(generation.field("age_ms").is_some(), "{generation:?}");
        }
        // What the generation read is said once the segment is in the store:
        // a segment that never rendered says nothing of it.
        assert_eq!(segments[0].field("pack_asked_bytes"), None);
    }

    /// One flat tile 1 km a side under a camera 600 m up, in a pack that
    /// names the tile store's layers but carries its payload: the store is
    /// asked ahead for nothing, and the frames read the pack.
    fn write_flat_pack(dir: &Path, frames: u32) -> String {
        use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};
        use tuile_pack::{BakedTile, BakedView, Content, PackWriter, TextureFormat};
        let at = Geodetic {
            lon: 0.5f64.to_radians(),
            lat: 42.8f64.to_radians(),
            height: 0.0,
        };
        let centre = geodetic_to_ecef(at);
        let enu = enu_frame(at);
        let mut p = Vec::new();
        for (x, y) in [
            (-500.0, -500.0),
            (500.0, -500.0),
            (500.0, 500.0),
            (-500.0, 500.0),
        ] {
            let q = enu.x_axis * x + enu.y_axis * y;
            p.extend([q.x as f32, q.y as f32, q.z as f32]);
        }
        let up = enu.z_axis.as_vec3();
        let n: Vec<f32> = (0..4).flat_map(|_| [up.x, up.y, up.z]).collect();
        let uv = [0.0f32, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
        let idx = [0u32, 1, 2, 0, 2, 3];
        let le = |v: &[f32]| v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([120, 110, 90, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("png");
        let tile = BakedTile {
            id: 1,
            drape: 0,
            origin_ecef: centre.to_array(),
            positions: le(&p),
            normals: le(&n),
            uvs: le(&uv),
            indices: idx.iter().flat_map(|v| v.to_le_bytes()).collect(),
            vertex_count: 4,
            index_count: 6,
            base_color_factor: [1.0; 4],
            texture: Some(png),
            texture_format: TextureFormat::Png,
            refs: None,
        };
        let mut writer = PackWriter::new("served", centre.to_array(), dir.join("blob"))
            .expect("writer")
            .with_content(Content::Both, "terrain", "imagery");
        for f in 1..=frames {
            let eye = centre + enu.z_axis * 600.0 + enu.x_axis * f64::from(f);
            let view = BakedView {
                position: eye.to_array(),
                direction: (-enu.z_axis).to_array(),
                up: enu.y_axis.to_array(),
                viewport_px: [64.0, 48.0],
                fovy_rad: 0.8,
            };
            let mut open = writer.begin_frame(f, view);
            if !open.push_known(1, 0) {
                open.push(tile.clone());
            }
            open.end();
        }
        let key = "packs/served/1-3.tuilepack";
        let path = dir.join(key);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("packs dir");
        writer.finish_to(&path).expect("finish");
        key.into()
    }

    fn has_adapter() -> bool {
        pollster::block_on(async {
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle())
                .request_adapter(&wgpu::RequestAdapterOptions::default())
                .await
                .is_ok()
        })
    }

    /// A segment rendered on the machine's adapter, through the service: its
    /// span says what the generation's sources read for it; its render's
    /// span the frames' places in the pack, the host's overlays, the
    /// encoder's thread and — where the adapter writes timestamps — the
    /// card's time, with an event a kind of pass; the pack's store tiles
    /// asked ahead are a step inside the render. Skipped without an adapter.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rendered_segment_says_its_reads_its_card_and_its_encoder() {
        if !has_adapter() {
            eprintln!("no GPU adapter: skipped");
            return;
        }
        const FRAMES: u32 = 3;
        let dir = tempfile::tempdir().expect("dir");
        let key = write_flat_pack(dir.path(), FRAMES);
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        let order: SegmentOrder = serde_json::from_value(serde_json::json!({
            "pack": key,
            "frames": [1, FRAMES],
            "out": "films/a/seg0.mp4",
            "rendering": {"codec": "av1", "supersample": 1},
            "pack_within_seconds": 5,
        }))
        .expect("an order");
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        let done = service.segment(&order).await.expect("a segment");
        assert_eq!(done.frames, u64::from(FRAMES));

        let segment = spans.span("segment").expect("a segment span");
        let bytes = |name: &str| -> u64 {
            segment
                .field(name)
                .unwrap_or_else(|| panic!("{name}: {segment:?}"))
                .parse()
                .expect("a number")
        };
        // The pack read from the bucket, through a cache that began empty.
        assert!(bytes("pack_asked_bytes") > 0, "{segment:?}");
        assert!(bytes("pack_fetched_bytes") > 0, "{segment:?}");
        // A pack that carries its payload reads no archive of the store.
        assert_eq!(bytes("archive_asked_bytes"), 0, "{segment:?}");
        let _ = bytes("archive_fetched_bytes");
        let _ = bytes("live_bytes");

        let render = spans.span("render").expect("a render span");
        for step in ["advance_ms", "overlays_ms", "encode_ms"] {
            assert!(render.field(step).is_some(), "{step}: {render:?}");
        }
        let encoder = render.field("encoder").expect("the encoder");
        assert!(encoder.contains("AV1"), "{encoder}");
        let ahead = spans.span("store_ahead").expect("the store asked ahead");
        assert_eq!(ahead.parent.as_deref(), Some("render"));
        assert_eq!(ahead.field("tiles"), Some("0"));
        // The encoder's thread, still inside the render.
        assert_eq!(spans.parent("encode").as_deref(), Some("render"));

        // Whether the card writes timestamps, said with the adapter.
        let adapter = spans.events_with("timestamps");
        assert_eq!(adapter.len(), 1, "{adapter:?}");
        assert_eq!(adapter[0].within.as_deref(), Some("render"));
        let passes = spans.events_with("pass");
        if adapter[0].field("timestamps") == Some("true") {
            let visibility = passes
                .iter()
                .find(|p| p.field("pass") == Some("visibility"))
                .unwrap_or_else(|| panic!("no visibility pass: {passes:?}"));
            assert_eq!(visibility.within.as_deref(), Some("render"));
            assert_eq!(visibility.field("count"), Some("3"));
            assert!(render.field("gpu_ms").is_some(), "{render:?}");
        } else {
            eprintln!("the adapter writes no timestamps: the card's passes untimed");
            assert!(passes.is_empty(), "{passes:?}");
            assert_eq!(render.field("gpu_ms"), None);
        }
    }

    /// A segment is a span carrying what it renders, its wait for the pack
    /// one inside it: what a host's subscriber traces.
    #[tokio::test]
    async fn a_segment_and_its_wait_for_the_pack_are_spans() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        let order: SegmentOrder = serde_json::from_value(serde_json::json!({
            "pack": "packs/never.tuilepack",
            "frames": [31, 60],
            "out": "films/a/parts/31-60.mp4",
            "pack_within_seconds": 0,
        }))
        .expect("order");
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        service.segment(&order).await.expect_err("no pack");
        let names = spans.names();
        assert!(names.iter().any(|n| n == "segment"), "{names:?}");
        assert_eq!(spans.parent("pack_wait").as_deref(), Some("segment"));
        assert_eq!(
            spans.field("segment", "out").as_deref(),
            Some("films/a/parts/31-60.mp4")
        );
        assert_eq!(spans.field("segment", "first").as_deref(), Some("31"));
        assert_eq!(spans.field("segment", "last").as_deref(), Some("60"));
    }

    #[tokio::test]
    async fn a_segment_whose_pack_never_comes_is_refused_once_its_time_is_over() {
        let dir = tempfile::tempdir().expect("dir");
        // A tile store with no layer: its catalog is all it needs.
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        let order = SegmentOrder {
            pack: "packs/never.tuilepack".into(),
            frames: (1, 2),
            out: "out.mp4".into(),
            store: Default::default(),
            rendering: RenderSpec::default(),
            extracts: Vec::new(),
            pins: None,
            context: serde_json::Value::Null,
            to_sun: None,
            pack_within_seconds: Some(0),
            key_frames: Vec::new(),
            overlay: None,
        };
        let refused = service.segment(&order).await.expect_err("no pack");
        assert!(refused.to_string().contains("did not come"), "{refused}");
    }

    /// An order that names pins has every zone they name read from its
    /// pinned archives, the pins read from the tile store by their key; a
    /// key the store does not hold fails the segment before it renders.
    #[tokio::test]
    async fn pins_named_are_read_from_the_tile_store_and_pin_their_zones() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("catalog.json"),
            br#"{"layers": [{"name": "imagery", "grid": "web-mercator", "zone_level": 4, "content_type": "image/png"}]}"#,
        )
        .expect("catalog");
        let pins = tuile_repository::Pins {
            layers: vec![tuile_repository::PinnedLayer {
                layer: "imagery".into(),
                zones: [(
                    "imagery/zones/z4/9/6".to_string(),
                    vec!["imagery/zones/z4/9/6/gone.pmtiles".to_string()],
                )]
                .into_iter()
                .collect(),
            }],
        };
        // The zone's manifest, which a reader of the zone unpinned reads.
        let zone = dir.path().join("imagery/zones/z4/9/6");
        std::fs::create_dir_all(&zone).expect("zone");
        std::fs::write(zone.join("manifest.json"), br#"{"archives": []}"#).expect("manifest");
        let key = pins.key();
        let at = dir.path().join(&key);
        std::fs::create_dir_all(at.parent().expect("parent")).expect("mkdir");
        std::fs::write(&at, pins.to_bytes()).expect("pins");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        let (generation, _) = service.generation().await.expect("generation");
        let fetched = service
            .read_pinned(&generation.sources, &key)
            .await
            .expect("read");
        assert_eq!(fetched.parts, 1, "one archive pinned");
        // The zone is read from its pinned archive alone — gone, so the
        // tile is absent — and its manifest is not read.
        use tuile_repository::TileRepository;
        let asked = generation.sources.live.so_far().reads;
        let tile = generation
            .sources
            .store
            .tiles
            .tile("imagery", 7, 77, 50)
            .await;
        assert!(matches!(tile, Ok(None)), "{tile:?}");
        assert_eq!(
            generation.sources.live.so_far().reads,
            asked,
            "no manifest read"
        );
        assert!(service
            .read_pinned(&generation.sources, "_pins/none.json")
            .await
            .is_err());
    }

    /// Two segments of one generation rendering at once each read the
    /// zones their own pins give: the second's pins, read while the first
    /// holds its own and before it reads them, neither forget nor replace
    /// the first's. The zones' manifests no longer name the pinned
    /// archives, as when the store merged them since: a segment whose pins
    /// were forgotten finds its tiles gone from the store.
    #[tokio::test]
    async fn segments_rendering_at_once_each_keep_the_zones_their_pins_give() {
        use tuile_repository::TileRepository;
        use tuile_tile_server::{catalog, Catalog, Grid, LayerDef, StoreConfig, TileStore};
        let dir = tempfile::tempdir().expect("dir");
        let disk: Arc<dyn object_store::ObjectStore> = Arc::new(
            object_store::local::LocalFileSystem::new_with_prefix(dir.path()).expect("disk"),
        );
        let layer = LayerDef {
            name: "imagery".into(),
            grid: Grid::WebMercator,
            tile_type: "png".into(),
            tile_compression: "none".into(),
            zone_level: 4,
            expiry_days: None,
            content_type: "image/png".into(),
            index: false,
            licence: None,
            attribution: None,
            derived_from: None,
        };
        catalog::write(
            disk.as_ref(),
            &Catalog {
                layers: vec![layer],
            },
        )
        .await
        .expect("catalog");
        let written = TileStore::open(disk, StoreConfig::default())
            .await
            .expect("store");
        // A in one zone, B in another.
        let (a, b) = ((7, 77, 50), (7, 120, 50));
        for ((level, x, y), said) in [(a, "A"), (b, "B")] {
            written
                .put("imagery", level, x, y, bytes::Bytes::from(said))
                .await
                .expect("put");
        }
        written.flush_all().await.expect("flush");

        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        // Each segment's pins, as its bake left them in the store.
        let pinner = tuile_repository::ArchivedTiles::open(
            tiles.clone(),
            tiles.clone(),
            Arc::new(|| 1_800_000_000),
        )
        .await
        .expect("pinner");
        let mut keys = Vec::new();
        for at in [a, b] {
            let (pinned, report) = pinner.pin("imagery", &[at]).await.expect("pin");
            assert_eq!((report.tiles, report.absent), (1, 0));
            let pins = tuile_repository::Pins {
                layers: vec![pinned],
            };
            let key = pins.key();
            let file = dir.path().join(&key);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(&file, pins.to_bytes()).expect("pins");
            keys.push(key);
        }
        // The store moves on: neither zone's manifest names its archive.
        for zone in ["imagery/zones/z4/9/6", "imagery/zones/z4/15/6"] {
            std::fs::write(
                dir.path().join(zone).join("manifest.json"),
                br#"{"archives": []}"#,
            )
            .expect("manifest");
        }
        let limits = Limits {
            renders_at_once: 2,
            ..Limits::default()
        };
        let service = Service::new(runs, tiles, dir.path().join("cache"), limits);
        let (generation, _) = service.generation().await.expect("generation");
        let said = |tile: Result<Option<tuile_repository::Tile>, _>| match tile {
            Ok(Some(tile)) => String::from_utf8_lossy(&tile.bytes).into_owned(),
            Ok(None) => "absent".to_string(),
            Err(e) => format!("error: {e}"),
        };

        // Segment A has fetched and holds its zones.
        let first = generation.sources.view();
        first.store.tiles.forget_manifests();
        service
            .read_pinned(&first, &keys[0])
            .await
            .expect("A's pins");
        assert_eq!(
            said(first.store.tiles.tile("imagery", a.0, a.1, a.2).await),
            "A"
        );
        // Segment B fetches beside it, as its own segment begins.
        let second = generation.sources.view();
        second.store.tiles.forget_manifests();
        service
            .read_pinned(&second, &keys[1])
            .await
            .expect("B's pins");
        // A reads on: its zones are still its own.
        assert_eq!(
            said(first.store.tiles.tile("imagery", a.0, a.1, a.2).await),
            "A",
            "the first segment's tiles, after the second's fetch"
        );
        assert_eq!(
            said(second.store.tiles.tile("imagery", b.0, b.1, b.2).await),
            "B"
        );
        // And neither reads from the other's pins.
        assert_eq!(
            said(first.store.tiles.tile("imagery", b.0, b.1, b.2).await),
            "absent"
        );
        assert_eq!(
            said(second.store.tiles.tile("imagery", a.0, a.1, a.2).await),
            "absent"
        );
    }

    /// A service, its run store and a render of two segments in its
    /// mezzanine store, their receipts in the run store, and the order that
    /// delivers it as it is.
    async fn a_render_to_compress(
        dir: &Path,
    ) -> (
        Service,
        Arc<ObjectRunStore>,
        tuile_farm::compress::CompressOrder,
    ) {
        use tuile_farm::assemble::{Receipt, RunKeys};
        std::fs::create_dir_all(dir).expect("dir");
        std::fs::write(dir.join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let tuning = tuile_farm::Tuning::default;
        let runs = Arc::new(ObjectRunStore::local(&dir.join("runs"), tuning()).expect("store"));
        let mezzanine =
            Arc::new(ObjectRunStore::local(&dir.join("mezz"), tuning()).expect("store"));
        let tiles: Arc<dyn tuile_repository::Objects> =
            Arc::new(ObjectRunStore::local(dir, tuning()).expect("store"));
        let mut service = Service::new(runs.clone(), tiles, dir.join("cache"), Limits::default());
        service.mezzanine = Some(mezzanine.clone());
        let keys = RunKeys::new("1557732/20261020T1000Z-ab12", "video-9-run");
        let scratch = dir.join("scratch");
        std::fs::create_dir_all(&scratch).expect("scratch");
        for (task, first, last) in [(0u32, 1u64, 3u64), (1, 4, 5)] {
            let segment = scratch.join(format!("{task}.mp4"));
            let entry =
                tuile_mp4::film::avc1(64, 48, &[0x67, 0x64, 0, 0x28], &[0x68]).expect("entry");
            let mut w = tuile_mp4::film::FilmWriter::create(&segment, entry, 30).expect("writer");
            for i in 0..(last + 1 - first) {
                w.push(&[0, 0, 0, 2, 0x65, i as u8], i == 0, i)
                    .expect("push");
            }
            w.finish().expect("finish");
            mezzanine
                .put(&segment, &keys.segment(u64::from(task)))
                .await
                .expect("segment");
            let receipt = scratch.join(format!("{task}.json"));
            let r = Receipt {
                task,
                first,
                last,
                segments: vec![u64::from(task)],
            };
            std::fs::write(&receipt, serde_json::to_vec(&r).expect("json")).expect("receipt");
            runs.put(&receipt, &keys.receipt(task))
                .await
                .expect("receipt");
        }
        let order: tuile_farm::compress::CompressOrder =
            serde_json::from_value(serde_json::json!({
                "run": "1557732/20261020T1000Z-ab12", "render_id": "video-9-run", "chunks": 2,
                "fps": 30.0, "segments": "mezzanine", "delivery": {"kind": "copy"},
            }))
            .expect("order");
        (service, runs, order)
    }

    /// A film's final stage on the service: its receipts read from the run
    /// store, its segments from the mezzanine store, joined, delivered under
    /// the run as the order says — every frame there — and a render whose
    /// receipts are not all in refused.
    #[tokio::test]
    async fn a_film_is_compressed_from_its_mezzanine_into_the_run_store() {
        use tuile_farm::compress::{CompressOrder, Delivery, Store};
        let dir = tempfile::tempdir().expect("dir");
        let (service, runs, order) = a_render_to_compress(dir.path()).await;
        assert_eq!(order.segments, Store::Mezzanine);
        let spans = Spans::default();
        let traced = tracing::subscriber::set_default(spans.subscriber());
        let done = service.compress(&order).await.expect("compressed");
        drop(traced);
        let names = spans.names();
        for step in ["compress", "gather", "encode", "upload"] {
            assert!(names.iter().any(|n| n == step), "no {step} span: {names:?}");
        }
        assert_eq!(
            spans.field("compress", "run").as_deref(),
            Some("1557732/20261020T1000Z-ab12")
        );
        assert_eq!(done.key, "1557732/20261020T1000Z-ab12/films/copy-v1.mp4");
        assert_eq!(done.frames, 5);
        assert!(runs.exists(&done.key).await.expect("exists"));
        let refused = service
            .compress(&CompressOrder {
                chunks: 3,
                delivery: Delivery::Copy,
                ..order
            })
            .await
            .expect_err("a chunk missing");
        assert!(refused.to_string().contains("not all in"), "{refused}");
    }

    /// A composite on the service, whatever its machine: traced under its
    /// render, refused before any decode for frames not all rendered yet,
    /// and for a layer absent from the run store once the range is in.
    #[tokio::test]
    async fn a_composite_is_refused_for_frames_not_rendered_or_a_layer_absent() {
        use tuile_farm::composite::CompositeOrder;
        let dir = tempfile::tempdir().expect("dir");
        let (service, _runs, _) = a_render_to_compress(dir.path()).await;
        let order: CompositeOrder = serde_json::from_value(serde_json::json!({
            "run": "1557732/20261020T1000Z-ab12", "render_id": "video-9-run",
            "segments": "mezzanine", "fps": 30.0, "first": 4, "last": 7,
            "layer": {"kind": "still", "key": "1557732/20261020T1000Z-ab12/media/0.png"},
            "codec": "mezzanine", "out": "1557732/20261020T1000Z-ab12/pieces/0.mp4",
        }))
        .expect("order");
        let spans = Spans::default();
        let traced = tracing::subscriber::set_default(spans.subscriber());
        let refused = service.composite(&order).await.expect_err("frames 6, 7");
        drop(traced);
        assert!(
            refused.to_string().contains("not all rendered yet"),
            "{refused}"
        );
        assert_eq!(
            spans.field("composite", "render_id").as_deref(),
            Some("video-9-run")
        );
        let refused = service
            .composite(&CompositeOrder { last: 5, ..order })
            .await
            .expect_err("no layer");
        assert!(refused.to_string().contains("media/0.png"), "{refused}");
    }

    /// A film's whole path on the service, on the Mac's own decoder and
    /// encoder: two segments rendered with key frames where a still is to
    /// go, the still laid over frames 21..=50 (across both) and its piece
    /// put beside them, then the film joined by a host that puts the piece
    /// in the range's place, and delivered — every frame there. A
    /// composite of frames not all rendered yet is refused.
    #[cfg(all(target_os = "macos", feature = "videotoolbox"))]
    #[tokio::test]
    async fn a_still_is_composited_beside_the_segments_and_joined_in_by_the_host() {
        use tuile_farm::assemble::{Receipt, RunKeys};
        use tuile_farm::composite::CompositeOrder;
        use tuile_farm::compress::{CompressOrder, Store};
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let tuning = tuile_farm::Tuning::default;
        let runs =
            Arc::new(ObjectRunStore::local(&dir.path().join("runs"), tuning()).expect("store"));
        let mezzanine =
            Arc::new(ObjectRunStore::local(&dir.path().join("mezz"), tuning()).expect("store"));
        let tiles: Arc<dyn tuile_repository::Objects> =
            Arc::new(ObjectRunStore::local(dir.path(), tuning()).expect("store"));
        let mut service = Service::new(
            runs.clone(),
            tiles,
            dir.path().join("cache"),
            Limits::default(),
        );
        service.mezzanine = Some(mezzanine.clone());
        let keys = RunKeys::new("1/20261114T1000Z-ab12", "video-1-run");
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).expect("scratch");
        let (w, h) = (192usize, 108usize);
        let key_frames = [21u32, 51];
        for (task, first, last) in [(0u32, 1u32, 40u32), (1, 41, 75)] {
            let segment = scratch.join(format!("{task}.mp4"));
            let mut sink = crate::setup::film_sink_with_keys(
                segment.to_string_lossy().into_owned(),
                0,
                Some("mezzanine"),
                keys_within(&key_frames, (first, last)),
            )
            .expect("sink");
            sink.open(w as u32, h as u32, 30).expect("open");
            for f in first..=last {
                let mut i420 = vec![(40 + f) as u8; w * h];
                i420.extend(std::iter::repeat_n(128u8, w * h / 2));
                sink.picture(f - first, f - first, &[], &i420)
                    .expect("picture");
            }
            sink.close().expect("close");
            mezzanine
                .put(&segment, &keys.segment(u64::from(task)))
                .await
                .expect("segment");
            let receipt = scratch.join(format!("{task}.json"));
            let r = Receipt {
                task,
                first: u64::from(first),
                last: u64::from(last),
                segments: vec![u64::from(task)],
            };
            std::fs::write(&receipt, serde_json::to_vec(&r).expect("json")).expect("receipt");
            runs.put(&receipt, &keys.receipt(task))
                .await
                .expect("receipt");
        }
        let still = scratch.join("still.png");
        image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]))
            .save(&still)
            .expect("still");
        runs.put(&still, "1/20261114T1000Z-ab12/media/0.png")
            .await
            .expect("still");
        let order: CompositeOrder = serde_json::from_value(serde_json::json!({
            "run": "1/20261114T1000Z-ab12", "render_id": "video-1-run",
            "segments": "mezzanine", "fps": 30.0, "first": 21, "last": 50,
            "layer": {"kind": "still", "key": "1/20261114T1000Z-ab12/media/0.png"},
            "fade_seconds": 0.2, "zoom": [1.0, 1.08], "codec": "mezzanine",
            "out": "1/20261114T1000Z-ab12/pieces/0.mp4",
        }))
        .expect("order");
        assert_eq!(order.key_frames().map(|f| f as u32), key_frames);
        let done = service.composite(&order).await.expect("composited");
        assert_eq!((done.frames, done.key.as_str()), (30, order.out.as_str()));
        assert!(mezzanine.exists(&order.out).await.expect("exists"));
        // The host fetches the piece from beside the segments and joins it
        // in the range's place: frames 1..=20 of the first segment, the
        // piece, frames 51..=75 of the second.
        let piece = scratch.join("piece.mp4");
        service
            .store(Store::Mezzanine)
            .get(&order.out, &piece)
            .await
            .expect("piece");
        let compress: CompressOrder = serde_json::from_value(serde_json::json!({
            "run": "1/20261114T1000Z-ab12", "render_id": "video-1-run", "chunks": 2,
            "fps": 30.0, "segments": "mezzanine", "delivery": {"kind": "copy"},
        }))
        .expect("order");
        assert_eq!(compress.segments, Store::Mezzanine);
        let film = service
            .compress_joined_by(
                &compress,
                Box::new(move |segments, first, film| {
                    assert_eq!(first, 1);
                    tuile_farm::concat::join_pieces(
                        &[
                            tuile_mp4::film::Piece::cut(&segments[0], 0..20),
                            tuile_mp4::film::Piece::whole(&piece),
                            tuile_mp4::film::Piece::cut(&segments[1], 10..35),
                        ],
                        film,
                        true,
                    )
                }),
            )
            .await
            .expect("compressed");
        assert_eq!(film.frames, 75);
        // The delivered film: the render's grey outside the range, the
        // still's red in its middle.
        let delivered = scratch.join("delivered.mp4");
        runs.get(&film.key, &delivered).await.expect("film");
        let mut file = std::fs::File::open(&delivered).expect("film");
        let track = tuile_mp4::film::read_track(&mut file)
            .expect("read")
            .expect("track");
        let mut cr = Vec::new();
        crate::decode::pictures(&delivered, track, 0, |p| {
            cr.push(p.i420[w * h + w * h / 4 + (h / 4) * (w / 2) + w / 4]);
            Ok(())
        })
        .expect("decoded");
        assert_eq!(cr.len(), 75);
        assert!(
            (cr[9] as i32 - 128).abs() < 4 && (cr[60] as i32 - 128).abs() < 4,
            "{cr:?}"
        );
        assert!(cr[35] > 200, "the still's red at frame 36: {cr:?}");
        let refused = service
            .composite(&CompositeOrder {
                first: 60,
                last: 80,
                out: "1/20261114T1000Z-ab12/pieces/1.mp4".into(),
                ..order.clone()
            })
            .await
            .expect_err("not rendered");
        assert!(
            refused.to_string().contains("not all rendered yet"),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn the_card_admits_as_many_renders_at_once_as_the_limits_say_and_no_more() {
        let dir = tempfile::tempdir().expect("dir");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let limits = Limits {
            renders_at_once: 4,
            ..Limits::default()
        };
        let service = Service::new(runs, tiles, dir.path().join("cache"), limits);
        let soon = Duration::from_millis(50);

        let mut held = Vec::new();
        for n in 1..=4 {
            let permit = tokio::time::timeout(soon, service.card())
                .await
                .unwrap_or_else(|_| panic!("render {n} of 4 waited for the card"))
                .expect("card");
            held.push(permit);
        }
        assert!(
            tokio::time::timeout(soon, service.card()).await.is_err(),
            "a fifth render waits its turn"
        );

        // One ends: the next one in goes at once.
        held.pop();
        let _next = tokio::time::timeout(soon, service.card())
            .await
            .expect("the place one freed is taken")
            .expect("card");
    }

    #[tokio::test]
    async fn a_generation_is_kept_until_its_caches_pass_their_budget_or_their_age() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let limits = Limits {
            cache_bytes: 1 << 20,
            ..Limits::default()
        };
        let service = Service::new(runs, tiles, dir.path().join("cache"), limits);
        let (first, kept) = service.generation().await.expect("first");
        assert!(!kept, "the first is opened");
        let (again, kept) = service.generation().await.expect("again");
        assert!(
            Arc::ptr_eq(&first, &again) && kept,
            "a generation under its budget is kept"
        );

        // Past its budget: the next segment begins in another, and the old
        // directory goes with the last segment that holds it.
        std::fs::write(first.dir.path().join("big"), vec![0u8; 2 << 20]).expect("fill");
        let (other, kept) = service.generation().await.expect("other");
        assert!(
            !Arc::ptr_eq(&first, &other) && !kept,
            "a generation past its budget is let go"
        );
        let old = first.dir.path().to_path_buf();
        drop((first, again));
        assert!(!old.exists(), "its caches go with it");

        assert!(!other.spent(&limits));
        assert!(other.spent(&Limits {
            generation_age: Duration::ZERO,
            ..limits
        }));
    }

    /// A host's order for its overlays: its own type, its own fields.
    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Trail {
        run: String,
        chunk: u32,
    }

    /// Remembers every order it is handed; refuses the chunk numbered 0.
    #[derive(Default)]
    struct Trails(std::sync::Mutex<Vec<(Trail, (u32, u32))>>);

    #[async_trait::async_trait]
    impl OverlayFactory for Arc<Trails> {
        type Order = Trail;

        async fn overlays(
            &self,
            order: &Trail,
            segment: &SegmentContext<'_>,
        ) -> Result<Box<dyn Overlays + Send>, Error> {
            self.0
                .lock()
                .expect("lock")
                .push((order.clone(), segment.frames));
            if order.chunk == 0 {
                return Err("no chunk 0".into());
            }
            Ok(Box::new(()))
        }
    }

    #[test]
    fn a_hosts_overlay_order_is_read_into_its_own_type_and_nothing_else() {
        let order: SegmentOrder<Trail> = serde_json::from_str(
            r#"{"pack": "p", "frames": [1, 2], "out": "o",
                "overlay": {"run": "r/1", "chunk": 3}}"#,
        )
        .expect("an order");
        assert_eq!(
            order.overlay,
            Some(Trail {
                run: "r/1".into(),
                chunk: 3
            })
        );
        // A field the host's type does not know is refused, inside its
        // order as beside it…
        for refused in [
            r#"{"pack": "p", "frames": [1, 2], "out": "o", "overlay": {"run": "r", "chunk": 3, "chunck": 4}}"#,
            r#"{"pack": "p", "frames": [1, 2], "out": "o", "overlay": {"run": "r"}}"#,
            r#"{"pack": "p", "frames": [1, 2], "out": "o", "overlay": {"run": "r", "chunk": 3}, "overlays": 1}"#,
        ] {
            assert!(
                serde_json::from_str::<SegmentOrder<Trail>>(refused).is_err(),
                "{refused}"
            );
        }
        // …and an order with none has none.
        let bare: SegmentOrder<Trail> =
            serde_json::from_str(r#"{"pack": "p", "frames": [1, 2], "out": "o"}"#).expect("bare");
        assert_eq!(bare.overlay, None);
        // The stock service's order says nothing, and takes nothing.
        let stock: SegmentOrder =
            serde_json::from_str(r#"{"pack": "p", "frames": [1, 2], "out": "o", "overlay": {}}"#)
                .expect("stock");
        assert_eq!(stock.overlay, Some(NoOrder {}));
        assert!(serde_json::from_str::<SegmentOrder>(
            r#"{"pack": "p", "frames": [1, 2], "out": "o", "overlay": {"run": "r"}}"#
        )
        .is_err());
        // What goes out comes back.
        let again: SegmentOrder<Trail> =
            serde_json::from_str(&serde_json::to_string(&order).expect("json")).expect("again");
        assert_eq!(again, order);
    }

    #[tokio::test]
    async fn a_segment_hands_its_overlay_order_to_the_hosts_factory_before_it_waits() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let trails = Arc::new(Trails::default());
        let service = Service::with_overlays(
            runs,
            tiles,
            dir.path().join("cache"),
            Limits::default(),
            trails.clone(),
        );
        let order = |chunk| -> SegmentOrder<Trail> {
            serde_json::from_value(serde_json::json!({
                "pack": "packs/never.tuilepack",
                "frames": [31, 60],
                "out": "out.mp4",
                "pack_within_seconds": 0,
                "overlay": {"run": "r/1", "chunk": chunk},
            }))
            .expect("order")
        };
        // Made, then the pack waited for.
        let late = service.segment(&order(2)).await.expect_err("no pack");
        assert!(late.to_string().contains("did not come"), "{late}");
        // An order the host cannot draw fails the segment, by the host's word.
        let refused = service.segment(&order(0)).await.expect_err("refused");
        assert!(refused.to_string().contains("no chunk 0"), "{refused}");
        // A segment with no overlay order does not call the factory.
        let mut none = order(5);
        none.overlay = None;
        service.segment(&none).await.expect_err("no pack");
        let asked = trails.0.lock().expect("lock").clone();
        let trail = |chunk| Trail {
            run: "r/1".into(),
            chunk,
        };
        assert_eq!(asked, vec![(trail(2), (31, 60)), (trail(0), (31, 60))]);
    }

    struct Heard(tokio::sync::mpsc::UnboundedSender<(serde_json::Value, Result<u64, String>)>);

    #[async_trait::async_trait]
    impl Notify for Heard {
        async fn segment_done(&self, order: &SegmentOrder, outcome: Result<&SegmentDone, String>) {
            let _ = self
                .0
                .send((order.context.clone(), outcome.map(|d| d.frames)));
        }
    }

    #[tokio::test]
    async fn a_segment_accepted_in_the_background_says_how_it_ended_with_its_context() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Arc::new(Service::new(
            runs,
            tiles,
            dir.path().join("cache"),
            Limits::default(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let order: SegmentOrder = serde_json::from_value(serde_json::json!({
            "pack": "packs/never.tuilepack",
            "frames": [1, 2],
            "out": "out.mp4",
            "pack_within_seconds": 0,
            "context": {"workflow": "film-1", "chunk": 3},
        }))
        .expect("order");
        service.accept(order, Arc::new(Heard(tx)));
        let (context, outcome) = rx.recv().await.expect("told");
        assert_eq!(
            context,
            serde_json::json!({"workflow": "film-1", "chunk": 3})
        );
        assert!(outcome.expect_err("no pack").contains("did not come"));
    }

    /// A segment whose pack is there but cannot be read: its wait for the
    /// pack and its plan are steps inside it, and nothing past the plan
    /// opened.
    #[tokio::test]
    async fn a_segments_steps_are_spans_inside_it() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        std::fs::create_dir_all(dir.path().join("packs")).expect("packs");
        std::fs::write(dir.path().join("packs/torn.tuilepack"), b"not a pack").expect("pack");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        let order: SegmentOrder = serde_json::from_value(serde_json::json!({
            "pack": "packs/torn.tuilepack",
            "frames": [1, 30],
            "out": "films/a/parts/1-30.mp4",
            "pack_within_seconds": 0,
        }))
        .expect("order");
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        service.segment(&order).await.expect_err("a torn pack");
        assert_eq!(spans.parent("segment"), None);
        for step in ["pack_wait", "plan"] {
            assert_eq!(
                spans.parent(step).as_deref(),
                Some("segment"),
                "{step}: {:?}",
                spans.names()
            );
        }
        for later in ["fetch_tiles", "card_wait", "render", "upload"] {
            assert!(spans.span(later).is_none(), "{later}: {:?}", spans.names());
        }
    }

    /// A render's steps, summed over its frames, are fields of its span in
    /// milliseconds: what a trace shows of the frames without a span each.
    /// So are the card's time on its passes and the encoder's on its own
    /// thread, and what the encoder was.
    #[test]
    fn a_renders_steps_are_summed_on_its_span() {
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        let span = render_span();
        let opening = Timings {
            read_terrain: 100.0,
            readback: 40.0,
            sink: 2.0,
            draw: 5.0,
            advance: 3.0,
            overlays: 4.0,
            ..Timings::default()
        };
        let timings = Timings {
            read_imagery: 50.0,
            readback: 960.0,
            sink: 18.0,
            draw: 95.0,
            mesh: 7.0,
            advance: 27.0,
            overlays: 116.0,
            ..Timings::default()
        };
        let pass = |seconds, count| tuile_film_gpu::PassTime { seconds, count };
        let done = crate::render::Done {
            frames: 30,
            setup_seconds: 1.25,
            opening,
            timings,
            tiles_from_store: 12,
            gpu: [
                ("visibility".to_string(), pass(0.25, 30)),
                ("resolve".to_string(), pass(0.5, 30)),
            ]
            .into(),
            ..Default::default()
        };
        let spent = [("encoding AV1, on its own thread".to_string(), 2.5)];
        record_steps(&span, &done, &spent);
        let field = |name: &str| spans.field("render", name);
        assert_eq!(field("frames").as_deref(), Some("30"));
        assert_eq!(field("setup_ms").as_deref(), Some("1250"));
        assert_eq!(field("read_ms").as_deref(), Some("150"));
        assert_eq!(field("build_ms").as_deref(), Some("7"));
        assert_eq!(field("draw_ms").as_deref(), Some("100"));
        assert_eq!(field("readback_ms").as_deref(), Some("1000"));
        assert_eq!(field("sink_ms").as_deref(), Some("20"));
        assert_eq!(field("tiles_from_store").as_deref(), Some("12"));
        assert_eq!(field("advance_ms").as_deref(), Some("30"));
        assert_eq!(field("overlays_ms").as_deref(), Some("120"));
        assert_eq!(field("gpu_ms").as_deref(), Some("750"));
        assert_eq!(field("encode_ms").as_deref(), Some("2500"));
        assert_eq!(
            field("encoder").as_deref(),
            Some("\"encoding AV1, on its own thread\"")
        );
    }

    /// A render that knows nothing of the card's clock nor of an encoder's
    /// thread leaves those fields unsaid, never at zero.
    #[test]
    fn a_render_without_the_cards_clock_or_an_encoders_thread_leaves_them_unsaid() {
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        let span = render_span();
        let done = crate::render::Done {
            frames: 2,
            ..Default::default()
        };
        record_steps(&span, &done, &[]);
        let field = |name: &str| spans.field("render", name);
        assert_eq!(field("frames").as_deref(), Some("2"));
        for unsaid in ["gpu_ms", "encode_ms", "encoder"] {
            assert_eq!(field(unsaid), None, "{unsaid}");
        }
    }

    /// The encoder's own thread works in an `encode` span inside the span
    /// the sink was opened in — a segment's `render` — entered there, not on
    /// the thread that opened it.
    #[test]
    fn an_encoders_thread_works_in_an_encode_span_inside_the_render() {
        use crate::sink::Sink;
        let dir = tempfile::tempdir().expect("dir");
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        let render = tracing::info_span!("render");
        let mut film = crate::sink::Av1Film::at(dir.path().join("film.mp4"), 1_000_000);
        render.in_scope(|| {
            film.open(64, 64, 30).expect("open");
            let i420 = vec![128u8; 64 * 64 + 2 * 32 * 32];
            film.picture(0, 0, &[], &i420).expect("picture");
            film.close().expect("close");
        });
        let encode = spans.span("encode").expect("an encode span");
        assert_eq!(encode.parent.as_deref(), Some("render"));
        assert!(encode.entered_elsewhere, "{encode:?}");
    }

    /// A segment accepted in the background is traced under the span it
    /// was accepted in: the request's, whose trace it continues.
    #[tokio::test]
    async fn a_segment_accepted_in_the_background_is_under_the_request() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let service = Arc::new(Service::new(
            runs,
            tiles,
            dir.path().join("cache"),
            Limits::default(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let order: SegmentOrder = serde_json::from_value(serde_json::json!({
            "pack": "packs/never.tuilepack",
            "frames": [1, 2],
            "out": "out.mp4",
            "pack_within_seconds": 0,
        }))
        .expect("order");
        let spans = Spans::default();
        let _default = tracing::subscriber::set_default(spans.subscriber());
        tracing::info_span!("request").in_scope(|| service.accept(order, Arc::new(Heard(tx))));
        let (_, outcome) = rx.recv().await.expect("told");
        assert!(outcome.is_err(), "no pack");
        assert_eq!(
            spans.parent("segment").as_deref(),
            Some("request"),
            "{:?}",
            spans.names()
        );
    }

    /// `router` served on a port of this machine: its address.
    async fn served(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let at = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move { axum::serve(listener, router).await.expect("served") });
        at
    }

    /// `order` posted to `url`, asking for lines when `lines`: the
    /// answer's status, content type and every line as it came, with when
    /// it came — or its body, whole, as one line.
    async fn asked(
        url: &str,
        order: &impl serde::Serialize,
        lines: bool,
    ) -> (u16, String, Vec<(Duration, String)>) {
        let mut request = reqwest::Client::new()
            .post(url)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(order).expect("an order"));
        if lines {
            request = request.header("accept", NDJSON);
        }
        let began = Instant::now();
        let mut answer = request.send().await.expect("answered");
        let status = answer.status().as_u16();
        let kind = answer
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let (mut got, mut pending) = (Vec::new(), Vec::new());
        while let Some(chunk) = answer.chunk().await.expect("a chunk") {
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line = String::from_utf8(pending.drain(..=end).collect()).expect("utf-8");
                got.push((began.elapsed(), line.trim_end().to_string()));
            }
        }
        if !pending.is_empty() {
            got.push((began.elapsed(), String::from_utf8(pending).expect("utf-8")));
        }
        (status, kind, got)
    }

    /// A final stage asked in lines says each step as it begins — the
    /// segments' bytes as they come in, the encode with the frames it has,
    /// the upload — then the answer a plain request gets; a plain request
    /// is answered as it always was.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_final_stage_asked_in_lines_says_its_steps_then_its_answer() {
        let dir = tempfile::tempdir().expect("dir");
        let (service, _, order) = a_render_to_compress(dir.path()).await;
        let at = served(router(Arc::new(service), None)).await;
        let url = format!("{at}/compress");

        let (status, kind, plain) = asked(&url, &order, false).await;
        assert_eq!((status, kind.as_str()), (200, "application/json"));
        let plain: tuile_farm::compress::CompressDone =
            serde_json::from_str(&plain[0].1).expect("the answer, whole");
        assert_eq!(plain.frames, 5);

        let (status, kind, lines) = asked(&url, &order, true).await;
        assert_eq!((status, kind.as_str()), (200, NDJSON));
        let lines: Vec<Line<tuile_farm::compress::CompressDone>> = lines
            .iter()
            .map(|(_, l)| serde_json::from_str(l).expect("a line"))
            .collect();
        let reports: Vec<tuile_farm::progress::Report> = lines
            .iter()
            .filter_map(|l| match l {
                Line::Progress(r) => Some(*r),
                _ => None,
            })
            .collect();
        assert!(!reports.is_empty(), "progress said: {lines:?}");
        assert!(
            reports.iter().all(|r| !r.waiting || r.step.is_wait()),
            "only a wait is said waiting: {reports:?}"
        );
        let Some(Line::Done { output }) = lines.last() else {
            panic!("the answer last: {lines:?}")
        };
        assert_eq!(
            (output.key.as_str(), output.frames),
            (plain.key.as_str(), 5)
        );
        // What the work told: the segments' bytes as they came in, the
        // film's frames for its encode, the delivered film's bytes put.
        let again = dir.path().join("again");
        let (service, _, order) = a_render_to_compress(&again).await;
        let segment_bytes: u64 = {
            use tuile_farm::RunStore;
            let mezzanine = service.mezzanine.clone().expect("a mezzanine");
            let listed = mezzanine
                .list("1557732/20261020T1000Z-ab12")
                .await
                .expect("list");
            assert_eq!(listed.len(), 2, "two segments: {listed:?}");
            listed.iter().map(|e| e.size).sum()
        };
        let progress = Progress::new();
        let done = service
            .compress_watched(&order, &progress)
            .await
            .expect("compressed");
        let told = progress.report();
        assert_eq!(told.step, Step::Upload, "{told:?}");
        assert_eq!(told.of, 5, "the encode has the film's frames: {told:?}");
        assert_eq!(
            told.bytes,
            segment_bytes + done.bytes,
            "the segments' bytes and the film's told: {told:?}"
        );
    }

    /// A segment asked in lines says it waits for its pack — again and
    /// again while it does — then why it failed; asked plainly, it is
    /// refused as it always was.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_segment_asked_in_lines_says_it_waits_for_its_pack_then_why_it_failed() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("catalog.json"), br#"{"layers": []}"#).expect("catalog");
        let runs = Arc::new(
            ObjectRunStore::local(dir.path(), tuile_farm::Tuning::default()).expect("store"),
        );
        let tiles: Arc<dyn tuile_repository::Objects> = runs.clone();
        let mut service = Service::new(runs, tiles, dir.path().join("cache"), Limits::default());
        service.cadence = Cadence {
            line_every: Duration::from_millis(20),
            waiting_every: Duration::from_millis(300),
        };
        let at = served(router(Arc::new(service), None)).await;
        let url = format!("{at}/segments");
        let order = serde_json::json!({
            "pack": "packs/never.tuilepack", "frames": [1, 2], "out": "out.mp4",
            "pack_within_seconds": 3,
        });

        let (status, _, lines) = asked(&url, &order, true).await;
        assert_eq!(status, 200);
        let lines: Vec<(Duration, Line<SegmentDone>)> = lines
            .iter()
            .map(|(at, l)| (*at, serde_json::from_str(l).expect("a line")))
            .collect();
        let waits: Vec<Duration> = lines
            .iter()
            .filter(
                |(_, l)| matches!(l, Line::Progress(r) if r.step == Step::PackWait && r.waiting),
            )
            .map(|(at, _)| *at)
            .collect();
        assert!(
            waits.len() >= 6,
            "a 3 s wait said every 300 ms: {} lines",
            waits.len()
        );
        assert!(
            waits
                .windows(2)
                .all(|w| w[1] - w[0] < Duration::from_millis(1000)),
            "never silent while it waits: {waits:?}"
        );
        match lines.last() {
            Some((_, Line::Failed { failure })) => {
                assert!(failure.message.contains("did not come"), "{failure:?}")
            }
            other => panic!("its failure last: {other:?}"),
        }

        let (status, _, plain) = asked(&url, &order, false).await;
        assert_eq!(status, 500);
        assert!(plain[0].1.contains("did not come"), "{plain:?}");
    }
}
