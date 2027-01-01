// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The committed JSON Schema is the one the types emit.
//!
//! When the types change, write the new schema with
//! `TUILE_SCENE_WRITE_SCHEMA=1 cargo test -p tuile-scene --test integration -- schema::`
//! and commit it with them.

#![allow(clippy::unwrap_used, clippy::panic)]

use serde_json::Value;

const COMMITTED: &str = include_str!("../schema/scene.schema.json");

#[test]
fn the_committed_schema_is_the_emitted_one() {
    let emitted = tuile_scene::schema::json_schema_text();
    if std::env::var_os("TUILE_SCENE_WRITE_SCHEMA").is_some() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tuile-scene/schema/scene.schema.json"
        );
        std::fs::write(path, &emitted).unwrap();
        return;
    }
    if emitted != COMMITTED {
        // The whole of it, between markers, so that it can be taken from a
        // log as well as written by the variable above.
        println!("----- BEGIN EMITTED SCHEMA -----\n{emitted}----- END EMITTED SCHEMA -----");
        panic!(
            "schema/scene.schema.json is not what the types emit: \
             TUILE_SCENE_WRITE_SCHEMA=1 cargo test -p tuile-scene --test integration -- schema::"
        );
    }
}

/// Every map of the schema refuses keys it does not name, and nothing in
/// it admits null: the schema refuses what the model refuses, as far as a
/// shape can say.
#[test]
fn the_schema_is_closed_and_has_no_null() {
    fn walk(value: &Value, at: &str) {
        match value {
            Value::Object(entries) => {
                if entries.get("type").and_then(Value::as_str) == Some("object")
                    && entries.contains_key("properties")
                {
                    assert_eq!(
                        entries.get("additionalProperties"),
                        Some(&Value::Bool(false)),
                        "{at} admits unknown keys"
                    );
                }
                assert_ne!(
                    entries.get("type").and_then(Value::as_str),
                    Some("null"),
                    "{at}"
                );
                if let Some(Value::Array(types)) = entries.get("type") {
                    assert!(!types.contains(&Value::from("null")), "{at}");
                }
                for (key, item) in entries {
                    walk(item, &format!("{at}/{key}"));
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    walk(item, &format!("{at}/{i}"));
                }
            }
            _ => {}
        }
    }
    walk(&tuile_scene::schema::json_schema(), "");
}

/// The schema names the root's parts and requires the version.
#[test]
fn the_schema_names_the_parts() {
    let schema = tuile_scene::schema::json_schema();
    let properties = schema["properties"].as_object().unwrap();
    let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "atmosphere",
            "authoring",
            "camera",
            "define",
            "ground",
            "layers",
            "look",
            "picture",
            "scene",
            "sky",
            "time"
        ]
    );
    assert_eq!(schema["required"], serde_json::json!(["scene"]));
}
