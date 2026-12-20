// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Where the Moon is, how much of it is lit, and how much light it sends.
//!
//! # Where the numbers come from
//!
//! The ephemeris is not written here. The Moon's geocentric ecliptic place
//! is the `astro` crate's evaluation of the ELP-2000/82 series as Meeus
//! truncates it (*Astronomical Algorithms*, ch. 47: 10″ in longitude, 4″ in
//! latitude, a few kilometres in distance), with its nutation (ch. 22) and
//! sidereal time (ch. 12). Ten arcseconds is a hundred-and-eightieth of the
//! Moon's disc: far finer than any picture here can show.
//!
//! What this module adds is geometry, not astronomy: the apparent place of
//! date turned into the Earth's own frame by the apparent sidereal time,
//! then seen from a place — the topocentric direction is the difference of
//! two positions, so the Moon's parallax (up to a degree near the horizon)
//! comes out of it exactly. The phase is the angle at the Moon between the
//! Sun and the eye, the Sun from [`crate::Sun`] at one astronomical unit.
//!
//! # Why `astro`
//!
//! Of the crates that compute the Moon (`astro`, `lunar-position`,
//! `solar-ephemeris`, `practical-astronomy-rust`, `astronav`, bindings to
//! C libraries), `astro` is the one in wide use — some two hundred thousand
//! downloads, MIT, pure Rust with no dependency, and it builds for wasm32.
//! It has not changed since 2016; neither has the series it evaluates. The
//! younger crates are a few months old with a handful of users; the C
//! bindings do not build for the browser. One thing it does not give: the
//! bit-identical arithmetic `solar-positioning` has through `libm` — `astro`
//! calls the platform's `sin` and `cos`, which may differ in the last bit
//! between targets. A picture cannot show a difference of 10⁻¹⁶ rad.
//!
//! The crate is taken from lapoule-dev's fork, pinned: the release's
//! `mn_oblq_IAU` evaluated the IAU 1980 polynomial in ten thousand years
//! instead of centuries (2.5″ of declination in Meeus's example). The mean
//! obliquity used here is Laskar's all the same — good to 0.01″ over a
//! thousand years where the IAU 1980 formula drifts to 1″ over two thousand,
//! and the one `astro`'s own apparent sidereal time is written with — so the
//! Moon's place and the stars' turn agree on one obliquity.
//!
//! # Light
//!
//! [`moon_irradiance`] is the Moon's illuminance outside the air against the
//! Sun's, by Allen's magnitude law (*Astrophysical Quantities*: −12.73 at
//! full, and `0.026·α + 4·10⁻⁹·α⁴` magnitudes fainter at a phase angle of α
//! degrees, the opposition surge included), scaled by the square of the
//! mean distance over the distance: 2.5·10⁻⁶ of the Sun at full, about a
//! quarter of a lux.
//!
//! # Orientation
//!
//! [`ecef_to_moon`] turns the Earth's frame into the Moon's own, by the IAU
//! Working Group on Cartographic Coordinates and Rotational Elements'
//! rotation model of the Moon (Archinal et al. 2011, *Celestial Mechanics
//! and Dynamical Astronomy* 109, 101, table 2): the pole's right ascension
//! and declination and the prime meridian's angle in the ICRF, with their
//! thirteen periodic terms — an approximation of the Moon's mean-Earth
//! frame to some 150 m on its surface. The librations, the tilt of the
//! Moon's axis and of its terminator, seen from a place at an hour, all
//! follow from it and from where the Sun and the eye are: nothing here
//! computes a libration on its own.

use std::f64::consts::{FRAC_PI_2, TAU};

use glam::{DMat3, DVec3};
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};

use crate::sun::Sun;

const UNIX_EPOCH_JD: f64 = 2_440_587.5;
const SECONDS_PER_DAY: f64 = 86_400.0;
const FALLBACK_DELTA_T: f64 = 69.0;
/// The Moon's mean radius, metres (IAU).
pub const MOON_RADIUS: f64 = 1_737_400.0;
/// The Moon's mean distance from the Earth's centre, metres.
pub const MOON_MEAN_DISTANCE: f64 = 384_400_000.0;
/// The astronomical unit, metres.
pub const ASTRONOMICAL_UNIT: f64 = 149_597_870_700.0;
/// The Sun's apparent magnitude, and the full Moon's at its mean distance.
const SUN_MAGNITUDE: f64 = crate::air_defaults::MOON_SUN_MAGNITUDE;
const FULL_MOON_MAGNITUDE: f64 = crate::air_defaults::MOON_FULL_MOON_MAGNITUDE;

/// The Moon from the Earth's centre at one instant, in the Earth's frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moon {
    /// Its centre, ECEF metres (apparent place of date, true equator).
    pub position_ecef: DVec3,
}

impl Moon {
    /// The Moon at a UTC instant, seconds since the Unix epoch. `None` for
    /// an instant that is not finite.
    pub fn at_unix_seconds(utc: f64) -> Option<Self> {
        if !utc.is_finite() {
            return None;
        }
        let jd = UNIX_EPOCH_JD + utc / SECONDS_PER_DAY;
        let jde = jd + delta_t(jd) / SECONDS_PER_DAY;
        let (ra, dec, distance) = apparent_equatorial(jde);
        let gast = apparent_sidereal_time(jd, jde);
        let h = ra - gast;
        Some(Self {
            position_ecef: DVec3::new(dec.cos() * h.cos(), dec.cos() * h.sin(), dec.sin())
                * distance,
        })
    }

    /// The Moon at a UTC instant as it stands over the place `at`.
    pub fn seen_from(utc: f64, at: Geodetic) -> Option<MoonSeen> {
        let moon = Self::at_unix_seconds(utc)?;
        let sun = Sun::at_unix_seconds(utc).direction_ecef * ASTRONOMICAL_UNIT;
        if !sun.is_finite() {
            return None;
        }
        let eye = geodetic_to_ecef(at);
        let to_moon = moon.position_ecef - eye;
        let distance = to_moon.length();
        let direction = to_moon / distance;
        let local = enu_frame(at);
        let (east, north, up) = (
            direction.dot(local.x_axis),
            direction.dot(local.y_axis),
            direction.dot(local.z_axis),
        );
        let phase_angle = (sun - moon.position_ecef).angle_between(eye - moon.position_ecef);
        let body = ecef_to_moon(utc);
        let on_moon = |v: DVec3| {
            let b = (body * v).normalize();
            [b.z.clamp(-1.0, 1.0).asin(), b.y.atan2(b.x).rem_euclid(TAU)]
        };
        Some(MoonSeen {
            bright_limb_angle: position_angle(direction, sun - moon.position_ecef),
            pole_angle: position_angle(direction, body.transpose() * DVec3::Z),
            sub_observer: on_moon(eye - moon.position_ecef),
            sub_solar: on_moon(sun - moon.position_ecef),
            ecef_to_moon: body,
            azimuth_deg: east.atan2(north).to_degrees().rem_euclid(360.0),
            elevation_deg: up.clamp(-1.0, 1.0).asin().to_degrees(),
            direction_ecef: direction,
            distance_m: distance,
            angular_radius: (MOON_RADIUS / distance).asin(),
            phase_angle,
            illuminated_fraction: 0.5 * (1.0 + phase_angle.cos()),
        })
    }
}

/// The Moon from one place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoonSeen {
    /// Degrees from north, clockwise through east.
    pub azimuth_deg: f64,
    /// Degrees above the horizon, geometric (no refraction), topocentric.
    pub elevation_deg: f64,
    /// Unit vector towards the Moon's centre from the place, ECEF.
    pub direction_ecef: DVec3,
    /// From the place to the Moon's centre, metres.
    pub distance_m: f64,
    /// The disc's angular radius, radians: about a quarter of a degree.
    pub angular_radius: f64,
    /// The angle at the Moon between the Sun and the place, radians: 0 at
    /// full, π at new.
    pub phase_angle: f64,
    /// The share of the disc lit, 0 to 1.
    pub illuminated_fraction: f64,
    /// The position angle of the bright limb's midpoint, radians: from the
    /// north of date through east, the way the Sun stands from the Moon
    /// across the sky (Meeus ch. 48's χ).
    pub bright_limb_angle: f64,
    /// The position angle of the Moon's north pole, the same way.
    pub pole_angle: f64,
    /// The point of the Moon under the eye — its latitude and east
    /// longitude, radians: the librations as seen from the place.
    pub sub_observer: [f64; 2],
    /// The point of the Moon under the Sun, the same way.
    pub sub_solar: [f64; 2],
    /// The rotation from the Earth's frame to the Moon's own
    /// ([`ecef_to_moon`]) at the instant.
    pub ecef_to_moon: DMat3,
}

/// The position angle of `towards` seen about the line of sight `along`
/// (both ECEF): radians from the north of date through east, `[0, 2π)`.
fn position_angle(along: DVec3, towards: DVec3) -> f64 {
    let north = (DVec3::Z - along * along.z).normalize();
    let east = DVec3::Z.cross(along).normalize();
    towards.dot(east).atan2(towards.dot(north)).rem_euclid(TAU)
}

/// The rotation from the Earth's frame to the Moon's body frame (IAU
/// 2009, see the module) at a UTC instant.
pub fn ecef_to_moon(utc: f64) -> DMat3 {
    let jd = UNIX_EPOCH_JD + utc / SECONDS_PER_DAY;
    let jde = jd + delta_t(jd) / SECONDS_PER_DAY;
    j2000_to_moon(jde - 2_451_545.0) * crate::stars::j2000_to_ecef(utc).transpose()
}

/// A Moon's frame for a Moon placed by hand along `to_moon` (ECEF, from the
/// eye), with no instant to librate it: its axis where it stood at `utc`
/// ([`ecef_to_moon`]), and its prime meridian — the middle of its near
/// side — turned straight at the eye.
pub fn facing(to_moon: DVec3, utc: f64) -> DMat3 {
    let pole = ecef_to_moon(utc).transpose() * DVec3::Z;
    let towards_eye = -to_moon.normalize();
    let x = (towards_eye - pole * pole.dot(towards_eye))
        .try_normalize()
        .unwrap_or_else(|| pole.any_orthonormal_vector());
    let y = pole.cross(x);
    DMat3::from_cols(x, y, pole).transpose()
}

/// The rotation from ICRF axes to the Moon's body frame, `d` days (TDB)
/// from J2000: `R3(W) R1(90° − δ₀) R3(90° + α₀)` (Archinal et al. 2011,
/// eq. 1 and table 2).
fn j2000_to_moon(d: f64) -> DMat3 {
    let (alpha0, delta0, w) = moon_pole_and_meridian(d);
    rot3(w) * rot1(FRAC_PI_2 - delta0) * rot3(FRAC_PI_2 + alpha0)
}

/// The Moon's pole (right ascension, declination) and prime meridian
/// angle, radians, `d` days from J2000 (Archinal et al. 2011, table 2).
fn moon_pole_and_meridian(d: f64) -> (f64, f64, f64) {
    let t = d / 36_525.0;
    let e = |k: usize| {
        const E: [(f64, f64); 13] = [
            (125.045, -0.052_992_1),
            (250.089, -0.105_984_2),
            (260.008, 13.012_000_9),
            (176.625, 13.340_715_4),
            (357.529, 0.985_600_3),
            (311.589, 26.405_708_4),
            (134.963, 13.064_993_0),
            (276.617, 0.328_714_6),
            (34.226, 1.748_487_7),
            (15.134, -0.158_976_3),
            (119.743, 0.003_609_6),
            (239.961, 0.164_357_3),
            (25.053, 12.959_008_8),
        ];
        (E[k - 1].0 + E[k - 1].1 * d).to_radians()
    };
    let (s, c) = (|k| e(k).sin(), |k| e(k).cos());
    let alpha0 = 269.9949 + 0.0031 * t - 3.8787 * s(1) - 0.1204 * s(2) + 0.0700 * s(3)
        - 0.0172 * s(4)
        + 0.0072 * s(6)
        - 0.0052 * s(10)
        + 0.0043 * s(13);
    let delta0 = 66.5392 + 0.0130 * t + 1.5419 * c(1) + 0.0239 * c(2) - 0.0278 * c(3)
        + 0.0068 * c(4)
        - 0.0029 * c(6)
        + 0.0009 * c(7)
        + 0.0008 * c(10)
        - 0.0009 * c(13);
    let w = 38.3213 + 13.176_358_15 * d - 1.4e-12 * d * d + 3.5610 * s(1) + 0.1208 * s(2)
        - 0.0642 * s(3)
        + 0.0158 * s(4)
        + 0.0252 * s(5)
        - 0.0066 * s(6)
        - 0.0047 * s(7)
        - 0.0046 * s(8)
        + 0.0028 * s(9)
        + 0.0052 * s(10)
        + 0.0040 * s(11)
        + 0.0019 * s(12)
        - 0.0044 * s(13);
    (alpha0.to_radians(), delta0.to_radians(), w.to_radians())
}

/// The frame rotation about the third axis by `a`: the coordinates of a
/// fixed vector in axes turned by `a`.
fn rot3(a: f64) -> DMat3 {
    let (s, c) = a.sin_cos();
    DMat3::from_cols(DVec3::new(c, -s, 0.0), DVec3::new(s, c, 0.0), DVec3::Z)
}

/// The frame rotation about the first axis by `a`.
fn rot1(a: f64) -> DMat3 {
    let (s, c) = a.sin_cos();
    DMat3::from_cols(DVec3::X, DVec3::new(0.0, c, -s), DVec3::new(0.0, s, c))
}

/// The Moon's illuminance outside the air on a surface facing it, against
/// the Sun's, at `phase_angle` (radians) and `distance` metres: Allen's
/// magnitude law, see the module.
pub fn moon_irradiance(phase_angle: f64, distance: f64) -> f64 {
    let a = phase_angle.abs().to_degrees().min(180.0);
    let magnitude = FULL_MOON_MAGNITUDE
        + crate::air_defaults::MOON_PHASE_LAW_LINEAR_PER_DEG * a
        + crate::air_defaults::MOON_PHASE_LAW_QUARTIC_PER_DEG4 * a.powi(4);
    let mean = 10f64.powf(-0.4 * (magnitude - SUN_MAGNITUDE));
    mean * (MOON_MEAN_DISTANCE / distance.max(1.0)).powi(2)
}

/// The Moon's colour indices, B − V and V − R, and the Sun's (Allen's
/// *Astrophysical Quantities*): what the Moon's colour is worked out from.
const MOON_B_V: f64 = crate::air_defaults::MOON_COLOUR_B_V;
const MOON_V_R: f64 = crate::air_defaults::MOON_COLOUR_V_R;
const SUN_B_V: f64 = crate::air_defaults::SUN_COLOUR_B_V;
const SUN_V_R: f64 = crate::air_defaults::SUN_COLOUR_V_R;

/// The Moon's colour against the Sun's, red, green, blue, at the luminance
/// of the Sun's light: its reflectance rises towards the red. From the two
/// bodies' colour indices — B − V 0.92 against the Sun's 0.65, V − R 0.48
/// against 0.36 — blue 10^(−0.4·0.27) = 0.78 of the green, red
/// 10^(0.4·0.12) = 1.12 of it, scaled so that its luminance is one:
/// moonlight a little warmer than sunlight, as bright. What its light is
/// wherever it lights — its disc, the air, the ground, the lens's glare —
/// on top of its strength ([`moon_irradiance`]), which stays its
/// luminance's.
pub fn moon_colour() -> [f64; 3] {
    let blue = 10f64.powf(-0.4 * (MOON_B_V - SUN_B_V));
    let red = 10f64.powf(0.4 * (MOON_V_R - SUN_V_R));
    let rgb = [red, 1.0, blue];
    let luminance: f64 = (0..3).map(|c| crate::REC709_LUMA[c] * rgb[c]).sum();
    rgb.map(|c| c / luminance)
}

/// The rotation from the celestial frame of date (true equator, equinox)
/// to the Earth's at a UTC instant: what turns the stars once a sidereal
/// day.
pub fn celestial_to_ecef(utc: f64) -> DMat3 {
    let jd = UNIX_EPOCH_JD + utc / SECONDS_PER_DAY;
    let jde = jd + delta_t(jd) / SECONDS_PER_DAY;
    DMat3::from_rotation_z(-apparent_sidereal_time(jd, jde))
}

pub(crate) fn delta_t(jd: f64) -> f64 {
    let year = 2000.0 + (jd - 2_451_545.0) / 365.25;
    solar_positioning::delta_t::estimate(year).unwrap_or(FALLBACK_DELTA_T)
}

/// Apparent right ascension and declination of date (radians) and the
/// distance from the Earth's centre (metres), at Julian Ephemeris Day
/// `jde`: Meeus ch. 47, by `astro`.
fn apparent_equatorial(jde: f64) -> (f64, f64, f64) {
    let (ecliptic, distance_km) = astro::lunar::geocent_ecl_pos(jde);
    let (nutation_longitude, nutation_obliquity) = astro::nutation::nutation(jde);
    let obliquity = astro::ecliptic::mn_oblq_laskar(jde) + nutation_obliquity;
    let longitude = ecliptic.long + nutation_longitude;
    let ra = astro::coords::asc_frm_ecl(longitude, ecliptic.lat, obliquity);
    let dec = astro::coords::dec_frm_ecl(longitude, ecliptic.lat, obliquity);
    (ra, dec, distance_km * 1000.0)
}

/// Greenwich apparent sidereal time (radians) at Julian Day `jd` (UT),
/// its nutation at `jde`.
fn apparent_sidereal_time(jd: f64, jde: f64) -> f64 {
    let (nutation_longitude, nutation_obliquity) = astro::nutation::nutation(jde);
    let obliquity = astro::ecliptic::mn_oblq_laskar(jde) + nutation_obliquity;
    astro::time::apprnt_sidr(astro::time::mn_sidr(jd), nutation_longitude, obliquity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deg(lon: f64, lat: f64, height: f64) -> Geodetic {
        Geodetic {
            lon: lon.to_radians(),
            lat: lat.to_radians(),
            height,
        }
    }

    /// Unix seconds of a UTC instant (civil-from-days, as in `sun`).
    fn utc(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> f64 {
        let y = if month <= 2 { year - 1 } else { year };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = (month + 9) % 12;
        let doy = (153 * mp + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        (days * 86_400 + hour * 3_600 + minute * 60) as f64
    }

    /// Meeus's worked example 47.a: 1992 April 12, 0h TD. Apparent
    /// α = 134.688470°, δ = 13.768368°, Δ = 368 409.7 km.
    #[test]
    fn the_apparent_place_is_meeuss_worked_example() {
        let (ra, dec, distance) = apparent_equatorial(2_448_724.5);
        assert!(
            (ra.to_degrees() - 134.688_470).abs() < 2e-4,
            "α {}",
            ra.to_degrees()
        );
        assert!(
            (dec.to_degrees() - 13.768_368).abs() < 2e-4,
            "δ {}",
            dec.to_degrees()
        );
        assert!((distance - 368_409_700.0).abs() < 200.0, "Δ {distance}");
    }

    /// The full Moon of 2026-10-26 04:11 UTC (published by timeanddate.com
    /// and the Royal Observatory Greenwich): the Moon's ecliptic longitude
    /// is then the Sun's plus 180°, the disc all but wholly lit; a week
    /// either side, half; at the new Moon of 2026-11-09 07:02, nothing.
    #[test]
    fn the_full_moon_of_october_2026_is_full_when_the_almanacs_say() {
        let place = deg(0.5, 43.0, 0.0);
        let full = utc(2026, 10, 26, 4, 11);
        let elongation = |t: f64| {
            // The ecliptic's pole, of date, in the Earth's frame.
            let e = astro::ecliptic::mn_oblq_laskar(UNIX_EPOCH_JD + t / SECONDS_PER_DAY);
            let pole = celestial_to_ecef(t) * DVec3::new(0.0, -e.sin(), e.cos());
            let flat = |v: DVec3| (v - pole * v.dot(pole)).normalize();
            let moon = flat(Moon::at_unix_seconds(t).expect("moon").position_ecef);
            let sun = flat(Sun::at_unix_seconds(t).direction_ecef);
            moon.angle_between(sun).to_degrees()
        };
        // The Moon moves half a degree an hour: 0.05° is six minutes.
        assert!(
            (elongation(full) - 180.0).abs() < 0.05,
            "{}",
            elongation(full)
        );
        assert!(elongation(full - 3_600.0) < elongation(full));
        let at = |t: f64| Moon::seen_from(t, place).expect("moon");
        assert!(
            at(full).illuminated_fraction > 0.99,
            "{}",
            at(full).illuminated_fraction
        );
        for days in [-7.4, 7.4] {
            let f = at(full + days * SECONDS_PER_DAY).illuminated_fraction;
            assert!((f - 0.5).abs() < 0.08, "{days} d: {f}");
        }
        assert!(at(utc(2026, 11, 9, 7, 2)).illuminated_fraction < 0.01);
    }

    /// Seen from a place, the Moon is lower than from the Earth's centre by
    /// its parallax — near the horizon about the planet's radius over its
    /// distance, close to a degree.
    #[test]
    fn the_moon_seen_from_a_place_shows_its_parallax() {
        let place = deg(0.5, 43.0, 0.0);
        for hour in 0..48 {
            let t = utc(2026, 10, 20, 0, 0) + f64::from(hour) * 1800.0;
            let seen = Moon::seen_from(t, place).expect("moon");
            let centre = Moon::at_unix_seconds(t).expect("moon").position_ecef;
            let up = enu_frame(place).z_axis;
            let geocentric = centre.normalize().dot(up).asin().to_degrees();
            let shift = geocentric - seen.elevation_deg;
            let horizontal = (6_371_000.0 / seen.distance_m).asin().to_degrees();
            let expected = horizontal * seen.elevation_deg.to_radians().cos();
            assert!(
                shift > 0.0 && (shift - expected).abs() < 0.1,
                "{hour}: {shift} vs {expected}"
            );
            assert!((seen.angular_radius.to_degrees() - 0.26).abs() < 0.02);
        }
    }

    /// One instant at one place, as JPL Horizons (DE441, the Moon's
    /// mean-Earth frame, airless, topocentric) gives it: the share lit,
    /// the disc's diameter (arcseconds), the points under the eye and under
    /// the Sun (east longitude, latitude, degrees), the north pole's
    /// position angle, and the bright limb's — Meeus 48.5 on Horizons'
    /// apparent right ascensions and declinations of the Moon and the Sun.
    /// Queried 2026-12-03 from ssd.jpl.nasa.gov/api/horizons.api, quantities
    /// 2, 4, 10, 13, 14, 15, 17, 20, 24, UT.
    struct Fixture {
        utc: f64,
        place: Geodetic,
        lit: f64,
        diameter: f64,
        under_eye: [f64; 2],
        under_sun: [f64; 2],
        pole: f64,
        bright_limb: f64,
    }

    fn fixtures() -> [Fixture; 4] {
        [
            // The dusk Laurent looked at: Pyla, 152 m.
            Fixture {
                utc: utc(2026, 6, 17, 20, 56),
                place: deg(-1.214, 44.586, 152.0),
                lit: 0.107_615,
                diameter: 1972.500,
                under_eye: [4.976_613, -2.160_367],
                under_sun: [146.664_602, 1.382_678],
                pole: 12.6997,
                bright_limb: 282.1948,
            },
            // The full Moon of October from the Pic du Midi.
            Fixture {
                utc: utc(2026, 10, 26, 4, 11),
                place: deg(0.1418, 42.9365, 2877.0),
                lit: 0.998_558,
                diameter: 1958.095,
                under_eye: [355.027_741, -5.659_261],
                under_sun: [355.930_271, -1.400_612],
                pole: 340.0754,
                bright_limb: 328.1732,
            },
            // A quarter from Quito, on the equator.
            Fixture {
                utc: utc(2026, 3, 25, 19, 0),
                place: deg(-78.47, -0.18, 2850.0),
                lit: 0.507_659,
                diameter: 1942.281,
                under_eye: [3.872_745, -6.252_359],
                under_sun: [92.914_251, 0.689_437],
                pole: 1.9228,
                bright_limb: 272.7126,
            },
            // A thin evening crescent from Sydney, in the south.
            Fixture {
                utc: utc(2026, 12, 11, 9, 30),
                place: deg(151.21, -33.87, 50.0),
                lit: 0.047_303,
                diameter: 1770.959,
                under_eye: [358.471_600, 3.577_243],
                under_sun: [153.415_310, -1.417_215],
                pole: 354.9789,
                bright_limb: 269.2787,
            },
        ]
    }

    /// The smaller of the two ways round between two angles, degrees.
    fn apart(a: f64, b: f64) -> f64 {
        let d = (a - b).rem_euclid(360.0);
        d.min(360.0 - d)
    }

    /// The share lit and the disc's size as Horizons has them: the phase
    /// to a few hundredths of a percent, the diameter to a second of arc.
    #[test]
    fn the_phase_and_the_size_are_horizons() {
        for f in fixtures() {
            let m = Moon::seen_from(f.utc, f.place).expect("moon");
            assert!(
                (m.illuminated_fraction - f.lit).abs() < 5e-4,
                "{}: lit {} vs {}",
                f.utc,
                m.illuminated_fraction,
                f.lit
            );
            let diameter = 2.0 * m.angular_radius.to_degrees() * 3600.0;
            assert!(
                (diameter - f.diameter).abs() < 1.0,
                "{}: {diameter}\" vs {}\"",
                f.utc,
                f.diameter
            );
        }
    }

    /// The Moon turned as Horizons turns it: the librations (the point
    /// under the eye), the point under the Sun and the pole's tilt on the
    /// sky to a twentieth of a degree; the bright limb's position angle —
    /// which way the crescent faces — to 0.3°, the Sun taken from the Moon
    /// here and from the Earth in Meeus's formula (up to 0.15° apart).
    #[test]
    fn the_moon_is_turned_and_lit_as_horizons_has_it() {
        for f in fixtures() {
            let m = Moon::seen_from(f.utc, f.place).expect("moon");
            let lon_lat = |p: [f64; 2]| [p[1].to_degrees(), p[0].to_degrees()];
            let [lon, lat] = lon_lat(m.sub_observer);
            assert!(
                apart(lon, f.under_eye[0]) < 0.05 && (lat - f.under_eye[1]).abs() < 0.05,
                "{}: under the eye {lon} {lat} vs {:?}",
                f.utc,
                f.under_eye
            );
            let [lon, lat] = lon_lat(m.sub_solar);
            assert!(
                apart(lon, f.under_sun[0]) < 0.05 && (lat - f.under_sun[1]).abs() < 0.05,
                "{}: under the Sun {lon} {lat} vs {:?}",
                f.utc,
                f.under_sun
            );
            let pole = m.pole_angle.to_degrees();
            assert!(
                apart(pole, f.pole) < 0.05,
                "{}: pole {pole} vs {}",
                f.utc,
                f.pole
            );
            let limb = m.bright_limb_angle.to_degrees();
            assert!(
                apart(limb, f.bright_limb) < 0.3,
                "{}: bright limb {limb} vs {}",
                f.utc,
                f.bright_limb
            );
        }
    }

    /// The Moon's distance and size at the perigee and the apogee of
    /// December 2026, from the Earth's centre, as Horizons has them at the
    /// hour: 356 647.9 km and 2009.634″ on the 24th at 9h UT, 406 436.1 km
    /// and 1763.454″ on the 11th at 7h UT.
    #[test]
    fn the_disc_is_largest_at_perigee_and_smallest_at_apogee() {
        for (t, km, arcsec) in [
            (utc(2026, 12, 24, 9, 0), 356_647.9, 2009.634),
            (utc(2026, 12, 11, 7, 0), 406_436.1, 1763.454),
        ] {
            let d = Moon::at_unix_seconds(t)
                .expect("moon")
                .position_ecef
                .length();
            assert!(
                (d / 1000.0 - km).abs() < 20.0,
                "{t}: {} km vs {km}",
                d / 1000.0
            );
            let diameter = 2.0 * (MOON_RADIUS / d).asin().to_degrees() * 3600.0;
            assert!(
                (diameter - arcsec).abs() < 0.2,
                "{t}: {diameter}\" vs {arcsec}\""
            );
        }
    }

    #[test]
    fn the_full_moon_gives_a_quarter_of_a_lux_and_less_as_it_wanes() {
        let full = moon_irradiance(0.0, MOON_MEAN_DISTANCE) * 128_000.0;
        assert!((0.1..=0.35).contains(&full), "{full} lx");
        let quarter = moon_irradiance(90f64.to_radians(), MOON_MEAN_DISTANCE);
        let ratio = quarter / moon_irradiance(0.0, MOON_MEAN_DISTANCE);
        // A quarter Moon is about a tenth as bright as a full one.
        assert!((0.06..=0.12).contains(&ratio), "{ratio}");
        assert!(moon_irradiance(170f64.to_radians(), MOON_MEAN_DISTANCE) < 1e-3 * full);
    }

    /// The fork's fix, held: the IAU 1980 mean obliquity of Meeus's example
    /// 22.a (1987 April 10, 0h TD) is 23°26′27.407″. The crates.io release
    /// of `astro` gives 23°26′21.508″.
    #[test]
    fn the_iau_obliquity_is_meeuss_worked_example() {
        let iau = astro::ecliptic::mn_oblq_IAU(2_446_895.5).to_degrees();
        let seconds = (iau - 23.0 - 26.0 / 60.0) * 3600.0;
        assert!((seconds - 27.407).abs() < 0.001, "{seconds}″");
        // And Laskar's, the one used, agrees there.
        let laskar = astro::ecliptic::mn_oblq_laskar(2_446_895.5).to_degrees();
        assert!((laskar - iau).abs() * 3600.0 < 0.01);
    }

    #[test]
    fn the_stars_turn_once_a_sidereal_day() {
        let t = utc(2026, 10, 20, 0, 0);
        let a = celestial_to_ecef(t) * DVec3::X;
        let b = celestial_to_ecef(t + 86_164.090_5) * DVec3::X;
        assert!(a.angle_between(b).to_degrees() < 0.01);
        // And turn west to east: the vernal point moves to lower longitude.
        let c = celestial_to_ecef(t + 3_600.0) * DVec3::X;
        assert!(a.y.atan2(a.x) - c.y.atan2(c.x) > 0.0 || (a.y.atan2(a.x) - c.y.atan2(c.x)) < -6.0);
    }

    /// Moonlight is warmer than sunlight and as bright: its luminance one,
    /// red over green over blue, its blue against its green the colour
    /// indices' 0.78 and its red against its green their 1.12.
    #[test]
    fn moonlight_is_warmer_and_as_bright() {
        let c = moon_colour();
        let luminance: f64 = (0..3).map(|k| crate::REC709_LUMA[k] * c[k]).sum();
        assert!((luminance - 1.0).abs() < 1e-12, "{luminance}");
        assert!(c[0] > c[1] && c[1] > c[2], "{c:?}");
        assert!((c[2] / c[1] - 0.780).abs() < 0.002, "{c:?}");
        assert!((c[0] / c[1] - 1.117).abs() < 0.002, "{c:?}");
    }
}
