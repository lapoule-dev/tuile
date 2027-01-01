// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use tuile_tile_server::catalog::ABSENT_SUFFIX;
use tuile_tile_server::{Compression, LayerMeta, ServiceError, TileResponse, TileService};

/// What the answers tell a cache in front of this server.
#[derive(Debug, Clone)]
pub struct Caching {
    /// How long a tile may be served from a cache without asking again.
    pub max_age: Duration,
    /// How long past that a cache may serve the tile it has while it asks
    /// again behind the reader.
    pub stale: Duration,
    /// How long a "no such tile" may be served from a cache. Shorter than a
    /// tile's: a hole is filled by a bake, and a reader that asked once must
    /// not be the last to hear of it.
    pub absent_max_age: Duration,
}

impl Default for Caching {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(3600),
            stale: Duration::from_secs(86_400),
            absent_max_age: Duration::from_secs(300),
        }
    }
}

impl Caching {
    fn tile(&self) -> String {
        format!(
            "public, max-age={}, stale-while-revalidate={}",
            self.max_age.as_secs(),
            self.stale.as_secs()
        )
    }

    fn absent(&self) -> String {
        format!("public, max-age={}", self.absent_max_age.as_secs())
    }
}

/// The store, and what its answers say about caching them.
pub struct Serving {
    service: Arc<TileService>,
    caching: Caching,
}

impl Serving {
    pub fn new(service: Arc<TileService>, caching: Caching) -> Self {
        Self { service, caching }
    }

    /// The layers a client may address: the store's own, without the absence
    /// siblings, which are the store's bookkeeping and not a layer anyone
    /// asks for.
    pub fn layers(&self) -> Vec<LayerMeta> {
        self.service
            .store()
            .layers()
            .filter(|l| !l.name.ends_with(ABSENT_SUFFIX))
            .map(|l| LayerMeta {
                name: l.name.clone(),
                grid: l.grid,
                max_level: l.grid.max_level(),
                content_type: l.content_type.clone(),
            })
            .collect()
    }
}

/// The routes. `healthz` is first on purpose: it answers without touching
/// the state's store, so a replica that cannot reach the bucket is still the
/// one to ask why.
pub fn router(serving: Arc<Serving>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/layers", get(layers))
        .route("/tiles/{layer}/{z}/{x}/{y}", get(tile))
        .with_state(serving)
}

/// Alive. Nothing is read, so this answers while the store is unreachable —
/// which is exactly when somebody is asking.
async fn healthz() -> Response {
    (StatusCode::OK, [no_store()], "ok\n").into_response()
}

async fn layers(State(serving): State<Arc<Serving>>) -> Response {
    (StatusCode::OK, [no_store()], Json(serving.layers())).into_response()
}

async fn tile(
    State(serving): State<Arc<Serving>>,
    Path((layer, z, x, y)): Path<(String, u8, u32, u32)>,
    headers: HeaderMap,
) -> Response {
    // A layer the store does not have is told apart from a tile it does not
    // hold before anything is read: without an upstream, the service reports
    // both the same way, and they are not the same answer.
    if let Err(e) = serving.service.meta(&layer) {
        return refused(StatusCode::NOT_FOUND, &e.to_string());
    }
    let found = match serving.service.tile(&layer, z, x, y).await {
        Ok(found) => found,
        // Without an upstream, a tile the store holds nothing of comes back
        // as a layer with no source: it is a tile that is not there.
        Err(ServiceError::UnknownLayer(_)) => None,
        Err(e @ ServiceError::OutOfGrid(_)) => {
            return refused(StatusCode::NOT_FOUND, &e.to_string())
        }
        Err(e) => {
            tracing::warn!("{layer}/{z}/{x}/{y}: {e}");
            return refused(StatusCode::BAD_GATEWAY, &e.to_string());
        }
    };
    let Some(found) = found else {
        // A hole is an answer, and a cacheable one: the reader draws the
        // coarser tile and must not ask again on the next frame.
        return (
            StatusCode::NOT_FOUND,
            [cache_control(&serving.caching.absent())],
            "no such tile\n",
        )
            .into_response();
    };
    // How the archive holds the bytes, which is how they go out: the store
    // hands them over as they lie.
    let compression = serving
        .service
        .store()
        .layer(&layer)
        .map(|l| l.tile_compression)
        .unwrap_or(Compression::None);
    answer(&found, compression, &serving.caching, &headers)
}

/// A tile, as the validator and the range the reader sent make it.
fn answer(
    found: &TileResponse,
    compression: Compression,
    caching: &Caching,
    headers: &HeaderMap,
) -> Response {
    let cache = cache_control(&caching.tile());
    if let Some(known) = header_of(headers, header::IF_NONE_MATCH) {
        if found.matches(known) {
            return (StatusCode::NOT_MODIFIED, [validator(found), cache]).into_response();
        }
    }
    let len = found.bytes.len() as u64;
    let part = match header_of(headers, header::RANGE).map(|v| wanted(v, len)) {
        None | Some(Wanted::Whole) => None,
        Some(Wanted::Part(part)) => Some(part),
        Some(Wanted::Unsatisfiable) => {
            let mut response = (StatusCode::RANGE_NOT_SATISFIABLE, [cache]).into_response();
            set(
                response.headers_mut(),
                header::CONTENT_RANGE,
                &format!("bytes */{len}"),
            );
            return response;
        }
    };
    let (status, body) = match &part {
        None => (StatusCode::OK, found.bytes.clone()),
        Some(part) => (
            StatusCode::PARTIAL_CONTENT,
            found.bytes.slice(part.start as usize..part.end as usize),
        ),
    };
    let mut response = (status, [validator(found), cache], body).into_response();
    let out = response.headers_mut();
    set(out, header::CONTENT_TYPE, &found.content_type);
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(encoding) = encoding_of(compression) {
        out.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    if let Some(part) = part {
        set(
            out,
            header::CONTENT_RANGE,
            &format!("bytes {}-{}/{len}", part.start, part.end - 1),
        );
    }
    response
}

/// How the bytes in the archive are compressed, when they are: a reader that
/// asked for a tile gets what it can decode, not what it must guess at.
fn encoding_of(compression: Compression) -> Option<&'static str> {
    match compression {
        Compression::Gzip => Some("gzip"),
        Compression::Brotli => Some("br"),
        Compression::Zstd => Some("zstd"),
        _ => None,
    }
}

/// What a reader's `Range` asks of bytes of a tile. One range only: a tile is
/// small, and a reader that asks for several of one tile is asking for the
/// tile.
#[derive(Debug, PartialEq, Eq)]
enum Wanted {
    Whole,
    Part(Range<u64>),
    Unsatisfiable,
}

fn wanted(value: &str, len: u64) -> Wanted {
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return Wanted::Whole;
    };
    if spec.contains(',') {
        return Wanted::Whole;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return Wanted::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    let part = if first.is_empty() {
        // `bytes=-n`: the last n bytes.
        match last.parse::<u64>() {
            Ok(0) => return Wanted::Unsatisfiable,
            Ok(n) => len.saturating_sub(n)..len,
            Err(_) => return Wanted::Whole,
        }
    } else {
        let Ok(start) = first.parse::<u64>() else {
            return Wanted::Whole;
        };
        let end = match last.is_empty() {
            true => len,
            false => match last.parse::<u64>() {
                // An end past the last byte is the last byte.
                Ok(end) => end.saturating_add(1).min(len),
                Err(_) => return Wanted::Whole,
            },
        };
        start..end
    };
    if part.start >= len || part.start >= part.end {
        return Wanted::Unsatisfiable;
    }
    Wanted::Part(part)
}

/// A refusal nothing should keep: it says what this request got wrong, and
/// the next one may be right.
fn refused(status: StatusCode, said: &str) -> Response {
    (status, [no_store()], format!("{said}\n")).into_response()
}

fn header_of(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn no_store() -> (header::HeaderName, HeaderValue) {
    (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
}

fn cache_control(value: &str) -> (header::HeaderName, HeaderValue) {
    (
        header::CACHE_CONTROL,
        HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static("no-store")),
    )
}

/// The tile's own validator: the same bytes get the same one on every
/// replica and across restarts, so a cache in front keeps one copy.
fn validator(found: &TileResponse) -> (header::HeaderName, HeaderValue) {
    (
        header::ETAG,
        HeaderValue::from_str(&found.etag).unwrap_or(HeaderValue::from_static("\"\"")),
    )
}

/// A header whose value came from the store: a layer's content type is read
/// from the catalog, so it is checked here rather than trusted.
fn set(headers: &mut HeaderMap, name: header::HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_of_a_tile_is_read_as_its_bytes() {
        assert_eq!(wanted("bytes=0-9", 100), Wanted::Part(0..10));
        assert_eq!(wanted("bytes=10-", 100), Wanted::Part(10..100));
        assert_eq!(wanted("bytes=-10", 100), Wanted::Part(90..100));
        // An end past the last byte is the last byte, not a refusal.
        assert_eq!(wanted("bytes=90-200", 100), Wanted::Part(90..100));
        assert_eq!(wanted("bytes=100-", 100), Wanted::Unsatisfiable);
        assert_eq!(wanted("bytes=-0", 100), Wanted::Unsatisfiable);
        // What this server does not take apart, it answers whole.
        assert_eq!(wanted("bytes=0-1,5-6", 100), Wanted::Whole);
        assert_eq!(wanted("items=0-1", 100), Wanted::Whole);
    }
}
