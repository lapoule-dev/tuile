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
//! their surface is from, then by place — and the first is the *coarsest*.
//!
//! - A point of a line of the grid where drawn tiles meet is where the
//!   coarsest tile touching it has its ground: on that tile's edge, a line of
//!   straight segments between its own vertices. Every tile with a vertex
//!   there puts it on that point, and every tile on the line is given a
//!   vertex wherever another has one it lacks — an edge of straight segments
//!   lies on another only where it bends at the same places.
//! - At a point where tiles' corners meet, the coarsest tile touching it
//!   says where the ground is, for all of them.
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

use std::cell::RefCell;
use std::collections::HashMap;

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
    /// Where the side is at `along`, about the origin: at a vertex, the
    /// vertex; between two, on the segment joining them.
    fn place_on(&self, side: usize, along: f64) -> Option<DVec3> {
        let posts = &self.sides[side];
        let (first, last) = (posts.first()?, posts.last()?);
        let local = |p: &Post| Vec3::from(p.local).as_dvec3();
        if along <= f64::from(first.along) {
            return Some(local(first));
        }
        if along >= f64::from(last.along) {
            return Some(local(last));
        }
        let next = posts.partition_point(|p| f64::from(p.along) <= along);
        let (a, b) = (&posts[next - 1], &posts[next]);
        let t = (along - f64::from(a.along))
            / (f64::from(b.along) - f64::from(a.along)).max(f64::MIN_POSITIVE);
        Some(local(a).lerp(local(b), t))
    }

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
    /// How far the ground is above the pin, metres, along the vertical:
    /// where the finest tile touching the point has it, less where the pin
    /// is. A pin on a coarse tile's side is on that tile's chord, tens of
    /// kilometres under the ground in the middle of a side degrees long;
    /// what reads the ground's height there (the air) reads it with this
    /// added, and every tile that has the point reads the same.
    pub lift: f32,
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
/// A side on a line: its tile, which side, and the stretch it spans.
type SideOn = (usize, usize, (u64, u64));

struct Grid<'a> {
    tiles: &'a [Tile<'a>],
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
    /// of the finest tile that has one there, as its mesh has it. A tile
    /// whose side only passes through the point is coarser than every tile
    /// with a corner there, and only interpolates: it never decides.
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
        let at = best.and_then(|(_, n, side, along)| self.tiles[n].edges.on(side, along));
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

    /// A side's line as it is drawn once stitched, were the tile the
    /// coarsest on it: its own posts, its two ends where the tiles meeting
    /// there have the ground — and what an end moves by, fading along the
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
    /// Where the ground is: on the line of the coarsest tile touching it.
    at: DVec3,
    /// That, on a grid fine enough that it less the origin of any tile
    /// touching it is exact in `f32`: what is handed as a pin.
    pinned: DVec3,
    /// The normal it is drawn with in every tile that has it.
    normal: Vec3,
    /// How far from the Earth's centre the ground is there, as the finest
    /// tile touching it has it.
    ground: f64,
}

/// Every place of every line where a drawn tile has a vertex, merged where
/// two tiles have one at the same place: what each tile on a line puts its
/// edge on, decided once a place.
struct Book<'g, 'a> {
    grid: &'g Grid<'a>,
    /// Each line's members in order along it, and the run of them each
    /// point is.
    lines: HashMap<(bool, u64), (Vec<Member>, Vec<usize>)>,
    points: RefCell<HashMap<(LineKey, usize), Option<Point>>>,
    nodes: RefCell<HashMap<(u64, u64), Option<Point>>>,
}

impl<'g, 'a> Book<'g, 'a> {
    fn of(grid: &'g Grid<'a>) -> Self {
        let mut lines = HashMap::new();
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
            lines.insert(line, (members, point));
        }
        Self {
            grid,
            lines,
            points: RefCell::new(HashMap::new()),
            nodes: RefCell::new(HashMap::new()),
        }
    }

    /// The point of `line` at `pos`, as a side `len` long finds it.
    fn find(&self, line: (bool, u64), pos: f64, len: f64) -> Option<usize> {
        let (members, point) = self.lines.get(&line)?;
        let next = members.partition_point(|m| m.pos < pos);
        [next.checked_sub(1), Some(next)]
            .into_iter()
            .flatten()
            .filter_map(|i| members.get(i).map(|m| (i, m)))
            .filter(|(_, m)| (m.pos - pos).abs() <= m.slack.max(len * ONE_PLACE))
            .min_by(|a, b| (a.1.pos - pos).abs().total_cmp(&(b.1.pos - pos).abs()))
            .map(|(i, _)| point[i])
    }

    /// Where the ground is at a point, and its pin.
    fn point(&self, line: (bool, u64), index: usize) -> Option<Point> {
        if let Some(known) = self.points.borrow().get(&(line, index)) {
            return *known;
        }
        let found = self.work_out(line, index);
        self.points.borrow_mut().insert((line, index), found);
        found
    }

    fn work_out(&self, line: (bool, u64), index: usize) -> Option<Point> {
        let grid = self.grid;
        let (members, point) = self.lines.get(&line)?;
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
        let at = grid.tiles[said.tile].edges.on(said.side, said.along)?;
        let slack = here.iter().map(|m| m.slack).fold(0.0, f64::max);
        let covering = grid.covering(line, said.pos, slack);
        let normal = Self::mean_normal(grid, line, said.pos, &covering);
        Some(Self::pin(
            at,
            normal,
            at.length(),
            covering.iter().map(|c| c.0),
            grid,
        ))
    }

    /// The normal a point is drawn with: the mean of what each tile with a
    /// side through it says there, each tile once, summed in the tiles'
    /// order so that it is one number whoever asks. Zero when none has
    /// normals.
    fn mean_normal(
        grid: &Grid<'_>,
        line: LineKey,
        pos: f64,
        sides: &[(usize, usize, (u64, u64))],
    ) -> Vec3 {
        let mut sides = sides.to_vec();
        sides.sort_by_key(|(n, side, _)| (grid.key(*n), *side));
        sides.dedup_by_key(|(n, ..)| *n);
        sides
            .iter()
            .filter_map(|&(n, side, stretch)| {
                let at = if line.0 || pos >= stretch.0 as f64 {
                    pos
                } else {
                    pos + grid.round as f64
                };
                let along = (at - stretch.0 as f64) / (stretch.1 - stretch.0) as f64;
                grid.tiles[n].edges.normal_on(side, along.clamp(0.0, 1.0))
            })
            .fold(Vec3::ZERO, |sum, n| sum + n)
            .normalize_or_zero()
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
            let ground = at.length();
            let touching = meridian.iter().chain(&parallel).map(|c| c.0);
            Self::pin(at, normal, ground, touching, grid)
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
        ground: f64,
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
            ground,
        }
    }

    /// The normal where tiles' corners meet: [`Self::mean_normal`] over the
    /// sides of both lines through the node, each tile once.
    fn node_normal(
        grid: &Grid<'_>,
        node: (u64, u64),
        meridian: &[(usize, usize, (u64, u64))],
        parallel: &[(usize, usize, (u64, u64))],
    ) -> Vec3 {
        let mut sides: Vec<(Key, usize, Vec3)> = Vec::new();
        let mut take = |line: LineKey, pos: f64, of: &[(usize, usize, (u64, u64))]| {
            for &(n, side, stretch) in of {
                let at = if line.0 || pos >= stretch.0 as f64 {
                    pos
                } else {
                    pos + grid.round as f64
                };
                let along = (at - stretch.0 as f64) / (stretch.1 - stretch.0) as f64;
                if let Some(normal) = grid.tiles[n].edges.normal_on(side, along.clamp(0.0, 1.0)) {
                    sides.push((grid.key(n), n, normal));
                }
            }
        };
        take((true, node.0), node.1 as f64, meridian);
        take((false, node.1), node.0 as f64, parallel);
        sides.sort_by_key(|(key, n, _)| (*key, *n));
        sides.dedup_by_key(|(_, n, _)| *n);
        sides
            .iter()
            .fold(Vec3::ZERO, |sum, (_, _, n)| sum + *n)
            .normalize_or_zero()
    }
}

/// **What each drawn tile has to do for the frame's tiles to meet.**
///
/// One [`Stitch`] a tile, in the order given. `roots` is how many tiles the
/// tree has across and up at level 0 (2 and 1 for the geographic globe); the
/// tree wraps east to west and a side on a pole meets nothing. `band` is the
/// one the corrections will be applied with ([`BAND`]): a corner's reaches
/// that far along its sides too.
pub fn plan(tiles: &[Tile<'_>], roots: (u64, u64), band: f32) -> Vec<Stitch> {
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
    let mut lines: HashMap<(bool, u64), OnALine> = HashMap::new();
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
            let point_at = |along: f64| {
                book.find(at_line, stretch.0 as f64 + along * whole, whole)
                    .and_then(|index| book.point(at_line, index))
            };
            let (knots, inserts) = strip(
                tile.edges,
                side,
                &|along| point_at(along).map(|p| p.at),
                &theirs,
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
                            lift: (point.ground - point.pinned.length()) as f32,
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
    let posts = &edges.sides[side];
    let mut wanted: Vec<f64> = theirs
        .iter()
        .copied()
        .filter(|along| *along > SAME_PLACE && *along < 1.0 - SAME_PLACE)
        .collect();
    wanted.sort_by(f64::total_cmp);
    wanted.dedup_by(|b, a| *b - *a < SAME_PLACE);
    let mut inserts: Vec<Insert> = Vec::new();
    for along in wanted {
        let own = posts.partition_point(|p| f64::from(p.along) < along);
        let near = |i: usize| {
            posts
                .get(i)
                .is_some_and(|p| (f64::from(p.along) - along).abs() < SAME_PLACE)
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
    let mut highest: HashMap<u32, f64> = HashMap::new();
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
/// upper. A stitched vertex carries it in the first two of three floats,
/// its [`Pin::lift`] in the third, so a renderer's vertex keeps the size it
/// had with a plain normal. [`unfolded_normal`] and the shaders' `unfolded_normal`
/// ([`WGSL`]) turn it back. A zero normal (a mesh that has none) comes back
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

/// The three floats a stitched vertex carries for its normal: the normal
/// folded ([`folded_normal`]), then how far the ground is above the vertex
/// ([`drawn_with_lifts`]).
pub fn normal_and_lift(normal: [f32; 3], lift: f32) -> [f32; 3] {
    let [x, y] = folded_normal(normal);
    [x, y, lift]
}

/// The shaders' half of [`normal_and_lift`]: `unfolded_normal`, which every
/// renderer that reads a stitched vertex's normal prepends to its own
/// source, so the interactive path and the film unfold one way.
pub const WGSL: &str = include_str!("stitch.wgsl");

/// `mesh` as a renderer that stitches draws it before any correction:
/// [`split`] where the plan gives its sides vertices, and every vertex of
/// the surface on a pinned side put on its pin, lit by its normal. A renderer
/// uploads this when either changes; [`Stitch::offset`] moves the rest.
pub fn drawn_mesh(mesh: &DecodedMesh, origin: DVec3, stitch: &Stitch) -> DecodedMesh {
    drawn_with_lifts(mesh, origin, stitch).0
}

/// [`drawn_mesh`], and how far the ground is above each of its vertices,
/// metres: a surface vertex put on a pin by the pin's [`Pin::lift`], every
/// other vertex — where its source put it, or a skirt's foot — by nothing.
/// What reads the ground's height (the air) reads it at the vertex as the
/// mesh holds it, before any band slides it, raised by this: the ground,
/// never a chord's depth, and the same in every tile that has the point.
pub fn drawn_with_lifts(
    mesh: &DecodedMesh,
    origin: DVec3,
    stitch: &Stitch,
) -> (DecodedMesh, Vec<f32>) {
    let mut out = split(mesh, origin, &stitch.inserts);
    let mut lifts = vec![0.0f32; out.positions.len()];
    let Some(uvs) = out.uvs.clone() else {
        return (out, lifts);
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
                lifts[i] = pin.lift;
            }
            // One normal at the point, whichever tile draws it — and a
            // skirt's foot its edge's, as the ground's rule gives it
            // (`crate::smoothing::vertex_normals`).
            if let Some(normals) = out.normals.as_mut().filter(|_| pin.normal != [0.0; 3]) {
                normals[i] = pin.normal;
            }
        }
    }
    (out, lifts)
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
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            meshes: vec![DecodedMesh {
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
    fn the_coarser_tile_keeps_its_edge() {
        let made = one_level_apart();
        let after = stitched(&made);
        let (was, is) = (
            &made[0].3.meshes[0].positions,
            &after[0].3.meshes[0].positions,
        );
        assert_eq!(
            *was,
            is[..was.len()],
            "the master's vertices are where they were"
        );
        // What it gains is the fine tiles' vertices, on its own segments:
        // the two edges are the same segments, not a vertex of one against
        // the middle of a segment of the other.
        assert!(is.len() > was.len());
        let (coarse, fine) = (Edges::of(&after[0].3), Edges::of(&after[1].3));
        let south_half = coarse.sides[2].iter().filter(|p| p.along <= 0.5).count();
        assert_eq!(south_half, fine.sides[0].len());
        assert_ne!(
            made[1].3.meshes[0].positions,
            after[1].3.meshes[0].positions
        );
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
    fn where_four_tiles_meet_the_coarsest_has_the_ground() {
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
        assert_eq!(after[0], before[0], "the coarsest stays");
        for other in &after[1..] {
            assert!((*other - after[0]).length() < 1.0e-2, "{after:?}");
        }
        assert!(left(&stitched(&made)).0 < 1.0e-2);
        // The rule by its absence: the corner left to each side's master
        // leaves the level-16 tile on two lines that end at two heights.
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
        // The southern fine tile: the coarse tile west of it, its sibling
        // north, nothing south or east.
        assert_eq!(plans[1].across, [Some(14), None, None, Some(15)]);
        assert!(!plans[1].sides[0].is_empty());
        assert!(plans[1].sides[2].is_empty());
        // Its south side moves at the one corner the coarse tile has.
        let south = &plans[1].sides[1];
        assert!(south.first().is_some_and(|k| k.delta != [0.0; 3]));
        // …fading over the band, and not at all past it.
        assert!(
            south
                .iter()
                .all(|k| (k.delta == [0.0; 3]) == (k.along >= BAND)),
            "{south:?}"
        );
        // A vertex on the east side, away from every corrected side, is
        // where it was; so is one in the middle.
        for uv in [[1.0, 0.5], [0.5, 0.5], [0.75, 0.3]] {
            assert_eq!(plans[1].offset(uv, BAND), Vec3::ZERO, "{uv:?}");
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
        // Told nothing, the western tile is first by place and keeps its edge.
        let plans = plan(&tiles(15), (2, 1), BAND);
        assert!(plans[0].is_nothing() && !plans[1].is_nothing());
        // Told the eastern one is from level-14 data, that one keeps its.
        let plans = plan(&tiles(14), (2, 1), BAND);
        assert!(!plans[0].is_nothing() && plans[1].is_nothing());
    }

    #[test]
    fn a_tile_of_two_triangles_is_a_master_like_any_other() {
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
        // The sea is as flat as it was: it has the relief's vertices on its
        // side, each on the straight line between its two corners.
        let sea = &after[0].3.meshes[0].positions;
        assert_eq!(made[0].3.meshes[0].positions, sea[..4]);
        let edges = Edges::of(&after[0].3);
        let (first, last) = (edges.sides[2][0], edges.sides[2][edges.sides[2].len() - 1]);
        let (from, to) = (Vec3::from(first.local), Vec3::from(last.local));
        for post in &edges.sides[2] {
            let off = (Vec3::from(post.local) - from)
                .cross((to - from).normalize())
                .length();
            assert!(off < 1.0e-2, "{off} m off the sea's edge");
        }
        assert_eq!(edges.sides[2].len(), 4 * 6 + 1);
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
            (14, X, Y, tile_over(14, X, Y, 8, None, &|_, _| 100.0)),
            fine(2 * Y),
            fine(2 * Y + 1),
        ]
    }

    /// The steepest any triangle of the fine tile turned, in radians, when
    /// stitched with `band`.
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
        normals(&made[1].3.meshes[0])
            .iter()
            .zip(&normals(&after[1].3.meshes[0]))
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
        let (was, is) = (&made[1].3.meshes[0], &after[1].3.meshes[0]);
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
        let (was, is) = (&made[1].3.meshes[0], &after[1].3.meshes[0]);
        let uvs = was.uvs.as_ref().expect("uvs");
        // Every vertex at one place of the west side moved by one vector.
        let mut moved: HashMap<u32, Vec3> = HashMap::new();
        for (i, uv) in uvs.iter().enumerate().filter(|(_, uv)| uv[0] == 0.0) {
            let by = Vec3::from(is.positions[i]) - Vec3::from(was.positions[i]);
            let first = *moved.entry(uv[1].to_bits()).or_insert(by);
            assert!((first - by).length() < 1.0e-2, "{first} and {by}");
        }
        assert_eq!(moved.len(), 9);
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
        let stitch = &plan(&tiles, (2, 1), BAND)[2];
        let rows = stitch.packed();
        let knots: usize = stitch.sides.iter().map(Vec::len).sum();
        assert_eq!(rows.len(), 10 + knots);
        assert_eq!(rows[1][0], 10.0);
        assert_eq!(rows[0][0] as usize, stitch.sides[0].len());
        let first = stitch.sides[0][0];
        assert_eq!(
            rows[10],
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
        let fine = &on[1];
        assert!(!fine.pins[0].is_empty() && !fine.sides[0].is_empty());
        assert_eq!(fine.offset([0.0, 0.5], BAND), Vec3::ZERO);
        assert_ne!(fine.offset([0.05, 0.5], BAND), Vec3::ZERO);
        assert_eq!(fine.packed()[6][0], 1.0, "the west side says it is pinned");
        assert_eq!(fine.packed()[8][0], 0.0);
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

    /// The deepest level the zoom reaches, and the ground's levels below it.
    const ZOOM_TOP: u32 = 12;
    const ZOOM_DEEP: u32 = 15;

    /// A tile's corners in units of [`ZOOM_DEEP`]: west, south, east, north.
    fn zoom_box(level: u32, x: u64, y: u64) -> [u64; 4] {
        let s = ZOOM_DEEP - level;
        [x << s, y << s, (x + 1) << s, (y + 1) << s]
    }

    /// The tiles a camera at `eye` draws over a block of level-12 tiles:
    /// one refined while the eye is nearer its middle than twice its size.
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
        if level < ZOOM_DEEP && (middle - eye).length() < 2.0 * size * 6.371e6 {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                zoom_select(eye, level + 1, 2 * x + dx, 2 * y + dy, out);
            }
        } else {
            out.push((level, x, y));
        }
    }

    /// What one frame of the zoom draws, tile by tile: each drawn vertex by
    /// its texture coordinate, where it is in the Earth's frame; the plan's
    /// inserts and pins (a change remakes the buffers); the bytes of the
    /// buffers; which levels touch each side.
    struct ZoomTile {
        at: HashMap<(u32, u32), DVec3>,
        border: HashMap<(u32, u32), usize>,
        /// The finest level touching each border vertex's point.
        finest_at: HashMap<(u32, u32), u32>,
        remade: (Vec<Vec<Insert>>, Vec<Vec<Pin>>),
        knots: Vec<Vec<Knot>>,
        bytes: usize,
        /// The most a vertex off the tile's sides is moved up or down by the
        /// band, metres.
        slide: f64,
        finest_beside: [u32; 4],
    }

    fn zoom_frame(
        kind: &dyn Fn(u32) -> usize,
        eye: DVec3,
    ) -> HashMap<(u32, u64, u64), ZoomTile> {
        let (fx, fy) = (2250u64, 1550u64);
        let mut cells = Vec::new();
        for x in fx - 3..=fx + 3 {
            for y in fy - 3..=fy + 3 {
                zoom_select(eye, ZOOM_TOP, x, y, &mut cells);
            }
        }
        let made = on_the_lattice(
            cells
                .iter()
                .map(|&(l, x, y)| (l, x, y, tile(l, x, y, kind(l), None)))
                .collect(),
        );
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
        let boxes: Vec<[u64; 4]> = cells.iter().map(|c| zoom_box(c.0, c.1, c.2)).collect();
        let mut out = HashMap::new();
        for (n, (m, stitch)) in made.iter().zip(&plans).enumerate() {
            let drawn = displaced(&m.3, stitch, BAND, 1.0);
            let unslid = drawn_mesh(&m.3.meshes[0], m.3.local_origin_ecef, stitch);
            let mesh = &drawn.meshes[0];
            let uvs = mesh.uvs.as_ref().expect("uvs");
            let mut at = HashMap::new();
            let mut border = HashMap::new();
            let mut finest_at = HashMap::new();
            let b = boxes[n];
            for (p, uv) in mesh.positions.iter().zip(uvs) {
                let key = (uv[0].to_bits(), uv[1].to_bits());
                at.insert(key, drawn.local_origin_ecef + Vec3::from(*p).as_dvec3());
                if let Some(side) = (0..4).find(|s| place(*s, *uv).0.abs() < ON_THE_EDGE) {
                    border.insert(key, side);
                    let px = b[0] as f64 + f64::from(uv[0]) * (b[2] - b[0]) as f64;
                    let py = b[1] as f64 + (1.0 - f64::from(uv[1])) * (b[3] - b[1]) as f64;
                    let e = 1.0e-6;
                    let finest = boxes
                        .iter()
                        .zip(&cells)
                        .filter(|(o, _)| {
                            o[0] as f64 - e <= px
                                && px <= o[2] as f64 + e
                                && o[1] as f64 - e <= py
                                && py <= o[3] as f64 + e
                        })
                        .map(|(_, c)| c.0)
                        .max()
                        .unwrap_or(0);
                    finest_at.insert(key, finest);
                }
            }
            let finest_beside = std::array::from_fn(|side| {
                boxes
                    .iter()
                    .zip(&cells)
                    .filter(|(o, _)| {
                        let overlap = |a0: u64, a1: u64, b0: u64, b1: u64| a0.max(b0) < a1.min(b1);
                        match side {
                            0 => o[2] == b[0] && overlap(o[1], o[3], b[1], b[3]),
                            1 => o[3] == b[1] && overlap(o[0], o[2], b[0], b[2]),
                            2 => o[0] == b[2] && overlap(o[1], o[3], b[1], b[3]),
                            _ => o[1] == b[3] && overlap(o[0], o[2], b[0], b[2]),
                        }
                    })
                    .map(|(_, c)| c.0)
                    .max()
                    .unwrap_or(0)
            });
            out.insert(
                (m.0, m.1, m.2),
                ZoomTile {
                    at,
                    border,
                    finest_at,
                    remade: (stitch.inserts.to_vec(), stitch.pins.to_vec()),
                    knots: stitch.sides.to_vec(),
                    bytes: mesh.positions.len() * 32 + mesh.indices.len() * 4,
                    slide: mesh
                        .positions
                        .iter()
                        .zip(&unslid.positions)
                        .zip(uvs)
                        .filter(|(_, uv)| (0..4).all(|s| place(s, **uv).0.abs() >= ON_THE_EDGE))
                        .map(|((a, b), _)| {
                            let o = drawn.local_origin_ecef;
                            ((o + Vec3::from(*a).as_dvec3()).length()
                                - (o + Vec3::from(*b).as_dvec3()).length())
                            .abs()
                        })
                        .fold(0.0, f64::max),
                    finest_beside,
                },
            );
        }
        out
    }

    /// **d: what a scripted zoom moves.** A camera falls from 12 km to
    /// 800 m over a point and climbs back, the ground drawn by levels 12 to
    /// 15 as it nears; each frame stitched afresh. For every tile drawn in
    /// two frames running: how many of its vertices move, how far (metres,
    /// and pixels of a 1080-row picture with a 60° field), how many of them
    /// are on a side where the tile is the finest before and after, and the
    /// buffers remade (inserts or pins changed) with their bytes.
    #[test]
    #[ignore = "a measurement"]
    fn measure_a_scripted_zoom() {
        let kinds: [(&str, &dyn Fn(u32) -> usize); 3] = [
            ("sparse", &|_| 1),
            ("dense coarse beside sparse", &|l| if l == ZOOM_TOP { 8 } else { 1 }),
            ("dense", &|_| 8),
        ];
        let (fx, fy) = (2250.37f64, 1550.61f64);
        let size = PI / 2f64.powi(ZOOM_TOP as i32);
        let (lon, lat) = (-PI + fx * size, -PI / 2.0 + fy * size);
        let steps = 24;
        let heights: Vec<f64> = (0..=steps)
            .map(|i| 12_000.0 * (800.0f64 / 12_000.0).powf(i as f64 / steps as f64))
            .chain((0..steps).rev().map(|i| 12_000.0 * (800.0f64 / 12_000.0).powf(i as f64 / steps as f64)))
            .collect();
        let pixel = 2.0 * (30f64).to_radians().tan() / 1080.0;
        for (name, kind) in kinds {
            let mut last: Option<HashMap<(u32, u64, u64), ZoomTile>> = None;
            let (mut changes, mut moved_all, mut fine_moved_all, mut far_all, mut px_all) =
                (0usize, 0usize, 0usize, 0.0f64, 0.0f64);
            let (mut remade_all, mut bytes_all, mut knots_all) = (0usize, 0usize, 0usize);
            let mut slide_all = 0.0f64;
            let (mut along_all, mut along_px_all) = (0.0f64, 0.0f64);
            println!("== {name}");
            for (frame, h) in heights.iter().enumerate() {
                let eye = geodetic_to_ecef(Geodetic {
                    lon,
                    lat,
                    height: relief(ZOOM_DEEP, lon, lat) + h,
                });
                let now = zoom_frame(kind, eye);
                slide_all = now.values().map(|t| t.slide).fold(slide_all, f64::max);
                if let Some(was) = &last {
                    let set_changed = was.len() != now.len() || was.keys().any(|k| !now.contains_key(k));
                    let (mut moved, mut fine_moved, mut far, mut px) = (0usize, 0usize, 0.0f64, 0.0f64);
                    let (mut remade, mut bytes, mut knots) = (0usize, 0usize, 0usize);
                    let mut worst = String::new();
                    for (key, a) in was {
                        let Some(b) = now.get(key) else { continue };
                        for (uv, pa) in &a.at {
                            let Some(pb) = b.at.get(uv) else { continue };
                            let d = (*pb - *pa).length();
                            let up = pb.normalize();
                            let flat = (*pb - *pa) - up * (*pb - *pa).dot(up);
                            along_all = along_all.max(flat.length());
                            along_px_all = along_px_all
                                .max(flat.length() / ((*pb - eye).length() * pixel));
                            if d > 1.0e-3 {
                                moved += 1;
                                let p = d / ((*pb - eye).length() * pixel);
                                let finest = |t: &ZoomTile| t.finest_at.get(uv).copied();
                                if let (Some(fa), Some(fb)) = (finest(a), finest(b)) {
                                    if key.0 >= fa && key.0 >= fb {
                                        fine_moved += 1;
                                    }
                                }
                                if p > px {
                                    worst = format!(
                                        "{key:?} side {:?} beside {:?}->{:?}",
                                        b.border.get(uv),
                                        a.finest_beside,
                                        b.finest_beside
                                    );
                                }
                                far = far.max(d);
                                px = px.max(p);
                            }
                        }
                        if a.remade != b.remade {
                            remade += 1;
                            bytes += b.bytes;
                        } else if a.knots != b.knots {
                            knots += 1;
                        }
                    }
                    if set_changed {
                        changes += 1;
                        println!(
                            "frame {frame:2} h {h:7.0}: {} tiles, moved {moved} (fine side {fine_moved}), largest {far:.2} m {px:.2} px [{worst}], remade {remade} ({bytes} B), knots only {knots}",
                            now.len()
                        );
                    } else {
                        assert_eq!(moved + remade + knots, 0, "frame {frame}: a frame with the same tiles moved something");
                    }
                    moved_all += moved;
                    fine_moved_all += fine_moved;
                    far_all = far_all.max(far);
                    px_all = px_all.max(px);
                    remade_all += remade;
                    bytes_all += bytes;
                    knots_all += knots;
                }
                last = Some(now);
            }
            println!(
                "{name}: {changes} level changes; moved {moved_all} (fine side {fine_moved_all}), largest {far_all:.2} m {px_all:.2} px; remade {remade_all} ({bytes_all} B, {:.0} B a change); knots only {knots_all}; band slides a vertex up to {slide_all:.2} m; a texel moves along the ground up to {along_all:.2} m {along_px_all:.2} px",
                bytes_all as f64 / changes.max(1) as f64
            );
        }
    }
}
