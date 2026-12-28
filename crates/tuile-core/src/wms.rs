// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A map server's `GetMap`, as a layer of tiles.
//!
//! A Web Map Service draws a map for any box it is asked for. Asked for the
//! boxes of a quadtree's tiles, at the tiles' size, it is a tiled layer like
//! any other: [`GetMap::template`] is a [`TileTemplate`] whose `{bbox}` is
//! the tile's extent, and the rest of the engine reads it as it reads every
//! template.
//!
//! The versions differ in two words and in one order:
//!
//! | | 1.1.1 | 1.3.0 |
//! |---|---|---|
//! | the reference system | `SRS=` | `CRS=` |
//! | `BBOX` on EPSG:4326 | longitude first | **latitude first** (the system's own axis order) |
//! | `BBOX` on EPSG:3857 | east first | east first |
//!
//! Only EPSG:3857 and EPSG:4326 are asked for: the two grids the engine
//! drapes. `TIME=`, for a server with a time dimension, is a parameter like
//! the others ([`GetMap::time`]).

use url::form_urlencoded::byte_serialize;
use url::Url;

use crate::raster::{template_tiling, TilingScheme};
use crate::template::{epsg, AxisOrder, TileTemplate};

/// The version of the service a server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WmsVersion {
    V1_1_1,
    V1_3_0,
}

impl WmsVersion {
    /// `1.1.1` or `1.3.0`, as a request writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1_1_1 => "1.1.1",
            Self::V1_3_0 => "1.3.0",
        }
    }

    /// The version a text names.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "1.1.1" => Some(Self::V1_1_1),
            "1.3.0" => Some(Self::V1_3_0),
            _ => None,
        }
    }
}

/// The format a map service draws a grid of heights in: metres as
/// little-endian 32-bit floats, row 0 the northernmost, one value a pixel
/// centre.
pub const FLOAT_GRID_FORMAT: &str = "image/x-bil;bits=32";

/// A `GetMap` request, every part but the box: see the module.
#[derive(Debug, Clone, PartialEq)]
pub struct GetMap {
    /// The service's address, with whatever query it needs of its own.
    pub service: Url,
    pub version: WmsVersion,
    /// Comma-separated layer names.
    pub layers: String,
    /// Comma-separated style names; empty for each layer's default.
    pub styles: String,
    /// `image/png`, `image/jpeg`.
    pub format: String,
    /// Whether to ask for a transparent background: an overlay's.
    pub transparent: bool,
    /// On the geographic grid (EPSG:4326) rather than web-mercator
    /// (EPSG:3857).
    pub geographic: bool,
    /// Pixels a side.
    pub tile_size: u32,
    /// The time dimension's value, when the server has one.
    pub time: Option<String>,
}

impl GetMap {
    /// The grid the tiles are asked on.
    pub fn tiling(&self) -> TilingScheme {
        template_tiling(self.geographic, None).with_tile_size(self.tile_size)
    }

    /// The tiles' template: the service's address and query, the request's
    /// parameters, and `BBOX={bbox}` in the version's axis order.
    pub fn template(&self) -> TileTemplate {
        let scheme = self.tiling();
        let system = match self.version {
            WmsVersion::V1_1_1 => "SRS",
            WmsVersion::V1_3_0 => "CRS",
        };
        let axes = match (self.version, self.geographic) {
            (WmsVersion::V1_3_0, true) => AxisOrder::NorthEast,
            _ => AxisOrder::EastNorth,
        };
        let encode = |text: &str| byte_serialize(text.as_bytes()).collect::<String>();
        let mut text = self.service.as_str().to_owned();
        text.push(if self.service.query().is_some() {
            '&'
        } else {
            '?'
        });
        text.push_str(&format!(
            "SERVICE=WMS&REQUEST=GetMap&VERSION={}&LAYERS={}&STYLES={}&FORMAT={}&TRANSPARENT={}&{system}={}\
             &WIDTH={{width}}&HEIGHT={{height}}&BBOX={{bbox}}",
            self.version.as_str(),
            encode(&self.layers),
            encode(&self.styles),
            encode(&self.format),
            if self.transparent { "TRUE" } else { "FALSE" },
            epsg(scheme.projection),
        ));
        if let Some(time) = &self.time {
            text.push_str(&format!("&TIME={}", encode(time)));
        }
        TileTemplate::parse(&text).with_axis_order(axes)
    }

    /// The request for any box on the geographic grid, degrees, drawn
    /// `width × height` pixels: what a reader of a grid of values asks
    /// for, its pixel centres where it wants its samples. `None` on the
    /// web-mercator grid, whose boxes are metres.
    pub fn box_url(
        &self,
        (west, south, east, north): (f64, f64, f64, f64),
        width: u32,
        height: u32,
    ) -> Option<String> {
        if !self.geographic {
            return None;
        }
        let bbox = match self.version {
            WmsVersion::V1_3_0 => format!("{south},{west},{north},{east}"),
            WmsVersion::V1_1_1 => format!("{west},{south},{east},{north}"),
        };
        Some(
            self.template()
                .as_str()
                .replace("{width}", &width.to_string())
                .replace("{height}", &height.to_string())
                .replace("{bbox}", &bbox),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::ImageryCoord;

    fn request(version: WmsVersion, geographic: bool) -> GetMap {
        GetMap {
            service: Url::parse("https://maps.example.org/wms?map=ortho").unwrap(),
            version,
            layers: "ortho 2023".to_owned(),
            styles: String::new(),
            format: "image/png".to_owned(),
            transparent: false,
            geographic,
            tile_size: 256,
            time: None,
        }
    }

    /// A box on the geographic grid is asked in the version's axis order,
    /// at the size given; the web-mercator grid has no box in degrees.
    #[test]
    fn a_box_is_asked_in_the_versions_axis_order() {
        let pairs = |url: String| -> Vec<(String, String)> {
            Url::parse(&url)
                .unwrap()
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        };
        let get = |pairs: &[(String, String)], key: &str| {
            pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        let new = request(WmsVersion::V1_3_0, true);
        let asked = pairs(new.box_url((1.5, 43.5, 1.6, 43.6), 79, 79).unwrap());
        assert_eq!(get(&asked, "BBOX").as_deref(), Some("43.5,1.5,43.6,1.6"));
        assert_eq!(get(&asked, "WIDTH").as_deref(), Some("79"));
        assert_eq!(get(&asked, "HEIGHT").as_deref(), Some("79"));
        assert_eq!(get(&asked, "CRS").as_deref(), Some("EPSG:4326"));
        let old = request(WmsVersion::V1_1_1, true);
        let asked = pairs(old.box_url((1.5, 43.5, 1.6, 43.6), 3, 2).unwrap());
        assert_eq!(get(&asked, "BBOX").as_deref(), Some("1.5,43.5,1.6,43.6"));
        assert_eq!(get(&asked, "HEIGHT").as_deref(), Some("2"));
        assert!(request(WmsVersion::V1_3_0, false)
            .box_url((0.0, 0.0, 1.0, 1.0), 2, 2)
            .is_none());
    }

    fn query(get: &GetMap, c: ImageryCoord) -> Vec<(String, String)> {
        let url = Url::parse(&get.template().url(c, &get.tiling())).unwrap();
        url.query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn value(pairs: &[(String, String)], key: &str) -> String {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    /// On the geographic grid, 1.1.1 writes the box longitude first and
    /// 1.3.0 latitude first: tile (1, 2, 1) is 0°..90°E, 90°S..0°.
    #[test]
    fn the_axis_order_follows_the_version_on_the_geographic_grid() {
        let tile = ImageryCoord {
            level: 1,
            x: 2,
            y: 1,
        };
        let old = query(&request(WmsVersion::V1_1_1, true), tile);
        assert_eq!(value(&old, "SRS"), "EPSG:4326");
        assert_eq!(value(&old, "BBOX"), "0,-90,90,0");
        let new = query(&request(WmsVersion::V1_3_0, true), tile);
        assert_eq!(value(&new, "CRS"), "EPSG:4326");
        assert_eq!(value(&new, "BBOX"), "-90,0,0,90");
        assert_eq!(value(&new, "VERSION"), "1.3.0");
        assert_eq!(
            value(&new, "map"),
            "ortho",
            "the service's own query survives"
        );
        assert_eq!(value(&new, "LAYERS"), "ortho 2023");
    }

    /// On web-mercator both versions write metres, east first: the north-
    /// east quarter of the world at level 1.
    #[test]
    fn web_mercator_boxes_are_metres_east_first_in_both_versions() {
        let half = std::f64::consts::PI * crate::geo::WGS84_A;
        let tile = ImageryCoord {
            level: 1,
            x: 1,
            y: 0,
        };
        for version in [WmsVersion::V1_1_1, WmsVersion::V1_3_0] {
            let pairs = query(&request(version, false), tile);
            let numbers: Vec<f64> = value(&pairs, "BBOX")
                .split(',')
                .map(|n| n.parse().unwrap())
                .collect();
            assert_eq!(numbers, [0.0, 0.0, half, half], "{version:?}");
            assert_eq!(value(&pairs, "WIDTH"), "256");
            assert_eq!(value(&pairs, "HEIGHT"), "256");
        }
        assert_eq!(
            value(&query(&request(WmsVersion::V1_1_1, false), tile), "SRS"),
            "EPSG:3857"
        );
    }

    /// The time dimension's value is asked for, and a transparent overlay
    /// says so.
    #[test]
    fn time_and_transparency_are_asked_for() {
        let mut get = request(WmsVersion::V1_3_0, false);
        get.time = Some("2023-06-14".to_owned());
        get.transparent = true;
        let pairs = query(
            &get,
            ImageryCoord {
                level: 0,
                x: 0,
                y: 0,
            },
        );
        assert_eq!(value(&pairs, "TIME"), "2023-06-14");
        assert_eq!(value(&pairs, "TRANSPARENT"), "TRUE");
        assert_eq!(get.template().check("t"), Ok(()));
    }
}
