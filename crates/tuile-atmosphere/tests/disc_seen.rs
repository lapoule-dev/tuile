// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The CPU twins of what the sky's shader draws last: the sun's disc
//! (`tuile_atmosphere::disc::disc_seen`, `disc_seen` in `seen.wgsl`) and
//! the roll-off of highlights (`tuile_atmosphere::look::roll_off`,
//! `roll_off`), each held to the shader along the same lines of sight and
//! colours, read back from a compute probe.

#![cfg(feature = "wgpu")]

use glam::{DMat3, DVec3};
use tuile_atmosphere::disc::{disc_seen, Emitter};
use tuile_atmosphere::gpu::{layout, AtmosphereGpu, AtmosphereUniform, SkyViewPass};
use tuile_atmosphere::hillaire::{Moment, SUN_ANGULAR_RADIUS};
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
    let disc = disc_seen(n, line.w, body_of(0u));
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
    let at = place();
    let light = air.light(
        air,
        at,
        Moment {
            to_sun_ecef: sun,
            moon: None,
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

/// Lines of sight about the sun at `apart` disc radii from its centre and
/// pixels of `per_disc` pixels to the disc's radius.
fn lines(sun: DVec3, scale: f64) -> Vec<(DVec3, f64)> {
    let across = sun.any_orthonormal_vector();
    let rho = SUN_ANGULAR_RADIUS * scale;
    let mut out = Vec::new();
    for per_disc in [0.5, 2.0, 4.0, 8.0, 40.0] {
        let pixel = rho / per_disc;
        for apart in [0.0, 0.3, 0.7, 0.95, 1.0, 1.05, 1.5, 3.0] {
            out.push(((sun + across * (apart * rho).tan()).normalize(), pixel));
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
            .map(|(n, pixel)| {
                let n = n.as_vec3();
                [n.x, n.y, n.z, *pixel as f32, 0.0, 0.0, 0.0, 0.5]
            })
            .collect();
        let read = probe(&mut gpu, &u, &probes);
        let body = Emitter::sun(sun, scale);
        // The shader reads its directions in f32: a few parts in a hundred
        // million of a radian, a few thousandths of the finest pixel here —
        // what the edge's ramp is allowed to differ by.
        let peak = disc_seen(sun, SUN_ANGULAR_RADIUS / 100.0, &body).radiance;
        for ((n, pixel), r) in lines.iter().zip(&read) {
            let cpu = disc_seen(*n, *pixel, &body);
            assert!(
                close(cpu.cover, f64::from(r.cover), 1e-3, 3e-3),
                "{elevation}° ×{scale} pixel {pixel}: cover {} against the shader's {}",
                cpu.cover,
                r.cover
            );
            for c in 0..3 {
                let t = f64::from(r.transmittance[c]);
                let expected = cpu.radiance * t;
                assert!(
                    close(expected, f64::from(r.radiance[c]), 2e-3, 3e-3 * peak * t),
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
        for k in 0..3 {
            assert!(
                close(cpu[k], f64::from(r.rolled[k]), 1e-5, 1e-7),
                "{c:?} channel {k}: {} against the shader's {}",
                cpu[k],
                r.rolled[k]
            );
        }
    }
}
