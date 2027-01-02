// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The physical atmosphere in the interactive renderer: the sky past the
//! ground and the air between the eye and it, lit by the sun and the Moon
//! of a stated instant.
//!
//! The model and the code that draws it are `tuile_atmosphere`'s — its
//! tables, its sky-view pass, its uniform, and `sky_seen`/`ground_seen` in
//! WGSL — the very ones a film renders with. What is this renderer's own is
//! how a frame is lit: every frame, from that frame alone.
//!
//! - **the sun and the Moon** are one direction each at the instant (ECEF),
//!   from their ephemerides. Every ground fragment and every line of sight
//!   is lit by them where it is, so one frame holds a day side and a night
//!   side, a terminator, a midnight sun near the pole;
//! - **the frame's light** — the exposure, the white balance, the sky's
//!   harmonic, all metered over what the camera sees — is made on the GPU
//!   every frame ([`tuile_atmosphere::frame_light`]), as a continuous
//!   function of the frame's eye, view, ground, sun and Moon: no threshold
//!   to cross, no interval to wait, nothing kept from the frame before;
//! - **the sky-view tables** (Hillaire's per-eye table) are made on the
//!   GPU every frame, from the frame's own eye;
//! - **the aerial table** — the air between the eye and the ground along
//!   every line of sight, which every ground fragment reads where it used
//!   to march its own — is made on the GPU every frame after the light,
//!   from the frame's own eye;
//! - a frame whose inputs are the last frame's to the bit — a still camera
//!   under a still clock — is the last frame's light and tables: nothing is
//!   worked out again, and the picture is the same picture. Any change at
//!   all, however small, works everything out again: there is no threshold
//!   to cross;
//! - the tables of the air itself are a clear day's, read rather than
//!   computed;
//! - those tables, the stars and the Moon's surface are the sky's data
//!   ([`tuile_atmosphere::data`]): embedded on native targets, retrieved on
//!   wasm. Nothing waits for them: without the tables there is no air, and
//!   the ground is drawn as without an atmosphere.
//!
//! The CPU writes the frame's geometry — the air's sphere placed from its
//! eye, the sun, the Moon, the stars turned to its instant — and the GPU
//! the light over it: nothing is read back.

use glam::DMat3;
use glam::{DMat4, DVec3, Mat4};
use tuile_atmosphere::data::SkyAsset;
use tuile_atmosphere::frame_light::{FrameLightInputs, FrameLightPass};
use tuile_atmosphere::gpu::{AtmosphereGpu, AtmosphereUniform, SkyViewPass};
use tuile_atmosphere::hillaire::{metering, Moment};
use tuile_atmosphere::{
    AtmosphereFrame, AtmosphereParams, LutAtmosphere, Moon, Moonlight, SkyLook, Sun,
};
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};

/// Where the lights of one frame are: towards the sun and the Moon from
/// the planet, and the stars' turn — whichever [`Lights`] put them there.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Bodies {
    /// Unit vector towards the sun, in the planet's frame (ECEF).
    pub to_sun: DVec3,
    /// The Moon, if there is one: where, its phase, its size.
    pub moon: Option<Moonlight>,
    /// The turn from the star catalogue's axes (J2000) to the planet's.
    /// Stars are always drawn: the air and the camera decide whether they
    /// show.
    pub stars: DMat3,
    /// The planets, Mercury to Uranus, as the sky draws them
    /// ([`tuile_atmosphere::planets::lights_at`]): towards each (ECEF) and
    /// its irradiance over the sun's, and its colour.
    pub planets: [([f32; 4], [f32; 4]); 6],
}

impl Bodies {
    /// The real sun, Moon and stars at `instant` (Unix seconds UTC), the
    /// Moon as seen from `eye` (ECEF): `illumination.rs`'s ephemerides.
    pub fn ephemeris(instant: f64, eye: DVec3) -> Self {
        Self {
            to_sun: Sun::at_unix_seconds(instant).direction_ecef,
            moon: Moon::seen_from(instant, ecef_to_geodetic(eye)).map(|m| Moonlight::of(&m)),
            stars: tuile_atmosphere::stars::j2000_to_ecef(instant),
            planets: tuile_atmosphere::planets::lights_at(instant),
        }
    }

    /// A sun along `to_sun` and a Moon along `to_moon`, as a host sets
    /// them: the Moon at the mean distance, in the phase the two directions
    /// make; the stars as they stood at J2000 — a stated sky has no instant
    /// to turn them by, and its stars are there all the same.
    pub fn fixed(to_sun: DVec3, to_moon: Option<DVec3>) -> Self {
        let to_sun = to_sun.normalize_or(DVec3::Z);
        Self {
            to_sun,
            moon: to_moon.map(|m| {
                let m = m.normalize_or(DVec3::X);
                Moonlight {
                    to_moon_ecef: m,
                    // At the Moon, between the sun and the eye: the sun is
                    // as far as to be along `to_sun` from either.
                    phase_angle: (std::f64::consts::PI - m.angle_between(to_sun)) as f32,
                    angular_radius: (tuile_atmosphere::moon::MOON_RADIUS
                        / tuile_atmosphere::moon::MOON_MEAN_DISTANCE)
                        .asin() as f32,
                    moon_rgb: [0.0; 3],
                    ecef_to_moon: Some(tuile_atmosphere::moon::facing(
                        m,
                        tuile_atmosphere::stars::J2000_UNIX,
                    )),
                }
            }),
            stars: tuile_atmosphere::stars::j2000_to_ecef(tuile_atmosphere::stars::J2000_UNIX),
            planets: tuile_atmosphere::planets::lights_at(tuile_atmosphere::stars::J2000_UNIX),
        }
    }
}

/// Where a scene's sun comes from: a host's choice, a value and not a
/// switch. The light on every point, the terminator, the sky — everything
/// downstream is the same for all three.
///
/// Open to more sources (several suns, other bodies): a host matching on it
/// keeps a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Lights {
    /// The real sun, Moon and stars at the clock's instant, read as Unix
    /// seconds UTC: the Earth as it is ([`Bodies::ephemeris`]).
    Ephemeris {
        /// Whether the Moon is drawn and lights the night.
        moon: bool,
    },
    /// A world of its own: a sun going round in `day_length` seconds of the
    /// clock, its declination swinging by `axial_tilt` radians over
    /// `year_length` seconds (no seasons without one), `phase` the share of
    /// a day past local noon at the prime meridian at the clock's zero. No
    /// Moon; the stars turn with the day.
    Orbit {
        day_length: f64,
        year_length: Option<f64>,
        axial_tilt: f64,
        phase: f64,
    },
    /// The directions as the host sets them (ECEF), changed by the host
    /// when it likes: a frozen golden hour, a scripted scene.
    Fixed {
        to_sun: DVec3,
        to_moon: Option<DVec3>,
    },
}

impl Default for Lights {
    fn default() -> Self {
        Self::Ephemeris { moon: true }
    }
}

impl Lights {
    /// The real sun and Moon ([`Self::Ephemeris`]).
    pub fn ephemeris() -> Self {
        Self::Ephemeris { moon: true }
    }

    /// A world's own sun going round once in `day_length` seconds of the
    /// clock, no seasons ([`Self::Orbit`]); [`Self::with_seasons`] adds them.
    pub fn orbit(day_length: f64) -> Self {
        Self::Orbit {
            day_length,
            year_length: None,
            axial_tilt: 0.0,
            phase: 0.0,
        }
    }

    /// An orbit with seasons: a year of `year_length` seconds, an axis
    /// tilted by `axial_tilt` radians. Nothing on another source.
    pub fn with_seasons(self, year_length: f64, axial_tilt: f64) -> Self {
        match self {
            Self::Orbit {
                day_length, phase, ..
            } => Self::Orbit {
                day_length,
                year_length: Some(year_length),
                axial_tilt,
                phase,
            },
            other => other,
        }
    }

    /// The directions a host sets ([`Self::Fixed`]).
    pub fn fixed(to_sun: DVec3, to_moon: Option<DVec3>) -> Self {
        Self::Fixed { to_sun, to_moon }
    }

    /// Where the lights are at the clock's `instant`, seen from `eye`.
    pub fn at(&self, instant: f64, eye: DVec3) -> Bodies {
        match *self {
            Self::Ephemeris { moon } => {
                let b = Bodies::ephemeris(instant, eye);
                Bodies {
                    moon: b.moon.filter(|_| moon),
                    ..b
                }
            }
            Self::Orbit {
                day_length,
                year_length,
                axial_tilt,
                phase,
            } => {
                let tau = std::f64::consts::TAU;
                let day = instant / day_length.abs().max(1e-3) + phase;
                // The sun over the meridian `−day` turns west of the prime
                // one: the planet turns east, as the Earth does.
                let lon = -tau * day;
                let declination = match year_length {
                    Some(year) => axial_tilt * (tau * instant / year.abs().max(1e-3)).sin(),
                    None => 0.0,
                };
                let to_sun = DVec3::new(
                    declination.cos() * lon.cos(),
                    declination.cos() * lon.sin(),
                    declination.sin(),
                );
                Bodies {
                    to_sun,
                    moon: None,
                    stars: DMat3::from_rotation_z(-lon),
                    // The planets of J2000, turning with the stars: a
                    // world of its own has no date to move them by.
                    planets: tuile_atmosphere::planets::lights_turned(
                        tuile_atmosphere::stars::J2000_UNIX,
                        DMat3::from_rotation_z(-lon),
                    ),
                }
            }
            Self::Fixed { to_sun, to_moon } => Bodies::fixed(to_sun, to_moon),
        }
    }
}

/// What the sky of one frame is drawn for: where its lights are, what the
/// camera sees, and the wall's time — the one clock its budget is kept by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyFrame {
    pub bodies: Bodies,
    pub view: SkyView,
    /// The wall's present, seconds (any origin): how often the light is
    /// worked out again is measured on it, and nothing else reads a clock.
    pub wall: f64,
}

/// Where the camera is and what it sees, for the sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyView {
    /// The eye, ECEF metres.
    pub eye: DVec3,
    /// The origin tiles were rebased onto ([`crate::ContentPump::render_origin`]).
    pub render_origin: DVec3,
    /// Unit vectors, ECEF: where the camera looks, and its up.
    pub forward: DVec3,
    pub up: DVec3,
    /// The vertical field of view, radians, and width over height.
    pub fov_y: f64,
    pub aspect: f64,
    /// The picture's height in pixels: how large a star's image is.
    pub height_px: u32,
    /// The ground's height under the eye, metres over the ellipsoid, as far
    /// as it is known: where the light is worked out and what the meter
    /// meets.
    pub ground_height: f64,
}

impl SkyView {
    /// This view under the real sky of `instant` (Unix seconds UTC), at
    /// the wall's `wall`.
    pub fn at(self, instant: f64, wall: f64) -> SkyFrame {
        SkyFrame {
            bodies: Bodies::ephemeris(instant, self.eye),
            view: self,
            wall,
        }
    }
}

/// How a host wants the physical atmosphere, before it runs: on or off,
/// where its lights come from, what the air is made of, how it is drawn,
/// and its clock.
///
/// Off by default: a scene that is not a planet has no air, and its ground
/// keeps [`crate::ViewUniform::atmosphere`]'s closed-form haze, past it the
/// clear colour. A globe asks for it — the viewer does, from its flags.
///
/// The body is the terrain's: the air is laid on the sphere osculating its
/// ellipsoid under the eye, and the tables are laid out for an Earth-sized
/// planet — a planet of another radius is not offered.
///
/// Open to more (media, rings, several suns): built from
/// [`Self::default`], [`Self::earth`] or [`Self::tuned`] and the `with_*`
/// methods.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[non_exhaustive]
pub struct AtmosphereConfig {
    pub enabled: bool,
    pub lights: Lights,
    /// The air: its molecules (Rayleigh), aerosols (Mie), ozone, their
    /// scale heights, its thickness and the ground's albedo
    /// ([`AtmosphereParams::default`] a clear day; see its presets).
    pub params: AtmosphereParams,
    /// How it is drawn: the calibration of its light against the imagery,
    /// the exposure, the white balance, the highlights, the discs' sizes and
    /// glare, the march. A film's default look by default.
    pub look: SkyLook,
    /// The scene's clock: start, offset, rate. The present in real time by
    /// default.
    pub clock: tuile_atmosphere::ClockSettings,
}

impl AtmosphereConfig {
    /// The Earth as it is: on, the real sun and Moon, a clear day's air and
    /// a film's look, at `clock`.
    pub fn earth(clock: tuile_atmosphere::ClockSettings) -> Self {
        Self {
            enabled: true,
            clock,
            ..Self::default()
        }
    }

    /// On or off.
    pub fn enabled(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }

    pub fn with_lights(self, lights: Lights) -> Self {
        Self { lights, ..self }
    }

    pub fn with_params(self, params: AtmosphereParams) -> Self {
        Self { params, ..self }
    }

    pub fn with_look(self, look: SkyLook) -> Self {
        Self { look, ..self }
    }

    pub fn with_clock(self, clock: tuile_atmosphere::ClockSettings) -> Self {
        Self { clock, ..self }
    }

    /// [`Self::earth`] with the air and the look a host read from its
    /// tuning values ([`tuile_atmosphere::AirTuning`]).
    pub fn tuned(
        air: &tuile_atmosphere::AirTuning,
        clock: tuile_atmosphere::ClockSettings,
    ) -> Self {
        Self {
            params: air.params,
            look: SkyLook::default().tuned(air),
            ..Self::earth(clock)
        }
    }
}

/// The physical atmosphere as it runs: a host's [`AtmosphereConfig`] with
/// its clock started. Every field may be changed between two frames — the
/// next [`crate::TileRenderer::draw_atmosphere`] draws what it says. Given
/// the same configuration and the same clock, the same sky: nothing here
/// reads a clock of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Atmosphere {
    pub enabled: bool,
    pub lights: Lights,
    pub params: AtmosphereParams,
    pub look: SkyLook,
    /// The scene's clock, running: shift it, set its rate, pause it.
    pub clock: tuile_atmosphere::SceneClock,
}

impl Atmosphere {
    /// `config`, its clock started at `wall` (Unix seconds) for a camera at
    /// `eye` (ECEF) — where a sunset or a sunrise start is resolved.
    pub fn new(config: AtmosphereConfig, wall: f64, eye: DVec3) -> Self {
        Self {
            enabled: config.enabled,
            lights: config.lights,
            params: config.params,
            look: config.look,
            clock: config.clock.start(wall, ecef_to_geodetic(eye)),
        }
    }

    /// The instant a frame at `wall` is lit for.
    pub fn instant(&self, wall: f64) -> f64 {
        self.clock.at(wall)
    }

    /// The frame of `view` at `wall`: its lights where [`Self::lights`]
    /// puts them at the clock's instant.
    pub fn frame(&self, view: SkyView, wall: f64) -> SkyFrame {
        SkyFrame {
            bodies: self.lights.at(self.instant(wall), view.eye),
            view,
            wall,
        }
    }
}

pub(crate) struct Sky {
    pub(crate) atmosphere: AtmosphereGpu,
    /// The frame's light, made on the GPU every frame.
    pub(crate) light: FrameLightPass,
    params: AtmosphereParams,
    look: SkyLook,
    /// What a dataset whose colour carries its light states of the filter
    /// on it ([`tuile_atmosphere::baked`]): each number the law's unless
    /// stated.
    baked: tuile_atmosphere::baked::BakedFilter,
    on: bool,
    /// What the light and the sky-view on the GPU were last made for: the
    /// lights, the view, the air and the look. A frame asking for the same
    /// again finds them made.
    made_for: Option<(Bodies, SkyView, AtmosphereParams, SkyLook, [bool; 3])>,
    /// How many times the light was worked out, and the sky-view made:
    /// once a frame each, unless nothing they are made of changed.
    pub(crate) lights: u64,
    pub(crate) views: u64,
    /// What the light and the tables on the GPU were last made from: a
    /// frame made from the same is not made again.
    made_from: Option<MadeFrom>,
    /// The scene is drawn in a float target and its highlights rolled off
    /// by the pass that reads it (`crate::tone`): the uniform's knee is
    /// then one, which rolls nothing off.
    pub(crate) defers_roll_off: bool,
}

/// Everything a frame's light, sky-view and aerial table are made from.
#[derive(PartialEq)]
struct MadeFrom {
    params: AtmosphereParams,
    placed: tuile_atmosphere::gpu::AtmosphereUniform,
    inputs: FrameLightInputs,
}

impl Sky {
    pub(crate) fn new(device: &wgpu::Device, full_layout: &wgpu::BindGroupLayout) -> Self {
        // Made in compute where the device has compute; drawn where it has
        // not (WebGL2). The same sums either way.
        let pass = if device_has_compute(device) {
            SkyViewPass::Compute
        } else {
            SkyViewPass::Render
        };
        let atmosphere = AtmosphereGpu::new(device, full_layout, pass);
        let light = FrameLightPass::new(device, &atmosphere, pass);
        Self {
            atmosphere,
            light,
            params: AtmosphereParams::default(),
            look: SkyLook::default(),
            baked: tuile_atmosphere::baked::BakedFilter::default(),
            on: false,
            made_for: None,
            lights: 0,
            views: 0,
            made_from: None,
            defers_roll_off: false,
        }
    }

    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    /// The look the air was last given ([`Self::set_air`]).
    pub(crate) fn look(&self) -> &SkyLook {
        &self.look
    }

    pub(crate) fn set_air(&mut self, params: AtmosphereParams, look: SkyLook) {
        self.params = params;
        self.look = look;
    }

    /// What the tilesets drawn state of the filter on a surface whose
    /// colour carries its light: the film's law, the same numbers.
    pub(crate) fn set_baked_filter(&mut self, stated: tuile_atmosphere::baked::BakedFilter) {
        self.baked = stated;
    }

    pub(crate) fn set_data(&mut self, data: tuile_atmosphere::data::SkyData) {
        self.atmosphere.set_data(data);
        self.made_for = None;
        self.made_from = None;
    }

    pub(crate) fn off(&mut self, queue: &wgpu::Queue) {
        self.made_from = None;
        self.made_for = None;
        if self.on {
            self.on = false;
            queue.write_buffer(
                &self.atmosphere.uniform,
                0,
                bytemuck::bytes_of(&AtmosphereUniform::zeroed_off()),
            );
        }
    }

    /// The frame's uniform, its light, its sky-view and its aerial table,
    /// all of this frame: the geometry written from the CPU, the light made
    /// on the GPU over it, the tables made from both — nothing kept from
    /// the last frame, so that the picture follows the eye, the view and
    /// the clock continuously. Only a frame made from exactly what the last
    /// was made from keeps what the last made, which is what it would make.
    pub(crate) fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, frame: &SkyFrame) {
        let bodies = frame.bodies;
        let frame = &frame.view;
        // The same lights, eye, view, air and look as the frame before: the
        // uniform, the light and the sky-view on the GPU are already this
        // frame's, bit for bit. A function of its inputs, made again only
        // when one of them moves.
        // And the same of the sky's data held: what arrives is drawn from
        // the next frame, under a still camera too.
        // A handle on the store, not a copy of it: the tables are borrowed
        // from it while the atmosphere uploads, and copied only when they are.
        let data = self.atmosphere.data().clone();
        let held = SkyAsset::ALL.map(|asset| data.holds(asset));
        let made_for = Some((bodies, *frame, self.params, self.look, held));
        if self.on && self.made_for == made_for {
            return;
        }
        let to_sun = bodies.to_sun;
        if !to_sun.is_finite() || !frame.eye.is_finite() {
            self.off(queue);
            return;
        }
        // No air before its tables have arrived, and no frame held for
        // them: the ground as without an atmosphere.
        let Some(clear_day) = data.air() else {
            self.off(queue);
            return;
        };
        self.atmosphere.hold_with(queue, self.params, |params| {
            if params == AtmosphereParams::default() {
                clear_day.clone()
            } else {
                LutAtmosphere::of(params)
            }
        });
        let at_eye = ecef_to_geodetic(frame.eye);
        let ground = Geodetic {
            height: frame.ground_height.clamp(0.0, at_eye.height.max(0.0)),
            ..at_eye
        };
        // What the meter meets, and the light is worked out over: the
        // ground under the eye, or the ground a host states
        // (`SkyLook::metered_over`), never over the eye.
        let met = Geodetic {
            height: self
                .look
                .metered_over
                .map_or(ground.height, |h| h.clamp(0.0, at_eye.height.max(0.0))),
            ..ground
        };
        let (right, up) = view_axes(frame);
        let metered = metering(
            frame.eye,
            frame.forward,
            right,
            up,
            &AtmosphereFrame::at(met),
            met.height,
        );
        let inputs = FrameLightInputs::new(
            &self.params,
            met,
            frame.eye,
            Moment {
                to_sun_ecef: to_sun,
                moon: bodies.moon,
                compensation_ev: self.look.compensation_ev,
            },
            &metered,
            self.look.calibration,
            self.look.exposure_ev,
            self.look.white_balance,
            [1.0; 3],
        );
        let stars = bodies.stars.transpose();
        let look = if self.defers_roll_off {
            SkyLook {
                highlight_knee: 1.0,
                ..self.look
            }
        } else {
            self.look
        };
        let placed = inputs
            .uniform_with(
                &self.params,
                frame.eye,
                stars,
                &look,
                self.atmosphere.moon_laid(),
            )
            .with_planets(&bodies.planets)
            .with_baked(&self.baked)
            .with_eye_from_origin((frame.eye - frame.render_origin).as_vec3());
        let made_from = MadeFrom {
            params: self.params,
            placed,
            inputs,
        };
        if self.on && self.made_from.as_ref() == Some(&made_from) {
            return;
        }
        let MadeFrom { placed, inputs, .. } = made_from;
        // The geometry, written for this frame's submissions; the light
        // copied over it on the GPU, then the sky-view made from both.
        queue.write_buffer(&self.atmosphere.uniform, 0, bytemuck::bytes_of(&placed));
        self.light.write(queue, &inputs);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("tuile sky"),
        });
        self.light.record(&mut encoder);
        self.light
            .copy_into_uniform(&mut encoder, &self.atmosphere.uniform);
        self.atmosphere.sky_view_stale = true;
        self.atmosphere.record_sky_view(&mut encoder);
        self.atmosphere.aerial_stale = true;
        self.atmosphere.record_aerial(&mut encoder);
        queue.submit([encoder.finish()]);
        self.atmosphere.light = Some(inputs.light);
        self.atmosphere.frame_uniform = placed;
        self.lights += 1;
        self.views += 1;
        self.on = true;
        self.made_from = Some(MadeFrom {
            params: self.params,
            placed,
            inputs,
        });
        self.made_for = made_for;
    }
}

/// The camera's right and up, ECEF, each scaled to the half-extent of the
/// picture at unit distance — what the meter's rays are spread over.
fn view_axes(frame: &SkyView) -> (DVec3, DVec3) {
    let forward = frame.forward.normalize_or(DVec3::X);
    let right = forward
        .cross(frame.up)
        .normalize_or(forward.any_orthonormal_vector());
    let up = right.cross(forward);
    let half = (frame.fov_y * 0.5).tan();
    (right * half * frame.aspect, up * half)
}

/// The angular size of a pixel at the picture's middle, radians: what the
/// sky's discs spread their edge over and a star's image is as wide as
/// (`sky_seen`).
pub(crate) fn pixel_angle(frame: &SkyView) -> f32 {
    (2.0 * (frame.fov_y * 0.5).tan() / f64::from(frame.height_px.max(1))) as f32
}

/// Whether the device runs compute shaders: everything but WebGL2.
pub(crate) fn device_has_compute(device: &wgpu::Device) -> bool {
    // A device does not report its adapter's downlevel flags; the backend
    // that lacks compute is GL, and its limits say so: no workgroup at all.
    device.limits().max_compute_workgroups_per_dimension > 0
}

/// `view_proj`, inverted: from a pixel back to its line of sight. The
/// identity for a projection that has none — the sky then draws nothing
/// rather than not a number.
pub(crate) fn inverse_view_proj(view_proj: &[f32; 16]) -> Mat4 {
    let inverse = DMat4::from_cols_array(&view_proj.map(f64::from)).inverse();
    let inverse = inverse.as_mat4();
    if inverse.is_finite() {
        inverse
    } else {
        Mat4::IDENTITY
    }
}

/// Where `geodetic` is, for a test or a host placing a camera.
pub fn ecef_of(lon_deg: f64, lat_deg: f64, height: f64) -> DVec3 {
    geodetic_to_ecef(Geodetic {
        lon: lon_deg.to_radians(),
        lat: lat_deg.to_radians(),
        height,
    })
}
