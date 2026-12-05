// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

mod counters;
mod ledger;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use foyer::{
    BlockEngineConfig, DeviceBuilder, Event, EventListener, FsDeviceBuilder, HybridCache,
    HybridCacheBuilder, HybridCacheProperties, Location, PsyncIoEngineConfig, Statistics,
    StorageFilter, StorageFilterCondition, StorageFilterResult,
};
use tuile_core::storage::ContentStore;

/// The store could not be built. Once running, the store never fails a caller:
/// misses and declined writes are normal, not errors.
#[derive(Debug, thiserror::Error)]
#[error("content store: {message}")]
pub struct StoreError {
    message: String,
    transient: bool,
}

impl StoreError {
    /// From any error, judged by the I/O error at the bottom of its chain.
    fn from_error(error: &(dyn std::error::Error + 'static)) -> Self {
        let mut io = None;
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(e) = cause {
            if let Some(found) = e.downcast_ref::<std::io::Error>() {
                io = Some(found);
            }
            cause = e.source();
        }
        Self {
            message: error.to_string(),
            transient: io.is_some_and(is_transient),
        }
    }

    /// Whether the failure says nothing about the store's files: another
    /// process holding them, the process out of descriptors or memory, a full
    /// disk, a call interrupted or timed out. Such a store is fine and will
    /// open again; **clearing it to start afresh would throw away a good
    /// cache over a passing condition**. Anything else — a file where the
    /// directory should be, data that does not read back — is damage.
    pub fn is_transient(&self) -> bool {
        self.transient
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        Self::from_error(&error)
    }
}

fn is_transient(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{
        Interrupted, OutOfMemory, PermissionDenied, QuotaExceeded, ResourceBusy, StorageFull,
        TimedOut, WouldBlock,
    };
    // ENFILE, EMFILE — the system or the process out of descriptors — which
    // carry no kind of their own. The same numbers on macOS, iOS and Linux.
    const OUT_OF_DESCRIPTORS: [i32; 2] = [23, 24];
    matches!(
        error.kind(),
        Interrupted
            | WouldBlock
            | TimedOut
            | ResourceBusy
            | OutOfMemory
            | StorageFull
            | QuotaExceeded
            | PermissionDenied
    ) || error
        .raw_os_error()
        .is_some_and(|code| OUT_OF_DESCRIPTORS.contains(&code))
}

/// A way for a test to stall the disk tier's flusher; nothing in a build.
#[cfg(test)]
type Hold = Option<foyer_storage::test_utils::Switch>;
#[cfg(not(test))]
type Hold = Option<std::convert::Infallible>;

/// The disk tier's block layout, pinned to the library's own defaults
/// (foyer-storage 0.22) so that the arithmetic of [`Keeping`] and the
/// library's cannot drift apart, and a directory written before keeps
/// opening. An entry larger than a block less its index is never written.
const BLOCK_BYTES: usize = 16 << 20;
const BLOB_INDEX_BYTES: usize = 4 << 10;
/// What the library adds to an entry on the disk: its header
/// (`EntryHeader::serialized_len`) and the page every entry is rounded up to
/// (`io::PAGE`). Checked against the library's behaviour by the tests that
/// fill the buffer to the byte.
const ENTRY_HEADER_BYTES: usize = 4 + 4 + 8 + 8 + 8 + 4;
const PAGE: usize = 4096;

/// What a put takes of the write buffer: header, the value and the key each
/// behind a length word (as the library writes them), rounded up to a page.
fn footprint(key: &str, value_len: usize) -> usize {
    let word = std::mem::size_of::<usize>();
    (ENTRY_HEADER_BYTES + word + value_len + word + key.len()).next_multiple_of(PAGE)
}

/// What a keeping store does when its writer is ahead of the disk: more than
/// `write_buffer_bytes` put and not yet written. Chosen by the constructor
/// ([`FoyerStore::keeping`], [`FoyerStore::never_delaying`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Promise {
    /// Every entry put is on the disk after `close`; `put` waits for the disk
    /// when it is ahead by a buffer, and so does every `put` queued behind it.
    KeepEverything,
    /// A `put` never waits for the disk; an entry the disk is too far behind
    /// to take is held by the memory tier alone and counted, and `close`
    /// writes those still in memory.
    NeverDelayAPut,
}

/// Capacities and location of a [`FoyerStore`].
#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub dir: PathBuf,
    /// In-memory tier, bytes. Serves the tiles the camera keeps circling back
    /// to without touching the disk.
    pub memory_bytes: usize,
    /// On-disk tier, bytes. Survives the process, so a second run starts warm.
    pub disk_bytes: usize,
    /// Lifetime for entries whose origin stated none. Bounds how stale a silent
    /// origin's content can get; `None` keeps such entries until the tiers
    /// evict them on capacity alone.
    pub default_ttl: Option<Duration>,
    /// The disk tier's write buffer, bytes: how far ahead of the disk a
    /// store built by [`FoyerStore::keeping`] or [`FoyerStore::never_delaying`]
    /// lets its writer get, and so the largest entry it can write. Read by
    /// those two constructors only: [`FoyerStore::with_config`] (and so
    /// [`FoyerStore::new`] and [`FoyerStore::shared`]) keeps the library's own
    /// buffer and drops under pressure, by design.
    pub write_buffer_bytes: usize,
}

impl StoreConfig {
    /// The write buffer of [`StoreConfig::at`]: 64 MiB.
    pub const WRITE_BUFFER: usize = 64 << 20;

    /// Defaults sized for a globe session: a modest memory tier over a large
    /// disk tier, since the point of the disk is to be bigger than RAM.
    pub fn at(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            // A week: terrain meshes and imagery tiles are effectively
            // immutable, but a persistent store should not promise forever to
            // an origin that never said anything.
            default_ttl: Some(Duration::from_secs(7 * 24 * 60 * 60)),
            write_buffer_bytes: Self::WRITE_BUFFER,
        }
    }
}

/// A hybrid memory + disk [`ContentStore`]. Cheap to clone — clones share the
/// same cache.
#[derive(Clone)]
pub struct FoyerStore {
    cache: HybridCache<String, Vec<u8>>,
    default_ttl: Option<Duration>,
    /// What it holds of the tiles, by group and level (`ledger`).
    ledger: Arc<ledger::Ledger>,
    dir: PathBuf,
    /// What the disk tier's library reports having let go of.
    counters: counters::Counters,
    /// Present for a store that keeps.
    keeping: Option<Arc<Keeping>>,
}

/// What makes a keeping store keep.
///
/// The disk tier's flusher copies what it is handed into one buffer of
/// `write_buffer_bytes`, and an entry that does not fit is dropped, counted
/// (`storage_queue_buffer_overflow`, read by [`FoyerStore::dropped_writes`])
/// and told to no one (foyer-storage 0.22.3, `engine/block/flusher.rs`,
/// `Runner::recv`, with `Buffer::push` in `buffer.rs`). No setting of the
/// library waits instead: the queue's threshold is another limit, upstream of
/// the buffer. So nothing reaches the library that does not fit its buffer:
/// what has been enqueued and not yet written never exceeds it. What the
/// store does for an entry that would exceed it is its `Promise`.
///
/// The count is of bytes enqueued since the last `wait()` was issued and has
/// returned: that call returns once every entry enqueued before it has been
/// written, which leaves the buffer holding only what was enqueued after.
struct Keeping {
    promise: Promise,
    /// The write buffer, a whole number of pages as the library takes it.
    capacity: usize,
    /// The largest footprint the disk tier can write at all: the buffer, or a
    /// block less its index when that is smaller.
    largest: usize,
    /// [`Promise::KeepEverything`]: bytes enqueued since the buffer was last
    /// known empty. The lock covers the count, the barrier and the enqueue.
    pending: tokio::sync::Mutex<usize>,
    /// [`Promise::NeverDelayAPut`]: the same, held for an instant, never
    /// across a wait. It is held across the memory tier's insert (so that the
    /// count and the enqueue are one step), and the memory tier's listener
    /// runs inside that insert: so the listener must never take it. Order of
    /// locks: `ahead`, then `held`, never the other way.
    ahead: std::sync::Mutex<Ahead>,
    /// The keys held by the memory tier alone because the disk was too far
    /// behind: `close` writes those the memory tier still has. A key leaves
    /// when the memory tier lets its entry go (`LetGo`, any reason but a
    /// replace), so the set never holds more keys than the memory tier holds
    /// entries. Taken by the listener, by `insert_skipping` (under `ahead`)
    /// and by `close`, and held only for the set's own operation: never
    /// across a call into the cache.
    held: std::sync::Mutex<std::collections::HashSet<String>>,
    barriers: std::sync::atomic::AtomicU64,
    /// Nanoseconds `put` spent in barriers, the lock's queue not included.
    held_back: std::sync::atomic::AtomicU64,
    skipped: std::sync::atomic::AtomicU64,
    refused: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct Ahead {
    /// Bytes enqueued, not yet known written.
    pending: usize,
    /// Whether a task is asking the disk tier whether it has caught up.
    draining: bool,
}

impl Keeping {
    fn new(write_buffer_bytes: usize, promise: Promise) -> Result<Self, StoreError> {
        let capacity = write_buffer_bytes - write_buffer_bytes % PAGE;
        if capacity == 0 {
            return Err(StoreError {
                message: format!(
                    "a write buffer of {write_buffer_bytes} bytes holds no entry ({PAGE} bytes is the least)"
                ),
                transient: false,
            });
        }
        Ok(Self {
            promise,
            capacity,
            largest: capacity.min(BLOCK_BYTES - BLOB_INDEX_BYTES),
            pending: tokio::sync::Mutex::new(0),
            ahead: Default::default(),
            barriers: Default::default(),
            held_back: Default::default(),
            held: Default::default(),
            skipped: Default::default(),
            refused: Default::default(),
        })
    }

    async fn insert(
        self: &Arc<Self>,
        cache: &HybridCache<String, Vec<u8>>,
        key: String,
        stored: Vec<u8>,
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        let need = footprint(&key, stored.len());
        if need > self.largest {
            // The disk tier could not write it, and would drop it unseen:
            // held by the memory tier alone, counted, and said.
            self.refused.fetch_add(1, Relaxed);
            tracing::warn!(
                key,
                bytes = stored.len(),
                largest = self.largest,
                "entry larger than the disk tier's write buffer: kept in memory only"
            );
            memory_only(cache, key, stored);
            return;
        }
        match self.promise {
            Promise::KeepEverything => self.insert_waiting(cache, key, stored, need).await,
            Promise::NeverDelayAPut => self.insert_skipping(cache, key, stored, need),
        }
    }

    async fn insert_waiting(
        &self,
        cache: &HybridCache<String, Vec<u8>>,
        key: String,
        stored: Vec<u8>,
        need: usize,
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut pending = self.pending.lock().await;
        if *pending + need > self.capacity {
            let began = std::time::Instant::now();
            cache.storage().wait().await;
            self.barriers.fetch_add(1, Relaxed);
            self.held_back
                .fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            *pending = 0;
        }
        cache.insert(key, stored);
        *pending += need;
    }

    /// Never waits, never queues behind another put: the lock is held for the
    /// count and the enqueue, and the question whether the disk has caught up
    /// is asked by a task of its own.
    fn insert_skipping(
        self: &Arc<Self>,
        cache: &HybridCache<String, Vec<u8>>,
        key: String,
        stored: Vec<u8>,
        need: usize,
    ) {
        let start_draining = {
            let mut ahead = self.ahead.lock().expect("ahead lock");
            if ahead.pending + need > self.capacity {
                // In the set before the insert, so that an entry the memory
                // tier lets go of at once takes its key out again.
                self.held.lock().expect("held lock").insert(key.clone());
                self.skipped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                memory_only(cache, key, stored);
                false
            } else {
                self.held.lock().expect("held lock").remove(&key);
                cache.insert(key, stored);
                ahead.pending += need;
                !std::mem::replace(&mut ahead.draining, true)
            }
        };
        if start_draining {
            let (keeping, cache) = (Arc::clone(self), cache.clone());
            let spawner = cache.storage().spawner().clone();
            spawner.spawn(async move { keeping.drain(&cache).await });
        }
    }

    /// One `wait()` in flight at a time: when it returns, what was enqueued
    /// before it was issued is written and no longer counted. Ends when
    /// nothing is left to ask about.
    async fn drain(&self, cache: &HybridCache<String, Vec<u8>>) {
        use std::sync::atomic::Ordering::Relaxed;
        loop {
            let asked = {
                let mut ahead = self.ahead.lock().expect("ahead lock");
                if ahead.pending == 0 {
                    ahead.draining = false;
                    return;
                }
                ahead.pending
            };
            cache.storage().wait().await;
            self.barriers.fetch_add(1, Relaxed);
            let mut ahead = self.ahead.lock().expect("ahead lock");
            ahead.pending = ahead.pending.saturating_sub(asked);
        }
    }

    /// What `close` does for entries held by the memory tier alone: those it
    /// still has are put again, waiting, now that nobody is in a hurry.
    async fn write_skipped(&self, cache: &HybridCache<String, Vec<u8>>) {
        let keys = std::mem::take(&mut *self.held.lock().expect("held lock"));
        for key in keys {
            let Some(held) = cache.memory().get(&key) else {
                continue;
            };
            let stored = held.value().clone();
            let need = footprint(&key, stored.len());
            self.insert_waiting(cache, key, stored, need).await;
        }
    }
}

/// Held by the memory tier alone: never enqueued for the disk.
fn memory_only(cache: &HybridCache<String, Vec<u8>>, key: String, stored: Vec<u8>) {
    cache.insert_with_properties(
        key,
        stored,
        HybridCacheProperties::default().with_location(Location::InMem),
    );
}

/// The memory tier's word to the ledger: an entry let go of may be on the
/// disk, or gone.
///
/// A keeping store's skipped keys leave with their entries: a key whose entry
/// the memory tier no longer holds is a key `close` could not write. The
/// listener takes `Keeping::held` and nothing else of the store's.
struct LetGo(Arc<ledger::Ledger>, Option<Arc<Keeping>>);

impl EventListener for LetGo {
    type Key = String;
    type Value = Vec<u8>;

    fn on_leave(&self, reason: Event, key: &String, _value: &Vec<u8>) {
        if reason != Event::Replace {
            self.0.suspect_key(key);
            if let Some(keeping) = &self.1 {
                keeping.held.lock().expect("held lock").remove(key);
            }
        }
    }
}

/// The disk tier's reinsertion filter: rejects every entry of a block
/// being reclaimed — foyer's own default — and tells the ledger of each.
struct Reclaimed(Arc<ledger::Ledger>);

impl std::fmt::Debug for Reclaimed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reclaimed")
    }
}

impl StorageFilterCondition for Reclaimed {
    fn filter(&self, _: &Arc<Statistics>, hash: u64, _: usize) -> StorageFilterResult {
        self.0.suspect_hash(hash);
        StorageFilterResult::Reject
    }
}

impl FoyerStore {
    /// Builds a store under `dir` with [`StoreConfig::at`] defaults.
    pub async fn new(dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::with_config(StoreConfig::at(dir.as_ref())).await
    }

    /// Builds a store in the per-user OS cache directory, under `name`. The
    /// common case for apps: persistent across runs, which is the point.
    pub async fn shared(name: &str) -> Result<Self, StoreError> {
        Self::new(default_cache_dir().join(name)).await
    }

    /// Flushes the disk tier and shuts the store down.
    ///
    /// **Required for anything to persist.** Writes are buffered, so a store
    /// that is merely dropped leaves the disk as cold as it found it — a
    /// process killed without calling this keeps none of its cache, however
    /// long it ran. Hosts should call it on their way out.
    pub async fn close(&self) -> Result<(), StoreError> {
        // The ledger first, settled once the queued writes have landed: what
        // the next process opens with.
        self.cache.storage().wait().await;
        if let Some(keeping) = &self.keeping {
            // Entries held back from the disk for want of room: the buffer is
            // empty now, and what the memory tier still has is written.
            keeping.write_skipped(&self.cache).await;
            self.cache.storage().wait().await;
        }
        if let Some(n) = self.ledger.begin_barrier() {
            self.ledger.barrier_done(n);
        }
        self.settle();
        if let Err(e) = self.ledger.save(&self.dir) {
            tracing::warn!(error = %e, "the store's ledger was not written");
        }
        self.cache
            .close()
            .await
            .map_err(|e| StoreError::from_error(&e))
    }

    /// The ledger's suspects asked of the index, those the queued writes
    /// have passed: the index does not hold an entry still in the queue, and
    /// that is not a reason to forget it.
    fn settle(&self) {
        if let Some(n) = self.ledger.begin_barrier() {
            let cache = self.cache.clone();
            let ledger = Arc::clone(&self.ledger);
            self.cache.storage().spawner().spawn(async move {
                cache.storage().wait().await;
                ledger.barrier_done(n);
            });
        }
        self.ledger.settle(|key| self.cache.contains(key));
    }

    /// Writes the disk tier's library dropped instead of making: entries that
    /// did not fit its write buffer or its queue. Zero for a
    /// [keeping](FoyerStore::keeping) store, whose `put` never lets that
    /// happen; for a store that is only a cache, the count of what it forgot
    /// under pressure, by design.
    pub fn dropped_writes(&self) -> u64 {
        self.counters.dropped()
    }

    /// Entries a [keeping](FoyerStore::keeping) store was handed that the disk
    /// tier can never write, being larger than its write buffer (or a block):
    /// held in memory only, so a reopened store does not have them. A
    /// `ContentStore::put` may decline and reports nothing, so this is where a
    /// host reads it; each is also logged. Zero for a store that is only a
    /// cache.
    pub fn refused_writes(&self) -> u64 {
        self.keeping
            .as_ref()
            .map_or(0, |k| k.refused.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Entries a store built by [`FoyerStore::never_delaying`] held by the
    /// memory tier alone because the disk was more than a buffer behind. Each
    /// is on the disk after [`FoyerStore::close`] if the memory tier still had
    /// it then, and gone from the next process otherwise. Zero for the other
    /// constructors.
    pub fn skipped_writes(&self) -> u64 {
        self.keeping
            .as_ref()
            .map_or(0, |k| k.skipped.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// How many times a keeping store asked the disk tier whether it had
    /// caught up. For [`FoyerStore::keeping`] each is a time `put` waited for
    /// the disk to write what was enqueued; for [`FoyerStore::never_delaying`]
    /// none is a put's. One is taken for every
    /// [`StoreConfig::write_buffer_bytes`] put, however idle the disk: the
    /// store knows the disk has caught up only by asking.
    pub fn write_barriers(&self) -> u64 {
        self.keeping
            .as_ref()
            .map_or(0, |k| k.barriers.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The time `put` has spent waiting in those barriers, all callers
    /// together: what keeping costs the writers.
    pub fn write_wait(&self) -> Duration {
        Duration::from_nanos(self.keeping.as_ref().map_or(0, |k| {
            k.held_back.load(std::sync::atomic::Ordering::Relaxed)
        }))
    }

    /// How many skipped keys are waiting for `close`: for the tests.
    #[cfg(test)]
    fn held_keys(&self) -> usize {
        self.keeping
            .as_ref()
            .map_or(0, |k| k.held.lock().expect("held lock").len())
    }

    /// Builds a store with an explicit configuration.
    ///
    /// An entry reaches the disk when the memory tier lets go of it: what is
    /// still in memory when the store is closed is not written. Right for a
    /// cache of what can be asked for again at no cost; see
    /// [`FoyerStore::keeping`] for what must not be.
    pub async fn with_config(cfg: StoreConfig) -> Result<Self, StoreError> {
        Self::build(
            cfg,
            foyer::HybridCachePolicy::WriteOnEviction,
            Promise::KeepEverything,
            None,
        )
        .await
    }

    /// As [`FoyerStore::with_config`], but every entry is written to the disk
    /// as it is put, whether or not the memory tier still holds it: after
    /// [`FoyerStore::close`], all of it is there for the next process. For
    /// what is costly to fetch again and never changes — an archive's blocks.
    ///
    /// **It waits.** When its writer is ahead of the disk by more than
    /// [`StoreConfig::write_buffer_bytes`], `put` waits for the disk, and so
    /// does every `put` queued behind it, instead of letting the disk tier
    /// drop what does not fit its buffer (which it does silently, counted only
    /// as `storage_queue_buffer_overflow`, [`FoyerStore::dropped_writes`]).
    /// An entry larger than the buffer cannot be written: it stays in memory
    /// and [`FoyerStore::refused_writes`] counts it. Fails if the buffer holds
    /// less than a page.
    pub async fn keeping(cfg: StoreConfig) -> Result<Self, StoreError> {
        Self::build(
            cfg,
            foyer::HybridCachePolicy::WriteOnInsertion,
            Promise::KeepEverything,
            None,
        )
        .await
    }

    /// As [`FoyerStore::keeping`], for what is shown now and fetched again at
    /// no great cost: a tile on screen is worth more than a tile on the disk
    /// later.
    ///
    /// **It never waits.** A `put` never blocks on the disk and never queues
    /// behind another put. When the disk is more than
    /// [`StoreConfig::write_buffer_bytes`] behind, the entry is held by the
    /// memory tier alone and counted ([`FoyerStore::skipped_writes`]);
    /// [`FoyerStore::close`] writes those the memory tier still has, and one
    /// it let go of before is lost. The disk tier's own buffer never
    /// overflows ([`FoyerStore::dropped_writes`] stays zero), and an entry
    /// larger than the buffer is refused as [`FoyerStore::keeping`] does.
    pub async fn never_delaying(cfg: StoreConfig) -> Result<Self, StoreError> {
        Self::build(
            cfg,
            foyer::HybridCachePolicy::WriteOnInsertion,
            Promise::NeverDelayAPut,
            None,
        )
        .await
    }

    async fn build(
        cfg: StoreConfig,
        policy: foyer::HybridCachePolicy,
        promise: Promise,
        hold: Hold,
    ) -> Result<Self, StoreError> {
        std::fs::create_dir_all(&cfg.dir).map_err(|e| StoreError::from_error(&e))?;
        let device = FsDeviceBuilder::new(&cfg.dir)
            .with_capacity(cfg.disk_bytes)
            .build()
            .map_err(|e| StoreError::from_error(&e))?;
        // Writes to the disk go through a queue into one buffer, and foyer
        // DROPS what arrives while the queue is over its threshold, and what
        // does not fit the buffer: right for a cache that may forget, and the
        // reason a store asked to keep would otherwise keep a fifth of a
        // film's blocks (measured: 93 of 530 blocks of 700 KiB put as fast as
        // they come). A keeping store never lets either happen: `Keeping`
        // holds `put` back so that what is enqueued fits the buffer, and the
        // queue's threshold, which counts the same bytes, is lifted so that it
        // never speaks first.
        let keeping = match policy {
            foyer::HybridCachePolicy::WriteOnInsertion => {
                Some(Arc::new(Keeping::new(cfg.write_buffer_bytes, promise)?))
            }
            foyer::HybridCachePolicy::WriteOnEviction => None,
        };
        let engine = match policy {
            foyer::HybridCachePolicy::WriteOnInsertion => BlockEngineConfig::new(device)
                .with_block_size(BLOCK_BYTES)
                .with_blob_index_size(BLOB_INDEX_BYTES)
                .with_buffer_pool_size(cfg.write_buffer_bytes)
                .with_submit_queue_size_threshold(usize::MAX / 2),
            foyer::HybridCachePolicy::WriteOnEviction => BlockEngineConfig::new(device),
        };
        #[cfg(test)]
        let engine = match &hold {
            Some(hold) => engine.with_flush_switch(hold.clone()),
            None => engine,
        };
        #[cfg(not(test))]
        let _ = hold;
        // The ledger's ears: built before the cache, filled once it opens.
        let heard = Arc::new(ledger::Ledger::default());
        let engine = engine.with_reinsertion_filter(
            StorageFilter::new().with_condition(Reclaimed(Arc::clone(&heard))),
        );
        let counters = counters::Counters::default();
        let cache = HybridCacheBuilder::new()
            .with_metrics_registry(Box::new(counters.clone()))
            .with_event_listener(Arc::new(LetGo(Arc::clone(&heard), keeping.clone())))
            .with_policy(policy)
            .memory(cfg.memory_bytes)
            // Capacity is in bytes: weigh each entry by its payload length,
            // or a few large records would evict everything else.
            .with_weighter(|_k: &String, v: &Vec<u8>| v.len())
            .storage()
            .with_io_engine_config(PsyncIoEngineConfig::new())
            .with_engine_config(engine)
            .build()
            .await
            .map_err(|e| StoreError::from_error(&e))?;
        // What the last process left, still held.
        heard.take(ledger::Ledger::load(
            &cfg.dir,
            |key| cache.contains(key),
            |key| cache.memory().hash(key),
        ));
        Ok(Self {
            cache,
            default_ttl: cfg.default_ttl,
            ledger: heard,
            dir: cfg.dir,
            counters,
            keeping,
        })
    }
}

#[async_trait]
impl ContentStore for FoyerStore {
    async fn get(&self, key: &str) -> Option<Bytes> {
        let stored = match self.cache.get(&key.to_owned()).await {
            Ok(Some(entry)) => entry.value().clone(),
            Ok(None) => return None,
            // A store that cannot answer is a miss: the caller recomputes.
            // Failing the load instead would turn a cold disk into a broken
            // globe.
            Err(e) => {
                tracing::debug!(key, error = %e, "content store read failed, treating as miss");
                return None;
            }
        };
        match Stamped::split(&stored) {
            Some((deadline, payload)) if !deadline.has_passed(now_millis()) => {
                Some(Bytes::copy_from_slice(payload))
            }
            // Expired: a miss for `get`, which sends the caller to the origin
            // — but kept, never dropped on read: when the origin cannot answer
            // (offline), `get_stale` serves it. Capacity reclaims it in time,
            // as it reclaims anything else, and a fresh copy replaces it.
            Some(_) => None,
            None => {
                tracing::debug!(key, "malformed store entry, treating as miss");
                None
            }
        }
    }

    async fn get_stale(&self, key: &str) -> Option<Bytes> {
        let stored = match self.cache.get(&key.to_owned()).await {
            Ok(Some(entry)) => entry.value().clone(),
            _ => return None,
        };
        Stamped::split(&stored).map(|(_, payload)| Bytes::copy_from_slice(payload))
    }

    async fn put(&self, key: &str, value: Bytes, ttl: Option<Duration>) {
        let deadline = Deadline::in_(ttl.or(self.default_ttl), now_millis());
        let key = key.to_owned();
        self.ledger.put(
            &key,
            self.cache.memory().hash(&key),
            value.len() as u64,
            tuile_core::storage::is_absent(&value),
        );
        let stored = Stamped::join(deadline, &value);
        match &self.keeping {
            Some(keeping) => keeping.insert(&self.cache, key, stored).await,
            None => {
                self.cache.insert(key, stored);
            }
        }
    }

    /// The memory tier and the disk tier's index, without a read: an entry
    /// expired but not yet dropped, or a hash collision on the disk, answers
    /// yes — a hint, as the contract allows, and a `get` then misses.
    fn holds(&self, key: &str) -> bool {
        self.cache.contains(key)
    }

    /// From the ledger, its suspects asked of the index first.
    fn stored(&self, group: &str, out: &mut tuile_core::budget::ByLevel) -> bool {
        self.settle();
        self.ledger.add_group(group, out);
        true
    }
}

/// A [`FoyerStore`] that can be closed and opened again behind one handle.
///
/// It is a keeping store: every entry is written to
/// the disk as it is put. A store that writes on eviction keeps its most
/// recent entries in memory only, and closing it pours them all into the
/// disk queue at once, which drops most of them: measured, 240 of a
/// session's 1 537 tiles found by the next launch after a clean flush, and
/// the rest fetched again over a store the index rightly said did not hold
/// them. A desktop closes it on the way out. A phone's application is never shut down: it goes to the
/// background and is ended there without a word, and whatever the memory tier
/// held is lost — measured on a device: a session's tiles, none of them found
/// by the next launch. So the host suspends the store when it leaves the
/// screen, which closes it and writes everything down, and resumes it when it
/// comes back.
///
/// Callers never see the difference: while suspended a read is a miss and a
/// write is declined, which is what a store is allowed to answer at any time.
///
/// It is built by [`FoyerStore::never_delaying`]: a tile fetched is handed to the picture, not held until the disk has
/// taken its copy. When the disk is more than a write buffer behind, a tile is
/// held by the memory tier alone ([`FoyerStore::skipped_writes`]). A suspend
/// guarantees everything the disk had taken, plus those skipped tiles the
/// memory tier still holds, which it writes on the way (the viewer has time
/// then). A skipped tile the memory tier let go of before the suspend is
/// fetched again by the next launch.
pub struct SuspendableStore {
    config: StoreConfig,
    live: std::sync::Mutex<Option<FoyerStore>>,
}

impl SuspendableStore {
    /// Opens the store with `config`.
    pub async fn open(config: StoreConfig) -> Result<Self, StoreError> {
        let store = FoyerStore::never_delaying(config.clone()).await?;
        Ok(Self {
            config,
            live: std::sync::Mutex::new(Some(store)),
        })
    }

    fn current(&self) -> Option<FoyerStore> {
        self.live.lock().ok().and_then(|live| live.clone())
    }

    /// Writes everything down and closes the store. Reads miss and writes
    /// are declined until [`Self::resume`]. Harmless when already suspended.
    pub async fn suspend(&self) -> Result<(), StoreError> {
        let taken = self.live.lock().ok().and_then(|mut live| live.take());
        match taken {
            Some(store) => store.close().await,
            None => Ok(()),
        }
    }

    /// Opens the store again, from what is on disk. Harmless when open.
    pub async fn resume(&self) -> Result<(), StoreError> {
        if self.current().is_some() {
            return Ok(());
        }
        let store = FoyerStore::never_delaying(self.config.clone()).await?;
        if let Ok(mut live) = self.live.lock() {
            if live.is_none() {
                *live = Some(store);
            }
        }
        Ok(())
    }

    /// Whether the store is suspended.
    pub fn is_suspended(&self) -> bool {
        self.current().is_none()
    }

    /// Writes everything down and closes the store, for good: see
    /// [`FoyerStore::close`].
    pub async fn close(&self) -> Result<(), StoreError> {
        self.suspend().await
    }
}

#[async_trait]
impl ContentStore for SuspendableStore {
    async fn get(&self, key: &str) -> Option<Bytes> {
        self.current()?.get(key).await
    }

    async fn get_stale(&self, key: &str) -> Option<Bytes> {
        self.current()?.get_stale(key).await
    }

    async fn put(&self, key: &str, value: Bytes, ttl: Option<Duration>) {
        if let Some(store) = self.current() {
            store.put(key, value, ttl).await;
        }
    }

    fn holds(&self, key: &str) -> bool {
        self.current().is_some_and(|store| store.holds(key))
    }

    /// Suspended, the store is not known: nothing is read or written.
    fn stored(&self, group: &str, out: &mut tuile_core::budget::ByLevel) -> bool {
        self.current().is_some_and(|store| store.stored(group, out))
    }
}

/// Milliseconds since the Unix epoch. A clock that reads before the epoch is
/// not worth branching on: treat it as the epoch, which expires everything and
/// degrades to a cold store rather than serving content forever.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// When an entry stops being servable, as milliseconds since the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Deadline(u64);

impl Deadline {
    /// The sentinel for "no deadline". Zero rather than a flag byte: an entry
    /// can never legitimately expire at the epoch.
    const NEVER: Self = Self(0);

    fn in_(ttl: Option<Duration>, now: u64) -> Self {
        match ttl {
            // Saturating: a TTL far enough out to overflow is indistinguishable
            // from no deadline, and must not wrap into an instant expiry.
            Some(d) => Self(now.saturating_add(d.as_millis().try_into().unwrap_or(u64::MAX))),
            None => Self::NEVER,
        }
    }

    fn has_passed(self, now: u64) -> bool {
        self != Self::NEVER && now >= self.0
    }
}

/// Entries carry their deadline in a fixed-width little-endian prefix.
///
/// foyer stores opaque bytes, so the expiry has to live in the value. A prefix
/// rather than a serde envelope keeps the payload contiguous — reading it costs
/// one slice, and the byte weigher still sees a length that matches what the
/// entry occupies.
struct Stamped;

impl Stamped {
    const PREFIX: usize = std::mem::size_of::<u64>();

    fn join(deadline: Deadline, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::PREFIX + payload.len());
        out.extend_from_slice(&deadline.0.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn split(stored: &[u8]) -> Option<(Deadline, &[u8])> {
        let (head, payload) = stored.split_at_checked(Self::PREFIX)?;
        let deadline = Deadline(u64::from_le_bytes(head.try_into().ok()?));
        Some((deadline, payload))
    }
}

/// A stable per-user cache directory (`$XDG_CACHE_HOME`, else `~/Library/Caches`
/// on macOS and iOS / `~/.cache` elsewhere, else the temp dir), suffixed
/// `tuile`.
///
/// iOS included, and it matters there more than anywhere: an application's
/// `$HOME` is its container, `Library/Caches` is the one directory in it the
/// system may purge when space runs short — and the only right place for a
/// cache of hundreds of megabytes — while `~/.cache` at the container's root
/// is neither purgeable nor a place an application is meant to write.
pub fn default_cache_dir() -> PathBuf {
    cache_dir_for(
        std::env::consts::OS,
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

/// [`default_cache_dir`], for the operating system `os` (as
/// [`std::env::consts::OS`] names it) and the given variables.
fn cache_dir_for(os: &str, xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    let apple = matches!(os, "macos" | "ios");
    let base = xdg
        .or_else(|| {
            home.map(|home| {
                if apple {
                    home.join("Library/Caches")
                } else {
                    home.join(".cache")
                }
            })
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("tuile")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a suspended store held is on disk for whoever opens it next —
    /// the next launch — and the same handle serves again once resumed.
    /// While suspended it misses and declines, as a store may.
    #[test]
    fn a_suspended_store_has_written_everything_down() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        // Room for a few blocks: a store of one block cannot reclaim, and
        // waits for ever on close.
        let config = |dir: &Path| StoreConfig {
            disk_bytes: 64 << 20,
            ..config(dir)
        };
        runtime.block_on(async {
            let store = SuspendableStore::open(config(dir.path()))
                .await
                .expect("open");
            for i in 0..20 {
                store
                    .put(&format!("tile/{i}"), Bytes::from(vec![i as u8; 1000]), None)
                    .await;
            }
            store.suspend().await.expect("suspended");
            assert!(store.is_suspended());
            assert_eq!(
                store.get("tile/3").await,
                None,
                "a suspended store answered"
            );
            store.put("tile/late", Bytes::from_static(b"x"), None).await;

            // The next process, as it were: a store opened on the same files.
            let next = FoyerStore::with_config(config(dir.path()))
                .await
                .expect("reopened");
            let found = next.get("tile/3").await;
            next.close().await.expect("closed");
            assert_eq!(found.as_deref(), Some(&[3u8; 1000][..]), "lost on suspend");

            store.resume().await.expect("resumed");
            assert_eq!(store.get("tile/7").await.as_deref(), Some(&[7u8; 1000][..]));
            assert_eq!(
                store.get("tile/late").await,
                None,
                "a write while suspended"
            );
            store.close().await.expect("closed");
        });
    }

    /// A passing condition is told from damage: out of descriptors, busy or
    /// a full disk is transient; a file where the store's directory should be
    /// is not.
    #[test]
    fn a_store_error_says_whether_it_will_pass() {
        use std::io::{Error, ErrorKind};
        for passing in [
            Error::from_raw_os_error(24),
            Error::from_raw_os_error(23),
            Error::from(ErrorKind::ResourceBusy),
            Error::from(ErrorKind::WouldBlock),
            Error::from(ErrorKind::StorageFull),
            Error::from(ErrorKind::PermissionDenied),
        ] {
            assert!(StoreError::from(passing).is_transient());
        }
        assert!(!StoreError::from(Error::from(ErrorKind::InvalidData)).is_transient());

        let dir = tempfile::tempdir().expect("a temporary directory");
        let in_the_way = dir.path().join("store");
        std::fs::write(&in_the_way, b"not a directory").expect("a file");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let error = runtime
            .block_on(FoyerStore::with_config(config(&in_the_way)))
            .err()
            .expect("a file where the store goes");
        assert!(!error.is_transient(), "{error}");
    }

    /// A phone's container keeps its caches where a Mac does, under
    /// `Library/Caches` — the purgeable directory — and nowhere else does.
    #[test]
    fn the_cache_lives_in_library_caches_on_apple_systems() {
        let home = || Some(PathBuf::from("/home/x"));
        for os in ["macos", "ios"] {
            assert_eq!(
                cache_dir_for(os, None, home()),
                PathBuf::from("/home/x/Library/Caches/tuile"),
                "{os}"
            );
        }
        assert_eq!(
            cache_dir_for("linux", None, home()),
            PathBuf::from("/home/x/.cache/tuile")
        );
        assert_eq!(
            cache_dir_for("ios", Some("/xdg".into()), home()),
            PathBuf::from("/xdg/tuile"),
            "XDG_CACHE_HOME wins everywhere"
        );
    }

    fn config(dir: &Path) -> StoreConfig {
        StoreConfig {
            dir: dir.to_path_buf(),
            memory_bytes: 1 << 20,
            disk_bytes: 16 << 20,
            default_ttl: None,
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
        }
    }

    #[tokio::test]
    async fn a_stored_value_reads_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(config(dir.path()))
            .await
            .expect("store");
        store
            .put("terrain/1/2/3", Bytes::from_static(b"payload"), None)
            .await;
        assert_eq!(
            store.get("terrain/1/2/3").await.as_deref(),
            Some(&b"payload"[..])
        );
    }

    #[tokio::test]
    async fn an_absent_key_is_a_miss_not_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(config(dir.path()))
            .await
            .expect("store");
        assert!(store.get("never/written").await.is_none());
    }

    #[tokio::test]
    async fn keys_do_not_collide() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(config(dir.path()))
            .await
            .expect("store");
        store.put("a", Bytes::from_static(b"first"), None).await;
        store.put("b", Bytes::from_static(b"second"), None).await;
        assert_eq!(store.get("a").await.as_deref(), Some(&b"first"[..]));
        assert_eq!(store.get("b").await.as_deref(), Some(&b"second"[..]));
    }

    #[tokio::test]
    async fn an_expired_entry_is_a_miss() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(config(dir.path()))
            .await
            .expect("store");
        // Already stale when written: no sleeping in tests, and the boundary
        // is what matters.
        store
            .put("stale", Bytes::from_static(b"old"), Some(Duration::ZERO))
            .await;
        assert!(store.get("stale").await.is_none());
    }

    #[tokio::test]
    async fn a_live_entry_outlives_its_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(config(dir.path()))
            .await
            .expect("store");
        store
            .put(
                "fresh",
                Bytes::from_static(b"new"),
                Some(Duration::from_secs(3600)),
            )
            .await;
        assert_eq!(store.get("fresh").await.as_deref(), Some(&b"new"[..]));
    }

    #[tokio::test]
    async fn a_default_ttl_covers_origins_that_state_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(StoreConfig {
            default_ttl: Some(Duration::ZERO),
            ..config(dir.path())
        })
        .await
        .expect("store");
        // The origin said nothing, so the store's own policy applies.
        store.put("silent", Bytes::from_static(b"x"), None).await;
        assert!(store.get("silent").await.is_none());
    }

    /// An entry past its lifetime is a miss for `get` — the caller asks the
    /// origin — but is never dropped by the read: offline, the origin cannot
    /// answer, and the expired copy is the ground there is. Dropping it on
    /// read destroyed tiles the disk held the moment the network went away.
    #[tokio::test]
    async fn an_expired_entry_is_kept_for_when_the_origin_cannot_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FoyerStore::with_config(StoreConfig {
            default_ttl: Some(Duration::ZERO),
            ..config(dir.path())
        })
        .await
        .expect("store");
        store.put("old", Bytes::from_static(b"ground"), None).await;
        assert!(store.get("old").await.is_none(), "expired, so a miss");
        assert!(store.get("old").await.is_none(), "still a miss");
        assert_eq!(
            store.get_stale("old").await.as_deref(),
            Some(&b"ground"[..]),
            "the read dropped the expired copy"
        );
        assert!(store.holds("old"), "the index forgot it");
    }

    #[test]
    fn a_deadline_never_wraps_into_an_instant_expiry() {
        let far = Deadline::in_(Some(Duration::from_secs(u64::MAX)), 1_000);
        assert!(!far.has_passed(u64::MAX - 1), "a huge ttl must not expire");
        assert_eq!(Deadline::in_(None, 1_000), Deadline::NEVER);
        assert!(!Deadline::NEVER.has_passed(u64::MAX));
    }

    #[test]
    fn the_stamp_round_trips_and_rejects_a_short_entry() {
        let stored = Stamped::join(Deadline(42), b"payload");
        let (deadline, payload) = Stamped::split(&stored).expect("split");
        assert_eq!((deadline, payload), (Deadline(42), &b"payload"[..]));
        assert!(Stamped::split(b"short").is_none(), "truncated entry");
    }

    /// The reason the disk tier exists: a second run must start warm. A store
    /// that only ever answered from its memory tier would pass every other test
    /// here and still lose everything on restart.
    #[tokio::test]
    async fn entries_survive_reopening_the_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A memory tier far smaller than the payload, so serving it back cannot
        // be RAM answering: it has to come off the disk.
        let cfg = StoreConfig {
            memory_bytes: 4 << 10,
            ..config(dir.path())
        };
        let payload = Bytes::from(vec![7u8; 512 << 10]);

        let first = FoyerStore::with_config(cfg.clone()).await.expect("store");
        first.put("persisted", payload.clone(), None).await;
        first.close().await.expect("flush");
        drop(first);

        let second = FoyerStore::with_config(cfg).await.expect("reopen");
        assert_eq!(
            second.get("persisted").await,
            Some(payload),
            "the disk tier did not survive a reopen"
        );
    }

    /// Why [`FoyerStore::close`] exists at all. A dropped store loses whatever
    /// had not reached the disk yet — which is the fate of any process killed
    /// rather than shut down, and was silently the fate of the viewer until it
    /// learned to flush on exit.
    ///
    /// The kill is modelled, not raced. Foyer's flusher is a task on the
    /// runtime that built the store, and it outlives the store's handles:
    /// once the last one is dropped it drains its queue and shuts down
    /// gracefully, so a store merely dropped inside a runtime that keeps
    /// running does reach the disk — whenever the flusher is next scheduled,
    /// sometimes before the reopen, sometimes not, which is how this test
    /// once failed on CI. Nothing awaits that drain, though: a process that
    /// is killed, or that returns from `main` and tears its runtime down,
    /// never gets it. So the first store lives on a runtime of its own, the
    /// put is the last thing that runtime polls (nothing awaits after it, so
    /// no task runs in between), and the runtime is then torn down with the
    /// flusher's work still queued. The same kill after `close()` keeps the entry: what is lost
    /// is lost for want of `close`, not to the way the process died.
    #[test]
    fn a_store_that_is_never_closed_loses_its_entries() {
        fn found_after_a_kill(closed: bool) -> Option<Bytes> {
            let dir = tempfile::tempdir().expect("tempdir");
            let cfg = StoreConfig {
                memory_bytes: 4 << 10,
                ..config(dir.path())
            };
            let payload = Bytes::from(vec![9u8; 512 << 10]);
            let runtime = || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime")
            };

            let dying = runtime();
            dying.block_on(async {
                let first = FoyerStore::with_config(cfg.clone()).await.expect("store");
                first.put("dropped", payload.clone(), None).await;
                if closed {
                    first.close().await.expect("flush");
                }
            });
            // The kill: every task still queued on the runtime, the flusher
            // among them, is dropped without being polled again.
            drop(dying);

            runtime().block_on(async {
                let second = FoyerStore::with_config(cfg).await.expect("reopen");
                let found = second.get("dropped").await;
                assert!(
                    found.is_none() || found.as_ref() == Some(&payload),
                    "a torn entry read back"
                );
                found
            })
        }

        assert!(
            found_after_a_kill(true).is_some(),
            "closed before the kill: the entry must be on the disk"
        );
        assert_eq!(
            found_after_a_kill(false),
            None,
            "if this now survives a kill, foyer writes as it goes and close() is optional"
        );
    }

    /// The disk tier's count follows the store: a tile put is counted at
    /// its level; a tile whose disk block is reclaimed leaves the count —
    /// which is, once settled, exactly what the index holds.
    #[tokio::test]
    async fn a_tile_reclaimed_from_the_disk_leaves_the_count() {
        let dir = tempfile::tempdir().expect("dir");
        let store = FoyerStore::keeping(StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 1 << 20,
            disk_bytes: 64 << 20,
            default_ttl: None,
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
        })
        .await
        .expect("store");
        const TILES: usize = 150;
        const FIRST: usize = 30;
        let key = |i: usize| format!("img/t/10/{i}/0");
        let settle_all = || {
            for _ in 0..10 {
                let mut by = tuile_core::budget::ByLevel::default();
                store.stored("img/t", &mut by);
            }
        };
        // A first lot, on the disk and settled: the memory tier's word
        // about them is spent, so only the disk's reclaim can tell when
        // they go.
        for i in 0..FIRST {
            store
                .put(&key(i), Bytes::from(vec![i as u8; 1 << 20]), None)
                .await;
        }
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            settle_all();
        }
        for i in FIRST..TILES {
            store
                .put(&key(i), Bytes::from(vec![i as u8; 1 << 20]), None)
                .await;
        }
        store
            .put("img/t/11/0/0", tuile_core::storage::ABSENT, None)
            .await;
        let counted = || {
            let mut by = tuile_core::budget::ByLevel::default();
            assert!(store.stored("img/t", &mut by), "a store with a ledger");
            (by[10][0] as usize, by[10][1], by[11][0])
        };
        let held = || (0..TILES).filter(|i| store.holds(&key(*i))).count();
        let mut last = (TILES, 0, 0);
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            last = counted();
            if last.0 < TILES && last.0 == held() {
                break;
            }
        }
        assert!(last.0 < TILES, "the disk let go of nothing? {last:?}");
        assert!(
            (0..FIRST).any(|i| !store.holds(&key(i))),
            "the first lot was reclaimed"
        );
        assert!(last.0 > 0, "nothing counted");
        assert_eq!(last.0, held(), "the count is what the index holds");
        assert_eq!(last.1, last.0 as u64 * (1 << 20), "and their bytes");
        assert_eq!(last.2, 0, "an absence is not a tile");
    }

    /// A tile the memory tier lets go of while its write to the disk is
    /// still queued is not on the disk's index yet, and is not gone: the
    /// count must not ask the index at that moment. Counted all along (the
    /// disk is large enough to reclaim nothing), every tile is still counted
    /// once the writes have landed.
    #[tokio::test]
    async fn a_tile_whose_write_is_queued_stays_counted() {
        let dir = tempfile::tempdir().expect("dir");
        let store = FoyerStore::keeping(StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 1 << 20,
            disk_bytes: 1 << 30,
            default_ttl: None,
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
        })
        .await
        .expect("store");
        const TILES: usize = 100;
        let key = |i: usize| format!("img/q/10/{i}/0");
        let counted = || {
            let mut by = tuile_core::budget::ByLevel::default();
            assert!(store.stored("img/q", &mut by), "a store with a ledger");
            by[10][0] as usize
        };
        for i in 0..TILES {
            store
                .put(&key(i), Bytes::from(vec![i as u8; 1 << 20]), None)
                .await;
            // The budget asks all the time, while the disk is behind.
            counted();
        }
        store.cache.storage().wait().await;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            counted();
        }
        let held = (0..TILES).filter(|i| store.holds(&key(*i))).count();
        assert!(held > 0, "the disk took some of the writes");
        assert_eq!(counted(), held, "and the count has all of them");
    }

    /// The count survives the store being closed and opened again.
    #[tokio::test]
    async fn the_count_is_kept_between_runs() {
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 1 << 20,
            disk_bytes: 256 << 20,
            default_ttl: None,
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
        };
        let first = FoyerStore::keeping(cfg()).await.expect("store");
        for i in 0..10 {
            first
                .put(
                    &format!("mesh/m/7/{i}/0"),
                    Bytes::from(vec![1u8; 4096]),
                    None,
                )
                .await;
        }
        first.close().await.expect("closed");
        drop(first);
        let second = FoyerStore::keeping(cfg()).await.expect("reopened");
        let mut by = tuile_core::budget::ByLevel::default();
        second.stored("mesh/m", &mut by);
        assert_eq!(by[7], [10, 10 * 4096]);
    }

    #[test]
    fn the_default_directory_is_namespaced() {
        assert!(default_cache_dir().ends_with("tuile"));
    }

    /// A film's worth of blocks — hundreds of entries of several hundred
    /// kilobytes, more in all than the memory tier — put as fast as they
    /// come, the store closed, and reopened: how many are still there.
    async fn blocks_found_after_reopening(keeping: bool, count: usize, each: usize) -> usize {
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            default_ttl: None,
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
        };
        let first = if keeping {
            FoyerStore::keeping(cfg()).await
        } else {
            FoyerStore::with_config(cfg()).await
        }
        .expect("store");
        for i in 0..count {
            first
                .put(
                    &format!("block/{i}"),
                    Bytes::from(vec![i as u8; each]),
                    None,
                )
                .await;
            // As a reader's blocks arrive: one at a time, the runtime free
            // in between to write what it was handed.
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        first.close().await.expect("close");
        drop(first);
        let second = FoyerStore::with_config(cfg()).await.expect("store");
        let mut found = 0;
        for i in 0..count {
            if second
                .get(&format!("block/{i}"))
                .await
                .is_some_and(|b| b.len() == each && b[0] == i as u8)
            {
                found += 1;
            }
        }
        found
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_keeping_store_has_every_block_after_it_is_reopened() {
        assert_eq!(
            blocks_found_after_reopening(true, 530, 700 << 10).await,
            530
        );
    }

    /// A warm relaunch over a viewer's store: a session's tiles — 1 537, the
    /// count a warm relaunch measured fetching again — put as they arrive,
    /// all of them still in the memory tier when the store is flushed on the
    /// way out, then the store opened again by the next launch. Every tile is
    /// there: what the index answers absent the next launch fetches.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_flushed_viewer_store_has_every_tile_on_the_next_launch() {
        const TILES: usize = 1_537;
        const EACH: usize = 64 << 10;
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            default_ttl: None,
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
        };
        let first = SuspendableStore::open(cfg()).await.expect("store");
        for i in 0..TILES {
            first
                .put(&format!("tile/{i}"), Bytes::from(vec![i as u8; EACH]), None)
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        first.close().await.expect("flushed");
        drop(first);
        let next = SuspendableStore::open(cfg()).await.expect("reopened");
        let mut held = 0;
        let mut found = 0;
        for i in 0..TILES {
            let key = format!("tile/{i}");
            held += usize::from(next.holds(&key));
            if next
                .get(&key)
                .await
                .is_some_and(|b| b.len() == EACH && b[0] == i as u8)
            {
                found += 1;
            }
        }
        next.close().await.expect("closed");
        assert_eq!((held, found), (TILES, TILES), "(indexed, read back)");
    }

    /// Measured, not asserted: what the default store keeps of the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_a_store_that_writes_on_eviction_keeps_of_the_same() {
        let found = blocks_found_after_reopening(false, 530, 700 << 10).await;
        println!("write on eviction: {found} of 530 found after reopening");
    }

    /// Puts `sizes` into a keeping store as fast as they come, closes it,
    /// reopens it, and counts the blocks read back whole. Returns the blocks
    /// found and the writes the library says it dropped, and prints both
    /// before any verdict.
    async fn keeping_round_trip(write_buffer_bytes: usize, sizes: &[usize]) -> (usize, u64) {
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            default_ttl: None,
            write_buffer_bytes,
        };
        let first = FoyerStore::keeping(cfg()).await.expect("store");
        for (i, each) in sizes.iter().enumerate() {
            first
                .put(
                    &format!("block/{i}"),
                    Bytes::from(vec![i as u8; *each]),
                    None,
                )
                .await;
        }
        first.close().await.expect("close");
        let dropped = first.dropped_writes();
        drop(first);
        let second = FoyerStore::with_config(cfg()).await.expect("store");
        let mut found = 0;
        for (i, each) in sizes.iter().enumerate() {
            if second
                .get(&format!("block/{i}"))
                .await
                .is_some_and(|b| b.len() == *each && b[0] == i as u8)
            {
                found += 1;
            }
        }
        println!(
            "keeping store, buffer {} MiB: {found} of {} blocks found, {dropped} writes dropped by the library",
            write_buffer_bytes >> 20,
            sizes.len()
        );
        (found, dropped)
    }

    /// The film's blocks with no pause between them: a reader that is ahead
    /// of the disk. The store must hold the writer back, never forget a
    /// block: found whole, and nothing counted as dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_keeping_store_has_every_block_when_they_are_put_as_fast_as_they_come() {
        let sizes = vec![700 << 10; 530];
        assert_eq!(
            keeping_round_trip(StoreConfig::WRITE_BUFFER, &sizes).await,
            (530, 0),
            "(blocks found, writes dropped)"
        );
    }

    /// Blocks of every size, small ones between large ones, and one entry
    /// just under the buffer: a window of the writer's puts is a different
    /// sum every time, and the bound holds for all of them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_keeping_store_has_every_block_of_mixed_sizes_up_to_the_buffer() {
        const BUFFER: usize = 8 << 20;
        let steps = [1 << 10, 300 << 10, 2 << 20, 5 << 10, 1536 << 10, 64 << 10];
        let mut sizes: Vec<usize> = (0..300).map(|i| steps[i % steps.len()]).collect();
        // Just under the bound: the header and the keys take less than this.
        sizes[100] = BUFFER - (16 << 10);
        sizes[101] = 1 << 10;
        let count = sizes.len();
        assert_eq!(
            keeping_round_trip(BUFFER, &sizes).await,
            (count, 0),
            "(blocks found, writes dropped)"
        );
    }

    /// An entry the disk tier can never write must not vanish unseen: it stays
    /// in memory, is counted where a host reads it, and costs the others
    /// nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_entry_larger_than_the_buffer_is_refused_counted_and_kept_in_memory() {
        const BUFFER: usize = 8 << 20;
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            write_buffer_bytes: BUFFER,
            ..config(dir.path())
        };
        let first = FoyerStore::keeping(cfg()).await.expect("store");
        let huge = Bytes::from(vec![5u8; BUFFER]);
        first.put("huge", huge.clone(), None).await;
        for i in 0..40u8 {
            first
                .put(&format!("small/{i}"), Bytes::from(vec![i; 500 << 10]), None)
                .await;
        }
        let in_memory = first.get("huge").await.is_some_and(|b| b == huge);
        first.close().await.expect("close");
        let (refused, dropped) = (first.refused_writes(), first.dropped_writes());
        drop(first);
        let second = FoyerStore::with_config(cfg()).await.expect("reopen");
        let mut found = 0;
        for i in 0..40u8 {
            found += usize::from(
                second
                    .get(&format!("small/{i}"))
                    .await
                    .is_some_and(|b| b.len() == 500 << 10 && b[0] == i),
            );
        }
        println!("refused {refused}, dropped {dropped}, {found} of 40 small blocks found");
        assert_eq!(
            (in_memory, refused, dropped, found),
            (true, 1, 0, 40),
            "(refused entry served from memory, refused, dropped, small blocks found)"
        );
    }

    /// The bound is the library's, to the byte: an entry whose footprint is
    /// the whole buffer is written, alone and between others, and one byte
    /// more is refused. A header or a page rounding the arithmetic got wrong
    /// would drop the first or refuse nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_largest_entry_that_fits_the_buffer_is_written_and_the_next_byte_is_refused() {
        const BUFFER: usize = 8 << 20;
        let key = "block/x";
        let fits = BUFFER - (ENTRY_HEADER_BYTES + 16 + key.len() + Stamped::PREFIX);
        assert_eq!(footprint(key, Stamped::PREFIX + fits), BUFFER);
        assert_eq!(footprint(key, Stamped::PREFIX + fits + 1), BUFFER + PAGE);
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            write_buffer_bytes: BUFFER,
            ..config(dir.path())
        };
        let first = FoyerStore::keeping(cfg()).await.expect("store");
        for i in 0..3u8 {
            first
                .put(&format!("before/{i}"), Bytes::from(vec![i; 1 << 20]), None)
                .await;
        }
        first.put(key, Bytes::from(vec![9u8; fits]), None).await;
        first
            .put(&format!("{key}2"), Bytes::from(vec![8u8; fits + 1]), None)
            .await;
        first
            .put("after", Bytes::from(vec![7u8; 1 << 20]), None)
            .await;
        first.close().await.expect("close");
        let (refused, dropped) = (first.refused_writes(), first.dropped_writes());
        drop(first);
        let second = FoyerStore::with_config(cfg()).await.expect("reopen");
        let whole = |b: Option<Bytes>, len: usize, byte: u8| {
            b.is_some_and(|b| b.len() == len && b[0] == byte)
        };
        let fit = whole(second.get(key).await, fits, 9);
        let after = whole(second.get("after").await, 1 << 20, 7);
        println!("refused {refused}, dropped {dropped}, largest found {fit}, after found {after}");
        assert_eq!((refused, dropped, fit, after), (1, 0, true, true));
    }

    #[tokio::test]
    async fn a_keeping_store_refuses_a_buffer_that_holds_no_entry() {
        let dir = tempfile::tempdir().expect("dir");
        let built = FoyerStore::keeping(StoreConfig {
            write_buffer_bytes: PAGE - 1,
            ..config(dir.path())
        })
        .await;
        assert!(built.is_err_and(|e| !e.is_transient()));
    }

    /// What a writer meets when the disk is slower than it is.
    #[derive(Debug)]
    struct Stalled {
        longest_put: Duration,
        skipped: u64,
        dropped: u64,
        found: usize,
        /// Skipped keys waiting for `close`, and entries the memory tier
        /// held, when the puts were done.
        held_keys: usize,
        in_memory: usize,
    }

    /// How long the disk tier's flusher is held: the writer's disk is slower
    /// than the writer by this much. It stands for any slow disk, and is the
    /// yardstick of "did not wait": a put that waited for the disk waited for
    /// this, a put that did not took the time to copy its entry.
    const STALL: Duration = Duration::from_millis(1000);

    /// Puts `count` entries of 1 MiB as fast as they come into a keeping store
    /// with the smallest buffer of the tests (4 MiB) while the disk tier's
    /// flusher is held for [`STALL`]; closes it, reopens it as a cache and
    /// counts the entries found whole. Prints the figures before any verdict.
    async fn against_a_stalled_disk(
        promise: Promise,
        memory_bytes: usize,
        count: usize,
    ) -> Stalled {
        const EACH: usize = 1 << 20;
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes,
            disk_bytes: 4 << 30,
            default_ttl: None,
            write_buffer_bytes: 4 << 20,
        };
        let hold = foyer_storage::test_utils::Switch::default();
        hold.on();
        let store = FoyerStore::build(
            cfg(),
            foyer::HybridCachePolicy::WriteOnInsertion,
            promise,
            Some(hold.clone()),
        )
        .await
        .expect("store");
        // The disk comes back after STALL, and is nudged awake: a held
        // flusher looks at its switch only when something reaches it.
        let release = {
            let (store, hold) = (store.clone(), hold.clone());
            tokio::spawn(async move {
                tokio::time::sleep(STALL).await;
                hold.off();
                store.cache.storage().wait().await;
            })
        };
        let mut longest_put = Duration::ZERO;
        for i in 0..count {
            let began = std::time::Instant::now();
            store
                .put(
                    &format!("block/{i}"),
                    Bytes::from(vec![i as u8; EACH]),
                    None,
                )
                .await;
            longest_put = longest_put.max(began.elapsed());
        }
        let held_keys = store.held_keys();
        let in_memory = store.cache.memory().usage() / (EACH + Stamped::PREFIX);
        store.close().await.expect("close");
        release.await.expect("release");
        let (skipped, dropped) = (store.skipped_writes(), store.dropped_writes());
        drop(store);
        let reopened = FoyerStore::with_config(cfg()).await.expect("reopen");
        let mut found = 0;
        for i in 0..count {
            found += usize::from(
                reopened
                    .get(&format!("block/{i}"))
                    .await
                    .is_some_and(|b| b.len() == EACH && b[0] == i as u8),
            );
        }
        let figures = Stalled {
            longest_put,
            skipped,
            dropped,
            found,
            held_keys,
            in_memory,
        };
        println!("{promise:?}, disk held {STALL:?}, {count} puts: {figures:?}");
        figures
    }

    /// The viewer's contract: no put waits for the disk, the library's buffer
    /// never overflows, and what the disk could not take is kept by the memory
    /// tier and written by `close`. With the buffer at 4 MiB and 1 MiB entries
    /// exactly three fit while the disk is held, so every other put is
    /// skipped, to the entry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_store_that_never_delays_a_put_does_not_wait_for_a_slow_disk() {
        const COUNT: usize = 48;
        let fit = (4 << 20) / footprint("block/0", Stamped::PREFIX + (1 << 20));
        let got = against_a_stalled_disk(Promise::NeverDelayAPut, 256 << 20, COUNT).await;
        assert!(
            got.longest_put < STALL / 2,
            "a put waited for the disk: {:?}",
            got.longest_put
        );
        assert_eq!(
            (got.skipped, got.dropped, got.found),
            ((COUNT - fit) as u64, 0, COUNT),
            "(skipped, dropped by the library, found after reopening)"
        );
    }

    /// The same, when the memory tier cannot hold what was skipped: some of
    /// those entries are lost, by rule and counted. What is lost is never more
    /// than what was skipped, and nothing else is: found is at least put minus
    /// skipped, to the entry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_a_never_delaying_store_skipped_and_could_not_hold_is_the_count() {
        const COUNT: usize = 48;
        let got = against_a_stalled_disk(Promise::NeverDelayAPut, 1 << 20, COUNT).await;
        assert!(
            got.longest_put < STALL / 2,
            "a put waited: {:?}",
            got.longest_put
        );
        let lost = (COUNT - got.found) as u64;
        assert_eq!(got.dropped, 0, "the library's buffer overflowed");
        assert!(
            0 < lost && lost <= got.skipped,
            "lost {lost} of {COUNT}, skipped {}: some skipped entries were beyond the memory tier, none else",
            got.skipped
        );
    }

    /// A viewer left open over a slow disk must not keep every key it ever
    /// skipped: the set `close` writes from holds no more keys than the memory
    /// tier holds entries, and `close` writes exactly those.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_skipped_keys_are_bounded_by_what_the_memory_tier_holds() {
        const COUNT: usize = 48;
        let accepted = (4 << 20) / footprint("block/0", Stamped::PREFIX + (1 << 20));
        let got = against_a_stalled_disk(Promise::NeverDelayAPut, 1 << 20, COUNT).await;
        assert!(
            got.skipped as usize > got.in_memory,
            "the memory tier held {} of {} skipped",
            got.in_memory,
            got.skipped
        );
        assert!(
            got.held_keys <= got.in_memory,
            "{} keys kept for {} entries in memory",
            got.held_keys,
            got.in_memory
        );
        assert_eq!(
            got.found,
            accepted + got.held_keys,
            "close writes exactly the skipped entries the memory tier held"
        );
    }

    /// At an easy pace the disk keeps up: nothing is skipped, everything found.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_store_that_never_delays_a_put_skips_nothing_at_an_easy_pace() {
        const COUNT: usize = 530;
        const EACH: usize = 100 << 10;
        let dir = tempfile::tempdir().expect("dir");
        let cfg = || StoreConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 256 << 20,
            disk_bytes: 4 << 30,
            default_ttl: None,
            write_buffer_bytes: 8 << 20,
        };
        let first = FoyerStore::never_delaying(cfg()).await.expect("store");
        for i in 0..COUNT {
            first
                .put(
                    &format!("block/{i}"),
                    Bytes::from(vec![i as u8; EACH]),
                    None,
                )
                .await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        first.close().await.expect("close");
        let (skipped, dropped) = (first.skipped_writes(), first.dropped_writes());
        drop(first);
        let second = FoyerStore::with_config(cfg()).await.expect("reopen");
        let mut found = 0;
        for i in 0..COUNT {
            found += usize::from(
                second
                    .get(&format!("block/{i}"))
                    .await
                    .is_some_and(|b| b.len() == EACH && b[0] == i as u8),
            );
        }
        println!("never delaying, 2 ms pace: skipped {skipped}, dropped {dropped}, found {found} of {COUNT}");
        assert_eq!((skipped, dropped, found), (0, 0, COUNT));
    }
}
