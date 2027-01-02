// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! This format as the engine reads it: a [`ContentCodec`] over the parser
//! above.
//!
//! The parser knows pnts; the engine knows [`ContentCodec`]. This module is
//! the one place the two meet, and it is where the dependency runs from the
//! format to the core — never the other way. A host that wants the legacy
//! point tile registers [`PntsCodec`]; one that does not leaves it out, and
//! the core holds no list it appears on.

use std::sync::Arc;

use glam::{DMat4, DVec3};
use tuile_core::content::DecodedTileContent;
use tuile_core::content::{ContentCodec, ContentError, ContentHints, DecodeContext, Decoding};
use tuile_core::points::{spacing_of, DecodedPoints, Placement, PointColumn, Values};

/// This format's name, as [`ContentCodec::name`] reports it.
pub const PNTS: &str = "pnts";

/// Reads the legacy (3D Tiles 1.0) point-cloud tile: points, no glTF.
#[derive(Debug, Default, Clone, Copy)]
pub struct PntsCodec;

impl PntsCodec {
    /// Registered as the engine takes it.
    pub fn shared() -> Arc<dyn ContentCodec> {
        Arc::new(Self)
    }
}

impl ContentCodec for PntsCodec {
    fn name(&self) -> &'static str {
        PNTS
    }

    fn recognises(&self, head: &[u8]) -> bool {
        head.starts_with(crate::MAGIC)
    }

    fn decode(&self, bytes: &[u8], cx: &DecodeContext<'_>) -> Result<Decoding, ContentError> {
        let points = decode_pnts(bytes, &cx.hints)?;
        Ok(Decoding::done(DecodedTileContent::of_points(
            points,
            cx.hints.origin_ecef,
        )))
    }
}

/// What this format's reader said it could not read, in this format's name.
fn said(e: crate::PntsError) -> ContentError {
    ContentError::codec(PNTS, e)
}

/// Decodes a pnts tile. The tile's positions are in its own Z-up frame: a
/// glTF's Y-up rotation does not apply to them.
pub fn decode_pnts(bytes: &[u8], hints: &ContentHints) -> Result<DecodedPoints, ContentError> {
    let pnts = crate::parse(bytes).map_err(said)?;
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
    let colours = (pnts.colours != crate::Colours::None).then(|| {
        (0..n)
            .map(|i| pnts.colours.rgba8(i).unwrap_or([u8::MAX; 4]))
            .collect()
    });
    let normals = (pnts.normals != crate::Normals::None).then(|| {
        (0..n)
            .filter_map(|i| pnts.normals.get(i))
            .map(|v| place.normal(DVec3::from_array(v.map(f64::from))))
            .collect()
    });
    let rows: Vec<Option<usize>> = (0..n).map(|i| pnts.row_of(i)).collect();
    let columns = pnts
        .properties
        .iter()
        .filter_map(|p| column(p, &rows))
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
fn column(p: &crate::Property, rows: &[Option<usize>]) -> Option<PointColumn> {
    let components = p.column.components();
    let (components_u8, values) = match &p.column {
        crate::Column::Binary { components, values } => {
            (*components, gather(values, usize::from(*components), rows))
        }
        crate::Column::Json(_) => {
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
///
/// Reads this crate's own typed column and writes the core's. The two enums
/// carry the same eight widths, and the conversion is the gather itself: the
/// core owns the vocabulary a consumer reads, and this crate owns what the
/// file says.
fn gather(values: &crate::Values, components: usize, rows: &[Option<usize>]) -> Values {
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
        crate::Values::I8(v) => Values::I8(pick(v, components, rows)),
        crate::Values::U8(v) => Values::U8(pick(v, components, rows)),
        crate::Values::I16(v) => Values::I16(pick(v, components, rows)),
        crate::Values::U16(v) => Values::U16(pick(v, components, rows)),
        crate::Values::I32(v) => Values::I32(pick(v, components, rows)),
        crate::Values::U32(v) => Values::U32(pick(v, components, rows)),
        crate::Values::F32(v) => Values::F32(pick(v, components, rows)),
        crate::Values::F64(v) => Values::F64(pick(v, components, rows)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuile_core::content::Codecs;

    /// **A pnts tile is recognised by its own magic and by nothing else.**
    #[test]
    fn a_pnts_tile_is_recognised_and_nothing_else_is() {
        let codec = PntsCodec;
        assert!(codec.recognises(b"pntsxxxx"));
        for other in [&b"glTFxxxx"[..], b"b3dmxxxx", b"i3dmxxxx", b""] {
            assert!(!codec.recognises(other), "{other:?}");
        }
    }

    /// **A registry holding this codec alone names a pnts tile.**
    #[test]
    fn the_registry_names_what_this_codec_reads() {
        let codecs = Codecs::new().with(PntsCodec::shared());
        assert_eq!(codecs.format(b"pntsxxxx").expect("named").0, PNTS);
    }
}
