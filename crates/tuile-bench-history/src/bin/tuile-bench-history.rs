// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's history server: it reads the store and serves the page
//! that sets one engine version against the next (`docs/23-flight-bench.md`
//! §2, §8.1).
//!
//! It holds no state of its own — no volume, nothing to back up — so it runs
//! as however many replicas the deployment wants, and it **checks no
//! identity**: who may reach it is decided in front of the hostname by the
//! host's own access policy.
//!
//! Everything it needs is in the environment, because no name of a store, a
//! bucket or a host belongs in this repository (§8.1):
//!
//! ```text
//! BENCH_STORE_ENDPOINT          the S3-compatible endpoint
//! BENCH_STORE_BUCKET            the bucket holding runs/, scenarios/, corridors/
//! BENCH_STORE_REGION            optional; "auto" when left out
//! BENCH_STORE_ACCESS_KEY_ID     a read-only credential on that bucket
//! BENCH_STORE_SECRET_ACCESS_KEY   …and its secret
//! BENCH_PAGE_DIR                the page's files; absent serves the API alone
//! BENCH_CACHE_RUNS              runs held in memory per replica
//! BENCH_LISTEN                  the address to listen on; 0.0.0.0:8080 otherwise
//! ```
//!
//! It exits rather than start half-configured: a server that answers an empty
//! listing because a variable was misspelt is worse than one that did not
//! start.

use std::sync::Arc;

use tuile_bench_history::serve::{self, History, Settings};
use tuile_bench_history::store::Config;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(missing) => {
            tracing::error!(
                "the history server reads its store from the environment, and {missing}. \
                 No endpoint, bucket or credential is in this repository: they are values \
                 at deploy time (docs/23-flight-bench.md §8.1)."
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    let settings = Settings::from_env();
    let listen = std::env::var("BENCH_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".to_owned());

    tracing::info!(
        store = %config.endpoint,
        bucket = %config.bucket,
        page = ?settings.page_dir,
        cache_runs = settings.cache_bound,
        "the bench history reads the store, and only reads it"
    );

    let router = serve::router(Arc::new(History::new(config, settings)));
    let listener = match tokio::net::TcpListener::bind(&listen).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!(%listen, error = %e, "cannot listen");
            return std::process::ExitCode::FAILURE;
        }
    };
    tracing::info!(%listen, "listening");
    if let Err(e) = axum::serve(listener, router).await {
        tracing::error!(error = %e, "the server stopped");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
