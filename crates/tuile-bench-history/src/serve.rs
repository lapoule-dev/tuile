// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The routes, and what answers them.
//!
//! **The server holds no state of its own.** It reads the object store and
//! that is all: no database, no volume, nothing to back up, nothing to
//! migrate. Several replicas answer the same thing from the same store, and
//! one restarted has lost nothing but the contents of its cache
//! ([`crate::cache`]). Every figure it serves is a figure some run wrote.
//!
//! **It checks no identity.** Who may reach it is decided in front of the
//! hostname by the host's own access policy (`docs/23-flight-bench.md` §8.1):
//! nothing here reads a header, a cookie or a token, and no answer is shaped
//! by who asked. A bench measurement is the project's own and is not
//! published — which is the deployment's business, not this code's.
//!
//! **The refusals of §6 are the server's.** A pair across reliefs, across
//! flights, or naming a half that records no session is refused with `409` and
//! the reason in words; the page shows what the server said and invents no
//! banner of its own. What is *not* a refusal — too few repetitions, two GPU
//! classes, two sets of tiles read — comes back as a comparison that says it
//! is not differenced, with its statement ([`crate::compare::Caveat`]).
//!
//! The page's own files are served from a directory the configuration names,
//! because the page is a wasm bundle built beside the binary and not inside
//! it: a binary that embedded it could not be compiled before it existed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use crate::cache::{Cache, DEFAULT_BOUND};
use crate::compare::{self, Side};
use crate::key::{comparable_versions, FlightKey, RunKey, VersionKey};
use crate::runs::{self, Listed};
use crate::store::{Config, Error as StoreError, Records, Store};
use crate::wire::{ApiError, Comparison, FlightRuns, Flights, Refusal, Strips, API_ROOT};

/// Where the page's files are read from, and how many runs are held in memory.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The directory holding `index.html` and the page's wasm bundle. `None`
    /// serves the API alone, which is what a test of the API wants.
    pub page_dir: Option<PathBuf>,
    /// How many runs' decoded rows a replica holds.
    pub cache_bound: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            page_dir: None,
            cache_bound: DEFAULT_BOUND,
        }
    }
}

impl Settings {
    /// The settings from the environment. Nothing here has a name of a host,
    /// a bucket or a store in it: those are values at deploy time (§8.1).
    ///
    /// - `BENCH_PAGE_DIR`: the page's files. Absent serves the API alone.
    /// - `BENCH_CACHE_RUNS`: runs held in memory; the default otherwise.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            page_dir: std::env::var("BENCH_PAGE_DIR")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            cache_bound: std::env::var("BENCH_CACHE_RUNS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_BOUND),
        }
    }
}

/// Everything the server has: a store it only reads, and what it has decoded.
pub struct History {
    store: Store,
    settings: Settings,
    /// A finished run is immutable, so these never go stale (`crate::cache`).
    records: Cache<Records>,
    strips: Cache<Strips>,
}

impl History {
    /// The server over one store.
    #[must_use]
    pub fn new(config: Config, settings: Settings) -> Self {
        let bound = settings.cache_bound;
        Self {
            store: Store::new(config),
            settings,
            records: Cache::new(bound),
            strips: Cache::new(bound),
        }
    }

    /// What a run says about itself, from memory when it has been read before.
    async fn records(&self, run: &RunKey) -> Result<Option<Arc<Records>>, StoreError> {
        let at = run.path();
        if let Some(held) = self.records.get(&at) {
            return Ok(Some(held));
        }
        let Some(records) = self.store.records(&run.session()).await? else {
            return Ok(None);
        };
        let records = Arc::new(records);
        self.records.put(&at, Arc::clone(&records));
        Ok(Some(records))
    }

    /// One run's per-frame rows, from memory when they have been decoded
    /// before.
    async fn strips(&self, run: &RunKey) -> Result<Option<Arc<Strips>>, StoreError> {
        let at = run.path();
        if let Some(held) = self.strips.get(&at) {
            return Ok(Some(held));
        }
        let Some(records) = self.records(run).await? else {
            return Ok(None);
        };
        let strips = Arc::new(crate::session::strips(&self.store, run, records.bytes).await?);
        self.strips.put(&at, Arc::clone(&strips));
        Ok(Some(strips))
    }

    /// The finished runs of one version, each with what it says about itself.
    async fn side(&self, version: &VersionKey) -> Result<Side, StoreError> {
        let mut runs = Vec::new();
        for run in self.store.children(&version.prefix()).await? {
            let Some(key) = RunKey::new(
                version.flight.half.segment(),
                version.flight.relief.segment(),
                &version.flight.scenario,
                &version.flight.digest,
                &version.version,
                &run,
            ) else {
                continue;
            };
            match self.records(&key).await {
                Ok(Some(records)) => runs.push(
                    Listed {
                        key,
                        records: (*records).clone(),
                    }
                    .figures(),
                ),
                // Unfinished, or gone: passed over in silence (§3.2).
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(run = %key, error = %e, "a run is left out of the comparison");
                }
            }
        }
        runs.sort_by(|a, b| a.run.cmp(&b.run));
        Ok(Side {
            version: version.version.clone(),
            runs,
        })
    }
}

/// How a refusal or a failure leaves a route.
enum Answered {
    /// A pair the contract refuses to serve: `409`, with the reason in words.
    Refused(Refusal),
    /// No such flight, version or run in the store.
    Missing(String),
    /// A request that does not name what it must.
    Bad(String),
    /// Reaching the store, or reading what it answered, went wrong.
    Store(StoreError),
}

impl From<StoreError> for Answered {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl IntoResponse for Answered {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(refusal) => (StatusCode::CONFLICT, Json(refusal)).into_response(),
            Self::Missing(what) => (
                StatusCode::NOT_FOUND,
                Json(ApiError {
                    error: format!("not in the store: {what}"),
                }),
            )
                .into_response(),
            Self::Bad(why) => {
                (StatusCode::BAD_REQUEST, Json(ApiError { error: why })).into_response()
            }
            Self::Store(e) => {
                // The message may name a key; it never names a credential,
                // which the store's own types keep out of their `Debug`.
                tracing::error!(error = %e, "reading the store");
                (
                    StatusCode::BAD_GATEWAY,
                    Json(ApiError {
                        error: format!("the bench store could not be read: {e}"),
                    }),
                )
                    .into_response()
            }
        }
    }
}

/// The routes (`crate::wire`), over one store.
#[must_use]
pub fn router(history: Arc<History>) -> Router {
    let api = Router::new()
        .route("/latest", get(latest_runs))
        .route("/flights", get(flights))
        .route("/runs/{*flight}", get(flight_runs))
        .route("/strips/{*run}", get(strips))
        .route("/picture/{*run}", get(one_picture))
        .route("/compare", get(compare_versions))
        // Anything else under the API root is a refusal, not the page.
        //
        // Without this, an unknown path fell through to the page fallback and
        // answered 200 with HTML. A fetch expecting JSON got a document, and
        // the page showed nothing rather than saying what went wrong — the
        // silent-failure shape this project refuses everywhere else. Worse:
        // while it stood, **every route not yet written looked like it
        // worked**, and so did every route whose name was spelt wrong, so a
        // missing route and a broken one could not be told apart.
        .fallback(get(no_such_route))
        .with_state(Arc::clone(&history));
    Router::new()
        .route("/healthz", get(healthz))
        .nest(API_ROOT, api)
        .fallback(get(page))
        .with_state(history)
}

/// The units needed to show one drawn frame of a run.
///
/// The frame shown is the frame asked for: the units run from the key frame
/// at or before it through it, and the reader decodes exactly those. No
/// seeking, so no landing on a neighbour and calling it frame 150.
async fn one_picture(
    State(history): State<Arc<History>>,
    UrlPath(run): UrlPath<String>,
    Query(asked): Query<PictureAsked>,
) -> Result<Json<crate::wire::Picture>, Answered> {
    let key = RunKey::parse(&run)
        .ok_or_else(|| Answered::Missing(format!("{run} is not a run's key")))?;
    let size = history
        .store
        .size(&key.session())
        .await
        .map_err(Answered::from)?
        .ok_or_else(|| Answered::Missing(format!("{run} has no session in the store")))?;
    let picture = crate::picture::picture(&history.store, &key, size, asked.frame.unwrap_or(0))
        .await
        .map_err(Answered::from)?;
    Ok(Json(picture))
}

/// Which frame a reader wants to see.
#[derive(Debug, serde::Deserialize)]
struct PictureAsked {
    frame: Option<u64>,
}

/// An API path that names nothing. Says so, rather than handing back a page.
async fn no_such_route(uri: axum::http::Uri) -> Answered {
    Answered::Missing(format!(
        "{API_ROOT}{} names no route of this API",
        uri.path()
    ))
}

/// Whether this replica is up. It says nothing about the store: a replica that
/// cannot reach the store is still the one to ask, and the route that needs
/// the store says so itself.
async fn healthz() -> &'static str {
    "ok"
}

/// The latest runs across every flight, newest first: the way in.
///
/// Not cached: the list gains runs, and a list held in memory would hide the
/// run somebody is waiting for. What it costs is a prefix listing per level
/// plus one short read per row it shows, never per run the store holds.
async fn latest_runs(
    State(history): State<Arc<History>>,
    Query(asked): Query<LatestAsked>,
) -> Result<Json<crate::wire::LatestRuns>, Answered> {
    let page = crate::latest::latest(
        &history.store,
        asked.bound.unwrap_or(crate::latest::PAGE),
        asked.after.as_deref(),
    )
    .await?;
    Ok(Json(page))
}

/// What a request for a page of the list may ask for.
#[derive(Debug, serde::Deserialize)]
struct LatestAsked {
    /// How many rows. Clamped by the server; a caller cannot ask for the store.
    bound: Option<usize>,
    /// The run id the previous page ended on: this page holds runs older than
    /// it.
    after: Option<String>,
}

/// What the store holds runs of, one prefix listing per level of the key.
///
/// Not cached: a listing gains runs, and a listing held in memory would hide
/// the run somebody is waiting for.
async fn flights(State(history): State<Arc<History>>) -> Result<Json<Flights>, Answered> {
    let flights = runs::flights(&history.store).await?;
    Ok(Json(Flights {
        flights: flights.iter().map(runs::flight_entry).collect(),
    }))
}

/// Every finished run of one flight, by engine version.
async fn flight_runs(
    State(history): State<Arc<History>>,
    UrlPath(path): UrlPath<String>,
) -> Result<Json<FlightRuns>, Answered> {
    let flight = FlightKey::parse(&path)
        .ok_or_else(|| Answered::Bad(format!("{path} does not name a flight")))?;
    if !flight.half.records_a_session() {
        return Err(Answered::Refused(refusal(
            &crate::key::NotComparable::NoRecording { half: flight.half },
        )));
    }
    let corner = runs::corner_of(&history.store, &flight).await?;
    Ok(Json(FlightRuns {
        flight: runs::flight_entry(&flight),
        versions: runs::version_entries(&corner),
    }))
}

/// One run's per-frame rows: the "where" of the question.
async fn strips(
    State(history): State<Arc<History>>,
    UrlPath(path): UrlPath<String>,
) -> Result<Json<Strips>, Answered> {
    let run =
        RunKey::parse(&path).ok_or_else(|| Answered::Bad(format!("{path} does not name a run")))?;
    if !run.half.records_a_session() {
        return Err(Answered::Refused(refusal(
            &crate::key::NotComparable::NoRecording { half: run.half },
        )));
    }
    match history.strips(&run).await? {
        Some(strips) => Ok(Json((*strips).clone())),
        None => Err(Answered::Missing(format!(
            "{path} — either it has not finished, or there is no such run"
        ))),
    }
}

/// Which two versions to set against each other.
#[derive(Debug, Deserialize)]
struct Pair {
    /// `{half}/{relief}/{scenario}/{digest}/{version}`.
    before: String,
    next: String,
}

/// Two engine versions of one flight, compared as far as they honestly can be.
async fn compare_versions(
    State(history): State<Arc<History>>,
    Query(pair): Query<Pair>,
) -> Result<Json<Comparison>, Answered> {
    let read = |what: &str, raw: &str| {
        VersionKey::parse(raw)
            .ok_or_else(|| Answered::Bad(format!("{what}={raw} does not name an engine version")))
    };
    let before = read("before", &pair.before)?;
    let next = read("next", &pair.next)?;
    // The contract's refusals, said with their reasons (§6).
    comparable_versions(&before, &next).map_err(|why| Answered::Refused(refusal(&why)))?;
    let report = compare::report(history.side(&before).await?, history.side(&next).await?);
    if report.before.runs.is_empty() && report.next.runs.is_empty() {
        return Err(Answered::Missing(format!(
            "no finished run of {before} or of {next}"
        )));
    }
    Ok(Json(Comparison {
        flight: runs::flight_entry(&before.flight),
        report,
    }))
}

/// A refusal, with its reason written out for a reader.
fn refusal(why: &crate::key::NotComparable) -> Refusal {
    Refusal {
        refused: why.id().to_owned(),
        statement: why.to_string(),
    }
}

/// The page's own files, and `index.html` for anything the page routes itself.
async fn page(State(history): State<Arc<History>>, uri: axum::http::Uri) -> Response {
    let Some(dir) = history.settings.page_dir.as_deref() else {
        return (
            StatusCode::NOT_FOUND,
            "this replica serves the read-only API alone: no page directory is configured",
        )
            .into_response();
    };
    let asked = uri.path().trim_start_matches('/');
    match file(dir, asked).await {
        Some(response) => response,
        // Anything that is not a file of the page is the page: it reads the
        // selection out of the address bar itself.
        None => match file(dir, "index.html").await {
            Some(response) => response,
            None => (
                StatusCode::NOT_FOUND,
                "the page's index.html is not in the configured directory",
            )
                .into_response(),
        },
    }
}

/// One file of the page's directory, refusing anything that climbs out of it.
async fn file(dir: &Path, asked: &str) -> Option<Response> {
    if asked.is_empty() {
        return None;
    }
    // One flat check rather than canonicalising: the page's files are a handful
    // of names the build writes, and a segment that is not a plain name is not
    // one of them.
    if asked.split('/').any(|segment| {
        segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.starts_with('.')
            || !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }) {
        return None;
    }
    let bytes = tokio::fs::read(dir.join(asked)).await.ok()?;
    let kind = match asked.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    let mut response = bytes.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::{Half, NotComparable, Relief};

    fn history() -> Arc<History> {
        Arc::new(History::new(
            Config::new("https://a-store.invalid", "bench", "auto", "id", "secret"),
            Settings::default(),
        ))
    }

    /// The refusal a reader is shown is the contract's own sentence, not a
    /// code the page has to translate.
    #[test]
    fn a_refusal_carries_the_contracts_own_reason() {
        let relief = refusal(&NotComparable::Relief {
            before: Relief::Ground,
            next: Relief::Lidar,
        });
        assert_eq!(relief.refused, "relief");
        assert!(relief.statement.contains("different relief"), "{relief:?}");
        let film = refusal(&NotComparable::NoRecording { half: Half::Film });
        assert_eq!(film.refused, "no_recording");
        assert!(film.statement.contains("record no session"), "{film:?}");
    }

    /// Nothing the page directory does not hold is served, and nothing climbs
    /// out of it: the API's own prefix is the only other thing on the server,
    /// and the store's keys are never served as files (§3.2).
    #[tokio::test]
    async fn a_path_that_climbs_out_of_the_page_directory_is_no_file() {
        let dir = std::env::temp_dir();
        assert!(file(&dir, "../etc/passwd").await.is_none());
        assert!(file(&dir, "a/../../b").await.is_none());
        assert!(file(&dir, ".env").await.is_none());
        assert!(file(&dir, "").await.is_none());
        assert!(file(&dir, "a b").await.is_none());
    }

    /// A replica with no page directory serves the API and says so, rather
    /// than answering a blank page.
    #[tokio::test]
    async fn a_replica_without_a_page_says_so() {
        let response = page(
            State(history()),
            "/".parse::<axum::http::Uri>().expect("a uri"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_health_route_says_nothing_about_the_store() {
        assert_eq!(healthz().await, "ok");
    }

    /// A request naming something that is not a key is refused before any read
    /// of the store: a segment is checked on the way in (`crate::key`).
    #[tokio::test]
    async fn a_path_that_is_not_a_key_is_refused_before_the_store_is_read() {
        let bad = strips(State(history()), UrlPath("not/a/run".to_owned())).await;
        assert!(matches!(bad, Err(Answered::Bad(_))));
        let climbing =
            flight_runs(State(history()), UrlPath("viewer/ground/../d".to_owned())).await;
        assert!(matches!(climbing, Err(Answered::Bad(_))));
    }

    /// The film records no session, so a route that would read one answers
    /// with that and not with an empty page (the owner's correction, and
    /// `crate::key`).
    #[tokio::test]
    async fn a_route_asked_for_a_film_says_there_is_no_recording() {
        let asked = strips(
            State(history()),
            UrlPath("film/ground/s/d/v0.22.0-a/r1".to_owned()),
        )
        .await;
        match asked {
            Err(Answered::Refused(r)) => {
                assert_eq!(r.refused, "no_recording");
                assert!(r.statement.contains("waits for every tile"), "{r:?}");
            }
            other => panic!("expected a refusal, got {:?}", other.is_ok()),
        }
    }
}
