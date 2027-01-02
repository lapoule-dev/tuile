// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The textures of a glTF tile: which image each material wears, and which of
//! the sources a texture offers is read.
//!
//! The glTF reader this crate builds on decodes PNG and JPEG and nothing
//! else, and it does so for every image before a tile is seen, failing the
//! whole tile on the first image it cannot read. A tile with a texture the
//! reader does not know would then be refused for ever. The images are read
//! here instead, one texture at a time, from the bytes the glb holds, by the
//! core's format-neutral image reader
//! ([`tuile_core::images::decode_image`]).
//!
//! **A texture that cannot be read does not fail the tile.** Each texture
//! offers its sources in order (the basisu one, the WebP one, the core one:
//! an asset that offers a PNG beside a texture this crate cannot read is
//! drawn with the PNG), and when none reads, the texture is the stand-in
//! slate ([`DecodedTexture::stand_in`]) and the refusal is named in the
//! [`TextureRefusal`] the decode reports, with the tile drawn.

use std::collections::HashMap;

use tuile_core::content::{ContentError, DecodedTexture};
use tuile_core::images::{decode_image, TextureError, TextureRefusal};
use tuile_core::texels::StoredPlan;

use crate::GLTF;

/// The extensions a tile may **require** and this crate reads, or whose
/// absence of support changes nothing a tile draws. A required extension not
/// in this list is refused by name ([`ContentError::Required`]).
///
/// Each entry says why it is here. An extension a tile only *uses* is never
/// checked: the specification lets a reader ignore it.
pub const SUPPORTED_REQUIRED: &[&str] = &[
    // Read: a material drawn without shading.
    "KHR_materials_unlit",
    // Read: textures in this module.
    "KHR_texture_basisu",
    "EXT_texture_webp",
    // Read: compressed point and triangle primitives (`points`).
    "KHR_draco_mesh_compression",
    // Metadata and per-feature ids: carried by the file, not drawn.
    "EXT_mesh_features",
    "EXT_structural_metadata",
    "EXT_instance_features",
    "CESIUM_RTC",
    // Read, and dequantized, for both point and triangle primitives. glTF 2.1
    // promotes this one into the core, so the same encodings arrive with no
    // extension named at all.
    "KHR_mesh_quantization",
    // Read: a field of gaussian splats (`points`, `splats`). The extension
    // also says what a reader that stops short of the ellipses must draw:
    // "If this extension is not supported, implementations are expected to
    // follow the base glTF specification and thus render the splat primitive
    // as a point cloud". The field hangs off exactly that cloud, so a
    // consumer that draws no ellipses still draws the tile.
    "KHR_gaussian_splatting",
    // Read: the whole field as one SPZ stream (`tuile_spz`). Still a draft
    // at Khronos, and the only compression a real splat asset is written
    // with today — a reader that refuses it reads no splats at all. The
    // other drafts in flight (`…_lgsc`, the MPEG one) are deliberately
    // absent: their bytes are not read, and in a compressed asset every
    // accessor carries no buffer view at all, so accepting one would draw a
    // field of black splats at the origin instead of saying what could not
    // be read.
    "KHR_gaussian_splatting_compression_spz_2",
];
/// What a decode of a glTF's textures leaves: the textures a tile owns, which
/// of them each material wears, and what was refused.
#[derive(Debug, Default)]
pub(crate) struct Textures {
    /// The tile's textures, in the order materials first asked for them.
    pub textures: Vec<DecodedTexture>,
    /// Per glTF material, the slot in `textures` of its base colour.
    pub material_slots: Vec<Option<usize>>,
    pub refused: Vec<TextureRefusal>,
}

/// Refuses a glTF whose `extensionsRequired` names an extension this crate
/// does not implement.
pub(crate) fn check_required(doc: &gltf::Document) -> Result<(), ContentError> {
    for name in doc.extensions_required() {
        if !SUPPORTED_REQUIRED.contains(&name) {
            return Err(ContentError::required(GLTF, name));
        }
    }
    Ok(())
}

/// The texture sources of glTF texture `index`, in the order they are tried.
fn sources(json: &serde_json::Value, index: usize) -> Vec<usize> {
    let texture = &json["textures"][index];
    let ext = |name: &str| texture["extensions"][name]["source"].as_u64();
    [
        ext("KHR_texture_basisu"),
        ext("EXT_texture_webp"),
        texture["source"].as_u64(),
    ]
    .into_iter()
    .flatten()
    .map(|s| s as usize)
    .collect()
}

/// Reads the base-colour textures of `doc`'s materials. `glb` is the file
/// `doc` was read from; `plan` says which block formats the consumer holds.
pub(crate) fn read(
    json: &serde_json::Value,
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    plan: StoredPlan,
) -> Result<Textures, ContentError> {
    let mut out = Textures::default();
    // Per image: the slot it was given, or what it was refused for.
    let mut images: HashMap<usize, Result<usize, TextureError>> = HashMap::new();
    let mut stand_in: Option<usize> = None;
    let mut by_texture: HashMap<usize, Option<usize>> = HashMap::new();

    for material in doc.materials() {
        let Some(info) = material.pbr_metallic_roughness().base_color_texture() else {
            out.material_slots.push(None);
            continue;
        };
        let texture = info.texture().index();
        if let Some(slot) = by_texture.get(&texture) {
            out.material_slots.push(*slot);
            continue;
        }
        let candidates = sources(json, texture);
        let mut first_error = None;
        let mut slot = None;
        for image in candidates {
            let read = images.entry(image).or_insert_with(|| {
                read_image(doc, buffers, image, plan).map(|decoded| {
                    out.textures.push(decoded);
                    out.textures.len() - 1
                })
            });
            match read {
                Ok(s) => {
                    slot = Some(*s);
                    break;
                }
                Err(e) => {
                    first_error.get_or_insert_with(|| e.clone());
                }
            }
        }
        if slot.is_none() {
            // Not drawn without a texture, nor with a black one.
            let error = first_error.unwrap_or(TextureError::Encoding("no source".into()));
            tracing::warn!(texture, %error, "a tile's texture is refused; the stand-in is drawn");
            out.refused.push(TextureRefusal { texture, error });
            slot = Some(*stand_in.get_or_insert_with(|| {
                out.textures.push(DecodedTexture::stand_in());
                out.textures.len() - 1
            }));
        }
        by_texture.insert(texture, slot);
        out.material_slots.push(slot);
    }
    Ok(out)
}

/// Image `index`'s encoded bytes, from the buffer view the glb gives them.
fn image_bytes<'a>(
    doc: &gltf::Document,
    buffers: &'a [gltf::buffer::Data],
    index: usize,
) -> Result<&'a [u8], TextureError> {
    let image = doc.images().nth(index).ok_or(TextureError::OutsideBuffer)?;
    let view = match image.try_source() {
        Some(gltf::image::Source::View { view, .. }) => view,
        Some(gltf::image::Source::Uri { .. }) => return Err(TextureError::External),
        // An image in a buffer view without the media type the specification
        // then requires, or one naming neither a view nor a URI: there is
        // nothing to read, and saying so is not a panic.
        None => return Err(TextureError::Encoding("image without a source".into())),
    };
    let buffer = buffers
        .get(view.buffer().index())
        .ok_or(TextureError::OutsideBuffer)?;
    let end = view
        .offset()
        .checked_add(view.length())
        .ok_or(TextureError::OutsideBuffer)?;
    buffer
        .0
        .get(view.offset()..end)
        .ok_or(TextureError::OutsideBuffer)
}

fn read_image(
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    index: usize,
    plan: StoredPlan,
) -> Result<DecodedTexture, TextureError> {
    decode_image(image_bytes(doc, buffers, index)?, plan)
}
