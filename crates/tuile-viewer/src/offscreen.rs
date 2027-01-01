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

pub use crate::app::RenderSplit;
use crate::app::{App, Rig, Turn, ViewerConfig};
use crate::embed::ViewerHost;
use crate::menu::handheld::{Line, Section, Shell, Table};
use crate::steer::{Command, Goto, Request};

// `STOPS` is the focal-length ladder and `FIELD_STOPS` its fisheye twin: both
// are ladders the same two keys walk, so both belong on the public surface.
// `DEFAULT_FISHEYE_FOV_DEG` is the field a fisheye opens at, the counterpart of
// a default focal length.
pub use crate::lens::{
    Lens, DEFAULT_FISHEYE_FOV_DEG, FIELD_STOPS, RACK_PER_NOTCH, RACK_PER_PRESS, STOPS,
};
pub use crate::lighting::Lighting;
pub use crate::sea::{Sea, SeaShown};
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
            Self::Session(why) => write!(
                f,
                "the session did not start: {}",
                crate::native::limits::explain(why)
            ),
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
    /// The procedural sea: off unless asked, as in every viewer.
    pub sea: Sea,
    /// The camera's lens: the globe's own field unless asked, as in every
    /// viewer (`crate::lens`).
    pub lens: crate::lens::Lens,
    /// The instant the scene is lit for, and how it runs.
    pub clock: ClockSettings,
    pub imagery_compression: ImageryCompression,
    /// How hard the GPU encoder searches each block.
    pub imagery_encode_level: u32,
    /// The air's tuning.
    pub air: tuile_atmosphere::AirTuning,
    /// The look's compensation where a scene changes it as the film goes
    /// ([`crate::scene::Air::compensation_ev`]).
    pub compensation_ev: Option<tuile_scene::Expr<f64>>,
    /// The scene played, when it moves ([`crate::scene::Opened::played`]).
    pub played: Option<crate::scene::Played>,
    /// Whether the on-screen controls (the compass, the zoom buttons) are
    /// drawn into the frame and take the pointer first, as in a window.
    pub controls: bool,
    /// The 3D Tiles tilesets on offer beside the host's: a scene's.
    pub tilesets: Vec<crate::embed::TilesetChoice>,
    /// Those switched on at the start, by asset number.
    pub tilesets_on: Vec<i64>,
    /// How each joins the scene, by asset: a scene's `detail` and
    /// `ground`; the default for the rest.
    pub tileset_fit: Vec<(i64, crate::scene::TilesetFit)>,
    /// The survey terrains the host offers, each a switch in the Relief menu
    /// — off unless the person's kept choice names it
    /// (`crate::survey_terrain`). None by default.
    pub surveys: Vec<SurveyChoice>,
}

impl std::fmt::Debug for OffscreenStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OffscreenStart")
            .field("store", &self.store)
            .field("view", &self.view)
            .field("size", &self.size)
            .field("adapter", &self.adapter)
            .field("lighting", &self.lighting)
            .field("sea", &self.sea)
            .finish_non_exhaustive()
    }
}

/// The budget's signals as of an instant: what the terminal's budget views
/// are written from, the window's own numbers as text.
#[derive(Debug, Clone)]
pub struct BudgetSample {
    signals: tuile_core::budget::BudgetSignals,
    at: std::time::Instant,
}

impl BudgetSample {
    /// Whether the signals are the same as `other`'s: published again with
    /// nothing changed is no news.
    pub fn same_as(&self, other: &Self) -> bool {
        self.signals == other.signals
    }

    /// The views, each a name and lines of at most `cols` characters; the
    /// rates are against `before`.
    pub fn views(&self, before: Option<&Self>, cols: usize) -> Vec<(&'static str, Vec<String>)> {
        let before = before.map(|b| (&b.signals, self.at.duration_since(b.at).as_secs_f64()));
        tuile_ui::budget_text::views(&self.signals, before, cols)
            .into_iter()
            .map(|view| (view.name, view.lines))
            .collect()
    }

    /// One line: what the GPU holds against the budget, the loads, the
    /// pressure.
    pub fn summary(&self) -> String {
        tuile_ui::budget_text::summary(&self.signals)
    }
}

/// The legend of every budget view, for the help.
pub const BUDGET_LEGEND: [&str; 4] = tuile_ui::budget_text::LEGEND;

pub use crate::embed::{ImageryChoice, SurveyChoice, TilesetChoice};

/// The entries of the viewers' shared menu over these layers and tilesets,
/// by section: what macOS, a page and the phones draw their menus from. For
/// a front end with controls of its own to check itself against.
pub fn shared_menu(
    layers: &[ImageryChoice],
    tilesets: &[TilesetChoice],
    surveys: &[SurveyChoice],
) -> Vec<(&'static str, Vec<String>)> {
    crate::menu::titles(layers, tilesets, surveys)
}

/// A section of the viewers' shared menu, as a front end without the
/// system's menus shows it ([`OffscreenViewer::menu`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSection {
    pub title: &'static str,
    pub lines: Vec<MenuLine>,
}

/// A line of a [`MenuSection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuLine {
    pub title: String,
    /// What [`OffscreenViewer::choose`] takes; `None` for a line that says
    /// something and cannot be chosen.
    pub id: Option<usize>,
    /// Whether what it switches is on; `None` for an action.
    pub checked: Option<bool>,
}

/// What a chosen line leaves to the front end: what the application would do
/// with a system it does not have here — a shutter over a window, the
/// machine's clipboard, a window of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chosen {
    /// Nothing: the application carries it out on the next turn.
    Done,
    /// Save the frame shown.
    Snapshot,
    /// Give the person [`OffscreenViewer::link`].
    CopyLink,
    /// Ask the person for a link, for [`OffscreenViewer::go_to_link`].
    PasteLink,
    /// Show the budget ([`OffscreenViewer::budget`]).
    Budget,
}

impl Chosen {
    /// Who carries `command` out.
    fn of(command: &Command) -> Self {
        match command {
            Command::Snapshot => Self::Snapshot,
            Command::CopyLink => Self::CopyLink,
            Command::PasteLink => Self::PasteLink,
            Command::BudgetWindow(_) => Self::Budget,
            _ => Self::Done,
        }
    }
}

/// The scene's clock in a few characters: `2026-06-21 19:42 UTC · ×60`.
fn clock_text(instant: f64, rate: f64) -> String {
    let at = tuile_atmosphere::clock::format_rfc3339(instant);
    let minute: String = at.chars().take(16).collect();
    let pace = match rate {
        1.0 => String::new(),
        0.0 => " · paused".to_owned(),
        rate => format!(" · ×{rate}"),
    };
    format!("{} UTC{pace}", minute.replace('T', " "))
}

fn menu_table(
    layers: &[ImageryChoice],
    tilesets: &[TilesetChoice],
    surveys: &[SurveyChoice],
) -> Table {
    Table::new(layers, tilesets, surveys, Shell::Terminal)
}

/// The sections as a front end takes them: a separator is a drawing's.
fn as_sections(sections: Vec<Section>) -> Vec<MenuSection> {
    let line = |line| match line {
        Line::Item { title, id, checked } => Some(MenuLine {
            title,
            id: Some(id),
            checked,
        }),
        Line::Note { title } => Some(MenuLine {
            title,
            id: None,
            checked: None,
        }),
        Line::Separator => None,
    };
    let section = |Section { title, lines }| MenuSection {
        title,
        lines: lines.into_iter().filter_map(line).collect(),
    };
    sections.into_iter().map(section).collect()
}

/// The menu [`OffscreenViewer::menu`] gives over these layers and tilesets,
/// with everything at its default: for a front end to check itself against
/// [`shared_menu`].
pub fn default_menu(
    layers: &[ImageryChoice],
    tilesets: &[TilesetChoice],
    surveys: &[SurveyChoice],
) -> Vec<MenuSection> {
    as_sections(menu_table(layers, tilesets, surveys).sections(&crate::menu::State::default()))
}

/// The folder the window's snapshots go into by default (`Pictures/Tuile`
/// in the home directory): where the terminal saves a capture when it is
/// not told. `None` where there is no home.
pub fn captures_folder() -> Option<std::path::PathBuf> {
    crate::photo::folder(&crate::photo::SnapshotSettings::default())
}

/// What the command line asked: a start, or the usage.
pub enum Asked {
    Start(Box<OffscreenStart>),
    Help(String),
    /// The configuration file the command line named cannot be read: the
    /// message names the file and the key, never a value.
    Refused(String),
}

/// Reads a window's command line — the view (`--lon --lat --altitude
/// --heading --pitch`), the sources by address (`--terrain-url`,
/// `--imagery-template`…), `--lighting`, `--time`… — into a start over
/// `host`. Flags a window has and a frame off screen does not use
/// (recording, `--here`) are read and left aside.
///
/// The configuration is read as a window reads it, for this session only and
/// without keeping anything: `--config`'s file, else `config_file` in the
/// host's support directory if it is there. Its token is then the one the
/// host's credential finds, after the environment's. A front end passes a
/// file name of its own, so that it never reads the window's.
///
/// The tile store is the host's, in a directory of its own beside the
/// window's: a window and a shell open together do not share one.
///
/// `--scene` opens a scene document as a window does
/// (`crate::native::scene`): its sources in place of the host's, its eye,
/// clock, air and tilesets — a flag winning over what it says.
pub fn from_command_line(
    host: Arc<dyn ViewerHost>,
    args: &[String],
    config_file: &str,
) -> Result<Asked, String> {
    let mut invocation = Ok(crate::start::parse(args)?);
    // The scene's sources only: a shell reads the configuration for its
    // token, and draws the host's sources unless a scene names its own.
    let mut sourced = crate::config_file::Settings::default();
    let taken = match crate::native::taken_from_the_scene(
        host.as_ref(),
        args,
        &mut invocation,
        &mut sourced,
    ) {
        Ok(taken) => taken,
        Err(why) => return Ok(Asked::Refused(why)),
    };
    let Ok(invocation) = invocation else {
        return Ok(Asked::Help(crate::start::usage()));
    };
    let crate::start::Invocation::Run {
        config,
        view,
        addresses,
        compression,
        encode_level,
        clock,
        lighting,
        sea,
        lens,
        ..
    } = invocation
    else {
        return Ok(Asked::Help(crate::start::usage()));
    };
    let identity = host.identity();
    let settings = match crate::import::start(
        &identity.config_section,
        config.as_deref(),
        &crate::host::Machine,
        &identity.name,
        config_file,
    ) {
        Ok(settings) => settings,
        Err(error) => return Ok(Asked::Refused(error.to_string())),
    };
    // The look, as the window resolves it: the flags, else the host's
    // settings, else what the person's last session kept (the menu's
    // lighting, the compression), else the defaults; the same function.
    let scene = crate::native::settings::scene(
        crate::native::settings::SceneFlags {
            compression,
            encode_level,
            lighting,
            sea,
            lens,
            clock,
            scene: taken.opened.clone(),
        },
        &crate::host::Machine,
        &crate::native::settings::Kept::read(),
        &|name| std::env::var(name).ok(),
    );
    let scene = match scene {
        Ok(scene) => scene,
        Err(why) => return Ok(Asked::Refused(why)),
    };
    let host = crate::native::configured::Configured::wrap(host, sourced);
    let catalogue = addresses.catalogue.clone();
    let host = crate::native::open::Addressed::wrap(host, addresses);
    let host = crate::native::catalogued::Catalogued::wrap(
        host,
        catalogue.as_deref(),
        settings.built_in_sources,
        // As the window reads it: off unless the person turned the survey
        // terrain on, and then the same choice the window was left on.
        crate::native::settings::survey_terrain(
            &crate::host::Machine,
            crate::native::survey_terrain_kept,
        ),
        // And to the tolerance the window was left on.
        crate::ground_mesh::chosen(None, crate::native::ground_mesh_kept),
    );
    let store = tuile_storage_foyer::default_cache_dir()
        .join(format!("{}-offscreen", host.identity().store));
    // Every survey the host offers, a switch each in the Relief menu of the
    // terminal's panel. Read before the host is handed over.
    let surveys = host.relief_listing();
    Ok(Asked::Start(Box::new(OffscreenStart {
        host,
        store,
        view: view.into(),
        size: (1, 1),
        scale: 1.0,
        adapter: AdapterChoice::Preferred,
        lighting: scene.lighting,
        sea: scene.sea,
        lens: scene.lens,
        clock: scene.clock,
        imagery_compression: scene.compression,
        imagery_encode_level: scene.encode_level,
        air: scene.air,
        compensation_ev: scene.compensation_ev,
        played: scene.played,
        controls: false,
        tilesets: taken.offered(Vec::new()),
        tilesets_on: taken.on.clone().unwrap_or_default(),
        tileset_fit: taken.fit,
        surveys,
    })))
}

/// What [`bring_up`] is given: an offscreen start, and what a headless run
/// states on top of it.
pub(crate) struct Bringing {
    pub start: OffscreenStart,
    pub rig: Rig,
    pub profile: crate::profile::Profile,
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
    // Before anything opens a file: a shell started from an icon allows 256.
    crate::native::limits::lift_the_open_file_limit();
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
        ground_mesh: crate::ground_mesh::chosen(None, crate::native::ground_mesh_kept),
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
        air: start.air,
        compensation_ev: start.compensation_ev,
        played: start.played,
        pinned_level,
        profile,
        retries,
        window: winit::window::Window::default_attributes(),
        controls: start.controls,
        air_toggle: true,
        refining_indicator: true,
        backends: None,
        imagery_compression: start.imagery_compression,
        imagery_encode_level: start.imagery_encode_level,
        lighting: start.lighting,
        sea: start.sea,
        lens: start.lens,
        // Read where the host was wrapped with it (`from_command_line`), and
        // read the same way: off unless the person turned it on. Only the
        // menu's mark is at stake here — the globe was composed already.
        survey_terrain: crate::native::settings::survey_terrain(
            &crate::host::Machine,
            crate::native::survey_terrain_kept,
        ),
        record: Default::default(),
        // The run's, and a switch never kept: a run leaves the person's
        // choice alone.
        tilesets: start.tilesets,
        tilesets_on: start.tilesets_on,
        tileset_fit: start.tileset_fit,
        surveys: start.surveys.clone(),
        tileset_filter: Default::default(),
        steep_faces: Default::default(),
        keeps_choices: false,
        extensions: start.host.extensions(),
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
    /// Where the turn that drew it spent its time.
    pub split: TurnSplit,
}

/// The newest frame the readback has brought, waiting for the loop: the
/// capture worker puts it here, the turn takes it. A frame the loop did not
/// take in time is replaced, never queued.
#[derive(Default)]
struct Mailbox {
    state: std::sync::Mutex<MailboxState>,
}

#[derive(Default)]
struct MailboxState {
    waiting: Option<(Vec<u8>, (u32, u32))>,
    /// A buffer the loop gave back, to be filled again.
    spare: Vec<u8>,
}

struct MailboxSink(Arc<Mailbox>);

impl crate::app::capture::FrameSink for MailboxSink {
    fn accept(&mut self, _frame: u64, rgba: &[u8], size: (u32, u32)) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut buffer = match state.waiting.take() {
            Some((replaced, _)) => replaced,
            None => std::mem::take(&mut state.spare),
        };
        buffer.clear();
        buffer.extend_from_slice(rgba);
        state.waiting = Some((buffer, size));
    }
}

impl Mailbox {
    /// Moves the waiting frame into `held`, giving `held`'s old buffer back.
    fn take(&self, held: &mut Vec<u8>) -> Option<(u32, u32)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (buffer, size) = state.waiting.take()?;
        state.spare = std::mem::replace(held, buffer);
        Some(size)
    }
}

/// The frames of the readback pipeline, as they reach the loop.
struct Pipeline {
    mailbox: Arc<Mailbox>,
    held: Vec<u8>,
}

/// The application off screen: see the module.
pub struct OffscreenViewer {
    app: App,
    /// The session's: its loads, its store, its server's thread.
    runtime: Option<tokio::runtime::Runtime>,
    /// Steering requests: the links of [`OffscreenViewer::apply_link`].
    requests: Sender<Request>,
    split: TurnSplit,
    /// How long the loop may sleep before the next turn: what the engine's
    /// own pacing asked for.
    wake: Duration,
    /// The readback that does not wait, once asked for ([`Self::pipeline`]).
    pipeline: Option<Pipeline>,
}

/// How long to wait for the next turn. None when the turn drew a frame: the
/// next one is due at once (a drawn frame is what the engine's pacing runs
/// the next turn for), and a refresh spent waiting for input between two
/// frames that are flowing is time the next frame is not made in. Otherwise,
/// until the engine's own deadline when it set one (a quiet view wakes a few
/// times a second, not sixty), one refresh when it asked to be woken by an
/// event. Input ends any wait sooner.
fn wake_after(
    flow: winit::event_loop::ControlFlow,
    drew: bool,
    refresh: Duration,
    now: std::time::Instant,
) -> Duration {
    use winit::event_loop::ControlFlow;
    if drew {
        return Duration::ZERO;
    }
    match flow {
        ControlFlow::WaitUntil(at) => at.saturating_duration_since(now),
        ControlFlow::Wait | ControlFlow::Poll => refresh,
    }
}

/// Where the last [`OffscreenViewer::turn`]'s time went.
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnSplit {
    /// The application's step: sessions, commands, pacing.
    pub step: Duration,
    /// Drawing the frame and reading it back, whole.
    pub render: Duration,
    /// Of which waiting for the GPU: its frame, the copy and the mapping.
    pub gpu_wait: Duration,
    /// Of which waiting for the worker that reads and scans the frame.
    pub worker_wait: Duration,
    /// What follows the frame.
    pub land: Duration,
    /// Whether the turn drew a frame.
    pub drew: bool,
    /// Of `render`, where the frame's CPU time went (empty when nothing was
    /// drawn).
    pub parts: RenderSplit,
}

impl OffscreenViewer {
    /// Brings the application up on one offscreen eye of `start.size`.
    pub fn start(start: OffscreenStart) -> Result<Self, Refused> {
        let profile = crate::profile::Profile::current();
        let mut start = start;
        // The tilesets on offer: the host's, then the scene's it does not
        // have; those on: what a scene or a flag says, else what the
        // settings and TUILE_TILESETS ask for, else what the person left on
        // in the window (read, never written: a shell keeps no choice of
        // its own).
        let mut offered = start.host.tilesets();
        for choice in std::mem::take(&mut start.tilesets) {
            if !offered.iter().any(|o| o.asset == choice.asset) {
                offered.push(choice);
            }
        }
        if start.tilesets_on.is_empty() {
            let asked = crate::native::settings::tilesets(None, &crate::host::Machine)
                .map_err(Refused::Session)?;
            start.tilesets_on = crate::native::settings::tilesets_on(
                asked,
                &offered,
                &crate::host::Machine,
                crate::native::tilesets_kept_on,
            );
        }
        start.tilesets = offered;
        let brought = bring_up(Bringing {
            start,
            rig: Rig::MONO,
            profile,
            switchable: false,
            instruments: None,
        })?;
        Ok(Self {
            app: brought.app,
            runtime: Some(brought.runtime),
            requests: brought.requests,
            split: TurnSplit::default(),
            wake: Duration::ZERO,
            pipeline: None,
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

    /// How long the loop may sleep before the next turn: the engine's own
    /// deadline, never more than a quarter second, a refresh when it has none.
    pub fn wake(&mut self) -> Duration {
        let wake = self.wake.min(Duration::from_millis(250));
        // A frame still on its way is looked for again when it is likely to
        // have landed, as the last one measured: the loop then takes it as
        // it arrives, and does not wait a refresh for it.
        match self.pipeline.as_ref().and(self.app.readback_due()) {
            Some(due) => wake.min(due.max(Duration::from_millis(1))),
            None => wake,
        }
    }

    /// From now on a frame is read back while the next is drawn: the turn
    /// that draws returns the frame drawn before it, once it has landed, and
    /// never waits for the GPU. At most `depth` frames are on their way at
    /// any size the picture comes to. A frame of a size the picture no longer
    /// has is dropped when it lands.
    pub fn pipeline(&mut self, depth: usize) -> Result<(), String> {
        let mailbox = Arc::new(Mailbox::default());
        self.app
            .start_pipeline(depth, Box::new(MailboxSink(Arc::clone(&mailbox))))?;
        self.pipeline = Some(Pipeline {
            mailbox,
            held: Vec::new(),
        });
        Ok(())
    }

    /// The readback pipeline's turn: the newest frame that landed, if it is
    /// of the size the picture has now.
    fn landed(&mut self, split: TurnSplit) -> Option<Picture<'_>> {
        self.app.poll_capture();
        let pipeline = self.pipeline.as_mut()?;
        let size = pipeline.mailbox.take(&mut pipeline.held)?;
        if self.app.screen_size().map(|(now, _)| now) != Some(size) {
            return None;
        }
        Some(Picture {
            pixels: &pipeline.held,
            size,
            split,
        })
    }

    /// One turn of the application's loop, and the frame it drew if it drew
    /// one: `None` while the session warms up, and on a turn with nothing
    /// new to show.
    pub fn turn(&mut self) -> Option<Picture<'_>> {
        let began = std::time::Instant::now();
        let turned = self.app.turn();
        let stepped = began.elapsed();
        let rendering = std::time::Instant::now();
        let drew = match turned {
            Turn::End => false,
            Turn::Flow(flow) => {
                let drew = self.app.render_if_asked();
                self.wake = wake_after(flow, drew, self.refresh(), std::time::Instant::now());
                drew
            }
        };
        let rendered = rendering.elapsed();
        let landing = std::time::Instant::now();
        self.app.land();
        let (gpu, worker) = if drew {
            self.app.eye_waits()
        } else {
            Default::default()
        };
        self.split = TurnSplit {
            step: stepped,
            render: rendered,
            gpu_wait: gpu,
            worker_wait: worker,
            land: landing.elapsed(),
            drew,
            parts: if drew {
                self.app.render_split()
            } else {
                RenderSplit::default()
            },
        };
        if self.pipeline.is_some() {
            return self.landed(self.split);
        }
        if !drew {
            return None;
        }
        let (pixels, size) = self.app.eye_pixels(0)?;
        Some(Picture {
            pixels,
            size,
            split: self.split,
        })
    }

    /// Where the last turn's time went.
    pub fn split(&self) -> TurnSplit {
        self.split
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

    /// The link that brings a viewer back to this view and this moment: the
    /// one the window's `view url` gives.
    pub fn link(&self) -> String {
        self.app.link_to_this_view()
    }

    /// The budget's published signals now, the ones the window's board is
    /// drawn from: `None` before the first (they are published every half
    /// second).
    pub fn budget(&self) -> Option<BudgetSample> {
        tuile_core::metrics::budget().map(|signals| BudgetSample {
            signals,
            at: std::time::Instant::now(),
        })
    }

    /// Whose pictures these are, as text: the imagery layer's name and
    /// attribution and the credits of the 3D Tiles drawn. Never empty once
    /// a layer is drawn; a front end shows it whole.
    pub fn credits(&self) -> String {
        self.app.credits_text()
    }

    /// Whether the credits bar is drawn into the frame (it is, unless
    /// said). A host that shows [`OffscreenViewer::credits`] itself beside
    /// the picture takes the bar out, and the picture keeps the whole frame:
    /// the credits are then the host's to show, always.
    pub fn draw_credits_bar(&mut self, drawn: bool) {
        self.app.set_credits_bar(drawn);
    }

    /// The imagery layers the host offers, each as its name and attribution,
    /// in the order the window's `I` goes round them.
    pub fn layers(&self) -> Vec<(String, String)> {
        crate::embed::layers()
            .iter()
            .map(|layer| (layer.name.clone(), layer.attribution.clone()))
            .collect()
    }

    /// The layer being draped: an index into [`OffscreenViewer::layers`].
    pub fn layer(&self) -> usize {
        crate::snapshot::current().map_or(0, |snapshot| snapshot.layer)
    }

    /// Drapes layer `index` of [`OffscreenViewer::layers`]: the same
    /// `imagery?name=` link the window's menu and a script send, so the
    /// layer changes as it does there. An index past the list is refused.
    pub fn use_layer(&mut self, index: usize) -> Result<(), String> {
        let key = crate::embed::layers()
            .get(index)
            .map(|layer| layer.key.clone())
            .ok_or_else(|| format!("there is no imagery layer {}", index + 1))?;
        self.apply_link(&format!("{}://imagery?name={key}", crate::steer::scheme()))
    }

    /// The host's 3D Tiles tilesets: asset number, name, and whether it is
    /// switched on.
    pub fn tilesets(&self) -> Vec<(i64, String, bool)> {
        self.app.tileset_list()
    }

    /// Switches the tileset `asset` on or off: the same
    /// `tileset?asset=&show=` link the window's menu and a script send.
    pub fn switch_tileset(&mut self, asset: i64, on: bool) -> Result<(), String> {
        let show = if on { "on" } else { "off" };
        self.apply_link(&format!(
            "{}://tileset?asset={asset}&show={show}",
            crate::steer::scheme()
        ))
    }

    /// What there is of the procedural sea, for a status line.
    pub fn sea(&self) -> SeaShown {
        self.app.sea_shown()
    }

    /// Switches the procedural sea on or off, whichever it is not: the same
    /// `view?sea=` link the window's menu and a script send.
    pub fn switch_sea(&mut self) -> Result<(), String> {
        let sea = if self.sea() == SeaShown::Off {
            Sea::ON
        } else {
            Sea::OFF
        };
        self.apply_link(&format!("{}://view?sea={sea}", crate::steer::scheme()))
    }

    /// Whether the last turn's picture would change for one reason only, the
    /// waves moving: nothing the person did, nothing that loads. A front end
    /// whose link is slow may leave such a frame out.
    pub fn only_waves_move(&self) -> bool {
        self.app.waves_only()
    }

    /// Carries out a steering link (`tuile://goto?…`, any action a link can
    /// carry) as the window does, on the next turn: it is the same request
    /// the window's URL handler sends. A link the session cannot do — an
    /// unknown action, a bad value, an action that needs a window — is
    /// refused here, by name, with the reason.
    pub fn apply_link(&mut self, url: &str) -> Result<(), String> {
        self.app.check_link(url)?;
        self.requests
            .send(Request::Url(url.to_owned()))
            .map_err(|_| "the session has ended".to_owned())
    }

    /// The viewers' shared menu, as it stands: every section, its lines and
    /// their check marks, read from the state last published. Under *Time*,
    /// first, the scene's clock.
    pub fn menu(&self) -> Vec<MenuSection> {
        let now = self.app.published();
        let mut sections = as_sections(self.table().sections(&now));
        for section in sections.iter_mut().filter(|s| s.title == "Time") {
            let line = MenuLine {
                title: clock_text(now.clock.instant, now.clock.rate),
                id: None,
                checked: None,
            };
            section.lines.insert(0, line);
        }
        sections
    }

    /// The person chose the line `id` of [`OffscreenViewer::menu`]: the same
    /// command the window's menu sends, carried out on the next turn, or what
    /// is left to the caller.
    pub fn choose(&mut self, id: usize) -> Result<Chosen, String> {
        let command = self
            .table()
            .command(id, &self.app.published())
            .ok_or_else(|| format!("the menu has no line {id} to choose"))?;
        let chosen = Chosen::of(&command);
        if chosen == Chosen::Done {
            self.requests
                .send(Request::Do(command))
                .map_err(|_| "the session has ended".to_owned())?;
        }
        Ok(chosen)
    }

    fn table(&self) -> Table {
        let tilesets: Vec<TilesetChoice> = self
            .tilesets()
            .into_iter()
            .map(|(asset, name, _)| TilesetChoice::new(&name, asset))
            .collect();
        menu_table(
            crate::embed::layers(),
            &tilesets,
            &self.app.survey_choices(),
        )
    }

    /// Goes where `text` says, as *Go to Copied Link* does with what the
    /// clipboard holds: only a link to a view; anything else is answered by
    /// [`OffscreenViewer::said`].
    pub fn go_to_link(&mut self, text: &str) -> Result<(), String> {
        self.requests
            .send(Request::Pasted(Some(text.to_owned())))
            .map_err(|_| "the session has ended".to_owned())
    }

    /// The last thing the application said to the person, for the few
    /// seconds it stands: what the window's title bar shows.
    pub fn said(&self) -> Option<&str> {
        self.app.notice_text()
    }

    /// The budget's line, while *Budget Line* is on.
    pub fn budget_line(&self) -> Option<String> {
        self.app.budget_line_text()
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

#[cfg(test)]
mod wake_tests {
    use super::*;
    use winit::event_loop::ControlFlow;

    /// The loop sleeps until the engine's own deadline, and a refresh when
    /// the engine set none.
    #[test]
    fn the_loop_sleeps_as_long_as_the_engine_asks() {
        let now = std::time::Instant::now();
        let refresh = Duration::from_millis(16);
        let later = now + Duration::from_millis(200);
        let waits = |flow, drew, at| wake_after(flow, drew, refresh, at);
        assert_eq!(
            waits(ControlFlow::WaitUntil(later), false, now),
            Duration::from_millis(200)
        );
        assert_eq!(
            waits(ControlFlow::WaitUntil(now), false, later),
            Duration::ZERO
        );
        assert_eq!(waits(ControlFlow::Wait, false, now), refresh);
        assert_eq!(waits(ControlFlow::Poll, false, now), refresh);
    }

    /// A frame drawn means the next is due: the loop does not wait for input
    /// in between, whatever the engine said.
    #[test]
    fn a_turn_that_drew_never_waits() {
        let now = std::time::Instant::now();
        let refresh = Duration::from_millis(16);
        for flow in [
            ControlFlow::Wait,
            ControlFlow::Poll,
            ControlFlow::WaitUntil(now + Duration::from_secs(1)),
        ] {
            assert_eq!(wake_after(flow, true, refresh, now), Duration::ZERO);
        }
    }
}

#[cfg(all(test, feature = "offscreen"))]
mod mailbox_tests {
    use super::*;
    use crate::app::capture::FrameSink;

    /// The loop takes the newest frame only: a frame that lands over one
    /// not taken replaces it, nothing queues, and a taken frame is taken once.
    #[test]
    fn the_mailbox_keeps_the_newest_frame_and_gives_it_once() {
        let mailbox = Arc::new(Mailbox::default());
        let mut sink = MailboxSink(Arc::clone(&mailbox));
        let mut held = Vec::new();
        assert_eq!(mailbox.take(&mut held), None, "nothing landed");
        sink.accept(0, &[1; 8], (2, 1));
        sink.accept(1, &[2; 16], (2, 2));
        assert_eq!(mailbox.take(&mut held), Some((2, 2)));
        assert_eq!(held, vec![2; 16], "the older frame is gone");
        assert_eq!(mailbox.take(&mut held), None, "a frame is given once");
        sink.accept(2, &[3; 8], (2, 1));
        assert_eq!(mailbox.take(&mut held), Some((2, 1)));
        assert_eq!(held, vec![3; 8], "the size of each frame is its own");
    }
}
