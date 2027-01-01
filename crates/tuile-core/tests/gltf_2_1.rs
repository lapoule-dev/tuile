// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A glTF 2.1 asset does not take a tile down.
//!
//! glTF 2.1 widens what a well-formed asset may say. An attribute may be
//! quantized, so one semantic no longer implies one component type; the
//! specification adds five component types and leaves the door open for a
//! "Custom Component Type"; and `mode`, `type` and `mimeType` each gained the
//! same escape hatch. None of it is a malformed file.
//!
//! The decode reads a tile's bytes with glTF validation switched off, because
//! 3D Tiles content routinely carries attributes the strict validator
//! rejects. That leaves these tests as the only thing standing between a
//! stranger's bytes and a panic in the middle of a frame. **Every case here
//! must end in a decoded tile or a typed [`ContentError`] — never a panic**,
//! and a panic is what each of them met before the glTF reader was fixed.
//!
//! What a case asserts beyond "it did not panic" is only what will stay true:
//! that geometry the decode *can* read is still there. Whether a quantized
//! attribute is *decoded* is a separate question, asserted where that lands.

use glam::{DMat4, DVec3};
use tuile_core::content::{decode, ContentHints};
use tuile_core::texels::StoredPlan;

/// Three vertices and the triangle over them, as glTF writes them.
const POSITIONS: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]];
const INDICES: [u16; 3] = [0, 1, 2];

fn hints() -> ContentHints {
    ContentHints {
        world_transform: DMat4::IDENTITY,
        origin_ecef: DVec3::ZERO,
        geometric_error: 0.0,
        stored: StoredPlan::OFF,
    }
}

/// Packs `json` and `bin` into a version-2 glb container.
fn glb(json: &serde_json::Value, bin: &[u8]) -> Vec<u8> {
    let mut json_bytes = serde_json::to_vec(json).expect("glb json");
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let mut bin = bin.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    glb
}

/// The bytes of the triangle: f32 positions, then u16 indices. Returns the
/// buffer and the offset the indices start at.
fn triangle_bin() -> (Vec<u8>, usize) {
    let mut bin = Vec::new();
    for c in POSITIONS.iter().flatten() {
        bin.extend_from_slice(&c.to_le_bytes());
    }
    let idx_offset = bin.len();
    for i in &INDICES {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    (bin, idx_offset)
}

/// One triangle whose `TEXCOORD_0` is held in `uv_component_type`, with
/// `uv_bytes` appended after the indices. `mode` goes on the primitive as it
/// is given.
fn triangle_with(
    asset: serde_json::Value,
    mode: serde_json::Value,
    uv: Option<(u32, &[u8])>,
) -> Vec<u8> {
    let (mut bin, idx_offset) = triangle_bin();
    let mut attributes = serde_json::json!({ "POSITION": 0 });
    let mut accessors = serde_json::json!([
        { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
        { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
    ]);
    let mut views = serde_json::json!([
        { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
        { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
    ]);

    if let Some((component_type, bytes)) = uv {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let uv_offset = bin.len();
        bin.extend_from_slice(bytes);
        attributes["TEXCOORD_0"] = serde_json::json!(2);
        views
            .as_array_mut()
            .expect("views")
            .push(serde_json::json!({
                "buffer": 0, "byteOffset": uv_offset, "byteLength": bytes.len()
            }));
        accessors
            .as_array_mut()
            .expect("accessors")
            .push(serde_json::json!({
                "bufferView": 2, "componentType": component_type, "count": 3,
                "type": "VEC2", "normalized": true
            }));
    }

    let json = serde_json::json!({
        "asset": asset,
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": attributes,
            "indices": 1,
            "mode": mode,
        }]}],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": views,
        "accessors": accessors,
    });
    glb(&json, &bin)
}

fn asset_2_1() -> serde_json::Value {
    serde_json::json!({ "version": "2.1", "minVersion": "2.1" })
}

/// A `TEXCOORD_0` of `snorm16` — core in glTF 2.1 — is not a reason to lose
/// the triangle it belongs to.
///
/// Before: the glTF reader matched the component type against the three it
/// knew for texture coordinates and fell into `unreachable!()`. 5122 is a
/// perfectly ordinary glTF 2.0 code, so this needed no new component type to
/// reach — only a producer that quantizes.
#[test]
fn a_quantized_uv_set_does_not_take_the_tile_down() {
    let uv: Vec<u8> = [0i16, 0, 32767, 0, 0, 32767]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let bytes = triangle_with(asset_2_1(), serde_json::json!(4), Some((5122, &uv)));

    let content = decode(&bytes, &hints()).expect("a quantized UV set is not a refusal");
    assert_eq!(
        content.meshes.len(),
        1,
        "the triangle is drawn whatever its UV set is held in"
    );
    assert_eq!(content.meshes[0].positions.len(), 3);
}

/// An `unorm8` `TEXCOORD_0`, the other quantization a producer reaches for.
#[test]
fn a_byte_quantized_uv_set_does_not_take_the_tile_down() {
    let uv: Vec<u8> = vec![0, 0, 255, 0, 0, 255];
    let bytes = triangle_with(asset_2_1(), serde_json::json!(4), Some((5121, &uv)));

    let content = decode(&bytes, &hints()).expect("a quantized UV set is not a refusal");
    assert_eq!(content.meshes.len(), 1);
}

/// A topology this crate does not know is skipped, not fatal.
///
/// glTF 2.1 allows a "Custom Topology Type": any integer. Before, reading
/// `mode` unwrapped a `Checked::Invalid` and panicked, so a single unknown
/// integer in a stranger's tile brought the process down.
#[test]
fn an_unknown_topology_is_skipped_not_fatal() {
    let bytes = triangle_with(asset_2_1(), serde_json::json!(99), None);

    let content = decode(&bytes, &hints()).expect("an unknown topology is not a refusal");
    assert!(
        content.meshes.is_empty(),
        "a primitive whose topology we cannot draw gives no mesh"
    );
}

/// A component type outside the specification is reported, not read as
/// though it were something else.
///
/// 5133 is undefined by glTF 2.1 — the draft defines 5120-5126, 5130, 5131,
/// 5134 and 5135 and leaves the rest to extensions. The accessor cannot be
/// read, so the primitive gives nothing; what matters is that eight bytes of
/// it are not reinterpreted as three floats.
#[test]
fn an_undefined_component_type_is_not_reinterpreted() {
    let (bin, idx_offset) = triangle_bin();
    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0 },
            "indices": 1,
        }]}],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5133, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    let bytes = glb(&json, &bin);

    let content = decode(&bytes, &hints()).expect("an unknown component type is not a refusal");
    assert!(
        content.meshes.is_empty(),
        "an accessor we cannot read gives no geometry, rather than nonsense"
    );
}

/// An image held in a buffer view without the media type the specification
/// then requires is a refused texture, not a panic.
///
/// The decode reads images itself, but it asks the glTF reader where each one
/// lives, and that answer used to unwrap the media type.
#[test]
fn an_image_without_its_media_type_is_refused_not_fatal() {
    let (bin, idx_offset) = triangle_bin();
    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0 },
            "indices": 1,
            "material": 0,
        }]}],
        "materials": [{
            "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } }
        }],
        "textures": [{ "source": 0 }],
        // `mimeType` is required beside a `bufferView`; it is absent here.
        "images": [{ "bufferView": 1 }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    let bytes = glb(&json, &bin);

    let content = decode(&bytes, &hints()).expect("an unreadable image is not a refusal");
    assert_eq!(
        content.meshes.len(),
        1,
        "the tile is drawn with the stand-in rather than refused"
    );
}
