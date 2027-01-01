// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! GPU in the loop: put two tiles of different detail side by side and look at
//! the line where they meet.
//!
//! # Why this exists
//!
//! A hairline grid along tile boundaries survived three fixes in a row —
//! chained coverage edges, an outward reach on the outer ones, a half-texel
//! inset — every one of them reasoned out from the code and none of them
//! measured. Each shipped, and each was reported back from a screenshot.
//!
//! The measurement they were missing is this one. Two neighbouring tiles at
//! different levels genuinely do not meet: the coarser one's edge is a chord
//! across a span the finer one crosses in several, so the two curves part
//! company between their shared endpoints, and the gap is visible from a camera
//! the moment nothing closes it. Nothing is hung under an edge: the stitch
//! (`tuile_core::stitch`) closes it, and `docs/explorations/seams-without-skirts.md`
//! says how.
//!
//! The test renders the same pair twice, bare and unstitched, then as the
//! engine draws it, and asserts **both** directions:
//!
//! - bare, the seam is there — otherwise the fixture is not reproducing the
//!   defect and the test guards nothing;
//! - as drawn, it is gone.
//!
//! Which makes it self-validating: it cannot pass by testing nothing.
//!
//! # The gate
//!
//! A machine without a usable adapter skips, with a printed reason. Set
//! `TUILE_REQUIRE_GPU=1` to turn that skip into a failure, which is what CI
//! should do wherever a GPU is expected.

use super::support;

use glam::{DVec3, Vec3};

use support::{exact, exacts, fallback, gpu, mesh, Scripted};
use tuile_core::budget::{FrameDeadline, Micros};
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_core::source::TileId;
use tuile_terrain::{
    to_decoded, to_ground, upsample, GeoRect, GeographicTilingScheme, Header, QuantizedMesh,
    TileCoord,
};
use tuile_wgpu::{
    prepare, ContentPump, GpuContext, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES,
    TEXTURE_FORMAT,
};

/// Frame size. Larger than the other GPU tests: a seam is one or two pixels
/// wide, and at 256 the whole defect can hide between two samples.
const SIZE: u32 = 512;

fn rect_of(tile: TileId) -> GeoRect {
    let (z, x, y) = tile.terrain_coord();
    GeographicTilingScheme::default().tile_rect(TileCoord::new(z, x, y))
}

/// A tile tessellated `steps × steps` across, flat at sea level.
///
/// Flat on purpose. The gap under test is not caused by relief — it is the
/// difference between one chord and several across a curved surface, so a
/// perfectly smooth ellipsoid produces it in full. Relief would only add noise
/// to a measurement that is already unambiguous.
fn grid_mesh(rect: &GeoRect, steps: usize) -> QuantizedMesh {
    let (lon, lat) = rect.center();
    let c = geodetic_to_ecef(Geodetic {
        lon,
        lat,
        height: 0.0,
    });
    let n = steps + 1;
    let mut u = Vec::with_capacity(n * n);
    let mut v = Vec::with_capacity(n * n);
    for row in 0..n {
        for col in 0..n {
            u.push(col as f64 / steps as f64);
            v.push(row as f64 / steps as f64);
        }
    }
    let mut indices = Vec::with_capacity(steps * steps * 6);
    for row in 0..steps {
        for col in 0..steps {
            let i = (row * n + col) as u32;
            let (a, b, cc, d) = (i, i + 1, i + n as u32, i + n as u32 + 1);
            indices.extend_from_slice(&[a, b, cc, cc, b, d]);
        }
    }
    let at = |col: usize, row: usize| (row * n + col) as u32;
    QuantizedMesh {
        header: Header {
            center: [c.x, c.y, c.z],
            min_height: 0.0,
            max_height: 0.0,
            bounding_sphere_center: [c.x, c.y, c.z],
            bounding_sphere_radius: 1.0e6,
            horizon_occlusion: [0.0; 3],
        },
        u,
        v,
        height: vec![0.0; n * n],
        indices,
        normals: None,
        // Deliberately listed back to front. This is what the wire delivers —
        // the format promises no order — and stitching a wall out of an
        // unsorted list is what made the first attempt at skirts draw smears.
        edges: [
            (0..n).rev().map(|row| at(0, row)).collect(),
            (0..n).rev().map(|col| at(col, 0)).collect(),
            (0..n).rev().map(|row| at(n - 1, row)).collect(),
            (0..n).rev().map(|col| at(col, n - 1)).collect(),
        ],
        metadata_available: None,
        watermask: None,
        cut: 0,
    }
}

/// Tile `tile` as a grid of `steps` chords a side, as the engine makes
/// ground of it: its surface, nothing hung under it.
fn content_for(tile: TileId, steps: usize) -> DecodedTileContent {
    let rect = rect_of(tile);
    to_ground(&grid_mesh(&rect, steps), &rect)
}

fn on_the_ground(rect: &GeoRect, u: f64, v: f64) -> DVec3 {
    geodetic_to_ecef(Geodetic {
        lon: rect.west + u * rect.width(),
        lat: rect.south + v * rect.height(),
        height: 0.0,
    })
}

/// Renders the pair and returns how many pixels of the frame show the void
/// behind the ground.
///
/// The clear colour is the marker. Both tiles are untextured, so they sample the
/// white 1×1 and come out bright; anything that is *not* bright is a place where
/// neither tile put a fragment, which is precisely the question.
fn holes_through_the_ground(
    gpu: &GpuContext,
    pump: &mut ContentPump,
    eye: DVec3,
    look_at: DVec3,
) -> u64 {
    // The real picture, counting the clear colour.
    render_and_count(
        gpu,
        pump,
        eye,
        look_at,
        DIAGNOSTIC_OFF,
        &mut |px| px[0] < 8 && px[1] < 8 && px[2] < 8,
        None,
    )
}

/// The real picture.
const DIAGNOSTIC_OFF: f32 = 0.0;
/// Magenta wherever no imagery layer reached the fragment. See `shader.wgsl`.
const DIAGNOSTIC_COVERAGE: f32 = 2.0;

/// Renders in the coverage view and counts the fragments painted magenta —
/// those no imagery layer claimed at all.
fn magenta_in_the_coverage_view(
    gpu: &GpuContext,
    pump: &mut ContentPump,
    eye: DVec3,
    look_at: DVec3,
) -> u64 {
    // The shell, prepared exactly as the viewer prepares it, and rebased on the
    // eye like everything else.
    let shell = prepare(
        gpu,
        &tuile_terrain::globe_shell([0.09, 0.15, 0.24, 1.0]),
        DVec3::ZERO,
    );
    shell.rebase(&gpu.queue, eye);
    // Magenta is `(1, 0, 1)`; covered ground is green or blue, both of which
    // have far more green than red. Resolving four samples can only dilute it,
    // so the test is "leaning towards magenta", not "exactly magenta".
    render_and_count(
        gpu,
        pump,
        eye,
        look_at,
        DIAGNOSTIC_COVERAGE,
        &mut |px| i32::from(px[0]) > i32::from(px[1]) + 40 && px[2] > 100,
        Some(&shell),
    )
}

fn render_and_count(
    gpu: &GpuContext,
    pump: &mut ContentPump,
    eye: DVec3,
    look_at: DVec3,
    mode: f32,
    counts: &mut dyn FnMut([u8; 4]) -> bool,
    backdrop: Option<&tuile_wgpu::PreparedTile>,
) -> u64 {
    let data = render(gpu, pump, eye, look_at, mode, backdrop);
    // The middle of the frame only, where the seam is aimed. The edges are
    // where the two tiles run out and the true void begins; counting those
    // would measure the framing rather than the join.
    let (lo, hi) = (SIZE * 3 / 8, SIZE * 5 / 8);
    let mut holes = 0u64;
    for row in lo..hi {
        for col in lo..hi {
            let i = ((row * SIZE + col) * 4) as usize;
            if counts([data[i], data[i + 1], data[i + 2], data[i + 3]]) {
                holes += 1;
            }
        }
    }
    holes
}

/// One frame of what `pump` draws, seen from `eye` towards `look_at` in the
/// diagnostic view `mode`, with `backdrop` behind it: `SIZE × SIZE` RGBA8,
/// row by row.
fn render(
    gpu: &GpuContext,
    pump: &mut ContentPump,
    eye: DVec3,
    look_at: DVec3,
    mode: f32,
    backdrop: Option<&tuile_wgpu::PreparedTile>,
) -> Vec<u8> {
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
    // Multisampled, because the session is: the tile pipeline is built for
    // `SAMPLES` and a single-sample pass will not accept it. It also matters to
    // what is being measured — a gap narrower than a pixel survives as partial
    // coverage rather than vanishing, which is exactly how it reaches the eye.
    let msaa = make(
        "seam msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let msaa_view = msaa.create_view(&wgpu::TextureViewDescriptor::default());
    let target = make(
        "seam target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let depth = make(
        "seam depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    pump.rebase(&gpu.queue, eye);

    // Rebased: the eye is the origin of render space, so the target is where it
    // sits relative to the eye.
    let forward = (look_at - eye).normalize();
    // Local up, unless the view is straight down — where it is anti-parallel to
    // the forward direction and `look_to_rh` degenerates to a matrix of NaN,
    // rendering an empty frame that a test would happily read as "no defect".
    let local_up = eye.normalize();
    let up = if local_up.cross(forward).length() > 1.0e-6 {
        local_up
    } else {
        DVec3::Z.cross(forward).normalize_or(DVec3::X)
    };
    let view_m = glam::camera::rh::view::look_to_mat4(Vec3::ZERO, forward.as_vec3(), up.as_vec3());
    let proj =
        glam::camera::rh::proj::directx::perspective(60f32.to_radians(), 1.0, 100.0, 40_000_000.0);
    renderer.set_view(
        &gpu.queue,
        &ViewUniform {
            view_proj: (proj * view_m).to_cols_array(),
            // Ambient only, and no atmosphere: this test is about whether a
            // fragment exists, not what colour it ended up.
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
            label: Some("seam pass"),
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
                    // Cleared to 0, and never read back: the mark says "a
                    // surface that owns this ground drew here", which is only
                    // true within one frame.
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // The backstop the session draws first: a whole-planet shell, carrying
        // no imagery of its own, behind everything. Leaving it out of the
        // fixture would hide the very thing that shows through a seam.
        if let Some(shell) = backdrop {
            renderer.render_background(&mut pass, std::iter::once(shell));
        }
        // A fallback ancestor is backdrop, not geometry: it stands in for ground
        // that is not its own and must never win a pixel from a surface that
        // owns it. See `tuile_wgpu::Drawn`.
        renderer.render(&mut pass, drawn.exact.into_iter(), false);
        renderer.render_fallback(&mut pass, drawn.fallback.into_iter());
    }

    let bytes = (SIZE * SIZE * 4) as u64;
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("seam readback"),
        size: bytes,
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
    let data = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    data
}

/// The same pair of different-detail tiles, but asked the question the coverage
/// view asks: is any fragment reached by no imagery layer at all?
fn magenta_at_a_lod_boundary(gpu: &GpuContext, stitched: bool) -> u64 {
    let coarse = TileId::from_terrain(4, 17, 10);
    let fine = TileId::from_terrain(5, 33, 21);
    let mut stream = Scripted::new([
        support::select(exacts(&[coarse, fine]), 1),
        mesh(coarse, 1, textured(coarse, 2)),
        mesh(fine, 1, textured(fine, 8)),
    ]);
    let seam = on_the_ground(&rect_of(fine), 1.0, 0.5);
    let up = seam.normalize();
    let east = DVec3::Z.cross(up).normalize();
    let eye = seam + up * 60_000.0 + east * 60_000.0;
    let mut pump = ContentPump::new(eye);
    pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    magenta_in_the_coverage_view(gpu, &mut pump, eye, seam)
}

/// A tile carrying one imagery layer over the whole of itself, as draped ground
/// does — so a fragment with no layer means a fragment that is not this tile.
fn textured(tile: TileId, steps: usize) -> DecodedTileContent {
    let mut c = content_for(tile, steps);
    for mesh in &mut c.meshes {
        mesh.material.base_color_texture = None;
    }
    c.imagery = vec![whole_tile_layer()];
    c
}

/// **A change of detail level leaves no fragment without imagery either.**
///
/// The pair that genuinely does not meet, asked the coverage question with the
/// shell behind it — which is the exact combination a camera sees: a crack, and
/// underneath it a backstop that carries no imagery of its own.
#[test]
fn a_lod_boundary_leaves_no_fragment_without_imagery() {
    let Some(gpu) = gpu() else { return };

    let bare = magenta_at_a_lod_boundary(&gpu, false);
    assert!(
        bare > 0,
        "the fixture shows no bare fragment even unstitched, so it is not \
         reproducing the defect it is meant to guard"
    );

    let stitched = magenta_at_a_lod_boundary(&gpu, true);
    assert_eq!(
        stitched, 0,
        "{stitched} fragments at the change of level were reached by no imagery \
         layer ({bare} unstitched) — the backstop is showing through"
    );
}

/// Sets the pair up and renders it, stitched or not.
fn holes_at_a_lod_boundary(gpu: &GpuContext, stitched: bool) -> u64 {
    // A level-4 tile and the level-5 tile immediately west of its west edge:
    // the finer one crosses in several chords what the coarser one spans in
    // one, so their shared edge is two different curves between the same two
    // endpoints.
    let coarse = TileId::from_terrain(4, 17, 10);
    let fine = TileId::from_terrain(5, 33, 21);

    let mut stream = Scripted::new([
        support::select(exacts(&[coarse, fine]), 1),
        mesh(coarse, 1, content_for(coarse, 2)),
        mesh(fine, 1, content_for(fine, 8)),
    ]);

    // The middle of the edge the two actually share — which is the middle of
    // the *fine* tile's east edge, not of the coarse tile's west one. Those
    // differ: the fine tile spans half the coarse tile's latitude, so aiming at
    // the coarse tile's midpoint puts the camera on a corner where four tiles
    // meet and two of them are not in the fixture.
    let seam = on_the_ground(&rect_of(fine), 1.0, 0.5);

    // Obliquely, from over the coarse tile, at about forty-five degrees.
    //
    // Straight down would see nothing however wide the gap: the two edges lie
    // in the same meridian plane, so what separates them projects to zero width
    // from directly overhead. It takes an angle for the line of sight to pass
    // the lower edge and continue *under* the higher one, and that is also the
    // only way anyone has ever seen this on screen.
    let up = seam.normalize();
    let east = DVec3::Z.cross(up).normalize();
    const STANDOFF: f64 = 60_000.0;
    let eye = seam + up * STANDOFF + east * STANDOFF;

    let mut pump = ContentPump::new(eye);
    // At once: one frame is drawn, and it is the one looked at.
    pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    holes_through_the_ground(gpu, &mut pump, eye, seam)
}

/// One flat imagery layer covering a whole tile, edge to edge.
fn whole_tile_layer() -> tuile_core::raster::ImageryLayer {
    tuile_core::raster::ImageryLayer {
        source: 0,
        coord: tuile_core::raster::ImageryCoord {
            level: 0,
            x: 0,
            y: 0,
        },
        texture: std::sync::Arc::new(tuile_core::content::DecodedTexture::from_rgba8(
            2,
            2,
            [[200u8, 200, 200, 255]; 4].concat(),
        )),
        coverage: [0.0, 0.0, 1.0, 1.0],
        translation: [0.0, 0.0],
        scale: [1.0, 1.0],
    }
}

/// Renders two *same-level* neighbours in the coverage view and counts the
/// fragments no imagery layer reached.
fn uncovered_fragments_along_a_shared_edge(gpu: &GpuContext) -> u64 {
    // Same level on both sides, so there is no crack to find and nothing to
    // blame on geometry: whatever comes back uncovered is the texturing.
    let west = TileId::from_terrain(4, 16, 10);
    let east = TileId::from_terrain(4, 17, 10);

    let content = |tile| {
        let rect = rect_of(tile);
        let mut c = to_ground(&grid_mesh(&rect, 8), &rect);
        for mesh in &mut c.meshes {
            mesh.material.base_color_texture = None;
        }
        c.imagery = vec![whole_tile_layer()];
        c
    };

    let mut stream = Scripted::new([
        support::select(exacts(&[west, east]), 1),
        mesh(west, 1, content(west)),
        mesh(east, 1, content(east)),
    ]);

    // Straight down on the middle of the edge they share, high enough that the
    // pair fills the frame from side to side.
    let seam = on_the_ground(&rect_of(east), 0.0, 0.5);
    let eye = seam + seam.normalize() * 120_000.0;
    let mut pump = ContentPump::new(eye);
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    magenta_in_the_coverage_view(gpu, &mut pump, eye, seam)
}

/// **No fragment of the ground is left without imagery, least of all at an edge.**
///
/// The coverage view paints magenta wherever every layer's mask answered zero,
/// so this counts the defect directly rather than inferring it from a colour.
///
/// The cause it guards against is subtle and cost three wrong fixes. A
/// multisampled pixel straddling a tile's edge is only partly covered, but its
/// shader inputs are interpolated at the pixel *centre* — which lies outside the
/// triangle. The uv is extrapolated past the tile, every `step` mask answers
/// zero together, and the ground falls through to its base colour: a bright
/// dashed hairline along every boundary. `blend_layer` clamps the uv to the
/// tile's own square before it masks, so the extrapolation lands on the edge.
/// Straight down at a level-4 pair the overshoot is small enough for the
/// coverage's own reach to hide it; `flat_ground_shows_no_hairline_between_neighbours`
/// is the oblique, close view where it is not.
#[test]
fn no_fragment_of_the_ground_is_left_without_imagery() {
    let Some(gpu) = gpu() else { return };

    let uncovered = uncovered_fragments_along_a_shared_edge(&gpu);
    assert_eq!(
        uncovered, 0,
        "{uncovered} fragments on the join between two tiles were reached by no \
         imagery layer at all, and drew the bare base colour"
    );
}

/// **Two tiles of different detail leave no gap where they meet.**
///
/// Asserts in both directions, so the test cannot pass by testing nothing: the
/// gap must be there when the tiles are bare and unstitched, and gone as the
/// engine draws them — stitched, nothing hung under them.
#[test]
fn a_lod_boundary_shows_no_seam() {
    let Some(gpu) = gpu() else { return };

    let bare = holes_at_a_lod_boundary(&gpu, false);
    assert!(
        bare > 0,
        "the fixture no longer opens a seam unstitched, so it no longer \
         guards against one — the two tiles must actually disagree about the \
         edge they share"
    );

    let drawn = holes_at_a_lod_boundary(&gpu, true);
    assert_eq!(
        drawn, 0,
        "{drawn} pixels of void through the ground at the boundary between \
         two levels ({bare} unstitched)"
    );
}

/// Tiles cut from two terrain tiles, drawn where they meet: `as_built` the
/// way the engine builds them (`to_ground`), or straight from the mesh.
fn holes_between_cut_tiles(gpu: &GpuContext, as_built: bool, stitched: bool) -> u64 {
    // Two terrain tiles of level 4 side by side, the western one measured
    // finely and the eastern in three chords: along the meridian they share,
    // the eastern surface runs kilometres under the western one — most of
    // all a sixth of the way up, the middle of its first chord, which the
    // camera looks at. (Not at the middle of the edge: cutting the eastern
    // tile in two puts a vertex there, at its true height, and closes it.) Neither is
    // drawn as itself — the west as its level-6 descendants along that line,
    // the east as its level-5 children — so every tile in the frame is cut
    // from an ancestor's terrain.
    let (west, east) = (TileCoord::new(4, 16, 10), TileCoord::new(4, 17, 10));
    let scheme = GeographicTilingScheme::default();
    let source = |of: TileCoord, steps: usize| grid_mesh(&scheme.tile_rect(of), steps);
    let (west_mesh, east_mesh) = (source(west, 16), source(east, 3));

    let mut tiles: Vec<(TileId, DecodedTileContent)> = Vec::new();
    let mut cut = |mesh: &QuantizedMesh, from: TileCoord, to: TileCoord| {
        let cut = upsample(mesh, from, to).expect("covers");
        let rect = scheme.tile_rect(to);
        let content = if as_built {
            to_ground(&cut, &rect)
        } else {
            to_decoded(&cut, &rect, 0.0)
        };
        tiles.push((TileId::from_terrain(to.level, to.x, to.y), content));
    };
    for row in 0..4 {
        cut(
            &west_mesh,
            west,
            TileCoord::new(6, 4 * west.x + 3, 4 * west.y + row),
        );
    }
    for row in 0..2 {
        cut(
            &east_mesh,
            east,
            TileCoord::new(5, 2 * east.x, 2 * east.y + row),
        );
    }

    let ids: Vec<TileId> = tiles.iter().map(|t| t.0).collect();
    let mut messages = Vec::from([support::select(exacts(&ids), 1)]);
    for (tile, content) in tiles {
        messages.push(mesh(tile, 1, content));
    }
    let mut stream = Scripted::new(messages);

    // Over the lower side, obliquely: a step is looked into from there.
    let seam = on_the_ground(&scheme.tile_rect(east), 0.0, 1.0 / 6.0);
    let up = seam.normalize();
    let east_of = DVec3::Z.cross(up).normalize();
    const STANDOFF: f64 = 60_000.0;
    let eye = seam + up * STANDOFF + east_of * STANDOFF;

    let mut pump = ContentPump::new(eye);
    pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    holes_through_the_ground(gpu, &mut pump, eye, seam)
}

/// **Tiles cut from an ancestor's terrain leave no gap either.**
///
/// The boundary above is between two tiles drawn from their own data. Most of
/// what a camera sees is not that: past the level a source stops at, every
/// tile is cut from an ancestor, and a cut tile used to carry no edge list.
/// Where two of them met across a line of the source's own grid, the void
/// showed through.
#[test]
fn tiles_cut_from_two_terrain_tiles_show_no_seam() {
    let Some(gpu) = gpu() else { return };

    let bare = holes_between_cut_tiles(&gpu, false, false);
    assert!(
        bare > 0,
        "the fixture opens no seam between its cut tiles unstitched, so it \
         guards against nothing"
    );

    let built = holes_between_cut_tiles(&gpu, true, true);
    assert_eq!(
        built, 0,
        "{built} pixels of void between tiles cut from two terrain tiles, as \
         drawn ({bare} unstitched)"
    );
}

/// **Stitched, two tiles of different detail meet with nothing hung between
/// them.**
///
/// The same two fixtures, straight from their meshes, put on one line by the
/// vertex stage (`tuile_core::stitch`, applied in `shader.wgsl`): the void
/// that shows through both unstitched — the two tests above hold that it
/// does — does not show at all.
#[test]
fn stitched_tiles_show_no_seam_with_no_skirt_at_all() {
    let Some(gpu) = gpu() else { return };

    let levels = holes_at_a_lod_boundary(&gpu, true);
    assert_eq!(
        levels,
        0,
        "{levels} pixels of void between two levels, stitched ({} unstitched)",
        holes_at_a_lod_boundary(&gpu, false)
    );
    let cut = holes_between_cut_tiles(&gpu, false, true);
    assert_eq!(
        cut,
        0,
        "{cut} pixels of void between tiles cut from two terrain tiles, stitched ({} unstitched)",
        holes_between_cut_tiles(&gpu, false, false)
    );
}

/// The scene of a change of level beside a seam: a level-5 tile, `fine`,
/// beside a level-4 tile of two chords (`coarse`), which is then replaced by
/// its children, whose source puts the ground [`RISE`] higher than `fine`'s
/// does ([`ground_of`]). Stitched, `fine` is first the finest at its east
/// edge and keeps it; beside the children, of its level and later by place,
/// the children decide and its edge has to go up to their ground.
fn a_change_of_level() -> (TileId, TileId, Vec<TileId>) {
    let coarse = TileId::from_terrain(4, 17, 10);
    let fine = TileId::from_terrain(5, 33, 21);
    let children = (0..4)
        .map(|k| TileId::from_terrain(5, 34 + k % 2, 20 + k / 2))
        .collect();
    (coarse, fine, children)
}

/// The detail each tile of [`a_change_of_level`] is built with.
fn steps_of(tile: TileId) -> usize {
    if tile.terrain_coord().0 == 4 {
        2
    } else {
        8
    }
}

/// How much higher the source of the children of [`a_change_of_level`]
/// puts the ground than `fine`'s, metres.
///
/// Two levels of a source never state the same ground, and since the finest
/// tile with a vertex at a point decides it (`tuile_core::stitch`), that
/// difference is the only thing that moves an edge of a tile beside a
/// neighbour of its level: on a perfect ellipsoid both put their shared
/// vertices at the same place, the edge does not move and the band has
/// nowhere to go. Kilometres, as a coarse chord once moved it, so that the
/// band is seen to go (the stripes are a few kilometres apart).
const RISE: f32 = 4_000.0;

/// The height every vertex of `tile` is given in [`a_change_of_level`]:
/// [`RISE`] for the children of `coarse`, sea level for the others.
fn ground_of(tile: TileId) -> f32 {
    if a_change_of_level().2.contains(&tile) {
        RISE
    } else {
        0.0
    }
}

/// [`content_for`], every vertex `height` metres above the ellipsoid.
fn content_at(tile: TileId, steps: usize, height: f32) -> DecodedTileContent {
    let rect = rect_of(tile);
    let mut grid = grid_mesh(&rect, steps);
    grid.header.min_height = height;
    grid.header.max_height = height;
    to_ground(&grid, &rect)
}

/// A tile of [`a_change_of_level`] wearing stripes across it, east to
/// west, a few kilometres apart: where a vertex of the band is drawn shows in the picture, which
/// plain ground under a fixed normal does not.
fn striped(tile: TileId) -> DecodedTileContent {
    let mut c = content_at(tile, steps_of(tile), ground_of(tile));
    for mesh in &mut c.meshes {
        mesh.material.base_color_texture = None;
    }
    // A hundred and twenty-eight stripes, a few kilometres each: the band
    // moves by more than one.
    let texels: Vec<u8> = (0..512)
        .flat_map(|k| {
            if (k % 256 / 2) % 2 == 0 {
                [60u8, 60, 60, 255]
            } else {
                [220, 220, 220, 255]
            }
        })
        .collect();
    c.imagery = vec![tuile_core::raster::ImageryLayer {
        texture: std::sync::Arc::new(tuile_core::content::DecodedTexture::from_rgba8(
            256, 2, texels,
        )),
        ..whole_tile_layer()
    }];
    c
}

/// The imagery exactly as sampled, unlit: see `shader.wgsl`.
const DIAGNOSTIC_UNLIT: f32 = 1.0;

/// Pixels two frames show in another shade.
fn differing(a: &[u8], b: &[u8]) -> usize {
    a.chunks(4)
        .zip(b.chunks(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 8))
        .count()
}

/// Pixels of the void in the middle of a frame (see [`render_and_count`]).
fn void_in(data: &[u8]) -> u64 {
    let (lo, hi) = (SIZE * 3 / 8, SIZE * 5 / 8);
    let mut holes = 0u64;
    for row in lo..hi {
        for col in lo..hi {
            let i = ((row * SIZE + col) * 4) as usize;
            holes += u64::from(data[i] < 8 && data[i + 1] < 8 && data[i + 2] < 8);
        }
    }
    holes
}

/// **A seam follows the camera, never the clock.** When what is drawn
/// beside a tile changes level, its pinned edge is on its new neighbours at
/// once, and the band behind it morphs from its old strips to its new ones
/// as a function of the eye's distance to the seam
/// (`tuile_wgpu::prepare::morphed`): the screen-space error the traversal
/// refines on, read there.
///
/// The finest tile with a vertex at a point decides it, so a tile's edge
/// moves only where a finer tile — or one of its level later by place —
/// states the ground there otherwise than it does: the step the band
/// carries here is the new neighbours' source's own ground ([`RISE`]), not
/// a chord of the coarse tile that left, which no longer moves `fine`.
///
/// The camera comes from where the change happened towards the seam, stops
/// part-way, and the GPU read-back shows the intermediate state — not the
/// end state an at-once stitch draws from the same eye — and the very same
/// pixels frames later. It moves on and reaches the end state; it goes back
/// and passes through the same states, bit for bit. The ground is closed at
/// every one of them, nothing hung under any edge.
///
/// What it does not cover: a change that comes with a still camera (a tile
/// arriving) holds its band where it starts until the eye moves; and pixels
/// are read under lavapipe, not on a device's own rasteriser.
#[test]
#[ignore = "slow: gpu: a seam stopped part-way, ~40 s in debug"]
fn a_seam_follows_the_camera_and_holds_when_it_stops() {
    let Some(gpu) = gpu() else { return };
    let (coarse, fine, children) = a_change_of_level();
    let mut now: Vec<TileId> = vec![fine];
    now.extend(&children);
    let select = |tiles: &[TileId]| support::select(exacts(tiles), 1);
    let seam = on_the_ground(&rect_of(fine), 1.0, 0.5);
    let up = seam.normalize();
    let east = DVec3::Z.cross(up).normalize();
    // From over the tile that morphs: its edge starts under its new
    // neighbours', and a step is looked into from its lower side. `toward(k)`
    // is `k` times as far from the seam, on the same line of sight.
    let start = seam + up * 60_000.0 - east * 60_000.0;
    let toward = |k: f64| seam + (start - seam) * k;
    let all = || {
        let mut messages = vec![select(&[coarse, fine])];
        for tile in [coarse, fine].iter().chain(&children) {
            messages.push(mesh(*tile, 1, striped(*tile)));
        }
        Scripted::new(messages)
    };
    // One frame as a host draws it: the origin, the pump, the picture.
    let frame = |pump: &mut ContentPump, stream: &mut Scripted, eye: DVec3| {
        pump.rebase(&gpu.queue, eye);
        pump.pump(stream, &gpu, FrameDeadline::UNBOUNDED);
        let picture = render(&gpu, pump, eye, seam, DIAGNOSTIC_UNLIT, None);
        let void = void_in(&picture);
        assert_eq!(void, 0, "the void shows at {:?}", pump.band_morph(fine));
        (picture, pump.band_morph(fine))
    };

    let mut stream = all();
    let mut pump = ContentPump::new(start);
    frame(&mut pump, &mut stream, start);
    stream.inbox.push_back(select(&now));
    let (_, at_change) = frame(&mut pump, &mut stream, start);
    assert_eq!(
        at_change,
        Some(0.0),
        "where it changed, nothing has morphed yet"
    );
    let morphing = |n: usize| {
        assert!(n <= 1, "only the tile that stays morphs; {n} did");
    };
    morphing(pump.sliding());

    // Stopped part-way: the intermediate state, held.
    let mid = toward(0.5f64.sqrt());
    let (held, m) = frame(&mut pump, &mut stream, mid);
    let m = m.expect("the tile morphs");
    assert!(m > 0.2 && m < 0.8, "part-way is {m}");
    for _ in 0..5 {
        let (again, m_again) = frame(&mut pump, &mut stream, mid);
        assert_eq!(
            m_again.map(f32::to_bits),
            Some(m.to_bits()),
            "a still camera, a still band"
        );
        assert!(again == held, "a still camera, the same pixels");
        assert_eq!(pump.sliding(), 0, "nothing moves while the camera does not");
    }
    // And it is the intermediate state, not the end one: an at-once stitch
    // of the same scene, from the same eye, draws another picture.
    let at_once = {
        let mut stream = all();
        let mut pump = ContentPump::new(start);
        pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
        frame(&mut pump, &mut stream, start);
        stream.inbox.push_back(select(&now));
        frame(&mut pump, &mut stream, start);
        frame(&mut pump, &mut stream, mid).0
    };
    let apart = differing(&held, &at_once);
    assert!(
        apart > 1_000,
        "part-way looks like the end ({apart} pixels apart)"
    );

    // On to the end, then back over the same eyes.
    let path = [0.6, 0.5, 0.45];
    let mut going = vec![(held.clone(), m)];
    for k in path {
        let (picture, m) = frame(&mut pump, &mut stream, toward(k));
        going.push((picture, m.expect("still morphing")));
    }
    assert!(
        going.windows(2).all(|w| w[1].1 >= w[0].1),
        "it only goes on"
    );
    assert_eq!(going.last().map(|g| g.1), Some(1.0), "the end state");
    for (k, (picture, m)) in [0.5, 0.6, 0.5f64.sqrt()]
        .into_iter()
        .zip(going.iter().rev().skip(1))
    {
        let (back, m_back) = frame(&mut pump, &mut stream, toward(k));
        assert_eq!(
            m_back.map(f32::to_bits),
            Some(m.to_bits()),
            "back through {m}"
        );
        assert!(back == *picture, "back through the same picture at {k}");
    }
}

/// A frame at sixty a second, in seconds: how far the host's time
/// (`ContentPump::set_time`) moves between two frames of these tests.
const A_FRAME: f64 = 1.0 / 60.0;

/// Moves the host's time `seconds` on: the clock a band beside a late tile
/// goes by. Never the real clock — a frame a software rasterizer draws
/// takes longer than the whole morph, and the host's time is what the pump
/// is told a frame is at.
fn later_by(pump: &mut ContentPump, seconds: f64) {
    let step = (seconds * 1e6).round() as u64;
    pump.set_time(Micros(pump.time().0 + step));
}

/// **A band beside a tile that came late goes by the clock.** The tile was
/// asked for before it was on the GPU — its ancestor stood in meanwhile —
/// and nothing of the scene moves when it lands: the camera stays where it
/// is. The band beside it goes to its new strips over
/// [`tuile_wgpu::LANDING_MORPH_SECONDS`] from the frame it becomes the
/// ground there, and arrives, the camera still never having moved. Closed
/// at every frame drawn.
///
/// What it does not cover: the duration itself (a tuning value), and the
/// band's place in the frames between those drawn.
#[test]
#[ignore = "slow: gpu: a band beside a late tile, ~20 s in debug"]
fn a_band_beside_a_tile_that_lands_late_goes_by_the_clock() {
    let Some(gpu) = gpu() else { return };
    let (coarse, fine, children) = a_change_of_level();
    let seam = on_the_ground(&rect_of(fine), 1.0, 0.5);
    let up = seam.normalize();
    let east = DVec3::Z.cross(up).normalize();
    let eye = seam + up * 60_000.0 - east * 60_000.0;
    let mut now: Vec<TileId> = vec![fine];
    now.extend(&children);
    let frame = |pump: &mut ContentPump, stream: &mut Scripted| {
        later_by(pump, A_FRAME);
        pump.rebase(&gpu.queue, eye);
        pump.pump(stream, &gpu, FrameDeadline::UNBOUNDED);
        let picture = render(&gpu, pump, eye, seam, DIAGNOSTIC_UNLIT, None);
        assert_eq!(
            void_in(&picture),
            0,
            "the void shows at {:?}",
            pump.band_morph(fine)
        );
        pump.band_morph(fine)
    };
    let mut stream = Scripted::new([
        support::select(exacts(&[coarse, fine]), 1),
        mesh(coarse, 1, striped(coarse)),
        mesh(fine, 1, striped(fine)),
    ]);
    let mut pump = ContentPump::new(eye);
    frame(&mut pump, &mut stream);
    // The children are asked for; the coarse tile stands in for them.
    let mut asked = exacts(&now);
    asked.push(fallback(coarse, &children));
    stream.inbox.push_back(support::select(asked, 2));
    assert_eq!(
        frame(&mut pump, &mut stream),
        None,
        "nothing changed beside it"
    );
    // They land, late; the ancestor still stands in this frame.
    for child in &children {
        stream.inbox.push_back(mesh(*child, 1, striped(*child)));
    }
    frame(&mut pump, &mut stream);
    // They are the ground there: the band sets off, by the clock.
    stream.inbox.push_back(support::select(exacts(&now), 3));
    let set_off = frame(&mut pump, &mut stream).expect("the band morphs");
    assert!(
        set_off < 1.0,
        "{set_off}: at once, a frame after it set off"
    );
    // The camera never moves; the band arrives all the same.
    later_by(&mut pump, f64::from(tuile_wgpu::LANDING_MORPH_SECONDS));
    assert_eq!(frame(&mut pump, &mut stream), None, "the band has arrived");
}

/// **A band part-way when a tile beside it lands late goes on from where it
/// is drawn.** The camera stops with the band beside one seam part-way
/// through a change of level ([`a_seam_follows_the_camera_and_holds_when_it_stops`]);
/// then the tiles across another of its sides land late and are drawn. The
/// band's new morph sets off from the strips it shows — the mix it was at,
/// `tuile_core::stitch::Strips::between`, which moves every vertex as far
/// as that mix does (its own test) — and goes on by the clock: the camera
/// still, no frame's picture of the seam in view jumps from the one before.
///
/// What it does not cover: the pixels across the frame it changes in,
/// where the tiles that land replace their ancestor's surface whole.
#[test]
#[ignore = "slow: gpu: a band part-way meets a late tile, ~30 s in debug"]
fn a_band_part_way_meets_a_late_tile_without_a_jump() {
    let Some(gpu) = gpu() else { return };
    let (coarse, fine, children) = a_change_of_level();
    // North of `fine`: its parent's northern neighbour, then its children.
    let above = TileId::from_terrain(4, 16, 11);
    let above_children: Vec<TileId> = (0..4)
        .map(|k| TileId::from_terrain(5, 32 + k % 2, 22 + k / 2))
        .collect();
    let seam = on_the_ground(&rect_of(fine), 1.0, 0.5);
    let up = seam.normalize();
    let east = DVec3::Z.cross(up).normalize();
    let start = seam + up * 60_000.0 - east * 60_000.0;
    let mid = seam + (start - seam) * 0.5f64.sqrt();
    let frame = |pump: &mut ContentPump, stream: &mut Scripted, eye: DVec3| {
        later_by(pump, A_FRAME);
        pump.rebase(&gpu.queue, eye);
        pump.pump(stream, &gpu, FrameDeadline::UNBOUNDED);
        let picture = render(&gpu, pump, eye, seam, DIAGNOSTIC_UNLIT, None);
        assert_eq!(
            void_in(&picture),
            0,
            "the void shows at {:?}",
            pump.band_morph(fine)
        );
        (picture, pump.band_morph(fine))
    };
    let tiles = |tiles: &[&[TileId]]| -> Vec<TileId> { tiles.concat() };
    let mut messages = vec![support::select(exacts(&[coarse, fine, above]), 1)];
    for tile in [coarse, fine, above].iter().chain(&children) {
        messages.push(mesh(*tile, 1, striped(*tile)));
    }
    let mut stream = Scripted::new(messages);
    let mut pump = ContentPump::new(start);
    frame(&mut pump, &mut stream, start);
    // The camera's change: the children east were on the GPU.
    let east_now = tiles(&[&[fine, above], &children]);
    stream
        .inbox
        .push_back(support::select(exacts(&east_now), 2));
    frame(&mut pump, &mut stream, start);
    let (mut last, part_way) = frame(&mut pump, &mut stream, mid);
    let part_way = part_way.expect("the band morphs");
    assert!(part_way > 0.2 && part_way < 0.8, "part-way is {part_way}");
    // From here the camera never moves. Each frame's picture against the
    // one before: the seam in view is the band's that was part-way, drawn
    // where it was at every change.
    let mut held = |pump: &mut ContentPump, stream: &mut Scripted, what: &str| {
        let (picture, m) = frame(pump, stream, mid);
        let moved = differing(&last, &picture);
        assert!(moved < 64, "{moved} pixels jumped when {what} (at {m:?})");
        last = picture;
        m
    };
    // A clock slow enough that the band is seen where it sets off: what is
    // looked at is the junction, not the clock (its own test).
    pump.set_landing_morph(60.0);
    // North, tiles asked for and not there: their parent stands in.
    let all_now = tiles(&[&[fine], &children, &above_children]);
    let mut asked = exacts(&all_now);
    asked.push(fallback(above, &above_children));
    stream.inbox.push_back(support::select(asked, 3));
    held(&mut pump, &mut stream, "the tiles north were asked for");
    for tile in &above_children {
        stream.inbox.push_back(mesh(*tile, 1, striped(*tile)));
    }
    held(&mut pump, &mut stream, "they landed");
    stream.inbox.push_back(support::select(exacts(&all_now), 4));
    let set_off = held(&mut pump, &mut stream, "they became the ground")
        .expect("the band morphs on, by the clock");
    later_by(&mut pump, 0.5);
    let later = frame(&mut pump, &mut stream, mid)
        .1
        .expect("still on its way");
    assert!(
        later > set_off,
        "{later} after {set_off}: the clock drives it"
    );
}

/// **At every factor of the morph, the band folds nothing over its seam.**
///
/// The scene of [`a_change_of_level`], on the CPU, as the vertex stage
/// draws the tile that morphs: its mesh split and pinned for the new plan,
/// each vertex moved by the old strips and the new mixed by the factor. At
/// seventeen factors from 0 to 1, the pinned edge does not move, no other
/// vertex is east of the seam's meridian (inside its neighbours), and no
/// triangle turns over: the two tiles meet on one line and cover no ground
/// twice — no surface coplanar with another, at any factor.
///
/// What it does not cover: the neighbours' own vertices (drawn at once,
/// tested above), and depth as a rasteriser resolves it.
#[test]
fn a_band_part_way_folds_nothing_over_its_seam() {
    use tuile_core::stitch;
    let (coarse, fine, children) = a_change_of_level();
    let plan_for = |tiles: &[TileId]| -> stitch::Stitch {
        let held: Vec<(TileId, DecodedTileContent)> = tiles
            .iter()
            .map(|t| (*t, content_at(*t, steps_of(*t), ground_of(*t))))
            .collect();
        let edges: Vec<stitch::Edges> = held.iter().map(|(_, c)| stitch::Edges::of(c)).collect();
        let drawn: Vec<stitch::Tile<'_>> = held
            .iter()
            .zip(&edges)
            .map(|((tile, _), edges)| {
                let (level, x, y) = tile.terrain_coord();
                stitch::Tile {
                    level,
                    x,
                    y,
                    source: level,
                    edges,
                }
            })
            .collect();
        let at = tiles
            .iter()
            .position(|t| *t == fine)
            .expect("fine is drawn");
        stitch::plan(&drawn, (2, 1), stitch::BAND).swap_remove(at)
    };
    let before = plan_for(&[coarse, fine]);
    let mut now = vec![fine];
    now.extend(&children);
    let after = plan_for(&now);
    assert!(before.sides != after.sides, "the band has somewhere to go");
    assert!(!after.pins[2].is_empty(), "the east side is pinned");
    // And how far, measured: beside the coarse tile `fine` is the finest at
    // its east edge, which stays; beside the children the edge goes to
    // their ground. A millimetre here is a band with nowhere to go, which
    // no picture of the morph can tell from one that does not morph.
    let step = |plan: &stitch::Stitch| {
        plan.sides[2]
            .iter()
            .map(|knot| Vec3::from(knot.delta).length())
            .fold(0.0f32, f32::max)
    };
    assert!(
        step(&before) < 1.0,
        "the east edge moved {} m beside the coarse tile",
        step(&before)
    );
    assert!(
        step(&after) > 0.9 * RISE,
        "the band carries {} m beside the children, not their {} m",
        step(&after),
        RISE
    );

    let content = content_for(fine, steps_of(fine));
    let origin = content.local_origin_ecef;
    let drawn = stitch::drawn_mesh(&content.meshes[0], origin, &after);
    let uvs = drawn.uvs.clone().expect("terrain has uvs");
    let east = rect_of(fine).east;
    let outward = DVec3::new(-east.sin(), east.cos(), 0.0);
    let place = |m: f32| -> Vec<DVec3> {
        drawn
            .positions
            .iter()
            .zip(&uvs)
            .map(|(p, uv)| {
                let moved = if after.is_pinned(*uv) {
                    Vec3::ZERO
                } else {
                    before
                        .offset(*uv, stitch::BAND)
                        .lerp(after.offset(*uv, stitch::BAND), m)
                };
                origin + (Vec3::from(*p) + moved).as_dvec3()
            })
            .collect()
    };
    let facing = |at: &[DVec3], tri: &[u32]| {
        let [a, b, c] = [0, 1, 2].map(|k| at[tri[k] as usize]);
        (b - a).cross(c - a).dot(a.normalize()).signum()
    };
    let unmoved: Vec<DVec3> = drawn
        .positions
        .iter()
        .map(|p| origin + Vec3::from(*p).as_dvec3())
        .collect();
    let pinned: Vec<DVec3> = after
        .pins
        .iter()
        .flatten()
        .map(|pin| origin + Vec3::from(pin.local).as_dvec3())
        .collect();
    for k in 0..=16 {
        let m = k as f32 / 16.0;
        let at = place(m);
        for (v, uv) in at.iter().zip(&uvs) {
            if after.is_pinned(*uv) {
                // The seam itself: one of the points its neighbours share,
                // bit for bit (rounded to the pins' grid, so a hair off the
                // meridian).
                assert!(
                    pinned.contains(v),
                    "a vertex of the seam off its pins at {m}"
                );
            } else {
                let past = v.dot(outward);
                assert!(past < 0.0, "a vertex {past} m inside the neighbours at {m}");
            }
        }
        for tri in drawn.indices.chunks(3) {
            assert_eq!(
                facing(&at, tri),
                facing(&unmoved, tri),
                "a triangle turned over at {m}"
            );
        }
    }
}

/// **A tile beside an ancestor standing in for its missing neighbour meets
/// it.**
///
/// The ancestor is drawn as ground, and planned with the tiles beside it.
/// Seen from both sides of the seam; bare of the stitch, the fixture opens
/// it from the lower side.
#[test]
#[ignore = "slow: gpu: a tile beside a stand in shows no seam, ~13 s on the CI runner"]
fn a_tile_beside_a_stand_in_shows_no_seam() {
    let Some(gpu) = gpu() else { return };
    let ancestor = TileId::from_terrain(4, 17, 10);
    let fine = TileId::from_terrain(5, 33, 21);
    let missing = TileId::from_terrain(5, 34, 21);
    let seam = on_the_ground(&rect_of(fine), 1.0, 0.5);
    let up = seam.normalize();
    let east = DVec3::Z.cross(up).normalize();
    let holes = |side: f64, stitched: bool| {
        let eye = seam + up * 60_000.0 + east * side * 60_000.0;
        let mut stream = Scripted::new([
            support::select(vec![exact(fine), fallback(ancestor, &[missing])], 1),
            mesh(ancestor, 1, content_for(ancestor, 2)),
            mesh(fine, 1, content_for(fine, 8)),
        ]);
        let mut pump = ContentPump::new(eye);
        pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
        pump.pump(&mut stream, &gpu, FrameDeadline::UNBOUNDED);
        holes_through_the_ground(&gpu, &mut pump, eye, seam)
    };
    let bare = holes(1.0, false);
    assert!(bare > 0, "the fixture opens no seam unstitched");
    for side in [1.0, -1.0] {
        let drawn = holes(side, true);
        assert_eq!(
            drawn, 0,
            "{drawn} pixels of void beside a stand-in, eye on side {side} ({bare} unstitched)"
        );
    }
}

/// A block of `n × n` same-level neighbours, flat at sea level, each drawn as
/// the engine draws ground (`to_ground`: its surface, nothing under it) and
/// carrying one flat imagery layer over the whole of itself; and the pixels of
/// one frame of it, looked at obliquely from a kilometre up — the view a
/// person flies at, where the hairlines were seen.
///
/// Every pixel of ground is the same colour by construction: the ground is
/// flat, its imagery is one grey, and the light is all ambient. So anything
/// else inside the block is the join between two tiles showing.
fn flat_block(gpu: &GpuContext, stitched: bool) -> (Vec<u8>, [u8; 4]) {
    const LEVEL: u32 = 15;
    const N: u64 = 5;
    // 10°E on the equator, where the heightfield example lays its relief.
    let (x0, y0) = (34_586u64, 16_382u64);
    let tiles: Vec<TileId> = (0..N * N)
        .map(|k| TileId::from_terrain(LEVEL, x0 + k % N, y0 + k / N))
        .collect();
    let mut messages = Vec::from([support::select(exacts(&tiles), 1)]);
    for &tile in &tiles {
        let rect = rect_of(tile);
        let mut c = to_ground(&grid_mesh(&rect, 16), &rect);
        for mesh in &mut c.meshes {
            mesh.material.base_color_texture = None;
        }
        // Placed as the engine places a layer over a tile it covers whole:
        // its coverage reaching past the tile's edges by `EDGE_REACH`.
        let flat = whole_tile_layer();
        let r = tuile_core::raster::GeoRect {
            west: rect.west,
            south: rect.south,
            east: rect.east,
            north: rect.north,
        };
        c.imagery = vec![tuile_core::raster::ImageryLayer::placed(
            flat.coord,
            flat.texture,
            &r,
            &r,
        )];
        messages.push(mesh(tile, 1, c));
    }
    let mut stream = Scripted::new(messages);

    // The middle of the block, seen from a kilometre over a point south of it
    // at sixty degrees under the horizon.
    let centre = rect_of(TileId::from_terrain(LEVEL, x0 + N / 2, y0 + N / 2));
    let target = on_the_ground(&centre, 0.5, 0.5);
    let up = target.normalize();
    let north = up.cross(DVec3::Z.cross(up)).normalize();
    const HEIGHT: f64 = 1_000.0;
    let eye = target - north * (HEIGHT / 60f64.to_radians().tan()) + up * HEIGHT;

    let shell = prepare(
        gpu,
        &tuile_terrain::globe_shell([0.09, 0.15, 0.24, 1.0]),
        DVec3::ZERO,
    );
    shell.rebase(&gpu.queue, eye);
    let mut pump = ContentPump::new(eye);
    pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    let pixels = render(gpu, &mut pump, eye, target, DIAGNOSTIC_OFF, Some(&shell));
    // The ground's colour: what the middle of the frame is.
    let i = ((SIZE / 2 * SIZE + SIZE / 2) * 4) as usize;
    let ground = [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]];
    (pixels, ground)
}

/// Pixels in the middle half of the frame that are not the ground's colour.
fn off_colour(pixels: &[u8], ground: [u8; 4]) -> Vec<(u32, u32, [u8; 4])> {
    let (lo, hi) = (SIZE / 4, SIZE * 3 / 4);
    let mut off = Vec::new();
    for row in lo..hi {
        for col in lo..hi {
            let i = ((row * SIZE + col) * 4) as usize;
            let px = [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]];
            if px.iter().zip(ground).any(|(a, b)| a.abs_diff(b) > 2) {
                off.push((col, row, px));
            }
        }
    }
    off
}

/// **Flat ground shows no line where two tiles of one level meet.**
///
/// The dotted grey-blue hairlines along tile edges, on flat ground, on every
/// backend: a block of same-level tiles, one colour all over, must come out
/// one colour all over — the joins included. Asked stitched, as a window
/// draws, and unstitched.
#[test]
fn flat_ground_shows_no_hairline_between_neighbours() {
    let Some(gpu) = gpu() else { return };
    let mut seen = Vec::new();
    for stitched in [true, false] {
        let (pixels, ground) = flat_block(&gpu, stitched);
        assert!(
            ground[0] > 100 && ground[0].abs_diff(ground[2]) < 4,
            "the middle of the frame is not the block's grey ({ground:?}): the \
             fixture is not looking at its ground"
        );
        // `TUILE_SEAM_PICTURES=<dir>` keeps the frame, to be looked at.
        if let Ok(dir) = std::env::var("TUILE_SEAM_PICTURES") {
            image::RgbaImage::from_raw(SIZE, SIZE, pixels.clone())
                .expect("a whole frame")
                .save(
                    std::path::Path::new(&dir).join(format!("flat-block-stitched-{stitched}.png")),
                )
                .expect("the picture is written");
        }
        let off = off_colour(&pixels, ground);
        seen.push(format!(
            "stitched {stitched}: {} pixels of flat ground are not its colour \
             {ground:?}, e.g. {:?}",
            off.len(),
            &off[..off.len().min(6)]
        ));
        if off.is_empty() {
            seen.pop();
        }
    }
    assert!(seen.is_empty(), "{seen:#?}");
}

/// **A tile whose plan has more knots than its uniform holds still meets
/// its neighbours.**
///
/// A coarse tile of two chords a side, and east of it two finer tiles of
/// 128 chords a side: its east side takes every one of their 257 vertices
/// and moves at each, more knots than the rows a tile's uniform carries.
/// Such a tile used to be drawn unstitched — no pins, no vertices gained —
/// while its neighbours were still pinned to the line they share: the seam
/// stood open. Its band is fitted to its rows instead, and its edges stay
/// on their pins. Seen from over the coarse tile, where an open seam shows.
#[test]
fn a_tile_with_more_knots_than_its_rows_still_meets_its_neighbours() {
    let Some(gpu) = gpu() else { return };
    let coarse = TileId::from_terrain(4, 16, 10);
    let south = TileId::from_terrain(5, 34, 20);
    let north = TileId::from_terrain(5, 34, 21);
    let seam = on_the_ground(&rect_of(coarse), 1.0, 0.5);
    let up = seam.normalize();
    let towards_east = DVec3::Z.cross(up).normalize();
    let eye = seam + up * 60_000.0 - towards_east * 60_000.0;
    let holes = |stitched: bool| {
        let mut stream = Scripted::new([
            support::select(exacts(&[coarse, south, north]), 1),
            mesh(coarse, 1, content_for(coarse, 2)),
            mesh(south, 1, content_for(south, 128)),
            mesh(north, 1, content_for(north, 128)),
        ]);
        let mut pump = ContentPump::new(eye);
        pump.set_stitching(stitched.then_some(tuile_wgpu::Morphing::AtOnce));
        let overflows = || tuile_core::metrics::metrics().stitch_overflows.get();
        let before = overflows();
        pump.pump(&mut stream, &gpu, FrameDeadline::UNBOUNDED);
        let overflowed = overflows() - before;
        (
            holes_through_the_ground(&gpu, &mut pump, eye, seam),
            overflowed,
        )
    };
    let (bare, _) = holes(false);
    assert!(bare > 0, "the fixture opens no seam unstitched");
    let (drawn, overflowed) = holes(true);
    assert!(
        overflowed > 0,
        "no plan had more knots than a tile's rows hold: the fixture does not overflow"
    );
    assert_eq!(
        drawn, 0,
        "{drawn} pixels of void beside a tile whose plan has more knots than its rows ({bare} unstitched)"
    );
}
