// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// The sea surface: a sum of wave trains over a stated metric frame, its
// normal, crests and foam at a pixel's footprint, the reflection of the
// sky and the sun, over the water colour the place has. Prepended is the
// field's uniform (`sea`). Everything here is a pure function of a
// position (metres east and north of the field's anchor), a depth, a
// footprint (metres a pixel covers on the surface) and the field's time:
// no frame reads another, and two renderers that call these draw one sea.
//
// Directions are east-north-up at the anchor: x east, y north, z up.
// `sea_to_enu` and `sea_from_enu` turn a render-space direction into that
// frame and back.

const SEA_PI: f32 = 3.14159265;
const SEA_G: f32 = 9.81;
// Above 1 the crests sharpen and the troughs flatten.
const SEA_CREST: f32 = 1.4;
// The longest trains, which break into foam: the first of the table.
const SEA_LONG_WAVES: u32 = 10u;

// ---------------------------------------------------------------------------
// Noise: a hash and a value noise with its gradient, the sea's own, kept bit
// for bit so that a film's digests do not move with another module's noise.
// ---------------------------------------------------------------------------

fn sea_hash21(p: vec2i) -> f32 {
    var h = u32(p.x) * 0x9E3779B1u + u32(p.y) * 0x85EBCA77u;
    h ^= h >> 15u;
    h *= 0x2C1B3C6Du;
    h ^= h >> 12u;
    h *= 0x297A2D39u;
    h ^= h >> 15u;
    return f32(h) * (1.0 / 4294967296.0);
}

fn sea_vnoise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = p - i;
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let c = vec2i(i);
    let a = sea_hash21(c);
    let b = sea_hash21(c + vec2i(1, 0));
    let d = sea_hash21(c + vec2i(0, 1));
    let e = sea_hash21(c + vec2i(1, 1));
    return mix(mix(a, b, u.x), mix(d, e, u.x), u.y);
}

// The value noise with its analytic gradient: x the value, yz d/dp.
fn sea_vnoise_d(p: vec2f) -> vec3f {
    let i = floor(p);
    let f = p - i;
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let du = 30.0 * f * f * (f * (f - 2.0) + 1.0);
    let c = vec2i(i);
    let a = sea_hash21(c);
    let b = sea_hash21(c + vec2i(1, 0));
    let d = sea_hash21(c + vec2i(0, 1));
    let e = sea_hash21(c + vec2i(1, 1));
    return vec3f(
        mix(mix(a, b, u.x), mix(d, e, u.x), u.y),
        du.x * mix(b - a, e - d, u.y),
        du.y * mix(d - a, e - b, u.x),
    );
}

// ---------------------------------------------------------------------------
// The frame, and what a texel of the tile's sea texture says.
// ---------------------------------------------------------------------------

// The water colour a sea texel carries is display bytes (the derivation
// keeps the imagery's own, which its colour tests are stated in); linear
// for the lighting.
fn sea_srgb_to_linear(c: vec3f) -> vec3f {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3f(2.4));
    return select(hi, lo, c <= vec3f(0.04045));
}

fn sea_linear_to_srgb(c: vec3f) -> vec3f {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3f(0.0)), vec3f(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3f(0.0031308));
}

// The depth the proof of concept reads off a water colour, display bytes:
// a hundred and fifty metres in black water, a metre over bright sand,
// and the reef crest where the surf is white. The derivation's own
// (derive.wgsl, the same text, kept so by a test).
fn sea_depth_of_colour(c: vec3f) -> f32 {
    let t = clamp((c.g - 15.0) / 155.0, 0.0, 1.0);
    var d = 150.0 * pow(1.0 / 150.0, t);
    if (min(c.r, min(c.g, c.b)) > 150.0) {
        d = 0.3;
    }
    return d;
}

// What the water is like here: the colour the sea texel carries, made
// linear, and the depth its alpha says; or, where the texel carries no
// colour — the sea of a mask alone, bound while the drape's own sea is
// not worn, or a sea derived over a picture not there yet — the picture
// under the fragment itself when there is one (`pictured`): its colour,
// and the depth the derivation would have read from it, never deeper
// than the texel's own says (the shore's cap holds). Before, such a texel
// was deep water of the look's deep colour: a tile darker than the sea
// about it, square. Over bare ground, with no picture, it still is:
// `has` 0, deep water.
struct SeaLocal {
    colour: vec3f,
    depth: f32,
    has: f32,
}
fn sea_local_of(texel: vec4f, albedo: vec3f, pictured: bool) -> SeaLocal {
    var here: SeaLocal;
    here.depth = sea_depth_unguarded(texel.a);
    here.colour = albedo;
    here.has = 1.0;
    if (max(texel.r, max(texel.g, texel.b)) >= 1.0 / 255.0) {
        here.colour = sea_srgb_to_linear(texel.rgb);
        return here;
    }
    if (!pictured) {
        here.has = 0.0;
        return here;
    }
    here.depth = min(here.depth, sea_depth_of_colour(sea_linear_to_srgb(albedo) * 255.0));
    return here;
}

// Metres east and north of the anchor, from an offset in render space.
fn sea_enu(d: vec3f) -> vec2f {
    return vec2f(dot(d, sea.east.xyz), dot(d, sea.north.xyz));
}

fn sea_to_enu(v: vec3f) -> vec3f {
    return vec3f(dot(v, sea.east.xyz), dot(v, sea.north.xyz), dot(v, sea.up.xyz));
}

fn sea_from_enu(v: vec3f) -> vec3f {
    return sea.east.xyz * v.x + sea.north.xyz * v.y + sea.up.xyz * v.z;
}

// The depth a texel's alpha encodes, metres: 0 is land (−1 here), and
// 1..=255 of the byte is a log ladder from a tenth of a metre to two
// hundred metres, about three percent a step.
// The texel alpha under which the ground is land. Land is written 0 and
// the shallowest water the derivation writes — the sea bed's cap of 0.6 m
// one texel off the shore, or surf at 0.3 m — is 0.14 and more, so the
// texture filtered across the waterline crosses this half way between a
// land texel and a water texel: the shore is the smooth contour the
// filter draws through the texels, not the rounded square about every
// land texel that an edge at zero drew, a texel wide, over the beach.
const SEA_SHORE_ALPHA: f32 = 0.12;
fn sea_is_water(a: f32) -> bool {
    return a >= SEA_SHORE_ALPHA;
}
fn sea_depth_of(a: f32) -> f32 {
    if (!sea_is_water(a)) { return -1.0; }
    return sea_depth_unguarded(a);
}

// The same ladder past the gate: the depth for a pixel the waterline's
// feather lets on to the water, whose alpha sits just under the shore's.
fn sea_depth_unguarded(a: f32) -> f32 {
    return 0.1 * pow(2000.0, (max(a, 0.0) * 255.0 - 1.0) / 254.0);
}

// The pixel's share on the water side of the waterline. The waterline is
// the shore alpha's iso-line in the filtered sea texture; cut hard at
// every pixel it drew a staircase, a step a pixel, whatever the ramp's
// width in the texture. Feathered over the pixel — `da` the most the alpha
// changes to the next pixel across or down — it is a line. The feather is
// never wider than the shore alpha, so land far from any water, at 0,
// stays land.
fn sea_shore_share(a: f32, da: f32) -> f32 {
    let w = clamp(da, 1e-4, SEA_SHORE_ALPHA) * 0.5;
    return smoothstep(SEA_SHORE_ALPHA - w, SEA_SHORE_ALPHA + w, a);
}

// Whether a colour of the imagery, display bytes, is water, as a share:
// the derivation's test (`sea_water_coloured`, which answers yes or no
// for a texel) with each of its thresholds softened by a few bytes, so a
// pixel on either side of one is a share and not a flicker. Blue and
// green against red, and blue not far under green — vegetation (green
// over blue) and sand (red over blue) stay land. A neutral colour is surf
// where the prior has water, and concrete or a grey roof where it has
// not.
fn sea_water_score(c: vec3f, prior_water: bool) -> f32 {
    let mn = min(c.r, min(c.g, c.b));
    let mx = max(c.r, max(c.g, c.b));
    let prior = select(0.0, 1.0, prior_water);
    // Too dark to tell: the prior's word (the derivation's `SEA_WATER_DARK`).
    let dark = 1.0 - smoothstep(50.0, 70.0, mx);
    let neutral = 1.0 - smoothstep(8.0, 16.0, mx - mn);
    let surf = prior * smoothstep(140.0, 160.0, mn);
    let blue = smoothstep(-26.0, -10.0, c.b - c.r);
    let green = smoothstep(-16.0, 0.0, c.g - c.r);
    let over_green = smoothstep(0.70, 0.86, c.b / max(c.g, 1.0));
    return mix(mix(blue * green * over_green, surf, neutral), prior, dark);
}

// The waterline decided by the pixel. The sea texture's texels are metres
// across — five to twenty, the tile's level deciding — and the imagery's
// are decimetres: the waterline the texture draws is a staircase of its
// texels along every beach, whatever is painted on either side. About
// the texture's waterline — within the beach its second level keeps,
// some twenty-five metres either way, a few texels — the pixel's share
// on the water is the imagery's own colour put to the derivation's test,
// the texture's texel the prior for a neutral colour; past the beach the
// texture's share stands. Only where the ground is pictured, and only
// while a pixel covers less than some ten metres: coarser, the imagery's
// mips mix sand and water and the test says nothing — but there the
// staircase is under the pixel.
fn sea_pixel_band(beach: f32, fp: f32) -> f32 {
    return smoothstep(0.25, 0.6, beach) * (1.0 - smoothstep(8.0, 14.0, fp));
}
// The depth where the pixel decides the waterline: a texel the texture
// has as land, under a pixel the imagery has as water, is the waterline's
// own shallows and not the dry bed the texture's alpha reads as — else
// the surface the pixel let on was next to nothing there, and the
// texture's waterline showed through as a step in the surface's weight.
const SEA_WATERLINE_DEPTH: f32 = 0.6;
fn sea_pixel_depth(depth: f32, beach: f32, fp: f32) -> f32 {
    return mix(depth, max(depth, SEA_WATERLINE_DEPTH), sea_pixel_band(beach, fp));
}

fn sea_pixel_share(share: f32, a: f32, beach: f32, albedo: vec3f, pictured: f32, fp: f32) -> f32 {
    let band = sea_pixel_band(beach, fp) * pictured;
    if (band <= 0.0) { return share; }
    let c = sea_linear_to_srgb(albedo) * 255.0;
    return mix(share, sea_water_score(c, sea_is_water(a)), band);
}

// How coarse the imagery under the water is read, metres: the sea shows
// the bed through in the shallows, and read as it is the bed is the
// survey's grain and its acquisitions' seams; read no finer than this it
// is the soft bed the proof of concept drew from its thirty-six metre
// mosaic, whatever the imagery's own resolution. The mip bias that reads
// it so, for a sea texel's alpha and the metres a pixel covers on the
// ground: a bias of b widens the sample to 2^b pixels, so the bias that
// makes it this many metres is log2 of the ratio — 0 where a pixel
// already covers more, and on land, where the imagery is read as it is.
const SEA_BED_METRES: f32 = 36.0;
// Not about the waterline: there the pixel decides the waterline on the
// imagery read as it is (`sea_pixel_share`), and the bed read coarse
// texel by texel was itself the staircase, a blur against the sharp sand.
fn sea_bed_bias(a: f32, beach: f32, fp: f32) -> f32 {
    if (!sea_is_water(a)) { return 0.0; }
    return max(0.0, log2(SEA_BED_METRES / max(fp, 1e-3))) * (1.0 - sea_pixel_band(beach, fp));
}

// The gain a texel of the sea texture's second level encodes, per
// channel: what the imagery seen through the water is multiplied by so
// that its tone meets the neighbouring tiles' along the edges, as the
// water colour the first level keeps was matched (the derivation's
// `sea_gain_texel`). A half to twice on a log scale, one at a byte of
// 127: a texture with no second level, read at it, gives its first, and
// a tile that binds one is told so before it reads this.
fn sea_gain_of(t: vec4f) -> vec3f {
    return exp2((t.rgb * 255.0 - 127.0) / 127.0);
}

// ---------------------------------------------------------------------------
// The waves.
// ---------------------------------------------------------------------------

fn sea_phase_at_epoch(i: u32) -> f32 {
    return sea.phases[i / 4u][i % 4u];
}

// A slowly drifting distortion of the surface: bends the crests so that no
// two are parallel, which is what breaks the woven look of a plain sum of
// sines.
fn sea_wave_warp(p: vec2f) -> vec2f {
    let t = sea.params.x;
    let a = vec2f(sea_vnoise(p / 47.0 + t * 0.013), sea_vnoise(p / 47.0 + vec2f(31.4, -12.7) - t * 0.011)) - 0.5;
    let b = vec2f(sea_vnoise(p / 7.3 - t * 0.05), sea_vnoise(p / 7.3 + vec2f(-5.2, 19.1) + t * 0.04)) - 0.5;
    let c = vec2f(sea_vnoise(p / 900.0 + t * 0.002), sea_vnoise(p / 900.0 + vec2f(-21.3, 6.6) - t * 0.002)) - 0.5;
    return p + c * 90.0 + a * 10.0 + b * 1.2;
}

// Waves travel in groups: each train swells and fades over a few wavelengths.
fn sea_wave_env(i: u32, p: vec2f, l: f32) -> f32 {
    return 0.30 + 1.4 * sea_vnoise(p / (4.5 * l) + f32(i) * 13.17 + sea.params.x * 0.02);
}

// Seen from far a sea is never one even texture: gusts, currents and
// shelter leave kilometre-wide rougher and calmer patches.
fn sea_state(p: vec2f) -> f32 {
    let t = sea.params.x;
    return 0.40 + 0.80 * sea_vnoise(p / 2300.0 + t * 0.0020)
        + 0.50 * sea_vnoise(p / 640.0 + vec2f(9.2, -3.1) - t * 0.0040);
}

// The wind's mark on the water at the scale a far view resolves: gust
// streaks, long along the wind, with slicks between them, drifting
// downwind. A statistical texture rather than geometry, so it survives any
// footprint where the waves themselves do not: a rough patch scatters the
// sun wide and shows less sky, a slick mirrors the sky and holds a tight
// glint, and the whitecaps gather in the gusts. 0 in a slick, 1 in a gust;
// `sea.wind.x` says how far the sea is taken from plain.
fn sea_gust(p: vec2f) -> f32 {
    let t = sea.params.x;
    let wd = sea.waves[0].xy;
    let along = vec2f(dot(p, wd), dot(p, vec2f(-wd.y, wd.x)));
    let drift = vec2f(t * 3.0, 0.0);
    let g = 0.50 * sea_vnoise((along - drift * 0.5) / vec2f(2600.0, 520.0))
        + 0.30 * sea_vnoise((along - drift) / vec2f(900.0, 190.0) + vec2f(7.1, 3.3))
        + 0.20 * sea_vnoise((along - drift * 1.5) / vec2f(330.0, 75.0) + vec2f(-2.4, 9.8));
    return smoothstep(0.28, 0.72, g);
}

// A train's phase at `q`: its dispersion is folded into the epoch phase.
fn sea_phase(i: u32, q: vec2f) -> f32 {
    let w = sea.waves[i];
    return w.z * dot(w.xy, q) + sea_phase_at_epoch(i);
}

struct SeaSurface {
    // The surface's normal, east-north-up.
    normal: vec3f,
    // How high the crest stands here, metres, signed.
    crest: f32,
    // 1 right on a breaking lip, fading behind it; 0 where nothing breaks.
    foam_age: f32,
    // Bubbles under and around the foam.
    aerated: f32,
    // The sea-state patch here.
    state: f32,
    // The wind's far-field mark here: 0 in a slick, 1 in a gust.
    gust: f32,
}

// The surface at `p`, over `depth` metres of water, drawn for a pixel of
// footprint `fp` metres: every train the footprint resolves is summed into
// the slope, the longest also into how much steepness piles up on their
// crests — now and a few seconds ago, which is what leaves foam behind a
// crest that has moved on. Waves die with depth, so the swell stops on a
// reef and a lagoon lies calm with no special case.
fn sea_surface(p: vec2f, depth: f32, fp: f32) -> SeaSurface {
    let t = sea.params.x;
    var g = vec2f(0.0);
    var crest = 0.0;
    var breaking = vec4f(0.0);
    let q = sea_wave_warp(p);
    let state = sea_state(p);
    let gust = sea_gust(p);
    let count = u32(sea.look.w);
    for (var i = 0u; i < count; i++) {
        let w = sea.waves[i];
        let l = 2.0 * SEA_PI / w.z;
        let a0 = w.w * sea.params.y * state * sea_wave_env(i, p, l) * clamp(depth / (0.1 * l), 0.0, 1.0);
        let a = a0 * smoothstep(2.0 * fp, 7.0 * fp, l);
        let ph = sea_phase(i, q);
        let sn = 0.5 + 0.5 * sin(ph);
        g += w.xy * (a * w.z * SEA_CREST * pow(sn, SEA_CREST - 1.0) * cos(ph));
        crest += a * (2.0 * pow(sn, SEA_CREST) - 1.0);
        if (i < SEA_LONG_WAVES) {
            var sl = 0.5 + 0.5 * sin(ph + sqrt(SEA_G * w.z) * vec4f(0.0, 0.9, 2.0, 3.6));
            sl *= sl;
            // Foam ignores the sea-state patches: a rough patch has taller
            // waves, not a white sheet.
            breaking += (a0 / state) * w.z * sl * sl;
        }
    }
    // Wind chop riding on the swell: a soft isotropic grain rather than
    // more trains, which only ever draw parallel hatching.
    {
        let wd = sea.waves[0].xy;
        let slick = smoothstep(0.30, 0.55, sea_vnoise(p / 520.0 + vec2f(3.3, 8.1) + t * 0.003) * 0.6 + sea_vnoise(p / 130.0 - t * 0.006) * 0.4);
        let sh = sea.foam.z * clamp(depth / 0.4, 0.0, 1.0) * mix(0.25, 1.25, slick);
        let d1 = sea_vnoise_d(p / 1.9 - wd * t * 0.50).yz + sea_vnoise_d(p / 2.6 + vec2f(4.1, 9.3) + wd.yx * t * 0.21).yz;
        let d2 = sea_vnoise_d(p / 0.62 - wd * t * 0.95 + 13.1).yz + sea_vnoise_d(p / 0.83 + vec2f(-7.7, 2.9) - wd.yx * t * 0.40).yz;
        let d3 = sea_vnoise_d(p / 0.21 - wd * t * 1.60 + 5.7).yz;
        g += sh * (d1 * 0.050 * (1.0 - smoothstep(0.5, 1.6, fp))
            + d2 * 0.045 * (1.0 - smoothstep(0.15, 0.5, fp))
            + d3 * 0.040 * (1.0 - smoothstep(0.05, 0.17, fp)));
    }
    var out: SeaSurface;
    out.normal = normalize(vec3f(-g.x, -g.y, 1.0));
    out.crest = crest;
    // The breaking measure as a foam age: 1 right on a lip, fading behind.
    let br = (breaking / sea.foam.x - sea.foam.y) / 0.26 - vec4f(0.0, 0.20, 0.45, 0.75);
    let peak = max(max(br.x, br.y), max(br.z, br.w));
    let near = (1.0 - smoothstep(4.0, 14.0, fp)) * sea.params.w;
    // Whitecaps gather in the gusts and thin out in the slicks.
    let gathered = mix(1.0, 0.4 + 1.2 * gust, sea.wind.x);
    out.foam_age = clamp(peak, 0.0, 1.0) * near * gathered;
    out.aerated = clamp(peak * 0.9 + 0.35, 0.0, 1.0) * near;
    out.state = state;
    out.gust = gust;
    return out;
}

// What a surface displaces a vertex by, for a sheet that carries the long
// trains as geometry (metres east, north, up): the same waves the slope is
// of, at a cell of `cell` metres, which the trains it cannot resolve are
// dropped from.
fn sea_displacement(p: vec2f, depth: f32, cell: f32) -> vec3f {
    var off = vec3f(0.0);
    let q = sea_wave_warp(p);
    let state = sea_state(p);
    for (var i = 0u; i < SEA_LONG_WAVES; i++) {
        let w = sea.waves[i];
        let l = 2.0 * SEA_PI / w.z;
        let a = w.w * sea.params.y * state * sea_wave_env(i, p, l) * smoothstep(2.0 * cell, 5.0 * cell, l) * clamp(depth / (0.1 * l), 0.0, 1.0);
        let ph = sea_phase(i, q);
        off.z += a * (2.0 * pow(0.5 + 0.5 * sin(ph), SEA_CREST) - 1.0);
        off += vec3f(w.xy * (a * sea.params.z * cos(ph)), 0.0);
    }
    return off;
}

// ---------------------------------------------------------------------------
// The light.
// ---------------------------------------------------------------------------

// The line of sight `v` (towards the eye, east-north-up) reflected off the
// surface, kept above the horizon, and the Fresnel share of the sky in
// what the eye sees (w). The renderer looks the sky up along `xyz` its own
// way — a sky-view table, an analytic sky — and hands it back to
// `sea_compose`.
fn sea_reflection(s: SeaSurface, v: vec3f) -> vec4f {
    let ndv = clamp(dot(s.normal, v), 0.0, 1.0);
    // A slick mirrors the sky; a gust scatters it.
    let f = min(1.0, (0.02 + 0.98 * pow(1.0 - ndv, 5.0)) * mix(1.0, 1.25 - 0.50 * s.gust, sea.wind.x));
    var r = reflect(-v, s.normal);
    r.z = abs(r.z);
    return vec4f(r, f);
}

// A plain sky along `d`, east-north-up, for a renderer that has none of its
// own: a horizon band warming as the sun sets, a zenith blue, the sun's
// glow. The proof of concept's.
fn sea_flat_sky(d: vec3f, sun: vec3f, sun_col: vec3f) -> vec3f {
    let y = clamp(d.z, 0.0, 1.0);
    let day = smoothstep(0.0, 0.45, sun.z);
    let hz = mix(vec3f(0.80, 0.60, 0.44), vec3f(0.62, 0.75, 0.86), day);
    let zn = vec3f(0.13, 0.33, 0.68) * (0.35 + 0.65 * day);
    var c = mix(hz, zn, pow(y, 0.45));
    c += sun_col * pow(max(dot(d, sun), 0.0), 8.0) * 0.15;
    return c;
}

// The sun's colour by its height over the horizon, display-linear: white
// by day, warm at the edge of it. The proof of concept's.
fn sea_sun_colour(sun_z: f32) -> vec3f {
    let w = smoothstep(0.0, 0.5, sun_z);
    return vec3f(1.0, 0.55 + 0.42 * w, 0.30 + 0.60 * w);
}

// The sea's colour and its opacity over the imagery under it, display-linear.
//
// `local` is the water colour the imagery has here (display-linear) and
// `has_local` 1 when it has one, 0 to use deep water's; `v` the direction
// towards the eye and `sun` towards the sun, both east-north-up; `sun_col`
// the sun's colour; `sky_r` the sky along the reflected line of sight
// (`sea_reflection`'s xyz) and `f` the Fresnel share (its w); `beach`
// how near the shore is, 1 at the waterline and 0 some forty metres out
// (the sea texture's second level keeps it in its alpha).
//
// The body colour hands over to deep water past a hundred metres, where
// the imagery is only a patchwork of acquisitions, and is darker and bluer
// where the sea is rough. The opacity follows the depth, so the real
// imagery shows through in the shallows and the waterline is the imagery's
// own; foam — a lace on the waterline, bands up the beach, the crests'
// lips eroded into streaks as they age — is laid over the lot.
/// The most of the picture the sea veils at the beach: there the surface
/// is a veil on the picture, not a body over it (`sea_compose`).
const SEA_VEIL_ALPHA: f32 = 0.35;

fn sea_compose(p: vec2f, depth: f32, fp: f32, s: SeaSurface, local: vec3f, has_local: f32, ground: vec3f, pictured: f32, v: vec3f, sun: vec3f, sun_col: vec3f, sky_r: vec3f, f: f32, r: vec3f, beach: f32) -> vec4f {
    let t = sea.params.x;
    let deep = sea.look.xyz;
    // Far away, where a pixel spans metres, the colour the imagery has for
    // the water and the depth read from it are below the scale of what they
    // show, and what shows instead is the survey's mosaic — a tile of
    // another tone, a tile with no picture — seaming the sea along tile
    // edges and leaving a shallow reading half transparent over the raster.
    // From two metres a pixel the body hands over to deep water, and by
    // twelve the water is deep everywhere: the surface closes over the
    // picture. Nearer, a lagoon or a bank keeps its colour.
    // Not at the beach: within some twenty-five metres of the shore the
    // surface stays as clear as the water is shallow, so the waterline is
    // the picture's own. Closed over the picture there too, the surface
    // drew the shore's texels — coarser than the picture's — as an opaque
    // body against the sand: a staircase along every beach. Only while a
    // texel of the sea texture spans a pixel or more, though: past some
    // ten metres a pixel the staircase is under the pixel, and the beach
    // closes over the survey's shore like the rest. The handover is cut,
    // not blended: a tenth of it already closes the surface (a metre of
    // depth is a third opaque, three metres three quarters).
    let at_beach = smoothstep(0.1, 0.3, beach) * (1.0 - smoothstep(6.0, 10.0, fp));
    let far = smoothstep(2.0, 12.0, fp) * (1.0 - at_beach);
    let d = mix(depth, max(depth, 110.0), far);
    // At the beach the sea is a veil on the picture, not a body over it:
    // the water's colour is the picture's own under the fragment, and the
    // veil covers at most `SEA_VEIL_ALPHA` of it. The sea texture's texels
    // are coarser than the picture's — metres against decimetres — and
    // whatever they decide along the shore (the waterline, the depth, the
    // colour of the water) is drawn by the texel: as a body, each texel
    // was a block against the picture; as a veil, the blocks are a faint
    // modulation of the picture, and a lagoon stays the picture's lagoon.
    // Only where the ground is pictured: bare ground has nothing to veil.
    let veil = at_beach * pictured;
    // The body is the water's own colour wherever the picture has one,
    // and the look's deep water only where it has none or far away, where
    // the surface closes over the picture. Handed over to deep water by
    // the depth the texture reads — past a hundred metres — it was decided
    // tile by tile: dark water reads anywhere from seventy to a hundred
    // and forty metres off a few bytes of green, and the shore's cap on
    // the depth stops at the reach of the tile's own search, so two tiles
    // of the same water sat either side of the handover, one green and
    // one blue, a square each.
    var body = mix(mix(deep, local * 1.1, has_local), deep, far);
    body = mix(body, ground, veil);
    body *= 0.90 + 0.22 * sea_vnoise(p / 380.0 + t * 0.004);
    body *= 0.80 + 0.20 * s.state;
    // Gust streaks read darker, slicks lighter.
    body *= mix(1.0, 1.10 - 0.32 * s.gust, sea.wind.x);
    // The slope facing the sun.
    let lam = clamp(dot(s.normal, sun) / max(sun.z, 0.15), 0.0, 2.0);
    body *= mix(1.0, lam * lam, 0.85 - 0.45 * smoothstep(1.5, 10.0, fp));
    // Light through the crests.
    body += vec3f(0.02, 0.10, 0.09) * 0.8 * smoothstep(0.15, 1.3, s.crest / sea.foam.w);
    // Bubbles under and around the foam.
    body = mix(body, vec3f(0.10, 0.36, 0.37), 0.45 * s.aerated * s.aerated);
    body *= 0.30 + 0.70 * smoothstep(0.0, 0.45, sun.z);

    // Gusts widen the sun's glitter, slicks tighten it.
    let rough = clamp(smoothstep(0.2, 6.0, fp) + sea.wind.x * (s.gust - 0.5) * 0.9, 0.0, 1.0);
    let rl = max(dot(r, sun), 0.0);
    let spec = pow(rl, mix(110.0, 28.0, rough)) * 0.50 + pow(rl, 9.0) * 0.07;

    var col = mix(body, sky_r, f) + sun_col * spec;
    var alpha = mix(1.0 - exp(-d * 0.45), 1.0, f);
    alpha = mix(alpha, min(alpha, SEA_VEIL_ALPHA), veil);

    var foam_n = 0.6 * sea_vnoise(p * 1.3 + t * 0.15) + 0.4 * sea_vnoise(p * 4.1 - t * 0.22);
    foam_n = mix(foam_n, 0.5, smoothstep(0.5, 3.0, fp));
    // A lace on the waterline that comes and goes along the shore.
    let lace = (1.0 - smoothstep(0.0, 0.38, d)) * (0.45 + 0.75 * foam_n)
        * smoothstep(0.30, 0.70, sea_vnoise(p / 9.0 + t * 0.10));
    // Thin bands running up the beach.
    let run = sin(d * 2.2 + t * 0.9 + 5.0 * sea_vnoise(p / 25.0));
    let bands = smoothstep(0.80, 1.0, run) * (1.0 - smoothstep(0.25, 0.9, d)) * smoothstep(0.35, 0.65, foam_n);
    // Fresh foam is a solid patch on the breaking crest; as it ages it is
    // eroded against a web fixed on the water, into lace and streaks.
    let pw = p + 1.6 * (vec2f(sea_vnoise(p * 0.31), sea_vnoise(p * 0.31 + 17.0)) - 0.5);
    var web = 0.55 * (1.0 - abs(2.0 * sea_vnoise(pw * 0.55 + t * 0.03) - 1.0))
        + 0.30 * (1.0 - abs(2.0 * sea_vnoise(pw * 1.9 - t * 0.05) - 1.0))
        + 0.15 * (1.0 - abs(2.0 * sea_vnoise(pw * 6.1 + t * 0.07) - 1.0));
    web = mix(web, 0.62, smoothstep(0.6, 3.0, fp));
    let lip = smoothstep(0.0, 0.30, s.foam_age - (1.0 - web) * 0.95);
    // The shore's foams fade with the footprint: from a metre or two a
    // pixel the lace and the bands are below what a pixel shows, and
    // what showed instead — the lace and the bands laid texel by texel,
    // the depth being the texel's — was a row of white squares along the
    // beach.
    let shore_foam = (lace + bands) * (1.0 - smoothstep(1.0, 3.0, fp));
    let foam = clamp(shore_foam + lip, 0.0, 1.0);
    let foam_col = vec3f(0.80, 0.84, 0.86) * (0.82 + 0.18 * web) * (sun_col * max(sun.z, 0.0) * 0.9 + vec3f(0.30, 0.36, 0.44));
    col = mix(col, foam_col, foam);
    alpha = max(alpha, foam * 0.92);
    return vec4f(col, alpha);
}
