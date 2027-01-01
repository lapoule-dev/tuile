// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The engine's farm launcher.
//!
//! ```text
//! tuile-launch-job bake   --trajectory orbit:4:2.17:42.52:8000:5000 --frames 1:4 --viewport 960x540 --sse 16
//! tuile-launch-job render --engine hydra --trajectory … --frames 1:4 --tasks 2 --width 960 --extra '--height 540'
//! tuile-launch-job film --tape sky.mcap [--spatial] [--name <film>] -- <tuile-film-produce flags>
//! tuile-launch-job bench --scenario <name>/<digest> --corridor <name>/<digest> --variant ground
//! tuile-launch-job module rig.wasm
//! ```
//!
//! `module` publishes an author's module in the run store, at its root, by
//! its digest, and prints the digest: every film the farm makes of a scene
//! that names it then finds its bytes there, whatever address it gives.
//!
//! `film` runs on the film jobs (`TUILE_FILM_JOB`, `TUILE_FILM_SPATIAL_JOB`,
//! the spatial one where `TUILE_FILM_SPATIAL_REGION` says, `europe-west4` by
//! default).
//!
//! The same verbs and shared flags as every other launcher built on
//! `tuile_farm::launch`; the scene flags are the engine's. It starts an
//! execution, follows it to completion and brings home the film the job
//! assembled. It assembles nothing itself.
//!
//! Environment: `GOOGLE_APPLICATION_CREDENTIALS` (a service account key) or a
//! `gcloud` login for the job service; `TUILE_STORE_*` for the bucket;
//! `TUILE_GCP_PROJECT` / `TUILE_GCP_REGION` to point elsewhere.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use tuile_farm::jobs::{default_tokens, HttpTransport, JobsApi};
use tuile_farm::launch::{bench, tuile, CommonArgs, Farm};
use tuile_farm::ObjectRunStore;

#[derive(Parser)]
#[command(
    name = "tuile-launch-job",
    about = "Bake and render the engine's scenes on the farm"
)]
struct Cli {
    #[command(subcommand)]
    verb: Verb,
}

#[derive(Subcommand)]
enum Verb {
    /// Bake a trajectory into a pack (no GPU).
    Bake {
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        scene: tuile::SceneArgs,
    },
    /// Render a scene, baking its pack first when a hydra render has none.
    Render {
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        scene: tuile::SceneArgs,
    },
    /// A whole film of the engine's own render, on a film job.
    Film {
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        film: tuile::FilmArgs,
    },
    /// One run of the flight bench: a scenario flown over a frozen corridor
    /// on the bench job, left in the bench store as one `session.mcap`.
    Bench {
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        bench: bench::BenchArgs,
    },
    /// Publish an author's module (WebAssembly) in the run store, by its
    /// digest, and print the digest a scene names it by.
    Module {
        /// The module's file.
        file: PathBuf,
    },
}

/// `file` published at the run store's root; its digest.
async fn publish(file: &std::path::Path) -> Result<String, String> {
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    // A module this runner would refuse is not published.
    tuile_module::WasmSignal::new(&bytes, tuile_module::Fuel::default())
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let store = ObjectRunStore::from_env().map_err(|e| e.to_string())?;
    let shared = tuile_farm::modules::RunModules::new(Arc::new(store), "");
    tuile_module::Modules::default()
        .with_store(Arc::new(shared))
        .publish(&bytes)
        .await
        .map_err(|e| e.to_string())
}

/// The farm, its jobs where `region` says, else `TUILE_GCP_REGION`.
fn farm_in(region: Option<String>) -> Result<Farm, String> {
    let project = std::env::var("TUILE_GCP_PROJECT").map_err(|_| {
        "TUILE_GCP_PROJECT is not set: the Google Cloud project that runs the render jobs"
            .to_string()
    })?;
    let region = region
        .or_else(|| std::env::var("TUILE_GCP_REGION").ok())
        .unwrap_or_else(|| "europe-west1".into());
    let transport = Arc::new(HttpTransport::new().map_err(|e| e.to_string())?);
    let tokens = default_tokens().map_err(|e| e.to_string())?;
    let jobs = JobsApi::new(
        transport,
        tokens,
        "https://run.googleapis.com/v2",
        &project,
        &region,
    );
    let store = ObjectRunStore::from_env().map_err(|e| e.to_string())?;
    Ok(Farm {
        jobs,
        store: Arc::new(store),
    })
}

/// `videos/` at the root of the checkout: a film that only lives in `/tmp` is
/// one reboot away from gone.
fn videos() -> PathBuf {
    let here = std::env::current_dir().unwrap_or_default();
    here.ancestors()
        .find(|d| d.join("Cargo.lock").exists())
        .unwrap_or(&here)
        .join("videos")
}

#[tokio::main]
async fn main() -> ExitCode {
    tuile_farm::log_to_stderr();
    let cli = Cli::parse();
    if let Verb::Module { file } = &cli.verb {
        return match publish(file).await {
            Ok(digest) => {
                println!("{digest}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("tuile-launch-job: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let region = match &cli.verb {
        Verb::Film { film, .. } if film.spatial => Some(
            std::env::var("TUILE_FILM_SPATIAL_REGION").unwrap_or_else(|_| "europe-west4".into()),
        ),
        _ => None,
    };
    let farm = match farm_in(region) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("tuile-launch-job: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match &cli.verb {
        Verb::Bake { common, scene } => tuile::bake(&farm, scene, common).await.map(|_| ()),
        Verb::Render { common, scene } => tuile::render(&farm, scene, common, &videos()).await,
        Verb::Film { common, film } => tuile::film(&farm, film, common, &videos()).await,
        Verb::Bench { common, bench } => bench::bench(&farm, bench, common).await,
        Verb::Module { .. } => Ok(()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tuile-launch-job: {e}");
            ExitCode::FAILURE
        }
    }
}
