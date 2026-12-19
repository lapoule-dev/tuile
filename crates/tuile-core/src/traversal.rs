// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Screen-space-error driven tile selection — pure functions.
//!
//! [`traverse`] is synchronous and mutation-free: state (residency,
//! selection history) lives in the `GeometryServer` and enters here as
//! explicit inputs. Nothing is ever stored on tiles, which is what lets N
//! streaming sessions share one immutable tile arena (see
//! `docs/10-crate-core.md`, « Décisions tranchées »).

use crate::math::{Cone, Frustum, Occluder, Plane};
use crate::source::{Refine, TileId, TileTree};
use glam::{DMat4, DVec2, DVec3};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Monotone frame counter, injected by the caller (no clocks in the core).
pub type FrameNumber = u64;

/// One view of the scene. The traversal accepts SEVERAL views (visionOS
/// stereo, multi-viewport): selection is the union over views, priority
/// takes the best view per tile.
///
/// A symmetric perspective ([`ViewState::perspective`]) or a lens of four
/// angles ([`ViewState::from_fov`], a headset's asymmetric eye), with a
/// scale factor ([`ViewState::with_scale`]); orthographic projections are
/// post-v1 constructors.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(from = "ViewStateParams", into = "ViewStateParams")]
pub struct ViewState {
    position: DVec3,
    direction: DVec3,
    up: DVec3,
    viewport_px: DVec2,
    fovy_rad: f64,
    /// The four angles of a lens built by [`ViewState::from_fov`]; `None`
    /// for a symmetric perspective.
    fov: Option<Fov>,
    /// Physical pixels per logical point.
    scale: f64,
    // Derived at construction (like the reference implementations).
    frustum: Frustum,
    /// The focal's numerator in physical pixels: the viewport's height for a
    /// symmetric perspective, the sharper axis's pixels per tangent for a
    /// lens of four angles (whose denominator is then 1).
    sse_numerator_px: f64,
    sse_denominator: f64,
    /// The cosine of the angle between the forward axis and the screen's
    /// farthest corner (the field of view itself, not the culling margin's):
    /// every point on screen is at least this fraction of its distance deep.
    /// See [`ViewState::sse_depth`].
    cos_corner: f64,
    /// What this view casts for, when it is a casting view
    /// ([`ViewState::casting`]): its frustum is then the sun's box.
    casting: Option<Casting>,
    /// Radians it culls wider by on every side ([`ViewState::widened_by`]).
    widened: f64,
    /// How directions become image points: a plane, or a sphere
    /// ([`Projection`], L-8). [`Projection::Rectilinear`] is every view that
    /// does not say otherwise, and is what every view was before lenses.
    projection: Projection,
}

/// **L-8** — how a view's directions become image points, in the only terms
/// the selection consumes (`docs/24-camera-lens.md` §4).
///
/// The words "fisheye", "equidistant" and "millimetre" do not appear here:
/// `tuile-core` cannot depend on `tuile-camera`, and what the selection needs
/// from a fisheye is a **culling shape** and a **scale**. Which mapping a
/// person asked for is the camera's business; by the time it reaches here it
/// is two numbers (L-0).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum Projection {
    /// A plane. Points divide by depth, the field is a frustum, and this is
    /// what every view is unless a lens says otherwise.
    #[default]
    Rectilinear,
    /// A sphere. Points divide by distance, the field is a cone, and the
    /// field of view may pass 180° — which is the whole point.
    Radial {
        /// Half the field of view, radians: the largest angle from the
        /// forward axis the image holds anywhere in the frame. May exceed
        /// `π/2`; `π` is the whole sphere.
        half_angle_rad: f64,
        /// The image scale in **physical pixels per radian** at the centre
        /// of the image, raised to the largest scale anywhere in the field
        /// so that no part of the frame is under-refined, and by at most
        /// [`RADIAL_STRETCH_MAX`] (L-9).
        ///
        /// Not a focal length in pixels per unit of tangent: a radial
        /// projection has no tangent plane. The two agree only as the field
        /// narrows to nothing, which is a test.
        focal_px_per_rad: f64,
    },
}

impl Projection {
    /// Whether this is the projection every view has unless a lens says
    /// otherwise — the test `serde` skips the field on, so a view with no
    /// lens crosses a wire as the bytes it always crossed as (L-4).
    pub fn is_rectilinear(&self) -> bool {
        matches!(self, Projection::Rectilinear)
    }
}

/// **L-9** — how much extra detail a radial projection's stretch may buy, as
/// a multiple of the scale at the centre of the image.
///
/// A radial mapping does not stretch the image evenly. An equidistant
/// fisheye magnifies the rim tangentially by `θ / sin θ`, which *diverges* as
/// the field approaches 360°; a stereographic one magnifies it radially by
/// `1 / cos²(θ/2)`, which diverges there too. Pricing every tile at the rim's
/// scale would refine the middle of the frame — where most of the picture is
/// — for detail only the rim could ever show, and at 170° stereographic that
/// factor is 131.
///
/// So the price is the centre's scale raised to the largest scale anywhere
/// in the field, by a factor of four at the most: two levels, capped at four
/// for the same reason `BLUR_RELIEF_MAX` is (L-7) — past two levels the
/// estimate is no longer worth what it gives away. What it gives away here is
/// the rim of a very wide field, **under-refined rather than absent**: the
/// cone still selects it (L-8), so it is coarser ground and never no ground.
pub const RADIAL_STRETCH_MAX: f64 = 4.0;

/// The least depth a tile's screen-space error is priced at, metres: the
/// culling frustum's near plane. Only a volume the eye is inside, or one
/// grazing it, reaches it; its error is then huge and it always refines,
/// as with the distance's own clamp.
pub const SSE_NEAR_DEPTH: f64 = 0.05;

/// `cos` of the angle whose tangents along the two screen axes are `x` and
/// `y`: `1 / √(1 + x² + y²)`.
fn cos_of_corner(x: f64, y: f64) -> f64 {
    1.0 / (1.0 + x * x + y * y).sqrt()
}

/// A lens's field of view as four angles, radians, OpenXR's convention:
/// `left` and `down` negative, `right` and `up` positive (spec §13.1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Fov {
    /// The left edge, negative.
    pub left: f64,
    /// The right edge, positive.
    pub right: f64,
    /// The top edge, positive.
    pub up: f64,
    /// The bottom edge, negative.
    pub down: f64,
}

impl Fov {
    /// The symmetric lens of a vertical field of view and an aspect
    /// (width over height).
    pub fn symmetric(fovy_rad: f64, aspect: f64) -> Fov {
        let half = fovy_rad / 2.0;
        let side = libm::atan(aspect * libm::tan(half));
        Fov {
            left: -side,
            right: side,
            up: half,
            down: -half,
        }
    }
}

/// The serializable construction parameters of a [`ViewState`]: what crosses
/// a wire and a tape (spec §15.3). A symmetric perspective, or a lens of four
/// angles (`fov`), at a display scale.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ViewStateParams {
    pub position: DVec3,
    pub direction: DVec3,
    pub up: DVec3,
    pub viewport_px: DVec2,
    /// The vertical field of view; for a lens of four angles, its vertical
    /// extent.
    pub fovy_rad: f64,
    /// The four angles of an asymmetric lens (a headset's eye); `None` for a
    /// symmetric perspective.
    #[serde(default)]
    pub fov: Option<Fov>,
    /// Physical pixels per logical point; 1 when unsaid.
    #[serde(default = "unit_scale")]
    pub scale: f64,
    /// What casts a shadow into the view, selected with what it sees
    /// ([`ViewState::casting`]); none when unsaid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub casting: Option<Casting>,
    /// Radians the view culls wider by on every side
    /// ([`ViewState::widened_by`]); 0 when unsaid.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub widened: f64,
    /// How directions become image points (L-8); rectilinear when unsaid,
    /// and then not written at all — a view with no lens crosses a wire as
    /// the bytes it always crossed as (L-4).
    #[serde(default, skip_serializing_if = "Projection::is_rectilinear")]
    pub projection: Projection,
}

/// What casts a shadow into a view, for [`ViewState::casting`]: the sun,
/// and how far from the eye shadows are drawn
/// ([`crate::sun_map::shadow_reach`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Casting {
    /// Unit vector toward the sun, ECEF.
    pub to_sun: DVec3,
    /// How far from the eye shadows are drawn, metres.
    pub reach: f64,
    /// How far up the sun's rays from the ground seen a caster is selected,
    /// metres ([`crate::sun_map::casters_sweep`]): under a low sun a range
    /// shades ground much farther from it than shadows need be drawn from
    /// the eye. None: as far as `reach`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep: Option<f64>,
    /// The depth casters are priced at, metres, in steps about it by their
    /// distance ([`crate::sun_map::caster_depth`]): how finely relief casts
    /// then hardly depends on where the eye is, and a shadow does not jump
    /// as the eye nears its ridge. What is on screen is
    /// priced by the camera's own view too, and is as fine as either asks.
    /// None: as the camera prices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priced_at: Option<f64>,
}

pub use crate::sun_map::CASTING_RELIEF_M;

fn unit_scale() -> f64 {
    1.0
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

impl ViewStateParams {
    /// A symmetric perspective at scale 1.
    pub fn perspective(
        position: DVec3,
        direction: DVec3,
        up: DVec3,
        viewport_px: DVec2,
        fovy_rad: f64,
    ) -> Self {
        Self {
            position,
            direction,
            up,
            viewport_px,
            fovy_rad,
            fov: None,
            scale: 1.0,
            casting: None,
            widened: 0.0,
            projection: Projection::Rectilinear,
        }
    }
}

impl From<ViewStateParams> for ViewState {
    fn from(p: ViewStateParams) -> Self {
        let view = match (p.projection, p.fov) {
            (
                Projection::Radial {
                    half_angle_rad,
                    focal_px_per_rad,
                },
                _,
            ) => Self::radial(
                p.position,
                p.direction,
                p.up,
                p.viewport_px,
                half_angle_rad,
                focal_px_per_rad,
            ),
            (Projection::Rectilinear, Some(fov)) => {
                Self::from_fov(p.position, p.direction, p.up, p.viewport_px, fov)
            }
            (Projection::Rectilinear, None) => {
                Self::perspective(p.position, p.direction, p.up, p.viewport_px, p.fovy_rad)
            }
        };
        let view = view.with_scale(p.scale).widened_by(p.widened);
        match p.casting {
            Some(casting) => view.casting(casting),
            None => view,
        }
    }
}

impl From<ViewState> for ViewStateParams {
    fn from(v: ViewState) -> Self {
        Self {
            position: v.position,
            direction: v.direction,
            up: v.up,
            viewport_px: v.viewport_px,
            fovy_rad: v.fovy_rad,
            fov: v.fov,
            scale: v.scale,
            casting: v.casting,
            widened: v.widened,
            projection: v.projection,
        }
    }
}

/// How much wider than the screen the culling frustum is, as a fraction of the
/// field of view.
///
/// **The reference implementation has no such margin, and is right not to.**
/// Cesium culls against `frameState.cullingVolume` — the exact frustum of the
/// frame being drawn (`QuadtreePrimitive.js:1189`, `GlobeSurfaceTileProvider`'s
/// `computeTileVisibility`) — and culls *harder* still, dropping tiles buried
/// in fog. It can afford the exact frustum because it traverses synchronously,
/// on the render thread, inside the same frame: its selection cannot lag its
/// camera by even one frame.
///
/// Ours can. The geometry server is asynchronous by design — that is what lets
/// the same engine answer over a WebSocket — so every selection describes a
/// camera at least one round trip old. Zoom out quickly and the frustum's
/// footprint on the ground grows faster than the selection describing it: the
/// difference is ground nobody selected, and unselected ground is not drawn
/// dark, it is not drawn at all. Reproduced by pressing `F` (which freezes the
/// selection while the projection keeps following the camera) and zooming: the
/// drawn area is exactly the old footprint, with a black ring around it whose
/// width is proportional to how fast the camera moved.
///
/// So this margin buys latency, not visibility. It is compensation for an
/// architectural difference, and it should shrink back toward zero once a
/// missing tile can be filled in place rather than left unselected.
///
/// The cost is quadratic in the angle: +25 % of field of view is roughly +55 %
/// of tiles selected at the same depth. That is the price of the trade, stated
/// so nobody has to rediscover it.
pub const CULL_MARGIN: f64 = 0.25;

impl ViewState {
    /// Builds a view from a symmetric perspective camera. `direction` and
    /// `up` need not be normalized. Everything in f64, ECEF.
    pub fn perspective(
        position: DVec3,
        direction: DVec3,
        up: DVec3,
        viewport_px: DVec2,
        fovy_rad: f64,
    ) -> Self {
        let direction = direction.normalize();
        let up = up.normalize();
        let aspect = (viewport_px.x / viewport_px.y).max(1e-6);
        let view = glam::dcamera::rh::view::look_to_mat4(position, direction, up);
        // Near/far only bound the culling frustum, not the LOD logic; keep
        // them generous (geospatial scenes span centimeters to planets).
        //
        // The *angle* is widened by [`CULL_MARGIN`]; the field of view kept in
        // `fovy_rad` is not, and neither is `sse_denominator` below. Widening
        // the margin must change what is selected, never how finely it is
        // divided — an inflated fov in the screen-space error would silently
        // coarsen the whole globe.
        let proj = glam::dcamera::rh::proj::directx::perspective(
            (fovy_rad * (1.0 + CULL_MARGIN)).min(std::f64::consts::PI * 0.98),
            aspect,
            0.05,
            1.0e10,
        );
        Self {
            position,
            direction,
            up,
            viewport_px,
            fovy_rad,
            fov: None,
            scale: 1.0,
            frustum: Frustum::from_view_proj(&(proj * view)),
            sse_numerator_px: viewport_px.y,
            sse_denominator: 2.0 * libm::tan(fovy_rad / 2.0),
            cos_corner: {
                let up = libm::tan(fovy_rad / 2.0).abs();
                cos_of_corner(aspect * up, up)
            },
            casting: None,
            widened: 0.0,
            projection: Projection::Rectilinear,
        }
    }

    /// A view through a lens of four angles (D-A7): a headset's eye, whose
    /// frustum is not symmetric. Stub: the vertical extent only.
    pub fn from_fov(
        position: DVec3,
        direction: DVec3,
        up: DVec3,
        viewport_px: DVec2,
        fov: Fov,
    ) -> Self {
        let direction = direction.normalize();
        let up = up.normalize();
        let view = glam::dcamera::rh::view::look_to_mat4(position, direction, up);
        // Each angle is widened by the culling margin, as `perspective`
        // widens its field of view; the focal below is not.
        let limit = std::f64::consts::FRAC_PI_2 * 0.98;
        let widened = |a: f64| libm::tan((a * (1.0 + CULL_MARGIN)).clamp(-limit, limit));
        let proj = off_center_rh(
            widened(fov.left),
            widened(fov.right),
            widened(fov.down),
            widened(fov.up),
            0.05,
            1.0e10,
        );
        // The focal of the sharper axis, so that neither is under-refined.
        let across = viewport_px.x / (libm::tan(fov.right) - libm::tan(fov.left));
        let high = viewport_px.y / (libm::tan(fov.up) - libm::tan(fov.down));
        Self {
            position,
            direction,
            up,
            viewport_px,
            fovy_rad: fov.up - fov.down,
            fov: Some(fov),
            scale: 1.0,
            frustum: Frustum::from_view_proj(&(proj * view)),
            sse_numerator_px: across.max(high),
            sse_denominator: 1.0,
            cos_corner: cos_of_corner(
                libm::tan(fov.left).abs().max(libm::tan(fov.right).abs()),
                libm::tan(fov.up).abs().max(libm::tan(fov.down).abs()),
            ),
            casting: None,
            widened: 0.0,
            projection: Projection::Rectilinear,
        }
    }

    /// **L-8, L-9** — a view whose directions map to the image by distance
    /// and not by depth: the core's half of a fisheye
    /// (`docs/24-camera-lens.md` §4).
    ///
    /// `half_angle_rad` is the largest angle from the forward axis the image
    /// holds anywhere in the frame; it may pass `π/2`, which is what no
    /// rectilinear lens can do, and `π` is the whole sphere.
    /// `focal_px_per_rad` is the image's scale in physical pixels per radian
    /// (L-9), which the camera computes from the mapping it was asked for —
    /// this constructor knows nothing about equidistant or stereographic,
    /// and must not (L-0).
    ///
    /// The frustum this keeps is **not this view's field**, and nothing
    /// culls by it: [`ViewState::sees`] asks the cone. It is the frustum of
    /// the widest rectilinear view that still means anything, kept so that
    /// [`ViewState::frustum`] answers a renderer that wants planes, and
    /// documented as a lie at [`ViewState::frustum`] itself.
    pub fn radial(
        position: DVec3,
        direction: DVec3,
        up: DVec3,
        viewport_px: DVec2,
        half_angle_rad: f64,
        focal_px_per_rad: f64,
    ) -> Self {
        let direction = direction.normalize();
        let up = up.normalize();
        let half_angle_rad = if half_angle_rad.is_finite() {
            half_angle_rad.clamp(1e-6, std::f64::consts::PI)
        } else {
            std::f64::consts::FRAC_PI_2
        };
        let focal_px_per_rad = if focal_px_per_rad.is_finite() && focal_px_per_rad > 0.0 {
            focal_px_per_rad
        } else {
            // A scale that is not a number is no scale; one pixel a radian
            // refines nothing, which is visibly wrong rather than quietly
            // catastrophic.
            1.0
        };
        Self {
            position,
            direction,
            up,
            viewport_px,
            fovy_rad: 2.0 * half_angle_rad,
            fov: None,
            scale: 1.0,
            frustum: bounding_frustum(position, direction, up, half_angle_rad),
            // L-9: the price is `error · focal_px_per_rad / distance`, which
            // is this numerator over this denominator — so
            // `screen_space_error` needs no branch at all, and `focal_px`
            // reads the radial scale in logical pixels as it reads the
            // rectilinear one.
            sse_numerator_px: focal_px_per_rad,
            sse_denominator: 1.0,
            // Never read: `sse_depth` prices a radial view by distance and
            // returns before the floor. Kept meaningful rather than 1.0 so
            // that a future reader is not misled.
            cos_corner: libm::cos(half_angle_rad.min(std::f64::consts::FRAC_PI_2)),
            casting: None,
            widened: 0.0,
            projection: Projection::Radial {
                half_angle_rad,
                focal_px_per_rad,
            },
        }
    }

    /// The same view on a display of `scale` physical pixels per logical
    /// point (a browser's `devicePixelRatio`, a phone's 3): the focal, and
    /// so the screen-space error, is counted in logical pixels (D-L1), so a
    /// scale change at constant logical size changes no need. 1 by default.
    pub fn with_scale(mut self, scale: f64) -> Self {
        self.scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        self
    }

    /// Whether `other` is this very view: the same pose, lens, viewport and
    /// scale, bit for bit. Everything else a view holds is derived from
    /// those, so two views that are the same here select the same tiles.
    pub fn same_as(&self, other: &ViewState) -> bool {
        self.position == other.position
            && self.direction == other.direction
            && self.up == other.up
            && self.viewport_px == other.viewport_px
            && self.fovy_rad == other.fovy_rad
            && self.fov == other.fov
            && self.scale == other.scale
            && self.projection == other.projection
    }

    /// The focal length in logical pixels per unit of tangent (spec §13.2):
    /// `max(w / (tan r − tan l), h / (tan u − tan d)) / scale`; for a
    /// symmetric perspective, `h / (2 tan(fovy / 2)) / scale`.
    pub fn focal_px(&self) -> f64 {
        self.sse_numerator_px / self.scale / self.sse_denominator
    }

    pub fn position(&self) -> DVec3 {
        self.position
    }

    /// Where the eye is looking, normalized.
    pub fn direction(&self) -> DVec3 {
        self.direction
    }

    /// How central a sphere (`center`, `radius`) is on the screen, in
    /// `[0, 1]`: 1 when its projected footprint covers the screen's centre,
    /// falling linearly with the distance from the centre to the nearest
    /// point of its footprint, normalised by the screen's half-diagonal,
    /// to 0 at the corners and beyond (and behind the eye). Measured in
    /// tangents of the view's axis, the pinhole's screen plane: a
    /// footprint's distance is its centre's lateral offset less its radius,
    /// over its depth.
    pub fn screen_centrality(&self, center: DVec3, radius: f64) -> f64 {
        let to = center - self.position;
        let depth = to.dot(self.direction);
        if to.length() <= radius {
            return 1.0;
        }
        if depth <= 0.0 {
            return 0.0;
        }
        let lateral = (to - self.direction * depth).length();
        let off = (lateral - radius).max(0.0) / depth;
        let fov = self.fov.unwrap_or_else(|| {
            Fov::symmetric(self.fovy_rad, self.viewport_px.x / self.viewport_px.y)
        });
        let h = libm::tan(fov.left.abs().max(fov.right.abs()));
        let v = libm::tan(fov.up.abs().max(fov.down.abs()));
        let half_diagonal = (h * h + v * v).sqrt();
        if half_diagonal <= 0.0 || !half_diagonal.is_finite() {
            return 1.0;
        }
        (1.0 - off / half_diagonal).clamp(0.0, 1.0)
    }

    /// The view's six planes.
    ///
    /// **For a radial view this is not the field** and nothing culls by it:
    /// a cone wider than `π/2` has no bounding frustum at all, so what comes
    /// back is the 80° frustum of `bounding_frustum`. Ask
    /// [`ViewState::sees`], which asks the projection.
    pub fn frustum(&self) -> &Frustum {
        &self.frustum
    }

    /// How this view's directions become image points (L-8).
    pub fn projection(&self) -> Projection {
        self.projection
    }

    /// **L-8** — the field of a radial view as the shape it is: the cone
    /// about the forward axis, widened by [`CULL_MARGIN`] as every field of
    /// view is, plus whatever [`ViewState::widened_by`] added, clamped to
    /// the whole sphere. `None` for a rectilinear view, whose field is its
    /// frustum.
    pub fn cone(&self) -> Option<Cone> {
        match self.projection {
            Projection::Rectilinear => None,
            Projection::Radial { half_angle_rad, .. } => Some(Cone {
                apex: self.position,
                axis: self.direction,
                half_angle_rad: (half_angle_rad * (1.0 + CULL_MARGIN) + self.widened)
                    .min(std::f64::consts::PI),
            }),
        }
    }

    /// **L-8** — whether this view holds any part of `volume`
    /// (`docs/24-camera-lens.md`).
    ///
    /// The *view* decides what it sees, not its frustum, because a view's
    /// field is not always a frustum: a radial projection's field is a cone,
    /// and four planes through the eye cannot bound a field wider than 180°
    /// at all. Asking the view is what lets the shape change in one place.
    ///
    /// For a rectilinear view this is exactly the
    /// `volume.intersects_frustum(view.frustum())` it replaced — bit for
    /// bit, by test. Conservative in every shape: `false` only when the
    /// volume is certainly outside. It says nothing about the planet
    /// standing in the way, which is the [`Occluder`]'s own question.
    pub fn sees(&self, volume: &crate::math::BoundingVolume) -> bool {
        match self.cone() {
            Some(cone) => volume.intersects_cone(&cone),
            None => volume.intersects_frustum(&self.frustum),
        }
    }

    /// The view's up, normalized.
    pub fn up(&self) -> DVec3 {
        self.up
    }

    /// The screen's half angles, radians, horizontal then vertical: the
    /// field of view itself, not the culling margin's (the larger side of
    /// an asymmetric lens).
    pub fn half_angles(&self) -> (f64, f64) {
        // A radial field has no corner and no two axes: the same half angle
        // every way out of the centre, which is what a circle is.
        if let Projection::Radial { half_angle_rad, .. } = self.projection {
            return (half_angle_rad, half_angle_rad);
        }
        match self.fov {
            Some(f) => (
                f.left.abs().max(f.right.abs()),
                f.up.abs().max(f.down.abs()),
            ),
            None => {
                let half = self.fovy_rad / 2.0;
                let aspect = (self.viewport_px.x / self.viewport_px.y).max(1e-6);
                (libm::atan(aspect * libm::tan(half)), half)
            }
        }
    }

    /// The view that selects what casts a shadow into this one: priced as
    /// this one prices (the same eye, focal and depth floor, so a caster
    /// is drawn as finely as it would be on screen), culled by this one's
    /// volume out to `casting.reach` swept toward the sun, as far as
    /// `casting.sweep` — every plane
    /// that faces away from the sun moved out by what the sweep reaches,
    /// [`CASTING_RELIEF_M`] of relief over the sine of the sun's elevation
    /// ([`crate::sun_map::casting_extension`]). What it holds is the ground
    /// this view shows and whatever stands between that ground and the
    /// sun: a ridge above the frame, a peak beside it, the slope behind the
    /// camera when the sun is at its back — and little else, so that the
    /// off-screen tiles it adds are the casters, not the surroundings.
    ///
    /// Traversed with the view itself (several views are a union), it adds
    /// the relief that shades the ground seen without being on screen,
    /// which the sun's map is drawn from. Selected from what the camera
    /// sees alone, that relief enters the map as the camera turns to it
    /// and leaves it as the camera turns away: its shadow appears and
    /// vanishes from one frame to the next, cut straight at the tile's
    /// edge.
    ///
    /// Unchanged when the sun is at or below the eye's horizon, when
    /// `casting.reach` is not a distance, or when there is no sun to look
    /// from: nothing casts.
    /// **A radial view does not cast.** The sweep above moves six planes
    /// out toward the sun, and a cone has no planes and no far bound: the
    /// box that holds "the ground this view shows, and whatever stands
    /// between that ground and the sun" is not expressible over a field that
    /// may be the whole sphere. Rather than guess a shape, a fisheye keeps
    /// its own cone and casts nothing extra, exactly as a view whose sun is
    /// below the horizon does. What that costs is a shadow from a caster
    /// *outside* the image; what is in the image is selected by the cone and
    /// still shades. Stated in `docs/24-camera-lens.md` §6, and no ground
    /// goes missing for it.
    pub fn casting(mut self, casting: Casting) -> Self {
        if !self.projection.is_rectilinear() {
            return self;
        }
        let Some(to_sun) = casting.to_sun.try_normalize() else {
            return self;
        };
        let reach = casting.reach;
        if !(reach.is_finite() && reach > 0.0) {
            return self;
        }
        // Nothing to reach toward: the sun at or below the eye's horizon.
        let extension = match casting.sweep.filter(|sweep| sweep.is_finite()) {
            Some(sweep) => crate::sun_map::sweep_extension(to_sun, self.position, sweep.max(reach)),
            None => crate::sun_map::casting_extension(to_sun, self.position, reach),
        };
        if extension <= 0.0 {
            return self;
        }
        let mut frustum = self.frustum;
        // Shadows are drawn out to the reach: the far plane stands there.
        let direction = self.direction.normalize();
        frustum.planes[5] = Plane {
            normal: -direction,
            d: direction.dot(self.position) + reach,
        };
        // The sweep: a point of the volume moved up to `extension` toward
        // the sun still satisfies every plane facing the sun, and fails a
        // plane facing away by at most the extension's part along its
        // normal — which that plane gives up.
        for plane in &mut frustum.planes {
            let along = plane.normal.dot(to_sun);
            if along < 0.0 {
                plane.d -= extension * along;
            }
        }
        self.frustum = frustum;
        self.casting = Some(casting);
        self
    }

    /// What this view casts for, when it is a casting view.
    pub fn casts(&self) -> Option<Casting> {
        self.casting
    }

    /// The same view culling `extra` radians wider on every side
    /// (`docs/explorations/budget-preload-by-expected-value.md` §2.2 a): a
    /// predicted pose's frustum widened by its spread. Only what is culled
    /// changes, never how finely a tile is priced: the focal, the depth
    /// floor and the field of view kept are this view's.
    pub fn widened_by(&self, extra: f64) -> ViewState {
        let extra = if extra.is_finite() {
            extra.max(0.0)
        } else {
            0.0
        };
        // A casting view culls by the sun's box, which a field of view
        // widened by a spread does not describe: the box stays.
        if extra == 0.0 || self.casting.is_some() {
            return *self;
        }
        // A radial field is a cone, and widening a cone is widening one
        // angle: `cone()` reads `widened`, so there is no frustum to rebuild
        // and no limit at `π/2` to respect.
        if !self.projection.is_rectilinear() {
            return ViewState {
                widened: extra,
                ..*self
            };
        }
        let limit = std::f64::consts::FRAC_PI_2 * 0.98;
        let (h, v) = self.half_angles();
        let wide = |a: f64| (a * (1.0 + CULL_MARGIN) + extra).min(limit);
        let (th, tv) = (libm::tan(wide(h)), libm::tan(wide(v)));
        let view = glam::dcamera::rh::view::look_to_mat4(self.position, self.direction, self.up);
        let proj = off_center_rh(-th, th, -tv, tv, 0.05, 1.0e10);
        ViewState {
            frustum: Frustum::from_view_proj(&(proj * view)),
            widened: extra,
            ..*self
        }
    }

    /// The classic SSE metric:
    /// `geometricError × viewportHeight / (distance × 2 tan(fovy/2))`.
    ///
    /// The distance clamp (1e-7) matches the reference implementations: a
    /// camera inside the bounding volume sees a huge-but-finite error and
    /// always refines.
    pub fn screen_space_error(&self, geometric_error: f64, distance: f64) -> f64 {
        // At scale 1 the division is exact: a symmetric view's error is the
        // same, bit for bit, as before lenses had a scale.
        (geometric_error * (self.sse_numerator_px / self.scale))
            / (distance.max(1e-7) * self.sse_denominator)
    }

    /// The depth a tile's screen-space error is priced at: the nearest point
    /// of its bounding volume along the view's forward axis (Laurent,
    /// 2026-11-24), not its distance to the eye.
    ///
    /// **Why depth.** A perspective projection divides by depth: two
    /// patches of ground at one depth are drawn the same size wherever they
    /// sit across the screen. Priced by the distance to the eye, the level
    /// changes in rings round the camera, and a layer stands half ready in
    /// arcs; priced by depth, the level changes in straight bands parallel
    /// to the screen, and the screen's edges are as sharp as its middle at
    /// the same depth — finer than the distance gave them, which is the cost
    /// (a few more tiles at the edges, never fewer anywhere: the depth is
    /// never more than the distance).
    ///
    /// **The floor under it.** A volume that straddles the plane of the eye
    /// — the ground under a camera looking at the horizon — has a nearest
    /// depth at or below zero, and pricing it there would refine it to the
    /// bottom of its tree for ground nobody sees. Every point *on screen* is
    /// at least `cos(corner)` of its distance deep, the corner being the
    /// screen's farthest from the axis; the volume's on-screen points are at
    /// least its distance away, so its on-screen depth is at least
    /// `distance · cos(corner)`. That is the floor: it bounds what a
    /// straddling volume costs to `1 / cos(corner)` times the distance's
    /// price (1.2 on a desktop's 60°, 2.1 on a headset's eye), and it never
    /// raises the depth of a volume that lies on screen, which is already
    /// that deep. [`SSE_NEAR_DEPTH`] stands under both, for an eye inside
    /// the volume.
    ///
    /// **Behind the eye**, a volume whose farthest depth is at or below zero
    /// keeps its distance: it is culled anyway, and a frustum's margin or a
    /// disabled cull is all that brings it here.
    ///
    /// Each view prices with its own depth: a stereo rig's need is the
    /// largest over its eyes (the traversal's `max`).
    pub fn sse_depth(&self, volume: &crate::math::BoundingVolume) -> f64 {
        // **L-9 — a radial projection prices by distance, not by depth.**
        // The depth rule above follows from the perspective divide: a plane
        // divides by depth, so two patches at one depth draw the same size
        // wherever they sit across the screen. A sphere does not. It maps a
        // *direction* to a radius, so a patch's drawn size depends on its
        // distance and on nothing else, and the right price is the distance.
        //
        // This removes machinery rather than adding it: no `cos_corner`
        // floor (there is no corner — the field is a circle), and no
        // straddling case (a distance is never negative), so the two
        // paragraphs of reasoning under the depth rule do not apply and the
        // one line here is the whole of it.
        if !self.projection.is_rectilinear() {
            return volume.distance_to_point(self.position).max(SSE_NEAR_DEPTH);
        }
        // A casting view's own, when it states one.
        if let Some(at) = self
            .casting
            .and_then(|c| c.priced_at)
            .filter(|at| *at > 0.0)
        {
            let away = volume.distance_to_point(self.position);
            let at = crate::sun_map::caster_depth(at, away);
            return at.max(SSE_NEAR_DEPTH);
        }
        let distance = volume.distance_to_point(self.position);
        let (near, far) = volume.depth_range(self.position, self.direction);
        if far <= 0.0 {
            return distance;
        }
        near.max(distance * self.cos_corner).max(SSE_NEAR_DEPTH)
    }
}

/// The frustum of the widest rectilinear view that still means anything,
/// for a radial view that has to answer [`ViewState::frustum`].
///
/// A cone of more than `π/2` has **no** bounding frustum — four planes
/// through the eye bound at most a wedge — so past 80° this returns the 80°
/// frustum and is simply not the field. Nothing culls by it (L-8 moved every
/// cull behind [`ViewState::sees`]); it exists for a renderer that asks for
/// planes, and for the depth range a rasteriser needs.
fn bounding_frustum(position: DVec3, direction: DVec3, up: DVec3, half_angle_rad: f64) -> Frustum {
    let limit = 80.0_f64.to_radians();
    let t = libm::tan(half_angle_rad.min(limit));
    let view = glam::dcamera::rh::view::look_to_mat4(position, direction, up);
    Frustum::from_view_proj(&(off_center_rh(-t, t, -t, t, 0.05, 1.0e10) * view))
}

/// A right-handed off-centre perspective projection, depth 0..1, from the
/// tangents of its four edges (`left` and `bottom` negative): the
/// asymmetric generalisation of `DMat4::perspective_rh`.
fn off_center_rh(left: f64, right: f64, bottom: f64, top: f64, near: f64, far: f64) -> DMat4 {
    let r = far / (near - far);
    DMat4::from_cols(
        glam::DVec4::new(2.0 / (right - left), 0.0, 0.0, 0.0),
        glam::DVec4::new(0.0, 2.0 / (top - bottom), 0.0, 0.0),
        glam::DVec4::new(
            (right + left) / (right - left),
            (top + bottom) / (top - bottom),
            r,
            -1.0,
        ),
        glam::DVec4::new(0.0, 0.0, r * near, 0.0),
    )
}

/// Selection configuration. Names and defaults follow the reference
/// implementations so behaviour is comparable.
#[derive(Clone)]
pub struct Config {
    /// Refine a tile when its SSE exceeds this (pixels). Default 16.
    pub maximum_screen_space_error: f64,
    /// REPLACE hold-until-ready: never show holes during refinement.
    pub forbid_holes: bool,
    /// Refine every visible tile as finely as the **nearest** one.
    ///
    /// Off (the default) is the interactive contract: detail follows distance,
    /// so a device's budget goes where the eye is. On is the batch-render
    /// contract: the whole frame is equally close to the viewer of the
    /// *image*, and a distance-graded frame shows its LOD boundaries — mesh
    /// density steps, imagery capture seams — as visible walls across the
    /// ground.
    ///
    /// Implemented by pricing every tile's screen-space error at one shared
    /// distance: the distance to the nearest existing content under the
    /// camera, found by a greedy root-to-leaf descent before the traversal.
    /// Bounded by [`Config::uniform_detail_radius`].
    pub uniform_detail: bool,
    /// How far the uniform zone reaches, as a multiple of the nearest-content
    /// distance.
    ///
    /// Threshold precision, not concentric and not boundless: within
    /// `radius × d_near` every tile is priced at `d_near` — uniformly fine
    /// where the eye is, no LOD wall anywhere in the foreground. Beyond, the
    /// effective distance is `d − (radius − 1)·d_near`: continuous at the
    /// threshold (no visible ring), concentric degradation past it, so the
    /// cost is a disc around the camera instead of the whole frustum to the
    /// horizon — pricing the entire horizon at the near level was measured to
    /// select for minutes of fetching on one frame. `f64::INFINITY` restores
    /// the unbounded decree.
    pub uniform_detail_radius: f64,
    /// The width of the deadband around [`Self::maximum_screen_space_error`],
    /// as a fraction of it. Default 0.15; zero restores the bare comparison.
    ///
    /// **In a session it is the budget's specification's**
    /// (`Params::level_margin_permille`, Laurent 2026-11-24): the geometry
    /// server sets it from the specification in force on every step, so it
    /// is re-specified at runtime with the rest of the policy; this field's
    /// own value is for a traversal run on its own.
    ///
    /// **Why a bare comparison is not enough.** `sse > τ` has no memory, so a
    /// tile whose error sits at τ splits on one frame, merges on the next, and
    /// splits again — for as long as the camera keeps it there. Two levels of
    /// the same ground carry two different mosaics, so the surface changes
    /// colour every frame. Seen on the Mediterranean, 19 September 2026: a
    /// staircase of tiles along the coast, each a slightly different blue,
    /// flickering. Over water it is glaring because the ground is otherwise
    /// featureless and nothing hides the step.
    ///
    /// The cure is to make the decision sticky. A tile drawn at this level last
    /// frame must get clearly *worse* than τ before it splits; a tile already
    /// split must get clearly *better* before it merges back. Between the two
    /// thresholds nothing moves, which is the whole point — the band has to be
    /// wider than the frame-to-frame jitter of the error, and 15 % is.
    ///
    /// The previous frame is read from `chosen_before`: the tiles the traversal
    /// *chose* at their own level under the previous views, not the tiles it
    /// drew. A tile drawn only as a stand-in — a REPLACE held while its
    /// children load — was not chosen, and must not turn sticky: it would stop
    /// refining for good once its children arrived, and whether it ever stood
    /// in depends on the order tiles arrive in, which made a frame a function
    /// of the network (a parent at level 17 against its four children at 18,
    /// run to run). On the first frame that set is empty and there is nothing
    /// to be sticky about, so the bare comparison is used — otherwise every
    /// first frame would select one level finer than every subsequent one.
    pub refine_hysteresis: f64,
    /// Whether to drop tiles no view can see. Off is a diagnostic, not a mode.
    ///
    /// A culled tile is reported *ready* so that it never holds up an ancestor's
    /// REPLACE — which is right when it is genuinely invisible, and is a hole
    /// punched clean through the globe when it is not: the ancestor is released
    /// on the strength of a child that then draws nothing. Culling is therefore
    /// the first thing to rule out when geometry goes missing, and ruling it out
    /// by measurement rather than by reading the frustum test is worth a flag.
    pub cull: bool,
    /// Whether to drop tiles the dataset's own occluder hides — the far side of
    /// a planet, in practice. Ignored by a tree that has no occluder.
    ///
    /// A flag for the same reason `cull` is one: when ground goes missing, the
    /// two things that can make ground disappear without anyone asking must be
    /// switchable off, one at a time, so the answer comes from a measurement
    /// rather than from re-reading the geometry.
    pub horizon_culling: bool,
    /// How many not-yet-drawable descendants a held REPLACE will wait for
    /// before giving up on them and asking for itself instead.
    ///
    /// A hold asks for everything the traversal would like to end up with. On a
    /// deep zoom that is the whole subtree: measured at seven kilometres, 1156
    /// outstanding requests against 117 tiles actually selected. Draining that
    /// sixty-four at a time, with each terrain tile awaiting its own imagery
    /// mosaic, took about seven seconds — seven seconds of black ground, since
    /// nothing in the subtree covers it until the last of it arrives.
    ///
    /// Past this many, the subtree's requests are dropped and the coarse
    /// ancestor is fetched instead. It arrives in one round trip and covers all
    /// of that ground at once; the detail then refines into a picture that is
    /// already there. The reference implementation does exactly this, at the
    /// same default of 20.
    pub loading_descendant_limit: u32,
    /// Whether tiles the traversal refines *past* are fetched speculatively.
    ///
    /// A refinement walks through a tile on its way to the detail it wants, and
    /// never asks for the one it walked through — so a zoom-out arrives at a
    /// level nothing was ever loaded for, and the ground it covers is bare
    /// until the network answers. The same gap opens on a pan, where newly
    /// exposed ground has no coarse tile behind it.
    ///
    /// Queued at [`PriorityGroup::Preload`], so it can only use fetch slots the
    /// visible frontier is not using. On by default, as in the reference
    /// implementation, whose own note is that it "optimizes the zoom-out
    /// experience and provides more detail in newly-exposed areas when panning".
    pub preload_ancestors: bool,
    /// Whether tiles just outside the frustum are fetched speculatively.
    ///
    /// What a rotation turns onto. Off by default, again as in the reference:
    /// the cost is real and constant, the benefit only shows on movement.
    pub preload_siblings: bool,
    /// The most tiles one pass may visit: a bound on the work, counted in
    /// nodes and never in seconds, so that a replay decides what the
    /// original decided.
    ///
    /// A pass that reaches it stops descending and reports
    /// [`TraversalOutput::truncated`]; its output is partial, and a session
    /// keeps its previous selection instead of using it. The ordinary pass
    /// visits a few thousand tiles at any altitude. What the bound is for
    /// is a view the refinement test cannot bound by itself: an eye on a
    /// pole, within metres of the ground, is at distance ~0 from every
    /// tile of the polar row of every level, and they all refine to the
    /// deepest one - about 1e8 tiles, and 20 GB.
    pub max_visits: u32,
    /// Areas refined past what the screen-space error asks: see
    /// [`DetailArea`]. None by default.
    pub detail_areas: Vec<DetailArea>,
}

/// Written out rather than derived so that a configuration without detail
/// areas prints exactly what it printed before they existed: a bake names
/// its scene after this text ([`Config`] in the bake's settings), and an
/// empty list must not rename every scene already baked.
impl core::fmt::Debug for Config {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut d = f.debug_struct("Config");
        d.field(
            "maximum_screen_space_error",
            &self.maximum_screen_space_error,
        )
        .field("forbid_holes", &self.forbid_holes)
        .field("uniform_detail", &self.uniform_detail)
        .field("uniform_detail_radius", &self.uniform_detail_radius)
        .field("refine_hysteresis", &self.refine_hysteresis)
        .field("cull", &self.cull)
        .field("horizon_culling", &self.horizon_culling)
        .field("loading_descendant_limit", &self.loading_descendant_limit)
        .field("preload_ancestors", &self.preload_ancestors)
        .field("preload_siblings", &self.preload_siblings)
        .field("max_visits", &self.max_visits);
        if !self.detail_areas.is_empty() {
            d.field("detail_areas", &self.detail_areas);
        }
        d.finish()
    }
}

/// Ground refined to a stated geometric error whatever its distance.
///
/// A tile's geometric error is its source's promise for the ground it
/// stands for, and a terrain's is made for smooth ground: about a quarter
/// of its sample spacing. Walls, domes and masts break that promise. Seen
/// from a few kilometres, the screen-space error picks tiles whose vertices
/// stand metres apart, and a building the source holds sharp melts into a
/// mound. A scene or a host that knows where such ground is says so here:
/// within the area, a visible tile whose geometric error exceeds
/// [`Self::error_m`] is refined, at any distance, as far as the tree goes.
///
/// **Bounded.** An area adds at most [`Self::max_tiles`] tiles to a pass
/// (counted as the children a refinement adds beyond the tile it
/// replaces); past that, its refinements are declined and
/// [`TraversalOutput::detail_declined`] counts them. The descent is
/// depth-first and deterministic, so a capped area is capped the same way
/// on every run. Only visible tiles are refined: culling comes first.
#[derive(Debug, Clone, PartialEq)]
pub struct DetailArea {
    /// The area's centre, ECEF metres.
    pub centre: DVec3,
    /// Its radius in metres: a tile whose volume comes within it is in the
    /// area.
    pub radius_m: f64,
    /// The geometric error, in metres, every tile of the area is refined
    /// to at least. Zero: the finest the tree holds.
    pub error_m: f64,
    /// The most tiles the area may add to one pass.
    pub max_tiles: u32,
}

impl DetailArea {
    /// The area around a place given in degrees and metres above the
    /// ellipsoid.
    pub fn around(
        lon_deg: f64,
        lat_deg: f64,
        height_m: f64,
        radius_m: f64,
        error_m: f64,
        max_tiles: u32,
    ) -> Self {
        let centre = crate::geo::geodetic_to_ecef(crate::geo::Geodetic {
            lon: lon_deg.to_radians(),
            lat: lat_deg.to_radians(),
            height: height_m,
        });
        Self {
            centre,
            radius_m,
            error_m,
            max_tiles,
        }
    }

    /// Whether the area holds a tile of this volume and error that the
    /// screen-space error left coarser than it wants.
    fn wants(&self, volume: &crate::math::BoundingVolume, geometric_error: f64) -> bool {
        geometric_error > self.error_m && volume.distance_to_point(self.centre) <= self.radius_m
    }
}

impl Config {
    /// The settings an interactive globe session actually runs with.
    ///
    /// **One source of truth, on purpose.** These numbers used to live inside
    /// `tuile-wgpu-viewer`'s `main`, where nothing else could reach them — so every
    /// headless test invented its own, and a harness that never evicted passed
    /// while the real globe went black. A test that does not run the host's
    /// configuration is not testing the host.
    ///
    /// What the session may hold, load and upload is the graphics budget's
    /// ([`crate::budget::BudgetConfig`]): the traversal only says what the
    /// view wants.
    ///
    /// **No hold-until-ready here** ([`Config::forbid_holes`] off). A
    /// session's budget already covers the ground tile by tile: a wanted
    /// tile not drawable yet is stood in for by its nearest drawable
    /// ancestor, drawn only where no finer mesh stamped, and siblings
    /// replace their parent all at once (`select_tile`). The traversal's
    /// own hold did the same job per subtree, and worse: one missing
    /// child dropped every drawn sibling, and a subtree with more than
    /// [`Config::loading_descendant_limit`] loads was cut to its coarsest
    /// resident ancestor, drawn as itself. After a jump of a few
    /// kilometres in one frame (a late frame on a fast turn), the draw set
    /// fell from about 100 tiles to 6–20 of level 10 or coarser, most of
    /// them in their level-2 stand-in drape: the whole view olive for a
    /// frame (lapoule-dev/tuile#330). Without the hold, the same scripted
    /// turns load as many meshes and drapes, and the flash is gone.
    ///
    /// This is a default of the configuration, not a mode: a host that
    /// wants the hold back builds `Config { forbid_holes: true,
    /// ..Config::interactive_globe() }` when it instantiates its session
    /// (the recorder does, whatever it is given).
    pub fn interactive_globe() -> Self {
        Self {
            maximum_screen_space_error: 2.0,
            forbid_holes: false,
            ..Self::default()
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            maximum_screen_space_error: 16.0,
            refine_hysteresis: 0.15,
            forbid_holes: true,
            uniform_detail: false,
            uniform_detail_radius: 8.0,
            cull: true,
            horizon_culling: true,
            loading_descendant_limit: 20,
            preload_ancestors: true,
            preload_siblings: false,
            max_visits: DEFAULT_MAX_VISITS,
            detail_areas: Vec::new(),
        }
    }
}

/// [`Config::max_visits`] by default: some two hundred times what an
/// ordinary pass visits (1 300 to 1 500 tiles from the ground or from the
/// pole at altitude), and far below the 1e8 of a pole at ground level.
pub const DEFAULT_MAX_VISITS: u32 = 250_000;

/// What the traversal needs to know about content residency: whether a
/// tile may be treated as resident. The graphics budget answers it in a
/// session ([`crate::budget::ResidencyView`]: drawable when interactive,
/// loaded in a batch); read-only here.
pub trait Residency {
    /// Whether `t` may be treated as resident.
    fn is_resident(&self, t: TileId) -> bool;
}

impl Residency for crate::budget::ResidencyView<'_> {
    fn is_resident(&self, t: TileId) -> bool {
        self.resident(t)
    }
}

/// A plain set of resident tiles: a [`Residency`] for tests and tools that
/// hold no budget.
#[derive(Debug, Clone, Default)]
pub struct ResidentSet {
    resident: HashSet<TileId>,
}

impl ResidentSet {
    pub fn insert(&mut self, t: TileId) {
        self.resident.insert(t);
    }
    pub fn remove(&mut self, t: TileId) {
        self.resident.remove(&t);
    }
    pub fn iter(&self) -> impl Iterator<Item = TileId> + '_ {
        self.resident.iter().copied()
    }
    pub fn len(&self) -> usize {
        self.resident.len()
    }
    pub fn is_empty(&self) -> bool {
        self.resident.is_empty()
    }
}

impl Residency for ResidentSet {
    fn is_resident(&self, t: TileId) -> bool {
        self.resident.contains(&t)
    }
}

/// Inter-group request ordering (coarse before fine-grained priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PriorityGroup {
    /// Speculative loading for future views (unused in v1).
    Preload,
    /// Needed for the current view's LOD.
    Normal,
    /// Its absence is currently visible (blocking a REPLACE, or a bare leaf).
    Urgent,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentRequest {
    pub tile: TileId,
    pub group: PriorityGroup,
    /// Intra-group priority: LOWER loads first (v1: distance to camera).
    pub priority: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TraversalStats {
    /// Holds that kept their descendants because some were already on screen.
    /// Above zero means the picture was allowed to stay uneven rather than be
    /// thrown away — which is the intent. See [`Config::forbid_holes`].
    pub held_but_drawn: u32,
    /// Subtrees whose pending loads were dropped in favour of one coarse
    /// ancestor, because too many descendants were not yet drawable. Above zero
    /// means the traversal chose a fast coarse picture over a slow sharp one —
    /// which is the intent, not a fault. See
    /// [`Config::loading_descendant_limit`].
    pub deferred_subtrees: u32,
    pub visited: u32,
    pub culled: u32,
    pub selected: u32,
    pub requested: u32,
    pub max_depth: u32,
    /// Empty leaves reached: ground the traversal decided to draw nothing on,
    /// while releasing the ancestor that was covering it.
    ///
    /// Legitimate in a 3D Tiles set, where an empty leaf means there is nothing
    /// there. Never legitimate over terrain, where every tile carries content —
    /// so a count above zero on a globe is a hole, and this is what makes it
    /// visible instead of silent.
    pub gaps: u32,
}

/// Output buffers, reused across frames (no per-frame allocations once the
/// vectors have grown).
#[derive(Debug, Default)]
pub struct TraversalOutput {
    /// Tiles to render, with their current SSE.
    pub selected: Vec<(TileId, f64)>,
    /// Content to fetch, sorted: group first (Urgent → Preload), then
    /// ascending priority value.
    pub requests: Vec<ContentRequest>,
    /// Tiles a held REPLACE is waiting on: descendants this pass chose not to
    /// draw *yet*, because a sibling is still missing.
    ///
    /// Not drawn, not requested — already resident — and so invisible to a
    /// residency that only knows about those two sets. Reclaim one and the next
    /// pass asks for it again, gets it, holds again, and reclaims it again:
    /// loads resolve inside a single poll of the server, so that cycle does not
    /// merely waste bandwidth, it never yields. The reference implementation
    /// marks these children rendered at exactly this point, for exactly this
    /// reason.
    pub awaiting: Vec<TileId>,
    /// Everything a held REPLACE waits on, resident or not: the descendants
    /// moved to [`Self::awaiting`] and those still requested beneath the
    /// hold. The graphics budget keeps the resident ones while their siblings
    /// load (a swap group) — listing only the missing ones would make their
    /// resident siblings unwanted, and evicting them restarts the swap for
    /// ever. A tile may appear more than once.
    pub blockers: Vec<TileId>,
    /// Tiles this pass chose at their own level: fine enough, with content —
    /// drawn if resident, wanted if not. Never a stand-in held for its
    /// children. Fed back as the next views' `chosen_before`.
    pub chosen: Vec<TileId>,
    /// Tiles this pass refined past while their children's volumes were a
    /// guess ([`TileTree::bounds_children`] false): the tiles whose content
    /// would make every volume the pass was priced on the one it keeps.
    ///
    /// The descent does not wait on them — a guess decides wherever it can
    /// ([`TileTree::volume_guess`]) — but a batch does: its frame is not
    /// complete while one is listed, so the selection it keeps is the one
    /// every volume, exact, gives, whatever else had landed by then. An
    /// interactive session loads them in the budget's own order, as the
    /// ancestors of what it draws.
    pub unsettled: Vec<TileId>,
    pub stats: TraversalStats,
    /// The pass reached [`Config::max_visits`] and stopped descending: its
    /// output is partial, and must not replace a complete one. Not in
    /// [`TraversalStats`], which crosses the wire.
    pub truncated: bool,
    /// The tiles each [`Config::detail_areas`] added to this pass, in
    /// order: what their [`DetailArea::max_tiles`] is counted against.
    /// Not in [`TraversalStats`], which crosses the wire.
    pub detail_added: Vec<u32>,
    /// Refinements a [`DetailArea`] wanted and declined, its
    /// [`DetailArea::max_tiles`] reached. Above zero: the area is wider, or
    /// its error finer, than its bound allows.
    pub detail_declined: u32,
}

impl TraversalOutput {
    /// Empty, keeping the buffers.
    pub fn clear(&mut self) {
        self.selected.clear();
        self.requests.clear();
        self.awaiting.clear();
        self.blockers.clear();
        self.chosen.clear();
        self.unsettled.clear();
        self.stats = TraversalStats::default();
        self.truncated = false;
        self.detail_added.clear();
        self.detail_declined = 0;
    }
}

/// Pure selection: `(arena, residency, views, config) → output`.
///
/// `_frame` is reserved for history-dependent refinements (LOD fades);
/// injecting it keeps tests deterministic (no clocks in the core).
///
/// The reference pass: every scene-wide number is worked out from scratch.
/// A session that traverses again and again keeps a [`NearestContent`] and
/// calls [`traverse_with`] instead, which selects exactly the same tiles.
#[allow(clippy::too_many_arguments)]
pub fn traverse(
    tree: &dyn TileTree,
    residency: &dyn Residency,
    views: &[ViewState],
    config: &Config,
    frame: FrameNumber,
    rendered_last: &HashSet<TileId>,
    chosen_before: &HashSet<TileId>,
    out: &mut TraversalOutput,
) {
    traverse_with(
        tree,
        residency,
        views,
        config,
        frame,
        rendered_last,
        chosen_before,
        &mut NearestContent::default(),
        out,
    );
}

/// [`traverse`], with the nearest-content distance carried over from the
/// previous pass when nothing it depends on has changed. See
/// [`NearestContent`].
#[allow(clippy::too_many_arguments)]
pub fn traverse_with(
    tree: &dyn TileTree,
    residency: &dyn Residency,
    views: &[ViewState],
    config: &Config,
    frame: FrameNumber,
    rendered_last: &HashSet<TileId>,
    chosen_before: &HashSet<TileId>,
    near: &mut NearestContent,
    out: &mut TraversalOutput,
) {
    traverse_ahead(
        tree,
        residency,
        views,
        &[],
        &[],
        config,
        frame,
        rendered_last,
        chosen_before,
        near,
        out,
        &mut AheadNeeds::default(),
    );
}

/// At most this many frames, and as many envelopes, in one pass: a tile's
/// views are a mask in one machine word.
pub const MAX_AHEAD_VIEWS: usize = 64;

/// The tiles past the present views' frontier the views ahead may visit,
/// as a fraction of [`Config::max_visits`].
pub const AHEAD_VISITS_DIVISOR: u32 = 4;

/// A predicted pose as the one pass carries it: its mean view, and how
/// much wider its spread makes its field. Built from the pose by
/// [`crate::pose::envelope`]. Its spread widens what it may see, never how
/// finely it prices a tile: the level is its mean eye's.
#[derive(Clone, Copy, Debug)]
pub struct Envelope {
    /// The pose's mean view.
    pub view: ViewState,
    /// Radians its field is widened by on every side.
    pub widen_rad: f64,
}

/// One tile the views ahead want ([`AheadNeeds`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AheadTile {
    pub tile: TileId,
    /// The tile whose volume it is priced on (`volume`): itself, or its
    /// parent.
    pub on: TileId,
    /// The frames that choose it: bit `j`, `frames[j]`.
    pub frames: u64,
    /// The envelopes that may choose it: bit `k`, `envelopes[k]`.
    pub envelopes: u64,
    /// The volume an envelope's chance of holding it is priced on: its
    /// own, or for a tile listed unvisited under the present frontier, its
    /// parent's — which holds it, so the chance is an upper bound.
    pub volume: crate::math::BoundingVolume,
}

/// What the views ahead of a pass want ([`traverse_ahead`]), each tile
/// with the masks of the views that want it. Their own preload, never what
/// is drawn.
#[derive(Debug, Default, Clone)]
pub struct AheadNeeds {
    /// Each tile some view ahead wants and the present views do not
    /// choose, once: sorted by tile when frames are carried, in the pass's
    /// order when only envelopes are.
    pub tiles: Vec<AheadTile>,
    /// Tiles visited for the views ahead alone, past the present views'
    /// frontier.
    pub visited: u32,
    /// Exact view tests (a volume against a frustum, one per view per tile
    /// tested).
    pub tests: u64,
    /// The envelopes' checks at the tiles the present pass prices: the
    /// union's first, then each envelope's where the union diverges.
    pub checks: u64,
    /// Where each tile the envelopes were carried to went: see
    /// [`AheadOutcomes`].
    pub outcomes: AheadOutcomes,
    /// The pass, or its part past the present frontier, was cut at its
    /// bound: these needs are partial, and must not replace complete ones.
    pub truncated: bool,
}

/// Which way each tile went for the envelopes: where the present views
/// look, the union settled it (`agreed`) or each envelope was checked
/// (`diverged`); where they cull, the union's cone left it out
/// (`culled_out`) or each envelope was tested (`culled_band`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AheadOutcomes {
    pub agreed: u32,
    pub diverged: u32,
    pub culled_out: u32,
    pub culled_band: u32,
}

impl AheadNeeds {
    /// Empty, keeping the buffer.
    pub fn clear(&mut self) {
        self.tiles.clear();
        self.visited = 0;
        self.tests = 0;
        self.checks = 0;
        self.outcomes = AheadOutcomes::default();
        self.truncated = false;
    }
}

/// A view's footprint, quantised: two frames with the same key choose the
/// same tiles but for what a fraction of their quantum moves, and the pass
/// tests them as one. Integers, the same on every target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FootprintKey {
    /// The position's quantum, sixteenths of an octave of metres.
    quantum: i32,
    position: [i64; 3],
    /// The frustum's plane normals, to 1/512.
    planes: [[i32; 3]; 6],
    /// The focal, sixteenths of an octave of pixels.
    focal: i32,
}

impl FootprintKey {
    fn of(tree: &dyn TileTree, roots: &[TileId], view: &ViewState) -> FootprintKey {
        let p = view.position();
        // How far the eye is from the content: its distance to the roots,
        // or over the Earth its height (a root's volume may hold the eye).
        let away = roots
            .iter()
            .map(|r| tree.properties(*r).bounding_volume.distance_to_point(p))
            .fold(f64::INFINITY, f64::min);
        let away = if away.is_finite() { away.max(0.0) } else { 0.0 };
        let height = crate::geo::ecef_to_geodetic(p).height;
        let away = if (-1.0e4..1.0e8).contains(&height) {
            away.max(height)
        } else {
            away
        };
        // A hundredth of that, at least a quarter of a metre, on a
        // logarithmic grid so that nearby distances share their quantum.
        // libm, as `crate::geo`: what a pack selects is read off this grid,
        // and is the same on every target.
        let quantum = (16.0 * libm::log2((0.01 * away).max(0.25))).round();
        let q = libm::exp2(quantum / 16.0);
        let cell = |v: f64| (v / q).round() as i64;
        let normal = |n: DVec3| [n.x, n.y, n.z].map(|c| (c * 512.0).round() as i32);
        FootprintKey {
            quantum: quantum as i32,
            position: [cell(p.x), cell(p.y), cell(p.z)],
            planes: view.frustum().planes.map(|pl| normal(pl.normal)),
            focal: (16.0 * libm::log2(view.focal_px().max(1e-9))).round() as i32,
        }
    }
}

/// One envelope, prepared for the pass.
#[derive(Clone, Copy, Debug)]
struct Prepared {
    /// Its mean view, and the same culling its whole widened field.
    view: ViewState,
    wide: ViewState,
    /// Its eye from the present one.
    delta: DVec3,
}

/// The union cone of the poses ahead: a cone that holds every envelope's
/// widened field, tested first at a tile the present views cull.
///
/// **Not [`crate::math::Cone`]**, which is the field of one radial view
/// (L-8). This is a cheap rejection shape for the preload's fan of
/// *predicted* poses: its apex is pulled back behind the eye so that every
/// envelope's eye lies inside it, and it keeps the cosine and the sine of
/// its half angle so the test below costs no trigonometry at all. Two
/// different things, two names.
#[derive(Clone, Copy, Debug)]
struct EnvelopesCone {
    apex: DVec3,
    axis: DVec3,
    cos: f64,
    sin: f64,
}

impl EnvelopesCone {
    /// The cone round `axis` from behind `eye` that holds every envelope's
    /// field (`None`: wider than a half space, it holds everything).
    fn of(eye: DVec3, axis: DVec3, envelopes: &[Prepared], widen: &[f64]) -> Option<EnvelopesCone> {
        let mut half = 0.0f64;
        let mut back = 0.0f64;
        for (e, w) in envelopes.iter().zip(widen) {
            let (h, v) = e.view.half_angles();
            let corner = libm::atan(libm::tan(h).hypot(libm::tan(v)));
            let off = libm::acos(e.view.direction().dot(axis).clamp(-1.0, 1.0));
            half = half.max(off + corner * (1.0 + CULL_MARGIN) + w);
            back = back.max(e.delta.length());
        }
        if !half.is_finite() || half >= 1.4 {
            return None;
        }
        // Every envelope's eye inside the cone: an eye `back` off the
        // present one is inside when the apex is `back · (1 + 1/tan)`
        // behind it.
        let apex = eye - axis * (back * (1.0 + 1.0 / libm::tan(half.max(1e-3))));
        Some(EnvelopesCone {
            apex,
            axis,
            cos: libm::cos(half),
            sin: libm::sin(half),
        })
    }

    /// Whether the volume may meet the cone (conservative: its bounding
    /// sphere's distance to the cone's surface).
    fn meets(&self, volume: &crate::math::BoundingVolume) -> bool {
        let (centre, radius) = volume.bounding_sphere();
        let v = centre - self.apex;
        let along = v.dot(self.axis);
        let lateral = (v - self.axis * along).length();
        lateral * self.cos - along * self.sin <= radius || v.length() <= radius
    }
}

/// The views ahead, carried through one pass: a film's frames (certain,
/// tested exactly at every tile and refined to the end) and the predicted
/// poses' envelopes (priced from the present pass's own numbers where it
/// looks, tested exactly only where the present pass culls).
struct Ahead<'a> {
    frames: &'a [ViewState],
    envelopes: Vec<Prepared>,
    /// The present eye, and the envelopes' eyes as one cloud round it: the
    /// cloud's centre from the present eye, and its radius.
    eye: DVec3,
    centre: DVec3,
    radius: f64,
    /// The envelopes' screen-space errors at one depth against the present
    /// view's: the most and the least of their ratios.
    gain: (f64, f64),
    cone: Option<EnvelopesCone>,
    /// Each envelope's eye against the occluder they were last read for.
    horizons: (Option<Occluder>, Vec<crate::math::Horizon>),
    max_visits: u32,
    needs: &'a mut AheadNeeds,
}

/// What the views ahead share with the present pass at each tile.
#[derive(Clone, Copy)]
struct Scene<'a> {
    tree: &'a dyn TileTree,
    config: &'a Config,
    uniform_distance: Option<f64>,
    occluder: Option<&'a Occluder>,
}

/// Which of `views` (the bits of `mask`) see the volume and want it finer,
/// and which would choose it: `(finer, chosen)`.
fn sort_views(
    scene: Scene<'_>,
    id: TileId,
    props: &crate::source::TileProperties,
    mask: u64,
    views: &[ViewState],
    tests: &mut u64,
) -> (u64, u64) {
    let config = scene.config;
    let tau = config.maximum_screen_space_error * scene.tree.sse_factor(id);
    // A guessed volume wants finer only where its least error does
    // (`TileTree::volume_guess`).
    let guess = scene.tree.volume_guess(id).unwrap_or(0.0);
    let (mut finer, mut chosen) = (0u64, 0u64);
    let mut bits = mask;
    while bits != 0 {
        let j = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        let v = &views[j];
        *tests += 1;
        let seen = (!config.cull || v.sees(&props.bounding_volume))
            && !scene
                .occluder
                .is_some_and(|o| o.hides(&props.bounding_volume, v.position()));
        if !seen {
            continue;
        }
        // A casting view is never priced uniformly: the relief it adds
        // off screen is drawn as finely as its depth earns, not as finely
        // as the nearest ground on screen.
        let d = match scene.uniform_distance {
            Some(near) if v.casting.is_none() => {
                let d = props.bounding_volume.distance_to_point(v.position());
                near.max(d - (config.uniform_detail_radius - 1.0).max(0.0) * near)
            }
            _ => v.sse_depth(&props.bounding_volume),
        };
        let sse = v.screen_space_error(props.geometric_error, d + guess);
        if props.has_content && sse <= tau {
            chosen |= 1 << j;
        } else {
            finer |= 1 << j;
        }
    }
    (finer, chosen)
}

/// A volume as the occluder's test reads it, once for every envelope: a
/// box's corners (none for a sphere), its bounding sphere.
type VolumeRead = (Option<[DVec3; 8]>, (DVec3, f64));

impl Ahead<'_> {
    /// Lists `tile` for the `frames` and `envelopes` that want it, priced on
    /// the volume of `on`.
    fn push(
        &mut self,
        tile: TileId,
        on: TileId,
        frames: u64,
        envelopes: u64,
        volume: &crate::math::BoundingVolume,
    ) {
        if frames | envelopes != 0 {
            self.needs.tiles.push(AheadTile {
                tile,
                on,
                frames,
                envelopes,
                volume: *volume,
            });
        }
    }

    /// Which frames of `mask` see the tile and want it finer, and which
    /// would choose it: `(finer, chosen)`.
    fn frames_at(
        &mut self,
        scene: Scene<'_>,
        id: TileId,
        props: &crate::source::TileProperties,
        mask: u64,
    ) -> (u64, u64) {
        sort_views(scene, id, props, mask, self.frames, &mut self.needs.tests)
    }

    /// Records the frames that choose `id` (those of `finer` that cannot
    /// refine past it included), and returns those that descend.
    fn settle(
        &mut self,
        id: TileId,
        props: &crate::source::TileProperties,
        has_children: bool,
        (finer, chosen): (u64, u64),
    ) -> u64 {
        let has_content = props.has_content;
        let refinable = finer != 0 && has_children;
        let (finer, chosen) = if refinable {
            (finer, chosen)
        } else if has_content {
            (0, chosen | finer)
        } else {
            (0, chosen)
        };
        self.push(id, id, chosen, 0, &props.bounding_volume);
        finer
    }

    /// Past the present views' frontier, for the frames alone: each child,
    /// with the `mask` of frames still descending, to the end.
    fn below(&mut self, scene: Scene<'_>, children: &[TileId], mask: u64) {
        if mask == 0 {
            return;
        }
        for &child in children {
            if self.needs.visited >= self.max_visits {
                self.needs.truncated = true;
                return;
            }
            self.needs.visited += 1;
            let props = scene.tree.properties(child);
            let here = self.frames_at(scene, child, &props, mask);
            if here.0 | here.1 == 0 {
                continue;
            }
            let grandchildren = if here.0 != 0 {
                scene.tree.children(child)
            } else {
                Vec::new()
            };
            let finer = self.settle(child, &props, !grandchildren.is_empty(), here);
            self.below(scene, &grandchildren, finer);
        }
    }

    /// Which envelopes of `mask` see the tile, tested exactly in their
    /// widened fields — whether they see it, nothing of how finely. The
    /// volume's corners and sphere are read once for all of them, each
    /// envelope's eye against the occluder once a pass.
    fn seen(&mut self, scene: Scene<'_>, props: &crate::source::TileProperties, mask: u64) -> u64 {
        let volume = &props.bounding_volume;
        if let Some(o) = scene.occluder {
            if self.horizons.0 != Some(*o) {
                self.horizons = (
                    Some(*o),
                    self.envelopes
                        .iter()
                        .map(|e| o.horizon(e.view.position()))
                        .collect(),
                );
            }
        }
        let mut read: Option<VolumeRead> = None;
        let mut seen = 0u64;
        let mut bits = mask;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            self.needs.tests += 1;
            if scene.config.cull && !self.envelopes[k].wide.sees(volume) {
                continue;
            }
            let hidden = scene.occluder.is_some_and(|o| {
                let h = &self.horizons.1[k];
                let (corners, sphere) = read.get_or_insert_with(|| {
                    let corners = match volume {
                        crate::math::BoundingVolume::Obb(b) => Some(b.corners()),
                        crate::math::BoundingVolume::Sphere(_) => None,
                    };
                    (corners, volume.bounding_sphere())
                });
                corners.as_ref().is_some_and(|c| h.hides_corners(c)) || o.hides_sphere(h, *sphere)
            });
            if !hidden {
                seen |= 1 << k;
            }
        }
        seen
    }

    /// A tile the present views cull: the envelopes of `mask` the union
    /// cone lets through are tested exactly, and those that see it choose
    /// it — where the present views cull, they do at the level of the
    /// ground beside it, and the envelopes go no finer.
    fn culled(
        &mut self,
        scene: Scene<'_>,
        id: TileId,
        props: &crate::source::TileProperties,
        mask: u64,
    ) {
        if mask == 0 || !props.has_content {
            return;
        }
        self.needs.checks += 1;
        if self.cone.is_some_and(|c| !c.meets(&props.bounding_volume)) {
            self.needs.outcomes.culled_out += 1;
            return;
        }
        self.needs.outcomes.culled_band += 1;
        let seen = self.seen(scene, props, mask);
        self.push(id, id, 0, seen, &props.bounding_volume);
    }

    /// The depth envelope `k` prices a tile at that the present views
    /// price at depth `d`: the present one, moved by the envelope's eye
    /// along the line to the tile (`toward`).
    fn depth(&self, k: usize, d: f64, toward: DVec3) -> f64 {
        (d - self.envelopes[k].delta.dot(toward)).max(SSE_NEAR_DEPTH)
    }

    /// The cloud of the envelopes' eyes seen from the present one along the
    /// line to the tile (`toward`): how much nearer the tile it brings it,
    /// at least and at most.
    fn nearer(&self, toward: DVec3) -> (f64, f64) {
        let along = self.centre.dot(toward);
        (along - self.radius, along + self.radius)
    }

    /// The line from the present eye to the tile's volume.
    fn toward(&self, props: &crate::source::TileProperties) -> DVec3 {
        (props.bounding_volume.center() - self.eye).normalize_or_zero()
    }

    /// A tile the present views choose (`sse` at depth `d`, its children
    /// `children`): the envelopes of `mask` that would want it finer list
    /// its children, unvisited, priced on its volume. The union first: no
    /// envelope's eye is nearer the tile than the cloud of their eyes
    /// brings it, none prices it finer than the most of their gains.
    #[allow(clippy::too_many_arguments)]
    fn finer(
        &mut self,
        scene: Scene<'_>,
        id: TileId,
        props: &crate::source::TileProperties,
        children: &[TileId],
        tau: f64,
        sse: f64,
        d: f64,
        mask: u64,
    ) {
        self.needs.checks += 1;
        // A guessed volume, priced as deep as the volume it keeps may lie
        // (`TileTree::volume_guess`): an envelope wants its children only
        // where the least error the tile can have is too coarse. The error
        // goes as the inverse of the depth, so `sse * d` is the same at
        // either depth.
        let (sse, d) = match scene.tree.volume_guess(id) {
            Some(t) if d + t > 0.0 => (sse * d / (d + t), d + t),
            _ => (sse, d),
        };
        let toward = self.toward(props);
        if sse * d * self.gain.0 <= tau * (d - self.nearer(toward).1).max(SSE_NEAR_DEPTH) {
            self.needs.outcomes.agreed += 1;
            return;
        }
        self.needs.outcomes.diverged += 1;
        let mut finer = 0u64;
        let mut bits = mask;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            self.needs.checks += 1;
            let dk = self.depth(k, d, toward);
            if self.envelopes[k]
                .view
                .screen_space_error(props.geometric_error, dk)
                > tau
            {
                finer |= 1 << k;
            }
        }
        if finer == 0 {
            return;
        }
        for &child in children {
            self.push(child, id, 0, finer, &props.bounding_volume);
        }
    }

    /// A tile the present views refine past (`sse` at depth `d`): the
    /// envelopes of `mask` that would choose it, carried farther than the
    /// present eye, choose it and descend no more. The union first: none
    /// does unless the tile, as far as the cloud of their eyes takes it and
    /// at the least of their gains, is fine enough. Returns the envelopes
    /// that descend.
    fn coarser(
        &mut self,
        id: TileId,
        props: &crate::source::TileProperties,
        tau: f64,
        sse: f64,
        d: f64,
        mask: u64,
    ) -> u64 {
        if !props.has_content {
            return mask;
        }
        self.needs.checks += 1;
        let toward = self.toward(props);
        if sse * d * self.gain.1 > tau * (d - self.nearer(toward).0).max(SSE_NEAR_DEPTH) {
            self.needs.outcomes.agreed += 1;
            return mask;
        }
        self.needs.outcomes.diverged += 1;
        let mut chosen = 0u64;
        let mut bits = mask;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            self.needs.checks += 1;
            let dk = self.depth(k, d, toward);
            if self.envelopes[k]
                .view
                .screen_space_error(props.geometric_error, dk)
                <= tau
            {
                chosen |= 1 << k;
            }
        }
        self.push(id, id, 0, chosen, &props.bounding_volume);
        mask & !chosen
    }
}

/// [`traverse_with`], with views ahead: the same one pass over the tree,
/// which also lists what the views ahead want, into `needs` — a film's
/// `frames` (certain to come, at most [`MAX_AHEAD_VIEWS`]) and the
/// predicted poses' `envelopes` (as many).
///
/// - A frame is tested exactly at each tile the present views visit, and
///   descends on its own past their frontier, to the end.
/// - An envelope is priced from the present pass's own numbers where the
///   present views look: its eye moved along the line to the tile, it
///   wants a chosen tile's children (listed unvisited) when nearer, or
///   chooses a refined one when farther — the union of the envelopes
///   checked first, each one only where the union differs from the
///   present. Where the present views cull, the cone that holds every
///   envelope's widened field is tested first, then each envelope exactly;
///   one that sees the tile chooses it.
///
/// A tile the present views choose is not listed: they want it already.
///
/// **What is drawn is the present views' alone.** `out` is exactly what
/// [`traverse_with`] writes for `views`, bit for bit: the views ahead never
/// cull, refine, hold, request or count anything of `out`. A tile is
/// visited once whatever the number of views; past the present frontier
/// at most `max_visits / AHEAD_VISITS_DIVISOR` tiles.
///
/// A pass cut at its bound marks `needs` truncated with `out`: both are
/// partial.
#[allow(clippy::too_many_arguments)]
pub fn traverse_ahead(
    tree: &dyn TileTree,
    residency: &dyn Residency,
    views: &[ViewState],
    frames: &[ViewState],
    envelopes: &[Envelope],
    config: &Config,
    _frame: FrameNumber,
    rendered_last: &HashSet<TileId>,
    chosen_before: &HashSet<TileId>,
    near: &mut NearestContent,
    out: &mut TraversalOutput,
    needs: &mut AheadNeeds,
) {
    out.clear();
    needs.clear();
    let roots = tree.roots();
    if views.is_empty() || roots.is_empty() {
        return;
    }
    // The frames whose footprints are the same to a fraction of their
    // quantum are one frame in the pass: `groups[k]`, the original frames
    // its bit stands for.
    let frames = &frames[..frames.len().min(MAX_AHEAD_VIEWS)];
    let (mut unique, mut keys, mut groups): (Vec<ViewState>, Vec<FootprintKey>, Vec<u64>) =
        (Vec::new(), Vec::new(), Vec::new());
    for (j, v) in frames.iter().enumerate() {
        let key = FootprintKey::of(tree, &roots, v);
        match keys.iter().position(|k| *k == key) {
            Some(k) => groups[k] |= 1 << j,
            None => {
                keys.push(key);
                unique.push(*v);
                groups.push(1 << j);
            }
        }
    }
    let all = |n: usize| {
        if n >= MAX_AHEAD_VIEWS {
            u64::MAX
        } else {
            (1u64 << n) - 1
        }
    };
    let envelopes = &envelopes[..envelopes.len().min(MAX_AHEAD_VIEWS)];
    let eye = views[0].position();
    let prepared: Vec<Prepared> = envelopes
        .iter()
        .map(|e| Prepared {
            view: e.view,
            wide: e.view.widened_by(e.widen_rad),
            delta: e.view.position() - eye,
        })
        .collect();
    let widen: Vec<f64> = envelopes.iter().map(|e| e.widen_rad.max(0.0)).collect();
    // The envelopes' eyes as one cloud: its centre, the mean of their
    // offsets from the present eye, and the radius that holds them all.
    let centre = if prepared.is_empty() {
        DVec3::ZERO
    } else {
        prepared.iter().map(|e| e.delta).sum::<DVec3>() / prepared.len() as f64
    };
    let radius = prepared
        .iter()
        .map(|e| (e.delta - centre).length())
        .fold(0.0, f64::max);
    let gain_of = |v: &ViewState| (v.sse_numerator_px / v.scale) / v.sse_denominator;
    let gain = prepared
        .iter()
        .map(|e| gain_of(&e.view) / gain_of(&views[0]))
        .fold((0.0f64, f64::INFINITY), |(hi, lo), g| {
            (hi.max(g), lo.min(g))
        });
    let mut ahead = Ahead {
        frames: &unique,
        centre,
        radius,
        gain,
        cone: EnvelopesCone::of(eye, views[0].direction(), &prepared, &widen),
        envelopes: prepared,
        horizons: (None, Vec::new()),
        eye,
        max_visits: config.max_visits / AHEAD_VISITS_DIVISOR,
        needs,
    };
    let (frames_all, envelopes_all) = (all(unique.len()), all(envelopes.len()));

    let uniform_distance = config
        .uniform_detail
        .then(|| near.distance(tree, views, &roots));
    let occluder = config.horizon_culling.then(|| tree.occluder()).flatten();
    // The two scene-wide numbers every per-tile decision below is measured
    // against. `d_near` walks the tree to find the deepest content on the
    // greedy path, so it moves as availability arrives — and it scales the
    // whole uniform disc, which makes it a single number capable of changing
    // every SSE in the pass at once.
    crate::det!(
        "traverse",
        roots = roots.len(),
        d_near = uniform_distance,
        occluder = occluder.map(|o| o.radius),
    );

    let mut requested = HashMap::new();
    for root in roots {
        // Each root's own: a composite's sources need not share one.
        let occluder = config
            .horizon_culling
            .then(|| tree.occluder_of(root))
            .flatten();
        visit(
            tree,
            residency,
            views,
            config,
            rendered_last,
            chosen_before,
            uniform_distance,
            occluder.as_ref(),
            root,
            0,
            out,
            &mut requested,
            &mut ahead,
            (frames_all, envelopes_all),
        );
    }
    ahead.needs.truncated |= out.truncated;
    // The envelopes list each tile once, and never one the present views
    // choose: a tile they refine past, a child of one they choose, one
    // they cull. Only the frames, settled at the tiles the present views
    // visit, need folding.
    if unique.is_empty() {
        finish(out);
        return;
    }
    // One entry a tile, the frames' bits back to the frames they stand
    // for; a tile the present views choose is theirs.
    let chosen: HashSet<TileId> = out.chosen.iter().copied().collect();
    let tiles = &mut ahead.needs.tiles;
    tiles.retain(|t| !chosen.contains(&t.tile));
    tiles.sort_by_key(|t| t.tile);
    tiles.dedup_by(|later, kept| {
        if later.tile != kept.tile {
            return false;
        }
        kept.frames |= later.frames;
        kept.envelopes |= later.envelopes;
        true
    });
    for t in tiles.iter_mut() {
        let (mut bits, mut original) = (t.frames, 0u64);
        while bits != 0 {
            original |= groups[bits.trailing_zeros() as usize];
            bits &= bits - 1;
        }
        t.frames = original;
    }
    finish(out);
}

/// The pass's requests in order, its counts.
fn finish(out: &mut TraversalOutput) {
    // Group first (Urgent before Normal before Preload), then nearest first;
    // tile id as the deterministic tie-break.
    out.requests.sort_by(|a, b| {
        b.group
            .cmp(&a.group)
            .then(a.priority.total_cmp(&b.priority))
            .then(a.tile.cmp(&b.tile))
    });
    out.stats.selected = out.selected.len() as u32;
    out.stats.requested = out.requests.len() as u32;
}

/// What a subtree reported back to the tile above it.
#[derive(Debug, Clone, Copy)]
struct Visit {
    /// Everything this subtree decided to show is resident — the REPLACE
    /// hold-until-ready predicate.
    ready: bool,
    /// How many tiles under here are wanted and not yet drawable.
    ///
    /// Carried up so an ancestor can tell "one child is a moment away" from
    /// "a thousand descendants are minutes away", which are the same answer to
    /// `ready` and call for opposite decisions. See
    /// [`Config::loading_descendant_limit`].
    not_yet_renderable: u32,
    /// Whether anything under here was on screen at the previous pass.
    ///
    /// A hold that discards its descendants when some of them are *already
    /// drawn* does not degrade the picture, it deletes it — and because the
    /// ancestor standing in may not be resident either, the discard cascades to
    /// the root. Measured in the viewer at the moment of a tilt: a selection of
    /// 866 tiles became 1, with 1792 tiles sitting ready on the GPU and undrawn.
    /// The reference implementation guards the same branch with the same
    /// condition — it kicks descendants only when `!anyWereRenderedLastFrame`.
    any_were_rendered_last_frame: bool,
    /// Whether every visible patch of this subtree's ground is covered by
    /// something that will be drawn.
    ///
    /// **Not `ready`, and confusing the two is what left holes on screen for
    /// days.** `ready` means "this subtree does not stop an ancestor refining";
    /// `covers` means "there is no bare ground down here". A subtree can be
    /// unready and fully covered — a coarse tile standing in while its children
    /// stream — and it can be *counted as fine* while a quarter of it shows
    /// nothing, which is exactly what happened: three of four children were on
    /// screen, the fourth was still loading, and the parent read
    /// `any_were_rendered_last_frame` as permission to draw none of it.
    covers: bool,
}

impl Visit {
    /// Ready, and covering — what a culled tile reports, since ground nobody
    /// can see needs nothing drawn on it.
    const READY: Self = Self {
        ready: true,
        not_yet_renderable: 0,
        any_were_rendered_last_frame: false,
        covers: true,
    };
    /// Ready in the sense that it blocks nothing, and covering nothing: an
    /// empty leaf draws no pixels.
    const READY_BUT_BARE: Self = Self {
        ready: true,
        not_yet_renderable: 0,
        any_were_rendered_last_frame: false,
        covers: false,
    };
    fn waiting_on_one() -> Self {
        Self {
            ready: false,
            not_yet_renderable: 1,
            any_were_rendered_last_frame: false,
            covers: false,
        }
    }
    /// This subtree is covered and was on screen — the two facts an ancestor
    /// needs to leave it alone.
    fn drawn() -> Self {
        Self {
            ready: true,
            not_yet_renderable: 0,
            any_were_rendered_last_frame: true,
            covers: true,
        }
    }
}

/// The distance from the nearest view to the nearest *existing* content:
/// a branching descent along the line of sight, taking the minimum over the
/// branches the ray actually enters.
///
/// This is what [`Config::uniform_detail`] prices every tile at. What is
/// wanted is the DEEPEST content under the camera, not the closest: an
/// ancestor's huge bounding volume usually *contains* the eye (a globe's root
/// always does), so its distance is near zero, and pricing at it would refine
/// the whole frustum to the source's maximum. The finest tile the ray reaches
/// is the one whose level the decree replicates outward, so its distance is
/// the price. Clamped away from zero: an eye inside the finest leaf means "as
/// fine as the source can go", not a division by nothing.
fn nearest_content_distance(tree: &dyn TileTree, views: &[ViewState]) -> f64 {
    let mut best = f64::INFINITY;
    for view in views {
        for root in tree.roots() {
            if let Some(d) = deepest_content_along(tree, view, root, DESCENT_DEPTH) {
                best = best.min(d);
            }
        }
    }
    best.max(1.0)
}

/// The nearest-content distance of an earlier pass, kept while every input
/// to it is unchanged.
///
/// # Why
///
/// [`Config::uniform_detail`] prices the whole pass at one distance, found by
/// a descent along the line of sight that follows every branch the ray enters
/// (`deepest_content_along`). On a terrain globe that descent goes down to
/// the deepest level the tree allows, and it is most of what a pass costs:
/// measured on a local bake (`docs/explorations/incremental-traversal.md`),
/// 1.6 ms of a 1.8 ms traversal, against 0.2 ms for the walk that actually
/// selects. A bake answers about fourteen arrivals per frame with the camera
/// standing still, and every one of those passes repeated the same descent
/// and found the same number.
///
/// # Why the answer is the same
///
/// The descent reads the views' positions and directions, the tree's roots,
/// and `children` and `properties` along the way. Nothing else: not the
/// residency, not the previous selection, not the clock. So it is a function
/// of `(views, roots, the tree's shape)`, and the same inputs give the same
/// bits. The views are compared bit for bit, the roots as a list, and the
/// tree's shape through [`TileTree::revision`]. A tree that cannot vouch for
/// its shape answers `None` there, and pays for the descent on every pass, as
/// every tree did before.
#[derive(Debug, Default)]
pub struct NearestContent {
    /// What the kept distance was computed from; `None` until the first
    /// descent, and after a pass whose tree gave no revision.
    key: Option<NearestContentKey>,
    distance: f64,
    /// How many descents were actually run, for the tests that check the
    /// memo is used at all.
    descents: u64,
}

#[derive(Debug, PartialEq)]
struct NearestContentKey {
    views: Vec<[u64; 17]>,
    roots: Vec<TileId>,
    revision: u64,
}

impl NearestContent {
    /// The distance [`nearest_content_distance`] would give for these views
    /// over this tree, worked out again only when an input has changed.
    fn distance(&mut self, tree: &dyn TileTree, views: &[ViewState], roots: &[TileId]) -> f64 {
        let key = tree.revision().map(|revision| NearestContentKey {
            views: views.iter().map(view_bits).collect(),
            roots: roots.to_vec(),
            revision,
        });
        if key.is_some() && key == self.key {
            return self.distance;
        }
        self.distance = nearest_content_distance(tree, views);
        self.descents += 1;
        self.key = key;
        self.distance
    }

    /// How many descents this memo has run.
    pub fn descents(&self) -> u64 {
        self.descents
    }
}

/// A view's construction parameters, bit for bit. Everything else in a
/// [`ViewState`] is derived from them.
fn view_bits(v: &ViewState) -> [u64; 17] {
    let fov = v.fov.map_or([0; 4], |f| {
        [
            f.left.to_bits(),
            f.right.to_bits(),
            f.up.to_bits(),
            f.down.to_bits(),
        ]
    });
    [
        v.position.x.to_bits(),
        v.position.y.to_bits(),
        v.position.z.to_bits(),
        v.direction.x.to_bits(),
        v.direction.y.to_bits(),
        v.direction.z.to_bits(),
        v.up.x.to_bits(),
        v.up.y.to_bits(),
        v.up.z.to_bits(),
        v.viewport_px.x.to_bits(),
        v.viewport_px.y.to_bits(),
        v.fovy_rad.to_bits(),
        v.scale.to_bits(),
        fov[0],
        fov[1],
        fov[2],
        fov[3],
    ]
}

/// How far the descent will follow a ray before giving up. Deeper than any
/// real tileset; it exists so a cyclic or pathological tree cannot recurse
/// without end.
const DESCENT_DEPTH: u32 = 64;

/// The distance to the deepest content under `id` that the view ray reaches,
/// or `None` when this subtree holds no content at all.
///
/// Why branching, and not a single "closest child" at each rung. The eye at
/// altitude is INSIDE the bounding volume of every tile near the root, and
/// [`BoundingVolume::distance_to_point`] returns zero for a volume containing
/// the point. A key built on that distance is therefore comparing zeros, and
/// "the closest child" is decided by floating-point noise. Measured on the
/// Pyrenees tour on 20 September 2026: the first three rungs all read zero,
/// then the paths diverged — one landing 16 km from the axis, the other
/// stalling 166 km to the side. `d_near` flipped between 41.0 and 133.9 km for
/// 317 m of flight, and since the uniform disc prices EVERY screen-space error
/// of the pass at that distance, selection fell from 270 tiles to 26 on 52 of
/// 2880 frames, all above the Atlantic.
///
/// Following every branch the ray enters removes the comparison: nothing is
/// ranked while the numbers are degenerate, and the `min` at the end is taken
/// over answers that are real distances to real content. It is the shape of
/// cesium-native's `TilesetHeightQuery::findCandidateTiles`, which likewise
/// recurses into every child a ray intersects rather than electing one.
///
/// Two ranking keys were tried before this and both were measured wrong: the
/// distance to the volume's CENTRE is continuous but untrue — a level-0 tile's
/// centre is buried inside the Earth, so it reads 153 km on every frame and
/// flattens the whole film; the offset from the view AXIS elects the antipode,
/// which sits exactly on the line of sight 12 783 km away.
///
/// It reads [`TileTree::prior_properties`]: under the eye, where this descent
/// goes, nothing waits for a load, so volumes that tighten as loads land
/// would give a distance that depends on which had landed by then.
///
/// When the ray enters no child at all — a camera aimed away from the ground,
/// and the flat toy scenes of the tests — the distances are all strictly
/// positive, so they discriminate, and the classic nearest child is followed
/// alone. The degenerate case and the ranked case are disjoint by
/// construction: an eye inside a volume is always a ray hit.
fn deepest_content_along(
    tree: &dyn TileTree,
    view: &ViewState,
    id: TileId,
    budget: u32,
) -> Option<f64> {
    let props = tree.prior_properties(id);
    let here = props
        .has_content
        .then(|| props.bounding_volume.distance_to_point(view.position()));
    let children = tree.children(id);
    if children.is_empty() || budget == 0 {
        return here;
    }

    let hit = |&id: &TileId| {
        tree.prior_properties(id)
            .bounding_volume
            .hit_by_ray(view.position(), view.direction())
    };
    let on_the_ray: Vec<TileId> = children.iter().copied().filter(hit).collect();

    let below = if on_the_ray.is_empty() {
        children
            .into_iter()
            .min_by(|&a, &b| {
                let to = |id| {
                    tree.prior_properties(id)
                        .bounding_volume
                        .distance_to_point(view.position())
                };
                to(a).total_cmp(&to(b))
            })
            .and_then(|child| deepest_content_along(tree, view, child, budget - 1))
    } else {
        on_the_ray
            .into_iter()
            .filter_map(|child| deepest_content_along(tree, view, child, budget - 1))
            .reduce(f64::min)
    };

    // The deeper answer wins when there is one; this tile's own content is the
    // floor, for a subtree whose ray leads nowhere with content.
    below.or(here)
}

/// Recursive visit over the abstract [`TileTree`].
/// Whether a [`DetailArea`] refines a tile the screen-space error chose at
/// its own level: the first area that wants it and still has room for the
/// `children` it brings in place of one. Counted against that area.
fn detail_refines(
    config: &Config,
    props: &crate::source::TileProperties,
    children: usize,
    out: &mut TraversalOutput,
) -> bool {
    let added = children.saturating_sub(1) as u32;
    let mut declined = false;
    for (k, area) in config.detail_areas.iter().enumerate() {
        if !area.wants(&props.bounding_volume, props.geometric_error) {
            continue;
        }
        if out.detail_added.len() < config.detail_areas.len() {
            out.detail_added.resize(config.detail_areas.len(), 0);
        }
        if out.detail_added[k].saturating_add(added) > area.max_tiles {
            declined = true;
            continue;
        }
        out.detail_added[k] += added;
        return true;
    }
    if declined {
        out.detail_declined += 1;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn visit(
    tree: &dyn TileTree,
    residency: &dyn Residency,
    views: &[ViewState],
    config: &Config,
    rendered_last: &HashSet<TileId>,
    chosen_before: &HashSet<TileId>,
    uniform_distance: Option<f64>,
    occluder: Option<&Occluder>,
    id: TileId,
    depth: u32,
    out: &mut TraversalOutput,
    requested: &mut HashMap<TileId, usize>,
    ahead: &mut Ahead<'_>,
    (frames, envelopes): (u64, u64),
) -> Visit {
    // The bound on the work, before any of it: a tile past it is not looked at.
    // Reported as ready so that no ancestor holds on it; the pass is flagged
    // and its output is the caller's to discard.
    if out.stats.visited >= config.max_visits {
        out.truncated = true;
        return Visit::READY;
    }
    let props = tree.properties(id);
    out.stats.visited += 1;
    out.stats.max_depth = out.stats.max_depth.max(depth);
    // The frames at this tile: those still descending from above.
    let scene = Scene {
        tree,
        config,
        uniform_distance,
        occluder,
    };
    let frames_here = if frames == 0 {
        (0, 0)
    } else {
        ahead.frames_at(scene, id, &props, frames)
    };

    // Culling: a tile invisible in every view contributes nothing and never
    // blocks an ancestor's REPLACE.
    //
    // Invisible in two ways, and both are needed. Outside the frustum is the
    // obvious one. Behind the planet is the one that was missing, and on a
    // globe it is the larger of the two by far: a frustum from near the ground
    // passes through the planet and comes out the other side, so the far
    // hemisphere is *inside* it and passes the first test. See [`Occluder`].
    let sees = |v: &ViewState| {
        v.sees(&props.bounding_volume)
            && !occluder.is_some_and(|o| o.hides(&props.bounding_volume, v.position()))
    };
    if config.cull && !views.iter().any(sees) {
        out.stats.culled += 1;
        // With the distance, because "culled at depth 10" says nothing on its
        // own: ground 20 km away and ground behind the planet are both depth
        // 10, and only one of them is a bug.
        crate::det!(
            "tile",
            id = id.0,
            depth = depth,
            act = "cull",
            dist = views
                .iter()
                .map(|v| props.bounding_volume.distance_to_point(v.position()))
                .fold(f64::INFINITY, f64::min),
        );
        // A tile just outside the frustum is what a pan or a rotation brings in
        // next. Loading it now is the difference between turning onto ground
        // that is already there and turning onto ground that starts arriving.
        // Off by default, as in the reference: it is a real cost, paid for a
        // smoothness nobody sees until it is missing.
        if config.preload_siblings && props.has_content && !residency.is_resident(id) {
            // Out of sight, so the off-axis weighting would be meaningless here;
            // plain distance is the honest ordering for ground the camera has
            // not turned onto yet.
            let distance = views
                .iter()
                .map(|v| props.bounding_volume.distance_to_point(v.position()))
                .fold(f64::INFINITY, f64::min);
            request(out, requested, id, PriorityGroup::Preload, distance);
        }
        if frames_here.0 | frames_here.1 != 0 {
            let children = if frames_here.0 != 0 {
                tree.children(id)
            } else {
                Vec::new()
            };
            let finer = ahead.settle(id, &props, !children.is_empty(), frames_here);
            ahead.below(scene, &children, finer);
        }
        ahead.culled(scene, id, &props, envelopes);
        return Visit::READY;
    }

    // What to fetch first, among everything that is wanted.
    //
    // Distance alone treats a tile at the edge of vision as urgently as the one
    // the eye is pointed at, and on a wide view that is most of the queue. The
    // reference weights it by how far off-axis the tile is —
    // `(1 - dot(toTile, viewDirection)) * distance` — so dead ahead costs
    // nothing and directly behind costs double. It matters far more once
    // ancestors and siblings are queued speculatively: without it the
    // speculation competes with the picture instead of filling in around it.
    let priority = views
        .iter()
        .map(|v| {
            let to_tile = props.bounding_volume.center() - v.position();
            let magnitude = to_tile.length();
            if magnitude < 1.0e-5 {
                return 0.0;
            }
            let off_axis = 1.0 - (to_tile / magnitude).dot(v.direction());
            off_axis * props.bounding_volume.distance_to_point(v.position())
        })
        .fold(f64::INFINITY, f64::min);
    // The error, the largest of the views', and the depth it is priced
    // at (what the envelopes are priced from).
    let (mut sse, mut sse_at) = (0.0f64, 0.0f64);
    // And the least it can be, while the volume is a guess
    // (`TileTree::volume_guess`): the same, priced `guess` metres deeper,
    // as deep as the volume the tile keeps may lie.
    let guess = tree.volume_guess(id);
    let mut least = 0.0f64;
    for v in views {
        // Of the views that see the tile: one that does not has no say in
        // how finely it is drawn. A second view held on ground behind the
        // first would otherwise draw it as finely as the first would,
        // turned round. A single view that got here sees it.
        if config.cull && views.len() > 1 && !sees(v) {
            continue;
        }
        // Uniform detail by threshold: inside `radius × d_near` every
        // tile is priced at d_near (one level, no LOD wall in the
        // foreground); beyond, the shifted true distance takes over,
        // continuously. The batch decree keeps the distance its disc is
        // measured in; the interactive pass prices by view depth
        // (`ViewState::sse_depth`).
        let d = match uniform_distance {
            Some(near) if v.casting.is_none() => {
                let d = props.bounding_volume.distance_to_point(v.position());
                near.max(d - (config.uniform_detail_radius - 1.0).max(0.0) * near)
            }
            _ => v.sse_depth(&props.bounding_volume),
        };
        let e = v.screen_space_error(props.geometric_error, d);
        if e > sse {
            sse_at = d;
        }
        sse = sse.max(e);
        if let Some(t) = guess {
            least = least.max(v.screen_space_error(props.geometric_error, d + t));
        }
    }
    let least = if guess.is_some() { least } else { sse };

    let children = tree.children(id);
    let has_content = props.has_content;
    let has_children = !children.is_empty();
    // Everything the decision below is a function of, per tile.
    //
    // `children` is the field this exists for: it is answered by the terrain
    // availability, which GROWS as tiles land. A tile that reported no
    // children on one pass and four on the next is the tree changing shape
    // under the traversal — the whole reason two runs of one frame can
    // disagree — and nothing else in the trace can show it.
    crate::det!(
        "tile",
        id = id.0,
        depth = depth,
        act = "look",
        dist = views
            .iter()
            .map(|v| props.bounding_volume.distance_to_point(v.position()))
            .fold(f64::INFINITY, f64::min),
        sse = sse,
        ge = props.geometric_error,
        children = children.len(),
        content = has_content,
        resident = residency.is_resident(id),
    );
    // Refine when too coarse — or when there is nothing to render here
    // (structural empty tiles always descend).
    // La bande morte : voir `Config::refine_hysteresis`. Sans mémoire de la
    // frame précédente il n'y a rien à stabiliser, et le seuil nu s'applique.
    // The tile's own threshold: its source's (`TileTree::sse_factor`, 1 but
    // in a composite of sources priced differently, where the product is
    // then exact).
    let tau = config.maximum_screen_space_error * tree.sse_factor(id);
    let threshold = if config.refine_hysteresis <= 0.0 || chosen_before.is_empty() {
        tau
    } else if chosen_before.contains(&id) {
        // Choisie ici la dernière fois : il faut nettement pire pour la couper.
        tau * (1.0 + config.refine_hysteresis)
    } else {
        // Déjà coupée : il faut nettement mieux pour la recoller.
        tau / (1.0 + config.refine_hysteresis)
    };
    // On its least error: a tile whose volume is a guess refines where it
    // is too coarse whatever the ground under the guess turns out to be,
    // and nowhere else. No ancestor's content is waited for — the descent
    // goes straight to the level the view needs — and no guess refines
    // ground the exact volume would not: an eye inside a guessed column is
    // priced at the guess's depth, not at zero. Where the guess cannot
    // tell, the tile is a leaf: drawn, or asked for, at its level, until its
    // parent's heights land and make its volume exact.
    let refines = has_children && (least > threshold || !has_content);
    // Or when a detail area wants it finer than its stated error says,
    // within the area's bound.
    let refines = refines || (has_children && detail_refines(config, &props, children.len(), out));
    if has_children && sse > threshold && !refines {
        crate::det!("tile", id = id.0, depth = depth, act = "guessed");
    }
    // Refined past on a guess: what makes every volume below exact.
    if refines && has_content && !tree.bounds_children(id) {
        out.unsettled.push(id);
    }

    // Coarse ground over the whole visible region, held ready for a zoom-out.
    //
    // Every tile the traversal refines *past* is asked for, speculatively, at
    // the lowest priority. That is not the column above the camera — the
    // traversal walks the whole visible quadtree, so it is one coarse layer
    // spread across everything in view, which is exactly what a zoom-out lands
    // on. The descent otherwise never asks for any of it, and pulling back
    // exposes a horizon nothing was ever fetched for.
    //
    // The cost is bounded by the shape of a quadtree rather than by a guess:
    // each level up holds a quarter as many tiles as the one below, so the
    // whole ancestry above a frontier sums to about a third of it again.
    if config.preload_ancestors && refines && has_content && !residency.is_resident(id) {
        request(out, requested, id, PriorityGroup::Preload, priority);
    }
    // The frames that descend: with the present pass where it refines, on
    // their own past its frontier.
    let frames_down = if frames_here.0 | frames_here.1 == 0 {
        0
    } else {
        ahead.settle(id, &props, has_children, frames_here)
    };
    if !refines && frames_down != 0 {
        ahead.below(scene, &children, frames_down);
    }
    // The envelopes: those that would choose a tile refined here stop; one
    // that would refine a tile chosen here lists its children.
    let envelopes_down = if envelopes == 0 {
        0
    } else if refines {
        ahead.coarser(id, &props, tau, sse, sse_at, envelopes)
    } else {
        if has_children && has_content {
            ahead.finer(scene, id, &props, &children, tau, sse, sse_at, envelopes);
        }
        0
    };
    let ahead_mask = (frames_down, envelopes_down);

    if !refines {
        if !has_content {
            // A leaf with nothing in it and nowhere to descend. Reported ready,
            // because in 3D Tiles an empty leaf genuinely means *there is
            // nothing here* — a region with no buildings is not a region that
            // failed to load.
            //
            // But the traversal cannot tell that apart from data that should
            // have been there and was not, and the two look identical from
            // here: both return ready, both draw nothing, and under REPLACE
            // both release the ancestor that was covering that ground. The
            // result is a hole with clean tile edges, and it is silent.
            //
            // So it is counted. A globe should never produce one — terrain
            // tiles all carry content — and a count above zero over a terrain
            // traversal means the tree is saying something it should not.
            // Counted *and* named. The count is what a host can watch every
            // frame without reading anything; the line is what says which
            // ground, when someone is looking at a hole and wants to know.
            out.stats.gaps += 1;
            crate::det!("tile", id = id.0, depth = depth, act = "bare");
            tracing::debug!(
                ?id,
                depth,
                "empty leaf: nothing is drawn here, and the ancestor covering                  it is released"
            );
            return Visit::READY_BUT_BARE;
        }
        out.chosen.push(id);
        if residency.is_resident(id) {
            crate::det!("tile", id = id.0, depth = depth, act = "select", sse = sse);
            out.selected.push((id, sse));
            return if rendered_last.contains(&id) {
                Visit::drawn()
            } else {
                Visit::READY
            };
        }
        crate::det!("tile", id = id.0, depth = depth, act = "want", sse = sse);
        request(out, requested, id, PriorityGroup::Urgent, priority);
        return Visit::waiting_on_one();
    }

    match props.refine {
        Refine::Add => {
            // Additive: the parent stays visible; children refine on top.
            let mut waiting = 0;
            let mut drawn_below = false;
            let mut children_cover = true;
            // Additive: this tile is the base layer. Drawn, it covers the whole
            // subtree on its own; missing, only the children can.
            let base_covers = has_content && residency.is_resident(id);
            if has_content {
                if residency.is_resident(id) {
                    out.selected.push((id, sse));
                } else {
                    request(out, requested, id, PriorityGroup::Normal, priority);
                    waiting += 1;
                }
            }
            for child in children {
                let below = visit(
                    tree,
                    residency,
                    views,
                    config,
                    rendered_last,
                    chosen_before,
                    uniform_distance,
                    occluder,
                    child,
                    depth + 1,
                    out,
                    requested,
                    ahead,
                    ahead_mask,
                );
                waiting += below.not_yet_renderable;
                drawn_below |= below.any_were_rendered_last_frame;
                children_cover &= below.covers;
            }
            // Additive never holds — the parent stays on screen — so it is
            // always "ready"; the count still travels up for the limit above.
            Visit {
                ready: true,
                not_yet_renderable: waiting,
                any_were_rendered_last_frame: drawn_below || rendered_last.contains(&id),
                covers: base_covers || children_cover,
            }
        }
        Refine::Replace => {
            // Tentatively select the children; roll their selections back if
            // any visible branch is not renderable yet (hold-until-ready).
            let mark = out.selected.len();
            let request_mark = out.requests.len();
            let mut all_ready = true;
            let mut waiting = 0;
            let mut drawn_below = false;
            let mut children_cover = true;
            for child in children {
                let child_visit = visit(
                    tree,
                    residency,
                    views,
                    config,
                    rendered_last,
                    chosen_before,
                    uniform_distance,
                    occluder,
                    child,
                    depth + 1,
                    out,
                    requested,
                    ahead,
                    ahead_mask,
                );
                all_ready &= child_visit.ready;
                waiting += child_visit.not_yet_renderable;
                drawn_below |= child_visit.any_were_rendered_last_frame;
                children_cover &= child_visit.covers;
            }
            if all_ready || !config.forbid_holes {
                return Visit {
                    ready: all_ready,
                    not_yet_renderable: waiting,
                    any_were_rendered_last_frame: drawn_below,
                    covers: children_cover,
                };
            }

            // Some of this subtree is already on screen. Keep drawing it.
            //
            // A hold exists to avoid showing a hole while a refinement lands.
            // When descendants are *already drawn*, discarding them creates the
            // very hole it is there to prevent — and worse, if the tile standing
            // in for them is not resident either, the discard travels up and the
            // next level does the same, all the way to the root. Measured at the
            // instant of a tilt: 866 selected tiles became 1, with 1792 ready on
            // the GPU and drawn by nothing. The picture is allowed to be uneven
            // while it settles; it is not allowed to disappear.
            // …but only if they cover **all** of it.
            //
            // This guard used to ask "is any descendant on screen", and that is
            // the bug the whole file was chasing. Four children, three of them
            // drawn and one still loading: the answer was yes, the three kept
            // their selections, the fourth selected nothing — and this tile,
            // resident and able to stand in for it, declined to. A quarter of
            // the ground went bare for as long as the load took. Transient, on
            // zoom-out, with the covering ancestor sitting ready on the GPU:
            // exactly what was reported for days.
            //
            // Asking whether every descendant is *covered* is the question that
            // was meant. When one is not, the branch below holds: the
            // descendants move to `awaiting` and this tile stands in for all of
            // them.
            //
            // The cost is stated rather than hidden. If this tile is not
            // resident either, the hold travels up until it finds one that is —
            // at worst the pinned floor, so coverage is guaranteed — and the
            // picture drops a level or two of sharpness while the straggler
            // lands. Blurry beats bare, and a fill mesh (`ServerMessage::Fill`)
            // removes even that by covering the one missing rectangle instead.
            if drawn_below && children_cover {
                out.stats.held_but_drawn += 1;
                tracing::debug!(
                    ?id,
                    depth,
                    waiting,
                    "descendants are still on screen and cover this ground: keeping them"
                );
                return Visit {
                    ready: false,
                    not_yet_renderable: waiting,
                    any_were_rendered_last_frame: true,
                    covers: true,
                };
            }
            // Hold: drop descendant selections, stand in with this tile. The
            // descendants are still wanted — they are what the hold is waiting
            // for — so they are moved aside rather than forgotten.
            let held_from = out.awaiting.len();
            out.awaiting
                .extend(out.selected.drain(mark..).map(|(tile, _)| tile));
            // What the hold waits on, before a cut below drops the requests:
            // the descendants it moved aside, and those still asked for.
            out.blockers.extend_from_slice(&out.awaiting[held_from..]);
            let waited_on: Vec<TileId> = out.requests[request_mark..]
                .iter()
                .filter(|r| r.group != PriorityGroup::Preload)
                .map(|r| r.tile)
                .collect();

            // Waiting on heaps of descendants, with nothing of our own on
            // screen yet: ask for THIS tile and cancel the whole subtree's
            // requests.
            //
            // Without this the traversal asks for everything it would like to
            // end up with, all at once. Measured on a zoom to seven kilometres:
            // 1156 outstanding requests against 117 tiles actually selected,
            // draining sixty-four at a time with each terrain tile awaiting its
            // own imagery mosaic — about seven seconds of black ground before
            // anything appeared. One coarse tile arrives in one round trip and
            // covers all of it; the detail then refines into a picture that is
            // already there.
            //
            // Only when this tile was not drawn last frame. Once it is on
            // screen there is no black to avoid, and cutting the subtree off
            // then would stall refinement instead of accelerating it.
            let on_screen_already = rendered_last.contains(&id);
            let cut_the_subtree_loose =
                !on_screen_already && waiting > config.loading_descendant_limit;
            if !cut_the_subtree_loose {
                out.blockers.extend(waited_on);
            }
            if cut_the_subtree_loose {
                for dropped in out.requests.drain(request_mark..) {
                    requested.remove(&dropped.tile);
                }
                // The indices the map holds are positions in `out.requests`, and
                // everything from the mark on has just moved. Nothing below the
                // mark shifted, so only entries past it would be stale — and
                // they are exactly the ones just removed.
                debug_assert!(requested.values().all(|&at| at < out.requests.len()));
                out.stats.deferred_subtrees += 1;
                if has_content && !residency.is_resident(id) {
                    request(out, requested, id, PriorityGroup::Urgent, priority);
                }
            }

            if has_content {
                if residency.is_resident(id) {
                    out.selected.push((id, sse));
                    // Drawable here, so the ground is covered: the ancestors
                    // above are told this branch costs them nothing, whatever
                    // is still streaming underneath.
                    return if rendered_last.contains(&id) {
                        Visit::drawn()
                    } else {
                        Visit::READY
                    };
                }
                request(out, requested, id, PriorityGroup::Urgent, priority);
            }
            Visit {
                ready: false,
                any_were_rendered_last_frame: false,
                // Nothing here and nothing below: this ground is bare, and
                // saying so is what lets an ancestor stand in for it.
                covers: false,
                // Collapsed to one *only* when the subtree was cut loose: this
                // tile is then genuinely the only thing the branch waits for.
                // Otherwise the count keeps climbing, which is the whole point
                // — collapsing it at every level meant it never reached the
                // limit and the cut-off never fired at all.
                not_yet_renderable: if cut_the_subtree_loose {
                    1
                } else {
                    waiting.max(1)
                },
            }
        }
    }
}

/// Asks for a tile once, at the highest urgency anyone asked for it.
///
/// A tile can be reached twice in one pass: speculatively on the way down, and
/// then urgently because a hold above it needs it *now*. Deduplicating on first
/// arrival would freeze it at whichever urgency happened to come first — and the
/// speculative one always comes first, since it fires before the descent. The
/// tile the picture is waiting on would then sit at the back of the queue behind
/// every other guess.
fn request(
    out: &mut TraversalOutput,
    requested: &mut HashMap<TileId, usize>,
    tile: TileId,
    group: PriorityGroup,
    priority: f64,
) {
    match requested.get(&tile) {
        Some(&at) => {
            let existing = &mut out.requests[at];
            if group > existing.group {
                existing.group = group;
                existing.priority = priority;
            } else if group == existing.group {
                existing.priority = existing.priority.min(priority);
            }
        }
        None => {
            requested.insert(tile, out.requests.len());
            out.requests.push(ContentRequest {
                tile,
                group,
                priority,
            });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use glam::{dvec2, dvec3};

    /// A tree built in code for the traversal's tests: a flat arena, ids in
    /// pre-order from the root (a node, then each child's subtree in turn),
    /// each node's refinement inherited from its parent unless it says
    /// otherwise, `Replace` at the root. The shape a tileset's arena has, so
    /// a test reads the same ids, volumes and errors it read when its tree
    /// came from tileset JSON. It parses nothing.
    pub(crate) struct TestTree {
        tiles: Vec<TestTile>,
        /// How many [`TestTree::graft`]s changed it: its revision.
        edits: u64,
        /// The class its meshes are charged to; the trait's default unless
        /// [`TestTree::of_class`] says otherwise.
        class: Option<crate::budget::Class>,
    }

    /// One tile of a [`TestTree`].
    pub(crate) struct TestTile {
        pub(crate) bounding_volume: crate::math::BoundingVolume,
        pub(crate) geometric_error: f64,
        pub(crate) refine: Refine,
        pub(crate) content: bool,
        pub(crate) children: Vec<TileId>,
        pub(crate) parent: Option<TileId>,
        pub(crate) depth: u32,
    }

    /// A node to build a [`TestTree`] from: a volume and an error, content by
    /// default, its refinement inherited unless set.
    pub(crate) struct Node {
        volume: crate::math::BoundingVolume,
        error: f64,
        refine: Option<Refine>,
        content: bool,
        children: Vec<Node>,
    }

    impl Node {
        /// A sphere in the tree's own frame, taken through the identity
        /// transform as a tileset takes its volumes.
        pub(crate) fn sphere(x: f64, y: f64, z: f64, radius: f64, error: f64) -> Node {
            let volume = crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                center: DVec3::new(x, y, z),
                radius,
            })
            .transformed(&DMat4::IDENTITY);
            Node {
                volume,
                error,
                refine: None,
                content: true,
                children: Vec::new(),
            }
        }

        /// A `[west, south, east, north, min height, max height]` region
        /// (radians, metres), bounded as a tileset bounds one.
        pub(crate) fn region(region: [f64; 6], error: f64) -> Node {
            Node {
                volume: crate::math::BoundingVolume::Obb(crate::geo::region_to_obb(&region)),
                error,
                refine: None,
                content: true,
                children: Vec::new(),
            }
        }

        pub(crate) fn refine(mut self, refine: Refine) -> Node {
            self.refine = Some(refine);
            self
        }

        /// A structural tile: no content of its own.
        pub(crate) fn empty(mut self) -> Node {
            self.content = false;
            self
        }

        pub(crate) fn with(mut self, children: Vec<Node>) -> Node {
            self.children = children;
            self
        }
    }

    impl TestTree {
        pub(crate) fn new(root: Node) -> TestTree {
            let mut tree = TestTree {
                tiles: Vec::new(),
                edits: 0,
                class: None,
            };
            tree.push(root, None, Refine::Replace, 0);
            tree
        }

        /// The same tree, its meshes charged to `class` (a tileset's are
        /// charged to its own class).
        pub(crate) fn of_class(mut self, class: crate::budget::Class) -> TestTree {
            self.class = Some(class);
            self
        }

        pub(crate) fn root(&self) -> TileId {
            TileId(0)
        }

        pub(crate) fn tile(&self, id: TileId) -> &TestTile {
            &self.tiles[id.0 as usize]
        }

        /// Hangs `node` under `host`, which gives its content up for it: the
        /// one edit a tree takes while it is walked (an external tileset's
        /// graft, in 3D Tiles). Bumps the revision.
        pub(crate) fn graft(&mut self, host: TileId, node: Node) -> TileId {
            let (refine, depth) = {
                let h = self.tile(host);
                (h.refine, h.depth)
            };
            let id = self.push(node, Some(host), refine, depth + 1);
            let h = &mut self.tiles[host.0 as usize];
            h.content = false;
            h.children.push(id);
            self.edits += 1;
            id
        }

        fn push(
            &mut self,
            node: Node,
            parent: Option<TileId>,
            inherited: Refine,
            depth: u32,
        ) -> TileId {
            let refine = node.refine.unwrap_or(inherited);
            let id = TileId(self.tiles.len() as u64);
            self.tiles.push(TestTile {
                bounding_volume: node.volume,
                geometric_error: node.error,
                refine,
                content: node.content,
                children: Vec::new(),
                parent,
                depth,
            });
            let children: Vec<TileId> = node
                .children
                .into_iter()
                .map(|child| self.push(child, Some(id), refine, depth + 1))
                .collect();
            self.tiles[id.0 as usize].children = children;
            id
        }
    }

    impl crate::source::TileTree for TestTree {
        fn roots(&self) -> Vec<TileId> {
            vec![self.root()]
        }

        fn children(&self, id: TileId) -> Vec<TileId> {
            self.tile(id).children.clone()
        }

        fn properties(&self, id: TileId) -> crate::source::TileProperties {
            let t = self.tile(id);
            crate::source::TileProperties {
                bounding_volume: t.bounding_volume,
                geometric_error: t.geometric_error,
                refine: t.refine,
                has_content: t.content,
            }
        }

        fn parent(&self, id: TileId) -> Option<TileId> {
            self.tile(id).parent
        }

        fn level(&self, id: TileId) -> u32 {
            self.tile(id).depth
        }

        fn revision(&self) -> Option<u64> {
            Some(self.edits)
        }

        fn mesh_class(&self, _id: TileId) -> crate::budget::Class {
            self.class.unwrap_or(crate::budget::Class::TerrainMesh)
        }
    }

    /// Two REPLACE roots of radius 10 at one depth, 1000 m in front of an
    /// eye at the origin looking down −z: one dead ahead, one 1500 m to the
    /// side (56° off axis, inside a 2:1 screen's 63° half-width). Each has
    /// two leaf children. The ahead root is 990 m from the eye, the side
    /// one 1793 m, and both are 990 m deep.
    pub(crate) struct BandTree;

    impl BandTree {
        /// The roots' geometric error: an SSE of 20 px at 990 m through
        /// [`BandTree::view`]'s 512 px focal — over the default 16 px — and
        /// of 11 px at the side root's 1793 m.
        pub(crate) const ERROR: f64 = 20.0 * 990.0 / 512.0;

        fn centre(id: TileId) -> DVec3 {
            let root = if id.0 == 0 || id.0 == 2 || id.0 == 3 {
                dvec3(0.0, 0.0, -1000.0)
            } else {
                dvec3(1500.0, 0.0, -1000.0)
            };
            match id.0 {
                2 | 4 => root - dvec3(5.0, 0.0, 0.0),
                3 | 5 => root + dvec3(5.0, 0.0, 0.0),
                _ => root,
            }
        }

        /// The eye at `(0, 0, z)` looking down −z through a 2048 × 1024
        /// screen, 90° high: a focal of 512 px.
        pub(crate) fn view(z: f64) -> ViewState {
            ViewState::perspective(
                dvec3(0.0, 0.0, z),
                dvec3(0.0, 0.0, -1.0),
                dvec3(0.0, 1.0, 0.0),
                dvec2(2048.0, 1024.0),
                std::f64::consts::FRAC_PI_2,
            )
        }

        pub(crate) fn residency() -> ResidentSet {
            let mut r = ResidentSet::default();
            for t in 0..6 {
                r.insert(TileId(t));
            }
            r
        }
    }

    impl crate::source::TileTree for BandTree {
        fn roots(&self) -> Vec<TileId> {
            vec![TileId(0), TileId(1)]
        }
        fn children(&self, id: TileId) -> Vec<TileId> {
            match id.0 {
                0 => vec![TileId(2), TileId(3)],
                1 => vec![TileId(4), TileId(5)],
                _ => Vec::new(),
            }
        }
        fn properties(&self, id: TileId) -> crate::source::TileProperties {
            let root = id.0 < 2;
            crate::source::TileProperties {
                bounding_volume: crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                    center: Self::centre(id),
                    radius: if root { 10.0 } else { 5.0 },
                }),
                geometric_error: if root { Self::ERROR } else { 0.0 },
                refine: crate::source::Refine::Replace,
                has_content: true,
            }
        }
    }

    fn select(
        view: ViewState,
        config: &Config,
        chosen_before: &HashSet<TileId>,
    ) -> HashSet<TileId> {
        let mut out = TraversalOutput::default();
        traverse(
            &BandTree,
            &BandTree::residency(),
            &[view],
            config,
            0,
            &HashSet::new(),
            chosen_before,
            &mut out,
        );
        out.selected.iter().map(|(t, _)| *t).collect()
    }

    /// **Two tiles at one view depth are refined alike, however far apart
    /// across the screen** (Laurent, 2026-11-24). Priced by the distance to
    /// the eye, the level changes in rings round the camera: the tile dead
    /// ahead is refined, its neighbour at the screen's edge — as deep, as
    /// big on screen — is not, and a layer is ready in arcs. Priced by its
    /// depth along the view axis, the two decide the same, and the level
    /// changes in bands parallel to the screen. Red with the distance.
    #[test]
    fn two_tiles_at_one_view_depth_are_refined_alike() {
        let none = HashSet::new();
        let near = select(BandTree::view(0.0), &Config::default(), &none);
        for (root, kids) in [(0, [2, 3]), (1, [4, 5])] {
            assert!(
                !near.contains(&TileId(root)) && kids.iter().all(|k| near.contains(&TileId(*k))),
                "root {root} refined at 990 m deep: {near:?}"
            );
        }
        // Twice as far: both at 10 px, neither refined.
        let far = select(BandTree::view(990.0), &Config::default(), &none);
        assert!(
            far.contains(&TileId(0)) && far.contains(&TileId(1)),
            "{far:?}"
        );
    }

    /// **The margin between levels holds a tile within it and lets it go
    /// beyond it** (Laurent, 2026-11-24). A tile chosen at its level last
    /// time is refined only once its error passes `τ (1 + m)`; a tile
    /// refined last time comes back only once it falls under `τ / (1 + m)`.
    /// Deterministic: the memory is the previous pass's choice, no clock.
    #[test]
    fn the_margin_holds_a_tile_within_it_and_switches_beyond_it() {
        let m = 0.3;
        let config = Config {
            refine_hysteresis: m,
            ..Config::default()
        };
        let tau = config.maximum_screen_space_error;
        // The ahead root's error is ERROR × 512 / depth; its depth is
        // 990 + z.
        let at = |sse: f64| BandTree::view(BandTree::ERROR * 512.0 / sse - 990.0);
        let at_level: HashSet<TileId> = [TileId(0), TileId(1)].into();
        let refined: HashSet<TileId> = [2, 3, 4, 5].map(TileId).into();
        // Chosen at its level: held inside the margin, refined past it.
        let held = select(at(tau * (1.0 + m / 2.0)), &config, &at_level);
        assert!(held.contains(&TileId(0)), "held inside: {held:?}");
        let split = select(at(tau * (1.0 + 2.0 * m)), &config, &at_level);
        assert!(!split.contains(&TileId(0)), "refined past: {split:?}");
        // Refined: kept refined inside the margin, merged past it.
        let kept = select(at(tau / (1.0 + m / 2.0)), &config, &refined);
        assert!(!kept.contains(&TileId(0)), "kept refined inside: {kept:?}");
        let merged = select(at(tau / (1.0 + 2.0 * m)), &config, &refined);
        assert!(merged.contains(&TileId(0)), "merged past: {merged:?}");
        // No margin: the bare comparison either way.
        let bare = Config {
            refine_hysteresis: 0.0,
            ..config
        };
        let flips = select(at(tau * (1.0 + m / 2.0)), &bare, &at_level);
        assert!(!flips.contains(&TileId(0)), "no margin: {flips:?}");
    }

    /// Two leaves on a planet: one under the eye, one on the far side. Both
    /// inside the frustum, only one of them visible.
    struct PlanetTree {
        radius: f64,
    }

    impl PlanetTree {
        /// A tile centred at `angle` round the equator from the sub-eye point.
        fn at(&self, angle_deg: f64) -> crate::math::BoundingVolume {
            let a = angle_deg.to_radians();
            crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                center: dvec3(self.radius * a.cos(), self.radius * a.sin(), 0.0),
                radius: 1_000.0,
            })
        }
    }

    impl crate::source::TileTree for PlanetTree {
        fn roots(&self) -> Vec<TileId> {
            vec![TileId(0), TileId(1)]
        }
        fn children(&self, _id: TileId) -> Vec<TileId> {
            Vec::new()
        }
        fn properties(&self, id: TileId) -> crate::source::TileProperties {
            crate::source::TileProperties {
                bounding_volume: self.at(if id == TileId(0) { 0.0 } else { 150.0 }),
                geometric_error: 0.0,
                refine: crate::source::Refine::Replace,
                has_content: true,
            }
        }
        fn occluder(&self) -> Option<Occluder> {
            Some(Occluder {
                center: DVec3::ZERO,
                radius: self.radius,
            })
        }
    }

    /// The bound on a pass's work is counted in tiles: past it the pass stops
    /// descending and says so, and below it nothing is flagged.
    #[test]
    fn a_pass_stops_at_its_bound_and_says_so() {
        const R: f64 = 6_356_752.0;
        let tree = PlanetTree { radius: R };
        let views = vec![ViewState::perspective(
            dvec3(R + 5_000.0, 0.0, 0.0),
            dvec3(-1.0, 0.0, 0.0),
            dvec3(0.0, 0.0, 1.0),
            dvec2(1024.0, 1024.0),
            60.0f64.to_radians(),
        )];
        let none = HashSet::new();
        let run = |max_visits| {
            let mut out = TraversalOutput::default();
            traverse(
                &tree,
                &ResidentSet::default(),
                &views,
                &Config {
                    max_visits,
                    ..Config::default()
                },
                0,
                &none,
                &none,
                &mut out,
            );
            out
        };
        let whole = run(DEFAULT_MAX_VISITS);
        assert_eq!(whole.stats.visited, 2);
        assert!(!whole.truncated);
        let cut = run(1);
        assert_eq!(cut.stats.visited, 1, "one tile, then it stops");
        assert!(cut.truncated);
    }

    /// The screen's centre first: 1 under the axis and wherever a footprint
    /// covers it, 0 at the corners and behind the eye, half way at half the
    /// half-diagonal.
    #[test]
    fn screen_centrality_runs_from_the_centre_to_the_corners() {
        use glam::{DVec2, DVec3};
        let v = ViewState::perspective(
            DVec3::ZERO,
            DVec3::NEG_Z,
            DVec3::Y,
            DVec2::new(1000.0, 1000.0),
            std::f64::consts::FRAC_PI_2,
        );
        // A square 90° lens: tangents of 1, a half-diagonal of √2.
        let at = |x: f64, y: f64, r: f64| v.screen_centrality(DVec3::new(x, y, -10.0), r);
        assert_eq!(at(0.0, 0.0, 0.1), 1.0);
        assert_eq!(at(3.0, 0.0, 4.0), 1.0, "a footprint over the centre");
        let half = at(10.0 * std::f64::consts::SQRT_2 / 2.0, 0.0, 0.0);
        assert!((half - 0.5).abs() < 1e-9, "{half}");
        assert_eq!(at(10.0, 10.0, 0.0), 0.0, "a corner");
        assert_eq!(
            v.screen_centrality(DVec3::new(0.0, 0.0, 10.0), 1.0),
            0.0,
            "behind"
        );
    }

    /// Ground behind the planet is not selected, and the traversal has to be
    /// *told* about the planet for that to happen.
    ///
    /// This is the test that was missing when the cull was written. The maths
    /// had its own tests and they passed; the cull still did nothing on a real
    /// frame, because nothing checked that the two ends were joined. A unit
    /// test of a predicate is not a test of a decision.
    #[test]
    fn the_far_side_of_the_planet_is_not_selected() {
        const R: f64 = 6_356_752.0;
        let tree = PlanetTree { radius: R };
        // Both resident: a tile that is not resident is *requested*, never
        // selected, and the question here is which ground gets drawn.
        let mut residency = ResidentSet::default();
        residency.insert(TileId(0));
        residency.insert(TileId(1));
        // Eye 5 km up, looking straight down through the planet, so that BOTH
        // tiles are inside the frustum — otherwise the frustum alone would
        // drop the far one and the test would prove nothing.
        let views = vec![ViewState::perspective(
            dvec3(R + 5_000.0, 0.0, 0.0),
            dvec3(-1.0, 0.0, 0.0),
            dvec3(0.0, 0.0, 1.0),
            dvec2(1024.0, 1024.0),
            60.0f64.to_radians(),
        )];
        let far = tree.properties(TileId(1)).bounding_volume;
        assert!(
            far.intersects_frustum(views[0].frustum()),
            "the fixture is wrong: the far tile has to be inside the frustum"
        );

        let rendered_last = HashSet::new();
        let mut out = TraversalOutput::default();
        traverse(
            &tree,
            &residency,
            &views,
            &Config::default(),
            0,
            &rendered_last,
            &rendered_last,
            &mut out,
        );
        let selected: HashSet<TileId> = out.selected.iter().map(|(t, _)| *t).collect();
        assert!(
            selected.contains(&TileId(0)),
            "the ground under the camera has to be selected"
        );
        assert!(
            !selected.contains(&TileId(1)),
            "ground on the far side of the planet was selected"
        );

        // And with the cull switched off it comes back, which is what makes
        // the assertion above about the cull rather than about the fixture.
        let mut out = TraversalOutput::default();
        traverse(
            &tree,
            &residency,
            &views,
            &Config {
                horizon_culling: false,
                ..Config::default()
            },
            0,
            &rendered_last,
            &rendered_last,
            &mut out,
        );
        let selected: HashSet<TileId> = out.selected.iter().map(|(t, _)| *t).collect();
        assert!(
            selected.contains(&TileId(1)),
            "with horizon culling off the far side must come back, or this \
             test is measuring something else"
        );
    }

    /// A lone tile with nothing to hide it, beside the planet: a building set
    /// floating in space as far as the traversal can tell.
    struct Lone;

    impl crate::source::TileTree for Lone {
        fn roots(&self) -> Vec<TileId> {
            vec![TileId(0)]
        }
        fn children(&self, _id: TileId) -> Vec<TileId> {
            Vec::new()
        }
        fn properties(&self, _id: TileId) -> crate::source::TileProperties {
            crate::source::TileProperties {
                bounding_volume: crate::math::BoundingVolume::Sphere(crate::math::Sphere {
                    center: dvec3(6_356_752.0 + 1_000.0, 0.0, 0.0),
                    radius: 100.0,
                }),
                geometric_error: 0.0,
                refine: crate::source::Refine::Replace,
                has_content: true,
            }
        }
    }

    /// **Each source is culled against its own occluder.** A planet's far
    /// side stays hidden with a source beside it that has no planet: one
    /// occluder for the whole composite would have to be unanimous, and the
    /// lone source would switch horizon culling off for the globe. Red with
    /// the composite's one occluder: the far side selected.
    #[test]
    fn each_source_is_culled_against_its_own_occluder() {
        const R: f64 = 6_356_752.0;
        let composite = crate::source::CompositeTileTree::new(vec![
            Box::new(PlanetTree { radius: R }),
            Box::new(Lone),
        ]);
        assert!(
            composite.occluder().is_none(),
            "the fixture is wrong: the sources must disagree"
        );
        let mut residency = ResidentSet::default();
        for t in [
            TileId(0).with_tag(0),
            TileId(1).with_tag(0),
            TileId(0).with_tag(1),
        ] {
            residency.insert(t);
        }
        let views = vec![ViewState::perspective(
            dvec3(R + 5_000.0, 0.0, 0.0),
            dvec3(-1.0, 0.0, 0.0),
            dvec3(0.0, 0.0, 1.0),
            dvec2(1024.0, 1024.0),
            60.0f64.to_radians(),
        )];
        let none = HashSet::new();
        let mut out = TraversalOutput::default();
        traverse(
            &composite,
            &residency,
            &views,
            &Config::default(),
            0,
            &none,
            &none,
            &mut out,
        );
        let selected: HashSet<TileId> = out.selected.iter().map(|(t, _)| *t).collect();
        assert!(
            selected.contains(&TileId(0).with_tag(0)),
            "the ground below"
        );
        assert!(selected.contains(&TileId(0).with_tag(1)), "the lone source");
        assert!(
            !selected.contains(&TileId(1).with_tag(0)),
            "the far side of the planet was selected beside a source with no planet"
        );
    }

    /// **A source's screen-space error factor sets how finely it is
    /// refined**, in the traversal as for a tree of its own: the same
    /// tileset twice, at the traversal's error and at four times it, from
    /// where the first refines and the second does not. Red with the factor
    /// ignored: both refined.
    #[test]
    fn a_sources_sse_factor_sets_how_finely_it_is_refined() {
        use crate::source::{SourceOptions, TileTree};
        let tree = || -> Box<dyn TileTree> { Box::new(mini_tileset()) };
        struct Nothing;
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        impl crate::source::TileLoader for Nothing {
            async fn load(
                &self,
                _id: TileId,
            ) -> Result<crate::source::Loaded, crate::source::LoadError> {
                Err(crate::source::LoadError::Failed("nothing".into()))
            }
        }
        let scene = crate::source::Composite::new();
        let fine = scene
            .add(
                tree(),
                std::sync::Arc::new(Nothing),
                SourceOptions::default(),
            )
            .expect("a tag");
        let coarse = scene
            .add(
                tree(),
                std::sync::Arc::new(Nothing),
                SourceOptions {
                    sse_factor: 4.0,
                    ..SourceOptions::default()
                },
            )
            .expect("a tag");
        let composite = scene.tree();
        assert_eq!(composite.sse_factor(TileId(0).with_tag(coarse)), 4.0);
        let mut residency = ResidentSet::default();
        for tag in [fine, coarse] {
            for t in 0..5 {
                residency.insert(TileId(t).with_tag(tag));
            }
        }
        // The root (geometric error 50) seen from where its error is about
        // twice the default 16 px: over 16, under 64.
        let focal = 1024.0 / (2.0 * (30.0f64.to_radians()).tan());
        let d = 50.0 * focal / 32.0;
        let views = vec![ViewState::perspective(
            dvec3(0.0, 0.0, d + 100.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 1024.0),
            60.0f64.to_radians(),
        )];
        let none = HashSet::new();
        let mut out = TraversalOutput::default();
        traverse(
            &composite,
            &residency,
            &views,
            &Config::default(),
            0,
            &none,
            &none,
            &mut out,
        );
        let roots: Vec<TileId> = composite.roots();
        let selected: HashSet<TileId> = out.selected.iter().map(|(t, _)| *t).collect();
        let root_of = |tag: u8| *roots.iter().find(|r| r.tag() == tag).expect("a root");
        assert!(
            !selected.contains(&root_of(fine)),
            "the source at the traversal's error is refined"
        );
        assert!(
            selected.contains(&root_of(coarse)),
            "the source at four times the error is not: {selected:?}"
        );
    }

    /// Root sphere (radius 100) with four leaf children (radius 30) laid out
    /// in the Z=0 plane. REPLACE refinement, leaves have geometricError 0.
    fn mini_tileset() -> TestTree {
        let child = |x: f64, y: f64| Node::sphere(x, y, 0.0, 30.0, 0.0);
        TestTree::new(
            Node::sphere(0.0, 0.0, 0.0, 100.0, 50.0)
                .refine(Refine::Replace)
                .with(vec![
                    child(-50.0, -50.0),
                    child(50.0, -50.0),
                    child(-50.0, 50.0),
                    child(50.0, 50.0),
                ]),
        )
    }

    /// Marks every tile at `depth` resident and nothing else — the state a
    /// finished zoom-in leaves behind, and the one a zoom-out starts from.
    ///
    /// It is the only state where speculation means anything: with an empty
    /// residency every tile is wanted *now*, so a preload is immediately
    /// upgraded to urgent and there is nothing speculative left to observe.
    fn residency_at_depth(ts: &TestTree, depth: u32) -> ResidentSet {
        fn walk(ts: &TestTree, id: TileId, at: u32, want: u32, out: &mut ResidentSet) {
            if at == want {
                out.insert(id);
                return;
            }
            for child in ts.tile(id).children.clone() {
                walk(ts, child, at + 1, want, out);
            }
        }
        let mut residency = ResidentSet::default();
        walk(ts, ts.root(), 0, depth, &mut residency);
        residency
    }

    /// A tileset deep enough that a close camera wants far more tiles than any
    /// one round trip can deliver: `fanout^depth` leaves under one root.
    fn deep_tileset(depth: u32) -> TestTree {
        fn node(level: u32, depth: u32, radius: f64, x: f64, y: f64) -> Node {
            if level == depth {
                return Node::sphere(x, y, 0.0, radius, 0.0).refine(Refine::Replace);
            }
            let half = radius / 2.0;
            let kids: Vec<Node> = [(-half, -half), (half, -half), (-half, half), (half, half)]
                .iter()
                .map(|(dx, dy)| node(level + 1, depth, half, x + dx, y + dy))
                .collect();
            Node::sphere(x, y, 0.0, radius, radius)
                .refine(Refine::Replace)
                .with(kids)
        }
        TestTree::new(node(0, depth, 100.0, 0.0, 0.0))
    }

    /// A tile the traversal refines past is fetched anyway, at the lowest
    /// priority.
    ///
    /// Without it a zoom-out arrives at a level nothing was ever loaded for:
    /// the descent walked through those tiles and never asked for one, so the
    /// ground they cover is bare until the network answers. The reference
    /// implementation calls this `preloadAncestors` and has it on by default,
    /// for exactly this reason.
    #[test]
    fn refining_past_a_tile_still_asks_for_it() {
        let ts = deep_tileset(3);
        // The frontier is in hand; its ancestry is not. Nothing here is wanted
        // urgently, so anything asked for is asked for on spec.
        let settled = residency_at_depth(&ts, 3);
        let views = [camera_at(120.0)];

        let eager = run_with(
            &ts,
            &settled,
            &views,
            &Config {
                preload_ancestors: true,
                ..Config::default()
            },
            &HashSet::new(),
        );
        let lazy = run_with(
            &ts,
            &settled,
            &views,
            &Config {
                preload_ancestors: false,
                ..Config::default()
            },
            &HashSet::new(),
        );

        let speculative = |out: &TraversalOutput| {
            out.requests
                .iter()
                .filter(|r| r.group == PriorityGroup::Preload)
                .count()
        };
        assert!(speculative(&eager) > 0, "nothing was queued speculatively");
        assert_eq!(
            speculative(&lazy),
            0,
            "the switch must actually switch it off"
        );
        assert!(
            eager.requests.len() > lazy.requests.len(),
            "preloading has to ask for strictly more"
        );
    }

    /// A zoom-out finds coarse ground already asked for, over the whole view.
    ///
    /// The traversal walks the entire visible quadtree, so asking for every
    /// tile it refines past is not the column above the camera — it is one
    /// coarse layer spread across everything in sight, which is exactly what
    /// pulling back lands on. Without it the descent asks for the frontier and
    /// nothing else, and a zoom-out exposes a horizon nothing was fetched for.
    #[test]
    fn a_zoom_out_is_prepared_for_before_it_happens() {
        let ts = deep_tileset(5);
        let settled = residency_at_depth(&ts, 5);
        let views = [camera_at(120.0)];
        let run_it = |preload| {
            run_with(
                &ts,
                &settled,
                &views,
                &Config {
                    preload_ancestors: preload,
                    ..Config::default()
                },
                &HashSet::new(),
            )
        };
        let with = run_it(true);
        let without = run_it(false);

        assert!(
            with.requests.len() > without.requests.len(),
            "preloading asked for nothing extra: {} against {}",
            with.requests.len(),
            without.requests.len()
        );
        assert!(
            with.requests
                .iter()
                .any(|r| r.group == PriorityGroup::Preload),
            "and what it asked for must be speculative, not urgent"
        );
        assert_eq!(
            without
                .requests
                .iter()
                .filter(|r| r.group == PriorityGroup::Preload)
                .count(),
            0,
            "the switch must actually switch it off"
        );
    }

    /// The ancestry of a frontier is bounded by the shape of a quadtree, not by
    /// a guess: each level up holds a quarter as many tiles as the one below,
    /// so the whole ancestry above `n` leaves sums to `(n-1)/3` — strictly
    /// fewer than the frontier itself. That is what makes preloading all of it
    /// affordable, and it is worth pinning, because "speculate over the whole
    /// visible region" sounds unbounded and is not.
    #[test]
    fn preloading_the_ancestry_costs_less_than_the_frontier() {
        let ts = deep_tileset(5);
        let settled = residency_at_depth(&ts, 5);
        let out = run_with(
            &ts,
            &settled,
            &[camera_at(120.0)],
            &Config {
                preload_ancestors: true,
                ..Config::default()
            },
            &HashSet::new(),
        );
        let frontier = out.selected.len();
        let speculative = out
            .requests
            .iter()
            .filter(|r| r.group == PriorityGroup::Preload)
            .count();
        assert!(frontier > 0 && speculative > 0, "nothing to measure");
        assert!(
            speculative < frontier,
            "the ancestry of {frontier} tiles cannot be {speculative} tiles"
        );
    }

    /// Speculation may never outrank the picture. Every preload sorts after
    /// every urgent and normal request, so it can only use fetch slots the
    /// visible frontier is not using.
    #[test]
    fn speculation_never_jumps_the_queue() {
        let ts = deep_tileset(3);
        let out = run_with(
            &ts,
            &ResidentSet::default(),
            &[camera_at(120.0)],
            &Config {
                preload_ancestors: true,
                ..Config::default()
            },
            &HashSet::new(),
        );
        let first_preload = out
            .requests
            .iter()
            .position(|r| r.group == PriorityGroup::Preload);
        let last_wanted = out
            .requests
            .iter()
            .rposition(|r| r.group != PriorityGroup::Preload);
        if let (Some(first), Some(last)) = (first_preload, last_wanted) {
            assert!(
                first > last,
                "a speculative fetch was ordered before a wanted one"
            );
        }
    }

    /// What to fetch first among equals: the tile the eye is pointed at.
    ///
    /// Two tiles the same distance away are not equally urgent — one is in the
    /// middle of the picture and the other at its edge. The reference weights
    /// the distance by how far off-axis the tile is, and without that weighting
    /// a wide view fills in from its edges as readily as from its centre.
    #[test]
    fn requests_come_out_ordered_by_the_heuristic() {
        let ts = mini_tileset();
        let off_centre = ViewState::perspective(
            dvec3(-50.0, -50.0, 120.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 768.0),
            std::f64::consts::FRAC_PI_3,
        );
        let out = run(&ts, &ResidentSet::default(), &[off_centre]);
        assert!(
            out.requests.len() > 1,
            "the near view has to want more than one tile"
        );
        let cheapest = out
            .requests
            .iter()
            .min_by(|a, b| a.priority.total_cmp(&b.priority))
            .expect("a request");
        assert_eq!(
            out.requests[0].tile, cheapest.tile,
            "the first request must be the cheapest by the heuristic"
        );
    }

    /// Drives a session to a fixed point the way the server does, and returns
    /// what it settled on.
    ///
    /// Traverse, "load" some of what was asked for, traverse again with that
    /// pass as `rendered_last`, and stop when a pass asks for nothing — which
    /// is exactly `SceneState::is_complete` (`drive.rs`: `pending == 0`, and
    /// `pending` is the pass's `requests.len()`).
    ///
    /// `per_round` is the network: how many of the wanted tiles land between
    /// two passes. A fast link delivers more per pass than a slow one, and a
    /// loaded farm node less than an idle one. Nothing about the *frame*
    /// changes with it.
    #[allow(clippy::panic, reason = "a fixture that never settles is a bug")]
    fn converge_like_the_server(
        ts: &TestTree,
        views: &[ViewState],
        config: &Config,
        per_round: usize,
    ) -> Vec<TileId> {
        converge_after(ts, views, config, per_round, &HashSet::new())
    }

    /// [`converge_like_the_server`], for a frame that follows one which
    /// settled on `before`, chosen and drawn, and whose tiles were all let
    /// go since. As the server does, every pass of the frame refines against
    /// that one memory; only what is drawn moves from pass to pass.
    #[allow(clippy::panic, reason = "a fixture that never settles is a bug")]
    fn converge_after(
        ts: &TestTree,
        views: &[ViewState],
        config: &Config,
        per_round: usize,
        before: &HashSet<TileId>,
    ) -> Vec<TileId> {
        let mut residency = ResidentSet::default();
        let mut rendered_last = before.clone();
        for _ in 0..2000 {
            let mut out = TraversalOutput::default();
            traverse(
                ts,
                &residency,
                views,
                config,
                0,
                &rendered_last,
                before,
                &mut out,
            );
            if out.requests.is_empty() {
                return ids(&out.selected);
            }
            rendered_last = out.selected.iter().map(|(t, _)| *t).collect();
            for req in out.requests.iter().take(per_round) {
                residency.insert(req.tile);
            }
        }
        panic!("the session never reached a fixed point");
    }

    /// **A tile standing in for its children does not turn sticky.**
    ///
    /// A REPLACE whose children are still loading is drawn in their place, so
    /// that the ground is never bare. Its error here sits inside the refine
    /// deadband — above τ, under τ·(1 + h). When the deadband remembered what
    /// was *drawn*, a pass that ran while the children were on their way drew
    /// the parent, the next pass found it "drawn here last time", raised its
    /// threshold, and the frame settled on the parent; a link that delivered
    /// all five tiles at once never drew it, and the frame settled on the
    /// children. Two frames from one camera, decided by the network: a parent
    /// at level 17 against its four children at 18, in real bakes, run to
    /// run. The deadband remembers what the previous frame *chose*.
    #[test]
    fn a_frame_settles_alike_whether_a_parent_stood_in_or_not() {
        let ts = mini_tileset();
        let root = ts.root();
        let mut children = ts.tile(root).children.clone();
        children.sort_unstable();
        let config = Config::default();
        let tau = config.maximum_screen_space_error;
        let inside = tau * (1.0 + config.refine_hysteresis / 2.0);
        let sse_at = |d: f64| camera_at(d).screen_space_error(ts.tile(root).geometric_error, d);
        let (mut lo, mut hi) = (1.0_f64, 100_000.0_f64);
        for _ in 0..200 {
            let mid = 0.5 * (lo + hi);
            if sse_at(mid) > inside {
                lo = mid
            } else {
                hi = mid
            }
        }
        let views = [camera_at(0.5 * (lo + hi))];
        // The frame before chose the children, drew them, and let them go.
        let before: HashSet<TileId> = children.iter().copied().collect();

        let one_at_a_time = converge_after(&ts, &views, &config, 1, &before);
        let all_at_once = converge_after(&ts, &views, &config, usize::MAX, &before);
        assert_eq!(
            one_at_a_time, all_at_once,
            "the frame depends on how fast its tiles arrived"
        );
        let mut settled = all_at_once;
        settled.sort_unstable();
        assert_eq!(
            settled, children,
            "the children were chosen the frame before: within the deadband \
             they stay chosen"
        );
    }

    /// **The same frame must select the same ground however fast the tiles
    /// arrive.**
    ///
    /// This is the contract `docs/15` rests on — a frame is a function of
    /// (stage, time), which is what lets a farm split one shot across sixteen
    /// processes and expect one film back. It was false. Measured on 2026-09-08
    /// over six runs of one frame on one pod, same binary, same warm cache:
    /// five selected 106 tiles, one selected 7, and every one of them reported
    /// a clean convergence — no gaps, no errors, nothing downstream able to
    /// tell them apart.
    ///
    /// The cause is `loading_descendant_limit`, a few lines above. A hold
    /// waiting on more than N not-yet-drawable descendants cancels its whole
    /// subtree's requests and asks for one coarse ancestor instead. `waiting`
    /// counts what has not arrived *yet*, so the decision is a function of the
    /// network — and cancelling those requests can drop `requests.len()` to
    /// zero, ending the frame on the coarse answer. Both outcomes are
    /// self-consistent, which is why nothing caught it.
    ///
    /// Here it costs a factor of sixty: four tiles per round settles on 960,
    /// sixteen per round settles on 16, from one tileset and one camera.
    ///
    /// That trade is right for a viewer and wrong for a render, which is why
    /// `exact_traversal` turns it off with the other interactive kindnesses.
    #[test]
    fn the_same_frame_selects_the_same_ground_however_fast_tiles_arrive() {
        let ts = deep_tileset(5);
        let views = [camera_at(120.0)];

        // The render's settings: a bulk frame has no "while", so it never
        // trades sharpness for speed and never lets the network choose.
        let exact = Config {
            loading_descendant_limit: u32::MAX,
            ..Config::default()
        };
        let slow = converge_like_the_server(&ts, &views, &exact, 4);
        let fast = converge_like_the_server(&ts, &views, &exact, 16);
        assert_eq!(
            crate::determinism::digest(slow.iter().map(|t| t.0)),
            crate::determinism::digest(fast.iter().map(|t| t.0)),
            "the network chose the ground: {} tiles at four per round against \
             {} at sixteen",
            slow.len(),
            fast.len(),
        );

        // And the fixture has to actually exercise the trade, or the assertion
        // above is about nothing: with the interactive limit the two rates must
        // still disagree. If this ever stops holding, the test has gone quiet
        // rather than green.
        let interactive = Config {
            loading_descendant_limit: 20,
            ..Config::default()
        };
        let slow_i = converge_like_the_server(&ts, &views, &interactive, 4);
        let fast_i = converge_like_the_server(&ts, &views, &interactive, 16);
        assert_ne!(
            crate::determinism::digest(slow_i.iter().map(|t| t.0)),
            crate::determinism::digest(fast_i.iter().map(|t| t.0)),
            "the interactive limit no longer makes arrival rate matter — this \
             test can no longer tell whether the render's setting does anything"
        );
    }

    /// Two passes are the same pass: same tiles drawn in the same order with
    /// the same errors, same requests in the same order, same holds, same
    /// counts.
    fn assert_same_pass(kept: &TraversalOutput, fresh: &TraversalOutput, at: &str) {
        assert_eq!(kept.selected, fresh.selected, "{at}: selection");
        assert_eq!(kept.requests, fresh.requests, "{at}: requests");
        assert_eq!(kept.awaiting, fresh.awaiting, "{at}: awaiting");
        assert_eq!(kept.stats, fresh.stats, "{at}: stats");
    }

    /// **A distance kept from the last pass selects exactly what a fresh
    /// descent selects.**
    ///
    /// The session's loop, both ways at once: a camera that stands still for
    /// a dozen arrivals, then moves, five times over. Every pass is run twice
    /// — once from scratch ([`traverse`], the reference) and once with the
    /// session's [`NearestContent`] — and the two must agree to the bit, from
    /// the first pass to convergence. Tiles land four at a time, so the
    /// residency and the previous selection both change under a still camera,
    /// which is what the memo must not be fooled by.
    ///
    /// And the memo must actually be used: one descent per camera, not one
    /// per pass. The cameras are far enough apart that their distances
    /// differ, so a memo that ignored the camera would hand the wrong one to
    /// the next pass and the comparison would catch it.
    #[test]
    fn a_kept_distance_selects_what_a_fresh_descent_selects() {
        let ts = deep_tileset(5);
        let config = Config {
            uniform_detail: true,
            ..Config::default()
        };
        let tilted = ViewState::perspective(
            dvec3(40.0, -30.0, 90.0),
            dvec3(-0.3, 0.2, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 768.0),
            std::f64::consts::FRAC_PI_3,
        );
        let cameras = [
            camera_at(120.0),
            camera_at(300.0),
            tilted,
            camera_at(60.0),
            camera_at(120.0),
        ];
        let distances: Vec<u64> = cameras
            .iter()
            .map(|v| nearest_content_distance(&ts, std::slice::from_ref(v)).to_bits())
            .collect();
        assert!(
            distances.windows(2).all(|w| w[0] != w[1]),
            "two cameras in a row share a distance, so a memo blind to the \
             camera would pass this test"
        );

        let mut near = NearestContent::default();
        let mut residency = ResidentSet::default();
        let mut rendered_last: HashSet<TileId> = HashSet::new();
        let mut passes = 0;
        for (c, view) in cameras.iter().enumerate() {
            let views = std::slice::from_ref(view);
            for round in 0..12 {
                let mut fresh = TraversalOutput::default();
                traverse(
                    &ts,
                    &residency,
                    views,
                    &config,
                    0,
                    &rendered_last,
                    &rendered_last,
                    &mut fresh,
                );
                let mut kept = TraversalOutput::default();
                traverse_with(
                    &ts,
                    &residency,
                    views,
                    &config,
                    0,
                    &rendered_last,
                    &rendered_last,
                    &mut near,
                    &mut kept,
                );
                assert_same_pass(&kept, &fresh, &format!("camera {c}, pass {round}"));
                passes += 1;
                rendered_last = fresh.selected.iter().map(|(t, _)| *t).collect();
                for req in fresh.requests.iter().take(4) {
                    residency.insert(req.tile);
                }
            }
        }
        assert_eq!(
            near.descents(),
            cameras.len() as u64,
            "{passes} passes: the memo should descend once per camera"
        );
    }

    /// **A graft under a still camera is a new tree, and is priced afresh.**
    ///
    /// The one edit a 3D Tiles arena takes. Here it lands right under the
    /// line of sight and carries content deeper than anything before it, so
    /// the nearest-content distance moves from 70 to 115 — and with it the
    /// decision on the grafted root, whose error sits between the two
    /// prices. The camera has not moved; only [`TileTree::revision`] says the
    /// kept distance is stale.
    #[test]
    fn a_graft_under_a_still_camera_is_priced_afresh() {
        let mut ts = TestTree::new(
            Node::sphere(0.0, 0.0, 0.0, 100.0, 100.0)
                .refine(Refine::Replace)
                .with(vec![
                    Node::sphere(0.0, 0.0, 0.0, 50.0, 20.0).refine(Refine::Replace)
                ]),
        );
        let host = ts.tile(ts.root()).children[0];
        let views = [camera_at(120.0)];
        let config = Config {
            uniform_detail: true,
            ..Config::default()
        };
        let residency = ResidentSet::default();
        let nothing = HashSet::new();
        let mut near = NearestContent::default();

        let mut before = TraversalOutput::default();
        traverse_with(
            &ts,
            &residency,
            &views,
            &config,
            0,
            &nothing,
            &nothing,
            &mut near,
            &mut before,
        );
        let priced_before = nearest_content_distance(&ts, &views);

        ts.graft(
            host,
            Node::sphere(0.0, 0.0, 0.0, 10.0, 2.0)
                .refine(Refine::Replace)
                .with(vec![Node::sphere(0.0, 0.0, 0.0, 5.0, 0.0)]),
        );
        assert_ne!(
            nearest_content_distance(&ts, &views).to_bits(),
            priced_before.to_bits(),
            "the graft did not move the distance, so this test proves nothing"
        );

        let mut fresh = TraversalOutput::default();
        traverse(
            &ts, &residency, &views, &config, 0, &nothing, &nothing, &mut fresh,
        );
        let mut kept = TraversalOutput::default();
        traverse_with(
            &ts, &residency, &views, &config, 0, &nothing, &nothing, &mut near, &mut kept,
        );
        assert_same_pass(&kept, &fresh, "after the graft");
        assert_eq!(near.descents(), 2, "the graft must cost a descent");
    }

    /// A tree that cannot vouch for its shape pays for the descent on every
    /// pass, as every tree did before the memo.
    #[test]
    fn a_tree_without_a_revision_descends_every_pass() {
        struct Unsure(TestTree);
        impl crate::source::TileTree for Unsure {
            fn roots(&self) -> Vec<TileId> {
                self.0.roots()
            }
            fn children(&self, id: TileId) -> Vec<TileId> {
                self.0.children(id)
            }
            fn properties(&self, id: TileId) -> crate::source::TileProperties {
                self.0.properties(id)
            }
        }
        let tree = Unsure(deep_tileset(3));
        assert_eq!(tree.revision(), None);
        let views = [camera_at(120.0)];
        let config = Config {
            uniform_detail: true,
            ..Config::default()
        };
        let mut near = NearestContent::default();
        for _ in 0..3 {
            let mut out = TraversalOutput::default();
            traverse_with(
                &tree,
                &ResidentSet::default(),
                &views,
                &config,
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut near,
                &mut out,
            );
        }
        assert_eq!(near.descents(), 3);
    }

    /// A held REPLACE with nothing of its own on screen must stop asking for its
    /// whole subtree and ask for itself instead.
    ///
    /// Measured in the viewer before this existed: zooming to seven kilometres
    /// put 1156 requests in flight against 117 tiles actually selected. Sixty-four
    /// fetches at a time, each terrain tile awaiting its own imagery mosaic, is
    /// about seven seconds — and the ground stays black for all of it, because
    /// nothing in the subtree covers it until the last of it lands. One coarse
    /// tile covers the same ground in one round trip.
    #[test]
    fn a_hold_stops_asking_for_a_subtree_it_cannot_get_soon() {
        let ts = deep_tileset(5);
        let nothing = ResidentSet::default();
        let views = [camera_at(120.0)];
        let config = Config {
            loading_descendant_limit: 20,
            ..Config::default()
        };

        // Nothing drawn last frame: the ground is black, so coarse-first wins.
        let cold = run_with(&ts, &nothing, &views, &config, &HashSet::new());
        assert!(
            cold.stats.deferred_subtrees > 0,
            "no subtree was ever cut loose"
        );

        // With the limit raised past the whole tree, the same pass asks for
        // everything — which is what the viewer was doing.
        let greedy_config = Config {
            loading_descendant_limit: u32::MAX,
            ..config.clone()
        };
        let greedy = run_with(&ts, &nothing, &views, &greedy_config, &HashSet::new());
        assert_eq!(greedy.stats.deferred_subtrees, 0);
        assert!(
            cold.requests.len() * 4 < greedy.requests.len(),
            "cutting the subtree loose barely helped: {} requests against {}",
            cold.requests.len(),
            greedy.requests.len()
        );
    }

    fn camera_at(distance: f64) -> ViewState {
        ViewState::perspective(
            dvec3(0.0, 0.0, distance),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 768.0),
            std::f64::consts::FRAC_PI_3,
        )
    }

    /// **A sibling on screen must not leave its neighbour's ground bare.**
    ///
    /// The minimal shape of a bug that was on screen for days. Four children
    /// under a REPLACE parent; three are resident and were drawn last frame,
    /// the fourth is still loading. The hold-until-ready branch asked "is *any*
    /// descendant on screen", answered yes, kept the three — and selected
    /// nothing at all for the fourth, while the parent sat resident and able to
    /// stand in for it.
    ///
    /// The assertion is coverage, not a tile count: either the fourth child is
    /// selected, or the parent is. Anything else is a quarter of that ground
    /// drawn by nothing, which reaches a person as a square of background.
    #[test]
    fn a_child_still_loading_is_covered_even_when_its_siblings_are_drawn() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();

        // Everything resident except the last child, and the three that are
        // resident were on screen at the previous pass.
        let mut residency = ResidentSet::default();
        residency.insert(root);
        for child in &children[..3] {
            residency.insert(*child);
        }
        let rendered_last: HashSet<TileId> = children[..3].iter().copied().collect();

        // Close enough that the root's screen-space error demands refinement,
        // so the traversal really does descend and really does have to decide.
        let out = run_with(
            &ts,
            &residency,
            &[camera_at(120.0)],
            &Config::default(),
            &rendered_last,
        );
        let selected: HashSet<TileId> = out.selected.iter().map(|(t, _)| *t).collect();

        assert!(
            selected.contains(&children[3]) || selected.contains(&root),
            "the child still loading was not selected and neither was the parent \
             that could stand in for it — its ground is drawn by nothing \
             (selected: {selected:?})"
        );
    }

    /// La bande morte, éprouvée là où elle sert : une caméra placée pour que
    /// l'erreur de la racine tombe pile sur le seuil.
    ///
    /// Sans mémoire, `sse > τ` bascule au moindre frémissement — la tuile se
    /// coupe une frame, se recolle la suivante, et comme deux niveaux portent
    /// deux mosaïques différentes, le sol change de couleur à chaque image. Vu
    /// sur la Méditerranée le 19 septembre 2026 : un escalier de tuiles le long
    /// de la côte, chacune d'un bleu légèrement différent, clignotant.
    ///
    /// Ce que le test épingle, c'est la STABILITÉ, pas un compte : à erreur
    /// égale, la décision doit dépendre de ce qui était dessiné avant, et
    /// s'y tenir.
    #[test]
    fn a_tile_sitting_on_the_threshold_does_not_flip_flop() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();
        let mut residency = ResidentSet::default();
        residency.insert(root);
        for child in &children {
            residency.insert(*child);
        }

        // La distance qui met l'erreur de la racine exactement au seuil : on la
        // cherche, plutôt que de la coder en dur, pour que le test survive à un
        // changement de géométrie du jeu d'essai.
        let config = Config::default();
        let tau = config.maximum_screen_space_error;
        let sse_at = |d: f64| {
            let v = camera_at(d);
            v.screen_space_error(ts.tile(root).geometric_error, d)
        };
        let (mut lo, mut hi) = (1.0_f64, 100_000.0_f64);
        for _ in 0..200 {
            let mid = 0.5 * (lo + hi);
            if sse_at(mid) > tau {
                lo = mid
            } else {
                hi = mid
            }
        }
        let on_threshold = 0.5 * (lo + hi);

        // Dessinée à ce niveau la frame d'avant : elle doit y rester.
        let was_drawn: HashSet<TileId> = std::iter::once(root).collect();
        let kept = run_with(
            &ts,
            &residency,
            &[camera_at(on_threshold)],
            &config,
            &was_drawn,
        );
        assert!(
            ids(&kept.selected).contains(&root),
            "une tuile déjà dessinée à ce niveau s'est coupée sur un seuil frôlé"
        );

        // Déjà coupée la frame d'avant : elle doit le rester.
        let was_split: HashSet<TileId> = children.iter().copied().collect();
        let split = run_with(
            &ts,
            &residency,
            &[camera_at(on_threshold)],
            &config,
            &was_split,
        );
        assert!(
            !ids(&split.selected).contains(&root),
            "une tuile déjà coupée s'est recollée sur le même seuil frôlé"
        );
    }

    /// Et la bande morte se débranche : à zéro, c'est la comparaison nue, donc
    /// la même décision des deux côtés. C'est la preuve que le test précédent
    /// mesure bien l'hystérésis et non un artefact du jeu d'essai.
    #[test]
    fn without_the_deadband_the_two_histories_agree() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();
        let mut residency = ResidentSet::default();
        residency.insert(root);
        for child in &children {
            residency.insert(*child);
        }
        let config = Config {
            refine_hysteresis: 0.0,
            ..Config::default()
        };
        let tau = config.maximum_screen_space_error;
        let sse_at = |d: f64| camera_at(d).screen_space_error(ts.tile(root).geometric_error, d);
        let (mut lo, mut hi) = (1.0_f64, 100_000.0_f64);
        for _ in 0..200 {
            let mid = 0.5 * (lo + hi);
            if sse_at(mid) > tau {
                lo = mid
            } else {
                hi = mid
            }
        }
        let d = 0.5 * (lo + hi);
        let a = run_with(
            &ts,
            &residency,
            &[camera_at(d)],
            &config,
            &std::iter::once(root).collect(),
        );
        let b = run_with(
            &ts,
            &residency,
            &[camera_at(d)],
            &config,
            &children.iter().copied().collect(),
        );
        assert_eq!(
            ids(&a.selected).contains(&root),
            ids(&b.selected).contains(&root),
            "sans bande morte, l'histoire ne devrait rien changer"
        );
    }

    fn run(ts: &TestTree, residency: &ResidentSet, views: &[ViewState]) -> TraversalOutput {
        run_with(ts, residency, views, &Config::default(), &HashSet::new())
    }

    /// A pass with an explicit config and an explicit "what was drawn last
    /// time" — the two inputs the descendant limit reads. What was drawn is
    /// taken for what was chosen too, as it is in a previous frame that had
    /// settled.
    fn run_with(
        ts: &TestTree,
        residency: &dyn Residency,
        views: &[ViewState],
        config: &Config,
        rendered_last: &HashSet<TileId>,
    ) -> TraversalOutput {
        let mut out = TraversalOutput::default();
        traverse(
            ts,
            residency,
            views,
            config,
            0,
            rendered_last,
            rendered_last,
            &mut out,
        );
        out
    }

    fn ids(sel: &[(TileId, f64)]) -> Vec<TileId> {
        sel.iter().map(|(t, _)| *t).collect()
    }

    /// A detail area refines the ground it holds to its stated error at any
    /// distance, and nothing else; past its bound it declines, and says so.
    /// Seen on a film of a summit station: from three kilometres the
    /// screen-space error chose tiles of metres between vertices over walls
    /// the source held sharp.
    #[test]
    fn a_detail_area_refines_its_ground_whatever_the_distance_within_its_bound() {
        // Far away, refined twice: a tile of error 20, four of error 10,
        // each over two leaves.
        let deep = |x: f64| {
            Node::sphere(x, 0.0, 0.0, 30.0, 20.0)
                .refine(Refine::Replace)
                .with(
                    (0..4)
                        .map(|_| {
                            Node::sphere(x, 0.0, 0.0, 10.0, 10.0).with(vec![
                                Node::sphere(x, 0.0, 0.0, 5.0, 0.0),
                                Node::sphere(x, 0.0, 0.0, 5.0, 0.0),
                            ])
                        })
                        .collect(),
                )
        };
        let ts = TestTree::new(
            Node::sphere(2000.0, 0.0, 0.0, 5000.0, 200.0)
                .refine(Refine::Replace)
                .empty()
                .with(vec![deep(0.0), deep(4000.0)]),
        );
        let leaves = |branch: usize| -> Vec<TileId> {
            let b = ts.tile(ts.root()).children[branch];
            ts.tile(b)
                .children
                .iter()
                .flat_map(|c| ts.tile(*c).children.clone())
                .collect()
        };
        let middles = |branch: usize| {
            ts.tile(ts.tile(ts.root()).children[branch])
                .children
                .clone()
        };
        let view = ViewState::perspective(
            dvec3(0.0, 0.0, 300.0),
            dvec3(0.8, 0.0, -0.6),
            dvec3(0.0, 0.0, 1.0),
            dvec2(1000.0, 1000.0),
            100f64.to_radians(),
        );
        let (residency, last) = (ResidentSet::default(), HashSet::new());
        let pass = |config: &Config| run_with(&ts, &residency, &[view], config, &last);
        let wants = |out: &TraversalOutput| -> HashSet<TileId> {
            out.requests.iter().map(|r| r.tile).collect()
        };
        let area = |error_m: f64, max_tiles: u32| DetailArea {
            centre: dvec3(4000.0, 0.0, 0.0),
            radius_m: 50.0,
            error_m,
            max_tiles,
        };

        let plain = pass(&Config::default());
        assert!(
            middles(1).iter().all(|t| !wants(&plain).contains(t)),
            "far ground holds at its coarse level without an area"
        );

        let finest = pass(&Config {
            detail_areas: vec![area(0.0, 1000)],
            ..Config::default()
        });
        assert!(
            leaves(1).iter().all(|t| wants(&finest).contains(t)),
            "an area of error 0 refines its ground to the finest the tree holds"
        );
        let near: Vec<TileId> = middles(0).into_iter().chain(leaves(0)).collect();
        assert_eq!(
            near.iter()
                .map(|t| wants(&finest).contains(t))
                .collect::<Vec<_>>(),
            near.iter()
                .map(|t| wants(&plain).contains(t))
                .collect::<Vec<_>>(),
            "ground outside the area is priced as before"
        );
        assert_eq!(finest.detail_added, vec![3 + 4]);
        assert_eq!(finest.detail_declined, 0);

        let finer = pass(&Config {
            detail_areas: vec![area(10.0, 1000)],
            ..Config::default()
        });
        assert!(
            middles(1).iter().all(|t| wants(&finer).contains(t))
                && leaves(1).iter().all(|t| !wants(&finer).contains(t)),
            "an area of error 10 stops at the tiles of error 10"
        );

        let bounded = pass(&Config {
            detail_areas: vec![area(0.0, 3)],
            ..Config::default()
        });
        assert!(
            middles(1).iter().all(|t| wants(&bounded).contains(t))
                && leaves(1).iter().all(|t| !wants(&bounded).contains(t)),
            "past its bound an area refines no further"
        );
        assert_eq!(bounded.detail_added, vec![3]);
        assert_eq!(bounded.detail_declined, 4);
    }

    /// A configuration without detail areas prints what it printed before
    /// they existed: a bake names its scene after this text.
    #[test]
    fn a_configuration_without_detail_areas_prints_as_before() {
        let printed = format!("{:?}", Config::default());
        assert_eq!(
            printed,
            "Config { maximum_screen_space_error: 16.0, forbid_holes: true, \
             uniform_detail: false, uniform_detail_radius: 8.0, refine_hysteresis: 0.15, \
             cull: true, horizon_culling: true, loading_descendant_limit: 20, \
             preload_ancestors: true, preload_siblings: false, max_visits: 250000 }"
        );
        let with = Config {
            detail_areas: vec![DetailArea::around(
                0.1418, 42.9366, 2935.0, 250.0, 0.0, 4096,
            )],
            ..Config::default()
        };
        assert!(format!("{with:?}").contains("detail_areas: [DetailArea {"));
    }

    /// The uniform-detail decree: with the flag on, a branch thousands of
    /// units away refines exactly as deep as the one under the camera. With
    /// it off (the default), the far branch holds at its coarse level — the
    /// interactive contract, unchanged.
    #[test]
    fn uniform_detail_refines_the_far_branch_like_the_near_one() {
        let branch = |x: f64| {
            Node::sphere(x, 0.0, 0.0, 30.0, 20.0)
                .refine(Refine::Replace)
                .with(vec![Node::sphere(x, 0.0, 0.0, 10.0, 0.0)])
        };
        let ts = TestTree::new(
            Node::sphere(2000.0, 0.0, 0.0, 5000.0, 200.0)
                .refine(Refine::Replace)
                .empty()
                .with(vec![branch(0.0), branch(4000.0)]),
        );

        let near_leaf = ts.tile(ts.tile(ts.root()).children[0]).children[0];
        let far_leaf = ts.tile(ts.tile(ts.root()).children[1]).children[0];

        // Above the near branch, tilted so BOTH branches are inside the
        // frustum — a culled branch never reaches the SSE decision at all,
        // which is correct and not what this test is about.
        let view = ViewState::perspective(
            dvec3(0.0, 0.0, 300.0),
            dvec3(0.8, 0.0, -0.6),
            dvec3(0.0, 0.0, 1.0),
            dvec2(1000.0, 1000.0),
            100f64.to_radians(),
        );
        let residency = ResidentSet::default();
        let last = HashSet::new();

        let wants = |config: &Config| -> Vec<TileId> {
            let out = run_with(&ts, &residency, &[view], config, &last);
            out.requests.iter().map(|r| r.tile).collect()
        };

        let default_wants = wants(&Config::default());
        assert!(
            default_wants.contains(&near_leaf),
            "near refines by default"
        );
        assert!(
            !default_wants.contains(&far_leaf),
            "the far branch holds coarse by default"
        );

        let mut uniform = Config {
            uniform_detail: true,
            uniform_detail_radius: f64::INFINITY,
            ..Config::default()
        };
        let uniform_wants = wants(&uniform);
        assert!(uniform_wants.contains(&near_leaf));
        assert!(
            uniform_wants.contains(&far_leaf),
            "unbounded uniform detail refines the far branch like the near one"
        );

        // Threshold precision: with a radius that reaches the far branch it
        // refines; with one that stops short, it holds — the disc is the
        // whole point (pricing the horizon at the near level was measured to
        // fetch for minutes on one frame).
        uniform.uniform_detail_radius = 20.0;
        assert!(
            wants(&uniform).contains(&far_leaf),
            "a radius that covers the far branch refines it"
        );
        uniform.uniform_detail_radius = 2.0;
        assert!(
            !wants(&uniform).contains(&far_leaf),
            "past the threshold, concentric degradation resumes"
        );
    }

    /// The distance the decree prices everything at is the one to the finest
    /// existing content under the camera — the greedy descent must reach the
    /// leaf, not stop at the first content it meets.
    #[test]
    fn nearest_content_distance_descends_to_the_finest_leaf() {
        let ts = mini_tileset();
        // 200 above a leaf (radius 30): the root sphere (radius 100) contains
        // the camera vertically? No — camera at z=200 is outside both. The
        // root surface is 100 away, the leaf under the corner is farther from
        // this off-corner camera than the root surface — so a descent that
        // stopped at the root would report the ROOT's distance. The decree
        // wants the LEAF's.
        let view = ViewState::perspective(
            dvec3(-50.0, -50.0, 200.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1000.0, 1000.0),
            60f64.to_radians(),
        );
        let d = nearest_content_distance(&ts, &[view]);
        // Leaf "a" is centred at (-50,-50,0) with radius 30: 170 exactly.
        assert!((d - 170.0).abs() < 1.0, "got {d}");
    }

    /// A camera inside the nearest leaf's sphere means "as fine as the source
    /// goes", not a division by nothing.
    /// `d_near` doit être continue : une distance ne saute pas.
    ///
    /// C'est une distance d'un point à un ensemble, donc 1-lipschitzienne — le
    /// point bouge de δ, la distance varie d'au plus δ. La descente gloutonne
    /// casse cette propriété, et c'est ce qui effondre la sélection.
    ///
    /// **Mesuré sur un vrai plan**, le tour des Pyrénées à 50 km, 20 septembre
    /// 2026 : 317 mètres de déplacement de caméra entre deux frames font
    /// passer `d_near` de 41,0 à 133,9 km. Le disque uniforme tarifant toutes
    /// les erreurs écran à cette distance, la passe perd 1,7 niveau d'un coup
    /// et la sélection tombe de 270 tuiles à 26 — 52 frames sur 2880, toutes à
    /// la couture de la boucle au-dessus de l'Atlantique.
    ///
    /// La cause est au sommet de la descente. La caméra est *à l'intérieur*
    /// des volumes des premiers niveaux, donc toutes les distances candidates
    /// sont sous-métriques : `min_by` compare du bruit. Les barreaux relevés
    /// disent `0, 0, 0` puis divergent à `61806` contre `13820`.
    ///
    /// Ici la même configuration, en petit : deux sphères que la caméra frôle
    /// à quelques centimètres près, et dont les distances se croisent quand
    /// elle avance d'un mètre. Chacune mène à un contenu très différemment
    /// éloigné.
    #[test]
    fn nearest_content_distance_does_not_jump_when_the_camera_barely_moves() {
        // Deux branches que la caméra frôle : à x = 0 la gauche est la plus
        // proche d'un cheveu, à x = 2 c'est la droite. Sous la gauche, du
        // contenu tout près ; sous la droite, du contenu très loin.
        // La forme que produit vraiment un arbre de terrain : des OBB issues
        // de **régions lat/lon**, avec du contenu à *tous* les niveaux — voir
        // `TerrainTree::properties`, qui appelle `region_to_obb` sur
        // `[ouest, sud, est, nord, min_h, max_h]`.
        //
        // C'est cette forme qui produit le défaut, et aucune scène cartésienne
        // ne l'imite : pour une région large, l'OBB qui borne la calotte est
        // grasse et **contient** une caméra à 50 km — donc `distance_to_point`
        // rend zéro. Elle ne se resserre qu'en bas. En volant, la caméra sort
        // du volume d'un frère puis de l'autre, et le départage bascule entre
        // des distances qui frôlent zéro.
        //
        // Subdivision en longitude seulement : le basculement se joue entre
        // frères, et deux dimensions ne prouveraient rien de plus pour quatre
        // fois plus de JSON.
        fn node(west: f64, east: f64, depth: u32) -> Node {
            let region = [west, 0.60, east, 0.90, -1000.0, 9000.0];
            let error = 4000.0 / f64::from(1 << depth);
            if depth == 5 {
                return Node::region(region, 0.0);
            }
            let middle = 0.5 * (west + east);
            Node::region(region, error)
                .refine(Refine::Replace)
                .with(vec![
                    node(west, middle, depth + 1),
                    node(middle, east, depth + 1),
                ])
        }
        let ts = TestTree::new(node(-0.80, 0.20, 0));

        let look = |lon: f64| {
            let g = |height| {
                crate::geo::geodetic_to_ecef(crate::geo::Geodetic {
                    lon,
                    lat: 0.74,
                    height,
                })
            };
            let (eye, ground) = (g(50_000.0), g(0.0));
            ViewState::perspective(
                eye,
                (ground - eye).normalize(),
                dvec3(0.0, 0.0, 1.0),
                dvec2(3840.0, 2880.0),
                45f64.to_radians(),
            )
        };

        // Dix microradians de longitude, soit environ 47 m au sol à cette
        // latitude — l'ordre de grandeur d'une frame du vrai plan (317 m).
        let step = 1.0e-5;
        let ground_step = 47.0;
        let mut previous = nearest_content_distance(&ts, &[look(-0.31)]);
        let mut worst = (0.0f64, 0.0f64, 0.0f64);
        for i in 1..=2000 {
            let x = -0.31 + f64::from(i) * step;
            let d = nearest_content_distance(&ts, &[look(x)]);
            if (d - previous).abs() > (worst.2 - worst.1).abs() {
                worst = (x, previous, d);
            }
            previous = d;
        }
        let (x, before, after) = worst;
        // Une marge d'un mètre absorbe l'écrêtage et l'arithmétique flottante ;
        // ce qu'on refuse, c'est le saut de plusieurs ordres de grandeur.
        assert!(
            (after - before).abs() <= ground_step + 1.0,
            "à lon = {x:.5} rad la caméra avance de {ground_step} m et d_near passe de \
             {before} à {after} : une distance ne saute pas, et ce saut divise \
             toutes les erreurs écran de la passe d'un coup"
        );
    }

    #[test]
    fn nearest_content_distance_clamps_at_contact() {
        let ts = mini_tileset();
        let view = ViewState::perspective(
            dvec3(-50.0, -50.0, 5.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1000.0, 1000.0),
            60f64.to_radians(),
        );
        assert_eq!(nearest_content_distance(&ts, &[view]), 1.0);
    }

    /// Uniform detail refines what is VISIBLE to one level; it must not
    /// resurrect what the frustum culled. A tile behind the camera stays out,
    /// flag or no flag.
    #[test]
    fn uniform_detail_does_not_override_culling() {
        let ts = mini_tileset();
        // At a leaf's altitude, looking straight down at corner "a": the
        // other three corners are outside even the widened frustum.
        let view = ViewState::perspective(
            dvec3(-50.0, -50.0, 60.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1000.0, 1000.0),
            40f64.to_radians(),
        );
        let residency = ResidentSet::default();
        let last = HashSet::new();
        let uniform = Config {
            uniform_detail: true,
            ..Config::default()
        };
        let out = run_with(&ts, &residency, &[view], &uniform, &last);
        assert!(out.stats.culled > 0, "the far corners are culled");
    }

    #[test]
    fn far_camera_selects_root_only() {
        let ts = mini_tileset();
        let mut residency = ResidentSet::default();
        residency.insert(ts.root());
        let out = run(&ts, &residency, &[camera_at(1.0e6)]);
        assert_eq!(ids(&out.selected), vec![ts.root()]);
        assert!(out.requests.is_empty());
    }

    #[test]
    fn near_camera_requests_children_ordered_by_distance() {
        let ts = mini_tileset();
        let out = run(&ts, &ResidentSet::default(), &[camera_at(150.0)]);
        // Nothing resident: hold keeps the screen empty but all four leaves
        // are urgently requested, nearest first (all equidistant here, so
        // tie-broken by id) plus the root as the stand-in.
        assert!(out.selected.is_empty());
        assert_eq!(out.requests.len(), 5);
        // The root is reached twice — speculatively on the way down, then
        // urgently because the hold needs it now. The urgent ask must win, or
        // the tile the picture is waiting on queues behind every guess.
        assert!(
            out.requests
                .iter()
                .all(|r| r.group == PriorityGroup::Urgent),
            "a wanted tile was left at speculative priority: {:?}",
            out.requests
                .iter()
                .filter(|r| r.group != PriorityGroup::Urgent)
                .collect::<Vec<_>>()
        );
        let mut sorted = out.requests.clone();
        sorted.sort_by(|a, b| a.priority.total_cmp(&b.priority).then(a.tile.cmp(&b.tile)));
        assert_eq!(
            out.requests, sorted,
            "requests must come out priority-sorted"
        );
    }

    #[test]
    fn replace_holds_parent_until_all_children_resident() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();

        // Parent resident, children missing → parent shown, children urgent.
        let mut residency = ResidentSet::default();
        residency.insert(root);
        let out = run(&ts, &residency, &[camera_at(150.0)]);
        assert_eq!(ids(&out.selected), vec![root]);
        assert_eq!(out.requests.len(), 4);

        // Two children arrive: still the parent (no holes, no overlap).
        residency.insert(children[0]);
        residency.insert(children[1]);
        let out = run(&ts, &residency, &[camera_at(150.0)]);
        assert_eq!(ids(&out.selected), vec![root]);
        assert_eq!(out.requests.len(), 2, "only the missing two re-requested");

        // All four arrive: children replace the parent, never both.
        residency.insert(children[2]);
        residency.insert(children[3]);
        let out = run(&ts, &residency, &[camera_at(150.0)]);
        let sel = ids(&out.selected);
        assert_eq!(sel.len(), 4);
        assert!(!sel.contains(&root), "parent and children never coexist");
        assert!(out.requests.is_empty());
    }

    /// **The interactive globe's traversal does not hold a refinement**
    /// (#330): two of four children resident, the parent resident too, the
    /// traversal selects the two and asks for the other two, and does not
    /// fall back to the parent. The stand-in for the missing two is the
    /// budget's, tile by tile (`select_tile`). Red with `forbid_holes` on in
    /// [`Config::interactive_globe`]: the parent alone.
    #[test]
    fn the_interactive_globe_selects_ready_children_without_holding() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();
        let mut residency = ResidentSet::default();
        residency.insert(root);
        residency.insert(children[0]);
        residency.insert(children[1]);

        let out = run_with(
            &ts,
            &residency,
            &[camera_at(150.0)],
            &Config::interactive_globe(),
            &HashSet::new(),
        );
        let mut sel = ids(&out.selected);
        sel.sort();
        let mut ready = vec![children[0], children[1]];
        ready.sort();
        assert_eq!(sel, ready, "the ready children, not the parent");
        let mut asked: Vec<TileId> = out.requests.iter().map(|r| r.tile).collect();
        asked.sort();
        let mut missing = vec![children[2], children[3]];
        missing.sort();
        assert_eq!(asked, missing, "the missing children are still asked for");
        assert!(
            out.awaiting.is_empty(),
            "nothing is held: {:?}",
            out.awaiting
        );
    }

    /// **The hold is the instance's configuration, not a property of the
    /// globe**: the default configuration (the recorder's, which
    /// `exact_traversal` forces anyway) keeps it, and a host that builds
    /// from [`Config::interactive_globe`] may ask for it back. Same inputs
    /// as the test above: with the hold, two of four children resident
    /// select the parent alone.
    #[test]
    fn the_hold_is_supplied_by_the_configuration() {
        assert!(Config::default().forbid_holes, "the default holds");
        assert!(
            !Config::interactive_globe().forbid_holes,
            "the interactive globe's default does not"
        );

        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();
        let mut residency = ResidentSet::default();
        residency.insert(root);
        residency.insert(children[0]);
        residency.insert(children[1]);

        let held = Config {
            forbid_holes: true,
            ..Config::interactive_globe()
        };
        let out = run_with(&ts, &residency, &[camera_at(150.0)], &held, &HashSet::new());
        assert_eq!(
            ids(&out.selected),
            vec![root],
            "the hold falls back to the parent"
        );
    }

    /// Ground just off the edge of the screen is selected, not merely fetched.
    ///
    /// The distinction is the whole point. A tile that is only *requested* is
    /// resident and undrawn: the consumer draws the last selection it was sent,
    /// so ground outside that selection is black however much of it sits ready
    /// on the GPU. Reproduced before this margin existed by zooming out
    /// quickly — the drawn area stayed the old, smaller footprint and a black
    /// ring opened around it.
    ///
    /// The tile here is placed between the true edge of the frustum and the
    /// widened one, so it fails the exact test and passes the margin's. Without
    /// [`CULL_MARGIN`] it is culled and this fails.
    #[test]
    fn ground_just_outside_the_screen_is_still_selected() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();

        // Aim straight down from above child d, with a field of view narrow
        // enough that child a's corner falls outside it — and inside the 25 %
        // margin. The angles are checked below rather than asserted by eye.
        let eye = dvec3(50.0, 50.0, 120.0);
        let strict = ViewState::perspective(
            eye,
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 1024.0),
            0.86,
        );
        let out = run(&ts, &ResidentSet::default(), &[strict]);
        let selected: Vec<TileId> = out.selected.iter().map(|(t, _)| *t).collect();
        let requested: Vec<TileId> = out.requests.iter().map(|r| r.tile).collect();
        assert!(
            selected.contains(&children[0]) || requested.contains(&children[0]),
            "the tile beyond the screen edge was culled outright \
             (selected: {selected:?}, requested: {requested:?})"
        );
    }

    #[test]
    fn out_of_frustum_children_are_never_selected_nor_requested() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();
        // Hover low over child d (+50,+50): with a 60° fov at z=40, the
        // opposite corner child a (-50,-50, r=30) is outside the frustum.
        let view = ViewState::perspective(
            dvec3(50.0, 50.0, 40.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 1024.0),
            std::f64::consts::FRAC_PI_3,
        );
        let out = run(&ts, &ResidentSet::default(), &[view]);
        let touched: Vec<TileId> = out.requests.iter().map(|r| r.tile).collect();
        assert!(
            !touched.contains(&children[0]),
            "culled child must not be requested (requested: {touched:?})"
        );
        assert!(out.stats.culled >= 1);
    }

    #[test]
    fn second_view_unions_the_selection() {
        let ts = mini_tileset();
        let root = ts.root();
        let children = ts.tile(root).children.clone();
        // Same hovering view as above (culls child a) plus a second view
        // hovering over child a: the union must request child a again.
        let v1 = ViewState::perspective(
            dvec3(50.0, 50.0, 40.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 1024.0),
            std::f64::consts::FRAC_PI_3,
        );
        let v2 = ViewState::perspective(
            dvec3(-50.0, -50.0, 40.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1024.0, 1024.0),
            std::f64::consts::FRAC_PI_3,
        );
        let out = run(&ts, &ResidentSet::default(), &[v1, v2]);
        let touched: Vec<TileId> = out.requests.iter().map(|r| r.tile).collect();
        assert!(touched.contains(&children[0]));
        assert!(touched.contains(&children[3]));
    }

    #[test]
    fn add_refinement_keeps_parent_selected() {
        let ts = TestTree::new(
            Node::sphere(0.0, 0.0, 0.0, 100.0, 50.0)
                .refine(Refine::Add)
                .with(vec![Node::sphere(0.0, 0.0, 0.0, 50.0, 0.0)]),
        );
        let root = ts.root();
        let child = ts.tile(root).children[0];

        let mut residency = ResidentSet::default();
        residency.insert(root);
        residency.insert(child);
        let out = run(&ts, &residency, &[camera_at(150.0)]);
        let sel = ids(&out.selected);
        assert!(sel.contains(&root), "ADD keeps the parent");
        assert!(sel.contains(&child));
    }

    #[test]
    fn zero_geometric_error_never_refines() {
        // A tile with children, content and geometricError 0: sse is always
        // 0, so it is never "too coarse" — its children must never be
        // visited, requested or selected, however close the camera gets.
        let ts = TestTree::new(
            Node::sphere(0.0, 0.0, 0.0, 100.0, 0.0)
                .refine(Refine::Replace)
                .with(vec![Node::sphere(0.0, 0.0, 0.0, 50.0, 0.0)]),
        );
        let root = ts.root();
        let leaf = ts.tile(root).children[0];

        let mut residency = ResidentSet::default();
        residency.insert(root);
        residency.insert(leaf);
        let out = run(&ts, &residency, &[camera_at(120.0)]);
        assert_eq!(ids(&out.selected), vec![root]);
        assert!(out.requests.is_empty());
    }

    #[test]
    fn sse_formula_matches_reference_values() {
        let v = camera_at(0.0); // viewport 1024x768, fovy = 60°
                                // sse = ge * h / (d * 2 tan(fovy/2)) = 2*768 / (100 * 1.1547) = 13.3
        let sse = v.screen_space_error(2.0, 100.0);
        assert!((sse - 13.302).abs() < 1e-2, "got {sse}");
        // Camera inside the volume (distance 0): clamped to 1e-7 like the
        // references — huge but finite, always refines.
        let inside = v.screen_space_error(2.0, 0.0);
        assert!(inside.is_finite() && inside > 1e9);
        // ge = 0 → sse = 0 at any distance.
        assert_eq!(v.screen_space_error(0.0, 0.0), 0.0);
    }

    /// The left eye of the simulation's headset (spec §13.1): representative
    /// angles, not a device's.
    fn headset_left() -> Fov {
        Fov {
            left: (-52f64).to_radians(),
            right: 44f64.to_radians(),
            up: 47f64.to_radians(),
            down: (-53f64).to_radians(),
        }
    }

    fn eye(position: DVec3, viewport: DVec2, fov: Fov) -> ViewState {
        ViewState::from_fov(
            position,
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            viewport,
            fov,
        )
    }

    /// Spec §13.2, D-A7: a lens of four angles culls by those four angles,
    /// each widened by the culling margin, not by a symmetric cone: a
    /// headset's left eye sees further left than right, and further down
    /// than up.
    #[test]
    fn an_asymmetric_view_culls_by_its_four_angles() {
        let v = eye(DVec3::ZERO, dvec2(2000.0, 2000.0), headset_left());
        // Right is +x, up is +y, forward is −z.
        let sees = |yaw_deg: f64, pitch_deg: f64| {
            let (y, p) = (yaw_deg.to_radians(), pitch_deg.to_radians());
            let dir = dvec3(y.sin() * p.cos(), p.sin(), -y.cos() * p.cos());
            v.frustum().intersects_sphere(&crate::math::Sphere {
                center: dir * 100.0,
                radius: 0.01,
            })
        };
        // Widened by a quarter: left 65°, right 55°, up 58.75°, down 66.25°.
        assert!(sees(-60.0, 0.0), "60° left is inside the left edge");
        assert!(!sees(60.0, 0.0), "60° right is outside the right edge");
        assert!(sees(0.0, -62.0), "62° down is inside the bottom edge");
        assert!(!sees(0.0, 62.0), "62° up is outside the top edge");
        assert!(sees(0.0, 0.0) && !sees(180.0, 0.0), "ahead in, behind out");
    }

    /// Spec §13.2: the focal is the sharper axis's, in logical pixels,
    /// `max(w / (tan r − tan l), h / (tan u − tan d)) / scale`; for a
    /// symmetric lens at scale 1 it is today's `h / (2 tan(fovy / 2))`,
    /// and the screen-space error follows it.
    #[test]
    fn the_focal_is_the_sharper_axis_in_logical_pixels() {
        let fovy = std::f64::consts::FRAC_PI_3;
        let sym = ViewState::perspective(
            DVec3::ZERO,
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1920.0, 1080.0),
            fovy,
        );
        assert_eq!(sym.focal_px(), 1080.0 / (2.0 * (fovy / 2.0).tan()));
        let fov = headset_left();
        let across = |w: f64| w / (fov.right.tan() - fov.left.tan());
        let high = |h: f64| h / (fov.up.tan() - fov.down.tan());
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9 * b.abs().max(1.0);
        // Square pixels, a lens wider than tall: the horizontal axis.
        let v = eye(DVec3::ZERO, dvec2(2000.0, 2000.0), fov);
        assert!(close(v.focal_px(), across(2000.0)), "{}", v.focal_px());
        assert!(across(2000.0) > high(2000.0));
        // Fewer pixels across: the vertical axis is the sharper one.
        let v = eye(DVec3::ZERO, dvec2(1000.0, 2000.0), fov);
        assert!(close(v.focal_px(), high(2000.0)), "{}", v.focal_px());
        // Logical pixels: twice the density, the same focal.
        let dense = eye(DVec3::ZERO, dvec2(4000.0, 4000.0), fov).with_scale(2.0);
        assert!(close(dense.focal_px(), across(2000.0)));
        // The screen-space error follows the focal.
        assert!(close(
            dense.screen_space_error(10.0, 100.0),
            10.0 * dense.focal_px() / 100.0
        ));
    }

    /// I16, spec §13.3: two eyes give one selection. A tile both see is
    /// selected once, with the larger of the two eyes' errors, and requested
    /// once.
    #[test]
    fn two_eyes_list_a_shared_tile_once_with_its_largest_need() {
        let ts = mini_tileset();
        let root = ts.root();
        let mut residency = ResidentSet::default();
        residency.insert(root);
        let left = eye(
            dvec3(-3.0, 0.0, 150.0),
            dvec2(2000.0, 2000.0),
            headset_left(),
        );
        let mirrored = Fov {
            left: -headset_left().right,
            right: -headset_left().left,
            ..headset_left()
        };
        let right = eye(dvec3(3.0, 0.0, 90.0), dvec2(2000.0, 2000.0), mirrored);
        let sse = |o: &TraversalOutput| -> Vec<f64> {
            o.selected
                .iter()
                .filter(|(t, _)| *t == root)
                .map(|(_, s)| *s)
                .collect()
        };
        let (l, r) = (
            run(&ts, &residency, &[left]),
            run(&ts, &residency, &[right]),
        );
        let both = run(&ts, &residency, &[left, right]);
        assert_eq!(sse(&both).len(), 1, "the shared tile is listed once");
        assert!(
            sse(&l)[0] != sse(&r)[0],
            "the eyes disagree, or this proves nothing"
        );
        assert_eq!(sse(&both)[0], sse(&l)[0].max(sse(&r)[0]));
        let mut asked: Vec<TileId> = both.requests.iter().map(|q| q.tile).collect();
        let n = asked.len();
        asked.sort();
        asked.dedup();
        assert_eq!(asked.len(), n, "each tile requested once");
        assert!(n > 0, "the shared tile's children are wanted");
    }

    #[test]
    fn replace_refines_through_empty_intermediate_tiles() {
        // root (REPLACE, content) → empty mid (no content) → leaf (content).
        // The empty tile is structural: refinement passes through it, and
        // its readiness is its subtree's readiness.
        let ts = TestTree::new(
            Node::sphere(0.0, 0.0, 0.0, 100.0, 50.0)
                .refine(Refine::Replace)
                .with(vec![Node::sphere(0.0, 0.0, 0.0, 60.0, 40.0)
                    .empty()
                    .with(vec![Node::sphere(0.0, 0.0, 0.0, 50.0, 0.0)])]),
        );
        let root = ts.root();
        let mid = ts.tile(root).children[0];
        let leaf = ts.tile(mid).children[0];

        // Leaf not resident: root stands in, leaf urgently requested.
        let mut residency = ResidentSet::default();
        residency.insert(root);
        let out = run(&ts, &residency, &[camera_at(150.0)]);
        assert_eq!(ids(&out.selected), vec![root]);
        assert_eq!(out.requests.len(), 1);
        assert_eq!(out.requests[0].tile, leaf);

        // Leaf resident: it replaces the root straight through the empty mid.
        residency.insert(leaf);
        let out = run(&ts, &residency, &[camera_at(150.0)]);
        assert_eq!(ids(&out.selected), vec![leaf]);
        assert!(out.requests.is_empty());
    }

    #[test]
    fn refinement_uses_the_most_demanding_view() {
        // One distant view (meets SSE) + one close view (does not): the
        // close view must drive refinement — max SSE over views.
        let ts = mini_tileset();
        let root = ts.root();
        let mut residency = ResidentSet::default();
        residency.insert(root);

        let far = camera_at(1.0e6);
        let out = run(&ts, &residency, &[far]);
        assert_eq!(ids(&out.selected), vec![root], "far alone: root suffices");

        let near = camera_at(150.0);
        let out = run(&ts, &residency, &[far, near]);
        assert_eq!(
            out.requests.len(),
            4,
            "adding a near view forces refinement"
        );
    }

    /// A view prices the tiles it sees: one turned away from the ground, at
    /// the distance that refines it, leaves it at the level the other view
    /// asks.
    #[test]
    fn a_view_turned_away_does_not_refine_what_another_sees() {
        let ts = mini_tileset();
        let root = ts.root();
        let mut residency = ResidentSet::default();
        residency.insert(root);

        let far = camera_at(1.0e6);
        let near = camera_at(150.0);
        // The same eye as `near`, its back to the tiles.
        let away = ViewState::perspective(
            near.position(),
            -near.direction(),
            DVec3::Y,
            DVec2::new(1920.0, 1080.0),
            60f64.to_radians(),
        );
        assert!(!ts
            .tile(root)
            .bounding_volume
            .intersects_frustum(away.frustum()));
        let out = run(&ts, &residency, &[far, away]);
        assert_eq!(ids(&out.selected), vec![root]);
        assert!(out.requests.is_empty(), "nobody near sees the root");
    }

    #[test]
    fn viewstate_serde_round_trip() {
        let v = camera_at(123.0);
        let text = serde_json::to_string(&v).expect("ser");
        let back: ViewState = serde_json::from_str(&text).expect("de");
        assert_eq!(back.position(), v.position());
        // The derived fields are recomputed on deserialize; allow ulp noise.
        assert!((back.sse_denominator - v.sse_denominator).abs() < 1e-12);
        let sse_a = v.screen_space_error(10.0, 100.0);
        let sse_b = back.screen_space_error(10.0, 100.0);
        assert!((sse_a - sse_b).abs() < 1e-9);
    }
    /// Ground inside the frame is never culled.
    ///
    /// The measurement that sent a day sideways: a render selected 337 tiles, of
    /// which 331 lay within ten kilometres and **none at all** between ten and
    /// five hundred — for a frame whose ground runs from 3.6 km to 30 km. Two
    /// thirds of the picture was black, `gaps` was zero, no error was raised, and
    /// `TUILE_CULL=0` filled the frame. Nothing in the suite asked whether ground
    /// that is plainly in view survives the cull.
    ///
    /// The real camera, and terrain volumes built the way `TerrainTree` builds
    /// them: a lat/lon rectangle extruded −1000..9000 m.
    #[test]
    fn ground_inside_the_frame_survives_the_cull() {
        use crate::math::BoundingVolume;
        use glam::dvec2;

        let cam = crate::geo::geodetic_to_ecef(crate::geo::Geodetic {
            lon: 2.2673_f64.to_radians(),
            lat: 42.5198_f64.to_radians(),
            height: 5005.0,
        });
        let target = crate::geo::geodetic_to_ecef(crate::geo::Geodetic {
            lon: 2.17_f64.to_radians(),
            lat: 42.52_f64.to_radians(),
            height: 0.0,
        });
        let up = cam.normalize();
        let dir = (target - cam).normalize();
        let view = ViewState::perspective(cam, dir, up, dvec2(1280.0, 960.0), 45f64.to_radians());
        let horizontal = (dir - up * dir.dot(up)).normalize();

        // 5 km is just inside the bottom of the frame; 30 km is just inside the
        // top. Every one of them is ground the camera can see.
        for km in [5.0_f64, 10.0, 15.0, 20.0, 30.0] {
            let g = crate::geo::ecef_to_geodetic(cam + horizontal * (km * 1000.0));
            let half = 0.02_f64.to_radians();
            let tile = BoundingVolume::Obb(crate::geo::obb_from_rectangle(
                g.lon - half,
                g.lat - half,
                g.lon + half,
                g.lat + half,
                -1000.0,
                9000.0,
            ));
            assert!(
                tile.intersects_frustum(view.frustum()),
                "ground {km} km ahead was culled — it is inside the frame, and \
             culling it punches a hole nothing downstream reports"
            );
        }
    }
}

/// The views ahead in the one pass ([`traverse_ahead`]).
#[cfg(test)]
mod ahead_tests {
    use super::tests::{Node, TestTree};
    use super::*;
    use glam::{dvec2, dvec3};

    /// A quadtree over the plane `z = 0`, `depth` levels under its root of
    /// side `size`, centred on `(x, y)`.
    fn quad(x: f64, y: f64, size: f64, depth: u32) -> Node {
        let error = if depth == 0 { 0.0 } else { size / 4.0 };
        let node = Node::sphere(x, y, 0.0, size * 0.75, error);
        if depth == 0 {
            return node;
        }
        let h = size / 4.0;
        node.with(vec![
            quad(x - h, y - h, size / 2.0, depth - 1),
            quad(x + h, y - h, size / 2.0, depth - 1),
            quad(x - h, y + h, size / 2.0, depth - 1),
            quad(x + h, y + h, size / 2.0, depth - 1),
        ])
    }

    fn tree() -> TestTree {
        TestTree::new(quad(0.0, 0.0, 1600.0, 8))
    }

    /// Looking straight down from `(x, 0, z)`.
    fn down(x: f64, z: f64) -> ViewState {
        ViewState::perspective(
            dvec3(x, 0.0, z),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1920.0, 1080.0),
            60f64.to_radians(),
        )
    }

    /// Every other tile resident, by id: holds, requests and stand-ins.
    fn half_resident(tree: &TestTree) -> ResidentSet {
        let mut r = ResidentSet::default();
        let mut stack = tree.roots();
        while let Some(t) = stack.pop() {
            if t.0 % 2 == 0 || tree.parent(t).is_none() {
                r.insert(t);
            }
            stack.extend(tree.children(t));
        }
        r
    }

    /// An envelope round `view`: its field widened by `widen` radians.
    fn envelope(view: ViewState, widen: f64) -> Envelope {
        Envelope {
            view,
            widen_rad: widen,
        }
    }

    fn pass(
        tree: &TestTree,
        residency: &ResidentSet,
        present: &[ViewState],
        frames: &[ViewState],
        envelopes: &[Envelope],
        config: &Config,
    ) -> (TraversalOutput, AheadNeeds) {
        let (mut out, mut needs) = (TraversalOutput::default(), AheadNeeds::default());
        let drawn: HashSet<TileId> = [TileId(0), TileId(2)].into_iter().collect();
        traverse_ahead(
            tree,
            residency,
            present,
            frames,
            envelopes,
            config,
            0,
            &drawn,
            &drawn,
            &mut NearestContent::default(),
            &mut out,
            &mut needs,
        );
        (out, needs)
    }

    fn everything(tree: &TestTree) -> ResidentSet {
        let mut residency = ResidentSet::default();
        let mut stack = tree.roots();
        while let Some(t) = stack.pop() {
            residency.insert(t);
            stack.extend(tree.children(t));
        }
        residency
    }

    fn same(a: &TraversalOutput, b: &TraversalOutput) {
        assert_eq!(a.selected, b.selected);
        assert_eq!(a.requests, b.requests);
        assert_eq!(a.awaiting, b.awaiting);
        assert_eq!(a.blockers, b.blockers);
        assert_eq!(a.chosen, b.chosen);
        assert_eq!(a.stats, b.stats);
        assert_eq!(a.truncated, b.truncated);
    }

    fn levels(tree: &TestTree, needs: &AheadNeeds, of: impl Fn(&AheadTile) -> bool) -> Vec<u32> {
        needs
            .tiles
            .iter()
            .filter(|t| of(t))
            .map(|t| tree.level(t.tile))
            .collect()
    }

    /// What is drawn is the present view's alone: frames and envelopes that
    /// zoom in, zoom out, pan away off the present footprint and look
    /// elsewhere leave the present pass's output the same, bit for bit, as
    /// the pass without them — and they do list needs of their own.
    #[test]
    fn the_views_ahead_never_change_what_is_drawn() {
        let tree = tree();
        let residency = half_resident(&tree);
        let present = [down(0.0, 900.0)];
        let views = [
            down(0.0, 300.0),
            down(0.0, 3000.0),
            down(1200.0, 900.0),
            down(-700.0, 500.0),
        ];
        let envelopes: Vec<Envelope> = views.iter().map(|v| envelope(*v, 0.2)).collect();
        for config in [
            Config::default(),
            Config {
                max_visits: 40,
                ..Config::default()
            },
        ] {
            let (alone, none) = pass(&tree, &residency, &present, &[], &[], &config);
            assert!(none.tiles.is_empty());
            for (frames, envelopes) in [(&views[..], &[][..]), (&[][..], &envelopes[..])] {
                let (with, needs) = pass(&tree, &residency, &present, frames, envelopes, &config);
                same(&alone, &with);
                if !with.truncated {
                    assert!(!needs.tiles.is_empty(), "the views ahead want nothing");
                }
            }
        }
    }

    /// The envelopes list a tile once, and never one the present view
    /// chooses — by the way the pass carries them, with nothing to fold
    /// after it: zooming in and out, panning, half the tree resident.
    #[test]
    fn an_envelope_lists_a_tile_once_and_none_the_present_chooses() {
        let tree = tree();
        let residency = half_resident(&tree);
        let present = [down(0.0, 900.0)];
        let envelopes = [
            envelope(down(0.0, 300.0), 0.1),
            envelope(down(0.0, 3000.0), 0.1),
            envelope(down(400.0, 900.0), 0.3),
        ];
        let (out, needs) = pass(
            &tree,
            &residency,
            &present,
            &[],
            &envelopes,
            &Config::default(),
        );
        assert!(needs.tiles.len() > 4, "{:?}", needs.tiles);
        let chosen: HashSet<TileId> = out.chosen.iter().copied().collect();
        let mut seen = HashSet::new();
        for t in &needs.tiles {
            assert!(seen.insert(t.tile), "{t:?} twice");
            assert!(!chosen.contains(&t.tile), "{t:?} is the present's");
        }
    }

    /// A view ahead where the present view is, exactly, wants nothing the
    /// present view does not choose already — a frame or an envelope of no
    /// spread (no hysteresis, everything resident).
    #[test]
    fn a_view_ahead_on_the_present_one_wants_nothing_more() {
        let tree = tree();
        let residency = everything(&tree);
        let present = [down(200.0, 700.0)];
        let config = Config::default();
        let (mut out, mut needs) = (TraversalOutput::default(), AheadNeeds::default());
        for (frames, envelopes) in [
            (&present[..], &[][..]),
            (&[][..], &[envelope(present[0], 0.0)][..]),
        ] {
            traverse_ahead(
                &tree,
                &residency,
                &present,
                frames,
                envelopes,
                &config,
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut NearestContent::default(),
                &mut out,
                &mut needs,
            );
            assert!(out.chosen.len() > 4, "{:?}", out.chosen);
            assert!(needs.tiles.is_empty(), "{:?}", needs.tiles);
        }
    }

    /// A frame refines on its own past the present frontier, to the end: a
    /// frame low over the ground wants tiles several levels finer than the
    /// present view chooses, each fine enough for it.
    #[test]
    fn a_frame_refines_to_the_end() {
        let tree = tree();
        let residency = half_resident(&tree);
        let present = [down(0.0, 2000.0)];
        let (out, needs) = pass(
            &tree,
            &residency,
            &present,
            &[down(0.0, 20.0)],
            &[],
            &Config::default(),
        );
        let present_deepest = out.chosen.iter().map(|t| tree.level(*t)).max().unwrap_or(0);
        let deepest = levels(&tree, &needs, |t| t.frames & 1 != 0)
            .into_iter()
            .max()
            .unwrap_or(0);
        assert!(
            deepest >= present_deepest + 2,
            "{deepest} {present_deepest}"
        );
        assert!(needs.tiles.iter().all(|t| t.envelopes == 0));
    }

    /// An envelope that zooms out wants coarser tiles than the present
    /// view, one that zooms in the children of the tiles it chooses under
    /// the eye — one level past the present frontier, listed with their
    /// parent's volume.
    #[test]
    fn an_envelope_refines_its_own_way_one_level_past_the_present() {
        let tree = tree();
        let residency = half_resident(&tree);
        let present = [down(0.0, 2000.0)];
        let envelopes = [
            envelope(down(0.0, 20000.0), 0.0),
            envelope(down(0.0, 20.0), 0.0),
        ];
        let (out, needs) = pass(
            &tree,
            &residency,
            &present,
            &[],
            &envelopes,
            &Config::default(),
        );
        let present_deepest = out.chosen.iter().map(|t| tree.level(*t)).max().unwrap_or(0);
        let present_coarsest = out.chosen.iter().map(|t| tree.level(*t)).min().unwrap_or(0);
        let outward = levels(&tree, &needs, |t| t.envelopes & 1 != 0);
        let inward = levels(&tree, &needs, |t| t.envelopes & 2 != 0);
        assert!(!outward.is_empty() && !inward.is_empty());
        assert!(
            outward.iter().all(|l| *l < present_coarsest.max(1)),
            "zooming out: {outward:?} against {present_coarsest}"
        );
        // Zooming out, a tile an envelope chooses ends its descent: none of
        // its children is listed for it.
        for t in needs.tiles.iter().filter(|t| t.envelopes & 1 != 0) {
            let parent = tree.parent(t.tile);
            assert!(
                !needs
                    .tiles
                    .iter()
                    .any(|p| Some(p.tile) == parent && p.envelopes & 1 != 0),
                "{t:?} under a tile the envelope chooses"
            );
        }
        let deepest = inward.iter().copied().max().unwrap_or(0);
        assert_eq!(deepest, present_deepest + 1, "{inward:?}");
        for t in needs.tiles.iter().filter(|t| t.envelopes & 2 != 0) {
            let parent = tree.parent(t.tile).expect("a parent");
            assert!(out.chosen.contains(&parent), "{t:?}");
            assert_eq!(t.volume, tree.properties(parent).bounding_volume);
        }
    }

    /// Where the present view culls, an envelope looking there lists what
    /// it sees; the union's cone spares the exact tests of the ground no
    /// envelope's field reaches.
    #[test]
    fn an_envelope_sees_past_the_present_field_and_the_union_spares_the_rest() {
        let tree = tree();
        let residency = everything(&tree);
        // A pan to the right: the envelope's eye 100 m on, its field over
        // ground the present one does not reach.
        let present = [down(-500.0, 100.0)];
        let config = Config::default();
        let (out, needs) = pass(
            &tree,
            &residency,
            &present,
            &[],
            &[envelope(down(-400.0, 100.0), 0.05)],
            &config,
        );
        let beyond = needs
            .tiles
            .iter()
            .filter(|t| !t.volume.intersects_frustum(present[0].frustum()))
            .count();
        assert!(beyond > 0, "{:?}", needs.tiles);
        assert!(out.stats.culled > 0);
        let o = needs.outcomes;
        assert!(o.culled_out > 0, "{o:?}");
        assert_eq!(needs.tests, u64::from(o.culled_band), "{o:?}");
    }

    /// The union is priced at the envelopes' own lenses: one at the present
    /// eye zoomed in by its field (a third of the present one's) wants the
    /// children of the tiles the present view chooses under it.
    #[test]
    fn the_union_holds_a_narrower_lens() {
        let tree = tree();
        let residency = everything(&tree);
        let present = [down(0.0, 900.0)];
        let narrow = ViewState::perspective(
            dvec3(0.0, 0.0, 900.0),
            dvec3(0.0, 0.0, -1.0),
            dvec3(0.0, 1.0, 0.0),
            dvec2(1920.0, 1080.0),
            20f64.to_radians(),
        );
        let (out, needs) = pass(
            &tree,
            &residency,
            &present,
            &[],
            &[envelope(narrow, 0.0)],
            &Config::default(),
        );
        let finer = needs
            .tiles
            .iter()
            .filter(|t| tree.parent(t.tile).is_some_and(|p| out.chosen.contains(&p)))
            .count();
        assert!(finer > 0, "{:?}", needs.tiles);
    }

    /// The union holds every eye of the cloud, not only its centre: two
    /// envelopes either side of the present eye, the nearer wants the
    /// children of tiles the present view chooses, the farther chooses
    /// tiles it refines past.
    #[test]
    fn the_union_holds_the_cloud_of_the_eyes() {
        let tree = tree();
        let residency = everything(&tree);
        let present = [down(0.0, 900.0)];
        let envelopes = [
            envelope(down(0.0, 450.0), 0.0),
            envelope(down(0.0, 1350.0), 0.0),
        ];
        let (out, needs) = pass(
            &tree,
            &residency,
            &present,
            &[],
            &envelopes,
            &Config::default(),
        );
        let under = |t: &AheadTile| tree.parent(t.tile).is_some_and(|p| out.chosen.contains(&p));
        assert!(
            needs.tiles.iter().any(|t| t.envelopes & 1 != 0 && under(t)),
            "{:?}",
            needs.tiles
        );
        assert!(
            needs
                .tiles
                .iter()
                .any(|t| t.envelopes & 2 != 0 && !under(t)),
            "{:?}",
            needs.tiles
        );
    }

    /// The union of the envelopes is checked first: where it agrees with
    /// the present view, no envelope is checked on its own — three
    /// envelopes on the present pose cost the checks of one.
    #[test]
    fn the_union_is_checked_first() {
        let tree = tree();
        let residency = everything(&tree);
        let present = [down(200.0, 700.0)];
        let config = Config::default();
        let on = envelope(present[0], 0.0);
        // No memory of a pass before: no hysteresis to set them apart.
        let checks = |envelopes: &[Envelope]| {
            let (mut out, mut needs) = (TraversalOutput::default(), AheadNeeds::default());
            traverse_ahead(
                &tree,
                &residency,
                &present,
                &[],
                envelopes,
                &config,
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut NearestContent::default(),
                &mut out,
                &mut needs,
            );
            needs.checks
        };
        let (one, three) = (checks(&[on]), checks(&[on, on, on]));
        assert!(one > 0);
        assert_eq!(three, one);
    }

    /// Frames with the same footprint are tested as one: two copies of a
    /// frame cost the tests of one, and each tile carries both bits.
    #[test]
    fn frames_with_one_footprint_are_tested_once() {
        let tree = tree();
        let residency = half_resident(&tree);
        let present = [down(0.0, 900.0)];
        let v = down(150.0, 400.0);
        let config = Config::default();
        let (_, one) = pass(&tree, &residency, &present, &[v], &[], &config);
        let (_, two) = pass(&tree, &residency, &present, &[v, v], &[], &config);
        assert!(one.tests > 0);
        assert_eq!(two.tests, one.tests);
        assert_eq!(two.tiles.len(), one.tiles.len());
        assert!(
            two.tiles.iter().all(|t| t.frames == 0b11),
            "{:?}",
            two.tiles
        );
    }

    /// The views ahead past the present frontier have their own bound: cut
    /// there, their needs are marked partial; the present pass is not cut.
    #[test]
    fn the_views_ahead_have_their_own_bound() {
        let tree = tree();
        let residency = half_resident(&tree);
        let present = [down(0.0, 6000.0)];
        // Eight frames low over the ground, apart: each wants a few levels
        // finer than the present frontier over a wide patch.
        let frames: Vec<ViewState> = (0..8)
            .map(|i| down(-700.0 + 200.0 * f64::from(i), 200.0))
            .collect();
        let config = Config {
            max_visits: 400,
            ..Config::default()
        };
        let (out, needs) = pass(&tree, &residency, &present, &frames, &[], &config);
        assert!(!out.truncated, "{:?}", out.stats);
        assert!(needs.visited <= config.max_visits / AHEAD_VISITS_DIVISOR);
        assert!(needs.truncated, "{needs:?}");
    }
}

#[cfg(test)]
mod casting_tests {
    use super::*;
    use crate::math::Sphere;
    use glam::{dvec2, dvec3};

    /// A camera ten kilometres over null island, looking north and down
    /// at 45°, and the sun 45° up in the east.
    fn scene() -> (ViewState, DVec3) {
        let up = dvec3(1.0, 0.0, 0.0);
        let (east, north) = (dvec3(0.0, 1.0, 0.0), dvec3(0.0, 0.0, 1.0));
        let eye = up * (6_378_137.0 + 10_000.0);
        let direction = (north - up).normalize();
        let view = ViewState::perspective(
            eye,
            direction,
            up,
            dvec2(1080.0, 1920.0),
            60f64.to_radians(),
        );
        ((view), (up + east).normalize())
    }

    fn sphere(center: DVec3) -> Sphere {
        Sphere {
            center,
            radius: 500.0,
        }
    }

    fn same_frustum(a: &Frustum, b: &Frustum) -> bool {
        a.planes
            .iter()
            .zip(&b.planes)
            .all(|(p, q)| (p.normal - q.normal).length() < 1e-9 && (p.d - q.d).abs() < 1e-3)
    }

    #[test]
    fn a_casting_view_holds_the_relief_between_the_sun_and_the_ground_seen() {
        let (view, to_sun) = scene();
        let casting = view.casting(Casting {
            to_sun,
            reach: 100_000.0,
            sweep: None,
            priced_at: None,
        });
        assert_eq!(
            casting.casts(),
            Some(Casting {
                to_sun,
                reach: 100_000.0,
                sweep: None,
                priced_at: None,
            })
        );
        // Ground on screen, where the view's axis meets it.
        let ground = view.position() + view.direction() * 14_000.0;
        assert!(view.frustum().intersects_sphere(&sphere(ground)));
        assert!(casting.frustum().intersects_sphere(&sphere(ground)));
        // A peak twelve kilometres up the sun's ray from it: off screen,
        // and between the sun and that ground — in the casting view.
        let peak = ground + to_sun * 12_000.0;
        assert!(!view.frustum().intersects_sphere(&sphere(peak)));
        assert!(casting.frustum().intersects_sphere(&sphere(peak)));
        // Past the relief a shadow can be cast from: not in it.
        let too_far = ground + to_sun * 40_000.0;
        assert!(!casting.frustum().intersects_sphere(&sphere(too_far)));
        // Twenty kilometres behind the camera, on no ray to the ground
        // seen: not in it.
        let behind = view.position() - dvec3(0.0, 0.0, 20_000.0);
        assert!(!view.frustum().intersects_sphere(&sphere(behind)));
        assert!(!casting.frustum().intersects_sphere(&sphere(behind)));
        // Beside the eye, away from the sun: nothing it shades is seen.
        let beside = view.position() - dvec3(0.0, 8_000.0, 0.0);
        assert!(!casting.frustum().intersects_sphere(&sphere(beside)));
        // Past the reach: not drawn, not selected.
        let past = view.position() + view.direction() * 120_000.0;
        assert!(view.frustum().intersects_sphere(&sphere(past)));
        assert!(!casting.frustum().intersects_sphere(&sphere(past)));
    }

    /// A valley at half past eight on a winter morning, the sun 3.1° up: the
    /// ridge that shades it stands fifteen kilometres away, off screen. Swept
    /// no farther than shadows are drawn, the view held it only while some
    /// other tile did, and a whole slope was lit from one frame to the next.
    #[test]
    fn a_low_sun_is_shaded_by_a_range_farther_than_shadows_are_drawn() {
        let up = dvec3(1.0, 0.0, 0.0);
        let (east, north) = (dvec3(0.0, 1.0, 0.0), dvec3(0.0, 0.0, 1.0));
        let height = 220.0;
        let view = ViewState::perspective(
            up * (6_378_137.0 + height),
            (north - up * 0.12).normalize(),
            up,
            dvec2(1080.0, 1920.0),
            66f64.to_radians(),
        );
        let low = 3.1f64.to_radians();
        let to_sun = east * low.cos() + up * low.sin();
        let reach = crate::sun_map::casters_reach(height);
        let ground = view.position() + north * 3_800.0 - up * 200.0;
        let ridge = ground + to_sun * 15_400.0;
        let held = |sweep| {
            let casting = view.casting(Casting {
                to_sun,
                reach,
                sweep,
                priced_at: None,
            });
            casting.frustum().intersects_sphere(&sphere(ridge))
        };
        assert!(!held(None));
        assert!(held(Some(crate::sun_map::casters_sweep(height))));
        // Less than the reach is no sweep at all: the reach stands.
        let near = ground + to_sun * 9_000.0;
        let short = view.casting(Casting {
            to_sun,
            reach,
            sweep: Some(10.0),
            priced_at: None,
        });
        assert!(short.frustum().intersects_sphere(&sphere(near)));
    }

    #[test]
    fn a_casting_view_prices_as_its_camera() {
        let (view, to_sun) = scene();
        let casting = view.casting(Casting {
            to_sun,
            reach: 100_000.0,
            sweep: None,
            priced_at: None,
        });
        let volume = crate::math::BoundingVolume::Sphere(sphere(
            view.position() + view.direction() * 14_000.0 + to_sun * 12_000.0,
        ));
        assert_eq!(casting.sse_depth(&volume), view.sse_depth(&volume));
        assert_eq!(
            casting.screen_space_error(20.0, 14_000.0),
            view.screen_space_error(20.0, 14_000.0)
        );
        assert_eq!(casting.position(), view.position());
        assert_eq!(casting.half_angles(), view.half_angles());
    }

    #[test]
    fn a_casters_level_stops_depending_on_the_eye() {
        let (view, to_sun) = scene();
        let casting = view.casting(Casting {
            to_sun,
            reach: 20_000.0,
            sweep: Some(40_000.0),
            priced_at: Some(12_000.0),
        });
        let at = |d: f64| {
            crate::math::BoundingVolume::Sphere(sphere(view.position() + view.direction() * d))
        };
        // Two ridges the picture prices apart, cast alike.
        for (one, other, depth) in [
            (100.0, 1_900.0, 3_000.0),
            (4_000.0, 11_000.0, 12_000.0),
            (13_500.0, 39_000.0, 48_000.0),
        ] {
            assert_eq!(casting.sse_depth(&at(one)), depth);
            assert_eq!(casting.sse_depth(&at(other)), depth);
        }
        assert!(view.sse_depth(&at(14_000.0)) > 10_000.0);
    }

    #[test]
    fn without_a_sun_up_a_view_casts_for_nothing() {
        let (view, to_sun) = scene();
        for (to_sun, reach) in [
            (DVec3::ZERO, 100_000.0),
            (-to_sun, 100_000.0),
            (to_sun, 0.0),
            (to_sun, f64::NAN),
        ] {
            let same = view.casting(Casting {
                to_sun,
                reach,
                sweep: None,
                priced_at: None,
            });
            assert_eq!(same.casts(), None, "{to_sun} {reach}");
            assert!(same_frustum(same.frustum(), view.frustum()));
        }
        // Widening a casting view keeps its box.
        let casting = view.casting(Casting {
            to_sun,
            reach: 100_000.0,
            sweep: None,
            priced_at: None,
        });
        assert!(same_frustum(
            casting.widened_by(0.2).frustum(),
            casting.frustum()
        ));
    }

    #[test]
    fn the_casting_travels_with_the_params() {
        let (view, to_sun) = scene();
        let casting = view.casting(Casting {
            to_sun,
            reach: 100_000.0,
            sweep: None,
            priced_at: None,
        });
        let params = ViewStateParams::from(casting);
        assert!(params.casting.is_some());
        let json = serde_json::to_string(&params).expect("json");
        let back: ViewStateParams = serde_json::from_str(&json).expect("params");
        let again = ViewState::from(back);
        assert!(same_frustum(again.frustum(), casting.frustum()));
        assert_eq!(again.casts(), casting.casts());
        // A view without says nothing of it.
        let plain = serde_json::to_string(&ViewStateParams::from(view)).expect("json");
        assert!(!plain.contains("casting"), "{plain}");
    }
}

#[cfg(test)]
mod widening_tests {
    use super::*;
    use glam::{dvec2, dvec3};

    /// A camera ten kilometres over null island, looking north and down
    /// at 45°.
    fn view() -> ViewState {
        let up = dvec3(1.0, 0.0, 0.0);
        let north = dvec3(0.0, 0.0, 1.0);
        let eye = up * (6_378_137.0 + 10_000.0);
        let direction = (north - up).normalize();
        ViewState::perspective(
            eye,
            direction,
            up,
            dvec2(1080.0, 1920.0),
            60f64.to_radians(),
        )
    }

    fn same_frustum(a: &Frustum, b: &Frustum) -> bool {
        a.planes
            .iter()
            .zip(&b.planes)
            .all(|(p, q)| (p.normal - q.normal).length() < 1e-9 && (p.d - q.d).abs() < 1e-3)
    }

    /// A widened view crosses a wire as wide as it was, and one that is not
    /// says nothing of it.
    #[test]
    fn the_widening_travels_with_the_params() {
        let view = view();
        let wide = view.widened_by(0.2);
        assert!(!same_frustum(wide.frustum(), view.frustum()));
        let json = serde_json::to_string(&wide).expect("json");
        let back: ViewState = serde_json::from_str(&json).expect("a view");
        assert!(same_frustum(back.frustum(), wide.frustum()));
        let plain = serde_json::to_string(&view).expect("json");
        assert!(!plain.contains("widened"), "{plain}");
    }
}

#[cfg(test)]
#[path = "lens_tests.rs"]
mod lens_tests;
