// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// What a tile's sea texture holds, derived on the GPU from the tile's
// water mask and the imagery it wears: per texel, the water colour the
// imagery has there (display bytes, black where it has none) and a depth
// (alpha, the log ladder `sea_depth_of` reads; 0 is land); and in the
// level under it, at half the side, the gain the tone of the imagery seen
// through the water is matched to the neighbours' by (`sea_gain_of`), the
// one the colour kept here was matched by. The proof of concept's
// `loadBase()`, texel by texel, in two compute passes:
//
// - `sea_bake`, once per batch of imagery the tile binds: the imagery at
//   the texel, and whether it is water. The mask decides, except within a
//   band about its shoreline, where the imagery's colour does — the mask
//   has the terrain's texels, the imagery has its own, finer ones, and a
//   lagoon the mask calls land is sea.
// - `sea_derive`, once: the distance to the shore, the depth the colour
//   says capped by that distance so the sea bed leaves the beach gently,
//   the colour of the water about the texel, and the colour lent to the
//   land texels along the waterline so the texture filtered across it
//   stays the sea's.
//
// Prepended are the bindings (`derive_wgsl`): `derive` the parameters,
// `derive_samp`, `derive_imagery` the placement table, `derive_mask` (one
// channel, the coverage), `derive_out` the texture's first level written,
// `derive_baked` the first pass's result read by the second,
// `derive_near{0..3}` what the neighbours lend past the west, east, north
// and south edges — a mask, or a sea derived already, whose colour is lent
// too (`derive.neighbours` says which, and where in it) — `derive_gain`
// the texture's second level written, and `derive_img{n}` the imagery
// slots.

const SEA_DERIVE_RINGS: u32 = 14u;
const SEA_DERIVE_DIRECTIONS: u32 = 16u;
// The tone matched to a neighbour's: how far in from the edge the match
// fades out, strides of the blur; how far along the edge, either way, the
// two tones are read; how many strides deep each is read.
const SEA_MATCH_RAMP_STRIDES: f32 = 12.0;
const SEA_MATCH_ALONG: i32 = 6;
const SEA_MATCH_DEEP: i32 = 2;

fn sea_derive_to_srgb(c: vec3f) -> vec3f {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3f(0.0)), vec3f(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3f(0.0031308));
}

// One imagery layer over what is already there: `blend_layer`
// (tuile-core's raster.wgsl) for a compute pass, the level picked from the
// texel's own footprint rather than from screen derivatives.
fn sea_bake_layer(dst: vec4f, tex: texture_2d<f32>, uv: vec2f, slot: u32, grad: f32) -> vec4f {
    let coverage = derive_imagery.layers[2u * slot];
    let placement = derive_imagery.layers[2u * slot + 1u];
    let above = step(coverage.xy, uv);
    let below = step(uv, coverage.zw);
    let mask = above.x * above.y * below.x * below.y;
    let texel = textureSampleGrad(
        tex,
        derive_samp,
        uv * placement.zw + placement.xy,
        vec2f(grad * placement.z, 0.0),
        vec2f(0.0, grad * placement.w),
    );
    return vec4f(mix(dst.rgb, texel.rgb, mask * texel.a), dst.a + mask);
}

// Whether a colour of the imagery, display bytes, is water: blue and green
// against red, and blue not far under green — which keeps vegetation (green
// over blue) and sand (red over blue) on land. A neutral colour is surf
// where the mask has water, and concrete or a grey roof where it has not.
// A dark colour says nothing — deep water, a shadow, a wet rock are all
// of it, and the hue of a few bytes is noise — so the mask decides: put
// to the hue test, the dark green of a bay was land wherever the mask's
// shoreline passed, a quilt of the band about it.
const SEA_WATER_DARK: f32 = 60.0;
fn sea_water_coloured(c: vec3f, mask_water: bool) -> bool {
    let mn = min(c.r, min(c.g, c.b));
    let mx = max(c.r, max(c.g, c.b));
    if (mx < SEA_WATER_DARK) {
        return mask_water;
    }
    if (mx - mn < 12.0) {
        return mask_water && mn > 150.0;
    }
    return c.b > c.r - 18.0 && c.g > c.r - 8.0 && c.b >= 0.78 * c.g;
}

// What a neighbour lends at `q` of its own uv square, past the tile's
// `side` (west, east, north, south): its colour where it lends a derived
// sea (black where that has none, or where a mask is lent, which has no
// colour), and whether the ground is water — a derived sea's depth is 0
// on land, a mask's coverage is its first channel.
fn sea_lent_at(side: i32, q: vec2f) -> vec4f {
    let lent = derive.neighbours[side];
    let at = clamp(q, vec2f(0.0), vec2f(1.0)) * lent.z + lent.xy;
    var t: vec4f;
    switch side {
        case 0: { t = textureSampleLevel(derive_near0, derive_samp, at, 0.0); }
        case 1: { t = textureSampleLevel(derive_near1, derive_samp, at, 0.0); }
        case 2: { t = textureSampleLevel(derive_near2, derive_samp, at, 0.0); }
        default: { t = textureSampleLevel(derive_near3, derive_samp, at, 0.0); }
    }
    if (lent.w > 1.5) {
        return vec4f(t.rgb, select(0.0, 1.0, t.a >= SEA_SHORE_ALPHA));
    }
    return vec4f(0.0, 0.0, 0.0, select(0.0, 1.0, t.r >= 0.5));
}

// The side of the tile a uv past its square lies past, -1 inside, and the
// uv moved into the neighbour's square there.
fn sea_side_past(uv: vec2f) -> i32 {
    if (uv.x < 0.0) { return 0; }
    if (uv.x > 1.0) { return 1; }
    if (uv.y < 0.0) { return 2; }
    if (uv.y > 1.0) { return 3; }
    return -1;
}

fn sea_into_neighbour(side: i32, uv: vec2f) -> vec2f {
    switch side {
        case 0: { return vec2f(uv.x + 1.0, uv.y); }
        case 1: { return vec2f(uv.x - 1.0, uv.y); }
        case 2: { return vec2f(uv.x, uv.y + 1.0); }
        default: { return vec2f(uv.x, uv.y - 1.0); }
    }
}

// The mask's coverage at a place in the tile's uv square — or past one of
// its edges, in what the neighbour lent for that side, so that a shore
// just over the edge is seen and the sea bed leaves it as gently as any
// other. Past an edge with no neighbour lent, the tile's own edge stands
// for what is beyond it.
fn sea_mask_at(uv: vec2f) -> f32 {
    let side = sea_side_past(uv);
    if (side < 0) {
        return textureSampleLevel(derive_mask, derive_samp, uv, 0.0).r;
    }
    if (derive.neighbours[side].w < 0.5) {
        return textureSampleLevel(derive_mask, derive_samp, clamp(uv, vec2f(0.0), vec2f(1.0)), 0.0).r;
    }
    return sea_lent_at(side, sea_into_neighbour(side, uv)).a;
}

// The imagery under a place of the tile: this batch's layers, each over
// what is under it; the alpha counts the layers that cover the place.
fn sea_bake_ground(uv: vec2f, grad: f32) -> vec4f {
    var ground = vec4f(0.0);
    //#SEA_BAKE_SAMPLES
    return ground;
}

// The imagery's word on whether a place is water: 1 by its colour, 0 land,
// -1 where this batch's layers have no picture of it (it abstains).
fn sea_water_vote(uv: vec2f, grad: f32) -> i32 {
    let ground = sea_bake_ground(uv, grad);
    if (ground.a <= 0.5) {
        return -1;
    }
    let c = sea_derive_to_srgb(ground.rgb) * 255.0;
    return select(0, 1, sea_water_coloured(c, sea_mask_at(uv) >= 0.5));
}

@compute @workgroup_size(8, 8, 1)
fn sea_bake(@builtin(global_invocation_id) id: vec3u) {
    let side = u32(derive.size.x);
    if (id.x >= side || id.y >= side) {
        return;
    }
    let uv = (vec2f(id.xy) + 0.5) / f32(side);
    let grad = 1.0 / f32(side);
    let ground = sea_bake_ground(uv, grad);
    let covered = ground.a > 0.5;
    // A later batch leaves what the first wrote where it brings nothing.
    if (!covered && derive.size.w == 0.0) {
        return;
    }
    let m = sea_mask_at(uv);
    var water = m >= 0.5;
    var colour = vec3f(0.0);
    if (covered) {
        colour = sea_derive_to_srgb(ground.rgb);
        // Within the band about the mask's shoreline the imagery decides:
        // a fraction of the tile, two texels of a full grid.
        let reach = derive.reach.x;
        var lo = m;
        var hi = m;
        for (var j = -1; j <= 1; j++) {
            for (var i = -1; i <= 1; i++) {
                let s = sea_mask_at(uv + vec2f(f32(i), f32(j)) * reach);
                lo = min(lo, s);
                hi = max(hi, s);
            }
        }
        if (lo < 0.5 && hi >= 0.5) {
            // The colour test texel by texel drew the waterline as the
            // texels' squares, a step at every stray texel of either kind.
            // Each texel decides with its eight neighbours instead: the
            // majority of the nine, so a lone texel goes with the water or
            // the land about it and the line follows the coast rather than
            // the grid. A neighbour this batch has no picture of abstains;
            // a tie leaves the texel's own word.
            let own = sea_water_coloured(colour * 255.0, water);
            var yes = select(0, 1, own);
            var votes = 1;
            for (var j = -1; j <= 1; j++) {
                for (var i = -1; i <= 1; i++) {
                    if (i == 0 && j == 0) {
                        continue;
                    }
                    let v = sea_water_vote(uv + vec2f(f32(i), f32(j)) * grad, grad);
                    if (v >= 0) {
                        yes += v;
                        votes += 1;
                    }
                }
            }
            water = select(own, yes * 2 > votes, yes * 2 != votes);
        }
    }
    textureStore(derive_out, vec2i(id.xy), vec4f(colour, select(0.0, 1.0, water)));
}

fn sea_baked(p: vec2i) -> vec4f {
    let last = i32(derive.size.x) - 1;
    return textureLoad(derive_baked, clamp(p, vec2i(0), vec2i(last)), 0);
}

// Whether a texel is inside the tile's own square.
fn sea_inside(p: vec2i) -> bool {
    let side = i32(derive.size.x);
    return p.x >= 0 && p.y >= 0 && p.x < side && p.y < side;
}

// What is at a texel: inside the tile what the bake wrote, its colour and
// whether it is water; past an edge what the neighbour lent — its colour
// too where it lent a sea derived, black where it lent a mask — and the
// tile's own edge past one with nothing lent.
fn sea_about(p: vec2i) -> vec4f {
    if (sea_inside(p)) {
        return sea_baked(p);
    }
    let uv = (vec2f(p) + 0.5) / derive.size.x;
    let side = sea_side_past(uv);
    if (derive.neighbours[side].w < 0.5) {
        return sea_baked(p);
    }
    return sea_lent_at(side, sea_into_neighbour(side, uv));
}

// One where a texel is water with a colour of its own, 0 otherwise: what
// the colour of the water about a place is averaged over, so that no land
// and no blank is ever dragged into the sea.
fn sea_coloured_water(s: vec4f) -> f32 {
    return select(0.0, 1.0, s.a > 0.5 && max(s.r, max(s.g, s.b)) > 0.0);
}

// The depth the proof of concept reads off a water colour, display bytes:
// a hundred and fifty metres in black water, a metre over bright sand,
// and the reef crest where the surf is white.
fn sea_depth_of_colour(c: vec3f) -> f32 {
    let t = clamp((c.g - 15.0) / 155.0, 0.0, 1.0);
    var d = 150.0 * pow(1.0 / 150.0, t);
    if (min(c.r, min(c.g, c.b)) > 150.0) {
        d = 0.3;
    }
    return d;
}

// The alpha under which a texel is land, sea.wgsl's `SEA_SHORE_ALPHA`
// (the two are kept equal by a test). The waterline is written as a ramp
// across it, three texels wide on either side: a land texel next to the
// water sits just under it, the water texel next to the land just over,
// so the texture filtered between them crosses it along a line that
// bends with the shore, not along the texels' squares — a step between
// 0 and the shallowest depth, filtered, drew the waterline as rounded
// squares a texel wide, which read as a staircase along every beach.
const SEA_SHORE_ALPHA: f32 = 0.12;
const SEA_SHORE_RAMP_TEXELS: f32 = 3.0;
// How far from the shore the beach reaches, metres: the second level's
// alpha is 1 at the waterline and 0 past this, and the surface stays as
// clear as the water is shallow within it, whatever the distance
// (`sea_compose`'s `beach`). The cap on the depth reaches as far.
const SEA_BEACH_METRES: f32 = 36.0;

// The inverse of `sea_depth_of`: the byte of the log ladder, as a texel.
fn sea_depth_texel(depth: f32) -> f32 {
    let t = clamp(log(depth / 0.1) / log(2000.0), 0.0, 1.0);
    return (1.0 + 254.0 * t) / 255.0;
}

// How far `p` is from the tile's edge on `side`, texels, from the texel's
// centre.
fn sea_from_edge(side: i32, p: vec2i) -> f32 {
    let last = derive.size.x;
    switch side {
        case 0: { return f32(p.x) + 0.5; }
        case 1: { return last - f32(p.x) - 0.5; }
        case 2: { return f32(p.y) + 0.5; }
        default: { return last - f32(p.y) - 0.5; }
    }
}

// A texel of the strip along the edge on `side`, `along` texels along it
// from `p` and `deep` texels in from the edge: in from it inside the tile
// for `deep` 0 and above, past it in the neighbour below 0.
fn sea_strip_texel(side: i32, p: vec2i, along: i32, deep: i32) -> vec2i {
    let last = i32(derive.size.x) - 1;
    switch side {
        case 0: { return vec2i(deep, p.y + along); }
        case 1: { return vec2i(last - deep, p.y + along); }
        case 2: { return vec2i(p.x + along, deep); }
        default: { return vec2i(p.x + along, last - deep); }
    }
}

// The tone of the water matched to the neighbours' where they lend a sea
// derived: the imagery is a patchwork of acquisitions, and an edge of the
// patchwork that falls on a tile's edge would be a step in the sea's
// colour — and, read as a depth, a step from a lagoon to deep water —
// that no blur inside the tile can soften. The water just inside this
// edge is read against the water just past it, along the edge about `p`,
// and this texel's colour is moved by their ratio: wholly at the edge,
// and not at all a ramp in. The neighbour keeps its tone, this tile meets
// it; derived the other way round later, the neighbour reads its own tone
// past the edge and moves nothing — the match holds. The gain is kept in
// the texture's second level too (`sea_gain_texel`): over a lagoon the
// sea is clear, and what shows is the imagery under it, read by the same
// gain so the patchwork's edge is matched there as well.
fn sea_match_gain(p: vec2i, stride: i32) -> vec3f {
    let ramp = min(SEA_MATCH_RAMP_STRIDES * f32(stride), derive.size.x * 0.5);
    var gain = vec3f(1.0);
    for (var side = 0; side < 4; side++) {
        if (derive.neighbours[side].w < 1.5) {
            continue;
        }
        let e = sea_from_edge(side, p);
        if (e >= ramp) {
            continue;
        }
        var inside = vec4f(0.0);
        var outside = vec4f(0.0);
        for (var j = -SEA_MATCH_ALONG; j <= SEA_MATCH_ALONG; j++) {
            for (var i = 0; i < SEA_MATCH_DEEP; i++) {
                let a = sea_about(sea_strip_texel(side, p, j * stride, i * stride));
                let b = sea_about(sea_strip_texel(side, p, j * stride, -(i + 1) * stride));
                inside += vec4f(a.rgb, 1.0) * sea_coloured_water(a);
                outside += vec4f(b.rgb, 1.0) * sea_coloured_water(b);
            }
        }
        if (inside.a > 0.0 && outside.a > 0.0) {
            let own = max(inside.rgb / inside.a, vec3f(1.0 / 255.0));
            let ratio = clamp((outside.rgb / outside.a) / own, vec3f(0.5), vec3f(2.0));
            // Two acquisitions of the same water differ by a tone; a
            // lagoon against the open sea past a reef on the edge differs
            // by far more, and is left as it is: the match fades out past
            // a third either way, gone by three quarters.
            let apart = abs(log2(dot(ratio, vec3f(0.3, 0.5, 0.2))));
            let same = 1.0 - smoothstep(0.4, 0.8, apart);
            gain *= mix(vec3f(1.0), ratio, same * (1.0 - e / ramp));
        }
    }
    return gain;
}

// A gain as the texture's second level keeps it: the inverse of
// `sea_gain_of` (sea.wgsl), a half to twice on a log scale with one at
// a byte of 127 exactly, so that an unmatched tone is read as it is.
fn sea_gain_texel(gain: vec3f) -> vec3f {
    return (127.0 + clamp(log2(gain), vec3f(-1.0), vec3f(1.0)) * 127.0) / 255.0;
}

@compute @workgroup_size(8, 8, 1)
fn sea_derive(@builtin(global_invocation_id) id: vec3u) {
    let side = i32(derive.size.x);
    if (i32(id.x) >= side || i32(id.y) >= side) {
        return;
    }
    let p = vec2i(id.xy);
    let here = sea_baked(p);
    let water = here.a > 0.5;
    let texel_m = derive.size.y;
    // The nearest texel of the other kind — the shore. For water its
    // distance caps the depth; for land the water found lends its colour.
    let far = derive.reach.z;
    var d = far * 1.5;
    var lent = vec3f(0.0);
    var lent_any = false;
    // The water about the texel, itself included, as a share of the nine:
    // what the waterline's ramp is written from where land and water
    // meet (`wet`), so that it crosses the shore alpha along the smoothed
    // boundary rather than along the texels' squares.
    var wet = select(0.0, 1.0, water);
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            if (i == 0 && j == 0) {
                continue;
            }
            let s = sea_about(p + vec2i(i, j));
            wet += select(0.0, 1.0, s.a > 0.5);
            if ((s.a > 0.5) != water) {
                d = min(d, length(vec2f(f32(i), f32(j))));
                if (!lent_any && max(s.r, max(s.g, s.b)) > 0.0) {
                    lent = s.rgb;
                    lent_any = true;
                }
            }
        }
    }
    let wet_share = wet / 9.0;
    // Rings out to `far`, tighter near: the first ring at a texel and a
    // half, the last at `far`, geometric between.
    for (var k = 0u; k < SEA_DERIVE_RINGS; k++) {
        let r = 1.5 * pow(far / 1.5, f32(k) / f32(SEA_DERIVE_RINGS - 1u));
        if (r >= d) {
            break;
        }
        for (var a = 0u; a < SEA_DERIVE_DIRECTIONS; a++) {
            let ang = (f32(a) + 0.5 * f32(k % 2u)) * (6.2831853 / f32(SEA_DERIVE_DIRECTIONS));
            let q = p + vec2i(round(vec2f(cos(ang), sin(ang)) * r));
            let s = sea_about(q);
            if ((s.a > 0.5) != water) {
                d = min(d, r);
                if (!lent_any && max(s.r, max(s.g, s.b)) > 0.0) {
                    lent = s.rgb;
                    lent_any = true;
                }
            }
        }
    }
    let shore_m = d * texel_m;
    // The water colour about here — near, and wide at the blur's stride —
    // over water texels that have a colour only, so no land is ever dragged
    // into the sea; across the tile's edges where a neighbour lends its
    // colour, so no blur stops on an edge. The tile's own texels are read
    // at the tone matched to the neighbours' (`sea_match_gain`), the
    // neighbours' as they are: at the edge the two agree.
    let stride = i32(derive.reach.y);
    let gain = sea_match_gain(p, stride);
    // The second level, at half the side: one texel in four writes it, the
    // ramp being far wider than a texel. Its alpha is the beach: how near
    // the shore is, 1 at the waterline, 0 past `SEA_BEACH_METRES`.
    if ((p.x & 1) == 0 && (p.y & 1) == 0) {
        let beach = 1.0 - smoothstep(0.0, SEA_BEACH_METRES, shore_m);
        textureStore(derive_gain, p / 2, vec4f(sea_gain_texel(gain), beach));
    }
    var near = vec4f(0.0);
    var mid = vec4f(0.0);
    var wide = vec4f(0.0);
    for (var j = -4; j <= 4; j++) {
        for (var i = -4; i <= 4; i++) {
            let q = p + vec2i(i, j) * stride;
            let s = sea_about(q);
            let g = select(vec3f(1.0), gain, sea_inside(q));
            wide += vec4f(s.rgb * g, 1.0) * sea_coloured_water(s);
            if (abs(i) <= 1 && abs(j) <= 1) {
                mid += vec4f(s.rgb * g, 1.0) * sea_coloured_water(s);
                let qn = p + vec2i(i, j);
                let n = sea_about(qn);
                let gn = select(vec3f(1.0), gain, sea_inside(qn));
                near += vec4f(n.rgb * gn, 1.0) * sea_coloured_water(n);
            }
        }
    }
    if (!water) {
        // Land: no depth, and the water's colour about it — averaged, or
        // the nearest found — so the texture filtered across the waterline
        // stays the sea's.
        if (wide.a > 0.0) {
            lent = wide.rgb / wide.a;
        }
        // Under the shore alpha, nearer it the nearer the water: the land
        // side of the waterline's ramp. Where water touches, the share of
        // water about the texel instead — twice the shore alpha at all
        // water, the alpha itself at half — so that the ramp, filtered,
        // crosses the shore alpha along the boundary smoothed over the
        // nine, not along the texels' squares: a texel's distance to the
        // nearest water, whole, drew the waterline as a staircase.
        var a = SEA_SHORE_ALPHA * max(0.0, 1.0 - d / SEA_SHORE_RAMP_TEXELS);
        if (wet_share > 0.0) {
            a = 2.0 * SEA_SHORE_ALPHA * wet_share;
        }
        textureStore(derive_out, p, vec4f(min(lent, vec3f(1.0)), a));
        return;
    }
    // Open water where the imagery says nothing; else the colour's depth,
    // smoothed near and, away from the shore where the imagery is only a
    // patchwork of acquisitions, blurred wide so no wave stops on a seam.
    // A texel whose nine neighbours have no colour — a blank in the
    // picture smaller than the wide taps' reach — takes the colour found
    // about it, never the open sea's: a rectangle of water darker than the
    // water about it is what a blank left before.
    var depth = 150.0;
    var colour = vec3f(0.0);
    var about = near;
    if (about.a <= 0.0) {
        about = mid;
    }
    if (about.a <= 0.0) {
        about = wide;
    }
    if (about.a <= 0.0) {
        // Counted for whoever derived: a sea blind over much of its tile
        // was derived over a picture not there yet, and is derived again.
        atomicAdd(&derive_blind.texels, 1u);
    } else {
        let c_near = min(about.rgb / about.a, vec3f(1.0)) * 255.0;
        var c_wide = c_near;
        if (wide.a > 0.0) {
            c_wide = min(wide.rgb / wide.a, vec3f(1.0)) * 255.0;
        }
        let blend = smoothstep(108.0, 324.0, shore_m);
        depth = mix(sea_depth_of_colour(c_near), sea_depth_of_colour(c_wide), blend);
        colour = c_near / 255.0;
        if (mid.a > 0.0) {
            colour = min(mid.rgb / mid.a, vec3f(1.0));
        }
    }
    // The sea bed leaves the beach gently whatever the imagery's colour
    // right at the coast.
    let cap = 0.6 + 0.7 * (shore_m / 36.0) * (shore_m / 36.0);
    depth = min(depth, cap);
    // The water side of the waterline's ramp: over the shore alpha, more
    // so the farther from the land, up to the depth's own alpha; where
    // land touches, the share of water about the texel, as on the land
    // side, so the two sides of the ramp are one smoothed boundary.
    var ramp = SEA_SHORE_ALPHA * (1.0 + d / SEA_SHORE_RAMP_TEXELS);
    if (wet_share < 1.0) {
        ramp = 2.0 * SEA_SHORE_ALPHA * wet_share;
    }
    // The ramp is the waterline's, a few texels wide: past them the depth
    // stands alone, the ramp fading out over as many again. Held to the
    // ramp wherever it was under the depth's alpha, a texture of coarse
    // texels — a film's far tile, a hundred metres and more a texel — had
    // its water a metre or two deep to the farthest ring and past it,
    // where no shore is: the swell dead over the tile, the next tile's
    // alive, and the sea a patchwork of squares to the horizon.
    let own = sea_depth_texel(depth);
    let a = mix(
        min(own, ramp),
        own,
        smoothstep(SEA_SHORE_RAMP_TEXELS, 2.0 * SEA_SHORE_RAMP_TEXELS, d),
    );
    textureStore(derive_out, p, vec4f(colour, a));
}
