// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A camera carried over the day's edge: the exposure and the white balance
//! move with the picture and never jump.
//!
//! The camera looks north with the Earth's limb in its frame, moonless
//! night all over it, and is carried along its parallel into the day, by the
//! morning's edge and by the evening's. When the meter weighed ground by the
//! sun's beam alone, the first ground the sun lit — by a millionth of
//! daylight, on under a thousandth of the frame — took the whole meter: some
//! fifteen stops between two pictures nearly alike. And while the day enters,
//! the ground the sun is on keeps its colours: it is never exposed for the
//! night beside it.

use super::*;
use crate::Sun;
use tuile_core::geo::geodetic_to_ecef;

/// 2026-12-27T02:22Z: the sun over 144.7° E, 23.3° S.
const INSTANT: f64 = 1_798_338_120.0;
/// The parallel the camera is carried along, degrees north.
const LAT: f64 = 25.0;
/// The middle of the night on it, degrees east.
const MIDNIGHT: f64 = -35.3;
/// How far over the frame's centre the limb stands, degrees, in a frame
/// fifty degrees high.
const LIMB_OVER_CENTRE: f64 = 12.0;

fn model() -> &'static LutAtmosphere {
    static MODEL: std::sync::OnceLock<LutAtmosphere> = std::sync::OnceLock::new();
    MODEL.get_or_init(LutAtmosphere::today)
}

fn calibration() -> Calibration {
    crate::SkyLook::default().calibration
}

/// What a frame is exposed and balanced for.
#[derive(Debug, Clone, Copy)]
struct Shown {
    /// The metered light over daylight's, in stops.
    metered: f64,
    white: [f64; 3],
    /// The share of the frame that is ground the sun is up on.
    sunlit: f64,
    /// Of that ground, the share shown at display white or over it.
    burnt: f64,
}

/// The way up of the ground met from `eye`, about the sphere's centre, along
/// `direction`; none where that is the sky.
fn ground_under(eye: DVec3, direction: DVec3, radius: f64) -> Option<DVec3> {
    let b = eye.dot(direction);
    let under = b * b - (eye.length_squared() - radius * radius);
    (under >= 0.0 && b < 0.0).then(|| (eye + direction * (-b - under.sqrt())).normalize())
}

/// The display level, before the highlights are rolled off, of ground of the
/// meter's grey under a light of one, exposed by `stops` over daylight's.
fn shown_ground(stops: f64) -> f64 {
    let look = crate::SkyLook::default();
    METER_REFLECTANCE / f64::from(look.calibration.reflectance)
        * (f64::from(look.exposure_ev) + stops).exp2()
}

/// The picture from `height` over `lon` degrees east.
fn shown(height: f64, lon: f64) -> Shown {
    let at = Geodetic {
        lon: lon.to_radians(),
        lat: LAT.to_radians(),
        height,
    };
    let eye = geodetic_to_ecef(at);
    let enu = enu_frame(at);
    let ground = Geodetic { height: 0.0, ..at };
    let sphere = AtmosphereFrame::at(ground);
    let dip = (sphere.radius / (sphere.radius + height)).acos();
    let down = dip + LIMB_OVER_CENTRE.to_radians();
    let forward = enu.y_axis * down.cos() - enu.z_axis * down.sin();
    let up = enu.x_axis.cross(forward);
    let half = 25f64.to_radians().tan();
    let right = enu.x_axis * half * 4.0 / 3.0;
    let rays = metering(eye, forward, right, up * half, &sphere, 0.0);
    let moment = Moment {
        to_sun_ecef: Sun::at_unix_seconds(INSTANT).direction_ecef,
        moon: None,
        compensation_ev: 0.0,
    };
    let (light, read) = model().light_metered(model(), ground, moment, &rays, calibration());
    let i = light.illumination;
    let read = read.expect("metered");
    let shown = shown_ground(f64::from(i.exposure_offset_ev_under(&calibration().camera)));
    let (mut frame, mut sunlit, mut burnt) = (0.0, 0.0, 0.0);
    for &(seen, w, direction) in &read.nodes {
        frame += w;
        let up = ground_under(eye - sphere.centre, direction, sphere.radius);
        if up.is_some_and(|up| up.dot(moment.to_sun_ecef) > 0.0) {
            sunlit += w;
            if luminance_of(seen.light) * shown >= 1.0 {
                burnt += w;
            }
        }
    }
    Shown {
        metered: f64::from(i.ev100 - DAYLIGHT_EV100),
        white: i.white_balance().map(f64::from),
        sunlit: sunlit / frame,
        burnt: if sunlit > 0.0 { burnt / sunlit } else { 0.0 },
    }
}

/// The most the exposure, in stops, and any channel of the white balance
/// change between two pictures in a row.
#[derive(Debug, Clone, Copy, Default)]
struct Largest {
    stops: f64,
    white: f64,
}

fn largest(pictures: &[Shown]) -> Largest {
    pictures
        .windows(2)
        .fold(Largest::default(), |most, pair| Largest {
            stops: most.stops.max((pair[1].metered - pair[0].metered).abs()),
            white: (0..3).fold(most.white, |m, c| {
                m.max((pair[1].white[c] - pair[0].white[c]).abs())
            }),
        })
}

/// The coarse steps of a crossing, in fine ones.
const FINE: usize = 10;

/// The camera at `height` carried out of the middle of the night, eastwards
/// for `east` of one and westwards for less than nought, by coarse steps of a
/// tenth of its height over the ground to where the day fills its frame; then
/// by fine ones, of a hundredth, over the coarse step the exposure changed
/// most in and its neighbours, and by halves of those. A fine step changes
/// the picture's exposure and white by `most` at most.
fn cross(height: f64, east: f64, most: Largest) {
    let coarse = (0.1 * height / LUT_RADIUS / LAT.to_radians().cos()).to_degrees();
    let (from, to) = (0.0, 140.0);
    let steps = ((to - from) / coarse).ceil() as usize;
    let at = |angle: f64| shown(height, MIDNIGHT + east * angle);
    let crossing: Vec<Shown> = (0..=steps).map(|i| at(from + coarse * i as f64)).collect();
    let (night, day) = (crossing[0], crossing[steps]);
    assert!(
        night.metered < -20.0 && day.metered > -1.0,
        "from the night into the day: {night:?} to {day:?}"
    );
    // Ground of the meter's grey keeps its colours wherever the sun is up on
    // more than a sliver, a hundredth, of the frame.
    for s in crossing.iter().filter(|s| s.sunlit > 0.01) {
        assert!(
            s.burnt <= 0.0,
            "{height} m, {east:+}: {:.0} % of the sunlit ground is white: {s:?}",
            100.0 * s.burnt
        );
    }
    let steepest = (0..steps)
        .max_by(|&i, &j| {
            let by = |i: usize| largest(&crossing[i..i + 2]).stops;
            by(i).total_cmp(&by(j))
        })
        .expect("steps");
    let start = from + coarse * (steepest as f64 - 1.0);
    let fine = |cut: usize| {
        let step = coarse / cut as f64;
        let pictures: Vec<Shown> = (0..=3 * cut).map(|i| at(start + step * i as f64)).collect();
        largest(&pictures)
    };
    let (whole, half) = (fine(FINE), fine(2 * FINE));

    let Largest { stops, white } = most;
    println!(
        "{height} m, {east:+}: steepest at {start:.1} deg from midnight; a step {whole:.4?}, \
         half a step {half:.4?}; at most {stops:.3} stops, {white:.4} of white"
    );
    assert!(
        whole.stops <= stops && whole.white <= white,
        "{height} m, {east:+}: a step of a hundredth of the height changes {whole:?}, \
         at most {stops:.3} stops and {white:.4} of white"
    );
    for (what, whole, half) in [
        ("exposure", whole.stops, half.stops),
        ("white balance", whole.white, half.white),
    ] {
        assert!(
            (0.4..=0.65).contains(&(half / whole)),
            "{height} m, {east:+}: half a step changes the {what} by {half}, a step by {whole}"
        );
    }
}

fn cross_both_edges(height: f64, stops: f64, white: f64) {
    for east in [1.0, -1.0] {
        cross(height, east, Largest { stops, white });
    }
}

// The bounds from under 10,000 km are what a crossing spread over the entry of a
// fifth of the frame changes at its steepest: some twenty stops, by a smooth
// step, for a picture moved by a hundredth of the height.

#[test]
#[ignore = "slow: from 400 km the day enters the frame without a jump, ~20 s on the CI runner"]
fn from_400_km_the_day_enters_the_frame_without_a_jump() {
    cross_both_edges(4.0e5, 1.462, 0.0685);
}

#[test]
fn from_1_000_km_the_day_enters_the_frame_without_a_jump() {
    cross_both_edges(1.0e6, 1.462, 0.0685);
}

#[test]
fn from_3_000_km_the_day_enters_the_frame_without_a_jump() {
    cross_both_edges(3.0e6, 1.455, 0.0682);
}

// From here the limb is the first ground to come out of the night, and only by
// its twilight: at some 22° from midnight on either side, a little ground at
// the frame's far edge takes the meter from the night, though the air before
// it is much of what is seen of it. Over a hundredth of the height the
// exposure falls by 5.042 stops at the most and the white moves by 0.2287, or
// by 0.2511 where the steps start elsewhere; the bounds are a twentieth over
// that. It is faster than from under, and it is still a fall and no jump.
#[test]
fn from_10_000_km_the_day_enters_the_frame_without_a_jump() {
    cross_both_edges(1.0e7, 5.3, 0.264);
}
