// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the air and the camera make of the whole Earth seen from far: a
//! measurement, not a check — `cargo test -p tuile-atmosphere --test
//! earth_from_far_measure -- --ignored --nocapture`.
//!
//! Two numbers a picture of the whole disc is made of, on the CPU model of
//! the frame's light (`LutAtmosphere::light`, which the GPU's light is held
//! to):
//!
//! - along single lines of sight from 30 000 km, to a sea and to a desert,
//!   the light of the ground through the air against the light the air
//!   scatters towards the eye, as top-of-air reflectances;
//! - the exposure the meter chooses for a frame that holds the day side
//!   and the night side, against one that holds the day side alone.

use std::f64::consts::PI;

use glam::DVec3;
use tuile_atmosphere::hillaire::{metering, LUT_RADIUS};
use tuile_atmosphere::illumination::CameraResponse;
use tuile_atmosphere::{AtmosphereFrame, Calibration, LutAtmosphere};
use tuile_core::geo::{geodetic_to_ecef, Geodetic};

const EYE_HEIGHT_M: f64 = 30_000_000.0;

fn at(lon_deg: f64, lat_deg: f64, height: f64) -> Geodetic {
    Geodetic {
        lon: lon_deg.to_radians(),
        lat: lat_deg.to_radians(),
        height,
    }
}

/// Towards the sun on 21 June near 18:00 UTC: over 90° W, 23.44° N.
fn to_sun() -> DVec3 {
    geodetic_to_ecef(at(-90.0, 23.44, 0.0)).normalize()
}

/// The film's calibration under its default look (`tuile_film::Look`).
fn calibration() -> Calibration {
    Calibration {
        sun: [2.5, 2.45, 2.3],
        sky: [0.72, 0.76, 0.8],
        reflectance: 6.5,
        camera: CameraResponse::TODAY,
    }
}

fn luminance(v: [f64; 3]) -> f64 {
    0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2]
}

/// The meter's choice for an eye `EYE_HEIGHT_M` over `under`, looking at
/// the Earth's centre, 39° of field at 16:9: the light metered against
/// daylight, in stops (`x`), and what the exposure multiplies the picture
/// by, in stops over daylight's (`shown(x) − x`).
fn metered(atmosphere: &LutAtmosphere, under: Geodetic) -> (f32, f32) {
    let eye = geodetic_to_ecef(Geodetic {
        height: EYE_HEIGHT_M,
        ..under
    });
    let fwd = -eye.normalize();
    let up = (DVec3::Z - fwd * DVec3::Z.dot(fwd)).normalize();
    let right = fwd.cross(up);
    let half = (39f64.to_radians() / 2.0).tan();
    let ground = Geodetic {
        height: 0.0,
        ..under
    };
    let sphere = AtmosphereFrame::at(ground);
    let rays = metering(eye, fwd, right * half * 16.0 / 9.0, up * half, &sphere, 0.0);
    let moment = tuile_atmosphere::hillaire::Moment {
        to_sun_ecef: to_sun(),
        moon: None,
        compensation_ev: 0.0,
    };
    let light = atmosphere.light(atmosphere, ground, moment, &rays, calibration());
    let x = light.illumination.ev100 - tuile_atmosphere::illumination::DAYLIGHT_EV100;
    (x, CameraResponse::TODAY.shown_ev(x) - x)
}

/// One line of sight from the eye over `eye_under` to the ground at
/// `point`, on the tables' planet: the ground's reflectance `rho` under
/// its sun and sky, seen through the air, and the air's own light — each
/// as a top-of-air reflectance, `π L / μ₀` with the sun's cosine at the
/// ground. RGB.
fn line_of_sight(
    atmosphere: &LutAtmosphere,
    eye_under: Geodetic,
    point: Geodetic,
    rho: [f64; 3],
) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let unit = |g: Geodetic| geodetic_to_ecef(Geodetic { height: 0.0, ..g }).normalize();
    let up_eye = unit(eye_under);
    let eye = up_eye * (LUT_RADIUS + EYE_HEIGHT_M);
    let ground_up = unit(point);
    let ground = ground_up * LUT_RADIUS;
    let path = ground - eye;
    // A frame whose z is up at the eye.
    let turn = glam::DQuat::from_rotation_arc(up_eye, DVec3::Z);
    let dir = turn * path.normalize();
    let sun = turn * to_sun();
    let air = atmosphere.march(EYE_HEIGHT_M, dir, sun, Some(path.length()), 256, false);
    let mu_s = ground_up.dot(to_sun());
    let beam = atmosphere.sunlight(LUT_RADIUS, mu_s);
    let sky = atmosphere.level_irradiance(0.0, mu_s);
    let toa = |radiance: f64| PI * radiance / mu_s.max(1e-9);
    let mut seen = [0.0; 3];
    let mut veil = [0.0; 3];
    for c in 0..3 {
        let irradiance = beam[c] * mu_s.max(0.0) + sky[c];
        seen[c] = toa(rho[c] * irradiance / PI * air.transmittance[c]);
        veil[c] = toa(air.inscattered[c]);
    }
    (seen, veil, air.transmittance)
}

#[test]
#[ignore = "a measurement, not a check"]
fn what_the_air_and_the_meter_make_of_the_whole_earth() {
    let atmosphere = LutAtmosphere::today();
    let eye_under = at(10.0, 15.0, 0.0);
    // An open sea and a desert, both well lit and on the near half.
    let sea = at(-25.0, 15.0, 0.0);
    let desert = at(0.0, 23.0, 0.0);
    for (name, point, rho) in [
        ("sea, rho 0.02/0.04/0.06", sea, [0.02, 0.04, 0.06]),
        ("desert, rho 0.45/0.35/0.25", desert, [0.45, 0.35, 0.25]),
    ] {
        let (seen, veil, through) = line_of_sight(&atmosphere, eye_under, point, rho);
        eprintln!(
            "{name}: ground through the air {seen:.4?} (lum {:.4}), air's own {veil:.4?} (lum {:.4}), \
             transmittance {through:.3?}, air/ground in luminance {:.2}",
            luminance(seen),
            luminance(veil),
            luminance(veil) / luminance(seen)
        );
    }
    let (x_both, gain_both) = metered(&atmosphere, eye_under);
    let (x_day, gain_day) = metered(&atmosphere, at(-90.0, 23.44, 0.0));
    eprintln!(
        "terminator frame: metered {x_both:.2} stops from daylight, exposed {gain_both:+.2} stops"
    );
    eprintln!(
        "day-side frame: metered {x_day:.2} stops from daylight, exposed {gain_day:+.2} stops"
    );
    eprintln!(
        "the day side drawn {:+.2} stops brighter in the terminator frame",
        gain_both - gain_day
    );
}
