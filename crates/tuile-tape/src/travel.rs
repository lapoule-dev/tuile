// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A travelling: the camera carried in a straight line from one point to
//! another, at rest at both ends.
//!
//! The line is straight in plan — the chord between the two points' feet on
//! the ellipsoid, each of its points brought back onto the ellipsoid — and
//! the height goes from the first point's to the second's in proportion to
//! the fraction of the chord covered (not of the ground: the two differ by
//! less than 1 % up to [`MAX_ANGLE_DEG`], which is why a longer travel is
//! refused by [`Travel::check`], and why, near the antipodes, where the
//! chord goes through the Earth's centre, it could not be carried at all).
//! Heights are over the WGS84 ellipsoid, as every tape of this crate states
//! them: a tape knows no terrain.
//!
//! How it moves along is its [`Pace`]: either it starts at rest, gathers
//! speed over an ease, travels at a constant speed, and slows to rest over
//! the same time at the end, its speed following half a cosine up and
//! down; or it arrives — fastest on its first frame, slowing all along to
//! rest on its last, by one law. Either way neither the speed nor the
//! position jumps anywhere along the way.
//!
//! The frames are `1 / fps` apart, so that the tape's clock is exact, and a
//! travelling lasts a whole number of them: its duration is rounded to
//! `round(seconds × fps)` steps ([`Travel::steps`]), its effective duration
//! is `steps / fps` ([`Travel::duration_s`]) — the one the easing and the
//! clock run on — and the last of its `steps + 1` frames is exactly at the
//! end.
//!
//! Where it looks ([`Look`]) is held in the local frame of where it is: a
//! heading and a pitch over the horizon, ahead along the travel, or a
//! point it keeps in the middle of the picture.
//!
//! Everything is f64: the positions are ECEF metres, and a picture taken a
//! few hundred metres from a façade cannot afford a single-precision
//! centimetre.

use glam::DVec3;
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef, Geodetic};

use crate::{Clock, Frame};

/// The longest travel, as the angle at the Earth's centre between the two
/// feet, degrees (about 1 100 km): the camera is carried along the chord, so
/// its ground speed is `cos²(angle / 2)` of its cruise at the ends against
/// the middle, 0.992 at this angle, and the chord's middle is the Earth's
/// centre at 180°.
pub const MAX_ANGLE_DEG: f64 = 10.0;

/// The most frames a travel may have: about nine hours at 30 fps.
pub const MAX_FRAMES: u32 = 1_000_000;

/// A place: degrees of longitude and latitude, metres over the ellipsoid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub lon_deg: f64,
    pub lat_deg: f64,
    pub height_m: f64,
}

impl Place {
    /// `what` names it in the error: finite, a latitude within ±90°.
    pub(crate) fn check(&self, what: &str) -> Result<(), String> {
        let finite =
            self.lon_deg.is_finite() && self.lat_deg.is_finite() && self.height_m.is_finite();
        if !finite || self.lat_deg.abs() > 90.0 {
            return Err(format!(
                "{what}: a latitude is within ±90° and every number finite, not {self:?}"
            ));
        }
        Ok(())
    }

    /// As a command line writes it: `<lon>,<lat>,<height>`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let numbers = numbers(text, 3)?;
        Ok(Self {
            lon_deg: numbers[0],
            lat_deg: numbers[1],
            height_m: numbers[2],
        })
    }

    /// Its ECEF position, metres.
    pub fn ecef(&self) -> DVec3 {
        geodetic_to_ecef(Geodetic {
            lon: self.lon_deg.to_radians(),
            lat: self.lat_deg.to_radians(),
            height: self.height_m,
        })
    }
}

/// Where the camera looks, held in the local frame of where it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Look {
    /// Along the travel, `pitch_deg` over the horizon (below it, negative).
    Ahead { pitch_deg: f64 },
    /// `heading_deg` from north through east, `pitch_deg` over the horizon.
    Heading { heading_deg: f64, pitch_deg: f64 },
    /// At a place, held in the middle of the picture.
    At(Place),
}

impl Look {
    /// As a command line writes it: `ahead:<pitch>`,
    /// `heading:<heading>,<pitch>` or `at:<lon>,<lat>,<height>`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (kind, rest) = text
            .split_once(':')
            .ok_or_else(|| format!("a look is ahead:, heading: or at:, not {text}"))?;
        match kind {
            "ahead" => Ok(Self::Ahead {
                pitch_deg: numbers(rest, 1)?[0],
            }),
            "heading" => {
                let n = numbers(rest, 2)?;
                Ok(Self::Heading {
                    heading_deg: n[0],
                    pitch_deg: n[1],
                })
            }
            "at" => Ok(Self::At(Place::parse(rest)?)),
            other => Err(format!("a look is ahead:, heading: or at:, not {other}:")),
        }
    }
}

/// `count` numbers separated by commas.
pub(crate) fn numbers(text: &str, count: usize) -> Result<Vec<f64>, String> {
    let numbers: Vec<f64> = text
        .split(',')
        .map(|n| {
            n.trim()
                .parse::<f64>()
                .map_err(|_| format!("not a number: {n}"))
        })
        .collect::<Result<_, _>>()?;
    if numbers.len() != count || numbers.iter().any(|n| !n.is_finite()) {
        return Err(format!("{count} numbers were expected: {text}"));
    }
    Ok(numbers)
}

/// A travelling, as its maker states it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Travel {
    pub from: Place,
    pub to: Place,
    pub look: Look,
    /// How long it lasts, seconds of film, rounded to a whole number of
    /// frames ([`Self::duration_s`]).
    pub seconds: f64,
    /// Frames a second of film.
    pub fps: f64,
    /// How it moves along the line.
    pub pace: Pace,
    /// The vertical field of view, degrees.
    pub fovy_deg: f64,
    /// The first frame's instant, Unix seconds UTC, if the film is to be
    /// lit by its hour: the frames that follow it are a second of film
    /// apart for each second, the travelling filmed as it happens.
    pub start_utc: Option<f64>,
}

impl Travel {
    /// How many frame intervals it lasts: `seconds × fps`, rounded.
    /// Saturates; [`Self::check`] refuses what is beyond [`MAX_FRAMES`].
    pub fn steps(&self) -> u32 {
        (self.seconds * self.fps).round() as u32
    }

    /// How long it really lasts, seconds: [`Self::steps`] frames of
    /// `1 / fps`. The easing and the clock run on it.
    pub fn duration_s(&self) -> f64 {
        f64::from(self.steps()) / self.fps
    }

    /// How many frames: one on each end, and the steps between. Saturates
    /// rather than overflows.
    pub fn frames(&self) -> u32 {
        self.steps().saturating_add(1)
    }

    /// The instants of the frames, if it is lit by its hour.
    pub fn clock(&self) -> Option<Clock> {
        self.start_utc.map(|start_utc| Clock {
            start_utc,
            seconds_per_frame: 1.0 / self.fps,
        })
    }

    /// What is wrong with it, if anything.
    pub fn check(&self) -> Result<(), String> {
        if !(self.seconds.is_finite() && self.seconds > 0.0) {
            return Err(format!(
                "a travelling lasts some seconds, not {}",
                self.seconds
            ));
        }
        if !(self.fps.is_finite() && self.fps > 0.0) {
            return Err(format!(
                "a travelling has frames a second, not {}",
                self.fps
            ));
        }
        match self.pace {
            Pace::Eased { ease_s } => {
                if !(ease_s.is_finite() && (0.0..=self.seconds / 2.0).contains(&ease_s)) {
                    return Err(format!(
                        "a travelling eases over at most half its {} s, not {ease_s}",
                        self.seconds
                    ));
                }
            }
            Pace::Arriving { power } => {
                if !(power.is_finite() && power > 1.0) {
                    return Err(format!(
                        "an arrival slows by a power above one, not {power}"
                    ));
                }
            }
        }
        if !(self.fovy_deg > 0.0 && self.fovy_deg < 180.0) {
            return Err(format!("not a field of view: {}°", self.fovy_deg));
        }
        // Frames are 1/fps apart (the clock's); the duration is rounded to
        // a whole number of them, at least one.
        let product = self.seconds * self.fps;
        if !product.is_finite() || product.round() < 1.0 {
            return Err(format!(
                "{} s at {} fps is {product} frames: a travelling lasts at least one frame",
                self.seconds, self.fps
            ));
        }
        if product.round() >= f64::from(MAX_FRAMES) {
            return Err(format!(
                "{product} frames is too many: at most {MAX_FRAMES} frames"
            ));
        }
        for (name, place) in [("from", self.from), ("to", self.to)] {
            place.check(name)?;
        }
        match self.look {
            Look::Ahead { pitch_deg } | Look::Heading { pitch_deg, .. } => {
                if !(pitch_deg.is_finite() && pitch_deg.abs() <= 90.0) {
                    return Err(format!("a pitch is within ±90°, not {pitch_deg}°"));
                }
                if let Look::Heading { heading_deg, .. } = self.look {
                    if !heading_deg.is_finite() {
                        return Err(format!("not a heading: {heading_deg}"));
                    }
                }
            }
            Look::At(place) => place.check("look at")?,
        }
        let angle = self.angle_deg();
        if angle > MAX_ANGLE_DEG {
            return Err(format!(
                "the two places are {angle:.2}° apart at the Earth's centre: a travelling \
                 is carried along the chord, whose ground speed is uneven and which goes \
                 through the centre at 180°, so it is at most {MAX_ANGLE_DEG}°"
            ));
        }
        Ok(())
    }

    /// The angle at the Earth's centre between the two feet, degrees.
    fn angle_deg(&self) -> f64 {
        let foot = |p: Place| Place { height_m: 0.0, ..p }.ecef();
        foot(self.from).angle_between(foot(self.to)).to_degrees()
    }

    /// Every frame's camera, the first at [`Self::from`], the last at
    /// [`Self::to`]; what [`Self::check`] refuses is refused here.
    pub fn cameras(&self) -> Result<Vec<Frame>, String> {
        self.check()?;
        Ok((0..self.frames())
            .map(|n| self.camera(f64::from(n) / self.fps))
            .collect())
    }

    /// The camera `t` seconds into the film.
    pub fn camera(&self, t: f64) -> Frame {
        let total = self.duration_s();
        let along = self.pace.along(t.clamp(0.0, total), total);
        let eye = self.at(along);
        let zenith = up_at(eye);
        let ahead = horizontal(self.to.ecef() - self.from.ecef(), zenith);
        let direction = match self.look {
            Look::Ahead { pitch_deg } => pitched(ahead, zenith, pitch_deg),
            Look::Heading {
                heading_deg,
                pitch_deg,
            } => pitched(heading(eye, heading_deg), zenith, pitch_deg),
            Look::At(place) => (place.ecef() - eye).normalize(),
        };
        let up = upright(direction, zenith, ahead);
        Frame {
            position: eye.to_array(),
            direction: direction.to_array(),
            up: up.to_array(),
            fovy: self.fovy_deg.to_radians(),
        }
    }

    /// The point a fraction `along` of the chord, 0 to 1.
    pub(crate) fn at(&self, along: f64) -> DVec3 {
        let foot = |p: Place| Place { height_m: 0.0, ..p }.ecef();
        let chord = foot(self.from).lerp(foot(self.to), along);
        let ground = ecef_to_geodetic(chord);
        geodetic_to_ecef(Geodetic {
            height: self.from.height_m + (self.to.height_m - self.from.height_m) * along,
            ..ground
        })
    }
}

/// How a travelling moves along its line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pace {
    /// At rest at both ends: it gathers speed over `ease_s` seconds,
    /// holds it, and comes to rest over as many ([`eased`]).
    Eased { ease_s: f64 },
    /// An arrival: fastest on the first frame, then slowing all along, by
    /// one law, to rest on the last ([`arriving`]). The higher the power,
    /// the more of the way is covered early and the longer the slow end.
    Arriving { power: f64 },
}

impl Pace {
    /// The fraction of the way covered `t` seconds into `total`.
    pub fn along(self, t: f64, total: f64) -> f64 {
        match self {
            Pace::Eased { ease_s } => eased(t, total, ease_s),
            Pace::Arriving { power } => arriving(t, total, power),
        }
    }
}

/// The fraction of the way covered `t` seconds into an arrival of `total`
/// seconds: `1 − (1 − t/total)^power`. Its speed, `power/total ·
/// (1 − t/total)^(power − 1)` of the way a second, is highest at the start
/// and falls continuously to nought at the end.
pub fn arriving(t: f64, total: f64, power: f64) -> f64 {
    1.0 - (1.0 - (t / total).clamp(0.0, 1.0)).powf(power)
}

/// The fraction of the way covered `t` seconds into a travel of `total`
/// seconds that gathers speed and comes to rest over `ease` seconds each:
/// the speed rises as half a cosine, holds, and falls as half a cosine.
///
/// Guarded as [`Travel::check`] is, by clamping: `t` within `0..=total`,
/// `ease` within `0..=total / 2` (above it the two halves would not meet),
/// and a `total` that is not positive is a travel that has arrived (1).
pub fn eased(t: f64, total: f64, ease: f64) -> f64 {
    if total.is_nan() || total <= 0.0 {
        return 1.0;
    }
    let t = t.clamp(0.0, total);
    let ease = ease.min(total / 2.0);
    if ease <= 0.0 {
        return t / total;
    }
    // At unit cruising speed: half the ease is lost at each end.
    let covered = |t: f64| {
        if t < ease {
            t / 2.0 - ease / (2.0 * std::f64::consts::PI) * (std::f64::consts::PI * t / ease).sin()
        } else {
            ease / 2.0 + (t - ease)
        }
    };
    let length = total - ease;
    if t <= total / 2.0 {
        covered(t) / length
    } else {
        1.0 - covered(total - t) / length
    }
}

/// The local vertical at `p`: the ellipsoid's normal.
pub(crate) fn up_at(p: DVec3) -> DVec3 {
    let g = ecef_to_geodetic(p);
    DVec3::new(
        g.lat.cos() * g.lon.cos(),
        g.lat.cos() * g.lon.sin(),
        g.lat.sin(),
    )
}

/// `v` laid on the horizon of `zenith`, unit; north when it has no
/// horizontal part: when it is under a millionth of `v`'s own length, it is
/// the rounding of a vertical `v`, which would otherwise decide a heading.
fn horizontal(v: DVec3, zenith: DVec3) -> DVec3 {
    let flat = v - zenith * v.dot(zenith);
    if flat.length() <= FLAT * v.length() {
        return north(zenith);
    }
    flat.try_normalize().unwrap_or_else(|| north(zenith))
}

/// The share of a vector's length below which what is left of it on the
/// horizon is rounding, not a direction.
const FLAT: f64 = 1e-6;

/// North on the horizon of `zenith`.
fn north(zenith: DVec3) -> DVec3 {
    let east = DVec3::Z.cross(zenith).try_normalize().unwrap_or(DVec3::Y);
    zenith.cross(east)
}

/// The horizontal direction `heading_deg` from north through east at `p`.
pub(crate) fn heading(p: DVec3, heading_deg: f64) -> DVec3 {
    let zenith = up_at(p);
    let north = north(zenith);
    let east = north.cross(zenith);
    let (sin, cos) = heading_deg.to_radians().sin_cos();
    north * cos + east * sin
}

/// `forward`, horizontal, raised `pitch_deg` over the horizon.
pub(crate) fn pitched(forward: DVec3, zenith: DVec3, pitch_deg: f64) -> DVec3 {
    let (sin, cos) = pitch_deg.to_radians().sin_cos();
    (forward * cos + zenith * sin).normalize()
}

/// How far from the vertical a look must be for the vertical to say which
/// way is up in the picture: the sine of the angle, a few billionths of a
/// radian — below it, the rounding of the look decides.
const LEVEL: f64 = 1e-9;

/// The picture's up for a camera looking along `direction`: the vertical,
/// square to the look; when it looks straight up or down, `ahead`.
fn upright(direction: DVec3, zenith: DVec3, ahead: DVec3) -> DVec3 {
    let side = direction.cross(zenith);
    if side.length() < LEVEL {
        return (ahead - direction * ahead.dot(direction)).normalize();
    }
    side.normalize().cross(direction).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn travel(look: Look) -> Travel {
        Travel {
            from: Place {
                lon_deg: 1.0,
                lat_deg: 45.0,
                height_m: 300.0,
            },
            to: Place {
                lon_deg: 1.01,
                lat_deg: 45.005,
                height_m: 200.0,
            },
            look,
            seconds: 20.0,
            fps: 30.0,
            pace: Pace::Eased { ease_s: 4.0 },
            fovy_deg: 50.0,
            start_utc: None,
        }
    }

    fn place_of(position: [f64; 3]) -> Geodetic {
        ecef_to_geodetic(DVec3::from_array(position))
    }

    /// It starts where it was asked to and ends where it was asked to, at
    /// the heights asked for, one frame at each end and one every
    /// thirtieth of a second between.
    #[test]
    fn a_travelling_goes_from_one_place_to_the_other() {
        let t = travel(Look::Ahead { pitch_deg: -10.0 });
        let cameras = t.cameras().expect("cameras");
        assert_eq!(cameras.len(), 601);
        for (camera, place) in [(cameras[0], t.from), (cameras[600], t.to)] {
            let g = place_of(camera.position);
            assert!((g.lon.to_degrees() - place.lon_deg).abs() < 1e-9, "{g:?}");
            assert!((g.lat.to_degrees() - place.lat_deg).abs() < 1e-9, "{g:?}");
            assert!((g.height - place.height_m).abs() < 1e-6, "{g:?}");
        }
        // Halfway through the film, halfway there and at the height
        // between.
        let middle = place_of(cameras[300].position);
        assert!((middle.height - 250.0).abs() < 1e-3, "{middle:?}");
        assert!((middle.lon.to_degrees() - 1.005).abs() < 1e-6, "{middle:?}");
    }

    /// At rest at both ends, at a constant speed between; never back.
    #[test]
    fn it_starts_and_ends_at_rest() {
        let (total, ease) = (20.0, 4.0);
        let speed = |t: f64| (eased(t + 1e-4, total, ease) - eased(t, total, ease)) / 1e-4;
        assert_eq!(eased(0.0, total, ease), 0.0);
        assert!((eased(total, total, ease) - 1.0).abs() < 1e-12);
        assert!(speed(0.0) < 1e-3 * speed(10.0), "starts at {}", speed(0.0));
        assert!(
            speed(total - 1e-4) < 1e-3 * speed(10.0),
            "ends at {}",
            speed(total - 1e-4)
        );
        assert!(
            (speed(6.0) - speed(12.0)).abs() < 1e-6,
            "the cruise is not even"
        );
        let mut last = 0.0;
        for n in 0..=2000 {
            let at = eased(f64::from(n) * total / 2000.0, total, ease);
            assert!(at >= last, "back at {n}");
            last = at;
        }
        // No ease: the speed is the same all along.
        assert!((eased(5.0, total, 0.0) - 0.25).abs() < 1e-12);
    }

    /// Looking ahead, the camera looks towards where it goes, pitched as
    /// asked, its picture upright.
    #[test]
    fn ahead_it_looks_where_it_goes() {
        let t = travel(Look::Ahead { pitch_deg: -20.0 });
        let camera = t.camera(10.0);
        let eye = DVec3::from_array(camera.position);
        let direction = DVec3::from_array(camera.direction);
        let up = DVec3::from_array(camera.up);
        let zenith = up_at(eye);
        let pitch = direction.dot(zenith).asin().to_degrees();
        assert!((pitch + 20.0).abs() < 1e-9, "pitch {pitch}");
        let to_end = horizontal(t.to.ecef() - eye, zenith);
        assert!(horizontal(direction, zenith).dot(to_end) > 0.9999);
        assert!((up.length() - 1.0).abs() < 1e-12);
        assert!(up.dot(direction).abs() < 1e-12);
        assert!(up.dot(zenith) > 0.0, "upside down");
    }

    /// A heading is from north through east: 90° looks east.
    #[test]
    fn a_heading_is_from_north_through_east() {
        let camera = travel(Look::Heading {
            heading_deg: 90.0,
            pitch_deg: 0.0,
        })
        .camera(0.0);
        let eye = DVec3::from_array(camera.position);
        let east = DVec3::Z.cross(up_at(eye)).normalize();
        assert!(DVec3::from_array(camera.direction).dot(east) > 0.9999);
    }

    /// Looking at a place keeps it in the middle of the picture, all along.
    #[test]
    fn looking_at_a_place_keeps_it_in_the_middle() {
        let target = Place {
            lon_deg: 1.005,
            lat_deg: 45.01,
            height_m: 150.0,
        };
        let t = travel(Look::At(target));
        for camera in [t.camera(0.0), t.camera(7.5), t.camera(20.0)] {
            let to = (target.ecef() - DVec3::from_array(camera.position)).normalize();
            assert!(DVec3::from_array(camera.direction).dot(to) > 1.0 - 1e-12);
        }
    }

    /// Straight down, the picture's up is the way it goes.
    #[test]
    fn straight_down_the_picture_s_up_is_ahead() {
        let camera = travel(Look::Ahead { pitch_deg: -90.0 }).camera(10.0);
        let up = DVec3::from_array(camera.up);
        let eye = DVec3::from_array(camera.position);
        let ahead = horizontal(t_ahead_vector(), up_at(eye));
        assert!(up.is_finite() && (up.length() - 1.0).abs() < 1e-9, "{up}");
        assert!(up.dot(ahead) > 1.0 - 1e-9, "up {up} is not ahead {ahead}");
    }

    fn t_ahead_vector() -> DVec3 {
        let t = travel(Look::Ahead { pitch_deg: -90.0 });
        t.to.ecef() - t.from.ecef()
    }

    /// A vertical travel has no heading of its own: it looks north, whatever
    /// the rounding left of its horizontal part, and looking straight down
    /// the picture's up is north.
    #[test]
    fn a_vertical_travel_looks_north() {
        let g = Geodetic {
            lon: 1.0_f64.to_radians(),
            lat: 45.0_f64.to_radians(),
            height: 0.0,
        };
        let zenith = up_at(geodetic_to_ecef(g));
        let north_here = DVec3::new(
            -g.lat.sin() * g.lon.cos(),
            -g.lat.sin() * g.lon.sin(),
            g.lat.cos(),
        );
        // Rounding noise a billionth of a metre on a 100 m vertical.
        let noisy = zenith * 100.0 + DVec3::new(1e-9, -1e-9, 1e-9);
        assert!(horizontal(noisy, zenith).dot(north_here) > 1.0 - 1e-9);
        assert!(horizontal(DVec3::ZERO, zenith).dot(north_here) > 1.0 - 1e-9);
        for pitch_deg in [0.0, -90.0] {
            let t = Travel {
                from: Place {
                    lon_deg: 1.0,
                    lat_deg: 45.0,
                    height_m: 100.0,
                },
                to: Place {
                    lon_deg: 1.0,
                    lat_deg: 45.0,
                    height_m: 900.0,
                },
                ..travel(Look::Ahead { pitch_deg })
            };
            let camera = t.camera(10.0);
            let want = if pitch_deg == 0.0 {
                camera.direction
            } else {
                camera.up
            };
            assert!(
                DVec3::from_array(want).dot(north_here) > 1.0 - 1e-9,
                "{pitch_deg}"
            );
        }
    }

    /// Past [`MAX_ANGLE_DEG`] a travel is refused with its reason, antipodes
    /// included; below it the ground speed is even to within 1 %.
    #[test]
    fn a_travel_too_long_for_its_chord_is_refused() {
        let at = |lon_deg: f64| Travel {
            from: Place {
                lon_deg: 0.0,
                lat_deg: 0.0,
                height_m: 0.0,
            },
            to: Place {
                lon_deg,
                lat_deg: 0.0,
                height_m: 0.0,
            },
            pace: Pace::Eased { ease_s: 0.0 },
            ..travel(Look::Ahead { pitch_deg: -30.0 })
        };
        assert!(at(9.0).check().is_ok());
        let error = at(11.0).check().expect_err("too long");
        assert!(error.contains("apart"), "{error}");
        assert!(at(180.0).check().is_err());
        assert!(at(180.0).cameras().is_err());
        // The ground covered between frames, at the longest allowed.
        let t = at(9.0);
        let feet: Vec<DVec3> = t
            .cameras()
            .expect("cameras")
            .iter()
            .map(|c| DVec3::from_array(c.position).normalize())
            .collect();
        let steps: Vec<f64> = feet.windows(2).map(|w| w[0].angle_between(w[1])).collect();
        let (min, max) = steps
            .iter()
            .fold((f64::MAX, 0.0_f64), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
        assert!(max / min < 1.01, "ground speed varies {}", max / min);
    }

    /// The duration is rounded to a whole number of frames: 7.76 s at 30 fps
    /// is 233 steps, 234 frames, the last exactly at the end and the camera at
    /// rest at both ends; one frame's worth at least, and not more than
    /// [`MAX_FRAMES`]; `cameras` refuses what `check` refuses.
    #[test]
    fn the_duration_is_rounded_to_whole_frames_and_the_last_is_at_the_end() {
        let t = travel(Look::Ahead { pitch_deg: 0.0 });
        let near = |a: [f64; 3], b: Place| {
            let g = place_of(a);
            (g.lon.to_degrees() - b.lon_deg).abs() < 1e-9
                && (g.lat.to_degrees() - b.lat_deg).abs() < 1e-9
                && (g.height - b.height_m).abs() < 1e-6
        };
        let step = |c: &[Frame], n: usize| {
            DVec3::from_array(c[n + 1].position).distance(DVec3::from_array(c[n].position))
        };
        for (seconds, frames) in [(7.76, 234), (20.01, 601)] {
            let ride = Travel {
                seconds,
                pace: Pace::Eased {
                    ease_s: seconds * 0.2,
                },
                ..t
            };
            let cameras = ride.cameras().expect("accepted");
            assert_eq!(cameras.len(), frames, "{seconds} s");
            assert_eq!(ride.duration_s(), f64::from(ride.steps()) / 30.0);
            assert!(near(cameras[0].position, t.from), "{seconds} s: first");
            assert!(
                near(cameras[frames - 1].position, t.to),
                "{seconds} s: last"
            );
            // At rest at both ends: the first and the last steps are tiny
            // against the one in the middle.
            let middle = step(&cameras, frames / 2);
            assert!(step(&cameras, 0) < 5e-3 * middle, "{seconds} s: start");
            assert!(
                step(&cameras, frames - 2) < 5e-3 * middle,
                "{seconds} s: end"
            );
        }
        for wrong in [
            Travel {
                seconds: 0.01,
                pace: Pace::Eased { ease_s: 0.0 },
                ..t
            },
            Travel { seconds: 1e12, ..t },
            Travel {
                seconds: f64::MAX,
                fps: f64::MAX,
                ..t
            },
        ] {
            assert!(wrong.check().is_err(), "{wrong:?}");
            assert!(wrong.cameras().is_err(), "{wrong:?}");
        }
        assert_eq!(
            Travel {
                seconds: f64::MAX,
                fps: f64::MAX,
                ..t
            }
            .frames(),
            u32::MAX
        );
    }

    /// An ease past half the travel is clamped to half, so the halves meet;
    /// a travel of no seconds has arrived; `t` outside the travel is held.
    #[test]
    fn eased_is_guarded_in_itself() {
        for n in 0..=100 {
            let t = f64::from(n) / 10.0;
            assert!(
                (eased(t, 10.0, 8.0) - eased(t, 10.0, 5.0)).abs() < 1e-12,
                "{t}"
            );
        }
        assert!((eased(5.0, 10.0, 8.0) - 0.5).abs() < 1e-12);
        assert_eq!(eased(0.0, 0.0, 0.0), 1.0);
        assert_eq!(eased(1.0, 0.0, 2.0), 1.0);
        assert_eq!(eased(-3.0, 10.0, 2.0), 0.0);
        assert_eq!(eased(30.0, 10.0, 2.0), 1.0);
        assert!(eased(2.0, 10.0, f64::NAN).is_finite());
    }

    /// Latitudes and pitches beyond the poles and the vertical are refused.
    #[test]
    fn places_and_pitches_out_of_range_are_refused() {
        let t = travel(Look::Ahead { pitch_deg: 0.0 });
        let high = Place {
            lat_deg: 91.0,
            ..t.to
        };
        for wrong in [
            Travel { to: high, ..t },
            Travel { from: high, ..t },
            Travel {
                look: Look::Ahead { pitch_deg: 91.0 },
                ..t
            },
            Travel {
                look: Look::Heading {
                    heading_deg: 0.0,
                    pitch_deg: -91.0,
                },
                ..t
            },
            Travel {
                look: Look::At(high),
                ..t
            },
        ] {
            assert!(wrong.check().is_err(), "{wrong:?}");
        }
    }

    /// Lit by its hour, a frame is a thirtieth of a second after the one
    /// before; a travelling that eases longer than half of itself, or lasts
    /// nothing, is refused.
    #[test]
    fn its_clock_and_its_limits() {
        let mut t = travel(Look::Ahead { pitch_deg: 0.0 });
        assert_eq!(t.clock(), None);
        t.start_utc = Some(1_750_000_000.0);
        let clock = t.clock().expect("a clock");
        assert!((clock.instant(31) - 1_750_000_001.0).abs() < 1e-9);
        assert!(t.check().is_ok());
        for wrong in [
            Travel {
                pace: Pace::Eased { ease_s: 11.0 },
                ..t
            },
            Travel {
                pace: Pace::Arriving { power: 1.0 },
                ..t
            },
            Travel { seconds: 0.0, ..t },
            Travel { fps: -1.0, ..t },
            Travel {
                fovy_deg: 180.0,
                ..t
            },
        ] {
            assert!(wrong.check().is_err(), "{wrong:?}");
        }
    }

    /// An arrival starts at its first point and ends at rest on its last;
    /// its speed is highest at the start and falls all along, never
    /// stepping.
    #[test]
    fn an_arrival_is_fastest_at_the_start_and_comes_to_rest() {
        let (total, power) = (11.64, 4.0);
        let speed = |t: f64| (arriving(t + 1e-6, total, power) - arriving(t, total, power)) / 1e-6;
        assert_eq!(arriving(0.0, total, power), 0.0);
        assert!((arriving(total, total, power) - 1.0).abs() < 1e-12);
        assert!((speed(0.0) - power / total).abs() < 1e-4, "{}", speed(0.0));
        assert!(speed(total - 1e-5) < 1e-9);
        let mut last = speed(0.0);
        for n in 1..2000 {
            let v = speed(f64::from(n) * total / 2000.0);
            assert!(v <= last + 1e-9, "faster at {n}: {last} -> {v}");
            assert!(
                last - v < 0.01 * power / total,
                "a step at {n}: {last} -> {v}"
            );
            last = v;
        }
        // Most of the way early: two thirds of it in the first quarter.
        assert!(arriving(total / 4.0, total, power) > 0.66);
    }

    /// The words a command line uses.
    #[test]
    fn looks_and_places_are_read_from_words() {
        assert_eq!(
            Look::parse("ahead:-15"),
            Ok(Look::Ahead { pitch_deg: -15.0 })
        );
        assert_eq!(
            Look::parse("heading:270,-5"),
            Ok(Look::Heading {
                heading_deg: 270.0,
                pitch_deg: -5.0
            })
        );
        assert!(matches!(Look::parse("at:1,45,100"), Ok(Look::At(_))));
        assert!(Look::parse("ahead").is_err());
        assert!(Look::parse("behind:3").is_err());
        assert!(Place::parse("1,45").is_err());
        assert!(Place::parse("1,45,x").is_err());
    }
}
