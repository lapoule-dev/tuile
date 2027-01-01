// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! f64 geometry primitives: oriented bounding boxes, spheres, frustums and
//! cones (the field of a radial projection — [`Cone`], `docs/24-camera-lens.md`).
//!
//! Everything here is in ECEF (or any metric frame) and stays in f64:
//! geospatial magnitudes (~6.4e6 m) lose ~0.5 m of precision in f32.

use glam::{DMat3, DMat4, DVec3, DVec4};

/// Oriented bounding box, matching the 3D Tiles `box` layout:
/// a center and three half-axis vectors (columns of `half_axes`),
/// each vector's length being the half-extent along that axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Obb {
    pub center: DVec3,
    pub half_axes: DMat3,
}

impl Obb {
    /// Builds an OBB from the 12 numbers of a 3D Tiles `boundingVolume.box`.
    pub fn from_tiles_box(v: &[f64; 12]) -> Self {
        Self {
            center: DVec3::new(v[0], v[1], v[2]),
            half_axes: DMat3::from_cols(
                DVec3::new(v[3], v[4], v[5]),
                DVec3::new(v[6], v[7], v[8]),
                DVec3::new(v[9], v[10], v[11]),
            ),
        }
    }

    /// The eight corners of the box.
    pub fn corners(&self) -> [DVec3; 8] {
        let (x, y, z) = (
            self.half_axes.col(0),
            self.half_axes.col(1),
            self.half_axes.col(2),
        );
        let c = self.center;
        [
            c + x + y + z,
            c + x + y - z,
            c + x - y + z,
            c + x - y - z,
            c - x + y + z,
            c - x + y - z,
            c - x - y + z,
            c - x - y - z,
        ]
    }

    /// Whether a ray starting at `origin` along `direction` enters this box.
    ///
    /// The slab method, in the box's own frame: each pair of parallel faces
    /// gives an interval of ray parameters, and the box is hit when the three
    /// intervals overlap at a parameter that is not behind the origin.
    ///
    /// A ray that starts INSIDE counts as a hit, which is the case that
    /// matters: it is precisely where a distance-to-surface saturates at zero
    /// and stops telling volumes apart.
    ///
    /// `direction` is assumed normalised.
    pub fn hit_by_ray(&self, origin: DVec3, direction: DVec3) -> bool {
        let to_centre = self.center - origin;
        let (mut near, mut far) = (f64::NEG_INFINITY, f64::INFINITY);
        for i in 0..3 {
            let axis = self.half_axes.col(i);
            let half = axis.length();
            if half <= 0.0 {
                // A degenerate axis is a slab of no thickness: the ray has to
                // lie in its plane, and missing that plane misses the box.
                continue;
            }
            let unit = axis / half;
            let along = direction.dot(unit);
            let offset = to_centre.dot(unit);
            if along.abs() <= f64::EPSILON {
                // Parallel to this slab: either inside it for the whole ray,
                // or outside it for the whole ray.
                if offset.abs() > half {
                    return false;
                }
                continue;
            }
            let (a, b) = ((offset - half) / along, (offset + half) / along);
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return false;
            }
        }
        // Behind the origin entirely is a miss; straddling it is a hit.
        far >= 0.0
    }

    /// Transforms the box by an affine matrix.
    pub fn transformed(&self, m: &DMat4) -> Self {
        Self {
            center: m.transform_point3(self.center),
            half_axes: DMat3::from_cols(
                m.transform_vector3(self.half_axes.col(0)),
                m.transform_vector3(self.half_axes.col(1)),
                m.transform_vector3(self.half_axes.col(2)),
            ),
        }
    }

    /// Distance from a point to the surface of the box (0 if inside).
    pub fn distance_to_point(&self, p: DVec3) -> f64 {
        let d = p - self.center;
        // Project onto each (normalized) axis and clamp to the half-extent.
        let mut closest = self.center;
        for i in 0..3 {
            let axis = self.half_axes.col(i);
            let len = axis.length();
            if len <= f64::EPSILON {
                continue;
            }
            let dir = axis / len;
            let t = d.dot(dir).clamp(-len, len);
            closest += dir * t;
        }
        (p - closest).length()
    }

    /// The nearest and the farthest depth of the box along `axis` from
    /// `eye`: the least and the greatest `(q − eye) · axis` over its points.
    /// `axis` is assumed normalised.
    pub fn depth_range(&self, eye: DVec3, axis: DVec3) -> (f64, f64) {
        let centre = (self.center - eye).dot(axis);
        let reach = (0..3)
            .map(|i| self.half_axes.col(i).dot(axis).abs())
            .sum::<f64>();
        (centre - reach, centre + reach)
    }

    /// A sphere that bounds this box.
    pub fn bounding_sphere(&self) -> Sphere {
        let r = (self.half_axes.col(0) + self.half_axes.col(1) + self.half_axes.col(2)).length();
        // Conservative: corner radius is the max over corner distances; the sum
        // of column vectors is one specific corner, take the max of all eight.
        let r = self
            .corners()
            .iter()
            .map(|c| (*c - self.center).length())
            .fold(r, f64::max);
        Sphere {
            center: self.center,
            radius: r,
        }
    }
}

/// Bounding sphere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub center: DVec3,
    pub radius: f64,
}

impl Sphere {
    /// Whether a ray starting at `origin` along `direction` enters this
    /// sphere. See [`Obb::hit_by_ray`]; a ray starting inside counts.
    ///
    /// `direction` is assumed normalised.
    pub fn hit_by_ray(&self, origin: DVec3, direction: DVec3) -> bool {
        let to_centre = self.center - origin;
        let along = to_centre.dot(direction);
        // The closest approach, squared, from the right triangle whose
        // hypotenuse is `to_centre`. Clamping `along` at zero keeps a centre
        // behind the origin measured from the origin itself.
        let closest = to_centre.length_squared() - along.max(0.0).powi(2);
        closest <= self.radius * self.radius
    }

    /// Distance from a point to the surface of the sphere (0 if inside).
    pub fn distance_to_point(&self, p: DVec3) -> f64 {
        ((p - self.center).length() - self.radius).max(0.0)
    }

    /// The nearest and the farthest depth of the sphere along `axis` from
    /// `eye`. `axis` is assumed normalised.
    pub fn depth_range(&self, eye: DVec3, axis: DVec3) -> (f64, f64) {
        let centre = (self.center - eye).dot(axis);
        (centre - self.radius, centre + self.radius)
    }
}

/// A plane in `ax + by + cz + d = 0` form; the half-space `n·p + d >= 0`
/// is the "inside".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub normal: DVec3,
    pub d: f64,
}

impl Plane {
    fn from_vec4(v: DVec4) -> Self {
        let n = DVec3::new(v.x, v.y, v.z);
        let len = n.length();
        Self {
            normal: n / len,
            d: v.w / len,
        }
    }

    /// Signed distance from the plane (positive = inside half-space).
    pub fn signed_distance(&self, p: DVec3) -> f64 {
        self.normal.dot(p) + self.d
    }
}

/// View frustum as six inward-facing planes, extracted from a
/// `projection * view` matrix with 0..1 depth (wgpu/Metal convention).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frustum {
    pub planes: [Plane; 6],
}

impl Frustum {
    /// Gribb–Hartmann plane extraction (0..1 depth range).
    pub fn from_view_proj(m: &DMat4) -> Self {
        let r0 = m.row(0);
        let r1 = m.row(1);
        let r2 = m.row(2);
        let r3 = m.row(3);
        Self {
            planes: [
                Plane::from_vec4(r3 + r0), // left
                Plane::from_vec4(r3 - r0), // right
                Plane::from_vec4(r3 + r1), // bottom
                Plane::from_vec4(r3 - r1), // top
                Plane::from_vec4(r2),      // near (0..1 depth)
                Plane::from_vec4(r3 - r2), // far
            ],
        }
    }

    /// Conservative sphere test: false only if certainly outside.
    pub fn intersects_sphere(&self, s: &Sphere) -> bool {
        self.planes
            .iter()
            .all(|p| p.signed_distance(s.center) >= -s.radius)
    }

    /// Conservative OBB test (effective-radius per plane): false only if
    /// the box is certainly outside.
    pub fn intersects_obb(&self, b: &Obb) -> bool {
        self.planes.iter().all(|p| {
            let r = b.half_axes.col(0).dot(p.normal).abs()
                + b.half_axes.col(1).dot(p.normal).abs()
                + b.half_axes.col(2).dot(p.normal).abs();
            p.signed_distance(b.center) >= -r
        })
    }
}

/// **L-8** — the field of a radial projection: a cone about the view's
/// forward axis (`docs/24-camera-lens.md` §4).
///
/// # Why a frustum cannot do this
///
/// A frustum's four side planes all pass through the eye, so they bound at
/// most a wedge: **no set of four such planes bounds a field wider than
/// 180°**, and a fisheye's whole point is that it can pass 180°. Worse, well
/// before 180° the frustum is useless rather than merely absent — at a 170°
/// field the side planes are 5° apart from the far side of the eye and the
/// volume they enclose is most of space.
///
/// A cone is the shape the field of a radial projection actually *is*: a
/// point is in the image exactly when the angle between its direction and
/// the axis is at most the half angle. It costs one angle instead of six
/// planes, it is exact for a sphere, and it keeps working at 360°
/// (`half_angle_rad = π`, the whole sphere).
///
/// A cone has no far bound, as the culling frustum's far plane at 1e10 was
/// none in practice: what bounds a globe view from behind is the planet
/// itself ([`Occluder`]), not a plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cone {
    /// The eye.
    pub apex: DVec3,
    /// The forward axis, **assumed normalised**.
    pub axis: DVec3,
    /// Half the field of view, radians. `π` is the whole sphere; anything
    /// at or above it holds everything.
    pub half_angle_rad: f64,
}

impl Cone {
    /// Conservative sphere test: `false` only if the sphere is certainly
    /// outside the cone.
    ///
    /// The angle from the axis to the nearest point of a sphere of radius
    /// `r` whose centre is at distance `D` is at least `angle(centre) −
    /// asin(r/D)`, the half-angle the sphere subtends at the eye; the sphere
    /// meets the cone when that is within the half angle. A sphere that
    /// holds the eye (`D ≤ r`) subtends every direction and is always in.
    ///
    /// **Nothing inside the image is culled.** For a sphere holding a point
    /// whose direction is inside the cone, the angle to its centre is at
    /// most `half_angle + asin(r/D)`, which is exactly what this admits.
    pub fn intersects_sphere(&self, s: &Sphere) -> bool {
        // A field of a full sphere or more holds everything, and saves the
        // trigonometry on the way: a 360° fisheye culls nothing by its cone.
        //
        // **NaN holds everything too, and deliberately.** A half angle that
        // is not a number is not a cone, and the only safe answer to "is
        // this inside?" is yes: a cull that errs outward costs tiles, one
        // that errs inward costs ground, and black ground is the rule above
        // all the others. The NaN case is spelt out rather than left to
        // `!(x < π)` so that nobody reads it as `x >= π`, which sends NaN
        // the other way.
        if self.half_angle_rad.is_nan() || self.half_angle_rad >= std::f64::consts::PI {
            return true;
        }
        let to_centre = s.center - self.apex;
        let away = to_centre.length();
        if away <= s.radius {
            // The eye is inside the sphere: every direction is in it.
            return true;
        }
        let from_axis = libm::acos((to_centre.dot(self.axis) / away).clamp(-1.0, 1.0));
        let subtended = libm::asin((s.radius / away).min(1.0));
        from_axis - subtended <= self.half_angle_rad
    }

    /// Conservative OBB test, through the box's bounding sphere: `false`
    /// only if the box is certainly outside.
    ///
    /// The bounding sphere is an upper bound and not the tightest one, so
    /// this admits a little more than a box–cone test would — which is the
    /// safe direction, and the same direction the frustum's
    /// effective-radius test errs in.
    pub fn intersects_obb(&self, b: &Obb) -> bool {
        let (center, radius) = BoundingVolume::Obb(*b).bounding_sphere();
        self.intersects_sphere(&Sphere { center, radius })
    }

    /// The same cone opened by `extra` radians on every side, clamped to the
    /// whole sphere: a culling margin, or a predicted pose's spread.
    pub fn widened_by(&self, extra: f64) -> Cone {
        let extra = if extra.is_finite() {
            extra.max(0.0)
        } else {
            0.0
        };
        Cone {
            half_angle_rad: (self.half_angle_rad + extra).min(std::f64::consts::PI),
            ..*self
        }
    }
}

/// A sphere that hides whatever is behind it. For a globe, the planet.
///
/// # Why this exists
///
/// The culling frustum of a ground-level camera is a cone that goes straight
/// through the planet and out the far side, and everything it meets on the way
/// out is inside it. Without this, a camera 5 km up selected 617 tiles reaching
/// 11 205 km — almost antipodal ground, fetched, decoded, draped, encoded and
/// handed to a renderer that could never draw a pixel of it, while the horizon
/// from that altitude is 252 km away (measured, 2026-09-08). Frustum culling
/// cannot see this: those tiles really are inside the frustum. Only occlusion
/// can.
///
/// # Why a sphere for an ellipsoid
///
/// Take the ellipsoid's *smallest* radius. A sphere inscribed in the planet
/// hides strictly less than the planet does, so every tile this culls is one
/// the real planet also hides — which is the only direction in which being
/// wrong is acceptable. Black ground is a bug; a tile drawn that need not have
/// been is a rounding error in the bill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Occluder {
    pub center: DVec3,
    pub radius: f64,
}

impl Occluder {
    /// Whether `volume` is *certainly* hidden behind this sphere, seen from
    /// `eye`.
    ///
    /// Conservative on purpose, twice over: the sphere is inscribed in the real
    /// occluder, and the occludee is tested as a whole rather than as a point.
    /// The whole-volume part is done by shrinking the occluder by the
    /// occludee's radius — the shadow of the smaller sphere is contained in the
    /// shadow of the real one, eroded by that radius, so a volume whose centre
    /// falls inside it has all of itself inside the real shadow. A tile bigger
    /// than the planet is therefore never culled, which is right: a coarse tile
    /// straddling the horizon must be visited so its children can be judged
    /// one by one.
    ///
    /// A box is also hidden when its eight corners are: the points the sphere
    /// hides from the eye — inside the cone of its tangents and beyond the
    /// plane of its horizon — make a convex set, so a box whose corners are
    /// all in it is in it whole. Shrinking the sphere by the radius of a
    /// coarse tile's box gives up far more than that: a level-5 tile, some
    /// 350 km round its sphere, moved the horizon from 486 km to over
    /// 2 000 km for an eye 18 km up, and the coarse tiles in between were
    /// selected, fetched, draped and drawn behind the planet (2026-11-24: the
    /// level views wrote `T5 · I4` all over the foreground).
    pub fn hides(&self, volume: &BoundingVolume, eye: DVec3) -> bool {
        let h = self.horizon(eye);
        if let BoundingVolume::Obb(b) = volume {
            if h.hides_corners(&b.corners()) {
                return true;
            }
        }
        self.hides_sphere(&h, volume.bounding_sphere())
    }

    /// What [`Self::hides`] reads of an eye, for many volumes from one eye.
    pub fn horizon(&self, eye: DVec3) -> Horizon {
        let to_eye = eye - self.center;
        let to_eye_sq = to_eye.length_squared();
        Horizon {
            eye,
            to_eye,
            to_eye_sq,
            horizon_sq: to_eye_sq - self.radius * self.radius,
        }
    }

    /// The second half of [`Self::hides`], from an eye's [`Horizon`]:
    /// whether the sphere of `center` and `radius` (a volume's bounding
    /// sphere) is behind this one.
    pub fn hides_sphere(&self, h: &Horizon, (center, radius): (DVec3, f64)) -> bool {
        let shrunk = self.radius - radius;
        if shrunk <= 0.0 {
            return false;
        }
        // Eye to planet centre, and the squared length of the tangent from the
        // eye to the shrunken sphere — the "horizon distance", squared.
        let horizon_sq = h.to_eye_sq - shrunk * shrunk;
        if horizon_sq <= 0.0 {
            // Inside the sphere: there is no horizon and nothing is behind it.
            return false;
        }
        // Eye to the occludee, and how far along the eye→centre axis it sits.
        let to_volume = center - h.eye;
        let depth = -to_volume.dot(h.to_eye);
        // Beyond the horizon plane, and inside the shadow cone. Both, or the
        // test would hide ground that is merely far away off to one side.
        depth > horizon_sq && depth * depth > horizon_sq * to_volume.length_squared()
    }
}

/// An eye seen against an [`Occluder`]: what its tests read of the eye,
/// computed once ([`Occluder::horizon`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Horizon {
    eye: DVec3,
    /// The eye from the sphere's centre, and its length squared.
    to_eye: DVec3,
    to_eye_sq: f64,
    /// The squared length of the tangent from the eye to the sphere.
    horizon_sq: f64,
}

impl Horizon {
    /// The first half of [`Occluder::hides`]: whether a box's eight
    /// `corners` are all behind the sphere.
    pub fn hides_corners(&self, corners: &[DVec3; 8]) -> bool {
        corners.iter().all(|c| self.hides_point(*c))
    }

    /// Whether the point `p` is behind the sphere, seen from the eye:
    /// beyond the plane of the horizon and inside the cone of the tangents
    /// — the convex set [`Occluder::hides`] tests a box's corners against.
    fn hides_point(&self, p: DVec3) -> bool {
        if self.horizon_sq <= 0.0 {
            return false;
        }
        let to_point = p - self.eye;
        let depth = -to_point.dot(self.to_eye);
        depth > self.horizon_sq && depth * depth > self.horizon_sq * to_point.length_squared()
    }
}

/// A bounding volume in world (ECEF) coordinates.
///
/// 3D Tiles `region` volumes are converted to an [`Obb`] at load time
/// (see [`crate::geo::region_to_obb`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoundingVolume {
    Obb(Obb),
    Sphere(Sphere),
}

impl BoundingVolume {
    pub fn distance_to_point(&self, p: DVec3) -> f64 {
        match self {
            Self::Obb(b) => b.distance_to_point(p),
            Self::Sphere(s) => s.distance_to_point(p),
        }
    }

    /// The nearest and the farthest depth of the volume along `axis` from
    /// `eye` (a view's forward axis): see [`Obb::depth_range`].
    pub fn depth_range(&self, eye: DVec3, axis: DVec3) -> (f64, f64) {
        match self {
            Self::Obb(b) => b.depth_range(eye, axis),
            Self::Sphere(s) => s.depth_range(eye, axis),
        }
    }

    pub fn intersects_frustum(&self, f: &Frustum) -> bool {
        match self {
            Self::Obb(b) => f.intersects_obb(b),
            Self::Sphere(s) => f.intersects_sphere(s),
        }
    }

    /// **L-8** — whether the volume meets a radial projection's field. See
    /// [`Cone::intersects_sphere`]; conservative in both shapes.
    pub fn intersects_cone(&self, c: &Cone) -> bool {
        match self {
            Self::Obb(b) => c.intersects_obb(b),
            Self::Sphere(s) => c.intersects_sphere(s),
        }
    }

    /// Whether the ray enters this volume. See [`Obb::hit_by_ray`].
    pub fn hit_by_ray(&self, origin: DVec3, direction: DVec3) -> bool {
        match self {
            Self::Obb(b) => b.hit_by_ray(origin, direction),
            Self::Sphere(s) => s.hit_by_ray(origin, direction),
        }
    }

    pub fn center(&self) -> DVec3 {
        match self {
            Self::Obb(b) => b.center,
            Self::Sphere(s) => s.center,
        }
    }

    /// The volume as a centre and a radius that contains it.
    ///
    /// Exact for a sphere. For a box, the distance to the farthest of its eight
    /// corners — four sign combinations, the other four being their mirrors.
    /// Not the tightest enclosing sphere, which would need an optimisation; it
    /// is an upper bound, which is what a conservative test wants.
    pub fn bounding_sphere(&self) -> (DVec3, f64) {
        match self {
            Self::Sphere(s) => (s.center, s.radius),
            Self::Obb(b) => {
                let (x, y, z) = (b.half_axes.col(0), b.half_axes.col(1), b.half_axes.col(2));
                let radius = [x + y + z, x + y - z, x - y + z, x - y - z]
                    .into_iter()
                    .map(|corner| corner.length())
                    .fold(0.0, f64::max);
                (b.center, radius)
            }
        }
    }

    pub fn transformed(&self, m: &DMat4) -> Self {
        match self {
            Self::Obb(b) => Self::Obb(b.transformed(m)),
            Self::Sphere(s) => {
                // Conservative under non-uniform scale: scale radius by the
                // largest singular value approximation (max column length).
                let scale = (0..3)
                    .map(|i| m.transform_vector3(DMat3::IDENTITY.col(i)).length())
                    .fold(0.0, f64::max);
                Self::Sphere(Sphere {
                    center: m.transform_point3(s.center),
                    radius: s.radius * scale,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Ground truth, computed a completely different way: does the straight
    /// line from the eye to the point pass through the sphere before reaching
    /// it? If it does, the sphere is in the way. `Occluder::hides` must agree
    /// with this for a point-sized occludee, and never claim more than it for
    /// one with size.
    /// `None` where the answer is a tangent — the line of sight grazes the
    /// sphere within a millimetre, and neither this nor the test under test can
    /// be held to an answer at that distance in f64 over 6 000 km. Saying so is
    /// better than picking a side and calling the disagreement a bug.
    fn segment_meets_sphere(eye: DVec3, point: DVec3, center: DVec3, radius: f64) -> Option<bool> {
        let d = point - eye;
        let len = d.length();
        if len == 0.0 {
            return Some(false);
        }
        let dir = d / len;
        let to_centre = center - eye;
        // Where along the segment the closest approach happens, clamped to it.
        let t = to_centre.dot(dir).clamp(0.0, len);
        let closest = (eye + dir * t).distance(center);
        ((closest - radius).abs() > 1e-3).then_some(closest < radius)
    }

    fn earth() -> Occluder {
        Occluder {
            center: DVec3::ZERO,
            radius: 6_356_752.0,
        }
    }

    fn point_volume(p: DVec3) -> BoundingVolume {
        BoundingVolume::Sphere(Sphere {
            center: p,
            radius: 0.0,
        })
    }

    /// A grid of places to look at, from the sub-eye point round to the
    /// antipode, at several heights — surface, aircraft, orbit.
    fn sample_points(radius: f64) -> Vec<DVec3> {
        let mut out = Vec::new();
        for step in 0..=72 {
            let angle = f64::from(step) * std::f64::consts::PI / 72.0;
            // Never exactly 0: a point ON the occluder is a tangent, and a
            // tangent has no answer. Terrain is never on the reference sphere
            // either — it is the sphere the ellipsoid was inscribed in.
            for height in [1.0, 3_000.0, 400_000.0, 2.0 * radius] {
                let r = radius + height;
                out.push(DVec3::new(r * angle.cos(), r * angle.sin(), 0.0));
                out.push(DVec3::new(r * angle.cos(), 0.0, r * angle.sin()));
            }
        }
        out
    }

    #[test]
    fn the_horizon_test_agrees_with_the_line_of_sight() {
        let planet = earth();
        for altitude in [5_000.0, 250_000.0, 35_786_000.0] {
            let eye = DVec3::new(planet.radius + altitude, 0.0, 0.0);
            let mut decided = 0;
            for p in sample_points(planet.radius) {
                let Some(truth) = segment_meets_sphere(eye, p, planet.center, planet.radius) else {
                    continue;
                };
                decided += 1;
                assert_eq!(
                    planet.hides(&point_volume(p), eye),
                    truth,
                    "at {altitude} m over {p:?}"
                );
            }
            assert!(decided > 500, "only {decided} samples were decidable");
        }
    }

    #[test]
    fn ground_this_side_of_the_horizon_is_never_hidden() {
        let planet = earth();
        let eye = DVec3::new(planet.radius + 5_000.0, 0.0, 0.0);
        // The horizon from 5 km sits 2.27° round the curve; 1° is short of it.
        let near = 1.0f64.to_radians();
        let visible = DVec3::new(planet.radius * near.cos(), planet.radius * near.sin(), 0.0);
        assert!(!planet.hides(&point_volume(visible), eye));
        // And 5° is well past it — the ground that was costing 617 tiles.
        let far = 5.0f64.to_radians();
        let beyond = DVec3::new(planet.radius * far.cos(), planet.radius * far.sin(), 0.0);
        assert!(planet.hides(&point_volume(beyond), eye));
    }

    #[test]
    fn size_only_ever_makes_the_test_more_cautious() {
        let planet = earth();
        let eye = DVec3::new(planet.radius + 5_000.0, 0.0, 0.0);
        for p in sample_points(planet.radius) {
            let as_point = planet.hides(&point_volume(p), eye);
            for radius in [1.0, 10_000.0, 500_000.0] {
                let sized = BoundingVolume::Sphere(Sphere { center: p, radius });
                assert!(
                    !planet.hides(&sized, eye) || as_point,
                    "a volume of radius {radius} at {p:?} was culled where its \
                     own centre was not — culling ground that may be visible"
                );
            }
        }
    }

    #[test]
    fn nothing_bigger_than_the_planet_is_ever_hidden() {
        let planet = earth();
        let eye = DVec3::new(planet.radius + 5_000.0, 0.0, 0.0);
        // A root tile of a global quadtree, on the far side, enclosing more
        // than the occluder: it has to be visited so its children can be judged.
        let huge = BoundingVolume::Sphere(Sphere {
            center: DVec3::new(-planet.radius, 0.0, 0.0),
            radius: planet.radius * 1.1,
        });
        assert!(!planet.hides(&huge, eye));
    }

    /// A box on the ground `angle` radians round the planet from the eye's
    /// foot (in the x-y plane), `half` metres across each side and from
    /// `low` to `high` metres over the sphere, its axes east, north and up.
    fn ground_box(radius: f64, angle: f64, half: f64, low: f64, high: f64) -> Obb {
        let up = DVec3::new(angle.cos(), angle.sin(), 0.0);
        let east = DVec3::new(-angle.sin(), angle.cos(), 0.0);
        let north = DVec3::Z;
        let mid = (low + high) / 2.0;
        Obb {
            center: up * (radius + mid),
            half_axes: DMat3::from_cols(east * half, north * half, up * ((high - low) / 2.0)),
        }
    }

    /// A coarse tile's box wholly behind the planet is hidden: its sphere
    /// is hundreds of kilometres across, and shrinking the planet by it put
    /// the horizon thousands of kilometres out — the level-5 tiles drawn
    /// behind the planet from 18 km up (2026-11-24).
    #[test]
    fn a_coarse_box_wholly_behind_the_planet_is_hidden() {
        let planet = earth();
        let eye = DVec3::new(planet.radius + 18_500.0, 0.0, 0.0);
        // The horizon from 18.5 km is 4.4° round; a 600 km box, -1 to 9 km
        // high, centred 15° round, is 1 000 km past it on its near side.
        let far = ground_box(
            planet.radius,
            15f64.to_radians(),
            300_000.0,
            -1_000.0,
            9_000.0,
        );
        assert!(planet.hides(&BoundingVolume::Obb(far), eye));
    }

    /// Never a box with any point in sight: every point of a box called
    /// hidden — corners, faces, inside — is behind the planet by the line
    /// of sight, for boxes from a few hundred metres to a hemisphere's
    /// tile, all round the curve, and eyes from the ground to orbit.
    #[test]
    fn a_box_is_hidden_only_when_every_point_of_it_is() {
        let planet = earth();
        let mut hidden = 0;
        for altitude in [5.0, 1_000.0, 18_500.0, 400_000.0] {
            let eye = DVec3::new(planet.radius + altitude, 0.0, 0.0);
            for step in 0..=90 {
                let angle = f64::from(step) * std::f64::consts::PI / 90.0;
                for half in [300.0, 20_000.0, 300_000.0, 2_000_000.0] {
                    for (low, high) in [(1.0, 9_000.0), (-1_000.0, 9_000.0), (1.0, 2.0)] {
                        let b = ground_box(planet.radius, angle, half, low, high);
                        if !planet.hides(&BoundingVolume::Obb(b), eye) {
                            continue;
                        }
                        hidden += 1;
                        let n = 6;
                        for i in 0..=n {
                            for j in 0..=n {
                                for k in 0..=n {
                                    let f = |v: i32| f64::from(v) / f64::from(n) * 2.0 - 1.0;
                                    let p = b.center
                                        + b.half_axes.col(0) * f(i)
                                        + b.half_axes.col(1) * f(j)
                                        + b.half_axes.col(2) * f(k);
                                    if p.length() < planet.radius {
                                        // Inside the planet: hidden by it.
                                        continue;
                                    }
                                    assert_ne!(
                                        segment_meets_sphere(eye, p, planet.center, planet.radius),
                                        Some(false),
                                        "a box {half} m across at {:.1}° from an eye {altitude} m \
                                         up is called hidden, and {p:?} of it is in sight",
                                        angle.to_degrees()
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(
            hidden > 300,
            "only {hidden} boxes were hidden: the test sees little"
        );
    }

    #[test]
    fn an_eye_inside_the_planet_hides_nothing() {
        let planet = earth();
        let eye = DVec3::new(planet.radius * 0.5, 0.0, 0.0);
        for p in sample_points(planet.radius) {
            assert!(!planet.hides(&point_volume(p), eye));
        }
    }

    #[test]
    fn a_box_reports_a_radius_that_contains_its_corners() {
        let b = Obb {
            center: DVec3::new(1.0, 2.0, 3.0),
            half_axes: DMat3::from_diagonal(DVec3::new(2.0, 3.0, 6.0)),
        };
        let (center, radius) = BoundingVolume::Obb(b).bounding_sphere();
        assert_eq!(center, b.center);
        assert!((radius - 7.0).abs() < 1e-9, "{radius}");
    }

    use super::*;
    use glam::dvec3;

    fn unit_obb() -> Obb {
        Obb {
            center: DVec3::ZERO,
            half_axes: DMat3::from_diagonal(dvec3(1.0, 2.0, 3.0)),
        }
    }

    /// The depth range is the box's extent along the axis, wherever across
    /// it the box sits: a box beside the axis is as deep as one on it.
    #[test]
    fn a_volumes_depth_range_is_its_extent_along_the_axis() {
        let eye = dvec3(0.0, 0.0, 10.0);
        let down = dvec3(0.0, 0.0, -1.0);
        assert_eq!(unit_obb().depth_range(eye, down), (7.0, 13.0));
        let aside = Obb {
            center: dvec3(40.0, -7.0, 0.0),
            ..unit_obb()
        };
        assert_eq!(aside.depth_range(eye, down), (7.0, 13.0));
        // Turned: the half-axes' projections add up.
        let turned = Obb {
            center: DVec3::ZERO,
            half_axes: DMat3::from_cols(dvec3(1.0, 0.0, 1.0), DVec3::ZERO, DVec3::ZERO),
        };
        assert_eq!(turned.depth_range(eye, down), (9.0, 11.0));
        let ball = Sphere {
            center: dvec3(3.0, 4.0, 0.0),
            radius: 2.0,
        };
        assert_eq!(ball.depth_range(eye, down), (8.0, 12.0));
    }

    #[test]
    fn obb_distance_inside_is_zero() {
        assert_eq!(unit_obb().distance_to_point(dvec3(0.5, -1.0, 2.0)), 0.0);
    }

    #[test]
    fn obb_distance_outside_face() {
        let d = unit_obb().distance_to_point(dvec3(3.0, 0.0, 0.0));
        assert!((d - 2.0).abs() < 1e-12, "got {d}");
    }

    #[test]
    fn obb_distance_outside_corner() {
        let d = unit_obb().distance_to_point(dvec3(2.0, 3.0, 4.0));
        assert!((d - (3.0f64).sqrt()).abs() < 1e-12, "got {d}");
    }

    #[test]
    fn obb_distance_on_face_is_zero() {
        assert_eq!(unit_obb().distance_to_point(dvec3(1.0, 0.0, 0.0)), 0.0);
    }

    #[test]
    fn rotated_obb_distance() {
        // 45° around Z, half extents (1, 1, 1): the box +X face now points
        // along (1,1)/√2. The point (2, 2, 0) projects onto that axis at
        // 2√2, so the closest point is the face at 1: distance 2√2 − 1.
        let rot = DMat3::from_rotation_z(std::f64::consts::FRAC_PI_4);
        let obb = Obb {
            center: DVec3::ZERO,
            half_axes: rot,
        };
        let d = obb.distance_to_point(dvec3(2.0, 2.0, 0.0));
        let expected = (8.0f64).sqrt() - 1.0;
        assert!((d - expected).abs() < 1e-12, "got {d}, want {expected}");
    }

    #[test]
    fn frustum_sphere_culling() {
        // Camera at origin looking down -Z (right-handed), 90° fov, square.
        let proj = glam::dcamera::rh::proj::directx::perspective(
            std::f64::consts::FRAC_PI_2,
            1.0,
            0.1,
            1e9,
        );
        let view =
            glam::dcamera::rh::view::look_at_mat4(DVec3::ZERO, dvec3(0.0, 0.0, -1.0), DVec3::Y);
        let f = Frustum::from_view_proj(&(proj * view));

        let visible = Sphere {
            center: dvec3(0.0, 0.0, -10.0),
            radius: 1.0,
        };
        let behind = Sphere {
            center: dvec3(0.0, 0.0, 10.0),
            radius: 1.0,
        };
        let far_left = Sphere {
            center: dvec3(-100.0, 0.0, -10.0),
            radius: 1.0,
        };
        let straddles_near = Sphere {
            center: DVec3::ZERO,
            radius: 5.0,
        };
        assert!(f.intersects_sphere(&visible));
        assert!(!f.intersects_sphere(&behind));
        assert!(!f.intersects_sphere(&far_left));
        assert!(f.intersects_sphere(&straddles_near));
    }

    #[test]
    fn frustum_obb_culling() {
        let proj = glam::dcamera::rh::proj::directx::perspective(
            std::f64::consts::FRAC_PI_2,
            1.0,
            0.1,
            1e9,
        );
        let view =
            glam::dcamera::rh::view::look_at_mat4(DVec3::ZERO, dvec3(0.0, 0.0, -1.0), DVec3::Y);
        let f = Frustum::from_view_proj(&(proj * view));

        let visible = Obb {
            center: dvec3(0.0, 0.0, -10.0),
            half_axes: DMat3::IDENTITY,
        };
        let outside = Obb {
            center: dvec3(0.0, 200.0, -10.0),
            half_axes: DMat3::IDENTITY,
        };
        // Large box enclosing the whole camera: must not be culled.
        let enclosing = Obb {
            center: DVec3::ZERO,
            half_axes: DMat3::from_diagonal(dvec3(1e6, 1e6, 1e6)),
        };
        assert!(f.intersects_obb(&visible));
        assert!(!f.intersects_obb(&outside));
        assert!(f.intersects_obb(&enclosing));
    }

    #[test]
    fn a_ray_aimed_at_a_box_hits_it_and_one_aimed_away_misses() {
        let b = Obb {
            center: dvec3(0.0, 0.0, -10.0),
            half_axes: DMat3::IDENTITY,
        };
        assert!(b.hit_by_ray(DVec3::ZERO, dvec3(0.0, 0.0, -1.0)));
        // Same line, opposite way: a ray is a half-line, not a line. This is
        // the case that elected the antipode when the descent ranked tiles by
        // their offset from the view axis.
        assert!(!b.hit_by_ray(DVec3::ZERO, dvec3(0.0, 0.0, 1.0)));
        assert!(!b.hit_by_ray(DVec3::ZERO, dvec3(0.0, 1.0, 0.0)));
    }

    #[test]
    fn a_ray_starting_inside_a_box_hits_it_whichever_way_it_points() {
        let b = unit_obb();
        for direction in [
            dvec3(1.0, 0.0, 0.0),
            dvec3(-1.0, 0.0, 0.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.577, 0.577, 0.577).normalize(),
        ] {
            assert!(b.hit_by_ray(dvec3(0.2, -0.3, 0.1), direction));
        }
    }

    #[test]
    fn a_ray_grazing_past_a_box_corner_misses() {
        let b = Obb {
            center: dvec3(0.0, 0.0, -10.0),
            half_axes: DMat3::IDENTITY,
        };
        // Offset by more than the half-extent on one axis, aimed straight
        // down the other: the slabs never overlap.
        assert!(!b.hit_by_ray(dvec3(1.5, 0.0, 0.0), dvec3(0.0, 0.0, -1.0)));
        assert!(b.hit_by_ray(dvec3(0.5, 0.0, 0.0), dvec3(0.0, 0.0, -1.0)));
    }

    #[test]
    fn a_ray_parallel_to_a_slab_hits_only_from_within_it() {
        let b = Obb {
            center: DVec3::ZERO,
            half_axes: DMat3::from_diagonal(dvec3(1.0, 1.0, 100.0)),
        };
        assert!(b.hit_by_ray(dvec3(0.5, 0.0, -1000.0), dvec3(0.0, 0.0, 1.0)));
        assert!(!b.hit_by_ray(dvec3(2.0, 0.0, -1000.0), dvec3(0.0, 0.0, 1.0)));
    }

    #[test]
    fn a_rotated_box_is_hit_in_its_own_frame() {
        let b = Obb {
            center: dvec3(0.0, 0.0, -10.0),
            half_axes: DMat3::from_rotation_z(std::f64::consts::FRAC_PI_4)
                * DMat3::from_diagonal(dvec3(4.0, 0.5, 1.0)),
        };
        // The long axis now runs diagonally; a point 2.5 up and 2.5 across
        // from the centre is inside it, the same offset the other way is not.
        assert!(b.hit_by_ray(dvec3(2.5, 2.5, 0.0), dvec3(0.0, 0.0, -1.0)));
        assert!(!b.hit_by_ray(dvec3(2.5, -2.5, 0.0), dvec3(0.0, 0.0, -1.0)));
    }

    #[test]
    fn a_ray_and_a_sphere_agree_with_the_closest_approach() {
        let s = Sphere {
            center: dvec3(0.0, 0.0, -10.0),
            radius: 2.0,
        };
        assert!(s.hit_by_ray(DVec3::ZERO, dvec3(0.0, 0.0, -1.0)));
        assert!(!s.hit_by_ray(DVec3::ZERO, dvec3(0.0, 0.0, 1.0)));
        // Closest approach exactly on the surface, and just outside it.
        assert!(s.hit_by_ray(dvec3(1.9, 0.0, 0.0), dvec3(0.0, 0.0, -1.0)));
        assert!(!s.hit_by_ray(dvec3(2.1, 0.0, 0.0), dvec3(0.0, 0.0, -1.0)));
        // Starting inside, aimed outward.
        assert!(s.hit_by_ray(dvec3(0.0, 0.0, -10.5), dvec3(0.0, 0.0, 1.0)));
    }

    #[test]
    fn the_volume_dispatches_the_ray_to_its_shape() {
        let eye = dvec3(0.0, 0.0, 100.0);
        let down = dvec3(0.0, 0.0, -1.0);
        assert!(BoundingVolume::Sphere(Sphere {
            center: DVec3::ZERO,
            radius: 1.0,
        })
        .hit_by_ray(eye, down));
        assert!(BoundingVolume::Obb(unit_obb()).hit_by_ray(eye, down));
        assert!(!BoundingVolume::Obb(unit_obb()).hit_by_ray(eye, -down));
    }
}
