// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Cast shadows, headless: a wall standing on a floor, the sun low behind
//! it, shades the floor on its far side when a frame asks for shadows —
//! and a frame that asks for none, or for a strength of zero, draws the
//! floor as it always did, byte for byte.

use glam::{DVec3, Mat4, Vec3};
use tuile_core::content::{DecodedMesh, DecodedTexture, DecodedTileContent, MaterialDesc};
use tuile_overlay::{OverlayBlend, OverlayDepth, OverlayMesh};
use tuile_wgpu::{
    prepare, GpuContext, ShadowFrame, SunView, TileRenderer, ViewUniform, WorldOverlayRenderer,
    WorldOverlayView, DEPTH_FORMAT, SAMPLES,
};

const SIZE: u32 = 128;
/// The scene's rebasing origin, on the globe's z axis: the floor's normal
/// is up there.
const ORIGIN: DVec3 = DVec3::new(0.0, 0.0, 6_400_000.0);
/// The eye, straight above the origin, looking down.
const DISTANCE: f32 = 12.0;
/// Towards the sun: low, from +x, so that the wall at x = 0 shades x < 0.
const TO_SUN: Vec3 = Vec3::new(1.0, 0.0, 0.6);

fn gpu() -> Option<GpuContext> {
    match pollster::block_on(GpuContext::headless()) {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {e}"
            );
            eprintln!("SKIP headless render test: {e}");
            None
        }
    }
}

fn grey(positions: Vec<[f32; 3]>, normal: [f32; 3]) -> DecodedMesh {
    let n = positions.len();
    DecodedMesh {
        positions,
        normals: Some(vec![normal; n]),
        uvs: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]),
        indices: vec![0, 2, 1, 1, 2, 3],
        material: MaterialDesc {
            base_color_factor: [1.0; 4],
            base_color_texture: Some(0),
            unlit: false,
        },
    }
}

/// A grey floor over [-4, 4]² at z = 0 and, when asked, a wall along y at
/// x = 0, two metres high, facing the sun.
fn scene(wall: bool) -> DecodedTileContent {
    let mut meshes = vec![grey(
        vec![
            [-4.0, 4.0, 0.0],
            [4.0, 4.0, 0.0],
            [-4.0, -4.0, 0.0],
            [4.0, -4.0, 0.0],
        ],
        [0.0, 0.0, 1.0],
    )];
    if wall {
        meshes.push(grey(
            vec![
                [0.0, -4.0, 2.0],
                [0.0, 4.0, 2.0],
                [0.0, -4.0, 0.0],
                [0.0, 4.0, 0.0],
            ],
            [1.0, 0.0, 0.0],
        ));
    }
    DecodedTileContent {
        shed: Vec::new(),
        apart: None,
        water: None,
        withheld_drape: None,
        copyright: None,
        meshes,
        points: Vec::new(),
        textures: vec![DecodedTexture::from_rgba8(1, 1, vec![160, 160, 160, 255])],
        imagery: Vec::new(),
        local_origin_ecef: ORIGIN,
        transform_local: Mat4::IDENTITY,
    }
}

/// Looking down from `DISTANCE`, the sun where `TO_SUN` says, no air.
fn view() -> ViewUniform {
    let proj = glam::camera::rh::proj::directx::perspective(50f32.to_radians(), 1.0, 0.1, 100.0);
    let look =
        glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 0.0, DISTANCE), Vec3::ZERO, Vec3::Y);
    let travel = -TO_SUN.normalize();
    ViewUniform {
        view_proj: (proj * look).to_cols_array(),
        sun_dir: [travel.x, travel.y, travel.z, 0.0],
        params: [0.2, 0.0, 0.0, 0.0],
        atmosphere: tuile_atmosphere::AerialPerspective {
            eye: [0.0, 0.0, DISTANCE, 0.0],
            ..Default::default()
        },
    }
}

/// Rays to every side: a camera that sees everything.
const ALL_ROUND: [Vec3; 6] = [
    Vec3::X,
    Vec3::NEG_X,
    Vec3::Y,
    Vec3::NEG_Y,
    Vec3::Z,
    Vec3::NEG_Z,
];

/// Renders `tile` once, with shadows of `strength` when `Some`, and reads
/// the pixels back.
fn render(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    strength: Option<f32>,
) -> Vec<u8> {
    render_with(gpu, renderer, tile, strength, view(), &[])
}

/// As [`render`], through `view`, with a host's `shapes` in the scene.
fn render_with(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    strength: Option<f32>,
    view: ViewUniform,
    shapes: &[OverlayMesh],
) -> Vec<u8> {
    let mut overlay = WorldOverlayRenderer::new(gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    overlay
        .set_meshes(gpu, shapes, ORIGIN, None)
        .expect("sound shapes");
    overlay.set_view(
        &gpu.queue,
        &WorldOverlayView::new(Mat4::from_cols_array(&view.view_proj), Vec3::X, Vec3::Y),
    );
    renderer.set_view(&gpu.queue, &view);
    // The sun's view is from the render origin, what the tile's positions
    // and the shader's `world` are from: here the scene's origin, not the
    // eye above it (the viewer draws from its eye, and fits from it).
    let fit = strength.map(|strength| {
        let view = SunView::fitted(
            TO_SUN,
            ORIGIN,
            [tile.bounding_sphere_from(ORIGIN)].into_iter(),
            &ALL_ROUND,
            1000.0,
            renderer.shadow_side(),
        )
        .expect("a sun view");
        ShadowFrame::one(view, strength)
    });
    renderer.set_shadows(&gpu.queue, fit.as_ref());
    if let Some(frame) = &fit {
        renderer.render_shadows(gpu, frame, ORIGIN, [tile].into_iter(), Some(&overlay));
    }

    let texture = |label, samples, format, usage| {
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
    let color = texture(
        "shadow colour",
        1,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let msaa = texture(
        "shadow msaa",
        SAMPLES,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let depth = texture(
        "shadow depth",
        SAMPLES,
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let color_view = color.create_view(&Default::default());
    let msaa_view = msaa.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());

    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shadow pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                resolve_target: Some(&color_view),
                depth_slice: None,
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
            ..Default::default()
        });
        renderer.render(&mut pass, [tile].into_iter(), false);
        overlay.render_in_scene(renderer, &mut pass);
    }
    let bytes_per_row = SIZE * 4;
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("shadow readback"),
        size: u64::from(bytes_per_row * SIZE),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &color,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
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
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map readback"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    slice.get_mapped_range().expect("map range").to_vec()
}

/// The pixel `x` metres east of the centre on the floor's middle row —
/// the floor spans ±4 m over the picture at this distance and field,
/// 4 m ≈ 54 pixels — as its red channel.
fn floor_at(pixels: &[u8], x: f32) -> u8 {
    let half = SIZE as f32 / 2.0;
    let px = (half + x * 13.5).round() as u32;
    pixels[((SIZE / 2 * SIZE + px) * 4) as usize]
}

fn save(pixels: &[u8], name: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
    std::fs::create_dir_all(&dir).expect("create test-renders dir");
    image::RgbaImage::from_raw(SIZE, SIZE, pixels.to_vec())
        .expect("image from raw")
        .save(dir.join(name))
        .expect("save png");
}

#[test]
fn a_wall_shades_the_floor_behind_it_and_only_when_asked() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let walled = prepare(&gpu, &scene(true), ORIGIN);

    let without = render(&gpu, &renderer, &walled, None);
    let shaded = render(&gpu, &renderer, &walled, Some(1.0));
    let half = render(&gpu, &renderer, &walled, Some(0.5));
    let none = render(&gpu, &renderer, &walled, Some(0.0));
    save(&without, "shadows_off.png");
    save(&shaded, "shadows_on.png");

    // Behind the wall (west of it, the sun in the east) the floor is in
    // shadow: darker than without shadows, and darker the stronger they
    // are. In front of it, lit exactly as before.
    let (behind, before) = (-1.5, 2.5);
    assert!(
        floor_at(&shaded, behind) + 40 < floor_at(&without, behind),
        "shaded {} vs lit {}",
        floor_at(&shaded, behind),
        floor_at(&without, behind)
    );
    assert!(
        floor_at(&shaded, behind) < floor_at(&half, behind)
            && floor_at(&half, behind) < floor_at(&without, behind),
        "strength orders the shade: {} < {} < {}",
        floor_at(&shaded, behind),
        floor_at(&half, behind),
        floor_at(&without, behind)
    );
    assert_eq!(
        floor_at(&shaded, before),
        floor_at(&without, before),
        "the floor the sun reaches is lit as before"
    );
    // No shadows asked, or shadows of nothing: the picture as it was.
    assert_eq!(none, without, "a strength of zero draws as without shadows");
}

#[test]
fn a_floor_alone_casts_nothing_on_itself() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let floor = prepare(&gpu, &scene(false), ORIGIN);
    let without = render(&gpu, &renderer, &floor, None);
    let shaded = render(&gpu, &renderer, &floor, Some(1.0));
    // Flat ground under a low sun: the map holds the floor itself, which
    // the offset off its surface keeps from shading it. The same picture,
    // within the comparison filter's rounding.
    for x in [-3.0, -1.0, 0.0, 1.5, 3.0] {
        let (a, b) = (floor_at(&shaded, x), floor_at(&without, x));
        assert!(a.abs_diff(b) <= 2, "at {x}: {a} with shadows, {b} without");
    }
}

/// A host's plate standing in the scene, level, one metre over the floor's
/// east side, grey.
fn plate() -> OverlayMesh {
    OverlayMesh {
        origin_ecef: ORIGIN.to_array(),
        positions: vec![
            [1.0, -4.0, 1.0],
            [2.0, -4.0, 1.0],
            [2.0, 4.0, 1.0],
            [1.0, 4.0, 1.0],
        ],
        colors: vec![[0.5, 0.5, 0.5, 1.0]; 4],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        indices: vec![0, 1, 2, 0, 2, 3],
        depth: OverlayDepth::Scene,
        blend: OverlayBlend::Opaque,
        ..Default::default()
    }
}

#[test]
fn a_shape_in_the_scene_shades_the_ground_and_goes_dark_with_it() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let floor = prepare(&gpu, &scene(false), ORIGIN);
    let draw = |view, shapes: &[OverlayMesh]| {
        render_with(&gpu, &renderer, &floor, Some(1.0), view, shapes)
    };
    let bare = draw(view(), &[]);
    let day = draw(view(), &[plate()]);
    save(&day, "shape_in_scene.png");
    // The sun is at 0.6 up for 1 east: a metre up, the plate shades the
    // floor 1.67 m west of itself, from -0.67 to 0.33.
    assert!(
        floor_at(&day, -0.2) + 40 < floor_at(&bare, -0.2),
        "under the plate's shadow {} vs {}",
        floor_at(&day, -0.2),
        floor_at(&bare, -0.2)
    );
    assert!(floor_at(&day, -2.5).abs_diff(floor_at(&bare, -2.5)) <= 2);
    // The sun under the floor: the plate keeps the ambient light alone.
    let mut night = view();
    night.sun_dir = [0.0, 0.0, 1.0, 0.0];
    let night = draw(night, &[plate()]);
    assert!(
        floor_at(&night, 1.6) + 40 < floor_at(&day, 1.6),
        "the plate by night {} vs by day {}",
        floor_at(&night, 1.6),
        floor_at(&day, 1.6)
    );
}
