// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Encoded images to textures, for whatever format carried them.
//!
//! A content format carries its textures as encoded images in its own
//! containers; what those bytes *are* is not its business and not this
//! crate's knowledge of it. [`decode_image`] reads them, one image at a time:
//!
//! | Image | Becomes |
//! |---|---|
//! | PNG, JPEG, WebP | RGBA8, as every producer makes today |
//! | KTX 2.0, UASTC | blocks in the device's format, transcoded **without passing through RGBA8**; unpacked bit-exact to RGBA8 when the plan holds no block format or the size is not a whole number of blocks |
//! | KTX 2.0, BC7 or ASTC 4×4 | the blocks as they are, mips included, when the plan holds that format |
//! | KTX 2.0, ETC1S (BasisLZ) | refused by name: nothing here transcodes it |
//!
//! The KTX 2.0 reader and the transcoder are the ones imagery stored
//! compressed already uses ([`crate::stored`], texcomp): no second decoder.
//!
//! **A texture that cannot be read does not fail the tile.** A codec offers
//! each texture's sources in turn and, when none reads, draws the stand-in
//! slate ([`DecodedTexture::stand_in`]) and names the refusal in the
//! [`TextureRefusal`] it reports, with the tile drawn. Never black, never
//! retried: the same bytes would be refused again.

use crate::content::DecodedTexture;
use crate::stored;
use crate::texels::StoredPlan;

/// The largest side of an image this module decodes, in texels: the largest
/// texture a device holds, and a bound on what a few bytes may claim.
const MAX_SIDE: u32 = 16_384;
/// The most memory one image may take while it is decoded.
const MAX_ALLOC: u64 = 1 << 29;

/// Why one texture could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextureError {
    /// The image is a file or a data URI, which a decode that does no I/O
    /// does not follow.
    #[error("image held outside the payload (a URI)")]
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
    /// The texture's index in the asset that asked for it.
    pub texture: usize,
    /// Why its first source did not read: the one the asset prefers.
    pub error: TextureError,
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
