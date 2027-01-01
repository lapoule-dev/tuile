// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Version 4: the same numbers, each attribute in its own Zstd stream.
//!
//! Where versions 1 to 3 are one gzip member holding six runs end to end,
//! version 4 is plaintext up to a table of contents and then one independent
//! Zstd stream per attribute, which is what lets a writer compress them in
//! parallel and a reader decompress them the same way.
//!
//! ```text
//! 0..32                  the header, in the clear
//! 32..tbo                extension records, in the clear, when flags & 0x2
//! tbo..tbo+streams*16    the table: compressed and uncompressed size, each u64
//! tbo+streams*16..end    the streams, back to back
//! ```
//!
//! Three clauses of that layout are what this module is for, and each one is
//! a file it must refuse rather than misread:
//!
//! - **an empty stream is omitted**, so a cloud at degree 0 has five streams
//!   and not six, and a cloud of no splats has none at all;
//! - **the streams end exactly where the file does**, so bytes appended to a
//!   file are a fault and not a tail to ignore;
//! - **a stream stands for one attribute of one cloud**, so its uncompressed
//!   size is that attribute's width and nothing else.
//!
//! What this module does *not* do is read the extensions. Both of the places
//! they live are arranged so that a reader which knows none of them reads the
//! cloud untouched: the plaintext records sit before the table, whose offset
//! says where they end, and the framed ones sit after the last stream's Zstd
//! frame as *skippable* frames, which every Zstd decoder steps over. Those
//! two facts are the format's own promise of forward compatibility, and the
//! tests hold it to them.
//!
//! The layout is read from the format's published specification and its
//! reference reader; see `NOTICE`. The code here is this project's own.

use crate::decode::{word, Shape, SpzCloud, SpzError, HEADER_V4, MAX_INFLATED};

/// One entry of the table of contents: two little-endian `u64`.
const TOC_ENTRY: usize = 16;

/// Reads a version 4 file.
///
/// # Errors
///
/// [`SpzError`], which names the clause of the layout the file broke.
pub(crate) fn decode(bytes: &[u8]) -> Result<SpzCloud, SpzError> {
    let head = bytes.get(..HEADER_V4).ok_or(SpzError::Truncated {
        claimed: 0,
        needed: HEADER_V4,
        held: bytes.len(),
    })?;
    let claimed = word(head, 8);
    let shape = Shape::new(4, claimed, head[12], head[13], head[14])?;
    let counted = head[15];
    let toc_at = word(head, 16);
    // Bytes 20 to 32 are reserved and the format says they are zero. They are
    // not checked: a reader that refused a file over a byte it does not use
    // would refuse tomorrow's files for nothing.

    let runs = shape
        .runs()
        .ok_or(SpzError::TooMany(claimed, shape.degree))?;
    let total = Shape::total(&runs).ok_or(SpzError::TooMany(claimed, shape.degree))?;
    if total > MAX_INFLATED {
        return Err(SpzError::TooBig);
    }

    // The streams, in the order the runs are written, with the empty ones
    // left out the way the writer leaves them out. Each entry keeps the index
    // of the run it stands for, so that a complaint about stream three names
    // the attribute and not a place in a list.
    let mut wanted = [(0usize, 0usize); 6];
    let mut streams = 0usize;
    for (run, &width) in runs.iter().enumerate() {
        if width != 0 {
            wanted[streams] = (run, width);
            streams += 1;
        }
    }
    let wanted = &wanted[..streams];
    if usize::from(counted) != streams {
        return Err(SpzError::StreamCount {
            held: counted,
            // Six runs at most, so this is a count that always fits.
            wanted: u8::try_from(streams).unwrap_or(u8::MAX),
        });
    }

    if (toc_at as usize) < HEADER_V4 {
        return Err(SpzError::TocInHeader(toc_at));
    }
    // In 64 bits throughout: an offset near 4 GiB plus the table's own length
    // would wrap where a `usize` is 32 bits wide, which is every wasm build.
    let toc_end = u64::from(toc_at)
        .checked_add(streams as u64 * TOC_ENTRY as u64)
        .ok_or(SpzError::TocInHeader(toc_at))?;
    let held = bytes.len() as u64;
    if toc_end > held {
        return Err(SpzError::Truncated {
            claimed,
            // Checked against the file's own length just above, so this is a
            // width the file could have had.
            needed: usize::try_from(toc_end).unwrap_or(usize::MAX),
            held: bytes.len(),
        });
    }

    // The runs, decompressed one after another into the single buffer the
    // reader reads them from: laid end to end they are exactly what a version
    // 1 to 3 member holds after its header.
    let mut body = Vec::with_capacity(usize::try_from(total).unwrap_or(0));
    let mut at = toc_end;
    for (entry, &(run, width)) in wanted.iter().enumerate() {
        // The table was checked to lie inside the file above, so the entry is
        // there; `entries` reads it or says the file is short.
        let (compressed, said) = entries(bytes, toc_at, entry)?;
        if said != width as u64 {
            return Err(SpzError::StreamSize {
                stream: run,
                said,
                wanted: width,
            });
        }
        let end = at
            .checked_add(compressed)
            .filter(|&end| end <= held)
            .ok_or(SpzError::StreamsDoNotFill {
                end: at.saturating_add(compressed),
                held: bytes.len(),
            })?;
        let frame = &bytes[span(at)..span(end)];
        inflate(frame, run, width, &mut body)?;
        at = end;
    }
    // The streams account for the whole file. A reader that stopped at the
    // last one would read a file with something appended to it and say
    // nothing, which is how a truncated download passes for a short cloud.
    if at != held {
        return Err(SpzError::StreamsDoNotFill {
            end: at,
            held: bytes.len(),
        });
    }

    Ok(shape.read(&body, &runs))
}

/// One entry of the table: the compressed and uncompressed sizes of a stream.
fn entries(bytes: &[u8], toc_at: u32, entry: usize) -> Result<(u64, u64), SpzError> {
    let at = toc_at as usize + entry * TOC_ENTRY;
    let held = bytes.len();
    let entry = bytes.get(at..at + TOC_ENTRY).ok_or(SpzError::Truncated {
        claimed: 0,
        needed: at + TOC_ENTRY,
        held,
    })?;
    Ok((u64_at(entry, 0), u64_at(entry, 8)))
}

/// A little-endian `u64` of a table entry, which is sixteen bytes long.
fn u64_at(entry: &[u8], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&entry[at..at + 8]);
    u64::from_le_bytes(word)
}

/// An offset into a file this machine has in memory, so one its addresses
/// reach by construction.
fn span(offset: u64) -> usize {
    usize::try_from(offset).unwrap_or(usize::MAX)
}

/// Decompresses one stream onto the end of `into`, and holds it to the width
/// of the run it stands for.
///
/// Any extension frames that follow the stream's own Zstd frame are stepped
/// over here rather than read: they are skippable frames, and decompressing
/// the stream whole yields its core data and nothing else.
fn inflate(frame: &[u8], run: usize, wanted: usize, into: &mut Vec<u8>) -> Result<(), SpzError> {
    let was = into.len();
    into.reserve(wanted);
    ruzstd::decoding::FrameDecoder::new()
        .decode_all_to_vec(frame, into)
        .map_err(|e| SpzError::Zstd(e.to_string()))?;
    let written = into.len() - was;
    if written != wanted {
        // The table said one width and the frame holds another. The table is
        // what the reader trusted to lay the runs out, so this is the file
        // disagreeing with itself and not a stream to read as far as it goes.
        return Err(SpzError::StreamSize {
            stream: run,
            said: written as u64,
            wanted,
        });
    }
    Ok(())
}
