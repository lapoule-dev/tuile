// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A stored session's topics, read **by byte ranges**.
//!
//! A `session.mcap` is tens of megabytes to a few gigabytes: the pictures are
//! in it. Nothing here downloads one. The MCAP reader this module drives is
//! the `mcap` crate's sans-io one: it asks for byte ranges and is handed them,
//! so the only bytes that leave the store are the file's summary section and
//! the chunks that hold the topics asked for. `/anomalies` sits in chunks of
//! its own (`docs/23-flight-bench.md` §3.4), which is what makes a strip cost
//! a few hundred kilobytes instead of the film.
//!
//! The strips come from `/anomalies` when the checker has written it, because
//! those rows already carry each frame's instant, its wall time and its
//! duration beside the detectors' figures (§3.7). A run the checker has not
//! read yet has no strips at all, and the answer **says so** rather than
//! showing five empty strips, which a reader would read as "nothing wrong
//! here".

use std::collections::BTreeMap;

use mcap::sans_io::{IndexedReadEvent, IndexedReader, IndexedReaderOptions};
use mcap::sans_io::{SummaryReadEvent, SummaryReader};

use crate::compare::FIGURES;
use crate::key::RunKey;
use crate::store::{Error, Store};
use crate::wire::{DetectorRows, Segment, Strips};

/// The rows the checker writes, one message per drawn frame per detector.
pub const ANOMALIES: &str = "/anomalies";

/// One message per drawn frame: its ordinal, its step and the tape instant it
/// drew.
pub const PACE: &str = "/viewer/pace";

/// The flight as composed, one message: the scenario's segments.
pub const FLIGHT_SEGMENTS: &str = "/flight/segments";

/// The messages of one topic, in the order the file holds them.
type Messages = Vec<serde_json::Value>;

/// How many chunk reads are in flight at once.
///
/// Measured, not guessed. The sans-io reader asks for one chunk at a time, and
/// served one at a time each is a round trip of its own: a 161-frame run
/// 21 MB long took **110 seconds** to answer a strip that way, because its
/// three topics are spread through the chunks that also hold the pictures.
/// Nothing about that is the amount of data — it is the waiting.
///
/// So the chunks a read needs are worked out from the summary's own index
/// before the reader is driven, and fetched together. The reads stay ranged:
/// the same bytes leave the store, in the same pieces, at the same offsets.
/// What changes is that the store is asked for them at once.
///
/// Sixteen rather than all of them: a session of a few gigabytes has thousands
/// of chunks, and a reader that opens thousands of connections is a reader
/// that gets refused. Sixteen is the same quota the engine's fetchers settle
/// on for the same reason.
pub const CHUNK_READS_IN_FLIGHT: usize = 16;

/// How much of the object one read of the summary section brings back.
///
/// Measured, not guessed, and it is the whole of the difference between a
/// strip that answers and one nobody waits for. The sans-io summary reader
/// asks for what it needs *record by record* — a footer, a channel, a schema,
/// one chunk index, the next — and a 161-frame session has hundreds of those.
/// Served a request apiece against an object store two hundred milliseconds
/// away, that is **two to seven minutes** to read a section a few hundred
/// kilobytes long, and the bytes were never the cost: the waiting was.
///
/// So a read brings back a window and the reader is served out of it. The
/// summary section is contiguous and sits at the end of the file, so the first
/// window usually holds the whole of it and no second read happens at all.
///
/// A mebibyte because it is large enough to swallow that section whole for a
/// session of any length this bench writes, and small enough that a run whose
/// section is smaller has not paid for a film.
const SUMMARY_WINDOW: u64 = 1 << 20;

/// Read a session's summary section over ranged reads.
///
/// The sans-io reader asks for seeks and reads; this hands it ranges of the
/// object and nothing else. Reads are served out of a window
/// (`SUMMARY_WINDOW`) rather than one request per record.
///
/// # Errors
/// Whatever the store answers, and a file whose summary section does not read
/// as MCAP.
pub async fn summary(store: &Store, key: &str, total: u64) -> Result<mcap::Summary, Error> {
    let mut reader = SummaryReader::new();
    let mut at: u64 = 0;
    // The window in hand: where it starts, and its bytes.
    let mut window: (u64, Vec<u8>) = (0, Vec::new());
    let mut reads: u64 = 0;
    while let Some(event) = reader.next_event() {
        match event.map_err(|source| mcap_error(key, &source))? {
            SummaryReadEvent::SeekRequest(to) => {
                at = match to {
                    std::io::SeekFrom::Start(n) => n,
                    std::io::SeekFrom::End(n) => total.saturating_add_signed(n),
                    std::io::SeekFrom::Current(n) => at.saturating_add_signed(n),
                };
                reader.notify_seeked(at);
            }
            SummaryReadEvent::ReadRequest(want) => {
                let want_end = at.saturating_add(want as u64).min(total);
                let held = at >= window.0
                    && want_end <= window.0.saturating_add(window.1.len() as u64)
                    && !window.1.is_empty();
                if !held {
                    // A window from here, never less than what was asked for:
                    // a read larger than the window must still be answered.
                    let end = at
                        .saturating_add(SUMMARY_WINDOW.max(want as u64))
                        .min(total);
                    window = (
                        at,
                        store.range(key, at..end).await?.ok_or_else(|| {
                            Error::Refused(format!("{key} is no longer in the store"))
                        })?,
                    );
                    reads += 1;
                }
                let from = at.saturating_sub(window.0) as usize;
                let bytes = window.1.get(from..).unwrap_or_default();
                let into = reader.insert(want);
                let got = bytes.len().min(into.len());
                into[..got].copy_from_slice(&bytes[..got]);
                reader.notify_read(got);
                at = at.saturating_add(got as u64);
                if got == 0 {
                    break;
                }
            }
        }
    }
    tracing::debug!(key, reads, "summary section read");
    reader.finish().ok_or_else(|| {
        Error::Refused(format!(
            "{key} carries no summary section: it is still being written"
        ))
    })
}

/// Read the messages of the named topics, fetching only the chunks that hold
/// them.
///
/// # Errors
/// Whatever the store answers, and a file that does not read as MCAP. A
/// message whose payload is not JSON is left out rather than failing the read:
/// the session's topics are JSON by contract (§3.4), and one record the
/// contract does not describe must not hide every other row.
pub async fn topics(
    store: &Store,
    key: &str,
    summary: &mcap::Summary,
    wanted: &[&str],
) -> Result<BTreeMap<String, Messages>, Error> {
    let mut out: BTreeMap<String, Messages> = BTreeMap::new();
    let present: Vec<String> = summary
        .channels
        .values()
        .map(|c| c.topic.clone())
        .filter(|t| wanted.contains(&t.as_str()))
        .collect();
    if present.is_empty() {
        return Ok(out);
    }
    // The chunks these topics live in, fetched together before the reader is
    // driven. Everything after this point is local work.
    let held = chunks(store, key, summary, &present, None).await?;

    let options = IndexedReaderOptions::new().include_topics(present);
    let mut reader = IndexedReader::new_with_options(summary, options)
        .map_err(|source| mcap_error(key, &source))?;
    loop {
        let fetch = match reader.next_event() {
            None => break,
            Some(Err(source)) => return Err(mcap_error(key, &source)),
            Some(Ok(IndexedReadEvent::ReadChunkRequest { offset, length })) => {
                Some((offset, length))
            }
            Some(Ok(IndexedReadEvent::Message { header, data })) => {
                if let Some(channel) = summary.channels.get(&header.channel_id) {
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) {
                        out.entry(channel.topic.clone()).or_default().push(value);
                    }
                }
                None
            }
        };
        if let Some((offset, length)) = fetch {
            // A chunk the index did not name: asked for on its own rather than
            // failing, because the reader is the authority on what it needs and
            // `chunks` is an optimisation, never a filter the answer depends on.
            let bytes = match held.get(&offset) {
                Some(bytes) => bytes.clone(),
                None => {
                    let end = offset.saturating_add(length as u64);
                    store
                        .range(key, offset..end)
                        .await?
                        .ok_or_else(|| Error::Refused(format!("{key} is no longer in the store")))?
                }
            };
            reader
                .insert_chunk_record_data(offset, &bytes)
                .map_err(|source| mcap_error(key, &source))?;
        }
    }
    Ok(out)
}

/// The chunk records that hold the named topics, fetched together.
///
/// Which chunks those are is in the summary already: every chunk index names
/// the channels whose messages are in its chunk. So the set is known before a
/// single byte is asked for, and the reads go out at once rather than one
/// round trip after another (`CHUNK_READS_IN_FLIGHT`).
///
/// # Errors
/// Whatever the store answers.
/// `slice` narrows the read to a fraction of those chunks, in order; `None`
/// takes all of them. A picture wants thirty frames out of a session of
/// thousands, and the index is what makes that cost thirty frames rather than
/// the whole file — reading 21 MB to show one frame would be the same mistake
/// as reading a whole session to answer a question about one figure.
///
/// The fraction is an estimate: the index carries times and byte offsets, not
/// frame numbers. One chunk of slack is taken either side, and the caller
/// checks what came back and widens if it fell short — so too wide costs bytes
/// and too narrow costs a second read, and neither can return a wrong frame.
async fn chunks(
    store: &Store,
    key: &str,
    summary: &mcap::Summary,
    topics: &[String],
    slice: Option<(f64, f64)>,
) -> Result<std::collections::HashMap<u64, Vec<u8>>, Error> {
    use futures_util::StreamExt;

    let channels: std::collections::HashSet<u16> = summary
        .channels
        .iter()
        .filter(|(_, c)| topics.contains(&c.topic))
        .map(|(id, _)| *id)
        .collect();
    let mut holding: Vec<(u64, u64)> = summary
        .chunk_indexes
        .iter()
        .filter(|index| {
            index
                .message_index_offsets
                .keys()
                .any(|id| channels.contains(id))
        })
        .map(|index| (index.chunk_start_offset, index.chunk_length))
        .collect();
    holding.sort_unstable();
    let wanted = narrow(holding, slice);

    tracing::debug!(
        key,
        chunks = wanted.len(),
        bytes = wanted.iter().map(|(_, n)| n).sum::<u64>(),
        "fetching the chunks that hold the topics"
    );
    let reads = futures_util::stream::iter(wanted.into_iter().map(|(offset, length)| async move {
        let end = offset.saturating_add(length);
        let bytes = store
            .range(key, offset..end)
            .await?
            .ok_or_else(|| Error::Refused(format!("{key} is no longer in the store")))?;
        Ok::<_, Error>((offset, bytes))
    }))
    .buffer_unordered(CHUNK_READS_IN_FLIGHT);

    reads.collect::<Vec<_>>().await.into_iter().collect()
}

/// Keep the fraction of `holding` that `slice` names, with one chunk of slack
/// either side. Pure, so the arithmetic that decides what is read is tested
/// without a store.
fn narrow(holding: Vec<(u64, u64)>, slice: Option<(f64, f64)>) -> Vec<(u64, u64)> {
    let Some((from, to)) = slice else {
        return holding;
    };
    let count = holding.len();
    if count == 0 {
        return holding;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    let at = |f: f64| -> usize { (f.clamp(0.0, 1.0) * count as f64).floor() as usize };
    let lo = at(from).saturating_sub(1);
    let hi = (at(to) + 1).min(count - 1);
    holding.get(lo..=hi).unwrap_or(&holding).to_vec()
}

fn mcap_error(key: &str, source: &mcap::McapError) -> Error {
    Error::Refused(format!("{key} does not read as MCAP: {source}"))
}

/// One run's per-frame rows, read from its session by ranges.
///
/// # Errors
/// Whatever the store answers, and a session that does not read as MCAP.
pub async fn strips(store: &Store, run: &RunKey, total: u64) -> Result<Strips, Error> {
    let session_key = run.session();
    let summary = summary(store, &session_key, total).await?;
    let read = topics(
        store,
        &session_key,
        &summary,
        &[ANOMALIES, PACE, FLIGHT_SEGMENTS],
    )
    .await?;
    Ok(assemble(
        &run.path(),
        read.get(ANOMALIES).map(Vec::as_slice).unwrap_or_default(),
        read.get(PACE).map(Vec::as_slice).unwrap_or_default(),
        read.get(FLIGHT_SEGMENTS)
            .and_then(|m| m.first())
            .unwrap_or(&serde_json::Value::Null),
    ))
}

/// Put the rows together, from the topics as they were read. Pure, so the
/// shape of an answer is tested without a store.
#[must_use]
pub fn assemble(
    path: &str,
    anomalies: &[serde_json::Value],
    pace: &[serde_json::Value],
    flight: &serde_json::Value,
) -> Strips {
    let mut out = Strips {
        path: path.to_owned(),
        ..Strips::default()
    };

    // The scenario's segments, when the session carries its flight.
    match flight.get("segments").and_then(|s| s.as_array()) {
        Some(segments) => {
            out.segments = segments
                .iter()
                .map(|s| Segment {
                    kind: s["kind"].as_str().unwrap_or("an unnamed kind").to_owned(),
                    start_s: s["start_s"].as_f64().unwrap_or(0.0),
                    end_s: s["end_s"].as_f64().unwrap_or(0.0),
                })
                .collect();
        }
        None => out.notes.push(
            "This run's session carries no flight (`/flight/segments`), so the \
             scenario's segments are not named on the axis."
                .to_owned(),
        ),
    }

    if anomalies.is_empty() {
        // An unchecked run still has a timeline; it has no detectors.
        for row in pace {
            let Some(frame) = row["frame"].as_u64() else {
                continue;
            };
            out.frame.push(frame as u32);
            out.tape_s.push(row["tape_s"].as_f64().unwrap_or(0.0));
        }
        out.notes.push(
            "The checker has not read this run: its session carries no `/anomalies`, \
             so there are no strips. The run's figures, where it has them, are its \
             summary's — an absent strip is not a clean one."
                .to_owned(),
        );
        return out;
    }

    // One message per drawn frame per detector (§3.7). The per-frame fields
    // repeat on each detector's message of the frame, so the first row of a
    // frame carries them.
    let mut rows: BTreeMap<String, DetectorRows> = FIGURES
        .iter()
        .map(|f| {
            (
                f.id.to_owned(),
                DetectorRows {
                    id: f.id.to_owned(),
                    ..DetectorRows::default()
                },
            )
        })
        .collect();
    let mut seen: Option<u64> = None;
    for row in anomalies {
        let Some(frame) = row["frame"].as_u64() else {
            continue;
        };
        if seen != Some(frame) {
            seen = Some(frame);
            out.frame.push(frame as u32);
            out.tape_s.push(row["tape_s"].as_f64().unwrap_or(0.0));
            out.wall_s.push(row["wall_s"].as_f64().unwrap_or(0.0));
            out.frame_s.push(row["frame_s"].as_f64().unwrap_or(0.0));
            // Every detector gets one entry a frame, so the columns stay the
            // same length even where a detector wrote no row for this frame.
            for rows in rows.values_mut() {
                rows.fraction.push(0.0);
                rows.magnitude.push(None);
                rows.events.push(0);
            }
        }
        let Some(detector) = row["detector"].as_str() else {
            continue;
        };
        // A detector this server does not know is ignored, never refused
        // (§3.7).
        let Some(rows) = rows.get_mut(detector) else {
            continue;
        };
        let last = rows.fraction.len().saturating_sub(1);
        if let Some(slot) = rows.fraction.get_mut(last) {
            *slot = row["fraction"].as_f64().unwrap_or(0.0);
        }
        if let Some(slot) = rows.magnitude.get_mut(last) {
            *slot = row["magnitude"].as_f64();
        }
        if let Some(slot) = rows.events.get_mut(last) {
            *slot = row["events"].as_u64().unwrap_or(0) as u32;
        }
    }
    // In the order of the figures, which is the owner's order of attention.
    out.detectors = FIGURES
        .iter()
        .filter_map(|f| rows.remove(f.id))
        .collect::<Vec<_>>();
    let empty: Vec<&str> = out
        .detectors
        .iter()
        .filter(|d| d.fraction.iter().all(|v| *v == 0.0) && d.events.iter().all(|e| *e == 0))
        .map(|d| d.id.as_str())
        .collect();
    if !empty.is_empty() {
        out.notes.push(format!(
            "These detectors flagged nothing anywhere in this run: {}. \
             A detector the checker could not evaluate writes no rows and reads \
             as flat here; the run's manifest names those under \
             `checker.unevaluated`.",
            empty.join(", ")
        ));
    }
    out
}

/// One topic's messages, each with the drawn frame its MCAP header names.
///
/// `/video` carries the contract's keys in the message header rather than in
/// the payload, because the established schema it uses has no field for them
/// (§3.4): `sequence` is the drawn frame. [`topics`] throws the header away,
/// which is right for every topic that carries its own keys and wrong for this
/// one.
///
/// `slice` narrows the read to a fraction of the topic's own chunks, in
/// order; `None` reads all of them. A picture wants thirty frames out of a
/// session of thousands, and the chunk index is what makes that cost thirty
/// frames rather than the whole file. The fraction is an estimate — the index
/// carries times and byte offsets, not frame numbers — but the caller filters
/// by `sequence` afterwards, so an estimate that is too wide costs bytes and
/// one that is too narrow is caught by the caller and widened. Neither can
/// put a different picture under a frame's number.
///
/// # Errors
/// Whatever the store answers, and a file that does not read as MCAP.
pub async fn sequenced(
    store: &Store,
    key: &str,
    summary: &mcap::Summary,
    topic: &str,
    slice: Option<(f64, f64)>,
) -> Result<Vec<(u64, serde_json::Value)>, Error> {
    let present: Vec<String> = summary
        .channels
        .values()
        .map(|c| c.topic.clone())
        .filter(|t| t == topic)
        .collect();
    if present.is_empty() {
        return Ok(Vec::new());
    }
    let held = chunks(store, key, summary, &present, slice).await?;
    let options = IndexedReaderOptions::new().include_topics(present);
    let mut reader = IndexedReader::new_with_options(summary, options)
        .map_err(|source| mcap_error(key, &source))?;
    let mut out = Vec::new();
    loop {
        let fetch = match reader.next_event() {
            None => break,
            Some(Err(source)) => return Err(mcap_error(key, &source)),
            Some(Ok(IndexedReadEvent::ReadChunkRequest { offset, length })) => {
                Some((offset, length))
            }
            Some(Ok(IndexedReadEvent::Message { header, data })) => {
                if let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) {
                    out.push((u64::from(header.sequence), value));
                }
                None
            }
        };
        if let Some((offset, length)) = fetch {
            let bytes = match held.get(&offset) {
                Some(bytes) => bytes.clone(),
                None => {
                    let end = offset.saturating_add(length as u64);
                    store
                        .range(key, offset..end)
                        .await?
                        .ok_or_else(|| Error::Refused(format!("{key} is no longer in the store")))?
                }
            };
            reader
                .insert_chunk_record_data(offset, &bytes)
                .map_err(|source| mcap_error(key, &source))?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spread(count: usize) -> Vec<(u64, u64)> {
        (0..count as u64).map(|n| (n * 1000, 1000)).collect()
    }

    /// A picture asks for thirty frames of a session that holds thousands.
    /// The index is what makes that cost thirty frames, and the slice is how
    /// this reader uses it: no slice reads everything, a slice reads a
    /// fraction, and the fraction carries a chunk of slack either side
    /// because it is an estimate of where a frame sits.
    #[test]
    fn a_slice_reads_a_fraction_of_the_chunks_not_all_of_them() {
        let all = spread(100);
        assert_eq!(
            narrow(all.clone(), None).len(),
            100,
            "no slice reads it all"
        );

        let middle = narrow(all.clone(), Some((0.50, 0.55)));
        assert!(
            middle.len() < 10,
            "a twentieth of a session is not most of it: {}",
            middle.len()
        );
        assert!(
            middle.contains(&(50_000, 1000)) && middle.contains(&(55_000, 1000)),
            "the slice holds what was asked for: {middle:?}"
        );
        // A chunk of slack either side, because the fraction is an estimate.
        assert!(middle.contains(&(49_000, 1000)), "{middle:?}");
        assert!(middle.contains(&(56_000, 1000)), "{middle:?}");
    }

    /// The ends are ends, not panics: a frame at the very start or the very
    /// end of a run is the ordinary case for a run that failed early.
    #[test]
    fn a_slice_at_either_end_stays_inside_the_chunks() {
        let all = spread(10);
        assert!(!narrow(all.clone(), Some((0.0, 0.05))).is_empty());
        assert!(!narrow(all.clone(), Some((0.95, 1.0))).is_empty());
        assert!(!narrow(all.clone(), Some((-5.0, 9.0))).is_empty());
        assert!(narrow(Vec::new(), Some((0.1, 0.2))).is_empty());
    }
    use serde_json::json;

    fn row(frame: u64, detector: &str, fraction: f64, events: u64) -> serde_json::Value {
        json!({
            "version": 1,
            "frame": frame,
            "step": frame,
            "tape_s": frame as f64 / 60.0,
            "wall_s": frame as f64 / 60.0,
            "frame_s": 1.0 / 60.0,
            "detector": detector,
            "pixels": 0,
            "fraction": fraction,
            "magnitude": if fraction > 0.0 { json!(12.0) } else { json!(null) },
            "events": events,
            "segment": 0,
        })
    }

    /// The rows of one frame, in the order §3.7 writes them, become one entry
    /// per detector at that frame.
    #[test]
    fn the_rows_of_a_frame_become_one_entry_a_detector() {
        let anomalies = vec![
            row(0, "holes", 0.0, 0),
            row(0, "download_delay", 0.0, 0),
            row(0, "flicker", 0.0, 0),
            row(0, "texture_change", 0.0, 0),
            row(0, "vertex_change", 0.0, 0),
            row(1, "holes", 0.25, 1),
            row(1, "download_delay", 0.0, 2),
            row(1, "flicker", 0.0, 0),
            row(1, "texture_change", 0.0, 0),
            row(1, "vertex_change", 0.0, 0),
        ];
        let strips = assemble("viewer/ground/s/d/v/r", &anomalies, &[], &json!(null));
        assert_eq!(strips.frames(), 2);
        assert_eq!(strips.frame, [0, 1]);
        assert_eq!(strips.detectors.len(), FIGURES.len());
        // The detectors come in the owner's order of attention (§1).
        let order: Vec<&str> = strips.detectors.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            order,
            [
                "holes",
                "download_delay",
                "flicker",
                "texture_change",
                "vertex_change"
            ]
        );
        let holes = strips.detector("holes").expect("the holes rows");
        assert_eq!(holes.fraction, [0.0, 0.25]);
        assert_eq!(holes.magnitude, [None, Some(12.0)]);
        assert_eq!(holes.events, [0, 1]);
        // Every column is as long as the frame column: a strip is drawn
        // against frames, and a short column would draw against the wrong ones.
        for d in &strips.detectors {
            assert_eq!(d.fraction.len(), strips.frames(), "{}", d.id);
            assert_eq!(d.magnitude.len(), strips.frames(), "{}", d.id);
            assert_eq!(d.events.len(), strips.frames(), "{}", d.id);
        }
    }

    /// A frame for which a detector wrote no row still has an entry, so the
    /// strip draws against the right frame.
    #[test]
    fn a_detector_that_missed_a_frame_still_has_an_entry_for_it() {
        let anomalies = vec![row(0, "holes", 0.5, 1), row(1, "flicker", 0.25, 1)];
        let strips = assemble("viewer/ground/s/d/v/r", &anomalies, &[], &json!(null));
        assert_eq!(strips.frames(), 2);
        let holes = strips.detector("holes").expect("the holes rows");
        assert_eq!(holes.fraction, [0.5, 0.0]);
        let flicker = strips.detector("flicker").expect("the flicker rows");
        assert_eq!(flicker.fraction, [0.0, 0.25]);
    }

    /// §3.7: a reader ignores a detector it does not know, and never refuses a
    /// run for one.
    #[test]
    fn a_detector_this_server_does_not_know_is_ignored_not_refused() {
        let anomalies = vec![
            row(0, "holes", 0.5, 1),
            row(0, "a_detector_from_later", 1.0, 9),
        ];
        let strips = assemble("viewer/ground/s/d/v/r", &anomalies, &[], &json!(null));
        assert_eq!(strips.frames(), 1);
        assert_eq!(strips.detector("holes").expect("rows").fraction, [0.5]);
        assert!(strips.detector("a_detector_from_later").is_none());
    }

    /// A run the checker has not read has a timeline and no strips, and the
    /// answer says that: five flat strips read as a clean run.
    #[test]
    fn an_unchecked_run_is_said_to_be_unchecked_rather_than_shown_flat() {
        let pace = vec![
            json!({ "frame": 0, "step": 0, "tape_s": 0.0 }),
            json!({ "frame": 1, "step": 0, "tape_s": 1.0 / 60.0 }),
        ];
        let strips = assemble("viewer/ground/s/d/v/r", &[], &pace, &json!(null));
        assert_eq!(strips.frames(), 2);
        assert!(strips.detectors.is_empty());
        assert!(
            strips.notes.iter().any(|n| n.contains("no `/anomalies`")),
            "{:?}",
            strips.notes
        );
    }

    /// A detector that flagged nothing anywhere is said to be flat, because
    /// flat and never-evaluated look the same on a strip.
    #[test]
    fn a_detector_flat_over_the_whole_run_is_said_to_be_flat() {
        let anomalies = vec![row(0, "holes", 0.5, 1), row(0, "flicker", 0.0, 0)];
        let strips = assemble("viewer/ground/s/d/v/r", &anomalies, &[], &json!(null));
        let note = strips
            .notes
            .iter()
            .find(|n| n.contains("flagged nothing"))
            .expect("a note");
        assert!(note.contains("flicker"), "{note}");
        assert!(!note.contains("holes,"), "{note}");
    }

    #[test]
    fn the_scenarios_segments_come_from_the_flight_topic() {
        let flight = json!({
            "version": 1,
            "period": "1/60",
            "frames": 600,
            "segments": [
                { "index": 0, "kind": "hold", "first_frame": 0, "frames": 180, "start_s": 0.0, "end_s": 3.0 },
                { "index": 1, "kind": "path", "first_frame": 180, "frames": 420, "start_s": 3.0, "end_s": 10.0 },
            ]
        });
        let strips = assemble(
            "viewer/ground/s/d/v/r",
            &[row(0, "holes", 0.0, 0)],
            &[],
            &flight,
        );
        assert_eq!(strips.segments.len(), 2);
        assert_eq!(strips.segments[1].kind, "path");
        assert_eq!(strips.segments[1].start_s, 3.0);
        assert!(!strips.notes.iter().any(|n| n.contains("no flight")));
    }

    /// A session without the flight topics loads, and the reader is told the
    /// segments are not named rather than left to wonder.
    #[test]
    fn a_session_without_its_flight_says_so() {
        let strips = assemble(
            "viewer/ground/s/d/v/r",
            &[row(0, "holes", 0.0, 0)],
            &[],
            &json!(null),
        );
        assert!(strips.segments.is_empty());
        assert!(
            strips
                .notes
                .iter()
                .any(|n| n.contains("`/flight/segments`")),
            "{:?}",
            strips.notes
        );
    }
}
