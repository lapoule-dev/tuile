// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The process: the environment says which store, the command line says
//! where to listen, and everything else is [`tuile_tile_api`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use object_store::aws::AmazonS3Builder;
use object_store::prefix::PrefixStore;
use object_store::ObjectStore;
use tuile_tile_api::{router, Caching, Serving};
use tuile_tile_server::{ServiceConfig, StoreConfig, TileService, TileStore};

const MIB: u64 = 1 << 20;

/// A value of the environment, or nothing: an empty variable is no value.
fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// A required value of the environment.
fn required(name: &str) -> Result<String, String> {
    var(name).ok_or_else(|| format!("{name} is not set"))
}

/// A number from the environment; a missing or unreadable value keeps the
/// default, as the store's own knobs do.
fn number(name: &str, default: u64) -> u64 {
    var(name)
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

fn seconds(name: &str, default: u64) -> Duration {
    Duration::from_secs(number(name, default))
}

/// The bucket the store lies in, read-only by the key it is given.
fn bucket() -> Result<Arc<dyn ObjectStore>, String> {
    let s3 = AmazonS3Builder::new()
        .with_endpoint(required("TUILE_STORE_ENDPOINT")?)
        .with_bucket_name(required("TUILE_STORE_BUCKET")?)
        .with_access_key_id(required("TUILE_STORE_ACCESS_KEY_ID")?)
        .with_secret_access_key(required("TUILE_STORE_SECRET_ACCESS_KEY")?)
        .with_region(var("TUILE_STORE_REGION").unwrap_or_else(|| "auto".into()))
        .build()
        .map_err(|e| format!("bucket client: {e}"))?;
    let store: Arc<dyn ObjectStore> = Arc::new(s3);
    Ok(match var("TUILE_STORE_PREFIX") {
        Some(prefix) => Arc::new(PrefixStore::new(store, prefix)),
        None => store,
    })
}

/// A reader's store: nothing is ever written, so nothing is ever buffered
/// for a flush. The manifest windows stay the store's own — they bound how
/// late this replica sees a bake's publication, which is a property of the
/// store and not of this server.
fn store_config() -> StoreConfig {
    StoreConfig {
        flush_bytes: usize::MAX,
        max_buffered_bytes: usize::MAX,
        flush_age: Duration::MAX,
        ..StoreConfig::default()
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    dotenvy::dotenv().ok();
    let args: Vec<String> = std::env::args().collect();
    let addr: SocketAddr = arg(&args, "--addr")
        .unwrap_or_else(|| "127.0.0.1:8091".into())
        .parse()?;

    let store = Arc::new(TileStore::open(bucket()?, store_config()).await?);
    let served: Vec<_> = store.layers().map(|l| l.name.clone()).collect();
    tracing::info!(
        "store opened: {} layers ({})",
        served.len(),
        served.join(" ")
    );
    // No upstream, by design: this server answers for what the store holds.
    let service = TileService::with_config(
        store,
        HashMap::new(),
        ServiceConfig {
            hot_bytes: number("TUILE_TILE_HOT_MIB", 256) * MIB,
            hot_ttl: seconds("TUILE_TILE_HOT_TTL_S", 600),
            ..ServiceConfig::default()
        },
    );
    let serving = Arc::new(Serving::new(
        Arc::new(service),
        Caching {
            max_age: seconds("TUILE_TILE_MAX_AGE_S", 3600),
            stale: seconds("TUILE_TILE_STALE_S", 86_400),
            absent_max_age: seconds("TUILE_TILE_ABSENT_MAX_AGE_S", 300),
        },
    ));

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("listening on http://{addr}");
    axum::serve(listener, router(serving))
        .with_graceful_shutdown(async {
            // A replica is taken away between requests, not during one.
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
