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

use crate::content::{ContentError, ContentHints};

pub use tuile_pnts::Values;

/// What one point costs a consumer that uploads it: its position as three
/// f32 and its colour as RGBA8.
pub const POINT_STRIDE: u64 = 16;

/// A point cloud, render-ready: positions in the tile's local frame, as a
/// [`DecodedMesh`](crate::content::DecodedMesh)'s are.
#[derive(Debug, Clone, PartialEq)]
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
struct Placement {
    world: DMat4,
    normal: DMat3,
    origin: DVec3,
}

impl Placement {
    fn new(world: DMat4, origin: DVec3) -> Self {
        Self {
            world,
            normal: DMat3::from_mat4(world).inverse().transpose(),
            origin,
        }
    }

    fn position(&self, p: DVec3) -> [f32; 3] {
        let local = self.world.transform_point3(p) - self.origin;
        [local.x as f32, local.y as f32, local.z as f32]
    }

    fn normal(&self, n: DVec3) -> [f32; 3] {
        let w = (self.normal * n).normalize_or_zero();
        [w.x as f32, w.y as f32, w.z as f32]
    }
}

/// Decodes a pnts tile. The tile's positions are in its own Z-up frame: the
/// glTF's Y-up rotation does not apply to them.
pub(crate) fn decode_pnts(
    bytes: &[u8],
    hints: &ContentHints,
) -> Result<DecodedPoints, ContentError> {
    let pnts = tuile_pnts::parse(bytes)?;
    for name in &pnts.unread {
        tracing::debug!(extension = %name, "pnts extension named and not read");
    }
    let rtc = pnts.rtc_center.map_or(DVec3::ZERO, DVec3::from_array);
    let place = Placement::new(
        hints.world_transform * DMat4::from_translation(rtc),
        hints.origin_ecef,
    );
    let n = pnts.positions.len();
    let positions: Vec<[f32; 3]> = (0..n)
        .filter_map(|i| pnts.positions.get(i))
        .map(|p| place.position(DVec3::from_array(p)))
        .collect();
    let colours = (pnts.colours != tuile_pnts::Colours::None).then(|| {
        (0..n)
            .map(|i| pnts.colours.rgba8(i).unwrap_or([u8::MAX; 4]))
            .collect()
    });
    let normals = (pnts.normals != tuile_pnts::Normals::None).then(|| {
        (0..n)
            .filter_map(|i| pnts.normals.get(i))
            .map(|v| place.normal(DVec3::from_array(v.map(f64::from))))
            .collect()
    });
    let rows: Vec<Option<usize>> = (0..n).map(|i| pnts.row_of(i)).collect();
    let columns = pnts
        .properties
        .iter()
        .filter_map(|p| pnts_column(p, &rows))
        .collect();
    Ok(DecodedPoints {
        spacing: spacing_of(hints.geometric_error, &positions),
        positions,
        colours,
        normals,
        columns,
        translucent: pnts.colours.translucent(),
        // A pnts tile is points and nothing else: the splat extension is a
        // glTF one.
        splats: None,
    })
}

/// A batch-table property, one row a point: a batched point reads its
/// batch's row. A JSON column that is not all numbers is named and left out:
/// nothing can colour by it.
fn pnts_column(p: &tuile_pnts::Property, rows: &[Option<usize>]) -> Option<PointColumn> {
    let components = p.column.components();
    let (components_u8, values) = match &p.column {
        tuile_pnts::Column::Binary { components, values } => {
            (*components, gather(values, usize::from(*components), rows))
        }
        tuile_pnts::Column::Json(_) => {
            let numbers: Option<Vec<f64>> = rows
                .iter()
                .flat_map(|row| (0..components).map(move |c| row.and_then(|r| p.column.get(r, c))))
                .collect();
            let Some(numbers) = numbers else {
                tracing::debug!(property = %p.name, "pnts property not all numbers: not carried");
                return None;
            };
            (u8::try_from(components).ok()?, Values::F64(numbers))
        }
    };
    Some(PointColumn {
        name: Arc::from(p.name.as_str()),
        components: components_u8,
        values,
    })
}

/// `values`, `components` a row, one row a point by `rows`: a point whose
/// row is missing reads zeros.
fn gather(values: &Values, components: usize, rows: &[Option<usize>]) -> Values {
    fn pick<T: Copy + Default>(v: &[T], components: usize, rows: &[Option<usize>]) -> Vec<T> {
        rows.iter()
            .flat_map(|row| {
                (0..components).map(move |c| {
                    row.and_then(|r| r.checked_mul(components))
                        .and_then(|k| k.checked_add(c))
                        .and_then(|k| v.get(k).copied())
                        .unwrap_or_default()
                })
            })
            .collect()
    }
    match values {
        Values::I8(v) => Values::I8(pick(v, components, rows)),
        Values::U8(v) => Values::U8(pick(v, components, rows)),
        Values::I16(v) => Values::I16(pick(v, components, rows)),
        Values::U16(v) => Values::U16(pick(v, components, rows)),
        Values::I32(v) => Values::I32(pick(v, components, rows)),
        Values::U32(v) => Values::U32(pick(v, components, rows)),
        Values::F32(v) => Values::F32(pick(v, components, rows)),
        Values::F64(v) => Values::F64(pick(v, components, rows)),
    }
}

/// The glTF extensions a point primitive may use that are not read: its
/// data would be garbage, so a tile using one is refused by name.
const UNREAD_POINT_EXTENSIONS: [&str; 2] = ["EXT_meshopt_compression", "KHR_meshopt_compression"];

/// The extension that compresses a primitive's attributes into one stream
/// of a buffer view: decoded ([`tuile_pnts::compressed`]).
pub(crate) const COMPRESSION_EXTENSION: &str = "KHR_draco_mesh_compression";

/// The ratified extension that makes a `POINTS` primitive a field of
/// gaussian splats.
pub(crate) const SPLAT_EXTENSION: &str = "KHR_gaussian_splatting";

/// The extension, nested inside that one, that puts every splat attribute
/// into a single SPZ stream and leaves the accessors as placeholders.
///
/// Still a draft at Khronos, and the only compression a real splat asset is
/// actually written with today — every public splat tileset found requires
/// it alongside the ratified extension. A reader that refuses it reads no
/// splats at all.
pub(crate) const SPLAT_SPZ_EXTENSION: &str = "KHR_gaussian_splatting_compression_spz_2";

/// What the glTF JSON says of its POINTS primitives that the typed document
/// does not show: their custom attributes (`_INTENSITY`, `_FEATURE_ID_0`,
/// …), and any extension that compresses them.
/// A primitive's custom attributes: `(attribute name, accessor index)`.
type CustomAttributes = Vec<(Arc<str>, usize)>;

#[derive(Debug, Default)]
pub(crate) struct RawPoints {
    /// `(mesh, primitive)` → its custom attributes.
    custom: Vec<((usize, usize), CustomAttributes)>,
    /// `(mesh, primitive)` → its compressed stream, for those compressed.
    compressed: Vec<((usize, usize), Compressed)>,
    /// `(mesh, primitive)` → what its splat extension says, for those that
    /// are fields of gaussian splats.
    splats: Vec<((usize, usize), SplatPrimitive)>,
    /// The first unread extension a point primitive uses.
    pub(crate) refused: Option<String>,
}

/// What a primitive's `KHR_gaussian_splatting` object says that the typed
/// document does not show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SplatPrimitive {
    /// The buffer view holding the whole field as one SPZ stream, when the
    /// primitive is compressed that way. `None` for a field whose
    /// attributes sit in accessors of their own.
    pub(crate) spz: Option<usize>,
}

impl RawPoints {
    /// Read from `glb`'s JSON chunk, only if `doc` has a POINTS primitive
    /// or uses the compression extension.
    pub(crate) fn of(glb: &[u8], doc: &gltf::Document) -> Result<Self, ContentError> {
        // `try_mode`, not `mode`: glTF 2.1 allows a "Custom Topology Type",
        // any integer, and this runs before anything else in the decode — a
        // panic here takes the tile down before it is even looked at.
        let has_points = doc.meshes().any(|m| {
            m.primitives()
                .any(|p| p.try_mode() == Some(gltf::mesh::Mode::Points))
        });
        let compresses = doc.extensions_used().any(|e| e == COMPRESSION_EXTENSION);
        if !has_points && !compresses {
            return Ok(Self::default());
        }
        let chunk = gltf::Glb::from_slice(glb)?;
        let json: serde_json::Value = serde_json::from_slice(&chunk.json)
            .map_err(|_| ContentError::Malformed("glTF JSON"))?;
        Ok(Self::read(&json))
    }

    fn read(json: &serde_json::Value) -> Self {
        let mut raw = Self::default();
        let meshes = json["meshes"].as_array().map_or(&[][..], Vec::as_slice);
        for (m, mesh) in meshes.iter().enumerate() {
            let primitives = mesh["primitives"].as_array().map_or(&[][..], Vec::as_slice);
            for (p, prim) in primitives.iter().enumerate() {
                if let Some(c) = Compressed::read(prim) {
                    raw.compressed.push(((m, p), c));
                }
                // POINTS is mode 0; a primitive without one is triangles.
                if prim["mode"].as_u64() != Some(0) {
                    continue;
                }
                raw.refused = raw.refused.take().or_else(|| refused_in(json, prim));
                raw.custom.push(((m, p), custom_attributes(prim)));
                if let Some(field) = splat_primitive(prim) {
                    raw.splats.push(((m, p), field));
                }
            }
        }
        raw
    }

    /// The compressed stream of primitive `primitive` of mesh `mesh`, if it
    /// has one.
    pub(crate) fn compressed(&self, mesh: usize, primitive: usize) -> Option<&Compressed> {
        self.compressed
            .iter()
            .find(|(at, _)| *at == (mesh, primitive))
            .map(|(_, c)| c)
    }

    /// What the splat extension says of primitive `primitive` of mesh
    /// `mesh`, if it carries one.
    pub(crate) fn splats(&self, mesh: usize, primitive: usize) -> Option<SplatPrimitive> {
        self.splats
            .iter()
            .find(|(at, _)| *at == (mesh, primitive))
            .map(|(_, f)| *f)
    }

    /// The custom attributes of primitive `primitive` of mesh `mesh`.
    pub(crate) fn custom(&self, mesh: usize, primitive: usize) -> &[(Arc<str>, usize)] {
        self.custom
            .iter()
            .find(|(at, _)| *at == (mesh, primitive))
            .map_or(&[][..], |(_, a)| a.as_slice())
    }
}

fn extension_named(object: &serde_json::Value) -> Option<&str> {
    let extensions = object["extensions"].as_object()?;
    UNREAD_POINT_EXTENSIONS
        .into_iter()
        .find(|e| extensions.contains_key(*e))
}

/// The unread extension a point primitive or a buffer view its attributes
/// read uses, if any.
fn refused_in(json: &serde_json::Value, prim: &serde_json::Value) -> Option<String> {
    if let Some(name) = extension_named(prim) {
        return Some(format!("{name} on a point primitive"));
    }
    let attributes = prim["attributes"].as_object()?;
    attributes.values().find_map(|accessor| {
        let accessor = usize::try_from(accessor.as_u64()?).ok()?;
        let view = usize::try_from(json["accessors"][accessor]["bufferView"].as_u64()?).ok()?;
        extension_named(&json["bufferViews"][view])
            .map(|name| format!("{name} on a point attribute"))
    })
}

/// What a primitive's splat extension says, if it carries one. The
/// compression sits *inside* the ratified extension's object, not beside it:
/// `extensions.KHR_gaussian_splatting.extensions.…_spz_2.bufferView`.
fn splat_primitive(prim: &serde_json::Value) -> Option<SplatPrimitive> {
    let splatting = prim["extensions"].as_object()?.get(SPLAT_EXTENSION)?;
    let spz = splatting["extensions"][SPLAT_SPZ_EXTENSION]["bufferView"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok());
    Some(SplatPrimitive { spz })
}

fn custom_attributes(prim: &serde_json::Value) -> Vec<(Arc<str>, usize)> {
    let Some(attributes) = prim["attributes"].as_object() else {
        return Vec::new();
    };
    attributes
        .iter()
        .filter(|(name, _)| name.starts_with('_'))
        .filter_map(|(name, accessor)| {
            Some((
                Arc::from(name.as_str()),
                usize::try_from(accessor.as_u64()?).ok()?,
            ))
        })
        .collect()
}

/// Decoded attributes as `(accessor index, packed elements)`.
type DecodedAccessors = Vec<(usize, Vec<u8>)>;

/// A primitive's compressed stream: the buffer view holding it, and the
/// accessor each of its attributes fills, by the stream's attribute id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Compressed {
    view: usize,
    /// `(stream attribute id, accessor index)`.
    attributes: Vec<(u32, usize)>,
}

impl Compressed {
    /// Read from a primitive's JSON, if it carries the extension.
    fn read(prim: &serde_json::Value) -> Option<Self> {
        let ext = &prim["extensions"][COMPRESSION_EXTENSION];
        let view = usize::try_from(ext["bufferView"].as_u64()?).ok()?;
        let attributes = ext["attributes"]
            .as_object()?
            .iter()
            .filter_map(|(name, id)| {
                let id = u32::try_from(id.as_u64()?).ok()?;
                let accessor = usize::try_from(prim["attributes"][name].as_u64()?).ok()?;
                Some((id, accessor))
            })
            .collect();
        Some(Self { view, attributes })
    }

    /// The stream decoded within what its accessors state (`faces`
    /// triangles at most), each attribute written as its accessor's packed
    /// elements; and its triangles.
    fn decode(
        &self,
        doc: &gltf::Document,
        buffers: &[gltf::buffer::Data],
        faces: u64,
    ) -> Result<(DecodedAccessors, Vec<[u32; 3]>), ContentError> {
        const MISSING: ContentError =
            ContentError::Malformed("glTF compressed stream names no accessor or view");
        let accessors = self
            .attributes
            .iter()
            .map(|(id, index)| Ok((*id, doc.accessors().nth(*index).ok_or(MISSING)?)))
            .collect::<Result<Vec<_>, ContentError>>()?;
        let points = accessors.iter().map(|(_, a)| a.count()).max().unwrap_or(0);
        let components = accessors
            .iter()
            .map(|(_, a)| component_count(a).map(|n| n as u64))
            .sum::<Result<u64, ContentError>>()?;
        let stream = view_bytes(doc.views().nth(self.view).ok_or(MISSING)?, buffers)?;
        let limits = tuile_pnts::compressed::Limits::of(points as u64, faces, components);
        let decoded = tuile_pnts::compressed::decode(stream, limits)?;
        let attributes = accessors
            .iter()
            .map(|(id, a)| {
                if a.count() != decoded.points {
                    return Err(ContentError::Malformed(
                        "glTF accessor counts other points than its compressed stream",
                    ));
                }
                Ok((a.index(), accessor_bytes(decoded.attribute(*id)?, a)?))
            })
            .collect::<Result<_, ContentError>>()?;
        Ok((attributes, decoded.faces))
    }
}

/// A buffer view's bytes.
pub(crate) fn view_bytes<'a>(
    view: gltf::buffer::View<'_>,
    buffers: &'a [gltf::buffer::Data],
) -> Result<&'a [u8], ContentError> {
    let data = buffers
        .get(view.buffer().index())
        .ok_or(ContentError::Malformed("glTF buffer view"))?;
    view.offset()
        .checked_add(view.length())
        .and_then(|end| data.0.get(view.offset()..end))
        .ok_or(ContentError::Malformed("glTF buffer view"))
}

/// A decoded attribute as its accessor's packed elements: each value
/// written in the accessor's component type.
fn accessor_bytes(
    attribute: &tuile_pnts::compressed::Attribute,
    a: &gltf::Accessor<'_>,
) -> Result<Vec<u8>, ContentError> {
    use gltf::accessor::DataType;
    let components = component_count(a)?;
    if usize::from(attribute.components) != components {
        return Err(ContentError::Malformed(
            "glTF accessor of another width than its compressed attribute",
        ));
    }
    let data_type = component_type(a)?;
    let mut out = Vec::with_capacity(element_size(a)? * a.count());
    for i in 0..a.count() * components {
        let v = attribute
            .get(i / components, i % components)
            .ok_or(ContentError::Malformed(
                "glTF compressed attribute holds fewer values than its accessor",
            ))?;
        match data_type {
            DataType::I8 => out.extend_from_slice(&(v as i8).to_le_bytes()),
            DataType::U8 => out.extend_from_slice(&(v as u8).to_le_bytes()),
            DataType::I16 => out.extend_from_slice(&(v as i16).to_le_bytes()),
            DataType::U16 => out.extend_from_slice(&(v as u16).to_le_bytes()),
            DataType::U32 => out.extend_from_slice(&(v as u32).to_le_bytes()),
            DataType::F32 => out.extend_from_slice(&(v as f32).to_le_bytes()),
            // The types glTF 2.1 added. A compressed primitive's attributes
            // come from the compression extension, which defines none of
            // them, so an accessor that claims one is describing bytes the
            // decoder never produced.
            DataType::I32 | DataType::F64 | DataType::F16 | DataType::I64 | DataType::U64 => {
                return Err(ContentError::Malformed(
                    "glTF compressed attribute of a component type the compression \
                     extension does not define",
                ))
            }
        }
    }
    Ok(out)
}

/// `a`'s component type, or a typed error for one this crate cannot read.
///
/// glTF 2.1 allows a "Custom Component Type": any integer. Asking the glTF
/// reader for `data_type()` would panic on one.
fn component_type(a: &gltf::Accessor<'_>) -> Result<gltf::accessor::DataType, ContentError> {
    a.component_type()
        .ok_or(ContentError::Malformed("glTF accessor component type"))
}

/// How many components one of `a`'s elements holds.
fn component_count(a: &gltf::Accessor<'_>) -> Result<usize, ContentError> {
    Ok(a.try_dimensions()
        .ok_or(ContentError::Malformed("glTF accessor element type"))?
        .multiplicity())
}

/// How many bytes one of `a`'s elements takes.
fn element_size(a: &gltf::Accessor<'_>) -> Result<usize, ContentError> {
    a.try_size()
        .ok_or(ContentError::Malformed("glTF accessor element size"))
}

/// Where a point primitive's attributes are read: the glTF's buffers, and
/// for a compressed primitive its decoded attributes, by accessor.
pub(crate) struct Source<'a> {
    pub(crate) buffers: &'a [gltf::buffer::Data],
    decoded: DecodedAccessors,
    /// A compressed mesh's triangles, from its stream.
    faces: Vec<[u32; 3]>,
}

impl<'a> Source<'a> {
    /// The buffers, and `compressed`'s stream decoded if there is one.
    pub(crate) fn of(
        buffers: &'a [gltf::buffer::Data],
        compressed: Option<&Compressed>,
        doc: &gltf::Document,
        faces: u64,
    ) -> Result<Self, ContentError> {
        let (decoded, faces) = match compressed {
            Some(c) => c.decode(doc, buffers, faces)?,
            None => (Vec::new(), Vec::new()),
        };
        Ok(Self {
            buffers,
            decoded,
            faces,
        })
    }

    /// Whether the primitive is compressed.
    fn is_compressed(&self) -> bool {
        !self.decoded.is_empty()
    }

    /// Accessor `index`'s decoded elements, if it is compressed.
    fn decoded(&self, index: usize) -> Option<&[u8]> {
        self.decoded
            .iter()
            .find(|(at, _)| *at == index)
            .map(|(_, bytes)| bytes.as_slice())
    }
}

/// A compressed triangle primitive's geometry, in its own frame: what the
/// glTF reader gives for an uncompressed one.
pub(crate) struct CompressedTriangles {
    pub(crate) positions: Vec<DVec3>,
    pub(crate) normals: Option<Vec<DVec3>>,
    pub(crate) uvs: Option<Vec<[f32; 2]>>,
    pub(crate) indices: Vec<u32>,
}

/// A triangle primitive compressed into `compressed`'s stream, decoded
/// within its accessors' counts: the index accessor's count bounds the
/// triangles. `None` for a primitive without positions.
pub(crate) fn compressed_triangles(
    prim: &gltf::Primitive<'_>,
    compressed: &Compressed,
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
) -> Result<Option<CompressedTriangles>, ContentError> {
    let faces = prim.indices().map_or(0, |a| a.count() / 3) as u64;
    let src = Source::of(buffers, Some(compressed), doc, faces)?;
    let Some(position) = prim.get(&gltf::Semantic::Positions) else {
        return Ok(None);
    };
    let positions = vec3s(&position, &src)?;
    let normals = match prim.get(&gltf::Semantic::Normals) {
        Some(a) => Some(vec3s(&a, &src)?),
        None => None,
    };
    let uvs = match prim.get(&gltf::Semantic::TexCoords(0)) {
        Some(a) => Some(
            numbers(&a, &src)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|uv| uv.map(|v| v as f32))
                .collect(),
        ),
        None => None,
    };
    let indices: Vec<u32> = src.faces.iter().flatten().copied().collect();
    if indices.iter().any(|i| *i as usize >= positions.len()) {
        return Err(ContentError::Malformed(
            "glTF compressed triangle names a vertex past its positions",
        ));
    }
    Ok(Some(CompressedTriangles {
        positions,
        normals,
        uvs,
        indices,
    }))
}

/// A glTF POINTS primitive's points, its node's `world` composed above it.
/// `None` for a primitive without positions.
pub(crate) fn gltf_points(
    prim: &gltf::Primitive<'_>,
    world: DMat4,
    hints: &ContentHints,
    buffers: &[gltf::buffer::Data],
    raw: (
        &[(Arc<str>, usize)],
        Option<&Compressed>,
        Option<SplatPrimitive>,
    ),
    doc: &gltf::Document,
) -> Result<Option<DecodedPoints>, ContentError> {
    let (custom, compressed, field) = raw;
    // A field compressed into one SPZ stream carries every number there, and
    // leaves its accessors as placeholders with no buffer view at all. Read
    // the stream, or read zeros.
    if let Some(view) = field.and_then(|f| f.spz) {
        return spz_field(view, world, hints, buffers, doc).map(Some);
    }
    let Some(position) = prim.get(&gltf::Semantic::Positions) else {
        return Ok(None);
    };
    let src = Source::of(buffers, compressed, doc, 0)?;
    let place = Placement::new(world, hints.origin_ecef);
    let positions: Vec<[f32; 3]> = vec3s(&position, &src)?
        .into_iter()
        .map(|p| place.position(p))
        .collect();
    let normals = match prim.get(&gltf::Semantic::Normals) {
        Some(a) => Some(
            vec3s(&a, &src)?
                .into_iter()
                .map(|n| place.normal(n))
                .collect(),
        ),
        None => None,
    };
    let (colours, translucent) = match prim.get(&gltf::Semantic::Colors(0)) {
        Some(a) => {
            let (c, alpha) = gltf_colours(&a, &src)?;
            (Some(c), alpha)
        }
        None => (None, false),
    };
    let columns = custom
        .iter()
        .map(|(name, index)| {
            let accessor = doc
                .accessors()
                .nth(*index)
                .ok_or(ContentError::Malformed("glTF attribute names no accessor"))?;
            gltf_column(name, &accessor, &src)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(DecodedPoints {
        spacing: spacing_of(hints.geometric_error, &positions),
        positions,
        colours,
        normals,
        columns,
        translucent,
        splats: None,
    }))
}

/// A field of gaussian splats held as one SPZ stream in buffer view `view`,
/// read into the cloud it degrades to with the field hanging off it.
///
/// The stream's numbers are in the primitive's own frame; `world` carries
/// them to the tile's, means and rotations alike. A 3D Tiles transform is a
/// rotation, a translation and at most a scale, so each splat's own spread
/// is multiplied by that scale: a transform that sheared would need the
/// covariance built here instead, and none does.
fn spz_field(
    view: usize,
    world: DMat4,
    hints: &ContentHints,
    buffers: &[gltf::buffer::Data],
    doc: &gltf::Document,
) -> Result<DecodedPoints, ContentError> {
    use crate::splats::{DecodedSplats, SphericalHarmonics, SplatColourSpace};

    // Stubbed in this commit: the stream is left unread and the primitive
    // comes back as the empty cloud, so the tests above are read failing at
    // their own assertions before the next commit reads it.
    let _ = (view, world, hints, buffers, doc);
    if true {
        return Ok(DecodedPoints {
            positions: Vec::new(),
            colours: None,
            normals: None,
            columns: Vec::new(),
            spacing: 0.0,
            translucent: true,
            splats: None,
        });
    }

    const MISSING: ContentError =
        ContentError::Malformed("a splat primitive names no SPZ buffer view");
    let view = doc.views().nth(view).ok_or(MISSING)?;
    let buffer = buffers.get(view.buffer().index()).ok_or(MISSING)?;
    let bytes = buffer
        .0
        .get(view.offset()..view.offset().saturating_add(view.length()))
        .ok_or(ContentError::Malformed(
            "a splat primitive's SPZ view runs past its buffer",
        ))?;
    let cloud = tuile_spz::decode(bytes)?;

    let place = Placement::new(world, hints.origin_ecef);
    let (stretch, turn, _) = world.to_scale_rotation_translation();
    // One number for the spread: the three are equal for every transform a
    // tileset writes, and the largest is the one that must not under-cover.
    let stretch = stretch.x.abs().max(stretch.y.abs()).max(stretch.z.abs()) as f32;
    let turn = turn.as_quat();

    let means: Vec<[f32; 3]> = cloud
        .positions
        .iter()
        .map(|p| place.position(DVec3::from_array(p.map(f64::from))))
        .collect();
    let rotations = cloud
        .rotations
        .iter()
        .map(|q| (turn * glam::Quat::from_array(*q)).normalize().to_array())
        .collect();
    let scales: Vec<[f32; 3]> = cloud
        .scales
        .iter()
        .map(|s| s.map(|v| v * stretch))
        .collect();
    let sh_rest = (cloud.sh_degree > 0).then(|| SphericalHarmonics {
        degree: cloud.sh_degree,
        // Back to the signed bytes the field is carried as: a coefficient
        // is a sheen, and nine times the rest of a splat as f32.
        coefficients: cloud
            .sh_rest
            .iter()
            .map(|c| (c * 128.0).round().clamp(-128.0, 127.0) as i8)
            .collect(),
    });
    let (centre, radius, extent) = DecodedSplats::bounds_of(&means, &scales);
    // Every field this reads is display-referred sRGB: the ratified
    // extension's own default, and what a stream that states nothing is.
    let colour_space = SplatColourSpace::SrgbRec709Display;
    let spacing = spacing_of(hints.geometric_error, &means);
    let mut points =
        DecodedSplats::point_cloud(&means, &cloud.sh0, &cloud.opacities, colour_space, spacing);
    points.splats = Some(Arc::new(DecodedSplats {
        means,
        rotations,
        scales,
        opacities: cloud.opacities,
        sh0: cloud.sh0,
        sh_rest,
        colour_space,
        centre,
        radius,
        extent,
    }));
    Ok(points)
}

/// An accessor's elements, packed: a compressed attribute's decoded values,
/// else its view's stride walked, each element's bytes copied. An accessor
/// without a view (and not compressed) is zeros, as the glTF says.
fn element_bytes(a: &gltf::Accessor<'_>, src: &Source<'_>) -> Result<Vec<u8>, ContentError> {
    const OVERRUN: ContentError =
        ContentError::Malformed("glTF point accessor runs past its buffer");
    if let Some(bytes) = src.decoded(a.index()) {
        return Ok(bytes.to_vec());
    }
    if a.sparse().is_some() {
        return Err(ContentError::Unsupported(
            "a sparse accessor on a point attribute".into(),
        ));
    }
    let size = element_size(a)?;
    let total = size.checked_mul(a.count()).ok_or(OVERRUN)?;
    let Some(view) = a.view() else {
        if src.is_compressed() {
            // The extension names it nowhere: no zeros stand in for it.
            return Err(ContentError::Malformed(
                "glTF compressed primitive with an attribute neither in its stream nor in a view",
            ));
        }
        return Ok(vec![0; total]);
    };
    let data = src.buffers.get(view.buffer().index()).ok_or(OVERRUN)?;
    let stride = view.stride().unwrap_or(size);
    let start = view.offset().checked_add(a.offset()).ok_or(OVERRUN)?;
    let mut out = Vec::with_capacity(total);
    for i in 0..a.count() {
        let at = i
            .checked_mul(stride)
            .and_then(|o| o.checked_add(start))
            .ok_or(OVERRUN)?;
        let end = at.checked_add(size).ok_or(OVERRUN)?;
        out.extend_from_slice(data.0.get(at..end).ok_or(OVERRUN)?);
    }
    Ok(out)
}

/// `bytes` as values of a glTF component type, or `None` for one that cannot
/// be held as a point attribute.
fn typed(data_type: gltf::accessor::DataType, bytes: &[u8]) -> Option<Values> {
    use gltf::accessor::DataType;
    let words = || bytes.as_chunks::<2>().0.iter().copied();
    let dwords = || bytes.as_chunks::<4>().0.iter().copied();
    let qwords = || bytes.as_chunks::<8>().0.iter().copied();
    Some(match data_type {
        DataType::I8 => Values::I8(bytes.iter().map(|b| i8::from_le_bytes([*b])).collect()),
        DataType::U8 => Values::U8(bytes.to_vec()),
        DataType::I16 => Values::I16(words().map(i16::from_le_bytes).collect()),
        DataType::U16 => Values::U16(words().map(u16::from_le_bytes).collect()),
        DataType::I32 => Values::I32(dwords().map(i32::from_le_bytes).collect()),
        DataType::U32 => Values::U32(dwords().map(u32::from_le_bytes).collect()),
        DataType::F32 => Values::F32(dwords().map(f32::from_le_bytes).collect()),
        DataType::F64 => Values::F64(qwords().map(f64::from_le_bytes).collect()),
        // Half precision widens to f32 without losing anything.
        DataType::F16 => Values::F32(
            words()
                .map(|w| half::f16::from_le_bytes(w).to_f32())
                .collect(),
        ),
        // A point attribute is read as f64 in the end, which cannot hold every
        // 64-bit integer exactly. Rather than hand back a number that is
        // quietly not the one in the file, say we cannot read it.
        DataType::I64 | DataType::U64 => return None,
    })
}

/// An accessor's values as numbers: a normalized integer brought to
/// [0, 1] (or [−1, 1] signed) as the glTF says, any other value as it is —
/// the integers of `KHR_mesh_quantization` among them.
fn numbers(a: &gltf::Accessor<'_>, src: &Source<'_>) -> Result<Vec<f64>, ContentError> {
    use gltf::accessor::DataType;
    let data_type = component_type(a)?;
    let values = typed(data_type, &element_bytes(a, src)?).ok_or(ContentError::Malformed(
        "glTF accessor of a component type a point attribute cannot hold",
    ))?;
    // `is_normalized`, not the raw flag: glTF 2.1 forbids `normalized` on the
    // wider types, and the glTF reader already answers `false` for them, so a
    // file that sets it anyway is read as the specification says rather than
    // scaled by a bound that means nothing.
    let scale = match (a.is_normalized(), data_type) {
        (false, _) => None,
        (true, DataType::I8) => Some(f64::from(i8::MAX)),
        (true, DataType::U8) => Some(f64::from(u8::MAX)),
        (true, DataType::I16) => Some(f64::from(i16::MAX)),
        (true, DataType::U16) => Some(f64::from(u16::MAX)),
        // `normalized` cannot be set on any other type, and `is_normalized`
        // has already said so.
        (true, _) => None,
    };
    Ok((0..values.len())
        .filter_map(|i| values.get(i))
        .map(|v| scale.map_or(v, |s| (v / s).max(-1.0)))
        .collect())
}

fn vec3s(a: &gltf::Accessor<'_>, src: &Source<'_>) -> Result<Vec<DVec3>, ContentError> {
    if a.try_dimensions() != Some(gltf::accessor::Dimensions::Vec3) {
        return Err(ContentError::Malformed(
            "a point position or normal that is not VEC3",
        ));
    }
    Ok(numbers(a, src)?
        .as_chunks::<3>()
        .0
        .iter()
        .map(|v| DVec3::from_array(*v))
        .collect())
}

/// `COLOR_0`, linear in the glTF, as sRGB-encoded RGBA8 (alpha linear);
/// and whether it has an alpha.
fn gltf_colours(
    a: &gltf::Accessor<'_>,
    src: &Source<'_>,
) -> Result<(Vec<[u8; 4]>, bool), ContentError> {
    let components = match a.try_dimensions() {
        Some(gltf::accessor::Dimensions::Vec3) => 3,
        Some(gltf::accessor::Dimensions::Vec4) => 4,
        _ => {
            return Err(ContentError::Malformed(
                "a point COLOR_0 that is neither VEC3 nor VEC4",
            ))
        }
    };
    let byte = |v: f64| (v.clamp(0.0, 1.0) * f64::from(u8::MAX)).round() as u8;
    let colours = numbers(a, src)?
        .chunks_exact(components)
        .map(|c| {
            let alpha = c.get(3).copied().unwrap_or(1.0);
            [
                byte(linear_to_srgb(c[0])),
                byte(linear_to_srgb(c[1])),
                byte(linear_to_srgb(c[2])),
                byte(alpha),
            ]
        })
        .collect();
    Ok((colours, components == 4))
}

/// The sRGB transfer function, linear to encoded, both in [0, 1].
pub fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn gltf_column(
    name: &Arc<str>,
    a: &gltf::Accessor<'_>,
    src: &Source<'_>,
) -> Result<PointColumn, ContentError> {
    let components = u8::try_from(component_count(a)?)
        .map_err(|_| ContentError::Malformed("a point attribute too wide"))?;
    Ok(PointColumn {
        name: Arc::clone(name),
        components,
        values: typed(component_type(a)?, &element_bytes(a, src)?).ok_or(
            ContentError::Malformed(
                "glTF accessor of a component type a point attribute cannot hold",
            ),
        )?,
    })
}

#[cfg(test)]
#[path = "points_tests.rs"]
mod tests;
