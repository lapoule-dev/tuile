// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod atmosphere;
pub mod brought;
pub mod camera;
pub mod compile;
mod decode;
pub mod document;
pub mod engine;
pub mod error;
pub mod expr;
pub mod look;
pub mod path;
pub mod read;
pub mod schema;
pub mod sky;
pub mod source;
pub mod surface;
#[cfg(feature = "types")]
pub mod types;
pub mod write;

pub use atmosphere::{Air, Atmosphere, Preset};
pub use camera::{Camera, Place, Pose};
pub use compile::{compile, ResolvedScene};
pub use document::{At, Authoring, Document, Time, LANGUAGE_VERSION};
pub use error::{ErrorKind, Notation, SceneError};
pub use expr::{Degrees, Expr};
pub use look::Look;
pub use path::Path;
pub use sky::{Sky, Switch};
pub use source::{AssetService, Ground, Layer, LayerKind, Provider, Scheme, Tiles, TilesetGround};
pub use write::Digest;

/// Read a document from its JSON notation.
pub fn from_json(text: &str) -> Result<Document, SceneError> {
    Document::from_value(&read::read_json(text)?)
}

/// Read a document from its YAML notation, through the strict profile
/// ([`read`]).
pub fn from_yaml(text: &str) -> Result<Document, SceneError> {
    Document::from_value(&read::read_yaml(text)?)
}
