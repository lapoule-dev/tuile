// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The document as written, before it is checked: every field as the
//! standards name it, every unknown field refused by serde.
//!
//! Nothing here is public. [`crate::entry`] reads these into typed values
//! and refuses, by field, what serde let through and the schema does not.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The document's head; its entries are read one by one, apart.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub version: Option<String>,
    /// Reserved for a server: when it rendered the document.
    #[serde(default)]
    pub generated_at: Option<String>,
    #[serde(default)]
    pub source: Vec<serde_json::Value>,
}

/// One entry, as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawSource {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub reader: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub collection: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub fallback: Option<String>,
    #[serde(default)]
    pub content: Option<Vec<String>>,
    #[serde(default)]
    pub in_account: Option<bool>,

    // The tile template's.
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub level_format: Option<String>,
    #[serde(default)]
    pub subdomains: Option<Vec<String>>,
    #[serde(default)]
    pub params: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub crs: Option<u32>,
    #[serde(default)]
    pub tile_size: Option<u32>,

    // A map service's.
    #[serde(default)]
    pub layers: Option<String>,
    // A coverage service's.
    #[serde(default)]
    pub coverage: Option<String>,
    #[serde(default)]
    pub axis_labels: Option<[String; 2]>,
    #[serde(default)]
    pub scale_axis_labels: Option<[String; 2]>,
    // A STAC collection's.
    #[serde(default)]
    pub asset_suffix: Option<String>,
    // A survey's files named by their square.
    #[serde(default)]
    pub square_size: Option<f64>,
    // A footprints source's.
    #[serde(default)]
    pub axis_order: Option<String>,
    #[serde(default)]
    pub date_property: Option<String>,
    #[serde(default)]
    pub resolution_property: Option<String>,
    // A raster source's footprints, by id.
    #[serde(default)]
    pub footprints: Option<String>,
    #[serde(default)]
    pub styles: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub service_version: Option<String>,
    #[serde(default)]
    pub transparent: Option<bool>,

    // A document's address: a terrain's layer.json, a tileset.json.
    #[serde(default)]
    pub url: Option<String>,

    // The asset service's, and a connector's.
    #[serde(default)]
    pub asset: Option<i64>,
    #[serde(default)]
    pub connector: Option<String>,
    #[serde(default)]
    pub options: Option<BTreeMap<String, String>>,

    // Terrain.
    #[serde(default)]
    pub vertical_datum: Option<String>,
    #[serde(default)]
    pub vertical_grid: Option<RawVerticalGrid>,
    #[serde(default)]
    pub elevation_encoding: Option<String>,
    #[serde(default)]
    pub elevation_no_data: Option<f32>,
    #[serde(default)]
    pub elevation_scale: Option<f32>,

    // Coverage.
    #[serde(default)]
    pub zoom: Option<[u32; 2]>,
    #[serde(default)]
    pub bbox: Option<[f64; 4]>,

    // Rights.
    pub licence: String,
    pub attribution: String,
    #[serde(default)]
    pub permissions: Option<RawPermissions>,
    #[serde(default)]
    pub credential: Option<RawCredential>,

    // Description.
    #[serde(default)]
    pub docs: Option<String>,
    #[serde(default)]
    pub accuracy: Option<RawAccuracy>,
    #[serde(default)]
    pub capture: Option<RawCapture>,
    #[serde(default)]
    pub date: Option<RawDate>,

    // Reserved for a server.
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub retired_at: Option<String>,
    #[serde(default)]
    pub store: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPermissions {
    #[serde(default)]
    pub may_store: Option<String>,
    #[serde(default)]
    pub may_derive: Option<String>,
    #[serde(default)]
    pub may_mix_with_others: Option<String>,
    #[serde(default)]
    pub may_use_commercially: Option<String>,
    #[serde(default)]
    pub may_prefetch: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawCredential {
    pub name: String,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawMeasure {
    pub measure: String,
    pub value_m: f64,
}

/// A terrain's vertical datum, as a grid of offsets.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawVerticalGrid {
    pub url: String,
    pub columns: usize,
    pub rows: usize,
    pub bbox: [f64; 4],
    #[serde(default)]
    pub no_data: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawAccuracy {
    #[serde(default)]
    pub gsd: Option<f64>,
    #[serde(default)]
    pub positional: Option<RawMeasure>,
    #[serde(default)]
    pub vertical: Option<RawMeasure>,
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default, rename = "processing:level")]
    pub processing_level: Option<String>,
    #[serde(default, rename = "processing:lineage")]
    pub processing_lineage: Option<String>,
    pub documented_by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawCapture {
    #[serde(default)]
    pub datetime: Option<String>,
    #[serde(default)]
    pub start_datetime: Option<String>,
    #[serde(default)]
    pub end_datetime: Option<String>,
    pub grain: String,
    #[serde(default, rename = "eo:cloud_cover")]
    pub cloud_cover: Option<f64>,
    #[serde(default, rename = "view:sun_azimuth")]
    pub sun_azimuth: Option<f64>,
    #[serde(default, rename = "view:sun_elevation")]
    pub sun_elevation: Option<f64>,
    pub documented_by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawDate {
    pub asked_by: String,
    #[serde(default)]
    pub param: Option<String>,
    #[serde(default)]
    pub pick: Option<String>,
    #[serde(default)]
    pub within: Option<String>,
    #[serde(default)]
    pub vintage: Vec<RawVintage>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawVintage {
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub captured: Option<String>,
    #[serde(default)]
    pub metadata: Option<String>,
}
