// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The core's own point-cloud vocabulary: what a cloud's spacing is, how a
//! consumer colours it by a property, and what holding it costs.
//!
//! No format here, deliberately. These assertions used to sit in the same
//! file as the glTF point decoding, which is why a test of `spacing_of`
//! needed a glTF reader to run.

use std::sync::Arc;

use glam::DVec3;
use tuile_core::content::DecodedTileContent;
use tuile_core::points::{
    spacing_of, DecodedPoints, PointColour, PointColumn, Values, POINT_STRIDE,
};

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
    let points = tuile_core::budget::cost::points_cost(3, POINT_STRIDE);
    assert_eq!(content.cost_held(false), bare.cost_held(false).plus(points));
    assert_eq!(content.cost_held(true), bare.cost_held(true).plus(points));
    assert_eq!(content.byte_size(), 3 * 12 + 3 * 2);
}

// ---- Compressed triangle primitives --------------------------------------
//
// Here beside the compressed points: the same stream, the same decoder, the
// same twin method; only the triangles are new.
