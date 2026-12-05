// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film's tiles, stitched frame by frame.
//!
//! The rule is the engine's (`tuile_core::stitch`): from the tiles a frame
//! draws, which edge each one takes. A film's part is bookkeeping — a pack
//! is not re-baked and says nothing of neighbours, so each frame's selection
//! is planned as it is drawn, and a renderer is told which of its resident
//! tiles have a different neighbourhood than the frame before: the strips to
//! upload, and the mesh again when it gains or loses vertices on an edge.
//!
//! Free of any GPU, so a browser worker and a headless binary stitch alike.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use glam::DVec3;
use tuile_core::content::{DecodedMesh, MaterialDesc};
use tuile_core::source::TileId;
use tuile_core::stitch::{self, Edges, Stitch};

use tuile_core::geo::Geodetic;

use crate::ground::{indices_of, middle_of, place_of, places_of, positions_of, Drawn, Part};
use crate::{Mesh, TileKey};

struct Held {
    at: (u32, u64, u64),
    source: u32,
    /// The tile as it entered: held once, and shared with the grounds that
    /// read it where a plan leaves it ([`crate::ground::Part`]).
    mesh: Arc<DecodedMesh>,
    factor: [f32; 4],
    edges: Edges,
    /// What the renderer was last told.
    told: Stitch,
    /// The tile as a ground reads it ([`crate::ground::Ground`]): as it
    /// entered, and as drawn by `told`. Each is built the first time it is
    /// asked for and kept while what it is built from stays: the second
    /// is let go when `told` changes, both when the tile enters again.
    ground: [OnceLock<Arc<Drawn>>; 2],
    /// Where each vertex of `mesh` is, as a ground reads it
    /// ([`crate::ground::place_of`]): worked out the first time a ground is
    /// built of the tile, and read again for every vertex a plan leaves
    /// where it was — a plan moves the vertices within a band of the sides
    /// it corrects and adds some on them; the others, and their
    /// trigonometry, stay.
    places: OnceLock<Arc<[Geodetic]>>,
}

impl Held {
    fn heap_bytes(&self) -> usize {
        heap_bytes(&self.mesh)
            + self
                .edges
                .sides
                .iter()
                .map(|side| std::mem::size_of_val(side.as_slice()))
                .sum::<usize>()
            + self
                .ground
                .iter()
                .filter_map(OnceLock::get)
                .map(|drawn| drawn.own_bytes())
                .sum::<usize>()
            + self
                .places
                .get()
                .map_or(0, |places| std::mem::size_of_val(&places[..]))
    }
}

/// A tile on its way into a [`Stitching`]: everything entering it works
/// out, worked out ([`Stitching::entering`]) — on any thread, since it
/// reads nothing of the stitching — and taken in by
/// [`Stitching::admit`].
pub struct Entering {
    key: TileKey,
    held: Held,
}

/// Which of [`Held::ground`] is the tile drawn by `told`.
const STITCHED: usize = 1;

/// Whether two plans move a tile's sides alike, bit for bit: their knots,
/// and which sides are pinned.
fn same_knots(a: &Stitch, b: &Stitch) -> bool {
    let pinned = |s: &Stitch| s.pins.each_ref().map(|p| p.is_empty());
    pinned(a) == pinned(b)
        && a.sides.iter().zip(&b.sides).all(|(a, b)| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    a.along.to_bits() == b.along.to_bits()
                        && a.delta.map(f32::to_bits) == b.delta.map(f32::to_bits)
                })
        })
}

/// Whether two plans give a tile the same vertices, where they are, bit for
/// bit: the ones it gains, and the pins of its sides.
fn same_vertices(a: &Stitch, b: &Stitch) -> bool {
    let inserts = a.inserts.iter().zip(&b.inserts).all(|(a, b)| {
        a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| {
                a.along.to_bits() == b.along.to_bits()
                    && a.local.map(f32::to_bits) == b.local.map(f32::to_bits)
            })
    });
    inserts
        && a.pins.iter().zip(&b.pins).all(|(a, b)| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    a.along.to_bits() == b.along.to_bits()
                        && a.local.map(f32::to_bits) == b.local.map(f32::to_bits)
                        && a.normal.map(f32::to_bits) == b.normal.map(f32::to_bits)
                        && a.lift.to_bits() == b.lift.to_bits()
                })
        })
}

/// What a renderer does for one tile before it draws the frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Restitch {
    pub key: TileKey,
    /// The tile's mesh with the vertices its neighbours give it and its
    /// pinned sides on their pins (`stitch::drawn_mesh`), when those
    /// changed: to upload in place of the one it holds.
    pub mesh: Option<Mesh>,
    /// With `mesh`: how far the ground is above each of its vertices,
    /// little-endian floats (`stitch::drawn_with_lifts`) — what the air
    /// adds to the height it reads at a vertex a pin put on the finest
    /// tile's vertex there: the pin's rounding. Empty without a mesh.
    pub lifts: Vec<u8>,
    /// `Stitch::packed`: the strips its vertex stages read.
    pub strips: Vec<[f32; 4]>,
    /// The furthest any vertex moves, in metres.
    pub reach: f32,
}

/// The tiles a film holds, and how each was last stitched.
pub struct Stitching {
    band: f32,
    held: HashMap<TileKey, Held>,
    /// The selection last planned: a frame that draws the same tiles has
    /// the same plan, and is not planned again.
    planned: Vec<TileKey>,
}

impl Default for Stitching {
    fn default() -> Self {
        Self::new(stitch::BAND)
    }
}

fn f32s<const N: usize>(bytes: &[u8]) -> Vec<[f32; N]> {
    bytes
        .chunks_exact(4 * N)
        .map(|v| {
            std::array::from_fn(|k| {
                f32::from_le_bytes([v[4 * k], v[4 * k + 1], v[4 * k + 2], v[4 * k + 3]])
            })
        })
        .collect()
}

/// A film's mesh as the engine's functions read one.
pub fn decoded(mesh: &Mesh) -> DecodedMesh {
    DecodedMesh {
        positions: f32s::<3>(&mesh.positions),
        normals: (!mesh.normals.is_empty()).then(|| f32s::<3>(&mesh.normals)),
        uvs: (!mesh.uvs.is_empty()).then(|| f32s::<2>(&mesh.uvs)),
        indices: mesh
            .indices
            .as_chunks::<4>()
            .0
            .iter()
            .take(mesh.index_count as usize)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
        material: MaterialDesc::default(),
    }
}

/// The other way: the bytes a renderer uploads.
pub fn encoded(mesh: &DecodedMesh, origin_ecef: [f64; 3], base_color_factor: [f32; 4]) -> Mesh {
    let le = |values: &mut dyn Iterator<Item = f32>| values.flat_map(f32::to_le_bytes).collect();
    Mesh {
        origin_ecef,
        positions: le(&mut mesh.positions.iter().flatten().copied()),
        normals: mesh
            .normals
            .as_ref()
            .map(|n| le(&mut n.iter().flatten().copied()))
            .unwrap_or_default(),
        uvs: mesh
            .uvs
            .as_ref()
            .map(|uv| le(&mut uv.iter().flatten().copied()))
            .unwrap_or_default(),
        indices: mesh.indices.iter().flat_map(|i| i.to_le_bytes()).collect(),
        index_count: mesh.indices.len() as u32,
        base_color_factor,
        // A decoded mesh says nothing of water: the caller that had the
        // tile's mask puts it back.
        water: None,
    }
}

/// The bytes `mesh`'s vertices and indices hold.
pub fn heap_bytes(mesh: &DecodedMesh) -> usize {
    use std::mem::size_of_val;
    size_of_val(mesh.positions.as_slice())
        + mesh.normals.as_deref().map_or(0, size_of_val)
        + mesh.uvs.as_deref().map_or(0, size_of_val)
        + size_of_val(mesh.indices.as_slice())
}

impl Stitching {
    /// The bytes the meshes and edges it holds take, and the tiles it keeps
    /// for the grounds read off it.
    pub fn heap_bytes(&self) -> usize {
        self.held.values().map(Held::heap_bytes).sum()
    }

    /// [`Self::heap_bytes`] of one tile: 0 for a tile not held.
    pub fn held_bytes(&self, key: &TileKey) -> usize {
        self.held.get(key).map_or(0, Held::heap_bytes)
    }

    /// With corrections reaching `band` of a tile inward.
    pub fn new(band: f32) -> Self {
        Self {
            band,
            held: HashMap::new(),
            planned: Vec::new(),
        }
    }

    pub fn band(&self) -> f32 {
        self.band
    }

    /// A tile enters, with the mesh the renderer is handed. `source` is the
    /// level of the terrain its surface is from, when the pack says.
    pub fn enter(&mut self, key: TileKey, source: Option<u32>, mesh: &Mesh) {
        self.admit(Self::entering(key, source, mesh));
    }

    /// What [`Self::enter`] works out of a tile, before it takes it in.
    pub fn entering(key: TileKey, source: Option<u32>, mesh: &Mesh) -> Entering {
        let at = TileId(key.id).terrain_coord();
        let decoded = decoded(mesh);
        let edges = match &decoded.uvs {
            Some(uvs) => Edges::of_vertices_lit(
                DVec3::from_array(mesh.origin_ecef),
                &decoded.positions,
                uvs,
                decoded.normals.as_deref(),
            ),
            None => Edges::default(),
        };
        Entering {
            key,
            held: Held {
                at,
                source: source.unwrap_or(at.0),
                mesh: Arc::new(decoded),
                factor: mesh.base_color_factor,
                edges,
                told: Stitch::default(),
                ground: Default::default(),
                places: OnceLock::new(),
            },
        }
    }

    /// Takes in a tile [`Self::entering`] worked out: [`Self::enter`].
    pub fn admit(&mut self, entering: Entering) {
        self.held.insert(entering.key, entering.held);
        // A tile that enters is one the last plan did not know.
        self.planned.clear();
    }

    /// Whether `key` is held.
    pub fn holds(&self, key: &TileKey) -> bool {
        self.held.contains_key(key)
    }

    /// How many tiles it holds.
    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// The mesh of `key` as the stitch pass leaves it for the frame last
    /// planned, about its origin: split where the plan gives it vertices,
    /// its pinned sides on their pins, every other vertex moved by
    /// `Stitch::offset` — the shaders' arithmetic, on the CPU. `None` for a
    /// tile not held.
    pub fn drawn(&self, key: &TileKey) -> Option<(DVec3, DecodedMesh)> {
        let held = self.held.get(key)?;
        Some((held.edges.origin, self.drawn_mesh(held)))
    }

    fn drawn_mesh(&self, held: &Held) -> DecodedMesh {
        let mut mesh = if held.told.inserts.iter().all(Vec::is_empty)
            && held.told.pins.iter().all(Vec::is_empty)
        {
            DecodedMesh::clone(&held.mesh)
        } else {
            stitch::drawn_mesh(&held.mesh, held.edges.origin, &held.told)
        };
        self.offset(held, &mut mesh.positions, mesh.uvs.as_deref());
        mesh
    }

    /// `positions` moved as `held.told` moves them, by the vertices' `uvs`.
    fn offset(&self, held: &Held, positions: &mut [[f32; 3]], uvs: Option<&[[f32; 2]]>) {
        if held.told.is_nothing() {
            return;
        }
        if let Some(uvs) = uvs {
            for (p, uv) in positions.iter_mut().zip(uvs) {
                *p = (glam::Vec3::from(*p) + held.told.offset(*uv, self.band)).to_array();
            }
        }
    }

    /// Tile `key` as a ground reads it: drawn as last planned when
    /// `stitched` ([`Self::drawn`]), as it entered otherwise. Built once and
    /// shared until the tile's mesh changes. `None` for a tile not held.
    ///
    /// A plan that moves nothing draws the tile as it entered, and the two
    /// are then one build.
    pub(crate) fn ground(&self, key: &TileKey, stitched: bool) -> Option<Arc<Drawn>> {
        let held = self.held.get(key)?;
        let stitched = stitched && !held.told.is_nothing();
        let kept = &held.ground[usize::from(stitched)];
        Some(Arc::clone(kept.get_or_init(|| {
            tuile_core::metrics::metrics().ground_tiles.inc();
            let mesh = &held.mesh;
            let origin = held.edges.origin;
            let entered = held
                .places
                .get_or_init(|| places_of(key, origin, &mesh.positions).into());
            // The mesh as it entered is read where it is, not copied: a
            // tile drawn as it entered is the one mesh held.
            if !stitched {
                return Arc::new(Drawn::placed(
                    key,
                    origin,
                    Part::entered(mesh, positions_of),
                    Part::entered(mesh, indices_of),
                    entered,
                ));
            }
            let (positions, indices) = if held.told.inserts.iter().all(Vec::is_empty) {
                // As `drawn_mesh`, without copying what heights do not read:
                // the vertices move, the triangles are the mesh's own.
                let mut positions = mesh.positions.clone();
                self.offset(held, &mut positions, mesh.uvs.as_deref());
                (Part::from(positions), Part::entered(mesh, indices_of))
            } else {
                let drawn = self.drawn_mesh(held);
                (Part::from(drawn.positions), Part::from(drawn.indices))
            };
            // A vertex the plan left where it was — the same bits — is
            // where it was: its place is read, not worked out again. A
            // plan's inserts come after the mesh's own vertices.
            let middle = middle_of(key);
            let places: Vec<Geodetic> = positions
                .iter()
                .enumerate()
                .map(|(i, p)| match (mesh.positions.get(i), entered.get(i)) {
                    (Some(was), Some(place)) if was.map(f32::to_bits) == p.map(f32::to_bits) => {
                        *place
                    }
                    _ => place_of(middle, origin, *p),
                })
                .collect();
            Arc::new(Drawn::placed(key, origin, positions, indices, &places))
        })))
    }

    /// Whether [`Self::ground`] of `key` is built — or not to be, the tile
    /// not being held.
    pub(crate) fn is_built(&self, key: &TileKey, stitched: bool) -> bool {
        self.held.get(key).is_none_or(|held| {
            let stitched = stitched && !held.told.is_nothing();
            held.ground[usize::from(stitched)].get().is_some()
        })
    }

    /// The mesh of `key` as it entered, about its origin: as drawn when
    /// nothing is stitched. `None` for a tile not held.
    pub fn held(&self, key: &TileKey) -> Option<(DVec3, &DecodedMesh)> {
        let held = self.held.get(key)?;
        Some((held.edges.origin, &*held.mesh))
    }

    pub fn leave(&mut self, key: &TileKey) {
        self.held.remove(key);
    }

    /// Whether [`Self::frame`] has anything to work out for `selection`.
    pub fn is_planned(&self, selection: &[TileKey]) -> bool {
        self.planned == selection
    }

    /// Plans the frame that draws `selection`, and says what changed since
    /// the renderer was last told — in the selection's order.
    pub fn frame(&mut self, selection: &[TileKey]) -> Vec<Restitch> {
        if self.is_planned(selection) {
            return Vec::new();
        }
        self.planned = selection.to_vec();
        let drawn: Vec<(TileKey, &Held)> = selection
            .iter()
            .filter_map(|key| Some((*key, self.held.get(key)?)))
            .collect();
        let tiles: Vec<stitch::Tile<'_>> = drawn
            .iter()
            .map(|(_, held)| stitch::Tile {
                level: held.at.0,
                x: held.at.1,
                y: held.at.2,
                source: held.source,
                edges: &held.edges,
            })
            .collect();
        let plans = stitch::plan(&tiles, (2, 1), self.band);
        let keys: Vec<TileKey> = drawn.iter().map(|(key, _)| *key).collect();
        let mut told = Vec::new();
        for (key, plan) in keys.into_iter().zip(plans) {
            let Some(held) = self.held.get_mut(&key) else {
                continue;
            };
            // What is across a side is told for the record; a renderer has
            // work only when a strip or a vertex changes — compared bit for
            // bit, so that what a tile is drawn by is its last plan's,
            // whatever plans came before.
            let (moves, splits) = (
                !same_knots(&held.told, &plan),
                !same_vertices(&held.told, &plan),
            );
            if moves || splits {
                let (mesh, lifts) = if splits {
                    let (drawn, lifts) =
                        stitch::drawn_with_lifts(&held.mesh, held.edges.origin, &plan);
                    (
                        Some(encoded(&drawn, held.edges.origin.to_array(), held.factor)),
                        lifts.iter().flat_map(|l| l.to_le_bytes()).collect(),
                    )
                } else {
                    (None, Vec::new())
                };
                let reach = plan
                    .sides
                    .iter()
                    .flatten()
                    .map(|k| glam::Vec3::from(k.delta).length())
                    .fold(0.0, f32::max);
                told.push(Restitch {
                    key,
                    mesh,
                    lifts,
                    strips: plan.packed(),
                    reach,
                });
                held.ground[STITCHED].take();
            }
            held.told = plan;
        }
        told
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_core::geo::{geodetic_to_ecef, Geodetic};

    /// **A plan that changes only a pin's normal gives the tile its mesh
    /// again**: the normal is part of what a vertex is drawn with, so two
    /// plans that light a pinned vertex apart are not the same vertices.
    #[test]
    fn a_pin_lit_otherwise_is_another_vertex() {
        let pin = |normal: [f32; 3]| stitch::Pin {
            along: 0.5,
            local: [1.0, 2.0, 3.0],
            normal,
            lift: 0.0,
        };
        let with = |normal: [f32; 3]| Stitch {
            pins: [vec![pin(normal)], Vec::new(), Vec::new(), Vec::new()],
            ..Stitch::default()
        };
        let (a, b) = (with([0.0, 0.0, 1.0]), with([0.0, 0.6, 0.8]));
        assert!(same_vertices(&a, &a.clone()));
        assert!(
            !same_vertices(&a, &b),
            "a pin lit otherwise was taken for the same vertex"
        );
    }

    /// Tile `level/x/y` as four vertices over flat ground at `height`.
    fn flat(level: u32, x: u64, y: u64, height: f64) -> (TileKey, Mesh) {
        use std::f64::consts::PI;
        let size = PI / 2f64.powi(level as i32);
        let at = |u: f64, north: f64| {
            geodetic_to_ecef(Geodetic {
                lon: -PI + (x as f64 + u) * size,
                lat: -PI / 2.0 + (y as f64 + north) * size,
                height,
            })
        };
        let origin = at(0.5, 0.5);
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
        let mesh = DecodedMesh {
            positions: corners
                .iter()
                .map(|(u, n)| (at(*u, *n) - origin).as_vec3().to_array())
                .collect(),
            normals: None,
            uvs: Some(
                corners
                    .iter()
                    .map(|(u, n)| [*u as f32, 1.0 - *n as f32])
                    .collect(),
            ),
            indices: vec![0, 1, 2, 2, 1, 3],
            material: MaterialDesc::default(),
        };
        (
            TileKey {
                id: TileId::from_terrain(level, x, y).0,
                drape: 0,
            },
            encoded(&mesh, origin.to_array(), [1.0; 4]),
        )
    }

    /// **A tile is held once.** The ground read off a tile as it entered is
    /// that tile's mesh, not a copy of it: building it adds what a ground
    /// reads it by — the cells its triangles are listed in, the places of
    /// its vertices — and none of its vertices or triangles. A tile drawn
    /// moved by a plan shares its triangles likewise.
    #[test]
    fn a_ground_read_off_a_tile_shares_its_mesh() {
        let (key, mesh) = flat(9, 300, 200, 250.0);
        let mut stitching = Stitching::default();
        stitching.enter(key, None, &mesh);
        let entered = stitching.held_bytes(&key);
        let (_, held) = stitching.held(&key).expect("held");
        let mesh_bytes = std::mem::size_of_val(held.positions.as_slice())
            + std::mem::size_of_val(held.indices.as_slice());
        let ground = stitching.ground(&key, false).expect("held");
        let built = stitching.held_bytes(&key);
        let places = std::mem::size_of::<Geodetic>() * held.positions.len();
        assert_eq!(
            built - entered,
            ground.own_bytes() + places,
            "the ground adds its own bytes and its places"
        );
        assert_eq!(
            ground.heap_bytes() - ground.own_bytes(),
            mesh_bytes,
            "none of its vertices or triangles is copied"
        );
    }

    #[test]
    fn a_renderer_is_told_only_what_changed() {
        // A level-14 tile, and east of it two level-15 tiles 5 m higher.
        let (coarse, coarse_mesh) = flat(14, 9000, 6200, 100.0);
        let (south, south_mesh) = flat(15, 18002, 12400, 105.0);
        let (north, north_mesh) = flat(15, 18002, 12401, 105.0);
        let mut stitching = Stitching::default();
        stitching.enter(coarse, None, &coarse_mesh);
        stitching.enter(south, None, &south_mesh);
        stitching.enter(north, None, &north_mesh);

        // Alone, the fine tiles have nothing to meet but each other, at
        // one height: no edge moves, and nothing is told.
        assert!(stitching.frame(&[south, north]).is_empty());

        // With the coarse tile drawn, it comes up to the fine ones, which
        // stay where they are: only it is told — and it gains the vertex
        // where the two fine ones meet.
        let told = stitching.frame(&[coarse, south, north]);
        assert_eq!(told.len(), 1);
        let of = |key: TileKey| told.iter().find(|t| t.key == key).expect("told");
        // 5 m, and the few centimetres the coarse tile's straight edge is
        // under the curve of the Earth.
        assert!((of(coarse).reach - 5.0).abs() < 0.1, "{}", of(coarse).reach);
        let gained = of(coarse).mesh.as_ref().expect("a vertex more");
        assert_eq!(gained.positions.len(), 5 * 12);
        assert_eq!(gained.index_count, 9);

        // The same selection again: nothing is planned, nothing is told.
        assert!(stitching.is_planned(&[coarse, south, north]));
        assert!(stitching.frame(&[coarse, south, north]).is_empty());

        // The coarse tile no longer drawn: the fine ones were never moved,
        // and nothing is told.
        assert!(stitching.frame(&[south, north]).is_empty());
    }
}
