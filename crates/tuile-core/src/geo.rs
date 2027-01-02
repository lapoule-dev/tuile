// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The body's ellipsoid: geodetic ↔ body-fixed conversions and 3D Tiles
//! `region` handling, on the Earth (WGS84) by default or on any [`Body`].
//!
//! All angles are radians, all lengths meters, everything f64.
//!
//! "ECEF" in this crate means the body-fixed Cartesian frame of the scene's
//! body: centred on its centre of mass, Z along its polar axis, X through its
//! prime meridian. On the Earth that is EPSG:4978.

use crate::math::{Obb, Occluder};
use glam::{DMat3, DVec3, Mat4};
use std::f64::consts::{FRAC_PI_2, PI};

// The ellipsoid's trigonometry is libm's, not the platform's: Apple's libm and
// glibc differ in the last bits of `sin`/`cos`/`atan2`, and a position made on
// one must be the same position, bit for bit, on another (a bake recorded on
// the builder and checked on a Mac).
use libm::{atan2, cos, sin};

fn sin_cos(x: f64) -> (f64, f64) {
    (sin(x), cos(x))
}

/// Anti-jitter model matrix (the second half of the protocol): places a tile —
/// whose vertices are stored relative to `origin_ecef`, with intrinsic
/// `transform_local` — into a frame rebased on `render_origin`, as the f32
/// translation `(origin_ecef - render_origin)`. Keep `render_origin` near the
/// eye so the f32 the renderer sees stays small (sub-meter precise) however far
/// the tile is from the geocenter. Render-agnostic: every backend (wgpu today,
/// THREE.js / RealityKit / Hydra tomorrow) applies this same formula.
pub fn rebased_model(origin_ecef: DVec3, transform_local: Mat4, render_origin: DVec3) -> Mat4 {
    Mat4::from_translation((origin_ecef - render_origin).as_vec3()) * transform_local
}

pub use tuile_contracts::geo::{Geodetic, WGS84_A};
/// WGS84 flattening.
pub const WGS84_F: f64 = 1.0 / 298.257_223_563;
/// WGS84 semi-minor axis (meters).
pub const WGS84_B: f64 = WGS84_A * (1.0 - WGS84_F);

/// The body a scene stands on, as its ground's geometry sees it: an
/// ellipsoid of revolution about the polar axis, in the body-fixed frame.
///
/// It carries no name and no rotation: two bodies with the same radii are the
/// same ground. Where the body is in the solar system and how it turns are
/// the sky's business, not the ground's.
///
/// [`Body::EARTH`] is the default and is WGS84 to the bit: every free function
/// of this module is the Earth's method. The other constants are the
/// published values of the IAU Working Group on Cartographic Coordinates and
/// Rotational Elements (Archinal et al., *Report of the IAU Working Group on
/// Cartographic Coordinates and Rotational Elements: 2015*, Celestial
/// Mechanics and Dynamical Astronomy 130:22, 2018); any other body is
/// specified by its radii with [`Body::from_radii`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Body {
    /// Semi-major axis: the equatorial radius, metres.
    equatorial: f64,
    /// Semi-minor axis: the polar radius, metres.
    polar: f64,
    /// First eccentricity squared.
    e2: f64,
}

/// Why radii make no [`Body`].
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum BodyError {
    /// A radius is zero, negative, infinite or not a number.
    #[error("a body's radii must be finite and positive, got {equatorial} m and {polar} m")]
    NotPositive { equatorial: f64, polar: f64 },
    /// The polar radius exceeds the equatorial one: a prolate ellipsoid, which
    /// no body this engine draws has, and which the geodetic inversion is not
    /// verified on.
    #[error(
        "a polar radius ({polar} m) longer than the equatorial one ({equatorial} m) is refused"
    )]
    Prolate { equatorial: f64, polar: f64 },
}

impl Default for Body {
    /// The Earth.
    fn default() -> Self {
        Body::EARTH
    }
}

impl Body {
    /// The Earth: the WGS84 ellipsoid.
    pub const EARTH: Body = Body::with_flattening(WGS84_A, WGS84_F);

    /// The Moon: the IAU 2015 mean radius, 1 737.4 km, as a sphere (the
    /// report gives the Moon a sphere for its cartographic reference).
    pub const MOON: Body = Body::with_radii(1_737_400.0, 1_737_400.0);

    /// Mars: the IAU 2015 ellipsoid, 3 396.19 km at the equator and
    /// 3 376.20 km at the poles.
    pub const MARS: Body = Body::with_radii(3_396_190.0, 3_376_200.0);

    /// A body of the given radii, metres: its equatorial and polar radius.
    /// A sphere has both equal.
    pub fn from_radii(equatorial: f64, polar: f64) -> Result<Body, BodyError> {
        let positive = |r: f64| r.is_finite() && r > 0.0;
        if !positive(equatorial) || !positive(polar) {
            return Err(BodyError::NotPositive { equatorial, polar });
        }
        if polar > equatorial {
            return Err(BodyError::Prolate { equatorial, polar });
        }
        Ok(Body::with_radii(equatorial, polar))
    }

    /// The ellipsoid of a semi-major axis and a flattening, the way WGS84 is
    /// defined: the polar radius and the eccentricity are derived from them in
    /// the same operations, in the same order, as the WGS84 constants.
    const fn with_flattening(equatorial: f64, flattening: f64) -> Body {
        Body {
            equatorial,
            polar: equatorial * (1.0 - flattening),
            e2: flattening * (2.0 - flattening),
        }
    }

    /// The ellipsoid of two radii, unchecked: the published values keep their
    /// polar radius exactly as published.
    const fn with_radii(equatorial: f64, polar: f64) -> Body {
        let flattening = (equatorial - polar) / equatorial;
        Body {
            equatorial,
            polar,
            e2: flattening * (2.0 - flattening),
        }
    }

    /// The equatorial radius (semi-major axis), metres.
    pub fn equatorial_radius(&self) -> f64 {
        self.equatorial
    }

    /// The polar radius (semi-minor axis), metres.
    pub fn polar_radius(&self) -> f64 {
        self.polar
    }

    /// The radii along X, Y and Z of the body-fixed frame: equatorial,
    /// equatorial, polar.
    pub fn radii(&self) -> DVec3 {
        DVec3::new(self.equatorial, self.equatorial, self.polar)
    }

    /// The sphere inscribed in the body, centred on it: what hides the far
    /// side of the globe from an eye, conservatively (see [`Occluder`]).
    pub fn occluder(&self) -> Occluder {
        Occluder {
            center: DVec3::ZERO,
            radius: self.polar,
        }
    }

    /// Geodetic → body-fixed Cartesian.
    pub fn geodetic_to_ecef(&self, g: Geodetic) -> DVec3 {
        let (a, e2) = (self.equatorial, self.e2);
        let (sin_lat, cos_lat) = sin_cos(g.lat);
        let (sin_lon, cos_lon) = sin_cos(g.lon);
        // Prime vertical radius of curvature.
        let n = a / (1.0 - e2 * sin_lat * sin_lat).sqrt();
        DVec3::new(
            (n + g.height) * cos_lat * cos_lon,
            (n + g.height) * cos_lat * sin_lon,
            (n * (1.0 - e2) + g.height) * sin_lat,
        )
    }

    /// Body-fixed Cartesian → geodetic, iterative refinement from a
    /// Bowring-style start. Converges well below 1e-9 m for any point from
    /// the centre's vicinity to satellite altitudes.
    pub fn ecef_to_geodetic(&self, p: DVec3) -> Geodetic {
        let (a, b, e2) = (self.equatorial, self.polar, self.e2);
        let lon = atan2(p.y, p.x);
        let rho = (p.x * p.x + p.y * p.y).sqrt();

        // On the axis itself the iteration below divides zero by zero — `z / ρ`
        // and `n + h` are both infinite or zero — and lands at ±135° of
        // latitude, millions of metres up. A pole of a tile's mesh is exactly
        // there.
        if rho == 0.0 {
            return Geodetic {
                lon,
                lat: FRAC_PI_2.copysign(p.z),
                height: p.z.abs() - b,
            };
        }

        // Bowring's initial guess.
        let beta = atan2(p.z * a, rho * b);
        let (sin_b, cos_b) = sin_cos(beta);
        let ep2 = (a * a - b * b) / (b * b);
        let mut lat = atan2(p.z + ep2 * b * sin_b.powi(3), rho - e2 * a * cos_b.powi(3));

        // A few fixed-point iterations to drive the residual to f64 noise.
        for _ in 0..4 {
            let sin_lat = sin(lat);
            let n = a / (1.0 - e2 * sin_lat * sin_lat).sqrt();
            let h = rho / cos(lat) - n;
            lat = atan2(p.z / rho, 1.0 - e2 * n / (n + h));
        }
        let sin_lat = sin(lat);
        let n = a / (1.0 - e2 * sin_lat * sin_lat).sqrt();
        let height = if rho > 1.0 {
            rho / cos(lat) - n
        } else {
            // Near the poles cos(lat) ~ 0: use the Z form.
            p.z.abs() / sin_lat.abs() - n * (1.0 - e2)
        };
        Geodetic { lon, lat, height }
    }

    /// 3D Tiles `boundingVolume.region` on this body: west, south, east,
    /// north (radians), min height, max height (meters). Converts to an
    /// [`Obb`] in the body-fixed frame.
    ///
    /// Thin wrapper over [`Body::obb_from_rectangle`] taking the packed
    /// 6-float layout.
    pub fn region_to_obb(&self, region: &[f64; 6]) -> Obb {
        self.obb_from_rectangle(
            region[0], region[1], region[2], region[3], region[4], region[5],
        )
    }

    /// An oriented bounding box enclosing a geographic rectangle (radians) on
    /// this body's ellipsoid, extruded by `min_height`..`max_height` (meters).
    ///
    /// Modelled on the reference web client's construction, not ported: a
    /// tangent-plane fit for rectangles up to π wide, and a distinct
    /// equator-oriented construction beyond π (hemispheres and larger), so
    /// the box stays tight and correctly centered at every level — from a
    /// street tile to a whole hemisphere.
    pub fn obb_from_rectangle(
        &self,
        west: f64,
        south: f64,
        east: f64,
        north: f64,
        min_height: f64,
        max_height: f64,
    ) -> Obb {
        if east - west <= PI {
            self.obb_tangent(west, south, east, north, min_height, max_height)
        } else {
            self.obb_equatorial(west, south, east, north, min_height, max_height)
        }
    }

    /// A rectangle up to π wide: the box on the tangent plane at its centre.
    fn obb_tangent(
        &self,
        west: f64,
        south: f64,
        east: f64,
        north: f64,
        min_height: f64,
        max_height: f64,
    ) -> Obb {
        // Tangent plane at the rectangle center; axes = east/north/up there.
        let lon_center = (west + east) / 2.0;
        let lat_mid = (south + north) / 2.0;
        let origin = self.geodetic_to_ecef(Geodetic {
            lon: lon_center,
            lat: lat_mid,
            height: 0.0,
        });
        let frame = enu_frame(Geodetic {
            lon: lon_center,
            lat: lat_mid,
            height: 0.0,
        });
        let (east_ax, north_ax, up_ax) = (frame.col(0), frame.col(1), frame.col(2));

        // The equator sticks out farthest; align CW to it when straddling.
        let lat_center = if south < 0.0 && north > 0.0 {
            0.0
        } else {
            lat_mid
        };
        let at = |lon: f64, lat: f64, h: f64| {
            self.geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: h,
            })
        };
        // Projected (x, y) of a point onto the tangent plane.
        let proj = |p: DVec3| ((p - origin).dot(east_ax), (p - origin).dot(north_ax));

        let (_, nc_y) = proj(at(lon_center, north, max_height));
        let (nw_x, nw_y) = proj(at(west, north, max_height));
        let (cw_x, _) = proj(at(west, lat_center, max_height));
        let (sw_x, sw_y) = proj(at(west, south, max_height));
        let (_, sc_y) = proj(at(lon_center, south, max_height));

        let min_x = nw_x.min(cw_x).min(sw_x);
        let max_x = -min_x; // symmetrical
        let max_y = nw_y.max(nc_y);
        let min_y = sw_y.min(sc_y);

        // Min Z from the corners at min_height (they dip below the plane).
        let plane_dist = |p: DVec3| (p - origin).dot(up_ax);
        let min_z =
            plane_dist(at(west, north, min_height)).min(plane_dist(at(west, south, min_height)));
        let max_z = max_height; // plane touches the surface at height 0

        from_plane_extents(
            origin, east_ax, north_ax, up_ax, min_x, max_x, min_y, max_y, min_z, max_z,
        )
    }

    /// A rectangle wider than π: a plane at the center longitude and the
    /// latitude nearest the equator, rotating around Z — a better fit than a
    /// center-normal box.
    fn obb_equatorial(
        &self,
        west: f64,
        south: f64,
        east: f64,
        north: f64,
        min_height: f64,
        max_height: f64,
    ) -> Obb {
        let fully_above = south > 0.0;
        let fully_below = north < 0.0;
        let lat_nearest = if fully_above {
            south
        } else if fully_below {
            north
        } else {
            0.0
        };
        let center_lon = (west + east) / 2.0;

        let mut plane_origin = self.geodetic_to_ecef(Geodetic {
            lon: center_lon,
            lat: lat_nearest,
            height: max_height,
        });
        plane_origin.z = 0.0; // center on the equatorial plane
        let is_pole = plane_origin.x.abs() < 1e-10 && plane_origin.y.abs() < 1e-10;
        let plane_normal = if is_pole {
            DVec3::X
        } else {
            plane_origin.normalize()
        };
        let plane_y = DVec3::Z;
        let plane_x = plane_normal.cross(plane_y);

        let at = |lon: f64, lat: f64, h: f64| {
            self.geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: h,
            })
        };
        // Orthogonal projection onto the plane (point − (signed dist)·normal).
        let signed_dist = |p: DVec3| (p - plane_origin).dot(plane_normal);
        let project_onto = |p: DVec3| p - signed_dist(p) * plane_normal;

        let horizon = at(center_lon + FRAC_PI_2, lat_nearest, max_height);
        let max_x = (project_onto(horizon) - plane_origin).dot(plane_x);
        let min_x = -max_x;

        let max_y = at(
            0.0,
            north,
            if fully_below { min_height } else { max_height },
        )
        .z;
        let min_y = at(
            0.0,
            south,
            if fully_above { min_height } else { max_height },
        )
        .z;

        let far = at(east, lat_nearest, max_height);
        let min_z = signed_dist(far);
        let max_z = 0.0;

        from_plane_extents(
            plane_origin,
            plane_x,
            plane_y,
            plane_normal,
            min_x,
            max_x,
            min_y,
            max_y,
            min_z,
            max_z,
        )
    }
}

/// Geodetic → ECEF (EPSG:4978), on the Earth: [`Body::geodetic_to_ecef`] of
/// [`Body::EARTH`].
pub fn geodetic_to_ecef(g: Geodetic) -> DVec3 {
    Body::EARTH.geodetic_to_ecef(g)
}

/// ECEF → geodetic, on the Earth: [`Body::ecef_to_geodetic`] of
/// [`Body::EARTH`].
pub fn ecef_to_geodetic(p: DVec3) -> Geodetic {
    Body::EARTH.ecef_to_geodetic(p)
}

/// Local east/north/up unit vectors at a geodetic position.
///
/// The same on every [`Body`]: on an ellipsoid of revolution the geodetic
/// normal is a function of the geodetic latitude and longitude alone, so the
/// frame needs no radii.
pub fn enu_frame(g: Geodetic) -> DMat3 {
    let (sin_lat, cos_lat) = sin_cos(g.lat);
    let (sin_lon, cos_lon) = sin_cos(g.lon);
    let east = DVec3::new(-sin_lon, cos_lon, 0.0);
    let north = DVec3::new(-sin_lat * cos_lon, -sin_lat * sin_lon, cos_lat);
    let up = DVec3::new(cos_lat * cos_lon, cos_lat * sin_lon, sin_lat);
    DMat3::from_cols(east, north, up)
}

/// 3D Tiles `boundingVolume.region` on the Earth: [`Body::region_to_obb`] of
/// [`Body::EARTH`].
pub fn region_to_obb(region: &[f64; 6]) -> Obb {
    Body::EARTH.region_to_obb(region)
}

/// A geographic rectangle's box on the Earth: [`Body::obb_from_rectangle`]
/// of [`Body::EARTH`].
pub fn obb_from_rectangle(
    west: f64,
    south: f64,
    east: f64,
    north: f64,
    min_height: f64,
    max_height: f64,
) -> Obb {
    Body::EARTH.obb_from_rectangle(west, south, east, north, min_height, max_height)
}

/// Builds an [`Obb`] from a plane origin, three orthonormal axes, and the
/// box extents along each (Cesium `fromPlaneExtents`).
#[allow(clippy::too_many_arguments)]
fn from_plane_extents(
    origin: DVec3,
    x_axis: DVec3,
    y_axis: DVec3,
    z_axis: DVec3,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    min_z: f64,
    max_z: f64,
) -> Obb {
    let center_offset = DVec3::new(
        (min_x + max_x) / 2.0,
        (min_y + max_y) / 2.0,
        (min_z + max_z) / 2.0,
    );
    let scale = DVec3::new(
        (max_x - min_x) / 2.0,
        (max_y - min_y) / 2.0,
        (max_z - min_z) / 2.0,
    );
    let center =
        origin + x_axis * center_offset.x + y_axis * center_offset.y + z_axis * center_offset.z;
    Obb {
        center,
        half_axes: DMat3::from_cols(x_axis * scale.x, y_axis * scale.y, z_axis * scale.z),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A point on the axis is over a pole, at its distance from the centre
    /// less the polar radius — not three-quarters of a turn away.
    #[test]
    fn a_point_on_the_axis_is_over_a_pole() {
        for (z, lat) in [(-1.0, -FRAC_PI_2), (1.0, FRAC_PI_2)] {
            for height in [0.0, 120.0, -50.0] {
                let g = ecef_to_geodetic(DVec3::new(0.0, 0.0, z * (WGS84_B + height)));
                assert_eq!(g.lat, lat);
                assert!((g.height - height).abs() < 1e-6, "{g:?}");
            }
        }
    }

    fn round_trip(g: Geodetic) {
        let p = geodetic_to_ecef(g);
        let back = ecef_to_geodetic(p);
        let p2 = geodetic_to_ecef(back);
        let err = (p - p2).length();
        // 1e-9 m absolute near the surface; at satellite magnitudes the f64
        // ulp itself exceeds 1e-9, so scale with the position magnitude.
        let tol = 1e-9_f64.max(p.length() * 1e-15);
        assert!(err < tol, "round-trip error {err} m (tol {tol}) at {g:?}");
    }

    #[test]
    fn ecef_round_trips() {
        let cases = [
            Geodetic {
                lon: 0.0,
                lat: 0.0,
                height: 0.0,
            },
            Geodetic {
                lon: 1.0,
                lat: 0.5,
                height: 1000.0,
            },
            Geodetic {
                lon: -0.0087,
                lat: 0.7826,
                height: 12.0,
            }, // Bordeaux-ish
            Geodetic {
                lon: 2.5,
                lat: std::f64::consts::FRAC_PI_2 - 1e-4,
                height: 0.0,
            }, // near north pole
            Geodetic {
                lon: -2.0,
                lat: -std::f64::consts::FRAC_PI_2 + 1e-4,
                height: 100.0,
            }, // near south pole
            Geodetic {
                lon: 3.0,
                lat: -0.3,
                height: -100.0,
            }, // below ellipsoid
            Geodetic {
                lon: 0.1,
                lat: 0.0,
                height: 35_786_000.0,
            }, // GEO altitude
        ];
        for g in cases {
            round_trip(g);
        }
    }

    #[test]
    fn equator_reference_point() {
        let p = geodetic_to_ecef(Geodetic {
            lon: 0.0,
            lat: 0.0,
            height: 0.0,
        });
        assert!((p.x - WGS84_A).abs() < 1e-9);
        assert!(p.y.abs() < 1e-9 && p.z.abs() < 1e-9);
    }

    #[test]
    fn pole_reference_point() {
        let p = geodetic_to_ecef(Geodetic {
            lon: 0.0,
            lat: std::f64::consts::FRAC_PI_2,
            height: 0.0,
        });
        assert!((p.z - WGS84_B).abs() < 1e-6, "z = {}", p.z);
    }

    #[test]
    fn region_obb_encloses_samples() {
        // ~10 km x 10 km region near Bordeaux, 0..500 m height.
        let region = [-0.0102, 0.7820, -0.0073, 0.7833, 0.0, 500.0];
        let obb = region_to_obb(&region);
        // Every dense sample of the region must be inside (distance 0).
        for i in 0..=4 {
            for j in 0..=4 {
                for &height in &[0.0, 250.0, 500.0] {
                    let g = Geodetic {
                        lon: region[0] + (region[2] - region[0]) * i as f64 / 4.0,
                        lat: region[1] + (region[3] - region[1]) * j as f64 / 4.0,
                        height,
                    };
                    let d = obb.distance_to_point(geodetic_to_ecef(g));
                    assert!(d < 1.0, "sample {g:?} outside obb by {d} m");
                }
            }
        }
    }

    /// Containment must hold at ALL scales — including a hemisphere and the
    /// whole ellipsoid (the case `region_to_obb`'s old sampling fit broke on).
    #[test]
    fn obb_encloses_large_rectangles() {
        let cases: [[f64; 6]; 3] = [
            // Western hemisphere (width = π), pole to pole.
            [-PI, -FRAC_PI_2, 0.0, FRAC_PI_2, 0.0, 0.0],
            // Three-quarters around, mid latitudes (width = 1.5π > π branch).
            [-PI, -0.5, PI / 2.0, 0.5, 0.0, 1000.0],
            // The entire ellipsoid (width = 2π, height = π).
            [-PI, -FRAC_PI_2, PI, FRAC_PI_2, -500.0, 9000.0],
        ];
        for region in cases {
            let obb = region_to_obb(&region);
            let [w, s, e, n, min_h, max_h] = region;
            // Dense surface samples of the rectangle must all sit inside.
            for i in 0..=6 {
                for j in 0..=6 {
                    for &h in &[min_h, max_h] {
                        let g = Geodetic {
                            lon: w + (e - w) * i as f64 / 6.0,
                            lat: s + (n - s) * j as f64 / 6.0,
                            height: h,
                        };
                        let d = obb.distance_to_point(geodetic_to_ecef(g));
                        assert!(d < 1.0, "region {region:?}: sample outside obb by {d} m");
                    }
                }
            }
        }
    }

    #[test]
    fn whole_ellipsoid_obb_is_centered_at_origin() {
        // Cesium's "spans over half the ellipsoid" test: full globe → center
        // at the geocenter.
        let obb = region_to_obb(&[-PI, -FRAC_PI_2, PI, FRAC_PI_2, 0.0, 0.0]);
        assert!(obb.center.length() < 1.0, "center {:?}", obb.center);
    }

    // ---- Bodies -----------------------------------------------------------

    use std::f64::consts::TAU;

    /// The Earth body is WGS84 to the bit: the radii and the eccentricity it
    /// computes with are the very numbers the constants gave, so every free
    /// function, now the Earth's method, returns what it returned before.
    #[test]
    fn the_earth_body_is_wgs84_to_the_bit() {
        let earth = Body::EARTH;
        assert_eq!(earth.equatorial_radius().to_bits(), WGS84_A.to_bits());
        assert_eq!(earth.polar_radius().to_bits(), WGS84_B.to_bits());
        let e2 = WGS84_F * (2.0 - WGS84_F);
        assert_eq!(earth.e2.to_bits(), e2.to_bits());
        assert_eq!(Body::default(), Body::EARTH);
    }

    /// The free functions are the Earth's: the same bits for the same input,
    /// over the surface, the poles, the axis, below the ground and far out.
    #[test]
    fn the_free_functions_are_the_earth_s() {
        for i in 0..=12 {
            for j in 0..=12 {
                for height in [-430.0, 0.0, 8_848.0, 35_786_000.0] {
                    let g = Geodetic {
                        lon: -PI + TAU * i as f64 / 12.0,
                        lat: -FRAC_PI_2 + PI * j as f64 / 12.0,
                        height,
                    };
                    let p = geodetic_to_ecef(g);
                    let q = Body::EARTH.geodetic_to_ecef(g);
                    assert_eq!(
                        p.to_array().map(f64::to_bits),
                        q.to_array().map(f64::to_bits)
                    );
                    let back = ecef_to_geodetic(p);
                    let back_body = Body::EARTH.ecef_to_geodetic(p);
                    assert_eq!(back.lat.to_bits(), back_body.lat.to_bits(), "{g:?}");
                    assert_eq!(back.height.to_bits(), back_body.height.to_bits(), "{g:?}");
                }
            }
        }
        let region = [-0.0102, 0.7820, -0.0073, 0.7833, 0.0, 500.0];
        assert_eq!(region_to_obb(&region), Body::EARTH.region_to_obb(&region));
    }

    /// The published values, as published: the Moon a sphere of 1 737.4 km,
    /// Mars 3 396.19 km by 3 376.20 km — and the radii make the same body as
    /// the constant.
    #[test]
    fn the_published_bodies_keep_their_radii() {
        assert_eq!(Body::MOON.radii(), DVec3::splat(1_737_400.0));
        assert_eq!(Body::MOON.e2, 0.0);
        assert_eq!(
            Body::MARS.radii(),
            DVec3::new(3_396_190.0, 3_396_190.0, 3_376_200.0)
        );
        assert_eq!(Body::from_radii(3_396_190.0, 3_376_200.0), Ok(Body::MARS));
        assert_eq!(Body::from_radii(1_737_400.0, 1_737_400.0), Ok(Body::MOON));
    }

    /// Radii that make no ellipsoid this engine draws are refused, with the
    /// reason: zero, negative, infinite, not a number, prolate.
    #[test]
    fn radii_that_make_no_body_are_refused() {
        for (equatorial, polar) in [
            (0.0, 0.0),
            (-1.0, 1.0),
            (1.0, -1.0),
            (f64::INFINITY, 1.0),
            (1.0, f64::NAN),
        ] {
            assert!(
                matches!(
                    Body::from_radii(equatorial, polar),
                    Err(BodyError::NotPositive { .. })
                ),
                "{equatorial} {polar}"
            );
        }
        assert!(matches!(
            Body::from_radii(1_000.0, 1_001.0),
            Err(BodyError::Prolate { .. })
        ));
    }

    const OTHER_BODIES: [Body; 2] = [Body::MOON, Body::MARS];

    /// On the Moon and on Mars a place round-trips as tightly as on the
    /// Earth, from below the ground to far out, poles included.
    #[test]
    fn on_every_body_a_place_round_trips() {
        for body in OTHER_BODIES {
            for (lon, lat, height) in [
                (0.0, 0.0, 0.0),
                (1.0, 0.5, 1_000.0),
                (2.5, FRAC_PI_2 - 1e-4, 0.0),
                (-2.0, -FRAC_PI_2 + 1e-4, 100.0),
                (3.0, -0.3, -2_000.0),
                (0.1, 0.0, 20_000_000.0),
            ] {
                let g = Geodetic { lon, lat, height };
                let p = body.geodetic_to_ecef(g);
                let back = body.ecef_to_geodetic(p);
                let err = (p - body.geodetic_to_ecef(back)).length();
                let tol = 1e-9_f64.max(p.length() * 1e-15);
                assert!(err < tol, "{body:?}: round trip off by {err} m at {g:?}");
                assert!(
                    (back.height - height).abs() < 1e-3,
                    "{body:?} {g:?} {back:?}"
                );
            }
        }
    }

    /// The ground at height zero is the body's surface, not the Earth's: on
    /// the Moon every place is 1 737.4 km from the centre, and on Mars the
    /// equator is at the equatorial radius and the poles at the polar one —
    /// where the Earth's conversion would put them thousands of kilometres
    /// underground.
    #[test]
    fn the_surface_is_the_body_s() {
        for i in 0..=8 {
            for j in 0..=8 {
                let g = Geodetic {
                    lon: -PI + TAU * i as f64 / 8.0,
                    lat: -FRAC_PI_2 + PI * j as f64 / 8.0,
                    height: 0.0,
                };
                let p = Body::MOON.geodetic_to_ecef(g);
                assert!(
                    (p.length() - 1_737_400.0).abs() < 1e-6,
                    "{g:?}: {}",
                    p.length()
                );
                assert!(ecef_to_geodetic(p).height < -4_000_000.0);
            }
        }
        let at = |lat: f64| {
            Body::MARS.geodetic_to_ecef(Geodetic {
                lon: 0.3,
                lat,
                height: 0.0,
            })
        };
        assert!((at(0.0).length() - 3_396_190.0).abs() < 1e-6);
        assert!((at(FRAC_PI_2).z - 3_376_200.0).abs() < 1e-6);
        assert!((at(-FRAC_PI_2).z + 3_376_200.0).abs() < 1e-6);
    }

    /// A point on the axis of another body is over its pole, at its distance
    /// from the centre less that body's polar radius.
    #[test]
    fn on_every_body_a_point_on_the_axis_is_over_a_pole() {
        for body in OTHER_BODIES {
            for (z, lat) in [(-1.0, -FRAC_PI_2), (1.0, FRAC_PI_2)] {
                let g =
                    body.ecef_to_geodetic(DVec3::new(0.0, 0.0, z * (body.polar_radius() + 120.0)));
                assert_eq!(g.lat, lat);
                assert!((g.height - 120.0).abs() < 1e-6, "{body:?} {g:?}");
            }
        }
    }

    /// A region of another body is boxed on that body: every sample of it is
    /// inside, from a small rectangle to the whole body, and the whole body's
    /// box is centred on the body and no larger than it — not an Earth-sized
    /// box around a Moon.
    #[test]
    fn on_every_body_a_region_is_boxed_on_it() {
        let regions: [[f64; 6]; 4] = [
            [0.30, -0.20, 0.31, -0.19, -500.0, 2_000.0],
            [-PI, -FRAC_PI_2, 0.0, FRAC_PI_2, 0.0, 0.0],
            [-PI, -0.5, PI / 2.0, 0.5, 0.0, 1_000.0],
            [-PI, -FRAC_PI_2, PI, FRAC_PI_2, -9_000.0, 21_000.0],
        ];
        for body in OTHER_BODIES {
            for region in regions {
                let obb = body.region_to_obb(&region);
                let [w, s, e, n, min_h, max_h] = region;
                for i in 0..=6 {
                    for j in 0..=6 {
                        for h in [min_h, max_h] {
                            let g = Geodetic {
                                lon: w + (e - w) * i as f64 / 6.0,
                                lat: s + (n - s) * j as f64 / 6.0,
                                height: h,
                            };
                            let d = obb.distance_to_point(body.geodetic_to_ecef(g));
                            assert!(d < 1.0, "{body:?} {region:?}: {g:?} outside by {d} m");
                        }
                    }
                }
            }
            let whole = body.region_to_obb(&regions[3]);
            assert!(
                whole.center.length() < 1.0,
                "{body:?}: centre {:?}",
                whole.center
            );
            let reach = body.equatorial_radius() + regions[3][5];
            for k in 0..3 {
                let half = whole.half_axes.col(k).length();
                assert!(half <= reach * 1.000_001, "{body:?}: half axis {half} m");
            }
        }
    }

    /// What hides the far side is the sphere inscribed in the body.
    #[test]
    fn the_occluder_is_the_inscribed_sphere() {
        for body in [Body::EARTH, Body::MOON, Body::MARS] {
            let occluder = body.occluder();
            assert_eq!(occluder.center, DVec3::ZERO);
            assert_eq!(occluder.radius, body.polar_radius());
        }
    }
}
