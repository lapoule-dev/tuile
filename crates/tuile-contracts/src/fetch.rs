// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Abstract I/O: the core never knows where bytes come from.
//!
//! Implementations: [`FsFetcher`] (local files: tests, local viewer),
//! `HttpFetcher` (feature `http`, native), a wasm `fetch` implementation
//! lives with the web backend, and `tuile-cesium-ion` will wrap any of
//! them with endpoint resolution and bearer tokens.

use async_trait::async_trait;
use bytes::Bytes;
use url::Url;

/// Statuses worth trying again, for every transport — the desktop's and the
/// browser's alike.
///
/// The list is short on purpose. Every status *not* here is treated as the
/// origin's final answer, and that is the important half: a 404 retried five
/// times is five times the latency for the same answer, and a 401 retried is a
/// misconfiguration hidden behind a delay.
pub fn is_retryable_status(status: u16) -> bool {
    matches!(
        status,
        // Request Timeout, Too Early, Too Many Requests.
        408 | 425 | 429
        // Server-side: the request may well succeed unchanged. 501 and 505 are
        // excluded — the server is saying it will never do this.
        | 500 | 502 | 503 | 504 | 507 | 509
    )
}

/// What a fetch error says, with the values of every query parameter in it
/// withheld: see [`redact`].
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("not found: {}", redact(.0.as_str()))]
    NotFound(Url),
    #[error("unsupported url scheme {scheme:?} for {}", redact(.url.as_str()))]
    UnsupportedScheme { scheme: String, url: Url },
    #[error("i/o error fetching {}: {}", redact(.url.as_str()), redact(.message))]
    Io { url: Url, message: String },
    #[error("http status {status} for {}", redact(.url.as_str()))]
    Status { status: u16, url: Url },
}

/// `text` with the value of every query parameter of every URL in it
/// replaced by `…`, the names kept.
///
/// A service may put its key on every URL it is fetched under, and a session
/// beside it; a message that carries a URL — an error, a retry warning — must
/// not carry them into a log, a window or a report. What is withheld is the
/// value alone: which parameters a URL had is still said.
pub fn redact(text: &str) -> String {
    let delimiter = |c: char| c.is_whitespace() || "\"'()<>[]{}".contains(c);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme) = rest.find("://") {
        let start = rest[..scheme].rfind(delimiter).map_or(0, |i| i + 1);
        let end = rest[scheme..]
            .find(delimiter)
            .map_or(rest.len(), |i| scheme + i);
        out.push_str(&rest[..start]);
        out.push_str(&redact_url(&rest[start..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// One URL's query values withheld.
fn redact_url(url: &str) -> String {
    let Some((head, query)) = url.split_once('?') else {
        return url.to_owned();
    };
    let (query, fragment) = match query.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (query, None),
    };
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _)) => format!("{name}=…"),
            None => pair.to_owned(),
        })
        .collect();
    let mut out = format!("{head}?{}", pairs.join("&"));
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// Something fetched, with how long it may be reused.
///
/// The lifetime is the origin's, carried from wherever it was stated — an HTTP
/// `Cache-Control: max-age`, a token expiry — down to whatever stores the
/// value. Deriving it locally instead would be a guess: only the origin knows
/// whether a tile is immutable or reissued nightly.
///
/// `None` means the origin said nothing. Treat that as "cacheable, freshness
/// unknown" and let the store apply its own policy — not as "do not cache",
/// which would throw away most of the benefit, most origins being silent.
#[derive(Debug, Clone)]
pub struct Fetched<T> {
    pub value: T,
    pub ttl: Option<std::time::Duration>,
}

impl<T> Fetched<T> {
    /// A value whose origin stated no lifetime.
    pub fn undated(value: T) -> Self {
        Self { value, ttl: None }
    }

    /// Applies `f` to the value, keeping the lifetime — the usual shape when a
    /// layer decodes what a lower one fetched.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Fetched<U> {
        Fetched {
            value: f(self.value),
            ttl: self.ttl,
        }
    }

    /// Like [`Self::map`], for a decode that can fail.
    pub fn try_map<U, E>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<Fetched<U>, E> {
        Ok(Fetched {
            value: f(self.value)?,
            ttl: self.ttl,
        })
    }
}

/// One HTTP answer: its status, its bytes, and the lifetime its origin
/// stated.
///
/// Where [`Fetched`] carries a value a caller asked for, this carries the
/// *answer*, status and all: a service that says "unauthorised" or "not that
/// kind of asset" is answering, and the caller reads the status to know
/// which. `max_age` is the origin's `Cache-Control: max-age`, forwarded so a
/// caller that stores what it fetched honours the origin's own freshness
/// instead of inventing one.
#[derive(Debug, Clone)]
pub struct HttpAnswer {
    pub status: u16,
    pub body: Bytes,
    pub max_age: Option<std::time::Duration>,
}

/// An HTTP GET that reports the status: the seam a service's own client
/// sits on, so the core holds the abstraction and a connector consumes it.
///
/// [`TileFetcher`] is not this. A tile fetcher hands back bytes or an error
/// and has no notion of an answer a caller must read the status of; a
/// service's API does — an endpoint that hands out a short-lived
/// credential, a listing that says "not yours", a root that redirects. A
/// connector that needs one of those needs this, and a host implements it
/// once for its platform: a `reqwest` client on the desktop, the browser's
/// own `fetch` on wasm.
///
/// It lives here, and not in any connector, because a host's transport must
/// not have to name the service it is asked for. `tuile-web`'s wasm
/// transport implemented a connector's HTTP trait, so the engine's browser
/// layer could not be built without that connector — the inversion upside
/// down.
///
/// `bearer` goes out as `Authorization: Bearer …`; an empty one is none.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait HttpGet: Send + Sync {
    async fn get(&self, url: &Url, bearer: Option<&str>) -> Result<HttpAnswer, FetchError>;

    /// [`Self::get`], answered by the origin and never by a cache, and not
    /// kept by one.
    ///
    /// For an answer that hands out a short-lived credential: a service's
    /// endpoint with its asset token, and a tileset root that hands out the
    /// session its content is fetched under. A cache that kept one would
    /// answer with a credential long expired, and every request made under
    /// it would be refused. A transport with no cache needs nothing more
    /// than `get`.
    async fn get_fresh(&self, url: &Url, bearer: Option<&str>) -> Result<HttpAnswer, FetchError> {
        self.get(url, bearer).await
    }
}

/// The credential a tile server asks for, sent as one request header:
/// `Authorization: Bearer <token>` by default, or the token as it is under
/// a header the server names (an API key header, say).
///
/// Never printed: no `Display`, and a `Debug` that names the header and
/// withholds the value — a fetch error, a retry warning or a log line that
/// carries a request never carries its secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    header: String,
    value: String,
}

impl Credential {
    /// The header a credential goes in when nothing else is said.
    pub const AUTHORIZATION: &'static str = "Authorization";

    /// `Authorization: Bearer <token>`.
    pub fn bearer(token: &str) -> Self {
        Self {
            header: Self::AUTHORIZATION.to_owned(),
            value: format!("Bearer {}", token.trim()),
        }
    }

    /// `token` under the header `name`: a bearer token when `name` is
    /// `Authorization` (in any case), the token alone otherwise.
    pub fn under(name: &str, token: &str) -> Self {
        if name.trim().eq_ignore_ascii_case(Self::AUTHORIZATION) {
            Self::bearer(token)
        } else {
            Self {
                header: name.trim().to_owned(),
                value: token.trim().to_owned(),
            }
        }
    }

    /// The header's name.
    pub fn header(&self) -> &str {
        &self.header
    }

    /// The header's value, for the one place that needs it: the request.
    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Credential({}: <withheld>)", self.header)
    }
}

/// The value and `Max-Age` of the cookie `name` in one `Set-Cookie` header,
/// if it is that cookie and holds a value: how a server that hands its
/// visitors a token in a cookie says what it is and how long it lasts.
pub fn cookie_credential(
    header: &str,
    name: &str,
) -> Option<(String, Option<std::time::Duration>)> {
    let mut parts = header.split(';').map(str::trim);
    let (key, value) = parts.next()?.split_once('=')?;
    if key.trim() != name || value.trim().is_empty() {
        return None;
    }
    let max_age = parts.find_map(|p| {
        let (k, v) = p.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("max-age") {
            v.trim().parse::<u64>().ok()
        } else {
            None
        }
    });
    Some((
        value.trim().to_owned(),
        max_age.map(std::time::Duration::from_secs),
    ))
}

/// The value of `field` in a JSON object, and its `expires_in` in seconds
/// when it states one: how a server that hands out a token as JSON says it.
pub fn json_credential(body: &[u8], field: &str) -> Option<(String, Option<std::time::Duration>)> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    let value = body.get(field)?.as_str()?.trim();
    if value.is_empty() {
        return None;
    }
    let lifetime = body
        .get("expires_in")
        .and_then(serde_json::Value::as_u64)
        .map(std::time::Duration::from_secs);
    Some((value.to_owned(), lifetime))
}

/// Abstract byte source. `Send + Sync` bounds are the native baseline; the
/// single-threaded wasm relaxation (`maybe_send`) is an M2 follow-up noted
/// in `docs/01-architecture.md`.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait TileFetcher: Send + Sync {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError>;

    /// Like [`Self::fetch`], but also reports how long the bytes may be reused.
    ///
    /// Provided so the many fetchers that have no notion of freshness — a
    /// filesystem, a test double — stay one method. Transports that do carry it
    /// (HTTP, with `Cache-Control`) override this; callers that intend to store
    /// what they fetch should prefer it.
    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError> {
        Ok(Fetched::undated(self.fetch(url).await?))
    }

    /// The bytes `range` of the resource at `url` (start included, end
    /// excluded): how a file too big to fetch whole — a survey's terrain
    /// model of ten gigabytes — is read a part at a time.
    ///
    /// Provided as a refusal, [`no_ranges`]: a fetcher that cannot ask for
    /// a part never fetches the whole in its place.
    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        let _ = range;
        Err(no_ranges(url))
    }
}

/// What a fetcher that reads no byte ranges answers to
/// [`TileFetcher::fetch_range`].
pub fn no_ranges(url: &Url) -> FetchError {
    FetchError::Io {
        url: url.clone(),
        message: "this transport reads no byte ranges".into(),
    }
}

/// The value of an HTTP `Range` header asking for `range` (end excluded).
pub fn range_header(range: &std::ops::Range<u64>) -> String {
    format!("bytes={}-{}", range.start, range.end.saturating_sub(1))
}

/// A fetcher that carries a credential as one query parameter of every URL
/// it asks for: for a source that takes its key in the URL and in no header.
///
/// The value is added at the request only: it is never in a template, a
/// catalogue or a store key, and what an error says withholds it as every
/// query value ([`redact`]). Prefer a header ([`Credential`]) where the
/// source takes one.
pub struct QueryCredential<F: ?Sized> {
    inner: std::sync::Arc<F>,
    param: String,
    value: String,
}

impl<F: TileFetcher + ?Sized> QueryCredential<F> {
    /// `inner`, asking every URL with `param=value` added.
    pub fn new(inner: std::sync::Arc<F>, param: &str, value: &str) -> Self {
        Self {
            inner,
            param: param.trim().to_owned(),
            value: value.trim().to_owned(),
        }
    }

    /// `url` with the credential added, replacing a parameter of its name.
    fn carried(&self, url: &Url) -> Url {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| name != self.param.as_str())
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let mut out = url.clone();
        out.query_pairs_mut()
            .clear()
            .extend_pairs(kept)
            .append_pair(&self.param, &self.value);
        out
    }
}

impl<F: ?Sized> std::fmt::Debug for QueryCredential<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "QueryCredential({}=<withheld>)", self.param)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<F: TileFetcher + ?Sized> TileFetcher for QueryCredential<F> {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        self.inner.fetch(&self.carried(url)).await
    }

    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError> {
        self.inner.fetch_cacheable(&self.carried(url)).await
    }

    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        self.inner.fetch_range(&self.carried(url), range).await
    }
}

/// Reads `file://` URLs from the local filesystem. Meant for tests and the
/// local viewer; blocking reads, deliberately simple. Not available on wasm
/// (no filesystem, and `Url::to_file_path` is compiled out there).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone)]
pub struct FsFetcher;

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl TileFetcher for FsFetcher {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        if url.scheme() != "file" {
            return Err(FetchError::UnsupportedScheme {
                scheme: url.scheme().to_owned(),
                url: url.clone(),
            });
        }
        let path = url
            .to_file_path()
            .map_err(|()| FetchError::NotFound(url.clone()))?;
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Bytes::from(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(FetchError::NotFound(url.clone()))
            }
            Err(e) => Err(FetchError::Io {
                url: url.clone(),
                message: e.to_string(),
            }),
        }
    }

    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        use std::io::{Read, Seek, SeekFrom};
        if url.scheme() != "file" {
            return Err(FetchError::UnsupportedScheme {
                scheme: url.scheme().to_owned(),
                url: url.clone(),
            });
        }
        let path = url
            .to_file_path()
            .map_err(|()| FetchError::NotFound(url.clone()))?;
        let io = |e: std::io::Error| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FetchError::NotFound(url.clone())
            } else {
                FetchError::Io {
                    url: url.clone(),
                    message: e.to_string(),
                }
            }
        };
        let mut file = std::fs::File::open(&path).map_err(io)?;
        file.seek(SeekFrom::Start(range.start)).map_err(io)?;
        let mut out = Vec::new();
        file.take(range.end.saturating_sub(range.start))
            .read_to_end(&mut out)
            .map_err(io)?;
        Ok(Bytes::from(out))
    }
}

/// HTTP(S) fetcher backed by reqwest (native targets, feature `http`).
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
#[derive(Debug, Clone, Default)]
pub struct HttpFetcher {
    client: reqwest::Client,
}

#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl TileFetcher for HttpFetcher {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        let response = self
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| FetchError::Io {
                url: url.clone(),
                message: e.to_string(),
            })?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(FetchError::NotFound(url.clone()));
        }
        if !status.is_success() {
            return Err(FetchError::Status {
                status: status.as_u16(),
                url: url.clone(),
            });
        }
        response.bytes().await.map_err(|e| FetchError::Io {
            url: url.clone(),
            message: e.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a fetcher was asked for, answering not found for every URL.
    #[derive(Default)]
    struct Asked(std::sync::Mutex<Vec<Url>>);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl TileFetcher for Asked {
        async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
            self.0.lock().expect("asked").push(url.clone());
            Err(FetchError::NotFound(url.clone()))
        }
    }

    /// A credential carried in the query is on the URL asked, replaces a
    /// parameter of its name, keeps the others, and is withheld from what
    /// the error and the fetcher's debug print say.
    #[test]
    fn a_query_credential_is_on_the_request_and_nowhere_else() {
        let asked = std::sync::Arc::new(Asked::default());
        let keyed = QueryCredential::new(std::sync::Arc::clone(&asked), "key", "S3CR3T");
        let url = Url::parse("https://tiles.test/3/4/5.png?style=a&key=old").expect("url");
        let error = futures_executor::block_on(keyed.fetch(&url)).expect_err("not found");
        let sent = asked.0.lock().expect("asked")[0].clone();
        let pairs: Vec<(String, String)> = sent
            .query_pairs()
            .map(|(n, v)| (n.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("style".to_owned(), "a".to_owned()),
                ("key".to_owned(), "S3CR3T".to_owned())
            ]
        );
        for said in [error.to_string(), format!("{keyed:?}")] {
            assert!(!said.contains("S3CR3T"), "{said}");
        }
    }

    /// A cookie a server hands out is read by name with its lifetime; a
    /// JSON answer by field with its `expires_in`; anything else is none.
    #[test]
    fn issued_credentials_are_read_from_a_cookie_or_json() {
        use std::time::Duration;
        assert_eq!(
            cookie_credential(
                "STL-Token=abc; Path=/; SameSite=Lax; Max-Age=86399",
                "STL-Token"
            ),
            Some(("abc".into(), Some(Duration::from_secs(86_399))))
        );
        assert_eq!(
            cookie_credential("Visit=abc; Path=/", "Visit"),
            Some(("abc".into(), None))
        );
        assert_eq!(cookie_credential("other=abc; Max-Age=5", "Visit"), None);
        assert_eq!(cookie_credential("Visit=; Max-Age=0", "Visit"), None);
        assert_eq!(
            json_credential(br#"{"token":"abc","expires_in":60}"#, "token"),
            Some(("abc".into(), Some(Duration::from_secs(60))))
        );
        assert_eq!(
            json_credential(br#"{"token":"abc"}"#, "token"),
            Some(("abc".into(), None))
        );
        assert_eq!(json_credential(br#"{"token":""}"#, "token"), None);
        assert_eq!(json_credential(b"<html>", "token"), None);
    }

    /// A credential goes as a bearer token unless another header is named,
    /// and its value never shows in what is printed of it.
    #[test]
    fn a_credential_is_a_header_and_is_never_printed() {
        let bearer = Credential::bearer(" s3cr3t ");
        assert_eq!(bearer.header(), "Authorization");
        assert_eq!(bearer.expose(), "Bearer s3cr3t");
        assert_eq!(Credential::under("authorization", "s3cr3t"), bearer);
        let keyed = Credential::under("X-Api-Key", "s3cr3t");
        assert_eq!(keyed.header(), "X-Api-Key");
        assert_eq!(keyed.expose(), "s3cr3t");
        for printed in [format!("{bearer:?}"), format!("{keyed:?}")] {
            assert!(!printed.contains("s3cr3t"), "{printed}");
        }
        assert_eq!(format!("{keyed:?}"), "Credential(X-Api-Key: <withheld>)");
    }

    /// No value of a query parameter survives in what an error says, and
    /// everything else does.
    #[test]
    fn errors_withhold_query_values() {
        let url = Url::parse("https://tiles.test/v1/a.glb?session=S3CR3T&key=K3Y").expect("url");
        let said = FetchError::Status {
            status: 403,
            url: url.clone(),
        }
        .to_string();
        assert_eq!(
            said,
            "http status 403 for https://tiles.test/v1/a.glb?session=…&key=…"
        );
        let said = FetchError::Io {
            url,
            message: "error sending request for url (https://tiles.test/b.json?key=K3Y)".into(),
        }
        .to_string();
        assert!(!said.contains("K3Y") && !said.contains("S3CR3T"), "{said}");
        assert!(
            said.ends_with("(https://tiles.test/b.json?key=…)"),
            "{said}"
        );
        assert_eq!(redact("no url at all"), "no url at all");
        assert_eq!(
            redact("file:///data/tileset.json and https://x.test/a?flag"),
            "file:///data/tileset.json and https://x.test/a?flag"
        );
    }
    use futures_util::FutureExt;

    #[test]
    fn fs_fetcher_reads_and_misses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tile.glb");
        std::fs::write(&path, b"hello").expect("write");

        let fetcher = FsFetcher;
        let url = Url::from_file_path(&path).expect("url");
        let bytes = fetcher
            .fetch(&url)
            .now_or_never()
            .expect("ready")
            .expect("ok");
        assert_eq!(&bytes[..], b"hello");

        let missing = Url::from_file_path(dir.path().join("nope.glb")).expect("url");
        let err = fetcher.fetch(&missing).now_or_never().expect("ready");
        assert!(matches!(err, Err(FetchError::NotFound(_))));
    }

    #[test]
    fn fs_fetcher_rejects_other_schemes() {
        let fetcher = FsFetcher;
        let url = Url::parse("https://example.com/x.glb").expect("url");
        let err = fetcher.fetch(&url).now_or_never().expect("ready");
        assert!(matches!(err, Err(FetchError::UnsupportedScheme { .. })));
    }
}
