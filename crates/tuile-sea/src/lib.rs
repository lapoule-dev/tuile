// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]
//!
//! # The field
//!
//! A host states a [`SeaField`]: an anchor the waves are laid about, a sea
//! state (`swell`, 0 calm to 6 heavy), the bearing the waves travel towards,
//! whether breaking crests foam, a time, and the colour of deep water. The
//! waves are laid in the east-north-up frame at the anchor, so that they
//! stay put in the world as the camera moves and never see a large
//! coordinate; the anchor is a shot's, stated once for it, because moving it
//! moves every crest.
//!
//! # The time
//!
//! `time` is seconds from an epoch of the host's choosing, small: a film's
//! frame over its rate, a viewer's clock from when the sea was first shown.
//! The dispersion of each train, `ω t`, is folded into its phase on the CPU
//! in f64 ([`WaveTable::phases_at`]), so that the shader only ever adds
//! `k · (dir · p)`; the slow drifts of the noise take the time itself, which
//! f32 carries for hours.
//!
//! # What a renderer does with it
//!
//! Prepend [`wgsl_bindings`] (the `Sea` uniform at the group and binding of
//! its choosing), then [`WGSL`]. For a fragment the mask says is water:
//! `sea_enu(world − anchor)` is the metric position, `sea_surface` the
//! normal, crests and foam at the pixel's footprint, `sea_reflection` the
//! line of sight reflected and the Fresnel share — the renderer looks the
//! sky up along it, its own way — and `sea_compose` the colour and its
//! opacity over the imagery under it.

use glam::DVec3;

/// How many wave trains the table holds: what the uniform carries.
#[cfg(feature = "wgpu")]
pub mod gpu;

pub const WAVES: usize = 16;
/// The longest trains, which also break into foam and would displace a
/// surface: the first ones of the table.
pub const LONG_WAVES: usize = 10;

/// A stated sea.
#[derive(Debug, Clone, PartialEq)]
pub struct SeaField {
    /// The waves' origin, ECEF metres: the east-north-up frame there is
    /// what the waves are laid in. A shot's own, stated once for it.
    pub anchor: DVec3,
    /// The sea state, 0 (calm) to 6 (heavy): mostly a longer and steeper
    /// swell, the ripples on it growing much less.
    pub swell: f64,
    /// The bearing the waves travel towards, degrees clockwise from north.
    pub wind_bearing_deg: f64,
    /// Whether breaking crests leave foam.
    pub lips: bool,
    /// Seconds from the host's epoch; small.
    pub time: f64,
    /// Deep water's colour, display-linear: what the body hands over to
    /// past a hundred metres of depth, and what stands in where the
    /// imagery knows no colour.
    pub deep: [f32; 3],
    /// How far the wind's far-field mark is taken, 0 (a plain sea) to 1:
    /// gust streaks long along the wind and slicks between them, which
    /// shade the water, the sky it mirrors, the sun's glitter and where
    /// the whitecaps gather — a texture that survives any pixel footprint,
    /// so a sea seen from far is never one even nappe.
    pub gusts: f64,
}

impl SeaField {
    /// The colour of deep water the POC settled on.
    pub const DEEP: [f32; 3] = [0.010, 0.075, 0.160];
    /// The gusts' strength the POC settled on.
    pub const GUSTS: f64 = 0.7;

    /// A moderate sea about `anchor`: swell 1, travelling north, foaming,
    /// at its epoch.
    pub fn at(anchor: DVec3) -> Self {
        Self {
            anchor,
            swell: 1.0,
            wind_bearing_deg: 0.0,
            lips: true,
            time: 0.0,
            deep: Self::DEEP,
            gusts: Self::GUSTS,
        }
    }

    /// Whether there is anything to draw: a sea of no state, or one that
    /// cannot be placed, is nothing.
    pub fn is_empty(&self) -> bool {
        self.swell.is_nan()
            || self.swell <= 0.0
            || !self.swell.is_finite()
            || !self.anchor.is_finite()
    }

    /// The field's frame: unit east, north and up at the anchor, ECEF.
    /// The sphere's vertical, which stands a fraction of a degree from the
    /// ellipsoid's — nothing a wave shows.
    pub fn frame(&self) -> [DVec3; 3] {
        let up = self.anchor.try_normalize().unwrap_or(DVec3::Z);
        let east = DVec3::Z.cross(up).try_normalize().unwrap_or(DVec3::X);
        let north = up.cross(east);
        [east, north, up]
    }
}

/// The wave trains of a sea state: what the surface is a sum of.
///
/// Built once per state from the swell and the bearing, the way the proof
/// of concept built them: wavelengths on an uneven ladder from
/// `80 √max(1, swell)` m down to 2.4 m, directions spread about the
/// bearing, each train's steepness `a k` growing with the swell — the long
/// ones more than the short — and from the whole a few numbers the shader
/// normalises by.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveTable {
    /// Per train: direction east, direction north, wavenumber `k`
    /// (radians a metre), amplitude (metres).
    pub waves: [[f32; 4]; WAVES],
    /// Per train: its phase at the epoch, radians.
    pub phases: [f64; WAVES],
    /// The horizontal pinch of the crests, kept below where they would
    /// fold.
    pub chop: f32,
    /// The summed steepness of the long trains: what the breaking measure
    /// is normalised by.
    pub foam_norm: f32,
    /// The breaking threshold, lower on a heavier sea.
    pub foam_th: f32,
    /// How strong the wind chop riding on the swell is.
    pub ripple: f32,
    /// A typical crest height, metres: what the light through the crests
    /// is scaled by.
    pub crest_norm: f32,
    /// How high over the mean level the crests reach, metres: what a
    /// camera stays above.
    pub clearance: f64,
}

impl WaveTable {
    /// The table of a sea state travelling towards `wind_bearing_deg`.
    pub fn build(swell: f64, wind_bearing_deg: f64) -> Self {
        let wind = wind_bearing_deg.to_radians();
        let s = swell.max(0.0);
        let big = s.max(1.0);
        let longest = 80.0 * big.sqrt();
        let shortest = 2.4;
        let mut waves = [[0.0f32; 4]; WAVES];
        let mut phases = [0.0f64; WAVES];
        let (mut long_steep, mut long_amp) = (0.0f64, 0.0f64);
        for (i, wave) in waves.iter_mut().enumerate() {
            let t = i as f64 / (WAVES - 1) as f64;
            // Keeps the wavelengths off a regular ladder.
            let uneven = ((i as f64 * 0.754_877_666_2) % 1.0) * 2.0 - 1.0;
            let length = longest * (shortest / longest).powf(t) * (1.0 + 0.22 * uneven);
            let k = std::f64::consts::TAU / length;
            // The steepness `a k` of the calm sea, and how the state gains it.
            let base = 0.026 + 0.030 * t;
            let gain = if s <= 1.0 { s } else { s.powf(0.75 - 0.60 * t) };
            let steep = base * gain;
            // A low-discrepancy spread of directions about the bearing.
            let jitter = ((i as f64 * 0.618_033_988_75) % 1.0) * 2.0 - 1.0;
            let angle = wind + jitter * (0.38 + 0.80 * t);
            // A bearing is clockwise from north: east is its sine.
            *wave = [
                angle.sin() as f32,
                angle.cos() as f32,
                k as f32,
                (steep / k) as f32,
            ];
            phases[i] = i as f64 * 1.731;
            if i < LONG_WAVES {
                long_steep += steep;
                long_amp += steep / k;
            }
        }
        Self {
            waves,
            phases,
            chop: (0.8 / long_steep.max(1e-6)).min(1.0) as f32,
            foam_norm: long_steep.max(1e-6) as f32,
            foam_th: if s < 1.0 {
                0.56 + 0.4 * (1.0 - s)
            } else {
                0.56 - 0.20 * ((s - 1.0) / 4.0).min(1.0)
            } as f32,
            ripple: ((s * 2.0).min(1.0) * (1.0 + 0.12 * s.min(4.0))) as f32,
            crest_norm: (0.45 * long_amp).max(0.4) as f32,
            clearance: 2.0 + 0.7 * long_amp,
        }
    }

    /// Each train's phase at `time`: its own at the epoch, less what its
    /// dispersion `ω = √(g k)` has run through — in f64, wrapped, so that
    /// an hour of sea costs the shader nothing in precision.
    pub fn phases_at(&self, time: f64) -> [f32; WAVES] {
        let mut out = [0.0f32; WAVES];
        for (i, phase) in out.iter_mut().enumerate() {
            let k = f64::from(self.waves[i][2]);
            let omega = (9.81 * k).sqrt();
            *phase = (self.phases[i] - omega * time).rem_euclid(std::f64::consts::TAU) as f32;
        }
        out
    }
}

/// The view a sea is drawn from: what the renderer's f32 positions are
/// from, and where the eye is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeaView {
    /// The render origin, ECEF.
    pub origin: DVec3,
    /// The eye, ECEF.
    pub eye: DVec3,
}

/// The field and its waves as a shader reads them: `Sea` in [`WGSL`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SeaUniform {
    /// The field's frame, ECEF directions; w unused.
    pub east: [f32; 4],
    pub north: [f32; 4],
    pub up: [f32; 4],
    /// The anchor from the render origin; w: 1 when there is a sea to draw.
    pub anchor: [f32; 4],
    /// Time (seconds from the epoch), the swell's gain (1: the table
    /// carries the state), the chop, whether crests foam.
    pub params: [f32; 4],
    /// The foam normalisation, the breaking threshold, the ripple, a
    /// typical crest height.
    pub foam: [f32; 4],
    /// Deep water's colour; w: how many trains the shader sums.
    pub look: [f32; 4],
    /// x: the gusts' strength ([`SeaField::gusts`]); the rest unused.
    pub wind: [f32; 4],
    pub waves: [[f32; 4]; WAVES],
    /// The phases at the time, four a row.
    pub phases: [[f32; 4]; WAVES / 4],
}

impl Default for SeaUniform {
    /// No sea: `anchor.w` is 0 and a shader draws nothing of it.
    fn default() -> Self {
        Self {
            east: [1.0, 0.0, 0.0, 0.0],
            north: [0.0, 1.0, 0.0, 0.0],
            up: [0.0, 0.0, 1.0, 0.0],
            anchor: [0.0; 4],
            params: [0.0, 1.0, 1.0, 0.0],
            foam: [1.0, 1.0, 0.0, 1.0],
            look: [
                SeaField::DEEP[0],
                SeaField::DEEP[1],
                SeaField::DEEP[2],
                WAVES as f32,
            ],
            wind: [0.0; 4],
            waves: [[0.0; 4]; WAVES],
            phases: [[0.0; 4]; WAVES / 4],
        }
    }
}

impl SeaUniform {
    /// Packs `field` seen from `view`, summing `trains` of its table (at
    /// most [`WAVES`]; fewer on a device where fragments are dear). The
    /// anchor's offset is taken in f64 and only then narrowed. An empty
    /// field packs as no sea.
    pub fn of(field: &SeaField, view: &SeaView, trains: u32) -> Self {
        if field.is_empty() {
            return Self::default();
        }
        let table = WaveTable::build(field.swell, field.wind_bearing_deg);
        let [east, north, up] = field.frame();
        let v4 = |v: DVec3, w: f32| {
            let v = v.as_vec3();
            [v.x, v.y, v.z, w]
        };
        let phases = table.phases_at(field.time);
        let mut rows = [[0.0f32; 4]; WAVES / 4];
        for (row, chunk) in rows.iter_mut().zip(phases.as_chunks::<4>().0) {
            *row = *chunk;
        }
        Self {
            east: v4(east, 0.0),
            north: v4(north, 0.0),
            up: v4(up, 0.0),
            anchor: v4(field.anchor - view.origin, 1.0),
            params: [
                field.time as f32,
                1.0,
                table.chop,
                f32::from(u8::from(field.lips)),
            ],
            foam: [
                table.foam_norm,
                table.foam_th,
                table.ripple,
                table.crest_norm,
            ],
            look: [
                field.deep[0],
                field.deep[1],
                field.deep[2],
                trains.clamp(1, WAVES as u32) as f32,
            ],
            wind: [field.gusts.clamp(0.0, 1.0) as f32, 0.0, 0.0, 0.0],
            waves: table.waves,
            phases: rows,
        }
    }

    /// Whether this packs a sea at all.
    pub fn is_on(&self) -> bool {
        self.anchor[3] != 0.0
    }
}

/// The uniform's declaration at `group` and `binding`: prepend it, then
/// [`WGSL`], to a stage that draws the sea.
pub fn wgsl_bindings(group: u32, binding: u32) -> String {
    format!(
        "struct Sea {{\n    east: vec4f,\n    north: vec4f,\n    up: vec4f,\n    anchor: vec4f,\n    params: vec4f,\n    foam: vec4f,\n    look: vec4f,\n    wind: vec4f,\n    waves: array<vec4f, {WAVES}>,\n    phases: array<vec4f, {}>,\n}}\n\
         @group({group}) @binding({binding}) var<uniform> sea: Sea;\n",
        WAVES / 4
    )
}

/// The surface: the noise, the trains summed at a footprint, the foam, the
/// reflection and the colour. After [`wgsl_bindings`].
pub const WGSL: &str = include_str!("sea.wgsl");

/// The side of the texture derived for a tile whose mask has a shoreline
/// and wears imagery finer than itself: finer than the mask, because the
/// imagery that decides the waterline is. The budget's
/// ([`tuile_core::budget::cost::SEA_SIDE`]), so what it estimates is what is
/// derived.
pub const DERIVED_SIDE: u32 = tuile_core::budget::cost::SEA_SIDE;
/// The side for a tile with a shoreline whose imagery is no finer than its
/// own level: the mask's own texels, nothing finer to be had
/// ([`tuile_core::budget::cost::SEA_SIDE_COARSE`]).
pub const DERIVED_SIDE_COARSE: u32 = tuile_core::budget::cost::SEA_SIDE_COARSE;
/// The side of the texture derived for a tile that is all water: colour and
/// depth from the imagery, smooth fields, no shoreline to resolve
/// ([`tuile_core::budget::cost::SEA_SIDE_OPEN`]).
pub const DERIVED_SIDE_OPEN: u32 = tuile_core::budget::cost::SEA_SIDE_OPEN;

/// The GPU bytes a texture derived at `side` holds: the budget's estimate
/// ([`tuile_core::budget::cost::sea_cost`]), which the consumer that
/// derives it acknowledges.
pub fn derived_bytes(side: u32) -> usize {
    usize::try_from(tuile_core::budget::cost::sea_cost(side).gpu.0).unwrap_or(usize::MAX)
}
/// In the derivation's bind group: the parameters, the sampler, the
/// imagery's placement table, the tile's mask, the texture written, the
/// baked texture read, what the four neighbours lend, the texture's gain
/// level written, then the imagery slots from [`DERIVE_IMAGERY_BINDING_0`].
pub const DERIVE_PARAMS_BINDING: u32 = 0;
pub const DERIVE_SAMPLER_BINDING: u32 = 1;
pub const DERIVE_TABLE_BINDING: u32 = 2;
pub const DERIVE_MASK_BINDING: u32 = 3;
pub const DERIVE_OUT_BINDING: u32 = 4;
pub const DERIVE_BAKED_BINDING: u32 = 5;
/// What the four neighbours lend, west, east, north, south — a mask, or a
/// sea derived already, whose colour is lent too: the first of four.
pub const DERIVE_NEIGHBOUR_BINDING_0: u32 = 6;
/// The second level of the texture written: at half the side, the gain
/// (`sea_gain_of` in `sea.wgsl`) that matches the tone of the imagery
/// seen through the water to the neighbours' along the edges, as the
/// colour kept in the first level is matched.
pub const DERIVE_GAIN_BINDING: u32 = 10;
/// One counter the derive pass adds to for every water texel it found no
/// colour about — a blank in the picture at the time of the derivation —
/// read back by whoever derived ([`gpu::SeaBlind`]), who derives again a
/// sea that was blind over much of its tile.
pub const DERIVE_BLIND_BINDING: u32 = 11;
pub const DERIVE_IMAGERY_BINDING_0: u32 = 12;

/// Where what a neighbour lends shows the ground past one edge of the
/// tile: the neighbour's own texture whole (`offset` zero, `scale` one),
/// or the quadrant of its parent's that stands in for it. In the texture's
/// uv, v southward.
///
/// What is lent is the neighbour's mask (the coverage in its first
/// channel), or — `derived` — a sea derived over it already (the
/// derivation's own output: colour display bytes, the depth ladder in
/// alpha, 0 on land), whose colour is lent past the edge too, so that the
/// blur of the water's colour does not stop on the edge and the tone is
/// matched across it (`derive.wgsl`, `sea_match_gain`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeaNeighbour {
    pub offset: [f32; 2],
    pub scale: f32,
    pub derived: bool,
}

impl SeaNeighbour {
    /// The neighbour's own mask, whole.
    pub const WHOLE: Self = Self {
        offset: [0.0, 0.0],
        scale: 1.0,
        derived: false,
    };

    /// The quadrant of a parent's mask that holds the tile at `(x, y)` of
    /// the level below it, y counted from the south as terrain tiles are.
    pub fn quadrant_of_parent(x: u64, y: u64) -> Self {
        Self {
            offset: [
                if x % 2 == 1 { 0.5 } else { 0.0 },
                if y % 2 == 1 { 0.0 } else { 0.5 },
            ],
            scale: 0.5,
            derived: false,
        }
    }

    /// The same place, in a sea derived rather than a mask.
    pub fn derived(self) -> Self {
        Self {
            derived: true,
            ..self
        }
    }

    /// The same place, read through a texture that holds the neighbour's
    /// ground at `uv * scale + offset` of its own — the sea of an ancestor's
    /// drape, which a tile standing in for finer ones wears through that
    /// transform.
    pub fn through(self, offset: [f32; 2], scale: f32) -> Self {
        Self {
            offset: [
                self.offset[0] * scale + offset[0],
                self.offset[1] * scale + offset[1],
            ],
            scale: self.scale * scale,
            derived: self.derived,
        }
    }
}

/// What the derivation of one tile's sea texture is told. Mirrors
/// `SeaDerive` in `derive.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SeaDeriveParams {
    /// x the side of the texture derived, texels; y the metres a texel
    /// covers; z the mask's side, texels (1 for a uniform mask); w 1 on the
    /// first batch of imagery, 0 on the ones after.
    pub size: [f32; 4],
    /// x the band about the mask's shoreline the imagery decides in, as a
    /// fraction of the tile — [`Self::BAND`] texels of the mask's grid, or
    /// of a full grid for a uniform mask, which is one texel across and
    /// must not make the band the tile itself; y the stride of the wide
    /// blur, texels; z the farthest ring looked at for the shore, texels;
    /// w unused.
    pub reach: [f32; 4],
    /// What the four neighbours lend, west, east, north, south — past the
    /// tile's u < 0, u > 1, v < 0, v > 1 edges: `[offset.u, offset.v,
    /// scale, kind]`, where the texture bound for that side is read at
    /// `uv * scale + offset`; `kind` 0 where no neighbour was lent, and the
    /// tile's own edge stands for what is past it, 1 for a mask, 2 for a
    /// sea derived, whose colour is lent too.
    pub neighbours: [[f32; 4]; 4],
}

impl SeaDeriveParams {
    /// The band about the mask's shoreline, mask texels either side.
    pub const BAND: f32 = 2.0;
    /// The side of a full mask grid, texels: what the band is measured
    /// against for a uniform mask.
    pub const GRID_SIDE: u32 = 256;
    /// The blur's stride, metres: the proof of concept blurred at its
    /// mosaic's thirty-six metre pixels.
    pub const STRIDE_METRES: f32 = 40.0;
    /// The most texels a stride spans: the blur's reach past the tile's
    /// edge — four strides — stays within what a neighbour lends, a tile
    /// of at least two hundred and fifty-six texels. Clamped lower, the
    /// blur over a fine tile was a fraction of the proof of concept's, and
    /// the water kept the acquisitions' grain and seams.
    pub const STRIDE_TEXELS: f32 = 32.0;
    /// How far the shore is looked for, metres: past it the distance no
    /// longer caps the depth.
    pub const FAR_METRES: f32 = 600.0;

    /// For a texture of `side` texels over a tile `tile_metres` across,
    /// from a mask of `mask_side` texels; `first` on the first batch.
    pub fn of(side: u32, tile_metres: f32, mask_side: u32, first: bool) -> Self {
        let texel = (tile_metres / side as f32).max(1e-3);
        Self {
            size: [
                side as f32,
                texel,
                mask_side as f32,
                f32::from(u8::from(first)),
            ],
            reach: [
                Self::BAND
                    / (if mask_side <= 1 {
                        Self::GRID_SIDE
                    } else {
                        mask_side
                    }) as f32,
                (Self::STRIDE_METRES / texel)
                    .round()
                    .clamp(1.0, Self::STRIDE_TEXELS),
                (Self::FAR_METRES / texel).clamp(4.0, 160.0),
                0.0,
            ],
            neighbours: [[0.0; 4]; 4],
        }
    }

    /// With what the neighbours lend, west, east, north, south.
    pub fn with_neighbours(mut self, neighbours: [Option<SeaNeighbour>; 4]) -> Self {
        for (slot, n) in self.neighbours.iter_mut().zip(neighbours) {
            *slot = match n {
                Some(n) => [
                    n.offset[0],
                    n.offset[1],
                    n.scale,
                    if n.derived { 2.0 } else { 1.0 },
                ],
                None => [0.0; 4],
            };
        }
        self
    }

    /// The side of the texture to derive for `mask`, on a tile wearing
    /// imagery `imagery_finer_by` levels finer than itself: with a shoreline,
    /// [`DERIVED_SIDE`] when the imagery is finer and [`DERIVED_SIDE_COARSE`]
    /// when it is not; [`DERIVED_SIDE_OPEN`] where it is all water; none
    /// where it is all land. The budget's rule
    /// ([`tuile_core::budget::cost::sea_side`]), so its estimate is what is
    /// derived.
    pub fn side_for(mask: &tuile_core::ground::WaterMask, imagery_finer_by: u32) -> Option<u32> {
        mask.water()
            .map(|w| tuile_core::budget::cost::sea_side(w, imagery_finer_by))
    }
}

/// The derivation's shader: its bindings in `group`, with `slots` imagery
/// textures, then its two entry points `sea_bake` and `sea_derive`
/// (`derive.wgsl`). The placement table is packed as
/// [`tuile_core::raster::placement_table`] does.
pub fn derive_wgsl(group: u32, slots: u32) -> String {
    let mut bindings = format!(
        "struct SeaDerive {{\n    size: vec4f,\n    reach: vec4f,\n    neighbours: array<vec4f, 4>,\n}}\n\
         struct SeaDeriveImagery {{\n    layers: array<vec4f, {}>,\n}}\n\
         @group({group}) @binding({DERIVE_PARAMS_BINDING}) var<uniform> derive: SeaDerive;\n\
         @group({group}) @binding({DERIVE_SAMPLER_BINDING}) var derive_samp: sampler;\n\
         @group({group}) @binding({DERIVE_TABLE_BINDING}) var<uniform> derive_imagery: SeaDeriveImagery;\n\
         @group({group}) @binding({DERIVE_MASK_BINDING}) var derive_mask: texture_2d<f32>;\n\
         @group({group}) @binding({DERIVE_OUT_BINDING}) var derive_out: texture_storage_2d<rgba8unorm, write>;\n\
         @group({group}) @binding({DERIVE_BAKED_BINDING}) var derive_baked: texture_2d<f32>;\n\
         @group({group}) @binding({DERIVE_GAIN_BINDING}) var derive_gain: texture_storage_2d<rgba8unorm, write>;\n\
         struct SeaDeriveBlind {{\n    texels: atomic<u32>,\n}}\n\
         @group({group}) @binding({DERIVE_BLIND_BINDING}) var<storage, read_write> derive_blind: SeaDeriveBlind;\n",
        2 * slots.max(1)
    );
    for side in 0..4 {
        bindings.push_str(&format!(
            "@group({group}) @binding({}) var derive_near{side}: texture_2d<f32>;\n",
            DERIVE_NEIGHBOUR_BINDING_0 + side
        ));
    }
    let mut samples = String::new();
    for slot in 0..slots {
        bindings.push_str(&format!(
            "@group({group}) @binding({}) var derive_img{slot}: texture_2d<f32>;\n",
            DERIVE_IMAGERY_BINDING_0 + slot
        ));
        samples.push_str(&format!(
            "    ground = sea_bake_layer(ground, derive_img{slot}, uv, {slot}u, grad);\n"
        ));
    }
    format!(
        "{bindings}\n{}",
        include_str!("derive.wgsl").replace("//#SEA_BAKE_SAMPLES", samples.trim_start())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The depth the ground reads off the picture where the sea texel has
    /// no colour is the one the derivation reads off the imagery: one
    /// function in two shaders that do not share a text.
    #[test]
    fn the_depth_of_a_colour_is_the_same_in_the_derivation_and_the_ground() {
        let of = |wgsl: &str| {
            let at = wgsl
                .find("fn sea_depth_of_colour(")
                .expect("the function is defined");
            let end = wgsl[at..].find("\n}\n").expect("the function ends");
            wgsl[at..at + end].to_owned()
        };
        assert_eq!(
            of(include_str!("sea.wgsl")),
            of(include_str!("derive.wgsl"))
        );
    }

    /// The shore alpha the derivation writes its waterline's ramp about is
    /// the one the ground shaders read the waterline at: one constant in
    /// two shaders that do not share a text.
    #[test]
    fn the_shore_alpha_is_the_same_in_the_derivation_and_the_ground() {
        let of = |wgsl: &str| {
            let at = wgsl
                .find("const SEA_SHORE_ALPHA: f32 = ")
                .expect("the constant is defined");
            wgsl[at..].split(';').next().unwrap().to_owned()
        };
        assert_eq!(
            of(include_str!("sea.wgsl")),
            of(include_str!("derive.wgsl"))
        );
    }

    /// **What is derived is what the budget estimates**: the three sides
    /// are the budget's, and a texture of each holds the estimate's bytes,
    /// an RGBA8 level and the quarter under it for the gain, one level
    /// again for the baked scratch.
    #[test]
    fn the_derived_sizes_are_the_budgets_estimate() {
        use tuile_core::budget::cost::{sea_cost, SEA_SIDE, SEA_SIDE_COARSE, SEA_SIDE_OPEN};
        assert_eq!(
            [DERIVED_SIDE, DERIVED_SIDE_COARSE, DERIVED_SIDE_OPEN],
            [SEA_SIDE, SEA_SIDE_COARSE, SEA_SIDE_OPEN]
        );
        for side in [DERIVED_SIDE, DERIVED_SIDE_COARSE, DERIVED_SIDE_OPEN] {
            let texels = (side as usize) * (side as usize);
            assert_eq!(derived_bytes(side), texels * 4 + texels);
            let cost = sea_cost(side);
            assert_eq!(cost.gpu.0, derived_bytes(side) as u64);
            assert_eq!(cost.transient.0, (texels * 4) as u64, "the baked scratch");
        }
        #[cfg(feature = "wgpu")]
        assert_eq!(gpu::SEA_TEXTURE_FORMAT.block_copy_size(None), Some(4));
    }

    /// The side derived for a mask is the budget's for the water it shows.
    #[test]
    fn the_side_for_a_mask_is_the_budgets() {
        use tuile_core::budget::{cost::sea_side, Water};
        use tuile_core::ground::WaterMask;
        let grid = WaterMask::grid(16, [vec![0u8; 128], vec![255u8; 128]].concat()).unwrap();
        for finer in [0, 1, 3] {
            assert_eq!(
                SeaDeriveParams::side_for(&grid, finer),
                Some(sea_side(Water::Shore, finer))
            );
            assert_eq!(
                SeaDeriveParams::side_for(&WaterMask::Uniform(WaterMask::WATER), finer),
                Some(sea_side(Water::Open, finer))
            );
            assert_eq!(
                SeaDeriveParams::side_for(&WaterMask::Uniform(WaterMask::LAND), finer),
                None
            );
        }
    }

    #[test]
    fn the_derivation_shader_names_every_slot_and_both_passes() {
        let wgsl = derive_wgsl(0, 3);
        for slot in 0..3 {
            assert!(wgsl.contains(&format!("var derive_img{slot}:")));
            assert!(wgsl.contains(&format!("derive_img{slot}, uv, {slot}u")));
        }
        assert!(!wgsl.contains("derive_img3"));
        assert!(wgsl.contains("fn sea_bake("));
        assert!(wgsl.contains("fn sea_derive("));
        for side in 0..4 {
            assert!(wgsl.contains(&format!("var derive_near{side}:")));
        }
        assert!(!wgsl.contains("//#SEA_BAKE_SAMPLES"));
    }

    #[test]
    fn the_parameters_follow_the_texel() {
        use tuile_core::ground::WaterMask;
        // Ten kilometres over 512 texels: twenty metres a texel.
        let p = SeaDeriveParams::of(512, 10_000.0, 256, true);
        assert_eq!(p.size, [512.0, 10_000.0 / 512.0, 256.0, 1.0]);
        assert_eq!(p.neighbours, [[0.0; 4]; 4], "no neighbour lent");
        let p = p.with_neighbours([
            Some(SeaNeighbour::WHOLE),
            None,
            Some(SeaNeighbour::quadrant_of_parent(7, 4)),
            Some(SeaNeighbour::quadrant_of_parent(6, 5)),
        ]);
        assert_eq!(p.neighbours[0], [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(p.neighbours[1], [0.0; 4]);
        // An odd x is the east half; an even y, counted from the south, is
        // the south half, which is the lower half of a mask read v southward.
        assert_eq!(p.neighbours[2], [0.5, 0.5, 0.5, 1.0]);
        assert_eq!(p.neighbours[3], [0.0, 0.0, 0.5, 1.0]);
        // A sea derived lent says so, and the place is read through the
        // transform its wearer wears it by: an ancestor's south-east
        // quadrant, then the west half of that.
        let p = p.with_neighbours([
            Some(SeaNeighbour::WHOLE.derived()),
            Some(
                SeaNeighbour::quadrant_of_parent(7, 4)
                    .through([0.5, 0.5], 0.5)
                    .derived(),
            ),
            None,
            None,
        ]);
        assert_eq!(p.neighbours[0], [0.0, 0.0, 1.0, 2.0]);
        assert_eq!(p.neighbours[1], [0.75, 0.75, 0.25, 2.0]);
        assert_eq!(
            SeaNeighbour::WHOLE.through([0.25, 0.0], 0.5),
            SeaNeighbour {
                offset: [0.25, 0.0],
                scale: 0.5,
                derived: false
            }
        );
        assert_eq!(
            p.reach[1], 2.0,
            "the blur strides two texels of twenty metres"
        );
        assert!(
            (p.reach[0] - 2.0 / 256.0).abs() < 1e-7,
            "the band: two texels of the grid"
        );
        // A uniform mask is one texel across: the band is still two texels
        // of a full grid, not twice the tile.
        let uniform = SeaDeriveParams::of(64, 10_000.0, 1, true);
        assert!((uniform.reach[0] - 2.0 / 256.0).abs() < 1e-7);
        assert!((p.reach[2] - 600.0 / (10_000.0 / 512.0)).abs() < 1e-3);
        // Fine texels: the stride and the reach are clamped.
        let fine = SeaDeriveParams::of(512, 500.0, 256, false);
        assert_eq!(
            fine.reach[1], 32.0,
            "forty metres would be forty-one texels"
        );
        // A tile of the quadtree's fourteenth level, twelve hundred metres
        // over 512 texels: the forty-metre stride itself, seventeen texels.
        let level14 = SeaDeriveParams::of(512, 1_200.0, 256, false);
        assert_eq!(level14.reach[1], 17.0);
        assert_eq!(fine.reach[2], 160.0);
        assert_eq!(fine.size[3], 0.0);
        assert_eq!(
            SeaDeriveParams::side_for(&WaterMask::Uniform(WaterMask::LAND), 2),
            None
        );
        assert_eq!(
            SeaDeriveParams::side_for(&WaterMask::Uniform(WaterMask::WATER), 2),
            Some(DERIVED_SIDE_OPEN)
        );
        let grid = WaterMask::grid(
            16,
            vec![0; 128]
                .into_iter()
                .chain(vec![255; 128])
                .collect::<Vec<u8>>(),
        )
        .expect("a grid");
        assert_eq!(
            SeaDeriveParams::side_for(&grid, 0),
            Some(DERIVED_SIDE_COARSE)
        );
        assert_eq!(SeaDeriveParams::side_for(&grid, 1), Some(DERIVED_SIDE));
        assert_eq!(SeaDeriveParams::side_for(&grid, 3), Some(DERIVED_SIDE));
    }

    fn field() -> SeaField {
        SeaField {
            swell: 2.0,
            wind_bearing_deg: 90.0,
            time: 10.0,
            ..SeaField::at(DVec3::new(4_500_000.0, 100_000.0, 4_450_000.0))
        }
    }

    #[test]
    fn the_frame_is_orthonormal_with_up_along_the_anchor() {
        let f = field();
        let [east, north, up] = f.frame();
        assert!((up - f.anchor.normalize()).length() < 1e-12);
        assert!(east.dot(up).abs() < 1e-12 && north.dot(up).abs() < 1e-12);
        assert!(east.dot(north).abs() < 1e-12);
        assert!(east.z.abs() < 1e-12, "east is level");
        assert!(north.z > 0.0, "north climbs towards the pole");
    }

    #[test]
    fn the_wave_table_is_a_ladder_of_sixteen_from_the_swells_longest_down_to_a_ripple() {
        let table = WaveTable::build(4.0, 0.0);
        let lengths: Vec<f64> = table
            .waves
            .iter()
            .map(|w| std::f64::consts::TAU / f64::from(w[2]))
            .collect();
        // About 80 √4 = 160 m at the top, 2.4 m at the bottom, within the
        // unevenness (±22 %) that keeps them off a regular ladder — so the
        // ladder descends as a whole, not rung by rung.
        assert!((110.0..200.0).contains(&lengths[0]), "{}", lengths[0]);
        assert!(
            (1.8..3.0).contains(&lengths[WAVES - 1]),
            "{}",
            lengths[WAVES - 1]
        );
        assert!(
            lengths.iter().all(|l| (1.8..200.0).contains(l)),
            "{lengths:?}"
        );
        for (i, l) in lengths.iter().enumerate().skip(3) {
            assert!(
                lengths[i - 3] > *l,
                "three rungs down is shorter: {lengths:?}"
            );
        }
        assert!(
            table.waves.iter().all(|w| w[3] > 0.0),
            "every train has a height"
        );
        assert!(table.chop > 0.0 && table.chop <= 1.0);
        assert!(table.clearance > 2.0);
        // A heavier sea foams more readily.
        assert!(WaveTable::build(6.0, 0.0).foam_th < WaveTable::build(1.0, 0.0).foam_th);
    }

    #[test]
    fn a_bearing_of_zero_travels_north_and_ninety_travels_east() {
        let north = WaveTable::build(1.0, 0.0);
        let east = WaveTable::build(1.0, 90.0);
        // The spread about the bearing averages out over the trains.
        let mean = |t: &WaveTable| {
            let (x, y) = t
                .waves
                .iter()
                .fold((0.0, 0.0), |(x, y), w| (x + w[0], y + w[1]));
            (x / WAVES as f32, y / WAVES as f32)
        };
        let (nx, ny) = mean(&north);
        let (ex, ey) = mean(&east);
        assert!(ny > 0.5 && nx.abs() < 0.3, "north: ({nx}, {ny})");
        assert!(ex > 0.5 && ey.abs() < 0.3, "east: ({ex}, {ey})");
    }

    #[test]
    fn phases_fold_the_dispersion_in_f64_and_wrap() {
        let table = WaveTable::build(1.0, 0.0);
        let at_epoch = table.phases_at(0.0);
        let later = table.phases_at(1.0e4);
        for (i, phase) in later.iter().enumerate() {
            assert!((0.0..std::f32::consts::TAU).contains(phase), "{i}: {phase}");
        }
        assert_ne!(at_epoch, later, "the sea moves");
        // The same phase whatever epoch the time is counted from: wrapped,
        // not accumulated.
        let k = f64::from(table.waves[0][2]);
        let period = std::f64::consts::TAU / (9.81 * k).sqrt();
        let a_period_on = table.phases_at(period);
        assert!(
            (a_period_on[0] - at_epoch[0]).abs() < 1e-3,
            "a period brings a train back"
        );
    }

    #[test]
    fn the_uniform_holds_the_field_from_the_render_origin() {
        let f = field();
        let view = SeaView {
            origin: f.anchor + DVec3::new(0.0, 0.0, 5_000.0),
            eye: f.anchor,
        };
        let u = SeaUniform::of(&f, &view, 16);
        assert_eq!(u.anchor, [0.0, 0.0, -5_000.0, 1.0]);
        assert_eq!(u.params[0], 10.0);
        assert_eq!(u.params[3], 1.0, "lips on");
        assert_eq!(u.look[3], 16.0);
        assert!(
            (u.wind[0] - SeaField::GUSTS as f32).abs() < 1e-6,
            "the gusts as stated"
        );
        assert!(u.is_on());
        assert_eq!(SeaUniform::of(&f, &view, 8).look[3], 8.0);
        let plain = SeaField {
            gusts: 0.0,
            ..f.clone()
        };
        assert_eq!(SeaUniform::of(&plain, &view, 8).wind[0], 0.0);
        assert_eq!(
            std::mem::size_of::<SeaUniform>(),
            8 * 16 + WAVES * 16 + (WAVES / 4) * 16
        );
    }

    #[test]
    fn an_empty_field_packs_as_no_sea() {
        let mut f = field();
        f.swell = 0.0;
        assert!(f.is_empty());
        let u = SeaUniform::of(
            &f,
            &SeaView {
                origin: f.anchor,
                eye: f.anchor,
            },
            16,
        );
        assert!(!u.is_on());
        assert!(!SeaUniform::default().is_on());
        assert!(!field().is_empty());
    }

    #[test]
    fn the_bindings_declare_the_uniform_at_the_group_asked() {
        let text = wgsl_bindings(0, 1);
        assert!(text.contains("@group(0) @binding(1) var<uniform> sea: Sea;"));
        assert!(text.contains("waves: array<vec4f, 16>"));
        assert!(text.contains("phases: array<vec4f, 4>"));
        assert!(WGSL.contains("fn sea_surface("));
        assert!(WGSL.contains("fn sea_compose("));
    }
}
