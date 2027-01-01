// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `/video`: the run's pictures inside its session
//! (`docs/23-flight-bench.md` §3.4).
//!
//! The capture encodes every drawn frame, sample `n` being drawn frame `n`
//! (a frame refused or lost is a placeholder picture at its index,
//! [`crate::capture`]). Once the film is finished its samples become the
//! session's `/video` topic, one `foxglove.CompressedVideo` protobuf message
//! each: `sequence` the drawn frame, log time that frame ×
//! [`NANOS_PER_FRAME`], `data` (bytes) the sample as a decoder takes it from a stream with nothing out
//! of band:
//!
//! - **H.264** (`format` `"h264"`): one access unit, Annex B (start codes,
//!   no length prefixes), the sequence and picture parameter sets before
//!   the IDR slice of every key frame.
//! - **AV1** (`format` `"av1"`, the established schema's name for it): one
//!   temporal unit, low-overhead OBUs, the sequence header OBU first in
//!   every key frame. What a machine without an H.264 encoder writes (the
//!   software encoder).
//!
//! The codec string a browser's decoder is configured with (`avc1.PPCCLL`,
//! `av01.P.LLT.DD`) is derived from the stream's configuration
//! ([`Stream::codec_string`]) and stated in the manifest (`capture.codec_string`).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use prost_reflect::prost::Message as _;
use prost_reflect::{DynamicMessage, Value as Field};
use tuile_mp4::film::{self, Entry};
use tuile_mp4::ParameterSets;

use crate::proto;
use crate::session::Topic;

pub const VIDEO_TOPIC: &str = "/video";

/// The session's frame clock: drawn frame `n` is logged at `n` times this
/// (sixty a second), as the recorder stamps every per-frame topic.
pub const NANOS_PER_FRAME: u64 = 1_000_000_000 / 60;

/// The film's stream, as `/video` carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stream {
    H264(ParameterSets),
    /// The `av1C` record's sequence header OBU(s), and the codec string.
    Av1 {
        config_obus: Vec<u8>,
        codec: String,
    },
}

impl Stream {
    /// The stream a film's sample entry describes.
    pub fn of(entry: &Entry) -> Result<Self, String> {
        let record = film::configuration(entry)
            .map_err(|e| format!("the film's sample entry: {e}"))?
            .ok_or("the film is neither H.264 nor AV1")?;
        match entry {
            Entry::Avc1(_) => ParameterSets::from_avcc(&record)
                .map(Stream::H264)
                .map_err(|e| format!("the film's avcC: {e}")),
            _ => {
                let codec = av1_codec_string(&record)?;
                Ok(Stream::Av1 {
                    config_obus: record.get(4..).unwrap_or_default().to_vec(),
                    codec,
                })
            }
        }
    }

    /// The `format` field: `"h264"` or `"av1"`.
    pub fn format(&self) -> &'static str {
        match self {
            Stream::H264(_) => "h264",
            Stream::Av1 { .. } => "av1",
        }
    }

    /// What a browser's decoder is configured with.
    pub fn codec_string(&self) -> String {
        match self {
            Stream::H264(sets) => {
                let b = |i: usize| sets.sps.get(i).copied().unwrap_or(0);
                format!("avc1.{:02x}{:02x}{:02x}", b(1), b(2), b(3))
            }
            Stream::Av1 { codec, .. } => codec.clone(),
        }
    }

    /// One sample of the film as a message's `data`: see the module.
    pub fn unit(&self, sample: &[u8], key: bool) -> Result<Vec<u8>, String> {
        match self {
            Stream::H264(sets) => annex_b(sample, key, sets),
            Stream::Av1 { config_obus, .. } => av1_unit(sample, key, config_obus),
        }
    }
}

/// The codec string of an `av1C` record body: `av01.P.LLT.DD`.
pub fn av1_codec_string(record: &[u8]) -> Result<String, String> {
    let [marker, b1, b2, ..] = *record else {
        return Err("the film's av1C is shorter than its four bytes".to_owned());
    };
    if marker != 0x81 {
        return Err(format!("the film's av1C starts {marker:#04x}, not 0x81"));
    }
    let profile = b1 >> 5;
    let level = b1 & 0x1f;
    let tier = if b2 & 0x80 != 0 { 'H' } else { 'M' };
    let depth = match (b2 & 0x40 != 0, b2 & 0x20 != 0) {
        (true, true) => 12,
        (true, false) => 10,
        _ => 8,
    };
    Ok(format!("av01.{profile}.{level:02}{tier}.{depth:02}"))
}

const START: [u8; 4] = [0, 0, 0, 1];

/// A sample of four-byte length-prefixed NAL units as an Annex B access
/// unit, the parameter sets first on a key frame that does not carry them.
fn annex_b(sample: &[u8], key: bool, sets: &ParameterSets) -> Result<Vec<u8>, String> {
    let mut nals = Vec::new();
    let mut rest = sample;
    while !rest.is_empty() {
        let (len, tail) = rest
            .split_first_chunk::<4>()
            .ok_or("an H.264 sample ends inside a NAL length")?;
        let len = u32::from_be_bytes(*len) as usize;
        let nal = tail
            .get(..len)
            .ok_or("an H.264 sample ends inside a NAL unit")?;
        nals.push(nal);
        rest = &tail[len..];
    }
    let carries_sps = nals
        .iter()
        .any(|n| n.first().is_some_and(|b| b & 0x1f == 7));
    let mut out = Vec::with_capacity(sample.len() + sets.sps.len() + sets.pps.len() + 8);
    if key && !carries_sps {
        for set in [&sets.sps, &sets.pps] {
            out.extend(START);
            out.extend(set.iter());
        }
    }
    for nal in nals {
        out.extend(START);
        out.extend(nal);
    }
    Ok(out)
}

const OBU_SEQUENCE_HEADER: u8 = 1;

/// The OBU types of a temporal unit, low-overhead format (every OBU
/// carries its size).
fn obu_types(unit: &[u8]) -> Result<Vec<u8>, String> {
    let mut types = Vec::new();
    let mut at = 0usize;
    while at < unit.len() {
        let header = unit[at];
        let extension = header & 0x04 != 0;
        if header & 0x02 == 0 {
            return Err("an AV1 OBU without its size: not the low-overhead format".to_owned());
        }
        types.push((header >> 3) & 0x0f);
        at += 1 + usize::from(extension);
        let (size, read) = leb128(unit.get(at..).unwrap_or_default())?;
        at = at
            .checked_add(read)
            .and_then(|a| a.checked_add(size))
            .filter(|&a| a <= unit.len())
            .ok_or("an AV1 OBU runs past its temporal unit")?;
    }
    Ok(types)
}

fn leb128(bytes: &[u8]) -> Result<(usize, usize), String> {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok((value as usize, i + 1));
        }
    }
    Err("an AV1 OBU size is cut short".to_owned())
}

/// A temporal unit with the sequence header first on a key frame that does
/// not carry it.
fn av1_unit(sample: &[u8], key: bool, config_obus: &[u8]) -> Result<Vec<u8>, String> {
    let carries = obu_types(sample)?.contains(&OBU_SEQUENCE_HEADER);
    if !key || carries || config_obus.is_empty() {
        return Ok(sample.to_vec());
    }
    let mut out = Vec::with_capacity(config_obus.len() + sample.len());
    out.extend(config_obus);
    out.extend(sample);
    Ok(out)
}

/// One `/video` message's payload.
pub fn message(frame: u64, format: &str, unit: Vec<u8>) -> Result<Vec<u8>, String> {
    let stamp = frame * NANOS_PER_FRAME;
    let mut time = DynamicMessage::new(proto::descriptor("google.protobuf.Timestamp")?);
    let seconds = i64::try_from(stamp / 1_000_000_000).map_err(|e| e.to_string())?;
    let nanos = i32::try_from(stamp % 1_000_000_000).map_err(|e| e.to_string())?;
    time.set_field_by_name("seconds", Field::I64(seconds));
    time.set_field_by_name("nanos", Field::I32(nanos));
    let mut message = DynamicMessage::new(proto::descriptor(proto::VIDEO_MESSAGE)?);
    for (field, value) in [
        ("timestamp", Field::Message(time)),
        ("frame_id", Field::String("globe".to_owned())),
        ("data", Field::Bytes(unit.into())),
        ("format", Field::String(format.to_owned())),
    ] {
        message
            .try_set_field_by_name(field, value)
            .map_err(|e| format!("{}.{field}: {e}", proto::VIDEO_MESSAGE))?;
    }
    Ok(message.encode_to_vec())
}

/// The run's film as `/video`, and its stream: one message per sample,
/// sample `n` at drawn frame `n`.
pub fn topic(film_path: &Path) -> Result<(Topic, Stream), String> {
    let at = |e: std::io::Error| format!("{}: {e}", film_path.display());
    let mut file = std::fs::File::open(film_path).map_err(at)?;
    let track = film::read_track(&mut file)
        .map_err(|e| format!("{}: {e}", film_path.display()))?
        .ok_or_else(|| format!("{}: no video track", film_path.display()))?;
    let stream = Stream::of(&track.entry)?;
    let mut messages = Vec::with_capacity(track.samples.len());
    let mut sample = Vec::new();
    for (frame, s) in track.samples.iter().enumerate() {
        sample.resize(s.size as usize, 0);
        file.seek(SeekFrom::Start(s.offset)).map_err(at)?;
        file.read_exact(&mut sample).map_err(at)?;
        let unit = stream.unit(&sample, s.key)?;
        let frame = frame as u64;
        messages.push((
            frame * NANOS_PER_FRAME,
            message(frame, stream.format(), unit)?,
        ));
    }
    Ok((
        Topic {
            topic: VIDEO_TOPIC.to_owned(),
            messages,
        },
        stream,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9];
    const PPS: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb];

    fn sets() -> ParameterSets {
        ParameterSets {
            sps: SPS.to_vec(),
            pps: PPS.to_vec(),
        }
    }

    fn prefixed(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter()
            .flat_map(|n| {
                (n.len() as u32)
                    .to_be_bytes()
                    .into_iter()
                    .chain(n.iter().copied())
            })
            .collect()
    }

    /// A key frame carries its parameter sets before its IDR slice; a
    /// frame between key frames carries its slices only; a key frame that
    /// already carries them is not given them twice.
    #[test]
    fn an_h264_sample_becomes_an_annex_b_access_unit() {
        let idr: &[u8] = &[0x65, 0x88, 0x80];
        let slice: &[u8] = &[0x41, 0x9a, 0x02];
        let key = annex_b(&prefixed(&[idr]), true, &sets()).expect("converts");
        let mut expected = Vec::new();
        for nal in [SPS, PPS, idr] {
            expected.extend(START);
            expected.extend(nal);
        }
        assert_eq!(key, expected);

        let inter = annex_b(&prefixed(&[slice]), false, &sets()).expect("converts");
        assert_eq!(inter, [&START[..], slice].concat());

        let carried = annex_b(&prefixed(&[SPS, PPS, idr]), true, &sets()).expect("converts");
        assert_eq!(carried, expected);

        assert!(annex_b(&[0, 0, 0, 9, 0x41], false, &sets()).is_err());
    }

    #[test]
    fn the_codec_string_comes_from_the_stream() {
        assert_eq!(Stream::H264(sets()).codec_string(), "avc1.64001f");
        assert_eq!(
            av1_codec_string(&[0x81, 0x08, 0x0c, 0x00]).expect("a record"),
            "av01.0.08M.08"
        );
        assert_eq!(
            av1_codec_string(&[0x81, 0x2d, 0xc0, 0x00]).expect("a record"),
            "av01.1.13H.10"
        );
        assert!(av1_codec_string(&[0x80, 0, 0, 0]).is_err());
    }

    /// A key temporal unit starts with the sequence header when it lacks
    /// it; any other is kept as it is.
    #[test]
    fn an_av1_key_frame_carries_its_sequence_header() {
        let header: &[u8] = &[0x0a, 0x02, 0xaa, 0xbb];
        let frame: &[u8] = &[0x32, 0x03, 1, 2, 3];
        assert_eq!(
            av1_unit(frame, true, header).expect("a unit"),
            [header, frame].concat()
        );
        assert_eq!(av1_unit(frame, false, header).expect("a unit"), frame);
        let carried = [header, frame].concat();
        assert_eq!(av1_unit(&carried, true, header).expect("a unit"), carried);
        assert!(av1_unit(&[0x32, 0x09, 1], true, header).is_err());
        assert!(av1_unit(&[0x30, 1], true, header).is_err());
    }

    #[test]
    fn a_message_is_the_schema_at_its_frame() {
        let unit = b"\x00\x00\x00\x01\x65hi".to_vec();
        let bytes = message(61, "h264", unit.clone()).expect("a message");
        let message = DynamicMessage::decode(
            proto::descriptor(proto::VIDEO_MESSAGE).expect("known"),
            &bytes[..],
        )
        .expect("decodes");
        let field = |name: &str| message.get_field_by_name(name).expect("a field");
        let stamp = 61 * NANOS_PER_FRAME;
        let time = field("timestamp");
        let time = time.as_message().expect("a timestamp");
        let part = |name: &str| time.get_field_by_name(name).expect("a field");
        assert_eq!(
            part("seconds").as_i64(),
            Some((stamp / 1_000_000_000) as i64)
        );
        assert_eq!(part("nanos").as_i32(), Some((stamp % 1_000_000_000) as i32));
        assert_eq!(field("frame_id").as_str(), Some("globe"));
        assert_eq!(field("format").as_str(), Some("h264"));
        // The bytes themselves: no text encoding of them.
        assert_eq!(
            field("data").as_bytes().map(|b| b.as_ref()),
            Some(&unit[..])
        );
    }

    /// The clock agrees with the recorder's, which the page reads too.
    #[test]
    fn the_frame_clock_is_sixty_a_second() {
        assert_eq!(NANOS_PER_FRAME, 16_666_666);
    }
}
