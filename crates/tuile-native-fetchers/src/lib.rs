// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

pub mod template;

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use foyer::{
    BlockEngineConfig, DeviceBuilder, FsDeviceBuilder, HybridCacheBuilder, PsyncIoEngineConfig,
};
use http_cache::FoyerManager;
use http_cache_reqwest::{Cache, CacheMode, HttpCache, HttpCacheOptions};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use tuile_core::fetch::{
    is_retryable_status, Credential, FetchError, Fetched, HttpAnswer, HttpGet, TileFetcher,
};
use tuile_storage_foyer::{ByteCache, CacheRuntime, KeptCache};
use url::Url;

/// Whether a transport failure is worth trying again.
///
/// A timeout, a refused connection or a dropped socket are the ordinary weather
/// of a long render; a malformed URL or a body-decode failure will fail
/// identically forever.
fn is_retryable_transport(error: &reqwest_middleware::Error) -> bool {
    match error {
        reqwest_middleware::Error::Reqwest(e) => e.is_timeout() || e.is_connect() || e.is_request(),
        // A middleware error is NOT "ours rather than the network's" — that
        // reading cost a whole render.
        //
        // The cache middleware wraps the request, so a dropped connection
        // comes back through it, dressed as `Cache error: error sending
        // request for url ...`. Classified as internal, it was never retried:
        // three sockets lost out of six hundred issued at once ended the frame,
        // and the procedural emitted nothing rather than a partial globe —
        // a black image, in a video nobody was going to inspect frame by frame
        // (measured, 2026-09-08).
        //
        // So: look through the chain for the transport error the middleware is
        // carrying and classify that. And when there is none to find, retry
        // anyway. A GET is idempotent, the attempt count is small, and the two
        // ways of being wrong are not comparable — a needless retry costs a
        // round trip, a missing one costs the frame.
        reqwest_middleware::Error::Middleware(e) => e
            .chain()
            .find_map(|source| source.downcast_ref::<reqwest::Error>())
            .is_none_or(|e| e.is_timeout() || e.is_connect() || e.is_request()),
    }
}

/// How hard to try before giving up on a request.
#[derive(Debug, Clone)]
pub struct RetryConfig {
    /// Total attempts, including the first. `Some(1)` disables retrying.
    ///
    /// `None` is **unlimited**: keep trying until the caller's own deadline
    /// stops us. It is not a way to hang — an unbounded retry still sleeps its
    /// backoff between attempts, so the caller's timeout cuts it — but it does
    /// move the bound out of this struct and into whoever set that deadline. A
    /// caller that has none must not ask for it.
    pub attempts: Option<u32>,
    /// Delay before the second attempt; doubles thereafter.
    pub initial_backoff: Duration,
    /// Ceiling on that doubling.
    pub max_backoff: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            // Three attempts covers the single dropped connection and the brief
            // 503 without turning a genuinely dead endpoint into a long wait.
            attempts: Some(3),
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(5),
        }
    }
}

impl RetryConfig {
    /// No retrying — one attempt, and its answer is the answer.
    pub fn none() -> Self {
        Self {
            attempts: Some(1),
            ..Self::default()
        }
    }

    /// For work that is offline, long, and all-or-nothing.
    ///
    /// The default's three attempts are sized for a viewer, where a tile that
    /// will not come is better skipped than waited for: a person is watching,
    /// and the next frame is in sixteen milliseconds. A bake is the opposite on
    /// every count. Nobody is watching, the frame it is resolving must be exact
    /// — a pack with a hole in it is a film with a hole in it — and giving up
    /// throws away everything already baked.
    ///
    /// Measured, 19 September 2026: a two-minute bake died at **frame 2807 of
    /// 2880**, twenty-seven minutes in, on a single `http status 500` for one
    /// imagery tile. The origin was fine moments later. Three attempts spanning
    /// about five seconds were simply not patient enough for a blip.
    ///
    /// Ten attempts doubling to a thirty-second ceiling is just over two
    /// minutes of insistence on one tile — 0,5 + 1 + 2 + 4 + 8 + 16 + 30 + 30 +
    /// 30 secondes. That is nothing against the twenty-seven it protects, and it
    /// is still bounded: an endpoint that is genuinely down still fails, just
    /// not on its first bad second. The fetches are concurrent, so this is the
    /// worst case for the bake as a whole, not per tile.
    pub fn patient() -> Self {
        Self {
            // Unlimited, and the bound moves to the frame.
            //
            // Ten attempts was the first answer and it was the wrong shape: it
            // put a ceiling here, in a struct that knows nothing about how long
            // the work is allowed to take, and that ceiling then contradicted
            // the one that did know. 182 s of budget against a 120 s frame —
            // the chain could never finish, and frame 1 died every time.
            //
            // A bake is all-or-nothing and nobody is watching: there is no
            // number of attempts after which giving up is *better*, because
            // giving up throws away every frame already cooked. So this keeps
            // trying, and the frame's own deadline decides when the shot is
            // genuinely lost. One bound, held by the one place that knows what
            // it is bounding.
            attempts: None,
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
        }
    }

    /// How long to wait before attempt number `attempt` (1-based, so the first
    /// call is for attempt 2), spread by `spread`.
    ///
    /// The spread is *derived from the URL*, not drawn at random. It serves the
    /// same purpose as jitter — a thousand tiles that failed together must not
    /// retry together — while leaving a single request's timing reproducible,
    /// which is what a farm comparing two renders needs.
    /// The longest this profile can spend on one request before giving up,
    /// counting only the waiting.
    ///
    /// **Whoever bounds a frame has to know this number.** A retry profile and a
    /// frame timeout written apart from each other will contradict each other,
    /// and the contradiction is invisible until a tile actually needs its
    /// patience: measured 19 September 2026, `patient()` budgets 121 s of
    /// backoff — 182 s once the spread is counted — against a frame timeout of
    /// exactly 120 s. The retry chain could never finish inside a frame, so one
    /// unlucky tile failed frame 1 of a 2880-frame bake, every time, with no
    /// line in the log to say why.
    ///
    /// The spread is taken at its maximum (+50 %), because a bound that holds
    /// on average is not a bound. What this cannot cover is `Retry-After`: that
    /// delay belongs to the origin and has no ceiling we get to choose.
    pub fn budget(&self) -> Option<Duration> {
        let attempts = self.attempts?;
        Some((1..attempts).map(|a| self.backoff(a, 499)).sum())
    }

    fn backoff(&self, attempt: u32, spread: u64) -> Duration {
        let doublings = attempt.saturating_sub(1).min(16);
        let base = self
            .initial_backoff
            .saturating_mul(1u32 << doublings)
            .min(self.max_backoff);
        // Up to +50%, so waits never bunch on the same millisecond.
        base + base.mul_f64((spread % 500) as f64 / 1000.0)
    }
}

/// A stable per-URL spread, so concurrent retries desynchronise without an RNG.
fn spread_of(url: &Url) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.as_str().hash(&mut hasher);
    hasher.finish()
}

/// `Retry-After`, in seconds or as an HTTP date, when the origin states one.
///
/// Honouring it is not politeness: a 429 retried on our own schedule is how a
/// render farm gets an API key revoked.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    // The date form. Without a date parser in this crate's dependencies we
    // cannot compute the delta, so fall back to the configured backoff rather
    // than guess — treating an unparsed date as "retry now" is the one wrong
    // answer.
    None
}

/// A stable per-user cache directory (`$XDG_CACHE_HOME`, else `~/Library/Caches`
/// on macOS / `~/.cache` elsewhere, else the temp dir), suffixed `tuile`.
/// Persistent across runs — the point of an offline cache.
pub fn default_cache_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("tuile");
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        let mac = home.join("Library/Caches");
        let base = if mac.is_dir() {
            mac
        } else {
            home.join(".cache")
        };
        return base.join("tuile");
    }
    std::env::temp_dir().join("tuile-cache")
}

/// Failure building a [`NativeHttp`] (cache device or HTTP client setup).
#[derive(Debug, thiserror::Error)]
#[error("native fetcher setup: {0}")]
pub struct NativeFetchError(String);

/// Keep-alive connections held per host.
///
/// Public because it is half of a pair: it is the figure a caller's fetch wave
/// should be sized against. Over HTTP/2 this host opens one multiplexed
/// connection and the server's stream limit — commonly 100 to 128 — decides
/// what is really in flight, so a larger wave only builds a queue inside the
/// client. Over HTTP/1.1 this is an *idle* limit rather than a concurrency cap,
/// so a larger wave opens connections that are used once and dropped. Neither
/// buys bandwidth; both cost memory, and the second costs handshakes.
///
/// The bulk path fired 256 against 64, four times over-subscribed.
///
/// 128: a viewer's budget lets up to 128 drape loads fly at once by default
/// (`tuile_budget::BudgetConfig::interactive`), each a mosaic of several
/// imagery requests to one host, so the idle bound must not sit under the
/// quota — under HTTP/1.1 every request past it opens a connection that is
/// closed after one use. Under HTTP/2 the bound costs nothing: one
/// connection carries the streams. The client cannot read the
/// specification's quota (no road leads from the budget to the transport),
/// so the default is the largest quota's.
///
/// A bake's fetch wave is its batch budget's quota (64, under this bound:
/// `tuile_bake`'s `the_fetch_wave_fits_the_connection_pool`); see the
/// `TUILE_FETCHES` knob.
///
/// This is the default; `TUILE_HTTP_IDLE_PER_HOST` overrides what a client
/// actually keeps (see [`connections_per_host`]). The fetch wave stays on this
/// constant whatever that knob says: it is part of a bake's traversal, and a
/// transport setting must not change what a bake selects — raise
/// `TUILE_FETCHES` alongside it when both should move.
pub const CONNECTIONS_PER_HOST: usize = 128;

/// How a connection whose peer stopped answering is found out.
#[derive(Debug, Clone, Copy)]
struct Liveness {
    /// How often an HTTP/2 connection with requests in flight is pinged.
    ping_every: Duration,
    /// How long the ping's answer may take before the connection is dropped.
    ping_timeout: Duration,
    /// The idle time after which the kernel probes a connection (HTTP/1.1
    /// has no ping of its own).
    tcp_keepalive: Duration,
}

/// A dead connection costs its requests fifteen seconds at most, not their
/// whole timeout over and over.
const LIVENESS: Liveness = Liveness {
    ping_every: Duration::from_secs(10),
    ping_timeout: Duration::from_secs(5),
    tcp_keepalive: Duration::from_secs(30),
};

/// `builder`, its connections watched as `l` says.
///
/// An HTTP/2 connection carries every request to its host. One left dead —
/// a phone back from sleep, a change of network, a path that drops packets
/// without a reset — stays in the pool, since a request that times out
/// resets its stream and not the connection: the next request rides the
/// same one and times out in turn, and nothing loads until the kernel gives
/// the socket up, minutes later. The ping finds it out and drops it, and the
/// next request opens another. It runs only while requests are in flight:
/// an idle client sends nothing.
fn watched(builder: reqwest::ClientBuilder, l: Liveness) -> reqwest::ClientBuilder {
    builder
        .http2_keep_alive_interval(l.ping_every)
        .http2_keep_alive_timeout(l.ping_timeout)
        .http2_keep_alive_while_idle(false)
        .tcp_keepalive(l.tcp_keepalive)
}

/// Keep-alive connections a client holds per host: `TUILE_HTTP_IDLE_PER_HOST`
/// when it is a positive number, [`CONNECTIONS_PER_HOST`] otherwise. Read once
/// per process.
pub fn connections_per_host() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        parse_count(
            std::env::var("TUILE_HTTP_IDLE_PER_HOST").ok().as_deref(),
            CONNECTIONS_PER_HOST,
        )
    })
}

/// A positive count from `raw`, or `default` when it is absent, unparsable
/// or zero.
fn parse_count(raw: Option<&str>, default: usize) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

/// Capacities for the hybrid cache backing a [`NativeHttp`].
#[derive(Debug, Clone)]
pub struct CacheConfig {
    /// Directory holding the persistent on-disk cache.
    pub dir: PathBuf,
    /// In-memory tier capacity, bytes (entries weighed by payload size).
    pub memory_bytes: usize,
    /// On-disk tier capacity, bytes.
    pub disk_bytes: usize,
}

impl CacheConfig {
    /// Defaults rooted at `dir`: 256 MiB RAM, 4 GiB disk, each overridable.
    ///
    /// **`TUILE_CACHE_DISK_MB` exists because a disk is not always a disk.**
    /// On Cloud Run the whole filesystem is a tmpfs, so this tier is RAM — but
    /// RAM the process cannot see, cannot weigh and cannot evict, charged
    /// against the container limit all the same. Four gibibytes of it is four
    /// gibibytes the working set does not get, and a bake that has to hold
    /// every tile of a frame at once notices. Where the tier is really backed
    /// by a disk, leave it alone; where it is not, spend the bytes on
    /// `TUILE_CACHE_MEMORY_MB` instead, which foyer bounds exactly.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            memory_bytes: mib("TUILE_CACHE_MEMORY_MB", 256),
            disk_bytes: mib("TUILE_CACHE_DISK_MB", 4096),
        }
    }
}

impl CacheConfig {
    /// Defaults for a phone, rooted at `dir`: 16 MiB RAM, 128 MiB disk, each
    /// overridable as [`CacheConfig::at`]'s are.
    ///
    /// Small, because on a phone this is the *second* cache: the viewer files
    /// every tile in its own store, so what this one keeps is mostly the
    /// services' metadata. Memory is shared with the GPU there and the system
    /// ends the largest applications first, and the disk tier sits in a
    /// directory the system purges when space runs short.
    pub fn handheld(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            memory_bytes: mib("TUILE_CACHE_MEMORY_MB", 16),
            disk_bytes: mib("TUILE_CACHE_DISK_MB", 128),
        }
    }
}

/// A size in mebibytes from the environment, as bytes. Never zero: foyer wants
/// a positive capacity, and a cache of nothing is better asked for by pointing
/// it somewhere small than by tripping an assertion inside the engine.
fn mib(name: &str, default_mib: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default_mib)
        .max(1)
        << 20
}

/// Everything a [`NativeHttp`] needs: where to cache, how long to wait, how
/// hard to try.
///
/// Timeout and retry are configurable because the right answer differs by
/// caller and neither default is safe everywhere. An interactive viewer wants
/// to give up quickly and let the next frame ask again; a farm node rendering
/// one frame for minutes wants to wait, because a tile it abandons does not
/// leave a hole — an ancestor stands in, and the frame is silently coarser than
/// the one rendered on the machine next to it.
#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub cache: CacheConfig,
    /// Ceiling on one attempt, connect through body. `None` waits forever,
    /// which is only ever right when something above imposes its own deadline.
    pub request_timeout: Option<Duration>,
    /// Ceiling on establishing the connection alone. Separate because a
    /// black-holed host is worth abandoning long before a slow-but-live one.
    pub connect_timeout: Option<Duration>,
    pub retry: RetryConfig,
}

impl TransportConfig {
    /// Defaults rooted at `dir`.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self::over(CacheConfig::at(dir))
    }

    /// Default timeouts and retry policy over an already-chosen cache.
    pub fn over(cache: CacheConfig) -> Self {
        Self {
            cache,
            request_timeout: Some(Duration::from_secs(30)),
            connect_timeout: Some(Duration::from_secs(10)),
            retry: RetryConfig::default(),
        }
    }
}

/// Pooled native HTTP transport with a hybrid (memory + disk) browser-style
/// cache. Cheap to clone — clones share the pool and cache.
#[derive(Clone)]
pub struct NativeHttp {
    client: ClientWithMiddleware,
    retry: RetryConfig,
    /// The cache the client reads, on a runtime of its own: the host may let
    /// go of its runtime before the last clone of the transport.
    cache: std::sync::Arc<KeptCache>,
}

impl NativeHttp {
    /// Builds the transport with a persistent cache under `cache_dir` and
    /// default capacities. Must run inside a tokio runtime (foyer is
    /// tokio-native).
    pub async fn new(cache_dir: impl AsRef<Path>) -> Result<Self, NativeFetchError> {
        Self::with_config(CacheConfig::at(cache_dir.as_ref())).await
    }

    /// Builds the transport with a persistent cache in the per-user OS cache
    /// directory ([`default_cache_dir`]). The common case for the apps.
    pub async fn shared() -> Result<Self, NativeFetchError> {
        Self::new(default_cache_dir()).await
    }

    /// Builds the transport with an explicit cache configuration and default
    /// timeouts and retry policy.
    pub async fn with_config(cfg: CacheConfig) -> Result<Self, NativeFetchError> {
        Self::with_transport(TransportConfig::over(cfg)).await
    }

    /// Builds the transport with everything stated explicitly.
    pub async fn with_transport(cfg: TransportConfig) -> Result<Self, NativeFetchError> {
        let cache = build_cache(&cfg.cache).await?;
        let mut builder = watched(reqwest::Client::builder(), LIVENESS)
            .user_agent(concat!("tuile/", env!("CARGO_PKG_VERSION")))
            // Saturate the fiber: keep many keep-alive connections per host so
            // parallel tile/imagery requests don't serialize on the pool —
            // fewer and every wave pays reconnects between bursts.
            .pool_max_idle_per_host(connections_per_host())
            .cookie_store(true);
        if let Some(timeout) = cfg.request_timeout {
            builder = builder.timeout(timeout);
        }
        if let Some(timeout) = cfg.connect_timeout {
            builder = builder.connect_timeout(timeout);
        }
        let reqwest_client = builder
            .build()
            .map_err(|e| NativeFetchError(e.to_string()))?;
        let client = ClientBuilder::new(reqwest_client)
            .with(Cache(HttpCache {
                // Immutable tiles: store regardless of headers (offline reuse).
                mode: CacheMode::ForceCache,
                manager: FoyerManager::new(ByteCache::clone(&cache)),
                options: HttpCacheOptions::default(),
            }))
            .build();
        Ok(Self {
            client,
            retry: cfg.retry,
            cache,
        })
    }

    /// Writes the cache down and closes it, for every clone: later requests
    /// go to the origin. Awaited, what was fetched is there for the next
    /// transport opened on the same directory; a transport merely dropped does
    /// the same in the background, and a process that ends first loses it.
    pub async fn close(&self) -> Result<(), NativeFetchError> {
        self.cache
            .close()
            .await
            .map_err(|e| NativeFetchError(e.to_string()))
    }

    /// One GET through the middleware (pool + cache). Token-bearing endpoint
    /// calls bypass the cache, and so does what the caller asked `fresh`.
    async fn get_once(
        &self,
        url: &Url,
        credential: Option<&Credential>,
        fresh: bool,
    ) -> Result<reqwest::Response, reqwest_middleware::Error> {
        let mut req = self.client.get(url.clone());
        if let Some(credential) = credential {
            req = req.header(credential.header(), credential.expose());
        }
        if fresh {
            req = req.with_extension(CacheMode::NoStore);
        }
        req.send().await
    }

    /// A GET, retried per the configured policy.
    ///
    /// Retrying lives here rather than in the callers so both seams —
    /// [`HttpGet`] and [`TileFetcher`] — get it, and so the decision of what is
    /// worth retrying is made once. Callers still see a single response and
    /// classify its status as they always did.
    async fn get(
        &self,
        url: &Url,
        credential: Option<&Credential>,
        fresh: bool,
    ) -> Result<reqwest::Response, reqwest_middleware::Error> {
        let spread = spread_of(url);
        let mut attempt = 1;
        loop {
            let outcome = self.get_once(url, credential, fresh).await;
            let last = self.retry.attempts.is_some_and(|max| attempt >= max);

            let wait = match &outcome {
                Ok(response) => {
                    let status = response.status().as_u16();
                    if !is_retryable_status(status) {
                        return outcome;
                    }
                    let url = tuile_core::fetch::redact(url.as_str());
                    tracing::warn!(%url, status, attempt, "retryable status");
                    // The origin's own pacing wins over ours when it states one.
                    retry_after(response.headers())
                        .unwrap_or_else(|| self.retry.backoff(attempt, spread))
                }
                Err(error) => {
                    if !is_retryable_transport(error) {
                        return outcome;
                    }
                    let (url, error) = (
                        tuile_core::fetch::redact(url.as_str()),
                        tuile_core::fetch::redact(&error.to_string()),
                    );
                    tracing::warn!(%url, attempt, %error, "retryable transport failure");
                    self.retry.backoff(attempt, spread)
                }
            };

            if last {
                // Out of attempts: hand back whatever the last one said, so the
                // caller reports the real status or error rather than a
                // synthesised "gave up".
                return outcome;
            }
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }
}

#[async_trait]
impl HttpGet for NativeHttp {
    async fn get(&self, url: &Url, bearer: Option<&str>) -> Result<HttpAnswer, FetchError> {
        self.bearer_get(url, bearer, false).await
    }

    async fn get_fresh(&self, url: &Url, bearer: Option<&str>) -> Result<HttpAnswer, FetchError> {
        self.bearer_get(url, bearer, true).await
    }
}

impl NativeHttp {
    /// A GET carrying a bearer token, for the [`HttpGet`] seam: a service's
    /// API, which answers a status the caller reads.
    async fn bearer_get(
        &self,
        url: &Url,
        bearer: Option<&str>,
        fresh: bool,
    ) -> Result<HttpAnswer, FetchError> {
        let io = |e: &dyn std::fmt::Display| FetchError::Io {
            url: url.clone(),
            message: e.to_string(),
        };
        let asked = Asked::now(url);
        let credential = bearer.map(Credential::bearer);
        // An answer to a service's API asked for **under a credential** is
        // never kept. Such an answer hands out short-lived credentials of
        // its own — an endpoint with its asset token, a root with the
        // session its content is fetched under — and a cache that kept one
        // would serve it long after it expired, every request made under it
        // refused.
        //
        // The rule is the credential on an API call, not the host: naming
        // the host would put a service's name in the engine, and would miss
        // the next service that does the same. A *tile* asked under a
        // credential is kept, as it always was: it goes out through
        // `fetch_tile_with`, not through here.
        let keep_nothing = fresh || credential.is_some();
        let response = match NativeHttp::get(self, url, credential.as_ref(), keep_nothing).await {
            Ok(response) => response,
            Err(e) => {
                asked.failed();
                return Err(io(&e));
            }
        };
        let status = response.status().as_u16();
        let max_age = max_age(response.headers());
        let answer = Answer::of(&response);
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(e) => {
                asked.failed();
                return Err(io(&e));
            }
        };
        asked.answered(answer, &body);
        Ok(HttpAnswer {
            status,
            body,
            max_age,
        })
    }
}

#[async_trait]
impl TileFetcher for NativeHttp {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        self.fetch_cacheable(url).await.map(|fetched| fetched.value)
    }

    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError> {
        self.fetch_tile(url, None).await
    }

    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        self.fetch_part(url, None, range).await
    }
}

/// A [`NativeHttp`] that sends a [`Credential`] with every tile it asks
/// for: a tile server that wants one. The same pool and cache as the
/// transport it was made from; the credential is never printed.
#[derive(Clone)]
pub struct CredentialedHttp {
    http: NativeHttp,
    credential: Credential,
}

impl std::fmt::Debug for CredentialedHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialedHttp")
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

impl NativeHttp {
    /// This transport, sending `credential` with every tile it fetches.
    pub fn with_credential(&self, credential: Credential) -> CredentialedHttp {
        CredentialedHttp {
            http: self.clone(),
            credential,
        }
    }
}

#[async_trait]
impl TileFetcher for CredentialedHttp {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError> {
        self.fetch_cacheable(url).await.map(|fetched| fetched.value)
    }

    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError> {
        self.http.fetch_tile(url, Some(&self.credential)).await
    }

    async fn fetch_range(
        &self,
        url: &Url,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        self.http
            .fetch_part(url, Some(&self.credential), range)
            .await
    }
}

impl NativeHttp {
    /// The bytes `range` of the file at `url`, asked with a `Range`
    /// header, past the HTTP cache (a part is not the file the cache would
    /// hold), retried as a tile is. A server that answers the whole file
    /// instead of the part is refused before its body is read: a file read
    /// by parts may be gigabytes.
    async fn fetch_part(
        &self,
        url: &Url,
        credential: Option<&Credential>,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes, FetchError> {
        let io = |message: String| FetchError::Io {
            url: url.clone(),
            message,
        };
        let mut attempt = 1;
        let response = loop {
            let mut req = self
                .client
                .get(url.clone())
                .header(
                    reqwest::header::RANGE,
                    tuile_core::fetch::range_header(&range),
                )
                .with_extension(CacheMode::NoStore);
            if let Some(credential) = credential {
                req = req.header(credential.header(), credential.expose());
            }
            let outcome = req.send().await;
            let retry = match &outcome {
                Ok(r) => is_retryable_status(r.status().as_u16()),
                Err(e) => is_retryable_transport(e),
            };
            let last = self.retry.attempts.is_some_and(|max| attempt >= max);
            if !retry || last {
                break outcome.map_err(|e| io(e.to_string()))?;
            }
            tokio::time::sleep(self.retry.backoff(attempt, spread_of(url))).await;
            attempt += 1;
        };
        match response.status().as_u16() {
            206 => response.bytes().await.map_err(|e| io(e.to_string())),
            404 => Err(FetchError::NotFound(url.clone())),
            200 => Err(io(
                "the server answered the whole file, not the part asked".into()
            )),
            status => Err(FetchError::Status {
                status,
                url: url.clone(),
            }),
        }
    }
}

impl NativeHttp {
    /// One tile asked with `credential`: a 404 is [`FetchError::NotFound`],
    /// a refusal [`FetchError::Status`] — what a renewing caller needs to
    /// tell a credential that ran out from a tile that is not there.
    pub async fn fetch_tile_with(
        &self,
        url: &Url,
        credential: &Credential,
    ) -> Result<Fetched<Bytes>, FetchError> {
        self.fetch_tile(url, Some(credential)).await
    }

    /// One tile: a 404 is [`FetchError::NotFound`], the origin saying it has
    /// no such tile.
    async fn fetch_tile(
        &self,
        url: &Url,
        credential: Option<&Credential>,
    ) -> Result<Fetched<Bytes>, FetchError> {
        let asked = Asked::now(url);
        let response = match NativeHttp::get(self, url, credential, false).await {
            Ok(response) => response,
            Err(e) => {
                asked.failed();
                return Err(FetchError::Io {
                    url: url.clone(),
                    message: e.to_string(),
                });
            }
        };
        let status = response.status();
        let answer = Answer::of(&response);
        if !status.is_success() {
            asked.answered(answer, &[]);
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(FetchError::NotFound(url.clone()));
            }
            return Err(FetchError::Status {
                status: status.as_u16(),
                url: url.clone(),
            });
        }
        let ttl = max_age(response.headers());
        let value = match response.bytes().await {
            Ok(value) => value,
            Err(e) => {
                asked.failed();
                return Err(FetchError::Io {
                    url: url.clone(),
                    message: e.to_string(),
                });
            }
        };
        asked.answered(answer, &value);
        Ok(Fetched { value, ttl })
    }
}

/// Where a tile server hands its credential out: a URL whose answer carries
/// it, as a cookie (`Set-Cookie: <name>=<value>; Max-Age=<seconds>`) or as a
/// field of a JSON object (`{"<field>": "<value>", "expires_in": <seconds>}`).
///
/// Asked afresh every time: never from a cache, and with no cookie jar — a
/// jar would send the old value back, and a server may then answer without
/// a new one. The value is returned, never printed or kept.
#[derive(Clone)]
pub struct CredentialIssuer {
    client: reqwest::Client,
    url: Url,
    answer: IssuedAs,
}

/// How an issuer's answer carries the credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssuedAs {
    /// The cookie of this name.
    Cookie(String),
    /// This field of a JSON object, with `expires_in` in seconds if stated.
    Json(String),
}

impl std::fmt::Debug for CredentialIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialIssuer")
            .field("url", &tuile_core::fetch::redact(self.url.as_str()))
            .field("answer", &self.answer)
            .finish()
    }
}

impl CredentialIssuer {
    pub fn new(url: Url, answer: IssuedAs) -> Result<Self, NativeFetchError> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("tuile/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| NativeFetchError(e.to_string()))?;
        Ok(Self {
            client,
            url,
            answer,
        })
    }

    /// A fresh value and how long it is good for when the answer says so —
    /// or the sentence that says why there is none, with no value in it.
    pub async fn obtain(&self) -> Result<(String, Option<Duration>), String> {
        let at = tuile_core::fetch::redact(self.url.as_str());
        let response = self
            .client
            .get(self.url.clone())
            .send()
            .await
            .map_err(|e| format!("{at}: {}", tuile_core::fetch::redact(&e.to_string())))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("{at} answered {}", status.as_u16()));
        }
        match &self.answer {
            IssuedAs::Cookie(name) => response
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|v| tuile_core::fetch::cookie_credential(v, name))
                .ok_or_else(|| format!("{at} set no cookie {name:?}")),
            IssuedAs::Json(field) => {
                let body = response
                    .bytes()
                    .await
                    .map_err(|e| format!("{at}: {}", tuile_core::fetch::redact(&e.to_string())))?;
                tuile_core::fetch::json_credential(&body, field)
                    .ok_or_else(|| format!("{at} gave no {field:?}"))
            }
        }
    }
}

/// What fetching a tile over HTTP costs, by where it came from — this
/// transport's cache, or `upstream`, the origin — under the names the tile
/// store records its own places under (`tuile_tile_server::fetched`):
///
/// - `tuile_tiles_fetch_seconds{source, kind}`: the request, retries and body
///   included, under the place that answered it;
/// - `tuile_tiles_fetch_total{source, kind, outcome}`: `hit`; `absent`, a 404
///   or an empty body — how an origin says it has no such tile; `error`,
///   any other status or a transport failure, counted upstream; and `miss`
///   for the cache when upstream answered instead, whose lookup is in
///   upstream's time;
/// - `tuile_tiles_fetch_bytes_total{source, kind}`: the bodies of the hits.
///
/// Only tiles are recorded: a request whose address or answer says neither
/// a mesh nor an image — an endpoint, a layer's description — is not.
struct Asked {
    started: std::time::Instant,
    kind: Option<&'static str>,
}

/// Where a response came from and what it said, read off it before its body
/// is.
struct Answer {
    from_cache: bool,
    status: u16,
    kind: Option<&'static str>,
}

impl Answer {
    fn of(response: &reqwest::Response) -> Self {
        let headers = response.headers();
        let content = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let kind = if content.starts_with("image/") {
            Some("texture")
        } else if content.contains("quantized-mesh") {
            Some("mesh")
        } else {
            None
        };
        Self {
            from_cache: headers
                .get(http_cache::XCACHE)
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"HIT")),
            status: response.status().as_u16(),
            kind,
        }
    }
}

impl Asked {
    fn now(url: &Url) -> Self {
        let path = url.path().to_ascii_lowercase();
        let kind = if path.ends_with(".terrain") {
            Some("mesh")
        } else if [".jpeg", ".jpg", ".png", ".webp", ".avif"]
            .iter()
            .any(|ext| path.ends_with(ext))
        {
            Some("texture")
        } else {
            None
        };
        Self {
            started: std::time::Instant::now(),
            kind,
        }
    }

    fn record(kind: &'static str, source: &'static str, outcome: &'static str) {
        metrics::counter!(
            "tuile_tiles_fetch_total",
            "source" => source,
            "kind" => kind,
            "outcome" => outcome
        )
        .increment(1);
    }

    /// The origin could not be reached, or its body read.
    fn failed(self) {
        let Some(kind) = self.kind else {
            return;
        };
        metrics::histogram!("tuile_tiles_fetch_seconds", "source" => "upstream", "kind" => kind)
            .record(self.started.elapsed().as_secs_f64());
        Self::record(kind, "upstream", "error");
    }

    fn answered(self, answer: Answer, body: &[u8]) {
        let Some(kind) = self.kind.or(answer.kind) else {
            return;
        };
        let source = if answer.from_cache {
            "cache"
        } else {
            Self::record(kind, "cache", "miss");
            "upstream"
        };
        let outcome = match answer.status {
            200..=299 if body.is_empty() => "absent",
            200..=299 => "hit",
            404 => "absent",
            _ => "error",
        };
        metrics::histogram!("tuile_tiles_fetch_seconds", "source" => source, "kind" => kind)
            .record(self.started.elapsed().as_secs_f64());
        Self::record(kind, source, outcome);
        if outcome == "hit" {
            metrics::counter!("tuile_tiles_fetch_bytes_total", "source" => source, "kind" => kind)
                .increment(body.len() as u64);
        }
    }
}

/// `Cache-Control: max-age=<seconds>`, when the response states one.
///
/// Only `max-age` is read, and only to be passed on to whatever stores the
/// body. Full HTTP freshness — `Expires`, `s-maxage`, revalidation — is the
/// middleware's job one layer down; duplicating it here would be a second,
/// disagreeing implementation. `no-store` and `no-cache` are honoured by
/// returning nothing, so a response the origin marked uncacheable never
/// arrives with a lifetime attached.
fn max_age(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let directives = headers
        .get(reqwest::header::CACHE_CONTROL)?
        .to_str()
        .ok()?
        .to_ascii_lowercase();
    if directives
        .split(',')
        .any(|d| matches!(d.trim(), "no-store" | "no-cache"))
    {
        return None;
    }
    directives.split(',').find_map(|directive| {
        let seconds = directive.trim().strip_prefix("max-age=")?;
        seconds.trim().parse().ok().map(Duration::from_secs)
    })
}

/// Assembles the foyer hybrid cache: a payload-weighed, bounded memory tier in
/// front of a persistent on-disk block store.
async fn build_cache(cfg: &CacheConfig) -> Result<std::sync::Arc<KeptCache>, NativeFetchError> {
    std::fs::create_dir_all(&cfg.dir).map_err(|e| NativeFetchError(e.to_string()))?;
    let device = FsDeviceBuilder::new(&cfg.dir)
        .with_capacity(cfg.disk_bytes)
        .build()
        .map_err(|e| NativeFetchError(e.to_string()))?;
    let runtime = CacheRuntime::like_the_hosts().map_err(|e| NativeFetchError(e.to_string()))?;
    let cache = HybridCacheBuilder::new()
        .memory(cfg.memory_bytes)
        // Capacity is in bytes: weigh each entry by its payload length.
        .with_weighter(|_k: &String, v: &Vec<u8>| v.len())
        .storage()
        .with_io_engine_config(PsyncIoEngineConfig::new())
        .with_engine_config(BlockEngineConfig::new(device))
        .with_spawner(runtime.spawner())
        .build()
        .await
        .map_err(|e| NativeFetchError(e.to_string()))?;
    Ok(std::sync::Arc::new(runtime.keep(cache)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An HTTP/2 origin (cleartext, prior knowledge) on a local port whose
    /// first connection stops answering — its requests, its pings — once
    /// `freeze` is sent, and stays open; the connections after it answer.
    /// Returns its URL, the count of connections accepted, and `freeze`.
    async fn freezing_origin() -> (
        Url,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        use std::sync::atomic::Ordering;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let at = listener.local_addr().expect("address");
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = accepted.clone();
        let (freeze, frozen) = tokio::sync::oneshot::channel::<()>();
        let mut frozen = Some(frozen);
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                counted.fetch_add(1, Ordering::SeqCst);
                let mut frozen = frozen.take();
                tokio::spawn(async move {
                    let Ok(mut conn) = h2::server::handshake(socket).await else {
                        return;
                    };
                    loop {
                        let next = match frozen.as_mut() {
                            Some(f) => tokio::select! {
                                r = conn.accept() => r,
                                // Held, never polled again: no answer, no
                                // ping acknowledged, no close.
                                _ = f => return std::future::pending().await,
                            },
                            None => conn.accept().await,
                        };
                        let Some(Ok((_, mut respond))) = next else {
                            return;
                        };
                        let answer = http::Response::builder().status(200).body(());
                        let Ok(answer) = answer else { return };
                        if let Ok(mut body) = respond.send_response(answer, false) {
                            let _ = body.send_data(Bytes::from_static(b"a tile"), true);
                        }
                    }
                });
            }
        });
        let url = Url::parse(&format!("http://{at}/tile")).expect("url");
        (url, accepted, freeze)
    }

    /// Three requests to an origin whose connection dies after the first:
    /// whether each was answered.
    async fn three_requests(client: &reqwest::Client) -> ([bool; 3], usize) {
        let (url, accepted, freeze) = freezing_origin().await;
        let ask = || async { client.get(url.clone()).send().await.is_ok() };
        let first = ask().await;
        freeze.send(()).expect("the origin runs");
        let second = ask().await;
        let third = ask().await;
        let n = accepted.load(std::sync::atomic::Ordering::SeqCst);
        ([first, second, third], n)
    }

    /// The fault the watch is for: without it, a request that times out on a
    /// dead HTTP/2 connection leaves the connection in the pool, and the
    /// next request rides it and times out too.
    #[tokio::test(flavor = "current_thread")]
    async fn a_dead_http2_connection_unwatched_takes_every_request() {
        let client = reqwest::Client::builder()
            .http2_prior_knowledge()
            .timeout(Duration::from_millis(400))
            .build()
            .expect("client");
        let (answered, connections) = three_requests(&client).await;
        assert_eq!(answered, [true, false, false]);
        assert_eq!(connections, 1, "the dead connection is the only one");
    }

    /// Watched, the dead connection is dropped within the ping's interval
    /// and timeout — long before the request's own timeout — and the next
    /// request opens another.
    #[tokio::test(flavor = "current_thread")]
    async fn a_dead_http2_connection_is_dropped_and_the_next_request_answered() {
        let quick = Liveness {
            ping_every: Duration::from_millis(100),
            ping_timeout: Duration::from_millis(100),
            tcp_keepalive: LIVENESS.tcp_keepalive,
        };
        let client = watched(reqwest::Client::builder(), quick)
            .http2_prior_knowledge()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("client");
        let started = std::time::Instant::now();
        let (answered, connections) = three_requests(&client).await;
        assert_eq!(answered, [true, false, true]);
        assert_eq!(connections, 2, "a new connection after the dead one");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the request on the dead connection ended with it, not at its timeout"
        );
    }

    /// An origin on a local port: each path answers as its name says, once
    /// a connection, and is counted.
    async fn origin() -> (Url, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let at = listener.local_addr().expect("address");
        let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = served.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    let path = request.split(' ').nth(1).unwrap_or("/").to_string();
                    let lower = request.to_ascii_lowercase();
                    let keyed = lower.contains("\r\nx-api-key: s3cr3t\r\n");
                    let (status, kind, body): (&str, &str, &[u8]) = match path.as_str() {
                        "/a.png" => ("200 OK", "image/png", b"an image"),
                        "/guarded.png" if keyed => ("200 OK", "image/png", b"for the key"),
                        "/guarded.png" => ("401 Unauthorized", "text/plain", b""),
                        "/guarded-none.png" if keyed => ("404 Not Found", "text/plain", b""),
                        "/visit" => ("200 OK", "text/html", b"<html>"),
                        "/visit.json" => (
                            "200 OK",
                            "application/json",
                            br#"{"token":"v2","expires_in":30}"#,
                        ),
                        "/down" => ("503 Service Unavailable", "text/plain", b""),
                        "/1/2/3.terrain" => (
                            "200 OK",
                            "application/vnd.quantized-mesh",
                            b"a terrain tile",
                        ),
                        "/empty.jpeg" => ("200 OK", "image/jpeg", b""),
                        "/layer.json" => ("200 OK", "application/json", b"{}"),
                        _ => ("404 Not Found", "text/plain", b""),
                    };
                    let cookie = if path == "/visit" {
                        "set-cookie: country=fr; Path=/\r\n\
                         set-cookie: Visit=v1; Path=/; SameSite=Lax; Max-Age=60\r\n"
                    } else {
                        ""
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\n{cookie}\
                         cache-control: max-age=3600\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (Url::parse(&format!("http://{at}/")).expect("url"), served)
    }

    /// A tile server that asks for a credential is sent it, under the
    /// header it names; the same transport without it is refused; a tile it
    /// does not have is an absence; and the credential is never printed.
    #[tokio::test(flavor = "current_thread")]
    async fn a_credential_goes_with_every_tile_and_is_never_printed() {
        let dir = tempfile::tempdir().expect("dir");
        let http = NativeHttp::with_transport(TransportConfig::over(CacheConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 16 << 20,
            disk_bytes: 64 << 20,
        }))
        .await
        .expect("transport");
        let (base, _) = origin().await;
        let at = |path: &str| base.join(path).expect("url");
        let refused = http.fetch_cacheable(&at("guarded.png")).await;
        assert!(
            matches!(refused, Err(FetchError::Status { status: 401, .. })),
            "{refused:?}"
        );
        let keyed = http.with_credential(Credential::under("X-Api-Key", "s3cr3t"));
        let tile = keyed
            .fetch_cacheable(&at("guarded.png"))
            .await
            .expect("let in");
        assert_eq!(tile.value.as_ref(), b"for the key");
        assert!(matches!(
            keyed.fetch_cacheable(&at("guarded-none.png")).await,
            Err(FetchError::NotFound(_))
        ));
        assert!(!format!("{keyed:?}").contains("s3cr3t"));
    }

    /// An issuer hands its credential out as a cookie or as JSON, with the
    /// lifetime it states, asked afresh each time; one that is down says so
    /// without a value.
    #[tokio::test(flavor = "current_thread")]
    async fn an_issuer_hands_out_a_credential() {
        let (base, served) = origin().await;
        let at = |path: &str| base.join(path).expect("url");
        let cookie =
            CredentialIssuer::new(at("visit"), IssuedAs::Cookie("Visit".into())).expect("issuer");
        for _ in 0..2 {
            assert_eq!(
                cookie.obtain().await,
                Ok(("v1".into(), Some(Duration::from_secs(60))))
            );
        }
        assert_eq!(
            served.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "never cached"
        );
        let json = CredentialIssuer::new(at("visit.json"), IssuedAs::Json("token".into()))
            .expect("issuer");
        assert_eq!(
            json.obtain().await,
            Ok(("v2".into(), Some(Duration::from_secs(30))))
        );
        let missing =
            CredentialIssuer::new(at("visit"), IssuedAs::Cookie("Other".into())).expect("issuer");
        assert!(missing.obtain().await.is_err());
        let down =
            CredentialIssuer::new(at("down"), IssuedAs::Cookie("Visit".into())).expect("issuer");
        let e = down.obtain().await.expect_err("down");
        assert!(e.contains("503"), "{e}");
    }

    /// A tile fetched twice comes from upstream, then from the cache — and
    /// each is recorded so: under its source and its kind, timed, its bytes
    /// counted, its cache's miss counted when upstream answered. A 404 and
    /// an empty body are absences; a request for anything but a tile is
    /// not recorded.
    #[tokio::test(flavor = "current_thread")]
    async fn a_tile_s_fetch_is_recorded_under_the_place_that_answered() {
        use metrics_util::debugging::{DebugValue, DebuggingRecorder};
        let recorder: &'static DebuggingRecorder = Box::leak(Box::new(DebuggingRecorder::new()));
        let snapshotter = recorder.snapshotter();
        let _set = metrics::set_default_local_recorder(recorder);
        let dir = tempfile::tempdir().expect("dir");
        let http = NativeHttp::with_transport(TransportConfig::over(CacheConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 16 << 20,
            disk_bytes: 64 << 20,
        }))
        .await
        .expect("transport");
        let (base, served) = origin().await;
        let at = |path: &str| base.join(path).expect("url");

        let image = http.fetch_cacheable(&at("a.png")).await.expect("image");
        let again = http.fetch_cacheable(&at("a.png")).await.expect("cached");
        assert_eq!(
            (image.value.as_ref(), again.value.as_ref()),
            (&b"an image"[..], &b"an image"[..])
        );
        assert_eq!(
            served.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the second from the cache"
        );
        let mesh = HttpGet::get(&http, &at("1/2/3.terrain"), None)
            .await
            .expect("mesh");
        assert_eq!(mesh.body.as_ref(), b"a terrain tile");
        assert!(matches!(
            http.fetch_cacheable(&at("none.png")).await,
            Err(FetchError::NotFound(_))
        ));
        let empty = http
            .fetch_cacheable(&at("empty.jpeg"))
            .await
            .expect("empty");
        assert!(empty.value.is_empty());
        http.fetch(&at("layer.json")).await.expect("not a tile");

        let mut counters = std::collections::HashMap::new();
        let mut timed = std::collections::HashMap::new();
        for (key, _, _, value) in snapshotter.snapshot().into_vec() {
            let key = key.key().clone();
            let label = |name: &str| {
                key.labels()
                    .find(|l| l.key() == name)
                    .map(|l| l.value().to_string())
                    .unwrap_or_default()
            };
            let id = (
                key.name().to_string(),
                label("source"),
                label("kind"),
                label("outcome"),
            );
            match value {
                DebugValue::Counter(n) => *counters.entry(id).or_insert(0) += n,
                DebugValue::Histogram(v) => *timed.entry(id).or_insert(0) += v.len() as u64,
                DebugValue::Gauge(_) => {}
            }
        }
        let count = |name: &str, source: &str, kind: &str, outcome: &str| {
            counters
                .get(&(name.into(), source.into(), kind.into(), outcome.into()))
                .copied()
                .unwrap_or(0)
        };
        let fetches =
            |source, kind, outcome| count("tuile_tiles_fetch_total", source, kind, outcome);
        let seconds = |source: &str, kind: &str| {
            timed
                .get(&(
                    "tuile_tiles_fetch_seconds".into(),
                    source.into(),
                    kind.into(),
                    String::new(),
                ))
                .copied()
                .unwrap_or(0)
        };
        assert_eq!(fetches("upstream", "texture", "hit"), 1);
        assert_eq!(fetches("cache", "texture", "hit"), 1);
        assert_eq!(
            fetches("cache", "texture", "miss"),
            3,
            "the image, the 404, the empty one"
        );
        assert_eq!(
            fetches("upstream", "texture", "absent"),
            2,
            "the 404 and the empty body"
        );
        assert_eq!(fetches("upstream", "mesh", "hit"), 1);
        assert_eq!(fetches("cache", "mesh", "miss"), 1);
        assert_eq!(
            (seconds("upstream", "texture"), seconds("cache", "texture")),
            (3, 1)
        );
        assert_eq!(seconds("upstream", "mesh"), 1);
        assert_eq!(
            count("tuile_tiles_fetch_bytes_total", "upstream", "texture", ""),
            8
        );
        assert_eq!(
            count("tuile_tiles_fetch_bytes_total", "cache", "texture", ""),
            8
        );
        assert_eq!(
            count("tuile_tiles_fetch_bytes_total", "upstream", "mesh", ""),
            14
        );
        let recorded: u64 = counters
            .iter()
            .filter(|((name, ..), _)| name == "tuile_tiles_fetch_total")
            .map(|(_, n)| n)
            .sum();
        assert_eq!(recorded, 9, "nothing else, and not the description");
    }

    /// What is asked fresh goes to the origin every time and leaves nothing
    /// behind it, even with a lifetime stated; the same address asked the
    /// ordinary way is then kept, and answered from the cache.
    #[tokio::test(flavor = "current_thread")]
    async fn a_fresh_request_is_never_answered_from_the_cache() {
        let dir = tempfile::tempdir().expect("dir");
        let http = NativeHttp::with_transport(TransportConfig::over(CacheConfig {
            dir: dir.path().to_path_buf(),
            memory_bytes: 16 << 20,
            disk_bytes: 64 << 20,
        }))
        .await
        .expect("transport");
        let (base, served) = origin().await;
        let root = base.join("layer.json").expect("url");
        let hits = || served.load(std::sync::atomic::Ordering::SeqCst);
        for _ in 0..2 {
            let r = HttpGet::get_fresh(&http, &root, None).await.expect("fresh");
            assert_eq!(r.body.as_ref(), b"{}");
        }
        assert_eq!(hits(), 2, "both from the origin");
        HttpGet::get(&http, &root, None).await.expect("ordinary");
        assert_eq!(hits(), 3, "the fresh ones left nothing in the cache");
        HttpGet::get(&http, &root, None).await.expect("cached");
        assert_eq!(hits(), 3, "the ordinary one was kept");
    }

    /// **A transport outlives the runtime it was opened on**: that runtime
    /// dropped first, as an application on its way out does, the cache still
    /// closes and still writes down what was fetched.
    #[test]
    fn a_cache_is_written_down_after_the_hosts_runtime_is_gone() {
        let dir = tempfile::tempdir().expect("dir");
        let config = || {
            TransportConfig::over(CacheConfig {
                dir: dir.path().to_path_buf(),
                memory_bytes: 16 << 20,
                disk_bytes: 64 << 20,
            })
        };
        let runtime = || tokio::runtime::Runtime::new().expect("a runtime");
        let (host, after) = (runtime(), runtime());
        let (base, served) = after.block_on(origin());
        let url = base.join("layer.json").expect("url");
        let hits = || served.load(std::sync::atomic::Ordering::SeqCst);

        let http = host.block_on(NativeHttp::with_transport(config()));
        let http = http.expect("transport");
        host.block_on(HttpGet::get(&http, &url, None))
            .expect("fetched");
        assert_eq!(hits(), 1);
        drop(host);
        after.block_on(http.close()).expect("closed");
        drop(http);

        let next = after.block_on(NativeHttp::with_transport(config()));
        let next = next.expect("transport");
        after
            .block_on(HttpGet::get(&next, &url, None))
            .expect("cached");
        assert_eq!(hits(), 1, "answered from the disk");
    }

    #[test]
    fn a_count_falls_back_to_its_default_unless_set_to_a_positive_number() {
        assert_eq!(parse_count(None, 64), 64);
        assert_eq!(parse_count(Some("many"), 64), 64);
        assert_eq!(parse_count(Some("0"), 64), 64);
        assert_eq!(parse_count(Some("-1"), 64), 64);
        assert_eq!(parse_count(Some("128"), 64), 128);
    }

    /// A phone's transport cache is a fraction of a desktop's in both tiers,
    /// and still above the disk tier's smallest workable size (one 16 MiB
    /// block is not a cache).
    #[test]
    fn a_phones_cache_is_small_but_workable() {
        if std::env::var_os("TUILE_CACHE_MEMORY_MB").is_some()
            || std::env::var_os("TUILE_CACHE_DISK_MB").is_some()
        {
            return;
        }
        let (phone, desk) = (CacheConfig::handheld("/c"), CacheConfig::at("/c"));
        assert!(phone.memory_bytes * 8 <= desk.memory_bytes);
        assert!(phone.disk_bytes * 16 <= desk.disk_bytes);
        assert!(phone.disk_bytes >= 64 << 20);
    }
    use reqwest::header::{HeaderMap, HeaderValue, CACHE_CONTROL};

    fn headers(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CACHE_CONTROL, HeaderValue::from_str(value).expect("header"));
        h
    }

    /// The exact shape that ended a 48-frame render: a dropped connection,
    /// wrapped by the cache middleware, reported as a middleware error.
    #[test]
    fn a_dropped_connection_wearing_the_cache_s_coat_is_retried() {
        let error = reqwest_middleware::Error::Middleware(anyhow::anyhow!(
            "Cache error: error sending request for url \
             (https://ecn.t2.tiles.virtualearth.net/tiles/a111.jpeg)"
        ));
        assert!(
            is_retryable_transport(&error),
            "a transport failure is a transport failure whoever hands it over"
        );
    }

    #[test]
    fn a_middleware_error_carrying_a_connect_failure_is_retried() {
        // A real reqwest error, made by connecting to a port nothing listens
        // on — no network, no fixture, and genuinely the variant we classify.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let inner = runtime.block_on(async {
            reqwest::Client::new()
                .get("http://127.0.0.1:1/")
                .send()
                .await
                .expect_err("nothing listens on port 1")
        });
        assert!(inner.is_connect(), "the fixture must be a connect error");
        assert!(is_retryable_transport(&reqwest_middleware::Error::Reqwest(
            inner
        )));
    }

    #[test]
    fn an_unrecognisable_middleware_error_is_retried_anyway() {
        // Fail open: a GET is idempotent, and a needless round trip is not
        // comparable to a lost frame.
        let error = reqwest_middleware::Error::Middleware(anyhow::anyhow!("cache is on fire"));
        assert!(is_retryable_transport(&error));
    }

    #[test]
    fn max_age_is_read_from_cache_control() {
        assert_eq!(
            max_age(&headers("max-age=3600")),
            Some(Duration::from_secs(3600))
        );
    }

    #[test]
    fn max_age_survives_company_and_casing() {
        assert_eq!(
            max_age(&headers("public, MAX-AGE=60, immutable")),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn an_uncacheable_response_states_no_lifetime() {
        // Even alongside a max-age: the store must not be handed a lifetime
        // for a body the origin said not to keep.
        assert_eq!(max_age(&headers("no-store, max-age=600")), None);
        assert_eq!(max_age(&headers("no-cache")), None);
    }

    #[test]
    fn a_silent_or_unparsable_header_states_nothing() {
        assert_eq!(max_age(&HeaderMap::new()), None);
        assert_eq!(max_age(&headers("public")), None);
        assert_eq!(max_age(&headers("max-age=soon")), None);
    }

    /// The half that matters: a definitive answer must not be asked again.
    #[test]
    fn a_final_answer_is_not_retried() {
        for status in [200, 204, 301, 400, 401, 403, 404, 410, 501, 505] {
            assert!(
                !is_retryable_status(status),
                "{status} is the origin's final answer"
            );
        }
    }

    #[test]
    fn a_transient_failure_is_retried() {
        for status in [408, 425, 429, 500, 502, 503, 504] {
            assert!(is_retryable_status(status), "{status} may yet succeed");
        }
    }

    /// Une cuisson n'abandonne pas d'elle-même ; un viewport, si.
    ///
    /// Compter les tentatives était la mauvaise mesure et l'a prouvé : dix
    /// tentatives faisaient 182 s de budget dans une frame qui en accordait
    /// 120, donc la chaîne ne pouvait jamais aboutir. La patience n'a plus de
    /// plafond du tout — c'est la frame qui borne — et ce qui se teste ici est
    /// que les deux profils disent bien des choses opposées.
    #[test]
    fn a_bake_never_gives_up_and_a_viewport_does() {
        assert_eq!(
            RetryConfig::patient().budget(),
            None,
            "une cuisson qui renonce jette tout ce qui est déjà cuit"
        );
        let default = RetryConfig::default()
            .budget()
            .expect("le défaut doit rester borné");
        assert!(
            default < Duration::from_secs(10),
            "le défaut doit rester court pour un viewport: {default:?}"
        );
    }

    /// Et l'infini n'est tenable que parce que l'attente a un plancher.
    ///
    /// Des tentatives illimitées avec un backoff qui s'effondre, ce n'est pas
    /// de la patience, c'est un marteau sur l'origine — la façon exacte dont
    /// une ferme se fait révoquer sa clef. Le plafond du doublement est ce qui
    /// transforme « sans limite » en un goutte-à-goutte de trente secondes.
    #[test]
    fn unlimited_patience_still_waits_between_attempts() {
        let patient = RetryConfig::patient();
        assert_eq!(patient.attempts, None);
        assert_eq!(
            patient.backoff(u32::MAX, 0),
            patient.max_backoff,
            "une tentative très tardive doit encore attendre le plafond"
        );
        assert!(patient.max_backoff >= Duration::from_secs(30));
    }

    #[test]
    fn backoff_doubles_and_then_stops() {
        let retry = RetryConfig {
            attempts: Some(10),
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(400),
        };
        // Spread 0: the bare schedule, before desynchronisation.
        assert_eq!(retry.backoff(1, 0), Duration::from_millis(100));
        assert_eq!(retry.backoff(2, 0), Duration::from_millis(200));
        assert_eq!(retry.backoff(3, 0), Duration::from_millis(400));
        assert_eq!(
            retry.backoff(9, 0),
            Duration::from_millis(400),
            "the ceiling holds however many attempts precede it"
        );
    }

    /// A large attempt number must not overflow the doubling into a zero or a
    /// panic — that would turn a slow endpoint into a busy loop.
    #[test]
    fn backoff_survives_an_absurd_attempt_count() {
        let retry = RetryConfig {
            attempts: Some(u32::MAX),
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(5),
        };
        assert_eq!(retry.backoff(u32::MAX, 0), Duration::from_secs(5));
    }

    /// Two URLs that fail together must not retry together.
    #[test]
    fn the_spread_desynchronises_urls() {
        let a = Url::parse("https://example.test/a").expect("url");
        let b = Url::parse("https://example.test/b").expect("url");
        let retry = RetryConfig::default();
        assert_ne!(
            retry.backoff(1, spread_of(&a)),
            retry.backoff(1, spread_of(&b))
        );
        // ...and the same URL always waits the same, so a render is repeatable.
        assert_eq!(
            retry.backoff(1, spread_of(&a)),
            retry.backoff(1, spread_of(&a))
        );
    }

    /// The spread only ever adds, and never more than half again — a retry must
    /// stay recognisably on schedule.
    #[test]
    fn the_spread_stays_within_half() {
        let retry = RetryConfig {
            attempts: Some(3),
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(5),
        };
        for spread in [0u64, 1, 499, 500, 12345, u64::MAX] {
            let wait = retry.backoff(1, spread);
            assert!(wait >= Duration::from_millis(200), "{spread}");
            assert!(wait < Duration::from_millis(300), "{spread}");
        }
    }

    #[test]
    fn retry_after_seconds_are_honoured() {
        let mut h = HeaderMap::new();
        h.insert(
            reqwest::header::RETRY_AFTER,
            HeaderValue::from_static("120"),
        );
        assert_eq!(retry_after(&h), Some(Duration::from_secs(120)));
    }

    /// An unparsable `Retry-After` must fall through to our own backoff, not to
    /// "immediately" — hammering a 429 is how a key gets revoked.
    #[test]
    fn an_unparsable_retry_after_defers_to_the_backoff() {
        let mut h = HeaderMap::new();
        h.insert(
            reqwest::header::RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&h), None);
        assert_eq!(retry_after(&HeaderMap::new()), None);
    }

    #[test]
    fn retrying_can_be_switched_off() {
        assert_eq!(RetryConfig::none().attempts, Some(1));
    }

    /// A farm node must be able to state its own deadline; the default is a
    /// viewer's, and both must be reachable.
    #[test]
    fn timeouts_are_configurable_and_bounded_by_default() {
        let cfg = TransportConfig::at("/tmp/whatever");
        assert!(cfg.request_timeout.is_some());
        assert!(cfg.connect_timeout.is_some());
        assert!(cfg.connect_timeout < cfg.request_timeout);
    }
}
