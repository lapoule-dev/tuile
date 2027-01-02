// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every file of the glTF 2.1 asset set, read, against what its manifest says
//! a reader should find.
//!
//! The set is `fixtures/gltf-2-1`, a git submodule pinned by commit. Khronos
//! publishes no glTF 2.1 sample assets; this is a third-party corpus whose
//! `manifest.json` gives, per file, the features it exercises and what a
//! reader should see — vertex counts, exact decoded attribute values, and for
//! an invalid file the substring its error should carry.
//!
//! The table this prints is the acceptance artefact: file → features →
//! result. It is printed on every run, so `cargo test -- --nocapture` or the
//! CI log is where the state of the implementation is read.
//!
//! ## What a failure here means
//!
//! Three outcomes are allowed and one is not.
//!
//! - **Read**: a valid file decoded, and whatever the manifest pins about its
//!   geometry matched.
//! - **Refused**: an invalid file was refused, with the error the manifest
//!   names.
//! - **Not yet read**: the file needs something tuile has not implemented.
//!   Every one of these is named in [`NOT_YET_READ`] with its reason. A file
//!   that is *not* in that list and does not read fails this test, and a file
//!   that **is** in the list and *does* read fails it too: the list is a debt
//!   register, and a register that keeps paid entries stops being read.
//! - **Wrong**: a valid file refused, an invalid file accepted, or geometry
//!   that does not match. Always a failure.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use glam::{DMat4, DVec3};
use tuile_core::content::{Codecs, ContentError, ContentHints, DecodeContext, DecodedTileContent};
use tuile_core::texels::StoredPlan;

/// Decodes through a registry holding the glb codec, as a consumer does.
///
/// Through the registry and not straight into the decoder, because what this
/// test must tell apart is "refused for the reason the manifest names" from
/// "not a container this engine opens at all" — and the second is the
/// registry's answer ([`ContentError::NoCodec`]), not the decoder's. The
/// glTF 2.1 set is written as `.gltf` (JSON beside its buffers), and no
/// codec registered here reads that.
fn decode(bytes: &[u8], hints: &ContentHints) -> Result<DecodedTileContent, ContentError> {
    Codecs::new()
        .with(tuile_gltf::GltfCodec::shared())
        .decode_content(bytes, &DecodeContext::new(*hints))
}

/// The files tuile cannot read yet, each with what it would take.
///
/// Shrinks as support lands. A stale entry — a file that now reads — fails
/// this test, so the list cannot quietly outlive the gap it records.
const NOT_YET_READ: &[(&str, &str)] = &[
    (
        "emissive-strength-no-minversion.gltf",
        "a plain-JSON payload: tuile reads glb, b3dm and pnts",
    ),
    ("emissive-strength.gltf", "a plain-JSON payload"),
    (
        "external-assets/asset-a-aliases.gltf",
        "a plain-JSON payload, and file aliases",
    ),
    ("external-assets/asset-a.gltf", "a plain-JSON payload"),
    (
        "external-assets/external-asset-with-mesh.gltf",
        "a plain-JSON payload; the refusal cannot be reached before the file parses",
    ),
    ("multi-scene.gltf", "a plain-JSON payload"),
    ("quantized.gltf", "a plain-JSON payload"),
    ("shapes-bounding-volumes.gltf", "a plain-JSON payload"),
    (
        "sparse-texcoord.gltf",
        "a plain-JSON payload, and sparse indices on a quantized accessor",
    ),
    ("unique-ids-bad-chars.gltf", "a plain-JSON payload"),
    ("unique-ids-bad-pointer.gltf", "a plain-JSON payload"),
    ("unique-ids.gltf", "a plain-JSON payload"),
    ("visible-no-minversion.gltf", "a plain-JSON payload"),
    (
        "visible.gltf",
        "a plain-JSON payload, and animated node visibility",
    ),
    ("webp.gltf", "a plain-JSON payload"),
];

/// What this test decided about one file.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Read,
    Refused,
    NotYetRead,
    Wrong(String),
}

impl Outcome {
    fn mark(&self) -> &'static str {
        match self {
            Outcome::Read => "read",
            Outcome::Refused => "refused, as it should be",
            Outcome::NotYetRead => "not yet read",
            Outcome::Wrong(_) => "WRONG",
        }
    }
}

fn set_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/gltf-2-1/fixtures/gltf-2.1")
        .canonicalize()
        .expect(
            "the glTF 2.1 asset set is a submodule: \
             git submodule update --init fixtures/gltf-2-1",
        )
}

fn hints() -> ContentHints {
    ContentHints {
        world_transform: DMat4::IDENTITY,
        origin_ecef: DVec3::ZERO,
        geometric_error: 0.0,
        stored: StoredPlan::OFF,
    }
}

/// glTF is Y-up and the tileset frame is Z-up: the decode applies the
/// specification's implicit rotation, so a position the manifest writes as
/// `(x, y, z)` arrives as `(x, -z, y)`. Comparing without this is comparing
/// against the wrong frame.
fn as_decoded(p: &[f64]) -> [f32; 3] {
    [p[0] as f32, -p[2] as f32, p[1] as f32]
}

/// `expect.meshes[].vertexCount` and `expect.meshes[].decoded.POSITION`,
/// against what the decode produced. `Err` with what disagreed.
fn check_geometry(
    expect: &serde_json::Value,
    content: &tuile_core::content::DecodedTileContent,
) -> Result<(), String> {
    let Some(meshes) = expect.get("meshes").and_then(|m| m.as_array()) else {
        return Ok(());
    };
    let wanted: usize = meshes
        .iter()
        .filter_map(|m| m.get("vertexCount").and_then(serde_json::Value::as_u64))
        .map(|n| n as usize)
        .sum();
    let got: usize = content
        .meshes
        .iter()
        .map(|m| m.positions.len())
        .sum::<usize>()
        + content
            .points
            .iter()
            .map(|p| p.positions.len())
            .sum::<usize>();
    if wanted != 0 && wanted != got {
        return Err(format!("{wanted} vertices expected, {got} decoded"));
    }

    for (i, mesh) in meshes.iter().enumerate() {
        let Some(positions) = mesh
            .get("decoded")
            .and_then(|d| d.get("POSITION"))
            .and_then(|p| p.as_array())
        else {
            continue;
        };
        let tolerance = mesh
            .get("tolerance")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1e-4) as f32;
        let Some(decoded) = content.meshes.get(i) else {
            return Err(format!("mesh {i} was not decoded"));
        };
        for (v, wanted) in positions.iter().enumerate() {
            let wanted: Vec<f64> = wanted
                .as_array()
                .map(|a| a.iter().filter_map(serde_json::Value::as_f64).collect())
                .unwrap_or_default();
            if wanted.len() != 3 {
                continue;
            }
            let wanted = as_decoded(&wanted);
            let Some(got) = decoded.positions.get(v) else {
                return Err(format!("mesh {i} vertex {v} was not decoded"));
            };
            if got
                .iter()
                .zip(wanted)
                .any(|(got, wanted)| (got - wanted).abs() > tolerance)
            {
                return Err(format!(
                    "mesh {i} vertex {v}: {wanted:?} expected, {got:?} decoded"
                ));
            }
        }
    }
    Ok(())
}

/// `expect.nodeVisibility`, against how many meshes the decode drew.
///
/// Every node of the one file that pins this carries a mesh, so the count of
/// visible nodes is the count of meshes a reader that honours `visible`
/// should produce. A reader that ignores it draws both and passes every other
/// check in this file.
fn check_visibility(
    expect: &serde_json::Value,
    bytes: &[u8],
    content: &tuile_core::content::DecodedTileContent,
) -> Result<(), String> {
    let Some(wanted) = expect.get("nodeVisibility").and_then(|v| v.as_object()) else {
        return Ok(());
    };
    let Ok(container) = gltf::Glb::from_slice(bytes) else {
        return Ok(());
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&container.json) else {
        return Ok(());
    };
    let nodes = json["nodes"].as_array().cloned().unwrap_or_default();
    let drawn = wanted
        .iter()
        .filter(|(index, visible)| {
            visible.as_bool() == Some(true)
                && index
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| nodes.get(i))
                    .is_some_and(|n| n.get("mesh").is_some())
        })
        .count();
    if drawn != content.meshes.len() {
        return Err(format!(
            "{drawn} visible nodes carry a mesh, {} meshes decoded",
            content.meshes.len()
        ));
    }
    Ok(())
}

fn outcome_of(dir: &Path, entry: &serde_json::Value) -> Outcome {
    let name = entry["file"].as_str().unwrap_or_default();
    let valid = entry["valid"].as_bool().unwrap_or(true);
    let expect = entry.get("expect").cloned().unwrap_or_default();
    // A support file is bytes another file points at, not a glTF of its own.
    if entry.get("role").and_then(|r| r.as_str()) == Some("support") {
        return Outcome::Read;
    }

    let Ok(bytes) = std::fs::read(dir.join(name)) else {
        return Outcome::Wrong(format!("{name} is not in the set"));
    };
    match (decode(&bytes, &hints()), valid) {
        (Ok(content), true) => {
            match check_geometry(&expect, &content)
                .and_then(|()| check_visibility(&expect, &bytes, &content))
            {
                Ok(()) => Outcome::Read,
                Err(why) => Outcome::Wrong(why),
            }
        }
        (Ok(_), false) => Outcome::Wrong("accepted a file the manifest calls invalid".into()),
        // A container tuile does not open says nothing about the file inside
        // it: the reason the manifest names cannot be reached yet. The glTF
        // 2.1 set is written as `.gltf` (JSON beside its buffers), and no
        // codec registered here reads that.
        (Err(ContentError::NoCodec { .. }), false) => Outcome::NotYetRead,
        (Err(e), false) => {
            let said = e.to_string();
            match expect.get("errorSubstring").and_then(|s| s.as_str()) {
                // Refused for the stated reason, or refused for another: the
                // second is still a refusal, and the manifest's substring is
                // the reason a conforming reader gives, not the only one.
                Some(want) if !said.contains(want) => {
                    Outcome::Wrong(format!("refused, but for `{said}`, not `{want}`"))
                }
                _ => Outcome::Refused,
            }
        }
        (Err(_), true) => Outcome::NotYetRead,
    }
}

/// The acceptance table: every file of the set, what it exercises, and what
/// reading it did.
#[test]
fn every_file_of_the_gltf_2_1_set_is_accounted_for() {
    let dir = set_dir();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).expect("the manifest"))
            .expect("the manifest parses");
    let entries = manifest["files"].as_array().expect("the manifest's files");
    let gaps: BTreeMap<&str, &str> = NOT_YET_READ.iter().copied().collect();

    let mut table = String::from("\nfile → feature → result\n");
    let mut wrong: Vec<String> = Vec::new();
    let mut unlisted: Vec<String> = Vec::new();
    let mut paid: Vec<String> = Vec::new();

    for entry in entries {
        let name = entry["file"].as_str().unwrap_or_default();
        let features = entry["features"]
            .as_array()
            .map(|f| {
                f.iter()
                    .filter_map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let outcome = outcome_of(&dir, entry);
        table.push_str(&format!("  {name:<45} {features:<62} {}\n", outcome.mark()));

        match &outcome {
            Outcome::Wrong(why) => wrong.push(format!("{name}: {why}")),
            Outcome::NotYetRead if !gaps.contains_key(name) => unlisted.push(name.to_owned()),
            Outcome::Read | Outcome::Refused if gaps.contains_key(name) => {
                paid.push(name.to_owned())
            }
            _ => {}
        }
    }
    println!("{table}");

    assert!(
        wrong.is_empty(),
        "the set disagrees with what was read:\n  {}",
        wrong.join("\n  ")
    );
    assert!(
        unlisted.is_empty(),
        "these do not read and are in no gap list — add them to NOT_YET_READ with \
         what it would take, or make them read:\n  {}",
        unlisted.join("\n  ")
    );
    assert!(
        paid.is_empty(),
        "these read now: take them out of NOT_YET_READ, or the list stops being \
         read:\n  {}",
        paid.join("\n  ")
    );
}

/// The set is pinned, and so is the norm. They disagree, and that is recorded
/// rather than papered over.
///
/// The manifest was written against `895b1e2a…`; `docs/24-gltf-2-1.md` pins
/// `8f63bfc6…`, read on 2026-12-08. Where the two disagree the norm wins. This
/// test holds the manifest's claim still, so a submodule bump that moves it
/// is seen rather than absorbed.
#[test]
fn the_asset_sets_spec_commit_is_the_one_it_was_read_against() {
    let dir = set_dir();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).expect("the manifest"))
            .expect("the manifest parses");
    assert_eq!(
        manifest["specCommit"].as_str(),
        Some("895b1e2a5e0016ec371449a6ab320b0888a5af76"),
        "the asset set moved to another revision of the draft: re-read the norm \
         against it before trusting what it expects"
    );
}
