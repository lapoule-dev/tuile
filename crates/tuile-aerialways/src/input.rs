// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The document: a GeoJSON FeatureCollection of lifts, read into [`Line`]s.
//!
//! The format, as the crate's README states it, is read here and only here.
//! What is malformed is refused with the feature it is in; what is well
//! formed but not a lift drawn in the air (a station, a magic carpet, a
//! value this crate does not know) is left out and counted.

use std::collections::HashMap;

use serde_json::Value;

use crate::kind::Kind;

/// The most a height given in a document may be, metres: the tallest
/// pylons are under 200 m.
pub const TALLEST: f64 = 300.0;

/// A lift: its supports from one end to the other.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub kind: Kind,
    pub name: Option<String>,
    /// Two at least: the first and last are its stations, every one between
    /// a pylon.
    pub supports: Vec<Support>,
}

/// Where a lift is held up: a station at either end, pylons between.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Support {
    /// Degrees, WGS 84.
    pub lon: f64,
    pub lat: f64,
    /// The ground's height there, metres above the WGS 84 ellipsoid, when
    /// the document gives it (a third coordinate); else the host's ground
    /// answers.
    pub ground: Option<f64>,
    /// How high the ropes run over the ground there, metres, when the
    /// document gives it; else the kind's default.
    pub height: Option<f64>,
    pub role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Station,
    Pylon,
}

/// What a document holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Aerialways {
    pub lines: Vec<Line>,
    /// Features left out: neither a lift drawn in the air nor a pylon, or a
    /// line with fewer than two distinct places.
    pub skipped: usize,
}

/// A document that cannot be read, and where: `at` is the node, as a path
/// (`features[3].geometry.coordinates[1]`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("aerialways: {at}: {why}")]
pub struct AerialwayError {
    pub at: String,
    pub why: String,
}

fn refuse<T>(at: &str, why: impl Into<String>) -> Result<T, AerialwayError> {
    Err(AerialwayError {
        at: at.to_owned(),
        why: why.into(),
    })
}

/// A place, as the key a line's vertex and a pylon's point meet on: a
/// ten-millionth of a degree, about a centimetre.
fn key(lon: f64, lat: f64) -> (i64, i64) {
    ((lon * 1e7).round() as i64, (lat * 1e7).round() as i64)
}

/// A height as a document writes it: a number, or text that begins with
/// one (`"25"`, `"25 m"`, `"25m"`). `None` for anything else, or a number
/// that is not over 0 and at most [`TALLEST`].
pub fn height_of(value: &Value) -> Option<f64> {
    let metres = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(text) => {
            let text = text.trim();
            let number = text.strip_suffix('m').unwrap_or(text).trim_end();
            number.parse::<f64>().ok()?
        }
        _ => return None,
    };
    (metres.is_finite() && metres > 0.0 && metres <= TALLEST).then_some(metres)
}

/// A position: `[lon, lat]` or `[lon, lat, ground]`.
fn position(value: &Value, at: &str) -> Result<(f64, f64, Option<f64>), AerialwayError> {
    let Some(items) = value.as_array() else {
        return refuse(at, "a position is an array of two or three numbers");
    };
    if !(2..=3).contains(&items.len()) {
        return refuse(at, "a position is an array of two or three numbers");
    }
    let mut numbers = [0.0; 3];
    for (i, item) in items.iter().enumerate() {
        match item.as_f64() {
            Some(x) if x.is_finite() => numbers[i] = x,
            _ => return refuse(&format!("{at}[{i}]"), "not a number"),
        }
    }
    let [lon, lat, ground] = numbers;
    if !(-180.0..=180.0).contains(&lon) {
        return refuse(&format!("{at}[0]"), "a longitude is in [-180, 180]");
    }
    if !(-90.0..=90.0).contains(&lat) {
        return refuse(&format!("{at}[1]"), "a latitude is in [-90, 90]");
    }
    Ok((lon, lat, (items.len() == 3).then_some(ground)))
}

fn positions(value: &Value, at: &str) -> Result<Vec<(f64, f64, Option<f64>)>, AerialwayError> {
    let Some(items) = value.as_array() else {
        return refuse(at, "a line's coordinates are an array of positions");
    };
    items
        .iter()
        .enumerate()
        .map(|(i, p)| position(p, &format!("{at}[{i}]")))
        .collect()
}

/// A pylon a Point feature states.
#[derive(Debug, Clone, Copy)]
struct Pylon {
    ground: Option<f64>,
    height: Option<f64>,
}

/// A line feature, before its pylons are known.
struct Drawn {
    kind: Kind,
    name: Option<String>,
    height: Option<f64>,
    vertices: Vec<(f64, f64, Option<f64>)>,
}

impl Aerialways {
    /// Reads a document from its text.
    pub fn from_geojson(text: &str) -> Result<Self, AerialwayError> {
        let value: Value = serde_json::from_str(text).map_err(|e| AerialwayError {
            at: String::new(),
            why: format!("not JSON: {e}"),
        })?;
        Self::from_value(&value)
    }

    /// Reads a document already parsed: a FeatureCollection, or one
    /// Feature.
    pub fn from_value(value: &Value) -> Result<Self, AerialwayError> {
        let features: Vec<(&Value, String)> = match value.get("type").and_then(Value::as_str) {
            Some("FeatureCollection") => {
                let Some(features) = value.get("features").and_then(Value::as_array) else {
                    return refuse("features", "a FeatureCollection has an array of features");
                };
                features
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (f, format!("features[{i}]")))
                    .collect()
            }
            Some("Feature") => vec![(value, String::new())],
            _ => return refuse("type", "a document is a FeatureCollection or a Feature"),
        };
        let mut drawn = Vec::new();
        let mut pylons: HashMap<(i64, i64), Pylon> = HashMap::new();
        let mut skipped = 0;
        for (feature, at) in features {
            let dot = if at.is_empty() { "" } else { "." };
            if feature.get("type").and_then(Value::as_str) != Some("Feature") {
                return refuse(&format!("{at}{dot}type"), "not a Feature");
            }
            let properties = feature.get("properties").filter(|p| !p.is_null());
            if properties.is_some_and(|p| !p.is_object()) {
                return refuse(&format!("{at}{dot}properties"), "properties are an object");
            }
            let property = |name: &str| properties.and_then(|p| p.get(name));
            let geometry = match feature.get("geometry") {
                None | Some(Value::Null) => {
                    skipped += 1;
                    continue;
                }
                Some(g) => g,
            };
            let at = format!("{at}{dot}geometry");
            let aerialway = property("aerialway").and_then(Value::as_str);
            let height = property("height").and_then(height_of);
            let coordinates = geometry.get("coordinates");
            let coordinates_at = format!("{at}.coordinates");
            match geometry.get("type").and_then(Value::as_str) {
                Some("Point") if aerialway == Some("pylon") => {
                    let Some(c) = coordinates else {
                        return refuse(&coordinates_at, "a Point has coordinates");
                    };
                    let (lon, lat, ground) = position(c, &coordinates_at)?;
                    pylons.insert(key(lon, lat), Pylon { ground, height });
                }
                Some(kind @ ("LineString" | "MultiLineString")) => {
                    let Some(kind_of_lift) = aerialway.and_then(Kind::named) else {
                        skipped += 1;
                        continue;
                    };
                    let Some(c) = coordinates else {
                        return refuse(&coordinates_at, "a line has coordinates");
                    };
                    let name = property("name").and_then(Value::as_str).map(str::to_owned);
                    let parts = if kind == "LineString" {
                        vec![positions(c, &coordinates_at)?]
                    } else {
                        let Some(parts) = c.as_array() else {
                            return refuse(&coordinates_at, "an array of lines");
                        };
                        parts
                            .iter()
                            .enumerate()
                            .map(|(i, p)| positions(p, &format!("{coordinates_at}[{i}]")))
                            .collect::<Result<_, _>>()?
                    };
                    for vertices in parts {
                        drawn.push(Drawn {
                            kind: kind_of_lift,
                            name: name.clone(),
                            height,
                            vertices,
                        });
                    }
                }
                Some(_) => skipped += 1,
                None => return refuse(&format!("{at}.type"), "a geometry has a type"),
            }
        }
        let mut lines = Vec::with_capacity(drawn.len());
        for line in drawn {
            match supports(&line, &pylons) {
                Some(supports) => lines.push(Line {
                    kind: line.kind,
                    name: line.name,
                    supports,
                }),
                None => skipped += 1,
            }
        }
        Ok(Self { lines, skipped })
    }
}

/// A line's supports: its two ends stations, and between them either the
/// vertices a pylon Point stands on — when the document has any on this
/// line, so that a vertex that only bends the drawing is not a pylon — or
/// every vertex. `None` for a line of fewer than two distinct places.
fn supports(line: &Drawn, pylons: &HashMap<(i64, i64), Pylon>) -> Option<Vec<Support>> {
    let mut vertices = line.vertices.clone();
    vertices.dedup_by(|b, a| key(a.0, a.1) == key(b.0, b.1));
    if vertices.len() < 2 {
        return None;
    }
    let last = vertices.len() - 1;
    let marked = vertices[1..last]
        .iter()
        .any(|v| pylons.contains_key(&key(v.0, v.1)));
    let mut out = Vec::with_capacity(vertices.len());
    for (i, &(lon, lat, ground)) in vertices.iter().enumerate() {
        let pylon = pylons.get(&key(lon, lat));
        let role = if i == 0 || i == last {
            Role::Station
        } else if !marked || pylon.is_some() {
            Role::Pylon
        } else {
            continue;
        };
        out.push(Support {
            lon,
            lat,
            ground: ground.or(pylon.and_then(|p| p.ground)),
            height: match role {
                Role::Pylon => pylon.and_then(|p| p.height).or(line.height),
                Role::Station => None,
            },
            role,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(value: Value) -> Aerialways {
        Aerialways::from_value(&value).expect("a document")
    }

    #[test]
    fn a_line_s_ends_are_stations_and_its_vertices_pylons() {
        let doc = read(json!({
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "properties": { "aerialway": "gondola", "name": "Up" },
                "geometry": { "type": "LineString",
                              "coordinates": [[6.0, 45.0], [6.001, 45.001], [6.002, 45.002]] }
            }]
        }));
        assert_eq!(doc.lines.len(), 1);
        let line = &doc.lines[0];
        assert_eq!(line.kind, Kind::Gondola);
        assert_eq!(line.name.as_deref(), Some("Up"));
        let roles: Vec<Role> = line.supports.iter().map(|s| s.role).collect();
        assert_eq!(roles, [Role::Station, Role::Pylon, Role::Station]);
        assert!(line.supports.iter().all(|s| s.ground.is_none()));
    }

    /// With pylon Points on a line, only the vertices they stand on are
    /// pylons: the others bend the drawing and hold nothing.
    #[test]
    fn pylon_points_say_which_vertices_hold_the_rope() {
        let doc = read(json!({
            "type": "FeatureCollection",
            "features": [
                { "type": "Feature",
                  "properties": { "aerialway": "chair_lift", "height": "14 m" },
                  "geometry": { "type": "LineString",
                                "coordinates": [[6.0, 45.0], [6.001, 45.001],
                                                [6.0015, 45.0015], [6.002, 45.002]] } },
                { "type": "Feature",
                  "properties": { "aerialway": "pylon", "height": 22 },
                  "geometry": { "type": "Point", "coordinates": [6.001, 45.001, 1830.5] } }
            ]
        }));
        let s = &doc.lines[0].supports;
        assert_eq!(s.len(), 3, "the bend at 6.0015 is not a support");
        assert_eq!(s[1].role, Role::Pylon);
        assert_eq!(s[1].height, Some(22.0), "the pylon's own height first");
        assert_eq!(s[1].ground, Some(1830.5), "the pylon's third coordinate");
        assert_eq!(s[0].height, None, "a station has no pylon height");
    }

    #[test]
    fn a_line_s_height_is_its_pylons_unless_they_state_their_own() {
        let doc = read(json!({
            "type": "Feature",
            "properties": { "aerialway": "drag_lift", "height": 6.5 },
            "geometry": { "type": "LineString",
                          "coordinates": [[6.0, 45.0, 1500.0], [6.001, 45.001, 1550.0],
                                          [6.002, 45.002, 1600.0]] }
        }));
        let s = &doc.lines[0].supports;
        assert_eq!(s[1].height, Some(6.5));
        assert_eq!(
            s.iter().map(|s| s.ground).collect::<Vec<_>>(),
            [Some(1500.0), Some(1550.0), Some(1600.0)]
        );
    }

    #[test]
    fn a_multilinestring_is_a_line_a_part() {
        let doc = read(json!({
            "type": "Feature",
            "properties": { "aerialway": "cable_car" },
            "geometry": { "type": "MultiLineString",
                          "coordinates": [[[6.0, 45.0], [6.01, 45.01]],
                                          [[6.01, 45.01], [6.02, 45.03]]] }
        }));
        assert_eq!(doc.lines.len(), 2);
        assert!(doc.lines.iter().all(|l| l.kind == Kind::CableCar));
    }

    #[test]
    fn what_is_not_a_lift_is_left_out_and_counted() {
        let doc = read(json!({
            "type": "FeatureCollection",
            "features": [
                { "type": "Feature", "properties": { "aerialway": "magic_carpet" },
                  "geometry": { "type": "LineString", "coordinates": [[6.0, 45.0], [6.0, 45.001]] } },
                { "type": "Feature", "properties": { "aerialway": "station" },
                  "geometry": { "type": "Point", "coordinates": [6.0, 45.0] } },
                { "type": "Feature", "properties": { "aerialway": "gondola" },
                  "geometry": { "type": "LineString", "coordinates": [[6.0, 45.0], [6.0, 45.0]] } },
                { "type": "Feature", "properties": null, "geometry": null },
                { "type": "Feature", "properties": { "highway": "path" },
                  "geometry": { "type": "LineString", "coordinates": [[6.0, 45.0], [6.0, 45.001]] } }
            ]
        }));
        assert!(doc.lines.is_empty());
        assert_eq!(doc.skipped, 5);
    }

    #[test]
    fn a_malformed_document_is_refused_where_it_is_wrong() {
        let cases = [
            (json!({ "type": "Topology" }), "type"),
            (json!({ "type": "FeatureCollection" }), "features"),
            (
                json!({ "type": "FeatureCollection", "features": [{ "type": "Nope" }] }),
                "features[0].type",
            ),
            (
                json!({ "type": "FeatureCollection", "features": [
                    { "type": "Feature", "properties": { "aerialway": "gondola" },
                      "geometry": { "type": "LineString", "coordinates": [[6.0, 45.0], [6.0, "x"]] } }
                ] }),
                "features[0].geometry.coordinates[1][1]",
            ),
            (
                json!({ "type": "FeatureCollection", "features": [
                    { "type": "Feature", "properties": { "aerialway": "gondola" },
                      "geometry": { "type": "LineString", "coordinates": [[6.0, 95.0], [6.0, 45.0]] } }
                ] }),
                "features[0].geometry.coordinates[0][1]",
            ),
            (
                json!({ "type": "Feature", "properties": 3,
                        "geometry": { "type": "Point", "coordinates": [6.0, 45.0] } }),
                "properties",
            ),
        ];
        for (value, at) in cases {
            let e = Aerialways::from_value(&value).expect_err(at);
            assert_eq!(e.at, at, "{e}");
        }
        assert!(Aerialways::from_geojson("{").is_err());
    }

    #[test]
    fn a_height_is_a_positive_number_of_metres() {
        assert_eq!(height_of(&json!(12)), Some(12.0));
        assert_eq!(height_of(&json!("12.5")), Some(12.5));
        assert_eq!(height_of(&json!("12 m")), Some(12.0));
        assert_eq!(height_of(&json!("12m")), Some(12.0));
        for bad in [
            json!(0),
            json!(-3),
            json!("tall"),
            json!(1000),
            json!(null),
            json!([1]),
        ] {
            assert_eq!(height_of(&bad), None, "{bad}");
        }
    }
}
