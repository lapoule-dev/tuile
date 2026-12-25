// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// A photograph's shading: how much of its own facing it takes, the most its
// light may gain on a slope facing the sun, how much of the shade's colour
// comes with it, and the least a reference ground is turned to the sun (the
// cosine: a low sun lights slopes, not the level).
const PHOTO_SHADE: f32 = 0.5;
const PHOTO_SHADE_MOST: f32 = 1.5;
const PHOTO_SHADE_TINT: f32 = 0.8;
const PHOTO_SUNLIT_TINT: f32 = 0.25;
const PHOTO_LIGHT_COLOUR: f32 = 0.5;
const PHOTO_REFERENCE_FACING: f32 = 0.5;

// Imagery that is the ground's own colour and no photograph
// (`GROUND_IS_ALBEDO`) takes all of its facing: its colour as given is what
// ground square to the sun shows, and everything else is darker by what of
// that light it has. How much of the light's own colour comes with it, in
// the shade and in the sun; and the share of that light the ground around
// sends back into the shade, times its colour: snow lights its shadows.
const ALBEDO_SHADE_TINT: f32 = 1.0;
// By day the eye sets its white by the sunlit snow, and sees the shade of it
// blue, whatever the hour gives the sky: that blue, of luminance 1, and the
// part of it a shade takes.
const ALBEDO_SHADE_BLUE: vec3f = vec3f(0.58, 1.04, 1.84);
const ALBEDO_SHADE_BY_DAY: f32 = 0.8;
const ALBEDO_SUN_TINT: f32 = 0.38;
const ALBEDO_HIGH_SUN_TINT: f32 = 0.06;
const ALBEDO_BOUNCE: f32 = 0.05;
// The part of the air's veil kept over ground within a few kilometres.
// In the shade the sky is no even light: brighter on the sun's side and
// overhead, it draws the relief there too. How much of that is shown, by day,
// and the least a face turned from it keeps.
const ALBEDO_PALE: f32 = 0.8;
const ALBEDO_SHADE_EVEN: f32 = 0.85;
const ALBEDO_SKY_SIDE: f32 = 0.9;
const ALBEDO_SKY_LEAST: f32 = 0.15;
const ALBEDO_NEAR_VEIL: f32 = 0.25;
// Square to the sun it is this much of white's level: snow keeps its relief.
const ALBEDO_LEVEL: f32 = 0.78;
// The part of it kept under a sun at the horizon, whose snow is not noon's.
const ALBEDO_LOW_SUN: f32 = 0.75;

// Minimal PBR-ish tile shader: base color texture × factor, lambert + ambient.

struct ViewUniform {
    view_proj: mat4x4f,
    // xyz = direction the light travels (normalized), w unused.
    sun_dir: vec4f,
    // x = ambient amount, yzw unused.
    params: vec4f,
    // Aerial perspective. Mirrors tuile_atmosphere::AerialPerspective field for
    // field; that crate owns the physics, this only spends it.
    // One nested struct rather than five flat fields, which is what the Rust
    // side has always had: `AerialPerspective` is a struct there too, and the
    // layout is unchanged — five `vec4f` at the same offsets.
    air: Air,
}
@group(0) @binding(0) var<uniform> view: ViewUniform;

// The sun's views of the frame (`tuile_core::sun_map::SunView`), the finest
// first: each the orthographic projection its map was drawn through, from
// the render origin, and what the map is — `shape`: x a texel of it on the
// ground, in metres; y the metres from its near plane to its far one; z how
// far from the origin its shadows reach, in metres. And for all of them,
// `shadow`: x how much of the sun a shadow takes, 0 for no shadows at all;
// y how many maps there are; z their side, in texels.
struct SunMapView {
    view_proj: mat4x4f,
    shape: vec4f,
}
struct SunMap {
    maps: array<SunMapView, /*SUN_MAPS*/>,
    shadow: vec4f,
}
@group(0) @binding(2) var<uniform> sun_map: SunMap;
@group(0) @binding(3) var shadow_map: texture_depth_2d_array;
@group(0) @binding(4) var shadow_samp: sampler_comparison;

// The one view the sun's pass is drawing, in that pass's own group: it
// cannot bind the maps it is drawing into.
@group(0) @binding(5) var<uniform> sun_pass: mat4x4f;

// The colours a host lays over the ground (`ground_paint.rs`): sheets of one
// piece of the map, read straight down.
struct GroundPaint {
    anchor: vec4f,
    // In `w`: the tangent of the anchor's latitude, and one over the globe's
    // radii there, along the meridian and across it.
    east: vec4f,
    north: vec4f,
    up: vec4f,
    // One over the sheets' width, over the latitude's cosine, and over their
    // height.
    map: vec4f,
    strength: vec4f,
}
@group(0) @binding(6) var<uniform> paint: GroundPaint;
@group(0) @binding(7) var paint_tex: texture_2d_array<f32>;

// How many rows of strips a tile carries for one state of its stitching, and
// how far into the tile a correction reaches: both set from the Rust side
// (`prepare::STITCH_ROWS`, `tuile_core::stitch::BAND`) when the module is
// built.
const STITCH_ROWS: u32 = /*STITCH_ROWS*/u;
const STITCH_BAND: f32 = /*STITCH_BAND*/;

struct TileUniform {
    model: mat4x4f,
    // x: how far the tile has slid from the strips it had to the strips it
    // has, 0 to 1; y: whether it has any at all.
    stitch: vec4f,
    // xyz: from the lattice point the model is placed against to the render
    // origin — the same for every tile, added after the model
    // (`tuile_core::stitch::placed`).
    fine: vec4f,
    // `prepare::Footprint::rows`: where a surface stands in the ground's
    // place — its centre in the tile's frame and 1 (0 for none), then the
    // direction and length of each half side.
    opening: array<vec4f, 3>,
    // `Stitch::packed`, twice: the strips the tile has now, then the ones it
    // had before its neighbourhood last changed.
    strips: array<vec4f, /*STITCH_ROWS_TWICE*/>,
}
@group(1) @binding(0) var<uniform> tile: TileUniform;

// Where a surface stands in the ground's place, the ground is cut: by the
// pixel, so that what is just outside is untouched however wide its triangles
// are.

// How far a vertex is along each side of the opening, metres, and the half
// length of each; below zero where there is none.
fn opening_at(position: vec3f) -> vec4f {
    if (tile.opening[0].w == 0.0) { return vec4f(0.0, 0.0, -1.0, -1.0); }
    let d = position - tile.opening[0].xyz;
    let a = tile.opening[1];
    let b = tile.opening[2];
    return vec4f(dot(d, a.xyz), dot(d, b.xyz), a.w, b.w);
}

// How far inside the opening, metres.
fn inside_opening(at: vec4f) -> f32 {
    return min(at.z - abs(at.x), at.w - abs(at.y));
}

fn cut_open(at: vec4f) -> bool {
    return inside_opening(at) > 0.0;
}

// Where a tile's vertex is once the tile is stitched to its neighbours.
//
// The rule is the engine's: `tuile_core::stitch::plan` decides, from the tiles
// actually drawn, how far each side of each tile is from the line it has to be
// on, and hands that over as strips — a few knots a side, linear between them.
// This adds them up for one vertex, by where it is in its tile: the whole
// correction on an edge, fading to nothing over the band inward.
// `Stitch::offset` is the same arithmetic on the CPU, operation for operation.
//
// Rows of one state, from `base`:
//   0      knots on the west, south, east and north sides
//   1      the row each side's knots begin at
//   2..5   the correction at the south-west, south-east, north-east and
//          north-west corners
//   6..9   whether the west, south, east and north sides are pinned (x):
//          a vertex on one is drawn where its mesh has it, which is the
//          point the tiles sharing it share, and takes no correction
//   10..   the knots: where along the side, then the correction
fn stitch_weight(across: f32) -> f32 {
    return clamp(1.0 - across / STITCH_BAND, 0.0, 1.0);
}

fn stitch_side(base: u32, side: u32, s: f32) -> vec3f {
    let count = u32(tile.strips[base][side]);
    if (count == 0u) { return vec3f(0.0); }
    let start = base + u32(tile.strips[base + 1u][side]);
    var low = 0u;
    var high = count;
    while (low < high) {
        let mid = (low + high) / 2u;
        if (tile.strips[start + mid].x <= s) { low = mid + 1u; } else { high = mid; }
    }
    if (low == 0u) { return tile.strips[start].yzw; }
    if (low == count) { return tile.strips[start + count - 1u].yzw; }
    let a = tile.strips[start + low - 1u];
    let b = tile.strips[start + low];
    let t = (s - a.x) / (b.x - a.x);
    return a.yzw + (b.yzw - a.yzw) * t;
}

fn stitch_offset(base: u32, uv: vec2f) -> vec3f {
    let u = uv.x;
    let north = 1.0 - uv.y;
    let w = vec4f(
        stitch_weight(u),
        stitch_weight(north),
        stitch_weight(1.0 - u),
        stitch_weight(1.0 - north),
    );
    if (all(w == vec4f(0.0))) { return vec3f(0.0); }
    return w.x * stitch_side(base, 0u, north)
        + w.y * stitch_side(base, 1u, u)
        + w.z * stitch_side(base, 2u, north)
        + w.w * stitch_side(base, 3u, u)
        - (w.x * w.y) * tile.strips[base + 2u].xyz
        - (w.y * w.z) * tile.strips[base + 3u].xyz
        - (w.z * w.w) * tile.strips[base + 4u].xyz
        - (w.w * w.x) * tile.strips[base + 5u].xyz;
}

// A vertex, in the tile's own frame: where its mesh has it, moved by the
// tile's strips — sliding, for the few frames after its neighbourhood
// changed, from where the strips it had put it.
// Whether a vertex is on a side the strips the tile has now say is pinned
// (`Stitch::is_pinned`).
fn stitch_pinned(uv: vec2f) -> bool {
    let north = 1.0 - uv.y;
    let across = vec4f(uv.x, north, 1.0 - uv.x, 1.0 - north);
    let pinned = vec4f(
        tile.strips[6u].x,
        tile.strips[7u].x,
        tile.strips[8u].x,
        tile.strips[9u].x,
    );
    return any((abs(across) < vec4f(1.0e-6)) & (pinned != vec4f(0.0)));
}

fn stitched(position: vec3f, uv: vec2f) -> vec3f {
    if (tile.stitch.y == 0.0 || stitch_pinned(uv)) { return position; }
    let now = stitch_offset(0u, uv);
    let slid = tile.stitch.x;
    if (slid >= 1.0) { return position + now; }
    return position + mix(stitch_offset(STITCH_ROWS, uv), now, slid);
}

struct MaterialUniform {
    base_color: vec4f,
    // x = 1 on the tile's first pass, 0 on every pass after it; y = 1 for a
    // material that declares `KHR_materials_unlit` (see `fs_main`).
    //
    // A tile with more layers than one draw can bind is drawn again rather than
    // coarsened — see `tuile_core::raster::MAX_IMAGERY_PASSES`. The later passes
    // are the same geometry with the next batch of layers, composed by alpha
    // blending, so they must start from *nothing* rather than from the base
    // colour: a fragment no layer of this pass covers has to leave the pass
    // beneath it showing, and starting from the base colour would paint over it
    // with untextured ground.
    // `pass` would be the name; WGSL reserves it.
    flags: vec4f,
    // The imagery levels the tile is told, for the three views that colour
    // tiles by them: x = the level its base layer wears (0 for none), y =
    // the level that layer asked for this step (0 for nothing), z = the
    // tile's own level, w = its role (0 itself, 1 held, 2 standing in) plus
    // four times the levels the terrain's level denied it.
    levels: vec4f,
    // Where the sea texture sits in the tile's uv square — `offset.xy`,
    // `scale.xy`: the uv transform the tile wears its sea's drape through,
    // the identity for a drape of its own (see `sea_uv`). `flags.z` is 1
    // where that texture was derived and carries its gain level
    // (`sea_bottom`).
    sea_place: vec4f,
}
@group(2) @binding(0) var<uniform> material: MaterialUniform;
@group(2) @binding(1) var base_tex: texture_2d<f32>;
@group(2) @binding(2) var base_samp: sampler;

// Imagery draped over the tile, blended on top of the base colour.
//
// A layer is two vec4, so that the whole set is one uniform array with the
// natural 16-byte stride:
//   [2i]     coverage:  u_min, v_min, u_max, v_max — in the TILE's uv space
//   [2i + 1] placement: translation.xy, scale.xy
// and `texture_uv = tile_uv * scale + translation`.
//
// The slot count is not written here. It comes from what the device reports it
// will bind — `tuile_core::raster::imagery_slots` turns that into a number — so
// this block and the sampling loop below are both generated by
// `renderer::ground_wgsl`, which substitutes the two markers.
//
// Writing it down was the older arrangement, and it needed a test that read the
// count back out of this file with a regex to check it still agreed with the
// core. A value with two homes always needs one of those.
//#IMAGERY_BINDINGS

struct VsIn {
    @location(0) position: vec3f,
    // The normal folded onto the octahedron (`unfolded_normal` from
    // `tuile_core::stitch::WGSL`, `prepare::Vertex`).
    @location(1) normal: vec2f,
    @location(2) uv: vec2f,
}

struct VsOut {
    @builtin(position) clip: vec4f,
    @location(0) normal: vec3f,
    @location(1) uv: vec2f,
    // Render space, not ECEF. Interpolating an ECEF position across a triangle
    // in f32 loses metres; render space keeps the magnitudes small enough that
    // it does not, which is the same reason the positions were rebased.
    @location(2) world: vec3f,
    // The vertex's height over the air's sphere, for the air: interpolated
    // across the triangle it is the ground the mesh means, where `world`
    // is the flat triangle's — a chord, kilometres under the ground inside
    // a coarse tile's facets. See `aerial_perspective`.
    @location(3) height: f32,
    // Where it is in the opening a surface leaves in the ground.
    @location(4) opening: vec4f,
    // Where the fragment is on the ground itself, modulo `GROUND_PERIOD_M`
    // on each ECEF axis: the same place whatever the render origin, for
    // what is drawn fixed to the ground (a steep face's grain).
    @location(5) fixed: vec3f,
}

// `prepare::GROUND_PERIOD_M`, and the lattice step it is counted in
// (`tuile_core::stitch::LATTICE`).
const GROUND_PERIOD_M: f32 = 4096.0;
const GROUND_LATTICE_M: f32 = 4.0;

/// The lattice point the tile's model is placed against, modulo
/// `GROUND_PERIOD_M` (`prepare::ground_anchor`, in the fine row's `w`).
fn ground_anchor() -> vec3f {
    let a = bitcast<u32>(tile.fine.w);
    return vec3f(f32(a & 1023u), f32((a >> 10u) & 1023u), f32((a >> 20u) & 1023u)) * GROUND_LATTICE_M;
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    // Placed against the lattice point, then the remainder to the render
    // origin: a point two tiles share is the same bits from both.
    let own = stitched(in.position, in.uv);
    out.opening = opening_at(own);
    let placed = (tile.model * vec4f(own, 1.0)).xyz;
    let world = vec4f(placed + tile.fine.xyz, 1.0);
    out.clip = view.view_proj * world;
    out.fixed = placed + ground_anchor();
    out.normal = (tile.model * vec4f(unfolded_normal(in.normal), 0.0)).xyz;
    out.uv = in.uv;
    out.world = world.xyz;
    // The ground's height, for the air: where the vertex is before a band
    // slides it — where its source put it, or on a pin, the finest tile's
    // vertex there. Two tiles sharing a pin have it at the same place: they
    // read the same ground.
    let ground = (tile.model * vec4f(in.position, 1.0)).xyz + tile.fine.xyz;
    if (atmosphere.shape.w != 0.0) {
        // Over the physical atmosphere's sphere: its centre from the eye,
        // and the eye from the origin.
        let centre = atmosphere.centre.xyz + atmosphere.eye.xyz;
        out.height = length(ground - centre) - atmosphere.centre.w;
    } else {
        out.height = length(ground - view.air.earth.xyz) - view.air.earth.w;
    }
    return out;
}

struct SunOut {
    @builtin(position) clip: vec4f,
    @location(0) opening: vec4f,
}

// The same vertex, through the sun's view: what the sun's map is drawn
// with. Stitched as the frame draws it, so that the shadow a tile casts is
// the tile's own edge. Depth is clamped at the near plane rather than
// clipped: ground between the sun and the map's near plane still casts.
@vertex
fn vs_sun(in: VsIn) -> SunOut {
    var out: SunOut;
    let own = stitched(in.position, in.uv);
    out.opening = opening_at(own);
    let world = vec4f((tile.model * vec4f(own, 1.0)).xyz + tile.fine.xyz, 1.0);
    out.clip = sun_pass * world;
    out.clip.z = max(out.clip.z, 0.0);
    return out;
}

@fragment
fn fs_sun(in: SunOut) {
    if (cut_open(in.opening)) { discard; }
}

// The sun's half width, as the tangent of the angle: a caster's shadow is
// soft over this share of its distance, each side of its edge.
const SUN_HALF_WIDTH: f32 = 0.00465;
// The widest softness read, in texels of a map: past it the samples would
// stand apart.
const PENUMBRA_MOST: f32 = 10.0;
// And the least: a texel's own square is not seen in the edge.
const PENUMBRA_LEAST: f32 = 1.25;
// How far from the edge of a map it hands over to the next, a share of its
// side.
const SUN_MAP_HANDOVER: f32 = 0.04;
const SUN_TAPS: u32 = 16u;

// The `i`th of `n` places spread evenly over a unit disk: a golden angle
// from one to the next.
fn sun_tap(i: u32, n: u32) -> vec2f {
    let r = sqrt((f32(i) + 0.5) / f32(n));
    let a = f32(i) * 2.399963;
    return r * vec2f(cos(a), sin(a));
}

/*SUN_BLOCKER*/

// How much of the sun reaches a point through map `i`, whose place on it is
// `uv` and depth `z`, `n_uvz` how these move for a metre along its normal.
//
// The edge is as soft as the sun is wide at the distance of what casts it:
// crisp at the foot of a wall, metres across at the end of a summit's
// shadow. The point is moved off its surface by as much as the samples
// spread, so that ground does not shade itself across them.
fn sunlit_by(i: u32, uv: vec2f, z: f32, n_uvz: vec3f) -> f32 {
    let shape = sun_map.maps[i].shape;
    let texel = 1.0 / sun_map.shadow.z;
    let near = uv + n_uvz.xy * (2.0 * shape.x);
    let near_z = z + n_uvz.z * (2.0 * shape.x);
    let soft = clamp(sun_blocker(i, near, near_z, shape) * SUN_HALF_WIDTH / shape.x, PENUMBRA_LEAST, PENUMBRA_MOST);
    let off = (1.0 + soft) * shape.x;
    let at = uv + n_uvz.xy * off;
    let at_z = z + n_uvz.z * off;
    var lit = 0.0;
    for (var k = 0u; k < SUN_TAPS; k++) {
        lit += textureSampleCompareLevel(shadow_map, shadow_samp, at + sun_tap(k, SUN_TAPS) * soft * texel, i, at_z);
    }
    return lit / f32(SUN_TAPS);
}

// Where `p`, from the render origin, falls on map `i`: its place (xy) and its
// depth (z).
fn sun_map_place(p: vec3f, i: u32) -> vec3f {
    let at = sun_map.maps[i].view_proj * vec4f(p, 1.0);
    return vec3f(vec2f(at.x, -at.y) * 0.5 + 0.5, at.z);
}

fn sun_map_holds(at: vec3f) -> bool {
    return all(at.xy > vec2f(0.0)) && all(at.xy < vec2f(1.0)) && at.z > 0.0 && at.z < 1.0;
}

// How much of the sun reaches `p` (from the render origin, its normal `n`):
// 1 where nothing in the sun's maps is nearer the sun. Read from the finest
// map that holds it, handing over to the next towards its edge. What no map
// holds is lit: beyond them nothing is known to stand before the sun, and
// unknown is never dark.
fn sunlit(p: vec3f, n: vec3f) -> f32 {
    var lit = 0.0;
    var left = 1.0;
    let count = u32(sun_map.shadow.y);
    for (var i = 0u; i < count; i++) {
        let at = sun_map_place(p, i);
        if (!sun_map_holds(at)) { continue; }
        let view = sun_map.maps[i].view_proj;
        let along = (view * vec4f(n, 0.0)).xyz * vec3f(0.5, -0.5, 1.0);
        let inside = min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y));
        var share = smoothstep(0.0, SUN_MAP_HANDOVER, inside);
        // Towards where they stop, shadows fade: no line across the ground
        // where the last map ends.
        if (i + 1u == count) {
            let reach = sun_map.maps[i].shape.z;
            share *= 1.0 - smoothstep(0.8 * reach, reach, length(p));
        }
        if (share <= 0.0) { continue; }
        lit += left * share * sunlit_by(i, at.xy, at.z, along);
        left *= 1.0 - share;
        if (left < 0.004) { break; }
    }
    return lit + left;
}

// One imagery slot laid over what is there (`blend_layer`).
fn layer(dst: vec4f, tex: texture_2d<f32>, uv: vec2f, slot: u32, bias: f32) -> vec4f {
    return blend_layer(
        dst,
        tex,
        base_samp,
        uv,
        imagery.layers[2u * slot],
        imagery.layers[2u * slot + 1u],
        // The slot's crossfade weight: 1 but for a drape fading in over
        // the one it replaces (`tuile_core::raster::opacity_table`).
        imagery.fade[slot / 4u][slot % 4u],
        bias,
    );
}

// A face steeper than this many degrees from level is read blurred...
const STEEP_FROM: f32 = 0.6;
// ...wholly from this one: the cosines of 53° and 70°.
const STEEP_AT: f32 = 0.34;
// The ground, metres, one reading of the imagery covers on a wholly steep
// face: an aerial photograph saw a cliff edge on, its few pixels stretched
// down the face into streaks; read this wide they are a tone. A length on
// the ground and not a number of mip levels: near the face, where a pixel is
// a fraction of a texel, a few levels coarser are still the texel itself.
const STEEP_BLUR_M: f32 = 5.0;
// Imagery that is the ground's own colour (`GROUND_IS_ALBEDO`) was made from
// the relief and holds a cliff's detail: read nearly as it is, and given
// less of a grain than a photograph's wash needs.
const STEEP_BLUR_ALBEDO_M: f32 = 0.4;
const STEEP_GRAIN_ALBEDO: f32 = 0.45;
// What a steep face is given back, for rock is no smooth wash: a relief of
// its own, fixed to the ground, that its light then falls on — the slope of
// each of its grains — and a tone, a fraction of its brightness each way.
const STEEP_RELIEF: f32 = 0.5;
const STEEP_TONE: f32 = 0.35;
// The grains, metres. They divide `GROUND_PERIOD_M`, so the relief is
// seamless where the ground's place wraps.
const STEEP_GRAINS: vec4f = vec4f(16.0, 4.0, 2.0, 1.0);

/// How steep a face is, 0 (up to 53°) to 1 (70° and steeper), from its
/// normal and the local vertical.
fn steepness(n: vec3f, up: vec3f) -> f32 {
    return smoothstep(STEEP_FROM, STEEP_AT, abs(dot(n, up)));
}

/// 0..1 for an integer cell, wrapped on `cells` a side.
fn grain_hash(cell: vec3f, cells: f32) -> f32 {
    let w = cell - cells * floor(cell / cells);
    let h = vec3u(w) * vec3u(1597334677u, 3812015801u, 2798796415u);
    var n = h.x ^ h.y ^ h.z;
    n = (n ^ (n >> 15u)) * 2246822519u;
    n = n ^ (n >> 13u);
    return f32(n) / 4294967295.0;
}

/// Value noise at a ground place `p` (`VsOut::fixed`), in cells of `size`
/// metres, seamless over `GROUND_PERIOD_M`: its slope along each axis, a
/// cell, and in `w` its value in -1..1.
fn grain_at(p: vec3f, size: f32) -> vec4f {
    let cells = GROUND_PERIOD_M / size;
    let c = p / size;
    let i = floor(c);
    let f = c - i;
    let u = f * f * (3.0 - 2.0 * f);
    let du = 6.0 * f * (1.0 - f);
    let a = grain_hash(i, cells);
    let b = grain_hash(i + vec3f(1.0, 0.0, 0.0), cells);
    let d = grain_hash(i + vec3f(0.0, 1.0, 0.0), cells);
    let e = grain_hash(i + vec3f(1.0, 1.0, 0.0), cells);
    let g = grain_hash(i + vec3f(0.0, 0.0, 1.0), cells);
    let h = grain_hash(i + vec3f(1.0, 0.0, 1.0), cells);
    let k = grain_hash(i + vec3f(0.0, 1.0, 1.0), cells);
    let l = grain_hash(i + vec3f(1.0, 1.0, 1.0), cells);
    let low = vec2f(mix(mix(a, b, u.x), mix(d, e, u.x), u.y), mix(mix(g, h, u.x), mix(k, l, u.x), u.y));
    let along_x = mix(mix(b - a, e - d, u.y), mix(h - g, l - k, u.y), u.z);
    let along_y = mix(mix(d - a, e - b, u.x), mix(k - g, l - h, u.x), u.z);
    return vec4f(2.0 * du * vec3f(along_x, along_y, low.y - low.x), mix(low.x, low.y, u.z) * 2.0 - 1.0);
}

/// A steep face's grains at `p`, all of them, seen by a pixel `fp` metres
/// wide: a grain the pixel is as wide as is left out before it shimmers.
fn grain(p: vec3f, fp: f32) -> vec4f {
    var all = vec4f(0.0);
    for (var i = 0; i < 4; i++) {
        let size = STEEP_GRAINS[i];
        // Folded at zero: blocks between sharp creases, as rock breaks, and
        // not the round bumps of the noise itself. A third is its mean.
        let g = grain_at(p, size);
        let folded = vec4f(g.xyz * sign(g.w), 2.0 * (abs(g.w) - 0.33));
        all += folded * (1.0 - smoothstep(0.2, 0.6, fp / size));
    }
    return all * 0.5;
}

// The mip bias the imagery is read with here: coarser under the water
// (`sea_bed_bias`), where the tile wears a sea derived and the frame
// states a sea; the imagery as it is everywhere else. `fp` the metres a
// pixel covers on the ground.
fn sea_bed_bias_at(uv: vec2f, fp: f32) -> f32 {
    if (material.flags.z < 0.5 || sea.anchor.w == 0.0) { return 0.0; }
    let at = sea_uv(uv);
    let a = textureSampleLevel(sea_tex, base_samp, at, 0.0).a;
    let beach = textureSampleLevel(sea_tex, base_samp, at, 1.0).a;
    return sea_bed_bias(a, beach, fp);
}

/// Diagnostic views, selected by `view.params.y`. Zero is the real picture.
///
/// They exist because "there is black on the globe" is not a diagnosis: a black
/// pixel can be ground that was never drawn, ground drawn with no imagery, ground
/// drawn with imagery that is itself black, or ground correctly drawn and then
/// unlit because the sun is behind the planet. Those four have four different
/// fixes and one appearance. Each mode below removes exactly one of the four
/// from the picture, so a single keypress splits the possibilities in half.
const DIAGNOSTIC_OFF: f32 = 0.0;
const DIAGNOSTIC_UNLIT: f32 = 1.0;
const DIAGNOSTIC_COVERAGE: f32 = 2.0;
const DIAGNOSTIC_GEOMETRY: f32 = 3.0;
// The two views after those answer a different question — not "why is
// this black" but "why is this soft": they colour each tile by the imagery
// level it wears (`material.levels`), so a coarse patch is read as a
// number rather than guessed from the blur.
//
// Levels: one hue a level round a wheel of eight — red at a multiple of
// eight (8, 16), then orange, yellow, green, cyan, blue, violet, magenta
// (15) — dark grey wearing nothing. Two tiles a level apart are a step
// round the wheel; the top of a tilted view, farther, is expected a step
// or two behind the foreground.
const DIAGNOSTIC_LEVELS: f32 = 4.0;
// Lag: each tile's imagery against what it asked for this step. Green at
// the level asked; yellow one level under it, orange two, red three or
// more; blue finer than asked; grey asking or wearing nothing. Red is a
// tile wearing an ancestor's picture while its own loads — the stand-in
// that smears — and a lag that stays once the loads land is the budget
// asking for less than the eye needs.
const DIAGNOSTIC_LAG: f32 = 5.0;
// Cap: each tile by the levels its terrain's level denies its imagery —
// the screen asks finer than the tile's terrain level plus the imagery cap
// allows, so the tile wears what it asked for (green in the lag view) and
// is soft all the same. Green none, yellow one level denied, orange two,
// red three or more; grey wearing nothing. A band of it across the far top
// of a tilted view is the cap, not the loads.
const DIAGNOSTIC_CAP: f32 = 6.0;

// The level view's hue for `level`.
fn level_hue(level: f32) -> vec3f {
    let step = i32(round(level)) % 8;
    switch step {
        case 0: { return vec3f(0.95, 0.15, 0.15); }
        case 1: { return vec3f(1.0, 0.55, 0.1); }
        case 2: { return vec3f(0.95, 0.9, 0.1); }
        case 3: { return vec3f(0.2, 0.8, 0.2); }
        case 4: { return vec3f(0.1, 0.85, 0.9); }
        case 5: { return vec3f(0.2, 0.35, 1.0); }
        case 6: { return vec3f(0.6, 0.25, 0.95); }
        default: { return vec3f(0.95, 0.3, 0.8); }
    }
}

// The lag view's colour for a tile wearing `worn` that asked for `asked`.
fn lag_colour(worn: f32, asked: f32) -> vec3f {
    if (worn < 0.5 || asked < 0.5) { return vec3f(0.35); }
    let under = asked - worn;
    if (under < -0.5) { return vec3f(0.2, 0.4, 1.0); }
    if (under < 0.5) { return vec3f(0.15, 0.75, 0.2); }
    if (under < 1.5) { return vec3f(0.95, 0.9, 0.1); }
    if (under < 2.5) { return vec3f(1.0, 0.5, 0.05); }
    return vec3f(0.95, 0.1, 0.1);
}

// The cap view's colour for a tile wearing `worn` denied `capped` levels.
fn cap_colour(worn: f32, capped: f32) -> vec3f {
    if (worn < 0.5) { return vec3f(0.35); }
    return lag_colour(1.0, 1.0 + capped);
}

// What the level views draw over a tile's colour: the relief, faintly,
// so the ground stays readable; a dark edge round the tile, so tiles can
// be counted; hatching on a mesh drawn in another's place (held, or
// standing in). The edge is a pixel and a half wide at every distance,
// measured along each axis of the tile's uv (`d` its change across a
// pixel) as `outlined` measures it: one axis's change sets the width of
// that axis's sides only — taken for both, a tile seen at a grazing angle
// had bands many pixels wide on the sides running into the view — and a
// skirt, whose uv along its side does not change, has no edge there and
// is not painted dark all the way down.
fn tile_marks(colour: vec3f, uv: vec2f, role: f32, lambert: f32, d: vec2f) -> vec3f {
    var c = colour * (0.65 + 0.35 * lambert);
    var px = 1e9;
    if (d.x > 0.0) { px = min(px, min(uv.x, 1.0 - uv.x) / d.x); }
    if (d.y > 0.0) { px = min(px, min(uv.y, 1.0 - uv.y) / d.y); }
    if (px < 1.5) { c *= 0.3; }
    if (role > 0.5 && fract((uv.x + uv.y) * 6.0) < 0.5) { c *= 0.6; }
    return c;
}

// The tiles' outlines over the real picture, imagery and all
// (`view.params.z`, the viewer's `tuile://view?labels=on`): a dark line a
// pixel wide on the tile's edge and a light one inside it, so an edge reads
// on snow and on sea alike, and the picture between the edges is untouched.
//
// Measured in pixels along each axis of the tile's uv (`d` its change
// across a pixel), so the line is a pixel wide however the tile is turned.
// An axis whose uv does not change across the pixel has no edge there: a
// skirt hanging from the tile's edge carries that edge's uv all the way
// down, and outlining it would paint the whole wall.
fn outlined(colour: vec3f, uv: vec2f, d: vec2f) -> vec3f {
    var px = 1e9;
    if (d.x > 0.0) { px = min(px, min(uv.x, 1.0 - uv.x) / d.x); }
    if (d.y > 0.0) { px = min(px, min(uv.y, 1.0 - uv.y) / d.y); }
    // Dark, never black: black on the globe is ground missing, to the eye
    // and to every scan of a picture (`tuile_tape::scan::BLACK`).
    if (px < 1.0) { return vec3f(0.03); }
    if (px < 2.0) { return vec3f(0.85); }
    return colour;
}

// The sea texture as it is: grey where the tile is land, cyan to blue by
// depth where it says water, red where that water has no colour of the
// imagery. The instrument for a mask the wrong way up, or a derivation
// that saw no imagery.
const DIAGNOSTIC_SEA: f32 = 7.0;

// The sun's map as the ground reads it: how much of the sun reaches the
// fragment, black none to white all; red where the fragment falls outside
// the map, blue where the frame has no map. Faces turned from the sun,
// which the map never darkens further, are tinted. The instrument for a
// shadow that is not there, or one that should not be.
const DIAGNOSTIC_SHADOW: f32 = 8.0;

// The sea where the tile's sea texture says the ground is water: its
// surface drawn in the imagery's place, by `tuile_sea`'s one
// implementation, and no more than the imagery where the texture says
// land. `albedo` is the imagery the sea is over; `eye` the eye and `sun`
// the direction towards the sun, both in render space; `fp` the footprint
// a pixel covers, metres. Returns the sea's colour and its share of the
// pixel — 0 wherever there is no sea to draw.
// The tile's uv in its sea texture: the texture is the drape's, and a
// tile wearing an ancestor's drape wears its sea cut the same way.
fn sea_uv(uv: vec2f) -> vec2f {
    return uv * material.sea_place.zw + material.sea_place.xy;
}

// The imagery under the water as the sea shows it through: read by the
// gain the derivation kept in the sea texture's second level, so that the
// tone of a lagoon's bed meets the neighbouring tiles' along the edges
// where the imagery's acquisitions do not. The imagery as it is where
// there is no sea over it, or no derived texture to say.
fn sea_bottom(uv: vec2f, albedo: vec3f, share: f32) -> vec3f {
    if (material.flags.z < 0.5 || sea.anchor.w == 0.0 || share <= 0.0) { return albedo; }
    let gain = textureSampleLevel(sea_tex, base_samp, sea_uv(uv), 1.0);
    return albedo * mix(vec3f(1.0), sea_gain_of(gain), share);
}

// The pixel's share on the water side of the waterline (`sea_shore_share`):
// the sea texture's alpha here and a pixel across and down, `uv_d` the
// pixel's width in the mesh's uv.
fn sea_shore_at(uv: vec2f, uv_d: vec2f, albedo: vec3f, pictured: bool, fp: f32) -> f32 {
    if (material.flags.z < 0.5 || sea.anchor.w == 0.0) { return 0.0; }
    let at = sea_uv(uv);
    let a = textureSampleLevel(sea_tex, base_samp, at, 0.0).a;
    let d = material.sea_place.zw * uv_d;
    let ax = textureSampleLevel(sea_tex, base_samp, at + vec2f(d.x, 0.0), 0.0).a;
    let ay = textureSampleLevel(sea_tex, base_samp, at + vec2f(0.0, d.y), 0.0).a;
    let share = sea_shore_share(a, max(abs(ax - a), abs(ay - a)));
    // About the texture's waterline, the pixel's own (`sea_pixel_share`).
    let beach = textureSampleLevel(sea_tex, base_samp, at, 1.0).a;
    return sea_pixel_share(share, a, beach, albedo, select(0.0, 1.0, pictured), fp);
}

fn sea_here(uv: vec2f, world: vec3f, albedo: vec3f, pictured: bool, share: f32, eye: vec3f, sun: vec3f, fp: f32) -> vec4f {
    //#SEA_HERE
    if (sea.anchor.w == 0.0 || share <= 0.0) { return vec4f(0.0); }
    let texel = textureSampleLevel(sea_tex, base_samp, sea_uv(uv), 0.0);
    let here = sea_local_of(texel, albedo, pictured);
    // The beach, from the second level's alpha (`sea_bottom` reads its
    // colour): 1 at the waterline, 0 past the beach.
    let beach = textureSampleLevel(sea_tex, base_samp, sea_uv(uv), 1.0).a;
    let depth = sea_pixel_depth(here.depth, beach, fp);
    let p = sea_enu(world - sea.anchor.xyz);
    let surface = sea_surface(p, depth, fp);
    let v = sea_to_enu(normalize(eye - world));
    let s = sea_to_enu(normalize(sun));
    let sun_col = sea_sun_colour(s.z);
    let reflection = sea_reflection(surface, v);
    let sky_r = sea_flat_sky(reflection.xyz, s, sun_col);
    // The water colour here: the texture's, or the picture's under the
    // fragment (`sea_local_of`).
    let local = here.colour;
    let has_local = here.has;
    let out = sea_compose(p, depth, fp, surface, local, has_local, albedo, select(0.0, 1.0, pictured), v, s, sun_col, sky_r, reflection.w, reflection.xyz, beach);
    return vec4f(out.rgb, out.a * share);
}

// Ground, or a thing on it, of the colour `base` as a reflectance: its own
// facing's light over that of ground square to the sun (`ALBEDO_*`), shown
// as bright as a photograph of the place is under the same sky, so that the
// two sit side by side.
fn reflectance_seen(
    base: vec3f, ground: vec3f, facing: vec3f, ambient: vec3f, sun_share: f32, air: AirSeen,
) -> vec3f {
    let luma = vec3f(0.2126, 0.7152, 0.0722);
    let lights = lights_at(ground);
    let up = normalize(ground - atmosphere.centre.xyz);
    let toward = max(max(dot(up, atmosphere.sun.xyz), 0.0), PHOTO_REFERENCE_FACING);
    let facing_sun = max(dot(facing, atmosphere.sun.xyz), 0.0) * sun_share;
    let sky_level = ground_light_of(lights, up, ambient, 0.0);
    let own = ground_light_of(lights, facing, ambient, 0.0) + lights.sun * facing_sun;
    let beams = lights.sun * toward;
    let level = dot(sky_level + beams, luma);
    let share = dot(own, luma) / max(dot(sky_level + lights.sun, luma), 1e-30);
    // Its own light's colour, and none of the reference's.
    let own_colour = own / max(dot(own, luma), 1e-30);
    let height = dot(up, atmosphere.sun.xyz);
    // From the dusk to the dawn too, until the night is deep.
    let day = mix(0.5, 1.0, smoothstep(-0.3, -0.12, height));
    // The part of its light that is the sun's: a slope the sun grazes is lit
    // by it, and no shade.
    let sunny = smoothstep(0.0, 0.4, dot(lights.sun * facing_sun, luma) / max(dot(own, luma), 1e-30));
    let shade = mix(vec3f(1.0), mix(own_colour, ALBEDO_SHADE_BLUE, ALBEDO_SHADE_BY_DAY * day), ALBEDO_SHADE_TINT);
    let hue = mix(shade, mix(vec3f(1.0), own_colour, mix(ALBEDO_SUN_TINT, ALBEDO_HIGH_SUN_TINT, smoothstep(0.03, 0.22, height))), sunny);
    // Over that of level ground, so that a snowfield in the shade is as it was.
    let side = normalize(atmosphere.sun.xyz - up * height + up * 0.8);
    let open = clamp((dot(facing, side) + 0.3) / (dot(up, side) + 0.3), ALBEDO_SKY_LEAST, 1.5);
    let relief = mix(1.0, open, ALBEDO_SKY_SIDE * day * (1.0 - sunny));
    let shown = relief * ALBEDO_LEVEL * mix(ALBEDO_LOW_SUN, 1.0, smoothstep(0.0, 0.3, height)) * share * hue
        + base * hue * (ALBEDO_BOUNCE * (1.0 - facing_sun));
    // How bright, from the photograph's own rule; its colour, warm with the
    // sun's in the shade too, is the hue's to say here.
    let baked = baked_light(base, vec3f(level), beams);
    // That rule's contrast is a sunlit picture's: in the shade it takes dark
    // rock to black, its detail with it. There rock is under the snow beside
    // it by what it reflects, and no more. By a low sun and at night
    // the contrast is all there is to tell one from the other.
    let pale = vec3f(ALBEDO_PALE);
    let even = dot(base, luma) / ALBEDO_PALE * dot(baked_light(pale, vec3f(level), beams), luma);
    let shown_luma = mix(dot(baked, luma), even, ALBEDO_SHADE_EVEN * (1.0 - sunny) * smoothstep(-0.05, 0.25, height));
    let lit = base * (shown_luma / max(dot(base, luma), 1e-6));
    // Towards a low sun a kilometre of air is a warm veil that turns the blue
    // of a shade to grey: near ground is seen through clearer, bluer air.
    let hazed = veil_graded(air.veil);
    let clear = ALBEDO_NEAR_VEIL * dot(hazed, luma) * ALBEDO_SHADE_BLUE;
    let veil = mix(clear, hazed, smoothstep(2500.0, 15000.0, length(ground)));
    return through_the_air(
        lit * shown,
        // The night's least light is the night's: by day it lifted every rock
        // in the shade to one flat tone, its relief and its strata under it.
        base * (1.0 - smoothstep(-0.12, 0.0, height)), lights, up, ambient,
        veil, air.through,
    );
}

// Where on the sheets the place drawn at `world` is: its longitude and
// Mercator latitude from the anchor's, to the second order in the distance.
fn paint_place(world: vec3f) -> vec2f {
    let d = world - paint.anchor.xyz;
    let z = dot(d, paint.up.xyz);
    var at = vec2f(dot(d, paint.east.xyz), dot(d, paint.north.xyz));
    // A summit stands farther from its neighbour than their feet do.
    at /= 1.0 + (z + dot(at, at) * 0.5 * paint.up.w) * paint.up.w;
    let lon = at.x * paint.up.w * paint.map.y * (1.0 + at.y * paint.east.w * paint.north.w);
    let lat = at.y * paint.north.w - 0.5 * at.x * at.x * paint.east.w * paint.up.w * paint.north.w;
    let m = lat * paint.map.y * (1.0 + 0.5 * lat * paint.east.w);
    return vec2f(0.5 + lon * paint.map.x, 0.5 - m * paint.map.z);
}

// `colour` under the sheets: each over the ones before it, by its own cover
// and its strength, gone in the last hundredth before the sheets' edge.
fn painted(colour: vec3f, uv: vec2f, uv_dx: vec2f, uv_dy: vec2f) -> vec3f {
    let within = smoothstep(vec2f(0.0), vec2f(0.01), min(uv, 1.0 - uv));
    let share = within.x * within.y;
    if (share <= 0.0) { return colour; }
    var c = colour;
    for (var i = 0; i < 4; i++) {
        let strength = paint.strength[i] * share;
        if (strength > 0.0) {
            let p = textureSampleGrad(paint_tex, base_samp, uv, i, uv_dx, uv_dy);
            c = c * (1.0 - p.a * strength) + p.rgb * strength;
        }
    }
    return c;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4f {
    if (cut_open(in.opening)) { discard; }
    let first = material.flags.x;
    var albedo = textureSample(base_tex, base_samp, in.uv) * material.base_color;
    // Content that owns its texturing has no layers, and terrain has no base
    // colour texture — the two never both contribute, but nothing here needs to
    // know which case it is in.
    // `w` carries the covering-layer count, not opacity — see `blend_layer`.
    var ground = vec4f(albedo.rgb * first, 0.0);
    // The footprint of the pixel on the ground, metres: taken here, in
    // uniform control flow, for the sea bed's reading and the sea's own.
    let fp = max(length(dpdx(in.world)), length(dpdy(in.world)));
    // A steep face reads the imagery blurred and takes a grain instead
    // (`STEEP_*`). A scene that is no planet has no vertical.
    var earth = view.air.earth;
    if (atmosphere.shape.w != 0.0) {
        earth = vec4f(atmosphere.centre.xyz + atmosphere.eye.xyz, atmosphere.centre.w);
    }
    var steep = 0.0;
    var blur = 0.0;
    let across = dpdx(in.world);
    let down = dpdy(in.world);
    var rock = vec4f(0.0);
    if (earth.w > 0.0 && (u32(view.params.w) & 1u) != 0u) {
        let up = normalize(in.world - earth.xyz);
        steep = steepness(normalize(in.normal), up);
        // What one reading covers without the blur: the narrow side of the
        // pixel laid on the imagery, which is level — an anisotropic sampler
        // reads as finely as that side, and on a cliff it is a sliver.
        let a = across - up * dot(across, up);
        let b = down - up * dot(down, up);
        let wide = max(max(length(a), length(b)), 1e-4);
        let narrow = max(length(cross(a, b)) / wide, wide / 16.0);
        let read = select(STEEP_BLUR_M, STEEP_BLUR_ALBEDO_M, (u32(view.params.w) & 2u) != 0u);
        blur = steep * max(log2(read / narrow), 0.0);
    }
    let under = sea_bed_bias_at(in.uv, fp) + blur;
    //#IMAGERY_SAMPLES
    if (steep > 0.0 && ground.w > 0.0 && material.flags.y < 0.5) {
        // Snow and ice lie smoother than the rock they cover.
        let bright = dot(ground.rgb / ground.w, vec3f(0.2126, 0.7152, 0.0722));
        rock = grain(in.fixed, fp) * steep * mix(1.0, 0.5, smoothstep(0.4, 0.75, bright))
            * select(1.0, STEEP_GRAIN_ALBEDO, (u32(view.params.w) & 2u) != 0u);
        ground = vec4f(ground.rgb * (1.0 + STEEP_TONE * rock.w), ground.w);
    }
    let layers = ground.w;
    // On the first pass the surface is opaque, whatever its layers did — the
    // base colour is behind them and there is nothing underneath to reveal. On a
    // later pass only the fragments this batch actually covered may be written,
    // so the alpha *is* the coverage, and the blend leaves everything else to
    // the pass before.
    //
    // This composes exactly rather than approximately: lighting is a multiply
    // and the air is a `mix`, both linear in the colour, so alpha-blending the
    // lit and hazed results of two passes gives the same answer as lighting and
    // hazing the blended colour once.
    let opacity = max(first * albedo.a, saturate(layers));
    // A later pass mixed its layers over nothing, so its colour is weighted
    // by what of them covered the fragment: where that is a part — a drape
    // fading in, alone in its pass — the colour is the layer's own once
    // divided by it, and the blend over the pass beneath takes the part as
    // its alpha. A whole layer, or the first pass, divides by one: the
    // colour as it was, bit for bit.
    let part = first < 0.5 && layers > 0.0 && layers < 1.0;
    albedo = vec4f(ground.rgb / select(1.0, layers, part), opacity);
    // Under the light, as a colour the ground itself has.
    let paint_uv = paint_place(in.world);
    let paint_dx = dpdx(paint_uv);
    let paint_dy = dpdy(paint_uv);
    if (dot(paint.strength, vec4f(1.0)) > 0.0) {
        albedo = vec4f(painted(albedo.rgb, paint_uv, paint_dx, paint_dy), albedo.a);
    }

    var n = normalize(in.normal);
    // `KHR_materials_unlit`: the colour already carries its light — a
    // photograph of the place, its slopes lit and shaded by the day it was
    // taken — and the facets of the mesh are not to shade it again. It is lit
    // as the ground is, by the sky over the place: the normal is the local
    // vertical, so the day and the night, the sun's height and the air still
    // reach it, and nothing of its own triangulation does — two tiles side by
    // side, each with the normals its own triangles give, would otherwise be
    // shaded apart along their common edge.
    if (material.flags.y > 0.5) {
        var centre = view.air.earth.xyz;
        if (atmosphere.shape.w != 0.0) {
            centre = atmosphere.centre.xyz + atmosphere.eye.xyz;
        }
        n = normalize(in.world - centre);
    }
    // The rock's own relief takes the light; the shadows stay the ground's.
    let drawn = n;
    if (steep > 0.0) {
        n = normalize(n - STEEP_RELIEF * (rock.xyz - n * dot(rock.xyz, n)));
    }
    var lambert = max(dot(n, -view.sun_dir.xyz), 0.0);
    // What the sun's map takes from the sun, where the frame has shadows:
    // nothing is read, and nothing changes, without them.
    var sun_share = 1.0;
    if (sun_map.shadow.x > 0.0 && lambert > 0.0) {
        sun_share = 1.0 - sun_map.shadow.x * (1.0 - sunlit(in.world, drawn));
        lambert *= sun_share;
    }
    let ambient = view.params.x;
    let lit = albedo.rgb * (ambient + (1.0 - ambient) * lambert);

    let mode = view.params.y;
    // The uv a pixel spans: taken here, in uniform control flow, for the
    // level views' tile edges.
    let uv_d = fwidth(in.uv);
    // The waterline's feather, for the sea and the bed under it.
    let share = sea_shore_at(in.uv, uv_d, albedo.rgb, layers > 0.0, fp);
    // The role and the capped levels share the last lane.
    let role = material.levels.w % 4.0;
    let capped = floor(material.levels.w / 4.0);
    if (mode == DIAGNOSTIC_LEVELS) {
        var c = vec3f(0.25);
        if (material.levels.x > 0.5) { c = level_hue(material.levels.x); }
        return vec4f(tile_marks(c, in.uv, role, lambert, uv_d), first);
    }
    if (mode == DIAGNOSTIC_LAG) {
        let c = lag_colour(material.levels.x, material.levels.y);
        return vec4f(tile_marks(c, in.uv, role, lambert, uv_d), first);
    }
    if (mode == DIAGNOSTIC_CAP) {
        let c = cap_colour(material.levels.x, capped);
        return vec4f(tile_marks(c, in.uv, role, lambert, uv_d), first);
    }
    if (mode == DIAGNOSTIC_SEA) {
        let texel = textureSampleLevel(sea_tex, base_samp, sea_uv(in.uv), 0.0);
        // Land, grey; darker where the tile came with no mask at all.
        if (!sea_is_water(texel.a)) { return vec4f(select(vec3f(0.3), vec3f(0.1), texel.r > 0.5), first); }
        let uncoloured = 1.0 - step(1.0 / 255.0, max(texel.r, max(texel.g, texel.b)));
        return vec4f(uncoloured, 0.3 + 0.7 * (1.0 - texel.a), 1.0, 1.0);
    }
    // Geometry: a flat lit surface, imagery and air removed. Anything visible
    // here IS a mesh. Black here means nothing was drawn at all, which is a
    // traversal or upload fault and never a texture one.
    if (mode == DIAGNOSTIC_GEOMETRY) {
        // Alpha 0 on a later pass: the geometry view asks whether a mesh was
        // drawn, and a second pass over the same mesh has nothing to add. Left
        // opaque it would blend a flat grey over the answer.
        return vec4f(vec3f(0.15 + 0.85 * lambert), first);
    }
    // Coverage: magenta where no layer reached this fragment, green where
    // exactly one did, blue where several overlap. Answers "is a texture
    // missing *here*" per pixel rather than per tile.
    if (mode == DIAGNOSTIC_COVERAGE) {
        // Magenta only on the first pass. A later pass covers a fraction of the
        // tile by construction, and painting its uncovered fragments magenta
        // would report missing imagery over ground the first pass drew.
        if (layers < 0.5) { return vec4f(1.0, 0.0, 1.0, first); }
        if (layers < 1.5) { return vec4f(0.0, 0.8, 0.2, 1.0); }
        return vec4f(0.1, 0.4, 1.0, 1.0);
    }
    // The outlines, over the picture as it is drawn below — after its light
    // and its air, so the line is the same line at every distance.
    let outlines = view.params.z > 0.5;
    if (mode == DIAGNOSTIC_SHADOW) {
        if (sun_map.shadow.x <= 0.0) { return vec4f(0.0, 0.0, 0.5, first); }
        // The map read, by a tint: none the finest, then blue, then green.
        var map = -1;
        for (var i = i32(sun_map.shadow.y) - 1; i >= 0; i--) {
            if (sun_map_holds(sun_map_place(in.world, u32(i)))) { map = i; }
        }
        if (map < 0) { return vec4f(0.6, 0.0, 0.0, first); }
        let which = select(select(vec3f(0.8, 1.0, 0.8), vec3f(0.8, 0.85, 1.0), map == 1), vec3f(1.0), map == 0);
        let reached = 0.1 + 0.9 * sunlit(in.world, drawn);
        let tint = which * select(vec3f(1.0), vec3f(1.0, 0.85, 0.5), dot(n, -view.sun_dir.xyz) <= 0.0);
        return vec4f(vec3f(reached) * tint, first);
    }
    // Unlit: the imagery exactly as sampled, with lighting and air removed. If
    // the black survives this, no amount of sun or atmosphere caused it.
    if (mode == DIAGNOSTIC_UNLIT) {
        // The sea where the mask says water, over the imagery as sampled:
        // the real picture is drawn this way with the lighting off, the
        // viewer's default, and the sea replaces the imagery rather than
        // lighting it. Composed for the display, as the lit paths take it.
        let water = sea_here(in.uv, in.world, albedo.rgb, layers > 0.0, share, view.air.eye.xyz, -view.sun_dir.xyz, fp);
        var c = mix(sea_bottom(in.uv, albedo.rgb, share), sea_srgb_to_linear(water.rgb), water.a);
        if (outlines) { c = outlined(c, in.uv, uv_d); }
        return vec4f(c, opacity);
    }
    if (atmosphere.shape.w != 0.0) {
        // The physical atmosphere (`ground_seen_through`, the film's own):
        // the fragment lit by the sun and the Moon where it is, and seen
        // through the air between it and the eye. From the eye; the ground
        // it means is the drawn point moved to the height its vertices
        // interpolate — a coarse tile's flat facet is a chord kilometres
        // under it. The air is the frame's aerial table read at that
        // ground (`air_seen`): the march the film makes for each pixel,
        // made once a frame at the table's nodes.
        let p = in.world - atmosphere.eye.xyz;
        var facing = n;
        if (dot(facing, p) > 0.0) { facing = -facing; }
        let x = p - atmosphere.centre.xyz;
        let ground = atmosphere.centre.xyz + normalize(x) * (atmosphere.centre.w + in.height);
        let ambient = max(
            atmosphere.ambient.xyz + atmosphere.sh_x.xyz * facing.x + atmosphere.sh_y.xyz * facing.y
                + atmosphere.sh_z.xyz * facing.z,
            vec3f(0.0),
        );
        let air = air_seen(ground);
        // The sea as a reflectance the air then lights, over the imagery:
        // the physical sky's own reflection is a later refinement.
        // The glint is the sun's where the air shows it from this water
        // (`lifted_towards`), as the film's.
        let sun = lifted_towards(atmosphere.sun.xyz, normalize(x), in.height);
        let water = sea_here(in.uv, in.world, albedo.rgb, layers > 0.0, share, atmosphere.eye.xyz, sun, fp);
        // Composed for the display; the air lights linear reflectance.
        let base = mix(sea_bottom(in.uv, albedo.rgb, share), sea_srgb_to_linear(water.rgb), water.a);
        // A material whose colour carries its light is its photograph moved
        // by the light there (`baked_seen_through`, the film's filter), never
        // lit as a reflectance: lit so, it is lit twice.
        var radiance: vec3f;
        if (material.flags.y > 0.5) {
            radiance = baked_seen_through(base, ground, ambient, veil_graded(air.veil), air.through);
        } else if ((u32(view.params.w) & 2u) != 0u) {
            radiance = reflectance_seen(base, ground, facing, ambient, sun_share, air);
        } else {
            // The imagery is a photograph too, though no dataset says so:
            // lit as a reflectance it is lit twice, its snow burnt and its
            // shadows blue. So it is its own picture under a reference
            // light — the sky and the sun on ground turned fairly towards
            // it, so that a low sun still lights the picture — and of that
            // light what is left where it stands: all of a cast shadow,
            // and part of its own facing (`PHOTO_SHADE`), for the
            // photograph carries its day's relief already.
            let lights = lights_at(ground);
            let up = normalize(ground - atmosphere.centre.xyz);
            let luma = vec3f(0.2126, 0.7152, 0.0722);
            let toward = max(max(dot(up, atmosphere.sun.xyz), 0.0), PHOTO_REFERENCE_FACING);
            let sky_level = ground_light_of(lights, up, ambient, 0.0);
            let sky_facing = ground_light_of(lights, facing, ambient, 0.0);
            let beams = lights.sun * toward;
            let reference = sky_level + beams;
            let facing_sun = max(dot(facing, atmosphere.sun.xyz), 0.0);
            // Ground turned away from the sun is in its own shadow, whatever
            // the map says of what stands before it.
            let flat = sky_level + beams * (sun_share * smoothstep(0.0, 0.25, facing_sun));
            let slope = sky_facing + lights.sun * (facing_sun * sun_share);
            let own = mix(flat, slope, PHOTO_SHADE);
            var left = own / max(reference, vec3f(1e-30));
            let most = dot(left, luma);
            if (most > PHOTO_SHADE_MOST) { left *= PHOTO_SHADE_MOST / most; }
            // The shade takes the sky's colour, most of it; a slope the sun
            // lights more than the reference takes little of the sun's: a
            // camera's highlights go to white, not to the sun's yellow.
            let gained = dot(left, luma);
            let shade = mix(
                vec3f(gained), left,
                mix(PHOTO_SHADE_TINT, PHOTO_SUNLIT_TINT, smoothstep(0.7, 1.1, gained)),
            );
            // Half of the light's own colour: a low sun warms the picture,
            // it does not dye it.
            let level = mix(vec3f(dot(reference, luma)), reference, PHOTO_LIGHT_COLOUR);
            radiance = through_the_air(
                baked_light(base, level, beams) * shade,
                base, lights, up, ambient,
                veil_graded(air.veil), air.through,
            );
        }
        var seen = graded(radiance);
        if (outlines) { seen = outlined(seen, in.uv, uv_d); }
        return vec4f(seen, albedo.a);
    }
    // The sea as a reflectance in the imagery's place, lit as the ground is
    // and seen through the air: the film's own composition (its resolve
    // stage), so that what is seen here is what a film shows. Its colour is
    // composed for the display; the ground is lit in linear light.
    let water = sea_here(in.uv, in.world, albedo.rgb, layers > 0.0, share, view.air.eye.xyz, -view.sun_dir.xyz, fp);
    let base = mix(sea_bottom(in.uv, albedo.rgb, share), sea_srgb_to_linear(water.rgb), water.a);
    let shown = base * (ambient + (1.0 - ambient) * lambert);
    var seen = aerial_perspective(shown, in.world, in.height, view.air);
    if (outlines) { seen = outlined(seen, in.uv, uv_d); }
    return vec4f(seen, albedo.a);
}

// A host's shapes that stand in the scene (`OverlayDepth::Scene`): lit as
// ground whose colour is its own, by the same sun, sky, night and air, and
// shaded by the sun's maps. `WorldOverlayView`, in the tile's place.
struct ShapeView {
    view_proj: mat4x4f,
    right: vec4f,
    up: vec4f,
    // The eye, the frame's render origin, from the shapes' packing origin.
    eye: vec4f,
}
@group(1) @binding(0) var<uniform> shapes: ShapeView;

struct ShapeOut {
    @builtin(position) clip: vec4f,
    @location(0) color: vec4f,
    @location(1) normal: vec3f,
    @location(2) world: vec3f,
}

@vertex
fn vs_shape(
    @location(0) position: vec3f,
    @location(1) color: vec4f,
    @location(2) normal: vec3f,
    @location(3) flags: u32,
) -> ShapeOut {
    var out: ShapeOut;
    out.clip = shapes.view_proj * vec4f(position, 1.0);
    out.color = color;
    out.normal = normal;
    out.world = position - shapes.eye.xyz;
    return out;
}

// The same, into the sun's map its pass is drawing.
@vertex
fn vs_shape_sun(@location(0) position: vec3f) -> @builtin(position) vec4f {
    var clip = sun_pass * vec4f(position - shapes.eye.xyz, 1.0);
    clip.z = max(clip.z, 0.0);
    return clip;
}

@fragment
fn fs_shape(in: ShapeOut) -> @location(0) vec4f {
    if (in.color.a <= 0.0) { return vec4f(0.0); }
    let base = in.color.rgb / in.color.a;
    let to_eye = normalize(view.air.eye.xyz - in.world);
    // A thing without a normal is thin and round: the side the eye sees.
    var n = to_eye;
    if (dot(in.normal, in.normal) > 0.0) { n = normalize(in.normal); }
    if (dot(n, to_eye) < 0.0) { n = -n; }
    var sun_share = 1.0;
    if (sun_map.shadow.x > 0.0) {
        sun_share = 1.0 - sun_map.shadow.x * (1.0 - sunlit(in.world, n));
    }
    if (atmosphere.shape.w == 0.0 || view.params.y == DIAGNOSTIC_UNLIT) {
        let ambient = view.params.x;
        let lambert = max(dot(n, -view.sun_dir.xyz), 0.0) * sun_share;
        return vec4f(base * (ambient + (1.0 - ambient) * lambert) * in.color.a, in.color.a);
    }
    let ground = in.world - atmosphere.eye.xyz;
    let ambient = max(
        atmosphere.ambient.xyz + atmosphere.sh_x.xyz * n.x + atmosphere.sh_y.xyz * n.y
            + atmosphere.sh_z.xyz * n.z,
        vec3f(0.0),
    );
    let seen = graded(reflectance_seen(base, ground, n, ambient, sun_share, air_seen(ground)));
    return vec4f(seen * in.color.a, in.color.a);
}

/// What the air between the eye and this fragment does to its colour.
///
/// Single scattering through an exponential atmosphere, integrated in closed
/// form. The reference implementation ray-marches this; over the ground the two
/// agree closely and a march costs sixty-four samples a fragment.
///
/// Two things come out of it, and the second is the one people notice. Distant

// The least of its colour a flat shape keeps in the shade: it is read there.
const SHAPE_SHADE_LEAST: f32 = 0.45;

// A flat shape of its own colour that receives shadows (`OverlayShadow`):
// what stands before the sun takes the sun's part of its light and leaves
// the sky's, as an overlay of a film is shaded.
@fragment
fn fs_shape_shaded(in: ShapeOut) -> @location(0) vec4f {
    if (sun_map.shadow.x <= 0.0) { return in.color; }
    var left = SHAPE_SHADE_LEAST;
    var to_sun = -view.sun_dir.xyz;
    if (atmosphere.shape.w != 0.0) {
        let luma = vec3f(0.2126, 0.7152, 0.0722);
        let ground = in.world - atmosphere.eye.xyz;
        let up = normalize(ground - atmosphere.centre.xyz);
        let lights = lights_at(ground);
        let sky = dot(ground_light_of(lights, up, atmosphere.ambient.xyz, 0.0), luma);
        left = clamp(sky / max(sky + dot(lights.sun, luma), 1e-30), SHAPE_SHADE_LEAST, 1.0);
        to_sun = atmosphere.sun.xyz;
    }
    // From a little towards the sun: a shape does not shade itself.
    let share = sunlit(in.world, to_sun);
    let kept = 1.0 - sun_map.shadow.x * (1.0 - share) * (1.0 - left);
    return vec4f(in.color.rgb * kept, in.color.a);
}
