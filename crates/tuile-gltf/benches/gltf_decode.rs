// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What decoding a glTF tile costs, stage by stage.
//!
//! Run in GitHub Actions (`gltf-bench.yml`), not on a laptop that is also
//! compiling something else. The numbers are comparable only against numbers
//! from the same runner class.
//!
//! The stages are the ones a tile actually goes through, in order, so a
//! change can be attributed:
//!
//! | stage | what it measures |
//! |---|---|
//! | `container` | splitting the glb into its chunks |
//! | `json` | that, plus deserializing the JSON into the typed model |
//! | `buffers` | resolving the buffers from the chunks |
//! | `positions/f32` | reading POSITION through the accessor API |
//! | `positions/snorm16` | the same, dequantizing |
//! | `decode` | the whole of `content::decode`: every stage above, plus the
//!   point scan, the texture pass, the node walk and the rebasing |
//!
//! `decode` minus the sum of the others is what tuile's own code costs. That
//! difference is the point of splitting them: the container appearing more
//! than once in a single decode is visible here and nowhere else.

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use glam::{DMat4, DVec3};
use tuile_core::content::ContentHints;
use tuile_core::texels::StoredPlan;
use tuile_gltf::decode;

/// Vertex counts worth telling apart: a terrain patch, a photogrammetry tile,
/// and one of the large ones that make a frame late.
const SIZES: &[usize] = &[1_089, 20_000, 200_000];

fn hints() -> ContentHints {
    ContentHints {
        world_transform: DMat4::from_translation(DVec3::new(4_200_000.0, 180_000.0, 4_780_000.0)),
        origin_ecef: DVec3::new(4_200_000.0, 180_000.0, 4_780_000.0),
        geometric_error: 16.0,
        stored: StoredPlan::OFF,
    }
}

/// A grid of `vertices` positions and the triangles over them, as a version-2
/// glb. `quantized` holds POSITION in snorm16 instead of f32.
fn tile(vertices: usize, quantized: bool) -> Vec<u8> {
    let side = (vertices as f64).sqrt().ceil() as usize;
    let mut bin: Vec<u8> = Vec::new();
    for i in 0..vertices {
        let (x, y) = (
            (i % side) as f32 / side as f32,
            (i / side) as f32 / side as f32,
        );
        let p = [x * 2.0 - 1.0, y * 2.0 - 1.0, (x * y).sin()];
        for c in p {
            if quantized {
                bin.extend_from_slice(&((c.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
            } else {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let idx_offset = bin.len();
    let mut count = 0u32;
    for row in 0..side.saturating_sub(1) {
        for col in 0..side.saturating_sub(1) {
            let a = (row * side + col) as u32;
            let (b, c, d) = (a + 1, a + side as u32, a + side as u32 + 1);
            if d as usize >= vertices {
                continue;
            }
            for i in [a, c, b, b, c, d] {
                bin.extend_from_slice(&i.to_le_bytes());
            }
            count += 6;
        }
    }

    let json = serde_json::json!({
        "asset": { "version": "2.0" },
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
            { "buffer": 0, "byteOffset": idx_offset, "byteLength": count as usize * 4 },
        ],
        "accessors": [
            { "bufferView": 0, "componentType": if quantized { 5122 } else { 5126 },
              "count": vertices, "type": "VEC3", "normalized": quantized },
            { "bufferView": 1, "componentType": 5125, "count": count, "type": "SCALAR" },
        ],
    });

    let mut json_bytes = serde_json::to_vec(&json).expect("json");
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

fn stages(c: &mut Criterion) {
    let mut group = c.benchmark_group("gltf");
    for &vertices in SIZES {
        let bytes = tile(vertices, false);
        group.throughput(Throughput::Bytes(bytes.len() as u64));

        group.bench_with_input(BenchmarkId::new("container", vertices), &bytes, |b, glb| {
            b.iter(|| gltf::Glb::from_slice(std::hint::black_box(glb)).expect("the container"));
        });
        group.bench_with_input(BenchmarkId::new("json", vertices), &bytes, |b, glb| {
            b.iter(|| {
                gltf::Gltf::from_slice_without_validation(std::hint::black_box(glb))
                    .expect("the document")
            });
        });

        let read = gltf::Gltf::from_slice_without_validation(&bytes).expect("the document");
        group.bench_with_input(BenchmarkId::new("buffers", vertices), &bytes, |b, _| {
            b.iter(|| {
                gltf::import_buffers_from_chunks(
                    std::hint::black_box(&read.document),
                    None,
                    &read.chunks,
                )
                .expect("the buffers")
            });
        });
    }
    group.finish();
}

fn attributes(c: &mut Criterion) {
    let mut group = c.benchmark_group("gltf/positions");
    for &vertices in SIZES {
        group.throughput(Throughput::Elements(vertices as u64));
        for (name, quantized) in [("f32", false), ("snorm16", true)] {
            let bytes = tile(vertices, quantized);
            let read = gltf::Gltf::from_slice_without_validation(&bytes).expect("the document");
            let buffers = gltf::import_buffers_from_chunks(&read.document, None, &read.chunks)
                .expect("the buffers");
            group.bench_function(BenchmarkId::new(name, vertices), |b| {
                b.iter(|| {
                    let mut n = 0usize;
                    for mesh in read.document.meshes() {
                        for prim in mesh.primitives() {
                            let reader = prim.reader(|buf| Some(&buffers[buf.index()]));
                            if let Some(positions) = reader.read_positions() {
                                n += positions.map(std::hint::black_box).count();
                            }
                        }
                    }
                    n
                });
            });
        }
    }
    group.finish();
}

fn whole(c: &mut Criterion) {
    let mut group = c.benchmark_group("gltf/decode");
    let hints = hints();
    for &vertices in SIZES {
        let bytes = tile(vertices, false);
        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.bench_with_input(BenchmarkId::from_parameter(vertices), &bytes, |b, glb| {
            b.iter(|| decode(std::hint::black_box(glb), &hints).expect("the tile decodes"));
        });
    }
    group.finish();
}

criterion_group!(benches, stages, attributes, whole);
criterion_main!(benches);
