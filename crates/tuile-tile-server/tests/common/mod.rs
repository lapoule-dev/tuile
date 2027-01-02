// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use object_store::memory::InMemory;
use object_store::ObjectStore;
use tuile_tile_server::{Clock, Compression, Grid, Layer, StoreConfig, TileStore, TileType};

pub const IMAGERY: &str = "imagery";
pub const TERRAIN: &str = "terrain";

/// The imagery layer's zone level, and the terrain layer's.
pub const ZONE_LEVEL: u8 = 10;
pub const TERRAIN_ZONE_LEVEL: u8 = 9;
/// The level most tests write at, a few levels below the zone level.
pub const LEVEL: u8 = 14;
/// Tiles per side of one zone at [`LEVEL`].
pub const ZONE_SIDE: u32 = 1 << (LEVEL - ZONE_LEVEL);
/// The zone the tests write into (any would do; this one is over the Pyrenees).
pub const ZONE_X: u32 = 522;
pub const ZONE_Y: u32 = 373;
/// Its first tile at [`LEVEL`].
pub const X0: u32 = ZONE_X * ZONE_SIDE;
pub const Y0: u32 = ZONE_Y * ZONE_SIDE;

pub fn zone() -> tuile_tile_server::Zone {
    tuile_tile_server::Zone::Cell {
        x: ZONE_X,
        y: ZONE_Y,
    }
}

/// The `i`-th tile of the test zone at [`LEVEL`], row by row, wrapping.
pub fn in_zone(i: u32) -> (u32, u32) {
    (X0 + i % ZONE_SIDE, Y0 + (i / ZONE_SIDE) % ZONE_SIDE)
}

pub const fn days(n: u64) -> Duration {
    Duration::from_secs(n * 86_400)
}

/// The imagery layer's lifetime.
pub const IMAGERY_EXPIRY: Duration = days(90);

/// A picture a source answers with where it has no imagery, as two were
/// found stored in real archives: a pale square with an icon on it, and a
/// uniform black square. Their exact bytes, because that is all a store's
/// index has of a tile it has not read.
pub const PLACEHOLDER: &[u8] =
    include_bytes!("../../../tuile-core/tests/fixtures/no-imagery/placeholder.png");
pub const BLACK: &[u8] = include_bytes!("../../../tuile-core/tests/fixtures/no-imagery/black.jpg");

/// What the tests' source declares it answers where it has no imagery.
///
/// A host declares this of its sources when it opens a store; these tests
/// are such a host. Nothing in the store knows whose pictures they are.
pub fn declared_no_imagery() -> tuile_core::empty_imagery::NoImagery {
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

/// An expiring Web Mercator layer, zones at z10.
pub fn imagery() -> Layer {
    Layer {
        name: IMAGERY.into(),
        grid: Grid::WebMercator,
        tile_type: TileType::Jpeg,
        tile_compression: Compression::None,
        zone_level: ZONE_LEVEL,
        expiry: Some(IMAGERY_EXPIRY),
        content_type: "image/jpeg".into(),
        index: false,
        no_imagery: declared_no_imagery(),
    }
}

/// A durable geographic layer, zones at level 9.
pub fn terrain() -> Layer {
    Layer {
        name: TERRAIN.into(),
        grid: Grid::Geographic,
        tile_type: TileType::Unknown,
        tile_compression: Compression::Gzip,
        zone_level: TERRAIN_ZONE_LEVEL,
        expiry: None,
        content_type: "application/vnd.quantized-mesh".into(),
        index: false,
        no_imagery: declared_no_imagery(),
    }
}

/// 2026-09-15T00:00:00Z: mid-month, so a month later is another epoch.
pub const START: u64 = 1_789_430_400;

/// The real wall clock, in seconds: what the in-memory object store dates
/// its objects by.
pub fn wall_clock_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the wall clock is past the epoch")
        .as_secs()
}

/// A clock the test moves by hand, from [`START`].
#[derive(Clone)]
pub struct TestClock(pub Arc<AtomicU64>);

impl TestClock {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(START)))
    }
    /// A clock starting at the real wall clock, for a test that has to
    /// compare the store's clock with the dates the in-memory object store
    /// writes: it dates an object by the wall clock, and nothing can move
    /// those. Such a test cannot start at [`START`] — reaching the real
    /// clock from there carries every archive past an expiring layer's
    /// lifetime, and the epoch of a tile written at [`START`] outlives it
    /// by a fixed date rather than by anything the test does.
    pub fn at_wall_clock() -> Self {
        Self(Arc::new(AtomicU64::new(wall_clock_secs())))
    }
    pub fn clock(&self) -> Clock {
        let t = self.0.clone();
        Arc::new(move || UNIX_EPOCH + Duration::from_secs(t.load(Ordering::SeqCst)))
    }
    pub fn advance(&self, d: Duration) {
        self.0.fetch_add(d.as_secs(), Ordering::SeqCst);
    }
    pub fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}

/// Settings that make every publication visible at once and never flush on
/// their own, so a test decides when things happen. (Nothing compacts on its
/// own either way: only `compact*` calls do.) Graces keep their defaults.
pub fn eager() -> StoreConfig {
    StoreConfig {
        flush_bytes: usize::MAX,
        max_buffered_bytes: usize::MAX,
        flush_age: Duration::MAX,
        manifest_ttl: Duration::ZERO,
        manifest_max_stale: Duration::ZERO,
        // Many writers on one zone in the tests: let them all get through.
        publish_attempts: 1000,
        no_imagery: declared_no_imagery(),
        ..StoreConfig::default()
    }
}

pub fn memory() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

pub fn store_on(objects: Arc<dyn ObjectStore>, clock: &TestClock, cfg: StoreConfig) -> TileStore {
    TileStore::with_clock(objects, vec![imagery(), terrain()], cfg, clock.clock())
}

/// Distinct, recognisable bytes for a tile and a version.
pub fn body(level: u8, x: u32, y: u32, version: u32) -> Bytes {
    let mut v = format!("tile {level}/{x}/{y} v{version} ").into_bytes();
    // Vary the length, so no two tiles are accidentally the same size.
    const LENGTH_SPREAD: u32 = 97;
    v.extend(std::iter::repeat_n(
        b'.',
        ((x ^ y) % LENGTH_SPREAD) as usize,
    ));
    Bytes::from(v)
}

/// Every archive object under a prefix.
pub async fn archives(objects: &dyn ObjectStore, prefix: &str) -> Vec<String> {
    use futures_util::TryStreamExt;
    let listed: Vec<object_store::ObjectMeta> = objects
        .list(Some(&object_store::path::Path::from(prefix)))
        .try_collect()
        .await
        .expect("list");
    let mut keys: Vec<String> = listed
        .into_iter()
        .map(|m| m.location.to_string())
        .filter(|k| k.ends_with(".pmtiles"))
        .collect();
    keys.sort();
    keys
}

/// An object store that counts the reads made of it: every `get` (whole or
/// ranged), and the ones of manifests among them.
#[derive(Debug)]
pub struct Counting {
    pub inner: Arc<dyn ObjectStore>,
    pub gets: AtomicU64,
    pub manifest_gets: AtomicU64,
    /// Reads of archives (`.pmtiles`), whole or ranged, and the bytes the
    /// successful ones returned.
    pub archive_gets: AtomicU64,
    pub archive_bytes: AtomicU64,
    /// Listings of the bucket.
    pub lists: AtomicU64,
}

impl Counting {
    pub fn over(inner: Arc<dyn ObjectStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            gets: AtomicU64::new(0),
            manifest_gets: AtomicU64::new(0),
            archive_gets: AtomicU64::new(0),
            archive_bytes: AtomicU64::new(0),
            lists: AtomicU64::new(0),
        })
    }
    pub fn archive_gets(&self) -> u64 {
        self.archive_gets.load(Ordering::SeqCst)
    }
    pub fn archive_bytes(&self) -> u64 {
        self.archive_bytes.load(Ordering::SeqCst)
    }
    pub fn gets(&self) -> u64 {
        self.gets.load(Ordering::SeqCst)
    }
    pub fn manifest_gets(&self) -> u64 {
        self.manifest_gets.load(Ordering::SeqCst)
    }
    pub fn lists(&self) -> u64 {
        self.lists.load(Ordering::SeqCst)
    }
}

impl std::fmt::Display for Counting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Counting({})", self.inner)
    }
}

type OsPath = object_store::path::Path;
type OsStream<T> = futures_util::stream::BoxStream<'static, object_store::Result<T>>;

#[async_trait::async_trait]
impl ObjectStore for Counting {
    async fn put_opts(
        &self,
        location: &OsPath,
        payload: object_store::PutPayload,
        opts: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &OsPath,
        opts: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &OsPath,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if location.as_ref().ends_with("manifest.json") {
            self.manifest_gets.fetch_add(1, Ordering::SeqCst);
        }
        let head = options.head;
        if location.as_ref().ends_with(".pmtiles") {
            self.archive_gets.fetch_add(1, Ordering::SeqCst);
        }
        let got = self.inner.get_opts(location, options).await?;
        if location.as_ref().ends_with(".pmtiles") && !head {
            self.archive_bytes
                .fetch_add(got.range.end - got.range.start, Ordering::SeqCst);
        }
        Ok(got)
    }

    async fn get_ranges(
        &self,
        location: &OsPath,
        ranges: &[std::ops::Range<u64>],
    ) -> object_store::Result<Vec<Bytes>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if location.as_ref().ends_with(".pmtiles") {
            self.archive_gets.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.get_ranges(location, ranges).await
    }

    fn delete_stream(&self, locations: OsStream<OsPath>) -> OsStream<OsPath> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&OsPath>) -> OsStream<object_store::ObjectMeta> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list(prefix)
    }

    fn list_with_offset(
        &self,
        prefix: Option<&OsPath>,
        offset: &OsPath,
    ) -> OsStream<object_store::ObjectMeta> {
        self.inner.list_with_offset(prefix, offset)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&OsPath>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &OsPath,
        to: &OsPath,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// The catalog the test layers come from.
pub fn catalog() -> tuile_tile_server::Catalog {
    use tuile_tile_server::LayerDef;
    tuile_tile_server::Catalog {
        layers: vec![
            LayerDef {
                name: IMAGERY.into(),
                grid: Grid::WebMercator,
                tile_type: "jpeg".into(),
                tile_compression: "none".into(),
                zone_level: ZONE_LEVEL,
                expiry_days: Some(IMAGERY_EXPIRY.as_secs() / 86_400),
                content_type: "image/jpeg".into(),
                index: false,
                licence: None,
                attribution: None,
                derived_from: None,
            },
            LayerDef {
                name: TERRAIN.into(),
                grid: Grid::Geographic,
                tile_type: "other".into(),
                tile_compression: "gzip".into(),
                zone_level: TERRAIN_ZONE_LEVEL,
                expiry_days: None,
                content_type: "application/vnd.quantized-mesh".into(),
                index: false,
                licence: None,
                attribution: None,
                derived_from: None,
            },
        ],
    }
}

/// The metrics a test records: a recorder of its own, set for the test's
/// thread for as long as this lives (a `#[tokio::test]` runs on one thread).
pub struct Recorded {
    snapshotter: metrics_util::debugging::Snapshotter,
    /// Counters as read so far, and how many values each histogram took: a
    /// snapshot hands what came since the last one, so they are added up
    /// here.
    seen: std::sync::Mutex<Seen>,
    _set: metrics::LocalRecorderGuard<'static>,
}

#[derive(Default)]
struct Seen {
    counters: Vec<(metrics::Key, u64)>,
    histograms: Vec<(metrics::Key, u64)>,
}

impl Recorded {
    pub fn start() -> Self {
        let recorder: &'static _ =
            Box::leak(Box::new(metrics_util::debugging::DebuggingRecorder::new()));
        Self {
            snapshotter: recorder.snapshotter(),
            seen: Default::default(),
            _set: metrics::set_default_local_recorder(recorder),
        }
    }

    /// The value of counter `name` among those carrying `labels`, summed.
    pub fn counter(&self, name: &str, labels: &[(&str, &str)]) -> u64 {
        Self::sum(&self.absorbed().counters, name, labels)
    }

    /// How many values histogram `name` took among those carrying `labels`.
    pub fn histogram(&self, name: &str, labels: &[(&str, &str)]) -> u64 {
        Self::sum(&self.absorbed().histograms, name, labels)
    }

    fn absorbed(&self) -> std::sync::MutexGuard<'_, Seen> {
        use metrics_util::debugging::DebugValue;
        let mut seen = self.seen.lock().expect("seen");
        for (key, _, _, value) in self.snapshotter.snapshot().into_vec() {
            let key = key.key().clone();
            let (into, n) = match value {
                DebugValue::Counter(n) => (&mut seen.counters, n),
                DebugValue::Histogram(values) => (&mut seen.histograms, values.len() as u64),
                DebugValue::Gauge(_) => continue,
            };
            match into.iter_mut().find(|(k, _)| *k == key) {
                Some((_, total)) => *total += n,
                None => into.push((key, n)),
            }
        }
        seen
    }

    fn sum(seen: &[(metrics::Key, u64)], name: &str, labels: &[(&str, &str)]) -> u64 {
        seen.iter()
            .filter(|(key, _)| key.name() == name)
            .filter(|(key, _)| {
                labels
                    .iter()
                    .all(|(k, v)| key.labels().any(|l| l.key() == *k && l.value() == *v))
            })
            .map(|(_, n)| n)
            .sum()
    }
}
