// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// One imagery layer, blended over what is already there.
//
// The GPU half of `imagery_layer_table`, and it lives beside it because the
// two are one contract: the packing, the empty-coverage sentinel and the
// masking rule have to agree exactly, and a renderer that disagrees loses its
// sharpest layers in silence.
//
// That contract used to be checked by a test that read the backend's `.wgsl`
// file with a regular expression. Adjacency is a better check than a regex.
//
// Depends on nothing but its arguments — no bindings, no globals. Reading the
// table out of a binding is the one thing a backend cannot share, so it is the
// one thing left to the backend.

/// Blends one imagery layer over what is already there.
///
/// Branch-free on purpose, twice over. The coverage test is `step` rather than
/// an `if` because a discarded layer must still not diverge the control flow
/// `textureSample` sits in; and an *unused* slot needs no test of its own,
/// because it carries an empty coverage rectangle and so masks itself out. That
/// is why the sampler reads a 1×1 white texture in unused slots rather than
/// nothing: it costs a guaranteed cache hit and keeps this straight-line.
fn blend_layer(
    dst: vec4f,
    tex: texture_2d<f32>,
    samp: sampler,
    uv: vec2f,
    coverage: vec4f,
    placement: vec4f,
    opacity: f32,
) -> vec4f {
    return blend_layer_biased(dst, tex, samp, uv, coverage, placement, opacity, 0.0);
}

/// [`blend_layer`], the layer read `bias` mip levels coarser than the
/// footprint asks: a host blurs what a photograph taken from above cannot
/// show, a cliff it saw edge on.
fn blend_layer_biased(
    dst: vec4f,
    tex: texture_2d<f32>,
    samp: sampler,
    uv: vec2f,
    coverage: vec4f,
    placement: vec4f,
    opacity: f32,
    bias: f32,
) -> vec4f {
    // The fragment is the tile's, so its place is in the tile's own uv
    // square, edges included, whatever the rasteriser hands over.
    //
    // Under multisampling it hands over something else along every edge. A
    // pixel the triangle covers only in part still runs one fragment, its
    // inputs interpolated at the pixel's *centre* — and that centre lies
    // outside the triangle, so the uv arrives extrapolated past 0 or 1 by up
    // to half a pixel's footprint: a thousandth of a tile seen from a
    // kilometre, far more towards the horizon, ten times and more what
    // `EDGE_REACH` was sized for (an interpolation ULP). Every mask answered
    // zero together and the samples that pixel covered took the bare base
    // colour: a dotted light hairline along every tile edge, the same on
    // every backend. Clamped, the fragment is back on the edge it belongs to,
    // where the layers that reach it meet; inside the tile nothing changes.
    let inside = clamp(uv, vec2f(0.0), vec2f(1.0));
    let above = step(coverage.xy, inside);
    let below = step(inside, coverage.zw);
    let mask = above.x * above.y * below.x * below.y;
    // Outside the coverage rectangle this reads past the layer's own edge and
    // the clamping sampler smears it — which never shows, because that is
    // exactly where the mask is zero.
    let texel = textureSampleBias(tex, samp, inside * placement.zw + placement.xy, bias);
    // `opacity` is the layer's crossfade weight (`tuile_core::fade::weight`):
    // 1 for every layer but a drape fading in over the one it replaces, on
    // the same surface. At 1 the arithmetic is the one this function always
    // had, operation for operation: a product by one is exact.
    //
    // `w` accumulates how much of a layer actually covered this fragment —
    // a count of whole layers, outside a fade. It costs one add and it is
    // the only way to tell, at a pixel, "no imagery reached here" from
    // "imagery reached here and is dark" — the two look identical and have
    // nothing in common. `DIAGNOSTIC_COVERAGE` reads it, and a later pass
    // takes it as its alpha.
    return vec4f(
        mix(dst.rgb, texel.rgb, mask * texel.a * opacity),
        dst.a + mask * opacity,
    );
}

/// One slot, read out of the bound table.
///
/// The globals live here rather than inside [`blend_layer`] on purpose: reading
/// a binding is the one thing a second backend cannot share, so it is the one
