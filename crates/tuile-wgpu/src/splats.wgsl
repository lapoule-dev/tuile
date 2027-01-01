// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//
// Gaussian splats: each splat an ellipse facing the screen, drawn from one
// instance and six corners, placed as the ground's vertices are.
//
// The ellipse is the splat's own 3D gaussian seen through the camera. Its
// covariance in the world, `R S Sᵀ Rᵀ`, is carried into the picture by the
// affine approximation of the projection — the Jacobian of the perspective
// divide at the splat's centre — and the 2×2 that comes out is the ellipse
// the quad covers and the fragment shader falls off inside.
//
// Depth is TESTED and not WRITTEN. Tested, so the ground in front of a field
// hides it: that is the whole of terrain occlusion, and it costs nothing.
// Not written, so splats do not hide each other — they are blended back to
// front, and a splat that wrote depth would cut the ones behind it.

struct ViewUniform {
    view_proj: mat4x4f,
}
@group(0) @binding(0) var<uniform> view: ViewUniform;

// The tile's uniform, as the ground reads it.
struct TileUniform {
    model: mat4x4f,
    stitch: vec4f,
    fine: vec4f,
}
@group(1) @binding(0) var<uniform> tile: TileUniform;

// The frame's own, which the point pass has no need of:
//   view:    the world-to-camera matrix, for the Jacobian.
//   picture: x, y the picture's size in pixels; z, w the focal length in
//            pixels along each axis.
//   law:     x the dilation added to the covariance's diagonal, in pixels
//            squared, so that a splat smaller than a pixel still shows;
//            y how far out the quad reaches, in standard deviations;
//            z the most pixels across a splat may be drawn.
struct SplatsFrame {
    view: mat4x4f,
    picture: vec4f,
    law: vec4f,
}
@group(2) @binding(0) var<uniform> frame: SplatsFrame;

struct VsIn {
    @builtin(vertex_index) corner: u32,
    @location(0) position: vec3f,
    @location(1) colour: vec4f,
    @location(2) scale: vec3f,
    @location(3) rotation: vec4f,
}

struct VsOut {
    @builtin(position) clip: vec4f,
    @location(0) colour: vec4f,
    // Where in the ellipse this fragment is, in standard deviations along
    // each of the ellipse's own two axes: the fall-off reads its length.
    @location(1) offset: vec2f,
}

fn srgb_to_linear(c: vec3f) -> vec3f {
    return select(pow((c + 0.055) / 1.055, vec3f(2.4)), c / 12.92, c <= vec3f(0.04045));
}

// The rotation a unit quaternion (x, y, z, w) stands for, as a matrix whose
// columns are the splat's own axes.
fn turn_of(q: vec4f) -> mat3x3f {
    let x = q.x; let y = q.y; let z = q.z; let w = q.w;
    return mat3x3f(
        vec3f(1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y)),
        vec3f(2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)),
        vec3f(2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)),
    );
}

@vertex
fn vs_splats(in: VsIn) -> VsOut {
    let world = vec4f((tile.model * vec4f(in.position, 1.0)).xyz + tile.fine.xyz, 1.0);
    let centre = view.view_proj * world;
    var out: VsOut;
    out.colour = vec4f(srgb_to_linear(in.colour.rgb), in.colour.a);
    out.offset = vec2f(0.0);

    // Behind the eye: collapsed to nothing rather than smeared across the
    // picture by a Jacobian that divides by a depth of zero.
    let camera = (frame.view * world).xyz;
    let depth = -camera.z;
    if (depth <= 0.0 || centre.w <= 0.0) {
        out.clip = vec4f(0.0, 0.0, 2.0, 1.0);
        return out;
    }

    // The covariance in the world: the splat's axes, each as long as its
    // own scale.
    let basis = turn_of(in.rotation);
    let m = mat3x3f(
        basis[0] * in.scale.x,
        basis[1] * in.scale.y,
        basis[2] * in.scale.z,
    );
    let sigma = m * transpose(m);

    // Into the picture. `w` is the rotation the camera applies; `j` the
    // Jacobian of the perspective divide at this depth, in pixels.
    let w_mat = mat3x3f(frame.view[0].xyz, frame.view[1].xyz, frame.view[2].xyz);
    let fx = frame.picture.z;
    let fy = frame.picture.w;
    // The camera looks down −z, so the divide is by −z and the signs follow.
    let j = mat3x3f(
        vec3f(fx / depth, 0.0, 0.0),
        vec3f(0.0, fy / depth, 0.0),
        vec3f(fx * camera.x / (depth * depth), fy * camera.y / (depth * depth), 0.0),
    );
    let t = j * w_mat;
    let projected = t * sigma * transpose(t);

    // The 2×2, with the dilation on its diagonal: a splat narrower than a
    // pixel is widened to one rather than dropped, which is the difference
    // between a thin field and a field full of holes.
    let dilate = frame.law.x;
    let a = projected[0][0] + dilate;
    let b = projected[1][0];
    let c = projected[1][1] + dilate;

    // Its two axes, in pixels: the eigenvectors of a symmetric 2×2, found
    // in closed form. `root` is real because the matrix is symmetric.
    let mid = 0.5 * (a + c);
    let root = sqrt(max(mid * mid - (a * c - b * b), 0.0));
    let l1 = mid + root;
    let l2 = mid - root;
    let s1 = sqrt(max(l1, 0.0));
    let s2 = sqrt(max(l2, 0.0));
    // How far out the quad reaches, in standard deviations, capped so that
    // one enormous splat near the eye cannot cost the whole picture's fill
    // rate. The cap shortens the *reach*, not the quad alone: a quad cut
    // short while the fragments still believed they spanned the full reach
    // would fall off too fast and leave the splat with a hard edge.
    let reach = frame.law.y;
    let reach1 = min(reach, frame.law.z / max(s1, 1e-6));
    let reach2 = min(reach, frame.law.z / max(s2, 1e-6));
    let r1 = reach1 * s1;
    let r2 = reach2 * s2;
    // The major axis' direction. When b is zero the matrix is already
    // diagonal and the axes are the picture's own.
    var major = normalize(vec2f(b, l1 - a));
    if (abs(b) < 1e-9) {
        major = select(vec2f(0.0, 1.0), vec2f(1.0, 0.0), a >= c);
    }
    let minor = vec2f(-major.y, major.x);

    // Two triangles over a square from (−1, −1) to (1, 1), as the points
    // pass draws them.
    let i = in.corner;
    let x = select(-1.0, 1.0, i == 1u || i == 2u || i == 4u);
    let y = select(-1.0, 1.0, i == 2u || i == 4u || i == 5u);
    let px = major * (x * r1) + minor * (y * r2);
    // Pixels into clip units, times w so the perspective divide undoes it.
    let half = px / (0.5 * frame.picture.xy) * centre.w;
    out.clip = centre + vec4f(half.x, half.y, 0.0, 0.0);
    // How far out this corner is, in standard deviations.
    out.offset = vec2f(x * reach1, y * reach2);
    return out;
}

@fragment
fn fs_splats(in: VsOut) -> @location(0) vec4f {
    // The gaussian itself, at this fragment's distance from the centre.
    let d2 = dot(in.offset, in.offset);
    let fall = exp(-0.5 * d2);
    let alpha = in.colour.a * fall;
    if (alpha < 1.0 / 255.0) {
        discard;
    }
    // Premultiplied: the blend is (1, 1 − src alpha), which is what a field
    // ordered back to front composites with.
    return vec4f(in.colour.rgb * alpha, alpha);
}
