// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The content-store seam: a byte-oriented cache a loader can consult before
//! doing expensive work, and populate after.
//!
//! This is a **trait only**. This crate neither opens files nor allocates a cache
//! — it states the contract and leaves the tiers to the host, exactly as it
//! does for [`TileFetcher`](crate::fetch::TileFetcher). Native hosts back it
//! with memory + disk (`tuile-storage-foyer`); a browser host can back the same
//! trait with IndexedDB or the Cache API, or simply pass no store at all.
//!
//! # Why bytes
//!
//! Callers cache payloads **as served** — an encoded image, a quantized-mesh
//! tile — not decoded ones. Decoded is an order of magnitude larger (a 20 KiB
//! JPEG becomes 256 KiB of RGBA) and it drops what decoding reveals: a terrain
//! tile's `metadata` extension is what tells a traversal its descendants exist,
//! and a cache of decoded meshes would hand back geometry with nothing to say
//! about what lies below it. Storing the bytes and decoding on the way out
//! costs microseconds and keeps both properties.
//!
//! So the store stays dumb: opaque bytes under caller-chosen keys. That is what
//! makes it pluggable — see the engine's `CachedImagery` and `CachedTerrain`
//! for the two callers that use it.

use bytes::Bytes;
use std::time::Duration;

/// The levels a store's ledger counts by. The graphics budget's own number of
/// levels, which the engine asserts equal to this one at compile time.
pub const LEVELS: usize = 25;

/// `[tiles, bytes]` by level: see [`ContentStore::stored`].
pub type ByLevel = [[u64; 2]; LEVELS];

/// A byte cache keyed by opaque strings.
///
/// Implementations are caches, not databases: a `get` may miss at any time (an
/// eviction, a cold start, a store that silently dropped the entry), and every
/// caller must be able to recompute the value. Failures are misses — a store
/// that cannot answer must not fail the load that consulted it.
///
/// Keys are namespaced by the caller. A persistent store outlives the dataset
/// that filled it, so include enough to keep two datasets apart (the source,
/// the layer version, the tile coordinate).
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait ContentStore: Send + Sync {
    /// The stored bytes, or `None` on any miss.
    async fn get(&self, key: &str) -> Option<Bytes>;

    /// Offers bytes to the store, to be served for at most `ttl`.
    ///
    /// Best effort: a store may decline (too large, disk full, read-only) and
    /// the caller carries on regardless. `ttl` is the origin's own statement,
    /// forwarded unchanged — see [`Fetched`](crate::fetch::Fetched). `None`
    /// means the origin said nothing, and the store applies its own policy;
    /// it does not mean "do not store".
    ///
    /// Expiry is the store's business, not the core's: reading a clock needs a
    /// platform, and this crate compiles to wasm.
    async fn put(&self, key: &str, value: Bytes, ttl: Option<Duration>);

    /// The value under `key` even past the lifetime it was written with: what
    /// a cached source serves when the origin cannot answer (offline, a
    /// timeout, a 5xx), rather than nothing. A tile that expired is still the
    /// right ground, and soft or stale ground beats a hole. `None` when the
    /// store holds nothing under `key`, or keeps nothing past its lifetime
    /// (the default).
    async fn get_stale(&self, key: &str) -> Option<Bytes> {
        let _ = key;
        None
    }

    /// What the store can say of a value **without reading it**: whether it
    /// holds one, a digest of its bytes and, for an image, its size.
    ///
    /// For a caller that names values and uses none of their bytes — a bake
    /// that records which tiles a frame drapes, and composes nothing. The
    /// default knows nothing ([`Stamp::Unknown`]), and a caller told that
    /// reads the value as it always has: a store that answers is an
    /// optimisation, never a different result.
    async fn stamp(&self, key: &str) -> Stamp {
        let _ = key;
        Stamp::Unknown
    }

    /// Whether the store holds a value under `key`, asked of its index
    /// **without reading the value, synchronously**: the graphics budget's
    /// presence oracle (spec §4b), asked of every resource it is about to
    /// schedule, so that nothing held locally is fetched from the network
    /// again (I14). A hint, never a promise: a `get` may still miss. The
    /// default knows of nothing.
    fn holds(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// What the store holds of the tiles whose keys are
    /// `{group}/{level}/{x}/{y}`, by level — `[tiles, bytes]` added into
    /// `out` — from its own ledger of what it inserted and let go,
    /// **synchronously and without reading anything**: the disk tier of
    /// the budget window and of `tuile_tier_*`. An absence remembered is
    /// not a tile. `false` (the default) for a store that keeps no such
    /// ledger: its tier is not known.
    fn stored(&self, group: &str, out: &mut ByLevel) -> bool {
        let _ = (group, out);
        false
    }
}

/// The group and level of a tile's key, `{group}/{level}/{x}/{y}`, as the
/// stores' ledgers file it ([`ContentStore::stored`]); none for a key of
/// another shape or a level past the budget's.
pub fn tile_key_level(key: &str) -> Option<(&str, usize)> {
    let mut parts = key.rsplitn(4, '/');
    let y = parts.next()?;
    let x = parts.next()?;
    let level = parts.next()?;
    let group = parts.next()?;
    y.parse::<u64>().ok()?;
    x.parse::<u64>().ok()?;
    let level = level.parse::<usize>().ok()?;
    (level < LEVELS && !group.is_empty()).then_some((group, level))
}

/// What a store knows of a value it was not asked to read: see
/// [`ContentStore::stamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stamp {
    /// Nothing: read the value.
    Unknown,
    /// The store remembers the origin's "there is nothing here" — what
    /// [`ABSENT`] stands for in a `get`.
    Absent,
    /// The store holds the value.
    Present(ValueStamp),
}

/// A stored value, described: see [`ContentStore::stamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValueStamp {
    /// FNV-1a, 64 bits, over the bytes a `get` would return.
    pub digest: u64,
    /// The image's size in pixels, as its header states.
    pub width: u32,
    pub height: u32,
}

/// How long an origin's "there is nothing here" is believed.
///
/// A week, the same as real content. A basemap's coverage does not change on a
/// shorter horizon than its pixels do, and the levels this actually bites at —
/// the coarse pyramid over oceans and poles — will not be published at all.
/// Treating an absence as more perishable than a presence would only mean
/// re-asking for tiles that have never existed.
pub const ABSENCE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The sentinel an absence is stored as.
///
/// Empty, which is unambiguous: no imagery tile and no quantized mesh is zero
/// bytes, so a stored empty value can only mean one thing. Storing it at all is
/// the point — a 404 that is not remembered is asked again on every run, for
/// ever. Measured over a warm-up of the coarse pyramid: 1630 of 4094 tiles came
/// back missing on the first pass and *the same 1630* on the second, because
/// only successes were being kept.
pub const ABSENT: Bytes = Bytes::from_static(b"");

/// Whether a stored value is the absence marker rather than content.
pub fn is_absent(value: &Bytes) -> bool {
    value.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemStore {
        entries: Mutex<HashMap<String, Bytes>>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
    impl ContentStore for MemStore {
        async fn get(&self, key: &str) -> Option<Bytes> {
            self.entries.lock().expect("lock").get(key).cloned()
        }
        async fn put(&self, key: &str, value: Bytes, _ttl: Option<Duration>) {
            self.entries
                .lock()
                .expect("lock")
                .insert(key.to_owned(), value);
        }
    }

    /// A tile's key is filed by its group and level; anything else is
    /// not a tile.
    #[test]
    fn a_tile_key_has_a_group_and_a_level() {
        assert_eq!(
            tile_key_level("img/bing-aerial/12/2100/1450"),
            Some(("img/bing-aerial", 12))
        );
        assert_eq!(
            tile_key_level("mesh/ion/cwt/3/1/2"),
            Some(("mesh/ion/cwt", 3))
        );
        assert_eq!(tile_key_level("img/x/99/1/2"), None, "past the levels");
        assert_eq!(tile_key_level("scheme/bing"), None);
        assert_eq!(tile_key_level("img/x/a/1/2"), None);
        assert_eq!(tile_key_level("12/1/2"), None, "no group");
    }

    #[test]
    fn the_trait_is_object_safe() {
        // The whole point of the seam: a host swaps one implementation for
        // another (foyer on native, IndexedDB in a browser) behind one Arc.
        let store: std::sync::Arc<dyn ContentStore> = std::sync::Arc::new(MemStore::default());
        futures_executor::block_on(async {
            assert!(store.get("absent").await.is_none());
            store.put("k", Bytes::from_static(b"v"), None).await;
            assert_eq!(store.get("k").await, Some(Bytes::from_static(b"v")));
        });
    }
}
