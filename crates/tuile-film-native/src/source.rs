// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a render reads: a film's packs and the tile store.
//!
//! Both are `Objects`, and both are read through a cache of chunks on disk
//! (`tuile_repository::Cached`), so a second render of the same film asks
//! the buckets for nothing but what changes; the chunks last read stay in
//! memory, so a tile is not a chunk read from disk. A counter sits on each
//! side of the cache: what the render asked for, and what went out for it.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use tuile_core::raster::TilingScheme;
use tuile_film::Pack;
use tuile_radiometry::FilmGrade;
use tuile_repository::tone::{film_grade, layer_is_graded};
use tuile_repository::{
    ArchivedTiles, Cached, DiskChunks, Entry, Listing, Objects, Read, RepoError, Revalidated,
    Revalidations, TileRepository, CHUNK,
};

use tuile_storage_foyer::{FoyerStore, Promise, StoreConfig};

use crate::Error;

/// Reads made and bytes read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reads {
    pub reads: u64,
    pub bytes: u64,
}

/// `Objects` that counts what is read through it.
pub struct Counting {
    inner: Arc<dyn Objects>,
    reads: AtomicU64,
    bytes: AtomicU64,
}

impl Counting {
    pub fn new(inner: Arc<dyn Objects>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        })
    }

    pub fn so_far(&self) -> Reads {
        Reads {
            reads: self.reads.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        }
    }

    fn count(&self, bytes: usize) {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

#[async_trait]
impl Objects for Counting {
    fn label(&self) -> String {
        self.inner.label()
    }
    async fn list(&self, prefix: &str) -> Result<Vec<Entry>, RepoError> {
        self.inner.list(prefix).await
    }
    async fn browse(&self, prefix: &str) -> Result<Listing, RepoError> {
        self.inner.browse(prefix).await
    }
    async fn size(&self, key: &str) -> Result<u64, RepoError> {
        self.inner.size(key).await
    }
    async fn read(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, RepoError> {
        let bytes = self.inner.read(key, range).await?;
        self.count(bytes.len());
        Ok(bytes)
    }
    async fn read_all(&self, key: &str) -> Result<Vec<u8>, RepoError> {
        let bytes = self.inner.read_all(key).await?;
        self.count(bytes.len());
        Ok(bytes)
    }
    async fn read_if_changed(&self, key: &str, known: Option<&str>) -> Result<Read, RepoError> {
        let read = self.inner.read_if_changed(key, known).await?;
        // A question is a read; only an object that came counts its bytes.
        self.count(match &read {
            Read::Changed { bytes, .. } => bytes.len(),
            Read::Unchanged => 0,
        });
        Ok(read)
    }
    /// Asked together, as the store behind answers them together; counted
    /// one by one, as the objects they are.
    async fn read_many_if_changed(
        &self,
        asked: &[(String, Option<String>)],
    ) -> Vec<Result<Read, RepoError>> {
        let read = self.inner.read_many_if_changed(asked).await;
        for one in read.iter().flatten() {
            self.count(match one {
                Read::Changed { bytes, .. } => bytes.len(),
                Read::Unchanged => 0,
            });
        }
        read
    }
}

/// Bytes of chunks kept in memory before the oldest are let go. A film's
/// tiles come from a few hundred chunks, read over and over; holding fewer
/// than it uses means reading each from disk, whole, again and again.
const HELD_BYTES: usize = 1 << 30;

/// A chunk kept in memory, by object key and chunk index.
type HeldChunk = ((String, u64), Arc<Vec<u8>>);

/// `Objects` with the chunks last read kept in memory, and ranges cut out
/// of them. A tile is a few kilobytes of a chunk of megabytes: asked of the
/// disk cache each time, every tile costs a chunk read and copied whole,
/// which is most of what reading from a warm cache would otherwise cost.
struct Held {
    behind: Arc<dyn Objects>,
    chunks: std::sync::Mutex<std::collections::VecDeque<HeldChunk>>,
    /// Sizes, believed for as long as this lives: one render.
    sizes: std::sync::Mutex<std::collections::HashMap<String, u64>>,
}

impl Held {
    async fn chunk(&self, key: &str, size: u64, index: u64) -> Result<Arc<Vec<u8>>, RepoError> {
        let held = self.chunks.lock().ok().and_then(|chunks| {
            chunks
                .iter()
                .find(|(at, _)| at.0 == key && at.1 == index)
                .map(|(_, bytes)| bytes.clone())
        });
        if let Some(bytes) = held {
            return Ok(bytes);
        }
        let range = index * CHUNK..((index + 1) * CHUNK).min(size);
        let bytes = Arc::new(self.behind.read(key, range).await?);
        if let Ok(mut chunks) = self.chunks.lock() {
            let mut held: usize = chunks.iter().map(|c| c.1.len()).sum();
            while held + bytes.len() > HELD_BYTES {
                match chunks.pop_front() {
                    Some(gone) => held -= gone.1.len(),
                    None => break,
                }
            }
            chunks.push_back(((key.to_string(), index), bytes.clone()));
        }
        Ok(bytes)
    }
}

#[async_trait]
impl Objects for Held {
    fn label(&self) -> String {
        self.behind.label()
    }
    async fn list(&self, prefix: &str) -> Result<Vec<Entry>, RepoError> {
        self.behind.list(prefix).await
    }
    async fn browse(&self, prefix: &str) -> Result<Listing, RepoError> {
        self.behind.browse(prefix).await
    }
    async fn size(&self, key: &str) -> Result<u64, RepoError> {
        if let Some(size) = self.sizes.lock().ok().and_then(|s| s.get(key).copied()) {
            return Ok(size);
        }
        let size = self.behind.size(key).await?;
        if let Ok(mut sizes) = self.sizes.lock() {
            sizes.insert(key.to_string(), size);
        }
        Ok(size)
    }
    async fn read(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, RepoError> {
        let size = self.size(key).await?;
        if range.end > size || range.start > range.end {
            return Err(RepoError::Store(format!(
                "{key}: bytes {}..{} are outside its {size}",
                range.start, range.end
            )));
        }
        let mut out = Vec::with_capacity((range.end - range.start) as usize);
        for index in range.start / CHUNK..range.end.div_ceil(CHUNK) {
            let chunk = self.chunk(key, size, index).await?;
            let base = index * CHUNK;
            let from = range.start.max(base) - base;
            let to = (range.end.min(base + chunk.len() as u64)) - base;
            out.extend_from_slice(&chunk[from as usize..to as usize]);
        }
        Ok(out)
    }
}

/// One side of what a render reads, counted before and after its cache.
#[derive(Clone)]
pub struct Cache {
    /// What the render reads from.
    pub objects: Arc<dyn Objects>,
    asked: Arc<Counting>,
    fetched: Arc<Counting>,
}

impl Cache {
    /// `origin`, behind a cache of chunks kept under `dir`.
    pub fn over(origin: Arc<dyn Objects>, dir: impl Into<std::path::PathBuf>) -> Self {
        let fetched = Counting::new(origin);
        let cached: Arc<dyn Objects> = Arc::new(Cached::new(fetched.clone(), DiskChunks::new(dir)));
        let asked = Counting::new(Arc::new(Held {
            behind: cached,
            chunks: std::sync::Mutex::default(),
            sizes: std::sync::Mutex::default(),
        }));
        Self {
            objects: asked.clone(),
            asked,
            fetched,
        }
    }

    /// What was asked of the cache, and what the cache had to go and get.
    pub fn reads(&self) -> (Reads, Reads) {
        (self.asked.so_far(), self.fetched.so_far())
    }
}

/// One pack of a film: its key, its size, and its table.
pub struct PackFile {
    pub key: String,
    pub size: u64,
    /// The file up to where the payloads begin.
    pub head: Vec<u8>,
    pub first: u32,
    pub last: u32,
}

/// A film: packs — those under one prefix, or those named — in the order
/// of their frames.
pub struct Film {
    pub packs: Vec<PackFile>,
}

impl Film {
    /// Reads the table of every pack under `prefix` — a run's `packs/`, or
    /// the run itself.
    pub async fn open(objects: &dyn Objects, prefix: &str) -> Result<Self, Error> {
        let prefix = prefix.trim_end_matches('/');
        let mut listed = objects.list(&format!("{prefix}/")).await?;
        listed.retain(|e| e.key.ends_with(".tuilepack"));
        if listed.is_empty() {
            return Err(format!("no pack under {prefix}/").into());
        }
        Self::of_entries(objects, listed).await
    }

    /// Reads the table of each pack named, and of no other: a part of a
    /// film rendered on its own, whose packs lie beside the other parts'
    /// under one prefix.
    pub async fn of(objects: &dyn Objects, keys: &[&str]) -> Result<Self, Error> {
        if keys.is_empty() {
            return Err("a film of no pack".into());
        }
        let mut named = Vec::with_capacity(keys.len());
        for key in keys {
            named.push(Entry {
                key: (*key).to_string(),
                size: objects.size(key).await?,
            });
        }
        Self::of_entries(objects, named).await
    }

    async fn of_entries(objects: &dyn Objects, entries: Vec<Entry>) -> Result<Self, Error> {
        let mut packs = Vec::new();
        for entry in entries {
            // Magic, the table's length, then the table.
            let lead = objects.read(&entry.key, 0..16.min(entry.size)).await?;
            let table = lead
                .get(8..16)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()))
                .ok_or_else(|| format!("{} is too short to be a pack", entry.key))?;
            let head = objects
                .read(&entry.key, 0..(16 + table).min(entry.size))
                .await?;
            let (first, last) = Pack::open_table(&head)?.frame_range();
            packs.push(PackFile {
                key: entry.key,
                size: entry.size,
                head,
                first,
                last,
            });
        }
        packs.sort_by_key(|p| p.first);
        Ok(Self { packs })
    }

    pub fn frames(&self) -> (u32, u32) {
        (
            self.packs.first().map_or(0, |p| p.first),
            self.packs.last().map_or(0, |p| p.last),
        )
    }
}

/// The tile store as a render reads it.
pub struct Store {
    pub tiles: ArchivedTiles,
    live: Arc<dyn Objects>,
}

impl Store {
    /// The store read through `live`, its archives' chunks from `archives`,
    /// its manifests believed by a clock that stands at this moment.
    async fn read_through(live: Arc<Revalidated>, archives: &Cache) -> Result<Self, Error> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let tiles = ArchivedTiles::open(
            live.clone(),
            archives.objects.clone(),
            Arc::new(move || now),
        )
        .await?;
        Ok(Self { tiles, live })
    }

    /// The grid an imagery layer is cut on.
    pub fn scheme_of(&self, layer: &str) -> TilingScheme {
        match self.tiles.layers().iter().find(|l| l.name == layer) {
            Some(l) if l.grid == "geographic" => TilingScheme::geographic(),
            _ => TilingScheme::web_mercator(),
        }
    }

    /// Where the imagery tiles of `pack` are read, each by its level's
    /// bits: `None` for a pack that carries its tiles.
    pub fn imagery_stores(&self, pack: &Pack<'_>) -> Option<ImageryStores> {
        let (_, imagery) = pack.store_layers()?;
        let layers = std::iter::once(imagery)
            .chain(pack.substitute_layers())
            .map(|layer| (layer.to_string(), self.scheme_of(layer)))
            .collect();
        Some(ImageryStores { layers })
    }

    /// Whether an imagery layer is graded at all: its store says.
    pub async fn is_graded(&self, layer: &str) -> Result<bool, Error> {
        Ok(layer_is_graded(self.live.as_ref(), layer).await?)
    }
}

/// The store layers a pack's imagery tiles are read from, and the grid of
/// each: its imagery's, then its substitutes' in the order the pack names
/// them ([`tuile_pack::StoreTile::substitute_index`]).
#[derive(Debug, Clone)]
pub struct ImageryStores {
    layers: Vec<(String, TilingScheme)>,
}

impl ImageryStores {
    /// The layer `tile` is read from, its address there, and that layer's
    /// grid. A tile of a substitute its pack does not name is a pack no
    /// render can read, and is said so.
    pub fn of(
        &self,
        tile: &tuile_pack::StoreTile,
    ) -> Result<(&str, tuile_film::StoreAt, &TilingScheme), String> {
        let index = tile.substitute_index().map_or(0, |i| i + 1);
        let (layer, scheme) = self.layers.get(index).ok_or_else(|| {
            format!(
                "imagery {}/{}/{} is of substitute {} and the pack names {} substitute layer(s)",
                tile.store_level(),
                tile.x,
                tile.y,
                index - 1,
                self.layers.len() - 1
            )
        })?;
        Ok((layer, (tile.store_level(), tile.x, tile.y), scheme))
    }

    /// [`ImageryStores::of`] the tile named by its address in the pack,
    /// its level with its bits, as a drape's keys are.
    pub fn of_at(
        &self,
        at: tuile_film::StoreAt,
    ) -> Result<(&str, tuile_film::StoreAt, &TilingScheme), String> {
        self.of(&tuile_pack::StoreTile {
            level: at.0,
            x: at.1,
            y: at.2,
            digest: 0,
        })
    }
}

/// Everything a render reads.
pub struct Sources {
    /// The packs' bucket as it is, for what is written again under its
    /// key: a film's grade.
    runs: Arc<dyn Objects>,
    pub packs: Cache,
    pub archives: Cache,
    pub store: Store,
    /// The store's catalog, manifests and tables as the bucket was asked
    /// for them: every question, and the bytes of what came.
    pub live: Arc<Counting>,
    /// The same, as the render was answered: kept between two renders with
    /// the bucket's validators, and asked for again only conditionally.
    revalidated: Arc<Revalidated>,
    keeper: FoyerStore,
}

/// What is kept of the store's small objects between two renders: they are
/// kilobytes each, a few hundred of them a film.
const KEPT_IN_MEMORY: usize = 32 << 20;
const KEPT_ON_DISK: usize = 256 << 20;

impl Sources {
    /// `runs` holds the packs, `tiles` the tile store; chunks of both are
    /// kept under `cache`, and so are the store's catalog, manifests and
    /// tables — those with their validators, since they change: each is
    /// asked for again, and comes again only if it was written again.
    pub async fn open(
        runs: Arc<dyn Objects>,
        tiles: Arc<dyn Objects>,
        cache: &std::path::Path,
    ) -> Result<Self, Error> {
        let packs = Cache::over(runs.clone(), cache.join("packs"));
        let archives = Cache::over(tiles.clone(), cache.join("tiles"));
        let live = Counting::new(tiles);
        let keeper = FoyerStore::with_config(StoreConfig {
            dir: cache.join("live"),
            memory_bytes: KEPT_IN_MEMORY,
            disk_bytes: KEPT_ON_DISK,
            // The validator says when an entry is stale, not a clock.
            default_ttl: None,
            // A cache: it drops under pressure, whatever it promises.
            write_buffer_bytes: StoreConfig::WRITE_BUFFER,
            promise: Promise::KeepEverything,
        })
        .await?;
        let revalidated = Arc::new(Revalidated::new(live.clone(), Arc::new(keeper.clone())));
        Ok(Self {
            store: Store::read_through(revalidated.clone(), &archives).await?,
            runs,
            packs,
            archives,
            live,
            revalidated,
            keeper,
        })
    }

    /// The same sources, read by another reader: what this one was told of
    /// the store's catalog, manifests and tables, and the clock it believes
    /// them by, are not its. Everything kept is shared — the packs' and
    /// archives' chunks, the small objects with their validators — so an
    /// object unchanged since costs a question and no body. What a render
    /// reads through when the store may have been written since this
    /// reader read it: a film's part, after its bake has published. Unlike
    /// [`Self::view`], which shares this reader's answers with renders
    /// running beside it, it is told the store as it is now. Opening it
    /// reads the catalog again, conditionally.
    pub async fn anew(&self) -> Result<Self, Error> {
        let revalidated = Arc::new(Revalidated::new(
            self.live.clone(),
            Arc::new(self.keeper.clone()),
        ));
        Ok(Self {
            runs: self.runs.clone(),
            packs: self.packs.clone(),
            archives: self.archives.clone(),
            store: Store::read_through(revalidated.clone(), &self.archives).await?,
            live: self.live.clone(),
            revalidated,
            keeper: self.keeper.clone(),
        })
    }

    /// The same sources, the tile store read with zones of its own
    /// ([`ArchivedTiles::view`]): everything read and kept is shared — the
    /// packs' and archives' chunks, the store's small objects, the store's
    /// heads, directories and manifests — but the extracts and pinned zones
    /// given to the view are its own. What each of several renders at once
    /// reads through, so that none forgets the zones another reads from.
    pub fn view(&self) -> Self {
        Self {
            runs: self.runs.clone(),
            packs: self.packs.clone(),
            archives: self.archives.clone(),
            store: Store {
                tiles: self.store.tiles.view(),
                live: self.store.live.clone(),
            },
            live: self.live.clone(),
            revalidated: self.revalidated.clone(),
            keeper: self.keeper.clone(),
        }
    }

    /// The grade of a film, from what is kept beside its packs; `None` for
    /// a film that has none.
    pub async fn film_grade(&self, film: &Film) -> Result<Option<FilmGrade>, Error> {
        let keys: Vec<&str> = film.packs.iter().map(|p| p.key.as_str()).collect();
        Ok(film_grade(self.runs.as_ref(), &keys).await?)
    }

    /// What became of the store's small objects: asked about and unchanged,
    /// or come whole.
    pub fn revalidations(&self) -> Revalidations {
        self.revalidated.so_far()
    }

    /// Flushes what was kept to disk. Without it the next render finds
    /// nothing: call it on the way out.
    pub async fn close(&self) -> Result<(), Error> {
        Ok(self.keeper.close().await?)
    }
}

/// A tile store on a disk, written as a bake writes it, and what a reader
/// of it answers: for the tests of what reads it.
#[cfg(test)]
pub(crate) mod on_disk {
    use std::path::Path;
    use std::sync::Arc;

    use tuile_repository::TileRepository;
    use tuile_tile_server::{catalog, Catalog, Grid, LayerDef, StoreConfig, TileStore};

    use super::Sources;

    /// An imagery layer of zones at level 4, in a store on `dir` whose
    /// manifests are replaced on condition, as a bucket's are.
    pub(crate) async fn imagery_store(dir: &Path) -> TileStore {
        let disk: Arc<dyn object_store::ObjectStore> =
            Arc::new(tuile_bake::local_store::LocalStore::new(dir).expect("disk"));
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
        let layers = Catalog {
            layers: vec![layer],
        };
        catalog::write(disk.as_ref(), &layers)
            .await
            .expect("catalog");
        TileStore::open(disk, StoreConfig::default())
            .await
            .expect("store")
    }

    /// `said` put at `at` and published.
    pub(crate) async fn publish(store: &TileStore, at: (u8, u32, u32), said: &'static str) {
        store
            .put("imagery", at.0, at.1, at.2, bytes::Bytes::from(said))
            .await
            .expect("put");
        store.flush_all().await.expect("flush");
    }

    /// The store on `dir` as a render's objects.
    pub(crate) fn objects(dir: &Path) -> Arc<dyn tuile_repository::Objects> {
        Arc::new(
            tuile_farm::ObjectRunStore::local(dir, tuile_farm::Tuning::default()).expect("store"),
        )
    }

    /// What `sources` answer for `at`, its zone's manifest read first as a
    /// render reads it.
    pub(crate) async fn read(sources: &Sources, at: (u8, u32, u32)) -> String {
        let tiles = &sources.store.tiles;
        tiles.open_zones("imagery", [at]).await.expect("zones");
        match tiles.tile("imagery", at.0, at.1, at.2).await {
            Ok(Some(tile)) => String::from_utf8_lossy(&tile.bytes).into_owned(),
            Ok(None) => "absent".into(),
            Err(e) => format!("error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::on_disk::{imagery_store, objects, publish, read};
    use super::*;

    /// A reader keeps what the store told it; another reader is told the
    /// store as it is now: a manifest rewritten since, and a zone that had
    /// none when the first reader asked.
    #[tokio::test]
    async fn another_reader_is_told_what_was_published_since_the_first_read() {
        let dir = tempfile::tempdir().expect("dir");
        let store = imagery_store(dir.path()).await;
        // Zone z4/9/6 holds A; zone z4/10/6 holds nothing yet.
        let (a, b, c) = ((7, 77, 50), (7, 78, 50), (7, 80, 50));
        publish(&store, a, "A").await;
        let objects = objects(dir.path());
        let first = Sources::open(objects.clone(), objects, &dir.path().join("cache"))
            .await
            .expect("sources");
        assert_eq!(read(&first, a).await, "A");
        assert_eq!(read(&first, b).await, "absent");
        assert_eq!(read(&first, c).await, "absent");
        // B into the zone read, C into the zone that had no manifest.
        publish(&store, b, "B").await;
        publish(&store, c, "C").await;
        let another = first.anew().await.expect("another reader");
        assert_eq!(read(&another, b).await, "B", "a manifest rewritten since");
        assert_eq!(read(&another, c).await, "C", "a zone that had no manifest");
        assert_eq!(read(&another, a).await, "A");
        // The first reader is still told what it was told.
        assert_eq!(read(&first, b).await, "absent");
        assert_eq!(read(&first, c).await, "absent");
    }

    /// **A render reads a substitute's tile from the substitute's layer**,
    /// at its level there and on that layer's grid; the imagery's own from
    /// the imagery's; and refuses one of a substitute its pack names no
    /// layer for rather than read it from another.
    #[test]
    fn a_substitutes_tile_is_read_from_its_own_layer() {
        use tuile_pack::StoreTile;
        let stores = ImageryStores {
            layers: vec![
                ("asset-2".into(), TilingScheme::web_mercator()),
                ("imagery-template-far".into(), TilingScheme::geographic()),
            ],
        };
        let tile = |level| StoreTile {
            level,
            x: 5,
            y: 6,
            digest: 0,
        };
        let (layer, at, scheme) = stores.of(&tile(14)).expect("the imagery's");
        assert_eq!((layer, at), ("asset-2", (14, 5, 6)));
        assert_eq!(*scheme, TilingScheme::web_mercator());
        let far = StoreTile::substitute_level(9, 0);
        let (layer, at, scheme) = stores.of(&tile(far)).expect("the substitute's");
        assert_eq!((layer, at), ("imagery-template-far", (9, 5, 6)));
        assert_eq!(*scheme, TilingScheme::geographic());
        assert_eq!(
            stores.of_at((far, 5, 6)).map(|(l, a, _)| (l, a)),
            Ok(("imagery-template-far", (9, 5, 6)))
        );
        let unnamed = StoreTile::substitute_level(9, 1);
        assert!(stores.of(&tile(unnamed)).is_err());
        let alone = ImageryStores {
            layers: stores.layers[..1].to_vec(),
        };
        assert!(alone.of(&tile(far)).is_err());
    }
}
