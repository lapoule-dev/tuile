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
    };
    assert_eq!(sh.values_per_splat(), 45);
    assert_eq!(sh.len(), 7);
    assert!(!sh.is_empty());
}
