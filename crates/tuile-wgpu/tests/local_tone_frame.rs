// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The frame's local tone, through [`draw_to_texture`]: the scene drawn in a
//! float target, the grid built, the picture written through it and the
//! controls drawn over it ([`tuile_wgpu::TonePath::Local`]). Read back and
//! held to the frame's one pass (no strength: the global picture), to the
//! CPU twin ([`tuile_atmosphere::tone`]), and to the controls' own colours.

use tuile_atmosphere::tone::{self, LocalTone};
use tuile_wgpu::{
    draw_to_texture, FrameOnTexture, FrameTargets, GpuContext, Readback, TonePath, DEPTH_FORMAT,
    NOTHING_AFTER, NOTHING_OVER, SAMPLES, TEXTURE_FORMAT,
};

const SIZE: (u32, u32) = (320, 240);
const KNEE: f32 = 0.5;
const SCENE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

fn gpu() -> Option<GpuContext> {
    match pollster::block_on(GpuContext::headless()) {
        Ok(gpu) => Some(gpu.with_scene_format(Some(SCENE))),
        Err(e) => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {e}"
            );
            eprintln!("skipping GPU test: no usable adapter ({e})");
            None
        }
    }
}

/// The scene: a twilight's light in linear, pre-exposed units, a function
/// of the pixel — a lit sky over dark ridges — the same in WGSL and here.
const SCENE_WGSL: &str = r"
fn scene_light(p: vec2f) -> vec3f {
    let h = 0.4 * 240.0 + 10.0 * sin(p.x / 23.0);
    var y: f32;
    if (p.y < h) {
        y = -2.4739312 + 4.0 - 1.5 * (1.0 - p.y / h);
    } else {
        let d = (p.y - h) / (240.0 - h);
        y = -2.4739312 + 2.0 - 8.0 * sqrt(d) + 0.5 * sin(p.x / 9.0 + d * 30.0);
    }
    let l = exp2(y);
    return vec3f(l * 1.1, l, l * 0.85);
}
";

fn scene_light(x: f32, y: f32) -> [f32; 3] {
    let h = 0.4 * 240.0 + 10.0 * (x / 23.0).sin();
    let log = if y < h {
        tone::MID + 4.0 - 1.5 * (1.0 - y / h)
    } else {
        let d = (y - h) / (240.0 - h);
        tone::MID + 2.0 - 8.0 * d.sqrt() + 0.5 * (x / 9.0 + d * 30.0).sin()
    };
    let l = log.exp2();
    [l * 1.1, l, l * 0.85]
}

/// A pipeline drawing the scene over the whole target, in `format`, rolling
/// its highlights off itself when `rolls_off` (the frame's one pass).
fn scene_pipeline(
    gpu: &GpuContext,
    format: wgpu::TextureFormat,
    rolls_off: bool,
) -> wgpu::RenderPipeline {
    let roll = if rolls_off {
        "return vec4f(tone_roll_off(scene_light(at.xy), 0.5), 1.0);"
    } else {
        "return vec4f(scene_light(at.xy), 1.0);"
    };
    let source = format!(
        "{}{SCENE_WGSL}
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{
    let corner = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}}
@fragment
fn fs(@builtin(position) at: vec4f) -> @location(0) vec4f {{ {roll} }}
",
        tuile_atmosphere::tone_gpu::WGSL
    );
    pipeline(gpu, &source, format)
}

/// A pipeline drawing one opaque colour over the whole target: the
/// controls.
fn flat_pipeline(gpu: &GpuContext, rgb: [f32; 3]) -> wgpu::RenderPipeline {
    let source = format!(
        "@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{
    let corner = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}}
@fragment
fn fs() -> @location(0) vec4f {{ return vec4f({:?}, {:?}, {:?}, 1.0); }}
",
        rgb[0], rgb[1], rgb[2]
    );
    pipeline(gpu, &source, TEXTURE_FORMAT)
}

fn pipeline(gpu: &GpuContext, source: &str, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
    let module = gpu
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("local tone frame test"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
    gpu.device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("local tone frame test"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        })
}

fn drawn(
    gpu: &GpuContext,
    targets: &FrameTargets,
    scene: &wgpu::RenderPipeline,
    over: Option<&wgpu::RenderPipeline>,
) -> Vec<u8> {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("local tone frame test"),
        size: wgpu::Extent3d {
            width: SIZE.0,
            height: SIZE.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TEXTURE_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut readback = Readback::default();
    let paint = |pass: &mut wgpu::RenderPass<'_>| {
        pass.set_pipeline(scene);
        pass.draw(0..3, 0..1);
    };
    let controls = over.map(|p| {
        move |pass: &mut wgpu::RenderPass<'_>| {
            pass.set_pipeline(p);
            pass.draw(0..3, 0..1);
        }
    });
    draw_to_texture(
        FrameOnTexture {
            gpu,
            texture: &texture,
            targets,
            clear: wgpu::Color::BLACK,
            capture: Some(&mut readback),
        },
        paint,
        controls,
        NOTHING_AFTER,
    );
    readback.take(gpu, SIZE).expect("read back")
}

fn srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn worst(a: &[u8], b: &[u8]) -> (u8, usize) {
    a.chunks(4)
        .zip(b.chunks(4))
        .enumerate()
        .map(|(i, (p, q))| {
            let d = (0..3).map(|c| p[c].abs_diff(q[c])).max().unwrap_or(0);
            (d, i)
        })
        .max()
        .unwrap_or((0, 0))
}

/// **No strength is the frame's one pass**: the scene in a float target,
/// written through the grid at a strength of nought with its highlights
/// rolled off there, is the picture the one pass draws, rolling them off
/// in the scene's shader — within one code value (the float target's
/// rounding, the resolve before the roll-off rather than after).
#[test]
fn no_strength_is_the_one_pass() {
    let Some(gpu) = gpu() else { return };
    let one = FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE);
    assert_eq!(one.tone_path(), TonePath::Global);
    let mut local =
        FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE).with_scene(&gpu, gpu.scene_format());
    assert_eq!(local.tone_path(), TonePath::Local(SCENE));
    local.set_local_tone(
        &gpu,
        LocalTone {
            strength: 0.0,
            clamp: 4.0,
            latitude: 1.5,
        },
        KNEE,
    );
    let a = drawn(
        &gpu,
        &one,
        &scene_pipeline(&gpu, TEXTURE_FORMAT, true),
        None,
    );
    let b = drawn(&gpu, &local, &scene_pipeline(&gpu, SCENE, false), None);
    let (d, at) = worst(&a, &b);
    assert!(d <= 1, "pixel {at}: {d} code values apart");
}

/// **The frame's picture is the CPU twin's**: at a working strength the
/// picture the frame draws is [`tone::toned`] of the scene, through the
/// display's curve, within one code value. The strength is stated here: the
/// default is nought (the tone is off until its values are fitted), and at
/// nought there is nothing of the tone to compare.
#[test]
fn the_frames_picture_is_the_twins() {
    let Some(gpu) = gpu() else { return };
    let tone_values = LocalTone {
        strength: 0.55,
        clamp: 2.0,
        ..tuile_atmosphere::tuning::DEFAULT_LOCAL_TONE
    };
    let mut local =
        FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE).with_scene(&gpu, gpu.scene_format());
    local.set_local_tone(&gpu, tone_values, KNEE);
    let got = drawn(&gpu, &local, &scene_pipeline(&gpu, SCENE, false), None);
    // The scene as the float target holds it: half floats.
    let picture: Vec<[f32; 3]> = (0..SIZE.1)
        .flat_map(|y| (0..SIZE.0).map(move |x| (x, y)))
        .map(|(x, y)| scene_light(x as f32 + 0.5, y as f32 + 0.5).map(half_round))
        .collect();
    let toned = tone::toned(&tone_values, &picture, SIZE, KNEE);
    let want: Vec<u8> = toned
        .iter()
        .flat_map(|c| {
            let [r, g, b] = c.map(|v| (srgb(v) * 255.0).round() as u8);
            [r, g, b, 255]
        })
        .collect();
    let (d, at) = worst(&got, &want);
    assert!(d <= 1, "pixel {at}: {d} code values from the twin");
    // And the tone did something: the picture is not the global one.
    let global: Vec<u8> = picture
        .iter()
        .flat_map(|c| {
            let m = tuile_atmosphere::look::roll_off(c.map(f64::from), f64::from(KNEE));
            let [r, g, b] = m.map(|v| (srgb(v as f32) * 255.0).round() as u8);
            [r, g, b, 255]
        })
        .collect();
    assert!(worst(&got, &global).0 > 8, "the local tone changed nothing");
}

/// **The controls are the display's**: drawn over the picture, they keep
/// their own colour to the code value, whatever the tone did under them.
#[test]
fn the_controls_are_drawn_over_the_tone() {
    let Some(gpu) = gpu() else { return };
    let mut local =
        FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE).with_scene(&gpu, gpu.scene_format());
    local.set_local_tone(
        &gpu,
        LocalTone {
            strength: 0.9,
            clamp: 4.0,
            latitude: 0.0,
        },
        KNEE,
    );
    let grey = [0.2f32, 0.5, 0.8];
    let got = drawn(
        &gpu,
        &local,
        &scene_pipeline(&gpu, SCENE, false),
        Some(&flat_pipeline(&gpu, grey)),
    );
    let want = grey.map(|v| (srgb(v) * 255.0).round() as u8);
    for p in got.chunks(4) {
        for c in 0..3 {
            assert!(p[c].abs_diff(want[c]) <= 1, "{p:?} against {want:?}");
        }
    }
    // Without the local tone the controls are drawn last in the one pass:
    // the same colour.
    let one = FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE);
    let got = drawn(
        &gpu,
        &one,
        &scene_pipeline(&gpu, TEXTURE_FORMAT, true),
        Some(&flat_pipeline(&gpu, grey)),
    );
    assert!(got
        .chunks(4)
        .all(|p| (0..3).all(|c| p[c].abs_diff(want[c]) <= 1)));
    let _ = NOTHING_OVER;
}

/// **What the local tone holds is counted**: the scene resolved, the grid,
/// and the multisampled scene where it is not transient.
#[test]
fn what_the_local_tone_holds_is_counted() {
    let Some(gpu) = gpu() else { return };
    let one = FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE);
    assert_eq!(one.local_tone_bytes(), 0);
    let local = FrameTargets::new(&gpu, TEXTURE_FORMAT, SIZE).with_scene(&gpu, gpu.scene_format());
    let pixels = u64::from(SIZE.0 * SIZE.1);
    let (fw, fh) = tone::fine_size(SIZE);
    let (cols, rows) = tone::grid_size(SIZE);
    let grid = u64::from(fw * fh) * 4 + 3 * u64::from(cols * rows * tone::TILES) * 8;
    // Native backends make the multisampled scene transient.
    assert_eq!(local.local_tone_bytes(), pixels * 8 + grid);
}

/// `v` as a half float holds it.
fn half_round(v: f32) -> f32 {
    half::f16::from_f32(v).to_f32()
}

/// **What the local tone costs**, on this machine's adapter: a frame with
/// the local tone against the frame's one pass, at 1600 × 1200 and at
/// 3840 × 2160, a hundred frames each, queued and waited on at the end. Run
/// by hand (`--ignored --nocapture`); it prints and asserts nothing about
/// speed.
#[test]
#[ignore = "a measurement, printed"]
fn what_the_local_tone_costs() {
    // The device as the viewer makes it: the scene's format and its feature
    // as the adapter offers them.
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        return;
    };
    let scene = tuile_wgpu::scene_format(&adapter);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: tuile_wgpu::scene_features(&adapter),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .expect("device");
    let gpu = GpuContext::new(device, queue).with_scene_format(scene);
    println!(
        "{}: the scene in {scene:?}",
        tuile_wgpu::adapter_summary(&adapter.get_info())
    );
    for size in [(1600u32, 1200u32), (3840, 2160)] {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("local tone cost"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TEXTURE_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let one = FrameTargets::new(&gpu, TEXTURE_FORMAT, size);
        let mut local =
            FrameTargets::new(&gpu, TEXTURE_FORMAT, size).with_scene(&gpu, gpu.scene_format());
        local.set_local_tone(&gpu, tuile_atmosphere::tuning::DEFAULT_LOCAL_TONE, KNEE);
        let one_scene = scene_pipeline(&gpu, TEXTURE_FORMAT, true);
        let local_scene = scene_pipeline(&gpu, gpu.scene_format().expect("a scene format"), false);
        let time = |targets: &FrameTargets, scene: &wgpu::RenderPipeline| {
            let frames = 100;
            let run = |n: u32| {
                for _ in 0..n {
                    draw_to_texture(
                        FrameOnTexture {
                            gpu: &gpu,
                            texture: &texture,
                            targets,
                            clear: wgpu::Color::BLACK,
                            capture: None,
                        },
                        |pass: &mut wgpu::RenderPass<'_>| {
                            pass.set_pipeline(scene);
                            pass.draw(0..3, 0..1);
                        },
                        NOTHING_OVER,
                        NOTHING_AFTER,
                    );
                }
                gpu.device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .expect("poll");
            };
            run(10);
            let start = std::time::Instant::now();
            run(frames);
            start.elapsed().as_secs_f64() * 1e3 / f64::from(frames)
        };
        let a = time(&one, &one_scene);
        let b = time(&local, &local_scene);
        println!(
            "{}x{}: one pass {a:.3} ms a frame, with the local tone {b:.3} ms: {:.3} ms more; \
             {:.1} MB held",
            size.0,
            size.1,
            b - a,
            local.local_tone_bytes() as f64 / 1e6
        );
    }
}
