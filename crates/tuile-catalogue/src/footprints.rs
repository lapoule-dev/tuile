// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! When the pixels at a point were captured, from capture footprints.
//!
//! A mosaic is made of many flights, and its pixels have as many capture
//! dates. Its producer may publish the footprints: polygons, each with the
//! day of its flight and often its ground sample distance, as features of a
//! feature service or a GeoJSON document. [`Footprints::at`] answers, at a
//! point, which footprints hold it — "captured on which day, at what
//! resolution" — by point in polygon. Nothing here draws anything.
//!
//! **Bounded memory.** A feature service is asked for the features of one
//! cell of a grid of `cell_degrees` at a time, the cells around the point
//! asked; the cells held are counted ([`Footprints::held_bytes`]) and the
//! least recently used are let go past `max_bytes`, never the cell just
//! asked. A GeoJSON document is one cell, read whole and counted the same.
//! Both numbers are the host's to give.
//!
//! Coordinates are GeoJSON's: longitude and latitude in degrees, WGS 84.
//! Rings are tested even-odd, so holes are holes; a multi-polygon holds a
//! point when one of its polygons does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tuile_contracts::fetch::{FetchError, TileFetcher};
use tuile_contracts::template::AxisOrder;
use url::Url;

use crate::entry::{FootprintsAt, FootprintsReader};
use crate::time::{parse_period, Period};

/// One footprint: where, captured when, at what ground sample distance.
#[derive(Debug, Clone, PartialEq)]
pub struct Footprint {
    /// Polygons, each its rings, each ring its points (longitude,
    /// latitude), degrees.
    pub polygons: Vec<Vec<Vec<(f64, f64)>>>,
    /// The capture, as the property gives it: a day, usually.
    pub captured: Period,
    /// Metres, when the source gives it.
    pub gsd: Option<f64>,
}

impl Footprint {
    /// Whether it holds the point.
    pub fn holds(&self, lon: f64, lat: f64) -> bool {
        self.polygons
            .iter()
            .any(|rings| rings.iter().filter(|ring| crosses(ring, lon, lat)).count() % 2 == 1)
    }

    /// Roughly what holding it costs, bytes.
    fn bytes(&self) -> usize {
        let points: usize = self.polygons.iter().flatten().map(Vec::len).sum();
        std::mem::size_of::<Self>() + points * std::mem::size_of::<(f64, f64)>()
    }
}

/// Whether a ray east from the point crosses the ring an odd number of
/// times.
fn crosses(ring: &[(f64, f64)], lon: f64, lat: f64) -> bool {
    let mut inside = false;
    let n = ring.len();
    for i in 0..n {
        let (x1, y1) = ring[i];
        let (x2, y2) = ring[(i + n - 1) % n];
        if (y1 > lat) != (y2 > lat) && lon < x1 + (lat - y1) * (x2 - x1) / (y2 - y1) {
            inside = !inside;
        }
    }
    inside
}

/// Why footprints could not be read.
#[derive(Debug, thiserror::Error)]
pub enum FootprintsError {
    #[error("footprints at {url}: {source}")]
    Fetch {
        url: String,
        source: Box<FetchError>,
    },
    #[error("footprints at {url}: {message}")]
    Invalid { url: String, message: String },
}

/// The footprints a document holds, each with its capture date read from
/// `date_property`. A feature with no geometry of area or no readable date
/// is passed over: it answers nothing.
pub fn read_features(
    bytes: &[u8],
    date_property: &str,
    gsd_property: Option<&str>,
) -> Result<Vec<Footprint>, String> {
    let document: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let features = document
        .get("features")
        .and_then(serde_json::Value::as_array)
        .ok_or("not a feature collection")?;
    Ok(features
        .iter()
        .filter_map(|f| feature(f, date_property, gsd_property))
        .collect())
}

fn feature(
    f: &serde_json::Value,
    date_property: &str,
    gsd_property: Option<&str>,
) -> Option<Footprint> {
    let properties = f.get("properties")?;
    let date = properties.get(date_property)?.as_str()?;
    // A day written with a zone, as some services write dates.
    let captured = parse_period(date.trim_end_matches(['Z', 'z'])).ok()?;
    let gsd = gsd_property
        .and_then(|p| properties.get(p))
        .and_then(|v| match v {
            serde_json::Value::Number(n) => n.as_f64(),
            serde_json::Value::String(s) => s.trim().parse().ok(),
            _ => None,
        });
    let geometry = f.get("geometry")?;
    let coordinates = geometry.get("coordinates")?;
    let polygons = match geometry.get("type")?.as_str()? {
        "Polygon" => vec![polygon(coordinates)?],
        "MultiPolygon" => coordinates
            .as_array()?
            .iter()
            .map(polygon)
            .collect::<Option<_>>()?,
        _ => return None,
    };
    Some(Footprint {
        polygons,
        captured,
        gsd,
    })
}

fn polygon(rings: &serde_json::Value) -> Option<Vec<Vec<(f64, f64)>>> {
    rings
        .as_array()?
        .iter()
        .map(|ring| {
            ring.as_array()?
                .iter()
                .map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
                .collect()
        })
        .collect()
}

/// One cell held: its footprints, what they cost and when it was last asked.
struct Cell {
    footprints: Arc<Vec<Footprint>>,
    cost: usize,
    asked: u64,
}

/// The cells held, and when each was last asked.
#[derive(Default)]
struct Held {
    cells: HashMap<(i64, i64), Cell>,
    bytes: usize,
    clock: u64,
}

/// See the module.
pub struct Footprints {
    reader: FootprintsReader,
    fetcher: Arc<dyn TileFetcher>,
    cell_degrees: f64,
    max_bytes: usize,
    held: Mutex<Held>,
}

impl Footprints {
    /// The footprints `reader` names, fetched by `fetcher`, a feature
    /// service asked by cells of `cell_degrees`, at most `max_bytes` held.
    pub fn new(
        reader: FootprintsReader,
        fetcher: Arc<dyn TileFetcher>,
        cell_degrees: f64,
        max_bytes: usize,
    ) -> Self {
        Self {
            reader,
            fetcher,
            cell_degrees: cell_degrees.clamp(1e-6, 360.0),
            max_bytes,
            held: Mutex::new(Held::default()),
        }
    }

    /// What the cells held cost, bytes.
    pub fn held_bytes(&self) -> usize {
        self.held.lock().expect("footprints").bytes
    }

    /// The footprints that hold the point (longitude, latitude, degrees),
    /// the latest capture first.
    pub async fn at(&self, lon: f64, lat: f64) -> Result<Vec<Footprint>, FootprintsError> {
        let cell = self.cell_of(lon, lat);
        let held = self.cell(cell).await?;
        let mut found: Vec<Footprint> =
            held.iter().filter(|f| f.holds(lon, lat)).cloned().collect();
        found.sort_by(|a, b| b.captured.start.total_cmp(&a.captured.start));
        Ok(found)
    }

    fn cell_of(&self, lon: f64, lat: f64) -> (i64, i64) {
        match self.reader.at {
            FootprintsAt::File(_) => (0, 0),
            FootprintsAt::Service { .. } => (
                ((lon + 180.0) / self.cell_degrees).floor() as i64,
                ((lat + 90.0) / self.cell_degrees).floor() as i64,
            ),
        }
    }

    async fn cell(&self, cell: (i64, i64)) -> Result<Arc<Vec<Footprint>>, FootprintsError> {
        {
            let mut held = self.held.lock().expect("footprints");
            held.clock += 1;
            let now = held.clock;
            if let Some(entry) = held.cells.get_mut(&cell) {
                entry.asked = now;
                return Ok(Arc::clone(&entry.footprints));
            }
        }
        let url = self.url_of(cell);
        let invalid = |message: String| FootprintsError::Invalid {
            url: url.clone(),
            message,
        };
        let parsed = Url::parse(&url).map_err(|e| invalid(e.to_string()))?;
        let bytes = self
            .fetcher
            .fetch(&parsed)
            .await
            .map_err(|source| FootprintsError::Fetch {
                url: url.clone(),
                source: Box::new(source),
            })?;
        let footprints = read_features(
            &bytes,
            &self.reader.date_property,
            self.reader.resolution_property.as_deref(),
        )
        .map_err(invalid)?;
        let cost = footprints.iter().map(Footprint::bytes).sum::<usize>();
        let footprints = Arc::new(footprints);
        let mut held = self.held.lock().expect("footprints");
        let asked = held.clock;
        let replaced = held.cells.insert(
            cell,
            Cell {
                footprints: Arc::clone(&footprints),
                cost,
                asked,
            },
        );
        held.bytes += cost;
        if let Some(replaced) = replaced {
            held.bytes -= replaced.cost;
        }
        self.let_go(&mut held, cell);
        Ok(footprints)
    }

    /// Lets the least recently asked cells go past the bound, never `kept`.
    fn let_go(&self, held: &mut Held, kept: (i64, i64)) {
        while held.bytes > self.max_bytes {
            let oldest = held
                .cells
                .iter()
                .filter(|(k, _)| **k != kept)
                .min_by_key(|(_, held)| held.asked)
                .map(|(k, _)| *k);
            let Some(oldest) = oldest else { break };
            if let Some(gone) = held.cells.remove(&oldest) {
                held.bytes -= gone.cost;
            }
        }
    }

    fn url_of(&self, (cx, cy): (i64, i64)) -> String {
        match &self.reader.at {
            FootprintsAt::File(url) => url.to_string(),
            FootprintsAt::Service { template, axes } => {
                let d = self.cell_degrees;
                let (west, south) = (cx as f64 * d - 180.0, cy as f64 * d - 90.0);
                let (east, north) = ((west + d).min(180.0), (south + d).min(90.0));
                let bbox = match axes {
                    AxisOrder::EastNorth => format!("{west},{south},{east},{north}"),
                    AxisOrder::NorthEast => format!("{south},{west},{north},{east}"),
                };
                template.replace("{bbox}", &bbox)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    /// A feature service of generated squares: one footprint per whole
    /// degree, captured on a day that numbers it, answering the features
    /// whose square meets the box it is asked for.
    struct Squares {
        asked: Mutex<Vec<String>>,
    }

    fn square(lon: i32, lat: i32) -> serde_json::Value {
        let (x, y) = (f64::from(lon), f64::from(lat));
        let day = 1 + (lon.rem_euclid(28)) as u32;
        serde_json::json!({
            "type": "Feature",
            "properties": { "date_vol": format!("2021-03-{day:02}Z"), "res": 0.2 },
            "geometry": { "type": "Polygon", "coordinates": [[[x, y], [x + 1.0, y], [x + 1.0, y + 1.0], [x, y + 1.0], [x, y]]] }
        })
    }

    #[async_trait::async_trait]
    impl TileFetcher for Squares {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            self.asked.lock().unwrap().push(url.to_string());
            let bbox = url
                .query_pairs()
                .find(|(k, _)| k == "BBOX")
                .unwrap()
                .1
                .into_owned();
            let n: Vec<f64> = bbox
                .split(',')
                .take(4)
                .map(|v| v.parse().unwrap())
                .collect();
            // Asked south, west, north, east.
            let (south, west, north, east) = (n[0], n[1], n[2], n[3]);
            let mut features = Vec::new();
            for lon in west.floor() as i32..east.ceil() as i32 {
                for lat in south.floor() as i32..north.ceil() as i32 {
                    features.push(square(lon, lat));
                }
            }
            let doc = serde_json::json!({ "type": "FeatureCollection", "features": features });
            Ok(Bytes::from(serde_json::to_vec(&doc).unwrap()))
        }
    }

    fn service(max_bytes: usize) -> (Footprints, Arc<Squares>) {
        let squares = Arc::new(Squares {
            asked: Mutex::new(Vec::new()),
        });
        let reader = FootprintsReader {
            at: FootprintsAt::Service {
                template:
                    "https://features.example.org/wfs?REQUEST=GetFeature&BBOX={bbox},EPSG:4326"
                        .to_owned(),
                axes: AxisOrder::NorthEast,
            },
            date_property: "date_vol".to_owned(),
            resolution_property: Some("res".to_owned()),
        };
        (
            Footprints::new(reader, squares.clone(), 2.0, max_bytes),
            squares,
        )
    }

    /// A point is answered by the footprint that holds it: its day and its
    /// ground sample distance, the box asked in the service's axis order.
    #[test]
    fn a_point_is_answered_by_the_footprint_that_holds_it() {
        let (footprints, squares) = service(usize::MAX);
        let found = futures_executor::block_on(footprints.at(3.5, 45.5)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].captured, parse_period("2021-03-04").unwrap());
        assert_eq!(found[0].gsd, Some(0.2));
        assert!(squares.asked.lock().unwrap()[0].contains("BBOX=44,2,46,4,EPSG:4326"));
        // The same cell again: held, not asked.
        futures_executor::block_on(footprints.at(2.5, 44.5)).unwrap();
        assert_eq!(squares.asked.lock().unwrap().len(), 1);
    }

    /// Past the bound, the least recently asked cell is let go and asked
    /// again when it is needed.
    #[test]
    fn held_footprints_are_bounded_and_counted() {
        let (probe, _) = service(usize::MAX);
        futures_executor::block_on(probe.at(0.5, 0.5)).unwrap();
        let one_cell = probe.held_bytes();
        assert!(one_cell > 0);
        let (footprints, squares) = service(one_cell * 2);
        for lon in [0.5, 2.5, 4.5] {
            futures_executor::block_on(footprints.at(lon, 0.5)).unwrap();
        }
        assert!(footprints.held_bytes() <= one_cell * 2);
        futures_executor::block_on(footprints.at(0.5, 0.5)).unwrap();
        assert_eq!(
            squares.asked.lock().unwrap().len(),
            4,
            "the first cell was let go"
        );
    }

    /// Rings are even-odd: a point in a hole is not held; a multi-polygon
    /// holds a point one of its polygons holds.
    #[test]
    fn holes_are_holes() {
        let ring = |a: f64, b: f64| vec![(a, a), (b, a), (b, b), (a, b), (a, a)];
        let footprint = Footprint {
            polygons: vec![
                vec![ring(0.0, 10.0), ring(4.0, 6.0)],
                vec![ring(20.0, 21.0)],
            ],
            captured: parse_period("2020").unwrap(),
            gsd: None,
        };
        assert!(footprint.holds(2.0, 2.0));
        assert!(!footprint.holds(5.0, 5.0));
        assert!(footprint.holds(20.5, 20.5));
        assert!(!footprint.holds(15.0, 15.0));
        let doc = br#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"d":"no date"},"geometry":{"type":"Point","coordinates":[0,0]}}]}"#;
        assert!(read_features(doc, "d", None).unwrap().is_empty());
    }
}
