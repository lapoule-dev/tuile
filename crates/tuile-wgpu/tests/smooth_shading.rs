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

mod support;

use glam::{DVec3, Vec3};

use support::{exacts, gpu, mesh, Scripted};
use tuile_core::budget::FrameDeadline;
use tuile_core::content::DecodedTileContent;
use tuile_core::geo::{geodetic_to_ecef, Geodetic};
use tuile_core::source::TileId;
use tuile_terrain::{to_ground, GeoRect, GeographicTilingScheme, Header, QuantizedMesh, TileCoord};
use tuile_wgpu::{ContentPump, PreparedTile};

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
