// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The local tone: an exposure that follows the picture's own light region
//! by region, on top of the one global exposure.
//!
//! One exposure for a whole frame cannot show a lit sky and the ground
//! under it at twilight. The sky is two to five stops over the ground,
//! so a meter set for the ground clips the sky, and a meter set for the
//! sky leaves the relief of the ground in black. An eye adapts region by
//! region. This module does the same, inside bounds that keep the picture
//! honest:
//!
//! - **strength** `k`, 0 to 0.9. How far a region is pulled towards
//!   middle grey: zero is today's global picture; one would flatten every
//!   region to the same grey, and the knob stops short of it.
//! - **clamp** `C`, in stops. The most any region is raised or lowered.
//! - **latitude** `d`, in stops. A region within about `d` of middle grey
//!   is left nearly alone (the pull grows as the cube of the distance
//!   there, then linearly past it). A lit noon scene, its sky a stop or
//!   two over its ground, keeps its picture.
//!
//! The exposure added at a pixel is `clamp(k · g(mid − local), −C, C)`
//! stops, with `g(x) = x − d · tanh(x / d)`. `local` is the mean log
//! luminance of the pixel's neighbourhood **among the pixels of about its
//! own luminance**. That is a bilateral grid: a coarse grid over the
//! picture (64 rows, square cells) by 16 bins of one stop each. Each cell
//! holds, per bin, the mean log luminance of what fell in it and how much
//! did. The grid is blurred in space (a Gaussian of [`SPREAD_CELLS`]) and
//! across neighbouring bins, then read back at the pixel's own position
//! and luminance. A ground pixel at the horizon reads the ground's bins
//! and never the sky's, which are stops away, so no halo forms along a
//! ridge or the horizon. Every step is a tent or a Gaussian, so the
//! exposure is continuous in the camera's motion: no bin or cell boundary
//! is ever crossed in a step.
//!
//! Why the distance order is kept: at one place the drawn log luminance
//! is `y + ev(local(y))`. `local` grows with `y` at most one for one, and
//! `ev` falls with `local` at most `k` for one, so the drawn luminance
//! grows with `y` at a slope of at least `1 − k ≥ 0`. A farther ridge,
//! nearer the sky's luminance, is never drawn farther from it than a
//! nearer ridge. Past one, `k` breaks that; at one every region is the
//! same grey; the knob stops at 0.9.
//! `tests` hold it on layered ridges at the acceptance views.
//!
//! The grid's passes are written once in WGSL (`tone.wgsl`), shared by every
//! renderer that draws a picture, and this module is their twin on the CPU:
//! `tests/tone_seen.rs` holds the two together.

use crate::look::roll_off;

/// Rows of the grid; its columns follow the picture's aspect, cells square.
/// A fixed count rather than a cell size in pixels makes the exposure the
/// same picture at every resolution, a film's 4K and the viewer's window
/// alike.
pub const GRID_ROWS: u32 = 64;
/// Luminance bins of the grid, [`BIN_STOPS`] wide each, from [`LOWEST`].
pub const BINS: u32 = 16;
/// The width of a bin, in stops.
pub const BIN_STOPS: f32 = 1.0;
/// Middle grey of a pre-exposed picture, in log2: the light of 18 %
/// reflectance at the exposure's target.
pub const MID: f32 = -2.473_931_2; // log2(0.18)
/// The low edge of the lowest bin, in log2: eight stops under middle grey.
/// Light below it and above the top bin's edge falls in the end bins.
pub const LOWEST: f32 = MID - 8.0;
/// The grid's spatial blur, the Gaussian's standard deviation in cells.
pub const SPREAD_CELLS: f32 = 2.0;
/// The Gaussian's reach either side, in cells.
pub const SPREAD_REACH: i32 = 4;
/// Where the pixel's own bins hold almost nothing (a star, a thin line),
/// the cell's mean over every bin stands in for theirs: their mean is
/// taken in the share `w² / (w² + STAND_IN²)` of their normalised weight
/// `w` (one for a cell full of one light), the cell's in the rest.
pub const STAND_IN: f32 = 0.01;
/// The darkest light the grid takes the logarithm of.
pub const FLOOR: f32 = 1.0e-6;
/// The grid's texture holds its bins as tiles, one above the other, each
/// the grid's columns by its rows: two bins a tile, then the cells' whole.
/// A tile is read between four cells by one filtered sample.
pub const TILES: u32 = BINS / 2 + 1;
/// The fine picture the grid is built from: this many texels a cell, a
/// side, each the mean log luminance of the pixels it covers. Tied to the
/// grid and not to the picture's size, so building the grid costs the same
/// at every resolution and draws the same picture at every one.
pub const FINE: u32 = 4;

/// The local tone's three values. See the module.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTone {
    /// `k`, 0 to 0.9.
    pub strength: f32,
    /// `C`, stops.
    pub clamp: f32,
    /// `d`, stops.
    pub latitude: f32,
}

impl LocalTone {
    /// No local tone: the global picture.
    pub const NONE: Self = Self {
        strength: 0.0,
        clamp: 0.0,
        latitude: 0.0,
    };

    /// The stops added where the neighbourhood's mean log luminance is
    /// `local`.
    pub fn stops(&self, local: f32) -> f32 {
        let x = MID - local;
        let g = if self.latitude > 0.0 {
            x - self.latitude * (x / self.latitude).tanh()
        } else {
            x
        };
        (self.strength * g).clamp(-self.clamp, self.clamp)
    }
}

/// The log luminance the grid is built from, of one linear colour.
pub fn log_luma(rgb: [f32; 3]) -> f32 {
    let l = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    l.max(FLOOR).log2()
}

/// The grid's size, columns by rows, for a picture of `size`.
pub fn grid_size(size: (u32, u32)) -> (u32, u32) {
    let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
    let cols = (GRID_ROWS as f32 * w / h).round().max(1.0) as u32;
    (cols, GRID_ROWS)
}

/// The fine picture's size: [`FINE`] texels a cell, a side.
pub fn fine_size(size: (u32, u32)) -> (u32, u32) {
    let (cols, rows) = grid_size(size);
    (cols * FINE, rows * FINE)
}

/// The pixels fine texel `i` of `n` covers along a side of `len` pixels:
/// at least one.
pub fn covered(i: u32, n: u32, len: u32) -> (u32, u32) {
    let lo = (i * len / n).min(len - 1);
    let hi = ((i + 1) * len / n).clamp(lo + 1, len);
    (lo, hi)
}

/// The two bins a log luminance falls between and the share of the upper:
/// bins are tents centred on `LOWEST + (b + ½) · BIN_STOPS`.
pub fn bin_of(y: f32) -> (u32, u32, f32) {
    let u = ((y - LOWEST) / BIN_STOPS - 0.5).clamp(0.0, (BINS - 1) as f32);
    let b0 = (u.floor() as u32).min(BINS - 1);
    let b1 = (b0 + 1).min(BINS - 1);
    (b0, b1, u - b0 as f32)
}

/// One bin of one cell: how much fell in it (normalised to the cell's
/// area) and that times its mean log luminance over [`MID`]. Both mix
/// linearly, so a filtered read between cells is the weighted mean; taken
/// over middle grey, the sum stays small enough for half floats.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Bin {
    pub weight: f32,
    pub sum: f32,
}

impl Bin {
    fn scaled(self, k: f32) -> Self {
        Self {
            weight: k * self.weight,
            sum: k * self.sum,
        }
    }

    fn plus(self, o: Self) -> Self {
        Self {
            weight: self.weight + o.weight,
            sum: self.sum + o.sum,
        }
    }
}

/// The bilateral grid: per cell, [`BINS`] bins then the cell's whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
    /// `(row · cols + col) · (BINS + 1) + bin`, the whole at `BINS`.
    pub bins: Vec<Bin>,
}

impl Grid {
    fn at(&self, col: u32, row: u32, bin: u32) -> Bin {
        self.bins[((row * self.cols + col) * (BINS + 1) + bin) as usize]
    }

    fn set(&mut self, col: u32, row: u32, bin: u32, b: Bin) {
        self.bins[((row * self.cols + col) * (BINS + 1) + bin) as usize] = b;
    }
}

/// The fine picture's log luminance: each texel the mean of the log
/// luminance of the pixels it covers ([`covered`]). `picture` is row-major
/// linear RGB.
pub fn fine(picture: &[[f32; 3]], size: (u32, u32)) -> Vec<f32> {
    let (w, h) = (size.0.max(1), size.1.max(1));
    let (fw, fh) = fine_size(size);
    let mut out = vec![0.0; (fw * fh) as usize];
    for j in 0..fh {
        let (y0, y1) = covered(j, fh, h);
        for i in 0..fw {
            let (x0, x1) = covered(i, fw, w);
            let mut s = 0.0;
            for y in y0..y1 {
                for x in x0..x1 {
                    s += log_luma(picture[(y * w + x) as usize]);
                }
            }
            out[(j * fw + i) as usize] = s / ((x1 - x0) * (y1 - y0)) as f32;
        }
    }
    out
}

/// The tent weight of fine texel `i` for the cell `c`: one at the cell's
/// centre, nought a cell away.
pub fn tent(i: i32, c: u32) -> f32 {
    let centre = (c * FINE) as f32 + FINE as f32 * 0.5;
    (1.0 - ((i as f32 + 0.5) - centre).abs() / FINE as f32).max(0.0)
}

/// The grid built from the fine picture, before its blur: each cell
/// gathers the fine texels within one cell of its centre, weighted by a
/// tent in each direction, and splits each between its two bins.
pub fn build(fine: &[f32], size: (u32, u32)) -> Grid {
    let (cols, rows) = grid_size(size);
    let (fw, fh) = fine_size(size);
    let area = (FINE * FINE) as f32;
    let mut grid = Grid {
        cols,
        rows,
        bins: vec![Bin::default(); (cols * rows * (BINS + 1)) as usize],
    };
    let reach = FINE as i32 / 2;
    for row in 0..rows {
        for col in 0..cols {
            let mut acc = [Bin::default(); BINS as usize + 1];
            for j in (row * FINE) as i32 - reach..((row + 1) * FINE) as i32 + reach {
                if j < 0 || j >= fh as i32 {
                    continue;
                }
                let ty = tent(j, row);
                for i in (col * FINE) as i32 - reach..((col + 1) * FINE) as i32 + reach {
                    if i < 0 || i >= fw as i32 {
                        continue;
                    }
                    let ws = tent(i, col) * ty;
                    let y = fine[(j as u32 * fw + i as u32) as usize];
                    let (b0, b1, t) = bin_of(y);
                    let one = Bin {
                        weight: ws,
                        sum: ws * (y - MID),
                    };
                    acc[b0 as usize] = acc[b0 as usize].plus(one.scaled(1.0 - t));
                    acc[b1 as usize] = acc[b1 as usize].plus(one.scaled(t));
                    acc[BINS as usize] = acc[BINS as usize].plus(one);
                }
            }
            for (b, bin) in acc.iter().enumerate() {
                grid.set(col, row, b as u32, bin.scaled(1.0 / area));
            }
        }
    }
    grid
}

/// The Gaussian weight `offset` cells away.
pub fn spread(offset: i32) -> f32 {
    let x = offset as f32 / SPREAD_CELLS;
    (-0.5 * x * x).exp()
}

/// The weights' mean of the parts.
fn mean(parts: impl Iterator<Item = (f32, Bin)>) -> Bin {
    let (mut gs, mut acc) = (0.0, Bin::default());
    for (g, b) in parts {
        gs += g;
        acc = acc.plus(b.scaled(g));
    }
    if gs > 0.0 {
        acc.scaled(1.0 / gs)
    } else {
        acc
    }
}

/// The blur across columns, and across neighbouring bins (1, 2, 1): the
/// first of the grid's two blur passes. The cells' whole is blurred in
/// space only.
pub fn blur_across(grid: &Grid) -> Grid {
    let mut out = grid.clone();
    for row in 0..grid.rows {
        for col in 0..grid.cols {
            for bin in 0..=BINS {
                let parts = (-SPREAD_REACH..=SPREAD_REACH).flat_map(|o| {
                    let c = col as i32 + o;
                    let inside = c >= 0 && c < grid.cols as i32;
                    let reach = if bin == BINS { 0 } else { 1 };
                    (-reach..=reach).filter_map(move |db: i32| {
                        let b = bin as i32 + db;
                        if !inside || b < 0 || (bin != BINS && b >= BINS as i32) {
                            return None;
                        }
                        let tap = if db == 0 && bin != BINS { 2.0 } else { 1.0 };
                        Some((spread(o) * tap, grid.at(c as u32, row, b as u32)))
                    })
                });
                out.set(col, row, bin, mean(parts));
            }
        }
    }
    out
}

/// The blur down the rows: the second blur pass.
pub fn blur_down(grid: &Grid) -> Grid {
    let mut out = grid.clone();
    for row in 0..grid.rows {
        for col in 0..grid.cols {
            for bin in 0..=BINS {
                let parts = (-SPREAD_REACH..=SPREAD_REACH).filter_map(|o| {
                    let r = row as i32 + o;
                    (r >= 0 && r < grid.rows as i32)
                        .then(|| (spread(o), grid.at(col, r as u32, bin)))
                });
                out.set(col, row, bin, mean(parts));
            }
        }
    }
    out
}

/// The grid of a picture: fine picture, build, both blurs.
pub fn grid_of(picture: &[[f32; 3]], size: (u32, u32)) -> Grid {
    blur_down(&blur_across(&build(&fine(picture, size), size)))
}

/// The neighbourhood's mean log luminance at pixel `(x, y)` of a picture of
/// `size`, among the light of about `own` (the pixel's log luminance):
/// the grid read between its four nearest cells and two nearest bins.
pub fn local(grid: &Grid, size: (u32, u32), x: u32, y: u32, own: f32) -> f32 {
    let gx = ((x as f32 + 0.5) / size.0 as f32 * grid.cols as f32 - 0.5)
        .clamp(0.0, (grid.cols - 1) as f32);
    let gy = ((y as f32 + 0.5) / size.1 as f32 * grid.rows as f32 - 0.5)
        .clamp(0.0, (grid.rows - 1) as f32);
    let (c0, r0) = (gx.floor() as u32, gy.floor() as u32);
    let (c1, r1) = ((c0 + 1).min(grid.cols - 1), (r0 + 1).min(grid.rows - 1));
    let (fx, fy) = (gx - c0 as f32, gy - r0 as f32);
    let read = |bin: u32| {
        let a = grid.at(c0, r0, bin).scaled((1.0 - fx) * (1.0 - fy));
        let b = grid.at(c1, r0, bin).scaled(fx * (1.0 - fy));
        let c = grid.at(c0, r1, bin).scaled((1.0 - fx) * fy);
        let d = grid.at(c1, r1, bin).scaled(fx * fy);
        a.plus(b).plus(c).plus(d)
    };
    let (b0, b1, t) = bin_of(own);
    let own_bins = read(b0).scaled(1.0 - t).plus(read(b1).scaled(t));
    let whole = read(BINS);
    let whole = if whole.weight > 0.0 {
        MID + whole.sum / whole.weight
    } else {
        own
    };
    let w = own_bins.weight;
    if w <= 0.0 {
        return whole;
    }
    let share = w * w / (w * w + STAND_IN * STAND_IN);
    share * (MID + own_bins.sum / w) + (1.0 - share) * whole
}

/// The stops the local tone adds at every pixel of a picture.
pub fn stops_of(tone: &LocalTone, picture: &[[f32; 3]], size: (u32, u32)) -> Vec<f32> {
    stops_on(tone, &grid_of(picture, size), picture, size)
}

/// [`stops_of`] on the picture's grid, built once.
pub fn stops_on(tone: &LocalTone, grid: &Grid, picture: &[[f32; 3]], size: (u32, u32)) -> Vec<f32> {
    let mut out = Vec::with_capacity(picture.len());
    for y in 0..size.1 {
        for x in 0..size.0 {
            let own = log_luma(picture[(y * size.0 + x) as usize]);
            out.push(tone.stops(local(grid, size, x, y, own)));
        }
    }
    out
}

/// A picture under the local tone, its highlights then rolled off at
/// `knee`: what the tone pass writes before the display's curve.
pub fn toned(tone: &LocalTone, picture: &[[f32; 3]], size: (u32, u32), knee: f32) -> Vec<[f32; 3]> {
    stops_of(tone, picture, size)
        .into_iter()
        .zip(picture)
        .map(|(ev, rgb)| {
            let m = ev.exp2() as f64;
            roll_off(rgb.map(|v| f64::from(v) * m), f64::from(knee)).map(|v| v as f32)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNEE: f32 = 0.5;

    /// A grey of log luminance `y`.
    fn grey(y: f32) -> [f32; 3] {
        [y.exp2(); 3]
    }

    /// Drawn log luminance of each pixel, under the tone.
    fn drawn(tone: &LocalTone, picture: &[[f32; 3]], size: (u32, u32)) -> Vec<f32> {
        let ev = stops_of(tone, picture, size);
        picture
            .iter()
            .zip(ev)
            .map(|(p, e)| log_luma(*p) + e)
            .collect()
    }

    /// Layered ridges under a sky: the sky over the horizon line, then each
    /// ridge's band below the one before, the farthest first, each band's
    /// top edge a gentle wave (ridge lines are not straight). `contrast` is
    /// each ridge's Weber contrast against the sky, farthest last in the
    /// list as the veil fit's tables write it, nearest first.
    struct Ridges {
        size: (u32, u32),
        sky: f32,
        /// Log luminance of each ridge, nearest first.
        ridges: Vec<f32>,
    }

    impl Ridges {
        fn new(sky: f32, contrast: &[f32]) -> Self {
            Self {
                size: (960, 720),
                sky,
                ridges: contrast
                    .iter()
                    .map(|c| sky + (1.0 + c).max(1e-4).log2())
                    .collect(),
            }
        }

        /// The row where ridge `i` (nearest first) begins at column `x`,
        /// the picture panned by `pan` pixels and tilted by `tilt`.
        fn top(&self, i: usize, x: f32, pan: f32, tilt: f32) -> f32 {
            let n = self.ridges.len();
            // The farthest ridge meets the sky at the horizon (row 240);
            // each nearer one starts lower.
            let band = 420.0 / n as f32;
            let far_first = (n - 1 - i) as f32;
            let base = 240.0 + far_first * band + tilt;
            let phase = (x + pan) / (111.0 + 33.0 * i as f32);
            base + 18.0 * phase.sin()
        }

        /// The log luminance at the centre of pixel `(x, y)`, sampled
        /// four by four (the picture's own antialiasing).
        fn at(&self, x: u32, y: u32, pan: f32, tilt: f32) -> f32 {
            let mut sum = 0.0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                    // The nearest ridge whose top is above this sample.
                    let mut l = self.sky;
                    for i in (0..self.ridges.len()).rev() {
                        if py >= self.top(i, px, pan, tilt) {
                            l = self.ridges[i];
                        }
                    }
                    sum += l.exp2();
                }
            }
            (sum / 16.0).log2()
        }

        fn picture(&self, pan: f32, tilt: f32) -> Vec<[f32; 3]> {
            let mut out = Vec::new();
            for y in 0..self.size.1 {
                for x in 0..self.size.0 {
                    out.push(grey(self.at(x, y, pan, tilt)));
                }
            }
            out
        }

        /// The drawn contrast, in stops, of each ridge (nearest first)
        /// against the sky just over the horizon: medians of the pixels
        /// well inside each band, against the sky's above the farthest
        /// ridge.
        fn contrasts(&self, tone: &LocalTone, picture: &[[f32; 3]], grid: &Grid) -> Vec<f32> {
            let ev = stops_on(tone, grid, picture, self.size);
            let d: Vec<f32> = picture
                .iter()
                .zip(ev)
                .map(|(p, e)| log_luma(*p) + e)
                .collect();
            let w = self.size.0;
            let median = |mut v: Vec<f32>| {
                v.sort_by(f32::total_cmp);
                v[v.len() / 2]
            };
            // The sky: the rows from 16 to 6 pixels above the horizon's
            // highest point.
            let sky: Vec<f32> = (206..216)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| d[(y * w + x) as usize])
                .collect();
            let sky = median(sky);
            (0..self.ridges.len())
                .map(|i| {
                    // Pixels at least 3 rows below the ridge's own top and
                    // at least 3 above the next nearer ridge's.
                    let mut v = Vec::new();
                    for x in 0..w {
                        let top = self.top(i, x as f32 + 0.5, 0.0, 0.0) + 3.0;
                        let bottom = if i == 0 {
                            self.size.1 as f32
                        } else {
                            self.top(i - 1, x as f32 + 0.5, 0.0, 0.0) - 3.0
                        };
                        let mut y = top.ceil() as u32;
                        while (y as f32) < bottom && y < self.size.1 {
                            v.push(d[(y * w + x) as usize]);
                            y += 1;
                        }
                    }
                    (median(v) - sky).abs()
                })
                .collect()
        }
    }

    /// The veil fit's tables (`tuile-air-calibration veil --ridges`, in
    /// <https://github.com/lapoule-dev/tuile-tools>): each
    /// ridge's Weber contrast against the sky as the air leaves it
    /// (`C0 · T`), nearest first, at the three acceptance views, and at
    /// twilight, where the sky is lit and the ground under it is not.
    /// The sky's log luminance in a pre-exposed picture: a lit sky is a stop
    /// and a half over middle grey; at twilight, exposed for the ground,
    /// four.
    fn scenes() -> Vec<(&'static str, f32, Vec<f32>)> {
        vec![
            (
                "3.75 km",
                MID + 1.5,
                vec![-0.75, -0.40, -0.17, -0.06, -0.02],
            ),
            ("36 km", MID + 1.5, vec![-0.67, -0.42, -0.27, -0.07]),
            ("214 km", MID + 1.5, vec![-0.66, -0.44, -0.21]),
            (
                "twilight",
                MID + 4.0,
                vec![-0.985, -0.95, -0.85, -0.6, -0.3],
            ),
            ("night", MID - 3.0, vec![-0.9, -0.7, -0.5, -0.3]),
        ]
    }

    /// Each scene's ridges, picture and grid, made once.
    fn ridge_scenes() -> Vec<(&'static str, Ridges, Vec<[f32; 3]>, Grid)> {
        scenes()
            .into_iter()
            .map(|(name, sky, contrast)| {
                let r = Ridges::new(sky, &contrast);
                let p = r.picture(0.0, 0.0);
                let g = grid_of(&p, r.size);
                (name, r, p, g)
            })
            .collect()
    }

    fn order_kept(
        tone: &LocalTone,
        scenes: &[(&'static str, Ridges, Vec<[f32; 3]>, Grid)],
    ) -> Result<(), String> {
        for (name, r, picture, grid) in scenes {
            let c = r.contrasts(tone, picture, grid);
            for i in 1..c.len() {
                // Ridge i is farther than ridge i - 1.
                if c[i] > c[i - 1] + 0.01 {
                    return Err(format!(
                        "{name}: ridge {i} drawn at {:.3} stops from the sky, \
                         nearer ridge {} at {:.3} ({tone:?}; all {c:?})",
                        c[i],
                        i - 1,
                        c[i - 1]
                    ));
                }
            }
        }
        Ok(())
    }

    /// **A farther ridge is never drawn with more contrast against the sky
    /// than a nearer one**, over the knobs' whole range: strength 0 to 0.9,
    /// clamp 0 to 4 stops, latitude 0 to 3 stops.
    #[test]
    #[ignore = "slow: local contrast never inverts the distance order, ~21 s on the CI runner"]
    fn local_contrast_never_inverts_the_distance_order() {
        let scenes = ridge_scenes();
        for k in [0.0, 0.25, 0.5, 0.75, 0.9] {
            for c in [0.0, 1.0, 2.0, 4.0] {
                for d in [0.0, 1.0, 3.0] {
                    let tone = LocalTone {
                        strength: k,
                        clamp: c,
                        latitude: d,
                    };
                    if let Err(e) = order_kept(&tone, &scenes) {
                        panic!("{e}");
                    }
                }
            }
        }
    }

    /// The guard sees a wrong strength: past one, the drawn luminance falls
    /// as the scene's rises over a range of light, and a farther ridge
    /// comes out with more contrast than a nearer one.
    #[test]
    fn a_strength_past_one_inverts_the_distance_order() {
        let wrong = LocalTone {
            strength: 3.0,
            clamp: 2.0,
            latitude: 0.0,
        };
        assert!(order_kept(&wrong, &ridge_scenes()).is_err());
    }

    /// No strength, no change: the global picture, to the bit.
    #[test]
    fn no_strength_is_the_global_picture() {
        let r = Ridges::new(MID + 4.0, &[-0.985, -0.95, -0.85]);
        let picture = r.picture(0.0, 0.0);
        let tone = LocalTone {
            strength: 0.0,
            clamp: 4.0,
            latitude: 1.0,
        };
        assert!(stops_of(&tone, &picture, r.size).iter().all(|&e| e == 0.0));
        let out = toned(&tone, &picture, r.size, KNEE);
        for (a, b) in out.iter().zip(&picture) {
            let want = roll_off(b.map(f64::from), f64::from(KNEE)).map(|v| v as f32);
            assert_eq!(*a, want);
        }
    }

    /// **No halo at the horizon**: across a sharp line between a lit sky
    /// and dark ground, each side keeps its own exposure up to the line.
    /// Past [`HALO_REACH`] pixels from it, no pixel is drawn more than
    /// [`HALO_STOPS`] off its side's far value, at twilight's contrast and
    /// at noon's, where sky and ground share bins.
    #[test]
    fn no_halo_at_the_horizon() {
        const HALO_REACH: u32 = 6;
        const HALO_STOPS: f32 = 0.05;
        let tone = LocalTone {
            strength: 0.5,
            clamp: 2.0,
            latitude: 1.0,
        };
        let size = (800, 600);
        for (sky, ground) in [
            (MID + 4.0, MID - 4.0),
            (MID + 1.5, MID - 0.5),
            (MID + 3.0, MID - 6.0),
        ] {
            let line = 300;
            let picture: Vec<[f32; 3]> = (0..size.1)
                .flat_map(|y| (0..size.0).map(move |_| grey(if y < line { sky } else { ground })))
                .collect();
            let d = drawn(&tone, &picture, size);
            let col = size.0 / 2;
            let row = |y: u32| d[(y * size.0 + col) as usize];
            // Each side's value in the middle of its span.
            let far_sky = row(line / 2);
            let far_ground = row((line + size.1) / 2);
            for y in 0..size.1 {
                let off = y.abs_diff(line).min(y.abs_diff(line - 1));
                if off < HALO_REACH {
                    continue;
                }
                let far = if y < line { far_sky } else { far_ground };
                assert!(
                    (row(y) - far).abs() <= HALO_STOPS,
                    "sky {sky}, ground {ground}: row {y} drawn at {:.3}, its side's \
                     middle at {far:.3}",
                    row(y)
                );
            }
        }
    }

    /// **Still in motion**: a slow pan and tilt over the layered ridges
    /// moves the exposure of a pixel between two frames by no more than
    /// the strength times the largest change the scene itself makes within
    /// the grid's reach of it, plus a hundredth of a stop. Where nothing
    /// changes within that reach, the exposure does not move: no shimmer
    /// from the grid sliding over the picture.
    #[test]
    fn the_exposure_is_still_in_motion() {
        let tone = LocalTone {
            strength: 0.5,
            clamp: 2.0,
            latitude: 1.0,
        };
        let r = Ridges::new(MID + 4.0, &[-0.985, -0.95, -0.85, -0.6, -0.3]);
        let (w, h) = r.size;
        let (cols, _) = grid_size(r.size);
        let cell = w as f32 / cols as f32;
        let reach = ((SPREAD_REACH as f32 + 2.0) * cell).ceil() as i32;
        let frame = |i: u32| {
            let t = i as f32;
            let p = r.picture(0.37 * t, 0.21 * t);
            let ev = stops_of(&tone, &p, r.size);
            let y: Vec<f32> = p.iter().map(|c| log_luma(*c)).collect();
            (y, ev)
        };
        let mut before = frame(0);
        for i in 1..8 {
            let now = frame(i);
            // The scene's largest change within `reach`, by a box max over
            // the change: rows then columns.
            let change: Vec<f32> = now
                .0
                .iter()
                .zip(&before.0)
                .map(|(a, b)| (a - b).abs())
                .collect();
            let mut rows = vec![0.0f32; change.len()];
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let mut m = 0.0f32;
                    for dx in -reach..=reach {
                        let xx = (x + dx).clamp(0, w as i32 - 1);
                        m = m.max(change[(y * w as i32 + xx) as usize]);
                    }
                    rows[(y * w as i32 + x) as usize] = m;
                }
            }
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let mut m = 0.0f32;
                    for dy in -reach..=reach {
                        let yy = (y + dy).clamp(0, h as i32 - 1);
                        m = m.max(rows[(yy * w as i32 + x) as usize]);
                    }
                    let at = (y * w as i32 + x) as usize;
                    let moved = (now.1[at] - before.1[at]).abs();
                    assert!(
                        moved <= tone.strength * m + 0.01,
                        "frame {i}, pixel ({x}, {y}): the exposure moved {moved:.4} stops \
                         where the scene changed at most {m:.4} within reach"
                    );
                }
            }
            before = now;
        }
    }

    /// The pull: nothing at middle grey, little within the latitude, the
    /// strength past it, never past the clamp.
    #[test]
    fn the_pull_is_gentle_near_grey_and_bounded() {
        let tone = LocalTone {
            strength: 0.5,
            clamp: 1.5,
            latitude: 1.5,
        };
        assert_eq!(tone.stops(MID), 0.0);
        assert!(tone.stops(MID - 1.0).abs() < 0.07);
        assert!(tone.stops(MID - 4.0) > 0.9);
        assert_eq!(tone.stops(MID - 20.0), 1.5);
        assert_eq!(tone.stops(MID + 20.0), -1.5);
        // Continuous and monotone across the range.
        let mut last = f32::INFINITY;
        for i in 0..=400 {
            let s = tone.stops(MID - 10.0 + i as f32 * 0.05);
            assert!(s <= last + 1e-6);
            last = s;
        }
    }
}
