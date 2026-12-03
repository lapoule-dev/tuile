// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The engine as a film's host: its own bake and its own render, called by
//! [`tuile_farm::produce`], with the keys their parameters give.

use std::path::Path;
use std::sync::Arc;

use tuile_bake::tape::TapeBake;
use tuile_bake::tiles::Tiles;
use tuile_farm::produce::{Failed, Host, Stretch};
use tuile_repository::Objects;

use crate::render::{render, AbsentTiles, Order, RenewedTile};
use crate::setup::{film_sink, placed_sun};
use crate::source::{Film, Sources};
use crate::Error;

/// How a film is rendered, beyond what its packs hold.
#[derive(Debug, Clone)]
pub struct Rendering {
    /// Everything of the picture: its scale against the bake's, its
    /// cadence, its tone, its look. Its `frames` are the production's.
    pub order: Order,
    /// The encoder, by name; `None` for the best this build has.
    pub codec: Option<String>,
    /// Bits a second; 0 for the encoder's own by the picture's size
    /// ([`crate::setup::bitrate_for`]).
    pub bitrate: u32,
    /// The sun's azimuth and elevation, in degrees, where the film begins.
    /// `None`: the look's own direction.
    pub sun: Option<(f64, f64)>,
    /// The scene the film is written as, when it is: its route, its names
    /// and each frame's light, drawn with the ground
    /// ([`tuile_film::SceneFilm::overlays`]). It is in the film's name.
    pub scene: Option<tuile_film::SceneFilm>,
}

/// How a film is to be rendered, as a caller writes it — the command line of
/// `tuile-film-produce`, or the body of a request to `tuile-film-serve`.
/// Colours are `r,g,b` linear; what is absent is the engine's own.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RenderSpec {
    pub fps: u32,
    pub scale: f32,
    pub supersample: u32,
    pub codec: String,
    /// Megabits a second. Absent: the encoder's own by the picture's size —
    /// not one number for every size (12 Mb/s once made a 720×1280 film
    /// three times too heavy to share).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    /// The sun's azimuth and elevation, in degrees, where the film begins.
    pub sun: Option<(f64, f64)>,
    pub exposure: Option<f32>,
    pub contrast: Option<f32>,
    pub saturation: Option<f32>,
    pub shadow: Option<f32>,
    pub haze_density: Option<f32>,
    pub haze_height: Option<f32>,
    pub haze_horizon: Option<String>,
    pub haze_zenith: Option<String>,
    pub sun_light: Option<String>,
    pub sky_light: Option<String>,
    pub no_tone: bool,
    /// How the ground is smoothed: `off`, `shading` (normals only) or
    /// `geometry` (triangles cut and their new vertices lifted onto the
    /// surface, by `smooth_bound` metres at most).
    pub smooth: String,
    pub smooth_bound: f32,
    pub smooth_strength: f32,
    /// Neighbouring tiles of different levels sewn together where they meet:
    /// always. Stitching is mandatory; the field stays so that a host that
    /// says `"stitch": true` is still heard, and a spec that asks for
    /// `false` is refused ([`Self::rendering`]).
    pub stitch: bool,
    /// For two eyes, packed into one picture. Absent: one eye, as always.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stereo: Option<StereoSpec>,
    /// The physical atmosphere (`tuile_film::Look::atmosphere`), and its
    /// turbidity. Absent: the look's own light.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub atmosphere: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turbidity: Option<f32>,
    /// Each frame's instant, as a time-lapse states it (`tuile_tape::Clock`):
    /// `<start>,<seconds a frame>` (`Order::clock`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock: Option<String>,
    /// The sun's and the Moon's discs drawn this many times their size,
    /// and the lens's glare (`Look::sun_scale`, `moon_scale`, `glare`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sun_scale: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moon_scale: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glare: Option<f32>,
    /// The penumbrae of projected shadows, this many times the sun's disc
    /// (`Look::penumbra_scale`; 0: hard).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub penumbra_scale: Option<f32>,
    /// Frames past the one being drawn whose tiles are made from the store
    /// ahead of them ([`crate::ReadAhead::frames`]); `None`,
    /// [`crate::ReadAhead::FRAMES`]. Neither it nor the next changes a
    /// picture, nor the film's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_ahead_frames: Option<u32>,
    /// The bytes of what was made ahead and not taken yet, at most
    /// ([`crate::ReadAhead::bytes`]); `None`, [`crate::ReadAhead::BYTES`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_ahead_bytes: Option<u64>,
    /// A 3D Tiles tileset drawn over the globe, fetched while rendering
    /// ([`crate::tileset`]): `ion:<asset>` or the URL of its root. Absent:
    /// the packs' ground alone, the film named as it always was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tileset: Option<String>,
    /// The screen-space error the tileset is traversed at, in pixels;
    /// absent, [`crate::tileset::TILESET_ERROR_PX`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tileset_sse: Option<f64>,
    /// The most texels the night lights' window over the film's ground may
    /// hold (`tuile_bake::open::NightSpec::texels`), the bake's and the
    /// render's alike. Absent: the spec's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub night_texels: Option<u64>,
    /// How the night lights' towns are drawn (`Look::towns`,
    /// `tuile_atmosphere::TownLook`, one field each): the brightest's
    /// display level and the rounding where the least light's share meets
    /// it, that share, the passage's centre and width in stops of the
    /// ground's own light over the night floor, a town's colour temperature
    /// (kelvin) and the exponent the night map is decoded by.
    /// Absent: the look's defaults.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_level: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_level_rounding: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_floor_share: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_passage_centre: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_passage_width: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_colour_kelvin: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub town_lights_exponent: Option<f32>,
    /// The tileset's brightness, when its material carries its light: its
    /// texels' luminance is multiplied by this whatever the light; absent,
    /// the law's (`tuile_atmosphere::baked`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tileset_brightness: Option<f32>,
    /// Its contrast: a power on its texels' luminance about the pivot;
    /// absent, the law's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tileset_contrast: Option<f32>,
    /// The luminance its contrast turns about, linear; absent, middle grey.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tileset_pivot: Option<f32>,
    /// A probe: each frame's tileset selection printed, a tile a line.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub probe_tiles: bool,
    /// A probe: the tileset's textures sampled at their finest level. It
    /// changes pixels, so it names a film of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub probe_base_level: bool,
    /// A probe: the triangles on and along each tileset tile's cut painted
    /// flat, within this many times the tile's geometric error. It changes
    /// pixels, so it names a film of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_cuts: Option<f64>,
}

/// A film for two eyes, as a caller writes it: see [`tuile_film::Stereo`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StereoSpec {
    /// `side-by-side` or `top-bottom`.
    pub packing: StereoPacking,
    /// Each eye squeezed into half the picture, for a 3D television; else
    /// the picture is doubled.
    pub half: bool,
    /// The parallax of the furthest ground, as a fraction of an eye's
    /// width: how deep the picture goes behind the screen.
    pub divergence: f64,
    /// The screen's distance from the eyes, in metres. Absent: where the
    /// camera's axis meets the ground, frame by frame.
    pub convergence_m: Option<f64>,
    /// The ground's height over the ellipsoid, in metres, where the screen
    /// is put on it.
    pub ground_m: f64,
    /// The eyes this many metres apart, in place of what the divergence
    /// gives: hyperstereo by the metre.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_m: Option<f64>,
}

/// How two eyes share a picture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StereoPacking {
    #[default]
    SideBySide,
    TopBottom,
}

impl Default for StereoSpec {
    fn default() -> Self {
        Self {
            packing: StereoPacking::SideBySide,
            half: false,
            divergence: tuile_film::DEFAULT_DIVERGENCE,
            convergence_m: None,
            ground_m: 0.0,
            baseline_m: None,
        }
    }
}

impl StereoSpec {
    /// The stereo it asks for, refused when it cannot be filmed.
    pub fn stereo(&self) -> Result<tuile_film::Stereo, Error> {
        let stereo = tuile_film::Stereo {
            packing: match self.packing {
                StereoPacking::SideBySide => tuile_film::Packing::SideBySide,
                StereoPacking::TopBottom => tuile_film::Packing::TopBottom,
            },
            half: self.half,
            divergence: self.divergence,
            baseline_m: self.baseline_m,
            convergence: match self.convergence_m {
                Some(metres) => tuile_film::Convergence::Distance(metres),
                None => tuile_film::Convergence::Ground {
                    height_m: self.ground_m,
                },
            },
        };
        stereo.check()?;
        Ok(stereo)
    }
}

impl Default for RenderSpec {
    fn default() -> Self {
        Self {
            fps: 30,
            scale: 1.0,
            supersample: 2,
            codec: "h264".into(),
            mbps: None,
            sun: None,
            exposure: None,
            contrast: None,
            saturation: None,
            shadow: None,
            haze_density: None,
            haze_height: None,
            haze_horizon: None,
            haze_zenith: None,
            sun_light: None,
            sky_light: None,
            no_tone: false,
            stereo: None,
            smooth: "geometry".into(),
            smooth_bound: tuile_film::smoothing::DEFAULT_BOUND_M,
            smooth_strength: 1.0,
            stitch: true,
            atmosphere: false,
            turbidity: None,
            clock: None,
            sun_scale: None,
            moon_scale: None,
            glare: None,
            penumbra_scale: None,
            read_ahead_frames: None,
            read_ahead_bytes: None,
            tileset: None,
            tileset_sse: None,
            night_texels: None,
            town_level: None,
            town_level_rounding: None,
            town_floor_share: None,
            town_passage_centre: None,
            town_passage_width: None,
            town_colour_kelvin: None,
            town_lights_exponent: None,
            tileset_brightness: None,
            tileset_contrast: None,
            tileset_pivot: None,
            probe_tiles: false,
            probe_base_level: false,
            probe_cuts: None,
        }
    }
}

impl RenderSpec {
    /// The spec's town fields over `towns`: each one stated replaces the
    /// look's.
    fn towns_over(&self, towns: &mut tuile_atmosphere::TownLook) {
        towns.level = self.town_level.unwrap_or(towns.level);
        towns.level_rounding = self.town_level_rounding.unwrap_or(towns.level_rounding);
        towns.floor_share = self.town_floor_share.unwrap_or(towns.floor_share);
        towns.passage.centre = self.town_passage_centre.unwrap_or(towns.passage.centre);
        towns.passage.width = self.town_passage_width.unwrap_or(towns.passage.width);
        towns.colour_kelvin = self.town_colour_kelvin.unwrap_or(towns.colour_kelvin);
        towns.lights_exponent = self.town_lights_exponent.unwrap_or(towns.lights_exponent);
    }

    /// The rendering it asks for. A colour that is not three values, none
    /// below zero, is refused, and so is a spec that asks for no stitching.
    pub fn rendering(&self) -> Result<Rendering, Error> {
        self.rendering_under(&tuile_atmosphere::AirTuning::from_env()?)
    }

    /// [`Self::rendering`] under the air's settings `air`, rather than the
    /// environment's: what the look starts from, the spec's own over them.
    pub fn rendering_under(&self, air: &tuile_atmosphere::AirTuning) -> Result<Rendering, Error> {
        use crate::setup::rgb;
        let mut order = Order {
            scale: self.scale,
            supersample: self.supersample.max(1),
            fps: self.fps.max(1),
            ..Default::default()
        };
        if self.no_tone {
            order.tone = crate::Tone::Off;
        }
        order.stereo = self.stereo.as_ref().map(StereoSpec::stereo).transpose()?;
        order.smooth = match self.smooth.as_str() {
            "off" => tuile_film::smoothing::Smooth::Off,
            "shading" => tuile_film::smoothing::Smooth::Shading,
            "geometry" => tuile_film::smoothing::Smooth::Geometry {
                bound: self.smooth_bound,
            },
            other => return Err(format!("smooth is off, shading or geometry, not {other}").into()),
        };
        order.smooth_strength = self.smooth_strength;
        if !self.stitch {
            return Err("stitching is mandatory: a spec cannot ask for \"stitch\": false".into());
        }
        order.clock = self
            .clock
            .as_deref()
            .map(tuile_tape::Clock::parse)
            .transpose()?;
        // The air's settings, today's where the environment states none:
        // what the look starts from, the spec's own over them.
        order.look = order.look.tuned(air);
        order.ahead = crate::ReadAhead {
            frames: self.read_ahead_frames.unwrap_or(crate::ReadAhead::FRAMES),
            bytes: self.read_ahead_bytes.unwrap_or(crate::ReadAhead::BYTES),
            ..crate::ReadAhead::default()
        };
        order.tileset = self.tileset_order()?;
        if let Some(texels) = self.night_texels {
            order.night.texels = texels;
        }
        self.towns_over(&mut order.look.towns);
        order.probe_tiles = self.probe_tiles;
        order.probe_base_level = self.probe_base_level;
        if let Some(factor) = self.probe_cuts {
            if order.tileset.is_none() || !(factor.is_finite() && factor > 0.0) {
                return Err(format!(
                    "the probe of cuts is a factor above zero over a tileset, not {factor}"
                )
                .into());
            }
            order.probe_cuts = Some(factor);
        }
        if let Some(scale) = self.sun_scale {
            order.look.sun_scale = scale;
        }
        if let Some(scale) = self.moon_scale {
            order.look.moon_scale = scale;
        }
        if let Some(glare) = self.glare {
            order.look.glare = glare;
        }
        if let Some(scale) = self.penumbra_scale {
            order.look.penumbra_scale = scale;
        }
        if (self.atmosphere || self.turbidity.is_some())
            && order.clock.is_none()
            && self.sun.is_none()
        {
            return Err(
                "a film under a physical atmosphere is lit by its frames' instants: \
                        a tape that states them, --clock, or a sun placed by hand (--sun)"
                    .into(),
            );
        }
        if self.atmosphere || self.turbidity.is_some() {
            order.look.atmosphere = Some(air.params);
            order.look.turbidity = self.turbidity;
        }
        let look = &mut order.look;
        if let Some(stops) = self.exposure {
            look.exposure_ev = stops;
        }
        if let Some(power) = self.contrast {
            look.contrast = power;
        }
        if let Some(factor) = self.saturation {
            look.saturation = factor;
        }
        if let Some(strength) = self.shadow {
            look.shadow = strength;
        }
        if let Some(colour) = &self.sun_light {
            look.sun = rgb("sun-light", colour)?;
        }
        if let Some(colour) = &self.sky_light {
            look.world = rgb("sky-light", colour)?;
        }
        // Naming anything of the air asks for the air.
        if self.haze_density.is_some()
            || self.haze_height.is_some()
            || self.haze_horizon.is_some()
            || self.haze_zenith.is_some()
        {
            let haze = look.haze.get_or_insert_with(tuile_film::Haze::default);
            if let Some(density) = self.haze_density {
                haze.density = density;
            }
            if let Some(height) = self.haze_height {
                haze.scale_height = height;
            }
            if let Some(colour) = &self.haze_horizon {
                haze.horizon = rgb("haze-horizon", colour)?;
            }
            if let Some(colour) = &self.haze_zenith {
                haze.zenith = rgb("haze-zenith", colour)?;
            }
        }
        Ok(Rendering {
            order,
            codec: Some(self.codec.clone()),
            bitrate: self.mbps.map_or(0, |mbps| (mbps * 1e6) as u32),
            sun: self.sun,
            scene: None,
        })
    }

    /// The rendering of `film`, over this spec: the scene's air and look
    /// over the environment's, its tileset, and the instants its document
    /// dates. What the spec states itself wins over the scene.
    pub fn rendering_of(&self, film: &tuile_film::SceneFilm) -> Result<Rendering, Error> {
        // A scene that sets its Sun by hand states the light itself: its
        // frames are not dated for light, whatever else its clock drives.
        let dated = film.instant(1).is_some() && film.sun().is_none();
        if dated && (self.clock.is_some() || self.sun.is_some()) {
            return Err(
                "the scene dates its frames, and their light is asked again: --clock or --sun"
                    .into(),
            );
        }
        let mut air = tuile_atmosphere::AirTuning::from_env()?;
        film.tune(&mut air);
        let mut spec = self.clone();
        spec.atmosphere |= film.lit();
        // The Sun the scene sets: the film's one Sun, placed where its
        // first camera stands ([`Engine::open`]). A flag wins over it, as
        // every flag wins over what the scene says.
        spec.sun = spec.sun.or_else(|| film.sun());
        if let (None, Some(tileset)) = (&spec.tileset, &film.sources().tileset) {
            let asset = asset_of(&tileset.from)?;
            spec.tileset = Some(format!("ion:{asset}"));
            spec.tileset_sse = spec
                .tileset_sse
                .or(Some(crate::tileset::TILESET_ERROR_PX / tileset.detail));
        }
        if let (None, true, Some(first)) = (&spec.clock, dated, film.instant(1)) {
            // Where the scene's clock is keyed no one step says it: each
            // frame's light is the scene's own, and this is its start. A
            // scene that places its Sun dates no frame for light.
            let clock = tuile_tape::Clock {
                start_utc: first,
                seconds_per_frame: 0.0,
            };
            spec.clock = Some(clock.to_arg());
        }
        let mut rendering = spec.rendering_under(&air)?;
        rendering.scene = Some(film.clone());
        Ok(rendering)
    }
}

/// The name a scene gives the service a film is baked from.
const SERVICE: &str = "ion";

/// The asset a scene names, of the one service there is.
pub fn asset_of(from: &tuile_scene::AssetService) -> Result<i64, Error> {
    if from.service != SERVICE {
        return Err(format!(
            "the scene names the asset service {:?}: a film's is {SERVICE:?}",
            from.service
        )
        .into());
    }
    // At most 2^53 - 1: the document's own bound.
    Ok(from.asset as i64)
}

impl RenderSpec {
    /// The tileset it asks for, at the error it names; an error named for
    /// no tileset, or one that is not a number of pixels, is refused.
    fn tileset_order(&self) -> Result<Option<crate::tileset::TilesetOrder>, Error> {
        use crate::tileset::{TilesetFrom, TilesetOrder};
        let stated = tuile_atmosphere::baked::BakedFilter {
            brightness: self.tileset_brightness,
            contrast: self.tileset_contrast,
            pivot: self.tileset_pivot,
        };
        let Some(from) = self.tileset.as_deref() else {
            return match (self.tileset_sse, stated == Default::default()) {
                (None, true) => Ok(None),
                _ => Err("a tileset's error or filter is given, and no tileset".into()),
            };
        };
        for (what, value) in [
            ("brightness", stated.brightness),
            ("contrast", stated.contrast),
            ("pivot", stated.pivot),
        ] {
            if let Some(v) = value {
                if !(v.is_finite() && v > 0.0) {
                    return Err(
                        format!("a tileset's {what} is a number above zero, not {v}").into(),
                    );
                }
            }
        }
        let mut order = TilesetOrder::of(TilesetFrom::parse(from)?);
        if let Some(sse) = self.tileset_sse {
            if !(sse.is_finite() && sse > 0.0) {
                return Err(format!("a tileset's error is pixels above zero, not {sse}").into());
            }
            order.sse = sse;
        }
        order.filter = stated;
        Ok(Some(order))
    }
}

/// The prefix of a film's keys: `films/<its packs' name>/<look>`, the look
/// naming everything a rendered picture depends on beside its pack — and
/// not which frames are rendered, so that every part of a film agrees.
pub fn film_prefix(packs: &str, rendering: &Rendering) -> String {
    let look = tuile_pack::scene_digest(&[canonical(rendering).as_bytes()]);
    format!(
        "films/{}/{look}",
        packs.trim_matches('/').trim_start_matches("packs/")
    )
}

/// Fields added to a rendering after films were named by it, each with the
/// text its default prints as. While a field holds its default it is left
/// out of the name, so a film made before it existed keeps its name — and
/// a production stopped then goes on from its parts.
#[cfg(test)]
const FROZEN_DEFAULT_LOOK: &str = "ff9e7af3dbfa95e5";

const LATER_FIELDS: [&str; 15] = [
    // A film from a tape: no scene, the films there were.
    ", scene: None",
    ", clock: None",
    ", sun_scale: 1.0",
    ", moon_scale: 1.0",
    ", glare: 1.0",
    ", penumbra_scale: 1.0",
    // The air's settings as tuning values (`tuile_atmosphere::tuning`):
    // at today's constants, the name a film had before they were.
    ", mie_albedo: 0.8999999999999999",
    // The air's refractivity at the Earth's (`tuile_atmosphere::refraction`):
    // the name a film had before the medium carried it.
    ", refractivity: 0.000287, refractivity_scale_height: 9600.0",
    // Its shown floor at a sixteenth, the floor every film had before the
    // value was stated: a film at the default since, a sixty-fourth, is
    // another picture and has another name.
    ", camera: CameraResponse { follows: 0.75, night_depth_ev: 3.0, white_adaptation: 0.35, meter_reflectance: 0.18, meter_floor: 1.0, shown_floor: 0.0625 }",
    // The veil's bound at its default, no bound (`tuile_atmosphere::veil`),
    // and its release, which a film without a bound never reads.
    ", veil_bound: 0.0",
    ", veil_release: 1.0",
    ", march_steps: [12, 24]",
    ", highlight_knee: 0.5",
    // A tileset over the globe: none, the films there were.
    ", tileset: None",
    // How towns are drawn: today's law at its defaults.
    ", towns: TownLook { level: 0.0, level_rounding: 1.0, floor_share: 0.8, passage: TownPassage { centre: 15.0, width: 6.0 }, colour_kelvin: 4130.0, lights_exponent: 2.2 }",
    // The probe of tiles, which changes no pixel: never in a name.
    ", probe_tiles: false",
    // The probe of the base level off: the films there were.
    ", probe_base_level: false",
    // The probe of cuts off: the films there were.
    ", probe_cuts: None",
];

/// How a tileset's filter that states nothing prints in a rendering's text.
const UNSTATED_FILTER: &str =
    ", filter: BakedFilter { brightness: None, contrast: None, pivot: None }";

/// The name a tileset's filter that states nothing is given in a film's
/// name: the law it is drawn with, and that law's revision. A film with a
/// tileset therefore changes name with the law; a film without one has no
/// filter in its text and keeps its name.
fn applied_filter() -> String {
    format!(
        ", filter: BakedLaw({})",
        tuile_atmosphere::baked::LAW_REVISION
    )
}

/// The text a rendering is named by: everything but which frames are
/// rendered and how far ahead the store is read — neither changes a
/// picture — the later fields at their defaults left out, the night
/// lights' spec among them.
fn canonical(rendering: &Rendering) -> String {
    let mut rendering = rendering.clone();
    rendering.order.frames = None;
    rendering.order.probe_tiles = false;
    rendering.order.ahead = crate::ReadAhead::default();
    rendering.order.night_plan = None;
    let mut text = format!("{rendering:?}")
        .replacen(", night_plan: None", "", 1)
        .replacen(
            &format!(", ahead: {:?}", crate::ReadAhead::default()),
            "",
            1,
        )
        .replacen(
            &format!(", night: {:?}", tuile_bake::open::NightSpec::default()),
            "",
            1,
        );
    for field in LATER_FIELDS {
        text = text.replacen(field, "", 1);
    }
    // The look's compensation, at none: read to the comma after it. Its text
    // is also how 0.05 begins, and what were left of that would be read as
    // the last digit of the exposure before it, another film's name.
    text = text.replacen(", compensation_ev: 0.0, ", ", ", 1);
    // The order's `stitch` field is gone: the ground is always stitched. Its
    // text, always `true` for a film that is drawn, stays in the name, so
    // that no film is renamed by the field's removal.
    text = text.replacen(", skirts: ", ", stitch: true, skirts: ", 1);
    text.replacen(UNSTATED_FILTER, &applied_filter(), 1)
}

/// What owns a tokio runtime of its own — the shared tile store does, to
/// flush from a bake's thread — made and let go off the runtime a production
/// runs on: a runtime may be neither started nor dropped from within another.
pub struct OffRuntime<T: Send + 'static> {
    inner: Option<T>,
}

impl<T: Send + 'static> OffRuntime<T> {
    /// `open` run on a thread of the blocking pool.
    pub async fn open(
        open: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        let inner = tokio::task::spawn_blocking(open)
            .await
            .map_err(|e| e.to_string())??;
        Ok(Self { inner: Some(inner) })
    }

    pub fn get(&self) -> Option<&T> {
        self.inner.as_ref()
    }
}

impl<T: Send + 'static> Drop for OffRuntime<T> {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            // On a thread of its own, waited for: whatever it flushes on its
            // way out is done before this returns.
            let _ = std::thread::spawn(move || drop(inner)).join();
        }
    }
}

/// The engine, set for one film.
pub struct Engine {
    bake: TapeBake,
    /// The shared tile store a bake reads and fills, when there is one.
    tiles: OffRuntime<Option<Tiles>>,
    sources: Sources,
    rendering: Rendering,
    /// The names its parameters give, taken once.
    packs: String,
    film: String,
    /// The runtime a render's reads run on.
    runtime: tokio::runtime::Handle,
}

impl Engine {
    /// The engine for `bake` rendered as `rendering` says. `runs` holds the
    /// packs and `tiles` the tile store the render reads; `cache` is where
    /// chunks of both are kept while the film is made. `first` is the
    /// film's first frame: the sun is placed where its camera is.
    pub async fn open(
        bake: TapeBake,
        mut rendering: Rendering,
        first: u32,
        runs: Arc<dyn Objects>,
        tiles: Arc<dyn Objects>,
        cache: &Path,
    ) -> Result<Self, Error> {
        // One sun for the whole film: placed anew at each part's first
        // frame, it would step between two parts. Placed even when none is
        // asked for: the look's own is unoriented ([`placed_sun`]).
        let eye = first
            .checked_sub(1)
            .and_then(|i| bake.poses.get(i as usize))
            .map(|pose| pose.position);
        match (eye, rendering.sun) {
            (Some(eye), sun) => rendering.order.look.to_sun = placed_sun(eye, sun),
            (None, Some(_)) => {
                return Err(format!(
                    "frame {first} is not one of the tape's {}",
                    bake.poses.len()
                )
                .into())
            }
            (None, None) => {}
        }
        let packs = bake.packs();
        let film = film_prefix(&packs, &rendering);
        // The night lights' plan of the whole tape, for every part alike:
        // what the packs name, not a picture's setting.
        rendering.order.night_plan = bake.night_plan().map(Arc::new);
        Ok(Self {
            tiles: {
                let layers = bake.store_layers();
                // The store's requests on the host's runtime, which outlives
                // the engine.
                let io = tokio::runtime::Handle::current();
                OffRuntime::open(move || Tiles::from_env_with_layers(&io, layers)).await?
            },
            sources: Sources::open(runs, tiles, cache).await?,
            bake,
            rendering,
            packs,
            film,
            runtime: tokio::runtime::Handle::current(),
        })
    }

    fn tiles(&self) -> Option<&Tiles> {
        self.tiles.get().and_then(Option::as_ref)
    }

    /// The sources a part's render reads: another reader of the store
    /// ([`Sources::anew`]). The part's bake has just published into the
    /// store, and a reader is told the store once, by a clock that stands
    /// still: one kept for the film would read what was published since an
    /// earlier part as absent.
    async fn part_sources(&self) -> Result<Sources, Error> {
        self.sources.anew().await
    }

    async fn rendered(&self, frames: Stretch, pack: &str, out: &Path) -> Result<(), Error> {
        let sources = self.part_sources().await?;
        let film = Film::of(sources.packs.objects.as_ref(), &[pack]).await?;
        let mut order = self.rendering.order.clone();
        order.frames = Some((frames.first, frames.last));
        let mut sink = film_sink(
            out.to_string_lossy().into_owned(),
            self.rendering.bitrate,
            self.rendering.codec.as_deref(),
        )?;
        let mut scene = self
            .rendering
            .scene
            .as_ref()
            .map(|scene| scene.overlays(order.look));
        let mut nothing = ();
        let overlays: &mut dyn tuile_film::Overlays = match &mut scene {
            Some(scene) => scene,
            None => &mut nothing,
        };
        let drawn = render(&sources, &film, &order, overlays, sink.as_mut(), &mut ()).await;
        say_revalidations(frames, &sources);
        drawn?;
        Ok(())
    }
}

/// What became of the store's small objects for a part's reader, said once
/// the part is rendered: each part has a reader of its own.
fn say_revalidations(frames: Stretch, sources: &Sources) {
    let r = sources.revalidations();
    tracing::info!(
        first = frames.first,
        last = frames.last,
        unchanged = r.unchanged,
        fetched = r.fetched,
        fetched_bytes = r.fetched_bytes,
        absent = r.absent,
        kept = r.kept,
        "STORE-REVALIDATIONS"
    );
}

impl Host for Engine {
    fn packs(&self) -> String {
        self.packs.clone()
    }

    fn film(&self) -> String {
        self.film.clone()
    }

    /// Nothing yet: each chunk's bake fetches what it reads into the tile
    /// store itself, and what the whole film shares — the sun's place, the
    /// night lights' plan — is worked out when the engine is opened.
    fn shared(&self, _frames: Stretch) -> Result<(), Failed> {
        Ok(())
    }

    fn bake(&self, frames: Stretch, out: &Path) -> Result<(), Failed> {
        if self.bake.token.is_empty() && self.bake.needs_token() {
            return Err(Failed::for_good(
                "a pack is to be baked and TUILE_ION_TOKEN is not set",
            ));
        }
        let baked = self.bake.bake(frames.first, frames.last, out, self.tiles());
        // Whatever the bake fetched is published, even if it failed.
        let flushed = self.tiles().map(Tiles::flush).transpose();
        baked.map_err(Failed::once)?;
        flushed.map_err(Failed::once)?;
        Ok(())
    }

    fn render(&self, frames: Stretch, pack: &str, out: &Path) -> Result<(), Failed> {
        // Called on a thread of its own: the render's reads are waited for
        // here, on the runtime that made the engine.
        self.runtime
            .block_on(self.rendered(frames, pack, out))
            .map_err(|e| failed_render(&e, &mut |line: &str| println!("{line}")))
    }
}

/// What a render's failure `e` is to the production. Tiles absent from the
/// store fail for good — the same tiles would be absent on the next try —
/// each of them said through `say` first, a line apiece. A tile renewed since
/// the bake fails until its frames are baked again. Anything else is worth
/// another try.
fn failed_render(e: &Error, say: &mut dyn FnMut(&str)) -> Failed {
    if let Some(renewed) = e.downcast_ref::<RenewedTile>() {
        return Failed::until_baked(renewed.to_string());
    }
    match e.downcast_ref::<AbsentTiles>() {
        Some(absent) => {
            for line in absent.lines() {
                say(&line);
            }
            Failed::for_good(e.to_string())
        }
        None => Failed::once(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_farm::produce::Retry;

    #[test]
    fn a_render_short_of_tiles_says_each_of_them_and_fails_for_good() {
        let absent = AbsentTiles {
            frames: (451, 900),
            tiles: vec![
                ("asset-1".into(), (13, 8116, 6133)),
                ("asset-2".into(), (18, 130175, 94701)),
                ("asset-2".into(), (18, 130174, 94700)),
            ],
        };
        let mut said = Vec::new();
        let failed = failed_render(&(Box::new(absent) as Error), &mut |line: &str| {
            said.push(line.to_string())
        });
        assert_eq!(failed.retry, Retry::Never, "they would be absent again");
        assert_eq!(
            said,
            [
                "not in the tile store: asset-1 13/8116/6133",
                "not in the tile store: asset-2 18/130175/94701",
                "not in the tile store: asset-2 18/130174/94700",
                "absent from the tile store: asset-1 level 13: 1 tile",
                "absent from the tile store: asset-2 level 18: 2 tiles",
            ]
        );
        // Any other failure says nothing and is tried again.
        let mut said = Vec::new();
        let other: Error = "the encoder went away".into();
        let failed = failed_render(&other, &mut |line: &str| said.push(line.to_string()));
        assert_eq!(failed.retry, Retry::Same);
        assert!(said.is_empty());
    }

    /// A tile renewed since the bake is named, and sends its frames back to
    /// be baked: rendering the same pack again would meet it again.
    #[test]
    fn a_render_that_meets_a_renewed_tile_asks_for_its_bake() {
        let renewed = RenewedTile {
            layer: "asset-2".into(),
            at: (18, 130175, 94701),
        };
        let failed = failed_render(&(Box::new(renewed) as Error), &mut |_| {});
        assert_eq!(failed.retry, Retry::Baked);
        assert!(
            failed.why.contains("18/130175/94701 of layer asset-2"),
            "{}",
            failed.why
        );
    }

    #[test]
    fn a_spec_for_two_eyes_reads_from_json_and_is_held_to_its_bounds() {
        // Mono unless asked: an order of before reads, and writes, as it did.
        let mono: RenderSpec = serde_json::from_str(r#"{"fps": 30}"#).expect("a spec");
        assert!(mono.rendering().expect("rendering").order.stereo.is_none());
        assert!(!serde_json::to_string(&mono)
            .expect("json")
            .contains("stereo"));

        let spec: RenderSpec = serde_json::from_str(
            r#"{"stereo": {"packing": "top-bottom", "half": true, "convergence_m": 900}}"#,
        )
        .expect("a stereo spec");
        let stereo = spec
            .rendering()
            .expect("rendering")
            .order
            .stereo
            .expect("two eyes");
        assert_eq!(stereo.packing, tuile_film::Packing::TopBottom);
        assert!(stereo.half);
        assert_eq!(stereo.divergence, tuile_film::DEFAULT_DIVERGENCE);
        assert_eq!(stereo.convergence, tuile_film::Convergence::Distance(900.0));
        // No distance: the ground, at the height given.
        let ground: RenderSpec =
            serde_json::from_str(r#"{"stereo": {"ground_m": 1200}}"#).expect("a spec");
        assert_eq!(
            ground
                .rendering()
                .expect("rendering")
                .order
                .stereo
                .map(|s| s.convergence),
            Some(tuile_film::Convergence::Ground { height_m: 1200.0 })
        );
        let hyper: RenderSpec =
            serde_json::from_str(r#"{"stereo": {"baseline_m": 10}}"#).expect("a spec");
        assert_eq!(
            hyper
                .rendering()
                .expect("rendering")
                .order
                .stereo
                .and_then(|s| s.baseline_m),
            Some(10.0)
        );
        assert!(
            serde_json::from_str::<RenderSpec>(r#"{"stereo": {"baseline_m": -3}}"#)
                .expect("parsed")
                .rendering()
                .is_err()
        );
        // Out of bounds, or a field nobody knows: refused.
        let wild: RenderSpec =
            serde_json::from_str(r#"{"stereo": {"divergence": 0.3}}"#).expect("parsed");
        assert!(wild.rendering().is_err());
        assert!(serde_json::from_str::<RenderSpec>(r#"{"stereo": {"ipd": 0.065}}"#).is_err());
        assert!(
            serde_json::from_str::<RenderSpec>(r#"{"stereo": {"packing": "anaglyph"}}"#).is_err()
        );
    }

    /// A rendering at the defaults, its ground's smoothing and its shown
    /// floor stated: off and a sixteenth, the defaults when
    /// [`FROZEN_DEFAULT_LOOK`] was recorded, so the frozen name stays the
    /// name of this very rendering. The defaults since (geometry, a
    /// sixty-fourth) are another picture, another name: see
    /// `a_film_is_kept_under_its_packs_and_its_look_and_not_under_its_frames`.
    fn rendering() -> Rendering {
        let mut order = Order {
            smooth: tuile_film::smoothing::Smooth::Off,
            ..Order::default()
        };
        order.look.camera.shown_floor = 1.0 / 16.0;
        Rendering {
            order,
            codec: None,
            bitrate: 12_000_000,
            sun: None,
            scene: None,
        }
    }

    /// What holds a runtime of its own, as the shared tile store does: made
    /// and let go on the async runtime that drives a production, either one
    /// panics ("Cannot start a runtime from within a runtime").
    struct OwnRuntime(#[allow(dead_code, reason = "held for its drop")] tokio::runtime::Runtime);

    impl OwnRuntime {
        fn open() -> Result<Self, String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .map_err(|e| e.to_string())?;
            runtime.block_on(async {});
            Ok(Self(runtime))
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_owns_a_runtime_is_made_and_let_go_off_the_production_s_own() {
        let held = OffRuntime::open(OwnRuntime::open).await.expect("opened");
        assert!(held.get().is_some());
        drop(held);
        // Nothing to hold is nothing.
        let none = OffRuntime::<OwnRuntime>::open(|| Err("not configured".into())).await;
        assert!(none.is_err());
    }

    /// A tape of one camera, baked by reference.
    fn one_camera() -> TapeBake {
        TapeBake {
            token: String::new(),
            cache_dir: None,
            poses: vec![tuile_tape::Frame {
                position: [6_400_000.0, 0.0, 0.0],
                direction: [-1.0, 0.0, 0.0],
                up: [0.0, 0.0, 1.0],
                fovy: 0.8,
            }],
            viewport: (1280.0, 720.0),
            sse: None,
            terrain: None,
            imagery: None,
            content: tuile_pack::Content::References,
            ground: tuile_bake::open::Ground::Ion,
            night_lights: None,
            night: Default::default(),
            substitute: None,
            sources: None,
            catalogue: None,
            surveys: Vec::new(),
            addressed: Default::default(),
            detail: Vec::new(),
        }
    }

    /// A film's parts are baked and rendered one after the other by one
    /// engine. A part's bake publishes a tile into a zone an earlier part's
    /// render already read: the part's render reads it there, and does not
    /// find it absent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_part_s_render_reads_what_its_bake_published_into_a_zone_already_read() {
        use crate::source::on_disk::{imagery_store, objects, publish, read};
        let dir = tempfile::tempdir().expect("dir");
        let store = imagery_store(dir.path()).await;
        // Two tiles of one zone at level 4: 77 and 78 >> 3 are 9, 50 >> 3 is 6.
        let (a, b) = ((7, 77, 50), (7, 78, 50));
        publish(&store, a, "A").await;
        let objects = objects(dir.path());
        let engine = Engine::open(
            one_camera(),
            rendering(),
            1,
            objects.clone(),
            objects,
            &dir.path().join("cache"),
        )
        .await
        .expect("engine");
        // An earlier part's render read the zone, before B was in it.
        let earlier = engine.part_sources().await.expect("earlier part");
        assert_eq!(read(&earlier, a).await, "A");
        assert_eq!(read(&earlier, b).await, "absent");
        // This part's bake publishes B into that zone; its render reads it.
        publish(&store, b, "B").await;
        let part = engine.part_sources().await.expect("this part");
        assert_eq!(
            read(&part, b).await,
            "B",
            "a tile published into a zone after the reader read it"
        );
    }

    /// A tileset is asked for by an asset or a URL, at an error of its
    /// own; its error without it, or no error at all, is refused. A URL's
    /// query is not named into anything printed.
    #[test]
    fn a_spec_asks_for_a_tileset_by_asset_or_url() {
        use crate::tileset::{TilesetFrom, TILESET_ERROR_PX};
        let spec: RenderSpec =
            serde_json::from_str(r#"{"tileset": "ion:42", "tileset_sse": 8}"#).expect("a spec");
        let tileset = spec
            .rendering()
            .expect("rendering")
            .order
            .tileset
            .expect("a tileset");
        assert_eq!(tileset.from, TilesetFrom::Ion(42));
        assert_eq!(tileset.sse, 8.0);
        let url: RenderSpec =
            serde_json::from_str(r#"{"tileset": "https://tiles.example/root.json?key=SECRET"}"#)
                .expect("a spec");
        let order = url.rendering().expect("rendering").order;
        assert_eq!(
            order.tileset.as_ref().map(|t| t.sse),
            Some(TILESET_ERROR_PX)
        );
        assert!(!format!("{order:?}").contains("SECRET"));
        for wrong in [
            r#"{"tileset_sse": 8}"#,
            r#"{"tileset": "ion:x"}"#,
            r#"{"tileset": "ftp://tiles.example/root.json"}"#,
            r#"{"tileset": "ion:42", "tileset_sse": 0}"#,
            r#"{"tileset_brightness": 0.8}"#,
            r#"{"tileset": "ion:42", "tileset_contrast": 0}"#,
            r#"{"tileset": "ion:42", "tileset_pivot": -1}"#,
        ] {
            let spec: RenderSpec = serde_json::from_str(wrong).expect("parsed");
            assert!(spec.rendering().is_err(), "{wrong}");
        }
        // None asked, none written.
        let none = serde_json::to_string(&RenderSpec::default()).expect("json");
        assert!(!none.contains("tileset"), "{none}");
    }

    #[test]
    fn a_film_is_kept_under_its_packs_and_its_look_and_not_under_its_frames() {
        let film = film_prefix("packs/abc.references", &rendering());
        // The name of a default rendering, frozen: what it was before any
        // later field existed. A change here renames every film.
        assert!(!canonical(&rendering()).contains("night_lights"));
        assert!(!canonical(&rendering()).contains("compensation_ev"));
        assert_eq!(
            film,
            format!("films/abc.references/{}", FROZEN_DEFAULT_LOOK)
        );
        assert!(film.starts_with("films/abc.references/"), "{film}");
        assert_eq!(film_prefix("packs/abc.references/", &rendering()), film);
        // Whichever frames are rendered, it is the same film.
        let mut part = rendering();
        part.order.frames = Some((51, 100));
        assert_eq!(film_prefix("packs/abc.references", &part), film);
        // However far ahead the store is read, it is the same film.
        let mut ahead = rendering();
        ahead.order.ahead = crate::ReadAhead {
            frames: 12,
            bytes: 1 << 30,
            workers: 3,
        };
        assert_eq!(film_prefix("packs/abc.references", &ahead), film);
        // Nor as the spec asks it.
        let asked = RenderSpec {
            read_ahead_frames: Some(16),
            read_ahead_bytes: Some(1),
            ..RenderSpec::default()
        }
        .rendering()
        .expect("rendering");
        assert_eq!(asked.order.ahead.frames, 16);
        assert_eq!(asked.order.ahead.bytes, 1);
        let stock = RenderSpec::default().rendering().expect("rendering");
        assert_eq!(
            film_prefix("packs/abc.references", &asked),
            film_prefix("packs/abc.references", &stock)
        );
        // The night lights' budget: the default names what it always
        // named; another is another picture, another film.
        let night = |texels| {
            RenderSpec {
                night_texels: texels,
                ..RenderSpec::default()
            }
            .rendering()
            .expect("rendering")
        };
        let default_texels = tuile_bake::open::NightSpec::default().texels;
        let unset = film_prefix("packs/abc.references", &night(None));
        assert_eq!(unset, film_prefix("packs/abc.references", &stock));
        assert_eq!(
            film_prefix("packs/abc.references", &night(Some(default_texels))),
            unset
        );
        assert_ne!(
            film_prefix("packs/abc.references", &night(Some(1 << 20))),
            unset
        );
        assert_eq!(night(Some(1 << 20)).order.night.texels, 1 << 20);

        // Anything of the picture is another film; another bake too.
        let mut others = vec![film_prefix("packs/abd.references", &rendering())];
        for change in [
            (|r: &mut Rendering| r.order.fps = 60) as fn(&mut Rendering),
            |r| r.order.scale = 0.5,
            |r| r.order.supersample = 1,
            |r| r.order.look.exposure_ev = 1.6,
            |r| r.order.look.compensation_ev = 0.5,
            // A twentieth of a stop, by either setting: two films.
            |r| {
                r.order.look.exposure_ev = 1.0;
                r.order.look.compensation_ev = 0.05
            },
            |r| r.order.look.exposure_ev = 1.05,
            |r| r.order.look.shadow = 1.0,
            |r| r.order.look.haze = Some(tuile_film::Haze::default()),
            |r| r.order.tone = crate::Tone::Off,
            |r| r.codec = Some("h264".into()),
            |r| r.bitrate = 45_000_000,
            |r| r.sun = Some((255.0, 10.0)),
            |r| r.order.stereo = Some(tuile_film::Stereo::default()),
            |r| r.order.look.camera.follows = 0.6,
            |r| r.order.look.camera.meter_reflectance = 0.25,
            |r| r.order.look.camera.shown_floor = 1.0 / 64.0,
            |r| r.order.look.veil_bound = 3.0,
            |r| r.order.look.march_steps = [16, 24],
            |r| r.order.look.highlight_knee = 0.6,
            |r| {
                r.order.tileset = Some(crate::tileset::TilesetOrder::of(
                    crate::tileset::TilesetFrom::Ion(1),
                ))
            },
            |r| r.order.look.towns.level = 0.3,
            |r| r.order.look.towns.floor_share = 0.6,
            |r| r.order.look.towns.level_rounding = 0.5,
            |r| r.order.look.towns.passage.centre = 14.0,
            |r| r.order.look.towns.passage.width = 4.0,
            |r| r.order.look.towns.colour_kelvin = 3000.0,
            |r| r.order.look.towns.lights_exponent = 2.0,
            // The ground's smoothing is of the picture: the order's default
            // (geometry) names a film of its own, as shading does.
            |r| r.order.smooth = Order::default().smooth,
            |r| r.order.smooth = tuile_film::smoothing::Smooth::Shading,
            |r| r.order.look.reflectance = 5.0,
            |r| r.order.look.atmosphere = Some(tuile_film::AtmosphereParams::default()),
            |r| {
                let mut air = tuile_film::AtmosphereParams::default();
                air.mie_albedo = 0.95;
                r.order.look.atmosphere = Some(air)
            },
            |r| {
                r.order.look.atmosphere =
                    Some(tuile_film::AtmosphereParams::default().with_aerosol_depth(0.06))
            },
            |r| {
                let mut air = tuile_film::AtmosphereParams::default();
                air.mie_scale_height = 2000.0;
                r.order.look.atmosphere = Some(air)
            },
        ] {
            let mut changed = rendering();
            change(&mut changed);
            others.push(film_prefix("packs/abc.references", &changed));
        }
        others.push(film);
        let distinct: std::collections::HashSet<&String> = others.iter().collect();
        assert_eq!(distinct.len(), others.len(), "{others:?}");
    }

    #[test]
    fn at_todays_air_an_atmosphere_film_keeps_the_name_it_had() {
        // The tuning values' fields at their defaults are left out of the
        // name, so an atmosphere film's text is the one it was before they
        // existed, field for field.
        let mut r = rendering();
        r.order.look.atmosphere = Some(tuile_film::AtmosphereParams::default());
        let text = canonical(&r);
        for gone in [
            "mie_albedo",
            "camera:",
            "veil_bound",
            "march_steps",
            "highlight_knee",
            "towns",
        ] {
            assert!(!text.contains(gone), "{gone} in {text}");
        }
        // The air itself is in the name, as the medium's values: today's
        // default is the calibration's (`air-defaults.toml`, aerosols of
        // anisotropy 0.574 where it was 0.8), so a film under it is named
        // for that air — a film made under the former air does not share
        // its name, nor its pictures.
        assert!(
            text.contains("mie_anisotropy: 0.5739159591621354, ozone_absorption"),
            "{text}"
        );
    }

    #[test]
    fn the_air_s_settings_reach_the_rendering_and_its_name() {
        let air = tuile_atmosphere::AirTuning::from_lookup(|k| {
            match k {
                "TUILE_AIR_AOD_550" => Some("0.05"),
                "TUILE_AIR_VEIL_BOUND" => Some("4"),
                "TUILE_LOOK_EXPOSURE_EV" => Some("0.5"),
                _ => None,
            }
            .map(String::from)
        })
        .expect("in range");
        let spec = RenderSpec {
            atmosphere: true,
            sun: Some((180.0, 40.0)),
            ..RenderSpec::default()
        };
        let tuned = spec.rendering_under(&air).expect("tuned");
        let look = tuned.order.look;
        assert_eq!(look.atmosphere, Some(air.params));
        assert_eq!((look.veil_bound, look.exposure_ev), (4.0, 0.5));
        // The spec's own flags win over the environment's.
        let flagged = RenderSpec {
            exposure: Some(1.5),
            ..spec.clone()
        }
        .rendering_under(&air)
        .expect("flagged");
        assert_eq!(flagged.order.look.exposure_ev, 1.5);
        let today = spec
            .rendering_under(&tuile_atmosphere::AirTuning::default())
            .expect("today");
        assert_eq!(
            today.order.look.atmosphere,
            Some(tuile_film::AtmosphereParams::default())
        );
        assert_ne!(
            film_prefix("packs/abc.references", &tuned),
            film_prefix("packs/abc.references", &today)
        );
    }

    /// Every town flag reaches the look, each its own field: the test that
    /// fails when the spec drops one.
    #[test]
    fn every_town_flag_reaches_the_look() {
        let d = tuile_atmosphere::TownLook::default();
        let moved = |v: f32| v + 0.25;
        let spec = RenderSpec {
            town_level: Some(moved(d.level)),
            town_level_rounding: Some(moved(d.level_rounding)),
            town_floor_share: Some(moved(d.floor_share)),
            town_passage_centre: Some(moved(d.passage.centre)),
            town_passage_width: Some(moved(d.passage.width)),
            town_colour_kelvin: Some(moved(d.colour_kelvin)),
            town_lights_exponent: Some(moved(d.lights_exponent)),
            ..RenderSpec::default()
        };
        let towns = spec.rendering().expect("a rendering").order.look.towns;
        assert_eq!(
            towns,
            tuile_atmosphere::TownLook {
                level: moved(d.level),
                level_rounding: moved(d.level_rounding),
                floor_share: moved(d.floor_share),
                passage: tuile_atmosphere::TownPassage {
                    centre: moved(d.passage.centre),
                    width: moved(d.passage.width),
                },
                colour_kelvin: moved(d.colour_kelvin),
                lights_exponent: moved(d.lights_exponent),
            }
        );
        let unset = RenderSpec::default().rendering().expect("a rendering");
        assert_eq!(unset.order.look.towns, d);
    }

    /// A tileset's filter stated is a film of its own, apart from the
    /// law's.
    #[test]
    fn a_tileset_filter_stated_names_its_own_film() {
        let spec = |brightness: Option<f32>| RenderSpec {
            tileset: Some("ion:42".into()),
            tileset_brightness: brightness,
            ..RenderSpec::default()
        };
        let law = spec(None).rendering().expect("rendering");
        let stated = spec(Some(0.8)).rendering().expect("rendering");
        assert_eq!(
            stated.order.tileset.as_ref().map(|t| t.filter.brightness),
            Some(Some(0.8))
        );
        assert!(canonical(&law).contains("BakedLaw"), "{}", canonical(&law));
        assert_ne!(
            film_prefix("packs/abc.references", &law),
            film_prefix("packs/abc.references", &stated)
        );
    }

    /// A film with a tileset draws it through the filter, so its name is
    /// no longer the one it had before the filter — the store would hand
    /// back the pictures lit twice — and names the law it is drawn with. A
    /// film without a tileset keeps its name.
    #[test]
    fn a_tileset_film_names_the_law_its_filter_is_drawn_with() {
        let tileset = RenderSpec {
            tileset: Some("ion:42".into()),
            ..RenderSpec::default()
        }
        .rendering()
        .expect("rendering");
        let text = canonical(&tileset);
        // Its name before the filter: the same text, the filter unnamed.
        let before = text.replacen(&applied_filter(), "", 1);
        assert!(!before.contains("filter"), "{before}");
        assert_ne!(text, before, "the filter is not in the film's name");
        assert!(text.contains("BakedLaw(1)"), "{text}");

        let bare = RenderSpec::default().rendering().expect("rendering");
        assert!(!canonical(&bare).contains("filter"), "{}", canonical(&bare));
    }

    /// The probe of tiles changes no pixel, so no film's name: with it or
    /// without, a film is the same film.
    #[test]
    fn the_probe_of_tiles_names_no_film() {
        let spec = |probe_tiles| RenderSpec {
            tileset: Some("ion:42".into()),
            probe_tiles,
            ..RenderSpec::default()
        };
        let with = spec(true).rendering().expect("rendering");
        assert!(with.order.probe_tiles);
        assert_eq!(
            film_prefix("packs/abc.references", &with),
            film_prefix(
                "packs/abc.references",
                &spec(false).rendering().expect("rendering")
            )
        );
        assert!(!canonical(&with).contains("probe"), "{}", canonical(&with));
    }

    /// The probe of the base level changes pixels: a film of its own. Off,
    /// a film keeps the name it had before the probe.
    #[test]
    fn the_probe_of_the_base_level_names_its_own_film() {
        let spec = |probe_base_level| RenderSpec {
            tileset: Some("ion:42".into()),
            probe_base_level,
            ..RenderSpec::default()
        };
        let off = spec(false).rendering().expect("rendering");
        let on = spec(true).rendering().expect("rendering");
        assert!(on.order.probe_base_level);
        assert!(
            !canonical(&off).contains("probe_base_level"),
            "{}",
            canonical(&off)
        );
        assert_ne!(
            film_prefix("packs/abc.references", &off),
            film_prefix("packs/abc.references", &on)
        );
    }

    /// The probe of cuts changes pixels: a film of its own. Off, a film
    /// keeps the name it had before the probe.
    #[test]
    fn the_probe_of_cuts_names_its_own_film() {
        let spec = |probe_cuts| RenderSpec {
            tileset: Some("ion:42".into()),
            probe_cuts,
            ..RenderSpec::default()
        };
        let off = spec(None).rendering().expect("rendering");
        let on = spec(Some(0.05)).rendering().expect("rendering");
        assert_eq!(on.order.probe_cuts, Some(0.05));
        assert!(
            !canonical(&off).contains("probe_cuts"),
            "{}",
            canonical(&off)
        );
        assert_ne!(
            film_prefix("packs/abc.references", &off),
            film_prefix("packs/abc.references", &on)
        );
        assert!(RenderSpec {
            probe_cuts: Some(0.05),
            ..RenderSpec::default()
        }
        .rendering()
        .is_err());
    }
}
