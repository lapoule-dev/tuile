// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The desktop's and the phone's session: the geometry server on a thread of
//! its own, blocking on the async runtime, its loads behind the tile store on
//! disk.
//!
//! The whole sequence is one task on the runtime, started by [`start`]: the
//! host's credentials and sources, the store, the globe, the server. A
//! desktop waits for it before opening its window ([`Launch::wait`]); a phone
//! opens at once and collects it from its loop.
//!
//! [`Launch::wait`]: crate::launch::Launch::wait

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use tuile_core::protocol::InProcessStream;
use tuile_core::source::TileLoader;
use tuile_core::storage::ContentStore;
use tuile_planetary::LayerBudget;
use tuile_storage_foyer::SuspendableStore as FoyerStore;
use tuile_terrain::TerrainHeights;

use crate::embed::{ImageryChoice, TerrainChoice, ViewerHost};
use crate::gate::Gated;
use crate::globe::{Layers, Switched};
use crate::launch::{Launch, Outcome};

/// What the window declares the device's imagery slots through.
pub(crate) type Budget = LayerBudget;
/// What the session's loads wait on while the application is away.
pub(crate) type Gate = crate::gate::Gate;

/// What a headless run asks to have watched: the budget's steps and frames,
/// and the session's loads. Owned, handed to [`bring_up`](crate::offscreen).
#[cfg_attr(not(feature = "control"), allow(dead_code))]
pub(crate) struct Instruments {
    pub step: Box<dyn tuile_core::budget::BudgetObserver + Send>,
    pub frame: Box<dyn tuile_core::budget::BudgetObserver + Send>,
    pub watch: Arc<dyn tuile_core::runtime::LoadWatch>,
}

/// What the plan carries of [`Instruments`] to the session's bring-up: the
/// step observer is given to the server once, the first time it is built.
#[cfg_attr(not(feature = "control"), allow(dead_code))]
pub(crate) struct Attached {
    pub step: std::sync::Mutex<Option<Box<dyn tuile_core::budget::BudgetObserver + Send>>>,
    pub watch: Arc<dyn tuile_core::runtime::LoadWatch>,
}

/// A session that is up: its stream, and everything the window adopts from
/// the globe.
pub(crate) struct Started {
    pub stream: InProcessStream,
    /// The thread the geometry server runs on, to be joined on the way out.
    pub server: Option<std::thread::JoinHandle<()>>,
    /// The budget's signals, shared with the window's pump.
    pub meter: tuile_core::runtime::SharedMeter,
    pub heights: Arc<TerrainHeights>,
    pub layer_budget: Budget,
    /// How the loader holds imagery: told the device's plan once it exists.
    pub imagery_plan: tuile_planetary::ImageryPlanHandle,
    pub switcher: Switcher,
    /// Kept so it can be flushed on the way out: a store that is merely
    /// dropped leaves the disk as cold as it found it.
    pub store: Option<Arc<FoyerStore>>,
    pub gate: Gate,
    /// The runtime the store is flushed on.
    pub runtime: tokio::runtime::Handle,
    /// The session's scene: the globe, and each tileset switched on.
    pub scene: tuile_core::Composite,
    /// What a tileset switched on later is opened with: the host's sources,
    /// and the launch's plan for its traversal.
    pub sources: Arc<dyn crate::embed::Sources>,
    pub plan: Plan,
}

impl Started {
    /// The 3D Tiles drawn over the globe, from the start: none — the window
    /// opens each switched on once the session is up ([`Self::open_tileset`]),
    /// as a page does. Opening one is a round trip to its origin, and a
    /// session must not wait on an origin to start.
    pub(crate) fn take_surfaces(&mut self) -> (Vec<crate::surface::Surface>, Vec<(i64, String)>) {
        (Vec::new(), Vec::new())
    }

    /// Opens the host's tileset `asset` again, after the session is up — a
    /// person switched it back on: added to the scene once its root is in;
    /// the answer arrives on the receiver.
    pub(crate) fn open_tileset(
        &self,
        asset: i64,
        fit: crate::scene::TilesetFit,
    ) -> crate::surface::Opening {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let sources = Arc::clone(&self.sources);
        let config = self.plan.config.clone();
        let (scene, gate) = (self.scene.clone(), self.gate.clone());
        // What the device holds, for a tileset's textures stored compressed:
        // asked at each tile, so it is the choice of the moment.
        let handle = self.imagery_plan.clone();
        let stored: tuile_core::StoredPlanSource =
            Arc::new(move || handle.stored_or(tuile_core::texels::StoredPlan::OFF));
        self.runtime.spawn(async move {
            let opened =
                open_surface(sources.as_ref(), asset, fit, &config, &scene, &gate, stored).await;
            let _ = tx.send(opened);
        });
        rx
    }

    /// Tells the loader how imagery is held from now on — for a JPEG or PNG
    /// tile, and for one stored already compressed: a choice changed under
    /// the session (`crate::app::compression`). What is decoded from then
    /// on is marked for it.
    pub(crate) fn hold_imagery(
        &self,
        plan: tuile_core::texels::ImageryPlan,
        stored: tuile_core::texels::StoredPlan,
    ) {
        self.imagery_plan.set(plan);
        self.imagery_plan.set_stored(stored);
    }

    /// How the loader holds imagery, for the window to tell it the device's
    /// plan.
    pub(crate) fn imagery_plan(&self) -> Option<&tuile_planetary::ImageryPlanHandle> {
        Some(&self.imagery_plan)
    }

    /// The budget's signals, shared with the session.
    pub(crate) fn meter(&self) -> Option<tuile_core::runtime::SharedMeter> {
        Some(std::sync::Arc::clone(&self.meter))
    }

    /// Closes the session down: the stream, then the store, then the server.
    ///
    /// The store is closed *before* the server is joined: the server thread
    /// blocks on the runtime, and the runtime waits for the store's blocking
    /// workers — so waiting for the thread first and only then asking the
    /// store to close is a deadlock by construction. `join_the_server` is a
    /// desktop's: a phone on its way out is given seconds for all of it, and
    /// does not wait for the server.
    pub(crate) fn close(self, patience: std::time::Duration, join_the_server: bool) {
        let Started {
            stream,
            server,
            store,
            runtime,
            ..
        } = self;
        drop(stream);
        crate::native::store::close(store, &runtime, patience);
        if join_the_server {
            if let Some(server) = server {
                if server.join().is_err() {
                    tracing::error!("the geometry server panicked; its last work is lost");
                }
            }
        }
    }

    /// Writes the tile store down and closes it, off the window's thread.
    pub(crate) fn suspend_store(&self) {
        if let Some(store) = self.store.clone() {
            self.runtime.spawn(async move {
                match store.suspend().await {
                    Ok(()) => tracing::info!("tile store written down and closed"),
                    Err(e) => tracing::warn!("the tile store did not close ({e})"),
                }
            });
        }
    }

    /// Opens it again.
    pub(crate) fn resume_store(&self) {
        if let Some(store) = self.store.clone() {
            self.runtime.spawn(async move {
                match store.resume().await {
                    Ok(()) => tracing::info!("tile store open again"),
                    Err(e) => tracing::warn!("the tile store did not open again ({e})"),
                }
            });
        }
    }
}

/// Changes the imagery a running globe drapes.
///
/// Asking is one call that returns at once: resolving a layer is a round trip
/// or two to the host's service, and the window must not wait on it. The
/// resolution runs on the session's async runtime and the answer is collected
/// by the render loop ([`Switcher::poll`]) — the same shape as the location
/// request, for the same reason.
pub(crate) struct Switcher {
    layers: Layers,
    runtime: tokio::runtime::Handle,
    done: (Sender<Switched>, Receiver<Switched>),
}

impl Switcher {
    /// Starts the switch to `layers[layer]`.
    pub(crate) fn ask(&self, layer: usize, choice: &ImageryChoice) {
        let asked = web_time::Instant::now();
        let (layers, done, choice) = (self.layers.clone(), self.done.0.clone(), choice.clone());
        self.runtime.spawn(async move {
            let outcome = layers.switch_to(layer, &choice).await;
            // A closed channel means the window is gone, and with it the
            // point of saying how it went.
            let _ = done.send(Switched {
                layer,
                outcome,
                asked,
            });
        });
    }

    /// The outcome of a switch that has finished resolving, if one has.
    pub(crate) fn poll(&self) -> Option<Switched> {
        self.done.1.try_recv().ok()
    }
}

/// What the launch needs to know, all of it known before the window exists.
#[derive(Clone)]
pub(crate) struct Plan {
    pub host: Arc<dyn ViewerHost>,
    pub terrain: TerrainChoice,
    pub layers: &'static [ImageryChoice],
    pub opening: usize,
    /// Where the tile store lives on disk.
    pub store: std::path::PathBuf,
    pub config: tuile_core::traversal::Config,
    /// The graphics budget the session runs on.
    pub budget: tuile_core::budget::BudgetConfig,
    pub profile: crate::profile::Profile,
    /// See [`crate::launch::START_TIMEOUT`].
    pub timeout: std::time::Duration,
    /// How imagery is held, as far as it is known before the window's
    /// device exists: the person's choice resolved against the adapter
    /// (`App::imagery_plan_before_the_window`). The device confirms it, or
    /// corrects it, once it is up.
    pub imagery_plan: tuile_core::texels::ImageryPlan,
    /// What the same choice does with imagery stored already compressed:
    /// fixed for the session, as the globe is built with it.
    pub stored_imagery: tuile_core::texels::StoredPlan,
    /// What a headless run watches the session with; `None` for everyone
    /// else.
    pub instruments: Option<Arc<Attached>>,
}

/// Starts the launch on `runtime` and returns at once.
pub(crate) fn start(runtime: &tokio::runtime::Handle, plan: Plan) -> Launch {
    let (tx, launch) = Launch::pending();
    let server_runtime = runtime.clone();
    runtime.spawn(async move {
        let outcome = bring_up(plan, server_runtime).await;
        // The window is gone; so is the reader.
        let _ = tx.send(outcome);
    });
    launch
}

async fn bring_up(plan: Plan, runtime: tokio::runtime::Handle) -> Outcome {
    // The host's credentials first, and outside the window: finding them asks
    // nothing of the network, and it may wait on the person. On a Mac, a
    // build whose signature the Keychain has not seen asks whether it may
    // read the token, and the minute spent answering is not the tile
    // service's to account for — counted against it, an answered dialog
    // failed the start-up as a service that "did not answer", with not one
    // request sent.
    let sources = plan.host.connect().await?;
    let timeout = plan.timeout;
    tokio::time::timeout(timeout, bring_up_now(plan, sources, runtime))
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "the tile service did not answer within {} s",
                timeout.as_secs()
            ))
        })
}

async fn bring_up_now(
    plan: Plan,
    sources: Arc<dyn crate::embed::Sources>,
    runtime: tokio::runtime::Handle,
) -> Outcome {
    let store = crate::native::store::open_at(
        &plan.store,
        plan.profile.store_memory_bytes,
        plan.profile.store_disk_bytes,
        plan.profile.clear_damaged_store,
    )
    .await;
    // Decoding and resampling go to their own threads. Left on the server's
    // thread they run one at a time no matter how many loads are in flight —
    // measured at sixty-four outstanding and a single core busy.
    // As many as the profile allows: every core on a desktop, a few on a
    // phone, where the window and the runtime need theirs.
    let decode = Arc::new(tuile_core::offload::ThreadPool::with_threads(
        plan.profile.decode_threads,
    ));
    let globe = crate::globe::assemble(
        Arc::clone(&sources),
        store.clone().map(|s| s as Arc<dyn ContentStore>),
        &plan.terrain,
        &plan.host.surveys(),
        plan.layers,
        plan.opening,
        decode,
        plan.stored_imagery,
    )
    .await
    .map_err(|e| format!("{e:#}"))?;
    // Before the server runs, so the first tile decoded is already held as
    // the person chose.
    globe.plan.set(plan.imagery_plan);
    let gate = Gate::default();
    let loader: Arc<dyn TileLoader> = Arc::new(Gated {
        inner: globe.loader,
        gate: gate.clone(),
    });
    // One scene: the globe under tag 0 (its tiles' ids those of a globe
    // alone), the tilesets beside it as they are switched on.
    let scene = tuile_core::Composite::new();
    scene
        .add_at(0, globe.tree, loader, tuile_core::SourceOptions::default())
        .map_err(|e| format!("the globe could not join the scene: {e}"))?;
    let (stream, server) = tuile_core::runtime::in_process_composite(
        scene.clone(),
        plan.config.clone(),
        plan.budget.clone(),
    )
    .map_err(|e| format!("the graphics budget cannot run: {e}"))?;
    let meter = server.meter();
    let server = match &plan.instruments {
        Some(attached) => {
            let server = server.with_load_watch(Arc::clone(&attached.watch));
            match attached.step.lock().ok().and_then(|mut o| o.take()) {
                Some(observer) => server.with_observer(observer),
                None => server,
            }
        }
        None => server,
    };
    // Every load a task on the runtime's workers, so tiles keep arriving
    // while the server traverses.
    let server = server.with_spawn(tuile_core::runtime::Spawn::Tokio(runtime.clone()));
    // Its own thread, blocking on the runtime: the server's session is one
    // long future that the window talks to over channels.
    let server_runtime = runtime.clone();
    let server = std::thread::Builder::new()
        .name("geometry-server".into())
        .spawn(move || server_runtime.block_on(server.run()))
        .map_err(|e| format!("the geometry server could not start: {e}"))?;
    Ok(Started {
        stream,
        server: Some(server),
        meter,
        heights: globe.heights,
        layer_budget: globe.budget,
        imagery_plan: globe.plan,
        switcher: Switcher {
            layers: globe.layers,
            runtime: runtime.clone(),
            done: channel(),
        },
        store,
        gate,
        runtime,
        scene,
        sources,
        plan,
    })
}

/// Opens one of the host's 3D Tiles tilesets — its root, then a source of
/// the session's scene, its loads behind the session's gate as the globe's
/// are — and gives the surface that takes it out of the scene when dropped.
async fn open_surface(
    sources: &dyn crate::embed::Sources,
    asset: i64,
    fit: crate::scene::TilesetFit,
    globe: &tuile_core::traversal::Config,
    scene: &tuile_core::Composite,
    gate: &Gate,
    stored: tuile_core::StoredPlanSource,
) -> Result<crate::surface::Surface, String> {
    let source = sources.tileset(asset).await?;
    let root = source
        .fetcher
        .fetch(&source.url)
        .await
        .map_err(|e| format!("its root: {e}"))?;
    let tileset = tuile_core::tileset::Tileset::from_json_bytes(&root, &source.url)
        .map_err(|e| format!("its root: {e}"))?;
    let arena = Arc::new(std::sync::RwLock::new(tileset));
    let loader: Arc<dyn TileLoader> = Arc::new(Gated {
        inner: Arc::new(
            tuile_core::TilesetLoader::new(
                Arc::clone(&arena),
                Arc::new(tuile_planetary::Held(Arc::clone(&source.fetcher))),
            )
            .with_stored_plan_from(stored),
        ),
        gate: gate.clone(),
    });
    let tag = scene
        .add(
            Box::new(tuile_core::TilesetTree::new(arena)),
            loader,
            crate::surface::options(globe, fit),
        )
        .map_err(|e| format!("the scene has no room for it: {e}"))?;
    let scene = scene.clone();
    Ok(crate::surface::Surface::new(
        asset,
        tag,
        source.credits,
        move || {
            scene.remove(tag);
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use web_time::Instant;

    /// A host serving one tileset from a file, and nothing else.
    struct OneTileset(url::Url);

    #[async_trait::async_trait]
    impl crate::embed::Sources for OneTileset {
        async fn terrain(
            &self,
            _asset: i64,
        ) -> Result<
            (
                tuile_terrain::LayerJson,
                Arc<dyn tuile_terrain::TerrainSource>,
            ),
            String,
        > {
            Err("no terrain".into())
        }
        async fn imagery(
            &self,
            _asset: i64,
        ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
            Err("no imagery".into())
        }
        async fn tileset(&self, _asset: i64) -> Result<tuile_planetary::TilesetSource, String> {
            Ok(tuile_planetary::TilesetSource {
                url: self.0.clone(),
                fetcher: Arc::new(tuile_core::fetch::FsFetcher),
                credits: vec![tuile_planetary::Credit {
                    text: "Someone".into(),
                    logo: None,
                    link: None,
                }],
            })
        }
    }

    /// **A tileset switched on is a source of the session's scene, and
    /// switched off it leaves it**: no server, no stream, no budget of its
    /// own — the scene's one; traversed at the 3D Tiles error and covering
    /// the ground; its surface, dropped, takes it out. Red with the surface
    /// not leaving: its tag still live after the drop.
    #[test]
    fn a_tileset_switched_on_is_a_source_of_the_scene_and_leaves_it_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tileset.json");
        std::fs::write(
            &path,
            r#"{ "asset": { "version": "1.1" }, "geometricError": 10,
                 "root": { "boundingVolume": { "sphere": [0, 0, 0, 10] },
                           "geometricError": 0, "content": { "uri": "a.glb" } } }"#,
        )
        .expect("the root");
        let sources = OneTileset(url::Url::from_file_path(&path).expect("a url"));
        let scene = tuile_core::Composite::new();
        let globe = tuile_core::traversal::Config::interactive_globe();
        let surface = futures_executor::block_on(open_surface(
            &sources,
            7,
            crate::scene::TilesetFit::default(),
            &globe,
            &scene,
            &Gate::default(),
            Arc::new(|| tuile_core::texels::StoredPlan::OFF),
        ))
        .expect("opened");
        assert_eq!(surface.asset, 7);
        assert_eq!(scene.tags(), vec![surface.tag]);
        assert_eq!(surface.credits.len(), 1);
        let tags = scene.tags();
        assert_eq!(tags.len(), 1, "one source in the scene");
        let options = scene.options(tags[0]).expect("its options");
        assert!(options.covers_ground);
        assert_eq!(options.sse_factor * globe.maximum_screen_space_error, 16.0);
        drop(surface);
        assert!(scene.tags().is_empty(), "the tileset still in the scene");
        assert_eq!(scene.retired(), tags, "its tag waits for the session");
        // One whose content stands on the ground joins the scene so: the
        // ground under it is not refined coarser.
        let kept = futures_executor::block_on(open_surface(
            &sources,
            8,
            crate::scene::TilesetFit {
                covers_ground: false,
                ..Default::default()
            },
            &globe,
            &scene,
            &Gate::default(),
            Arc::new(|| tuile_core::texels::StoredPlan::OFF),
        ))
        .expect("opened");
        let options = scene.options(kept.tag).expect("its options");
        assert!(!options.covers_ground);
        assert_eq!(options.sse_factor * globe.maximum_screen_space_error, 16.0);
    }

    /// A host whose service never answers — the network a phone has in a
    /// lift, or a captive portal. Its credentials are at hand: what stalls
    /// is the service they are for.
    struct Stalled;

    #[async_trait::async_trait]
    impl ViewerHost for Stalled {
        fn identity(&self) -> crate::embed::Identity {
            crate::embed::Identity::default()
        }
        fn terrain(&self) -> TerrainChoice {
            TerrainChoice {
                asset: 1,
                cache: "t".into(),
            }
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            vec![ImageryChoice::new("a", "A", 2, "©")]
        }
        async fn connect(&self) -> Result<Arc<dyn crate::embed::Sources>, String> {
            Ok(Arc::new(Origin(Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            ))))
        }
    }

    /// One that takes `0` to find its credentials: the Keychain asking the
    /// person whether this build may read the token.
    struct Asking(Duration);

    #[async_trait::async_trait]
    impl ViewerHost for Asking {
        fn identity(&self) -> crate::embed::Identity {
            crate::embed::Identity::default()
        }
        fn terrain(&self) -> TerrainChoice {
            Stalled.terrain()
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            Stalled.imagery()
        }
        async fn connect(&self) -> Result<Arc<dyn crate::embed::Sources>, String> {
            tokio::time::sleep(self.0).await;
            Ok(Arc::new(Origin(Arc::new(
                std::sync::atomic::AtomicBool::new(true),
            ))))
        }
    }

    /// One that refuses at once.
    struct Refusing;

    #[async_trait::async_trait]
    impl ViewerHost for Refusing {
        fn identity(&self) -> crate::embed::Identity {
            crate::embed::Identity::default()
        }
        fn terrain(&self) -> TerrainChoice {
            Stalled.terrain()
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            Stalled.imagery()
        }
        async fn connect(&self) -> Result<Arc<dyn crate::embed::Sources>, String> {
            Err("there is no key".into())
        }
    }

    fn plan(host: Arc<dyn ViewerHost>) -> Plan {
        static LAYERS: std::sync::OnceLock<Vec<ImageryChoice>> = std::sync::OnceLock::new();
        Plan {
            host,
            terrain: Stalled.terrain(),
            layers: LAYERS.get_or_init(|| Stalled.imagery()),
            opening: 0,
            store: std::env::temp_dir().join("launch-test"),
            config: tuile_core::traversal::Config::default(),
            budget: crate::profile::Profile::desktop().budget(),
            profile: crate::profile::Profile::desktop(),
            timeout: crate::launch::START_TIMEOUT,
            imagery_plan: tuile_core::texels::ImageryPlan::RGBA8,
            stored_imagery: tuile_core::texels::StoredPlan::OFF,
            instruments: None,
        }
    }

    /// The window's side of a launch that never finishes: every poll returns
    /// at once, with nothing, for as long as anyone asks. This is the
    /// property the phone's watchdog holds the application to — the main
    /// thread is never waiting on the network.
    #[test]
    fn polling_a_stalled_launch_never_waits() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        let mut launch = start(runtime.handle(), plan(Arc::new(Stalled)));
        let began = Instant::now();
        let mut slowest = Duration::ZERO;
        while began.elapsed() < Duration::from_millis(500) {
            let t = Instant::now();
            assert!(launch.poll().is_none(), "a stalled launch answered");
            slowest = slowest.max(t.elapsed());
            std::thread::sleep(Duration::from_millis(16));
        }
        // A liveness bound, not a speed one: a poll that waited on the
        // network would wait the whole start-up; a slow runner does not.
        assert!(
            slowest < Duration::from_millis(250),
            "a poll took {slowest:?}"
        );
        runtime.shutdown_background();
    }

    /// A network that never answers is given up on after the timeout, with a
    /// sentence that says so — not a spinner turning for ever.
    #[test]
    fn a_stalled_launch_times_out() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        let mut stalled = plan(Arc::new(Stalled));
        stalled.timeout = Duration::from_millis(100);
        let outcome = start(runtime.handle(), stalled).wait();
        assert!(
            outcome
                .err()
                .is_some_and(|why| why.contains("did not answer")),
            "a stalled start-up was not called off"
        );
        runtime.shutdown_background();
    }

    /// **The time a person takes to let the application read its token is
    /// not the network's.** A host that finds its credentials after longer
    /// than the start-up's window, with a service that answers at once,
    /// starts. Red with the credentials looked for inside the window: the
    /// start-up was called off as a service that "did not answer", before a
    /// single request — Tuile.app on 22 November, its Keychain dialog
    /// answered twenty seconds after it opened.
    #[test]
    fn the_time_spent_finding_the_credentials_is_not_the_network_s() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut asking = plan(Arc::new(Asking(Duration::from_millis(2500))));
        asking.store = dir.path().join("store");
        asking.profile.store_memory_bytes = 1 << 20;
        asking.profile.store_disk_bytes = 64 << 20;
        asking.timeout = Duration::from_secs(2);
        let started = start(runtime.handle(), asking)
            .wait()
            .expect("a start-up whose credentials took their time");
        started.close(Duration::from_secs(10), true);
        runtime.shutdown_background();
    }

    /// A refusal arrives as the host's own sentence, on a later poll.
    #[test]
    fn a_refused_launch_says_why() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        let mut launch = start(runtime.handle(), plan(Arc::new(Refusing)));
        let deadline = Instant::now() + Duration::from_secs(5);
        let outcome = loop {
            if let Some(outcome) = launch.poll() {
                break outcome;
            }
            assert!(Instant::now() < deadline, "no answer");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(outcome.err().as_deref(), Some("there is no key"));
        assert_eq!(
            start(runtime.handle(), plan(Arc::new(Refusing)))
                .wait()
                .err()
                .as_deref(),
            Some("there is no key")
        );
    }

    /// A host whose origin can be told to answer or not.
    struct Switchable(Arc<std::sync::atomic::AtomicBool>);

    struct Origin(Arc<std::sync::atomic::AtomicBool>);

    impl Origin {
        async fn reachable(&self) -> Result<(), String> {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(())
            } else {
                std::future::pending().await
            }
        }
    }

    struct Tiles;

    #[async_trait::async_trait]
    impl tuile_terrain::TerrainSource for Tiles {
        async fn fetch_tile(
            &self,
            _coord: tuile_terrain::TileCoord,
        ) -> Result<tuile_core::fetch::Fetched<Vec<u8>>, tuile_terrain::TerrainSourceError>
        {
            Err(tuile_terrain::TerrainSourceError::no_such_tile("none here"))
        }
    }

    #[async_trait::async_trait]
    impl crate::embed::Sources for Origin {
        async fn terrain(
            &self,
            _asset: i64,
        ) -> Result<
            (
                tuile_terrain::LayerJson,
                Arc<dyn tuile_terrain::TerrainSource>,
            ),
            String,
        > {
            self.reachable().await?;
            let layer = tuile_terrain::LayerJson::from_slice(
                br#"{"format":"quantized-mesh-1.0","tiles":["{z}/{x}/{y}.terrain"],"maxzoom":10}"#,
            )
            .map_err(|e| e.to_string())?;
            Ok((layer, Arc::new(Tiles)))
        }
        async fn imagery(
            &self,
            _asset: i64,
        ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
            self.reachable().await?;
            Ok(Arc::new(tuile_core::raster::TemplateProvider::new(
                "https://tiles.invalid/{z}/{x}/{y}.png",
                Arc::new(tuile_core::fetch::FsFetcher),
                tuile_core::raster::TilingScheme::web_mercator(),
            )))
        }
    }

    #[async_trait::async_trait]
    impl ViewerHost for Switchable {
        fn identity(&self) -> crate::embed::Identity {
            crate::embed::Identity::default()
        }
        fn terrain(&self) -> TerrainChoice {
            Stalled.terrain()
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            Stalled.imagery()
        }
        async fn connect(&self) -> Result<Arc<dyn crate::embed::Sources>, String> {
            Ok(Arc::new(Origin(Arc::clone(&self.0))))
        }
    }

    /// **A desktop or a phone started with its origins out of reach comes up
    /// at once on the store a session before it left**, and its window is
    /// never kept waiting for the network. Red before the descriptions were
    /// remembered: the start-up waited on the origin until it was called off.
    #[test]
    fn a_session_starts_with_its_origins_out_of_reach() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let reachable = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut online = plan(Arc::new(Switchable(Arc::clone(&reachable))));
        online.store = dir.path().join("store");
        online.profile.store_memory_bytes = 1 << 20;
        online.profile.store_disk_bytes = 64 << 20;
        online.timeout = Duration::from_secs(5);
        // Once with the network, which leaves the store its descriptions.
        let started = start(runtime.handle(), online.clone())
            .wait()
            .expect("an online start");
        started.close(Duration::from_secs(10), true);

        // Then without it.
        reachable.store(false, std::sync::atomic::Ordering::SeqCst);
        let began = Instant::now();
        let started = start(runtime.handle(), online)
            .wait()
            .expect("an offline start");
        let took = began.elapsed();
        assert!(took < Duration::from_secs(2), "the start-up took {took:?}");
        started.close(Duration::from_secs(10), true);
        runtime.shutdown_background();
    }

    /// Sources whose substitute (asset 99) cannot be resolved — a token
    /// never kept, a server that refuses — and that answer everything else.
    struct NoSubstitute(Origin);

    #[async_trait::async_trait]
    impl crate::embed::Sources for NoSubstitute {
        async fn terrain(
            &self,
            asset: i64,
        ) -> Result<
            (
                tuile_terrain::LayerJson,
                Arc<dyn tuile_terrain::TerrainSource>,
            ),
            String,
        > {
            crate::embed::Sources::terrain(&self.0, asset).await
        }
        async fn imagery(
            &self,
            asset: i64,
        ) -> Result<Arc<dyn tuile_core::raster::ImageryProvider>, String> {
            if asset == 99 {
                return Err("the layer \"far\" takes a token and none is kept".into());
            }
            crate::embed::Sources::imagery(&self.0, asset).await
        }
    }

    struct WithSubstitute;

    #[async_trait::async_trait]
    impl ViewerHost for WithSubstitute {
        fn identity(&self) -> crate::embed::Identity {
            crate::embed::Identity::default()
        }
        fn terrain(&self) -> TerrainChoice {
            Stalled.terrain()
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            substituted()
        }
        async fn connect(&self) -> Result<Arc<dyn crate::embed::Sources>, String> {
            Ok(Arc::new(NoSubstitute(Origin(Arc::new(
                std::sync::atomic::AtomicBool::new(true),
            )))))
        }
    }

    /// A layer drawn far from asset 99.
    fn substituted() -> Vec<ImageryChoice> {
        vec![
            ImageryChoice::new("a", "A", 2, "©").with_substitute(crate::embed::SubstituteChoice {
                asset: 99,
                cache: "imagery-far".into(),
                gap: 4,
                hysteresis: 1,
            }),
        ]
    }

    /// **A substitute that cannot be resolved never keeps a session from
    /// opening**: the layer is drawn from its own source, as an unreachable
    /// substitute's is (the substitution doc, §3.4). Red before: the
    /// start-up failed with the substitute's error.
    #[test]
    fn a_substitute_that_cannot_be_resolved_leaves_the_source() {
        static LAYERS: std::sync::OnceLock<Vec<ImageryChoice>> = std::sync::OnceLock::new();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut asked = plan(Arc::new(WithSubstitute));
        asked.layers = LAYERS.get_or_init(substituted).as_slice();
        asked.store = dir.path().join("store");
        asked.profile.store_memory_bytes = 1 << 20;
        asked.profile.store_disk_bytes = 64 << 20;
        asked.timeout = Duration::from_secs(5);
        let started = start(runtime.handle(), asked)
            .wait()
            .expect("a session without its substitute");
        started.close(Duration::from_secs(10), true);
        runtime.shutdown_background();
    }
}
