// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The points of a glTF primitive drawn as POINTS, and the encodings a point
//! primitive arrives under: quantized attributes, a compressed stream
//! (`KHR_draco_mesh_compression`), a field of gaussian splats
//! (`KHR_gaussian_splatting`, compressed with SPZ).
//!
//! Every position is composed in f64 — the tile's transform, the node's
//! matrices, a quantized volume's offset — and only then rebased onto the
//! tile's origin and cast to f32
//! ([`Placement`](tuile_core::points::Placement)). Never a raw ECEF
//! coordinate in an f32.

use std::sync::Arc;

use glam::{DMat4, DVec3};

use tuile_core::content::{ContentError, ContentHints};
use tuile_core::points::{
    linear_to_srgb, spacing_of, DecodedPoints, Placement, PointColumn, Values,
};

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
    pub(crate) fn of(json: &serde_json::Value, doc: &gltf::Document) -> Result<Self, ContentError> {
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
        Ok(Self::read(json))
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
        let decoded = tuile_pnts::compressed::decode(stream, limits)
            .map_err(|e| ContentError::codec(crate::GLTF, e))?;
        let attributes = accessors
            .iter()
            .map(|(id, a)| {
                if a.count() != decoded.points {
                    return Err(ContentError::Malformed(
                        "glTF accessor counts other points than its compressed stream",
                    ));
                }
                let attribute = decoded
                    .attribute(*id)
                    .map_err(|e| ContentError::codec(crate::GLTF, e))?;
                Ok((a.index(), accessor_bytes(attribute, a)?))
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

/// What a POINTS primitive's file says about it beyond its own accessors:
/// its custom attributes, its compressed stream where it has one, and its
/// splat extension where it is a field of gaussian splats.
pub(crate) type PrimitiveExtras<'a> = (
    &'a [(Arc<str>, usize)],
    Option<&'a Compressed>,
    Option<SplatPrimitive>,
);

/// A glTF POINTS primitive's points, its node's `world` composed above it.
/// `None` for a primitive without positions.
pub(crate) fn gltf_points(
    prim: &gltf::Primitive<'_>,
    world: DMat4,
    hints: &ContentHints,
    buffers: &[gltf::buffer::Data],
    raw: PrimitiveExtras<'_>,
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
    use tuile_core::splats::{DecodedSplats, SphericalHarmonics, SplatColourSpace};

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
    // Named by the extension, not by a format of its own: SPZ never arrives
    // as a tile's payload. It is the compression this one glTF extension
    // carries its field under, so what could not be read is a glTF that
    // could not be read, and the extension says which part.
    let cloud = tuile_spz::decode(bytes)
        .map_err(|e| ContentError::codec(crate::GLTF, format!("{SPLAT_SPZ_EXTENSION}: {e}")))?;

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
        // The means and the rotations above were turned into the tile's
        // frame; the coefficients were not, because turning a band is a
        // Wigner rotation. The turn is carried so that the direction a
        // colour is read along can be brought back through it.
        frame: turn.to_array(),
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
