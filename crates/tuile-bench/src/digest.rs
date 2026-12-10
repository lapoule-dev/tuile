// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scenario's digest: `docs/23-flight-bench.md` §3.8.
//!
//! The SHA-256 of the scenario file's canonical form, which holds the
//! corridor digest it names; the first 16 hex digits are the key of the
//! scenario's directory.
//!
//! The canonical form is the file's values, not its text: keys sorted, no
//! comments or spacing, every number in its shortest round-trip form (an
//! integer and the float of the same value are the same number). Two files
//! that say the same thing have the same digest; changing any value in any
//! segment changes it.
//!
//! `corridor_digest` is carried into the digest as the file states it; the
//! corridor opened for the run is checked against it by
//! [`crate::corridor::Corridor::check_scenario`].

use sha2::{Digest, Sha256};

/// The file's canonical form.
pub fn canonical(text: &str) -> Result<String, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| format!("scenario: {e}"))?;
    let mut out = String::new();
    canonical_value(&toml::Value::Table(table), &mut out);
    Ok(out)
}

/// Writes the canonical form of one value (a table of a file, say) into `out`:
/// what [`canonical`] does for a whole file, so that another part of the
/// bench (the network profile) is keyed by the same rule.
pub fn canonical_value(v: &toml::Value, out: &mut String) {
    use std::fmt::Write;
    match v {
        toml::Value::String(s) => {
            let _ = write!(out, "{s:?}");
        }
        toml::Value::Integer(i) => {
            let _ = write!(out, "{}", *i as f64);
        }
        toml::Value::Float(f) => {
            let _ = write!(out, "{f}");
        }
        toml::Value::Boolean(b) => {
            let _ = write!(out, "{b}");
        }
        toml::Value::Datetime(d) => {
            let _ = write!(out, "{:?}", d.to_string());
        }
        toml::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_value(item, out);
            }
            out.push(']');
        }
        toml::Value::Table(table) => {
            // Sorted by key, whatever order the file or the map holds.
            let mut keys: Vec<&String> = table.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{key:?}:");
                canonical_value(&table[key], out);
            }
            out.push('}');
        }
    }
}

/// The 16 hex digits that key a scenario: the SHA-256 of its canonical form,
/// which holds the corridor digest the file names (`scenario.corridor_digest`,
/// as stated).
pub fn digest(text: &str) -> Result<String, String> {
    Ok(Sha256::digest(canonical(text)?.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect())
}
