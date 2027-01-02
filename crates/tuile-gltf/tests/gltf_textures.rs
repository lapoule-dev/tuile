// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

//! The textures of a glTF tile, read from real files written by the
//! encoders (`tests/fixtures/gltf-textures/README.md`).

use glam::{DMat4, DVec3};
use texcomp::ktx2;
use tuile_core::content::{ContentError, ContentHints, DecodedTileContent};
use tuile_core::images::{decode_image, TextureError};
use tuile_core::texels::{BlockFormat, ImageryFormat, StoredPlan, Texels};
use tuile_gltf::{decode, decode_with_report};

const PNG: &[u8] = include_bytes!("fixtures/gltf-textures/png.glb");
const WEBP: &[u8] = include_bytes!("fixtures/gltf-textures/webp.glb");
const UASTC: &[u8] = include_bytes!("fixtures/gltf-textures/uastc.glb");
const UASTC_ZSTD: &[u8] = include_bytes!("fixtures/gltf-textures/uastc-zstd.glb");
const ETC1S: &[u8] = include_bytes!("fixtures/gltf-textures/etc1s.glb");
const ETC1S_WITH_PNG: &[u8] = include_bytes!("fixtures/gltf-textures/etc1s-with-png.glb");
const REQUIRED_UNKNOWN: &[u8] = include_bytes!("fixtures/gltf-textures/required-unknown.glb");

fn hints(stored: StoredPlan) -> ContentHints {
    ContentHints {
        world_transform: DMat4::IDENTITY,
        origin_ecef: DVec3::ZERO,
        geometric_error: 0.0,
        stored,
    }
}

/// A device that samples BC7: UASTC transcoded to it, stored BC7 kept.
const BC7: StoredPlan = StoredPlan {
    uastc: ImageryFormat::Bc7,
    keep_bc7: true,
    keep_astc: false,
};
/// A device that samples ASTC 4×4 only.
const ASTC: StoredPlan = StoredPlan {
    uastc: ImageryFormat::Astc4x4,
    keep_bc7: false,
    keep_astc: true,
};

fn rgba(content: &DecodedTileContent, slot: usize) -> &[u8] {
    match &content.textures[slot].texels {
        Texels::Rgba8 { pixels, .. } => pixels,
        Texels::Blocks { .. } => panic!("blocks, not RGBA8"),
    }
}

/// Mean absolute difference per channel, 0..255.
fn mean_error(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(x.abs_diff(*y)))
        .sum::<f64>()
        / a.len() as f64
}

/// The KTX 2.0 file a fixture glb holds, cut out of its binary chunk.
fn ktx2_in(glb: &[u8]) -> &[u8] {
    let at = glb
        .windows(12)
        .position(|w| w == tuile_core::stored::KTX2_IDENTIFIER)
        .expect("a KTX 2.0 file in the glb");
    &glb[at..]
}

#[test]
fn a_png_texture_is_rgba8_as_before() {
    let (content, report) = decode_with_report(PNG, &hints(StoredPlan::OFF)).expect("decodes");
    assert!(report.refused_textures.is_empty());
    assert_eq!(content.meshes.len(), 1);
    assert_eq!(content.meshes[0].material.base_color_texture, Some(0));
    assert_eq!(content.textures.len(), 1);
    assert_eq!(
        (content.textures[0].width, content.textures[0].height),
        (256, 256)
    );
    assert_eq!(rgba(&content, 0).len(), 256 * 256 * 4);
}

/// Seen red: the glTF reader failed the whole tile on an image it did not
/// know (`UnsupportedImageEncoding`).
#[test]
fn a_webp_texture_is_decoded_and_close_to_its_png() {
    let png = decode(PNG, &hints(StoredPlan::OFF)).expect("png");
    let (webp, report) = decode_with_report(WEBP, &hints(StoredPlan::OFF)).expect("webp tile");
    assert!(report.refused_textures.is_empty(), "{report:?}");
    assert_eq!(webp.meshes[0].material.base_color_texture, Some(0));
    assert_eq!(
        (webp.textures[0].width, webp.textures[0].height),
        (256, 256)
    );
    // Lossy at quality 90: close, not equal.
    let error = mean_error(rgba(&png, 0), rgba(&webp, 0));
    assert!(error < 4.0, "mean error {error}");
}

/// Seen red: same failure for a KTX 2.0 image, and a texture whose only
/// source is the extension's panicked the material's `source()`.
#[test]
fn a_uastc_texture_unpacks_to_rgba8_when_the_plan_holds_no_blocks() {
    let png = decode(PNG, &hints(StoredPlan::OFF)).expect("png");
    let (uastc, report) = decode_with_report(UASTC, &hints(StoredPlan::OFF)).expect("tile");
    assert!(report.refused_textures.is_empty(), "{report:?}");
    assert_eq!(uastc.meshes[0].material.base_color_texture, Some(0));
    assert_eq!(
        (uastc.textures[0].width, uastc.textures[0].height),
        (256, 256)
    );
    let error = mean_error(rgba(&png, 0), rgba(&uastc, 0));
    assert!(error < 6.0, "mean error {error}");
}

#[test]
fn a_uastc_texture_goes_to_the_devices_blocks_with_its_mips_and_never_through_rgba8() {
    for (plan, want) in [(BC7, BlockFormat::Bc7), (ASTC, BlockFormat::Astc4x4)] {
        let content = decode(UASTC, &hints(plan)).expect("tile");
        let texture = &content.textures[0];
        let Texels::Blocks { format, levels } = &texture.texels else {
            panic!("RGBA8: UASTC was unpacked and would be encoded again");
        };
        assert_eq!(*format, want);
        // 256 down to 1: nine levels, each in whole 16-byte blocks.
        assert_eq!(levels.len(), 9);
        assert_eq!(levels[0].len(), 64 * 64 * 16);
        // What is charged is what crosses and what is held: the blocks,
        // with no encode behind them and nothing held while one runs.
        let cost = texture.cost();
        assert_eq!(cost.gpu.0 as usize, texture.texels.byte_len());
        assert_eq!(cost.transfer, cost.gpu);
        assert_eq!(cost.transient.0, 0);
        assert_eq!(cost.encode_blocks, 0);
        // 1 byte a texel (BC7/ASTC 4x4 are 8 bits per texel) plus the chain,
        // against 4 bytes a texel and the chain as RGBA8.
        let rgba8 = decode(UASTC, &hints(StoredPlan::OFF))
            .expect("tile")
            .textures[0]
            .cost();
        assert!(cost.gpu.0 * 3 < rgba8.gpu.0, "{cost:?} against {rgba8:?}");
    }
}

#[test]
fn zstandard_supercompression_reads_to_the_same_blocks() {
    let plain = decode(UASTC, &hints(BC7)).expect("plain");
    let zstd = decode(UASTC_ZSTD, &hints(BC7)).expect("zstd");
    let (Texels::Blocks { levels: a, .. }, Texels::Blocks { levels: b, .. }) =
        (&plain.textures[0].texels, &zstd.textures[0].texels)
    else {
        panic!("blocks");
    };
    assert_eq!(a, b);
}

/// Seen red: the first ETC1S texture failed its whole tile, for ever.
#[test]
fn a_texture_nothing_transcodes_is_refused_by_name_and_the_tile_is_drawn() {
    let (content, report) = decode_with_report(ETC1S, &hints(BC7)).expect("the tile still decodes");
    assert_eq!(content.meshes.len(), 1, "the geometry is drawn");
    let refused = &report.refused_textures;
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].texture, 0);
    let TextureError::Ktx2(why) = &refused[0].error else {
        panic!("{:?}", refused[0].error);
    };
    assert!(why.contains("ETC1S"), "{why}");
    // Never black: the slate, held as RGBA8.
    let slot = content.meshes[0]
        .material
        .base_color_texture
        .expect("a texture");
    assert_eq!(
        rgba(&content, slot)[..4],
        tuile_core::content::STAND_IN_RGBA[..]
    );
}

#[test]
fn a_core_source_beside_a_texture_nothing_transcodes_is_the_way_out() {
    let png = decode(PNG, &hints(StoredPlan::OFF)).expect("png");
    let (content, report) = decode_with_report(ETC1S_WITH_PNG, &hints(BC7)).expect("tile");
    assert!(report.refused_textures.is_empty(), "{report:?}");
    let slot = content.meshes[0]
        .material
        .base_color_texture
        .expect("a texture");
    assert_eq!(rgba(&content, slot), rgba(&png, 0));
}

#[test]
fn a_required_extension_that_is_not_implemented_is_refused_by_name() {
    match decode(REQUIRED_UNKNOWN, &hints(StoredPlan::OFF)) {
        Err(ContentError::Required { format, name }) => {
            assert_eq!(format, "glb");
            assert_eq!(name, "EXT_texture_future");
        }
        other => panic!("{other:?}"),
    }
}

/// A KTX 2.0 file holding BC7 or ASTC, made by transcoding the fixture's
/// UASTC blocks and written by texcomp: not an encoder's output, said here.
fn stored_blocks(format: BlockFormat) -> Vec<u8> {
    let tex = ktx2::read(ktx2_in(UASTC)).expect("reads");
    let levels: Vec<Vec<u8>> = tex
        .levels
        .iter()
        .map(|src| {
            let mut out = vec![0; src.len()];
            match format {
                BlockFormat::Bc7 => texcomp::uastc::transcode_to_bc7(src, &mut out),
                BlockFormat::Astc4x4 => texcomp::uastc::transcode_to_astc_4x4(src, &mut out),
            }
            .expect("transcodes");
            out
        })
        .collect();
    let f = match format {
        BlockFormat::Bc7 => ktx2::Format::Bc7,
        BlockFormat::Astc4x4 => ktx2::Format::Astc4x4,
    };
    ktx2::write(&ktx2::Texture::new(
        f, tex.srgb, tex.width, tex.height, levels,
    ))
    .expect("writes")
}

#[test]
fn stored_bc7_and_astc_are_kept_as_they_are_when_the_device_holds_them() {
    for (format, plan) in [(BlockFormat::Bc7, BC7), (BlockFormat::Astc4x4, ASTC)] {
        let file = stored_blocks(format);
        let texture = decode_image(&file, plan).expect("kept");
        let Texels::Blocks {
            format: got,
            levels,
        } = &texture.texels
        else {
            panic!("not blocks");
        };
        assert_eq!(*got, format);
        assert_eq!(levels.len(), 9, "the file's mips, as they are");
        // Refused, by name, where the device cannot hold them.
        let refused = decode_image(&file, StoredPlan::OFF).expect_err("not held");
        assert!(matches!(refused, TextureError::Ktx2(_)), "{refused:?}");
    }
}

#[test]
fn blocks_of_a_size_that_is_not_whole_blocks_are_unpacked_not_uploaded() {
    // 6 x 6 texels: two blocks across and down, the edge ones partly outside.
    let blocks = vec![0u8; 4 * 16];
    let file = ktx2::write(&ktx2::Texture::new(
        ktx2::Format::Astc4x4,
        true,
        6,
        6,
        vec![blocks],
    ))
    .expect("writes");
    // Stored ASTC cannot be decoded here: refused, not uploaded misaligned.
    assert!(decode_image(&file, ASTC).is_err());
}

/// Whatever the bytes, a texture is read or refused: never a panic.
#[test]
fn malformed_input_gives_a_typed_error_and_never_a_panic() {
    for glb in [PNG, WEBP, UASTC, UASTC_ZSTD, ETC1S, ETC1S_WITH_PNG] {
        // Every truncation on a stride, and a byte flipped on the same stride.
        for end in (0..glb.len()).step_by(1009) {
            let _ = decode(&glb[..end], &hints(BC7));
        }
        for at in (0..glb.len()).step_by(701) {
            let mut bytes = glb.to_vec();
            bytes[at] ^= 0xA5;
            let _ = decode(&bytes, &hints(BC7));
        }
    }
    for junk in [
        &b""[..],
        b"\x89PNG\r\n\x1a\n",
        b"RIFF\0\0\0\0WEBP",
        &tuile_core::stored::KTX2_IDENTIFIER,
    ] {
        assert!(decode_image(junk, BC7).is_err());
    }
}

/// A claim of a huge image in a few bytes is refused by the limits, not
/// allocated.
#[test]
fn an_image_that_claims_too_much_is_refused() {
    // A PNG header (IHDR) of 60000 x 60000 and nothing behind it.
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&60_000u32.to_be_bytes());
    png.extend_from_slice(&60_000u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    assert!(decode_image(&png, StoredPlan::OFF).is_err());
}

const REAL_UASTC: &[u8] =
    include_bytes!("fixtures/gltf-textures/khronos/StainedGlassLamp_bulbs_occlusion.ktx2");
const REAL_ETC1S: &[u8] =
    include_bytes!("fixtures/gltf-textures/khronos/StainedGlassLamp_hardware_basecolor.ktx2");

/// A texture an asset's authors wrote with their own encoder, not ours.
///
/// The reference tools write a plane size of 0 in the descriptor of a
/// supercompressed file; texcomp 0.4.0 refuses it ("bytesPlane does not match
/// the format"). Seen red on this file; the texcomp fix (accept 0 when the
/// file is supercompressed) makes it pass, and this is un-ignored with the
/// texcomp tag that carries it.
#[test]
#[ignore = "texcomp 0.4.0 refuses the reference tools' supercompressed UASTC (bytesPlane0 = 0); un-ignore with the texcomp fix"]
fn a_real_zstandard_uastc_file_is_transcoded_to_the_devices_blocks() {
    let texture = decode_image(REAL_UASTC, BC7).expect("reads");
    assert_eq!((texture.width, texture.height), (256, 256));
    let Texels::Blocks { format, levels } = &texture.texels else {
        panic!("not blocks");
    };
    assert_eq!(*format, BlockFormat::Bc7);
    assert_eq!(levels.len(), 9);
    let unpacked = decode_image(REAL_UASTC, StoredPlan::OFF).expect("unpacks");
    assert!(matches!(unpacked.texels, Texels::Rgba8 { .. }));
}

#[test]
fn a_real_etc1s_file_is_refused_by_name() {
    match decode_image(REAL_ETC1S, BC7) {
        Err(TextureError::Ktx2(why)) => {
            assert!(why.contains("ETC1S"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}
