// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The 3D Tiles binding of the source seam: a [`Tileset`] arena driven as a
//! [`TileTree`] + [`TileLoader`] pair for the [`crate::runtime::GeometryServer`].
//!
//! The two share one `Arc<RwLock<Tileset>>`: [`TilesetTree`] reads it every
//! frame for the traversal, [`TilesetLoader`] fetches + decodes content and —
//! for an external tileset — *grafts* its root into the same arena (a brief
//! write lock). The traversal then sees the new children. No lock is ever held
//! across an `.await`: the loader reads what it needs, releases, fetches, then
//! re-locks to decode or graft.

use crate::content::{self, Codecs, ContentHints, DecodedTileContent};
use crate::fetch::TileFetcher;
use crate::source::{LoadError, Loaded, TileId, TileLoader, TileProperties, TileTree};
use crate::texels::StoredPlan;
use crate::tileset::{ContentKind, Tileset};
use async_trait::async_trait;
use std::sync::{Arc, RwLock};
use url::Url;

/// Shared 3D Tiles arena: cheaply cloned, read by the tree, grown by the loader.
pub type SharedTileset = Arc<RwLock<Tileset>>;

/// A [`Tileset`] arena exposed as a [`TileTree`]. Read-locks the arena for each
/// topology query; the arena may grow under it as external tilesets graft in.
pub struct TilesetTree {
    arena: SharedTileset,
}

impl TilesetTree {
    pub fn new(arena: SharedTileset) -> Self {
        Self { arena }
    }
}

impl TileTree for TilesetTree {
    fn roots(&self) -> Vec<TileId> {
        self.arena.read().expect("tileset lock").roots()
    }

    fn children(&self, id: TileId) -> Vec<TileId> {
        self.arena.read().expect("tileset lock").children(id)
    }

    fn properties(&self, id: TileId) -> TileProperties {
        self.arena.read().expect("tileset lock").properties(id)
    }

    /// Forwarded, like everything else here. Omitting it left the arena's own
    /// parent links unreachable and the server unable to pin an ancestor chain
    /// — see [`Tileset::parent`] for what that cost.
    fn parent(&self, id: TileId) -> Option<TileId> {
        self.arena.read().expect("tileset lock").parent(id)
    }

    fn level(&self, id: TileId) -> u32 {
        self.arena.read().expect("tileset lock").level(id)
    }

    /// A tile whose content is a point-cloud tile (pnts), known from its
    /// content's address before it is fetched. A glTF of points is only
    /// known once decoded: it is not seen here.
    fn holds_points(&self, id: TileId) -> bool {
        self.arena
            .read()
            .expect("tileset lock")
            .tile(id)
            .content
            .as_ref()
            .is_some_and(|c| c.url.path().to_ascii_lowercase().ends_with(".pnts"))
    }

    /// A tileset's content is 3D Tiles content, charged to its own class.
    fn mesh_class(&self, _id: TileId) -> crate::budget::Class {
        crate::budget::Class::Tiles3dMesh
    }

    fn revision(&self) -> Option<u64> {
        self.arena.read().expect("tileset lock").revision()
    }

    /// Grafts are held in the arena until the gap between two passes.
    fn defer_edits(&self) {
        self.arena.write().expect("tileset lock").defer_grafts();
    }

    fn apply_deferred_edits(&self) -> Vec<(TileId, String)> {
        // A read first: the write lock is only worth taking when something
        // is waiting, which is rarely.
        if !self.arena.read().expect("tileset lock").has_held_grafts() {
            return Vec::new();
        }
        self.arena
            .write()
            .expect("tileset lock")
            .apply_held_grafts()
    }
}

/// Fetches + decodes 3D Tiles content for the shared arena. Binary content
/// decodes to [`Loaded::Content`] through the codecs it was built with; an
/// external tileset is grafted into the arena and reported as
/// [`Loaded::Expanded`].
pub struct TilesetLoader<F: TileFetcher> {
    arena: SharedTileset,
    fetcher: Arc<F>,
    /// The content formats this loader can read. **Not optional, and there
    /// is no default**: a loader is built with the registry its host chose,
    /// so a host cannot *forget* to register a codec — it can only hand over
    /// an empty registry, deliberately, and then every tile comes back
    /// [`ContentError::NoCodec`](crate::content::ContentError::NoCodec) by
    /// name rather than as a tile that drew nothing.
    codecs: Codecs,
    /// Asked at every decode, so a consumer that changes its choice under a
    /// running session is obeyed from the next tile on.
    stored: StoredPlanSource,
}

/// What a loader asks for the plan of the textures stored compressed.
pub type StoredPlanSource = Arc<dyn Fn() -> StoredPlan + Send + Sync>;

impl<F: TileFetcher> TilesetLoader<F> {
    /// A loader over `arena`, fetching with `fetcher` and reading the
    /// formats `codecs` holds.
    pub fn new(arena: SharedTileset, fetcher: Arc<F>, codecs: Codecs) -> Self {
        Self {
            arena,
            fetcher,
            codecs,
            stored: Arc::new(|| StoredPlan::OFF),
        }
    }

    /// The formats it reads.
    pub fn codecs(&self) -> &Codecs {
        &self.codecs
    }

    /// Which block formats the consumer's device holds, for the textures a
    /// tile stores already compressed (KTX 2.0): a UASTC texture is then
    /// transcoded straight to the device's format and a stored BC7 or ASTC
    /// one is kept as it is. The default, [`StoredPlan::OFF`], unpacks UASTC
    /// to RGBA8 and draws a texture it cannot hold as the stand-in.
    pub fn with_stored_plan(self, stored: StoredPlan) -> Self {
        self.with_stored_plan_from(Arc::new(move || stored))
    }

    /// [`Self::with_stored_plan`], read again at every decode: for a consumer
    /// whose device is known after the session opened, or whose choice changes.
    pub fn with_stored_plan_from(mut self, stored: StoredPlanSource) -> Self {
        self.stored = stored;
        self
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<F: TileFetcher + 'static> TileLoader for TilesetLoader<F> {
    async fn load(&self, id: TileId) -> Result<Loaded, LoadError> {
        // Read the content ref, then drop the guard before awaiting.
        let content = self
            .arena
            .read()
            .expect("tileset lock")
            .tile(id)
            .content
            .clone();
        let Some(content) = content else {
            // Traversal only requests tiles with content; a None here means
            // the tile was consumed (grafted) between request and load.
            return Ok(Loaded::Expanded);
        };

        let bytes = self
            .fetcher
            .fetch(&content.url)
            .await
            .map_err(|e| LoadError::Failed(e.to_string()))?;

        match content.kind {
            ContentKind::ExternalTileset => {
                let json =
                    serde_json::from_slice(&bytes).map_err(|e| LoadError::Failed(e.to_string()))?;
                self.arena
                    .write()
                    .expect("tileset lock")
                    .graft_or_hold(id, json, &content.url)
                    .map_err(|e| LoadError::Failed(e.to_string()))?;
                Ok(Loaded::Expanded)
            }
            ContentKind::Binary => {
                // Before the decode, which does no I/O: a glTF 2.1 asset may
                // refer to glTF held in other files, and those are fetched
                // here, where the fetcher is.
                let files = self.fetch_externals(&content.url, &bytes).await;
                let decoded = self.decode_binary(id, &bytes, &content.url, &files)?;
                Ok(Loaded::Content(decoded))
            }
        }
    }
}

/// How many external files one tile may pull in.
///
/// A bound, not a budget: the graph is a stranger's, and a tile that asks for
/// ten thousand files is a tile that would spend the whole frame's fetches on
/// itself. Reached, the rest are left unfetched and the pieces that did arrive
/// are drawn, which is the same outcome as a file that failed to fetch.
const MAX_EXTERNAL_FILES: usize = 64;

impl<F: TileFetcher + 'static> TilesetLoader<F> {
    /// Fetches the external glTF files `bytes` refers to, and the ones they
    /// refer to in turn.
    ///
    /// Cycle-safe by the resolved URL: a file already fetched is never
    /// fetched again, which also makes a diamond cost one fetch rather than
    /// two. A fetch that fails is a file that is simply absent -- the decode
    /// draws the rest, because a hole beats a lost tile.
    async fn fetch_externals(&self, base: &Url, bytes: &[u8]) -> content::ExternalFiles {
        let mut files = content::ExternalFiles::new();
        let Ok(refs) = self.codecs.external_refs(bytes) else {
            return files;
        };
        if refs.is_empty() {
            return files;
        }
        // (how deep this asset sits, the URL to resolve against, the
        // references it wrote). Depth travels with the entry rather than with
        // the loop: the references are not walked level by level.
        let mut pending: Vec<(usize, Url, Vec<String>)> = vec![(0, base.clone(), refs)];
        while let Some((depth, from, refs)) = pending.pop() {
            for uri in refs {
                if files.len() >= MAX_EXTERNAL_FILES {
                    return files;
                }
                let Ok(url) = crate::tileset::resolve_uri(&from, &uri) else {
                    continue;
                };
                let key = url.to_string();
                // Already in hand: the cycle guard, and what makes a diamond
                // cost one fetch instead of two.
                if files.contains_key(&key) {
                    continue;
                }
                let Ok(payload) = self.fetcher.fetch(&url).await else {
                    continue;
                };
                let next = self.codecs.external_refs(&payload).unwrap_or_default();
                files.insert(key, payload.to_vec());
                if !next.is_empty() && depth + 1 < content::MAX_EXTERNAL_DEPTH {
                    pending.push((depth + 1, url, next));
                }
            }
        }
        files
    }
}

impl<F: TileFetcher> TilesetLoader<F> {
    fn decode_binary(
        &self,
        id: TileId,
        bytes: &[u8],
        url: &Url,
        files: &content::ExternalFiles,
    ) -> Result<DecodedTileContent, LoadError> {
        let hints = {
            let g = self.arena.read().expect("tileset lock");
            let t = g.tile(id);
            ContentHints {
                world_transform: t.world_transform,
                origin_ecef: t.bounding_volume.center(),
                geometric_error: t.geometric_error,
                stored: (self.stored)(),
            }
        };
        let cx = content::DecodeContext::new(hints).with_externals(content::Externals {
            base: Some(url),
            files,
        });
        self.codecs
            .decode_content(bytes, &cx)
            .map_err(|e| LoadError::Failed(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    /// Deferred through the tree, a graft waits in the arena until the tree
    /// applies it.
    #[test]
    fn the_tree_defers_and_applies_grafts() {
        let base = Url::parse("file:///data/t/tileset.json").expect("url");
        let tileset = Tileset::from_json_bytes(
            br#"{ "asset": { "version": "1.1" }, "geometricError": 8,
                  "root": { "boundingVolume": { "sphere": [0,0,0,1] }, "geometricError": 4,
                            "content": { "uri": "sub.json" } } }"#,
            &base,
        )
        .expect("tileset");
        let host = tileset.root();
        let arena: SharedTileset = Arc::new(RwLock::new(tileset));
        let tree = TilesetTree::new(Arc::clone(&arena));
        let external = serde_json::from_str(
            r#"{ "asset": { "version": "1.1" }, "geometricError": 4,
                 "root": { "boundingVolume": { "sphere": [0,0,0,1] }, "geometricError": 0,
                           "content": { "uri": "leaf.glb" } } }"#,
        )
        .expect("external");
        tree.defer_edits();
        arena
            .write()
            .expect("arena")
            .graft_or_hold(host, external, &base)
            .expect("held");
        assert!(tree.children(host).is_empty(), "held, not grafted");
        assert!(tree.properties(host).has_content);
        assert!(tree.apply_deferred_edits().is_empty());
        assert_eq!(tree.children(host).len(), 1, "grafted at the apply");
        assert!(!tree.properties(host).has_content);
        // Nothing left: a second apply is a no-op.
        assert!(tree.apply_deferred_edits().is_empty());
        assert_eq!(tree.children(host).len(), 1);
    }

    /// A pnts tile is a point cloud before it is fetched; a glb is not.
    #[test]
    fn the_tree_knows_a_point_tile_by_its_content() {
        let base = Url::parse("file:///data/t/tileset.json").expect("url");
        let tileset = Tileset::from_json_bytes(
            br#"{ "asset": { "version": "1.0" }, "geometricError": 8,
                  "root": { "boundingVolume": { "sphere": [0,0,0,1] }, "geometricError": 4,
                            "content": { "uri": "cloud.PNTS?v=2" },
                            "children": [ { "boundingVolume": { "sphere": [0,0,0,1] },
                                            "geometricError": 0,
                                            "content": { "uri": "mesh.glb" } } ] } }"#,
            &base,
        )
        .expect("tileset");
        let root = tileset.root();
        let tree = TilesetTree::new(Arc::new(RwLock::new(tileset)));
        assert!(tree.holds_points(root));
        let child = tree.children(root)[0];
        assert!(!tree.holds_points(child));
    }
}
