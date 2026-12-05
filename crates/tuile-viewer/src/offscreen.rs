// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The application without a window: each frame drawn off screen and handed
//! back as pixels, driven by a pointer, a wheel and keys as a window is.
//!
//! The same application a window runs — the host's sources, the tile store,
//! the session on its runtime, the camera controller and its eased gestures,
//! the frame drawn by the same renderer into the same targets — with only
//! the ends changed: the frame goes into a texture that is read back
//! (the app's offscreen eyes), and the events come from whoever holds the
//! [`OffscreenViewer`] instead of a windowing system. A shell that has no
//! window to give (a terminal) draws through this; the headless runs of the
//! control API (feature `control`) are brought up by the same code.
//!
//! A frame is handed back only once the engine has drawn it and the GPU has
//! finished with it: [`OffscreenViewer::turn`] answers `None` while the
//! session warms up (a desktop's window is held shut until the globe has a
//! floor, and so is this) and on every turn that drew nothing new.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use crate::app::{App, Rig, Turn, ViewerConfig};
use crate::embed::ViewerHost;
use crate::steer::{Command, Goto, Request};

pub use crate::lighting::Lighting;
pub use tuile_atmosphere::ClockSettings;
pub use tuile_wgpu::{adapter_summary, AdapterChoice, ImageryCompression};

/// Where the eye is and how it looks, as the command line and a steering URL
/// say it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// Degrees, east positive.
    pub lon: f64,
    /// Degrees, north positive.
    pub lat: f64,
    /// Metres above the ellipsoid.
    pub altitude: f64,
    /// Degrees clockwise from north.
    pub heading: f64,
    /// Degrees below the horizon; 90 looks straight down.
    pub pitch: f64,
}

impl Default for View {
    /// Straight down at France from 2 000 km: what the viewer opens on.
    fn default() -> Self {
        crate::start::StartView::default().into()
    }
}

impl From<crate::start::StartView> for View {
    fn from(v: crate::start::StartView) -> Self {
        Self {
            lon: v.lon,
            lat: v.lat,
            altitude: v.altitude,
            heading: v.heading,
            pitch: v.pitch,
        }
    }
}

impl From<View> for crate::start::StartView {
    fn from(v: View) -> Self {
        Self {
            lon: v.lon,
            lat: v.lat,
            altitude: v.altitude,
            heading: v.heading,
            pitch: v.pitch,
        }
    }
}

impl View {
    /// The steering command that puts the eye here: at once, or gliding over
    /// `seconds`.
    #[cfg_attr(not(feature = "control"), allow(dead_code))]
    pub(crate) fn command(&self, seconds: Option<f64>) -> Command {
        Command::Goto(Goto {
            lon: Some(self.lon),
            lat: Some(self.lat),
            altitude: Some(self.altitude),
            heading: Some(self.heading),
            pitch: Some(self.pitch),
            seconds,
            time: None,
        })
    }

    #[cfg_attr(not(feature = "control"), allow(dead_code))]
    pub(crate) fn to_json(self) -> serde_json::Value {
        serde_json::json!({
            "lon": self.lon,
            "lat": self.lat,
            "altitude": self.altitude,
            "heading": self.heading,
            "pitch": self.pitch,
        })
    }
}

/// Why a run did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// There is no GPU to draw with.
    NoGpu(String),
    /// Another headless viewer is running in this process.
    Busy,
    /// The session could not be brought up: the host's own words.
    Session(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoGpu(why) => write!(f, "no GPU to draw with: {why}"),
            Self::Busy => f.write_str("another headless viewer runs in this process"),
            Self::Session(why) => write!(f, "the session did not start: {why}"),
        }
    }
}

impl std::error::Error for Refused {}

/// What an offscreen viewer starts from.
#[derive(Clone)]
pub struct OffscreenStart {
    /// Where the ground comes from: the host, with whatever the command line
    /// named by address in its place ([`from_command_line`]).
    pub host: Arc<dyn ViewerHost>,
    /// The tile store's directory.
    pub store: PathBuf,
    pub view: View,
    /// The frame, device pixels.
    pub size: (u32, u32),
    /// Device pixels per point.
    pub scale: f64,
    /// Which adapter draws.
    pub adapter: AdapterChoice,
    /// Whether the ground is lit: off unless asked, as in every viewer.
    pub lighting: Lighting,
    /// The instant the scene is lit for, and how it runs.
    pub clock: ClockSettings,
    pub imagery_compression: ImageryCompression,
    /// Whether the on-screen controls (the compass, the zoom buttons) are
    /// drawn into the frame and take the pointer first, as in a window.
    pub controls: bool,
}

impl std::fmt::Debug for OffscreenStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OffscreenStart")
            .field("store", &self.store)
            .field("view", &self.view)
            .field("size", &self.size)
            .field("adapter", &self.adapter)
            .field("lighting", &self.lighting)
            .finish_non_exhaustive()
    }
}

/// What the command line asked: a start, or the usage.
pub enum Asked {
    Start(Box<OffscreenStart>),
    Help(String),
}

/// Reads a window's command line — the view (`--lon --lat --altitude
/// --heading --pitch`), the sources by address (`--terrain-url`,
/// `--imagery-template`…), `--lighting`, `--time`… — into a start over
/// `host`. Flags a window has and a frame off screen does not use
/// (recording, `--here`) are read and left aside.
///
/// The tile store is the host's, in a directory of its own beside the
/// window's: a window and a shell open together do not share one.
pub fn from_command_line(host: Arc<dyn ViewerHost>, args: &[String]) -> Result<Asked, String> {
    let invocation = crate::start::parse(args)?;
    let crate::start::Invocation::Run {
        view,
        addresses,
        compression,
        clock,
        lighting,
        ..
    } = invocation
    else {
        return Ok(Asked::Help(crate::start::usage()));
    };
    let host = crate::native::open::Addressed::wrap(host, addresses);
    let store = tuile_storage_foyer::default_cache_dir()
        .join(format!("{}-offscreen", host.identity().store));
    Ok(Asked::Start(Box::new(OffscreenStart {
        host,
        store,
        view: view.into(),
        size: (1, 1),
        scale: 1.0,
        adapter: AdapterChoice::Preferred,
        lighting: lighting.unwrap_or_default(),
        clock,
        imagery_compression: compression.unwrap_or(ImageryCompression::Off),
        controls: false,
    })))
}

/// What [`bring_up`] is given: an offscreen start, and what a headless run
/// states on top of it.
pub(crate) struct Bringing {
    pub start: OffscreenStart,
    pub rig: Rig,
    pub profile: crate::profile::Profile,
    /// The 3D Tiles tilesets on, by asset number.
    pub tilesets_on: Vec<i64>,
    /// Whether the device may switch its imagery compression under the run.
    pub switchable: bool,
    /// What a headless run watches the session with, if it asks.
    pub instruments: Option<crate::native::launch::Instruments>,
}

/// The application, up on its offscreen eyes.
#[cfg_attr(not(feature = "control"), allow(dead_code))]
pub(crate) struct Brought {
    pub app: App,
    pub requests: Sender<Request>,
    pub runtime: tokio::runtime::Runtime,
    /// The GPU memory the budget is sized from, and its floor.
    pub resident_bytes: u64,
    pub pinned_level: Option<u32>,
}

/// Brings the application up as a window brings itself up — the GPU, the
/// host's sources, the tile store, the session on its runtime — on offscreen
/// eyes instead of a window.
///
/// A desktop waits for its session before its first frame, as its window
/// does; a phone collects it from its loop, drawing meanwhile.
pub(crate) fn bring_up(bringing: Bringing) -> Result<Brought, Refused> {
    let Bringing {
        start,
        rig,
        profile,
        tilesets_on,
        switchable,
        instruments,
    } = bringing;
    let (attached, frame_watch) = match instruments {
        Some(i) => (
            Some(Arc::new(crate::native::launch::Attached {
                step: std::sync::Mutex::new(Some(i.step)),
                watch: i.watch,
            })),
            Some(i.frame),
        ),
        None => (None, None),
    };
    let gpu = pollster::block_on(tuile_wgpu::GpuContext::headless_choosing(
        start.imagery_compression,
        switchable,
        start.adapter,
    ))
    .map_err(|e| Refused::NoGpu(e.to_string()))?;
    // The process's identity and layers, as `main` adopts the host's: the
    // first host wins, and a process has one.
    crate::embed::adopt(start.host.identity(), start.host.imagery());
    let layers = crate::embed::layers();
    let mut budget = profile.budget();
    // The GPU encoder's scratch, off the drapes' limits, as a window's
    // session reserves it (CB4): nothing when the plan does not encode.
    budget.reserved[tuile_core::budget::Class::Drape] =
        tuile_wgpu::encode_reservation(gpu.imagery_plan(), 1);
    let resident_bytes = profile.gpu_bytes;
    let pinned_level = budget.pinned_level;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(profile.runtime_workers)
        .max_blocking_threads(profile.blocking_threads)
        .thread_name("tuile-runtime")
        .enable_all()
        .build()
        .map_err(|e| Refused::Session(e.to_string()))?;
    let handle = runtime.handle().clone();
    let plan = crate::native::launch::Plan {
        host: Arc::clone(&start.host),
        terrain: start.host.terrain(),
        layers,
        opening: 0,
        store: start.store.clone(),
        config: profile.traversal(),
        budget,
        profile: profile.clone(),
        timeout: crate::launch::START_TIMEOUT,
        imagery_plan: gpu.imagery_plan(),
        // The same choice on the same adapter, for tiles stored compressed.
        stored_imagery: pollster::block_on(tuile_wgpu::adapter_plan(
            start.imagery_compression,
            None,
        ))
        .1,
        instruments: attached,
    };
    let launch = crate::native::launch::start(&handle, plan.clone());
    let launch = if profile.hold_window_until_warm {
        crate::launch::Launch::finished(Ok(launch.wait().map_err(Refused::Session)?))
    } else {
        launch
    };
    let retries = (!profile.hold_window_until_warm).then(|| {
        let handle = handle.clone();
        crate::launch::Retries::new(move || crate::native::launch::start(&handle, plan.clone()))
    });
    let (requests, queue) = std::sync::mpsc::channel();
    let config = ViewerConfig {
        // Driven through its own entries, not through a frame host.
        frame_host: None,
        controller: tuile_camera::CameraController::new(
            crate::start::StartView::from(start.view).camera(),
        )
        .with_min_altitude(1.0),
        title: crate::embed::identity().name.clone(),
        layers,
        layer: 0,
        here: None,
        requests: queue,
        remembers: false,
        clock: start.clock,
        air: tuile_atmosphere::AirTuning::default(),
        pinned_level,
        profile,
        retries,
        window: winit::window::Window::default_attributes(),
        controls: start.controls,
        backends: None,
        imagery_compression: start.imagery_compression,
        imagery_encode_level: tuile_wgpu::DEFAULT_ENCODE_LEVEL,
        lighting: start.lighting,
        record: Default::default(),
        // The run's, all on, and a switch never kept: a run leaves the
        // person's choice alone.
        tilesets: Vec::new(),
        tilesets_on,
        tileset_filter: Default::default(),
        keeps_choices: false,
    };
    let mut app = App::new(config, launch);
    app.speak_through(said);
    if let Some(watch) = frame_watch {
        app.watch_frames(watch);
    }
    app.start_offscreen(gpu, start.size, start.scale, rig);
    Ok(Brought {
        app,
        requests,
        runtime,
        resident_bytes,
        pinned_level,
    })
}

/// What a run without a window says to the person: a line in the log, since
/// there is nobody to dismiss an alert.
fn said(title: &str, text: &str) -> bool {
    tracing::warn!(title, text, "said to the person");
    true
}

/// A mouse button, as a window has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// Drags the globe.
    Primary,
    /// Tilts (up and down) and turns (left and right) it.
    Secondary,
}

impl Button {
    fn of_a_window(self) -> winit::event::MouseButton {
        match self {
            Self::Primary => winit::event::MouseButton::Left,
            Self::Secondary => winit::event::MouseButton::Right,
        }
    }
}

/// A frame the engine finished: tightly packed RGBA8, sRGB, top row first.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub pixels: &'a [u8],
    pub size: (u32, u32),
}

/// The application off screen: see the module.
pub struct OffscreenViewer {
    app: App,
    /// The session's: its loads, its store, its server's thread.
    runtime: Option<tokio::runtime::Runtime>,
    /// Steering requests: none are sent, but the application's queue lives
    /// as long as its sender.
    _requests: Sender<Request>,
}

impl OffscreenViewer {
    /// Brings the application up on one offscreen eye of `start.size`.
    pub fn start(start: OffscreenStart) -> Result<Self, Refused> {
        let profile = crate::profile::Profile::current();
        let brought = bring_up(Bringing {
            start,
            rig: Rig::MONO,
            profile,
            tilesets_on: Vec::new(),
            switchable: false,
            instruments: None,
        })?;
        Ok(Self {
            app: brought.app,
            runtime: Some(brought.runtime),
            _requests: brought.requests,
        })
    }

    /// The adapter drawing, as a person reads it.
    pub fn adapter(&self) -> Option<String> {
        self.app.adapter_info().map(adapter_summary)
    }

    /// The wait between two turns: one refresh of the display the engine
    /// paces its uploads for.
    pub fn refresh(&self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.app.refresh_hz.max(1)))
    }

    /// One turn of the application's loop, and the frame it drew if it drew
    /// one: `None` while the session warms up, and on a turn with nothing
    /// new to show.
    pub fn turn(&mut self) -> Option<Picture<'_>> {
        let drew = match self.app.turn() {
            Turn::End => false,
            Turn::Flow(_) => self.app.render_if_asked(),
        };
        self.app.land();
        if !drew {
            return None;
        }
        let (pixels, size) = self.app.eye_pixels(0)?;
        Some(Picture { pixels, size })
    }

    /// A button pressed at `at`, device pixels.
    pub fn press(&mut self, button: Button, at: (f64, f64)) {
        self.app.pointer_moved(at);
        self.app.button(button.of_a_window(), true);
        self.app.acted();
    }

    /// A button let go.
    pub fn release(&mut self, button: Button) {
        self.app.button(button.of_a_window(), false);
        self.app.acted();
    }

    /// The pointer moved to `at`, device pixels.
    pub fn move_to(&mut self, at: (f64, f64)) {
        self.app.pointer_moved(at);
        self.app.acted();
    }

    /// The wheel turned `lines` (positive: in) with the pointer at `at`.
    pub fn wheel(&mut self, lines: f64, at: (f64, f64)) {
        self.app.pointer_moved(at);
        self.app.wheel(lines);
        self.app.acted();
    }

    /// Tilts the view by `radians` (+ up), as a right-drag does.
    pub fn tilt(&mut self, radians: f64) {
        self.app.tilt_by(radians);
        self.app.acted();
    }

    /// Turns the heading by `radians`, as a right-drag across does.
    pub fn turn_heading(&mut self, radians: f64) {
        self.app.turn_by(radians);
        self.app.acted();
    }

    /// Moves the ground under the centre by `share` of the view (x right,
    /// y down), as a drag from the centre does.
    pub fn pan(&mut self, share: (f64, f64)) {
        self.app.pan_by(share);
        self.app.acted();
    }

    /// A key typed alone: the application's key table (`N` north up, `W`
    /// wireframe…).
    pub fn key(&mut self, typed: char) {
        self.app.typed(typed);
        self.app.acted();
    }

    /// The frame is now `size` device pixels.
    pub fn resize(&mut self, size: (u32, u32)) {
        self.app.resized(size);
    }

    /// The frame's size, device pixels.
    pub fn size(&self) -> (u32, u32) {
        self.app.screen_size().map_or((1, 1), |(size, _)| size)
    }

    /// Why the session ended, once it has.
    pub fn ended(&self) -> Option<&'static str> {
        self.app.ending()
    }
}

impl Drop for OffscreenViewer {
    fn drop(&mut self) {
        // As a desktop's session ends: the stream, the store written down,
        // the server joined.
        self.app.shut_down();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(10));
        }
    }
}
