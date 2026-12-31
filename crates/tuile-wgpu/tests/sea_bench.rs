// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A timing of the sea, headless: a quad of water filling a Retina screen,
//! drawn with the sea and without, so that a frame's cost is a number
//! rather than a feeling. Run with `--ignored --nocapture`.

use glam::{DVec3, Mat4, Vec3};
use tuile_core::content::{DecodedMesh, DecodedTexture, DecodedTileContent, MaterialDesc};
use tuile_core::ground::WaterMask;
use tuile_sea::SeaField;
use tuile_wgpu::{prepare, GpuContext, SeaFrame, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES};

const W: u32 = 3456;
const H: u32 = 2234;
const ORIGIN: DVec3 = DVec3::new(0.0, 0.0, 6_400_000.0);
const FRAMES: u32 = 30;

fn quad(water: Option<WaterMask>) -> DecodedTileContent {
    let s = 10_000.0;
    DecodedTileContent {
        points: Vec::new(),
        shed: Vec::new(),
        apart: None,
        water,
        withheld_drape: None,
        copyright: None,
        meshes: vec![DecodedMesh {
            bound: None,
            positions: vec![[-s, s, 0.0], [s, s, 0.0], [-s, -s, 0.0], [s, -s, 0.0]],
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

/// The eye `height` metres over the quad, looking down at `pitch` degrees
/// below the horizon: the quad fills the frame.
fn view(height: f32, pitch_deg: f32) -> (ViewUniform, DVec3) {
    let aspect = W as f32 / H as f32;
    let proj =
        glam::camera::rh::proj::directx::perspective(50f32.to_radians(), aspect, 1.0, 100_000.0);
    let eye = Vec3::new(0.0, -3000.0, height);
    let pitch = pitch_deg.to_radians();
    let dir = Vec3::new(0.0, pitch.cos(), -pitch.sin());
    let look = glam::camera::rh::view::look_at_mat4(eye, eye + dir, Vec3::Z);
    (
        ViewUniform {
            view_proj: (proj * look).to_cols_array(),
            sun_dir: [0.3, 0.2, -0.93, 0.0],
            params: [0.25, 0.0, 0.0, 0.0],
            atmosphere: tuile_atmosphere::AerialPerspective {
                eye: [eye.x, eye.y, eye.z, 0.0],
                ..Default::default()
            },
        },
        ORIGIN + eye.as_dvec3(),
    )
}

fn time_frames(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    tile: &tuile_wgpu::PreparedTile,
    sea: Option<&SeaField>,
    height: f32,
    pitch: f32,
) -> f64 {
    let (v, eye) = view(height, pitch);
    renderer.set_view(&gpu.queue, &v);
    let frame = sea.map(|field| SeaFrame {
        field,
        origin: ORIGIN,
        eye,
    });
    renderer.set_sea(&gpu.queue, frame.as_ref());
    let texture = |label, samples, format| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    };
    let color = texture("c", 1, wgpu::TextureFormat::Rgba8UnormSrgb);
    let msaa = texture("m", SAMPLES, wgpu::TextureFormat::Rgba8UnormSrgb);
    let depth = texture("d", SAMPLES, DEPTH_FORMAT);
    let color_view = color.create_view(&Default::default());
    let msaa_view = msaa.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());
    let one = || {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sea bench"),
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
        gpu.queue.submit([encoder.finish()]);
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
    };
    one(); // warm
    let start = std::time::Instant::now();
    for _ in 0..FRAMES {
        one();
    }
    start.elapsed().as_secs_f64() * 1000.0 / f64::from(FRAMES)
}

#[test]
#[ignore = "a timing, not a check"]
fn a_screen_of_sea_timed() {
    let gpu = pollster::block_on(GpuContext::headless()).expect("gpu");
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
    let sea = SeaField {
        swell: 2.0,
        time: 3.0,
        ..SeaField::at(ORIGIN)
    };
    for (name, height, pitch) in [
        ("low, 300 m, pitch 20", 300.0, 20.0),
        ("high, 3000 m, pitch 60", 3000.0, 60.0),
    ] {
        let off = time_frames(&gpu, &renderer, &land, None, height, pitch);
        let land_on = time_frames(&gpu, &renderer, &land, Some(&sea), height, pitch);
        let on = time_frames(&gpu, &renderer, &water, Some(&sea), height, pitch);
        println!("{name}: {W}x{H} msaa {SAMPLES}: no sea {off:.2} ms | land under a sea {land_on:.2} ms | water {on:.2} ms per frame");
    }
}
