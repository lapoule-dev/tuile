// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The corridor's shaped loopback server: `docs/23-flight-bench.md` §2, §3.1
//! and §6.
//!
//! ```text
//! GET /terrain/layer.json            the union of what the terrain layers declare
//! GET /terrain/{z}/{x}/{y}.terrain   quantized-mesh, TMS rows
//! GET /imagery/{z}/{x}/{y}.jpg       JPEG, web-mercator XYZ
//! ```
//!
//! These are the addresses the viewer's own source kinds take
//! (`--terrain-url`, `--imagery-template`); [`Handle::viewer_arguments`] says
//! them. Both roles are merged routes: the layers of the role are tried in
//! `corridor.toml` order and the first that declares the tile and holds it
//! answers (see [`crate::corridor`]).
//!
//! **Every request is shaped and logged.** The network profile
//! ([`crate::network`]) adds its latency and its loss to the answer and meters
//! the body through one shared link; a bound of in-flight requests applies.
//! One [`ServerRequest`] is handed to the [`RequestSink`] per request, from
//! the `Drop` of the request's tracker: when the body ends, when the client
//! closes it early (`bytes_sent` below `bytes`), and when the client goes
//! away while the request still waits for its latency.
//!
//! **Three kinds of miss, counted apart** ([`Misses`], each with its first
//! few keys):
//!
//! 1. `incomplete`: a tile a layer declares and no layer holds. The corridor
//!    is defective, the run invalid. Answered 404.
//! 2. `outside`: a tile no layer declares. Answered 404, as the viewer's
//!    sources expect an absence to be answered; not invalid by itself.
//! 3. `unknown_route`: any other path, any method but GET. Answered 404; the
//!    run is invalid.
//!
//! **What the server cannot see**: a request that leaves the loopback. That
//! is the runner's to check.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, Method, StatusCode, Uri};
use axum::response::Response;
use axum::Router;
use bytes::Bytes;
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::corridor::{Corridor, Lookup};
use crate::network::{DrawKey, Link, Profile};
use tuile_raster_bake::corridor::Role;

/// Bytes in a chunk of a body, when none is asked for: small enough that a
/// response holds the shared link for a few milliseconds at most at the
/// profiles of the bench, large enough that the work per chunk is nothing.
pub const DEFAULT_CHUNK_BYTES: usize = 16 * 1024;

/// Keys a miss counter keeps, when none is asked for.
pub const DEFAULT_FIRST_KEYS: usize = 8;

/// The longest key kept for an unknown route, characters.
const MAX_KEY_CHARS: usize = 200;

/// One request, as `/server/requests` (`tuile.ServerRequest`) records it.
///
/// Times are microseconds after the server's `origin`, the run's wall
/// origin. `level`, `x` and `y` are as the client asked (terrain TMS row,
/// imagery XYZ row); `layer` is the archive that answered, null when none did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerRequest {
    /// `terrain`, `imagery`, `layer.json` or `unknown`.
    pub route: String,
    pub layer: Option<String>,
    pub level: Option<u32>,
    pub x: Option<u64>,
    pub y: Option<u64>,
    pub status: u16,
    /// A tile no layer declares (miss kind 2).
    pub outside: bool,
    /// A tile a layer declares and none holds (miss kind 1).
    pub incomplete: bool,
    /// A path or method the server does not serve (miss kind 3).
    pub unknown_route: bool,
    pub arrived_us: u64,
    /// When the first chunk was handed to the connection; null when nothing
    /// was sent (a client that left during the latency wait).
    pub first_byte_us: Option<u64>,
    /// When the last chunk was handed to the connection.
    pub last_byte_us: Option<u64>,
    /// The body's size.
    pub bytes: u64,
    /// What was handed to the connection: below `bytes` when the client
    /// closed first. Bytes handed over can exceed what the client read by
    /// the socket's buffer.
    pub bytes_sent: u64,
    /// The latency the profile drew for this request: reproducible to the bit.
    pub latency_us: u64,
    /// Time waiting for one of the profile's `concurrency` permits.
    pub queue_wait_us: u64,
    /// Time waiting for the shared link, summed over the body's chunks.
    pub link_wait_us: u64,
    /// What the source says this tile is: the version a service states, or the
    /// digest of the bytes it answered; `None` for a tile from an archive (the
    /// archive's own digest is checked when it is staged) and for a miss. It is
    /// what two runs are compared by now that the bench keeps no copy (§3.1).
    pub identity: Option<String>,
}

/// Where the server hands its records. `record` is called on the thread that
/// serves the request and must return without waiting on anything: push to a
/// queue and leave. The two sinks here do.
pub trait RequestSink: Send + Sync {
    fn record(&self, request: ServerRequest);
}

/// A sink the run's `session.mcap` writer drains: an unbounded queue, so
/// handing a record over cannot wait. A record sent after the receiver is
/// gone is dropped.
pub struct ChannelSink(tokio::sync::mpsc::UnboundedSender<ServerRequest>);

impl ChannelSink {
    /// The sink and the receiver whoever writes the log drains.
    pub fn new() -> (Self, tokio::sync::mpsc::UnboundedReceiver<ServerRequest>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Self(tx), rx)
    }
}

impl RequestSink for ChannelSink {
    fn record(&self, request: ServerRequest) {
        let _ = self.0.send(request);
    }
}

/// A plain collector, for tests: a vector behind a mutex held for a push.
#[derive(Default)]
pub struct Collector(Mutex<Vec<ServerRequest>>);

impl Collector {
    pub fn new() -> Self {
        Self::default()
    }

    /// What was recorded so far, in the order it was.
    pub fn records(&self) -> Vec<ServerRequest> {
        self.0.lock().expect("collector").clone()
    }
}

impl RequestSink for Collector {
    fn record(&self, request: ServerRequest) {
        self.0.lock().expect("collector").push(request);
    }
}

/// One kind of miss: how many, and the first few keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissCount {
    pub count: u64,
    pub first: Vec<String>,
}

/// The three kinds of miss.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Misses {
    /// A tile a layer declares and no layer holds: the corridor is defective.
    pub incomplete: MissCount,
    /// A tile no layer declares.
    pub outside: MissCount,
    /// A path or a method the server does not serve.
    pub unknown_route: MissCount,
}

/// How the server is started.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// The run's wall origin: the record's times count from it.
    pub origin: Instant,
    /// The port on 127.0.0.1; 0 asks the system for a free one.
    pub port: u16,
    /// The size of the chunks a body is sent in.
    pub chunk_bytes: usize,
    /// Keys each miss counter keeps.
    pub first_keys: usize,
}

impl Config {
    /// A free port, the default chunk and key counts, the clock starting now.
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
            port: 0,
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            first_keys: DEFAULT_FIRST_KEYS,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

/// A tile as the draws key it: route, level, column, row.
type AskKey = (&'static str, u32, u64, u64);

/// What every request reads.
struct Shared {
    corridor: Arc<Corridor>,
    profile: Profile,
    link: Link,
    permits: Arc<Semaphore>,
    sink: Arc<dyn RequestSink>,
    origin: Instant,
    chunk_bytes: usize,
    first_keys: usize,
    layer_json: Bytes,
    /// How many times each tile has been asked for, for the draws.
    asked: Mutex<HashMap<AskKey, u32>>,
    misses: Mutex<Misses>,
}

impl Shared {
    fn us(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.origin).as_micros() as u64
    }

    /// The count of earlier asks for a tile, and this one counted.
    fn nth(&self, key: AskKey) -> u32 {
        let mut asked = self.asked.lock().expect("asked");
        let n = asked.entry(key).or_insert(0);
        let nth = *n;
        *n += 1;
        nth
    }

    fn miss(&self, kind: fn(&mut Misses) -> &mut MissCount, key: String) {
        let mut misses = self.misses.lock().expect("misses");
        let slot = kind(&mut misses);
        slot.count += 1;
        if slot.first.len() < self.first_keys {
            slot.first.push(key);
        }
    }
}

/// The record of one request, handed to the sink when the tracker goes: at
/// the end of the body, when the connection drops it, or when the handler's
/// future is dropped while the request still waits.
struct Tracker {
    shared: Arc<Shared>,
    record: ServerRequest,
}

impl Tracker {
    fn sent(&mut self, bytes: usize, link_wait: Duration) {
        let now = self.shared.us(Instant::now());
        self.record.first_byte_us.get_or_insert(now);
        self.record.last_byte_us = Some(now);
        self.record.bytes_sent += bytes as u64;
        self.record.link_wait_us += link_wait.as_micros() as u64;
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.shared.sink.record(self.record.clone());
    }
}

/// What a path asks for.
enum Route {
    LayerJson,
    Tile {
        role: Role,
        level: u32,
        x: u64,
        y: u64,
    },
    Unknown,
}

fn parse(path: &str) -> Route {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["", "terrain", "layer.json"] => Route::LayerJson,
        ["", "terrain", z, x, file] => tile(Role::Terrain, z, x, file, "terrain"),
        ["", "imagery", z, x, file] => tile(Role::Imagery, z, x, file, "jpg"),
        _ => Route::Unknown,
    }
}

fn tile(role: Role, z: &str, x: &str, file: &str, extension: &str) -> Route {
    let row = file
        .strip_suffix(extension)
        .and_then(|f| f.strip_suffix('.'))
        .and_then(|y| y.parse::<u64>().ok());
    match (z.parse::<u32>(), x.parse::<u64>(), row) {
        (Ok(level), Ok(x), Some(y)) => Route::Tile { role, level, x, y },
        _ => Route::Unknown,
    }
}

fn content_type(role: Option<Role>) -> &'static str {
    match role {
        Some(Role::Terrain) => "application/vnd.quantized-mesh;extensions=octvertexnormals",
        Some(Role::Imagery) => "image/jpeg",
        None => "application/json",
    }
}

/// What the lookup of a request decided, before the profile shapes it.
struct Answer {
    status: u16,
    body: Bytes,
    content_type: &'static str,
}

fn answered(status: StatusCode) -> Answer {
    Answer {
        status: status.as_u16(),
        body: Bytes::new(),
        content_type: "application/octet-stream",
    }
}

async fn handle(State(shared): State<Arc<Shared>>, method: Method, uri: Uri) -> Response {
    let arrived = Instant::now();
    let mut tracker = Tracker {
        shared: shared.clone(),
        record: ServerRequest {
            route: "unknown".to_owned(),
            layer: None,
            level: None,
            x: None,
            y: None,
            status: 404,
            outside: false,
            incomplete: false,
            unknown_route: false,
            arrived_us: shared.us(arrived),
            first_byte_us: None,
            last_byte_us: None,
            bytes: 0,
            bytes_sent: 0,
            latency_us: 0,
            queue_wait_us: 0,
            link_wait_us: 0,
            identity: None,
        },
    };
    let route = if method == Method::GET {
        parse(uri.path())
    } else {
        Route::Unknown
    };

    // Decide the answer first (a lookup in memory), then shape it.
    let (mut answer, draw_key) = match route {
        Route::LayerJson => {
            tracker.record.route = "layer.json".to_owned();
            let answer = Answer {
                status: 200,
                body: shared.layer_json.clone(),
                content_type: content_type(None),
            };
            (answer, Some(("layer.json", 0, 0, 0)))
        }
        Route::Tile { role, level, x, y } => {
            let r = &mut tracker.record;
            r.route = role.route().to_owned();
            r.level = Some(level);
            r.x = Some(x);
            r.y = Some(y);
            let key = format!("{}/{level}/{x}/{y}", role.route());
            let answer = match shared.corridor.lookup(role, level, x, y).await {
                Lookup::Held {
                    layer,
                    bytes,
                    identity,
                } => {
                    tracker.record.layer = Some(shared.corridor.layers()[layer].layer.name.clone());
                    tracker.record.identity = identity;
                    Answer {
                        status: 200,
                        body: bytes,
                        content_type: content_type(Some(role)),
                    }
                }
                Lookup::Incomplete => {
                    tracker.record.incomplete = true;
                    shared.miss(|m| &mut m.incomplete, key);
                    answered(StatusCode::NOT_FOUND)
                }
                Lookup::Outside => {
                    tracker.record.outside = true;
                    shared.miss(|m| &mut m.outside, key);
                    answered(StatusCode::NOT_FOUND)
                }
            };
            (answer, Some((role.route(), level, x, y)))
        }
        Route::Unknown => {
            tracker.record.unknown_route = true;
            let key: String = format!("{method} {uri}")
                .chars()
                .take(MAX_KEY_CHARS)
                .collect();
            shared.miss(|m| &mut m.unknown_route, key);
            (answered(StatusCode::NOT_FOUND), None)
        }
    };

    // The profile: a connection slot, the drawn latency, the drawn loss.
    let mut permit: Option<OwnedSemaphorePermit> = None;
    if let Some((name, level, x, y)) = draw_key {
        let nth = shared.nth((name, level, x, y));
        let key = DrawKey {
            route: name,
            level,
            x,
            y,
        };
        if shared.profile.is_lost(&key, nth) {
            answer = answered(StatusCode::SERVICE_UNAVAILABLE);
        }
        tracker.record.status = answer.status;
        tracker.record.bytes = answer.body.len() as u64;
        let latency_us = shared.profile.latency_us(&key, nth);
        tracker.record.latency_us = latency_us;
        let waiting = Instant::now();
        permit = Some(
            shared
                .permits
                .clone()
                .acquire_owned()
                .await
                .expect("the permits are never closed"),
        );
        tracker.record.queue_wait_us = Instant::now().duration_since(waiting).as_micros() as u64;
        if latency_us > 0 {
            tokio::time::sleep(Duration::from_micros(latency_us)).await;
        }
    } else {
        tracker.record.status = answer.status;
    }

    let mut response = Response::builder().status(answer.status);
    if answer.body.is_empty() {
        // Nothing to send: it is answered, first byte and last at once.
        tracker.sent(0, Duration::ZERO);
        return response.body(Body::empty()).expect("a response");
    }
    response = response
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static(answer.content_type),
        )
        .header(header::CONTENT_LENGTH, answer.body.len());
    let state = BodyState {
        shared,
        tracker,
        data: answer.body,
        offset: 0,
        _permit: permit,
    };
    let stream = futures_util::stream::unfold(Some(state), |state| async move {
        let mut s = state?;
        if s.offset >= s.data.len() {
            return None;
        }
        let end = (s.offset + s.shared.chunk_bytes).min(s.data.len());
        let chunk = s.data.slice(s.offset..end);
        let waited = s.shared.link.transmit(chunk.len()).await;
        s.tracker.sent(chunk.len(), waited);
        s.offset = end;
        Some((Ok::<Bytes, Infallible>(chunk), Some(s)))
    });
    response
        .body(Body::from_stream(stream))
        .expect("a response")
}

/// A body being sent: its tracker records it when this goes.
struct BodyState {
    shared: Arc<Shared>,
    tracker: Tracker,
    data: Bytes,
    offset: usize,
    /// The connection slot, held for as long as the body is.
    _permit: Option<OwnedSemaphorePermit>,
}

/// A running server.
pub struct Handle {
    addr: SocketAddr,
    shared: Arc<Shared>,
    join: tokio::task::JoinHandle<()>,
}

impl Handle {
    /// The address it listens on: 127.0.0.1 and a port.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The misses so far, by kind, each with its first keys.
    pub fn misses(&self) -> Misses {
        self.shared.misses.lock().expect("misses").clone()
    }

    /// The flags that point the viewer at this server (`--terrain-url`,
    /// `--imagery-template`, `--imagery-scheme`, `--imagery-max-level`).
    pub fn viewer_arguments(&self) -> Vec<String> {
        let base = format!("http://{}", self.addr);
        vec![
            "--terrain-url".to_owned(),
            format!("{base}/terrain/layer.json"),
            "--imagery-template".to_owned(),
            format!("{base}/imagery/{{z}}/{{x}}/{{y}}.jpg"),
            "--imagery-scheme".to_owned(),
            "webmercator".to_owned(),
            "--imagery-max-level".to_owned(),
            self.shared.corridor.spec.imagery_max_level().to_string(),
        ]
    }

    /// Stops accepting. Connections still open finish their requests.
    pub fn stop(self) {
        self.join.abort();
    }
}

/// Starts the corridor's server on 127.0.0.1.
///
/// `sink` is handed one record per request; `profile` shapes every answer.
/// Returns once the socket is bound.
pub async fn spawn(
    corridor: Arc<Corridor>,
    profile: Profile,
    sink: Arc<dyn RequestSink>,
    config: Config,
) -> Result<Handle, String> {
    if config.chunk_bytes == 0 {
        return Err("a body's chunks are at least one byte".to_owned());
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", config.port))
        .await
        .map_err(|e| format!("127.0.0.1:{}: {e}", config.port))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let layer_json = Bytes::from(corridor.spec.terrain_layer_json().to_json());
    let shared = Arc::new(Shared {
        link: profile.link(config.origin),
        permits: Arc::new(Semaphore::new(profile.concurrency)),
        profile,
        corridor,
        sink,
        origin: config.origin,
        chunk_bytes: config.chunk_bytes,
        first_keys: config.first_keys,
        layer_json,
        asked: Mutex::new(HashMap::new()),
        misses: Mutex::new(Misses::default()),
    });
    let app = Router::new().fallback(handle).with_state(shared.clone());
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(Handle { addr, shared, join })
}
