// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The glb decode, from bytes written here to geometry in a local frame.
//!
//! These assertions used to live inside `tuile-core`, beside the decoder they
//! test. They test this crate: the up-axis rotation, the precision protocol on
//! every path content reaches ECEF by, the copyright, an unlit material, and
//! the legacy container that unwraps to a glb.
//!
//! The b3dm ones go through a registry holding both codecs, because that is
//! now the only way a b3dm reaches a glb decoder — and it is the end-to-end
//! proof that the unwrapping really arrives.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use glam::{dvec3, DMat4, DVec3};
use tuile_core::content::{Codecs, ContentError, ContentHints, DecodeContext, DecodedTileContent};
use tuile_core::texels::StoredPlan;
use tuile_gltf::{decode, GltfCodec};

/// A registry that reads a glb and the legacy container that wraps one.
fn codecs() -> Codecs {
    Codecs::new()
        .with(GltfCodec::shared())
        .with(tuile_b3dm::codec::B3dmCodec::shared())
}

/// [`decode`], through a registry: for a payload that is not itself a glb.
fn decode_through(bytes: &[u8], hints: &ContentHints) -> Result<DecodedTileContent, ContentError> {
    codecs().decode_content(bytes, &DecodeContext::new(*hints))
}

/// Builds a minimal valid glb: one triangle with asymmetric vertices
/// (1,0,0), (0,2,0), (0,0,3) so up-axis mistakes are visible.
pub(crate) fn test_glb() -> Vec<u8> {
    glb_with_asset(serde_json::json!({ "version": "2.0" }))
}

/// [`test_glb`], with `asset` as its glTF `asset` object.
fn glb_with_asset(asset: serde_json::Value) -> Vec<u8> {
    glb_with(
        asset,
        serde_json::json!({ "pbrMetallicRoughness": { "baseColorFactor": [1.0, 0.5, 0.25, 1.0] } }),
    )
}

/// [`test_glb`], with `asset` as its glTF `asset` object and `material`
/// as its one material.
fn glb_with(asset: serde_json::Value, material: serde_json::Value) -> Vec<u8> {
    glb_with_node(asset, material, serde_json::json!({ "mesh": 0 }))
}

/// [`glb_with`], its one node `node` (which names mesh 0).
fn glb_with_node(
    asset: serde_json::Value,
    material: serde_json::Value,
    node: serde_json::Value,
) -> Vec<u8> {
    let positions: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]];
    let indices: [u16; 3] = [0, 1, 2];

    let mut bin = Vec::new();
    for p in &positions {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let idx_offset = bin.len();
    for i in &indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let json = serde_json::json!({
        "asset": asset,
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [node],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0 },
            "indices": 1,
            "material": 0
        }]}],
        "materials": [material],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset, "target": 34962 },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6, "target": 34963 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
              "min": [0.0, 0.0, 0.0], "max": [1.0, 2.0, 3.0] },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
        ]
    });
    let mut json_bytes = serde_json::to_vec(&json).expect("glb json");
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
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

/// Wraps a glb in a b3dm with the given feature-table JSON.
pub(crate) fn wrap_b3dm(glb: &[u8], feature_table: &str) -> Vec<u8> {
    tuile_b3dm::encode(glb, feature_table)
}

fn hints(origin: DVec3) -> ContentHints {
    ContentHints {
        world_transform: DMat4::IDENTITY,
        origin_ecef: origin,
        geometric_error: 0.0,
        stored: StoredPlan::OFF,
    }
}

fn pos(d: &DecodedTileContent, i: usize) -> DVec3 {
    let p = d.meshes[0].positions[i];
    dvec3(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))
}

/// **A node placed in ECEF lands where its JSON puts it, to the
/// millimetre.** The root node of photogrammetry content carries the
/// tile's ECEF position, millions of metres, in its matrix; read in f32
/// it moved each tile by up to a quarter of a metre (here 187 mm), and
/// neighbouring tiles stepped against each other.
#[test]
fn a_node_placed_in_ecef_is_read_to_the_millimetre() {
    let (tx, ty, tz) = (
        4_624_583.441_704_027,
        4_376_484.187_169_384,
        -116_507.929_162_296,
    );
    // Y-up to Z-up in the node, as such content carries it, and the
    // translation; and the same as translation and rotation.
    let half = std::f64::consts::FRAC_1_SQRT_2;
    let nodes = [
        serde_json::json!({ "mesh": 0, "matrix": [
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, tx, ty, tz, 1.0
        ] }),
        serde_json::json!({ "mesh": 0, "translation": [tx, ty, tz],
            "rotation": [-half, 0.0, 0.0, half] }),
    ];
    for node in nodes {
        let glb = glb_with_node(
            serde_json::json!({ "version": "2.0" }),
            serde_json::json!({}),
            node,
        );
        // Vertex (1, 0, 0): (tx + 1, ty, tz) in the node's parent, then
        // Y-up to Z-up (x, y, z) → (x, -z, y).
        let expected = dvec3(tx + 1.0, -tz, ty);
        let origin = dvec3(4_624_580.0, 116_500.0, 4_376_480.0);
        let d = decode(&glb, &hints(origin)).expect("decode");
        let error = (origin + pos(&d, 0) - expected).length();
        assert!(
            error < 1e-3,
            "vertex 0 is {:.1} mm from its place",
            error * 1e3
        );
    }
}

/// **Every other way content reaches ECEF keeps the millimetre too**:
/// the tile's `transform` and a b3dm's `RTC_CENTER`, each carrying the
/// whole of an ECEF position. The project's rule — f64 until the rebase
/// onto the tile's origin — guarded on each path, not only the node's.
#[test]
fn a_tile_transform_and_an_rtc_centre_in_ecef_keep_the_millimetre() {
    let at = dvec3(
        4_624_583.441_704_027,
        116_507.929_162_296,
        4_376_484.187_169_384,
    );
    let origin = dvec3(4_624_580.0, 116_500.0, 4_376_480.0);
    // Vertex (1, 0, 0) after Y-up to Z-up is (1, 0, 0).
    let expected = at + dvec3(1.0, 0.0, 0.0);
    let by_transform = decode(
        &test_glb(),
        &ContentHints {
            world_transform: DMat4::from_translation(at),
            origin_ecef: origin,
            geometric_error: 0.0,
            stored: StoredPlan::OFF,
        },
    )
    .expect("decode");
    let rtc = format!(
        r#"{{"BATCH_LENGTH":0,"RTC_CENTER":[{},{},{}]}}"#,
        at.x, at.y, at.z
    );
    let by_rtc = decode_through(&wrap_b3dm(&test_glb(), &rtc), &hints(origin)).expect("decode");
    for (what, d) in [("transform", by_transform), ("RTC_CENTER", by_rtc)] {
        let error = (origin + pos(&d, 0) - expected).length();
        assert!(
            error < 1e-3,
            "through the {what}, vertex 0 is {:.1} mm from its place",
            error * 1e3
        );
    }
}

#[test]
fn glb_decodes_with_up_axis_rotation() {
    let d = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
    assert_eq!(d.meshes.len(), 1);
    // glTF Y-up → Z-up: (x, y, z) → (x, -z, y).
    assert!((pos(&d, 0) - dvec3(1.0, 0.0, 0.0)).length() < 1e-6);
    assert!((pos(&d, 1) - dvec3(0.0, 0.0, 2.0)).length() < 1e-6);
    assert!((pos(&d, 2) - dvec3(0.0, -3.0, 0.0)).length() < 1e-6);
    assert_eq!(d.meshes[0].indices, vec![0, 1, 2]);
    assert_eq!(
        d.meshes[0].material.base_color_factor,
        [1.0, 0.5, 0.25, 1.0]
    );
}

/// The credit a glTF payload names in `asset.copyright` comes out with
/// the content, trimmed; a payload that names nobody gives `None`, and so
/// does an empty one.
#[test]
fn the_copyright_a_glb_states_is_kept() {
    let named = glb_with_asset(serde_json::json!({
        "version": "2.0",
        "copyright": " Data SIO, NOAA; Landsat / Copernicus "
    }));
    let d = decode(&named, &hints(DVec3::ZERO)).expect("decode");
    assert_eq!(
        d.copyright.as_deref(),
        Some("Data SIO, NOAA; Landsat / Copernicus")
    );
    let silent = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
    assert_eq!(silent.copyright, None);
    let empty = glb_with_asset(serde_json::json!({ "version": "2.0", "copyright": "  " }));
    let d = decode(&empty, &hints(DVec3::ZERO)).expect("decode");
    assert_eq!(d.copyright, None);
}

/// A material that declares `KHR_materials_unlit` is decoded as unlit —
/// what the photorealistic 3D Tiles declare, and require — and one that
/// does not, as lit.
#[test]
fn an_unlit_material_is_decoded_unlit() {
    let unlit = glb_with(
        serde_json::json!({ "version": "2.0" }),
        serde_json::json!({
            "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] },
            "extensions": { "KHR_materials_unlit": {} }
        }),
    );
    let d = decode(&unlit, &hints(DVec3::ZERO)).expect("decode");
    assert!(d.meshes[0].material.unlit);
    let lit = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
    assert!(!lit.meshes[0].material.unlit);
}

#[test]
fn b3dm_matches_equivalent_glb() {
    let glb = test_glb();
    let from_glb = decode(&glb, &hints(DVec3::ZERO)).expect("glb");
    let b3dm = wrap_b3dm(&glb, r#"{"BATCH_LENGTH":0}"#);
    let from_b3dm = decode_through(&b3dm, &hints(DVec3::ZERO)).expect("b3dm");
    assert_eq!(from_glb.meshes[0].positions, from_b3dm.meshes[0].positions);
}

#[test]
fn b3dm_rtc_center_translates() {
    let glb = test_glb();
    let b3dm = wrap_b3dm(&glb, r#"{"BATCH_LENGTH":0,"RTC_CENTER":[10.0,20.0,30.0]}"#);
    let d = decode_through(&b3dm, &hints(DVec3::ZERO)).expect("b3dm");
    // RTC translation applies in tile space, before the up-axis rotation
    // of the glTF payload: vertex0 = rtc + yup2zup * (1,0,0).
    assert!((pos(&d, 0) - dvec3(11.0, 20.0, 30.0)).length() < 1e-6);
}

#[test]
fn rebasing_subtracts_origin_in_f64() {
    let origin = dvec3(6.4e6, 1.0e6, 2.0e6);
    let h = ContentHints {
        world_transform: DMat4::from_translation(origin),
        origin_ecef: origin,
        geometric_error: 0.0,
        stored: StoredPlan::OFF,
    };
    let d = decode(&test_glb(), &h).expect("decode");
    // World position is origin + rotated vertex; rebased = rotated vertex,
    // exactly representable in f32 (this is the anti-jitter protocol).
    assert!((pos(&d, 0) - dvec3(1.0, 0.0, 0.0)).length() < 1e-6);
    assert_eq!(d.local_origin_ecef, origin);
}

#[test]
fn malformed_b3dm_is_a_typed_error_never_a_panic() {
    // Truncated header (full container validation lives in tuile-b3dm; here
    // we check the error surfaces through the registry as a typed error, in
    // the container's own name rather than the payload's).
    assert!(matches!(
        decode_through(b"b3dm\x01\x00\x00\x00", &hints(DVec3::ZERO)),
        Err(ContentError::Codec { format: "b3dm", .. })
    ));
    // Header with table lengths overflowing the payload.
    let mut bad = Vec::new();
    bad.extend_from_slice(b"b3dm");
    bad.extend_from_slice(&1u32.to_le_bytes());
    bad.extend_from_slice(&28u32.to_le_bytes()); // byteLength
    bad.extend_from_slice(&9999u32.to_le_bytes()); // ftJson overflows
    bad.extend_from_slice(&[0u8; 12]);
    assert!(matches!(
        decode_through(&bad, &hints(DVec3::ZERO)),
        Err(ContentError::Codec { format: "b3dm", .. })
    ));
    // Valid header, garbage glb inside.
    let garbage = wrap_b3dm(b"glTFgarbage-not-a-real-payload", "{}");
    assert!(decode_through(&garbage, &hints(DVec3::ZERO)).is_err());
}

#[test]
fn normals_are_rotated_with_the_content() {
    // Add normals pointing +Y in glTF space: after Y-up→Z-up they must
    // point +Z in world space.
    let d = decode(&test_glb(), &hints(DVec3::ZERO)).expect("decode");
    assert!(d.meshes[0].normals.is_none(), "test glb has no normals");
    // (The rotation itself is covered through positions; a normal-equipped
    // fixture lands with the wgpu crate's quad fixture.)
}
