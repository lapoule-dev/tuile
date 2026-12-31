// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tile's mesh made to read as smooth ground: the shared layers' rule
//! ([`tuile_core::smoothing`]), re-exported where the film has always
//! found it. See `docs/explorations/terrain-smoothing.md`.
//!
//! - **Shading** gives a mesh a normal a vertex — the mean of the faces
//!   round it, weighed by their area — for the resolve to interpolate. No
//!   vertex moves: 0 m from the source's surface.
//! - **Geometry** cuts every triangle in four. A new vertex stands on the
//!   ground its edge means — its ends' heights over the ellipsoid carried to
//!   its middle, not the chord between them, which on a coarse tile runs
//!   kilometres under the ground — then is lifted towards the curved patch
//!   the vertex normals describe (a point-normal triangle's edge) by no more
//!   than a bound, in metres. The source's vertices stay where they are; an
//!   edge on the tile's border is not lifted, so that two tiles still meet
//!   on one line: the ground it means is its two ends' alone, the same for
//!   both tiles. A skirt is cut where its border is, at the same vertex, so
//!   that it still hangs from the border with no opening between.
//!
//! Both are a step at tile load, on the CPU: a draw-time shader cannot add
//! triangles on this renderer's targets, which have no tessellation stage.

pub use tuile_core::smoothing::{smooth, vertex_normals, Smooth, Smoothed, DEFAULT_BOUND_M};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use glam::{DVec3, Vec3};
    use tuile_core::content::DecodedMesh;
    use tuile_core::content::MaterialDesc;
    use tuile_core::stitch;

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
    fn off_is_the_mesh_as_it_came() {
        let mesh = ridge();
        let (same, done) = smooth(&mesh, ORIGIN, Smooth::Off);
        assert_eq!(same.positions, mesh.positions);
        assert_eq!(same.indices, mesh.indices);
        assert!(same.normals.is_none());
        assert_eq!(done.triangles_after, 8);
    }

    #[test]
    fn shading_moves_nothing_and_gives_every_vertex_a_normal() {
        let mesh = ridge();
        let (shaded, done) = smooth(&mesh, ORIGIN, Smooth::Shading);
        assert_eq!(shaded.positions, mesh.positions);
        assert_eq!(shaded.indices, mesh.indices);
        assert_eq!(done.furthest, 0.0);
        let normals = shaded.normals.expect("normals");
        // On the ridge the two slopes' mean: straight up.
        assert!(
            Vec3::from(normals[4]).dot(Vec3::Z) > 0.999,
            "{:?}",
            normals[4]
        );
        // On a slope, the slope's own.
        assert!(normals[3][0] < -0.2, "{:?}", normals[3]);
    }

    /// The ellipsoid's eastern root tile as ground — 32 × 32 quads of 5.6°,
    /// every vertex at height 0 — and its origin.
    fn ellipsoid_root() -> (DecodedMesh, DVec3) {
        use tuile_terrain::{Ellipsoid, GeographicTilingScheme, TileCoord};
        let coord = TileCoord::new(0, 1, 0);
        let quantized = tuile_terrain::decode(&Ellipsoid::tile(coord)).expect("decode");
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let content = tuile_terrain::to_ground(&quantized, &rect);
        (content.meshes[0].clone(), content.local_origin_ecef)
    }

    /// A new vertex of coarse ground stands on the ground its edge means —
    /// its ends' heights over the ellipsoid carried to its middle — not on
    /// the chord between them, which runs 7.6 km under the ground at the
    /// middle of a quad's side of 5.6°. The air reads every vertex as
    /// ground: a vertex kilometres under it put kilometres of sea-level air
    /// under the middle of every side, and the whole Earth seen from far
    /// came out veiled in a lattice of the quads.
    #[test]
    fn geometry_cuts_coarse_ground_on_the_ground_its_edges_mean() {
        use tuile_core::geo::ecef_to_geodetic;
        let (mesh, origin) = ellipsoid_root();
        let bound = DEFAULT_BOUND_M;
        let (round, done) = smooth(&mesh, origin, Smooth::Geometry { bound });
        let height = |p: &[f32; 3]| ecef_to_geodetic(origin + Vec3::from(*p).as_dvec3()).height;
        let (mut new, mut furthest) = (0usize, 0.0f64);
        for p in &round.positions[mesh.positions.len()..] {
            new += 1;
            furthest = furthest.max(height(p).abs());
        }
        assert!(new > 1000, "{new} vertices added");
        // The bound, and a metre of f32 at the tile's scale (its vertices
        // are up to 9 000 km from its origin).
        assert!(
            furthest <= f64::from(bound) + 1.0,
            "a new vertex {furthest:.1} m off the ground its edge means ({done:?})"
        );
        // What smoothing reports is the lift the ground shows.
        assert!(
            (f64::from(done.furthest) - furthest).abs() <= 1.0,
            "reported {} m, the ground shows {furthest:.1} m",
            done.furthest
        );
    }

    /// The ellipsoid's tile `coord` as ground, skirts hung, and its origin.
    fn ellipsoid_tile(coord: tuile_terrain::TileCoord) -> (DecodedMesh, DVec3) {
        use tuile_terrain::{Ellipsoid, GeographicTilingScheme};
        let quantized = tuile_terrain::decode(&Ellipsoid::tile(coord)).expect("decode");
        let rect = GeographicTilingScheme::default().tile_rect(coord);
        let mut content = tuile_terrain::to_ground(&quantized, &rect);
        // The skirts ride apart from the surface (`to_ground`): hung back
        // under it, as a pack baked for a host with no stitch has them.
        tuile_terrain::hang_apart(&mut content);
        (content.meshes[0].clone(), content.local_origin_ecef)
    }

    /// A vertex's place, bit for bit.
    type Place = [u32; 3];

    /// Edges, each its two ends' places, lower first.
    type Edges = std::collections::BTreeSet<(Place, Place)>;

    /// A mesh's surface border — the edges of one surface triangle only,
    /// by index — and its skirts' tops — the edges of a skirt's triangle
    /// between two places of the surface's vertices; both as places, so
    /// that a skirt hung from copies of the border's vertices counts as
    /// hung.
    fn border_and_skirt_tops(mesh: &DecodedMesh, origin: DVec3) -> (Edges, Edges) {
        let surface = stitch::without_skirts(mesh, origin);
        let triangles = |indices: &[u32]| indices.as_chunks::<3>().0.to_vec();
        let on_surface: std::collections::HashSet<[u32; 3]> =
            triangles(&surface.indices).into_iter().collect();
        let place = |i: u32| mesh.positions[i as usize].map(f32::to_bits);
        let places: std::collections::HashSet<Place> =
            surface.indices.iter().map(|i| place(*i)).collect();
        let at = move |(a, b): (u32, u32)| {
            let (pa, pb) = (place(a), place(b));
            (pa.min(pb), pa.max(pb))
        };
        let edges = |t: [u32; 3]| {
            (0..3).map(move |k| {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                (a.min(b), a.max(b))
            })
        };
        let mut uses: HashMap<(u32, u32), usize> = HashMap::new();
        for t in &on_surface {
            for e in edges(*t) {
                *uses.entry(e).or_default() += 1;
            }
        }
        let border = uses
            .into_iter()
            .filter(|(_, n)| *n == 1)
            .map(|(e, _)| at(e))
            .collect();
        let tops = triangles(&mesh.indices)
            .into_iter()
            .filter(|t| !on_surface.contains(t))
            .flat_map(edges)
            .map(at)
            .filter(|(a, b)| places.contains(a) && places.contains(b))
            .collect();
        (border, tops)
    }

    /// `mesh` with every skirt's top on copies of the border's vertices, at
    /// the same places, as a mesh that states its skirts apart would have.
    fn skirts_on_copies(mesh: &DecodedMesh, origin: DVec3) -> DecodedMesh {
        let surface = stitch::without_skirts(mesh, origin);
        let on_surface: std::collections::HashSet<[u32; 3]> =
            surface.indices.as_chunks::<3>().0.iter().copied().collect();
        let of_surface: std::collections::HashSet<u32> = surface.indices.iter().copied().collect();
        let mut out = mesh.clone();
        let mut copies: HashMap<u32, u32> = HashMap::new();
        let mut indices = Vec::with_capacity(mesh.indices.len());
        for t in mesh.indices.as_chunks::<3>().0 {
            if on_surface.contains(t) {
                indices.extend_from_slice(t);
                continue;
            }
            for &i in t {
                if !of_surface.contains(&i) {
                    indices.push(i);
                    continue;
                }
                let copy = *copies.entry(i).or_insert_with(|| {
                    out.positions.push(mesh.positions[i as usize]);
                    if let (Some(uvs), Some(from)) = (out.uvs.as_mut(), mesh.uvs.as_ref()) {
                        uvs.push(from[i as usize]);
                    }
                    if let (Some(normals), Some(from)) =
                        (out.normals.as_mut(), mesh.normals.as_ref())
                    {
                        normals.push(from[i as usize]);
                    }
                    out.positions.len() as u32 - 1
                });
                indices.push(copy);
            }
        }
        assert!(!copies.is_empty(), "the tile has skirts on its border");
        out.indices = indices;
        out
    }

    /// A skirt hung from copies of the border's vertices — the same places,
    /// other indices — is cut where the border is, as one hung from the
    /// border's own.
    #[test]
    fn geometry_hangs_skirts_on_copies_of_the_border_as_it_is_cut() {
        use tuile_terrain::TileCoord;
        let (mesh, origin) = ellipsoid_tile(TileCoord::new(0, 1, 0));
        let mesh = skirts_on_copies(&mesh, origin);
        let (round, _) = smooth(
            &mesh,
            origin,
            Smooth::Geometry {
                bound: DEFAULT_BOUND_M,
            },
        );
        let (border, tops) = border_and_skirt_tops(&round, origin);
        let bare = border.difference(&tops).count();
        assert!(
            bare == 0,
            "{bare} of {} border edges with no skirt under them",
            border.len()
        );
    }

    /// Smoothed into geometry, a tile's skirts hang from its border vertex
    /// for vertex: every edge of the surface's border is the top of a skirt
    /// and every top of a skirt an edge of the border — the same vertices,
    /// so bit for bit the same places. A border cut and raised over a
    /// skirt left on its chord would open a slit under the tile, kilometres
    /// tall on a root tile, with nothing behind it. At a root tile and at a
    /// tile a few kilometres across.
    #[test]
    fn geometry_hangs_the_skirts_from_the_border_as_it_is_cut() {
        use tuile_terrain::TileCoord;
        for coord in [TileCoord::new(0, 1, 0), TileCoord::new(12, 4_300, 1_500)] {
            let (mesh, origin) = ellipsoid_tile(coord);
            let (round, _) = smooth(
                &mesh,
                origin,
                Smooth::Geometry {
                    bound: DEFAULT_BOUND_M,
                },
            );
            let (border, tops) = border_and_skirt_tops(&round, origin);
            // Its sides of 64 edges cut in two, by place: a root tile's
            // side on the pole is one place, and two at the least remain.
            assert!(
                border.len() >= 2 * 64,
                "{coord:?}: {} border edges",
                border.len()
            );
            let bare: Vec<_> = border.difference(&tops).take(3).collect();
            let loose: Vec<_> = tops.difference(&border).take(3).collect();
            assert!(
                bare.is_empty() && loose.is_empty(),
                "{coord:?}: border edges with no skirt {bare:?}, skirt tops off the border {loose:?}"
            );
        }
    }

    #[test]
    fn geometry_keeps_the_sources_vertices_and_its_bound() {
        let mesh = ridge();
        let (round, done) = smooth(&mesh, ORIGIN, Smooth::Geometry { bound: 1.5 });
        assert_eq!(round.positions[..9], mesh.positions[..]);
        assert_eq!(done.triangles_after, 32);
        assert!(
            done.furthest > 0.5 && done.furthest <= 1.5 + 1.0e-4,
            "{done:?}"
        );
        // Unbounded, the ridge's flanks bulge by more: the bound is what holds.
        let (_, free) = smooth(&mesh, ORIGIN, Smooth::Geometry { bound: 1.0e9 });
        assert!(free.furthest > 1.5, "{free:?}");
        // An edge of the tile's border is cut where its chord is.
        let uvs = round.uvs.expect("uvs");
        for (p, uv) in round.positions.iter().zip(&uvs).skip(9) {
            if uv[1] == 1.0 {
                assert_eq!(p[1], 0.0);
                let on_chord = if p[0] < 100.0 {
                    0.3 * p[0]
                } else {
                    0.3 * (200.0 - p[0])
                };
                assert!((p[2] - on_chord).abs() < 1.0e-3, "{p:?}");
            }
        }
    }
}
