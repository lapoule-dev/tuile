// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sun's disc against its aureole at low sun, on the CPU model: in
//! radiance, where the disc must outshine the sky about it by orders of
//! magnitude at every elevation, and as a display shows them — the
//! frame's exposure, white balance and roll-off of highlights, each channel
//! cut at one — which is measured, not yet held (`--ignored`): the disc
//! shown darker than the sky beside it is what the measure is for.
//!
//! An eye 3 km over the ground, the sun from half a degree under the
//! horizontal to 30° over it, three aerosol depths at 550 nm: clear (0.05),
//! today's default (0.1085, turbidity 2) and hazy (0.3). The aureole is the
//! sky from 0.3° to 5° from the sun's centre, above the horizon, before any
//! lens glare.

use std::f64::consts::PI;

use glam::DVec3;
use tuile_atmosphere::disc::{disc_seen, Emitter};
use tuile_atmosphere::hillaire::{Moment, LUT_RADIUS};
use tuile_atmosphere::look::{displayed, luminance, roll_off};
use tuile_atmosphere::{AtmosphereParams, LutAtmosphere, SkyLook};
use tuile_core::geo::{enu_frame, Geodetic};

const EYE_HEIGHT: f64 = 3_000.0;
/// A picture 1080 pixels high of a 50° field.
const PIXEL: f64 = 2.0 * 0.466_307_658_154_998_6 / 1080.0;
const ELEVATIONS: [f64; 10] = [-0.5, 0.0, 0.5, 1.0, 2.0, 3.0, 5.0, 10.0, 20.0, 30.0];
const AOD: [f64; 3] = [0.05, 0.1085, 0.3];
const RING_DEG: [f64; 10] = [0.3, 0.4, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0];
const AZIMUTHS: usize = 16;

fn place() -> Geodetic {
    Geodetic {
        lon: 10f64.to_radians(),
        lat: 45f64.to_radians(),
        height: EYE_HEIGHT,
    }
}

fn air(aod: f64) -> LutAtmosphere {
    let params = AtmosphereParams::default();
    if (aod - params.aerosol_depth()).abs() < 1e-3 {
        LutAtmosphere::today()
    } else {
        LutAtmosphere::new(params.with_aerosol_depth(aod))
    }
}

/// Up in the local frame (`z` up), the sun due east at `elevation`°.
fn sun_local(elevation: f64) -> DVec3 {
    let e = elevation.to_radians();
    DVec3::new(e.cos(), 0.0, e.sin())
}

/// Whether a line of sight from the eye along `dir` (local) meets the
/// ground: under the eye's horizon on the tables' planet.
fn meets_ground(dir: DVec3) -> bool {
    let r = LUT_RADIUS + EYE_HEIGHT;
    let horizon = -(1.0 - (LUT_RADIUS / r).powi(2)).sqrt();
    dir.z < horizon
}

/// Lines of sight `theta`° from the sun, all round it.
fn ring(sun: DVec3, theta: f64) -> Vec<DVec3> {
    let a = sun.any_orthonormal_vector();
    let b = sun.cross(a);
    let t = theta.to_radians();
    (0..AZIMUTHS)
        .map(|k| {
            let phi = 2.0 * PI * k as f64 / AZIMUTHS as f64;
            (sun * t.cos() + (a * phi.cos() + b * phi.sin()) * t.sin()).normalize()
        })
        .collect()
}

/// One line of sight in the model's units: the sky along it and the
/// disc's light, through the air before it.
fn model(air: &LutAtmosphere, sun: DVec3, dir: DVec3) -> [f64; 3] {
    let sky = air.sky_radiance(EYE_HEIGHT, dir, sun);
    let disc = disc_seen(dir, PIXEL, &Emitter::sun(sun, 1.0)).radiance;
    let t = air.transmittance(LUT_RADIUS + EYE_HEIGHT, dir.z);
    [0, 1, 2].map(|c| sky[c] + disc[c] * t[c])
}

/// The frame's light: the look's, metered on level ground at the eye.
struct Frame {
    /// A model radiance in the picture's linear, pre-exposed units, RGB.
    to_linear: [f64; 3],
    floor: [f64; 3],
    white: [f32; 3],
    knee: f32,
}

fn frame(air: &LutAtmosphere, elevation: f64) -> Frame {
    let look = SkyLook::default();
    let at = place();
    let enu = enu_frame(at);
    let s = sun_local(elevation);
    let to_sun = enu.x_axis * s.x + enu.y_axis * s.y + enu.z_axis * s.z;
    let light = air.light(
        &LutAtmosphere::today(),
        at,
        Moment {
            to_sun_ecef: to_sun,
            moon: None,
            compensation_ev: 0.0,
        },
        &[],
        look.calibration,
    );
    let k = f64::from(look.exposure_scale(&light));
    Frame {
        to_linear: light.illuminance.map(|v| f64::from(v) * k),
        floor: light.floor.map(|v| f64::from(v) * k),
        white: look.white_balance_under(&light),
        knee: look.highlight_knee,
    }
}

impl Frame {
    fn linear(&self, m: [f64; 3]) -> [f64; 3] {
        [0, 1, 2].map(|c| m[c] * self.to_linear[c] + self.floor[c])
    }
}

/// The disc's centre and the brightest sky about it, by what each line
/// sends in the model's units.
struct Seen {
    disc: [f64; 3],
    aureole: [f64; 3],
}

fn seen(air: &LutAtmosphere, elevation: f64) -> Seen {
    let sun = sun_local(elevation);
    let disc = model(air, sun, sun);
    let mut aureole = [0.0; 3];
    for theta in RING_DEG {
        for dir in ring(sun, theta) {
            if meets_ground(dir) {
                continue;
            }
            let m = model(air, sun, dir);
            if luminance(m) > luminance(aureole) {
                aureole = m;
            }
        }
    }
    Seen { disc, aureole }
}

#[test]
#[ignore = "slow: the disc outshines its aureole by orders of magnitude, ~14 s on the CI runner"]
fn the_disc_outshines_its_aureole_by_orders_of_magnitude() {
    for aod in [AOD[1], AOD[2]] {
        let air = air(aod);
        for elevation in ELEVATIONS {
            let s = seen(&air, elevation);
            let ratio = luminance(s.disc) / luminance(s.aureole).max(1e-300);
            assert!(
                ratio > 100.0,
                "AOD {aod}, sun at {elevation}°: the disc's centre is {ratio:.1} times the \
                 brightest sky within 5° of it"
            );
        }
    }
}

/// A candidate for the roll-off, for the measure only — not the shader's:
/// the luminance bent as today, then, where a channel would pass one, the
/// colour mixed towards the grey of the same luminance just enough to keep
/// every channel under one. Luminance is kept, so what was brighter stays
/// brighter; below the knee, and above it wherever no channel passes one,
/// it is today's roll-off to the bit.
fn towards_white(linear: [f64; 3], knee: f64) -> [f64; 3] {
    let c = roll_off(linear, knee);
    let y = luminance(c);
    let top = c.iter().copied().fold(f64::MIN, f64::max);
    if top <= 1.0 || y >= 1.0 {
        return c.map(|v| v.min(1.0));
    }
    let s = (top - 1.0) / (top - y);
    c.map(|v| v + (y - v) * s)
}

#[test]
#[ignore = "measure: prints the disc against its aureole as a display shows them"]
fn measure_the_disc_against_its_aureole_as_displayed() {
    println!(
        "| AOD | sun el | disc lin Y | disc lin rgb/Y | aureole lin Y | aureole lin rgb/Y | \
         disc shown rgb | disc shown Y | aureole shown rgb | aureole shown Y | disc ≥ aureole | \
         candidate: disc Y | candidate: aureole Y |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    let f3 = |c: [f64; 3]| format!("{:.3},{:.3},{:.3}", c[0], c[1], c[2]);
    for aod in AOD {
        let air = air(aod);
        for elevation in ELEVATIONS {
            let s = seen(&air, elevation);
            let fr = frame(&air, elevation);
            let (disc, aureole) = (fr.linear(s.disc), fr.linear(s.aureole));
            let balance = |c: [f64; 3]| [0, 1, 2].map(|k| c[k] * f64::from(fr.white[k]));
            let (dy, ay) = (luminance(balance(disc)), luminance(balance(aureole)));
            let (ds, as_) = (
                displayed(disc, fr.white, fr.knee),
                displayed(aureole, fr.white, fr.knee),
            );
            let knee = f64::from(fr.knee);
            let (dc, ac) = (
                towards_white(balance(disc), knee),
                towards_white(balance(aureole), knee),
            );
            println!(
                "| {aod} | {elevation} | {dy:.3e} | {} | {ay:.3e} | {} | {} | {:.3} | {} | {:.3} | {} | {:.3} | {:.3} |",
                f3(balance(disc).map(|v| v / dy)),
                f3(balance(aureole).map(|v| v / ay)),
                f3(ds),
                luminance(ds),
                f3(as_),
                luminance(as_),
                if luminance(ds) >= luminance(as_) { "yes" } else { "**no**" },
                luminance(dc),
                luminance(ac),
            );
        }
    }
    // A frame with no sun in it: the candidate is the identity wherever no
    // channel passes one once rolled off — under the knee too, but for a
    // colour with a channel past one there (a saturated blue), which
    // today is clipped and the candidate turns towards its grey.
    let mut moved = 0usize;
    let mut worst = 0.0f64;
    let n = 40;
    for i in 0..=n {
        for j in 0..=n {
            for k in 0..=n {
                let c = [i, j, k].map(|v| 1.5 * v as f64 / n as f64);
                let (a, b) = (roll_off(c, 0.5).map(|v| v.min(1.0)), towards_white(c, 0.5));
                let d = (0..3).map(|q| (a[q] - b[q]).abs()).fold(0.0, f64::max);
                if d > 0.0 {
                    moved += 1;
                    assert!(roll_off(c, 0.5).iter().any(|&v| v > 1.0), "{c:?} moved");
                }
                if c.iter().all(|&v| v <= 1.0) {
                    assert_eq!(a, b, "{c:?}: no channel past one");
                }
                worst = worst.max(d);
            }
        }
    }
    println!(
        "candidate against today's, linear colours 0–1.5 a channel on a 41³ grid: {moved} of {} \
         moved (each with a channel rolled past one), the largest change {worst:.3}; with no \
         channel past one, none",
        (n + 1_u32).pow(3)
    );
}
