// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The page.
//!
//! Three views over one address bar:
//!
//! - **home**, the bare URL: the latest runs across every flight, newest
//!   first, paginated by the API. Nothing to pick first.
//! - **a run** (`?r=…`): that run's frames.
//! - **a comparison** (`?f=…&b=…&n=…`): two engine versions of one flight.
//!
//! The title is the way home, and home is the bare URL rather than a state the
//! page remembers — so the browser's back button and the title agree instead
//! of fighting, and a reader who lands deep from a shared link and clicks the
//! title ends on the list with the query cleared.

use leptos::prelude::*;
use serde::de::DeserializeOwned;
use tuile_bench_history::compare::{Direction, FigureReport, Spread};
use tuile_bench_history::wire::{
    Comparison, FlightRuns, Flights, Refusal, RunEntry, Strips, API_ROOT,
};

use tuile_bench_history::wire::LatestRuns;

use crate::home::List;
use crate::strips::{range_of, worst, Segments, Strip, COLUMNS};

/// The site's name: its heading, its document title, and what it calls itself
/// anywhere else.
pub const NAME: &str = "Tuile runs";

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

/// Clear the address bar: back to the list, with nothing selected.
fn go_home() {
    let Some(window) = web_sys::window() else {
        return;
    };
    if let Ok(history) = window.history() {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some("?"));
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
    // The run opened from the list. Its own parameter, so a link to a run is a
    // link to that run and not to a comparison that happens to contain it.
    let opened = RwSignal::new(from_address("r"));
    // The row the run was opened from, when it was opened from the list: it
    // already carries the run's name, its verdict and how many frames it drew,
    // so the run view can say "reading 161 frames" instead of spinning, and
    // can be titled by what it is rather than by where it is stored. A run
    // reached by a link has no row, and then the view says less rather than
    // inventing more.
    let opened_row: RwSignal<Option<tuile_bench_history::wire::LatestRun>> = RwSignal::new(None);
    // Which frame the picture is showing. Clicking a flagged column sets it,
    // which is the whole point: the reader sees what the screen looked like
    // at the moment the detector complained, not a number about it.
    let shown_frame: RwSignal<u64> = RwSignal::new(0);
    // Where the list is: the cursors walked through so far. A stack rather
    // than a number, because a page is "older than this run" and walking back
    // means putting a cursor down, not subtracting one.
    let cursors: RwSignal<Vec<String>> = RwSignal::new(Vec::new());

    Effect::new(move |_| {
        to_address(&[
            ("r", opened.get()),
            ("f", flight.get()),
            ("b", before.get()),
            ("n", next.get()),
            ("br", before_run.get()),
            ("nr", next_run.get()),
        ]);
    });

    // The landing list. Asked for again whenever the cursor moves; never
    // cached here, because the list gains runs and a list held in the page
    // would hide the run somebody is waiting for.
    let list = LocalResource::new(move || {
        let after = cursors.get().last().cloned();
        async move {
            let url = match after {
                Some(after) => format!("{API_ROOT}/latest?after={after}"),
                None => format!("{API_ROOT}/latest"),
            };
            get::<LatestRuns>(url).await
        }
    });

    // Opening a run, and the two ways back out of it.
    let open = Callback::new(move |row: tuile_bench_history::wire::LatestRun| {
        opened.set(Some(row.path.clone()));
        opened_row.set(Some(row));
        shown_frame.set(0);
        flight.set(None);
        before.set(None);
        next.set(None);
        before_run.set(None);
        next_run.set(None);
    });
    let older = Callback::new(move |after: String| {
        cursors.update(|c| c.push(after));
    });
    let newer = Callback::new(move |()| {
        cursors.update(|c| {
            c.pop();
        });
    });

    // The run opened from the list: its own frames, read by the strips route.
    let opened_strips = LocalResource::new(move || {
        let chosen = opened.get();
        async move {
            match chosen {
                Some(path) => Some(get::<Strips>(format!("{API_ROOT}/strips/{path}")).await),
                None => None,
            }
        }
    });

    let home = move || match list.get() {
        None => view! { <p class="waiting">"Reading the store…"</p> }.into_any(),
        Some(Answer::Failed(why)) => view! { <p class="failed">{why}</p> }.into_any(),
        Some(Answer::Refused(r)) => view! { <p class="refused">{r.statement}</p> }.into_any(),
        Some(Answer::Got(page)) if page.runs.is_empty() && cursors.get().is_empty() => view! {
            <p class="waiting">
                "The store holds no finished run yet. A run appears here once its \
                 session is closed and carries its manifest: a run still being \
                 written is passed over, never shown as an empty row."
            </p>
        }
        .into_any(),
        Some(Answer::Got(page)) => {
            let depth = cursors.get().len();
            view! { <List page=page open=open older=older back=newer depth=depth /> }.into_any()
        }
    };

    let opened_view = move || {
        let Some(path) = opened.get() else {
            return ().into_any();
        };
        let row = opened_row.get();
        let at = shown_frame;
        let title = row.as_ref().map_or_else(
            || tuile_bench_history::words::title_of_key(&path),
            tuile_bench_history::words::title,
        );
        // How many frames there are to read, when the row said. A count that
        // moves is better than a spinner; a spinner with no quantity cannot be
        // told apart from a hang.
        let reading = row.as_ref().and_then(|r| r.frames).map_or_else(
            || "Reading this run…".to_owned(),
            |n| format!("Reading {n} frames…"),
        );
        let answer = row.as_ref().map(tuile_bench_history::words::answer);
        let head = view! {
            <div class="run-head">
                <h2>{title}</h2>
                {answer.map(|said| view! { <p class="answer">{said}</p> })}
                <p class="key"><code>{path.clone()}</code></p>
            </div>
        };
        match opened_strips.get().flatten() {
            None => view! {
                <div class="run">{head}<p class="waiting">{reading}</p></div>
            }
            .into_any(),
            // A failure is said, not spun. A message that never resolves is
            // the same thing as a lie about what is happening.
            Some(Answer::Failed(why)) => view! {
                <div class="run">{head}<p class="failed">{why}</p></div>
            }
            .into_any(),
            Some(Answer::Refused(r)) => view! {
                <div class="run">{head}<p class="refused">{r.statement}</p></div>
            }
            .into_any(),
            Some(Answer::Got(run)) => {
                let frames = run.frames();
                let range = range_of(&run).unwrap_or((0.0, 1.0));
                let scales: Vec<f64> = tuile_bench_history::compare::FIGURES
                    .iter()
                    .map(|f| worst(&run, f.id))
                    .collect();
                let said: Vec<_> = row
                    .as_ref()
                    .map(|r| {
                        r.figures
                            .iter()
                            .enumerate()
                            .map(|(i, v)| {
                                let ran = r.measured.get(i).copied().unwrap_or(false);
                                view! { <li>{tuile_bench_history::words::figure(i, *v, ran)}</li> }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let pick = Callback::new(move |frame: u32| at.set(u64::from(frame)));
                view! {
                    <div class="run">
                        {head}
                        {(!said.is_empty()).then(|| view! { <ul class="said">{said}</ul> })}
                        <Frame path=path.clone() at=at frames=frames />
                        <StripStack
                            title=""
                            run=Some(run)
                            range=range
                            scales=scales
                            pick=Some(pick)
                        />
                    </div>
                }
                .into_any()
            }
        }
    };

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

    // Which of the three views is showing. One address, one view: a run is a
    // run, a comparison is a comparison, and the bare URL is the list.
    let showing_run = move || opened.get().is_some();
    let comparing = move || opened.get().is_none() && flight.get().is_some();
    let at_home = move || opened.get().is_none() && flight.get().is_none();

    view! {
        <header>
            <h1>
                <button
                    class="home"
                    title="Back to the latest runs"
                    on:click=move |_| {
                        opened.set(None);
                        flight.set(None);
                        before.set(None);
                        next.set(None);
                        before_run.set(None);
                        next_run.set(None);
                        cursors.set(Vec::new());
                        go_home();
                    }
                >
                    {NAME}
                </button>
            </h1>
            <p class="lede">"The latest runs of the flight bench."</p>
        </header>
        <main>
            {move || at_home().then(home)}
            {move || showing_run().then(opened_view)}
            {move || {
                comparing()
                    .then(|| {
                        view! {
                            <section class="choose">{flight_choices}{version_choices}</section>
                            <section class="compare">{figures}</section>
                            <section class="where">{both_strips}</section>
                        }
                    })
            }}
        </main>
        <footer>
            // The method, for whoever wants to check it, and out of the way of
            // whoever wants to read a number.
            <details>
                <summary>"How these numbers are made"</summary>
                <p>
                    "Each run is flown three times. A figure is the middle of a version's \
                     runs, and the page calls a version slower or faster only when the two \
                     sets of runs do not overlap at all — so a difference here is not the \
                     machine having a bad minute."
                </p>
                <p>
                    "A run the bench did not accept is shown with what went wrong, and its \
                     figures are never counted towards a version. Where a run measured \
                     nothing, the page says so rather than showing a zero."
                </p>
                <p>
                    "The strips are the run's own frames. Each column is the worst frame in \
                     it, never the average: a screen can be wrong for one frame in a \
                     thousand, and an average hides exactly that."
                </p>
            </details>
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
    /// Called with a frame when a column is clicked, so the picture can move
    /// to it.
    #[prop(default = None)]
    pick: Option<Callback<u32>>,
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
                    pick=pick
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

/// The picture a run drew at one frame, with the frame it is showing said
/// plainly beside it.
///
/// The number under the picture is the frame that was **decoded**, not the one
/// that was asked for. They are the same whenever the run drew the frame, and
/// when they differ saying so is the entire value of this view: a picture
/// labelled with a frame it is not is the failure mode that makes an anomaly
/// viewer worse than no viewer at all.
#[component]
fn Frame(path: String, at: RwSignal<u64>, frames: usize) -> impl IntoView {
    use crate::picture::Shown;

    let canvas: NodeRef<leptos::html::Canvas> = NodeRef::new();
    let said = RwSignal::new(String::new());
    let working = RwSignal::new(false);

    let wanted = LocalResource::new(move || {
        let path = path.clone();
        let frame = at.get();
        async move {
            get::<tuile_bench_history::wire::Picture>(format!(
                "{API_ROOT}/picture/{path}?frame={frame}"
            ))
            .await
        }
    });

    Effect::new(move |_| {
        let Some(answer) = wanted.get() else {
            working.set(true);
            said.set(format!("Reading frame {}…", at.get()));
            return;
        };
        let Some(element) = canvas.get() else {
            return;
        };
        match answer {
            Answer::Failed(why) => {
                working.set(false);
                said.set(why);
            }
            Answer::Refused(r) => {
                working.set(false);
                said.set(r.statement);
            }
            Answer::Got(picture) => {
                for note in &picture.notes {
                    said.set(note.clone());
                }
                working.set(true);
                let ready = Callback::new(move |shown: Shown| {
                    working.set(false);
                    said.set(match shown {
                        Shown::Frame(n) => format!("Frame {n}"),
                        Shown::Nothing(why) => why,
                    });
                });
                crate::picture::draw(picture, element, ready);
            }
        }
    });

    view! {
        <div class="picture">
            <canvas node_ref=canvas></canvas>
            <p class=move || if working.get() { "shot working" } else { "shot" }>
                {move || said.get()}
            </p>
            <p class="scrub">
                <input
                    type="range"
                    min="0"
                    max=frames.saturating_sub(1).to_string()
                    prop:value=move || at.get().to_string()
                    on:input=move |event| {
                        if let Ok(n) = event_target_value(&event).parse::<u64>() {
                            at.set(n);
                        }
                    }
                />
                <span class="of">
                    {format!("of {frames} frames — click a flagged column to jump to it")}
                </span>
            </p>
        </div>
    }
}
