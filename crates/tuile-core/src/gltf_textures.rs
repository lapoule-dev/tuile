// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The textures of a glTF tile: which image each material wears, and how it
//! is decoded.
//!
//! The glTF reader this crate builds on decodes PNG and JPEG and nothing
//! else, and it does so for every image before a tile is seen, failing the
//! whole tile on the first image it cannot read. A tile with a texture the
//! reader does not know is then refused for ever. This module reads the
//! images itself, one texture at a time, from the bytes the glb holds:
//!
//! | Image | Becomes |
//! |---|---|
//! | PNG, JPEG, WebP (`EXT_texture_webp`) | RGBA8, as every producer makes today |
//! | KTX 2.0, UASTC (`KHR_texture_basisu`) | blocks in the device's format, transcoded **without passing through RGBA8**; unpacked bit-exact to RGBA8 when the plan holds no block format or the size is not a whole number of blocks |
//! | KTX 2.0, BC7 or ASTC 4×4 | the blocks as they are, mips included, when the plan holds that format |
//! | KTX 2.0, ETC1S (BasisLZ) | refused by name: nothing here transcodes it |
//!
//! The KTX 2.0 reader and the transcoder are the ones imagery stored
//! compressed already uses ([`crate::stored`], texcomp): no second decoder.
//!
//! **A texture that cannot be read does not fail the tile.** Each texture
//! offers its sources in order (the basisu one, the WebP one, the core one:
//! an asset that offers a PNG beside a texture this crate cannot read is
//! drawn with the PNG), and when none reads, the texture is the stand-in
//! slate ([`DecodedTexture::stand_in`]) and the refusal is named in the
//! [`TextureRefusal`] the decode reports, with the tile drawn. Never black,
//! never retried: the same bytes would be refused again.

use std::collections::HashMap;

use crate::content::{ContentError, DecodedTexture};
use crate::stored;
use crate::texels::StoredPlan;

/// The largest side of an image this module decodes, in texels: the largest
/// texture a device holds, and a bound on what a few bytes may claim.
const MAX_SIDE: u32 = 16_384;
/// The most memory one image may take while it is decoded.
const MAX_ALLOC: u64 = 1 << 29;

/// The extensions a tile may **require** and this crate reads, or whose
/// absence of support changes nothing a tile draws. A required extension not
/// in this list is refused by name ([`ContentError::RequiredExtension`]).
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

/// Why one texture could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextureError {
    /// The image is a file or a data URI, which a decode that does no I/O
    /// does not follow.
    #[error("image held outside the glb (a URI)")]
    External,
    /// The image's bytes lie outside the buffer that should hold them.
    #[error("image outside its buffer")]
    OutsideBuffer,
    /// An encoding this crate does not read (what it was, as the sniffing
    /// found it).
    #[error("unsupported image encoding {0}")]
    Encoding(String),
    /// A KTX 2.0 file refused by the reader or the transcoder, with the
    /// reason it gives (ETC1S and its BasisLZ supercompression among them).
    #[error("{0}")]
    Ktx2(String),
    /// PNG, JPEG or WebP that did not decode, or claims more than is allowed.
    #[error("image: {0}")]
    Image(String),
}

/// A texture a tile asked for and did not get, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureRefusal {
    /// The glTF texture's index.
    pub texture: usize,
    /// Why its first source did not read: the one the asset prefers.
    pub error: TextureError,
}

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
            return Err(ContentError::RequiredExtension(name.to_owned()));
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
    glb: &[u8],
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    plan: StoredPlan,
) -> Result<Textures, ContentError> {
    let chunk = gltf::Glb::from_slice(glb)?;
    let json: serde_json::Value =
        serde_json::from_slice(&chunk.json).map_err(|_| ContentError::Malformed("glTF JSON"))?;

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
        let candidates = sources(&json, texture);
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

/// One encoded image to a texture: see the module's table. Any bytes give a
/// texture or an error, never a panic.
pub fn decode_image(bytes: &[u8], plan: StoredPlan) -> Result<DecodedTexture, TextureError> {
    if stored::is_ktx2(bytes) {
        return decode_ktx2(bytes, plan);
    }
    decode_plain(bytes)
}

fn decode_ktx2(bytes: &[u8], plan: StoredPlan) -> Result<DecodedTexture, TextureError> {
    let ktx = |e: crate::raster::RasterError| {
        let why = e.to_string();
        // ETC1S files are the BasisLZ ones (scheme 1) or say so in their
        // descriptor: either way, named, since it is what asset authors ask
        // about.
        if why.contains("scheme 1") || why.contains("ETC1S") {
            TextureError::Ktx2(format!("ETC1S (BasisLZ) is not transcoded: {why}"))
        } else {
            TextureError::Ktx2(why)
        }
    };
    let held = stored::decode(bytes, true, plan).map_err(ktx)?;
    let whole = held.width.is_multiple_of(4) && held.height.is_multiple_of(4);
    match &held.texels {
        crate::texels::Texels::Blocks { .. } if !whole => {
            // A device holds blocks only for whole blocks of texels. UASTC
            // unpacks (an edge block gives only its texels inside); BC7 and
            // ASTC cannot be decoded here.
            stored::decode(bytes, true, StoredPlan::OFF).map_err(ktx)
        }
        _ => Ok(held),
    }
}

fn decode_plain(bytes: &[u8]) -> Result<DecodedTexture, TextureError> {
    use image::ImageFormat::{Jpeg, Png, WebP};
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| TextureError::Image(e.to_string()))?;
    match reader.format() {
        Some(Png | Jpeg | WebP) => {}
        other => return Err(TextureError::Encoding(format!("{other:?}"))),
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let rgba = reader
        .decode()
        .map_err(|e| TextureError::Image(e.to_string()))?
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(DecodedTexture::from_rgba8(width, height, rgba.into_raw()))
}
