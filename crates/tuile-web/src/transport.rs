// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `fetch`-backed transports: the two seams the engine needs, over the global
//! `fetch` — every request bounded in time, retried as [`patience`] says, and
//! aborted when nobody awaits it any more.

use async_trait::async_trait;
use bytes::Bytes;
use url::Url;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use tuile_core::fetch::{Credential, FetchError, Fetched, HttpAnswer, HttpGet, TileFetcher};

use crate::host::{after, clear_timeout, set_timeout};
use crate::patience;

/// `fetch` from whichever global this code is running under.
///
/// A Worker has no `window`; a page has no `WorkerGlobalScope`. Asking for the
/// wrong one is the classic way for browser code to work in a demo page and
/// fail in the worker it was written for, so both are tried and the failure is
/// a stated error rather than a panic in JS.
fn global_fetch(request: &web_sys::Request) -> Result<js_sys::Promise, JsValue> {
    let global = js_sys::global();
    if let Some(window) = global.dyn_ref::<web_sys::Window>() {
        return Ok(window.fetch_with_request(request));
    }
    if let Some(worker) = global.dyn_ref::<web_sys::WorkerGlobalScope>() {
        return Ok(worker.fetch_with_request(request));
    }
    Err(JsValue::from_str(
        "no fetch: neither a Window nor a WorkerGlobalScope",
    ))
}

/// Turns whatever JS threw into something printable. `JsValue` has no `Display`
/// and its `Debug` is noisy, so this is the one place the conversion happens.
fn js_message(value: &JsValue) -> String {
    value
        .as_string()
        .or_else(|| {
            value
                .dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
        })
        .unwrap_or_else(|| format!("{value:?}"))
}

/// One attempt's `fetch`, aborted when its time is up — and when it is
/// dropped: a tile load the server cancels drops the future awaiting this,
/// and without the abort the browser would carry on fetching for nobody,
/// holding a connection the next request waits for.
struct Attempt {
    controller: web_sys::AbortController,
    timer: Option<i32>,
    /// Keeps the timer's callback alive until the timer is cleared.
    _expire: wasm_bindgen::closure::Closure<dyn FnMut()>,
    timed_out: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Attempt {
    fn start(timeout: std::time::Duration) -> Result<Self, String> {
        let controller = web_sys::AbortController::new().map_err(|e| js_message(&e))?;
        let timed_out = std::rc::Rc::new(std::cell::Cell::new(false));
        let expire = {
            let (controller, timed_out) = (controller.clone(), std::rc::Rc::clone(&timed_out));
            wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || {
                timed_out.set(true);
                controller.abort();
            })
        };
        let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        let timer = set_timeout(expire.as_ref().unchecked_ref(), millis);
        Ok(Self {
            controller,
            timer,
            _expire: expire,
            timed_out,
        })
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(timer) = self.timer {
            clear_timeout(timer);
        }
        // After the response was read this does nothing; before, it frees the
        // connection.
        self.controller.abort();
    }
}

/// One answer: its status, its bytes and its stated lifetime.
type Answer = (u16, Bytes, Option<u64>);

/// The bytes of one response, or the reason there are none — asked as many
/// times as [`patience`] allows `asker`.
async fn get(
    url: &Url,
    credential: Option<&Credential>,
    asker: patience::Asker,
) -> Result<Answer, String> {
    get_part(url, credential, asker, None).await
}

/// [`get`], of the bytes `range` only when one is given: a server that
/// answers the whole file instead (200) is answered with no bytes, its body
/// never read.
async fn get_part(
    url: &Url,
    credential: Option<&Credential>,
    asker: patience::Asker,
    range: Option<&std::ops::Range<u64>>,
) -> Result<Answer, String> {
    let mut attempt = 1;
    loop {
        let (ended, outcome) = match get_once(url, credential, asker, range).await {
            Ok(answer) => (patience::Ended::Answered(answer.0), Ok(answer)),
            Err((ended, why)) => (ended, Err(why)),
        };
        match patience::again(asker, attempt, ended) {
            Some(pause) => {
                tracing::debug!(%url, attempt, ?ended, "asking again");
                after(pause).await;
                attempt += 1;
            }
            None => return outcome,
        }
    }
}

/// One attempt.
async fn get_once(
    url: &Url,
    credential: Option<&Credential>,
    asker: patience::Asker,
    range: Option<&std::ops::Range<u64>>,
) -> Result<Answer, (patience::Ended, String)> {
    let failed = |e: String| (patience::Ended::Failed, e);
    let timeout = patience::attempt_timeout(asker);
    let attempt = Attempt::start(timeout).map_err(failed)?;
    let opts = web_sys::RequestInit::new();
    opts.set_method("GET");
    // Tiles are served cross-origin (ion, Bing) and answer with permissive CORS
    // headers; `Cors` is what lets the bytes be *read* rather than merely
    // fetched opaquely, which `NoCors` would give us.
    opts.set_mode(web_sys::RequestMode::Cors);
    opts.set_signal(Some(&attempt.controller.signal()));

    let request = web_sys::Request::new_with_str_and_init(url.as_str(), &opts)
        .map_err(|e| failed(js_message(&e)))?;
    if let Some(credential) = credential {
        request
            .headers()
            .set(credential.header(), credential.expose())
            .map_err(|e| failed(js_message(&e)))?;
    }
    if let Some(range) = range {
        // A single range is a header CORS lets a page send unasked.
        request
            .headers()
            .set("range", &tuile_core::fetch::range_header(range))
            .map_err(|e| failed(js_message(&e)))?;
    }
    // A rejection is a network failure, or the timer's abort.
    let ended = |e: JsValue| {
        let why = if attempt.timed_out.get() {
            (
                patience::Ended::TimedOut,
                format!("no answer within {timeout:?}"),
            )
        } else {
            (patience::Ended::Failed, js_message(&e))
        };
        why
    };

    let promise = global_fetch(&request).map_err(|e| failed(js_message(&e)))?;
    let response: web_sys::Response = JsFuture::from(promise)
        .await
        .map_err(ended)?
        .dyn_into()
        .map_err(|e| failed(js_message(&e)))?;

    let status = response.status();
    if range.is_some() && status == 200 {
        // The whole file, maybe gigabytes: not read.
        return Ok((status, Bytes::new(), None));
    }
    let max_age = response
        .headers()
        .get("cache-control")
        .ok()
        .flatten()
        .as_deref()
        .and_then(parse_max_age);

    let buffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|e| failed(js_message(&e)))?,
    )
    .await
    .map_err(ended)?;
    // One copy out of the JS heap into the wasm heap. Unavoidable without
    // shared memory, and the only copy on this path.
    let bytes = Bytes::from(js_sys::Uint8Array::new(&buffer).to_vec());
    Ok((status, bytes, max_age))
}

/// `max-age` from a `Cache-Control` header, when it states one.
///
/// Deliberately tolerant: anything unparsable means "no stated lifetime", which
/// is the same answer as a missing header and is always safe — the caller then
/// invents nothing and re-asks.
fn parse_max_age(header: &str) -> Option<u64> {
    header.split(',').find_map(|part| {
        let part = part.trim();
        let rest = part.strip_prefix("max-age")?.trim_start();
        rest.strip_prefix('=')?.trim().parse().ok()
    })
}

/// Fetches tiles with the browser's own `fetch`.
///
/// Stateless, which is what lets it satisfy the engine's `Send + Sync` bound on
/// a target where JS values are neither: it holds no `Response`, no `Window`,
/// nothing from the JS heap — each call reaches for the global scope itself.
#[derive(Debug, Default, Clone, Copy)]
pub struct WebFetcher;

#[async_trait(?Send)]
impl TileFetcher for WebFetcher {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        Ok(self.fetch_cacheable(url).await?.value)
    }

    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError> {
        fetch_tile(url, None).await
    }

    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        fetch_part(url, None, range).await
    }
}

/// A [`WebFetcher`] that sends a [`Credential`] with every tile it asks
/// for: a tile server that wants one. The server must allow the header in
/// its CORS answer (`Access-Control-Allow-Headers`). Never printed.
#[derive(Debug, Clone)]
pub struct CredentialedWebFetcher {
    credential: Credential,
}

impl CredentialedWebFetcher {
    pub fn new(credential: Credential) -> Self {
        Self { credential }
    }
}

#[async_trait(?Send)]
impl TileFetcher for CredentialedWebFetcher {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        Ok(self.fetch_cacheable(url).await?.value)
    }

    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError> {
        fetch_tile(url, Some(&self.credential)).await
    }

    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        fetch_part(url, Some(&self.credential), range).await
    }
}

/// The bytes `range` of the file at `url`: a server that answers the whole
/// file (200) reads no parts, said as such.
async fn fetch_part(
    url: &Url,
    credential: Option<&Credential>,
    range: std::ops::Range<u64>,
) -> Result<Bytes, FetchError> {
    let (status, bytes, _) = get_part(url, credential, patience::Asker::Load, Some(&range))
        .await
        .map_err(|message| FetchError::Io {
            url: url.clone(),
            message,
        })?;
    match status {
        206 => Ok(bytes),
        404 => Err(FetchError::NotFound(url.clone())),
        200 => Err(tuile_core::fetch::no_ranges(url)),
        status => Err(FetchError::Status {
            status,
            url: url.clone(),
        }),
    }
}

/// One tile asked with `credential`: a 404 is [`FetchError::NotFound`], a
/// refusal [`FetchError::Status`] — what a renewing caller needs to tell a
/// credential that ran out from a tile that is not there.
pub async fn fetch_tile_with(
    url: &Url,
    credential: &Credential,
) -> Result<Fetched<Bytes>, FetchError> {
    fetch_tile(url, Some(credential)).await
}

/// A credential a server hands out as JSON — `{"<field>": "<value>",
/// "expires_in": <seconds>}` — with its lifetime when stated, or the
/// sentence that says why there is none, with no value in it.
///
/// JSON and not a cookie: a page cannot read the cookies another site's
/// answer sets (`Set-Cookie` is withheld from scripts), so the issuer must
/// answer in its body, and allow the page's origin (CORS).
pub async fn issue_json(
    url: &Url,
    field: &str,
) -> Result<(String, Option<std::time::Duration>), String> {
    let at = tuile_core::fetch::redact(url.as_str());
    let (status, body, _) = get(url, None, patience::Asker::Session)
        .await
        .map_err(|e| format!("{at}: {}", tuile_core::fetch::redact(&e)))?;
    if !(200..300).contains(&status) {
        return Err(format!("{at} answered {status}"));
    }
    tuile_core::fetch::json_credential(&body, field)
        .ok_or_else(|| format!("{at} gave no {field:?}"))
}

/// One tile: a 404 is [`FetchError::NotFound`].
async fn fetch_tile(
    url: &Url,
    credential: Option<&Credential>,
) -> Result<Fetched<Bytes>, FetchError> {
    {
        // A tile load: its retries are the budget's.
        let (status, bytes, max_age) =
            get(url, credential, patience::Asker::Load)
                .await
                .map_err(|message| FetchError::Io {
                    url: url.clone(),
                    message,
                })?;
        // 404 is a fact about the data — the ocean has no terrain tile — and the
        // engine has a distinct arm for it that stops the re-asking. Collapsing
        // it into a transport error would make every absent tile a permanent
        // retry.
        if status == 404 {
            return Err(FetchError::NotFound(url.clone()));
        }
        if !(200..300).contains(&status) {
            return Err(FetchError::Status {
                status,
                url: url.clone(),
            });
        }
        Ok(Fetched {
            value: bytes,
            ttl: max_age.map(std::time::Duration::from_secs),
        })
    }
}

/// The same transport, as the core's [`HttpGet`]: a GET that carries a
/// bearer token and reports the status for the caller to read.
///
/// A service's API needs both, so the core states that seam and this
/// implements it. It used to implement a *connector's* trait, which meant
/// the engine's browser layer could not be built without that connector —
/// the inversion upside down. Both seams land on the same [`get`].
#[derive(Debug, Default, Clone, Copy)]
pub struct WebHttpGet;

#[async_trait(?Send)]
impl HttpGet for WebHttpGet {
    async fn get(&self, url: &Url, bearer: Option<&str>) -> Result<HttpAnswer, FetchError> {
        // An empty bearer is no bearer: a catalog behind a proxy is asked
        // with none, and an `Authorization` header would only cost a
        // preflight.
        let credential = bearer.filter(|t| !t.is_empty()).map(Credential::bearer);
        let (status, body, max_age) = get(url, credential.as_ref(), patience::Asker::Session)
            .await
            .map_err(|message| FetchError::Io {
                url: url.clone(),
                message,
            })?;
        Ok(HttpAnswer {
            status,
            body,
            max_age: max_age.map(std::time::Duration::from_secs),
        })
    }
}
