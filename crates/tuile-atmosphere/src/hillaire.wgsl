// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// The physical atmosphere, as a shader sees it: the GPU twin of
// `hillaire.rs`, where the derivations and the tests live. Hillaire 2020's
// tables, read and marched; the same parametrisations to the letter, in f32,
// heights carried apart from the planet's radius so that no f32 has to
// subtract two radii.
//
// A module that includes this declares:
//
//   var<uniform> atmosphere: Atmosphere;
//   var transmittance_lut: texture_2d<f32>;
//   var multi_scattering_lut: texture_2d<f32>;
//   var irradiance_lut: texture_2d<f32>;
//   var night_lights_lut: texture_2d<f32>;   // filterable
//   var star_table: texture_2d<f32>;   // `stars::StarTable`; read by the sky
//   var lut_sampler: sampler;   // filtering: the night lights'
//
// `hillaire::wgsl_bindings` writes them.
//
// The tables are 32-bit floats, read by hand (`lut_cell`): a night's light is
// ten orders of magnitude under a day's, and half floats flush it to steps
// a picture shows as blocks.
//
// Units: a radiance is per unit of the sun's irradiance outside the air;
// `atmosphere.illuminance` says what one is in the renderer's units.

// How towns are drawn: `towns::TownUniform`, byte for byte, the look's
// `TownLook` packed.
struct Towns {
    // x the brightest's display level, y its share of the least light, z
    // and w the passage's centre and width, in stops of the ground's own
    // light over the night floor.
    law: vec4f,
    // xyz a town's colour, w the exponent that takes the night map's stored
    // value back to light.
    colour: vec4f,
    // x the width of the rounding between the share and the level, in the
    // level's units.
    rounding: vec4f,
}

struct Atmosphere {
    // xyz: the centre of the sphere the air is laid on, from the eye;
    // w: its radius, in metres.
    centre: vec4f,
    // xyz: Rayleigh scattering at sea level, per metre; w: one over its
    // scale height.
    rayleigh: vec4f,
    // x: aerosol scattering at sea level; y: its extinction; z: one over
    // its scale height; w: its anisotropy.
    mie: vec4f,
    // xyz: ozone's absorption at its densest; w: the height it is densest.
    ozone: vec4f,
    // x: ozone's half width; y: the air's thickness; z: the ground's
    // albedo; w: 1 when the atmosphere is drawn at all.
    shape: vec4f,
    // xyz: towards the sun; w: the height of the frame's eye.
    sun: vec4f,
    // xyz: up at the frame's eye; w: nothing.
    up: vec4f,
    // xyz: what one unit of the model's radiance is in the renderer's.
    illuminance: vec4f,
    // xyz: the radiance the night floor adds to the sky.
    floor: vec4f,
    // The sky's irradiance on a surface of normal n is the frame's `world`
    // plus `sh_x * n.x + sh_y * n.y + sh_z * n.z` (xyz of each).
    sh_x: vec4f,
    sh_y: vec4f,
    sh_z: vec4f,
    // xyz: towards the Moon; w: its irradiance outside the air over the
    // sun's — 0 when there is no Moon.
    moon: vec4f,
    // xyz: across the sky from the Moon's centre towards the sun — the
    // axis of its phase on the disc; w: the disc's angular radius.
    moon_disc: vec4f,
    // x: what the disc's law is divided by (its sunlit mean over the
    // disc); y: the earthshine over that mean; z: the disc's true
    // solid angle; w: the phase angle, radians (`moon_light.rs`).
    moon_shade: vec4f,
    // xyz: one unit of the model's irradiance on the ground, in the
    // renderer's units.
    ground: vec4f,
    // xyz: the night floor's light on every surface.
    added: vec4f,
    // xyz: the least light any ground is lit by.
    least: vec4f,
    // xyz: the least radiance any sky — space included — is drawn with.
    least_sky: vec4f,
    // xyz: level ground's sky light where the frame's light was worked
    // out, from the tables: what a fragment's own is set against.
    level_ref: vec4f,
    // Rows of the turn from the planet's axes to the star catalogue's
    // (J2000). w: nothing.
    stars_x: vec4f,
    stars_y: vec4f,
    stars_z: vec4f,
    // xyz: the Earth's centre from the eye; w: 1 when the renderer holds
    // night lights.
    earth: vec4f,
    // x: the sun's disc's scale; y: the Moon's; z: the glare's strength;
    // w: the air's saturation (`air_graded`), one for a film.
    discs: vec4f,
    // x: the veil's bound; y, z: the steps of the air between the eye and
    // the ground, under 10 km and from over it — tuning values a host
    // reads (`tuning.rs`), never the shader; w: the air's gain over the
    // ground's, linear (`air_graded`), one for a film.
    tuning: vec4f,
    // xyz: the eye from the origin the renderer's positions are relative
    // to — nothing where they are the eye's already, as a film's are; w:
    // nothing.
    eye: vec4f,
    // xyz: the sky's light averaged over every facing, pre-exposed — the
    // constant `sh_x`, `sh_y` and `sh_z` are added to; w: nothing.
    ambient: vec4f,
    // xyz: the camera's white balance; w: where the roll-off of highlights
    // begins. For a renderer that draws straight to the display (`graded`).
    grade: vec4f,
    // The planets: xyz towards each from the eye (ECEF), w its irradiance
    // over the sun's — 0 for none; and their colours.
    planets: array<vec4f, 6>,
    planet_colours: array<vec4f, 6>,
    // The sun's disc: x its true angular radius, y its solid angle, z its
    // limb darkening's variance along any axis in units of its radius
    // squared (`disc::image_variance`, the green channel's) — all from the
    // CPU, in f64; w: nothing.
    sun_disc: vec4f,
    // The sun's limb darkening, `(1 − u (1 − μ)) μ^α` a channel: xyz `u`;
    // xyz `α`; xyz the law's mean over the disc (`LimbDarkening`).
    sun_limb: vec4f,
    sun_limb_power: vec4f,
    sun_limb_mean: vec4f,
    // The medium's refraction for the frame's eye, radians, by apparent
    // elevation (`RefractionTable`): 256 values, four a row; and x the
    // table's lowest elevation, y its span to the zenith, z 1 when any value
    // is not nought.
    refraction: array<vec4f, 64>,
    refraction_range: vec4f,
    // The medium's refraction for every height the light reaches, radians
    // (`RefractionField`): 24 rows of heights from the ground, 64 true
    // elevations a row, four a vec4; and x the top row's height, y the
    // margin under each row's horizon, z 1 when any lift is not nought.
    refraction_field: array<vec4f, 384>,
    refraction_field_range: vec4f,
    // x: the sun's distance from the eye, y: the Moon's, metres (0: none):
    // what orders the discs near to far; z: the share of the air's grade
    // the veil over the ground takes (`SkyLook::air_veil`); w: nothing.
    bodies: vec4f,
    // The night lights' fine window, radians: x its west edge, y its north
    // edge, z and w the longitudes and latitudes it spans (z 0: none).
    night_window: vec4f,
    // The share of the night lights' texture the whole Earth's coarse
    // picture takes (x, y: at its top left), then the window's (z, w:
    // under it).
    night_atlas: vec4f,
    // How towns are drawn.
    towns: Towns,
    // A surface whose colour carries its light (`baked_light`): x one over
    // the luminance of the reference light on level ground times the
    // picture's gain under it, y its direct share, z the contrast's pivot;
    // and what its dataset states: x the
    // brightness, y its weight (1 stated, 0 the law's), z the contrast, w
    // its weight.
    baked: vec4f,
    baked_stated: vec4f,
    // The Moon's light on its disc, in units of its radius: x its centre
    // along `moon_disc.xyz`, y and z its variance along it and across it;
    // w: nothing.
    moon_light: vec4f,
    // The Moon's surface (`moon_surface.rs`): the rows of the turn from the
    // Earth's frame to the Moon's; w of the first 1 when the surface is
    // laid on the disc, of the second one over the near side's mean albedo,
    // of the third the table's last mip level.
    moon_body: array<vec4f, 3>,
    // xyz: the Moon's colour against the sun's, at its luminance
    // (`moon::moon_colour`); w: nothing.
    moon_colour: vec4f,
}

const ATMOSPHERE_PI: f32 = 3.14159265358979;
// The luminance of linear sRGB: Rec. 709's weights (ITU-R BT.709-6), the
// crate's `REC709_LUMA`.
const REC709_LUMA: vec3f = vec3f(0.2126, 0.7152, 0.0722);
// The planet radius the tables are laid out for: `hillaire::LUT_RADIUS`.
const LUT_RADIUS: f32 = 6360000.0;
const TRANSMITTANCE_SIZE: vec2f = vec2f(256.0, 64.0);
const MULTI_SCATTERING_SIZE: vec2f = vec2f(32.0, 32.0);
const IRRADIANCE_SIZE: vec2f = vec2f(256.0, 16.0);
const SKY_VIEW_SIZE: vec2f = vec2f(192.0, 108.0);
const SUN_ANGULAR_RADIUS: f32 = 0.004652;
// Steps of the air between the eye and the ground, `atmosphere.tuning.y`
// (12 by default): `docs/19` keeps the march short; the tables carry the
// light, the steps only the density. From high up — over AERIAL_HIGH — the
// air between eye and ground is a long path of which the dense part is the
// last: `tuning.z` steps (twice as many by default), bunched towards the
// ground.
const AERIAL_HIGH: f32 = 10000.0;
const SKY_STEPS: u32 = 30u;

struct Medium {
    rayleigh: vec3f,
    mie: f32,
    extinction: vec3f,
}

fn medium(height: f32) -> Medium {
    let h = max(height, 0.0);
    let rayleigh = atmosphere.rayleigh.xyz * exp(-h * atmosphere.rayleigh.w);
    let mie_density = exp(-h * atmosphere.mie.z);
    let ozone = max(1.0 - abs(h - atmosphere.ozone.w) / atmosphere.shape.x, 0.0);
    var m: Medium;
    m.rayleigh = rayleigh;
    m.mie = atmosphere.mie.x * mie_density;
    m.extinction = rayleigh + vec3f(atmosphere.mie.y * mie_density)
        + atmosphere.ozone.xyz * ozone;
    return m;
}

// A table read between its texels, by hand: 32-bit float textures are not
// filterable everywhere. Clamped to the edge texels, as a clamped sampler.
//
// One reader a table, each naming its texture: a texture handed to a
// function as an argument kills the SPIR-V compiler of Mali's Vulkan driver
// r54p1 (Pixel 8, Android 16: a null pointer under
// `spir2lir::image_addr_is_yuv`, in compute and in render pipelines alike),
// and a crash in a driver takes the process with it.
struct LutCell {
    i: vec2i,
    j: vec2i,
    f: vec2f,
}

fn lut_cell(texels: vec2u, uv: vec2f) -> LutCell {
    let size = vec2f(texels);
    let x = clamp(uv * size - 0.5, vec2f(0.0), size - 1.0);
    var c: LutCell;
    c.i = vec2i(floor(x));
    c.f = x - floor(x);
    c.j = min(c.i + 1, vec2i(size) - 1);
    return c;
}

fn lut_mix(f: vec2f, a: vec4f, b: vec4f, c: vec4f, d: vec4f) -> vec4f {
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

fn transmittance_bilinear(uv: vec2f) -> vec4f {
    let c = lut_cell(textureDimensions(transmittance_lut), uv);
    return lut_mix(
        c.f,
        textureLoad(transmittance_lut, c.i, 0),
        textureLoad(transmittance_lut, vec2i(c.j.x, c.i.y), 0),
        textureLoad(transmittance_lut, vec2i(c.i.x, c.j.y), 0),
        textureLoad(transmittance_lut, c.j, 0),
    );
}

fn irradiance_bilinear(uv: vec2f) -> vec4f {
    let c = lut_cell(textureDimensions(irradiance_lut), uv);
    return lut_mix(
        c.f,
        textureLoad(irradiance_lut, c.i, 0),
        textureLoad(irradiance_lut, vec2i(c.j.x, c.i.y), 0),
        textureLoad(irradiance_lut, vec2i(c.i.x, c.j.y), 0),
        textureLoad(irradiance_lut, c.j, 0),
    );
}

fn multi_scattering_bilinear(uv: vec2f) -> vec4f {
    let c = lut_cell(textureDimensions(multi_scattering_lut), uv);
    return lut_mix(
        c.f,
        textureLoad(multi_scattering_lut, c.i, 0),
        textureLoad(multi_scattering_lut, vec2i(c.j.x, c.i.y), 0),
        textureLoad(multi_scattering_lut, vec2i(c.i.x, c.j.y), 0),
        textureLoad(multi_scattering_lut, c.j, 0),
    );
}

fn uv_from_unit(x: vec2f, size: vec2f) -> vec2f {
    return 0.5 / size + x * (1.0 - 1.0 / size);
}

// Bruneton's parametrisation, as `LutAtmosphere::transmittance_unit`, from
// a height rather than a radius: every difference of two radii is written
// as the product it factors into.
fn transmittance_uv(height: f32, mu: f32) -> vec2f {
    let h = max(height, 0.0);
    let thickness = atmosphere.shape.y;
    let r = LUT_RADIUS + h;
    let top = LUT_RADIUS + thickness;
    let big_h = sqrt(thickness * (2.0 * LUT_RADIUS + thickness));
    let rho = sqrt(h * (2.0 * LUT_RADIUS + h));
    let disc = (top - r) * (top + r) + r * r * mu * mu;
    let d = max(-r * mu + sqrt(max(disc, 0.0)), 0.0);
    let d_min = top - r;
    let d_max = rho + big_h;
    let x_mu = clamp((d - d_min) / (d_max - d_min), 0.0, 1.0);
    return uv_from_unit(vec2f(x_mu, rho / big_h), TRANSMITTANCE_SIZE);
}

// Where a ray from `height` at zenith cosine `mu` enters the air from
// above its top: the distance to it, 0 for a ray that starts in the air,
// negative for one that never meets it.
fn air_entry(height: f32, mu: f32) -> f32 {
    let thickness = atmosphere.shape.y;
    if (height <= thickness) { return 0.0; }
    let r = LUT_RADIUS + height;
    let top = LUT_RADIUS + thickness;
    let disc = (top - r) * (top + r) + r * r * mu * mu;
    if (mu >= 0.0 || disc < 0.0) { return -1.0; }
    return -r * mu - sqrt(disc);
}

// How much higher than it is a body is seen at apparent elevation `a`
// (radians) from the frame's eye: the medium's refraction, between the
// table's entries (`RefractionTable::at`).
fn refraction_at(a: f32) -> f32 {
    let lowest = atmosphere.refraction_range.x;
    let u = sqrt(clamp((a - lowest) / atmosphere.refraction_range.y, 0.0, 1.0));
    let x = u * 255.0;
    let i = min(u32(floor(x)), 254u);
    let f = x - f32(i);
    let a0 = atmosphere.refraction[i / 4u][i % 4u];
    let j = i + 1u;
    let a1 = atmosphere.refraction[j / 4u][j % 4u];
    return mix(a0, a1, f);
}

// `n` (unit) turned up in its vertical plane by `lift` radians — down for
// a negative one: a rotation about the horizontal axis square to it, by
// `n`'s own cosine and the unit square to it towards the zenith. Never
// through `n`'s elevation and back: an arcsine read near 45° by a GPU
// whose `asin` is good to 10⁻⁴ radians (a software rasterizer's) put the
// body a quarter of an arcminute off, where the lift itself is under one.
// `n` itself on the vertical, where no plane is defined.
fn turned_up(n: vec3f, lift: f32) -> vec3f {
    let up = atmosphere.up.xyz;
    let s = clamp(dot(n, up), -1.0, 1.0);
    let l = length(n - up * s);
    if (l < 1e-6) { return n; }
    let towards_zenith = (up - n * s) / l;
    return n * cos(lift) + towards_zenith * sin(lift);
}

// Where the light seen along the unit `n` from the frame's eye comes from:
// `n` turned down in its vertical plane by the refraction at its
// elevation. `n` itself where nothing is bent.
fn refracted(n: vec3f) -> vec3f {
    if (atmosphere.refraction_range.z == 0.0) { return n; }
    let s = clamp(dot(n, atmosphere.up.xyz), -1.0, 1.0);
    return turned_up(n, -refraction_at(asin(s)));
}

// Where a body truly along the unit `t` is seen from the frame's eye: `t`
// lifted by the refraction at the elevation it is seen at — the inverse of
// `refracted`, by fixed-point steps on the lift, each closing the gap by
// the table's slope. Twelve: under the horizon from a summit that slope
// reaches −0.4, and six steps left the point a tenth of an arcminute
// short; twelve leave it some 10⁻⁴ of one. The elevation is read only to
// look the lift up, where an error of 10⁻⁴ radians moves it by the
// table's slope times that; the body is turned by the lift itself.
fn seen_at(t: vec3f) -> vec3f {
    if (atmosphere.refraction_range.z == 0.0) { return t; }
    let s = clamp(dot(t, atmosphere.up.xyz), -1.0, 1.0);
    let e = asin(s);
    var lift = 0.0;
    for (var k = 0; k < 12; k++) { lift = refraction_at(e + lift); }
    return turned_up(t, lift);
}

// The field's layout: `refraction::FIELD_HEIGHTS` and `FIELD_ELEVATIONS`.
const FIELD_HEIGHTS: u32 = 24u;
const FIELD_ELEVATIONS: u32 = 64u;

// The geometric horizon's dip from `height` over the tables' ground,
// radians, without the cancellation of acos(R / (R + h)):
// `refraction::dip`.
fn horizon_dip(height: f32) -> f32 {
    let h = max(height, 0.0);
    return angle_of(sqrt(h * (2.0 * LUT_RADIUS + h)), LUT_RADIUS);
}

// `atan2(y, x)`, then one Newton step: the angle's own residual
// `(y cos a − x sin a) / (x cos a + y sin a)` added, which takes an
// `atan2` good to 10⁻⁴ radians (a software rasterizer's) to 10⁻⁸. Where
// an angle finds a value in a table that changes fast with it — the lift
// just under a horizon — its error is the value's.
fn angle_of(y: f32, x: f32) -> f32 {
    let a = atan2(y, x);
    let along = x * cos(a) + y * sin(a);
    if (along <= 0.0) { return a; }
    return a + (y * cos(a) - x * sin(a)) / along;
}

// The height of the field's row `k`: the top times (k / 23)².
fn field_row_height(k: u32) -> f32 {
    let v = f32(k) / f32(FIELD_HEIGHTS - 1u);
    return atmosphere.refraction_field_range.x * v * v;
}

// Row `k`'s lift at true elevation `e`, between its entries
// (`RefractionField::in_row`); `dip` the row's horizon's dip, its caller's.
fn field_in_row(k: u32, e: f32, dip: f32) -> f32 {
    let lowest = -dip - atmosphere.refraction_field_range.y;
    let span = 1.5707964 - lowest;
    let u = sqrt(clamp((e - lowest) / span, 0.0, 1.0));
    let x = u * f32(FIELD_ELEVATIONS - 1u);
    let j = min(u32(floor(x)), FIELD_ELEVATIONS - 2u);
    let f = x - f32(j);
    let i0 = k * FIELD_ELEVATIONS + j;
    let i1 = i0 + 1u;
    return mix(atmosphere.refraction_field[i0 / 4u][i0 % 4u], atmosphere.refraction_field[i1 / 4u][i1 % 4u], f);
}

// How much a body truly at elevation `e` (radians, over the horizontal of
// a point `height` over the ground) is lifted there: the field read at the
// same elevation over each row's own horizon (`RefractionField::lift`).
fn refraction_lift(height: f32, e: f32) -> f32 {
    let top = atmosphere.refraction_field_range.x;
    let h = clamp(height, 0.0, top);
    let v = sqrt(h / top) * f32(FIELD_HEIGHTS - 1u);
    let k = min(u32(floor(v)), FIELD_HEIGHTS - 2u);
    let f = v - f32(k);
    let over = e + horizon_dip(h);
    let dip_below = horizon_dip(field_row_height(k));
    let dip_above = horizon_dip(field_row_height(k + 1u));
    let below = field_in_row(k, over - dip_below, dip_below);
    let above = field_in_row(k + 1u, over - dip_above, dip_above);
    return mix(below, above, f);
}

// The zenith cosine a body truly at zenith cosine `mu` is seen at from a
// point `height` over the ground: where its light comes from there
// (`RefractionField::lifted_mu`). `mu` itself where nothing is bent.
//
// The elevation `asin(mu)` only finds the lift in the field; the cosine
// seen is the true one turned up by the lift, `sin(e + lift)` written as
// `mu cos(lift) + cos(e) sin(lift)`: a GPU whose `asin` is good to 10⁻⁴
// radians (a software rasterizer's) then misplaces the lift by a hair of
// its slope, not the body by the error itself. Past the zenith, the zenith.
fn lifted_mu(height: f32, mu: f32) -> f32 {
    if (atmosphere.refraction_field_range.z == 0.0) { return mu; }
    let s = clamp(mu, -1.0, 1.0);
    let lift = refraction_lift(height, elevation_of(s));
    return turned_by(s, sqrt(max(1.0 - s * s, 0.0)), lift).x;
}

// The elevation whose sine is `s`: `asin`, then one Newton step on
// `sin(e) = s`, which takes an `asin` good to 10⁻⁴ radians to 10⁻⁸ — the
// field's lift changes as fast as the elevation itself just under a high
// point's horizon, and an error there is the lift's. Within a thousandth
// of a radian of either pole the step would divide by nought, and the
// field is flat there: `asin` alone.
fn elevation_of(s: f32) -> f32 {
    let e = asin(clamp(s, -1.0, 1.0));
    let c = cos(e);
    if (c < 1e-3) { return e; }
    return e + (s - sin(e)) / c;
}

// The sine and cosine of an elevation whose sine is `s` and cosine `c`,
// raised by `lift` radians, without an inverse: held at the zenith when
// the lift would carry it past.
fn turned_by(s: f32, c: f32, lift: f32) -> vec2f {
    let sl = sin(lift);
    let cl = cos(lift);
    let c2 = c * cl - s * sl;
    if (c2 < 0.0) { return vec2f(1.0, 0.0); }
    return vec2f(s * cl + c * sl, c2);
}

// The direction a body truly along the unit `t` is seen along from a point
// `height` over the ground whose zenith is `up`: lifted in its vertical
// plane (`RefractionField::lifted_towards`).
fn lifted_towards(t: vec3f, up: vec3f, height: f32) -> vec3f {
    if (atmosphere.refraction_field_range.z == 0.0) { return t; }
    let s = clamp(dot(t, up), -1.0, 1.0);
    let flat = t - up * s;
    let l = length(flat);
    if (l < 1e-6) { return t; }
    // Turned up by the lift, as `lifted_mu`: `asin` only finds the lift.
    let a = turned_by(s, l, refraction_lift(height, elevation_of(s)));
    return flat / l * a.y + up * a.x;
}

// The share of light left along a ray to the top of the air; from above
// the air, along the line to where it enters it — all of it for a line
// that misses it. `LutAtmosphere::transmittance`.
fn transmittance(height: f32, mu: f32) -> vec3f {
    var h = height;
    var m = mu;
    if (height > atmosphere.shape.y) {
        let t = air_entry(height, mu);
        if (t < 0.0) { return vec3f(1.0); }
        let top = LUT_RADIUS + atmosphere.shape.y;
        m = clamp(((LUT_RADIUS + height) * mu + t) / top, -1.0, 1.0);
        h = atmosphere.shape.y;
    }
    return transmittance_bilinear(transmittance_uv(h, m)).rgb;
}

// How much of a body's disc, of angular radius `rho`, stands over the
// horizon from `height`, its centre at zenith cosine `mu`: `body_visible`.
fn body_visible(height: f32, mu: f32, rho: f32) -> f32 {
    let h = max(height, 0.0);
    let r = LUT_RADIUS + h;
    let horizon = -sqrt(h * (2.0 * LUT_RADIUS + h)) / r;
    let over = asin(clamp(mu, -1.0, 1.0)) - asin(horizon);
    return smoothstep(-rho, rho, over);
}

// How much of the sun's disc stands over the horizon: `sun_visible`.
fn sun_visible(height: f32, mu_s: f32) -> f32 {
    return body_visible(height, mu_s, SUN_ANGULAR_RADIUS);
}

fn sunlight(height: f32, mu_s: f32) -> vec3f {
    return transmittance(height, mu_s) * sun_visible(height, mu_s);
}

// A body's light at `height` — the sun's or the Moon's, per unit of it
// outside the air — its centre at zenith cosine `mu`, its disc of angular
// radius `rho` cut by the horizon: each body by its own size.
fn body_light(height: f32, mu: f32, rho: f32) -> vec3f {
    return transmittance(height, mu) * body_visible(height, mu, rho);
}

// The sky's light on level ground at `height`, the light at zenith cosine
// `mu_s`, per unit of it outside the air: `LutAtmosphere::level_irradiance`.
fn level_irradiance(height: f32, mu_s: f32) -> vec3f {
    let x = vec2f(clamp(mu_s * 0.5 + 0.5, 0.0, 1.0), sqrt(clamp(height / atmosphere.shape.y, 0.0, 1.0)));
    return irradiance_bilinear(uv_from_unit(x, IRRADIANCE_SIZE)).rgb;
}

fn multi_scattering(height: f32, mu_s: f32) -> vec3f {
    let x = vec2f(clamp(mu_s * 0.5 + 0.5, 0.0, 1.0), clamp(height / atmosphere.shape.y, 0.0, 1.0));
    return multi_scattering_bilinear(uv_from_unit(x, MULTI_SCATTERING_SIZE)).rgb;
}

fn rayleigh_phase(c: f32) -> f32 {
    return 3.0 / (16.0 * ATMOSPHERE_PI) * (1.0 + c * c);
}

fn mie_phase(c: f32) -> f32 {
    let g = atmosphere.mie.w;
    let g2 = g * g;
    return 3.0 / (8.0 * ATMOSPHERE_PI) * (1.0 - g2) * (1.0 + c * c)
        / ((2.0 + g2) * pow(max(1.0 + g2 - 2.0 * g * c, 1e-6), 1.5));
}

struct AirRay {
    inscattered: vec3f,
    transmittance: vec3f,
}

// The phases of one light along one ray, its weight — 1 for the sun, the
// Moon's share of it for the Moon, 0 for none — its colour against the
// sun's, and its disc's angular radius, which its horizon is cut by.
struct Light {
    rayleigh: f32,
    mie: f32,
    weight: f32,
    radius: f32,
    colour: vec3f,
}

fn light_along(c: f32, weight: f32, radius: f32) -> Light {
    var l: Light;
    l.rayleigh = rayleigh_phase(c);
    l.mie = mie_phase(c);
    l.weight = weight;
    l.radius = radius;
    l.colour = vec3f(1.0);
    return l;
}

// The Moon's light against the sun's, in its own colour: its strength
// times its colour at the sun's luminance.
// The veil `veil` drawn over ground the air lets `through` of (the
// luminance of its transmittance), ground of a tenth's reflectance there
// shining `ground`: under a bound `bound` (0: none) held softly under that
// many times `ground` where the ground is seen, and let go by 1 − T^p, `p`
// the release's power. The CPU's twin is `tuile_atmosphere::veil`.
fn veil_over_ground(veil: vec3f, through: f32, ground: f32, bound: f32, release: f32) -> vec3f {
    var strength = 0.0;
    if (bound > 0.0) { strength = 1.0 / bound; }
    let x = strength * dot(veil, REC709_LUMA) / max(ground, 1e-30);
    let held = 1.0 / sqrt(1.0 + x * x);
    let let_go = 1.0 - pow(clamp(through, 0.0, 1.0), max(release, 0.0));
    return veil * (held + (1.0 - held) * let_go);
}

fn moonlight() -> vec3f {
    return atmosphere.moon.w * atmosphere.moon_colour.xyz;
}

// What one light scatters towards the eye at a point, per unit of path:
// its beam where the air's refraction shows it from that point
// (`lifted_mu`), read at the lifted elevation. Its multiple scattering is
// the light of the air all round the point, lit where the light is lifted
// by less: read at the true elevation, as the ground's sky is
// (`ground_lights`). The phase (`l`) stays the true direction's: the angle
// moves by the lift, under a degree, where the phases are smooth.
fn source(m: Medium, height: f32, mu: f32, l: Light) -> vec3f {
    if (l.weight == 0.0) { return vec3f(0.0); }
    let light = body_light(height, lifted_mu(height, mu), l.radius);
    let multi = multi_scattering(height, mu);
    return (m.rayleigh * l.rayleigh * light + vec3f(m.mie * l.mie) * light
        + (m.rayleigh + vec3f(m.mie)) * multi) * l.weight * l.colour;
}

// One step of a march, integrated as Hillaire does: the sources over the
// step's own extinction, exact however long the step. Two lights, the sun
// and the Moon, through one air.
fn air_step(ray: ptr<function, AirRay>, height: f32, mu_s: f32, mu_m: f32, sun: Light, moon: Light, dt: f32) {
    let m = medium(height);
    let gathered = source(m, height, mu_s, sun) + source(m, height, mu_m, moon);
    let e = max(m.extinction, vec3f(1e-12));
    let step = exp(-e * dt);
    (*ray).inscattered += (*ray).transmittance * gathered * (vec3f(1.0) - step) / e;
    (*ray).transmittance *= step;
}

// The air between the eye and `p`, eye-relative: what it lets through of
// the ground and what it adds, in the model's units, the sun's light and
// the Moon's together. From above the air, from where the path enters it;
// from high up, more steps and bunched towards the ground, where the air
// is.
fn air_between(p: vec3f) -> AirRay {
    var ray: AirRay;
    ray.inscattered = vec3f(0.0);
    ray.transmittance = vec3f(1.0);
    let length_ = length(p);
    if (length_ <= 0.0) { return ray; }
    let d = p / length_;
    let sun_dir = atmosphere.sun.xyz;
    let moon_dir = atmosphere.moon.xyz;
    let sun = light_along(dot(d, sun_dir), 1.0, SUN_ANGULAR_RADIUS);
    var moon = light_along(dot(d, moon_dir), atmosphere.moon.w, atmosphere.moon_disc.w);
    moon.colour = atmosphere.moon_colour.xyz;
    let o = -atmosphere.centre.xyz;
    let eye_height = length(o) - atmosphere.centre.w;
    let t0 = max(air_entry(eye_height, dot(normalize(o), d)), 0.0);
    if (t0 >= length_) { return ray; }
    let high = eye_height > AERIAL_HIGH;
    var steps = u32(atmosphere.tuning.y);
    if (high) { steps = u32(atmosphere.tuning.z); }
    let span = length_ - t0;
    var t_prev = 0.0;
    for (var i = 0u; i < steps; i++) {
        var a = (f32(i) + 0.5) / f32(steps);
        var b = (f32(i) + 1.0) / f32(steps);
        if (high) {
            a = 1.0 - (1.0 - a) * (1.0 - a);
            b = 1.0 - (1.0 - b) * (1.0 - b);
        }
        let dt = (b * span) - t_prev;
        t_prev = b * span;
        let x = o + d * (t0 + a * span);
        let r = length(x);
        air_step(&ray, r - atmosphere.centre.w, dot(x, sun_dir) / r, dot(x, moon_dir) / r, sun, moon, dt);
    }
    return ray;
}

// The zenith cosine over the tables' planet (LUT_RADIUS) of a line of
// sight from `height` over the frame's sphere (radius `centre.w`, the
// ground drawn) at zenith cosine `mu`: the one whose lowest point stands
// as high over the tables' ground as the line's over the sphere's. The air
// a line grazes is then the air over the ground it grazes, so that the
// limb drawn stands on the globe drawn — not sixteen kilometres under it,
// where the two radii part — at every height alike, and the identity
// where the radii are one. `hillaire::lut_mu`.
fn lut_mu(height: f32, mu: f32) -> f32 {
    let h = max(height, 0.0);
    let s = sqrt(max(1.0 - mu * mu, 0.0));
    // How far under the eye's distance the line passes, without
    // cancellation: (R + h)(1 − s).
    let drop = (atmosphere.centre.w + h) * mu * mu / (1.0 + s);
    let one_minus = min(drop / (LUT_RADIUS + h), 1.0);
    let m = sqrt(max(one_minus * (2.0 - one_minus), 0.0));
    return select(m, -m, mu < 0.0);
}

// The unit `n` with its zenith cosine from `up` turned by `lut_mu`, its
// azimuth kept.
fn lut_direction(n: vec3f, up: vec3f, height: f32) -> vec3f {
    let mu = dot(n, up);
    let flat_n = n - up * mu;
    let l = length(flat_n);
    if (l < 1e-12) { return n; }
    let m = lut_mu(height, mu);
    return flat_n / l * sqrt(max(1.0 - m * m, 0.0)) + up * m;
}

// Where a ray from radius `r` at zenith cosine `mu` meets the ground, or a
// negative number.
fn ground_distance(r: f32, mu: f32, height: f32) -> f32 {
    let c = height * (2.0 * LUT_RADIUS + height);
    let disc = r * r * mu * mu - c;
    if (mu >= 0.0 || disc < 0.0) { return -1.0; }
    // The near root as the product of the roots over the far one: no
    // cancellation, so an eye on the ground meets it at once rather than
    // a rounding short of it.
    return c / (-r * mu + sqrt(disc));
}

// The sky seen from `height` along `dir` under one light along `light`,
// all unit in a frame whose z is up: `LutAtmosphere::sky_radiance`, without
// the light's disc, per unit of that light, whose disc's angular radius is
// `radius`. From above the air, from where the ray enters it, and nothing
// for a ray that misses it. Steps spread quadratically; the ground, met,
// lit and seen.
fn sky_radiance(height: f32, dir: vec3f, light: vec3f, radius: f32) -> vec3f {
    let entry = air_entry(height, dir.z);
    if (entry < 0.0) { return vec3f(0.0); }
    var origin = vec3f(0.0, 0.0, LUT_RADIUS + max(height, 0.0));
    var d = dir;
    var l = light;
    var h = max(height, 0.0);
    if (entry > 0.0) {
        // Moved to the entry, and the frame turned so that z is up there.
        let start = origin + dir * entry;
        let up = normalize(start);
        var axis = vec3f(0.0, 1.0, 0.0);
        if (abs(up.y) > 0.9) { axis = vec3f(1.0, 0.0, 0.0); }
        let east = normalize(cross(axis, up));
        let north = cross(up, east);
        d = vec3f(dot(dir, east), dot(dir, north), dot(dir, up));
        l = vec3f(dot(light, east), dot(light, north), dot(light, up));
        h = atmosphere.shape.y;
        origin = vec3f(0.0, 0.0, LUT_RADIUS + h);
    }
    let r = LUT_RADIUS + h;
    let mu = d.z;
    let top = LUT_RADIUS + atmosphere.shape.y;
    let ground = ground_distance(r, mu, h);
    let disc = (top - r) * (top + r) + r * r * mu * mu;
    var t_max = max(-r * mu + sqrt(max(disc, 0.0)), 0.0);
    if (ground >= 0.0) { t_max = ground; }
    var ray: AirRay;
    ray.inscattered = vec3f(0.0);
    ray.transmittance = vec3f(1.0);
    let one = light_along(dot(d, l), 1.0, radius);
    let none = light_along(0.0, 0.0, radius);
    var t_prev = 0.0;
    for (var s = 0u; s < SKY_STEPS; s++) {
        let a = (f32(s) + 0.3) / f32(SKY_STEPS);
        let b = (f32(s) + 1.0) / f32(SKY_STEPS);
        let t = t_max * a * a;
        let t_next = t_max * b * b;
        let dt = t_next - t_prev;
        t_prev = t_next;
        let x = origin + d * t;
        let pr = length(x);
        air_step(&ray, pr - LUT_RADIUS, dot(x, l) / pr, 0.0, one, none, dt);
    }
    if (ground >= 0.0) {
        let x = origin + d * t_max;
        let up = normalize(x);
        let mu_s = lifted_mu(0.0, dot(up, l));
        ray.inscattered += ray.transmittance * body_light(0.0, mu_s, radius) * max(mu_s, 0.0)
            * atmosphere.shape.z / ATMOSPHERE_PI;
    }
    return ray.inscattered;
}

// The sky-view table's parametrisation (Hillaire 2020 §5.3): across, the
// cosine of the azimuth from the sun, `1 − 2u²`; down, the zenith angle,
// the horizon at the middle and the rows bunched towards it on both sides.
// `sky_view_direction` and `sky_view_uv` are each other's inverse, and
// `hillaire::sky_view_*` their twins.
fn sky_view_direction(unit: vec2f, height: f32) -> vec2f {
    let h = max(height, 0.0);
    let r = LUT_RADIUS + h;
    let beta = acos(clamp(sqrt(h * (2.0 * LUT_RADIUS + h)) / r, -1.0, 1.0));
    let zenith_horizon = ATMOSPHERE_PI - beta;
    var theta: f32;
    if (unit.y < 0.5) {
        let k = 1.0 - 2.0 * unit.y;
        theta = zenith_horizon * (1.0 - k * k);
    } else {
        let k = 2.0 * unit.y - 1.0;
        theta = zenith_horizon + beta * k * k;
    }
    // (cosine of the zenith angle, cosine of the azimuth from the sun)
    return vec2f(cos(theta), 1.0 - 2.0 * unit.x * unit.x);
}

fn sky_view_uv(height: f32, mu: f32, cos_azimuth: f32) -> vec2f {
    let h = max(height, 0.0);
    let r = LUT_RADIUS + h;
    let beta = acos(clamp(sqrt(h * (2.0 * LUT_RADIUS + h)) / r, -1.0, 1.0));
    let zenith_horizon = ATMOSPHERE_PI - beta;
    let theta = acos(clamp(mu, -1.0, 1.0));
    var y: f32;
    if (theta < zenith_horizon) {
        y = 0.5 * (1.0 - sqrt(max(1.0 - theta / zenith_horizon, 0.0)));
    } else {
        y = 0.5 + 0.5 * sqrt(max((theta - zenith_horizon) / beta, 0.0));
    }
    let x = sqrt(clamp(0.5 - 0.5 * cos_azimuth, 0.0, 1.0));
    return uv_from_unit(vec2f(x, y), SKY_VIEW_SIZE);
}

// The direction `d` (any length) from the frame's eye as the sky-view
// table of the light along `light` indexes it.
fn sky_view_uv_of(d: vec3f, light: vec3f) -> vec2f {
    let up = atmosphere.up.xyz;
    let n = normalize(d);
    let mu = dot(n, up);
    let flat_d = n - up * mu;
    let sun = light;
    let flat_s = sun - up * dot(sun, up);
    var c = 1.0;
    let ld = dot(flat_d, flat_d);
    let ls = dot(flat_s, flat_s);
    if (ld > 1e-12 && ls > 1e-12) { c = dot(flat_d, flat_s) * inverseSqrt(ld * ls); }
    return sky_view_uv(atmosphere.sun.w, mu, c);
}

// The lights over a ground point at `height`, up `up`, in the renderer's
// units, whatever its facing: level ground's sky light, under the sun and
// the Moon, the night floor on it; and the sun's and the Moon's light
// through the air above it, before the cosine of a facing.
//
// Each body's beam comes down where the air's refraction shows the body
// from the point (`lifted_towards`): along that direction, through the air
// of a straight line at that elevation — the line the bent one stays close
// to. The sky's light is read at the body's true elevation: it is scattered
// by the air above, where the body is lifted by less, and that air's
// own light is the air's to answer for, not the ground's.
struct GroundLights {
    level: vec3f,
    sun: vec3f,
    moon: vec3f,
    to_sun: vec3f,
    to_moon: vec3f,
}

fn ground_lights(height: f32, up: vec3f) -> GroundLights {
    let sun_dir = lifted_towards(atmosphere.sun.xyz, up, height);
    let moon_dir = lifted_towards(atmosphere.moon.xyz, up, height);
    let g = atmosphere.ground.xyz;
    var l: GroundLights;
    l.to_sun = sun_dir;
    l.to_moon = moon_dir;
    l.level = g * level_irradiance(height, dot(up, atmosphere.sun.xyz)) + atmosphere.added.xyz;
    l.sun = g * sunlight(height, dot(up, sun_dir));
    l.moon = vec3f(0.0);
    if (atmosphere.moon.w > 0.0) {
        l.level += g * level_irradiance(height, dot(up, atmosphere.moon.xyz)) * moonlight();
        l.moon = g * body_light(height, dot(up, moon_dir), atmosphere.moon_disc.w) * moonlight();
    }
    return l;
}

// The light a ground point under `lights` is lit by, facing `normal`, in
// the renderer's units: its own sun and Moon through the air above it and
// its own sky — the frame's harmonic scaled by how its level ground's sky
// stands against the frame's — the night floor on all of it. `lit` takes
// the sun's share a shadow leaves.
fn ground_own_light(lights: GroundLights, normal: vec3f, frame_sky: vec3f, lit: f32) -> vec3f {
    var direct = lights.sun * max(dot(normal, lights.to_sun), 0.0) * lit;
    if (atmosphere.moon.w > 0.0) {
        direct += lights.moon * max(dot(normal, lights.to_moon), 0.0);
    }
    let ratio = lights.level / max(atmosphere.level_ref.xyz, vec3f(1e-30));
    let sky = max(frame_sky, vec3f(0.0)) * ratio;
    return sky + direct;
}

// `ground_own_light`, never less than the least light: what the ground is
// drawn by.
fn ground_light_of(lights: GroundLights, normal: vec3f, frame_sky: vec3f, lit: f32) -> vec3f {
    return max(ground_own_light(lights, normal, frame_sky, lit), atmosphere.least.xyz);
}

// The light a ground fragment at `height`, up `up`, facing `normal`, is lit
// by: `ground_light_of` the lights over it.
fn ground_light(height: f32, up: vec3f, normal: vec3f, frame_sky: vec3f, lit: f32) -> vec3f {
    return ground_light_of(ground_lights(height, up), normal, frame_sky, lit);
}

// A camera's point-spread function, as a share of a source's light per
// steradian at `theta` radians from it and azimuth `phi` about it: an
// energy-conserving core and halo — two normalised Lorentzian rings,
// ∫ θ₀ / (2π (θ² + θ₀²)^{3/2}) dΩ = 1 — holding 4 % and 1 % of the light,
// the core drawn into a faint six-pointed star (a six-bladed iris).
fn glare_ring(theta: f32, t0: f32) -> f32 {
    return t0 / (2.0 * ATMOSPHERE_PI * pow(theta * theta + t0 * t0, 1.5));
}

fn glare_psf(theta: f32, phi: f32) -> f32 {
    let star = 1.0 + 0.5 * pow(abs(cos(3.0 * phi)), 64.0) * exp(-theta / 0.08);
    return 0.04 * glare_ring(theta, 0.026) * star + 0.01 * glare_ring(theta, 0.1);
}

// The glare along the unit `n` from a source along `s` whose light is
// `light` (an irradiance, the model's units), the camera's frame given by
// `right` and `up` for the star's azimuth.
fn glare_of(n: vec3f, s: vec3f, light: vec3f, right: vec3f, up: vec3f) -> vec3f {
    let c = clamp(dot(n, s), -1.0, 1.0);
    if (c <= 0.0) { return vec3f(0.0); }
    let theta = acos(c);
    let off = n - s * c;
    let phi = atan2(dot(off, up), dot(off, right));
    // A lens sees its glare fade to nothing at the edge of its field: the
    // far wings tapered by cos², so no line is drawn ninety degrees off.
    return light * glare_psf(theta, phi) * c * c * atmosphere.discs.z;
}

// The star table's layout: `stars.rs`, whose constants these are.
const STAR_CELLS: u32 = 32u;
const STAR_TABLE_WIDTH: u32 = 256u;
const STAR_INDEX_TEXELS: u32 = 6144u;
const STAR_ENTRY_FIRST: u32 = 6198u;
const STAR_REACH: f32 = 0.008726646;
const SUN_V: f32 = -26.76;

fn star_texel(i: u32) -> vec4f {
    return textureLoad(star_table, vec2u(i % STAR_TABLE_WIDTH, i / STAR_TABLE_WIDTH), 0);
}

// The cell of the table's cube the unit `c` falls in: `stars::cell_of`.
fn star_cell(c: vec3f) -> u32 {
    let a = abs(c);
    var face = 0u;
    var major = 0.0;
    var uv = vec2f(0.0);
    if (a.x >= a.y && a.x >= a.z) {
        face = select(1u, 0u, c.x > 0.0); major = a.x; uv = c.yz;
    } else if (a.y >= a.z) {
        face = select(3u, 2u, c.y > 0.0); major = a.y; uv = c.xz;
    } else {
        face = select(5u, 4u, c.z > 0.0); major = a.z; uv = c.xy;
    }
    let n = f32(STAR_CELLS);
    let q = clamp(floor((uv / major * 0.5 + 0.5) * n), vec2f(0.0), vec2f(n - 1.0));
    return face * STAR_CELLS * STAR_CELLS + u32(q.y) * STAR_CELLS + u32(q.x);
}

// Whether the sun's or the Moon's disc, as drawn, stands before the unit
// `n`: a star or a planet behind it is hidden. Chords, not angles: an
// arccosine near one has no digits left in f32.
fn behind_a_disc(n: vec3f) -> bool {
    let sun_rho = SUN_ANGULAR_RADIUS * max(atmosphere.discs.x, 0.0);
    let to_sun = n - atmosphere.sun.xyz;
    if (dot(to_sun, to_sun) < 4.0 * sin(0.5 * sun_rho) * sin(0.5 * sun_rho)) { return true; }
    if (atmosphere.moon.w > 0.0) {
        let moon_rho = atmosphere.moon_disc.w * max(atmosphere.discs.y, 0.0);
        let to_moon = n - atmosphere.moon.xyz;
        if (dot(to_moon, to_moon) < 4.0 * sin(0.5 * moon_rho) * sin(0.5 * moon_rho)) { return true; }
    }
    return false;
}

// The stars and the planets along the unit `n` — the direction the light
// comes from — in the model's units (per unit of the sun's irradiance
// outside the air), `sigma` the radius of a star's image in radians (about
// a pixel). The Bright Star Catalogue (`stars.rs`): each star's irradiance
// from its magnitude, 10^(−0.4 (V − V☉)), its colour a black body's of its
// B−V in units of the sun's, its image a Gaussian of unit integral —
// energy-conserving wherever it falls on the pixels — and all of it
// through the air before it along the pixel's own line of sight `sight`,
// the same transmittance the sun's light comes through. Never switched
// off: by day a star is a few millionths of the sky's light in its pixel
// and the camera's response alone decides whether it shows. Hidden by the
// sun's and the Moon's discs; by the planet, along a line of sight that
// meets it as `sky_seen` has it — the transmittance table is not nought under
// the horizon, where it reads its grazing row — and by the terrain by
// being drawn over it.
fn stars_seen(n: vec3f, sight: vec3f, sigma: f32) -> vec3f {
    if (sigma <= 0.0 || behind_a_disc(n)) { return vec3f(0.0); }
    let h = max(atmosphere.sun.w, 0.0);
    let up = atmosphere.up.xyz;
    if (ground_distance(LUT_RADIUS + h, dot(lut_direction(sight, up, h), up), h) >= 0.0) {
        return vec3f(0.0);
    }
    let c = vec3f(dot(atmosphere.stars_x.xyz, n), dot(atmosphere.stars_y.xyz, n), dot(atmosphere.stars_z.xyz, n));
    let cell = star_texel(star_cell(c));
    let first = STAR_ENTRY_FIRST + u32(cell.x);
    let count = u32(cell.y);
    let k = 1.0 / (2.0 * sigma * sigma);
    var sum = vec3f(0.0);
    for (var i = 0u; i < count; i++) {
        let star = star_texel(first + i);
        let d = c - star.xyz;
        let d2 = dot(d, d);
        if (d2 > STAR_REACH * STAR_REACH) { continue; }
        let code = u32(star.w);
        let v = f32(code % 1024u) * 0.01 - 2.0;
        let irradiance = exp2(-0.4 * (v - SUN_V) * 3.321928);
        sum += star_texel(STAR_INDEX_TEXELS + code / 1024u).rgb * (irradiance * exp(-d2 * k));
    }
    // The planets, by the same rule: points of light, their places in the
    // Earth's frame.
    for (var p = 0u; p < 6u; p++) {
        let planet = atmosphere.planets[p];
        let d = n - planet.xyz;
        let d2 = dot(d, d);
        if (planet.w > 0.0 && d2 <= STAR_REACH * STAR_REACH) {
            sum += atmosphere.planet_colours[p].rgb * (planet.w * exp(-d2 * k));
        }
    }
    let mu = dot(atmosphere.up.xyz, sight);
    return sum * (k / ATMOSPHERE_PI) * transmittance(atmosphere.sun.w, mu);
}

// The night lights' luminance at a geodetic longitude and latitude
// (radians): the whole Earth's coarse picture, and inside the fine window
// the window's, blended into the coarse over the coarse picture's last
// texel inside the window's edge — one continuous picture, no seam. Each
// part is sampled no nearer its edge than half a texel, so that the
// filtering never reaches into the other.
fn night_lit(lon: f32, lat: f32) -> f32 {
    let size = vec2f(textureDimensions(night_lights_lut));
    let half = 0.5 / size;
    let atlas = atmosphere.night_atlas;
    let u = lon / (2.0 * ATMOSPHERE_PI) + 0.5;
    let v = 0.5 - lat / ATMOSPHERE_PI;
    let coarse = textureSampleLevel(
        night_lights_lut, lut_sampler,
        clamp(vec2f(u, v) * atlas.xy, half, atlas.xy - half), 0.0,
    ).r;
    let window = atmosphere.night_window;
    if (window.z <= 0.0) { return coarse; }
    let east = lon - window.x;
    let s = (east - floor(east / (2.0 * ATMOSPHERE_PI)) * 2.0 * ATMOSPHERE_PI) / window.z;
    let t = (window.y - lat) / window.w;
    if (s < 0.0 || s > 1.0 || t < 0.0 || t > 1.0) { return coarse; }
    let fine = textureSampleLevel(
        night_lights_lut, lut_sampler,
        vec2f(
            clamp(s * atlas.z, half.x, atlas.z - half.x),
            clamp(atlas.y + t * atlas.w, atlas.y + half.y, atlas.y + atlas.w - half.y),
        ), 0.0,
    ).r;
    // How far inside the window's edge, in the coarse picture's texels; a
    // window all the way round has no east or west edge.
    let coarse_texel = ATMOSPHERE_PI / (atlas.y * size.y);
    let across = select(min(s, 1.0 - s) * window.z, 1e9, window.z >= 2.0 * ATMOSPHERE_PI - 1e-6);
    let inside = min(across, min(t, 1.0 - t) * window.w) / coarse_texel;
    return mix(coarse, fine, smoothstep(0.0, 1.0, inside));
}

// The quadratic smooth maximum's own coefficient: `towns.rs`'s
// `SMOOTH_MAX_QUADRATIC`.
const SMOOTH_MAX_QUADRATIC: f32 = 4.0;

// The brightest town's level and how much of a town shows, `towns.rs`'s
// twins: the level a smooth maximum of the least light's share and the
// look's own (exactly the larger away from where they meet); the passage a
// smoothstep over the stops of the ground's own light over the night floor
// — both pre-exposed alike, so it sits at one place on the globe whatever
// the exposure.
fn town_light(lit: f32, own: vec3f) -> vec3f {
    let towns = atmosphere.towns;
    let share = towns.law.y * max(dot(atmosphere.least.xyz, REC709_LUMA), 1e-30);
    let level = smooth_max(share, towns.law.x, towns.rounding.x);
    let floor = max(dot(atmosphere.added.xyz, REC709_LUMA), 1e-30);
    let stops = log2(max(dot(own, REC709_LUMA), 1e-30) / floor);
    let half = towns.law.w / 2.0;
    let fade = 1.0 - step_or_smooth(towns.law.z - half, towns.law.z + half, stops);
    return towns.colour.xyz * (pow(max(lit, 0.0), towns.colour.w) * level * fade);
}

// `a` and `b`'s larger, rounded over `width` on either side of where they
// meet: `towns.rs`'s `smooth_max`, its coefficient its own.
fn smooth_max(a: f32, b: f32, width: f32) -> f32 {
    let m = max(a, b);
    if (width <= 0.0) { return m; }
    let h = max(width - abs(a - b), 0.0);
    return m + h * h / (SMOOTH_MAX_QUADRATIC * width);
}

// `smoothstep`, and a step where its edges meet (WGSL leaves that
// undefined): `towns.rs`'s `smoothstep`.
fn step_or_smooth(e0: f32, e1: f32, x: f32) -> f32 {
    if (e1 <= e0) { return select(1.0, 0.0, x < e0); }
    return smoothstep(e0, e1, x);
}

// The light of towns at night at `p` (eye-relative), in the renderer's
// units, from the night-lights map (a geographic grid, row 0 at the north
// pole), over ground whose own light, unclamped, is `own`: towns come on as
// it falls towards the night floor, and are gone where the sun reaches.
fn city_light(p: vec3f, own: vec3f) -> vec3f {
    if (atmosphere.earth.w == 0.0) { return vec3f(0.0); }
    let x = p - atmosphere.earth.xyz;
    let lon = atan2(x.y, x.x);
    // Geocentric to geodetic: the tangent over 1 − e².
    let lat = atan(x.z / (length(x.xy) * (1.0 - 0.00669438)));
    return town_light(night_lit(lon, lat), own);
}

