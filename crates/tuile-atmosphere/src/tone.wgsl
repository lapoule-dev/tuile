// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The local tone (`tuile_atmosphere::tone`, its twin on the CPU): a
// bilateral grid of the picture's log luminance, built by four passes, and
// read back at a pixel's own place and light. Every renderer that draws a
// picture shares this text: its passes build the grid
// (`tone_gpu::ToneGrid`), and its own last pass reads it (`tone_local`,
// `tone_stops`).
//
// The grid's texture: per cell, TONE_TEXELS texels in a row, two bins a
// texel (weight, mean, weight, mean), then the cell's whole (weight, mean).
// Every quantity in 32-bit floats, as the twin's.

const TONE_BINS: u32 = 16u;
const TONE_TEXELS: u32 = 9u;
const TONE_BIN_STOPS: f32 = 1.0;
const TONE_MID: f32 = -2.4739312;
const TONE_LOWEST: f32 = -10.4739312;
const TONE_SPREAD_CELLS: f32 = 2.0;
const TONE_SPREAD_REACH: i32 = 4;
const TONE_STAND_IN: f32 = 0.01;
const TONE_FLOOR: f32 = 1.0e-6;
const TONE_QUARTER: u32 = 4u;

struct ToneFrame {
    // x: strength, y: clamp (stops), z: latitude (stops), w: the highlight
    // knee the tone pass rolls off at (one or more: none).
    tone: vec4f,
    // The picture's size, then the quarter picture's.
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

// One bin of one cell, from the grid's texture: (weight, mean).
fn tone_bin(grid: texture_2d<f32>, col: u32, row: u32, bin: u32) -> vec2f {
    if (bin == TONE_BINS) {
        return textureLoad(grid, vec2u(col * TONE_TEXELS + TONE_TEXELS - 1u, row), 0).xy;
    }
    let t = textureLoad(grid, vec2u(col * TONE_TEXELS + bin / 2u, row), 0);
    return select(t.xy, t.zw, (bin & 1u) == 1u);
}

// The neighbourhood's mean log luminance at pixel `pixel` (its integer
// coordinates), among the light of about `own`: `tone::local`.
fn tone_local(grid: texture_2d<f32>, f: ToneFrame, pixel: vec2u, own: f32) -> f32 {
    let cols = u32(f.grid.x);
    let rows = u32(f.grid.y);
    let gx = clamp((f32(pixel.x) + 0.5) / f.picture.x * f.grid.x - 0.5, 0.0, f32(cols - 1u));
    let gy = clamp((f32(pixel.y) + 0.5) / f.picture.y * f.grid.y - 0.5, 0.0, f32(rows - 1u));
    let c0 = u32(floor(gx));
    let r0 = u32(floor(gy));
    let c1 = min(c0 + 1u, cols - 1u);
    let r1 = min(r0 + 1u, rows - 1u);
    let fx = gx - f32(c0);
    let fy = gy - f32(r0);
    let b = tone_bin_of(own);
    let b0 = u32(b.x);
    let b1 = u32(b.y);
    var w = 0.0;
    var s = 0.0;
    var wt = 0.0;
    var st = 0.0;
    let cs = array<u32, 4>(c0, c1, c0, c1);
    let rs = array<u32, 4>(r0, r0, r1, r1);
    let ks = array<f32, 4>((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);
    for (var i = 0u; i < 4u; i++) {
        let k = ks[i];
        let lo = tone_bin(grid, cs[i], rs[i], b0);
        let hi = tone_bin(grid, cs[i], rs[i], b1);
        w += k * (1.0 - b.z) * lo.x;
        s += k * (1.0 - b.z) * lo.x * lo.y;
        w += k * b.z * hi.x;
        s += k * b.z * hi.x * hi.y;
        let whole = tone_bin(grid, cs[i], rs[i], TONE_BINS);
        wt += k * whole.x;
        st += k * whole.x * whole.y;
    }
    var whole = own;
    if (wt > 0.0) { whole = st / wt; }
    if (w <= 0.0) { return whole; }
    let share = w * w / (w * w + TONE_STAND_IN * TONE_STAND_IN);
    return share * (s / w) + (1.0 - share) * whole;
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
fn tone_apply(grid: texture_2d<f32>, f: ToneFrame, pixel: vec2u, rgb: vec3f) -> vec3f {
    let own = tone_log_luma(rgb);
    let ev = tone_stops(f, tone_local(grid, f, pixel, own));
    return tone_roll_off(rgb * exp2(ev), f.tone.w);
}
