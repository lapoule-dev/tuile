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
use tuile_core::budget::{Bytes, FrameDeadline, Micros};
use tuile_core::content::{DecodedMesh, DecodedTexture, DecodedTileContent, MaterialDesc};
use tuile_overlay::{OverlayBlend, OverlayDepth, OverlayMesh, OverlayShadow};
use tuile_wgpu::{
    prepare, GpuContext, ShadowFrame, ShadowMapSize, SunView, TileRenderer, ViewUniform,
    WorldOverlayRenderer, WorldOverlayView, DEPTH_FORMAT, SAMPLES,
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
        bound: None,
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

/// One map of the sun, `side` texels across.
fn one_map(side: u32) -> ShadowMapSize {
    ShadowMapSize { side, maps: 1 }
}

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
    render_shapes(gpu, renderer, tile, strength, uniform, &[])
}

/// [`render_with`], with a host's `shapes` in the scene.
fn render_shapes(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    strength: Option<f32>,
    uniform: &ViewUniform,
    shapes: &[OverlayMesh],
) -> Vec<u8> {
    render_on(gpu, renderer, tile, strength, uniform, shapes, SIDE)
}

/// [`render_shapes`], the sun's map `side` texels across.
fn render_on(
    gpu: &GpuContext,
    renderer: &mut TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    strength: Option<f32>,
    uniform: &ViewUniform,
    shapes: &[OverlayMesh],
    side: u32,
) -> Vec<u8> {
    let origin = tile.origin_ecef();
    let mut overlay = WorldOverlayRenderer::new(gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    overlay
        .set_meshes(gpu, shapes, origin, None)
        .expect("sound shapes");
    overlay.set_view(
        &gpu.queue,
        &WorldOverlayView::new(Mat4::from_cols_array(&uniform.view_proj), Vec3::X, Vec3::Y),
    );
    renderer.set_view(&gpu.queue, uniform);
    // The map is held while shadows are asked for, and let go of after.
    renderer.hold_shadow_map(gpu, strength.map(|_| one_map(side)));
    // The sun's view is from the render origin, what the tile's positions
    // and the shader's `world` are from: here the scene's origin, not the
    // eye above it (the viewer draws from its eye, and fits from it).
    let fit = strength.map(|strength| {
        let view = SunView::fitted(
            -Vec3::from_slice(&uniform.sun_dir[..3]),
            origin,
            [tile.bounding_sphere_from(origin)].into_iter(),
            &ALL_ROUND,
            1000.0,
            renderer.shadow_map_size().expect("a map held").side,
        )
        .expect("a sun view");
        ShadowFrame::one(view, strength)
    });
    renderer.set_shadows(&gpu.queue, fit.as_ref());
    if let Some(frame) = &fit {
        renderer.render_shadows(gpu, frame, origin, [tile].into_iter(), Some(&overlay));
    }
    let pixels = draw(gpu, renderer, tile, &overlay);
    renderer.set_shadows(&gpu.queue, None);
    renderer.hold_shadow_map(gpu, None);
    pixels
}

/// The frame's pass over `tile` and the shapes `overlay` holds, read back.
fn draw(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    overlay: &WorldOverlayRenderer,
) -> Vec<u8> {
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
        overlay.render_with_shadows(renderer, &mut pass);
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
    use tuile_core::budget::{Budget, BudgetConfig};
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
    assert_eq!(renderer.shadow_map_size(), None);
    assert_eq!(renderer.shadow_map_bytes(), 0);
    assert_eq!(charge(&renderer), 0);
    if !renderer.shadows_available() {
        // No unit for the map: nothing is ever held.
        renderer.hold_shadow_map(&gpu, Some(one_map(SIDE)));
        assert_eq!((renderer.shadow_map_size(), charge(&renderer)), (None, 0));
        return;
    }

    // On: the map's bytes, charged.
    renderer.hold_shadow_map(&gpu, Some(one_map(SIDE)));
    let bytes = u64::from(SIDE).pow(2) * tuile_wgpu::SHADOW_TEXEL_BYTES;
    assert_eq!(renderer.shadow_map_size(), Some(one_map(SIDE)));
    assert_eq!(renderer.shadow_map_bytes(), bytes);
    assert_eq!(charge(&renderer), bytes);
    // A step down: made again at the new side, the charge with it.
    renderer.hold_shadow_map(&gpu, Some(one_map(SIDE / 2)));
    assert_eq!(renderer.shadow_map_bytes(), bytes / 4);
    assert_eq!(charge(&renderer), bytes / 4);
    // Three maps: three times one.
    let three = ShadowMapSize {
        side: SIDE,
        maps: 3,
    };
    renderer.hold_shadow_map(&gpu, Some(three));
    assert_eq!(renderer.shadow_map_size(), Some(three));
    assert_eq!(renderer.shadow_map_bytes(), 3 * bytes);
    assert_eq!(charge(&renderer), 3 * bytes);
    // A side past what the device binds is the device's.
    let most = gpu.device.limits().max_texture_dimension_2d;
    renderer.hold_shadow_map(&gpu, Some(one_map(u32::MAX)));
    assert_eq!(renderer.shadow_map_size(), Some(one_map(most)));
    // Off again: let go of, released.
    renderer.hold_shadow_map(&gpu, None);
    assert_eq!(renderer.shadow_map_size(), None);
    assert_eq!(charge(&renderer), 0);
}

/// The light a geometry view's pixel says reached the floor, as a share of
/// the sun's on level ground: the view draws `0.15 + 0.85 · lambert`,
/// linear, into an sRGB target.
fn sun_share_of(pixel: u8) -> f32 {
    let lambert = TO_SUN.normalize().z;
    (linear(pixel) - 0.15) / (0.85 * lambert)
}

/// A pixel of the sRGB target, linear.
fn linear(pixel: u8) -> f32 {
    let encoded = f32::from(pixel) / 255.0;
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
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
    // Imagery that is the ground's own colour is no photograph: the same
    // statement leaves it lit as a reflectance.
    renderer.set_ground_pictures(tuile_wgpu::Pictures::Reflectance);
    let reflectance = under_the_air(
        &gpu,
        &mut renderer,
        &floor,
        Some(tuile_atmosphere::PhotoShade::default()),
    );
    assert_eq!(
        reflectance, plain,
        "a reflectance is not shaded as a photograph"
    );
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

/// The share of the plate's shadow and of the plate's own light, measured:
/// in the shadow the floor keeps its ambient light alone, and a plate the
/// sun is under keeps no more than that of its colour.
#[test]
fn a_shape_in_the_scene_shades_the_ground_and_goes_dark_with_it() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage has no unit for the sun's map");
        return;
    }
    let floor = prepare(&gpu, &scene(false), ORIGIN);
    let ambient = 0.2;
    let day_view = view_with([ambient, 0.0, 0.0, 0.0]);
    let mut draw = |uniform: &ViewUniform, shapes: &[OverlayMesh]| {
        render_shapes(&gpu, &mut renderer, &floor, Some(1.0), uniform, shapes)
    };
    let bare = draw(&day_view, &[]);
    let day = draw(&day_view, &[plate()]);
    let lit = |pixels: &[u8], x| linear(floor_at(pixels, x));
    // The sun is at 0.6 up for 1 east: a metre up, the plate shades the
    // floor 1.67 m west of itself, from -0.67 to 0.33.
    let up = TO_SUN.normalize().z;
    let kept = ambient / (ambient + (1.0 - ambient) * up);
    let shade = lit(&day, -0.2) / lit(&bare, -0.2);
    assert!(
        (shade - kept).abs() < 0.03,
        "in the plate's shadow {shade} of the light, the sky's share {kept}"
    );
    assert!(floor_at(&day, -2.5).abs_diff(floor_at(&bare, -2.5)) <= 2);
    // The sun under the floor: the plate keeps the ambient light alone.
    let mut night_view = day_view;
    night_view.sun_dir = [0.0, 0.0, 1.0, 0.0];
    let night = draw(&night_view, &[plate()]);
    let left = lit(&night, 1.6) / lit(&day, 1.6);
    assert!(
        (left - kept).abs() < 0.03,
        "by night the plate keeps {left} of its day, the sky's share {kept}"
    );
}

/// **A flat shape casts and is shaded where it asks to be.** Of its own
/// colour, with no normals: under another that casts, it keeps the ambient
/// share of its colour, the share the ground keeps; asked nothing, it is its
/// own colour whatever stands over it, and shades nothing.
#[test]
fn a_flat_shape_casts_and_is_shaded_only_where_it_asks() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage has no unit for the sun's map");
        return;
    }
    let floor = prepare(&gpu, &scene(false), ORIGIN);
    let ambient = 0.2;
    let view = view_with([ambient, 0.0, 0.0, 0.0]);
    let flat = |shadow| OverlayMesh {
        normals: Vec::new(),
        depth: OverlayDepth::Terrain,
        shadow,
        ..plate()
    };
    // Laid a hand's breadth over the floor, where the plate's shadow falls.
    let sheet = |shadow| OverlayMesh {
        positions: vec![
            [-1.0, -4.0, 0.1],
            [0.5, -4.0, 0.1],
            [0.5, 4.0, 0.1],
            [-1.0, 4.0, 0.1],
        ],
        ..flat(shadow)
    };
    let mut draw = |shapes: &[OverlayMesh]| {
        render_shapes(&gpu, &mut renderer, &floor, Some(1.0), &view, shapes)
    };
    let lit = |pixels: &[u8], x| linear(floor_at(pixels, x));
    let (cast, receive, none) = (
        OverlayShadow::Cast,
        OverlayShadow::Receive,
        OverlayShadow::None,
    );
    let own = draw(&[sheet(none)]);
    let shaded = draw(&[flat(cast), sheet(receive)]);
    let deaf = draw(&[flat(cast), sheet(none)]);
    let alone = draw(&[flat(none), sheet(receive)]);
    let kept = lit(&shaded, -0.2) / lit(&own, -0.2);
    assert!(
        (kept - ambient).abs() < 0.03,
        "in the shadow {kept} of its colour, the sky's share {ambient}"
    );
    for (what, pixels) in [("it asked nothing", &deaf), ("nothing casts", &alone)] {
        assert!(
            floor_at(pixels, -0.2).abs_diff(floor_at(&own, -0.2)) <= 1,
            "{what}: {} against its own {}",
            floor_at(pixels, -0.2),
            floor_at(&own, -0.2)
        );
    }
}

/// How far across, metres, the edge of the shadow of a wall `height` metres
/// high passes from a tenth of the light to nine tenths, looked at from
/// close: the picture is a quarter of a metre of the floor about it.
fn edge_width(gpu: &GpuContext, renderer: &mut TileRenderer, height: f32) -> f32 {
    const ACROSS: f32 = 0.25;
    let mut content = scene(true);
    for at in &mut content.meshes[1].positions {
        at[2] *= height / 2.0;
    }
    let walled = prepare(gpu, &content, ORIGIN);
    let edge = -height * TO_SUN.x / TO_SUN.z;
    let mut uniform = view();
    let eye = Vec3::new(edge, 0.0, DISTANCE);
    let field = 2.0 * (ACROSS / 2.0 / DISTANCE).atan();
    let proj = glam::camera::rh::proj::directx::perspective(field, 1.0, 0.1, 100.0);
    let look = glam::camera::rh::view::look_at_mat4(eye, eye - Vec3::Z, Vec3::Y);
    uniform.view_proj = (proj * look).to_cols_array();
    uniform.atmosphere.eye = [eye.x, eye.y, eye.z, 0.0];
    let mut shares = |strength| {
        let pixels = render_on(gpu, renderer, &walled, strength, &uniform, &[], 4 * SIDE);
        let row = (SIZE / 2 * SIZE * 4) as usize;
        let row = pixels[row..].as_chunks::<4>().0.iter().take(SIZE as usize);
        row.map(|p| linear(p[0])).collect::<Vec<f32>>()
    };
    let (lit, shaded) = (shares(None), shares(Some(1.0)));
    let kept: Vec<f32> = shaded.iter().zip(&lit).map(|(s, l)| s / l).collect();
    // West of the edge the sun reaches, east of it the wall stands before it.
    let (full, dark) = (kept[0], kept[SIZE as usize - 1]);
    assert!(full > 0.98 && dark < 0.6, "no edge: {full} to {dark}");
    let between = |k: &&f32| (0.1..0.9).contains(&((**k - dark) / (full - dark)));
    kept.iter().filter(between).count() as f32 * ACROSS / SIZE as f32
}

/// **A shadow's edge is as soft as the sun is wide at the distance of what
/// casts it.** The sun's disk, half a degree across, spreads the edge of a
/// wall's shadow over that angle times the way from the wall's top, laid on
/// the floor. For a wall two metres high its tenth-to-nine-tenths width is
/// held between half and twice that of the disk; a wall a quarter as high
/// has an edge less than half as wide, down to the map's own texel.
#[test]
fn a_shadows_edge_widens_with_the_distance_of_its_caster() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let compares_only = gpu.device.adapter_info().backend == wgpu::Backend::Gl;
    if compares_only || !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage does not read the sun's map as depths");
        return;
    }
    let (tall, low) = (
        edge_width(&gpu, &mut renderer, 2.0),
        edge_width(&gpu, &mut renderer, 0.5),
    );
    // The sun's radius, 16 minutes of arc, at the wall's top; on the floor,
    // longer by the sun's sine; a disk's light passes from a tenth to nine
    // tenths over 1.37 of its radius.
    let sine = TO_SUN.normalize().z;
    let expected = 1.37 * (16.0f32 / 60.0).to_radians().tan() * (2.0 / sine) / sine;
    assert!(
        (0.5 * expected..2.0 * expected).contains(&tall),
        "{tall} m wide, {expected} expected"
    );
    assert!(
        low < 0.5 * tall,
        "a low wall's edge {low} m, a tall one's {tall}"
    );
}

/// The [`scene`] on the equator, level there: a piece of the map, where
/// it is otherwise at the pole and on none. With the uniform that
/// looks down on it as [`view`] does on the other.
fn floor_on_the_map(wall: bool) -> (DecodedTileContent, ViewUniform) {
    // East, north and up at longitude and latitude zero.
    let turn = Mat4::from_cols(glam::Vec4::Y, glam::Vec4::Z, glam::Vec4::X, glam::Vec4::W);
    // Turned vertex by vertex: ground is never placed by a transform, and
    // what cuts it reads its vertices as they are.
    let mut floor = DecodedTileContent {
        local_origin_ecef: DVec3::new(tuile_core::geo::WGS84_A, 0.0, 0.0),
        ..scene(wall)
    };
    for mesh in &mut floor.meshes {
        let normals = mesh.normals.iter_mut().flatten();
        for v in mesh.positions.iter_mut().chain(normals) {
            *v = turn.transform_vector3(Vec3::from(*v)).to_array();
        }
    }
    let mut uniform = view();
    uniform.view_proj =
        (Mat4::from_cols_array(&uniform.view_proj) * turn.inverse()).to_cols_array();
    let travel = turn.transform_vector3(-TO_SUN.normalize());
    uniform.sun_dir[..3].copy_from_slice(&travel.to_array());
    (floor, uniform)
}

/// **A host's colour is the ground's own where its sheet lies, by its
/// strength, and nowhere else.** The west half of a sheet is red, the east
/// half clear, over the middle of the floor: under the red the floor is lit
/// as red ground is, half the way at half the strength; under the clear half
/// and past the sheet's edge not a pixel moves, nor with no strength, nor
/// once the sheets are let go of — with their bytes.
#[test]
fn a_hosts_colour_is_the_grounds_own_where_its_sheet_lies() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let (floor, uniform) = floor_on_the_map(false);
    let origin = floor.local_origin_ecef;
    let floor = prepare(&gpu, &floor, origin);
    let side = 8;
    let texel = |i: u32| {
        if i % side < side / 2 {
            [255, 0, 0, 255]
        } else {
            [0; 4]
        }
    };
    // Three metres each way, of the floor's four.
    let half = 3.0 / tuile_core::geo::WGS84_A;
    let paint = |strength: f32| tuile_wgpu::GroundPaint {
        bounds: [-half, -half, half, half],
        sheets: std::sync::Arc::new(vec![tuile_wgpu::Sheet {
            width: side,
            height: side,
            rgba: (0..side * side).flat_map(texel).collect(),
        }]),
        strength: [strength, 0.0, 0.0, 0.0],
    };
    if !renderer.paint_available() {
        let refused = renderer.set_paint(&gpu, Some((&paint(1.0), origin)));
        assert_eq!(refused, Err(tuile_wgpu::PaintRefusal::NoUnit));
        return;
    }
    let mut draw = |strength: Option<f32>| {
        let paint = strength.map(paint);
        let asked = paint.as_ref().map(|paint| (paint, origin));
        renderer.set_paint(&gpu, asked).expect("sheets it can lay");
        renderer.lay_paint(&gpu, FrameDeadline::UNBOUNDED);
        renderer.set_paint(&gpu, asked).expect("sheets it can lay");
        let held = renderer.paint_bytes();
        let pixels = render_with(&gpu, &mut renderer, &floor, None, &uniform);
        (pixels, held)
    };
    let (bare, none) = draw(None);
    let (whole, held) = draw(Some(1.0));
    let (part, _) = draw(Some(0.5));
    let (unseen, _) = draw(Some(0.0));
    let (after, left) = draw(None);
    assert_eq!((none, left), (0, 0), "nothing asked for, nothing held");
    assert!(held >= paint(1.0).bytes(), "{held} held");

    let green = |pixels: &[u8], x: f32| {
        let px = (SIZE as f32 / 2.0 + x * 13.5).round() as u32;
        linear(pixels[((SIZE / 2 * SIZE + px) * 4 + 1) as usize])
    };
    let red = |pixels: &[u8], x| linear(floor_at(pixels, x));
    // Red ground reflects all of the red the grey reflects a part of.
    let grey = linear(160);
    let gain = red(&whole, -1.5) / red(&bare, -1.5) * grey;
    assert!((gain - 1.0).abs() < 0.03, "red lit as red ground: {gain}");
    assert!(green(&whole, -1.5) < 0.003, "and nothing of the grey left");
    let kept = green(&part, -1.5) / green(&bare, -1.5);
    assert!(
        (kept - 0.5).abs() < 0.03,
        "at half a strength, half: {kept}"
    );
    for x in [1.5, 3.5, -3.5] {
        assert_eq!(floor_at(&whole, x), floor_at(&bare, x), "at {x}");
    }
    assert_eq!(unseen, bare, "no strength changes nothing");
    assert_eq!(after, bare, "let go of, no trace");
}

/// **Ground cut for a surface that stands in its place casts nothing.** The
/// wall shades the floor behind it; cut away, it is not drawn, and the floor
/// behind is as lit as without shadows.
#[test]
fn ground_cut_for_a_surface_casts_nothing() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.shadows_available() {
        eprintln!("SKIP: this device's ground stage has no unit for the sun's map");
        return;
    }
    let (walled, uniform) = floor_on_the_map(true);
    let walled = prepare(&gpu, &walled, walled.local_origin_ecef);
    // Over the wall: 1.2 m either side of it, and past both its ends.
    let degrees = |metres: f64| (metres / tuile_core::geo::WGS84_A).to_degrees();
    let (lon, lat) = (degrees(1.2), degrees(6.0));
    let over = tuile_wgpu::Footprint::of([[-lon, -lat], [lon, -lat], [lon, lat], [-lon, lat]]);
    assert!(over.is_some(), "a footprint");
    let mut share = |footprint| {
        walled.open_under(&gpu, footprint);
        renderer.set_ground_cut(&gpu, footprint.is_some());
        let lit = render_with(&gpu, &mut renderer, &walled, None, &uniform);
        let shaded = render_with(&gpu, &mut renderer, &walled, Some(1.0), &uniform);
        // Two metres behind the wall, within its shadow of 3.3 m.
        linear(floor_at(&shaded, -2.0)) / linear(floor_at(&lit, -2.0))
    };
    let (whole, cut) = (share(None), share(over));
    assert!(whole < 0.5, "the wall shades the floor behind it: {whole}");
    assert!(cut > 0.98, "cut away, it shades nothing: {cut}");
}

/// **Sheets are uploaded a part a frame, and what was drawn stays until the
/// new ones are whole.** Four large sheets, a deadline of one mebibyte a
/// frame: no frame writes more than that and one band of rows, the picture
/// of every frame but the last is the one of the sheets before, and the last
/// is the new colour's.
#[test]
fn sheets_on_their_way_leave_the_picture_as_it_was() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    if !renderer.paint_available() {
        eprintln!("SKIP: this device's ground stage has no unit for a host's paint");
        return;
    }
    const SIDE_TEXELS: u32 = 1024;
    let (floor, uniform) = floor_on_the_map(false);
    let origin = floor.local_origin_ecef;
    let floor = prepare(&gpu, &floor, origin);
    let half = 3.0 / tuile_core::geo::WGS84_A;
    let plain = |colour: [u8; 4], count: usize| tuile_wgpu::GroundPaint {
        bounds: [-half, -half, half, half],
        sheets: std::sync::Arc::new(vec![
            tuile_wgpu::Sheet {
                width: SIDE_TEXELS,
                height: SIDE_TEXELS,
                rgba: colour.repeat((SIDE_TEXELS * SIDE_TEXELS) as usize),
            };
            count
        ]),
        strength: [1.0; 4],
    };
    let (red, green) = (plain([255, 0, 0, 255], 1), plain([0, 255, 0, 255], 4));
    renderer.set_paint(&gpu, Some((&red, origin))).expect("red");
    renderer.lay_paint(&gpu, FrameDeadline::UNBOUNDED);
    renderer.set_paint(&gpu, Some((&red, origin))).expect("red");
    let before = render_with(&gpu, &mut renderer, &floor, None, &uniform);

    let share = FrameDeadline {
        bytes: Bytes(1 << 20),
        time: Micros::NEVER,
        encode_blocks: u64::MAX,
    };
    // Thirty-two rows and the levels under them.
    let band = u64::from(32 * SIDE_TEXELS * 4 * 2);
    let (mut frames, mut moved) = (0, 0);
    loop {
        renderer
            .set_paint(&gpu, Some((&green, origin)))
            .expect("green");
        if !renderer.paint_laying() {
            break;
        }
        assert_eq!(
            render_with(&gpu, &mut renderer, &floor, None, &uniform),
            before,
            "frame {frames} is not the picture before"
        );
        assert!(renderer.paint_bytes() >= red.bytes() + green.bytes());
        let wrote = renderer.lay_paint(&gpu, share);
        assert!(
            wrote <= share.bytes.0 + band,
            "frame {frames} wrote {wrote}"
        );
        frames += 1;
        moved += wrote;
    }
    assert_eq!(moved, green.bytes(), "every level of every sheet, once");
    assert!(frames >= (green.bytes() / (share.bytes.0 + band)) as u32);
    let after = render_with(&gpu, &mut renderer, &floor, None, &uniform);
    let middle = ((SIZE / 2 * SIZE + SIZE / 2) * 4) as usize;
    let (was, is) = (&before[middle..middle + 2], &after[middle..middle + 2]);
    assert!(was[0] > 60 && was[1] < 8, "red first: {was:?}");
    assert!(is[1] > 60 && is[0] < 8, "then green: {is:?}");
}
