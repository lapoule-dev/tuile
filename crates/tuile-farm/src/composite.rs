// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Frames laid over a range of a film's mezzanine, before the join.
//!
//! ```text
//! render segments (IDR forced on CompositeOrder::key_frames: the range's first frame, the one after its last)
//!   └─ composite: fetch the range (assemble::fetch_range) ─► decode it ─► lay a still or a clip ─► encode it
//!        └─ one piece, key frame to key frame, beside the segments in their store
//!             └─ the host's join (assemble::Join): the segments cut on those key frames,
//!                the piece in the range's place (concat::join_pieces) ─► compress
//! ```
//!
//! The composite makes the piece; where it goes is the host's join's to
//! say, as for any piece of the host's own: tuile does not cut the film
//! for it. The piece carries exactly the range's frames, so the joined
//! film carries every frame the receipts add up to, which
//! [`crate::assemble::gather_joined`] checks.
//!
//! A layer covers each view of the picture (one, or two side by side for
//! a stereo film's eyes): scaled to cover it, centred, zoomed slowly from
//! [`CompositeOrder::zoom`]'s first value to its second over the range,
//! faded in from the film and back out to it over
//! [`CompositeOrder::fade_seconds`] at either end. A clip is resampled to
//! the film's cadence, its last picture held if it is shorter than the
//! range; its sound is not read.
//!
//! The piece is encoded by the render's own encoder — its codec and
//! bitrate are in the order — so that its stream description is the
//! render's and the join takes it as it is.
//!
//! This module is the contract; the decode, the composite and the encode
//! are the render service's (`tuile-film-native`).

use serde::{Deserialize, Serialize};

use crate::compress::Store;

/// What is laid over the frames: a key in the run store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", deny_unknown_fields)]
pub enum Layer {
    /// A picture the `image` crate reads (JPEG, PNG), upright as it is
    /// stored: its orientation is its maker's to have applied.
    Still { key: String },
    /// A film: its first H.264 or HEVC video track, turned as its track
    /// header says; its sound is not read.
    Clip { key: String },
}

impl Layer {
    pub fn key(&self) -> &str {
        match self {
            Layer::Still { key } | Layer::Clip { key } => key,
        }
    }
}

fn one() -> u32 {
    1
}

fn no_zoom() -> (f64, f64) {
    (1.0, 1.0)
}

/// Frames `first..=last` of a render (numbered as its receipts number
/// them) with a layer laid over, as the render service is asked for it
/// (`POST /composite`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeOrder {
    /// The run's prefix in the run store.
    pub run: String,
    /// The render whose receipts name the segments: those that hold the
    /// range must be in, the others need not be.
    pub render_id: String,
    /// Where the render's segments are; the piece goes there too, under
    /// [`Self::out`].
    #[serde(default)]
    pub segments: Store,
    /// Frames a second of the film.
    pub fps: f64,
    pub first: u64,
    pub last: u64,
    pub layer: Layer,
    /// Seconds of the fade in from the film, and of the fade out back to
    /// it; at most a quarter of the range each. 0: cut.
    #[serde(default)]
    pub fade_seconds: f64,
    /// The layer's zoom at the range's first frame and at its end (1: it
    /// just covers a view), changing linearly between.
    #[serde(default = "no_zoom")]
    pub zoom: (f64, f64),
    /// Views side by side in the picture, each given the layer: 2 for a
    /// stereo film's eyes packed side by side, the layer at the screen's
    /// depth.
    #[serde(default = "one")]
    pub views: u32,
    /// The render's encoder, as its segments were asked for it
    /// (`RenderSpec::codec`), and its megabits a second (`RenderSpec::mbps`):
    /// the piece must be the same stream for the join to take it.
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    /// The piece's key in the segments' store.
    pub out: String,
}

impl CompositeOrder {
    pub fn frames(&self) -> u64 {
        self.last + 1 - self.first
    }

    /// The frames a key frame is forced on in the render
    /// (`SegmentOrder::key_frames`): the first, where the range is decoded
    /// from and the piece starts, and the one after the last, where the
    /// host's join takes the render back up.
    pub fn key_frames(&self) -> [u64; 2] {
        [self.first, self.last + 1]
    }
}

/// What a composite made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositeDone {
    /// The piece's key in the segments' store.
    pub key: String,
    pub frames: u64,
    pub bytes: u64,
    /// The render's segments and the layer, fetched.
    pub fetch_seconds: f64,
    /// Decode, composite and encode, which run together.
    pub composite_seconds: f64,
}

/// The layer's opacity at frame `t` of `n` (from 0), the fade lasting
/// `fade` frames at either end, at most a quarter of the range: 0 on the
/// first and last frames — the film's own picture — and 1 between the
/// fades.
pub fn opacity(t: u64, n: u64, fade: f64) -> f32 {
    let fade = fade.min(n as f64 / 4.0);
    if fade < 1.0 {
        return 1.0;
    }
    let from_edge = t.min(n.saturating_sub(1).saturating_sub(t)) as f64;
    (from_edge / fade).min(1.0) as f32
}

/// The layer's zoom at frame `t` of `n` (from 0): `from` on the first,
/// moving linearly by an `n`th of the way each frame.
pub fn zoom_at(t: u64, n: u64, (from, to): (f64, f64)) -> f64 {
    from + (to - from) * t as f64 / n.max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fade starts and ends on the film's own picture, is symmetric,
    /// and opaque between; one longer than a quarter of the range is held
    /// to a quarter.
    #[test]
    fn the_layer_fades_in_from_the_film_and_back_out_to_it() {
        let n = 90;
        let fade = 15.0;
        assert_eq!(opacity(0, n, fade), 0.0);
        assert_eq!(opacity(n - 1, n, fade), 0.0);
        assert_eq!(opacity(45, n, fade), 1.0);
        for t in 0..n {
            assert_eq!(opacity(t, n, fade), opacity(n - 1 - t, n, fade), "{t}");
        }
        assert!((opacity(5, n, fade) - 5.0 / 15.0).abs() < 1e-6);
        assert_eq!(opacity(15, n, fade), 1.0);
        // Twelve frames: fades of three, whatever was asked.
        assert!((opacity(1, 12, 15.0) - 1.0 / 3.0).abs() < 1e-6);
        assert_eq!(opacity(0, 12, 0.0), 1.0, "no fade: a cut");
    }

    /// The zoom moves from its first value by an `n`th of the way a frame
    /// (`1 + 0.08 · t / n`).
    #[test]
    fn the_zoom_moves_linearly_over_the_range() {
        assert_eq!(zoom_at(0, 100, (1.0, 1.08)), 1.0);
        assert!((zoom_at(50, 100, (1.0, 1.08)) - 1.04).abs() < 1e-12);
        assert!((zoom_at(99, 100, (1.0, 1.08)) - 1.0792).abs() < 1e-12);
    }

    /// An order reads from JSON with only what it must say; its key
    /// frames follow from its frames.
    #[test]
    fn an_order_reads_from_json_and_says_its_key_frames() {
        let order: CompositeOrder = serde_json::from_value(serde_json::json!({
            "run": "1/2", "render_id": "r", "fps": 30.0,
            "first": 121, "last": 270,
            "layer": {"kind": "still", "key": "1/2/media/0.jpg"},
            "codec": "mezzanine", "out": "1/2/pieces/0.mp4",
        }))
        .expect("an order");
        assert_eq!(
            (order.views, order.zoom, order.fade_seconds),
            (1, (1.0, 1.0), 0.0)
        );
        assert_eq!(order.segments, Store::Run);
        assert_eq!(order.frames(), 150);
        assert_eq!(order.key_frames(), [121, 271]);
        assert_eq!(order.layer.key(), "1/2/media/0.jpg");
        assert!(serde_json::from_value::<CompositeOrder>(serde_json::json!({
            "run": "1/2", "render_id": "r", "fps": 30.0, "first": 1, "last": 2,
            "layer": {"kind": "still", "key": "k"}, "codec": "mezzanine", "out": "o",
            "zoom_to": 1.08,
        }))
        .is_err());
    }

    /// The key frames an order asks of the render are where its range is
    /// fetched from and where the host's join takes the render back up:
    /// frames 5..=9 of a render of two segments (1..=6, 7..=12) fetched
    /// from both, then a piece of five frames put in their place by the
    /// host's join — the film carries every frame the receipts say, the
    /// render's on either side of the piece.
    #[tokio::test]
    async fn the_piece_takes_the_range_s_place_in_the_host_s_join() {
        use crate::assemble::{fetch_range, gather_joined, Gathered, Receipt, RunKeys};
        use crate::concat::{join_pieces, write_test_segment_with};
        use crate::{ObjectRunStore, RunStore, Tuning};
        use tuile_mp4::film::Piece;
        let order: CompositeOrder = serde_json::from_value(serde_json::json!({
            "run": "renders/r", "render_id": "e1", "segments": "mezzanine", "fps": 60.0,
            "first": 5, "last": 9,
            "layer": {"kind": "still", "key": "renders/r/media/0.png"},
            "codec": "mezzanine", "out": "renders/r/pieces/0.mp4",
        }))
        .expect("an order");
        let [key_in, key_out] = order.key_frames();
        let root = tempfile::tempdir().expect("tempdir");
        let receipts =
            ObjectRunStore::local(&root.path().join("run"), Tuning::default()).expect("store");
        let mezzanine =
            ObjectRunStore::local(&root.path().join("mezz"), Tuning::default()).expect("store");
        let run = RunKeys::new(&order.run, &order.render_id);
        let sps = [0x67, 0x64, 0x00, 0x0c, 0xac, 0xd9, 0x42];
        for (task, first, last) in [(0u32, 1u64, 6u64), (1, 7, 12)] {
            let receipt = root.path().join(format!("{task}.json"));
            let r = Receipt {
                task,
                first,
                last,
                segments: vec![u64::from(task)],
            };
            std::fs::write(&receipt, serde_json::to_vec(&r).expect("json")).expect("write");
            receipts
                .put(&receipt, &run.receipt(task))
                .await
                .expect("put");
            let segment = root.path().join(format!("s{task}.mp4"));
            let keys = |i: u32| {
                let f = first + u64::from(i);
                i == 0 || f == key_in || f == key_out
            };
            write_test_segment_with(
                &segment,
                (last + 1 - first) as u32,
                &sps,
                task as u8,
                &keys,
                false,
            )
            .expect("segment");
            mezzanine
                .put(&segment, &run.segment(u64::from(task)))
                .await
                .expect("put");
        }
        let work = tempfile::tempdir().expect("tempdir");
        let range = fetch_range(
            &receipts,
            &mezzanine,
            &run,
            (order.first, order.last),
            &work.path().join("range"),
        )
        .await
        .expect("the range");
        let runs: Vec<_> = range.iter().map(|(_, samples)| samples.clone()).collect();
        assert_eq!(runs, [4..6, 0..3]);
        // The composite's piece, as many frames as the range, beside the
        // segments; the host fetches it before its join.
        let piece = root.path().join("piece.mp4");
        write_test_segment_with(&piece, order.frames() as u32, &sps, 9, &|i| i == 0, false)
            .expect("piece");
        mezzanine.put(&piece, &order.out).await.expect("put");
        let fetched = work.path().join("piece.mp4");
        mezzanine.get(&order.out, &fetched).await.expect("get");
        let (first, last) = (order.first, order.last);
        let gathered = gather_joined(
            &receipts,
            &mezzanine,
            &run,
            2,
            &work.path().join("join"),
            Some(order.fps),
            Box::new(move |segments, film_first, film| {
                // Segment 0 holds frames 1..=6, segment 1 frames 7..=12.
                join_pieces(
                    &[
                        Piece::cut(&segments[0], 0..(first - film_first) as usize),
                        Piece::whole(&fetched),
                        Piece::cut(&segments[1], (last + 1 - 7) as usize..6),
                    ],
                    film,
                    true,
                )
            }),
            &crate::progress::Progress::new(),
        )
        .await
        .expect("joined");
        let Gathered::Joined { path, frames, .. } = gathered else {
            panic!("joined: {gathered:?}")
        };
        assert_eq!(frames, 12);
        let bytes = std::fs::read(&path).expect("film");
        let track = tuile_mp4::film::read_track(&mut std::io::Cursor::new(&bytes))
            .expect("read")
            .expect("track");
        let tags: Vec<u8> = track
            .samples
            .iter()
            .map(|s| bytes[s.offset as usize + 5])
            .collect();
        assert_eq!(tags, [0, 0, 0, 0, 9, 9, 9, 9, 9, 1, 1, 1]);
    }
}
