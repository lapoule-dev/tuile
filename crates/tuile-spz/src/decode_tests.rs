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

/// The same splat as [`one_splat`] but written the way version 3 and 4 write
/// a rotation: the three smallest components in one word. This one leaves out
/// component 3, `w`, and carries x, y and z at zero.
fn one_splat_v3() -> Runs {
    Runs {
        rotations: (3u32 << 30).to_le_bytes().to_vec(),
        ..one_splat()
    }
}

/// How a version 4 file lays its streams out, as the arguments a test varies.
struct V4 {
    splats: u32,
    degree: u8,
    fractional_bits: u8,
    flags: u8,
    /// The plaintext extension zone, between the header and the table of
    /// contents. Its length moves the table's offset.
    zone: Vec<u8>,
    /// Bytes appended after the last stream's Zstd frame and counted in that
    /// stream's compressed size, as extension frames are.
    trailer: Vec<u8>,
}

impl Default for V4 {
    fn default() -> Self {
        Self {
            splats: 1,
            degree: 0,
            fractional_bits: 12,
            flags: 0,
            zone: Vec::new(),
            trailer: Vec::new(),
        }
    }
}

/// Assembles a version 4 file: the 32-byte header, the plaintext zone, the
/// table of contents, then each non-empty run as its own Zstd frame.
///
/// The frames are written by the reference C library, so what the reader is
/// handed is a real frame rather than this project's idea of one.
fn v4_file(at: &V4, runs: &Runs) -> Vec<u8> {
    let plain: Vec<&[u8]> = [
        &runs.positions,
        &runs.alphas,
        &runs.colours,
        &runs.scales,
        &runs.rotations,
        &runs.harmonics,
    ]
    .into_iter()
    .map(Vec::as_slice)
    .filter(|run| !run.is_empty())
    .collect();
    let mut squeezed: Vec<Vec<u8>> = plain
        .iter()
        .map(|run| zstd::encode_all(*run, 3).expect("zstd"))
        .collect();
    if let Some(last) = squeezed.last_mut() {
        last.extend_from_slice(&at.trailer);
    }

    let toc_at = 32 + at.zone.len();
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&at.splats.to_le_bytes());
    let streams = u8::try_from(plain.len()).expect("few streams");
    out.extend_from_slice(&[at.degree, at.fractional_bits, at.flags, streams]);
    out.extend_from_slice(&u32::try_from(toc_at).expect("small file").to_le_bytes());
    out.extend_from_slice(&[0u8; 12]);
    out.extend_from_slice(&at.zone);
    for (frame, run) in squeezed.iter().zip(&plain) {
        out.extend_from_slice(&(frame.len() as u64).to_le_bytes());
        out.extend_from_slice(&(run.len() as u64).to_le_bytes());
    }
    for frame in &squeezed {
        out.extend_from_slice(frame);
    }
    out
}

/// One extension frame: a Zstd skippable frame carrying `payload`, which every
/// Zstd decoder steps over. `0x184d2a53` is the magic the format chose from
/// the sixteen the standard reserves for these.
fn extension_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = 0x184d_2a53u32.to_le_bytes().to_vec();
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn a_degree_says_how_many_coefficients_sit_above_the_direct_term() {
    assert_eq!(dimensions_for_degree(0), 0);
    assert_eq!(dimensions_for_degree(1), 3);
    assert_eq!(dimensions_for_degree(2), 8);
    assert_eq!(dimensions_for_degree(3), 15);
    assert_eq!(dimensions_for_degree(4), 24);
    // Above the highest degree the format stores there is no answer to give.
    // A caller that asks anyway is told nothing rather than the count of some
    // other degree, which is what a catch-all arm would hand back.
    assert_eq!(dimensions_for_degree(5), 0);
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
fn a_version_above_four_is_refused_by_name_and_not_guessed_at() {
    let bytes = stream(5, 0, 0, 12, 0, &Runs::default());
    let error = decode_plain(&bytes).expect_err("refused");
    assert!(matches!(error, SpzError::Version(5)), "{error}");
}

#[test]
fn a_version_four_file_too_short_to_hold_its_own_header_is_refused() {
    // A version 4 header is 32 bytes where versions 1 to 3 have 16. These are
    // the 16 of a legacy header with 4 in the version word: not a short
    // legacy file but a version 4 file that stops inside its header.
    let bytes = stream(4, 0, 0, 12, 0, &Runs::default());
    assert_eq!(bytes.len(), 16);
    let error = decode_plain(&bytes).expect_err("refused");
    assert!(
        matches!(error, SpzError::Truncated { needed: 32, .. }),
        "{error}"
    );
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
fn a_degree_above_four_is_refused() {
    let bytes = stream(3, 0, 5, 12, 0, &Runs::default());
    let error = decode_plain(&bytes).expect_err("refused");
    assert!(matches!(error, SpzError::Degree(5)), "{error}");

    // Four is read, in a legacy container as much as in a version 4 one. The
    // format's writer warns that an old reader will not take a degree 4 cloud
    // in a legacy container, but it writes one, so this reads one.
    let mut runs = one_splat();
    runs.harmonics = vec![128; 24 * 3];
    let cloud = decode_plain(&stream(2, 1, 4, 12, 0, &runs)).expect("degree four");
    assert_eq!(cloud.sh_degree, 4);
    assert_eq!(cloud.sh_rest.len(), 72);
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

// Version 4: the same numbers, a different container. Each attribute travels
// as its own Zstd stream behind a table of contents, so what is new here is
// the bookkeeping — which streams are present, where they start, how long
// each one is — and not the arithmetic, which the tests above already pin.
//
// There is no published version 4 file to read: the format's two sample
// clouds are both legacy gzip, and its own tests write version 4 into a
// temporary directory at run time. So the fixtures are assembled here, with
// their Zstd frames written by the reference C library.

#[test]
fn a_version_four_file_reads_exactly_as_the_same_cloud_in_a_gzip_member() {
    let runs = one_splat_v3();
    let legacy = decode(&gzipped(&stream(3, 1, 0, 12, 0, &runs))).expect("legacy");
    let modern = decode(&v4_file(&V4::default(), &runs)).expect("version four");
    assert_eq!(legacy, modern);
    assert_eq!(modern.len(), 1);
}

#[test]
fn a_version_four_file_is_read_from_its_own_bytes_and_not_from_a_gzip_member() {
    // Versions 1 to 3 are a gzip member and open on gzip's two bytes. A
    // version 4 file is plaintext to the table of contents and opens on the
    // magic itself, so the two are told apart by what the first bytes are and
    // never by trying one reader and then the other.
    let bytes = v4_file(&V4::default(), &one_splat_v3());
    assert_eq!(&bytes[..4], b"NGSP");
    assert_eq!(
        decode(&bytes).expect("decode"),
        decode_plain(&bytes).expect("decode")
    );
}

#[test]
fn the_harmonics_stream_is_absent_when_the_cloud_has_no_harmonics() {
    // At degree 0 there are five streams, not six: the format omits an empty
    // one rather than writing a stream of nothing.
    let bytes = v4_file(&V4::default(), &one_splat_v3());
    assert_eq!(bytes[15], 5, "five streams at degree 0");

    let mut runs = one_splat_v3();
    runs.harmonics = vec![128; 3 * 3];
    let at = V4 {
        degree: 1,
        ..V4::default()
    };
    let bytes = v4_file(&at, &runs);
    assert_eq!(bytes[15], 6, "six streams at degree 1");
    let cloud = decode(&bytes).expect("decode");
    assert_eq!(cloud.sh_degree, 1);
    assert_eq!(cloud.sh_rest, vec![0.0; 9]);
}

#[test]
fn a_file_that_counts_a_stream_the_cloud_does_not_have_is_refused() {
    let mut bytes = v4_file(&V4::default(), &one_splat_v3());
    // Six streams claimed where the cloud, at degree 0, has five. The count
    // is checked against what the cloud needs and not taken on trust: a
    // reader that trusted it would read the table of contents one entry past
    // its end and take the first stream's bytes for a sixth entry.
    bytes[15] = 6;
    let error = decode(&bytes).expect_err("refused");
    assert!(
        matches!(error, SpzError::StreamCount { held: 6, wanted: 5 }),
        "{error}"
    );
}

#[test]
fn a_table_of_contents_that_does_not_account_for_every_byte_is_refused() {
    let whole = v4_file(&V4::default(), &one_splat_v3());

    // One byte more than the table accounts for. The format requires the
    // streams to end exactly where the file does, so a reader that stopped at
    // the last stream would read a file with something appended and say
    // nothing about it.
    let mut longer = whole.clone();
    longer.push(0);
    let error = decode(&longer).expect_err("refused");
    assert!(
        matches!(error, SpzError::StreamsDoNotFill { .. }),
        "{error}"
    );

    // One byte fewer: the last stream runs past the end.
    let error = decode(&whole[..whole.len() - 1]).expect_err("refused");
    assert!(
        matches!(
            error,
            SpzError::StreamsDoNotFill { .. } | SpzError::Truncated { .. }
        ),
        "{error}"
    );
}

#[test]
fn a_stream_that_does_not_stand_for_the_run_its_size_claims_is_refused() {
    let at = V4::default();
    let runs = one_splat_v3();
    let bytes = v4_file(&at, &runs);
    // The first entry's uncompressed size is the positions run: one splat,
    // nine bytes. Saying ten makes the entry disagree with what a splat's
    // positions take, which is the check that keeps a short stream from being
    // read as a whole cloud of zeroes.
    let toc = 32;
    let mut tampered = bytes.clone();
    tampered[toc + 8..toc + 16].copy_from_slice(&10u64.to_le_bytes());
    let error = decode(&tampered).expect_err("refused");
    match error {
        SpzError::StreamSize {
            stream,
            said,
            wanted,
        } => assert_eq!((stream, said, wanted), (0, 10, 9)),
        other => panic!("{other}"),
    }
}

#[test]
fn a_table_of_contents_that_would_sit_inside_the_header_is_refused() {
    let mut bytes = v4_file(&V4::default(), &one_splat_v3());
    bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
    let error = decode(&bytes).expect_err("refused");
    assert!(matches!(error, SpzError::TocInHeader(16)), "{error}");
}

#[test]
fn extension_records_before_the_table_of_contents_are_stepped_over() {
    // The plaintext zone between the header and the table holds
    // vendor-specific records. A reader that knows none of them still reads
    // the cloud: the table's offset says where they end, so they are skipped
    // by length and never parsed.
    let at = V4 {
        flags: 0x2,
        zone: b"some vendor's record, in a shape this reader has never seen".to_vec(),
        ..V4::default()
    };
    let with = decode(&v4_file(&at, &one_splat_v3())).expect("with a zone");
    let without = decode(&v4_file(&V4::default(), &one_splat_v3())).expect("without");
    assert_eq!(with, without);
}

#[test]
fn extension_frames_after_the_last_stream_are_stepped_over() {
    // An extension too large for the plaintext zone is appended after the
    // last stream's Zstd frame, as skippable frames counted in that stream's
    // compressed size. Every Zstd decoder steps over a skippable frame, so
    // decompressing the last stream whole yields its own data and nothing
    // else — which is what makes a file with extensions readable by a reader
    // that has never heard of them.
    let at = V4 {
        trailer: extension_frame(&[0xab; 64]),
        ..V4::default()
    };
    let with = decode(&v4_file(&at, &one_splat_v3())).expect("with a trailer");
    let without = decode(&v4_file(&V4::default(), &one_splat_v3())).expect("without");
    assert_eq!(with, without);
}

#[test]
fn a_version_four_file_carries_harmonics_up_to_degree_four() {
    let mut runs = one_splat_v3();
    // 24 coefficients a channel at degree 4, red then green then blue for
    // each: 72 bytes a splat, the widest run the format writes.
    runs.harmonics = (0..72u16).map(|i| (i * 2) as u8).collect();
    let at = V4 {
        degree: 4,
        ..V4::default()
    };
    let cloud = decode(&v4_file(&at, &runs)).expect("degree four");
    assert_eq!(cloud.sh_degree, 4);
    assert_eq!(cloud.sh_rest.len(), 72);
    // (0 − 128) / 128 and (142 − 128) / 128: the same arithmetic as any other
    // band, over a run the legacy container is warned about carrying.
    assert_eq!(cloud.sh_rest[0], -1.0);
    assert_eq!(cloud.sh_rest[71], 14.0 / 128.0);
}

#[test]
fn a_version_four_file_with_no_splats_holds_no_streams() {
    // Every run is empty, so every stream is omitted and the table of
    // contents is empty with it. A cloud of nothing is a cloud, not an error.
    let at = V4 {
        splats: 0,
        ..V4::default()
    };
    let bytes = v4_file(&at, &Runs::default());
    assert_eq!(bytes[15], 0);
    let cloud = decode(&bytes).expect("empty");
    assert!(cloud.is_empty());
    assert_eq!(cloud.len(), 0);
}
