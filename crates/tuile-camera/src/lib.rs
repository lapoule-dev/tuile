// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod forecast;
pub mod inertia;
pub mod optics;
pub mod path;
pub mod predict;

use glam::{DQuat, DVec3};
use std::sync::Arc;
use tuile_core::geo::{ecef_to_geodetic, enu_frame, geodetic_to_ecef, Geodetic, WGS84_A, WGS84_B};
use tuile_core::ground::{lift_above_ground, FlatGround, GroundHeight};
use tuile_core::traversal::ViewState;

/// WGS84 ellipsoid radii (x = y = equatorial, z = polar).
fn radii() -> DVec3 {
    DVec3::new(WGS84_A, WGS84_A, WGS84_B)
}

/// How far below the horizon the flattest view must still aim.
///
/// The floor cannot be a fixed pitch: the horizon sits at a dip angle that
/// grows with altitude — 0.018 rad at 1 km, 0.079 rad at 20 km — so any
/// constant small enough to feel flat near the ground aims at empty sky from
/// altitude. A margin below the dip keeps ground under the screen centre,
/// which a zoom, a drag and north-up have to have something to hold.
const PITCH_BELOW_HORIZON: f64 = 0.02;

/// Steepest the view may get: straight down. Past nadir the camera rolls over
/// and comes back up inverted, which no gesture then undoes.
const MAX_PITCH: f64 = std::f64::consts::FRAC_PI_2;

/// The slant off straight down, as its sine, within which the view direction
/// does not say which way a view faces: the top of the screen does.
///
/// So near the nadir a slant is a hair to some side, and its bearing can be
/// any. Easing leaves such hairs, and so may a pose from a host. Of a level
/// view both say the same at any slant, so the size matters only to a view that
/// is not. Up to 4 000 km high half a degree is more than easing leaves, even
/// after a drag right across the screen in one frame. From higher such a drag
/// can leave more, until the eye has settled.
const NADIR_SLANT: f64 = 0.01;

/// Nearer a pole than this latitude (radians), a zoom from above keeps the
/// picture and not the bearing: an eye that moves sideways there turns against
/// north by several times the angle it moves.
const POLAR_LATITUDE: f64 = 75.0 * std::f64::consts::PI / 180.0;

/// The least pitch (radians) of a view from above, for [`POLAR_LATITUDE`].
const PITCH_FROM_ABOVE: f64 = 60.0 * std::f64::consts::PI / 180.0;

/// The shortest rotation that takes one unit vector to another.
///
/// Unlike glam's, exact for the smallest angles, which add up over a drag.
fn shortest_arc(from: DVec3, to: DVec3) -> DQuat {
    let axis = from.cross(to);
    let q = DQuat::from_xyzw(axis.x, axis.y, axis.z, 1.0 + from.dot(to));
    if q.length_squared() < 1e-24 {
        return DQuat::from_rotation_arc(from, to);
    }
    q.normalize()
}

/// Folds an angle into `[0, 2π)`, so a heading is a bearing and never a
/// negative number a compass would have to interpret.
fn wrap_angle(radians: f64) -> f64 {
    use std::f64::consts::TAU;
    radians.rem_euclid(TAU)
}

/// A sensible vertical field of view for looking at a globe: 35°, radians.
///
/// The apps used 60°, which is a ~24 mm lens. On any ordinary subject that is
/// merely wide; on a *sphere* it is wrong in a way people notice without being
/// able to name, because the horizon's curvature across the frame is a function
/// of the angle subtended, not of the altitude. A 60° frame bends the Earth
/// visibly at heights where the real horizon is nearly flat, and the globe reads
/// as a small ball rather than as a planet.
///
/// 35° vertical is a **38 mm** lens on the 35 mm still frame
/// ([`optics::focal_mm`], and L-1 of `docs/24-camera-lens.md`: a focal
/// length is read against the frame's *height*, because `fovy` is vertical).
/// Its horizontal field is a 57 mm's, which is where this comment's earlier
/// "around a 60 mm" came from — slightly long, which is what aerial and
/// satellite imagery is shot at and therefore what the eye expects of this
/// subject. Nothing about the default moved; only its name is now exact.
///
/// Not free: the imagery detail target goes as `tan(fovy / 2)`, so narrowing the
/// lens asks for **sharper** imagery over a smaller area. Anything that changes
/// this should re-measure with `examples/orbit-probe` rather than assume.
pub const DEFAULT_GLOBE_FOVY: f64 = 35.0 * std::f64::consts::PI / 180.0;

/// The highest a person's gestures take the eye by default, metres above the
/// ellipsoid: twice as far from the Earth's centre as the eye that just fits
/// the whole globe in [`DEFAULT_GLOBE_FOVY`].
///
/// ```text
/// fit      = a / sin(fovy / 2)          the distance at which the globe's limb
///                                       touches the top and bottom of the frame
/// ceiling  = 2 × fit − a                metres above the ellipsoid
///          = 2 × 6 378 137 / sin(17.5°) − 6 378 137 ≈ 36 043 km
/// ```
///
/// From there the globe fills about half the frame's height: the whole
/// planet in view with room around it, and nothing further out is a view of
/// it. That it lands within a few hundred kilometres of the geostationary
/// orbit is a coincidence, and a convenient one to remember.
pub fn default_max_altitude() -> f64 {
    2.0 * WGS84_A / (DEFAULT_GLOBE_FOVY * 0.5).sin() - WGS84_A
}

/// A free camera in ECEF: eye position, view direction and up — the minimal
/// state Cesium's `Camera` carries, enough to build any view.
#[derive(Debug, Clone, Copy)]
pub struct GlobeCamera {
    pub position: DVec3,
    pub direction: DVec3,
    pub up: DVec3,
    pub fovy: f64,
}

impl GlobeCamera {
    /// From an eye looking at a target, with an up hint.
    pub fn look_at(eye: DVec3, target: DVec3, up: DVec3, fovy: f64) -> Self {
        let direction = (target - eye).normalize();
        Self::from_dir(eye, direction, up, fovy)
    }

    fn from_dir(position: DVec3, direction: DVec3, up_hint: DVec3, fovy: f64) -> Self {
        let direction = direction.normalize();
        // Orthonormalize up against direction, falling back if parallel.
        let mut right = direction.cross(up_hint);
        if right.length_squared() < 1e-12 {
            right = direction.cross(DVec3::Z);
            if right.length_squared() < 1e-12 {
                right = direction.cross(DVec3::X);
            }
        }
        let right = right.normalize();
        let up = right.cross(direction).normalize();
        Self {
            position,
            direction,
            up,
            fovy,
        }
    }

    /// A camera over a geodetic point at `alt` meters, `heading` clockwise from
    /// north and `pitch` below the horizon (`PI/2` = straight down), in radians.
    pub fn from_geodetic(
        lat: f64,
        lon: f64,
        alt: f64,
        heading: f64,
        pitch: f64,
        fovy: f64,
    ) -> Self {
        let g = Geodetic {
            lon,
            lat,
            height: 0.0,
        };
        let enu = enu_frame(g);
        let (east, north, up) = (enu.col(0), enu.col(1), enu.col(2));
        let position = geodetic_to_ecef(g) + up * alt;
        // libm's sines and cosines, not the platform's: the same camera, to
        // the bit, on every target. The system libraries differ in the last
        // place for some angles, and a recorded camera path is compared byte
        // for byte.
        let horizontal = north * libm::cos(heading) + east * libm::sin(heading);
        let direction = horizontal * libm::cos(pitch) - up * libm::sin(pitch);
        // Straight down the vertical is no hint of the way up the screen: the
        // heading is all there is to say it.
        let straight_down = pitch > 0.0 && direction.cross(up).length_squared() < 1e-12;
        let hint = if straight_down { horizontal } else { up };
        Self::from_dir(position, direction, hint, fovy)
    }

    /// **L-1** — this camera's focal length, in millimetres on the 35 mm
    /// still frame (`docs/24-camera-lens.md`).
    ///
    /// There is no focal length stored beside `fovy`: a focal length and a
    /// field of view are one quantity in two units, and this is the
    /// conversion. Read it on another frame with
    /// [`crate::optics::focal_mm_of_fovy`].
    pub fn focal_mm(&self) -> f64 {
        crate::optics::focal_mm(self.fovy)
    }

    /// The same camera at `focal_mm` millimetres on the 35 mm still frame:
    /// the pose is untouched, the field of view follows the focal length
    /// (L-1), clamped to [`crate::optics::MIN_FOCAL_MM`] …
    /// [`crate::optics::MAX_FOCAL_MM`].
    ///
    /// Everything downstream — the screen-space error, the frustum, the
    /// projection a renderer draws with — follows from `fovy`, so a focal
    /// change needs nothing else propagated (L-2).
    pub fn with_focal_mm(mut self, focal_mm: f64) -> Self {
        self.fovy = crate::optics::fovy_of_focal_mm(focal_mm, crate::optics::Frame::STILL_35MM);
        self
    }

    pub fn right(&self) -> DVec3 {
        self.direction.cross(self.up).normalize()
    }

    /// The camera's orientation as a rotation.
    ///
    /// Exists so easing can interpolate the basis as one thing. Lerping
    /// `direction` and `up` separately and normalising each does not keep them
    /// perpendicular — the basis skews a little every frame — and the repair for
    /// that skew is what turned the view. Slerping a rotation cannot skew.
    pub fn orientation(&self) -> glam::DQuat {
        let right = self.direction.cross(self.up).normalize_or(DVec3::X);
        let up = right.cross(self.direction).normalize_or(self.up);
        glam::DQuat::from_mat3(&glam::DMat3::from_cols(right, up, -self.direction))
    }

    /// Sets the basis from a rotation, the inverse of [`Self::orientation`].
    pub fn set_orientation(&mut self, q: glam::DQuat) {
        let m = glam::DMat3::from_quat(q);
        self.direction = -m.col(2);
        self.up = m.col(1);
    }

    /// Undoes any twist a move of the eye introduced, restoring a heading the
    /// caller read before moving.
    ///
    /// Moving over a sphere changes which way north is. A gesture that
    /// translates the eye and leaves `direction` and `up` alone therefore *does*
    /// turn the view relative to the ground, however untouched the vectors look.
    /// At the nadir it is at its worst, because there the heading is carried by
    /// `up` alone: twelve zooms toward a corner swung it 46°, which is the globe
    /// spinning under the hand.
    ///
    /// A pure yaw about the local vertical is the whole correction, and the
    /// restraint matters. It leaves the position untouched and the pitch
    /// untouched — rotating about the vertical cannot change the angle to it —
    /// so it cannot feed back into where the next zoom picks. Rebuilding the
    /// basis outright from the heading and pitch also stops the spin, and walked
    /// the eye twenty-one kilometres across France over one zoom out and back,
    /// because each restated direction moved the picked point that the next step
    /// aimed at.
    pub fn hold_heading(&mut self, wanted: f64) {
        use std::f64::consts::{PI, TAU};
        let drift = {
            let d = wrap_angle(self.heading() - wanted);
            if d > PI {
                d - TAU
            } else {
                d
            }
        };
        if drift.abs() < 1e-12 {
            return;
        }
        // Heading runs clockwise from north seen from above, and the vertical
        // points away from the planet, so a positive rotation about it unwinds a
        // positive drift.
        let unwind = DQuat::from_axis_angle(self.up_axis(), drift);
        self.direction = (unwind * self.direction).normalize_or(self.direction);
        self.up = (unwind * self.up).normalize_or(self.up);
    }

    /// Removes any roll about the view direction, measuring against the local
    /// geodetic vertical. Heading and pitch are untouched — only the horizon is
    /// put back level.
    ///
    /// # Why this has to be called rather than maintained
    ///
    /// Two things break the basis, and both are ordinary use rather than bugs
    /// in the gestures themselves:
    ///
    /// - **Moving the eye without rotating the basis.** [`zoom`](CameraController::zoom)
    ///   translates toward a picked point; the geodetic vertical at the new
    ///   position is a different direction, but `up` still describes the old
    ///   one. Zoom into a corner of the screen and back out, and the horizon
    ///   stays tilted — the reported symptom.
    /// - **Easing.** Interpolating `direction` and `up` separately and
    ///   normalising each does not preserve their perpendicularity, so the
    ///   basis skews a little on every eased frame and never recovers.
    ///
    /// # At the nadir there is nothing to level
    ///
    /// Looking straight down, the view direction is parallel to the vertical and
    /// roll about it is undefined, so the cross product below vanishes and this
    /// leaves the basis alone. A hair beside it (`NADIR_SLANT`) roll is
    /// heading, and turning `up` to where the hair points would spin the map: it
    /// is the hair that is turned, to where `up` points.
    ///
    /// It once carried a dead zone and a fade around that point, to stop a
    /// near-degenerate cross product from swinging the view. That was the wrong
    /// repair and it was worse than the disease: blending between the current
    /// `up` and the levelled one *is itself a rotation*, and the fade band sat
    /// at three to nine degrees off the nadir — exactly where the pitch drifts
    /// as a zoom walks the eye. Crossing it turned the map. What the guard was
    /// really protecting against was an unpinned heading, and
    /// [`hold_heading`](Self::hold_heading) pins it now, at the nadir included.
    pub fn level(&mut self) {
        let vertical = self.up_axis();
        let mut right = self.direction.cross(vertical);
        if right.length_squared() < 1e-12 {
            return;
        }
        if self.is_nadir() {
            let ahead = (self.up - vertical * self.up.dot(vertical)).normalize_or_zero();
            self.direction =
                (vertical * self.direction.dot(vertical) + ahead * right.length()).normalize();
            right = self.direction.cross(vertical);
        }
        self.up = right
            .normalize()
            .cross(self.direction)
            .normalize_or(self.up);
    }

    /// Geodetic height of the eye above the ellipsoid (meters).
    pub fn altitude(&self) -> f64 {
        ecef_to_geodetic(self.position).height
    }

    /// Compass heading of the view, radians clockwise from north, in `[0, 2π)`.
    ///
    /// Read from the local east-north-up frame under the eye, so it is the
    /// heading a compass held at that point would show — the inverse of what
    /// [`Self::from_geodetic`] takes. Within `NADIR_SLANT` of straight down it
    /// is where the top of the screen points.
    pub fn heading(&self) -> f64 {
        let (east, north, _) = self.local_frame();
        let flat = self.direction - self.up_axis() * self.direction.dot(self.up_axis());
        if self.is_nadir() || flat.length_squared() < 1e-18 {
            // Looking straight down or up: the heading is whatever the camera's
            // own up says, since the view direction has stopped choosing one.
            let up_flat = self.up - self.up_axis() * self.up.dot(self.up_axis());
            return wrap_angle(up_flat.dot(east).atan2(up_flat.dot(north)));
        }
        wrap_angle(flat.dot(east).atan2(flat.dot(north)))
    }

    /// Whether the view is straight down, but for a hair.
    fn is_nadir(&self) -> bool {
        let vertical = self.up_axis();
        self.direction.dot(vertical) < 0.0 && self.direction.cross(vertical).length() < NADIR_SLANT
    }

    /// Pitch of the view below **horizontal**, radians: `0` looks level,
    /// `π/2` straight down. Negative looks up into the sky.
    pub fn pitch(&self) -> f64 {
        (-self.direction.dot(self.up_axis()))
            .clamp(-1.0, 1.0)
            .asin()
    }

    /// Roll about the view direction, radians in `(-π, π]`: `0` keeps the
    /// horizon level, positive turns the camera's up to its right (the view
    /// turned clockwise as seen from behind the eye). Measured against the
    /// local geodetic vertical, as [`Self::level`] removes it; `0` at the
    /// nadir and the zenith, where roll is heading.
    pub fn roll(&self) -> f64 {
        let right = self.direction.cross(self.up_axis());
        if self.is_nadir() || right.length_squared() < 1e-12 {
            return 0.0;
        }
        let right = right.normalize();
        let level_up = right.cross(self.direction).normalize();
        self.up.dot(right).atan2(self.up.dot(level_up))
    }

    /// Where the view's frustum meets the ground, as `(longitude, latitude)`
    /// in radians: the eight points around the frame (corners and edge
    /// middles, from bottom left, clockwise), for a frame `aspect` wide
    /// (width over height). A ray that misses the ellipsoid lands on the
    /// horizon, the nearest point of its line to the globe. For a map
    /// drawing the view's footprint, never for a decision.
    pub fn ground_footprint(&self, aspect: f64) -> Vec<(f64, f64)> {
        let half_h = (self.fovy * 0.5).tan();
        let half_w = half_h * aspect;
        let right = self.direction.cross(self.up).normalize_or_zero();
        // The ellipsoid as a unit sphere.
        let k = DVec3::new(1.0 / WGS84_A, 1.0 / WGS84_A, 1.0 / WGS84_B);
        let o = self.position * k;
        [
            (-1.0, -1.0),
            (0.0, -1.0),
            (1.0, -1.0),
            (1.0, 0.0),
            (1.0, 1.0),
            (0.0, 1.0),
            (-1.0, 1.0),
            (-1.0, 0.0),
        ]
        .into_iter()
        .map(|(sx, sy)| {
            let d =
                (self.direction + right * (sx * half_w) + self.up * (sy * half_h)).normalize() * k;
            let (a, b, c) = (d.length_squared(), o.dot(d), o.length_squared() - 1.0);
            let disc = b * b - a * c;
            let t = if disc >= 0.0 && (-b - disc.sqrt()) / a > 0.0 {
                (-b - disc.sqrt()) / a
            } else {
                (-b / a).max(0.0)
            };
            let hit = (o + d * t).normalize() / k;
            let g = ecef_to_geodetic(hit);
            (g.lon, g.lat)
        })
        .collect()
    }

    /// The eye's geodetic position: longitude and latitude in radians,
    /// height above the ellipsoid in metres.
    pub fn geodetic(&self) -> Geodetic {
        ecef_to_geodetic(self.position)
    }

    /// How far the view is outside the usable pitch band, in radians; `0` when
    /// it is inside. Aiming above the horizon and diving past nadir are both
    /// violations, and both are measured the same way so a gesture can be told
    /// to reduce whichever it has.
    pub fn pitch_violation(&self) -> f64 {
        let pitch = self.pitch();
        let floor = self.horizon_dip() + PITCH_BELOW_HORIZON;
        if pitch < floor {
            floor - pitch
        } else if pitch > MAX_PITCH {
            pitch - MAX_PITCH
        } else {
            0.0
        }
    }

    /// Angle below horizontal at which the horizon lies, for this altitude.
    ///
    /// Level is not the horizon: from 20 km the ground curves away and the
    /// skyline sits a full 0.08 rad down. A view aimed flatter than this has
    /// only sky at its centre — and nothing there for a gesture to hold on to.
    pub fn horizon_dip(&self) -> f64 {
        let altitude = self.altitude().max(0.0);
        (WGS84_A / (WGS84_A + altitude)).clamp(-1.0, 1.0).acos()
    }

    /// The geodetic up at the eye — the local vertical, not the camera's `up`.
    fn up_axis(&self) -> DVec3 {
        self.local_frame().2
    }

    /// East, north, up at the eye's ground point.
    fn local_frame(&self) -> (DVec3, DVec3, DVec3) {
        let f = enu_frame(ecef_to_geodetic(self.position));
        (f.col(0), f.col(1), f.col(2))
    }

    /// The view for the SSE traversal (ECEF f64).
    pub fn view_state(&self, viewport: glam::DVec2) -> ViewState {
        ViewState::perspective(self.position, self.direction, self.up, viewport, self.fovy)
    }

    /// **L-8** — the same view through a stated lens: the mapping decides
    /// whether the field is a frustum or a cone
    /// (`docs/24-camera-lens.md` §4).
    ///
    /// The optics are a *parameter* and not a field of the camera, for the
    /// same reason the focal length is not one (L-1): a camera that says
    /// nothing has said `Optics::default()`, and
    /// `view_state_through(v, Optics::default())` is
    /// [`GlobeCamera::view_state`] bit for bit — asserted by test, because
    /// it is the one thing a lens change must keep (L-4).
    ///
    /// A fisheye's field of view is the *lens's*, not the camera's `fovy`:
    /// the two are different quantities the moment the mapping is not a
    /// plane, and only the rectilinear arm reads `fovy`.
    pub fn view_state_through(
        &self,
        viewport: glam::DVec2,
        optics: crate::optics::Optics,
    ) -> ViewState {
        match optics.projection.for_selection(viewport, self.fovy) {
            tuile_core::traversal::Projection::Rectilinear => self.view_state(viewport),
            tuile_core::traversal::Projection::Radial {
                half_angle_rad,
                focal_px_per_rad,
            } => ViewState::radial(
                self.position,
                self.direction,
                self.up,
                viewport,
                half_angle_rad,
                focal_px_per_rad,
            ),
        }
    }

    /// The f32 view-projection for a renderer, rebased onto `render_origin`
    /// (anti-jitter). Near/far are derived from altitude and the horizon
    /// distance so depth precision holds from orbit to street level.
    ///
    /// Measures clearance from the **ellipsoid**, which is only the same thing
    /// as clearance from the scene over water. Where terrain rises, prefer
    /// [`CameraController::view_proj`], which knows how far the ground actually
    /// is.
    pub fn view_proj(&self, render_origin: DVec3, aspect: f32) -> [f32; 16] {
        self.view_proj_with_clearance(render_origin, aspect, self.altitude())
    }

    /// As [`Self::view_proj`], with the distance to the nearest thing worth
    /// drawing given explicitly.
    ///
    /// The near plane is a fraction of `clearance`, so anything closer than
    /// that fraction is clipped away. Deriving it from ellipsoid altitude is
    /// what put a black wedge through mountains: an eye 150 m above a 3000 m
    /// summit is 3150 m above the ellipsoid, and a near plane sized for *that*
    /// slices 800 m into the peak in front of it. Pass the height above the
    /// **ground** and the plane sits where the geometry does.
    pub fn view_proj_with_clearance(
        &self,
        render_origin: DVec3,
        aspect: f32,
        clearance: f64,
    ) -> [f32; 16] {
        self.clip_planes(clearance);
        self.projection(render_origin, aspect, clearance)
    }

    /// The near and far planes this view would use, in metres.
    ///
    /// Exposed because a clip plane is invisible until it is wrong, and then it
    /// is indistinguishable from missing geometry: ground beyond `far` is not
    /// drawn dark, it is not drawn at all, and the result is a black region that
    /// looks exactly like a tile that never arrived. A reader watching these two
    /// numbers against the altitude can tell the two apart in one glance.
    pub fn clip_planes(&self, clearance: f64) -> (f32, f32) {
        let altitude = self.altitude().max(1.0);
        let horizon = (altitude * (2.0 * WGS84_A + altitude)).sqrt();
        let near = (clearance.max(1.0) * 0.25).max(1.0) as f32;
        let far = (horizon * 1.5 + 10_000.0) as f32;
        (near, far)
    }

    /// The world-to-camera matrix alone, about `render_origin`, in the
    /// same right-handed convention the projection uses: the camera looks
    /// down its own −z.
    ///
    /// Exposed because the view uniform carries only the product of this
    /// and the projection, and a consumer that needs the *depth* of a point
    /// in camera space — the Jacobian a gaussian splat is projected by —
    /// cannot recover it from the product.
    pub fn view_matrix(&self, render_origin: DVec3) -> [f32; 16] {
        let eye = (self.position - render_origin).as_vec3();
        let target = (self.position + self.direction - render_origin).as_vec3();
        glam::camera::rh::view::look_at_mat4(eye, target, self.up.as_vec3()).to_cols_array()
    }

    fn projection(&self, render_origin: DVec3, aspect: f32, clearance: f64) -> [f32; 16] {
        let eye = (self.position - render_origin).as_vec3();
        let target = (self.position + self.direction - render_origin).as_vec3();
        let view = glam::camera::rh::view::look_at_mat4(eye, target, self.up.as_vec3());
        // Far still comes from the ellipsoid: it is the horizon, which is set
        // by how high the eye is over the globe, not by what is underfoot.
        let (near, far) = self.clip_planes(clearance);
        let proj = glam::camera::rh::proj::directx::perspective(
            self.fovy as f32,
            aspect.max(1e-3),
            near,
            far,
        );
        (proj * view).to_cols_array()
    }
}

/// Maps pixel-space gestures onto a [`GlobeCamera`]. Façade-agnostic: feed it
/// cursor pixels + the viewport, read the camera back.
#[derive(Clone)]
pub struct CameraController {
    pub camera: GlobeCamera,
    /// Closest the eye may get to the surface (metres) — never zooms through.
    ///
    /// Measured from the **ground** when a [`GroundHeight`] is set, and from the
    /// ellipsoid otherwise. The difference is the whole point: a floor measured
    /// from the ellipsoid puts the eye kilometres inside anything mountainous.
    pub min_altitude: f64,
    /// Farthest the eye may get from the surface (metres above the
    /// ellipsoid): [`default_max_altitude`] unless said otherwise. The
    /// floor wins where the two cross.
    ///
    /// Every way in but [`Self::drive`] is held under it, silently, as the
    /// floor holds from below: gestures through [`Self::update`], a place
    /// through [`Self::jump_to`] and a new controller through
    /// [`Self::with_max_altitude`]. A zoom out slows as it comes near it
    /// rather than stopping against it.
    pub max_altitude: f64,
    /// Eased toward by [`Self::update`] for smooth motion (optional).
    target: GlobeCamera,
    /// The surface to stay above. `None` clamps against the ellipsoid alone.
    ground: Option<Arc<dyn GroundHeight>>,
    /// A host is driving the camera, so [`Self::update`] neither eases nor
    /// clamps.
    ///
    /// Remembered rather than applied once, because the clamp is not applied
    /// where the camera is set — it is applied in `update`, every frame, to
    /// the *target*. A `drive` that only assigned both would be lifted off
    /// its pose by the very next frame, which is a bug a caller cannot see
    /// and cannot work around.
    driven: bool,
    /// The height above the ellipsoid the target was put at before the
    /// floor lifted it, while it is lifted: where it goes back down to as the
    /// floor comes down. At the start the relief known is a coarse tile's
    /// highest peak, kilometres over the plain the eye was put above.
    /// Forgotten once the eye is back there, and by a gesture that asks for
    /// another height (a zoom).
    lifted_from: Option<f64>,
    /// A gesture's momentum: the coast after a hand lets go
    /// ([`inertia`]).
    pub inertia: inertia::Inertia,
}

/// The terrain where it has an opinion, sea level where it does not.
///
/// Always answers, so a camera is clamped even over unstreamed ocean — but the
/// distinction the [`GroundHeight`] contract draws is preserved underneath:
/// only the camera decides that "unknown" means "assume the ellipsoid", and
/// only because refusing to clamp at all would be worse.
struct OrEllipsoid<'a>(Option<&'a dyn GroundHeight>);

impl GroundHeight for OrEllipsoid<'_> {
    fn height_at(&self, lon: f64, lat: f64) -> Option<f64> {
        Some(
            self.0
                .and_then(|ground| ground.height_at(lon, lat))
                .unwrap_or(FlatGround::default().0),
        )
    }
}

impl std::fmt::Debug for CameraController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CameraController")
            .field("camera", &self.camera)
            .field("min_altitude", &self.min_altitude)
            .field("max_altitude", &self.max_altitude)
            .field("target", &self.target)
            .field("ground", &self.ground.is_some())
            .finish()
    }
}

impl CameraController {
    pub fn new(camera: GlobeCamera) -> Self {
        Self {
            camera,
            // A metre. Low enough to stand on the ground rather than hover over
            // it; above zero because the clamp is against *sampled* relief, and
            // a floor of zero would let the eye sink through a summit the
            // moment a finer tile raised it.
            min_altitude: 1.0,
            max_altitude: default_max_altitude(),
            target: camera,
            ground: None,
            driven: false,
            lifted_from: None,
            inertia: inertia::Inertia::default(),
        }
    }

    /// Clamps against terrain relief instead of the bare ellipsoid.
    ///
    /// The surface is read live, so it sharpens as the globe streams: pass the
    /// same shared handle the terrain loader writes into.
    /// The relief this controller was given, if any.
    ///
    /// Exposed so a renderer can sample the same surface the camera stands on.
    /// Two samplers would be two answers to "how high is the ground here", and
    /// a stand-in surface built from one while the camera flies over the other
    /// is a stand-in that floats or sinks.
    pub fn ground(&self) -> Option<&Arc<dyn GroundHeight>> {
        self.ground.as_ref()
    }

    pub fn with_ground(mut self, ground: Arc<dyn GroundHeight>) -> Self {
        self.ground = Some(ground);
        self
    }

    /// Raises a position to the floor if it has sunk below it.
    ///
    /// With terrain, the floor is the ground plus [`Self::min_altitude`]; where
    /// terrain has not streamed in, and with no ground at all, it falls back to
    /// the ellipsoid — the old behaviour, and the best available answer when
    /// there is nothing to say about the relief.
    fn lifted(&self, position: DVec3) -> DVec3 {
        lift_above_ground(position, &self.surface(), self.min_altitude)
    }

    /// The highest the eye may be, metres above the ellipsoid: the ceiling,
    /// unless the floor stands above it.
    fn ceiling(&self) -> f64 {
        self.max_altitude.max(self.min_altitude)
    }

    /// Lowers a position to the ceiling if it has risen above it, straight
    /// down: the same point of the globe under it, nearer.
    fn lowered(&self, position: DVec3) -> DVec3 {
        let g = ecef_to_geodetic(position);
        let ceiling = self.ceiling();
        if g.height <= ceiling {
            return position;
        }
        geodetic_to_ecef(Geodetic {
            height: ceiling,
            ..g
        })
    }

    /// The target held within both bounds — the floor last: where they
    /// cross, the ground wins — and, while the floor holds it
    /// above where it was put, brought back down toward there as the floor
    /// comes down: see [`Self::lifted_from`].
    fn bound_the_target(&mut self) {
        let mut position = self.lowered(self.target.position);
        let g = ecef_to_geodetic(position);
        if let Some(asked) = self.lifted_from {
            if g.height > asked {
                position = geodetic_to_ecef(Geodetic { height: asked, ..g });
            }
        }
        let asked = ecef_to_geodetic(position).height;
        let held = self.lifted(position);
        let lifted = ecef_to_geodetic(held).height - asked;
        self.lifted_from = if lifted > 1e-3 {
            Some(self.lifted_from.unwrap_or(asked))
        } else {
            None
        };
        self.target.position = held;
    }

    /// The surface point [`Self::orbit_heading`] turns about: what the screen
    /// centre looks at, or the ground directly below when it looks at sky.
    fn center_of_interest(&self, viewport: (f64, f64)) -> DVec3 {
        self.pick((viewport.0 * 0.5, viewport.1 * 0.5), viewport)
            .unwrap_or_else(|| self.target.position.normalize() * WGS84_A)
    }

    /// The terrain where it is known, the ellipsoid everywhere else.
    fn surface(&self) -> OrEllipsoid<'_> {
        OrEllipsoid(self.ground.as_deref())
    }

    /// How far the eye stands above the ground beneath it, in metres.
    ///
    /// Over water this is the ellipsoid altitude; over land it is what is left
    /// after the relief. The two diverge by kilometres in mountains, which is
    /// exactly where the difference matters.
    pub fn height_above_ground(&self) -> f64 {
        let g = ecef_to_geodetic(self.camera.position);
        let ground = self.surface().height_at(g.lon, g.lat).unwrap_or(0.0);
        g.height - ground
    }

    /// The view-projection for a renderer, with the near plane placed against
    /// the **ground** rather than the ellipsoid.
    ///
    /// Prefer this to [`GlobeCamera::view_proj`] whenever there is terrain: it
    /// is what keeps a near plane sized for a 3000 m altitude from slicing
    /// through the summit the eye is hovering 150 m above.
    pub fn view_proj(&self, render_origin: DVec3, aspect: f32) -> [f32; 16] {
        self.camera
            .view_proj_with_clearance(render_origin, aspect, self.height_above_ground())
    }

    pub fn with_min_altitude(mut self, m: f64) -> Self {
        self.min_altitude = m;
        self
    }

    /// Sets [`Self::max_altitude`] and holds the eye under it at once — the
    /// camera and the gesture target both, so a controller made over a view
    /// above the ceiling opens at the ceiling rather than sinking to it.
    /// A value that is not a positive number leaves the ceiling as it was.
    pub fn with_max_altitude(mut self, m: f64) -> Self {
        self.set_max_altitude(m);
        self
    }

    /// [`Self::with_max_altitude`], on a controller in use: what a host
    /// changes between two frames.
    pub fn set_max_altitude(&mut self, m: f64) {
        if !(m.is_finite() && m > 0.0) {
            return;
        }
        self.max_altitude = m;
        if !self.driven {
            self.camera.position = self.lowered(self.camera.position);
            self.target.position = self.lowered(self.target.position);
        }
    }

    /// Trims a zoom's climb so that the eye comes up to the ceiling ever more
    /// slowly and never reaches past it: of the room left under the ceiling,
    /// a step that would climb `c` climbs `room × (1 − e^(−c / room))`. Far
    /// below the ceiling that is the step itself; near it, a shrinking share
    /// of what is left — no wall to stop against, and nothing to bounce off.
    fn short_of_the_ceiling(&self, candidate: DVec3) -> DVec3 {
        let from = self.target.position;
        let h0 = ecef_to_geodetic(from).height;
        let climb = ecef_to_geodetic(candidate).height - h0;
        if climb <= 0.0 {
            return candidate;
        }
        let room = self.ceiling() - h0;
        if room <= 0.0 {
            return from;
        }
        let allowed = room * (1.0 - (-climb / room).exp());
        from + (candidate - from) * (allowed / climb)
    }

    /// The world ray (origin, normalized direction) through a screen pixel
    /// (top-left origin), for the *current* camera.
    pub fn ray(&self, px: (f64, f64), viewport: (f64, f64)) -> (DVec3, DVec3) {
        let cam = &self.target;
        let aspect = viewport.0 / viewport.1.max(1.0);
        let tan_y = (cam.fovy * 0.5).tan();
        let tan_x = tan_y * aspect;
        // NDC in [-1,1], y up.
        let ndc_x = 2.0 * px.0 / viewport.0 - 1.0;
        let ndc_y = 1.0 - 2.0 * px.1 / viewport.1;
        let right = cam.right();
        let dir = (cam.direction + right * (ndc_x * tan_x) + cam.up * (ndc_y * tan_y)).normalize();
        (cam.position, dir)
    }

    /// The ECEF point where the pixel's ray meets the ellipsoid, if any.
    pub fn pick(&self, px: (f64, f64), viewport: (f64, f64)) -> Option<DVec3> {
        let (o, d) = self.ray(px, viewport);
        ray_ellipsoid(o, d)
    }

    /// Drag the globe: the surface point under `start` follows the cursor to
    /// `end` — Cesium's `pan3D` core (pick both, rotate about the geocenter).
    pub fn drag(&mut self, start: (f64, f64), end: (f64, f64), viewport: (f64, f64)) {
        let (Some(p0), Some(p1)) = (self.pick(start, viewport), self.pick(end, viewport)) else {
            return;
        };
        let a = p1.normalize();
        let b = p0.normalize();
        let axis = a.cross(b);
        let len = axis.length();
        if len < 1e-12 {
            return;
        }
        // Rotate the camera by the rotation taking p1 → p0: the end-cursor ray,
        // which currently hits p1, then hits p0 instead.
        let angle = a.dot(b).clamp(-1.0, 1.0).acos();
        self.inertia.viewport = viewport;
        self.inertia.stroke(inertia::Rates {
            spin: axis / len * angle,
            ..inertia::Rates::default()
        });
        self.spin(axis / len * angle);
    }

    /// Turns the globe under the eye by `scaled_axis` (an axis scaled by
    /// the angle, radians) about its centre: a drag's rotation.
    ///
    /// The view keeps its pitch and its roll. On an ellipsoid the vertical at
    /// the eye does not turn by just the angle the eye does, so the view is
    /// turned by what is left over too. Without that a view straight down comes
    /// out of a pan slanted to one side.
    fn spin(&mut self, scaled_axis: DVec3) {
        if scaled_axis.length_squared() < 1e-30 {
            return;
        }
        let q = DQuat::from_scaled_axis(scaled_axis);
        let c = &mut self.target;
        let carried = q * c.up_axis();
        c.position = q * c.position;
        let q = shortest_arc(carried, c.up_axis()) * q;
        c.direction = (q * c.direction).normalize();
        c.up = (q * c.up).normalize();
    }

    /// Zoom toward the point under `cursor`, scaling altitude (gentle near the
    /// ground), clamped above the surface. `delta` > 0 zooms in.
    pub fn zoom(&mut self, delta: f64, cursor: (f64, f64), viewport: (f64, f64)) {
        self.inertia.viewport = viewport;
        self.inertia.stroke(inertia::Rates {
            zoom: delta,
            ..inertia::Rates::default()
        });
        // Read the heading before the eye moves, so it can be restated after
        // — zooming must not turn the map.
        let before = self.target;
        let toward = self
            .pick(cursor, viewport)
            .unwrap_or_else(|| self.target.position.normalize() * WGS84_A);
        let factor = (-delta * 0.15).exp();
        let candidate = toward + (self.target.position - toward) * factor;
        // Always allow zooming out; zooming in stops at the floor rather than
        // being refused, so the gesture still travels as far as it legally can
        // instead of dying the moment the next step would clip.
        // A zoom is meant to change how far away the ground is, and only
        // incidentally which ground. Toward an off-centre cursor it does both,
        // and at altitude the second overwhelms the first: from 40 000 km the
        // picked point is most of a hemisphere away, so one wheel step moved the
        // eye 360 km sideways against 145 km of descent. Repeat that and the
        // camera crosses the Pacific — which is not felt as travel, because the
        // compass bearing swings as the local frame turns underneath, and what
        // it looks like is the map spinning. It was reported as exactly that.
        //
        // So the sideways part is capped against the part that is doing the
        // actual zooming. Near the ground the ratio sits around a fifth and
        // nothing is touched, which is the point: zoom-to-cursor keeps working
        // where it is useful and stops being a catapult where it is not.
        let candidate = self.bound_the_sideways_travel(candidate);
        // A height the person asked for: whatever the floor held up before
        // is theirs no longer.
        self.lifted_from = None;
        self.target.position = if factor >= 1.0 {
            self.short_of_the_ceiling(candidate)
        } else {
            self.lifted(candidate)
        };
        // Zooming toward an off-centre point walks the eye across the globe, so
        // the local vertical at the end is not the one the basis was built
        // against. Carry the orientation along rather than leaving it behind.
        // Zooming toward an off-centre point walks the eye across the globe, so
        // the basis it was built against no longer describes the vertical here.
        // Two separate consequences, and they need separate answers: the view
        // has been twisted relative to the ground, and it has been rolled.
        self.target.hold_heading(self.heading_since(&before));
        self.target.level();
    }

    /// The heading at which the target, its eye just moved by a zoom, shows the
    /// ground turned as `before` did: the same bearing, or near a pole, where
    /// the bearing of one direction differs from place to place, that direction
    /// carried along the surface.
    fn heading_since(&self, before: &GlobeCamera) -> f64 {
        let heading = before.heading();
        let nearest_pole = |c: &GlobeCamera| c.geodetic().lat.abs();
        let polar = nearest_pole(before).max(nearest_pole(&self.target)) > POLAR_LATITUDE;
        if !polar || before.pitch() < PITCH_FROM_ABOVE {
            return heading;
        }
        let (east, north, vertical) = before.local_frame();
        let ahead = north * heading.cos() + east * heading.sin();
        let (east, north, here) = self.target.local_frame();
        let ahead = shortest_arc(vertical, here) * ahead;
        wrap_angle(ahead.dot(east).atan2(ahead.dot(north)))
    }

    /// Trims a zoom's sideways travel to the size of its up-and-down travel.
    ///
    /// Splits the step into the part along the local vertical — the zoom proper
    /// — and the part across it, and shortens the second so it never exceeds the
    /// first. A step that is genuinely mostly vertical passes through unchanged.
    fn bound_the_sideways_travel(&self, candidate: DVec3) -> DVec3 {
        /// How far a zoom may carry the eye sideways, as a multiple of how far
        /// it carries it up or down. One, because beyond that a zoom is mostly
        /// a journey, and a journey is what dragging is for.
        const MOST_SIDEWAYS: f64 = 1.0;

        let from = self.target.position;
        let step = candidate - from;
        let vertical = from.normalize_or_zero();
        if vertical == DVec3::ZERO {
            return candidate;
        }
        let climb = step.dot(vertical);
        let sideways = step - vertical * climb;
        let allowed = climb.abs() * MOST_SIDEWAYS;
        let travelled = sideways.length();
        if travelled <= allowed || travelled < 1e-9 {
            return candidate;
        }
        from + vertical * climb + sideways * (allowed / travelled)
    }

    /// Tilt the view (angle from nadir toward the horizon) about the eye: the
    /// eye stays, the look turns up or down. `delta` radians, + tilts up.
    ///
    /// The centre of the view stays within the usable band of pitch, from
    /// just below the horizon to straight down ([`GlobeCamera::pitch_violation`]);
    /// the sky shows above it only as far as the field of view reaches.
    pub fn tilt(&mut self, delta: f64, viewport: (f64, f64)) {
        let q = DQuat::from_axis_angle(self.target.right(), delta);
        let mut tilted = self.target;
        tilted.direction = (q * tilted.direction).normalize();
        tilted.up = (q * tilted.up).normalize();

        // Past nadir the pitch reads as an ordinary one again, on a view hung
        // upside down: demanding that up still points away from the planet is
        // what pins the horizon down.
        if tilted.up.dot(tilted.up_axis()) <= 0.0 {
            return;
        }
        // Never make it worse — but always allow making it better. Refusing
        // every step that does not already land inside the band would strand a
        // camera that starts outside it: small steps never reach the floor in
        // one go, and the gesture that would recover is the one being refused.
        let after = tilted.pitch_violation();
        if after > 0.0 && after >= self.target.pitch_violation() {
            return;
        }
        self.target = tilted;
        self.inertia.viewport = viewport;
        self.inertia.stroke(inertia::Rates {
            tilt: delta,
            ..inertia::Rates::default()
        });
    }

    /// Turn the heading about the eye: the eye stays, the look swings around
    /// the vertical there. `delta` radians, + turns left (the compass bearing
    /// decreases). Pitch and roll are unchanged.
    pub fn rotate_heading(&mut self, delta: f64, viewport: (f64, f64)) {
        let q = DQuat::from_axis_angle(self.target.up_axis(), delta);
        let c = &mut self.target;
        c.direction = (q * c.direction).normalize();
        c.up = (q * c.up).normalize();
        self.inertia.viewport = viewport;
        self.inertia.stroke(inertia::Rates {
            heading: delta,
            ..inertia::Rates::default()
        });
    }

    /// Turn the heading about the ground point at the screen centre: the
    /// picture pivots around that point and the eye travels around it. What
    /// north-up does; not a hand's gesture, so it leaves no momentum.
    /// `delta` radians, in the sense of [`Self::rotate_heading`].
    pub fn orbit_heading(&mut self, delta: f64, viewport: (f64, f64)) {
        let center = self.center_of_interest(viewport);
        let axis = enu_frame(ecef_to_geodetic(center)).col(2);
        let q = DQuat::from_axis_angle(axis, delta);
        let c = &mut self.target;
        c.position = center + q * (c.position - center);
        c.direction = (q * c.direction).normalize();
        c.up = (q * c.up).normalize();
    }

    /// A hand is on the globe: any coast stops, and the gestures from now
    /// on are its stroke ([`inertia`]).
    pub fn press(&mut self) {
        self.inertia.press();
    }

    /// The hand let go: the camera coasts on the rate it was moving at.
    pub fn let_go(&mut self) {
        self.inertia.let_go();
    }

    /// Whether the camera is coasting after a fling.
    pub fn is_coasting(&self) -> bool {
        self.inertia.is_coasting()
    }

    /// Where the camera will be `seconds` from now if no hand touches it:
    /// the controller itself run forward on a copy, frame by frame at
    /// `frame_s`, coast, ease, floor and all — what it will actually draw,
    /// not an extrapolation of it.
    pub fn coast_ahead(&self, seconds: f64, frame_s: f64) -> GlobeCamera {
        self.coast_path(&[seconds], frame_s)[0]
    }

    /// [`Self::coast_ahead`] at each of `seconds` (in increasing order), in
    /// one run of the copy.
    pub fn coast_path(&self, seconds: &[f64], frame_s: f64) -> Vec<GlobeCamera> {
        let mut ahead = self.clone();
        let frame_s = frame_s.max(1e-3);
        let mut at = 0.0;
        let mut out = Vec::with_capacity(seconds.len());
        // Whole frames of `frame_s`, as the controller will be advanced:
        // a horizon is rounded to the frame it falls on.
        for &s in seconds {
            let frames = ((s - at) / frame_s).round().max(0.0) as u64;
            for _ in 0..frames {
                ahead.advance(frame_s);
            }
            at += frames as f64 * frame_s;
            out.push(ahead.camera);
        }
        out
    }

    /// Applies one frame of the coast.
    fn coast(&mut self, dt: f64) {
        let Some(step) = self.inertia.frame(dt) else {
            return;
        };
        let viewport = self.inertia.viewport;
        // Applied through the gestures themselves, so a coast is what the
        // same hand would have done; what they stroke is let go of below.
        self.spin(step.spin);
        if step.heading != 0.0 {
            self.rotate_heading(step.heading, viewport);
        }
        if step.tilt != 0.0 {
            self.tilt(step.tilt, viewport);
        }
        if step.zoom != 0.0 {
            self.zoom(step.zoom, (viewport.0 * 0.5, viewport.1 * 0.5), viewport);
        }
        // The coast's own steps are not a hand's.
        let _ = self.inertia.frame(0.0);
    }

    /// Jump the view to look straight down at a geodetic point.
    pub fn set_geodetic(&mut self, lat: f64, lon: f64, alt: f64) {
        let cam = GlobeCamera::from_geodetic(
            lat,
            lon,
            alt.min(self.ceiling()).max(self.min_altitude),
            0.0,
            std::f64::consts::FRAC_PI_2,
            self.target.fovy,
        );
        self.target = cam;
        self.camera = cam;
        self.lifted_from = None;
    }

    /// The lens racked to a vertical field of view, radians — a focal
    /// length in other units (L-1 of `docs/24-camera-lens.md`).
    ///
    /// Takes effect on the frame it is called in, on the live camera and on
    /// the target alike: a field of view is not a place and there is nothing
    /// to ease toward, so a rack under a person's hand follows the hand.
    /// `update` copies the target's field onto the live camera anyway; this
    /// is what makes it true of a driven camera too, which `update` leaves
    /// alone.
    ///
    /// Nothing else is propagated: the frustum, the screen-space error and
    /// the projection a renderer draws with are all derived from `fovy`
    /// (L-2).
    pub fn set_fovy(&mut self, fovy: f64) {
        if !(fovy.is_finite() && fovy > 0.0 && fovy < std::f64::consts::PI) {
            return;
        }
        self.camera.fovy = fovy;
        self.target.fovy = fovy;
    }

    /// Eases the live camera toward the gesture target — call once per frame
    /// for smooth motion. `k` in (0,1]; 1 = instant.
    /// The camera the gestures act on, before easing.
    ///
    /// `camera` is what reaches the screen; this is where it is heading. A
    /// gesture that misbehaves shows here one frame before it shows there, so
    /// anything instrumenting a gesture wants this one.
    pub fn target(&self) -> &GlobeCamera {
        &self.target
    }

    /// Puts the eye exactly at `camera`, leaving nothing behind that would
    /// move it again: no easing, and **no altitude floor**.
    ///
    /// For a host that owns the camera — a replay, a simulator, a scripted
    /// flight — where the pose was decided against the host's own ground, and
    /// the controller's two services both become ways of being wrong:
    ///
    /// * easing draws a pose somewhere behind the asked-for one, by an amount
    ///   that depends on how long the last frame took;
    /// * [`Self::min_altitude`] raises a pose that was deliberate. A film's
    ///   eye goes where the film says, including low over a ridge whose
    ///   sampled height disagrees.
    ///
    /// The target is set to the same pose, so the next [`Self::update`] has
    /// nothing to pull toward: a camera driven this frame and released the
    /// next carries on from where it was driven rather than snapping back to
    /// a stale gesture.
    ///
    /// This is the only way into the controller that skips the floor. Every
    /// gesture still goes through [`Self::update`], which still clamps; a host
    /// that wants the floor should use [`crate::CameraController::jump_to`]
    /// and let the controller take over.
    pub fn drive(&mut self, camera: GlobeCamera) {
        self.inertia.halt();
        self.camera = camera;
        self.target = camera;
        self.driven = true;
        self.lifted_from = None;
    }

    /// Stops driving: the controller eases and clamps again, from wherever
    /// the camera was last driven to.
    pub fn release(&mut self) {
        self.driven = false;
        // The gesture target becomes the driven pose, so there is nothing
        // stale to be pulled back toward. The floor applies from the next
        // update, as it does for a gesture.
        self.target = self.camera;
    }

    /// Whether a host is driving the camera.
    pub fn is_driven(&self) -> bool {
        self.driven
    }

    /// Puts the eye at `camera` with the floor applied, and the controller
    /// carrying on normally from there — what a host means by *place*.
    ///
    /// Unlike [`Self::drive`], the altitude floor and the relief it is
    /// measured against still hold, so a pose inside a hillside is lifted out
    /// of it as a gesture would be — and so does the ceiling
    /// ([`Self::max_altitude`]), so a pose beyond it is brought down to it.
    pub fn jump_to(&mut self, camera: GlobeCamera) {
        self.inertia.halt();
        self.camera = camera;
        self.target = camera;
        // Placing is handing the camera back: a host that places is no longer
        // driving, or the floor it just asked for would not apply.
        self.driven = false;
        // The same clamps a gesture gets, applied once here so `place` and a
        // drag agree about where the floor and the ceiling are.
        self.lifted_from = None;
        self.bound_the_target();
        self.camera.position = self.target.position;
    }

    /// Eases the live camera toward the gesture target by a **duration**, not by
    /// a fixed fraction — call once a frame with the time since the last one.
    ///
    /// [`Self::update`] takes the fraction directly, and that fraction is only
    /// equivalent to a speed while the frame time holds still. It does not hold
    /// still here: frames stretch and snap back as tiles decode and upload, so a
    /// constant fraction moved the eye a different distance every frame for the
    /// same gesture. What that reads as on screen is stutter — and the cause is
    /// not the amount of smoothing but its unevenness, which is why turning the
    /// fraction up or down never helped.
    ///
    /// An exponential ease has one honest parameter, a time, and that time is
    /// what stays fixed while the frame rate moves under it.
    pub fn advance(&mut self, dt: f64) {
        /// How long the eye takes to cover most of the gap to its target.
        ///
        /// The time constant: 63 % of the distance after one, 95 % after three.
        /// Short enough that a drag stays attached to the hand, long enough to
        /// absorb a wheel notch and an uneven frame.
        const SETTLE_SECONDS: f64 = 0.08;
        /// The longest step the ease will take in one call.
        ///
        /// A frame that took a quarter of a second — a burst of uploads, a
        /// shader compile, a window drag — must not be repaid by teleporting the
        /// eye across the gap it missed. Arriving late is better than jumping.
        const LONGEST_STEP: f64 = 1.0 / 30.0;

        let dt = dt.clamp(0.0, LONGEST_STEP);
        if !self.driven {
            self.coast(dt);
        }
        self.update(1.0 - (-dt / SETTLE_SECONDS).exp());
    }

    pub fn update(&mut self, k: f64) {
        // A driven camera is already where it was asked to be, and neither
        // the ease nor the floor below applies to it. Returning here rather
        // than guarding each of them is the point: the clamp is on the
        // *target*, every frame, so a `drive` that merely assigned would be
        // lifted off its pose on the very next turn of the loop.
        if self.driven {
            return;
        }
        let k = k.clamp(0.0, 1.0);
        // One clamp for every gesture. Dragging and north-up move the eye
        // laterally, so a camera legally placed a moment ago can end up inside
        // a ridge without any zoom at all; and the ground itself rises under a
        // stationary camera as finer tiles stream in.
        self.bound_the_target();
        let c = &mut self.camera;
        let t = &self.target;
        c.position = c.position.lerp(t.position, k);
        // One rotation, slerped — not two axes lerped independently. Lerping
        // them separately does not keep them perpendicular, so the basis skewed
        // a little every frame and needed levelling to repair it; and levelling
        // near the nadir is exactly what turned the view. A rotation cannot
        // skew, so there is nothing to repair.
        c.set_orientation(c.orientation().slerp(t.orientation(), k));
        c.fovy = t.fovy;
        // The eased position is between two legal points, but the ground between
        // them may stand higher than either.
        self.camera.position = self.lifted(self.camera.position);
    }
}

/// Smallest positive ray/ellipsoid intersection (ECEF), via the scaled-space
/// trick: divide by the radii to reduce it to a unit sphere.
pub fn ray_ellipsoid(origin: DVec3, dir: DVec3) -> Option<DVec3> {
    let inv = DVec3::ONE / radii();
    let o = origin * inv;
    let d = dir * inv;
    let a = d.dot(d);
    let b = 2.0 * o.dot(d);
    let c = o.dot(o) - 1.0;
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let sq = disc.sqrt();
    let t0 = (-b - sq) / (2.0 * a);
    let t1 = (-b + sq) / (2.0 * a);
    let t = if t0 > 0.0 {
        t0
    } else if t1 > 0.0 {
        t1
    } else {
        return None;
    };
    Some(origin + dir * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::dvec2;
    use std::f64::consts::FRAC_PI_2;

    /// A level view reads no roll; turned about its direction, it reads the
    /// turn, its sign the side the up went to.
    #[test]
    fn roll_is_the_turn_about_the_view() {
        let cam = GlobeCamera::from_geodetic(
            45f64.to_radians(),
            6f64.to_radians(),
            3000.0,
            1.0,
            0.4,
            1.0,
        );
        assert!(cam.roll().abs() < 1e-9, "{}", cam.roll());
        let turned = |angle: f64| {
            let q = DQuat::from_axis_angle(cam.direction, angle);
            GlobeCamera {
                up: q * cam.up,
                ..cam
            }
        };
        // About the direction, positive turns up from level-up toward
        // `direction × up`, the camera's right: positive roll.
        let r = turned(0.3);
        assert!((r.roll() - 0.3).abs() < 1e-9, "{}", r.roll());
        assert!(r.up.dot(cam.right()) > 0.0);
        assert!((turned(-0.7).roll() + 0.7).abs() < 1e-9);
        // Heading and pitch are untouched by a roll.
        assert!((r.heading() - cam.heading()).abs() < 1e-9);
        assert!((r.pitch() - cam.pitch()).abs() < 1e-9);
        let g = cam.geodetic();
        assert!((g.lat.to_degrees() - 45.0).abs() < 1e-9);
        assert!((g.height - 3000.0).abs() < 1e-6);
    }

    fn nadir_over(lat: f64, lon: f64, alt: f64) -> CameraController {
        let cam = GlobeCamera::from_geodetic(lat, lon, alt, 0.0, FRAC_PI_2, 60f64.to_radians());
        CameraController::new(cam).with_min_altitude(100.0)
    }

    /// A drag let go while moving coasts on, and stops by itself; where the
    /// controller said it would be is where it is, bit for bit.
    #[test]
    fn a_fling_coasts_to_where_coast_ahead_said() {
        let vp = (1000.0, 800.0);
        let mut ctrl = nadir_over(0.5, 0.1, 50_000.0);
        ctrl.press();
        let mut x = 500.0;
        for _ in 0..20 {
            ctrl.drag((x, 400.0), (x + 8.0, 400.0), vp);
            x += 8.0;
            ctrl.advance(1.0 / 60.0);
        }
        ctrl.let_go();
        assert!(ctrl.is_coasting());
        let said = ctrl.coast_ahead(1.0, 1.0 / 60.0);
        let before = ctrl.camera.position;
        for _ in 0..60 {
            ctrl.advance(1.0 / 60.0);
        }
        assert_eq!(ctrl.camera.position.to_array(), said.position.to_array());
        assert!(
            (ctrl.camera.position - before).length() > 1_000.0,
            "it coasted"
        );
        for _ in 0..600 {
            ctrl.advance(1.0 / 60.0);
        }
        assert!(!ctrl.is_coasting(), "and stopped");
    }

    /// A hand put back on the globe stops the coast at once.
    #[test]
    fn a_press_stops_the_coast() {
        let vp = (1000.0, 800.0);
        let mut ctrl = nadir_over(0.5, 0.1, 50_000.0);
        ctrl.press();
        for i in 0..10 {
            let x = 500.0 + 10.0 * f64::from(i);
            ctrl.drag((x, 400.0), (x + 10.0, 400.0), vp);
            ctrl.advance(1.0 / 60.0);
        }
        ctrl.let_go();
        assert!(ctrl.is_coasting());
        ctrl.press();
        assert!(!ctrl.is_coasting());
    }

    /// The contract a host is given: what it drives is what is drawn.
    ///
    /// Bit for bit, not "close enough". A simulator comparing its own camera
    /// path against a film's is comparing poses, and a floor or an ease that
    /// moved the eye by a metre makes every such comparison a lie.
    #[test]
    fn a_driven_pose_is_drawn_exactly_even_under_the_floor() {
        // A hundred metres of floor, and a pose deliberately below it.
        let mut ctrl = nadir_over(42.7_f64.to_radians(), 2.9_f64.to_radians(), 100_000.0);
        assert_eq!(ctrl.min_altitude, 100.0);
        let under = GlobeCamera::from_geodetic(
            42.7_f64.to_radians(),
            2.9_f64.to_radians(),
            // Ten metres up: a tenth of the floor.
            10.0,
            0.0,
            FRAC_PI_2,
            60f64.to_radians(),
        );

        ctrl.drive(under);

        assert_eq!(
            ctrl.camera.position, under.position,
            "the floor moved a driven eye"
        );
        assert_eq!(ctrl.camera.direction, under.direction);
        assert_eq!(ctrl.camera.up, under.up);
        assert_eq!(ctrl.camera.fovy, under.fovy);

        // And it stays there: a frame's ease must not pull it anywhere,
        // because the target was driven too.
        ctrl.advance(1.0 / 60.0);
        assert_eq!(
            ctrl.camera.position, under.position,
            "the ease moved a driven eye"
        );
    }

    /// `place` is the other door, and it must keep the floor — otherwise a
    /// host has no way to ask for "put it here and behave normally".
    #[test]
    fn a_placed_pose_is_lifted_to_the_floor() {
        let mut ctrl = nadir_over(42.7_f64.to_radians(), 2.9_f64.to_radians(), 100_000.0);
        let under = GlobeCamera::from_geodetic(
            42.7_f64.to_radians(),
            2.9_f64.to_radians(),
            10.0,
            0.0,
            FRAC_PI_2,
            60f64.to_radians(),
        );

        ctrl.jump_to(under);

        let height = ecef_to_geodetic(ctrl.camera.position).height;
        assert!(
            height >= ctrl.min_altitude - 1e-6,
            "placed at {height} m, under the {} m floor",
            ctrl.min_altitude
        );
    }

    /// Driving and then releasing continues from the driven pose. Without
    /// this the eye snaps back to whatever gesture the controller was last
    /// left holding, which on screen is a jump out of nowhere.
    #[test]
    fn releasing_a_driven_camera_carries_on_from_where_it_was_driven() {
        let mut ctrl = nadir_over(42.7_f64.to_radians(), 2.9_f64.to_radians(), 100_000.0);
        let far = GlobeCamera::from_geodetic(
            43.5_f64.to_radians(),
            3.8_f64.to_radians(),
            4_000.0,
            0.0,
            FRAC_PI_2,
            60f64.to_radians(),
        );
        ctrl.drive(far);
        ctrl.release();
        assert!(!ctrl.is_driven());
        // Release is "stop driving": the controller eases again, and with its
        // target set to where the camera was driven there is nothing to ease
        // toward. A release that left a stale target would snap the eye back
        // to the last gesture, which on screen is a jump out of nowhere.
        for _ in 0..10 {
            ctrl.advance(1.0 / 60.0);
        }
        let drift = (ctrl.camera.position - far.position).length();
        // 4 km up, well clear of the floor, so nothing but a stale target
        // could move it.
        assert!(drift < 1e-6, "released camera drifted {drift} m");
    }

    /// A gesture after a release behaves exactly as a gesture always has —
    /// floor included. Driving must not leave the controller permanently
    /// unclamped.
    #[test]
    fn the_floor_is_back_once_the_host_lets_go() {
        let mut ctrl = nadir_over(42.7_f64.to_radians(), 2.9_f64.to_radians(), 100_000.0);
        let under = GlobeCamera::from_geodetic(
            42.7_f64.to_radians(),
            2.9_f64.to_radians(),
            10.0,
            0.0,
            FRAC_PI_2,
            60f64.to_radians(),
        );
        ctrl.drive(under);
        ctrl.release();
        ctrl.update(1.0);
        let height = ecef_to_geodetic(ctrl.camera.position).height;
        assert!(
            height >= ctrl.min_altitude - 1e-6,
            "after release the eye sits at {height} m, under the {} m floor",
            ctrl.min_altitude
        );
    }

    /// The default ceiling is the formula on [`default_max_altitude`]: the
    /// globe fits the default lens at half that distance from the centre.
    #[test]
    fn the_default_ceiling_is_twice_the_distance_that_fits_the_globe() {
        let fit = WGS84_A / (DEFAULT_GLOBE_FOVY / 2.0).sin();
        assert_eq!(default_max_altitude(), 2.0 * fit - WGS84_A);
        assert!((default_max_altitude() / 1000.0 - 36_043.0).abs() < 1.0);
        assert_eq!(
            CameraController::new(nadir_over(0.0, 0.0, 1000.0).camera).max_altitude,
            default_max_altitude()
        );
    }

    /// Altitudes the drawn eye passes through while the wheel is turned
    /// out, a notch every four frames at 60 Hz for `notches`.
    fn zoom_out(ctrl: &mut CameraController, notches: usize) -> Vec<f64> {
        let vp = (800.0, 600.0);
        let mut seen = vec![ctrl.camera.altitude()];
        for _ in 0..notches {
            ctrl.zoom(-1.0, (400.0, 300.0), vp);
            for _ in 0..4 {
                ctrl.advance(1.0 / 60.0);
                seen.push(ctrl.camera.altitude());
            }
        }
        seen
    }

    /// A wheel turned out for as long as anyone likes never takes the eye
    /// past the ceiling — the gesture target nor the drawn camera.
    #[test]
    fn a_wheel_zoom_out_never_passes_the_ceiling() {
        let mut ctrl = nadir_over(0.3, 0.2, 2_000_000.0).with_max_altitude(9_000_000.0);
        let seen = zoom_out(&mut ctrl, 200);
        let highest = seen.iter().cloned().fold(f64::MIN, f64::max);
        assert!(highest <= 9_000_000.0 + 1e-3, "{highest}");
        assert!(ctrl.target().altitude() <= 9_000_000.0 + 1e-3);
        // And it does get there: a ceiling, not a wall short of it.
        assert!(highest > 8_990_000.0, "{highest}");
        // The default ceiling holds the same way.
        let mut ctrl = nadir_over(0.3, 0.2, 2_000_000.0);
        let highest = zoom_out(&mut ctrl, 200)
            .into_iter()
            .fold(f64::MIN, f64::max);
        assert!(highest <= default_max_altitude() + 1e-3, "{highest}");
    }

    /// Near the ceiling the eye slows into it: a notch that would carry it
    /// past stops short, every frame climbs less than a quarter of the room
    /// left — no step, no stop against a wall, no bounce back down.
    #[test]
    fn the_ceiling_is_approached_without_a_step() {
        let max = 9_000_000.0;
        let vp = (800.0, 600.0);
        // A thousand kilometres short, and a notch climbs more than that
        // from here: it goes most of the way, not all of it.
        let mut ctrl = nadir_over(0.3, 0.2, 8_000_000.0).with_max_altitude(max);
        ctrl.zoom(-1.0, (400.0, 300.0), vp);
        let after = ctrl.target().altitude();
        assert!(
            after > 8_500_000.0 && after < max - 10_000.0,
            "one notch from 1000 km under the ceiling went to {after}"
        );
        for _ in 0..40 {
            let before = ctrl.target().altitude();
            ctrl.zoom(-1.0, (400.0, 300.0), vp);
            let after = ctrl.target().altitude();
            assert!(after <= max + 1e-3, "{after}");
            assert!(
                after >= before - 1e-3,
                "a zoom out came down: {before} → {after}"
            );
        }
        let mut ctrl = nadir_over(0.3, 0.2, 5_000_000.0).with_max_altitude(max);
        let seen = zoom_out(&mut ctrl, 60);
        for pair in seen.windows(2) {
            let (h0, h1) = (pair[0], pair[1]);
            assert!(h1 >= h0 - 1e-3, "it bounced: {h0} → {h1}");
            assert!(
                h1 - h0 <= 0.25 * (max - h0) + 1e-3,
                "a step of {} m with {} m of room",
                h1 - h0,
                max - h0
            );
        }
    }

    /// A place beyond the ceiling is brought down to it, straight down; a
    /// controller made over such a view opens at the ceiling; a drive is
    /// the host's and is left alone.
    #[test]
    fn a_place_beyond_the_ceiling_is_brought_down_to_it() {
        let (lat, lon) = (0.4, -1.1);
        let far = GlobeCamera::from_geodetic(lat, lon, 1.0e8, 0.0, FRAC_PI_2, 0.6);
        let mut ctrl = nadir_over(lat, lon, 1_000_000.0).with_max_altitude(20_000_000.0);
        ctrl.jump_to(far);
        let g = ecef_to_geodetic(ctrl.camera.position);
        assert!((g.height - 20_000_000.0).abs() < 1e-3, "{}", g.height);
        assert!((g.lat - lat).abs() < 1e-9 && (g.lon - lon).abs() < 1e-9);
        assert_eq!(ctrl.target().position, ctrl.camera.position);

        let opened = CameraController::new(far).with_max_altitude(20_000_000.0);
        assert!((opened.camera.altitude() - 20_000_000.0).abs() < 1e-3);
        assert!((opened.target().altitude() - 20_000_000.0).abs() < 1e-3);

        ctrl.drive(far);
        ctrl.update(1.0);
        assert_eq!(ctrl.camera.position, far.position, "a drive was lowered");
    }

    /// A host's ceiling, set on a running controller, holds the next frame
    /// and every gesture after; the floor wins where the two cross; a
    /// nonsense value changes nothing.
    #[test]
    fn a_hosts_ceiling_is_respected() {
        let mut ctrl = nadir_over(0.3, 0.2, 3_000_000.0);
        ctrl.set_max_altitude(500_000.0);
        assert!((ctrl.camera.altitude() - 500_000.0).abs() < 1e-3);
        let highest = zoom_out(&mut ctrl, 50).into_iter().fold(f64::MIN, f64::max);
        assert!(highest <= 500_000.0 + 1e-3, "{highest}");
        for nonsense in [f64::NAN, -1.0, 0.0, f64::INFINITY] {
            ctrl.set_max_altitude(nonsense);
            assert_eq!(ctrl.max_altitude, 500_000.0);
        }
        // A ceiling under the floor: the floor.
        let mut low = nadir_over(0.3, 0.2, 3_000.0).with_max_altitude(50.0);
        low.update(1.0);
        assert!((low.camera.altitude() - low.min_altitude).abs() < 1.0);
    }

    #[test]
    fn ray_straight_down_hits_surface_below() {
        let lat = 42.7_f64.to_radians();
        let lon = 2.9_f64.to_radians();
        let ctrl = nadir_over(lat, lon, 100_000.0);
        let hit = ctrl.pick((400.0, 300.0), (800.0, 600.0)).expect("hit");
        let g = ecef_to_geodetic(hit);
        assert!(g.height.abs() < 1.0, "surface height {}", g.height);
        assert!((g.lat - lat).abs() < 1e-3 && (g.lon - lon).abs() < 1e-3);
    }

    #[test]
    fn drag_keeps_the_grabbed_point_under_the_cursor() {
        let ctrl0 = nadir_over(42.7_f64.to_radians(), 2.9_f64.to_radians(), 200_000.0);
        let vp = (800.0, 600.0);
        let start = (400.0, 300.0);
        let end = (520.0, 360.0);
        let mut ctrl = ctrl0.clone();
        let grabbed = ctrl.pick(start, vp).expect("p0");
        ctrl.drag(start, end, vp);
        // After the drag the grabbed surface point sits under the end cursor.
        let now = ctrl.pick(end, vp).expect("hit after drag");
        let d = (now.normalize() - grabbed.normalize()).length();
        assert!(
            d < 1.0e-3,
            "grabbed point should track the cursor (drift {d})"
        );
    }

    #[test]
    fn zoom_in_lowers_altitude_and_clamps_at_the_floor() {
        let mut ctrl = nadir_over(0.0, 0.0, 100_000.0);
        let vp = (800.0, 600.0);
        let center = (400.0, 300.0);
        let a0 = ctrl.target.altitude();
        ctrl.zoom(1.0, center, vp);
        assert!(ctrl.target.altitude() < a0, "zoom in lowers altitude");

        // Hammer zoom-in: never dips below the floor.
        for _ in 0..200 {
            ctrl.zoom(1.0, center, vp);
        }
        assert!(
            ctrl.target.altitude() >= ctrl.min_altitude - 1.0,
            "altitude {} stays above floor {}",
            ctrl.target.altitude(),
            ctrl.min_altitude
        );
    }

    /// A mountain range under the camera. Everest is 8848 m; an ellipsoid-based
    /// floor of a few hundred metres puts the eye kilometres inside it.
    struct Mountain(f64);
    impl GroundHeight for Mountain {
        fn height_at(&self, _lon: f64, _lat: f64) -> Option<f64> {
            Some(self.0)
        }
    }

    fn over_mountain(alt: f64, peak: f64) -> CameraController {
        let cam = GlobeCamera::from_geodetic(
            0.48,
            1.5,
            alt,
            0.0,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_3,
        );
        CameraController::new(cam)
            .with_min_altitude(150.0)
            .with_ground(Arc::new(Mountain(peak)))
    }

    /// The bug this exists for: `min_altitude` measured from the ellipsoid let
    /// the eye sit at 200 m over an 8848 m peak — 8.6 km of rock above it.
    #[test]
    fn the_eye_is_pushed_above_the_terrain_not_the_ellipsoid() {
        let mut ctrl = over_mountain(200.0, 8848.0);
        ctrl.update(1.0);
        assert!(
            ctrl.camera.altitude() >= 8848.0 + 150.0 - 1.0,
            "eye at {:.0} m is inside an 8848 m peak",
            ctrl.camera.altitude()
        );
    }

    #[test]
    fn zooming_in_stops_at_the_terrain_floor() {
        let mut ctrl = over_mountain(20_000.0, 4000.0);
        let viewport = (1024.0, 768.0);
        for _ in 0..200 {
            ctrl.zoom(1.0, (512.0, 384.0), viewport);
        }
        ctrl.update(1.0);
        assert!(
            ctrl.camera.altitude() >= 4000.0 + 150.0 - 1.0,
            "zoomed through the mountain to {:.0} m",
            ctrl.camera.altitude()
        );
    }

    /// Ground whose height can change, as relief does when finer tiles
    /// arrive.
    struct Streaming(std::sync::Mutex<f64>);
    impl GroundHeight for Streaming {
        fn height_at(&self, _lon: f64, _lat: f64) -> Option<f64> {
            Some(*self.0.lock().expect("height"))
        }
    }

    /// The bug: an eye placed low over a plain, at the start, when the only
    /// relief known is a coarse tile's maximum — the highest peak of a
    /// continent — was lifted kilometres up, and stayed there once the plain
    /// arrived. The floor lifts the eye; when the floor comes down, the eye
    /// comes back down to where it was put, never under the floor.
    #[test]
    fn an_eye_lifted_by_a_coarse_floor_comes_back_down_when_the_floor_does() {
        let ground = Arc::new(Streaming(std::sync::Mutex::new(4808.0)));
        let cam =
            GlobeCamera::from_geodetic(0.85, 0.04, 350.0, 0.0, 0.2, std::f64::consts::FRAC_PI_3);
        let mut ctrl = CameraController::new(cam)
            .with_min_altitude(1.0)
            .with_ground(Arc::clone(&ground) as Arc<dyn GroundHeight>);
        ctrl.jump_to(cam);
        ctrl.update(1.0);
        assert!(
            ctrl.camera.altitude() > 4800.0,
            "held above the coarse floor"
        );
        // The plain arrives: 120 m.
        *ground.0.lock().expect("height") = 120.0;
        for _ in 0..3 {
            ctrl.update(1.0);
        }
        assert!(
            (ctrl.camera.altitude() - 350.0).abs() < 1.0,
            "back where it was put, at {:.0} m",
            ctrl.camera.altitude()
        );
        // And a floor that comes down only part of the way holds it there.
        *ground.0.lock().expect("height") = 1000.0;
        ctrl.update(1.0);
        assert!((ctrl.camera.altitude() - 1001.0).abs() < 1.0);
        *ground.0.lock().expect("height") = 120.0;
        ctrl.update(1.0);
        assert!(
            (ctrl.camera.altitude() - 350.0).abs() < 1.0,
            "the asked height is kept through a second lift"
        );
        // A person who zooms has asked for a new height: the old one is gone.
        *ground.0.lock().expect("height") = 4808.0;
        ctrl.update(1.0);
        ctrl.zoom(-1.0, (512.0, 384.0), (1024.0, 768.0));
        let asked = ctrl.target().altitude();
        *ground.0.lock().expect("height") = 120.0;
        ctrl.update(1.0);
        assert!(
            ctrl.camera.altitude() >= asked - 1.0,
            "a zoom's height is the person's: {:.0} under {asked:.0}",
            ctrl.camera.altitude()
        );
    }

    /// Terrain streams in under a stationary camera: a position that was legal
    /// at coarse LOD can end up underground once the real peak arrives.
    #[test]
    fn a_camera_already_placed_is_lifted_when_the_ground_rises() {
        let mut ctrl = over_mountain(1_000.0, 3_000.0);
        ctrl.update(1.0);
        assert!(ctrl.camera.altitude() >= 3_000.0 + 150.0 - 1.0);
    }

    /// Without terrain the old contract holds exactly: clamp to the ellipsoid.
    #[test]
    fn without_ground_the_floor_is_the_ellipsoid() {
        let cam = GlobeCamera::from_geodetic(
            0.48,
            1.5,
            10.0,
            0.0,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_3,
        );
        let mut ctrl = CameraController::new(cam).with_min_altitude(150.0);
        ctrl.update(1.0);
        assert!((ctrl.camera.altitude() - 150.0).abs() < 1.0);
    }

    /// Lifting must not slide the view sideways, or the globe would drift under
    /// the cursor whenever the camera was corrected.
    #[test]
    fn lifting_does_not_move_the_ground_track() {
        let mut ctrl = over_mountain(500.0, 5_000.0);
        let before = ecef_to_geodetic(ctrl.camera.position);
        ctrl.update(1.0);
        let after = ecef_to_geodetic(ctrl.camera.position);
        assert!((after.lon - before.lon).abs() < 1e-9);
        assert!((after.lat - before.lat).abs() < 1e-9);
    }

    /// The black wedge: an eye 150 m above a 3000 m summit sits 3150 m above the
    /// ellipsoid, and a near plane sized for that clipped 800 m into the peak in
    /// front of it — the mountain simply vanished.
    #[test]
    fn the_near_plane_follows_the_ground_not_the_ellipsoid() {
        let mut ctrl = over_mountain(200.0, 3_000.0);
        ctrl.update(1.0);

        let clearance = ctrl.height_above_ground();
        assert!(
            (clearance - 150.0).abs() < 2.0,
            "expected 150 m of clearance, got {clearance:.0} m"
        );
        // The near plane must sit inside that clearance, not inside the peak.
        assert!(
            clearance * 0.25 < 150.0,
            "near plane at {:.0} m clips the ground 150 m away",
            clearance * 0.25
        );
    }

    /// Over water the two measures agree, and the old behaviour is unchanged.
    #[test]
    fn over_the_ellipsoid_the_clearance_is_the_altitude() {
        let cam = GlobeCamera::from_geodetic(
            0.48,
            1.5,
            5_000.0,
            0.0,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_3,
        );
        let ctrl = CameraController::new(cam);
        assert!((ctrl.height_above_ground() - ctrl.camera.altitude()).abs() < 1.0);
    }

    /// A compass must read what the camera actually looks along, so the needle
    /// on screen agrees with the view behind it.
    #[test]
    fn heading_and_pitch_round_trip_through_from_geodetic() {
        let cases = [
            (0.0, std::f64::consts::FRAC_PI_2),
            (1.2, std::f64::consts::FRAC_PI_2),
            (4.0, std::f64::consts::FRAC_PI_2 - 1e-7),
            (std::f64::consts::FRAC_PI_2, 0.3),
            (std::f64::consts::PI, 0.8),
            (4.0, 0.1),
        ];
        for (heading, pitch) in cases {
            let cam = GlobeCamera::from_geodetic(
                0.7,
                -0.2,
                5_000.0,
                heading,
                pitch,
                std::f64::consts::FRAC_PI_3,
            );
            assert!(
                (cam.pitch() - pitch).abs() < 1e-6,
                "pitch {pitch} read back as {}",
                cam.pitch()
            );
            let off = (cam.heading() - heading).rem_euclid(std::f64::consts::TAU);
            assert!(
                off.min(std::f64::consts::TAU - off) < 1e-6,
                "heading {heading} at pitch {pitch} read back as {}",
                cam.heading()
            );
        }
    }

    /// Looking straight down from 1 000 m, the footprint is a small box
    /// about the point under the eye, and it is centred on it.
    #[test]
    fn the_footprint_of_a_nadir_view_surrounds_the_ground_under_the_eye() {
        let cam = GlobeCamera::from_geodetic(
            0.78,
            -0.009,
            1_000.0,
            0.0,
            std::f64::consts::FRAC_PI_2,
            0.8,
        );
        let f = cam.ground_footprint(1.5);
        assert_eq!(f.len(), 8);
        let (lon, lat) = (-0.009, 0.78);
        let (mut lo, mut hi) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
        for (x, y) in &f {
            lo = (lo.0.min(*x), lo.1.min(*y));
            hi = (hi.0.max(*x), hi.1.max(*y));
        }
        assert!(lo.0 < lon && lon < hi.0 && lo.1 < lat && lat < hi.1);
        // About 1 000 m × tan(0.4) × 1.5 wide: a few hundred metres.
        assert!((hi.1 - lo.1) * 6.37e6 < 2_000.0);
    }

    #[test]
    fn heading_is_a_bearing_never_negative() {
        let cam =
            GlobeCamera::from_geodetic(0.7, -0.2, 5_000.0, -0.5, 0.4, std::f64::consts::FRAC_PI_3);
        let h = cam.heading();
        assert!((0.0..std::f64::consts::TAU).contains(&h), "heading {h}");
        assert!((h - (std::f64::consts::TAU - 0.5)).abs() < 1e-6);
    }

    fn looking_down(pitch: f64) -> CameraController {
        CameraController::new(GlobeCamera::from_geodetic(
            0.8,
            0.1,
            20_000.0,
            0.0,
            pitch,
            std::f64::consts::FRAC_PI_3,
        ))
    }

    /// Tilting is unbounded rotation about the look-at point: far enough and
    /// the camera hangs upside down, a state no further gesture undoes.
    #[test]
    fn tilting_cannot_turn_the_camera_over() {
        // Just off nadir: looking exactly straight down leaves `up` undefined
        // (direction × up is degenerate), which is a construction artefact and
        // not what this is about.
        let mut ctrl = looking_down(std::f64::consts::FRAC_PI_2 - 0.05);
        let viewport = (1024.0, 768.0);
        // Lean hard toward the horizon, well past it if nothing stopped us.
        for _ in 0..400 {
            ctrl.tilt(-0.02, viewport);
        }
        ctrl.update(1.0);
        let pitch = ctrl.camera.pitch();
        assert!(
            pitch <= MAX_PITCH && pitch >= ctrl.camera.horizon_dip(),
            "pitch {pitch} left the usable band"
        );
        // Up must still point away from the planet, not into it.
        let up_axis = ctrl.camera.up_axis();
        assert!(ctrl.camera.up.dot(up_axis) > 0.0, "the camera is inverted");
    }

    #[test]
    fn tilting_cannot_bury_the_camera_past_nadir() {
        let mut ctrl = looking_down(std::f64::consts::FRAC_PI_2 - 0.05);
        let viewport = (1024.0, 768.0);
        for _ in 0..400 {
            ctrl.tilt(0.02, viewport);
        }
        ctrl.update(1.0);
        let pitch = ctrl.camera.pitch();
        assert!(
            pitch <= MAX_PITCH && pitch >= ctrl.camera.horizon_dip(),
            "pitch {pitch}"
        );
    }

    /// The band must stay usable: a tilt that lands inside it is not refused.
    /// Which screen direction leans which way is the host's business, so this
    /// asserts only that one of them moves.
    #[test]
    fn tilting_within_the_band_still_works() {
        let viewport = (1024.0, 768.0);
        let moved = |delta: f64| {
            let mut ctrl = looking_down(std::f64::consts::FRAC_PI_2 - 0.3);
            let before = ctrl.camera.pitch();
            ctrl.tilt(delta, viewport);
            ctrl.update(1.0);
            (ctrl.camera.pitch() - before).abs() > 1e-3
        };
        assert!(
            moved(0.2) || moved(-0.2),
            "every legal tilt was refused — the band is unusable"
        );
    }

    /// Both directions must be reachable: a guard that only ever refused would
    /// pass the test above by luck of the sign.
    #[test]
    fn both_tilt_directions_are_usable_from_mid_band() {
        let viewport = (1024.0, 768.0);
        let pitch_after = |delta: f64| {
            let mut ctrl = looking_down(std::f64::consts::FRAC_PI_2 - 0.5);
            for _ in 0..5 {
                ctrl.tilt(delta, viewport);
            }
            ctrl.update(1.0);
            ctrl.camera.pitch()
        };
        let up = pitch_after(0.05);
        let down = pitch_after(-0.05);
        assert!(
            (up - down).abs() > 1e-3,
            "tilting both ways gave the same pitch ({up} vs {down})"
        );
    }

    /// The trap this replaced: a camera parked looking at sky could not be
    /// tilted back down, because tilting needs a ground point at the screen
    /// centre and there was none. The only way out was the refused gesture.
    #[test]
    fn a_camera_aimed_at_the_sky_can_still_be_tilted_back_down() {
        let viewport = (1024.0, 768.0);
        // Level from 20 km: the horizon sits ~0.08 rad down, so this looks at
        // empty sky and the centre ray misses the globe entirely.
        let mut ctrl = looking_down(0.0);
        assert!(
            ctrl.pick((512.0, 384.0), viewport).is_none(),
            "this test is pointless unless the centre ray misses"
        );
        let before = ctrl.camera.pitch();
        for _ in 0..40 {
            ctrl.tilt(0.05, viewport);
            ctrl.tilt(-0.05, viewport);
        }
        ctrl.update(1.0);
        assert!(
            (ctrl.camera.pitch() - before).abs() > 1e-3,
            "camera still stuck at pitch {before}"
        );
    }

    /// A turn of the view is the head turning, not the eye travelling: a tilt
    /// moves the pitch by what was asked and leaves the eye where it is.
    #[test]
    fn a_tilt_leaves_the_eye_where_it_is() {
        let viewport = (1024.0, 768.0);
        for delta in [0.2, -0.2] {
            let mut ctrl = looking_down(0.7);
            let (eye, pitch) = (ctrl.camera.position, ctrl.camera.pitch());
            ctrl.tilt(delta, viewport);
            ctrl.update(1.0);
            let moved = ctrl.camera.position.distance(eye);
            assert!(moved < 1e-6, "tilt {delta} moved the eye {moved} m");
            let by = ctrl.camera.pitch() - pitch;
            // Positive tilts up, and pitch counts downwards.
            assert!((by + delta).abs() < 1e-9, "tilt {delta} pitched by {by}");
        }
    }

    /// The same for the heading, at every pitch: the eye stays, the bearing
    /// turns by what was asked, and neither pitch nor horizon changes.
    #[test]
    fn a_heading_turn_leaves_the_eye_where_it_is() {
        for pitch in [0.1, 0.7, FRAC_PI_2] {
            for delta in [0.4, -2.0] {
                let mut ctrl = looking_down(pitch);
                let before = ctrl.camera;
                ctrl.rotate_heading(delta, (1024.0, 768.0));
                ctrl.update(1.0);
                let moved = ctrl.camera.position.distance(before.position);
                assert!(moved < 1e-6, "turn {delta} at {pitch} moved {moved} m");
                let turned = degrees_apart(ctrl.camera.heading(), before.heading() - delta);
                assert!(turned < 1e-6, "turn {delta} at {pitch}: {turned} off");
                assert!((ctrl.camera.pitch() - before.pitch()).abs() < 1e-9);
                assert!(ctrl.camera.roll().abs() < 1e-9);
            }
        }
    }

    /// What the hand flung goes on turning the view, and still not the eye.
    #[test]
    fn a_coasting_turn_leaves_the_eye_where_it_is() {
        let viewport = (1024.0, 768.0);
        let mut ctrl = looking_down(0.7);
        let eye = ctrl.camera.position;
        ctrl.press();
        for _ in 0..10 {
            ctrl.rotate_heading(0.02, viewport);
            ctrl.tilt(-0.005, viewport);
            ctrl.advance(1.0 / 60.0);
        }
        ctrl.let_go();
        assert!(ctrl.is_coasting());
        for frame in 0..240 {
            ctrl.advance(1.0 / 60.0);
            let moved = ctrl.camera.position.distance(eye);
            assert!(moved < 1e-6, "frame {frame}: the eye moved {moved} m");
        }
    }

    /// The floor must follow altitude: the horizon dips further the higher you
    /// are, and a fixed pitch that feels flat near the ground aims at sky from
    /// altitude.
    #[test]
    fn the_horizon_dips_further_with_altitude() {
        let low = looking_down(0.5);
        let high = CameraController::new(GlobeCamera::from_geodetic(
            0.8,
            0.1,
            400_000.0,
            0.0,
            0.5,
            std::f64::consts::FRAC_PI_3,
        ));
        assert!(high.camera.horizon_dip() > low.camera.horizon_dip() * 2.0);
    }

    #[test]
    fn zoom_out_always_allowed() {
        let mut ctrl = nadir_over(0.0, 0.0, 100_000.0);
        let a0 = ctrl.target.altitude();
        ctrl.zoom(-1.0, (400.0, 300.0), (800.0, 600.0));
        assert!(ctrl.target.altitude() > a0);
    }

    /// Roll about the view direction, measured against the local vertical.
    /// Zero means the horizon is level; this is the quantity the user sees as
    /// "the ground is crooked".
    fn roll(cam: &GlobeCamera) -> f64 {
        let vertical = cam.up_axis();
        // Undefined looking straight down — the caller must not ask there.
        let level_right = cam.direction.cross(vertical).normalize();
        let level_up = level_right.cross(cam.direction).normalize();
        cam.up.dot(level_right).atan2(cam.up.dot(level_up))
    }

    fn oblique_over(lat: f64, lon: f64, alt: f64) -> CameraController {
        // Pitched well off nadir, so roll is defined and measurable.
        let cam = GlobeCamera::from_geodetic(lat, lon, alt, 0.7, 0.6, 60f64.to_radians());
        CameraController::new(cam).with_min_altitude(100.0)
    }

    /// The reported symptom: zoom into an off-centre point, zoom back out, and
    /// the horizon comes back tilted. `zoom` moved the eye without rotating the
    /// basis, so `up` went on describing the vertical somewhere else.
    #[test]
    fn zooming_off_centre_and_back_leaves_the_horizon_level() {
        let mut ctrl = oblique_over(45f64.to_radians(), 6f64.to_radians(), 300_000.0);
        let viewport = (1600.0, 900.0);
        let corner = (1300.0, 250.0);

        for _ in 0..12 {
            ctrl.zoom(1.0, corner, viewport);
        }
        for _ in 0..12 {
            ctrl.zoom(-1.0, corner, viewport);
        }

        let roll = roll(&ctrl.target);
        assert!(
            roll.abs() < 1e-9,
            "horizon rolled by {} rad after zooming in and out",
            roll
        );
    }

    /// **The same elapsed time lands in the same place, however it is cut up.**
    ///
    /// This is what "frame-rate independent" means, and it is the whole reason
    /// [`CameraController::advance`] exists. [`CameraController::update`] takes
    /// the fraction directly, so a second of easing at sixty frames covers far
    /// more of the gap than the same second at thirty — the eye's *speed* then
    /// depends on how busy the machine is, and every hitch in the frame time
    /// becomes a visible hitch in the motion.
    ///
    /// The window is deliberately **shorter** than the 0.08 s time constant. Over
    /// a long one every scheme converges — the eye arrives whatever the rate, and
    /// the test passes while measuring nothing. It was written that way first and
    /// went green with the fix reverted, which is exactly the failure
    /// `CLAUDE.md` warns about. The difference lives in the approach, so the
    /// approach is what has to be sampled.
    #[test]
    fn the_same_easing_time_lands_in_the_same_place_at_any_frame_rate() {
        let start = || {
            let mut c = oblique_over(48f64.to_radians(), 2f64.to_radians(), 200_000.0);
            c.zoom(4.0, (600.0, 600.0), (1600.0, 900.0));
            c
        };

        // A twentieth of a second, cut two ways.
        let mut fast = start();
        for _ in 0..6 {
            fast.advance(1.0 / 120.0);
        }
        let mut slow = start();
        for _ in 0..3 {
            slow.advance(1.0 / 60.0);
        }

        let apart = (fast.camera.position - slow.camera.position).length();
        let travelled = (fast.camera.position - start().camera.position).length();
        assert!(
            travelled > 1.0,
            "the fixture did not move, so it cannot show a difference"
        );
        assert!(
            apart < travelled * 1.0e-3,
            "the same easing time landed {apart:.1} m apart at 120 fps and 60 fps, \
             having travelled {travelled:.0} m — the motion depends on the frame \
             rate, so every uneven frame is a visible jerk"
        );
    }

    /// The eased basis stays square.
    ///
    /// `update` slerps one rotation rather than interpolating `direction` and
    /// `up` separately — separate interpolation does not keep them
    /// perpendicular, so the basis skewed a little every frame and never
    /// recovered. A rotation cannot skew, and this asserts it over enough
    /// frames for any drift to show.
    #[test]
    fn easing_does_not_skew_the_basis() {
        let mut ctrl = oblique_over(48f64.to_radians(), 2f64.to_radians(), 200_000.0);
        let viewport = (1600.0, 900.0);

        ctrl.drag((800.0, 450.0), (1100.0, 300.0), viewport);
        ctrl.zoom(3.0, (600.0, 600.0), viewport);
        for _ in 0..200 {
            ctrl.update(0.2);
        }

        let cam = &ctrl.camera;
        assert!(
            cam.direction.dot(cam.up).abs() < 1e-9,
            "direction and up are not perpendicular: {}",
            cam.direction.dot(cam.up)
        );
        assert!(
            roll(cam).abs() < 1e-9,
            "horizon rolled by {} rad after easing",
            roll(cam)
        );
    }

    /// Looking straight down there is no horizon, so roll is undefined and
    /// levelling must leave the basis alone rather than snap it to an arbitrary
    /// heading. The viewer starts exactly here, so this is the common case.
    #[test]
    fn levelling_at_nadir_preserves_heading() {
        let mut cam =
            GlobeCamera::from_geodetic(0.0, 0.0, 500_000.0, 1.2, FRAC_PI_2, 60f64.to_radians());
        let before = cam.up;
        cam.level();
        assert!(
            (cam.up - before).length() < 1e-12,
            "levelling at nadir moved up from {before:?} to {:?}",
            cam.up
        );
    }

    /// The reported symptom, reproduced: zooming in near the nadir must not
    /// swing the heading.
    ///
    /// Exact nadir was already covered and passed even while the globe was
    /// visibly spinning, because there the cross product is exactly zero and any
    /// guard catches it. The failure lives just *outside* exact — a degree or so
    /// off, where the product is small but nonzero, its direction is decided by
    /// that smallness, and every metre the eye moves rewrites it. A test pinned
    /// to the degenerate point is no test of a degeneracy.
    #[test]
    fn zooming_near_the_nadir_does_not_spin_the_globe() {
        let viewport = (1280.0, 720.0);
        for off_nadir in [0.0, 0.001, 0.01, 0.03] {
            let mut ctrl = CameraController::new(GlobeCamera::from_geodetic(
                46f64.to_radians(),
                6f64.to_radians(),
                2_000_000.0,
                1.2,
                FRAC_PI_2 - off_nadir,
                60f64.to_radians(),
            ));
            let before = ctrl.target.heading();
            // Zoom off-centre and repeatedly, which is what the hand does.
            for _ in 0..12 {
                ctrl.zoom(1.0, (700.0, 300.0), viewport);
            }
            let swing = (ctrl.target.heading() - before).abs();
            let swing = swing.min(std::f64::consts::TAU - swing).to_degrees();
            assert!(
                swing < 1.0,
                "{off_nadir} rad off nadir: twelve zooms swung the heading by {swing}°"
            );
        }
    }

    /// And levelling still has to *work* where a horizon exists — the whole
    /// reason it was added. A dead zone that swallowed the useful range would
    /// pass the test above and fix nothing.
    #[test]
    fn levelling_still_works_once_there_is_a_horizon() {
        let mut ctrl = oblique_over(46f64.to_radians(), 6f64.to_radians(), 200_000.0);
        // Tip the basis about the view direction: a pure roll, nothing else.
        let axis = ctrl.target.direction;
        let tilted = DQuat::from_axis_angle(axis, 0.3) * ctrl.target.up;
        ctrl.target.up = tilted;
        assert!(roll(&ctrl.target).abs() > 0.2, "the fixture is not rolled");

        ctrl.target.level();
        assert!(
            roll(&ctrl.target).abs() < 1e-6,
            "levelling left {} rad of roll at a visible horizon",
            roll(&ctrl.target)
        );
    }

    /// The reported gesture, as reported: sit close above France, dezoom, then
    /// zoom back in, and see whether the camera came back to where it started.
    ///
    /// A round trip is the honest shape for this. Zooming one way and checking
    /// the drift is weaker — it cannot tell a camera that is *wrong* from one
    /// that is merely somewhere else — whereas out-and-back has an answer known
    /// in advance: the same view. It is also what a hand actually does.
    ///
    /// Reported as depending on the zoom level, so it is run from several
    /// altitudes rather than one.
    #[test]
    fn zooming_out_and_back_over_france_returns_the_same_view() {
        let viewport = (1600.0, 900.0);
        // Where the wheel points: dead centre, which is what the viewer sends
        // when the pointer has not moved.
        let cursor = (800.0, 450.0);

        for altitude in [3_000.0, 20_000.0, 200_000.0, 2_000_000.0] {
            for pitch in [FRAC_PI_2, 1.1, 0.7] {
                let start = GlobeCamera::from_geodetic(
                    46.5f64.to_radians(),
                    2.5f64.to_radians(),
                    altitude,
                    0.9,
                    pitch,
                    DEFAULT_GLOBE_FOVY,
                );
                let mut ctrl = CameraController::new(start).with_min_altitude(150.0);
                let (heading0, pitch0) = (ctrl.target.heading(), ctrl.target.pitch());
                let altitude0 = ctrl.target.altitude();

                for _ in 0..15 {
                    ctrl.zoom(-1.0, cursor, viewport);
                }
                for _ in 0..15 {
                    ctrl.zoom(1.0, cursor, viewport);
                }

                let swing = {
                    let d = (ctrl.target.heading() - heading0).abs();
                    d.min(std::f64::consts::TAU - d).to_degrees()
                };
                let tipped = (ctrl.target.pitch() - pitch0).to_degrees().abs();
                let altitude_ratio = ctrl.target.altitude() / altitude0;

                assert!(
                    swing < 0.5,
                    "{altitude} m, pitch {pitch}: out and back swung the heading by {swing}°"
                );
                assert!(
                    tipped < 0.5,
                    "{altitude} m, pitch {pitch}: out and back tipped the pitch by {tipped}°"
                );
                assert!(
                    (0.9..1.1).contains(&altitude_ratio),
                    "{altitude} m, pitch {pitch}: out and back left the altitude at {}× \
                     ({} m)",
                    altitude_ratio,
                    ctrl.target.altitude()
                );
            }
        }
    }

    /// And the same trip must not drift the ground under the screen centre —
    /// heading and pitch can both be right while the camera has quietly walked
    /// across the country.
    #[test]
    fn zooming_out_and_back_stays_over_the_same_ground() {
        let viewport = (1600.0, 900.0);
        let cursor = (800.0, 450.0);
        for altitude in [3_000.0, 200_000.0] {
            let mut ctrl = CameraController::new(GlobeCamera::from_geodetic(
                46.5f64.to_radians(),
                2.5f64.to_radians(),
                altitude,
                0.9,
                1.1,
                DEFAULT_GLOBE_FOVY,
            ))
            .with_min_altitude(150.0);
            let before = ecef_to_geodetic(ctrl.target.position);

            for _ in 0..15 {
                ctrl.zoom(-1.0, cursor, viewport);
            }
            for _ in 0..15 {
                ctrl.zoom(1.0, cursor, viewport);
            }

            let after = ecef_to_geodetic(ctrl.target.position);
            let moved_km = (WGS84_A
                * ((after.lat - before.lat).powi(2)
                    + ((after.lon - before.lon) * before.lat.cos()).powi(2))
                .sqrt())
                / 1000.0;
            assert!(
                moved_km < 5.0,
                "from {altitude} m, out and back walked the eye {moved_km:.1} km"
            );
        }
    }

    /// The gesture as the viewer actually makes it: the wheel zooms toward
    /// **wherever the pointer is**, not the screen centre, and what reaches the
    /// screen is the *eased* camera, not the target.
    ///
    /// Both matter and the earlier round-trip test had neither. Zooming toward
    /// an off-centre point walks the eye sideways as well as down, which is the
    /// path that twists; and easing lerps direction and up independently, so the
    /// rendered basis is not simply the target's.
    #[test]
    fn zooming_at_an_off_centre_pointer_does_not_turn_the_rendered_view() {
        let viewport = (1600.0, 900.0);
        // Where a hand actually leaves the pointer: off to one side, well away
        // from the centre, so the zoom axis is oblique.
        let pointer = (1180.0, 260.0);

        for altitude in [3_000.0, 20_000.0, 200_000.0, 2_000_000.0] {
            for pitch in [FRAC_PI_2, 1.1, 0.7] {
                let mut ctrl = CameraController::new(GlobeCamera::from_geodetic(
                    46.5f64.to_radians(),
                    2.5f64.to_radians(),
                    altitude,
                    0.9,
                    pitch,
                    DEFAULT_GLOBE_FOVY,
                ))
                .with_min_altitude(150.0);
                // Settle the eased camera onto the target before measuring.
                for _ in 0..200 {
                    ctrl.update(0.25);
                }
                let heading0 = ctrl.camera.heading();

                // Fifteen out, fifteen back, easing between every step exactly
                // as a frame loop would.
                for step in 0..30 {
                    ctrl.zoom(if step < 15 { -1.0 } else { 1.0 }, pointer, viewport);
                    for _ in 0..8 {
                        ctrl.update(0.25);
                    }
                }
                for _ in 0..200 {
                    ctrl.update(0.25);
                }

                let swing = {
                    let d = (ctrl.camera.heading() - heading0).abs();
                    d.min(std::f64::consts::TAU - d).to_degrees()
                };
                assert!(
                    swing < 1.0,
                    "{altitude} m, pitch {pitch}: out and back at an off-centre \
                     pointer turned the rendered view by {swing}°"
                );
            }
        }
    }

    /// The rotation the log finally caught, pinned as an invariant: across a
    /// long zoom, the rendered view must not turn **at any point**, not merely
    /// end up where it started.
    ///
    /// Every earlier test here measured the endpoints and passed while the map
    /// visibly turned, because a rotation that goes out and comes back leaves no
    /// trace at the end. Watching the maximum excursion is what catches it.
    ///
    /// The trajectory is the one the instrumented viewer recorded: a few degrees
    /// off the nadir, drifting closer as the eye zooms in. That band is where
    /// levelling used to blend between the current `up` and the levelled one,
    /// and a blend between two `up` vectors *is* a rotation.
    #[test]
    fn a_long_zoom_never_turns_the_view_at_any_point() {
        let viewport = (1600.0, 1200.0);
        let pointer = (1098.0, 811.0);

        // Pitches spanning the old dead zone (0.05) and fade (to 0.15) in sine
        // from the vertical: 87° is 0.052, 85° is 0.087, 81° is 0.156.
        for pitch_deg in [89.0f64, 87.5, 87.0, 86.0, 85.0, 83.0, 81.0, 75.0] {
            let mut ctrl = CameraController::new(GlobeCamera::from_geodetic(
                46.5f64.to_radians(),
                2.5f64.to_radians(),
                2_000_000.0,
                0.0,
                pitch_deg.to_radians(),
                DEFAULT_GLOBE_FOVY,
            ))
            .with_min_altitude(150.0);
            for _ in 0..200 {
                ctrl.update(0.25);
            }
            let reference = ctrl.camera.heading();

            let mut worst: f64 = 0.0;
            let mut worst_at = 0.0;
            for step in 0..40 {
                ctrl.zoom(if step < 20 { 1.0 } else { -1.0 }, pointer, viewport);
                for _ in 0..8 {
                    ctrl.update(0.25);
                    let d = (ctrl.camera.heading() - reference).abs();
                    let d = d.min(std::f64::consts::TAU - d).to_degrees();
                    if d > worst {
                        worst = d;
                        worst_at = ctrl.camera.pitch().to_degrees();
                    }
                }
            }
            assert!(
                worst < 1.0,
                "starting at pitch {pitch_deg}°, the view turned {worst:.1}° \
                 along the way (worst at pitch {worst_at:.1}°)"
            );
        }
    }

    #[test]
    fn view_state_round_trips_into_traversal() {
        let ctrl = nadir_over(45f64.to_radians(), 5f64.to_radians(), 500_000.0);
        let vs = ctrl.target.view_state(dvec2(1024.0, 768.0));
        // The camera looks down: the view position is the eye.
        assert!((vs.position() - ctrl.target.position).length() < 1.0);
    }

    const SCREEN: (f64, f64) = (1280.0, 800.0);
    const MIDDLE: (f64, f64) = (640.0, 400.0);

    /// Straight down at `(lat, lon)` in degrees, turned to `heading`.
    fn straight_down(lat: f64, lon: f64, alt: f64, heading: f64) -> CameraController {
        let mut cam = GlobeCamera::from_geodetic(
            lat.to_radians(),
            lon.to_radians(),
            alt,
            0.0,
            FRAC_PI_2,
            DEFAULT_GLOBE_FOVY,
        );
        let (east, north, _) = cam.local_frame();
        cam.up = north * heading.cos() + east * heading.sin();
        CameraController::new(cam)
    }

    /// Where the top of the screen points along the ground.
    fn screen_up(cam: &GlobeCamera) -> DVec3 {
        let vertical = cam.up_axis();
        (cam.up - vertical * cam.up.dot(vertical)).normalize()
    }

    /// The bearing of the top of the screen, radians.
    fn screen_bearing(cam: &GlobeCamera) -> f64 {
        let (east, north, _) = cam.local_frame();
        let up = screen_up(cam);
        up.dot(east).atan2(up.dot(north))
    }

    /// Degrees between two angles, the short way.
    fn degrees_apart(a: f64, b: f64) -> f64 {
        let d = (a - b).rem_euclid(std::f64::consts::TAU);
        d.min(std::f64::consts::TAU - d).to_degrees()
    }

    /// Degrees the picture turned on the ground between two views: the angle
    /// of screen-up to where it was, carried along the shortest way.
    fn turned_on_the_ground(from: &GlobeCamera, to: &GlobeCamera) -> f64 {
        let carried = DQuat::from_rotation_arc(from.up_axis(), to.up_axis()) * screen_up(from);
        carried.angle_between(screen_up(to)).to_degrees()
    }

    /// Off straight down, radians.
    fn slant(cam: &GlobeCamera) -> f64 {
        cam.direction.cross(cam.up_axis()).length().asin()
    }

    /// Drags from the middle of the screen, 300 pixels toward `bearing` on it.
    fn pan(ctrl: &mut CameraController, bearing: f64, steps: u32) -> (f64, f64) {
        let along = |i: u32| {
            let r = 300.0 * f64::from(i) / f64::from(steps);
            (MIDDLE.0 + r * bearing.cos(), MIDDLE.1 + r * bearing.sin())
        };
        for i in 0..steps {
            ctrl.drag(along(i), along(i + 1), SCREEN);
        }
        along(steps)
    }

    /// Every pan worth trying from straight down: `check` gets the place, the
    /// controller after the pan, and where the pointer ended.
    fn after_each_pan(check: impl Fn(&str, CameraController, (f64, f64))) {
        let places = [
            (30.0, -40.0),
            (-35.0, 18.0),
            (10.0, 179.9),
            (-10.0, -179.9),
            (80.0, 10.0),
            (89.0, 0.0),
            (-88.5, 40.0),
        ];
        for (lat, lon) in places {
            for alt in [60_000.0, 600_000.0, 3_000_000.0] {
                for heading in [0.0, 1.0, 2.5, 4.0] {
                    for eighth in 0..8 {
                        let bearing = f64::from(eighth) * std::f64::consts::FRAC_PI_4;
                        for steps in [1, 12] {
                            let mut ctrl = straight_down(lat, lon, alt, heading);
                            let pointer = pan(&mut ctrl, bearing, steps);
                            let what = format!(
                                "{lat} N {lon} E, {alt} m, heading {heading}, \
                                 {steps} drags toward {bearing}"
                            );
                            check(&what, ctrl, pointer);
                        }
                    }
                }
            }
        }
    }

    /// On an ellipsoid the vertical does not turn with the eye about the
    /// centre, so a drag that turns the view as it turns the eye leaves it
    /// slanted, toward no side the hand chose.
    #[test]
    fn a_pan_keeps_a_view_straight_down() {
        after_each_pan(|what, ctrl, _| {
            let slant = slant(&ctrl.target);
            assert!(slant < 1e-9, "{what}: {slant} rad off straight down");
        });
    }

    /// Nor does a slow hand add up what each of its steps is too small to show.
    #[test]
    fn a_slow_pan_keeps_a_view_straight_down() {
        let mut ctrl = straight_down(30.0, -40.0, 60_000.0, 0.0);
        pan(&mut ctrl, 0.5, 3_000);
        let slant = slant(&ctrl.target);
        assert!(slant < 1e-9, "{slant} rad off straight down");
    }

    /// The same for a tilted one: a pan is no tilt and no roll.
    #[test]
    fn a_pan_keeps_a_tilted_view_as_tilted() {
        let mut ctrl = oblique_over(45f64.to_radians(), 6f64.to_radians(), 300_000.0);
        let (pitch, rolled) = (ctrl.target.pitch(), roll(&ctrl.target));
        for (from, to) in [((800.0, 700.0), (300.0, 500.0)); 5] {
            ctrl.drag(from, to, (1600.0, 900.0));
        }
        assert!((ctrl.target.pitch() - pitch).abs() < 1e-9);
        assert!((roll(&ctrl.target) - rolled).abs() < 1e-9);
    }

    /// The reported symptom: pan, then one wheel notch, and the map spins by a
    /// quarter or a half turn. North is what is held, except near a pole, where
    /// north itself turns as the eye moves: there it is the picture.
    #[test]
    fn a_zoom_after_a_pan_does_not_turn_the_view() {
        after_each_pan(|what, ctrl, pointer| {
            for delta in [1.0, -1.0, 0.1] {
                for at in [MIDDLE, pointer] {
                    let mut ctrl = ctrl.clone();
                    let before = ctrl.target;
                    ctrl.zoom(delta, at, SCREEN);
                    let after = &ctrl.target;
                    let polar = [&before, after]
                        .iter()
                        .any(|c| c.geodetic().lat.abs() > 75f64.to_radians());
                    let turned = if polar {
                        turned_on_the_ground(&before, after)
                    } else {
                        degrees_apart(screen_bearing(&before), screen_bearing(after))
                    };
                    assert!(
                        turned < 1.0,
                        "{what}: a zoom of {delta} at {at:?} turned it {turned} degrees"
                    );
                }
            }
        });
    }

    /// A whole zoom toward a point beside the pole, not only its first notch.
    #[test]
    fn a_long_zoom_beside_a_pole_does_not_turn_the_view() {
        for alt in [600_000.0, 3_000_000.0] {
            for pointer in [(940.0, 400.0), (400.0, 200.0), (640.0, 700.0)] {
                let mut ctrl = straight_down(89.0, 0.0, alt, 1.0);
                for notch in 0..20 {
                    let before = ctrl.target;
                    ctrl.zoom(1.0, pointer, SCREEN);
                    let turned = turned_on_the_ground(&before, &ctrl.target);
                    assert!(
                        turned < 1.0,
                        "from {alt} m at {pointer:?}, notch {notch} turned it {turned} degrees"
                    );
                }
            }
        }
    }

    /// Looking along the ground there is a horizon to steer by, and the bearing
    /// is what a zoom holds, beside a pole too.
    #[test]
    fn a_zoom_of_a_tilted_view_beside_a_pole_holds_the_bearing() {
        let mut ctrl = oblique_over(88f64.to_radians(), 0.0, 100_000.0);
        for _ in 0..5 {
            let before = ctrl.target.heading();
            ctrl.zoom(1.0, (300.0, 500.0), SCREEN);
            let turned = degrees_apart(before, ctrl.target.heading());
            assert!(turned < 1e-6, "turned {turned} degrees");
        }
    }

    /// A turn is about the vertical at the eye, so straight down stays
    /// straight down and a zoom after it has nothing to turn to.
    #[test]
    fn a_zoom_after_a_turn_does_not_turn_the_view() {
        for alt in [60_000.0, 600_000.0, 3_000_000.0] {
            for turn in [0.5, -2.0] {
                let mut ctrl = straight_down(30.0, -40.0, alt, 0.0);
                pan(&mut ctrl, 0.5, 12);
                let panned = ctrl.target;
                ctrl.rotate_heading(turn, SCREEN);
                let before = ctrl.target;
                assert!(slant(&before) < 1e-9, "{} rad off", slant(&before));
                let by = degrees_apart(screen_bearing(&panned), screen_bearing(&before));
                assert!((by - f64::abs(turn).to_degrees()).abs() < 0.1, "{by}");
                ctrl.zoom(1.0, MIDDLE, SCREEN);
                let turned = degrees_apart(screen_bearing(&before), screen_bearing(&ctrl.target));
                assert!(turned < 1.0, "from {alt} m: turned {turned} degrees");
            }
        }
    }

    /// The wheel while the globe still coasts, as drawn and at every frame.
    #[test]
    fn a_zoom_during_a_coast_does_not_turn_the_view() {
        for bearing in [0.0, 1.6, 3.9] {
            let mut ctrl = straight_down(30.0, -40.0, 600_000.0, 1.0);
            ctrl.press();
            let at = |i: u32| {
                let r = 12.0 * f64::from(i);
                (
                    MIDDLE.0 + r * f64::cos(bearing),
                    MIDDLE.1 + r * f64::sin(bearing),
                )
            };
            for i in 0..20 {
                ctrl.drag(at(i), at(i + 1), SCREEN);
                ctrl.advance(1.0 / 60.0);
            }
            ctrl.let_go();
            assert!(ctrl.is_coasting());
            for frame in 0..240 {
                if frame % 8 == 4 && frame < 60 {
                    ctrl.zoom(1.0, MIDDLE, SCREEN);
                }
                let before = ctrl.camera;
                ctrl.advance(1.0 / 60.0);
                let turned = turned_on_the_ground(&before, &ctrl.camera);
                assert!(turned < 0.2, "frame {frame} turned it {turned} degrees");
            }
            assert!(!ctrl.is_coasting());
        }
    }

    /// While the eye eases to where a pan left it the view is a hair off
    /// straight down. A compass must not follow that hair.
    #[test]
    fn the_heading_is_that_of_the_screen_while_a_pan_settles() {
        for alt in [600_000.0, 3_000_000.0] {
            let mut ctrl = straight_down(30.0, -40.0, alt, 1.0);
            pan(&mut ctrl, 0.5, 12);
            for frame in 0..120 {
                ctrl.advance(1.0 / 60.0);
                let (read, seen) = (ctrl.camera.heading(), screen_bearing(&ctrl.camera));
                assert!(
                    degrees_apart(read, seen) < 0.1,
                    "frame {frame} from {alt} m: reads {read}, shows {seen}"
                );
            }
        }
    }

    /// The height up to which [`NADIR_SLANT`] is said to cover what easing leaves.
    #[test]
    fn easing_after_a_wild_drag_stays_beside_the_nadir() {
        for lat in [0.0, 30.0, -60.0, 85.0] {
            for (from, to) in [
                ((40.0, 400.0), (1240.0, 400.0)),
                ((1240.0, 400.0), (40.0, 400.0)),
                ((640.0, 10.0), (640.0, 790.0)),
                ((640.0, 790.0), (640.0, 10.0)),
                ((215.0, 10.0), (1065.0, 790.0)),
            ] {
                let mut ctrl = straight_down(lat, -40.0, 4_000_000.0, 0.0);
                ctrl.drag(from, to, SCREEN);
                for frame in 0..60 {
                    ctrl.advance(1.0 / 60.0);
                    let slant = slant(&ctrl.camera);
                    assert!(slant < NADIR_SLANT, "{lat} N, frame {frame}: {slant} rad");
                }
            }
        }
    }

    /// A pose a host hands over may be slanted by a hair to any side. That
    /// hair is what gives way in levelling, not the picture.
    #[test]
    fn levelling_beside_the_nadir_keeps_the_screen_where_it_is() {
        for hair in [1e-5, 1e-4, 1e-3, 5e-3] {
            for side in 0..8 {
                let mut cam = straight_down(30.0, -40.0, 600_000.0, 1.0).target;
                let axis = DQuat::from_axis_angle(cam.direction, f64::from(side)) * cam.up;
                let lean = DQuat::from_axis_angle(axis, hair);
                (cam.direction, cam.up) = (lean * cam.direction, lean * cam.up);
                assert_eq!(cam.roll(), 0.0, "roll is heading here");
                let (before, slanted) = (cam, slant(&cam));
                cam.level();
                let turned = turned_on_the_ground(&before, &cam);
                assert!(turned < 0.1, "{hair} rad to side {side}: {turned} degrees");
                assert!(roll(&cam).abs() < 1e-6, "left rolled by {}", roll(&cam));
                assert!((slant(&cam) - slanted).abs() < 1e-9);
            }
        }
    }

    /// The point under the pointer stays there: a pan before does not cost
    /// the zoom its aim.
    #[test]
    fn a_zoom_after_a_pan_holds_the_point_in_the_middle() {
        after_each_pan(|what, mut ctrl, _| {
            let held = ctrl.pick(MIDDLE, SCREEN).unwrap();
            ctrl.zoom(1.0, MIDDLE, SCREEN);
            let to = (held - ctrl.target.position).normalize();
            let off = to.cross(ctrl.target.direction).length();
            assert!(off < 1e-6, "{what}: the point moved {off} rad");
        });
    }
}
