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
