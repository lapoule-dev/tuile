// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The landing list: the latest runs, newest first, across every flight.
//!
//! A reader arrives here having broken something, or hoping they have not.
//! Either way they do not yet know which flight to look in, so the list asks
//! them to pick nothing: it shows what ran, when, whether the bench accepted
//! it, and the figure the bench exists to find.
//!
//! # What a row says, and what it refuses to say
//!
//! - **A figure the run did not measure is not zero.** It reads "not
//!   measured", and its bar is not drawn. A missing measurement drawn as a
//!   clean bar is the same lie as a strip drawn flat for a run the checker
//!   never read.
//! - **Invalid is never the whole of the mark.** The reason is the value:
//!   `corridor_incomplete` tells a reader what to go and fix, and "invalid"
//!   tells them to go and look it up.
//! - **A check that could not run is its own state**, kept apart from one that
//!   ran and failed. "Not judged" and "judged and refused" send a reader to
//!   different places.

use leptos::prelude::*;
use tuile_bench_history::wire::{LatestRun, LatestRuns};

use tuile_bench_history::words;

/// The headline figure: holes, in screen-seconds. First of [`FIGURES`] because
/// it is what the bench exists to find (`docs/23-flight-bench.md` §3.7).
const HEADLINE: usize = 0;

/// What the bench said about a run, in the words a reader can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub word: &'static str,
    pub detail: String,
    pub class: &'static str,
}

/// Read a run's verdict from what it says about itself.
///
/// Four states, not two. The difference between a check that failed and one
/// that could not be evaluated is the difference between "this is wrong" and
/// "nobody knows", and flattening them into "invalid" throws away the half of
/// the answer that says what to do next.
#[must_use]
pub fn verdict(run: &LatestRun) -> Verdict {
    match (
        run.valid,
        run.reasons.is_empty(),
        run.unevaluated.is_empty(),
    ) {
        (true, _, true) => Verdict {
            word: "counted",
            detail: String::new(),
            class: "valid",
        },
        // Accepted, but something went unmeasured: a figure from it is real,
        // and a figure it does not carry is not a zero.
        (true, _, false) => Verdict {
            word: "counted",
            detail: format!(
                "one check could not run: {}",
                tuile_bench_history::words::reasons(&run.unevaluated)
            ),
            class: "partial",
        },
        (false, true, false) => Verdict {
            word: "not judged",
            detail: tuile_bench_history::words::reasons(&run.unevaluated),
            class: "unjudged",
        },
        (false, true, true) => Verdict {
            word: "not counted",
            detail: "the run does not say why".to_owned(),
            class: "invalid",
        },
        // Refused, and something was never judged at all. Both are said:
        // the reason is what to fix, and the unevaluated check is what nobody
        // knows — dropping it would let a reader think the rest was measured.
        (false, false, false) => Verdict {
            word: "not counted",
            detail: format!(
                "{}; and one check could not run: {}",
                tuile_bench_history::words::reasons(&run.reasons),
                tuile_bench_history::words::reasons(&run.unevaluated)
            ),
            class: "invalid",
        },
        (false, false, true) => Verdict {
            word: "not counted",
            detail: tuile_bench_history::words::reasons(&run.reasons),
            class: "invalid",
        },
    }
}

/// The largest headline figure on a page, for the rows' shared scale.
///
/// Shared so that a longer bar is a worse run and not a different axis — the
/// same rule the strips follow. A page where nothing measured holes has no
/// scale, and draws no bars at all rather than drawing them all full.
#[must_use]
pub fn headline_scale(runs: &[LatestRun]) -> Option<f64> {
    runs.iter()
        .filter_map(|r| r.figures.get(HEADLINE).copied().flatten())
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(None, |worst: Option<f64>, v| {
            Some(worst.map_or(v, |w| w.max(v)))
        })
}

/// One row of the list.
#[component]
pub fn Row(run: LatestRun, scale: Option<f64>, open: Callback<LatestRun>) -> impl IntoView {
    let verdict = verdict(&run);
    let headline = run.figures.get(HEADLINE).copied().flatten();
    // What the figure says, in a sentence. Not a term and a float.
    let ran = run.measured.get(HEADLINE).copied().unwrap_or(false);
    let said = words::figure(HEADLINE, headline, ran);

    // The bar is of the headline figure against the worst on the page. It is
    // not a strip: a strip is the run's frames and costs a read of its chunks,
    // and twenty of those would make this list cost what twenty run views
    // cost. The frames are one click away, where they are worth their read.
    let bar = match (headline, scale) {
        (Some(value), Some(scale)) if scale > 0.0 => {
            let share = (value / scale).clamp(0.0, 1.0) * 100.0;
            view! {
                <div class="bar">
                    <span style=format!("width:{share:.2}%")></span>
                </div>
            }
            .into_any()
        }
        // Measured as nothing, or nothing measured: no bar either way, and
        // the words say which. A bar of zero reads as a clean run, and one of
        // these two is not a clean run at all.
        _ => ().into_any(),
    };

    let opens = run.clone();
    let detail = verdict.detail.clone();
    let frames = run
        .frames
        .map_or_else(String::new, |n| format!("{n} frames"));
    let title = words::title(&run);
    let unmeasured = !ran;

    view! {
        <li class=format!("row {}", verdict.class)>
            <button class="open" on:click=move |_| open.run(opens.clone())>
                <span class="what">
                    <strong>{title}</strong>
                </span>
                <span class=format!("verdict {}", verdict.class)>
                    <strong>{verdict.word}</strong>
                    {(!detail.is_empty()).then(|| view! { <em>{detail}</em> })}
                </span>
                <span class=if unmeasured { "headline unmeasured" } else { "headline" }>
                    <span class="said">{said}</span>
                    {bar}
                </span>
                <span class="frames">{frames}</span>
            </button>
        </li>
    }
}

/// The list, with its own scrolling area and its pager.
#[component]
pub fn List(
    page: LatestRuns,
    open: Callback<LatestRun>,
    older: Callback<String>,
    back: Callback<()>,
    depth: usize,
) -> impl IntoView {
    let scale = headline_scale(&page.runs);
    let count = page.runs.len();
    let rows: Vec<_> = page
        .runs
        .iter()
        .map(|run| view! { <Row run=run.clone() scale=scale open=open /> })
        .collect();
    let next = page.next.clone();
    // A pager for one page of runs is as wrong as a list that never ends: the
    // controls appear when there is somewhere to go, and not before.
    let has_pager = next.is_some() || depth > 0;

    view! {
        <div class="list">
            <div class="list-head">
                <span>{format!("{count} run{}", if count == 1 { "" } else { "s" })}</span>
                <span class="hint">"Newest first. Open a run for its frames."</span>
            </div>
            <ol class="rows">{rows}</ol>
            {has_pager
                .then(|| {
                    let next_for_click = next.clone();
                    view! {
                        <div class="pager">
                            <button
                                disabled=depth == 0
                                on:click=move |_| back.run(())
                            >
                                "Newer"
                            </button>
                            <span>{format!("Page {}", depth + 1)}</span>
                            <button
                                disabled=next_for_click.is_none()
                                on:click=move |_| {
                                    if let Some(after) = next_for_click.clone() {
                                        older.run(after);
                                    }
                                }
                            >
                                "Older"
                            </button>
                        </div>
                    }
                })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(valid: bool, reasons: &[&str], unevaluated: &[&str], holes: Option<f64>) -> LatestRun {
        LatestRun {
            run: "20270101T120000Z-r1-aaaaaa".to_owned(),
            path: "viewer/ground/s/d/v/r".to_owned(),
            started: Some("2027-01-01 12:00:00Z".to_owned()),
            flight: tuile_bench_history::wire::FlightEntry {
                half: "viewer".to_owned(),
                relief: "ground".to_owned(),
                relief_name: "World terrain".to_owned(),
                scenario: "s".to_owned(),
                digest: "d".to_owned(),
                path: "viewer/ground/s/d".to_owned(),
            },
            version: "v0.22.0-a".to_owned(),
            valid,
            reasons: reasons.iter().map(|s| (*s).to_owned()).collect(),
            unevaluated: unevaluated.iter().map(|s| (*s).to_owned()).collect(),
            checked: true,
            gpu_class: "an L4 | a driver".to_owned(),
            read_digest: None,
            figures: vec![holes, None, None, None, None],
            frames: Some(161),
        }
    }

    /// A check that could not run is not the same state as one that ran and
    /// refused the run, and the row keeps them apart. This is the real run the
    /// store holds: refused for `corridor_incomplete`, with
    /// `capture_slowed_render` never evaluated at all.
    #[test]
    fn a_check_that_could_not_run_is_not_a_check_that_failed() {
        let refused = verdict(&run(false, &["corridor_incomplete"], &[], None));
        assert_eq!(refused.word, "not counted");
        assert_eq!(refused.detail, "the ground it needed was not all there");

        // The run the store actually holds: refused for one reason, with
        // another check that could not run at all. The row says both.
        let both = verdict(&run(
            false,
            &["corridor_incomplete"],
            &["capture_slowed_render"],
            None,
        ));
        assert!(both.detail.contains("not all there"), "{both:?}");
        assert!(both.detail.contains("slowed the drawing"), "{both:?}");

        let unjudged = verdict(&run(false, &[], &["capture_slowed_render"], None));
        assert_eq!(unjudged.word, "not judged");
        assert_eq!(
            unjudged.detail,
            "recording may have slowed the drawing itself"
        );
        assert_ne!(unjudged.class, refused.class);
    }

    /// A run the bench accepted while something went unmeasured is accepted,
    /// and says what went unmeasured: a figure it does carry is real.
    #[test]
    fn a_valid_run_with_an_unevaluated_check_says_both() {
        let v = verdict(&run(true, &[], &["capture_slowed_render"], Some(1.0)));
        assert_eq!(v.word, "counted");
        assert!(v.detail.contains("slowed the drawing"), "{v:?}");
        assert_eq!(v.class, "partial");
    }

    /// The bar's scale is the worst figure on the page, and a page where
    /// nothing measured the headline has no scale — so no row draws a bar,
    /// rather than every row drawing a full one.
    #[test]
    fn a_page_that_measured_nothing_has_no_scale() {
        assert_eq!(headline_scale(&[]), None);
        assert_eq!(headline_scale(&[run(true, &[], &[], None)]), None);
        assert_eq!(headline_scale(&[run(true, &[], &[], Some(0.0))]), None);
        assert_eq!(
            headline_scale(&[
                run(true, &[], &[], Some(1.5)),
                run(true, &[], &[], None),
                run(true, &[], &[], Some(4.0)),
            ]),
            Some(4.0)
        );
    }
}
