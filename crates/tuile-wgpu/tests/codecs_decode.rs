// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **The registry this binding wires really decodes.**
//!
//! `tuile-core` ships no content codec. That is the right arrangement — the
//! core knows no format, a host registers what it wants — and it moves a risk
//! rather than removing it: a host that registers nothing, or registers the
//! container and not its payload, fetches every tile and draws none. No
//! compiler catches it, and no counter distinguishes it from a scene that
//! genuinely holds nothing.
//!
//! So a binding that draws proves, in CI, on every pull request, that the
//! registry it wires reads the formats it claims to read. This is that proof
//! for the one binding in this repository that opens a 3D Tiles session
//! (`examples/snapshot.rs`): the same registry, against real payloads, with
//! the geometry and the texture checked out the other side.
//!
//! What it does not cover: the viewer and the film live in repositories of
//! their own now, and each owes this same test of its own registry.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use tuile_core::content::{Codecs, ContentError, ContentHints, DecodeContext};
use tuile_core::texels::StoredPlan;

/// The registry `examples/snapshot.rs` wires. Declared once, here, so the
/// example and its proof cannot drift apart.
fn snapshot_codecs() -> Codecs {
    Codecs::new()
        .with(tuile_gltf::GltfCodec::shared())
        .with(tuile_b3dm::codec::B3dmCodec::shared())
        .with(tuile_pnts::codec::PntsCodec::shared())
}

fn hints() -> ContentHints {
    ContentHints {
        world_transform: glam::DMat4::IDENTITY,
        origin_ecef: glam::DVec3::ZERO,
        geometric_error: 0.0,
        stored: StoredPlan::OFF,
    }
}

/// A real textured glb, as a producer writes one: the glTF crate's own
/// `SimpleTexture` sample, repacked (see the fixture's README).
fn textured_glb() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tuile-gltf/tests/fixtures/gltf-textures/png.glb");
    std::fs::read(&path).unwrap_or_else(|e| panic!("the glb fixture at {}: {e}", path.display()))
}

/// A point tile of three points, as the legacy format writes one.
fn pnts_tile() -> Vec<u8> {
    let mut body = Vec::new();
    for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        for c in p {
            body.extend_from_slice(&c.to_le_bytes());
        }
    }
    tuile_pnts::encode(
        r#"{"POINTS_LENGTH":3,"POSITION":{"byteOffset":0}}"#,
        &body,
        "{}",
        &[],
    )
}

/// **Every format this binding registers decodes, and what comes out is
/// drawable.**
///
/// A registry is only as good as what it reads. Asserting that three codecs
/// are registered proves nothing: the guard has to put real bytes of each
/// format in and find geometry on the other side.
#[test]
fn the_registry_this_binding_wires_decodes_every_format_it_registers() {
    let codecs = snapshot_codecs();
    assert_eq!(codecs.names(), vec!["glb", "b3dm", "pnts"]);
    let cx = DecodeContext::new(hints());

    // glb: a mesh, and the texture it owns.
    let glb = textured_glb();
    assert_eq!(codecs.format(&glb).expect("named").0, "glb");
    let content = codecs.decode_content(&glb, &cx).expect("the glb decodes");
    assert!(!content.meshes.is_empty(), "a glb decodes to geometry");
    assert!(
        content.meshes.iter().any(|m| !m.positions.is_empty()),
        "and the geometry has vertices"
    );
    assert!(
        !content.textures.is_empty(),
        "and the texture it carries comes out with it"
    );

    // b3dm: the same glb in the legacy container. It decodes only because
    // the registry follows the container to the codec that reads its
    // payload — which is the whole reason a codec may answer "unwrapped".
    let b3dm = tuile_b3dm::encode(&glb, r#"{"BATCH_LENGTH":0}"#);
    assert_eq!(codecs.format(&b3dm).expect("named").0, "b3dm");
    let wrapped = codecs.decode_content(&b3dm, &cx).expect("the b3dm decodes");
    assert_eq!(
        wrapped.meshes.len(),
        content.meshes.len(),
        "a b3dm draws what the glb it holds draws"
    );

    // pnts: the legacy point tile, which unwraps to nothing.
    let pnts = pnts_tile();
    assert_eq!(codecs.format(&pnts).expect("named").0, "pnts");
    let cloud = codecs.decode_content(&pnts, &cx).expect("the pnts decodes");
    assert_eq!(cloud.points.len(), 1, "a pnts tile decodes to one cloud");
    assert_eq!(cloud.points[0].positions.len(), 3);
}

/// **A registry this binding did not wire refuses by name, and says how many
/// codecs it had.**
///
/// The failure mode this whole arrangement creates is a host that registers
/// nothing. It must be loud, and it must be loud in the words an operator
/// can act on: what arrived, and that nothing was registered to read it.
#[test]
fn an_unwired_registry_refuses_rather_than_drawing_nothing() {
    let cx = DecodeContext::new(hints());
    let glb = textured_glb();

    let nothing = Codecs::new();
    let refused = nothing
        .decode(&glb, &cx)
        .expect_err("nothing is registered");
    assert!(matches!(refused, ContentError::NoCodec { .. }));
    let said = refused.to_string();
    assert!(said.contains("glTF"), "what arrived is named: {said}");
    assert!(said.contains("0 registered"), "the count is said: {said}");

    // And the half-wired case: the container registered, its payload not.
    let half = Codecs::new().with(tuile_b3dm::codec::B3dmCodec::shared());
    let b3dm = tuile_b3dm::encode(&glb, r#"{"BATCH_LENGTH":0}"#);
    let refused = half.decode(&b3dm, &cx).expect_err("no codec reads a glb");
    assert!(
        refused.to_string().contains("glTF"),
        "the payload nothing read is named, not the container: {refused}"
    );
}

/// **A 3D Tiles session cannot be opened over an empty registry.**
///
/// The last line of the guard, and the cheapest: refused before a single
/// request is spent, because a session that fetches every tile and decodes
/// none is one nobody meant to ask for.
#[test]
fn a_session_over_an_empty_registry_is_refused() {
    let tileset = tuile_core::Tileset::from_json_bytes(
        br#"{ "asset": { "version": "1.1" }, "geometricError": 8,
              "root": { "boundingVolume": { "sphere": [0,0,0,1] },
                        "geometricError": 0, "content": { "uri": "a.glb" } } }"#,
        &url::Url::parse("file:///t/tileset.json").expect("url"),
    )
    .expect("a tileset");
    let opened = tuile_core::runtime::in_process(
        tileset,
        std::sync::Arc::new(tuile_core::fetch::FsFetcher),
        Codecs::new(),
        tuile_core::Config::default(),
        tuile_core::budget::BudgetConfig::batch(),
    );
    match opened {
        Err(tuile_core::runtime::SessionError::NoCodecs) => {}
        Ok(_) => panic!("a session with no codec was opened"),
        Err(e) => panic!("refused for the wrong reason: {e}"),
    }
}
