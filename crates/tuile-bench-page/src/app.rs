// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The page: a flight, two engine versions, and what can honestly be said.

use leptos::prelude::*;
use serde::de::DeserializeOwned;
use tuile_bench_history::compare::{Direction, FigureReport, Spread};
use tuile_bench_history::wire::{
    Comparison, FlightRuns, Flights, Refusal, RunEntry, Strips, API_ROOT,
};

use crate::strips::{range_of, worst, Segments, Strip, COLUMNS};

/// What a route answered.
#[derive(Debug, Clone)]
enum Answer<T> {
    Got(T),
    /// The contract will not serve this pair, and said why (§6).
    Refused(Refusal),
    /// Nothing there yet, or the store could not be read.
    Failed(String),
}

/// One `GET` of the read-only API.
async fn get<T: DeserializeOwned>(url: String) -> Answer<T> {
    let response = match gloo_net::http::Request::get(&url).send().await {
        Ok(response) => response,
        Err(e) => return Answer::Failed(format!("{url} could not be reached: {e}")),
    };
    if response.status() == 409 {
        return match response.json::<Refusal>().await {
            Ok(refusal) => Answer::Refused(refusal),
            Err(e) => Answer::Failed(format!("{url} refused the pair, unreadably: {e}")),
        };
    }
    if !(200..300).contains(&response.status()) {
        let said = response.text().await.unwrap_or_default();
        return Answer::Failed(format!("{url} answered {}: {said}", response.status()));
    }
    match response.json::<T>().await {
        Ok(value) => Answer::Got(value),
        Err(e) => Answer::Failed(format!(
            "{url} answered something this page cannot read: {e}"
        )),
    }
}

/// One parameter of the selection, as the address bar carries it.
fn from_address(name: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    let params = web_sys::UrlSearchParams::new_with_str(&search).ok()?;
    params.get(name).filter(|v| !v.is_empty())
}

/// Put the selection back in the address bar, so a link is a comparison.
fn to_address(parts: &[(&str, Option<String>)]) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(params) = web_sys::UrlSearchParams::new() else {
        return;
    };
    for (name, value) in parts {
        if let Some(value) = value {
            params.set(name, value);
        }
    }
    let query = params.to_string();
    let url = if query.length() == 0 {
        "?".to_owned()
    } else {
        format!("?{query}")
    };
    if let Ok(history) = window.history() {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url));
    }
}

/// The page.
#[component]
pub fn App() -> impl IntoView {
    let flight = RwSignal::new(from_address("f"));
    let before = RwSignal::new(from_address("b"));
    let next = RwSignal::new(from_address("n"));
    let before_run = RwSignal::new(from_address("br"));
    let next_run = RwSignal::new(from_address("nr"));

    Effect::new(move |_| {
        to_address(&[
            ("f", flight.get()),
            ("b", before.get()),
            ("n", next.get()),
            ("br", before_run.get()),
            ("nr", next_run.get()),
        ]);
    });

    let flights = LocalResource::new(move || get::<Flights>(format!("{API_ROOT}/flights")));

    let runs = LocalResource::new(move || {
        let chosen = flight.get();
        async move {
            match chosen {
                Some(path) => Some(get::<FlightRuns>(format!("{API_ROOT}/runs/{path}")).await),
                None => None,
            }
        }
    });

    let comparison = LocalResource::new(move || {
        let (b, n) = (before.get(), next.get());
        async move {
            match (b, n) {
                (Some(b), Some(n)) => {
                    Some(get::<Comparison>(format!("{API_ROOT}/compare?before={b}&next={n}")).await)
                }
                _ => None,
            }
        }
    });

    let strips_for = move |run: RwSignal<Option<String>>| {
        LocalResource::new(move || {
            let chosen = run.get();
            async move {
                match chosen {
                    Some(path) => Some(get::<Strips>(format!("{API_ROOT}/strips/{path}")).await),
                    None => None,
                }
            }
        })
    };
    let strips_before = strips_for(before_run);
    let strips_next = strips_for(next_run);

    let flight_choices = move || match flights.get() {
        None => view! { <p class="waiting">"Reading the store…"</p> }.into_any(),
        Some(Answer::Failed(why)) => view! { <p class="failed">{why}</p> }.into_any(),
        Some(Answer::Refused(r)) => view! { <p class="refused">{r.statement}</p> }.into_any(),
        Some(Answer::Got(list)) if list.flights.is_empty() => view! {
            <p class="waiting">
                "The store holds no finished run yet. A run appears here once its \
                 session is closed and carries its manifest: a run still being \
                 written is passed over, never shown as an empty row."
            </p>
        }
        .into_any(),
        Some(Answer::Got(list)) => {
            let options: Vec<_> = list
                .flights
                .iter()
                .map(|f| {
                    let path = f.path.clone();
                    let label = format!(
                        "{} — {} — {}",
                        f.scenario,
                        f.relief_name,
                        &f.digest[..f.digest.len().min(8)]
                    );
                    view! { <option value=path>{label}</option> }
                })
                .collect();
            view! {
                <select
                    aria-label="The flight"
                    on:change=move |event| {
                        let value = event_target_value(&event);
                        flight.set(if value.is_empty() { None } else { Some(value) });
                        before.set(None);
                        next.set(None);
                        before_run.set(None);
                        next_run.set(None);
                    }
                    prop:value=move || flight.get().unwrap_or_default()
                >
                    <option value="">"Choose a flight…"</option>
                    {options}
                </select>
            }
            .into_any()
        }
    };

    let version_choices = move || match runs.get().flatten() {
        None => ().into_any(),
        Some(Answer::Failed(why)) => view! { <p class="failed">{why}</p> }.into_any(),
        Some(Answer::Refused(r)) => view! { <p class="refused">{r.statement}</p> }.into_any(),
        Some(Answer::Got(found)) => {
            if found.versions.is_empty() {
                return view! {
                    <p class="waiting">"No finished run of this flight."</p>
                }
                .into_any();
            }
            let picker = |side: RwSignal<Option<String>>,
                          run: RwSignal<Option<String>>,
                          label: &'static str,
                          found: &FlightRuns| {
                let options: Vec<_> = found
                    .versions
                    .iter()
                    .map(|v| {
                        let valid = v.runs.iter().filter(|r| r.valid).count();
                        view! {
                            <option value=v.path.clone()>
                                {format!("{} ({valid} valid of {})", v.version, v.runs.len())}
                            </option>
                        }
                    })
                    .collect();
                view! {
                    <label>
                        {label}
                        <select
                            on:change=move |event| {
                                let value = event_target_value(&event);
                                side.set(if value.is_empty() { None } else { Some(value) });
                                run.set(None);
                            }
                            prop:value=move || side.get().unwrap_or_default()
                        >
                            <option value="">"Choose a version…"</option>
                            {options}
                        </select>
                    </label>
                }
            };
            view! {
                <div class="versions">
                    {picker(before, before_run, "Before", &found)}
                    {picker(next, next_run, "New", &found)}
                </div>
                <RunTables found=found before=before next=next before_run=before_run next_run=next_run />
            }
            .into_any()
        }
    };

    let figures = move || match comparison.get().flatten() {
        None => ().into_any(),
        Some(Answer::Failed(why)) => view! { <p class="failed">{why}</p> }.into_any(),
        // The refusal of §6, as the server wrote it. The page softens nothing.
        Some(Answer::Refused(r)) => view! {
            <div class="refused">
                <strong>"These two are not one comparison."</strong>
                <p>{r.statement}</p>
            </div>
        }
        .into_any(),
        Some(Answer::Got(comparison)) => {
            let report = comparison.report;
            let statements: Vec<_> = report
                .statements
                .iter()
                .map(|s| view! { <li>{s.clone()}</li> })
                .collect();
            let rows: Vec<_> = report.figures.iter().map(figure_row).collect();
            let differenced = report.differenced;
            view! {
                <table class="figures">
                    <thead>
                        <tr>
                            <th>"Figure"</th>
                            <th>"Before"</th>
                            <th>"New"</th>
                            <th>{if differenced { "Moved" } else { "—" }}</th>
                        </tr>
                    </thead>
                    <tbody>{rows}</tbody>
                </table>
                {(!differenced)
                    .then(|| {
                        view! {
                            <div class="side-by-side">
                                <strong>
                                    "Shown side by side, not differenced:"
                                </strong>
                                <ul>{statements}</ul>
                            </div>
                        }
                    })}
            }
            .into_any()
        }
    };

    let both_strips = move || {
        let read = |held: Option<Answer<Strips>>| match held {
            Some(Answer::Got(s)) => Some(s),
            _ => None,
        };
        let a = read(strips_before.get().flatten());
        let b = read(strips_next.get().flatten());
        if a.is_none() && b.is_none() {
            return view! {
                <p class="waiting">
                    "Choose a run on each side to see where the two diverge."
                </p>
            }
            .into_any();
        }
        let range = tuile_bench_history::align::shared_range(
            a.as_ref().and_then(range_of),
            b.as_ref().and_then(range_of),
        )
        .unwrap_or((0.0, 1.0));
        // Both sides on one scale per detector, so a taller bar is a worse
        // frame and not a different axis.
        let scales: Vec<f64> = tuile_bench_history::compare::FIGURES
            .iter()
            .map(|f| {
                let w = |s: &Option<Strips>| s.as_ref().map(|s| worst(s, f.id)).unwrap_or(0.0);
                w(&a).max(w(&b))
            })
            .collect();
        view! {
            <p class="note">
                {format!(
                    "Each strip is {COLUMNS} columns over the tape instants the two runs share, \
                     and a column is the worst frame in it — never the mean. Hover a column for \
                     the frame it names.",
                )}
            </p>
            <StripStack title="Before" run=a range=range scales=scales.clone() />
            <StripStack title="New" run=b range=range scales=scales />
        }
        .into_any()
    };

    view! {
        <header>
            <h1>"Flight bench — history"</h1>
            <p class="lede">
                "Did this change make it slower, and where? Figures from the runs in the \
                 store: nothing here is computed, every number is one a run wrote."
            </p>
        </header>
        <section class="choose">{flight_choices}{version_choices}</section>
        <section class="compare">{figures}</section>
        <section class="where">{both_strips}</section>
        <footer>
            <p>
                "A figure is the median of a version's valid repetitions, with its spread. \
                 Two versions differ on a figure only when their ranges do not overlap. \
                 An invalid run is listed with its reasons and never counted."
            </p>
        </footer>
    }
}

/// One figure, both sides, and the verdict.
fn figure_row(figure: &FigureReport) -> impl IntoView {
    let show = |spread: Option<Spread>| match spread {
        None => "not measured".to_owned(),
        Some(s) if s.runs == 1 => format!("{:.3} ({} run)", s.median, s.runs),
        Some(s) => format!(
            "{:.3}  ({:.3}–{:.3}, {} runs)",
            s.median, s.min, s.max, s.runs
        ),
    };
    let (verdict, class) = match figure.moved {
        Some(Direction::Higher) => ("worse", "worse"),
        Some(Direction::Lower) => ("better", "better"),
        None => ("", "same"),
    };
    view! {
        <tr>
            <th scope="row">
                {figure.label.clone()} <span class="unit">{figure.unit.clone()}</span>
            </th>
            <td>{show(figure.before)}</td>
            <td>{show(figure.next)}</td>
            <td class=class>{verdict}</td>
        </tr>
    }
}

/// One run's strips, under its name.
#[component]
fn StripStack(
    title: &'static str,
    run: Option<Strips>,
    range: (f64, f64),
    scales: Vec<f64>,
) -> impl IntoView {
    let Some(run) = run else {
        return ().into_any();
    };
    let notes: Vec<_> = run
        .notes
        .iter()
        .map(|n| view! { <li>{n.clone()}</li> })
        .collect();
    let invalid = false;
    let rows: Vec<_> = tuile_bench_history::compare::FIGURES
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            let rows = run.detector(f.id)?.clone();
            let scale = scales.get(i).copied().unwrap_or(0.0);
            Some(view! {
                <Strip
                    label=f.label.to_owned()
                    rows=rows
                    tape_s=run.tape_s.clone()
                    frame=run.frame.clone()
                    range=range
                    scale=scale
                    invalid=invalid
                />
            })
        })
        .collect();
    let segments = run.segments.clone();
    view! {
        <div class="stack">
            <h3>
                {title} " — " <code>{run.path.clone()}</code> " — "
                {format!("{} drawn frames", run.frames())}
            </h3>
            {(!segments.is_empty())
                .then(|| view! { <Segments segments=segments range=range /> })}
            {rows}
            {(!notes.is_empty())
                .then(|| view! { <ul class="notes">{notes}</ul> })}
        </div>
    }
    .into_any()
}

/// The runs of the two chosen versions, each with what the bench said of it.
#[component]
fn RunTables(
    found: FlightRuns,
    before: RwSignal<Option<String>>,
    next: RwSignal<Option<String>>,
    before_run: RwSignal<Option<String>>,
    next_run: RwSignal<Option<String>>,
) -> impl IntoView {
    let table = move |side: RwSignal<Option<String>>,
                      run: RwSignal<Option<String>>,
                      title: &'static str,
                      found: FlightRuns| {
        move || {
            let Some(chosen) = side.get() else {
                return ().into_any();
            };
            let Some(version) = found.versions.iter().find(|v| v.path == chosen) else {
                return ().into_any();
            };
            let rows: Vec<_> = version
                .runs
                .iter()
                .map(|entry| run_row(entry, run))
                .collect();
            view! {
                <div class="runs">
                    <h3>{title} " — " {version.version.clone()}</h3>
                    <table>
                        <thead>
                            <tr>
                                <th>"Run"</th>
                                <th>"Verdict"</th>
                                <th>"GPU class"</th>
                                <th>"Tiles read"</th>
                                <th></th>
                            </tr>
                        </thead>
                        <tbody>{rows}</tbody>
                    </table>
                </div>
            }
            .into_any()
        }
    };
    let a = table(before, before_run, "Before", found.clone());
    let b = table(next, next_run, "New", found);
    view! { <div class="run-tables">{a}{b}</div> }
}

/// One run, with the bench's own verdict on it.
fn run_row(entry: &RunEntry, chosen: RwSignal<Option<String>>) -> impl IntoView {
    let path = entry.path.clone();
    let verdict = if entry.valid {
        "valid".to_owned()
    } else if entry.reasons.is_empty() && !entry.unevaluated.is_empty() {
        format!("not judged: {}", entry.unevaluated.join(", "))
    } else {
        format!("invalid: {}", entry.reasons.join(", "))
    };
    let class = if entry.valid { "valid" } else { "invalid" };
    let read = entry
        .read_digest
        .clone()
        .unwrap_or_else(|| "not recorded".to_owned());
    let checked = entry.checked;
    let label = if checked { "Strips" } else { "No strips" };
    view! {
        <tr class=class>
            <td><code>{entry.run.clone()}</code></td>
            <td>{verdict}</td>
            <td>{entry.gpu_class.clone()}</td>
            <td><code>{read}</code></td>
            <td>
                <button
                    disabled=!checked
                    title=if checked {
                        "Show this run's per-frame rows"
                    } else {
                        "The checker has not read this run: it carries no /anomalies, so it has no strips"
                    }
                    on:click=move |_| chosen.set(Some(path.clone()))
                >
                    {label}
                </button>
            </td>
        </tr>
    }
}
