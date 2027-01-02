// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The terrain-source seam: an abstract provider of raw `.terrain` tile bytes,
//! keyed by quadtree coordinate. This crate stays I/O-free — it defines the
//! interface; an implementor (e.g. a Cesium-ion connector, a local file store,
//! an HTTP CDN) supplies the bytes. `tuile-planetary` consumes this trait, so
//! it never depends on any particular terrain backend or transport.

use async_trait::async_trait;

use crate::fetch::Fetched;
use crate::terrain::tiling::TileCoord;

/// Supplies the raw bytes of a quantized-mesh terrain tile — decoded of any
/// transfer or storage encoding, which only the implementor knows of
/// (the engine's `decode` reads raw tiles only). Transport-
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
    /// (see [`ContentStore::holds`](crate::storage::ContentStore::holds)). The default knows of no store.
    fn holds(&self, coord: TileCoord) -> bool {
        let _ = coord;
        false
    }

    /// What a local store holds of this source's tiles, by level, added
    /// into `out`: see [`ContentStore::stored`](crate::storage::ContentStore::stored). The default knows of no
    /// store.
    fn stored(&self, out: &mut crate::storage::ByLevel) -> bool {
        let _ = out;
        false
    }

    /// The vertices along a side of tile `coord`'s mesh, when the source
    /// makes it as a grid of heights and declares how many
    /// ([`crate::tile_steps`]): what the graphics budget counts the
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
