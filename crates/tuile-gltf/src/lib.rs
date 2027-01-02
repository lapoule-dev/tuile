// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod decode;
pub mod points;
pub mod textures;

use std::sync::Arc;

use tuile_core::content::{ContentCodec, ContentError, DecodeContext, Decoding};

pub use decode::{decode, decode_with_externals, decode_with_report, external_refs};
pub use textures::SUPPORTED_REQUIRED;

/// This format's name, as [`ContentCodec::name`] reports it and as an error
/// carries it.
pub const GLTF: &str = "glb";

/// The magic every binary glTF container begins with.
pub const MAGIC: &[u8; 4] = b"glTF";

/// Reads binary glTF (glb), 2.0 and 2.1: the direct content of 3D Tiles 1.1,
/// and what a b3dm unwraps to.
///
/// Register it with [`Codecs`](tuile_core::content::Codecs) and the engine
/// reads glb; leave it out and it does not. The core holds no list this
/// appears on.
#[derive(Debug, Default, Clone, Copy)]
pub struct GltfCodec;

impl GltfCodec {
    /// Registered as the engine takes it.
    pub fn shared() -> Arc<dyn ContentCodec> {
        Arc::new(Self)
    }
}

impl ContentCodec for GltfCodec {
    fn name(&self) -> &'static str {
        GLTF
    }

    fn recognises(&self, head: &[u8]) -> bool {
        head.starts_with(MAGIC)
    }

    fn decode(&self, bytes: &[u8], cx: &DecodeContext<'_>) -> Result<Decoding, ContentError> {
        let (content, report) = decode::decode_glb(bytes, &cx.hints, cx.externals, 0)?;
        Ok(Decoding::reported(content, report))
    }

    fn external_refs(&self, bytes: &[u8]) -> Result<Vec<String>, ContentError> {
        decode::external_refs(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_core::content::Codecs;

    /// **A glb is recognised by its own magic and by nothing else.** The
    /// recognition used to be a `match` on four hard-coded magics inside the
    /// core; it is each codec's own answer now, and a codec that claimed
    /// bytes it cannot read would be a tile refused with the wrong name.
    #[test]
    fn a_glb_is_recognised_and_nothing_else_is() {
        let codec = GltfCodec;
        assert!(codec.recognises(b"glTFxxxx"));
        for other in [&b"b3dmxxxx"[..], b"pntsxxxx", b"i3dmxxxx", b"cmptxxxx", b""] {
            assert!(!codec.recognises(other), "{other:?}");
        }
    }

    /// **A registry holding this codec alone names a glb and refuses the
    /// rest by name.** What a registry can name is what it can decode.
    #[test]
    fn the_registry_names_what_this_codec_reads() {
        let codecs = Codecs::new().with(GltfCodec::shared());
        assert_eq!(codecs.format(b"glTFxxxx").expect("named").0, GLTF);
        let refused = codecs.format(b"i3dmxxxx").expect_err("no codec");
        let said = refused.to_string();
        assert!(said.contains("i3dm"), "{said}");
        assert!(said.contains("1 registered"), "{said}");
    }
}
