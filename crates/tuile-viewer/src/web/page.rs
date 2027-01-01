// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The page side: a viewer on a canvas, and the handle the package's
//! JavaScript holds.
//!
//! A browser has one event loop per page, and winit runs it for good once it
//! is started. So the loop is started with the first viewer and kept: a
//! viewer destroyed is taken out of it, and the next one created is handed to
//! it ([`Pages`]). One viewer at a time; a second one created while the first
//! lives replaces it, and the first one's handle then does nothing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tuile_camera::CameraController;
use wasm_bindgen::prelude::*;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::platform::web::{EventLoopExtWebSys, WindowAttributesExtWebSys};
use winit::window::{Window, WindowId};

use super::options::{CaptionSide, Options, ProfileChoice};
use super::screen::Side;
use super::session::{self, Plan};
use crate::app::{App, ViewerConfig};
use crate::launch::Retries;
use crate::profile::Profile;
use crate::start::StartView;
use crate::steer::{Command, Goto, Request};

/// What the page's handle asks of the loop, for the viewer it names.
#[derive(Debug, Clone, Copy)]
enum Wake {
    /// A viewer is waiting to be taken in.
    Adopt,
    /// A request is queued, or the host wants a frame: now, rather than at
    /// the next wake-up.
    Poke(u64),
    /// The host says the view is off screen, or back.
    Hidden(u64, bool),
    /// End the viewer and let go of everything it holds.
    Destroy(u64),
}

thread_local! {
    /// The loop, once started: it is never started twice.
    static LOOP: RefCell<Option<EventLoopProxy<Wake>>> = const { RefCell::new(None) };
    /// A viewer created and not yet taken in by the loop.
    static WAITING: RefCell<Option<(u64, App)>> = const { RefCell::new(None) };
    /// The viewer of the moment: the only one whose handle still acts.
    static CURRENT: Cell<u64> = const { Cell::new(0) };
}

/// Wakes the loop for the viewer of the moment: something was queued for it
/// from outside a turn of the loop — a click on the menu, an answer from the
/// clipboard.
pub(super) fn poke() {
    let id = CURRENT.with(Cell::get);
    if let Some(proxy) = LOOP.with(|l| l.borrow().clone()) {
        let _ = proxy.send_event(Wake::Poke(id));
    }
}

/// The page's viewer, as the package holds it. The package wraps it in the
/// typed API it documents; this is the narrow, untyped seam underneath.
#[wasm_bindgen]
pub struct WebViewer {
    proxy: EventLoopProxy<Wake>,
    id: u64,
}

/// Creates a viewer on `canvas`.
///
/// `options` is the package's normalised options object; `make_worker`
/// returns a new worker running the package's worker script; `events` is
/// called as `events(kind, detail)`. No credential crosses here: the catalog
/// is a proxy that holds its own. Fails with a sentence when the options are wrong
/// or the page cannot run an event loop.
#[wasm_bindgen(js_name = startViewer)]
pub fn start_viewer(
    canvas: web_sys::HtmlCanvasElement,
    options: JsValue,
    make_worker: js_sys::Function,
    events: js_sys::Function,
) -> Result<WebViewer, JsError> {
    start_viewer_with(canvas, options, make_worker, events, None)
}

/// Creates a viewer on `canvas`, with a Rust application owning each frame.
///
/// Everything [`start_viewer`] does, and `host` is asked for the camera before
/// each frame and sees canvas events before the viewer's own controls — see
/// [`crate::frame_host`]. This is the door a simulator or a replay comes in
/// by; the package's JS API is unchanged and does not use it.
///
/// The host is **not** required to be `Send` or `Sync`: a page's host holds UI
/// signals that are neither, and the loop here is single-threaded anyway.
pub fn start_with_host(
    canvas: web_sys::HtmlCanvasElement,
    options: JsValue,
    make_worker: js_sys::Function,
    events: js_sys::Function,
    host: Box<dyn crate::frame_host::FrameHost>,
) -> Result<WebViewer, JsError> {
    start_viewer_with(canvas, options, make_worker, events, Some(host))
}

fn start_viewer_with(
    canvas: web_sys::HtmlCanvasElement,
    options: JsValue,
    make_worker: js_sys::Function,
    events: js_sys::Function,
    frame_host: Option<Box<dyn crate::frame_host::FrameHost>>,
) -> Result<WebViewer, JsError> {
    super::log::install();
    let options: Options = serde_wasm_bindgen::from_value(options)
        .map_err(|e| JsError::new(&format!("options: {e}")))?;
    let (_, layers) = options.sources.choices().map_err(|e| JsError::new(&e))?;
    // Per viewer, for the viewer's life and a little past it: a few strings.
    let layers: &'static [crate::embed::ImageryChoice] = Box::leak(layers.into_boxed_slice());
    // The scene the page opens on, under the page's own view, time and
    // lighting.
    let scene = options.scene().map_err(|e| JsError::new(&e))?;
    let asked = options
        .view
        .map(super::options::ViewSpec::view)
        .transpose()
        .map_err(|e| JsError::new(&e))?
        .or(scene.as_ref().and_then(|scene| scene.view));
    // A view the page names is the view, as the flags are a desktop's; with
    // none, the viewer opens where it was left, as an application started
    // from its icon does.
    let remembers = options.remember_view && asked.is_none();
    let view = asked
        .or_else(|| {
            remembers
                .then(|| super::system::remembered_view(&options.name))
                .flatten()
                .and_then(|link| crate::start::view_in_link(&link))
        })
        .unwrap_or_default();
    // The 3D Tiles on offer, and those on: what the page says, else what
    // the person left on last time — none until they turn one on.
    let (offered, tilesets_on) = super::options::TilesetSpec::choose(
        &options.tilesets,
        &super::system::tilesets_kept_on(&options.name),
    );
    // How the imagery is held: what the person last chose in the menu, else
    // the page's option — the host's default — else off.
    let compression =
        super::system::compression_kept(&options.name).unwrap_or(options.imagery_compression);
    // Whether the ground is lit: what the page said, else what the person
    // last chose in the menu, else off — the desktop's order.
    let lit = scene.as_ref().is_some_and(|scene| scene.lit);
    let lighting = if lit {
        crate::lighting::Lighting::On
    } else {
        options.lighting(|| super::system::lighting_kept(&options.name))
    };
    // The procedural sea, in the same order.
    let sea = options.sea(|| super::system::sea_kept(&options.name));
    // And the lens: nothing a page says yet, so what the person last racked
    // to in this page's own storage, else the globe's own field.
    let lens = crate::lens::chosen(None, super::system::lens_kept(&options.name));
    let handheld = options.profile == ProfileChoice::Handheld;
    let (profile, held) =
        Profile::for_a_page(handheld, options.device_memory, options.gpu_memory_mib);
    if let Some(stated) = held {
        tracing::warn!(
            stated_mib = stated >> 20,
            given_mib = profile.gpu_bytes >> 20,
            "the ground's memory the page states is held to what a tab and this device allow"
        );
    }
    super::system::ground_memory(profile.gpu_bytes, held.is_some());
    super::system::tell_every_picture(options.pictures);
    // What a recording in memory may hold at most, from the heap the
    // ground leaves (`crate::recording::memory_ceiling`).
    let record_ceiling = crate::recording::memory_ceiling(profile.gpu_bytes);
    tracing::info!(
        handheld,
        gpu_mib = profile.gpu_bytes >> 20,
        backend = ?options.backend,
        "browser profile"
    );
    super::system::connect(events, &options.name, remembers);
    let side = match options.attribution {
        CaptionSide::BottomLeft => Side::Left,
        CaptionSide::BottomRight => Side::Right,
    };
    super::screen::attach(&canvas, side, options.show_unsupported_message);
    let plan = Rc::new(Plan {
        make_worker,
        sources: options.sources.clone(),
        profile: options.profile,
        device_memory: options.device_memory,
        gpu_memory_mib: options.gpu_memory_mib,
        decode_workers: options.decode_workers,
        compression,
        telemetry: options.telemetry.clone(),
    });
    // The page's own numbers — the frames, the uploads — when the host
    // configured a collector; the worker sends its own beside them.
    if let Some(telemetry) = &options.telemetry {
        let config = telemetry.config().map_err(|e| JsError::new(&e))?;
        tuile_telemetry::start_web(&config, crate::telemetry::identity("page"));
    }
    // A new viewer, whose device has not yet said how it holds imagery.
    super::imagery::begin();
    let launch = session::start(&plan);
    let retries = Retries::new(move || session::start(&plan));
    let clock = match scene.as_ref().and_then(|scene| scene.clock) {
        Some(clock) => clock,
        None => options.clock().map_err(|e| JsError::new(&e))?,
    };
    let (air, compensation_ev, played) = match scene {
        Some(scene) => (scene.air, scene.compensation_ev, scene.played),
        None => (tuile_atmosphere::AirTuning::default(), None, None),
    };
    let max_altitude = options.max_altitude().map_err(|e| JsError::new(&e))?;
    let tileset_filter = options.tileset_filter().map_err(|e| JsError::new(&e))?;
    let steep_faces = options.steep_faces().map_err(|e| JsError::new(&e))?;
    // How far a tile's ground mesh may depart from the grid its source
    // samples (`crate::ground_mesh`): what this page was left on, else each
    // tile at its own error, measured. Read before the name is moved.
    let ground_mesh =
        crate::ground_mesh::chosen(None, || crate::shell::ground_mesh_kept(&options.name));
    let config = ViewerConfig {
        controller: CameraController::new(view.camera())
            .with_min_altitude(1.0)
            .with_max_altitude(max_altitude),
        frame_host,
        title: options.name,
        layers,
        layer: 0,
        here: None,
        requests: crate::desktop::listen(),
        remembers,
        clock,
        air,
        compensation_ev,
        played,
        pinned_level: Some(profile.pinned_level),
        profile,
        retries: Some(retries),
        window: Window::default_attributes()
            .with_canvas(Some(canvas))
            // The wheel zooms the globe, not the page around it.
            .with_prevent_default(true),
        controls: options.ui,
        air_toggle: options.air_toggle,
        refining_indicator: options.refining_indicator,
        backends: Some(options.backend.backends()),
        // The person's or the host's choice: resolved against the page's
        // adapter when its device comes up, and passed to the worker in its
        // start message.
        imagery_compression: compression,
        imagery_encode_level: options.imagery_encode_level,
        lighting,
        sea,
        // The lens the person last racked to in this page's own storage,
        // else the globe's own field (`crate::lens`).
        lens,
        // A page reads no catalogue yet, so it lists no survey terrain to
        // lay and shows no Relief menu (`crate::survey_terrain`). The host's
        // own list is read all the same, so a page given one has the menu.
        survey_terrain: crate::survey_terrain::SurveyTerrain::Off,
        // How far a tile's ground mesh may depart from the grid its
        // source samples (`crate::ground_mesh`): what this page was left
        // on, else each tile at its own error, measured.
        ground_mesh,
        surveys: Vec::new(),
        // The page's menu has it, on a phone too.
        // A page has no file to record into from the start: a recording is
        // asked for ([`WebViewer::record`]), made in memory, and handed back
        // as bytes. Its pictures are a page's: few and small.
        // No tape to fly either: a page replays nothing from the start.
        record: crate::recording::RecordSettings {
            pictures: crate::recording::PictureSettings::for_a_page(),
            memory_ceiling: Some(record_ceiling),
            ..Default::default()
        },
        tilesets: offered,
        tilesets_on,
        tileset_fit: Vec::new(),
        tileset_filter,
        steep_faces,
        keeps_choices: true,
        // A page's passes come through its frame host.
        extensions: Vec::new(),
    };
    let app = App::new(config, launch);
    let id = CURRENT.with(|c| c.get()) + 1;
    CURRENT.with(|c| c.set(id));
    WAITING.with(|w| *w.borrow_mut() = Some((id, app)));
    let proxy = match LOOP.with(|l| l.borrow().clone()) {
        Some(proxy) => {
            proxy
                .send_event(Wake::Adopt)
                .map_err(|_| JsError::new("the page's event loop has stopped"))?;
            proxy
        }
        None => {
            let event_loop = EventLoop::<Wake>::with_user_event()
                .build()
                .map_err(|e| JsError::new(&format!("event loop: {e}")))?;
            event_loop.set_control_flow(ControlFlow::Wait);
            let proxy = event_loop.create_proxy();
            LOOP.with(|l| *l.borrow_mut() = Some(proxy.clone()));
            event_loop.spawn_app(Pages { app: None });
            proxy
        }
    };
    Ok(WebViewer { proxy, id })
}

#[wasm_bindgen]
impl WebViewer {
    /// Puts the eye at `lon`, `lat` and `altitude`, looking `heading`
    /// clockwise from north and `pitch` below the horizon — or glides there
    /// over `seconds`, when given.
    #[wasm_bindgen(js_name = goTo)]
    pub fn go_to(
        &self,
        lon: f64,
        lat: f64,
        altitude: f64,
        heading: Option<f64>,
        pitch: Option<f64>,
        seconds: Option<f64>,
    ) -> Result<(), JsError> {
        let checked = |name: &str, value: f64| crate::start::checked(name, value);
        let goto = Goto {
            lon: Some(checked("lon", lon).map_err(|e| JsError::new(&e))?),
            lat: Some(checked("lat", lat).map_err(|e| JsError::new(&e))?),
            altitude: Some(checked("altitude", altitude).map_err(|e| JsError::new(&e))?),
            heading: heading
                .map(|h| checked("heading", h))
                .transpose()
                .map_err(|e| JsError::new(&e))?,
            pitch: pitch
                .map(|p| checked("pitch", p))
                .transpose()
                .map_err(|e| JsError::new(&e))?,
            seconds: seconds.filter(|s| s.is_finite() && *s > 0.0),
            time: None,
        };
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Goto(goto)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// The view the last frame was drawn from: `{lon, lat, altitude,
    /// heading, pitch}`, or `undefined` before the first frame.
    #[wasm_bindgen(js_name = getView)]
    pub fn get_view(&self) -> JsValue {
        let Some(snapshot) = crate::snapshot::current().filter(|_| self.current()) else {
            return JsValue::UNDEFINED;
        };
        let StartView {
            lon,
            lat,
            altitude,
            heading,
            pitch,
        } = snapshot.view;
        let object = js_sys::Object::new();
        for (key, value) in [
            ("lon", lon),
            ("lat", lat),
            ("altitude", altitude),
            ("heading", heading),
            ("pitch", pitch),
        ] {
            let _ = js_sys::Reflect::set(&object, &key.into(), &value.into());
        }
        object.into()
    }

    /// The graphics backend the viewer draws through — `webgpu` or `gl` —
    /// once it does.
    #[wasm_bindgen(getter)]
    pub fn backend(&self) -> Option<String> {
        self.current().then(super::system::backend).flatten()
    }

    /// Draws a frame now: after a change of size no layout saw, say.
    pub fn redraw(&self) -> Result<(), JsError> {
        self.wake(Wake::Poke(self.id))
    }

    /// Stops drawing and holds the loads, as a hidden tab does.
    pub fn pause(&self) -> Result<(), JsError> {
        self.wake(Wake::Hidden(self.id, true))
    }

    /// Draws and loads again.
    pub fn resume(&self) -> Result<(), JsError> {
        self.wake(Wake::Hidden(self.id, false))
    }

    /// Draws this diagnostic view until another is asked: one of the views
    /// the `D` key cycles, by name — `normal`, `unlit`, `coverage`,
    /// `geometry`, `levels`, `lag` — in any case. An unknown name is an
    /// error naming them.
    pub fn diagnostic(&self, view: &str) -> Result<(), JsError> {
        let index = crate::menu::DIAGNOSTICS
            .iter()
            .position(|name| name.eq_ignore_ascii_case(view))
            .ok_or_else(|| {
                JsError::new(&format!(
                    "diagnostic is one of {}, not {view:?}",
                    crate::menu::DIAGNOSTICS.join(", ").to_lowercase()
                ))
            })?;
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Diagnostic(index)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Records the session, or closes the recording.
    ///
    /// A recording is a session's tape (`tuile_tape::session`), made in
    /// memory: every frame's camera and context, the atmosphere's state, the
    /// input, a few pictures a second read back from the GPU, the notes
    /// ([`WebViewer::note`]) and, once a second, the picture's progress.
    /// Closed, it reaches the page as a `recording` event with the MCAP
    /// file's bytes; the page saves them where it likes. It is closed too
    /// when the viewer is destroyed, and when it holds its bound: `bound_mib`
    /// if the page states one, held to what the page's heap allows, else
    /// that. The event says why it was closed (`asked` or `bound`).
    pub fn record(&self, on: bool, bound_mib: Option<f64>) -> Result<(), JsError> {
        if self.current() {
            if let Some(mib) = bound_mib {
                if !(mib.is_finite() && mib > 0.0) {
                    return Err(JsError::new(&format!(
                        "a recording's bound is a number of MiB above 0, got {mib}"
                    )));
                }
                let bytes = (mib * (1u64 << 20) as f64) as u64;
                crate::desktop::queue(Request::RecordBound(bytes));
            }
            crate::desktop::queue(Request::Do(Command::Record(on)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Drapes another of the page's imagery layers (`sources.imagery`), by
    /// its key or its name, from now on — as the menu's View > Imagery does.
    /// The ground stays covered: each tile wears its old picture until the
    /// new one can be drawn. A name no layer has is reported in the log, and
    /// changes nothing.
    pub fn imagery(&self, layer: &str) -> Result<(), JsError> {
        if self.current() {
            crate::desktop::queue(Request::Imagery(layer.to_owned()));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Draws the procedural sea where the terrain says water (`on`), or the
    /// imagery's own water (`off`), from now on and for the next session —
    /// as the menu's View > Procedural Sea does. `on,swell=3,wind=240` says
    /// its state too.
    pub fn sea(&self, mode: &str) -> Result<(), JsError> {
        let sea = crate::sea::Sea::named(mode).map_err(|why| JsError::new(&why))?;
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Sea(sea)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Lights the ground (`on`) or draws the imagery as sampled (`off`),
    /// from now on and for the next session — as the menu's View >
    /// Lighting does. An unknown word is an error that says so.
    pub fn lighting(&self, mode: &str) -> Result<(), JsError> {
        let lighting = crate::lighting::Lighting::named(mode).map_err(|e| JsError::new(&e))?;
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Lighting(lighting)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Racks the camera's lens, from now on and for the next session — as
    /// the Lens menu, `G`/`H` and Option with the wheel do a desktop's.
    /// `focal=85` or a bare `85`: millimetres on the 35 mm still frame, the
    /// same quantity as the field of view in the units a lens is named in
    /// (`docs/24-camera-lens.md` L-1). Continuous: a page's own slider calls
    /// this on every frame of a drag, and the tile count on screen does not
    /// follow the focal length (L-3), so it costs a rack what it costs a
    /// pan. Anything that is not a focal length is an error that says so.
    pub fn lens(&self, lens: &str) -> Result<(), JsError> {
        let lens = crate::lens::Lens::named(lens).map_err(|why| JsError::new(&why))?;
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Lens(lens)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Asks the budget what a `tuile://budget?…` link asks a desktop
    /// (`crate::steer`'s table): `query` is the link's query —
    /// `in_flight_drape=128`, `spec=fpv&margin=300`, `spec=auto` for the
    /// context's specification again — read by the same parser, with the
    /// same bounds. A key or a value the link would refuse is an error
    /// naming it, and nothing changes.
    pub fn budget(&self, query: &str) -> Result<(), JsError> {
        self.link("budget", query)
    }

    /// Plays, pauses or moves along the scene the page opened on, as a
    /// `tuile://scene?…` link does a desktop's: `query` is the link's query
    /// — `playing=off`, `at=12.5`, `playing=on&at=0` — read by the same
    /// parser. A key or a value the link would refuse is an error naming
    /// it, and nothing changes.
    pub fn scene(&self, query: &str) -> Result<(), JsError> {
        self.link("scene", query)
    }

    /// How finely the ground is chosen from now on, against the profile's own
    /// rule: 1 as it is, 2 each tile as from half as far, within [0.25, 4]. A
    /// page averaging pictures taken at several details turns a tile's change
    /// of level, seen from a moving camera, into as many small ones.
    pub fn detail(&self, times: f64) -> Result<(), JsError> {
        if !(times.is_finite() && times > 0.0) {
            return Err(JsError::new(&format!(
                "detail is a number over 0, not {times}"
            )));
        }
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Detail(times)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// How far beside the view the ground is chosen from now on, in degrees on
    /// every side over the viewer's own margin, within [0, 45]; 0 as it
    /// opens. A view moved fast close to the ground shows no bare globe at
    /// its edges, for the tiles this adds to what is loaded and drawn.
    pub fn margin(&self, degrees: f64) -> Result<(), JsError> {
        if !(degrees.is_finite() && degrees >= 0.0) {
            return Err(JsError::new(&format!(
                "margin is a number of degrees, 0 or more, not {degrees}"
            )));
        }
        if self.current() {
            crate::desktop::queue(Request::Do(Command::Margin(degrees)));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Puts a few words of the page's onto the recording, on the frame being
    /// drawn: what the page did. Nothing without a recording.
    pub fn note(&self, text: &str) -> Result<(), JsError> {
        if self.current() {
            crate::desktop::queue(Request::Note(text.to_owned()));
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Ends the viewer: the GPU device, the surface, the worker and every
    /// listener are let go of. The canvas stays the page's.
    pub fn destroy(&self) -> Result<(), JsError> {
        if self.current() {
            super::system::disconnect();
        }
        self.wake(Wake::Destroy(self.id))
    }

    /// Does what the link `tuile://<what>?<query>` asks.
    fn link(&self, what: &str, query: &str) -> Result<(), JsError> {
        let url = format!(
            "{}://{what}?{}",
            crate::steer::scheme(),
            query.trim_start_matches('?')
        );
        let commands = crate::steer::parse_url(&url).map_err(|e| JsError::new(&e))?;
        if self.current() {
            for command in commands {
                crate::desktop::queue(Request::Do(command));
            }
        }
        self.wake(Wake::Poke(self.id))
    }

    /// Whether this is the viewer of the moment.
    fn current(&self) -> bool {
        CURRENT.with(|c| c.get()) == self.id
    }

    fn wake(&self, wake: Wake) -> Result<(), JsError> {
        self.proxy
            .send_event(wake)
            .map_err(|_| JsError::new("the page's event loop has stopped"))
    }
}

/// The page's event loop: the viewer of the moment and its number, if there
/// is one.
struct Pages {
    app: Option<(u64, App)>,
}

impl Pages {
    /// Takes in the viewer waiting, ending the one before it.
    fn adopt(&mut self, event_loop: &ActiveEventLoop) {
        let Some((id, mut app)) = WAITING.with(|w| w.borrow_mut().take()) else {
            return;
        };
        if let Some((_, mut old)) = self.app.take() {
            old.ended_by = Some("the page created another viewer");
            old.end();
        }
        ApplicationHandler::resumed(&mut app, event_loop);
        self.app = Some((id, app));
    }

    /// The viewer numbered `id`, if it is the one running.
    fn viewer(&mut self, id: u64) -> Option<&mut App> {
        self.app
            .as_mut()
            .filter(|(running, _)| *running == id)
            .map(|(_, app)| app)
    }

    fn running(&mut self) -> Option<&mut App> {
        self.app.as_mut().map(|(_, app)| app)
    }
}

impl ApplicationHandler<Wake> for Pages {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        match self.running() {
            Some(app) => ApplicationHandler::resumed(app, event_loop),
            None => self.adopt(event_loop),
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, wake: Wake) {
        match wake {
            Wake::Adopt => self.adopt(event_loop),
            // `about_to_wait` drains the queue; the frame shows the result.
            Wake::Poke(id) => {
                if let Some(app) = self.viewer(id) {
                    app.draw_soon();
                }
            }
            Wake::Hidden(id, hidden) => {
                if let Some(app) = self.viewer(id) {
                    app.hidden(hidden);
                }
            }
            Wake::Destroy(id) => {
                if self.viewer(id).is_some() {
                    if let Some((_, mut app)) = self.app.take() {
                        app.ended_by = Some("the page destroyed the viewer");
                        app.end();
                    }
                    event_loop.set_control_flow(ControlFlow::Wait);
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(app) = self.running() {
            app.window_event(event_loop, id, event);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        match self.running() {
            Some(app) => app.about_to_wait(event_loop),
            // Nothing to draw until the next viewer: sleep until woken.
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(app) = self.running() {
            app.suspended(event_loop);
        }
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(app) = self.running() {
            app.exiting(event_loop);
        }
    }
}
