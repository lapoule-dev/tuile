// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// What an eye sees of the physical atmosphere, in the renderer's units: the
// sky along a line of sight, and a ground point through the air before it.
// One implementation for every renderer that draws this air — the film's
// compute passes and the viewer's fragments call these, and nothing else
// says what the sky or the lit ground is. Included after `hillaire.wgsl`,
// whose bindings it reads: the sky's the sky-view tables besides.

// The share of the air's thickness from which the sky is blended from the
// tables towards the march, all of it march at the top.
const SKY_BLEND: f32 = 0.7;

// The physical sky along `d` from the frame's eye: what the air sends
// under the sun and under the Moon — from the frame's sky-view tables in
// the air, marched along the ray itself from above it, where the air is a
// band a few degrees thick along the limb that no table row could hold —
// what the night floor adds, and behind the air the sun's disc, darkened
// towards its limb, the Moon's in its phase and the stars, dimmed by the
// air before them and hidden by the planet — the nearer body hiding the
// farther (`disc_seen`). `pixel`: the angular size of the pixel the line
// of sight is drawn for, in radians — what a disc's edge is spread over
// and a star's image is as wide as.
fn sky_seen(d: vec3f, pixel: f32) -> vec3f {
    let n = normalize(d);
    let h = atmosphere.sun.w;
    let up = atmosphere.up.xyz;
    // The line of sight as the tables' planet has it: grazing the air the
    // drawn globe's limb holds (`lut_direction`).
    let nl = lut_direction(n, up, h);
    // In the air, from the sky-view tables; from above it, marched along
    // the ray, where the air is a band a few degrees thick along the limb
    // that no table row could hold. Between the two a band of heights where
    // both are summed and blended, so that an eye climbing out of the air
    // meets no step: one sky, continuous in the eye's height.
    let marched = smoothstep(SKY_BLEND * atmosphere.shape.y, atmosphere.shape.y, h);
    var air = vec3f(0.0);
    if (marched > 0.0) {
        var axis = vec3f(0.0, 0.0, 1.0);
        if (abs(up.z) > 0.9) { axis = vec3f(1.0, 0.0, 0.0); }
        let east = normalize(cross(axis, up));
        let north = cross(up, east);
        let local = vec3f(dot(nl, east), dot(nl, north), dot(nl, up));
        let s = atmosphere.sun.xyz;
        air = sky_radiance(h, local, vec3f(dot(s, east), dot(s, north), dot(s, up)), SUN_ANGULAR_RADIUS);
        if (atmosphere.moon.w > 0.0) {
            let m = atmosphere.moon.xyz;
            air += sky_radiance(h, local, vec3f(dot(m, east), dot(m, north), dot(m, up)),
                atmosphere.moon_disc.w) * moonlight();
        }
        air *= marched;
    }
    if (marched < 1.0) {
        var tabled = sky_view_bilinear(sky_view_uv_of(nl, atmosphere.sun.xyz)).rgb;
        if (atmosphere.moon.w > 0.0) {
            tabled += moon_view_bilinear(sky_view_uv_of(nl, atmosphere.moon.xyz)).rgb
                * moonlight();
        }
        air += tabled * (1.0 - marched);
    }
    // The night floor is the air's own light: a line of sight takes it as
    // far as it crosses air (`air_share`) — all of it from in the air,
    // none from above it along a line that leaves it; all of it along a
    // line that meets the planet, which crosses the air down to it.
    let r = LUT_RADIUS + max(h, 0.0);
    let grounded = ground_distance(r, dot(nl, up), max(h, 0.0)) >= 0.0;
    let share = select(air_share(h, dot(nl, up), marched), 1.0, grounded);
    var sky = max(air * atmosphere.illuminance.xyz + atmosphere.floor.xyz * share,
        atmosphere.least_sky.xyz * share);
    // Behind the air, unless the planet stands before it.
    if (grounded) { return sky; }
    var beyond = vec3f(0.0);
    // The discs, the nearer in front of the farther, and the stars, where
    // the light seen along `n` comes from — the medium's refraction lifts
    // and flattens them — through the air along `n`.
    let seen = refracted(n);
    let sun = disc_seen(seen, n, pixel, body_of(0u));
    let moon = disc_seen(seen, n, pixel, body_of(1u));
    var near = moon;
    var far = sun;
    if (atmosphere.bodies.x < atmosphere.bodies.y) {
        near = sun;
        far = moon;
    }
    beyond += near.radiance + far.radiance * (1.0 - near.cover);
    beyond += stars_seen(seen, n, 0.8 * pixel);
    return sky + beyond * atmosphere.illuminance.xyz;
}

// How much air a line of sight from `height` at zenith cosine `mu` crosses,
// 0 to 1: its optical depth against the air straight up from the ground,
// on the green channel — all of it for any line from in the air (`marched`
// 0); from above it (`marched` 1), none along a line that misses the air,
// rising to all of it along one that grazes the limb. Continuous in the
// eye's height through `marched`'s band and in the line across the limb.
fn air_share(height: f32, mu: f32, marched: f32) -> f32 {
    let zenith = -log(max(transmittance(0.0, 1.0).y, 1e-30));
    let depth = -log(max(transmittance(height, mu).y, 1e-30));
    let crossed = clamp(depth / max(zenith, 1e-30), 0.0, 1.0);
    return mix(1.0, crossed, marched);
}

// A body of the sky as its disc is drawn: towards its centre, its drawn
// angular radius (its own times its scale) and its own, its solid angle,
// its light outside the air against the sun's and its colour, and its
// kind — an emitter, darkened towards its limb, or a reflector, lit in its
// phase. And where
// its light is on its disc, in units of its radius: an axis across the
// sky, the light's centre along it and its variance along it and across.
struct Body {
    towards: vec3f,
    rho: f32,
    true_rho: f32,
    solid: f32,
    weight: f32,
    colour: vec3f,
    reflector: bool,
    axis: vec3f,
    centre: f32,
    variance: vec2f,
}

// The frame's bodies: 0 the sun, 1 the Moon (weight 0 when there is none).
fn body_of(i: u32) -> Body {
    var b: Body;
    if (i == 0u) {
        b.towards = atmosphere.sun.xyz;
        b.true_rho = atmosphere.sun_disc.x;
        b.rho = b.true_rho * max(atmosphere.discs.x, 0.0);
        b.solid = atmosphere.sun_disc.y;
        b.weight = 1.0;
        b.colour = vec3f(1.0);
        b.reflector = false;
        b.axis = across_of(b.towards);
        b.centre = 0.0;
        // Its law's ∫x²I dA / ∫I dA, along any axis, from the CPU
        // (`LimbDarkening::variance`).
        let v = atmosphere.sun_disc.z;
        b.variance = vec2f(v, v);
    } else {
        b.towards = atmosphere.moon.xyz;
        b.true_rho = atmosphere.moon_disc.w;
        b.rho = b.true_rho * max(atmosphere.discs.y, 0.0);
        b.solid = atmosphere.moon_shade.z;
        b.weight = atmosphere.moon.w;
        b.colour = atmosphere.moon_colour.xyz;
        b.reflector = true;
        b.axis = atmosphere.moon_disc.xyz;
        b.centre = atmosphere.moon_light.x;
        b.variance = atmosphere.moon_light.yz;
    }
    return b;
}

// A unit vector square to the unit `t`.
fn across_of(t: vec3f) -> vec3f {
    var other = vec3f(0.0, 0.0, 1.0);
    if (abs(t.z) > 0.9) { other = vec3f(1.0, 0.0, 0.0); }
    return normalize(cross(t, other));
}

// A disc along a line of sight: the radiance it sends the eye there, and
// how much of the pixel it covers — what it leaves of a farther disc.
struct DiscSeen {
    radiance: vec3f,
    cover: f32,
}

// Akimov's disk function (`moon_light.rs`, where it is written out): the
// Moon's brightness at phase angle `alpha` at the point of its surface
// whose normal is `x1` towards the sun across the sky, `x2` across and
// `mu` towards the eye. One all over at full, nought on the terminator.
fn akimov(alpha: f32, x1: f32, x2: f32, mu: f32) -> f32 {
    let room = ATMOSPHERE_PI - alpha;
    if (room <= 1e-6 || mu < 0.0) { return 0.0; }
    let k = ATMOSPHERE_PI / room;
    // π/2 − γ: 0 at the limb on the sun's side, π at the far limb.
    let u = angle_of(mu, x1);
    if (k * u >= ATMOSPHERE_PI) { return 0.0; }
    let s = sin(u);
    var ratio = k;
    if (s > 1e-6) { ratio = sin(k * u) / s; }
    let exponent = alpha / room;
    var latitude = 1.0;
    if (exponent > 0.0) {
        latitude = pow(max(sqrt(max(1.0 - x2 * x2, 0.0)), 1e-30), exponent);
    }
    return cos(0.5 * alpha) * ratio * latitude;
}

// The Moon's ground at a point of its surface: its albedo over the near
// side's mean, and its normal, the relief's slopes tilting it.
struct MoonGround {
    ratio: f32,
    normal: vec3f,
}

// The Moon's surface (`moon_surface.rs`, whose `law_at` is this function's
// twin) at the point whose normal is `n` (the Earth's frame, before the
// relief), read at the table's mip level `level`: the albedo, and the
// heights a texel of that level either side, whose differences are the
// slopes. The table's `r` is the albedo, its `g` the height in units of the
// Moon's radius; its columns run from 180° west, a meridian no eye on the
// Earth sees. A uniform, smooth Moon when the frame says none is laid on.
fn moon_ground(n: vec3f, level: f32) -> MoonGround {
    var g: MoonGround;
    g.ratio = 1.0;
    g.normal = n;
    let rows = atmosphere.moon_body;
    if (rows[0].w <= 0.0) { return g; }
    let q = normalize(vec3f(dot(rows[0].xyz, n), dot(rows[1].xyz, n), dot(rows[2].xyz, n)));
    let lat = elevation_of(q.z);
    let lon = angle_of(q.y, q.x);
    // A texel of the level, radians of the Moon's arc.
    let d = ATMOSPHERE_PI / f32(textureDimensions(moon_surface).y) * exp2(level);
    let here = moon_surface_at(lat, lon, level);
    let east_slope = (moon_surface_at(lat, lon + d, level).g - moon_surface_at(lat, lon - d, level).g)
        / (2.0 * d * max(cos(lat), d));
    let north_slope = (moon_surface_at(lat + d, lon, level).g - moon_surface_at(lat - d, lon, level).g)
        / (2.0 * d);
    let east = vec3f(-sin(lon), cos(lon), 0.0);
    let north = vec3f(-sin(lat) * cos(lon), -sin(lat) * sin(lon), cos(lat));
    let tilted = normalize(q - east * east_slope - north * north_slope);
    g.normal = rows[0].xyz * tilted.x + rows[1].xyz * tilted.y + rows[2].xyz * tilted.z;
    g.ratio = here.r * rows[1].w;
    return g;
}

// The Moon's table at latitude `lat`, east longitude `lon` (radians).
fn moon_surface_at(lat: f32, lon: f32, level: f32) -> vec4f {
    let uv = vec2f((lon + ATMOSPHERE_PI) / (2.0 * ATMOSPHERE_PI), (0.5 * ATMOSPHERE_PI - lat) / ATMOSPHERE_PI);
    return textureSampleLevel(moon_surface, lut_sampler, uv, level);
}

// The body's law at the point `p` of its disc (a unit vector's share of
// the disc's radius, from its centre, `mu` the cosine of its surface's
// slope to the eye there), divided by its mean over the disc, so that the
// disc carries its light — per channel — and the law's sum over the disc,
// per unit of its light. An emitter's limb darkening, `(1 − u (1 − μ)) μ^α`
// a channel (`LimbDarkening`: the Sun's limb redder than its centre), its
// sum 1; a reflector's Akimov law in its phase at its ground's own facing,
// times the ground's albedo, and its night side's earthshine, the albedo's
// too — the Moon's ground read at `level` of its table — its sum a little
// more than 1.
struct DiscLaw {
    law: vec3f,
    sum: f32,
}

fn disc_law(b: Body, p: vec3f, mu: f32, level: f32) -> DiscLaw {
    var out: DiscLaw;
    if (!b.reflector) {
        let u = atmosphere.sun_limb.xyz;
        let dark = (vec3f(1.0) - u * (1.0 - mu)) * pow(vec3f(max(mu, 1e-6)), atmosphere.sun_limb_power.xyz);
        out.law = dark / atmosphere.sun_limb_mean.xyz;
        out.sum = 1.0;
        return out;
    }
    let ground = moon_ground(p - b.towards * mu, level);
    let n = ground.normal;
    let x1 = dot(n, b.axis);
    let x2 = dot(n, cross(b.towards, b.axis));
    let lit = ground.ratio * akimov(atmosphere.moon_shade.w, x1, x2, -dot(n, b.towards))
        / atmosphere.moon_shade.x;
    let earth = atmosphere.moon_shade.y;
    out.law = vec3f(lit + earth * ground.ratio);
    out.sum = 1.0 + earth;
    return out;
}

// How far, in its own standard deviations, the image of a disc too small
// for its law to be drawn point by point reaches: a Gaussian cut there and
// lowered to nought at the cut. Two and a half: an image as narrow as a
// star's, a pixel's 0.8 wide, then reaches two pixels, and the light the
// pixels of a picture sample of it adds up to its own within 0.7 %
// wherever it falls on them — a Gaussian left whole carries it to 10⁻⁵,
// but an image thousands of times white then spreads as a white plate over
// a radius growing with the light, as wide as the disc and more.
const SOFT_CUT: f32 = 2.5;

// The share per steradian, at (`a`, `c`) radians from its centre, of the
// light of an image whose variances along two square axes are `va` and
// `vc`, cut at `SOFT_CUT` (it holds all of the light).
fn soft_image(a: f32, c: f32, va: f32, vc: f32) -> f32 {
    let m2 = a * a / va + c * c / vc;
    let cut = SOFT_CUT * SOFT_CUT;
    if (m2 >= cut) { return 0.0; }
    let edge = exp(-0.5 * cut);
    let whole = 2.0 * ATMOSPHERE_PI * sqrt(va * vc) * (1.0 - edge * (1.0 + 0.5 * cut));
    return (exp(-0.5 * m2) - edge) / whole;
}

// The disc of `b` along the unit `n` from the frame's eye — the direction
// the light comes from — in the model's units, drawn for a pixel `pixel`
// radians wide, through the air along the pixel's own line of sight
// `sight`: the lower limb of a setting sun redder and dimmer than its
// upper. Cut by the planet where the sky is (`sky_seen` draws nothing
// behind it). Its edge is the share of the pixel it covers, to first
// order a ramp a pixel wide, scaled so the disc keeps its light whatever
// its size. A disc a few pixels across is drawn as its light is laid on
// it: an image centred where its light is — a crescent's on its sunward
// limb — as long and as wide as that light, and as a star's image
// besides, carrying the disc's light (`soft_image`). The two laws meet in
// a blend on the disc's size against the pixel's — never a switch.
fn disc_seen(n: vec3f, sight: vec3f, pixel: f32, b: Body) -> DiscSeen {
    var out: DiscSeen;
    out.radiance = vec3f(0.0);
    out.cover = 0.0;
    if (b.weight <= 0.0 || b.rho <= 0.0) { return out; }
    let c = dot(n, b.towards);
    if (c <= 0.0) { return out; }
    let off = n - b.towards * c;
    let apart = length(off);
    let sigma = 0.8 * pixel;
    let va = sigma * sigma + b.variance.x * b.rho * b.rho;
    let vc = sigma * sigma + b.variance.y * b.rho * b.rho;
    if (apart > b.rho + pixel + SOFT_CUT * sqrt(max(va, vc))) { return out; }
    // The point of the disc the pixel stands for — past the edge, the point
    // as far inside it: the ramp's light outside the disc is then the light
    // it takes from inside, whatever the law's slope at the limb.
    let x = clamp(min(apart, 2.0 * b.rho - apart) / b.rho, 0.0, 1.0);
    let p = off / max(apart, 1e-30) * x;
    let mu = sqrt(max(1.0 - x * x, 0.0));
    // The Moon's table read at the level whose texel is the pixel's
    // footprint on its ground at the disc's centre: no finer, which would
    // alias, and no coarser.
    let texels = pixel / b.rho * f32(textureDimensions(moon_surface).y) / ATMOSPHERE_PI;
    let level = round(clamp(log2(max(texels, 1e-6)), 0.0, atmosphere.moon_body[2].w));
    let law = disc_law(b, p, mu, level);
    let cover = clamp((b.rho - apart) / pixel + 0.5, 0.0, 1.0);
    // ∫ cover = π ρ² + π p²/12 for a disc wider than half a pixel.
    let sharp = b.weight * law.law / b.solid * cover
        / (1.0 + pixel * pixel / (12.0 * b.rho * b.rho));
    // Its light — its law's sum, its drawn size against its own — as its
    // image: about the centre of its light, as spread as it.
    let scale = b.rho / b.true_rho;
    let flux = b.weight * law.sum * scale * scale;
    let across = cross(b.towards, b.axis);
    let soft = vec3f(flux) * soft_image(dot(off, b.axis) - b.centre * b.rho, dot(off, across), va, vc);
    // A disc sampled once a pixel keeps its light, to a few thousandths,
    // as its image up to five pixels across and as the ramp from ten:
    // a ramp a pixel wide, sampled at the pixels, is out by a percent or two
    // on a disc a few pixels across, depending on where it falls on them.
    // The size that counts is how far its light spreads: twice its widest
    // deviation, the radius itself for a uniform disc. A crescent's light
    // is drawn as its image only while the crescent's whole length is a
    // few pixels — a Gaussian cannot draw a long curved arc — and by the
    // law, per pixel, once it is longer, however thin.
    let spread = 2.0 * sqrt(max(b.variance.x, b.variance.y)) * b.rho;
    let k = clamp((spread / pixel - 2.5) / 2.5, 0.0, 1.0);
    let through = transmittance(atmosphere.sun.w, dot(atmosphere.up.xyz, sight));
    out.radiance = through * mix(soft, sharp, k) * b.colour;
    out.cover = cover;
    return out;
}

// A ground point as the eye sees it, in the renderer's units: `base` its
// imagery's colour, `p` where it is drawn and `ground` the ground it means
// (both from the eye: see `meant_ground` in a film's resolve), `normal`
// its facing towards the eye, `ambient` the frame's sky light on that
// facing and `lit` the sun's share a shadow leaves it. The air between the
// eye and the ground marched for this point (`air_between`): the film's
// way, every pixel its own march. A viewer reads the same air from the
// frame's aerial table instead (`air_seen`) and calls `ground_seen_through`.
fn ground_seen(base: vec3f, p: vec3f, ground: vec3f, normal: vec3f, ambient: vec3f, lit: f32) -> vec3f {
    let air = air_between(ground);
    return ground_seen_through(
        base, p, ground, normal, ambient, lit,
        air.inscattered * atmosphere.illuminance.xyz, air.transmittance,
    );
}

// The reflectance the towns' light is stated for: `towns.rs`'s
// `TOWN_REFERENCE_REFLECTANCE`.
const TOWN_REFERENCE_REFLECTANCE: f32 = 0.1;

// The towns' light `town` (what ground of the reference reflectance shows
// under it) on ground whose imagery's colour is `base`: that ground's own
// share of it, its reflectance over the reference's — `base` in the
// renderer's units, where ground of reflectance r under the illuminance is
// r · illuminance / (π · ground). Streets and roofs lit, fields and water
// darker: the town reads as lit ground, not as a colour laid over it.
// `towns.rs`'s `town_on_ground`.
fn town_on_ground(town: vec3f, base: vec3f) -> vec3f {
    let reference = TOWN_REFERENCE_REFLECTANCE * atmosphere.illuminance.y
        / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30));
    return town * base / reference;
}

// `ground_seen`, the air between the eye and the ground given: `veil` the
// light it scatters towards the eye, in the renderer's units, and
// `through` what it lets through of the ground.
//
// Its own light, where it is: its sun and Moon through the air above it,
// its sky — so that a terminator a frame shows falls where it is, the night
// side lit by the night — and never darker than ground of a fortieth's
// reflectance: a night sea's imagery is all but black, and so would be its
// picture. Then the air between the eye and the ground: what it lets
// through, and the light it scatters towards the eye under the sun and the
// Moon — with, at night, the floor's share of the sky's, so that far ground
// fades to the night sky. The towns' light lights it as the sun does: the
// ground sends back its own share of it (`town_on_ground`).
fn ground_seen_through(
    base: vec3f, p: vec3f, ground: vec3f, normal: vec3f, ambient: vec3f, lit: f32,
    veil_in: vec3f, through: vec3f,
) -> vec3f {
    // The lights over the point, read once: its facing's light and level
    // ground's, the veil's bound, are both made of them.
    let lights = lights_at(ground);
    var radiance = vec3f(0.0);
    {
        let own = ground_own_light(lights, normal, ambient, lit);
        let light = max(own, atmosphere.least.xyz);
        let texel_floor = 0.025 * atmosphere.illuminance.y
            / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30));
        let drawn = max(base, vec3f(texel_floor));
        radiance = drawn * light + town_on_ground(city_light(p, own), drawn);
    }
    let up = normalize(ground - atmosphere.centre.xyz);
    return through_the_air(radiance, base, lights, up, ambient, veil_in, through);
}

// The lights over the ground point `ground`.
fn lights_at(ground: vec3f) -> GroundLights {
    let x = ground - atmosphere.centre.xyz;
    let r = length(x);
    return ground_lights(r - atmosphere.centre.w, x / r);
}

// A surface whose colour carries its light (`KHR_materials_unlit`: a
// photograph of the place, its day's sun, sky and shadows in it) as the
// eye sees it: `texel` its colour, linear, shown as it is under the
// reference light — a clear day, the sun 45° up, the light the imagery is
// calibrated under — and moved from there with the light on level ground
// where it is (`baked_light`), then seen through the air between as the
// ground is. Never lit by its facets, never shadowed again: its own
// shadows are in it. The CPU twin is `tuile_atmosphere::baked`.
fn baked_seen(texel: vec3f, ground: vec3f, ambient: vec3f) -> vec3f {
    let air = air_between(ground);
    return baked_seen_through(
        texel, ground, ambient, air.inscattered * atmosphere.illuminance.xyz, air.transmittance,
    );
}

// `baked_seen`, the air between the eye and the surface given (as
// `ground_seen_through` takes it).
fn baked_seen_through(
    texel: vec3f, ground: vec3f, ambient: vec3f, veil_in: vec3f, through: vec3f,
) -> vec3f {
    let lights = lights_at(ground);
    let up = normalize(ground - atmosphere.centre.xyz);
    let level = ground_light_of(lights, up, ambient, 1.0);
    var direct = lights.sun * max(dot(up, lights.to_sun), 0.0);
    if (atmosphere.moon.w > 0.0) {
        direct += lights.moon * max(dot(up, lights.to_moon), 0.0);
    }
    let radiance = baked_light(texel, level, direct);
    return through_the_air(radiance, texel, lights, up, ambient, veil_in, through);
}

// The filter on a baked surface's colour (`tuile_atmosphere::baked`):
// under `level`, the light on level ground where it is, of which `direct`
// is the beams. Its brightness is that light's luminance over the
// reference's, its colour that light's; its contrast a power on the
// texel's luminance about a pivot, hue kept, following the share of the
// light that is direct against the reference's. A number the dataset
// states is taken as it is: weights of 0 or 1, the law's or the stated.
fn baked_light(texel: vec3f, level: vec3f, direct: vec3f) -> vec3f {
    let luma = vec3f(0.2126, 0.7152, 0.0722);
    let lit = max(dot(level, luma), 1e-30);
    let share = clamp(dot(direct, luma) / lit, 0.0, 1.0);
    let law_k = (1.0 + share) / (1.0 + clamp(atmosphere.baked.y, 0.0, 1.0));
    let k = mix(law_k, atmosphere.baked_stated.z, atmosphere.baked_stated.w);
    let pivot = max(atmosphere.baked.z, 1e-6);
    let y = max(dot(texel, luma), 1e-6);
    let shaped = texel * pow(y / pivot, k - 1.0);
    // The law's brightness is the light there over the reference's, both
    // as the picture shows them (`level` is pre-exposed, `baked.x` holds
    // the picture's gain under the reference): what the meter and a shot's
    // compensation make of the light moves it as it moves everything. A
    // stated brightness is the picture's own, taken as it is.
    let gain = mix(lit * atmosphere.baked.x, atmosphere.baked_stated.x, atmosphere.baked_stated.y);
    return shaped * gain * (level / lit);
}

// A surface's own light, `radiance`, as the eye sees it through the air:
// what the air lets through of it, the light it scatters towards the eye —
// bounded — and the night's least. `base` the surface's colour, `lights`
// the lights over it, `up` the vertical there.
fn through_the_air(
    radiance_in: vec3f, base: vec3f, lights: GroundLights, up: vec3f, ambient: vec3f,
    veil_in: vec3f, through: vec3f,
) -> vec3f {
    var radiance = radiance_in;
    var veil = veil_in;
    {
        // The veil over the ground: the air's whole veil by default, or
        // bounded where the ground is seen and let go as the air hides it
        // (`veil_over_ground`, the CPU's `tuile_atmosphere::veil`).
        let lit = ground_light_of(lights, up, ambient, 1.0);
        let texel = 0.1 * atmosphere.illuminance.y / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30));
        veil = veil_over_ground(
            veil, dot(through, REC709_LUMA), texel * dot(lit, REC709_LUMA),
            atmosphere.tuning.x, atmosphere.bodies.w,
        );
    }
    radiance = radiance * through
        + veil
        + atmosphere.floor.xyz * (vec3f(1.0) - through);
    // Where the camera is exposed for a day side, the night side is shown
    // no darker than the night sky beside it: ground of a tenth's
    // reflectance at the sky's least, its own imagery scaling it (a sea
    // darker, snow brighter), fading with distance to the sky's least
    // itself. Without it, ground the least light shows at a sixteenth of
    // noon times its reflectance is all but black, and across a night side
    // seen at a grazing angle the air leaves next to nothing of it — a
    // black band under a sky drawn no darker than its least.
    let luma = REC709_LUMA;
    let texel_floor = 0.025 * atmosphere.illuminance.y
        / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30));
    let tenths = dot(max(base, vec3f(texel_floor)), luma)
        / max(0.1 * atmosphere.illuminance.y / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30)), 1e-30);
    let shown = atmosphere.least_sky.xyz * (min(tenths, 3.0) * through + (vec3f(1.0) - through));
    return max(radiance, shown);
}

// Highlights rolled off, not cut: above `knee` (a linear luminance)
// luminance bends towards white and never reaches past it, colours keeping
// their ratios. A picture pushed bright keeps what its bright ground
// showed, where a straight clip turned towns and beaches to flat white.
// A knee of one or more rolls nothing off: a later pass does (the local
// tone's, `tone.wgsl`).
fn roll_off(linear: vec3f, knee: f32) -> vec3f {
    let luma = REC709_LUMA;
    let lit = dot(linear, luma);
    var out = linear;
    if (knee < 1.0 && lit > knee) {
        // tanh of a large number is 1, but written as a ratio of two
        // exponentials some drivers make it ∞/∞: a sun's disc, thousands of
        // times white, came out black. Past 10 it is 1 to the last bit.
        let bent = knee + (1.0 - knee) * tanh(min((lit - knee) / (1.0 - knee), 10.0));
        out *= bent / lit;
    }
    return out;
}

// A picture's light as a renderer that draws straight to the display shows
// it: pre-exposed already, balanced by the camera's white and its
// highlights rolled off — the film's grade without its contrast and
// saturation, which are a film's own.
fn graded(linear: vec3f) -> vec3f {
    return roll_off(linear * atmosphere.grade.xyz, atmosphere.grade.w);
}

// The air's light — the sky, the veil over far ground — at its own
// exposure over the ground's (`SkyLook::air_ev`) and its own saturation
// about its luminance (`SkyLook::air_saturation`); the ground's own light
// is left as it is. Both one for a film, which grades the whole frame.
fn air_graded(air: vec3f) -> vec3f {
    let raised = air * atmosphere.tuning.w;
    let luma = dot(raised, REC709_LUMA);
    return max(vec3f(luma) + (raised - vec3f(luma)) * atmosphere.discs.w, vec3f(0.0));
}

// The veil over the ground, graded by its share of the air's grade
// (`SkyLook::air_veil`): all of it as the sky, none of it left as it is.
fn veil_graded(veil: vec3f) -> vec3f {
    return mix(veil, air_graded(veil), atmosphere.bodies.z);
}

// The sky-view tables' readers (`lut_cell`).
fn sky_view_bilinear(uv: vec2f) -> vec4f {
    let c = lut_cell(textureDimensions(sky_view_lut), uv);
    return lut_mix(
        c.f,
        textureLoad(sky_view_lut, c.i, 0),
        textureLoad(sky_view_lut, vec2i(c.j.x, c.i.y), 0),
        textureLoad(sky_view_lut, vec2i(c.i.x, c.j.y), 0),
        textureLoad(sky_view_lut, c.j, 0),
    );
}

fn moon_view_bilinear(uv: vec2f) -> vec4f {
    let c = lut_cell(textureDimensions(moon_view_lut), uv);
    return lut_mix(
        c.f,
        textureLoad(moon_view_lut, c.i, 0),
        textureLoad(moon_view_lut, vec2i(c.j.x, c.i.y), 0),
        textureLoad(moon_view_lut, vec2i(c.i.x, c.j.y), 0),
        textureLoad(moon_view_lut, c.j, 0),
    );
}
