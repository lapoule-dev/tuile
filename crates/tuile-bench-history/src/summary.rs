// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A stored session read by byte ranges, without downloading it.
//!
//! A run is one `session.mcap` and it is large — the pictures are in it. The
//! history server never holds one: it tells a finished run from an unfinished
//! one, and reads the manifest and the summary, with three ranged reads
//! (`docs/23-flight-bench.md` §3.2):
//!
//! 1. the **last 37 bytes**: the footer record (opcode `0x02`, 29 bytes) and
//!    the closing magic. No magic there, or a `summary_start` of 0, and the
//!    file is still being written;
//! 2. the **summary section**, from `summary_start` to the footer: its
//!    metadata index records say where each metadata record is. One must name
//!    `tuile.bench.manifest`, or the run is unfinished;
//! 3. that **metadata record**, at the offset and length its index gives.
//!
//! The functions here are pure, over bytes a caller has already fetched: the
//! reading of ranges is [`crate::store`]'s, and the rules are testable without
//! a store.
//!
//! `mcap::Summary::read` in the `mcap` crate wants the whole file in memory,
//! which is what this module exists to avoid; the record shapes it parses are
//! the MCAP 1.0 ones.

use std::collections::BTreeMap;

/// The metadata record carrying a run's manifest (§3.3).
pub const MANIFEST: &str = "tuile.bench.manifest";

/// The metadata record carrying a run's summary figures (§3.7).
pub const SUMMARY: &str = "tuile.bench.summary";

/// `\x89MCAP0\r\n`, at the start of a file and at its end.
pub const MAGIC: [u8; 8] = [0x89, b'M', b'C', b'A', b'P', b'0', b'\r', b'\n'];

/// The footer record and the closing magic: what a lister reads first.
pub const TAIL: u64 = 37;

const OP_METADATA: u8 = 0x0C;
const OP_METADATA_INDEX: u8 = 0x0D;
const OP_FOOTER: u8 = 0x02;

/// A session that does not read as the contract says.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Malformed {
    /// The file does not end in the magic: it was never closed.
    #[error("the file does not end in the MCAP magic: it is still being written")]
    NoMagic,
    /// The footer is not where a closed file puts it.
    #[error("the last record is not a footer: {0}")]
    NoFooter(String),
    /// A record ran past the bytes given for it.
    #[error("a {what} record is cut short: {needed} bytes were wanted, {had} given")]
    CutShort {
        what: &'static str,
        needed: usize,
        had: usize,
    },
    /// A string in a record is not UTF-8.
    #[error("a name in a {0} record is not UTF-8")]
    NotUtf8(&'static str),
    /// The bytes an index pointed at are not the record it named.
    #[error("a metadata record was wanted at this offset, its opcode is {0:#04x}")]
    NotMetadata(u8),
}

/// What the footer says about the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footer {
    /// Where the summary section starts, or 0 when the file has none.
    pub summary_start: u64,
    pub summary_offset_start: u64,
}

impl Footer {
    /// Whether the file was closed with a summary section. A file without one
    /// is still being written, and every reader ignores it.
    #[must_use]
    pub fn has_summary(self) -> bool {
        self.summary_start != 0
    }
}

/// Read the footer from the file's last [`TAIL`] bytes.
///
/// # Errors
/// [`Malformed`] when those bytes are not a footer record followed by the
/// closing magic — which is what a file still being written looks like.
pub fn footer(tail: &[u8]) -> Result<Footer, Malformed> {
    let want = TAIL as usize;
    if tail.len() != want {
        return Err(Malformed::CutShort {
            what: "footer",
            needed: want,
            had: tail.len(),
        });
    }
    if tail[want - 8..] != MAGIC {
        return Err(Malformed::NoMagic);
    }
    if tail[0] != OP_FOOTER {
        return Err(Malformed::NoFooter(format!(
            "its opcode is {:#04x}, not {OP_FOOTER:#04x}",
            tail[0]
        )));
    }
    let length = u64::from_le_bytes(take(tail, 1)?);
    if length != 20 {
        return Err(Malformed::NoFooter(format!(
            "its length is {length}, not 20"
        )));
    }
    Ok(Footer {
        summary_start: u64::from_le_bytes(take(tail, 9)?),
        summary_offset_start: u64::from_le_bytes(take(tail, 17)?),
    })
}

/// Where one metadata record is, and what it is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataIndex {
    pub offset: u64,
    pub length: u64,
    pub name: String,
}

/// The metadata indexes of a summary section, in the order they appear.
///
/// Records of other kinds in the section are stepped over by their declared
/// length, so a section carrying chunk and channel indexes reads the same.
///
/// # Errors
/// [`Malformed`] when a record runs past the bytes given.
pub fn metadata_indexes(summary: &[u8]) -> Result<Vec<MetadataIndex>, Malformed> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 9 <= summary.len() {
        let op = summary[at];
        let length = u64::from_le_bytes(take(summary, at + 1)?) as usize;
        let body_at = at + 9;
        let Some(body_end) = body_at.checked_add(length) else {
            break;
        };
        if body_end > summary.len() {
            // The summary section was read short; what was read still counts.
            break;
        }
        if op == OP_METADATA_INDEX {
            let body = &summary[body_at..body_end];
            let offset = u64::from_le_bytes(take(body, 0)?);
            let length_of = u64::from_le_bytes(take(body, 8)?);
            let (name, _) = prefixed_string(body, 16, "metadata index")?;
            out.push(MetadataIndex {
                offset,
                length: length_of,
                name,
            });
        }
        at = body_end;
    }
    Ok(out)
}

/// The name and map of a metadata record, from the bytes its index points at.
///
/// # Errors
/// [`Malformed`] when the bytes are not a metadata record.
pub fn metadata(record: &[u8]) -> Result<(String, BTreeMap<String, String>), Malformed> {
    if record.len() < 9 {
        return Err(Malformed::CutShort {
            what: "metadata",
            needed: 9,
            had: record.len(),
        });
    }
    if record[0] != OP_METADATA {
        return Err(Malformed::NotMetadata(record[0]));
    }
    let length = u64::from_le_bytes(take(record, 1)?) as usize;
    let body = record.get(9..9 + length).ok_or(Malformed::CutShort {
        what: "metadata",
        needed: 9 + length,
        had: record.len(),
    })?;
    let (name, after) = prefixed_string(body, 0, "metadata")?;
    // The map is a byte length, then that many bytes of key and value pairs.
    let map_bytes = u32::from_le_bytes(take(body, after)?) as usize;
    let map = body
        .get(after + 4..after + 4 + map_bytes)
        .ok_or(Malformed::CutShort {
            what: "metadata",
            needed: after + 4 + map_bytes,
            had: body.len(),
        })?;
    let mut out = BTreeMap::new();
    let mut at = 0usize;
    while at < map.len() {
        let (key, next) = prefixed_string(map, at, "metadata")?;
        let (value, next) = prefixed_string(map, next, "metadata")?;
        out.insert(key, value);
        at = next;
    }
    Ok((name, out))
}

/// The schema of the manifest and of the summary that this server reads.
pub const SCHEMA: &str = "1";

/// A record's JSON, from its metadata map (§3.3, §3.7): the map has `schema`,
/// a decimal string, and `json`, the record itself.
///
/// A schema this server does not know is refused rather than read as if it
/// were the one it knows.
///
/// # Errors
/// A readable message when the schema is missing, unknown, or the JSON does
/// not parse.
pub fn record_json(
    name: &str,
    map: &BTreeMap<String, String>,
) -> Result<serde_json::Value, String> {
    let schema = map
        .get("schema")
        .ok_or_else(|| format!("the {name} record has no schema"))?;
    if schema != SCHEMA {
        return Err(format!(
            "the {name} record is schema {schema}, which this server does not read"
        ));
    }
    let json = map
        .get("json")
        .ok_or_else(|| format!("the {name} record has no json"))?;
    serde_json::from_str(json).map_err(|e| format!("the {name} record's json does not parse: {e}"))
}

/// The manifest's JSON: [`record_json`] for the [`MANIFEST`] record.
///
/// # Errors
/// As [`record_json`].
pub fn manifest_json(map: &BTreeMap<String, String>) -> Result<serde_json::Value, String> {
    record_json(MANIFEST, map)
}

/// `n` bytes at `at`, as an array.
fn take<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], Malformed> {
    bytes
        .get(at..at + N)
        .and_then(|s| <[u8; N]>::try_from(s).ok())
        .ok_or(Malformed::CutShort {
            what: "record",
            needed: at + N,
            had: bytes.len(),
        })
}

/// A string written as a `u32` length and that many bytes; the offset after it.
fn prefixed_string(
    bytes: &[u8],
    at: usize,
    what: &'static str,
) -> Result<(String, usize), Malformed> {
    let length = u32::from_le_bytes(take(bytes, at)?) as usize;
    let from = at + 4;
    let raw = bytes.get(from..from + length).ok_or(Malformed::CutShort {
        what,
        needed: from + length,
        had: bytes.len(),
    })?;
    let s = String::from_utf8(raw.to_vec()).map_err(|_| Malformed::NotUtf8(what))?;
    Ok((s, from + length))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closed session carrying the records named, written by the `mcap`
    /// crate's own writer: the file under test is a real one.
    fn session(records: &[(&str, &[(&str, &str)])]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut writer = mcap::Writer::new(&mut out).expect("writer");
        let schema = writer
            .add_schema("tuile.Pace", "jsonschema", b"{}")
            .expect("schema");
        let channel = writer
            .add_channel(schema, "/viewer/pace", "json", &BTreeMap::new())
            .expect("channel");
        writer
            .write_to_known_channel(
                &mcap::records::MessageHeader {
                    channel_id: channel,
                    sequence: 0,
                    log_time: 0,
                    publish_time: 0,
                },
                b"{\"step\":0}",
            )
            .expect("message");
        for (name, pairs) in records {
            writer
                .write_metadata(&mcap::records::Metadata {
                    name: (*name).to_owned(),
                    metadata: pairs
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                        .collect(),
                })
                .expect("record");
        }
        writer.finish().expect("finish");
        drop(writer);
        out.into_inner()
    }

    /// The three ranged reads of §3.2, over bytes in memory: the tail, the
    /// summary section, then the record its index points at.
    fn read_record(bytes: &[u8], name: &str) -> Option<BTreeMap<String, String>> {
        let total = bytes.len() as u64;
        let tail = &bytes[(total - TAIL) as usize..];
        let footer = footer(tail).expect("a footer");
        if !footer.has_summary() {
            return None;
        }
        let summary = &bytes[footer.summary_start as usize..(total - TAIL) as usize];
        let index = metadata_indexes(summary)
            .expect("indexes")
            .into_iter()
            .find(|i| i.name == name)?;
        let at = index.offset as usize;
        let record = &bytes[at..at + index.length as usize];
        let (read_name, map) = metadata(record).expect("a metadata record");
        assert_eq!(read_name, name);
        Some(map)
    }

    #[test]
    fn a_closed_session_says_where_its_summary_is() {
        let bytes = session(&[(MANIFEST, &[("schema", "1"), ("json", "{\"run\":{}}")])]);
        let f = footer(&bytes[bytes.len() - TAIL as usize..]).expect("a footer");
        assert!(f.has_summary());
        assert!(f.summary_start < bytes.len() as u64 - TAIL);
    }

    #[test]
    fn the_manifest_is_found_and_read_without_the_whole_file() {
        let bytes = session(&[
            (SUMMARY, &[("schema", "1"), ("json", "{\"holes\":0}")]),
            (
                MANIFEST,
                &[("schema", "1"), ("json", "{\"run\":{\"id\":\"r1\"}}")],
            ),
        ]);
        let map = read_record(&bytes, MANIFEST).expect("the manifest");
        assert_eq!(map["schema"], "1");
        let json = manifest_json(&map).expect("it parses");
        assert_eq!(json["run"]["id"], "r1");
        assert!(read_record(&bytes, SUMMARY).is_some());
    }

    /// §3.2: a run without the manifest record is unfinished, and every
    /// reader ignores it — told without downloading the file.
    #[test]
    fn a_session_without_the_manifest_is_unfinished() {
        let bytes = session(&[("tuile.pace", &[("period", "1/60")])]);
        assert!(read_record(&bytes, MANIFEST).is_none());
    }

    #[test]
    fn a_file_cut_short_has_no_magic_at_its_end() {
        let bytes = session(&[(MANIFEST, &[("schema", "1"), ("json", "{}")])]);
        let cut = &bytes[..bytes.len() - 4];
        assert_eq!(
            footer(&cut[cut.len() - TAIL as usize..]),
            Err(Malformed::NoMagic)
        );
    }

    #[test]
    fn a_tail_of_the_wrong_length_is_refused_rather_than_read() {
        assert!(matches!(
            footer(&[0u8; 10]),
            Err(Malformed::CutShort { .. })
        ));
    }

    #[test]
    fn a_manifest_of_an_unknown_schema_is_refused() {
        let map = BTreeMap::from([
            ("schema".to_owned(), "2".to_owned()),
            ("json".to_owned(), "{}".to_owned()),
        ]);
        let err = manifest_json(&map).expect_err("refused");
        assert!(err.contains("schema 2"), "{err}");
    }

    #[test]
    fn a_summary_section_read_short_gives_what_it_held() {
        let bytes = session(&[(MANIFEST, &[("schema", "1"), ("json", "{}")])]);
        let total = bytes.len() as u64;
        let f = footer(&bytes[(total - TAIL) as usize..]).expect("a footer");
        let summary = &bytes[f.summary_start as usize..(total - TAIL) as usize];
        // Half a section still parses the records that are whole in it.
        let half = &summary[..summary.len() / 2];
        assert!(metadata_indexes(half).is_ok());
    }
}
