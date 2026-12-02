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
                atmosphere.moon_disc.w) * atmosphere.moon.w;
        }
        air *= marched;
    }
    if (marched < 1.0) {
        var tabled = lut_bilinear(sky_view_lut, sky_view_uv_of(nl, atmosphere.sun.xyz)).rgb;
        if (atmosphere.moon.w > 0.0) {
            tabled += lut_bilinear(moon_view_lut, sky_view_uv_of(nl, atmosphere.moon.xyz)).rgb
                * atmosphere.moon.w;
        }
        air += tabled * (1.0 - marched);
    }
    var sky = max(air * atmosphere.illuminance.xyz + atmosphere.floor.xyz, atmosphere.least_sky.xyz);
    // Behind the air, unless the planet stands before it.
    let r = LUT_RADIUS + max(h, 0.0);
    if (ground_distance(r, dot(nl, up), max(h, 0.0)) >= 0.0) { return sky; }
    var beyond = vec3f(0.0);
    // The discs, the nearer in front of the farther.
    let sun = disc_seen(n, pixel, body_of(0u));
    let moon = disc_seen(n, pixel, body_of(1u));
    var near = moon;
    var far = sun;
    if (atmosphere.bodies.x < atmosphere.bodies.y) {
        near = sun;
        far = moon;
    }
    beyond += near.radiance + far.radiance * (1.0 - near.cover);
    beyond += stars_seen(n, 0.8 * pixel);
    return sky + beyond * atmosphere.illuminance.xyz;
}

// A body of the sky as its disc is drawn: towards its centre, its drawn
// angular radius (its own times its scale) and its own, its solid angle,
// its light outside the air against the sun's, and its kind — an emitter,
// darkened towards its limb, or a reflector, lit in its phase.
struct Body {
    towards: vec3f,
    rho: f32,
    true_rho: f32,
    solid: f32,
    weight: f32,
    reflector: bool,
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
        b.reflector = false;
    } else {
        b.towards = atmosphere.moon.xyz;
        b.true_rho = atmosphere.moon_disc.w;
        b.rho = b.true_rho * max(atmosphere.discs.y, 0.0);
        b.solid = atmosphere.moon_shade.z;
        b.weight = atmosphere.moon.w;
        b.reflector = true;
    }
    return b;
}

// A disc along a line of sight: the radiance it sends the eye there, and
// how much of the pixel it covers — what it leaves of a farther disc.
struct DiscSeen {
    radiance: vec3f,
    cover: f32,
}

// The body's law at the point `p` of its disc (a unit vector's share of
// the disc's radius, from its centre, `mu` the cosine of its surface's
// slope to the eye there), divided by its mean over the disc, so that the
// disc carries its light: an emitter's limb darkening, a reflector's
// Lommel-Seeliger shading μ₀/(μ₀ + μ) — the full Moon about as bright at
// its limb as at its centre — and its night side's earthshine. And the
// law's sum over the disc, per unit of its light: 1, and for a reflector
// with its earthshine a little more.
fn disc_law(b: Body, p: vec3f, mu: f32) -> vec2f {
    if (!b.reflector) {
        let u = atmosphere.sun_disc.z;
        return vec2f((1.0 - u * (1.0 - mu)) / atmosphere.sun_disc.w, 1.0);
    }
    // The surface's normal, towards the eye's side: −towards is the eye.
    let normal = p - b.towards * mu;
    let mu0 = dot(normal, atmosphere.moon_disc.xyz);
    var shade = atmosphere.moon_shade.y;
    if (mu0 > 0.0) { shade += mu0 / (mu0 + mu); }
    let mean = atmosphere.moon_shade.x;
    return vec2f(shade / mean, 1.0 + atmosphere.moon_shade.y / mean);
}

// The disc of `b` along the unit `n` from the frame's eye, in the model's
// units, drawn for a pixel `pixel` radians wide. Each of its points is
// seen through the air along its own line of sight — the lower limb of a
// setting sun redder and dimmer than its upper — and cut by the planet
// where the sky is (`sky_seen` draws nothing behind it). Its edge is the
// share of the pixel it covers, to first order a ramp a pixel wide,
// scaled so the disc keeps its light whatever its size; a disc a few
// pixels across is drawn as a star is, a Gaussian as wide as a star's
// image and the disc's own spread, carrying the disc's light, and the two
// laws meet in a blend on the disc's size against the pixel's — never a
// switch.
fn disc_seen(n: vec3f, pixel: f32, b: Body) -> DiscSeen {
    var out: DiscSeen;
    out.radiance = vec3f(0.0);
    out.cover = 0.0;
    if (b.weight <= 0.0 || b.rho <= 0.0) { return out; }
    let c = dot(n, b.towards);
    if (c <= 0.0) { return out; }
    let off = n - b.towards * c;
    let apart = length(off);
    let sigma = 0.8 * pixel;
    let spread = sqrt(sigma * sigma + 0.25 * b.rho * b.rho);
    if (apart > b.rho + pixel + 5.0 * spread) { return out; }
    // The point of the disc the pixel stands for — past the edge, the point
    // as far inside it: the ramp's light outside the disc is then the light
    // it takes from inside, whatever the law's slope at the limb.
    let x = clamp(min(apart, 2.0 * b.rho - apart) / b.rho, 0.0, 1.0);
    let p = off / max(apart, 1e-30) * x;
    let mu = sqrt(max(1.0 - x * x, 0.0));
    let law = disc_law(b, p, mu);
    let through = transmittance(atmosphere.sun.w, dot(atmosphere.up.xyz, n));
    let cover = clamp((b.rho - apart) / pixel + 0.5, 0.0, 1.0);
    // ∫ cover = π ρ² + π p²/12 for a disc wider than half a pixel.
    let sharp = b.weight * law.x / b.solid * cover
        / (1.0 + pixel * pixel / (12.0 * b.rho * b.rho));
    // Its light — its law's sum, its drawn size against its own — over a
    // Gaussian as wide as a star's image and the disc's own spread.
    let scale = b.rho / b.true_rho;
    let flux = b.weight * law.y * scale * scale;
    let soft = flux * exp(-apart * apart / (2.0 * spread * spread))
        / (2.0 * ATMOSPHERE_PI * spread * spread);
    // A disc sampled once a pixel keeps its light, to a few thousandths,
    // as the Gaussian up to five pixels across and as the ramp from ten:
    // a ramp a pixel wide, sampled at the pixels, is out by a percent or two
    // on a disc a few pixels across, depending on where it falls on them.
    let k = clamp((b.rho / pixel - 2.5) / 2.5, 0.0, 1.0);
    out.radiance = through * mix(soft, sharp, k);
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
// fades to the night sky.
fn ground_seen_through(
    base: vec3f, p: vec3f, ground: vec3f, normal: vec3f, ambient: vec3f, lit: f32,
    veil_in: vec3f, through: vec3f,
) -> vec3f {
    // The lights over the point, read once: its facing's light and level
    // ground's, the veil's bound, are both made of them.
    let lights = lights_at(ground);
    var radiance = vec3f(0.0);
    {
        let light = ground_light_of(lights, normal, ambient, lit);
        let texel_floor = 0.025 * atmosphere.illuminance.y
            / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30));
        radiance = max(base, vec3f(texel_floor)) * light + city_light(p, light);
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
    var direct = lights.sun * max(dot(up, atmosphere.sun.xyz), 0.0);
    if (atmosphere.moon.w > 0.0) {
        direct += lights.moon * max(dot(up, atmosphere.moon.xyz), 0.0);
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
        // The veil bounded: never more than a few times the light of the
        // ground under it, on ground of a tenth's reflectance. By day the
        // air seldom reaches it; at twilight the air, still lit by the sky
        // high above, would otherwise lay a uniform grey over ground lit by
        // little — and the relief would go. A soft bound: the veil it
        // leaves keeps its colour and its gradient with distance.
        let luma = vec3f(0.2126, 0.7152, 0.0722);
        let lit = ground_light_of(lights, up, ambient, 1.0);
        let texel = 0.1 * atmosphere.illuminance.y / (ATMOSPHERE_PI * max(atmosphere.ground.y, 1e-30));
        let cap = atmosphere.tuning.x * texel * dot(lit, luma);
        let v = dot(veil, luma);
        veil /= sqrt(1.0 + (v / max(cap, 1e-30)) * (v / max(cap, 1e-30)));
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
    let luma = vec3f(0.2126, 0.7152, 0.0722);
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
fn roll_off(linear: vec3f, knee: f32) -> vec3f {
    let luma = vec3f(0.2126, 0.7152, 0.0722);
    let lit = dot(linear, luma);
    var out = linear;
    if (lit > knee) {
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
    let luma = dot(raised, vec3f(0.2126, 0.7152, 0.0722));
    return max(vec3f(luma) + (raised - vec3f(luma)) * atmosphere.discs.w, vec3f(0.0));
}

// The veil over the ground, graded by its share of the air's grade
// (`SkyLook::air_veil`): all of it as the sky, none of it left as it is.
fn veil_graded(veil: vec3f) -> vec3f {
    return mix(veil, air_graded(veil), atmosphere.bodies.z);
}
