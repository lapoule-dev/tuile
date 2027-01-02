// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The store as the engine's tile cache.
//!
//! The engine caches source tiles through [`ContentStore`], wrapping a terrain
//! source in `CachedTerrain` and an imagery provider in `CachedImagery`; both
//! key by tile address — `mesh/{namespace}/{z}/{x}/{y}` and
//! `img/{namespace}/{z}/{x}/{y}`. Here the namespace **is** the layer name, so
//! a bake that caches through this writes the very archives a tile server
//! serves, and reads what any other process stored before it.
//!
//! An absence (the engine's empty value) goes to the layer's absence sibling;
//! a failure is a miss, never an error, as the trait requires. Nothing reaches
//! the bucket until the store is flushed: whoever owns the [`TileStore`] must
//! call [`TileStore::flush_all`] before it exits.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tuile_core::storage::{is_absent, ContentStore, Stamp, ValueStamp, ABSENT};

use crate::catalog::{ABSENT_MARKER, ABSENT_SUFFIX};
use crate::index::Lookup;
use crate::store::TileStore;

/// A [`ContentStore`] over a [`TileStore`].
pub struct StoreContent {
    store: Arc<TileStore>,
    read_only: bool,
}

impl StoreContent {
    pub fn new(store: Arc<TileStore>) -> Self {
        Self {
            store,
            read_only: false,
        }
    }

    /// The same store, read and never written: for an engine whose tiles
    /// are stored by someone else — a tile server it fetches them from, which
    /// keeps what it serves. Whatever is offered is declined.
    pub fn read_only(store: Arc<TileStore>) -> Self {
        Self {
            store,
            read_only: true,
        }
    }
}

/// `mesh/{layer}/{z}/{x}/{y}` or `img/{layer}/{z}/{x}/{y}` → its parts.
fn parse(key: &str) -> Option<(&str, u8, u32, u32)> {
    let mut parts = key.split('/');
    let kind = parts.next()?;
    if kind != "mesh" && kind != "img" {
        return None;
    }
    let layer = parts.next()?;
    let z = parts.next()?.parse().ok()?;
    let x = parts.next()?.parse().ok()?;
    let y = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((layer, z, x, y))
}

impl StoreContent {
    /// The tile whose stored bytes are `stored`: unpacked as its layer says.
    fn plain(&self, key: &str, layer: &str, stored: Bytes) -> Option<Bytes> {
        let layer = self.store.layer(layer).ok()?;
        match crate::packed::unpack(layer, stored) {
            Ok(plain) => Some(plain),
            Err(e) => {
                tracing::warn!(key, error = %e, "stored tile unreadable; treated as a miss");
                None
            }
        }
    }

    /// [`ContentStore::get`] as the store has it, before what stands for no
    /// imagery is read as an absence.
    async fn stored(&self, key: &str, (layer, z, x, y): (&str, u8, u32, u32)) -> Option<Bytes> {
        let absent = format!("{layer}{ABSENT_SUFFIX}");
        let read = |e: crate::StoreError| {
            tracing::debug!(key, error = %e, "tile store read failed; treated as a miss");
        };
        if self.store.absences_first() {
            // What this process holds — its buffer, a projection — exists:
            // there is no absence store to ask about it. A projection is the
            // bake's view of the store when it was made, as its stamps are.
            match self.store.held(layer, z, x, y).await {
                Ok(Some(bytes)) => return Some(bytes),
                Ok(None) => {}
                Err(e) => {
                    read(e);
                    return None;
                }
            }
            // An absence store answers only absences newer than any copy:
            // asked before the archives, it is the newer of the two.
            if let Ok(Some(_)) = self.store.get(&absent, z, x, y).await {
                return Some(ABSENT);
            }
            return match self.store.get_unheld(layer, z, x, y).await {
                Ok(found) => found,
                Err(e) => {
                    read(e);
                    None
                }
            };
        }
        match self.store.get(layer, z, x, y).await {
            Ok(Some(bytes)) => return Some(bytes),
            Ok(None) => {}
            Err(e) => {
                read(e);
                return None;
            }
        }
        match self.store.get(&absent, z, x, y).await {
            Ok(Some(_)) => Some(ABSENT),
            _ => None,
        }
    }
}

#[async_trait]
impl ContentStore for StoreContent {
    /// A tile held that stands for no imagery ([`crate::index::is_known_empty_tile`])
    /// is answered as the absence it is: the engine stands on the coarser
    /// tile above, as it does for any absence. The archives keep their bytes;
    /// nothing is purged.
    async fn get(&self, key: &str) -> Option<Bytes> {
        let (layer, z, x, y) = parse(key)?;
        let _waiting = crate::waits::waiting("tile.read", key);
        let found = self.stored(key, (layer, z, x, y)).await?;
        if !is_absent(&found) && self.store.is_known_empty_tile(layer, &found) {
            crate::store::empty_tile_seen(layer, "read");
            return Some(ABSENT);
        }
        if is_absent(&found) {
            return Some(found);
        }
        self.plain(key, layer, found)
    }

    /// From the zones projected by their indexes: the layer first, then its
    /// absence sibling — the order of [`ContentStore::get`] here, so a stamp
    /// answers what a `get` would have. Anything the indexes cannot settle
    /// is [`Stamp::Unknown`], and the caller reads the tile as before.
    async fn stamp(&self, key: &str) -> Stamp {
        let Some((layer, z, x, y)) = parse(key) else {
            return Stamp::Unknown;
        };
        let outcome = |what: &'static str| {
            metrics::counter!("tuile_tiles_index_lookups_total", "layer" => layer.to_string(), "outcome" => what)
                .increment(1);
        };
        match self.store.indexed(layer, z, x, y) {
            // The digest of a picture its source **declared** it sends for
            // "no imagery": the absence `get` would read it as, with no byte
            // downloaded, and the only question an index can answer — the
            // bytes are not here to look at.
            Ok(Lookup::Held(stamp))
                if self.store.layer(layer).is_ok_and(|l| {
                    crate::index::holds_images(l) && l.no_imagery.is_empty_digest(stamp.digest)
                }) =>
            {
                outcome("empty_imagery");
                return Stamp::Absent;
            }
            Ok(Lookup::Held(stamp)) if stamp.has_size() => {
                outcome("present");
                return Stamp::Present(ValueStamp {
                    digest: stamp.digest,
                    width: u32::from(stamp.width),
                    height: u32::from(stamp.height),
                });
            }
            Ok(Lookup::NotHeld) => {}
            // Held without a size (not an image the index could read), or
            // not known: the bytes say.
            Ok(Lookup::Held(_)) => {
                outcome("no_size");
                return Stamp::Unknown;
            }
            _ => {
                outcome("unknown");
                return Stamp::Unknown;
            }
        }
        let absent = format!("{layer}{ABSENT_SUFFIX}");
        match self.store.indexed(&absent, z, x, y) {
            Ok(Lookup::Held(_)) => {
                outcome("absent");
                Stamp::Absent
            }
            // Held by neither: the store does not have it, and a `get` would
            // go on to the bucket and the source. So does the caller.
            _ => {
                outcome("not_held");
                Stamp::Unknown
            }
        }
    }

    async fn put(&self, key: &str, value: Bytes, _ttl: Option<Duration>) {
        // The layer's own lifetime governs, not the origin's TTL: a layer
        // expires by epoch, as the catalog says.
        if self.read_only {
            return;
        }
        let Some((layer, z, x, y)) = parse(key) else {
            return;
        };
        let result = if is_absent(&value) {
            let absent = format!("{layer}{ABSENT_SUFFIX}");
            self.store
                .put(&absent, z, x, y, Bytes::from_static(ABSENT_MARKER))
                .await
        } else {
            self.store.put_plain(layer, z, x, y, value).await
        };
        if let Err(e) = result {
            tracing::debug!(key, error = %e, "tile store write declined");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn keys_are_the_engine_s_own() {
        assert_eq!(
            parse("mesh/asset-1/12/4100/2900"),
            Some(("asset-1", 12, 4100, 2900))
        );
        assert_eq!(
            parse("img/asset-2/14/8352/5968"),
            Some(("asset-2", 14, 8352, 5968))
        );
        assert_eq!(parse("other/asset-2/14/1/1"), None);
        assert_eq!(parse("img/asset-2/14/1"), None);
        assert_eq!(parse("img/asset-2/14/1/1/extra"), None);
        assert_eq!(parse("img/asset-2/99999/1/1"), None, "level out of range");
    }
}
