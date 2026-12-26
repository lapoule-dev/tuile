// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The local tone's grid, in four fragment passes, after `tone.wgsl`: the
// fine picture's log luminance, the grid built from it, its blur across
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

// The pixels fine texel `i` of `n` covers along a side of `len` pixels
// (`tone::covered`).
fn covered(i: u32, n: u32, len: u32) -> vec2u {
    let lo = min(i * len / n, len - 1u);
    let hi = clamp((i + 1u) * len / n, lo + 1u, len);
    return vec2u(lo, hi);
}

// The fine picture: each texel the mean log luminance of the pixels it
// covers (`tone::fine`).
@fragment
fn fs_fine(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let size = vec2u(frame.picture.xy);
    let fine = vec2u(frame.picture.zw);
    let xs = covered(t.x, fine.x, size.x);
    let ys = covered(t.y, fine.y, size.y);
    var s = 0.0;
    for (var y = ys.x; y < ys.y; y++) {
        for (var x = xs.x; x < xs.y; x++) {
            s += tone_log_luma(textureLoad(source, vec2u(x, y), 0).rgb);
        }
    }
    return vec4f(s / f32((xs.y - xs.x) * (ys.y - ys.x)), 0.0, 0.0, 1.0);
}

// The tent weight of fine texel `i` for cell `c` (`tone::tent`).
fn tent(i: i32, c: u32) -> f32 {
    let centre = f32(c * TONE_FINE) + f32(TONE_FINE) * 0.5;
    return max(1.0 - abs((f32(i) + 0.5) - centre) / f32(TONE_FINE), 0.0);
}

// The grid before its blur (`tone::build`): this texel's tile, two bins or
// the cells' whole.
@fragment
fn fs_build(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let rows = u32(frame.grid.y);
    let col = t.x;
    let tile = t.y / rows;
    let row = t.y % rows;
    let fw = i32(frame.picture.z);
    let fh = i32(frame.picture.w);
    let whole = tile == TONE_TILES - 1u;
    let lo_bin = 2u * tile;
    let reach = i32(TONE_FINE) / 2;
    var w0 = 0.0;
    var s0 = 0.0;
    var w1 = 0.0;
    var s1 = 0.0;
    for (var j = i32(row * TONE_FINE) - reach; j < i32((row + 1u) * TONE_FINE) + reach; j++) {
        if (j < 0 || j >= fh) { continue; }
        let ty = tent(j, row);
        for (var i = i32(col * TONE_FINE) - reach; i < i32((col + 1u) * TONE_FINE) + reach; i++) {
            if (i < 0 || i >= fw) { continue; }
            let ws = tent(i, col) * ty;
            let y = textureLoad(source, vec2u(u32(i), u32(j)), 0).x;
            let d = y - TONE_MID;
            if (whole) {
                w0 += ws;
                s0 += ws * d;
                continue;
            }
            let b = tone_bin_of(y);
            let b0 = u32(b.x);
            let b1 = u32(b.y);
            // Each of the sample's two bins, where it is one of this
            // tile's.
            if (b0 == lo_bin) { w0 += ws * (1.0 - b.z); s0 += ws * (1.0 - b.z) * d; }
            if (b0 == lo_bin + 1u) { w1 += ws * (1.0 - b.z); s1 += ws * (1.0 - b.z) * d; }
            if (b1 == lo_bin) { w0 += ws * b.z; s0 += ws * b.z * d; }
            if (b1 == lo_bin + 1u) { w1 += ws * b.z; s1 += ws * b.z * d; }
        }
    }
    let area = f32(TONE_FINE * TONE_FINE);
    return vec4f(w0, s0, w1, s1) / area;
}

// Weights' sum and the weighted bin.
struct ToneSum {
    gs: f32,
    b: vec2f,
}

fn add(a: ToneSum, g: f32, bin: vec2f) -> ToneSum {
    return ToneSum(a.gs + g, a.b + g * bin);
}

fn mean(a: ToneSum) -> vec2f {
    return select(a.b, a.b / a.gs, a.gs > 0.0);
}

// One bin blurred across the columns and its neighbouring bins
// (`tone::blur_across`).
fn across(col: u32, row: u32, bin: u32) -> vec2f {
    let cols = i32(frame.grid.x);
    let rows = u32(frame.grid.y);
    var a = ToneSum(0.0, vec2f(0.0));
    for (var o = -TONE_SPREAD_REACH; o <= TONE_SPREAD_REACH; o++) {
        let c = i32(col) + o;
        if (c < 0 || c >= cols) { continue; }
        let g = tone_spread(o);
        if (bin == TONE_BINS) {
            a = add(a, g, tone_bin(source, rows, u32(c), row, bin));
            continue;
        }
        for (var db = -1; db <= 1; db++) {
            let b = i32(bin) + db;
            if (b < 0 || b >= i32(TONE_BINS)) { continue; }
            let tap = select(1.0, 2.0, db == 0);
            a = add(a, g * tap, tone_bin(source, rows, u32(c), row, u32(b)));
        }
    }
    return mean(a);
}

@fragment
fn fs_across(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let rows = u32(frame.grid.y);
    let tile = t.y / rows;
    let row = t.y % rows;
    if (tile == TONE_TILES - 1u) { return vec4f(across(t.x, row, TONE_BINS), 0.0, 0.0); }
    return vec4f(across(t.x, row, 2u * tile), across(t.x, row, 2u * tile + 1u));
}

// One bin blurred down the rows (`tone::blur_down`).
fn down(col: u32, row: u32, bin: u32) -> vec2f {
    let rows = i32(frame.grid.y);
    var a = ToneSum(0.0, vec2f(0.0));
    for (var o = -TONE_SPREAD_REACH; o <= TONE_SPREAD_REACH; o++) {
        let r = i32(row) + o;
        if (r < 0 || r >= rows) { continue; }
        a = add(a, tone_spread(o), tone_bin(source, u32(rows), col, u32(r), bin));
    }
    return mean(a);
}

@fragment
fn fs_down(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let t = vec2u(at.xy);
    let rows = u32(frame.grid.y);
    let tile = t.y / rows;
    let row = t.y % rows;
    if (tile == TONE_TILES - 1u) { return vec4f(down(t.x, row, TONE_BINS), 0.0, 0.0); }
    return vec4f(down(t.x, row, 2u * tile), down(t.x, row, 2u * tile + 1u));
}
