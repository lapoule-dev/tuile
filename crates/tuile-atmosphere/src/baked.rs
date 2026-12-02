// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A surface whose colour carries its light — a photogrammetry dataset, its
//! material `KHR_materials_unlit` — shown under the scene's light: the
//! filter on its colour, its CPU twin (`baked_light` in `seen.wgsl`).
//!
//! A texel of such a surface is not a reflectance: it is a photograph of
//! the place, the light of the day it was taken already in it — its sun,
//! its sky, its shadows, the camera's exposure and white balance. Lit again
//! as a reflectance, it is lit twice. The filter instead takes the
//! photograph as what the place looks like under the **reference light** —
//! the light the renderer's imagery is calibrated under, a clear day with
//! the sun 45° up ([`crate::Calibration`]) — and moves it from there with
//! the scene's light where the surface is:
//!
//! - **brightness**: the luminance of the light on level ground there over
//!   the reference's — 1 under the reference, so the texel shows as itself;
//!   less at dusk, at night, under the Moon; the light's own colour kept,
//!   which the frame's white balance treats as it treats every other
//!   surface;
//! - **contrast**: a power on the texel's luminance about a pivot, its hue
//!   kept. The photograph's contrast is its materials' and its sunlight's —
//!   shadows cast by a direct sun. The power follows the share of direct
//!   light in the light there against the reference's:
//!   `(1 + direct share) / (1 + reference's direct share)`, so that a
//!   photograph taken in sunlight keeps its contrast under a sun like the
//!   reference's, and loses up to half of it in log terms — the share a
//!   direct sun makes of it — under a light with no direct beam (an
//!   overcast, a twilight, a night lit by its sky). Continuous in every
//!   light, never stepped.
//!
//! Each number is the law's unless the dataset states it: a stated
//! brightness or contrast is honoured exactly; the pivot is the middle grey
//! the picture's own contrast turns about unless the dataset's is stated.

/// The revision of the law above. A film drawn with a dataset whose filter
/// states nothing is named by it, so that a revised law names new films
/// instead of handing back pictures made under the old one.
pub const LAW_REVISION: u32 = 1;

/// The luminance weights the renderer uses (Rec. 709).
pub const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// The middle grey a picture's contrast turns about, linear: the pivot of
/// the baked surface's contrast unless its dataset states its own.
pub const MIDDLE_GREY: f64 = 0.18;

fn luminance(c: [f64; 3]) -> f64 {
    LUMA[0] * c[0] + LUMA[1] * c[1] + LUMA[2] * c[2]
}

/// What a dataset states of its filter: each number the law's where it is
/// `None`, this one where it is given.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BakedFilter {
    /// The texel's luminance is multiplied by this, whatever the light.
    pub brightness: Option<f32>,
    /// The power on the texel's luminance about the pivot.
    pub contrast: Option<f32>,
    /// The luminance the contrast turns about, linear.
    pub pivot: Option<f32>,
}

/// The reference light a baked texel shows as itself under, from the
/// renderer's calibration: `(luminance of level ground's light, its direct
/// share)` — the sun 45° up through a clear day's air.
pub fn reference(sun: [f32; 3], sky: [f32; 3]) -> (f64, f64) {
    let up45 = std::f64::consts::FRAC_1_SQRT_2;
    let direct = [0, 1, 2].map(|c| f64::from(sun[c]) * up45);
    let level = [0, 1, 2].map(|c| direct[c] + f64::from(sky[c]));
    let y = luminance(level).max(1e-30);
    (y, luminance(direct) / y)
}

/// What the picture multiplies the renderer's light by under the
/// reference light, the look's camera at rest: its exposure (`exposure_ev`
/// stops, and the camera's response to a light the meter finds as the
/// reference's, `shown_ev_at_reference`) and its white balance's
/// luminance. A baked texel is divided by it as by the reference's light,
/// so that it shows as itself there — the look's exposure is the imagery's
/// calibration, which a photograph does not need; a shot's compensation,
/// and the meter's answer to any other light, still move it as they move
/// everything.
pub fn reference_gain(exposure_ev: f32, shown_ev_at_reference: f32, white: [f32; 3]) -> f64 {
    let w = white.map(f64::from);
    f64::from(exposure_ev + shown_ev_at_reference).exp2() * luminance(w).max(1e-30)
}

/// The light on level ground where a baked surface is, in the renderer's
/// units: all of it, and its direct part (the sun's and the Moon's beams).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightThere {
    pub level: [f64; 3],
    pub direct: [f64; 3],
}

/// The contrast's power the law gives under `there`, against the
/// reference's direct share.
pub fn law_contrast(there: &LightThere, reference_direct_share: f64) -> f64 {
    let y = luminance(there.level);
    let share = if y > 0.0 {
        (luminance(there.direct) / y).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (1.0 + share) / (1.0 + reference_direct_share.clamp(0.0, 1.0))
}

/// The texel `texel` (linear) as the surface sends it, in the renderer's
/// units, under the light `there`, the reference `(y_ref, share_ref)`
/// ([`reference()`]; the shader's `y_ref` is that luminance times the
/// picture's [`reference_gain`], which the pre-exposed light there
/// cancels; the twin is written with a gain of one) and what the dataset
/// states — a stated brightness the picture's own. Before the air between the
/// eye and the surface, and before the frame's white balance.
pub fn baked_light(
    texel: [f64; 3],
    there: &LightThere,
    (y_ref, share_ref): (f64, f64),
    stated: &BakedFilter,
) -> [f64; 3] {
    let k = stated
        .contrast
        .map_or_else(|| law_contrast(there, share_ref), f64::from);
    let pivot = stated.pivot.map_or(MIDDLE_GREY, f64::from).max(1e-6);
    let y = luminance(texel).max(1e-6);
    let shaped = texel.map(|v| v * (y / pivot).powf(k - 1.0));
    let lit = luminance(there.level).max(1e-30);
    let colour = there.level.map(|v| v / lit);
    let gain = stated.brightness.map_or(lit / y_ref.max(1e-30), f64::from);
    [0, 1, 2].map(|c| shaped[c] * gain * colour[c])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUN: [f32; 3] = [3.0, 3.0, 3.0];
    const SKY: [f32; 3] = [0.8, 0.9, 1.1];

    fn reference_light() -> LightThere {
        let up45 = std::f64::consts::FRAC_1_SQRT_2;
        let direct = SUN.map(|v| f64::from(v) * up45);
        LightThere {
            level: [0, 1, 2].map(|c| direct[c] + f64::from(SKY[c])),
            direct,
        }
    }

    /// `out` with the light's colour taken out, as a white balance under
    /// that light takes it out: what a texel's own hue is compared with.
    fn balanced(out: [f64; 3], there: &LightThere) -> [f64; 3] {
        let lit = luminance(there.level);
        [0, 1, 2].map(|c| out[c] * lit / there.level[c])
    }

    /// Under the reference light the texel comes back as itself, but for
    /// the light's colour, which the frame's white balance takes out.
    #[test]
    fn under_the_reference_light_a_texel_is_itself() {
        let r = reference(SUN, SKY);
        let there = reference_light();
        let lit = luminance(there.level);
        for texel in [[0.3, 0.19, 0.13], [0.9, 0.9, 0.9], [0.01, 0.02, 0.05]] {
            let out = baked_light(texel, &there, r, &BakedFilter::default());
            for c in 0..3 {
                let balanced = out[c] * lit / there.level[c];
                assert!((balanced - texel[c]).abs() < 1e-12, "{out:?} {texel:?}");
            }
        }
    }

    /// The light's luminance halved, the texel's is halved; no direct
    /// light, the contrast falls to (1 + 0) / (1 + share) of the
    /// reference's, a texel at the pivot staying where the gain puts it.
    #[test]
    fn brightness_follows_the_light_and_contrast_its_direct_share() {
        let r = reference(SUN, SKY);
        let half = LightThere {
            level: reference_light().level.map(|v| v * 0.5),
            direct: reference_light().direct.map(|v| v * 0.5),
        };
        let t = [0.3, 0.19, 0.13];
        let a = baked_light(t, &reference_light(), r, &BakedFilter::default());
        let b = baked_light(t, &half, r, &BakedFilter::default());
        assert!((luminance(b) / luminance(a) - 0.5).abs() < 1e-12);
        let flat = LightThere {
            level: SKY.map(f64::from),
            direct: [0.0; 3],
        };
        assert!((law_contrast(&flat, r.1) - 1.0 / (1.0 + r.1)).abs() < 1e-12);
        let grey = [MIDDLE_GREY; 3];
        let g = baked_light(grey, &flat, r, &BakedFilter::default());
        let expected = MIDDLE_GREY * luminance(flat.level) / r.0;
        assert!((luminance(g) - expected).abs() < 1e-12);
    }

    /// A stated brightness and contrast are what comes out, whatever the
    /// light: the luminance `brightness · pivot · (y / pivot)^contrast`,
    /// the light's colour taken out.
    #[test]
    fn stated_numbers_are_honoured_exactly() {
        let r = reference(SUN, SKY);
        let stated = BakedFilter {
            brightness: Some(0.7),
            contrast: Some(0.8),
            pivot: Some(0.25),
        };
        let t = [0.4, 0.3, 0.2];
        let y = luminance(t);
        for scale in [1.0, 0.3, 1e-3] {
            let there = LightThere {
                level: reference_light().level.map(|v| v * scale),
                direct: [0.0; 3],
            };
            let out = balanced(baked_light(t, &there, r, &stated), &there);
            let want = 0.7 * 0.25 * (y / 0.25_f64).powf(f64::from(0.8_f32));
            let got = luminance(out);
            assert!(((got - want) / want).abs() < 1e-6, "{got} {want}");
        }
    }

    /// Continuous in the light: no step as the direct beam goes (the sun
    /// setting) — a fine sweep moves the result by a fine amount, and never
    /// up. The light's colour taken out: the sky's blue is the white
    /// balance's to treat.
    #[test]
    fn the_filter_is_continuous_as_the_beam_goes() {
        let r = reference(SUN, SKY);
        let t = [0.3, 0.19, 0.13];
        let mut last: Option<f64> = None;
        for i in 0..=1000 {
            let beam = 1.0 - f64::from(i) / 1000.0;
            let direct = reference_light().direct.map(|v| v * beam);
            let there = LightThere {
                level: [0, 1, 2].map(|c| direct[c] + f64::from(SKY[c])),
                direct,
            };
            let y = luminance(balanced(
                baked_light(t, &there, r, &BakedFilter::default()),
                &there,
            ));
            if let Some(l) = last {
                assert!(
                    (y - l).abs() < 5e-3 * l.max(1e-9) + 1e-12,
                    "{i}: {l} -> {y}"
                );
                assert!(y <= l + 1e-15, "brighter as the beam goes, {i}: {l} -> {y}");
            }
            last = Some(y);
        }
    }
}
