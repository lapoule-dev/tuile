// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Binary glTF to render-ready content: the container, the scene walk, and
//! the external assets glTF 2.1 adds.

use glam::{DMat4, DVec3, Mat4};
use tuile_core::content::{
    ContentError, ContentHints, DecodeReport, DecodedMesh, DecodedTexture, DecodedTileContent,
    Externals, MaterialDesc, MeshBound, MAX_EXTERNAL_DEPTH,
};

use crate::points;
use crate::textures;

/// glTF is Y-up; the tileset frame is Z-up. The spec mandates this implicit
/// rotation on glTF content (+90° around X): (x, y, z) → (x, -z, y).
fn y_up_to_z_up() -> DMat4 {
    DMat4::from_rotation_x(std::f64::consts::FRAC_PI_2)
}

/// Decodes a glb into render-ready geometry.
///
/// Blocking, no I/O. The Y-up→Z-up rotation, the glTF node hierarchy and the
/// tile transform are all composed in f64, then positions are rebased onto
/// `hints.origin_ecef` and cast to f32. A translation a container declared
/// for this payload (a b3dm's `RTC_CENTER`) is already in
/// `hints.world_transform`, composed there by the registry that unwrapped it.
///
/// Convenience over [`GltfCodec`](crate::GltfCodec), for a caller that holds
/// a glb and wants it decoded without a registry.
pub fn decode(bytes: &[u8], hints: &ContentHints) -> Result<DecodedTileContent, ContentError> {
    decode_with_report(bytes, hints).map(|(content, _)| content)
}

/// The external files `bytes` refers to, as the asset wrote them.
///
/// Only the files some `externalAssets` entry names: a `files` entry nothing
/// refers to is a declaration, not a dependency, and fetching it would spend
/// a request on bytes no node can draw.
///
/// Reads the JSON chunk alone -- not the buffers, not the images -- because
/// this runs on every tile before anything is known about it, and a tile is
/// megabytes of geometry around a few hundred bytes of answer.
pub fn external_refs(bytes: &[u8]) -> Result<Vec<String>, ContentError> {
    #[derive(serde::Deserialize)]
    struct Refs {
        #[serde(default)]
        files: Vec<RefFile>,
        #[serde(default, rename = "externalAssets")]
        external_assets: Vec<RefExternal>,
    }
    #[derive(serde::Deserialize)]
    struct RefFile {
        #[serde(default)]
        uri: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct RefExternal {
        file: usize,
    }

    let container = gltf::Glb::from_slice(bytes).map_err(glb_error)?;
    let refs: Refs = match serde_json::from_slice(&container.json) {
        Ok(refs) => refs,
        // Malformed JSON is the decode's to report, with its own error and
        // its own message. Saying "no external files" here lets it get there.
        Err(_) => return Ok(Vec::new()),
    };

    let mut out = Vec::new();
    for external in &refs.external_assets {
        let Some(file) = refs.files.get(external.file) else {
            continue;
        };
        // A file held in a buffer view needs no fetch: its bytes are already
        // inside this asset.
        let Some(uri) = file.uri.as_deref() else {
            continue;
        };
        if !out.iter().any(|seen| seen == uri) {
            out.push(uri.to_owned());
        }
    }
    Ok(out)
}

/// [`decode_with_report`], with the external files the asset refers to
/// already fetched.
///
/// A node that names an external asset is drawn by walking that asset's own
/// scene underneath the node's transform. An asset that refers to a file not
/// in `files` draws what it can: a missing external asset is a piece of the
/// scene that did not arrive, not a reason to lose the pieces that did.
pub fn decode_with_externals(
    bytes: &[u8],
    hints: &ContentHints,
    externals: Externals<'_>,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    decode_glb(bytes, hints, externals, 0)
}

/// [`decode`], and the textures it could not read (the tile is drawn
/// all the same, with the stand-in in their place).
pub fn decode_with_report(
    bytes: &[u8],
    hints: &ContentHints,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    decode_glb(bytes, hints, Externals::none(), 0)
}

/// What the glTF reader said it could not read, in this format's name.
pub(crate) fn glb_error(e: gltf::Error) -> ContentError {
    ContentError::codec(crate::GLTF, e)
}

/// What a walk of a glTF's nodes reads, and what it fills.
struct Walk<'a> {
    hints: &'a ContentHints,
    buffers: &'a [gltf::buffer::Data],
    doc: &'a gltf::Document,
    /// Per glTF material, the slot of its base colour among the textures.
    material_slots: &'a [Option<usize>],
    raw: points::RawPoints,
    /// Whether `node.visible` is honoured, which is so only once the asset
    /// declares it needs glTF 2.1 -- see `walk_node`.
    visibility_binds: bool,
    /// The external files the traversal fetched, and this asset's own URL.
    /// Empty for every glTF 2.0 tile, which refers to none.
    externals: Externals<'a>,
    /// How many external assets deep this walk already is.
    depth: usize,
    meshes: Vec<DecodedMesh>,
    points: Vec<tuile_core::points::DecodedPoints>,
    /// How many textures this asset owns. A grafted asset's textures land
    /// after them, so it is half of the offset a merged material's slot takes.
    own_textures: usize,
    /// Textures an external asset brought with it, appended after this
    /// asset's own, with the merged materials' slots already offset.
    extra_textures: Vec<DecodedTexture>,
    /// What the external assets refused, folded into this tile's report.
    extra_refusals: Vec<tuile_core::images::TextureRefusal>,
}

pub(crate) fn decode_glb(
    glb: &[u8],
    hints: &ContentHints,
    externals: Externals<'_>,
    depth: usize,
) -> Result<(DecodedTileContent, DecodeReport), ContentError> {
    // Skip glTF semantic validation: 3D Tiles content routinely carries
    // custom vertex attributes (`_BATCHID`, `_FEATURE_ID_0`, …) that the
    // strict validator rejects but that we simply ignore. We still load
    // buffers and images exactly like `import_slice` does.
    let gltf::Gltf {
        document: doc,
        // The first BIN chunk; the resolution below reads the chunk list
        // instead, which holds that one and any others.
        blob: _,
        chunks,
    } = gltf::Gltf::from_slice_without_validation(glb).map_err(glb_error)?;
    // Once, here, and lent to everything below that needs it.
    //
    // Both the point scan and the texture pass used to split the container
    // and build their own `serde_json::Value` of the whole document. That is
    // the single most expensive thing either of them did, it was done on
    // bytes already in hand, and for a point tile it was done twice.
    //
    // The typed model does not stand in for it: the texture pass reads an
    // image's extensions by name, including ones no version of this crate has
    // a field for.
    let json: serde_json::Value =
        serde_json::from_slice(&gltf::Glb::from_slice(glb).map_err(glb_error)?.json)
            .map_err(|_| ContentError::Malformed("glTF JSON"))?;
    // Before the buffers: a compressed point primitive's buffer may be a
    // fallback with no data, and is refused by name, not by a load error.
    let raw = points::RawPoints::of(&json, &doc)?;
    if let Some(name) = &raw.refused {
        return Err(ContentError::Unsupported(name.clone()));
    }
    textures::check_required(&doc)?;
    // Through the chunks, not the blob: a glTF 2.1 container may hold several
    // BIN chunks in any order, and a buffer names the one it wants with
    // `chunk`. A version 2 container is parsed into chunks too -- its BIN
    // chunk is chunk 1, which is what a buffer naming none refers to -- so
    // this is the same resolution for a 2.0 tile, from the same bytes.
    let buffers = gltf::import_buffers_from_chunks(&doc, None, &chunks).map_err(glb_error)?;
    // The images are read here, not by the glTF reader: it knows PNG and
    // JPEG only and fails the whole tile on any other.
    let textures::Textures {
        textures,
        material_slots,
        refused,
    } = textures::read(&json, &doc, &buffers, hints.stored)?;

    // tile world (the container's translation already composed into it, by
    // whoever unwrapped this payload) × Y-up→Z-up; glTF node transforms
    // compose underneath.
    let content_world = hints.world_transform * y_up_to_z_up();

    let scene = doc
        .default_scene()
        .or_else(|| doc.scenes().next())
        .ok_or(ContentError::Malformed("glb without scene"))?;
    let mut walk = Walk {
        hints,
        buffers: &buffers,
        doc: &doc,
        material_slots: &material_slots,
        raw,
        // Read once: it parses a version string, and a tile may hold
        // thousands of nodes.
        visibility_binds: doc.targets_2_1(),
        externals,
        depth,
        own_textures: textures.len(),
        meshes: Vec::new(),
        points: Vec::new(),
        extra_textures: Vec::new(),
        extra_refusals: Vec::new(),
    };
    for node in scene.nodes() {
        walk_node(&node, content_world, &mut walk)?;
    }
    let Walk {
        meshes,
        points,
        extra_textures,
        extra_refusals,
        ..
    } = walk;
    let mut textures = textures;
    textures.extend(extra_textures);
    let mut refused = refused;
    refused.extend(extra_refusals);

    let copyright: Option<std::sync::Arc<str>> = doc
        .as_json()
        .asset
        .copyright
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(std::sync::Arc::from);

    let content = DecodedTileContent {
        shed: Vec::new(),
        apart: None,
        water: None,
        withheld_drape: None,
        copyright,
        meshes,
        points,
        textures,
        // glTF content carries its own texturing; draping happens above.
        imagery: Vec::new(),
        local_origin_ecef: hints.origin_ecef,
        transform_local: Mat4::IDENTITY,
    };
    Ok((
        content,
        DecodeReport {
            refused_textures: refused,
        },
    ))
}

/// The box a node declares it occupies, in the frame the decode puts its
/// positions in.
///
/// `None` unless the asset asked for glTF 2.1 by its `minVersion`. A bounding
/// volume is a producer's claim, and a claim that under-covers is geometry
/// culled while it is on screen -- the one failure this project does not
/// allow. Gating it on `minVersion` is the same rule `node.visible` follows,
/// and for the same reason: a feature that can *remove* coverage binds only
/// once the asset asks for the version that defines it.
///
/// `None` too for a shape that is neither a box nor a sphere. The axis-
/// aligned box over a capsule or a convex mesh is computable, but a wrong one
/// is worse than none, and nothing reads this yet that could check it.
fn declared_bound(
    node: &gltf::Node<'_>,
    world: DMat4,
    origin: DVec3,
    binds: bool,
) -> Option<MeshBound> {
    if !binds {
        return None;
    }
    // The volume's own corners, in the node's local frame. A sphere is taken
    // as the box around it, which is what an axis-aligned bound of a sphere
    // is; a rotated box is taken by its corners, so the box over them covers
    // it whatever the rotation.
    let corners: Vec<DVec3> = match node.bounding_volume()? {
        gltf::scene::BoundingVolume::Box {
            half_extents,
            rotation,
            translation,
        } => {
            let turn = glam::DQuat::from_xyzw(
                f64::from(rotation[0]),
                f64::from(rotation[1]),
                f64::from(rotation[2]),
                f64::from(rotation[3]),
            )
            .normalize();
            let half = DVec3::new(
                f64::from(half_extents[0]),
                f64::from(half_extents[1]),
                f64::from(half_extents[2]),
            );
            let at = DVec3::new(
                f64::from(translation[0]),
                f64::from(translation[1]),
                f64::from(translation[2]),
            );
            (0..8)
                .map(|corner| {
                    let sign = |bit: u32| if corner & (1 << bit) == 0 { -1.0 } else { 1.0 };
                    at + turn * (half * DVec3::new(sign(0), sign(1), sign(2)))
                })
                .collect()
        }
        gltf::scene::BoundingVolume::Sphere {
            radius,
            translation,
        } => {
            let r = f64::from(radius);
            let at = DVec3::new(
                f64::from(translation[0]),
                f64::from(translation[1]),
                f64::from(translation[2]),
            );
            (0..8)
                .map(|corner| {
                    let sign = |bit: u32| if corner & (1 << bit) == 0 { -r } else { r };
                    at + DVec3::new(sign(0), sign(1), sign(2))
                })
                .collect()
        }
    };

    MeshBound::over(corners.into_iter().map(|c| {
        let local = world.transform_point3(c) - origin;
        [local.x as f32, local.y as f32, local.z as f32]
    }))
}

/// Draws the glTF asset a node stands in for, underneath that node.
///
/// Nothing here fails the tile. A missing file, a chain too deep, a payload
/// that will not parse: each is a piece of the scene that did not arrive, and
/// the pieces that did are still worth drawing. A hole is better than a black
/// frame, and refusing the whole tile is how one piece takes the rest with it.
fn graft_external(
    external: &gltf::json::file::ExternalAsset,
    world: DMat4,
    walk: &mut Walk<'_>,
) -> Result<(), ContentError> {
    if walk.depth >= MAX_EXTERNAL_DEPTH {
        return Ok(());
    }
    let Some(file) = walk.doc.files().nth(external.file.value()) else {
        return Ok(());
    };
    let Some(uri) = file.uri.as_deref() else {
        // Held in a buffer view rather than a file of its own. Reading it
        // needs the buffer, which is resolved above this walk; not yet done,
        // and a node that draws nothing is better than one that panics.
        return Ok(());
    };
    // Against this asset's own URL, which is what the reference is relative
    // to -- the asset two directories down writes its own `shared.bin`.
    let key = walk.externals.key(uri);
    let Some(bytes) = walk.externals.files.get(&key) else {
        return Ok(());
    };

    // The external asset's own hints: the same world and origin, because its
    // geometry is rebased onto this tile's origin exactly as this asset's is.
    // Its node transforms compose underneath `world`, which already carries
    // the grafting node's.
    let hints = ContentHints {
        world_transform: world,
        ..*walk.hints
    };
    // The external asset resolves its own references against its own URL, not
    // against ours: a file it names sits beside it, not beside us.
    let base = url::Url::parse(&key).ok();
    let externals = Externals {
        base: base.as_ref(),
        files: walk.externals.files,
    };
    let Ok((content, report)) = decode_glb(bytes, &hints, externals, walk.depth + 1) else {
        return Ok(());
    };

    // The sub-asset indexed its textures from zero. They are appended after
    // this asset's own *and* after whatever an earlier graft already added, so
    // every merged material's slot moves by the sum of the two.
    //
    // Counting only the grafts is how a grafted surface came out wearing one
    // of the host asset's textures.
    let offset = walk.own_textures + walk.extra_textures.len();
    walk.extra_textures.extend(content.textures);
    walk.extra_refusals.extend(report.refused_textures);
    walk.meshes
        .extend(content.meshes.into_iter().map(|mut mesh| {
            if let Some(slot) = mesh.material.base_color_texture.as_mut() {
                *slot += offset;
            }
            mesh
        }));
    walk.points.extend(content.points);
    Ok(())
}

fn walk_node(
    node: &gltf::Node<'_>,
    parent_world: DMat4,
    walk: &mut Walk<'_>,
) -> Result<(), ContentError> {
    let origin = walk.hints.origin_ecef;
    let buffers = walk.buffers;
    // In f64 as the JSON writes it: content placed in ECEF carries millions
    // of metres here, which f32 rounds by up to a quarter of a metre.
    let local = DMat4::from_cols_array_2d(&node.transform_f64().matrix());
    let world = parent_world * local;

    // `node.visible` is the one promoted feature of glTF 2.1 that can *remove*
    // coverage, and a hole in the ground is indistinguishable from a rendering
    // fault. So it binds only once the asset declares, through
    // `asset.minVersion`, that it needs 2.1 -- unlike the encodings
    // (quantization, WebP, texture-coordinate gaps), which can only turn
    // missing ground into drawn ground and are read whatever the asset says.
    //
    // Returning here drops the subtree, which is what inheritance means: a
    // node is drawn only if it and every ancestor is visible. Nothing else in
    // this decode depends on a node that draws nothing -- there is no
    // skinning, no animation and no joint hierarchy in a tile's content -- so
    // there is nothing left for the walk to collect below.
    if walk.visibility_binds && !node.visible() {
        return Ok(());
    }

    // A node may stand in for a whole glTF asset held in another file, which
    // glTF 2.1 adds. Its scene is walked underneath this node's transform, so
    // the external asset is placed exactly where the node puts it.
    //
    // The bytes are already in hand: fetching them is the traversal's, which
    // owns the fetcher and the budget. The decode stays synchronous and does
    // no I/O, which is what keeps it callable from a worker, from wasm, and
    // from inside a render that cannot await.
    if let Some(external) = node.external_asset() {
        graft_external(external, world, walk)?;
        // The node's own mesh is not drawn beside it: the specification
        // forbids a node from having both, and drawing both would place two
        // surfaces in the same spot -- the z-fighting that is never allowed.
        return Ok(());
    }

    if let Some(mesh) = node.mesh() {
        let normal_matrix = glam::DMat3::from_mat4(world).inverse().transpose();
        // What the asset says this node occupies, in the frame the positions
        // below end up in. Read once per node, not once per primitive.
        let declared = declared_bound(node, world, origin, walk.visibility_binds);
        for prim in mesh.primitives() {
            let Some(mode) = prim.try_mode() else {
                // glTF 2.1 allows a "Custom Topology Type": any integer, which
                // an extension may define and this crate cannot draw. Skip the
                // primitive rather than fail — or panic on — the whole tile.
                continue;
            };
            if mode == gltf::mesh::Mode::Points {
                let raw = (
                    walk.raw.custom(mesh.index(), prim.index()),
                    walk.raw.compressed(mesh.index(), prim.index()),
                    walk.raw.splats(mesh.index(), prim.index()),
                );
                if let Some(points) =
                    points::gltf_points(&prim, world, walk.hints, buffers, raw, walk.doc)?
                {
                    walk.points.push(points);
                }
                continue;
            }
            if mode != gltf::mesh::Mode::Triangles {
                // Lines are not drawn; skip rather than fail the whole tile.
                continue;
            }
            let compressed = walk.raw.compressed(mesh.index(), prim.index());
            let Some(geometry) = triangles(&prim, compressed, walk.doc, buffers)? else {
                continue;
            };
            let positions: Vec<[f32; 3]> = geometry
                .positions
                .iter()
                .map(|p| {
                    let local = world.transform_point3(*p) - origin;
                    [local.x as f32, local.y as f32, local.z as f32]
                })
                .collect();

            let normals = geometry.normals.map(|ns| {
                ns.iter()
                    .map(|n| {
                        let wn = (normal_matrix * *n).normalize_or_zero();
                        [wn.x as f32, wn.y as f32, wn.z as f32]
                    })
                    .collect::<Vec<_>>()
            });

            let uvs = geometry.uvs;

            let indices = geometry
                .indices
                .unwrap_or_else(|| (0..positions.len() as u32).collect());

            let pbr = prim.material().pbr_metallic_roughness();
            let material = MaterialDesc {
                base_color_factor: pbr.base_color_factor(),
                base_color_texture: prim
                    .material()
                    .index()
                    .and_then(|m| walk.material_slots.get(m).copied().flatten()),
                unlit: prim.material().unlit(),
            };

            walk.meshes.push(DecodedMesh {
                positions,
                normals,
                uvs,
                indices,
                material,
                bound: declared,
            });
        }
    }

    for child in node.children() {
        walk_node(&child, world, walk)?;
    }
    Ok(())
}

/// A triangle primitive's geometry in its own frame, read by the glTF
/// reader, or decoded from its stream when it is compressed. Indices `None`
/// when the primitive has none (its vertices taken in order).
struct Triangles {
    positions: Vec<DVec3>,
    normals: Option<Vec<DVec3>>,
    uvs: Option<Vec<[f32; 2]>>,
    indices: Option<Vec<u32>>,
}

/// `prim`'s geometry; `None` for a primitive without positions.
fn triangles(
    prim: &gltf::Primitive<'_>,
    compressed: Option<&points::Compressed>,
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
) -> Result<Option<Triangles>, ContentError> {
    if let Some(c) = compressed {
        return Ok(
            points::compressed_triangles(prim, c, doc, buffers)?.map(|t| Triangles {
                positions: t.positions,
                normals: t.normals,
                uvs: t.uvs,
                indices: Some(t.indices),
            }),
        );
    }
    // The set the material asks for, not set 0. glTF has always allowed a
    // material to name another, and at 2.1 the indices may have gaps, so set 0
    // need not even exist: reading it blindly gave an untextured surface
    // wherever a producer used TEXCOORD_1.
    let uv_set = prim
        .material()
        .pbr_metallic_roughness()
        .base_color_texture()
        .map_or(0, |info| info.tex_coord());
    // The reader would narrow a 64-bit integer into `f32` without saying so,
    // which is the jitter the precision protocol exists to avoid: such a
    // primitive is not drawn.
    use gltf::accessor::DataType;
    if prim
        .get(&gltf::Semantic::Positions)
        // `component_type`, not `data_type`: the second panics on a type the
        // reader does not know, and an undefined one is a file's to declare.
        .is_some_and(|a| matches!(a.component_type(), Some(DataType::I64 | DataType::U64)))
    {
        return Ok(None);
    }
    let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
    let Some(positions) = reader.read_positions() else {
        return Ok(None);
    };
    let vec3 = |v: [f32; 3]| DVec3::from_array(v.map(f64::from));
    Ok(Some(Triangles {
        positions: positions.map(vec3).collect(),
        normals: reader.read_normals().map(|ns| ns.map(vec3).collect()),
        uvs: reader
            .read_tex_coords(uv_set)
            .map(|tc| tc.into_f32().collect()),
        indices: reader.read_indices().map(|idx| idx.into_u32().collect()),
    }))
}
