// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod availability;
pub mod decode;
pub mod ellipsoid;
pub mod heightfield;
mod heights;
pub mod http;
pub mod inset;
pub mod mesh;
pub mod relief;
pub mod source;
// What a source states and addresses its tiles by, under the paths it has
// always had here.
pub use tuile_contracts::terrain::{layer, tiling};
pub mod surveyed;
pub mod tree;
mod upsample;

pub use availability::Availability;
pub use decode::{decode, encode_with, DecodeError, Header, QuantizedMesh};
pub use ellipsoid::{Ellipsoid, Nothing};
pub use heightfield::{
    sampled_vertices_per_side, Grid, HeightfieldSource, Heights, Outside, Pass, ReliefTile,
    Simplification, TileSteps, Tolerance, WidestFacet, WIDEST_FACET,
};
pub use heights::TerrainHeights;
pub use http::HttpTerrainSource;
pub use inset::{Inset, DEFAULT_INSET_BLEND_M};
pub use layer::{AvailabilityRange, LayerError, LayerJson, TileUrlError};
pub use mesh::{
    fill_content, globe_shell, hang_apart, skirt_depth, skirt_depth_cut, skirt_depth_cut_with,
    skirt_depth_with, skirt_height, surface_uvs, to_decoded, to_decoded_with, to_ground,
    to_ground_apart, to_ground_skirted, to_ground_with, Foot, SkirtOptions, Skirts,
};
pub use relief::heights_at;
pub use source::{CachedTerrain, SourceGrid, TerrainSource, TerrainSourceError, TileGrid};
pub use surveyed::{Survey, Surveyed};
pub use tiling::{level_geometric_error, GeoRect, GeographicTilingScheme, TileCoord};
pub use tree::TerrainTree;
pub use upsample::upsample;
