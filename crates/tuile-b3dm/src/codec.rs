// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! This format as the engine reads it: a [`ContentCodec`] over the parser
//! above.
//!
//! **b3dm is not a terminal format: it is a container.** It holds a glb, and
//! this crate neither reads glTF nor links anything that does. So its codec
//! never returns a mesh — it returns [`Decoding::Unwrapped`], the payload and
//! the translation the container declared for it, and the registry hands that
//! on to whichever codec reads a glb. A codec trait whose decode could only
//! return finished geometry would have forced this crate to depend on a glTF
//! reader to say "the rest is somebody else's".
//!
//! A host that registers this codec and no glb codec gets a tile refused by
//! name ([`ContentError::NoCodec`]), not a silently empty one.

use std::sync::Arc;

use bytes::Bytes;
use glam::DVec3;
use tuile_core::content::{ContentCodec, ContentError, DecodeContext, Decoding};

/// This format's name, as [`ContentCodec::name`] reports it.
pub const B3DM: &str = "b3dm";

/// Reads the legacy (3D Tiles 1.0) batched-model container: a feature table,
/// a batch table, and the glb they describe.
#[derive(Debug, Default, Clone, Copy)]
pub struct B3dmCodec;

impl B3dmCodec {
    /// Registered as the engine takes it.
    pub fn shared() -> Arc<dyn ContentCodec> {
        Arc::new(Self)
    }
}

impl ContentCodec for B3dmCodec {
    fn name(&self) -> &'static str {
        B3DM
    }

    fn recognises(&self, head: &[u8]) -> bool {
        head.starts_with(crate::MAGIC)
    }

    fn decode(&self, bytes: &[u8], _cx: &DecodeContext<'_>) -> Result<Decoding, ContentError> {
        let b3dm = crate::parse(bytes).map_err(said)?;
        let translation = b3dm
            .rtc_center()
            .map_err(said)?
            .map_or(DVec3::ZERO, DVec3::from_array);
        Ok(Decoding::Unwrapped {
            bytes: Bytes::copy_from_slice(b3dm.glb),
            translation,
        })
    }

    fn unwrap(&self, bytes: &[u8]) -> Result<Option<Bytes>, ContentError> {
        let b3dm = crate::parse(bytes).map_err(said)?;
        Ok(Some(Bytes::copy_from_slice(b3dm.glb)))
    }
}

/// What this format's reader said it could not read, in this format's name.
fn said(e: crate::B3dmError) -> ContentError {
    ContentError::codec(B3DM, e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_core::content::{Codecs, ContentHints};
    use tuile_core::texels::StoredPlan;

    fn hints() -> ContentHints {
        ContentHints {
            world_transform: glam::DMat4::IDENTITY,
            origin_ecef: DVec3::ZERO,
            geometric_error: 0.0,
            stored: StoredPlan::OFF,
        }
    }

    /// **A b3dm is recognised by its own magic and by nothing else.**
    #[test]
    fn a_b3dm_is_recognised_and_nothing_else_is() {
        let codec = B3dmCodec;
        assert!(codec.recognises(b"b3dmxxxx"));
        for other in [&b"glTFxxxx"[..], b"pntsxxxx", b"i3dmxxxx", b""] {
            assert!(!codec.recognises(other), "{other:?}");
        }
    }

    /// **A b3dm unwraps to the glb it holds, with the centre it declared.**
    /// The container does not decode geometry and cannot: this is the whole
    /// of what it has to say, and the registry takes it from here.
    #[test]
    fn a_b3dm_unwraps_to_its_glb_with_its_centre() {
        let glb = b"glTFnot-really-a-glb";
        let wrapped = crate::encode(glb, r#"{"RTC_CENTER":[1.0,2.0,3.0],"BATCH_LENGTH":0}"#);
        let cx = DecodeContext::new(hints());
        match B3dmCodec.decode(&wrapped, &cx).expect("unwraps") {
            Decoding::Unwrapped { bytes, translation } => {
                assert_eq!(&bytes[..], &glb[..]);
                assert_eq!(translation, DVec3::new(1.0, 2.0, 3.0));
            }
            other => panic!("a container decodes nothing itself: {other:?}"),
        }
        // The same reading answers the question asked before any decode.
        let inner = B3dmCodec.unwrap(&wrapped).expect("unwrapped");
        assert_eq!(inner.as_deref(), Some(&glb[..]));
    }

    /// **A registry that reads the container and not its payload refuses the
    /// tile by name.** The hole this guards is the one an empty or partial
    /// registry opens: a tile that decodes to nothing must say so, never
    /// hand back an empty content that every counter reads as a drawn tile.
    #[test]
    fn a_container_without_its_payloads_codec_is_refused_by_name() {
        let wrapped = crate::encode(b"glTFnot-really-a-glb", r#"{"BATCH_LENGTH":0}"#);
        let codecs = Codecs::new().with(B3dmCodec::shared());
        let cx = DecodeContext::new(hints());
        let refused = codecs.decode(&wrapped, &cx).expect_err("no glb codec");
        let said = refused.to_string();
        assert!(said.contains("glTF"), "{said}");
        assert!(said.contains("1 registered"), "{said}");
    }
}
