// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The meter's law against the ones it replaced and was weighed against: a
//! measurement, not a check — `cargo test -p tuile-atmosphere --lib
//! meter_laws -- --ignored --nocapture`.
//!
//! For each frame, the exposure the meter chooses under four laws, in
//! stops against the plain log-average the meter used before:
//!
//! - **sunlit** (the meter's, [`MeterSums::sunlit_log_average`]): ground
//!   weighted by the sun's beam on it, the sky by the light the sun gives
//!   it against daylight's;
//! - **beam only**: the same without the sky — the law first measured;
//! - **lit**: nodes weighted by their own light — the comparison;
//! - **plain**: all nodes alike — what the meter was.
//!
//! For the ground views, also the display level a ground of ordinary
//! albedo facing the camera ends at under the plain law and the others, and
//! that of the sky 10° beside a sun in the frame and of its disc:
//! its linear value before the display's curve, display white near 1, with
//! no air between — the film's default look (one stop of exposure, the
//! imagery standing for 6.5 times its texel).

use super::*;
use crate::{Moon, Sun};
use tuile_core::geo::{ecef_to_geodetic, geodetic_to_ecef};

/// The film's default look's calibration and stops (`tuile_film::Look`).
const FILM: Calibration = Calibration {
    sun: [2.5, 2.45, 2.3],
    sky: [0.72, 0.76, 0.8],
    reflectance: 6.5,
    camera: CameraResponse::TODAY,
};
const LOOK_EV: f32 = 1.0;
/// Ordinary ground: grass, soil, a town's roofs.
const ALBEDO: f64 = 0.15;
/// 2026-06-21 12:00 UTC.
const NOON: f64 = 1_782_043_200.0;
const PIC: (f64, f64) = (0.1418, 42.9365);

fn model() -> &'static LutAtmosphere {
    static MODEL: std::sync::OnceLock<LutAtmosphere> = std::sync::OnceLock::new();
    MODEL.get_or_init(|| LutAtmosphere::new(AtmosphereParams::default()))
}

fn geodetic(lon_deg: f64, lat_deg: f64, height: f64) -> Geodetic {
    Geodetic {
        lon: lon_deg.to_radians(),
        lat: lat_deg.to_radians(),
        height,
    }
}

/// A camera: where, its heading from north, pitch from the horizon and
/// vertical field, degrees, the frame's aspect; when; and whether the Moon
/// lights it.
struct Shot {
    name: String,
    at: Geodetic,
    heading: f64,
    pitch: f64,
    fovy: f64,
    aspect: f64,
    instant: f64,
    moon: bool,
    /// Whether the ground's display level is asked for.
    ground: bool,
}

impl Shot {
    fn new(name: &str, at: Geodetic, heading: f64, pitch: f64, instant: f64) -> Self {
        Self {
            name: name.to_owned(),
            at,
            heading,
            pitch,
            fovy: 50.0,
            aspect: 1.5,
            instant,
            moon: true,
            ground: false,
        }
    }

    fn axes(&self) -> (DVec3, DVec3, DVec3, DVec3) {
        let eye = geodetic_to_ecef(self.at);
        let enu = enu_frame(self.at);
        let (h, p) = (self.heading.to_radians(), self.pitch.to_radians());
        let level = enu.x_axis * h.sin() + enu.y_axis * h.cos();
        let forward = level * p.cos() + enu.z_axis * p.sin();
        let right = forward.cross(enu.z_axis).normalize();
        let up = right.cross(forward);
        (eye, forward, right, up)
    }

    fn moment(&self) -> Moment {
        let eye = geodetic_to_ecef(self.at);
        let moon = self
            .moon
            .then(|| {
                Moon::seen_from(self.instant, ecef_to_geodetic(eye)).map(|m| Moonlight::of(&m))
            })
            .flatten();
        Moment {
            to_sun_ecef: Sun::at_unix_seconds(self.instant).direction_ecef,
            moon,
            compensation_ev: 0.0,
        }
    }
}

/// What a frame comes out at under one law: the exposure, in stops over
/// daylight's.
#[derive(Debug, Clone, Copy)]
struct Exposed {
    gain: f64,
}

fn exposed(read: &MeterRead, geometric: f64) -> Exposed {
    let floor = f64::from(ReferenceIllumination::NIGHT_FLOOR) * read.wanted;
    let x = ((geometric + floor) / read.wanted).log2();
    let camera = CameraResponse::TODAY;
    Exposed {
        gain: f64::from(camera.shown_ev(x as f32)) - x,
    }
}

/// The plain log-average: every node alike.
fn plain(read: &MeterRead) -> f64 {
    let s = &read.sums;
    let here = (read.epsilon + luminance_of(read.here.light).max(0.0)).ln();
    ((s.log + here * METER_FLOOR) / (s.weight + METER_FLOOR)).exp()
}

/// The log-average weighted by each node's own light.
fn lit(read: &MeterRead) -> f64 {
    let s = &read.sums;
    let l = luminance_of(read.here.light).max(0.0);
    let here = (read.epsilon + l).ln();
    let w = METER_FLOOR * l;
    ((s.lit_log + here * w) / (s.lit_weight + w).max(1e-300)).exp()
}

/// The log-average weighted by the sun's beam on ground against the
/// frame's most sunlit node's, the sky not at all: the law measured before
/// the sky was given its weight.
fn beam_only(read: &MeterRead) -> f64 {
    let s = &read.sums;
    let e = read.epsilon;
    let b_here = read.here.beam();
    let most = s.most_beam.max(b_here) + e;
    let lacks = e / most;
    let here_ln = (e + luminance_of(read.here.light).max(0.0)).ln();
    let here_w = METER_FLOOR * (b_here / most + lacks);
    ((s.beam_log / most + lacks * s.log + here_ln * here_w)
        / (s.beam_weight / most + lacks * s.weight + here_w))
        .exp()
}

/// The meter's own law.
fn beam_and_sky(read: &MeterRead) -> f64 {
    read.sums
        .sunlit_log_average(&read.here, read.epsilon, read.wanted)
}

/// The sky 10° beside the sun, level with it, and the sun's disc, seen from
/// `at` under `light`, exposed by `gain` stops: linear display levels.
fn beside_the_sun(light: &SkyLight, at: Geodetic, to_sun: DVec3, gain: f64) -> (f64, f64) {
    let enu = enu_frame(at);
    let local = enu.transpose() * to_sun;
    let side = glam::DQuat::from_rotation_z(10f64.to_radians()) * local;
    let model = model();
    let sky = model.sky_radiance(at.height.max(0.0), side, local);
    let k = (f64::from(LOOK_EV) + gain).exp2();
    let sky = luminance_of([0, 1, 2].map(|c| sky[c] * f64::from(light.illuminance[c]))) * k;
    let solid = PI * SUN_ANGULAR_RADIUS * SUN_ANGULAR_RADIUS;
    let disc = luminance_of(light.illumination.sun_rgb.map(f64::from)) / solid * k;
    (sky, disc)
}

/// A ground of [`ALBEDO`] facing the camera, under `light`, exposed by
/// `gain` stops over daylight: its linear display level.
fn ground_level(light: &SkyLight, toward_eye: DVec3, gain: f64) -> f64 {
    let i = &light.illumination;
    let n = toward_eye;
    let sun = i.to_sun_ecef.dot(n).max(0.0);
    let moon = i.moon.map(|m| (m.moon_rgb, m.to_moon_ecef.dot(n).max(0.0)));
    let e = [0, 1, 2].map(|c| {
        let sh = &i.sky_sh;
        let sky = f64::from(sh[0][c])
            + f64::from(sh[1][c]) * n.x
            + f64::from(sh[2][c]) * n.y
            + f64::from(sh[3][c]) * n.z;
        let mut e = sky.max(0.0) + f64::from(i.sun_rgb[c]) * sun;
        if let Some((rgb, cos)) = moon {
            e += f64::from(rgb[c]) * cos;
        }
        e
    });
    let texel = ALBEDO / f64::from(FILM.reflectance);
    texel * luminance_of(e) * (f64::from(LOOK_EV) + gain).exp2()
}

/// The display level of the least light, the same under every law: the
/// least light is what shows ground at `SHOWN_FLOOR` of noon under the
/// frame's own exposure.
fn least_level(light: &SkyLight) -> f64 {
    let gain = f64::from(light.illumination.exposure_offset_ev_under(&FILM.camera));
    ALBEDO / f64::from(FILM.reflectance)
        * luminance_of(light.least.map(f64::from))
        * (f64::from(LOOK_EV) + gain).exp2()
}

fn measure(shot: &Shot) {
    let (eye, forward, right, up) = shot.axes();
    let half = (shot.fovy.to_radians() / 2.0).tan();
    let ground = Geodetic {
        height: 0.0,
        ..shot.at
    };
    let rays = metering(
        eye,
        forward,
        right * half * shot.aspect,
        up * half,
        &AtmosphereFrame::at(ground),
        0.0,
    );
    let model = model();
    let (light, read) = model.light_metered(model, ground, shot.moment(), &rays, FILM);
    let read = read.expect("metered");
    let main = exposed(&read, plain(&read));
    let a = exposed(&read, lit(&read));
    let beam = exposed(&read, beam_only(&read));
    let b = exposed(&read, beam_and_sky(&read));
    let sun = Sun::seen_from(shot.instant, shot.at);
    let sun_up = sun.as_ref().map_or(f64::NAN, |s| s.elevation_deg);
    let mut line = format!(
        "| {} | {:+.1}° | {:.2} | {:+.2} | {:+.2} | {:+.2} | {:+.2} | {:+.2} |",
        shot.name,
        sun_up,
        read.sums.most_beam / (read.sums.most_beam + read.epsilon),
        main.gain,
        a.gain - main.gain,
        beam.gain - main.gain,
        b.gain - main.gain,
        b.gain,
    );
    if shot.ground {
        let floor = least_level(&light);
        let up = enu_frame(shot.at).z_axis;
        let lift = |n: DVec3, gain: f64| ground_level(&light, n, gain).max(floor);
        for law in [main, beam, b] {
            line += &format!(
                " {:.4} / {:.4} |",
                lift(-forward, law.gain),
                lift(up, law.gain)
            );
        }
        line += &format!(" {floor:.4} |");
    } else {
        line += " | | | |";
    }
    match sun.filter(|s| s.elevation_deg > -0.5 && shot.ground) {
        Some(s) => {
            for law in [main, beam, b] {
                let (sky, disc) = beside_the_sun(&light, shot.at, s.direction_ecef, law.gain);
                line += &format!(" {sky:.3} / {disc:.0} |");
            }
        }
        None => line += " | | |",
    }
    eprintln!("{line}");
}

/// The first instant after `from` within `span` at which `f` crosses up
/// through `level`, to the second.
fn crossing(from: f64, span: f64, level: f64, f: impl Fn(f64) -> f64) -> Option<f64> {
    let step = 60.0;
    let mut t = from;
    while t < from + span {
        if f(t) < level && f(t + step) >= level {
            let (mut lo, mut hi) = (t, t + step);
            while hi - lo > 1.0 {
                let mid = (lo + hi) / 2.0;
                if f(mid) < level {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return Some(hi);
        }
        t += step;
    }
    None
}

fn shots() -> Vec<Shot> {
    let pic = geodetic(PIC.0, PIC.1, 2_877.0);
    let pic_ground = geodetic(PIC.0, PIC.1, 0.0);
    let sun_up =
        |at: Geodetic| move |t: f64| Sun::seen_from(t, at).map_or(-90.0, |s| s.elevation_deg);
    let sunset = Sun::next_sunset(NOON, pic_ground).expect("the sun sets");
    let mut out = vec![
        // tests/frame_light.rs's references.
        Shot {
            fovy: 50.0,
            moon: false,
            ..Shot::new("frame_light: summit noon", pic, 270.0, -4.0, NOON)
        },
        Shot::new("frame_light: summit sunset", pic, 270.0, -4.0, sunset),
        Shot::new(
            "frame_light: summit night",
            pic,
            270.0,
            10.0,
            sunset + 7_200.0,
        ),
        Shot::new(
            "frame_light: low orbit golden hour",
            geodetic(PIC.0, PIC.1, 300_000.0),
            270.0,
            -30.0,
            sunset - 3_600.0,
        ),
        Shot::new(
            "frame_light: geostationary sunset",
            geodetic(PIC.0, PIC.1, 36_000_000.0),
            270.0,
            -80.0,
            sunset,
        ),
    ];
    for (name, height) in [
        ("frame_light: far 61.8 Mm", 61_825_891.8),
        ("frame_light: far 62.2 Mm", 62_168_548.8),
        ("frame_light: far 62.5 Mm", 62_513_105.0),
    ] {
        out.push(Shot::new(
            name,
            geodetic(5.0, 46.0, height),
            0.0,
            -89.999,
            sunset,
        ));
    }
    // The whole Earth from 30 000 km, looking at its centre, 39° at 16:9.
    let from_far = |name: &str, lon: f64, lat: f64, instant: f64| Shot {
        fovy: 39.0,
        aspect: 16.0 / 9.0,
        ..Shot::new(
            name,
            geodetic(lon, lat, 30_000_000.0),
            0.0,
            -89.999,
            instant,
        )
    };
    // 2026-06-21 18:00 UTC: the terminator through the frame.
    let evening = NOON + 6.0 * 3_600.0;
    let subsolar = Sun::at_unix_seconds(evening).direction_ecef;
    let under = ecef_to_geodetic(subsolar * 6.4e6);
    out.push(from_far(
        "space: terminator frame (over 10°E 15°N)",
        10.0,
        15.0,
        evening,
    ));
    out.push(from_far(
        "space: day only (over the subsolar point)",
        under.lon.to_degrees(),
        under.lat.to_degrees(),
        evening,
    ));
    let antisolar = ecef_to_geodetic(-subsolar * 6.4e6);
    out.push(from_far(
        "space: night only (over the antisolar point)",
        antisolar.lon.to_degrees(),
        antisolar.lat.to_degrees(),
        evening,
    ));
    out.push(from_far(
        "space: night side with a sunlit limb (over 10°E 30°N, 23:00 UTC)",
        10.0,
        30.0,
        NOON + 11.0 * 3_600.0,
    ));
    // Ground views.
    let sunrise = crossing(sunset, 86_400.0, 0.0, sun_up(pic)).expect("the sun rises");
    let rise = Sun::seen_from(sunrise + 900.0, pic).expect("the sun");
    out.push(Shot {
        ground: true,
        moon: false,
        ..Shot::new(
            "ground: full day (summit noon, facing west)",
            pic,
            270.0,
            -10.0,
            NOON,
        )
    });
    out.push(Shot {
        ground: true,
        moon: false,
        ..Shot::new(
            "ground: sunrise, the sun 15 min up in frame, 3 km over relief",
            geodetic(PIC.0, PIC.1, 3_000.0),
            rise.azimuth_deg,
            -3.0,
            sunrise + 900.0,
        )
    });
    // The viewer's own test: from the summit a quarter of an hour before
    // sunset, the disc 1.5° up, looking at it 2° under.
    let setting = sunset - 900.0;
    let low = Sun::seen_from(setting, pic).expect("the sun");
    out.push(Shot {
        ground: true,
        moon: false,
        ..Shot::new(
            "ground: setting sun 1.5° up from the summit (the viewer's test)",
            pic,
            low.azimuth_deg,
            low.elevation_deg - 2.0,
            setting,
        )
    });
    // Dusk: a town from 8 km, the sun 6° under the horizon, looking down
    // away from where it set.
    let town = geodetic(1.44, 43.6, 8_000.0);
    let dusk = crossing(NOON, 86_400.0, 6.0, |t| -sun_up(town)(t)).expect("dusk");
    out.push(Shot {
        ground: true,
        ..Shot::new(
            "ground: dusk, a town from 8 km (sun -6°)",
            town,
            90.0,
            -30.0,
            dusk,
        )
    });
    // Night under a Moon near 85 % lit, high in the sky.
    let night = (0..60 * 24)
        .map(|h| NOON + f64::from(h) * 3_600.0)
        .find(|&t| {
            Moon::seen_from(t, town).is_some_and(|m| {
                (0.80..0.90).contains(&m.illuminated_fraction) && m.elevation_deg > 25.0
            }) && sun_up(town)(t) < -15.0
        })
        .expect("a moonlit night");
    let lit = Moon::seen_from(night, town).expect("the Moon");
    out.push(Shot {
        ground: true,
        ..Shot::new(
            &format!(
                "ground: night, a town from 8 km, Moon {:.0} % lit {:.0}° up",
                lit.illuminated_fraction * 100.0,
                lit.elevation_deg
            ),
            town,
            lit.azimuth_deg + 180.0,
            -30.0,
            night,
        )
    });
    out
}

#[test]
#[ignore = "a measurement, not a check"]
fn the_meters_laws_side_by_side() {
    eprintln!(
        "| frame | sun | most sunlit node g | main: exposure (stops over daylight's) | lit (A) − main | beam only − main | sunlit with sky (B) − main | B: exposure | ground, main (facing / level) | ground, beam only | ground, B | least light's level | sky 10° beside the sun / disc, main | beam only | B |"
    );
    eprintln!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    // hillaire's own reference: a frame half in daylight, from 70 km.
    let at = geodetic(0.5, 43.0, 70_000.0);
    let enu = enu_frame(at);
    let to_sun = enu * DVec3::new(1.0, 0.0, 0.0);
    let eye = geodetic_to_ecef(at);
    let east = |km: f64| {
        geodetic_to_ecef(Geodetic {
            lon: at.lon + (km * 1000.0 / 6.37e6 / at.lat.cos()),
            height: 0.0,
            ..at
        })
    };
    let ground = |km: f64| Metered::Ground {
        eye,
        point: east(km),
    };
    for (name, metered) in [
        (
            "hillaire: a frame half in daylight — day side",
            vec![ground(800.0)],
        ),
        (
            "hillaire: a frame half in daylight — both",
            vec![ground(800.0), ground(-800.0)],
        ),
        (
            "hillaire: a frame half in daylight — night side",
            vec![ground(-800.0)],
        ),
    ] {
        let moment = Moment {
            to_sun_ecef: to_sun,
            moon: None,
            compensation_ev: 0.0,
        };
        let model = model();
        let (_, read) = model.light_metered(model, at, moment, &metered, FILM);
        let read = read.expect("metered");
        let main = exposed(&read, plain(&read));
        let a = exposed(&read, lit(&read));
        let beam = exposed(&read, beam_only(&read));
        let b = exposed(&read, beam_and_sky(&read));
        eprintln!(
            "| {name} | 0° | {:.2} | {:+.2} | {:+.2} | {:+.2} | {:+.2} | {:+.2} | | | | | | | |",
            read.sums.most_beam / (read.sums.most_beam + read.epsilon),
            main.gain,
            a.gain - main.gain,
            beam.gain - main.gain,
            b.gain - main.gain,
            b.gain
        );
    }
    for shot in shots() {
        measure(&shot);
    }
}

/// Linear values an imagery texel may hold over ground of known
/// reflectance, assumed until measured: the aerial imagery's as the look's
/// reflectance was measured on it (0.012 over ground of 0.08), and Blue
/// Marble's as an sRGB-decoded true-colour composite plausibly holds them —
/// to be replaced by values read off its tiles.
const TEXELS: [(&str, f64); 4] = [
    ("aerial imagery, ground of 0.15 (0.15 / 6.5)", 0.15 / 6.5),
    ("Blue Marble, open ocean (assumed sRGB 10/20/50)", 0.0080),
    (
        "Blue Marble, temperate forest (assumed sRGB 40/60/30)",
        0.037,
    ),
    ("Blue Marble, Sahara (assumed sRGB 215/175/130)", 0.47),
];

/// The whole Earth from 30 000 km made white: how much is the imagery
/// against the look's reflectance, how much the meter. For the terminator
/// frame and the day-only frame, under the plain meter and the sunlit one,
/// with the look's reflectance at 6.5 and at 1 (imagery that is already a
/// reflectance): the exposure, the display level of each texel under the
/// sun overhead, and of the air's own light seen straight down through it.
#[test]
#[ignore = "a measurement, not a check"]
fn the_white_earth_imagery_against_meter() {
    let evening = NOON + 6.0 * 3_600.0;
    let to_sun = Sun::at_unix_seconds(evening).direction_ecef;
    let subsolar = ecef_to_geodetic(to_sun * 6.4e6);
    let subsolar = Geodetic {
        height: 0.0,
        ..subsolar
    };
    let model = model();
    let moment = Moment {
        to_sun_ecef: to_sun,
        moon: None,
        compensation_ev: 0.0,
    };
    eprintln!("| frame | reflectance | meter | exposure (stops over daylight's) | texel | display | air overhead |");
    eprintln!("|---|---|---|---|---|---|---|");
    for reflectance in [6.5f32, 1.0] {
        let calibration = Calibration {
            reflectance,
            ..FILM
        };
        // The light on level ground under the sun overhead, and the air's
        // own light seen straight down from 30 000 km, in the renderer's
        // units.
        let overhead = model.light(model, subsolar, moment, &[], calibration);
        let i = &overhead.illumination;
        let up = to_sun;
        let e = luminance_of([0, 1, 2].map(|c| {
            let sh = &i.sky_sh;
            f64::from(sh[0][c])
                + f64::from(sh[1][c]) * up.x
                + f64::from(sh[2][c]) * up.y
                + f64::from(sh[3][c]) * up.z
                + f64::from(i.sun_rgb[c])
        }));
        let air = model.march(
            30_000_000.0,
            DVec3::NEG_Z,
            DVec3::Z,
            Some(30_000_000.0),
            256,
            false,
        );
        let veil = luminance_of(
            [0, 1, 2].map(|c| air.inscattered[c] * f64::from(overhead.illuminance[c])),
        );
        for (frame, lon, lat) in [
            ("terminator (over 10°E 15°N)", 10.0, 15.0),
            (
                "day only (over the subsolar point)",
                subsolar.lon.to_degrees(),
                subsolar.lat.to_degrees(),
            ),
        ] {
            let shot = Shot {
                fovy: 39.0,
                aspect: 16.0 / 9.0,
                moon: false,
                ..Shot::new(
                    frame,
                    geodetic(lon, lat, 30_000_000.0),
                    0.0,
                    -89.999,
                    evening,
                )
            };
            let (eye, forward, right, up_axis) = shot.axes();
            let half = (39f64.to_radians() / 2.0).tan();
            let ground = Geodetic {
                height: 0.0,
                ..shot.at
            };
            let rays = metering(
                eye,
                forward,
                right * half * 16.0 / 9.0,
                up_axis * half,
                &AtmosphereFrame::at(ground),
                0.0,
            );
            let (_, read) = model.light_metered(model, ground, moment, &rays, calibration);
            let read = read.expect("metered");
            for (meter, gain) in [
                ("main", exposed(&read, plain(&read)).gain),
                (
                    "sunlit (B)",
                    exposed(
                        &read,
                        read.sums
                            .sunlit_log_average(&read.here, read.epsilon, read.wanted),
                    )
                    .gain,
                ),
            ] {
                let k = (f64::from(LOOK_EV) + gain).exp2();
                for (texel_name, texel) in TEXELS {
                    eprintln!(
                        "| {frame} | {reflectance} | {meter} | {gain:+.2} | {texel_name} | {:.3} | {:.3} |",
                        texel * e * k,
                        veil * k
                    );
                }
            }
        }
    }
}

/// The film's low-sun shots under the plain meter (what the meter was),
/// beam only (the first sunlit form, which earlier films were rendered
/// with) and the meter's law (beam and sky): the exposure in stops over
/// daylight's, and the weights split into the ground's beam, the sky's sun
/// share and the floor's share of every node. The meter's CPU twin, on the
/// smooth ellipsoid: no relief, no tiles, not the GPU's frame path.
#[test]
#[ignore = "a measurement, not a check"]
fn the_film_shots_under_three_laws() {
    // 2026-12-21T08:15Z, 15:50Z; 2026-06-17T17:48Z, 20:56Z; 2026-06-21T17:30Z.
    let (dec_dawn, dec_dusk) = (1_797_840_900.0, 1_797_868_200.0);
    let (june_start, june_dusk) = (1_781_718_480.0, 1_781_729_760.0);
    let june_evening = 1_782_063_000.0;
    let film = |name: &str, at: Geodetic, heading: f64, pitch: f64, fovy: f64, t: f64| Shot {
        fovy,
        aspect: 16.0 / 9.0,
        ..Shot::new(name, at, heading, pitch, t)
    };
    let pic = geodetic(0.0478, 42.8945, 3_200.0);
    let dune = geodetic(-1.2130, 44.6000, 220.0);
    let arguin = geodetic(-1.214, 44.586, 143.0);
    let mut shots = vec![
        film(
            "P01 first frame (Pic du Midi, dawn)",
            pic,
            58.8,
            0.0,
            30.0,
            dec_dawn,
        ),
        film("P01 last frame", pic, 58.8, 0.0, 30.0, dec_dawn + 835.0),
        film(
            "P14 first frame (Pilat, December sunset)",
            dune,
            221.0,
            -10.0,
            55.0,
            dec_dusk,
        ),
        film(
            "P14 middle frame",
            dune,
            216.5,
            -10.0,
            55.0,
            dec_dusk + 1_350.0,
        ),
        film(
            "P14 last frame",
            dune,
            212.0,
            -10.0,
            55.0,
            dec_dusk + 2_700.0,
        ),
        film(
            "P11 first frame (Pilat, June)",
            arguin,
            307.0,
            -5.0,
            24.0,
            june_start,
        ),
        film("P11 dusk, wide", arguin, 307.0, -3.0, 24.0, june_dusk),
        film(
            "P11 dusk, end framing",
            arguin,
            307.0,
            -2.65,
            5.9,
            june_dusk,
        ),
        film(
            "P13 (Pyrenees, mid sun)",
            geodetic(1.0, 42.8, 9_000.0),
            191.5,
            -10.0,
            60.0,
            june_evening,
        ),
    ];
    shots.extend(shots_far());
    eprintln!(
        "| frame | sun | plain EV | beam only EV | meter EV | meter − beam only | beam only weights: beam / floor | meter weights: beam / sky / floor |"
    );
    eprintln!("|---|---|---|---|---|---|---|---|");
    for shot in &shots {
        let (eye, forward, right, up) = shot.axes();
        let half = (shot.fovy.to_radians() / 2.0).tan();
        let ground = Geodetic {
            height: 0.0,
            ..shot.at
        };
        let rays = metering(
            eye,
            forward,
            right * half * shot.aspect,
            up * half,
            &AtmosphereFrame::at(ground),
            0.0,
        );
        let model = model();
        let (_, read) = model.light_metered(model, ground, shot.moment(), &rays, FILM);
        let read = read.expect("metered");
        let main = exposed(&read, plain(&read));
        let old = exposed(&read, beam_only(&read));
        let w = exposed(&read, beam_and_sky(&read));
        let s = &read.sums;
        let most = s.most_beam + read.epsilon;
        let (beam, sky, floor) = (
            s.beam_weight / most,
            s.sky_weight,
            read.epsilon / most * s.weight,
        );
        let sun = Sun::seen_from(shot.instant, shot.at).map_or(f64::NAN, |s| s.elevation_deg);
        eprintln!(
            "| {} | {sun:+.1}° | {:+.2} | {:+.2} | {:+.2} | {:+.2} | {:.1} / {:.1} | {:.1} / {:.1} / {:.1} |",
            shot.name,
            main.gain,
            old.gain,
            w.gain,
            w.gain - old.gain,
            beam,
            floor,
            beam,
            sky,
            floor
        );
    }
}

/// The whole Earth from 30 000 km: the shots the meter was written for.
fn shots_far() -> Vec<Shot> {
    shots()
        .into_iter()
        .filter(|s| s.name.starts_with("space:"))
        .collect()
}

/// A December sunset over the Pilat dune from 220 m, the sun 4.5° up in the
/// frame: the glow about it takes most of a stop from the sunlit ground. The
/// sky weighs by the sun's share of its light, as much as a third of the
/// ground's weight, and the frame is exposed 0.82 stop under its ground
/// alone (measured; the beam-only form exposes it as its ground). A
/// statement of the law, not a bound on the picture: a change of law shows
/// here first.
#[test]
#[ignore = "slow: the meter at a low sun over sunlit ground, ~10 s in debug"]
fn the_glow_about_a_low_sun_takes_most_of_a_stop_from_the_sunlit_ground() {
    let shot = Shot {
        fovy: 55.0,
        aspect: 16.0 / 9.0,
        ..Shot::new(
            "Pilat, December sunset",
            geodetic(-1.2130, 44.6000, 220.0),
            221.0,
            -10.0,
            1_797_868_200.0,
        )
    };
    let (eye, forward, right, up) = shot.axes();
    let half = (shot.fovy.to_radians() / 2.0).tan();
    let ground = Geodetic {
        height: 0.0,
        ..shot.at
    };
    // The frame's lines of sight on a grid, each a ground point where it
    // meets the planet (a sphere through the place's ground) or the sky
    // along it: the meter's nodes, without its cells' averaging.
    let radius = geodetic_to_ecef(ground).length();
    let (across, down) = (32, 18);
    let mut rays = Vec::new();
    for i in 0..across {
        for j in 0..down {
            let x = (f64::from(i) + 0.5) / f64::from(across) * 2.0 - 1.0;
            let y = (f64::from(j) + 0.5) / f64::from(down) * 2.0 - 1.0;
            let d = (forward + right * (half * shot.aspect * x) + up * (half * y)).normalize();
            let b = eye.dot(d);
            let disc = b * b - (eye.length_squared() - radius * radius);
            let t = -b - disc.max(0.0).sqrt();
            rays.push(if disc >= 0.0 && t > 0.0 {
                Metered::Ground {
                    eye,
                    point: eye + d * t,
                }
            } else {
                Metered::Sky { eye, direction: d }
            });
        }
    }
    let on_ground: Vec<Metered> = rays
        .iter()
        .copied()
        .filter(|m| matches!(m, Metered::Ground { .. }))
        .collect();
    assert!(
        !on_ground.is_empty() && on_ground.len() < rays.len(),
        "the frame holds ground and sky"
    );
    let model = model();
    let exposure = |metered: &[Metered]| {
        let (light, _) = model.light_metered(model, ground, shot.moment(), metered, FILM);
        f64::from(light.illumination.exposure_offset_ev_under(&FILM.camera))
    };
    let (frame, ground_alone) = (exposure(&rays), exposure(&on_ground));
    let taken = frame - ground_alone;
    // −0.68 EV under the calibrated air (aerosol depth 0.085, anisotropy
    // 0.57: a glow less forward than the former air's 0.8, which took
    // −0.82), measured on 21 Dec. 2026.
    assert!(
        (taken + 0.68).abs() < 0.1,
        "the glow takes {taken:+.2} EV: the frame {frame:+.2} EV, its ground alone {ground_alone:+.2} EV"
    );
}
