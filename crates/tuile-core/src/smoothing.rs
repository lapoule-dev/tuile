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
//!
//! **Geometry** ([`smooth`]) cuts every triangle in four. A new vertex
//! stands on the ground its edge means — its ends' heights over the
//! ellipsoid carried to its middle, not the chord between them, which on a
//! coarse tile runs kilometres under the ground — then is lifted towards the
//! curved patch the vertex normals describe (a point-normal triangle's edge)
//! by no more than a bound, in metres. The source's vertices stay where they
//! are; an edge on the tile's border is not lifted, so that two tiles still
//! meet on one line. A skirt is cut where its border is, at the same vertex.
//! A step at tile load, on the CPU: a draw-time shader cannot add triangles
//! on targets with no tessellation stage.

use std::collections::HashMap;

use glam::{DVec3, Vec3};

use crate::content::DecodedMesh;
use crate::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};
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

/// How far, in metres, geometry smoothing lifts a new vertex off the ground
/// its edge means at most, unless told otherwise: what a camera kept over
/// the ground must allow for, since the ground it sees is the smoothed one.
pub const DEFAULT_BOUND_M: f32 = 2.0;

/// How a film's ground is smoothed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Smooth {
    /// As the mesh comes.
    #[default]
    Off,
    /// A normal a vertex; the surface is the source's.
    Shading,
    /// Triangles cut in four on curved patches, and normals: a new vertex
    /// on the ground its edge means, lifted towards the patch by no more
    /// than this many metres. Not near the source's flat triangle: on a
    /// coarse tile the ground stands kilometres over its chords.
    Geometry { bound: f32 },
}

/// What smoothing did to a mesh.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Smoothed {
    /// The most a new vertex is lifted off the ground its edge means, in
    /// metres — the bound at most — and the mean over the vertices added.
    /// Not how far it is from the source's flat triangle, which the ground
    /// an edge means is kilometres over on a coarse tile.
    pub furthest: f32,
    pub mean: f32,
    pub triangles_before: usize,
    pub triangles_after: usize,
    /// Whether the mesh came with normals of its own.
    pub had_normals: bool,
}

/// Whether both ends of an edge are on one side of the tile: an edge of
/// its border, which stays straight.
fn on_the_border(a: [f32; 2], b: [f32; 2]) -> bool {
    const ON: f32 = 1.0e-6;
    (a[0] < ON && b[0] < ON)
        || (a[0] > 1.0 - ON && b[0] > 1.0 - ON)
        || (a[1] < ON && b[1] < ON)
        || (a[1] > 1.0 - ON && b[1] > 1.0 - ON)
}

/// A triangle of a skirt, `t`, hung from the border as it is cut: where
/// two of its vertices are a border edge the surface was cut at
/// (`middle_of`: the vertex it was cut at, found by the edge's ends or, for a
/// mesh that hangs its skirts from copies of the border's vertices, by
/// their places), it is cut there too, into two triangles of the same
/// winding that share that very vertex. The skirt's top is then the border
/// itself, place for place — no opening between the two, and no wall
/// standing over the surface. Any other triangle is as it was.
fn hung_from_the_border(t: [u32; 3], middle_of: impl Fn(u32, u32) -> Option<u32>) -> Vec<u32> {
    for k in 0..3 {
        let (a, b, c) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
        if let Some(m) = middle_of(a, b) {
            return vec![a, m, c, m, b, c];
        }
    }
    t.to_vec()
}

/// Each of `positions`' heights over the ellipsoid, in metres: the
/// positions are relative to `origin` (ECEF).
fn heights_over_the_ellipsoid(positions: &[[f32; 3]], origin: DVec3) -> Vec<f64> {
    positions
        .iter()
        .map(|p| ecef_to_geodetic(origin + Vec3::from(*p).as_dvec3()).height)
        .collect()
}

/// The ground an edge from `pa` to `pb` means at its middle, relative to
/// `origin`: the place under the middle of its chord, at `height` over the
/// ellipsoid — its ends' mean, as a terrain tile's heights run linearly
/// between its vertices. Worked out in f64, narrowed once.
///
/// The chord itself lies under that ground by about `L² / 8R` for an edge
/// `L` long on a planet of radius `R`: four millimetres for an edge of
/// 600 m, 7.6 km for a side of a quad of 5.6° — a root tile's. Whatever
/// reads the air at the ground the triangles mean took a vertex on the
/// chord for ground, and the whole Earth seen from far wore a lattice of
/// haze, kilometres of sea-level air under every edge.
fn meant_middle(origin: DVec3, pa: Vec3, pb: Vec3, height: f64) -> Vec3 {
    let chord = origin + (pa.as_dvec3() + pb.as_dvec3()) / 2.0;
    let under = ecef_to_geodetic(chord);
    let meant = geodetic_to_ecef(Geodetic { height, ..under });
    (meant - origin).as_vec3()
}

/// Smooths `mesh`; the mesh a renderer is handed, and what was done.
pub fn smooth(mesh: &DecodedMesh, origin: DVec3, how: Smooth) -> (DecodedMesh, Smoothed) {
    let mut done = Smoothed {
        triangles_before: mesh.indices.len() / 3,
        triangles_after: mesh.indices.len() / 3,
        had_normals: mesh.normals.is_some(),
        ..Smoothed::default()
    };
    let bound = match how {
        Smooth::Off => return (mesh.clone(), done),
        Smooth::Shading => None,
        Smooth::Geometry { bound } => Some(bound),
    };
    let mut out = mesh.clone();
    let normals = vertex_normals(mesh, origin);
    let (Some(bound), Some(uvs)) = (bound, mesh.uvs.clone()) else {
        out.normals = Some(normals);
        return (out, done);
    };
    let mut normals = normals;
    let mut uvs = uvs;
    let heights = heights_over_the_ellipsoid(&mesh.positions, origin);
    // Skirts are left as they are: only the surface is cut.
    let surface = stitch::without_skirts(mesh, origin);
    let is_surface: std::collections::HashSet<[u32; 3]> =
        surface.indices.as_chunks::<3>().0.iter().copied().collect();
    let mut middles: HashMap<(u32, u32), u32> = HashMap::new();
    // The skirts' triangles, cut once the surface's border is.
    let mut walls: Vec<[u32; 3]> = Vec::new();
    let mut moved: Vec<f32> = Vec::new();
    let mut indices = Vec::with_capacity(mesh.indices.len() * 4);
    for t in mesh.indices.as_chunks::<3>().0 {
        if !is_surface.contains(t) {
            walls.push(*t);
            continue;
        }
        let mut middle = |a: u32, b: u32| -> u32 {
            *middles.entry((a.min(b), a.max(b))).or_insert_with(|| {
                let (pa, pb) = (
                    Vec3::from(out.positions[a as usize]),
                    Vec3::from(out.positions[b as usize]),
                );
                let (na, nb) = (
                    Vec3::from(normals[a as usize]),
                    Vec3::from(normals[b as usize]),
                );
                let meant = meant_middle(
                    origin,
                    pa,
                    pb,
                    (heights[a as usize] + heights[b as usize]) / 2.0,
                );
                // The middle of the patch's edge: a cubic through the two
                // ends, leaving each in its tangent plane.
                let near_a = (2.0 * pa + pb - (pb - pa).dot(na) * na) / 3.0;
                let near_b = (2.0 * pb + pa - (pa - pb).dot(nb) * nb) / 3.0;
                let curve = (pa + 3.0 * near_a + 3.0 * near_b + pb) / 8.0;
                let lift = if on_the_border(uvs[a as usize], uvs[b as usize]) {
                    Vec3::ZERO
                } else {
                    (curve - meant).clamp_length_max(bound)
                };
                moved.push(lift.length());
                let index = out.positions.len() as u32;
                out.positions.push((meant + lift).to_array());
                normals.push((na + nb).normalize_or_zero().to_array());
                let (ua, ub) = (uvs[a as usize], uvs[b as usize]);
                uvs.push([(ua[0] + ub[0]) / 2.0, (ua[1] + ub[1]) / 2.0]);
                index
            })
        };
        let (ab, bc, ca) = (middle(t[0], t[1]), middle(t[1], t[2]), middle(t[2], t[0]));
        indices.extend_from_slice(&[t[0], ab, ca, ab, t[1], bc, ca, bc, t[2], ab, bc, ca]);
    }
    // The cut edges by their ends' places too, for a skirt hung from
    // copies of the border's vertices.
    let place = |i: u32| mesh.positions[i as usize].map(f32::to_bits);
    let by_place: HashMap<([u32; 3], [u32; 3]), u32> = middles
        .iter()
        .map(|(&(a, b), &m)| {
            let (pa, pb) = (place(a), place(b));
            ((pa.min(pb), pa.max(pb)), m)
        })
        .collect();
    let middle_of = |a: u32, b: u32| {
        middles.get(&(a.min(b), a.max(b))).copied().or_else(|| {
            let (pa, pb) = (place(a), place(b));
            by_place.get(&(pa.min(pb), pa.max(pb))).copied()
        })
    };
    for t in &walls {
        indices.extend(hung_from_the_border(*t, middle_of));
    }
    done.triangles_after = indices.len() / 3;
    done.furthest = moved.iter().copied().fold(0.0, f32::max);
    done.mean = moved.iter().sum::<f32>() / moved.len().max(1) as f32;
    out.indices = indices;
    out.uvs = Some(uvs);
    out.normals = Some(normals);
    (out, done)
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
            bound: None,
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
                bound: None,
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
