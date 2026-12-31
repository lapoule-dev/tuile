// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One line where two drawn tiles meet.
//!
//! Two tiles that share a stretch of edge each state the ground along it from
//! their own data, and two levels of a source do not state the same ground:
//! metres apart along a line both sides place to the centimetre. This puts
//! them on one line, decided from the set of tiles a frame actually draws,
//! for every renderer alike — and nothing is hung under an edge: the ground
//! is closed by this alone (`docs/explorations/seams-without-skirts.md`).
//!
//! **The rule.** Tiles are ordered — by level, then by the level of the data
//! their surface is from, then by place — and the last is the *finest*.
//!
//! - A point of a line of the grid where drawn tiles have a vertex is where
//!   the finest tile with a vertex there has it: that vertex, as its source
//!   put it. A tile whose side only passes through the point — a straight
//!   segment between two vertices of its own — interpolates there, and never
//!   decides. Every tile with a vertex there puts it on that point, and
//!   every tile on the line is given a vertex wherever another has one it
//!   lacks — an edge of straight segments lies on another only where it
//!   bends at the same places.
//! - At a point where tiles' corners meet, the finest tile with a corner
//!   there says where the ground is, for all of them.
//!
//! So a tile's vertex moves only where a finer tile has a vertex at the same
//! point: the finer statement of the ground wins, and a coarse tile's chord
//! — kilometres under the ground in the middle of a side degrees long — is
//! never imposed on a finer tile's corner.
//!
//! Nothing else moves an edge, so the plan is a function of the drawn set
//! alone: the same selection gives the same numbers whatever order it comes
//! in, on every run.
//!
//! **One point, one number.** A point two tiles share is decided once, and
//! handed to each as a *pin*: its position about the tile's origin. A tile's
//! origin is on a lattice ([`LATTICE`]) and the pin on a grid fine enough
//! that the pin is that real number exactly, in `f32`, in every tile that
//! has it; placed against a frame's origin split the same way
//! ([`on_lattice`]), every tile hands the rasteriser the same bits for it.
//! Two triangle fans that share their edge to the bit leave no sample to
//! neither of them: no hair, no lap, nothing coplanar.
//!
//! **What a renderer is handed** ([`Stitch`], one a tile): the vertices to
//! add ([`Insert`]), the pins of the sides that meet another tile, and along
//! each side a short strip of [`Knot`]s — how far the edge is from where it
//! has to be, as a vector, piecewise linear along the side. Its mesh is
//! [`drawn_mesh`]: split, its pinned vertices on their pins. A vertex stage
//! adds [`Stitch::offset`] to each other vertex: the whole correction at the
//! edge, fading to nothing over [`BAND`] of the tile — the gradient that
//! keeps the edge row from hinging against the row inside it.
//!
//! [`displaced`] is the same arithmetic on the CPU, in `f32` as a shader does
//! it: what an instrument measures, and what a renderer with no vertex stage
//! of its own hands over.
//!
//! **A stand-in draws only what is missing.** An ancestor drawn in place of
//! tiles that have not landed is drawn beside the descendants that have,
//! never under them: [`plan_cut`] gives each drawn tile the cells of the
//! quadtree that are its own to draw ([`own_cells`]) — the whole tile when
//! no finer tile is drawn within it, otherwise its quadrants, down to where
//! a finer drawn tile begins — and cuts its mesh along their sides
//! ([`clipped`]): every triangle crossing a side is split on it, the new
//! vertex at the triangle's height there, on the meridian or parallel the
//! side is — each piece is the ancestor's surface over exactly its cell,
//! placed about its own origin as a tile of its size is. Each piece is a
//! tile of the plan — its level, its place, the level of its data the
//! ancestor's — so its sides are put on one line with the finer tiles
//! beside it like any other side, with one difference: a vertex the cut
//! made is on a chord of the ancestor's mesh, not a point its data states,
//! and never decides against a tile of finer data passing there
//! (`Grid::finer_through`). The ground drawn is the drawn tiles' ground,
//! each place by one surface: none twice, none left bare, none turned over,
//! nothing landed hidden.

use std::cell::RefCell;

/// The planner's maps: a few thousand small keys of its own, looked up for
/// every vertex of every edge drawn, whenever a tile lands. std's hasher is
/// made against keys an adversary chose, and was a third of the plan.
type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<Mixer>>;

/// Multiply and rotate, a word at a time.
#[derive(Default)]
struct Mixer(u64);

impl std::hash::Hasher for Mixer {
    fn finish(&self) -> u64 {
        // The table reads the top bits and the bottom ones.
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(u64::from(v));
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(26) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

use glam::{DVec3, Mat4, Vec3};

use crate::content::{DecodedMesh, DecodedTileContent};

/// How far into a tile an edge's correction reaches, as a part of the tile:
/// whole on the edge, none from here inward.
///
/// Chosen by measure. With no band the edge row alone moves and every
/// triangle against the edge turns by the whole step over one row — a crease
/// along the seam where there was a step. Over a quarter of the tile the same
/// step is a slope too gentle to see; see `a_band_spreads_the_hinge`.
pub const BAND: f32 = 0.25;

/// How near an edge a texture coordinate has to be to be on it. A shader
/// asks the same (`ON_THE_EDGE` in each renderer's stitching).
pub const ON_THE_EDGE: f32 = 1.0e-6;
/// Two places along an edge nearer than this, as a part of the edge, are one.
const SAME_PLACE: f64 = 1.0e-5;
/// A side nowhere further than this from where it has to be, in metres, and
/// with no vertex to gain, is left alone.
const NOTHING: f64 = 1.0e-4;

/// The lattice a stitched tile's origin is on, and a frame's render origin
/// is split on, in metres: a power of two.
///
/// A tile is placed against a frame by the difference of the two. Two
/// lattice points are that many metres apart times an integer, which `f32`
/// holds exactly up to 2²⁴ of them — 67 000 km at 4 m, past any eye that
/// sees the ground as more than a dot. So the placement adds no rounding of
/// its own, and a point two tiles hold exactly is placed to the same bits
/// by both ([`on_lattice`]).
pub const LATTICE: f64 = 4.0;

/// The lattice point nearest `at`.
///
/// What a terrain tile's origin is put on when its mesh is built, and what a
/// renderer places tiles against: a frame's render origin `r` is drawn as
/// `on_lattice(r)` plus what is left, `(on_lattice(r) − r)` in `f32`, added
/// after the tile's own placement — the same for every tile.
pub fn on_lattice(at: DVec3) -> DVec3 {
    (at / LATTICE).round() * LATTICE
}

/// A tile's placement against a frame whose render origin is `render`: its
/// model translation, `origin − on_lattice(render)`, and what every tile adds
/// after it, `on_lattice(render) − render`. For a tile whose origin is on
/// the lattice the first is exact.
pub fn placed(origin: DVec3, render: DVec3) -> (Vec3, Vec3) {
    let lattice = on_lattice(render);
    ((origin - lattice).as_vec3(), (lattice - render).as_vec3())
}

/// Where a texture coordinate is against a side: how far from it, and where
/// along it — northward along a west or east side, eastward along the others.
/// In `f32`, exactly as the shaders do it.
fn place(side: usize, uv: [f32; 2]) -> (f32, f32) {
    let (u, north) = (uv[0], 1.0 - uv[1]);
    match side {
        0 => (u, north),
        1 => (north, u),
        2 => (1.0 - u, north),
        _ => (1.0 - north, u),
    }
}

/// The texture coordinate of the place `along` a side, and where a shader
/// will find it along that side — not always `along` to the last bit.
fn on_side(side: usize, along: f32) -> ([f32; 2], f32) {
    let uv = match side {
        0 => [0.0, 1.0 - along],
        1 => [along, 1.0],
        2 => [1.0, 1.0 - along],
        _ => [along, 0.0],
    };
    (uv, place(side, uv).1)
}

/// A vertex of a tile's surface on one of its sides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Post {
    /// From 0 to 1 along the side.
    pub along: f32,
    /// As the mesh holds it: about the tile's origin.
    pub local: [f32; 3],
    /// Its normal as the mesh holds it; zero for a mesh that has none.
    pub normal: [f32; 3],
}

/// A tile's four sides as its mesh states them: the surface's vertices on
/// each, in order along it. West, south, east, north.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Edges {
    pub origin: DVec3,
    pub sides: [Vec<Post>; 4],
}

impl Edges {
    /// Of a tile's content. Empty — a tile nothing is stitched to — when the
    /// content is not placed by its origin alone.
    pub fn of(content: &DecodedTileContent) -> Self {
        Self::of_meshes(
            content.local_origin_ecef,
            content.transform_local,
            &content.meshes,
        )
    }

    /// Of a tile's meshes, placed about `origin` by `transform`: [`Self::of`]
    /// for meshes a renderer has prepared apart from their content — lit
    /// with their normals, say.
    pub fn of_meshes(origin: DVec3, transform: Mat4, meshes: &[DecodedMesh]) -> Self {
        if transform != Mat4::IDENTITY {
            return Self::default();
        }
        let mut edges = Self {
            origin,
            sides: Default::default(),
        };
        for mesh in meshes {
            if let Some(uvs) = &mesh.uvs {
                edges.gather(&mesh.positions, uvs, mesh.normals.as_deref());
            }
        }
        edges.settle();
        edges
    }

    /// Of one mesh's vertices about `origin`, with no normals.
    pub fn of_vertices(origin: DVec3, positions: &[[f32; 3]], uvs: &[[f32; 2]]) -> Self {
        Self::of_vertices_lit(origin, positions, uvs, None)
    }

    /// Of one mesh's vertices about `origin`, and their normals when it has
    /// them: what a point shared with a neighbour is lit by
    /// ([`Pin::normal`]).
    pub fn of_vertices_lit(
        origin: DVec3,
        positions: &[[f32; 3]],
        uvs: &[[f32; 2]],
        normals: Option<&[[f32; 3]]>,
    ) -> Self {
        let mut edges = Self {
            origin,
            sides: Default::default(),
        };
        edges.gather(positions, uvs, normals);
        edges.settle();
        edges
    }

    fn gather(&mut self, positions: &[[f32; 3]], uvs: &[[f32; 2]], normals: Option<&[[f32; 3]]>) {
        for (i, (p, uv)) in positions.iter().zip(uvs).enumerate() {
            let normal = normals.and_then(|n| n.get(i)).copied().unwrap_or([0.0; 3]);
            for (side, posts) in self.sides.iter_mut().enumerate() {
                let (across, along) = place(side, *uv);
                if across.abs() < ON_THE_EDGE {
                    posts.push(Post {
                        along,
                        local: *p,
                        normal,
                    });
                }
            }
        }
    }

    /// In order along each side; of the vertices at one place — the
    /// surface's and any wall's — the surface's, the furthest from the
    /// Earth's centre.
    fn settle(&mut self) {
        let origin = self.origin;
        let radius = |p: &Post| (origin + Vec3::from(p.local).as_dvec3()).length_squared();
        for posts in &mut self.sides {
            posts.sort_by(|a, b| a.along.total_cmp(&b.along));
            let mut kept: Vec<Post> = Vec::with_capacity(posts.len());
            for post in posts.drain(..) {
                match kept.last_mut() {
                    Some(last) if post.along == last.along => {
                        if radius(&post) > radius(last) {
                            *last = post;
                        }
                    }
                    _ => kept.push(post),
                }
            }
            *posts = kept;
        }
    }

    fn at(&self, post: &Post) -> DVec3 {
        self.origin + Vec3::from(post.local).as_dvec3()
    }

    /// Whether the tile's origin is on the [`LATTICE`]: whether a point can
    /// be handed to it exactly.
    pub fn on_the_lattice(&self) -> bool {
        self.origin.is_finite() && self.origin == on_lattice(self.origin)
    }

    /// Whether a side is stated from end to end.
    fn whole(&self, side: usize) -> bool {
        let posts = &self.sides[side];
        match (posts.first(), posts.last()) {
            (Some(first), Some(last)) => {
                posts.len() >= 2 && first.along <= ON_THE_EDGE && last.along >= 1.0 - ON_THE_EDGE
            }
            _ => false,
        }
    }

    /// The side's own line at `along`: on the segment between the two posts
    /// around it.
    fn on(&self, side: usize, along: f64) -> Option<DVec3> {
        let posts = &self.sides[side];
        let (first, last) = (posts.first()?, posts.last()?);
        if along <= f64::from(first.along) {
            return Some(self.at(first));
        }
        if along >= f64::from(last.along) {
            return Some(self.at(last));
        }
        let next = posts.partition_point(|p| f64::from(p.along) <= along);
        let (a, b) = (&posts[next - 1], &posts[next]);
        let t = (along - f64::from(a.along))
            / (f64::from(b.along) - f64::from(a.along)).max(f64::MIN_POSITIVE);
        Some(self.at(a).lerp(self.at(b), t))
    }

    /// The side's own normal at `along`, as its posts' normals interpolate
    /// along it; `None` where the mesh has no normals.
    fn normal_on(&self, side: usize, along: f64) -> Option<Vec3> {
        let posts = &self.sides[side];
        let (first, last) = (posts.first()?, posts.last()?);
        let normal = |p: &Post| Vec3::from(p.normal).try_normalize();
        if along <= f64::from(first.along) {
            return normal(first);
        }
        if along >= f64::from(last.along) {
            return normal(last);
        }
        let next = posts.partition_point(|p| f64::from(p.along) <= along);
        let (a, b) = (&posts[next - 1], &posts[next]);
        let t = (along - f64::from(a.along))
            / (f64::from(b.along) - f64::from(a.along)).max(f64::MIN_POSITIVE);
        Vec3::from(a.normal)
            .lerp(Vec3::from(b.normal), t as f32)
            .try_normalize()
    }

    /// Where the tile is in the geographic quadtree (two tiles across at
    /// level 0), read off its own corners: level, x, and y from the south.
    /// `None` for a mesh that is not a whole tile of that tree.
    ///
    /// For a consumer whose tile handles do not say: the geometry does.
    pub fn cell(&self) -> Option<(u32, u64, u64)> {
        use std::f64::consts::PI;
        if !(0..4).all(|side| self.whole(side)) {
            return None;
        }
        let south_west = crate::geo::ecef_to_geodetic(self.at(self.sides[0].first()?));
        let north_east = crate::geo::ecef_to_geodetic(self.at(self.sides[2].last()?));
        let height = north_east.lat - south_west.lat;
        if height.is_nan() || height <= 0.0 {
            return None;
        }
        let level = libm::log2(PI / height).round();
        if !(0.0..=40.0).contains(&level) {
            return None;
        }
        let size = PI / 2f64.powi(level as i32);
        let width = (north_east.lon - south_west.lon).rem_euclid(2.0 * PI);
        let (x, y) = (
            (south_west.lon + PI) / size,
            (south_west.lat + PI / 2.0) / size,
        );
        let near = |v: f64| (v - v.round()).abs() < 1.0e-3;
        let fits = near(x) && near(y) && (height / size - 1.0).abs() < 1.0e-3;
        // A tile on the antimeridian's east side spans to +π, which wraps.
        let wide = (width / size - 1.0).abs() < 1.0e-3 || (level == 0.0 && width.abs() < 1.0e-9);
        (fits && wide).then(|| {
            let across = 2u64 << level as u32;
            (level as u32, (x.round() as u64) % across, y.round() as u64)
        })
    }
}

/// One tile a frame draws.
#[derive(Debug, Clone, Copy)]
pub struct Tile<'a> {
    pub level: u32,
    pub x: u64,
    /// Counted from the south.
    pub y: u64,
    /// The level of the data its surface is from: its own, or an ancestor's
    /// it was cut from. A caller that does not know says `level`.
    pub source: u32,
    pub edges: &'a Edges,
}

/// How far an edge is from where it has to be, at one place along it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Knot {
    pub along: f32,
    /// In the Earth's axes, metres.
    pub delta: [f32; 3],
}

/// A vertex a mesh has to gain on a side, on its own edge as it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Insert {
    pub along: f32,
    pub local: [f32; 3],
}

/// Where a vertex of a side that meets another tile is drawn: the point the
/// tiles touching it share, about this tile's origin — exactly, in every
/// tile that has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pin {
    pub along: f32,
    pub local: [f32; 3],
    /// The normal every tile that has the point draws it with: the mean of
    /// what each tile touching it says there, so that two neighbours light
    /// their shared edge alike. Zero when no tile there has normals.
    pub normal: [f32; 3],
}

/// What stitching asks of one tile. See the module.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stitch {
    /// A side's correction: knots in order along it, linear between them.
    /// Empty for a side that stays where it is.
    pub sides: [Vec<Knot>; 4],
    pub inserts: [Vec<Insert>; 4],
    /// Each side's pins, in order along it — one for every vertex the side
    /// has once split — when the side meets another tile drawn and the
    /// tile's origin is on the lattice. A vertex on a pinned side is drawn
    /// at its pin, and no correction is added to it.
    pub pins: [Vec<Pin>; 4],
    /// The level of the coarsest tile drawn across each side, if any is.
    pub across: [Option<u32>; 4],
    /// For a tile finer tiles are drawn within: the pieces of it that are
    /// its own to draw, each stitched as a tile of its own ([`plan_cut`]).
    /// Its mesh is then those pieces ([`drawn_mesh`]), every correction
    /// already in their vertices: the tile's own sides, inserts and pins
    /// are empty, and a vertex stage adds nothing.
    pub cut: Option<Cut>,
}

/// A cell of the geographic quadtree: level, x, and y from the south.
pub type TileCell = (u32, u64, u64);

/// The pieces of a tile it draws when finer tiles are drawn within it: see
/// [`Stitch::cut`].
#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    /// The tile's own cell.
    pub cell: TileCell,
    /// The band the pieces' corrections reach over, as a part of a piece.
    pub band: f32,
    /// Each piece's cell, and how it is stitched to what is drawn beside it.
    /// None at all: finer tiles cover the whole tile, which draws nothing.
    pub pieces: Vec<(TileCell, Stitch)>,
}

fn weight(across: f32, band: f32) -> f32 {
    (1.0 - across / band).clamp(0.0, 1.0)
}

fn along_a_side(knots: &[Knot], s: f32) -> Vec3 {
    let (Some(first), Some(last)) = (knots.first(), knots.last()) else {
        return Vec3::ZERO;
    };
    let (mut low, mut high) = (0usize, knots.len());
    while low < high {
        let mid = (low + high) / 2;
        if knots[mid].along <= s {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low == 0 {
        return first.delta.into();
    }
    if low == knots.len() {
        return last.delta.into();
    }
    let (a, b) = (knots[low - 1], knots[low]);
    let t = (s - a.along) / (b.along - a.along);
    let (da, db) = (Vec3::from(a.delta), Vec3::from(b.delta));
    da + (db - da) * t
}

impl Stitch {
    /// Nothing to move, nothing to add and nothing pinned.
    pub fn is_nothing(&self) -> bool {
        self.sides.iter().all(Vec::is_empty)
            && self.inserts.iter().all(Vec::is_empty)
            && self.pins.iter().all(Vec::is_empty)
            && self.cut.is_none()
    }

    /// Whether the vertex at `uv` is on a pinned side: drawn at its pin.
    pub fn is_pinned(&self, uv: [f32; 2]) -> bool {
        (0..4).any(|side| !self.pins[side].is_empty() && place(side, uv).0.abs() < ON_THE_EDGE)
    }

    /// The correction at each corner — south-west, south-east, north-east,
    /// north-west — where both sides that meet there carry one.
    fn corners(&self) -> [Vec3; 4] {
        let [west, south, east, north] = &self.sides;
        let end = |a: &Vec<Knot>, b: &Vec<Knot>, of: Option<&Knot>| match of {
            Some(knot) if !a.is_empty() && !b.is_empty() => Vec3::from(knot.delta),
            _ => Vec3::ZERO,
        };
        [
            end(west, south, west.first()),
            end(south, east, south.last()),
            end(east, north, east.last()),
            end(north, west, west.last()),
        ]
    }

    /// How far the vertex at `uv` moves: nothing for a vertex on a pinned
    /// side, which is at its pin; otherwise each side's correction where the
    /// vertex is along it, weighed by how near that side it is, less what two
    /// sides both bring at the corner they share.
    ///
    /// `f32` throughout and operation for operation what the shaders compute
    /// (the stitching of each renderer), so that a mesh displaced here is the
    /// mesh a GPU draws.
    pub fn offset(&self, uv: [f32; 2], band: f32) -> Vec3 {
        if self.is_pinned(uv) {
            return Vec3::ZERO;
        }
        let (u, north) = (uv[0], 1.0 - uv[1]);
        let w = [
            weight(u, band),
            weight(north, band),
            weight(1.0 - u, band),
            weight(1.0 - north, band),
        ];
        if w == [0.0; 4] {
            return Vec3::ZERO;
        }
        let c = self.corners();
        w[0] * along_a_side(&self.sides[0], north)
            + w[1] * along_a_side(&self.sides[1], u)
            + w[2] * along_a_side(&self.sides[2], north)
            + w[3] * along_a_side(&self.sides[3], u)
            - (w[0] * w[1]) * c[0]
            - (w[1] * w[2]) * c[1]
            - (w[2] * w[3]) * c[2]
            - (w[3] * w[0]) * c[3]
    }

    /// The strips as a renderer uploads them, four numbers a row: how many
    /// knots each side has, where each side's begin, the four corners'
    /// corrections, whether each side is pinned (1 in the first number of
    /// its row), then the knots — where along, and the correction.
    pub fn packed(&self) -> Vec<[f32; 4]> {
        let mut rows = vec![[0.0f32; 4]; 10];
        let mut start = 10usize;
        for (side, knots) in self.sides.iter().enumerate() {
            rows[0][side] = knots.len() as f32;
            rows[1][side] = start as f32;
            start += knots.len();
        }
        for (row, corner) in rows[2..6].iter_mut().zip(self.corners()) {
            *row = [corner.x, corner.y, corner.z, 0.0];
        }
        for (row, pins) in rows[6..10].iter_mut().zip(&self.pins) {
            row[0] = f32::from(u8::from(!pins.is_empty()));
        }
        rows.extend(
            self.sides
                .iter()
                .flatten()
                .map(|k| [k.along, k.delta[0], k.delta[1], k.delta[2]]),
        );
        rows
    }
}

/// The corrections a tile's band is drawn with: each side's knots and the
/// four corners', as a vertex stage reads them from [`Stitch::packed`].
///
/// A band part-way from one plan's strips to another's is strips too: the
/// knots of both, each side's correction mixed where each of them is, and
/// the corners mixed ([`Strips::between`]). A vertex's offset is linear in
/// the knots' corrections and the corners', so the mixed strips move every
/// vertex exactly as far as mixing the two offsets would: a band whose plan
/// changes while it is part-way goes on from where it is drawn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Strips {
    pub sides: [Vec<Knot>; 4],
    pub corners: [[f32; 3]; 4],
}

impl Strips {
    /// The strips a plan is drawn with.
    pub fn of(stitch: &Stitch) -> Self {
        Self {
            sides: stitch.sides.clone(),
            corners: stitch.corners().map(|c| c.to_array()),
        }
    }

    /// The strips `m` of the way from `a` to `b`.
    pub fn between(a: &Strips, b: &Strips, m: f32) -> Self {
        let sides = std::array::from_fn(|side| {
            let mut at: Vec<f32> = a.sides[side]
                .iter()
                .chain(&b.sides[side])
                .map(|k| k.along)
                .collect();
            at.sort_by(f32::total_cmp);
            at.dedup();
            at.into_iter()
                .map(|along| Knot {
                    along,
                    delta: along_a_side(&a.sides[side], along)
                        .lerp(along_a_side(&b.sides[side], along), m)
                        .to_array(),
                })
                .collect()
        });
        let corners = std::array::from_fn(|k| {
            Vec3::from(a.corners[k])
                .lerp(Vec3::from(b.corners[k]), m)
                .to_array()
        });
        Self { sides, corners }
    }

    /// How far the vertex at `uv` moves, not on a pinned side: what
    /// [`Stitch::offset`] computes, from these strips.
    pub fn offset(&self, uv: [f32; 2], band: f32) -> Vec3 {
        let (u, north) = (uv[0], 1.0 - uv[1]);
        let w = [
            weight(u, band),
            weight(north, band),
            weight(1.0 - u, band),
            weight(1.0 - north, band),
        ];
        if w == [0.0; 4] {
            return Vec3::ZERO;
        }
        let c = self.corners.map(Vec3::from);
        w[0] * along_a_side(&self.sides[0], north)
            + w[1] * along_a_side(&self.sides[1], u)
            + w[2] * along_a_side(&self.sides[2], north)
            + w[3] * along_a_side(&self.sides[3], u)
            - (w[0] * w[1]) * c[0]
            - (w[1] * w[2]) * c[1]
            - (w[2] * w[3]) * c[2]
            - (w[3] * w[0]) * c[3]
    }

    /// The rows a renderer uploads ([`Stitch::packed`]), the sides pinned as
    /// `pinned` has them.
    pub fn packed(&self, pinned: &Stitch) -> Vec<[f32; 4]> {
        let mut rows = vec![[0.0f32; 4]; 10];
        let mut start = 10usize;
        for (side, knots) in self.sides.iter().enumerate() {
            rows[0][side] = knots.len() as f32;
            rows[1][side] = start as f32;
            start += knots.len();
        }
        for (row, corner) in rows[2..6].iter_mut().zip(self.corners) {
            *row = [corner[0], corner[1], corner[2], 0.0];
        }
        for (row, pins) in rows[6..10].iter_mut().zip(&pinned.pins) {
            row[0] = f32::from(u8::from(!pins.is_empty()));
        }
        rows.extend(
            self.sides
                .iter()
                .flatten()
                .map(|k| [k.along, k.delta[0], k.delta[1], k.delta[2]]),
        );
        rows
    }

    /// How many knots the strips have, all sides together.
    pub fn knots(&self) -> usize {
        self.sides.iter().map(Vec::len).sum()
    }

    /// These strips with at most `most` knots in all, for a renderer whose
    /// rows hold no more: never the edge given up, only the band behind it.
    ///
    /// A knot of a side `pinned` has it only shapes the band — the side's
    /// vertices are drawn at their pins and take no correction — so those
    /// go first; a side not pinned is drawn by its knots, and gives up some
    /// only when the pinned ones are spent. Within that, the knot dropped
    /// is the one whose loss moves its side least where it stood (its
    /// distance from the line between the knots either side of it); each
    /// side's two ends always stay, and with them the corners. Whatever
    /// fits is left as it is.
    pub fn fitted(&self, most: usize, pinned: [bool; 4]) -> Strips {
        let mut out = self.clone();
        let floor: usize = out.sides.iter().map(|s| s.len().min(2)).sum();
        let mut excess = out.knots().saturating_sub(most.max(floor));
        while excess > 0 {
            let Some((side, at)) = cheapest_knot(&out.sides, pinned) else {
                break;
            };
            out.sides[side].remove(at);
            excess -= 1;
        }
        out
    }
}

/// The knot whose loss moves its side least, a pinned side's before any
/// other's: its side and its place in it. A side's ends are never offered.
fn cheapest_knot(sides: &[Vec<Knot>; 4], pinned: [bool; 4]) -> Option<(usize, usize)> {
    let cost = |side: usize, at: usize| {
        let knots = &sides[side];
        let (a, k, b) = (knots[at - 1], knots[at], knots[at + 1]);
        let t = (k.along - a.along) / (b.along - a.along).max(f32::MIN_POSITIVE);
        let line = Vec3::from(a.delta).lerp(Vec3::from(b.delta), t);
        (line - Vec3::from(k.delta)).length()
    };
    (0..4)
        .flat_map(|side| (1..sides[side].len().saturating_sub(1)).map(move |at| (side, at)))
        .min_by(|&(sa, a), &(sb, b)| {
            (!pinned[sa], cost(sa, a))
                .partial_cmp(&(!pinned[sb], cost(sb, b)))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then((sa, a).cmp(&(sb, b)))
        })
}

/// Places on the grid are compared at this level.
const DEEP: u32 = 40;

/// The line of the grid a side lies on — a meridian or a parallel, and
/// which — and the stretch of it the side covers.
type Span = (bool, u64, (u64, u64));
/// What tiles are ordered by, the coarsest first: level, the level of the
/// data, then place.
type Key = (u32, u32, u64, u64);

/// A side on its line of the grid: which tile, which side, the stretch.
type OnALine = Vec<(usize, usize, (u64, u64))>;
/// A side's line as drawn once stitched: along it, and where.
type Line = std::rc::Rc<Vec<(f64, DVec3)>>;
/// A line of the grid: a meridian or a parallel, and which.
type LineKey = (bool, u64);

struct Grid<'a> {
    tiles: &'a [Tile<'a>],
    /// Which tiles are pieces a cut made of a tile standing in
    /// ([`plan_cut`]): their vertices on a side are where the cut crossed
    /// their mesh, on its chords, and state no ground of their own.
    pieces: &'a [bool],
    round: u64,
    band: f64,
    /// Points where tiles meet, once worked out.
    met: RefCell<HashMap<(u64, u64), Option<DVec3>>>,
    /// Sides as drawn once stitched, once worked out.
    lines_settled: RefCell<HashMap<(usize, usize), Line>>,
    lines: HashMap<(bool, u64), OnALine>,
    spans: Vec<[Option<Span>; 4]>,
}

impl Grid<'_> {
    fn key(&self, n: usize) -> Key {
        let t = &self.tiles[n];
        (t.level, t.source, t.y, t.x)
    }

    /// Whether tile `n` is a piece of a cut ([`plan_cut`]).
    fn is_piece(&self, n: usize) -> bool {
        self.pieces.get(n).copied().unwrap_or(false)
    }

    /// Where the ground is at `pos` on `line` when the tile `n` would say
    /// it and is a piece of a cut ([`plan_cut`]), and a tile of finer data
    /// passes there: that tile's side, as it is drawn between its own
    /// vertices. A piece's vertex on a side is where the cut crossed a chord
    /// of its coarse mesh — hundreds of metres off the ground for a tile
    /// stood in from levels up — and never decides against finer data; the
    /// finest of those tiles does, and the piece is put on it. `None`
    /// otherwise: the piece's own vertex holds.
    fn finer_through(&self, n: usize, line: (bool, u64), pos: f64, slack: f64) -> Option<DVec3> {
        if !self.is_piece(n) {
            return None;
        }
        let source = self.tiles[n].source;
        let (o, side, stretch) = self
            .covering(line, pos, slack)
            .into_iter()
            .filter(|(o, ..)| self.tiles[*o].source > source)
            .max_by_key(|(o, side, _)| (self.key(*o), *side))?;
        let at = if line.0 || pos >= stretch.0 as f64 {
            pos
        } else {
            pos + self.round as f64
        };
        let along = (at - stretch.0 as f64) / (stretch.1 - stretch.0) as f64;
        self.tiles[o].edges.on(side, along.clamp(0.0, 1.0))
    }

    /// Where a point of a line is along a side lying on it.
    fn along(stretch: (u64, u64), at: u64) -> f64 {
        (at - stretch.0) as f64 / (stretch.1 - stretch.0) as f64
    }

    /// The sides on a line whose stretch reaches `at`, `slack` either way:
    /// on a parallel, at `at` or a round further east, where a tile
    /// against the antimeridian ends.
    fn covering(&self, line: (bool, u64), at: f64, slack: f64) -> Vec<(usize, usize, (u64, u64))> {
        let wraps: &[f64] = if line.0 {
            &[0.0]
        } else {
            &[0.0, self.round as f64]
        };
        self.lines
            .get(&line)
            .into_iter()
            .flatten()
            .filter(|(_, _, s)| {
                wraps.iter().any(|w| {
                    let at = at + w;
                    s.0 as f64 - slack <= at && at <= s.1 as f64 + slack
                })
            })
            .copied()
            .collect()
    }

    /// Where the ground is at a point where tiles' corners meet: the corner
    /// of the finest tile with one there, as its mesh has it. A tile whose
    /// side only passes through the point is coarser than every tile with a
    /// corner there, and only interpolates: it never decides.
    fn meeting(&self, x: u64, y: u64) -> Option<DVec3> {
        let x = x % self.round;
        if let Some(known) = self.met.borrow().get(&(x, y)) {
            return *known;
        }
        let mut best: Option<(Key, usize, usize, f64)> = None;
        let mut hold = |n: usize, side: usize, along: f64| {
            let key = self.key(n);
            if best.is_none_or(|(most, ..)| key > most) {
                best = Some((key, n, side, along));
            }
        };
        if let Some(sides) = self.lines.get(&(true, x)) {
            for &(n, side, stretch) in sides {
                if y == stretch.0 || y == stretch.1 {
                    hold(n, side, Self::along(stretch, y));
                }
            }
        }
        if let Some(sides) = self.lines.get(&(false, y)) {
            for &(n, side, stretch) in sides {
                // A tile against the antimeridian ends where the round does.
                for at in [x, x + self.round] {
                    if at == stretch.0 || at == stretch.1 {
                        hold(n, side, Self::along(stretch, at));
                    }
                }
            }
        }
        // A piece's corner is where the cut crossed its mesh: a tile of
        // finer data with a side through the point decides there.
        let at = best.and_then(|(_, n, side, along)| {
            self.finer_through(n, (true, x), y as f64, 0.0)
                .or_else(|| self.finer_through(n, (false, y), x as f64, 0.0))
                .or_else(|| self.tiles[n].edges.on(side, along))
        });
        self.met.borrow_mut().insert((x, y), at);
        at
    }

    /// The two ends of a side, as points of the grid.
    fn ends(&self, n: usize, side: usize) -> Option<[(u64, u64); 2]> {
        let (meridian, line, (from, to)) = self.spans[n][side]?;
        Some(if meridian {
            [(line, from), (line, to)]
        } else {
            [(from, line), (to, line)]
        })
    }

    /// A side's line as it is drawn once stitched when nothing meets it: its
    /// own posts, its two ends where the tiles meeting there have the ground — and what an end moves by, fading along the
    /// side over the band as it fades into the tile, so that a corner's
    /// correction is not taken up by the one segment next to it. Along the
    /// side, and in the Earth's frame.
    fn settled(&self, n: usize, side: usize) -> Line {
        if let Some(known) = self.lines_settled.borrow().get(&(n, side)) {
            return std::rc::Rc::clone(known);
        }
        let line = std::rc::Rc::new(self.settle(n, side));
        self.lines_settled
            .borrow_mut()
            .insert((n, side), std::rc::Rc::clone(&line));
        line
    }

    fn settle(&self, n: usize, side: usize) -> Vec<(f64, DVec3)> {
        let edges = self.tiles[n].edges;
        let mut line: Vec<(f64, DVec3)> = edges.sides[side]
            .iter()
            .map(|p| (f64::from(p.along), edges.at(p)))
            .collect();
        let (Some([from, to]), Some(first), Some(last)) = (
            self.ends(n, side),
            line.first().copied(),
            line.last().copied(),
        ) else {
            return line;
        };
        let moved = |end: (f64, DVec3), node: (u64, u64)| {
            self.meeting(node.0, node.1)
                .map_or(DVec3::ZERO, |at| at - end.1)
        };
        let (at_first, at_last) = (moved(first, from), moved(last, to));
        if at_first == DVec3::ZERO && at_last == DVec3::ZERO {
            return line;
        }
        let fade = |along: f64| (1.0 - along / self.band).clamp(0.0, 1.0);
        for (along, at) in &mut line {
            *at += at_first * fade(*along) + at_last * fade(1.0 - *along);
        }
        if let Some(first) = line.first_mut() {
            first.0 = 0.0;
        }
        if let Some(last) = line.last_mut() {
            last.0 = 1.0;
        }
        line
    }

    /// The coarsest tile drawn across a side, and the side of it that faces.
    fn across(&self, n: usize, side: usize) -> Option<(usize, usize, (u64, u64))> {
        let (meridian, line, stretch) = self.spans[n][side]?;
        self.lines
            .get(&(meridian, line))?
            .iter()
            .filter(|other| other.1 / 2 != side / 2)
            .filter(|other| other.2 .0.max(stretch.0) < other.2 .1.min(stretch.1))
            .min_by_key(|other| self.key(other.0))
            .copied()
    }
}

fn line_at(line: &[(f64, DVec3)], along: f64) -> Option<DVec3> {
    let (first, last) = (line.first()?, line.last()?);
    if along <= first.0 {
        return Some(first.1);
    }
    if along >= last.0 {
        return Some(last.1);
    }
    let next = line.partition_point(|p| p.0 <= along);
    let (a, b) = (line[next - 1], line[next]);
    Some(a.1.lerp(b.1, (along - a.0) / (b.0 - a.0).max(f64::MIN_POSITIVE)))
}

/// How near two places of a line have to be, as a part of a side on it, to
/// be one: a few roundings of an `f32` along the side, far under the
/// spacing of any two vertices a mesh states.
const ONE_PLACE: f64 = 1.0 / (1u64 << 20) as f64;

/// A vertex of a side, where it is on its line of the grid.
#[derive(Debug, Clone, Copy)]
struct Member {
    /// Along the line, in units of the deepest level.
    pos: f64,
    /// How far another place may be from it and be the same.
    slack: f64,
    tile: usize,
    side: usize,
    /// Along its own side.
    along: f64,
    /// The point of the grid it is, when it is a corner of its tile.
    node: Option<(u64, u64)>,
}

/// One point of a line where vertices of tiles are, and what is drawn there.
#[derive(Debug, Clone, Copy)]
struct Point {
    /// Where the ground is: the vertex of the finest tile with one here.
    at: DVec3,
    /// That, on a grid fine enough that it less the origin of any tile
    /// touching it is exact in `f32`: what is handed as a pin.
    pinned: DVec3,
    /// The normal it is drawn with in every tile that has it.
    normal: Vec3,
}

/// One line of the [`Book`].
struct Page {
    line: LineKey,
    /// The members in order along the line, and the point each is of.
    members: Vec<Member>,
    point: Vec<usize>,
    /// The points worked out so far: `None` until one is asked for.
    known: RefCell<Vec<Option<Option<Point>>>>,
}

/// Every place of every line where a drawn tile has a vertex, merged where
/// two tiles have one at the same place: what each tile on a line puts its
/// edge on, decided once a place.
struct Book<'g, 'a> {
    grid: &'g Grid<'a>,
    lines: HashMap<(bool, u64), Page>,
    nodes: RefCell<HashMap<(u64, u64), Option<Point>>>,
}

impl<'g, 'a> Book<'g, 'a> {
    fn of(grid: &'g Grid<'a>) -> Self {
        let mut lines = HashMap::default();
        for (&line, sides) in &grid.lines {
            let mut members: Vec<Member> = Vec::new();
            for &(n, side, stretch) in sides {
                let len = (stretch.1 - stretch.0) as f64;
                let ends = grid.ends(n, side);
                for post in &grid.tiles[n].edges.sides[side] {
                    let along = f64::from(post.along);
                    let node = ends.and_then(|[from, to]| {
                        if post.along == 0.0 {
                            Some(from)
                        } else if post.along == 1.0 {
                            Some(to)
                        } else {
                            None
                        }
                    });
                    members.push(Member {
                        pos: stretch.0 as f64 + along * len,
                        slack: len * ONE_PLACE,
                        tile: n,
                        side,
                        along,
                        node,
                    });
                }
            }
            members.sort_by(|a, b| a.pos.total_cmp(&b.pos).then(a.tile.cmp(&b.tile)));
            // Each member's point: a new one where the gap to the last is
            // more than both say is the same place.
            let mut point = Vec::with_capacity(members.len());
            let mut count = 0usize;
            for (i, m) in members.iter().enumerate() {
                if i > 0 {
                    let last = members[i - 1];
                    if m.pos - last.pos > m.slack.max(last.slack) {
                        count += 1;
                    }
                }
                point.push(count);
            }
            let points = point.last().map_or(0, |last| last + 1);
            lines.insert(
                line,
                Page {
                    line,
                    members,
                    point,
                    known: RefCell::new(vec![None; points]),
                },
            );
        }
        Self {
            grid,
            lines,
            nodes: RefCell::default(),
        }
    }

    /// The point of `page` at `pos`, as a side `len` long finds it.
    fn find(page: &Page, pos: f64, len: f64) -> Option<usize> {
        let members = &page.members;
        let next = members.partition_point(|m| m.pos < pos);
        [next.checked_sub(1), Some(next)]
            .into_iter()
            .flatten()
            .filter_map(|i| members.get(i).map(|m| (i, m)))
            .filter(|(_, m)| (m.pos - pos).abs() <= m.slack.max(len * ONE_PLACE))
            .min_by(|a, b| (a.1.pos - pos).abs().total_cmp(&(b.1.pos - pos).abs()))
            .map(|(i, _)| page.point[i])
    }

    /// Where the ground is at a point, and its pin.
    fn point(&self, page: &Page, index: usize) -> Option<Point> {
        if let Some(known) = page.known.borrow()[index] {
            return known;
        }
        let found = self.work_out(page, index);
        page.known.borrow_mut()[index] = Some(found);
        found
    }

    fn work_out(&self, page: &Page, index: usize) -> Option<Point> {
        let grid = self.grid;
        let (line, members, point) = (page.line, &page.members, &page.point);
        let first = point.partition_point(|p| *p < index);
        let last = point.partition_point(|p| *p <= index);
        let here = &members[first..last];
        // A corner of a tile: the point where tiles' corners meet, worked
        // out once whichever line asks.
        if let Some(node) = here.iter().find_map(|m| m.node) {
            return self.node(node);
        }
        // The finest tile with a vertex here says where the point is: its
        // vertex, as its mesh has it. A tile that only interpolates here has
        // no member, and never decides.
        let said = here
            .iter()
            .max_by_key(|m| (grid.key(m.tile), std::cmp::Reverse(m.pos.to_bits())))?;
        let slack = here.iter().map(|m| m.slack).fold(0.0, f64::max);
        // Unless the finest is a piece of a cut, and finer data passes here.
        let at = match grid.finer_through(said.tile, line, said.pos, slack) {
            Some(at) => at,
            None => grid.tiles[said.tile].edges.on(said.side, said.along)?,
        };
        let covering = grid.covering(line, said.pos, slack);
        let normal = Self::mean_normal(grid, line, said.pos, &covering);
        Some(Self::pin(at, normal, covering.iter().map(|c| c.0), grid))
    }

    /// The normal a point is drawn with: the mean of what each of the
    /// finest tiles with a side through it says there, each tile once,
    /// summed in the tiles' order so that it is one number whoever asks.
    /// Zero when none has normals.
    ///
    /// The finest only, as for the ground's height at the point: a
    /// coarse tile states a point between two of its vertices by
    /// interpolating theirs, hundreds of metres apart, and misses the
    /// relief between; a finer one states the relief there. Every tile that
    /// has the point draws it with that normal, the coarse one's vertex
    /// there included, so both sides of the border are lit alike.
    fn mean_normal(
        grid: &Grid<'_>,
        line: LineKey,
        pos: f64,
        sides: &[(usize, usize, (u64, u64))],
    ) -> Vec3 {
        let mut sides = sides.to_vec();
        sides.sort_by_key(|(n, side, _)| (grid.key(*n), *side));
        sides.dedup_by_key(|(n, ..)| *n);
        let said: Vec<Said> = sides
            .iter()
            .filter_map(|&(n, side, stretch)| {
                let at = if line.0 || pos >= stretch.0 as f64 {
                    pos
                } else {
                    pos + grid.round as f64
                };
                let along = (at - stretch.0 as f64) / (stretch.1 - stretch.0) as f64;
                let normal = grid.tiles[n].edges.normal_on(side, along.clamp(0.0, 1.0))?;
                Some((Self::fineness(grid, n), normal))
            })
            .collect::<Vec<_>>();
        finest_mean(&said)
    }

    /// How fine a tile's statement of the ground is: its level, then the
    /// level of the data its surface is from.
    fn fineness(grid: &Grid<'_>, n: usize) -> (u32, u32) {
        let t = &grid.tiles[n];
        (t.level, t.source)
    }

    /// Where tiles' corners meet at `node`.
    fn node(&self, node: (u64, u64)) -> Option<Point> {
        let grid = self.grid;
        let node = (node.0 % grid.round, node.1);
        if let Some(known) = self.nodes.borrow().get(&node) {
            return *known;
        }
        let found = grid.meeting(node.0, node.1).map(|at| {
            let meridian = grid.covering((true, node.0), node.1 as f64, 0.0);
            let parallel = grid.covering((false, node.1), node.0 as f64, 0.0);
            let normal = Self::node_normal(grid, node, &meridian, &parallel);
            let touching = meridian.iter().chain(&parallel).map(|c| c.0);
            Self::pin(at, normal, touching, grid)
        });
        self.nodes.borrow_mut().insert(node, found);
        found
    }

    /// `at`, and its pin: on the coarsest power-of-two grid, no coarser than
    /// the lattice, on which it less the origin of every tile in `touching`
    /// is under 2²³ steps — exact in `f32`, with a step to spare.
    fn pin(
        at: DVec3,
        normal: Vec3,
        touching: impl Iterator<Item = usize>,
        grid: &Grid<'_>,
    ) -> Point {
        let far = touching
            .map(|n| (at - grid.tiles[n].edges.origin).abs().max_element())
            .fold(1.0e-3, f64::max);
        let step = libm::exp2(libm::ceil(libm::log2(far / f64::from(1u32 << 23)))).min(LATTICE);
        Point {
            at,
            pinned: (at / step).round() * step,
            normal,
        }
    }

    /// The normal where tiles' corners meet: as [`Self::mean_normal`], the
    /// finest tiles' over the sides of both lines through the node, each
    /// tile once.
    fn node_normal(
        grid: &Grid<'_>,
        node: (u64, u64),
        meridian: &[(usize, usize, (u64, u64))],
        parallel: &[(usize, usize, (u64, u64))],
    ) -> Vec3 {
        let mut sides: Vec<(Key, usize, Said)> = Vec::new();
        let mut take = |line: LineKey, pos: f64, of: &[(usize, usize, (u64, u64))]| {
            for &(n, side, stretch) in of {
                let at = if line.0 || pos >= stretch.0 as f64 {
                    pos
                } else {
                    pos + grid.round as f64
                };
                let along = (at - stretch.0 as f64) / (stretch.1 - stretch.0) as f64;
                if let Some(normal) = grid.tiles[n].edges.normal_on(side, along.clamp(0.0, 1.0)) {
                    sides.push((grid.key(n), n, (Self::fineness(grid, n), normal)));
                }
            }
        };
        take((true, node.0), node.1 as f64, meridian);
        take((false, node.1), node.0 as f64, parallel);
        sides.sort_by_key(|(key, n, _)| (*key, *n));
        sides.dedup_by_key(|(_, n, _)| *n);
        let said: Vec<Said> = sides.into_iter().map(|(_, _, said)| said).collect();
        finest_mean(&said)
    }
}

/// A normal a tile states at a point, with how fine the tile is: its
/// level, then the level of the data its surface is from.
type Said = ((u32, u32), Vec3);

/// Of the normals tiles state at one point, each with how fine the tile
/// is, the mean of the finest tiles', summed in the order given; zero when
/// there is none.
fn finest_mean(said: &[Said]) -> Vec3 {
    let Some(finest) = said.iter().map(|(fine, _)| *fine).max() else {
        return Vec3::ZERO;
    };
    said.iter()
        .filter(|(fine, _)| *fine == finest)
        .fold(Vec3::ZERO, |sum, (_, n)| sum + *n)
        .normalize_or_zero()
}

/// **What each drawn tile has to do for the frame's tiles to meet.**
///
/// One [`Stitch`] a tile, in the order given. `roots` is how many tiles the
/// tree has across and up at level 0 (2 and 1 for the geographic globe); the
/// tree wraps east to west and a side on a pole meets nothing. `band` is the
/// one the corrections will be applied with ([`BAND`]): a corner's reaches
/// that far along its sides too.
pub fn plan(tiles: &[Tile<'_>], roots: (u64, u64), band: f32) -> Vec<Stitch> {
    plan_with_pieces(tiles, &[], roots, band)
}

/// [`plan`], `pieces` saying which tiles are pieces of a cut
/// (`Grid::finer_through`); a tile past its end is none.
fn plan_with_pieces(
    tiles: &[Tile<'_>],
    pieces: &[bool],
    roots: (u64, u64),
    band: f32,
) -> Vec<Stitch> {
    let (round, top) = (roots.0 << DEEP, roots.1 << DEEP);
    let span = |tile: &Tile<'_>, side: usize| -> Option<Span> {
        if !tile.edges.whole(side) {
            return None;
        }
        let shift = DEEP.checked_sub(tile.level)?;
        let (x, y, one) = (tile.x << shift, tile.y << shift, 1u64 << shift);
        match side {
            0 => Some((true, x, (y, y + one))),
            2 => Some((true, (x + one) % round, (y, y + one))),
            1 => (y > 0).then_some((false, y, (x, x + one))),
            _ => (y + one < top).then_some((false, y + one, (x, x + one))),
        }
    };
    let spans: Vec<[Option<Span>; 4]> = tiles
        .iter()
        .map(|tile| std::array::from_fn(|side| span(tile, side)))
        .collect();
    let mut lines: HashMap<(bool, u64), OnALine> = HashMap::default();
    for (n, of_tile) in spans.iter().enumerate() {
        for (side, span) in of_tile.iter().enumerate() {
            if let Some((meridian, line, stretch)) = span {
                lines
                    .entry((*meridian, *line))
                    .or_default()
                    .push((n, side, *stretch));
            }
        }
    }
    let grid = Grid {
        tiles,
        pieces,
        round,
        band: f64::from(band).max(f64::MIN_POSITIVE),
        met: Default::default(),
        lines_settled: Default::default(),
        lines,
        spans,
    };
    let book = Book::of(&grid);

    let mut plans = Vec::with_capacity(tiles.len());
    for (n, tile) in tiles.iter().enumerate() {
        let mut stitch = Stitch::default();
        for side in 0..4 {
            let Some((meridian, line, stretch)) = grid.spans[n][side] else {
                continue;
            };
            let at_line = (meridian, line);
            stitch.across[side] = grid.across(n, side).map(|other| tiles[other.0].level);
            let whole = (stretch.1 - stretch.0) as f64;
            // Every other side on the line that shares a stretch with this
            // one: drawn across it, or overlapping it from the same side (an
            // ancestor standing in, which its own children's sides lie on).
            let others: Vec<(usize, usize, (u64, u64))> = grid.lines[&at_line]
                .iter()
                .filter(|o| o.0 != n && o.2 .0.max(stretch.0) < o.2 .1.min(stretch.1))
                .copied()
                .collect();
            if others.is_empty() {
                // Nothing meets this side: its own line, its ends where the
                // tiles meeting at its corners have the ground.
                let settled = grid.settled(n, side);
                let (knots, inserts) =
                    strip(tile.edges, side, &|along| line_at(&settled, along), &[]);
                stitch.sides[side] = knots;
                stitch.inserts[side] = inserts;
                continue;
            }
            // Where the others have vertices: this side takes one at each,
            // so that the edges are not only one line but the same segments
            // — a vertex against the middle of a segment is on it only as
            // far as rounding goes, and a rasteriser can leave a pixel
            // between the two.
            let theirs: Vec<f64> = others
                .iter()
                .flat_map(|other| {
                    let (size, start) = ((other.2 .1 - other.2 .0) as f64, other.2 .0 as f64);
                    tiles[other.0].edges.sides[other.1].iter().map(move |post| {
                        (start + f64::from(post.along) * size - stretch.0 as f64) / whole
                    })
                })
                .collect();
            let page = book.lines.get(&at_line);
            let point_at = |along: f64| {
                let page = page?;
                Book::find(page, stretch.0 as f64 + along * whole, whole)
                    .and_then(|index| book.point(page, index))
            };
            // Beside a piece of a cut, a place is one where the book has one
            // point: this side takes a vertex at each point of the others it
            // has none at, and at no other — the same decision both sides of
            // the line make, whatever their lengths, so that they end with
            // the same points. A cut puts vertices at exact fractions of a
            // side (a half, a quarter), a hair from where a tile's own
            // quantised vertices are (16384/32767): told apart there by the
            // book and not by a side, a side kept its own and the other's
            // too, and the two sides had different vertices.
            let by_the_book = grid.is_piece(n) || others.iter().any(|o| grid.is_piece(o.0));
            let index_of = |along: f64| {
                page.and_then(|page| Book::find(page, stretch.0 as f64 + along * whole, whole))
            };
            let mine: std::collections::HashSet<usize> = tile.edges.sides[side]
                .iter()
                .filter_map(|post| index_of(f64::from(post.along)))
                .collect();
            let mut taken = mine.clone();
            let theirs: Vec<f64> = if by_the_book {
                theirs
                    .into_iter()
                    .filter(|along| *along > 0.0 && *along < 1.0)
                    .filter(|along| index_of(*along).is_some_and(|index| taken.insert(index)))
                    .collect()
            } else {
                theirs
            };
            let (knots, inserts) = strip_at(
                tile.edges,
                side,
                &|along| point_at(along).map(|p| p.at),
                &theirs,
                if by_the_book { 0.0 } else { SAME_PLACE },
            );
            // The pins: one a vertex of the side once split, exact about
            // this tile's origin — or none, if one place has no point.
            if tile.edges.on_the_lattice() {
                let mut places: Vec<f32> = tile.edges.sides[side].iter().map(|p| p.along).collect();
                places.extend(inserts.iter().map(|i| i.along));
                places.sort_by(f32::total_cmp);
                let origin = tile.edges.origin;
                let pins: Option<Vec<Pin>> = places
                    .iter()
                    .map(|along| {
                        let point = point_at(f64::from(*along))?;
                        Some(Pin {
                            along: *along,
                            local: (point.pinned - origin).as_vec3().to_array(),
                            normal: point.normal.to_array(),
                        })
                    })
                    .collect();
                stitch.pins[side] = pins.unwrap_or_default();
            }
            stitch.sides[side] = knots;
            stitch.inserts[side] = inserts;
        }
        plans.push(stitch);
    }
    plans
}

/// A side's knots and the vertices it has to gain, for the line it has to
/// be on — `target`, at a place along the side — and the places the tiles
/// meeting it have vertices.
fn strip(
    edges: &Edges,
    side: usize,
    target: &dyn Fn(f64) -> Option<DVec3>,
    theirs: &[f64],
) -> (Vec<Knot>, Vec<Insert>) {
    strip_at(edges, side, target, theirs, SAME_PLACE)
}

/// [`strip`], two places nearer than `same` along the side one; with
/// `same` zero, every place of `theirs` is taken as given — told apart by
/// the book already.
fn strip_at(
    edges: &Edges,
    side: usize,
    target: &dyn Fn(f64) -> Option<DVec3>,
    theirs: &[f64],
    same: f64,
) -> (Vec<Knot>, Vec<Insert>) {
    let posts = &edges.sides[side];
    let mut wanted: Vec<f64> = theirs
        .iter()
        .copied()
        .filter(|along| *along > same && *along < 1.0 - same)
        .collect();
    wanted.sort_by(f64::total_cmp);
    wanted.dedup_by(|b, a| *b - *a < same.max(f64::MIN_POSITIVE));
    let mut inserts: Vec<Insert> = Vec::new();
    for along in wanted {
        let own = posts.partition_point(|p| f64::from(p.along) < along);
        let near = |i: usize| {
            posts
                .get(i)
                .is_some_and(|p| (f64::from(p.along) - along).abs() < same)
        };
        if near(own) || (own > 0 && near(own - 1)) {
            continue;
        }
        let Some(at) = edges.on(side, along) else {
            continue;
        };
        inserts.push(Insert {
            along: on_side(side, along as f32).1,
            local: (at - edges.origin).as_vec3().to_array(),
        });
    }
    // Every place the side has a vertex once split, in order.
    let mut places: Vec<Post> = posts.clone();
    places.extend(inserts.iter().map(|i| Post {
        along: i.along,
        local: i.local,
        normal: [0.0; 3],
    }));
    places.sort_by(|a, b| a.along.total_cmp(&b.along));
    let mut far = 0.0f64;
    let mut knots: Vec<Knot> = places
        .iter()
        .filter_map(|post| {
            let own = edges.at(post);
            let delta = target(f64::from(post.along))? - own;
            far = far.max(delta.length());
            Some(Knot {
                along: post.along,
                delta: delta.as_vec3().to_array(),
            })
        })
        .collect();
    if far < NOTHING && inserts.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // A run of places that do not move is said by its two ends.
    let still = |k: &Knot| k.delta == [0.0; 3];
    let kept: Vec<bool> = (0..knots.len())
        .map(|i| {
            i == 0
                || i + 1 == knots.len()
                || !(still(&knots[i - 1]) && still(&knots[i]) && still(&knots[i + 1]))
        })
        .collect();
    let mut keep = kept.iter();
    knots.retain(|_| keep.next().copied().unwrap_or(true));
    (knots, inserts)
}
/// A vertex this far under the highest at its place of a side, in metres, is
/// a skirt's foot. A mesh may state one place of its surface twice, a hair
/// apart; a skirt hangs metres.
const UNDER: f64 = 0.05;

/// For each vertex, where it is along `side` if it is the surface's there:
/// of the vertices at one place of a side the surface's is the furthest
/// from the Earth's centre, and the rest are a skirt's feet.
fn tops(positions: &[[f32; 3]], uvs: &[[f32; 2]], origin: DVec3, side: usize) -> Vec<Option<f32>> {
    let radius = |p: [f32; 3]| (origin + Vec3::from(p).as_dvec3()).length();
    let mut highest: HashMap<u32, f64> = HashMap::default();
    for (p, uv) in positions.iter().zip(uvs) {
        let (across, along) = place(side, *uv);
        if across.abs() < ON_THE_EDGE {
            let r = radius(*p);
            highest
                .entry(along.to_bits())
                .and_modify(|most| *most = most.max(r))
                .or_insert(r);
        }
    }
    positions
        .iter()
        .zip(uvs)
        .map(|(p, uv)| {
            let (across, along) = place(side, *uv);
            (across.abs() < ON_THE_EDGE
                && highest
                    .get(&along.to_bits())
                    .is_some_and(|most| radius(*p) > most - UNDER))
            .then_some(along)
        })
        .collect()
}

/// `mesh` without its skirts: every triangle that stands on a skirt's foot
/// is dropped. For measuring what stitching closes by itself — skirts are
/// the net under it, and a net hides what it catches.
pub fn without_skirts(mesh: &DecodedMesh, origin: DVec3) -> DecodedMesh {
    let mut out = mesh.clone();
    let Some(uvs) = &mesh.uvs else {
        return out;
    };
    let mut foot = vec![false; mesh.positions.len()];
    for side in 0..4 {
        let on_top = tops(&mesh.positions, uvs, origin, side);
        for (i, uv) in uvs.iter().enumerate() {
            if place(side, *uv).0.abs() < ON_THE_EDGE && on_top[i].is_none() {
                foot[i] = true;
            }
        }
    }
    out.indices = mesh
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|t| !t.iter().any(|i| foot[*i as usize]))
        .flatten()
        .copied()
        .collect();
    out
}

/// `mesh` with the vertices `inserts` ask for: every triangle with an edge
/// on a side — the surface's, and the skirt's hung from it — is cut at them,
/// fanned from its third vertex. The surface is where it was; it has more
/// triangles.
pub fn split(mesh: &DecodedMesh, origin: DVec3, inserts: &[Vec<Insert>; 4]) -> DecodedMesh {
    let mut out = mesh.clone();
    let Some(mut uvs) = out.uvs.take() else {
        return out;
    };
    for (side, wanted) in inserts.iter().enumerate() {
        if wanted.is_empty() {
            continue;
        }
        let mut wanted: Vec<Insert> = wanted.clone();
        wanted.sort_by(|a, b| a.along.total_cmp(&b.along));
        let on_top = tops(&out.positions, &uvs, origin, side);
        let mut made: Vec<Option<u32>> = vec![None; wanted.len()];
        let mut indices = Vec::with_capacity(out.indices.len() + 6 * wanted.len());
        for triangle in out.indices.clone().as_chunks::<3>().0 {
            let mut cut = false;
            for k in 0..3 {
                let (a, b, third) = (triangle[k], triangle[(k + 1) % 3], triangle[(k + 2) % 3]);
                let (Some(from), Some(to)) = (
                    on_top.get(a as usize).copied().flatten(),
                    on_top.get(b as usize).copied().flatten(),
                ) else {
                    continue;
                };
                let (low, high) = (from.min(to), from.max(to));
                let first = wanted.partition_point(|i| i.along <= low);
                let last = wanted.partition_point(|i| i.along < high);
                if first >= last {
                    continue;
                }
                let mut chain = vec![a];
                let mut between: Vec<usize> = (first..last).collect();
                if from > to {
                    between.reverse();
                }
                for i in between {
                    let index = *made[i].get_or_insert_with(|| {
                        let insert = wanted[i];
                        let index = out.positions.len() as u32;
                        out.positions.push(insert.local);
                        uvs.push(on_side(side, insert.along).0);
                        if let Some(normals) = out.normals.as_mut() {
                            let t = (insert.along - from) / (to - from);
                            let (na, nb) = (
                                Vec3::from(normals[a as usize]),
                                Vec3::from(normals[b as usize]),
                            );
                            normals.push(na.lerp(nb, t).normalize_or_zero().to_array());
                        }
                        index
                    });
                    chain.push(index);
                }
                chain.push(b);
                for pair in chain.windows(2) {
                    indices.extend_from_slice(&[pair[0], pair[1], third]);
                }
                cut = true;
                break;
            }
            if !cut {
                indices.extend_from_slice(triangle);
            }
        }
        out.indices = indices;
    }
    out.uvs = Some(uvs);
    out
}

/// A unit normal folded onto the octahedron `|x| + |y| + |z| = 1` and
/// flattened: two numbers for three, the lower hemisphere folded over the
/// upper: what a stitched vertex carries for its normal. [`unfolded_normal`]
/// and the shaders' `unfolded_normal` ([`WGSL`]) turn it back. A zero normal (a mesh that has none) comes back
/// as the vertical of its frame, `+z`.
pub fn folded_normal(n: [f32; 3]) -> [f32; 2] {
    let n = Vec3::from(n);
    let l1 = n.x.abs() + n.y.abs() + n.z.abs();
    if l1 <= 0.0 || !l1.is_finite() {
        return [0.0, 0.0];
    }
    let p = n / l1;
    if p.z >= 0.0 {
        return [p.x, p.y];
    }
    let fold = |a: f32, b: f32| (1.0 - b.abs()) * if a >= 0.0 { 1.0 } else { -1.0 };
    [fold(p.x, p.y), fold(p.y, p.x)]
}

/// [`folded_normal`] undone: the shaders' `unfolded_normal` ([`WGSL`]),
/// operation for operation.
pub fn unfolded_normal(e: [f32; 2]) -> [f32; 3] {
    let mut n = Vec3::new(e[0], e[1], 1.0 - e[0].abs() - e[1].abs());
    let t = (-n.z).max(0.0);
    n.x += if n.x >= 0.0 { -t } else { t };
    n.y += if n.y >= 0.0 { -t } else { t };
    n.normalize().to_array()
}

/// The shaders' half of [`folded_normal`]: `unfolded_normal`, which every
/// renderer that reads a stitched vertex's normal prepends to its own
/// source, so the interactive path and the film unfold one way.
pub const WGSL: &str = include_str!("stitch.wgsl");

/// `mesh` as a renderer that stitches draws it before any correction:
/// [`split`] where the plan gives its sides vertices, and every vertex of
/// the surface on a pinned side put on its pin, lit by its normal. A renderer
/// uploads this when either changes; [`Stitch::offset`] moves the rest.
///
/// A tile cut into pieces ([`Stitch::cut`]) is drawn as its pieces: each
/// split, pinned and corrected as its own plan says ([`drawn_pieces`]),
/// back in the tile's own texture coordinates — so that what is draped on
/// the tile is draped on its pieces, cut alike.
pub fn drawn_mesh(mesh: &DecodedMesh, origin: DVec3, stitch: &Stitch) -> DecodedMesh {
    if let Some(cut) = &stitch.cut {
        return assembled(mesh, origin, cut);
    }
    let mut out = split(mesh, origin, &stitch.inserts);
    let Some(uvs) = out.uvs.clone() else {
        return out;
    };
    for (side, pins) in stitch.pins.iter().enumerate() {
        if pins.is_empty() {
            continue;
        }
        let on_top = tops(&out.positions, &uvs, origin, side);
        for (i, uv) in uvs.iter().enumerate() {
            let Some(pin) = pin_at(pins, side, *uv) else {
                continue;
            };
            // The surface's vertex is put on its pin; a skirt's foot under
            // it stays where it hangs.
            if on_top[i].is_some() {
                out.positions[i] = pin.local;
            }
            // One normal at the point, whichever tile draws it — and a
            // skirt's foot its edge's, as the ground's rule gives it
            // (`crate::smoothing::vertex_normals`).
            if let Some(normals) = out.normals.as_mut().filter(|_| pin.normal != [0.0; 3]) {
                normals[i] = pin.normal;
            }
        }
    }
    out
}

/// The pin of `pins`, on `side`, that the vertex at `uv` is put on: the
/// one at its place along the side, if it is on the side.
fn pin_at(pins: &[Pin], side: usize, uv: [f32; 2]) -> Option<&Pin> {
    let (across, along) = place(side, uv);
    if across.abs() >= ON_THE_EDGE {
        return None;
    }
    let next = pins.partition_point(|p| p.along < along);
    [next.checked_sub(1), Some(next)]
        .into_iter()
        .flatten()
        .filter_map(|k| pins.get(k))
        .min_by(|a, b| (a.along - along).abs().total_cmp(&(b.along - along).abs()))
        .filter(|p| f64::from((p.along - along).abs()) < SAME_PLACE)
}

/// `content` as a renderer that stitches draws it: [`drawn_mesh`], then
/// every other vertex moved by [`Stitch::offset`] times `amount` — 1 for the
/// whole correction. The shaders' arithmetic, on the CPU.
pub fn displaced(
    content: &DecodedTileContent,
    stitch: &Stitch,
    band: f32,
    amount: f32,
) -> DecodedTileContent {
    let mut out = content.clone();
    if stitch.is_nothing() || content.transform_local != Mat4::IDENTITY {
        return out;
    }
    for mesh in &mut out.meshes {
        *mesh = drawn_mesh(mesh, content.local_origin_ecef, stitch);
        let Some(uvs) = &mesh.uvs else { continue };
        for (p, uv) in mesh.positions.iter_mut().zip(uvs) {
            *p = (Vec3::from(*p) + stitch.offset(*uv, band) * amount).to_array();
        }
    }
    out
}

/// For each of the cells a frame draws, the cells of the quadtree that are
/// its own to draw: itself when no other drawn cell lies within it;
/// otherwise its quadrants, each kept whole where no drawn cell lies within
/// it, left to the cell drawn there where one is, and cut again where a
/// drawn cell lies deeper. In order.
///
/// Every place the drawn cells cover is then one cell's to draw, and one
/// only: the finest drawn there. A cell drawn twice is drawn whole twice:
/// a caller hands each cell once.
pub fn own_cells(cells: &[TileCell]) -> Vec<Vec<TileCell>> {
    use std::collections::HashSet;
    let drawn: HashSet<TileCell> = cells.iter().copied().collect();
    // Every cell a drawn cell lies strictly within.
    let mut above: HashSet<TileCell> = HashSet::new();
    for &(level, x, y) in cells {
        for up in 1..=level.min(63) {
            if !above.insert((level - up, x >> up, y >> up)) {
                break;
            }
        }
    }
    cells
        .iter()
        .map(|&cell| {
            if !above.contains(&cell) {
                return vec![cell];
            }
            let mut own = Vec::new();
            let mut open = vec![cell];
            while let Some(at) = open.pop() {
                if at != cell && drawn.contains(&at) {
                    continue;
                }
                if at != cell && !above.contains(&at) {
                    own.push(at);
                    continue;
                }
                let (level, x, y) = at;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    open.push((level + 1, 2 * x + dx, 2 * y + dy));
                }
            }
            own.sort_unstable();
            own
        })
        .collect()
}

/// Where `piece`, a cell within `cell`, lies in `cell`'s texture
/// coordinates: `u` from its west side, `v` from its north side (texture
/// rows run south), and how many times smaller it is. Powers of two, so
/// every bound is exact in `f32`.
fn piece_rect(cell: TileCell, piece: TileCell) -> ([f32; 2], [f32; 2], f32) {
    let k = piece.0 - cell.0;
    let s = (1u64 << k) as f32;
    let (ix, iy) = (
        (piece.1 - (cell.1 << k)) as f32,
        (piece.2 - (cell.2 << k)) as f32,
    );
    // `v` is 1 at the south side: the piece's rows run from its north side,
    // `iy + 1` cells up from the south, down to `iy`.
    (
        [ix / s, (ix + 1.0) / s],
        [1.0 - (iy + 1.0) / s, 1.0 - iy / s],
        s,
    )
}

/// A mesh being cut: its vertices, as they are added.
struct Cutting {
    /// About the origin, in `f64`: a vertex the cut makes is placed exactly,
    /// and rounded once, about its own piece's origin ([`clipped`]).
    positions: Vec<DVec3>,
    normals: Option<Vec<[f32; 3]>>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    /// The origin the positions are about, and the tile's cell: where on
    /// the globe a texture coordinate is (`Cutting::placed`).
    origin: DVec3,
    cell: TileCell,
}

impl Cutting {
    /// The vertex where the edge between vertices `i` and `j` crosses the
    /// line where texture coordinate `axis` is `c`: on the edge, worked out
    /// from its two ends taken in one order whichever triangle asks, so
    /// that the two triangles sharing the edge share the vertex.
    fn crossing(
        &mut self,
        made: &mut HashMap<(u32, u32), u32>,
        i: u32,
        j: u32,
        axis: usize,
        c: f32,
    ) -> u32 {
        let (a, b) = (i.min(j), i.max(j));
        if let Some(&index) = made.get(&(a, b)) {
            return index;
        }
        let (ua, ub) = (self.uvs[a as usize], self.uvs[b as usize]);
        let t = (f64::from(c) - f64::from(ua[axis])) / (f64::from(ub[axis]) - f64::from(ua[axis]));
        let lerp = |p: f32, q: f32| (f64::from(p) + (f64::from(q) - f64::from(p)) * t) as f32;
        let (pa, pb) = (self.positions[a as usize], self.positions[b as usize]);
        let mut uv = [lerp(ua[0], ub[0]), lerp(ua[1], ub[1])];
        uv[axis] = c;
        // On the tile's own side — an edge of its border cut across — the
        // vertex stays on that edge, as the tile's own vertices there are:
        // it is the tile's side, met by its neighbours as any side is.
        let on_its_side =
            (0..2).any(|k| k != axis && ua[k] == ub[k] && (ua[k] == 0.0 || ua[k] == 1.0));
        let on_the_chord = pa.lerp(pb, t);
        self.positions.push(if on_its_side {
            on_the_chord
        } else {
            self.placed(on_the_chord, uv)
        });
        self.uvs.push(uv);
        if let Some(normals) = self.normals.as_mut() {
            let (na, nb) = (
                Vec3::from(normals[a as usize]),
                Vec3::from(normals[b as usize]),
            );
            normals.push(na.lerp(nb, t as f32).normalize_or_zero().to_array());
        }
        let index = self.positions.len() as u32 - 1;
        made.insert((a, b), index);
        index
    }

    /// A vertex made on a chord of the mesh, about the origin, put where its
    /// texture coordinates are on the globe at the chord's height. A chord of
    /// a tile stood in from levels up spans hundreds of kilometres, and its
    /// middle is tens of metres off the meridian and parallel its texture
    /// coordinates name: a piece's side made there would be pulled across
    /// onto the tile beside it — sideways, by more than the thin triangles a
    /// cut makes along it are wide, which turns them over. Put on its place,
    /// it only rises or falls to the ground beside it.
    fn placed(&self, on_the_chord: DVec3, uv: [f32; 2]) -> DVec3 {
        use crate::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};
        let (level, x, y) = self.cell;
        let span = std::f64::consts::PI / libm::exp2(f64::from(level));
        let height = ecef_to_geodetic(self.origin + on_the_chord).height;
        let at = geodetic_to_ecef(Geodetic {
            lon: -std::f64::consts::PI + (x as f64 + f64::from(uv[0])) * span,
            lat: -std::f64::consts::FRAC_PI_2 + (y as f64 + 1.0 - f64::from(uv[1])) * span,
            height,
        });
        at - self.origin
    }

    /// Every triangle crossing the line where texture coordinate `axis` is
    /// `c` split on it, into the two polygons either side, fanned in the
    /// triangle's own turn. A vertex on the line is on both sides.
    fn cut_along(&mut self, axis: usize, c: f32) {
        let mut made = HashMap::default();
        let triangles: Vec<[u32; 3]> = self.indices.as_chunks::<3>().0.to_vec();
        let mut indices = Vec::with_capacity(self.indices.len() + 12);
        for t in triangles {
            let s = t.map(|i| self.uvs[i as usize][axis] - c);
            if s.iter().all(|d| *d >= 0.0) || s.iter().all(|d| *d <= 0.0) {
                indices.extend_from_slice(&t);
                continue;
            }
            let (mut below, mut above) = (Vec::with_capacity(4), Vec::with_capacity(4));
            for k in 0..3 {
                let (i, j, si, sj) = (t[k], t[(k + 1) % 3], s[k], s[(k + 1) % 3]);
                if si <= 0.0 {
                    below.push(i);
                }
                if si >= 0.0 {
                    above.push(i);
                }
                if (si < 0.0 && sj > 0.0) || (si > 0.0 && sj < 0.0) {
                    let m = self.crossing(&mut made, i, j, axis, c);
                    below.push(m);
                    above.push(m);
                }
            }
            for polygon in [below, above] {
                for k in 1..polygon.len().saturating_sub(1) {
                    indices.extend_from_slice(&[polygon[0], polygon[k], polygon[k + 1]]);
                }
            }
        }
        self.indices = indices;
    }
}

/// The parts of tile `cell`'s mesh over each of `pieces` — cells within
/// it — about the same origin, each in its piece's own texture coordinates.
///
/// The cut is the mesh's own geometry: every triangle crossing a piece's
/// side is split where its edges cross that side, the new vertex at the
/// edge's height, on the place on the globe its texture coordinates name
/// (`Cutting::placed`) — a piece's surface is the tile's, its sides on
/// their meridians and parallels — and two pieces that share a side share
/// its vertices to the bit (one mesh is cut, then shared out). A triangle goes to the piece its middle is in; one in none of them
/// — ground a finer tile draws — is dropped. A skirt hung from a side goes
/// with the stretch of side it hangs from. Empty for a mesh with no texture
/// coordinates, which cannot be told where it is.
pub fn clipped(
    mesh: &DecodedMesh,
    origin: DVec3,
    cell: TileCell,
    pieces: &[TileCell],
) -> Vec<(DVec3, DecodedMesh)> {
    let Some(uvs) = &mesh.uvs else {
        return Vec::new();
    };
    let rects: Vec<([f32; 2], [f32; 2], f32)> = pieces
        .iter()
        .map(|piece| piece_rect(cell, *piece))
        .collect();
    let mut cutting = Cutting {
        positions: mesh
            .positions
            .iter()
            .map(|p| Vec3::from(*p).as_dvec3())
            .collect(),
        normals: mesh.normals.clone(),
        uvs: uvs.clone(),
        indices: mesh.indices.clone(),
        origin,
        cell,
    };
    for axis in 0..2 {
        let mut lines: Vec<f32> = rects
            .iter()
            .flat_map(|r| if axis == 0 { r.0 } else { r.1 })
            .filter(|c| *c > 0.0 && *c < 1.0)
            .collect();
        lines.sort_by(f32::total_cmp);
        lines.dedup();
        for c in lines {
            cutting.cut_along(axis, c);
        }
    }
    let mut shares: Vec<Vec<u32>> = vec![Vec::new(); pieces.len()];
    for t in cutting.indices.as_chunks::<3>().0 {
        let middle = |axis: usize| {
            t.iter()
                .map(|i| f64::from(cutting.uvs[*i as usize][axis]))
                .sum::<f64>()
                / 3.0
        };
        let (u, v) = (middle(0), middle(1));
        let inside = |r: &([f32; 2], [f32; 2], f32)| {
            (f64::from(r.0[0])..=f64::from(r.0[1])).contains(&u)
                && (f64::from(r.1[0])..=f64::from(r.1[1])).contains(&v)
        };
        if let Some(k) = rects.iter().position(inside) {
            shares[k].extend_from_slice(t);
        }
    }
    shares
        .into_iter()
        .zip(&rects)
        .map(|(indices, (us, vs, s))| {
            let mut index = vec![u32::MAX; cutting.positions.len()];
            let mut out = DecodedMesh {
                bound: None,
                positions: Vec::new(),
                normals: cutting.normals.as_ref().map(|_| Vec::new()),
                uvs: Some(Vec::new()),
                indices: Vec::with_capacity(indices.len()),
                material: mesh.material,
            };
            // The piece's own origin: on the lattice by the middle of its
            // vertices, as a tile of its size would have one — its vertices
            // rounded once, about it, to well under a millimetre, where
            // about the tile's own, kilometres away for a tile stood in from
            // levels up, they would be rounded by up to half a metre: more
            // than the thin triangles a cut leaves along a side are high.
            let used: Vec<u32> = {
                let mut seen = vec![false; cutting.positions.len()];
                indices
                    .iter()
                    .copied()
                    .filter(|i| !std::mem::replace(&mut seen[*i as usize], true))
                    .collect()
            };
            let middle = used
                .iter()
                .map(|i| cutting.positions[*i as usize])
                .sum::<DVec3>()
                / used.len().max(1) as f64;
            let at = if used.is_empty() {
                origin
            } else {
                on_lattice(origin + middle)
            };
            let shift = origin - at;
            for i in indices {
                let slot = &mut index[i as usize];
                if *slot == u32::MAX {
                    *slot = out.positions.len() as u32;
                    out.positions
                        .push((cutting.positions[i as usize] + shift).as_vec3().to_array());
                    if let (Some(to), Some(from)) = (out.normals.as_mut(), &cutting.normals) {
                        to.push(from[i as usize]);
                    }
                    let [u, v] = cutting.uvs[i as usize];
                    if let Some(to) = out.uvs.as_mut() {
                        to.push([(u - us[0]) * s, (v - vs[0]) * s]);
                    }
                }
                out.indices.push(*slot);
            }
            (at, out)
        })
        .collect()
}

/// The pieces of a tile cut by `cut`, as drawn: each of `mesh`'s parts
/// ([`clipped`]) split, pinned and moved by its own plan, every correction
/// in its vertices — [`displaced`]'s arithmetic — in its own texture
/// coordinates, with its cell.
pub fn drawn_pieces(
    mesh: &DecodedMesh,
    origin: DVec3,
    cut: &Cut,
) -> Vec<(TileCell, DVec3, DecodedMesh)> {
    let cells: Vec<TileCell> = cut.pieces.iter().map(|p| p.0).collect();
    clipped(mesh, origin, cut.cell, &cells)
        .into_iter()
        .zip(&cut.pieces)
        .map(|((at, piece), (cell, stitch))| {
            let mut drawn = drawn_mesh(&piece, at, stitch);
            if let Some(uvs) = &drawn.uvs {
                for (p, uv) in drawn.positions.iter_mut().zip(uvs) {
                    *p = (Vec3::from(*p) + stitch.offset(*uv, cut.band)).to_array();
                }
            }
            (*cell, at, drawn)
        })
        .collect()
}

/// The pieces of [`drawn_pieces`] as one mesh, in the tile's own texture
/// coordinates. With no piece at all — finer tiles draw the whole tile —
/// one vertex and a triangle with no area, so that a renderer has buffers
/// to bind and draws nothing.
fn assembled(mesh: &DecodedMesh, origin: DVec3, cut: &Cut) -> DecodedMesh {
    if mesh.uvs.is_none() {
        return mesh.clone();
    }
    let mut out = DecodedMesh {
        bound: None,
        positions: Vec::new(),
        normals: mesh.normals.as_ref().map(|_| Vec::new()),
        uvs: Some(Vec::new()),
        indices: Vec::new(),
        material: mesh.material,
    };
    for (at, piece) in drawn_cut(mesh, origin, cut) {
        let base = out.positions.len() as u32;
        let shift = at - origin;
        out.positions.extend(
            piece
                .positions
                .iter()
                .map(|p| (Vec3::from(*p).as_dvec3() + shift).as_vec3().to_array()),
        );
        if let (Some(to), Some(from)) = (out.normals.as_mut(), &piece.normals) {
            to.extend_from_slice(from);
        }
        if let (Some(to), Some(from)) = (out.uvs.as_mut(), &piece.uvs) {
            to.extend_from_slice(from);
        }
        out.indices.extend(piece.indices.iter().map(|i| base + i));
    }
    if out.indices.is_empty() {
        out.positions = mesh.positions.iter().take(1).copied().collect();
        out.normals = mesh
            .normals
            .as_ref()
            .map(|n| n.iter().take(1).copied().collect());
        out.uvs = mesh
            .uvs
            .as_ref()
            .map(|uv| uv.iter().take(1).copied().collect());
        if !out.positions.is_empty() {
            out.indices = vec![0, 0, 0];
        }
    }
    out
}

/// The pieces of [`drawn_pieces`] as a renderer draws them: each about its
/// own origin, its texture coordinates the tile's — what the tile's
/// imagery and drapes are sampled with. A renderer that places each piece
/// by its own origin draws the cut to the precision of a tile of the
/// piece's size; one mesh about the tile's origin ([`drawn_mesh`]) rounds
/// it to that origin, kilometres away for a tile stood in from levels up.
pub fn drawn_cut(mesh: &DecodedMesh, origin: DVec3, cut: &Cut) -> Vec<(DVec3, DecodedMesh)> {
    drawn_pieces(mesh, origin, cut)
        .into_iter()
        .map(|(cell, at, mut piece)| {
            let (us, vs, s) = piece_rect(cut.cell, cell);
            if let Some(uvs) = piece.uvs.as_mut() {
                for uv in uvs {
                    *uv = [us[0] + uv[0] / s, vs[0] + uv[1] / s];
                }
            }
            (at, piece)
        })
        .collect()
}

/// [`plan`] for a frame whose drawn tiles may lie within one another — an
/// ancestor standing in for descendants that have not landed, beside those
/// that have: each tile within which finer tiles are drawn is cut into the
/// cells that are its own ([`own_cells`]) and drawn as those
/// ([`Stitch::cut`]); `meshes` are the tiles' meshes, `None` for one that
/// is not to be cut (it is drawn whole, as by [`plan`]). A tile with no
/// finer tile drawn within it is planned as [`plan`] plans it.
pub fn plan_cut(
    tiles: &[Tile<'_>],
    meshes: &[Option<&DecodedMesh>],
    roots: (u64, u64),
    band: f32,
) -> Vec<Stitch> {
    let cells: Vec<TileCell> = tiles.iter().map(|t| (t.level, t.x, t.y)).collect();
    let own = own_cells(&cells);
    let whole = |n: usize| own[n].len() == 1 && own[n][0] == cells[n];
    let cuttable = |n: usize| {
        meshes
            .get(n)
            .copied()
            .flatten()
            .filter(|mesh| mesh.uvs.is_some() && !whole(n))
    };
    // The pieces' sides, made before the tiles that read them.
    let piece_edges: Vec<Vec<Edges>> = (0..tiles.len())
        .map(|n| match cuttable(n) {
            Some(mesh) => clipped(mesh, tiles[n].edges.origin, cells[n], &own[n])
                .iter()
                .map(|(at, piece)| {
                    Edges::of_vertices_lit(
                        *at,
                        &piece.positions,
                        piece.uvs.as_deref().unwrap_or(&[]),
                        piece.normals.as_deref(),
                    )
                })
                .collect(),
            None => Vec::new(),
        })
        .collect();
    let mut drawn: Vec<Tile<'_>> = Vec::with_capacity(tiles.len());
    let mut whose: Vec<(usize, Option<usize>)> = Vec::with_capacity(tiles.len());
    for (n, tile) in tiles.iter().enumerate() {
        if cuttable(n).is_some() {
            for (k, edges) in piece_edges[n].iter().enumerate() {
                let (level, x, y) = own[n][k];
                drawn.push(Tile {
                    level,
                    x,
                    y,
                    source: tile.source,
                    edges,
                });
                whose.push((n, Some(k)));
            }
        } else {
            drawn.push(*tile);
            whose.push((n, None));
        }
    }
    let mut out: Vec<Stitch> = (0..tiles.len())
        .map(|n| Stitch {
            cut: cuttable(n).map(|_| Cut {
                cell: cells[n],
                band,
                pieces: Vec::new(),
            }),
            ..Stitch::default()
        })
        .collect();
    let pieces: Vec<bool> = whose.iter().map(|(_, k)| k.is_some()).collect();
    for ((n, piece), stitch) in whose
        .into_iter()
        .zip(plan_with_pieces(&drawn, &pieces, roots, band))
    {
        match piece {
            Some(k) => {
                if let Some(cut) = out[n].cut.as_mut() {
                    cut.pieces.push((own[n][k], stitch));
                }
            }
            None => out[n] = stitch,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    /// **The normal survives its fold.** Over the whole sphere — a grid of
    /// directions a degree apart, the poles and the six axes, and the
    /// octahedron's own edges — the normal unfolded is within 2e-6 rad
    /// (0.0001°) of the one folded, for a unit normal and one 1e5 times
    /// shorter or longer alike.
    #[test]
    fn a_normal_folded_and_unfolded_is_the_same_direction() {
        let mut dirs: Vec<Vec3> = vec![
            Vec3::X,
            -Vec3::X,
            Vec3::Y,
            -Vec3::Y,
            Vec3::Z,
            -Vec3::Z,
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(-1.0, -1.0, 0.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(0.0, -1.0, -1.0),
        ];
        for lat in -90..=90 {
            for lon in -180..180 {
                let (lat, lon) = (f64::from(lat).to_radians(), f64::from(lon).to_radians());
                dirs.push(
                    DVec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()).as_vec3(),
                );
            }
        }
        let mut worst = 0.0f64;
        for d in dirs {
            let d = d.normalize();
            for scale in [1.0f32, 1.0e-5, 1.0e5] {
                let back = Vec3::from(unfolded_normal(folded_normal((d * scale).to_array())));
                assert!((back.length() - 1.0).abs() < 1.0e-6, "{d:?}: {back:?}");
                // The chord between the two unit vectors: the angle, to
                // within its cube (an arccosine of a dot product in f32 is
                // blind below 3e-4 rad).
                let angle = f64::from((back - d).length());
                worst = worst.max(angle);
                assert!(angle < 2.0e-6, "{d:?} × {scale}: {angle:e} rad off");
            }
        }
        // No normal (a mesh that has none, zeroed): the frame's vertical.
        assert_eq!(unfolded_normal(folded_normal([0.0; 3])), [0.0, 0.0, 1.0]);
        println!("the fold's largest error: {worst:e} rad");
    }

    /// A band part-way between two plans' strips is drawn as the mix of the
    /// two: the strips between move every vertex as mixing the offsets would.
    #[test]
    fn strips_between_two_plans_move_a_vertex_as_the_mix_of_both() {
        let knots = |pairs: &[(f32, [f32; 3])]| -> Vec<Knot> {
            pairs
                .iter()
                .map(|(along, delta)| Knot {
                    along: *along,
                    delta: *delta,
                })
                .collect()
        };
        let a = Strips {
            sides: [
                knots(&[
                    (0.0, [1.0, 0.0, 0.0]),
                    (0.5, [3.0, -1.0, 0.0]),
                    (1.0, [0.0, 0.0, 2.0]),
                ]),
                Vec::new(),
                knots(&[(0.0, [0.0, 2.0, 0.0]), (1.0, [0.0, 0.0, 0.0])]),
                knots(&[(0.0, [1.0, 0.0, 0.0]), (1.0, [2.0, 2.0, 2.0])]),
            ],
            corners: [
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 2.0],
            ],
        };
        let b = Strips {
            sides: [
                knots(&[
                    (0.0, [0.0, 1.0, 0.0]),
                    (0.25, [0.0, 4.0, 1.0]),
                    (1.0, [0.0, 0.0, 0.0]),
                ]),
                knots(&[
                    (0.0, [0.0, 0.0, 0.0]),
                    (0.75, [5.0, 0.0, 0.0]),
                    (1.0, [0.0, 1.0, 0.0]),
                ]),
                Vec::new(),
                Vec::new(),
            ],
            corners: [
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
            ],
        };
        for m in [0.0, 0.3, 0.5, 0.9, 1.0] {
            let mixed = Strips::between(&a, &b, m);
            for i in 0..=20 {
                for j in 0..=20 {
                    let uv = [i as f32 / 20.0, j as f32 / 20.0];
                    let want = a.offset(uv, BAND).lerp(b.offset(uv, BAND), m);
                    let got = mixed.offset(uv, BAND);
                    assert!(
                        (got - want).length() < 1e-5,
                        "{got} for {want} at {uv:?}, {m}"
                    );
                }
            }
        }
        // The strips of a plan are the plan's.
        let plan = Stitch {
            sides: b.sides.clone(),
            ..Stitch::default()
        };
        assert_eq!(Strips::of(&plan).packed(&plan), plan.packed());
    }

    /// A side of `n` knots along a parabola: no knot on the line between
    /// its neighbours.
    fn curved(n: usize, scale: f32) -> Vec<Knot> {
        (0..n)
            .map(|i| {
                let along = i as f32 / (n - 1) as f32;
                Knot {
                    along,
                    delta: [0.0, 0.0, scale * along * (1.0 - along)],
                }
            })
            .collect()
    }

    /// **Strips with more knots than a renderer's rows are fitted to them,
    /// the band and never the edge.** A pinned side gives up its knots
    /// first, every side keeps its two ends, strips that fit are left as
    /// they are, and the same strips fit the same way.
    #[test]
    fn strips_fit_a_renderers_rows_from_their_pinned_sides_first() {
        let strips = Strips {
            sides: [
                curved(129, 8.0),
                curved(5, 1.0),
                curved(129, 3.0),
                Vec::new(),
            ],
            corners: [[0.0; 3]; 4],
        };
        assert_eq!(strips.fitted(400, [true; 4]), strips);
        let pinned = [true, false, true, false];
        let fitted = strips.fitted(200, pinned);
        assert_eq!(fitted.knots(), 200);
        assert_eq!(
            fitted.sides[1], strips.sides[1],
            "an unpinned side was cut first"
        );
        assert!(fitted.sides[3].is_empty());
        for side in [0, 2] {
            let (was, now) = (&strips.sides[side], &fitted.sides[side]);
            assert_eq!(now.first(), was.first());
            assert_eq!(now.last(), was.last());
        }
        assert_eq!(fitted.corners, strips.corners);
        assert_eq!(strips.fitted(200, pinned), fitted);
        // With every pinned knot spent, the others go, ends kept.
        let tight = strips.fitted(7, pinned);
        assert_eq!(tight.knots(), 7);
        assert_eq!(tight.sides[0].len() + tight.sides[2].len(), 4);
        assert_eq!(tight.sides[1].len(), 3);
        // The band moves no vertex much from where the whole strips put it.
        for i in 0..=64 {
            let uv = [0.1, i as f32 / 64.0];
            let (whole, fit) = (strips.offset(uv, BAND), fitted.offset(uv, BAND));
            assert!(
                (whole - fit).length() < 0.05,
                "{whole} against {fit} at {uv:?}"
            );
        }
    }
    use crate::content::MaterialDesc;
    use crate::geo::{geodetic_to_ecef, Geodetic};
    use crate::seam::{residuals, Drawn, Tolerance};
    use std::f64::consts::PI;

    /// A made-up relief, different at every level so that two levels do not
    /// state the same ground: metres apart, as a source's are.
    fn relief(level: u32, lon: f64, lat: f64) -> f64 {
        let (x, y) = (lon * 6.4e6 / 300.0, lat * 6.4e6 / 300.0);
        800.0
            + 200.0 * (x * 0.31).sin() * (y * 0.27).cos()
            + 6.0 * ((x * 1.7 + f64::from(level) * 2.1).sin() + (y * 1.3 - f64::from(level)).cos())
    }

    /// Tile `level/x/y` as a grid of `n` spacings a side over [`relief`],
    /// with a skirt `skirt` metres deep on every side if asked.
    fn tile(level: u32, x: u64, y: u64, n: usize, skirt: Option<f64>) -> DecodedTileContent {
        tile_over(level, x, y, n, skirt, &|lon, lat| relief(level, lon, lat))
    }

    fn tile_over(
        level: u32,
        x: u64,
        y: u64,
        n: usize,
        skirt: Option<f64>,
        height: &dyn Fn(f64, f64) -> f64,
    ) -> DecodedTileContent {
        let size = PI / 2f64.powi(level as i32);
        let (west, south) = (-PI + x as f64 * size, -PI / 2.0 + y as f64 * size);
        let at = |u: f64, north: f64, drop: f64| {
            let (lon, lat) = (west + u * size, south + north * size);
            geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: height(lon, lat) - drop,
            })
        };
        let origin = at(0.5, 0.5, 0.0);
        let mut positions = Vec::new();
        let mut uvs = Vec::new();
        let mut indices = Vec::new();
        for j in 0..=n {
            for i in 0..=n {
                let (u, north) = (i as f64 / n as f64, j as f64 / n as f64);
                positions.push((at(u, north, 0.0) - origin).as_vec3().to_array());
                uvs.push([u as f32, 1.0 - north as f32]);
            }
        }
        let row = n as u32 + 1;
        for j in 0..n as u32 {
            for i in 0..n as u32 {
                let a = j * row + i;
                indices.extend_from_slice(&[a, a + 1, a + row, a + row, a + 1, a + row + 1]);
            }
        }
        if let Some(depth) = skirt {
            let on_side = |side: usize, k: usize| -> (usize, usize) {
                match side {
                    0 => (0, k),
                    1 => (k, 0),
                    2 => (n, k),
                    _ => (k, n),
                }
            };
            for side in 0..4 {
                let base = positions.len() as u32;
                for k in 0..=n {
                    let (i, j) = on_side(side, k);
                    let (u, north) = (i as f64 / n as f64, j as f64 / n as f64);
                    positions.push((at(u, north, depth) - origin).as_vec3().to_array());
                    uvs.push([u as f32, 1.0 - north as f32]);
                }
                for k in 0..n as u32 {
                    let top = |k: u32| {
                        let (i, j) = on_side(side, k as usize);
                        j as u32 * row + i as u32
                    };
                    indices.extend_from_slice(&[
                        top(k),
                        top(k + 1),
                        base + k,
                        base + k,
                        top(k + 1),
                        base + k + 1,
                    ]);
                }
            }
        }
        DecodedTileContent {
            points: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            meshes: vec![DecodedMesh {
                bound: None,
                positions,
                normals: None,
                uvs: Some(uvs),
                indices,
                material: MaterialDesc::default(),
            }],
            textures: Vec::new(),
            imagery: Vec::new(),
            local_origin_ecef: origin,
            transform_local: Mat4::IDENTITY,
        }
    }

    type Made = (u32, u64, u64, DecodedTileContent);

    fn stitched_with(made: &[Made], band: f32, mutate: &dyn Fn(&mut Stitch)) -> Vec<Made> {
        let edges: Vec<Edges> = made.iter().map(|m| Edges::of(&m.3)).collect();
        let tiles: Vec<Tile<'_>> = made
            .iter()
            .zip(&edges)
            .map(|(m, edges)| Tile {
                level: m.0,
                x: m.1,
                y: m.2,
                source: m.0,
                edges,
            })
            .collect();
        made.iter()
            .zip(plan(&tiles, (2, 1), band))
            .map(|(m, mut stitch)| {
                mutate(&mut stitch);
                (m.0, m.1, m.2, displaced(&m.3, &stitch, band, 1.0))
            })
            .collect()
    }

    fn stitched(made: &[Made]) -> Vec<Made> {
        stitched_with(made, BAND, &|_| {})
    }

    /// The largest residual among the tiles' shared edges, in metres, and
    /// how many edges they share.
    fn left(made: &[Made]) -> (f64, usize) {
        let drawn: Vec<Drawn<'_>> = made
            .iter()
            .map(|m| Drawn {
                level: m.0,
                x: m.1,
                y: m.2,
                content: &m.3,
            })
            .collect();
        let found = residuals(&drawn, (2, 1), None, Tolerance::Metres(0.001));
        (found.metres[0], found.shared)
    }

    /// Level 14 near 45° north: tiles of about a kilometre.
    const X: u64 = 9000;
    const Y: u64 = 6200;

    /// A level-14 tile and the two level-15 tiles along its east side.
    fn one_level_apart() -> Vec<Made> {
        vec![
            (14, X, Y, tile(14, X, Y, 8, Some(40.0))),
            (
                15,
                2 * X + 2,
                2 * Y,
                tile(15, 2 * X + 2, 2 * Y, 8, Some(20.0)),
            ),
            (
                15,
                2 * X + 2,
                2 * Y + 1,
                tile(15, 2 * X + 2, 2 * Y + 1, 8, Some(20.0)),
            ),
        ]
    }

    #[test]
    fn two_tiles_a_level_apart_are_put_on_one_line() {
        let made = one_level_apart();
        let (before, shared) = left(&made);
        assert_eq!(
            shared, 3,
            "the coarse tile and each fine one, and the fine pair"
        );
        assert!(before > 2.0, "the levels part by metres: {before}");
        let (after, _) = left(&stitched(&made));
        assert!(after < 1.0e-2, "what is left is rounding: {after} m");
    }

    #[test]
    fn the_finer_tiles_keep_their_edges() {
        let made = one_level_apart();
        let after = stitched(&made);
        // Every vertex of the coarse tile's east side is at a place a fine
        // tile has one too: the fine tiles decide there, and are drawn as
        // their sources put them.
        for fine in &made[1..] {
            let i = made.iter().position(|m| m.1 == fine.1 && m.2 == fine.2);
            let is = &after[i.expect("drawn")].3.meshes[0].positions;
            assert_eq!(
                fine.3.meshes[0].positions,
                is[..fine.3.meshes[0].positions.len()],
                "a fine tile's vertices are where they were"
            );
        }
        // The coarse tile gains the fine tiles' vertices, on their
        // segments: the two edges are the same segments, not a vertex of
        // one against the middle of a segment of the other — and its own
        // vertices there are moved onto the finer statement.
        let (was, is) = (
            &made[0].3.meshes[0].positions,
            &after[0].3.meshes[0].positions,
        );
        assert!(is.len() > was.len());
        assert_ne!(*was, is[..was.len()]);
        let (coarse, fine) = (Edges::of(&after[0].3), Edges::of(&after[1].3));
        let south_half = coarse.sides[2].iter().filter(|p| p.along <= 0.5).count();
        assert_eq!(south_half, fine.sides[0].len());
    }

    #[test]
    fn tiles_several_levels_apart_are_put_on_one_line() {
        // A level-13 tile, and along its east side one level-14 tile and,
        // north of it, two of level 16 and one of level 15.
        let (x, y) = (X / 2, Y / 2);
        let mut made = vec![
            (13, x, y, tile(13, x, y, 6, Some(80.0))),
            (14, 2 * x + 2, 2 * y, tile(14, 2 * x + 2, 2 * y, 8, None)),
            (
                15,
                4 * x + 4,
                4 * y + 2,
                tile(15, 4 * x + 4, 4 * y + 2, 8, None),
            ),
        ];
        for k in 0..2 {
            let (fx, fy) = (8 * x + 8, 8 * y + 6 + k);
            made.push((16, fx, fy, tile(16, fx, fy, 5, Some(10.0))));
        }
        let (before, shared) = left(&made);
        assert_eq!(shared, 7);
        assert!(before > 2.0, "{before}");
        let (after, _) = left(&stitched(&made));
        assert!(after < 1.0e-2, "{after} m");
    }

    #[test]
    fn where_four_tiles_meet_the_finest_has_the_ground() {
        // Around one point: a level-14 tile to the south-west, level-15
        // tiles to the south-east and north-west, a level-16 to the
        // north-east.
        let (cx, cy) = (X + 1, Y + 1);
        let made = vec![
            (14, cx - 1, cy - 1, tile(14, cx - 1, cy - 1, 8, None)),
            (
                15,
                2 * cx,
                2 * cy - 1,
                tile(15, 2 * cx, 2 * cy - 1, 8, None),
            ),
            (
                15,
                2 * cx - 1,
                2 * cy,
                tile(15, 2 * cx - 1, 2 * cy, 8, None),
            ),
            (16, 4 * cx, 4 * cy, tile(16, 4 * cx, 4 * cy, 8, None)),
        ];
        let corner = |m: &Made, uv: [f32; 2]| {
            let mesh = &m.3.meshes[0];
            let i = mesh
                .uvs
                .as_ref()
                .expect("uvs")
                .iter()
                .position(|at| *at == uv)
                .expect("a corner vertex");
            m.3.local_origin_ecef + Vec3::from(mesh.positions[i]).as_dvec3()
        };
        let at = |made: &[Made]| {
            [
                corner(&made[0], [1.0, 0.0]),
                corner(&made[1], [0.0, 0.0]),
                corner(&made[2], [1.0, 1.0]),
                corner(&made[3], [0.0, 1.0]),
            ]
        };
        let before = at(&made);
        assert!((before[0] - before[3]).length() > 1.0);
        let after = at(&stitched(&made));
        assert_eq!(after[3], before[3], "the finest stays");
        for other in &after[..3] {
            assert!((*other - after[3]).length() < 1.0e-2, "{after:?}");
        }
        assert!(left(&stitched(&made)).0 < 1.0e-2);
        // The rule by its absence: a corner left where each side's own line
        // puts it leaves the coarser tiles' corners off the point the
        // level-16 tile has: lines that end at two heights.
        let broken = stitched_with(&made, BAND, &|stitch| {
            for knots in &mut stitch.sides {
                if let Some(first) = knots.first_mut() {
                    first.delta = [0.0; 3];
                }
            }
        });
        assert!(left(&broken).0 > 0.5, "{}", left(&broken).0);
    }

    #[test]
    fn a_corner_against_the_middle_of_a_moved_segment_is_on_it() {
        // Three levels around one point: a level-13 tile west; east of it
        // a level-14 tile of two triangles, whose north-west corner —
        // moved onto the level-13 tile — takes the whole of its north
        // side with it; and north of that side two level-15 tiles, whose
        // shared corner falls in its middle. The point they meet at is on
        // the side as it is drawn, not as its mesh had it.
        let (x, y) = (X / 2, Y / 2);
        let made = vec![
            (13, x, y, tile(13, x, y, 5, None)),
            (14, 2 * x + 2, 2 * y, tile(14, 2 * x + 2, 2 * y, 1, None)),
            (
                15,
                4 * x + 4,
                4 * y + 2,
                tile(15, 4 * x + 4, 4 * y + 2, 4, None),
            ),
            (
                15,
                4 * x + 5,
                4 * y + 2,
                tile(15, 4 * x + 5, 4 * y + 2, 4, None),
            ),
        ];
        assert!(left(&made).0 > 2.0);
        let (after, shared) = left(&stitched(&made));
        assert_eq!(shared, 5);
        assert!(after < 1.0e-2, "{after} m");
    }

    #[test]
    fn a_side_with_nothing_across_it_stays_where_it_is() {
        let made = one_level_apart();
        let edges: Vec<Edges> = made.iter().map(|m| Edges::of(&m.3)).collect();
        let tiles: Vec<Tile<'_>> = made
            .iter()
            .zip(&edges)
            .map(|(m, edges)| Tile {
                level: m.0,
                x: m.1,
                y: m.2,
                source: m.0,
                edges,
            })
            .collect();
        let plans = plan(&tiles, (2, 1), BAND);
        // The fine tiles decide where they meet the coarse one: nothing of
        // theirs moves.
        assert!(plans[1].sides.iter().all(Vec::is_empty), "{:?}", plans[1]);
        // The coarse tile: the two fine tiles east of it, nothing west,
        // south or north.
        assert_eq!(plans[0].across, [None, None, Some(15), None]);
        assert!(!plans[0].sides[2].is_empty());
        assert!(plans[0].sides[0].is_empty());
        // Its south side moves at the one corner a fine tile has.
        let south = &plans[0].sides[1];
        assert!(south.last().is_some_and(|k| k.delta != [0.0; 3]));
        // …fading over the band, and not at all past it.
        assert!(
            south
                .iter()
                .all(|k| (k.delta == [0.0; 3]) == (k.along <= 1.0 - BAND)),
            "{south:?}"
        );
        // A vertex on the west side, away from every corrected side, is
        // where it was; so is one in the middle.
        for uv in [[0.0, 0.5], [0.5, 0.5], [0.25, 0.3]] {
            assert_eq!(plans[0].offset(uv, BAND), Vec3::ZERO, "{uv:?}");
        }
    }

    #[test]
    fn a_tile_cut_from_coarser_data_gains_its_neighbours_vertices() {
        // West, a tile with many vertices on its edge; east, one of the
        // same level with three — as a tile cut from an ancestor has — and a
        // surface of its own.
        let made = vec![
            (15, 2 * X, 2 * Y, tile(15, 2 * X, 2 * Y, 16, Some(20.0))),
            (
                15,
                2 * X + 1,
                2 * Y,
                tile_over(15, 2 * X + 1, 2 * Y, 2, Some(40.0), &|lon, lat| {
                    relief(14, lon, lat)
                }),
            ),
        ];
        assert!(left(&made).0 > 2.0);
        let after = stitched(&made);
        assert!(left(&after).0 < 1.0e-2, "{} m", left(&after).0);
        // The tile to the east, further north-east in the order, is the one
        // that moves: it has its neighbour's seventeen vertices on that side.
        let east = Edges::of(&after[1].3);
        assert_eq!(east.sides[0].len(), 17);
        assert_eq!(east.sides[2].len(), 3);
        // Without the vertices its edge is on the line only where it had
        // some: the line's bends stand off it.
        let unsplit = stitched_with(&made, BAND, &|stitch| stitch.inserts = Default::default());
        assert!(left(&unsplit).0 > 0.5, "{}", left(&unsplit).0);
    }

    /// Sources side by side at one level, each laying its own declared
    /// steps along its tiles' sides (`tile_steps`) — 76, 152 and 61, the
    /// last a multiple of neither — and stating its own ground: their edges
    /// are put on one line, every vertex of one given to the others where
    /// they lack it. No crack opens between grids of different counts:
    /// what joins them is the stitch, not matching vertex counts.
    #[test]
    fn grids_of_different_steps_side_by_side_are_put_on_one_line() {
        let (x, y) = (2 * X, 2 * Y);
        let made = vec![
            (15, x, y, tile(15, x, y, 76, None)),
            (
                15,
                x + 1,
                y,
                tile_over(15, x + 1, y, 152, None, &|lon, lat| relief(16, lon, lat)),
            ),
            (
                15,
                x + 2,
                y,
                tile_over(15, x + 2, y, 61, None, &|lon, lat| relief(14, lon, lat)),
            ),
            (
                15,
                x,
                y + 1,
                tile_over(15, x, y + 1, 61, None, &|lon, lat| relief(14, lon, lat)),
            ),
        ];
        let (before, shared) = left(&made);
        assert!(shared >= 3, "{shared}");
        assert!(before > 1.0, "the sources part by metres: {before}");
        let after = stitched(&made);
        let (left_after, _) = left(&after);
        assert!(
            left_after < 1.0e-2,
            "what is left is rounding: {left_after} m"
        );
        // The 76-step tile's east side holds the 152-step tile's vertices,
        // and its north side the 61-step tile's: every vertex either has.
        let west = Edges::of(&after[0].3);
        assert!(west.sides[2].len() >= 153, "{}", west.sides[2].len());
        assert!(west.sides[3].len() >= 62, "{}", west.sides[3].len());
    }

    #[test]
    fn the_level_of_the_data_breaks_a_tie_of_levels() {
        let content = tile(15, 2 * X, 2 * Y, 4, None);
        let other = tile_over(15, 2 * X + 1, 2 * Y, 4, None, &|lon, lat| {
            relief(14, lon, lat)
        });
        let (a, b) = (Edges::of(&content), Edges::of(&other));
        let tiles = |source_east: u32| {
            [
                Tile {
                    level: 15,
                    x: 2 * X,
                    y: 2 * Y,
                    source: 15,
                    edges: &a,
                },
                Tile {
                    level: 15,
                    x: 2 * X + 1,
                    y: 2 * Y,
                    source: source_east,
                    edges: &b,
                },
            ]
        };
        // Told nothing, the eastern tile is last by place and keeps its edge.
        let plans = plan(&tiles(15), (2, 1), BAND);
        assert!(!plans[0].is_nothing() && plans[1].is_nothing());
        // Told the eastern one is from level-14 data, the western one, of
        // finer data, keeps its.
        let plans = plan(&tiles(14), (2, 1), BAND);
        assert!(plans[0].is_nothing() && !plans[1].is_nothing());
    }

    #[test]
    fn a_tile_of_two_triangles_takes_its_finer_neighbours_ground() {
        // The sea: four vertices, flat — an edge of its two corners — beside
        // relief two levels finer.
        let (x, y) = (X / 2, Y / 2);
        let mut made = vec![(13, x, y, tile_over(13, x, y, 1, None, &|_, _| 52.0))];
        for k in 0..4 {
            let (fx, fy) = (4 * x + 4, 4 * y + k);
            made.push((15, fx, fy, tile(15, fx, fy, 6, Some(20.0))));
        }
        assert!(left(&made).0 > 100.0);
        let after = stitched(&made);
        assert!(left(&after).0 < 1.0e-2, "{} m", left(&after).0);
        // The relief is where its source put it; the sea has each of its
        // vertices on its side, where the relief has them.
        for (was, is) in made[1..].iter().zip(&after[1..]) {
            let n = was.3.meshes[0].positions.len();
            assert_eq!(was.3.meshes[0].positions, is.3.meshes[0].positions[..n]);
        }
        let edges = Edges::of(&after[0].3);
        assert_eq!(edges.sides[2].len(), 4 * 6 + 1);
        let relief: Vec<DVec3> = after[1..]
            .iter()
            .flat_map(|m| {
                let e = Edges::of(&m.3);
                e.sides[0].iter().map(|p| e.at(p)).collect::<Vec<_>>()
            })
            .collect();
        for post in &edges.sides[2] {
            let at = edges.at(post);
            let near = relief
                .iter()
                .map(|r| (*r - at).length())
                .fold(f64::MAX, f64::min);
            assert!(near < 1.0e-2, "{near} m off the relief's vertex");
        }
    }

    #[test]
    fn the_plan_does_not_depend_on_the_order_tiles_come_in() {
        let made = one_level_apart();
        let mut turned = made.clone();
        turned.reverse();
        let mut again = stitched(&turned);
        again.reverse();
        for (a, b) in stitched(&made).iter().zip(&again) {
            assert_eq!(a.3.meshes[0].positions, b.3.meshes[0].positions);
            assert_eq!(a.3.meshes[0].indices, b.3.meshes[0].indices);
        }
    }

    #[test]
    fn splitting_adds_triangles_and_moves_nothing() {
        let made = one_level_apart();
        let edges: Vec<Edges> = made.iter().map(|m| Edges::of(&m.3)).collect();
        let tiles: Vec<Tile<'_>> = made
            .iter()
            .zip(&edges)
            .map(|(m, edges)| Tile {
                level: m.0,
                x: m.1,
                y: m.2,
                source: m.0,
                edges,
            })
            .collect();
        let plans = plan(&tiles, (2, 1), BAND);
        // The fine tile's west side has 9 vertices over half the coarse
        // side's 9: every other coarse vertex is one it has, so none to add.
        assert!(plans[1].inserts.iter().all(Vec::is_empty));
        // A coarse side of 5 spacings shares none but the ends.
        let coarse = tile(14, X, Y, 5, Some(40.0));
        let edges_coarse = Edges::of(&coarse);
        let mut odd = tiles.clone();
        odd[0].edges = &edges_coarse;
        let plans = plan(&odd, (2, 1), BAND);
        let wanted = plans[1].inserts[0].len();
        assert_eq!(wanted, 2, "{:?}", plans[1].inserts[0]);
        let mesh = &made[1].3.meshes[0];
        let cut = split(mesh, made[1].3.local_origin_ecef, &plans[1].inserts);
        // A surface triangle and a skirt triangle at each.
        assert_eq!(cut.indices.len(), mesh.indices.len() + 6 * wanted);
        assert_eq!(cut.positions.len(), mesh.positions.len() + wanted);
        assert_eq!(cut.positions[..mesh.positions.len()], mesh.positions[..]);
        let area = |m: &DecodedMesh| -> f32 {
            m.indices
                .as_chunks::<3>()
                .0
                .iter()
                .map(|t| {
                    let p = |i: u32| Vec3::from(m.positions[i as usize]);
                    (p(t[1]) - p(t[0])).cross(p(t[2]) - p(t[0])).length() / 2.0
                })
                .sum()
        };
        assert!((area(&cut) - area(mesh)).abs() < 1.0e-3 * area(mesh));
    }

    /// A level step and nothing else: flat ground at 100 m, a level-14
    /// tile and, east of it, two level-15 tiles of sixteen spacings 3 m
    /// higher.
    fn a_step() -> Vec<Made> {
        let fine = |y: u64| {
            let x = 2 * X + 2;
            (15, x, y, tile_over(15, x, y, 16, None, &|_, _| 103.0))
        };
        vec![
            (14, X, Y, tile_over(14, X, Y, 32, None, &|_, _| 100.0)),
            fine(2 * Y),
            fine(2 * Y + 1),
        ]
    }

    /// The steepest any triangle of the coarse tile — the one that takes
    /// the step — turned, in radians, when stitched with `band`.
    fn hinge(band: f32) -> f32 {
        let made = a_step();
        let after = stitched_with(&made, band, &|_| {});
        let normals = |m: &DecodedMesh| -> Vec<Vec3> {
            m.indices
                .as_chunks::<3>()
                .0
                .iter()
                .map(|t| {
                    let p = |i: u32| Vec3::from(m.positions[i as usize]);
                    (p(t[1]) - p(t[0])).cross(p(t[2]) - p(t[0])).normalize()
                })
                .collect()
        };
        normals(&made[0].3.meshes[0])
            .iter()
            .zip(&normals(&after[0].3.meshes[0]))
            .map(|(a, b)| a.angle_between(*b))
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_band_spreads_the_hinge() {
        // With next to no band only the edge row moves: its triangles turn
        // by the step over one row of the mesh, 3 m over 38 m. Over the
        // band they turn by the step over a quarter of the tile.
        let (sharp, spread) = (hinge(1.0e-3), hinge(BAND));
        assert!(sharp > 0.07, "a crease: {sharp} rad");
        assert!(spread < 0.3 * sharp, "{spread} against {sharp} rad");
        // Past the band nothing has moved.
        let made = one_level_apart();
        let after = stitched(&made);
        let (was, is) = (&made[0].3.meshes[0], &after[0].3.meshes[0]);
        for (i, uv) in was.uvs.as_ref().expect("uvs").iter().enumerate() {
            let inside = uv[0] > BAND && uv[0] < 1.0 - BAND && uv[1] > BAND && uv[1] < 1.0 - BAND;
            if inside {
                assert_eq!(was.positions[i], is.positions[i]);
            }
        }
    }

    #[test]
    fn a_skirt_goes_with_its_edge() {
        let made = one_level_apart();
        let after = stitched(&made);
        let (was, is) = (&made[0].3.meshes[0], &after[0].3.meshes[0]);
        let uvs = was.uvs.as_ref().expect("uvs");
        // Every vertex at one place of the coarse tile's east side moved by
        // one vector, and some by more than nothing.
        let mut moved: HashMap<u32, Vec3> = HashMap::default();
        for (i, uv) in uvs.iter().enumerate().filter(|(_, uv)| uv[0] == 1.0) {
            let by = Vec3::from(is.positions[i]) - Vec3::from(was.positions[i]);
            let first = *moved.entry(uv[1].to_bits()).or_insert(by);
            assert!((first - by).length() < 1.0e-2, "{first} and {by}");
        }
        assert_eq!(moved.len(), 9);
        assert!(moved.values().any(|by| by.length() > 0.5), "{moved:?}");
    }

    #[test]
    fn a_mesh_is_left_its_surface_when_its_skirts_go() {
        let with = tile(14, X, Y, 8, Some(40.0));
        let bare = tile(14, X, Y, 8, None);
        let cut = without_skirts(&with.meshes[0], with.local_origin_ecef);
        assert_eq!(cut.indices, bare.meshes[0].indices);
    }

    #[test]
    fn a_place_stated_twice_a_hair_apart_is_no_skirt() {
        // A mesh cut from another may hold two vertices at one place of a
        // side, a rounding apart. Neither is a foot: the triangles on the
        // lower one are surface, kept when skirts go and cut when the side
        // gains a vertex.
        let mut twice = tile(14, X, Y, 4, None);
        let mesh = &mut twice.meshes[0];
        // The vertex at the middle of the west side, again, a millimetre
        // lower along the tile's up, used by one of its triangles.
        let middle = 2 * 5;
        let up = twice.local_origin_ecef.normalize().as_vec3();
        let lower = (Vec3::from(mesh.positions[middle]) - up * 1.0e-3).to_array();
        mesh.positions.push(lower);
        let uv = mesh.uvs.as_ref().expect("uvs")[middle];
        mesh.uvs.as_mut().expect("uvs").push(uv);
        let again = mesh.positions.len() as u32 - 1;
        let used = mesh
            .indices
            .iter()
            .position(|i| *i == middle as u32)
            .expect("used");
        mesh.indices[used] = again;
        let bare = without_skirts(mesh, twice.local_origin_ecef);
        assert_eq!(
            bare.indices.len(),
            mesh.indices.len(),
            "a surface triangle was taken for a skirt"
        );
    }

    #[test]
    fn a_tile_says_where_it_is_by_its_corners() {
        for (level, x, y) in [
            (14, X, Y),
            (16, 4 * X + 3, 4 * Y + 1),
            (3, 15, 2),
            (0, 1, 0),
        ] {
            let edges = Edges::of(&tile_over(level, x, y, 4, Some(10.0), &|_, _| 100.0));
            assert_eq!(edges.cell(), Some((level, x, y)));
        }
        // Half a tile is not a tile.
        let mut half = tile(14, X, Y, 4, None);
        half.meshes[0]
            .uvs
            .as_mut()
            .expect("uvs")
            .iter_mut()
            .for_each(|uv| uv[0] *= 0.5);
        assert_eq!(Edges::of(&half).cell(), None);
    }

    #[test]
    fn the_strips_pack_as_a_shader_reads_them() {
        let made = one_level_apart();
        let edges: Vec<Edges> = made.iter().map(|m| Edges::of(&m.3)).collect();
        let tiles: Vec<Tile<'_>> = made
            .iter()
            .zip(&edges)
            .map(|(m, edges)| Tile {
                level: m.0,
                x: m.1,
                y: m.2,
                source: m.0,
                edges,
            })
            .collect();
        // The coarse tile: its east side, and its south and north at the
        // corners the fine tiles have.
        let stitch = &plan(&tiles, (2, 1), BAND)[0];
        let rows = stitch.packed();
        let knots: usize = stitch.sides.iter().map(Vec::len).sum();
        assert_eq!(rows.len(), 10 + knots);
        assert_eq!(rows[1][0], 10.0);
        assert_eq!(rows[0][2] as usize, stitch.sides[2].len());
        let east = rows[1][2] as usize;
        assert_eq!(east, 10 + stitch.sides[0].len() + stitch.sides[1].len());
        let first = stitch.sides[2][0];
        assert_eq!(
            rows[east],
            [first.along, first.delta[0], first.delta[1], first.delta[2]]
        );
        let none = Stitch::default().packed();
        assert_eq!((none.len(), none[0]), (10, [0.0; 4]));
    }

    /// `made` with every tile's origin moved onto the lattice, as a mesh
    /// built for drawing has it: the same ground about another origin.
    fn on_the_lattice(made: Vec<Made>) -> Vec<Made> {
        made.into_iter()
            .map(|(level, x, y, mut content)| {
                let (was, is) = (
                    content.local_origin_ecef,
                    on_lattice(content.local_origin_ecef),
                );
                for p in &mut content.meshes[0].positions {
                    *p = (was + Vec3::from(*p).as_dvec3() - is).as_vec3().to_array();
                }
                content.local_origin_ecef = is;
                (level, x, y, content)
            })
            .collect()
    }

    /// Every vertex on a side of one tile that is drawn, as a vertex stage
    /// places it against `render`: `(p + model) + remainder`, in `f32`.
    fn placed_on_sides(made: &[Made], render: DVec3) -> Vec<Vec<Vec3>> {
        made.iter()
            .map(|m| {
                let (model, fine) = placed(m.3.local_origin_ecef, render);
                let mesh = &m.3.meshes[0];
                let uvs = mesh.uvs.as_ref().expect("uvs");
                let ground = without_skirts(mesh, m.3.local_origin_ecef);
                let mut used = vec![false; mesh.positions.len()];
                for i in &ground.indices {
                    used[*i as usize] = true;
                }
                mesh.positions
                    .iter()
                    .zip(uvs)
                    .zip(used)
                    .filter(|((_, uv), used)| {
                        *used && (0..4).any(|side| place(side, **uv).0.abs() < ON_THE_EDGE)
                    })
                    .map(|((p, _), _)| (Vec3::from(*p) + model) + fine)
                    .collect()
            })
            .collect()
    }

    /// Of the vertices two tiles have at one point of a shared edge — within
    /// `near` of each other — how many there are, and how far apart the
    /// furthest pair is as a vertex stage hands them to the rasteriser.
    fn shared_points(made: &[Made], render: DVec3, near: f32) -> (usize, f32) {
        let sides = placed_on_sides(made, render);
        let (mut count, mut far) = (0usize, 0.0f32);
        for (a, of_a) in sides.iter().enumerate() {
            for (b, of_b) in sides.iter().enumerate() {
                if a == b {
                    continue;
                }
                for p in of_a {
                    if let Some(q) = of_b
                        .iter()
                        .copied()
                        .min_by(|x, y| (*x - *p).length().total_cmp(&(*y - *p).length()))
                        .filter(|q| (*q - *p).length() < near)
                    {
                        count += 1;
                        far = far.max((q - *p).abs().max_element());
                    }
                }
            }
        }
        (count, far)
    }

    #[test]
    fn a_shared_edge_is_the_same_bits_from_every_tile() {
        // Level 14 beside two of 15, and four tiles of three levels around
        // one point: every vertex either tile has on a shared edge is
        // handed to the rasteriser as the same three numbers by both, from
        // an eye over the seam and from one far off it.
        let (cx, cy) = (X + 1, Y + 1);
        let around = vec![
            (14, cx - 1, cy - 1, tile(14, cx - 1, cy - 1, 8, None)),
            (
                15,
                2 * cx,
                2 * cy - 1,
                tile(15, 2 * cx, 2 * cy - 1, 7, None),
            ),
            (
                15,
                2 * cx - 1,
                2 * cy,
                tile(15, 2 * cx - 1, 2 * cy, 8, None),
            ),
            (16, 4 * cx, 4 * cy, tile(16, 4 * cx, 4 * cy, 5, None)),
        ];
        for made in [on_the_lattice(one_level_apart()), on_the_lattice(around)] {
            let drawn = stitched(&made);
            let seam = drawn[0].3.local_origin_ecef;
            for render in [
                seam + DVec3::new(311.37, -122.71, 905.123),
                seam * 1.0003 + DVec3::splat(0.618),
                seam + DVec3::new(-15_000.25, 8_000.5, 3.0),
            ] {
                let (count, far) = shared_points(&drawn, render, 0.05);
                assert!(count > 20, "{count} vertices shared");
                assert_eq!(
                    far, 0.0,
                    "a shared vertex placed {far} m apart by two tiles"
                );
            }
            assert!(left(&drawn).0 < 1.0e-3, "{}", left(&drawn).0);
        }
    }

    /// `made` with its smooth normals ([`crate::smoothing::vertex_normals`]).
    fn lit(made: Vec<Made>) -> Vec<Made> {
        made.into_iter()
            .map(|(level, x, y, mut content)| {
                let origin = content.local_origin_ecef;
                for mesh in &mut content.meshes {
                    mesh.normals = Some(crate::smoothing::vertex_normals(mesh, origin));
                }
                (level, x, y, content)
            })
            .collect()
    }

    /// Of the vertices two tiles have at one point of a shared edge — the
    /// same place to the bit as a vertex stage hands them over — how many
    /// there are, and how far apart the two normals are at most.
    fn shared_normals(made: &[Made], render: DVec3) -> (usize, f32) {
        let on_sides = |m: &Made| -> Vec<(Vec3, Vec3)> {
            let (model, fine) = placed(m.3.local_origin_ecef, render);
            let mesh = &m.3.meshes[0];
            let (uvs, normals) = (
                mesh.uvs.as_ref().expect("uvs"),
                mesh.normals.as_ref().expect("normals"),
            );
            mesh.positions
                .iter()
                .zip(uvs)
                .zip(normals)
                .filter(|((_, uv), _)| (0..4).any(|side| place(side, **uv).0.abs() < ON_THE_EDGE))
                .map(|((p, _), n)| ((Vec3::from(*p) + model) + fine, Vec3::from(*n)))
                .collect()
        };
        let sides: Vec<Vec<(Vec3, Vec3)>> = made.iter().map(on_sides).collect();
        let (mut count, mut far) = (0usize, 0.0f32);
        for (a, of_a) in sides.iter().enumerate() {
            for of_b in sides.iter().skip(a + 1) {
                for (p, n) in of_a {
                    for (_, m) in of_b.iter().filter(|(q, _)| q == p) {
                        count += 1;
                        far = far.max((*m - *n).abs().max_element());
                    }
                }
            }
        }
        (count, far)
    }

    /// **Two tiles light the edge they share alike.** Of the same level,
    /// one level apart, and four tiles of three levels round one point:
    /// every vertex both tiles have on a shared edge carries the same
    /// normal, bit for bit — the mean of what each tile says there.
    #[test]
    fn a_shared_edge_has_one_normal_from_every_tile() {
        let (cx, cy) = (X + 1, Y + 1);
        let same_level = vec![
            (14, X, Y, tile(14, X, Y, 8, None)),
            (14, X + 1, Y, tile(14, X + 1, Y, 6, None)),
        ];
        let around = vec![
            (14, cx - 1, cy - 1, tile(14, cx - 1, cy - 1, 8, None)),
            (
                15,
                2 * cx,
                2 * cy - 1,
                tile(15, 2 * cx, 2 * cy - 1, 7, None),
            ),
            (
                15,
                2 * cx - 1,
                2 * cy,
                tile(15, 2 * cx - 1, 2 * cy, 8, None),
            ),
            (16, 4 * cx, 4 * cy, tile(16, 4 * cx, 4 * cy, 5, None)),
        ];
        for made in [same_level, one_level_apart(), around] {
            let made = lit(on_the_lattice(made));
            let render = made[0].3.local_origin_ecef + DVec3::new(311.37, -122.71, 905.123);
            // Unstitched, each tile lights its edge from its own faces.
            let (count, apart) = shared_normals(&made, render);
            assert!(
                count == 0 || apart > 0.0,
                "the fixture's tiles agree unstitched"
            );
            let drawn = stitched(&made);
            let (count, apart) = shared_normals(&drawn, render);
            assert!(count > 10, "{count} vertices shared");
            assert_eq!(apart, 0.0, "a shared vertex lit {apart} apart by two tiles");
            // And still one place, to the bit.
            assert_eq!(shared_points(&drawn, render, 0.05).1, 0.0);
        }
    }

    #[test]
    fn with_no_pin_a_shared_edge_is_one_line_only_to_rounding() {
        // The control: the same plan with its pins taken away leaves the
        // vertices of a shared edge a rounding apart, which a rasteriser can
        // fall between — the hair the walls were hiding.
        let made = on_the_lattice(one_level_apart());
        let unpinned = stitched_with(&made, BAND, &|stitch| stitch.pins = Default::default());
        let render = made[0].3.local_origin_ecef + DVec3::new(311.37, -122.71, 905.123);
        let (count, far) = shared_points(&unpinned, render, 0.05);
        assert!(count > 20);
        assert!(far > 0.0, "unpinned edges met to the bit by chance");
    }

    #[test]
    fn only_a_tile_on_the_lattice_is_pinned() {
        let off = stitched_plans(&one_level_apart());
        assert!(off.iter().all(|s| s.pins.iter().all(Vec::is_empty)));
        let on = stitched_plans(&on_the_lattice(one_level_apart()));
        let pinned: Vec<usize> = on
            .iter()
            .map(|s| s.pins.iter().filter(|p| !p.is_empty()).count())
            .collect();
        // The coarse tile meets the others on its east side; each fine one
        // on its west side and on the side it shares with the other.
        assert_eq!(pinned, [1, 2, 2]);
        // A pinned side has a pin for every vertex it has once split.
        let edges = Edges::of(&on_the_lattice(one_level_apart())[0].3);
        assert_eq!(
            on[0].pins[2].len(),
            edges.sides[2].len() + on[0].inserts[2].len()
        );
    }

    fn stitched_plans(made: &[Made]) -> Vec<Stitch> {
        let edges: Vec<Edges> = made.iter().map(|m| Edges::of(&m.3)).collect();
        let tiles: Vec<Tile<'_>> = made
            .iter()
            .zip(&edges)
            .map(|(m, edges)| Tile {
                level: m.0,
                x: m.1,
                y: m.2,
                source: m.0,
                edges,
            })
            .collect();
        plan(&tiles, (2, 1), BAND)
    }

    #[test]
    fn a_pinned_vertex_takes_no_correction() {
        let on = stitched_plans(&on_the_lattice(one_level_apart()));
        let coarse = &on[0];
        assert!(!coarse.pins[2].is_empty() && !coarse.sides[2].is_empty());
        assert_eq!(coarse.offset([1.0, 0.5], BAND), Vec3::ZERO);
        assert_ne!(coarse.offset([0.95, 0.5], BAND), Vec3::ZERO);
        assert_eq!(
            coarse.packed()[8][0],
            1.0,
            "the east side says it is pinned"
        );
        assert_eq!(coarse.packed()[6][0], 0.0);
    }

    #[test]
    fn a_render_origin_splits_on_the_lattice() {
        let r = DVec3::new(4_201_337.123, 171_234.987, 4_778_901.5);
        let lattice = on_lattice(r);
        assert_eq!(lattice % LATTICE, DVec3::ZERO);
        assert!((lattice - r).abs().max_element() <= LATTICE / 2.0);
        let origin = on_lattice(r + DVec3::new(10_000.0, -3_000.0, 250.0));
        let (model, fine) = placed(origin, r);
        assert_eq!(model.as_dvec3(), origin - lattice, "exact in f32");
        assert_eq!(fine, (lattice - r).as_vec3());
    }

    /// A stream of numbers drawn from one seed, the same on every machine.
    struct Draws(u64);

    impl Draws {
        fn draw(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
    }

    /// Tile `level/x/y`, cut at random down to level 16, into `out`: each
    /// tile left whole of 2 to 12 spacings a side over [`relief`].
    fn quadtree(level: u32, x: u64, y: u64, draws: &mut Draws, out: &mut Vec<Made>) {
        if level < 16 && !draws.draw().is_multiple_of(3) {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                quadtree(level + 1, 2 * x + dx, 2 * y + dy, draws, out);
            }
        } else {
            let n = 2 + (draws.draw() % 11) as usize;
            out.push((level, x, y, tile(level, x, y, n, None)));
        }
    }

    /// How many of the tiles' triangles turn one way and how many the
    /// other, seen from above against their texture: a mesh with no fold
    /// turns one way only.
    fn turns(made: &[Made]) -> (usize, usize) {
        let (mut one, mut other) = (0usize, 0usize);
        for m in made {
            let up = m.3.local_origin_ecef.normalize().as_vec3();
            let mesh = &m.3.meshes[0];
            let uvs = mesh.uvs.as_ref().expect("uvs");
            let p = |i: u32| Vec3::from(mesh.positions[i as usize]);
            let uv = |i: u32| glam::Vec2::from(uvs[i as usize]);
            for t in mesh.indices.as_chunks::<3>().0 {
                let lifted = (p(t[1]) - p(t[0])).cross(p(t[2]) - p(t[0])).dot(up);
                let flat = (uv(t[1]) - uv(t[0])).perp_dot(uv(t[2]) - uv(t[0]));
                if lifted.abs() < 1.0e-3 || flat.abs() < 1.0e-9 {
                    continue;
                }
                if (lifted > 0.0) == (flat > 0.0) {
                    one += 1;
                } else {
                    other += 1;
                }
            }
        }
        (one, other)
    }

    /// **No tiling of mixed levels opens or folds its ground.** Sixty-four
    /// made-up tilings: the four level-14 tiles of one level-13 tile, each
    /// cut at random down to level 16, every tile of its own count of
    /// spacings over a relief each level states differently. Stitched, every
    /// vertex two tiles share is the same bits from both, no shared edge is
    /// a millimetre apart, and no triangle is turned over by the band.
    #[test]
    fn no_tiling_of_mixed_levels_opens_or_folds_its_ground() {
        let (x, y) = (X / 2, Y / 2);
        for seed in 0..64u64 {
            let mut draws = Draws(seed);
            let mut made = Vec::new();
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                quadtree(14, 2 * x + dx, 2 * y + dy, &mut draws, &mut made);
            }
            let made = on_the_lattice(made);
            let before = turns(&made);
            assert!(
                before.0 == 0 || before.1 == 0,
                "seed {seed}: the made-up ground is folded before stitching: {before:?}"
            );
            let drawn = stitched(&made);
            let render = drawn[0].3.local_origin_ecef + DVec3::new(311.37, -122.71, 905.123);
            let (count, far) = shared_points(&drawn, render, 0.05);
            assert!(count > 0, "seed {seed}: no vertex shared");
            assert_eq!(
                far, 0.0,
                "seed {seed}: a shared vertex placed {far} m apart by two tiles"
            );
            let (gap, shared) = left(&drawn);
            assert!(
                gap < 1.0e-3,
                "seed {seed}: {gap} m left between tiles, {shared} edges shared"
            );
            let after = turns(&drawn);
            let folded = if before.1 == 0 { after.1 } else { after.0 };
            assert_eq!(
                folded, 0,
                "seed {seed}: {folded} triangles turned over by the band ({after:?})"
            );
        }
    }

    /// The levels a scripted zoom draws the ground at: from the first to
    /// the last, three level changes deep.
    const ZOOM_LEVELS: (u32, u32) = (12, 15);

    /// The tiles a camera at `eye` draws under level-`level` tile `x`, `y`:
    /// a tile refined while the eye is nearer its middle than twice its
    /// size, down to the zoom's last level.
    fn zoom_select(eye: DVec3, level: u32, x: u64, y: u64, out: &mut Vec<(u32, u64, u64)>) {
        let size = PI / 2f64.powi(level as i32);
        let (lon, lat) = (
            -PI + (x as f64 + 0.5) * size,
            -PI / 2.0 + (y as f64 + 0.5) * size,
        );
        let middle = geodetic_to_ecef(Geodetic {
            lon,
            lat,
            height: relief(level, lon, lat),
        });
        if level < ZOOM_LEVELS.1 && (middle - eye).length() < 2.0 * size * 6.371e6 {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                zoom_select(eye, level + 1, 2 * x + dx, 2 * y + dy, out);
            }
        } else {
            out.push((level, x, y));
        }
    }

    /// A drawn vertex of one frame: where it is in the Earth's frame,
    /// whether it is on one of its tile's sides, and whether its tile is the
    /// finest of every tile whose ground touches that point.
    type ZoomVertex = (DVec3, bool, bool);
    /// One frame of the zoom: each drawn tile, its vertices by texture
    /// coordinate.
    type ZoomFrame = HashMap<(u32, u64, u64), HashMap<(u32, u32), ZoomVertex>>;

    /// One frame of the zoom, from `eye`, every tile `spacings(level)`
    /// spacings a side: each tile drawn, each of its vertices by texture
    /// coordinate.
    fn zoom_frame(spacings: &dyn Fn(u32) -> usize, eye: DVec3) -> ZoomFrame {
        let (x, y) = (X >> 2, Y >> 2);
        let mut cells = Vec::new();
        for x in x - 3..=x + 3 {
            for y in y - 3..=y + 3 {
                zoom_select(eye, ZOOM_LEVELS.0, x, y, &mut cells);
            }
        }
        let made = on_the_lattice(
            cells
                .iter()
                .map(|&(l, x, y)| (l, x, y, tile(l, x, y, spacings(l), None)))
                .collect(),
        );
        let deep = |c: &(u32, u64, u64)| {
            let s = ZOOM_LEVELS.1 - c.0;
            [c.1 << s, c.2 << s, (c.1 + 1) << s, (c.2 + 1) << s].map(|v| v as f64)
        };
        let boxes: Vec<[f64; 4]> = cells.iter().map(deep).collect();
        stitched(&made)
            .iter()
            .zip(&boxes)
            .map(|(m, b)| {
                let mesh = &m.3.meshes[0];
                let uvs = mesh.uvs.as_ref().expect("uvs");
                let vertices = mesh
                    .positions
                    .iter()
                    .zip(uvs)
                    .map(|(p, uv)| {
                        let (px, py) = (
                            b[0] + f64::from(uv[0]) * (b[2] - b[0]),
                            b[1] + (1.0 - f64::from(uv[1])) * (b[3] - b[1]),
                        );
                        let finest = boxes
                            .iter()
                            .zip(&cells)
                            .filter(|(o, _)| o[0] <= px && px <= o[2] && o[1] <= py && py <= o[3])
                            .all(|(_, c)| c.0 <= m.0);
                        let on_side =
                            |uv: &[f32; 2]| (0..4).any(|s| place(s, *uv).0.abs() < ON_THE_EDGE);
                        let at = m.3.local_origin_ecef + Vec3::from(*p).as_dvec3();
                        (
                            (uv[0].to_bits(), uv[1].to_bits()),
                            (at, on_side(uv), finest),
                        )
                    })
                    .collect();
                ((m.0, m.1, m.2), vertices)
            })
            .collect()
    }

    /// **A tile's vertex stays where it is while the tile is the finest at
    /// its point.** A camera falls from 12 km to 800 m over a point and
    /// climbs back, the ground drawn by levels 12 to 15 as it nears, each
    /// frame stitched afresh: every tile sparse (two triangles), a dense
    /// level 12 beside sparse finer tiles, and every tile dense. Of every
    /// tile drawn in two frames running, no vertex on its sides whose tile
    /// is the finest of the tiles touching its point in both frames moves,
    /// and nothing inside it moves unless a vertex on its sides did: a
    /// tile's own statement moves only where a finer one now has a vertex
    /// at the same point, and its band follows. While the coarsest tile at a point decided, such vertices
    /// moved by up to 317 m (34 pixels of a 1080-row picture at 60°), each
    /// time a coarser neighbour came or went.
    #[test]
    fn a_vertex_stays_while_its_tile_is_the_finest_at_its_point() {
        let kinds: [(&str, &dyn Fn(u32) -> usize); 3] = [
            ("sparse", &|_| 1),
            ("dense coarse beside sparse", &|l| {
                if l == ZOOM_LEVELS.0 {
                    8
                } else {
                    1
                }
            }),
            ("dense", &|_| 8),
        ];
        let size = PI / 2f64.powi(ZOOM_LEVELS.0 as i32);
        let (x, y) = ((X >> 2) as f64 + 0.37, (Y >> 2) as f64 + 0.61);
        let (lon, lat) = (-PI + x * size, -PI / 2.0 + y * size);
        let steps = 24;
        let height =
            |i: i32| 12_000.0 * (800.0f64 / 12_000.0).powf(f64::from(i) / f64::from(steps));
        let heights: Vec<f64> = (0..=steps).chain((0..steps).rev()).map(height).collect();
        for (name, spacings) in kinds {
            let mut last: Option<HashMap<_, HashMap<_, ZoomVertex>>> = None;
            let (mut moved, mut changes) = (Vec::new(), 0usize);
            for (frame, h) in heights.iter().enumerate() {
                let eye = geodetic_to_ecef(Geodetic {
                    lon,
                    lat,
                    height: relief(ZOOM_LEVELS.1, lon, lat) + h,
                });
                let now = zoom_frame(spacings, eye);
                if let Some(was) = &last {
                    changes += usize::from(
                        was.len() != now.len() || was.keys().any(|k| !now.contains_key(k)),
                    );
                    for (cell, a) in was {
                        let Some(b) = now.get(cell) else { continue };
                        let shift = |uv, pa: &DVec3| {
                            let (pb, ..) = b.get(uv)?;
                            Some((*pb - *pa).length()).filter(|d| *d > 1.0e-3)
                        };
                        // A side that took a finer statement slides the
                        // band behind it; with no vertex of its sides
                        // moved, nothing inside moves either.
                        let side_moved = a
                            .iter()
                            .any(|(uv, (pa, side, _))| *side && shift(uv, pa).is_some());
                        for (uv, (pa, side, fine_a)) in a {
                            let Some(d) = shift(uv, pa) else { continue };
                            let fine_b = b.get(uv).is_some_and(|v| v.2);
                            if (*side && *fine_a && fine_b) || (!*side && !side_moved) {
                                moved.push(format!("frame {frame}, tile {cell:?}: {d:.2} m"));
                            }
                        }
                    }
                }
                last = Some(now);
            }
            assert!(
                changes >= 30,
                "{name}: the zoom changed the drawn set only {changes} times"
            );
            assert!(
                moved.is_empty(),
                "{name}: {} vertices moved where their tile is the finest: {}",
                moved.len(),
                moved.iter().take(8).cloned().collect::<Vec<_>>().join("; ")
            );
        }
    }

    /// A small generator, seeded: the same cases on every run.
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        /// True one time in `n`.
        fn one_in(&mut self, n: u64) -> bool {
            self.next().is_multiple_of(n)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The cells a view wants under `root`, `(level, x, y)`: a quadtree cut
    /// at random, at most `depth` levels below it.
    fn wanted(dice: &mut Dice, root: (u32, u64, u64), depth: u32) -> Vec<(u32, u64, u64)> {
        let mut out = Vec::new();
        let mut open = vec![root];
        while let Some((level, x, y)) = open.pop() {
            let deeper = level < root.0 + depth && (level == root.0 || !dice.one_in(3));
            if deeper {
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    open.push((level + 1, 2 * x + dx, 2 * y + dy));
                }
            } else {
                out.push((level, x, y));
            }
        }
        out
    }

    /// The tiles a frame draws for `wanted`: each cell that has landed as
    /// itself, and for each that has not, the nearest ancestor resident —
    /// a level drawn at random between the root and the cell — standing in,
    /// as an interactive host's stand-in does, beside the descendants of it
    /// that have landed.
    fn drawn_for(dice: &mut Dice, wanted: &[(u32, u64, u64)], root: u32) -> Vec<(u32, u64, u64)> {
        let mut drawn = Vec::new();
        for &(level, x, y) in wanted {
            if level == root || !dice.one_in(3) {
                drawn.push((level, x, y));
            } else {
                let up = 1 + dice.below(u64::from(level - root)) as u32;
                drawn.push((level - up, x >> up, y >> up));
            }
        }
        drawn.sort_unstable();
        drawn.dedup();
        drawn
    }

    /// A drawn side on its line of the grid: whether a meridian, which
    /// line, its stretch at `DEEP`, and its surface's vertices as a vertex
    /// stage hands them to the rasteriser against `render`, by place along
    /// the line.
    struct SideDrawn {
        tile: usize,
        side: usize,
        line: (bool, u64),
        stretch: (u64, u64),
        points: Vec<(f64, Vec3)>,
    }

    fn sides_drawn(made: &[Made], render: DVec3) -> Vec<SideDrawn> {
        let mut out = Vec::new();
        for (n, (level, x, y, content)) in made.iter().enumerate() {
            let shift = DEEP - level;
            let (x0, y0, one) = (x << shift, y << shift, 1u64 << shift);
            let (model, fine) = placed(content.local_origin_ecef, render);
            let mesh = &content.meshes[0];
            let uvs = mesh.uvs.as_ref().expect("uvs");
            for side in 0..4 {
                let (line, stretch) = match side {
                    0 => ((true, x0), (y0, y0 + one)),
                    1 => ((false, y0), (x0, x0 + one)),
                    2 => ((true, x0 + one), (y0, y0 + one)),
                    _ => ((false, y0 + one), (x0, x0 + one)),
                };
                let mut points: Vec<(f64, Vec3)> = mesh
                    .positions
                    .iter()
                    .zip(uvs)
                    .filter_map(|(p, uv)| {
                        let (across, along) = place(side, *uv);
                        (across.abs() < ON_THE_EDGE).then(|| {
                            let at = stretch.0 as f64 + f64::from(along) * one as f64;
                            (at, (Vec3::from(*p) + model) + fine)
                        })
                    })
                    .collect();
                points.sort_by(|a, b| a.0.total_cmp(&b.0));
                points.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
                out.push(SideDrawn {
                    tile: n,
                    side,
                    line,
                    stretch,
                    points,
                });
            }
        }
        out
    }

    /// What is wrong with the ground `made` draws as one surface over
    /// `root`: cells that overlap or leave part of it bare, inner sides
    /// whose stretch no drawn side faces, or faces with other vertices, and
    /// triangles turned over ([`turned_over`]).
    fn not_one_surface(made: &[Made], root: (u32, u64, u64), render: DVec3) -> Vec<String> {
        let mut wrong = turned_over(made);
        // The cells tile the root: no two overlap, and their areas sum to
        // its own.
        let deepest = made.iter().map(|m| m.0).max().unwrap_or(root.0);
        let area = |level: u32| 1u128 << (2 * (deepest - level));
        let total: u128 = made.iter().map(|m| area(m.0)).sum();
        if total != area(root.0) {
            wrong.push(format!(
                "the cells cover {total} of the root's {}",
                area(root.0)
            ));
        }
        for (i, a) in made.iter().enumerate() {
            for b in &made[i + 1..] {
                let (fine, coarse) = if a.0 >= b.0 { (a, b) } else { (b, a) };
                let up = fine.0 - coarse.0;
                if (fine.1 >> up, fine.2 >> up) == (coarse.1, coarse.2) {
                    wrong.push(format!(
                        "{:?} overlaps {:?}",
                        (coarse.0, coarse.1, coarse.2),
                        (fine.0, fine.1, fine.2)
                    ));
                }
            }
        }
        // Every inner side is met, all along it, by sides facing it with
        // the same vertices, to the bit.
        let shift = DEEP - root.0;
        let (rx, ry, rone) = (root.1 << shift, root.2 << shift, 1u64 << shift);
        let outer = |line: (bool, u64)| {
            if line.0 {
                line.1 == rx || line.1 == rx + rone
            } else {
                line.1 == ry || line.1 == ry + rone
            }
        };
        let sides = sides_drawn(made, render);
        for s in &sides {
            if outer(s.line) {
                continue;
            }
            let facing: Vec<&SideDrawn> = sides
                .iter()
                .filter(|o| o.line == s.line && o.side == (s.side + 2) % 4)
                .filter(|o| o.stretch.0.max(s.stretch.0) < o.stretch.1.min(s.stretch.1))
                .collect();
            let met: u64 = facing
                .iter()
                .map(|o| o.stretch.1.min(s.stretch.1) - o.stretch.0.max(s.stretch.0))
                .sum();
            let cell = |n: usize| (made[n].0, made[n].1, made[n].2);
            if met < s.stretch.1 - s.stretch.0 {
                wrong.push(format!(
                    "side {} of {:?} is met over {met} of {}",
                    s.side,
                    cell(s.tile),
                    s.stretch.1 - s.stretch.0
                ));
                continue;
            }
            for o in facing {
                let (from, to) = (o.stretch.0.max(s.stretch.0), o.stretch.1.min(s.stretch.1));
                let within = |p: &&(f64, Vec3)| (from as f64..=to as f64).contains(&p.0);
                let mine: Vec<Vec3> = s.points.iter().filter(within).map(|p| p.1).collect();
                let theirs: Vec<Vec3> = o.points.iter().filter(within).map(|p| p.1).collect();
                if mine != theirs {
                    let apart = mine
                        .iter()
                        .zip(&theirs)
                        .map(|(a, b)| (*a - *b).length())
                        .fold(0.0f32, f32::max);
                    wrong.push(format!(
                        "side {} of {:?} and side {} of {:?} differ: {} vertices against {}, apart by up to {apart} m",
                        s.side,
                        cell(s.tile),
                        o.side,
                        cell(o.tile),
                        mine.len(),
                        theirs.len(),
                    ));
                }
            }
        }
        wrong
    }

    /// The triangles of `made` drawn as their backs: facing the Earth's
    /// centre where the rest of their mesh faces away from it — a renderer
    /// that culls back faces leaves a hole there. Each mesh's own turn is
    /// the one most of its triangles have; a triangle with no area faces
    /// nowhere and is not counted.
    fn turned_over(made: &[Made]) -> Vec<String> {
        let mut out = Vec::new();
        for (level, x, y, content) in made {
            let origin = content.local_origin_ecef;
            for mesh in &content.meshes {
                let at = |i: u32| origin + Vec3::from(mesh.positions[i as usize]).as_dvec3();
                let (mut up, mut down) = (0usize, 0usize);
                for t in mesh.indices.as_chunks::<3>().0 {
                    let (a, b, c) = (at(t[0]), at(t[1]), at(t[2]));
                    let normal = (b - a).cross(c - a);
                    if normal.length() < 1.0e-3 {
                        continue;
                    }
                    if normal.dot(a + b + c) > 0.0 {
                        up += 1;
                    } else {
                        down += 1;
                    }
                }
                if up.min(down) > 0 {
                    out.push(format!(
                        "{:?}: {} of {} triangles turned over",
                        (level, x, y),
                        up.min(down),
                        up + down
                    ));
                }
            }
        }
        out
    }

    /// The ground `made` is drawn as, the tiles planned together
    /// ([`plan_cut`]): a tile drawn whole as itself, displaced; a tile finer
    /// tiles are drawn within as each of its pieces, a cell of its own
    /// ([`drawn_pieces`]) — what its one mesh holds, piece by piece.
    fn drawn_as_a_frame(made: &[Made]) -> Vec<Made> {
        let edges: Vec<Edges> = made.iter().map(|m| Edges::of(&m.3)).collect();
        let tiles: Vec<Tile<'_>> = made
            .iter()
            .zip(&edges)
            .map(|(m, edges)| Tile {
                level: m.0,
                x: m.1,
                y: m.2,
                source: m.0,
                edges,
            })
            .collect();
        let meshes: Vec<Option<&DecodedMesh>> = made.iter().map(|m| m.3.meshes.first()).collect();
        let mut out = Vec::new();
        for (m, stitch) in made.iter().zip(plan_cut(&tiles, &meshes, (2, 1), BAND)) {
            match &stitch.cut {
                Some(cut) => {
                    for (cell, at, mesh) in drawn_pieces(&m.3.meshes[0], m.3.local_origin_ecef, cut)
                    {
                        let mut content = m.3.clone();
                        content.local_origin_ecef = at;
                        content.meshes = vec![mesh];
                        out.push((cell.0, cell.1, cell.2, content));
                    }
                }
                None => out.push((m.0, m.1, m.2, displaced(&m.3, &stitch, BAND, 1.0))),
            }
        }
        out
    }

    /// [`not_one_surface`] of the cells `drawn` over `root`, each made over
    /// [`relief`] and drawn as a frame draws them ([`drawn_as_a_frame`]).
    fn one_surface_of(drawn: &[(u32, u64, u64)], root: (u32, u64, u64)) -> Vec<String> {
        let made: Vec<Made> = drawn
            .iter()
            .map(|&(level, x, y)| (level, x, y, tile(level, x, y, 4, None)))
            .collect();
        let made = drawn_as_a_frame(&on_the_lattice(made));
        let render = made[0].3.local_origin_ecef + DVec3::new(311.37, -122.71, 905.123);
        not_one_surface(&made, root, render)
    }

    /// **A stand-in three levels up draws only what is missing.** One
    /// level-16 cell under a level-13 root has landed and nothing else
    /// between them: the root stands in for the rest, cut into the nine
    /// cells around the one that landed — three at each level from 14 to
    /// 16 — and the ground is one surface. Then a stand-in within the
    /// stand-in: a level-14 ancestor resident for its own missing cells,
    /// with a cell landed under it and another under the root beside it.
    #[test]
    fn a_stand_in_three_levels_up_draws_only_what_is_missing() {
        let root = (13, X >> 1, Y >> 1);
        let under = |level: u32, dx: u64, dy: u64| {
            let k = level - root.0;
            (level, (root.1 << k) + dx, (root.2 << k) + dy)
        };
        let landed = under(16, 5, 2);
        let own = own_cells(&[root, landed]);
        assert_eq!(own[1], vec![landed], "a landed cell is drawn whole");
        assert_eq!(own[0].len(), 9, "{:?}", own[0]);
        for level in 14..=16 {
            assert_eq!(own[0].iter().filter(|c| c.0 == level).count(), 3);
        }
        assert!(own[0].iter().all(|c| !within_cell(*c, landed)));
        let wrong = one_surface_of(&[root, landed], root);
        assert!(wrong.is_empty(), "{wrong:?}");
        let nested = [root, under(14, 1, 0), under(16, 7, 1), under(16, 1, 6)];
        let wrong = one_surface_of(&nested, root);
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    /// **A stand-in from many levels up is one surface, all of it facing
    /// up.** A level-2 root — a tile hundreds of kilometres across, its
    /// triangles' chords far off the ground — with a cell landed twelve
    /// levels under it, then with tiles at three levels landed around it,
    /// and one landed six levels under it: cut to what is missing, each
    /// time the drawn ground tiles the root, meets itself on every inner
    /// side to the bit, and no triangle of it is turned over — none drawn
    /// as its back, which a renderer culls, a hole in the ground.
    #[test]
    fn a_stand_in_from_many_levels_up_is_one_surface_facing_up() {
        let root = (2, X >> 12, Y >> 12);
        for drawn in [
            vec![root, (14, X, Y)],
            vec![root, (8, X >> 6, Y >> 6)],
            vec![
                root,
                (14, X, Y),
                (13, (X >> 1) + 1, Y >> 1),
                (11, (X >> 3) + 1, (Y >> 3) + 1),
            ],
        ] {
            let wrong = one_surface_of(&drawn, root);
            assert!(wrong.is_empty(), "{drawn:?}: {wrong:?}");
        }
    }

    /// Whether cell `inner` lies within `outer`, or is it.
    fn within_cell(outer: (u32, u64, u64), inner: (u32, u64, u64)) -> bool {
        inner.0 >= outer.0 && {
            let up = inner.0 - outer.0;
            (inner.1 >> up, inner.2 >> up) == (outer.1, outer.2)
        }
    }

    /// **A tile's pieces are its surface, cut on their sides.** Each piece
    /// of a tile cut around a finer one holds a vertex at each of its
    /// corners, its texture coordinates span its own cell, and the pieces'
    /// triangles, back in the tile's coordinates, cover the tile less the
    /// finer cell — no more, no less.
    #[test]
    fn a_tile_is_cut_into_its_pieces_and_nothing_else() {
        let cell = (13, X >> 1, Y >> 1);
        let finer = (15, (cell.1 << 2) + 1, (cell.2 << 2) + 2);
        let own = own_cells(&[cell, finer]);
        let content = tile(cell.0, cell.1, cell.2, 4, Some(30.0));
        let pieces = clipped(&content.meshes[0], content.local_origin_ecef, cell, &own[0]);
        assert_eq!(pieces.len(), own[0].len());
        let mut area = 0.0f64;
        for ((_, piece), at) in pieces.iter().zip(&own[0]) {
            let uvs = piece.uvs.as_ref().expect("uvs");
            for corner in [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
                assert!(uvs.contains(&corner), "{at:?} lacks its corner {corner:?}");
            }
            assert!(uvs.iter().flatten().all(|c| (0.0..=1.0).contains(c)));
            let k = at.0 - cell.0;
            let scale = 1.0 / f64::from(1u32 << (2 * k));
            for t in piece.indices.as_chunks::<3>().0 {
                let [a, b, c] = t.map(|i| uvs[i as usize].map(f64::from));
                area += 0.5
                    * ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs()
                    * scale;
            }
        }
        // The finer cell is a sixteenth of the tile.
        assert!((area - 15.0 / 16.0).abs() < 1e-6, "{area}");
    }

    /// **The ground a frame draws is one surface, whatever has landed.**
    /// Over cuts of a quadtree at random, each wanted cell landed or not —
    /// one that has not drawn by an ancestor up to every level above it,
    /// over what is missing only — the drawn ground tiles what the cells
    /// stand for, each place once, and every
    /// side inside it is met all along by the sides facing it, with the
    /// same vertices handed to the rasteriser to the bit.
    #[test]
    fn whatever_has_landed_the_drawn_ground_is_one_surface() {
        let mut dice = Dice(0x5eed);
        let root = (13, X >> 1, Y >> 1);
        let mut failed = Vec::new();
        for case in 0..60 {
            let wanted = wanted(&mut dice, root, 3);
            // Every cell landed: the cut itself is one surface.
            let all = one_surface_of(&wanted, root);
            assert!(all.is_empty(), "case {case}, all landed: {all:?}");
            let drawn = drawn_for(&mut dice, &wanted, root.0);
            let wrong = one_surface_of(&drawn, root);
            if !wrong.is_empty() {
                failed.push(format!("case {case}, drawn {drawn:?}: {wrong:?}"));
            }
        }
        let kinds = ["overlaps", "is met over", "differ", "the cells cover"]
            .map(|k| (k, failed.iter().filter(|f| f.contains(k)).count()));
        assert!(
            failed.is_empty(),
            "{} cases of 60 are not one surface ({kinds:?}); the first: {}",
            failed.len(),
            failed[0]
        );
    }
}
