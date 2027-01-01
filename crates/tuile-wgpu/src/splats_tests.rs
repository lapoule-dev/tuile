// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The parts of the splat pass that need no device: the instance's shape,
//! and the law a frame projects by.

use super::*;

/// An instance is the position, the colour and the shape, in that order and
/// at those offsets — the layout the shader reads by location.
#[test]
fn an_instance_is_laid_out_as_the_shader_reads_it() {
    assert_eq!(std::mem::size_of::<SplatInstance>(), 44);
    assert_eq!(SplatInstance::LAYOUT.array_stride, 44);
    let offsets: Vec<u64> = SplatInstance::LAYOUT
        .attributes
        .iter()
        .map(|a| a.offset)
        .collect();
    assert_eq!(offsets, vec![0, 12, 16, 28]);
    // Every attribute is a whole instance: a splat is drawn from six
    // corners that come from the vertex index alone.
    assert_eq!(
        SplatInstance::LAYOUT.step_mode,
        wgpu::VertexStepMode::Instance
    );
    assert_eq!(CORNERS, 6);
}

/// The focal length the Jacobian is built from: half the picture's height
/// over the tangent of half the field of view. A 90° field puts it at half
/// the height.
#[test]
fn the_frame_states_the_focal_length_of_its_picture() {
    let frame = SplatsFrame {
        picture_px: [800, 600],
        fovy_rad: std::f32::consts::FRAC_PI_2,
        ..SplatsFrame::default()
    };
    let u = frame.uniform();
    assert_eq!(&u[16..18], &[800.0, 600.0]);
    assert!((u[18] - 300.0).abs() < 1e-3, "{}", u[18]);
    assert!((u[19] - 300.0).abs() < 1e-3, "{}", u[19]);
    // A narrower field is a longer focal length, and so a larger splat.
    let narrow = SplatsFrame {
        fovy_rad: std::f32::consts::FRAC_PI_4,
        ..frame
    };
    assert!(narrow.uniform()[19] > u[19]);
}

/// The law travels as it was set: a field is not quietly drawn by numbers
/// somebody else chose.
#[test]
fn the_frame_carries_its_law_and_its_view() {
    let frame = SplatsFrame {
        view: glam::Mat4::from_translation(glam::vec3(1.0, 2.0, 3.0)).to_cols_array(),
        picture_px: [100, 100],
        dilation: 0.5,
        reach: 2.5,
        max_px: 64.0,
        ..SplatsFrame::default()
    };
    let u = frame.uniform();
    assert_eq!(&u[..16], &frame.view);
    assert_eq!(&u[20..23], &[0.5, 2.5, 64.0]);
}

/// A picture of no size projects nothing, and nothing is drawn by it: the
/// Jacobian would divide by a focal length of zero and smear every splat
/// across the whole target.
#[test]
fn a_picture_of_no_size_draws_no_field() {
    for picture in [[0, 600], [800, 0], [0, 0]] {
        let frame = SplatsFrame {
            picture_px: picture,
            ..SplatsFrame::default()
        };
        assert!(!frame.drawable(), "{picture:?}");
    }
    assert!(SplatsFrame {
        picture_px: [8, 8],
        ..SplatsFrame::default()
    }
    .drawable());
}

/// The defaults are numbers with a reason rather than knobs, and the reason
/// is checked here, not quoted.
#[test]
fn the_quad_ends_where_the_gaussian_runs_out_of_alpha() {
    let frame = SplatsFrame::default();
    assert_eq!(frame.dilation, 0.3);
    let alpha = |r: f32| (-0.5 * r * r).exp();
    let byte = 1.0 / 255.0;
    // At the cut there is no byte of alpha left to draw...
    assert!(
        alpha(frame.reach) <= byte,
        "a quad cut at {} standard deviations still has {} alpha, over a byte",
        frame.reach,
        alpha(frame.reach)
    );
    // ...and a hair inside it there still is, so the cut is the nearest
    // place the quad can end without ending on an edge.
    assert!(alpha(frame.reach - 0.01) > byte);
    // Three, the number usually quoted, is not that place: it leaves a rim
    // at over twice a byte, and a rim is what makes an ellipse look square.
    assert!(alpha(3.0) > 2.0 * byte);
}

/// A cloud that carries a field of gaussian splats is not drawn as points.
///
/// This is the test that fails on squares. The point pass draws one opaque
/// square a point, of a size the cloud never asked for; drawn over a field
/// it hides every ellipse behind it, and the picture that comes out is a
/// point cloud — hard edges, no falloff, no orientation — with a splat
/// field's memory behind it, paid for and never seen.
#[test]
fn a_cloud_that_carries_a_field_is_not_drawn_as_points() {
    use std::sync::Arc;
    use tuile_core::splats::{DecodedSplats, SplatColourSpace};

    let field = DecodedSplats {
        means: vec![[0.0, 0.0, 0.0]],
        rotations: vec![[0.0, 0.0, 0.0, 1.0]],
        scales: vec![[0.1, 0.2, 0.3]],
        opacities: vec![0.9],
        sh0: vec![[0.1, 0.2, 0.3]],
        sh_rest: None,
        colour_space: SplatColourSpace::SrgbRec709Display,
        centre: [0.0, 0.0, 0.0],
        radius: 0.0,
        extent: 0.3,
    };
    let cloud = || {
        DecodedSplats::point_cloud(
            &field.means,
            &field.sh0,
            &field.opacities,
            field.colour_space,
            field.extent,
        )
    };
    let plain = cloud();
    assert!(
        plain.splats.is_none(),
        "the fallback cloud carries no field"
    );
    let mut charged = cloud();
    charged.splats = Some(Arc::new(field));

    // Alone, a plain cloud is drawn: a point cloud is still a point cloud.
    let only_plain: Vec<_> = drawn_as_points(std::slice::from_ref(&plain)).collect();
    assert_eq!(only_plain.len(), 1);

    // Beside it, the charged one is left to the splat pass alone.
    let both = vec![plain, charged];
    let drawn: Vec<_> = drawn_as_points(&both).collect();
    assert_eq!(
        drawn.len(),
        1,
        "a cloud carrying a field must not also be drawn as points"
    );
    assert!(drawn[0].splats.is_none());
}
