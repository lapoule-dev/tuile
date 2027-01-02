// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Tiles kept compressed, handed out plain.
//!
//! A layer states how its stored bytes are compressed
//! ([`Layer::tile_compression`]), and [`TileStore::get`] answers them as they
//! are stored: what its stamps, its merges and its projections are about. A
//! reader that wants the tile — the engine, a client — asks for it here,
//! where the layer's statement is honoured. It is never guessed from the
//! bytes.

use std::io::{Read, Write};

use bytes::Bytes;

use crate::layer::Layer;
use crate::store::TileStore;
use crate::{Compression, StoreError};

/// The most a compressed tile may unpack to: well over any tile, and a bound
/// on what a corrupt one can ask of memory.
const MOST_BYTES: u64 = 64 << 20;

/// `plain` as `layer` stores it.
pub fn pack(layer: &Layer, plain: Bytes) -> Result<Bytes, StoreError> {
    match layer.tile_compression {
        Compression::Gzip => {
            let out = Vec::with_capacity(plain.len() / 2);
            let mut gz = flate2::write::GzEncoder::new(out, flate2::Compression::default());
            gz.write_all(&plain)?;
            Ok(Bytes::from(gz.finish()?))
        }
        Compression::None => Ok(plain),
        other => Err(unsupported(layer, other)),
    }
}

/// The tile whose bytes `layer` stores as `stored`.
pub fn unpack(layer: &Layer, stored: Bytes) -> Result<Bytes, StoreError> {
    match layer.tile_compression {
        Compression::Gzip => {
            let mut out = Vec::with_capacity(stored.len().saturating_mul(4));
            let read = flate2::read::GzDecoder::new(stored.as_ref())
                .take(MOST_BYTES + 1)
                .read_to_end(&mut out)
                .map_err(|e| StoreError::Corrupt(format!("{}: a gzip tile: {e}", layer.name)))?;
            if read as u64 > MOST_BYTES {
                return Err(StoreError::Corrupt(format!(
                    "{}: a tile of more than {MOST_BYTES} bytes",
                    layer.name
                )));
            }
            Ok(Bytes::from(out))
        }
        Compression::None => Ok(stored),
        other => Err(unsupported(layer, other)),
    }
}

fn unsupported(layer: &Layer, compression: Compression) -> StoreError {
    StoreError::Corrupt(format!(
        "{}: tiles compressed with {compression:?} are not packed or unpacked here",
        layer.name
    ))
}

impl TileStore {
    /// Stores `plain` compressed as `layer` states.
    pub async fn put_plain(
        &self,
        layer: &str,
        level: u8,
        x: u32,
        y: u32,
        plain: Bytes,
    ) -> Result<(), StoreError> {
        let packed = pack(self.layer(layer)?, plain)?;
        self.put(layer, level, x, y, packed).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Grid, TileType};

    fn layer(tile_compression: Compression) -> Layer {
        Layer {
            name: "l".into(),
            grid: Grid::Geographic,
            tile_type: TileType::Unknown,
            tile_compression,
            zone_level: 9,
            expiry: None,
            content_type: "application/octet-stream".into(),
            index: false,
            no_imagery: Default::default(),
        }
    }

    #[test]
    fn a_tile_is_packed_as_its_layer_says_and_unpacked_the_same() {
        let plain = Bytes::from(vec![7u8; 10_000]);
        let gz = layer(Compression::Gzip);
        let packed = pack(&gz, plain.clone()).expect("packed");
        assert!(packed.len() < 1_000, "{} bytes", packed.len());
        assert_eq!(unpack(&gz, packed).expect("unpacked"), plain);

        let none = layer(Compression::None);
        assert_eq!(pack(&none, plain.clone()).expect("kept"), plain);
        assert_eq!(unpack(&none, plain.clone()).expect("kept"), plain);
    }

    #[test]
    fn what_does_not_unpack_is_an_error_not_a_tile() {
        let plain = Bytes::from_static(b"not gzip");
        assert!(unpack(&layer(Compression::Gzip), plain.clone()).is_err());
        assert!(unpack(&layer(Compression::Zstd), plain.clone()).is_err());
        assert!(pack(&layer(Compression::Zstd), plain).is_err());
    }
}
