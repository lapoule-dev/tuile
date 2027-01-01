// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the surface answers: a tile with the validator and the cache headers
//! a cache in front of it works from, a range of one, a hole, and a health
//! path that answers without reading the store at all.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use bytes::Bytes;
use http_body_util::BodyExt;
use object_store::memory::InMemory;
use object_store::ObjectStore;
use tower::ServiceExt;
use tuile_tile_api::{router, Caching, Serving};
use tuile_tile_server::catalog::absence_of;
use tuile_tile_server::{
    document, Compression, Grid, Layer, ServiceConfig, StoreConfig, TileService, TileStore,
    TileType,
};

const IMAGERY: &str = "imagery";
const ZONE_LEVEL: u8 = 10;
const LEVEL: u8 = 14;
/// A tile of one zone, over the Pyrenees.
const X: u32 = 522 << (LEVEL - ZONE_LEVEL);
const Y: u32 = 373 << (LEVEL - ZONE_LEVEL);

fn imagery() -> Layer {
    Layer {
        name: IMAGERY.into(),
        grid: Grid::WebMercator,
        tile_type: TileType::Jpeg,
        tile_compression: Compression::None,
        zone_level: ZONE_LEVEL,
        expiry: None,
        content_type: "image/jpeg".into(),
        index: false,
    }
}

/// Recognisable bytes, long enough for a range to mean something.
fn body_of(x: u32, y: u32) -> Bytes {
    let mut v = format!("tile {LEVEL}/{x}/{y} ").into_bytes();
    v.extend(std::iter::repeat_n(b'.', 200));
    Bytes::from(v)
}

/// Reads of the bucket, counted. A store is a thing a health path must not
/// touch, and counting is the only way to say so.
struct Counting {
    inner: Arc<dyn ObjectStore>,
    gets: AtomicU64,
}

impl Counting {
    fn over(inner: Arc<dyn ObjectStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            gets: AtomicU64::new(0),
        })
    }
    fn gets(&self) -> u64 {
        self.gets.load(Ordering::SeqCst)
    }
}

impl std::fmt::Display for Counting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Counting({})", self.inner)
    }
}

impl std::fmt::Debug for Counting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Counting({})", self.inner)
    }
}

type OsPath = object_store::path::Path;
type OsStream<T> = futures_util::stream::BoxStream<'static, object_store::Result<T>>;

#[async_trait::async_trait]
impl ObjectStore for Counting {
    async fn put_opts(
        &self,
        location: &OsPath,
        payload: object_store::PutPayload,
        opts: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &OsPath,
        opts: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &OsPath,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get_opts(location, options).await
    }

    async fn get_ranges(
        &self,
        location: &OsPath,
        ranges: &[std::ops::Range<u64>],
    ) -> object_store::Result<Vec<Bytes>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get_ranges(location, ranges).await
    }

    fn delete_stream(&self, locations: OsStream<OsPath>) -> OsStream<OsPath> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&OsPath>) -> OsStream<object_store::ObjectMeta> {
        self.inner.list(prefix)
    }

    fn list_with_offset(
        &self,
        prefix: Option<&OsPath>,
        offset: &OsPath,
    ) -> OsStream<object_store::ObjectMeta> {
        self.inner.list_with_offset(prefix, offset)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&OsPath>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &OsPath,
        to: &OsPath,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// Never flushes on its own, and sees every publication at once: a test says
/// when things happen.
fn config() -> StoreConfig {
    StoreConfig {
        flush_bytes: usize::MAX,
        max_buffered_bytes: usize::MAX,
        flush_age: Duration::MAX,
        manifest_ttl: Duration::ZERO,
        manifest_max_stale: Duration::ZERO,
        ..StoreConfig::default()
    }
}

fn store_on(objects: Arc<dyn ObjectStore>) -> TileStore {
    let imagery = imagery();
    TileStore::new(objects, vec![absence_of(&imagery), imagery], config())
}

/// A store holding one tile, and the surface over it.
async fn served() -> (Router, Arc<Counting>, Bytes) {
    let objects: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let writer = store_on(objects.clone());
    let bytes = body_of(X, Y);
    writer
        .put(IMAGERY, LEVEL, X, Y, bytes.clone())
        .await
        .expect("put");
    writer.flush_all().await.expect("flush");

    let counted = Counting::over(objects);
    let store = Arc::new(store_on(counted.clone()));
    // No upstream: the surface serves what the store holds.
    let service = TileService::with_config(store, HashMap::new(), ServiceConfig::default());
    let serving = Arc::new(Serving::new(Arc::new(service), Caching::default()));
    (router(serving), counted, bytes)
}

async fn get(app: &Router, uri: &str, headers: &[(header::HeaderName, &str)]) -> Response {
    let mut request = Request::builder().uri(uri);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response")
}

fn header_of(response: &Response, name: header::HeaderName) -> String {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn bytes_of(response: Response) -> Bytes {
    response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
}

const TERRAIN: &str = "terrain";

/// A terrain as a bake keeps one: geographic, its tiles kept compressed.
fn terrain() -> Layer {
    Layer {
        name: TERRAIN.into(),
        grid: Grid::Geographic,
        tile_type: TileType::Unknown,
        tile_compression: Compression::Gzip,
        zone_level: ZONE_LEVEL,
        expiry: None,
        content_type: "application/vnd.quantized-mesh".into(),
        index: false,
    }
}

const DOCUMENT: &str = r#"{"format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"]}"#;

/// A surface over `layers`, filled by `fill`, its clock stopped at `now`.
async fn surface(layers: Vec<Layer>, now: SystemTime, fill: &[&str]) -> Router {
    let objects: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let all: Vec<Layer> = layers
        .iter()
        .flat_map(|l| [absence_of(l), l.clone()])
        .collect();
    let open = |objects: Arc<dyn ObjectStore>| {
        TileStore::with_clock(objects, all.clone(), config(), Arc::new(move || now))
    };
    let writer = open(objects.clone());
    for layer in fill {
        writer
            .put_plain(layer, LEVEL, X, Y, body_of(X, Y))
            .await
            .expect("put");
    }
    writer.flush_all().await.expect("flush");
    if layers.iter().any(|l| l.name == TERRAIN) {
        document::write(
            objects.as_ref(),
            TERRAIN,
            Bytes::from_static(DOCUMENT.as_bytes()),
        )
        .await
        .expect("document");
    }
    let service = TileService::with_config(
        Arc::new(open(objects)),
        HashMap::new(),
        ServiceConfig::default(),
    );
    router(Arc::new(Serving::new(
        Arc::new(service),
        Caching::default(),
    )))
}

#[tokio::test]
async fn a_terrain_s_document_is_served_beside_its_tiles() {
    let app = surface(vec![terrain(), imagery()], SystemTime::now(), &[TERRAIN]).await;
    let response = get(&app, &format!("/tiles/{TERRAIN}/layer.json"), &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, header::CONTENT_TYPE),
        "application/json"
    );
    // A document can be written again: it is kept only for a while.
    assert_eq!(
        header_of(&response, header::CACHE_CONTROL),
        "public, max-age=300"
    );
    let etag = header_of(&response, header::ETAG);
    assert_eq!(bytes_of(response).await, DOCUMENT.as_bytes());
    let again = get(
        &app,
        &format!("/tiles/{TERRAIN}/layer.json"),
        &[(header::IF_NONE_MATCH, &etag)],
    )
    .await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);

    let none = get(&app, &format!("/tiles/{IMAGERY}/layer.json"), &[]).await;
    assert_eq!(none.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        header_of(&none, header::CACHE_CONTROL),
        "public, max-age=300"
    );
    let unknown = get(&app, "/tiles/nowhere/layer.json", &[]).await;
    assert_eq!(header_of(&unknown, header::CACHE_CONTROL), "no-store");
}

/// The document names `{z}/{x}/{y}.terrain`, and the store keeps the tile
/// compressed: the reader gets the tile, and is not told to unpack it again.
#[tokio::test]
async fn a_tile_kept_compressed_is_served_plain_at_the_address_its_document_names() {
    let app = surface(vec![terrain()], SystemTime::now(), &[TERRAIN]).await;
    let response = get(
        &app,
        &format!("/tiles/{TERRAIN}/{LEVEL}/{X}/{Y}.terrain?extensions=octvertexnormals"),
        &[],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CONTENT_ENCODING), "");
    assert_eq!(bytes_of(response).await, body_of(X, Y));
}

#[tokio::test]
async fn a_page_of_another_origin_may_read_a_tile_and_its_headers() {
    let (app, _, _) = served().await;
    let uri = format!("/tiles/{IMAGERY}/{LEVEL}/{X}/{Y}");
    let response = get(&app, &uri, &[(header::ORIGIN, "https://a.page.example")]).await;
    assert_eq!(
        header_of(&response, header::ACCESS_CONTROL_ALLOW_ORIGIN),
        "*"
    );
    let exposed = header_of(&response, header::ACCESS_CONTROL_EXPOSE_HEADERS);
    for name in ["content-range", "accept-ranges", "content-length", "etag"] {
        assert!(exposed.contains(name), "{name} is not exposed: {exposed}");
    }
    let preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri(&uri)
                .header(header::ORIGIN, "https://a.page.example")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "range")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(preflight.status(), StatusCode::OK);
    assert_eq!(
        header_of(&preflight, header::ACCESS_CONTROL_ALLOW_ORIGIN),
        "*"
    );
}

/// An expiring layer's tile is never kept past the life of the oldest epoch
/// it may have come from.
#[tokio::test]
async fn a_tile_that_expires_is_not_cached_past_its_life() {
    let mut expiring = imagery();
    expiring.expiry = Some(Duration::from_secs(86_400));
    // 2027-01-01T23:59:00Z: a minute before December's tiles are gone.
    let now = UNIX_EPOCH + Duration::from_secs(1_798_847_940);
    let app = surface(vec![expiring], now, &[IMAGERY]).await;
    for (x, status) in [(X, StatusCode::OK), (X + 1, StatusCode::NOT_FOUND)] {
        let response = get(&app, &format!("/tiles/{IMAGERY}/{LEVEL}/{x}/{Y}"), &[]).await;
        assert_eq!(response.status(), status);
        assert_eq!(
            header_of(&response, header::CACHE_CONTROL),
            "public, max-age=60"
        );
    }
}

#[tokio::test]
async fn the_stores_absence_records_are_not_tiles_to_ask_for() {
    let (app, _, _) = served().await;
    let response = get(
        &app,
        &format!("/tiles/{IMAGERY}.absent/{LEVEL}/{X}/{Y}"),
        &[],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), "no-store");
}

#[tokio::test]
async fn a_tile_is_served_with_its_validator_and_the_headers_a_cache_works_from() {
    let (app, _, bytes) = served().await;
    let response = get(&app, &format!("/tiles/{IMAGERY}/{LEVEL}/{X}/{Y}"), &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CONTENT_TYPE), "image/jpeg");
    assert_eq!(header_of(&response, header::ACCEPT_RANGES), "bytes");
    // A strong validator: quoted, and not weakened.
    let etag = header_of(&response, header::ETAG);
    assert!(etag.starts_with('"') && etag.ends_with('"'), "etag {etag}");
    // What the edge is told: how long it may serve this, and how long past
    // that it may serve it while asking again.
    let cache = header_of(&response, header::CACHE_CONTROL);
    assert!(cache.contains("public"), "cache-control {cache}");
    assert!(cache.contains("max-age=3600"), "cache-control {cache}");
    assert!(
        cache.contains("stale-while-revalidate=86400"),
        "cache-control {cache}"
    );
    // Nothing per reader: one stored copy serves everybody.
    assert_eq!(header_of(&response, header::VARY), "");
    assert_eq!(bytes_of(response).await, bytes);
}

#[tokio::test]
async fn a_tile_asked_for_again_with_its_validator_is_not_sent_again() {
    let (app, _, _) = served().await;
    let uri = format!("/tiles/{IMAGERY}/{LEVEL}/{X}/{Y}");
    let etag = header_of(&get(&app, &uri, &[]).await, header::ETAG);
    let response = get(&app, &uri, &[(header::IF_NONE_MATCH, &etag)]).await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(header_of(&response, header::ETAG), etag);
    assert!(bytes_of(response).await.is_empty(), "a 304 carries no body");
}

#[tokio::test]
async fn a_range_of_a_tile_is_answered_as_a_range() {
    let (app, _, bytes) = served().await;
    let uri = format!("/tiles/{IMAGERY}/{LEVEL}/{X}/{Y}");
    let response = get(&app, &uri, &[(header::RANGE, "bytes=0-9")]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE),
        format!("bytes 0-9/{}", bytes.len())
    );
    assert_eq!(bytes_of(response).await, bytes.slice(0..10));

    let past = format!("bytes={}-", bytes.len());
    let response = get(&app, &uri, &[(header::RANGE, &past)]).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE),
        format!("bytes */{}", bytes.len())
    );
}

#[tokio::test]
async fn a_tile_the_store_does_not_hold_is_a_cacheable_hole_and_not_a_fault() {
    let (app, _, _) = served().await;
    // The neighbour of the stored tile, in the same zone: the store has the
    // zone and not the tile.
    let response = get(
        &app,
        &format!("/tiles/{IMAGERY}/{LEVEL}/{}/{Y}", X + 1),
        &[],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let cache = header_of(&response, header::CACHE_CONTROL);
    assert!(cache.contains("max-age=300"), "cache-control {cache}");
}

#[tokio::test]
async fn a_layer_the_store_has_never_heard_of_is_not_cached_as_a_hole() {
    let (app, _, _) = served().await;
    let response = get(&app, &format!("/tiles/nowhere/{LEVEL}/{X}/{Y}"), &[]).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), "no-store");
}

#[tokio::test]
async fn an_address_the_grid_cannot_hold_is_refused_and_not_cached() {
    let (app, _, _) = served().await;
    let response = get(&app, &format!("/tiles/{IMAGERY}/2/9/0"), &[]).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), "no-store");
}

#[tokio::test]
async fn the_health_path_answers_without_reading_the_store() {
    let (app, counted, _) = served().await;
    let response = get(&app, "/healthz", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), "no-store");
    assert_eq!(
        counted.gets(),
        0,
        "a replica that cannot reach the bucket still answers why"
    );
}

#[tokio::test]
async fn the_layers_a_client_may_address_leave_out_the_stores_own_bookkeeping() {
    let (app, _, _) = served().await;
    let response = get(&app, "/layers", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = bytes_of(response).await;
    let listed = String::from_utf8_lossy(&body);
    assert!(listed.contains(IMAGERY), "{listed}");
    assert!(
        !listed.contains(".absent"),
        "an absence sibling is not a layer anyone asks for: {listed}"
    );
}
