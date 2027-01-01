// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! SPZ: a gaussian splat cloud, compressed, read into plain numbers.
//!
//! A `.spz` file — and the blob a glTF primitive carries under
//! `KHR_gaussian_splatting_compression_spz_2` — holds six runs of bytes, one
//! per attribute, every run `n` elements long. Versions 1 to 3 put them in
//! one gzip member behind a 16-byte header; version 4 gives each its own Zstd
//! stream behind a 32-byte header and a table of contents, so that a writer
//! can compress them in parallel and a reader decompress them the same way.
//! Either way the numbers are the same numbers. Nothing in them is a
//! renderer's business: this crate turns those bytes into positions in
//! metres, linear scales, unit quaternions, opacities in `0..1` and
//! spherical-harmonic coefficients, and stops there.
//!
//! ```no_run
//! let bytes = std::fs::read("cloud.spz").expect("read");
//! let cloud = tuile_spz::decode(&bytes).expect("decode");
//! println!("{} splats, harmonics to degree {}", cloud.len(), cloud.sh_degree);
//! ```
//!
//! What it does not read, and says so plainly rather than guessing: a version
//! above 4, and the vendor extension records a file may carry. The records
//! are skipped, which is what the format asks of a reader that does not know
//! them, and what it lays them out to allow — before the table of contents in
//! the clear, or after the last stream as Zstd frames every decoder steps
//! over.

mod decode;
mod v4;

pub use decode::{decode, decode_plain, dimensions_for_degree, SpzCloud, SpzError, MAX_SH_DEGREE};
