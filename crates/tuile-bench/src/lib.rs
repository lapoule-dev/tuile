// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's tools (`docs/23-flight-bench.md`).
//!
//! - [`scenario`]: a scenario file, read and checked;
//! - [`compose`]: a scenario made into a tape's frames, every height above
//!   the ground resolved against a [`tuile_tape::follow::Ground`];
//! - [`digest`]: the key of a scenario, from the values its file states;
//! - [`flight`]: the flight as composed, one message per frame, written
//!   into the tape beside its cameras;
//! - [`terrain`]: that ground, read from a quantized-mesh terrain source;
//! - [`mirror`]: a corridor filled from tile services, at bake time.
//!
//! [`flight::write_tape`] writes the frames as a tape that states its own
//! wall frame period, which is what wall-clock playback reads, with the
//! flight beside them.

pub mod compose;
pub mod corridor;
pub mod digest;
pub mod flight;
pub mod mirror;
pub mod network;
pub mod scenario;
pub mod server;
pub mod terrain;

use std::path::Path;

/// Writes a composed scenario under `out` as the bench keeps it:
/// `scenarios/<name>/<digest>/{scenario.toml, tape.mcap}`, the scenario
/// file copied as given and the flight in the tape. Returns the directory.
///
/// Nothing written carries a wall time or a random id: composing the same
/// file over the same ground twice gives the same bytes.
pub fn write_scenario(
    text: &str,
    scenario: &scenario::Scenario,
    composed: &compose::Composed,
    rows: &[flight::Row],
    out: &Path,
) -> Result<std::path::PathBuf, String> {
    let key = digest::digest(text)?;
    let dir = out.join("scenarios").join(&scenario.name).join(key);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(dir.join("scenario.toml"), text)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    flight::write_tape(composed, rows, &dir.join("tape.mcap"))?;
    Ok(dir)
}
