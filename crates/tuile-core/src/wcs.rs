// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A coverage server's `GetCoverage`, asked for a box of values.
//!
//! A Web Coverage Service answers the values of a grid — heights, for a
//! terrain model — for any box it is asked for, resampled to the size asked,
//! as a GeoTIFF. Where a map service draws a picture of the data, a coverage
//! service hands the data itself: it is how most national surveys publish
//! their terrain models.
//!
//! A request is on EPSG:4326 unless the entry names a projected system
//! ([`GetCoverage::crs`]): the box given and answered in that system's
//! units (degrees, or metres east and north), its pixels spread over it
//! edge to edge as a map service's are: the box `[west − step/2, east +
//! step/2]` drawn `n` pixels wide puts the pixel centres `step` apart from
//! `west` to `east`. Some servers cut only on their coverage's own
//! projected grid; they are asked there.
//!
//! The two versions in use differ in every word:
//!
//! | | 1.0.0 | 2.0.1 |
//! |---|---|---|
//! | the coverage | `COVERAGE=` | `COVERAGEID=` |
//! | the box | `BBOX=west,south,east,north` with `CRS=` | one `SUBSET=` an axis, by its label, with `SUBSETTINGCRS=` |
//! | the size | `WIDTH=`, `HEIGHT=` | `SCALESIZE=` an axis, by its label |
//! | the answer's system | `RESPONSE_CRS=` | `OUTPUTCRS=` |
//!
//! A 2.0.1 server names its axes itself, and not every server names them
//! alike: the box is cut on the system's axes (`Lat`, `Long` for EPSG:4326),
//! and some servers size the answer by the same labels, others by the grid's
//! own (`i`, `j`). Both are the entry's to state ([`GetCoverage::axes`],
//! [`GetCoverage::scale_axes`]).

use url::Url;

/// The URI of EPSG:4326, as a 2.0.1 request names a system.
const WGS84_URI: &str = "http://www.opengis.net/def/crs/EPSG/0/4326";

/// The URI a 2.0.1 request names EPSG system `code` by.
fn epsg_uri(code: u32) -> String {
    format!("http://www.opengis.net/def/crs/EPSG/0/{code}")
}

/// The version of the service a server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WcsVersion {
    V1_0_0,
    V2_0_1,
}

impl WcsVersion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1_0_0 => "1.0.0",
            Self::V2_0_1 => "2.0.1",
        }
    }

    /// The version a text names.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "1.0.0" => Some(Self::V1_0_0),
            "2.0.1" => Some(Self::V2_0_1),
            _ => None,
        }
    }
}

/// The labels a 2.0.1 server gives the latitude and the longitude axes; on
/// a projected system, the northing and the easting axes (`N`, `E`; `y`,
/// `x`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxisLabels {
    pub latitude: String,
    pub longitude: String,
}

impl Default for AxisLabels {
    /// EPSG:4326's own: `Lat`, `Long`.
    fn default() -> Self {
        Self {
            latitude: "Lat".into(),
            longitude: "Long".into(),
        }
    }
}

/// A `GetCoverage` request, every part but the box: see the module.
#[derive(Debug, Clone, PartialEq)]
pub struct GetCoverage {
    /// The service's address, its own query (a key, a map file) kept.
    pub service: Url,
    pub version: WcsVersion,
    /// The coverage's name (1.0.0) or id (2.0.1).
    pub coverage: String,
    /// The format asked for: a GeoTIFF's name on that server
    /// (`image/tiff`, `GeoTIFF`).
    pub format: String,
    /// The labels the box is cut on (2.0.1).
    pub axes: AxisLabels,
    /// The labels the answer is sized by (2.0.1).
    pub scale_axes: AxisLabels,
    /// The projected system the box is cut and answered on, by EPSG code;
    /// `None` for EPSG:4326.
    pub crs: Option<u32>,
}

impl GetCoverage {
    /// The request for the box (`west`, `south`, `east`, `north`: degrees,
    /// or metres on the projected system [`Self::crs`] names) answered
    /// `width × height` values.
    pub fn box_url(
        &self,
        (west, south, east, north): (f64, f64, f64, f64),
        width: u32,
        height: u32,
    ) -> String {
        let mut url = self.service.clone();
        let (crs, crs_uri) = match self.crs {
            Some(code) => (format!("EPSG:{code}"), epsg_uri(code)),
            None => ("EPSG:4326".to_owned(), WGS84_URI.to_owned()),
        };
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("SERVICE", "WCS")
                .append_pair("VERSION", self.version.as_str())
                .append_pair("REQUEST", "GetCoverage")
                .append_pair("FORMAT", &self.format);
            match self.version {
                WcsVersion::V1_0_0 => {
                    q.append_pair("COVERAGE", &self.coverage)
                        .append_pair("CRS", &crs)
                        .append_pair("RESPONSE_CRS", &crs)
                        .append_pair("BBOX", &format!("{west},{south},{east},{north}"))
                        .append_pair("WIDTH", &width.to_string())
                        .append_pair("HEIGHT", &height.to_string());
                }
                WcsVersion::V2_0_1 => {
                    let (a, s) = (&self.axes, &self.scale_axes);
                    q.append_pair("COVERAGEID", &self.coverage)
                        .append_pair("SUBSETTINGCRS", &crs_uri)
                        .append_pair("OUTPUTCRS", &crs_uri)
                        .append_pair("SUBSET", &format!("{}({south},{north})", a.latitude))
                        .append_pair("SUBSET", &format!("{}({west},{east})", a.longitude))
                        .append_pair(
                            "SCALESIZE",
                            &format!("{}({height}),{}({width})", s.latitude, s.longitude),
                        );
                }
            }
        }
        url.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(version: WcsVersion) -> GetCoverage {
        GetCoverage {
            service: Url::parse("https://survey.example.org/wcs?map=dtm").unwrap(),
            version,
            coverage: "dtm".into(),
            format: "image/tiff".into(),
            axes: AxisLabels::default(),
            scale_axes: AxisLabels {
                latitude: "j".into(),
                longitude: "i".into(),
            },
            crs: None,
        }
    }

    fn pairs(url: &str) -> Vec<(String, String)> {
        Url::parse(url)
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn all<'a>(pairs: &'a [(String, String)], key: &str) -> Vec<&'a str> {
        pairs
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// **1.0.0 asks a box west first, at a width and a height**, the
    /// service's own query kept.
    #[test]
    fn a_1_0_0_request_asks_a_box_and_a_size() {
        let p = pairs(&request(WcsVersion::V1_0_0).box_url((5.0, 52.0, 5.5, 52.25), 79, 81));
        assert_eq!(all(&p, "map"), ["dtm"]);
        assert_eq!(all(&p, "COVERAGE"), ["dtm"]);
        assert_eq!(all(&p, "BBOX"), ["5,52,5.5,52.25"]);
        assert_eq!(all(&p, "WIDTH"), ["79"]);
        assert_eq!(all(&p, "HEIGHT"), ["81"]);
        assert_eq!(all(&p, "CRS"), ["EPSG:4326"]);
        assert_eq!(all(&p, "RESPONSE_CRS"), ["EPSG:4326"]);
    }

    /// **2.0.1 cuts the box on its axes' labels and sizes it on its scale
    /// axes'**, both on EPSG:4326.
    #[test]
    fn a_2_0_1_request_cuts_and_sizes_by_the_labels_given() {
        let p = pairs(&request(WcsVersion::V2_0_1).box_url((5.0, 52.0, 5.5, 52.25), 79, 81));
        assert_eq!(all(&p, "COVERAGEID"), ["dtm"]);
        assert_eq!(all(&p, "SUBSET"), ["Lat(52,52.25)", "Long(5,5.5)"]);
        assert_eq!(all(&p, "SCALESIZE"), ["j(81),i(79)"]);
        assert_eq!(all(&p, "OUTPUTCRS"), [WGS84_URI]);
        assert_eq!(all(&p, "SUBSETTINGCRS"), [WGS84_URI]);
    }

    /// **A coverage cut on its own projected grid is asked there**: the box
    /// in metres east and north, the system named, the axes by the labels
    /// the entry gives.
    #[test]
    fn a_projected_box_is_asked_on_its_system() {
        let mut get = request(WcsVersion::V2_0_1);
        get.crs = Some(25832);
        get.axes = AxisLabels {
            latitude: "y".into(),
            longitude: "x".into(),
        };
        get.scale_axes = get.axes.clone();
        let p = pairs(&get.box_url((477_000.0, 5_550_000.0, 478_000.0, 5_551_000.0), 80, 81));
        assert_eq!(
            all(&p, "SUBSET"),
            ["y(5550000,5551000)", "x(477000,478000)"]
        );
        assert_eq!(all(&p, "SCALESIZE"), ["y(81),x(80)"]);
        let uri = "http://www.opengis.net/def/crs/EPSG/0/25832";
        assert_eq!(all(&p, "SUBSETTINGCRS"), [uri]);
        assert_eq!(all(&p, "OUTPUTCRS"), [uri]);

        get.version = WcsVersion::V1_0_0;
        let p = pairs(&get.box_url((477_000.0, 5_550_000.0, 478_000.0, 5_551_000.0), 80, 81));
        assert_eq!(all(&p, "CRS"), ["EPSG:25832"]);
        assert_eq!(all(&p, "RESPONSE_CRS"), ["EPSG:25832"]);
        assert_eq!(all(&p, "BBOX"), ["477000,5550000,478000,5551000"]);
    }
}
