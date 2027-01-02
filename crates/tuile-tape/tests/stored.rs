// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A stored session (protobuf) reads as the recording it was stored from
//! (JSON).
//!
//! `fixtures/stored/` holds one session both ways, as the flight bench's
//! writers wrote it (`lapoule-dev/tuile-bench`, whose own tests hold its copy
//! of the two files to those writers).

use std::collections::BTreeMap;
use std::io::Cursor;

use serde_json::Value;
use tuile_tape::{Clock, Frame, Tape, TapeError};

const RECORDED: &[u8] = include_bytes!("fixtures/stored/recorded-session.mcap");
const STORED: &[u8] = include_bytes!("fixtures/stored/stored-session.mcap");
const FRAMES: usize = 6;

/// The cameras a session replays, and what it carries beside them.
fn flown(bytes: &[u8]) -> (Vec<Frame>, Vec<(String, String, Value)>) {
    let mut tape = Tape::replaying_bytes(bytes).expect("replays");
    let carried = tape
        .carried()
        .iter()
        .map(|c| {
            let document = serde_json::from_str(&c.json).expect("JSON");
            (c.topic.clone(), c.schema.clone(), document)
        })
        .collect();
    let frames = std::iter::from_fn(|| tape.next_frame()).collect();
    (frames, carried)
}

#[test]
fn a_stored_session_replays_the_cameras_that_were_flown() {
    let (frames, carried) = flown(STORED);
    assert_eq!(frames.len(), FRAMES);
    assert!(!carried.is_empty());
    assert_eq!((frames, carried), flown(RECORDED));
    assert_eq!(
        Clock::in_tape(STORED).expect("reads").expect("a clock"),
        Clock::in_tape(RECORDED).expect("reads").expect("a clock"),
    );
}

#[test]
fn a_stored_session_reads_frame_by_frame_as_it_was_recorded() {
    let read = tuile_tape::session::read_bytes(STORED).expect("reads");
    assert_eq!(read.len(), FRAMES);
    assert_eq!(
        read,
        tuile_tape::session::read_bytes(RECORDED).expect("reads")
    );

    let pictures = |bytes: &[u8]| {
        let mut out = Vec::new();
        tuile_tape::session::for_each_picture_in(bytes, |p| {
            out.push(p);
            Ok(())
        })
        .expect("the pictures");
        out
    };
    let stored = pictures(STORED);
    assert_eq!(stored.len(), FRAMES);
    assert_eq!(stored, pictures(RECORDED));
}

/// The stored session, with `topic`'s channel saying it is encoded as `cbor`.
fn relabelled(topic: &str) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut writer = mcap::Writer::new(&mut out).expect("a writer");
    let mut channels = BTreeMap::<String, u16>::new();
    for message in mcap::MessageStream::new(STORED).expect("a stream") {
        let message = message.expect("a message");
        let source = &message.channel;
        let id = match channels.get(&source.topic) {
            Some(id) => *id,
            None => {
                let schema = match &source.schema {
                    Some(s) => writer
                        .add_schema(&s.name, &s.encoding, &s.data)
                        .expect("a schema"),
                    None => 0,
                };
                let encoding = if source.topic == topic {
                    "cbor"
                } else {
                    &source.message_encoding
                };
                let id = writer
                    .add_channel(schema, &source.topic, encoding, &source.metadata)
                    .expect("a channel");
                channels.insert(source.topic.clone(), id);
                id
            }
        };
        writer
            .write_to_known_channel(
                &mcap::records::MessageHeader {
                    channel_id: id,
                    sequence: message.sequence,
                    log_time: message.log_time,
                    publish_time: message.publish_time,
                },
                &message.data,
            )
            .expect("a message");
    }
    writer.finish().expect("finish");
    drop(writer);
    out.into_inner()
}

/// A channel in an encoding no reader knows is an error that names it, never
/// a session with nothing in it.
#[test]
fn an_unknown_encoding_is_refused_by_name() {
    let named = |result: Result<(), TapeError>, topic: &str| {
        let error = result.expect_err("refused").to_string();
        assert!(error.contains(topic), "{topic} is not named: {error}");
        assert!(error.contains("cbor"), "cbor is not named: {error}");
    };
    named(
        Tape::replaying_bytes(&relabelled("/camera")).map(drop),
        "/camera",
    );
    named(Clock::in_tape(&relabelled("/clock")).map(drop), "/clock");
    named(
        tuile_tape::session::read_bytes(&relabelled("/viewer/sky")).map(drop),
        "/viewer/sky",
    );
    named(
        tuile_tape::session::for_each_picture_in(&relabelled("/frame"), |_| Ok(())).map(drop),
        "/frame",
    );
}
