// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sky measurements of 2014 (Kider et al., "A Framework for the
//! Experimental Comparison of Solar and Skydome Illumination", Apache-2.0):
//! 81 directions of the sky's spectral radiance per capture, from a roof
//! at 42.443449° N, 76.481962° W.
//!
//! Read from the captures' archives once unpacked (`bsdtar`, into a
//! directory of its own): one directory per capture, named
//! `YYYY-MM-DD___HH.MM.00`, the time local (EDT, UTC−4: the pyranometer's
//! 650 W/m² at 09:30 is a sun 41° up, not one under the horizon at 09:30
//! UTC); one text file per direction, named `…_-_<n>____<azimuth>___<elevation>.asd.rad.txt`,
//! a wavelength in nm and a radiance per line after one header line.
//!
//! The scanner's azimuth convention is not written down: it is found from
//! the data ([`azimuth_convention`]), as the turn and the sense under which
//! the radiance falls fastest away from the computed sun.

use std::path::Path;

use glam::DVec3;

/// The roof's latitude and longitude, degrees.
pub const LATITUDE: f64 = 42.443_449;
pub const LONGITUDE: f64 = -76.481_962;
/// The capture times' offset from UTC, hours.
pub const UTC_OFFSET_H: f64 = -4.0;

/// One direction of one capture: the scanner's own azimuth and the
/// elevation, degrees, and the radiance averaged over ±5 nm around each
/// channel.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub azimuth: f64,
    pub elevation: f64,
    pub radiance: [f64; 3],
}

/// One capture: its name, the sun's elevation and true azimuth (degrees,
/// azimuth from north through east) and its samples.
#[derive(Debug, Clone)]
pub struct Capture {
    pub name: String,
    pub sun_elevation: f64,
    pub sun_azimuth: f64,
    pub samples: Vec<Sample>,
}

/// The sun's elevation and azimuth (degrees) at a local time: the NOAA
/// general solar position (fractional year), good to a tenth of a degree.
pub fn sun_position(year: i32, day_of_year: u32, hour_utc: f64) -> (f64, f64) {
    let _ = year;
    let g =
        2.0 * std::f64::consts::PI / 365.0 * (day_of_year as f64 - 1.0 + (hour_utc - 12.0) / 24.0);
    let eqt = 229.18
        * (0.000_075 + 0.001_868 * g.cos()
            - 0.032_077 * g.sin()
            - 0.014_615 * (2.0 * g).cos()
            - 0.040_849 * (2.0 * g).sin());
    let dec = 0.006_918 - 0.399_912 * g.cos() + 0.070_257 * g.sin() - 0.006_758 * (2.0 * g).cos()
        + 0.000_907 * (2.0 * g).sin()
        - 0.002_697 * (3.0 * g).cos()
        + 0.001_48 * (3.0 * g).sin();
    let true_solar_minutes = hour_utc * 60.0 + eqt + 4.0 * LONGITUDE;
    let ha = (true_solar_minutes / 4.0 - 180.0).to_radians();
    let lat = LATITUDE.to_radians();
    let cz = lat.sin() * dec.sin() + lat.cos() * dec.cos() * ha.cos();
    let elevation = 90.0 - cz.clamp(-1.0, 1.0).acos().to_degrees();
    let azimuth = (ha
        .sin()
        .atan2(ha.cos() * lat.sin() - dec.tan() * lat.cos())
        .to_degrees()
        + 180.0)
        .rem_euclid(360.0);
    (elevation, azimuth)
}

fn day_of_year(year: i32, month: u32, day: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    days[..(month as usize - 1)].iter().sum::<u32>() + day
}

/// Parse `YYYY-MM-DD___HH.MM.00`.
fn capture_time(name: &str) -> Option<(i32, u32, u32, f64)> {
    let (date, time) = name.split_once("___")?;
    let mut d = date.split('-').map(|x| x.parse::<u32>().ok());
    let (y, m, dd) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split('.').map(|x| x.parse::<f64>().ok());
    let (h, mi) = (t.next()??, t.next()??);
    Some((y as i32, m, dd, h + mi / 60.0))
}

/// Parse `…_-_<n>____<azimuth>___<elevation>.asd.rad.txt`.
fn sample_direction(file: &str) -> Option<(f64, f64)> {
    let stem = file.strip_suffix(".asd.rad.txt")?;
    let (_, rest) = stem.rsplit_once("_-_")?;
    let (_, rest) = rest.split_once("____")?;
    let (az, el) = rest.split_once("___")?;
    let (az, el) = (az.parse().ok()?, el.parse().ok()?);
    Some((az, el))
}

/// The radiance over ±5 nm around each of `um`.
fn read_spectrum(path: &Path, um: [f64; 3]) -> Result<[f64; 3], String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut sums = [(0.0f64, 0usize); 3];
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace().map(str::parse::<f64>);
        let (Some(Ok(nm)), Some(Ok(r))) = (cols.next(), cols.next()) else {
            continue;
        };
        for (c, l) in um.iter().enumerate() {
            if (nm - l * 1000.0).abs() <= 5.0 && r.is_finite() {
                sums[c].0 += r;
                sums[c].1 += 1;
            }
        }
    }
    if sums.iter().any(|s| s.1 < 5) {
        return Err(format!("{}: no spectrum near the channels", path.display()));
    }
    Ok(sums.map(|(s, n)| s / n as f64))
}

/// Every capture under `root`, a directory per capture. A capture holding
/// a direction twice (a scan repeated) keeps the first.
pub fn read_captures(root: &Path, um: [f64; 3]) -> Result<Vec<Capture>, String> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| capture_time(n).is_some())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let (y, m, d, local) = capture_time(&name).ok_or("time")?;
        let (sun_elevation, sun_azimuth) =
            sun_position(y, day_of_year(y, m, d), local - UTC_OFFSET_H);
        let dir = root.join(&name);
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        files.sort();
        let mut samples: Vec<Sample> = Vec::new();
        for f in files {
            let Some((azimuth, elevation)) = sample_direction(&f) else {
                continue;
            };
            if samples
                .iter()
                .any(|s| s.azimuth == azimuth && s.elevation == elevation)
            {
                continue;
            }
            let radiance = read_spectrum(&dir.join(&f), um)?;
            samples.push(Sample {
                azimuth,
                elevation,
                radiance,
            });
        }
        if samples.len() >= 40 {
            out.push(Capture {
                name,
                sun_elevation,
                sun_azimuth,
                samples,
            });
        }
    }
    Ok(out)
}

/// A unit vector, `z` up, `y` north, `x` east, from an azimuth and an
/// elevation in degrees.
pub fn direction(azimuth: f64, elevation: f64) -> DVec3 {
    let (a, e) = (azimuth.to_radians(), elevation.to_radians());
    DVec3::new(e.cos() * a.sin(), e.cos() * a.cos(), e.sin())
}

/// The scanner's convention: true azimuth = `offset + sense × azimuth`.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Convention {
    pub sense: f64,
    pub offset: f64,
    /// The summed correlation it reaches, and the other sense's best.
    pub score: f64,
    pub other_sense_score: f64,
}

impl Convention {
    pub fn true_azimuth(&self, azimuth: f64) -> f64 {
        (self.offset + self.sense * azimuth).rem_euclid(360.0)
    }
}

/// The convention under which the log radiance in the green correlates
/// best with the cosine of the angle to the sun, within 45° of it: a whole
/// degree of turn, either sense.
pub fn azimuth_convention(captures: &[Capture]) -> Convention {
    let score = |sense: f64, offset: f64| -> f64 {
        captures
            .iter()
            .map(|c| {
                let sun = direction(c.sun_azimuth, c.sun_elevation);
                let pts: Vec<(f64, f64)> = c
                    .samples
                    .iter()
                    .map(|s| {
                        let v = direction(offset + sense * s.azimuth, s.elevation);
                        (v.dot(sun), s.radiance[1].max(1e-12).ln())
                    })
                    .filter(|(cos, _)| *cos > 45f64.to_radians().cos())
                    .collect();
                correlation(&pts)
            })
            .sum()
    };
    let best = |sense: f64| -> (f64, f64) {
        (0..360).map(|o| (score(sense, o as f64), o as f64)).fold(
            (f64::NEG_INFINITY, 0.0),
            |a, b| if b.0 > a.0 { b } else { a },
        )
    };
    let (pos, neg) = (best(1.0), best(-1.0));
    let (sense, (s, o), other) = if neg.0 > pos.0 {
        (-1.0, neg, pos.0)
    } else {
        (1.0, pos, neg.0)
    };
    Convention {
        sense,
        offset: o,
        score: s,
        other_sense_score: other,
    }
}

fn correlation(pts: &[(f64, f64)]) -> f64 {
    if pts.len() < 5 {
        return 0.0;
    }
    let n = pts.len() as f64;
    let (mx, my) = (
        pts.iter().map(|p| p.0).sum::<f64>() / n,
        pts.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in pts {
        sxy += (x - mx) * (y - my);
        sxx += (x - mx).powi(2);
        syy += (y - my).powi(2);
    }
    if sxx <= 0.0 || syy <= 0.0 {
        0.0
    } else {
        sxy / (sxx * syy).sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read() {
        assert_eq!(
            sample_direction("2013-05-27___10.45.00_-_16____180.0___12.1151.asd.rad.txt"),
            Some((180.0, 12.1151))
        );
        assert_eq!(
            sample_direction("2013-05-27___10.45.00_-_6____67.5___12.1151.asd.rad.txt"),
            Some((67.5, 12.1151))
        );
        let t = capture_time("2013-09-24___13.40.00");
        assert_eq!(t, Some((2013, 9, 24, 13.0 + 40.0 / 60.0)));
        assert_eq!(day_of_year(2013, 9, 24), 267);
    }

    #[test]
    fn the_sun_stands_where_the_almanac_puts_it() {
        // Solar noon in Ithaca on 2013-06-21 is near 13:08 EDT (the
        // longitude 1.48° west of the zone's meridian, the equation of time
        // −1.7 min), the sun 71.0° up (90 − 42.44 + 23.44) and due south.
        let (el, az) = sun_position(2013, day_of_year(2013, 6, 21), 13.0 + 8.0 / 60.0 + 4.0);
        assert!((el - 71.0).abs() < 0.3, "{el}");
        assert!((az - 180.0).abs() < 2.0, "{az}");
    }
}
