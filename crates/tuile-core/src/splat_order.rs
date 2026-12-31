// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The order a field of Gaussian splats is drawn in.
//!
//! `KHR_gaussian_splatting` defines one sorting method, `cameraDistance`:
//!
//! > The sorting is based on the distance between the camera position and the
//! > splat's mean vector in the global space. Sorting order is back-to-front
//! > based on this depth value and typically uses a radix sort for
//! > performance.
//!
//! Alpha blending is order-dependent, so the order *is* the picture. Three
//! choices in here decide how it is produced, and each is a rule of this
//! project applied to splats rather than a preference.
//!
//! **One order a field, held by the field.** A field is a tile's content, so
//! an order lives and dies with its tile. A tile that arrives is ordered
//! alone and draws on the next frame; a tile that leaves takes its order with
//! it. Nothing is rebuilt across tiles, so **a tile appearing or disappearing
//! can never blank the others** — which is the rule about activating the new
//! surface before deactivating the old one, written for splats. The
//! alternative, one order for every selected tile at once, has to be rebuilt
//! whenever the selection moves, and draws nothing until the first rebuild
//! finishes.
//!
//! **A stale order is drawn, never withheld.** An order that is a frame or
//! two behind the camera is a blending artefact. An order that is withheld is
//! a hole. The first is always preferable.
//!
//! **When an order goes stale is derived, not set.** See
//! [`order_still_holds`]: the bound comes from the field's own radius and its
//! own splats' size, so a field a kilometre away is reordered almost never
//! and the field the camera stands inside is reordered every frame, with no
//! threshold in metres to be wrong at one scale or the other.

use glam::Vec3;

use crate::splats::DecodedSplats;

/// Where a field is seen from, in **the field's own local frame** — the frame
/// its means are in, so that nothing here is ever computed from a raw ECEF
/// `f32`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplatView {
    /// The camera's position, metres in the field's local frame.
    pub eye: Vec3,
}

impl SplatView {
    /// A view from `eye`.
    pub const fn new(eye: Vec3) -> Self {
        Self { eye }
    }
}

/// Orders a field of splats back to front.
///
/// The trait is the seam: a counting sort on a worker today, a compute radix
/// sort where compute exists tomorrow, an exact sort for a film — the draw
/// reads an index list either way and never learns which produced it.
pub trait SplatOrder {
    /// Writes into `into` the indices of `splats` as seen from `view`, back to
    /// front: the furthest splat first.
    ///
    /// `into` is the caller's, and is reused frame after frame: an
    /// implementation clears and fills it rather than allocating, so that the
    /// order's bytes are a resource the budget charges once and not an
    /// allocation a frame.
    fn order(&mut self, splats: &DecodedSplats, view: &SplatView, into: &mut Vec<u32>);
}

/// How many buckets the depth key is quantised into: a 16-bit key.
///
/// Two splats whose distances fall in the same bucket are left in index
/// order, which is both stable and harmless — within one 65 536th of the
/// field's depth range, two splats are closer together than either is wide,
/// so no blending the eye can see depends on which came first.
pub const BUCKETS: usize = 1 << 16;

/// A counting sort on a 16-bit depth key: one pass to build the histogram,
/// one to scatter. Deterministic, allocation-free after the first call, and
/// the same result on every target — a film re-rendered next year composites
/// the same pixels.
///
/// Holds its scratch, so a caller keeps one per field (or one per worker) and
/// pays the 256 KiB histogram once rather than once a frame.
#[derive(Debug, Default)]
pub struct CountingSort {
    /// One squared distance a splat.
    depths: Vec<f32>,
    /// One bucket a splat.
    keys: Vec<u16>,
    /// A count a bucket, then the offset each bucket writes at.
    offsets: Vec<u32>,
}

impl CountingSort {
    /// A sorter with no scratch yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// What its scratch holds, bytes — charged like anything else that sits
    /// in memory for a frame's sake.
    pub fn byte_size(&self) -> usize {
        self.depths.capacity() * 4 + self.keys.capacity() * 2 + self.offsets.capacity() * 4
    }
}

impl SplatOrder for CountingSort {
    fn order(&mut self, splats: &DecodedSplats, view: &SplatView, into: &mut Vec<u32>) {
        into.clear();
        let n = splats.len();
        if n == 0 {
            return;
        }
        // Destructured so that each pass borrows one buffer: the scratch is
        // the sorter's, and it is reused rather than allocated a frame.
        let Self {
            depths,
            keys,
            offsets,
        } = self;

        // Squared distance is monotone in distance, so it orders identically
        // and costs no square root.
        depths.clear();
        depths.reserve(n);
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for m in &splats.means {
            let v = (Vec3::from_array(*m) - view.eye).length_squared();
            // A mean that is not a number sorts nearest, where it covers the
            // least. It is never dropped: a dropped splat is a hole.
            let v = if v.is_finite() { v } else { 0.0 };
            lo = lo.min(v);
            hi = hi.max(v);
            depths.push(v);
        }

        keys.clear();
        keys.reserve(n);
        let span = hi - lo;
        if span > 0.0 {
            // `as u16` saturates, so a product that rounds past the last
            // bucket lands in it rather than wrapping to the first.
            let scale = (BUCKETS - 1) as f32 / span;
            keys.extend(depths.iter().map(|v| ((v - lo) * scale) as u16));
        } else {
            keys.resize(n, 0);
        }

        offsets.clear();
        offsets.resize(BUCKETS, 0);
        for k in keys.iter() {
            offsets[*k as usize] += 1;
        }
        // Back to front: the largest key — the furthest splat — is written
        // first, so the offsets run down from the top bucket.
        let mut running = 0u32;
        for bucket in (0..BUCKETS).rev() {
            let count = offsets[bucket];
            offsets[bucket] = running;
            running += count;
        }

        into.resize(n, 0);
        for (i, k) in keys.iter().enumerate() {
            let at = &mut offsets[*k as usize];
            into[*at as usize] = i as u32;
            *at += 1;
        }
    }
}

/// Whether the order computed for `was` still holds now that the field is
/// seen from `now`.
///
/// The bound is the field's own, and this is the whole argument for it.
///
/// For an eye at distance `d` from a field of radius `r`, with `d > r`, the
/// distance to a mean `p` is `d − (p − c)·û` to first order, where `û` points
/// from the centre to the eye: the order is a sort along `û`. Turning `û` by
/// an angle `α` moves any mean's projected depth by at most `r·α`. Two splats
/// can therefore only have swapped if they were within `r·α` of each other in
/// depth — and a swap between two splats closer together than one splat is
/// wide cannot change which of them covers a pixel. So the order holds while
///
/// ```text
///     r · α  ≤  extent
/// ```
///
/// with `extent` the field's mean splat size ([`DecodedSplats::extent`]).
/// Nothing in that is chosen: a field a kilometre away reorders when the
/// camera has swung through a large angle, and a field the camera is inside
/// reorders every frame, because `d ≤ r` makes the first-order argument fail
/// and the function says so.
pub fn order_still_holds(splats: &DecodedSplats, was: &SplatView, now: &SplatView) -> bool {
    if splats.is_empty() {
        return true;
    }
    let centre = Vec3::from_array(splats.centre);
    let to_now = now.eye - centre;
    // The eye within the field: the approximation the bound rests on does not
    // hold, and a splat behind the eye reorders against one in front of it on
    // any move at all.
    if to_now.length() <= splats.radius {
        return false;
    }
    let was_dir = (was.eye - centre).normalize_or_zero();
    let now_dir = to_now.normalize_or_zero();
    if was_dir == Vec3::ZERO || now_dir == Vec3::ZERO {
        return false;
    }
    let turned = was_dir.dot(now_dir).clamp(-1.0, 1.0).acos();
    // A field of splats with no size at all can never be ordered wrongly in a
    // way the eye forgives, so it reorders on any turn.
    splats.radius * turned <= splats.extent
}

/// How many adjacent pairs of `order` are out of their back-to-front order,
/// as seen from `view`, by more than `tolerance` metres — counted on
/// neighbours, which is linear, rather than on pairs, which is quadratic, and
/// which is anyway what a near-sorted fix-up would have to repair.
///
/// **Zero at a tolerance of one splat's own size
/// ([`DecodedSplats::extent`]) is what a quantised sort promises**, and all
/// it promises: the key is 16 bits, so two splats within one 65 536th of the
/// field's depth range may be emitted either way round — and within that
/// slice they are far closer together than either of them is wide, so no
/// blending the eye can see depends on which came first.
///
/// At a tolerance of zero it is an instrument rather than an assertion: run
/// over a recorded camera path, it answers whether repairing the previous
/// frame's order would cost less than ordering the field afresh, before any
/// such repair is written.
pub fn descents(splats: &DecodedSplats, order: &[u32], view: &SplatView, tolerance: f32) -> usize {
    let depth = |i: u32| (Vec3::from_array(splats.means[i as usize]) - view.eye).length();
    order
        .windows(2)
        .filter(|w| depth(w[0]) + tolerance < depth(w[1]))
        .count()
}

#[cfg(test)]
#[path = "splat_order_tests.rs"]
mod tests;
