// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the page says, in words.
//!
//! One rule, and everything here follows from it: **a reader should never have
//! to learn a definition in order to read a number, and never have to compute
//! anything.**
//!
//! So a sentence that states what happened is the page, and a sentence that
//! defends how a figure was made is a footnote. "Download delay p95: 4.171559"
//! is three terms and an unrounded number; *the ground arrived in 4.2 s* is
//! the same fact, read at a glance, and it is the fact the reader came for.
//!
//! The rules the figures are made by have not moved an inch — the median of a
//! version's valid repetitions, the worst frame in a column, a version that
//! differs only when the ranges do not overlap. They are still exactly as
//! strict. They are simply not the reader's homework.
//!
//! # Measured as nothing is not the same as not measured
//!
//! This is the one distinction the plain words must *never* blur, because it
//! is the one a reader acts on. "No holes, in any frame" is a result. "Holes
//! were not measured in this run" is an absence. Written as `0` and `null`
//! they look like neighbours; written as words they are plainly different
//! things, which is the whole argument for writing them as words.

use tuile_bench_history::wire::LatestRun;

/// The five figures in the order the contract gives them (§3.7), each as a
/// sentence rather than a term.
///
/// `measured` is what the figure says when the run measured it and it is not
/// zero, `none` what it says when the run measured it as nothing at all, and
/// `absent` what it says when the run did not measure it.
struct Phrasing {
    measured: fn(f64) -> String,
    none: &'static str,
    absent: &'static str,
}

const PHRASINGS: [Phrasing; 5] = [
    Phrasing {
        measured: |v| {
            format!(
                "Ground was missing from the screen for {} in total",
                secs(v)
            )
        },
        none: "No holes in the ground, in any frame",
        absent: "Holes were not measured in this run",
    },
    Phrasing {
        measured: |v| format!("The ground arrived in {}", secs(v)),
        none: "The ground was there at once",
        absent: "How long the ground took was not measured in this run",
    },
    Phrasing {
        measured: |v| format!("The picture flickered {} a minute", times(v)),
        none: "The picture never flickered",
        absent: "Flicker was not measured in this run",
    },
    Phrasing {
        measured: |v| format!("A texture arrived late {} a minute", times(v)),
        none: "No texture arrived late",
        absent: "Late textures were not measured in this run",
    },
    Phrasing {
        measured: |v| {
            format!(
                "The ground changed shape under the camera {} a minute",
                times(v)
            )
        },
        none: "The ground never changed shape under the camera",
        absent: "Shape changes were not measured in this run",
    },
];

/// A duration, rounded to something a person reads rather than to the
/// precision the checker happened to write. 4.171559 is not four significant
/// figures of truth; it is a float.
#[must_use]
pub fn secs(value: f64) -> String {
    if value < 0.1 {
        format!("{:.0} ms", value * 1000.0)
    } else if value < 10.0 {
        format!("{value:.1} s")
    } else {
        format!("{value:.0} s")
    }
}

/// A rate, as a count of times.
#[must_use]
pub fn times(value: f64) -> String {
    if (value - 1.0).abs() < 0.05 {
        "once".to_owned()
    } else if value < 10.0 {
        format!("{value:.1} times")
    } else {
        format!("{value:.0} times")
    }
}

/// What one figure of a run says, in a sentence.
#[must_use]
pub fn figure(index: usize, value: Option<f64>) -> String {
    let Some(phrasing) = PHRASINGS.get(index) else {
        return String::new();
    };
    match value {
        None => phrasing.absent.to_owned(),
        Some(v) if !v.is_finite() => phrasing.absent.to_owned(),
        Some(v) if v <= 0.0 => phrasing.none.to_owned(),
        Some(v) => (phrasing.measured)(v),
    }
}

/// Why the bench refused a run, in words rather than in its own vocabulary.
///
/// A reason it does not know is shown as it was written, not hidden: a token
/// nobody has a sentence for is still the truth, and inventing a friendly
/// phrase for it would be worse than showing it.
#[must_use]
pub fn reason(token: &str) -> String {
    match token {
        "corridor_incomplete" => "the ground it needed was not all there".to_owned(),
        "frames_lost" => "frames went missing while it was being recorded".to_owned(),
        "frames_refused" => "frames could not be recorded fast enough".to_owned(),
        "readback_full" => "the recorder ran out of room".to_owned(),
        "capture_slowed_render" => "recording may have slowed the drawing itself".to_owned(),
        "topics_dropped" => "part of the recording was dropped".to_owned(),
        other => other.to_owned(),
    }
}

/// A list of reasons, joined as a person would say them.
#[must_use]
pub fn reasons(tokens: &[String]) -> String {
    let said: Vec<String> = tokens.iter().map(|t| reason(t)).collect();
    match said.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// A run's title: what it is, not where it is stored.
///
/// The store key stays available underneath, because it is how a person finds
/// the run again — but a key is an address, and nobody reads an address.
#[must_use]
pub fn title(run: &LatestRun) -> String {
    let mut parts = vec![
        scenario(&run.flight.scenario),
        run.flight.relief_name.to_lowercase(),
    ];
    if let Some(when) = run.started.as_deref().and_then(when) {
        parts.push(when);
    }
    parts.push(version(&run.version));
    parts.join(" · ")
}

/// A scenario's name as a phrase: `pyrenees-low-ground` is a key, "Pyrenees
/// low ground" is a name. Nothing is invented — the words are the key's own,
/// with the hyphens taken out.
#[must_use]
pub fn scenario(name: &str) -> String {
    let spaced = name.replace('-', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// The engine version without the build it was cut from: `v0.22.0` reads,
/// `v0.22.0-94e40d35dd94` does not. The whole of it stays in the key line.
#[must_use]
pub fn version(version: &str) -> String {
    version
        .split_once('-')
        .map_or(version, |(v, _)| v)
        .to_owned()
}

/// A day and a time from the instant in a run's id, as a person writes them.
#[must_use]
pub fn when(started: &str) -> Option<String> {
    // "2027-01-01 14:31:37Z"
    let (date, rest) = started.split_once(' ')?;
    let mut parts = date.split('-');
    let _year = parts.next()?;
    let month: usize = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let name = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .get(month.checked_sub(1)?)?;
    let time = rest.get(..5)?;
    Some(format!("{day} {name}, {time}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one distinction the words must never blur. Written as `0` and
    /// `null` these look like neighbours; a reader acts on them differently,
    /// so they are said differently.
    #[test]
    fn measured_as_nothing_is_not_the_same_as_not_measured() {
        let none = figure(0, Some(0.0));
        let absent = figure(0, None);
        assert_eq!(none, "No holes in the ground, in any frame");
        assert_eq!(absent, "Holes were not measured in this run");
        assert_ne!(none, absent);
        // Neither says "null", "zero" or "n/a": the reader is told what is so.
        for said in [&none, &absent] {
            assert!(!said.contains("null"), "{said}");
            assert!(!said.contains("0"), "{said}");
        }
    }

    /// A figure that is not a number at all is an absence, not a result.
    #[test]
    fn a_figure_that_is_not_a_number_was_not_measured() {
        assert_eq!(figure(1, Some(f64::NAN)), figure(1, None));
        assert_eq!(figure(1, Some(f64::INFINITY)), figure(1, None));
    }

    /// The real figure the store holds, said the way the page says it.
    #[test]
    fn a_duration_is_rounded_to_what_a_person_reads() {
        assert_eq!(figure(1, Some(4.171_559)), "The ground arrived in 4.2 s");
        assert_eq!(secs(0.042), "42 ms");
        assert_eq!(secs(12.6), "13 s");
    }

    #[test]
    fn a_rate_of_one_is_said_once() {
        assert_eq!(times(1.0), "once");
        assert_eq!(times(2.0), "2.0 times");
    }

    /// A reason the page has no sentence for is shown as it was written,
    /// rather than dressed up or dropped.
    #[test]
    fn an_unknown_reason_is_shown_as_it_was_written() {
        assert_eq!(
            reason("corridor_incomplete"),
            "the ground it needed was not all there"
        );
        assert_eq!(reason("some_new_check"), "some_new_check");
        assert_eq!(
            reasons(&["corridor_incomplete".to_owned(), "frames_lost".to_owned()]),
            "the ground it needed was not all there and frames went missing while it was being recorded"
        );
        assert_eq!(reasons(&[]), "");
    }

    /// The page answers rather than asking. The real run the store holds: the
    /// bench accepted it, one figure was measured and four were not, and the
    /// sentence says both without the reader computing anything.
    #[test]
    fn the_page_says_what_happened() {
        let mut run = sample();
        run.figures = vec![None, Some(4.171_559), None, None, None];
        assert_eq!(
            answer(&run),
            "The ground arrived in 4.2 s. 4 other things were not measured in this run."
        );

        run.valid = false;
        run.reasons = vec!["corridor_incomplete".to_owned()];
        assert_eq!(
            answer(&run),
            "This run was not counted: the ground it needed was not all there."
        );

        run.valid = true;
        run.reasons = Vec::new();
        run.figures = vec![None; 5];
        assert_eq!(
            answer(&run),
            "This run finished, but nothing was measured in it."
        );
    }

    fn sample() -> LatestRun {
        LatestRun {
            run: "20270101T143137Z-r1-395de3".to_owned(),
            path:
                "viewer/ground/pyrenees-low-ground/4b956cc2/v0.22.0-94e4/20270101T143137Z-r1-395de3"
                    .to_owned(),
            started: Some("2027-01-01 14:31:37Z".to_owned()),
            flight: tuile_bench_history::wire::FlightEntry {
                half: "viewer".to_owned(),
                relief: "ground".to_owned(),
                relief_name: "World terrain".to_owned(),
                scenario: "pyrenees-low-ground".to_owned(),
                digest: "4b956cc2a761cc12".to_owned(),
                path: "viewer/ground/pyrenees-low-ground/4b956cc2a761cc12".to_owned(),
            },
            version: "v0.22.0-94e40d35dd94".to_owned(),
            valid: true,
            reasons: Vec::new(),
            unevaluated: Vec::new(),
            checked: true,
            gpu_class: "NVIDIA L4 | NVIDIA 580".to_owned(),
            read_digest: None,
            figures: vec![None; 5],
            frames: Some(161),
        }
    }

    /// The title is what the run is, and the key stays available underneath.
    #[test]
    fn a_run_is_titled_by_what_it_is_not_by_where_it_is_stored() {
        assert_eq!(scenario("pyrenees-low-ground"), "Pyrenees low ground");
        assert_eq!(version("v0.22.0-94e40d35dd94"), "v0.22.0");
        assert_eq!(
            when("2027-01-01 14:31:37Z").as_deref(),
            Some("1 Jan, 14:31")
        );
        assert_eq!(when("not an instant"), None);
        assert_eq!(
            title(&sample()),
            "Pyrenees low ground · world terrain · 1 Jan, 14:31 · v0.22.0"
        );
    }
}

/// What a run says happened, in one sentence: the page's own answer rather
/// than the question put back to the reader.
///
/// A page that heads itself "did this change make it slower?" has not done its
/// work. It knows.
#[must_use]
pub fn answer(run: &LatestRun) -> String {
    if !run.valid {
        let why = reasons(&run.reasons);
        return if why.is_empty() {
            "This run was not counted, and does not say why.".to_owned()
        } else {
            format!("This run was not counted: {why}.")
        };
    }
    let measured: Vec<usize> = run
        .figures
        .iter()
        .enumerate()
        .filter(|(_, v)| v.is_some_and(f64::is_finite))
        .map(|(i, _)| i)
        .collect();
    if measured.is_empty() {
        return "This run finished, but nothing was measured in it.".to_owned();
    }
    // Holes first, because that is what the bench exists to find; otherwise
    // whatever it did measure.
    let first = measured.first().copied().unwrap_or(0);
    let said = figure(first, run.figures.get(first).copied().flatten());
    let rest = run.figures.len() - measured.len();
    if rest == 0 {
        format!("{said}.")
    } else {
        format!(
            "{said}. {rest} other {} not measured in this run.",
            if rest == 1 {
                "thing was"
            } else {
                "things were"
            }
        )
    }
}
