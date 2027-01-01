// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A field of gaussian splats is drawn offscreen and read back as a
//! picture.**
//!
//! Until this existed there was no non-interactive way to see a splat field
//! at all: `tuile-film-produce` draws 3D Tiles mesh and has no splat path,
//! `tuile-bench-run` takes no content, and the only renderer that draws
//! ellipses was reached through the viewer's window. A field could therefore
//! be shipped, acknowledged and counted without one frame of it ever being
//! looked at — which is how a degree-0-only fallback went out described as a
//! harmonics fix.
//!
//! The harness is [`draw`]: load a field, draw it to a texture, read it
//! back. [`write_png`] puts the picture in `target/test-renders/`, which
//! `gpu-tests.yml` uploads as an artifact — so a CI run's splats are looked
//! at, not counted. It is how the Esri Boston frame was first seen.
//!
//! Two ways in:
//!
//! - **The committed fixture**, [`synthetic_field`] — four splats of known
//!   colour at known places. A broken draw fails it, rather than a run that
//!   did not panic passing.
//! - **A field from a file**, when `TUILE_SPLAT_GLB` names a glb. Skipped
//!   when unset, so no dataset is committed to carry it. This is the route
//!   to a real Esri leaf.
//!
//! These are tagged `slow: gpu:`, so they run in `gpu-tests.yml` under
//! `TUILE_REQUIRE_GPU=1` and not in a pull request's checks, where a machine
//! with no adapter would skip them and report green.

use super::support;

use glam::{DVec3, Vec3};

use support::gpu;
use tuile_core::content::DecodedTileContent;
use tuile_core::points::DecodedPoints;
use tuile_core::splats::{DecodedSplats, SplatColourSpace, SH_BIAS, SH_C0};
use tuile_wgpu::{
    GpuContext, SplatsFrame, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES, TEXTURE_FORMAT,
};

/// The picture's side, pixels. Square, so the horizontal field equals the
/// vertical one and the frame's focal length is the same on both axes.
const SIZE: u32 = 512;

/// A point on the equator: the field is placed in its local frame, as a tile
/// is in a session, so the rebase is exercised here too. Up is +X there.
const ORIGIN: DVec3 = DVec3::new(6_378_137.0, 0.0, 0.0);

/// The vertical field of view the pictures are taken with.
const FOVY: f32 = 60.0;

/// A field of splats as a tile's content: one cloud carrying `field`, with
/// the point fallback emptied — a reader that drew both would put an opaque
/// square over every ellipse (see `splats::drawn_as_points`).
fn content_of(field: DecodedSplats) -> DecodedTileContent {
    let points = DecodedPoints {
        positions: field.means.clone(),
        colours: None,
        normals: None,
        columns: Vec::new(),
        spacing: 1.0,
        translucent: true,
        splats: Some(std::sync::Arc::new(field)),
    };
    DecodedTileContent::of_points(points, ORIGIN)
}

/// Four splats of known colour at known places in the tile's frame, each
/// well clear of the others so a picture can be read splat by splat: red
/// left, green right, blue up, white down, all at the same depth.
///
/// The colours are the *reconstructed* ones. A splat's stored degree-0
/// coefficient is the inverse of the decode the shader's colour goes
/// through, `(c - SH_BIAS) / SH_C0`, so asking for pure red here means
/// asking for what reconstructs to pure red.
fn synthetic_field() -> DecodedSplats {
    let wanted: [[f32; 3]; 4] = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
    ];
    // 20 m apart across the picture, all 0 m along the tile's up (+X).
    let means = [
        [0.0, -20.0, 0.0],
        [0.0, 20.0, 0.0],
        [0.0, 0.0, 20.0],
        [0.0, 0.0, -20.0],
    ];
    // A sphere of 2 m: big enough to cover many pixels at 200 m, small
    // enough that the four never touch.
    let scales = vec![[2.0, 2.0, 2.0]; 4];
    // The inverse of the shader's own decode: what reconstructs to `wanted`.
    let sh0: Vec<[f32; 3]> = wanted
        .iter()
        .map(|c| c.map(|v| (v - SH_BIAS) / SH_C0))
        .collect();
    let (centre, radius, extent) = DecodedSplats::bounds_of(&means, &scales);
    DecodedSplats {
        means: means.to_vec(),
        scales,
        rotations: vec![[0.0, 0.0, 0.0, 1.0]; 4],
        opacities: vec![1.0; 4],
        sh0,
        // No bands: the colour is the degree-0 term alone, which is what the
        // fixture states. A field with bands is its own fixture.
        sh_rest: None,
        colour_space: SplatColourSpace::SrgbRec709Display,
        centre,
        radius,
        extent,
    }
}

/// Draws the splat fields of `content` seen from `up_m` metres above the
/// tile's origin, and returns the picture as RGBA8.
///
/// This is the harness. It is the viewer's own order of operations with the
/// window taken out: set the view, state how the fields project, put every
/// field back to front for this eye, paint, read the texture back.
fn draw(gpu: &GpuContext, content: &DecodedTileContent, up_m: f64) -> Vec<u8> {
    let mut tile = tuile_wgpu::prepare(gpu, content, ORIGIN);
    let make = |label, format, usage, samples| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: SIZE,
                height: SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let msaa = make(
        "splats msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let msaa_view = msaa.create_view(&wgpu::TextureViewDescriptor::default());
    let target = make(
        "splats target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let depth = make(
        "splats depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    let fovy = FOVY.to_radians();
    // The eye above the origin looking down, the render origin at the eye,
    // as the viewer has it: a field placed about any other origin would sit
    // beside its own ground.
    let eye = ORIGIN + DVec3::X * up_m;
    let view_m = glam::camera::rh::view::look_to_mat4(Vec3::ZERO, -Vec3::X, Vec3::Z);
    let proj = glam::camera::rh::proj::directx::perspective(fovy, 1.0, 1.0, 100_000.0);
    renderer.set_view(
        &gpu.queue,
        &ViewUniform {
            view_proj: (proj * view_m).to_cols_array(),
            params: [1.0, 0.0, 0.0, 0.0],
            ..Default::default()
        },
    );
    renderer.set_splats(
        &gpu.queue,
        &SplatsFrame {
            view: view_m.to_cols_array(),
            picture_px: [SIZE, SIZE],
            fovy_rad: fovy,
            ..Default::default()
        },
    );
    assert!(
        renderer.splats_framed(),
        "the frame states a drawable picture"
    );
    tile.rebase(&gpu.queue, eye);
    // No field is drawn before its first order: the source's own order is
    // the one order certainly wrong over a globe.
    tile.reorder_splats(&gpu.queue, eye);

    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("splats"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&target_view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // The field in the covering position, which is where the viewer
        // draws a tileset over the globe.
        renderer.paint_replacing(
            &mut pass,
            std::iter::empty(),
            std::iter::once(&tile),
            std::iter::empty(),
            std::iter::empty(),
            std::iter::empty(),
            None,
            false,
        );
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("splats readback"),
        size: (SIZE * SIZE * 4) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIZE * 4),
                rows_per_image: Some(SIZE),
            },
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let pixels = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    pixels
}

/// Writes `pixels` to `target/test-renders/splat-<name>.png` and returns the
/// path, so a person can open it — which is the whole point of the harness.
///
/// Always written, never behind a flag: that directory is what
/// `gpu-tests.yml` uploads as the `test-renders` artifact, so the picture a
/// CI run drew is one the owner can look at rather than a number in a log.
fn write_png(pixels: &[u8], name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
    std::fs::create_dir_all(&dir).expect("create test-renders");
    let path = dir.join(format!("splat-{name}.png"));
    image::RgbaImage::from_raw(SIZE, SIZE, pixels.to_vec())
        .expect("picture")
        .save(&path)
        .expect("save png");
    eprintln!("written to {}", path.display());
    path
}

/// The pixel at `(x, y)`, RGB.
fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * SIZE + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2]]
}

/// How many pixels are not the cleared background.
fn covered(pixels: &[u8]) -> u32 {
    (0..SIZE * SIZE)
        .filter(|i| {
            let i = (*i * 4) as usize;
            pixels[i] > 8 || pixels[i + 1] > 8 || pixels[i + 2] > 8
        })
        .count() as u32
}

/// The brightest pixel of the picture, and where it is.
fn brightest(pixels: &[u8]) -> ([u8; 3], u32, u32) {
    let mut best = ([0u8; 3], 0, 0);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let p = pixel(pixels, x, y);
            let sum = p[0] as u32 + p[1] as u32 + p[2] as u32;
            let b = best.0[0] as u32 + best.0[1] as u32 + best.0[2] as u32;
            if sum > b {
                best = (p, x, y);
            }
        }
    }
    best
}

/// **The committed fixture draws, and draws the colours it was given.**
///
/// This is the CI evidence: a field of four splats of known colour comes out
/// as four coloured regions on a black picture. A draw that puts nothing on
/// the screen, or that loses a channel, fails here.
#[test]
#[ignore = "slow: gpu: a field of splats drawn and read back, ~5 s in debug"]
fn a_field_of_splats_is_drawn_in_the_colours_it_carries() {
    let Some(gpu) = gpu() else { return };
    let content = content_of(synthetic_field());
    let pixels = draw(&gpu, &content, 200.0);
    let _ = write_png(&pixels, "synthetic");

    let covered = covered(&pixels);
    assert!(
        covered > 200,
        "the four splats cover some of the picture: {covered} pixels"
    );
    assert!(
        covered < SIZE * SIZE / 2,
        "and not the whole of it: {covered} pixels"
    );

    // Each splat's own colour is somewhere in the picture, and a channel
    // that was never asked for is nowhere near it.
    let mut found = [false; 3];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let [r, g, b] = pixel(&pixels, x, y);
            if r > 120 && g < 60 && b < 60 {
                found[0] = true;
            }
            if g > 120 && r < 60 && b < 60 {
                found[1] = true;
            }
            if b > 120 && r < 60 && g < 60 {
                found[2] = true;
            }
        }
    }
    assert_eq!(
        found, [true; 3],
        "red, green and blue each have a splat of their own: {found:?}"
    );
}

/// **A field is drawn where the eye is, and grows as the eye comes in.**
///
/// The same field twice, from 400 m and from 100 m: the near picture covers
/// more. This is the projection doing its work — a field drawn at a fixed
/// size on the screen, or not projected at all, fails it.
#[test]
#[ignore = "slow: gpu: the same field from two distances, ~5 s in debug"]
fn a_field_grows_on_the_screen_as_the_eye_comes_in() {
    let Some(gpu) = gpu() else { return };
    let content = content_of(synthetic_field());
    let far = covered(&draw(&gpu, &content, 400.0));
    let near = covered(&draw(&gpu, &content, 100.0));
    assert!(
        near > far * 2,
        "the field covers more of the picture from nearer: {far} far, {near} near"
    );
}

/// **A field from a file on disk, drawn and written out.**
///
/// `TUILE_SPLAT_GLB` names a glb carrying `KHR_gaussian_splatting`; skipped
/// when unset, so no dataset has to be committed to carry this. The glb is
/// read, decoded, drawn and written to `TUILE_SPLAT_PNG`.
///
/// What it asserts is deliberately thin — the file is whatever was handed to
/// it, so its splat count and colours are not known here. It asserts that
/// the field decoded, that it has splats, and that they put something on the
/// screen. The picture is the rest of the answer, and a person reads it.
#[test]
#[ignore = "slow: gpu: a field read from a glb on disk, ~5 s in debug"]
fn a_field_from_a_file_is_drawn_and_written_out() {
    let Ok(path) = std::env::var("TUILE_SPLAT_GLB") else {
        eprintln!("skipping: TUILE_SPLAT_GLB names no glb");
        return;
    };
    let Some(gpu) = gpu() else { return };
    let bytes = std::fs::read(&path).expect("the glb");
    // Placed about the same origin the fixture is, so one `draw` frames
    // both. The transform carries the file's own local coordinates to
    // `ORIGIN` and the rebase takes them straight back off, so the means
    // come out as the small numbers the file holds. Decoding at the
    // identity instead would subtract an earth radius from them and spend
    // the whole of an f32's precision doing it.
    let hints = tuile_core::content::ContentHints {
        world_transform: glam::DMat4::from_translation(ORIGIN),
        origin_ecef: ORIGIN,
        geometric_error: 0.0,
        stored: tuile_core::texels::StoredPlan::OFF,
    };
    let content = tuile_core::content::decode(&bytes, &hints).expect("a decoded glb");
    let field = content
        .points
        .iter()
        .find_map(|p| p.splats.as_ref())
        .expect("the glb carries a field of gaussian splats");
    let splats = field.len();
    let degree = field.sh_rest.as_ref().map_or(0, |sh| sh.degree);
    eprintln!("{path}: {splats} splats, spherical harmonics of degree {degree}");
    assert!(splats > 0, "the field has splats");

    // Framed to the field: the eye far enough out that the whole of it is in
    // the picture, whatever its extent.
    let reach = field
        .means
        .iter()
        .flat_map(|m| m.iter())
        .fold(1.0f32, |a, v| a.max(v.abs()));
    let up = (reach as f64 * 2.5).max(10.0);
    let pixels = draw(&gpu, &content, up);
    let path = write_png(&pixels, "from-file");
    let covered = covered(&pixels);
    let (bright, bx, by) = brightest(&pixels);
    eprintln!(
        "{covered} pixels covered, brightest {bright:?} at ({bx}, {by}), eye {up:.0} m up, {}",
        path.display()
    );
    assert!(
        covered > 0,
        "a field of {splats} splats put something on the screen"
    );
}
