// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film made in a page from a scene document: [`start`].
//!
//! ```text
//!   scene document + Hosted ──▶ SceneFilm ──▶ lanes (Cut) ──▶ make (tuile_film::make)
//!       bake workers:   bake_over (the browser fetches) ──▶ packs (OPFS)
//!       render workers: render_part (WebGPU + WebCodecs) ──▶ parts (OPFS)
//!   page: the parts joined ──▶ film.mp4 (OPFS)
//! ```
//!
//! The bake and the render are the ones every host makes a film with; every
//! tile is downloaded by the browser, from the sources the host gives. The
//! film is cut into packs and parts as a farm cuts one ([`Cut`]); its packs
//! are baked and its parts rendered on workers ([`crate::work`]), as many
//! at once as the machine holds ([`crate::crew`]): a render begins as soon
//! as its own pack is there. The page reads the scene, the ground under the
//! camera and the camera module once, and joins the parts.
//!
//! The steps are driven by the durable engine (`tuile_durable`), every step
//! that ends written to the film's history in the page's IndexedDB
//! ([`history_name`]): started again under the same name after a reload —
//! or after [`Running::leave`] — the film resumes, and what ended is not
//! done again.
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

use tuile_bake::hosted::{Film as Baked, Host};
use tuile_bake::{source_namespace, Cancel, PackContent, SceneName, Tuning};
use tuile_core::budget::Micros;
use tuile_core::traversal::Config;
use tuile_durable::{indexed_db, produce_in, Error as Unmade, Many, Session};
use tuile_film::artifacts::Artifacts;
use tuile_film::parts::{lanes, Stretch, PART_FRAMES};
use tuile_film::{BakedView, Hosted, Look, SceneFilm};
use tuile_film_render::Order;
use tuile_planetary::Sources as GroundSources;
use tuile_repository::Objects;

use crate::crew::{Crew, Machine, RenderNeed};
use crate::opfs::Opfs;
use crate::part::{Encoding, Preview};
use crate::work::{directory, keys, Brief, PageSteps, Pool, Workers};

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
    /// Where the host keeps authors' camera modules, looked in first, by
    /// digest; then the page's private files, then the scene's address.
    pub modules: Vec<Arc<dyn tuile_module::ModuleStore>>,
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
    /// What each render worker shows of what it draws, as
    /// [`Progress::Preview`]: a picture every [`Preview::every`]. `None`:
    /// nothing is made.
    pub preview: Option<Preview>,
    /// The workers it is made on.
    pub workers: Workers,
    /// How it is cut into packs and parts.
    pub cut: Cut,
}

/// How a film is cut: the film's, never the machine's
/// ([`tuile_film::parts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// Frames to a pack, baked each once.
    pub pack_frames: u32,
    /// Frames to a part, rendered each on its own; a part never straddles
    /// two packs.
    pub part_frames: u32,
}

impl Default for Cut {
    /// A farm's: packs of [`PART_FRAMES`], parts of half as many.
    fn default() -> Self {
        Self {
            pack_frames: PART_FRAMES,
            part_frames: PART_FRAMES / 2,
        }
    }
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
    /// Its tiles being chosen, frame by frame, and downloaded: on so many
    /// bake and render workers.
    Baking { bakes: usize, renders: usize },
    /// A pack made, of so many bytes.
    Baked { bytes: usize },
    /// `frame` frames of `of` drawn and encoded, whichever parts they are of.
    Rendered { frame: u32, of: u32 },
    /// What render worker `worker` (from 0, a place a worker gone leaves
    /// to the next) drew at the film's `frame`: a picture of
    /// [`Preview::width`], for the host to draw and close. Only when the
    /// job asks ([`Job::preview`]).
    Preview {
        worker: usize,
        frame: u32,
        picture: web_sys::ImageBitmap,
    },
    /// The film, of so many bytes, kept under `key` in the private files.
    Done { key: String, bytes: usize },
}

/// A film being made.
pub struct Running {
    stop: Rc<Cell<bool>>,
    pool: Rc<RefCell<Option<Rc<Pool>>>>,
    history: Rc<RefCell<Option<Arc<indexed_db::IndexedDbHistory>>>>,
    done: futures_channel::oneshot::Receiver<Result<Vec<u8>, String>>,
}

impl Running {
    /// Stops the film: its workers are ended, nothing more is begun, and
    /// [`Self::done`] fails.
    pub fn stop(&self) {
        self.stop.set(true);
        if let Some(pool) = self.pool.borrow().as_ref() {
            pool.stop();
        }
    }

    /// Leaves the film as a page that goes away leaves it: its history
    /// closed first, so that nothing more is written to it, then its workers
    /// ended. Started again under its name, it resumes from where its
    /// history stops: what ended is not done again.
    pub fn leave(&self) {
        if let Some(history) = self.history.borrow().as_ref() {
            history.close();
        }
        if let Some(pool) = self.pool.borrow().as_ref() {
            pool.stop();
        }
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
    let pool = Rc::new(RefCell::new(None));
    let history = Rc::new(RefCell::new(None));
    let on: Rc<RefCell<dyn FnMut(Progress)>> = Rc::new(RefCell::new(on));
    {
        let (stop, pool, history) = (stop.clone(), pool.clone(), history.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let slots = Slots {
                pool: pool.clone(),
                history,
            };
            let made = make(job, hosted, ground, on, stop, slots).await;
            // A film made or failed ends its workers.
            if let Some(pool) = pool.borrow_mut().take() {
                pool.stop();
            }
            let _ = sender.send(made);
        });
    }
    Running {
        stop,
        pool,
        history,
        done,
    }
}

/// What a running film holds that its host may end: its workers, its
/// history.
struct Slots {
    pool: Rc<RefCell<Option<Rc<Pool>>>>,
    history: Rc<RefCell<Option<Arc<indexed_db::IndexedDbHistory>>>>,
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
    slots: Slots,
) -> Result<Vec<u8>, String> {
    let hosted = crate::modules::hosted_with_modules(&job.document, hosted, &job.modules).await?;
    let film = SceneFilm::of_hosted(&job.document, job.fps, &hosted).map_err(|e| e.to_string())?;
    film.made_in_a_page().map_err(|e| e.to_string())?;
    let (film, heights) = match film.ground_wanted() {
        Some(wanted) => {
            let (_, relief) = ground.sources.terrain(ground.terrain).await?;
            let heights = tuile_terrain::heights_at(relief.as_ref(), wanted.level, &wanted.places)
                .await
                .map_err(|e| format!("the ground under the camera: {e}"))?;
            (
                film.over_ground(&heights).map_err(|e| e.to_string())?,
                Some(heights),
            )
        }
        None => (film, None),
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
    let lanes = lanes(whole, job.cut.pack_frames, job.cut.part_frames)
        .ok_or_else(|| format!("a cut of no frame: {:?}", job.cut))?;
    let files = Opfs::open(&directory(&job.name))
        .await
        .map_err(|e| e.to_string())?;
    if stop.get() {
        return Err("stopped".into());
    }

    let (terrain_layer, imagery_layer) = match &ground.store {
        Some(store) => (store.terrain_layer.clone(), store.imagery_layer.clone()),
        None => (
            source_namespace(ground.terrain),
            ground.imagery.map(source_namespace).unwrap_or_default(),
        ),
    };
    let geographic = match (&ground.store, ground.imagery) {
        (None, Some(asset)) => {
            let provider = ground.sources.imagery(asset).await?;
            provider.tiling_scheme().root_tiles_x == 2
        }
        _ => false,
    };
    // Refused here, before any worker: a scene with no date under the air.
    look_of(&film, job.atmosphere, job.shadow, job.night_ev)?;
    let brief = Brief {
        document: job.document.to_canonical_json(),
        fps: job.fps,
        size: job.size,
        supersample: job.supersample,
        video: job.encoding.video.into(),
        bits_per_second: job.encoding.bits_per_second,
        key_every: job.encoding.key_every,
        name: job.name.clone(),
        heights,
        terrain_layer,
        imagery_layer,
        geographic,
        atmosphere: job.atmosphere,
        shadow: job.shadow,
        night_ev: job.night_ev,
        preview: job.preview,
        context: job.workers.context.clone(),
    };
    let order = Order::default();
    let need = RenderNeed {
        width: job.size[0],
        height: job.size[1],
        supersample: job.supersample.clamp(1, 2),
        ahead: order.ahead.bytes,
    }
    .bytes();
    let machine = job.workers.machine.unwrap_or_else(browser_machine);
    let crew = match job.workers.count {
        Some(count) => Crew::stated(machine, need, count)?,
        None => Crew::new(machine, need),
    };
    let many = Many {
        bakes: crew.bakes(),
        renders: crew.renders(),
        // A step whose worker died, or whose GPU gave out, is tried again
        // on another.
        tries: 3,
        recoveries: 0,
    };
    let bound = crew.bake_bound();
    let rendered = Rc::new(Cell::new(0u32));
    let frame = {
        let (on, rendered, stop) = (on.clone(), rendered.clone(), stop.clone());
        Rc::new(move || {
            rendered.set(rendered.get() + 1);
            if !stop.get() {
                said(
                    &on,
                    Progress::Rendered {
                        frame: rendered.get(),
                        of: frames,
                    },
                );
            }
        }) as Rc<dyn Fn()>
    };
    let preview = job.preview.map(|_| {
        let (on, stop) = (on.clone(), stop.clone());
        Rc::new(move |worker, frame, picture: web_sys::ImageBitmap| {
            if stop.get() {
                picture.close();
            } else {
                said(
                    &on,
                    Progress::Preview {
                        worker,
                        frame,
                        picture,
                    },
                );
            }
        }) as crate::work::Previewed
    });
    let pool = Rc::new(Pool::new(
        job.workers.make.clone(),
        &brief,
        crew,
        frame,
        preview,
    )?);
    *slots.pool.borrow_mut() = Some(pool.clone());
    if stop.get() {
        pool.stop();
        return Err("stopped".into());
    }
    said(
        &on,
        Progress::Baking {
            bakes: many.bakes,
            renders: many.renders,
        },
    );
    let parts: Vec<Stretch> = lanes.iter().flat_map(|lane| lane.parts.clone()).collect();
    let steps = PageSteps {
        pool,
        bound,
        baked: {
            let on = on.clone();
            Rc::new(move |bytes| said(&on, Progress::Baked { bytes }))
        },
        files: files.clone(),
        parts,
    };
    // The film's history, in the page's IndexedDB under its name: started
    // again under it after a reload, it resumes.
    let history = Arc::new(indexed_db::open(&history_name(&job.name)).await?);
    *slots.history.borrow_mut() = Some(history.clone());
    let session = Session {
        instance: &job.name,
        poll: POLL,
        claim: CLAIM,
    };
    // The page's steps hold the page's handles: neither `Send` nor `Sync`,
    // as the engine allows in a page.
    #[allow(clippy::arc_with_non_send_sync)]
    let steps = Arc::new(steps);
    let made = produce_in(history, steps, lanes, whole, many, &session).await;
    if stop.get() {
        return Err("stopped".into());
    }
    let bytes = made.map_err(|unmade| match unmade {
        Unmade::Stopped(why) => format!("stopped: {why}"),
        other => other.to_string(),
    })?;
    let key = keys().film();
    let mp4 = files
        .get(&key)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("the film: not kept under {key}"))?;
    if mp4.len() != bytes {
        return Err(format!(
            "the film: {} bytes kept under {key}, {bytes} joined",
            mp4.len()
        ));
    }
    said(
        &on,
        Progress::Done {
            key,
            bytes: mp4.len(),
        },
    );
    Ok(mp4)
}

/// How often the engine reads its history again.
const POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// How long a step's claim holds once its page is gone, before the step is
/// done again by the page that resumes: renewed while the step runs.
const CLAIM: std::time::Duration = std::time::Duration::from_secs(10);

/// The IndexedDB database production `name`'s history is kept in.
pub fn history_name(name: &str) -> String {
    format!("tuile-film-{name}")
}

/// The machine as the page's browser says it is.
fn browser_machine() -> Machine {
    let navigator = web_sys::window().map(|w| w.navigator());
    let cores = navigator
        .as_ref()
        .map(|n| n.hardware_concurrency() as usize)
        .unwrap_or(1);
    let memory = navigator
        .and_then(|n| js_sys::Reflect::get(&n, &"deviceMemory".into()).ok())
        .and_then(|m| m.as_f64());
    Machine::said(cores, memory)
}

/// The look the scene states over the defaults, its physical air when it
/// or its host (`atmosphere`) asks for one, the relief's `shadow` and the
/// night's depth (`night_ev`) as the host asks: what a machine's film of it
/// is lit by. Under the physical air, a scene with no date is refused.
pub fn look_of(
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
pub(crate) fn views_suns(film: &SceneFilm, frames: u32) -> Vec<glam::DVec3> {
    (1..=frames)
        .map_while(|frame| film.instant(frame))
        .map(|t| tuile_atmosphere::Sun::at_unix_seconds(t).direction_ecef)
        .filter(|sun| sun.is_finite())
        .collect()
}

/// The bake of `views`, frames 1 on, by reference into the layers named.
pub(crate) fn baked(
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

/// The bake's host in a page or a worker: its work done where it is asked,
/// its time the page's, a frame given all the time it takes.
pub(crate) fn bake_host() -> Host {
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
