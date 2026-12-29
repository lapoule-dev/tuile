// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film made in a page from a scene document: [`start`].
//!
//! ```text
//!   scene document + Hosted ──▶ SceneFilm ──▶ bake_over (the browser fetches) ──▶ pack (OPFS)
//!                                                                             │
//!            film.mp4 (OPFS) ◀── render_part (WebGPU + WebCodecs) ◀──────────┘
//! ```
//!
//! The bake and the render are the ones every host makes a film with; every
//! tile is downloaded by the browser, from the sources the host gives. This
//! first form makes the film as one pack and one part, in the page's own
//! thread: workers, several parts at once and a production resumed after a
//! reload come on top of it, without changing what a host calls.
//!
//! The pack refers to its tiles ([`tuile_pack::Content::References`]); the
//! render reads them in the tile store the host names ([`Ground::tiles`]),
//! under the layers [`Ground::terrain_layer`] and [`Ground::imagery_layer`].
//! A tile the store does not hold fails the film, naming it: never a hole.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tuile_bake::hosted::{bake_over, Film as Baked, Host, Over};
use tuile_bake::{Cancel, PackContent, SceneName, Tuning};
use tuile_core::budget::Micros;
use tuile_core::traversal::Config;
use tuile_film::artifacts::{Artifacts, Keys};
use tuile_film::parts::Stretch;
use tuile_film::{BakedView, Hosted, Look, SceneFilm};
use tuile_film_render::observe::FrameOut;
use tuile_film_render::source::Cache;
use tuile_film_render::{Film, Observer, Order, Sources, Tone};
use tuile_planetary::Sources as GroundSources;
use tuile_repository::Objects;

use crate::chunks::OpfsChunks;
use crate::kept::OpfsKept;
use crate::opfs::Opfs;
use crate::part::{render_part, webgpu, Encoding};

/// What a film is made of.
pub struct Job {
    pub document: tuile_scene::Document,
    /// Pictures a second.
    pub fps: f64,
    /// The picture's size, in pixels.
    pub size: [u32; 2],
    /// Samples a pixel, a side: 1 or 2.
    pub supersample: u32,
    pub encoding: Encoding,
    /// The production's name: its directory in the private file system.
    pub name: String,
}

/// Where the film's ground comes from, as the host resolved the scene's
/// sources (an asset, an address, a catalogue entry: the host's business).
pub struct Ground {
    /// What the bake reads the relief and the imagery from, by the
    /// browser's own requests.
    pub sources: Arc<dyn GroundSources>,
    pub terrain: i64,
    pub imagery: Option<i64>,
    /// The tile store the render reads the pack's tiles in: HTTP ranges
    /// over a served store ([`crate::ranged::Ranged`]), or any bucket.
    pub tiles: Arc<dyn Objects>,
    /// The store's layers of the relief and the imagery.
    pub terrain_layer: String,
    pub imagery_layer: String,
}

/// Where a film is.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// Its scene read, its frames counted.
    Planned { frames: u32 },
    /// Its tiles being chosen, frame by frame, and downloaded.
    Baking,
    /// Its pack made, of so many bytes.
    Baked { bytes: usize },
    /// `frame` of `of` drawn and encoded.
    Rendered { frame: u32, of: u32 },
    /// The film, of so many bytes, kept under `key` in the private files.
    Done { key: String, bytes: usize },
}

/// A film being made.
pub struct Running {
    stop: Rc<Cell<bool>>,
    cancel: Cancel,
    done: futures_channel::oneshot::Receiver<Result<Vec<u8>, String>>,
}

impl Running {
    /// Stops the film: nothing more is begun, and [`Self::done`] fails.
    pub fn stop(&self) {
        self.stop.set(true);
        self.cancel.cancel();
    }

    /// The film's MP4, once made, or why it was not.
    pub async fn done(self) -> Result<Vec<u8>, String> {
        self.done
            .await
            .unwrap_or_else(|_| Err("the film's page went away".into()))
    }
}

/// Starts making `job`'s film, in the page, by a host with `hosted` (the
/// extensions and camera modules the scene may name), over `ground`;
/// `on` is told where it is.
pub fn start(
    job: Job,
    hosted: Hosted,
    ground: Ground,
    on: impl FnMut(Progress) + 'static,
) -> Running {
    let (sender, done) = futures_channel::oneshot::channel();
    let stop = Rc::new(Cell::new(false));
    let cancel = Cancel::new();
    let on: Rc<RefCell<dyn FnMut(Progress)>> = Rc::new(RefCell::new(on));
    {
        let (stop, cancel) = (stop.clone(), cancel.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let made = make(job, hosted, ground, on, stop, cancel).await;
            let _ = sender.send(made);
        });
    }
    Running { stop, cancel, done }
}

fn said(progress: &Rc<RefCell<dyn FnMut(Progress)>>, what: Progress) {
    if let Ok(mut on) = progress.try_borrow_mut() {
        on(what);
    }
}

async fn make(
    job: Job,
    hosted: Hosted,
    ground: Ground,
    on: Rc<RefCell<dyn FnMut(Progress)>>,
    stop: Rc<Cell<bool>>,
    cancel: Cancel,
) -> Result<Vec<u8>, String> {
    let film = SceneFilm::of_hosted(&job.document, job.fps, &hosted).map_err(|e| e.to_string())?;
    let film = match film.ground_wanted() {
        Some(wanted) => {
            let (_, relief) = ground.sources.terrain(ground.terrain).await?;
            let heights = tuile_terrain::heights_at(relief.as_ref(), wanted.level, &wanted.places)
                .await
                .map_err(|e| format!("the ground under the camera: {e}"))?;
            film.over_ground(&heights).map_err(|e| e.to_string())?
        }
        None => film,
    };
    let viewport = [f64::from(job.size[0]), f64::from(job.size[1])];
    let views = film.views(viewport).map_err(|e| e.to_string())?;
    let frames = views.len() as u32;
    if frames == 0 {
        return Err("a film of no frame".into());
    }
    said(&on, Progress::Planned { frames });
    let whole = Stretch {
        first: 1,
        last: frames,
    };
    let files = Opfs::open(&format!("tuile-film/{}", job.name))
        .await
        .map_err(|e| e.to_string())?;
    let keys = Keys::new("packs", "film");
    let pack_key = keys.pack(whole);

    if stop.get() {
        return Err("stopped".into());
    }
    said(&on, Progress::Baking);
    let packed = bake_over(
        baked(&film, &views, viewport, &ground, cancel),
        Over {
            sources: ground.sources.clone(),
            terrain: ground.terrain,
            imagery: ground.imagery,
            night: None,
            cache: None,
        },
        host(),
    )
    .await?;
    said(
        &on,
        Progress::Baked {
            bytes: packed.bytes.len(),
        },
    );
    files
        .put(&pack_key, packed.bytes)
        .await
        .map_err(|e| e.to_string())?;

    if stop.get() {
        return Err("stopped".into());
    }
    let runs: Arc<dyn Objects> = Arc::new(files.clone());
    let under = format!("tuile-film/{}/cache", job.name);
    let packs = OpfsChunks::open(&format!("{under}/packs")).await?;
    let tiles = OpfsChunks::open(&format!("{under}/tiles")).await?;
    let kept = OpfsKept::open(&format!("{under}/kept")).await?;
    let sources = Sources::over(
        runs.clone(),
        ground.tiles.clone(),
        Cache::with(runs.clone(), packs),
        Cache::with(ground.tiles.clone(), tiles),
        Arc::new(kept),
    )
    .await
    .map_err(|e| e.to_string())?;
    let pack = Film::of(sources.packs.objects.as_ref(), &[pack_key.as_str()])
        .await
        .map_err(|e| e.to_string())?;
    let order = Order {
        supersample: job.supersample.clamp(1, 2),
        fps: job.fps.round().max(1.0) as u32,
        tone: Tone::Off,
        ..Order::default()
    };
    let mut overlays = film.overlays(Look::default());
    let mut told = Told {
        on: on.clone(),
        of: frames,
        stop: stop.clone(),
    };
    let gpu = webgpu().await?;
    let rendered = render_part(
        gpu,
        &sources,
        &pack,
        &order,
        job.encoding,
        &mut overlays,
        &mut told,
    )
    .await?;
    if stop.get() {
        return Err("stopped".into());
    }
    // One part, one film: the part is the film.
    let key = keys.film();
    files
        .put(&key, rendered.mp4.clone())
        .await
        .map_err(|e| e.to_string())?;
    said(
        &on,
        Progress::Done {
            key,
            bytes: rendered.mp4.len(),
        },
    );
    Ok(rendered.mp4)
}

/// The bake of the whole film, by reference into the host's store.
fn baked(
    film: &SceneFilm,
    views: &[BakedView],
    viewport: [f64; 2],
    ground: &Ground,
    cancel: Cancel,
) -> Baked {
    Baked {
        poses: views.iter().map(posed).collect(),
        suns: Vec::new(),
        frames: (1, views.len() as u32),
        viewport: (viewport[0], viewport[1]),
        scene: SceneName::OfPoses {
            settings: format!("{film:?}"),
        },
        culling: "full".into(),
        content: PackContent {
            content: tuile_pack::Content::References,
            terrain_layer: ground.terrain_layer.clone(),
            imagery_layer: ground.imagery_layer.clone(),
            ..PackContent::embedded()
        },
        traversal: Config::default(),
        tuning: Tuning::default(),
        max_level: None,
        bake_max_size: 2048,
        terrain_errors_allowed: tuile_terrain::tree::ERRORS_ALLOWED,
        release_beyond: Some(256 << 20),
        cancel,
    }
}

fn posed(view: &BakedView) -> tuile_tape::Frame {
    tuile_tape::Frame {
        position: view.position,
        direction: view.direction,
        up: view.up,
        fovy: view.fovy_rad,
    }
}

/// The bake's host in a page: its work done where it is asked, its time the
/// page's, a frame given all the time it takes.
fn host() -> Host {
    let began = web_time::Instant::now();
    let last = AtomicU64::new(0);
    Host {
        work: tuile_core::offload::inline(),
        clock: Arc::new(move || {
            // Never backwards, whatever the page's clock does.
            let now = began.elapsed().as_micros() as u64;
            Micros(last.fetch_max(now, Ordering::Relaxed).max(now))
        }),
        after: Arc::new(|_| Box::pin(std::future::pending())),
        breather: None,
    }
}

/// Tells the host each frame rendered.
struct Told {
    on: Rc<RefCell<dyn FnMut(Progress)>>,
    of: u32,
    stop: Rc<Cell<bool>>,
}

impl Observer for Told {
    fn frame(&mut self, frame: &FrameOut<'_>) {
        if !self.stop.get() {
            said(
                &self.on,
                Progress::Rendered {
                    frame: frame.index + 1,
                    of: self.of,
                },
            );
        }
    }
}
