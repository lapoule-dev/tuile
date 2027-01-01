// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **The interactive renderer lights the ground smooth, and two tiles light
//! the edge they share alike.**
//!
//! The ground's normals are the shared rule's
//! (`tuile_core::smoothing::vertex_normals`): a normal a vertex, the mean of
//! the faces round it. A tile states a vertex on its edge from its own faces
//! only, so two neighbours would light their shared edge two ways — a line
//! of light along every seam. The stitch hands each point two tiles share
//! one normal, as it hands it one position.
//!
//! What is read is what the pump uploads ([`PreparedTile::uploaded_meshes`]):
//! the meshes the vertex stage is handed.
//!
//! A machine without a usable adapter skips, with a printed reason.

use super::support;

use glam::{DVec3, Vec3};

use support::{exacts, gpu, mesh, Scripted};
use tuile_core::budget::FrameDeadline;
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_core::source::TileId;
use tuile_terrain::{to_ground, GeoRect, GeographicTilingScheme, Header, QuantizedMesh, TileCoord};
use tuile_wgpu::{
    ContentPump, GpuContext, PreparedTile, TileRenderer, ViewUniform, DEPTH_FORMAT, SAMPLES,
    TEXTURE_FORMAT,
};

fn rect_of(tile: TileId) -> GeoRect {
    let (z, x, y) = tile.terrain_coord();
    GeographicTilingScheme::default().tile_rect(TileCoord::new(z, x, y))
}

/// Relief, metres: ridges a few kilometres apart.
fn relief(lon: f64, lat: f64) -> f64 {
    let (e, n) = (lon.to_degrees() * 77_600.0, lat.to_degrees() * 111_150.0);
    1_500.0 + 600.0 * (e / 2_300.0).sin() * (n / 3_100.0).cos()
}

/// Tile `tile` as a grid of `steps` chords a side over [`relief`], as the
/// engine makes ground of it, with no normals from its source.
fn ground(tile: TileId, steps: usize) -> DecodedTileContent {
    ground_over(tile, steps, &relief)
}

/// [`ground`] over any relief.
fn ground_over(tile: TileId, steps: usize, relief: &dyn Fn(f64, f64) -> f64) -> DecodedTileContent {
    let rect = rect_of(tile);
    let (lon, lat) = rect.center();
    let c = geodetic_to_ecef(Geodetic {
        lon,
        lat,
        height: 0.0,
    });
    let n = steps + 1;
    let (mut u, mut v, mut heights) = (Vec::new(), Vec::new(), Vec::new());
    for row in 0..n {
        for col in 0..n {
            let (fu, fv) = (col as f64 / steps as f64, row as f64 / steps as f64);
            u.push(fu);
            v.push(fv);
            heights.push(relief(
                rect.west + fu * rect.width(),
                rect.south + fv * rect.height(),
            ));
        }
    }
    let (low, high) = heights
        .iter()
        .fold((f64::MAX, f64::MIN), |(l, h), x| (l.min(*x), h.max(*x)));
    let mut indices = Vec::new();
    for row in 0..steps {
        for col in 0..steps {
            let i = (row * n + col) as u32;
            let (a, b, cc, d) = (i, i + 1, i + n as u32, i + n as u32 + 1);
            indices.extend_from_slice(&[a, b, cc, cc, b, d]);
        }
    }
    let at = |col: usize, row: usize| (row * n + col) as u32;
    let mesh = QuantizedMesh {
        header: Header {
            center: [c.x, c.y, c.z],
            min_height: low as f32,
            max_height: high as f32,
            bounding_sphere_center: [c.x, c.y, c.z],
            bounding_sphere_radius: 1.0e6,
            horizon_occlusion: [0.0; 3],
        },
        u,
        v,
        height: heights.iter().map(|h| (h - low) / (high - low)).collect(),
        indices,
        normals: None,
        edges: [
            (0..n).map(|row| at(0, row)).collect(),
            (0..n).map(|col| at(col, 0)).collect(),
            (0..n).map(|row| at(n - 1, row)).collect(),
            (0..n).map(|col| at(col, n - 1)).collect(),
        ],
        metadata_available: None,
        watermask: None,
        cut: 0,
    };
    to_ground(&mesh, &rect)
}

/// Every vertex of a tile's uploaded meshes on one of its sides, in the
/// Earth's frame, with its normal.
fn on_the_sides(tile: &PreparedTile) -> Vec<(DVec3, Vec3)> {
    let origin = tile.origin_ecef();
    tile.uploaded_meshes()
        .iter()
        .flat_map(|mesh| {
            let uvs = mesh.uvs.clone().expect("uvs");
            let normals = mesh.normals.clone().expect("normals");
            mesh.positions
                .iter()
                .zip(uvs)
                .zip(normals)
                .filter(|((_, uv), _)| {
                    uv.iter()
                        .any(|c| c.abs() < 1.0e-6 || (1.0 - c).abs() < 1.0e-6)
                })
                .map(|((p, _), n)| (origin + Vec3::from(*p).as_dvec3(), Vec3::from(n)))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Of the points two tiles both have on a shared edge (within a
/// centimetre), how many, and how far apart their normals are at most.
fn shared_normals(a: &PreparedTile, b: &PreparedTile) -> (usize, f32) {
    let (of_a, of_b) = (on_the_sides(a), on_the_sides(b));
    let (mut count, mut far) = (0usize, 0.0f32);
    for (p, n) in &of_a {
        for (_, m) in of_b.iter().filter(|(q, _)| (*q - *p).length() < 1.0e-2) {
            count += 1;
            far = far.max((*m - *n).abs().max_element());
        }
    }
    (count, far)
}

/// A tile of 16 chords, its neighbour of the same level east, and the two
/// finer tiles along the coarse pair's north side: same-level and
/// cross-level shared edges.
#[test]
fn neighbours_light_their_shared_edges_alike() {
    let Some(gpu) = gpu() else { return };
    let west = TileId::from_terrain(12, 2_120, 1_500);
    let east = TileId::from_terrain(12, 2_121, 1_500);
    let north_a = TileId::from_terrain(13, 4_241, 3_002);
    let north_b = TileId::from_terrain(13, 4_242, 3_002);
    let tiles = [west, east, north_a, north_b];
    let eye = rect_of(west).center();
    let eye = geodetic_to_ecef(Geodetic {
        lon: eye.0,
        lat: eye.1,
        height: 20_000.0,
    });
    let mut messages = vec![support::select(exacts(&tiles), 1)];
    for (tile, steps) in tiles.iter().zip([16, 12, 16, 10]) {
        messages.push(mesh(*tile, 1, ground(*tile, steps)));
    }
    let mut stream = Scripted::new(messages);
    let mut pump = ContentPump::new(eye);
    pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, &gpu, FrameDeadline::UNBOUNDED);
    let prepared = |t: TileId| pump.prepared(t).expect("uploaded");

    // Lit smooth: a vertex's normal is the mean of its faces, not one face's.
    let one = &prepared(west).uploaded_meshes()[0];
    let normals = one.normals.as_ref().expect("normals");
    let came = ground(west, 16);
    let want = tuile_core::smoothing::vertex_normals(&came.meshes[0], came.local_origin_ecef);
    let middle = one
        .uvs
        .as_ref()
        .expect("uvs")
        .iter()
        .position(|uv| (uv[0] - 0.5).abs() < 1.0e-6 && (uv[1] - 0.5).abs() < 1.0e-6)
        .expect("a vertex in the middle");
    assert_eq!(
        normals[middle], want[middle],
        "not the ground's smooth normal"
    );

    let mut seen = Vec::new();
    for (a, b) in [
        (west, east),
        (west, north_a),
        (east, north_b),
        (north_a, north_b),
    ] {
        let (count, apart) = shared_normals(prepared(a), prepared(b));
        assert!(count >= 2, "{a:?} and {b:?} share {count} points");
        if apart != 0.0 {
            seen.push(format!(
                "{a:?} | {b:?}: {count} points, normals up to {apart} apart"
            ));
        }
    }
    assert!(seen.is_empty(), "shared edges lit two ways: {seen:#?}");
}

/// The picture's side, pixels.
const SIZE: u32 = 256;

/// A ridge whose crest runs along the meridian `crest` (radians), across
/// `wave` metres from crest to crest: the slope turns fastest on the crest,
/// where a tile lighting its border from its own faces alone is furthest
/// from its neighbour.
fn ridge_on(crest: f64, wave: f64) -> impl Fn(f64, f64) -> f64 {
    move |lon: f64, lat: f64| {
        let east = (lon - crest) * tuile_core::geo::WGS84_A * lat.cos();
        1_500.0 + 400.0 * (std::f64::consts::TAU * east / wave).cos()
    }
}

/// Straight down on the middle of `tile`'s east side, from `height` metres
/// over the ellipsoid, north up the picture: the side is the picture's
/// middle column, whatever the relief, since the eye is in its meridian
/// plane. And the sun low in the east.
fn over_the_east_side(tile: TileId, height: f64) -> (DVec3, ViewUniform) {
    let rect = rect_of(tile);
    let at = |h: f64| {
        geodetic_to_ecef(Geodetic {
            lon: rect.east,
            lat: rect.south + 0.5 * rect.height(),
            height: h,
        })
    };
    let eye = at(height);
    let up = eye.normalize();
    let north = (DVec3::Z - up * DVec3::Z.dot(up)).normalize();
    let east = north.cross(up);
    let view = glam::camera::rh::view::look_to_mat4(Vec3::ZERO, (-up).as_vec3(), north.as_vec3());
    let proj = glam::camera::rh::proj::directx::perspective(50f32.to_radians(), 1.0, 10.0, 1.0e6);
    let elevation = 20f64.to_radians();
    let travels = -(east * elevation.cos() + up * elevation.sin());
    let uniform = ViewUniform {
        view_proj: (proj * view).to_cols_array(),
        sun_dir: [travels.x as f32, travels.y as f32, travels.z as f32, 0.0],
        // No ambient, the geometry view: brightness is the light alone.
        params: [0.0, 3.0, 0.0, 0.0],
        ..Default::default()
    };
    (eye, uniform)
}

/// One frame of what `pump` draws, `SIZE × SIZE`, the red channel of each
/// pixel row by row; 0 where nothing is drawn.
fn picture(gpu: &GpuContext, pump: &mut ContentPump, eye: DVec3, view: &ViewUniform) -> Vec<u8> {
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
        "smooth msaa",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let target = make(
        "smooth target",
        TEXTURE_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        1,
    );
    let depth = make(
        "smooth depth",
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
        SAMPLES,
    );
    let (msaa_view, view_of_target, depth_view) = (
        msaa.create_view(&wgpu::TextureViewDescriptor::default()),
        target.create_view(&wgpu::TextureViewDescriptor::default()),
        depth.create_view(&wgpu::TextureViewDescriptor::default()),
    );
    let renderer = TileRenderer::new(gpu, TEXTURE_FORMAT);
    pump.rebase(&gpu.queue, eye);
    renderer.set_view(&gpu.queue, view);
    let (drawn, _) = pump.resolve(gpu);
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("smooth pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                depth_slice: None,
                resolve_target: Some(&view_of_target),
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
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("smooth readback"),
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
    let rgba = slice.get_mapped_range().expect("map range").to_vec();
    readback.unmap();
    rgba.as_chunks::<4>().0.iter().map(|px| px[0]).collect()
}

/// `tiles` drawn together by one pump, stitched as the engine draws them.
fn drawn_together(
    gpu: &GpuContext,
    tiles: &[(TileId, DecodedTileContent)],
    eye: DVec3,
    view: &ViewUniform,
) -> Vec<u8> {
    let ids: Vec<TileId> = tiles.iter().map(|t| t.0).collect();
    let mut messages = vec![support::select(exacts(&ids), 1)];
    messages.extend(tiles.iter().map(|(id, c)| mesh(*id, 1, c.clone())));
    let mut stream = Scripted::new(messages);
    let mut pump = ContentPump::new(eye);
    pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
    pump.pump(&mut stream, gpu, FrameDeadline::UNBOUNDED);
    picture(gpu, &mut pump, eye, view)
}

/// The control: each tile drawn alone — nothing to share an edge with, so
/// each lights its border from its own faces — and the two pictures laid
/// one over the other where each drew.
fn drawn_apart(
    gpu: &GpuContext,
    tiles: &[(TileId, DecodedTileContent)],
    eye: DVec3,
    view: &ViewUniform,
) -> Vec<u8> {
    let mut out = vec![0u8; (SIZE * SIZE) as usize];
    for tile in tiles {
        let alone = drawn_together(gpu, std::slice::from_ref(tile), eye, view);
        for (o, a) in out.iter_mut().zip(alone) {
            *o = (*o).max(a);
        }
    }
    out
}

/// How far the light jumps across column `col` beyond what the slope on
/// either side carries, in 1/255, the mean over the middle half of the
/// rows: the picture's columns `col - 2` and `col + 1` against the two
/// slopes three columns further out. Blind to a crease (a slope turning),
/// sensitive to a step; the two columns at the border itself, half
/// covered by each tile, are skipped.
fn step_across(picture: &[u8], col: u32) -> f32 {
    let at = |row: u32, col: u32| f32::from(picture[(row * SIZE + col) as usize]);
    let rows = SIZE / 4..SIZE * 3 / 4;
    let count = rows.len() as f32;
    rows.map(|row| {
        let across = at(row, col + 1) - at(row, col - 2);
        let carried =
            0.5 * ((at(row, col - 2) - at(row, col - 5)) + (at(row, col + 4) - at(row, col + 1)));
        (across - carried).abs()
    })
    .sum::<f32>()
        / count
}

/// The step across the border (the picture's middle) and the larger of two
/// taken inside each tile, a fifth of the picture away.
fn steps(picture: &[u8]) -> (f32, f32) {
    let middle = SIZE / 2;
    let inside =
        step_across(picture, middle - SIZE / 5).max(step_across(picture, middle + SIZE / 5));
    (step_across(picture, middle), inside)
}

/// Whether every pixel the steps read is ground.
fn all_ground(picture: &[u8]) -> bool {
    (SIZE / 4..SIZE * 3 / 4)
        .all(|row| (SIZE / 4..SIZE * 3 / 4).all(|col| picture[(row * SIZE + col) as usize] > 0))
}

/// **The light does not jump at a tile's border.** A ridge's crest on the
/// line two tiles share, lit by a low sun across it, seen from above: the
/// light steps across the border no more than across a line inside either
/// tile — for two tiles of one level, and for a tile against two of the
/// next level.
///
/// The control draws the same-level pair each tile alone, each lighting
/// the border from its own faces only: there the light must step, or the
/// fixture cannot see what it guards.
#[test]
#[ignore = "slow: gpu: the light does not jump at a tile border, ~21 s on the CI runner"]
fn the_light_does_not_jump_at_a_tile_border() {
    let Some(gpu) = gpu() else { return };
    let west = TileId::from_terrain(12, 2_120, 1_500);
    let east = TileId::from_terrain(12, 2_121, 1_500);
    let (north_east, south_east) = (
        TileId::from_terrain(13, 4_242, 3_001),
        TileId::from_terrain(13, 4_242, 3_000),
    );
    let relief = ridge_on(rect_of(west).east, 3_000.0);
    let (eye, view) = over_the_east_side(west, 5_500.0);

    let level = [
        (west, ground_over(west, 8, &relief)),
        (east, ground_over(east, 8, &relief)),
    ];
    let apart = drawn_apart(&gpu, &level, eye, &view);
    let together = drawn_together(&gpu, &level, eye, &view);
    let across = [
        (west, ground_over(west, 6, &relief)),
        (north_east, ground_over(north_east, 16, &relief)),
        (south_east, ground_over(south_east, 12, &relief)),
    ];
    let levels = drawn_together(&gpu, &across, eye, &view);

    let (control, control_inside) = steps(&apart);
    let (same, same_inside) = steps(&together);
    let (mixed, mixed_inside) = steps(&levels);
    println!(
        "steps across the border (inside), 1/255: apart {control:.2} ({control_inside:.2}), \
         together {same:.2} ({same_inside:.2}), across levels {mixed:.2} ({mixed_inside:.2})"
    );
    assert!(
        all_ground(&apart) && all_ground(&together) && all_ground(&levels),
        "a picture is not all ground where it is read"
    );
    assert!(
        control > control_inside + 3.0,
        "the control's light does not step at the border ({control:.2} against \
         {control_inside:.2} inside): the fixture cannot see a seam of light"
    );
    for (name, step, inside) in [
        ("one level", same, same_inside),
        ("two levels", mixed, mixed_inside),
    ] {
        assert!(
            step <= inside + 1.0,
            "{name}: the light steps {step:.2}/255 across the border, {inside:.2} inside \
             (each tile alone: {control:.2})"
        );
    }
}

/// Oblique ridges, metres: the crest runs north-west, `wave` metres from
/// crest to crest along a meridian and along a parallel alike, `height`
/// from crest to trough, so along a tile's west or east side the slope
/// turns, and a sun along the side or across it reads it.
fn oblique_ridges(wave: f64, height: f64) -> impl Fn(f64, f64) -> f64 {
    move |lon: f64, lat: f64| {
        let east = lon * tuile_core::geo::WGS84_A * lat.cos();
        let north = lat * tuile_core::geo::WGS84_A;
        1_500.0 + 0.5 * height * (std::f64::consts::TAU * (east + north) / wave).cos()
    }
}

/// The relief's own normal at `lon`, `lat`, in the Earth's frame: what a
/// source holding the whole height field states there, at every level.
fn normal_of(relief: &dyn Fn(f64, f64) -> f64, lon: f64, lat: f64) -> Vec3 {
    let d = 1.0e-7;
    let at = |lon: f64, lat: f64| {
        geodetic_to_ecef(Geodetic {
            lon,
            lat,
            height: relief(lon, lat),
        })
    };
    let east = at(lon + d, lat) - at(lon - d, lat);
    let north = at(lon, lat + d) - at(lon, lat - d);
    east.cross(north).normalize().as_vec3()
}

/// [`ground_over`], with the relief's own normals when `stated`, as a
/// source that serves them states them; with none of its source's
/// otherwise, lit by its faces.
fn ground_stated(
    tile: TileId,
    steps: usize,
    relief: &dyn Fn(f64, f64) -> f64,
    stated: bool,
) -> DecodedTileContent {
    let mut content = ground_over(tile, steps, relief);
    if !stated {
        return content;
    }
    let origin = content.local_origin_ecef;
    for mesh in &mut content.meshes {
        mesh.normals = Some(
            mesh.positions
                .iter()
                .map(|p| {
                    let g = tuile_core::geo::ecef_to_geodetic(origin + Vec3::from(*p).as_dvec3());
                    normal_of(relief, g.lon, g.lat).to_array()
                })
                .collect(),
        );
    }
    content
}

/// The ridges' heights crest to trough, metres, 1.7 km apart: the steepest
/// slopes 27°, 57° and 69°. A level-13 tile's vertices are 150 m apart, so
/// a source states each wave with eleven of them at that level: as steep as
/// a crest that sharp can be told there.
const RIDGE_HEIGHTS: [f64; 3] = [200.0, 600.0, 1_000.0];
const RIDGE_WAVE: f64 = 1_700.0;
/// The sun's height over the horizon, degrees: the lower, the more a slope
/// turns the light.
const SUN_HEIGHTS: [f64; 3] = [20.0, 10.0, 5.0];
/// Where the sun stands, degrees east of north: across the border (east)
/// and along it (north).
const SUN_BEARINGS: [(&str, f64); 2] = [("across", 90.0), ("along", 0.0)];

/// Of the points on the fine tiles' west side at `lon`, each the highest
/// at its latitude (the surface's, not a skirt's foot under it), the
/// latitude and the normal it is drawn with.
fn border_normals(pump: &ContentPump, tiles: &[TileId], lon: f64) -> Vec<(f64, Vec3)> {
    let mut tops: Vec<(f64, f64, Vec3)> = Vec::new();
    for id in tiles {
        for (p, n) in on_the_sides(pump.prepared(*id).expect("uploaded")) {
            let g = tuile_core::geo::ecef_to_geodetic(p);
            if (g.lon - lon).abs() > 1.0e-9 {
                continue;
            }
            match tops.iter_mut().find(|t| (t.0 - g.lat).abs() < 1.0e-9) {
                Some(top) if top.1 >= g.height => {}
                Some(top) => *top = (g.lat, g.height, n.normalize()),
                None => tops.push((g.lat, g.height, n.normalize())),
            }
        }
    }
    tops.into_iter().map(|(lat, _, n)| (lat, n)).collect()
}

/// **A point on a level change is lit as beside its own level.** Two
/// level-13 tiles east of a level-12 one, over oblique ridges, each tile
/// with its source's normals and, apart, lit by its own faces; the control
/// puts two level-13 tiles west instead. Over [`RIDGE_HEIGHTS`],
/// [`SUN_HEIGHTS`] and [`SUN_BEARINGS`]:
///
/// - every point on the border is drawn with the normal the fine tiles
///   state there, within 0.05°, not with one the coarse tile interpolates
///   between its vertices 800 m apart (the fine ones' are 150 m apart).
///   With their source's normals that is the control's, the relief's own;
///   lit by their faces, their own faces' — the control's two fine tiles
///   state the side from both sides of it, which at a level change no tile
///   can;
/// - the light steps across the border no more than inside either tile,
///   plus a level, as `the_light_does_not_jump_at_a_tile_border` reads it.
///
/// Every case is printed before the verdict.
#[test]
#[ignore = "slow: gpu: a point on a level change is lit as beside its level, ~301 s on the CI runner"]
fn a_point_on_a_level_change_is_lit_as_beside_its_level() {
    let Some(gpu) = gpu() else { return };
    let west = TileId::from_terrain(12, 2_120, 1_500);
    let east = [
        TileId::from_terrain(13, 4_242, 3_001),
        TileId::from_terrain(13, 4_242, 3_000),
    ];
    let control = [
        TileId::from_terrain(13, 4_241, 3_001),
        TileId::from_terrain(13, 4_241, 3_000),
    ];
    let border = rect_of(west).east;
    let (eye, base) = over_the_east_side(west, 5_500.0);
    let up = eye.normalize();
    let north = (DVec3::Z - up * DVec3::Z.dot(up)).normalize();
    let east_way = north.cross(up);
    let (mut cases, mut failed) = (Vec::new(), Vec::new());
    for height in RIDGE_HEIGHTS {
        let relief = oblique_ridges(RIDGE_WAVE, height);
        for stated in [true, false] {
            let made =
                |tile: TileId, steps: usize| (tile, ground_stated(tile, steps, &relief, stated));
            let fine: Vec<_> = east.iter().map(|t| made(*t, 16)).collect();
            let drawn_with = |wests: Vec<(TileId, DecodedTileContent)>| {
                let tiles: Vec<_> = wests.into_iter().chain(fine.iter().cloned()).collect();
                let ids: Vec<TileId> = tiles.iter().map(|t| t.0).collect();
                let mut messages = vec![support::select(exacts(&ids), 1)];
                messages.extend(tiles.iter().map(|(id, c)| mesh(*id, 1, c.clone())));
                let mut pump = ContentPump::new(eye);
                pump.set_stitching(Some(tuile_wgpu::Morphing::AtOnce));
                pump.pump(&mut Scripted::new(messages), &gpu, FrameDeadline::UNBOUNDED);
                pump
            };
            let mut coarse = drawn_with(vec![made(west, 6)]);
            let mut level = drawn_with(control.iter().map(|t| made(*t, 16)).collect());
            let alone = drawn_with(Vec::new());
            let seen = border_normals(&coarse, &east, border);
            let off = |want: &[(f64, Vec3)]| {
                seen.iter()
                    .filter_map(|(lat, n)| {
                        let (_, m) = want.iter().find(|(l, _)| (l - lat).abs() < 1.0e-9)?;
                        Some(n.angle_between(*m).to_degrees())
                    })
                    .fold(0.0f32, f32::max)
            };
            let (off_fine, off_control) = (
                off(&border_normals(&alone, &east, border)),
                off(&border_normals(&level, &east, border)),
            );
            let normals = if stated {
                "source normals"
            } else {
                "face normals"
            };
            // With their source's normals the fine tiles state the relief's
            // own, as the control's do. Lit by their faces, they state their
            // side from their own faces only, where the control's tiles
            // state it from both sides: what no tile at a level change can.
            let off = if stated { off_control } else { off_fine };
            if off > 0.05 {
                failed.push(format!(
                    "ridges {height} m, {normals}: the border drawn {off_fine:.2}° off the fine \
                     tiles' own normals, {off_control:.2}° off the control's"
                ));
            }
            for elevation in SUN_HEIGHTS {
                for (bearing, azimuth) in SUN_BEARINGS {
                    let (e, a) = (elevation.to_radians(), azimuth.to_radians());
                    let toward = (north * a.cos() + east_way * a.sin()) * e.cos() + up * e.sin();
                    let mut view = base;
                    let travels = -toward;
                    view.sun_dir = [travels.x as f32, travels.y as f32, travels.z as f32, 0.0];
                    let (step, inside) = steps(&picture(&gpu, &mut coarse, eye, &view));
                    let (control_step, _) = steps(&picture(&gpu, &mut level, eye, &view));
                    let case = format!(
                        "ridges {height} m, {normals}, sun {elevation}° {bearing}: normals \
                         {off_fine:.2}° off the fine tiles', {off_control:.2}° off the control's; step {step:.2}/255 across, {inside:.2} inside (control across \
                         {control_step:.2})"
                    );
                    if step > inside + 1.0 {
                        failed.push(case.clone());
                    }
                    cases.push(case);
                }
            }
        }
    }
    println!("{}", cases.join("\n"));
    assert!(
        failed.is_empty(),
        "a level change is lit apart from its level: {failed:#?}"
    );
}
