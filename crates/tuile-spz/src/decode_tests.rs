// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The reader, read against bytes assembled here.
//!
//! Every number a test expects is worked out from the format's own
//! arithmetic and written as a literal, so that the test says what the bytes
//! mean rather than repeating what the reader does with them.

use super::*;
use std::io::Write;

/// The runs of a stream, each one as many bytes as the splats need.
#[derive(Default)]
struct Runs {
    positions: Vec<u8>,
    alphas: Vec<u8>,
    colours: Vec<u8>,
    scales: Vec<u8>,
    rotations: Vec<u8>,
    harmonics: Vec<u8>,
}

/// Assembles a stream: the header the arguments describe, then the runs in
/// the order the format writes them.
fn stream(
    version: u32,
    splats: u32,
    degree: u8,
    fractional_bits: u8,
    flags: u8,
    runs: &Runs,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&splats.to_le_bytes());
    out.extend_from_slice(&[degree, fractional_bits, flags, 0]);
    for run in [
        &runs.positions,
        &runs.alphas,
        &runs.colours,
        &runs.scales,
        &runs.rotations,
        &runs.harmonics,
    ] {
        out.extend_from_slice(run);
    }
    out
}

/// One version 2 splat at the origin, fully solid, mid-grey, unit scale and
/// a near-identity rotation: the shape the other tests vary.
fn one_splat() -> Runs {
    Runs {
        positions: vec![0; 9],
        alphas: vec![255],
        colours: vec![128, 128, 128],
        // 160 / 16 - 10 = 0, and e⁰ is 1.
        scales: vec![160, 160, 160],
        rotations: vec![128, 128, 128],
        harmonics: Vec::new(),
    }
}

fn gzipped(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).expect("deflate");
    encoder.finish().expect("finish")
}

#[test]
fn a_degree_says_how_many_coefficients_sit_above_the_direct_term() {
    assert_eq!(dimensions_for_degree(0), 0);
    assert_eq!(dimensions_for_degree(1), 3);
    assert_eq!(dimensions_for_degree(2), 8);
    assert_eq!(dimensions_for_degree(3), 15);
}

#[test]
fn a_stream_that_does_not_open_on_ngsp_is_refused_by_what_it_opens_on() {
    let error = decode_plain(&[0u8; 32]).expect_err("refused");
    assert!(matches!(error, SpzError::NotSpz(0)), "{error}");
    // A glTF buffer handed in by mistake says so too, rather than being read
    // as a cloud of nonsense.
    let error = decode_plain(b"glTF\x02\x00\x00\x00____________").expect_err("refused");
    assert!(matches!(error, SpzError::NotSpz(_)), "{error}");
}

#[test]
fn version_four_is_refused_by_name_and_not_guessed_at() {
    let bytes = stream(4, 0, 0, 12, 0, &Runs::default());
    let error = decode_plain(&bytes).expect_err("refused");
    assert!(matches!(error, SpzError::Version(4)), "{error}");
}

#[test]
fn a_header_that_asks_for_more_than_is_there_says_both_numbers() {
    // Ten splats of version 2 at degree 0 need 10 × (9 + 1 + 3 + 3 + 3) = 190
    // bytes after the header.
    let bytes = stream(2, 10, 0, 12, 0, &one_splat());
    let error = decode_plain(&bytes).expect_err("refused");
    match error {
        SpzError::Truncated {
            claimed,
            needed,
            held,
        } => {
            assert_eq!((claimed, needed), (10, 206));
            assert_eq!(held, bytes.len());
        }
        other => panic!("{other}"),
    }
}

#[test]
fn a_degree_above_three_is_refused() {
    let bytes = stream(3, 0, 4, 12, 0, &Runs::default());
    let error = decode_plain(&bytes).expect_err("refused");
    assert!(matches!(error, SpzError::Degree(4)), "{error}");
}

#[test]
fn a_gzip_member_and_the_bytes_inside_it_read_the_same() {
    let bytes = stream(2, 1, 0, 12, 0, &one_splat());
    let plain = decode_plain(&bytes).expect("plain");
    let member = decode(&gzipped(&bytes)).expect("gzipped");
    assert_eq!(plain, member);
    assert_eq!(member.len(), 1);
    assert!(!member.is_empty());
}

#[test]
fn a_position_is_a_signed_fixed_point_number_with_the_point_where_the_header_says() {
    let mut runs = one_splat();
    // 4096 and −4096, at twelve fractional bits: one metre either way. The
    // third stays at zero.
    runs.positions = vec![0x00, 0x10, 0x00, 0x00, 0xf0, 0xff, 0x00, 0x00, 0x00];
    let cloud = decode_plain(&stream(2, 1, 0, 12, 0, &runs)).expect("decode");
    assert_eq!(cloud.positions, vec![[1.0, -1.0, 0.0]]);

    // The same bytes at eleven fractional bits are twice as far out: the
    // header, not the reader, decides where the point sits.
    let cloud = decode_plain(&stream(2, 1, 0, 11, 0, &runs)).expect("decode");
    assert_eq!(cloud.positions, vec![[2.0, -2.0, 0.0]]);
}

#[test]
fn a_version_one_stream_holds_its_positions_as_half_floats() {
    let mut runs = one_splat();
    runs.positions = Vec::new();
    for v in [1.0f32, -2.5, 0.5] {
        runs.positions
            .extend_from_slice(&half::f16::from_f32(v).to_le_bytes());
    }
    runs.rotations = vec![128, 128, 128];
    let cloud = decode_plain(&stream(1, 1, 0, 12, 0, &runs)).expect("decode");
    assert_eq!(cloud.positions, vec![[1.0, -2.5, 0.5]]);
}

#[test]
fn an_opacity_is_read_straight_because_the_sigmoid_was_applied_when_it_was_written() {
    let mut runs = one_splat();
    runs.alphas = vec![255];
    assert_eq!(
        decode_plain(&stream(2, 1, 0, 12, 0, &runs))
            .expect("decode")
            .opacities,
        vec![1.0]
    );
    runs.alphas = vec![0];
    assert_eq!(
        decode_plain(&stream(2, 1, 0, 12, 0, &runs))
            .expect("decode")
            .opacities,
        vec![0.0]
    );
}

#[test]
fn a_scale_byte_is_the_logarithm_of_the_scale_the_uncompressed_form_would_carry() {
    let mut runs = one_splat();
    // 160 → e⁰; 176 → e¹; 144 → e⁻¹.
    runs.scales = vec![160, 176, 144];
    let [x, y, z] = decode_plain(&stream(2, 1, 0, 12, 0, &runs))
        .expect("decode")
        .scales[0];
    assert!((x - 1.0).abs() < 1e-6, "{x}");
    assert!((y - std::f32::consts::E).abs() < 1e-5, "{y}");
    assert!((z - 1.0 / std::f32::consts::E).abs() < 1e-6, "{z}");
}

#[test]
fn a_colour_byte_is_the_direct_term_on_the_formats_wider_scale() {
    let mut runs = one_splat();
    // 195 is as near white as a byte gets: 0.5 + SH_C0 × 1.7647 = 0.9978.
    runs.colours = vec![195, 128, 60];
    let [r, g, b] = decode_plain(&stream(2, 1, 0, 12, 0, &runs))
        .expect("decode")
        .sh0[0];
    const SH_C0: f32 = 0.282_094_79;
    assert!((0.5 + SH_C0 * r - 0.9978).abs() < 1e-3, "{r}");
    assert!((0.5 + SH_C0 * g - 0.5037).abs() < 1e-3, "{g}");
    assert!((0.5 + SH_C0 * b - 0.0022).abs() < 1e-3, "{b}");
}

#[test]
fn a_harmonic_byte_is_centred_on_a_hundred_and_twenty_eight() {
    let mut runs = one_splat();
    runs.harmonics = vec![128, 255, 0, 192, 64, 128, 128, 128, 128];
    let cloud = decode_plain(&stream(2, 1, 1, 12, 0, &runs)).expect("decode");
    assert_eq!(cloud.sh_degree, 1);
    // Three coefficients, red green and blue each: nine numbers.
    assert_eq!(cloud.sh_rest.len(), 9);
    assert_eq!(cloud.sh_rest[0], 0.0);
    assert_eq!(cloud.sh_rest[1], 127.0 / 128.0);
    assert_eq!(cloud.sh_rest[2], -1.0);
    assert_eq!(cloud.sh_rest[3], 0.5);
    assert_eq!(cloud.sh_rest[4], -0.5);
}

#[test]
fn a_rotation_before_version_three_carries_its_first_three_components() {
    let mut runs = one_splat();
    runs.rotations = vec![128, 128, 128];
    let [x, y, z, w] = decode_plain(&stream(2, 1, 0, 12, 0, &runs))
        .expect("decode")
        .rotations[0];
    // (128 − 127.5) / 127.5 is a 255th either way: all but the identity.
    for component in [x, y, z] {
        assert!((component - 1.0 / 255.0).abs() < 1e-6, "{component}");
    }
    assert!((w - 1.0).abs() < 1e-4, "{w}");
}

#[test]
fn a_rotation_from_version_three_leaves_out_its_largest_component() {
    let mut runs = one_splat();
    runs.rotations = Vec::new();
    // The identity: the largest component is w, index 3, and the other three
    // are zero.
    runs.rotations
        .extend_from_slice(&0xc000_0000u32.to_le_bytes());
    let q = decode_plain(&stream(3, 1, 0, 12, 0, &runs))
        .expect("decode")
        .rotations[0];
    assert_eq!(q, [0.0, 0.0, 0.0, 1.0]);

    // An eighth of a turn about z: z = sin 22.5° = 0.38268, w = 0.92388.
    // Its magnitude as a fraction of 1/√2, over nine bits, is 277.
    runs.rotations.clear();
    runs.rotations
        .extend_from_slice(&(0xc000_0000u32 | 277).to_le_bytes());
    let [x, y, z, w] = decode_plain(&stream(3, 1, 0, 12, 0, &runs))
        .expect("decode")
        .rotations[0];
    assert_eq!((x, y), (0.0, 0.0));
    assert!((z - 0.382_683).abs() < 2e-3, "{z}");
    assert!((w - 0.923_880).abs() < 2e-3, "{w}");

    // The same turn with the sign bit set is the same rotation the other
    // way: the component is negative and the reconstructed one still
    // positive, because the writer made it so.
    runs.rotations.clear();
    runs.rotations
        .extend_from_slice(&(0xc000_0000u32 | 0x200 | 277).to_le_bytes());
    let [_, _, z, w] = decode_plain(&stream(3, 1, 0, 12, 0, &runs))
        .expect("decode")
        .rotations[0];
    assert!((z + 0.382_683).abs() < 2e-3, "{z}");
    assert!(w > 0.9, "{w}");
}

#[test]
fn a_rotation_whose_dropped_component_is_x_is_put_back_in_its_place() {
    let mut runs = one_splat();
    // Index 0 in the top two bits — which is to say both bits clear, so the
    // word is the three that travelled and nothing else: y, z and w, in that
    // order, at bits 20, 10 and 0.
    runs.rotations = (277u32 << 20).to_le_bytes().to_vec();
    let [x, y, z, w] = decode_plain(&stream(3, 1, 0, 12, 0, &runs))
        .expect("decode")
        .rotations[0];
    assert!((x - 0.923_880).abs() < 2e-3, "{x}");
    assert!((y - 0.382_683).abs() < 2e-3, "{y}");
    assert_eq!((z, w), (0.0, 0.0));
}

#[test]
fn a_quaternion_comes_out_unit_length_whichever_version_wrote_it() {
    let mut runs = one_splat();
    for (version, rotation) in [
        // Three bytes that together describe more than a unit quaternion —
        // the one case where the reader has to do something about it.
        (2u32, vec![200, 90, 10]),
        (3, (0xc000_0000u32 | 0x200 | 400).to_le_bytes().to_vec()),
        (
            3,
            (0x4000_0000u32 | (123 << 20) | (45 << 10) | 300)
                .to_le_bytes()
                .to_vec(),
        ),
    ] {
        runs.rotations = rotation;
        let q = decode_plain(&stream(version, 1, 0, 12, 0, &runs))
            .expect("decode")
            .rotations[0];
        let length = q.iter().map(|c| c * c).sum::<f32>().sqrt();
        assert!(
            (length - 1.0).abs() < 1e-3,
            "version {version}: {q:?} is {length}"
        );
    }
}

#[test]
fn the_antialiased_flag_is_carried_and_not_acted_on() {
    let plain = decode_plain(&stream(2, 1, 0, 12, 0, &one_splat())).expect("decode");
    let flagged = decode_plain(&stream(2, 1, 0, 12, 1, &one_splat())).expect("decode");
    assert!(!plain.antialiased && flagged.antialiased);
    assert_eq!(plain.positions, flagged.positions);
    assert_eq!(plain.scales, flagged.scales);
}

#[test]
fn the_runs_of_a_real_tiles_shape_add_up_to_the_bytes_it_holds() {
    // The root tile of a public tileset: 87 759 splats, version 3, harmonics
    // to degree 3, twelve fractional bits. Its blob inflates to 5 704 351
    // bytes, which is 16 + 87 759 × (9 + 1 + 3 + 3 + 4 + 45).
    const SPLATS: u32 = 87_759;
    const INFLATED: usize = 5_704_351;
    let runs = Runs {
        positions: vec![0; SPLATS as usize * 9],
        alphas: vec![255; SPLATS as usize],
        colours: vec![128; SPLATS as usize * 3],
        scales: vec![160; SPLATS as usize * 3],
        rotations: vec![0; SPLATS as usize * 4],
        harmonics: vec![128; SPLATS as usize * 45],
    };
    let bytes = stream(3, SPLATS, 3, 12, 0, &runs);
    assert_eq!(bytes.len(), INFLATED);
    let cloud = decode_plain(&bytes).expect("decode");
    assert_eq!(cloud.len(), SPLATS as usize);
    assert_eq!(cloud.sh_rest.len(), SPLATS as usize * 45);
    // A stream one byte short of what its header asks for is refused, not
    // read to the end of what happens to be there.
    let error = decode_plain(&bytes[..INFLATED - 1]).expect_err("refused");
    assert!(matches!(error, SpzError::Truncated { .. }), "{error}");
}
