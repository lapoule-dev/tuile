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
//! The pack refers to its tiles ([`tuile_pack::Content::References`]). With
//! no tile store ([`Ground::store`] `None`), every tile the bake downloads is
//! kept in the private file system as it comes, frame by frame — a reload
//! downloads none of them again — and the render reads those same bytes back
//! ([`crate::kept::KeptTiles`]). With one, the render reads them there. A
//! tile neither holds fails the film, naming it: never a hole.
//!
//! The film is lit as the scene says: its air and look over the defaults,
//! the sun of each frame's instant for a dated scene, casting shadows the
//! bake selects the relief for.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tuile_bake::hosted::{bake_over, Film as Baked, Host, Over};
use tuile_bake::{source_namespace, Cancel, PackContent, SceneName, Tuning};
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
use crate::kept::{KeptTiles, OpfsKept};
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
    /// The physical air even where the scene states none: a farm's
    /// `--atmosphere`. A film under it is lit by its frames' instants: a
    /// scene with no date is refused.
    pub atmosphere: bool,
    /// How much of the sun the relief takes away, 0 to 1: a farm's
    /// `--shadow`. `None`: the look's, which casts none.
    pub shadow: Option<f32>,
    /// How dark a dim light is shown under the physical air, in stops: the
    /// camera's night depth. `None`: the tuning's.
    pub night_ev: Option<f32>,
}

/// Where the film's ground comes from, as the host resolved the scene's
/// sources (an asset, an address, a catalogue entry: the host's business).
pub struct Ground {
    /// What the bake reads the relief and the imagery from, by the
    /// browser's own requests.
    pub sources: Arc<dyn GroundSources>,
    pub terrain: i64,
    pub imagery: Option<i64>,
    /// The tile store holding the sources' tiles, when there is one;
    /// `None`: what the bake downloads is kept in the page.
    pub store: Option<Store>,
}

/// A tile store the render reads the pack's tiles in.
pub struct Store {
    /// HTTP ranges over a served store ([`crate::ranged::Ranged`]), or any
    /// bucket.
    pub objects: Arc<dyn Objects>,
    /// Its layers of the relief and the imagery.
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
    // Where the downloaded tiles are kept, when no store holds them.
    let kept_tiles = match &ground.store {
        Some(_) => None,
        None => Some(Arc::new(
            OpfsKept::open(&format!("tuile-film/{}/tiles", job.name)).await?,
        )),
    };
    let (terrain_layer, imagery_layer) = match &ground.store {
        Some(store) => (store.terrain_layer.clone(), store.imagery_layer.clone()),
        None => (
            source_namespace(ground.terrain),
            ground.imagery.map(source_namespace).unwrap_or_default(),
        ),
    };
    let look = look_of(&film, job.atmosphere, job.shadow, job.night_ev)?;
    // The relief that casts into a frame is selected only for a film that
    // draws shadows.
    let suns = if look.shadow > 0.0 {
        views_suns(&film, frames)
    } else {
        Vec::new()
    };
    let packed = bake_over(
        baked(
            &film,
            &views,
            viewport,
            (terrain_layer.clone(), imagery_layer.clone()),
            suns,
            cancel,
        ),
        Over {
            sources: ground.sources.clone(),
            terrain: ground.terrain,
            imagery: ground.imagery,
            night: None,
            cache: kept_tiles
                .clone()
                .map(|kept| kept as Arc<dyn tuile_core::storage::ContentStore>),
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
    let tiles_objects: Arc<dyn Objects> = match &ground.store {
        Some(store) => store.objects.clone(),
        None => {
            // A store of no layer, its layers kept beside it.
            let empty = Opfs::open(&format!("tuile-film/{}/store", job.name))
                .await
                .map_err(|e| e.to_string())?;
            empty
                .put("catalog.json", br#"{"layers": []}"#.to_vec())
                .await
                .map_err(|e| e.to_string())?;
            Arc::new(empty)
        }
    };
    let packs = OpfsChunks::open(&format!("{under}/packs")).await?;
    let tiles = OpfsChunks::open(&format!("{under}/tiles")).await?;
    let kept = OpfsKept::open(&format!("{under}/kept")).await?;
    let mut sources = Sources::over(
        runs.clone(),
        tiles_objects.clone(),
        Cache::with(runs.clone(), packs),
        Cache::with(tiles_objects, tiles),
        Arc::new(kept),
    )
    .await
    .map_err(|e| e.to_string())?;
    if let Some(kept) = kept_tiles {
        let geographic = match ground.imagery {
            Some(asset) => {
                let provider = ground.sources.imagery(asset).await?;
                provider.tiling_scheme().root_tiles_x == 2
            }
            None => false,
        };
        let mut layers = KeptTiles::new(kept).terrain(&terrain_layer);
        if !imagery_layer.is_empty() {
            layers = layers.imagery(&imagery_layer, geographic);
        }
        sources.store.tiles = sources.store.tiles.view().with_kept(Arc::new(layers));
    }
    let pack = Film::of(sources.packs.objects.as_ref(), &[pack_key.as_str()])
        .await
        .map_err(|e| e.to_string())?;
    let order = Order {
        supersample: job.supersample.clamp(1, 2),
        fps: job.fps.round().max(1.0) as u32,
        // No grade is kept beside a page's packs.
        tone: Tone::Off,
        look,
        // A dated scene: each frame lit by its own instant, which its
        // overlays place ([`tuile_film::Overlays::light`]).
        clock: film.instant(1).map(|start_utc| tuile_tape::Clock {
            start_utc,
            seconds_per_frame: 0.0,
        }),
        ..Order::default()
    };
    let mut overlays = film.overlays(order.look);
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

/// The look the scene states over the defaults, its physical air when it
/// asks for one: what a machine's film of it is lit by.
fn look_of(
    film: &SceneFilm,
    atmosphere: bool,
    shadow: Option<f32>,
    night_ev: Option<f32>,
) -> Result<Look, String> {
    let mut air = tuile_atmosphere::AirTuning::default();
    film.tune(&mut air);
    let mut look = Look::default().tuned(&air);
    if film.lit() || atmosphere {
        if film.instant(1).is_none() {
            return Err(
                "a film under the physical air is lit by its frames' instants: \
                        the scene states no date"
                    .into(),
            );
        }
        look.atmosphere = Some(air.params);
    }
    if let Some(depth) = night_ev.filter(|d| d.is_finite() && *d > 0.0) {
        look.camera.night_depth_ev = depth;
    }
    if let Some(strength) = shadow {
        look.shadow = strength.clamp(0.0, 1.0);
    }
    Ok(look)
}

/// The sun of each frame's instant, for the bake to select the relief that
/// casts a shadow into it; none for a scene with no date.
fn views_suns(film: &SceneFilm, frames: u32) -> Vec<glam::DVec3> {
    (1..=frames)
        .map_while(|frame| film.instant(frame))
        .map(|t| tuile_atmosphere::Sun::at_unix_seconds(t).direction_ecef)
        .filter(|sun| sun.is_finite())
        .collect()
}

/// The bake of the whole film, by reference into the layers named.
fn baked(
    film: &SceneFilm,
    views: &[BakedView],
    viewport: [f64; 2],
    (terrain_layer, imagery_layer): (String, String),
    suns: Vec<glam::DVec3>,
    cancel: Cancel,
) -> Baked {
    let suns = if suns.len() == views.len() {
        suns
    } else {
        Vec::new()
    };
    Baked {
        poses: views.iter().map(posed).collect(),
        suns,
        frames: (1, views.len() as u32),
        viewport: (viewport[0], viewport[1]),
        scene: SceneName::OfPoses {
            settings: format!("{film:?}"),
        },
        culling: "full".into(),
        content: PackContent {
            content: tuile_pack::Content::References,
            terrain_layer,
            imagery_layer,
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
