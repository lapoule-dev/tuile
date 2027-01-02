// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The physical atmosphere on a GPU (feature `wgpu`): Hillaire's constant
//! tables, computed on the CPU ([`LutAtmosphere`]) and uploaded; the
//! sky-view tables, made on the GPU for a frame's light; and the uniform
//! every shader reads them by.
//!
//! Shared by every wgpu renderer of this air — a film's compute passes and
//! an interactive viewer's fragments — with the WGSL they draw it with
//! ([`SKY_VIEW_WGSL`], [`SEEN_WGSL`]): one implementation, so the two cannot
//! quietly disagree about the colour of the sky.
//!
//! Everything here is a frame's, not an eye's: the light, the tables and
//! the sky-view are worked out once, from the frame's own camera, and both
//! eyes of a stereo frame read the same. Only where the air's sphere stands
//! from the eye is restated for each picture.
//!
//! The light is the moment's, but it is not the camera's alone: the sun and
//! the Moon are one direction each, ECEF, and every ground point and every
//! line of sight is lit by them where it is — its own height, its own up —
//! so that one frame holds a day side and a night side with the terminator
//! between them. What is the frame's is the exposure, the sky's harmonic
//! set against each point's own level light, and the sky-view seen from
//! the eye.

use crate::data::{HeldMoon, SkyData, MOON_SIZE, STARS_SIZE};
use crate::hillaire::{IRRADIANCE_SIZE, MULTI_SCATTERING_SIZE, SKY_VIEW_SIZE, TRANSMITTANCE_SIZE};
use crate::{AtmosphereParams, LutAtmosphere, SkyLight, SkyLook};
use glam::DVec3;

/// The sky-view tables' texel sums (`sky_view_texel`), after
/// [`crate::hillaire::WGSL`].
pub const SKY_VIEW_WGSL: &str = include_str!("sky_view.wgsl");
/// The sky-view tables made in compute, after [`SKY_VIEW_WGSL`].
pub const SKY_VIEW_COMPUTE_WGSL: &str = include_str!("sky_view_compute.wgsl");
/// The sky-view tables drawn, after [`SKY_VIEW_WGSL`].
pub const SKY_VIEW_RENDER_WGSL: &str = include_str!("sky_view_render.wgsl");
/// The sky along a line of sight and a ground point through the air
/// (`sky_seen`, `ground_seen`), and the display's grade (`roll_off`,
/// `graded`), after [`crate::hillaire::WGSL`].
pub const SEEN_WGSL: &str = include_str!("seen.wgsl");
/// The aerial table made in compute, after [`aerial_wgsl`].
pub const AERIAL_TABLE_COMPUTE_WGSL: &str = include_str!("aerial_table_compute.wgsl");
/// The aerial table drawn, after [`aerial_wgsl`].
pub const AERIAL_TABLE_RENDER_WGSL: &str = include_str!("aerial_table_render.wgsl");

/// The aerial table's nodes (`aerial_table.wgsl`): points all round the
/// eye — columns of azimuth — at a distance from it — rows — in layers of
/// height over the air's sphere, from a sea's depth to over the highest
/// summits. The air between the eye and the ground, worked out once a frame
/// at these nodes and read between them by every ground fragment, where
/// each fragment used to march its own: a hundred and fifty thousand
/// marches a frame rather than one a fragment of a picture of millions,
/// for a picture within a code value or two of the fragment's own march
/// (`tests/aerial_table.rs` holds it to that). Odd layers: one of them at
/// the sphere itself.
pub const AERIAL_TABLE_SIZE: [u32; 3] = [AERIAL_COLUMNS, 96, 25];

/// The aerial table's columns of azimuth, all round the eye: 2.25° apart
/// on average, spread by the sun's azimuth (`aerial_column_of` in
/// `aerial_table.wgsl`) — more of them across the sun's direction, where
/// the terminator crosses them seen from orbit.
///
/// The veil changes fastest across the terminator, and seen from orbit the
/// terminator runs across the columns. With 64, read between two of them
/// 600 to 800 km away from 500 km up, it came out 17 % over the march; with
/// 128 evenly spread, 1.1 and 1.4 code values past a thousandth of the
/// picture — while the veil's bound of six hid the rest. With no bound
/// (the default since the veil's law), 128 evenly spread came out 4.3 past
/// a thousandth and 7.8 at most over the terminator, 3.5 and 3.7 into a low
/// sun (the layers: `aerial_layer_height`). 256 columns and 35 layers held
/// both, at 2.6 times the cost; 160 spread by the sun's azimuth and 25
/// layers, seven of them under the sphere, hold them at 2.2 and 4.0
/// (terminator), 2.0 and 2.3 (low sun).
///
/// Made on an Apple M2 in 2.54 ms (compute) and 2.90 ms (drawn), for 1.97
/// and 2.30 ms with 128 evenly spread (`examples/frame_light_cost.rs`); the
/// texture (`AERIAL_FORMAT`, 8 bytes a texel) 800 × 960, 6.1 MB, for
/// 640 × 960, 4.9 MB. Not measured on a phone.
pub const AERIAL_COLUMNS: u32 = 160;

/// How many of the aerial table's layers stand side by side in its
/// texture: a texture no wider than WebGL2 promises (2048).
pub const AERIAL_GRID: u32 = 5;

const _: () = assert!(
    AERIAL_TABLE_SIZE[0] * AERIAL_GRID <= 2048
        && AERIAL_TABLE_SIZE[2].is_multiple_of(AERIAL_GRID)
        && 2 * AERIAL_TABLE_SIZE[1] * (AERIAL_TABLE_SIZE[2] / AERIAL_GRID) <= 2048
        && !AERIAL_TABLE_SIZE[2].is_multiple_of(2),
    "the aerial table's tiles fill whole rows of a texture WebGL2 can hold, a layer at the sphere"
);

/// The aerial table's texture: its width and height in texels.
pub const fn aerial_texture_size() -> [u32; 2] {
    let [w, h, d] = AERIAL_TABLE_SIZE;
    [w * AERIAL_GRID, 2 * h * (d / AERIAL_GRID)]
}

/// The aerial table's texels: half floats, filtered by the sampler. Its
/// veil is pre-exposed, as the picture is, so a night keeps its digits.
pub const AERIAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The aerial table's sums and its reading (`aerial_node`, `air_seen`),
/// after [`crate::hillaire::WGSL`], with the table's size written in.
pub fn aerial_wgsl() -> String {
    let [w, h, d] = AERIAL_TABLE_SIZE;
    format!(
        "const AERIAL_WIDTH: u32 = {w}u;\nconst AERIAL_HEIGHT: u32 = {h}u;\n\
         const AERIAL_SLICES: u32 = {d}u;\nconst AERIAL_GRID: u32 = {AERIAL_GRID}u;\n{}",
        include_str!("aerial_table.wgsl")
    )
}

/// `Atmosphere` in `hillaire.wgsl`, byte for byte.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct AtmosphereUniform {
    pub centre: [f32; 4],
    pub rayleigh: [f32; 4],
    pub mie: [f32; 4],
    pub ozone: [f32; 4],
    pub shape: [f32; 4],
    pub sun: [f32; 4],
    pub up: [f32; 4],
    pub illuminance: [f32; 4],
    pub floor: [f32; 4],
    pub sh_x: [f32; 4],
    pub sh_y: [f32; 4],
    pub sh_z: [f32; 4],
    pub moon: [f32; 4],
    pub moon_disc: [f32; 4],
    pub moon_shade: [f32; 4],
    pub ground: [f32; 4],
    pub added: [f32; 4],
    pub least: [f32; 4],
    pub least_sky: [f32; 4],
    pub level_ref: [f32; 4],
    /// Rows of the turn from the planet's axes to the star catalogue's
    /// (J2000); w: nothing.
    pub stars_x: [f32; 4],
    pub stars_y: [f32; 4],
    pub stars_z: [f32; 4],
    /// xyz: the Earth's centre from the eye; w: 1 when there are night
    /// lights.
    pub earth: [f32; 4],
    /// x: the sun's disc's scale; y: the Moon's; z: the glare's strength;
    /// w: the air's saturation ([`SkyLook::air_saturation`]).
    pub discs: [f32; 4],
    /// x: the veil's bound ([`SkyLook::veil_bound`]); y, z: the march's
    /// steps under 10 km and from over it ([`SkyLook::march_steps`]); w:
    /// the air's gain over the ground's, linear ([`SkyLook::air_ev`]).
    pub tuning: [f32; 4],
    /// xyz: the eye from the origin the renderer's positions are relative
    /// to: nothing for a film, whose positions are the eye's.
    pub eye: [f32; 4],
    /// xyz: the sky's light averaged over every facing, pre-exposed.
    pub ambient: [f32; 4],
    /// xyz: the white balance; w: the highlight knee.
    pub grade: [f32; 4],
    /// The planets, Mercury to Uranus: xyz towards each, ECEF; w its
    /// irradiance over the sun's — 0 for none.
    pub planets: [[f32; 4]; 6],
    /// Their colours, in units of the sun's (rgb).
    pub planet_colours: [[f32; 4]; 6],
    /// The sun's disc: x its true angular radius, y its solid angle, z its
    /// limb darkening's variance along any axis, in units of its radius
    /// squared ([`crate::disc::image_variance`], the green channel's) —
    /// all worked out in f64 here, never folded by a shader; w: nothing.
    pub sun_disc: [f32; 4],
    /// The sun's limb darkening ([`crate::LimbDarkening`]), lowered to
    /// `(1 − u (1 − μ)) μ^α` a channel: xyz `u`, w nothing; xyz `α`, w
    /// nothing; xyz the law's mean over the disc, w nothing.
    pub sun_limb: [f32; 4],
    pub sun_limb_power: [f32; 4],
    pub sun_limb_mean: [f32; 4],
    /// The medium's refraction for the frame's eye
    /// ([`crate::refraction::RefractionTable`]): its [`REFRACTION_SIZE`]
    /// values, radians, four a row, by apparent elevation from `lowest`,
    /// packed towards the horizon.
    pub refraction: [[f32; 4]; REFRACTION_SIZE / 4],
    /// x: the table's lowest apparent elevation, radians; y: its span to
    /// the zenith; z: 1 when any value is not nought; w: nothing.
    pub refraction_range: [f32; 4],
    /// The medium's refraction for every height the light reaches
    /// ([`crate::refraction::RefractionField`]): its lifts, radians, four
    /// a row, [`crate::refraction::FIELD_ELEVATIONS`] true elevations a
    /// height, from the ground up.
    pub refraction_field: [[f32; 4]; FIELD_SIZE / 4],
    /// x: the field's top, metres; y: its margin under each row's horizon,
    /// radians; z: 1 when any lift is not nought; w: nothing.
    pub refraction_field_range: [f32; 4],
    /// x: the sun's distance from the eye, y: the Moon's — metres, 0 for
    /// none — what orders the discs near to far; z: the share of the air's
    /// grade the veil over the ground takes ([`SkyLook::air_veil`]); w:
    /// the power of the veil's bound's release ([`SkyLook::veil_release`]).
    pub bodies: [f32; 4],
    /// The night lights' fine window, in radians: x its west edge's
    /// longitude, y its north edge's latitude, z and w the longitudes and
    /// latitudes it spans — z nought for none.
    pub night_window: [f32; 4],
    /// Where the night lights are in their texture: x and y the share of
    /// its width and height the whole Earth's coarse picture takes, at its
    /// top left; z and w the window's, under it.
    pub night_atlas: [f32; 4],
    /// How towns are drawn ([`crate::towns::TownLook::uniform`]).
    pub towns: crate::towns::TownUniform,
    /// A surface whose colour carries its light ([`crate::baked`]): x one
    /// over the luminance of the reference light on level ground and the
    /// picture's gain under it ([`crate::baked::reference_gain`]), y that
    /// light's direct share, z the contrast's pivot, w nothing.
    pub baked: [f32; 4],
    /// What its dataset states ([`crate::baked::BakedFilter`]): x the
    /// brightness and y its weight (1 stated, 0 the law's), z the contrast
    /// and w its weight.
    pub baked_stated: [f32; 4],
    /// The Moon's light on its disc ([`crate::moon_light::MoonDisc`]), in
    /// units of the disc's radius across the sky: x its centre along the
    /// way to the sun (`moon_disc.xyz`), y and z its variance along that way
    /// and across it; w: nothing.
    pub moon_light: [f32; 4],
    /// The Moon's surface ([`crate::moon_surface`]): the rows of the turn
    /// from the Earth's frame to the Moon's, w of the first 1 when the
    /// surface is laid on the disc (0: a uniform, smooth Moon), w of the
    /// second one over the near side's mean albedo; w of the third: nothing.
    pub moon_body: [[f32; 4]; 3],
    /// xyz: the Moon's colour against the sun's, at its luminance
    /// ([`crate::moon::moon_colour`]): its light, wherever it lights — its
    /// disc, the air, the ground, the lens — is `moon.w` times this; w:
    /// nothing.
    pub moon_colour: [f32; 4],
}

// Where the disc is drawn on the CPU too (`crate::disc`), and read from
// here as before.
pub use crate::disc::disc_solid_angle;

/// How many apparent elevations the uniform's refraction holds:
/// [`crate::refraction::TABLE_SIZE`].
pub const REFRACTION_SIZE: usize = crate::refraction::TABLE_SIZE;

/// How many lifts the uniform's refraction field holds.
pub const FIELD_SIZE: usize =
    crate::refraction::FIELD_HEIGHTS * crate::refraction::FIELD_ELEVATIONS;

impl AtmosphereUniform {
    /// `params` as the shaders read them, lit by `light`, from the frame's
    /// eye at `frame_eye` (ECEF), every light pre-exposed by `exposure` —
    /// so that the HDR picture holds a night in half floats — with the
    /// stars turned by `stars`, from the planet's axes to the catalogue's
    /// (J2000): the transpose of [`crate::stars::j2000_to_ecef`]. Stars are
    /// always drawn; whether they show is the air's and the camera's.
    ///
    /// The Moon's surface is laid on its disc where the target embeds it;
    /// [`Self::new_with`] takes the one a host holds.
    pub fn new(
        params: &AtmosphereParams,
        light: &SkyLight,
        frame_eye: DVec3,
        exposure: f32,
        stars: glam::DMat3,
        look: &SkyLook,
    ) -> Self {
        let data = SkyData::default();
        Self::new_with(params, light, frame_eye, exposure, stars, look, data.moon())
    }

    /// [`Self::new`] with the Moon's surface `surface` laid on its disc, or
    /// none: a uniform, smooth Moon, its light its law's all the same.
    pub fn new_with(
        params: &AtmosphereParams,
        light: &SkyLight,
        frame_eye: DVec3,
        exposure: f32,
        stars: glam::DMat3,
        look: &SkyLook,
        surface: Option<&HeldMoon>,
    ) -> Self {
        let i = &light.illumination;
        let sun = i.to_sun_ecef.as_vec3();
        let up = light.frame.up(frame_eye).as_vec3();
        let k = exposure;
        let sh = |n: usize| {
            [
                i.sky_sh[n][0] * k,
                i.sky_sh[n][1] * k,
                i.sky_sh[n][2] * k,
                0.0,
            ]
        };
        let rgb = |v: [f32; 3]| [v[0] * k, v[1] * k, v[2] * k, 0.0];
        let (moon, moon_disc, moon_shade, moon_light, moon_body) = match i.moon {
            Some(m) => {
                let to_moon = m.to_moon_ecef.normalize_or_zero();
                // Across the sky towards the sun, seen from the eye: the
                // phase's own axis on the disc, in the plane of the eye, the
                // Moon and the sun.
                let towards_eye = -to_moon;
                let side = (i.to_sun_ecef - towards_eye * i.to_sun_ecef.dot(towards_eye))
                    .try_normalize()
                    .unwrap_or_else(|| towards_eye.any_orthonormal_vector());
                let a = f64::from(m.phase_angle);
                let rho = f64::from(m.angular_radius);
                let distance = crate::moon::MOON_RADIUS / rho.sin().max(1e-9);
                let disc = crate::moon_light::MoonDisc::at(a, distance);
                // The surface laid on the disc: the sunlit law's mean with
                // it, which keeps the disc's light its law's. The earthshine
                // is the albedo's own over the near side's, as a full Moon's
                // light is: its share against the sunlit mean is the
                // smooth, uniform disc's.
                let (mean, moon_body) = match m.ecef_to_moon.zip(surface) {
                    Some((body, held)) => {
                        let near = held.near_side_mean;
                        let laid = held.surface.disc(a, to_moon, side, body, disc.mean, near);
                        let row = |k: usize, w: f64| {
                            let r = body.row(k).as_vec3();
                            [r.x, r.y, r.z, w as f32]
                        };
                        (
                            laid.lit_mean,
                            [
                                row(0, 1.0),
                                row(1, 1.0 / near),
                                row(2, f64::from(MOON_SURFACE_LEVELS - 1)),
                            ],
                        )
                    }
                    None => (disc.mean, [[0.0; 4]; 3]),
                };
                let t = to_moon.as_vec3();
                let side = side.as_vec3();
                (
                    [t.x, t.y, t.z, light.moon_strength as f32],
                    [side.x, side.y, side.z, m.angular_radius],
                    [
                        // A Moon a hair from new has no sunlit mean to
                        // speak of: kept off nought in f32, its sunlit
                        // share is nought all the same.
                        mean.max(1e-30) as f32,
                        (disc.earthshine / disc.mean) as f32,
                        disc_solid_angle(rho) as f32,
                        disc.alpha as f32,
                    ],
                    [
                        disc.centroid as f32,
                        disc.variance[0] as f32,
                        disc.variance[1] as f32,
                        0.0,
                    ],
                    moon_body,
                )
            }
            None => (
                [0.0; 4],
                [0.0; 4],
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 0.25, 0.25, 0.0],
                [[0.0; 4]; 3],
            ),
        };
        // The medium's refraction for the frame's eye, in f64, narrowed.
        let table =
            crate::refraction::RefractionTable::new(params, light.frame.height(frame_eye).max(0.0));
        let mut refraction = [[0.0f32; 4]; REFRACTION_SIZE / 4];
        for (i, v) in table.values.iter().enumerate() {
            refraction[i / 4][i % 4] = *v as f32;
        }
        let refraction_range = [
            table.lowest as f32,
            (std::f64::consts::FRAC_PI_2 - table.lowest) as f32,
            f32::from(u8::from(table.values.iter().any(|&v| v != 0.0))),
            0.0,
        ];
        // And for every height the light reaches: built once for the
        // medium, narrowed here.
        let field = crate::refraction::RefractionField::of(params);
        let mut refraction_field = [[0.0f32; 4]; FIELD_SIZE / 4];
        for (i, v) in field.lifts.iter().enumerate() {
            refraction_field[i / 4][i % 4] = *v as f32;
        }
        let refraction_field_range = [
            field.top as f32,
            crate::refraction::FIELD_MARGIN_DEG.to_radians() as f32,
            f32::from(u8::from(field.lifts.iter().any(|&v| v != 0.0))),
            0.0,
        ];
        let sun_limb = crate::LimbDarkening::sun();
        let (u, alpha) = sun_limb.lowered();
        let mean = sun_limb.mean();
        let four = |v: [f64; 3]| [v[0], v[1], v[2], 0.0];
        let (limb_u, limb_alpha, limb_mean) = (four(u), four(alpha), four(mean));
        let moon_distance = i.moon.map_or(0.0, |m| {
            crate::moon::MOON_RADIUS / f64::from(m.angular_radius).sin().max(1e-9)
        });
        let star_rows = stars.transpose();
        let row = |n: usize| {
            let c = star_rows.col(n).as_vec3();
            [c.x, c.y, c.z, 0.0]
        };
        let p = params;
        Self {
            centre: [0.0, 0.0, 0.0, light.frame.radius as f32],
            rayleigh: [
                p.rayleigh_scattering[0] as f32,
                p.rayleigh_scattering[1] as f32,
                p.rayleigh_scattering[2] as f32,
                (1.0 / p.rayleigh_scale_height) as f32,
            ],
            mie: [
                p.mie_scattering as f32,
                (p.mie_scattering + p.mie_absorption) as f32,
                (1.0 / p.mie_scale_height) as f32,
                p.mie_anisotropy as f32,
            ],
            ozone: [
                p.ozone_absorption[0] as f32,
                p.ozone_absorption[1] as f32,
                p.ozone_absorption[2] as f32,
                p.ozone_centre as f32,
            ],
            shape: [
                p.ozone_half_width as f32,
                p.thickness as f32,
                p.ground_albedo as f32,
                1.0,
            ],
            sun: [
                sun.x,
                sun.y,
                sun.z,
                light.frame.height(frame_eye).max(0.0) as f32,
            ],
            up: [up.x, up.y, up.z, 0.0],
            illuminance: rgb(light.illuminance),
            floor: rgb(light.floor),
            sh_x: sh(1),
            sh_y: sh(2),
            sh_z: sh(3),
            moon,
            moon_disc,
            moon_shade,
            ground: rgb(light.ground),
            added: rgb(light.added),
            least: rgb(light.least),
            // The sky's least: as much over the floor's sky as the ground's
            // least is over the floor's light — space and a night side seen
            // beside the day are dark, not black.
            least_sky: rgb(
                [0, 1, 2].map(|c| light.floor[c] * light.least[c] / light.added[c].max(1e-30))
            ),
            level_ref: rgb(light.level_reference),
            stars_x: row(0),
            stars_y: row(1),
            stars_z: row(2),
            earth: [0.0; 4],
            discs: [
                look.sun_scale.max(0.0),
                look.moon_scale.max(0.0),
                look.glare.max(0.0),
                look.air_saturation.max(0.0),
            ],
            tuning: [
                look.veil_bound,
                look.march_steps[0] as f32,
                look.march_steps[1] as f32,
                look.air_ev.exp2(),
            ],
            eye: [0.0; 4],
            ambient: sh(0),
            grade: {
                let w = look.white_balance_under(light);
                [w[0], w[1], w[2], look.highlight_knee]
            },
            planets: [[0.0; 4]; 6],
            planet_colours: [[0.0; 4]; 6],
            sun_disc: [
                crate::hillaire::SUN_ANGULAR_RADIUS as f32,
                disc_solid_angle(crate::hillaire::SUN_ANGULAR_RADIUS) as f32,
                crate::disc::image_variance(&sun_limb) as f32,
                0.0,
            ],
            sun_limb: limb_u.map(|v| v as f32),
            sun_limb_power: limb_alpha.map(|v| v as f32),
            sun_limb_mean: limb_mean.map(|v| v as f32),
            refraction,
            refraction_range,
            refraction_field,
            refraction_field_range,
            bodies: [
                crate::moon::ASTRONOMICAL_UNIT as f32,
                moon_distance as f32,
                look.air_veil.clamp(0.0, 1.0),
                look.veil_release.max(0.0),
            ],
            night_window: [0.0; 4],
            night_atlas: [1.0, 1.0, 0.0, 0.0],
            towns: look.towns.uniform(),
            baked: {
                let (y, share) =
                    crate::baked::reference(look.calibration.sun, look.calibration.sky);
                let shown = crate::baked::reference_gain(
                    look.exposure_ev,
                    look.calibration.camera.shown_ev(0.0),
                    look.white_balance,
                );
                [
                    (1.0 / (y * shown)) as f32,
                    share as f32,
                    crate::baked::MIDDLE_GREY as f32,
                    0.0,
                ]
            },
            baked_stated: [1.0, 0.0, 1.0, 0.0],
            moon_light,
            moon_body,
            moon_colour: {
                let c = crate::moon::moon_colour();
                [c[0] as f32, c[1] as f32, c[2] as f32, 0.0]
            },
        }
    }

    /// With a surface whose colour carries its light shown as its dataset
    /// states ([`crate::baked::BakedFilter`]): each number it gives taken
    /// as it is, the law's for the others.
    pub fn with_baked(mut self, stated: &crate::baked::BakedFilter) -> Self {
        if let Some(pivot) = stated.pivot {
            self.baked[2] = pivot.max(1e-6);
        }
        self.baked_stated = [
            stated.brightness.unwrap_or(1.0),
            f32::from(u8::from(stated.brightness.is_some())),
            stated.contrast.unwrap_or(1.0),
            f32::from(u8::from(stated.contrast.is_some())),
        ];
        self
    }

    /// With the planets `lights` ([`crate::planets::lights_at`]): drawn as
    /// the stars are, points of light through the air.
    pub fn with_planets(mut self, lights: &[([f32; 4], [f32; 4]); 6]) -> Self {
        for (i, (at, colour)) in lights.iter().enumerate() {
            self.planets[i] = *at;
            self.planet_colours[i] = *colour;
        }
        self
    }

    /// For the picture whose eye is at `eye` (ECEF): the sphere's centre
    /// from it, the subtraction in f64.
    pub fn seen_from(mut self, light: &SkyLight, eye: DVec3) -> Self {
        let centre = (light.frame.centre - eye).as_vec3();
        self.centre = [centre.x, centre.y, centre.z, self.centre[3]];
        let earth = (-eye).as_vec3();
        self.earth = [earth.x, earth.y, earth.z, self.earth[3]];
        self
    }

    /// With the renderer's positions relative to an origin `eye_from_origin`
    /// short of the eye (narrowed after an f64 subtraction): a viewer's
    /// tiles are rebased onto an origin of their own, a film's onto the eye.
    pub fn with_eye_from_origin(mut self, eye_from_origin: glam::Vec3) -> Self {
        self.eye = eye_from_origin.extend(0.0).to_array();
        self
    }
}

/// How the sky-view tables are made: in compute, or drawn by a render
/// pass for a device that has no compute (WebGL2). The same texel sums
/// either way (`sky_view_texel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkyViewPass {
    Compute,
    Render,
}

/// The tables on the GPU, the uniform, and the pass that makes the sky-view.
pub struct AtmosphereGpu {
    pub uniform: wgpu::Buffer,
    pub transmittance: wgpu::Texture,
    pub multi_scattering: wgpu::Texture,
    pub irradiance: wgpu::Texture,
    pub sky_view: wgpu::Texture,
    pub moon_view: wgpu::Texture,
    /// The aerial table ([`AERIAL_TABLE_SIZE`]): the air between the eye
    /// and the ground over the frame's frustum, for a renderer that reads
    /// it rather than marching every pixel.
    pub aerial: wgpu::Texture,
    /// The atmosphere the tables hold, and a clear day's — the reference
    /// every light is calibrated against.
    pub model: Option<LutAtmosphere>,
    pub reference: Option<LutAtmosphere>,
    /// The frame's light, and its uniform before it is placed for an eye.
    pub light: Option<SkyLight>,
    pub frame_uniform: AtmosphereUniform,
    /// Whether the sky-view table is to be made again before the next
    /// picture is drawn.
    pub sky_view_stale: bool,
    /// Whether the aerial table is to be made again before the next
    /// picture is drawn.
    pub aerial_stale: bool,
    /// Everything bound, against the layout [`Self::new`] was given.
    pub bind: wgpu::BindGroup,
    /// What [`Self::bind`] binds, to bind it again when the night lights
    /// change.
    views: Views,
    /// The layout [`Self::bind`] is laid out by.
    layout: wgpu::BindGroupLayout,
    /// The night lights: city light, a luminance on a geographic grid.
    pub night_lights: wgpu::Texture,
    /// The star catalogue's table ([`crate::stars::StarTable`]), and
    /// whether it is uploaded yet.
    pub stars: wgpu::Texture,
    stars_held: bool,
    /// The Moon's surface ([`MOON_SURFACE_FORMAT`]), and whether it is
    /// uploaded yet.
    pub moon_surface: wgpu::Texture,
    moon_surface_held: bool,
    maker: TableMaker,
    aerial_maker: TableMaker,
    /// Where the sky's data is held: what is not there yet is not drawn.
    data: SkyData,
}

/// How a table made every frame is made: its pipeline, in compute or
/// drawn, and what it binds.
enum TableMaker {
    Compute {
        bind: wgpu::BindGroup,
        pipeline: wgpu::ComputePipeline,
    },
    Render {
        bind: wgpu::BindGroup,
        pipeline: wgpu::RenderPipeline,
    },
}

/// The Moon's surface on the GPU ([`crate::moon_surface`]): its albedo
/// and its height in half floats, filterable on every device, in as many
/// mip levels as halve the table evenly — the last one a texel of 4°, finer
/// than a whole Moon drawn a dozen pixels wide asks for.
pub const MOON_SURFACE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
pub const MOON_SURFACE_LEVELS: u32 = 5;

/// 32-bit floats: a night's light is ten orders of magnitude under a
/// day's, under what half floats hold. Read by hand (`lut_cell`): not
/// filterable everywhere.
pub const LUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

/// The declarations `hillaire.wgsl` asks of the module that includes it, at
/// `group`, with the sky-view table beside them.
pub fn declarations(group: u32) -> String {
    crate::hillaire::wgsl_bindings(group)
}

/// The layout of [`AtmosphereGpu::bind_group`], seen by `visibility`:
/// every binding of [`declarations`], or — without `sky_view` — the
/// ground's: all but the two sky-view tables and the stars, which only the
/// sky reads, and the multiple-scattering table, which only a march reads
/// — the ground reads its air from the aerial table. Textures fewer against
/// a stage's limit, for a pass that has the ground's imagery to bind beside
/// them.
pub fn layout(
    device: &wgpu::Device,
    visibility: wgpu::ShaderStages,
    sky_view: bool,
) -> wgpu::BindGroupLayout {
    let lut = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let filtered = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let mut entries = vec![
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        },
        lut(1),
        wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
        lut(5),
        filtered(7),
        filtered(9),
    ];
    if sky_view {
        entries.extend([lut(2), lut(3), lut(6), lut(8), filtered(10)]);
        entries.sort_by_key(|e| e.binding);
    }
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("atmosphere"),
        entries: &entries,
    })
}

/// How many textures [`layout`] binds to a stage without the sky-view
/// tables — the transmittance, the irradiance, the night lights and the
/// aerial table: what a pass drawing the ground has fewer of for its
/// imagery.
pub const GROUND_TEXTURES: u32 = 4;

impl AtmosphereGpu {
    /// The tables, empty, and the off uniform: until a look asks for an
    /// atmosphere, nothing reads them. [`Self::bind`] is laid out by
    /// `layout` ([`layout`] with the sky-view); the sky-view is made by
    /// `pass`.
    pub fn new(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, pass: SkyViewPass) -> Self {
        let texture = |label, [w, h]: [usize; 2], usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w as u32,
                    height: h as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: LUT_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
                view_formats: &[],
            })
        };
        use wgpu::TextureUsages as U;
        let made = match pass {
            SkyViewPass::Compute => U::STORAGE_BINDING | U::COPY_SRC,
            SkyViewPass::Render => U::RENDER_ATTACHMENT | U::COPY_SRC,
        };
        let transmittance = texture("atmosphere transmittance", TRANSMITTANCE_SIZE, U::COPY_DST);
        let multi_scattering = texture(
            "atmosphere multiple scattering",
            MULTI_SCATTERING_SIZE,
            U::COPY_DST,
        );
        let irradiance = texture("atmosphere irradiance", IRRADIANCE_SIZE, U::COPY_DST);
        let sky_view = texture("atmosphere sky view", SKY_VIEW_SIZE, made);
        let moon_view = texture("atmosphere moon view", SKY_VIEW_SIZE, made);
        let aerial = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atmosphere aerial table"),
            size: wgpu::Extent3d {
                width: aerial_texture_size()[0],
                height: aerial_texture_size()[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: AERIAL_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | made,
            view_formats: &[],
        });
        // Sized from the build, ahead of the data: a texture of noughts
        // until it arrives, which is a sky without a star.
        let stars = texture(
            "atmosphere stars",
            STARS_SIZE.map(|n| n as usize),
            U::COPY_DST,
        );
        let moon_surface = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atmosphere moon surface"),
            size: wgpu::Extent3d {
                width: MOON_SIZE[0],
                height: MOON_SIZE[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: MOON_SURFACE_LEVELS,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MOON_SURFACE_FORMAT,
            usage: U::TEXTURE_BINDING | U::COPY_DST,
            view_formats: &[],
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("atmosphere"),
            size: std::mem::size_of::<AtmosphereUniform>() as u64,
            // Copied from, for a test that reads back what a frame drew with.
            usage: wgpu::BufferUsages::UNIFORM
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atmosphere"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (tv, mv, sv, iv, nv, av) = (
            view(&transmittance),
            view(&multi_scattering),
            view(&sky_view),
            view(&irradiance),
            view(&moon_view),
            view(&aerial),
        );
        let night_lights = night_texture(device, 1, 1);
        let views = Views {
            transmittance: tv.clone(),
            multi_scattering: mv.clone(),
            sky_view: sv.clone(),
            irradiance: iv.clone(),
            moon_view: nv.clone(),
            night_lights: night_lights.create_view(&Default::default()),
            stars: view(&stars),
            moon_surface: view(&moon_surface),
            aerial: av.clone(),
            sampler: sampler.clone(),
        };
        let bind = views.bind(device, layout, &uniform, true);
        let tables = |binding_out: &str| {
            format!(
                "@group(0) @binding(0) var<uniform> atmosphere: Atmosphere;\n\
                 @group(0) @binding(1) var transmittance_lut: texture_2d<f32>;\n\
                 @group(0) @binding(2) var multi_scattering_lut: texture_2d<f32>;\n\
                 {binding_out}\
                 @group(0) @binding(6) var irradiance_lut: texture_2d<f32>;\n\
                 @group(0) @binding(7) var night_lights_lut: texture_2d<f32>;\n\
                 @group(0) @binding(8) var lut_sampler: sampler;\n\
                 @group(0) @binding(9) var star_table: texture_2d<f32>;\n\
                 {}\n{}",
                crate::hillaire::WGSL,
                SKY_VIEW_WGSL,
            )
        };
        fn entry(binding: u32, v: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::TextureView(v),
            }
        }
        let maker = match pass {
            SkyViewPass::Compute => {
                let source = format!(
                    "{}\n{}",
                    tables(
                        "@group(0) @binding(4) var sky_view_out: texture_storage_2d<rgba32float, write>;\n\
                         @group(0) @binding(5) var moon_view_out: texture_storage_2d<rgba32float, write>;\n"
                    ),
                    SKY_VIEW_COMPUTE_WGSL
                );
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("atmosphere sky view"),
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                });
                let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("atmosphere sky view"),
                    layout: None,
                    module: &module,
                    entry_point: Some("sky_view"),
                    compilation_options: Default::default(),
                    cache: None,
                });
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("atmosphere sky view"),
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: uniform.as_entire_binding(),
                        },
                        entry(1, &tv),
                        entry(2, &mv),
                        entry(4, &sv),
                        entry(5, &nv),
                    ],
                });
                TableMaker::Compute { bind, pipeline }
            }
            SkyViewPass::Render => {
                let source = format!("{}\n{}", tables(""), SKY_VIEW_RENDER_WGSL);
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("atmosphere sky view"),
                    source: wgpu::ShaderSource::Wgsl(source.into()),
                });
                let target = Some(wgpu::ColorTargetState {
                    format: LUT_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                });
                let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("atmosphere sky view"),
                    layout: None,
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some("sky_view_vertex"),
                        compilation_options: Default::default(),
                        buffers: &[],
                    },
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some("sky_view_fragment"),
                        compilation_options: Default::default(),
                        targets: &[target.clone(), target],
                    }),
                    multiview_mask: None,
                    cache: None,
                });
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("atmosphere sky view"),
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: uniform.as_entire_binding(),
                        },
                        entry(1, &tv),
                        entry(2, &mv),
                    ],
                });
                TableMaker::Render { bind, pipeline }
            }
        };
        let aerial_maker = aerial_maker(device, pass, &uniform, &tv, &mv, &av);
        Self {
            uniform,
            transmittance,
            multi_scattering,
            irradiance,
            sky_view,
            moon_view,
            aerial,
            model: None,
            reference: None,
            light: None,
            frame_uniform: AtmosphereUniform::zeroed_off(),
            sky_view_stale: false,
            aerial_stale: false,
            bind,
            views,
            layout: layout.clone(),
            night_lights,
            stars,
            stars_held: false,
            moon_surface,
            moon_surface_held: false,
            maker,
            aerial_maker,
            data: SkyData::default(),
        }
    }

    /// Where the sky's data is held ([`crate::data`]).
    pub fn data(&self) -> &SkyData {
        &self.data
    }

    /// Reads the sky's data from `data` from the next [`Self::hold_with`]
    /// on: the store a host keeps, to fill it once for every renderer.
    pub fn set_data(&mut self, data: SkyData) {
        self.data = data;
        self.stars_held = false;
        self.moon_surface_held = false;
    }

    /// The Moon's surface, once its texture is uploaded: what a uniform may
    /// lay on the disc. Until then the disc is smooth — never one laid from
    /// a texture still empty, which would be a black Moon.
    pub fn moon_laid(&self) -> Option<&HeldMoon> {
        self.data.moon().filter(|_| self.moon_surface_held)
    }

    /// The tables and the uniform bound against `layout` ([`layout`] with
    /// the sky-view or without it, as `sky_view` says).
    pub fn bind_group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sky_view: bool,
    ) -> wgpu::BindGroup {
        self.views.bind(device, layout, &self.uniform, sky_view)
    }

    /// The tables of `params`, built and uploaded unless they are already
    /// the ones held. `make` builds a model's tables: [`LutAtmosphere::new`]
    /// for a film, which can wait; [`LutAtmosphere::of`] for a viewer,
    /// which reads a clear day's instead.
    pub fn hold_with(
        &mut self,
        queue: &wgpu::Queue,
        params: AtmosphereParams,
        make: impl Fn(AtmosphereParams) -> LutAtmosphere,
    ) {
        if let Some(table) = self.data.stars().filter(|_| !self.stars_held) {
            queue.write_texture(
                self.stars.as_image_copy(),
                bytemuck::cast_slice(&table.texels),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(table.width * 16),
                    rows_per_image: Some(table.height),
                },
                self.stars.size(),
            );
            self.stars_held = true;
        }
        if let Some(held) = self.data.moon().filter(|_| !self.moon_surface_held) {
            let levels = held.surface.texture_levels(MOON_SURFACE_LEVELS);
            for (level, (w, h, texels)) in levels.iter().enumerate() {
                let halves: Vec<u16> = texels
                    .iter()
                    .flat_map(|t| t.map(|v| half::f16::from_f32(v).to_bits()))
                    .collect();
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.moon_surface,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    bytemuck::cast_slice(&halves),
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(*h),
                    },
                    wgpu::Extent3d {
                        width: *w,
                        height: *h,
                        depth_or_array_layers: 1,
                    },
                );
            }
            self.moon_surface_held = true;
        }
        if self.reference.is_none() {
            self.reference = Some(make(AtmosphereParams::default()));
        }
        if self.model.as_ref().map(|m| *m.params()) == Some(params) {
            return;
        }
        let model = if params == AtmosphereParams::default() {
            self.reference.clone().expect("made above")
        } else {
            make(params)
        };
        upload(
            queue,
            &self.transmittance,
            TRANSMITTANCE_SIZE,
            model.transmittance_table(),
        );
        upload(
            queue,
            &self.multi_scattering,
            MULTI_SCATTERING_SIZE,
            model.multi_scattering_table(),
        );
        upload(
            queue,
            &self.irradiance,
            IRRADIANCE_SIZE,
            model.irradiance_table(),
        );
        self.model = Some(model);
    }

    /// [`Self::hold_with`] the tables computed.
    pub fn hold(&mut self, queue: &wgpu::Queue, params: AtmosphereParams) {
        self.hold_with(queue, params, LutAtmosphere::new);
    }

    /// Makes the sky-view table of the frame's uniform, if it is stale.
    pub fn record_sky_view(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if !self.sky_view_stale {
            return;
        }
        self.sky_view_stale = false;
        match &self.maker {
            TableMaker::Compute { bind, pipeline } => {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("atmosphere sky view"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.dispatch_workgroups(
                    (SKY_VIEW_SIZE[0] as u32).div_ceil(8),
                    (SKY_VIEW_SIZE[1] as u32).div_ceil(8),
                    1,
                );
            }
            TableMaker::Render { bind, pipeline } => {
                let target = |view| {
                    Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })
                };
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("atmosphere sky view"),
                    color_attachments: &[
                        target(&self.views.sky_view),
                        target(&self.views.moon_view),
                    ],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
    }
}

impl AtmosphereGpu {
    /// Makes the aerial table from the frame's eye, if it is stale: after
    /// the frame's light is in the uniform, for its veil is pre-exposed.
    pub fn record_aerial(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if !self.aerial_stale {
            return;
        }
        self.aerial_stale = false;
        let [w, h] = aerial_texture_size();
        match &self.aerial_maker {
            TableMaker::Compute { bind, pipeline } => {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("atmosphere aerial table"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), (h / 2).div_ceil(8), 1);
            }
            TableMaker::Render { bind, pipeline } => {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("atmosphere aerial table"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.views.aerial,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
    }
}

/// The module that makes the aerial table in `pass`: what a node's march
/// reads bound — the uniform, the transmittance and multiple-scattering
/// tables at 0, 1 and 2 — the rest of what `hillaire.wgsl` asks declared,
/// and in compute the table written at 5. Public for a test, or a
/// translator, to ask for exactly what is compiled.
pub fn aerial_table_source(pass: SkyViewPass) -> String {
    let (out, entry) = match pass {
        SkyViewPass::Compute => (
            "@group(0) @binding(5) var aerial_out: texture_storage_2d<rgba16float, write>;\n",
            AERIAL_TABLE_COMPUTE_WGSL,
        ),
        SkyViewPass::Render => ("", AERIAL_TABLE_RENDER_WGSL),
    };
    format!(
        "@group(0) @binding(0) var<uniform> atmosphere: Atmosphere;\n\
         @group(0) @binding(1) var transmittance_lut: texture_2d<f32>;\n\
         @group(0) @binding(2) var multi_scattering_lut: texture_2d<f32>;\n\
         @group(0) @binding(3) var aerial_lut: texture_2d<f32>;\n\
         @group(0) @binding(4) var lut_sampler: sampler;\n\
         {out}\
         @group(0) @binding(6) var irradiance_lut: texture_2d<f32>;\n\
         @group(0) @binding(7) var night_lights_lut: texture_2d<f32>;\n\
         @group(0) @binding(8) var star_table: texture_2d<f32>;\n\
         {}\n{}\n{entry}",
        crate::hillaire::WGSL,
        aerial_wgsl(),
    )
}

/// The pass that makes the aerial table: in compute, or drawn.
fn aerial_maker(
    device: &wgpu::Device,
    pass: SkyViewPass,
    uniform: &wgpu::Buffer,
    transmittance: &wgpu::TextureView,
    multi_scattering: &wgpu::TextureView,
    aerial: &wgpu::TextureView,
) -> TableMaker {
    let tables = |layout: &wgpu::BindGroupLayout, extra: Option<wgpu::BindGroupEntry<'_>>| {
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(transmittance),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(multi_scattering),
            },
        ];
        entries.extend(extra);
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("atmosphere aerial table"),
            layout,
            entries: &entries,
        })
    };
    match pass {
        SkyViewPass::Compute => {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("atmosphere aerial table"),
                source: wgpu::ShaderSource::Wgsl(aerial_table_source(pass).into()),
            });
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("atmosphere aerial table"),
                layout: None,
                module: &module,
                entry_point: Some("aerial_table"),
                compilation_options: Default::default(),
                cache: None,
            });
            let bind = tables(
                &pipeline.get_bind_group_layout(0),
                Some(wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(aerial),
                }),
            );
            TableMaker::Compute { bind, pipeline }
        }
        SkyViewPass::Render => {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("atmosphere aerial table"),
                source: wgpu::ShaderSource::Wgsl(aerial_table_source(pass).into()),
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("atmosphere aerial table"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("aerial_vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("aerial_fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: AERIAL_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
            let bind = tables(&pipeline.get_bind_group_layout(0), None);
            TableMaker::Render { bind, pipeline }
        }
    }
}

/// What the atmosphere's bind groups hold.
struct Views {
    transmittance: wgpu::TextureView,
    multi_scattering: wgpu::TextureView,
    sky_view: wgpu::TextureView,
    irradiance: wgpu::TextureView,
    moon_view: wgpu::TextureView,
    night_lights: wgpu::TextureView,
    stars: wgpu::TextureView,
    moon_surface: wgpu::TextureView,
    aerial: wgpu::TextureView,
    sampler: wgpu::Sampler,
}

impl Views {
    fn bind(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        uniform: &wgpu::Buffer,
        sky_view: bool,
    ) -> wgpu::BindGroup {
        fn view(binding: u32, v: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::TextureView(v),
            }
        }
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            view(1, &self.transmittance),
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(&self.sampler),
            },
            view(5, &self.irradiance),
            view(7, &self.night_lights),
            view(9, &self.aerial),
        ];
        if sky_view {
            entries.push(view(2, &self.multi_scattering));
            entries.push(view(3, &self.sky_view));
            entries.push(view(6, &self.moon_view));
            entries.push(view(8, &self.stars));
            entries.push(view(10, &self.moon_surface));
            entries.sort_by_key(|e| e.binding);
        }
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("atmosphere"),
            layout,
            entries: &entries,
        })
    }
}

/// A night-lights texture of `width` by `height`, one luminance a texel.
fn night_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("atmosphere night lights"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

impl AtmosphereGpu {
    /// The night lights: `luma`, `width` by `height`, one byte a texel —
    /// the city light of the whole Earth on a geographic grid, row 0 the
    /// north pole, column 0 the antimeridian, and under it the window of a
    /// finer level, where [`AtmosphereUniform::night_window`] and
    /// [`AtmosphereUniform::night_atlas`] say.
    pub fn set_night_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        luma: &[u8],
    ) {
        let texture = night_texture(device, width, height);
        queue.write_texture(
            texture.as_image_copy(),
            luma,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.views.night_lights = texture.create_view(&Default::default());
        self.bind = self.views.bind(device, &self.layout, &self.uniform, true);
        self.night_lights = texture;
    }
}

impl AtmosphereUniform {
    /// No atmosphere: `shape.w` zero, which every shader reads as none.
    pub fn zeroed_off() -> Self {
        bytemuck::Zeroable::zeroed()
    }
}

fn upload(queue: &wgpu::Queue, texture: &wgpu::Texture, [w, h]: [usize; 2], table: &[[f64; 3]]) {
    let texels: Vec<f32> = table
        .iter()
        .flat_map(|t| [t[0], t[1], t[2], 1.0].map(|v| v as f32))
        .collect();
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(&texels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w as u32 * 16),
            rows_per_image: Some(h as u32),
        },
        wgpu::Extent3d {
            width: w as u32,
            height: h as u32,
            depth_or_array_layers: 1,
        },
    );
}
