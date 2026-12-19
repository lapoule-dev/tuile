// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// Shades one tile's pixels. Dispatched indirectly, once per visible tile, with
// that tile's geometry and texture bound.
//
// Each pixel re-intersects its own triangle with its own ray, which gives
// exact perspective-correct barycentrics — and, from the rays of the next
// pixel right and down on the same plane, exact UV gradients for anisotropic
// filtering. No fragment-stage derivative is needed, so this runs in compute.

const RESOLVE_GROUP: u32 = 64u;
// Groups in a row: see `bin.wgsl`, which lays the dispatch out.
const RESOLVE_ROW: u32 = 1024u;

@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<storage, read> tiles: array<TileFrame>;
@group(0) @binding(2) var<storage, read> counts: array<u32>;
@group(0) @binding(3) var<storage, read> starts: array<u32>;
@group(0) @binding(4) var<storage, read> list: array<u32>;
@group(0) @binding(5) var vis: texture_2d<u32>;
@group(0) @binding(6) var hdr: texture_storage_2d<rgba16float, write>;
@group(0) @binding(7) var samp: sampler;
@group(0) @binding(8) var shadow_map: texture_depth_2d_array;
@group(0) @binding(9) var shadow_samp: sampler_comparison;
// How much of the sun projected shadows hide, summed over their
// triangles, so possibly more than all of it: see `projected.wgsl`.
@group(0) @binding(10) var projected: texture_2d<f32>;

@group(1) @binding(0) var<storage, read> positions: array<f32>;
@group(1) @binding(1) var<storage, read> normals: array<f32>;
@group(1) @binding(2) var<storage, read> uvs: array<f32>;
@group(1) @binding(3) var<storage, read> indices: array<u32>;
@group(1) @binding(4) var albedo: texture_2d<f32>;
// The tile's sea texture (`tuile_sea::derive_wgsl`): the water colour the
// imagery has, display bytes, and the depth ladder in alpha, 0 land; in
// its second level the gain the imagery under the water is read by
// (`sea_bottom`). Bound only where derived (`HAS_SEA`).
@group(1) @binding(5) var sea_tex: texture_2d<f32>;

struct Slot { slot: u32 }
@group(2) @binding(0) var<uniform> current: Slot;

fn ray(px: vec2f) -> vec3f {
    let size = vec2f(frame.size.xy);
    let ndc = vec2f(px.x / size.x * 2.0 - 1.0, 1.0 - px.y / size.y * 2.0);
    return frame.fwd.xyz + ndc.x * frame.right.xyz + ndc.y * frame.up.xyz;
}

// Barycentrics (b1, b2) of where a ray from the eye meets the triangle's
// plane. Not clamped: a neighbour's ray may leave the triangle, and the
// gradient still wants where it meets the plane.
fn bary(d: vec3f, a: vec3f, e1: vec3f, e2: vec3f) -> vec2f {
    let p = cross(d, e2);
    let inv = 1.0 / dot(e1, p);
    let t = -a;
    let q = cross(t, e1);
    return vec2f(dot(t, p), dot(d, q)) * inv;
}

fn position_at(i: u32) -> vec3f {
    return vec3f(positions[3u * i], positions[3u * i + 1u], positions[3u * i + 2u]);
}

// The normal folded, the lift beside it (`tuile_core::stitch::normal_and_lift`).
fn normal_at(i: u32) -> vec3f {
    return unfolded_normal(vec2f(normals[3u * i], normals[3u * i + 1u]));
}

// How far the ground is above vertex `i` where it is drawn: what a stitch
// pin took away from it, its lift, carried beside the normal
// (`tuile_core::stitch::normal_and_lift`; none on a mesh without
// normals). The interactive path's vertex stage adds the same.
fn lift_at(i: u32, flags: u32) -> f32 {
    if ((flags & HAS_NORMALS) == 0u) { return 0.0; }
    return normals[3u * i + 2u];
}

fn uv_at(i: u32) -> vec2f {
    return vec2f(uvs[2u * i], uvs[2u * i + 1u]);
}

fn lerp3(b: vec2f, x: vec2f, y: vec2f, z: vec2f) -> vec2f {
    return x * (1.0 - b.x - b.y) + y * b.x + z * b.y;
}

// How many times the light of the ground under it the air's veil may
// reach — `atmosphere.tuning.x`, 6 by default: see `resolve`.

// The ground the triangle means where the pixel meets it, for the air: `p`,
// moved along the vertical by how far the flat triangle lies under the
// ground its vertices' heights describe.
//
// A terrain tile's vertices are on the ground, and its heights run linearly
// between them; the flat triangle between three vertices is a chord. Inside
// a facet of 5° — the first levels of tiles, which a zoom-out draws — it
// lies up to 12 km under that ground. Read there, the air under each
// facet's middle ended in kilometres of sea-level air, and a sea seen from
// orbit was a blotch of haze a facet, a darker lattice through its
// vertices. Where triangles are small the two are all but one point: a
// facet a kilometre across lies at most four centimetres under.
//
// Heights over a sphere about `centre`. What a point rises above the first
// vertex, `a`, is a difference of squares over a sum, so that no f32
// subtracts two radii: the sag is good to a centimetre for a facet of
// hundreds of kilometres, and is nothing at all at the vertices, where its
// terms are the same arithmetic. `held` is where the pixel is on the
// triangle: `p = a + held.x * e1 + held.y * e2`.
//
// `above` is how far the ground is above each vertex where it is drawn
// (`lift_at`): nothing for a vertex the mesh left where its source put
// it, a pin's lift — its rounding onto its grid, millimetres — for one a
// pin put on the finest tile's vertex there. It runs across the triangle
// as the heights do.
fn meant_ground(p: vec3f, a: vec3f, e1: vec3f, e2: vec3f, held: vec2f, centre: vec3f, above: vec3f) -> vec3f {
    let q = a - centre;
    let w = held.x * e1 + held.y * e2;
    let r = length(q);
    let rise1 = (2.0 * dot(q, e1) + dot(e1, e1)) / (length(q + e1) + r);
    let rise2 = (2.0 * dot(q, e2) + dot(e2, e2)) / (length(q + e2) + r);
    let rise = (2.0 * dot(q, w) + dot(w, w)) / (length(q + w) + r);
    let sag = held.x * rise1 + held.y * rise2 - rise
        + (1.0 - held.x - held.y) * above.x + held.x * above.y + held.y * above.z;
    return p + normalize(q + w) * sag;
}

// The sea where the tile's sea texture says the ground is water: its
// surface, by `tuile_sea`'s one implementation — the viewer's `sea_here`,
// from an eye at the origin. `world` is the point eye-relative, `albedo`
// the imagery there, `sun` towards the sun, `fp` the metres a pixel
// covers. Returns the sea's colour as a reflectance, and its share of the
// pixel — 0 wherever there is no sea to draw.
fn sea_here(uv: vec2f, world: vec3f, albedo: vec3f, share: f32, sun: vec3f, fp: f32) -> vec4f {
    if (sea.anchor.w == 0.0 || share <= 0.0) { return vec4f(0.0); }
    let texel = textureSampleLevel(sea_tex, samp, uv, 0.0);
    // Every tile of a film carries its picture: the ground is never bare.
    let here = sea_local_of(texel, albedo, true);
    // The beach, from the second level's alpha: 1 at the waterline, 0
    // past the beach (the viewer's own).
    let beach = textureSampleLevel(sea_tex, samp, uv, 1.0).a;
    let depth = sea_pixel_depth(here.depth, beach, fp);
    let p = sea_enu(world - sea.anchor.xyz);
    let surface = sea_surface(p, depth, fp);
    let v = sea_to_enu(normalize(-world));
    let s = sea_to_enu(normalize(sun));
    let sun_col = sea_sun_colour(s.z);
    let reflection = sea_reflection(surface, v);
    let sky_r = sea_flat_sky(reflection.xyz, s, sun_col);
    let out = sea_compose(p, depth, fp, surface, here.colour, here.has, albedo, 1.0, v, s, sun_col, sky_r, reflection.w, reflection.xyz, beach);
    return vec4f(out.rgb, out.a * share);
}

// The pixel's share on the water side of the waterline (`sea_shore_share`,
// the viewer's own `sea_shore_at`): the sea texture's alpha here and a
// pixel across and down, `uv_d` the pixel's width in the tile's uv.
fn sea_shore_at(uv: vec2f, uv_d: vec2f, albedo: vec3f, fp: f32) -> f32 {
    let a = textureSampleLevel(sea_tex, samp, uv, 0.0).a;
    let ax = textureSampleLevel(sea_tex, samp, uv + vec2f(uv_d.x, 0.0), 0.0).a;
    let ay = textureSampleLevel(sea_tex, samp, uv + vec2f(0.0, uv_d.y), 0.0).a;
    let share = sea_shore_share(a, max(abs(ax - a), abs(ay - a)));
    // About the texture's waterline, the pixel's own (`sea_pixel_share`);
    // every tile of a film carries its picture.
    let beach = textureSampleLevel(sea_tex, samp, uv, 1.0).a;
    return sea_pixel_share(share, a, beach, albedo, 1.0, fp);
}

// The imagery under the water as the sea shows it through: read by the
// gain the derivation kept in the sea texture's second level, so that the
// tone of a lagoon's bed meets the neighbouring tiles' along the edges
// where the imagery's acquisitions do not (the viewer's own `sea_bottom`).
fn sea_bottom(uv: vec2f, albedo: vec3f, share: f32) -> vec3f {
    if (share <= 0.0) { return albedo; }
    return albedo * mix(vec3f(1.0), sea_gain_of(textureSampleLevel(sea_tex, samp, uv, 1.0)), share);
}

@compute @workgroup_size(RESOLVE_GROUP)
fn resolve(@builtin(global_invocation_id) id: vec3u) {
    let slot = current.slot;
    let n = id.y * (RESOLVE_ROW * RESOLVE_GROUP) + id.x;
    if (n >= counts[slot]) { return; }
    let pixel = list[starts[slot] + n];
    let w = frame.size.x;
    let xy = vec2u(pixel % w, pixel / w);
    let tri = textureLoad(vis, xy, 0).y;
    let tile = tiles[slot];

    let i0 = indices[3u * tri];
    let i1 = indices[3u * tri + 1u];
    let i2 = indices[3u * tri + 2u];
    // Edges in the tile's own frame, where its coordinates are smallest.
    let p0 = position_at(i0);
    let a = (p0 + tile.offset) + frame.fine.xyz;
    let e1 = position_at(i1) - p0;
    let e2 = position_at(i2) - p0;

    let px = vec2f(xy) + 0.5;
    let d = ray(px);
    let b = bary(d, a, e1, e2);

    var normal = normalize(cross(e1, e2));
    if ((tile.flags & HAS_NORMALS) != 0u) {
        let n = normal_at(i0) * (1.0 - b.x - b.y)
            + normal_at(i1) * b.x
            + normal_at(i2) * b.y;
        // PROTOTYPE (terrain smoothing): how much of the vertices' normals a
        // face takes, against its own — `zenith.w`, 1 as before.
        var flat = normal;
        if (dot(flat, n) < 0.0) { flat = -flat; }
        normal = normalize(mix(flat, normalize(n), frame.zenith.w));
    }
    // Seen from behind, a surface is lit as its visible side.
    if (dot(normal, d) > 0.0) { normal = -normal; }
    // `KHR_materials_unlit`: the colour already carries its light — a
    // photograph of the place, lit and shadowed by the day it was taken —
    // and the facets of the mesh are not to light it again. It is lit as
    // the ground is, by the local vertical (the viewer's own rule, in
    // `tuile-wgpu`'s shader): the sun's height, the night and the air still
    // reach it, nothing of its own triangulation does.
    let unlit = (tile.flags & UNLIT) != 0u;
    if (unlit) {
        normal = normalize(a + b.x * e1 + b.y * e2 - frame.earth.xyz);
    }

    var base = tile.factor.rgb;
    if ((tile.flags & (HAS_UVS | HAS_TEXTURE)) == (HAS_UVS | HAS_TEXTURE)) {
        let t0 = uv_at(i0);
        let t1 = uv_at(i1);
        let t2 = uv_at(i2);
        let uv = lerp3(b, t0, t1, t2);
        let ddx = lerp3(bary(ray(px + vec2f(1.0, 0.0)), a, e1, e2), t0, t1, t2) - uv;
        let ddy = lerp3(bary(ray(px + vec2f(0.0, 1.0)), a, e1, e2), t0, t1, t2) - uv;
        // Under the water the imagery is read coarser (`sea_bed_bias`):
        // the gradients widened by as many levels. A film with no sea
        // stated widens by one, and reads the bits it always read.
        var wider = 1.0;
        if ((tile.flags & HAS_SEA) != 0u && sea.anchor.w != 0.0) {
            let bx = bary(ray(px + vec2f(1.0, 0.0)), a, e1, e2) - b;
            let by = bary(ray(px + vec2f(0.0, 1.0)), a, e1, e2) - b;
            let fp = max(length(bx.x * e1 + bx.y * e2), length(by.x * e1 + by.y * e2));
            wider = exp2(sea_bed_bias(textureSampleLevel(sea_tex, samp, uv, 0.0).a, textureSampleLevel(sea_tex, samp, uv, 1.0).a, fp));
        }
        base *= textureSampleGrad(albedo, samp, uv, ddx * wider, ddy * wider).rgb;
    }

    // PROTOTYPE (terrain smoothing): the mesh, drawn — a pale ground with
    // each triangle's edges a pixel wide — when `horizon.w` asks.
    if (frame.horizon.w != 0.0) {
        let bx = bary(ray(px + vec2f(1.0, 0.0)), a, e1, e2) - b;
        let by = bary(ray(px + vec2f(0.0, 1.0)), a, e1, e2) - b;
        let third = 1.0 - b.x - b.y;
        let near = min(
            min(b.x / length(vec2f(bx.x, by.x)), b.y / length(vec2f(bx.y, by.y))),
            third / length(vec2f(bx.x + bx.y, by.x + by.y)),
        );
        base = mix(vec3f(0.02, 0.02, 0.05), vec3f(0.55), smoothstep(0.6, 1.6, near));
    }
    // The sea, as a reflectance in the imagery's place where the tile's
    // sea texture says water and the frame states a sea: lit, shadowed
    // and seen through the air as the ground is (the viewer's own way
    // under its physical atmosphere).
    if ((tile.flags & (HAS_UVS | HAS_SEA)) == (HAS_UVS | HAS_SEA) && sea.anchor.w != 0.0) {
        let uv = lerp3(b, uv_at(i0), uv_at(i1), uv_at(i2));
        let hit = a + b.x * e1 + b.y * e2;
        let bx = bary(ray(px + vec2f(1.0, 0.0)), a, e1, e2) - b;
        let by = bary(ray(px + vec2f(0.0, 1.0)), a, e1, e2) - b;
        let fp = max(length(bx.x * e1 + bx.y * e2), length(by.x * e1 + by.y * e2));
        // The pixel's width in the tile's uv, for the waterline's feather.
        let uv0 = uv_at(i0);
        let uv1 = uv_at(i1) - uv0;
        let uv2 = uv_at(i2) - uv0;
        let uv_d = max(abs(bx.x * uv1 + bx.y * uv2), abs(by.x * uv1 + by.y * uv2));
        let share = sea_shore_at(uv, uv_d, base, fp);
        let water = sea_here(uv, hit, base, share, frame.to_sun.xyz, fp);
        // The surface's colour is composed for the display; the ground's
        // light and the picture's exposure are applied to linear light.
        base = mix(sea_bottom(uv, base, share), sea_srgb_to_linear(water.rgb), water.a);
    }
    let cos = max(dot(normal, frame.to_sun.xyz), 0.0);
    // The sky's light on this facing: the look's dome, and under a physical
    // atmosphere the sky's gradient over it (an L1 harmonic) — a slope
    // facing the sun's side of the sky receives more than one facing away.
    var ambient = frame.world.xyz;
    let physical = atmosphere.shape.w != 0.0;
    if (physical) {
        ambient += atmosphere.sh_x.xyz * normal.x + atmosphere.sh_y.xyz * normal.y
            + atmosphere.sh_z.xyz * normal.z;
        ambient = max(ambient, vec3f(0.0));
    }
    var radiance = base * (ambient + frame.sun.xyz * cos);
    if (frame.shadow.x > 0.0 || frame.haze.w != 0.0 || physical) {
        // Where the ray meets the triangle, from the eye — held inside the
        // triangle. The raster says the pixel is on it; of a triangle seen
        // nearly edge-on, a skirt at a seam, the ray's own meeting with
        // its plane may be kilometres away, and the air and the sun would
        // be read there.
        let inside = clamp(b, vec2f(0.0), vec2f(1.0));
        let held = inside / max(inside.x + inside.y, 1.0);
        let p = a + held.x * e1 + held.y * e2;
        // A point that is no place — not a number, or further than any
        // ground an eye over the Earth can see (from 300 km, the limb is
        // 2 000 km off) — is left as the look without sun's map or air
        // shades it. Where two levels of tiles part by a hair, what shows
        // through the gap is the far side of the planet, thousands of
        // kilometres off: the air would whiten that hair, and it is the
        // gap that is wrong, not the air. Not a number is told by its
        // bits: a compiler free to assume no such number exists answers
        // any comparison with it as it likes.
        // Under a physical atmosphere the eye may be anywhere up to the
        // Moon: the ground it can see is within its horizon over a sphere
        // well under any ground (6 350 km), by half again — what the probe
        // of holes reads below — a reach that grows with the eye, so that
        // no height draws the far ground of its limb without its air.
        // Without one, as it always was.
        let number = all((bitcast<vec3u>(p) & vec3u(0x7f800000u)) != vec3u(0x7f800000u));
        var known = number && all(abs(p) < vec3f(2.0e6));
        if (physical) {
            let r = length(atmosphere.centre.xyz);
            known = number && dot(p, p) < 1.5 * (r - 6.35e6) * (r + 6.35e6);
        }
        // The ground the triangle means, where the air reads it: its own
        // light, the air between, the veil's bound. Shadows, city lights
        // and the probe of holes keep the drawn point — the sun's map was
        // drawn from the same triangles.
        var ground = p;
        if (physical) {
            let c = atmosphere.centre.xyz;
            let above = vec3f(lift_at(i0, tile.flags), lift_at(i1, tile.flags), lift_at(i2, tile.flags));
            ground = meant_ground(p, a, e1, e2, held, c, above);
        } else if (frame.haze.w != 0.0) {
            // The haze's own sphere: through the eye, about the centre
            // `air_left` curves the ground away from.
            let c = -frame.local_up.xyz * (0.5 / frame.haze.z);
            let above = vec3f(lift_at(i0, tile.flags), lift_at(i1, tile.flags), lift_at(i2, tile.flags));
            ground = meant_ground(p, a, e1, e2, held, c, above);
        }
        var lit = 1.0;
        // An unlit surface's photograph has its shadows already: the sun's
        // map would lay a second set over them.
        if (known && frame.shadow.x > 0.0 && cos > 0.0 && !unlit) {
            // A shadow takes the sun, and only the sun: the dome lights
            // shadowed ground as it lights any other.
            // And the shadows shapes project, worked out for this very
            // sample: the darker of the two.
            let open = 1.0 - min(textureLoad(projected, xy, 0).r, 1.0);
            lit = 1.0 - frame.shadow.x * (1.0 - min(sunlit(p, normal, xy), open));
            radiance = base * (ambient + frame.sun.xyz * cos * lit);
        }
        if (known && physical) {
            // The ground's own light and the air between the eye and it
            // (`ground_seen`, the viewer's too). Under a physical
            // atmosphere there is no closed-form haze: the block below is
            // not reached. A surface whose colour carries its light is its
            // photograph moved by the light there (`baked_seen`), never lit
            // as a reflectance: lit so, it is lit twice.
            if (unlit) {
                radiance = baked_seen(base, ground, ambient);
            } else {
                radiance = ground_seen(base, p, ground, normal, ambient, lit);
            }
        }
        if (known && frame.haze.w != 0.0) {
            // What the air leaves of the ground, and its own light for the
            // rest. Written out: air that takes nothing leaves the ground
            // exactly as it was.
            let left = air_left(ground);
            radiance = radiance * left + frame.horizon.xyz * (1.0 - left);
        }
    }
    // The probe of holes: a pixel whose ground is not a place, or is
    // further than the horizon of a sphere well under any ground (6 350 km)
    // by half again, is a ray that went through a gap — the far side of
    // the planet seen through it. It is marked, in the alpha nothing else
    // reads, for `present` to paint.
    var mark = 1.0;
    if (frame.local_up.w != 0.0) {
        let inside = clamp(b, vec2f(0.0), vec2f(1.0));
        let held = inside / max(inside.x + inside.y, 1.0);
        let p = a + held.x * e1 + held.y * e2;
        let number = all((bitcast<vec3u>(p) & vec3u(0x7f800000u)) != vec3u(0x7f800000u));
        // The eye is `r` from the Earth's centre.
        let r = 0.5 / frame.haze.z;
        let far = dot(p, p) > 1.5 * (r - 6.35e6) * (r + 6.35e6);
        if (!number || far) { mark = 2.0; }
    }
    textureStore(hdr, xy, vec4f(radiance, mark));
}
