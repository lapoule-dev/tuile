// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Astronomical refraction, from the medium: how much a body is seen above
//! where it is, for an eye at any height — worked out by tracing rays in
//! f64 through the air's own density, never by a sea-level formula.
//!
//! The air's refractivity `n − 1` follows its density (Gladstone-Dale): the
//! medium's [`AtmosphereParams::refractivity`] at the ground, falling
//! exponentially over [`AtmosphereParams::refractivity_scale_height`] —
//! the density's own near the ground, where the bending is made, longer
//! than the scattering column's 8 km because the air cools with height
//! (`1/(g M/(R T) − Γ/T)`, some 10 km under a lapse of 6.5 K/km) — nought
//! past the air's top. A ray in a spherically symmetric medium keeps
//! Bouguer's invariant `n(r) r sin z`; its whole bending from the eye out
//! of the air is the quadrature
//!
//! `R = ∫ (−d ln n / dr) k / √(n² r² − k²) dr`,  `k = n(r₀) r₀ cos a`,
//!
//! from the eye (a ray looking up) or from its lowest point (a ray from an
//! eye high up looking under its horizontal, which comes down to a tangent
//! and climbs out again), the square root's zero taken out by `r = r_low +
//! s²`. The Earth's air, Bennett's 34.5′ at the horizon at sea level, and an
//! airless world none: one law, the medium's.
//!
//! [`RefractionTable`] holds it for one eye height, a table of the apparent
//! elevation's refraction, dense about the horizon — what a frame's sky is
//! drawn by (`sky_seen`: each pixel's line of sight turned to where the
//! light it sees comes from, so a disc on the horizon is flattened and
//! lifted, and the stars with it).

use crate::hillaire::LUT_RADIUS;
use crate::params::AtmosphereParams;

/// The refractivity `n − 1` of the Earth's air at the ground, and the
/// height it falls by e over: the mean atmosphere Bennett's formula is
/// stated for (10 °C, 101.0 kPa), fitted to it — 2.87·10⁻⁴, against Ciddor
/// 1996's 2.83·10⁻⁴ for dry air at 550 nm at that temperature and
/// pressure, and 9.6 km. With them the table is Bennett's within 0.21′ at
/// the horizon and 0.03′ from 1° up (the tests below).
pub const AIR_REFRACTIVITY: f64 = crate::air_defaults::MEDIUM_REFRACTION_REFRACTIVITY;
pub const AIR_REFRACTIVITY_SCALE_HEIGHT: f64 =
    crate::air_defaults::MEDIUM_REFRACTION_SCALE_HEIGHT_M;

/// How many apparent elevations a table holds.
pub const TABLE_SIZE: usize = 256;

/// The refraction of the medium `params` for an eye `height` metres over
/// the ground, its line of sight `apparent` radians over its horizontal:
/// how much higher a body is seen than it is, radians. `None` for a line
/// of sight that meets the ground.
pub fn refraction(params: &AtmosphereParams, height: f64, apparent: f64) -> Option<f64> {
    let n0 = params.refractivity;
    if n0 <= 0.0 {
        return Some(0.0);
    }
    let big_r = LUT_RADIUS;
    let scale = params.refractivity_scale_height;
    let top = big_r + params.thickness;
    // n − 1 at radius `r`: one exponential, which the index and its
    // gradient share.
    let excess = |r: f64| {
        if r >= top {
            0.0
        } else {
            n0 * (-(r - big_r).max(0.0) / scale).exp()
        }
    };
    let r0 = big_r + height.max(0.0);
    if r0 >= top {
        return Some(0.0);
    }
    let k = (1.0 + excess(r0)) * r0 * apparent.cos();
    // Where the ray is lowest: the eye, for a ray looking up; else the
    // tangent, where n r = k, found by bisection (n r grows with r): 64
    // halvings bring a span of a hundred kilometres under the f64's
    // resolution at the Earth's radius.
    let low = if apparent >= 0.0 {
        r0
    } else {
        let (mut lo, mut hi) = (big_r, r0);
        if (1.0 + excess(lo)) * lo > k {
            // Under the ground's radius already: the ray meets the ground.
            return None;
        }
        for _ in 0..64 {
            let mid = 0.5 * (lo + hi);
            if (1.0 + excess(mid)) * mid < k {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        hi
    };
    // ∫ from `low` to `to` of the bending, `r = low + s²`: the integrand,
    // smooth in `s` (the root's zero taken out), by Gauss-Legendre.
    let leg = |to: f64| -> f64 {
        let half = 0.5 * (to - low).max(0.0).sqrt();
        gauss_legendre()
            .iter()
            .map(|&(x, w)| {
                let s = half * (x + 1.0);
                let r = low + s * s;
                let e = excess(r);
                let nr = (1.0 + e) * r;
                let root = (nr * nr - k * k).max(1e-30).sqrt();
                // −d ln n / dr.
                let gradient = e / scale / (1.0 + e);
                w * gradient * k / root * 2.0 * s
            })
            .sum::<f64>()
            * half
    };
    Some(if apparent >= 0.0 {
        leg(top)
    } else {
        // Down to the tangent, and from it out of the air.
        leg(r0) + leg(top)
    })
}

/// How many nodes each leg of the bending's quadrature takes. Thirty-two:
/// against a midpoint rule of twenty thousand steps, a thousandth of an
/// arcminute at worst, on a ray grazing the sea — where the six hundred
/// midpoints this replaced were out by seven thousandths — and a table
/// built some fifteen times faster: the frame's uniform builds one for its
/// eye every frame.
const QUADRATURE_NODES: usize = 32;

/// The Gauss-Legendre nodes and weights on [−1, 1], worked out once by
/// Newton's method on the Legendre polynomial.
fn gauss_legendre() -> &'static [(f64, f64); QUADRATURE_NODES] {
    static NODES: std::sync::OnceLock<[(f64, f64); QUADRATURE_NODES]> = std::sync::OnceLock::new();
    NODES.get_or_init(|| {
        let n = QUADRATURE_NODES;
        let mut out = [(0.0, 0.0); QUADRATURE_NODES];
        for (i, node) in out.iter_mut().enumerate() {
            let mut x = (std::f64::consts::PI * (i as f64 + 0.75) / (n as f64 + 0.5)).cos();
            let mut slope = 1.0;
            for _ in 0..100 {
                let (mut p0, mut p1) = (1.0, x);
                for k in 2..=n {
                    let k = k as f64;
                    (p0, p1) = (p1, ((2.0 * k - 1.0) * x * p1 - (k - 1.0) * p0) / k);
                }
                slope = n as f64 * (x * p1 - p0) / (x * x - 1.0);
                let dx = p1 / slope;
                x -= dx;
                if dx.abs() < 1e-15 {
                    break;
                }
            }
            *node = (x, 2.0 / ((1.0 - x * x) * slope * slope));
        }
        out
    })
}

/// The refraction for one eye height, tabulated by apparent elevation:
/// [`TABLE_SIZE`] values from `lowest` (under the horizon, as far as a
/// line of sight can see the sky) to the zenith, packed towards the
/// horizon as `elevation = lowest + (π/2 − lowest) u²`, `u` from 0 to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct RefractionTable {
    /// The apparent elevation of the table's first entry, radians.
    pub lowest: f64,
    /// Each entry's refraction, radians.
    pub values: Vec<f64>,
}

impl RefractionTable {
    /// The medium's refraction for an eye `height` metres up. Lines of
    /// sight that meet the ground take the value of the lowest that does
    /// not: the sky is not drawn there, the table stays continuous.
    pub fn new(params: &AtmosphereParams, height: f64) -> Self {
        let h = height.max(0.0);
        let r0 = LUT_RADIUS + h;
        // The geometric horizon's dip and a degree past it.
        let dip = (LUT_RADIUS / r0).min(1.0).acos();
        let lowest = -dip - 1f64.to_radians();
        let mut values = vec![0.0; TABLE_SIZE];
        let mut first_seen = None;
        for (i, v) in values.iter_mut().enumerate() {
            let u = i as f64 / (TABLE_SIZE - 1) as f64;
            let a = Self::elevation_at(lowest, u);
            if let Some(r) = refraction(params, h, a) {
                *v = r;
                first_seen.get_or_insert(i);
            }
        }
        if let Some(i) = first_seen {
            let r = values[i];
            for v in &mut values[..i] {
                *v = r;
            }
        }
        Self { lowest, values }
    }

    fn elevation_at(lowest: f64, u: f64) -> f64 {
        lowest + (std::f64::consts::FRAC_PI_2 - lowest) * u * u
    }

    /// The refraction at apparent elevation `apparent`, radians, between
    /// the table's entries.
    pub fn at(&self, apparent: f64) -> f64 {
        let span = std::f64::consts::FRAC_PI_2 - self.lowest;
        let u = ((apparent - self.lowest) / span).clamp(0.0, 1.0).sqrt();
        let x = u * (TABLE_SIZE - 1) as f64;
        let i = (x.floor() as usize).min(TABLE_SIZE - 2);
        let f = x - i as f64;
        self.values[i] * (1.0 - f) + self.values[i + 1] * f
    }

    /// The true elevation of a body seen at `apparent`.
    pub fn true_of(&self, apparent: f64) -> f64 {
        apparent - self.at(apparent)
    }

    /// The apparent elevation of a body truly at `true_elevation`: the
    /// inverse of [`Self::true_of`], by a few fixed-point steps.
    pub fn apparent_of(&self, true_elevation: f64) -> f64 {
        let mut a = true_elevation;
        for _ in 0..30 {
            a = true_elevation + self.at(a);
        }
        a
    }
}

/// Heights of the [`RefractionField`]: rows from the ground to the air's
/// top, packed towards the ground as `height = top v²`.
pub const FIELD_HEIGHTS: usize = 24;

/// True elevations a row of the [`RefractionField`] holds, packed towards
/// the row's horizon as the eye's table is.
pub const FIELD_ELEVATIONS: usize = 64;

/// How far under a row's geometric horizon its first true elevation lies:
/// past the lowest sun a point at that height still sees, lifted.
pub const FIELD_MARGIN_DEG: f64 = 2.0;

/// The geometric horizon's dip from `height` metres over the tables'
/// ground, radians: written without the cancellation of `acos(R/(R+h))`,
/// as the shaders write it.
pub fn dip(height: f64) -> f64 {
    let h = height.max(0.0);
    (h * (2.0 * LUT_RADIUS + h)).sqrt().atan2(LUT_RADIUS)
}

/// The medium's refraction for every height the light reaches: how much a
/// body truly at an elevation is lifted for a point at any height over the
/// ground — a ground fragment, a sample of the air's march — where the
/// eye's [`RefractionTable`] holds one height and is read the other way
/// (from the apparent elevation).
///
/// [`FIELD_HEIGHTS`] rows, each the lift `apparent − true` at
/// [`FIELD_ELEVATIONS`] true elevations from under that row's horizon to
/// the zenith; between rows the field is read at the same elevation over
/// each row's own horizon, so that the steep lift of a body grazing a
/// point's horizon is followed down the heights rather than smeared
/// across them. Each row is the eye's table at that height, inverted.
/// Built once for a medium; read bilinearly, continuous in both.
#[derive(Debug, Clone, PartialEq)]
pub struct RefractionField {
    /// The height of the last row, metres: the air's top.
    pub top: f64,
    /// The lifts, radians, row by row from the ground.
    pub lifts: Vec<f64>,
}

impl RefractionField {
    /// The field of `params`' medium. Some 20 ms: built once for a medium
    /// ([`Self::of`]), never a frame.
    pub fn new(params: &AtmosphereParams) -> Self {
        let top = params.thickness.max(1.0);
        let mut lifts = Vec::with_capacity(FIELD_HEIGHTS * FIELD_ELEVATIONS);
        for k in 0..FIELD_HEIGHTS {
            let h = Self::row_height(top, k);
            let table = RefractionTable::new(params, h);
            let lowest = Self::lowest(h);
            for j in 0..FIELD_ELEVATIONS {
                let u = j as f64 / (FIELD_ELEVATIONS - 1) as f64;
                let e = RefractionTable::elevation_at(lowest, u);
                lifts.push(table.apparent_of(e) - e);
            }
        }
        Self { top, lifts }
    }

    /// The field of `params`' medium, built at its first asking and kept:
    /// a frame's uniform reads it without tracing a ray.
    pub fn of(params: &AtmosphereParams) -> std::sync::Arc<Self> {
        type Kept = Vec<([u64; 3], std::sync::Arc<RefractionField>)>;
        static KEPT: std::sync::Mutex<Kept> = std::sync::Mutex::new(Vec::new());
        let key = [
            params.refractivity.to_bits(),
            params.refractivity_scale_height.to_bits(),
            params.thickness.to_bits(),
        ];
        let mut kept = KEPT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, field)) = kept.iter().find(|(k, _)| *k == key) {
            return field.clone();
        }
        let field = std::sync::Arc::new(Self::new(params));
        // A handful of media at most in a process: a film's, a viewer's.
        if kept.len() >= 8 {
            kept.remove(0);
        }
        kept.push((key, field.clone()));
        field
    }

    /// The height of row `k`, metres.
    pub fn row_height(top: f64, k: usize) -> f64 {
        let v = k as f64 / (FIELD_HEIGHTS - 1) as f64;
        top * v * v
    }

    /// A row's first true elevation: under its horizon by the margin.
    fn lowest(height: f64) -> f64 {
        -dip(height) - FIELD_MARGIN_DEG.to_radians()
    }

    /// Row `k`'s lift at true elevation `e`, between its entries.
    fn in_row(&self, k: usize, e: f64) -> f64 {
        let lowest = Self::lowest(Self::row_height(self.top, k));
        let span = std::f64::consts::FRAC_PI_2 - lowest;
        let u = ((e - lowest) / span).clamp(0.0, 1.0).sqrt();
        let x = u * (FIELD_ELEVATIONS - 1) as f64;
        let j = (x.floor() as usize).min(FIELD_ELEVATIONS - 2);
        let f = x - j as f64;
        let row = &self.lifts[k * FIELD_ELEVATIONS..(k + 1) * FIELD_ELEVATIONS];
        row[j] * (1.0 - f) + row[j + 1] * f
    }

    /// How much a body truly at elevation `true_elevation` (radians, over
    /// the horizontal of a point `height` metres up) is lifted there.
    pub fn lift(&self, height: f64, true_elevation: f64) -> f64 {
        let h = height.clamp(0.0, self.top);
        let v = (h / self.top).sqrt() * (FIELD_HEIGHTS - 1) as f64;
        let k = (v.floor() as usize).min(FIELD_HEIGHTS - 2);
        let f = v - k as f64;
        // The same elevation over each row's horizon as over the point's.
        let over = true_elevation + dip(h);
        let row = |k: usize| self.in_row(k, over - dip(Self::row_height(self.top, k)));
        row(k) * (1.0 - f) + row(k + 1) * f
    }

    /// The zenith cosine a body truly at zenith cosine `mu` is seen at
    /// from a point `height` metres up: where its light comes from there.
    pub fn lifted_mu(&self, height: f64, mu: f64) -> f64 {
        let e = mu.clamp(-1.0, 1.0).asin();
        (e + self.lift(height, e))
            .min(std::f64::consts::FRAC_PI_2)
            .sin()
    }

    /// The direction a body truly along the unit `towards` is seen along
    /// from a point `height` metres up whose zenith is `up`: lifted in its
    /// vertical plane. At the zenith, itself.
    pub fn lifted_towards(
        &self,
        towards: glam::DVec3,
        up: glam::DVec3,
        height: f64,
    ) -> glam::DVec3 {
        let mu = towards.dot(up).clamp(-1.0, 1.0);
        let flat = towards - up * mu;
        let l = flat.length();
        if l < 1e-12 {
            return towards;
        }
        let e = mu.asin();
        let a = (e + self.lift(height, e)).min(std::f64::consts::FRAC_PI_2);
        flat / l * a.cos() + up * a.sin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arcmin(rad: f64) -> f64 {
        rad.to_degrees() * 60.0
    }

    /// Bennett 1982 (J. Navigation 35, 255): from the apparent altitude in
    /// degrees, arcminutes, at 10 °C and 101.0 kPa.
    fn bennett(apparent_deg: f64) -> f64 {
        1.0 / (apparent_deg + 7.31 / (apparent_deg + 4.4))
            .to_radians()
            .tan()
    }

    /// Sæmundsson 1986 (Sky & Telescope 72, 70): from the true altitude,
    /// arcminutes — Bennett's inverse.
    fn saemundsson(true_deg: f64) -> f64 {
        1.02 / (true_deg + 10.3 / (true_deg + 5.11)).to_radians().tan()
    }

    #[test]
    fn at_sea_level_the_table_is_bennetts() {
        let table = RefractionTable::new(&AtmosphereParams::default(), 0.0);
        for (deg, tolerance) in [
            (0.0, 1.0),
            (0.25, 1.0),
            (0.5, 1.0),
            (1.0, 0.7),
            (2.0, 0.4),
            (5.0, 0.1),
            (10.0, 0.1),
            (20.0, 0.1),
            (45.0, 0.1),
            (80.0, 0.1),
        ] {
            let got = arcmin(table.at(f64::to_radians(deg)));
            let want = bennett(deg);
            println!("{deg}°: {got:.3}′ against Bennett's {want:.3}′");
            assert!(
                (got - want).abs() <= tolerance,
                "{deg}°: {got:.3}′ against Bennett's {want:.3}′"
            );
        }
    }

    #[test]
    fn its_inverse_is_saemundssons() {
        let table = RefractionTable::new(&AtmosphereParams::default(), 0.0);
        for deg in [0.0, 1.0, 5.0, 15.0, 45.0] {
            let apparent = table.apparent_of(f64::to_radians(deg));
            let got = arcmin(apparent) - deg * 60.0;
            let want = saemundsson(deg);
            println!("true {deg}°: lifted {got:.3}′ against Sæmundsson's {want:.3}′");
            let tolerance = if deg < 2.0 { 1.2 } else { 0.2 };
            assert!(
                (got - want).abs() <= tolerance,
                "true {deg}°: {got:.3}′ against {want:.3}′"
            );
            // And back: the true elevation again.
            assert!((table.true_of(apparent) - f64::to_radians(deg)).abs() < 1e-7);
        }
    }

    /// Higher up, the air over the eye is thinner, and so is its
    /// refraction above the horizontal: at 2 900 m, by the density's own
    /// fall, `exp(−h/H)`.
    #[test]
    fn up_a_mountain_the_air_bends_less() {
        let p = AtmosphereParams::default();
        let sea = RefractionTable::new(&p, 0.0);
        let high = RefractionTable::new(&p, 2_900.0);
        let thinner = (-2_900.0 / p.refractivity_scale_height).exp();
        for deg in [5.0, 20.0, 45.0] {
            let a = f64::to_radians(deg);
            let ratio = high.at(a) / sea.at(a);
            assert!(
                (ratio / thinner - 1.0).abs() < 0.02,
                "{deg}°: {ratio} against {thinner}"
            );
        }
        // Under the eye's horizontal, down to the far plain's horizon, the
        // table goes on: no formula at the sea's level reaches there.
        let under = high.at(f64::to_radians(-1.5));
        assert!(under > high.at(0.0), "{under}");
        assert!(arcmin(under) < 60.0, "{}", arcmin(under));
    }

    /// The table is smooth and falls with elevation, and an airless world
    /// bends nothing.
    #[test]
    fn it_falls_with_elevation_and_is_nought_without_air() {
        let p = AtmosphereParams::default();
        let t = RefractionTable::new(&p, 1_000.0);
        let dip = (LUT_RADIUS / (LUT_RADIUS + 1000.0)).acos();
        let first = (0..TABLE_SIZE)
            .find(|&i| {
                let u = i as f64 / (TABLE_SIZE - 1) as f64;
                RefractionTable::elevation_at(t.lowest, u) > -dip + 0.002
            })
            .expect("a line of sight over the horizon");
        for w in t.values[first..].windows(2) {
            assert!(w[1] <= w[0] + 1e-12, "{w:?}");
        }
        let none = AtmosphereParams {
            refractivity: 0.0,
            ..p
        };
        assert!(RefractionTable::new(&none, 1_000.0)
            .values
            .iter()
            .all(|&v| v == 0.0));
    }

    /// A disc on the horizon is flattened: its lower limb lifted more than
    /// its upper — about 26′ high of its 32′, an oblateness of some 0.8.
    #[test]
    fn a_sun_on_the_horizon_is_flattened() {
        let t = RefractionTable::new(&AtmosphereParams::default(), 0.0);
        let rho = crate::hillaire::SUN_ANGULAR_RADIUS;
        // The disc's true centre where its apparent lower limb sits on the
        // horizon.
        let lower = t.true_of(0.0);
        let centre = lower + rho;
        let upper = t.apparent_of(centre + rho);
        let height = upper - 0.0;
        let oblateness = height / (2.0 * rho);
        println!(
            "apparent height {:.2}′, oblateness {oblateness:.3}",
            arcmin(height)
        );
        assert!((oblateness - 0.8).abs() < 0.05, "{oblateness}");
    }

    /// The field is each height's own table, inverted: against the eye's
    /// table built at heights between its rows and read from the true
    /// elevation (`apparent_of`), within a tenth of an arcminute over the
    /// horizontal at every height; and from under each point's horizon up,
    /// within a fifth to 10 km. Higher, a body under the point's horizon
    /// lights it along rays grazing the ground, where the lift is steepest
    /// and the field's rows coarsest: only that is left out.
    #[test]
    fn the_field_is_each_heights_table_inverted() {
        let p = AtmosphereParams::default();
        let start = std::time::Instant::now();
        let field = RefractionField::new(&p);
        println!("the field built in {:?}", start.elapsed());
        for h in [
            0.0, 3.0, 37.0, 150.0, 500.0, 1_000.0, 2_000.0, 3_000.0, 5_000.0, 9_000.0, 20_000.0,
            45_000.0,
        ] {
            let table = RefractionTable::new(&p, h);
            let under = -dip(h).to_degrees() - 0.5;
            let (mut worst, mut at) = (0.0f64, 0.0);
            let mut deg = under;
            while deg < 80.0 {
                let e = deg.to_radians();
                let want = table.apparent_of(e) - e;
                let got = field.lift(h, e);
                let tolerance = if deg >= 0.0 {
                    0.1
                } else if h <= 10_000.0 {
                    0.2
                } else {
                    f64::INFINITY
                };
                let off = arcmin((got - want).abs());
                assert!(
                    off <= tolerance,
                    "{h} m, {deg:.2}°: lifted {:.3}′ against the table's {:.3}′",
                    arcmin(got),
                    arcmin(want)
                );
                if off > worst && off.is_finite() && tolerance.is_finite() {
                    (worst, at) = (off, deg);
                }
                deg += if deg < 4.0 { 0.05 } else { 1.0 };
            }
            println!("{h} m: worst {worst:.3}′ at {at:.2}°");
        }
    }

    /// The field has no step: on either side of each row's height, of the
    /// ground and of each row's horizon, a micrometre or a nanoradian
    /// apart, the lift is the same within a thousandth of an arcminute —
    /// it is read bilinearly, each row at the same elevation over its own
    /// horizon, and the horizon's dip is continuous in the height.
    #[test]
    fn the_field_is_continuous() {
        let field = RefractionField::of(&AtmosphereParams::default());
        let top = field.top;
        let mut worst = 0.0f64;
        let mut heights: Vec<f64> = (1..FIELD_HEIGHTS - 1)
            .map(|k| RefractionField::row_height(top, k))
            .collect();
        heights.extend([0.0, 2.0, 911.0, 3_000.0]);
        for &h in &heights {
            for hundredths in -400..400 {
                let e = (f64::from(hundredths) / 100.0).to_radians();
                let below = field.lift((h - 1e-6).max(0.0), e);
                let above = field.lift(h + 1e-6, e);
                worst = worst.max((above - below).abs());
                let before = field.lift(h, e - 1e-9);
                let after = field.lift(h, e + 1e-9);
                worst = worst.max((after - before).abs());
            }
            // Across the elevation of each of the row's entries.
            let lowest = RefractionField::lowest(h);
            for j in 0..FIELD_ELEVATIONS {
                let u = j as f64 / (FIELD_ELEVATIONS - 1) as f64;
                let e = RefractionTable::elevation_at(lowest, u);
                worst = worst.max((field.lift(h, e + 1e-9) - field.lift(h, e - 1e-9)).abs());
            }
        }
        assert!(arcmin(worst) < 1e-3, "a step of {:.5}′", arcmin(worst));
    }

    /// An airless world lifts nothing anywhere, and a body seen from a
    /// point is lifted in its own vertical plane.
    #[test]
    fn the_field_lifts_in_the_vertical_plane_and_nothing_without_air() {
        let none = RefractionField::new(&AtmosphereParams {
            refractivity: 0.0,
            ..AtmosphereParams::default()
        });
        assert!(none.lifts.iter().all(|&v| v == 0.0));
        let field = RefractionField::of(&AtmosphereParams::default());
        let up = glam::DVec3::Z;
        let e = (-0.4f64).to_radians();
        let t = glam::DVec3::new(0.6 * e.cos(), 0.8 * e.cos(), e.sin());
        let seen = field.lifted_towards(t, up, 100.0);
        assert!((seen.length() - 1.0).abs() < 1e-12);
        assert!((seen.x / seen.y - 0.75).abs() < 1e-12);
        let lifted = seen.z.asin() - e;
        assert!((lifted - field.lift(100.0, e)).abs() < 1e-12);
        assert!((field.lifted_mu(100.0, e.sin()) - seen.z).abs() < 1e-12);
        assert!(arcmin(lifted) > 25.0, "{}", arcmin(lifted));
    }
}
