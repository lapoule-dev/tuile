// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The local tone (`tuile_atmosphere::tone`, its twin on the CPU): a
// bilateral grid of the picture's log luminance, built by four passes, and
// read back at a pixel's own place and light. Every renderer that draws a
// picture shares this text: its passes build the grid
// (`tone_gpu::ToneGrid`), and its own last pass reads it (`tone_local`,
// `tone_stops`).
//
// The grid's texture: its bins as TONE_TILES tiles one above the other,
// each the grid's columns by its rows; a tile holds two bins (weight, sum,
// weight, sum), the last the cells' whole (weight, sum). A sum is weight
// times the mean log luminance over TONE_MID. Half floats, filterable: a
// tile is read between four cells by one filtered sample.

const TONE_BINS: u32 = 16u;
const TONE_TILES: u32 = 9u;
const TONE_FINE: u32 = 4u;
const TONE_BIN_STOPS: f32 = 1.0;
const TONE_MID: f32 = -2.4739312;
const TONE_LOWEST: f32 = -10.4739312;
const TONE_SPREAD_CELLS: f32 = 2.0;
const TONE_SPREAD_REACH: i32 = 4;
const TONE_STAND_IN: f32 = 0.01;
const TONE_FLOOR: f32 = 1.0e-6;

struct ToneFrame {
    // x: strength, y: clamp (stops), z: latitude (stops), w: the highlight
    // knee the tone pass rolls off at (one or more: none).
    tone: vec4f,
    // The picture's size, then the fine picture's.
    picture: vec4f,
    // The grid's columns and rows.
    grid: vec4f,
}

fn tone_log_luma(rgb: vec3f) -> f32 {
    let l = dot(rgb, vec3f(0.2126, 0.7152, 0.0722));
    return log2(max(l, TONE_FLOOR));
}

// The two bins `y` falls between and the upper's share.
fn tone_bin_of(y: f32) -> vec3f {
    let u = clamp((y - TONE_LOWEST) / TONE_BIN_STOPS - 0.5, 0.0, f32(TONE_BINS - 1u));
    let b0 = min(floor(u), f32(TONE_BINS - 1u));
    let b1 = min(b0 + 1.0, f32(TONE_BINS - 1u));
    return vec3f(b0, b1, u - b0);
}

fn tone_spread(offset: i32) -> f32 {
    let x = f32(offset) / TONE_SPREAD_CELLS;
    return exp(-0.5 * x * x);
}

// One bin of one cell, from the grid's texture: (weight, sum).
fn tone_bin(grid: texture_2d<f32>, rows: u32, col: u32, row: u32, bin: u32) -> vec2f {
    let t = textureLoad(grid, vec2u(col, (bin / 2u) * rows + row), 0);
    return select(t.xy, t.zw, (bin & 1u) == 1u && bin != TONE_BINS);
}

// One bin read between the four cells about grid point (gx, gy): a
// filtered sample of its tile.
fn tone_read(grid: texture_2d<f32>, smp: sampler, f: ToneFrame, g: vec2f, bin: u32) -> vec2f {
    let tile = f32(bin / 2u);
    let uv = vec2f((g.x + 0.5) / f.grid.x, (tile * f.grid.y + g.y + 0.5) / (f.grid.y * f32(TONE_TILES)));
    let t = textureSampleLevel(grid, smp, uv, 0.0);
    return select(t.xy, t.zw, (bin & 1u) == 1u && bin != TONE_BINS);
}

// The neighbourhood's mean log luminance at pixel `pixel` (its integer
// coordinates), among the light of about `own`: `tone::local`.
fn tone_local(grid: texture_2d<f32>, smp: sampler, f: ToneFrame, pixel: vec2u, own: f32) -> f32 {
    let gx = clamp((f32(pixel.x) + 0.5) / f.picture.x * f.grid.x - 0.5, 0.0, f.grid.x - 1.0);
    let gy = clamp((f32(pixel.y) + 0.5) / f.picture.y * f.grid.y - 0.5, 0.0, f.grid.y - 1.0);
    let g = vec2f(gx, gy);
    let b = tone_bin_of(own);
    let bins = (1.0 - b.z) * tone_read(grid, smp, f, g, u32(b.x)) + b.z * tone_read(grid, smp, f, g, u32(b.y));
    let all = tone_read(grid, smp, f, g, TONE_BINS);
    var whole = own;
    if (all.x > 0.0) { whole = TONE_MID + all.y / all.x; }
    let w = bins.x;
    if (w <= 0.0) { return whole; }
    let share = w * w / (w * w + TONE_STAND_IN * TONE_STAND_IN);
    return share * (TONE_MID + bins.y / w) + (1.0 - share) * whole;
}

// The stops added where the neighbourhood's mean is `local`:
// `LocalTone::stops`.
fn tone_stops(f: ToneFrame, local: f32) -> f32 {
    let x = TONE_MID - local;
    var g = x;
    if (f.tone.z > 0.0) { g = x - f.tone.z * tanh(x / f.tone.z); }
    return clamp(f.tone.x * g, -f.tone.y, f.tone.y);
}

// Highlights rolled off at `knee`, as `seen.wgsl`'s `roll_off` (and
// `look::roll_off`): a knee of one or more rolls nothing off.
fn tone_roll_off(linear: vec3f, knee: f32) -> vec3f {
    let lit = dot(linear, vec3f(0.2126, 0.7152, 0.0722));
    if (knee >= 1.0 || lit <= knee) { return linear; }
    let bent = knee + (1.0 - knee) * tanh(min((lit - knee) / (1.0 - knee), 10.0));
    return linear * (bent / lit);
}

// A picture's pixel under the local tone: what the last pass writes before
// the display's curve.
fn tone_apply(grid: texture_2d<f32>, smp: sampler, f: ToneFrame, pixel: vec2u, rgb: vec3f) -> vec3f {
    let own = tone_log_luma(rgb);
    let ev = tone_stops(f, tone_local(grid, smp, f, pixel, own));
    return tone_roll_off(rgb * exp2(ev), f.tone.w);
}
