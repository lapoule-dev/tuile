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

/// The defaults are the conventional ones, and each is a number with a
/// reason rather than a knob: three standard deviations is where a gaussian
/// falls below a byte of alpha, and the dilation is what keeps a splat
/// narrower than a pixel from falling through the raster.
#[test]
fn the_default_law_is_the_conventional_cut() {
    let frame = SplatsFrame::default();
    assert_eq!(frame.reach, 3.0);
    assert_eq!(frame.dilation, 0.3);
    // At three standard deviations a gaussian is at e^{-4.5}, which is
    // under a 255th: past it there is no byte of alpha left to draw.
    assert!((-0.5f32 * 9.0).exp() < 1.0 / 255.0);
}
