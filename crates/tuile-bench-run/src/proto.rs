// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A session's encoding: protobuf, each channel declaring its message and
//! embedding its schema as a `FileDescriptorSet`, as MCAP specifies it for
//! protobuf, so that a reader that has never seen this crate decodes a
//! session from the file alone.
//!
//! The viewer and the composer write their topics as JSON documents; a
//! session is written from them here, message by message, into the message
//! its topic has in `proto/`. **A field the message does not have is an
//! error**, never a field silently left out: a topic that grows is grown in
//! its `.proto` too. The open-ended topics (a step's whole state, an
//! observer's reading) are `google.protobuf.Struct`, whose numbers are
//! doubles.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use prost_reflect::prost::Message as _;
use prost_reflect::prost_types::{FileDescriptorProto, FileDescriptorSet};
use prost_reflect::{
    DescriptorPool, DynamicMessage, FileDescriptor, MessageDescriptor, ReflectMessage as _,
    SerializeOptions, Value as Field,
};
use serde_json::Value;

/// The `message_encoding` and the schema `encoding` of every channel written.
pub const ENCODING: &str = "protobuf";

/// The published schema of a video frame.
pub const VIDEO_MESSAGE: &str = "foxglove.CompressedVideo";
/// The published schema of a still picture.
pub const IMAGE_MESSAGE: &str = "foxglove.CompressedImage";
/// The message of a document whose shape is its writer's own.
pub const OPEN_MESSAGE: &str = "google.protobuf.Struct";

/// The message a topic is written as.
pub fn message_of(topic: &str) -> &'static str {
    match topic {
        "/camera" => "tuile.Camera",
        "/clock" => "tuile.Clock",
        "/budget/clock" => "tuile.BudgetClock",
        "/budget/need" => "tuile.BudgetNeed",
        "/budget/events" => "tuile.BudgetEvents",
        "/budget/decisions" => "tuile.BudgetDecisions",
        "/budget/draw" => "tuile.BudgetDraw",
        "/budget/frame" => "tuile.BudgetFrame",
        "/budget/dropped" => "tuile.BudgetDropped",
        "/budget/handover" => "tuile.BudgetHandover",
        "/fetch/done" => "tuile.FetchDone",
        "/fetch/cancels" => "tuile.FetchCancels",
        "/flight/segments" => "tuile.FlightSegments",
        "/flight/frame" => "tuile.FlightFrame",
        "/viewer/pace" => "tuile.ViewerPace",
        "/viewer/capture" => "tuile.ViewerCapture",
        "/viewer/frame" => "tuile.ViewerFrame",
        "/viewer/sky" => "tuile.ViewerSky",
        "/viewer/input" => "tuile.ViewerInput",
        "/viewer/uploads" => "tuile.ViewerUploads",
        "/viewer/notes" => "tuile.ViewerNote",
        "/viewer/progress" => "tuile.ViewerProgress",
        "/server/requests" => "tuile.ServerRequest",
        "/anomalies" => "tuile.Anomaly",
        "/video" => VIDEO_MESSAGE,
        "/frame" => IMAGE_MESSAGE,
        eye if eye.starts_with("/eye/") && eye.ends_with("/frame") => IMAGE_MESSAGE,
        _ => OPEN_MESSAGE,
    }
}

fn pool() -> Result<&'static DescriptorPool, String> {
    static POOL: OnceLock<Result<DescriptorPool, String>> = OnceLock::new();
    POOL.get_or_init(|| {
        let set: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/session.fds"));
        DescriptorPool::decode(set).map_err(|e| format!("the session's schemas: {e}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// The descriptor of the message `name`.
pub fn descriptor(name: &str) -> Result<MessageDescriptor, String> {
    pool()?
        .get_message_by_name(name)
        .ok_or_else(|| format!("no message {name} among the session's schemas"))
}

/// `file` and everything it imports, each after what it imports.
fn with_imports(
    file: FileDescriptor,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<FileDescriptorProto>,
) {
    if !seen.insert(file.name().to_owned()) {
        return;
    }
    for import in file.dependencies() {
        with_imports(import, seen, out);
    }
    out.push(file.file_descriptor_proto().clone());
}

/// The data of the schema record of `name`: the `FileDescriptorSet` of its
/// file and of all that file imports.
pub fn schema(name: &str) -> Result<Vec<u8>, String> {
    let mut file = Vec::new();
    with_imports(
        descriptor(name)?.parent_file(),
        &mut BTreeSet::new(),
        &mut file,
    );
    Ok(FileDescriptorSet { file }.encode_to_vec())
}

/// A `{"sec": …, "nsec": …}` timestamp, as the JSON topics write one.
fn timestamp(value: &Value) -> Option<Field> {
    let (sec, nsec) = (value.get("sec")?.as_i64()?, value.get("nsec")?.as_i64()?);
    let mut stamp = DynamicMessage::new(descriptor("google.protobuf.Timestamp").ok()?);
    stamp.set_field_by_name("seconds", Field::I64(sec));
    stamp.set_field_by_name("nanos", Field::I32(i32::try_from(nsec).ok()?));
    Some(Field::Message(stamp))
}

/// One JSON document as the message `name`. A picture's `data` is read from
/// its base64, which is how a JSON topic holds bytes.
pub fn encode(name: &str, json: &[u8]) -> Result<Vec<u8>, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("not a {name}: {e}");
    let descriptor = descriptor(name)?;
    let mut de = serde_json::Deserializer::from_slice(json);
    let message = if name == VIDEO_MESSAGE || name == IMAGE_MESSAGE {
        let mut value: Value = serde_json::from_slice(json).map_err(|e| wrong(&e))?;
        let stamp = value.as_object_mut().and_then(|o| o.remove("timestamp"));
        let mut message = DynamicMessage::deserialize(descriptor, value).map_err(|e| wrong(&e))?;
        if let Some(stamp) = stamp {
            let stamp = timestamp(&stamp).ok_or_else(|| wrong(&"its timestamp"))?;
            message.set_field_by_name("timestamp", stamp);
        }
        message
    } else {
        let message = DynamicMessage::deserialize(descriptor, &mut de).map_err(|e| wrong(&e))?;
        de.end().map_err(|e| wrong(&e))?;
        message
    };
    Ok(message.encode_to_vec())
}

/// A protobuf message of `name` as the JSON document it was written from:
/// the original field names, numbers as numbers, absent fields absent.
pub fn decode(name: &str, data: &[u8]) -> Result<Value, String> {
    let message = DynamicMessage::decode(descriptor(name)?, data)
        .map_err(|e| format!("not a {name}: {e}"))?;
    let options = SerializeOptions::new()
        .use_proto_field_name(true)
        .stringify_64_bit_integers(false)
        .skip_default_fields(true);
    debug_assert_eq!(message.descriptor().full_name(), name);
    message
        .serialize_with_options(serde_json::value::Serializer, &options)
        .map_err(|e| format!("{name}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A zero and an absent field stay apart, and every number comes back to
    /// the bit.
    #[test]
    fn a_document_comes_back_as_it_was_written() {
        let document = json!({
            "version": 1,
            "frame": 0,
            "step": 9_007_199_254_740_993u64,
            "now_us": 12,
            "tiles": [{
                "tile": "00000000000000a1",
                "level": 0,
                "present": false,
                "distance_m": 0.1,
                "drapes": [{"layer": 0, "max_level": 7}],
            }],
        });
        let bytes = encode("tuile.BudgetNeed", document.to_string().as_bytes()).expect("encodes");
        assert_eq!(decode("tuile.BudgetNeed", &bytes), Ok(document));
    }

    /// A field the schema lacks is said, never dropped.
    #[test]
    fn a_field_the_message_does_not_have_is_refused() {
        let err = encode("tuile.Camera", br#"{"fovy":1.0,"roll":2.0}"#).expect_err("refused");
        assert!(err.contains("roll"), "{err}");
    }

    /// Every topic's message is among the schemas, and its schema record
    /// stands alone.
    #[test]
    fn each_schema_holds_its_imports() {
        for topic in ["/video", "/frame", "/state", "/viewer/sky", "/camera"] {
            let name = message_of(topic);
            let set = schema(name).expect("a set");
            let pool = DescriptorPool::decode(set.as_slice()).expect("stands alone");
            assert!(pool.get_message_by_name(name).is_some(), "{topic}");
        }
    }

    /// A still picture written as JSON, its bytes in base64, becomes bytes.
    #[test]
    fn a_json_picture_becomes_bytes() {
        let bytes = encode(
            IMAGE_MESSAGE,
            br#"{"timestamp":{"sec":1,"nsec":5},"frame_id":"globe","format":"png","data":"aGk="}"#,
        )
        .expect("encodes");
        let message = DynamicMessage::decode(descriptor(IMAGE_MESSAGE).expect("d"), &bytes[..])
            .expect("decodes");
        let data = message.get_field_by_name("data").expect("data");
        assert_eq!(data.as_bytes().map(|b| b.as_ref()), Some(&b"hi"[..]));
    }
}
