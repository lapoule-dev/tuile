// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

use glam::{DVec3, Vec3};
use tuile_atmosphere::{AirTuning, AtmosphereParams, CameraResponse, ReferenceIllumination};

/// How imagery's stored values are read before they are lit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imagery {
    /// Decoded from sRGB: what a photograph asks for, and the default.
    Decoded,
    /// Taken for linear as they lie. Brighter, flatter and duller than the
    /// photograph — a gamma applied twice — and what one Cycles film this
    /// was once calibrated on shows: see [`Look::cycles_film`].
    AsStored,
}

/// The air between the eye and what it looks at: thinning with height, it
/// takes light away along a ray and puts its own in its place, so distance
/// fades to the colour of the horizon — and the sky, which is that air seen
/// through, runs from that colour at the horizon to another straight up.
///
/// Extinction falls off exponentially with height over the ellipsoid, so
/// what a ray crosses has a closed form: [`Haze::transmittance`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Haze {
    /// Extinction at the ellipsoid, per metre.
    pub density: f32,
    /// The height over which the air thins by a factor of e, in metres.
    pub scale_height: f32,
    /// What the air sends towards the eye — the colour distance fades to,
    /// and the sky's at the horizon. Linear radiance, as [`Look::world`].
    pub horizon: Vec3,
    /// The sky's colour straight up, as `horizon`.
    pub zenith: Vec3,
}

impl Default for Haze {
    /// A very clear day: ground seen through 20 km of air at the ellipsoid
    /// keeps nine tenths of its light. Set by eye on one film, against no
    /// measurement — and thinner than the air of a photograph, because the
    /// imagery is far darker than the sky: a hundredth of the horizon's
    /// light already lifts dark ground by a quarter.
    fn default() -> Self {
        Self {
            density: 6.0e-6,
            scale_height: 1200.0,
            horizon: Vec3::new(0.86, 0.92, 1.0) * 0.9,
            zenith: Vec3::new(0.42, 0.62, 1.0) * 0.75,
        }
    }
}

/// A [`Haze`] as one frame's eye meets it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HazeAt {
    /// Extinction at the eye's height, per metre.
    pub density: f32,
    /// One over the scale height.
    pub per_height: f32,
    /// Up at the eye, in the stage frame.
    pub up: Vec3,
    /// One over twice the eye's distance from the Earth's centre: what a
    /// point's height gains, for each square metre of its horizontal
    /// distance, from the ground curving away.
    pub curve: f32,
}

impl Haze {
    /// The share of light left after `length` metres of a straight path
    /// from height `from` to height `to`, in metres over the ellipsoid.
    ///
    /// Extinction at height h is `density · e^(−h / scale_height)`; along a
    /// path whose height runs evenly from one end to the other its mean is
    /// that at `from` times `(1 − e^(−d)) / d`, `d` being the climb in
    /// scale heights.
    pub fn transmittance(&self, from: f32, to: f32, length: f32) -> f32 {
        let at_start = self.density * (-from / self.scale_height).exp();
        (-at_start * length * mean_thinning((to - from) / self.scale_height)).exp()
    }

    /// What a frame's renderer needs of the haze, for an eye at `eye_ecef`.
    pub fn at(&self, eye_ecef: DVec3) -> HazeAt {
        let geodetic = tuile_core::geo::ecef_to_geodetic(eye_ecef);
        let height = geodetic.height as f32;
        HazeAt {
            density: self.density * (-height / self.scale_height).exp(),
            per_height: 1.0 / self.scale_height,
            up: tuile_core::geo::enu_frame(geodetic).z_axis.as_vec3(),
            curve: (0.5 / eye_ecef.length()) as f32,
        }
    }
}

/// `(1 − e^(−d)) / d`, by its series where `d` is small: there the
/// difference above is of two numbers too near one another for an f32 to
/// tell apart well. The shaders' `mean_thinning`, to the letter.
fn mean_thinning(d: f32) -> f32 {
    if d.abs() < 2e-2 {
        1.0 - d * (0.5 - d / 6.0)
    } else {
        (1.0 - (-d).exp()) / d
    }
}

/// How a film looks, as numbers.
///
/// The default lights the imagery as the photograph it is: its stored
/// values are sRGB, and are decoded before anything is done to them. The
/// lights are a dome and a distant light; a Lambert surface under an
/// unoccluded dome and sun is the whole model, with no shadow and no
/// occlusion — unless [`Look::shadow`] or [`Look::haze`] ask for either,
/// which the default does not.
///
/// Exposure, contrast and saturation are the picture's own, and are aimed
/// at what photographs of country taken from the air measure. Over 66 such
/// photographs of green country, their ground alone: mean lightness L* 47
/// (quartiles 38 to 53), lightness between the 5th and 95th centiles 58
/// apart (42 to 67), mean chroma C* 21 (14 to 27).
///
/// The exposure default puts both films it was set on at L* 45 to 46, with
/// their imagery brought to its coarse levels' tone (`tuile-radiometry`).
/// **The contrast default is none**, and not for want of trying: under one
/// look, moorland came out 25 apart and a coast 56. A power that lifts the
/// first to what photographs show (1.5) burnt a twentieth of the second
/// white. Contrast is the ground's as much as the picture's, so one number
/// for every film is the wrong tool; what a film should aim at is to be
/// derived for that film. Highlights are rolled off whatever it is set to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// The dome's radiance, linear RGB (colour × intensity).
    pub world: Vec3,
    /// The sun's strength, linear RGB: what a white Lambert surface facing
    /// it comes out at.
    pub sun: Vec3,
    /// Unit vector towards the sun, in the stage frame (ECEF axes).
    pub to_sun: Vec3,
    /// Exposure in stops.
    pub exposure_ev: f32,
    /// Stops the film is opened by over what the camera meters under
    /// [`Look::atmosphere`], added to each frame's own
    /// ([`tuile_atmosphere::ReferenceIllumination::compensation_ev`]): the
    /// whole picture alike, a photographed ground with the sky.
    pub compensation_ev: f32,
    pub imagery: Imagery,
    /// The picture's contrast: a power on its luminance about middle grey
    /// (0.18), applied after exposure. One is none.
    pub contrast: f32,
    /// The picture's saturation, applied last. One is none.
    pub saturation: f32,
    /// How much of the sun's light the ground loses where other ground
    /// stands between it and the sun: none at 0 — no shadow is computed at
    /// all — and all of it at 1. Only the sun is ever taken away: the dome
    /// lights shadowed ground as it lights any other, so no shadow is
    /// black.
    pub shadow: f32,
    /// The air, or none: the ground as clear at any distance, and the sky
    /// the dome's one colour.
    pub haze: Option<Haze>,
    /// Gains on the picture's light, linear RGB, applied with the exposure
    /// and before contrast and saturation — a camera's white balance, the
    /// look's own times what a frame's light adapts to. Not on
    /// the overlays: their colours are the display's already. One is none.
    pub white_balance: Vec3,
    /// How turbid the air is, for the [`Look::atmosphere`] that reads it —
    /// the air's whole optical depth over its molecules' alone, 2 a clear
    /// sky, 6 a hazy one ([`AtmosphereParams::with_turbidity`]). `None`: the
    /// atmosphere's own.
    pub turbidity: Option<f32>,
    /// The physical atmosphere (Hillaire 2020, `docs/19-sky-atmosphere.md`),
    /// or none — the default, the look's own lights and [`Look::haze`] as
    /// they are.
    ///
    /// With one, a frame's light is worked out from the air
    /// ([`tuile_atmosphere::LutAtmosphere::light`]): the sun's colour and
    /// strength through it, the sky's light on every facing, the camera's
    /// exposure and white balance — scaled so that a clear day's sun 45° up
    /// lights level ground as [`Look::sun`] and [`Look::world`] do, which is
    /// how the imagery was calibrated. The sky is drawn, the air between the
    /// eye and the ground marched through, and [`Look::haze`] is not read.
    /// Contrast, saturation and shadows stay the look's.
    pub atmosphere: Option<AtmosphereParams>,
    /// The reflectance of real ground that an imagery value of one stands
    /// for, under a physical atmosphere: the air's own light (the sky, the
    /// light it scatters between eye and ground) is drawn against ground as
    /// bright as the imagery times this. Imagery is a photograph, not a
    /// reflectance — read as one, dark satellite imagery is ground a
    /// fraction as bright as it is, and the air a veil over it.
    ///
    /// Measured on decoded imagery (film 1557732, frame 4500: moorland and
    /// conifers): mean linear value 0.012 under this look, where such
    /// ground reflects about 0.08 of daylight — 6.5. Not read without
    /// [`Look::atmosphere`].
    pub reflectance: f32,
    /// How many times its true size the sun's disc is drawn, and the
    /// Moon's — a long lens's, or a photographer's composite: 1 is the sky
    /// as it is (half a degree each), each disc keeping its own radiance,
    /// its limb, its phase. Read only under [`Look::atmosphere`].
    pub sun_scale: f32,
    pub moon_scale: f32,
    /// How much of a bright source's light the camera spreads about it —
    /// its glare, a point-spread function of an energy-conserving core
    /// and halo with a faint six-pointed star — as a multiple of a clean
    /// lens's (1). 0: none. Read only under [`Look::atmosphere`], for the
    /// sun's disc and the Moon's.
    pub glare: f32,
    /// How many times the sun's true angular radius the penumbrae of
    /// projected shadows ([`crate::OverlayShadow::Project`]) are cut to:
    /// at 1, the sun's own disc, half a degree across, so that a caster
    /// `t` metres up the ray has a penumbra `t / 107` metres wide,
    /// straddling its edge; larger, a softer shadow, as under a hazy sky's
    /// wider source; 0, a hard one. A shadow keeps its whole darkness:
    /// spread wider, a caster narrower than its penumbra gives a fainter
    /// one, as it does under the sun.
    pub penumbra_scale: f32,
    /// How the camera meets the light under [`Look::atmosphere`]: its
    /// auto-exposure's response, its white balance, its meter
    /// ([`tuile_atmosphere::tuning`]). Not read without one.
    pub camera: CameraResponse,
    /// How many times the light of ground of a tenth's reflectance under
    /// it the air's veil may reach, under [`Look::atmosphere`]: a soft cap
    /// where the ground is seen; 0, the default, none
    /// ([`tuile_atmosphere::veil`]).
    pub veil_bound: f32,
    /// The power of the share of that bound let go as the air hides the
    /// ground ([`tuile_atmosphere::tuning::VEIL_RELEASE`]).
    pub veil_release: f32,
    /// Steps of the march through the air between the eye and the ground,
    /// under [`Look::atmosphere`]: below 10 km, and from above it.
    pub march_steps: [u32; 2],
    /// The linear luminance where the roll-off of highlights begins.
    pub highlight_knee: f32,
    /// How the night lights' towns are drawn, under [`Look::atmosphere`]
    /// with night lights ([`tuile_atmosphere::towns`]).
    pub towns: tuile_atmosphere::TownLook,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            world: Vec3::new(0.9, 0.95, 1.0) * 0.8,
            sun: Vec3::new(1.0, 0.98, 0.92) * 2.5,
            // An unoriented distant light shines along −Z.
            to_sun: Vec3::Z,
            exposure_ev: 1.0,
            compensation_ev: 0.0,
            imagery: Imagery::Decoded,
            contrast: 1.0,
            saturation: 1.0,
            shadow: 0.0,
            haze: None,
            white_balance: Vec3::ONE,
            turbidity: None,
            atmosphere: None,
            reflectance: 6.5,
            sun_scale: 1.0,
            moon_scale: 1.0,
            glare: 1.0,
            penumbra_scale: 1.0,
            camera: CameraResponse::TODAY,
            veil_bound: tuile_atmosphere::tuning::DEFAULT_VEIL_BOUND,
            veil_release: tuile_atmosphere::tuning::DEFAULT_VEIL_RELEASE,
            march_steps: tuile_atmosphere::tuning::DEFAULT_MARCH_STEPS,
            highlight_knee: tuile_atmosphere::tuning::DEFAULT_HIGHLIGHT_KNEE,
            towns: tuile_atmosphere::TownLook::default(),
        }
    }
}

impl Look {
    /// The look of one Cycles film of the same stage, as a comparison over
    /// a grid covering one frame of one pack established it — a
    /// calibration, not a law, kept to compare against such films.
    ///
    /// - **Imagery is lit as stored** ([`Imagery::AsStored`]), its sRGB
    ///   values taken for linear ones. Read that way, that film is this
    ///   render times a constant — a gain of 4.5 to 5.1 per channel on land
    ///   and on sea alike, with a residual under two thousandths. Decoded,
    ///   the ratio runs from 14 on land to 38 on the sea: not a constant, so
    ///   not the same reading. It is why those films look washed.
    /// - **The lights are the stage's own**, in shape: a dome at 0.8 of
    ///   (0.9, 0.95, 1.0) and a distant light at 2.5 of (1.0, 0.98, 0.92),
    ///   left unoriented — so it shines down the stage's −Z, the Earth's
    ///   axis.
    /// - **Their absolute scale is not derived.** The measured gain is
    ///   carried by the exposure: the driver's −1.5 stops plus the 2.3 the
    ///   comparison found.
    pub fn cycles_film() -> Self {
        Self {
            exposure_ev: -1.5 + 2.3,
            imagery: Imagery::AsStored,
            // The same ground's imagery read as stored: 0.11 where decoded
            // it is 0.012.
            reflectance: 0.7,
            contrast: 1.0,
            saturation: 1.0,
            ..Self::default()
        }
    }

    /// This look under the tuning values a host read ([`AirTuning`]): the
    /// camera, the veil's bound, the march and the knee are the tuning's;
    /// of the reflectance, the exposure, the contrast, the saturation and
    /// the calibration's lights, those set — the rest stay this look's, so
    /// that a preset ([`Look::cycles_film`]) keeps its own. An atmosphere
    /// already drawn becomes the tuning's. A host's flags are applied after
    /// this, and win.
    pub fn tuned(self, air: &AirTuning) -> Self {
        let t = &air.look;
        Self {
            camera: air.camera,
            veil_bound: air.veil_bound,
            veil_release: air.veil_release,
            march_steps: air.march_steps,
            highlight_knee: air.highlight_knee,
            atmosphere: self.atmosphere.map(|_| air.params),
            reflectance: t.reflectance.unwrap_or(self.reflectance),
            exposure_ev: t.exposure_ev.unwrap_or(self.exposure_ev),
            compensation_ev: t.compensation_ev.unwrap_or(self.compensation_ev),
            contrast: t.contrast.unwrap_or(self.contrast),
            saturation: t.saturation.unwrap_or(self.saturation),
            sun: t.sun_light.map_or(self.sun, Vec3::from_array),
            world: t.sky_light.map_or(self.world, Vec3::from_array),
            ..self
        }
    }

    /// The linear multiplier the exposure stands for.
    pub fn exposure_scale(&self) -> f32 {
        self.exposure_ev.exp2()
    }

    /// Outgoing radiance of a Lambert surface, before exposure: the world
    /// seen by the whole hemisphere, plus the sun at `cos θ`.
    pub fn shade(&self, albedo: Vec3, normal: Vec3) -> Vec3 {
        let cos = normal.dot(self.to_sun).max(0.0);
        albedo * (self.world + self.sun * cos)
    }

    /// This look under `light`: its sun's place and strength and its dome
    /// are the light's, the light's exposure is added to its own and its
    /// white balance laid over its own, and its air takes what the light says of it.
    /// Where the light states a grade ([`FrameGrade`]) that value stands in
    /// for the look's — the exposure it is opened by, its contrast, its
    /// saturation — and the light's [`FrameLight::saturation`] then scales
    /// whatever the saturation came to. Shadows and imagery stay the
    /// look's. A light whose direction has no length leaves the sun where
    /// the look has it.
    pub fn lit_by(self, light: FrameLight) -> Self {
        let lit = &light.illumination;
        Self {
            to_sun: lit
                .to_sun_ecef
                .as_vec3()
                .try_normalize()
                .unwrap_or(self.to_sun),
            sun: Vec3::from_array(lit.sun_rgb),
            world: Vec3::from_array(lit.sky_ambient()),
            exposure_ev: light.grade.exposure_ev.unwrap_or(self.exposure_ev)
                + lit.exposure_offset_ev_under(&self.camera),
            white_balance: self.white_balance * Vec3::from_array(lit.white_balance()),
            haze: match (self.haze, light.air.haze_density) {
                (Some(haze), Some(density)) => Some(Haze { density, ..haze }),
                (haze, _) => haze,
            },
            turbidity: light.air.turbidity.or(self.turbidity),
            contrast: light.grade.contrast.unwrap_or(self.contrast),
            // The frame's own saturation where it states one, then the
            // light's factor over it. `1` is the value it was, to the bit:
            // a product with one changes nothing.
            saturation: {
                let stated = light.grade.saturation.unwrap_or(self.saturation);
                if light.saturation == 1.0 {
                    stated
                } else {
                    stated * light.saturation
                }
            },
            ..self
        }
    }
}

/// The light of one frame, as a host places it: the moment's
/// [`ReferenceIllumination`] — where the sun stands, what it and the sky
/// give, how the camera meets them — and what the host says of the air. A
/// film is lit by its look from its first frame to its last unless its host
/// says otherwise frame by frame ([`crate::Overlays::light`]), which is how
/// a sun moves across a film rather than jumping between the segments it is
/// rendered in. One light a frame, for both eyes of a stereo frame.
///
/// The film's grade is not the light's: contrast stays the look's, the
/// light's exposure is *added* to the look's — a camera's automatic exposure
/// on top of the film's ([`ReferenceIllumination::exposure_offset_ev`]) —
/// and its [`FrameLight::saturation`] *scales* the look's, `1` changing
/// nothing: a host fades a frame to black and white (a film's end credits)
/// without touching the grade every other frame is drawn with.
///
/// Without a physical atmosphere ([`Look::atmosphere`]), the renderer reads
/// of the sky's irradiance only its first term
/// ([`ReferenceIllumination::sky_ambient`]), and of the air its haze's
/// density. With one, the illumination is the atmosphere's: of a host's
/// light only the sun's direction, the compensation and the air are heard
/// — the turbidity, and the haze's density as the aerosols' extinction.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct FrameLight {
    pub illumination: ReferenceIllumination,
    pub air: FrameAir,
    /// What the host states of this frame's grade; what it leaves unsaid
    /// is the look's. A scene whose exposure opens or whose contrast
    /// hardens as the shot goes states it here, frame by frame.
    pub grade: FrameGrade,
    /// The frame's instant, Unix seconds UTC, when the host states it:
    /// what turns the stars of a physical sky. `None`: no stars.
    pub instant: Option<f64>,
    /// What the frame does to the look's saturation, as a factor: `1`
    /// leaves it, `0` draws the picture in black and white. The ground and
    /// the sky only: overlays are laid over the graded picture and keep
    /// their own colours, which is the host's to grey if it wants.
    pub saturation: f32,
}

/// What a host may say of a frame's grade; what it leaves unsaid is the
/// look's. A stated value **replaces** the look's for that frame — unlike
/// [`FrameLight::saturation`], which scales whatever the grade comes to,
/// so that a fade to black and white still reads over a moving grade.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameGrade {
    /// Stops the picture is opened by, in place of [`Look::exposure_ev`].
    /// The camera's own offset is added to it, as it is to the look's.
    pub exposure_ev: Option<f32>,
    /// A power on the picture's luminance, in place of [`Look::contrast`].
    pub contrast: Option<f32>,
    /// In place of [`Look::saturation`], before
    /// [`FrameLight::saturation`] scales it.
    pub saturation: Option<f32>,
}

/// What a host may say of a frame's air; what it leaves unsaid is the
/// look's.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameAir {
    /// As [`Look::turbidity`].
    pub turbidity: Option<f32>,
    /// The haze's extinction at the ellipsoid, per metre, as
    /// [`Haze::density`]: heard only by a look that has haze.
    pub haze_density: Option<f32>,
}

impl FrameLight {
    /// A frame's light: `illumination` and what the host says of the air,
    /// no instant stated.
    pub fn new(illumination: ReferenceIllumination, air: FrameAir) -> Self {
        Self {
            illumination,
            air,
            grade: FrameGrade::default(),
            instant: None,
            saturation: 1.0,
        }
    }

    /// The light of an instant, Unix seconds UTC: the sun of it from the
    /// Earth's centre (a planet's radius at an astronomical unit is
    /// 0.0025°), the instant itself for the renderer to place the Moon and
    /// the stars from the frame's own eye, and the rest the look's.
    pub fn at_instant(instant: f64, look: &Look) -> Self {
        let mut light = Self::of(look);
        let to_sun = tuile_atmosphere::Sun::at_unix_seconds(instant).direction_ecef;
        if to_sun.is_finite() {
            light.illumination.to_sun_ecef = to_sun;
        }
        light.with_instant(instant)
    }

    /// With the frame's instant stated, Unix seconds UTC.
    pub fn with_instant(self, instant: f64) -> Self {
        Self {
            instant: Some(instant),
            ..self
        }
    }

    /// With the look's saturation scaled by `factor` on this frame
    /// ([`Self::saturation`]).
    pub fn with_saturation(self, factor: f32) -> Self {
        Self {
            saturation: factor,
            ..self
        }
    }

    /// The light `look` already has: applied, it changes nothing.
    pub fn of(look: &Look) -> Self {
        Self {
            illumination: ReferenceIllumination::provisional(
                look.to_sun.as_dvec3(),
                look.sun.to_array(),
                look.world.to_array(),
            ),
            air: FrameAir::default(),
            grade: FrameGrade::default(),
            instant: None,
            saturation: 1.0,
        }
    }
}

/// The direction *towards* a Blender sun lamp with this `rotation_euler`.
///
/// Blender's default order is XYZ, applied X first; a lamp shines along its
/// local −Z, so the light comes from its local +Z.
#[cfg(test)]
pub fn blender_sun(euler_xyz: Vec3) -> Vec3 {
    let r = glam::Quat::from_euler(glam::EulerRot::ZYX, euler_xyz.z, euler_xyz.y, euler_xyz.x);
    (r * Vec3::Z).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frames_saturation_scales_the_looks_and_one_leaves_it() {
        let look = Look {
            saturation: 1.3,
            ..Look::default()
        };
        let light = FrameLight::of(&look);
        assert_eq!(look.lit_by(light).saturation.to_bits(), 1.3f32.to_bits());
        assert_eq!(look.lit_by(light.with_saturation(0.0)).saturation, 0.0);
        assert!((look.lit_by(light.with_saturation(0.5)).saturation - 0.65).abs() < 1e-6);
    }

    #[test]
    fn a_frames_light_replaces_the_looks_light_and_nothing_else() {
        let look = Look {
            exposure_ev: 0.3,
            contrast: 1.2,
            saturation: 0.9,
            shadow: 0.7,
            haze: Some(Haze::default()),
            white_balance: Vec3::new(1.0, 0.9, 0.8),
            ..Look::cycles_film()
        };
        // The look's own light gives the look back, bit for bit.
        assert_eq!(look.lit_by(FrameLight::of(&look)), look);
        let light = FrameLight::new(
            ReferenceIllumination {
                to_sun_ecef: glam::DVec3::new(0.0, 3.0, 4.0),
                sun_rgb: [2.0, 1.5, 1.0],
                sky_sh: [[0.2, 0.3, 0.5], [9.0; 3], [9.0; 3], [9.0; 3]],
                white: [1.25, 1.0, 0.5],
                adaptation: 1.0,
                ev100: tuile_atmosphere::DAYLIGHT_EV100 + 1.0,
                compensation_ev: 0.5,
                night_floor: 0.1,
                moon: None,
            },
            FrameAir {
                turbidity: Some(3.0),
                haze_density: Some(2.0e-5),
            },
        );
        let lit = look.lit_by(light);
        assert!((lit.to_sun - Vec3::new(0.0, 0.6, 0.8)).length() < 1e-6);
        assert_eq!(lit.sun, Vec3::new(2.0, 1.5, 1.0));
        assert_eq!(lit.world, Vec3::new(0.2, 0.3, 0.5), "the sky's average");
        assert!(
            (lit.exposure_ev - (0.3 + 0.5 - tuile_atmosphere::EXPOSURE_FOLLOWS)).abs() < 1e-6,
            "added: {}",
            lit.exposure_ev
        );
        let balanced = lit.white_balance / look.white_balance * Vec3::new(1.25, 1.0, 0.5);
        assert!(
            (balanced - Vec3::splat(balanced.y)).length() < 1e-5,
            "over the look's own, the white made grey: {balanced}"
        );
        assert_eq!(lit.turbidity, Some(3.0));
        let haze = lit.haze.expect("haze");
        assert_eq!(haze.density, 2.0e-5);
        assert_eq!(
            Haze {
                density: Haze::default().density,
                ..haze
            },
            Haze::default(),
            "only the density"
        );
        let unlit = Look {
            to_sun: look.to_sun,
            sun: look.sun,
            world: look.world,
            exposure_ev: look.exposure_ev,
            white_balance: look.white_balance,
            haze: look.haze,
            turbidity: look.turbidity,
            ..lit
        };
        assert_eq!(unlit, look, "only the light moves");
        // A direction of no length keeps the sun where it was; a look with
        // no haze is given none by a density.
        let mut nowhere = light;
        nowhere.illumination.to_sun_ecef = glam::DVec3::ZERO;
        let clear = Look { haze: None, ..look }.lit_by(nowhere);
        assert_eq!(clear.to_sun, look.to_sun);
        assert_eq!(clear.haze, None);
    }

    #[test]
    fn a_look_tuned_by_nothing_is_the_look() {
        let none = AirTuning::default();
        assert_eq!(Look::default().tuned(&none), Look::default());
        assert_eq!(Look::cycles_film().tuned(&none), Look::cycles_film());
        let drawn = Look {
            atmosphere: Some(AtmosphereParams::default()),
            ..Look::default()
        };
        assert_eq!(drawn.tuned(&none), drawn);
    }

    #[test]
    fn a_tuned_look_takes_what_is_set_and_keeps_the_rest() {
        let air = AirTuning::from_lookup(|k| {
            match k {
                "TUILE_AIR_REFLECTANCE" => Some("4"),
                "TUILE_LOOK_CONTRAST" => Some("1.2"),
                "TUILE_AIR_EXPOSURE_FOLLOWS" => Some("0.5"),
                "TUILE_AIR_VEIL_BOUND" => Some("3"),
                "TUILE_AIR_MARCH_STEPS" => Some("20"),
                "TUILE_LOOK_HIGHLIGHT_KNEE" => Some("0.7"),
                "TUILE_AIR_TURBIDITY" => Some("1.4"),
                _ => None,
            }
            .map(String::from)
        })
        .expect("in range");
        let base = Look {
            atmosphere: Some(AtmosphereParams::default()),
            ..Look::cycles_film()
        };
        let tuned = base.tuned(&air);
        assert_eq!(tuned.reflectance, 4.0);
        assert_eq!(tuned.contrast, 1.2);
        assert_eq!(tuned.exposure_ev, base.exposure_ev, "the preset's own");
        assert_eq!(tuned.imagery, Imagery::AsStored);
        assert_eq!(tuned.camera.follows, 0.5);
        assert_eq!((tuned.veil_bound, tuned.march_steps), (3.0, [20, 24]));
        assert_eq!(tuned.highlight_knee, 0.7);
        let t = tuned.atmosphere.expect("drawn").turbidity();
        assert!((t - 1.4).abs() < 1e-12, "{t}");
        // The camera reaches the exposure a frame's light gives.
        let mut light = FrameLight::of(&tuned);
        light.illumination.ev100 = tuile_atmosphere::DAYLIGHT_EV100 + 2.0;
        let lit = tuned.lit_by(light);
        assert!((lit.exposure_ev - (tuned.exposure_ev - 1.0)).abs() < 1e-6);
    }

    #[test]
    fn an_unrotated_sun_is_overhead() {
        assert!((blender_sun(Vec3::ZERO) - Vec3::Z).length() < 1e-6);
    }

    #[test]
    fn x_first_then_z() {
        // X by 90° tips +Z to −Y; Z by 90° then turns −Y to +X.
        let s = blender_sun(Vec3::new(
            std::f32::consts::FRAC_PI_2,
            0.0,
            std::f32::consts::FRAC_PI_2,
        ));
        assert!((s - Vec3::X).length() < 1e-5, "{s}");
    }

    #[test]
    fn a_surface_facing_the_sun_is_lit_by_the_dome_and_the_sun() {
        let look = Look::default();
        let lit = look.shade(Vec3::ONE, look.to_sun);
        assert!((lit - (look.world + look.sun)).length() < 1e-4);
        // Facing away, only the dome is left.
        assert!((look.shade(Vec3::ONE, -look.to_sun) - look.world).length() < 1e-6);
    }

    #[test]
    fn the_default_look_has_no_shadow_and_no_air() {
        let look = Look::default();
        assert_eq!((look.shadow, look.haze), (0.0, None));
        assert_eq!(Look::cycles_film().haze, None);
    }

    #[test]
    fn level_air_takes_light_as_its_density_says() {
        let haze = Haze::default();
        // Along the ground, the plain exponential…
        let level = haze.transmittance(0.0, 0.0, 20_000.0);
        assert!((level - (-haze.density * 20_000.0).exp()).abs() < 1e-6);
        // …and a scale height up, e times less air to cross.
        let higher = haze.transmittance(haze.scale_height, haze.scale_height, 20_000.0);
        assert!((higher.ln() * std::f32::consts::E - level.ln()).abs() < 1e-5);
    }

    #[test]
    fn a_climbing_path_crosses_the_air_between_its_ends() {
        let haze = Haze::default();
        let (low, high) = (200.0, 3000.0);
        let length = 12_000.0;
        // The closed form against the sum it stands for.
        let steps = 10_000;
        let mut depth = 0.0f64;
        for i in 0..steps {
            let h = low + (high - low) * (i as f32 + 0.5) / steps as f32;
            depth += f64::from(haze.density * (-h / haze.scale_height).exp())
                * f64::from(length / steps as f32);
        }
        let summed = (-depth).exp() as f32;
        let closed = haze.transmittance(low, high, length);
        assert!((closed - summed).abs() < 1e-4, "{closed} against {summed}");
        // The same air either way, and less of it than staying low.
        assert!((haze.transmittance(high, low, length) - closed).abs() < 1e-5);
        assert!(closed > haze.transmittance(low, low, length));
        // Where the series hands over to the closed form, no step.
        let turn = 0.02 * haze.scale_height;
        let (a, b) = (
            haze.transmittance(low, low + turn - 0.01, length),
            haze.transmittance(low, low + turn + 0.01, length),
        );
        assert!((a - b).abs() < 1e-5, "{a} then {b}");
    }

    #[test]
    fn the_eye_meets_the_air_at_its_own_height() {
        let haze = Haze::default();
        let eye = DVec3::new(
            tuile_core::geo::WGS84_A + f64::from(haze.scale_height),
            0.0,
            0.0,
        );
        let at = haze.at(eye);
        assert!((at.density * std::f32::consts::E - haze.density).abs() < 1e-9);
        assert!((at.up - Vec3::X).length() < 1e-6);
        // A point 10 km away on the level has dropped 7.8 m with the ground.
        assert!(
            (at.curve * 1.0e8 - 7.84).abs() < 0.01,
            "{}",
            at.curve * 1.0e8
        );
    }

    #[test]
    fn the_sky_alone_lights_a_surface_facing_away() {
        let look = Look::default();
        let lit = look.shade(Vec3::ONE, -look.to_sun);
        assert!((lit - look.world).length() < 1e-6);
    }
}
