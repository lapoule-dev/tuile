// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The strips: a detector's per-frame rows drawn over the tape axis.
//!
//! The reduction to columns is `tuile_bench_history::align::columns`, which
//! takes the **worst** frame in each column and is tested on the server side
//! where tests can run. Everything here is the drawing of it.

use leptos::prelude::*;
use tuile_bench_history::align::{self, Column};
use tuile_bench_history::wire::{DetectorRows, Segment, Strips};

/// How many columns a strip is drawn in. Wide enough that a column is a few
/// frames of a short run and a fraction of a second of a long one, and few
/// enough that five strips are a few thousand rectangles and not a hundred
/// thousand.
pub const COLUMNS: usize = 480;

/// The colour of one column: a square-root ramp over the larger of the two
/// runs' worst values, with a floor so a small value stays visible.
///
/// Square root rather than linear because the eye reads area, and a hole of a
/// hundredth of the screen is not a hundredth as interesting as a hole of the
/// whole of it.
fn shade(worst: f64, scale: f64) -> String {
    if worst <= 0.0 {
        return "var(--clean)".to_owned();
    }
    let share = if scale > 0.0 {
        (worst / scale).clamp(0.0, 1.0)
    } else {
        1.0
    };
    // A floor of 0.18: one bad frame never draws as nothing.
    let strength = 0.18 + 0.82 * share.sqrt();
    format!(
        "color-mix(in oklab, var(--flagged) {}%, var(--clean))",
        (strength * 100.0).round()
    )
}

/// One detector's strip.
#[component]
pub fn Strip(
    /// Its name, as a reader is shown it.
    label: String,
    rows: DetectorRows,
    tape_s: Vec<f64>,
    frame: Vec<u32>,
    range: (f64, f64),
    /// The larger of the two runs' worst values for this detector, so both
    /// sides are drawn on one scale and a difference is a difference.
    scale: f64,
    /// Whether the bench declared this run invalid: its strips are hatched,
    /// because the numbers in them were not counted.
    invalid: bool,
    /// Called with the worst frame of a column when one is clicked, so the
    /// picture can move to it. A column that flagged nothing has no frame to
    /// go to and does not call.
    #[prop(default = None)]
    pick: Option<Callback<u32>>,
) -> impl IntoView {
    let columns = align::columns(
        &tape_s,
        &frame,
        &rows.fraction,
        &rows.magnitude,
        &rows.events,
        range,
        COLUMNS,
    );
    let width = range.1 - range.0;
    let cells: Vec<_> = columns
        .iter()
        .enumerate()
        .map(|(i, c): (usize, &Column)| {
            let x = if width > 0.0 {
                (c.start_s - range.0) / width * 100.0
            } else {
                0.0
            };
            let w = 100.0 / COLUMNS as f64;
            let title = match c.worst_frame {
                Some(f) => format!(
                    "{:.3} s — frame {f}: {:.1}% of the screen, {} region(s){}",
                    c.start_s,
                    c.worst * 100.0,
                    c.events,
                    c.magnitude
                        .map(|m| format!(", worst {m}"))
                        .unwrap_or_default()
                ),
                None => format!("{:.3} s — nothing flagged", c.start_s),
            };
            let at = c.worst_frame;
            let clickable = pick.is_some() && at.is_some();
            view! {
                <span
                    class=if clickable { "cell pickable" } else { "cell" }
                    style=format!(
                        "left:{x:.4}%;width:{w:.4}%;background:{}",
                        shade(c.worst, scale),
                    )
                    title=title
                    data-column=i.to_string()
                    on:click=move |_| {
                        if let (Some(pick), Some(at)) = (pick, at) {
                            pick.run(at);
                        }
                    }
                ></span>
            }
        })
        .collect();
    view! {
        <div class="strip-row">
            <div class="strip-label">{label}</div>
            <div class=move || if invalid { "strip invalid" } else { "strip" }>{cells}</div>
        </div>
    }
}

/// The scenario's segments, named above the strips.
#[component]
pub fn Segments(segments: Vec<Segment>, range: (f64, f64)) -> impl IntoView {
    let width = range.1 - range.0;
    let marks: Vec<_> = segments
        .iter()
        .map(|s| {
            let (x, w) = if width > 0.0 {
                (
                    (s.start_s - range.0) / width * 100.0,
                    (s.end_s - s.start_s) / width * 100.0,
                )
            } else {
                (0.0, 100.0)
            };
            let kind = s.kind.clone();
            view! {
                <span
                    class="segment"
                    style=format!("left:{x:.4}%;width:{w:.4}%")
                    title=format!("{} — {:.2} s to {:.2} s", s.kind, s.start_s, s.end_s)
                >
                    {kind}
                </span>
            }
        })
        .collect();
    view! {
        <div class="strip-row">
            <div class="strip-label">"Segment"</div>
            <div class="strip segments">{marks}</div>
        </div>
    }
}

/// The worst value a detector reached anywhere in a run: the scale both sides
/// of a comparison are drawn on.
#[must_use]
pub fn worst(strips: &Strips, detector: &str) -> f64 {
    strips
        .detector(detector)
        .map(|d| d.fraction.iter().copied().fold(0.0_f64, f64::max))
        .unwrap_or(0.0)
}

/// The tape range a run covers, from its own frames.
#[must_use]
pub fn range_of(strips: &Strips) -> Option<(f64, f64)> {
    if strips.frame_s.len() == strips.tape_s.len() {
        align::tape_range(&strips.tape_s, &strips.frame_s)
    } else {
        let last = strips.tape_s.last().copied()?;
        Some((strips.tape_s.first().copied()?, last))
    }
}
