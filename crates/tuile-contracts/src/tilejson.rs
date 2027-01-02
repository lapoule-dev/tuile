// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! TileJSON: a document that describes a layer of tiles — where they are,
//! how deep they go, what they cover and whom they credit — read into the
//! [`TileTemplate`] and the [`TilingScheme`] the rest of the engine reads.
//!
//! What is read, after the TileJSON 3.0.0 specification:
//!
//! - `tilejson` (the version, required) and `tiles` (required, at least one
//!   URL; the first is used, the others are mirrors of it);
//! - `scheme`: `xyz` (rows from the north edge, the default) or `tms` (rows
//!   from the south edge);
//! - `minzoom`, `maxzoom` (0 and 30 by default), `bounds` (degrees, west,
//!   south, east, north), `attribution`, `name`;
//! - `tileSize`, which the specification does not define and many servers
//!   write: the tile size when it is given, else the caller's.
//!
//! A tile URL that is relative is resolved against the document's own URL.
//! The document's bytes come through the caller's fetch: this module does no
//! I/O ([`TileJson::open`] takes a [`TileFetcher`]).

use serde::Deserialize;
use url::Url;

use crate::fetch::TileFetcher;
use crate::raster::{template_tiling, TilingScheme};
use crate::template::TileTemplate;

/// Why a TileJSON document could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TileJsonError {
    #[error("TileJSON at {url}: {message}")]
    Invalid { url: Box<Url>, message: String },
    #[error("TileJSON at {url}: {source}")]
    Fetch {
        url: Box<Url>,
        #[source]
        source: Box<crate::fetch::FetchError>,
    },
}

/// How a layer counts its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowOrder {
    /// From the north edge.
    #[default]
    Xyz,
    /// From the south edge.
    Tms,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    tilejson: String,
    tiles: Vec<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    attribution: Option<String>,
    #[serde(default)]
    scheme: RowOrder,
    #[serde(default)]
    minzoom: Option<u32>,
    #[serde(default)]
    maxzoom: Option<u32>,
    #[serde(default)]
    bounds: Option<[f64; 4]>,
    #[serde(default)]
    tile_size: Option<u32>,
}

/// A TileJSON document, read: see the module.
#[derive(Debug, Clone, PartialEq)]
pub struct TileJson {
    /// The first tile URL, absolute, its words as written.
    pub tiles: String,
    pub name: Option<String>,
    pub attribution: Option<String>,
    pub scheme: RowOrder,
    pub minzoom: u32,
    pub maxzoom: u32,
    /// West, south, east, north, degrees.
    pub bounds: Option<[f64; 4]>,
    pub tile_size: Option<u32>,
}

/// What stands in for a brace while a relative URL is resolved: `Url::join`
/// would percent-encode the braces themselves.
const OPEN: &str = "tuile-open-brace-";
const CLOSE: &str = "-tuile-close-brace";

impl TileJson {
    /// The document `bytes`, served at `url`.
    pub fn parse(url: &Url, bytes: &[u8]) -> Result<Self, TileJsonError> {
        let invalid = |message: String| TileJsonError::Invalid {
            url: Box::new(url.clone()),
            message,
        };
        let raw: Raw = serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
        if !raw.tilejson.starts_with(['1', '2', '3']) {
            return Err(invalid(format!(
                "version {:?} is not one this reader knows",
                raw.tilejson
            )));
        }
        let first = raw
            .tiles
            .first()
            .ok_or_else(|| invalid("names no tiles".to_owned()))?;
        let tiles = resolve(url, first).map_err(invalid)?;
        let (minzoom, maxzoom) = (raw.minzoom.unwrap_or(0), raw.maxzoom.unwrap_or(30));
        if minzoom > maxzoom || maxzoom > TilingScheme::MAX_LEVEL {
            return Err(invalid(format!(
                "zoom {minzoom}..{maxzoom} is not a range of levels"
            )));
        }
        if raw.tile_size == Some(0) {
            return Err(invalid("a tile is at least one pixel".to_owned()));
        }
        Ok(Self {
            tiles,
            name: raw.name,
            attribution: raw.attribution,
            scheme: raw.scheme,
            minzoom,
            maxzoom,
            bounds: raw.bounds,
            tile_size: raw.tile_size,
        })
    }

    /// The document at `url`, fetched through `fetcher`.
    pub async fn open<F: TileFetcher + ?Sized>(
        fetcher: &F,
        url: &Url,
    ) -> Result<Self, TileJsonError> {
        let bytes = fetcher
            .fetch(url)
            .await
            .map_err(|source| TileJsonError::Fetch {
                url: Box::new(url.clone()),
                source: Box::new(source),
            })?;
        Self::parse(url, &bytes)
    }

    /// The tiles' template: rows from the south edge where the layer says
    /// `tms`.
    pub fn template(&self) -> TileTemplate {
        match self.scheme {
            RowOrder::Xyz => TileTemplate::parse(&self.tiles),
            RowOrder::Tms => TileTemplate::parse(&self.tiles.replace("{y}", "{-y}")),
        }
    }

    /// The grid: web-mercator (TileJSON's), `tileSize` pixels or
    /// `default_tile_size`, from `minzoom` to `maxzoom`.
    pub fn tiling(&self, default_tile_size: u32) -> TilingScheme {
        template_tiling(false, None)
            .with_tile_size(self.tile_size.unwrap_or(default_tile_size))
            .with_levels(self.minzoom, self.maxzoom)
    }
}

/// `tile`, absolute: as it is when it is, else against `base`.
fn resolve(base: &Url, tile: &str) -> Result<String, String> {
    let hidden = tile.replace('{', OPEN).replace('}', CLOSE);
    let joined = match Url::parse(&hidden) {
        Ok(absolute) => absolute,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            base.join(&hidden).map_err(|e| e.to_string())?
        }
        Err(e) => return Err(format!("the tile URL {tile:?} is not a URL: {e}")),
    };
    Ok(joined.as_str().replace(OPEN, "{").replace(CLOSE, "}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::ImageryCoord;

    fn url() -> Url {
        Url::parse("https://tiles.example.org/relief/tilejson.json").unwrap()
    }

    /// A document as servers write them: its template, levels, size, bounds
    /// and credit.
    #[test]
    fn a_document_names_its_tiles_levels_and_credit() {
        let doc = br#"{
            "tilejson": "3.0.0",
            "name": "Relief",
            "tiles": ["https://tiles.example.org/relief/{z}/{x}/{y}.webp"],
            "minzoom": 0, "maxzoom": 12, "tileSize": 512,
            "bounds": [-180, -85.0511, 180, 85.0511],
            "attribution": "(c) Example relief",
            "vector_layers": []
        }"#;
        let tj = TileJson::parse(&url(), doc).unwrap();
        assert_eq!(tj.attribution.as_deref(), Some("(c) Example relief"));
        let scheme = tj.tiling(256);
        assert_eq!(
            (scheme.tile_size, scheme.minimum_level, scheme.maximum_level),
            (512, 0, 12)
        );
        assert_eq!(
            tj.template().url(
                ImageryCoord {
                    level: 3,
                    x: 4,
                    y: 2
                },
                &scheme
            ),
            "https://tiles.example.org/relief/3/4/2.webp"
        );
        assert_eq!(tj.bounds.unwrap()[3], 85.0511);
    }

    /// Relative tiles resolve against the document, braces intact; a
    /// layer counting rows from the south has them so; without `tileSize`
    /// the caller's size holds.
    #[test]
    fn relative_tms_tiles_resolve_against_the_document() {
        let doc = br#"{"tilejson": "2.2.0", "tiles": ["tiles/{z}/{x}/{y}.png"], "scheme": "tms", "maxzoom": 5}"#;
        let tj = TileJson::parse(&url(), doc).unwrap();
        assert_eq!(
            tj.tiles,
            "https://tiles.example.org/relief/tiles/{z}/{x}/{y}.png"
        );
        let scheme = tj.tiling(256);
        assert_eq!(scheme.tile_size, 256);
        assert_eq!(
            tj.template().url(
                ImageryCoord {
                    level: 2,
                    x: 1,
                    y: 0
                },
                &scheme
            ),
            "https://tiles.example.org/relief/tiles/2/1/3.png"
        );
    }

    /// What a document is refused for.
    #[test]
    fn a_document_without_tiles_or_with_bad_levels_is_refused() {
        for doc in [
            &br#"{"tilejson": "3.0.0", "tiles": []}"#[..],
            br#"{"tiles": ["https://t.example.org/{z}/{x}/{y}"]}"#,
            br#"{"tilejson": "9.0.0", "tiles": ["https://t.example.org/{z}/{x}/{y}"]}"#,
            br#"{"tilejson": "3.0.0", "tiles": ["https://t.example.org/{z}/{x}/{y}"], "minzoom": 9, "maxzoom": 3}"#,
            br#"not json"#,
        ] {
            assert!(TileJson::parse(&url(), doc).is_err(), "{}", String::from_utf8_lossy(doc));
        }
    }
}
