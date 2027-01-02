// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A message of a tape or a session as the JSON document it carries, read as
//! its channel's `message_encoding` says: `json`, as a tape is recorded, or
//! `protobuf`, as a session is stored, decoded with the schema the file
//! itself embeds. Any other encoding is an error that names the channel and
//! the encoding, never a message passed over.
//!
//! A protobuf message gives the document it was written from: the original
//! field names, numbers as numbers, bytes in base64, a timestamp as
//! `{"sec", "nsec"}`. A field the writer left out is absent, and so is one it
//! wrote as `null`, or as an empty list or map: protobuf does not tell them
//! apart. In a `google.protobuf.Struct`, whose numbers are all doubles, a
//! whole number reads as an integer.

use std::borrow::Cow;

use prost_reflect::{
    DescriptorPool, DynamicMessage, MapKey, MessageDescriptor, ReflectMessage as _, Value as Field,
};
use serde_json::{Map, Value};

use crate::TapeError;

const JSON: &str = "json";
const PROTOBUF: &str = "protobuf";
/// The largest whole number a double holds exactly.
const EXACT: f64 = 9_007_199_254_740_992.0;

/// Reads the messages of one file, keeping each schema it has decoded.
#[derive(Default)]
pub struct Decoder {
    /// Each schema met: its message's name, its data, and what they describe.
    schemas: Vec<(String, Vec<u8>, MessageDescriptor)>,
}

impl Decoder {
    /// The message as JSON text. A `json` channel's is its own bytes.
    ///
    /// # Errors
    /// [`TapeError::Undecodable`], naming the channel and its encoding.
    pub fn text<'a>(
        &mut self,
        channel: &mcap::Channel<'_>,
        data: &'a [u8],
    ) -> Result<Cow<'a, str>, TapeError> {
        match channel.message_encoding.as_str() {
            JSON => std::str::from_utf8(data)
                .map(Cow::Borrowed)
                .map_err(|e| undecodable(channel, &format!("a message is not utf-8: {e}"))),
            PROTOBUF => self.decoded(channel, data).map(|v| v.to_string().into()),
            _ => Err(undecodable(
                channel,
                "this reader reads json and protobuf only",
            )),
        }
    }

    /// The message as a JSON document.
    ///
    /// # Errors
    /// [`TapeError::Undecodable`], naming the channel and its encoding.
    pub fn document(
        &mut self,
        channel: &mcap::Channel<'_>,
        data: &[u8],
    ) -> Result<Value, TapeError> {
        if channel.message_encoding == PROTOBUF {
            return self.decoded(channel, data);
        }
        let text = self.text(channel, data)?;
        serde_json::from_str(&text)
            .map_err(|e| undecodable(channel, &format!("a message is not JSON: {e}")))
    }

    fn decoded(&mut self, channel: &mcap::Channel<'_>, data: &[u8]) -> Result<Value, TapeError> {
        let descriptor = self.descriptor(channel)?;
        let message = DynamicMessage::decode(descriptor, data)
            .map_err(|e| undecodable(channel, &format!("not its schema's message: {e}")))?;
        document_of(&message).map_err(|e| undecodable(channel, &e))
    }

    fn descriptor(&mut self, channel: &mcap::Channel<'_>) -> Result<MessageDescriptor, TapeError> {
        let schema = channel
            .schema
            .as_ref()
            .filter(|s| s.encoding == PROTOBUF)
            .ok_or_else(|| undecodable(channel, "the channel carries no protobuf schema"))?;
        let known = self
            .schemas
            .iter()
            .find(|(name, data, _)| *name == schema.name && data[..] == schema.data[..]);
        if let Some((_, _, descriptor)) = known {
            return Ok(descriptor.clone());
        }
        let descriptor = DescriptorPool::decode(schema.data.as_ref())
            .map_err(|e| undecodable(channel, &format!("its schema does not read: {e}")))?
            .get_message_by_name(&schema.name)
            .ok_or_else(|| undecodable(channel, "its schema does not describe its message"))?;
        self.schemas.push((
            schema.name.clone(),
            schema.data.to_vec(),
            descriptor.clone(),
        ));
        Ok(descriptor)
    }
}

fn undecodable(channel: &mcap::Channel<'_>, why: &str) -> TapeError {
    TapeError::Undecodable {
        topic: channel.topic.clone(),
        encoding: channel.message_encoding.clone(),
        why: why.to_owned(),
    }
}

fn document_of(message: &DynamicMessage) -> Result<Value, String> {
    match message.descriptor().full_name() {
        "google.protobuf.Struct" | "google.protobuf.ListValue" | "google.protobuf.Value" => {
            serde_json::to_value(message)
                .map(whole_numbers)
                .map_err(|e| e.to_string())
        }
        name => {
            let timestamp = name == "google.protobuf.Timestamp";
            let mut out = Map::new();
            for (field, value) in message.fields() {
                let key = match field.name() {
                    "seconds" if timestamp => "sec",
                    "nanos" if timestamp => "nsec",
                    other => other,
                };
                out.insert(key.to_owned(), value_of(value)?);
            }
            if timestamp {
                // A zero is left off the wire; the JSON topics write both.
                for key in ["sec", "nsec"] {
                    out.entry(key).or_insert_with(|| Value::from(0));
                }
            }
            Ok(Value::Object(out))
        }
    }
}

fn value_of(value: &Field) -> Result<Value, String> {
    Ok(match value {
        Field::Bool(v) => Value::from(*v),
        Field::I32(v) | Field::EnumNumber(v) => Value::from(*v),
        Field::I64(v) => Value::from(*v),
        Field::U32(v) => Value::from(*v),
        Field::U64(v) => Value::from(*v),
        Field::F32(v) => number(f64::from(*v))?,
        Field::F64(v) => number(*v)?,
        Field::String(v) => Value::from(v.as_str()),
        Field::Bytes(v) => Value::from(crate::base64(v)),
        Field::Message(m) => document_of(m)?,
        Field::List(list) => Value::Array(list.iter().map(value_of).collect::<Result<_, _>>()?),
        Field::Map(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let key = match k {
                        MapKey::String(s) => s.clone(),
                        MapKey::Bool(v) => v.to_string(),
                        MapKey::I32(v) => v.to_string(),
                        MapKey::I64(v) => v.to_string(),
                        MapKey::U32(v) => v.to_string(),
                        MapKey::U64(v) => v.to_string(),
                    };
                    Ok((key, value_of(v)?))
                })
                .collect::<Result<_, String>>()?,
        ),
    })
}

fn number(v: f64) -> Result<Value, String> {
    serde_json::Number::from_f64(v)
        .map(Value::Number)
        .ok_or_else(|| format!("{v} has no JSON form"))
}

fn whole_numbers(value: Value) -> Value {
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(f)
                if n.is_f64() && f.fract() == 0.0 && f.abs() <= EXACT && !is_negative_zero(f) =>
            {
                Value::from(f as i64)
            }
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(whole_numbers).collect()),
        Value::Object(o) => {
            Value::Object(o.into_iter().map(|(k, v)| (k, whole_numbers(v))).collect())
        }
        other => other,
    }
}

fn is_negative_zero(f: f64) -> bool {
    f == 0.0 && f.is_sign_negative()
}
