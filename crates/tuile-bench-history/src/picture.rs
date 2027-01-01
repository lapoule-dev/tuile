// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A run's pictures, so that clicking an anomaly shows the frame it happened
//! on.
//!
//! # The frame shown is the frame asked for
//!
//! This is the whole of the design, and it is the one thing that could quietly
//! be wrong. Seeking in a video file lands on a key frame and plays forward:
//! ask for frame 150 and a player will happily show you 144 and say nothing.
//! For a tool whose entire job is to show the one bad frame, that is a silent
//! lie of exactly the kind this project has been bitten by.
//!
//! It is avoided by never seeking in a file. A bench session's `/video` is
//! **one message per drawn frame, in drawn order, with no B-frames**
//! (`docs/23-flight-bench.md` §3.4), and the message's `sequence` *is* the
//! drawn frame. So this route hands back the access units from the key frame
//! at or before frame *n* through frame *n*, in order, and the reader feeds
//! exactly those to a decoder. The *n*-th picture out is drawn frame *n*. Not
//! approximately: the decoder is given the frames, not a file and a timestamp.
//!
//! The answer says which frame each unit is, so a reader that somehow ends up
//! with fewer pictures than it was given units can say which frame it is
//! showing rather than claim the one that was asked for.
//!
//! # What it costs
//!
//! At most `gop - 1` units are decoded to reach the frame. The manifest states
//! the cadence (`capture.gop`); the run measured today says 60, so a frame
//! just after a key frame costs one unit and one just before the next costs
//! sixty. That is the honest lever if it ever hurts, and it is a change to how
//! runs are **recorded**, not to this reader.
//!
//! # Two codecs, on purpose
//!
//! The runs in the store today are AV1 (the software encoder), and the
//! contract allows H.264 where a hardware encoder exists. This route does not
//! care: it moves access units and reports the codec string the manifest
//! wrote. Deciding whether a browser can decode them belongs to the browser,
//! which is the only thing that knows.

use crate::key::RunKey;
use crate::session::{self, summary};
use crate::store::{Error, Store};
use crate::wire::{Picture, PictureUnit};

/// The run's pictures, one message per drawn frame.
pub const VIDEO: &str = "/video";

/// How many times the read widens before giving up on narrowing at all.
const WIDENINGS: u32 = 3;

/// Where in a topic's chunks the frames leading to `frame` should sit, as a
/// fraction of the topic's own chunks in order.
///
/// `None` once the widening has gone as far as it usefully can: then the whole
/// of the video is read, which is right but slow, and beats showing nothing.
fn slice_for(frame: u64, gop: u64, drawn: u64, widening: u32) -> Option<(f64, f64)> {
    if widening + 1 >= WIDENINGS {
        return None;
    }
    let span = gop.saturating_mul(u64::from(widening) + 1);
    let from = frame.saturating_sub(span);
    let to = frame.saturating_add(gop);
    #[allow(clippy::cast_precision_loss)]
    let fraction = |n: u64| n as f64 / drawn.max(1) as f64;
    Some((fraction(from), fraction(to)))
}

/// Whether a picture actually holds the run of units that decodes `frame`.
fn reaches(picture: &Picture, frame: u64) -> bool {
    picture
        .units
        .first()
        .is_some_and(|first| first.key_frame && first.frame <= frame)
        && picture.units.last().is_some_and(|last| last.frame >= frame)
}

/// The key-frame cadence the run was recorded with (§3.3 `capture.gop`).
async fn records_gop(store: &Store, key: &str) -> Option<u64> {
    let records = store.records(key).await.ok()??;
    records.manifest["capture"]["gop"]
        .as_u64()
        .filter(|n| *n > 0)
}

/// How many drawn frames separate key frames when the manifest does not say.
///
/// Used only to bound the search backwards for an entry point; the units
/// themselves say which of them is a key frame, so a wrong guess here costs a
/// longer read and never a wrong picture.
const GOP_WHEN_UNSTATED: u64 = 60;

/// The units needed to decode drawn frame `frame` of a run, and nothing else.
///
/// # Errors
/// Whatever the store answers, a session that does not read as MCAP, and a run
/// whose `/video` is absent — which is a state, not a failure: a run recorded
/// before the pictures were kept says so, rather than returning a blank.
pub async fn picture(
    store: &Store,
    run: &RunKey,
    total: u64,
    frame: u64,
) -> Result<Picture, Error> {
    let key = run.session();
    let summary = summary(store, &key, total).await?;
    let has_video = summary.channels.values().any(|c| c.topic == VIDEO);
    if !has_video {
        return Ok(Picture::without_pictures(
            run.path(),
            "This run kept no pictures: its session carries no video at all. \
             Runs recorded before the capture wrote one have none, and there is \
             nothing to show rather than something that failed to load.",
        ));
    }

    // The drawn frame is the MCAP message's `sequence`, not a field of the
    // payload (§3.4: the established schema has no field for the contract's
    // keys, so the header carries them). So the messages are read with their
    // headers and the sequence is put beside the payload.
    let gop = records_gop(store, &key).await.unwrap_or(GOP_WHEN_UNSTATED);
    let drawn = summary
        .stats
        .as_ref()
        .map_or(0, |stats| stats.message_count)
        .max(1);

    // Read the slice of the video's chunks the frame should be in, and widen
    // only if it turns out not to hold the run from the key frame through the
    // frame asked for. Correctness is the `sequence` filter in `assemble`, not
    // this estimate: too wide costs bytes, too narrow is caught here, and
    // neither can put a different picture under the frame's number.
    let mut picture = Picture::without_pictures(run.path(), "");
    for widening in 0..WIDENINGS {
        let slice = slice_for(frame, gop, drawn, widening);
        let messages = session::sequenced(store, &key, &summary, VIDEO, slice).await?;
        picture = assemble(&run.path(), &messages, frame, gop);
        if slice.is_none() || reaches(&picture, frame) {
            break;
        }
    }
    if let Ok(Some(records)) = store.records(&key).await {
        picture.codec = records.manifest["capture"]["codec"]
            .as_str()
            .map(str::to_owned);
        picture.codec_string = records.manifest["capture"]["codec_string"]
            .as_str()
            .map(str::to_owned);
    }
    Ok(picture)
}

/// Pick the units that decode `frame`, from the topic as it was read. Pure, so
/// the rule that decides what a reader is given is tested without a store.
///
/// `messages` are `/video` payloads in drawn order, each carrying the drawn
/// frame in `sequence` (put there by the reader) and its access unit in
/// `data`.
#[must_use]
pub fn assemble(
    path: &str,
    messages: &[(u64, serde_json::Value)],
    frame: u64,
    gop_when_unstated: u64,
) -> Picture {
    let mut units: Vec<(u64, bool, String)> = Vec::new();
    for (sequence, message) in messages {
        let sequence = *sequence;
        let Some(data) = message["data"].as_str() else {
            continue;
        };
        let key = message["key_frame"].as_bool().unwrap_or_else(|| {
            // The contract's cadence when the message does not say: frame 0
            // and every gop-th frame (§3.4). Only ever used to find an entry
            // point — the decoder is still given every unit from it onwards,
            // so a wrong guess costs bytes, never a wrong picture.
            sequence % gop_when_unstated == 0
        });
        units.push((sequence, key, data.to_owned()));
    }
    units.sort_by_key(|(sequence, _, _)| *sequence);

    if units.is_empty() {
        return Picture::without_pictures(
            path.to_owned(),
            "This run's video carries no frames this reader could make sense of.",
        );
    }

    // The frame actually shown: the one asked for when it is there, and
    // otherwise the last one the run drew. Said rather than silently swapped.
    let last = units.last().map_or(0, |(s, _, _)| *s);
    let shown = frame.min(last);

    // The entry point: the last key frame at or before the frame shown. If the
    // run opens without one — which the contract forbids, but a file is a file
    // — start at the beginning and say so.
    let entry = units
        .iter()
        .rposition(|(sequence, key, _)| *key && *sequence <= shown);
    let from = entry.unwrap_or(0);
    let to = units
        .iter()
        .rposition(|(sequence, _, _)| *sequence <= shown)
        .unwrap_or(from);

    let chosen: Vec<PictureUnit> = units
        .get(from..=to)
        .unwrap_or_default()
        .iter()
        .map(|(sequence, key, data)| PictureUnit {
            frame: *sequence,
            key_frame: *key,
            data: data.clone(),
        })
        .collect();

    let mut notes = Vec::new();
    if shown != frame {
        notes.push(format!(
            "This run drew {} frames, so frame {frame} is not one of them. \
             Frame {shown} is shown instead.",
            last + 1
        ));
    }
    if entry.is_none() {
        notes.push(
            "No key frame sits at or before this frame, so the whole of the run's video \
             is given: a decoder that cannot start here would otherwise show nothing \
             and say nothing."
                .to_owned(),
        );
    }

    Picture {
        path: path.to_owned(),
        asked: frame,
        frame: shown,
        codec: None,
        codec_string: None,
        units: chosen,
        notes,
        frames: last + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(frames: u64, gop: u64) -> Vec<(u64, serde_json::Value)> {
        (0..frames)
            .map(|n| {
                (
                    n,
                    serde_json::json!({
                        "key_frame": n % gop == 0,
                        "data": format!("frame-{n}"),
                    }),
                )
            })
            .collect()
    }

    /// The frame shown is the frame asked for, and the units handed over start
    /// at the key frame before it. This is the whole point: a decoder given
    /// exactly these, in order, puts out the asked-for frame last.
    #[test]
    fn the_units_run_from_the_key_frame_to_the_frame_asked_for() {
        let picture = assemble("a/run", &video(161, 60), 150, 60);
        assert_eq!(picture.asked, 150);
        assert_eq!(picture.frame, 150, "the frame asked for is the frame shown");
        assert!(picture.notes.is_empty(), "{:?}", picture.notes);

        let first = picture.units.first().expect("a first unit");
        assert_eq!(first.frame, 120, "the key frame at or before 150");
        assert!(first.key_frame);
        let last = picture.units.last().expect("a last unit");
        assert_eq!(last.frame, 150, "the last unit IS the frame asked for");
        assert_eq!(picture.units.len(), 31);
    }

    /// A frame just after a key frame costs one unit; the cadence is not a
    /// fixed price.
    #[test]
    fn a_frame_on_a_key_frame_costs_one_unit() {
        let picture = assemble("a/run", &video(161, 60), 120, 60);
        assert_eq!(picture.units.len(), 1);
        assert_eq!(picture.frame, 120);
    }

    /// A frame the run never drew is not invented. The last frame is shown and
    /// the answer says so, rather than returning the asked-for number over a
    /// different picture.
    #[test]
    fn a_frame_the_run_never_drew_is_said_not_faked() {
        let picture = assemble("a/run", &video(161, 60), 5_000, 60);
        assert_eq!(picture.asked, 5_000);
        assert_eq!(picture.frame, 160);
        assert_eq!(picture.frames, 161);
        assert!(
            picture
                .notes
                .iter()
                .any(|n| n.contains("frame 160 is shown") || n.contains("Frame 160 is shown")),
            "{:?}",
            picture.notes
        );
    }

    /// The server promises the units decode to the frame asked for. A reader
    /// checks rather than trusts: a promise nobody checks is one that quietly
    /// stops being kept, and what it guards is the only thing this view must
    /// never get wrong.
    #[test]
    fn the_units_are_checked_to_reach_the_frame_asked_for() {
        let good = assemble("a/run", &video(161, 60), 122, 60);
        assert!(good.reaches_the_frame());

        let mut short = good.clone();
        short.units.pop();
        assert!(
            !short.reaches_the_frame(),
            "stops short of the frame asked for"
        );

        let mut headless = good.clone();
        headless.units.remove(0);
        assert!(
            !headless.reaches_the_frame(),
            "starts where a decoder cannot start"
        );
    }

    /// A run with no `/video` messages at all is a state with a sentence, not
    /// a blank rectangle and not an error.
    #[test]
    fn a_run_without_pictures_says_so() {
        let picture = assemble("a/run", &[], 0, 60);
        assert!(picture.units.is_empty());
        assert_eq!(picture.frames, 0);
        assert!(!picture.notes.is_empty());
        assert!(picture.standing().is_some(), "said, not blanked");
        assert!(assemble("a/run", &video(10, 5), 0, 5).standing().is_none());
    }

    /// When a message does not say whether it is a key frame, the contract's
    /// cadence is used to find an entry point — and because every unit from
    /// that point on is still handed over, guessing the cadence wrong costs
    /// bytes and never a wrong picture.
    #[test]
    fn a_wrong_cadence_costs_bytes_and_never_a_wrong_picture() {
        let plain: Vec<_> = (0..100u64)
            .map(|n| (n, serde_json::json!({ "data": format!("frame-{n}") })))
            .collect();
        let tight = assemble("a/run", &plain, 75, 25);
        let loose = assemble("a/run", &plain, 75, 50);
        assert_eq!(tight.frame, 75);
        assert_eq!(loose.frame, 75);
        assert_eq!(
            tight.units.last().expect("a unit").frame,
            loose.units.last().expect("a unit").frame,
            "both end on the frame asked for"
        );
        assert!(
            tight.units.len() < loose.units.len(),
            "a tighter cadence reads less, and both are right"
        );
    }
}
