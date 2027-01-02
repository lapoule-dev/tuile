// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A census of the ground a glide over relief does not have.**
//!
//! The real chain, end to end, as an interactive host runs it: a relief
//! served as quantized-mesh terrain ([`HeightfieldSource`]), the globe's own
//! loader (`tuile_planetary::globe`) with every load withheld a few frames
//! of its own — tiles land late and out of order, ancestors stand in — the
//! geometry server's traversal and budget in process, the pump's uploads,
//! stitches and resolution, and the tile renderer. The camera glides over
//! the relief towards a summit.
//!
//! What is counted is on the picture, never on a list of what was selected:
//! each frame is drawn in the geometry view over a clear colour no ground
//! has, and a pixel of that colour under the horizon is ground the picture
//! does not have. One line is printed a frame as it goes. At the end of the
//! glide the camera holds still while the finer tiles land, still counted.
//! Frames before any tile has landed are printed and not counted: the
//! viewer covers them with its whole-planet shell, which this picture
//! leaves out.
//!
//! **What the glide cannot exclude.** At [`WIDTH`] × [`HEIGHT`] a pixel
//! of ground ten kilometres off is some thirty metres across, and the
//! sides of neighbours of these levels stand centimetres to tens of metres
//! apart: a crack narrower than a pixel at that distance passes the glide.
//! It proves no hole a pixel wide, never that the seams are closed.
//!
//! **The control is a close-up**, of the settled ground itself: among the
//! tiles drawn, the side two tiles of different levels share where their
//! edges are furthest apart unstitched (worked out from the relief as the
//! source samples it), seen from the lower side, close enough for that gap
//! to stand [`GAP_PIXELS`] pixels tall. The selection stays the settled
//! one — the session keeps the far pose, only the picture's camera comes
//! close — and the same pose is drawn stitched, then unstitched: stitched
//! it opens no pixel, unstitched at least half that gap. That proves the
//! seams the settled glide drew are closed by the stitch, at a scale where
//! an open one shows.
//!
//! Small on purpose: [`FRAMES`] + [`SETTLE_FRAMES`] + 2 × [`CLOSE_UP_FRAMES`]
//! frames at [`WIDTH`] × [`HEIGHT`], minutes at most under a software
//! renderer, and bounded by [`LIMIT`].
//!
//! A machine without a usable adapter skips, with a printed reason.

use super::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use glam::{DVec2, DVec3, Vec3};

use support::{gpu, poll, Server};
use tuile_core::budget::{BudgetConfig, Bytes, Micros};
use tuile_core::fetch::Fetched;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_core::runtime::in_process_with;
use tuile_core::source::TileId;
use tuile_core::traversal::{Config, ViewState};
use tuile_terrain::{
    GeoRect, HeightfieldSource, Heights, Outside, TerrainSource, TerrainSourceError, TileCoord,
    TileSteps,
};
use tuile_wgpu::{
    ContentPump, DepthDirection, GpuContext, TargetLayout, TileRenderer, ViewUniform, DEPTH_FORMAT,
    TEXTURE_FORMAT,
};

/// The picture counted.
const WIDTH: u32 = 512;
const HEIGHT: u32 = 256;
/// The screen the traversal refines for: a phone's, in pixels.
const SCREEN: (f64, f64) = (2622.0, 1206.0);
/// The vertical field of view, degrees.
const FOVY_DEG: f64 = 45.0;
/// The geometry view: a flat lit surface; black is nothing drawn.
const DIAGNOSTIC_GEOMETRY: f32 = 3.0;
/// The frames of the glide, each drawn and counted.
const FRAMES: u32 = 48;
/// The most frames the camera then holds still at the glide's end, counted,
/// for the finer tiles to land: it stops sooner once every wanted tile is
/// drawn as itself and nothing that can change the selection is pending
/// ([`at_rest`]). A level a load's hold, fourteen levels deep.
const SETTLE_FRAMES: u32 = 720;
/// The frames of the close-up, stitched and then again unstitched.
const CLOSE_UP_FRAMES: u32 = 2;
/// How tall the widest gap of the close-up's seam stands on the picture
/// unstitched, pixels: what sets how close the eye comes.
const GAP_PIXELS: f64 = 16.0;
/// How far below the horizontal the close-up looks at its seam, degrees:
/// steeper than any slope of the relief, so nothing in front hides it, and
/// oblique, for straight down a seam's gap has no width at all.
const CLOSE_UP_DIP_DEG: f64 = 60.0;
/// The nearest the close-up's eye may come to its seam, metres: four times
/// the picture's near plane.
const CLOSE_UP_MIN_STANDOFF: f64 = 80.0;
/// Vertices along a side of a tile of the relief, as the source serves it.
const POSTS: u64 = tuile_terrain::heightfield::DEFAULT_VERTICES_PER_SIDE as u64;
/// The census's own bound: past it, it fails rather than run on.
const LIMIT: std::time::Duration = std::time::Duration::from_secs(8 * 60);
/// The host's rate, frames a second.
const HZ: u32 = 30;
/// The most frames a load is withheld: half a second.
const HOLD: u64 = 15;

/// The highest summit, degrees.
const SUMMIT: (f64, f64) = (6.865, 45.833);
/// How far the relief reaches from it, degrees: it fades to the ellipsoid
/// over the outer half.
const REACH: f64 = 6.0;

/// An alpine massif: a summit 4.7 km up, ridges a couple of kilometres
/// apart and half a kilometre high, and smaller ones on them.
struct Alps;

impl Heights for Alps {
    fn height(&self, lon: f64, lat: f64) -> f64 {
        let (dl, dp) = (lon - SUMMIT.0, lat - SUMMIT.1);
        let fade = |d: f64| {
            let t = ((REACH - d.abs()) / (REACH / 2.0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let (e, n) = (dl * 77_600.0, dp * 111_150.0);
        let massif = 3_400.0 * (-(e * e + n * n) / (2.0 * 7_000.0 * 7_000.0)).exp();
        let ridges = 450.0 * (e / 1_100.0).sin() * (n / 1_500.0).cos()
            + 160.0 * (e / 260.0 + 1.0).sin() * (n / 330.0).sin();
        (1_300.0 + massif + ridges) * fade(dl) * fade(dp)
    }

    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(
            SUMMIT.0 - REACH,
            SUMMIT.1 - REACH,
            SUMMIT.0 + REACH,
            SUMMIT.1 + REACH,
        )
    }
}

/// The relief as a terrain source serves it.
struct Relief(HeightfieldSource<Alps>);

#[async_trait::async_trait]
impl TerrainSource for Relief {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        self.0.tile(coord).map(Fetched::undated)
    }
}

/// A 4 × 4 PNG of one colour, for every imagery tile.
struct OnePicture;

const PICTURE: [u8; 73] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4, 8, 2, 0,
    0, 0, 38, 147, 9, 41, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 168, 104, 202, 131, 35, 6,
    226, 56, 0, 73, 242, 22, 129, 231, 235, 56, 46, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[async_trait::async_trait]
impl ImageryProvider for OnePicture {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Ok(Fetched::undated(bytes::Bytes::from_static(&PICTURE)))
    }
}

/// The frames a session has drawn, which a withheld load waits on.
#[derive(Default)]
struct FrameClock {
    frame: std::sync::atomic::AtomicU64,
    waiting: std::sync::Mutex<Vec<std::task::Waker>>,
}

impl FrameClock {
    fn tick(&self) {
        self.frame.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        for w in self.waiting.lock().expect("wakers").drain(..) {
            w.wake();
        }
    }

    fn now(&self) -> u64 {
        self.frame.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Resolves once the clock has reached frame `until`.
    async fn until(&self, until: u64) {
        std::future::poll_fn(|cx| {
            if self.now() >= until {
                return std::task::Poll::Ready(());
            }
            self.waiting
                .lock()
                .expect("wakers")
                .push(cx.waker().clone());
            std::task::Poll::Pending
        })
        .await;
    }
}

/// How many frames resource `key` is withheld: anything from none to
/// `hold`, by a hash of the key, so that tiles asked for together arrive in
/// every order.
fn withheld(key: u64, salt: u64, hold: u64) -> u64 {
    let mut z = key ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)) % (hold + 1)
}

/// The globe's loader, each mesh and drape withheld for frames of its own.
struct Late {
    inner: Arc<dyn tuile_core::source::TileLoader>,
    clock: Arc<FrameClock>,
    hold: u64,
}

#[async_trait::async_trait]
impl tuile_core::source::TileLoader for Late {
    async fn load(
        &self,
        id: TileId,
    ) -> Result<tuile_core::source::Loaded, tuile_core::source::LoadError> {
        let until = self.clock.now() + withheld(id.0, 1, self.hold);
        self.clock.until(until).await;
        self.inner.load(id).await
    }

    fn drapes(&self, id: TileId) -> Option<tuile_core::source::DrapeReach> {
        self.inner.drapes(id)
    }

    async fn load_drape(
        &self,
        id: TileId,
        layer: tuile_core::budget::LayerId,
        level: u32,
    ) -> Result<tuile_core::content::DrapeContent, tuile_core::source::LoadError> {
        let key = id.0 ^ (u64::from(level) << 56);
        let until = self.clock.now() + withheld(key, 2, self.hold);
        self.clock.until(until).await;
        self.inner.load_drape(id, layer, level).await
    }

    fn holds(&self, r: tuile_core::budget::ResourceId) -> tuile_core::budget::Presence {
        self.inner.holds(r)
    }

    fn store_events(&self) -> u64 {
        self.inner.store_events()
    }

    fn store_changes(
        &self,
        since: u64,
        asked: &[(tuile_core::budget::ResourceId, tuile_core::budget::Presence)],
        touched: &mut Vec<tuile_core::budget::ResourceId>,
    ) -> u64 {
        self.inner.store_changes(since, asked, touched)
    }

    fn stored(&self, out: &mut tuile_core::budget::DiskTiers) -> bool {
        self.inner.stored(out)
    }

    async fn warm_up(&self, through_level: u32) {
        self.inner.warm_up(through_level).await;
    }

    fn epoch(&self) -> u64 {
        self.inner.epoch()
    }
}

/// Where the camera is and where it looks.
#[derive(Clone, Copy, Debug)]
struct Pose {
    lon: f64,
    lat: f64,
    height: f64,
    heading: f64,
    pitch: f64,
}

/// The glide the phone was filmed on, towards the summit — flown here in
/// [`FRAMES`] frames, ten times its speed: tiles asked for faster than
/// they come.
const FROM: Pose = Pose {
    lon: 6.86,
    lat: 46.13,
    height: 7_500.0,
    heading: 180.0,
    pitch: -15.0,
};
const TO: Pose = Pose {
    lon: 6.865,
    lat: 45.935,
    height: 5_500.0,
    heading: 180.0,
    pitch: -22.0,
};

fn along(t: f64) -> Pose {
    let mix = |a: f64, b: f64| a + (b - a) * t;
    Pose {
        lon: mix(FROM.lon, TO.lon),
        lat: mix(FROM.lat, TO.lat),
        height: mix(FROM.height, TO.height),
        heading: mix(FROM.heading, TO.heading),
        pitch: mix(FROM.pitch, TO.pitch),
    }
}

/// The eye, the direction it looks, and the camera's up.
struct Camera {
    eye: DVec3,
    forward: DVec3,
    up: DVec3,
    right: DVec3,
    /// The local vertical at the eye.
    zenith: DVec3,
    height: f64,
}

fn camera(pose: Pose) -> Camera {
    let (lon, lat) = (pose.lon.to_radians(), pose.lat.to_radians());
    let eye = geodetic_to_ecef(Geodetic {
        lon,
        lat,
        height: pose.height,
    });
    let zenith = DVec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin());
    let east = DVec3::new(-lon.sin(), lon.cos(), 0.0);
    let north = zenith.cross(east);
    let (h, p) = (pose.heading.to_radians(), pose.pitch.to_radians());
    let level = north * h.cos() + east * h.sin();
    let forward = (level * p.cos() + zenith * p.sin()).normalize();
    let right = forward.cross(zenith).normalize();
    let up = right.cross(forward).normalize();
    Camera {
        eye,
        forward,
        up,
        right,
        zenith,
        height: pose.height,
    }
}

fn view_of(cam: &Camera) -> ViewState {
    ViewState::perspective(
        cam.eye,
        cam.forward,
        cam.up,
        DVec2::new(SCREEN.0, SCREEN.1),
        FOVY_DEG.to_radians(),
    )
}

/// A session over the relief: the server and the pump that draws for it.
struct Session {
    server: Server,
    stream: tuile_core::protocol::InProcessStream,
    pump: ContentPump,
    clock: Arc<FrameClock>,
}

fn session() -> Session {
    session_of(None)
}

/// The census's session over ground whose source declares how finely its
/// data is sampled — `Some(metres)` — so its tiles are read denser than
/// they are declared and cut to each tile's own error. A source that
/// declares nothing is read and laid as it always was, and that is the
/// `None` this file's other tests take.
fn session_of(sample_spacing_m: Option<f64>) -> Session {
    let mut source = HeightfieldSource::new(Alps, 16);
    source.outside = Outside::Ellipsoid;
    if let Some(spacing) = sample_spacing_m {
        source.tile_steps = TileSteps::new(76, Vec::new(), Some(spacing)).expect("a declaration");
    }
    let layer = source.layer();
    let (tree, loader, _) = tuile_planetary::globe(
        Relief(source),
        OnePicture,
        layer,
        tuile_planetary::GlobeOptions::default(),
    );
    let clock = Arc::new(FrameClock::default());
    let loader: Arc<dyn tuile_core::source::TileLoader> = Arc::new(Late {
        inner: loader,
        clock: Arc::clone(&clock),
        hold: HOLD,
    });
    let (stream, server) = in_process_with(
        tree,
        loader,
        Config::interactive_globe(),
        BudgetConfig::interactive(Bytes::mib(1024)),
    )
    .expect("a valid budget");
    // The session's time is the frames': a load withheld for frames is late
    // by those frames, never by how long a software renderer took to draw
    // them — on the wall clock, half a second of frames outlasts the
    // budget's load timeout, and every withheld load would time out.
    let frames = Arc::clone(&clock);
    let server = server.with_clock(Arc::new(move || {
        Micros(frames.now() * 1_000_000 / u64::from(HZ))
    }));
    Session {
        server: Box::pin(server.run()),
        stream,
        pump: ContentPump::new(camera(FROM).eye),
        clock,
    }
}

/// One frame of the host's loop, without its picture.
fn step(s: &mut Session, gpu: &GpuContext, cam: &Camera, at: Micros) {
    s.clock.tick();
    poll(&mut s.server);
    s.pump.set_time(at);
    let deadline = s.pump.deadline(60);
    s.pump
        .advance(&mut s.stream, gpu, &[view_of(cam)], cam.eye, deadline);
    poll(&mut s.server);
}

/// The renderer the census draws with: the viewer's pipelines, one sample a
/// pixel.
fn renderer(gpu: &GpuContext) -> TileRenderer {
    TileRenderer::for_layout(
        gpu,
        TargetLayout {
            colour: TEXTURE_FORMAT,
            depth: DEPTH_FORMAT,
            samples: 1,
            direction: DepthDirection::Forward,
        },
    )
}

/// One frame drawn as the viewer draws it — the tiles that own their ground,
/// then the ancestors standing in — with nothing behind them, in the
/// diagnostic view `mode`: `WIDTH × HEIGHT` RGBA8, row by row.
fn picture(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    pump: &mut ContentPump,
    cam: &Camera,
    mode: f32,
) -> Vec<u8> {
    let make = |label, format, usage| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: WIDTH,
                height: HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let target = make(
        "census target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let depth = make(
        "census depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

    pump.rebase(&gpu.queue, cam.eye);
    let view_m =
        glam::camera::rh::view::look_to_mat4(Vec3::ZERO, cam.forward.as_vec3(), cam.up.as_vec3());
    let proj = glam::camera::rh::proj::directx::perspective(
        (FOVY_DEG as f32).to_radians(),
        WIDTH as f32 / HEIGHT as f32,
        20.0,
        40_000_000.0,
    );
    renderer.set_view(
        &gpu.queue,
        &ViewUniform {
            view_proj: (proj * view_m).to_cols_array(),
            params: [1.0, mode, 0.0, 0.0],
            ..Default::default()
        },
    );
    let (drawn, _) = pump.resolve(gpu);
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("census pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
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
        renderer.render(&mut pass, drawn.exact.into_iter(), false);
        renderer.render_fallback(&mut pass, drawn.fallback.into_iter());
    }
    let row_bytes = WIDTH * 4;
    let padded = row_bytes.div_ceil(256) * 256;
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("census readback"),
        size: u64::from(padded * HEIGHT),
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
                bytes_per_row: Some(padded),
                rows_per_image: Some(HEIGHT),
            },
        },
        wgpu::Extent3d {
            width: WIDTH,
            height: HEIGHT,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let mapped = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    mapped
        .chunks(padded as usize)
        .flat_map(|row| row[..row_bytes as usize].to_vec())
        .collect()
}

/// The direction of pixel `(col, row)`'s ray.
fn ray(cam: &Camera, col: u32, row: u32) -> DVec3 {
    let tan = (FOVY_DEG.to_radians() / 2.0).tan();
    let aspect = f64::from(WIDTH) / f64::from(HEIGHT);
    let x = ((f64::from(col) + 0.5) / f64::from(WIDTH) * 2.0 - 1.0) * tan * aspect;
    let y = (1.0 - (f64::from(row) + 0.5) / f64::from(HEIGHT) * 2.0) * tan;
    (cam.forward + cam.right * x + cam.up * y).normalize()
}

/// Whether a ray is under the horizon by a margin: it meets the ground
/// within the reach of the relief's tiles.
fn under_the_horizon(cam: &Camera, dir: DVec3) -> bool {
    let radius = 6_371_000.0f64;
    let dip = (radius / (radius + cam.height)).acos();
    dir.dot(cam.zenith) < -(dip + 1.0f64.to_radians()).sin()
}

/// The box open pixels lie in: rows first to last, then columns first to
/// last. A count alone cannot tell a line along a seam from a band at the
/// horizon or a hole in the middle of a tile, and those want different
/// fixes.
type OpenBox = ((u32, u32), (u32, u32));

/// Writes a frame to `target/test-renders/<name>.png`, which the gpu-tests
/// run collects. A box of rows and columns says where ground is missing;
/// only a picture says what it looks like, and a hole in the ground is
/// exactly the thing no number stands in for.
/// How many frames of one census are written at most.
const MOST_SAVED: usize = 4;

/// How many this run has written.
static SAVED: AtomicUsize = AtomicUsize::new(0);

fn save(pixels: &[u8], name: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-renders");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{name}.png"));
    if let Some(image) = image::RgbaImage::from_raw(WIDTH, HEIGHT, pixels.to_vec()) {
        if image.save(&path).is_ok() {
            eprintln!("census frame written to {}", path.display());
        }
    }
}

/// The pixels of `pixels` under the horizon that no ground covers, and the
/// [`OpenBox`] they lie in.
fn open_pixels(pixels: &[u8], cam: &Camera) -> (u64, Option<OpenBox>) {
    let mut open = 0;
    let mut box_of: Option<OpenBox> = None;
    for row in 0..HEIGHT {
        for col in 0..WIDTH {
            let i = ((row * WIDTH + col) * 4) as usize;
            let bare = pixels[i] < 8 && pixels[i + 1] < 8 && pixels[i + 2] < 8;
            if bare && under_the_horizon(cam, ray(cam, col, row)) {
                open += 1;
                box_of = Some(match box_of {
                    None => ((row, row), (col, col)),
                    Some(((r0, r1), (c0, c1))) => {
                        ((r0.min(row), r1.max(row)), (c0.min(col), c1.max(col)))
                    }
                });
            }
        }
    }
    (open, box_of)
}

/// What one frame drew, from the picture and from the pump.
struct Count {
    /// Pixels under the horizon no ground covers.
    open: u64,
    /// Meshes drawn, of every role.
    drawn: usize,
    /// The coarsest and finest level drawn.
    levels: Option<(u32, u32)>,
    /// Wanted tiles drawn by a coarser ancestor, and not drawn at all.
    coarser: u64,
    lost: u64,
    /// Tiles drawn whose last plan pins or splits a side: stitched.
    pinned: usize,
    /// Tiles drawn whose band is part-way through a morph.
    sliding: usize,
    /// Tiles the session's last pass refined past on a guess: content whose
    /// heights, once landed, may change what it selects
    /// (`Metrics::tiles_unsettled`).
    unsettled: u64,
}

/// Whether every wanted tile is drawn as itself.
fn settled(c: &Count) -> bool {
    c.drawn > 0 && c.coarser == 0 && c.lost == 0
}

/// Whether the ground is settled for good: every wanted tile drawn as
/// itself, and no tile the selection was refined past on a guess still to
/// land. A guessed volume becomes exact when its parent's heights land, and
/// the next pass may then refine further: ground drawn whole while such a
/// tile is pending is a selection of the moment, which the order loads land
/// in — the renderer's pace — decides.
fn at_rest(c: &Count) -> bool {
    settled(c) && c.unsettled == 0
}

/// One frame drawn and counted, its line printed: frame, open pixels, the
/// meshes drawn and their levels, the wanted tiles drawn as themselves, by
/// an ancestor, or not at all, the tiles stitched, the bands part-way
/// through a morph, and the plans fitted to a tile's rows this frame.
///
/// The session runs at `cam` — what the traversal refines for — and the
/// picture is taken from `look`: the same camera, but for the close-up.
fn frame(
    gpu: &GpuContext,
    renderer: &TileRenderer,
    s: &mut Session,
    k: u32,
    (cam, look): (&Camera, &Camera),
    label: &str,
    elapsed: &std::cell::Cell<std::time::Duration>,
) -> Count {
    let m = tuile_core::metrics::metrics();
    let started = std::time::Instant::now();
    let before = m.stitch_overflows.get();
    step(
        s,
        gpu,
        cam,
        Micros(u64::from(k) * 1_000_000 / u64::from(HZ)),
    );
    let pixels = picture(gpu, renderer, &mut s.pump, look, DIAGNOSTIC_GEOMETRY);
    let (open, where_open) = open_pixels(&pixels, look);
    let pump = &s.pump;
    let drawn = pump.drawn_tiles();
    let levels = drawn.iter().map(|t| pump.level(*t));
    let levels = levels.clone().min().zip(levels.max());
    let pinned = drawn
        .iter()
        .filter(|t| pump.prepared(**t).is_some_and(|p| !p.stitch().is_nothing()))
        .count();
    let sliding = drawn
        .iter()
        .filter(|t| pump.band_morph(**t).is_some_and(|f| f < 1.0))
        .count();
    // The frame itself, for the run's artifact, when ground both drew
    // and left a gap — the case worth looking at, and at most a handful,
    // so the artifact stays small. Before anything lands every pixel is
    // open and a picture of an empty frame says nothing.
    if open > 0 && !drawn.is_empty() && SAVED.fetch_add(1, Ordering::Relaxed) < MOST_SAVED {
        save(
            &pixels,
            &format!("census-{}-{k:03}", label.replace(' ', "-")),
        );
    }
    println!(
        "census {label} frame {k:3}: open {open:6} px, drawn {:3} at levels {levels:?}, wanted exact {} coarser {} lost {}, unsettled {}, pinned {pinned:3}, sliding {sliding:3}, overflowed {}, open in rows/cols {where_open:?}",
        drawn.len(),
        m.frame_exact.get(),
        m.frame_coarser.get(),
        m.frame_lost.get(),
        m.tiles_unsettled.get(),
        m.stitch_overflows.get() - before,
    );
    elapsed.set(elapsed.get() + started.elapsed());
    assert!(
        elapsed.get() < LIMIT,
        "the census ran past {LIMIT:?} at frame {k}"
    );
    Count {
        open,
        drawn: drawn.len(),
        levels,
        coarser: m.frame_coarser.get(),
        lost: m.frame_lost.get(),
        pinned,
        sliding,
        unsettled: m.tiles_unsettled.get(),
    }
}

/// Where two drawn tiles of different levels share a side, at the post
/// where their sides, unstitched, stand furthest apart.
#[derive(Clone, Copy, Debug)]
struct Seam {
    /// The finer tile and the coarser one, `(level, x, y)`.
    fine: (u32, u64, u64),
    coarse: (u32, u64, u64),
    /// That post of the finer tile's side, degrees.
    lon: f64,
    lat: f64,
    /// The finer side's height there, and the coarser side's beside it —
    /// the straight line between its own two posts — metres.
    fine_height: f64,
    coarse_height: f64,
    /// From the finer tile across the side to the coarser one: east and
    /// north, one of them ±1.
    across: (f64, f64),
}

impl Seam {
    /// How far the finer side stands above the coarser one, metres.
    fn gap(&self) -> f64 {
        self.fine_height - self.coarse_height
    }
}

/// Post `(gx, gy)` of level `level`'s vertex grid, the whole globe's, as
/// the source serves it (`HeightfieldSource`): degrees, and metres.
fn post(level: u32, gx: u64, gy: u64) -> (f64, f64, f64) {
    let span = 180.0 / ((1u64 << level) * (POSTS - 1)) as f64;
    let (lon, lat) = (gx as f64 * span - 180.0, gy as f64 * span - 90.0);
    (lon, lat, Alps.mean_height(lon, lat, span, span))
}

/// Of every side a tile of `tiles` shares with a coarser one, the post
/// where the two sides stand furthest apart unstitched: the finer side
/// follows the relief post by post, the coarser one runs straight between
/// its own, `2^d` of the finer's apart.
fn widest_seam(tiles: &[(u32, u64, u64)]) -> Option<Seam> {
    let steps = POSTS - 1;
    let mut widest: Option<Seam> = None;
    for &fine in tiles {
        for &coarse in tiles {
            let ((lf, xf, yf), (lc, xc, yc)) = (fine, coarse);
            if lc >= lf {
                continue;
            }
            let d = lf - lc;
            let within = |f: u64, c: u64| f >> d == c;
            // Whether the side runs north–south, its place on the finer
            // grid, and which way is across it.
            let (north_south, fixed, across) = if xf + 1 == xc << d && within(yf, yc) {
                (true, (xf + 1) * steps, (1.0, 0.0))
            } else if xf == (xc + 1) << d && within(yf, yc) {
                (true, xf * steps, (-1.0, 0.0))
            } else if yf + 1 == yc << d && within(xf, xc) {
                (false, (yf + 1) * steps, (0.0, 1.0))
            } else if yf == (yc + 1) << d && within(xf, xc) {
                (false, yf * steps, (0.0, -1.0))
            } else {
                continue;
            };
            let on = |level: u32, fixed: u64, along: u64| {
                if north_south {
                    post(level, fixed, along)
                } else {
                    post(level, along, fixed)
                }
            };
            let first = steps * if north_south { yf } else { xf };
            for along in first..=first + steps {
                let (lon, lat, fine_height) = on(lf, fixed, along);
                let (below, part) = (along >> d, along & ((1u64 << d) - 1));
                let t = part as f64 / (1u64 << d) as f64;
                let a = on(lc, fixed >> d, below).2;
                let b = on(lc, fixed >> d, below + 1).2;
                let seam = Seam {
                    fine,
                    coarse,
                    lon,
                    lat,
                    fine_height,
                    coarse_height: a + (b - a) * t,
                    across,
                };
                if widest.is_none_or(|w| seam.gap().abs() > w.gap().abs()) {
                    widest = Some(seam);
                }
            }
        }
    }
    widest
}

/// The close-up of `seam`: from over its lower side, [`CLOSE_UP_DIP_DEG`]
/// below the horizontal, across the side, at the distance where its gap
/// stands [`GAP_PIXELS`] tall on the picture — a vertical gap `g` seen
/// that steeply from `D` away spans `g · cos(dip) / D` radians. The
/// camera, and that distance in metres.
fn close_up(seam: &Seam) -> (Camera, f64) {
    let gap = seam.gap();
    let dip = CLOSE_UP_DIP_DEG.to_radians();
    let pixel = FOVY_DEG.to_radians() / f64::from(HEIGHT);
    let standoff = gap.abs() * dip.cos() / (GAP_PIXELS * pixel);
    let (lon, lat) = (seam.lon.to_radians(), seam.lat.to_radians());
    let middle = (seam.fine_height + seam.coarse_height) / 2.0;
    let at = geodetic_to_ecef(Geodetic {
        lon,
        lat,
        height: middle,
    });
    let zenith = DVec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin());
    let east = DVec3::new(-lon.sin(), lon.cos(), 0.0);
    let north = zenith.cross(east);
    // Over the lower side, for a ray to pass over it, through the gap and
    // under the higher one: the coarser side when the finer stands above.
    let lower = if gap > 0.0 { 1.0 } else { -1.0 };
    let away = (east * seam.across.0 + north * seam.across.1) * lower;
    let eye = at + (away * dip.cos() + zenith * dip.sin()) * standoff;
    let forward = (at - eye).normalize();
    let right = forward.cross(zenith).normalize();
    let up = right.cross(forward).normalize();
    let cam = Camera {
        eye,
        forward,
        up,
        right,
        zenith,
        height: middle + standoff * dip.sin(),
    };
    (cam, standoff)
}

/// **The census.** No frame of the glide, nor of the camera holding still
/// at its end, has an open pixel under the horizon once a tile has landed,
/// tiles landing late and out of order. The control is a close-up of the
/// settled ground's widest seam between two levels, in one pose: stitched
/// it opens no pixel, unstitched at least half of the [`GAP_PIXELS`] its
/// gap stands — and the pump's own state says the switch took: tiles
/// pinned stitched, none pinned nor any band morphing unstitched.
/// **The same census over ground that is cut.** A source declaring
/// half-metre samples is read denser than it declares and laid cut to each
/// tile's own error, so a tile over ground that barely bends keeps its
/// border and little else. That is the case a person reports as thin dark
/// lines along tile borders over flat water at a grazing angle, and a dark
/// line is ground that did not draw. No frame of the glide may open a
/// pixel, on cut ground as on whole.
#[test]
#[ignore = "slow: gpu: the census over cut ground, minutes under lavapipe"]
fn census_of_a_glide_over_relief_cut_to_its_error() {
    let Some(gpu) = gpu() else { return };
    let renderer = renderer(&gpu);
    let mut s = session_of(Some(0.5));
    let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
    let mut open = Vec::new();
    let mut landed = false;
    for k in 0..FRAMES + SETTLE_FRAMES {
        let pose = along((f64::from(k) / f64::from(FRAMES - 1)).min(1.0));
        // Its own labels: the whole-ground census runs in the same log,
        // and two sets of lines under one name cannot be read apart.
        let label = if k < FRAMES { "cut glide" } else { "cut still" };
        let cam = camera(pose);
        let n = frame(&gpu, &renderer, &mut s, k, (&cam, &cam), label, &elapsed);
        landed |= n.drawn > 0;
        if landed && n.open > 0 {
            open.push((k, n.open));
        }
        if k >= FRAMES && at_rest(&n) {
            break;
        }
    }
    assert!(landed, "the census over cut ground drew no frame");
    assert!(
        open.is_empty(),
        "cut ground, frames with it open (frame, pixels): {open:?}"
    );
}

#[test]
#[ignore = "slow: gpu: a census of a glide over relief, minutes under lavapipe"]
fn census_of_a_glide_over_relief() {
    let Some(gpu) = gpu() else { return };
    let renderer = renderer(&gpu);
    let mut s = session();
    let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
    let mut open = Vec::new();
    let mut landed = false;
    let last = camera(TO);
    let mut next = 0;
    let mut stopped = None;
    for k in 0..FRAMES + SETTLE_FRAMES {
        next = k + 1;
        let pose = along((f64::from(k) / f64::from(FRAMES - 1)).min(1.0));
        let label = if k < FRAMES { "glide" } else { "still" };
        let cam = camera(pose);
        let n = frame(&gpu, &renderer, &mut s, k, (&cam, &cam), label, &elapsed);
        landed |= n.drawn > 0;
        if landed && n.open > 0 {
            open.push((k, n.open));
        }
        let rest = k >= FRAMES && at_rest(&n);
        stopped = Some(n);
        if rest {
            break;
        }
    }
    let stopped = stopped.expect("the census drew no frame");
    assert!(
        at_rest(&stopped),
        "the still phase ran its {SETTLE_FRAMES} frames without coming to rest: {} wanted tiles drawn by an ancestor, {} drawn by nothing, {} tiles refined past on a guess whose heights had not landed",
        stopped.coarser,
        stopped.lost,
        stopped.unsettled
    );
    assert!(
        open.is_empty(),
        "frames with ground open (frame, pixels): {open:?}"
    );

    // The close-up, of the ground just settled: the session stays at the
    // glide's end, the picture comes close to a seam of it.
    let tiles: Vec<(u32, u64, u64)> = s
        .pump
        .drawn_tiles()
        .iter()
        .map(|t| t.terrain_coord())
        .collect();
    let seam = widest_seam(&tiles).expect("the settled ground has no side between two levels");
    let (near, standoff) = close_up(&seam);
    println!(
        "census close-up: level {:?} beside level {:?} at ({:.5}°, {:.5}°), the finer side {:+.1} m from the coarser; seen from {standoff:.0} m, {CLOSE_UP_DIP_DEG}° down, that gap is {GAP_PIXELS} px tall",
        seam.fine,
        seam.coarse,
        seam.lon,
        seam.lat,
        seam.gap(),
    );
    assert!(
        standoff >= CLOSE_UP_MIN_STANDOFF,
        "the widest seam of the settled ground, {:.1} m, is seen {GAP_PIXELS} px tall only from {standoff:.1} m",
        seam.gap()
    );
    let stitched: Vec<Count> = (0..CLOSE_UP_FRAMES)
        .map(|i| {
            let k = next + i;
            frame(
                &gpu,
                &renderer,
                &mut s,
                k,
                (&last, &near),
                "close-up stitched",
                &elapsed,
            )
        })
        .collect();
    s.pump.set_stitching(None);
    let unstitched: Vec<Count> = (0..CLOSE_UP_FRAMES)
        .map(|i| {
            let k = next + CLOSE_UP_FRAMES + i;
            frame(
                &gpu,
                &renderer,
                &mut s,
                k,
                (&last, &near),
                "close-up unstitched",
                &elapsed,
            )
        })
        .collect();
    assert!(
        stitched.iter().chain(&unstitched).all(settled),
        "the close-up is not of settled ground: tiles drawn by ancestors stand in over any seam"
    );
    assert!(
        stitched
            .iter()
            .chain(&unstitched)
            .all(|c| c.levels.is_some_and(|(lo, hi)| hi > lo)),
        "the close-up draws tiles of one level only"
    );
    for c in &stitched {
        assert_eq!(
            c.open, 0,
            "the close-up opens {} px stitched ({} tiles pinned)",
            c.open, c.pinned
        );
        assert!(c.pinned > 0, "the close-up's stitched frames pin no tile");
    }
    assert!(
        stitched.iter().any(|c| c.sliding > 0),
        "no band of the stitched close-up is part-way through a morph"
    );
    // Half the gap's height: the column through the widest post alone
    // holds it whole, give or take a pixel's rasterisation either end.
    let floor = (GAP_PIXELS / 2.0) as u64;
    for c in &unstitched {
        assert!(
            c.open >= floor,
            "the close-up opens {} px unstitched, under the {floor} px half its widest gap stands ({} tiles still pinned, {} bands morphing)",
            c.open,
            c.pinned,
            c.sliding
        );
        assert_eq!(
            (c.pinned, c.sliding),
            (0, 0),
            "stitching is off, yet tiles are pinned or bands morph"
        );
    }
}

/// **The departure view paints the cut's departure from the body, and
/// paints ground that does not depart grey** — the instrument the person
/// is handed (`examples/departure`), drawn over the very ground the census
/// above counts its open pixels on.
///
/// It writes the frame, because a ramp is read and not counted: the
/// figures here say that both signs are on screen and that the grey is
/// grey, and the picture says whether it can be read at all.
#[test]
#[ignore = "slow: gpu: a picture of the departure view, minutes under lavapipe"]
fn the_departure_view_paints_the_cut_against_the_body() {
    let Some(gpu) = gpu() else { return };
    let renderer = renderer(&gpu);
    let mut s = session_of(Some(0.5));
    let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
    let cam = camera(FROM);
    // Let the ground land and settle, as the census does.
    for k in 0..FRAMES {
        let n = frame(
            &gpu,
            &renderer,
            &mut s,
            k,
            (&cam, &cam),
            "departure",
            &elapsed,
        );
        if k > HOLD as u32 + 8 && at_rest(&n) {
            break;
        }
    }
    let pixels = picture(
        &gpu,
        &renderer,
        &mut s.pump,
        &cam,
        tuile_wgpu::VIEW_DEPARTURE as f32,
    );
    save(&pixels, "departure-view");
    // What the ramp puts on screen, counted by hue rather than by value:
    // under the ground is blue (blue the largest channel), over it is red,
    // and on it is grey (the three within a few counts of each other).
    let (mut under, mut over, mut on_it, mut ground) = (0u64, 0u64, 0u64, 0u64);
    for p in pixels.as_chunks::<4>().0 {
        let (r, g, b, a) = (p[0], p[1], p[2], p[3]);
        if a == 0 || (r == 0 && g == 0 && b == 0) {
            continue;
        }
        ground += 1;
        let span = r.max(g).max(b) - r.min(g).min(b);
        if span <= 12 {
            on_it += 1;
        } else if b > r {
            under += 1;
        } else if r > b {
            over += 1;
        }
    }
    println!(
        "departure view: {ground} px of ground — {on_it} on the body, \
         {under} under it, {over} over it"
    );
    assert!(ground > 0, "the departure view drew no ground at all");
    // A flat facet passes under the curve through its own corners, so what
    // this view shows is the sag, and the sag is one-signed: far ground,
    // drawn by coarse facets, reads under. It must be a real share of the
    // picture or the view is not measuring the cut at all.
    assert!(
        under * 4 > ground,
        "the cut's sag is all but absent: {under} of {ground} px under the mesh's ground"
    );
    // And near ground, at a level where a facet is a cell of the grid,
    // must read as on it — otherwise the floor is under what f32 resolves
    // at the body's radius and the view is shading its own noise.
    assert!(
        on_it * 10 > ground,
        "no ground reads as on the mesh's own: {on_it} of {ground} px"
    );
    // Over is the stitch and the saddles, never the bulk: a view that
    // reads mostly over would mean the sign is upside down.
    assert!(
        over * 4 < ground,
        "most of the picture reads over the mesh's ground: {over} of {ground} px"
    );
}
