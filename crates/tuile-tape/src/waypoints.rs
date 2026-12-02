// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A camera flown through waypoints: the curve, the look and the speed made
//! from them.
//!
//! Each [`Waypoint`] is a place, a look (a heading and a pitch) and, if it
//! states one, a speed. From them:
//!
//! - **The curve** goes through every place, without a corner. It is a
//!   cubic Hermite in the chord length between the places, built as a
//!   travelling's chord is ([`crate::travel`]): the feet of the places on
//!   the ellipsoid are interpolated, each point of that curve is brought back
//!   onto the ellipsoid, and the height over it is interpolated beside. The
//!   feet take Bessel's slopes ([`bessel_slopes`]), the same curve whatever
//!   the axes; the height takes monotone ones ([`monotone_slopes`]), so a
//!   level run between two places of one height stays level and the curve
//!   never goes under the lower of two neighbouring places. Two waypoints
//!   make a straight travelling, on exactly a travelling's chord.
//! - **The look** goes through each waypoint's heading and pitch, as
//!   monotone cubics of the distance flown: a heading held between two
//!   waypoints is held exactly, a turn never swings past either end, and
//!   the look from a place does not depend on how fast the camera gets
//!   there. Headings turn the short way; half a turn between two
//!   neighbours has no short way and is refused.
//! - **The speed** goes from each stated speed to the next as half a cosine
//!   in time, as a travelling's ease does: the acceleration is zero at each
//!   speed, so neither the speed nor the acceleration jumps. Between two
//!   speeds the mean is theirs, so a leg lasts its length over their mean,
//!   and the whole way lasts its *natural* duration. The film lasts the
//!   duration asked for, rounded to whole frames: every speed is multiplied
//!   by one factor, natural over asked ([`Plan::speed_scale`]), which keeps
//!   their ratios — slow, faster, at rest. Asked for its natural duration
//!   ([`Length::Natural`]), the stated speeds hold to half a frame.
//!
//! The first and the last waypoints state a speed, zero for a camera at
//! rest; the others may, and if they do, a speed above zero: a camera does
//! not stop on its way. A waypoint without a speed shapes the curve and the
//! look, and the speed goes on from the key before it to the key after.
//!
//! Positions, distances and times are f64 throughout.

use std::f64::consts::PI;

use glam::DVec3;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};

use crate::follow::{Follow, Ground};

use crate::path::{bessel_slopes, monotone_slopes, Hermite};
use crate::travel::{heading, numbers, pitched, up_at, Place, MAX_ANGLE_DEG, MAX_FRAMES};
use crate::{Clock, Frame};

/// How a command line writes a waypoint.
const WAYPOINT_WORDS: &str =
    "a waypoint is <lon>,<lat>,<height|agl=height>:<heading>,<pitch>[:<speed>]";

/// A place the camera goes through, how it looks there, and how fast it
/// goes if that is stated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Waypoint {
    /// Where it is. Its height is over the ellipsoid, and is not read when
    /// [`Self::agl_m`] states one over the ground.
    pub place: Place,
    /// The height over the ground, metres, in place of the place's height
    /// over the ellipsoid: resolved against a ground by
    /// [`WaypointPath::plan_over`]. A path states one for every waypoint or
    /// for none. Over a ground, the stated speeds are ground speeds, over the
    /// path as flown at sea level.
    pub agl_m: Option<f64>,
    /// Degrees from north through east.
    pub heading_deg: f64,
    /// Degrees over the horizon (below it, negative), within ±90.
    pub pitch_deg: f64,
    /// Metres a second, before [`Plan::speed_scale`].
    pub speed: Option<f64>,
}

impl Waypoint {
    /// As a command line writes it: `<lon>,<lat>,<height>:<heading>,<pitch>`,
    /// then `:<speed>` if it states one. The height is metres over the
    /// ellipsoid, or `agl=<metres>` over the ground.
    pub fn parse(text: &str) -> Result<Self, String> {
        let words: Vec<&str> = text.split(':').collect();
        let (place, look, speed) = match words.as_slice() {
            [place, look] => (place, look, None),
            [place, look, speed] => (place, look, Some(numbers(speed, 1)?[0])),
            _ => return Err(format!("{WAYPOINT_WORDS}, not {text}")),
        };
        let look = numbers(look, 2)?;
        let (place, agl_m) = match place.rsplit_once(',') {
            Some((lon_lat, height)) if height.trim().starts_with("agl=") => {
                let agl = numbers(&height.trim()["agl=".len()..], 1)?[0];
                let place = Place::parse(&format!("{lon_lat},0"))?;
                (place, Some(agl))
            }
            _ => (Place::parse(place)?, None),
        };
        Ok(Self {
            place,
            agl_m,
            heading_deg: look[0],
            pitch_deg: look[1],
            speed,
        })
    }

    /// What is wrong with the `index`th waypoint, by itself.
    fn check(&self, index: usize) -> Result<(), String> {
        let what = format!("waypoint {index}");
        self.place.check(&what)?;
        if let Some(agl) = self.agl_m {
            if !(agl.is_finite() && agl >= 0.0) {
                return Err(format!(
                    "{what}: a height over the ground is metres, zero or more, not {agl}"
                ));
            }
        }
        if !self.heading_deg.is_finite() {
            return Err(format!("{what}: not a heading: {}", self.heading_deg));
        }
        if !(self.pitch_deg.is_finite() && self.pitch_deg.abs() <= 90.0) {
            return Err(format!(
                "{what}: a pitch is within ±90°, not {}",
                self.pitch_deg
            ));
        }
        match self.speed {
            Some(speed) if !(speed.is_finite() && speed >= 0.0) => {
                Err(format!("{what}: a speed is a number of m/s, not {speed}"))
            }
            _ => Ok(()),
        }
    }

    /// Its foot on the ellipsoid, ECEF metres.
    fn foot(&self) -> DVec3 {
        Place {
            height_m: 0.0,
            ..self.place
        }
        .ecef()
    }
}

/// How long the film lasts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    /// Seconds of film, rounded to whole frames.
    Seconds(f64),
    /// The way's natural duration at its stated speeds, rounded to whole
    /// frames.
    Natural,
}

impl Length {
    /// As a command line writes it: seconds, or `natural`.
    pub fn parse(text: &str) -> Result<Self, String> {
        if text == "natural" {
            return Ok(Self::Natural);
        }
        text.parse::<f64>()
            .map(Self::Seconds)
            .map_err(|_| format!("a length is seconds or natural, not {text}"))
    }
}

/// A camera path through waypoints, as its maker states it.
#[derive(Debug, Clone, PartialEq)]
pub struct WaypointPath {
    pub waypoints: Vec<Waypoint>,
    pub length: Length,
    /// Frames a second of film.
    pub fps: f64,
    /// The vertical field of view, degrees.
    pub fovy_deg: f64,
    /// The first frame's instant, Unix seconds UTC, if the film is to be lit
    /// by its hour: a second of sky for each second of film.
    pub start_utc: Option<f64>,
}

impl WaypointPath {
    /// The instants of the frames, if it is lit by its hour.
    pub fn clock(&self) -> Option<Clock> {
        self.start_utc.map(|start_utc| Clock {
            start_utc,
            seconds_per_frame: 1.0 / self.fps,
        })
    }

    /// What is wrong with it, if anything — except what only the measured
    /// curve tells, which [`Self::plan`] refuses.
    pub fn check(&self) -> Result<(), String> {
        if !(self.fps.is_finite() && self.fps > 0.0) {
            return Err(format!("a path has frames a second, not {}", self.fps));
        }
        if !(self.fovy_deg > 0.0 && self.fovy_deg < 180.0) {
            return Err(format!("not a field of view: {}°", self.fovy_deg));
        }
        if let Length::Seconds(seconds) = self.length {
            if !(seconds.is_finite() && seconds > 0.0) {
                return Err(format!("a path lasts some seconds, not {seconds}"));
            }
        }
        if self.waypoints.len() < 2 {
            return Err("a path has two waypoints at least".to_owned());
        }
        for (index, waypoint) in self.waypoints.iter().enumerate() {
            waypoint.check(index)?;
        }
        self.check_legs()?;
        self.check_speeds()
    }

    /// Two neighbouring waypoints are two places, not too far apart for
    /// their chord, and do not turn half round.
    fn check_legs(&self) -> Result<(), String> {
        for (i, pair) in self.waypoints.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            if a.place.ecef() == b.place.ecef() {
                return Err(format!("waypoints {i} and {} are one place", i + 1));
            }
            let angle = a.foot().angle_between(b.foot()).to_degrees();
            if angle > MAX_ANGLE_DEG {
                return Err(format!(
                    "waypoints {i} and {} are {angle:.2}° apart at the Earth's centre: a leg \
                     is at most {MAX_ANGLE_DEG}°",
                    i + 1
                ));
            }
            if turn(a.heading_deg, b.heading_deg).is_none() {
                return Err(format!(
                    "waypoints {i} and {} look half a turn apart, which has no short way: \
                     put a waypoint between them",
                    i + 1
                ));
            }
        }
        Ok(())
    }

    /// The ends state a speed; between them, a stated speed is above zero;
    /// two neighbouring speeds are not both zero.
    fn check_speeds(&self) -> Result<(), String> {
        let last = self.waypoints.len() - 1;
        for (i, waypoint) in self.waypoints.iter().enumerate() {
            match (waypoint.speed, i == 0 || i == last) {
                (None, true) => {
                    return Err(format!(
                        "waypoint {i}: the first and the last waypoints state a speed"
                    ))
                }
                (Some(speed), false) if speed <= 0.0 => {
                    return Err(format!(
                        "waypoint {i}: a camera does not stop on its way, only the first \
                         and the last waypoints may state a speed of 0"
                    ))
                }
                _ => {}
            }
        }
        let speeds: Vec<f64> = self.waypoints.iter().filter_map(|w| w.speed).collect();
        if speeds.windows(2).any(|w| w[0] + w[1] <= 0.0) {
            return Err(
                "between two speeds of 0 the camera never moves: state a speed \
                        between them"
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// The curve measured and the film timed; what [`Self::check`] refuses
    /// is refused here.
    pub fn plan(&self) -> Result<Plan, String> {
        self.check()?;
        if let Some(i) = self.waypoints.iter().position(|w| w.agl_m.is_some()) {
            return Err(format!(
                "waypoint {i} states a height over the ground, which needs a ground to be \
                 resolved against: the library entry is WaypointPath::plan_over"
            ));
        }
        let curve = Curve::through(&self.waypoints)?;
        Plan::with_curve(self, curve)
    }

    /// The curve measured and the film timed, the heights over the ground
    /// resolved against `ground` as `follow` says ([`crate::follow`]).
    ///
    /// Every waypoint states a height over the ground, at least
    /// [`Follow::clearance_m`]. The path is flown in plan as it would be at
    /// sea level, and its **speeds are ground speeds**, over that track:
    /// the film's time is the track's, so the look-ahead the envelope was
    /// given is exactly [`Follow::lead_s`] of film. Only the height is the
    /// ground's: the envelope of the ground along the way, in time, plus the
    /// height each waypoint states (monotone between them), as a function of
    /// the film's time ([`Plan::camera`]).
    pub fn plan_over(&self, ground: &dyn Ground, follow: &Follow) -> Result<Plan, String> {
        self.check()?;
        follow.check()?;
        let agls = self.heights_over_ground(follow)?;
        // The path at sea level: where the camera is, and when.
        let flat = WaypointPath {
            waypoints: self
                .waypoints
                .iter()
                .map(|w| Waypoint {
                    place: Place {
                        height_m: 0.0,
                        ..w.place
                    },
                    agl_m: None,
                    ..*w
                })
                .collect(),
            ..self.clone()
        };
        let track = flat.plan()?;
        let dt = follow.sample_s.unwrap_or(1.0 / self.fps);
        let seconds = track.duration_s();
        let samples = (seconds / dt).ceil() as usize;
        let at = |i: usize| (i as f64 * dt).min(seconds);
        let mut params = Vec::with_capacity(samples + 1);
        let mut grounds = Vec::with_capacity(samples + 1);
        for i in 0..=samples {
            let (x, eye) = track.ground_track(at(i));
            let here = ecef_to_geodetic(eye);
            let (lon, lat) = (here.lon.to_degrees(), here.lat.to_degrees());
            grounds.push(ground.height(lon, lat).ok_or_else(|| {
                format!(
                    "the ground is not known at {lon:.6}, {lat:.6}, {} s in",
                    at(i)
                )
            })?);
            params.push(x);
        }
        let envelope = crate::follow::envelope(&grounds, dt, follow);
        let agl = Hermite::monotone(&track.curve.knots, &agls);
        let times: Vec<f64> = (0..=samples).map(at).collect();
        let heights: Vec<f64> = envelope
            .iter()
            .zip(&params)
            .map(|(e, &x)| e + agl.at(x))
            .collect();
        let lift = Hermite::new(&times, &heights, &monotone_slopes(&times, &heights));
        Ok(Plan {
            lift: Some(lift),
            ..track
        })
    }

    /// Every waypoint's height over the ground, at least the clearance.
    fn heights_over_ground(&self, follow: &Follow) -> Result<Vec<f64>, String> {
        self.waypoints
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let agl = w.agl_m.ok_or_else(|| {
                    format!("waypoint {i} states a height over the ellipsoid: over a ground, every waypoint states one over it")
                })?;
                if agl < follow.clearance_m {
                    return Err(format!(
                        "waypoint {i}: {agl} m over the ground is under the clearance of {} m",
                        follow.clearance_m
                    ));
                }
                Ok(agl)
            })
            .collect()
    }

    /// [`Self::plan_over`], and every frame's camera.
    pub fn cameras_over(&self, ground: &dyn Ground, follow: &Follow) -> Result<Vec<Frame>, String> {
        Ok(self.plan_over(ground, follow)?.cameras())
    }

    /// Every frame's camera, the first at the first waypoint, the last at
    /// the last.
    pub fn cameras(&self) -> Result<Vec<Frame>, String> {
        Ok(self.plan()?.cameras())
    }
}

/// The turn from heading `from` to heading `to`, the short way, degrees in
/// (−180, 180); none for half a turn, which has two.
fn turn(from: f64, to: f64) -> Option<f64> {
    let turn = (to - from).rem_euclid(360.0);
    if turn == 180.0 {
        None
    } else if turn > 180.0 {
        Some(turn - 360.0)
    } else {
        Some(turn)
    }
}

/// The headings, each its predecessor plus the short turn to it: a heading
/// that interpolates without crossing ±180 the long way.
fn unwrapped_headings(waypoints: &[Waypoint]) -> Vec<f64> {
    let mut headings = vec![waypoints[0].heading_deg];
    for pair in waypoints.windows(2) {
        let before = headings[headings.len() - 1];
        let short = turn(pair[0].heading_deg, pair[1].heading_deg).unwrap_or(180.0);
        headings.push(before + short);
    }
    headings
}

/// The path measured and timed: the camera at any instant of the film.
pub struct Plan {
    curve: Curve,
    /// The curve's parameter, by the distance flown.
    along: Hermite,
    /// Degrees, by the distance flown.
    heading: Hermite,
    pitch: Hermite,
    /// The distance flown at each waypoint, metres.
    arcs: Vec<f64>,
    timing: Timing,
    steps: u32,
    fps: f64,
    fovy: f64,
    /// The height over the ellipsoid by the film's time, when it is not the
    /// curve's: a path over a ground ([`WaypointPath::plan_over`]).
    lift: Option<Hermite>,
}

impl Plan {
    /// The path flown on `curve`, which goes through its waypoints.
    fn with_curve(path: &WaypointPath, curve: Curve) -> Result<Self, String> {
        let legs = curve.resolution(path)?;
        let (table_arcs, table_params) = curve.measure(&legs)?;
        let mut arcs = vec![0.0];
        let mut node = 0;
        for n in &legs {
            node += n;
            arcs.push(table_arcs[node]);
        }
        let keys = speed_keys(&path.waypoints, &arcs);
        let natural = natural_seconds(&keys);
        let steps = steps(path.length, natural, path.fps)?;
        let pitches: Vec<f64> = path.waypoints.iter().map(|w| w.pitch_deg).collect();
        Ok(Self {
            along: Hermite::monotone(&table_arcs, &table_params),
            heading: Hermite::monotone(&arcs, &unwrapped_headings(&path.waypoints)),
            pitch: Hermite::monotone(&arcs, &pitches),
            timing: Timing::new(keys, f64::from(steps) / path.fps),
            curve,
            arcs,
            steps,
            fps: path.fps,
            fovy: path.fovy_deg.to_radians(),
            lift: None,
        })
    }

    /// The parameter of the curve and the eye, `t` seconds into the film.
    fn ground_track(&self, t: f64) -> (f64, DVec3) {
        let x = self.along.at(self.timing.arc_at(t));
        (x, self.curve.at(x))
    }

    /// How many frame intervals the film lasts.
    pub fn steps(&self) -> u32 {
        self.steps
    }

    /// How many frames: one on each end, and the steps between.
    pub fn frames(&self) -> u32 {
        self.steps + 1
    }

    /// How long the film lasts, seconds: [`Self::steps`] frames of `1 / fps`.
    pub fn duration_s(&self) -> f64 {
        f64::from(self.steps) / self.fps
    }

    /// How long the way lasts at its stated speeds, seconds.
    pub fn natural_s(&self) -> f64 {
        self.timing.natural
    }

    /// The factor every stated speed is multiplied by, so that the film
    /// lasts [`Self::duration_s`]: natural over actual duration.
    pub fn speed_scale(&self) -> f64 {
        self.timing.scale
    }

    /// The length of the way, metres.
    pub fn length_m(&self) -> f64 {
        self.arcs[self.arcs.len() - 1]
    }

    /// The distance flown at each waypoint, metres.
    pub fn waypoint_arcs(&self) -> &[f64] {
        &self.arcs
    }

    /// Every frame's camera.
    pub fn cameras(&self) -> Vec<Frame> {
        (0..self.frames())
            .map(|n| self.camera(f64::from(n) / self.fps))
            .collect()
    }

    /// The camera `t` seconds into the film.
    pub fn camera(&self, t: f64) -> Frame {
        let height = self.lift.as_ref().map(|lift| lift.at(t));
        self.frame(self.timing.arc_at(t), height)
    }

    /// The camera once it has flown `arc` metres, on the curve itself: for a
    /// path over a ground, at sea level ([`Self::camera`] lifts it).
    pub fn at_arc(&self, arc: f64) -> Frame {
        self.frame(arc, None)
    }

    /// The camera at `arc` metres, `height` over the ellipsoid if stated.
    fn frame(&self, arc: f64, height: Option<f64>) -> Frame {
        let x = self.along.at(arc);
        let eye = match height {
            Some(height) => self.curve.at_over(x, height),
            None => self.curve.at(x),
        };
        let zenith = up_at(eye);
        let forward = heading(eye, self.heading.at(arc));
        let pitch = self.pitch.at(arc);
        Frame {
            position: eye.to_array(),
            direction: pitched(forward, zenith, pitch).to_array(),
            // The look raised a quarter turn: square to it, in the vertical
            // plane of the heading, and defined straight down too.
            up: pitched(forward, zenith, pitch + 90.0).to_array(),
            fovy: self.fovy,
        }
    }
}

/// The film's frame intervals: its seconds, or the natural ones, by the
/// frame rate, rounded.
fn steps(length: Length, natural: f64, fps: f64) -> Result<u32, String> {
    let seconds = match length {
        Length::Seconds(seconds) => seconds,
        Length::Natural => natural,
    };
    let product = (seconds * fps).round();
    if !product.is_finite() || product < 1.0 {
        return Err(format!(
            "{seconds} s at {fps} fps is {product} frames: a path lasts one frame at least"
        ));
    }
    if product >= f64::from(MAX_FRAMES) {
        return Err(format!(
            "{product} frames is too many: at most {MAX_FRAMES}"
        ));
    }
    Ok(product as u32)
}

/// The waypoints that state a speed: how far along each is, and its speed.
fn speed_keys(waypoints: &[Waypoint], along: &[f64]) -> Vec<(f64, f64)> {
    waypoints
        .iter()
        .zip(along)
        .filter_map(|(w, &at)| w.speed.map(|speed| (at, speed)))
        .collect()
}

/// The seconds from key `a` to key `b`: the speed goes from one to the other
/// as half a cosine, whose mean is their mean.
fn leg_seconds(a: (f64, f64), b: (f64, f64)) -> f64 {
    2.0 * (b.0 - a.0) / (a.1 + b.1)
}

/// The seconds the whole way lasts at the keys' speeds.
fn natural_seconds(keys: &[(f64, f64)]) -> f64 {
    keys.windows(2).map(|w| leg_seconds(w[0], w[1])).sum()
}

/// The share of a leg covered at the share `x` of its time, the speed going
/// from `from` to `to` as half a cosine: the travelling's ease when `from`
/// is zero.
fn covered(x: f64, from: f64, to: f64) -> f64 {
    let ramp = x / 2.0 - (PI * x).sin() / (2.0 * PI);
    (from * x + (to - from) * ramp) / ((from + to) / 2.0)
}

/// When the camera is where: the legs between speed keys, timed.
struct Timing {
    /// How far along each key is, metres, and its stated speed.
    keys: Vec<(f64, f64)>,
    /// Each leg's first instant and its seconds, in the film.
    starts: Vec<f64>,
    seconds: Vec<f64>,
    natural: f64,
    scale: f64,
}

impl Timing {
    /// The keys timed so that the last is reached `duration` seconds in.
    fn new(keys: Vec<(f64, f64)>, duration: f64) -> Self {
        let natural = natural_seconds(&keys);
        let scale = natural / duration;
        let seconds: Vec<f64> = keys
            .windows(2)
            .map(|w| leg_seconds(w[0], w[1]) / scale)
            .collect();
        let mut starts = vec![0.0];
        for leg in &seconds[..seconds.len() - 1] {
            starts.push(starts[starts.len() - 1] + leg);
        }
        Self {
            keys,
            starts,
            seconds,
            natural,
            scale,
        }
    }

    /// How far along the camera is `t` seconds into the film, metres.
    fn arc_at(&self, t: f64) -> f64 {
        let leg = self
            .starts
            .partition_point(|&start| start <= t)
            .saturating_sub(1);
        let (a, b) = (self.keys[leg], self.keys[leg + 1]);
        let x = ((t - self.starts[leg]) / self.seconds[leg]).clamp(0.0, 1.0);
        a.0 + (b.0 - a.0) * covered(x, a.1, b.1)
    }
}

/// The curve through the waypoints' places, by its parameter: the chord
/// length between the places.
struct Curve {
    /// The feet's ECEF coordinates, one cubic each.
    foot: [Hermite; 3],
    /// The height over the ellipsoid.
    height: Hermite,
    /// The parameter at each waypoint.
    knots: Vec<f64>,
}

impl Curve {
    fn through(waypoints: &[Waypoint]) -> Result<Self, String> {
        let mut knots = vec![0.0];
        for pair in waypoints.windows(2) {
            let leg = pair[0].place.ecef().distance(pair[1].place.ecef());
            knots.push(knots[knots.len() - 1] + leg);
        }
        let feet: Vec<DVec3> = waypoints.iter().map(Waypoint::foot).collect();
        let heights: Vec<f64> = waypoints.iter().map(|w| w.place.height_m).collect();
        let foot_slopes: Vec<Vec<f64>> = (0..3)
            .map(|k| {
                let ys: Vec<f64> = feet.iter().map(|f| f[k]).collect();
                bessel_slopes(&knots, &ys)
            })
            .collect();
        let height_slopes = monotone_slopes(&knots, &heights);
        if let Some(i) = (0..waypoints.len())
            .find(|&i| height_slopes[i] == 0.0 && foot_slopes.iter().all(|s| s[i] == 0.0))
        {
            return Err(format!(
                "the curve would stop at waypoint {i}, which goes back the way it came: \
                 move it, or put a waypoint beside it"
            ));
        }
        let foot = [0, 1, 2].map(|k| {
            let ys: Vec<f64> = feet.iter().map(|f| f[k]).collect();
            Hermite::new(&knots, &ys, &foot_slopes[k])
        });
        Ok(Self {
            foot,
            height: Hermite::new(&knots, &heights, &height_slopes),
            knots,
        })
    }

    /// The point at parameter `x`: the feet's curve brought back onto the
    /// ellipsoid, at the height's curve over it.
    fn at(&self, x: f64) -> DVec3 {
        self.at_over(x, self.height.at(x))
    }

    /// The point over the feet's curve at `x`, `height` over the ellipsoid.
    fn at_over(&self, x: f64, height: f64) -> DVec3 {
        let [a, b, c] = &self.foot;
        let foot = DVec3::new(a.at(x), b.at(x), c.at(x));
        geodetic_to_ecef(Geodetic {
            height,
            ..ecef_to_geodetic(foot)
        })
    }

    /// How many intervals each leg is measured in: as many in all as the
    /// film has frames — at its stated speeds over the chords, or as it is
    /// asked to last if that is more — shared by length, one at least.
    fn resolution(&self, path: &WaypointPath) -> Result<Vec<usize>, String> {
        let natural = natural_seconds(&speed_keys(&path.waypoints, &self.knots));
        let seconds = match path.length {
            Length::Seconds(seconds) => seconds.max(natural),
            Length::Natural => natural,
        };
        let frames = (seconds * path.fps).ceil();
        if frames.is_nan() || frames >= f64::from(MAX_FRAMES) {
            return Err(format!(
                "{frames} frames is too many to measure the curve by: at most {MAX_FRAMES}; \
                 are the speeds metres a second?"
            ));
        }
        let total = self.knots[self.knots.len() - 1];
        Ok(self
            .knots
            .windows(2)
            .map(|w| (frames * (w[1] - w[0]) / total).ceil().max(1.0) as usize)
            .collect())
    }

    /// The distance flown along the curve and the parameter, at `legs[j]`
    /// even steps of the parameter over each leg `j`: a table that starts at
    /// zero and has a node on each waypoint.
    fn measure(&self, legs: &[usize]) -> Result<(Vec<f64>, Vec<f64>), String> {
        let mut params = Vec::new();
        for (j, &n) in legs.iter().enumerate() {
            let (a, b) = (self.knots[j], self.knots[j + 1]);
            params.extend((0..n).map(|k| a + (b - a) * k as f64 / n as f64));
        }
        params.push(self.knots[self.knots.len() - 1]);
        let points: Vec<DVec3> = params.iter().map(|&x| self.at(x)).collect();
        let mut arcs = vec![0.0];
        for pair in points.windows(2) {
            let step = pair[0].distance(pair[1]);
            if step.is_nan() || step <= 0.0 {
                return Err("the curve stalls between two waypoints: move one".to_owned());
            }
            arcs.push(arcs[arcs.len() - 1] + step);
        }
        Ok((arcs, params))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::travel::{Look, Pace, Travel};
    use crate::Tape;

    const ORIGIN: (f64, f64) = (1.4430399, 43.6043468);

    /// A place `east`, `north` metres from [`ORIGIN`] on its horizon,
    /// `height` metres over the ellipsoid.
    fn offset(east: f64, north: f64, height: f64) -> Place {
        let (lon, lat) = (ORIGIN.0.to_radians(), ORIGIN.1.to_radians());
        let o = geodetic_to_ecef(Geodetic {
            lon,
            lat,
            height: 0.0,
        });
        let e = DVec3::new(-lon.sin(), lon.cos(), 0.0);
        let n = DVec3::new(-lat.sin() * lon.cos(), -lat.sin() * lon.sin(), lat.cos());
        let g = ecef_to_geodetic(o + e * east + n * north);
        Place {
            lon_deg: g.lon.to_degrees(),
            lat_deg: g.lat.to_degrees(),
            height_m: height,
        }
    }

    fn waypoint(place: Place, heading_deg: f64, pitch_deg: f64, speed: Option<f64>) -> Waypoint {
        Waypoint {
            place,
            agl_m: None,
            heading_deg,
            pitch_deg,
            speed,
        }
    }

    fn path(waypoints: Vec<Waypoint>, length: Length) -> WaypointPath {
        WaypointPath {
            waypoints,
            length,
            fps: 30.0,
            fovy_deg: 50.0,
            start_utc: None,
        }
    }

    /// A shot of the shape the law is for: a slow level travelling on a
    /// square, a rise and a turn by the south, a descent to rest, low.
    fn shot(length: Length) -> WaypointPath {
        let (s, c) = 81.5_f64.to_radians().sin_cos();
        path(
            vec![
                waypoint(offset(0.0, 0.0, 198.5), 81.5, 0.0, Some(2.42)),
                waypoint(offset(14.0 * s, 14.0 * c, 198.5), 81.5, 0.0, Some(2.42)),
                waypoint(offset(180.0, 40.0, 245.0), 90.0, -10.0, Some(28.0)),
                waypoint(offset(420.0, -150.0, 254.0), 190.0, -15.0, Some(30.0)),
                waypoint(offset(380.0, -500.0, 225.0), 200.0, -8.0, Some(15.0)),
                waypoint(offset(300.0, -700.0, 198.0), 182.0, 0.0, Some(0.0)),
            ],
            length,
        )
    }

    fn at(frame: &Frame) -> DVec3 {
        DVec3::from_array(frame.position)
    }

    /// Heading and pitch of a frame's look, degrees.
    fn look_of(frame: &Frame) -> (f64, f64) {
        let zenith = up_at(at(frame));
        let east = DVec3::Z.cross(zenith).normalize();
        let north = zenith.cross(east);
        let d = DVec3::from_array(frame.direction);
        (
            d.dot(east).atan2(d.dot(north)).to_degrees(),
            d.dot(zenith).asin().to_degrees(),
        )
    }

    /// The difference of two headings, degrees, within ±180.
    fn heading_gap(a: f64, b: f64) -> f64 {
        (a - b + 180.0).rem_euclid(360.0) - 180.0
    }

    /// Two waypoints with one look: every frame on a travelling's chord
    /// between the same places — the eye's vertical meets the chord between
    /// the feet, at the travelling's height there — and looking as asked.
    #[test]
    fn two_waypoints_lie_on_a_travelling_s_chord() {
        let (from, to) = (
            Place {
                lon_deg: 1.0,
                lat_deg: 45.0,
                height_m: 300.0,
            },
            Place {
                lon_deg: 1.01,
                lat_deg: 45.005,
                height_m: 200.0,
            },
        );
        let travel = Travel {
            from,
            to,
            look: Look::Heading {
                heading_deg: 30.0,
                pitch_deg: -10.0,
            },
            seconds: 20.0,
            fps: 30.0,
            pace: Pace::Eased { ease_s: 0.0 },
            fovy_deg: 50.0,
            start_utc: None,
        };
        let way = path(
            vec![
                waypoint(from, 30.0, -10.0, Some(1.0)),
                waypoint(to, 30.0, -10.0, Some(1.0)),
            ],
            Length::Seconds(20.0),
        );
        let foot = |p: Place| Place { height_m: 0.0, ..p }.ecef();
        let (f0, d) = (foot(from), foot(to) - foot(from));
        let cameras = way.cameras().expect("cameras");
        assert_eq!(cameras.len(), 601);
        for (n, camera) in cameras.iter().enumerate() {
            let eye = at(camera);
            let (up, r) = (up_at(eye), eye - f0);
            let along = (d.dot(r) - up.dot(r) * up.dot(d)) / (d.dot(d) - up.dot(d).powi(2));
            let off = eye.distance(travel.at(along));
            assert!(off < 1e-6, "frame {n}: {off} m off the travelling's chord");
            let (heading, pitch) = look_of(camera);
            assert!(
                heading_gap(heading, 30.0).abs() < 1e-9,
                "frame {n}: {heading}"
            );
            assert!((pitch + 10.0).abs() < 1e-9, "frame {n}: {pitch}");
        }
    }

    /// At rest, a cruise, at rest, with the keys where a travelling's ease
    /// ends: the same frames as that travelling, to a tenth of a millimetre.
    /// The speed law is the travelling's ease, generalised.
    ///
    /// Level, because a travelling's cruise is even in its chord's fraction,
    /// not in distance: climbing from 200 to 300 m, its speed changes by
    /// 100 m over the Earth's radius, 1.6e-5, which over a kilometre puts
    /// its frames millimetres from a law even in distance.
    #[test]
    fn rest_cruise_rest_flies_as_a_travelling_does() {
        let travel = Travel {
            from: Place {
                lon_deg: 1.0,
                lat_deg: 45.0,
                height_m: 250.0,
            },
            to: Place {
                lon_deg: 1.01,
                lat_deg: 45.005,
                height_m: 250.0,
            },
            look: Look::Heading {
                heading_deg: 30.0,
                pitch_deg: -10.0,
            },
            seconds: 20.0,
            fps: 30.0,
            pace: Pace::Eased { ease_s: 4.0 },
            fovy_deg: 50.0,
            start_utc: None,
        };
        // The share of the chord covered once the ease is over.
        let eased = (4.0 / 2.0) / (travel.seconds - 4.0);
        let place = |along: f64| {
            let g = ecef_to_geodetic(travel.at(along));
            Place {
                lon_deg: g.lon.to_degrees(),
                lat_deg: g.lat.to_degrees(),
                height_m: g.height,
            }
        };
        let way = path(
            vec![
                waypoint(travel.from, 30.0, -10.0, Some(0.0)),
                waypoint(place(eased), 30.0, -10.0, Some(7.0)),
                waypoint(place(1.0 - eased), 30.0, -10.0, Some(7.0)),
                waypoint(travel.to, 30.0, -10.0, Some(0.0)),
            ],
            Length::Seconds(20.0),
        );
        let (mine, theirs) = (
            way.cameras().expect("path"),
            travel.cameras().expect("travel"),
        );
        assert_eq!(mine.len(), theirs.len());
        for (n, (a, b)) in mine.iter().zip(&theirs).enumerate() {
            let gap = at(a).distance(at(b));
            assert!(gap < 1e-4, "frame {n}: {gap} m from the travelling");
        }
    }

    /// The curve goes through every waypoint, looking as it states there.
    #[test]
    fn the_curve_goes_through_every_waypoint_with_its_look() {
        let way = shot(Length::Natural);
        let plan = way.plan().expect("plan");
        for (i, (w, &arc)) in way.waypoints.iter().zip(plan.waypoint_arcs()).enumerate() {
            let frame = plan.at_arc(arc);
            let off = at(&frame).distance(w.place.ecef());
            assert!(off < 1e-6, "waypoint {i}: {off} m away");
            let (heading, pitch) = look_of(&frame);
            assert!(
                heading_gap(heading, w.heading_deg).abs() < 1e-9,
                "waypoint {i}: heading {heading}, not {}",
                w.heading_deg
            );
            assert!(
                (pitch - w.pitch_deg).abs() < 1e-9,
                "waypoint {i}: pitch {pitch}"
            );
        }
    }

    /// The largest second difference of each of position, heading and pitch
    /// over the frames, between neighbouring frames only.
    fn worst_bends(cameras: &[Frame]) -> [f64; 3] {
        let looks: Vec<(f64, f64)> = cameras.iter().map(look_of).collect();
        let mut worst = [0.0_f64; 3];
        for n in 1..cameras.len() - 1 {
            let p = at(&cameras[n + 1]) - 2.0 * at(&cameras[n]) + at(&cameras[n - 1]);
            let h =
                heading_gap(looks[n + 1].0, looks[n].0) - heading_gap(looks[n].0, looks[n - 1].0);
            let t = looks[n + 1].1 - 2.0 * looks[n].1 + looks[n - 1].1;
            for (k, v) in [p.length(), h.abs(), t.abs()].into_iter().enumerate() {
                worst[k] = worst[k].max(v);
            }
        }
        worst
    }

    /// Nothing steps anywhere: a step in a velocity (of the eye, of the
    /// heading, of the pitch) makes a second difference that halves when
    /// the frame rate doubles; a continuous one, a second difference that
    /// quarters. The shot, filmed at 30 and at 60 frames a second.
    #[test]
    fn no_velocity_steps_anywhere() {
        let slow = shot(Length::Seconds(60.0));
        let fast = WaypointPath {
            fps: 60.0,
            ..slow.clone()
        };
        let (a, b) = (
            worst_bends(&slow.cameras().expect("30 fps")),
            worst_bends(&fast.cameras().expect("60 fps")),
        );
        for (k, what) in ["position", "heading", "pitch"].iter().enumerate() {
            let ratio = b[k] / a[k];
            // Printed, so that a run states the margin under 0.35: about a
            // quarter for a continuous velocity, a half for a step.
            eprintln!("{what}: {ratio} from 30 to 60 fps");
            assert!(
                ratio < 0.35,
                "{what}: {ratio} from 30 to 60 fps ({} then {})",
                a[k],
                b[k]
            );
        }
    }

    /// The speed at a key's instant, measured on the distance flown, m/s.
    fn speed_at(plan: &Plan, t: f64) -> f64 {
        let e = 1e-4;
        (plan.timing.arc_at(t + e) - plan.timing.arc_at(t - e)) / (2.0 * e)
    }

    /// The film lasts what it is asked to, in whole frames, from the first
    /// waypoint to the last; every speed is scaled by one factor, natural
    /// over asked, so at its natural duration the speeds are as stated and
    /// at half of it they are doubled; at rest at the end.
    #[test]
    fn the_speeds_are_scaled_to_the_duration_asked() {
        let natural = shot(Length::Natural).plan().expect("natural").natural_s();
        for (seconds, scale) in [(natural, 1.0), (natural / 2.0, 2.0)] {
            let way = shot(Length::Seconds(seconds));
            let plan = way.plan().expect("plan");
            let steps = (seconds * 30.0).round();
            assert_eq!(f64::from(plan.steps()), steps);
            let expected = plan.natural_s() / (steps / 30.0);
            assert!((plan.speed_scale() - expected).abs() < 1e-12, "{seconds} s");
            assert!(
                (expected - scale).abs() < 0.5 / steps * scale + 1e-6,
                "{seconds} s: speeds × {expected}"
            );
            let cameras = plan.cameras();
            assert_eq!(cameras.len() as f64, steps + 1.0);
            let first = way.waypoints[0].place.ecef();
            let last = way.waypoints[5].place.ecef();
            assert!(at(&cameras[0]).distance(first) < 1e-6, "{seconds} s: first");
            assert!(
                at(&cameras[cameras.len() - 1]).distance(last) < 1e-6,
                "{seconds} s: last"
            );
            for (k, &start) in plan.timing.starts.iter().enumerate().skip(1) {
                let stated = way.waypoints[k].speed.expect("a speed");
                let measured = speed_at(&plan, start);
                assert!(
                    (measured / (stated * expected) - 1.0).abs() < 1e-6,
                    "{seconds} s, waypoint {k}: {measured} m/s for {stated} × {expected}"
                );
            }
            let n = cameras.len();
            let step = |i: usize| at(&cameras[i + 1]).distance(at(&cameras[i]));
            assert!(step(n - 2) < 1e-3 * step(n / 2), "{seconds} s: not at rest");
        }
    }

    /// Asked for its natural duration, the film keeps the stated speeds to
    /// half a frame: its slow travelling at 2.42 m/s is filmed at 2.42 m/s.
    #[test]
    fn at_its_natural_duration_the_speeds_hold() {
        let plan = shot(Length::Natural).plan().expect("plan");
        let steps = f64::from(plan.steps());
        assert_eq!(steps, (plan.natural_s() * 30.0).round());
        assert!(
            (plan.speed_scale() - 1.0).abs() <= 0.5 / steps,
            "{}",
            plan.speed_scale()
        );
        let cameras = plan.cameras();
        let first = at(&cameras[1]).distance(at(&cameras[0])) * 30.0;
        assert!(
            (first - 2.42).abs() < 2.42 * 1e-3,
            "{first} m/s on the square"
        );
    }

    /// A level run between two waypoints of one height and one look stays
    /// level and holds its look, exactly: no dip under the square before
    /// the rise, no swing of the heading before the turn.
    #[test]
    fn a_level_run_stays_level_and_holds_its_look() {
        let way = shot(Length::Natural);
        let plan = way.plan().expect("plan");
        let end = plan.waypoint_arcs()[1];
        for k in 0..=1000 {
            let frame = plan.at_arc(end * f64::from(k) / 1000.0);
            let height = ecef_to_geodetic(at(&frame)).height;
            assert!((height - 198.5).abs() < 1e-6, "{k}: {height} m");
            let (heading, pitch) = look_of(&frame);
            assert!(
                heading_gap(heading, 81.5).abs() < 1e-9,
                "{k}: heading {heading}"
            );
            assert!(pitch.abs() < 1e-9, "{k}: pitch {pitch}");
        }
    }

    /// From 170° to −170° the heading goes through 180°, not through 0°.
    #[test]
    fn headings_turn_the_short_way() {
        let way = path(
            vec![
                waypoint(offset(0.0, 0.0, 200.0), 170.0, 0.0, Some(5.0)),
                waypoint(offset(0.0, 100.0, 200.0), -170.0, 0.0, Some(5.0)),
            ],
            Length::Natural,
        );
        let cameras = way.cameras().expect("cameras");
        let (heading, _) = look_of(&cameras[cameras.len() / 2]);
        assert!(heading_gap(heading, 180.0).abs() < 1.0, "{heading}");
        assert_eq!(turn(170.0, -170.0), Some(20.0));
        assert_eq!(turn(-170.0, 170.0), Some(-20.0));
        assert_eq!(turn(10.0, 190.0), None);
    }

    /// The same path writes the same bytes.
    #[test]
    fn the_same_path_writes_the_same_bytes() {
        let dir = tempfile::tempdir().expect("dir");
        let write = |name: &str| {
            let file = dir.path().join(name);
            let mut tape = Tape::recording(&file).expect("tape");
            for camera in shot(Length::Natural).cameras().expect("cameras") {
                tape.push(camera);
            }
            tape.finish().expect("finish");
            std::fs::read(file).expect("read")
        };
        let (a, b) = (write("a.mcap"), write("b.mcap"));
        assert!(!a.is_empty());
        assert!(a == b, "two writes of one path differ");
    }

    /// The words a command line uses, and what is refused.
    #[test]
    fn waypoints_are_read_from_words_and_wrong_paths_refused() {
        let w = Waypoint::parse("1.4430399,43.6043468,198.5:81.5,0:2.42").expect("parsed");
        assert_eq!(
            (w.heading_deg, w.pitch_deg, w.speed),
            (81.5, 0.0, Some(2.42))
        );
        assert_eq!(
            Waypoint::parse("1,45,100:90,-5").expect("parsed").speed,
            None
        );
        for wrong in [
            "1,45,100",
            "1,45:90,0",
            "1,45,100:90",
            "1,45,100:90,0:1:2",
            "1,45,100:x,0",
        ] {
            assert!(Waypoint::parse(wrong).is_err(), "{wrong}");
        }
        let w = Waypoint::parse("0.5,42.7,agl=120:90,-5:40").expect("parsed");
        assert_eq!(
            (w.agl_m, w.place.lon_deg, w.place.lat_deg),
            (Some(120.0), 0.5, 42.7)
        );
        assert_eq!(w.speed, Some(40.0));
        assert!(Waypoint::parse("0.5,42.7,agl=x:90,-5").is_err());
        assert_eq!(Length::parse("natural"), Ok(Length::Natural));
        assert_eq!(Length::parse("12.5"), Ok(Length::Seconds(12.5)));
        assert!(Length::parse("long").is_err());
        let good = shot(Length::Natural);
        assert!(good.check().is_ok());
        let with = |f: &dyn Fn(&mut WaypointPath)| {
            let mut p = good.clone();
            f(&mut p);
            p
        };
        for (why, wrong) in [
            ("one waypoint", with(&|p| p.waypoints.truncate(1))),
            ("no end speed", with(&|p| p.waypoints[5].speed = None)),
            ("a stop", with(&|p| p.waypoints[2].speed = Some(0.0))),
            (
                "a negative speed",
                with(&|p| p.waypoints[0].speed = Some(-1.0)),
            ),
            (
                "one place twice",
                with(&|p| p.waypoints[1].place = p.waypoints[0].place),
            ),
            ("half a turn", with(&|p| p.waypoints[1].heading_deg = 261.5)),
            (
                "a pitch past the vertical",
                with(&|p| p.waypoints[3].pitch_deg = 91.0),
            ),
            ("no seconds", with(&|p| p.length = Length::Seconds(0.0))),
            ("no field", with(&|p| p.fovy_deg = 180.0)),
            (
                "rest to rest",
                path(
                    vec![
                        waypoint(offset(0.0, 0.0, 200.0), 0.0, 0.0, Some(0.0)),
                        waypoint(offset(0.0, 100.0, 200.0), 0.0, 0.0, Some(0.0)),
                    ],
                    Length::Natural,
                ),
            ),
        ] {
            assert!(wrong.check().is_err(), "{why}");
            assert!(wrong.cameras().is_err(), "{why}");
        }
    }
}
