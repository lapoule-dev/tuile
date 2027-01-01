// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The winit application: owns the window, surface and render loop, feeds
//! pixel gestures to the render-agnostic [`tuile_camera::CameraController`] and
//! drives the geometry stream through the [`ContentPump`].

mod budget_screen;
mod budget_window;
#[cfg(feature = "offscreen")]
// The streaming policy, its settings, sinks and pre-roll are what `control`
// drives; the build with `offscreen` alone has the synchronous read only.
#[cfg_attr(not(feature = "control"), allow(dead_code))]
pub(crate) mod capture;
mod command;
mod compensation;
mod compression;
mod credits;
mod demand;
#[cfg(feature = "offscreen")]
#[cfg_attr(not(feature = "control"), allow(dead_code))]
mod driven;
mod extensions;
mod eyes;
mod flight;
mod frame;
mod gestures;
mod imagery;
#[cfg(not(target_arch = "wasm32"))]
mod importing;
mod input;
mod landing;
mod lifecycle;
mod loading;
mod messages;
#[cfg(feature = "offscreen")]
#[cfg_attr(not(feature = "control"), allow(dead_code))]
pub(crate) mod offscreen;
mod pacing;
mod pictures;
pub(crate) mod playback;
mod predicting;
mod readout;
mod scene_play;
mod screen;
mod script;
mod settings_page;
mod setup;
mod shutter;
pub(crate) use compression::compression_name;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use setup::backend_named;
mod stall;
mod surveys;
mod tape;
mod tile_labels;
mod tilesets;
mod touch;
mod warmup;
mod waves;

pub(crate) use eyes::Rig;
#[cfg(feature = "offscreen")]
#[cfg_attr(not(feature = "control"), allow(unused_imports))]
pub(crate) use tape::Replayed;
#[cfg(feature = "control")]
pub(crate) use touch::Phase as Finger;

use tuile_camera::CameraController;
use tuile_ui::NavWidget;
use tuile_wgpu::{ContentPump, GpuContext, OverlayRenderer, TileRenderer};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::WindowId;

/// Everything known before the window exists.
///
/// The session itself — the stream, the globe's handles — is not here: it
/// arrives through a [`crate::launch::Launch`], at once on a desktop and a few
/// seconds into the window's life on a phone.
pub struct ViewerConfig {
    pub controller: CameraController,
    /// An embedding application that owns each frame: asked for the camera
    /// before the frame is prepared, and given events before the controls.
    ///
    /// `None` is the viewer as it has always been — a person's gestures, the
    /// ease and the floor. See [`crate::frame_host`].
    pub frame_host: Option<Box<dyn crate::frame_host::FrameHost>>,
    pub title: String,
    /// The host's imagery layers, and which of them the session opens on.
    pub layers: &'static [crate::embed::ImageryChoice],
    pub layer: usize,
    /// Set by `--here`: ask for the current location at start, and place the
    /// view like this when it is known.
    pub here: Option<crate::location::Placement>,
    /// Steering from other programs, as it arrives: URLs still unread and
    /// untrusted (see [`crate::steer::parse_url`]), and a script's commands.
    pub requests: std::sync::mpsc::Receiver<crate::steer::Request>,
    /// Whether to leave the last view for the next session: see
    /// `App::remember_the_view`.
    pub remembers: bool,
    /// The scene's clock: the instant it is lit for — which sets where the
    /// sun and the Moon are, and so where the terminator falls — and how it
    /// runs. The present in real time by default.
    pub clock: tuile_atmosphere::ClockSettings,
    /// The air: its molecules, its aerosols, how it is drawn — today's by
    /// default, on a desktop as the `TUILE_AIR_*` tuning values say
    /// ([`tuile_atmosphere::tuning`]).
    pub air: tuile_atmosphere::AirTuning,
    /// The look's compensation where a scene changes it as the film goes
    /// ([`crate::scene::Air::compensation_ev`]).
    pub compensation_ev: Option<tuile_scene::Expr<f64>>,
    /// The scene played, when it moves ([`crate::scene::Played`]): each
    /// frame drawn at its own second of picture.
    pub played: Option<crate::scene::Played>,
    /// The level held in memory for the session, if any.
    pub pinned_level: Option<u32>,
    /// How hard the session may push the machine.
    pub(crate) profile: crate::profile::Profile,
    /// How a failed start-up is tried again; `None` where it is not.
    pub(crate) retries: Option<crate::launch::Retries>,
    /// The window the shell wants: a desktop's or a phone's own, or a
    /// browser page's canvas. The title and the visibility are the
    /// application's to set.
    pub(crate) window: winit::window::WindowAttributes,
    /// Whether the on-screen controls are drawn and take the pointer first.
    pub(crate) controls: bool,
    /// Whether those controls have their atmosphere checkbox.
    pub(crate) air_toggle: bool,
    /// Whether the small corner indicator is drawn while the view refines.
    pub(crate) refining_indicator: bool,
    /// The graphics backends to choose from; `None` is the platform's own
    /// choice. A page may force WebGL2, say, to test it.
    pub(crate) backends: Option<wgpu::Backends>,
    /// How the imagery is held on the GPU: the person's choice, off unless
    /// they asked (`--imagery-compression`, or the phone's settings page).
    pub(crate) imagery_compression: tuile_wgpu::ImageryCompression,
    /// How hard the GPU encoder searches each block when imagery is encoded
    /// on the GPU, 0 to [`tuile_wgpu::MAX_ENCODE_LEVEL`]
    /// (`--imagery-encode-level`, or the phone's settings page):
    /// [`tuile_wgpu::DEFAULT_ENCODE_LEVEL`] unless asked.
    pub(crate) imagery_encode_level: u32,
    /// Whether the ground is lit: the person's choice, off unless they
    /// asked (`--lighting`, a page's option, the phone's settings page, the
    /// menu's last choice) — see `crate::lighting`. A headless run is lit.
    pub(crate) lighting: crate::lighting::Lighting,
    /// The procedural sea: the person's choice, off unless they asked
    /// (`--sea`, a page's option, the phone's settings page, the
    /// menu's last choice) — see `crate::sea`. None in a headless run.
    pub(crate) sea: crate::sea::Sea,
    /// The camera's lens: the person's choice, the globe's own field unless
    /// they asked (`--lens`, `tuile://lens?focal=`, the phone's settings
    /// page, the Lens menu's last choice) — see `crate::lens`. Its focal
    /// length *is* the field of view (L-1), so it is applied to the
    /// controller and stored nowhere else.
    pub(crate) lens: crate::lens::Lens,
    /// Which of a catalogue's survey terrains — the national LiDAR models —
    /// were laid over the globe: the person's choice, none unless they
    /// asked (the Relief menu's last choice, the phone's settings page) — see
    /// `crate::survey_terrain`. The globe was composed with this already;
    /// the menu shows it, and switching it composes the globe again.
    pub(crate) survey_terrain: crate::survey_terrain::SurveyTerrain,
    /// How far a tile's ground mesh may depart from the grid its source
    /// samples: the person's choice (the Relief menu's last), else each tile
    /// at its own geometric error, measured — see `crate::ground_mesh`. The
    /// globe was built to this already; the menu marks it and sets it for
    /// the next session.
    pub(crate) ground_mesh: tuile_terrain::Simplification,
    /// Every relief the host offers — a world relief in place of the
    /// world's own, or a national LiDAR survey laid over it — each an item
    /// of the Relief menu, **one of them chosen at a time** and none unless
    /// `survey_terrain` names it. None where the host offers none, and then
    /// there is no Relief menu.
    pub(crate) surveys: Vec<crate::embed::SurveyChoice>,
    /// Where the session is recorded (`--record`): the camera and, frame by
    /// frame, what the picture was drawn under — see `tuile_tape::session`.
    /// `TUILE_RECORD` says the same where there is no command line.
    pub(crate) record: crate::recording::RecordSettings,
    /// The host's 3D Tiles tilesets on offer — each a switch in the menu,
    /// off unless it is among `tilesets_on`.
    pub(crate) tilesets: Vec<crate::embed::TilesetChoice>,
    /// Those on at the start: what the session was started with, else the
    /// last session's choice. The launch opens these.
    pub(crate) tilesets_on: Vec<i64>,
    /// How each tileset joins the scene, by asset: what a scene says
    /// (`crate::scene`); the default for the rest.
    pub(crate) tileset_fit: Vec<(i64, crate::scene::TilesetFit)>,
    /// What the tilesets state of the filter on a surface whose material
    /// carries its light (`--tileset-filter`, a page's `tilesetFilter`):
    /// each number the law's unless stated — the film's filter, the same
    /// numbers ([`tuile_atmosphere::baked`]).
    pub(crate) tileset_filter: tuile_atmosphere::baked::BakedFilter,
    /// How the imagery of a steep face is read (`--steep-faces`, a page's
    /// `steepFaces`): [`tuile_wgpu::SteepFaces`]'s own numbers unless stated.
    pub(crate) steep_faces: tuile_wgpu::SteepFaces,
    /// Whether a switch — a tileset, the imagery compression — is kept for
    /// the next session; not by a headless run, which must leave the
    /// person's choice alone.
    pub(crate) keeps_choices: bool,
    /// The application host's passes over the picture
    /// ([`crate::ViewerHost::extensions`]); a frame host's follow them.
    pub(crate) extensions: Vec<tuile_extension::Used>,
}

/// Where the on-screen controls live: the part of the frame not under a
/// notch, a rounded corner or the home indicator, and how many device pixels
/// one of the controls' units is.
///
/// On a desktop that is the whole frame at one pixel per unit — the controls
/// look exactly as they always did. On a phone it is the safe area, at the
/// display's scale, so the compass is a thumb's width and not a third of one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct UiFrame {
    /// The safe area's top-left corner, in device pixels.
    pub origin: (f64, f64),
    /// Device pixels per control unit.
    pub scale: f64,
    /// The safe area's size, in control units.
    pub size: (f64, f64),
}

impl UiFrame {
    /// From device pixels to the controls' units.
    pub(super) fn to(&self, px: (f64, f64)) -> (f64, f64) {
        (
            (px.0 - self.origin.0) / self.scale,
            (px.1 - self.origin.1) / self.scale,
        )
    }

    /// From the controls' units to device pixels.
    pub(super) fn from(&self, at: [f32; 2]) -> [f32; 2] {
        [
            (f64::from(at[0]) * self.scale + self.origin.0) as f32,
            (f64::from(at[1]) * self.scale + self.origin.1) as f32,
        ]
    }

    /// The safe area's centre, in device pixels.
    pub(super) fn centre(&self) -> (f64, f64) {
        (
            self.origin.0 + self.size.0 * self.scale * 0.5,
            self.origin.1 + self.size.1 * self.scale * 0.5,
        )
    }
}

struct Active {
    /// Where the frame goes: a window's surface, or a headless run's
    /// textures. See [`screen`].
    screen: screen::Screen,
    /// What the surface is configured with, and what the frame is drawn in.
    format: tuile_wgpu::SurfaceFormat,
    gpu: GpuContext,
    renderer: TileRenderer,
    overlay: OverlayRenderer,
    /// Over `overlay`: the budget panel's layer on top
    /// (`tuile_ui::Drawing::on_top`), after every text `overlay` draws.
    overlay_on_top: OverlayRenderer,
    /// A host's shapes in the world: `tuile_overlay::OverlayMesh`, through
    /// the frame's own camera. Nothing is drawn through it in a session with
    /// no host, and it costs three pipelines.
    world_overlay: tuile_wgpu::WorldOverlayRenderer,
    pump: ContentPump,
    /// The multisampled colour target and its depth buffer. The surface itself
    /// has one sample, so the scene is drawn here and *resolved* into it —
    /// which is what turns the staircase on the limb into a smooth edge.
    targets: tuile_wgpu::FrameTargets,
    /// The frame in **device** pixels: what the render targets are sized to and
    /// what the imagery resolution is chosen against.
    size: (u32, u32),
    /// Device pixels per point, as the display reports it — 2 on a Retina panel.
    ///
    /// Geometry and imagery are chosen for different units, and conflating them
    /// costs both ways. The mesh wants device pixels: that is what a triangle is
    /// actually rasterised into, and a coarse silhouette shows. Imagery wants
    /// *points*, because a map tile is drawn for them — its labels and its line
    /// weights are sized in the same units a stylesheet is. Asking for imagery at
    /// device density on a Retina display fetches one level deeper than the
    /// screen can show, which is four times the tiles for type at half the size
    /// it was drawn to be read at.
    scale: f64,
    /// The safe area, in device pixels: left, top, width, height. The whole
    /// frame on a desktop.
    safe: (f64, f64, f64, f64),
    /// Where a traced frame is copied before being read back.
    readback: tuile_wgpu::Readback,
    /// The hosts' passes over the picture, on this device.
    picture_passes: extensions::OnDevice,
    /// A whole-planet shell, five hundred metres below the ellipsoid, drawn
    /// before the tiles.
    ///
    /// The guarantee that ground is never bare, and it is a guarantee rather
    /// than a mitigation: whatever the traversal selects, whatever arrives
    /// late, whatever is evicted, this is already drawn behind it. Every
    /// attempt to promise the same thing upstream held only for the cases that
    /// had been thought of.
    shell: tuile_wgpu::PreparedTile,
}

/// The diagnostic views, in the order `D` cycles them.
///
/// Each one removes exactly one explanation for a black pixel, so pressing `D`
/// twice narrows four candidates to one. The order is deliberate: cheapest
/// question first.
///
/// | view | black here means |
/// |---|---|
/// | normal | one of four things, which is the problem |
/// | unlit | not the sun and not the air — they are switched off |
/// | coverage | never black: magenta = no imagery reached this pixel |
/// | geometry | nothing was drawn at all — a mesh is missing |
/// | levels | never black: each tile coloured by the imagery level it wears |
/// | lag | never black: each tile coloured by how far under the level it asked for it wears |
/// | cap | never black: each tile coloured by the levels its terrain's level denies its imagery |
/// | sea | the tile's sea texture as it is: grey = land, blue by depth, red = water the imagery gave no colour |
///
/// So: black in *normal* that turns to picture in *unlit* is a lighting or
/// atmosphere fault. Black that survives *unlit* and shows magenta in
/// *coverage* is missing imagery. Black that survives *unlit*, is green in
/// *coverage*, and is lit in *geometry* is imagery that is genuinely black —
/// look for the `BLACK IMAGERY` warning. Black that stays black in *geometry*
/// is no mesh at all, and belongs to traversal or upload, never to texturing.
///
/// The last three answer "why is this soft" rather than "why is this black".
/// *levels* gives each tile one hue a level round a wheel of eight — red at
/// 8 and 16, orange 9, yellow 10, green 11, cyan 12, blue 13, violet 14,
/// magenta 15 — so a coarse patch is read as a number: the step between two
/// tiles, or between the foreground and the far top of a tilted view. *lag*
/// sets each tile against the level it asked for this step: green at it,
/// yellow one under, orange two, red three or more, blue finer than asked.
/// Red is a tile wearing an ancestor's picture while its own loads; a lag
/// that stays once the loads land is the budget asking for less than the
/// eye needs. *cap* shows the other reason a tile is soft while green in
/// *lag*: imagery may climb only so many levels over its terrain, and far
/// ground is coarse terrain, so the screen asks a level the ceiling
/// refuses — green none, yellow one level denied, orange two, red three or
/// more. In all three, tiles are edged dark so they can be counted, and a
/// mesh drawn in another's place (held, standing in) is hatched. The log
/// line gives the same numbers: how many meshes wear each level, how many
/// wear less than they asked for, how many the terrain caps.
pub(crate) const DIAGNOSTICS: [(&str, &str); 9] = [
    ("normal", "the real picture"),
    ("unlit", "imagery only; sun and air off"),
    (
        "coverage",
        "magenta = no imagery here, green = one layer, blue = several",
    ),
    ("geometry", "flat lit surface; black = no mesh drawn"),
    (
        "levels",
        "imagery level worn: red 8/16, orange 9, yellow 10, green 11, cyan 12, blue 13, violet 14, magenta 15",
    ),
    (
        "lag",
        "imagery against the level asked: green at it, yellow 1 under, orange 2, red 3+, blue finer",
    ),
    (
        "cap",
        "levels the terrain's level denies the imagery: green none, yellow 1, orange 2, red 3+",
    ),
    (
        "sea",
        "the sea texture: grey = land, cyan shallow to blue deep, red = water without a colour",
    ),
    (
        "shadows",
        "the sun's map read: white lit, black shaded, red outside the map, blue no map; faces turned from the sun tinted",
    ),
];

pub struct App {
    controller: CameraController,
    layer_budget: crate::shell::Budget,
    title: String,
    /// The physical atmosphere ([`ViewerConfig::clock`], [`ViewerConfig::air`]):
    /// its clock running from the wall's — the instant each frame is lit
    /// for — its lights, its air and its look.
    atmosphere: tuile_wgpu::Atmosphere,
    /// The exposure a scene opens its shot by.
    compensation: compensation::Compensation,
    /// The scene being played, if one is ([`scene_play`]).
    scene_play: Option<scene_play::ScenePlay>,
    /// The sea a host states ([`crate::HostFrame::sea`]).
    sea: Option<tuile_sea::SeaField>,
    /// The sea the viewer states itself, while the person has it on and no
    /// host states one (`crate::sea`).
    own_sea: Option<crate::sea::OwnSea>,
    /// What the ground last drawn says of water.
    water: crate::sea::Water,
    /// The last frame's picture is out of date for one reason: a sea moves.
    waves_only: bool,
    /// The colours a host lays over the ground
    /// ([`crate::HostFrame::paint`]), and why they are not, when they are
    /// refused: said once, when it changes.
    paint: Option<tuile_wgpu::GroundPaint>,
    paint_refused: Option<String>,
    /// The shadows a host asks for ([`crate::HostFrame::shadows`]).
    shadows: Option<tuile_wgpu::Shadows>,
    /// Why the host's shadows were last not drawn, while they are not: no
    /// unit for the sun's map on this device, memory short, nothing granted
    /// by the budget. Logged when it changes.
    shadows_refused: Option<&'static str>,
    /// The sun's map the last frame was drawn with, for the status line:
    /// a texel on the ground, the reach, the sun's height over the eye's
    /// horizon, in metres, metres and degrees — `None` without shadows.
    sun_map: Option<(f32, f32, f32)>,
    /// The rate the clock ran at before it was paused: what `P` runs it at
    /// again.
    resume_rate: f64,
    /// The sunset or the sunrise the clock was started from, by the flags or
    /// a link, until `T` brings it back to the present: what a link to the
    /// view counts its time from.
    clock_event: Option<tuile_atmosphere::Event>,
    /// This frame's instant, Unix seconds UTC, and its sun.
    instant: f64,
    sun: tuile_atmosphere::Sun,
    /// The air ([`ViewerConfig::air`]): its closed-form haze where the
    /// physical atmosphere is off, and the physical atmosphere's make-up and
    /// look.
    air: tuile_atmosphere::AerialAir,
    /// Everything that only exists once there is a window. `None` until
    /// `resumed`, and that is the only reason this is an `Option`.
    active: Option<Active>,
    /// The session, once it is up: its stream and the globe's handles.
    session: Option<crate::shell::Started>,
    /// A watcher of every frame's budget record, handed to the pump when
    /// it is made ([`App::watch_frames`]); none unless a headless run asks.
    frame_watch: Option<Box<dyn tuile_core::budget::BudgetObserver + Send>>,
    /// The host's 3D Tiles drawn over the globe: sources of the session's
    /// scene, each leaving it when dropped — see [`crate::surface`].
    surfaces: Vec<crate::surface::Surface>,
    /// The `copyright` of each tile of theirs drawn in the last frame: what
    /// their credits line gathers.
    surfaces_drawn: Vec<std::sync::Arc<str>>,
    /// The bar their credits are shown in, below the picture.
    credits: credits::Credits,
    /// Which of them are switched on: see `tilesets`.
    tilesets: tilesets::Tilesets,
    /// The host's survey terrains and which are switched on: see `surveys`.
    surveys: surveys::Surveys,
    /// How far a tile's ground mesh may depart from the grid its source
    /// samples (`crate::ground_mesh`). What the session was composed with;
    /// a change is kept and takes hold with the next globe.
    ground_mesh: tuile_terrain::Simplification,
    /// The globe being composed again around a switch of the surveys, while
    /// the one on screen keeps drawing; `None` when none is. See `surveys`.
    #[cfg(not(target_arch = "wasm32"))]
    recomposing: Option<surveys::Recomposing>,
    /// See [`ViewerConfig::tileset_filter`].
    tileset_filter: tuile_atmosphere::baked::BakedFilter,
    /// See [`ViewerConfig::steep_faces`].
    steep_faces: tuile_wgpu::SteepFaces,
    /// The session on its way up; `None` once it has arrived or failed.
    launch: Option<crate::launch::Launch>,
    /// Why the session could not start, once that is known.
    failed: Option<String>,
    /// What the person is to be told, once there is a window to tell them.
    messages: messages::Messages,
    /// Trying a failed start-up again, on a phone.
    retries: Option<crate::launch::Retries>,
    /// When the start-up now under way began.
    launching_since: Option<web_time::Instant>,
    profile: crate::profile::Profile,
    /// The window the shell asked for; see [`ViewerConfig::window`].
    window_attributes: winit::window::WindowAttributes,
    /// The GPU on its way up, where bringing it up cannot block: see `setup`.
    gpu_on_its_way: Option<setup::GpuOnItsWay>,
    /// See [`ViewerConfig::backends`].
    backends: Option<wgpu::Backends>,
    /// See [`ViewerConfig::imagery_compression`]: the choice in force,
    /// switched under the session by [`compression`].
    imagery_compression: tuile_wgpu::ImageryCompression,
    /// What the frame's local tone holds, as last reserved off the
    /// budget's pool: sent again when the surface's size changes it.
    frame_reserved: u64,
    /// See [`ViewerConfig::keeps_choices`].
    keeps_choices: bool,
    /// The hosts' passes over the picture, held to the contract: drawn on
    /// every device the session gets (`setup`).
    extensions: tuile_extension::Registry,
    /// A phone's settings page, as it read when the viewer last left it.
    page: settings_page::Page,
    /// See [`ViewerConfig::imagery_encode_level`].
    imagery_encode_level: u32,
    /// The loader's imagery plan, once a session is up: told the device's.
    imagery_plan: Option<tuile_planetary::ImageryPlanHandle>,
    lifecycle: lifecycle::Lifecycle,
    loading: loading::Loading,
    demand: demand::Demand,
    /// The picture on screen, which a turn with nothing new does not draw
    /// again (`demand::Repaint`).
    repaint: demand::Repaint,
    /// The views last sent to the server (`demand::ViewSends`).
    view_sends: demand::ViewSends,
    /// How long a selection takes, and the view it lands in.
    landing: landing::Landing,
    /// That view, this frame: chosen for beside the present one.
    lands_in: Option<tuile_camera::GlobeCamera>,
    /// What the 2-D overlays were last made of, as uploaded: see
    /// `upload_the_control`.
    overlays_made_of: Option<u64>,
    /// Moves each time the host's shapes in the world are set or rebased.
    shapes_revision: u64,
    /// The ground as drawn, on the CPU, that the host's grounded shapes are
    /// placed on (`ContentPump::drawn_surface`), and the pump's revision it
    /// was read at: read again only when what is drawn may have changed,
    /// and only while a grounded shape is set.
    ground: (tuile_core::surface::Surface, Option<u64>),
    /// Whether the last frame presented a picture: when it did not, nothing
    /// waited for the display, and the next busy turn waits a refresh.
    presented_last: bool,
    touches: touch::Touches,
    /// A scripted hand, when `TUILE_TOUCH_SCRIPT` names one.
    script: Option<script::TouchScript>,
    /// `TUILE_STEER_SCRIPT`: steering URLs on a timeline.
    steer_script: Option<script::SteerScript>,
    /// The last frame's resolution, which the next frame's indicator reads.
    resolution: Option<tuile_wgpu::Resolution>,
    /// Tiles uploaded on the last frame.
    uploaded: usize,
    /// The display's refresh, frames a second: what a frame's upload
    /// deadline is made of (I18). The monitor's when the window knows it.
    pub(crate) refresh_hz: u32,
    /// The device's temperature and power saving, and when they were read.
    thermal: crate::profile::Thermal,
    low_power: bool,
    device_read: Option<web_time::Instant>,
    /// The memory signals acted on, and when the count was last read: in the
    /// background too, where the system's trims matter most.
    pressure: lifecycle::PressureWatch,
    pressure_read: Option<web_time::Instant>,
    /// When the last memory signal was handed to the budget: see
    /// `calm_down`.
    squeezed_at: Option<web_time::Instant>,

    // The rest is grouped by the module that owns it, so that a field and the
    // code that reads it are never in different files. Each of these is defined
    // beside its behaviour rather than here.
    pointer: input::Pointer,
    views: input::Views,
    /// The diagnostic override of the budget's specification in force
    /// (`steer::BudgetAsk`; none: the context's).
    budget_ask: crate::steer::BudgetAsk,
    /// The budget windows (`budget_window`): the board's and the reservoir's,
    /// each with its own window while it is open (`budget_screen`).
    panels: [budget_screen::Panel; 2],
    /// The levels written on each tile on screen (`tile_labels`).
    tile_labels: tile_labels::TileLabels,
    recording: tape::Recording,
    /// Snapshots: the frame drawn, saved with the view in its EXIF.
    shutter: shutter::Shutter,
    /// The fallback rule last given by hand (`Command::Fallback`), for a
    /// snapshot's notes: `None` when none was.
    fallback: Option<Option<(u32, u32)>>,
    warmup: warmup::Warmup,
    pacing: pacing::Pacing,
    watch: pacing::Watch,

    /// The on-screen navigation control. It sees pointer events first and, when
    /// it takes one, the globe must not also act on it.
    nav: NavWidget,
    /// Whether it is drawn at all: a page embedding the globe may bring its
    /// own.
    controls: bool,
    /// Whether the credits bar is drawn into the frame. A host that writes
    /// the credits itself beside the picture (`credits_text`) takes it out,
    /// and the picture keeps the whole frame.
    credits_bar: bool,
    /// Whether the small corner indicator is drawn while the view refines: a
    /// page that says what is loading in its own words leaves it out.
    refining_indicator: bool,
    /// The request for the current location, from the key press or `--here`
    /// to the frame the system's answer arrives on.
    locator: crate::location::Locator,
    /// Whether the view is where it is because the location service put it
    /// there — in which case it is not reported to other programs.
    located: bool,
    /// The imagery: the host's layers, which one is draped, and a change of
    /// layer on its way — see `imagery.rs`.
    imagery: imagery::Imagery,
    /// Steering waiting to be carried out.
    requests: std::sync::mpsc::Receiver<crate::steer::Request>,
    /// A glide under way, which any gesture ends.
    flight: Option<flight::Flight>,
    /// Where the camera will be: the views ahead sent each frame.
    predicting: predicting::Predicting,
    /// An embedding application that owns the frame: it is asked for the
    /// camera before each one, and sees events before the controls do.
    ///
    /// Boxed rather than a type parameter so the shells, the control API and
    /// the tests all keep one `App`: a host is an option a session has or has
    /// not, not a different application.
    frame_host: Option<Box<dyn crate::frame_host::FrameHost>>,
    /// Poses the host asked to be traversed without drawing, from the last
    /// frame it spoke. Replaced wholesale each time it does.
    preload: Vec<crate::frame_host::PreloadView>,
    /// The shapes the host added to the scene, by layer. **Kept** between
    /// frames: a layer is drawn until it is set again or cleared.
    overlays: crate::frame_host::OverlayLayers,
    /// The shape the picture is held to, letterboxed, when the host asked for
    /// one: see `HostCamera::set_aspect`.
    fixed_aspect: Option<f64>,
    /// Tiles drawn in the last frame, and whether all were the ones selected.
    drawn: (usize, bool),
    /// The last thing said to the person, and when.
    notice: Option<(String, web_time::Instant)>,
    /// What the title bar shows, and when it was last looked at.
    title_shown: String,
    title_at: web_time::Instant,
    /// Why the session is ending, once something has decided that it is.
    pub(crate) ended_by: Option<&'static str>,
    /// Whether the view is written down at the end for the next start.
    remembers: bool,
    /// The window is hidden — another window covers it, the display slept, the
    /// app was minimized. Rendering while occluded leaks GPU memory on Apple
    /// platforms.
    occluded: bool,
    /// The menu-bar readout, if the platform gave us one.
    statusbar: Option<readout::StatusBar>,
    /// The application's menu bar, where the platform has one.
    menu: Option<crate::menu::Installed>,
    /// Running totals, reported once per second and again on the way out.
    stats: crate::session::Stats,
    /// The eyes a frame is drawn for: one, unless a headless run asks for a
    /// headset's pair. See [`eyes`].
    rig: Rig,
    /// How a message for the person is shown: an alert, or — for a headless
    /// run, which has nobody to dismiss one — a line in the log.
    speaker: fn(&str, &str) -> bool,
    /// Frames that reached the screen, which a headless run counts its
    /// frames by.
    #[cfg(feature = "offscreen")]
    presented: u64,
    /// Where the last frame's CPU time went.
    render_split: RenderSplit,
}

/// What a turn of the loop leaves the loop to do.
pub(crate) enum Turn {
    /// The session is over: leave the loop.
    End,
    /// Wait as this says, for the next turn.
    Flow(ControlFlow),
}

impl App {
    /// `launch` brings the session: already arrived on a desktop, on its way
    /// on a phone.
    pub(crate) fn new(mut config: ViewerConfig, launch: crate::launch::Launch) -> Self {
        // The queue is taken out of the configuration: there is one reader.
        let requests = std::mem::replace(&mut config.requests, std::sync::mpsc::channel().1);
        // Asked for here, on the main thread and before the loop turns, so the
        // system's question — if it has one — is up while the globe warms.
        let mut locator = crate::location::Locator::platform();
        if let Some(placement) = config.here {
            locator.request(web_time::Instant::now(), placement);
        }
        let now = web_time::Instant::now();
        let wall = wall_seconds();
        let opened = crate::recording::open_tapes(&config.record);
        // A sunset or a sunrise is the next one over where the view opens.
        let atmosphere = tuile_wgpu::Atmosphere::new(
            tuile_wgpu::AtmosphereConfig::tuned(&config.air, config.clock),
            wall,
            config.controller.camera.position,
        );
        let extensions = extensions::registered(
            std::mem::take(&mut config.extensions),
            config.frame_host.as_deref(),
        );
        let mut app = Self {
            imagery: imagery::Imagery::new(config.layers, config.layer),
            locator,
            located: false,
            requests,
            flight: None,
            predicting: predicting::Predicting::default(),
            frame_host: config.frame_host.take(),
            preload: Vec::new(),
            overlays: crate::frame_host::OverlayLayers::default(),
            fixed_aspect: None,
            drawn: (0, false),
            notice: None,
            title_shown: String::new(),
            title_at: now,
            ended_by: None,
            remembers: config.remembers,
            controller: {
                // The lens the session opens at: a focal length is a field
                // of view (L-1), so wearing it is one assignment on the
                // camera and nothing else has to be told. The mapping is the
                // exception and goes to `views` below (L-8).
                let mut controller = config.controller.clone();
                controller.set_fovy(config.lens.fovy());
                controller
            },
            layer_budget: Default::default(),
            title: config.title.clone(),
            resume_rate: if config.clock.rate != 0.0 {
                config.clock.rate
            } else {
                1.0
            },
            clock_event: config.clock.start.event(),
            instant: atmosphere.instant(wall),
            sun: tuile_atmosphere::Sun::at_unix_seconds(atmosphere.instant(wall)),
            atmosphere,
            compensation: compensation::Compensation::of(config.compensation_ev),
            scene_play: scene_play::ScenePlay::of(config.played),
            sea: None,
            own_sea: None,
            water: crate::sea::Water::default(),
            waves_only: false,
            paint: None,
            paint_refused: None,
            shadows: None,
            shadows_refused: None,
            sun_map: None,
            air: config.air.viewer,
            active: None,
            session: None,
            frame_watch: None,
            surfaces: Vec::new(),
            surfaces_drawn: Vec::new(),
            credits: credits::Credits::default(),
            tilesets: tilesets::Tilesets::new(
                &config.tilesets,
                &config.tilesets_on,
                &config.tileset_fit,
                config.keeps_choices,
            ),
            surveys: surveys::Surveys::new(
                &config.surveys,
                &config.survey_terrain,
                config.keeps_choices,
            ),
            ground_mesh: config.ground_mesh,
            #[cfg(not(target_arch = "wasm32"))]
            recomposing: None,
            tileset_filter: config.tileset_filter,
            steep_faces: config.steep_faces,
            launch: Some(launch),
            failed: None,
            messages: messages::Messages::default(),
            retries: None,
            launching_since: Some(now),
            lifecycle: lifecycle::Lifecycle::new(&config.profile),
            loading: loading::Loading::new(now),
            demand: demand::Demand::default(),
            repaint: demand::Repaint::default(),
            view_sends: demand::ViewSends::default(),
            landing: landing::Landing::default(),
            lands_in: None,
            overlays_made_of: None,
            shapes_revision: 0,
            ground: (tuile_core::surface::Surface::default(), None),
            presented_last: false,
            touches: touch::Touches::default(),
            script: script::TouchScript::from_environment(),
            steer_script: script::SteerScript::from_environment(),
            resolution: None,
            uploaded: 0,
            thermal: crate::profile::Thermal::Nominal,
            low_power: false,
            device_read: None,
            pressure: lifecycle::PressureWatch::default(),
            squeezed_at: None,
            refresh_hz: 60,
            pressure_read: None,
            pointer: input::Pointer::default(),
            views: input::Views {
                lighting: config.lighting,
                sea: config.sea,
                // The mapping the session opens at, beside the focal length
                // the controller was given above: the one part of a lens
                // that is not the field of view (L-8), read from the same
                // `--lens`, link, settings page or kept choice.
                projection: config.lens.projection,
                ..input::Views::default()
            },
            budget_ask: crate::steer::BudgetAsk::default(),
            panels: budget_screen::Panel::pair(),
            tile_labels: tile_labels::TileLabels::default(),
            shutter: shutter::Shutter::new(snapshot_settings()),
            fallback: None,
            recording: tape::Recording {
                playback: opened.playback,
                tape: opened.flown,
                session: opened.written,
                trace: crate::recording::open_trace(),
                finished: false,
                inputs: Vec::new(),
                wall,
                replay: None,
                settings: config.record.clone(),
                pictures: None,
                began: None,
                pose: None,
            },
            warmup: warmup::Warmup {
                // Only a desktop holds its window shut; a phone opens at once
                // with the loading indicator over the globe.
                holding: config.profile.hold_window_until_warm,
                pinned_level: config.pinned_level,
                since: now,
                last_report: now,
            },
            pacing: pacing::Pacing {
                last_frame: now,
                last_step: None,
                last_seconds: 0.0,
                frames_at_last_log: 0,
                last_heading: None,
                last_camera: None,
                last_sea: None,
            },
            watch: pacing::Watch {
                ground: pacing::GroundWatch::default(),
                last_traversals: 0,
                last_altitude: None,
                silent_passes: 0,
                last_log: now,
            },
            nav: NavWidget::new().with_air_toggle(config.air_toggle),
            controls: config.controls,
            credits_bar: true,
            refining_indicator: config.refining_indicator,
            occluded: false,
            // Built with the window rather than here: a status item wants the
            // main thread and an event loop already running.
            statusbar: None,
            menu: None,
            stats: crate::session::Stats {
                started: Some(now),
                ..crate::session::Stats::default()
            },
            profile: config.profile,
            window_attributes: config.window,
            gpu_on_its_way: None,
            backends: config.backends,
            imagery_compression: config.imagery_compression,
            frame_reserved: 0,
            keeps_choices: config.keeps_choices,
            extensions,
            page: settings_page::Page::read(),
            imagery_encode_level: config.imagery_encode_level,
            imagery_plan: None,
            rig: Rig::MONO,
            speaker: crate::desktop::try_alert,
            #[cfg(feature = "offscreen")]
            presented: 0,
            render_split: RenderSplit::default(),
        };
        app.retries = config.retries;
        app.start_the_pictures();
        // A desktop's launch has already arrived: adopt it before the first
        // turn of the loop, as the session always did.
        app.take_the_session();
        app
    }

    /// Takes the session if it has arrived since the last turn of the loop,
    /// or the reason it never will. Never waits.
    fn take_the_session(&mut self) {
        let now = web_time::Instant::now();
        // A start-up that failed, due again: on a phone, and only in front.
        if self.launch.is_none()
            && self.session.is_none()
            && self.lifecycle.phase() == lifecycle::Phase::Active
        {
            if let Some(launch) = self.retries.as_mut().and_then(|r| r.due(now)) {
                tracing::info!("trying to start the session again");
                self.launch = Some(launch);
                self.launching_since = Some(now);
            }
        }
        let Some(outcome) = self.launch.as_mut().and_then(crate::launch::Launch::poll) else {
            return;
        };
        self.launch = None;
        self.launching_since = None;
        match outcome {
            Ok(started) => {
                if let Some(retries) = self.retries.as_mut() {
                    retries.succeeded();
                }
                self.failed = None;
                self.adopt(started);
            }
            Err(why) => {
                crate::journal::note(&format!("session failed: {why}"));
                tracing::error!("the session could not start: {why}");
                let first = match self.retries.as_mut() {
                    Some(retries) => {
                        let wait = retries.failed(now);
                        tracing::info!(seconds = wait.as_secs(), "trying again later");
                        retries.failures() == 1
                    }
                    None => true,
                };
                // Said once, in a window: see `messages`. After that the
                // caption says it is still trying.
                if first {
                    self.messages
                        .say(format!("{} cannot start yet", self.title), why.clone());
                }
                self.failed = Some(why);
            }
        }
    }

    /// What the caption says while the session is not up and is being tried
    /// again: the explicit "offline, retrying" state.
    fn waiting_note(&self, now: web_time::Instant) -> Option<String> {
        // Up, with an origin out of reach: what is stored is drawn, and the
        // rest follows when it answers again.
        if self.failed.is_none() {
            let m = tuile_core::metrics::metrics();
            let offline = m.terrain_offline.get() + m.imagery_offline.get() > 0;
            return offline.then(|| "offline — showing what is stored".to_owned());
        }
        let retries = self.retries.as_ref()?;
        Some(match retries.next() {
            Some(next) => format!(
                "cannot start — trying again in {} s",
                next.saturating_duration_since(now).as_secs() + 1
            ),
            None => "cannot start — trying again".to_owned(),
        })
    }

    /// Takes over a session that has come up: its stream, the relief the
    /// camera stands on, how many layers a drape may carry, and the budget's
    /// meter the pump records its frames into.
    fn adopt(&mut self, mut started: crate::shell::Started) {
        self.controller = self.controller.clone().with_ground(started.heights.clone());
        let (surfaces, failures) = started.take_surfaces();
        if let Some(active) = self.active.as_mut() {
            for surface in &surfaces {
                active.pump.hide_source(surface.tag, false);
            }
        }
        self.surfaces = surfaces;
        self.note_the_tilesets_up(&failures);
        if !failures.is_empty() {
            self.messages.say(
                format!("{}: a 3D Tiles tileset is not shown", self.title),
                failures
                    .iter()
                    .map(|(_, why)| why.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        if let (Some(active), Some(meter)) = (self.active.as_mut(), started.meter()) {
            active.pump.observe(meter);
        }
        self.layer_budget = started.layer_budget.clone();
        self.imagery_plan = started.imagery_plan().cloned();
        self.fit_the_layer_budget();
        // Away already: the loads wait until the application is back.
        if self.lifecycle.phase() != lifecycle::Phase::Active {
            started.gate.shut();
        }
        if self.session.is_none() && !self.profile.hold_window_until_warm {
            tracing::info!(
                seconds = self
                    .stats
                    .started
                    .map_or(0.0, |t| t.elapsed().as_secs_f32()),
                "session up; the window was drawing all along"
            );
        }
        self.session = Some(started);
        self.declare_the_fallbacks(self.imagery.layer);
        self.demand.poke();
    }

    /// Tells the loader how many imagery layers the device binds, once both
    /// exist.
    ///
    /// The imagery plan too: the device's, which is the person's choice where
    /// the device was created for it and RGBA8 where it could not be.
    fn fit_the_layer_budget(&mut self) {
        let Some(active) = self.active.as_ref() else {
            return;
        };
        self.layer_budget.set_from_device_capped(
            active
                .gpu
                .device
                .limits()
                .max_sampled_textures_per_shader_stage,
            self.profile.imagery_slot_ceiling,
        );
        if let Some(plan) = &self.imagery_plan {
            plan.set(active.gpu.imagery_plan());
        }
    }

    /// Closes the session down: the stream, the store, the server. A phone, on
    /// its way out, is given seconds for all of it.
    pub fn shut_down(&mut self) {
        // The tilesets leave the scene first.
        self.surfaces.clear();
        let Some(session) = self.session.take() else {
            return;
        };
        let desktop = self.profile.hold_window_until_warm;
        let patience = std::time::Duration::from_secs(if desktop { 60 } else { 3 });
        session.close(patience, desktop);
    }

    /// What the 3D Tiles over the globe credit — the tiles drawn, then the
    /// host's own — or `None` with none in the session.
    fn surface_credits(&self) -> Option<String> {
        if self.surfaces.is_empty() {
            return None;
        }
        let credits: Vec<tuile_planetary::Credit> = self
            .surfaces
            .iter()
            .flat_map(|surface| surface.credits.iter().cloned())
            .collect();
        Some(crate::surface::credit_line(&credits, &self.surfaces_drawn))
    }

    /// A one-line summary of the session, for the exit log.
    pub fn report(&self) -> String {
        self.stats.to_string()
    }

    /// Moves the view if the location that was asked for has arrived, and
    /// says how the request ended either way.
    fn take_the_location(&mut self) {
        let now = web_time::Instant::now();
        if let Some(outcome) = self.locator.tick(now, &mut self.controller) {
            self.located |= matches!(outcome, crate::location::Outcome::Centred { .. });
            self.say(&outcome.to_string());
        }
    }

    /// Leaves the view this session ends on for the next one to open on.
    ///
    /// Only for a session that opens where the last one ended — a desktop's
    /// started from an icon, a page's unless it says where to open: from a
    /// terminal, the view a command opens on is what the command says and
    /// nothing else. And never a view centred on the current location — that
    /// one is not written anywhere, and the one from before is forgotten so
    /// that the next start does not pretend to return to it.
    fn remember_the_view(&self) {
        if !self.remembers {
            return;
        }
        let link = (!self.located)
            .then(|| crate::steer::link(&crate::steer::view_of(self.controller.target())));
        crate::shell::keep_the_view(link.as_deref());
    }

    /// Tells the person something they asked about, where they are looking.
    ///
    /// In the title bar, beside the position, because that is the one piece of
    /// text this window has and because the log may be going nowhere: a
    /// session started from an icon has no terminal to read. The message
    /// stays a few seconds, or until the next one replaces it.
    pub(super) fn say(&mut self, message: &str) {
        tracing::info!("{message}");
        let now = web_time::Instant::now();
        self.notice = Some((message.to_owned(), now));
        // Shown on the next turn of the loop, not a quarter of a second on.
        // A browser counts from the page's own start: in its first second
        // there is no second ago.
        self.title_at = now
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap_or(now);
        // And on the tape, when one is being written: what was said is part
        // of what the session was.
        self.note_on_the_tape(message);
    }

    /// Ends the session: says why, closes the tape, leaves the view for the
    /// next start, and closes the session where the loop will not return to
    /// do it — a phone's and a page's.
    ///
    /// Run as the loop unwinds, and by a page destroying its viewer, whose
    /// loop goes on for the next one. Written here and not after the loop
    /// returns: quitting from the application menu ends the process inside
    /// the loop, and what follows `run_app` never runs.
    pub(crate) fn end(&mut self) {
        crate::journal::note(&format!(
            "session ended: {}",
            self.ended_by.unwrap_or("the application was asked to quit")
        ));
        self.close_the_tape();
        self.remember_the_view();
        if !self.profile.hold_window_until_warm {
            self.shut_down();
        }
    }

    /// The view has gone off screen, or come back: a covered window, a phone
    /// in the background, a hidden tab.
    pub(crate) fn hidden(&mut self, hidden: bool) {
        // Possibly the last moment the application runs: a tab that is
        // closed is hidden first, and a phone ends what it put away.
        if hidden {
            self.remember_the_view();
        }
        // Rendering while covered leaks GPU memory on Apple platforms (see
        // `render`), and a covered surface does not block on vsync, so the
        // loop would free-run and leak all the faster. Where the platform asks
        // more of an application away — holding loads, trimming — the
        // lifecycle says what that takes.
        if self.profile.pause_loads_when_hidden {
            let steps = if hidden {
                self.lifecycle.background()
            } else {
                self.lifecycle.foreground()
            };
            self.carry_out(steps);
        } else {
            self.occluded = hidden;
            // Uncovered: what the compositor kept of the window is not
            // trusted — the next frame is drawn whatever it shows.
            if !hidden {
                self.repaint.forget();
            }
            if let Some(active) = self.active.as_ref() {
                active.screen.request_redraw();
            }
        }
    }

    /// Asks for a frame now, whatever the pacing was waiting for.
    pub(crate) fn draw_soon(&mut self) {
        self.demand.poke();
        self.repaint.forget();
        if let Some(active) = self.active.as_ref() {
            active.screen.request_redraw();
        }
    }

    /// The eyes this frame is drawn for, each a camera of its own: the
    /// camera itself, for a window.
    fn eyes(&self) -> Vec<tuile_camera::GlobeCamera> {
        self.rig.cameras(&self.controller.camera)
    }

    /// The scale a view's need is counted in: the display's, over the detail
    /// asked for (`Command::Detail`) — a finer ground is one whose pixels
    /// count for more.
    pub(super) fn need_scale(&self) -> f64 {
        input::need_scale(
            self.active.as_ref().map_or(1.0, |a| a.scale),
            self.views.detail,
        )
    }

    /// Each eye's view, for the traversal: what it is asked to select for.
    fn eye_views(&self) -> Vec<tuile_core::traversal::ViewState> {
        let (width, height) = self.viewport();
        let viewport = glam::DVec2::new(width, height);
        // The display's density: the need is counted in logical pixels
        // (D-L1), so a window moved between displays asks for nothing new.
        let scale = self.need_scale();
        // Through the lens the person is wearing (L-8): the mapping decides
        // whether the field is a frustum or a cone, and with no mapping set
        // this is `view_state` bit for bit — every film, bake and scene goes
        // through the same call and none of them moves (L-4).
        // The mapping only: the focal length is already the camera's `fovy`
        // and every eye carries it (L-1), so a `Lens` assembled here needs
        // nothing but its projection.
        let optics = crate::lens::Lens {
            projection: self.views.projection,
            ..crate::lens::Lens::default()
        }
        .optics();
        let mut views: Vec<_> = self
            .eyes()
            .iter()
            .map(|eye| eye.view_state_through(viewport, optics).with_scale(scale))
            .collect();
        // The first eye as it is drawn: what casts into it is fitted to the
        // picture, not to the margin a page asks around it.
        let drawn_first = views.first().copied();
        // Wider than it is drawn, where a page asks: the picture is of a later
        // camera than the selection's, and what a fast move brings in from
        // the side is ground nobody chose.
        if self.views.margin > 0.0 {
            for eye in &mut views {
                *eye = eye.widened_by(self.views.margin);
            }
        }
        // With shadows drawn, the tiles that cast one into the first eye:
        // the relief between the sun and the ground seen, on screen or
        // not (`ViewState::casting`), so that the sun's map holds a ridge
        // above the frame as well as the ground under it. Priced as the
        // eye prices; drawn, off screen, and into the sun's map.
        if let (Ok(Some(_)), Some(first)) = (self.shadows_drawn(), drawn_first) {
            // Over the ground, as the sun's map is fitted (`frame.rs`).
            let height = self.controller.height_above_ground().max(1.0);
            views.push(first.casting(tuile_core::traversal::Casting {
                to_sun: self.sun.direction_ecef,
                reach: tuile_core::sun_map::casters_reach(height),
                sweep: Some(tuile_core::sun_map::casters_sweep(height)),
                priced_at: Some(tuile_core::sun_map::casters_priced_at(height)),
            }));
        }
        // The view the answer will be drawn in, while the camera moves: the
        // ground that comes in by then is chosen now (`landing`).
        views.extend(self.lands_in.map(|camera| {
            camera
                .view_state_through(viewport, optics)
                .with_scale(scale)
        }));
        // A host's preload views join the union: traversed, so their tiles
        // are asked for, and never drawn — nothing downstream reads past the
        // eyes. They are added after, so an empty list leaves the selection
        // exactly as it was and a session without a host is untouched.
        // A view ahead is not one of them: it is announced as one
        // (`predicting`), loaded behind the present view.
        let preload = self
            .preload
            .iter()
            .filter(|view| !matches!(view.priority, crate::frame_host::Priority::Ahead { .. }));
        views.extend(preload.map(|view| {
            // The height is the drawn frame's; only the shape differs, and a
            // view's need is counted in pixels.
            let size = glam::DVec2::new(height * view.aspect.max(1e-6), height);
            view.pose.view_state(size).with_scale(scale)
        }));
        views
    }

    /// The application is back in front: the lifecycle's way back.
    pub(crate) fn come_back(&mut self) {
        let steps = self.lifecycle.activate();
        self.carry_out(steps);
        self.follow_the_settings_page();
        // Back in front: a start-up that failed is tried at once — the
        // person may have just typed a token in the system's settings.
        if let Some(retries) = self.retries.as_mut() {
            retries.foreground(web_time::Instant::now());
        }
    }

    /// The application is about to leave the front — and on Android, its
    /// surface is being destroyed.
    pub(crate) fn step_away(&mut self) {
        self.page = settings_page::Page::read();
        let steps = if self.profile.suspend_takes_the_surface {
            self.lifecycle.surface_lost()
        } else {
            self.lifecycle.resign()
        };
        self.carry_out(steps);
    }

    /// The system says it is short of memory.
    pub(crate) fn short_of_memory(&mut self) {
        tracing::warn!("memory warning; the budget shrinks");
        crate::journal::note("memory warning");
        self.squeezed_at = Some(web_time::Instant::now());
        let steps = self.lifecycle.memory_warning();
        self.carry_out(steps);
    }

    /// The system says how short of memory it is, as Android grades it.
    #[cfg(feature = "control")]
    pub(crate) fn under_pressure(&mut self, pressure: crate::profile::Pressure) {
        self.squeezed_at = Some(web_time::Instant::now());
        let steps = self.lifecycle.memory_pressure(pressure);
        self.carry_out(steps);
    }

    /// One turn of the loop, short of drawing: what has arrived is taken,
    /// what is due is done, and a frame is asked for when one is due. What
    /// the loop should do next is the answer.
    ///
    /// The window's loop runs this from `about_to_wait`, and draws on the
    /// redraw it asks for; a headless run runs it on every step, and draws
    /// the same way.
    pub(crate) fn turn(&mut self) -> Turn {
        // Before anything that can return early: an answer about the current
        // location is taken on whatever turn of the loop it arrives, hidden
        // and warming included.
        self.take_the_session();
        self.take_the_tilesets();
        self.take_the_gpu();
        self.messages.offer(
            self.active.is_some() || self.ended_by.is_some(),
            self.speaker,
        );
        if self.ended_by.is_some() && self.profile.owns_its_window {
            return Turn::End;
        }
        self.take_the_location();
        self.take_the_commands();
        self.take_the_imagery();
        // The globe composed again around a switch of the surveys, shown on
        // the frame it covers the view (`surveys`).
        #[cfg(not(target_arch = "wasm32"))]
        self.take_the_globe();
        // The budget window's own window, on every turn: drawn whether the
        // view is or not — hidden, occluded or warming.
        for k in [budget_screen::BOARD, budget_screen::RESERVOIR] {
            self.place_the_budget_window(k, None);
        }
        // Also on the turns that draw nothing — hidden and warming, or
        // occluded — so a script always has a view to read.
        self.publish_the_view(None);
        // A flown tape ends the session. Without this a replay leaves a window
        // sitting on its last frame, and the run has to be closed by hand —
        // which is exactly what stops anyone from putting it in a script.
        if self.recording.finished {
            self.ended_by = Some("the replayed tape reached its end");
            tracing::info!("{}", self.report());
            self.close_the_tape();
            return Turn::End;
        }
        // Ctrl-C or `kill`: unwind rather than die, so the recording is closed.
        if crate::signals::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
            self.ended_by = Some("a signal asked it to stop (interrupt, terminate or hang-up)");
            tracing::info!("interrupted; closing the session");
            self.close_the_tape();
            return Turn::End;
        }
        // Hidden and warming: the window is not drawing, so nothing else is
        // draining the stream — and the uploads being waited for happen in the
        // pump. Driving it from here is what keeps the wait from being a
        // deadlock.
        if self.warmup.holding {
            self.pump_while_hidden();
            return Turn::Flow(ControlFlow::Poll);
        }
        self.play_the_steering(web_time::Instant::now());
        // Covered on a desktop: no frame, and no turn, until uncovered.
        if self.occluded {
            return Turn::Flow(ControlFlow::Wait);
        }
        // A turn when one is due, and a frame drawn in it only when the
        // picture changed: see `demand`. Every device alike.
        Turn::Flow(self.pace_the_frames())
    }

    /// The 3D view, in device pixels: the frame above the credits bar, from
    /// the frame's top-left — the whole frame when there is no bar. What the
    /// camera, the traversal, picking and the gestures all measure against.
    pub(super) fn viewport(&self) -> (f64, f64) {
        credits::view_of(self.frame_size(), self.credits.height())
    }

    /// The shadows this frame draws: the host's ([`crate::HostFrame::shadows`])
    /// at a strength above nothing — `Ok(None)` when it asks for none — or,
    /// when they cannot be drawn, why: the device's ground stage has no unit
    /// to spare for the sun's map (WebGL2, the WebGPU baseline), or the
    /// device is short of memory, when the budget sheds what the ground is
    /// whole without. Refused shadows are no hole: the ground is lit as
    /// without them.
    fn shadows_drawn(&self) -> Result<Option<tuile_wgpu::Shadows>, &'static str> {
        let Some(shadows) = self.shadows.filter(|shadows| shadows.strength > 0.0) else {
            return Ok(None);
        };
        if self
            .active
            .as_ref()
            .is_some_and(|active| !active.renderer.shadows_available())
        {
            return Err(
                "this device's ground stage has no texture unit to spare for the sun's map",
            );
        }
        if self.squeezed_at.is_some() {
            return Err("the device is short of memory");
        }
        Ok(Some(shadows))
    }

    /// The whole frame, in device pixels, credits bar included.
    fn frame_size(&self) -> (f64, f64) {
        self.active
            .as_ref()
            .map_or((1920.0, 1080.0), |a| (a.size.0 as f64, a.size.1 as f64))
    }

    /// Where the on-screen controls live this frame. See [`UiFrame`].
    fn ui_frame(&self) -> UiFrame {
        let (w, h) = self.viewport();
        let Some(active) = self.active.as_ref() else {
            return UiFrame {
                origin: (0.0, 0.0),
                scale: 1.0,
                size: (w, h),
            };
        };
        if self.profile.hold_window_until_warm {
            // A desktop: as it always was.
            return UiFrame {
                origin: (0.0, 0.0),
                scale: 1.0,
                size: (w, h),
            };
        }
        let (x, y, sw, sh) = active.safe;
        // The safe area above the credits bar, when there is one: the bar
        // already keeps its own line clear of the bottom inset.
        let sh = sh.min((h - y).max(0.0));
        let scale = active.scale.max(1.0);
        UiFrame {
            origin: (x, y),
            scale,
            size: (sw / scale, sh / scale),
        }
    }
}

impl ApplicationHandler for App {
    /// The first time, the window; after that — on a phone, every time the
    /// application comes back to the front — the lifecycle's way back.
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.active.is_some() {
            self.come_back();
            return;
        }
        self.start_window(event_loop);
    }

    /// A phone's application is about to leave the front — and on Android,
    /// its surface is being destroyed: everything drawn into it must be let
    /// go of before this returns.
    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.step_away();
    }

    /// The system is short of memory: the server lets go of what the view
    /// does not draw. Never what it draws, nor its ancestors.
    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        self.short_of_memory();
    }

    /// The view's window's events to the view; the budget window's to it
    /// (`budget_screen`); a window gone, to nobody.
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let view = self.active.as_ref().and_then(|a| a.screen.window_id());
        let panels = [0, 1].map(|k| {
            self.panels[k]
                .screen
                .as_ref()
                .and_then(budget_screen::PanelScreen::window_id)
        });
        match budget_screen::route(id, view, panels) {
            budget_screen::Route::View => self.on_window_event(event_loop, event),
            budget_screen::Route::Panel(k) => self.on_panel_event(k, &event),
            budget_screen::Route::Gone => {}
        }
    }

    /// Called once as the loop unwinds, however it was left — the close box,
    /// Escape, or a replay reaching the end of its tape.
    ///
    /// The recording is finished here rather than on `WindowEvent::Destroyed`,
    /// which is not delivered on every platform before the loop returns: the
    /// first session recorded left a zero-byte file, because a container
    /// without its footer is not a file anything will open.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.end();
    }

    /// Drives the animation: a redraw asked for when a turn is due (see
    /// `demand`), and the loop parked until the next one otherwise.
    /// Requesting from here rather than from the `RedrawRequested` handler is
    /// what lets an occluded window stop cleanly — the loop parks on `Wait`
    /// until the next event instead of spinning.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        match self.turn() {
            Turn::End => event_loop.exit(),
            Turn::Flow(flow) => {
                // The budget window's own window is opened here, where the
                // loop is: the turn has drawn it already when it is open.
                for k in [budget_screen::BOARD, budget_screen::RESERVOIR] {
                    if self.panels[k].window.wants_own_window() && self.panels[k].screen.is_none() {
                        self.place_the_budget_window(k, Some(event_loop));
                    }
                }
                event_loop.set_control_flow(flow);
            }
        }
    }
}

impl Drop for App {
    /// Last line of defence: a panic unwinding out of the event loop still has
    /// to leave a usable recording. Closing an already-closed tape is a no-op,
    /// so this costs nothing on the ordinary path.
    fn drop(&mut self) {
        self.close_the_tape();
    }
}

/// How far the eye may travel from the point a host's overlays were packed
/// against before they are packed again against the eye. An f32 offset of
/// this length is good to a few micrometres; a set left alone over a long
/// flight would otherwise be drawn from offsets of hundreds of kilometres.
const OVERLAY_REBASE_METRES: f64 = 256.0;

/// Whether an eye at `eye` is far enough from the packing `origin` for a
/// host's overlays to be packed again.
fn overlays_need_rebase(eye: glam::DVec3, origin: glam::DVec3) -> bool {
    eye.distance(origin) > OVERLAY_REBASE_METRES
}

/// The view a host's world overlays are drawn through: the camera's own, at
/// the picture's aspect, relative to `origin` — the point the overlays were
/// packed against, which is the eye only in the frame they were packed. A
/// view relative to the eye instead would carry a set left alone along with
/// the camera.
///
/// `clearance` is the height above the **ground**, as the tiles' own view
/// uniform is given it: the near plane comes from it, and a near plane of
/// its own would put an overlay and the ridge it stands against a pixel
/// apart at every edge. One projection, both.
///
/// The camera's axes go with it because the overlays' light goes with the
/// camera, as the film's does: `tuile_overlay::gpu::LIGHT_WGSL` is the same
/// text in both, so a shape's relief comes out the same way.
fn world_overlay_view(
    camera: tuile_camera::GlobeCamera,
    origin: glam::DVec3,
    aspect: f64,
    clearance: f64,
) -> tuile_wgpu::WorldOverlayView {
    let view_proj = glam::Mat4::from_cols_array(&camera.view_proj_with_clearance(
        origin,
        aspect as f32,
        clearance,
    ));
    // The axes the light is built on, orthonormalised from the pose: the
    // film takes the same three from its own frame.
    let fwd = camera.direction.as_vec3().normalize_or_zero();
    let right = fwd.cross(camera.up.as_vec3()).normalize_or_zero();
    // The eye from that origin, in f64 and then narrowed: what the light's
    // direction to the eye is measured from.
    tuile_wgpu::WorldOverlayView::new(view_proj, right, right.cross(fwd))
        .with_eye((camera.position - origin).as_vec3())
}

/// What `[snapshot]` of the configuration says: the settings a desktop or a
/// phone runs with. A page has none and takes the defaults.
fn snapshot_settings() -> crate::photo::SnapshotSettings {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::import::running().snapshot.unwrap_or_default()
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::photo::SnapshotSettings::default()
    }
}

/// The wall's present, Unix seconds UTC.
pub(crate) fn wall_seconds() -> f64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod world_overlay_tests {
    use super::*;
    use glam::DVec3;

    /// Where a world point lands on screen, through a view built against
    /// `origin`, with the point packed against that same origin.
    fn on_screen(view: &tuile_wgpu::WorldOverlayView, point: DVec3, origin: DVec3) -> (f32, f32) {
        let clip =
            glam::Mat4::from_cols_array(&view.view_proj) * (point - origin).as_vec3().extend(1.0);
        (clip.x / clip.w, clip.y / clip.w)
    }

    /// A set the host left alone while the eye moved stays where it was put
    /// in the world: drawn through the origin it was packed at, it lands
    /// where a set packed at the new eye would.
    #[test]
    fn a_set_left_alone_stays_put_while_the_eye_moves() {
        let earth = 6_378_137.0;
        let packed_at = DVec3::new(earth + 1_000.0, 0.0, 0.0);
        // The eye has since moved 150 m sideways, short of a rebase.
        let eye = packed_at + DVec3::new(0.0, 150.0, 0.0);
        assert!(!overlays_need_rebase(eye, packed_at));
        let camera =
            tuile_camera::GlobeCamera::look_at(eye, DVec3::new(earth, 150.0, 0.0), DVec3::Z, 0.8);
        let marker = DVec3::new(earth + 300.0, 40.0, 25.0);
        let kept = world_overlay_view(camera, packed_at, 1.0, 700.0);
        let fresh = world_overlay_view(camera, eye, 1.0, 700.0);
        let (a, b) = (
            on_screen(&kept, marker, packed_at),
            on_screen(&fresh, marker, eye),
        );
        assert!(
            (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4,
            "the marker moved with the eye: {a:?} against {b:?}"
        );
        // And the light is told where the eye is from the packing origin.
        assert_eq!(kept.eye[1], 150.0);
        assert_eq!(fresh.eye, [0.0; 4]);
    }

    #[test]
    fn a_set_is_packed_again_once_the_eye_is_far_from_its_origin() {
        let origin = DVec3::new(6_378_137.0, 0.0, 0.0);
        assert!(!overlays_need_rebase(origin, origin));
        assert!(overlays_need_rebase(
            origin + DVec3::new(0.0, OVERLAY_REBASE_METRES + 1.0, 0.0),
            origin
        ));
    }
}

/// Where one frame's time went on the render thread, from the top of the
/// frame to the end of its readback: each stage, then what is left over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderSplit {
    /// The layout of the credits and the camera's ease.
    pub ease: std::time::Duration,
    /// The frame's share of the stream's work.
    pub stream: std::time::Duration,
    /// The overlays, the control, the light and the decision to draw.
    pub scene: std::time::Duration,
    /// The view's upload.
    pub view: std::time::Duration,
    /// The pump bringing the tiles to the render origin and choosing what is
    /// drawn.
    pub resolve: std::time::Duration,
    /// Building the pass and submitting it.
    pub encode: std::time::Duration,
    /// The readback's copy and its polling.
    pub read: std::time::Duration,
    /// The whole frame, top to end.
    pub total: std::time::Duration,
}

impl RenderSplit {
    /// The time since `last`, which becomes now.
    pub(crate) fn lap(last: &mut web_time::Instant) -> std::time::Duration {
        let now = web_time::Instant::now();
        let spent = now.saturating_duration_since(*last);
        *last = now;
        spent
    }

    /// The part of the frame no stage above accounts for: the account of the
    /// draw's set-up, the frame's counters, the snapshots and what follows the
    /// readback.
    #[cfg(feature = "offscreen")]
    pub fn rest(&self) -> std::time::Duration {
        let parts = self.ease
            + self.stream
            + self.scene
            + self.view
            + self.resolve
            + self.encode
            + self.read;
        self.total.saturating_sub(parts)
    }
}
