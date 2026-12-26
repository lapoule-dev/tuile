// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Shapes that stand on the ground: placed by the engine, against the ground
//! it draws.
//!
//! A host says how high a vertex is **and above what**: the ellipsoid, the
//! ground under the vertex, the ground under an anchor, or the line between
//! the ground under two anchors. It never reads the ground itself. The
//! engine resolves each vertex against the surface it actually draws — the
//! triangles of the finest drawn tiles, not a tile's summary — and places
//! the shape again, by itself, when that surface changes under it.
//!
//! # Stating a shape
//!
//! A [`GroundedMesh`] is an [`OverlayMesh`] whose positions are stated **as
//! if each vertex's reference were the ellipsoid**: a vertex 10 m above the
//! ground is stated 10 m above the ellipsoid, at its longitude and latitude.
//! Positions keep the overlay rule — an f64 origin, f32 offsets from it —
//! and so does the placed mesh: the engine moves each vertex up the
//! vertical by the height of its reference, in f64, and narrows only the
//! offsets from an origin moved with them.
//!
//! [`HeightReference`] says, vertex by vertex, what that height is above:
//!
//! - [`HeightReference::Ellipsoid`]: the ellipsoid. As stated; the default.
//! - [`HeightReference::Ground`]: the ground under the vertex itself. A
//!   ribbon laid on the ground, a wall, follow the relief vertex by vertex.
//! - [`HeightReference::Anchor`]: the ground under one of the mesh's
//!   anchors. Every vertex of an anchor moves by the same amount along the
//!   anchor's vertical: a column stands level on its foot, its top flat.
//! - [`HeightReference::Span`]: the straight line between the ground under
//!   two anchors, at a fraction of the way. A line hung between two
//!   supports: its two ends on the anchors at the top of each support, its
//!   interior on the span between them, each stated as far below that
//!   height as it sags. The ends follow the ground, the interior follows the
//!   ends, and the sag stays what was stated, whatever the ground between
//!   them does.
//!
//! # The ground
//!
//! [`DrawnGround`] is what a renderer hands the placement: heights of the
//! surface it draws, the vertical, and numbers that change when the surface
//! changes ([`DrawnGround::version`]) and when it changes over a rectangle
//! ([`DrawnGround::stamp_over`]). The interactive viewer's (the drawn
//! surface of `tuile_core::surface`) and the film's (its stitched ground)
//! implement it; [`Placer`] is the one code both place through.
//!
//! # What it costs
//!
//! A [`Placer`] asks nothing of the ground while its version stands. When
//! it moves, each mesh compares the stamp of the rectangle it stands over,
//! and only a mesh whose ground changed is placed again: one height a
//! vertex on the ground, one an anchor. A mesh is placed whole or not at
//! all, and the placement it had stays until the new one is made: there is
//! no instant without one.

use glam::DVec3;

use crate::OverlayMesh;

/// What a vertex's stated height is above: see the module.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum HeightReference {
    /// The ellipsoid: the vertex is drawn where it is stated.
    #[default]
    Ellipsoid,
    /// The drawn ground under the vertex itself.
    Ground,
    /// The drawn ground under anchor `n` of the mesh
    /// ([`GroundedMesh::anchors`]); the vertex moves along that anchor's
    /// vertical, with every other vertex of the anchor.
    Anchor(u32),
    /// The straight line from the ground under anchor `from` to the ground
    /// under anchor `to`, `at` of the way along it (0 at `from`, 1 at `to`).
    Span { from: u32, to: u32, at: f32 },
}

/// A mesh that stands on the ground: see the module.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GroundedMesh {
    /// The shape, each vertex stated above its reference as if that
    /// reference were the ellipsoid.
    pub mesh: OverlayMesh,
    /// One reference a vertex, or none at all: every vertex on the
    /// ellipsoid, as an [`OverlayMesh`] is.
    pub heights: Vec<HeightReference>,
    /// Longitude and latitude, radians, of each anchor
    /// [`HeightReference::Anchor`] and [`HeightReference::Span`] name.
    pub anchors: Vec<[f64; 2]>,
}

impl GroundedMesh {
    /// What is wrong with the mesh, if anything: a placement refuses it
    /// whole rather than place part of it.
    pub fn fault(&self) -> Option<&'static str> {
        if let Some(fault) = self.mesh.fault() {
            return Some(fault);
        }
        if !self.heights.is_empty() && self.heights.len() != self.mesh.positions.len() {
            return Some("a grounded mesh has height references, and not one a vertex");
        }
        let anchors = self.anchors.len() as u64;
        let known = |n: u32| u64::from(n) < anchors;
        for height in &self.heights {
            match *height {
                HeightReference::Ellipsoid | HeightReference::Ground => {}
                HeightReference::Anchor(n) => {
                    if !known(n) {
                        return Some("a grounded mesh's vertex names an anchor past its anchors");
                    }
                }
                HeightReference::Span { from, to, at } => {
                    if !known(from) || !known(to) {
                        return Some("a grounded mesh's span names an anchor past its anchors");
                    }
                    if !(0.0..=1.0).contains(&at) {
                        return Some("a grounded mesh's span is placed outside its two ends");
                    }
                }
            }
        }
        if self
            .anchors
            .iter()
            .flatten()
            .any(|radians| !radians.is_finite())
        {
            return Some("a grounded mesh has an anchor that is not a place");
        }
        None
    }

    /// Whether any vertex stands on the ground: a mesh with none is placed
    /// as stated, and never again.
    pub fn stands_on_the_ground(&self) -> bool {
        self.heights
            .iter()
            .any(|h| *h != HeightReference::Ellipsoid)
    }
}

/// The ground a renderer draws, as a placement asks it: see the module.
///
/// Places are longitude and latitude in radians, heights in metres above the
/// ellipsoid, positions ECEF metres.
pub trait DrawnGround {
    /// Longitude, latitude and height of the ECEF point `at`.
    fn place_of(&self, at: DVec3) -> [f64; 3];

    /// The unit vertical (the ellipsoid's normal) at a place.
    fn up_at(&self, lon: f64, lat: f64) -> DVec3;

    /// The height of the drawn surface under a place; `None` where the
    /// renderer holds no ground there. Never a summary of a tile: the
    /// surface's own, where the vertical meets it.
    fn height_at(&self, lon: f64, lat: f64) -> Option<f64>;

    /// Changes whenever any answer of [`Self::height_at`] may change.
    fn version(&self) -> u64;

    /// The same number whenever every answer of [`Self::height_at`] inside
    /// `rect` (west, south, east, north) is the same.
    fn stamp_over(&self, rect: [f64; 4]) -> u64;
}

/// `mesh` placed on `ground`: every vertex moved up its vertical by the
/// height of its reference. `None` when the ground under one of them is not
/// known — a mesh is placed whole or not at all — or when the mesh is
/// faulty ([`GroundedMesh::fault`]).
///
/// The normals are kept as stated: a mesh lit by its normals should stand
/// on anchors, which move it rigidly; one draped on the ground vertex by
/// vertex changes shape, and is best unlit.
pub fn place(mesh: &GroundedMesh, ground: &dyn DrawnGround) -> Option<OverlayMesh> {
    if mesh.fault().is_some() {
        return None;
    }
    let mut placed = mesh.mesh.clone();
    if !mesh.stands_on_the_ground() {
        return Some(placed);
    }
    // Each anchor's ground and vertical, asked once.
    let mut anchors: Vec<Option<(f64, DVec3)>> = vec![None; mesh.anchors.len()];
    let mut anchor = |n: u32| -> Option<(f64, DVec3)> {
        let slot = anchors.get_mut(n as usize)?;
        if slot.is_none() {
            let [lon, lat] = *mesh.anchors.get(n as usize)?;
            *slot = Some((ground.height_at(lon, lat)?, ground.up_at(lon, lat)));
        }
        *slot
    };
    let origin = DVec3::from_array(mesh.mesh.origin_ecef);
    let mut moved: Vec<DVec3> = Vec::with_capacity(mesh.mesh.positions.len());
    for (p, height) in mesh.mesh.positions.iter().zip(&mesh.heights) {
        let at = origin + DVec3::from_array(p.map(f64::from));
        let lift = match *height {
            HeightReference::Ellipsoid => DVec3::ZERO,
            HeightReference::Ground => {
                let [lon, lat, _] = ground.place_of(at);
                ground.up_at(lon, lat) * ground.height_at(lon, lat)?
            }
            HeightReference::Anchor(n) => {
                let (h, up) = anchor(n)?;
                up * h
            }
            HeightReference::Span { from, to, at: t } => {
                let (a, _) = anchor(from)?;
                let (b, _) = anchor(to)?;
                let [lon, lat, _] = ground.place_of(at);
                let t = f64::from(t);
                ground.up_at(lon, lat) * (a + (b - a) * t)
            }
        };
        moved.push(at + lift);
    }
    // The origin moves with the shape, so that the offsets stay as short as
    // they were stated: by the first vertex's lift.
    let lifted = mesh
        .mesh
        .positions
        .first()
        .zip(moved.first())
        .map_or(DVec3::ZERO, |(p, m)| {
            *m - (origin + DVec3::from_array(p.map(f64::from)))
        });
    let new_origin = origin + lifted;
    placed.origin_ecef = new_origin.to_array();
    placed.positions = moved
        .iter()
        .map(|m| (*m - new_origin).as_vec3().to_array())
        .collect();
    Some(placed)
}

/// The rectangle (west, south, east, north) of every place `mesh` asks the
/// ground for: its anchors, and the vertices on the ground under
/// themselves or on a span. `None` for a mesh that asks nothing.
fn footprint(mesh: &GroundedMesh, ground: &dyn DrawnGround) -> Option<[f64; 4]> {
    let origin = DVec3::from_array(mesh.mesh.origin_ecef);
    let vertices = mesh
        .mesh
        .positions
        .iter()
        .zip(&mesh.heights)
        .filter(|(_, h)| matches!(h, HeightReference::Ground | HeightReference::Span { .. }))
        .map(|(p, _)| {
            let [lon, lat, _] = ground.place_of(origin + DVec3::from_array(p.map(f64::from)));
            [lon, lat]
        });
    let used = |n: usize| {
        mesh.heights.iter().any(|h| match *h {
            HeightReference::Anchor(a) => a as usize == n,
            HeightReference::Span { from, to, .. } => from as usize == n || to as usize == n,
            _ => false,
        })
    };
    let anchors = mesh
        .anchors
        .iter()
        .enumerate()
        .filter(|(n, _)| used(*n))
        .map(|(_, a)| *a);
    vertices.chain(anchors).fold(None, |rect, [lon, lat]| {
        Some(match rect {
            None => [lon, lat, lon, lat],
            Some([w, s, e, n]) => [w.min(lon), s.min(lat), e.max(lon), n.max(lat)],
        })
    })
}

/// How far a [`Placer`]'s meshes are placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Placement {
    /// Meshes placed on the ground as it is: drawn by [`Placer::meshes`].
    pub placed: usize,
    /// Meshes drawn where they stood on an earlier ground: the ground under
    /// them changed, and their new placement is not made yet — a height it
    /// needs is not known, or the call's share of vertices ran out. What an
    /// interactive view draws meanwhile, and what an exact picture refuses.
    pub behind: usize,
    /// Meshes never placed yet: the ground under them is not known. Not
    /// drawn, and not nothing to draw.
    pub waiting: usize,
}

impl Placement {
    /// Whether every mesh stands on the ground as it is.
    pub fn is_exact(&self) -> bool {
        self.behind == 0 && self.waiting == 0
    }
}

/// A mesh a [`Placer`] holds: as stated, the rectangle it asks the ground
/// over, and its placement.
#[derive(Debug, Clone)]
struct Held {
    stated: GroundedMesh,
    /// Worked out at the first placement; `Some(None)` for a mesh that asks
    /// the ground nothing.
    footprint: Option<Option<[f64; 4]>>,
    /// The ground's stamp over the footprint the placement was made on.
    stamp: Option<u64>,
    placed: Option<OverlayMesh>,
    /// The ground under it changed since `placed` was made, and it was not
    /// placed again.
    behind: bool,
}

/// The shapes a host stands on the ground, by layer, and where they stand:
/// the one placement the interactive viewer and the film share.
///
/// A host sets and clears layers ([`Self::set`], [`Self::clear`]), as it
/// does its other overlays; a layer stays until it is set again. A renderer
/// places them on the ground it draws ([`Self::place`]) and draws
/// [`Self::meshes`]. See the module for what placing costs.
#[derive(Debug, Clone, Default)]
pub struct Placer {
    layers: Vec<(String, Vec<Held>)>,
    /// The ground's version every mesh was last brought up to date against.
    seen: Option<u64>,
    /// Meshes are left to place on the ground already given: set since the
    /// last [`Self::place`], or not reached by its share of vertices.
    pending: bool,
    /// Placed meshes were let go since the last [`Self::place`] — their
    /// layer cleared, or set again — so [`Self::meshes`] changed whatever
    /// that call places.
    dropped: bool,
}

impl Placer {
    /// Replaces `layer` with `meshes`, to be placed at the next
    /// [`Self::place`]. A faulty mesh refuses the whole set: the layer keeps
    /// what it had, and is never placed in part. Placed meshes the layer
    /// held are let go, and the next [`Self::place`] says so — an empty
    /// `meshes` included.
    pub fn set(&mut self, layer: &str, meshes: Vec<GroundedMesh>) -> Result<(), &'static str> {
        if let Some(fault) = meshes.iter().find_map(GroundedMesh::fault) {
            return Err(fault);
        }
        let held = meshes
            .into_iter()
            .map(|stated| Held {
                stated,
                footprint: None,
                stamp: None,
                placed: None,
                behind: false,
            })
            .collect();
        match self.layers.iter_mut().find(|(name, _)| name == layer) {
            Some((_, meshes)) => {
                self.dropped |= meshes.iter().any(|h| h.placed.is_some());
                *meshes = held;
            }
            None => self.layers.push((layer.to_owned(), held)),
        }
        self.seen = None;
        self.pending = true;
        Ok(())
    }

    /// Forgets `layer`: the next [`Self::place`] says [`Self::meshes`]
    /// changed when the layer held a placed mesh. Clearing a layer never set
    /// does nothing.
    pub fn clear(&mut self, layer: &str) {
        let mut dropped = false;
        self.layers.retain(|(name, meshes)| {
            let gone = name == layer;
            dropped |= gone && meshes.iter().any(|h| h.placed.is_some());
            !gone
        });
        self.dropped |= dropped;
    }

    /// Whether no layer holds a mesh.
    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(|(_, meshes)| meshes.is_empty())
    }

    /// Places on `ground` every mesh whose ground changed since it was last
    /// placed, and those not placed yet; says whether [`Self::meshes`]
    /// changed — by this call, or by a layer cleared or set again since the
    /// last one.
    ///
    /// Nothing is asked of the ground while its version is the one every
    /// mesh was brought up to date against. A mesh whose ground is not all
    /// known keeps the placement it had — or waits, never placed, and is
    /// counted so ([`Self::placement`]).
    ///
    /// `vertices`, when given, is about the most vertices placed in this
    /// call (at least one mesh is, whatever its size): the rest are placed
    /// by the next calls, each keeping its old placement until then. A film,
    /// whose every frame is exact, gives none.
    pub fn place(&mut self, ground: &dyn DrawnGround, vertices: Option<usize>) -> bool {
        let version = ground.version();
        let dropped = std::mem::take(&mut self.dropped);
        if self.seen == Some(version) {
            return dropped;
        }
        let mut spent = 0usize;
        let mut changed = dropped;
        let mut whole = true;
        for (_, meshes) in &mut self.layers {
            for held in meshes.iter_mut() {
                if held.footprint.is_none() {
                    held.footprint = Some(footprint(&held.stated, ground));
                }
                let over = held.footprint.flatten();
                let stamp = over.map_or(0, |rect| ground.stamp_over(rect));
                if held.placed.is_some() && held.stamp == Some(stamp) {
                    continue;
                }
                if vertices.is_some_and(|most| spent > 0 && spent >= most) {
                    whole = false;
                    held.behind = held.placed.is_some();
                    continue;
                }
                spent += held.stated.mesh.positions.len().max(1);
                match place(&held.stated, ground) {
                    Some(placed) => {
                        changed |= held.placed.as_ref() != Some(&placed);
                        held.placed = Some(placed);
                        held.stamp = Some(stamp);
                        held.behind = false;
                    }
                    None => held.behind = held.placed.is_some(),
                }
            }
        }
        if whole {
            self.seen = Some(version);
        }
        self.pending = !whole;
        changed
    }

    /// Whether the next [`Self::place`] has meshes to place on the ground
    /// already given: meshes set since the last call, or meshes its share of
    /// vertices did not reach. A renderer that draws only when something
    /// changes keeps drawing while it is true, so that a change spread over
    /// several calls is finished without waiting for another reason to draw.
    /// A mesh waiting for a height no ground gives yet is not pending: it is
    /// placed when the ground changes. Placed meshes let go since the last
    /// call are: that call is what says they are gone.
    pub fn pending(&self) -> bool {
        (self.pending && !self.is_empty()) || self.dropped
    }

    /// Every mesh that has a placement, layer by layer in the order the
    /// layers were first set, each as last placed.
    pub fn meshes(&self) -> impl Iterator<Item = &OverlayMesh> {
        self.layers
            .iter()
            .flat_map(|(_, meshes)| meshes.iter().filter_map(|h| h.placed.as_ref()))
    }

    /// How many meshes stand on the ground as it is, how many are drawn
    /// where they stood, and how many wait for their ground.
    pub fn placement(&self) -> Placement {
        let mut out = Placement::default();
        for held in self.layers.iter().flat_map(|(_, meshes)| meshes) {
            match (&held.placed, held.behind) {
                (None, _) => out.waiting += 1,
                (Some(_), true) => out.behind += 1,
                (Some(_), false) => out.placed += 1,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
