// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's tools (`docs/23-flight-bench.md`).
//!
//! - [`scenario`]: a scenario file, read and checked;
//! - [`compose`]: a scenario made into a tape's frames, every height above
//!   the ground resolved against a [`tuile_tape::follow::Ground`];
//! - [`flight`]: the flight as composed, one row per frame, as Parquet;
//! - [`terrain`]: that ground, read from a quantized-mesh terrain source.
//!
//! [`write_tape`] writes the frames as a tape that states its own wall frame
//! period, which is what wall-clock playback reads.

pub mod compose;
pub mod flight;
pub mod scenario;
pub mod terrain;

use std::path::Path;

use tuile_tape::Tape;

/// Writes `composed` to `path` as a tape that states its wall frame period.
/// Returns the number of frames written.
pub fn write_tape(composed: &compose::Composed, path: &Path) -> Result<u64, String> {
    let mut tape = Tape::recording(path).map_err(|e| e.to_string())?;
    tape.set_pace(composed.pace).map_err(|e| e.to_string())?;
    for frame in &composed.frames {
        tape.push(*frame);
    }
    tape.finish().map_err(|e| e.to_string())
}
