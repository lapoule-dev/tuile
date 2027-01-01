// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **What a night ground is printed at, against noon.** A person standing
//! on the Normandy coast an hour and a half before a January sunrise, with
//! the sun sixteen degrees under the horizon, sees the ground drawn as
//! brightly as at midday while the sky above it is still twilight. This
//! file measures the two halves of that, separately, so that what is a law
//! and what is a fault can be told apart:
//!
//! - the **light on the ground**, before any camera: the sun is gone, so
//!   this is what the sky, the night floor
//!   ([`tuile_atmosphere::hillaire::SkyLight::least`]) and the Moon leave;
//! - the **exposure** the camera then chooses, which meters the frame and
//!   lifts a dark one.
//!
//! The product of the two is what a person sees. The engine is built to
//! print a night ground rather than a black one — the floor and the
//! exposure both say so in their own documentation — so a night that reads
//! as day is not in itself a broken law. What a measurement can say, and
//! this one does, is **by how much** the two disagree: how many stops the
//! night ground really is under noon, and how many it is after the camera
//! has had its say.
//!
//! No bound here is a target. They are wide, and they are placed where the
//! behaviour would have to change a great deal to cross them, so that this
//! file says what the engine does today and fails when that changes.

use tuile_atmosphere::hillaire::{metering, Moment};
use tuile_atmosphere::{AtmosphereFrame, AtmosphereParams, LutAtmosphere, SkyLook, Sun};
use tuile_core::geo::{enu_frame, geodetic_to_ecef, Geodetic};

/// The Mount, where this was seen.
const LON: f64 = -1.5115;
const LAT: f64 = 48.6361;

/// 2027-01-01T06:51:00Z — an hour and a half before sunrise there, the sun
/// about sixteen degrees under the horizon.
const BEFORE_DAWN: f64 = 1_798_786_260.0;
/// 2027-01-01T12:00:00Z, the same place: the sun about eighteen degrees up,
/// which is as high as it goes there in January.
const MIDDAY: f64 = 1_798_804_800.0;

/// The light on level ground at the Mount at `instant`, and the exposure
/// the default look then chooses, metering a frame that looks north from
/// a hundred metres up — the owner's view.
fn ground_and_exposure(instant: f64, model: &LutAtmosphere) -> ([f32; 3], [f32; 3], f32) {
    let ground = Geodetic {
        lon: LON.to_radians(),
        lat: LAT.to_radians(),
        height: 0.0,
    };
    let eye = geodetic_to_ecef(Geodetic {
        height: 100.0,
        ..ground
    });
    let enu = enu_frame(ground);
    let (forward, up) = (enu.y_axis, enu.z_axis);
    let right = forward.cross(up).normalize();
    let half = (25f64).to_radians().tan();
    let metered = metering(
        eye,
        forward,
        right * half * 1.5,
        up * half,
        &AtmosphereFrame::at(ground),
        0.0,
    );
    let moment = Moment {
        to_sun_ecef: Sun::at_unix_seconds(instant).direction_ecef,
        moon: None,
        compensation_ev: 0.0,
    };
    let look = SkyLook::default();
    let light = model.light(model, ground, moment, &metered, look.calibration);
    // `level_reference` is the light level ground really has where this was
    // worked out, the night floor included, as the tables give it.
    // `ground` is only the scale a fragment's own reading is multiplied by
    // and is the same at every hour, which is why it says nothing here.
    (
        light.level_reference,
        light.least,
        look.exposure_scale(&light),
    )
}

fn luminance(c: [f32; 3]) -> f64 {
    0.2126 * f64::from(c[0]) + 0.7152 * f64::from(c[1]) + 0.0722 * f64::from(c[2])
}

/// **The sun under the horizon takes the light off the ground, and the
/// camera gives most of it back.** Both halves are measured: what the
/// ground is lit by, and what it is printed at.
#[test]
fn a_night_ground_is_printed_within_a_few_stops_of_noon() {
    let model = LutAtmosphere::of(AtmosphereParams::default());
    let (day_ground, _, day_exposure) = ground_and_exposure(MIDDAY, &model);
    let (night_ground, night_least, night_exposure) = ground_and_exposure(BEFORE_DAWN, &model);

    let lit_stops = (luminance(day_ground) / luminance(night_ground)).log2();
    let printed_stops = (luminance(day_ground) * f64::from(day_exposure)
        / (luminance(night_ground) * f64::from(night_exposure)))
    .log2();
    let floor_stops = (luminance(day_ground) / luminance(night_least).max(1e-30)).log2();
    println!(
        "the Mount before dawn against its midday: lit {lit_stops:.1} stops under, \
         printed {printed_stops:.1} stops under; the night floor is {floor_stops:.1} \
         stops under the day's ground light. Exposure x{day_exposure:.4} by day, \
         x{night_exposure:.4} at night."
    );

    // **The law holds.** The sun is sixteen degrees under the horizon, so
    // the ground keeps only what the sky, the floor and the Moon leave it:
    // measured, seventeen stops under its own midday. A ground lit within
    // ten stops of midday with no sun on it would be a broken law.
    assert!(
        lit_stops > 10.0,
        "a ground with no sun on it is lit all but as brightly as at midday: \
         {lit_stops} stops"
    );
    // **And the camera gives almost all of it back.** Metering a dark frame
    // it raises the exposure by about sixteen stops, so what is printed is
    // a little over one stop under midday — which is why a night reads as a
    // slightly dim day on screen. This is a look's doing, not a fault in
    // the light: `CameraResponse::night_depth_ev` and `shown_floor` are
    // what would change it, and both are what they were at v0.20.0.
    assert!(
        printed_stops < 4.0,
        "the night is printed {printed_stops} stops under midday, which is darker \
         than this engine has printed it: the look changed, say so on purpose"
    );
    assert!(
        printed_stops > 0.0,
        "a night ground is printed brighter than a midday one: {printed_stops} stops"
    );
}

/// **The night floor is a floor, not a light added to the day.** It stands
/// well under the light of a midday ground, so nothing lit by the sun is
/// touched by it.
#[test]
fn the_night_floor_stands_well_under_a_midday_ground() {
    let model = LutAtmosphere::of(AtmosphereParams::default());
    let (day_ground, _, _) = ground_and_exposure(MIDDAY, &model);
    let (_, night_least, _) = ground_and_exposure(BEFORE_DAWN, &model);
    let stops = (luminance(day_ground) / luminance(night_least).max(1e-30)).log2();
    // Measured at nineteen stops. The floor is 1/64 of noon since v0.22.0,
    // where it was 1/16 before: the night has only grown darker.
    assert!(
        stops > 12.0,
        "the floor under a night ground is within {stops} stops of a midday ground"
    );
}
