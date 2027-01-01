// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The terrain-source seam: an abstract provider of raw `.terrain` tile bytes,
//! keyed by quadtree coordinate. This crate stays I/O-free — it defines the
//! interface; an implementor (e.g. a Cesium-ion connector, a local file store,
//! an HTTP CDN) supplies the bytes. `tuile-planetary` consumes this trait, so
//! it never depends on any particular terrain backend or transport.

use async_trait::async_trait;

use std::sync::Arc;

use bytes::Bytes;

use crate::tiling::TileCoord;
use tuile_core::fetch::Fetched;
use tuile_core::storage::ContentStore;

/// Supplies the raw bytes of a quantized-mesh terrain tile — decoded of any
/// transfer or storage encoding, which only the implementor knows of
/// ([`crate::decode`](mod@crate::decode) reads raw tiles only). Transport-
/// and backend-agnostic:
/// the implementor decides HTTP, disk, ion bearer auth, etc.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait TerrainSource: Send + Sync {
    /// The tile's bytes, with the lifetime its origin stated — a decoded mesh
    /// is worth storing, and only the origin knows for how long.
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError>;

    /// Whether a local store holds the tile, asked of its index without
    /// reading it, synchronously: the graphics budget's presence oracle
    /// (see [`ContentStore::holds`]). The default knows of no store.
    fn holds(&self, coord: TileCoord) -> bool {
        let _ = coord;
        false
    }

    /// What a local store holds of this source's tiles, by level, added
    /// into `out`: see [`ContentStore::stored`]. The default knows of no
    /// store.
    fn stored(&self, out: &mut tuile_core::budget::ByLevel) -> bool {
        let _ = out;
        false
    }

    /// The vertices along a side of tile `coord`'s mesh, when the source
    /// makes it as a grid of heights and declares how many
    /// ([`tuile_core::tile_steps`]): what the graphics budget counts the
    /// tile at before it lands. **Synchronous, and never any I/O.** `None`
    /// where it cannot say — a server's quantized mesh has its own
    /// vertices, known once it is read — and for a tile it does not serve.
    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        let _ = coord;
        None
    }

    /// Who to credit for the tiles `drawn`, in the order a credits line
    /// reads them, each named once. **Nothing by default**: a source that
    /// states no credit adds no line, and a host that credits the relief
    /// itself is unaffected.
    ///
    /// `drawn` is what is **on screen**, not what was selected or asked
    /// for: a licence is owed for what a person is being shown, so a credit
    /// appears as a source's tiles arrive and goes when the camera leaves
    /// the ground it covers. Answered from the `layer.json` alone —
    /// **synchronous, and never any I/O** — because it is asked every
    /// frame.
    fn credits_for(&self, drawn: &[TileCoord]) -> Vec<std::sync::Arc<str>> {
        let _ = drawn;
        Vec::new()
    }
}

/// What the quadtree asks a source about the grid under a tile.
///
/// [`TerrainSource::vertices_per_side`] behind a handle the tree can hold.
/// The tree cannot hold the source itself — a source fetches, and a
/// traversal never does — but the grid a tile is built on decides that
/// tile's geometric error, which is the whole of what the traversal
/// refines on. So this, and nothing else of the source, crosses over.
///
/// **Synchronous, no I/O, and a function of the tile alone**: two
/// neighbours must be answered alike or the selection depends on which of
/// them was asked first.
pub trait TileGrid: Send + Sync + std::fmt::Debug {
    /// Vertices along a side of the tile at `coord`, as the source that
    /// serves it builds it. `None` where no source can say: a server's
    /// quantized mesh carries vertices of its own.
    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize>;
}

/// A terrain source's grid, as [`TileGrid`]: the one question of it the
/// quadtree asks, with the fetching left behind.
#[derive(Clone)]
pub struct SourceGrid(pub std::sync::Arc<dyn TerrainSource>);

impl std::fmt::Debug for SourceGrid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceGrid")
    }
}

impl TileGrid for SourceGrid {
    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        self.0.vertices_per_side(coord)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("terrain source: {0}")]
pub struct TerrainSourceError(pub String, pub Absence);

/// Whether a failure means "this tile does not exist" or "something went wrong".
///
/// The distinction is not cosmetic: an absence is a **fact about the data** and
/// is worth remembering, while a timeout or a torn connection is a fact about
/// this moment and must never be. Collapsing the two — which a plain string
/// does — means either re-asking for tiles that have never existed, on every
/// run for ever, or caching a network hiccup as though the planet had a hole in
/// it. Measured before this existed: 1630 of 4094 tiles came back missing on a
/// warm-up and *the same 1630* on the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absence {
    /// The source answered, and the answer was "there is nothing here".
    NoSuchTile,
    /// Anything else: a transport failure, a malformed payload, an auth error.
    Failed,
}

impl TerrainSourceError {
    /// A failure that says nothing about whether the tile exists.
    pub fn failed(message: impl Into<String>) -> Self {
        Self(message.into(), Absence::Failed)
    }

    /// The source's own statement that this tile does not exist.
    pub fn no_such_tile(message: impl Into<String>) -> Self {
        Self(message.into(), Absence::NoSuchTile)
    }

    /// Whether this is worth writing to a store.
    pub fn is_absence(&self) -> bool {
        self.1 == Absence::NoSuchTile
    }
}

/// Wraps a [`TerrainSource`] with a [`ContentStore`], so a tile served once is
/// not fetched again — across runs, if the store is persistent.
///
/// Caches the `.terrain` payload **as served**, never a decoded mesh. Beyond
/// the size difference, this is what keeps refinement correct: the quantized
/// mesh's `metadata` extension is what reveals a tile's descendants, and it is
/// recovered by decoding. A cache of decoded meshes would hand back geometry
/// with nothing to say about what lies below it, and the traversal would stall
/// at whatever depth the cache was read from.
///
/// Keys are tile coordinates, not URLs. A source whose URLs carry a rotating
/// access token would otherwise miss on every token refresh, for bytes that
/// never changed.
pub struct CachedTerrain<T> {
    inner: T,
    store: Arc<dyn ContentStore>,
    namespace: String,
}

impl<T: TerrainSource> CachedTerrain<T> {
    pub fn new(inner: T, store: Arc<dyn ContentStore>, namespace: impl Into<String>) -> Self {
        Self {
            inner,
            store,
            namespace: namespace.into(),
        }
    }

    fn key(&self, c: TileCoord) -> String {
        let TileCoord { level, x, y } = c;
        format!("mesh/{}/{level}/{x}/{y}", self.namespace)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<T: TerrainSource> TerrainSource for CachedTerrain<T> {
    fn holds(&self, coord: TileCoord) -> bool {
        self.store.holds(&self.key(coord))
    }

    /// The source's own: a store in front of it changes where the bytes
    /// come from, never who the relief belongs to.
    fn credits_for(&self, drawn: &[TileCoord]) -> Vec<std::sync::Arc<str>> {
        self.inner.credits_for(drawn)
    }

    fn stored(&self, out: &mut tuile_core::budget::ByLevel) -> bool {
        self.store.stored(&format!("mesh/{}", self.namespace), out)
    }

    fn vertices_per_side(&self, coord: TileCoord) -> Option<usize> {
        self.inner.vertices_per_side(coord)
    }

    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        let key = self.key(coord);
        let m = tuile_core::metrics::metrics();
        if let Some(bytes) = self.store.get(&key).await {
            m.store_hits.inc();
            // An absence remembered is still a hit: it answered without the
            // network, which is why it was stored.
            if tuile_core::storage::is_absent(&bytes) {
                return Err(TerrainSourceError::no_such_tile(format!(
                    "{}/{}/{} is not served",
                    coord.level, coord.x, coord.y
                )));
            }
            m.store_bytes_served.add(bytes.len() as u64);
            // The store already applied the lifetime this was written with.
            return Ok(Fetched::undated(bytes.to_vec()));
        }
        m.store_misses.inc();
        match self.inner.fetch_tile(coord).await {
            Ok(fetched) => {
                m.store_bytes_fetched.add(fetched.value.len() as u64);
                self.store
                    .put(&key, Bytes::from(fetched.value.clone()), fetched.ttl)
                    .await;
                Ok(fetched)
            }
            // The source says there is nothing here. Remembered, or every run
            // asks again — and over a coarse pyramid spanning oceans and poles
            // that is most of what a warm-up does: measured, 1630 of 4094 tiles
            // were missing on the first pass and *the same 1630* on the second.
            Err(e) if e.is_absence() => {
                m.terrain_absent.inc();
                tracing::debug!(z = coord.level, x = coord.x, y = coord.y, "terrain absent");
                self.store
                    .put(
                        &key,
                        tuile_core::storage::ABSENT,
                        Some(tuile_core::storage::ABSENCE_TTL),
                    )
                    .await;
                Err(e)
            }
            // The origin could not answer (offline, a timeout, a 5xx): the
            // copy past its lifetime, if the store kept one, is the ground
            // there is. Served as is; the next fetch that reaches the origin
            // replaces it.
            Err(e) => match self.store.get_stale(&key).await {
                Some(bytes) if !tuile_core::storage::is_absent(&bytes) => {
                    m.store_hits.inc();
                    m.store_bytes_served.add(bytes.len() as u64);
                    tracing::debug!(
                        z = coord.level,
                        x = coord.x,
                        y = coord.y,
                        "origin failed, stale tile served"
                    );
                    Ok(Fetched::undated(bytes.to_vec()))
                }
                _ => Err(e),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tuile_core::storage::ContentStore;

    #[derive(Default)]
    struct MemStore {
        entries: Mutex<HashMap<String, Bytes>>,
        writes: Mutex<Vec<(String, Option<std::time::Duration>)>>,
        /// Entries past their lifetime: a miss for `get`, kept for `get_stale`.
        expired: Mutex<HashMap<String, Bytes>>,
    }

    #[async_trait]
    impl ContentStore for MemStore {
        async fn get(&self, key: &str) -> Option<Bytes> {
            self.entries.lock().expect("lock").get(key).cloned()
        }
        async fn get_stale(&self, key: &str) -> Option<Bytes> {
            let fresh = self.entries.lock().expect("lock").get(key).cloned();
            fresh.or_else(|| self.expired.lock().expect("lock").get(key).cloned())
        }
        async fn put(&self, key: &str, value: Bytes, ttl: Option<std::time::Duration>) {
            self.entries
                .lock()
                .expect("lock")
                .insert(key.to_owned(), value);
            self.writes
                .lock()
                .expect("lock")
                .push((key.to_owned(), ttl));
        }
    }

    struct CountingTerrain {
        calls: Mutex<u32>,
        ttl: Option<std::time::Duration>,
    }

    #[async_trait]
    impl TerrainSource for CountingTerrain {
        async fn fetch_tile(&self, _c: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
            *self.calls.lock().expect("lock") += 1;
            Ok(Fetched {
                value: b"quantized-mesh".to_vec(),
                ttl: self.ttl,
            })
        }
    }

    fn cached(
        store: Arc<MemStore>,
        ttl: Option<std::time::Duration>,
    ) -> CachedTerrain<CountingTerrain> {
        CachedTerrain::new(
            CountingTerrain {
                calls: Mutex::new(0),
                ttl,
            },
            store,
            "test",
        )
    }

    /// An origin that cannot answer: offline.
    struct Offline;

    #[async_trait]
    impl TerrainSource for Offline {
        async fn fetch_tile(&self, _c: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
            Err(TerrainSourceError::failed("offline".to_owned()))
        }
    }

    /// Offline, a tile the store holds past its lifetime is served rather
    /// than failed: stale ground, never a hole.
    #[test]
    fn offline_an_expired_tile_is_served_stale() {
        let store = Arc::new(MemStore::default());
        let source =
            CachedTerrain::new(Offline, Arc::clone(&store) as Arc<dyn ContentStore>, "test");
        let c = TileCoord::new(3, 4, 5);
        store
            .expired
            .lock()
            .expect("lock")
            .insert(source.key(c), Bytes::from_static(b"old-mesh"));
        let got = futures_executor::block_on(source.fetch_tile(c)).expect("the stale tile");
        assert_eq!(got.value, b"old-mesh".to_vec());
        // And a tile the store never held is still the origin's failure.
        assert!(futures_executor::block_on(source.fetch_tile(TileCoord::new(3, 0, 0))).is_err());
    }

    #[test]
    fn a_cached_source_asks_the_origin_once() {
        let store = Arc::new(MemStore::default());
        let source = cached(store, None);
        let c = TileCoord::new(3, 4, 5);

        let first = futures_executor::block_on(source.fetch_tile(c)).expect("first");
        let second = futures_executor::block_on(source.fetch_tile(c)).expect("second");

        assert_eq!(first.value, second.value);
        let calls = *source.inner.calls.lock().expect("lock");
        assert_eq!(calls, 1, "origin asked {calls} times");
    }

    /// The payload must be the `.terrain` bytes as served: decoding them is
    /// what recovers the `metadata` extension, and so what lets the traversal
    /// refine past a cached tile.
    #[test]
    fn a_cached_source_stores_the_payload_as_served_with_its_ttl() {
        let store = Arc::new(MemStore::default());
        let ttl = Some(std::time::Duration::from_secs(3600));
        let source = cached(Arc::clone(&store), ttl);
        futures_executor::block_on(source.fetch_tile(TileCoord::new(3, 4, 5))).expect("fetch");

        let writes = store.writes.lock().expect("lock");
        let (key, written_ttl) = writes.first().expect("one write");
        assert_eq!(*written_ttl, ttl, "the origin's lifetime is forwarded");
        assert_eq!(
            store.entries.lock().expect("lock")[key],
            Bytes::from_static(b"quantized-mesh")
        );
    }

    /// Keyed by coordinate, not URL — a source whose URLs carry a rotating
    /// token would otherwise miss on every refresh, for identical bytes.
    #[test]
    fn keys_are_coordinates_and_namespaced() {
        let store = Arc::new(MemStore::default());
        let source = cached(store, None);
        assert_ne!(
            source.key(TileCoord::new(3, 4, 5)),
            source.key(TileCoord::new(3, 4, 6))
        );
        assert!(source.key(TileCoord::new(3, 4, 5)).contains("test"));
    }
}
