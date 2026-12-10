// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scenario's directory and its digest, over a synthetic ground.

use tuile_bench::compose::{compose, offset};
use tuile_bench::digest::digest;
use tuile_bench::flight;
use tuile_bench::scenario::Scenario;
use tuile_bench::write_scenario;

fn plain(_lon: f64, _lat: f64) -> Option<f64> {
    Some(800.0)
}

fn text() -> String {
    let start = (0.52, 42.70);
    let end = offset(start, 0.0, 600.0);
    format!(
        r#"
[scenario]
name = "synthetic"
corridor = "somewhere"
corridor_digest = "00112233445566ff"
refresh_hz = 60
pace = "wall"

[follow]
lead_s = 2.0
smooth_s = 1.5
clearance_m = 30

[[segment]]
kind = "hold"
seconds = 2

[[segment]]
kind = "path"
waypoints = [
  "{},{},agl=100:0,-5:50",
  "{},{},agl=100:0,-5:50",
]

[[segment]]
kind = "hold"
seconds = 1
"#,
        start.0, start.1, end.0, end.1
    )
}

/// Composes `text` over the plain and writes it under `out`.
fn written(text: &str, out: &std::path::Path) -> std::path::PathBuf {
    let scenario = Scenario::parse(text).expect("parses");
    let composed = compose(&scenario, &plain).expect("composes");
    let rows = flight::rows(&composed, &plain).expect("rows");
    write_scenario(text, &scenario, &composed, &rows, out).expect("written")
}

/// The directory is `scenarios/<name>/<digest>/`, the scenario file copied
/// as given beside its tape, and the tape holds the flight.
#[test]
fn a_scenario_is_kept_under_its_name_and_digest() {
    let out = tempfile::tempdir().expect("dir");
    let dir = written(&text(), out.path());
    let key = digest(&text()).expect("digest");
    assert_eq!(key.len(), 16);
    assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(dir, out.path().join("scenarios/synthetic").join(&key));
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .expect("listed")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["scenario.toml", "tape.mcap"]);
    let scenario = Scenario::parse(&text()).expect("parses");
    let composed = compose(&scenario, &plain).expect("composes");
    let (_, rows) = flight::read(&dir.join("tape.mcap")).expect("the flight");
    assert_eq!(rows, flight::rows(&composed, &plain).expect("rows"));
    assert_eq!(
        std::fs::read_to_string(dir.join("scenario.toml")).expect("read"),
        text()
    );
}

/// Composing the same file twice gives the same digest and the same bytes,
/// to the byte: nothing written carries a wall time or a random id.
#[test]
fn composing_twice_gives_the_same_digest_and_the_same_bytes() {
    let (a, b) = (
        tempfile::tempdir().expect("dir"),
        tempfile::tempdir().expect("dir"),
    );
    let (da, db) = (written(&text(), a.path()), written(&text(), b.path()));
    assert_eq!(da.file_name(), db.file_name());
    for file in ["scenario.toml", "tape.mcap"] {
        let (x, y) = (
            std::fs::read(da.join(file)).expect("read"),
            std::fs::read(db.join(file)).expect("read"),
        );
        assert!(!x.is_empty());
        assert!(x == y, "{file} differs between two compositions");
    }
}

/// A changed number in any segment, or in the corridor digest, is another
/// scenario.
#[test]
fn a_changed_number_changes_the_digest() {
    let base = digest(&text()).expect("digest");
    for (from, to) in [
        ("seconds = 2", "seconds = 3"),
        ("seconds = 1", "seconds = 1.05"),
        ("-5:50\",\n  \"", "-5:50.04\",\n  \""),
        ("lead_s = 2.0", "lead_s = 2.5"),
        ("00112233445566ff", "00112233445566fe"),
    ] {
        let changed = text().replacen(from, to, 1);
        assert_ne!(changed, text(), "{from}");
        assert_ne!(digest(&changed).expect("digest"), base, "{from} -> {to}");
    }
}

/// A reordered key, a comment, a blank line, an integer written as a float:
/// the same scenario.
#[test]
fn a_reordered_key_a_comment_or_a_spelling_of_a_number_does_not() {
    let base = digest(&text()).expect("digest");
    let reordered = text().replace(
        "refresh_hz = 60\npace = \"wall\"\n",
        "pace = \"wall\"\nrefresh_hz = 60\n",
    );
    let commented = format!("# a comment\n\n{}\n# another\n", text());
    let spelled = text().replace("seconds = 2", "seconds = 2.0");
    for (what, other) in [
        ("reordered", reordered),
        ("commented", commented),
        ("spelled", spelled),
    ] {
        assert_ne!(other, text(), "{what}");
        assert_eq!(digest(&other).expect("digest"), base, "{what}");
    }
}
