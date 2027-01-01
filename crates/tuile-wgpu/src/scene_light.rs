// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The light of a frame as a host sets it: the instant and its sun, whether
//! the ground is lit, the ambient floor under the sun's shading, the air
//! between the eye and the ground, and when the sky has turned enough to be
//! drawn again.
//!
//! Every host that draws the globe through [`crate::TileRenderer`] — the
//! viewers, an application embedding the globe — reads its light from here,
//! so the same instant and the same choice give the same picture everywhere.
//!
//! - **The physical atmosphere** ([`crate::Atmosphere`] enabled, drawn with
//!   [`crate::TileRenderer::draw_atmosphere`]): the sky past the ground, and
//!   every ground fragment lit by the sun and the Moon where it is and seen
//!   through the air — the film's model.
//! - **Without it**, a lit fragment is its imagery times
//!   `ambient + (1 − ambient) · lambert` (`shader.wgsl`, `shade`), the sun's
//!   cosine over the surface's normal, under the closed-form haze of
//!   [`ground_view`]: the ground is never darker than [`GROUND_AMBIENT`] of
//!   its imagery, night included.
//! - **Unlit** ([`Lighting::Off`]), the ground is the imagery exactly as
//!   sampled, whatever the atmosphere; the sky is drawn either way.

use glam::DVec3;
use tuile_atmosphere::{AerialAir, AerialPerspective, Sun};

use crate::{Atmosphere, ViewUniform};

/// How much of a surface's colour survives facing away from the light.
///
/// Not a physical quantity — it stands in for every bounce the single-bounce
/// lighting does not model. At 0 an unlit slope is pure black, which no
/// daylit terrain ever is; at 1 the shading disappears and with it every hint
/// of relief the mesh carries.
pub const GROUND_AMBIENT: f32 = 0.5;

/// How much air to put between the eye and the ground on the path without
/// the physical atmosphere, when the air is shown: all of the host's
/// [`AerialAir`], whose own strength scales it.
///
/// 1.0 is the physical atmosphere, and the physical atmosphere is the right
/// answer: Earth's own haze is already the cue people read, and anything
/// above it starts hiding the ground it is meant to place. This sat at 1.6
/// while the optical depth was computed wrongly, which is the usual way a
/// fudge factor gets in — it was compensating for a bug, not for the physics.
pub const HAZE_STRENGTH: f32 = 1.0;

/// The real picture's view in the shader (`view.params.y`): lit.
pub const VIEW_REAL: usize = 0;

/// The unlit view's index in the shader (`DIAGNOSTIC_UNLIT`): the imagery as
/// sampled, the sun and the air off. What the real picture is drawn as when
/// the lighting is off.
pub const VIEW_UNLIT: usize = 1;

/// The departure view's index in the shader (`DIAGNOSTIC_DEPARTURE`): the
/// ground shaded by how far the surface drawn stands from the ground its
/// own mesh states, signed.
///
/// # What it measures, and what it does not
///
/// The surface drawn is the flat facet; the ground its mesh states is the
/// curve through that facet's own vertices. The difference is the facet's
/// **sag** — the half of a cut's departure from the body that takes ground
/// away and opens a hole — and it is negative almost everywhere, because a
/// flat facet on a curved body passes under the curve through its corners.
/// Positive readings are the stitch, where an edge vertex is slid onto a
/// neighbour's line, and saddles.
///
/// The other half — the **bulge**, a facet laid as a supporting plane
/// standing over the body — is not in this view, and saying so matters
/// because it is what swallows a low camera. Showing it would mean
/// measuring against the body rather than against the mesh, and the mesh
/// does not carry how far its own vertices were lifted off the body
/// (`tuile_simplify::Grid::support`): that is a per-vertex quantity the
/// wire format has no room for yet. Until it does, the bulge is held by
/// the baker's own test (`tuile-terrain/tests/cut_on_the_globe.rs`) and
/// the sag is what is on screen.
pub const VIEW_DEPARTURE: usize = 9;

/// The departure view's floor, metres (`DEPARTURE_FLOOR_M`): a facet
/// nearer the ground than this is drawn as on it.
///
/// **It is the arithmetic's own floor and not a choice of taste.** Both
/// terms of the difference are a length from the body's centre less its
/// radius, taken in f32, and f32 resolves a length of 6 378 km to
/// `6_378_137 × 2⁻²³`, about three quarters of a metre. Two of them, and a
/// reading under a couple of metres is noise. Set lower, the view speckles
/// orange and blue over ground that is exactly where it should be —
/// measured, and the reason this figure is what it is.
///
/// What that costs is the centimetres: this view cannot see a departure
/// smaller than a few metres, and the cut's departure at level 10 and
/// below is smaller than that. Those levels are covered on the CPU
/// (`tuile-terrain/tests/cut_on_the_globe.rs`), where the arithmetic is
/// f64 and the body is not a thing being drawn.
pub const DEPARTURE_FLOOR_M: f32 = 3.0;

/// How many decades of metres the departure view's ramp spans above
/// [`DEPARTURE_FLOOR_M`] (`DEPARTURE_DECADES`): four, which is three
/// metres to thirty kilometres.
///
/// Decades and not metres because the quantity is a sag, and a sag is the
/// square of a span: it runs from a few metres inside a tile of a valley
/// to tens of kilometres inside the root's facets, and no ramp in metres
/// reads at both ends. The legend states the same decades
/// ([`departure_legend`]), from these constants, so the picture and the
/// figures beside it cannot drift apart.
pub const DEPARTURE_DECADES: u32 = 4;

/// The metre value at each step of the departure view's ramp, coarsest
/// first: one per decade, ending at the floor.
///
/// What a legend beside the picture is written from — and what a test
/// holds the shader's own numbers to.
#[must_use]
pub fn departure_legend() -> Vec<f32> {
    (0..=DEPARTURE_DECADES)
        .rev()
        .map(|decade| DEPARTURE_FLOOR_M * 10f32.powi(decade as i32))
        .collect()
}

/// The departure view's colour for a facet on the ground, linear.
pub const DEPARTURE_ON_IT: [f32; 3] = [0.42, 0.42, 0.42];
/// The ramp for a facet **under** the ground its mesh states, from the
/// floor to the coarsest step.
pub const DEPARTURE_UNDER: [[f32; 3]; 2] = [[0.62, 0.93, 1.0], [0.04, 0.09, 0.85]];
/// The ramp for a facet **over** it, from the floor to the coarsest step.
pub const DEPARTURE_OVER: [[f32; 3]; 2] = [[1.0, 0.94, 0.55], [0.85, 0.04, 0.04]];

/// The departure view's colour for `metres`, negative under the ground the
/// mesh states: the shader's `departure_colour`, in Rust, so a legend
/// beside the picture is painted with the ramp the picture is painted with
/// and not with one that looks like it. A test holds the two together.
#[must_use]
pub fn departure_colour(metres: f32) -> [f32; 3] {
    let m = metres.abs();
    if m < DEPARTURE_FLOOR_M {
        return DEPARTURE_ON_IT;
    }
    let decades = (m / DEPARTURE_FLOOR_M).log10();
    let t = (decades / f64::from(DEPARTURE_DECADES) as f32).clamp(0.0, 1.0);
    let [near, far] = if metres < 0.0 {
        DEPARTURE_UNDER
    } else {
        DEPARTURE_OVER
    };
    [0, 1, 2].map(|k| near[k] + (far[k] - near[k]) * t)
}

/// How far the sky turns, radians per second of the scene's clock: the
/// Earth's rotation, which carries the sun, the Moon and the stars across the
/// picture together.
pub const SKY_RADIANS_PER_SECOND: f64 = 7.292_115e-5;

/// A turn of the sky smaller than this since the picture on screen was drawn
/// is not drawn: a tenth of a milliradian. At 2400 × 1436 pixels over sixty
/// degrees a star moves by a seventh of a pixel, and a slope's shading by
/// three hundredths of one of 255 levels. At the real clock's rate that is
/// one picture every 1.4 s; at a timelapse's, every frame.
pub const SKY_STILL_RADIANS: f64 = 1.0e-4;

/// Whether the ground is lit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lighting {
    /// The imagery as sampled: no sun, no air. The viewers' default.
    #[default]
    Off,
    /// Lit by the sun where it stands (and, with the physical atmosphere
    /// on, by the Moon and seen through the air).
    On,
}

impl Lighting {
    /// `on` or `off` — and, as a phone's settings switch keeps a boolean,
    /// `1`/`0`, `true`/`false`, `yes`/`no` — in any case. Anything else is
    /// the sentence that says what it takes.
    pub fn named(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "yes" => Ok(Self::On),
            "off" | "0" | "false" | "no" => Ok(Self::Off),
            _ => Err(format!("lighting is on or off, not {text:?}")),
        }
    }

    /// `on` or `off`: what [`Lighting::named`] reads back.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    pub fn is_on(self) -> bool {
        self == Self::On
    }
}

/// The light of one frame: the scene's instant and the sun it puts in the
/// sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneLight {
    /// The scene's instant, Unix seconds UTC.
    pub instant: f64,
    /// The sun at that instant, where the atmosphere's lights put it: the
    /// sun the ground is shaded by on the path without the physical
    /// atmosphere, and the one its haze is lit by.
    pub sun: Sun,
}

impl SceneLight {
    /// The light of a frame drawn at `wall` (Unix seconds, the wall's
    /// clock): `atmosphere`'s clock gives the instant — a host that keeps
    /// its own time sets the clock first ([`tuile_atmosphere::SceneClock::set`])
    /// — and its lights the sun, seen from `eye` (ECEF).
    pub fn of(atmosphere: &Atmosphere, wall: f64, eye: DVec3) -> Self {
        let instant = atmosphere.instant(wall);
        let sun = Sun::from_direction(atmosphere.lights.at(instant, eye).to_sun);
        Self { instant, sun }
    }

    /// The sun as the shader reads it ([`ViewUniform::sun_dir`]): the
    /// direction its light travels, ECEF, `w` unused.
    pub fn sun_dir(&self) -> [f32; 4] {
        let d = self.sun.light_travel_direction().as_vec3();
        [d.x, d.y, d.z, 0.0]
    }
}

/// The ground's parameters for the shader ([`ViewUniform::params`]): the
/// ambient floor, the view drawn and the tiles' outlines.
///
/// `view` is the shader's view (`view.params.y`): [`VIEW_REAL`] for the real
/// picture, a diagnostic otherwise. With the lighting off the real picture
/// is drawn as [`VIEW_UNLIT`]; every other view is drawn as asked.
pub fn ground_params(lighting: Lighting, view: usize, outlines: bool) -> [f32; 4] {
    let drawn = if view == VIEW_REAL && !lighting.is_on() {
        VIEW_UNLIT
    } else {
        view
    };
    let outlines = if outlines { 1.0 } else { 0.0 };
    [GROUND_AMBIENT, drawn as f32, outlines, 0.0]
}

/// The strength of the closed-form haze ([`ground_view`]): [`HAZE_STRENGTH`]
/// when the atmosphere is on and the host shows the air, none otherwise —
/// strength 0 is what turns the haze off, the shader short-circuits on it.
/// With the physical atmosphere drawn, the shader never reads it.
pub fn haze_strength(atmosphere: &Atmosphere, air_shown: bool) -> f32 {
    if air_shown && atmosphere.enabled {
        HAZE_STRENGTH
    } else {
        0.0
    }
}

/// One eye's view uniform: its projection (`view_proj`, against
/// `render_origin`), the frame's sun, the ground's `params`
/// ([`ground_params`]) and the closed-form air between `eye` (ECEF) and the
/// ground at `strength` ([`haze_strength`]).
pub fn ground_view(
    view_proj: [f32; 16],
    light: &SceneLight,
    params: [f32; 4],
    eye: DVec3,
    render_origin: DVec3,
    air: &AerialAir,
    strength: f32,
) -> ViewUniform {
    ViewUniform {
        view_proj,
        sun_dir: light.sun_dir(),
        params,
        atmosphere: AerialPerspective::of_air(eye, render_origin, &light.sun, air, strength),
    }
}

/// Whether the sky has not turned enough between the instant of the
/// picture on screen (`shown`) and `instant` to be drawn again
/// ([`SKY_STILL_RADIANS`]).
pub fn sky_still(shown: f64, instant: f64) -> bool {
    ((instant - shown).abs() * SKY_RADIANS_PER_SECOND) < SKY_STILL_RADIANS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AtmosphereConfig, Lights};
    use tuile_core::geo::{geodetic_to_ecef, Geodetic};

    /// 2026-06-21 12:00 UTC: the June solstice, noon at Greenwich.
    const SOLSTICE_NOON: f64 = 1_782_043_200.0;

    /// The point at `lat`, `lon` (degrees) and `height` (metres), ECEF.
    fn at(lat: f64, lon: f64, height: f64) -> DVec3 {
        geodetic_to_ecef(Geodetic {
            lon: lon.to_radians(),
            lat: lat.to_radians(),
            height,
        })
    }

    /// The Earth's atmosphere, its clock started at `wall` and set to
    /// `instant`, as a host keeping its own time sets it.
    fn earth_at(instant: f64, wall: f64, eye: DVec3) -> Atmosphere {
        let mut atmosphere = Atmosphere::new(
            AtmosphereConfig::earth(tuile_atmosphere::ClockSettings::default()),
            wall,
            eye,
        );
        atmosphere.clock.set(instant, wall);
        atmosphere
    }

    /// **The shader's own numbers**: the unlit view is the shader's
    /// `DIAGNOSTIC_UNLIT`, the real picture its `DIAGNOSTIC_OFF`.
    #[test]
    fn the_views_are_the_shaders() {
        let wgsl = include_str!("shader.wgsl");
        assert!(wgsl.contains(&format!("const DIAGNOSTIC_UNLIT: f32 = {}.0;", VIEW_UNLIT)));
        assert!(wgsl.contains(&format!("const DIAGNOSTIC_OFF: f32 = {}.0;", VIEW_REAL)));
        assert!(wgsl.contains(&format!(
            "const DIAGNOSTIC_DEPARTURE: f32 = {}.0;",
            VIEW_DEPARTURE
        )));
    }

    /// **The departure view's ramp is the legend's**: the floor and the
    /// decades the shader shades by are the ones the legend beside the
    /// picture prints, so a colour read off the one means what the other
    /// says it means.
    #[test]
    fn the_departure_ramp_is_the_legend_it_is_read_with() {
        let wgsl = include_str!("shader.wgsl");
        assert!(wgsl.contains(&format!(
            "const DEPARTURE_FLOOR_M: f32 = {DEPARTURE_FLOOR_M:.1};"
        )));
        assert!(wgsl.contains(&format!(
            "const DEPARTURE_DECADES: f32 = {DEPARTURE_DECADES}.0;"
        )));
        // Coarsest first, a decade a step, ending on the floor — so the
        // legend reads from the kilometres a root's facet sags down to the
        // centimetres a tile of a street does.
        let legend = departure_legend();
        assert_eq!(legend.len() as u32, DEPARTURE_DECADES + 1);
        assert_eq!(legend.last().copied(), Some(DEPARTURE_FLOOR_M));
        for pair in legend.windows(2) {
            assert!((pair[0] / pair[1] - 10.0).abs() < 1e-3, "{pair:?}");
        }
        assert!(legend[0] > 1000.0, "the ramp stops short of a root's sag");
        // The floor is what f32 can resolve at the body's radius, and a
        // ramp that started under it would shade the arithmetic's own
        // noise: measured as orange and blue speckle over ground that is
        // exactly where it should be.
        let f32_step_at_the_radius = 6_378_137.0 * f32::EPSILON;
        assert!(
            DEPARTURE_FLOOR_M > 2.0 * f32_step_at_the_radius,
            "{DEPARTURE_FLOOR_M} m is under the {f32_step_at_the_radius} m f32 resolves there"
        );
        // The ramp itself, colour for colour: the legend is painted from
        // [`departure_colour`] and the ground from the shader's, so the
        // two ends of each ramp and the colour of ground on the body have
        // to be the same numbers in both.
        // WGSL writes a whole number as `1.0`, Rust as `1`.
        let wgsl_f = |v: f32| {
            if v.fract() == 0.0 {
                format!("{v:.1}")
            } else {
                format!("{v}")
            }
        };
        let vec3 = |c: [f32; 3]| {
            format!(
                "vec3f({}, {}, {})",
                wgsl_f(c[0]),
                wgsl_f(c[1]),
                wgsl_f(c[2])
            )
        };
        assert!(
            wgsl.contains(&format!("return {};", vec3(DEPARTURE_ON_IT)))
                || wgsl.contains("vec3f(0.42)")
        );
        assert!(wgsl.contains(&format!(
            "mix({}, {}, t)",
            vec3(DEPARTURE_UNDER[0]),
            vec3(DEPARTURE_UNDER[1])
        )));
        assert!(wgsl.contains(&format!(
            "mix({}, {}, t)",
            vec3(DEPARTURE_OVER[0]),
            vec3(DEPARTURE_OVER[1])
        )));
        // And the function agrees with its own ends and its floor.
        assert_eq!(departure_colour(0.0), DEPARTURE_ON_IT);
        assert_eq!(departure_colour(-DEPARTURE_FLOOR_M), DEPARTURE_UNDER[0]);
        assert_eq!(departure_colour(DEPARTURE_FLOOR_M), DEPARTURE_OVER[0]);
        let same = |got: [f32; 3], want: [f32; 3]| {
            assert!(
                (0..3).all(|k| (got[k] - want[k]).abs() < 1e-6),
                "{got:?} vs {want:?}"
            );
        };
        same(departure_colour(-1e9), DEPARTURE_UNDER[1]);
        same(departure_colour(1e9), DEPARTURE_OVER[1]);
        // A decade is one step of the ramp, so ten times the floor is one
        // step of the way along it — whatever the number of steps.
        let step = f64::from(DEPARTURE_DECADES) as f32;
        let one = departure_colour(10.0 * DEPARTURE_FLOOR_M);
        let want = DEPARTURE_OVER[0][0] + (DEPARTURE_OVER[1][0] - DEPARTURE_OVER[0][0]) / step;
        assert!((one[0] - want).abs() < 1e-5, "{one:?}");
    }

    /// **Lit, the real picture; off, the imagery as sampled**; every other
    /// view as asked, with the ambient floor of half the imagery either way.
    #[test]
    fn the_lighting_picks_the_real_picture_or_the_unlit_one() {
        assert_eq!(
            ground_params(Lighting::On, VIEW_REAL, false),
            [0.5, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            ground_params(Lighting::Off, VIEW_REAL, false),
            [0.5, 1.0, 0.0, 0.0]
        );
        assert_eq!(
            ground_params(Lighting::default(), VIEW_REAL, true),
            [0.5, 1.0, 1.0, 0.0]
        );
        for view in 1..7 {
            for lighting in [Lighting::Off, Lighting::On] {
                assert_eq!(ground_params(lighting, view, false)[1], view as f32);
            }
        }
    }

    /// **Never a black ground**: the floor stays at half the imagery.
    #[test]
    fn the_floor_is_half_the_imagery() {
        assert_eq!(GROUND_AMBIENT, 0.5);
    }

    /// **The sun of the instant the host set**: at the June solstice's
    /// noon at Greenwich the sun stands over the tropic of Cancer at the
    /// prime meridian — its light travels down onto (23.44° N, 0°) — and
    /// twelve hours later over the antimeridian, whatever the wall's clock
    /// says. The shader's direction is the light's travel.
    #[test]
    fn the_sun_is_where_the_instant_puts_it() {
        let eye = at(45.0, 6.0, 2000.0);
        let wall = 1.9e9;
        let noon = SceneLight::of(&earth_at(SOLSTICE_NOON, wall, eye), wall, eye);
        assert!((noon.instant - SOLSTICE_NOON).abs() < 1e-3);
        let under = at(23.44, 0.0, 0.0).normalize();
        let towards = -noon.sun.light_travel_direction();
        assert!(towards.dot(under) > 0.999, "{towards:?} against {under:?}");
        let night = SOLSTICE_NOON + 43_200.0;
        let midnight = SceneLight::of(&earth_at(night, wall, eye), wall, eye);
        let under_night = at(23.44, 180.0, 0.0).normalize();
        assert!((-midnight.sun.light_travel_direction()).dot(under_night) > 0.999);
        // The same sun as the lights' own.
        let to_sun = Lights::ephemeris().at(SOLSTICE_NOON, eye).to_sun;
        assert!(noon.sun.direction_ecef.dot(to_sun.normalize()) > 1.0 - 1e-12);
        let dir = noon.sun_dir();
        let travel = noon.sun.light_travel_direction();
        assert!((f64::from(dir[0]) - travel.x).abs() < 1e-6);
        assert!((f64::from(dir[1]) - travel.y).abs() < 1e-6);
        assert!((f64::from(dir[2]) - travel.z).abs() < 1e-6);
        assert_eq!(dir[3], 0.0);
    }

    /// **Continuous**: a second later the sun has turned by a second of the
    /// Earth's rotation, not a step.
    #[test]
    fn the_sun_moves_continuously() {
        let eye = at(45.0, 6.0, 2000.0);
        let wall = 1.9e9;
        let a = SceneLight::of(&earth_at(SOLSTICE_NOON, wall, eye), wall, eye);
        let b = SceneLight::of(&earth_at(SOLSTICE_NOON + 1.0, wall, eye), wall, eye);
        let turned = a.sun.direction_ecef.angle_between(b.sun.direction_ecef);
        // 2π / 86 164 s ≈ 7.29e-5 rad a second, times cos 23.44°.
        assert!((5e-5..9e-5).contains(&turned), "{turned}");
    }

    /// **One view uniform for every host**: the frame's sun, the params as
    /// given, and the haze at the strength asked — none at 0.
    #[test]
    fn a_host_gets_the_frames_view() {
        let eye = at(45.0, 6.0, 2000.0);
        let wall = 1.9e9;
        let atmosphere = earth_at(SOLSTICE_NOON, wall, eye);
        let light = SceneLight::of(&atmosphere, wall, eye);
        let air = tuile_atmosphere::AirTuning::default().viewer;
        let params = ground_params(Lighting::On, VIEW_REAL, false);
        let strength = haze_strength(&atmosphere, true);
        assert_eq!(strength, HAZE_STRENGTH);
        assert_eq!(haze_strength(&atmosphere, false), 0.0);
        let off = Atmosphere {
            enabled: false,
            ..atmosphere
        };
        assert_eq!(haze_strength(&off, true), 0.0);
        let view = ground_view([1.0; 16], &light, params, eye, eye, &air, strength);
        assert_eq!(view.view_proj, [1.0; 16]);
        assert_eq!(view.sun_dir, light.sun_dir());
        assert_eq!(view.params, params);
        assert_eq!(
            view.atmosphere,
            AerialPerspective::of_air(eye, eye, &light.sun, &air, strength)
        );
    }

    /// **The sky is drawn again once it turned by a tenth of a
    /// milliradian**: 1.37 s of the real clock, either way.
    #[test]
    fn the_sky_is_still_under_a_tenth_of_a_milliradian() {
        assert!(sky_still(1.7e9, 1.7e9 + 1.0));
        assert!(!sky_still(1.7e9, 1.7e9 + 1.4));
        assert!(!sky_still(1.7e9, 1.7e9 - 3_600.0));
    }

    /// Each name reads back as itself; a settings switch's booleans read;
    /// anything else is said.
    #[test]
    fn the_names_round_trip() {
        for lighting in [Lighting::Off, Lighting::On] {
            assert_eq!(Lighting::named(lighting.name()), Ok(lighting));
        }
        assert_eq!(Lighting::named(" ON "), Ok(Lighting::On));
        assert_eq!(Lighting::named("1"), Ok(Lighting::On));
        assert_eq!(Lighting::named("0"), Ok(Lighting::Off));
        assert_eq!(Lighting::named("false"), Ok(Lighting::Off));
        let why = Lighting::named("dim").expect_err("not a lighting");
        assert!(why.contains("on or off") && why.contains("dim"), "{why}");
    }
}
