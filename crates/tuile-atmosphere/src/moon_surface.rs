// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The Moon's surface: its albedo and its relief, on one global grid of
//! four cells a degree, and how they lay the disc's light out.
//!
//! # The table
//!
//! `moon.surface`, embedded on native targets and retrieved on wasm
//! ([`crate::data`]), made by `scripts/moon-surface.py` from the
//! public archive, every input named by its product id and SHA-256 there and
//! credited in `NOTICE`:
//!
//! - the albedo: the Lunar Reconnaissance Orbiter Camera's Wide Angle
//!   Camera mosaic at 566 nm, photometrically normalised to incidence = phase
//!   = 60°, emission = 0° by Hapke parameter maps (Sato et al. 2014, *JGR
//!   Planets* 119, 1775; Sato et al. 2017, *Icarus* 296, 216) — each cell
//!   the mean of the 361 pixels of 400 m it holds; beyond 70° of latitude,
//!   which the mosaic does not reach, the Lunar Orbiter Laser Altimeter's
//!   1064 nm normal albedo (Lemelin et al. 2016) scaled onto it by a line
//!   fitted where both are;
//! - the relief: the Lunar Orbiter Laser Altimeter's shape map at four
//!   cells a degree, radius minus 1 737.4 km, to two metres.
//!
//! The albedo is held to 256 levels a geometric step apart (under half a
//! percent of a cell's albedo off), and each row is stored as differences
//! along it, the heights' low and high bytes apart, so that the transport's
//! own compression finds what repeats: 3.1 MB, 1.9 MB under gzip.
//!
//! The grid is pixel-registered: 1440 × 720 cells, the first row the
//! northernmost, the first column from 0° to 0.25° east, in the Moon's
//! mean-Earth/polar-axis frame — the frame [`crate::moon::ecef_to_moon`]
//! turns the Earth's into. A cell is 7.6 km of the Moon's equator: the
//! table holds the maria, the bright craters and their rays, the basins and
//! the large craters' walls, and nothing under some fifteen kilometres.
//!
//! # The disc
//!
//! The albedo moves the disc's light about and never adds any: a point's
//! radiance is Akimov's law at its own facing — the relief tilting it —
//! times its albedo over the near side's mean ([`MoonSurface::near_side_mean`]),
//! and the disc's total is still the Moon's published law
//! ([`crate::moon_irradiance`]), [`MoonSurface::disc`] working out the
//! means that keep it so. The relief shades: a slope towards the sun is
//! brighter, one away darker, the terminator ragged where the ground
//! rises and falls. It casts no shadows.

use glam::{DMat3, DVec3};

use crate::moon::MOON_RADIUS;
use crate::moon_light::akimov;

/// Cells a degree of the table.
pub const MOON_SURFACE_CELLS_PER_DEGREE: u32 = 4;

const MAGIC: &[u8; 8] = b"MOONSRF2";

/// The heights' step in the table, metres.
const HEIGHT_STEP_M: f32 = 2.0;

/// The Moon's albedo and relief on the table's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct MoonSurface {
    pub width: u32,
    pub height: u32,
    /// I/F at 566 nm, normalised to incidence = phase = 60°, emission = 0°:
    /// row by row, north to south, each row from 0° east.
    pub albedo: Vec<f32>,
    /// Height above a sphere of [`MOON_RADIUS`], metres, laid out the same.
    pub heights: Vec<f32>,
}

/// The embedded table, read once. Native targets only: on wasm the table is
/// retrieved, and read from what arrived ([`crate::data::SkyData::moon`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn moon_surface() -> &'static MoonSurface {
    &crate::data::embedded::moon().surface
}

/// The disc's means with the surface laid on it ([`MoonSurface::disc`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceDisc {
    /// The mean over the disc of Akimov's law at each point's own facing
    /// times its albedo over the near side's: what the sunlit radiance is
    /// divided by, so that the disc's light stays its law's.
    pub lit_mean: f64,
    /// The mean over the disc of the albedo over the near side's: what the
    /// earthshine is divided by.
    pub albedo_mean: f64,
}

impl MoonSurface {
    /// A table `scripts/moon-surface.py` wrote, little-endian: `MOONSRF2`,
    /// its width and height (u32); the albedo's 256 levels (u16, I/F ×
    /// 65 536); a byte a cell, the albedo's level; the heights in steps of
    /// two metres (i16 a cell), every low byte and then every high byte.
    /// Both grids row by row, north to south, each row as differences to
    /// the cell before, the first to nought, wrapping.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or("not a Moon surface table")?;
        let word = |i: usize| -> Result<u32, String> {
            rest.get(4 * i..4 * i + 4)
                .map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")))
                .ok_or_else(|| "a Moon surface table cut short".to_owned())
        };
        let (width, height) = (word(0)?, word(1)?);
        let n = width as usize * height as usize;
        let body = &rest[8..];
        if width == 0 || body.len() != 512 + 3 * n {
            return Err(format!(
                "a Moon surface table of {width} x {height} in {} bytes",
                bytes.len()
            ));
        }
        let (ladder, cells) = body.split_at(512);
        let levels: Vec<f32> = ladder
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&l| f32::from(u16::from_le_bytes(l)) / 65_536.0)
            .collect();
        let (index, planes) = cells.split_at(n);
        let (low, high) = planes.split_at(n);
        let w = width as usize;
        let mut albedo = Vec::with_capacity(n);
        let mut heights = Vec::with_capacity(n);
        for row in 0..height as usize {
            let (mut level, mut step) = (0u8, 0u16);
            for i in row * w..(row + 1) * w {
                level = level.wrapping_add(index[i]);
                step = step.wrapping_add(u16::from_le_bytes([low[i], high[i]]));
                albedo.push(levels[usize::from(level)]);
                // The step's bits as the signed count they were written as.
                heights.push(f32::from(step as i16) * HEIGHT_STEP_M);
            }
        }
        Ok(Self {
            width,
            height,
            albedo,
            heights,
        })
    }

    /// A cell's size, radians.
    fn cell(&self) -> f64 {
        std::f64::consts::TAU / f64::from(self.width)
    }

    /// `grid` read bilinearly at latitude `lat` and east longitude `lon`
    /// (radians): wrapping in longitude, held at the poles' rows.
    fn bilinear(&self, grid: &[f32], lat: f64, lon: f64) -> f64 {
        let c = self.cell();
        let (w, h) = (self.width as i64, self.height as i64);
        // Cell centres at (i + ½) cells: row 0 at 90° − ½ cell.
        let x = lon.rem_euclid(std::f64::consts::TAU) / c - 0.5;
        let y = (std::f64::consts::FRAC_PI_2 - lat) / c - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |i: i64, j: i64| {
            let i = i.rem_euclid(w);
            let j = j.clamp(0, h - 1);
            f64::from(grid[(j * w + i) as usize])
        };
        let (i, j) = (x0 as i64, y0 as i64);
        let top = at(i, j) * (1.0 - fx) + at(i + 1, j) * fx;
        let bottom = at(i, j + 1) * (1.0 - fx) + at(i + 1, j + 1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// The albedo at latitude `lat` and east longitude `lon`, radians.
    pub fn albedo_at(&self, lat: f64, lon: f64) -> f64 {
        self.bilinear(&self.albedo, lat, lon)
    }

    /// The height at latitude `lat` and east longitude `lon`, metres.
    pub fn height_at(&self, lat: f64, lon: f64) -> f64 {
        self.bilinear(&self.heights, lat, lon)
    }

    /// The ground's normal at the unit `q` of the Moon's frame: the
    /// sphere's, tilted by the relief's slopes, each a difference of the
    /// heights a cell either side.
    pub fn normal_at(&self, q: DVec3) -> DVec3 {
        let (lat, lon) = lat_lon(q);
        let d = self.cell();
        let cos_lat = lat.cos().max(d);
        let east_slope = (self.height_at(lat, lon + d) - self.height_at(lat, lon - d))
            / (2.0 * d * MOON_RADIUS * cos_lat);
        let north_slope =
            (self.height_at(lat + d, lon) - self.height_at(lat - d, lon)) / (2.0 * d * MOON_RADIUS);
        let east = DVec3::new(-lon.sin(), lon.cos(), 0.0);
        let north = DVec3::new(-lat.sin() * lon.cos(), -lat.sin() * lon.sin(), lat.cos());
        (q - east * east_slope - north * north_slope).normalize()
    }

    /// The near side's mean albedo: over the hemisphere about the point
    /// under the Earth (0°, 0°), each cell weighted by the disc's area it
    /// makes seen from there — the albedo the Moon's published light, at
    /// full, is of.
    pub fn near_side_mean(&self) -> f64 {
        let c = self.cell();
        let (mut sum, mut weight) = (0.0, 0.0);
        for j in 0..self.height {
            let lat = std::f64::consts::FRAC_PI_2 - (f64::from(j) + 0.5) * c;
            for i in 0..self.width {
                let lon = (f64::from(i) + 0.5) * c;
                // Seen from the Earth: the cosine of the emission, times
                // the cell's area, cos lat.
                let w = (lat.cos() * lon.cos()).max(0.0) * lat.cos();
                sum += w * f64::from(self.albedo[(j * self.width + i) as usize]);
                weight += w;
            }
        }
        sum / weight
    }

    /// [`Self::near_side_mean`], worked out once for the embedded table.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn embedded_near_side_mean() -> f64 {
        crate::data::embedded::moon().near_side_mean
    }

    /// The disc's light at the point of its surface whose normal, before
    /// the relief, is `n` (the Earth's frame): Akimov's law at phase `alpha`
    /// at its tilted facing, times its albedo over `mean`; and that albedo
    /// ratio alone. `sunward` is the unit across the sky towards the sun,
    /// `to_eye` the unit from the Moon to the eye, `body` the turn into the
    /// Moon's frame.
    pub fn law_at(
        &self,
        n: DVec3,
        alpha: f64,
        sunward: DVec3,
        to_eye: DVec3,
        body: DMat3,
        mean: f64,
    ) -> (f64, f64) {
        let q = (body * n).normalize();
        let (lat, lon) = lat_lon(q);
        let ratio = self.albedo_at(lat, lon) / mean;
        let tilted = body.transpose() * self.normal_at(q);
        // Across the plane of the phase as `seen.wgsl` has it: the way to
        // the Moon crossed with the way to the sun.
        let across = (-to_eye).cross(sunward);
        let lit = akimov(
            alpha,
            tilted.dot(sunward),
            tilted.dot(across),
            tilted.dot(to_eye),
        );
        (ratio * lit, ratio)
    }

    /// The means the disc's light is divided by, the surface laid on it: at
    /// phase `alpha`, `to_moon` the unit from the eye to the Moon, `sunward`
    /// the unit across the sky towards the sun, `body` the turn into the
    /// Moon's frame. `flat_mean` is the law's own mean over a uniform,
    /// smooth disc ([`crate::moon_light::MoonDisc::mean`]).
    ///
    /// The sunlit mean is summed where the light is: on a grid of the lit
    /// part's photometric coordinates, a rectangle — photometric longitude
    /// `γ ∈ [α − π/2, π/2]` and latitude `β ∈ [−π/2, π/2]`, each cell
    /// weighted by the disc's area it makes, `cos²β cos γ` — so that the
    /// thinnest crescent is summed as finely as a full Moon; and taken as a
    /// ratio to the same sum without the surface, the grid's error
    /// cancelling. The albedo's mean is summed on a grid of the disc.
    pub fn disc(
        &self,
        alpha: f64,
        to_moon: DVec3,
        sunward: DVec3,
        body: DMat3,
        flat_mean: f64,
        mean: f64,
    ) -> SurfaceDisc {
        const STEPS: i32 = 64;
        let steps = f64::from(STEPS);
        let to_eye = -to_moon;
        let across = to_moon.cross(sunward);
        let half_pi = std::f64::consts::FRAC_PI_2;
        let (mut lit, mut flat) = (0.0, 0.0);
        for a in 0..STEPS {
            let gamma =
                alpha - half_pi + (std::f64::consts::PI - alpha) * (f64::from(a) + 0.5) / steps;
            for b in 0..STEPS {
                let beta = std::f64::consts::PI * ((f64::from(b) + 0.5) / steps - 0.5);
                let w = beta.cos() * beta.cos() * gamma.cos();
                let (x1, x2, mu) = (
                    beta.cos() * gamma.sin(),
                    beta.sin(),
                    beta.cos() * gamma.cos(),
                );
                let n = sunward * x1 + across * x2 + to_eye * mu;
                lit += w * self.law_at(n, alpha, sunward, to_eye, body, mean).0;
                flat += w * akimov(alpha, x1, x2, mu);
            }
        }
        let (mut albedo, mut count) = (0.0, 0.0);
        for a in 0..STEPS {
            for b in 0..STEPS {
                let x1 = (2.0 * (f64::from(a) + 0.5) / steps) - 1.0;
                let x2 = (2.0 * (f64::from(b) + 0.5) / steps) - 1.0;
                let r2 = x1 * x1 + x2 * x2;
                if r2 >= 1.0 {
                    continue;
                }
                let n = sunward * x1 + across * x2 + to_eye * (1.0 - r2).sqrt();
                albedo += self.law_at(n, alpha, sunward, to_eye, body, mean).1;
                count += 1.0;
            }
        }
        SurfaceDisc {
            // A Moon a hair from new: no sunlit mean to speak of, and its
            // sunlit share nought all the same.
            lit_mean: if flat > 1e-12 {
                flat_mean * lit / flat
            } else {
                flat_mean
            },
            albedo_mean: albedo / count,
        }
    }
}

impl MoonSurface {
    /// The table as a shader reads it (`moon_ground` in `seen.wgsl`): two
    /// values a texel, the albedo and the height over the Moon's radius,
    /// its columns from 180° west — a meridian no eye on the Earth sees,
    /// where a sampler clamped at the edges leaves its seam — and `levels`
    /// mip levels, each texel of one the mean of four of the level before.
    /// Each level: its width, its height and its texels.
    pub fn texture_levels(&self, levels: u32) -> Vec<(u32, u32, Vec<[f32; 2]>)> {
        let (w, h) = (self.width as usize, self.height as usize);
        let half = w / 2;
        let first: Vec<[f32; 2]> = (0..w * h)
            .map(|k| {
                let (j, i) = (k / w, k % w);
                let from = j * w + (i + half) % w;
                [
                    self.albedo[from],
                    (f64::from(self.heights[from]) / MOON_RADIUS) as f32,
                ]
            })
            .collect();
        let mut out = vec![(self.width, self.height, first)];
        for _ in 1..levels {
            let (pw, ph, prev) = out.last().expect("the first level");
            let (nw, nh) = (pw / 2, ph / 2);
            let at = |i: u32, j: u32| prev[(j * pw + i) as usize];
            let next = (0..nw * nh)
                .map(|k| {
                    let (j, i) = (k / nw, k % nw);
                    let four = [
                        at(2 * i, 2 * j),
                        at(2 * i + 1, 2 * j),
                        at(2 * i, 2 * j + 1),
                        at(2 * i + 1, 2 * j + 1),
                    ];
                    [0, 1].map(|c| 0.25 * four.iter().map(|t| t[c]).sum::<f32>())
                })
                .collect();
            out.push((nw, nh, next));
        }
        out
    }
}

/// Latitude and east longitude, radians, of the unit `q` of the Moon's
/// frame.
fn lat_lon(q: DVec3) -> (f64, f64) {
    (q.z.clamp(-1.0, 1.0).asin(), q.y.atan2(q.x))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn degrees(lat: f64, lon: f64) -> (f64, f64) {
        (lat.to_radians(), lon.to_radians())
    }

    #[test]
    fn the_committed_table_is_the_whole_moon_at_four_cells_a_degree() {
        let s = moon_surface();
        assert_eq!((s.width, s.height), (1440, 720));
        assert_eq!(s.albedo.len(), 1440 * 720);
        assert!(s.albedo.iter().all(|&a| a > 0.0 && a < 0.2));
        // The relief between the South Pole–Aitken basin's floor and the
        // far side's highlands: some −9 km and +10.5 km about 1 737.4 km.
        let (lo, hi) = s
            .heights
            .iter()
            .fold((f32::MAX, f32::MIN), |(l, h), &v| (l.min(v), h.max(v)));
        assert!((-9_500.0..-8_000.0).contains(&lo), "{lo}");
        assert!((10_000.0..11_000.0).contains(&hi), "{hi}");
    }

    /// `levels`, and the cells' level indices and heights (in steps), coded
    /// as `scripts/moon-surface.py` codes them.
    fn coded(width: u32, levels: &[u16; 256], index: &[u8], steps: &[i16]) -> Vec<u8> {
        let w = width as usize;
        let along = |v: &[u16]| -> Vec<u16> {
            v.chunks(w)
                .flat_map(|row| {
                    (0..row.len()).map(|i| {
                        let before = if i == 0 { 0 } else { row[i - 1] };
                        row[i].wrapping_sub(before)
                    })
                })
                .collect()
        };
        let index: Vec<u16> = index.iter().map(|&i| u16::from(i)).collect();
        let steps: Vec<u16> = steps.iter().map(|&h| h as u16).collect();
        let mut out = MAGIC.to_vec();
        out.extend(width.to_le_bytes());
        out.extend((index.len() as u32 / width).to_le_bytes());
        out.extend(levels.iter().flat_map(|l| l.to_le_bytes()));
        out.extend(along(&index).iter().map(|&d| d as u8));
        let d = along(&steps);
        out.extend(d.iter().map(|&d| d as u8));
        out.extend(d.iter().map(|&d| (d >> 8) as u8));
        out
    }

    #[test]
    fn a_table_is_read_back_from_its_rows_differences_and_byte_planes() {
        let mut levels = [0u16; 256];
        for (i, l) in levels.iter_mut().enumerate() {
            *l = 800 + 25 * i as u16;
        }
        // Rows that climb and fall through nought, wrap a byte's range and
        // reach both ends of the ladder and of the heights.
        let index = [0, 255, 3, 200, 7, 7, 254, 0];
        let steps = [-4_439, 5_252, -1, 0, 300, -300, i16::MAX, i16::MIN];
        let s = MoonSurface::from_bytes(&coded(4, &levels, &index, &steps)).expect("a table");
        assert_eq!((s.width, s.height), (4, 2));
        for i in 0..8 {
            let level = f32::from(levels[usize::from(index[i])]) / 65_536.0;
            assert_eq!(s.albedo[i], level, "cell {i}");
            assert_eq!(s.heights[i], f32::from(steps[i]) * 2.0, "cell {i}");
        }
        // A table cut short is refused, not read.
        let whole = coded(4, &levels, &index, &steps);
        assert!(MoonSurface::from_bytes(&whole[..whole.len() - 1]).is_err());
    }

    #[test]
    fn the_maria_are_darker_than_the_highlands() {
        let s = moon_surface();
        // Mare Tranquillitatis and Mare Serenitatis against the highlands
        // south of Mare Nectaris and the far side's.
        let maria = [
            degrees(8.5, 31.4),
            degrees(28.0, 17.5),
            degrees(-20.0, -18.0),
        ];
        let highlands = [
            degrees(-30.0, 30.0),
            degrees(10.0, 150.0),
            degrees(-45.0, 0.0),
        ];
        let mean = |points: &[(f64, f64)]| {
            points.iter().map(|&(a, b)| s.albedo_at(a, b)).sum::<f64>() / points.len() as f64
        };
        let ratio = mean(&highlands) / mean(&maria);
        // At 566 nm the highlands are about twice as bright as the maria.
        assert!((1.5..2.5).contains(&ratio), "{ratio}");
        // Tycho's floor and rays: among the brightest of the near side.
        let tycho = s.albedo_at(-43.3f64.to_radians(), -11.2f64.to_radians());
        assert!(tycho > mean(&highlands), "{tycho}");
    }

    #[test]
    fn the_south_pole_aitken_basin_is_deep_and_the_highlands_high() {
        let s = moon_surface();
        let basin = s.height_at(-53.0f64.to_radians(), -169.0f64.to_radians());
        let highlands = s.height_at(5.0f64.to_radians(), -158.0f64.to_radians());
        assert!(basin < -4_000.0, "{basin}");
        assert!(highlands > 5_000.0, "{highlands}");
    }

    #[test]
    fn longitudes_wrap_and_reads_agree_with_the_cells() {
        let s = moon_surface();
        let c = s.cell();
        // At a cell's centre the bilinear read is the cell.
        let (j, i) = (300u32, 7u32);
        let lat = std::f64::consts::FRAC_PI_2 - (f64::from(j) + 0.5) * c;
        let lon = (f64::from(i) + 0.5) * c;
        let cell = f64::from(s.albedo[(j * s.width + i) as usize]);
        assert!((s.albedo_at(lat, lon) - cell).abs() < 1e-12);
        assert!((s.albedo_at(lat, lon - std::f64::consts::TAU) - cell).abs() < 1e-12);
        // Across the meridian of 0°: between the last column and the first.
        let last = f64::from(s.albedo[(j * s.width + s.width - 1) as usize]);
        let first = f64::from(s.albedo[(j * s.width) as usize]);
        assert!((s.albedo_at(lat, 0.0) - 0.5 * (last + first)).abs() < 1e-9);
    }

    #[test]
    fn the_shaders_table_starts_at_the_far_meridian_and_halves_by_level() {
        let s = moon_surface();
        let levels = s.texture_levels(5);
        let sizes: Vec<_> = levels.iter().map(|(w, h, t)| (*w, *h, t.len())).collect();
        assert_eq!(
            sizes,
            [
                (1440, 720, 1440 * 720),
                (720, 360, 720 * 360),
                (360, 180, 360 * 180),
                (180, 90, 180 * 90),
                (90, 45, 90 * 45)
            ]
        );
        let (_, _, first) = &levels[0];
        // Its first column is the table's column of 180° east.
        assert_eq!(first[300 * 1440][0], s.albedo[300 * 1440 + 720]);
        assert_eq!(
            first[300 * 1440][1],
            (f64::from(s.heights[300 * 1440 + 720]) / MOON_RADIUS) as f32
        );
        // A coarser texel is its four finer ones' mean.
        let (_, _, second) = &levels[1];
        let mean = 0.25 * (first[0][0] + first[1][0] + first[1440][0] + first[1441][0]);
        assert!((second[0][0] - mean).abs() < 1e-9);
    }

    #[test]
    fn a_level_sphere_keeps_its_normal_and_a_slope_tilts_it_downhill() {
        let flat = MoonSurface {
            width: 1440,
            height: 720,
            albedo: vec![0.05; 1440 * 720],
            heights: vec![0.0; 1440 * 720],
        };
        let q = DVec3::new(0.6, 0.0, 0.8);
        assert!((flat.normal_at(q) - q).length() < 1e-12);
        // Heights rising eastwards by 1 m a metre of ground at the equator:
        // the normal leans 45° to the west.
        let mut ramp = flat.clone();
        let d = ramp.cell() * MOON_RADIUS;
        for j in 0..720usize {
            for i in 0..1440usize {
                ramp.heights[j * 1440 + i] = (i as f64 * d) as f32;
            }
        }
        let n = ramp.normal_at(DVec3::new(
            10f64.to_radians().cos(),
            10f64.to_radians().sin(),
            0.0,
        ));
        let east = DVec3::new(-10f64.to_radians().sin(), 10f64.to_radians().cos(), 0.0);
        assert!(
            (n.dot(east) + std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-3,
            "{n}"
        );
    }

    #[test]
    fn a_uniform_smooth_surface_leaves_the_disc_as_it_was() {
        let flat = MoonSurface {
            width: 1440,
            height: 720,
            albedo: vec![0.05; 1440 * 720],
            heights: vec![0.0; 1440 * 720],
        };
        let to_moon = DVec3::new(0.3, -0.5, 0.8).normalize();
        let sunward = to_moon.any_orthonormal_vector();
        let body = DMat3::from_rotation_z(0.4) * DMat3::from_rotation_x(0.2);
        for alpha in [0.2, 1.0, 2.5] {
            let d = flat.disc(alpha, to_moon, sunward, body, 0.37, flat.near_side_mean());
            assert!((d.lit_mean - 0.37).abs() < 1e-12, "{alpha}: {d:?}");
            assert!((d.albedo_mean - 1.0).abs() < 1e-12, "{alpha}: {d:?}");
        }
    }

    #[test]
    fn the_full_moon_from_the_earth_averages_to_its_near_side() {
        // The near side straight on, at full, no libration: the disc's mean
        // albedo ratio is one, the albedo being normalised by that very
        // mean (to the grid's sampling).
        let s = moon_surface();
        let to_moon = DVec3::X;
        let body = DMat3::from_cols(-DVec3::X, -DVec3::Y, DVec3::Z).transpose();
        let d = s.disc(
            1e-3,
            to_moon,
            DVec3::Y,
            body,
            1.0,
            MoonSurface::embedded_near_side_mean(),
        );
        assert!((d.albedo_mean - 1.0).abs() < 0.01, "{d:?}");
    }
}
