// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sea, headless: a tile whose mask says water is drawn as the sea a
//! frame states, a tile whose mask says land is the imagery it was, and a
//! frame that states no sea leaves everything as it was.

use glam::{DVec3, Mat4, Vec3};
use tuile_core::content::{DecodedMesh, DecodedTexture, DecodedTileContent, MaterialDesc};
use tuile_core::ground::WaterMask;
use tuile_sea::SeaField;
use tuile_wgpu::{prepare, GpuContext, SeaFrame, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES};

const SIZE: u32 = 128;
/// The quad's rebasing origin: on the globe's z axis, so that the sea's
/// frame there has its up along the quad's normal.
const ORIGIN: DVec3 = DVec3::new(0.0, 0.0, 6_400_000.0);
const DISTANCE: f32 = 2.5;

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

/// A grey quad in the local XY plane ([-1,1]²), normals +Z, with the water
/// mask it is given.
fn quad(water: Option<WaterMask>) -> DecodedTileContent {
    DecodedTileContent {
        points: Vec::new(),
        shed: Vec::new(),
        apart: None,
        water,
        withheld_drape: None,
        copyright: None,
        meshes: vec![DecodedMesh {
            bound: None,
            positions: vec![
                [-1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
            ],
            normals: Some(vec![[0.0, 0.0, 1.0]; 4]),
            uvs: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]),
            indices: vec![0, 2, 1, 1, 2, 3],
            material: MaterialDesc {
                base_color_factor: [1.0; 4],
                base_color_texture: Some(0),
                unlit: false,
            },
        }],
        textures: vec![DecodedTexture::from_rgba8(1, 1, vec![140, 140, 140, 255])],
        imagery: Vec::new(),
        local_origin_ecef: ORIGIN,
        transform_local: Mat4::IDENTITY,
    }
}

/// Looking down the quad's normal from `DISTANCE`, the sun overhead, no
/// air: the eye is told to the view, which the sea reflects towards.
fn view(mode: f32) -> ViewUniform {
    let proj = glam::camera::rh::proj::directx::perspective(60f32.to_radians(), 1.0, 0.1, 100.0);
    let look =
        glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 0.0, DISTANCE), Vec3::ZERO, Vec3::Y);
    ViewUniform {
        view_proj: (proj * look).to_cols_array(),
        sun_dir: [0.0, 0.0, -1.0, 0.0],
        params: [0.25, mode, 0.0, 0.0],
        atmosphere: tuile_atmosphere::AerialPerspective {
            eye: [0.0, 0.0, DISTANCE, 0.0],
            ..Default::default()
        },
    }
}

/// Renders `tile` once, with the sea `sea` states, and reads the pixels back.
fn render(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    sea: Option<&SeaField>,
    mode: f32,
) -> Vec<u8> {
    renderer.set_view(&gpu.queue, &view(mode));
    let frame = sea.map(|field| SeaFrame {
        field,
        origin: ORIGIN,
        eye: ORIGIN + DVec3::new(0.0, 0.0, f64::from(DISTANCE)),
    });
    renderer.set_sea(&gpu.queue, frame.as_ref());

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
        "sea colour",
        1,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let msaa = texture(
        "sea msaa",
        SAMPLES,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let depth = texture(
        "sea depth",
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
            label: Some("sea pass"),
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
        label: Some("sea readback"),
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

fn centre(pixels: &[u8]) -> [u8; 4] {
    let i = ((SIZE / 2 * SIZE + SIZE / 2) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn save(pixels: &[u8], name: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
    std::fs::create_dir_all(&dir).expect("create test-renders dir");
    image::RgbaImage::from_raw(SIZE, SIZE, pixels.to_vec())
        .expect("image from raw")
        .save(dir.join(name))
        .expect("save png");
}

fn sea_at(time: f64) -> SeaField {
    SeaField {
        swell: 2.0,
        time,
        ..SeaField::at(ORIGIN)
    }
}

#[test]
fn a_water_tile_is_drawn_as_the_sea_and_a_land_tile_as_its_imagery() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let land = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::LAND))),
        ORIGIN,
    );
    let unsaid = prepare(&gpu, &quad(None), ORIGIN);
    let sea = sea_at(3.0);

    let on_water = render(&gpu, &renderer, &water, Some(&sea), 0.0);
    let on_land = render(&gpu, &renderer, &land, Some(&sea), 0.0);
    let on_unsaid = render(&gpu, &renderer, &unsaid, Some(&sea), 0.0);
    save(&on_water, "sea_water.png");
    save(&on_land, "sea_land.png");

    let [r, g, b, _] = centre(&on_water);
    assert!(b > r && b > g, "the sea is blue: {:?}", centre(&on_water));
    let grey = centre(&on_land);
    assert!(
        grey[0].abs_diff(grey[2]) <= 2,
        "land is the grey imagery: {grey:?}"
    );
    assert_eq!(
        on_land, on_unsaid,
        "a mask of land and no mask draw the same"
    );
    assert_ne!(on_water, on_land);
}

#[test]
fn the_unlit_view_draws_the_sea_too() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let land = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::LAND))),
        ORIGIN,
    );
    let sea = sea_at(3.0);
    // Mode 1: the imagery as sampled, which is how the real picture is
    // drawn with the lighting off — the viewer's default. The sea is
    // drawn there too, and land stays the imagery.
    let [r, g, b, _] = centre(&render(&gpu, &renderer, &water, Some(&sea), 1.0));
    assert!(b > r && b > g, "the sea is blue unlit too: {:?}", [r, g, b]);
    let grey = centre(&render(&gpu, &renderer, &land, Some(&sea), 1.0));
    assert!(
        grey[0].abs_diff(grey[2]) <= 2,
        "land is the grey imagery: {grey:?}"
    );
}

#[test]
fn the_gusts_mark_the_sea_and_none_leave_it_plain() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let gusty = sea_at(3.0);
    let plain = SeaField {
        gusts: 0.0,
        ..sea_at(3.0)
    };
    let with = render(&gpu, &renderer, &water, Some(&gusty), 0.0);
    let without = render(&gpu, &renderer, &water, Some(&plain), 0.0);
    assert_ne!(with, without, "the gusts mark the picture");
    assert_eq!(
        without,
        render(&gpu, &renderer, &water, Some(&plain), 0.0),
        "and a plain sea is the same plain sea"
    );
}

/// The sum over the picture of how far each channel moved.
fn moved(a: &[u8], b: &[u8]) -> u64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum()
}

/// **At no strength the anchor and the time leave no trace**: the water is
/// still drawn, and moving either moves no pixel, which is when a viewer
/// that follows the eye may move them. At full strength both do.
#[test]
fn a_sea_of_no_strength_is_the_same_wherever_it_is_anchored() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let drawn = |strength: f64, metres: f64, time: f64| {
        let field = SeaField {
            strength,
            anchor: ORIGIN + DVec3::new(metres, 0.4 * metres, 0.0),
            ..sea_at(time)
        };
        render(&gpu, &renderer, &water, Some(&field), 1.0)
    };
    // One 8-bit step a channel at most: the frame at the anchor turns by a
    // ten-thousandth of a degree over these metres.
    let flat = drawn(0.0, 0.0, 3.0);
    let elsewhere = drawn(0.0, 777.0, 1000.0);
    let worst = flat
        .iter()
        .zip(&elsewhere)
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(worst <= Some(1), "a flat sea moved by {worst:?}");
    let [r, g, b, _] = centre(&flat);
    assert!(b > r && b > g, "and it is still the sea: {:?}", [r, g, b]);
    let (here, there) = (drawn(1.0, 0.0, 3.0), drawn(1.0, 777.0, 1000.0));
    assert!(moved(&here, &there) > 10_000, "waves do move with both");
}

#[test]
fn a_frame_that_states_no_sea_leaves_a_water_tile_as_its_imagery() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let unsaid = prepare(&gpu, &quad(None), ORIGIN);
    let silent_water = render(&gpu, &renderer, &water, None, 0.0);
    let silent_unsaid = render(&gpu, &renderer, &unsaid, None, 0.0);
    assert_eq!(silent_water, silent_unsaid);
}

/// **Nothing gets a sea unasked, and a host that asks gets it**: the sea's
/// code is not in the ground a renderer draws with until a sea is set, is
/// there while one is, and is gone with it — the imagery back to the bit.
#[test]
fn the_sea_is_in_the_ground_only_while_one_is_set() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    assert!(
        !renderer.ground_draws_sea(),
        "a renderer nothing was asked of draws the sea's code"
    );
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let before = render(&gpu, &renderer, &water, None, 0.0);
    assert!(
        !renderer.ground_draws_sea(),
        "no sea stated, its code drawn"
    );

    let asked = render(&gpu, &renderer, &water, Some(&sea_at(3.0)), 0.0);
    assert!(
        renderer.ground_draws_sea(),
        "a sea asked for is not in the ground"
    );
    let [r, g, b, _] = centre(&asked);
    assert!(
        b > r && b > g,
        "the sea asked for is drawn: {:?}",
        [r, g, b]
    );

    let after = render(&gpu, &renderer, &water, None, 0.0);
    assert!(
        !renderer.ground_draws_sea(),
        "the sea withdrawn, its code drawn"
    );
    assert_eq!(before, after, "the imagery is back");
}

#[test]
fn the_sea_moves_with_the_time_and_is_still_without_it() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let now = render(&gpu, &renderer, &water, Some(&sea_at(3.0)), 0.0);
    let again = render(&gpu, &renderer, &water, Some(&sea_at(3.0)), 0.0);
    let later = render(&gpu, &renderer, &water, Some(&sea_at(4.0)), 0.0);
    assert_eq!(now, again, "the same time is the same picture");
    assert_ne!(now, later, "a second on, the waves have moved");
}

#[test]
fn the_sea_diagnostic_shows_the_mask_and_nothing_else() {
    let Some(gpu) = gpu() else { return };
    let renderer = TileRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb);
    let water = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::WATER))),
        ORIGIN,
    );
    let land = prepare(
        &gpu,
        &quad(Some(WaterMask::Uniform(WaterMask::LAND))),
        ORIGIN,
    );
    // Mode 7 (`DIAGNOSTIC_SEA`): the sea texture itself, whatever the frame
    // states. A bare tile's sea is its mask's alone: water, blue at full —
    // red with it, the view's mark for water the imagery gave no colour,
    // and green by how shallow a quad this small reads.
    let [_, _, b, _] = centre(&render(&gpu, &renderer, &water, None, 7.0));
    assert!(b > 200, "water reads blue: {b}");
    let grey = centre(&render(&gpu, &renderer, &land, None, 7.0));
    assert!(
        grey[0].abs_diff(grey[2]) <= 2 && grey[0] > 100,
        "land reads grey: {grey:?}"
    );
}
