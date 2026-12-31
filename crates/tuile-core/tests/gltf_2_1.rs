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
use image::ImageEncoder;
use tuile_core::content::{decode, ContentHints, ExternalFiles};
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

/// A triangle whose `POSITION` is quantized decodes to the same geometry as
/// its `float32` twin, within the quantization step.
///
/// This is the one that matters most: glTF 2.1 promotes mesh quantization
/// into the core, so quantized positions stop being an extension a producer
/// opts into and become ordinary content. Before, the glTF reader handed back
/// no positions at all for them and the primitive was dropped — ground that
/// was simply missing.
///
/// The assertion is an interval, not a fixed picture: `snorm16` holds a
/// value to one part in 32767, so each component may land that far from the
/// `float32` original and no further.
#[test]
fn a_quantized_position_decodes_like_its_float_twin() {
    // Inside [-1, 1], so `snorm16` can hold it.
    const UNIT: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    let mut float_bin = Vec::new();
    for c in UNIT.iter().flatten() {
        float_bin.extend_from_slice(&c.to_le_bytes());
    }
    let mut quantized_bin = Vec::new();
    for c in UNIT.iter().flatten() {
        let q = (c * 32767.0).round() as i16;
        quantized_bin.extend_from_slice(&q.to_le_bytes());
    }

    let built = |positions: &[u8], component_type: u32, normalized: bool| {
        let mut bin = positions.to_vec();
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let idx_offset = bin.len();
        for i in &INDICES {
            bin.extend_from_slice(&i.to_le_bytes());
        }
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
                { "bufferView": 0, "componentType": component_type, "count": 3,
                  "type": "VEC3", "normalized": normalized },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
            ],
        });
        glb(&json, &bin)
    };

    let float = decode(&built(&float_bin, 5126, false), &hints()).expect("the float twin decodes");
    let quantized =
        decode(&built(&quantized_bin, 5122, true), &hints()).expect("the quantized one decodes");

    assert_eq!(float.meshes.len(), 1, "the float twin draws one mesh");
    assert_eq!(
        quantized.meshes.len(),
        1,
        "a quantized POSITION draws, where it used to be dropped"
    );

    let want = &float.meshes[0].positions;
    let got = &quantized.meshes[0].positions;
    assert_eq!(got.len(), want.len());
    // One part in 32767 of the range, with room for the rounding on the way in
    // and the f32 arithmetic on the way out.
    let step = 2.0 / 32767.0;
    for (w, g) in want.iter().zip(got) {
        for (w, g) in w.iter().zip(g) {
            assert!(
                (w - g).abs() <= step,
                "a quantized component landed {} from its float twin, more than the \
                 quantization step {step}",
                (w - g).abs()
            );
        }
    }
}

/// A quantized `TEXCOORD_0` is now read, not merely survived.
///
/// The earlier case asserts only that such a tile is still drawn; this one
/// asserts the UV set arrives.
#[test]
fn a_quantized_uv_set_is_read() {
    let uv: Vec<u8> = [0i16, 0, 32767, 0, 0, 32767]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let bytes = triangle_with(asset_2_1(), serde_json::json!(4), Some((5122, &uv)));

    let content = decode(&bytes, &hints()).expect("a quantized UV set is not a refusal");
    let uvs = content.meshes[0]
        .uvs
        .as_ref()
        .expect("a quantized UV set is read, not dropped");
    assert_eq!(uvs.len(), 3);
    let step = 2.0 / 32767.0;
    for (got, want) in uvs.iter().zip([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]) {
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() <= step, "{g} is not {w} within {step}");
        }
    }
}

/// Two triangles under two nodes, one of which `visible` marks.
fn two_nodes(asset: serde_json::Value, second_visible: bool) -> Vec<u8> {
    let (bin, idx_offset) = triangle_bin();
    let json = serde_json::json!({
        "asset": asset,
        "scene": 0,
        "scenes": [{ "nodes": [0, 1] }],
        "nodes": [
            { "mesh": 0 },
            { "mesh": 0, "visible": second_visible,
              "translation": [10.0, 0.0, 0.0] },
        ],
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
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    glb(&json, &bin)
}

/// An invisible node is not drawn — but only once the asset asks for 2.1.
///
/// `visible` is the one promoted feature that can *remove* coverage, and a
/// hole in the ground is indistinguishable from a rendering fault. So it is
/// gated strictly on `asset.minVersion`, unlike the encodings (quantization,
/// WebP, texture-coordinate gaps), which can only turn missing ground into
/// drawn ground and are read whatever the asset declares.
///
/// A glTF 2.0 file that carries a stray `visible: false` — from a producer
/// that wrote the `KHR_node_visibility` property into the wrong place, say —
/// therefore still draws, exactly as it does today.
#[test]
fn an_invisible_node_is_not_drawn_once_the_asset_asks_for_2_1() {
    let both = decode(&two_nodes(asset_2_1(), true), &hints()).expect("decodes");
    assert_eq!(both.meshes.len(), 2, "two visible nodes draw two meshes");

    let hidden = decode(&two_nodes(asset_2_1(), false), &hints()).expect("decodes");
    assert_eq!(
        hidden.meshes.len(),
        1,
        "the invisible node is not drawn, the other still is"
    );

    // The same file without `minVersion`: 2.1 is not asked for, so the
    // promoted property means nothing and nothing disappears.
    let ungated = decode(
        &two_nodes(serde_json::json!({ "version": "2.0" }), false),
        &hints(),
    )
    .expect("decodes");
    assert_eq!(
        ungated.meshes.len(),
        2,
        "without minVersion, a stray `visible` takes no ground away"
    );

    // `version` alone is not `minVersion`: the promoted features gate on the
    // minimum, and an asset that only bumps `version` has not asked for them.
    let version_only = decode(
        &two_nodes(serde_json::json!({ "version": "2.1" }), false),
        &hints(),
    )
    .expect("decodes");
    assert_eq!(
        version_only.meshes.len(),
        2,
        "`version` alone does not turn on a promoted feature"
    );
}

/// Visibility is inherited: a child of an invisible node is not drawn either.
#[test]
fn visibility_is_inherited_by_the_subtree() {
    let (bin, idx_offset) = triangle_bin();
    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [
            { "visible": false, "children": [1] },
            { "mesh": 0 },
        ],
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
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    let content = decode(&glb(&json, &bin), &hints()).expect("decodes");
    assert!(
        content.meshes.is_empty(),
        "a visible child of an invisible parent is not drawn"
    );
}

/// The UV set read is the one the material asks for, not set 0.
///
/// glTF has always let a material name another set through `texCoord`, and
/// glTF 2.1 lets the indices have gaps, so set 0 need not exist at all. The
/// decode read set 0 regardless, which gave an untextured surface wherever a
/// producer used `TEXCOORD_1` — and, with a gap, no UVs at all.
#[test]
fn the_uv_set_read_is_the_one_the_material_asks_for() {
    // TEXCOORD_1 only: index 0 is absent, which 2.1 allows.
    let uv: Vec<u8> = [0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let (mut bin, idx_offset) = triangle_bin();
    let uv_offset = bin.len();
    bin.extend_from_slice(&uv);

    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0, "TEXCOORD_1": 2 },
            "indices": 1,
            "material": 0,
        }]}],
        // The texture has to be there. A material naming one the document
        // does not hold names no texture at all -- the crate answers `None`
        // rather than panicking, since the fork's dangling-index fix -- and
        // then there is no `texCoord` to read, which is not what this test is
        // about.
        "images": [{ "uri": "colour.png" }],
        "textures": [{ "source": 0 }],
        "materials": [{
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 1 },
            },
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
            { "buffer": 0, "byteOffset": uv_offset, "byteLength": uv.len() },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
            { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2" },
        ],
    });

    let content = decode(&glb(&json, &bin), &hints()).expect("decodes");
    let uvs = content.meshes[0]
        .uvs
        .as_ref()
        .expect("the set the material names is read, though it is not set 0");
    assert_eq!(uvs, &[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
}

/// A GLB version 3 container, built chunk by chunk.
///
/// Version 3 reorders the chunk header — `uint32 chunkType, uint32
/// chunkEncoding, uint64 chunkLength`, where version 2 writes length then
/// type — aligns to eight rather than four, and excludes the padding from
/// `chunkLength` rather than including it.
fn glb_v3(chunks: &[([u8; 4], u32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (ty, encoding, data) in chunks {
        body.extend_from_slice(ty);
        body.extend_from_slice(&encoding.to_le_bytes());
        body.extend_from_slice(&(data.len() as u64).to_le_bytes());
        body.extend_from_slice(data);
        while !body.len().is_multiple_of(8) {
            body.push(0);
        }
    }
    let mut glb = Vec::with_capacity(16 + body.len());
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&3u32.to_le_bytes());
    glb.extend_from_slice(&((16 + body.len()) as u64).to_le_bytes());
    glb.extend_from_slice(&body);
    glb
}

/// A tile in a version 3 container decodes.
///
/// The header is not version 2 with wider numbers: the chunk header is
/// reordered, so a reader that only widened the integers reads a length where
/// a type is. This is the case that catches that.
#[test]
fn a_version_3_container_decodes() {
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
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    let bytes = glb_v3(&[
        (*b"JSON", 0, serde_json::to_vec(&json).expect("json")),
        (*b"BIN\0", 0, bin),
    ]);

    let content = decode(&bytes, &hints()).expect("a version 3 container decodes");
    assert_eq!(content.meshes.len(), 1);
    assert_eq!(content.meshes[0].positions.len(), 3);
}

/// A chunk length no `usize` can hold is refused, not cast.
///
/// On wasm32 a `usize` is 32 bits, so any length above 4 GiB cannot be held
/// at all, and a cast would wrap `u64::MAX` to something small and plausible
/// — a slice read past its end, from a stranger's bytes.
#[test]
fn a_chunk_longer_than_the_file_is_refused_not_cast() {
    let json = serde_json::json!({ "asset": asset_2_1(), "scenes": [{}], "scene": 0 });
    let json_bytes = serde_json::to_vec(&json).expect("json");
    let mut glb = Vec::new();
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&3u32.to_le_bytes());
    glb.extend_from_slice(&((16 + 16 + json_bytes.len()) as u64).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&0u32.to_le_bytes());
    glb.extend_from_slice(&u64::MAX.to_le_bytes());
    glb.extend_from_slice(&json_bytes);

    assert!(
        decode(&glb, &hints()).is_err(),
        "a chunk that claims the whole address space is refused"
    );
}

/// A declared file length with its high bit set is refused.
///
/// glTF 2.1 requires the most significant bit of the `uint64` length to be 0,
/// which keeps it representable as a signed 64-bit integer everywhere.
#[test]
fn a_file_length_with_its_high_bit_set_is_refused() {
    // A scene, so that the refusal can only be about the length: a glb with
    // no scene is refused anyway, and the assertion could not tell which.
    let json = serde_json::to_vec(&serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{}],
    }))
    .expect("json");
    let mut glb = Vec::new();
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&3u32.to_le_bytes());
    glb.extend_from_slice(&(1u64 << 63).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&0u32.to_le_bytes());
    glb.extend_from_slice(&(json.len() as u64).to_le_bytes());
    glb.extend_from_slice(&json);

    assert!(decode(&glb, &hints()).is_err());
}

/// A buffer that names a `BIN` chunk other than the first one resolves to it.
///
/// A version 3 container may hold several, in any order. The buffer here
/// names chunk 2 — the second `BIN` — and the first holds bytes that would
/// decode to different positions, so reading the wrong one is visible rather
/// than merely untested.
#[test]
fn a_buffer_resolves_the_chunk_it_names() {
    let (wanted, idx_offset) = triangle_bin();
    // Same length, different positions: read the wrong chunk and the
    // assertion below fails rather than passing by luck.
    let mut decoy = Vec::new();
    for c in [9.0f32, 9.0, 9.0, 9.0, 9.0, 9.0, 9.0, 9.0, 9.0] {
        decoy.extend_from_slice(&c.to_le_bytes());
    }
    decoy.extend_from_slice(&[0u8; 6]);

    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0 },
            "indices": 1,
        }]}],
        "buffers": [{ "byteLength": wanted.len(), "chunk": 2 }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    let bytes = glb_v3(&[
        (*b"JSON", 0, serde_json::to_vec(&json).expect("json")),
        (*b"BIN\0", 0, decoy),
        (*b"BIN\0", 0, wanted),
    ]);

    let content = decode(&bytes, &hints()).expect("decodes");
    assert_eq!(content.meshes.len(), 1);
    let xs: Vec<f32> = content.meshes[0].positions.iter().map(|p| p[0]).collect();
    assert!(
        xs.iter().all(|x| *x < 5.0),
        "the buffer read chunk 2, not the decoy in chunk 1: {xs:?}"
    );
}

/// An asset holding one node that stands in for the glTF in `uri`, beside one
/// node of its own that draws the triangle.
fn asset_referring_to(uri: &str) -> Vec<u8> {
    let (bin, idx_offset) = triangle_bin();
    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0, 1] }],
        "nodes": [
            { "mesh": 0 },
            { "externalAsset": 0, "translation": [10.0, 0.0, 0.0] },
        ],
        "files": [{ "uri": uri, "mimeType": "model/gltf-binary" }],
        "externalAssets": [{ "file": 0 }],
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
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    glb(&json, &bin)
}

const BASE: &str = "https://tiles.test/t/0/content.glb";

fn externals(pairs: &[(&str, Vec<u8>)]) -> ExternalFiles {
    pairs
        .iter()
        .map(|(uri, bytes)| (uri.to_string(), bytes.clone()))
        .collect()
}

fn decode_at(
    bytes: &[u8],
    base: &str,
    files: &ExternalFiles,
) -> tuile_core::content::DecodedTileContent {
    let url = url::Url::parse(base).expect("base url");
    tuile_core::content::decode_with_externals(
        bytes,
        &hints(),
        tuile_core::content::Externals {
            base: Some(&url),
            files,
        },
    )
    .expect("the asset decodes")
    .0
}

/// A node that stands in for a glTF held in another file draws that file's
/// scene, underneath the node's own transform.
#[test]
fn an_external_asset_is_drawn_where_its_node_puts_it() {
    let files = externals(&[(
        "https://tiles.test/t/0/sub.glb",
        triangle_with(asset_2_1(), serde_json::json!(4), None),
    )]);
    let content = decode_at(&asset_referring_to("sub.glb"), BASE, &files);

    assert_eq!(
        content.meshes.len(),
        2,
        "the asset's own triangle, and the one the external file holds"
    );
    // The grafting node translates by +10 along x. glTF is Y-up and the
    // decode rotates to Z-up, so the asset's own triangle sits at the origin
    // and the grafted one ten metres away from it, whichever axis that is.
    let far = content
        .meshes
        .iter()
        .flat_map(|m| m.positions.iter())
        .map(|p| (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt())
        .fold(0.0f32, f32::max);
    assert!(
        far > 9.0,
        "the external asset is placed by the node that names it, not at the origin: {far}"
    );
}

/// An external asset that did not arrive is a hole, not a lost tile.
///
/// The file may be absent, refused, or simply past the fetch bound. Whichever
/// it is, the pieces of the scene that did arrive are still drawn: refusing
/// the tile is how one missing file takes the rest of the ground with it.
#[test]
fn an_external_asset_that_did_not_arrive_leaves_the_rest_drawn() {
    let content = decode_at(&asset_referring_to("sub.glb"), BASE, &ExternalFiles::new());

    assert_eq!(
        content.meshes.len(),
        1,
        "the asset's own triangle is drawn even though the external file is absent"
    );
}

/// A reference is relative to the asset that wrote it.
///
/// The same `sub.glb` written by a tile in another directory is another file.
/// Resolving it against the wrong base is how a tile draws its neighbour's
/// geometry.
#[test]
fn a_reference_resolves_against_the_asset_that_wrote_it() {
    let files = externals(&[(
        "https://tiles.test/elsewhere/sub.glb",
        triangle_with(asset_2_1(), serde_json::json!(4), None),
    )]);
    let content = decode_at(&asset_referring_to("sub.glb"), BASE, &files);

    assert_eq!(
        content.meshes.len(),
        1,
        "a file of that name under another directory is not this asset's"
    );
}

/// An asset that refers to itself terminates.
///
/// The specification forbids a cycle; a stranger's file is not bound by it,
/// and the decode must come back whatever the file says.
#[test]
fn a_cycle_of_external_assets_terminates() {
    let itself = asset_referring_to("content.glb");
    let files = externals(&[("https://tiles.test/t/0/content.glb", itself.clone())]);
    let content = decode_at(&itself, BASE, &files);

    // Each level draws its own triangle and grafts the next, so the depth
    // bound is what stops this. What matters is that it stops.
    assert!(
        content.meshes.len() <= tuile_core::content::MAX_EXTERNAL_DEPTH + 1,
        "the chain is bounded, not followed forever: {} meshes",
        content.meshes.len()
    );
}

/// Only the files some `externalAssets` entry names are fetched.
///
/// A `files` entry nothing refers to is a declaration. Fetching it spends a
/// request on bytes no node can draw, and the fetch bound is shared with the
/// files that *are* referred to.
#[test]
fn the_files_nothing_refers_to_are_not_fetched() {
    let mut json: serde_json::Value =
        serde_json::from_slice(&json_of(&asset_referring_to("sub.glb"))).expect("json");
    json["files"]
        .as_array_mut()
        .expect("files")
        .push(serde_json::json!({ "uri": "unused.glb", "mimeType": "model/gltf-binary" }));
    let bytes = glb(&json, &[]);

    let refs = tuile_core::content::external_refs(&bytes).expect("the references read");
    assert_eq!(
        refs,
        vec!["sub.glb".to_string()],
        "the declared-but-unreferred file is not among them"
    );
}

/// The JSON chunk of a version-2 container.
fn json_of(glb: &[u8]) -> Vec<u8> {
    let len = u32::from_le_bytes(glb[12..16].try_into().expect("chunk length")) as usize;
    glb[20..20 + len].to_vec()
}

/// A one-pixel PNG of `colour`.
fn png(colour: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(&colour, 1, 1, image::ExtendedColorType::Rgba8)
        .expect("one pixel encodes as a png");
    out
}

/// One triangle wearing `image`, with `uri` grafted beside it when given.
fn textured_triangle(image: &[u8], graft: Option<&str>) -> Vec<u8> {
    let (mut bin, idx_offset) = triangle_bin();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let image_offset = bin.len();
    bin.extend_from_slice(image);

    let mut nodes = vec![serde_json::json!({ "mesh": 0 })];
    let mut scene_nodes = vec![0];
    let mut json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0 },
            "indices": 1,
            "material": 0,
        }]}],
        "materials": [{ "pbrMetallicRoughness": {
            "baseColorTexture": { "index": 0 }
        }}],
        "textures": [{ "source": 0 }],
        "images": [{ "bufferView": 2, "mimeType": "image/png" }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
            { "buffer": 0, "byteOffset": image_offset, "byteLength": image.len() },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    if let Some(uri) = graft {
        nodes.push(serde_json::json!({
            "externalAsset": 0, "translation": [10.0, 0.0, 0.0]
        }));
        scene_nodes.push(1);
        json["files"] = serde_json::json!([{ "uri": uri, "mimeType": "model/gltf-binary" }]);
        json["externalAssets"] = serde_json::json!([{ "file": 0 }]);
    }
    json["nodes"] = serde_json::json!(nodes);
    json["scenes"] = serde_json::json!([{ "nodes": scene_nodes }]);
    glb(&json, &bin)
}

/// A grafted asset's material points at the grafted asset's texture.
///
/// Both assets index their textures from zero. The grafted ones land after
/// the host's, so a merged material's slot moves by the host's count *and* by
/// whatever an earlier graft already added. Counting only the grafts is how a
/// grafted surface came out wearing one of the host's textures -- which is a
/// wrong picture, and the kind a frame counter cannot see.
#[test]
fn a_grafted_material_points_at_its_own_texture() {
    let host_red = png([255, 0, 0, 255]);
    let graft_blue = png([0, 0, 255, 255]);
    let files = externals(&[(
        "https://tiles.test/t/0/sub.glb",
        textured_triangle(&graft_blue, None),
    )]);
    let content = decode_at(&textured_triangle(&host_red, Some("sub.glb")), BASE, &files);

    assert_eq!(
        content.meshes.len(),
        2,
        "the host's triangle and the graft's"
    );
    assert_eq!(content.textures.len(), 2, "one texture each");
    let slots: Vec<Option<usize>> = content
        .meshes
        .iter()
        .map(|m| m.material.base_color_texture)
        .collect();
    assert_eq!(
        slots,
        vec![Some(0), Some(1)],
        "the host wears slot 0 and the graft wears slot 1, not both slot 0"
    );
}

/// One triangle whose node declares `volume` as its bounding volume, over
/// `shapes`.
fn triangle_bounded_by(
    asset: serde_json::Value,
    shapes: serde_json::Value,
    volume: serde_json::Value,
) -> Vec<u8> {
    let (bin, idx_offset) = triangle_bin();
    let json = serde_json::json!({
        "asset": asset,
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "boundingVolume": volume }],
        "shapes": shapes,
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
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    glb(&json, &bin)
}

/// A box bounding volume reaches the decoded mesh, in the frame its positions
/// are in.
///
/// The box is declared in the node's local space; the decode rotates glTF's
/// Y-up to the tileset's Z-up and rebases onto the tile's origin, and the
/// bound travels the same way or it bounds the wrong place.
#[test]
fn a_box_bounding_volume_reaches_the_mesh() {
    let bytes = triangle_bounded_by(
        asset_2_1(),
        serde_json::json!([{ "type": "box", "box": { "size": [4.0, 6.0, 8.0] } }]),
        serde_json::json!({ "shape": 0 }),
    );

    let content = decode(&bytes, &hints()).expect("the asset decodes");
    let bound = content.meshes[0].bound.expect("the node declared a volume");
    // Half of 4, 6, 8 — and glTF's Y and Z swap on the way to Z-up, so the
    // extents arrive as 2, 4, 3 along the tileset's axes.
    let extents: Vec<f32> = (0..3).map(|a| bound.max[a] - bound.min[a]).collect();
    let mut sorted = extents.clone();
    sorted.sort_by(f32::total_cmp);
    assert!(
        (sorted[0] - 4.0).abs() < 1e-4
            && (sorted[1] - 6.0).abs() < 1e-4
            && (sorted[2] - 8.0).abs() < 1e-4,
        "the box keeps its size through the frame change: {extents:?}"
    );
}

/// A sphere is bounded by the box around it.
#[test]
fn a_sphere_bounding_volume_becomes_the_box_around_it() {
    let bytes = triangle_bounded_by(
        asset_2_1(),
        serde_json::json!([{ "type": "sphere", "sphere": { "radius": 5.0 } }]),
        serde_json::json!({ "shape": 0 }),
    );

    let content = decode(&bytes, &hints()).expect("the asset decodes");
    let bound = content.meshes[0].bound.expect("the node declared a volume");
    for (low, high) in bound.min.into_iter().zip(bound.max) {
        assert!(
            (high - low - 10.0).abs() < 1e-4,
            "ten metres across on every axis: {bound:?}"
        );
    }
}

/// A bounding volume binds only once the asset asks for glTF 2.1.
///
/// It is a producer's claim, and a claim that under-covers is geometry culled
/// while it is on screen. The same rule `node.visible` follows: a feature that
/// can *remove* coverage binds on `minVersion`, not on `version`.
#[test]
fn a_bounding_volume_binds_on_min_version() {
    let shapes = serde_json::json!([{ "type": "box", "box": { "size": [4.0, 6.0, 8.0] } }]);
    let volume = serde_json::json!({ "shape": 0 });

    for (asset, bound_expected, what) in [
        (
            serde_json::json!({ "version": "2.0" }),
            false,
            "a 2.0 asset",
        ),
        (
            serde_json::json!({ "version": "2.1" }),
            false,
            "a 2.1 asset that does not require 2.1",
        ),
        (asset_2_1(), true, "an asset that requires 2.1"),
    ] {
        let bytes = triangle_bounded_by(asset, shapes.clone(), volume.clone());
        let content = decode(&bytes, &hints()).expect("the asset decodes");
        assert_eq!(
            content.meshes[0].bound.is_some(),
            bound_expected,
            "{what}: the declared volume is {}",
            if bound_expected { "read" } else { "not read" }
        );
    }
}

/// A shape this crate cannot bound is no bound at all.
///
/// A capsule's axis-aligned box is computable, but nothing reads these yet
/// that could check one, and a bound that is wrong is worse than none.
#[test]
fn a_shape_that_is_neither_a_box_nor_a_sphere_is_no_bound() {
    let bytes = triangle_bounded_by(
        asset_2_1(),
        serde_json::json!([{ "type": "capsule", "capsule": { "height": 2.0, "radiusTop": 1.0 } }]),
        serde_json::json!({ "shape": 0 }),
    );

    let content = decode(&bytes, &hints()).expect("a shape we cannot bound is not a refusal");
    assert_eq!(content.meshes.len(), 1, "the triangle is still drawn");
    assert!(content.meshes[0].bound.is_none());
}

/// A bounding volume naming a shape that is not there is no bound, and no
/// refusal either.
#[test]
fn a_bounding_volume_without_its_shape_is_no_bound() {
    let bytes = triangle_bounded_by(
        asset_2_1(),
        serde_json::json!([]),
        serde_json::json!({ "shape": 7 }),
    );

    let content = decode(&bytes, &hints()).expect("a dangling shape index is not a refusal");
    assert_eq!(content.meshes.len(), 1);
    assert!(content.meshes[0].bound.is_none());
}

/// One triangle whose `POSITION` is held in `component_type`, with `bytes` as
/// its three vertices.
///
/// No public asset holds a POSITION in any of glTF 2.1's five new component
/// types, so these are written here rather than read from the asset set: a
/// crafted asset proves a *reader's* behaviour, which is what is being
/// asserted, and it is reviewable as text instead of as a binary blob in the
/// history.
fn triangle_positions_of(component_type: u32, bytes: &[u8]) -> Vec<u8> {
    let mut bin = bytes.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let idx_offset = bin.len();
    for i in &INDICES {
        bin.extend_from_slice(&i.to_le_bytes());
    }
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
            { "bufferView": 0, "componentType": component_type, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
        ],
    });
    glb(&json, &bin)
}

/// `float16` (5131) positions are read, and read as the halves they are.
///
/// glTF 2.1 adds the component type; its mesh-attribute table does not list
/// it for POSITION, so this is a file a conforming producer would not write.
/// A reader still has to answer it, because the accessor schema allows it and
/// a tile is a stranger's bytes.
#[test]
fn half_precision_positions_are_read() {
    let halves: Vec<u8> = POSITIONS
        .iter()
        .flatten()
        .flat_map(|c| half::f16::from_f32(*c).to_le_bytes())
        .collect();
    let bytes = triangle_positions_of(5131, &halves);

    let content = decode(&bytes, &hints()).expect("half-precision positions are not a refusal");
    assert_eq!(content.meshes.len(), 1);
    // glTF's Y-up becomes the tileset's Z-up: (x, y, z) -> (x, -z, y). The
    // longest edge of this triangle is three metres whichever way it is held.
    let reach = content.meshes[0]
        .positions
        .iter()
        .map(|p| (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt())
        .fold(0.0f32, f32::max);
    assert!(
        (reach - 3.0).abs() < 0.01,
        "half precision holds three metres to better than a centimetre: {reach}"
    );
}

/// `float64` (5130) positions are read.
#[test]
fn double_precision_positions_are_read() {
    let doubles: Vec<u8> = POSITIONS
        .iter()
        .flatten()
        .flat_map(|c| f64::from(*c).to_le_bytes())
        .collect();
    let bytes = triangle_positions_of(5130, &doubles);

    let content = decode(&bytes, &hints()).expect("double-precision positions are not a refusal");
    assert_eq!(content.meshes.len(), 1);
    assert_eq!(content.meshes[0].positions.len(), 3);
}

/// `int32` (5124) positions are read.
#[test]
fn thirty_two_bit_integer_positions_are_read() {
    let ints: Vec<u8> = POSITIONS
        .iter()
        .flatten()
        .flat_map(|c| (*c as i32).to_le_bytes())
        .collect();
    let bytes = triangle_positions_of(5124, &ints);

    let content = decode(&bytes, &hints()).expect("32-bit integer positions are not a refusal");
    assert_eq!(content.meshes.len(), 1);
}

/// `int64` and `uint64` positions are not drawn, and do not take the tile
/// down either.
///
/// An f32 vertex cannot hold a 64-bit integer coordinate, and narrowing one
/// silently is the jitter this project's precision protocol exists to avoid.
/// The primitive is skipped; a tile that holds another primitive still draws
/// it.
#[test]
fn sixty_four_bit_integer_positions_are_skipped_not_fatal() {
    for component_type in [5134u32, 5135] {
        let wide: Vec<u8> = POSITIONS
            .iter()
            .flatten()
            .flat_map(|c| (*c as i64).to_le_bytes())
            .collect();
        let bytes = triangle_positions_of(component_type, &wide);

        let content = decode(&bytes, &hints()).expect("a 64-bit integer position is not a refusal");
        assert!(
            content.meshes.is_empty(),
            "component type {component_type} is not narrowed into f32 behind the caller's back"
        );
    }
}

/// A quantized `TANGENT` does not take the tile down.
///
/// Nothing in tuile reads tangents; what matters is that the glTF reader
/// answers the attribute instead of falling into `unreachable!()` on its
/// component type, which is what it did.
#[test]
fn a_quantized_tangent_does_not_take_the_tile_down() {
    let (mut bin, idx_offset) = triangle_bin();
    let tangent_offset = bin.len();
    for _ in 0..3 {
        for v in [0i16, 32767, 0, 32767] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    let json = serde_json::json!({
        "asset": asset_2_1(),
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0, "TANGENT": 2 },
            "indices": 1,
        }]}],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
            { "buffer": 0, "byteOffset": tangent_offset, "byteLength": 24 },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
            { "bufferView": 2, "componentType": 5122, "count": 3, "type": "VEC4",
              "normalized": true },
        ],
    });
    let bytes = glb(&json, &bin);

    let content = decode(&bytes, &hints()).expect("a quantized tangent is not a refusal");
    assert_eq!(content.meshes.len(), 1);
    assert_eq!(content.meshes[0].positions.len(), 3);
}

/// A WebP base colour is read, and read because of what the bytes are.
///
/// `EXT_texture_webp` is core at glTF 2.1, which means a 2.1 asset may put a
/// WebP image in `images` with no extension declared at all. tuile reads the
/// format from the bytes rather than from `mimeType`, so this works whatever
/// the asset claims -- and that is the point: a producer that writes
/// `image/png` over WebP bytes still gets its texture.
#[test]
fn a_webp_base_colour_is_read() {
    // The smallest lossy WebP: a RIFF container around a VP8 keyframe for one
    // opaque pixel. Written here because no public glTF 2.1 asset carries one
    // in a glb.
    let webp = webp_pixel();
    let (mut bin, idx_offset) = triangle_bin();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let image_offset = bin.len();
    bin.extend_from_slice(&webp);

    for claimed in ["image/webp", "image/png"] {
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
            "materials": [{ "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0 }
            }}],
            "textures": [{ "source": 0 }],
            "images": [{ "bufferView": 2, "mimeType": claimed }],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
                { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
                { "buffer": 0, "byteOffset": image_offset, "byteLength": webp.len() },
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
            ],
        });
        let bytes = glb(&json, &bin);

        let content = decode(&bytes, &hints()).expect("a WebP base colour is not a refusal");
        assert_eq!(content.meshes.len(), 1, "claimed as {claimed}");
        assert_eq!(
            content.textures.len(),
            1,
            "the WebP is read whatever the asset claims it is: {claimed}"
        );
        assert!(
            content.meshes[0].material.base_color_texture.is_some(),
            "and the material points at it: {claimed}"
        );
    }
}

/// A two-by-two opaque square, as a lossless WebP.
///
/// Encoded here rather than written out by hand: a hand-written VP8 stream
/// that does not decode would make this test assert that WebP is *refused*,
/// which is the opposite of what it is for.
fn webp_pixel() -> Vec<u8> {
    let pixels: Vec<u8> = std::iter::repeat_n([200u8, 120, 60, 255], 4)
        .flatten()
        .collect();
    let mut out = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut out)
        .encode(&pixels, 2, 2, image::ExtendedColorType::Rgba8)
        .expect("a two-by-two square encodes as lossless WebP");
    out
}
