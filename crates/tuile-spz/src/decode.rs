// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The reader: a file in, plain numbers out.
//!
//! The layout, which the format publishes and which a real asset confirmed to
//! the byte: six runs, each `n` elements long, in this order — positions,
//! alphas, colours, scales, rotations, harmonics. Nothing is interleaved, so
//! each run is found by adding up the ones before it. Versions 1 to 3 put
//! them in one gzip member after a 16-byte header, which is what this file
//! reads; version 4 gives each run its own Zstd stream, which [`crate::v4`]
//! reads and hands back here as the same six runs end to end.
//!
//! The quantisation constants (16 and 10 for the scales, 0.15 for the
//! colours, 128 for the harmonics, 511 and 1/√2 for a version 3 rotation)
//! are facts about the format, read from its published reference; see
//! `NOTICE`. The code here is this project's own.

use std::io::Read;

/// `NGSP`, as the four bytes a stream opens with, read as one little-endian
/// word.
const MAGIC: u32 = 0x5053_474e;

/// The header of a version 1 to 3 stream, which is the whole header: a
/// version 4 stream opens with the same magic and version and then says
/// different things, so a reader can always tell which it holds.
const HEADER: usize = 16;

/// The header of a version 4 file, which carries a stream count and the offset
/// of the table of contents on top of what a legacy header says.
pub(crate) const HEADER_V4: usize = 32;

/// The newest version this reads.
const LATEST_VERSION: u32 = 4;

/// Set when the cloud was fitted with the antialiased formulation — the
/// renderer's business, carried through untouched.
const FLAG_ANTIALIASED: u8 = 0x1;

/// The highest degree of spherical harmonics this reads, which is the
/// highest the format stores.
pub const MAX_SH_DEGREE: u8 = 4;

/// The scale the colours' direct term is stored on. It is not `SH_C0`:
/// the format's own note says it stores the term on a wider scale so that a
/// base colour out of range can be brought back into range by the higher
/// bands, and divides by the smaller number to do it.
const COLOUR_SCALE: f32 = 0.15;

/// How much a stream is allowed to inflate to. A tile of a tileset is small;
/// this is here so that a malformed or hostile member cannot ask for all of
/// memory before anything has looked at its header.
pub(crate) const MAX_INFLATED: u64 = 1 << 30;

/// The coefficients a degree has, counting none for degree 0: 3, 8, 15, 24.
///
/// Degree 0 is the direct term alone, which the format keeps with the
/// colours and not with the harmonics. A degree the format does not store
/// has no answer, and is given none rather than another degree's count.
#[must_use]
pub const fn dimensions_for_degree(degree: u8) -> usize {
    match degree {
        1 => 3,
        2 => 8,
        3 => 15,
        4 => 24,
        _ => 0,
    }
}

/// What went wrong, in the words of the thing that was read.
#[derive(Debug, thiserror::Error)]
pub enum SpzError {
    /// The four bytes a stream opens with are not `NGSP`.
    #[error("not an SPZ stream: it opens on {0:#010x}, and an SPZ stream opens on NGSP")]
    NotSpz(u32),
    /// A version this does not read.
    #[error("SPZ version {0} is not read here; this reads 1 to {LATEST_VERSION}")]
    Version(u32),
    /// The header asks for more bytes than the stream holds.
    #[error(
        "an SPZ header claims {claimed} splats, which need {needed} bytes, and the stream holds {held}"
    )]
    Truncated {
        /// What the header said.
        claimed: u32,
        /// What those splats would take.
        needed: usize,
        /// What was there.
        held: usize,
    },
    /// So many splats that their size does not fit this machine's addresses.
    #[error("{0} splats at degree {1} do not fit in this machine's addresses")]
    TooMany(u32, u8),
    /// A degree above what the format stores.
    #[error("spherical harmonics of degree {0}: the format stores 0 to {MAX_SH_DEGREE}")]
    Degree(u8),
    /// The gzip member would not inflate.
    #[error("the SPZ stream did not inflate: {0}")]
    Gzip(String),
    /// The gzip member inflates past the ceiling.
    #[error("the SPZ stream inflates past {MAX_INFLATED} bytes, which is as far as this reads")]
    TooBig,
    /// A version 4 header puts its table of contents inside itself.
    #[error("an SPZ table of contents at byte {0}, which is inside the {HEADER_V4}-byte header")]
    TocInHeader(u32),
    /// A version 4 header counts a different number of streams than the cloud
    /// it describes has attributes to fill.
    #[error("an SPZ file of {held} streams for a cloud whose attributes need {wanted}")]
    StreamCount {
        /// What the header said.
        held: u8,
        /// What the cloud's attributes, at its degree, come to.
        wanted: u8,
    },
    /// A version 4 stream does not stand for the run its size claims.
    #[error("SPZ stream {stream} inflates to {said} bytes where its attribute takes {wanted}")]
    StreamSize {
        /// Which stream, counting from the positions at zero.
        stream: usize,
        /// What its table entry said it inflates to.
        said: u64,
        /// What the attribute it stands for takes.
        wanted: usize,
    },
    /// A version 4 file's streams do not end where the file does.
    #[error("SPZ streams that end at byte {end} of a file of {held} bytes")]
    StreamsDoNotFill {
        /// Where the last stream ends, by the table's arithmetic.
        end: u64,
        /// How long the file is.
        held: usize,
    },
    /// A version 4 stream would not decompress.
    #[error("an SPZ stream did not decompress: {0}")]
    Zstd(String),
}

/// A cloud of gaussian splats, as plain numbers in the frame the file was
/// written in.
///
/// Every vector is `len()` long but `sh_rest`, which holds
/// `len() * dimensions_for_degree(sh_degree) * 3` numbers: per splat, each
/// coefficient in turn, red then green then blue.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpzCloud {
    /// Where each splat is, in the file's units — metres for a cloud that
    /// came from a survey.
    pub positions: Vec<[f32; 3]>,
    /// How far each splat reaches along each of its own axes: the linear
    /// scale, the exponential already applied, which is the number the
    /// uncompressed form of this data carries.
    pub scales: Vec<[f32; 3]>,
    /// How each splat is turned, `xyzw`, unit length.
    pub rotations: Vec<[f32; 4]>,
    /// How solid each splat is, `0..=1`. The format stores this ready to
    /// use: no sigmoid is applied here, because one was applied when it was
    /// written.
    pub opacities: Vec<f32>,
    /// The direct term of each splat's colour, as a spherical-harmonic
    /// coefficient: a renderer reads a colour off it with `0.5 + SH_C0 * x`.
    pub sh0: Vec<[f32; 3]>,
    /// The bands above the direct term, or empty at degree 0.
    pub sh_rest: Vec<f32>,
    /// The highest band `sh_rest` holds, 0 to 3.
    pub sh_degree: u8,
    /// Whether the cloud was fitted antialiased. Carried, not acted on.
    pub antialiased: bool,
}

impl SpzCloud {
    /// How many splats it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }
}

/// Reads a cloud from the bytes a file or a glTF buffer view holds.
///
/// Which container it is is read off the first bytes and never guessed at by
/// trying one reader and then another: versions 1 to 3 are one gzip member
/// and open on gzip's two bytes, and a version 4 file is in the clear to its
/// table of contents and opens on `NGSP` itself.
///
/// # Errors
///
/// [`SpzError`], which names what the stream said and what was expected.
pub fn decode(bytes: &[u8]) -> Result<SpzCloud, SpzError> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut inflated = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .take(MAX_INFLATED + 1)
            .read_to_end(&mut inflated)
            .map_err(|e| SpzError::Gzip(e.to_string()))?;
        if inflated.len() as u64 > MAX_INFLATED {
            return Err(SpzError::TooBig);
        }
        return decode_plain(&inflated);
    }
    decode_plain(bytes)
}

/// Reads a cloud from bytes that are already inflated.
///
/// # Errors
///
/// [`SpzError`], which names what the stream said and what was expected.
pub fn decode_plain(bytes: &[u8]) -> Result<SpzCloud, SpzError> {
    // The magic and the version, which every version puts in the same place
    // and which say between them how long the header is and what follows it.
    let head = bytes.get(..8).ok_or(SpzError::Truncated {
        claimed: 0,
        needed: 8,
        held: bytes.len(),
    })?;
    let magic = word(head, 0);
    if magic != MAGIC {
        return Err(SpzError::NotSpz(magic));
    }
    match word(head, 4) {
        version @ 1..=3 => legacy(bytes, version),
        4 => crate::v4::decode(bytes),
        other => Err(SpzError::Version(other)),
    }
}

/// Reads a version 1 to 3 cloud: a 16-byte header and then the six runs, one
/// after another, with nothing between them.
fn legacy(bytes: &[u8], version: u32) -> Result<SpzCloud, SpzError> {
    let head = bytes.get(..HEADER).ok_or(SpzError::Truncated {
        claimed: 0,
        needed: HEADER,
        held: bytes.len(),
    })?;
    let claimed = word(head, 8);
    let shape = Shape::new(version, claimed, head[12], head[13], head[14])?;
    let runs = shape
        .runs()
        .ok_or(SpzError::TooMany(claimed, shape.degree))?;
    let needed = Shape::total(&runs)
        .and_then(|b| usize::try_from(b).ok())
        .and_then(|b| b.checked_add(HEADER))
        .ok_or(SpzError::TooMany(claimed, shape.degree))?;
    let body = bytes.get(HEADER..needed).ok_or(SpzError::Truncated {
        claimed,
        needed,
        held: bytes.len(),
    })?;
    Ok(shape.read(body, &runs))
}

/// What a header says about the cloud it opens, in the words every version
/// of the format shares.
pub(crate) struct Shape {
    /// Which version wrote it, which decides how wide two of the runs are.
    version: u32,
    /// How many splats, as a count this machine can index by.
    splats: usize,
    /// The highest band of harmonics the cloud carries.
    pub(crate) degree: u8,
    /// Where the point sits in a position's fixed-point number.
    fractional_bits: u8,
    /// Whether the cloud was fitted antialiased.
    antialiased: bool,
}

impl Shape {
    /// Reads the part of a header that every version says the same way, and
    /// refuses a degree or a count the format does not hold.
    pub(crate) fn new(
        version: u32,
        claimed: u32,
        degree: u8,
        fractional_bits: u8,
        flags: u8,
    ) -> Result<Self, SpzError> {
        if degree > MAX_SH_DEGREE {
            return Err(SpzError::Degree(degree));
        }
        Ok(Self {
            version,
            splats: usize::try_from(claimed).map_err(|_| SpzError::TooMany(claimed, degree))?,
            degree,
            fractional_bits,
            antialiased: flags & FLAG_ANTIALIASED != 0,
        })
    }

    /// How many bytes each run takes, in the order the format writes them:
    /// positions, alphas, colours, scales, rotations, harmonics.
    ///
    /// `None` when that many splats do not fit in this machine's addresses.
    pub(crate) fn runs(&self) -> Option<[usize; 6]> {
        // A version 1 stream holds its positions as half floats, and from
        // version 3 a rotation is the three smallest components of the
        // quaternion in one word rather than three bytes.
        let widths = [
            if self.version == 1 { 6 } else { 9 },
            1,
            3,
            3,
            if self.version >= 3 { 4 } else { 3 },
            dimensions_for_degree(self.degree) * 3,
        ];
        let mut runs = [0usize; 6];
        for (run, width) in runs.iter_mut().zip(widths) {
            *run = self.splats.checked_mul(width)?;
        }
        Some(runs)
    }

    /// What the runs come to together, as a width no machine's addresses can
    /// cut short.
    pub(crate) fn total(runs: &[usize; 6]) -> Option<u64> {
        runs.iter()
            .try_fold(0u64, |sum, &run| sum.checked_add(run as u64))
    }

    /// Reads the cloud from its runs laid end to end, which is how version 1
    /// to 3 hold them and what version 4's streams come to once decompressed.
    ///
    /// `body` is exactly [`Shape::total`] bytes long.
    pub(crate) fn read(&self, body: &[u8], runs: &[usize; 6]) -> SpzCloud {
        let n = self.splats;
        let version = self.version;
        // Each `split_at` hands back exactly its own run, so a mistake in the
        // widths above is a mistake in the length of the last one and never a
        // silent overlap between two.
        let (positions, body) = body.split_at(runs[0]);
        let (alphas, body) = body.split_at(runs[1]);
        let (colours, body) = body.split_at(runs[2]);
        let (scales, body) = body.split_at(runs[3]);
        let (rotations, harmonics) = body.split_at(runs[4]);

        SpzCloud {
            positions: read_positions(positions, version, self.fractional_bits, n),
            scales: (0..n)
                .map(|i| {
                    let s = &scales[i * 3..];
                    [exponential(s[0]), exponential(s[1]), exponential(s[2])]
                })
                .collect(),
            rotations: read_rotations(rotations, version, n),
            opacities: alphas.iter().map(|&a| f32::from(a) / 255.0).collect(),
            sh0: (0..n)
                .map(|i| {
                    let c = &colours[i * 3..];
                    [direct(c[0]), direct(c[1]), direct(c[2])]
                })
                .collect(),
            sh_rest: harmonics.iter().map(|&q| band(q)).collect(),
            sh_degree: self.degree,
            antialiased: self.antialiased,
        }
    }
}

/// A little-endian word of the header.
pub(crate) fn word(head: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]])
}

/// The positions: three half floats a splat in version 1, and three
/// little-endian 24-bit fixed-point numbers after that, the point sitting
/// `fractional_bits` from the bottom.
fn read_positions(bytes: &[u8], version: u32, fractional_bits: u8, n: usize) -> Vec<[f32; 3]> {
    if version == 1 {
        return (0..n)
            .map(|i| {
                let p = &bytes[i * 6..];
                [half_at(p, 0), half_at(p, 2), half_at(p, 4)]
            })
            .collect();
    }
    // `1 << fractional_bits` as a float: the header's byte is a bit count,
    // and a count past 31 would shift a word away entirely.
    let unit = 1.0 / (1u64 << fractional_bits.min(31)) as f32;
    (0..n)
        .map(|i| {
            let p = &bytes[i * 9..];
            [fixed(p, 0) * unit, fixed(p, 3) * unit, fixed(p, 6) * unit]
        })
        .collect()
}

/// One 24-bit two's-complement number, little-endian, as a float.
fn fixed(bytes: &[u8], at: usize) -> f32 {
    let raw =
        u32::from(bytes[at]) | (u32::from(bytes[at + 1]) << 8) | (u32::from(bytes[at + 2]) << 16);
    // Sign-extend bit 23 into the word, then read it as signed.
    let signed = if raw & 0x0080_0000 != 0 {
        (raw | 0xff00_0000) as i32
    } else {
        raw as i32
    };
    signed as f32
}

/// One half float.
fn half_at(bytes: &[u8], at: usize) -> f32 {
    half::f16::from_le_bytes([bytes[at], bytes[at + 1]]).to_f32()
}

/// A stored scale into the linear one. The byte holds the natural logarithm
/// of the scale, offset by 10 and multiplied by 16.
fn exponential(byte: u8) -> f32 {
    (f32::from(byte) / 16.0 - 10.0).exp()
}

/// A stored colour byte into the direct term of the harmonics.
fn direct(byte: u8) -> f32 {
    (f32::from(byte) / 255.0 - 0.5) / COLOUR_SCALE
}

/// A stored harmonic byte into its coefficient.
fn band(byte: u8) -> f32 {
    (f32::from(byte) - 128.0) / 128.0
}

/// The rotations, `xyzw`.
///
/// Before version 3 the three first components are stored a byte each and
/// `w`, made positive when the cloud was written, is reconstructed from the
/// quaternion being unit length. From version 3 the *largest* component is
/// the one left out — it is the one whose sign costs nothing and whose
/// reconstruction loses the least — and the other three travel in one word:
/// which component was dropped in the top two bits, then each of the
/// remaining three in index order as a sign bit and nine bits of magnitude,
/// the magnitude being a fraction of 1/√2, which is as large as the second
/// largest component of a unit quaternion can be.
fn read_rotations(bytes: &[u8], version: u32, n: usize) -> Vec<[f32; 4]> {
    if version < 3 {
        return (0..n)
            .map(|i| {
                let r = &bytes[i * 3..];
                let x = (f32::from(r[0]) - 127.5) / 127.5;
                let y = (f32::from(r[1]) - 127.5) / 127.5;
                let z = (f32::from(r[2]) - 127.5) / 127.5;
                let squares = x * x + y * y + z * z;
                if squares > 1.0 {
                    // Three bytes can describe three components that are
                    // together longer than a unit quaternion, which no
                    // rotation is. A writer's rounding leaves them a hair
                    // over; anything else is a broken stream. Either way the
                    // caller is handed a rotation it can use, not a scaling
                    // dressed as one.
                    let shrink = squares.sqrt().recip();
                    return [x * shrink, y * shrink, z * shrink, 0.0];
                }
                [x, y, z, reconstructed(squares)]
            })
            .collect();
    }
    (0..n)
        .map(|i| {
            let r = &bytes[i * 4..];
            let packed = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
            let largest = (packed >> 30) as usize;
            let mut q = [0.0f32; 4];
            let mut squares = 0.0f32;
            // The three that travelled, in index order, from the top of the
            // word down: bits 20, 10 and 0.
            let mut shift = 20;
            for (component, value) in q.iter_mut().enumerate() {
                if component == largest {
                    continue;
                }
                let field = (packed >> shift) & 0x3ff;
                let magnitude = (field & 0x1ff) as f32 / 511.0 * std::f32::consts::FRAC_1_SQRT_2;
                *value = if field & 0x200 != 0 {
                    -magnitude
                } else {
                    magnitude
                };
                squares += magnitude * magnitude;
                shift -= 10;
            }
            q[largest] = reconstructed(squares);
            q
        })
        .collect()
}

/// The component left out, from the squares of the ones that travelled. A
/// cloud written with a little rounding can push the sum just past one; the
/// floor keeps the root real and the quaternion usable.
fn reconstructed(squares: f32) -> f32 {
    (1.0 - squares).max(0.0).sqrt()
}

#[cfg(test)]
#[path = "decode_tests.rs"]
mod tests;
