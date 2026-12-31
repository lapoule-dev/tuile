// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The document's root, and `time`: its date and its pace.

use std::borrow::Cow;
use std::collections::BTreeMap;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::de::{Error as _, VariantAccess};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::atmosphere::Atmosphere;
use crate::camera::Camera;
use crate::decode::{self, refuse, Result, Shape, Shaped};
use crate::define::{Define, Definitions};
use crate::error::{ErrorKind, SceneError};
use crate::expr::{self, Expr, Key, Keys};
use crate::look::Look;
use crate::path::Path;
use crate::sky::Sky;
use crate::source::{Ground, Layer};
use crate::write::{self, Digest};

/// The version of the scene language this model reads: `scene: 0`.
/// Version 0 is not frozen; a host refuses what it does not know.
pub const LANGUAGE_VERSION: u32 = 0;

/// The scene's date at the first picture.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "types", derive(specta::Type), specta(type = String))]
pub enum At {
    /// A live scene: scene time is real time.
    Now,
    /// An RFC 3339 instant, kept as written (its zone included) and as
    /// Unix seconds.
    Instant { text: String, unix_seconds: f64 },
}

impl At {
    /// `now` or an RFC 3339 instant, read by the engine's own reader
    /// (`tuile_atmosphere::clock::parse_rfc3339`).
    pub fn parse(text: &str) -> std::result::Result<Self, ErrorKind> {
        if text == "now" {
            return Ok(At::Now);
        }
        tuile_atmosphere::clock::parse_rfc3339(text)
            .map(|unix_seconds| At::Instant {
                text: text.to_owned(),
                unix_seconds,
            })
            .map_err(|why| ErrorKind::BadInstant { why })
    }

    fn text(&self) -> &str {
        match self {
            At::Now => "now",
            At::Instant { text, .. } => text,
        }
    }
}

impl Serialize for At {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.text())
    }
}

impl<'de> Shaped<'de> for At {
    const NAME: &'static str = "At";

    /// The text, which the reader has found to be an instant .
    fn read<A: VariantAccess<'de>>(_: Shape, node: A) -> std::result::Result<Self, A::Error> {
        let text: String = node.newtype_variant()?;
        At::parse(&text).map_err(A::Error::custom)
    }
}

impl<'de> Deserialize<'de> for At {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// `now` or an RFC 3339 instant.
pub(crate) fn check_at(value: &Value, path: &Path) -> Result<()> {
    At::parse(decode::string(value, path)?)
        .map(|_| ())
        .map_err(|kind| SceneError::new(path.clone(), kind))
}

impl JsonSchema for At {
    fn schema_name() -> Cow<'static, str> {
        "At".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "`now`, or an RFC 3339 instant: `2026-06-21T13:05:00Z`, `2026-06-21T15:05+02:00`."
        })
    }
}

/// An instant of the scene: seconds after `time.at`, or a date.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum When {
    /// Scene seconds after `time.at`.
    Seconds(f64),
    /// An RFC 3339 instant with its zone; `time.at` must then be one too.
    Date(At),
}

impl When {
    /// Scene seconds after `time.at`, given as Unix seconds; `None` for a
    /// date when `time.at` is `now`.
    pub fn seconds_after(&self, at_unix: Option<f64>) -> Option<f64> {
        match self {
            When::Seconds(seconds) => Some(*seconds),
            When::Date(At::Instant { unix_seconds, .. }) => at_unix.map(|at| unix_seconds - at),
            When::Date(At::Now) => None,
        }
    }
}

/// A date where an instant of the scene is read: an RFC 3339 instant, not
/// `now`.
pub(crate) fn check_when(value: &Value, path: &Path) -> Result<()> {
    let Value::String(text) = value else {
        return Ok(());
    };
    match At::parse(text) {
        Ok(At::Instant { .. }) => Ok(()),
        Ok(At::Now) => refuse(
            path,
            ErrorKind::BadInstant {
                why: "an instant here is a date, not `now`".to_owned(),
            },
        ),
        Err(kind) => refuse(path, kind),
    }
}

impl<'de> Shaped<'de> for When {
    const NAME: &'static str = "When";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::String => node.newtype_variant().map(When::Date),
            _ => node.newtype_variant().map(When::Seconds),
        }
    }
}

impl<'de> Deserialize<'de> for When {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// `time.pace`: how the scene's clock follows the shown one.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Pace {
    /// Scene seconds for each shown second, at least 0: 1 is real time, 60
    /// an hour a minute, 0 the world held while the pictures go on.
    Rate(f64),
    /// `{ keys: [[shown_s, when], …] }`: the scene's clock itself, the
    /// instant of the scene at each shown second — seconds after
    /// `time.at`, or a date. It starts at `time.at` (0 at the first
    /// picture) and never goes back; a flat stretch holds the world while
    /// the pictures go on. Every ease keeps it between its keys, so an
    /// eased clock never runs backwards either; after the last key the
    /// world holds.
    Clock(Keys<When>),
    /// `{ use: name }`: the scene's instant at each picture is the one the
    /// camera's module gives ([`crate::signal::SignalFrame::at_unix`]);
    /// `name` is the camera's `use`.
    Signal(UsePace),
}

/// `{ use: name }` of `time.pace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct UsePace {
    /// The camera's module, by its name in `define`.
    #[serde(rename = "use")]
    pub use_: String,
}

/// `time.pace`'s form: a number, `keys`, or `use`.
pub(crate) fn check_pace(value: &Value, path: &Path) -> Result<()> {
    match value {
        Value::Object(entries) if entries.contains_key("use") => Ok(()),
        _ => expr::check_form(value, path),
    }
}

impl<'de> Shaped<'de> for Pace {
    const NAME: &'static str = "Pace";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::Map | Shape::MapWithKey => node.newtype_variant().map(Pace::Clock),
            Shape::MapWithOther => node.newtype_variant().map(Pace::Signal),
            _ => node.newtype_variant().map(Pace::Rate),
        }
    }
}

impl<'de> Deserialize<'de> for Pace {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

impl Pace {
    /// The scene's clock in seconds after `time.at`, the keys of dates
    /// counted from `at_unix`; refused at the first key that cannot be
    /// counted or goes back.
    pub(crate) fn clock(&self, path: &Path, at_unix: Option<f64>) -> Result<Option<Expr<f64>>> {
        let Pace::Clock(keys) = self else {
            return Ok(None);
        };
        let at = path.key("keys");
        let mut counted = Vec::with_capacity(keys.keys().len());
        let mut previous: Option<f64> = None;
        for (i, key) in keys.keys().iter().enumerate() {
            let node = at.index(i).index(1);
            let Some(seconds) = key.value().seconds_after(at_unix) else {
                return refuse(&node, ErrorKind::NeedsInstant);
            };
            if let Some(previous) = previous.filter(|p| seconds < *p) {
                return refuse(
                    &node,
                    ErrorKind::GoesBack {
                        what: "the scene's clock",
                        previous,
                        value: seconds,
                    },
                );
            }
            previous = Some(seconds);
            let ease = match key {
                Key::Pair(..) => None,
                Key::Eased(_, _, ease) => Some(*ease),
            };
            counted.push(Key::new(key.time(), seconds, ease));
        }
        let clock = Expr::eased_keys(counted).map_err(|kind| SceneError::new(at.clone(), kind))?;
        let first = clock.at(0.0);
        if first != 0.0 {
            return refuse(
                path,
                ErrorKind::OutOfRange {
                    value: first,
                    min: 0.0,
                    max: 0.0,
                    bound: "a keyed pace starts at `time.at`: 0 scene seconds at the first picture",
                },
            );
        }
        Ok(Some(clock))
    }
}

/// An instant of the film: a shown second, or the chapter of
/// `time.chapters` at one.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Moment {
    /// Seconds of picture after the first one.
    Shown(f64),
    /// A name of `time.chapters`.
    Chapter(String),
}

/// A moment is a number or a name; the forms a hand would end a span by are
/// refused by name.
pub(crate) fn check_moment(value: &Value, path: &Path) -> Result<()> {
    match value {
        Value::Object(entries) if entries.contains_key("tap") => refuse(
            &path.key("tap"),
            ErrorKind::NotInThisVersion {
                what: "a span that ends on a tap, `tap`,".to_owned(),
            },
        ),
        Value::Number(_) | Value::String(_) => Ok(()),
        _ => decode::wrong(path, "a shown second or a chapter's name", value),
    }
}

impl<'de> Shaped<'de> for Moment {
    const NAME: &'static str = "Moment";

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::String => node.newtype_variant().map(Moment::Chapter),
            _ => node.newtype_variant().map(Moment::Shown),
        }
    }
}

impl<'de> Deserialize<'de> for Moment {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// The chapters of a document, by name: its shown seconds.
pub type Chapters = BTreeMap<String, f64>;

impl Moment {
    /// The shown second, the chapter found in `chapters`.
    pub(crate) fn shown_s(&self, chapters: &Chapters, path: &Path) -> Result<f64> {
        match self {
            Moment::Shown(seconds) => {
                decode::within(*seconds, path, 0.0, f64::MAX, "a shown second")?;
                Ok(*seconds)
            }
            Moment::Chapter(name) => match chapters.get(name) {
                Some(seconds) => Ok(*seconds),
                None => refuse(
                    path,
                    ErrorKind::UnknownChapter {
                        name: name.clone(),
                        known: chapters.keys().cloned().collect(),
                    },
                ),
            },
        }
    }
}

/// `time`'s form: a chapter is a shown second. A date of the scene is
/// refused by name: a clock that holds shows one date for a while, and
/// which of those seconds the chapter is has no answer yet.
pub(crate) fn check_time(value: &Value, path: &Path) -> Result<()> {
    let Some(Value::Object(chapters)) = value.get("chapters") else {
        return Ok(());
    };
    match chapters.iter().find(|(_, at)| at.is_string()) {
        Some((name, _)) => refuse(
            &path.key("chapters").key(name),
            ErrorKind::NotInThisVersion {
                what: "a chapter at a date of the scene".to_owned(),
            },
        ),
        None => Ok(()),
    }
}

/// `time`: the scene's clock. This version reads its date, `at`, its
/// `pace` — a constant, or keys of the clock — its `chapters`, and
/// `settle_s`, the ending that comes to rest.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Time {
    /// The scene's date at the first picture; `now` by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<At>,
    /// How the scene's clock follows the shown one: scene seconds for each
    /// shown second (1, real time, by default), or the clock's keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace: Option<Pace>,
    /// Named instants of the film: shown seconds, by name. A span of the
    /// camera ends at one, a layer appears at one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapters: Option<Chapters>,
    /// The shown seconds over which the film comes to rest. Every clock
    /// the document states — the camera's, the subject's, the scene's and
    /// so the Sun's, the layers' — slows over them at one constant rate,
    /// from its own speed to a standstill on the last picture: the last
    /// `settle_s` shown seconds cover half as many authored ones, and the
    /// film is `settle_s / 2` seconds longer than its camera's last span.
    /// Every second the document writes is an authored one. It needs the
    /// camera's length, and at most twice it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settle_s: Option<f64>,
}

/// `picture`: what is to be made of the scene. Nothing here describes the
/// world — it is the picture the world is drawn into, and every mode of
/// drawing makes one: a film of a stated size and rate, a window, a
/// recording. Each value is optional, and a host that cannot set one says
/// so at its node rather than drop it ([`crate::host::picture`]).
///
/// Expressions are not read here: one picture is made of a whole scene,
/// and a size that changed halfway through would be two films.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Picture {
    /// The picture's width in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_px: Option<f64>,
    /// The picture's height in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height_px: Option<f64>,
    /// Pictures a second. The shown clock is this one: a film of 24 and a
    /// film of 60 show the same seconds, with different pictures in them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Samples a pixel, on a side: 2 draws four samples for each pixel of
    /// the picture and resolves them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<f64>,
    /// The largest screen-space error, in pixels of this picture, that the
    /// selection leaves on screen: the smaller, the finer the ground it
    /// climbs down to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_px: Option<f64>,
    /// How the pictures are encoded, for a host that records them. A host
    /// that shows them and keeps none refuses this node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encode: Option<Encode>,
}

/// `picture.encode`: how the pictures are kept. The codec is a name the
/// host knows, not a name the language fixes — what a machine can encode
/// is the machine's, and a host refuses a name it has no encoder for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Encode {
    /// The encoder's name, as the host knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    /// Megabits a second. Left out: the encoder's own, by the picture's
    /// size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
}

impl Picture {
    fn check(&self, path: &Path) -> Result<()> {
        // Each is a count of something, so each has a floor. Pixels and
        // samples are counted, which the language writes as doubles like
        // every other number; a host rounds them.
        for (value, key, least, what) in [
            (self.width_px, "width_px", 1.0, "a width in pixels"),
            (self.height_px, "height_px", 1.0, "a height in pixels"),
            (self.fps, "fps", f64::MIN_POSITIVE, "pictures a second"),
            (self.samples, "samples", 1.0, "samples a pixel, on a side"),
            (
                self.error_px,
                "error_px",
                f64::MIN_POSITIVE,
                "an error in pixels",
            ),
        ] {
            if let Some(value) = value {
                decode::within(value, &path.key(key), least, f64::MAX, what)?;
            }
        }
        if let Some(Encode {
            mbps: Some(mbps), ..
        }) = &self.encode
        {
            decode::within(
                *mbps,
                &path.key("encode").key("mbps"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "megabits a second",
            )?;
        }
        Ok(())
    }
}

impl Time {
    /// `time.at` as Unix seconds; `None` when it is `now` or left out.
    pub fn at_unix(&self) -> Option<f64> {
        match &self.at {
            Some(At::Instant { unix_seconds, .. }) => Some(*unix_seconds),
            _ => None,
        }
    }

    /// `settle_s` against the film's length, `length_s` authored seconds:
    /// the slowing starts within the film.
    fn check_settle(&self, path: &Path, length_s: Option<f64>) -> Result<()> {
        let Some(settle_s) = self.settle_s else {
            return Ok(());
        };
        let at = path.key("settle_s");
        match length_s {
            None => refuse(
                &at,
                ErrorKind::NotInThisVersion {
                    what: "an ending that comes to rest in a film with no end (`then`, its last `until` stated, has one)"
                        .to_owned(),
                },
            ),
            Some(length_s) => decode::within(
                settle_s,
                &at,
                f64::MIN_POSITIVE,
                2.0 * length_s,
                "at most twice the film's length: the slowing starts within the film",
            ),
        }
    }

    fn check(&self, path: &Path) -> Result<()> {
        for (name, shown_s) in self.chapters.iter().flatten() {
            let at = path.key("chapters").key(name);
            crate::source::check_identifier(name, &at)?;
            decode::within(*shown_s, &at, 0.0, f64::MAX, "a shown second")?;
        }
        if let Some(settle_s) = self.settle_s {
            decode::within(
                settle_s,
                &path.key("settle_s"),
                f64::MIN_POSITIVE,
                f64::MAX,
                "a duration, more than zero",
            )?;
        }
        match &self.pace {
            Some(Pace::Rate(pace)) => decode::within(
                *pace,
                &path.key("pace"),
                0.0,
                f64::MAX,
                "a pace: the scene's clock never runs backwards",
            ),
            Some(pace) => pace.clock(&path.key("pace"), self.at_unix()).map(|_| ()),
            None => Ok(()),
        }
    }
}

/// A scene document: the root, with the parts this version reads.
///
/// Read it from either notation ([`crate::from_json`], [`crate::from_yaml`])
/// or from a tree ([`Document::from_value`]); every refusal is a
/// [`SceneError`] naming its node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// The language's version: 0.
    #[serde(deserialize_with = "version")]
    #[cfg_attr(feature = "types", specta(type = u32))]
    pub scene: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<Time>,
    /// The parts several others read, by name: a line, a timed line, a
    /// place. Each is read with `{ ref: name }`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub define: Option<Define>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sky: Option<Sky>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atmosphere: Option<Atmosphere>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look: Option<Look>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ground: Option<Ground>,
    /// Everything drawn, in order: this version reads `imagery`, `tileset`,
    /// `trail`, `text` and `extension` layers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<Layer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<Camera>,
    /// What is to be made of the scene, not what the scene is: the size of
    /// the picture, its rate, how it is sampled and how it is encoded.
    /// Every value optional, and a host takes only what it can set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    /// The authoring tool's own value: anything it keeps to edit the scene
    /// again, never read by a player and outside the scene's digest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authoring: Option<Authoring>,
}

/// `authoring`: a value that belongs to the tool the scene was written
/// with — the points a person placed before a line was routed, how each
/// stretch was made, what a YAML comment would have held. Any JSON value;
/// the language says nothing of its shape.
///
/// It is carried through reading and writing unchanged, in both notations,
/// and that is all: no player reads it, the compiled scene leaves it out,
/// and the digest is taken on the document without it, so two documents
/// that differ only there are one scene. Every number in it is read as a
/// double, like every number of the language: the canonical form writes it
/// so.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Authoring(pub Value);

/// The root key the authoring value is written under.
pub const AUTHORING: &str = "authoring";

impl<'de> Deserialize<'de> for Authoring {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Value::deserialize(deserializer).map(|value| Authoring(as_doubles(value)))
    }
}

/// The tree with every number a double: JSON reads `1` as an integer and
/// the YAML profile as a double, and both are the one number `1`.
fn as_doubles(value: Value) -> Value {
    match value {
        Value::Number(n) => n
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Number(n), Value::Number),
        Value::Array(items) => Value::Array(items.into_iter().map(as_doubles).collect()),
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, item)| (key, as_doubles(item)))
                .collect(),
        ),
        other => other,
    }
}

/// The surfaces write the authoring value as their own "any": TypeScript's
/// `unknown`, Python's `object` (`crate::types`).
#[cfg(feature = "types")]
impl specta::Type for Authoring {
    fn definition(_: &mut specta::Types) -> specta::datatype::DataType {
        specta::datatype::DataType::Reference(specta::datatype::Reference::opaque(
            crate::types::AnyValue,
        ))
    }
}

pub(crate) const ROOT_LATER: &[(&str, &str)] = &[("needs", "`needs`"), ("import", "`import`")];

/// `scene`: the version this model reads.
fn check_version(value: &Value, path: &Path) -> Result<()> {
    if !value.is_number() {
        return decode::wrong(path, "the language's version, a number", value);
    }
    if decode::number(value, path)? == f64::from(LANGUAGE_VERSION) {
        Ok(())
    } else {
        refuse(
            path,
            ErrorKind::UnsupportedVersion {
                found: value.to_string(),
                supported: LANGUAGE_VERSION,
            },
        )
    }
}

/// The version, read by this crate's reader only, once
/// [`Document::from_value`] has checked it. A document handed to another deserializer is refused
/// here, at its root, rather than read without its checks.
fn version<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u32, D::Error> {
    struct Version(u32);

    impl<'de> Shaped<'de> for Version {
        const NAME: &'static str = "Version";

        fn read<A: VariantAccess<'de>>(_: Shape, node: A) -> std::result::Result<Self, A::Error> {
            let _: f64 = node.newtype_variant()?;
            Ok(Version(LANGUAGE_VERSION))
        }
    }

    decode::shaped::<D, Version>(deserializer).map(|Version(version)| version)
}

impl Default for Document {
    /// The empty document: `scene: 0`, a globe under today's sky.
    fn default() -> Self {
        Self {
            scene: LANGUAGE_VERSION,
            time: None,
            define: None,
            sky: None,
            atmosphere: None,
            look: None,
            ground: None,
            layers: None,
            camera: None,
            picture: None,
            authoring: None,
        }
    }
}

impl Document {
    /// Read a document from a tree, as either notation's reader gives it.
    pub fn from_value(value: &Value) -> std::result::Result<Self, SceneError> {
        let root = Path::root();
        let Value::Object(entries) = value else {
            return decode::wrong(&root, "a document: a map", value);
        };
        // The version first: a document of another version may hold keys
        // this one does not know, and the version is what to say.
        let Some(scene) = entries.get("scene") else {
            return refuse(&root, ErrorKind::Missing { field: "scene" });
        };
        check_version(scene, &root.key("scene"))?;
        let mut document: Document = decode::read(value, &root)?;
        document.check(&root)?;
        Ok(document)
    }

    /// The checks once the document is read: numbers in their ranges,
    /// brought parts at their places, no two keys that say the same thing.
    fn check(&mut self, path: &Path) -> std::result::Result<(), SceneError> {
        if let Some(sky) = &mut self.sky {
            sky.check(&path.key("sky"))?;
        }
        if let Some(atmosphere) = &mut self.atmosphere {
            atmosphere.check(&path.key("atmosphere"))?;
        }
        if let Some(look) = &self.look {
            look.check(&path.key("look"))?;
        }
        if let Some(time) = &self.time {
            time.check(&path.key("time"))?;
        }
        if let Some(picture) = &self.picture {
            picture.check(&path.key("picture"))?;
        }
        if let Some(ground) = &self.ground {
            ground.check(&path.key("ground"))?;
        }
        let definitions = self.definitions(path)?;
        if let Some(layers) = &self.layers {
            Layer::check_list(layers, &path.key("layers"), &definitions, &self.chapters())?;
        }
        let length_s = match &self.camera {
            Some(camera) => {
                let camera =
                    camera.resolved(&definitions, &self.chapters(), &path.key("camera"))?;
                camera.check(&path.key("camera"), self.at_unix())?;
                if let Some(name) = &camera.use_ {
                    let module = crate::signal::camera_module(
                        &definitions,
                        name,
                        &path.key("camera").key("use"),
                    )?;
                    crate::signal::check_arguments(
                        module,
                        &camera.with,
                        &path.key("camera").key("with"),
                    )?;
                    for (input, reference) in &camera.inputs {
                        crate::signal::input(
                            &definitions,
                            reference,
                            &path.key("camera").key("inputs").key(input),
                        )?;
                    }
                }
                camera.length_s()
            }
            None => None,
        };
        self.check_module_clock(path)?;
        if let Some(time) = &self.time {
            time.check_settle(&path.key("time"), length_s)?;
        }
        Ok(())
    }

    fn at_unix(&self) -> Option<f64> {
        self.time.as_ref().and_then(Time::at_unix)
    }

    /// A clock the camera's module gives is that module's, from a date:
    /// and the module eases its own ending, so `settle_s` is not stated
    /// beside it.
    fn check_module_clock(&self, path: &Path) -> Result<()> {
        let at = path.key("time");
        let used = self
            .camera
            .as_ref()
            .and_then(|camera| camera.use_.as_deref());
        if let (Some(_), Some(time)) = (used, &self.time) {
            if time.settle_s.is_some() {
                return refuse(
                    &at.key("settle_s"),
                    ErrorKind::Conflict {
                        other: "camera.use".to_owned(),
                    },
                );
            }
        }
        let Some(Pace::Signal(pace)) = self.time.as_ref().and_then(|time| time.pace.as_ref())
        else {
            return Ok(());
        };
        let at = at.key("pace").key("use");
        if used != Some(pace.use_.as_str()) {
            return refuse(
                &at,
                ErrorKind::WrongReference {
                    name: pace.use_.clone(),
                    expected: "the module of the camera's `use`",
                    found: "another name",
                },
            );
        }
        if self.at_unix().is_none() {
            return refuse(&at, ErrorKind::NeedsInstant);
        }
        Ok(())
    }

    /// `time.chapters`; none when left out.
    pub(crate) fn chapters(&self) -> Chapters {
        self.time
            .as_ref()
            .and_then(|time| time.chapters.clone())
            .unwrap_or_default()
    }

    /// `define`, checked and read.
    pub(crate) fn definitions(&self, path: &Path) -> Result<Definitions> {
        Definitions::read(self.define.as_ref(), &path.key("define"), self.at_unix())
    }

    /// The document as a tree.
    pub fn to_value(&self) -> Value {
        // Serialising the model cannot fail: every map is keyed by strings
        // and no `Serialize` here refuses. Should it ever, the tree is null
        // and `validate` refuses it.
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Whether a document built in code is one the readers would accept:
    /// it is written to a tree and read back, through every check.
    pub fn validate(&self) -> std::result::Result<(), SceneError> {
        Self::from_value(&self.to_value()).map(|_| ())
    }

    /// The canonical form (RFC 8785) of the document.
    pub fn to_canonical_json(&self) -> String {
        write::canonical(&self.to_value())
    }

    /// The document in the YAML profile.
    pub fn to_yaml(&self) -> String {
        write::yaml(&self.to_value())
    }

    /// What a host must have to play the scene: `extension/owner.name@1`
    /// for each extension `define` declares, in the order of their names.
    /// Derived, never written: an author cannot forget one.
    pub fn needs(&self) -> Vec<String> {
        let mut needs: Vec<String> = self
            .define
            .iter()
            .flatten()
            .filter_map(|(_, definition)| match definition {
                crate::define::Definition::Extension(declared) => Some(declared.extension.need()),
                crate::define::Definition::Module(_) => Some("modules".to_owned()),
                _ => None,
            })
            .collect();
        needs.sort();
        needs.dedup();
        needs
    }

    /// Whether the scene plays with the extensions `offered`: valid
    /// ([`Self::validate`]), and every extension layer's extension there at
    /// a version the scene takes, its arguments of their parameters' types,
    /// keys only where a parameter changes over time, and each value — at
    /// the first picture and at every key — within its range.
    pub fn validate_with(
        &self,
        offered: &tuile_extension::Offered,
    ) -> std::result::Result<(), SceneError> {
        self.validate()?;
        self.compile()
            .extensions
            .iter()
            .try_for_each(|layer| layer.check_with(offered))
    }

    /// The document compiled: every default filled ([`crate::compile()`]).
    pub fn compile(&self) -> crate::compile::ResolvedScene {
        crate::compile::compile(self)
    }

    /// SHA-256 of the canonical form of the scene: the document without
    /// its authoring value ([`Authoring`]). One digest for one scene,
    /// whichever notation it was written in and whatever the tool that
    /// wrote it keeps beside it.
    pub fn digest(&self) -> Digest {
        let mut scene = self.to_value();
        if let Value::Object(entries) = &mut scene {
            entries.remove(AUTHORING);
        }
        Digest::of_canonical(&write::canonical(&scene))
    }
}
