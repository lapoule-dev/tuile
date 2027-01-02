// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

//! What a KTX 2.0 texture saves a tile, measured on a public model: the same
//! base-colour texture as PNG and as UASTC in KTX 2.0.
//!
//! Reads the Khronos sample assets from `samples/gltf-sample-assets` (the
//! submodule), or from the directory `TUILE_SAMPLES` names; **skips by name**
//! when they are absent (CI does not fetch submodules). Run with
//! `--nocapture` to read the table.

use std::path::PathBuf;
use std::time::Instant;

use tuile_core::images::decode_image;
use tuile_core::texels::{ImageryEncode, ImageryFormat, ImageryPlan, StoredPlan, Texels};

fn samples() -> Option<PathBuf> {
    let root = std::env::var_os("TUILE_SAMPLES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples"));
    let model = root.join("gltf-sample-assets/Models/AnisotropyBarnLamp");
    model.is_dir().then_some(model)
}

const BC7: StoredPlan = StoredPlan {
    uastc: ImageryFormat::Bc7,
    keep_bc7: true,
    keep_astc: false,
};

struct Row {
    label: &'static str,
    downloaded: usize,
    crossing: u64,
    held: u64,
    transient: u64,
    cpu_ms: f64,
}

#[test]
#[ignore = "texcomp 0.4.0 refuses the reference tools' supercompressed UASTC (bytesPlane0 = 0); un-ignore with the texcomp fix"]
fn a_ktx2_texture_against_the_same_png() {
    let Some(model) = samples() else {
        eprintln!(
            "SKIPPED a_ktx2_texture_against_the_same_png: the Khronos sample assets are \
             not checked out (git submodule update --init samples/gltf-sample-assets, \
             or set TUILE_SAMPLES)"
        );
        return;
    };
    let png = std::fs::read(model.join("glTF/AnisotropyBarnLamp_basecolor.png")).expect("png");
    let ktx = std::fs::read(model.join("glTF-KTX-BasisU/AnisotropyBarnLamp_basecolor.ktx2"))
        .expect("ktx2");
    let time = |bytes: &[u8], plan: StoredPlan| {
        let start = Instant::now();
        let texture = decode_image(bytes, plan).expect("decodes");
        (texture, start.elapsed().as_secs_f64() * 1e3)
    };

    let mut rows = Vec::new();
    // PNG, uploaded as RGBA8 (an interactive consumer that did not opt in).
    let (t, ms) = time(&png, StoredPlan::OFF);
    let c = t.cost();
    rows.push(Row {
        label: "PNG, held RGBA8",
        downloaded: png.len(),
        crossing: c.transfer.0,
        held: c.gpu.0,
        transient: c.transient.0,
        cpu_ms: ms,
    });
    // PNG, encoded to BC7 by the GPU at upload (the imagery path): RGBA8
    // crosses, is held while the encode runs (the transient), and the blocks
    // are what stays. Read off the budget's own fields, as a drape's are.
    let planned = t.planned(ImageryPlan {
        target: ImageryFormat::Bc7,
        encode: ImageryEncode::Gpu,
    });
    let c = planned.cost();
    let held = c.compresses_to().expect("a GPU-encoded texture compresses");
    rows.push(Row {
        label: "PNG, GPU-encoded to BC7",
        downloaded: png.len(),
        crossing: c.transfer.0,
        held: held.0,
        transient: c.gpu.0,
        cpu_ms: ms,
    });
    // KTX 2.0 UASTC, unpacked (plan off).
    let (t, ms) = time(&ktx, StoredPlan::OFF);
    let c = t.cost();
    rows.push(Row {
        label: "KTX2 UASTC, unpacked RGBA8",
        downloaded: ktx.len(),
        crossing: c.transfer.0,
        held: c.gpu.0,
        transient: c.transient.0,
        cpu_ms: ms,
    });
    // KTX 2.0 UASTC, transcoded to the device's blocks.
    let (t, ms) = time(&ktx, BC7);
    assert!(matches!(t.texels, Texels::Blocks { .. }));
    let c = t.cost();
    rows.push(Row {
        label: "KTX2 UASTC, transcoded to BC7",
        downloaded: ktx.len(),
        crossing: c.transfer.0,
        held: c.gpu.0,
        transient: c.transient.0,
        cpu_ms: ms,
    });

    eprintln!(
        "{:<32}{:>12}{:>12}{:>12}{:>12}{:>10}",
        "2048x2048 base colour", "downloaded", "crossing", "held", "transient", "cpu ms"
    );
    for r in &rows {
        eprintln!(
            "{:<32}{:>12}{:>12}{:>12}{:>12}{:>10.1}",
            r.label, r.downloaded, r.crossing, r.held, r.transient, r.cpu_ms
        );
    }
    let (rgba, gpu_encoded, blocks) = (&rows[0], &rows[1], &rows[3]);
    // Held: a quarter, and what crosses is the same quarter, where the GPU
    // encode crosses RGBA8 and holds a transient while it runs.
    assert!(blocks.held * 3 < rgba.held);
    assert_eq!(blocks.crossing, blocks.held);
    assert_eq!(blocks.transient, 0);
    assert!(gpu_encoded.crossing > blocks.crossing);
    assert!(gpu_encoded.transient > 0);
    assert_eq!(gpu_encoded.held, blocks.held);
}
