// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every fixture is written here from the formats' descriptions (a pnts
//! tile through `tuile_pnts::encode`, a glb chunk by chunk, a compressed
//! stream by the decoder's own encoder), but one: a compressed tile of the
//! reference encoder, from tuile-pnts' fixtures (source and licence there).

use super::*;
use crate::content::{decode, ContentHints, DecodedTileContent};
use glam::dvec3;

fn hints(world: DMat4, origin: DVec3, geometric_error: f64) -> ContentHints {
    ContentHints {
        world_transform: world,
        origin_ecef: origin,
        geometric_error,
        stored: crate::texels::StoredPlan::OFF,
    }
}

fn f32s(body: &mut Vec<u8>, v: &[f32]) -> usize {
    let at = body.len();
    for x in v {
        body.extend_from_slice(&x.to_le_bytes());
    }
    at
}

fn local(p: [f32; 3]) -> DVec3 {
    DVec3::from_array(p.map(f64::from))
}

/// An ECEF position, millions of metres from the centre, stated as an RTC
/// centre and a tile transform: the decoded point is where they put it, to
/// the millimetre — composed in f64, rebased, then cast.
#[test]
fn a_pnts_tile_lands_where_its_rtc_centre_and_transform_put_it() {
    let rtc = dvec3(
        4_624_583.441_704_027,
        116_507.929_162_296,
        4_376_484.187_169_384,
    );
    let shift = dvec3(0.25, -0.5, 1.0);
    let mut body = Vec::new();
    let pos = f32s(&mut body, &[1.0, 2.0, 3.0, -1.0, 0.0, 0.5]);
    let normal = f32s(&mut body, &[0.0, 0.0, 1.0, 1.0, 0.0, 0.0]);
    let rgb = body.len();
    body.extend_from_slice(&[10, 20, 30, 40, 50, 60]);
    let tile = tuile_pnts::encode(
        &format!(
            r#"{{"POINTS_LENGTH":2,"POSITION":{{"byteOffset":{pos}}},"NORMAL":{{"byteOffset":{normal}}},
                "RGB":{{"byteOffset":{rgb}}},"RTC_CENTER":[{},{},{}]}}"#,
            rtc.x, rtc.y, rtc.z
        ),
        &body,
        "",
        &[],
    );
    // A quarter turn about Z, then a shift: the tile's transform.
    let world =
        DMat4::from_translation(shift) * DMat4::from_rotation_z(std::f64::consts::FRAC_PI_2);
    // The tile's local origin is near the tile, as a loader places it (its
    // bounding volume's centre in ECEF): the quarter turn carries the tile
    // across the globe, so an origin taken before the turn would leave the
    // points millions of metres from it, beyond what an f32 offset holds.
    let origin = world.transform_point3(rtc).round();
    let content = decode(&tile, &hints(world, origin, 2.0)).expect("decode");
    assert!(content.meshes.is_empty());
    assert_eq!(content.local_origin_ecef, origin);
    let points = &content.points[0];
    assert_eq!(points.len(), 2);
    for (i, stated) in [dvec3(1.0, 2.0, 3.0), dvec3(-1.0, 0.0, 0.5)]
        .into_iter()
        .enumerate()
    {
        let expected = world.transform_point3(rtc + stated) - origin;
        let got = local(points.positions[i]);
        assert!(
            (got - expected).length() < 1e-3,
            "point {i}: {got:?} for {expected:?}"
        );
        // Back in ECEF, in f64: the point lands within a millimetre of where
        // the RTC centre and the transform put it, at planetary magnitude.
        let landed = origin + got;
        let stated_world = world.transform_point3(rtc + stated);
        assert!(stated_world.length() > 6.0e6, "a point at ECEF magnitude");
        assert!(
            (landed - stated_world).length() < 1e-3,
            "point {i} landed at {landed:?} for {stated_world:?}"
        );
    }
    let normals = points.normals.as_ref().expect("normals");
    assert!((local(normals[0]) - dvec3(0.0, 0.0, 1.0)).length() < 1e-6);
    assert!(
        (local(normals[1]) - dvec3(0.0, 1.0, 0.0)).length() < 1e-6,
        "turned with the tile"
    );
    assert_eq!(
        points.colours,
        Some(vec![[10, 20, 30, 255], [40, 50, 60, 255]])
    );
    assert!(!points.translucent);
    assert_eq!(points.spacing, 2.0, "the tile's geometric error");
}

/// A quantized volume offset in ECEF keeps its millimetres: it is decoded
/// in f64 and only the rebased remainder is an f32.
#[test]
fn quantized_ecef_positions_keep_the_millimetre() {
    let offset = dvec3(6_378_137.0, 12_345.678_9, -1_000.123_4);
    let mut body = Vec::new();
    for q in [0u16, 0, 0, 65535, 32768, 1] {
        body.extend_from_slice(&q.to_le_bytes());
    }
    let tile = tuile_pnts::encode(
        &format!(
            r#"{{"POINTS_LENGTH":2,"POSITION_QUANTIZED":{{"byteOffset":0}},
                "QUANTIZED_VOLUME_OFFSET":[{},{},{}],"QUANTIZED_VOLUME_SCALE":[100,100,100]}}"#,
            offset.x, offset.y, offset.z
        ),
        &body,
        "",
        &[],
    );
    let origin = offset + dvec3(50.0, 50.0, 0.0);
    let content = decode(&tile, &hints(DMat4::IDENTITY, origin, 0.0)).expect("decode");
    let p = &content.points[0];
    let far = offset + dvec3(100.0, 100.0 * 32768.0 / 65535.0, 100.0 / 65535.0) - origin;
    assert!((local(p.positions[0]) - (offset - origin)).length() < 1e-3);
    assert!((local(p.positions[1]) - far).length() < 1e-3);
    assert!(p.colours.is_none(), "no colour stated");
}

/// Batched points carry their batch's properties as per-point typed
/// columns; a JSON column of numbers is carried as f64, one of strings is
/// left out.
#[test]
fn batch_table_properties_become_per_point_columns() {
    let mut body = Vec::new();
    let pos = f32s(&mut body, &[0.0; 9]);
    let ids = body.len();
    body.extend_from_slice(&[1, 0, 1]);
    let mut bt = Vec::new();
    let height = f32s(&mut bt, &[10.0, 20.0]);
    let tile = tuile_pnts::encode(
        &format!(
            r#"{{"POINTS_LENGTH":3,"POSITION":{{"byteOffset":{pos}}},
                "BATCH_ID":{{"byteOffset":{ids},"componentType":"UNSIGNED_BYTE"}},"BATCH_LENGTH":2}}"#
        ),
        &body,
        &format!(
            r#"{{"height":{{"byteOffset":{height},"componentType":"FLOAT","type":"SCALAR"}},
                "rank":[3,4],"name":["a","b"]}}"#
        ),
        &bt,
    );
    let content = decode(&tile, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect("decode");
    let p = &content.points[0];
    assert_eq!(p.columns.len(), 2, "the string column is left out");
    let height = p.column("height").expect("height");
    assert_eq!(height.values, Values::F32(vec![20.0, 10.0, 20.0]));
    let rank = p.column("rank").expect("rank");
    assert_eq!(rank.values, Values::F64(vec![4.0, 3.0, 4.0]));
    assert_eq!(rank.range(), Some([3.0, 4.0]));
}

/// A tile whose compressed stream is broken is an error naming the
/// stream, never an empty cloud.
#[test]
fn a_broken_compressed_tile_is_an_error() {
    let tile = tuile_pnts::encode(
        r#"{"POINTS_LENGTH":1,"POSITION":{"byteOffset":0},
            "extensions":{"3DTILES_draco_point_compression":{"properties":{"POSITION":0},"byteOffset":0,"byteLength":4}}}"#,
        &[0; 12],
        "",
        &[],
    );
    let err = decode(&tile, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect_err("refused");
    assert!(err.to_string().contains("compressed"), "{err}");
}

/// A compressed tile written by the standard's reference encoder decodes
/// to a cloud like any other: its points rebased, its colours, normals and
/// compressed per-point properties carried, its decoded bytes the cloud's.
#[test]
fn a_compressed_tile_decodes_to_a_cloud() {
    let tile = include_bytes!("../../tuile-pnts/tests/fixtures/reference/pointCloudDraco.pnts");
    let content = decode(tile, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect("decode");
    let p = &content.points[0];
    assert_eq!(p.len(), 1000);
    assert_eq!(p.colours.as_ref().map(Vec::len), Some(1000));
    assert_eq!(p.normals.as_ref().map(Vec::len), Some(1000));
    for name in ["temperature", "secondaryColor", "id"] {
        assert!(p.column(name).is_some(), "{name} carried");
    }
    assert!(p.byte_size() > 1000 * 12);
}

/// A glb of `json` with `bin` as its binary chunk.
fn glb(json: &serde_json::Value, bin: &[u8]) -> Vec<u8> {
    let mut json_bytes = serde_json::to_vec(json).expect("json");
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let mut bin = bin.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

/// Two points as a glTF POINTS primitive: positions quantized to
/// normalized int16 (`KHR_mesh_quantization`) in a node that scales them
/// Two Gaussian splats as a glTF POINTS primitive carrying
/// `KHR_gaussian_splatting`, written as the ratified extension describes it:
/// positions and the splat semantics as float32, `COLOR_0` as the fallback
/// colour the extension blesses, and the extension named in
/// `extensionsRequired` as every published splat asset names it.
///
/// `required` lists what the asset demands of its reader, so a test can ask
/// for a compression extension this crate does not read.
fn splat_glb(required: &[&str]) -> Vec<u8> {
    let mut bin = Vec::new();
    // Means, (1, 0, 0) and (0, 1, −1) in the glTF's Y-up frame.
    let positions = f32s(&mut bin, &[1.0, 0.0, 0.0, 0.0, 1.0, -1.0]);
    // COLOR_0: red opaque, then half-green at half opacity.
    let colours = bin.len();
    bin.extend_from_slice(&[255, 0, 0, 255, 0, 128, 0, 128]);
    // Rotations: the identity quaternion twice, in glTF order (xyzw).
    let rotations = f32s(&mut bin, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    // Scales, metres along the local principal axes.
    let scales = f32s(&mut bin, &[0.5, 0.5, 0.5, 2.0, 1.0, 0.25]);
    // Opacity, already post-sigmoid as the extension guarantees.
    let opacities = f32s(&mut bin, &[1.0, 0.5]);
    // Degree 0 coefficients: the colour is `sh0 * 0.282095 + 0.5`.
    let sh0 = f32s(&mut bin, &[1.0, -0.5, 0.0, 0.0, 0.25, -1.0]);
    let json = serde_json::json!({
        "asset": { "version": "2.0" },
        "extensionsUsed": ["KHR_gaussian_splatting"],
        "extensionsRequired": required,
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "mode": 0,
            "attributes": {
                "POSITION": 0,
                "COLOR_0": 1,
                "KHR_gaussian_splatting:ROTATION": 2,
                "KHR_gaussian_splatting:SCALE": 3,
                "KHR_gaussian_splatting:OPACITY": 4,
                "KHR_gaussian_splatting:SH_DEGREE_0_COEF_0": 5
            },
            "extensions": { "KHR_gaussian_splatting": {
                "kernel": "ellipse",
                "colorSpace": "srgb_rec709_display",
                "projection": "perspective",
                "sortingMethod": "cameraDistance"
            } }
        }] }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": positions, "byteLength": 24 },
            { "buffer": 0, "byteOffset": colours, "byteLength": 8 },
            { "buffer": 0, "byteOffset": rotations, "byteLength": 32 },
            { "buffer": 0, "byteOffset": scales, "byteLength": 24 },
            { "buffer": 0, "byteOffset": opacities, "byteLength": 8 },
            { "buffer": 0, "byteOffset": sh0, "byteLength": 24 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 2, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5121, "normalized": true, "count": 2, "type": "VEC4" },
            { "bufferView": 2, "componentType": 5126, "count": 2, "type": "VEC4" },
            { "bufferView": 3, "componentType": 5126, "count": 2, "type": "VEC3" },
            { "bufferView": 4, "componentType": 5126, "count": 2, "type": "SCALAR" },
            { "bufferView": 5, "componentType": 5126, "count": 2, "type": "VEC3" }
        ]
    });
    glb(&json, &bin)
}

/// `KHR_gaussian_splatting` is ratified, and every asset that carries it
/// names it in `extensionsRequired`. This crate does not draw splats yet, and
/// the extension says in as many words what a reader that does not draw them
/// does instead: it draws the primitive as a point cloud, coloured by
/// `COLOR_0`. So the tile comes back as points — never as a refusal, because
/// a refused tile is a hole and a point cloud is not.
#[test]
fn a_splat_primitive_requiring_its_extension_is_drawn_as_points() {
    let glb_bytes = splat_glb(&["KHR_gaussian_splatting"]);
    let decoded =
        decode(&glb_bytes, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect("drawn as points");
    assert!(decoded.meshes.is_empty(), "a splat field is no mesh");
    let [points] = &decoded.points[..] else {
        panic!("one point cloud, got {}", decoded.points.len());
    };
    assert_eq!(points.len(), 2);
    // Y-up to Z-up: (1, 0, 0) stays, (0, 1, −1) becomes (0, 1, 1).
    assert_eq!(points.positions[0], [1.0, 0.0, 0.0]);
    assert_eq!(points.positions[1], [0.0, 1.0, 1.0]);
    let colours = points
        .colours
        .as_ref()
        .expect("COLOR_0 is the splat colour");
    assert_eq!(colours[0], [255, 0, 0, 255]);
    assert!(points.translucent, "a splat's alpha is meant to be blended");
}

/// Accepting the splat extension does not open the gate to *every* draft
/// compression beneath it. The ones whose bytes this crate cannot read are
/// refused by the name of what cannot be read, so the reason reaches the
/// caller instead of a field of splats at the origin — which is what an
/// accepted-and-unread compression would draw, every accessor of a
/// compressed asset carrying no buffer view at all.
#[test]
fn a_splat_primitive_requiring_an_unread_compression_is_refused_by_name() {
    let glb_bytes = splat_glb(&[
        "KHR_gaussian_splatting",
        "KHR_gaussian_splatting_compression_lgsc",
    ]);
    match decode(&glb_bytes, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)) {
        Err(ContentError::RequiredExtension(name)) => {
            assert_eq!(name, "KHR_gaussian_splatting_compression_lgsc");
        }
        other => panic!("refused by name, got {other:?}"),
    }
}

/// A field held as one SPZ stream, the way every real splat asset holds one:
/// the extension nested inside `KHR_gaussian_splatting`, one buffer view for
/// the whole field, and placeholder accessors with no buffer view at all.
///
/// Two splats, version 3, degree 0, twelve fractional bits. Means (1, 0, 0)
/// and (0, 2, −1) in the glTF's Y-up frame; the first opaque, unit-scaled
/// and very nearly white, the second half-transparent, mid-grey, and
/// stretched by e along one axis and shrunk by e along another.
fn spz_splat_glb(required: &[&str]) -> Vec<u8> {
    let mut spz = Vec::new();
    spz.extend_from_slice(&0x5053_474eu32.to_le_bytes());
    spz.extend_from_slice(&3u32.to_le_bytes());
    spz.extend_from_slice(&2u32.to_le_bytes());
    spz.extend_from_slice(&[0, 12, 0, 0]);
    // Positions: 4096 is one metre at twelve fractional bits.
    spz.extend_from_slice(&[0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    spz.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0xf0, 0xff]);
    spz.extend_from_slice(&[255, 128]);
    spz.extend_from_slice(&[195, 128, 60, 128, 128, 128]);
    // 160 → e⁰, 176 → e¹, 144 → e⁻¹.
    spz.extend_from_slice(&[160, 160, 160, 176, 160, 144]);
    // The identity, twice: the largest component is w, and the three that
    // travel are zero.
    for _ in 0..2 {
        spz.extend_from_slice(&0xc000_0000u32.to_le_bytes());
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, &spz).expect("deflate");
    let bin = encoder.finish().expect("finish");

    let json = serde_json::json!({
        "asset": { "version": "2.0" },
        "extensionsUsed": ["KHR_gaussian_splatting", "KHR_gaussian_splatting_compression_spz_2"],
        "extensionsRequired": required,
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "mode": 0,
            "attributes": {
                "POSITION": 0,
                "COLOR_0": 1,
                "KHR_gaussian_splatting:SCALE": 2,
                "KHR_gaussian_splatting:ROTATION": 3
            },
            "extensions": { "KHR_gaussian_splatting": {
                "kernel": "ellipse",
                "projection": "perspective",
                "extensions": {
                    "KHR_gaussian_splatting_compression_spz_2": { "bufferView": 0 }
                }
            } }
        }] }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": bin.len() }],
        // Placeholders, as a compressed asset writes them: a count, a type,
        // and no buffer view. Read on their own they are zeros.
        "accessors": [
            { "componentType": 5126, "count": 2, "type": "VEC3",
              "min": [-1, -1, -1], "max": [1, 1, 1] },
            { "componentType": 5121, "normalized": true, "count": 2, "type": "VEC4" },
            { "componentType": 5126, "count": 2, "type": "VEC3" },
            { "componentType": 5126, "count": 2, "type": "VEC4" }
        ]
    });
    glb(&json, &bin)
}

/// The field comes out of the stream and not out of the placeholders. Every
/// accessor of this asset would read as zeros, so a position that is not
/// zero is proof the stream was the thing read.
#[test]
fn a_splat_field_compressed_into_one_spz_stream_is_read_from_the_stream() {
    let glb_bytes = spz_splat_glb(&[
        "KHR_gaussian_splatting",
        "KHR_gaussian_splatting_compression_spz_2",
    ]);
    let points = cloud_of(&glb_bytes);
    assert_eq!(points.len(), 2);
    // Y-up to Z-up, as the uncompressed twin is placed: (1, 0, 0) stays and
    // (0, 2, −1) becomes (0, 1, 2).
    assert_eq!(points.positions[0], [1.0, 0.0, 0.0]);
    assert_eq!(points.positions[1], [0.0, 1.0, 2.0]);

    let field = points.splats.as_ref().expect("a field hangs off the cloud");
    assert_eq!(field.len(), 2);
    assert_eq!(
        field.means, points.positions,
        "the cloud is the field's means"
    );
    // 195 is as near white as the direct term gets, 128 is the mid grey the
    // training's bias sits at, 60 is as near black.
    let [r, g, b] = field.diffuse_colour(0);
    assert!((r - 0.9978).abs() < 1e-3, "{r}");
    assert!((g - 0.5037).abs() < 1e-3, "{g}");
    assert!((b - 0.0022).abs() < 1e-3, "{b}");
    // The opacity is the byte over 255, with no sigmoid applied twice.
    assert_eq!(field.opacities[0], 1.0);
    assert!((field.opacities[1] - 128.0 / 255.0).abs() < 1e-6);
    // The scales are linear metres: the byte holds their logarithm.
    assert!((field.scales[0][0] - 1.0).abs() < 1e-5);
    assert!((field.scales[1][0] - std::f32::consts::E).abs() < 1e-4);
    assert!((field.scales[1][2] - 1.0 / std::f32::consts::E).abs() < 1e-5);
    assert!(field.sh_rest.is_none(), "degree 0 carries no band above it");
    // Both splats were written as the identity, so the tile's own turn is
    // all that is left in them — the same turn for both, and a unit one.
    assert_eq!(field.rotations[0], field.rotations[1]);
    let length: f32 = field.rotations[0].iter().map(|c| c * c).sum::<f32>().sqrt();
    assert!((length - 1.0).abs() < 1e-5, "{length}");
}

/// The cloud a compressed field hangs off is a cloud a renderer that knows
/// nothing of splats can draw: positions, colours, and an alpha that says it
/// is meant to be blended. That is what the extension asks of such a reader,
/// and here the colours have to be *derived* — the asset's own `COLOR_0`
/// accessor has no buffer view and would read as black.
#[test]
fn a_compressed_field_still_degrades_to_a_cloud_anything_can_draw() {
    let points = cloud_of(&spz_splat_glb(&["KHR_gaussian_splatting"]));
    assert!(points.translucent);
    let colours = points.colours.as_ref().expect("coloured");
    assert_eq!(colours[0], [254, 128, 1, 255]);
    assert_eq!(colours[1][3], 128, "half opacity");
    assert!(
        colours.iter().any(|c| c[0] > 0),
        "a derived colour, not the placeholder's black"
    );
}

/// A field charges what it holds on top of the cloud that carries it, once.
#[test]
fn a_compressed_field_is_charged_on_top_of_its_cloud() {
    let points = cloud_of(&spz_splat_glb(&["KHR_gaussian_splatting"]));
    let field = points.splats.as_ref().expect("a field");
    // Two splats: 56 bytes of field each, on top of 16 bytes of cloud each.
    assert_eq!(field.byte_size(), 2 * 56);
    assert_eq!(points.byte_size(), 2 * (56 + 16));
}

/// A stream that is not SPZ at all is refused with what it opens on, and the
/// tile is refused with it: a splat primitive whose bytes cannot be read is
/// not quietly drawn as two black points at the origin.
#[test]
fn a_splat_primitive_whose_stream_is_not_spz_is_refused() {
    let mut glb_bytes = spz_splat_glb(&["KHR_gaussian_splatting"]);
    // The gzip member's magic, wherever it sits in the binary chunk.
    let at = glb_bytes
        .windows(2)
        .rposition(|w| w == [0x1f, 0x8b])
        .expect("a gzip member");
    glb_bytes[at] = 0x1e;
    match decode(&glb_bytes, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)) {
        Err(ContentError::Spz(_)) => {}
        other => panic!("refused as an SPZ stream, got {other:?}"),
    }
}

/// back, colours as normalized uint8, a custom `_INTENSITY` attribute, and
/// `primitive` merged over the primitive.
fn points_glb(primitive: serde_json::Value, view_extensions: serde_json::Value) -> Vec<u8> {
    let mut bin = Vec::new();
    // Positions: (32767, 0, 0) and (0, 32767, −32767), VEC3 int16, padded
    // to a stride of 8 as quantized attributes are.
    for v in [[32767i16, 0, 0, 0], [0, 32767, -32767, 0]] {
        for c in v {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let colours = bin.len();
    bin.extend_from_slice(&[255, 0, 0, 255, 0, 128, 255, 0]);
    let intensity = bin.len();
    for v in [100u16, 300] {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    let mut prim = serde_json::json!({
        "mode": 0,
        "attributes": { "POSITION": 0, "COLOR_0": 1, "_INTENSITY": 2 }
    });
    if let (Some(p), Some(extra)) = (prim.as_object_mut(), primitive.as_object()) {
        p.extend(extra.clone());
    }
    let json = serde_json::json!({
        "asset": { "version": "2.0" },
        "extensionsUsed": ["KHR_mesh_quantization"],
        "extensionsRequired": ["KHR_mesh_quantization"],
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "scale": [4.0, 4.0, 4.0] }],
        "meshes": [{ "primitives": [prim] }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": 16, "byteStride": 8, "extensions": view_extensions },
            { "buffer": 0, "byteOffset": colours, "byteLength": 8 },
            { "buffer": 0, "byteOffset": intensity, "byteLength": 4 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5122, "normalized": true, "count": 2, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5121, "normalized": true, "count": 2, "type": "VEC4" },
            { "bufferView": 2, "componentType": 5123, "count": 2, "type": "SCALAR" }
        ]
    });
    glb(&json, &bin)
}

/// A glTF POINTS primitive is a point cloud: positions dequantized,
/// scaled by their node, turned Y-up to Z-up; colours linear in the glTF,
/// carried sRGB-encoded; its custom attribute a typed column.
#[test]
fn a_gltf_points_primitive_is_a_point_cloud() {
    let content = decode(
        &points_glb(serde_json::json!({}), serde_json::json!({})),
        &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0),
    )
    .expect("decode");
    assert!(content.meshes.is_empty());
    let p = &content.points[0];
    // (4, 0, 0) stays; (0, 4, −4) Y-up becomes (0, 4, 4) Z-up.
    assert!((local(p.positions[0]) - dvec3(4.0, 0.0, 0.0)).length() < 1e-5);
    assert!(
        (local(p.positions[1]) - dvec3(0.0, 4.0, 4.0)).length() < 1e-5,
        "{:?}",
        p.positions[1]
    );
    let colours = p.colours.as_ref().expect("colours");
    assert_eq!(colours[0], [255, 0, 0, 255]);
    // Linear 128/255 is sRGB 188.
    assert_eq!(colours[1], [0, 188, 255, 0]);
    assert!(p.translucent, "a COLOR_0 of four components");
    let intensity = p.column("_INTENSITY").expect("custom attribute");
    assert_eq!(intensity.values, Values::U16(vec![100, 300]));
    assert_eq!(intensity.components, 1);
}

/// A meshopt-compressed point primitive is refused by its extension's name.
#[test]
fn meshopt_gltf_points_are_refused_by_name() {
    let meshopt = points_glb(
        serde_json::json!({}),
        serde_json::json!({ "EXT_meshopt_compression": { "buffer": 0, "byteLength": 16, "byteStride": 8, "count": 2, "mode": "ATTRIBUTES" } }),
    );
    let err = decode(&meshopt, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect_err("refused");
    assert!(err.to_string().contains("EXT_meshopt_compression"), "{err}");
}

const CLOUD: usize = 300;
const POSITION_BITS: i32 = 14;

/// A cloud the compressed and the plain glb both carry: float positions
/// over a 20 m box, RGBA8 colours, a u16 intensity.
fn cloud_values() -> (Vec<[f32; 3]>, Vec<[u8; 4]>, Vec<u16>) {
    let mut state = 0x9e37_79b9_u32;
    let mut next = move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state >> 8
    };
    let unit = |v: u32| v as f32 / (1u32 << 24) as f32;
    (0..CLOUD)
        .map(|i| {
            (
                [
                    unit(next()) * 20.0 - 10.0,
                    unit(next()) * 20.0 - 10.0,
                    unit(next()) * 5.0,
                ],
                [next() as u8, (next() >> 8) as u8, (next() >> 16) as u8, 255],
                (i * 11) as u16,
            )
        })
        .fold(
            (Vec::new(), Vec::new(), Vec::new()),
            |(mut p, mut c, mut n), (a, b, d)| {
                p.push(a);
                c.push(b);
                n.push(d);
                (p, c, n)
            },
        )
}

/// The cloud as a compressed stream, sequential (0) or kd-tree (1):
/// POSITION is attribute 0, COLOR_0 1, _INTENSITY 2.
fn compressed_cloud(method: i32) -> Vec<u8> {
    use draco_core::{
        DataType, EncoderBuffer, EncoderOptions, GeometryAttributeType, PointAttribute, PointCloud,
        PointCloudEncoder,
    };
    let (positions, colours, intensity) = cloud_values();
    let mut pc = PointCloud::new();
    pc.set_num_points(CLOUD);
    let mut add = |kind, components, data_type, normalized, bytes: Vec<u8>| {
        let mut a = PointAttribute::new();
        a.init(kind, components, data_type, normalized, CLOUD);
        a.buffer_mut().write(0, &bytes);
        pc.add_attribute(a)
    };
    let position = add(
        GeometryAttributeType::Position,
        3,
        DataType::Float32,
        false,
        positions
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    );
    add(
        GeometryAttributeType::Color,
        4,
        DataType::Uint8,
        true,
        colours.iter().flatten().copied().collect(),
    );
    add(
        GeometryAttributeType::Generic,
        1,
        DataType::Uint16,
        false,
        intensity.iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    let mut options = EncoderOptions::new();
    options.set_encoding_method(method);
    options.set_attribute_int(position, "quantization_bits", POSITION_BITS);
    let mut encoder = PointCloudEncoder::new();
    encoder.set_point_cloud(pc);
    let mut out = EncoderBuffer::new();
    encoder.encode(&options, &mut out).expect("encode");
    out.data().to_vec()
}

/// The cloud as a glb POINTS primitive: plain, or `stream` with its
/// accessors pointing at no view, as the compression extension has them.
fn cloud_glb(stream: Option<&[u8]>) -> Vec<u8> {
    let (positions, colours, intensity) = cloud_values();
    let mut bin = Vec::new();
    let (views, accessor_view, extension) = match stream {
        Some(stream) => {
            bin.extend_from_slice(stream);
            (
                serde_json::json!([{ "buffer": 0, "byteOffset": 0, "byteLength": stream.len() }]),
                [None, None, None],
                serde_json::json!({ "KHR_draco_mesh_compression": {
                    "bufferView": 0,
                    "attributes": { "POSITION": 0, "COLOR_0": 1, "_INTENSITY": 2 } } }),
            )
        }
        None => {
            bin.extend(positions.iter().flatten().flat_map(|v| v.to_le_bytes()));
            let c = bin.len();
            bin.extend(colours.iter().flatten());
            let n = bin.len();
            bin.extend(intensity.iter().flat_map(|v| v.to_le_bytes()));
            (
                serde_json::json!([
                    { "buffer": 0, "byteOffset": 0, "byteLength": c },
                    { "buffer": 0, "byteOffset": c, "byteLength": n - c },
                    { "buffer": 0, "byteOffset": n, "byteLength": bin.len() - n }
                ]),
                [Some(0), Some(1), Some(2)],
                serde_json::json!({}),
            )
        }
    };
    let accessor = |view: Option<usize>, component: u32, normalized: bool, kind: &str| {
        let mut a = serde_json::json!({
            "componentType": component, "normalized": normalized, "count": CLOUD, "type": kind });
        if let Some(v) = view {
            a["bufferView"] = v.into();
        }
        a
    };
    let json = serde_json::json!({
        "asset": { "version": "2.0" },
        "extensionsUsed": ["KHR_draco_mesh_compression"],
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "mode": 0,
            "attributes": { "POSITION": 0, "COLOR_0": 1, "_INTENSITY": 2 },
            "extensions": extension }] }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": views,
        "accessors": [
            accessor(accessor_view[0], 5126, false, "VEC3"),
            accessor(accessor_view[1], 5121, true, "VEC4"),
            accessor(accessor_view[2], 5123, false, "SCALAR")
        ]
    });
    glb(&json, &bin)
}

fn cloud_of(glb: &[u8]) -> DecodedPoints {
    let mut content = decode(glb, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect("decode");
    assert!(content.meshes.is_empty());
    content.points.remove(0)
}

/// Half a step of the positions' grid over at most 20 m, and the rounding
/// of the encoder's f32 arithmetic (three operations) and of each decoded
/// position's own f32 (one): see the twin tests of tuile-pnts.
fn position_bound() -> f64 {
    let (range, magnitude) = (20.0, 10.0);
    let step = range / f64::from((1u32 << POSITION_BITS) - 1);
    step / 2.0 + 4.0 * f64::from(f32::EPSILON) * (magnitude + range)
}

/// A compressed glTF point primitive decodes to its plain twin's cloud: the
/// same colours and intensities exactly, positions within their grid; in
/// order for a sequential stream, paired by content for a kd-tree one.
#[test]
fn a_compressed_gltf_point_primitive_decodes_to_its_twin() {
    let twin = cloud_of(&cloud_glb(None));
    let sequential = cloud_of(&cloud_glb(Some(&compressed_cloud(0))));
    assert_eq!(sequential.colours, twin.colours);
    assert_eq!(sequential.column("_INTENSITY"), twin.column("_INTENSITY"));
    for (a, b) in sequential.positions.iter().zip(&twin.positions) {
        assert!(
            (local(*a) - local(*b)).abs().max_element() <= position_bound(),
            "{a:?} {b:?}"
        );
    }
    let kd = cloud_of(&cloud_glb(Some(&compressed_cloud(1))));
    assert_eq!(kd.len(), CLOUD);
    let (twin_colours, kd_colours) = (
        twin.colours.as_ref().expect("colours"),
        kd.colours.as_ref().expect("colours"),
    );
    let Values::U16(twin_intensity) = &twin.column("_INTENSITY").unwrap().values else {
        panic!("a u16 column");
    };
    let Values::U16(kd_intensity) = &kd.column("_INTENSITY").unwrap().values else {
        panic!("a u16 column");
    };
    // The intensities are distinct: each pairs a decoded point with its twin.
    for (i, n) in kd_intensity.iter().enumerate() {
        let j = twin_intensity
            .iter()
            .position(|m| m == n)
            .expect("its twin");
        assert_eq!(kd_colours[i], twin_colours[j]);
        let gap = (local(kd.positions[i]) - local(twin.positions[j]))
            .abs()
            .max_element();
        assert!(gap <= position_bound(), "point {i}: {gap}");
    }
}

/// A compressed primitive whose accessors count more points than its
/// stream holds is refused, never read past the stream.
#[test]
fn a_compressed_primitive_must_match_its_accessors() {
    let stream = compressed_cloud(0);
    let mut glb_bytes = cloud_glb(Some(&stream));
    let needle = format!("\"count\":{CLOUD}");
    let more = format!("\"count\":{}", CLOUD + 1);
    let json_end = 20 + u32::from_le_bytes(glb_bytes[12..16].try_into().unwrap()) as usize;
    let text = String::from_utf8(glb_bytes[20..json_end].to_vec()).unwrap();
    let edited = text.replacen(&needle, &more, 1);
    assert_ne!(text, edited);
    // The same length after trimming one pad space keeps the chunk aligned.
    let edited = edited.trim_end().to_owned();
    let pad = (json_end - 20) - edited.len();
    glb_bytes.splice(
        20..json_end,
        format!("{edited}{}", " ".repeat(pad)).into_bytes(),
    );
    let err = decode(&glb_bytes, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect_err("refused");
    assert!(err.to_string().contains("compressed"), "{err}");
}

/// An attribute of a compressed primitive that its extension does not
/// name, and that has no view, is an error: no zeros stand in for it.
#[test]
fn a_compressed_primitive_names_every_attribute() {
    let mut glb_bytes = cloud_glb(Some(&compressed_cloud(0)));
    let named =
        br#""KHR_draco_mesh_compression":{"attributes":{"COLOR_0":1,"POSITION":0,"_INTENSITY":2}"#;
    let at = glb_bytes
        .windows(named.len())
        .position(|w| w == named)
        .expect("the extension's attributes");
    // The same length: the chunk stays aligned.
    let unnamed =
        br#""KHR_draco_mesh_compression":{"attributes":{"COLOR_0":1,"POSITION":0,"_UNNAMED__":2}"#;
    glb_bytes[at..at + named.len()].copy_from_slice(unnamed);
    let err = decode(&glb_bytes, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect_err("refused");
    assert!(
        err.to_string()
            .contains("neither in its stream nor in a view"),
        "{err}"
    );
}

/// A cut stream inside a glb is a named error, not an empty cloud.
#[test]
fn a_cut_compressed_primitive_is_an_error() {
    let stream = compressed_cloud(0);
    let err = decode(
        &cloud_glb(Some(&stream[..stream.len() / 2])),
        &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0),
    )
    .expect_err("refused");
    assert!(err.to_string().contains("compressed"), "{err}");
}

#[test]
fn spacing_is_the_geometric_error_else_the_points_own() {
    assert_eq!(spacing_of(3.5, &[[0.0; 3]]), 3.5);
    // Eight points in a 2 m cube: one cubic metre each.
    let cube: Vec<[f32; 3]> = (0..8)
        .map(|i| {
            [
                (i & 1) as f32 * 2.0,
                ((i >> 1) & 1) as f32 * 2.0,
                ((i >> 2) & 1) as f32 * 2.0,
            ]
        })
        .collect();
    assert!((spacing_of(0.0, &cube) - 1.0).abs() < 1e-6);
    // Four points over a flat 4 m square: four square metres each.
    let flat = [
        [0.0, 0.0, 0.0],
        [4.0, 0.0, 0.0],
        [0.0, 4.0, 0.0],
        [4.0, 4.0, 0.0],
    ];
    assert!((spacing_of(0.0, &flat) - 2.0).abs() < 1e-6);
    assert_eq!(spacing_of(0.0, &[[1.0, 2.0, 3.0]]), 0.0);
    assert_eq!(spacing_of(0.0, &[]), 0.0);
}

fn cloud() -> DecodedPoints {
    DecodedPoints {
        positions: vec![[0.0; 3]; 3],
        colours: None,
        normals: None,
        columns: vec![PointColumn {
            name: Arc::from("Intensity"),
            components: 1,
            values: Values::U16(vec![0, 50, 100]),
        }],
        spacing: 1.0,
        translucent: false,
        splats: None,
    }
}

#[test]
fn points_are_coloured_as_stated_or_by_a_property() {
    let c = cloud();
    assert_eq!(
        c.colours_by(&PointColour::Stated),
        vec![[255; 4]; 3],
        "white where none is stated"
    );
    let by = |range| PointColour::Property {
        name: Arc::from("Intensity"),
        range,
    };
    assert_eq!(
        c.colours_by(&by(None)),
        vec![[0, 0, 0, 255], [128, 128, 128, 255], [255, 255, 255, 255]],
        "across the column's own range"
    );
    assert_eq!(
        c.colours_by(&by(Some([50.0, 150.0]))),
        vec![[0, 0, 0, 255], [0, 0, 0, 255], [128, 128, 128, 255]],
        "across the range stated, clamped"
    );
    let missing = PointColour::Property {
        name: Arc::from("nope"),
        range: None,
    };
    assert_eq!(
        c.colours_by(&missing),
        vec![[255; 4]; 3],
        "no point dropped"
    );
}

/// A point cloud is charged its vertex buffer and its uniform beside the
/// tile's, never a CPU copy; its decoded copy counts every column.
#[test]
fn a_point_cloud_is_charged_what_it_uploads() {
    let content = DecodedTileContent::of_points(cloud(), DVec3::ZERO);
    let bare = DecodedTileContent {
        points: Vec::new(),
        ..content.clone()
    };
    let points = crate::budget::cost::points_cost(3, POINT_STRIDE);
    assert_eq!(content.cost_held(false), bare.cost_held(false).plus(points));
    assert_eq!(content.cost_held(true), bare.cost_held(true).plus(points));
    assert_eq!(content.byte_size(), 3 * 12 + 3 * 2);
}

// ---- Compressed triangle primitives --------------------------------------
//
// Here beside the compressed points: the same stream, the same decoder, the
// same twin method; only the triangles are new.

const GRID: usize = 8;
const UV_BITS: i32 = 12;

/// An 8 × 8 grid of vertices 1 m apart, gently warped in height, with UVs
/// over [0, 1]; two triangles a cell, counter-clockwise.
fn grid() -> (Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<u32>) {
    let mut positions = Vec::new();
    let mut uvs = Vec::new();
    for j in 0..GRID {
        for i in 0..GRID {
            let (x, y) = (i as f32, j as f32);
            positions.push([x, ((x * 0.7).sin() + (y * 0.4).cos()) * 0.5, y]);
            uvs.push([x / (GRID - 1) as f32, y / (GRID - 1) as f32]);
        }
    }
    let mut indices = Vec::new();
    for j in 0..GRID - 1 {
        for i in 0..GRID - 1 {
            let a = (j * GRID + i) as u32;
            let (b, c, d) = (a + 1, a + GRID as u32, a + GRID as u32 + 1);
            indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }
    (positions, uvs, indices)
}

/// The grid as a compressed mesh stream, sequential (0) or edgebreaker (1):
/// POSITION is attribute 0, TEXCOORD_0 1.
fn compressed_grid(method: i32) -> Vec<u8> {
    use draco_core::{
        DataType, EncoderBuffer, EncoderOptions, GeometryAttributeType, Mesh, MeshEncoder,
        PointAttribute, PointIndex,
    };
    let (positions, uvs, indices) = grid();
    let mut mesh = Mesh::new();
    mesh.set_num_points(positions.len());
    for (kind, components, bytes) in [
        (
            GeometryAttributeType::Position,
            3,
            positions
                .iter()
                .flatten()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>(),
        ),
        (
            GeometryAttributeType::TexCoord,
            2,
            uvs.iter().flatten().flat_map(|v| v.to_le_bytes()).collect(),
        ),
    ] {
        let mut a = PointAttribute::new();
        a.init(kind, components, DataType::Float32, false, positions.len());
        a.buffer_mut().write(0, &bytes);
        mesh.add_attribute(a);
    }
    for [a, b, c] in indices.as_chunks::<3>().0 {
        mesh.add_face([PointIndex(*a), PointIndex(*b), PointIndex(*c)]);
    }
    let mut options = EncoderOptions::new();
    options.set_encoding_method(method);
    options.set_attribute_int(0, "quantization_bits", POSITION_BITS);
    options.set_attribute_int(1, "quantization_bits", UV_BITS);
    let mut encoder = MeshEncoder::new();
    encoder.set_mesh(mesh);
    let mut out = EncoderBuffer::new();
    encoder.encode(&options, &mut out).expect("encode");
    out.data().to_vec()
}

/// The grid as a glb triangle primitive: plain, or `stream` with its
/// accessors (indices included) pointing at no view.
fn grid_glb(stream: Option<&[u8]>) -> Vec<u8> {
    let (positions, uvs, indices) = grid();
    let mut bin = Vec::new();
    let (views, at, extension) = match stream {
        Some(stream) => {
            bin.extend_from_slice(stream);
            (
                serde_json::json!([{ "buffer": 0, "byteOffset": 0, "byteLength": stream.len() }]),
                [None, None, None],
                serde_json::json!({ "KHR_draco_mesh_compression": {
                    "bufferView": 0, "attributes": { "POSITION": 0, "TEXCOORD_0": 1 } } }),
            )
        }
        None => {
            bin.extend(positions.iter().flatten().flat_map(|v| v.to_le_bytes()));
            let u = bin.len();
            bin.extend(uvs.iter().flatten().flat_map(|v| v.to_le_bytes()));
            let i = bin.len();
            bin.extend(indices.iter().flat_map(|v| (*v as u16).to_le_bytes()));
            (
                serde_json::json!([
                    { "buffer": 0, "byteOffset": 0, "byteLength": u },
                    { "buffer": 0, "byteOffset": u, "byteLength": i - u },
                    { "buffer": 0, "byteOffset": i, "byteLength": bin.len() - i }
                ]),
                [Some(0), Some(1), Some(2)],
                serde_json::json!({}),
            )
        }
    };
    let accessor = |view: Option<usize>, component: u32, count: usize, kind: &str| {
        let mut a = serde_json::json!({ "componentType": component, "count": count, "type": kind });
        if let Some(v) = view {
            a["bufferView"] = v.into();
        }
        a
    };
    let json = serde_json::json!({
        "asset": { "version": "2.0" },
        "extensionsUsed": ["KHR_draco_mesh_compression"],
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{
            "attributes": { "POSITION": 0, "TEXCOORD_0": 1 },
            "indices": 2,
            "extensions": extension }] }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": views,
        "accessors": [
            accessor(at[0], 5126, positions.len(), "VEC3"),
            accessor(at[1], 5126, uvs.len(), "VEC2"),
            accessor(at[2], 5123, indices.len(), "SCALAR")
        ]
    });
    glb(&json, &bin)
}

fn mesh_of(glb: &[u8]) -> crate::content::DecodedMesh {
    let mut content = decode(glb, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect("decode");
    assert!(content.points.is_empty());
    assert_eq!(content.meshes.len(), 1);
    content.meshes.remove(0)
}

/// Each triangle as its corners' twin vertex ids, rotated so that the
/// smallest comes first (orientation kept), sorted.
fn triangle_set(indices: &[u32], twin_of: &[usize]) -> Vec<[usize; 3]> {
    let mut set: Vec<[usize; 3]> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let c = [
                twin_of[t[0] as usize],
                twin_of[t[1] as usize],
                twin_of[t[2] as usize],
            ];
            let first = (0..3).min_by_key(|k| c[*k]).unwrap_or(0);
            [c[first], c[(first + 1) % 3], c[(first + 2) % 3]]
        })
        .collect();
    set.sort_unstable();
    set
}

/// A compressed triangle primitive decodes to its plain twin's mesh: each
/// vertex within its grid of its twin (vertices 1 m apart, so the nearest is
/// the twin), each UV within its own grid, and the same triangles with the
/// same orientation; sequential and edgebreaker.
#[test]
fn a_compressed_triangle_primitive_decodes_to_its_twin() {
    let twin = mesh_of(&grid_glb(None));
    // The grid spans 7 m (heights within 1 m); positions are at most 7 m
    // from the origin.
    let step = 7.0 / f64::from((1u32 << POSITION_BITS) - 1);
    let bound = step / 2.0 + 4.0 * f64::from(f32::EPSILON) * (7.0 + 7.0);
    // The same law over a range of 1: three f32 operations of the encoder
    // on values up to 1 (2 · 3 ε), and the decoded UV's own f32 (ε).
    let uv_bound = 1.0 / f64::from((1u32 << UV_BITS) - 1) / 2.0 + 7.0 * f64::from(f32::EPSILON);
    let twin_uvs = twin.uvs.as_ref().expect("uvs");
    for method in [0, 1] {
        let mesh = mesh_of(&grid_glb(Some(&compressed_grid(method))));
        assert_eq!(
            mesh.positions.len(),
            twin.positions.len(),
            "method {method}"
        );
        let uvs = mesh.uvs.as_ref().expect("uvs");
        let twin_of: Vec<usize> = mesh
            .positions
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let (j, gap) = twin
                    .positions
                    .iter()
                    .map(|q| (local(*p) - local(*q)).abs().max_element())
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .expect("a twin vertex");
                assert!(gap <= bound, "method {method}, vertex {i}: {gap}");
                for k in 0..2 {
                    let d = f64::from((uvs[i][k] - twin_uvs[j][k]).abs());
                    assert!(d <= uv_bound, "method {method}, uv {i}: {d}");
                }
                j
            })
            .collect();
        let identity: Vec<usize> = (0..twin.positions.len()).collect();
        assert_eq!(
            triangle_set(&mesh.indices, &twin_of),
            triangle_set(&twin.indices, &identity),
            "method {method}: the same triangles"
        );
    }
}

/// A stream holding more triangles than its index accessor states is
/// refused before anything is allocated for them.
#[test]
fn a_compressed_mesh_claiming_more_triangles_is_refused() {
    let (_, _, indices) = grid();
    let mut glb_bytes = grid_glb(Some(&compressed_grid(0)));
    let needle = format!("\"count\":{}", indices.len());
    let fewer = format!("\"count\":{}", indices.len() - 3);
    assert_eq!(needle.len(), fewer.len());
    let at = glb_bytes
        .windows(needle.len())
        .position(|w| w == needle.as_bytes())
        .expect("the index count");
    glb_bytes[at..at + needle.len()].copy_from_slice(fewer.as_bytes());
    let err = decode(&glb_bytes, &hints(DMat4::IDENTITY, DVec3::ZERO, 0.0)).expect_err("refused");
    assert!(
        err.to_string().contains("claims more than its tile states"),
        "{err}"
    );
}
