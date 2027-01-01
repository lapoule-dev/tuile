// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One engine version set against the next: the five figures, their medians
//! and spreads, and the statements a reader is owed
//! (`docs/23-flight-bench.md` §3.7 and §6).
//!
//! The question this answers is the only one anybody brings to the bench:
//! *did this change make it slower, and where?* The figures answer "did it";
//! [`crate::align`] and the per-frame rows answer "where".
//!
//! **Two versions differ on a figure only when their ranges do not overlap**
//! (§6). Three valid repetitions a side, medians and spreads, and no verdict
//! at all from one run against one run — a figure that moved inside the run to
//! run spread says nothing about the engine.
//!
//! Three things put two runs **side by side rather than differenced**, each
//! with the statement that says why ([`Caveat`]): too few valid runs, more
//! than one GPU class, and runs that did not read the same world. None of
//! these hides a run — an invalid run is listed with its reasons, never
//! dropped — and none of them is a banner the page invents: the server says
//! it, the page shows what the server said.
//!
//! What is a **refusal** rather than a caveat is in [`crate::key`]: a pair
//! across reliefs, or across flights, is never served at all.
//!
//! Pure, and built for wasm as well as for the server.

use serde::{Deserialize, Serialize};

use crate::key::RunKey;

/// Valid repetitions a side before two versions are compared at all (§6).
pub const REPETITIONS: usize = 3;

/// One of the bench's five figures: where it sits in a run's summary record,
/// what it is called and what it is measured in.
///
/// They are in the owner's order of attention (§1): holes first, then download
/// delay, then flicker, then textures, then vertices. Lower is better for
/// every one of them — they are all counts of something going wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Figure {
    /// Its name in the summary and on `/anomalies`.
    pub id: &'static str,
    /// How it is named to a reader.
    pub label: &'static str,
    /// What it is measured in.
    pub unit: &'static str,
    /// The key under `id` in the summary record that carries the value.
    pub value_key: &'static str,
}

/// The five figures, in the owner's order.
pub const FIGURES: [Figure; 5] = [
    Figure {
        id: "holes",
        label: "Holes",
        unit: "screen-s",
        value_key: "screen_seconds",
    },
    Figure {
        id: "download_delay",
        label: "Download delay (p95)",
        unit: "s",
        value_key: "p95_s",
    },
    Figure {
        id: "flicker",
        label: "Flicker",
        unit: "/min",
        value_key: "per_minute",
    },
    Figure {
        id: "texture_change",
        label: "Textures change",
        unit: "/min",
        value_key: "per_minute",
    },
    Figure {
        id: "vertex_change",
        label: "Vertices change",
        unit: "/min",
        value_key: "per_minute",
    },
];

impl Figure {
    /// The figure's value in one run's summary record, or `None` when the
    /// checker did not write it — a figure it could not evaluate is left out
    /// and named in the summary's `unevaluated` (§3.7), never written as zero.
    #[must_use]
    pub fn read(&self, summary: &serde_json::Value) -> Option<f64> {
        let v = summary.get(self.id)?.get(self.value_key)?.as_f64()?;
        v.is_finite().then_some(v)
    }

    /// The figure of that name, when it is one of the five.
    #[must_use]
    pub fn by_id(id: &str) -> Option<Self> {
        FIGURES.into_iter().find(|f| f.id == id)
    }
}

/// A figure over a version's valid repetitions: the median and the spread
/// (§6).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Spread {
    pub median: f64,
    pub min: f64,
    pub max: f64,
    /// How many runs it is over.
    pub runs: usize,
}

/// The median and the spread of what the runs measured, or `None` when none of
/// them measured it.
#[must_use]
pub fn spread(values: &[Option<f64>]) -> Option<Spread> {
    let mut v: Vec<f64> = values.iter().filter_map(|x| *x).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    let median = if v.len() % 2 == 1 {
        v[mid]
    } else {
        (v[mid - 1] + v[mid]) / 2.0
    };
    Some(Spread {
        median,
        min: v[0],
        max: v[v.len() - 1],
        runs: v.len(),
    })
}

/// Which way a figure moved, when it moved at all. Lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The new version measures lower: the change is an improvement.
    Lower,
    /// The new version measures higher: the change made it worse.
    Higher,
}

/// Whether two versions differ on one figure.
///
/// They differ **only when their ranges do not overlap** (§6). Ranges that
/// touch overlap: a figure whose spreads meet has not been shown to move.
#[must_use]
pub fn direction(before: Spread, next: Spread) -> Option<Direction> {
    if next.max < before.min {
        Some(Direction::Lower)
    } else if before.max < next.min {
        Some(Direction::Higher)
    } else {
        None
    }
}

/// One figure on both sides, with the verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigureReport {
    pub id: String,
    pub label: String,
    pub unit: String,
    pub before: Option<Spread>,
    pub next: Option<Spread>,
    /// Which way it moved, or `None` when the ranges overlap or the pair is
    /// not being differenced at all.
    pub moved: Option<Direction>,
}

/// One run as a comparison sees it: what it measured and what it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunFigures {
    /// The run id, which sorts by start.
    pub run: String,
    pub valid: bool,
    /// Why the bench refused it (§4); empty when it is valid.
    pub reasons: Vec<String>,
    /// What the bench could not judge: not measured, which is not the same as
    /// measured and wrong.
    pub unevaluated: Vec<String>,
    /// The adapter and the driver together (§6).
    pub gpu_class: String,
    /// The digest of every tile identity the run was answered with (§3.1).
    pub read_digest: Option<String>,
    /// The five figures, in the order of [`FIGURES`], as this run measured
    /// them.
    pub figures: Vec<Option<f64>>,
}

impl RunFigures {
    /// One run's figures, from its manifest and its summary records.
    #[must_use]
    pub fn read(
        run: &str,
        manifest: &serde_json::Value,
        summary: Option<&serde_json::Value>,
    ) -> Self {
        let strings = |at: &str| -> Vec<String> {
            manifest["validity"][at]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            run: run.to_owned(),
            valid: manifest["validity"]["valid"].as_bool() == Some(true),
            reasons: strings("reasons"),
            unevaluated: strings("unevaluated"),
            gpu_class: format!(
                "{} | {}",
                manifest["host"]["gpu"]
                    .as_str()
                    .unwrap_or("an unnamed adapter"),
                manifest["host"]["driver"]
                    .as_str()
                    .unwrap_or("an unnamed driver")
            ),
            read_digest: manifest["read"]["digest"].as_str().map(str::to_owned),
            figures: FIGURES
                .iter()
                .map(|f| summary.and_then(|s| f.read(s)))
                .collect(),
        }
    }
}

/// One side of the comparison: an engine version and its repetitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Side {
    pub version: String,
    pub runs: Vec<RunFigures>,
}

impl Side {
    /// The runs the bench declared valid: the only ones a figure is taken
    /// from (§6).
    #[must_use]
    pub fn valid(&self) -> Vec<&RunFigures> {
        self.runs.iter().filter(|r| r.valid).collect()
    }
}

/// Why two runs are put side by side rather than differenced.
///
/// Each carries its own statement. None of them hides a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "caveat", rename_all = "snake_case")]
pub enum Caveat {
    /// Fewer than [`REPETITIONS`] valid runs on a side.
    TooFewRuns {
        before: usize,
        next: usize,
        needed: usize,
    },
    /// The runs did not all draw on one GPU class.
    GpuClasses { classes: Vec<String> },
    /// The runs were not answered with the same tiles: the world moved under
    /// them, so a figure that moved is not the engine's doing (§3.1, §6).
    ReadsDiffer {
        before: Option<String>,
        next: Option<String>,
    },
}

impl Caveat {
    /// The statement shown to a reader. The server writes it; the page shows
    /// what the server wrote.
    #[must_use]
    pub fn statement(&self) -> String {
        match self {
            Self::TooFewRuns {
                before,
                next,
                needed,
            } => format!(
                "A pair of versions is compared on {needed} valid runs each; \
                 Before has {before} and New has {next}. An invalid repetition is \
                 replaced, never dropped silently, so the figures below are shown \
                 side by side and not differenced."
            ),
            Self::GpuClasses { classes } => format!(
                "These runs drew on {} GPU classes ({}). A figure compares only \
                 within one class: a difference here mixes the hardware with the \
                 engine, so the two sides are shown as they are and not differenced.",
                classes.len(),
                classes.join("; ")
            ),
            Self::ReadsDiffer { before, next } => format!(
                "The two sides were not answered with the same tiles \
                 (Before reads {}, New reads {}). The bench keeps no copy of a \
                 source, so a service may have evicted, refreshed or re-cut a tile \
                 between the runs: a figure that moved while the tiles moved is not \
                 the engine's doing. The two are shown side by side under this, and \
                 not differenced.",
                before.as_deref().unwrap_or("nothing it recorded"),
                next.as_deref().unwrap_or("nothing it recorded"),
            ),
        }
    }
}

/// Two versions set against each other, as far as they honestly can be.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub before: Side,
    pub next: Side,
    /// Whether the figures are differenced. False whenever there is a caveat.
    pub differenced: bool,
    /// What puts the two side by side instead, each with its statement.
    pub caveats: Vec<Caveat>,
    /// The statements of those caveats, in the same order, so a reader of the
    /// answer needs nothing but the answer.
    pub statements: Vec<String>,
    /// The five figures, in the order of [`FIGURES`].
    pub figures: Vec<FigureReport>,
}

/// The GPU classes the runs of both sides drew on, each once.
#[must_use]
pub fn gpu_classes(before: &Side, next: &Side) -> Vec<String> {
    let mut out: Vec<String> = before
        .runs
        .iter()
        .chain(next.runs.iter())
        .map(|r| r.gpu_class.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The read digests of a side's valid runs, each once: what world they were
/// answered with.
#[must_use]
fn read_digests(side: &Side) -> Vec<String> {
    let mut out: Vec<String> = side
        .valid()
        .iter()
        .filter_map(|r| r.read_digest.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Compare two versions of one flight over one relief.
///
/// The caller has already checked that the pair may be served at all
/// ([`crate::key::comparable`]): this takes it from there and decides what can
/// honestly be said about the figures.
#[must_use]
pub fn report(before: Side, next: Side) -> Report {
    let mut caveats = Vec::new();

    let valid_before = before.valid().len();
    let valid_next = next.valid().len();
    if valid_before < REPETITIONS || valid_next < REPETITIONS {
        caveats.push(Caveat::TooFewRuns {
            before: valid_before,
            next: valid_next,
            needed: REPETITIONS,
        });
    }

    let classes = gpu_classes(&before, &next);
    if classes.len() > 1 {
        caveats.push(Caveat::GpuClasses { classes });
    }

    let (reads_before, reads_next) = (read_digests(&before), read_digests(&next));
    // One world a side, and the same one on both, or the figures are not
    // differenced. Two digests inside one side is already two worlds.
    if reads_before != reads_next || reads_before.len() > 1 {
        caveats.push(Caveat::ReadsDiffer {
            before: one_of(&reads_before),
            next: one_of(&reads_next),
        });
    }

    let differenced = caveats.is_empty();
    let figures = FIGURES
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let side = |s: &Side| {
                let values: Vec<Option<f64>> = s
                    .valid()
                    .iter()
                    .map(|r| r.figures.get(i).copied().flatten())
                    .collect();
                spread(&values)
            };
            let (b, n) = (side(&before), side(&next));
            FigureReport {
                id: f.id.to_owned(),
                label: f.label.to_owned(),
                unit: f.unit.to_owned(),
                before: b,
                next: n,
                moved: match (differenced, b, n) {
                    (true, Some(b), Some(n)) => direction(b, n),
                    _ => None,
                },
            }
        })
        .collect();

    Report {
        statements: caveats.iter().map(Caveat::statement).collect(),
        before,
        next,
        differenced,
        caveats,
        figures,
    }
}

/// How a side's world is named in a statement: its one digest, or what it is
/// when there is not exactly one.
fn one_of(digests: &[String]) -> Option<String> {
    match digests {
        [only] => Some(only.clone()),
        [] => None,
        many => Some(format!("{} different sets of tiles", many.len())),
    }
}

/// The two runs a link names, as a pair under one flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub before: RunKey,
    pub next: RunKey,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(valid: bool, gpu: &str, read: &str) -> serde_json::Value {
        json!({
            "validity": { "valid": valid, "reasons": if valid { vec![] } else { vec!["frames_lost"] }, "unevaluated": [] },
            "host": { "gpu": gpu, "driver": "a driver 550" },
            "read": { "digest": read, "tiles": 412, "without_identity": 0 },
        })
    }

    fn summary(holes: f64) -> serde_json::Value {
        json!({
            "holes": { "screen_seconds": holes, "share": 0.01 },
            "download_delay": { "p95_s": 1.0 },
            "flicker": { "per_minute": 2.0 },
            "texture_change": { "per_minute": 3.0 },
            "vertex_change": { "per_minute": 4.0 },
        })
    }

    /// Three valid runs a side, one GPU class, one world read: a figure whose
    /// ranges do not overlap has moved.
    fn side(version: &str, holes: [f64; 3], read: &str) -> Side {
        Side {
            version: version.to_owned(),
            runs: holes
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    RunFigures::read(
                        &format!("20270101T12000{i}Z-r{}-aaaaaa", i + 1),
                        &manifest(true, "an L4", read),
                        Some(&summary(*h)),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn a_figure_is_read_from_the_summary_where_the_contract_puts_it() {
        let s = summary(0.5);
        assert_eq!(Figure::by_id("holes").and_then(|f| f.read(&s)), Some(0.5));
        assert_eq!(
            Figure::by_id("download_delay").and_then(|f| f.read(&s)),
            Some(1.0)
        );
        assert_eq!(Figure::by_id("frame_time"), None);
        // A figure the checker did not write is absent, never zero.
        assert_eq!(FIGURES[0].read(&json!({})), None);
        assert_eq!(FIGURES[0].read(&json!({ "holes": {} })), None);
    }

    #[test]
    fn the_median_and_the_spread_are_over_what_was_measured() {
        let s = spread(&[Some(3.0), None, Some(1.0), Some(2.0)]).expect("a spread");
        assert_eq!(
            s,
            Spread {
                median: 2.0,
                min: 1.0,
                max: 3.0,
                runs: 3
            }
        );
        // An even count takes the mean of the two middle values.
        let even = spread(&[Some(1.0), Some(4.0)]).expect("a spread");
        assert_eq!(even.median, 2.5);
        assert_eq!(spread(&[None, None]), None);
    }

    /// §6: two versions differ on a figure only when their ranges do not
    /// overlap. Ranges that touch overlap.
    #[test]
    fn two_versions_differ_only_when_their_ranges_do_not_overlap() {
        let low = Spread {
            median: 1.0,
            min: 0.5,
            max: 1.5,
            runs: 3,
        };
        let high = Spread {
            median: 4.0,
            min: 3.0,
            max: 5.0,
            runs: 3,
        };
        assert_eq!(direction(low, high), Some(Direction::Higher));
        assert_eq!(direction(high, low), Some(Direction::Lower));
        let touching = Spread {
            min: 1.5,
            max: 3.0,
            median: 2.0,
            runs: 3,
        };
        assert_eq!(
            direction(low, touching),
            None,
            "ranges that touch overlap: nothing has been shown to move"
        );
        let overlapping = Spread {
            min: 1.0,
            max: 2.0,
            median: 1.4,
            runs: 3,
        };
        assert_eq!(direction(low, overlapping), None);
    }

    #[test]
    fn three_valid_runs_a_side_on_one_class_and_one_world_are_differenced() {
        let r = report(
            side("v0.22.0-aaaaaaaaaaaa", [1.0, 1.1, 1.2], "aa11bb22"),
            side("v0.23.0-bbbbbbbbbbbb", [3.0, 3.1, 3.2], "aa11bb22"),
        );
        assert!(r.differenced, "{:?}", r.caveats);
        assert!(r.caveats.is_empty());
        let holes = r.figures.first().expect("the first figure");
        assert_eq!(holes.id, "holes");
        assert_eq!(holes.moved, Some(Direction::Higher));
        assert_eq!(holes.next.expect("a spread").median, 3.1);
        // A figure whose two sides are identical has not moved.
        let delay = r.figures.get(1).expect("the second figure");
        assert_eq!(delay.moved, None);
    }

    /// The owner's question, answered the way §6 insists: one run against one
    /// run says nothing, and the answer says so rather than drawing an arrow.
    #[test]
    fn one_run_against_one_run_is_shown_side_by_side_and_not_differenced() {
        let thin = |version: &str, holes: f64| Side {
            version: version.to_owned(),
            runs: vec![RunFigures::read(
                "20270101T120000Z-r1-aaaaaa",
                &manifest(true, "an L4", "aa11bb22"),
                Some(&summary(holes)),
            )],
        };
        let r = report(thin("v0.22.0-a", 1.0), thin("v0.23.0-b", 9.0));
        assert!(!r.differenced);
        assert_eq!(
            r.caveats,
            [Caveat::TooFewRuns {
                before: 1,
                next: 1,
                needed: 3
            }]
        );
        assert!(r.figures.iter().all(|f| f.moved.is_none()));
        // The figures are still there to look at; only the verdict is withheld.
        assert_eq!(
            r.figures.first().and_then(|f| f.before).map(|s| s.median),
            Some(1.0)
        );
        let said = r.statements.first().expect("a statement");
        assert!(said.contains("3 valid runs each"), "{said}");
    }

    /// §3.1 and §6: a figure that moved while the tiles moved is not the
    /// engine's doing. The two runs are shown side by side under that, never
    /// differenced — and the statement names both worlds.
    #[test]
    fn two_runs_that_read_different_tiles_are_shown_side_by_side() {
        let r = report(
            side("v0.22.0-aaaaaaaaaaaa", [1.0, 1.1, 1.2], "aa11bb22"),
            side("v0.23.0-bbbbbbbbbbbb", [3.0, 3.1, 3.2], "cc33dd44"),
        );
        assert!(!r.differenced);
        assert_eq!(
            r.caveats,
            [Caveat::ReadsDiffer {
                before: Some("aa11bb22".to_owned()),
                next: Some("cc33dd44".to_owned())
            }]
        );
        let said = r.statements.first().expect("a statement");
        assert!(
            said.contains("aa11bb22") && said.contains("cc33dd44"),
            "{said}"
        );
        assert!(said.contains("not the engine's doing"), "{said}");
        assert!(r.figures.iter().all(|f| f.moved.is_none()));
    }

    /// Two GPU classes: the figures are shown, the difference is not taken.
    #[test]
    fn two_gpu_classes_are_shown_and_not_differenced() {
        let mut next = side("v0.23.0-bbbbbbbbbbbb", [3.0, 3.1, 3.2], "aa11bb22");
        if let Some(first) = next.runs.first_mut() {
            first.gpu_class = "another adapter | a driver 560".to_owned();
        }
        let r = report(
            side("v0.22.0-aaaaaaaaaaaa", [1.0, 1.1, 1.2], "aa11bb22"),
            next,
        );
        assert!(!r.differenced);
        assert!(matches!(
            r.caveats.first(),
            Some(Caveat::GpuClasses { classes }) if classes.len() == 2
        ));
        let said = r.statements.first().expect("a statement");
        assert!(
            said.contains("mixes the hardware with the engine"),
            "{said}"
        );
    }

    /// An invalid run is listed with its reasons, never dropped (§4), and it
    /// is not counted in a figure.
    #[test]
    fn an_invalid_run_is_listed_and_not_counted() {
        let mut before = side("v0.22.0-aaaaaaaaaaaa", [1.0, 1.1, 99.0], "aa11bb22");
        if let Some(last) = before.runs.last_mut() {
            last.valid = false;
            last.reasons = vec!["readback_full".to_owned()];
        }
        assert_eq!(before.runs.len(), 3, "the run is still listed");
        assert_eq!(before.valid().len(), 2);
        let r = report(before, side("v0.23.0-b", [3.0, 3.1, 3.2], "aa11bb22"));
        let holes = r.figures.first().expect("the first figure").before;
        assert_eq!(holes.expect("a spread").max, 1.1, "99.0 was not counted");
        assert_eq!(holes.expect("a spread").runs, 2);
        assert!(r
            .before
            .runs
            .iter()
            .any(|run| run.reasons == ["readback_full"]));
    }

    /// A run whose summary the checker never wrote still appears, with no
    /// figures: "not measured" is not "measured as zero".
    #[test]
    fn a_run_without_a_summary_has_no_figures_rather_than_zeroes() {
        let run = RunFigures::read(
            "20270101T120000Z-r1-aaaaaa",
            &manifest(true, "an L4", "aa11bb22"),
            None,
        );
        assert!(run.valid);
        assert_eq!(run.figures, vec![None; FIGURES.len()]);
    }
}
