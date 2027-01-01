// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every field here is written from `KHR_gaussian_splatting`'s own
//! description of its attributes: no asset is read, so what these tests prove
//! is the arithmetic, not a reader.

use super::*;

/// A field of `means` with `scales`, degree 0 only, in `colour_space`.
fn field(
    means: Vec<[f32; 3]>,
    scales: Vec<[f32; 3]>,
    sh0: Vec<[f32; 3]>,
    colour_space: SplatColourSpace,
) -> DecodedSplats {
    let n = means.len();
    let opacities = vec![1.0; n];
    let (centre, radius, extent) = DecodedSplats::bounds_of(&means, &scales);
    DecodedSplats {
        means,
        rotations: vec![[0.0, 0.0, 0.0, 1.0]; n],
        scales,
        opacities,
        sh0,
        sh_rest: None,
        colour_space,
        centre,
        radius,
        extent,
    }
}

/// The diffuse colour is the degree-0 coefficient through the extension's own
/// formula, `sh0 · 0.2820947917738781 + 0.5`: a coefficient of zero is the
/// mid grey the training's bias puts it at, not black.
#[test]
fn the_diffuse_colour_is_the_degree_zero_coefficient_through_the_bias() {
    let f = field(
        vec![[0.0; 3]; 2],
        vec![[1.0; 3]; 2],
        vec![[0.0, 1.0, -1.0], [2.0, -2.0, 0.0]],
        SplatColourSpace::LinRec709Display,
    );
    let first = f.diffuse_colour(0);
    assert!((first[0] - 0.5).abs() < 1e-6, "{first:?}");
    assert!((first[1] - (SH_C0 + 0.5)).abs() < 1e-6, "{first:?}");
    assert!((first[2] - (0.5 - SH_C0)).abs() < 1e-6, "{first:?}");
    // 2 · 0.282095 + 0.5 = 1.064…, clamped; −2 · 0.282095 + 0.5 is negative,
    // and the extension says negative colours are clamped to zero.
    assert_eq!(f.diffuse_colour(1), [1.0, 0.0, 0.5]);
}

/// `DecodedPoints::colours` carries sRGB-encoded RGB. A field whose colour
/// space is already display sRGB is carried as it is; a linear one is encoded
/// on the way in. The same mid grey therefore lands on two different bytes,
/// and that difference is the whole point of the `colorSpace` property.
#[test]
fn a_linear_field_is_encoded_into_the_fallback_cloud_and_an_srgb_one_is_not() {
    let means = vec![[0.0; 3]];
    let sh0 = vec![[0.0; 3]];
    let opacities = vec![1.0];
    let srgb = DecodedSplats::point_cloud(
        &means,
        &sh0,
        &opacities,
        SplatColourSpace::SrgbRec709Display,
        1.0,
    );
    let linear = DecodedSplats::point_cloud(
        &means,
        &sh0,
        &opacities,
        SplatColourSpace::LinRec709Display,
        1.0,
    );
    let srgb = srgb.colours.expect("coloured")[0];
    let linear = linear.colours.expect("coloured")[0];
    // 0.5 held as sRGB is 128; 0.5 of linear light is about 0.7353 encoded.
    assert_eq!(srgb, [128, 128, 128, 255]);
    assert_eq!(linear, [188, 188, 188, 255]);
    assert!(linear[0] > srgb[0], "linear light encodes brighter");
}

/// A splat's opacity is meant to be blended, so the cloud a field degrades to
/// says so — a point cloud drawn opaque over the ground would hide what the
/// field is supposed to show through.
#[test]
fn the_fallback_cloud_is_translucent_and_carries_the_opacity() {
    let cloud = DecodedSplats::point_cloud(
        &[[0.0; 3]; 2],
        &[[0.0; 3]; 2],
        &[1.0; 2],
        SplatColourSpace::SrgbRec709Display,
        1.0,
    );
    assert!(cloud.translucent);
    let colours = cloud.colours.as_ref().expect("coloured");
    assert_eq!(colours[0][3], 255, "opacity 1.0 is opaque");
    let half = DecodedSplats::point_cloud(
        &[[0.0; 3]],
        &[[0.0; 3]],
        &[0.5],
        SplatColourSpace::SrgbRec709Display,
        1.0,
    );
    assert_eq!(half.colours.expect("coloured")[0][3], 128);
}

/// The field hangs off the cloud, and the cloud charges the pair: a consumer
/// that asks what a tile costs is told the whole of it, once, and is never
/// told it twice.
#[test]
fn a_cloud_charges_the_field_that_hangs_off_it() {
    let f = field(
        vec![[0.0; 3]; 10],
        vec![[1.0; 3]; 10],
        vec![[0.0; 3]; 10],
        SplatColourSpace::SrgbRec709Display,
    );
    // means 12 + rotations 16 + scales 12 + opacity 4 + sh0 12 = 56 a splat.
    assert_eq!(f.byte_size(), 10 * 56);
    let mut cloud = DecodedSplats::point_cloud(
        &[[0.0; 3]; 10],
        &[[0.0; 3]; 10],
        &[1.0; 10],
        SplatColourSpace::SrgbRec709Display,
        1.0,
    );
    // The cloud alone is a position and a colour a point.
    assert_eq!(cloud.byte_size(), 10 * 16);
    cloud.splats = Some(std::sync::Arc::new(f));
    assert_eq!(cloud.byte_size(), 10 * (16 + 56));
}

/// A field's centre, radius and extent are read off its own means and scales.
/// The staleness rule of `splat_order` rests on these three figures, so they
/// are what a source never states and what nobody gets to choose.
#[test]
fn the_bounds_of_a_field_are_derived_from_the_field() {
    let means = vec![[-3.0, 0.0, 0.0], [3.0, 0.0, 0.0], [0.0, 4.0, 0.0]];
    let scales = vec![[0.1, 0.2, 0.3], [1.0, 0.5, 0.5], [0.2, 0.2, 0.2]];
    let (centre, radius, extent) = DecodedSplats::bounds_of(&means, &scales);
    assert_eq!(centre, [0.0, 2.0, 0.0]);
    // The furthest mean from (0, 2, 0) is (±3, 0, 0), at √13.
    assert!((radius - 13.0f32.sqrt()).abs() < 1e-5, "{radius}");
    // The mean of each splat's largest scale: (0.3 + 1.0 + 0.2) / 3.
    assert!((extent - 0.5).abs() < 1e-6, "{extent}");
}

/// An empty field has no bounds to speak of and must not produce a division
/// by zero or a not-a-number for the ordering to trip over.
#[test]
fn an_empty_field_has_bounds_of_nothing() {
    let (centre, radius, extent) = DecodedSplats::bounds_of(&[], &[]);
    assert_eq!(centre, [0.0; 3]);
    assert_eq!(radius, 0.0);
    assert_eq!(extent, 0.0);
    let f = field(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        SplatColourSpace::SrgbRec709Display,
    );
    assert!(f.is_empty());
    assert_eq!(f.len(), 0);
}

/// `(l+1)² − 1` coefficients above degree 0: three at degree 1, eight at
/// degree 2, fifteen at degree 3 — forty-five values a splat with all three,
/// which is the figure the extension quotes.
#[test]
fn a_degree_carries_the_coefficients_the_extension_counts() {
    assert_eq!(SphericalHarmonics::coefficients_per_splat(1), 3);
    assert_eq!(SphericalHarmonics::coefficients_per_splat(2), 8);
    assert_eq!(SphericalHarmonics::coefficients_per_splat(3), 15);
    let sh = SphericalHarmonics {
        degree: 3,
        coefficients: vec![0; 45 * 7],
        frame: [0.0, 0.0, 0.0, 1.0],
    };
    assert_eq!(sh.values_per_splat(), 45);
    assert_eq!(sh.len(), 7);
    assert!(!sh.is_empty());
}

// The view-dependent colour. Until now the higher bands were decoded, carried
// and never evaluated, and the colour was the degree-0 term alone — clamped,
// which is where a field's whites blow out and its blacks speckle. A trained
// cloud's degree-0 term is deliberately *wide*: the format's own packer calls
// it "wide RGB (allowing values that are a bit above 1 and below 0)", and the
// bands are what bring it back for the direction the splat was fitted for.

/// A field of one splat whose degree-0 term is `sh0` and whose bands are
/// `coefficients`, quantised the way a compressed source carries them.
fn one_splat_field(sh0: [f32; 3], degree: u8, coefficients: Vec<i8>) -> DecodedSplats {
    DecodedSplats {
        means: vec![[0.0, 0.0, 0.0]],
        rotations: vec![[0.0, 0.0, 0.0, 1.0]],
        scales: vec![[1.0, 1.0, 1.0]],
        opacities: vec![1.0],
        sh0: vec![sh0],
        sh_rest: (degree > 0).then_some(SphericalHarmonics {
            degree,
            coefficients,
            frame: [0.0, 0.0, 0.0, 1.0],
        }),
        colour_space: SplatColourSpace::SrgbRec709Display,
        centre: [0.0, 0.0, 0.0],
        radius: 0.0,
        extent: 1.0,
    }
}

#[test]
fn a_field_with_no_bands_is_its_degree_zero_term_towards_every_direction() {
    let field = one_splat_field([1.0, -0.5, 0.0], 0, Vec::new());
    for direction in [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [-0.577, -0.577, -0.577],
    ] {
        let seen = field.colour_towards(0, direction);
        assert_eq!(
            seen,
            field.diffuse_colour(0),
            "no band, so no direction changes it: {direction:?}"
        );
    }
}

#[test]
fn the_bands_bring_a_colour_too_wide_for_the_screen_back_into_range() {
    // 3.33 is what the widest colour byte a compressed source writes decodes
    // to: (255/255 − 0.5) / 0.15. On its own that is 3.33 × 0.282095 + 0.5 =
    // 1.44, which a screen cannot show and a clamp turns into flat white —
    // the blown highlights a field comes out with when the bands are ignored.
    let wide = 0.5 / 0.15;
    assert!((wide * SH_C0 + SH_BIAS - 1.44).abs() < 0.01, "1.44");

    // A degree-1 band that subtracts along +y. At m = −1 the basis is
    // y × −0.4886, so a positive coefficient darkens the direction +y.
    let band = 127; // ≈ 1.0 once dequantised by 128.
    let field = one_splat_field(
        [wide, wide, wide],
        1,
        vec![band, band, band, 0, 0, 0, 0, 0, 0],
    );

    // The degree-0 term alone is off the top of the range, and clamped flat.
    assert_eq!(field.diffuse_colour(0), [1.0, 1.0, 1.0]);

    // Towards +y the band pulls it back under white, so the splat has a
    // colour again rather than a clipped white square.
    let pulled = field.colour_towards(0, [0.0, 1.0, 0.0]);
    for c in pulled {
        assert!(c < 1.0, "the band brings it back under white: {pulled:?}");
        assert!(c > 0.0, "and not past black: {pulled:?}");
    }

    // Towards −y the same band adds, and the colour is still clamped — which
    // is correct: that direction really is beyond what the screen shows.
    let pushed = field.colour_towards(0, [0.0, -1.0, 0.0]);
    assert_eq!(pushed, [1.0, 1.0, 1.0]);
    assert!(
        pulled[0] < pushed[0],
        "the colour depends on the direction: {pulled:?} vs {pushed:?}"
    );
}

#[test]
fn each_band_is_evaluated_at_the_constant_the_extension_tabulates() {
    // One band at a time, each with its coefficient at +1 in red only, read
    // along a direction chosen to leave that band's basis at its own
    // constant. The expected numbers are the extension's Appendix A, written
    // out rather than recomputed here.
    let unit = 127i8;
    let quantised = f32::from(unit) / 128.0;
    let cases: [(u8, usize, [f32; 3], f32); 6] = [
        // Degree 1, m = −1: y × −0.4886025119029199, read along +y.
        (1, 0, [0.0, 1.0, 0.0], -0.488_602_51),
        // Degree 1, m = 0: z × +0.4886025119029199, along +z.
        (1, 1, [0.0, 0.0, 1.0], 0.488_602_51),
        // Degree 1, m = +1: x × −0.4886025119029199, along +x.
        (1, 2, [1.0, 0.0, 0.0], -0.488_602_51),
        // Degree 2, m = 0: (2z² − x² − y²) × 0.31539156, along +z, where the
        // bracket is 2. A band's coefficients run m = −l to +l, so degree 2
        // holds 3, 4, 5, 6, 7 for m = −2, −1, 0, +1, +2: the zonal term is 5.
        // Index 3 is m = −2, whose basis is xy and so zero along +z.
        (2, 5, [0.0, 0.0, 1.0], 2.0 * 0.315_391_57),
        // Degree 2, m = +2: (x² − y²) × 0.54627421, along +x, bracket 1.
        (2, 7, [1.0, 0.0, 0.0], 0.546_274_2),
        // Degree 3, m = 0: z(2z² − 3x² − 3y²) × 0.37317633, along +z,
        // bracket 2.
        (3, 11, [0.0, 0.0, 1.0], 2.0 * 0.373_176_33),
    ];
    for (degree, coefficient, direction, basis) in cases {
        let mut coefficients = vec![0i8; SphericalHarmonics::coefficients_per_splat(degree) * 3];
        // Red only: the channels are adjacent, red first.
        coefficients[coefficient * 3] = unit;
        let field = one_splat_field([0.0, 0.0, 0.0], degree, coefficients);
        let seen = field.colour_towards(0, direction);
        let want = (quantised * basis + SH_BIAS).clamp(0.0, 1.0);
        assert!(
            (seen[0] - want).abs() < 1e-5,
            "degree {degree} coefficient {coefficient} towards {direction:?}: {} not {want}",
            seen[0]
        );
        // Green and blue carried no coefficient, so they are the bias alone.
        assert!(
            (seen[1] - SH_BIAS).abs() < 1e-5,
            "green untouched: {seen:?}"
        );
        assert!((seen[2] - SH_BIAS).abs() < 1e-5, "blue untouched: {seen:?}");
    }
}

#[test]
fn an_odd_band_reverses_with_the_direction_and_an_even_one_does_not() {
    // A real spherical harmonic of odd degree is an odd function of the
    // direction and one of even degree is even. That is a property of the
    // basis rather than of this code, and it catches a band written at the
    // wrong order or with the wrong sign, which a single direction does not.
    for (degree, coefficient) in [(1u8, 0usize), (1, 1), (1, 2), (2, 3), (2, 7), (3, 11)] {
        let mut coefficients = vec![0i8; SphericalHarmonics::coefficients_per_splat(degree) * 3];
        coefficients[coefficient * 3] = 127;
        let field = one_splat_field([0.0, 0.0, 0.0], degree, coefficients);
        let towards = [0.37, -0.48, 0.79];
        let away = towards.map(|c: f32| -c);
        // Read either side of the bias, so the sign is the band's own.
        let here = field.colour_towards(0, towards)[0] - SH_BIAS;
        let there = field.colour_towards(0, away)[0] - SH_BIAS;
        if degree % 2 == 1 {
            assert!(
                (here + there).abs() < 1e-5,
                "degree {degree} is odd: {here} and {there} should cancel"
            );
        } else {
            assert!(
                (here - there).abs() < 1e-5,
                "degree {degree} is even: {here} and {there} should agree"
            );
        }
    }
}

#[test]
fn the_direction_is_read_in_the_frame_the_coefficients_were_written_in() {
    // The means and the rotations are turned into the tile's frame at decode;
    // the coefficients are not, because turning them means a Wigner rotation
    // of every band. The field carries that turn instead, and a direction is
    // brought back through it. A quarter turn about +z carries +y to −x, so
    // a band that darkens +y in its own frame darkens −x in the tile's.
    let band = 127;
    let mut field = one_splat_field([0.0, 0.0, 0.0], 1, vec![band, 0, 0, 0, 0, 0, 0, 0, 0]);
    let own = field.colour_towards(0, [0.0, 1.0, 0.0])[0];
    assert!(own < SH_BIAS, "the band darkens +y in its own frame: {own}");

    // glam's (x, y, z, w): a quarter turn about +z.
    let quarter = std::f32::consts::FRAC_1_SQRT_2;
    if let Some(sh) = field.sh_rest.as_mut() {
        sh.frame = [0.0, 0.0, quarter, quarter];
    }
    let turned = field.colour_towards(0, [-1.0, 0.0, 0.0])[0];
    assert!(
        (turned - own).abs() < 1e-5,
        "the same band, reached along the turned direction: {turned} not {own}"
    );
    // And +y in the tile's frame is no longer the darkened direction.
    let elsewhere = field.colour_towards(0, [0.0, 1.0, 0.0])[0];
    assert!(
        (elsewhere - SH_BIAS).abs() < 1e-5,
        "+y is now across the band, not along it: {elsewhere}"
    );
}

#[test]
fn a_direction_of_no_length_falls_back_to_the_diffuse_colour() {
    // A splat at the eye has no direction to be seen along. It is given the
    // colour it has without the bands rather than a normalisation by zero,
    // because a splat that came out NaN is a hole in the picture.
    let field = one_splat_field([1.0, 1.0, 1.0], 1, vec![127; 9]);
    let seen = field.colour_towards(0, [0.0, 0.0, 0.0]);
    assert_eq!(seen, field.diffuse_colour(0));
    assert!(seen.iter().all(|c| c.is_finite()), "{seen:?}");
}
