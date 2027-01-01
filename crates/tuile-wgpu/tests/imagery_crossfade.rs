// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A drape that replaces another fades in over it, on the same surface,
//! by the clock — or, where the budget is configured so, as a function of
//! where the camera is, and for a picture that landed late of the time
//! since it landed, up to that — and the ground is never bare.**
//!
//! The imagery crossfade (`docs/explorations/imagery-crossfade.md`), read
//! back from the GPU. One quad wears a red drape; the budget's next draw set
//! puts a green one on top of it, the red one under. Every frame of the swap
//! is read back and held to the law:
//!
//! | claim | what breaking it looks like |
//! |---|---|
//! | the first frame of the fade is the old picture, byte for byte | a jump at the start: the flicker this replaces |
//! | every frame is a mix of the two drapes, never base colour nor black | a hole in the swap |
//! | the mix follows `tuile_core::fade::weight` of the host's time | a step, a threshold, or a clock of its own |
//! | the fade only goes forward, and ends on the new picture | a return to an older picture |
//! | the budget letting the old drape go changes nothing on screen | a jump at the end |
//! | the same frames at the same times are the same bytes | a film that is not reproducible |
//! | a fade gathered to start later holds the old picture, byte for byte, until its start | tiles of one arrival sharpening one after the other |
//! | a time that does not move holds the picture | a fade that runs on a clock of its own |
//! | a stack whose bottom the pump no longer holds still covers the tile | a hole when the drape under goes early |
//! | by the clock, a camera stopped mid-course ends on the new picture | a blend held for as long as the camera stays: a picture that never sharpens at rest |
//! | by the camera, a camera stopped mid-course holds the blend the scene says, frame after frame | a fade that runs on with time, the camera still |
//! | a camera going on and back plays the blend both ways, the same pixels at the same place | a fade that only goes forward |
//! | a picture landed at rest ramps in and ends on the scene's weight | a jump on landing, or a fade to the whole picture |
//! | a picture landed mid-band joins the moving scene without a jump | a step where the ramp meets the scene |
//!
//! Each test says which driver it is about (`FadeDriver`, carried by the
//! draw set). The first group and the zoom's are the clock's, the default
//! (laws 1–12): their draw sets carry a footprint half way through the
//! band and call the change the camera's — what the camera's driver would
//! hold at one half, or show at once — and the ramp alone moves them. The
//! scene's tests are the camera's (laws S1–S3) and set the footprint the
//! draw set carries. What they do not cover: a real budget and a real camera
//! feeding the draw sets (the budget's own tests and its simulation do
//! that, without pixels); a stack of three; a picture faded out over a
//! taker with a footprint (the zoom tests here run with none).
//!
//! A machine without a usable adapter skips, with a printed reason. Set
//! `TUILE_REQUIRE_GPU=1` to turn that skip into a failure.

use super::support;

use glam::{DVec3, Mat4, Vec3};

use support::{
    drape, exact, flat_drape, gpu_with, mesh, painted, select, wearing, whole_drape, Scripted,
};
use tuile_core::budget::{
    FadeDriver, FrameDeadline, LayerId, Micros, ResourceId, Underlay, UvTransform,
};
use tuile_core::content::{DecodedMesh, DecodedTileContent, MaterialDesc};
use tuile_core::protocol::ServerMessage;
use tuile_core::source::TileId;
use tuile_wgpu::{
    ContentPump, GpuContext, ImageryCompression, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES,
    TEXTURE_FORMAT,
};

const SIZE: u32 = 64;
const RED: [u8; 3] = [220, 20, 20];
const GREEN: [u8; 3] = [20, 200, 40];
const FADE: Micros = Micros(250_000);
/// The budget's time of a swap: what a fade is keyed by, whatever the
/// host's time.
const SWAP: Micros = Micros(7);

fn tile() -> TileId {
    TileId::from_terrain(3, 2, 1)
}

fn old() -> ResourceId {
    ResourceId::drape(tile(), LayerId(0), 3)
}

fn new() -> ResourceId {
    ResourceId::drape(tile(), LayerId(0), 4)
}

/// A unit quad facing the camera, white and bare: a fragment no drape
/// reaches is white, never red or green.
fn quad() -> DecodedTileContent {
    DecodedTileContent {
        points: Vec::new(),
        shed: Vec::new(),
        apart: None,
        withheld_drape: None,
        copyright: None,
        water: None,
        meshes: vec![DecodedMesh {
            bound: None,
            positions: vec![
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
            ],
            normals: Some(vec![[0.0, 0.0, 1.0]; 4]),
            uvs: Some(vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]),
            indices: vec![0, 1, 2, 0, 2, 3],
            material: MaterialDesc {
                base_color_factor: [1.0, 1.0, 1.0, 1.0],
                base_color_texture: None,
                unlit: false,
            },
        }],
        textures: Vec::new(),
        imagery: Vec::new(),
        local_origin_ecef: DVec3::ZERO,
        transform_local: Mat4::IDENTITY,
    }
}

/// The draw set by the clock ([`FadeDriver::Time`]): the quad wearing
/// `top`, with `under` beneath it. The ramp over `FADE` alone moves it
/// (law 2), though the footprint is half way through the band and the
/// change is the camera's among resident pictures.
fn wears(top: ResourceId, under: &[ResourceId], generation: u64) -> ServerMessage {
    wears_by(
        FadeDriver::Time,
        top,
        under,
        generation,
        at_level(4.0),
        false,
    )
}

/// The draw set by the camera ([`FadeDriver::Scene`]): the mesh's
/// footprint at the ratio `ratio` and the change a landing (`landed`) or
/// the camera's among resident pictures.
fn wears_at(
    top: ResourceId,
    under: &[ResourceId],
    generation: u64,
    ratio: f64,
    landed: bool,
) -> ServerMessage {
    wears_by(FadeDriver::Scene, top, under, generation, ratio, landed)
}

fn wears_by(
    driver: FadeDriver,
    top: ResourceId,
    under: &[ResourceId],
    generation: u64,
    ratio: f64,
    landed: bool,
) -> ServerMessage {
    let level = |r: ResourceId| match r {
        ResourceId::Drape { level, .. } | ResourceId::Sea { level, .. } => level,
        ResourceId::Mesh(_) => 0,
    };
    let item = wearing(exact(tile()), top, level(top), UvTransform::IDENTITY);
    // Each drape under went under at the budget's step `SWAP`, one after
    // the other.
    let under: Vec<Underlay> = under
        .iter()
        .enumerate()
        .map(|(i, r)| Underlay {
            mesh: ResourceId::Mesh(tile()),
            layer: LayerId(0),
            resource: *r,
            level: level(*r),
            uv: UvTransform::IDENTITY,
            sea: false,
            since: Micros(SWAP.0 + i as u64),
            over: false,
            landed,
            ratio,
        })
        .collect();
    let mut msg = select(vec![item], generation);
    if let ServerMessage::Select { draw, .. } = &mut msg {
        draw.under = under;
        draw.fade = FADE;
        draw.fade_driver = driver;
    }
    msg
}

/// A pump holding the quad and both drapes, drawing the red one.
fn scene(gpu: &GpuContext) -> (ContentPump, Scripted) {
    let mut stream = Scripted::new([
        mesh(tile(), 1, quad()),
        drape(tile(), 1, flat_drape(gpu, tile(), 3, RED)),
        drape(tile(), 1, flat_drape(gpu, tile(), 4, GREEN)),
        wears(old(), &[], 1),
    ]);
    let mut pump = ContentPump::new(DVec3::ZERO);
    pump.set_time(Micros(1_000_000));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    (pump, stream)
}

/// The frame at `now`, after whatever `next` the server sent: RGBA8.
fn frame(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    pump: &mut ContentPump,
    stream: &mut Scripted,
    now: Micros,
    next: Option<ServerMessage>,
) -> Vec<u8> {
    stream.inbox.extend(next);
    pump.set_time(now);
    pump.pump(stream, gpu, FrameDeadline::UNBOUNDED);
    pump.rebase(&gpu.queue, DVec3::ZERO);
    let (drawn, _) = pump.resolve(gpu);
    draw(gpu, renderer, &drawn.exact)
}

fn draw(gpu: &GpuContext, renderer: &TileRenderer, tiles: &[&tuile_wgpu::PreparedTile]) -> Vec<u8> {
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
        "crossfade msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let msaa_view = msaa.create_view(&wgpu::TextureViewDescriptor::default());
    let target = make(
        "crossfade target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let depth = make(
        "crossfade depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
    let view_m =
        glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 0.0, 2.0), Vec3::ZERO, Vec3::Y);
    let proj = glam::camera::rh::proj::directx::perspective(60f32.to_radians(), 1.0, 0.1, 10.0);
    renderer.set_view(
        &gpu.queue,
        &ViewUniform {
            view_proj: (proj * view_m).to_cols_array(),
            // Ambient only: the drapes as sampled.
            params: [1.0, 0.0, 0.0, 0.0],
            ..Default::default()
        },
    );
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("crossfade"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&view),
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
        renderer.render(&mut pass, tiles.iter().copied(), false);
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("crossfade readback"),
        size: u64::from(SIZE * SIZE * 4),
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

/// The pixels well inside the quad, which fills the middle of the frame.
fn inside(pixels: &[u8]) -> impl Iterator<Item = [u8; 3]> + '_ {
    let (lo, hi) = (SIZE / 2 - SIZE / 8, SIZE / 2 + SIZE / 8);
    (lo..hi).flat_map(move |row| {
        (lo..hi).map(move |col| {
            let i = ((row * SIZE + col) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        })
    })
}

fn linear(c: u8) -> f64 {
    let c = f64::from(c) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// How far `p` is from red towards green, in light (the mix is made in
/// linear light: the drapes are sRGB textures drawn to an sRGB target),
/// and how far it lies off the line between them — a pixel that is not a
/// mix of the two at all (bare white, black) lies far off it.
fn mix_of(p: [u8; 3]) -> (f64, f64) {
    let (r, g) = (RED.map(linear), GREEN.map(linear));
    let q = p.map(linear);
    let w = (q[1] - r[1]) / (g[1] - r[1]);
    let off = (0..3)
        .map(|c| (q[c] - (r[c] + w * (g[c] - r[c]))).abs())
        .fold(0.0, f64::max);
    (w, off)
}

/// The frames of one swap, from its first frame `t0`: the old drape alone
/// before it, then every 1/60 s through the fade and past it, the budget
/// letting the old drape go at `release`.
fn the_swap(gpu: &GpuContext, release: Micros) -> Vec<(Micros, Vec<u8>)> {
    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(gpu);
    let t0 = Micros(2_000_000);
    let mut frames = vec![(
        Micros(1_990_000),
        frame(
            gpu,
            &renderer,
            &mut pump,
            &mut stream,
            Micros(1_990_000),
            None,
        ),
    )];
    let mut next = Some(wears(new(), &[old()], 2));
    let mut released = false;
    for k in 0..=30u64 {
        let now = Micros(t0.0 + k * 16_667);
        if !released && now.0 >= t0.0 + release.0 {
            next = Some(wears(new(), &[], 3));
            released = true;
        }
        let pixels = frame(gpu, &renderer, &mut pump, &mut stream, now, next.take());
        frames.push((now, pixels));
    }
    frames
}

#[test]
fn the_new_drape_fades_in_over_the_old_one_and_the_ground_is_never_bare() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let frames = the_swap(&gpu, Micros(350_000));
    let (_, before) = &frames[0];
    let t0 = frames[1].0;
    // The first frame of the fade is the old picture, byte for byte.
    assert_eq!(&frames[1].1, before, "a jump at the fade's start");
    let mut last = 0.0f64;
    for (now, pixels) in &frames[1..] {
        let want = f64::from(tuile_core::fade::weight_at(*now, t0, FADE));
        for p in inside(pixels) {
            let (w, off) = mix_of(p);
            assert!(
                off < 0.02,
                "at {now:?}, {p:?} is no mix of the two drapes: bare ground in the swap"
            );
            assert!(
                (w - want).abs() < 0.03,
                "at {now:?}, {p:?} is {w:.3} of the way, the law says {want:.3}"
            );
            assert!(w >= last - 0.005, "at {now:?}, back to an older picture");
        }
        last = inside(pixels).map(|p| mix_of(p).0).fold(f64::MAX, f64::min);
    }
    assert!(last > 0.99, "the fade ends on the new drape: {last}");
    // The budget lets the old drape go after the fade: nothing moves.
    let n = frames.len();
    assert_eq!(
        frames[n - 1].1,
        frames[n - 2].1,
        "a jump when the old drape went"
    );
}

#[test]
fn a_fade_gathered_to_start_later_holds_the_old_picture_until_then() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    let before = frame(
        &gpu,
        &renderer,
        &mut pump,
        &mut stream,
        Micros(1_990_000),
        None,
    );
    // The budget's step at 100 ms of its time asks a fade that starts at
    // 200 ms, with the others of its arrival (law 15): 100 ms to wait.
    let wait = 100_000;
    let mut swap = wears(new(), &[old()], 2);
    if let ServerMessage::Select { draw, .. } = &mut swap {
        draw.under[0].since = Micros(200_000);
        draw.fade_now = Micros(100_000);
    }
    let t0 = Micros(2_000_000);
    let mut next = Some(swap);
    let mut last = 0.0f64;
    for k in 0..=30u64 {
        let now = Micros(t0.0 + k * 16_667);
        let pixels = frame(&gpu, &renderer, &mut pump, &mut stream, now, next.take());
        if now.0 <= t0.0 + wait {
            assert!(
                pixels == before,
                "at {now:?}, the picture moved before the start"
            );
            assert!(pump.fading() > 0, "the fade waits: still work left");
            continue;
        }
        let want = f64::from(tuile_core::fade::weight_at(now, Micros(t0.0 + wait), FADE));
        for p in inside(&pixels) {
            let (w, off) = mix_of(p);
            assert!(off < 0.02, "at {now:?}, {p:?} is no mix of the two drapes");
            assert!(
                (w - want).abs() < 0.03,
                "at {now:?}, {p:?} is {w:.3} of the way, the law says {want:.3}"
            );
        }
        last = inside(&pixels)
            .map(|p| mix_of(p).0)
            .fold(f64::MAX, f64::min);
    }
    assert!(last > 0.99, "the fade ends on the new drape: {last}");
}

#[test]
fn the_same_frames_at_the_same_times_are_the_same_bytes() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let a = the_swap(&gpu, Micros(350_000));
    let b = the_swap(&gpu, Micros(350_000));
    assert_eq!(a.len(), b.len());
    for ((t, x), (_, y)) in a.iter().zip(&b) {
        assert!(x == y, "the frame at {t:?} differs between two runs");
    }
}

#[test]
fn a_time_that_does_not_move_holds_the_picture() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    let t = Micros(2_000_000);
    let _ = frame(
        &gpu,
        &renderer,
        &mut pump,
        &mut stream,
        t,
        Some(wears(new(), &[old()], 2)),
    );
    let mid = Micros(t.0 + 100_000);
    let a = frame(&gpu, &renderer, &mut pump, &mut stream, mid, None);
    let revision = pump.revision();
    assert!(pump.fading() > 0, "the tile is fading");
    let b = frame(&gpu, &renderer, &mut pump, &mut stream, mid, None);
    assert_eq!(a, b, "the picture moved with no time");
    assert_eq!(pump.revision(), revision, "a new revision with no time");
    let _ = frame(
        &gpu,
        &renderer,
        &mut pump,
        &mut stream,
        Micros(mid.0 + 16_667),
        None,
    );
    assert!(
        pump.revision() > revision,
        "the time moved and the revision did not"
    );
}

#[test]
fn a_stack_whose_bottom_is_gone_still_covers_the_tile() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    // The old drape released before the draw set that names it under the
    // new one arrives: the new one is the lowest held, drawn opaque.
    stream.inbox.push_back(ServerMessage::Evict {
        resources: vec![old()],
    });
    let pixels = frame(
        &gpu,
        &renderer,
        &mut pump,
        &mut stream,
        Micros(2_000_000),
        Some(wears(new(), &[old()], 2)),
    );
    for p in inside(&pixels) {
        let (w, off) = mix_of(p);
        assert!(
            off < 0.02 && w > 0.99,
            "{p:?}: the tile is not covered by the drape it wears"
        );
    }
}

// ---------------------------------------------------------------------------
// The clock (`FadeDriver::Time`, the default): the camera has no say.
// ---------------------------------------------------------------------------

#[test]
fn by_the_clock_a_camera_stopped_mid_course_ends_on_the_new_picture() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    // The same camera as the scene's test below: level 4 asked at λ = 3.5,
    // both pictures resident, the camera stopped at λ = 4.
    let t0 = Micros(2_000_000);
    let set = Some(wears(new(), &[old()], 2));
    let first = frame(&gpu, &renderer, &mut pump, &mut stream, t0, set);
    let (_, hi) = blend(&first, "the first frame");
    assert!(hi < 0.01, "a jump at the start: {hi:.3}");
    assert_eq!(pump.fading(), 1, "a fade by the clock moves with the time");
    let mut last = 0.0;
    for k in 1..=30u64 {
        let now = Micros(t0.0 + k * 16_667);
        let pixels = frame(&gpu, &renderer, &mut pump, &mut stream, now, None);
        let (lo, hi) = blend(&pixels, &format!("at {now:?}"));
        let want = f64::from(tuile_core::fade::weight_at(now, t0, FADE));
        assert!(
            (lo - want).abs() < 0.03 && (hi - want).abs() < 0.03,
            "at {now:?}: {lo:.3}..{hi:.3}, the ramp says {want:.3}"
        );
        last = lo;
    }
    assert!(
        last > 0.99,
        "the camera still, the new picture whole: {last:.3}"
    );
    assert_eq!(pump.fading(), 0, "the ramp is over");
}

// ---------------------------------------------------------------------------
// The scene's weight (laws S1–S3, `FadeDriver::Scene`): a change the
// camera made among resident pictures is weighed by where the camera is; a
// picture that landed late is brought in by the ramp, up to the scene's
// weight.
// ---------------------------------------------------------------------------

/// The footprint ratio at the continuous level `λ`.
fn at_level(lambda: f64) -> f64 {
    2f64.powf(lambda)
}

/// How far every pixel inside is from red towards green, at least and at
/// most, after checking each is a mix of the two: never bare.
fn blend(pixels: &[u8], when: &str) -> (f64, f64) {
    let mut lo = f64::MAX;
    let mut hi = f64::MIN;
    for p in inside(pixels) {
        let (w, off) = mix_of(p);
        assert!(
            off < 0.02,
            "{when}: {p:?} is no mix of the two drapes: bare ground"
        );
        lo = lo.min(w);
        hi = hi.max(w);
    }
    (lo, hi)
}

#[test]
fn a_camera_stopped_mid_course_holds_the_blend() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    // Level 4 asked at λ = 3.5 by the camera, both pictures resident; the
    // camera stops at λ = 4: half way through the band.
    let t0 = Micros(2_000_000);
    let first = frame(
        &gpu,
        &renderer,
        &mut pump,
        &mut stream,
        t0,
        Some(wears_at(new(), &[old()], 2, at_level(4.0), false)),
    );
    let (lo, hi) = blend(&first, "the first frame");
    assert!(
        (lo - 0.5).abs() < 0.03 && (hi - 0.5).abs() < 0.03,
        "the camera half way: the blend is {lo:.3}..{hi:.3}, the scene says 0.5"
    );
    assert_eq!(
        pump.fading(),
        0,
        "a blend the scene holds is no fade in time"
    );
    // Ten seconds later, the camera still: the same pixels.
    for k in 1..=10u64 {
        let now = Micros(t0.0 + k * 1_000_000);
        let later = frame(&gpu, &renderer, &mut pump, &mut stream, now, None);
        assert!(
            later == first,
            "the picture moved at {now:?}, the camera still"
        );
    }
}

#[test]
fn a_camera_going_on_and_back_plays_the_blend_both_ways() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    let path = [3.5, 3.7, 3.9, 4.1, 4.3, 4.6, 4.3, 4.1, 3.9, 3.7, 3.5];
    let mut seen: Vec<(f64, Vec<u8>)> = Vec::new();
    for (k, lambda) in path.iter().enumerate() {
        let now = Micros(2_000_000 + k as u64 * 16_667);
        let set = wears_at(new(), &[old()], 2 + k as u64, at_level(*lambda), false);
        let pixels = frame(&gpu, &renderer, &mut pump, &mut stream, now, Some(set));
        let (lo, hi) = blend(&pixels, &format!("at λ = {lambda}"));
        let want = f64::from(tuile_core::fade::scene(at_level(*lambda), 4, 3, false));
        assert!(
            (lo - want).abs() < 0.03 && (hi - want).abs() < 0.03,
            "at λ = {lambda}: the blend is {lo:.3}..{hi:.3}, the scene says {want:.3}"
        );
        if let Some((_, before)) = seen.iter().find(|(l, _)| l == lambda) {
            assert!(
                before == &pixels,
                "back at λ = {lambda}: not the picture it was"
            );
        }
        seen.push((*lambda, pixels));
    }
    let top = f64::from(tuile_core::fade::scene(at_level(4.6), 4, 3, false));
    assert_eq!(
        top, 1.0,
        "the camera went past the band: the new picture whole"
    );
}

#[test]
fn a_picture_landed_at_rest_ramps_in_to_the_scenes_weight() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    // It was waiting for its load; it lands with the camera at rest half
    // way through the band.
    let t0 = Micros(2_000_000);
    let set = Some(wears_at(new(), &[old()], 2, at_level(4.0), true));
    let first = frame(&gpu, &renderer, &mut pump, &mut stream, t0, set);
    let (_, hi) = blend(&first, "the landing's first frame");
    assert!(hi < 0.01, "a jump on landing: {hi:.3}");
    let mut last = 0.0;
    for k in 1..=30u64 {
        let now = Micros(t0.0 + k * 16_667);
        let pixels = frame(&gpu, &renderer, &mut pump, &mut stream, now, None);
        let (lo, hi) = blend(&pixels, &format!("at {now:?}"));
        let ramp = f64::from(tuile_core::fade::weight_at(now, t0, FADE));
        let want = ramp.min(0.5);
        assert!(
            (lo - want).abs() < 0.03 && (hi - want).abs() < 0.03,
            "at {now:?}: {lo:.3}..{hi:.3}, the law says {want:.3}"
        );
        assert!(lo >= last - 0.005, "back at {now:?}");
        last = lo;
    }
    assert!(
        (last - 0.5).abs() < 0.03,
        "it ends on the scene's weight: {last:.3}"
    );
    assert_eq!(
        pump.fading(),
        0,
        "the ramp is over: nothing moves with time"
    );
}

#[test]
fn a_picture_landed_mid_band_joins_the_moving_scene_without_a_jump() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = scene(&gpu);
    let t0 = Micros(2_000_000);
    let mut last: Option<f64> = None;
    // The camera closes in through the band while the picture ramps in.
    for k in 0..=40u64 {
        let now = Micros(t0.0 + k * 16_667);
        let lambda = 3.8 + 0.015 * k as f64;
        let set = wears_at(new(), &[old()], 2 + k, at_level(lambda), true);
        let pixels = frame(&gpu, &renderer, &mut pump, &mut stream, now, Some(set));
        let (lo, hi) = blend(&pixels, &format!("at {now:?}"));
        let scene = f64::from(tuile_core::fade::scene(at_level(lambda), 4, 3, true));
        let want = scene.min(f64::from(tuile_core::fade::weight_at(now, t0, FADE)));
        assert!(
            (lo - want).abs() < 0.03 && (hi - want).abs() < 0.03,
            "at {now:?}, λ = {lambda:.3}: {lo:.3}..{hi:.3}, the law says {want:.3}"
        );
        assert!(hi <= scene + 0.03, "above what the scene says at {now:?}");
        if let Some(l) = last {
            // The steepest a frame may move: the ramp's (3 / D per
            // second at its half, a cubic in and out: 0.2 a frame) or the
            // scene's (0.015 of a level), and the rounding.
            assert!(
                (lo - l).abs() < 0.22,
                "a jump at {now:?}: {l:.3} to {lo:.3}"
            );
        }
        last = Some(lo);
    }
    let end = f64::from(tuile_core::fade::scene(at_level(3.8 + 0.6), 4, 3, true));
    assert!(
        (last.unwrap_or(0.0) - end).abs() < 0.03,
        "it follows the scene once the ramp is over"
    );
}

// ---------------------------------------------------------------------------
// A zoom (law 11): the mesh itself is replaced — the parent by its four
// children, or the children by their parent — and the picture of what was
// replaced fades out over the new meshes' own drapes, on their surface.
// ---------------------------------------------------------------------------

/// The four children of `tile()`, in the order of their quarters: west then
/// east, north then south.
fn kids() -> [TileId; 4] {
    let (z, x, y) = tile().terrain_coord();
    [
        TileId::from_terrain(z + 1, 2 * x, 2 * y),
        TileId::from_terrain(z + 1, 2 * x + 1, 2 * y),
        TileId::from_terrain(z + 1, 2 * x, 2 * y + 1),
        TileId::from_terrain(z + 1, 2 * x + 1, 2 * y + 1),
    ]
}

/// The quarter `i` of the unit quad: `(dx, dy)`, east and south.
fn quarter(i: usize) -> (f32, f32) {
    ((i % 2) as f32, (i / 2) as f32)
}

/// A quad over `[x0, x1] × [y0, y1]`, white and bare, its uv square the
/// whole of it (`v` southward).
fn quad_over(x0: f32, y0: f32, x1: f32, y1: f32) -> DecodedTileContent {
    let mut q = quad();
    q.meshes[0].positions = vec![[x0, y0, 0.0], [x1, y0, 0.0], [x1, y1, 0.0], [x0, y1, 0.0]];
    q
}

/// Child `i`'s quad: its quarter of the parent's.
fn kid_quad(i: usize) -> DecodedTileContent {
    let (dx, dy) = quarter(i);
    quad_over(-1.0 + dx, -dy, dx, 1.0 - dy)
}

fn red_of(t: TileId) -> ResourceId {
    ResourceId::drape(t, LayerId(0), 3)
}

fn green_of(t: TileId) -> ResourceId {
    ResourceId::drape(t, LayerId(0), 4)
}

/// The parent and its four children, each mesh held with a red drape at
/// level 3 and a green one at level 4, nothing drawn yet.
fn family(gpu: &GpuContext) -> (ContentPump, Scripted) {
    let flat = |t: TileId, level: u32, c: [u8; 3]| {
        let mut d = whole_drape(
            t,
            level,
            painted(gpu, 4, 4, move |_, _| [c[0], c[1], c[2], 255]),
        );
        d.tiles[0].coord.level += 10 * level;
        drape(t, 1, d)
    };
    let mut messages = vec![
        mesh(tile(), 1, quad()),
        flat(tile(), 3, RED),
        flat(tile(), 4, GREEN),
    ];
    for (i, k) in kids().iter().enumerate() {
        messages.push(mesh(*k, 1, kid_quad(i)));
        messages.push(flat(*k, 3, RED));
        messages.push(flat(*k, 4, GREEN));
    }
    let mut pump = ContentPump::new(DVec3::ZERO);
    let mut stream = Scripted::new(messages);
    pump.set_time(Micros(1_000_000));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    (pump, stream)
}

/// The draw set of `tops` (each tile wearing a drape of its own), with
/// `over` faded out over `on`'s drape: `(drape, uv)`, all from the swap at
/// the budget's time `SWAP`.
fn zoom_set(
    tops: &[(TileId, ResourceId)],
    on: TileId,
    over: &[(ResourceId, UvTransform)],
    generation: u64,
) -> ServerMessage {
    let items = tops
        .iter()
        .map(|(t, r)| {
            let level = match r {
                ResourceId::Drape { level, .. } | ResourceId::Sea { level, .. } => *level,
                ResourceId::Mesh(_) => 0,
            };
            wearing(exact(*t), *r, level, UvTransform::IDENTITY)
        })
        .collect();
    let mut msg = select(items, generation);
    if let ServerMessage::Select { draw, .. } = &mut msg {
        draw.under = over
            .iter()
            .map(|(r, uv)| Underlay {
                mesh: ResourceId::Mesh(on),
                layer: LayerId(0),
                resource: *r,
                level: match r {
                    ResourceId::Drape { level, .. } | ResourceId::Sea { level, .. } => *level,
                    ResourceId::Mesh(_) => 0,
                },
                uv: *uv,
                sea: false,
                since: SWAP,
                over: true,
                // The camera's swap, every piece resident: by the clock it
                // ramps all the same.
                landed: false,
                ratio: 0.0,
            })
            .collect();
        draw.fade = FADE;
        draw.fade_driver = FadeDriver::Time;
    }
    msg
}

/// The pixels around the middle of quarter `i` of the frame.
fn in_quarter(pixels: &[u8], i: usize) -> impl Iterator<Item = [u8; 3]> + '_ {
    let (dx, dy) = quarter(i);
    // The quad spans about ±0.87 of the half-frame: a quarter's middle is
    // ±14 pixels off the frame's.
    let cx = (SIZE as f32 / 2.0 + (dx - 0.5) * 28.0) as u32;
    let cy = (SIZE as f32 / 2.0 + (dy - 0.5) * 28.0) as u32;
    (cy - 3..cy + 3).flat_map(move |row| {
        (cx - 3..cx + 3).map(move |col| {
            let i = ((row * SIZE + col) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        })
    })
}

/// Every frame of a swap from `before` to `after` (sent at `t0`), every
/// 1/60 s through the fade and past it: each quarter in `quarters` read as
/// how far it is from red towards green, held to `want(w)`, `w` the
/// crossfade's weight; never off the line between the two.
fn hold_the_zoom(
    gpu: &GpuContext,
    before: ServerMessage,
    after: ServerMessage,
    quarters: &[usize],
    want: impl Fn(f64) -> f64,
) {
    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = family(gpu);
    let t0 = Micros(2_000_000);
    let first = frame(
        gpu,
        &renderer,
        &mut pump,
        &mut stream,
        Micros(1_990_000),
        Some(before),
    );
    let mut next = Some(after);
    for k in 0..=24u64 {
        let now = Micros(t0.0 + k * 16_667);
        let pixels = frame(gpu, &renderer, &mut pump, &mut stream, now, next.take());
        let law = want(f64::from(tuile_core::fade::weight_at(now, t0, FADE)));
        for &q in quarters {
            for p in in_quarter(&pixels, q) {
                let (w, off) = mix_of(p);
                assert!(
                    off < 0.02,
                    "at {now:?}, quarter {q}: {p:?} is no mix of red and green: bare ground"
                );
                assert!(
                    (w - law).abs() < 0.03,
                    "at {now:?}, quarter {q}: {p:?} is {w:.3} green, the law says {law:.3}"
                );
            }
        }
        if k == 0 {
            for &q in quarters {
                assert!(
                    in_quarter(&pixels, q).eq(in_quarter(&first, q)),
                    "quarter {q}: a jump at the swap"
                );
            }
        }
    }
}

#[test]
fn on_a_zoom_in_the_parents_picture_fades_out_over_its_children() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    // The parent in red; then its four children in green, each with its
    // quarter of the parent's red drape over its own.
    let before = zoom_set(&[(tile(), red_of(tile()))], tile(), &[], 1);
    let kids = kids();
    let tops: Vec<_> = kids.iter().map(|k| (*k, green_of(*k))).collect();
    let mut after = zoom_set(&tops, kids[0], &[], 2);
    if let ServerMessage::Select { draw, .. } = &mut after {
        let mut under = Vec::new();
        for (i, k) in kids.iter().enumerate() {
            let (dx, dy) = quarter(i);
            let uv = UvTransform {
                scale: [0.5, 0.5],
                offset: [0.5 * f64::from(dx), 0.5 * f64::from(dy)],
            };
            if let ServerMessage::Select { draw: one, .. } =
                zoom_set(&[], *k, &[(red_of(tile()), uv)], 0)
            {
                under.extend(one.under);
            }
        }
        // Sorted by mesh, as the budget sends it.
        under.sort_by_key(|u| (u.mesh, u.layer));
        draw.under = under;
    }
    hold_the_zoom(&gpu, before, after, &[0, 1, 2, 3], |w| w);
}

#[test]
fn on_a_zoom_out_the_childrens_pictures_fade_out_over_their_parent() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    // The four children in green; then the parent in red, with each
    // child's green drape over its quarter of the parent's.
    let kids = kids();
    let tops: Vec<_> = kids.iter().map(|k| (*k, green_of(*k))).collect();
    let before = zoom_set(&tops, kids[0], &[], 1);
    let over: Vec<_> = kids
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let (dx, dy) = quarter(i);
            (
                green_of(*k),
                UvTransform {
                    scale: [2.0, 2.0],
                    offset: [-f64::from(dx), -f64::from(dy)],
                },
            )
        })
        .collect();
    let after = zoom_set(&[(tile(), red_of(tile()))], tile(), &over, 2);
    hold_the_zoom(&gpu, before, after, &[0, 1, 2, 3], |w| 1.0 - w);
}

#[test]
fn a_quarter_no_child_covered_shows_the_parent_at_once_and_never_bare() {
    let Some(gpu) = gpu_with(ImageryCompression::Off) else {
        return;
    };
    // Three children's pictures handed to the parent: the fourth quarter
    // has nothing fading over it, and is the parent's red from the swap on.
    let kids = kids();
    let tops: Vec<_> = kids.iter().map(|k| (*k, green_of(*k))).collect();
    let before = zoom_set(&tops, kids[0], &[], 1);
    let over: Vec<_> = kids
        .iter()
        .enumerate()
        .take(3)
        .map(|(i, k)| {
            let (dx, dy) = quarter(i);
            (
                green_of(*k),
                UvTransform {
                    scale: [2.0, 2.0],
                    offset: [-f64::from(dx), -f64::from(dy)],
                },
            )
        })
        .collect();
    let after = zoom_set(&[(tile(), red_of(tile()))], tile(), &over, 2);
    let renderer = TileRenderer::new(&gpu, TEXTURE_FORMAT);
    let (mut pump, mut stream) = family(&gpu);
    let _ = frame(
        &gpu,
        &renderer,
        &mut pump,
        &mut stream,
        Micros(1_990_000),
        Some(before),
    );
    let mut next = Some(after);
    for k in 0..=24u64 {
        let now = Micros(2_000_000 + k * 16_667);
        let pixels = frame(&gpu, &renderer, &mut pump, &mut stream, now, next.take());
        for p in in_quarter(&pixels, 3) {
            let (w, off) = mix_of(p);
            assert!(
                off < 0.02 && w < 0.01,
                "at {now:?}: {p:?} in the quarter nothing fades over is not the parent's red"
            );
        }
    }
}
