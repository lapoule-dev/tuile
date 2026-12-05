// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The reference systems the bake reads, by EPSG code, and only those.
//!
//! A raster in any other system is refused, naming the code: a wrong
//! projection is a visible shift between relief and imagery, so none is
//! guessed. What is taken:
//!
//! | EPSG | system | used for |
//! |---|---|---|
//! | 4326, 4258 | geographic, degrees (WGS 84; ETRS89) | Copernicus DEM, a global base image |
//! | 2154 | RGF93 / Lambert-93 | BD ORTHO (France) |
//! | 25829, 25830, 25831 | ETRS89 / UTM 29N, 30N, 31N | PNOA (Spain) |
//! | 32629, 32630, 32631 | WGS 84 / UTM 29N, 30N, 31N | |
//!
//! Only the **forward** projection is written (longitude and latitude to the
//! system's plane): the bake walks output pixels and asks the input where each
//! lies. All of them are computed on the GRS80 ellipsoid. WGS 84 differs from
//! it in the flattening by 1.4e-11 relative (about 0.1 mm on the ground), and
//! ETRS89 follows the Eurasian plate while WGS 84 is current: the two agree to
//! about a metre in Europe today, which is under the resolution of every
//! source the corridor uses, and is why 4258 is read as 4326.
//!
//! The formulas are Snyder's (*Map Projections: a Working Manual*): the
//! Lambert conformal conic with two standard parallels (equations 15-9 to
//! 15-11 and 14-15), and the transverse Mercator in Krüger's series of the
//! fourth order in the third flattening (millimetres within a zone). Both are
//! tested against Snyder's own worked examples and against invariants
//! (scale one on the standard parallels; the central meridian's arc length).

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

/// An ellipsoid: semi-major axis (m) and inverse flattening.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ellipsoid {
    pub a: f64,
    pub inv_f: f64,
}

/// GRS80: ETRS89 and RGF93's, and what every system here is computed on.
pub const GRS80: Ellipsoid = Ellipsoid {
    a: 6_378_137.0,
    inv_f: 298.257_222_101,
};

impl Ellipsoid {
    fn f(&self) -> f64 {
        1.0 / self.inv_f
    }

    /// The first eccentricity squared.
    pub fn e2(&self) -> f64 {
        let f = self.f();
        f * (2.0 - f)
    }
}

/// A reference system the bake can read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Crs {
    /// Longitude and latitude, degrees (x east, y north).
    Geographic,
    /// A Lambert conformal conic, two standard parallels.
    Lambert(Lambert),
    /// A transverse Mercator.
    Utm(TransverseMercator),
}

/// A Lambert conformal conic's defining parameters, degrees and metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lambert {
    pub ellipsoid: Ellipsoid,
    pub lat1: f64,
    pub lat2: f64,
    pub lat0: f64,
    pub lon0: f64,
    pub false_easting: f64,
    pub false_northing: f64,
}

/// A transverse Mercator's defining parameters, degrees and metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransverseMercator {
    pub ellipsoid: Ellipsoid,
    pub lon0: f64,
    pub scale: f64,
    pub false_easting: f64,
    pub false_northing: f64,
}

/// RGF93 / Lambert-93 (EPSG:2154).
pub const LAMBERT_93: Lambert = Lambert {
    ellipsoid: GRS80,
    lat1: 49.0,
    lat2: 44.0,
    lat0: 46.5,
    lon0: 3.0,
    false_easting: 700_000.0,
    false_northing: 6_600_000.0,
};

impl Crs {
    /// The system of an EPSG code, or a refusal that names it.
    pub fn from_epsg(code: u32) -> Result<Self, String> {
        match code {
            4326 | 4258 => Ok(Self::Geographic),
            2154 => Ok(Self::Lambert(LAMBERT_93)),
            25829..=25831 | 32629..=32631 => {
                let zone = (code % 100) as u8;
                Ok(Self::Utm(TransverseMercator::utm(zone, true)))
            }
            other => Err(format!(
                "EPSG:{other} is not a reference system the bake reads (4326, 4258, 2154, \
                 25829-25831, 32629-32631)"
            )),
        }
    }

    /// Longitude and latitude (degrees) to the system's plane: degrees for a
    /// geographic system, metres for the others.
    pub fn forward(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        match self {
            Self::Geographic => (lon_deg, lat_deg),
            Self::Lambert(l) => l.forward(lon_deg, lat_deg),
            Self::Utm(t) => t.forward(lon_deg, lat_deg),
        }
    }

    /// Whether one unit of the system is a degree.
    pub fn is_geographic(&self) -> bool {
        matches!(self, Self::Geographic)
    }
}

impl TransverseMercator {
    /// UTM zone `zone` (1 to 60), northern hemisphere, on GRS80.
    pub fn utm(zone: u8, north: bool) -> Self {
        Self {
            ellipsoid: GRS80,
            lon0: f64::from(zone) * 6.0 - 183.0,
            scale: 0.9996,
            false_easting: 500_000.0,
            false_northing: if north { 0.0 } else { 10_000_000.0 },
        }
    }

    /// Krüger's series, fourth order: Karney (2011) eq. 8-13 with the
    /// coefficients of the third flattening `n`.
    pub fn forward(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        let f = 1.0 / self.ellipsoid.inv_f;
        let n = f / (2.0 - f);
        let (n2, n3, n4) = (n * n, n * n * n, n * n * n * n);
        let big_a = self.ellipsoid.a / (1.0 + n) * (1.0 + n2 / 4.0 + n4 / 64.0);
        let alpha = [
            n / 2.0 - 2.0 / 3.0 * n2 + 5.0 / 16.0 * n3 + 41.0 / 180.0 * n4,
            13.0 / 48.0 * n2 - 3.0 / 5.0 * n3 + 557.0 / 1440.0 * n4,
            61.0 / 240.0 * n3 - 103.0 / 140.0 * n4,
            49561.0 / 161280.0 * n4,
        ];
        let phi = lat_deg.to_radians();
        let dlon = (lon_deg - self.lon0).to_radians();
        // Conformal latitude through its tangent.
        let k = 2.0 * n.sqrt() / (1.0 + n);
        let s = phi.sin();
        let t = (s.atanh() - k * (k * s).atanh()).sinh();
        let xi0 = (t / dlon.cos()).atan();
        let eta0 = (dlon.sin() / (1.0 + t * t).sqrt()).atanh();
        let (mut xi, mut eta) = (xi0, eta0);
        for (j, a) in alpha.iter().enumerate() {
            let m = 2.0 * (j + 1) as f64;
            xi += a * (m * xi0).sin() * (m * eta0).cosh();
            eta += a * (m * xi0).cos() * (m * eta0).sinh();
        }
        (
            self.false_easting + self.scale * big_a * eta,
            self.false_northing + self.scale * big_a * xi,
        )
    }
}

impl Lambert {
    fn m(&self, phi: f64) -> f64 {
        let e2 = self.ellipsoid.e2();
        phi.cos() / (1.0 - e2 * phi.sin().powi(2)).sqrt()
    }

    fn t(&self, phi: f64) -> f64 {
        let e = self.ellipsoid.e2().sqrt();
        let es = e * phi.sin();
        (FRAC_PI_4 - phi / 2.0).tan() / ((1.0 - es) / (1.0 + es)).powf(e / 2.0)
    }

    /// Snyder 15-9 to 15-11 and 14-15.
    pub fn forward(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        let (p1, p2, p0) = (
            self.lat1.to_radians(),
            self.lat2.to_radians(),
            self.lat0.to_radians(),
        );
        let (m1, m2) = (self.m(p1), self.m(p2));
        let (t1, t2, t0) = (self.t(p1), self.t(p2), self.t(p0));
        let n = if (p1 - p2).abs() < 1e-12 {
            p1.sin()
        } else {
            (m1.ln() - m2.ln()) / (t1.ln() - t2.ln())
        };
        let big_f = m1 / (n * t1.powf(n));
        let a = self.ellipsoid.a;
        let rho0 = a * big_f * t0.powf(n);
        let phi = lat_deg
            .to_radians()
            .clamp(-FRAC_PI_2 + 1e-12, FRAC_PI_2 - 1e-12);
        let rho = a * big_f * self.t(phi).powf(n);
        let theta = n * (lon_deg - self.lon0).to_radians();
        (
            self.false_easting + rho * theta.sin(),
            self.false_northing + rho0 - rho * theta.cos(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLARKE_1866: Ellipsoid = Ellipsoid {
        a: 6_378_206.4,
        inv_f: 294.978_698_2,
    };

    /// Snyder p. 269: φ 40°30'N, λ 73°30'W, λ0 75°W, k0 0.9996, Clarke 1866:
    /// x = 127 106.5 m, y = 4 484 124.4 m.
    #[test]
    fn transverse_mercator_matches_snyders_worked_example() {
        let tm = TransverseMercator {
            ellipsoid: CLARKE_1866,
            lon0: -75.0,
            scale: 0.9996,
            false_easting: 0.0,
            false_northing: 0.0,
        };
        let (x, y) = tm.forward(-73.5, 40.5);
        assert!((x - 127_106.5).abs() < 0.2, "x {x}");
        assert!((y - 4_484_124.4).abs() < 0.2, "y {y}");
    }

    /// On the central meridian the northing is `k0` times the meridian's arc
    /// length, from the closed series in the eccentricity: an independent
    /// formula from the one the projection uses. The reference series stops at
    /// the sixth power of the eccentricity, whose omitted term is about 8 mm at
    /// 80 degrees (measured: 8.2 mm): the tolerance is 15 mm.
    #[test]
    fn transverse_mercator_on_its_central_meridian_is_the_arc_length() {
        let tm = TransverseMercator::utm(30, true);
        let (a, e2) = (GRS80.a, GRS80.e2());
        let (e4, e6) = (e2 * e2, e2 * e2 * e2);
        for lat in [0.0f64, 10.0, 42.9, 60.0, 80.0] {
            let p = lat.to_radians();
            let arc = a
                * (1.0 - e2)
                * ((1.0 + 0.75 * e2 + 45.0 / 64.0 * e4 + 175.0 / 256.0 * e6) * p
                    - (3.0 / 8.0 * e2 + 15.0 / 32.0 * e4 + 525.0 / 1024.0 * e6) * (2.0 * p).sin()
                    + (15.0 / 256.0 * e4 + 105.0 / 1024.0 * e6) * (4.0 * p).sin()
                    - 35.0 / 3072.0 * e6 * (6.0 * p).sin());
            let (x, y) = tm.forward(-3.0, lat);
            assert!((x - 500_000.0).abs() < 1e-6, "{lat}: x {x}");
            assert!(
                (y - 0.9996 * arc).abs() < 1.5e-2,
                "{lat}: y {y} against {}",
                0.9996 * arc
            );
        }
    }

    #[test]
    fn utm_has_its_false_origin_and_hemisphere() {
        let (x, y) = TransverseMercator::utm(31, true).forward(3.0, 0.0);
        assert!((x - 500_000.0).abs() < 1e-6 && y.abs() < 1e-6);
        let (_, y) = TransverseMercator::utm(31, false).forward(3.0, 0.0);
        assert!((y - 10_000_000.0).abs() < 1e-6);
    }

    /// Snyder p. 296: standard parallels 33° and 45°N, origin 23°N 96°W,
    /// Clarke 1866; φ 35°N λ 75°W: x = 1 894 410.9 m, y = 1 564 649.5 m.
    #[test]
    fn lambert_matches_snyders_worked_example() {
        let l = Lambert {
            ellipsoid: CLARKE_1866,
            lat1: 33.0,
            lat2: 45.0,
            lat0: 23.0,
            lon0: -96.0,
            false_easting: 0.0,
            false_northing: 0.0,
        };
        let (x, y) = l.forward(-75.0, 35.0);
        assert!((x - 1_894_410.9).abs() < 0.5, "x {x}");
        assert!((y - 1_564_649.5).abs() < 0.5, "y {y}");
    }

    #[test]
    fn lambert_93_has_its_origin_and_a_vertical_central_meridian() {
        let (x, y) = LAMBERT_93.forward(3.0, 46.5);
        assert!(
            (x - 700_000.0).abs() < 1e-6 && (y - 6_600_000.0).abs() < 1e-6,
            "{x} {y}"
        );
        for lat in [42.0, 44.0, 49.0, 51.0] {
            assert!((LAMBERT_93.forward(3.0, lat).0 - 700_000.0).abs() < 1e-6);
        }
        // North is up: y grows with latitude, x with longitude.
        assert!(LAMBERT_93.forward(3.0, 47.0).1 > y);
        assert!(LAMBERT_93.forward(3.5, 46.5).0 > x);
    }

    /// Scale is one on a standard parallel: a short arc of the parallel
    /// measures what it does on the ellipsoid, `a cosφ / √(1 − e² sin²φ) Δλ`.
    #[test]
    fn lambert_93_has_scale_one_on_its_standard_parallels() {
        let e2 = GRS80.e2();
        for lat in [44.0f64, 49.0] {
            let (x0, y0) = LAMBERT_93.forward(2.0, lat);
            let (x1, y1) = LAMBERT_93.forward(2.001, lat);
            let plane = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
            let p = lat.to_radians();
            let ground =
                GRS80.a * p.cos() / (1.0 - e2 * p.sin().powi(2)).sqrt() * 0.001f64.to_radians();
            assert!(
                (plane / ground - 1.0).abs() < 2e-7,
                "{lat}: {}",
                plane / ground
            );
        }
    }

    #[test]
    fn a_system_the_bake_does_not_read_is_refused_by_code() {
        for code in [4326, 4258, 2154, 25830, 32631] {
            assert!(Crs::from_epsg(code).is_ok(), "{code}");
        }
        for code in [3857, 27572, 25832, 4979] {
            let e = Crs::from_epsg(code).expect_err("refused");
            assert!(e.contains(&format!("EPSG:{code}")), "{e}");
        }
    }
}
