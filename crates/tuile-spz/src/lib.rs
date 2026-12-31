// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! SPZ: a gaussian splat cloud, compressed, read into plain numbers.
//!
//! A `.spz` file — and the blob a glTF primitive carries under
//! `KHR_gaussian_splatting_compression_spz_2` — is one gzip member holding a
//! 16-byte header and then six runs of bytes, one per attribute, every run
//! `n` elements long. Nothing in it is a renderer's business: this crate
//! turns those bytes into positions in metres, linear scales, unit
//! quaternions, opacities in `0..1` and spherical-harmonic coefficients, and
//! stops there.
//!
//! ```no_run
//! let bytes = std::fs::read("cloud.spz").expect("read");
//! let cloud = tuile_spz::decode(&bytes).expect("decode");
//! println!("{} splats, harmonics to degree {}", cloud.len(), cloud.sh_degree);
//! ```
//!
//! What it does not read, and says so plainly rather than guessing: version 4
//! and above, whose attributes are separate Zstd streams behind a table of
//! contents, and the extension records a version 3 file may carry after its
//! attributes (they are skipped, which is what the format asks of a reader
//! that does not know them).

mod decode;

pub use decode::{decode, decode_plain, dimensions_for_degree, SpzCloud, SpzError, MAX_SH_DEGREE};
