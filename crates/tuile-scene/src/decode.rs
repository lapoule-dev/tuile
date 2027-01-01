// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The tree read into the model: serde's derived readers, driven by a
//! deserializer that knows where it stands.
//!
//! The model's types derive `Deserialize`: the fields a type reads, the
//! keys it requires and the words of an enum are the derive's, never a list
//! written beside it. [`Node`] walks a [`serde_json::Value`] and gives every
//! refusal a typed [`ErrorKind`] and the [`Path`] of its node: serde's own
//! calls (`unknown_field`, `missing_field`, `unknown_variant`) carry the
//! derive's lists, and the first node a refusal passes on its way up
//! places it. Three things are said here rather than by a derive:
//!
//! - the keys the design has and this version does not read ([`later`]),
//!   refused as [`ErrorKind::NotInThisVersion`] before any field is read;
//! - the types written as one of several shapes (a word or a map, a number
//!   or keys…): they ask the node for its [`Shape`] and read the type that
//!   shape is, from the same node ([`Shaped`]);
//! - the forms within one shape that a derive cannot see — an expression's
//!   operator, an instant, a colour's hex — checked on the tree before the
//!   type is read ([`form`]).
//!
//! Ranges, and the keys that say the same thing, are checked once the
//! document is read, by each type's `check`.
//!
//! The model's `Deserialize` impls are this reader's: they ask it for
//! shapes no other deserializer gives, so a document handed to another one
//! is refused at its root. Read documents with [`crate::from_json`],
//! [`crate::from_yaml`] or [`crate::Document::from_value`].

use std::fmt;
use std::marker::PhantomData;

use serde::de::{
    self, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::error::{ErrorKind, Found, SceneError};
use crate::path::Path;

pub(crate) type Result<T> = std::result::Result<T, SceneError>;

pub(crate) fn found(value: &Value) -> Found {
    match value {
        Value::Null => Found::Null,
        Value::Bool(_) => Found::Bool,
        Value::Number(_) => Found::Number,
        Value::String(_) => Found::String,
        Value::Array(_) => Found::List,
        Value::Object(_) => Found::Map,
    }
}

pub(crate) fn refuse<T>(path: &Path, kind: ErrorKind) -> Result<T> {
    Err(SceneError::new(path.clone(), kind))
}

pub(crate) fn wrong<T>(path: &Path, expected: &'static str, value: &Value) -> Result<T> {
    refuse(
        path,
        ErrorKind::WrongType {
            expected,
            found: found(value),
        },
    )
}

/// A number. The readers admit no infinity and no NaN, so it is finite.
pub(crate) fn number(value: &Value, path: &Path) -> Result<f64> {
    match value.as_f64() {
        Some(x) if value.is_number() && x.is_finite() => Ok(x),
        _ => wrong(path, "a number", value),
    }
}

/// A string. A number here is refused with the advice to quote it.
pub(crate) fn string<'v>(value: &'v Value, path: &Path) -> Result<&'v str> {
    match value {
        Value::String(s) => Ok(s),
        Value::Number(n) => refuse(
            path,
            ErrorKind::NumberForString {
                number: n.to_string(),
            },
        ),
        _ => wrong(path, "a string", value),
    }
}

/// `x` within `[min, max]`.
pub(crate) fn within(x: f64, path: &Path, min: f64, max: f64, bound: &'static str) -> Result<()> {
    if (min..=max).contains(&x) {
        Ok(())
    } else {
        refuse(
            path,
            ErrorKind::OutOfRange {
                value: x,
                min,
                max,
                bound,
            },
        )
    }
}

/// Read `T` from a tree, each refusal naming its node from `path` down.
pub(crate) fn read<'v, T: Deserialize<'v>>(value: &'v Value, path: &Path) -> Result<T> {
    T::deserialize(Node::new(value, path.clone())).map_err(Error::into_scene)
}

/// A refusal on its way up: typed, and placed by the first node it passes.
#[derive(Debug)]
pub(crate) struct Error {
    kind: ErrorKind,
    path: Option<Path>,
}

impl Error {
    fn new(kind: ErrorKind) -> Self {
        Self { kind, path: None }
    }

    fn placed(error: SceneError) -> Self {
        Self {
            kind: error.kind,
            path: Some(error.path),
        }
    }

    fn at(mut self, path: &Path) -> Self {
        if self.path.is_none() {
            self.path = Some(path.clone());
        }
        self
    }

    fn into_scene(self) -> SceneError {
        SceneError::new(self.path.unwrap_or_else(Path::root), self.kind)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{path}: {}", self.kind),
            None => self.kind.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl de::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::new(ErrorKind::Unreadable {
            message: message.to_string(),
        })
    }

    fn invalid_length(_: usize, _: &dyn de::Expected) -> Self {
        Self::new(ErrorKind::WrongType {
            expected: "a list of numbers of the right length",
            found: Found::List,
        })
    }

    fn unknown_variant(variant: &str, expected: &'static [&'static str]) -> Self {
        Self::new(ErrorKind::UnknownWord {
            found: variant.to_owned(),
            expected,
        })
    }

    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Self {
        Self::new(ErrorKind::UnknownField {
            field: field.to_owned(),
            expected,
        })
    }

    fn missing_field(field: &'static str) -> Self {
        Self::new(ErrorKind::Missing { field })
    }
}

/// The shape of a node, for a type written as one of several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Shape {
    Null,
    Bool,
    Number,
    String,
    List,
    Map,
    /// A map holding the key its type is told apart by ([`form`]).
    MapWithKey,
    /// A map holding the second such key, for a type that has two.
    MapWithOther,
    /// A map holding the third such key, for a type that has three.
    MapWithThird,
    /// A map holding the fourth such key, for a type that has four.
    MapWithFourth,
}

impl Shape {
    fn name(self) -> &'static str {
        match self {
            Shape::Null => "null",
            Shape::Bool => "bool",
            Shape::Number => "number",
            Shape::String => "string",
            Shape::List => "list",
            Shape::Map => "map",
            Shape::MapWithKey => "map-with-key",
            Shape::MapWithOther => "map-with-other",
            Shape::MapWithThird => "map-with-third",
            Shape::MapWithFourth => "map-with-fourth",
        }
    }
}

/// What a type asks the reader for when it asks for its shape.
const SHAPED: &[&str] = &["$tuile-scene shape"];

/// A type written as one of several shapes: the reader gives it the shape
/// of its node, and it reads the type that shape is from the same node.
pub(crate) trait Shaped<'de>: Sized {
    /// The type's name, as [`form`] knows it.
    const NAME: &'static str;

    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error>;
}

/// `Deserialize::deserialize` of a [`Shaped`] type.
pub(crate) fn shaped<'de, D: de::Deserializer<'de>, T: Shaped<'de>>(
    deserializer: D,
) -> std::result::Result<T, D::Error> {
    struct ShapeVisitor<T>(PhantomData<T>);

    impl<'de, T: Shaped<'de>> Visitor<'de> for ShapeVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(
                "a scene document read by this crate's reader (from_json, from_yaml, from_value)",
            )
        }

        fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> std::result::Result<T, A::Error> {
            let (shape, node) = data.variant::<Shape>()?;
            T::read(shape, node)
        }
    }

    deserializer.deserialize_enum(T::NAME, SHAPED, ShapeVisitor(PhantomData))
}

/// The keys of a type that the design has and this version does not read,
/// with what to call each in the refusal.
fn later(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        "Document" => crate::document::ROOT_LATER,
        "Air" => crate::atmosphere::AIR_LATER,
        "Brought" | "BroughtBody" | "ConstantBody" => crate::brought::BROUGHT_LATER,
        "Place" | "NamedPlace" => crate::camera::PLACE_LATER,
        "Clear" => crate::camera::CLEAR_LATER,
        "CameraSpan" => crate::camera::SPAN_LATER,
        "Pose" => crate::camera::POSE_LATER,
        "Camera" => crate::camera::CAMERA_LATER,
        "TimedArgs" => crate::camera::TIMED_LATER,
        "Line" => crate::camera::LINE_LATER,
        "Provider" => crate::source::FROM_LATER,
        "Ground" => crate::source::GROUND_LATER,
        "Layer" => crate::source::LAYER_LATER,
        "ExtensionId" => crate::extension::EXTENSION_LATER,
        _ => &[],
    }
}

/// What the reader checks on a type's node before the type reads it: the
/// forms within one shape that a derive cannot see, and, for a type told
/// apart by a key or by two, those keys.
#[derive(Default)]
struct Form {
    check: Option<fn(&Value, &Path) -> Result<()>>,
    keys: &'static [&'static str],
}

fn form(name: &str) -> Form {
    let check = |check| Form {
        check: Some(check),
        keys: &[],
    };
    let told = |check, keys| Form {
        check: Some(check),
        keys,
    };
    match name {
        "Expr" => told(crate::expr::check_form, crate::expr::OPERATORS),
        "ExprPlace" => told(crate::camera::check_place_expr, &["keys"]),
        "Track" => told(crate::camera::check_track, &["timed", "ref"]),
        "Heading" => told(crate::camera::check_heading, &["turn", "course"]),
        "Gaze" => told(crate::camera::check_gaze, &["offset"]),
        "LineSource" => Form {
            check: None,
            keys: &["ref"],
        },
        "Definition" => told(
            crate::define::check_definition,
            &["line", "timed", "extension", "module"],
        ),
        "Visible" => Form {
            check: None,
            keys: &["near"],
        },
        "Moment" => check(crate::document::check_moment),
        "Time" => check(crate::document::check_time),
        "Line" => check(crate::camera::check_line),
        "When" => check(crate::document::check_when),
        "Pace" => told(crate::document::check_pace, &["keys", "use"]),
        "At" => check(crate::document::check_at),
        "Preset" => check(crate::atmosphere::check_preset),
        "Colour" => check(crate::brought::check_colour),
        "Place" | "NamedPlace" => check(crate::camera::check_place),
        "Tiles" => check(crate::source::check_tiles),
        "Provider" => check(crate::source::check_provider),
        "AssetService" => check(crate::source::check_asset_service),
        "LayerKind" => check(crate::source::check_kind),
        "Body" => Form {
            check: Some(crate::sky::check_body),
            keys: &["module"],
        },
        _ => Form::default(),
    }
}

/// A node of the tree, and where it stands.
pub(crate) struct Node<'v> {
    value: &'v Value,
    path: Path,
}

type Out<T> = std::result::Result<T, Error>;

impl<'v> Node<'v> {
    pub(crate) fn new(value: &'v Value, path: Path) -> Self {
        Self { value, path }
    }

    fn wrong<T>(&self, expected: &'static str) -> Out<T> {
        Err(Error::new(ErrorKind::WrongType {
            expected,
            found: found(self.value),
        })
        .at(&self.path))
    }

    fn shape(&self, keys: &[&str]) -> Shape {
        match self.value {
            Value::Null => Shape::Null,
            Value::Bool(_) => Shape::Bool,
            Value::Number(_) => Shape::Number,
            Value::String(_) => Shape::String,
            Value::Array(_) => Shape::List,
            Value::Object(entries) => {
                match keys.iter().position(|key| entries.contains_key(*key)) {
                    Some(0) => Shape::MapWithKey,
                    Some(1) => Shape::MapWithOther,
                    Some(2) => Shape::MapWithThird,
                    Some(_) => Shape::MapWithFourth,
                    None => Shape::Map,
                }
            }
        }
    }

    /// Every key of a map read as the struct `name`: one of its `fields`,
    /// or refused — as not in this version when the design has it.
    fn known_keys(
        &self,
        entries: &Map<String, Value>,
        name: &str,
        fields: &'static [&'static str],
    ) -> Out<()> {
        let Some(key) = entries.keys().find(|key| !fields.contains(&key.as_str())) else {
            return Ok(());
        };
        let kind = match later(name).iter().find(|(later, _)| later == key) {
            Some((_, what)) => ErrorKind::NotInThisVersion {
                what: (*what).to_owned(),
            },
            None => ErrorKind::UnknownField {
                field: key.clone(),
                expected: fields,
            },
        };
        Err(Error::new(kind).at(&self.path.key(key)))
    }
}

impl<'v> de::Deserializer<'v> for Node<'v> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        let result = match self.value {
            Value::Null => visitor.visit_unit(),
            Value::Bool(b) => visitor.visit_bool(*b),
            Value::Number(n) => match (n.as_u64(), n.as_i64()) {
                (Some(u), _) => visitor.visit_u64(u),
                (None, Some(i)) => visitor.visit_i64(i),
                (None, None) => {
                    visitor.visit_f64(number(self.value, &self.path).map_err(Error::placed)?)
                }
            },
            Value::String(s) => visitor.visit_borrowed_str(s),
            Value::Array(items) => visitor.visit_seq(Items::new(items, &self.path)),
            Value::Object(entries) => visitor.visit_map(Entries::new(entries, &self.path)),
        };
        result.map_err(|e: Error| e.at(&self.path))
    }

    fn deserialize_bool<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        match self.value {
            Value::Bool(b) => visitor.visit_bool(*b).map_err(|e: Error| e.at(&self.path)),
            _ => self.wrong("a boolean"),
        }
    }

    fn deserialize_f64<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        let x = number(self.value, &self.path).map_err(Error::placed)?;
        visitor.visit_f64(x).map_err(|e: Error| e.at(&self.path))
    }

    fn deserialize_f32<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        self.deserialize_f64(visitor)
    }

    /// A whole number, at least zero, however the notation wrote it: the
    /// YAML reader gives every number as a double.
    fn deserialize_u64<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        let whole = match (self.value.as_u64(), self.value.as_f64()) {
            (Some(u), _) => Some(u),
            // Whole, at least zero and under 2^53: exact as an integer.
            (None, Some(x)) if x.fract() == 0.0 && (0.0..9_007_199_254_740_992.0).contains(&x) => {
                Some(x as u64)
            }
            _ => None,
        };
        match whole {
            Some(u) => visitor.visit_u64(u).map_err(|e: Error| e.at(&self.path)),
            None => self.wrong("a whole number, at least zero"),
        }
    }

    fn deserialize_u32<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_str<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        let s = string(self.value, &self.path).map_err(Error::placed)?;
        visitor
            .visit_borrowed_str(s)
            .map_err(|e: Error| e.at(&self.path))
    }

    fn deserialize_string<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_identifier<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        self.deserialize_str(visitor)
    }

    /// A key that is written holds a value: null is none, and the type the
    /// key reads refuses it.
    fn deserialize_option<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'v>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Out<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        match self.value {
            Value::Array(items) => visitor
                .visit_seq(Items::new(items, &self.path))
                .map_err(|e: Error| e.at(&self.path)),
            _ => self.wrong("a list"),
        }
    }

    fn deserialize_tuple<V: Visitor<'v>>(self, len: usize, visitor: V) -> Out<V::Value> {
        match self.value {
            Value::Array(items) if items.len() == len => visitor
                .visit_seq(Items::new(items, &self.path))
                .map_err(|e: Error| e.at(&self.path)),
            Value::Array(_) => self.wrong("a list of numbers of the right length"),
            _ => self.wrong("a list of numbers"),
        }
    }

    fn deserialize_tuple_struct<V: Visitor<'v>>(
        self,
        _: &'static str,
        len: usize,
        visitor: V,
    ) -> Out<V::Value> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        match self.value {
            Value::Object(entries) => visitor
                .visit_map(Entries::new(entries, &self.path))
                .map_err(|e: Error| e.at(&self.path)),
            _ => self.wrong("a map"),
        }
    }

    fn deserialize_struct<V: Visitor<'v>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Out<V::Value> {
        let Value::Object(entries) = self.value else {
            return self.wrong("a map");
        };
        self.known_keys(entries, name, fields)?;
        if let Some(check) = form(name).check {
            check(self.value, &self.path).map_err(Error::placed)?;
        }
        visitor
            .visit_map(Entries::new(entries, &self.path))
            .map_err(|e: Error| e.at(&self.path))
    }

    fn deserialize_enum<V: Visitor<'v>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Out<V::Value> {
        let form = form(name);
        // A word that carries a value is a map of one key, read as a struct
        // whose fields are the words: its keys first, then its form.
        let words = match self.value {
            Value::Object(entries) if variants != SHAPED => {
                self.known_keys(entries, name, variants)?;
                Some(entries)
            }
            _ => None,
        };
        if let Some(check) = form.check {
            check(self.value, &self.path).map_err(Error::placed)?;
        }
        if variants == SHAPED {
            let shape = self.shape(form.keys);
            let path = self.path.clone();
            return visitor
                .visit_enum(Shaping { shape, node: self })
                .map_err(|e: Error| e.at(&path));
        }
        match self.value {
            // A word.
            Value::String(word) => visitor
                .visit_enum(word.as_str().into_deserializer())
                .map_err(|e: Error| e.at(&self.path)),
            _ => match (words, variants) {
                (Some(entries), _) if entries.len() == 1 => visitor
                    .visit_enum(Tagged {
                        entries,
                        path: &self.path,
                    })
                    .map_err(|e: Error| e.at(&self.path)),
                // No word written where only one is known: that one is
                // missing.
                (Some(entries), [only]) if entries.is_empty() => {
                    Err(Error::new(ErrorKind::Missing { field: only }).at(&self.path))
                }
                _ => self.wrong("a word"),
            },
        }
    }

    fn deserialize_ignored_any<V: Visitor<'v>>(self, visitor: V) -> Out<V::Value> {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'v>>
        i8 i16 i32 i64 i128 u8 u16 u128 char bytes byte_buf unit unit_struct
    }
}

/// A node's shape, then the node itself as the type that shape is.
struct Shaping<'v> {
    shape: Shape,
    node: Node<'v>,
}

impl<'v> EnumAccess<'v> for Shaping<'v> {
    type Error = Error;
    type Variant = Node<'v>;

    fn variant_seed<S: DeserializeSeed<'v>>(self, seed: S) -> Out<(S::Value, Node<'v>)> {
        let shape = seed.deserialize(self.shape.name().into_deserializer())?;
        Ok((shape, self.node))
    }
}

impl<'v> VariantAccess<'v> for Node<'v> {
    type Error = Error;

    fn unit_variant(self) -> Out<()> {
        Ok(())
    }

    fn newtype_variant_seed<S: DeserializeSeed<'v>>(self, seed: S) -> Out<S::Value> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'v>>(self, len: usize, visitor: V) -> Out<V::Value> {
        de::Deserializer::deserialize_tuple(self, len, visitor)
    }

    fn struct_variant<V: Visitor<'v>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Out<V::Value> {
        de::Deserializer::deserialize_struct(self, "", fields, visitor)
    }
}

/// A word that carries a value: `{ word: value }`.
struct Tagged<'v, 'p> {
    entries: &'v Map<String, Value>,
    path: &'p Path,
}

impl<'v> EnumAccess<'v> for Tagged<'v, '_> {
    type Error = Error;
    type Variant = Node<'v>;

    fn variant_seed<S: DeserializeSeed<'v>>(self, seed: S) -> Out<(S::Value, Node<'v>)> {
        let Some((word, value)) = self.entries.iter().next() else {
            return Err(Error::new(ErrorKind::WrongType {
                expected: "a word",
                found: Found::Map,
            }));
        };
        let at = self.path.key(word);
        let variant = seed
            .deserialize(word.as_str().into_deserializer())
            .map_err(|e: Error| e.at(&at))?;
        Ok((variant, Node::new(value, at)))
    }
}

/// The items of a list, each at its index.
struct Items<'v, 'p> {
    items: std::iter::Enumerate<std::slice::Iter<'v, Value>>,
    path: &'p Path,
}

impl<'v, 'p> Items<'v, 'p> {
    fn new(items: &'v [Value], path: &'p Path) -> Self {
        Self {
            items: items.iter().enumerate(),
            path,
        }
    }
}

impl<'v> SeqAccess<'v> for Items<'v, '_> {
    type Error = Error;

    fn next_element_seed<S: DeserializeSeed<'v>>(&mut self, seed: S) -> Out<Option<S::Value>> {
        match self.items.next() {
            Some((i, item)) => seed
                .deserialize(Node::new(item, self.path.index(i)))
                .map(Some),
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

/// The entries of a map, each value at its key.
struct Entries<'v, 'p> {
    entries: serde_json::map::Iter<'v>,
    path: &'p Path,
    pending: Option<(&'v String, &'v Value)>,
}

impl<'v, 'p> Entries<'v, 'p> {
    fn new(entries: &'v Map<String, Value>, path: &'p Path) -> Self {
        Self {
            entries: entries.iter(),
            path,
            pending: None,
        }
    }
}

impl<'v> MapAccess<'v> for Entries<'v, '_> {
    type Error = Error;

    fn next_key_seed<S: DeserializeSeed<'v>>(&mut self, seed: S) -> Out<Option<S::Value>> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.pending = Some((key, value));
        seed.deserialize(key.as_str().into_deserializer())
            .map(Some)
            .map_err(|e: Error| e.at(&self.path.key(key)))
    }

    fn next_value_seed<S: DeserializeSeed<'v>>(&mut self, seed: S) -> Out<S::Value> {
        match self.pending.take() {
            Some((key, value)) => seed.deserialize(Node::new(value, self.path.key(key))),
            None => Err(Error::new(ErrorKind::Unreadable {
                message: "a value asked for before its key".to_owned(),
            })),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Sample {
        a: f64,
        b: Option<String>,
    }

    #[test]
    fn a_refusal_names_the_node_it_was_raised_under() {
        let value = serde_json::json!([{ "a": 1 }, { "a": "x" }]);
        let e = read::<Vec<Sample>>(&value, &Path::root()).unwrap_err();
        assert_eq!(e.path.pointer(), "/1/a");
        assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
        let value = serde_json::json!({ "b": "x" });
        let e = read::<Sample>(&value, &Path::root()).unwrap_err();
        assert_eq!(e.path.pointer(), "");
        assert_eq!(e.kind, ErrorKind::Missing { field: "a" });
    }

    #[test]
    fn a_key_is_refused_against_the_derives_fields() {
        let value = serde_json::json!({ "a": 1, "c": 2 });
        let e = read::<Sample>(&value, &Path::root()).unwrap_err();
        assert_eq!(e.path.pointer(), "/c");
        assert_eq!(
            e.kind,
            ErrorKind::UnknownField {
                field: "c".into(),
                expected: &["a", "b"],
            }
        );
    }

    #[test]
    fn null_is_no_value() {
        let value = serde_json::json!({ "a": 1, "b": null });
        let e = read::<Sample>(&value, &Path::root()).unwrap_err();
        assert_eq!(e.path.pointer(), "/b");
        assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    }

    /// Not even the smallest document: another deserializer would read it
    /// without the checks.
    #[test]
    fn another_deserializer_cannot_read_the_model() {
        assert!(serde_json::from_str::<crate::Document>(r#"{"scene": 0}"#).is_err());
        assert!(serde_json::from_str::<crate::Expr<f64>>("1").is_err());
        assert!(crate::from_json(r#"{"scene": 0}"#).is_ok());
    }
}
