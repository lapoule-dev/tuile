// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The viewer headless, and the API that drives it — for tests, and for
//! debug builds a device is driven through.
//!
//! # The same viewer, the same world
//!
//! [`Headless`] is the application every window runs, on the session every
//! window runs:
//!
//! - **the sources** are the host's ([`Start::host`]): the real terrain and
//!   imagery, asked over the network the way the application asks them;
//! - **the store** is the tile store on disk, in the directory a run names
//!   ([`Start::store`]): a fresh one is a cold start, one an earlier run left
//!   is a warm one;
//! - **the session** is brought up as the application brings it up: the
//!   runtime and its threads, the geometry server on a thread of its own, the
//!   loads as tasks;
//! - **time** is the wall's: a step is one refresh of the display the run
//!   says it has ([`Start::refresh_hz`]), and a step that runs long misses
//!   refreshes as a frame on a screen does;
//! - **the device** is said, not asked: a desktop's numbers or a phone's,
//!   from a memory a test states ([`Device`]).
//!
//! Only the ends differ from a window: the frame is drawn into a texture per
//! eye ([`Eyes`]) and read back after every frame through the readback
//! buffer, and every eye is scanned for ground left the clear colour. The
//! read-back has two policies, chosen by who drives ([`Start::capture`]):
//! synchronous — the step waits for its frame and its scan, so [`State::eyes`]
//! and [`Headless::picture`] are the frame just drawn — or streaming into a
//! [`FrameSink`], which never waits and judges itself
//! ([`Headless::capture_verdict`]).
//!
//! # Reading it
//!
//! Through the numbers the engine publishes — `tuile_core::metrics`, the
//! series `tuile-metrics` exports — never through accessors of its own. A
//! [`State`] is one step's: the view a script reads (the scripting
//! snapshot), the metrics as a [`Snapshot`] since the run began, what each
//! eye's scan found, and what every [`Observer`] added.
//!
//! # The session log
//!
//! A run may write itself down as one MCAP file ([`Start::log`]), on the
//! timeline a tape keeps: the camera on `/camera` — a tape, which
//! `TUILE_REPLAY` and [`Headless::fly`] fly again — each step's [`State`] on
//! `/state`, each observer on its own topic and, as [`Start::pictures`]
//! says, the eyes' pictures: on `/frame` for one eye, which
//! `tuile-scan-black` reads, or `/eye/<n>/frame`.
//!
//! # Driving it
//!
//! [`Action`]s — a jump or a glide of the eye (a steering command, on the
//! queue a URL arrives on), a finger, the wheel, a resize, the density,
//! memory pressure, the background — one at a time with [`Headless::act`],
//! or as a [`Series`] timed in seconds ([`Headless::play`]); a tape with
//! [`Headless::fly`]. [`patterns`] holds the motion patterns of the budget's
//! specification, and [`verdict`] holds a run — live, or read back from its
//! session log — to the specification's obligations. The runner that plays
//! the patterns on the real catalog is the host's: `examples/wgpu-viewer`,
//! `cargo run --example headless`.
//!
//! # The socket
//!
//! [`Headless::listen`] serves the same commands to other programs: JSON, one
//! request a line, on a loopback address only — see [`socket`].
//!
//! One headless viewer per process at a time: the numbers it reads are the
//! process's.

mod capture;
#[cfg(test)]
mod capture_run;
mod log;
pub mod patterns;
mod series;
pub mod socket;
mod topics;
pub mod verdict;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use web_time::Instant;

pub use crate::app::capture::{
    CaptureSettings, DepthBasis, Discard, FrameSink, Keep, Kept, SinkFactory, SinkRole,
};
pub use crate::app::playback::Pace;
#[cfg(test)]
pub(crate) use capture::{judge, Evidence, Tape as TapeEnd};
pub use capture::{CaptureVerdict, RunLatency};
pub use log::{BudgetTopics, Observer, Pictures};
pub use series::{Action, Finger, Pressure, Series};
pub use topics::{Handover, TopicsOptions};
pub use tuile_core::metrics::Snapshot;
pub use tuile_wgpu::{compression_named, ImageryCompression};
pub use verdict::{Obligations, Report, Verdict};

use crate::app::{App, Rig, Turn};
use crate::embed::ViewerHost;
pub use crate::offscreen::{Refused, View};
use crate::steer::Request;

/// The eyes a frame is drawn for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Eyes {
    /// One, as a window has.
    Mono,
    /// A headset's pair, `separation` metres apart — 0.063 for a person.
    Stereo { separation: f64 },
}

impl Eyes {
    fn rig(self) -> Rig {
        match self {
            Self::Mono => Rig::MONO,
            Self::Stereo { separation } => Rig {
                eyes: 2,
                separation,
            },
        }
    }

    /// How many.
    pub fn count(self) -> usize {
        self.rig().eyes
    }
}

/// What a streaming run keeps for its verdict.
struct Capturing {
    depth: DepthBasis,
    /// Each drawn frame's time on the render thread, microseconds, and
    /// whether the camera had not moved since the frame before.
    frames: Vec<(u64, bool)>,
    last_camera: Option<tuile_tape::Frame>,
    /// Each drawn frame's capture time on the render thread, microseconds.
    capture_us: Vec<u64>,
    /// A tape was flown.
    flew: bool,
}

/// The machine the run is to behave as, said rather than asked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Device {
    /// The desktop application, as it always runs.
    Desktop,
    /// A phone or a tablet with `memory` bytes, `available` of them still
    /// left to the process when the system says, and `cores` processors.
    Handheld {
        memory: u64,
        available: Option<u64>,
        cores: usize,
    },
    /// The same, on a system that takes the surface away whenever the
    /// application leaves the front: Android.
    Android {
        memory: u64,
        available: Option<u64>,
        cores: usize,
    },
}

impl Device {
    /// An iPhone of today: 6 GiB, half of it left to the process.
    pub const PHONE: Self = Self::Handheld {
        memory: 6 << 30,
        available: Some(3 << 30),
        cores: 6,
    };

    /// A phone the system has left little: the budget's floor.
    pub const LOW_MEMORY_PHONE: Self = Self::Handheld {
        memory: 2 << 30,
        available: Some(400 << 20),
        cores: 4,
    };

    pub(crate) fn profile(self) -> crate::profile::Profile {
        use crate::profile::{DeviceMemory, Profile};
        let memory = |physical, available| DeviceMemory {
            physical,
            available,
        };
        match self {
            Self::Desktop => Profile::desktop(),
            Self::Handheld {
                memory: m,
                available,
                cores,
            } => Profile::handheld(memory(m, available), cores),
            Self::Android {
                memory: m,
                available,
                cores,
            } => Profile {
                suspend_takes_the_surface: true,
                ..Profile::handheld(memory(m, available), cores)
            },
        }
    }
}

/// The numbers the run's profile holds it to, as today's viewer has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The GPU memory the session's graphics budget is sized from, bytes:
    /// the sum of its classes' hard limits, which nothing it holds crosses.
    pub resident_bytes: u64,
    /// The budget's floor, the level loaded first and never evicted.
    pub pinned_level: Option<u32>,
}

/// What a run starts from.
#[derive(Clone)]
pub struct Start {
    /// Who the application is and where its ground comes from: the
    /// embedding host's three answers, as a window's session has them.
    pub host: Arc<dyn ViewerHost>,
    /// The tile store's directory on disk. A fresh directory is a cold
    /// start; one an earlier run left is a warm one.
    pub store: PathBuf,
    pub view: View,
    /// One eye's frame, in device pixels.
    pub size: (u32, u32),
    /// Device pixels per point: 2 on a Retina panel, 3 on a phone.
    pub scale: f64,
    pub eyes: Eyes,
    pub device: Device,
    /// The display's refresh, frames a second: a step is one refresh.
    pub refresh_hz: f64,
    /// The instant the scene is lit for, UTC seconds.
    pub lit_at: f64,
    /// Where the session log is written, if anywhere: see the module.
    pub log: Option<PathBuf>,
    /// Which pictures go into the log.
    pub pictures: Pictures,
    /// Whether the log also holds the budget's topics (`/budget/need`,
    /// `/budget/events`, `/budget/decisions`, `/budget/draw`,
    /// `/budget/frame`, `/fetch/done`, `/fetch/cancels`), written off the render thread: see
    /// [`TopicsOptions`]. Needs [`Self::log`]. `None`: the run has no
    /// observer of the budget and pays nothing for them.
    pub budget_topics: Option<TopicsOptions>,
    /// How imagery is held on the GPU: off, as a window's session holds it
    /// unless the person asks.
    pub imagery_compression: tuile_wgpu::ImageryCompression,
    /// The host's 3D Tiles tilesets drawn over the globe, by asset number:
    /// none unless a run asks (`--tileset` in a window).
    pub tilesets: Vec<i64>,
    /// Tilesets on offer beside the host's, switched off unless among
    /// [`Self::tilesets`]: a scene's ([`Self::scene`]).
    pub tilesets_offered: Vec<crate::embed::TilesetChoice>,
    /// How each tileset joins the scene, by asset: a scene's `detail` and
    /// `ground`; the default for the rest.
    pub tileset_fit: Vec<(i64, crate::scene::TilesetFit)>,
    /// Scene seconds for each second of the run: 0, the stated instant held,
    /// unless a scene says otherwise.
    pub pace: f64,
    /// The air's tuning: today's defaults, never the environment's, unless
    /// a scene says otherwise.
    pub air: tuile_atmosphere::AirTuning,
    /// The look's compensation where a scene changes it as the film goes
    /// ([`crate::scene::Air::compensation_ev`]).
    pub compensation_ev: Option<tuile_scene::Expr<f64>>,
    /// The scene played, when it moves ([`crate::scene::Opened::played`]).
    pub played: Option<crate::scene::Played>,
    /// Where the eye's pictures go. `None`: read back synchronously — the
    /// step waits for its frame and its scan, and [`State::eyes`] and
    /// [`Headless::picture`] are that frame's, as a script wants. `Some`:
    /// streamed into the sink without ever waiting, and judged
    /// ([`Headless::capture_verdict`]); then the picture is the sink's, and
    /// the eye's readings are those of the latest frame the scan finished.
    /// One eye only.
    pub capture: Option<CaptureSettings>,
    /// Which of the catalogue's survey terrains the run lays over the
    /// globe's own relief ([`crate::survey_terrain`]): off, as a window has
    /// it until someone turns one on; every one the catalogue can draw; or
    /// these, by catalogue id.
    ///
    /// **The run's own, never the person's.** A window reads the choice the
    /// menu last kept; a run states it, so that the same scenario with the
    /// survey on and with it off is two runs of one script and not two
    /// states of one machine. With the survey off, nothing of it is
    /// resolved, selected or asked for, and the host is left exactly as the
    /// caller composed it.
    pub survey_terrain: crate::survey_terrain::SurveyTerrain,
    /// How far a tile's ground mesh may depart from the grid its source
    /// samples (`tuile_terrain::Simplification`): each tile at its own
    /// geometric error, measured, unless the caller says otherwise. A run
    /// that measures the grid itself asks for `Tolerance::Off`.
    pub ground_mesh: tuile_terrain::Simplification,
}

/// `host` with what the configuration file at `path` names in its place —
/// its terrain, its layers and their substitutes, its tokens held for this
/// process only — as a window started with `--config path` has it.
pub fn configured(
    host: Arc<dyn ViewerHost>,
    path: &std::path::Path,
) -> Result<Arc<dyn ViewerHost>, String> {
    let identity = host.identity();
    let settings = crate::import::start(
        &identity.config_section,
        Some(path),
        &crate::host::Machine,
        &identity.name,
        crate::import::DEFAULT_CONFIG_FILE,
    )
    .map_err(|e| e.to_string())?;
    Ok(crate::native::configured::Configured::wrap(host, settings))
}

/// Midsummer noon over Greenwich, 2026: the sun high over Europe.
pub const MIDSUMMER_NOON: f64 = 1_782_043_200.0;

impl Start {
    /// A desktop's window over France, from `host`, its store in `store`.
    pub fn new(host: Arc<dyn ViewerHost>, store: impl Into<PathBuf>) -> Self {
        Self {
            host,
            store: store.into(),
            view: View::default(),
            size: (1280, 800),
            scale: 2.0,
            eyes: Eyes::Mono,
            device: Device::Desktop,
            refresh_hz: 60.0,
            lit_at: MIDSUMMER_NOON,
            log: None,
            pictures: Pictures::WhenWrong,
            budget_topics: None,
            imagery_compression: tuile_wgpu::ImageryCompression::Off,
            ground_mesh: tuile_terrain::Simplification::default(),
            tilesets: Vec::new(),
            tilesets_offered: Vec::new(),
            tileset_fit: Vec::new(),
            pace: 0.0,
            air: tuile_atmosphere::AirTuning::default(),
            compensation_ev: None,
            played: None,
            capture: None,
            survey_terrain: crate::survey_terrain::SurveyTerrain::Off,
        }
    }

    /// This run, on the scene at `path` — the same reading a window's
    /// `--scene` makes (`crate::native::scene`): its sources in place of the
    /// host's, its eye, its date and pace, its air and look, its tilesets
    /// and their details. A run stays lit; a scene lit for `now` keeps the
    /// run's stated instant ([`Self::lit_at`]), so that two runs are lit
    /// alike. What the viewer cannot draw yet is refused by its node.
    pub fn scene(mut self, path: &std::path::Path) -> Result<Self, Refused> {
        let at = |why: String| Refused::Session(why);
        let opened = crate::native::scene::read(path).map_err(at)?;
        let clock = opened.clock;
        let none: [String; 0] = [];
        let mut run = crate::start::parse(none.iter()).map_err(at)?;
        let mut settings = crate::config_file::Settings::default();
        let layers = self.host.imagery();
        let identity = self.host.identity();
        let taken = crate::native::scene::apply(
            opened,
            &none,
            &identity.config_section,
            &layers,
            &mut run,
            &mut settings,
        )
        .map_err(|refusal| at(format!("{}: {refusal}", path.display())))?;
        let crate::start::Invocation::Run {
            view, addresses, ..
        } = run
        else {
            return Err(at("the scene's run did not start".to_owned()));
        };
        self.view = view.into();
        if let Some(clock) = clock {
            if let tuile_atmosphere::Start::At(seconds) = clock.start {
                self.lit_at = seconds;
            }
            self.pace = clock.rate;
        }
        if let Some(opened) = &taken.opened {
            opened.air.tune(&mut self.air);
            self.compensation_ev = opened.air.compensation_ev.clone();
            self.played = opened.played.clone();
        }
        if let Some(on) = &taken.on {
            self.tilesets = on.clone();
        }
        self.tilesets_offered = taken.offered(std::mem::take(&mut self.tilesets_offered));
        self.tileset_fit = taken.fit;
        let host = crate::native::configured::Configured::wrap(self.host, settings);
        self.host = crate::native::open::Addressed::wrap(host, addresses);
        Ok(self)
    }
}

impl std::fmt::Debug for Start {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Start")
            .field("store", &self.store)
            .field("view", &self.view)
            .field("size", &self.size)
            .field("scale", &self.scale)
            .field("eyes", &self.eyes)
            .field("device", &self.device)
            .field("refresh_hz", &self.refresh_hz)
            .field("log", &self.log)
            .field("imagery_compression", &self.imagery_compression)
            .finish_non_exhaustive()
    }
}

/// What one eye's scan found: ground pixels, and those left the clear colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EyeReading {
    pub ground: u64,
    pub black: u64,
}

/// One step, read: see the module.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// Steps since the run began, this one counted.
    pub frame: u64,
    /// Seconds since the run began, at the end of this step.
    pub seconds: f64,
    /// How long this step's frame took, seconds: turn, draw and read-back.
    pub took: f64,
    /// Whether this step drew a frame anybody could see.
    pub drew: bool,
    /// The view, as a script reads it.
    pub view: View,
    /// One eye's frame, device pixels, and the density.
    pub size: (u32, u32),
    pub scale: f64,
    /// What each eye's scan of the last frame drawn found.
    pub eyes: Vec<EyeReading>,
    /// The engine's numbers since the run began.
    pub metrics: Snapshot,
    /// What each observer read, by topic.
    pub observed: BTreeMap<String, serde_json::Value>,
}

impl State {
    /// As the session log and the socket write it.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "frame": self.frame,
            "seconds": self.seconds,
            "took": self.took,
            "drew": self.drew,
            "view": self.view.to_json(),
            "size": [self.size.0, self.size.1],
            "scale": self.scale,
            "eyes": self.eyes.iter().map(|e| serde_json::json!({
                "ground": e.ground,
                "black": e.black,
            })).collect::<Vec<_>>(),
            "metrics": serde_json::to_value(self.metrics).unwrap_or_default(),
            "observed": self.observed,
        })
    }

    /// The most pixels of ground any eye saw left the clear colour.
    pub fn black(&self) -> u64 {
        self.eyes.iter().map(|e| e.black).max().unwrap_or(0)
    }

    /// Whether this frame broke what every frame is held to: ground left
    /// black in an eye, or selected ground drawn by nothing.
    pub fn wrong(&self) -> bool {
        self.drew && (self.black() > 0 || self.metrics.frame_lost > 0)
    }

    /// Whether the picture is what the selection asked for: every selected
    /// tile drawn by itself, and nothing standing in — the specification's
    /// convergence (I3), short of the digest holding still, which
    /// [`Headless::settle`] watches over frames.
    pub fn complete(&self) -> bool {
        let m = &self.metrics;
        self.drew && m.frame_exact > 0 && m.frame_lost == 0 && m.frame_coarser == 0
    }

    /// Whether nothing is loading and nothing waits to be uploaded.
    pub fn idle(&self) -> bool {
        self.metrics.loads_in_flight == 0 && self.metrics.pending_uploads == 0
    }
}

/// A recorded frame drawn again ([`Headless::replay`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Replayed {
    /// The run's state once the frame was drawn for the last time.
    pub state: State,
    /// Whether the picture was complete and nothing loading before the
    /// bound.
    pub settled: bool,
    /// How many times the frame was drawn.
    pub draws: u32,
    /// The scene instant it was lit for, and the wall instant it was drawn
    /// at: the recording's.
    pub instant: f64,
    pub wall: f64,
    /// What the atmosphere lit it with.
    pub sky: Option<tuile_tape::session::SkyState>,
}

/// What a wait came to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settled {
    /// Steps taken, and the seconds they took.
    pub frames: u64,
    pub seconds: f64,
    /// Whether the picture settled within the bound.
    pub settled: bool,
}

/// Frames drawn the picture must hold still, complete, to count as settled.
const STILL_FOR: usize = 3;
/// Steps with nothing new to draw after a complete frame that also say the
/// view converged: half a second of a display's refreshes, in which a
/// selection still refining would have drawn.
const QUIET_FOR: usize = 30;

/// Whether a headless viewer is running in this process.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The process's one headless viewer, claimed: let go of when dropped,
/// however the run ends — a start that fails or panics included.
struct Claim;

impl Claim {
    fn take() -> Option<Self> {
        (!RUNNING.swap(true, Ordering::SeqCst)).then_some(Self)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// The viewer, headless: see the module.
pub struct Headless {
    app: App,
    requests: Sender<Request>,
    /// The session's: its loads, its store, its server's thread.
    runtime: Option<tokio::runtime::Runtime>,
    /// One refresh of the display.
    interval: Duration,
    began: Instant,
    /// When the next refresh is due.
    due: Instant,
    /// How long bringing the run up took, seconds: the GPU, and — on a
    /// desktop, which waits for it — the session.
    launched: f64,
    frame: u64,
    baseline: Snapshot,
    start: Start,
    limits: Limits,
    history: Vec<State>,
    observers: Vec<Box<dyn Observer>>,
    log: Option<log::SessionLog>,
    socket: Option<socket::Listener>,
    /// What a streaming run is judged by.
    capture: Option<Capturing>,
    /// Last, so it is let go of once everything else has gone.
    _claim: Claim,
}

impl Headless {
    /// Brings a run up as the application brings itself up: the GPU, the
    /// host's sources, the tile store, the session on its runtime — and the
    /// application on its offscreen eyes.
    ///
    /// A desktop waits for its session before its first frame, as its window
    /// does; a phone collects it from its loop, drawing meanwhile.
    pub fn start(start: Start) -> Result<Self, Refused> {
        let claim = Claim::take().ok_or(Refused::Busy)?;
        Self::bring_up(start, claim)
    }

    fn bring_up(start: Start, claim: Claim) -> Result<Self, Refused> {
        let launching = Instant::now();
        // The log's writer first when the budget's topics are asked for: the
        // session is given what feeds it as it is brought up.
        let (mut log, instruments) = match (&start.log, &start.budget_topics) {
            (Some(path), Some(options)) => {
                let (log, instruments) = log::SessionLog::open_with_topics(
                    path,
                    start.pictures,
                    start.eyes.count(),
                    options,
                )
                .map_err(Refused::Session)?;
                (Some(log), Some(instruments))
            }
            (None, Some(_)) => {
                return Err(Refused::Session(
                    "the budget's topics are written into the session log: name one".to_owned(),
                ))
            }
            _ => (None, None),
        };
        // Before the application exists: the buffer's depth is measured by
        // probes through the path the run will take, on a device of their
        // own, so that nothing of the scene — no step of the geometry
        // server, no load, no fetch — moves while they do.
        let rolled = match &start.capture {
            Some(settings) => {
                if start.eyes.count() != 1 {
                    return Err(Refused::Session("a capture takes one eye".to_owned()));
                }
                let period = 1.0 / start.refresh_hz.max(1.0);
                Some(
                    crate::app::capture::pre_roll(start.size, settings, period)
                        .map_err(Refused::NoGpu)?,
                )
            }
            None => None,
        };
        // The surveys the run asked for, laid over the host's own relief:
        // the catalogue's, listed and resolved exactly as a window's menu
        // does it (`native::catalogued`). Off — the default — the host is
        // left as the caller composed it and nothing of a survey is reached.
        let host = if start.survey_terrain.is_on() {
            crate::native::catalogued::Catalogued::wrap(
                Arc::clone(&start.host),
                None,
                crate::built_in_sources::BuiltIn::default(),
                start.survey_terrain.clone(),
                start.ground_mesh,
            )
        } else {
            Arc::clone(&start.host)
        };
        let brought = crate::offscreen::bring_up(crate::offscreen::Bringing {
            start: crate::offscreen::OffscreenStart {
                host,
                store: start.store.clone(),
                view: start.view,
                size: start.size,
                scale: start.scale,
                adapter: tuile_wgpu::AdapterChoice::Preferred,
                // Lit, always: a run's pictures and digests are the
                // renderer's whole picture, and the viewers' default (off) is
                // a person's choice, not a scenario's.
                lighting: crate::lighting::Lighting::On,
                // And no sea of the viewer's own, for the same reason.
                sea: crate::sea::Sea::default(),
                // The globe's own field: a scenario frames what it frames,
                // and a person's last rack is not a scenario's lens.
                lens: crate::lens::Lens::default(),
                // A stated instant, held unless a scene sets its pace: two
                // runs of a scenario are lit alike.
                clock: tuile_atmosphere::ClockSettings {
                    start: tuile_atmosphere::Start::At(start.lit_at),
                    offset: 0.0,
                    rate: start.pace,
                },
                imagery_compression: start.imagery_compression,
                // The baseline, named: a run's pictures do not move with a
                // person's settings or the environment.
                imagery_encode_level: tuile_wgpu::DEFAULT_ENCODE_LEVEL,
                air: start.air,
                compensation_ev: start.compensation_ev.clone(),
                played: start.played.clone(),
                controls: true,
                tilesets: start.tilesets_offered.clone(),
                tilesets_on: start.tilesets.clone(),
                tileset_fit: start.tileset_fit.clone(),
                // A run lays the surveys `Start::survey_terrain` asked for,
                // through the host wrapped above, and offers no menu of its
                // own.
                surveys: Vec::new(),
            },
            rig: start.eyes.rig(),
            profile: start.device.profile(),
            // Able to hold every choice the adapter can: a script may switch
            // it under the run, as the menu does.
            switchable: true,
            instruments,
        })?;
        let mut brought = brought;
        let capture = match rolled {
            Some((depth, sink)) => {
                brought
                    .app
                    .start_capture(
                        &depth,
                        start
                            .capture
                            .as_ref()
                            .map_or(0, |settings| settings.readback_bytes_max),
                        sink,
                    )
                    .map_err(Refused::Session)?;
                Some(Capturing {
                    depth,
                    frames: Vec::new(),
                    last_camera: None,
                    capture_us: Vec::new(),
                    flew: false,
                })
            }
            None => None,
        };
        let limits = Limits {
            resident_bytes: brought.resident_bytes,
            pinned_level: brought.pinned_level,
        };
        let (mut app, requests, runtime) = (brought.app, brought.requests, brought.runtime);
        if log.is_none() {
            log = match &start.log {
                Some(path) => Some(
                    log::SessionLog::open(path, start.pictures, start.eyes.count())
                        .map_err(Refused::Session)?,
                ),
                None => None,
            };
        }
        let m = tuile_core::metrics::metrics();
        // An eye this run has no reading for yet reads nothing, not the last
        // run's.
        m.eye_ground_pixels.clear();
        m.eye_black_pixels.clear();
        let began = Instant::now();
        // Each frame's upload deadline is the display's the run says it has.
        app.refresh_hz = (start.refresh_hz.round() as u32).clamp(1, 1000);
        Ok(Self {
            app,
            requests,
            runtime: Some(runtime),
            interval: Duration::from_secs_f64(1.0 / start.refresh_hz.max(1.0)),
            began,
            due: began,
            launched: launching.elapsed().as_secs_f64(),
            frame: 0,
            baseline: m.snapshot(),
            limits,
            start,
            history: Vec::new(),
            // The budget's account of every step, in every run's log.
            observers: vec![Box::new(BudgetTopics)],
            log,
            socket: None,
            capture,
            _claim: claim,
        })
    }

    /// Ends this run — the session closed, its store written down — and
    /// starts another over the same store: the application killed and
    /// opened again, warm. The new run writes `log`, if anywhere.
    pub fn relaunch(self, log: Option<PathBuf>) -> Result<Self, Refused> {
        let start = Start {
            log,
            ..self.start.clone()
        };
        drop(self);
        Self::start(start)
    }

    /// The numbers the run's profile holds it to.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// What handing the budget's topics to the log's writer cost the
    /// render thread, when the run asked for them.
    pub fn handover(&self) -> Option<Handover> {
        self.log.as_ref().and_then(log::SessionLog::handover)
    }

    /// What the run started from.
    pub fn started_from(&self) -> &Start {
        &self.start
    }

    /// How long bringing the run up took, seconds: the GPU, and — on a
    /// desktop, which waits for it before its first frame, as its window
    /// does — the session: the host's sources, the store, the globe.
    pub fn launched(&self) -> f64 {
        self.launched
    }

    /// Seconds since the run began.
    pub fn seconds(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }

    /// One refresh: waits for it, turns the loop, draws the frame the turn
    /// asks for, reads it back and observes it.
    ///
    /// A frame that takes longer than a refresh misses the next ones, as on
    /// a screen: the step after it waits for the refresh after it ends.
    pub fn step(&mut self) -> &State {
        let now = Instant::now();
        if self.due > now {
            std::thread::sleep(self.due - now);
        }
        let began = Instant::now();
        let drew = match self.app.turn() {
            Turn::End => false,
            Turn::Flow(_) => self.app.render_if_asked(),
        };
        self.app.land();
        let ended = Instant::now();
        // The next refresh after this one ended.
        let interval = self.interval.as_secs_f64();
        let refreshes = (ended.duration_since(self.began).as_secs_f64() / interval).floor() + 1.0;
        self.due = self.began + Duration::from_secs_f64(refreshes * interval);
        self.frame += 1;
        let mut state = self.read(drew, ended.duration_since(began).as_secs_f64());
        for observer in &mut self.observers {
            let reading = observer.observe(&state);
            state.observed.insert(observer.topic().to_owned(), reading);
        }
        let capture = self.note_the_capture(state.took);
        if let Some(log) = self.log.as_mut() {
            log.write(&state, &mut self.app, &capture);
        }
        self.history.push(state);
        self.answer_the_socket();
        self.history
            .last()
            .unwrap_or_else(|| unreachable!("a step was just recorded"))
    }

    /// `n` refreshes.
    pub fn steps(&mut self, n: u64) -> &State {
        for _ in 1..n {
            self.step();
        }
        self.step()
    }

    /// Steps for `seconds` of the run's time.
    pub fn run_for(&mut self, seconds: f64) -> &State {
        let until = self.seconds() + seconds;
        loop {
            self.step();
            if self.seconds() >= until {
                break;
            }
        }
        self.history
            .last()
            .unwrap_or_else(|| unreachable!("a step was just recorded"))
    }

    /// Steps until the picture is complete and has held still for a few
    /// frames, or `bound` seconds have passed.
    pub fn settle(&mut self, bound: f64) -> Settled {
        let (from, frames) = (self.seconds(), self.frame);
        loop {
            self.step();
            let seconds = self.seconds() - from;
            let settled = self.still();
            if settled || seconds >= bound {
                return Settled {
                    frames: self.frame - frames,
                    seconds,
                    settled,
                };
            }
        }
    }

    /// Steps until `holds` of the state, or `bound` seconds have passed;
    /// says how long it took, or that it did not.
    pub fn wait_until(&mut self, bound: f64, holds: impl Fn(&State) -> bool) -> Result<f64, f64> {
        let from = self.seconds();
        loop {
            let held = holds(self.step());
            let seconds = self.seconds() - from;
            if held {
                return Ok(seconds);
            }
            if seconds >= bound {
                return Err(seconds);
            }
        }
    }

    /// Whether the last few frames drawn were complete and drew the same
    /// tiles — or the last one drawn was complete and nothing has needed
    /// drawing for [`QUIET_FOR`] steps since: converged, as the specification has
    /// it (I3). Frames, not steps: a view draws only when its picture
    /// changes, and a still, complete one draws nothing more. Loads may
    /// still be in flight — what is prefetched beside the view is not the
    /// picture; [`State::idle`] says whether they are.
    fn still(&self) -> bool {
        let tail: Vec<&State> = self
            .history
            .iter()
            .rev()
            .filter(|s| s.drew)
            .take(STILL_FOR)
            .collect();
        let drawn_the_same = tail.len() == STILL_FOR
            && tail.iter().all(|s| s.complete())
            && tail
                .windows(2)
                .all(|w| w[0].metrics.frame_digest == w[1].metrics.frame_digest);
        let quiet = self.history.iter().rev().take_while(|s| !s.drew).count();
        drawn_the_same || (quiet >= QUIET_FOR && tail.first().is_some_and(|s| s.complete()))
    }

    /// Does `action` now, before the next step.
    pub fn act(&mut self, action: &Action) {
        series::carry_out(self, action);
    }

    /// Plays `series` in the run's time: before each step, every action due
    /// by the refresh it waits for; then the step. Returns the states it
    /// produced.
    pub fn play(&mut self, series: &Series) -> &[State] {
        let first = self.history.len();
        let from = self.due.max(Instant::now());
        let mut next = 0;
        let actions = series.actions();
        loop {
            let at = self
                .due
                .max(Instant::now())
                .duration_since(from)
                .as_secs_f64();
            while let Some((when, action)) = actions.get(next) {
                if *when > at {
                    break;
                }
                self.act(action);
                next += 1;
            }
            self.step();
            if next == actions.len() && at >= series.seconds() {
                break;
            }
        }
        &self.history[first..]
    }

    /// Draws one frame of a recorded session again (`tuile_tape::session`):
    /// its camera, lit at its own scene instant from its own wall instant,
    /// through the renderer a window draws with — and draws it again, the
    /// camera and the clocks held, until the picture is complete and nothing
    /// is loading, or `bound` seconds have passed.
    ///
    /// No refresh is waited for: the clocks are the recording's, not the
    /// wall's, so the frame is the same frame however long it takes to
    /// load. A frame recorded without its context (a plain tape) is lit at
    /// the run's own instant ([`Start::lit_at`]), held.
    pub fn replay(&mut self, frame: &tuile_tape::session::Recorded, bound: f64) -> Replayed {
        let (wall, instant, rate) = frame
            .context
            .map_or((self.start.lit_at, self.start.lit_at, 0.0), |c| {
                (c.wall, c.instant, c.rate)
            });
        self.app.hold(Some(crate::app::Replayed {
            camera: frame.camera,
            wall,
            instant,
            rate,
        }));
        let began = Instant::now();
        let mut draws = 0;
        let mut drew;
        let settled = loop {
            let turned = Instant::now();
            drew = match self.app.turn() {
                Turn::End => false,
                Turn::Flow(_) => self.app.draw_now(),
            };
            draws += u32::from(drew);
            let state = self.read(drew, turned.elapsed().as_secs_f64());
            if state.complete() && state.idle() {
                break true;
            }
            if began.elapsed().as_secs_f64() >= bound {
                break false;
            }
            if !drew {
                // Nothing to draw yet — the session still coming up: give
                // its threads the time a refresh would.
                std::thread::sleep(self.interval);
            }
        };
        self.app.hold(None);
        self.frame += 1;
        let mut state = self.read(drew, began.elapsed().as_secs_f64());
        for observer in &mut self.observers {
            let reading = observer.observe(&state);
            state.observed.insert(observer.topic().to_owned(), reading);
        }
        if let Some(log) = self.log.as_mut() {
            log.write(&state, &mut self.app, &[]);
        }
        self.history.push(state.clone());
        let (lit, drawn_at) = self.app.lit();
        Replayed {
            state,
            settled,
            draws,
            instant: lit,
            wall: drawn_at,
            sky: self.app.sky(),
        }
    }

    /// Flies a recorded camera path at `pace`: one camera a frame
    /// ([`Pace::Frame`], as `TUILE_REPLAY` always did) or the camera at the
    /// wall time elapsed ([`Pace::Wall`]); the run goes on from where it
    /// ends. Refused when the pace is the wall's and the tape states no
    /// frame period and none is given.
    ///
    /// The tape's carried topics (`tuile_tape::Tape::carried`: the flight as
    /// composed) go into the session log, as they are, at this step: the
    /// session of a flown scenario holds its flight.
    pub fn fly(&mut self, tape: tuile_tape::Tape, pace: Pace) -> Result<(), String> {
        let carried = tape.carried().to_vec();
        self.app.fly(tape, pace)?;
        if let Some(log) = self.log.as_mut() {
            log.carry(&carried);
        }
        if let Some(capture) = self.capture.as_mut() {
            capture.flew = true;
        }
        Ok(())
    }

    /// Whether a tape given to [`Headless::fly`] still has cameras to fly.
    pub fn flying(&self) -> bool {
        self.app.flying()
    }

    /// The last step's state, or the state before the first.
    pub fn state(&self) -> State {
        self.history
            .last()
            .cloned()
            .unwrap_or_else(|| self.read(false, 0.0))
    }

    /// Every step's state, in order.
    pub fn history(&self) -> &[State] {
        &self.history
    }

    /// The picture eye `eye` last drew: tightly packed RGBA8, sRGB, and its
    /// size.
    pub fn picture(&self, eye: usize) -> Option<(&[u8], (u32, u32))> {
        self.app.eye_pixels(eye)
    }

    /// The budget window's last picture (`tuile://budget?window=on`): in a
    /// headless run it is a texture of its own at the panel's size, as on a
    /// desktop it is a window of its own — never over the eye's picture.
    /// Tightly packed RGBA8, sRGB, and its size; none while it is closed.
    pub fn budget_window(&self) -> Option<(&[u8], (u32, u32))> {
        self.app.budget_window_picture(0)
    }

    /// The reservoir's window's last picture, as [`Self::budget_window`] for
    /// the board's: a window of its own, apart.
    pub fn reservoir_window(&self) -> Option<(&[u8], (u32, u32))> {
        self.app.budget_window_picture(1)
    }

    /// Each eye's camera, as the last frame drew it — what its picture is
    /// scanned against.
    pub fn eye_cameras(&self) -> Vec<tuile_tape::Frame> {
        self.app
            .eye_cameras()
            .iter()
            .map(crate::app::offscreen::frame_of)
            .collect()
    }

    /// Frames that reached the eyes since the run began.
    pub fn frames_drawn(&self) -> u64 {
        self.app.frames_presented()
    }

    /// Adds a source of readings: a topic in the session log, a key in every
    /// [`State::observed`] from the next step on.
    pub fn observe_with(&mut self, observer: Box<dyn Observer>) {
        self.observers.push(observer);
    }

    /// Why the session ended, if it has.
    pub fn ended(&self) -> Option<&'static str> {
        self.app.ending()
    }

    /// The verdict of a streaming run: every frame in flight is waited for
    /// first, so call it at the end of the run, outside any frame. `None` for
    /// a run that does not stream.
    pub fn capture_verdict(&mut self) -> Option<CaptureVerdict> {
        let end = self.app.finish_capture()?;
        let capturing = self.capture.as_ref()?;
        let tape = match (capturing.flew, self.app.flying()) {
            (false, _) => capture::Tape::NotFlown,
            (true, false) => capture::Tape::Flown,
            (true, true) => capture::Tape::Unfinished,
        };
        Some(capture::judge(&capture::Evidence {
            drawn: end.tally.drawn,
            captured: end.tally.captured,
            refused: end.tally.refused,
            lost: end.tally.lost,
            slots: end.slots,
            slots_start: end.slots_start,
            grown_at: &end.grown_at,
            high_water: end.tally.high_water,
            bytes: end.bytes,
            bytes_max: end.bytes_max,
            capture_us: &capturing.capture_us,
            capture_us_max: end.tally.capture_us_max,
            frames: &capturing.frames,
            given_bound_us: self
                .start
                .capture
                .as_ref()
                .and_then(|settings| settings.capture_bound_us),
            tape,
            depth: capturing.depth,
            latencies: &end.latencies,
        }))
    }

    /// What each frame drawn this step cost the render thread to capture,
    /// kept for the verdict and given to the log. `took` is the step's time,
    /// seconds.
    fn note_the_capture(&mut self, took: f64) -> Vec<crate::app::capture::FrameReport> {
        let reports = self.app.capture_reports();
        let Some(capturing) = self.capture.as_mut() else {
            return reports;
        };
        if !reports.is_empty() {
            let camera = crate::app::offscreen::frame_of(&self.app.camera());
            let hold = capturing.last_camera == Some(camera);
            capturing.last_camera = Some(camera);
            capturing.frames.push(((took * 1e6) as u64, hold));
            capturing
                .capture_us
                .extend(reports.iter().map(|r| r.capture_us));
        }
        reports
    }

    /// Closes the session log, and says where it is.
    pub fn finish(mut self) -> Result<Option<PathBuf>, String> {
        let verdict = self.capture_verdict();
        if let (Some(log), Some(verdict)) = (self.log.as_mut(), verdict) {
            log.write_verdict(&verdict);
        }
        let log = self.log.take();
        drop(self);
        match log {
            Some(log) => log.finish().map(Some),
            None => Ok(None),
        }
    }

    pub(crate) fn queue(&self, request: Request) {
        // The receiver is the application's, which lives as long as `self`.
        let _ = self.requests.send(request);
    }

    pub(crate) fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    fn read(&self, drew: bool, took: f64) -> State {
        let metrics = tuile_core::metrics::metrics()
            .snapshot()
            .since(&self.baseline);
        let view = crate::snapshot::current()
            .map_or_else(|| crate::steer::view_of(&self.app.camera()), |s| s.view)
            .into();
        let (size, scale) = self.app.screen_size().unwrap_or((self.start.size, 1.0));
        let eyes = (0..self.start.eyes.count())
            .map(|eye| {
                let slot = eye.min(tuile_core::metrics::EYES - 1);
                EyeReading {
                    ground: metrics.eye_ground_pixels[slot],
                    black: metrics.eye_black_pixels[slot],
                }
            })
            .collect();
        State {
            frame: self.frame,
            seconds: self.seconds(),
            took,
            drew,
            view,
            size,
            scale,
            eyes,
            metrics,
            observed: BTreeMap::new(),
        }
    }

    fn answer_the_socket(&mut self) {
        let Some(requests) = self.socket.as_ref().map(socket::Listener::pending) else {
            return;
        };
        for (request, reply) in requests {
            let answer = socket::answer(self, &request);
            let _ = reply.send(answer);
        }
    }
}

impl Drop for Headless {
    fn drop(&mut self) {
        // A log nobody finished is finished here: an MCAP file without its
        // footer is one most readers refuse.
        if let Some(log) = self.log.take() {
            if let Err(e) = log.finish() {
                tracing::error!("the session log was not closed: {e}");
            }
        }
        self.socket = None;
        // As a desktop's session ends: the stream, the store written down,
        // the server joined.
        self.app.shut_down();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(10));
        }
    }
}

#[cfg(test)]
mod configured_tests {
    use super::*;
    use crate::embed::{Identity, ImageryChoice, Sources, TerrainChoice};

    const FAKE: &str = "fake.0123456789abcdef.not-a-real-token";

    /// A host with one terrain and one layer of its own, reading the
    /// configuration's `[ion]` table.
    struct Own;

    #[async_trait::async_trait]
    impl ViewerHost for Own {
        fn identity(&self) -> crate::embed::Identity {
            Identity {
                config_section: "ion".into(),
                ..Identity::default()
            }
        }
        fn terrain(&self) -> TerrainChoice {
            TerrainChoice {
                asset: 1,
                cache: "terrain-1".into(),
            }
        }
        fn imagery(&self) -> Vec<ImageryChoice> {
            vec![ImageryChoice::new("own", "Own", 10, "")]
        }
        async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
            Err("not used".into())
        }
    }

    fn file(dir: &std::path::Path, text: &str) -> std::path::PathBuf {
        let path = dir.join("study.tuile");
        std::fs::write(&path, text).expect("a file");
        path
    }

    /// A writer the log goes to, to be read back.
    #[derive(Clone, Default)]
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("a log").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Log {
        type Writer = Log;
        fn make_writer(&'a self) -> Log {
            self.clone()
        }
    }

    fn named() -> String {
        format!(
            "[ion]\ntoken = \"{FAKE}\"\nterrain = 7\n\
             [[ion.imagery]]\nkey = \"aerial\"\nname = \"Aerial\"\nasset = 2\n\
             [[ion.imagery]]\nkey = \"far\"\nname = \"Far\"\n\
             template = \"https://tiles.example/far/{{z}}/{{x}}/{{y}}.webp\"\n"
        )
    }

    /// **A host under a configuration file reports the file's terrain and
    /// layers**, not its own — what a window started with `--config` has.
    #[test]
    fn a_configured_host_reports_the_terrain_and_the_layers_the_file_names() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = file(dir.path(), &named());
        let host = configured(Arc::new(Own), &path)
            .map_err(|e| e.to_string())
            .expect("configured");
        assert_eq!(host.terrain().asset, 7, "the file's terrain");
        let keys: Vec<String> = host.imagery().into_iter().map(|l| l.key).collect();
        assert_eq!(keys, ["aerial", "far"], "the file's layers, not the host's");
        assert_eq!(host.identity().config_section, "ion");
    }

    /// **A file that cannot be read is refused by name**, before anything
    /// is wrapped.
    #[test]
    fn a_file_that_cannot_be_read_is_refused_by_name() {
        let dir = tempfile::tempdir().expect("a directory");
        let missing = dir.path().join("absent.tuile");
        let error = configured(Arc::new(Own), &missing)
            .err()
            .expect("a refusal");
        assert!(error.starts_with("absent.tuile: "), "{error}");
        assert!(error.contains("cannot be read"), "{error}");
    }

    /// **A malformed file is refused naming the file and the key**, and the
    /// message does not carry the token the file holds.
    #[test]
    fn a_malformed_file_is_refused_naming_the_file_and_the_key() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = file(
            dir.path(),
            &format!("[ion]\ntoken = \"{FAKE}\"\nterrain = \"x\"\n"),
        );
        let error = configured(Arc::new(Own), &path).err().expect("a refusal");
        assert!(error.starts_with("study.tuile: ion.terrain: "), "{error}");
        assert!(!error.contains(FAKE), "{error}");
    }

    /// **The token a file holds is in no log line** the function writes, nor
    /// in the error of a file that is wrong.
    #[test]
    fn the_token_is_in_no_log_line() {
        let dir = tempfile::tempdir().expect("a directory");
        let good = file(dir.path(), &named());
        let log = Log::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            assert!(configured(Arc::new(Own), &good).is_ok());
        });
        let text = String::from_utf8(log.0.lock().expect("a log").clone()).expect("text");
        assert!(!text.contains(FAKE), "{text}");
    }
}
