// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `camera`: where the eye is (section 9). This version reads planned
//! spans: one, written as the camera's operator — `pose` or `follow` — or
//! several in sequence, `then`; and beside them the field of view, how one
//! span hands over to the next (`blend_s`) and the eye's clearance over the
//! ground (`clear`):
//!
//! ```yaml
//! camera:
//!   pose:                                   # an eye that stays and turns
//!     eye: { lon: 6.8872, lat: 45.8790, height_m: 4050 }
//!     heading_deg: { turn: { from_deg: 120, turns: 1, over_s: 20 } }
//!     pitch_deg: { keys: [[0, 6, pass], [10, 9, pass], [20, 11]] }
//!   field_deg: { keys: [[0, 50], [14, 45, smooth], [24, 55]] }
//! ```
//!
//! ```yaml
//! camera:
//!   follow:                                 # an eye behind a subject
//!     subject: { timed: { of: { line: [[6.208, 45.837, 494], [6.265, 45.845, 1685]] },
//!                         stops: [[0, "2026-06-21T06:30:00+02:00"],
//!                                 [1, "2026-06-21T11:00:00+02:00"]] } }
//!     heading_deg: 250
//!     pitch_deg: 21
//!     distance_m: 1030
//!     look_at: { offset: { of: subject, up_m: 210 } }   # the subject when left out
//! ```
//!
//! ```yaml
//! camera:
//!   then:                                   # one span after another
//!     - follow: { subject: { ref: walk }, heading_deg: { course: { of: { ref: walk }, over_m: 600 } },
//!                 pitch_deg: 27, distance_m: 1342 }
//!       until: summit                       # a chapter of `time`, or a shown second
//!     - follow: { subject: { ref: walk }, heading_deg: { turn: { rate_deg_s: 8 } },
//!                 pitch_deg: 31, distance_m: 2915 }
//!       until: 24                           # the last one's end is the film's length
//!   blend_s: 2                              # from one span to the next
//!   clear: { clearance_m: 60, level: 12 } # over the ground, for every span
//! ```
//!
//! Every span reads the film's own shown clock, not one of its own. A
//! `turn` in a span starts with the span, and one with no `from_deg` starts
//! from the heading the span before ends with: read once, when the scene
//! is compiled. Past the end of the last span the view holds.
//!
//! Every number of a pose and of `follow` is an expression on the shown
//! clock (section 4): a constant, `keys`, and for a heading `turn`, or the
//! `course` of a timed line. A place
//! — the eye, the subject, the point an offset starts from — is a constant
//! place, `keys` of places, a line `timed` by stops on the scene's clock, or
//! a `ref` to a place or a timed line of `define`.
//!
//! Units and frames: a place is WGS 84, longitude and latitude in degrees
//! (east and north positive), its height in metres above the ellipsoid;
//! every number is `f64`. The heading is degrees clockwise from true north.
//! The pitch is the angle of the line of sight **below** the horizon: 0
//! looks level, 90 straight down, a negative pitch looks up into the sky.
//! The field of view is the picture's vertical angle, in degrees.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::de::VariantAccess;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::decode::{self, refuse, Result, Shape, Shaped};
use crate::define::{Definitions, Ref};
use crate::document::{Chapters, Moment, When};
use crate::error::{ErrorKind, Found};
use crate::expr::{self, short_way, Degrees, Expr, ExprValue};
use crate::extension::Argument;
use crate::path::Path;

/// A place: WGS 84 longitude and latitude in degrees, and a height in
/// metres above the ellipsoid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// Degrees, east positive, -180 to 180.
    pub lon: f64,
    /// Degrees, north positive, -90 to 90.
    pub lat: f64,
    /// Metres above the WGS 84 ellipsoid. Not above the ground: the relief
    /// is a source, not known when the document is read.
    pub height_m: f64,
}

pub(crate) const PLACE_LATER: &[(&str, &str)] = &[(
    "above_ground_m",
    "a height above the ground, `above_ground_m`,",
)];

/// The keys a place is written with: a map holding one of them is a place,
/// not an operator.
const PLACE_KEYS: &[&str] = &["lon", "lat", "height_m", "above_ground_m"];

/// A place's longitude and latitude in their ranges, checked as the place
/// is read, before the rest of its pose.
pub(crate) fn check_place(value: &Value, path: &Path) -> Result<()> {
    for (key, bound, limit) in [("lon", "a longitude", 180.0), ("lat", "a latitude", 90.0)] {
        if let Some(x) = value.get(key).filter(|x| x.is_number()) {
            let at = path.key(key);
            decode::within(decode::number(x, &at)?, &at, -limit, limit, bound)?;
        }
    }
    Ok(())
}

/// A longitude brought back within [-180, 180).
fn wrap_lon(lon: f64) -> f64 {
    (lon + 180.0).rem_euclid(360.0) - 180.0
}

/// Keys of places move in longitude (the short way round), latitude and
/// height, each number on its own: a line of constant bearing between two
/// keys, not the great circle. Over keys a few kilometres apart the two
/// differ by far less than a metre.
impl ExprValue for Place {
    const EXPR_FORM: &'static str = "ExprPlace";

    fn lerp(a: &Self, b: &Self, s: f64) -> Self {
        let delta = Self::delta(a, b);
        Self::shifted(a, &delta.iter().map(|d| d * s).collect::<Vec<_>>())
    }

    fn components(&self) -> Vec<(Option<usize>, f64)> {
        vec![(None, self.lon), (None, self.lat), (None, self.height_m)]
    }

    fn map_numbers(&self, f: &dyn Fn(f64) -> f64) -> Self {
        Place {
            lon: f(self.lon),
            lat: f(self.lat),
            height_m: f(self.height_m),
        }
    }

    fn delta(a: &Self, b: &Self) -> Vec<f64> {
        vec![
            short_way(a.lon, b.lon),
            b.lat - a.lat,
            b.height_m - a.height_m,
        ]
    }

    fn shifted(a: &Self, by: &[f64]) -> Self {
        let d = |i: usize| by.get(i).copied().unwrap_or(0.0);
        Place {
            lon: wrap_lon(a.lon + d(0)),
            lat: a.lat + d(1),
            height_m: a.height_m + d(2),
        }
    }
}

/// An expression of places: a map holding a place's keys is a place, an
/// object of one other key is an operator, read as every expression's.
pub(crate) fn check_place_expr(value: &Value, path: &Path) -> Result<()> {
    match value {
        Value::Object(entries)
            if entries.len() == 1 && !entries.keys().any(|k| PLACE_KEYS.contains(&k.as_str())) =>
        {
            expr::check_place_form(value, path)
        }
        _ => Ok(()),
    }
}

/// An operator object read where its operator is the one key: `{ timed: …
/// }` where a place is, `{ turn: … }` where a heading is. A map holding
/// one of `operators` and another key is refused as no expression.
fn check_operator(value: &Value, path: &Path, operators: &[&str]) -> Result<()> {
    match value {
        Value::Object(entries) if operators.iter().any(|o| entries.contains_key(*o)) => {
            expr::only_key(entries, path).map(|_| ())
        }
        _ => Ok(()),
    }
}

// ── A place over time ───────────────────────────────────────────────────

/// A place over time: a constant place, keys of places on the shown clock,
/// a line timed by stops on the scene's clock, or a reference to one.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Track {
    /// A place, or `{ keys: [[shown_s, place], …] }`.
    Expr(Expr<Place>),
    /// `{ timed: { of: { line: … }, stops: … } }`.
    Timed(Timed),
    /// `{ ref: name }`: a place or a timed line of `define`. A compiled
    /// scene holds none.
    Ref(Ref),
}

impl From<Place> for Track {
    fn from(place: Place) -> Self {
        Track::Expr(Expr::constant(place))
    }
}

pub(crate) fn check_track(value: &Value, path: &Path) -> Result<()> {
    check_operator(value, path, &["timed", "ref"])
}

impl<'de> Shaped<'de> for Track {
    const NAME: &'static str = "Track";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::MapWithKey => node.newtype_variant().map(Track::Timed),
            Shape::MapWithOther => node.newtype_variant().map(Track::Ref),
            _ => node.newtype_variant().map(Track::Expr),
        }
    }
}

impl<'de> Deserialize<'de> for Track {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// The `timed` operator: a line given times by the author's stops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Timed {
    pub timed: TimedArgs,
}

/// `timed`'s arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct TimedArgs {
    /// The line travelled: written in place, or named in `define`.
    pub of: LineSource,
    /// `[where, when]`: where along the line the subject is at an instant
    /// of the scene. The places never go back and the instants strictly
    /// increase; two stops at one place are a dwell, the subject standing
    /// there while the world's clock goes on. Between two stops the
    /// subject moves at a constant speed along the line; before the first
    /// and after the last it stands at their place. On the scene's clock;
    /// `along` and `along_m` say it on the shown one instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(min = 1))]
    pub stops: Vec<Stop>,
    /// Where along the line the subject is at each authored second, as a
    /// share of its length from 0 (its start) to 1 (its end): a constant,
    /// or `{ keys: [[shown_s, share, ease], …] }` on the shown clock, each
    /// key's ease carrying the subject to the next. The share never goes
    /// back; a key that repeats the one before holds the subject there
    /// while the world's clock (`time.pace`) goes on. In place of `stops`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub along: Option<Expr<f64>>,
    /// `along` in metres from the line's start, within its length.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub along_m: Option<Expr<f64>>,
}

pub(crate) const TIMED_LATER: &[(&str, &str)] = &[
    ("law", "a line timed by a law of progress, `timed.law`,"),
    ("start", "a timed line's `start`"),
    ("arrive", "a timed line's `arrive`"),
    ("between", "a law between two stops, `timed.between`,"),
    ("scale", "a timed line's `scale`"),
];

/// A line read where one is needed: written in place, or a reference.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum LineSource {
    /// `{ line: … }`.
    Line(Line),
    /// `{ ref: name }`: a line of `define`. A compiled scene holds none.
    Ref(Ref),
}

impl<'de> Shaped<'de> for LineSource {
    const NAME: &'static str = "LineSource";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::MapWithKey => node.newtype_variant().map(LineSource::Ref),
            _ => node.newtype_variant().map(LineSource::Line),
        }
    }
}

impl<'de> Deserialize<'de> for LineSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

impl LineSource {
    /// The line; `None` for a reference, which a compiled scene never
    /// holds.
    pub fn line(&self) -> Option<&Line> {
        match self {
            LineSource::Line(line) => Some(line),
            LineSource::Ref(_) => None,
        }
    }

    /// The line's length, metres; 0 for a reference.
    pub fn length_m(&self) -> f64 {
        self.line().map_or(0.0, Line::length_m)
    }

    fn place_along(&self, metres: f64) -> Place {
        self.line().map_or(NOWHERE, |line| line.place_along(metres))
    }
}

/// The place read off what a valid compiled scene never holds: a line of no
/// point, a reference left in place.
const NOWHERE: Place = Place {
    lon: 0.0,
    lat: 0.0,
    height_m: 0.0,
};

/// A line: its points, each with its height.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// `[lon, lat, height_m]`: WGS 84 degrees and metres above the
    /// ellipsoid, at least two points.
    #[schemars(length(min = 2))]
    pub line: Vec<[f64; 3]>,
}

pub(crate) const LINE_LATER: &[(&str, &str)] =
    &[("heights", "what a line's heights are, `heights`,")];

/// A line's points: at least two, each three numbers in their ranges. A
/// point of two numbers is one draped on the ground, which this version
/// cannot do: the ground is a source, not known when the document is read.
pub(crate) fn check_line(value: &Value, path: &Path) -> Result<()> {
    let Some(points) = value.get("line") else {
        return Ok(());
    };
    let at = path.key("line");
    let Value::Array(points) = points else {
        return decode::wrong(&at, "a line: a list of [lon, lat, height_m]", points);
    };
    if points.len() < 2 {
        return decode::wrong(&at, "a line: at least two points", value);
    }
    for (i, point) in points.iter().enumerate() {
        let at = at.index(i);
        match point.as_array().map(Vec::as_slice) {
            Some([lon, lat, height]) => {
                let lon = decode::number(lon, &at.index(0))?;
                decode::within(lon, &at.index(0), -180.0, 180.0, "a longitude")?;
                let lat = decode::number(lat, &at.index(1))?;
                decode::within(lat, &at.index(1), -90.0, 90.0, "a latitude")?;
                decode::number(height, &at.index(2))?;
            }
            Some([_, _]) => {
                return refuse(
                    &at,
                    ErrorKind::NotInThisVersion {
                        what: "a point of a line without its height, draped on the ground,"
                            .to_owned(),
                    },
                )
            }
            _ => return decode::wrong(&at, "a point: [lon, lat, height_m]", point),
        }
    }
    Ok(())
}

impl Line {
    /// The points in the Earth-centred frame, metres.
    fn ecef(&self) -> Vec<glam::DVec3> {
        self.line
            .iter()
            .map(|[lon, lat, height_m]| {
                ecef(Place {
                    lon: *lon,
                    lat: *lat,
                    height_m: *height_m,
                })
            })
            .collect()
    }

    /// The distance from the first point to each, along the line: the sum
    /// of the straight segments between the points, in metres. The same
    /// segments the subject travels, so a share of the length is a share of
    /// the way.
    pub fn distances(&self) -> Vec<f64> {
        let points = self.ecef();
        let mut along = Vec::with_capacity(points.len());
        let mut total = 0.0;
        for (i, p) in points.iter().enumerate() {
            if let Some(previous) = i.checked_sub(1).and_then(|j| points.get(j)) {
                total += p.distance(*previous);
            }
            along.push(total);
        }
        along
    }

    /// The line's length, metres.
    pub fn length_m(&self) -> f64 {
        self.distances().last().copied().unwrap_or(0.0)
    }

    /// The place `metres` along the line, held at its ends.
    pub fn place_along(&self, metres: f64) -> Place {
        let points = self.ecef();
        let along = self.distances();
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return NOWHERE;
        };
        if points.len() < 2 {
            return place(*first);
        }
        let i = along
            .iter()
            .rposition(|d| *d <= metres)
            .unwrap_or(0)
            .min(points.len() - 2);
        let (a, b) = (points[i], points[i + 1]);
        let length = along[i + 1] - along[i];
        if metres >= along[along.len() - 1] {
            return place(*last);
        }
        let s = if length > 0.0 {
            ((metres - along[i]) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        place(a + (b - a) * s)
    }

    /// The line from its start to `metres` along it: every point passed,
    /// then the place reached.
    pub fn up_to(&self, metres: f64) -> Vec<Place> {
        let mut passed: Vec<Place> = self
            .line
            .iter()
            .zip(self.distances())
            .take_while(|(_, along)| *along < metres)
            .map(|([lon, lat, height_m], _)| Place {
                lon: *lon,
                lat: *lat,
                height_m: *height_m,
            })
            .collect();
        passed.push(self.place_along(metres));
        passed
    }

    /// The direction of travel `metres` along the line, degrees clockwise
    /// from north at that place; `None` where the line has no direction (no
    /// length).
    ///
    /// Over `over_m` metres it is that of the straight line from half of
    /// them behind to half ahead, held within the line's ends: it turns
    /// with the place, without a jump at the line's points. With none it is
    /// that of the segment the place is on, which jumps at each point.
    pub fn course_at(&self, metres: f64, over_m: Option<f64>) -> Option<f64> {
        let bearing = |from: Place, to: Place| {
            let (east, north, _) = level(self.place_along(metres));
            let way = ecef(to) - ecef(from);
            let (e, n) = (way.dot(east), way.dot(north));
            (e != 0.0 || n != 0.0).then(|| libm::atan2(e, n).to_degrees())
        };
        over_m
            .and_then(|over| {
                let half = over / 2.0;
                bearing(
                    self.place_along((metres - half).max(0.0)),
                    self.place_along(metres + half),
                )
            })
            // A window whose two ends meet (a loop) has no direction: the
            // segment's.
            .or_else(|| {
                let (from, to) = self.segment_at(metres)?;
                bearing(from, to)
            })
    }

    /// The segment the place `metres` along the line is on: the last with a
    /// length that starts at or before it, or the first with one.
    fn segment_at(&self, metres: f64) -> Option<(Place, Place)> {
        let along = self.distances();
        let long: Vec<usize> = (1..along.len())
            .filter(|i| along[*i] > along[*i - 1])
            .collect();
        let i = long
            .iter()
            .rev()
            .find(|i| along[**i - 1] <= metres)
            .or_else(|| long.first())?;
        let point = |i: usize| {
            self.line.get(i).map(|[lon, lat, height_m]| Place {
                lon: *lon,
                lat: *lat,
                height_m: *height_m,
            })
        };
        Some((point(*i - 1)?, point(*i)?))
    }
}

/// A stop: `[where, when]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
pub struct Stop(pub Along, pub When);

/// Where along a line: a share of its length, or metres from its start.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Along {
    /// From 0, the line's start, to 1, its end.
    Share(f64),
    /// `{ along_m: … }`: metres from the start, along the line.
    Metres(AlongMetres),
}

/// `{ along_m: … }`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct AlongMetres {
    /// Metres from the line's start, along it.
    pub along_m: f64,
}

impl<'de> Shaped<'de> for Along {
    const NAME: &'static str = "Along";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::Map | Shape::MapWithKey => node.newtype_variant().map(Along::Metres),
            _ => node.newtype_variant().map(Along::Share),
        }
    }
}

impl<'de> Deserialize<'de> for Along {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

impl Along {
    /// Metres from the start of a line `length` metres long: what a host
    /// that walks the line itself — a module, a mark — reads a stop by.
    pub fn metres(&self, length: f64) -> f64 {
        match self {
            Along::Share(share) => share * length,
            Along::Metres(AlongMetres { along_m }) => *along_m,
        }
    }
}

impl Timed {
    pub(crate) fn check(&self, path: &Path, at_unix: Option<f64>) -> Result<()> {
        self.timed.check(&path.key("timed"), at_unix)
    }
}

/// A progress on the shown clock: within `[0, max]` and never going back,
/// key after key. Every ease keeps a value between its two keys, so the
/// whole curve never goes back.
fn check_along(along: &Expr<f64>, path: &Path, max: f64, bound: &'static str) -> Result<()> {
    along.within(path, 0.0, max, bound)?;
    let Expr::Keys(keys) = along else {
        return Ok(());
    };
    for (i, pair) in keys.keys().windows(2).enumerate() {
        let (previous, value) = (*pair[0].value(), *pair[1].value());
        if value < previous {
            return refuse(
                &path.key("keys").index(i + 1).index(1),
                ErrorKind::GoesBack {
                    what: "the place along a timed line",
                    previous,
                    value,
                },
            );
        }
    }
    Ok(())
}

/// The first authored second from the first picture at which `along`
/// reaches `value`, the first picture when it is there from the start;
/// `None` when it never does. `along` never goes back ([`check_along`]).
pub(crate) fn first_reaching(along: &Expr<f64>, value: f64) -> Option<f64> {
    if along.at(0.0) >= value {
        return Some(0.0);
    }
    let times = along.times();
    let after = times
        .iter()
        .position(|t| *t > 0.0 && along.at(*t) >= value)?;
    let mut low = after
        .checked_sub(1)
        .map_or(0.0, |before| times[before])
        .max(0.0);
    let mut high = times[after];
    // Halved down to a microsecond of picture.
    while high - low > 1e-6 {
        let mid = 0.5 * (low + high);
        if along.at(mid) >= value {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(high)
}

impl TimedArgs {
    fn check(&self, path: &Path, at_unix: Option<f64>) -> Result<()> {
        let length = self.of.length_m();
        let stated = [
            ("stops", !self.stops.is_empty()),
            ("along", self.along.is_some()),
            ("along_m", self.along_m.is_some()),
        ];
        let mut said = stated
            .iter()
            .filter(|(_, stated)| *stated)
            .map(|(key, _)| *key);
        match (said.next(), said.next()) {
            (None, _) => return refuse(path, ErrorKind::Missing { field: "stops" }),
            (Some(first), Some(second)) => {
                return refuse(
                    &path.key(second),
                    ErrorKind::Conflict {
                        other: first.to_owned(),
                    },
                )
            }
            (Some(_), None) => {}
        }
        if let Some((along, key, max, bound)) = self.shown_along_checked(length) {
            return check_along(along, &path.key(key), max, bound);
        }
        let stops = path.key("stops");
        let mut previous: Option<(f64, f64)> = None;
        for (i, Stop(along, when)) in self.stops.iter().enumerate() {
            let at = stops.index(i);
            match along {
                Along::Share(share) => decode::within(
                    *share,
                    &at.index(0),
                    0.0,
                    1.0,
                    "a share of the line's length",
                )?,
                Along::Metres(AlongMetres { along_m }) => decode::within(
                    *along_m,
                    &at.index(0).key("along_m"),
                    0.0,
                    length,
                    "metres along the line, within its length",
                )?,
            }
            let metres = along.metres(length);
            let Some(seconds) = when.seconds_after(at_unix) else {
                return refuse(&at.index(1), ErrorKind::NeedsInstant);
            };
            if let Some((previous_metres, previous_seconds)) = previous {
                if seconds <= previous_seconds {
                    return refuse(
                        &at.index(1),
                        ErrorKind::KeysOutOfOrder {
                            previous: previous_seconds,
                            time: seconds,
                        },
                    );
                }
                if metres < previous_metres {
                    return refuse(
                        &at.index(0),
                        ErrorKind::GoesBack {
                            what: "the place along a timed line",
                            previous: previous_metres,
                            value: metres,
                        },
                    );
                }
            }
            previous = Some((metres, seconds));
        }
        Ok(())
    }

    /// `along` or `along_m`, with the key it was written under and its
    /// bounds.
    fn shown_along_checked(
        &self,
        length: f64,
    ) -> Option<(&Expr<f64>, &'static str, f64, &'static str)> {
        match (&self.along, &self.along_m) {
            (Some(along), _) => Some((along, "along", 1.0, "a share of the line's length")),
            (_, Some(along)) => Some((
                along,
                "along_m",
                length,
                "metres along the line, within its length",
            )),
            _ => None,
        }
    }

    /// The progress written on the shown clock, and the metres one of its
    /// units is: `along` in shares of the line, `along_m` in metres.
    /// `None` for a line timed by `stops`, on the scene's clock.
    pub fn shown_along(&self) -> Option<(&Expr<f64>, f64)> {
        match (&self.along, &self.along_m) {
            (Some(along), _) => Some((along, self.of.length_m())),
            (_, Some(along)) => Some((along, 1.0)),
            _ => None,
        }
    }

    /// The metres along the line at an instant: on the shown clock for a
    /// line timed by `along` or `along_m`, on the scene's for `stops`.
    pub fn metres_at(&self, clocks: &Clocks) -> f64 {
        let length = self.of.length_m();
        if let Some((along, unit)) = self.shown_along() {
            return (along.at(clocks.shown_s) * unit).clamp(0.0, length);
        }
        let (scene_s, at_unix) = (clocks.scene_s, clocks.at_unix);
        let stops: Vec<(f64, f64)> = self
            .stops
            .iter()
            .map(|Stop(along, when)| {
                (
                    when.seconds_after(at_unix).unwrap_or(0.0),
                    along.metres(length),
                )
            })
            .collect();
        match stops.as_slice() {
            [] => 0.0,
            [(t0, m0), ..] if scene_s <= *t0 => *m0,
            [.., (t1, m1)] if scene_s >= *t1 => *m1,
            _ => {
                let i = stops.iter().rposition(|(t, _)| *t <= scene_s).unwrap_or(0);
                let ((t0, m0), (t1, m1)) = (stops[i], stops[i + 1]);
                m0 + (m1 - m0) * (scene_s - t0) / (t1 - t0)
            }
        }
    }

    /// The place at an instant ([`Self::metres_at`]).
    pub fn place_at(&self, clocks: &Clocks) -> Place {
        self.of.place_along(self.metres_at(clocks))
    }
}

impl Track {
    pub(crate) fn check(&self, path: &Path, at_unix: Option<f64>) -> Result<()> {
        match self {
            Track::Expr(_) => Ok(()),
            Track::Timed(timed) => timed.check(path, at_unix),
            // Resolved before it is checked.
            Track::Ref(_) => Ok(()),
        }
    }

    /// The place at an instant: keys on the shown clock, a timed line on
    /// the scene's.
    pub fn place_at(&self, clocks: &Clocks) -> Place {
        match self {
            Track::Expr(e) => e.at(clocks.shown_s),
            Track::Timed(Timed { timed }) => timed.place_at(clocks),
            Track::Ref(_) => NOWHERE,
        }
    }
}

/// The two clocks at one instant, and the date the scene's counts from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clocks {
    /// Seconds of picture since the first one, as the document writes
    /// them: the authored clock, which an ending that comes to rest slows
    /// (`time.settle_s`).
    pub shown_s: f64,
    /// Scene seconds after `time.at`.
    pub scene_s: f64,
    /// `time.at` as Unix seconds; `None` when it is `now`.
    pub at_unix: Option<f64>,
}

// ── Headings ────────────────────────────────────────────────────────────

/// A heading: an angle expression, a turn, or the course of a timed line.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Heading {
    /// An angle, or `{ keys: … }` of angles, each read the short way.
    Expr(Expr<Degrees>),
    /// `{ turn: … }`: a turn, which may go round more than once.
    Turn(Turn),
    /// `{ course: … }`: the direction a timed line is travelled along.
    Course(Course),
}

impl From<f64> for Heading {
    fn from(degrees: f64) -> Self {
        Heading::Expr(Expr::constant(Degrees(degrees)))
    }
}

pub(crate) fn check_heading(value: &Value, path: &Path) -> Result<()> {
    check_operator(value, path, &["turn", "course"])
}

impl<'de> Shaped<'de> for Heading {
    const NAME: &'static str = "Heading";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::MapWithKey => node.newtype_variant().map(Heading::Turn),
            Shape::MapWithOther => node.newtype_variant().map(Heading::Course),
            _ => node.newtype_variant().map(Heading::Expr),
        }
    }
}

impl<'de> Deserialize<'de> for Heading {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// The `course` operator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Course {
    pub course: CourseArgs,
}

/// `course`'s arguments: the direction in which a timed line is travelled,
/// at the instant of the scene. Through a dwell it is that of the place
/// stood at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct CourseArgs {
    /// The timed line: written in place, or a `ref`.
    pub of: Track,
    /// Metres of the line the direction is read over, half behind the
    /// place and half ahead, more than zero: the longer, the gentler the
    /// heading turns. Left out, the direction is that of the segment the
    /// place is on, and changes at once at each point of the line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub over_m: Option<f64>,
}

impl CourseArgs {
    fn check(&self, path: &Path, at_unix: Option<f64>) -> Result<()> {
        let of = path.key("of");
        let Track::Timed(timed) = &self.of else {
            return refuse(
                &of,
                ErrorKind::NotInThisVersion {
                    what: "the course of a place that is no timed line".to_owned(),
                },
            );
        };
        timed.check(&of, at_unix)?;
        decode::within(
            timed.timed.of.length_m(),
            &of,
            f64::MIN_POSITIVE,
            f64::MAX,
            "the length of a line that has a course",
        )?;
        match self.over_m {
            Some(over_m) => decode::within(
                over_m,
                &path.key("over_m"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "a length, more than zero",
            ),
            None => Ok(()),
        }
    }

    fn at(&self, clocks: &Clocks) -> f64 {
        let Track::Timed(Timed { timed }) = &self.of else {
            return 0.0;
        };
        let metres = timed.metres_at(clocks);
        timed
            .of
            .line()
            .and_then(|line| line.course_at(metres, self.over_m))
            .unwrap_or(0.0)
    }
}

/// The `turn` operator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub turn: TurnArgs,
}

/// `turn`'s arguments: where it starts from, when, and how much it turns —
/// a rate, or a number of turns over a time. A turn is a plain number of
/// degrees, never read the short way: one turn and a half is 540°.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct TurnArgs {
    /// The heading the turn starts from. An angle, or an expression the
    /// heading follows until the turn starts and turns from where it then
    /// is: one movement, never a swing back to a stated bearing. Left out,
    /// in a span of `then`, the heading the span before ends with, read
    /// once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_deg: Option<Expr<Degrees>>,
    /// Shown seconds at which the turn starts; the start of its span when
    /// left out, 0 for a camera of one span.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_s: Option<f64>,
    /// Degrees a second, clockwise positive, for as long as the camera
    /// lasts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_deg_s: Option<f64>,
    /// Whole turns or parts of one, clockwise positive, made at a constant
    /// rate over `over_s`; the heading then holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns: Option<f64>,
    /// The seconds `turns` take, more than zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub over_s: Option<f64>,
}

/// One full turn, in degrees: the unit of `turns`, not a tuning.
const FULL_TURN_DEG: f64 = 360.0;

impl TurnArgs {
    fn check(&self, path: &Path) -> Result<()> {
        if let Some(from) = &self.from_deg {
            from.within(
                &path.key("from_deg"),
                -360.0,
                360.0,
                "a heading, a full turn either way",
            )?;
        }
        let conflict = |key: &str| {
            refuse(
                &path.key(key),
                ErrorKind::Conflict {
                    other: "rate_deg_s".to_owned(),
                },
            )
        };
        match (self.rate_deg_s, self.turns, self.over_s) {
            (Some(_), Some(_), _) => conflict("turns"),
            (Some(_), None, Some(_)) => conflict("over_s"),
            (Some(_), None, None) => Ok(()),
            (None, Some(_), Some(over)) => decode::within(
                over,
                &path.key("over_s"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "a duration, more than zero",
            ),
            (None, Some(_), None) => refuse(path, ErrorKind::Missing { field: "over_s" }),
            (None, None, Some(_)) => refuse(path, ErrorKind::Missing { field: "turns" }),
            (None, None, None) => refuse(
                path,
                ErrorKind::Missing {
                    field: "rate_deg_s` or `turns",
                },
            ),
        }
    }

    fn start(&self) -> f64 {
        self.start_s.unwrap_or(0.0)
    }

    /// The heading at `t` shown seconds, unwrapped: a turn of 540° reads
    /// 540° more at its end than at its start.
    fn at(&self, t: f64) -> f64 {
        let start = self.start();
        let from = self
            .from_deg
            .as_ref()
            .map_or(0.0, |from| from.at(t.min(start)).0);
        if t < start {
            return from;
        }
        let turned = match (self.rate_deg_s, self.turns, self.over_s) {
            (Some(rate), _, _) => rate * (t - start),
            (None, Some(turns), Some(over)) => {
                FULL_TURN_DEG * turns * ((t - start) / over).min(1.0)
            }
            _ => 0.0,
        };
        from + turned
    }
}

impl Heading {
    /// `first`: whether no span comes before the one it is in.
    fn check(&self, path: &Path, at_unix: Option<f64>, first: bool) -> Result<()> {
        match self {
            Heading::Expr(e) => e.within(path, -360.0, 360.0, "a heading, a full turn either way"),
            Heading::Turn(Turn { turn }) => {
                let path = path.key("turn");
                if first && turn.from_deg.is_none() {
                    // No span before it to have left a heading.
                    return refuse(&path, ErrorKind::Missing { field: "from_deg" });
                }
                turn.check(&path)
            }
            Heading::Course(Course { course }) => course.check(&path.key("course"), at_unix),
        }
    }

    /// Degrees clockwise from north at an instant: keys and a turn on the
    /// shown clock, a course on the scene's. Keys are read the short way; a
    /// turn is not wrapped.
    pub fn at(&self, clocks: &Clocks) -> f64 {
        match self {
            Heading::Expr(e) => e.at(clocks.shown_s).0,
            Heading::Turn(Turn { turn }) => turn.at(clocks.shown_s),
            Heading::Course(Course { course }) => course.at(clocks),
        }
    }

    fn resolved(&self, definitions: &Definitions, path: &Path) -> Result<Self> {
        let Heading::Course(Course { course }) = self else {
            return Ok(self.clone());
        };
        Ok(Heading::Course(Course {
            course: CourseArgs {
                of: definitions.track(&course.of, &path.key("course").key("of"))?,
                over_m: course.over_m,
            },
        }))
    }

    /// The turn with its start and its origin filled: the start of its span
    /// at `start_s`, and the heading `left` there by the span before.
    pub(crate) fn begun(&mut self, start_s: f64, left: impl FnOnce() -> f64) {
        if let Heading::Turn(Turn { turn }) = self {
            turn.start_s.get_or_insert(start_s);
            if turn.from_deg.is_none() {
                turn.from_deg = Some(Expr::constant(Degrees(left())));
            }
        }
    }
}

// ── Pose ────────────────────────────────────────────────────────────────

/// An eye and where it looks, each an expression of the shown clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Pose {
    /// Where the eye is.
    pub eye: Track,
    /// Degrees clockwise from true north, a full turn either way, or a
    /// `turn`.
    pub heading_deg: Heading,
    /// Degrees of the line of sight below the horizon: 0 level, 90 straight
    /// down, negative up.
    pub pitch_deg: Expr<f64>,
}

pub(crate) const POSE_LATER: &[(&str, &str)] = &[
    ("roll_deg", "a pose's roll, `roll_deg`,"),
    ("looks_at", "a pose that looks at a place, `looks_at`,"),
];

fn check_pitch(pitch: &Expr<f64>, path: &Path) -> Result<()> {
    pitch.within(path, -90.0, 90.0, "a pitch, from the zenith to the nadir")
}

impl Pose {
    /// A pose held still: the form of every version-0 document.
    pub fn fixed(eye: Place, heading_deg: f64, pitch_deg: f64) -> Self {
        Pose {
            eye: eye.into(),
            heading_deg: heading_deg.into(),
            pitch_deg: Expr::constant(pitch_deg),
        }
    }

    fn check(&self, path: &Path, at_unix: Option<f64>, first: bool) -> Result<()> {
        self.eye.check(&path.key("eye"), at_unix)?;
        self.heading_deg
            .check(&path.key("heading_deg"), at_unix, first)?;
        check_pitch(&self.pitch_deg, &path.key("pitch_deg"))
    }

    fn resolved(&self, definitions: &Definitions, path: &Path) -> Result<Self> {
        Ok(Pose {
            eye: definitions.track(&self.eye, &path.key("eye"))?,
            heading_deg: self
                .heading_deg
                .resolved(definitions, &path.key("heading_deg"))?,
            pitch_deg: self.pitch_deg.clone(),
        })
    }
}

// ── Follow ──────────────────────────────────────────────────────────────

/// The eye behind a subject, at a distance, looking down at a pitch; the
/// gaze on the subject, or on a place of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Follow {
    /// What the camera follows.
    pub subject: Track,
    /// The direction the eye looks along, degrees clockwise from north: the
    /// eye stands back from the subject against it.
    pub heading_deg: Heading,
    /// How far above the subject the eye stands, as the angle below the
    /// horizon at which it sees the subject.
    pub pitch_deg: Expr<f64>,
    /// Metres from the eye to the subject, more than zero.
    pub distance_m: Expr<f64>,
    /// Where the eye looks; the subject when left out. The eye stays where
    /// the subject, heading, pitch and distance put it: only the line of
    /// sight changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look_at: Option<Gaze>,
    /// The authored seconds over which the subject's places are averaged
    /// before the camera follows them, under a raised cosine centred on
    /// each instant: a camera calmer than the subject it follows. More
    /// than zero; the subject's own places when left out. Only the
    /// camera's subject is smoothed: a trail of the same line is drawn as
    /// it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smooth_s: Option<f64>,
}

impl Follow {
    fn resolved(&self, definitions: &Definitions, path: &Path) -> Result<Self> {
        let look_at = match &self.look_at {
            Some(gaze) => Some(gaze.resolved(definitions, &path.key("look_at"))?),
            None => None,
        };
        Ok(Follow {
            subject: definitions.track(&self.subject, &path.key("subject"))?,
            heading_deg: self
                .heading_deg
                .resolved(definitions, &path.key("heading_deg"))?,
            pitch_deg: self.pitch_deg.clone(),
            distance_m: self.distance_m.clone(),
            look_at,
            smooth_s: self.smooth_s,
        })
    }

    fn check(&self, path: &Path, at_unix: Option<f64>, first: bool) -> Result<()> {
        self.subject.check(&path.key("subject"), at_unix)?;
        self.heading_deg
            .check(&path.key("heading_deg"), at_unix, first)?;
        check_pitch(&self.pitch_deg, &path.key("pitch_deg"))?;
        self.distance_m.within(
            &path.key("distance_m"),
            f64::MIN_POSITIVE,
            f64::MAX,
            "a distance, more than zero",
        )?;
        if let Some(gaze) = &self.look_at {
            gaze.check(&path.key("look_at"), at_unix)?;
        }
        if let Some(smooth_s) = self.smooth_s {
            decode::within(
                smooth_s,
                &path.key("smooth_s"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "seconds of picture, more than zero",
            )?;
        }
        Ok(())
    }
}

/// A gaze: a place to look at, or an offset from one.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Gaze {
    /// `{ offset: … }`.
    Offset(Offset),
    /// A place over time.
    At(Track),
}

pub(crate) fn check_gaze(value: &Value, path: &Path) -> Result<()> {
    check_operator(value, path, &["offset"])
}

impl<'de> Shaped<'de> for Gaze {
    const NAME: &'static str = "Gaze";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::MapWithKey => node.newtype_variant().map(Gaze::Offset),
            _ => node.newtype_variant().map(Gaze::At),
        }
    }
}

impl<'de> Deserialize<'de> for Gaze {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// The `offset` operator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Offset {
    pub offset: OffsetArgs,
}

/// `offset`'s arguments: a point, and metres from it in one of two frames.
/// `east_m` and `north_m` are along the local level at the point (east and
/// true north); `ahead_m` and `right_m` are along the level too, turned to
/// the camera's heading (`ahead_m` where the eye looks, `right_m` to its
/// right). The two pairs are never mixed. `up_m` is along the vertical of
/// the ellipsoid at the point, in both. Each number left out is 0; each is
/// an expression of the shown clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct OffsetArgs {
    /// The point the offset starts from: `subject`, the subject of the
    /// `follow` it is in, or a place.
    pub of: OffsetOf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_m: Option<Expr<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub east_m: Option<Expr<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub north_m: Option<Expr<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead_m: Option<Expr<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_m: Option<Expr<f64>>,
}

/// The word `subject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum Subject {
    Subject,
}

/// Where an offset starts.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum OffsetOf {
    /// The subject of the `follow` the offset is in.
    Subject(Subject),
    /// A place over time.
    At(Track),
}

impl<'de> Shaped<'de> for OffsetOf {
    const NAME: &'static str = "OffsetOf";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::String => node.newtype_variant().map(OffsetOf::Subject),
            _ => node.newtype_variant().map(OffsetOf::At),
        }
    }
}

impl<'de> Deserialize<'de> for OffsetOf {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

impl Gaze {
    fn resolved(&self, definitions: &Definitions, path: &Path) -> Result<Self> {
        match self {
            Gaze::At(track) => definitions.track(track, path).map(Gaze::At),
            Gaze::Offset(Offset { offset }) => {
                let mut offset = offset.clone();
                if let OffsetOf::At(track) = &offset.of {
                    let at = path.key("offset").key("of");
                    offset.of = OffsetOf::At(definitions.track(track, &at)?);
                }
                Ok(Gaze::Offset(Offset { offset }))
            }
        }
    }

    fn check(&self, path: &Path, at_unix: Option<f64>) -> Result<()> {
        match self {
            Gaze::At(track) => track.check(path, at_unix),
            Gaze::Offset(Offset { offset }) => {
                let path = path.key("offset");
                if let OffsetOf::At(track) = &offset.of {
                    track.check(&path.key("of"), at_unix)?;
                }
                let written = |pair: [(&'static str, &Option<Expr<f64>>); 2]| {
                    pair.into_iter().find(|(_, e)| e.is_some()).map(|(k, _)| k)
                };
                let level = written([("east_m", &offset.east_m), ("north_m", &offset.north_m)]);
                let turned = written([("ahead_m", &offset.ahead_m), ("right_m", &offset.right_m)]);
                if let (Some(level), Some(turned)) = (level, turned) {
                    return refuse(
                        &path.key(turned),
                        ErrorKind::Conflict {
                            other: level.to_owned(),
                        },
                    );
                }
                Ok(())
            }
        }
    }
}

// ── Camera ──────────────────────────────────────────────────────────────

/// The eye's clearance over the ground.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Clear {
    /// Metres the eye is held above the ground under it, at least 0. An eye
    /// already higher is left where it is: the clearance only raises.
    pub clearance_m: f64,
    /// The level of the terrain source its ground is read at, along the
    /// eye's path and before anything is played ([`crate::clearance`]): the
    /// relief a renderer has loaded, finer or coarser, never moves the eye.
    /// Where the source stops short of it, the deepest it has.
    pub level: u32,
    /// The time constant the raise is smoothed with, shown seconds, more
    /// than 0: the eye rises before a ridge and comes down after it, never
    /// under its clearance. Left out, it follows the ground as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smooth_s: Option<f64>,
}

impl Clear {
    /// `length_s`: the film's, which the path to clear needs.
    fn check(&self, path: &Path, length_s: Option<f64>) -> Result<()> {
        if length_s.is_none() {
            return refuse(
                path,
                ErrorKind::NotInThisVersion {
                    what: "a clearance over a path with no end (`then`, its last `until` stated, has one)"
                        .to_owned(),
                },
            );
        }
        decode::within(
            self.clearance_m,
            &path.key("clearance_m"),
            0.0,
            f64::MAX,
            "a clearance over the ground",
        )?;
        decode::within(
            f64::from(self.level),
            &path.key("level"),
            0.0,
            f64::from(crate::source::DEEPEST_LEVEL),
            "a tile level",
        )?;
        match self.smooth_s {
            Some(smooth_s) => decode::within(
                smooth_s,
                &path.key("smooth_s"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "a time constant, more than 0",
            ),
            None => Ok(()),
        }
    }
}

pub(crate) const CLEAR_LATER: &[(&str, &str)] =
    &[("lead_s", "a clearance that looks ahead, `lead_s`,")];

/// One span of `then`: a pose or a follow, and when it ends.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct CameraSpan {
    /// The eye where the pose puts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pose: Option<Pose>,
    /// The eye behind a subject.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
    /// When the span ends and the next one starts: a chapter of `time`, or
    /// a shown second. Every span but the last states one; the last one's,
    /// when stated, is the film's length. A span may end where the one
    /// before it ends: it lasts no time and is never on the picture, and
    /// the next one takes over from the one before it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Moment>,
    /// Shown seconds this span takes over from the one before, from the
    /// instant it starts: the camera's `blend_s` when left out, 0 a cut.
    /// Never longer than the span; not for the first one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blend_s: Option<f64>,
}

pub(crate) const SPAN_LATER: &[(&str, &str)] = &[
    ("look_at", "a span that looks at a place, `look_at`,"),
    ("keys", "a span keyed over time, `keys`,"),
    ("hand", "a span left to a hand, `hand`,"),
    ("planned", "what a span left to a hand plays, `planned`,"),
    ("time", "what the scene's clock does in a span, `time`,"),
    ("in_film", "what a render does with a span, `in_film`,"),
    ("clear", "a clearance of one span, `clear`,"),
    ("field_deg", "a field of view of one span, `field_deg`,"),
];

/// `camera`: a planned span — a pose or a follow — or several in sequence,
/// the field of view, the blend between spans and the clearance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Camera {
    /// The eye where the pose puts it, for the whole scene.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pose: Option<Pose>,
    /// The eye behind a subject, for the whole scene.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
    /// Spans one after another, the first from the first picture, each to
    /// its `until`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub then: Option<Vec<CameraSpan>>,
    /// Shown seconds each span of `then` takes over from the one before,
    /// from the instant it starts; a cut when left out. The span before
    /// goes on moving as it was: the view leaves it at its own speed and
    /// joins the next at the next one's. Never longer than a span it leads
    /// into. A span's own `blend_s` is its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blend_s: Option<f64>,
    /// The eye's clearance over the ground, for every span.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear: Option<Clear>,
    /// The picture's vertical field of view, degrees, more than 0 and less
    /// than 180, on the shown clock; the host's own when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_deg: Option<Expr<f64>>,
    /// The eye an author's module gives: the name in `define` of a module
    /// that implements `pose-signal` ([`crate::signal`]). In place of
    /// `pose`, `follow` and `then`.
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
    /// The module's arguments, by the name of the parameter it declares.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub with: BTreeMap<String, Argument>,
    /// What the module reads of `define`, by the name it knows each by:
    /// a line, a timed line or a place, as written.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Ref>,
    /// The module's film ends here: a chapter of `time`, or a shown second.
    /// Its pictures are known before any code runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Moment>,
}

pub(crate) const CAMERA_LATER: &[(&str, &str)] = &[
    ("look_at", "a camera that looks at a place, `look_at`,"),
    ("keys", "a camera keyed over time, `keys`,"),
    ("hand", "a camera left to a hand, `hand`,"),
];

/// The span a camera states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Span<'c> {
    Pose(&'c Pose),
    Follow(&'c Follow),
}

/// A span and its place on the shown clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed<'c> {
    pub span: Span<'c>,
    /// The shown second it starts at.
    pub start_s: f64,
    /// The one it ends at, when it is stated.
    pub end_s: Option<f64>,
}

impl Placed<'_> {
    /// Whether it is ever on the picture: a span that ends where it starts
    /// never is.
    pub fn lasts(&self) -> bool {
        self.end_s.is_none_or(|end_s| end_s > self.start_s)
    }
}

const FIELD_BOUND: &str = "a field of view, more than 0 and less than 180 degrees";

fn span_of<'c>(pose: &'c Option<Pose>, follow: &'c Option<Follow>) -> Option<Span<'c>> {
    match (pose, follow) {
        (Some(pose), _) => Some(Span::Pose(pose)),
        (None, Some(follow)) => Some(Span::Follow(follow)),
        (None, None) => None,
    }
}

/// Exactly one of `pose` and `follow`, checked.
fn check_span(
    pose: &Option<Pose>,
    follow: &Option<Follow>,
    path: &Path,
    at_unix: Option<f64>,
    first: bool,
) -> Result<()> {
    match (pose, follow) {
        (Some(_), Some(_)) => refuse(
            &path.key("follow"),
            ErrorKind::Conflict {
                other: "pose".to_owned(),
            },
        ),
        (None, None) => refuse(
            path,
            ErrorKind::Missing {
                field: "pose` or `follow",
            },
        ),
        (Some(pose), None) => pose.check(&path.key("pose"), at_unix, first),
        (None, Some(follow)) => follow.check(&path.key("follow"), at_unix, first),
    }
}

fn resolved_span(
    pose: &Option<Pose>,
    follow: &Option<Follow>,
    definitions: &Definitions,
    path: &Path,
) -> Result<(Option<Pose>, Option<Follow>)> {
    let pose = match pose {
        Some(pose) => Some(pose.resolved(definitions, &path.key("pose"))?),
        None => None,
    };
    let follow = match follow {
        Some(follow) => Some(follow.resolved(definitions, &path.key("follow"))?),
        None => None,
    };
    Ok((pose, follow))
}

impl CameraSpan {
    pub(crate) fn heading_mut(&mut self) -> Option<&mut Heading> {
        match (&mut self.pose, &mut self.follow) {
            (Some(pose), _) => Some(&mut pose.heading_deg),
            (None, Some(follow)) => Some(&mut follow.heading_deg),
            (None, None) => None,
        }
    }
}

impl Camera {
    /// A camera held at one pose: the form of every version-0 document.
    pub fn fixed(pose: Pose) -> Self {
        Camera {
            pose: Some(pose),
            ..Camera::default()
        }
    }

    /// The camera's spans in order, each with its shown seconds: the one of
    /// a `pose` or a `follow`, or those of `then`. Read off a compiled
    /// scene, whose chapters are seconds.
    pub fn spans(&self) -> Vec<Placed<'_>> {
        let Some(then) = &self.then else {
            return span_of(&self.pose, &self.follow)
                .map(|span| Placed {
                    span,
                    start_s: 0.0,
                    end_s: None,
                })
                .into_iter()
                .collect();
        };
        let mut start_s = 0.0;
        then.iter()
            .filter_map(|written| {
                let end_s = match written.until {
                    Some(Moment::Shown(seconds)) => Some(seconds),
                    _ => None,
                };
                let placed = Placed {
                    span: span_of(&written.pose, &written.follow)?,
                    start_s,
                    end_s,
                };
                start_s = end_s.unwrap_or(f64::INFINITY);
                Some(placed)
            })
            .collect()
    }

    /// The shown seconds span `i` of [`Camera::spans`] takes over from the
    /// one before: its own `blend_s`, or the camera's; `None` for the first
    /// span, and for a cut.
    pub fn blend_into(&self, i: usize) -> Option<f64> {
        if i == 0 {
            return None;
        }
        let own = self.then.as_ref().and_then(|then| then.get(i)?.blend_s);
        own.or(self.blend_s).filter(|blend_s| *blend_s > 0.0)
    }

    /// The span before span `i` that is on the picture: a span that lasts
    /// no time never is.
    pub fn shown_before(&self, i: usize) -> Option<usize> {
        let spans = self.spans();
        (0..i.min(spans.len())).rev().find(|&j| spans[j].lasts())
    }

    /// The shown second the last span ends at, when it is stated: the
    /// film's length. A module's film ends at its `until`.
    pub fn length_s(&self) -> Option<f64> {
        if self.use_.is_some() {
            return match self.until {
                Some(Moment::Shown(until)) => Some(until),
                _ => None,
            };
        }
        self.spans().last().and_then(|last| last.end_s)
    }

    /// The camera with every reference replaced by what it names, and every
    /// chapter by its shown second.
    pub(crate) fn resolved(
        &self,
        definitions: &Definitions,
        chapters: &Chapters,
        path: &Path,
    ) -> Result<Self> {
        let (pose, follow) = resolved_span(&self.pose, &self.follow, definitions, path)?;
        let then = match &self.then {
            None => None,
            Some(spans) => {
                let mut read = Vec::with_capacity(spans.len());
                for (i, span) in spans.iter().enumerate() {
                    let at = path.key("then").index(i);
                    let (pose, follow) = resolved_span(&span.pose, &span.follow, definitions, &at)?;
                    let until = match &span.until {
                        Some(until) => {
                            Some(Moment::Shown(until.shown_s(chapters, &at.key("until"))?))
                        }
                        None => None,
                    };
                    read.push(CameraSpan {
                        pose,
                        follow,
                        until,
                        blend_s: span.blend_s,
                    });
                }
                Some(read)
            }
        };
        let until = match &self.until {
            Some(until) => Some(Moment::Shown(until.shown_s(chapters, &path.key("until"))?)),
            None => None,
        };
        Ok(Camera {
            pose,
            follow,
            then,
            until,
            ..self.clone()
        })
    }

    /// The checks of a camera resolved by [`Camera::resolved`], each refusal
    /// at the node as written.
    pub(crate) fn check(&self, path: &Path, at_unix: Option<f64>) -> Result<()> {
        if self.use_.is_some() {
            return self.check_module_camera(path);
        }
        for (key, stated) in [
            ("with", !self.with.is_empty()),
            ("inputs", !self.inputs.is_empty()),
            ("until", self.until.is_some()),
        ] {
            if stated {
                return refuse(&path.key(key), ErrorKind::Missing { field: "use" });
            }
        }
        match &self.then {
            Some(spans) => {
                if self.pose.is_some() || self.follow.is_some() {
                    let other = if self.pose.is_some() {
                        "pose"
                    } else {
                        "follow"
                    };
                    return refuse(
                        &path.key("then"),
                        ErrorKind::Conflict {
                            other: other.to_owned(),
                        },
                    );
                }
                check_spans(spans, &path.key("then"), at_unix)?;
            }
            None => check_span(&self.pose, &self.follow, path, at_unix, true)?,
        }
        self.check_blend(path)?;
        if let Some(clear) = &self.clear {
            clear.check(&path.key("clear"), self.length_s())?;
        }
        if let Some(field) = &self.field_deg {
            // Open at both ends: no picture at 0°, none at 180°.
            for (x, at) in field_numbers(field, &path.key("field_deg"))? {
                if x <= 0.0 || x >= 180.0 {
                    return refuse(
                        &at,
                        ErrorKind::OutOfRange {
                            value: x,
                            min: 0.0,
                            max: 180.0,
                            bound: FIELD_BOUND,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    /// A camera that is a module states its `until`, more than zero, and
    /// nothing a module's pose would have to be reconciled with.
    fn check_module_camera(&self, path: &Path) -> Result<()> {
        for (key, stated) in [
            ("pose", self.pose.is_some()),
            ("follow", self.follow.is_some()),
            ("then", self.then.is_some()),
            ("blend_s", self.blend_s.is_some()),
            ("clear", self.clear.is_some()),
            ("field_deg", self.field_deg.is_some()),
        ] {
            if stated {
                return refuse(
                    &path.key(key),
                    ErrorKind::Conflict {
                        other: "use".to_owned(),
                    },
                );
            }
        }
        match self.until {
            Some(Moment::Shown(until)) => decode::within(
                until,
                &path.key("until"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "a film's length, shown seconds, more than zero",
            ),
            // Resolved to seconds before it is checked.
            Some(Moment::Chapter(_)) => Ok(()),
            None => refuse(path, ErrorKind::Missing { field: "until" }),
        }
    }

    /// A blend joins two spans, and is over before the one it leads into.
    /// A span that lasts no time is never led into.
    fn check_blend(&self, path: &Path) -> Result<()> {
        let then = self.then.as_deref().unwrap_or_default();
        let own = |i: usize| path.key("then").index(i).key("blend_s");
        if self.blend_s.is_some() && self.then.is_none() {
            return refuse(&path.key("blend_s"), ErrorKind::Missing { field: "then" });
        }
        if then.first().is_some_and(|first| first.blend_s.is_some()) {
            return refuse(&own(0), ErrorKind::NothingToBlendFrom);
        }
        for (i, placed) in self.spans().iter().enumerate().skip(1) {
            let Some(length) = placed.end_s.map(|end_s| end_s - placed.start_s) else {
                continue;
            };
            if length <= 0.0 {
                continue;
            }
            let (blend_s, at) = match then.get(i).and_then(|span| span.blend_s) {
                Some(blend_s) => (blend_s, own(i)),
                None => match self.blend_s {
                    Some(blend_s) => (blend_s, path.key("blend_s")),
                    None => continue,
                },
            };
            decode::within(
                blend_s,
                &at,
                0.0,
                length,
                "a blend, no longer than a span it leads into",
            )?;
        }
        Ok(())
    }
}

/// The spans of `then`: at least one, each a pose or a follow, each but the
/// last with an end, the ends strictly increasing.
fn check_spans(spans: &[CameraSpan], path: &Path, at_unix: Option<f64>) -> Result<()> {
    if spans.is_empty() {
        return refuse(
            path,
            ErrorKind::WrongType {
                expected: "at least one span",
                found: Found::List,
            },
        );
    }
    let mut previous = 0.0;
    for (i, span) in spans.iter().enumerate() {
        let at = path.index(i);
        check_span(&span.pose, &span.follow, &at, at_unix, i == 0)?;
        match span.until {
            // A span may last no time; never less.
            Some(Moment::Shown(until)) if until >= previous => previous = until,
            Some(Moment::Shown(until)) => {
                return refuse(
                    &at.key("until"),
                    ErrorKind::KeysOutOfOrder {
                        previous,
                        time: until,
                    },
                )
            }
            // Resolved to seconds before it is checked.
            Some(Moment::Chapter(_)) => {}
            None if i + 1 < spans.len() => {
                return refuse(&at, ErrorKind::Missing { field: "until" })
            }
            None => {}
        }
    }
    Ok(())
}

/// Each number of a field of view, with its node. A field is open at both
/// ends, which [`Expr::within`] cannot say, so its numbers are gathered
/// here and bounded by the caller — and the operators are held to the same
/// rule as everywhere a value is bounded: a lerp by its ends, a sum or a
/// product by the range it can take.
fn field_numbers(field: &Expr<f64>, path: &Path) -> Result<Vec<(f64, Path)>> {
    match field {
        Expr::Keys(keys) => Ok(keys
            .keys()
            .iter()
            .enumerate()
            .map(|(i, k)| (*k.value(), path.key("keys").index(i).index(1)))
            .collect()),
        Expr::Constant(x) => Ok(vec![(*x, path.clone())]),
        Expr::Lerp(lerp) => {
            let at = path.key("lerp");
            lerp.by().within(&at.key("by"), 0.0, 1.0, expr::SHARE)?;
            let mut numbers = field_numbers(lerp.from(), &at.key("from"))?;
            numbers.extend(field_numbers(lerp.to(), &at.key("to"))?);
            Ok(numbers)
        }
        // A sum or a product: the least and greatest it can take
        // ([`Expr::range`]), each held to the open bound.
        operator => {
            let at = path.key(if matches!(operator, Expr::Add(_)) {
                "add"
            } else {
                "mul"
            });
            Ok(operator
                .range()
                .into_iter()
                .flat_map(|(least, most)| [(least, at.clone()), (most, at.clone())])
                .collect())
        }
    }
}

// ── The Earth's frames ──────────────────────────────────────────────────

fn geodetic(place: Place) -> tuile_core::geo::Geodetic {
    tuile_core::geo::Geodetic {
        lon: place.lon.to_radians(),
        lat: place.lat.to_radians(),
        height: place.height_m,
    }
}

/// A place in the Earth-centred frame, metres (WGS 84).
pub fn ecef(place: Place) -> glam::DVec3 {
    tuile_core::geo::geodetic_to_ecef(geodetic(place))
}

/// The place of a point of the Earth-centred frame.
pub fn place(point: glam::DVec3) -> Place {
    let g = tuile_core::geo::ecef_to_geodetic(point);
    Place {
        lon: g.lon.to_degrees(),
        lat: g.lat.to_degrees(),
        height_m: g.height,
    }
}

/// East, north and up at a place, as unit vectors of the Earth-centred
/// frame.
pub fn level(place: Place) -> (glam::DVec3, glam::DVec3, glam::DVec3) {
    let frame = tuile_core::geo::enu_frame(geodetic(place));
    (frame.x_axis, frame.y_axis, frame.z_axis)
}
