// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Point clouds: the points of a pnts tile, or of a glTF primitive drawn as
//! POINTS, as a content beside the meshes ([`DecodedPoints`]).
//!
//! Placed as a mesh is: every position composed in f64 — the tile's
//! transform, the RTC centre, a glTF node's matrices, a quantized volume's
//! offset — and only then rebased onto the tile's origin and cast to f32.
//! Never a raw ECEF coordinate in an f32.
//!
//! What a point is drawn at is the renderer's, from what this keeps:
//! [`DecodedPoints::spacing`] for a size in metres, the stated colours, and
//! every per-point property as a typed column a consumer can colour by
//! ([`PointColour`]).

use std::sync::Arc;

use glam::{DMat3, DMat4, DVec3};

/// A typed column of numbers, as a source wrote them.
///
/// The core's own vocabulary, and deliberately: it was re-exported from the
/// legacy point tile's parser, which made a format crate the author of a type
/// every consumer of a point cloud reads. A codec converts into this; nothing
/// here knows which format it came from.
#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    I8(Vec<i8>),
    U8(Vec<u8>),
    I16(Vec<i16>),
    U16(Vec<u16>),
    I32(Vec<i32>),
    U32(Vec<u32>),
    F32(Vec<f32>),
    F64(Vec<f64>),
}

impl Values {
    /// Value `i`, widened to f64 (exact for every type but none).
    pub fn get(&self, i: usize) -> Option<f64> {
        match self {
            Values::I8(v) => v.get(i).map(|x| f64::from(*x)),
            Values::U8(v) => v.get(i).map(|x| f64::from(*x)),
            Values::I16(v) => v.get(i).map(|x| f64::from(*x)),
            Values::U16(v) => v.get(i).map(|x| f64::from(*x)),
            Values::I32(v) => v.get(i).map(|x| f64::from(*x)),
            Values::U32(v) => v.get(i).map(|x| f64::from(*x)),
            Values::F32(v) => v.get(i).map(|x| f64::from(*x)),
            Values::F64(v) => v.get(i).copied(),
        }
    }

    /// How many values there are.
    pub fn len(&self) -> usize {
        match self {
            Values::I8(v) => v.len(),
            Values::U8(v) => v.len(),
            Values::I16(v) => v.len(),
            Values::U16(v) => v.len(),
            Values::I32(v) => v.len(),
            Values::U32(v) => v.len(),
            Values::F32(v) => v.len(),
            Values::F64(v) => v.len(),
        }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What one point costs a consumer that uploads it: its position as three
/// f32 and its colour as RGBA8.
pub const POINT_STRIDE: u64 = 16;

/// A point cloud, render-ready: positions in the tile's local frame, as a
/// [`DecodedMesh`](crate::content::DecodedMesh)'s are.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecodedPoints {
    /// f32, relative to the content's `local_origin_ecef`.
    pub positions: Vec<[f32; 3]>,
    /// One colour a point: RGB encoded sRGB, alpha linear. `None` when the
    /// source states none.
    pub colours: Option<Vec<[u8; 4]>>,
    /// One unit vector a point, in the tile's local frame, when the source
    /// states them.
    pub normals: Option<Vec<[f32; 3]>>,
    /// Every per-point property the source carries, one row a point.
    pub columns: Vec<PointColumn>,
    /// The distance between neighbouring points, metres: the tile's
    /// geometric error when it states one, else the cube root of the volume
    /// each point has to itself in the cloud's own bounds
    /// ([`spacing_of`]). What a point is drawn at when its size is in metres.
    pub spacing: f32,
    /// Whether the colours carry an alpha meant to be blended (`RGBA`,
    /// `CONSTANT_RGBA`, a glTF `COLOR_0` of four components).
    pub translucent: bool,
    /// The field of gaussian splats this cloud is the degraded form of, when
    /// the primitive carried `KHR_gaussian_splatting`.
    ///
    /// The field hangs off the cloud rather than sitting beside it because
    /// that is what the extension describes: a splat primitive **is** a
    /// `POINTS` primitive, and a renderer that does not know the extension
    /// is expected to draw it as the point cloud it is. So every consumer
    /// already has something to draw, and one that knows better reads this.
    ///
    /// `None` for every cloud that came from anywhere else — a pnts tile, a
    /// plain glTF point primitive.
    ///
    /// Shared, not owned: the field is the large part of a splat tile, and
    /// a consumer that hands the cloud on (a worker, a wire's decoded side)
    /// must not copy it to do so.
    pub splats: Option<Arc<crate::splats::DecodedSplats>>,
}

/// One per-point property, typed as its source wrote it.
#[derive(Debug, Clone, PartialEq)]
pub struct PointColumn {
    /// As the source names it: a batch-table property's name, a glTF
    /// attribute's (with its leading underscore).
    pub name: Arc<str>,
    /// Values a point: 1 for a scalar, up to 4.
    pub components: u8,
    /// `components` values a point, point after point.
    pub values: Values,
}

/// How a consumer colours points.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum PointColour {
    /// The colours the source states; white where it states none — glTF's
    /// default base colour.
    #[default]
    Stated,
    /// One property's value (its first component) as a grey from black to
    /// white across `range` — the column's own least and greatest values in
    /// the tile when `None`. A cloud without that property keeps its stated
    /// colours: a point is never dropped for it.
    Property {
        name: Arc<str>,
        range: Option<[f64; 2]>,
    },
}

impl DecodedPoints {
    /// How many points.
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// What the decoded copy holds in memory, bytes.
    pub fn byte_size(&self) -> usize {
        let columns: usize = self
            .columns
            .iter()
            .map(|c| c.values.len() * value_size(&c.values))
            .sum();
        self.positions.len() * 12
            + self.colours.as_ref().map_or(0, |c| c.len() * 4)
            + self.normals.as_ref().map_or(0, |n| n.len() * 12)
            + columns
            + self.splats.as_ref().map_or(0, |s| s.byte_size())
    }

    /// The column called `name`, if the cloud carries one.
    pub fn column(&self, name: &str) -> Option<&PointColumn> {
        self.columns.iter().find(|c| &*c.name == name)
    }

    /// One RGBA8 colour a point, as `how` says.
    pub fn colours_by(&self, how: &PointColour) -> Vec<[u8; 4]> {
        match how {
            PointColour::Stated => self.stated_colours(),
            PointColour::Property { name, range } => match self.column(name) {
                Some(column) => column.greys(*range, self.len()),
                None => {
                    tracing::debug!(property = %name, "no such point property: stated colours");
                    self.stated_colours()
                }
            },
        }
    }

    fn stated_colours(&self) -> Vec<[u8; 4]> {
        self.colours
            .clone()
            .unwrap_or_else(|| vec![[u8::MAX; 4]; self.len()])
    }
}

impl PointColumn {
    /// Point `point`'s first component.
    pub fn scalar(&self, point: usize) -> Option<f64> {
        self.values
            .get(point.checked_mul(usize::from(self.components))?)
    }

    /// The least and greatest first components, finite ones only.
    pub fn range(&self) -> Option<[f64; 2]> {
        let points = self.values.len() / usize::from(self.components.max(1));
        (0..points)
            .filter_map(|i| self.scalar(i))
            .filter(|v| v.is_finite())
            .fold(None, |r, v| {
                Some(r.map_or([v, v], |[lo, hi]: [f64; 2]| [lo.min(v), hi.max(v)]))
            })
    }

    /// One grey a point across `range`: black at its low end, white at its
    /// high end and wherever the range is empty or the value is no number.
    fn greys(&self, range: Option<[f64; 2]>, points: usize) -> Vec<[u8; 4]> {
        let [lo, hi] = range.or_else(|| self.range()).unwrap_or([0.0, 0.0]);
        let span = hi - lo;
        (0..points)
            .map(|i| {
                let t = match self.scalar(i) {
                    Some(v) if span > 0.0 => ((v - lo) / span).clamp(0.0, 1.0),
                    _ => 1.0,
                };
                let t = if t.is_nan() { 1.0 } else { t };
                let g = (t * f64::from(u8::MAX)).round() as u8;
                [g, g, g, u8::MAX]
            })
            .collect()
    }
}

fn value_size(v: &Values) -> usize {
    match v {
        Values::I8(_) | Values::U8(_) => 1,
        Values::I16(_) | Values::U16(_) => 2,
        Values::I32(_) | Values::U32(_) | Values::F32(_) => 4,
        Values::F64(_) => 8,
    }
}

/// The spacing a cloud's points are drawn from, metres: `geometric_error`
/// when the tile states one — the error its author gave the tile is the
/// detail its points stand for — else the points' own: the side of the cell
/// each has to itself in their bounding box, over its axes that have any
/// extent (the cube root of volume over count for a cloud with depth, the
/// square root of area over count for a flat one). 0 for fewer than two
/// distinct points.
pub fn spacing_of(geometric_error: f64, positions: &[[f32; 3]]) -> f32 {
    if geometric_error > 0.0 {
        return geometric_error as f32;
    }
    let Some(first) = positions.first() else {
        return 0.0;
    };
    let (lo, hi) = positions.iter().fold((*first, *first), |(lo, hi), p| {
        (
            [lo[0].min(p[0]), lo[1].min(p[1]), lo[2].min(p[2])],
            [hi[0].max(p[0]), hi[1].max(p[1]), hi[2].max(p[2])],
        )
    });
    let extents: Vec<f64> = (0..3)
        .map(|k| f64::from(hi[k]) - f64::from(lo[k]))
        .filter(|e| *e > 0.0)
        .collect();
    if extents.is_empty() {
        return 0.0;
    }
    let cell = extents.iter().product::<f64>() / positions.len() as f64;
    cell.powf(1.0 / extents.len() as f64) as f32
}

/// Where a source's points land: composed in f64, rebased, cast.
///
/// Public because every codec that reads points needs exactly this and must
/// not write it again: the precision protocol is the core's to state, and a
/// codec that composed in f32 would reintroduce the jitter this exists to
/// prevent.
pub struct Placement {
    world: DMat4,
    normal: DMat3,
    origin: DVec3,
}

impl Placement {
    /// Points placed by `world` and rebased onto `origin`.
    pub fn new(world: DMat4, origin: DVec3) -> Self {
        Self {
            world,
            normal: DMat3::from_mat4(world).inverse().transpose(),
            origin,
        }
    }

    /// `p` composed, rebased and cast.
    pub fn position(&self, p: DVec3) -> [f32; 3] {
        let local = self.world.transform_point3(p) - self.origin;
        [local.x as f32, local.y as f32, local.z as f32]
    }

    /// `n` rotated into the same frame, normalized.
    pub fn normal(&self, n: DVec3) -> [f32; 3] {
        let w = (self.normal * n).normalize_or_zero();
        [w.x as f32, w.y as f32, w.z as f32]
    }
}

/// The sRGB transfer function, linear to encoded, both in [0, 1].
pub fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}
