// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The CPU twins of what the sky's shader draws last: the sun's disc
//! (`tuile_atmosphere::disc::disc_seen`, `disc_seen` in `seen.wgsl`) and
//! the Moon's (`tuile_atmosphere::disc::reflector_seen`, the shader's
//! reflector branch, its surface sampled from the table the GPU holds) and
//! the roll-off of highlights (`tuile_atmosphere::look::roll_off`,
//! `roll_off`), each held to the shader along the same lines of sight and
//! colours, read back from a compute probe. The disc's light comes from
//! along the line itself and crosses the air along it: the medium's
//! refraction, which `sky_seen` turns a line of sight by before it calls
//! `disc_seen`, is not the disc's and not twinned here.

#![cfg(feature = "wgpu")]

use glam::{DMat3, DVec3};
use tuile_atmosphere::disc::{disc_seen, reflector_seen, Emitter, MoonTable, Reflector};
use tuile_atmosphere::gpu::{layout, AtmosphereGpu, AtmosphereUniform, SkyViewPass};
use tuile_atmosphere::hillaire::{Moment, SUN_ANGULAR_RADIUS};
use tuile_atmosphere::illumination::Moonlight;
use tuile_atmosphere::look::roll_off;
use tuile_atmosphere::{AtmosphereParams, LutAtmosphere, SkyLook};
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};

const PROBE: &str = r"
@group(1) @binding(0) var<storage, read> probes: array<vec4f>;
@group(1) @binding(1) var<storage, read_write> results: array<vec4f>;

@compute @workgroup_size(1)
fn probe(@builtin(global_invocation_id) id: vec3u) {
    let line = probes[2u * id.x];
    let colour = probes[2u * id.x + 1u];
    let n = normalize(line.xyz);
    // A colour's weight under nought asks for the Moon.
    let disc = disc_seen(n, n, line.w, body_of(select(0u, 1u, colour.w < 0.0)));
    results[3u * id.x] = vec4f(disc.radiance, disc.cover);
    results[3u * id.x + 1u] = vec4f(transmittance(atmosphere.sun.w, dot(atmosphere.up.xyz, n)), 0.0);
    results[3u * id.x + 2u] = vec4f(roll_off(colour.xyz, colour.w), 0.0);
}
";

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    atmosphere: AtmosphereGpu,
    pipeline: wgpu::ComputePipeline,
    probe_layout: wgpu::BindGroupLayout,
}

fn gpu() -> Option<Gpu> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).ok()?;
    if device.limits().max_compute_workgroups_per_dimension == 0 {
        return None;
    }
    let bgl = layout(&device, wgpu::ShaderStages::COMPUTE, true);
    let mut atmosphere = AtmosphereGpu::new(&device, &bgl, SkyViewPass::Compute);
    atmosphere.hold_with(&queue, AtmosphereParams::default(), LutAtmosphere::of);
    let storage = |binding, read_only| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    let probe_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("disc probe"),
        entries: &[storage(0, true), storage(1, false)],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("disc probe"),
        source: wgpu::ShaderSource::Wgsl(
            format!(
                "{}{}\n{}\n{PROBE}",
                tuile_atmosphere::hillaire::wgsl_bindings(0),
                tuile_atmosphere::hillaire::WGSL,
                tuile_atmosphere::gpu::SEEN_WGSL
            )
            .into(),
        ),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("disc probe"),
        bind_group_layouts: &[Some(&bgl), Some(&probe_layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("disc probe"),
        layout: Some(&pipeline_layout),
        module: &module,
        entry_point: Some("probe"),
        compilation_options: Default::default(),
        cache: None,
    });
    Some(Gpu {
        device,
        queue,
        atmosphere,
        pipeline,
        probe_layout,
    })
}

/// An eye 3 km over mid-latitude ground, the sun `elevation` degrees up
/// due east.
fn place() -> Geodetic {
    Geodetic {
        lon: 10f64.to_radians(),
        lat: 45f64.to_radians(),
        height: 3_000.0,
    }
}

fn to_sun(elevation: f64) -> DVec3 {
    let enu = enu_frame(place());
    let e = elevation.to_radians();
    enu.x_axis * e.cos() + enu.z_axis * e.sin()
}

fn uniform(air: &LutAtmosphere, sun: DVec3, look: &SkyLook) -> AtmosphereUniform {
    uniform_with(air, sun, None, look)
}

fn uniform_with(
    air: &LutAtmosphere,
    sun: DVec3,
    moon: Option<Moonlight>,
    look: &SkyLook,
) -> AtmosphereUniform {
    let at = place();
    let light = air.light(
        air,
        at,
        Moment {
            to_sun_ecef: sun,
            moon,
            compensation_ev: 0.0,
        },
        &[],
        look.calibration,
    );
    let eye = geodetic_to_ecef(at);
    AtmosphereUniform::new(
        air.params(),
        &light,
        eye,
        look.exposure_scale(&light),
        DMat3::IDENTITY,
        look,
    )
    .seen_from(&light, eye)
}

/// One probe read back: the disc's radiance and cover, the transmittance
/// along the line, the colour rolled off.
#[derive(Debug, Clone, Copy)]
struct Read {
    radiance: [f32; 3],
    cover: f32,
    transmittance: [f32; 3],
    rolled: [f32; 3],
}

fn probe(gpu: &mut Gpu, u: &AtmosphereUniform, probes: &[[f32; 8]]) -> Vec<Read> {
    use wgpu::util::DeviceExt;
    let device = &gpu.device;
    gpu.queue
        .write_buffer(&gpu.atmosphere.uniform, 0, bytemuck::bytes_of(u));
    gpu.atmosphere.sky_view_stale = true;
    let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::cast_slice(probes),
        usage: wgpu::BufferUsages::STORAGE,
    });
    let size = (probes.len() * 3 * 16) as u64;
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let read = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &gpu.probe_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: input.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: output.as_entire_binding(),
            },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    gpu.atmosphere.record_sky_view(&mut encoder);
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&gpu.pipeline);
        pass.set_bind_group(0, &gpu.atmosphere.bind, &[]);
        pass.set_bind_group(1, &bind, &[]);
        pass.dispatch_workgroups(probes.len() as u32, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&output, 0, &read, 0, size);
    gpu.queue.submit([encoder.finish()]);
    read.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let data = read.slice(..).get_mapped_range().expect("mapped").to_vec();
    let f: &[f32] = bytemuck::cast_slice(&data);
    (0..probes.len())
        .map(|i| {
            let v = |k: usize| {
                [
                    f[12 * i + 4 * k],
                    f[12 * i + 4 * k + 1],
                    f[12 * i + 4 * k + 2],
                ]
            };
            Read {
                radiance: v(0),
                cover: f[12 * i + 3],
                transmittance: v(1),
                rolled: v(2),
            }
        })
        .collect()
}

/// How far the shader's reading of a direction in f32 may move it: a few
/// parts in a hundred million of a radian, with a margin.
const F32_DIRECTION: f64 = 1e-7;

/// A line of sight about the sun, the pixel it is drawn for, and the same
/// line moved by [`F32_DIRECTION`] either way across the disc.
struct Line {
    n: DVec3,
    pixel: f64,
    moved: [DVec3; 2],
}

/// Lines of sight about the sun at `apart` disc radii from its centre and
/// pixels of `per_disc` pixels to the disc's radius.
fn lines(sun: DVec3, scale: f64) -> Vec<Line> {
    let across = sun.any_orthonormal_vector();
    let rho = SUN_ANGULAR_RADIUS * scale;
    let at = |angle: f64| (sun + across * angle.tan()).normalize();
    let mut out = Vec::new();
    for per_disc in [0.5, 2.0, 4.0, 8.0, 40.0] {
        let pixel = rho / per_disc;
        for apart in [0.0, 0.3, 0.7, 0.95, 1.0, 1.05, 1.5, 3.0] {
            let angle = apart * rho;
            out.push(Line {
                n: at(angle),
                pixel,
                moved: [at(angle - F32_DIRECTION), at(angle + F32_DIRECTION)],
            });
        }
    }
    out
}

fn close(a: f64, b: f64, rel: f64, abs: f64) -> bool {
    (a - b).abs() <= rel * a.abs().max(b.abs()) + abs
}

#[test]
fn the_discs_twin_is_the_shaders() {
    let Some(mut gpu) = gpu() else {
        eprintln!("skipping GPU test: no usable adapter with compute");
        return;
    };
    let air = LutAtmosphere::today();
    for (elevation, scale) in [(30.0, 1.0), (2.0, 1.0), (0.5, 4.0)] {
        let sun = to_sun(elevation);
        let look = SkyLook {
            sun_scale: scale as f32,
            ..SkyLook::default()
        };
        let u = uniform(&air, sun, &look);
        let lines = lines(sun, scale);
        let probes: Vec<[f32; 8]> = lines
            .iter()
            .map(|line| {
                let n = line.n.as_vec3();
                [n.x, n.y, n.z, line.pixel as f32, 0.0, 0.0, 0.0, 0.5]
            })
            .collect();
        let read = probe(&mut gpu, &u, &probes);
        let body = Emitter::sun(sun, scale);
        // The shader reads its directions in f32: a few parts in a hundred
        // million of a radian, a few thousandths of the finest pixel here —
        // what the edge's ramp is allowed to differ by. And by as much as
        // the twin itself changes over that angle: at the limb the law
        // `μ^α` falls with an infinite slope, and the f32 directions move
        // the point of the disc a line stands for by a part in a hundred
        // thousand of its radius — the law there by a tenth of itself, half
        // a percent of the disc's peak.
        let peak = disc_seen(sun, SUN_ANGULAR_RADIUS / 100.0, &body).radiance;
        for (line, r) in lines.iter().zip(&read) {
            let pixel = line.pixel;
            let cpu = disc_seen(line.n, pixel, &body);
            assert!(
                close(cpu.cover, f64::from(r.cover), 1e-3, 3e-3),
                "{elevation}° ×{scale} pixel {pixel}: cover {} against the shader's {}",
                cpu.cover,
                r.cover
            );
            let moved = line.moved.map(|m| disc_seen(m, pixel, &body).radiance);
            for (c, &peak) in peak.iter().enumerate() {
                let t = f64::from(r.transmittance[c]);
                let expected = cpu.radiance[c] * t;
                let wobble = moved
                    .iter()
                    .map(|m| (m[c] - cpu.radiance[c]).abs())
                    .fold(0.0, f64::max);
                assert!(
                    close(
                        expected,
                        f64::from(r.radiance[c]),
                        2e-3,
                        (3e-3 * peak + wobble) * t
                    ),
                    "{elevation}° ×{scale} pixel {pixel} channel {c}: {expected} against the \
                     shader's {}",
                    r.radiance[c]
                );
            }
        }
    }
}

#[test]
fn the_roll_offs_twin_is_the_shaders() {
    let Some(mut gpu) = gpu() else {
        eprintln!("skipping GPU test: no usable adapter with compute");
        return;
    };
    let air = LutAtmosphere::today();
    let u = uniform(&air, to_sun(30.0), &SkyLook::default());
    let colours: Vec<[f32; 4]> = [
        [0.1, 0.2, 0.05, 0.5],
        [0.6, 0.5, 0.4, 0.5],
        [3.0, 0.8, 0.1, 0.5],
        [1.2, 1.0, 0.6, 0.5],
        [40.0, 30.0, 25.0, 0.3],
        [9e3, 2e3, 1e2, 0.5],
        [0.9, 0.9, 0.9, 0.8],
    ]
    .to_vec();
    let probes: Vec<[f32; 8]> = colours
        .iter()
        .map(|c| [0.0, 0.0, 1.0, 1e-3, c[0], c[1], c[2], c[3]])
        .collect();
    let read = probe(&mut gpu, &u, &probes);
    for (c, r) in colours.iter().zip(&read) {
        let cpu = roll_off([c[0], c[1], c[2]].map(f64::from), f64::from(c[3]));
        for (k, (ours, theirs)) in cpu.iter().zip(r.rolled).enumerate() {
            assert!(
                close(*ours, f64::from(theirs), 1e-5, 1e-7),
                "{c:?} channel {k}: {ours} against the shader's {theirs}"
            );
        }
    }
}

/// The Moon 40° up in the south-east of the place, `alpha` from full, its
/// surface turned some way by `turn` when it is laid on.
fn moonlight(alpha: f64, surface: bool) -> Moonlight {
    let enu = enu_frame(place());
    let (az, el) = (135f64.to_radians(), 40f64.to_radians());
    let to_moon =
        enu.x_axis * az.sin() * el.cos() + enu.y_axis * az.cos() * el.cos() + enu.z_axis * el.sin();
    let turn = DMat3::from_axis_angle(DVec3::new(0.3, -0.5, 0.8).normalize(), 2.1);
    Moonlight {
        to_moon_ecef: to_moon,
        phase_angle: alpha as f32,
        angular_radius: 0.004_5,
        moon_rgb: [0.0; 3],
        ecef_to_moon: surface.then_some(turn),
    }
}

/// The table as the GPU holds it: in half floats.
fn table_as_held() -> MoonTable {
    let mut table = MoonTable::of_surface(tuile_atmosphere::gpu::MOON_SURFACE_LEVELS);
    for (_, _, texels) in &mut table.levels {
        for t in texels.iter_mut() {
            *t = t.map(|v| half::f16::from_f32(v).to_f32());
        }
    }
    table
}

#[test]
fn the_moons_twin_is_the_shaders() {
    let Some(mut gpu) = gpu() else {
        eprintln!("skipping GPU test: no usable adapter with compute");
        return;
    };
    let air = LutAtmosphere::today();
    let sun = to_sun(-8.0);
    let max_level = f64::from(tuile_atmosphere::gpu::MOON_SURFACE_LEVELS - 1);
    for (alpha, surface, scale) in [
        (0.3, false, 1.0),
        (1.2, false, 1.0),
        (2.4, false, 3.0),
        (0.3, true, 1.0),
        (1.2, true, 1.0),
        (2.4, true, 3.0),
    ] {
        let look = SkyLook {
            moon_scale: scale as f32,
            ..SkyLook::default()
        };
        let m = moonlight(alpha, surface);
        let u = uniform_with(&air, sun, Some(m), &look);
        let towards = DVec3::new(u.moon[0].into(), u.moon[1].into(), u.moon[2].into());
        let body = Reflector::moon(
            m.to_moon_ecef,
            sun,
            f64::from(m.phase_angle),
            f64::from(m.angular_radius),
            f64::from(u.moon[3]),
            scale,
            m.ecef_to_moon.map(|b| (b, table_as_held())),
        );
        // The uniform's arithmetic, twinned: what it hands the shader is
        // the twin's, narrowed to f32.
        let f32_close = |ours: f64, theirs: f32, what: &str| {
            assert!(
                close(ours, f64::from(theirs), 1e-6, 1e-30),
                "α {alpha} surface {surface}: {what} {ours} against the uniform's {theirs}"
            );
        };
        f32_close(body.mean, u.moon_shade[0], "mean");
        f32_close(body.earth, u.moon_shade[1], "earthshine");
        f32_close(body.solid, u.moon_shade[2], "solid angle");
        f32_close(body.alpha, u.moon_shade[3], "phase");
        f32_close(body.centre, u.moon_light[0], "centre");
        for k in 0..3 {
            assert!((body.towards[k] - towards[k]).abs() < 1e-7);
            f32_close(body.axis[k], u.moon_disc[k], "axis");
        }
        let rho = body.rho;
        let across = [
            body.axis,
            body.towards.cross(body.axis),
            (body.axis - body.towards.cross(body.axis)).normalize(),
        ];
        let at = |side: DVec3, angle: f64| (body.towards + side * angle.tan()).normalize();
        let mut lines = Vec::new();
        for per_disc in [0.5, 2.0, 4.0, 8.0, 40.0, 200.0] {
            let pixel = rho / per_disc;
            for side in across {
                for apart in [-0.7, -0.3, 0.0, 0.3, 0.7, 0.95, 1.0, 1.05, 1.5, 3.0] {
                    let angle = apart * rho;
                    lines.push(Line {
                        n: at(side, angle),
                        pixel,
                        moved: [
                            at(side, angle - F32_DIRECTION),
                            at(side, angle + F32_DIRECTION),
                        ],
                    });
                }
            }
        }
        let probes: Vec<[f32; 8]> = lines
            .iter()
            .map(|line| {
                let n = line.n.as_vec3();
                [n.x, n.y, n.z, line.pixel as f32, 0.0, 0.0, 0.0, -1.0]
            })
            .collect();
        let read = probe(&mut gpu, &u, &probes);
        let colour = [0, 1, 2].map(|c| f64::from(u.moon_colour[c]));
        let night_less = Reflector {
            earth: 0.0,
            ..body.clone()
        };
        let mut night_side = 0;
        let peak = (0..lines.len())
            .map(|i| reflector_seen(lines[i].n, lines[i].pixel, &body, max_level).radiance[1])
            .fold(0.0, f64::max);
        for (line, r) in lines.iter().zip(&read) {
            let pixel = line.pixel;
            let cpu = reflector_seen(line.n, pixel, &body, max_level);
            assert!(
                close(cpu.cover, f64::from(r.cover), 1e-3, 3e-3),
                "α {alpha} surface {surface} pixel {pixel}: cover {} against the shader's {}",
                cpu.cover,
                r.cover
            );
            let moved = line
                .moved
                .map(|m| reflector_seen(m, pixel, &body, max_level).radiance);
            // The night side, lit by the Earth alone, is thousands of times
            // fainter than the peak: held to its own light, as close as the
            // table's half floats, which the twin reads too, leave it.
            // Away from the terminator by a twentieth of the radius: the
            // relief tilts the ground there by more than the shader's f32
            // directions and lights a texel the twin leaves dark, or the
            // other way.
            let (u_axis, v_axis) = (body.axis, body.towards.cross(body.axis));
            let unlit = [DVec3::ZERO, u_axis, -u_axis, v_axis, -v_axis]
                .iter()
                .all(|d| {
                    let m = (line.n + *d * 0.05 * rho).normalize();
                    reflector_seen(m, pixel, &night_less, max_level).radiance == [0.0; 3]
                });
            if unlit && cpu.radiance[1] > 0.0 {
                night_side += 1;
                for (c, &tint) in colour.iter().enumerate() {
                    let t = f64::from(r.transmittance[c]) * tint;
                    let expected = cpu.radiance[c] * t;
                    assert!(
                        close(expected, f64::from(r.radiance[c]), 1e-2, 0.0),
                        "α {alpha} surface {surface} ×{scale} pixel {pixel} channel {c}, night \
                         side: {expected} against the shader's {}",
                        r.radiance[c]
                    );
                }
            }
            for (c, &tint) in colour.iter().enumerate() {
                let t = f64::from(r.transmittance[c]) * tint;
                let expected = cpu.radiance[c] * t;
                let wobble = moved
                    .iter()
                    .map(|m| (m[c] - cpu.radiance[c]).abs())
                    .fold(0.0, f64::max);
                assert!(
                    close(
                        expected,
                        f64::from(r.radiance[c]),
                        2e-3,
                        (3e-3 * peak + wobble) * t
                    ),
                    "α {alpha} surface {surface} ×{scale} pixel {pixel} channel {c}: {expected} \
                     against the shader's {}",
                    r.radiance[c]
                );
            }
        }
        if alpha > 1.0 {
            assert!(night_side > 0, "α {alpha}: no line on the night side");
        }
    }
}
