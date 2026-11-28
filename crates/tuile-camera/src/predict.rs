// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Where the camera will be: the views ahead an interactive host sends the
//! geometry server (`ClientMessage::Ahead`), so the tiles of where the view
//! is going load before it gets there.
//!
//! # Three kinds of future
//!
//! - **Known** — a glide, a replay, a coast after a fling: the camera is a
//!   function of time the host can evaluate ahead ([`Future::Known`]). Exact
//!   until a hand interrupts it: its probability decays as `e^(−τ/T_i)`,
//!   `T_i` = [`PredictConfig::interrupt_s`].
//! - **Interactive** — a hand is moving the camera: a motion model
//!   ([`MotionModel`]) gives its predictive distribution, sent as a fan of
//!   poses per horizon ([`crate::forecast`]).
//! - **Still** — nothing moves: the fan of the gestures a hand can start
//!   from here, the same frame after frame.
//!
//! # The motion model
//!
//! The camera's state is five channels: the eye's ground position east and
//! north (metres, accumulated from frame to frame so they never wrap), the
//! logarithm of its height, its heading (unwrapped) and its pitch, radians.
//! Each channel is a constant-velocity Kalman filter (state `[x, ẋ]`,
//! white-noise acceleration of spectral density `q`, measurement noise `r`),
//! in [`nalgebra`]'s 2×2 matrices:
//!
//! ```text
//! F(Δt) = [1 Δt; 0 1]     Q(Δt) = q·[Δt³/3 Δt²/2; Δt²/2 Δt]     H = [1 0]
//! predict:  x ← F x,  P ← F P Fᵀ + Q
//! update:   K = P Hᵀ (H P Hᵀ + r)⁻¹,  x ← x + K (z − H x),  P ← (I − K H) P
//! ```
//!
//! A view `τ` ahead is the filter's mean `x + ẋ·τ` on every channel (bounded:
//! [`crate::forecast`]), and its
//! spread `σ(τ)² = [1 τ] P [1 τ]ᵀ + q τ³/3` grows with the horizon. Its
//! probability is Laplace-like, `p(τ) = e^(−τ/λ)`, `λ` =
//! [`PredictConfig::laplace_s`]: with `λ = 1.9 s`, 90 % at 0.2 s and 59 % at
//! 1 s — the head-motion prediction accuracy measured for viewport-adaptive
//! streaming (90 % at 0.2 s, 58 % at 1 s).
//!
//! The ground channels are in metres, the height's in its logarithm: a zoom
//! is a constant rate of ratio, and a pan's speed scales with the height, so
//! `q` for the ground is given per metre of height
//! ([`PredictConfig::q_ground_per_height`]).
//!
//! # Determinism
//!
//! The filter is arithmetic over the poses it is given, in the order given:
//! the same poses at the same times give the same predictions, bit for bit,
//! on one target. What the server decides from them is reproducible on every
//! target because the predictions are an input of the step, recorded with
//! it (the predicted tiles' `AheadUse`).
//!
//! # The reachable envelope
//!
//! However the hand moves, the camera cannot leave the envelope the fastest
//! gestures reach ([`Reach`]): a pan of [`PredictConfig::reach_heights_per_s`]
//! heights a second, a zoom out of [`PredictConfig::reach_zoom_out_per_s`].
//!
//! # Measured afterwards
//!
//! Every prediction the model makes while the camera moves is kept until
//! its time comes, and compared with the pose then ([`PredictionErrors`]):
//! the ground distance, the heading and pitch differences, the height's
//! ratio, by horizon.

use std::collections::VecDeque;

use nalgebra::{Matrix2, RowVector2, Vector2};
use tuile_core::geo::{ecef_to_geodetic, enu_frame, geodetic_to_ecef, Geodetic};

use tuile_core::budget::Micros;

use crate::GlobeCamera;

/// The Earth's mean radius, metres: what turns an angle into a ground
/// distance for the errors.
const EARTH_RADIUS: f64 = 6_371_000.0;

/// The prediction's numbers. Empty `horizons_s` is no prediction: the host
/// sends no views ahead.
#[derive(Debug, Clone, PartialEq)]
pub struct PredictConfig {
    /// The horizons the views ahead are sampled at, seconds.
    pub horizons_s: Vec<f64>,
    /// The Laplace decay of an interactive prediction's probability, `λ`.
    pub laplace_s: f64,
    /// How long a hand's rate lasts, `τ_v`: the rate decays as `e^(−t/τ_v)`
    /// (a Singer model — a hand slows and stops), so a view `τ` ahead
    /// travels `ẋ·τ_v·(1 − e^(−τ/τ_v))`. Infinite: a constant rate.
    pub rate_decay_s: f64,
    /// The decay of a known future's probability, `T_i`: how long a glide or
    /// a coast goes, on average, before a hand interrupts it.
    pub interrupt_s: f64,
    /// White-noise acceleration of the ground channels, (m/s²)²·s per metre
    /// of height squared.
    pub q_ground_per_height: f64,
    /// White-noise acceleration of the log-height channel.
    pub q_log_height: f64,
    /// White-noise acceleration of the heading and pitch channels.
    pub q_angle: f64,
    /// Measurement noise of a pose, as a fraction of the height for the
    /// ground, in the logarithm for the height, radians for the angles
    /// (variances below are their squares).
    pub r_ground_per_height: f64,
    pub r_log_height: f64,
    pub r_angle: f64,
    /// The least motion that counts as moving: a pan in heights per second,
    /// a zoom in log-height per second, a turn or tilt in radians per
    /// second.
    pub moving_heights_per_s: f64,
    pub moving_log_height_per_s: f64,
    pub moving_angle_per_s: f64,
    /// The fastest pan, heights per second, and the fastest zoom out, ratio
    /// per second: the reachable envelope.
    pub reach_heights_per_s: f64,
    pub reach_zoom_out_per_s: f64,
    /// The momentum the controller coasts on after a fling, seconds (the
    /// host applies it to `Inertia::coast_s`): what the model predicts the
    /// coast of. 0 is none.
    pub coast_s: f64,
    /// The width of a gesture a hand can start, a second out, growing as
    /// `√τ` ([`crate::forecast`]): a zoom in log-height, a turn and a tilt
    /// in radians, a pan in heights.
    pub fan_zoom_per_sqrt_s: f64,
    pub fan_turn_per_sqrt_s: f64,
    pub fan_tilt_per_sqrt_s: f64,
    pub fan_pan_heights_per_sqrt_s: f64,
    /// The mass of a still camera's middle bin, per gesture: what sets the
    /// edge between "no gesture" and a gesture.
    pub fan_centre_mass: f64,
    /// How many two-gesture poses an instant sends, at most
    /// [`crate::forecast::MAX_COMBOS`].
    pub fan_combos: usize,
    /// The least weight, thousandths, of a single gesture the camera can
    /// make: a hand can always start one.
    pub fan_floor_permille: u16,
    /// The fastest turn and tilt, radians per second: the bound on a
    /// predicted heading's and pitch's displacement.
    pub max_turn_rad_per_s: f64,
    pub max_tilt_rad_per_s: f64,
    /// The highest latitude a predicted pose reaches, degrees.
    pub max_lat_deg: f64,
    /// The least and the greatest height a predicted pose reaches, metres.
    pub min_height_m: f64,
    pub max_height_m: f64,
}

/// The keys of the prediction's query ([`PredictConfig::to_query`]), in
/// their order: the `tuile://budget?…` route's prediction keys.
pub const QUERY_KEYS: [&str; 23] = [
    "horizons",
    "laplace_s",
    "interrupt_s",
    "rate_decay_s",
    "coast_s",
    "q_ground",
    "q_log_height",
    "q_angle",
    "reach_heights_per_s",
    "reach_zoom_out_per_s",
    "moving_heights_per_s",
    "fan_zoom",
    "fan_turn",
    "fan_tilt",
    "fan_pan",
    "fan_centre_mass",
    "fan_combos",
    "fan_floor_permille",
    "max_turn_rad_per_s",
    "max_tilt_rad_per_s",
    "max_lat_deg",
    "min_height_m",
    "max_height_m",
];

impl PredictConfig {
    /// The numbers for a use context, by its budget specification's label
    /// (`tuile_budget::SpecKind::label`): a hand on a globe (`interactive`,
    /// the default), a first-person flight (`fpv`: faster, shorter-lived
    /// gestures), a known path (`known_path`, `film`, `fpv_film`: a path
    /// is rarely interrupted). Unknown labels are the default.
    pub fn for_context(label: &str) -> Self {
        let d = PredictConfig::default();
        match label {
            "fpv" => PredictConfig {
                horizons_s: vec![0.1, 0.25, 0.5, 1.0],
                laplace_s: 1.0,
                rate_decay_s: 1.5,
                ..d
            },
            "known_path" | "film" | "fpv_film" => PredictConfig {
                interrupt_s: 30.0,
                ..d
            },
            _ => d,
        }
    }

    /// The numbers as a query: `horizons=250,500,1000,2000&laplace_s=1.9&…`
    /// (horizons in milliseconds, the rest in their units; `inf` for an
    /// infinite rate decay). Read back by [`Self::with_query`].
    pub fn to_query(&self) -> String {
        let horizons: Vec<String> = self
            .horizons_s
            .iter()
            .map(|h| format!("{}", (h * 1000.0).round() as u64))
            .collect();
        let n = |v: f64| {
            if v.is_infinite() {
                "inf".to_owned()
            } else {
                format!("{v}")
            }
        };
        format!(
            "horizons={}&laplace_s={}&interrupt_s={}&rate_decay_s={}&coast_s={}&q_ground={}&q_log_height={}&q_angle={}&reach_heights_per_s={}&reach_zoom_out_per_s={}&moving_heights_per_s={}&fan_zoom={}&fan_turn={}&fan_tilt={}&fan_pan={}&fan_centre_mass={}&fan_combos={}&fan_floor_permille={}&max_turn_rad_per_s={}&max_tilt_rad_per_s={}&max_lat_deg={}&min_height_m={}&max_height_m={}",
            horizons.join(","),
            n(self.laplace_s),
            n(self.interrupt_s),
            n(self.rate_decay_s),
            n(self.coast_s),
            n(self.q_ground_per_height),
            n(self.q_log_height),
            n(self.q_angle),
            n(self.reach_heights_per_s),
            n(self.reach_zoom_out_per_s),
            n(self.moving_heights_per_s),
            n(self.fan_zoom_per_sqrt_s),
            n(self.fan_turn_per_sqrt_s),
            n(self.fan_tilt_per_sqrt_s),
            n(self.fan_pan_heights_per_sqrt_s),
            n(self.fan_centre_mass),
            self.fan_combos,
            self.fan_floor_permille,
            n(self.max_turn_rad_per_s),
            n(self.max_tilt_rad_per_s),
            n(self.max_lat_deg),
            n(self.min_height_m),
            n(self.max_height_m),
        )
    }

    /// These numbers with the pairs of `query` (`key=value&…`, keys of
    /// [`QUERY_KEYS`]) set; any other key, or a value that is not a
    /// non-negative number (`inf` allowed for `rate_decay_s`), is refused
    /// and nothing is changed. An empty `horizons=` is no prediction.
    pub fn with_query(&self, query: &str) -> Result<Self, String> {
        let mut c = self.clone();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, text) = pair
                .split_once('=')
                .ok_or_else(|| format!("{pair:?} is not key=value"))?;
            c.set(key, text)?;
        }
        Ok(c)
    }

    /// Sets one number by its query key.
    pub fn set(&mut self, key: &str, text: &str) -> Result<(), String> {
        let number = |inf: bool| -> Result<f64, String> {
            let v = if inf && text == "inf" {
                f64::INFINITY
            } else {
                text.parse::<f64>()
                    .map_err(|_| format!("{key} is a number, not {text:?}"))?
            };
            if v.is_nan() || v < 0.0 || (!inf && v.is_infinite()) {
                return Err(format!("{key} is a non-negative number, not {text:?}"));
            }
            Ok(v)
        };
        match key {
            "horizons" => {
                let mut h = Vec::new();
                for ms in text.split(',').filter(|t| !t.is_empty()) {
                    let v: u32 = ms
                        .parse()
                        .map_err(|_| format!("horizons are whole milliseconds, not {ms:?}"))?;
                    if v == 0 || v > 60_000 {
                        return Err(format!("a horizon is 1 to 60000 ms, not {v}"));
                    }
                    h.push(f64::from(v) / 1000.0);
                }
                h.sort_by(f64::total_cmp);
                h.dedup();
                if h.len() > crate::forecast::MAX_INSTANTS {
                    return Err(format!(
                        "at most {} horizons",
                        crate::forecast::MAX_INSTANTS
                    ));
                }
                self.horizons_s = h;
            }
            "laplace_s" => self.laplace_s = number(false)?,
            "interrupt_s" => self.interrupt_s = number(false)?,
            "rate_decay_s" => self.rate_decay_s = number(true)?,
            "coast_s" => self.coast_s = number(false)?,
            "q_ground" => self.q_ground_per_height = number(false)?,
            "q_log_height" => self.q_log_height = number(false)?,
            "q_angle" => self.q_angle = number(false)?,
            "reach_heights_per_s" => self.reach_heights_per_s = number(false)?,
            "reach_zoom_out_per_s" => self.reach_zoom_out_per_s = number(false)?,
            "moving_heights_per_s" => self.moving_heights_per_s = number(false)?,
            "fan_zoom" => self.fan_zoom_per_sqrt_s = number(false)?,
            "fan_turn" => self.fan_turn_per_sqrt_s = number(false)?,
            "fan_tilt" => self.fan_tilt_per_sqrt_s = number(false)?,
            "fan_pan" => self.fan_pan_heights_per_sqrt_s = number(false)?,
            "fan_centre_mass" => {
                let v = number(false)?;
                if !(0.01..=0.999).contains(&v) {
                    return Err(format!("fan_centre_mass is in [0.01, 0.999], not {text}"));
                }
                self.fan_centre_mass = v;
            }
            "fan_combos" => {
                let v: usize = text
                    .parse()
                    .map_err(|_| format!("fan_combos is a whole number, not {text:?}"))?;
                if v > crate::forecast::MAX_COMBOS {
                    return Err(format!(
                        "fan_combos is at most {}, not {v}",
                        crate::forecast::MAX_COMBOS
                    ));
                }
                self.fan_combos = v;
            }
            "fan_floor_permille" => {
                let v: u16 = text
                    .parse()
                    .map_err(|_| format!("fan_floor_permille is thousandths, not {text:?}"))?;
                if v > 100 {
                    return Err(format!("fan_floor_permille is at most 100, not {v}"));
                }
                self.fan_floor_permille = v;
            }
            "max_turn_rad_per_s" => self.max_turn_rad_per_s = number(false)?,
            "max_tilt_rad_per_s" => self.max_tilt_rad_per_s = number(false)?,
            "max_lat_deg" => {
                let v = number(false)?;
                if v > 89.99 {
                    return Err(format!("max_lat_deg is at most 89.99, not {text}"));
                }
                self.max_lat_deg = v;
            }
            "min_height_m" => self.min_height_m = number(false)?,
            "max_height_m" => self.max_height_m = number(false)?,
            _ => {
                return Err(format!(
                    "the prediction takes {}, not {key:?}",
                    QUERY_KEYS.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// A digest of the numbers, for a step's record: FNV-1a over
    /// [`Self::to_query`], the same on every target.
    pub fn digest(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.to_query().bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }
}

impl Default for PredictConfig {
    fn default() -> Self {
        PredictConfig {
            horizons_s: vec![0.2, 0.5, 1.0],
            laplace_s: 1.9,
            rate_decay_s: f64::INFINITY,
            interrupt_s: 6.0,
            // Fit on the forecast bench (`tuile-forecast-bench --calibrate`,
            // 28 Nov. 2026): a tenth of #282's noise and of the first
            // gestures' widths, and a middle bin of 95 %, gave the real
            // poses' best log-likelihood over the scripted gestures and the
            // recorded paths alike.
            q_ground_per_height: 0.05,
            q_log_height: 0.05,
            q_angle: 0.05,
            r_ground_per_height: 1e-3,
            r_log_height: 1e-3,
            r_angle: 1e-3,
            moving_heights_per_s: 0.01,
            moving_log_height_per_s: 0.01,
            moving_angle_per_s: 0.005,
            reach_heights_per_s: 3.0,
            reach_zoom_out_per_s: 4.0,
            coast_s: crate::inertia::DEFAULT_COAST_S,
            fan_zoom_per_sqrt_s: 0.07,
            fan_turn_per_sqrt_s: 0.05,
            fan_tilt_per_sqrt_s: 0.025,
            fan_pan_heights_per_sqrt_s: 0.05,
            fan_centre_mass: 0.95,
            fan_combos: 4,
            fan_floor_permille: 5,
            max_turn_rad_per_s: std::f64::consts::PI,
            max_tilt_rad_per_s: 1.0,
            max_lat_deg: 89.0,
            min_height_m: 1.0,
            max_height_m: crate::default_max_altitude(),
        }
    }
}

/// A camera's pose in the model's terms: radians, metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub lat: f64,
    pub lon: f64,
    /// Height above the ellipsoid, metres.
    pub height: f64,
    /// Clockwise from north.
    pub heading: f64,
    /// Below the horizon.
    pub pitch: f64,
}

impl Pose {
    /// The pose of `camera`.
    pub fn of(camera: &GlobeCamera) -> Pose {
        let g = ecef_to_geodetic(camera.position);
        Pose {
            lat: g.lat,
            lon: g.lon,
            height: g.height,
            heading: camera.heading(),
            pitch: camera.pitch(),
        }
    }

    /// The camera at this pose, with `fovy`.
    pub fn camera(&self, fovy: f64) -> GlobeCamera {
        GlobeCamera::from_geodetic(
            self.lat,
            self.lon,
            self.height,
            self.heading,
            self.pitch,
            fovy,
        )
    }

    /// How far this pose is from `other`: ground km, heading and pitch in
    /// degrees, the heights' ratio (≥ 1).
    pub fn error_to(&self, other: &Pose) -> PoseError {
        let (dlat, dlon) = (other.lat - self.lat, wrap_pi(other.lon - self.lon));
        let a = (dlat / 2.0).sin().powi(2)
            + self.lat.cos() * other.lat.cos() * (dlon / 2.0).sin().powi(2);
        let ground_km = 2.0 * EARTH_RADIUS * a.sqrt().min(1.0).asin() / 1000.0;
        let ratio = (self.height.max(1.0) / other.height.max(1.0))
            .ln()
            .abs()
            .exp();
        PoseError {
            ground_km,
            heading_deg: wrap_pi(other.heading - self.heading).abs().to_degrees(),
            pitch_deg: (other.pitch - self.pitch).abs().to_degrees(),
            height_ratio: ratio,
        }
    }
}

/// How far a predicted pose was from the pose that came.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PoseError {
    pub ground_km: f64,
    pub heading_deg: f64,
    pub pitch_deg: f64,
    /// `max(a/b, b/a)` of the heights: 1 is exact.
    pub height_ratio: f64,
}

/// An angle folded into `(−π, π]`.
fn wrap_pi(a: f64) -> f64 {
    let t = std::f64::consts::TAU;
    let r = (a + std::f64::consts::PI).rem_euclid(t) - std::f64::consts::PI;
    if r <= -std::f64::consts::PI {
        r + t
    } else {
        r
    }
}

/// One channel's constant-velocity Kalman filter. See the module.
#[derive(Debug, Clone, Copy)]
struct Channel {
    x: Vector2<f64>,
    p: Matrix2<f64>,
}

impl Channel {
    fn new(z: f64, r: f64) -> Self {
        Channel {
            x: Vector2::new(z, 0.0),
            // Known to the measurement; the rate unknown, of the order of a
            // fast gesture.
            p: Matrix2::new(r, 0.0, 0.0, 1.0),
        }
    }

    fn q(dt: f64, q: f64) -> Matrix2<f64> {
        let (d2, d3) = (dt * dt, dt * dt * dt);
        Matrix2::new(d3 / 3.0, d2 / 2.0, d2 / 2.0, dt) * q
    }

    /// How far a unit rate carries the channel in `dt`, and what is left of
    /// the rate then, under a rate that decays with time constant `tau_v`
    /// (∞: a constant rate).
    fn carry(dt: f64, tau_v: f64) -> (f64, f64) {
        if tau_v.is_finite() && tau_v > 0.0 {
            let e = (-dt / tau_v).exp();
            (tau_v * (1.0 - e), e)
        } else {
            (dt, 1.0)
        }
    }

    fn predict(&mut self, dt: f64, q: f64, tau_v: f64) {
        let (a, e) = Self::carry(dt, tau_v);
        let f = Matrix2::new(1.0, a, 0.0, e);
        self.x = f * self.x;
        self.p = f * self.p * f.transpose() + Self::q(dt, q);
    }

    fn update(&mut self, z: f64, r: f64) {
        let h = RowVector2::new(1.0, 0.0);
        let s = (h * self.p * h.transpose())[(0, 0)] + r;
        if s <= 0.0 || !s.is_finite() {
            return;
        }
        let k = self.p * h.transpose() / s;
        let innovation = z - self.x[0];
        self.x += k * innovation;
        self.p = (Matrix2::identity() - k * h) * self.p;
    }

    /// The mean and the variance `τ` ahead.
    fn ahead(&self, tau: f64, q: f64, tau_v: f64) -> (f64, f64) {
        let (a, _) = Self::carry(tau, tau_v);
        let g = RowVector2::new(1.0, a);
        let var = (g * self.p * g.transpose())[(0, 0)] + q * tau * tau * tau / 3.0;
        (self.x[0] + self.x[1] * a, var.max(0.0))
    }

    fn rate(&self) -> f64 {
        self.x[1]
    }
}

/// The channels, in order.
pub(crate) const EAST: usize = 0;
pub(crate) const NORTH: usize = 1;
pub(crate) const LOG_HEIGHT: usize = 2;
pub(crate) const HEADING: usize = 3;
pub(crate) const PITCH: usize = 4;

/// The camera's motion model. See the module.
#[derive(Debug, Clone)]
pub struct MotionModel {
    config: PredictConfig,
    channels: Option<[Channel; 5]>,
    /// The last pose taken in, its time, and its channels' values (the
    /// accumulated ground position and the unwrapped heading).
    last: Option<(f64, Pose, [f64; 5])>,
    /// The fan's bin edge, standard deviations ([`crate::forecast`]).
    edge: f64,
}

impl MotionModel {
    pub fn new(config: PredictConfig) -> Self {
        MotionModel {
            edge: crate::forecast::edge_z(config.fan_centre_mass),
            config,
            channels: None,
            last: None,
        }
    }

    pub fn config(&self) -> &PredictConfig {
        &self.config
    }

    /// The process noise of each channel at `height`.
    fn qs(&self, height: f64) -> [f64; 5] {
        let c = &self.config;
        let g = c.q_ground_per_height * height.max(1.0) * height.max(1.0);
        [g, g, c.q_log_height, c.q_angle, c.q_angle]
    }

    fn rs(&self, height: f64) -> [f64; 5] {
        let c = &self.config;
        let g = (c.r_ground_per_height * height.max(1.0)).powi(2);
        [
            g,
            g,
            c.r_log_height.powi(2),
            c.r_angle.powi(2),
            c.r_angle.powi(2),
        ]
    }

    /// Takes in the pose at time `t`, seconds. A time not after the last is
    /// ignored; a gap of over a second starts the filter again (the rates
    /// before it say nothing about the motion after).
    pub fn observe(&mut self, t: f64, pose: Pose) {
        let z = match self.last {
            None => [
                0.0,
                0.0,
                pose.height.max(1.0).ln(),
                pose.heading,
                pose.pitch,
            ],
            Some((t0, p0, z0)) => {
                if t <= t0 {
                    return;
                }
                if t - t0 > 1.0 {
                    self.channels = None;
                }
                let mid = 0.5 * (p0.lat + pose.lat);
                [
                    z0[EAST] + wrap_pi(pose.lon - p0.lon) * EARTH_RADIUS * mid.cos(),
                    z0[NORTH] + (pose.lat - p0.lat) * EARTH_RADIUS,
                    pose.height.max(1.0).ln(),
                    z0[HEADING] + wrap_pi(pose.heading - p0.heading),
                    pose.pitch,
                ]
            }
        };
        self.take(t, z, pose);
    }

    /// Takes in the channels' values `z` at time `t` directly — ground east
    /// and north in metres (continuous, never wrapped), the height's
    /// logarithm, heading (unwrapped) and pitch in radians: for a host whose
    /// camera is not on the globe (a simulation's flat world).
    pub fn observe_state(&mut self, t: f64, z: [f64; 5]) {
        if let Some((t0, _, _)) = self.last {
            if t <= t0 {
                return;
            }
            if t - t0 > 1.0 {
                self.channels = None;
            }
        }
        let pose = Pose {
            lat: 0.0,
            lon: 0.0,
            height: z[LOG_HEIGHT].exp(),
            heading: z[HEADING],
            pitch: z[PITCH],
        };
        self.take(t, z, pose);
    }

    /// The channels' means and standard deviations `tau` after the last
    /// values taken in ([`Self::observe_state`]'s terms).
    pub fn predict_state(&self, tau: f64) -> Option<([f64; 5], [f64; 5])> {
        let (ch, (_, pose, _)) = (self.channels.as_ref()?, self.last?);
        let qs = self.qs(pose.height);
        let mut mean = [0.0; 5];
        let mut sigma = [0.0; 5];
        for i in 0..5 {
            let (m, v) = ch[i].ahead(tau, qs[i], self.config.rate_decay_s);
            mean[i] = m;
            sigma[i] = v.sqrt();
        }
        Some((mean, sigma))
    }

    fn take(&mut self, t: f64, z: [f64; 5], pose: Pose) {
        let (qs, rs) = (self.qs(pose.height), self.rs(pose.height));
        match (&mut self.channels, self.last) {
            (Some(ch), Some((t0, _, _))) => {
                let dt = t - t0;
                for i in 0..5 {
                    ch[i].predict(dt, qs[i], self.config.rate_decay_s);
                    ch[i].update(z[i], rs[i]);
                }
            }
            _ => {
                self.channels = Some(std::array::from_fn(|i| Channel::new(z[i], rs[i])));
            }
        }
        self.last = Some((t, pose, z));
    }

    /// Forgets the motion: the next pose starts the filter again (a jump, a
    /// host taking the camera).
    pub fn reset(&mut self) {
        self.channels = None;
        self.last = None;
    }

    /// Whether the camera is moving, by the filter's rates.
    pub fn moving(&self) -> bool {
        let (Some(ch), Some((_, pose, _))) = (&self.channels, self.last) else {
            return false;
        };
        let c = &self.config;
        let h = pose.height.max(1.0);
        let ground = ch[EAST].rate().hypot(ch[NORTH].rate()) / h;
        ground > c.moving_heights_per_s
            || ch[LOG_HEIGHT].rate().abs() > c.moving_log_height_per_s
            || ch[HEADING].rate().abs() > c.moving_angle_per_s
            || ch[PITCH].rate().abs() > c.moving_angle_per_s
    }

    /// The pose `tau` seconds after the last one taken in, and the standard
    /// deviation of each channel there (east and north metres, log-height,
    /// heading and pitch radians). `None` before any pose.
    ///
    /// Bounded: each gesture's drift stops where the fastest hand would
    /// ([`crate::forecast`]), the pose within the latitude, height and
    /// pitch bounds — never the filter's constant rate carried on without
    /// end.
    pub fn predict(&self, tau: f64) -> Option<(Pose, [f64; 5])> {
        let (_, pose, z) = self.last?;
        let f = self.inputs(tau, z, |h| [h.sin(), h.cos()])?;
        let bounded = crate::forecast::bounded_mean(&self.config, &f);
        Some((self.pose_of(pose, z, bounded), f.sigma))
    }

    /// The fan's inputs `tau` out: the present values, the filter's mean
    /// and spread, the ground direction the present heading looks along
    /// (`forward`, east and north).
    fn inputs(
        &self,
        tau: f64,
        z: [f64; 5],
        forward: impl Fn(f64) -> [f64; 2],
    ) -> Option<crate::forecast::FanInputs> {
        let (mean, sigma) = self.predict_state(tau)?;
        Some(crate::forecast::FanInputs {
            z,
            mean,
            sigma,
            height: z[LOG_HEIGHT].exp(),
            forward: forward(z[HEADING]),
            tau,
            moving: self.moving(),
        })
    }

    /// The pose of the channels' values `state`, from the last pose `pose`
    /// and its values `z`: the ground offset back to an angle there, within
    /// the latitude, the height and the pitch's bounds.
    fn pose_of(&self, pose: Pose, z: [f64; 5], state: [f64; 5]) -> Pose {
        let c = &self.config;
        let max_lat = c.max_lat_deg.min(89.99).to_radians();
        let (de, dn) = (state[EAST] - z[EAST], state[NORTH] - z[NORTH]);
        let lat = (pose.lat + dn / EARTH_RADIUS).clamp(-max_lat, max_lat);
        let lon = wrap_pi(pose.lon + de / (EARTH_RADIUS * lat.cos().max(1e-9)));
        let (hmin, hmax) = (c.min_height_m.max(1e-3), c.max_height_m.max(1.0));
        Pose {
            lat,
            lon,
            height: state[LOG_HEIGHT].exp().clamp(hmin.min(hmax), hmax),
            heading: state[HEADING].rem_euclid(std::f64::consts::TAU),
            pitch: state[PITCH].clamp(crate::forecast::PITCH_MIN, crate::forecast::PITCH_MAX),
        }
    }

    /// The fan of poses `tau` out ([`crate::forecast`]): each pose of the
    /// predictive distribution, with where it puts the camera on the
    /// globe. `None` before any pose.
    pub fn fan(&self, tau: f64) -> Option<Vec<(crate::forecast::FanPose, Pose)>> {
        let (_, pose, z) = self.last?;
        let f = self.inputs(tau, z, |h| [h.sin(), h.cos()])?;
        Some(
            crate::forecast::fan(&self.config, &f, self.edge)
                .into_iter()
                .map(|p| (p, self.pose_of(pose, z, p.state)))
                .collect(),
        )
    }

    /// [`Self::fan`] in the channels' terms ([`Self::observe_state`]'s),
    /// for a host whose camera is not on the globe: each pose's gesture,
    /// amplitude, channels' values and weight. `forward` is the ground
    /// direction a heading looks along, east and north, in the host's
    /// convention.
    pub fn fan_state(&self, tau: f64, forward: impl Fn(f64) -> [f64; 2]) -> Option<Vec<FanEntry>> {
        let (_, _, z) = self.last?;
        let f = self.inputs(tau, z, forward)?;
        Some(
            crate::forecast::fan(&self.config, &f, self.edge)
                .into_iter()
                .map(|p| (p.motion, p.amplitude, p.state, p.weight))
                .collect(),
        )
    }

    /// The envelope the fastest gestures reach from the last pose.
    pub fn reach(&self) -> Reach {
        let h = self.last.map_or(0.0, |(_, p, _)| p.height.max(1.0));
        Reach {
            ground_mps: self.config.reach_heights_per_s * h,
            zoom_out_per_s: self.config.reach_zoom_out_per_s,
        }
    }
}

/// One pose of [`MotionModel::fan_state`]: its gesture, its amplitude, the
/// channels' values there, its weight.
pub type FanEntry = (&'static str, f64, [f64; 5], f64);

/// How far the fastest gestures carry the camera.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reach {
    /// Metres per second over the ground.
    pub ground_mps: f64,
    /// Height ratio per second.
    pub zoom_out_per_s: f64,
}

/// What the host knows of the camera's future this frame.
pub enum Future<'a> {
    /// A function of the time ahead, seconds, interruptible by a hand: a
    /// glide, a coast. `None` past its end.
    Known(&'a dyn Fn(f64) -> Option<GlobeCamera>),
    /// A function of the time ahead nothing interrupts: a replay.
    Certain(&'a dyn Fn(f64) -> Option<GlobeCamera>),
    /// A hand, or nothing: the motion model's.
    Interactive,
}

/// One pose the camera may hold at an instant to come
/// (`docs/explorations/budget-preload-by-expected-value.md` §7bis.2): what
/// the host sends the geometry server, for a traversal of its own.
#[derive(Debug, Clone, Copy)]
pub struct PosePrediction {
    /// When, from now.
    pub at: Micros,
    pub pose: Pose,
    pub camera: GlobeCamera,
    /// One standard deviation per channel around `pose`: ground east and
    /// north (m), log-height, heading and pitch (rad); all zero for a pose
    /// known exactly.
    pub sigma: [f64; 5],
    /// How likely, thousandths: its weight among its instant's poses times
    /// the chance the model still holds then.
    pub weight_permille: u16,
    /// The gesture it stands for ([`crate::forecast::MOTIONS`], or `a+b`
    /// for two); `path` for a known path's.
    pub motion: &'static str,
    /// Its displacement along that gesture (log-height, radians, metres).
    pub amplitude: f64,
    /// A pose of a path nothing interrupts (a replay's): certain.
    pub exact: bool,
}

impl PosePrediction {
    /// When, seconds from now.
    pub fn in_s(&self) -> f64 {
        self.at.0 as f64 / 1e6
    }

    fn known(tau: f64, camera: GlobeCamera, weight_permille: u16, exact: bool) -> Self {
        PosePrediction {
            at: micros(tau),
            pose: Pose::of(&camera),
            camera,
            sigma: [0.0; 5],
            weight_permille,
            motion: "path",
            amplitude: 0.0,
            exact,
        }
    }
}

/// `s` seconds as microseconds (non-negative, rounded).
fn micros(s: f64) -> Micros {
    Micros((s.max(0.0) * 1e6).round() as u64)
}

/// What kind of future the poses to come came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// Nothing moves: the gestures a hand can start from here.
    #[default]
    Still,
    Known,
    Certain,
    Interactive,
}

/// How many buckets an error histogram has.
pub const BUCKETS: usize = 12;

/// An error histogram's bucket bounds: the upper bound of each but the last
/// (open), doubling from `first`.
fn bucket(v: f64, first: f64) -> usize {
    let mut bound = first;
    for b in 0..BUCKETS - 1 {
        if v <= bound {
            return b;
        }
        bound *= 2.0;
    }
    BUCKETS - 1
}

/// One measure's errors at one horizon, as a histogram of doubling buckets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Histogram {
    /// The first bucket's upper bound.
    pub first: f64,
    pub counts: [u64; BUCKETS],
}

impl Histogram {
    fn new(first: f64) -> Self {
        Histogram {
            first,
            counts: [0; BUCKETS],
        }
    }

    fn take(&mut self, v: f64) {
        if v.is_finite() {
            self.counts[bucket(v, self.first)] += 1;
        }
    }

    /// How many errors it holds.
    pub fn count(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// The upper bound of the bucket the `q` quantile falls in (`∞` in the
    /// open one; `None` when empty).
    pub fn quantile(&self, q: f64) -> Option<f64> {
        let n = self.count();
        if n == 0 {
            return None;
        }
        let want = ((n as f64) * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        let mut bound = self.first;
        for (b, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= want {
                return Some(if b == BUCKETS - 1 {
                    f64::INFINITY
                } else {
                    bound
                });
            }
            bound *= 2.0;
        }
        Some(f64::INFINITY)
    }
}

/// The errors at one horizon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonErrors {
    pub horizon_s: f64,
    /// Ground distance, km (buckets from 10 m).
    pub ground_km: Histogram,
    /// Heading, degrees (from 0.25°).
    pub heading_deg: Histogram,
    /// Pitch, degrees (from 0.25°).
    pub pitch_deg: Histogram,
    /// The heights' ratio minus one (from 0.5 %).
    pub height_ratio: Histogram,
}

impl HorizonErrors {
    fn new(horizon_s: f64) -> Self {
        HorizonErrors {
            horizon_s,
            ground_km: Histogram::new(0.01),
            heading_deg: Histogram::new(0.25),
            pitch_deg: Histogram::new(0.25),
            height_ratio: Histogram::new(0.005),
        }
    }

    fn take(&mut self, e: &PoseError) {
        self.ground_km.take(e.ground_km);
        self.heading_deg.take(e.heading_deg);
        self.pitch_deg.take(e.pitch_deg);
        self.height_ratio.take(e.height_ratio - 1.0);
    }
}

/// Every horizon's errors, measured once their time came.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PredictionErrors {
    pub horizons: Vec<HorizonErrors>,
}

/// The predictor a host runs once a frame: the motion model fed with the
/// camera, the views ahead of the frame's future, and the errors measured.
#[derive(Debug, Clone)]
pub struct Predictor {
    model: MotionModel,
    /// The model's predictions waiting for their time: when, which horizon,
    /// the pose predicted.
    pending: VecDeque<(f64, usize, Pose)>,
    errors: PredictionErrors,
    source: Source,
}

impl Predictor {
    pub fn new(config: PredictConfig) -> Self {
        let errors = PredictionErrors {
            horizons: config
                .horizons_s
                .iter()
                .map(|h| HorizonErrors::new(*h))
                .collect(),
        };
        Predictor {
            model: MotionModel::new(config),
            pending: VecDeque::new(),
            errors,
            source: Source::Still,
        }
    }

    pub fn config(&self) -> &PredictConfig {
        self.model.config()
    }

    pub fn model(&self) -> &MotionModel {
        &self.model
    }

    /// The errors measured so far.
    pub fn errors(&self) -> &PredictionErrors {
        &self.errors
    }

    /// Where the last views ahead came from.
    pub fn source(&self) -> Source {
        self.source
    }

    /// Forgets the motion (a jump): the errors measured stay.
    pub fn reset(&mut self) {
        self.model.reset();
        self.pending.clear();
    }

    /// New numbers from the next frame on. The motion is taken again from
    /// the next pose; the errors measured stay where the horizons stay, and
    /// start again where they change.
    pub fn reconfigure(&mut self, config: PredictConfig) {
        if config.horizons_s != self.model.config().horizons_s {
            self.errors = PredictionErrors {
                horizons: config
                    .horizons_s
                    .iter()
                    .map(|h| HorizonErrors::new(*h))
                    .collect(),
            };
        }
        self.model = MotionModel::new(config);
        self.pending.clear();
    }

    /// The frame at `t` seconds, its camera drawn as `camera`, its future
    /// `future`: the model fed and its due predictions scored, and the
    /// poses to come returned, at most [`crate::forecast::MAX_INSTANTS`]
    /// horizons and [`crate::forecast::MAX_POSES`] poses — a known path's
    /// at each horizon, or the motion model's fan ([`crate::forecast`]),
    /// which a still camera sends too (the gestures a hand can start).
    /// Empty when no horizon is configured.
    pub fn frame(
        &mut self,
        t: f64,
        camera: &GlobeCamera,
        future: Future<'_>,
    ) -> Vec<PosePrediction> {
        let pose = Pose::of(camera);
        self.model.observe(t, pose);
        while let Some(&(due, h, predicted)) = self.pending.front() {
            if due > t {
                break;
            }
            self.pending.pop_front();
            if let Some(e) = self.errors.horizons.get_mut(h) {
                e.take(&predicted.error_to(&pose));
            }
        }
        let moving = self.model.moving();
        let mut horizons = self.model.config.horizons_s.clone();
        horizons.truncate(crate::forecast::MAX_INSTANTS);
        // The model's own predictions are scored whatever the frame sends,
        // while the camera moves: what it would have said.
        if moving {
            for (h, tau) in horizons.iter().enumerate() {
                if let Some((p, _)) = self.model.predict(*tau) {
                    self.pending.push_back((t + tau, h, p));
                }
            }
            // Kept in time order for the scoring above.
            self.pending
                .make_contiguous()
                .sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let c = &self.model.config;
        let (interrupt, laplace) = (c.interrupt_s, c.laplace_s);
        let floor = f64::from(c.fan_floor_permille.min(1_000));
        let decay = |tau: f64, scale: f64| -> f64 {
            if scale <= 0.0 {
                return 0.0;
            }
            (-tau / scale).exp()
        };
        let permille = |p: f64| (p * 1000.0).round().clamp(0.0, 1000.0) as u16;
        let mut out = Vec::new();
        match future {
            Future::Known(f) | Future::Certain(f) => {
                let certain = matches!(future, Future::Certain(_));
                self.source = if certain {
                    Source::Certain
                } else {
                    Source::Known
                };
                for tau in horizons {
                    if let Some(c) = f(tau) {
                        let p = if certain {
                            1000
                        } else {
                            permille(decay(tau, interrupt))
                        };
                        out.push(PosePrediction::known(tau, c, p, certain));
                    }
                }
            }
            Future::Interactive => {
                self.source = if moving {
                    Source::Interactive
                } else {
                    Source::Still
                };
                for tau in horizons {
                    let keep = decay(tau, laplace);
                    for (p, at) in self.model.fan(tau).unwrap_or_default() {
                        let mut w = 1000.0 * keep * p.weight;
                        if p.single {
                            w = w.max(floor);
                        }
                        let weight_permille = w.round().clamp(0.0, 1000.0) as u16;
                        if weight_permille == 0 {
                            continue;
                        }
                        out.push(PosePrediction {
                            at: micros(tau),
                            pose: at,
                            camera: at.camera(camera.fovy),
                            sigma: p.sigma,
                            weight_permille,
                            motion: p.motion,
                            amplitude: p.amplitude,
                            exact: false,
                        });
                    }
                }
            }
        }
        if out.len() > crate::forecast::MAX_POSES {
            // The lightest go; the rest keep their order.
            let mut order: Vec<usize> = (0..out.len()).collect();
            order.sort_by(|a, b| out[*b].weight_permille.cmp(&out[*a].weight_permille));
            let mut keep = vec![false; out.len()];
            for i in order.into_iter().take(crate::forecast::MAX_POSES) {
                keep[i] = true;
            }
            let mut i = 0;
            out.retain(|_| {
                i += 1;
                keep[i - 1]
            });
        }
        out
    }

    /// The reachable envelope from the last pose.
    pub fn reach(&self) -> Reach {
        self.model.reach()
    }
}

/// The ground point `metres` east and north of `g`, as a geodetic: for a
/// test's path.
pub fn offset(g: Geodetic, east: f64, north: f64) -> Geodetic {
    let f = enu_frame(g);
    let p = geodetic_to_ecef(g) + f.col(0) * east + f.col(1) * north;
    let mut out = ecef_to_geodetic(p);
    out.height = g.height;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose_at(t: f64, rate: [f64; 5]) -> Pose {
        // A constant-rate motion: east and north in metres per second, the
        // height's log-rate, heading and pitch rates.
        let start = Geodetic {
            lon: 6.86_f64.to_radians(),
            lat: 45.83_f64.to_radians(),
            height: 20_000.0,
        };
        let g = offset(start, rate[0] * t, rate[1] * t);
        Pose {
            lat: g.lat,
            lon: g.lon,
            height: 20_000.0 * (rate[2] * t).exp(),
            heading: (0.3 + rate[3] * t).rem_euclid(std::f64::consts::TAU),
            pitch: 0.8 + rate[4] * t,
        }
    }

    fn fed(rate: [f64; 5], until: f64) -> MotionModel {
        let mut m = MotionModel::new(PredictConfig::default());
        let mut t = 0.0;
        while t <= until + 1e-9 {
            m.observe(t, pose_at(t, rate));
            t += 1.0 / 60.0;
        }
        m
    }

    /// A rotation at a constant rate is predicted a second ahead within a
    /// degree; a zoom out at a constant rate within 2 % of the height.
    #[test]
    fn a_constant_rotation_and_zoom_out_are_predicted_at_one_second() {
        let rate = [0.0, 0.0, 0.7, 0.5, 0.0];
        let m = fed(rate, 1.0);
        let (p, _) = m.predict(1.0).expect("a prediction");
        let truth = pose_at(2.0, rate);
        let e = p.error_to(&truth);
        assert!(e.heading_deg < 1.0, "{e:?}");
        assert!(e.height_ratio < 1.02, "{e:?}");
        assert!(e.ground_km < 0.1, "{e:?}");
        assert!(m.moving());
    }

    /// A pan at a constant speed is predicted a second ahead within a
    /// hundredth of its travel.
    #[test]
    fn a_constant_pan_is_predicted_at_one_second() {
        let rate = [3_000.0, -1_500.0, 0.0, 0.0, 0.0];
        let m = fed(rate, 1.0);
        let (p, _) = m.predict(1.0).expect("a prediction");
        let e = p.error_to(&pose_at(2.0, rate));
        assert!(e.ground_km < 0.034, "{e:?}");
    }

    /// The spread grows with the horizon on every channel.
    #[test]
    fn the_uncertainty_grows_with_the_horizon() {
        let m = fed([1000.0, 0.0, 0.2, 0.1, 0.05], 0.5);
        let mut before = [0.0; 5];
        for tau in [0.25, 0.5, 1.0, 2.0] {
            let (_, s) = m.predict(tau).expect("a prediction");
            for i in 0..5 {
                assert!(
                    s[i] > before[i],
                    "channel {i} at {tau}: {} ≤ {}",
                    s[i],
                    before[i]
                );
            }
            before = s;
        }
    }

    /// A hand that changes its motion: the measured error grows with the
    /// horizon.
    #[test]
    fn the_measured_error_grows_with_the_horizon() {
        let mut p = Predictor::new(PredictConfig::default());
        let cam = |t: f64| {
            // A pan that turns and speeds up and slows down, and a zoom that
            // reverses: what a hand does.
            let rate = [
                2_000.0 * (0.9 * t).cos(),
                2_000.0 * (0.7 * t).sin(),
                0.4 * (0.5 * t).sin(),
                0.3 * (1.1 * t).cos(),
                0.0,
            ];
            pose_at(t, rate).camera(0.6)
        };
        let mut t = 0.0;
        while t < 20.0 {
            p.frame(t, &cam(t), Future::Interactive);
            t += 1.0 / 60.0;
        }
        let medians: Vec<f64> = p
            .errors()
            .horizons
            .iter()
            .map(|h| h.ground_km.quantile(0.5).expect("measured"))
            .collect();
        for w in medians.windows(2) {
            assert!(w[1] >= w[0], "{medians:?}");
        }
        assert!(medians[2] > medians[0], "{medians:?}");
    }

    /// The same poses give the same predictions, bit for bit.
    #[test]
    fn the_same_poses_give_the_same_predictions() {
        let run = || {
            let mut p = Predictor::new(PredictConfig::default());
            let mut out = Vec::new();
            let mut t = 0.0;
            while t < 3.0 {
                let c = pose_at(t, [800.0, 200.0, 0.3, 0.2, 0.01]).camera(0.6);
                for a in p.frame(t, &c, Future::Interactive) {
                    out.push((
                        a.at,
                        a.weight_permille,
                        a.motion,
                        a.camera.position.to_array().map(f64::to_bits),
                    ));
                }
                t += 1.0 / 60.0;
            }
            out
        };
        let (a, b) = (run(), run());
        assert!(!a.is_empty());
        assert_eq!(a, b);
    }

    /// The query reads back what it wrote, refuses what it does not know,
    /// and changes what it names only.
    #[test]
    fn the_numbers_read_back_from_their_query() {
        let d = PredictConfig::default();
        assert_eq!(
            PredictConfig::default().with_query(&d.to_query()),
            Ok(d.clone())
        );
        let c = d
            .with_query("horizons=500,250,1000&coast_s=0&rate_decay_s=inf&laplace_s=1.2")
            .expect("valid");
        assert_eq!(c.horizons_s, vec![0.25, 0.5, 1.0]);
        assert_eq!((c.coast_s, c.laplace_s), (0.0, 1.2));
        assert!(c.rate_decay_s.is_infinite());
        assert_eq!(c.interrupt_s, d.interrupt_s);
        assert_ne!(c.digest(), d.digest());
        assert!(d
            .with_query("horizons=")
            .expect("valid")
            .horizons_s
            .is_empty());
        for bad in [
            "warp=1",
            "coast_s=-1",
            "laplace_s=inf",
            "horizons=0",
            "q_angle=x",
        ] {
            assert!(d.with_query(bad).is_err(), "{bad}");
        }
        assert_eq!(PredictConfig::for_context("fpv").horizons_s[0], 0.1);
        assert_eq!(PredictConfig::for_context("film").interrupt_s, 30.0);
        assert_eq!(PredictConfig::for_context("interactive"), d);
    }

    /// New numbers change the next views ahead: their horizons and their
    /// probabilities.
    #[test]
    fn reconfigured_numbers_change_the_next_views_ahead() {
        let mut p = Predictor::new(PredictConfig::default());
        let mut t = 0.0;
        let feed = |p: &mut Predictor, t: &mut f64, frames: usize| {
            let mut last = Vec::new();
            for _ in 0..frames {
                let c = pose_at(*t, [800.0, 0.0, 0.0, 0.0, 0.0]).camera(0.6);
                last = p.frame(*t, &c, Future::Interactive);
                *t += 1.0 / 60.0;
            }
            last
        };
        let instants = |v: &[PosePrediction]| {
            let mut at: Vec<u64> = v.iter().map(|a| a.at.0 / 1000).collect();
            at.dedup();
            at
        };
        let before = feed(&mut p, &mut t, 30);
        assert_eq!(instants(&before), vec![200, 500, 1000]);
        p.reconfigure(
            PredictConfig::default()
                .with_query("horizons=100,300&laplace_s=0.5")
                .expect("valid"),
        );
        let after = feed(&mut p, &mut t, 30);
        assert_eq!(instants(&after), vec![100, 300]);
        // Each instant's weights sum to the model's survival, e^(−0.1/0.5)
        // and e^(−0.3/0.5), but for the single gestures' floor.
        for (ms, survival) in [(100, 819.0), (300, 549.0)] {
            let sum: f64 = after
                .iter()
                .filter(|a| a.at.0 / 1000 == ms)
                .map(|a| f64::from(a.weight_permille))
                .sum();
            // The floor lifts at most the ten single gestures.
            assert!(
                sum >= survival - 5.0 && sum <= survival + 10.0 * 5.0 + 5.0,
                "{ms} ms: {sum}"
            );
        }
        assert_eq!(p.errors().horizons.len(), 2);
    }

    /// Nothing moves: the gestures a hand can start from here, every one
    /// of the ten, the still pose the likeliest, the same frame after
    /// frame. No horizons, nothing.
    #[test]
    fn a_still_camera_sends_the_gestures_it_can_start() {
        let mut p = Predictor::new(PredictConfig::default());
        let c = pose_at(0.0, [0.0; 5]).camera(0.6);
        let mut frames = Vec::new();
        for i in 0..60 {
            frames.push(p.frame(f64::from(i) / 60.0, &c, Future::Interactive));
        }
        assert_eq!(p.source(), Source::Still);
        let last = frames.last().expect("frames");
        for ms in [200, 500, 1000] {
            let at: Vec<&PosePrediction> = last.iter().filter(|a| a.at.0 / 1000 == ms).collect();
            assert_eq!(at[0].motion, "hold", "{ms} ms");
            for g in crate::forecast::GESTURES.iter().flatten() {
                let w = at
                    .iter()
                    .find(|a| a.motion == *g)
                    .map_or(0, |a| a.weight_permille);
                assert!(w >= 5 && w < at[0].weight_permille, "{ms} ms {g}: {w}");
            }
        }
        let key = |v: &[PosePrediction]| -> Vec<(Micros, &'static str, u16)> {
            v.iter()
                .map(|a| (a.at, a.motion, a.weight_permille))
                .collect()
        };
        assert_eq!(key(&frames[30]), key(last));
        let mut none = Predictor::new(PredictConfig {
            horizons_s: Vec::new(),
            ..PredictConfig::default()
        });
        let mut t = 0.0;
        while t < 1.0 {
            let c = pose_at(t, [800.0, 0.0, 0.0, 0.0, 0.0]).camera(0.6);
            assert!(none.frame(t, &c, Future::Interactive).is_empty());
            t += 1.0 / 60.0;
        }
    }

    /// The probabilities: a hand's instant sums to Laplace's survival, a
    /// known future decays with its interruption, a replay is certain.
    #[test]
    fn the_probabilities_decay_with_the_horizon() {
        let mut p = Predictor::new(PredictConfig::default());
        let mut t = 0.0;
        let mut last = Vec::new();
        while t < 1.0 {
            let c = pose_at(t, [800.0, 0.0, 0.0, 0.0, 0.0]).camera(0.6);
            last = p.frame(t, &c, Future::Interactive);
            t += 1.0 / 60.0;
        }
        assert_eq!(p.source(), Source::Interactive);
        // e^(−τ/1.9): 900, 769, 591, within the gestures' floor.
        for (ms, survival) in [(200, 900.0), (500, 769.0), (1000, 591.0)] {
            let sum: f64 = last
                .iter()
                .filter(|a| a.at.0 / 1000 == ms)
                .map(|a| f64::from(a.weight_permille))
                .sum();
            // The floor lifts at most the ten single gestures.
            assert!(
                sum >= survival - 5.0 && sum <= survival + 10.0 * 5.0 + 5.0,
                "{ms} ms: {sum}"
            );
        }
        let still = pose_at(0.0, [0.0; 5]).camera(0.6);
        let f = |_: f64| Some(still);
        let known: Vec<u16> = p
            .frame(t, &still, Future::Known(&f))
            .iter()
            .map(|a| a.weight_permille)
            .collect();
        assert_eq!(known, vec![967, 920, 846]);
        let certain = p.frame(t + 0.1, &still, Future::Certain(&f));
        assert_eq!(
            certain
                .iter()
                .map(|a| a.weight_permille)
                .collect::<Vec<_>>(),
            vec![1000; 3]
        );
        assert!(certain.iter().all(|a| a.exact && a.motion == "path"));
    }

    /// The 28 Nov. lock: a fast pan north near the pole carried on at its
    /// rate put a predicted eye on the pole. Bounded, no predicted pose
    /// passes the latitude bound, nor the fastest pan, nor the height's.
    #[test]
    fn no_predicted_pose_leaves_its_bounds() {
        let c = PredictConfig::default();
        let mut m = MotionModel::new(c.clone());
        let start = Geodetic {
            lon: 0.3,
            lat: 88.5_f64.to_radians(),
            height: 100.0,
        };
        let mut t = 0.0;
        while t <= 0.5 {
            // 300 km/s north at 100 m: a thousand times the fastest pan,
            // and a zoom in to nothing.
            let g = offset(start, 0.0, 300_000.0 * t);
            m.observe(
                t,
                Pose {
                    lat: g.lat.min(89.999_f64.to_radians()),
                    lon: g.lon,
                    height: 100.0 * (-8.0 * t).exp(),
                    heading: 0.0,
                    pitch: 0.8,
                },
            );
            t += 1.0 / 60.0;
        }
        let max_lat = c.max_lat_deg.to_radians();
        for tau in [0.2, 0.5, 1.0, 30.0] {
            let (mean, _) = m.predict(tau).expect("a prediction");
            assert!(mean.lat.abs() <= max_lat + 1e-12, "{tau}: {mean:?}");
            assert!(mean.height >= c.min_height_m, "{tau}: {mean:?}");
            for (_, p) in m.fan(tau).expect("a fan") {
                assert!(p.lat.abs() <= max_lat + 1e-12, "{tau}: {p:?}");
                assert!(p.height >= c.min_height_m, "{tau}: {p:?}");
                assert!((0.0..=std::f64::consts::FRAC_PI_2).contains(&p.pitch));
            }
        }
    }
}
