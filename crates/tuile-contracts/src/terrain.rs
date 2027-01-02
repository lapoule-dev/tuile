// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a terrain source is: [`TerrainSource`], the `layer.json` it declares
//! itself by, and the geographic tiling its tiles are addressed on.
//!
//! A tile is answered as quantized-mesh-1.0 bytes. Reading them, meshing
//! heights into them and cutting them are the engine's.

pub mod layer;
pub mod source;
pub mod tiling;

pub use layer::{AvailabilityRange, LayerError, LayerJson, TileMetadata, TileUrlError};
pub use source::{Absence, SourceGrid, TerrainSource, TerrainSourceError, TileGrid};
pub use tiling::{
    level_geometric_error, level_zero_maximum_geometric_error, GeoRect, GeographicTilingScheme,
    TileCoord,
};
