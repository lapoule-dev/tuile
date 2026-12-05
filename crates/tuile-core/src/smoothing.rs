// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The ground read as smooth ground: a normal a vertex, for every renderer
//! alike (`docs/explorations/terrain-smoothing.md`).
//!
//! **Shading.** A vertex's normal is the mean of the surface's faces round
//! it, weighed by their area: interpolated across a triangle by the
//! rasteriser, the facets of the mesh no longer show in the light. No vertex
//! moves: the surface is the source's.
//!
//! Where tiles meet, each states a shared vertex from its own faces only, so
//! two neighbours would light one line two ways. The stitch settles that as
//! it settles positions (`crate::stitch`): a point two drawn tiles share is
//! handed to each with one normal, the mean of what every tile touching it
//! says there — the same bits in every tile that has it.
//!
//! **The pole.** Every tile of the polar row gathers its whole polar side
//! into the one point the pole is, and no tile is across that side to
//! share it with: the stitch has nothing to settle there. Each tile would
//! light the pole by the mean of its own faces, a wedge's, leaning toward
//! the wedge, and round the pole the light would turn in wedges. A vertex
//! on the Earth's axis is lit by the vertical there, the axis itself: one
//! point, one normal, whichever tile states it.

use std::collections::HashMap;

use glam::{DVec3, Vec3};

use crate::content::DecodedMesh;
use crate::stitch;

/// A normal a vertex: the area-weighted mean of the surface's faces round
/// it. Vertices at one place share one — a mesh cut from another states
/// some places twice — and a vertex no face of the surface touches (a
/// skirt's foot) takes the one of the surface's vertex at its place in the
/// tile, or the local vertical when there is none.
///
/// In the mesh's own axes; `origin` is where the mesh's positions are
/// measured from, in the Earth's frame.
pub fn vertex_normals(mesh: &DecodedMesh, origin: DVec3) -> Vec<[f32; 3]> {
    let surface = stitch::without_skirts(mesh, origin);
    let place = |p: [f32; 3]| p.map(f32::to_bits);
    let mut sums: HashMap<[u32; 3], Vec3> = HashMap::new();
    for t in surface.indices.as_chunks::<3>().0 {
        let p = |i: u32| Vec3::from(mesh.positions[i as usize]);
        let face = (p(t[1]) - p(t[0])).cross(p(t[2]) - p(t[0]));
        for i in t {
            *sums.entry(place(mesh.positions[*i as usize])).or_default() += face;
        }
    }
    let mut normals: Vec<Option<Vec3>> = mesh
        .positions
        .iter()
        .map(|p| sums.get(&place(*p)).and_then(|n| n.try_normalize()))
        .collect();
    if let Some(uvs) = &mesh.uvs {
        borrow_by_place(uvs, &mut normals);
    }
    let up = |p: [f32; 3]| (origin + Vec3::from(p).as_dvec3()).normalize().as_vec3();
    normals
        .iter()
        .zip(&mesh.positions)
        .map(
            |(n, p)| match at_a_pole(origin + Vec3::from(*p).as_dvec3()) {
                Some(vertical) => vertical.to_array(),
                None => n.unwrap_or_else(|| up(*p)).to_array(),
            },
        )
        .collect()
}

/// How near the Earth's axis a point is on it, metres: what a vertex the
/// source put at a pole is off it once its place is held in `f32` about its
/// tile's origin (centimetres), and far less than any other vertex of the
/// polar row comes (a tile at level 31 is metres across).
const ON_THE_AXIS: f64 = 1.0;

/// The vertical at `at` (the Earth's frame) if it is at a pole: the axis,
/// north or south.
fn at_a_pole(at: DVec3) -> Option<Vec3> {
    (at.truncate().length() < ON_THE_AXIS && at.z != 0.0).then(|| Vec3::Z * at.z.signum() as f32)
}

/// A vertex with no normal of its own takes the one of a vertex at the
/// same place in the tile: a skirt's foot, its edge's.
fn borrow_by_place(uvs: &[[f32; 2]], normals: &mut [Option<Vec3>]) {
    let mut of_place: HashMap<[u32; 2], Vec3> = HashMap::new();
    for (uv, n) in uvs.iter().zip(normals.iter()) {
        if let Some(n) = n {
            of_place.entry(uv.map(f32::to_bits)).or_insert(*n);
        }
    }
    for (uv, n) in uvs.iter().zip(normals.iter_mut()) {
        if n.is_none() {
            *n = of_place.get(&uv.map(f32::to_bits)).copied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::MaterialDesc;

    /// A ridge: two squares of four triangles, folded along the line they
    /// share, with the texture coordinates of a tile.
    fn ridge() -> DecodedMesh {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [100.0, 0.0, 30.0],
            [200.0, 0.0, 0.0],
            [0.0, 100.0, 0.0],
            [100.0, 100.0, 30.0],
            [200.0, 100.0, 0.0],
            [0.0, 200.0, 0.0],
            [100.0, 200.0, 30.0],
            [200.0, 200.0, 0.0],
        ];
        let uvs = (0..9)
            .map(|i| [(i % 3) as f32 / 2.0, 1.0 - (i / 3) as f32 / 2.0])
            .collect();
        DecodedMesh {
            positions,
            normals: None,
            uvs: Some(uvs),
            indices: vec![
                0, 1, 3, 3, 1, 4, 1, 2, 4, 4, 2, 5, 3, 4, 6, 6, 4, 7, 4, 5, 7, 7, 5, 8,
            ],
            material: MaterialDesc::default(),
        }
    }

    /// Far from the Earth's centre along +z, so that up is +z.
    const ORIGIN: DVec3 = DVec3::new(0.0, 0.0, 6.4e6);

    #[test]
    fn a_vertex_takes_the_mean_of_the_faces_round_it() {
        let normals = vertex_normals(&ridge(), ORIGIN);
        assert_eq!(normals.len(), 9);
        // On the ridge the two slopes' mean: straight up.
        assert!(
            Vec3::from(normals[4]).dot(Vec3::Z) > 0.999,
            "{:?}",
            normals[4]
        );
        // On a slope, the slope's own.
        assert!(normals[3][0] < -0.2, "{:?}", normals[3]);
        for n in &normals {
            assert!((Vec3::from(*n).length() - 1.0).abs() < 1.0e-5, "{n:?}");
        }
    }

    /// **The pole is lit by the axis.** A wedge of the polar row: its
    /// polar side gathered into the pole, a skirt's foot hanging under it.
    /// Its faces lean the wedge's way; the pole and the foot under it take
    /// the axis, north and south alike, and the rest of the wedge its faces.
    #[test]
    fn a_vertex_at_a_pole_takes_the_axis() {
        for north in [1.0f32, -1.0] {
            let pole = DVec3::new(0.0, 0.0, f64::from(north) * 6_356_752.3);
            // The wedge from the pole down a quarter of the globe's turn at
            // 80°, about `origin`.
            let origin = DVec3::new(500_000.0, 500_000.0, f64::from(north) * 6.2e6);
            let at = |p: DVec3| (p - origin).as_vec3().to_array();
            let ring = |lon: f64| {
                let (r, z) = (1_109_000.0, f64::from(north) * 6_259_000.0);
                DVec3::new(r * lon.cos(), r * lon.sin(), z)
            };
            let positions = vec![
                at(pole),
                at(pole),
                at(ring(0.0)),
                at(ring(std::f64::consts::FRAC_PI_2)),
                at(pole - DVec3::Z * f64::from(north) * 1_000.0),
            ];
            let mesh = DecodedMesh {
                positions,
                normals: None,
                uvs: Some(vec![
                    [0.0, 1.0],
                    [1.0, 1.0],
                    [0.0, 0.0],
                    [1.0, 0.0],
                    [0.0, 1.0],
                ]),
                indices: if north > 0.0 {
                    vec![0, 2, 3, 0, 3, 1]
                } else {
                    vec![0, 3, 2, 0, 1, 3]
                },
                material: MaterialDesc::default(),
            };
            let normals = vertex_normals(&mesh, origin);
            for i in [0, 1, 4] {
                assert_eq!(normals[i], [0.0, 0.0, north], "vertex {i}");
            }
            // Off the pole, the wedge's faces: leaning off the axis.
            assert!(Vec3::from(normals[2]).dot(Vec3::Z * north) < 0.999);
        }
    }

    /// The same mesh gives the same normals, bit for bit.
    #[test]
    fn normals_are_a_function_of_the_mesh() {
        let (a, b) = (
            vertex_normals(&ridge(), ORIGIN),
            vertex_normals(&ridge(), ORIGIN),
        );
        let bits =
            |v: &[[f32; 3]]| -> Vec<u32> { v.iter().flatten().map(|f| f.to_bits()).collect() };
        assert_eq!(bits(&a), bits(&b));
    }
}
