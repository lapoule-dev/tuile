// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The local tone's grid, in four fragment passes, after `tone.wgsl`: the
// quarter picture's log luminance, the grid built from it, its blur across
// the columns (and the neighbouring bins), its blur down the rows. Each is
// `tone`'s function of the same name, on the GPU. Fragment passes, not
// compute: they run where a renderer draws at all, WebGL2 included.

@group(0) @binding(0) var<uniform> frame: ToneFrame;
@group(0) @binding(1) var source: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let corner = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}

// The quarter picture: each texel the mean log luminance of its block of
// pixels, those past the picture's edge clamped to it (`tone::quarter`).
@fragment
fn fs_quarter(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let q = vec2u(at.xy);
    let last = vec2u(frame.picture.xy) - 1u;
    var s = 0.0;
    for (var dy = 0u; dy < TONE_QUARTER; dy++) {
        for (var dx = 0u; dx < TONE_QUARTER; dx++) {
            let p = min(q * TONE_QUARTER + vec2u(dx, dy), last);
            s += tone_log_luma(textureLoad(source, p, 0).rgb);
        }
    }
    return vec4f(s / f32(TONE_QUARTER * TONE_QUARTER), 0.0, 0.0, 1.0);
}

// The quarter texels a cell centred at `c`, `size` wide, gathers from
// (`tone::footprint`).
fn footprint(c: f32, size: f32, len: u32) -> vec2u {
    let lo = u32(max(ceil(c - size - 0.5), 0.0));
    let hi = u32(clamp(floor(c + size - 0.5) + 1.0, 0.0, f32(len)));
    return vec2u(lo, max(hi, lo));
}

// The grid before its blur (`tone::build`): this texel's two bins, or the
// cell's whole.
@fragment
fn fs_build(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let col = t.x / TONE_TEXELS;
    let j = t.x % TONE_TEXELS;
    let row = t.y;
    let qw = u32(frame.picture.z);
    let qh = u32(frame.picture.w);
    let cw = frame.picture.z / frame.grid.x;
    let ch = frame.picture.w / frame.grid.y;
    let cx = (f32(col) + 0.5) * cw;
    let cy = (f32(row) + 0.5) * ch;
    let xs = footprint(cx, cw, qw);
    let ys = footprint(cy, ch, qh);
    let whole = j == TONE_TEXELS - 1u;
    let lo_bin = 2u * j;
    var w0 = 0.0;
    var s0 = 0.0;
    var w1 = 0.0;
    var s1 = 0.0;
    for (var qy = ys.x; qy < ys.y; qy++) {
        let ty = 1.0 - abs(f32(qy) + 0.5 - cy) / ch;
        if (ty <= 0.0) { continue; }
        for (var qx = xs.x; qx < xs.y; qx++) {
            let tx = 1.0 - abs(f32(qx) + 0.5 - cx) / cw;
            if (tx <= 0.0) { continue; }
            let ws = tx * ty;
            let y = textureLoad(source, vec2u(qx, qy), 0).x;
            if (whole) {
                w0 += ws;
                s0 += ws * y;
                continue;
            }
            let b = tone_bin_of(y);
            let b0 = u32(b.x);
            let b1 = u32(b.y);
            // Each of the sample's two bins, where it is one of this
            // texel's.
            if (b0 == lo_bin) { w0 += ws * (1.0 - b.z); s0 += ws * (1.0 - b.z) * y; }
            if (b0 == lo_bin + 1u) { w1 += ws * (1.0 - b.z); s1 += ws * (1.0 - b.z) * y; }
            if (b1 == lo_bin) { w0 += ws * b.z; s0 += ws * b.z * y; }
            if (b1 == lo_bin + 1u) { w1 += ws * b.z; s1 += ws * b.z * y; }
        }
    }
    let area = cw * ch;
    let m0 = select(0.0, s0 / w0, w0 > 0.0);
    let m1 = select(0.0, s1 / w1, w1 > 0.0);
    if (whole) { return vec4f(w0 / area, m0, 0.0, 0.0); }
    return vec4f(w0 / area, m0, w1 / area, m1);
}

// Sums of weights `gs`, weight `w` and weight times mean `s`.
struct ToneSum {
    gs: f32,
    w: f32,
    s: f32,
}

fn add(a: ToneSum, g: f32, bin: vec2f) -> ToneSum {
    return ToneSum(a.gs + g, a.w + g * bin.x, a.s + g * bin.x * bin.y);
}

fn normalised(a: ToneSum) -> vec2f {
    return vec2f(select(0.0, a.w / a.gs, a.gs > 0.0), select(0.0, a.s / a.w, a.w > 0.0));
}

// One bin blurred across the columns and its neighbouring bins
// (`tone::blur_across`).
fn across(col: u32, row: u32, bin: u32) -> vec2f {
    let cols = i32(frame.grid.x);
    var a = ToneSum(0.0, 0.0, 0.0);
    for (var o = -TONE_SPREAD_REACH; o <= TONE_SPREAD_REACH; o++) {
        let c = i32(col) + o;
        if (c < 0 || c >= cols) { continue; }
        let g = tone_spread(o);
        if (bin == TONE_BINS) {
            a = add(a, g, tone_bin(source, u32(c), row, bin));
            continue;
        }
        for (var db = -1; db <= 1; db++) {
            let b = i32(bin) + db;
            if (b < 0 || b >= i32(TONE_BINS)) { continue; }
            let tap = select(1.0, 2.0, db == 0);
            a = add(a, g * tap, tone_bin(source, u32(c), row, u32(b)));
        }
    }
    return normalised(a);
}

@fragment
fn fs_across(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let col = t.x / TONE_TEXELS;
    let j = t.x % TONE_TEXELS;
    if (j == TONE_TEXELS - 1u) { return vec4f(across(col, t.y, TONE_BINS), 0.0, 0.0); }
    return vec4f(across(col, t.y, 2u * j), across(col, t.y, 2u * j + 1u));
}

// One bin blurred down the rows (`tone::blur_down`).
fn down(col: u32, row: u32, bin: u32) -> vec2f {
    let rows = i32(frame.grid.y);
    var a = ToneSum(0.0, 0.0, 0.0);
    for (var o = -TONE_SPREAD_REACH; o <= TONE_SPREAD_REACH; o++) {
        let r = i32(row) + o;
        if (r < 0 || r >= rows) { continue; }
        a = add(a, tone_spread(o), tone_bin(source, col, u32(r), bin));
    }
    return normalised(a);
}

@fragment
fn fs_down(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let col = t.x / TONE_TEXELS;
    let j = t.x % TONE_TEXELS;
    if (j == TONE_TEXELS - 1u) { return vec4f(down(col, t.y, TONE_BINS), 0.0, 0.0); }
    return vec4f(down(col, t.y, 2u * j), down(col, t.y, 2u * j + 1u));
}
