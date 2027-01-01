// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a viewer reads, end to end, from a bucket behind HTTP.
//!
//! The bucket here answers an object's bytes and a byte range of them, and
//! records what it was asked: the catalog, a terrain's document and one tile
//! of each layer are read as a viewer reads them, and the test fails if an
//! archive went over the wire whole.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use bytes::Bytes;
use futures_util::TryStreamExt;
use http_body_util::BodyExt;
use object_store::aws::AmazonS3Builder;
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};
use tower::ServiceExt;
use tuile_tile_api::{router, Caching, Serving};
use tuile_tile_server::{catalog, document, Catalog, Grid, LayerDef, StoreConfig, TileStore};
use tuile_tile_server::{ServiceConfig, TileService};

const LEVEL: u8 = 14;
const X: u32 = 522 << 4;
const Y: u32 = 373 << 4;
/// How many tiles each archive holds, and how large each is: enough that one
/// tile is a small part of its archive.
const TILES: u32 = 12;
const TILE_BYTES: usize = 40_000;

/// Bytes no compression shrinks, the same for the same seed.
fn noise(seed: u64) -> Bytes {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let bytes: Vec<u8> = (0..TILE_BYTES)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    Bytes::from(bytes)
}

fn layer(name: &str, grid: Grid, compression: &str, content_type: &str) -> LayerDef {
    LayerDef {
        name: name.into(),
        grid,
        tile_type: "other".into(),
        tile_compression: compression.into(),
        zone_level: 10,
        expiry_days: None,
        content_type: content_type.into(),
        index: false,
        licence: None,
        attribution: None,
        derived_from: None,
    }
}

const DOCUMENT: &str = r#"{"format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"]}"#;

/// The objects of a bucket a bake has filled.
async fn bucket() -> BTreeMap<String, Bytes> {
    let memory: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let listed = Catalog {
        layers: vec![
            layer(
                "ground",
                Grid::Geographic,
                "gzip",
                "application/vnd.quantized-mesh",
            ),
            layer("photo", Grid::WebMercator, "none", "image/jpeg"),
        ],
    };
    catalog::write(memory.as_ref(), &listed)
        .await
        .expect("catalog");
    let store = TileStore::open(memory.clone(), StoreConfig::default())
        .await
        .expect("store");
    for i in 0..TILES {
        for name in ["ground", "photo"] {
            store
                .put_plain(name, LEVEL, X + i, Y, noise(u64::from(i)))
                .await
                .expect("put");
        }
    }
    store.flush_all().await.expect("flush");
    document::write(
        memory.as_ref(),
        "ground",
        Bytes::from_static(DOCUMENT.as_bytes()),
    )
    .await
    .expect("document");

    let found: Vec<_> = memory.list(None).try_collect().await.expect("list");
    let mut objects = BTreeMap::new();
    for meta in found {
        let got = memory.get(&meta.location).await.expect("get");
        objects.insert(meta.location.to_string(), got.bytes().await.expect("bytes"));
    }
    objects
}

/// One read the bucket answered.
#[derive(Debug, Clone)]
struct Read {
    key: String,
    ranged: bool,
    bytes: usize,
}

struct Held {
    objects: BTreeMap<String, Bytes>,
    reads: Mutex<Vec<Read>>,
}

/// An object's bytes, or a range of them, and nothing else.
async fn answer(State(held): State<Arc<Held>>, request: Request) -> Response {
    let key = request.uri().path().trim_start_matches("/tiles-bucket/");
    let Some(object) = held.objects.get(key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.method() == Method::HEAD {
        let length = [(header::CONTENT_LENGTH, object.len().to_string())];
        return (length, ()).into_response();
    }
    if request.method() != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
    let (status, from, to) = match range {
        None => (StatusCode::OK, 0, object.len()),
        Some((from, last)) => (
            StatusCode::PARTIAL_CONTENT,
            from.min(object.len()),
            last.saturating_add(1).min(object.len()),
        ),
    };
    let slice = object.slice(from..to);
    held.reads.lock().expect("reads").push(Read {
        key: key.to_owned(),
        ranged: range.is_some(),
        bytes: slice.len(),
    });
    let mut response = (status, [(header::ETAG, "\"as-held\"")], slice).into_response();
    if range.is_some() {
        let said = format!("bytes {from}-{}/{}", to.saturating_sub(1), object.len());
        response
            .headers_mut()
            .insert(header::CONTENT_RANGE, said.parse().expect("a header"));
    }
    response
}

/// The surface over that bucket, reached as a bucket is: over HTTP.
async fn surface() -> (Router, Arc<Held>) {
    let held = Arc::new(Held {
        objects: bucket().await,
        reads: Mutex::default(),
    });
    let app = Router::new()
        .fallback(axum::routing::any(answer))
        .with_state(held.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = AmazonS3Builder::new()
        .with_endpoint(format!("http://{address}"))
        .with_allow_http(true)
        .with_bucket_name("tiles-bucket")
        .with_access_key_id("an-id")
        .with_secret_access_key("a-secret")
        .with_region("auto")
        .build()
        .expect("a client");
    let store = TileStore::open(Arc::new(client), StoreConfig::default())
        .await
        .expect("store");
    let service =
        TileService::with_config(Arc::new(store), HashMap::new(), ServiceConfig::default());
    let serving = Serving::new(Arc::new(service), Caching::default());
    (router(Arc::new(serving)), held)
}

async fn body(app: &Router, uri: &str) -> Bytes {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK, "{uri}");
    response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
}

#[tokio::test]
async fn a_viewer_reads_a_document_and_tiles_without_an_archive_going_over_whole() {
    let (app, held) = surface().await;
    assert_eq!(
        body(&app, "/tiles/ground/layer.json").await,
        DOCUMENT.as_bytes()
    );
    let terrain = body(&app, &format!("/tiles/ground/{LEVEL}/{X}/{Y}.terrain")).await;
    assert_eq!(terrain, noise(0));
    let photo = body(&app, &format!("/tiles/photo/{LEVEL}/{}/{Y}", X + 3)).await;
    assert_eq!(photo, noise(3));

    let reads = held.reads.lock().expect("reads").clone();
    let of_archives: Vec<&Read> = reads
        .iter()
        .filter(|r| r.key.ends_with(".pmtiles"))
        .collect();
    assert!(!of_archives.is_empty(), "no archive was read: {reads:?}");
    assert!(
        of_archives.iter().all(|r| r.ranged),
        "an archive was asked for whole: {of_archives:?}"
    );
    for (key, object) in held.objects.iter().filter(|(k, _)| k.ends_with(".pmtiles")) {
        let served: usize = of_archives
            .iter()
            .filter(|r| &r.key == key)
            .map(|r| r.bytes)
            .sum();
        assert!(
            served < object.len() / 2,
            "{key}: {served} of {} bytes went over the wire",
            object.len()
        );
    }
}
