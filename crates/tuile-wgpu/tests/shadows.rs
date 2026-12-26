// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Cast shadows, headless: a wall standing on a floor, the sun low behind
//! it, shades the floor on its far side when a frame asks for shadows —
//! and a frame that asks for none, or for a strength of zero, draws the
//! floor as it always did, byte for byte. The sun's map exists only while
//! shadows are drawn, and its bytes are what the frame charges the
//! graphics budget; a photograph's shading changes nothing unless a look
//! states it.

use glam::{DVec3, Mat4, Vec3};
use tuile_core::content::{DecodedMesh, DecodedTexture, DecodedTileContent, MaterialDesc};
use tuile_wgpu::{
    prepare, GpuContext, ShadowFrame, SunView, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES,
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
    view_with([0.2, 0.0, 0.0, 0.0])
}

/// [`view`], with the ground's `params`: its ambient and its diagnostic.
fn view_with(params: [f32; 4]) -> ViewUniform {
    let proj = glam::camera::rh::proj::directx::perspective(50f32.to_radians(), 1.0, 0.1, 100.0);
    let look =
        glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 0.0, DISTANCE), Vec3::ZERO, Vec3::Y);
    let travel = -TO_SUN.normalize();
    ViewUniform {
        view_proj: (proj * look).to_cols_array(),
        sun_dir: [travel.x, travel.y, travel.z, 0.0],
        params,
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

/// The side the tests hold the sun's map at.
const SIDE: u32 = 1024;

/// Renders `tile` once, with shadows of `strength` when `Some`, and reads
/// the pixels back.
fn render(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    strength: Option<f32>,
) -> Vec<u8> {
    render_with(gpu, renderer, tile, strength, &view())
}

/// [`render`], through `uniform`.
fn render_with(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    strength: Option<f32>,
    uniform: &ViewUniform,
) -> Vec<u8> {
    renderer.set_view(&gpu.queue, uniform);
    // The map is held while shadows are asked for, and let go of after.
    renderer.hold_shadow_map(gpu, strength.map(|_| SIDE));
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
            renderer.shadow_side().expect("a map held"),
        )
        .expect("a sun view");
        ShadowFrame { view, strength }
    });
    renderer.set_shadows(&gpu.queue, fit.as_ref());
    if fit.is_some() {
        renderer.render_shadows(gpu, [tile].into_iter());
    }
    let pixels = draw(gpu, renderer, tile);
    renderer.set_shadows(&gpu.queue, None);
    renderer.hold_shadow_map(gpu, None);
    pixels
}

/// The frame's pass over `tile`, read back.
fn draw(gpu: &GpuContext, renderer: &TileRenderer, tile: &tuile_wgpu::PreparedTile) -> Vec<u8> {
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
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage has no unit for the sun's map");
        return;
    }
    let walled = prepare(&gpu, &scene(true), ORIGIN);

    let without = render(&gpu, &mut renderer, &walled, None);
    let shaded = render(&gpu, &mut renderer, &walled, Some(1.0));
    let half = render(&gpu, &mut renderer, &walled, Some(0.5));
    let none = render(&gpu, &mut renderer, &walled, Some(0.0));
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
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage has no unit for the sun's map");
        return;
    }
    let floor = prepare(&gpu, &scene(false), ORIGIN);
    let without = render(&gpu, &mut renderer, &floor, None);
    let shaded = render(&gpu, &mut renderer, &floor, Some(1.0));
    // Flat ground under a low sun: the map holds the floor itself, which
    // the offset off its surface keeps from shading it. The same picture,
    // within the comparison filter's rounding.
    for x in [-3.0, -1.0, 0.0, 1.5, 3.0] {
        let (a, b) = (floor_at(&shaded, x), floor_at(&without, x));
        assert!(a.abs_diff(b) <= 2, "at {x}: {a} with shadows, {b} without");
    }
}

/// **The sun's map exists only while shadows are drawn, and what the frame
/// charges the budget for it is its bytes.** A renderer makes none of its
/// own accord; held, it is its side squared, four bytes a texel, which the
/// frame's reservation carries (`ClientMessage::ReserveFrame`, as the
/// viewer sends it beside its local tone); let go of, the charge is
/// released. The imagery keeps the slots it had without any map: the
/// map never takes one of theirs.
#[test]
fn the_suns_map_is_held_only_while_shadows_are_drawn_and_charged_for_it() {
    use tuile_core::budget::{Budget, BudgetConfig, Bytes};
    let Some(gpu) = gpu() else { return };
    let units = gpu.device.limits().max_sampled_textures_per_shader_stage;
    assert_eq!(
        gpu.imagery_slots,
        tuile_core::raster::imagery_slots_capped(
            units - tuile_atmosphere::gpu::GROUND_TEXTURES,
            tuile_core::raster::USEFUL_IMAGERY_SLOTS,
        ),
        "the imagery's slots are counted as without shadows"
    );
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let mut budget = Budget::new(BudgetConfig::interactive(Bytes(2 << 30))).expect("a budget");
    let mut charge = |renderer: &TileRenderer| {
        budget
            .reserve_frame(Bytes(renderer.shadow_map_bytes()))
            .expect("within the pool");
        budget.config().frame_reserved.0
    };

    // Off, as every renderer starts: no map, nothing charged.
    assert_eq!(renderer.shadow_side(), None);
    assert_eq!(renderer.shadow_map_bytes(), 0);
    assert_eq!(charge(&renderer), 0);
    if !renderer.shadows_available() {
        // No unit for the map: nothing is ever held.
        renderer.hold_shadow_map(&gpu, Some(SIDE));
        assert_eq!((renderer.shadow_side(), charge(&renderer)), (None, 0));
        return;
    }

    // On: the map's bytes, charged.
    renderer.hold_shadow_map(&gpu, Some(SIDE));
    let bytes = u64::from(SIDE).pow(2) * tuile_wgpu::SHADOW_TEXEL_BYTES;
    assert_eq!(renderer.shadow_side(), Some(SIDE));
    assert_eq!(renderer.shadow_map_bytes(), bytes);
    assert_eq!(charge(&renderer), bytes);
    // A step down: made again at the new side, the charge with it.
    renderer.hold_shadow_map(&gpu, Some(SIDE / 2));
    assert_eq!(renderer.shadow_map_bytes(), bytes / 4);
    assert_eq!(charge(&renderer), bytes / 4);
    // A side past what the device binds is the device's.
    let most = gpu.device.limits().max_texture_dimension_2d;
    renderer.hold_shadow_map(&gpu, Some(u32::MAX));
    assert_eq!(renderer.shadow_side(), Some(most));
    // Off again: let go of, released.
    renderer.hold_shadow_map(&gpu, None);
    assert_eq!(renderer.shadow_side(), None);
    assert_eq!(charge(&renderer), 0);
}

/// The light a geometry view's pixel says reached the floor, as a share of
/// the sun's on level ground: the view draws `0.15 + 0.85 · lambert`,
/// linear, into an sRGB target.
fn sun_share_of(pixel: u8) -> f32 {
    let encoded = f32::from(pixel) / 255.0;
    let linear = if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    };
    let lambert = TO_SUN.normalize().z;
    (linear - 0.15) / (0.85 * lambert)
}

/// **A cast shadow takes the sun it is asked to, measured; the lit side is
/// untouched.** In the geometry view (flat light, no imagery, no air) the
/// floor behind the wall gets none of the sun at a strength of one, half
/// at a half, and the floor before it all of it, exactly as without
/// shadows. The bounds are the comparison filter's and the target's
/// rounding: one step of eight bits is about 1 % of the sun here.
#[test]
fn a_cast_shadow_takes_the_measured_share_of_the_sun() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage has no unit for the sun's map");
        return;
    }
    let walled = prepare(&gpu, &scene(true), ORIGIN);
    let geometry = view_with([0.2, 3.0, 0.0, 0.0]);
    let lit = render_with(&gpu, &mut renderer, &walled, None, &geometry);
    let shaded = render_with(&gpu, &mut renderer, &walled, Some(1.0), &geometry);
    let half = render_with(&gpu, &mut renderer, &walled, Some(0.5), &geometry);
    let (behind, before) = (-1.5, 2.5);
    let share = |pixels: &[u8], x| sun_share_of(floor_at(pixels, x));
    assert!(
        (0.97..=1.03).contains(&share(&lit, behind)),
        "without shadows the floor has the sun: {}",
        share(&lit, behind)
    );
    assert!(
        share(&shaded, behind) <= 0.03,
        "in the shadow, none of it: {}",
        share(&shaded, behind)
    );
    assert!(
        (0.47..=0.53).contains(&share(&half, behind)),
        "at a half strength, half of it: {}",
        share(&half, behind)
    );
    assert_eq!(
        floor_at(&shaded, before),
        floor_at(&lit, before),
        "the floor the sun reaches is lit as without shadows"
    );
}

/// The physical atmosphere over the test's scene, for a look `photo`: the
/// sun where `TO_SUN` says, the eye above the floor.
fn under_the_air(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    photo: Option<tuile_atmosphere::PhotoShade>,
) -> Vec<u8> {
    let look = tuile_atmosphere::SkyLook {
        photo_shade: photo,
        ..Default::default()
    };
    renderer.set_air(tuile_atmosphere::AtmosphereParams::default(), look);
    let eye = ORIGIN + DVec3::new(0.0, 0.0, f64::from(DISTANCE));
    let travel = -TO_SUN.normalize().as_dvec3();
    let frame = tuile_wgpu::SkyFrame {
        bodies: tuile_wgpu::Lights::fixed(travel, None).at(0.0, eye),
        view: tuile_wgpu::SkyView {
            eye,
            render_origin: ORIGIN,
            forward: DVec3::NEG_Z,
            up: DVec3::Y,
            fov_y: 50f64.to_radians(),
            aspect: 1.0,
            height_px: SIZE,
            ground_height: 0.0,
        },
        wall: 0.0,
    };
    renderer.set_sky(gpu, Some(&frame));
    let mut uniform = view_with([0.25, 0.0, 0.0, 0.0]);
    let centre = -ORIGIN;
    uniform.atmosphere.earth = [
        centre.x as f32,
        centre.y as f32,
        centre.z as f32,
        tuile_core::geo::WGS84_A as f32,
    ];
    render_with(gpu, renderer, tile, None, &uniform)
}

/// **A photograph's shading changes nothing unless a look states it.**
/// Under the physical atmosphere, imagery drawn with no statement is drawn
/// the same whether or not a statement came and went before; stated, the
/// picture moves — the statement is heard, at run time, through the look.
#[test]
fn a_photographs_shading_changes_nothing_unless_stated() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let floor = prepare(&gpu, &scene(true), ORIGIN);
    let plain = under_the_air(&gpu, &mut renderer, &floor, None);
    let stated = under_the_air(
        &gpu,
        &mut renderer,
        &floor,
        Some(tuile_atmosphere::PhotoShade::default()),
    );
    let again = under_the_air(&gpu, &mut renderer, &floor, None);
    assert_eq!(again, plain, "withdrawn, the statement leaves no trace");
    let moved = plain
        .chunks(4)
        .zip(stated.chunks(4))
        .filter(|(a, b)| a[..3].iter().zip(&b[..3]).any(|(x, y)| x.abs_diff(*y) > 2))
        .count();
    assert!(
        moved > (SIZE * SIZE / 10) as usize,
        "stated, the shading is drawn: {moved} pixels moved"
    );
}
