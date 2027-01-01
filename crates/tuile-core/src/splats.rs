// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A field of 3D Gaussian splats: what `KHR_gaussian_splatting` describes,
//! decoded and ready to draw.
//!
//! The extension is ratified and rides on a glTF mesh primitive whose mode is
//! `POINTS`, so a field is placed exactly as a [`DecodedPoints`] cloud or a
//! `DecodedMesh` is: means in the tile's local frame, relative to the
//! content's `local_origin_ecef`, never in raw ECEF f32.
//!
//! Three things in here are worth reading before the code.
//!
//! **The point cloud is a field, not a code path.** A field does not sit
//! beside the cloud it degrades to: it *hangs off* it. The content a tile
//! hands over carries a [`DecodedPoints`] as it always did, and that cloud
//! carries the field ([`DecodedPoints::splats`]) for a consumer that knows
//! what to do with it. A consumer that cannot draw ellipses — a terminal, a
//! device without the capability, a frame before this field's first order
//! has been computed — reads the cloud it already understands and draws
//! *something*. No branch anywhere can produce nothing, which is what the
//! extension itself asks for:
//!
//! > If this extension is not supported, implementations are expected to
//! > follow the base glTF specification and thus render the splat primitive
//! > as a point cloud.
//!
//! **Degree-0 spherical harmonics are kept as coefficients, not as a
//! colour.** The colour is `sh0 * 0.282095 + 0.5`, and a consumer that
//! relights the field has to act before that bias, not after it.
//!
//! **The higher degrees stay quantised.** As `f32` they are 108 to 540 bytes
//! a splat, nine times the rest of it, for a contribution that is a specular
//! sheen. They are carried as the signed bytes a compressed source stores and
//! dequantised where they are evaluated.

use glam::Vec3;

use crate::points::{linear_to_srgb, DecodedPoints};

/// The normalisation constant of the zeroth-order real spherical harmonic,
/// `½·√(1/π)`, as `KHR_gaussian_splatting` tabulates it.
pub const SH_C0: f32 = 0.282_094_79;

/// The bias the training's forward pass applies to the zeroth-order
/// component, and which reconstruction applies again.
pub const SH_BIAS: f32 = 0.5;

/// What a field's reconstructed colours are in, as the extension's
/// `colorSpace` property states it. Both values are display-referred: the
/// field was trained for a screen, not for a scene's radiance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplatColourSpace {
    /// `srgb_rec709_display`: BT.709 sRGB, display-referred.
    SrgbRec709Display,
    /// `lin_rec709_display`: BT.709 linear, display-referred.
    LinRec709Display,
}

/// The spherical-harmonic coefficients above degree 0, as a compressed source
/// stores them: one signed byte a channel, dequantised by `b / 128`.
///
/// A compressed source writes the same number unsigned and centred on 128;
/// the two are the same byte read two ways, and the signed reading is the one
/// that needs no constant at the point of use.
///
/// Laid out lowest degree first, order `m` ascending within a degree, and the
/// three colour channels adjacent — the order the extension states and the
/// order every compressed stream uses, so no transposition is needed on the
/// way in or out.
// `PartialEq` without `Eq`, as `DecodedSplats` is and for the same reason:
// the turn below is four floats, and a float has no total equality.
#[derive(Debug, Clone, PartialEq)]
pub struct SphericalHarmonics {
    /// 1, 2 or 3. A degree is all or nothing, and every lower degree is
    /// present: the extension forbids a partial one.
    pub degree: u8,
    /// `coefficients_per_splat(degree) * 3` values a splat, splat after
    /// splat.
    pub coefficients: Vec<i8>,
    /// The turn that carries the frame these coefficients were written in
    /// into the frame the means and the rotations are in, as a unit
    /// quaternion `(x, y, z, w)`. Identity when the two are the same frame.
    ///
    /// The extension says the coefficients "SHOULD be transformed by the
    /// rotation component of the global transformation matrix of the glTF
    /// node". Turning a band of real spherical harmonics is a Wigner
    /// rotation — a 3×3, a 5×5 and a 7×7 built per field — and turning the
    /// *direction* the other way gives the same colour for one quaternion
    /// conjugation a splat. So the coefficients are left as written and the
    /// turn is carried here, to be undone where they are read.
    pub frame: [f32; 4],
}

impl SphericalHarmonics {
    /// How many coefficients one splat carries above degree 0 at `degree`:
    /// 3 at degree 1, 8 at degree 2, 15 at degree 3 — `(degree+1)² - 1`.
    pub const fn coefficients_per_splat(degree: u8) -> usize {
        let d = degree as usize + 1;
        d * d - 1
    }

    /// Values a splat: three channels a coefficient.
    pub const fn values_per_splat(&self) -> usize {
        Self::coefficients_per_splat(self.degree) * 3
    }

    /// How many splats these coefficients cover. Zero for a degree of zero,
    /// which carries no coefficient above degree 0 and so divides by nothing.
    pub fn len(&self) -> usize {
        self.coefficients
            .len()
            .checked_div(self.values_per_splat())
            .unwrap_or(0)
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A field of 3D Gaussian splats, render-ready.
///
/// Built once, at decode. The three derived figures — [`Self::centre`],
/// [`Self::radius`] and [`Self::extent`] — are what the ordering's staleness
/// rule reads, so that the rule is a function of the data and not of a
/// constant somebody tuned.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSplats {
    /// The means, f32, relative to the content's `local_origin_ecef`, as a
    /// `DecodedMesh`'s vertices are.
    pub means: Vec<[f32; 3]>,
    /// Unit quaternions in the glTF order (x, y, z, w). The extension
    /// guarantees they are normalised, so a consumer uses them as they are.
    pub rotations: Vec<[f32; 4]>,
    /// The spread along the local principal axes, linear and never negative,
    /// metres in the local frame.
    pub scales: Vec<[f32; 3]>,
    /// Already post-sigmoid, in `0..=1`: ready for blending, with nothing
    /// further to apply.
    pub opacities: Vec<f32>,
    /// The degree-0 coefficients — not a colour. See the module's note.
    pub sh0: Vec<[f32; 3]>,
    /// Degrees 1 to 3, when the source carries them.
    pub sh_rest: Option<SphericalHarmonics>,
    /// What the reconstructed colours are in.
    pub colour_space: SplatColourSpace,
    /// The centre of the means' own bounds, local frame.
    pub centre: [f32; 3],
    /// The distance from [`Self::centre`] to the furthest mean, metres. Zero
    /// for a field of one splat, and for an empty one.
    pub radius: f32,
    /// What one splat of this field spans, metres: the mean over the field of
    /// each splat's largest scale. The ordering's staleness rule compares a
    /// depth error against it, because an order that is wrong by less than one
    /// splat's own size cannot change which splat covers a pixel.
    pub extent: f32,
}

impl DecodedSplats {
    /// How many splats.
    pub fn len(&self) -> usize {
        self.means.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.means.is_empty()
    }

    /// What the decoded copy holds in memory, bytes. The cloud this field
    /// hangs off charges itself: see [`DecodedPoints::byte_size`], which adds
    /// this to its own.
    pub fn byte_size(&self) -> usize {
        self.means.len() * 12
            + self.rotations.len() * 16
            + self.scales.len() * 12
            + self.opacities.len() * 4
            + self.sh0.len() * 12
            + self.sh_rest.as_ref().map_or(0, |s| s.coefficients.len())
    }

    /// The colour one splat reconstructs to from its degree-0 coefficients
    /// alone: `sh0 * 0.282095 + 0.5`, clamped, in the field's own colour
    /// space. The view-dependent degrees add to it; this is the diffuse part
    /// and the whole of it when no higher degree is carried.
    pub fn diffuse_colour(&self, splat: usize) -> [f32; 3] {
        self.sh0[splat].map(|c| (c * SH_C0 + SH_BIAS).clamp(0.0, 1.0))
    }

    /// The colour one splat shows along `direction`, the vector **from the
    /// eye to the splat's mean** as the extension defines it, in the frame
    /// the means are in.
    ///
    /// The degree-0 term is the diffuse part and the bands above it are the
    /// view-dependent part; together they are the colour, biased by 0.5 and
    /// clamped once at the end. Clamping at the end rather than at the
    /// degree-0 term is the whole point: a trained cloud's degree-0 term is
    /// wider than the screen on purpose, and the bands are what bring it
    /// back for the direction the splat was fitted along.
    ///
    /// `direction` need not be normalised. A direction of no length — a
    /// splat at the eye — has no band to evaluate and is given the diffuse
    /// colour, because a splat that came out `NaN` is a hole in the picture.
    pub fn colour_towards(&self, splat: usize, direction: [f32; 3]) -> [f32; 3] {
        let Some(sh) = self.sh_rest.as_ref().filter(|sh| splat < sh.len()) else {
            // No bands, or fewer splats' worth of them than the field has
            // means: the diffuse colour, never an index past the end.
            return self.diffuse_colour(splat);
        };
        let Some(towards) = Vec3::from_array(direction).try_normalize() else {
            return self.diffuse_colour(splat);
        };
        // Into the frame the coefficients were written in, by undoing the
        // turn that carried the means out of it.
        let frame = glam::Quat::from_array(sh.frame);
        let d = frame.inverse() * towards;

        let mut colour = Vec3::from_array(self.sh0[splat]) * SH_C0;
        let band = |k: usize| -> Vec3 {
            let at = splat * sh.values_per_splat() + k * 3;
            Vec3::new(
                f32::from(sh.coefficients[at]),
                f32::from(sh.coefficients[at + 1]),
                f32::from(sh.coefficients[at + 2]),
            ) / 128.0
        };

        // The real spherical harmonics with the Condon–Shortley phase, as
        // `KHR_gaussian_splatting` tabulates them in its Appendix A. The
        // coefficients come lowest degree first, order ascending within a
        // degree, which is the order they are written in.
        let (x, y, z) = (d.x, d.y, d.z);
        colour += band(0) * (-0.488_602_51 * y);
        colour += band(1) * (0.488_602_51 * z);
        colour += band(2) * (-0.488_602_51 * x);

        if sh.degree >= 2 {
            let (xx, yy, zz) = (x * x, y * y, z * z);
            colour += band(3) * (1.092_548_4 * x * y);
            colour += band(4) * (-1.092_548_4 * y * z);
            colour += band(5) * (0.315_391_57 * (2.0 * zz - xx - yy));
            colour += band(6) * (-1.092_548_4 * x * z);
            colour += band(7) * (0.546_274_2 * (xx - yy));

            if sh.degree >= 3 {
                colour += band(8) * (-0.590_043_6 * y * (3.0 * xx - yy));
                colour += band(9) * (2.890_611_4 * x * y * z);
                colour += band(10) * (-0.457_045_8 * y * (4.0 * zz - xx - yy));
                colour += band(11) * (0.373_176_33 * z * (2.0 * zz - 3.0 * xx - 3.0 * yy));
                colour += band(12) * (-0.457_045_8 * x * (4.0 * zz - xx - yy));
                colour += band(13) * (1.445_305_7 * z * (xx - yy));
                colour += band(14) * (-0.590_043_6 * x * (xx - 3.0 * yy));
            }
        }

        colour.to_array().map(|c| (c + SH_BIAS).clamp(0.0, 1.0))
    }

    /// Builds the point cloud a field degrades to: one point a splat, at its
    /// mean, coloured by its diffuse colour and its opacity.
    ///
    /// `DecodedPoints::colours` holds sRGB-encoded RGB with a linear alpha, so
    /// a field whose colour space is linear is encoded on the way in and one
    /// that is already sRGB is not. The extension says the same thing about
    /// its own `COLOR_0` fallback, from the other side: `COLOR_0` is linear
    /// per core glTF, so a display-sRGB field has to be decoded to fill it.
    pub fn point_cloud(
        means: &[[f32; 3]],
        sh0: &[[f32; 3]],
        opacities: &[f32],
        colour_space: SplatColourSpace,
        spacing: f32,
    ) -> DecodedPoints {
        debug_assert_eq!(means.len(), sh0.len(), "one coefficient triple a splat");
        debug_assert_eq!(means.len(), opacities.len(), "one opacity a splat");
        let colours = sh0
            .iter()
            .zip(opacities)
            .map(|(c0, a)| {
                let rgb = c0.map(|c| (c * SH_C0 + SH_BIAS).clamp(0.0, 1.0));
                let encoded = match colour_space {
                    SplatColourSpace::SrgbRec709Display => rgb,
                    SplatColourSpace::LinRec709Display => {
                        rgb.map(|c| linear_to_srgb(f64::from(c)) as f32)
                    }
                };
                [
                    byte(encoded[0]),
                    byte(encoded[1]),
                    byte(encoded[2]),
                    byte(*a),
                ]
            })
            .collect();
        DecodedPoints {
            positions: means.to_vec(),
            colours: Some(colours),
            normals: None,
            columns: Vec::new(),
            spacing,
            // A splat's opacity is meant to be blended, always.
            translucent: true,
            // Filled by the caller, which holds the field this stands for.
            splats: None,
        }
    }

    /// The centre, radius and extent of a field, from its own means and
    /// scales. Derived, never stated: a source gives no such figures, and the
    /// staleness rule must not depend on one somebody chose.
    pub fn bounds_of(means: &[[f32; 3]], scales: &[[f32; 3]]) -> ([f32; 3], f32, f32) {
        if means.is_empty() {
            return ([0.0; 3], 0.0, 0.0);
        }
        let mut lo = means[0];
        let mut hi = means[0];
        for m in means {
            for a in 0..3 {
                lo[a] = lo[a].min(m[a]);
                hi[a] = hi[a].max(m[a]);
            }
        }
        let centre = [
            midpoint(lo[0], hi[0]),
            midpoint(lo[1], hi[1]),
            midpoint(lo[2], hi[2]),
        ];
        let c = Vec3::from_array(centre);
        let radius = means
            .iter()
            .map(|m| (Vec3::from_array(*m) - c).length())
            .fold(0.0f32, f32::max);
        let extent = if scales.is_empty() {
            0.0
        } else {
            let total: f32 = scales
                .iter()
                .map(|s| s[0].max(s[1]).max(s[2]))
                .filter(|s| s.is_finite())
                .sum();
            total / scales.len() as f32
        };
        (centre, radius, extent)
    }
}

/// The midpoint of two coordinates, computed so that two means far from the
/// origin do not add to an infinity on the way.
fn midpoint(lo: f32, hi: f32) -> f32 {
    lo + (hi - lo) * 0.5
}

/// A normalised value as the byte a colour carries.
fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[cfg(test)]
#[path = "splats_tests.rs"]
mod tests;
