// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How a renderer draws the physical atmosphere: what it calibrates the
//! light against, how its camera is exposed and graded, how large the
//! discs are drawn and how finely the air is marched — every value the
//! GPU uniform ([`crate::gpu::AtmosphereUniform`]) reads of a look, apart
//! from the light itself.
//!
//! A film's look (`tuile_film::Look`) carries these among its own; an
//! interactive viewer has no film look and takes [`SkyLook::default`], which
//! is the film's default to the bit, tuned by the same [`AirTuning`] — so
//! that the sky a viewer shows and the sky a film renders of the same
//! moment are one sky.

use crate::hillaire::{Calibration, SkyLight};
use crate::illumination::CameraResponse;
use crate::towns::TownLook;
use crate::tuning::{
    AirTuning, DEFAULT_HIGHLIGHT_KNEE, DEFAULT_MARCH_STEPS, DEFAULT_VEIL_BOUND,
    DEFAULT_VEIL_RELEASE,
};

/// What a renderer's look says of the physical atmosphere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyLook {
    /// The lights the imagery was calibrated under, its reflectance and the
    /// camera ([`crate::LutAtmosphere::light`]).
    pub calibration: Calibration,
    /// The exposure in stops before the camera's own (its auto-exposure).
    pub exposure_ev: f32,
    /// Stops a shot is opened by over what the camera meters, the whole
    /// picture alike: a photographed ground and the sky with it
    /// ([`crate::hillaire::Moment::compensation_ev`]). Not `exposure_ev`, which such a ground is shown apart
    /// from: its brightness is set against the look's own.
    pub compensation_ev: f32,
    /// The look's white balance, under the light's.
    pub white_balance: [f32; 3],
    /// The linear luminance where the roll-off of highlights begins.
    pub highlight_knee: f32,
    /// The air's light over the ground's, in stops: the sky and the veil
    /// the air lays over far ground, both raised (or lowered) by it, the
    /// ground's own light not. A host that exposes for its imagery (a
    /// photograph already lit, shown near its own brightness) takes the
    /// air down with it; this brings the air back. Zero for a film, whose
    /// exposure is one for the whole frame. Read by the viewer's sky and
    /// ground (`air_graded`), not by a film's passes.
    pub air_ev: f32,
    /// The air's saturation, about its luminance: the sky and the veil,
    /// not the ground's own light. One is none. A film grades its whole
    /// frame's saturation (`tuile_film::Look::saturation`) and keeps this at
    /// one.
    pub air_saturation: f32,
    /// How much of the air's grade (`air_ev`, `air_saturation`) the veil
    /// over the ground takes, 0 to 1; one, the default, grades it as the
    /// sky. Seen from high over the ground the veil is most of what the
    /// ground is seen through, and a grade that brings a slate sky back to
    /// blue turns the whole ground blue with it: a host lowers this to keep
    /// the sky's grade off the ground.
    pub air_veil: f32,
    /// How many times its true size the sun's disc is drawn, and the
    /// Moon's.
    pub sun_scale: f32,
    pub moon_scale: f32,
    /// The camera's glare about the discs, a clean lens's at 1; 0: none.
    pub glare: f32,
    /// [`crate::tuning::VEIL_BOUND`].
    pub veil_bound: f32,
    /// [`crate::tuning::VEIL_RELEASE`].
    pub veil_release: f32,
    /// The local tone ([`crate::tone`]), drawn by a renderer whose last pass
    /// reads the grid: the viewer's frame where its device builds it.
    pub local_tone: crate::tone::LocalTone,
    /// [`crate::tuning::MARCH_STEPS`] and its high twin.
    pub march_steps: [u32; 2],
    /// How the night lights' towns are drawn, where a renderer holds night
    /// lights ([`crate::towns`]).
    pub towns: TownLook,
    /// How imagery that is a photograph but states no light of its own is
    /// shaded, where the look states it ([`PhotoShade`]). `None`, the
    /// default, lights it as a reflectance under the calibrated air, as
    /// it always was. Drawn by the viewer's ground; a film does not draw
    /// it yet, and its look never states it (`tuile_film_gpu`'s
    /// `sky_look`).
    pub photo_shade: Option<PhotoShade>,
    /// The ground height, metres over the ellipsoid, the viewer's exposure
    /// meter reads over, where a host states it: the meter meets that
    /// ground instead of the ground under the eye. `None`, the default, the
    /// ground under the eye as it is known. The light is worked out where
    /// it always was; only what the meter meets moves. A film's meter reads
    /// its own (`tuile_film_gpu`'s `sky_look` never states it).
    pub metered_over: Option<f64>,
}

/// How a photograph draped as imagery is shaded under the physical
/// atmosphere, where a look states it ([`SkyLook::photo_shade`]): its own
/// picture under a reference light, darkened where the light there is less
/// than the reference's — by a cast shadow wholly, by its own facing in
/// part — rather than lit a second time as a reflectance, which burns its
/// snow and turns its shadows blue.
///
/// Every number is a statement, none is calibrated: [`Default`] holds the
/// values it was first drawn with, chosen by eye on a few alpine views.
/// Calibrating them against photographs of known light (the way the air's
/// look is fitted) is owed before any of them is a default of the picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhotoShade {
    /// How much of its own facing the ground takes, 0 to 1: 0 shades a
    /// slope as level ground, 1 as its facet alone. Unitless.
    pub own_facing: f32,
    /// The most the light on a slope facing the sun may gain over the
    /// reference's, as a ratio of luminances (≥ 1).
    pub most_gain: f32,
    /// How much of the shade's colour the shaded ground takes, 0 (grey) to
    /// 1 (the sky's whole colour).
    pub shade_tint: f32,
    /// The same, for ground the sun lights more than the reference.
    pub sunlit_tint: f32,
    /// How much of the light's own colour the picture takes, 0 (grey) to
    /// 1 (all of it).
    pub light_colour: f32,
    /// The least cosine between the reference ground's up and the sun: the
    /// reference is lit as if the sun stood at least that high (0.5: 30°
    /// up), so that a low sun still lights the picture. Plausibly the
    /// lowest sun aerial surveys are flown under, which nobody has checked
    /// against the imagery's metadata yet.
    pub reference_facing: f32,
    /// The cosine of the sun on a facet over which level ground's direct
    /// light fades in from none at the terminator, 0 to 1, above zero.
    pub terminator: f32,
    /// The gains, as ratios of luminances, over which the tint moves from
    /// `shade_tint` to `sunlit_tint`: the first below the second.
    pub highlight: [f32; 2],
}

impl Default for PhotoShade {
    /// The values the shading was first drawn with, by eye: not calibrated.
    fn default() -> Self {
        Self {
            own_facing: 0.5,
            most_gain: 1.5,
            shade_tint: 0.8,
            sunlit_tint: 0.25,
            light_colour: 0.5,
            reference_facing: 0.5,
            terminator: 0.25,
            highlight: [0.7, 1.1],
        }
    }
}

impl Default for SkyLook {
    /// A film's default look (`tuile_film::Look::default`), as its
    /// atmosphere reads it.
    fn default() -> Self {
        Self {
            calibration: Calibration {
                // The film's `Vec3 × f32`, channel by channel: the same
                // floats, as `air-defaults.toml` writes them.
                sun: crate::air_defaults::LOOK_CALIBRATION_SUN_RGB,
                sky: crate::air_defaults::LOOK_CALIBRATION_SKY_RGB,
                reflectance: crate::air_defaults::LOOK_REFLECTANCE,
                camera: CameraResponse::TODAY,
            },
            exposure_ev: crate::air_defaults::LOOK_EXPOSURE_EV,
            compensation_ev: 0.0,
            white_balance: [1.0; 3],
            highlight_knee: DEFAULT_HIGHLIGHT_KNEE,
            air_ev: 0.0,
            air_saturation: 1.0,
            air_veil: 1.0,
            sun_scale: 1.0,
            moon_scale: 1.0,
            glare: 1.0,
            veil_bound: DEFAULT_VEIL_BOUND,
            veil_release: DEFAULT_VEIL_RELEASE,
            local_tone: crate::tuning::DEFAULT_LOCAL_TONE,
            march_steps: DEFAULT_MARCH_STEPS,
            towns: TownLook::default(),
            photo_shade: None,
            metered_over: None,
        }
    }
}

impl SkyLook {
    /// This look under the tuning values a host read, as a film's look is
    /// tuned (`tuile_film::Look::tuned`): the camera, the veil's bound, the
    /// march and the knee are the tuning's; the reflectance, the exposure
    /// and the calibration's lights those set.
    pub fn tuned(self, air: &AirTuning) -> Self {
        let t = &air.look;
        Self {
            calibration: Calibration {
                sun: t.sun_light.unwrap_or(self.calibration.sun),
                sky: t.sky_light.unwrap_or(self.calibration.sky),
                reflectance: t.reflectance.unwrap_or(self.calibration.reflectance),
                camera: air.camera,
            },
            exposure_ev: t.exposure_ev.unwrap_or(self.exposure_ev),
            compensation_ev: t.compensation_ev.unwrap_or(self.compensation_ev),
            highlight_knee: air.highlight_knee,
            veil_bound: air.veil_bound,
            veil_release: air.veil_release,
            local_tone: air.local_tone,
            march_steps: air.march_steps,
            photo_shade: t.photo_shade.or(self.photo_shade),
            metered_over: t.metered_over.or(self.metered_over),
            ..self
        }
    }

    /// The linear multiplier a picture under `light` is exposed by: the
    /// look's stops and the camera's — what a film's
    /// `Look::lit_by(..).exposure_scale()` is.
    pub fn exposure_scale(&self, light: &SkyLight) -> f32 {
        (self.exposure_ev
            + light
                .illumination
                .exposure_offset_ev_under(&self.calibration.camera))
        .exp2()
    }

    /// The white balance under `light`: the look's times the camera's.
    pub fn white_balance_under(&self, light: &SkyLight) -> [f32; 3] {
        let w = light.illumination.white_balance();
        [0, 1, 2].map(|c| self.white_balance[c] * w[c])
    }
}

/// Rec. 709 luminance weights, as the shaders' `luma`.
pub const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// The luminance of a linear colour.
pub fn luminance(c: [f64; 3]) -> f64 {
    LUMA[0] * c[0] + LUMA[1] * c[1] + LUMA[2] * c[2]
}

/// `roll_off` in `seen.wgsl`, on the CPU: past `knee`, a colour's luminance
/// is bent towards one by a `tanh`, its channels keeping their ratios —
/// nothing is clipped here; a display clips each channel at one after it.
/// Below the knee, the identity; a knee of one or more rolls nothing off
/// (a picture whose highlights are rolled off by a later pass, the local
/// tone's: [`crate::tone`]). Held to the shader by
/// `tests/disc_seen.rs`.
pub fn roll_off(linear: [f64; 3], knee: f64) -> [f64; 3] {
    if knee >= 1.0 {
        return linear;
    }
    let lit = luminance(linear);
    if lit <= knee {
        return linear;
    }
    let bent = knee + (1.0 - knee) * ((lit - knee) / (1.0 - knee)).min(10.0).tanh();
    linear.map(|v| v * bent / lit)
}

/// What a display shows of a linear, pre-exposed colour under `look`'s
/// grade, before the transfer curve: the white balance `white`, the
/// roll-off of highlights at the look's knee, each channel cut at one —
/// the viewer's `graded` and a film's `present` without its contrast,
/// saturation and lens glare, which are one, one and an addition.
pub fn displayed(linear: [f64; 3], white: [f32; 3], knee: f32) -> [f64; 3] {
    let balanced = [0, 1, 2].map(|c| linear[c] * f64::from(white[c]));
    roll_off(balanced, f64::from(knee)).map(|v| v.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The roll-off at a knee of one half, each channel cut at one, against
    /// the table tuile-radiometry's film model is held to as well
    /// (`film::tests::the_roll_off_is_the_renderers`), without either crate
    /// depending on the other.
    #[test]
    fn the_roll_off_meets_its_reference_table() {
        let table: [([f64; 3], [f64; 3]); 5] =
            include!("../../tuile-radiometry/tests/shared/roll_off.in");
        for (c, want) in table {
            let got = roll_off(c, 0.5).map(|v| v.clamp(0.0, 1.0));
            for k in 0..3 {
                assert!((got[k] - want[k]).abs() < 1e-12, "{c:?} {k}: {got:?}");
            }
        }
    }

    #[test]
    fn under_the_knee_the_roll_off_is_the_identity() {
        let c = [0.3, 0.45, 0.2];
        assert!(luminance(c) < 0.5);
        assert_eq!(roll_off(c, 0.5), c);
    }

    #[test]
    fn past_the_knee_luminance_bends_towards_one_and_hue_is_kept() {
        let c = [6.0, 3.0, 0.5];
        let r = roll_off(c, 0.5);
        let y = luminance(r);
        assert!(y < 1.0 && y > 0.99, "{y}");
        assert!((r[0] / r[1] - 2.0).abs() < 1e-12);
        // A sun thousands of times white: one, to a part in a hundred
        // million (the shader's f32 rounds it to one).
        assert!((luminance(roll_off([1e4; 3], 0.5)) - 1.0).abs() < 1e-8);
    }
}
